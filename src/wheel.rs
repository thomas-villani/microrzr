//! Tells the keyboard's roller from the mouse wheel.
//!
//! In driver mode the roller is a mouse wheel to Windows, and the mouse hook can't say
//! which device an event came from. Raw Input can, and still reports events the hook
//! blocks. So the hook holds a wheel event that's bound to something until its raw event
//! arrives (about 1 ms): from the keyboard, the binding runs; from a mouse, it scrolls.
//!
//! Everything here runs on the message-loop thread (hooks and window messages alike).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_INPUTSINK, RIDI_DEVICENAME, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, HWND_MESSAGE, KillTimer, RI_MOUSE_WHEEL, RegisterClassW, SetTimer,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WM_TIMER, WNDCLASSW,
};
use windows::core::w;

use crate::device::{BLACKWIDOW_V4_PID, RAZER_VID};
use crate::gestures::GestureEvent;
use crate::win;

/// How long the hook's and Raw Input's reports of one event can be apart.
const PAIR_WITHIN: Duration = Duration::from_millis(50);

/// Pairs up the two reports of each wheel event, whichever comes first.
/// `T`: what the event is bound to.
struct Pairs<T> {
    hooks: VecDeque<(Instant, i16, Option<T>)>,
    raws: VecDeque<(Instant, i16, bool)>,
}

impl<T> Pairs<T> {
    fn new() -> Self {
        Self { hooks: VecDeque::new(), raws: VecDeque::new() }
    }

    /// Hook report. Ok: Raw Input reported it already (whether it's the roller).
    /// Err: queued for `raw`; whether to hold the event back (it's bound).
    fn hook(&mut self, now: Instant, delta: i16, bound: Option<T>) -> Result<(bool, Option<T>), bool> {
        self.raws.retain(|r| now.duration_since(r.0) < PAIR_WITHIN);
        if let Some(i) = self.raws.iter().position(|r| r.1 == delta) {
            let (_, _, roller) = self.raws.remove(i).unwrap();
            return Ok((roller, bound));
        }
        let held = bound.is_some();
        self.hooks.push_back((now, delta, bound));
        Err(held)
    }

    /// Raw Input report. Returns what the event is bound to, if it was held back.
    fn raw(&mut self, now: Instant, delta: i16, roller: bool) -> Option<T> {
        let fresh = |h: &(Instant, i16, Option<T>)| h.1 == delta && now.duration_since(h.0) < PAIR_WITHIN;
        match self.hooks.iter().position(fresh) {
            Some(i) => self.hooks.remove(i).unwrap().2,
            None => {
                // Pruned here too: if our hook stops being called, raws would pile up.
                self.raws.retain(|r| now.duration_since(r.0) < PAIR_WITHIN);
                self.raws.push_back((now, delta, roller));
                None
            }
        }
    }

    /// Give up on hook reports that Raw Input never confirmed; returns the held ones' deltas.
    fn expire(&mut self, now: Instant) -> Vec<i16> {
        let mut out = Vec::new();
        while self.hooks.front().is_some_and(|h| now.duration_since(h.0) >= PAIR_WITHIN) {
            let (_, delta, bound) = self.hooks.pop_front().unwrap();
            if bound.is_some() {
                out.push(delta);
            }
        }
        out
    }
}

struct Wheel {
    hwnd: HWND,
    pairs: Pairs<GestureEvent>,
    /// Raw Input device handle -> is it the keyboard's roller?
    devices: HashMap<isize, bool>,
    /// The expiry timer is running. It's started once, not restarted for each event:
    /// restarting would hold unconfirmed events until scrolling paused.
    timer: bool,
}

thread_local! {
    static WHEEL: RefCell<Option<Wheel>> = const { RefCell::new(None) };
}

/// Start listening (on the message-loop thread). If this fails, any wheel runs bindings.
pub fn start(hinst: HINSTANCE) {
    let created = unsafe {
        let class = w!("microrzr_wheel");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        CreateWindowExW(WINDOW_EX_STYLE(0), class, class, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hinst), None)
            .and_then(|hwnd| {
                let dev = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
                RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32).map(|_| hwnd)
            })
    };
    match created {
        Ok(hwnd) => WHEEL.set(Some(Wheel { hwnd, pairs: Pairs::new(), devices: HashMap::new(), timer: false })),
        Err(e) => crate::log!("can't tell the roller from the mouse wheel: {e}"),
    }
}

