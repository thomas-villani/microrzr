//! A tiny native input box (label + text field) shown near the mouse cursor.
//! Enter accepts, Esc or closing the window cancels.

use std::cell::Cell;
use std::sync::OnceLock;

use anyhow::{Result, bail};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_WINDOW, CreateFontW, DEFAULT_CHARSET, DeleteObject, FF_DONTCARE,
    FW_NORMAL, GetMonitorInfoW, HBRUSH, HFONT, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL, GetCursorPos, GetMessageW,
    GetWindowTextLengthW, GetWindowTextW, IDC_ARROW, LoadCursorW, MSG, RegisterClassW, SendMessageW,
    ShowWindow, SW_SHOW, TranslateMessage, WM_CLOSE, WM_KEYDOWN, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WINDOW_STYLE,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::win;

const EM_SETSEL: u32 = 0x00B1;

thread_local! {
    static CLOSED: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLOSE {
        CLOSED.with(|c| c.set(true));
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn register_class() -> PCWSTR {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    let name = w!("microrzr.prompt");
    REGISTERED.get_or_init(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: name,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _),
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
    name
}

/// Ask for a line of text. Returns None if cancelled.
pub fn ask(label: &str, initial: &str) -> Result<Option<String>> {
    let class = register_class();
    let scale = |v: i32| unsafe { v * GetDpiForSystem() as i32 / 96 };
    let (width, height) = (scale(440), scale(78));

    // Place near the cursor, kept on-screen.
    let mut pt = POINT::default();
    let mut area = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            area = info.rcWork;
        }
    }
    let x = (pt.x - width / 2).clamp(area.left, area.right - width);
    let y = (pt.y - height / 2).clamp(area.top, area.bottom - height);

    CLOSED.with(|c| c.set(false));
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            &HSTRING::from(label),
            WS_CAPTION | WS_SYSMENU,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let edit = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            &HSTRING::from(initial),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            scale(8),
            scale(8),
            width - scale(32),
            scale(26),
            Some(hwnd),
            None,
            Some(instance.into()),
            None,
        )?;
        let font: HFONT = CreateFontW(
            -scale(15),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FF_DONTCARE.0 as u32,
            w!("Segoe UI"),
        );
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        let _ = ShowWindow(hwnd, SW_SHOW);
        win::focus(hwnd);
        let _ = SetFocus(Some(edit));

        let mut result: Option<Option<String>> = None;
        let mut msg = MSG::default();
        while result.is_none() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_RETURN.0 as usize {
                let len = GetWindowTextLengthW(edit);
                let mut buf = vec![0u16; len as usize + 1];
                let n = GetWindowTextW(edit, &mut buf);
                result = Some(Some(String::from_utf16_lossy(&buf[..n.max(0) as usize])));
                continue;
            }
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
                result = Some(None);
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if CLOSED.with(|c| c.get()) {
                result = Some(None);
            }
        }
        let _ = DestroyWindow(hwnd);
        let _ = DeleteObject(font.into());
        match result {
            Some(r) => Ok(r),
            None => bail!("prompt closed unexpectedly"),
        }
    }
}
