//! The background service: owns the keyboard, renders lighting, runs bindings, serves
//! IPC (signals, Claude Code hooks, status, quit).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use hidapi::{HidApi, HidDevice};
use serde::{Deserialize, Serialize};

use crate::bindings::{Bindings, FN_CODE, Input};
use crate::claude::{HookEvent, Sessions};
use crate::config::{Config, Power};
use crate::device::{self, Keyboard, Mode};
use crate::input::{self, Event, Shared};
use crate::layout::Layout;
use crate::lighting::{Frame, Lighting, View};
use crate::log;

pub const IPC_ADDR: &str = "127.0.0.1:47321";
/// Exists while the daemon runs; checked before connecting, since Windows takes
/// ~0.5 s to refuse a connection to a closed local port.
const MARKER: &str = r"Local\microrzr-daemon";

pub fn is_running() -> bool {
    crate::win::marker_exists(MARKER)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Signal { name: String, state: String },
    Claude(HookEvent),
    Status,
    Quit,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
}

impl Response {
    fn ok() -> Self {
        Self { ok: true, ..Default::default() }
    }
    fn err(e: impl Into<String>) -> Self {
        Self { ok: false, error: Some(e.into()), status: None }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub pid: u32,
    pub version: String,
    pub config: String,
    pub keyboard: bool,
    pub lights: bool,
    pub focused: String,
    pub signals: Vec<(String, String)>,
    pub sessions: Vec<SessionStatus>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionStatus {
    pub slot: usize,
    pub key: String,
    pub state: String,
    pub cwd: String,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub current: bool,
    /// Its terminal tab is in front.
    #[serde(default)]
    pub focused: bool,
}

/// What goes over the wire: a request plus the token from `token_path()`.
///
/// Every Windows user on this PC (and sandboxed apps) can connect to 127.0.0.1; the token
/// limits requests to programs that can read this user's %APPDATA%.
#[derive(Serialize, Deserialize)]
struct Envelope<R> {
    #[serde(default)]
    token: String,
    #[serde(flatten)]
    req: R,
}

/// Written by the daemon each time it starts.
pub fn token_path() -> PathBuf {
    crate::config::app_dir().join("ipc-token")
}

fn new_token() -> Result<String> {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut bytes = [0u8; 16];
    unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Requests larger than this are refused (a signal or hook event is well under 4 KB).
const MAX_REQUEST: u64 = 64 * 1024;
const MAX_CLIENTS: usize = 16;

/// Send one request to the running daemon.
pub fn request(req: &Request, timeout: Duration) -> Result<Response> {
    if !is_running() {
        anyhow::bail!("microrzr daemon is not running");
    }
    let token = std::fs::read_to_string(token_path()).unwrap_or_default();
    let mut stream =
        TcpStream::connect_timeout(&IPC_ADDR.parse()?, timeout).context("microrzr daemon is not running")?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    writeln!(stream, "{}", serde_json::to_string(&Envelope { token: token.trim().into(), req })?)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(&line).context("bad reply from daemon")
}

/// Send a signal to the running daemon.
pub fn send_signal(name: &str, state: &str) -> Result<()> {
    let resp = request(&Request::Signal { name: name.into(), state: state.into() }, Duration::from_millis(500))?;
    match resp.error {
        None => Ok(()),
        Some(e) => anyhow::bail!(e),
    }
}

pub fn status() -> Result<Status> {
    let resp = request(&Request::Status, Duration::from_millis(500))?;
    resp.status.context("daemon sent no status")
}

#[derive(Default)]
pub struct Options {
    /// Show a notification-area icon (the background daemon).
    pub tray: bool,
}

/// Set on a daemon started by `on_panic`.
pub const RESTARTED_ENV: &str = "MICRORZR_RESTARTED_AFTER_CRASH";

/// If any thread panics: log it, hand the keyboard back (otherwise its special keys stay
/// dead until it's replugged), and exit. The tray daemon then starts itself again, unless
/// it was itself a restart that crashed within a minute.
fn on_panic(restart: bool) {
    let started = Instant::now();
    std::panic::set_hook(Box::new(move |info| {
        log!("crashed: {info}\n{}", std::backtrace::Backtrace::force_capture());
        if let Ok(api) = HidApi::new() {
            if let Ok(kb) = Keyboard::open(&api) {
                let _ = kb.set_mode(Mode::Normal);
            }
        }
        crate::tray::remove();
        let looping = std::env::var_os(RESTARTED_ENV).is_some() && started.elapsed() < Duration::from_secs(60);
        if restart && !looping {
            if let Ok(exe) = std::env::current_exe() {
                let spawned = std::process::Command::new(exe)
                    .args(std::env::args_os().skip(1))
                    .env(RESTARTED_ENV, "1")
                    .spawn();
                log!("restarting: {}", if spawned.is_ok() { "ok" } else { "failed" });
            }
        } else if looping {
            log!("crashed again right after restarting; not restarting");
        }
        std::process::exit(1);
    }));
}

pub fn run(config_path: PathBuf, opts: Options) -> Result<()> {
    on_panic(opts.tray);
    let layout = Arc::new(Layout::blackwidow_v4());
    let cfg = Config::load(&config_path)?;
    let bindings = Bindings::from_config(&cfg, &layout)?;
    let lighting = Lighting::from_config(&cfg, &layout)?;
    let mut sessions = Sessions::new(cfg.claude.slots.len(), cfg.claude.done_fade);
    let restored = sessions.restore(&crate::claude::state_path(), |pid| {
        // A pid from before a reboot may belong to something else by now.
        crate::win::process_name(pid).is_some_and(|n| n.eq_ignore_ascii_case("claude.exe"))
    });
    if restored > 0 {
        log!("restored {restored} Claude Code session(s)");
    }

    if crate::win::process_running("RazerAppEngine.exe") {
        log!("warning: Razer Synapse is running; it will fight microrzr over the keyboard.");
    }

    let (tx, rx) = mpsc::channel();
    let listener = TcpListener::bind(IPC_ADDR).with_context(|| format!("binding {IPC_ADDR} (already running?)"))?;
    let token = new_token()?;
    std::fs::create_dir_all(crate::config::app_dir())?;
    crate::config::write_atomic(&token_path(), &token).context("writing the IPC token")?;
    crate::macros::clean_temp_scripts();
    crate::win::create_marker(MARKER);
    let gestures = crate::gestures::start(tx.clone());
    let shared = Shared::init(bindings, sessions, &layout, tx.clone(), gestures);
    serve_ipc(listener, token, tx.clone());
    on_console_close(tx.clone());
    crate::git::start(shared.clone());

    let engine_shared = shared.clone();
    let engine_path = config_path.clone();
    thread::Builder::new().name("engine".into()).spawn(move || {
        let mut engine = Engine::new(engine_path, &cfg, layout, lighting, engine_shared, tx);
        engine.sync_claude(); // sessions restored from the state file
        engine.configure_git(&cfg);
        engine.run(rx);
    })?;

    if opts.tray {
        crate::tray::create(config_path.clone())?;
    }
    log!("microrzr {} running (pid {}, config {})", env!("CARGO_PKG_VERSION"), std::process::id(), config_path.display());
    input::run_message_loop()
}

/// Ask the engine to quit and wait until it has handed the keyboard back.
pub fn quit_and_wait(tx: &Sender<Event>) {
    let (reply, done) = mpsc::channel();
    if tx.send(Event::Request { req: Request::Quit, reply }).is_ok() {
        let _ = done.recv_timeout(Duration::from_secs(2));
    }
}

/// Ctrl+C / closing the console window / logoff: restore the keyboard before exiting.
fn on_console_close(tx: Sender<Event>) {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    use windows::core::BOOL;
    static TX: OnceLock<Mutex<Sender<Event>>> = OnceLock::new();
    unsafe extern "system" fn handler(_ctrl: u32) -> BOOL {
        if let Some(tx) = TX.get() {
            let tx = tx.lock().unwrap().clone();
            quit_and_wait(&tx);
            thread::sleep(Duration::from_millis(500)); // the engine exits the process
        }
        true.into()
    }
    let _ = TX.set(Mutex::new(tx));
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(handler), true);
    }
}

fn serve_ipc(listener: TcpListener, token: String, tx: Sender<Event>) {
    use std::sync::atomic::AtomicUsize;
    static CLIENTS: AtomicUsize = AtomicUsize::new(0);
    let token = Arc::new(token);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if CLIENTS.fetch_add(1, Ordering::SeqCst) >= MAX_CLIENTS {
                CLIENTS.fetch_sub(1, Ordering::SeqCst);
                continue; // dropping the stream closes it
            }
            let (tx, token) = (tx.clone(), token.clone());
            thread::spawn(move || {
                let _ = handle_client(stream, &token, tx);
                CLIENTS.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
}

fn handle_client(stream: TcpStream, token: &str, tx: Sender<Event>) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = BufReader::new(stream.try_clone()?.take(MAX_REQUEST));
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let resp = match serde_json::from_str::<Envelope<Request>>(&line) {
        Ok(env) if env.token != token => {
            Response::err(format!("wrong or missing token (it's in {})", token_path().display()))
        }
        Ok(Envelope { req, .. }) => {
            let (reply, rx) = mpsc::channel();
            tx.send(Event::Request { req, reply })?;
            rx.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| Response::err("daemon did not answer"))
        }
        Err(e) => Response::err(format!("bad request: {e}")),
    };
    writeln!(&stream, "{}", serde_json::to_string(&resp)?)?;
    Ok(())
}

struct Engine {
    config_path: PathBuf,
    config_mtime: Option<SystemTime>,
    power: Power,
    claude_summary: Option<String>,
    claude_keys: Vec<String>,
    git_signal: Option<String>,
    /// Title of the focused terminal window when last checked.
    focused_title: String,
    layout: Arc<Layout>,
    lighting: Lighting,
    shared: Arc<Shared>,
    tx: Sender<Event>,
    api: Option<HidApi>,
    kb: Option<Keyboard>,
    reader_gen: Arc<AtomicU64>,
    last_frame: Option<Frame>,
    /// Fn tap detection for the cheat sheet.
    fn_down_at: Option<Instant>,
    fn_combo: bool,
    cheat_until: Option<Instant>,
    cheat_time: Duration,
    quitting: bool,
}

const FN_TAP_MAX: Duration = Duration::from_millis(600);

impl Engine {
    fn new(
        config_path: PathBuf,
        cfg: &Config,
        layout: Arc<Layout>,
        lighting: Lighting,
        shared: Arc<Shared>,
        tx: Sender<Event>,
    ) -> Self {
        let config_mtime = mtime(&config_path);
        Self {
            config_path,
            config_mtime,
            power: cfg.power.clone(),
            claude_summary: cfg.claude.summary.clone(),
            claude_keys: cfg.claude.slots.clone(),
            git_signal: None,
            focused_title: String::new(),
            layout,
            lighting,
            shared,
            tx,
            api: None,
            kb: None,
            reader_gen: Arc::new(AtomicU64::new(0)),
            last_frame: None,
            fn_down_at: None,
            fn_combo: false,
            cheat_until: None,
            cheat_time: cfg.lighting.fn_overlay_time,
            quitting: false,
        }
    }

