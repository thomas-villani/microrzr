//! Thin wrappers over Win32: input synthesis, launching, windows, processes, clipboard.

use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateMutexW, GetCurrentThreadId, GetExitCodeProcess, OpenMutexW, OpenProcess,
    SYNCHRONIZATION_SYNCHRONIZE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_WHEEL, MOUSEINPUT, MapVirtualKeyW, SendInput,
    SetFocus, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GW_OWNER, GetForegroundWindow, GetWindow, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

use crate::bindings::{ALT, CTRL, SHIFT};
use crate::keys;

/// Marks input we synthesize so our own hooks ignore it.
pub const INJECT_MARKER: usize = 0x6D72_7A72; // "mrzr"
const CF_UNICODETEXT: u32 = 13;

// ---------------------------------------------------------------- input synthesis

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: INJECT_MARKER },
        },
    }
}

fn vk_input(vk: u16, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if keys::is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    key_input(vk, scan, flags)
}

fn key_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

/// Modifiers held right now: CTRL | SHIFT | ALT.
pub fn held_mods() -> u8 {
    [(0x11, CTRL), (0x10, SHIFT), (0x12, ALT)].iter().filter(|(vk, _)| key_down(*vk)).map(|(_, m)| m).sum()
}

/// Send `inputs` as if the held modifiers in `mods` weren't: they go up first and back
/// down afterwards, in one batch so nothing gets in between.
fn send_without(mods: u8, inputs: Vec<INPUT>) {
    let held: Vec<u16> = [(CTRL, [0xA2, 0xA3]), (SHIFT, [0xA0, 0xA1]), (ALT, [0xA4, 0xA5])]
        .into_iter()
        .filter(|(m, _)| mods & m != 0)
        .flat_map(|(_, vks)| vks)
        .filter(|&vk| key_down(vk))
        .collect();
    let mut all = Vec::with_capacity(inputs.len() + held.len() * 2 + 4);
    // An unassigned key, so letting go of Alt doesn't open the app's menu. Needed before
    // our Alt-up, and again after Alt goes back down, before you let go of it yourself.
    let mask = [vk_input(0xE8, false), vk_input(0xE8, true)];
    let alt = held.iter().any(|vk| matches!(vk, 0xA4 | 0xA5));
    if alt {
        all.extend(mask);
    }
    all.extend(held.iter().map(|&vk| vk_input(vk, true)));
    all.extend(inputs);
    all.extend(held.iter().map(|&vk| vk_input(vk, false)));
    if alt {
        all.extend(mask);
    }
    unsafe { SendInput(&all, size_of::<INPUT>() as i32) };
}

pub fn send_chord(chord: &[u16]) {
    send_chord_without(chord, 0);
}

pub fn send_chord_without(chord: &[u16], mods: u8) {
    let keys = chord.iter().map(|&vk| vk_input(vk, false)).chain(chord.iter().rev().map(|&vk| vk_input(vk, true)));
    send_without(mods, keys.collect());
}

pub fn send_text(text: &str, mods: u8) {
    let keys = text
        .encode_utf16()
        .flat_map(|u| [key_input(0, u, KEYEVENTF_UNICODE), key_input(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)]);
    send_without(mods, keys.collect());
}

/// Scroll the mouse wheel (120 per notch).
pub fn send_wheel(delta: i16) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: delta as i32 as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                dwExtraInfo: INJECT_MARKER,
                ..Default::default()
            },
        },
    };
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
}

// ---------------------------------------------------------------- run (Win+R semantics)

pub fn expand_env(s: &str) -> String {
    let src = HSTRING::from(s);
    let mut buf = vec![0u16; 32 * 1024];
    let n = unsafe { ExpandEnvironmentStringsW(&src, Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        return s.to_string();
    }
    String::from_utf16_lossy(&buf[..n - 1])
}

/// Split "file args" like the Run dialog: a quoted first token, an existing path,
/// a URL/shell: target, or the first whitespace-separated word.
pub fn split_command(cmd: &str) -> (String, String) {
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

/// Open `cmd` like the Run dialog. `%VARS%` aren't expanded here: callers expand their own
/// text first, so values from a window or the clipboard stay literal. Errors leave `cmd`
/// out, since it may hold secrets; callers say what they were running.
pub fn run(cmd: &str) -> Result<()> {
    let (file, args) = split_command(cmd);
    let file_h = HSTRING::from(file.as_str());
    let args_h = HSTRING::from(args.as_str());
    let params = if args.is_empty() { PCWSTR::null() } else { PCWSTR(args_h.as_ptr()) };
    let r = unsafe { ShellExecuteW(None, w!("open"), &file_h, params, PCWSTR::null(), SW_SHOWNORMAL) };
    match r.0 as isize {
        2 => bail!("there's no program or file called '{file}' (for one of your macros, use `macro =`)"),
        3 => bail!("that folder doesn't exist"),
        5 => bail!("access denied"),
        31 => bail!("no app is set to open that"),
        n @ ..=32 => bail!("ShellExecute error {n}"),
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------- windows & processes

/// "Claude" / "claude.exe" -> "claude.exe"
pub fn normalize_exe(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    if n.ends_with(".exe") { n } else { format!("{n}.exe") }
}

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
    let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok.ok()?;
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    Some(path.rsplit('\\').next().unwrap_or(&path).to_ascii_lowercase())
}

pub fn window_title(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn foreground() -> HWND {
    unsafe { GetForegroundWindow() }
}

pub fn foreground_exe() -> String {
    window_exe(foreground()).unwrap_or_default()
}

pub fn find_window(exe: &str) -> Option<HWND> {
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
    let exe = normalize_exe(exe);
    let mut s = Search { exe: &exe, found: None };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut s as *mut Search as isize));
    }
    s.found
}

pub fn wait_for_window(exe: &str, timeout: Duration) -> Result<HWND> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(h) = find_window(exe) {
            return Ok(h);
        }
        thread::sleep(Duration::from_millis(200));
    }
    bail!("no window for {exe} appeared within {timeout:?}")
}

