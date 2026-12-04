//! `microrzr`: the command line. The background daemon is `microrzrd` (src/bin).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use hidapi::HidApi;

use microrzr::device::{KeyEvent, Keyboard, Mode, SpecialKeys};
use microrzr::layout::{Layout, parse_color};
use microrzr::{bindings, claude, config, daemon, lighting, service, terminal, win};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Copy microrzr to %LOCALAPPDATA%\Programs\microrzr, start it at login, and start it now
    Install,
    /// Stop starting at login (and stop the daemon)
    Uninstall,
    /// Start the background daemon (no console window)
    Start {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Stop the background daemon and hand the keyboard back to normal mode
    Stop,
    /// Show what the daemon is doing
    Status,
    /// Run the daemon in this console (logs here; Ctrl+C to quit)
    Daemon {
        /// Config file (default: %APPDATA%\microrzr\config.toml)
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Set a signal on the running daemon, e.g. `signal claude waiting` or `signal git off`
    Signal { name: String, state: String },
    /// Claude Code integration (session keys)
    Claude {
        #[command(subcommand)]
        cmd: ClaudeCmd,
    },
    /// Validate a config file without touching the keyboard
    Check {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Show firmware version and current device mode
    Info,
    /// Switch device mode (resets on replug)
    Mode { mode: ModeArg },
    /// Fill every key with one color
    Fill { color: String },
    /// Set individual keys, e.g. `set M1=amber Esc=#ff0000` (others keep the fill color)
    Set {
        assignments: Vec<String>,
        #[arg(long, default_value = "#000020")]
        base: String,
    },
    /// Print special-key events (Fn, M-keys, media keys); requires driver mode
    Listen,
    /// Called by Claude Code's hooks (reads the event from stdin)
    #[command(hide = true)]
    ClaudeHook,
    /// Bring the Windows Terminal tab hosting a process to the front (used internally)
    #[command(hide = true)]
    ClaudeJump { pid: u32 },
    /// Print the console titles of processes as JSON (used internally)
    #[command(hide = true)]
    ClaudeTitles { pids: Vec<u32> },
    /// Print which process the focused terminal tab shows, by screen text, as JSON (used internally)
    #[command(hide = true)]
    ClaudeShown { pids: Vec<u32> },
}

#[derive(Subcommand)]
enum ClaudeCmd {
    /// Add microrzr's hooks to Claude Code's user settings (~/.claude/settings.json)
    Install,
    /// Remove microrzr's hooks from Claude Code's settings
    Uninstall,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Normal,
    Driver,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cmd = match cli.cmd {
        Cmd::Install => return service::install(),
        Cmd::Uninstall => return service::uninstall(),
        Cmd::Start { config } => return service::start(config.as_deref()),
        Cmd::Stop => {
            if service::stop()? {
                println!("Stopped; the keyboard is back in normal mode.");
            } else {
                println!("microrzr is not running.");
            }
            return Ok(());
        }
        Cmd::Status => return print_status(),
        Cmd::Daemon { config } => {
            let path = config.unwrap_or_else(config::Config::default_path);
            println!("Running in this console (Ctrl+C to quit).");
            return daemon::run(path, daemon::Options::default());
        }
        Cmd::Signal { name, state } => return daemon::send_signal(&name, &state),
        Cmd::Claude { cmd: ClaudeCmd::Install } => {
            let exe = service::preferred_cli()?;
            let path = claude::install(&exe)?;
            println!("Added hooks running {} to {}.", exe.display(), path.display());
            println!("New Claude Code sessions will light up their keys (restart running ones).");
            return Ok(());
        }
        Cmd::Claude { cmd: ClaudeCmd::Uninstall } => {
            match claude::uninstall()? {
                Some(p) => println!("Removed microrzr's hooks from {}.", p.display()),
                None => println!("No microrzr hooks found in {}.", claude::settings_path().display()),
            }
            return Ok(());
        }
        Cmd::ClaudeHook => {
            let _ = claude::hook(); // never disturb Claude Code
            return Ok(());
        }
        Cmd::ClaudeTitles { pids } => {
            println!("{}", serde_json::to_string(&terminal::titles(&pids))?);
            return Ok(());
        }
        Cmd::ClaudeShown { pids } => {
            println!("{}", serde_json::to_string(&terminal::shown(&pids))?);
            return Ok(());
        }
        Cmd::ClaudeJump { pid } => {
            let _ = microrzr::log::to_file(&microrzr::log::path());
            if let Err(e) = terminal::jump(pid) {
                microrzr::log!("jump to process {pid} failed: {e:#}");
                std::process::exit(1);
            }
            return Ok(());
        }
        Cmd::Check { config } => {
            let path = config.unwrap_or_else(config::Config::default_path);
            let cfg = config::Config::load(&path)?;
            let layout = Layout::blackwidow_v4();
            let b = bindings::Bindings::from_config(&cfg, &layout)?;
            lighting::Lighting::from_config(&cfg, &layout)?;
            println!("{} OK: {} macros, {} lighting layers", path.display(), b.runtime.macros.len(), cfg.lighting.layers.len());
            return Ok(());
        }
        other => other,
    };

    if service::running() {
        eprintln!("warning: the microrzr daemon is running and will overwrite this (`microrzr stop` first).");
    }
    if win::process_running("RazerAppEngine.exe") {
        eprintln!("warning: Razer Synapse is running and may override these changes.");
    }
    let api = HidApi::new()?;
    let kb = Keyboard::open(&api)?;
    let layout = Layout::blackwidow_v4();
    let (rows, cols) = (layout.matrix.rows as usize, layout.matrix.cols as usize);

    match cmd {
        Cmd::Info => {
            let (major, minor) = kb.firmware()?;
            println!("{}  firmware v{major}.{minor}  mode {:#04x}", layout.device, kb.mode()?);
        }
        Cmd::Mode { mode } => {
            kb.set_mode(match mode {
                ModeArg::Normal => Mode::Normal,
                ModeArg::Driver => Mode::Driver,
            })?;
            println!("mode now {:#04x}", kb.mode()?);
        }
        Cmd::Fill { color } => {
            let c = parse_color(&color)?;
            kb.show_frame(&vec![vec![c; cols]; rows])?;
        }
        Cmd::Set { assignments, base } => {
            let mut frame = vec![vec![parse_color(&base)?; cols]; rows];
            for a in &assignments {
                let (key, color) = a.split_once('=').ok_or_else(|| anyhow::anyhow!("expected KEY=COLOR, got '{a}'"))?;
                let k = layout.key(key)?;
                frame[k.row as usize][k.col as usize] = parse_color(color)?;
            }
            kb.show_frame(&frame)?;
        }
        Cmd::Listen => {
            let mut keys = SpecialKeys::open(&api, kb.pid())?;
            let names = layout.by_code();
            let name = |c: u8| names.get(&c).map_or(format!("{c:#04x}"), |k| k.id.clone());
            println!("Listening for special keys (Ctrl+C to quit)...");
            loop {
                for ev in keys.poll(Duration::from_millis(500))? {
                    match ev {
                        KeyEvent::Down(c) => println!("down {}", name(c)),
                        KeyEvent::Up(c) => println!("up   {}", name(c)),
                    }
                }
            }
        }
        _ => unreachable!("handled above"),
    }
    Ok(())
}

fn print_status() -> Result<()> {
    if !service::running() {
        println!("microrzr is not running. Start it with `microrzr start`.");
        return Ok(());
    }
    let st = daemon::status()?;
    println!("microrzr {} running (pid {})", st.version, st.pid);
    println!("  config    {}", st.config);
    println!("  keyboard  {}", if st.keyboard { "connected" } else { "not found" });
    println!("  lighting  {}", if st.lights { "on" } else { "off (tray)" });
    println!("  focused   {}", st.focused);
    if !st.signals.is_empty() {
        let s: Vec<String> = st.signals.iter().map(|(n, v)| format!("{n}={v}")).collect();
        println!("  signals   {}", s.join(", "));
    }
    if st.sessions.is_empty() {
        println!("  claude    no sessions");
    }
    for s in &st.sessions {
        let pid = s.pid.map_or("?".into(), |p| p.to_string());
        let mark = if s.current { "*" } else { " " };
        let front = if s.focused { "  (in front)" } else { "" };
        println!("  claude   {mark}{} [{}] {:<8} pid {:<6} {}{front}", s.slot, s.key, s.state, pid, s.cwd);
    }
    Ok(())
}
