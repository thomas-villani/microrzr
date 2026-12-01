//! Low-level keyboard/mouse hooks and foreground-app tracking (Windows).
//!
//! Runs on the main thread's message loop. Hook callbacks must return fast, so they only
//! consult shared state, spawn bound actions, and forward key presses to the engine.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetMessageW, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
    LLKHF_INJECTED, MSG, MSLLHOOKSTRUCT, SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_KEYDOWN, WM_MOUSEWHEEL, WM_SYSKEYDOWN,
};

use crate::actions::{self, INJECT_MARKER};
use crate::bindings::{Bindings, Input, Trigger};

pub enum Event {
    /// A regular key went down (for reactive lighting).
    KeyDown { scan: u16, ext: bool },
    /// A special key (vendor collection) went down/up.
    Special { code: u8, down: bool },
    /// IPC request; the reply carries an error message on failure.
    Signal { name: String, state: String, reply: Sender<Result<(), String>> },
    /// Device reader hit an error (unplugged?).
    DeviceLost,
}

pub struct Shared {
    pub fn_held: AtomicBool,
    last_input_ms: AtomicU64,
    pub fg_exe: RwLock<String>,
    pub bindings: RwLock<Arc<Bindings>>,
    pub tx: Mutex<Sender<Event>>,
    swallowed: Mutex<HashSet<u32>>,
    start: Instant,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

impl Shared {
    pub fn init(bindings: Bindings, tx: Sender<Event>) -> Arc<Shared> {
        let s = Arc::new(Shared {
            fn_held: AtomicBool::new(false),
            last_input_ms: AtomicU64::new(0),
            fg_exe: RwLock::new(actions::foreground_exe()),
            bindings: RwLock::new(Arc::new(bindings)),
            tx: Mutex::new(tx),
            swallowed: Mutex::new(HashSet::new()),
            start: Instant::now(),
        });
        SHARED.set(s.clone()).ok().expect("Shared::init called twice");
        s
    }

    pub fn touch(&self) {
        self.last_input_ms.store(self.start.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    pub fn idle_secs(&self) -> f32 {
        let now = self.start.elapsed().as_millis() as u64;
        (now.saturating_sub(self.last_input_ms.load(Ordering::Relaxed))) as f32 / 1000.0
    }

    /// Look up and run the action bound to `input` (taking Fn state and focused app into account).
    pub fn dispatch(&self, input: Input) -> bool {
        let trigger = Trigger { with_fn: self.fn_held.load(Ordering::Relaxed), input };
        let fg = self.fg_exe.read().unwrap().clone();
        match self.bindings.read().unwrap().lookup(&trigger, &fg) {
            Some(act) => {
                actions::spawn(act);
                true
            }
            None => false,
        }
    }

    fn send(&self, ev: Event) {
        let _ = self.tx.lock().unwrap().send(ev);
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(s) = SHARED.get() {
            let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
            let ours = k.dwExtraInfo == INJECT_MARKER;
            if !ours {
                s.touch();
            }
            if !ours && (k.flags & LLKHF_INJECTED).0 == 0 {
                let scan = k.scanCode as u16;
                let ext = (k.flags & LLKHF_EXTENDED).0 != 0;
                let down = wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN;
                let mut swallowed = s.swallowed.lock().unwrap();
                if down {
                    if swallowed.contains(&k.vkCode) {
                        return LRESULT(1); // auto-repeat of a bound key: run once
                    }
                    s.send(Event::KeyDown { scan, ext });
                    if s.dispatch(Input::Scan(scan, ext)) {
                        swallowed.insert(k.vkCode);
                        return LRESULT(1);
                    }
                } else if swallowed.remove(&k.vkCode) {
                    return LRESULT(1);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(s) = SHARED.get() {
            let m = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
            if m.dwExtraInfo != INJECT_MARKER {
                s.touch();
                if wp.0 as u32 == WM_MOUSEWHEEL {
                    let delta = (m.mouseData >> 16) as i16;
                    let input = if delta > 0 { Input::WheelUp } else { Input::WheelDown };
                    if s.dispatch(input) {
                        return LRESULT(1);
                    }
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

unsafe extern "system" fn foreground_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if let (Some(s), Some(exe)) = (SHARED.get(), actions::window_exe(hwnd)) {
        *s.fg_exe.write().unwrap() = exe;
    }
}

/// Install hooks and pump messages forever (call on the main thread).
pub fn run_message_loop() -> anyhow::Result<()> {
    unsafe {
        let module = GetModuleHandleW(None)?;
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(module.into()), 0)?;
        SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module.into()), 0)?;
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
