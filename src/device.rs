//! Razer USB control protocol (90-byte HID feature reports), as documented by openrazer.
//!
//! - Control channel: feature reports on interface 3.
//! - Special keys (driver mode): input report `04 k1 k2 ...` on interface 1, usage page 0x01 / usage 0x00.

use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use hidapi::{HidApi, HidDevice};

pub const RAZER_VID: u16 = 0x1532;
pub const BLACKWIDOW_V4_PID: u16 = 0x0287;

const REPORT_LEN: usize = 90;
const CONTROL_INTERFACE: i32 = 3;
const VENDOR_INTERFACE: i32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Normal = 0x00,
    Driver = 0x03,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    New,
    Busy,
    Ok,
    Fail,
    Timeout,
    NotSupported,
    Unknown(u8),
}

impl From<u8> for Status {
    fn from(b: u8) -> Self {
        match b {
            0 => Status::New,
            1 => Status::Busy,
            2 => Status::Ok,
            3 => Status::Fail,
            4 => Status::Timeout,
            5 => Status::NotSupported,
            x => Status::Unknown(x),
        }
    }
}

pub struct Keyboard {
    control: HidDevice,
    transaction_id: u8,
    pid: u16,
}

pub fn build_report(tid: u8, class: u8, cmd: u8, args: &[u8], size: Option<u8>) -> [u8; REPORT_LEN] {
    let mut r = [0u8; REPORT_LEN];
    r[1] = tid;
    r[5] = size.unwrap_or(args.len() as u8);
    r[6] = class;
    r[7] = cmd;
    r[8..8 + args.len()].copy_from_slice(args);
    r[88] = r[2..88].iter().fold(0, |acc, b| acc ^ b);
    r
}

impl Keyboard {
    pub fn open(api: &HidApi) -> Result<Self> {
        let info = api
            .device_list()
            .find(|d| {
                d.vendor_id() == RAZER_VID
                    && d.product_id() == BLACKWIDOW_V4_PID
                    && d.interface_number() == CONTROL_INTERFACE
            })
            .context("Razer BlackWidow V4 not found")?;
        let control = info.open_device(api).context("opening control interface")?;
        Ok(Self { control, transaction_id: 0x1F, pid: info.product_id() })
    }

    pub fn pid(&self) -> u16 {
        self.pid
    }

    /// Send a command and return the 90-byte response.
    pub fn transact(&self, class: u8, cmd: u8, args: &[u8], size: Option<u8>) -> Result<[u8; REPORT_LEN]> {
        let mut out = [0u8; REPORT_LEN + 1]; // leading report id 0
        out[1..].copy_from_slice(&build_report(self.transaction_id, class, cmd, args, size));
        self.control.send_feature_report(&out)?;
        let mut resp = [0u8; REPORT_LEN + 1];
        for _ in 0..50 {
            thread::sleep(Duration::from_millis(1));
            resp[0] = 0;
            self.control.get_feature_report(&mut resp)?;
            if Status::from(resp[1]) != Status::Busy {
                break;
            }
        }
        let mut r = [0u8; REPORT_LEN];
        r.copy_from_slice(&resp[1..]);
        Ok(r)
    }

    fn command(&self, class: u8, cmd: u8, args: &[u8], size: Option<u8>) -> Result<[u8; REPORT_LEN]> {
        let r = self.transact(class, cmd, args, size)?;
        match Status::from(r[0]) {
            Status::Ok => Ok(r),
            s => bail!("command {class:#04x}/{cmd:#04x} failed: {s:?}"),
        }
    }

    pub fn firmware(&self) -> Result<(u8, u8)> {
        let r = self.command(0x00, 0x81, &[], Some(2))?;
        Ok((r[8], r[9]))
    }

    pub fn mode(&self) -> Result<u8> {
        Ok(self.command(0x00, 0x84, &[], Some(2))?[8])
    }

    pub fn set_mode(&self, mode: Mode) -> Result<()> {
        self.command(0x00, 0x04, &[mode as u8, 0x00], None).map(|_| ())
    }

    /// Upload one row of the custom frame (does not display it yet).
    pub fn set_row(&self, row: u8, start_col: u8, colors: &[[u8; 3]]) -> Result<()> {
        if colors.is_empty() {
            return Ok(());
        }
        let stop = start_col + colors.len() as u8 - 1;
        let mut args = Vec::with_capacity(5 + colors.len() * 3);
        args.extend_from_slice(&[0x00, 0x00, row, start_col, stop]);
        args.extend(colors.iter().flatten());
        self.command(0x0F, 0x03, &args, None).map(|_| ())
    }

    /// Switch the keyboard to display the uploaded custom frame.
    pub fn apply_custom(&self) -> Result<()> {
        self.command(0x0F, 0x02, &[0x00, 0x00, 0x08], Some(0x0C)).map(|_| ())
    }

    pub fn show_frame(&self, frame: &[Vec<[u8; 3]>]) -> Result<()> {
        for (row, colors) in frame.iter().enumerate() {
            self.set_row(row as u8, 0, colors)?;
        }
        self.apply_custom()
    }
}

/// Reader for special keys (Fn, M-keys, media keys) in driver mode.
pub struct SpecialKeys {
    devices: Vec<HidDevice>,
    held: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEvent {
    Down(u8),
    Up(u8),
}

/// Open the vendor HID collection(s) that carry special-key reports.
pub fn vendor_devices(api: &HidApi, pid: u16) -> Result<Vec<HidDevice>> {
    let devices: Vec<HidDevice> = api
        .device_list()
        .filter(|d| {
            d.vendor_id() == RAZER_VID
                && d.product_id() == pid
                && d.interface_number() == VENDOR_INTERFACE
                && d.usage_page() == 0x01
                && d.usage() == 0x00
        })
        .filter_map(|d| d.open_device(api).ok())
        .collect();
    if devices.is_empty() {
        bail!("vendor key interface not found");
    }
    Ok(devices)
}

/// Parse a special-key report into the list of held codes (None if not a key report).
pub fn parse_held(report: &[u8]) -> Option<Vec<u8>> {
    (report.first() == Some(&0x04)).then(|| report[1..].iter().copied().filter(|&b| b != 0).collect())
}

impl SpecialKeys {
    pub fn open(api: &HidApi, pid: u16) -> Result<Self> {
        let devices = vendor_devices(api, pid)?;
        for d in &devices {
            d.set_blocking_mode(false)?;
        }
        Ok(Self { devices, held: Vec::new() })
    }

    /// Wait up to `timeout` for reports and return press/release events since the last call.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<KeyEvent>> {
        let mut events = Vec::new();
        let mut buf = [0u8; 64];
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let mut got = false;
            for d in &self.devices {
                let n = d.read(&mut buf)?;
                if let Some(now) = parse_held(&buf[..n]) {
                    got = true;
                    events.extend(now.iter().filter(|c| !self.held.contains(c)).map(|&c| KeyEvent::Down(c)));
                    events.extend(self.held.iter().filter(|c| !now.contains(c)).map(|&c| KeyEvent::Up(c)));
                    self.held = now;
                }
            }
            if got || std::time::Instant::now() >= deadline {
                return Ok(events);
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_crc_and_layout() {
        // get device mode, as captured from the Python prototype
        let r = build_report(0x1F, 0x00, 0x84, &[], Some(2));
        assert_eq!(r[1], 0x1F);
        assert_eq!(r[5], 2);
        assert_eq!((r[6], r[7]), (0x00, 0x84));
        assert_eq!(r[88], 2 ^ 0x84);
    }
}