    fn run(&mut self, rx: Receiver<Event>) {
        let mut next_connect = Instant::now();
        let mut next_tick = Instant::now();
        let mut next_frame = Instant::now();
        let mut connect_error: Option<String> = None;
        while !self.quitting {
            let now = Instant::now();
            if self.kb.is_none() && now >= next_connect {
                match self.connect() {
                    Ok(()) => connect_error = None,
                    Err(e) => {
                        // Log each new problem once, not every 3 s while it lasts.
                        let msg = format!("{e:#}");
                        if connect_error.as_ref() != Some(&msg) {
                            log!("keyboard: {msg} (retrying every 3 s)");
                            connect_error = Some(msg);
                        }
                        next_connect = now + Duration::from_secs(3);
                    }
                }
            }
            if now >= next_tick {
                self.maybe_reload(false);
                self.follow_focused_session();
                if self.shared.claude.lock().unwrap().tick(now) {
                    self.sync_claude();
                }
                next_tick = now + Duration::from_secs(1);
            }
            if now >= next_frame {
                next_frame = now + self.render_and_send();
            }

            let wait = next_frame.min(next_tick).saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok(ev) => {
                    self.handle(ev);
                    while let Ok(ev) = rx.try_recv() {
                        self.handle(ev);
                    }
                    next_frame = Instant::now(); // re-render promptly after input
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn handle(&mut self, ev: Event) {
        match ev {
            Event::KeyDown { scan, ext } => {
                self.any_key();
                if let Some(cell) = self.shared.cell_of(Input::Scan(scan, ext)) {
                    self.lighting.press(cell);
                }
            }
            Event::Special { code, down } if code == FN_CODE => {
                let now = Instant::now();
                if down {
                    self.fn_down_at = Some(now);
                    self.fn_combo = false;
                    self.cheat_until = None;
                } else if let Some(at) = self.fn_down_at.take() {
                    if !self.fn_combo && now.duration_since(at) <= FN_TAP_MAX {
                        self.cheat_until = Some(now + self.cheat_time);
                    }
                }
            }
            Event::Special { code, down } => {
                if down {
                    self.any_key();
                    if let Some(cell) = self.shared.cell_of(Input::Special(code)) {
                        self.lighting.press(cell);
                    }
                }
            }
            Event::FnCombo => self.fn_combo = true,
            Event::Feedback { cell, kind } => self.lighting.feedback(cell, kind),
            Event::Request { req, reply } => {
                let resp = self.request(req);
                let _ = reply.send(resp);
            }
            Event::ClaudeChanged => self.sync_claude(),
            Event::Git(state) => {
                if let Some(sig) = &self.git_signal {
                    if let Err(e) = self.lighting.set_signal(sig, state.unwrap_or("off")) {
                        log!("git signal: {e:#}");
                    }
                }
            }
            Event::Reload => self.maybe_reload(true),
            Event::ToggleLights => {
                let off = !self.shared.lights_off.load(Ordering::Relaxed);
                self.shared.lights_off.store(off, Ordering::Relaxed);
            }
            Event::DeviceLost => self.disconnect("device lost"),
            Event::FocusChanged => self.follow_focused_session(), // and re-rendered after any event
        }
    }

    fn request(&mut self, req: Request) -> Response {
        match req {
            Request::Signal { name, state } => match self.lighting.set_signal(&name, &state) {
                Ok(()) => Response::ok(),
                Err(e) => Response::err(format!("{e:#}")),
            },
            Request::Claude(ev) => {
                if self.shared.claude.lock().unwrap().handle(&ev, Instant::now()) {
                    self.sync_claude();
                }
                Response::ok()
            }
            Request::Status => Response { ok: true, error: None, status: Some(self.status()) },
            Request::Quit => {
                self.shutdown();
                Response::ok()
            }
        }
    }

    fn status(&self) -> Status {
        let sessions = self.shared.claude.lock().unwrap();
        Status {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
            config: self.config_path.display().to_string(),
            keyboard: self.kb.is_some(),
            lights: !self.shared.lights_off.load(Ordering::Relaxed),
            focused: self.shared.fg_exe.read().unwrap().clone(),
            signals: self.lighting.signals(),
            sessions: sessions
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| {
                    let s = s.as_ref()?;
                    Some(SessionStatus {
                        slot: i + 1,
                        key: self.claude_keys.get(i).cloned().unwrap_or_default(),
                        state: s.state.name().into(),
                        cwd: s.cwd.clone(),
                        pid: s.pid,
                        current: sessions.current.as_ref() == Some(&s.id),
                        focused: sessions.focused.as_ref() == Some(&s.id),
                    })
                })
                .collect(),
        }
    }

    fn configure_git(&mut self, cfg: &Config) {
        if self.git_signal != cfg.git.signal {
            if let Some(old) = &self.git_signal {
                let _ = self.lighting.set_signal(old, "off");
            }
            self.git_signal = cfg.git.signal.clone();
        }
        let ms = if self.git_signal.is_some() { cfg.git.interval.as_millis().max(500) as u64 } else { 0 };
        self.shared.git_untracked.store(cfg.git.untracked, Ordering::Relaxed);
        self.shared.git_interval_ms.store(ms, Ordering::Relaxed);
    }

    /// A focused terminal whose title matches a Claude session makes that session current,
    /// and marks it as the one in front. An unknown title refreshes the sessions' titles
    /// (in the background) and tries again.
    fn follow_focused_session(&mut self) {
        let title = focused_terminal_title(&self.shared);
        if self.shared.claude.lock().unwrap().set_focused(title.as_deref()) {
            self.sync_claude();
        }
        let Some(title) = title else { return };
        if title == self.focused_title {
            return;
        }
        self.focused_title = title.clone();
        let found = self.shared.claude.lock().unwrap().focus_title(&title);
        match found {
            Some(true) => self.sync_claude(), // saves the new current session
            Some(false) => {}
            None => {
                // Tabs with busy titles (spinners, progress) change every second: start at
                // most one helper at a time, and none when there are no sessions to match.
                static FETCHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                let pids = self.shared.claude.lock().unwrap().pids();
                if pids.is_empty() {
                    return;
                }
                if FETCHING.swap(true, Ordering::SeqCst) {
                    self.focused_title.clear(); // try this title again next second
                    return;
                }
                let shared = self.shared.clone();
                thread::spawn(move || {
                    // Finished (however this thread ends): the next unknown title may fetch.
                    struct Done;
                    impl Drop for Done {
                        fn drop(&mut self) {
                            FETCHING.store(false, Ordering::SeqCst);
                        }
                    }
                    let _done = Done;
                    let Ok(titles) = crate::claude::fetch_titles(&pids) else { return };
                    let mut sessions = shared.claude.lock().unwrap();
                    sessions.set_titles(&titles);
                    let mut found = sessions.focus_title(&title);
                    // A renamed tab: recognize its session by the text on screen (if
                    // you're still looking at it), and remember the tab's name.
                    if found.is_none() && focused_terminal_title(&shared).as_deref() == Some(title.as_str()) {
                        drop(sessions);
                        let shown = crate::claude::fetch_shown(&pids);
                        sessions = shared.claude.lock().unwrap();
                        if let Ok(Some(pid)) = shown {
                            sessions.set_tab(pid, &title);
                            found = sessions.focus_title(&title);
                        }
                    }
                    let current = found == Some(true);
                    // You may have moved on while the titles were read.
                    let focused = sessions.set_focused(focused_terminal_title(&shared).as_deref());
                    drop(sessions);
                    if current || focused {
                        shared.send(Event::ClaudeChanged);
                    }
                });
            }
        }
    }

    /// Push Claude session states to the slot keys and the summary signal.
    fn sync_claude(&mut self) {
        let mut sessions = self.shared.claude.lock().unwrap();
        if let Err(e) = sessions.save(&crate::claude::state_path()) {
            log!("saving Claude sessions: {e:#}");
        }
        let focused = sessions.focused.clone();
        let slots: Vec<_> = sessions
            .slots
            .iter()
            .map(|s| s.as_ref().map(|s| (s.state, s.since, focused.as_ref() == Some(&s.id))))
            .collect();
        let summary = sessions.summary();
        drop(sessions);
        self.lighting.set_claude(&slots);
        if let Some(sig) = &self.claude_summary {
            let state = match summary {
                None | Some(crate::claude::State::Idle) => "off",
                Some(s) => s.name(),
            };
            // A summary signal without this state just stays as it was.
            let _ = self.lighting.set_signal(sig, state);
        }
    }

    /// Hand the keyboard back (normal mode: media keys work natively again) and exit.
    fn shutdown(&mut self) {
        self.reader_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(kb) = self.kb.take() {
            if let Err(e) = kb.set_mode(Mode::Normal) {
                log!("restoring normal mode: {e:#}");
            }
        }
        crate::tray::remove();
        log!("stopped; keyboard back in normal mode");
        self.quitting = true;
        // Give the IPC reply a moment to go out.
        thread::spawn(|| {
            thread::sleep(Duration::from_millis(250));
            std::process::exit(0);
        });
    }

    fn connect(&mut self) -> Result<()> {
        let api = match self.api.take() {
            Some(mut api) => {
                api.refresh_devices()?;
                api
            }
            None => HidApi::new()?,
        };
        let kb = Keyboard::open(&api)?;
        kb.set_mode(Mode::Driver)?;
        let readers = device::vendor_devices(&api, kb.pid())?;
        let generation = self.reader_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let held_all: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(vec![Vec::new(); readers.len()]));
        for (i, dev) in readers.into_iter().enumerate() {
            let (gen_ref, shared, tx, held_all) =
                (self.reader_gen.clone(), self.shared.clone(), self.tx.clone(), held_all.clone());
            thread::spawn(move || read_special_keys(i, dev, generation, gen_ref, held_all, shared, tx));
        }
        log!("keyboard connected (driver mode)");
        self.kb = Some(kb);
        self.api = Some(api);
        self.last_frame = None;
        self.shared.connected.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Any other key: it's a combo if Fn is down, and it dismisses the cheat sheet.
    fn any_key(&mut self) {
        if self.fn_down_at.is_some() {
            self.fn_combo = true;
        }
        self.cheat_until = None;
    }

    fn disconnect(&mut self, why: &str) {
        if self.kb.take().is_some() {
            log!("keyboard disconnected: {why}");
        }
        self.reader_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.fn_held.store(false, Ordering::Relaxed);
        self.shared.connected.store(false, Ordering::Relaxed);
    }

    /// Render and push a frame; returns how long until the next render is needed.
    fn render_and_send(&mut self) -> Duration {
        let idle = self.shared.idle_secs();
        let p = &self.power;
        let lights_off = self.shared.lights_off.load(Ordering::Relaxed);
        let power = if lights_off
            || p.off_after.is_some_and(|d| idle >= d.as_secs_f32())
        {
            0.0
        } else if p.dim_after.is_some_and(|d| idle >= d.as_secs_f32()) {
            p.dim_brightness
        } else {
            1.0
        };
        let exe = self.shared.fg_exe.read().unwrap().clone();
        let now = Instant::now();
        if self.cheat_until.is_some_and(|u| now >= u) {
            self.cheat_until = None;
        }
        let fn_held = self.cheat_until.is_some();
        let bound: Vec<_> = if self.lighting.wants_bindings(fn_held) {
            let bindings = self.shared.bindings.read().unwrap().clone();
            bindings
                .overlay(&exe, fn_held)
                .into_iter()
                .filter_map(|(input, kind)| Some((self.shared.cell_of(input)?, kind)))
                .collect()
        } else {
            Vec::new()
        };
        let view = View { exe: &exe, fn_held, bound: &bound };
        let (frame, animated) = self.lighting.render(Instant::now(), power, p.keep_signals && !lights_off, &view);
        if let Some(kb) = &self.kb {
            if let Err(e) = send_frame(kb, &frame, self.last_frame.as_ref()) {
                self.disconnect(&format!("{e:#}"));
            } else {
                self.last_frame = Some(frame);
            }
        }
        if animated {
            Duration::from_millis(33)
        } else if let Some(u) = self.cheat_until {
            u.saturating_duration_since(Instant::now()).min(Duration::from_millis(500))
        } else {
            Duration::from_millis(500)
        }
    }

    /// Reload the config if it changed (or `force`). A missing file counts as one change,
    /// so it's reported once, not every second.
    fn maybe_reload(&mut self, force: bool) {
        let m = mtime(&self.config_path);
        if !force && m == self.config_mtime {
            return;
        }
        self.config_mtime = m;
        let result = Config::load(&self.config_path).and_then(|cfg| {
            let b = Bindings::from_config(&cfg, &self.layout)?;
            let l = Lighting::from_config(&cfg, &self.layout)?;
            Ok((cfg, b, l))
        });
        match result {
            Ok((cfg, b, l)) => {
                *self.shared.bindings.write().unwrap() = Arc::new(b);
                let old = std::mem::replace(&mut self.lighting, l);
                self.lighting.adopt_signals(old);
                self.power = cfg.power.clone();
                self.cheat_time = cfg.lighting.fn_overlay_time;
                self.claude_summary = cfg.claude.summary.clone();
                self.claude_keys = cfg.claude.slots.clone();
                self.configure_git(&cfg);
                self.shared.claude.lock().unwrap().configure(cfg.claude.slots.len(), cfg.claude.done_fade);
                self.sync_claude();
                self.last_frame = None;
                log!("config reloaded");
            }
            Err(e) => log!("config error (keeping previous config): {e:#}"),
        }
    }
}

/// The focused window's title (normalized), if it's a Windows Terminal window.
fn focused_terminal_title(shared: &Shared) -> Option<String> {
    let in_terminal = shared.fg_exe.read().unwrap().eq_ignore_ascii_case("windowsterminal.exe");
    in_terminal.then(|| crate::claude::norm_title(&crate::win::window_title(crate::win::foreground())))
}

fn mtime(p: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Upload only the rows that changed, then show the frame.
fn send_frame(kb: &Keyboard, frame: &Frame, last: Option<&Frame>) -> Result<()> {
    let mut changed = false;
    for (r, row) in frame.iter().enumerate() {
        if last.is_none_or(|l| l[r] != *row) {
            kb.set_row(r as u8, 0, row)?;
            changed = true;
        }
    }
    if changed {
        kb.apply_custom()?;
    }
    Ok(())
}

/// Blocking reader for one vendor collection. Combines the held-key lists of all
/// collections and turns changes into Fn state, bound actions and lighting events.
fn read_special_keys(
    idx: usize,
    dev: HidDevice,
    generation: u64,
    current: Arc<AtomicU64>,
    held_all: Arc<Mutex<Vec<Vec<u8>>>>,
    shared: Arc<Shared>,
    tx: Sender<Event>,
) {
    let mut buf = [0u8; 64];
    while current.load(Ordering::SeqCst) == generation {
        let n = match dev.read_timeout(&mut buf, 250) {
            Ok(n) => n,
            Err(_) => {
                if current.load(Ordering::SeqCst) == generation {
                    let _ = tx.send(Event::DeviceLost);
                }
                return;
            }
        };
        let Some(now) = device::parse_held(&buf[..n]) else { continue };
        let mut all = held_all.lock().unwrap();
        let before = std::mem::replace(&mut all[idx], now.clone());
        shared.touch();
        // Fn first, so "Fn+M6" in the same report sees Fn held.
        if now.contains(&FN_CODE) != before.contains(&FN_CODE) {
            shared.fn_held.store(now.contains(&FN_CODE), Ordering::Relaxed);
        }
        for &code in now.iter().filter(|c| !before.contains(c)) {
            let _ = tx.send(Event::Special { code, down: true });
            if code != FN_CODE {
                shared.press(Input::Special(code));
            }
        }
        for &code in before.iter().filter(|c| !now.contains(c)) {
            let _ = tx.send(Event::Special { code, down: false });
            if code != FN_CODE {
                shared.release(Input::Special(code));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_round_trip() {
        let req = Request::Signal { name: "build".into(), state: "ok".into() };
        let line = serde_json::to_string(&Envelope { token: "abc".into(), req: &req }).unwrap();
        assert_eq!(line, r#"{"token":"abc","cmd":"signal","name":"build","state":"ok"}"#);
        let env: Envelope<Request> = serde_json::from_str(&line).unwrap();
        assert_eq!(env.token, "abc");
        assert!(matches!(env.req, Request::Signal { .. }));
        // No token: parses, then gets refused in handle_client.
        let env: Envelope<Request> = serde_json::from_str(r#"{"cmd":"status"}"#).unwrap();
        assert!(env.token.is_empty());
        assert_eq!(new_token().unwrap().len(), 32);
    }
}