/// Bring `hwnd` to the front. Windows only lets the foreground thread change focus,
/// so we briefly attach to its input queue.
pub fn focus(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
    }
}

/// Is any process with this exe name running?
pub fn process_running(exe: &str) -> bool {
    let exe = normalize_exe(exe);
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        let mut found = false;
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case(&exe) {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// pid -> (parent pid, exe name) for every process.
fn process_table() -> std::collections::HashMap<u32, (u32, String)> {
    let mut out = std::collections::HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            out.insert(entry.th32ProcessID, (entry.th32ParentProcessID, String::from_utf16_lossy(&entry.szExeFile[..len])));
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// The exe name of a running process.
pub fn process_name(pid: u32) -> Option<String> {
    process_table().remove(&pid).map(|(_, name)| name)
}

/// The nearest ancestor of this process with the given exe name.
pub fn ancestor_named(exe: &str) -> Option<u32> {
    let table = process_table();
    let mut pid = std::process::id();
    for _ in 0..16 {
        let (parent, _) = table.get(&pid)?;
        let (_, name) = table.get(parent)?;
        if name.eq_ignore_ascii_case(exe) {
            return Some(*parent);
        }
        pid = *parent;
    }
    None
}

/// Is the process still running?
pub fn pid_alive(pid: u32) -> bool {
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == STILL_ACTIVE
    }
}

/// Let processes we start take the foreground (we just got the keypress, so we may).
pub fn allow_foreground() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Create a named mutex that lives as long as this process (a cheap "I'm running" marker).
pub fn create_marker(name: &str) {
    unsafe {
        if let Ok(h) = CreateMutexW(None, false, &HSTRING::from(name)) {
            let _ = h; // never closed: it lives until the process exits
        }
    }
}

/// Does a marker created by `create_marker` exist (in this login session)?
pub fn marker_exists(name: &str) -> bool {
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(name)) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

// ---------------------------------------------------------------- clipboard

fn open_clipboard() -> Result<()> {
    for _ in 0..20 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    bail!("clipboard is busy")
}

pub fn clipboard_get() -> Result<String> {
    open_clipboard()?;
    let result = (|| unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return Ok(String::new());
        }
        let h = GetClipboardData(CF_UNICODETEXT)?;
        let hg = HGLOBAL(h.0);
        let p = GlobalLock(hg) as *const u16;
        if p.is_null() {
            return Ok(String::new());
        }
        // Up to the first NUL, but never past the end of the block.
        let max = GlobalSize(hg) / 2;
        let mut len = 0;
        while len < max && *p.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        let _ = GlobalUnlock(hg);
        Ok(s)
    })();
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

pub fn clipboard_set(text: &str) -> Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    open_clipboard()?;
    let result = (|| unsafe {
        EmptyClipboard()?;
        let hg = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2)?;
        let p = GlobalLock(hg) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(hg));
            bail!("couldn't lock clipboard memory");
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
        let _ = GlobalUnlock(hg);
        // On success the clipboard owns the memory; on failure it's still ours to free.
        if let Err(e) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hg.0))) {
            let _ = GlobalFree(Some(hg));
            return Err(e.into());
        }
        Ok(())
    })();
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

const BROWSERS: [&str; 5] = ["msedge.exe", "chrome.exe", "firefox.exe", "brave.exe", "vivaldi.exe"];

/// URL of the focused browser tab: copies the address bar, then restores the clipboard.
pub fn browser_url(exe: &str) -> Result<String> {
    if !BROWSERS.contains(&exe) {
        bail!("{{url}} needs a browser in front (focused: {exe})");
    }
    let saved = clipboard_get().unwrap_or_default();
    let _ = clipboard_set("");
    send_chord(&[0x11, 0x4C]); // Ctrl+L
    thread::sleep(Duration::from_millis(60));
    send_chord(&[0x11, 0x43]); // Ctrl+C
    let mut url = String::new();
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(25));
        url = clipboard_get().unwrap_or_default();
        if !url.is_empty() {
            break;
        }
    }
    send_chord(&[0x1B]); // Esc: leave the address bar
    let _ = clipboard_set(&saved);
    if url.is_empty() {
        bail!("couldn't read the browser's address bar");
    }
    Ok(url.trim().to_string())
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

    #[test]
    fn exe_names() {
        assert_eq!(normalize_exe("Claude"), "claude.exe");
        assert_eq!(normalize_exe("msedge.EXE"), "msedge.exe");
    }
}
