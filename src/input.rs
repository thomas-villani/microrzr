//! Low-level keyboard/mouse hooks and foreground-app tracking (Windows).
//!
//! Runs on the main thread's message loop. Hook callbacks must return fast, so they only
//! consult shared state, hand bound presses to the gesture thread, and forward key
//! presses to the engine for reactive lighting.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetMessageW, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
    LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_KEYDOWN, WM_MOUSEWHEEL, WM_SYSKEYDOWN,
};

use crate::bindings::{Bindings, Input, Trigger};
use crate::claude::Sessions;
use crate::daemon::{Request, Response};
use crate::gestures::GestureEvent;
use crate::layout::Layout;
use crate::win::{self, INJECT_MARKER};

type Cell = (usize, usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackKind {
    Running,
    Ok,
    Fail,
    Clear,
}

pub enum Event {
    /// A regular key went down (for reactive lighting).
    KeyDown { scan: u16, ext: bool },
    /// A special key (vendor collection) went down/up.
    Special { code: u8, down: bool },
    /// IPC request (signal, Claude Code hook, status, quit).
    Request { req: Request, reply: Sender<Response> },
    /// Claude session state changed outside the engine (e.g. you jumped to one).
    ClaudeChanged,
    /// Reload the config now (tray menu).
    Reload,
    /// Turn the lighting layers off/on (tray menu); signals stay.
    ToggleLights,
    /// Macro progress on the key that triggered it.
    Feedback { cell: Cell, kind: FeedbackKind },
    /// Device reader hit an error (unplugged?).
    DeviceLost,
    /// The focused app changed (profile lighting may change).
    FocusChanged,
    /// Something was used together with Fn (so releasing Fn isn't a lone tap).
    FnCombo,
    /// The current repo's git state changed (None: not in a repo / no session).
    Git(Option<&'static str>),
}

pub struct Shared {
    pub fn_held: AtomicBool,
    last_input_ms: AtomicU64,
    pub fg_exe: RwLock<String>,
    pub bindings: RwLock<Arc<Bindings>>,
    pub claude: Mutex<Sessions>,
    /// The keyboard is connected (for the tray menu).
    pub connected: AtomicBool,
    /// Lighting layers switched off from the tray.
    pub lights_off: AtomicBool,
    /// How often to check the current repo's git status (0: not configured).
    pub git_interval_ms: AtomicU64,
    /// Untracked files count as dirty.
    pub git_untracked: AtomicBool,
    tx: Mutex<Sender<Event>>,
    gestures: Mutex<Sender<GestureEvent>>,
    swallowed: Mutex<HashSet<u32>>,
    scan_cells: HashMap<(u16, bool), Cell>,
    code_cells: HashMap<u8, Cell>,
    start: Instant,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

/// The daemon's shared state, if it's running in this process.
pub fn shared() -> Option<&'static Arc<Shared>> {
    SHARED.get()
}

impl Shared {
    pub fn init(
        bindings: Bindings,
        claude: Sessions,
        layout: &Layout,
        tx: Sender<Event>,
        gestures: Sender<GestureEvent>,
    ) -> Arc<Shared> {
        let cell = |k: &crate::layout::Key| (k.row as usize, k.col as usize);
        let s = Arc::new(Shared {
            fn_held: AtomicBool::new(false),
            last_input_ms: AtomicU64::new(0),
            fg_exe: RwLock::new(win::foreground_exe()),
            bindings: RwLock::new(Arc::new(bindings)),
            claude: Mutex::new(claude),
            connected: AtomicBool::new(false),
            lights_off: AtomicBool::new(false),
            git_interval_ms: AtomicU64::new(0),
            git_untracked: AtomicBool::new(true),
            tx: Mutex::new(tx),
            gestures: Mutex::new(gestures),
            swallowed: Mutex::new(HashSet::new()),
            scan_cells: layout.keys.iter().filter_map(|k| Some(((k.scan?, k.ext), cell(k)))).collect(),
            code_cells: layout.keys.iter().filter_map(|k| Some((k.code?, cell(k)))).collect(),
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

    pub fn cell_of(&self, input: Input) -> Option<Cell> {
        match input {
            Input::Special(c) => self.code_cells.get(&c).copied(),
            Input::Scan(s, e) => self.scan_cells.get(&(s, e)).copied(),
            _ => None,
        }
    }

    /// What pressing `input` would do right now (given Fn, modifiers and focused app).
    pub fn bound(&self, input: Input) -> Option<GestureEvent> {
        let trigger = Trigger { with_fn: self.fn_held.load(Ordering::Relaxed), mods: win::held_mods(), input };
        let fg = self.fg_exe.read().unwrap().clone();
        let bindings = self.bindings.read().unwrap().clone();
        let binding = bindings.lookup(&trigger, &fg)?;
        Some(GestureEvent::Down { input, binding, runtime: bindings.runtime.clone(), cell: self.cell_of(input) })
    }

    pub fn gesture(&self, ev: GestureEvent) {
        let _ = self.gestures.lock().unwrap().send(ev);
    }

    /// A key went down: if it's bound, hand it to the gesture thread and return true so
    /// the caller swallows the keystroke.
    pub fn press(&self, input: Input) -> bool {
        self.bound(input).map(|ev| self.gesture(ev)).is_some()
    }

    pub fn release(&self, input: Input) {
        let _ = self.gestures.lock().unwrap().send(GestureEvent::Up { input });
    }

    pub fn send(&self, ev: Event) {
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
                let input = Input::Scan(k.scanCode as u16, (k.flags & LLKHF_EXTENDED).0 != 0);
                let down = wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN;
                let mut swallowed = s.swallowed.lock().unwrap();
                if down {
                    if swallowed.contains(&k.vkCode) {
                        return LRESULT(1); // auto-repeat of a bound key
                    }
                    if let Input::Scan(scan, ext) = input {
                        s.send(Event::KeyDown { scan, ext });
                    }
                    if s.press(input) {
                        swallowed.insert(k.vkCode);
                        return LRESULT(1);
                    }
                } else if swallowed.remove(&k.vkCode) {
                    s.release(input);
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
                if wp.0 as u32 == WM_MOUSEWHEEL && m.flags & LLMHF_INJECTED == 0 {
                    if s.fn_held.load(Ordering::Relaxed) {
                        s.send(Event::FnCombo);
                    }
                    let delta = (m.mouseData >> 16) as i16;
                    let bound = s.bound(if delta > 0 { Input::WheelUp } else { Input::WheelDown });
                    if crate::wheel::hooked(delta, bound) {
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
    if let (Some(s), Some(exe)) = (SHARED.get(), win::window_exe(hwnd)) {
        let mut fg = s.fg_exe.write().unwrap();
        if *fg != exe {
            *fg = exe;
            drop(fg);
            s.send(Event::FocusChanged);
        }
    }
}

/// Install hooks and pump messages forever (call on the main thread).
pub fn run_message_loop() -> anyhow::Result<()> {
    unsafe {
        let module = GetModuleHandleW(None)?;
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(module.into()), 0)?;
        crate::wheel::start(module.into());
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
