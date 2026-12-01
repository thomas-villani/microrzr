//! The background service: owns the keyboard, renders lighting, runs bindings, serves signals.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use hidapi::{HidApi, HidDevice};
use serde::{Deserialize, Serialize};

use crate::bindings::{Bindings, FN_CODE, Input};
use crate::config::{Config, Power};
use crate::device::{self, Keyboard, Mode};
use crate::input::{self, Event, Shared};
use crate::layout::Layout;
use crate::lighting::{Frame, Lighting, View};

pub const IPC_ADDR: &str = "127.0.0.1:47321";

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub signal: String,
    pub state: String,
}

#[derive(Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Send a signal to the running daemon.
pub fn send_signal(name: &str, state: &str) -> Result<()> {
    let mut stream = TcpStream::connect_timeout(&IPC_ADDR.parse()?, Duration::from_millis(500))
        .context("microrzr daemon is not running")?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let req = serde_json::to_string(&Request { signal: name.into(), state: state.into() })?;
    writeln!(stream, "{req}")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let resp: Response = serde_json::from_str(&line).context("bad reply from daemon")?;
    match resp.error {
        None => Ok(()),
        Some(e) => anyhow::bail!(e),
    }
}

pub fn run(config_path: PathBuf) -> Result<()> {
    let layout = Arc::new(Layout::blackwidow_v4());
    let cfg = Config::load(&config_path)?;
    let bindings = Bindings::from_config(&cfg, &layout)?;
    let lighting = Lighting::from_config(&cfg, &layout)?;

    if crate::win::process_running("RazerAppEngine.exe") {
        eprintln!("warning: Razer Synapse is running; it will fight microrzr over the keyboard.");
    }

    let shown_path = config_path.display().to_string();
    let (tx, rx) = mpsc::channel();
    let gestures = crate::gestures::start(tx.clone());
    let shared = Shared::init(bindings, &layout, tx.clone(), gestures);
    serve_ipc(tx.clone())?;

    let engine_shared = shared.clone();
    thread::Builder::new().name("engine".into()).spawn(move || {
        let cheat_time = cfg.lighting.fn_overlay_time;
        let mut engine = Engine::new(config_path, cfg.power, layout, lighting, engine_shared, tx);
        engine.cheat_time = cheat_time;
        engine.run(rx);
    })?;

    println!("microrzr running (config: {shown_path}). Ctrl+C to quit.");
    input::run_message_loop()
}

fn serve_ipc(tx: Sender<Event>) -> Result<()> {
    let listener = TcpListener::bind(IPC_ADDR).with_context(|| format!("binding {IPC_ADDR} (already running?)"))?;
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            thread::spawn(move || {
                let _ = handle_client(stream, tx);
            });
        }
    });
    Ok(())
}

fn handle_client(stream: TcpStream, tx: Sender<Event>) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let resp = match serde_json::from_str::<Request>(&line) {
        Ok(req) => {
            let (reply_tx, reply_rx) = mpsc::channel();
            tx.send(Event::Signal { name: req.signal, state: req.state, reply: reply_tx })?;
            match reply_rx.recv_timeout(Duration::from_secs(2)) {
                Ok(Ok(())) => Response { ok: true, error: None },
                Ok(Err(e)) => Response { ok: false, error: Some(e) },
                Err(_) => Response { ok: false, error: Some("daemon did not answer".into()) },
            }
        }
        Err(e) => Response { ok: false, error: Some(format!("bad request: {e}")) },
    };
    writeln!(&stream, "{}", serde_json::to_string(&resp)?)?;
    Ok(())
}

struct Engine {
    config_path: PathBuf,
    config_mtime: Option<SystemTime>,
    power: Power,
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
}

const FN_TAP_MAX: Duration = Duration::from_millis(600);

impl Engine {
    fn new(
        config_path: PathBuf,
        power: Power,
        layout: Arc<Layout>,
        lighting: Lighting,
        shared: Arc<Shared>,
        tx: Sender<Event>,
    ) -> Self {
        let config_mtime = mtime(&config_path);
        Self {
            config_path,
            config_mtime,
            power,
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
            cheat_time: Duration::from_secs(4),
        }
    }

    fn run(&mut self, rx: Receiver<Event>) {
        let mut next_connect = Instant::now();
        let mut next_reload_check = Instant::now();
        let mut next_frame = Instant::now();
        loop {
            let now = Instant::now();
            if self.kb.is_none() && now >= next_connect {
                if let Err(e) = self.connect() {
                    eprintln!("keyboard: {e:#} (retrying)");
                    next_connect = now + Duration::from_secs(3);
                }
            }
            if now >= next_reload_check {
                self.maybe_reload();
                next_reload_check = now + Duration::from_secs(1);
            }
            if now >= next_frame {
                next_frame = now + self.render_and_send();
            }

            let wait = next_frame.min(next_reload_check).saturating_duration_since(Instant::now());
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
            Event::Signal { name, state, reply } => {
                let r = self.lighting.set_signal(&name, &state).map_err(|e| format!("{e:#}"));
                let _ = reply.send(r);
            }
            Event::DeviceLost => self.disconnect("device lost"),
            Event::FocusChanged => {} // re-rendered right after any event
        }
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
        println!("keyboard connected (driver mode)");
        self.kb = Some(kb);
        self.api = Some(api);
        self.last_frame = None;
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
            eprintln!("keyboard disconnected: {why}");
        }
        self.reader_gen.fetch_add(1, Ordering::SeqCst);
        self.shared.fn_held.store(false, Ordering::Relaxed);
    }

    /// Render and push a frame; returns how long until the next render is needed.
    fn render_and_send(&mut self) -> Duration {
        let idle = self.shared.idle_secs();
        let p = &self.power;
        let power = if p.off_after.is_some_and(|d| idle >= d.as_secs_f32()) {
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
        let (frame, animated) = self.lighting.render(Instant::now(), power, p.keep_signals, &view);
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

    fn maybe_reload(&mut self) {
        let m = mtime(&self.config_path);
        if m == self.config_mtime {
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
                self.power = cfg.power;
                self.cheat_time = cfg.lighting.fn_overlay_time;
                self.last_frame = None;
                println!("config reloaded");
            }
            Err(e) => eprintln!("config error (keeping previous config): {e:#}"),
        }
    }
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
