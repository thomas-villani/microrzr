//! Executing bound actions: key chords, text, Win+R-style run, hidden shell, media, focus-or-launch.

use std::os::windows::process::CommandExt;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GW_OWNER, GetForegroundWindow, GetWindow, GetWindowTextLengthW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

use crate::config::{self, Media};
use crate::keys;

/// Marks input we synthesize so our own hook ignores it.
pub const INJECT_MARKER: usize = 0x6D72_7A72; // "mrzr"

#[derive(Debug)]
pub enum Act {
    Keys { chords: Vec<Vec<u16>>, delay: Duration },
    Text(String),
    Run(String),
    Shell(String),
    Media(u16),
    Focus { exe: String, run: Option<String>, then: Option<Box<Act>> },
}

impl Act {
    pub fn compile(a: &config::Action) -> Result<Self> {
        a.validate()?;
        Ok(if let Some(k) = &a.keys {
            let chords = k.to_vec().iter().map(|c| keys::parse_chord(c)).collect::<Result<_>>()?;
            Act::Keys { chords, delay: a.delay.unwrap_or(Duration::from_millis(10)) }
        } else if let Some(t) = &a.text {
            Act::Text(t.clone())
        } else if let Some(r) = &a.run {
            Act::Run(r.clone())
        } else if let Some(s) = &a.shell {
            Act::Shell(s.clone())
        } else if let Some(m) = a.media {
            Act::Media(match m {
                Media::Play => 0xB3,
                Media::Next => 0xB0,
                Media::Prev => 0xB1,
                Media::Mute => 0xAD,
                Media::VolumeUp => 0xAF,
                Media::VolumeDown => 0xAE,
            })
        } else if let Some(f) = &a.focus {
            Act::Focus {
                exe: f.exe.to_ascii_lowercase(),
                run: f.run.clone(),
                then: f.then.as_ref().map(|t| Act::compile(t).map(Box::new)).transpose()?,
            }
        } else {
            bail!("empty action")
        })
    }

    pub fn execute(&self) -> Result<()> {
        match self {
            Act::Keys { chords, delay } => {
                for (i, chord) in chords.iter().enumerate() {
                    if i > 0 {
                        thread::sleep(*delay);
                    }
                    send_chord(chord);
                }
            }
            Act::Text(t) => send_text(t),
            Act::Run(r) => run(r)?,
            Act::Shell(s) => {
                std::process::Command::new("cmd").arg("/C").raw_arg(s).creation_flags(0x0800_0000).spawn()?;
            }
            Act::Media(vk) => send_chord(&[*vk]),
            Act::Focus { exe, run: launch, then } => {
                let hwnd = match find_window(exe) {
                    Some(h) => h,
                    None => {
                        run(launch.as_deref().unwrap_or(exe))?;
                        wait_for_window(exe, Duration::from_secs(15))?
                    }
                };
                focus(hwnd);
                if let Some(t) = then {
                    thread::sleep(Duration::from_millis(150));
                    t.execute()?;
                }
            }
        }
        Ok(())
    }
}

/// Run an action on its own thread, logging failures.
pub fn spawn(act: std::sync::Arc<Act>) {
    thread::spawn(move || {
        if let Err(e) = act.execute() {
            eprintln!("action failed: {e:#}");
        }
    });
}

// ---------------------------------------------------------------- input synthesis

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: INJECT_MARKER },
        },
    }
}

pub fn send_chord(chord: &[u16]) {
    let mut inputs = Vec::with_capacity(chord.len() * 2);
    let ev = |vk: u16, up: bool| {
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if keys::is_extended(vk) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        key_input(vk, scan, flags)
    };
    inputs.extend(chord.iter().map(|&vk| ev(vk, false)));
    inputs.extend(chord.iter().rev().map(|&vk| ev(vk, true)));
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}

fn send_text(text: &str) {
    let inputs: Vec<INPUT> = text
        .encode_utf16()
        .flat_map(|u| {
            [key_input(0, u, KEYEVENTF_UNICODE), key_input(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)]
        })
        .collect();
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}

// ---------------------------------------------------------------- run (Win+R semantics)

fn expand_env(s: &str) -> String {
    let src = HSTRING::from(s);
    let mut buf = vec![0u16; 32 * 1024];
    let n = unsafe { ExpandEnvironmentStringsW(&src, Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        return s.to_string();
    }
    String::from_utf16_lossy(&buf[..n - 1])
}

/// Split "file args" like the Run dialog: a quoted first token, an existing path,
/// or the first whitespace-separated word.
fn split_command(cmd: &str) -> (String, String) {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        if let Some((file, args)) = rest.split_once('"') {
            return (file.to_string(), args.trim().to_string());
        }
    }
    if std::path::Path::new(cmd).exists() || cmd.contains("://") || cmd.starts_with("shell:") {
        return (cmd.to_string(), String::new());
    }
    match cmd.split_once(char::is_whitespace) {
        Some((f, a)) => (f.to_string(), a.trim().to_string()),
        None => (cmd.to_string(), String::new()),
    }
}

pub fn run(cmd: &str) -> Result<()> {
    let (file, args) = split_command(&expand_env(cmd));
    let file_h = HSTRING::from(file.as_str());
    let args_h = HSTRING::from(args.as_str());
    let params = if args.is_empty() { PCWSTR::null() } else { PCWSTR(args_h.as_ptr()) };
    let r = unsafe { ShellExecuteW(None, w!("open"), &file_h, params, PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as isize <= 32 {
        bail!("could not run '{cmd}' (ShellExecute error {})", r.0 as isize);
    }
    Ok(())
}

// ---------------------------------------------------------------- windows & processes

/// Lowercase exe file name of the process owning `hwnd`, e.g. "msedge.exe".
pub fn window_exe(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len)
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok.ok()?;
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    Some(path.rsplit('\\').next().unwrap_or(&path).to_ascii_lowercase())
}

pub fn foreground_exe() -> String {
    let hwnd = unsafe { GetForegroundWindow() };
    window_exe(hwnd).unwrap_or_default()
}

fn find_window(exe: &str) -> Option<HWND> {
    struct Search<'a> {
        exe: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let s = unsafe { &mut *(lp.0 as *mut Search) };
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        let owned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|o| !o.is_invalid());
        let titled = unsafe { GetWindowTextLengthW(hwnd) } > 0;
        if visible && !owned && titled && window_exe(hwnd).as_deref() == Some(s.exe) {
            s.found = Some(hwnd);
            return false.into();
        }
        true.into()
    }
    let mut s = Search { exe, found: None };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut s as *mut Search as isize));
    }
    s.found
}

fn wait_for_window(exe: &str, timeout: Duration) -> Result<HWND> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(h) = find_window(exe) {
            return Ok(h);
        }
        thread::sleep(Duration::from_millis(200));
    }
    bail!("no window for {exe} appeared within {timeout:?}")
}

fn focus(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        // Windows only lets the foreground thread change focus; borrow its input state.
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_like_run_dialog() {
        assert_eq!(split_command("micro"), ("micro".into(), "".into()));
        assert_eq!(split_command("notepad foo.txt"), ("notepad".into(), "foo.txt".into()));
        assert_eq!(split_command(r#""C:\a b\x.exe" -v"#), (r"C:\a b\x.exe".into(), "-v".into()));
        assert_eq!(split_command("https://x.com/a b"), ("https://x.com/a b".into(), "".into()));
    }
}
