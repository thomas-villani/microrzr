//! Low-level keyboard/mouse hooks and foreground-app tracking (Windows).
//!
//! Runs on the main thread's message loop. Hook callbacks must return fast, so they only
//! consult shared state, hand bound presses to the gesture thread, and forward key
//! presses to the engine for reactive lighting.

use std::cell::Cell as StdCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
    LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, SetTimer, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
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
    /// Bound keys whose presses we swallowed, by vk code, with when they last went down
    /// (or repeated).
    swallowed: Mutex<HashMap<u32, Instant>>,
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
            swallowed: Mutex::new(HashMap::new()),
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

/// Auto-repeat comes at least this often (the longest Windows repeat delay is 1 s). A
/// "repeat" after a longer gap is a new press whose key-up we missed (it went to the lock
/// screen or Ctrl+Alt+Del's secure desktop, where hooks aren't called).
const REPEAT_GAP: Duration = Duration::from_millis(1500);

/// GetTickCount at the last hook call: the watchdog compares it with the last input.
static HOOK_ALIVE: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn keyboard_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    HOOK_ALIVE.store(unsafe { GetTickCount() }, Ordering::Relaxed);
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
                let now = Instant::now();
                if down {
                    if let Some(last) = swallowed.get_mut(&k.vkCode) {
                        if now.duration_since(*last) < REPEAT_GAP {
                            *last = now;
                            return LRESULT(1); // auto-repeat of a bound key
                        }
                        swallowed.remove(&k.vkCode);
                        s.release(input); // finish the press whose key-up we missed
                    }
                    if let Input::Scan(scan, ext) = input {
                        s.send(Event::KeyDown { scan, ext });
                    }
                    if s.press(input) {
                        swallowed.insert(k.vkCode, now);
                        return LRESULT(1);
                    }
                } else if swallowed.remove(&k.vkCode).is_some() {
                    s.release(input);
                    return LRESULT(1);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    HOOK_ALIVE.store(unsafe { GetTickCount() }, Ordering::Relaxed);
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
        crate::wheel::start(module.into());
        install_hooks()?;
        SetTimer(None, 0, WATCHDOG_MS, Some(watchdog));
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

thread_local! {
    /// The installed keyboard and mouse hooks (they belong to the message-loop thread).
    static HOOKS: StdCell<Option<(HHOOK, HHOOK)>> = const { StdCell::new(None) };
}

/// Install the low-level hooks, replacing any installed before.
fn install_hooks() -> anyhow::Result<()> {
    unsafe {
        if let Some((k, m)) = HOOKS.take() {
            let _ = UnhookWindowsHookEx(k);
            let _ = UnhookWindowsHookEx(m);
        }
        let module = GetModuleHandleW(None)?;
        let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(module.into()), 0)?;
        let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module.into()), 0)?;
        HOOKS.set(Some((k, m)));
        HOOK_ALIVE.store(GetTickCount(), Ordering::Relaxed);
    }
    Ok(())
}

const WATCHDOG_MS: u32 = 5000;

/// Windows quietly removes a low-level hook that's slow to answer (after a stall, or
/// paging after resume), and then every binding stops working. Every 5 s: if there has
/// been keyboard or mouse input that our hooks didn't see, install them again. (That
/// also happens after typing on the lock screen, where hooks aren't called; harmless.)
unsafe extern "system" fn watchdog(_: HWND, _: u32, _: usize, _: u32) {
    static LAST_LOG: AtomicU32 = AtomicU32::new(0);
    let mut lii = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if !unsafe { GetLastInputInfo(&mut lii) }.as_bool() {
        return;
    }
    let alive = HOOK_ALIVE.load(Ordering::Relaxed);
    if (lii.dwTime.wrapping_sub(alive) as i32) < 2000 {
        return;
    }
    let result = install_hooks();
    let now = unsafe { GetTickCount() };
    if now.wrapping_sub(LAST_LOG.load(Ordering::Relaxed)) > 3_600_000 || result.is_err() {
        LAST_LOG.store(now, Ordering::Relaxed);
        match result {
            Ok(()) => crate::log!("input hooks went quiet; reinstalled them"),
            Err(e) => crate::log!("reinstalling input hooks: {e:#}"),
        }
    }
}
