//! Notification-area icon with a small menu (the background daemon only). Its hidden
//! window also hears about logoff/shutdown, so the keyboard gets handed back.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Result;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, ShellExecuteW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, GetCursorPos, GetSystemMetrics,
    HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, LoadIconW, LoadImageW, MF_CHECKED, MF_GRAYED, MF_SEPARATOR,
    MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SW_SHOWNORMAL, SetForegroundWindow,
    TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, WINDOW_EX_STYLE, WM_APP, WM_COMMAND, WM_ENDSESSION,
    WM_LBUTTONUP, WM_NULL, WM_QUERYENDSESSION, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::daemon::Request;
use crate::input::{self, Event};

const WM_TRAY: u32 = WM_APP + 1;
const ID_LIGHTS: usize = 1;
const ID_EDIT: usize = 2;
const ID_RELOAD: usize = 3;
const ID_LOG: usize = 4;
const ID_HELP: usize = 5;
const ID_QUIT: usize = 6;

struct Tray {
    config: PathBuf,
    taskbar_created: u32,
}

static TRAY: OnceLock<Tray> = OnceLock::new();
static HWND_: AtomicIsize = AtomicIsize::new(0);

/// Create the icon (call on the thread that runs the message loop).
pub fn create(config: PathBuf) -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("microrzr_tray");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let _ = TRAY.set(Tray { config, taskbar_created });
        // A real (never shown) top-level window: message-only windows miss WM_ENDSESSION.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("microrzr"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )?;
        HWND_.store(hwnd.0 as isize, Ordering::Relaxed);
        add_icon(hwnd);
    }
    Ok(())
}

/// Remove the icon (before exiting, so no ghost icon lingers).
pub fn remove() {
    let h = HWND_.swap(0, Ordering::Relaxed);
    if h != 0 {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(h as *mut _),
            uID: 1,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }
}

fn load_icon() -> HICON {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON);
        let hinst = GetModuleHandleW(None).ok();
        // Resource 1: the icon embedded by build.rs. LR_SHARED: Windows owns the handle, so
        // loading it again when Explorer restarts doesn't leak one each time.
        match LoadImageW(hinst.map(Into::into), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR | LR_SHARED) {
            Ok(h) => HICON(h.0),
            Err(_) => LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
        }
    }
}

fn add_icon(hwnd: HWND) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: load_icon(),
        ..Default::default()
    };
    for (d, s) in nid.szTip.iter_mut().zip("microrzr".encode_utf16()) {
        *d = s;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn header() -> String {
    let mut s = format!("microrzr {}", env!("CARGO_PKG_VERSION"));
    if let Some(sh) = input::shared() {
        let kb = sh.connected.load(Ordering::Relaxed);
        s += if kb { " · keyboard connected" } else { " · keyboard not found" };
        // try_lock: the menu shouldn't wait (this thread also runs the input hooks).
        let n = sh.claude.try_lock().map_or(0, |c| c.slots.iter().flatten().count());
        if n > 0 {
            s += &format!(" · {n} Claude session{}", if n == 1 { "" } else { "s" });
        }
    }
    s
}

fn show_menu(hwnd: HWND) {
    let lights = input::shared().is_none_or(|s| !s.lights_off.load(Ordering::Relaxed));
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let item = |flags, id: usize, text: &str| {
            let _ = AppendMenuW(menu, flags, id, &HSTRING::from(text));
        };
        item(MF_STRING | MF_GRAYED, 0, &header());
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(MF_STRING | if lights { MF_CHECKED } else { Default::default() }, ID_LIGHTS, "Lighting");
        item(MF_STRING, ID_EDIT, "Edit config");
        item(MF_STRING, ID_RELOAD, "Reload config");
        item(MF_STRING, ID_LOG, "Open log");
        let guide = if crate::service::guide().is_some() { MF_STRING } else { MF_STRING | MF_GRAYED };
        item(guide, ID_HELP, "Help");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(MF_STRING, ID_QUIT, "Quit");

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd); // so the menu closes when you click elsewhere
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

/// Open a file in its app. On its own thread: ShellExecute can take seconds, and this
/// thread also runs the input hooks, which Windows removes if they don't answer quickly.
fn open(path: &Path) {
    let p = HSTRING::from(path.as_os_str());
    std::thread::spawn(move || unsafe {
        // ShellExecute wants COM (shell extensions can fail without it).
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let r = ShellExecuteW(None, w!("open"), &p, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        if r.0 as isize <= 32 {
            // No app associated with the file type.
            let _ = ShellExecuteW(None, w!("open"), w!("notepad.exe"), &p, PCWSTR::null(), SW_SHOWNORMAL);
        }
        CoUninitialize();
    });
}

/// Quit through the engine (restores the keyboard), waiting briefly for it.
fn quit() {
    remove();
    if let Some(sh) = input::shared() {
        let (reply, done) = mpsc::channel();
        sh.send(Event::Request { req: Request::Quit, reply });
        let _ = done.recv_timeout(Duration::from_secs(2));
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let send = |ev| {
        if let Some(sh) = input::shared() {
            sh.send(ev);
        }
    };
    match msg {
        WM_TRAY => {
            let m = (lp.0 as u32) & 0xffff;
            if m == WM_LBUTTONUP || m == WM_RBUTTONUP {
                show_menu(hwnd);
            }
            return LRESULT(0);
        }
        WM_COMMAND => {
            match wp.0 & 0xffff {
                ID_LIGHTS => send(Event::ToggleLights),
                ID_EDIT => {
                    if let Some(t) = TRAY.get() {
                        open(&t.config);
                    }
                }
                ID_RELOAD => send(Event::Reload),
                ID_LOG => open(&crate::log::path()),
                ID_HELP => {
                    if let Some(page) = crate::service::guide() {
                        open(&page);
                    }
                }
                ID_QUIT => quit(),
                _ => {}
            }
            return LRESULT(0);
        }
        WM_QUERYENDSESSION => return LRESULT(1),
        WM_ENDSESSION => {
            if wp.0 != 0 {
                quit();
            }
            return LRESULT(0);
        }
        m if TRAY.get().is_some_and(|t| t.taskbar_created == m) => {
            // Explorer restarted: put the icon back.
            add_icon(hwnd);
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}