fn run(ev: GestureEvent) {
    if let Some(s) = crate::input::shared() {
        s.gesture(ev);
    }
}

/// The mouse hook saw a wheel event, `bound` to something or not. True: block it.
pub fn hooked(delta: i16, bound: Option<GestureEvent>) -> bool {
    let now = Instant::now();
    let result = WHEEL.with_borrow_mut(|w| match w {
        Some(w) => {
            let r = w.pairs.hook(now, delta, bound);
            if r.is_err() && !w.timer {
                // Half the window, so an unconfirmed event waits at most 1.5x PAIR_WITHIN.
                unsafe { SetTimer(Some(w.hwnd), 1, PAIR_WITHIN.as_millis() as u32 / 2, None) };
                w.timer = true;
            }
            r
        }
        None => Ok((true, bound)),
    });
    match result {
        Ok((true, Some(ev))) => {
            run(ev);
            true
        }
        Ok(_) => false,
        Err(held) => held,
    }
}

fn is_roller(device: HANDLE) -> bool {
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let n = unsafe { GetRawInputDeviceInfoW(Some(device), RIDI_DEVICENAME, Some(buf.as_mut_ptr().cast()), &mut len) };
    if n == u32::MAX {
        return false;
    }
    let name = String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]).to_ascii_uppercase();
    name.contains(&format!("VID_{RAZER_VID:04X}&PID_{BLACKWIDOW_V4_PID:04X}"))
}

fn raw_input(lp: LPARAM) {
    let mut ri = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let got = unsafe {
        GetRawInputData(HRAWINPUT(lp.0 as _), RID_INPUT, Some((&raw mut ri).cast()), &mut size, size_of::<RAWINPUTHEADER>() as u32)
    };
    if got == u32::MAX || ri.header.dwType != RIM_TYPEMOUSE.0 || ri.header.hDevice.is_invalid() {
        return; // (no device: injected)
    }
    let buttons = unsafe { ri.data.mouse.Anonymous.Anonymous };
    if u32::from(buttons.usButtonFlags) & RI_MOUSE_WHEEL == 0 {
        return;
    }
    let delta = buttons.usButtonData as i16;
    let device = ri.header.hDevice;
    let held = WHEEL.with_borrow_mut(|w| {
        let w = w.as_mut()?;
        let roller = *w.devices.entry(device.0 as isize).or_insert_with(|| is_roller(device));
        w.pairs.raw(Instant::now(), delta, roller).map(|ev| (roller, ev))
    });
    match held {
        Some((true, ev)) => run(ev),
        Some((false, _)) => win::send_wheel(delta),
        None => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_INPUT => raw_input(lp),
        WM_TIMER => {
            let deltas = WHEEL.with_borrow_mut(|w| {
                let Some(w) = w else { return vec![] };
                let out = w.pairs.expire(Instant::now());
                if w.pairs.hooks.is_empty() {
                    let _ = unsafe { KillTimer(Some(hwnd), 1) };
                    w.timer = false;
                }
                out
            });
            // Not seen by Raw Input (e.g. a touchpad), so not the roller: scroll.
            deltas.into_iter().for_each(win::send_wheel);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn pairs() {
        let t = Instant::now();
        let mut p: Pairs<&str> = Pairs::new();
        // Hook first: held, then resolved by Raw Input.
        assert_eq!(p.hook(t, 120, Some("a")), Err(true));
        assert_eq!(p.raw(t, 120, true), Some("a"));
        // Unbound events aren't held, but still pair up.
        assert_eq!(p.hook(t, 120, None), Err(false));
        assert_eq!(p.hook(t, 120, Some("b")), Err(true));
        assert_eq!(p.raw(t, 120, false), None);
        assert_eq!(p.raw(t, 120, true), Some("b"));
        // Raw Input first.
        assert_eq!(p.raw(t, -120, true), None);
        assert_eq!(p.hook(t, -120, Some("c")), Ok((true, Some("c"))));
        // Stale reports don't pair.
        assert_eq!(p.raw(t, -120, true), None);
        assert_eq!(p.hook(t + MS(100), -120, Some("d")), Err(true));
        assert_eq!(p.raw(t + MS(200), -120, true), None);
        // Never confirmed: given up on.
        assert_eq!(p.expire(t + MS(200)), vec![-120]);
        assert!(p.hooks.is_empty());
    }
}
