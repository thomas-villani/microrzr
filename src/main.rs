mod bindings;
mod config;
mod daemon;
mod device;
mod gestures;
mod input;
mod keys;
mod layout;
mod lighting;
mod macros;
mod prompt;
mod win;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use hidapi::HidApi;

use device::{KeyEvent, Keyboard, Mode, SpecialKeys};
use layout::{Layout, parse_color};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the background service (lighting, bindings, signals)
    Daemon {
        /// Config file (default: %APPDATA%\microrzr\config.toml)
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Set a signal on the running daemon, e.g. `signal claude waiting` or `signal git off`
    Signal { name: String, state: String },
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
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Normal,
    Driver,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Daemon { config } => return daemon::run(config.unwrap_or_else(config::Config::default_path)),
        Cmd::Signal { name, state } => return daemon::send_signal(&name, &state),
        Cmd::Check { config } => {
            let path = config.unwrap_or_else(config::Config::default_path);
            let cfg = config::Config::load(&path)?;
            let layout = Layout::blackwidow_v4();
            let b = bindings::Bindings::from_config(&cfg, &layout)?;
            lighting::Lighting::from_config(&cfg, &layout)?;
            println!("{} OK: {} macros, {} lighting layers", path.display(), b.runtime.macros.len(), cfg.lighting.layers.len());
            return Ok(());
        }
        _ => {}
    }
    if synapse_running() {
        eprintln!("warning: Razer Synapse is running and may override these changes.");
    }
    let api = HidApi::new()?;
    let kb = Keyboard::open(&api)?;
    let layout = Layout::blackwidow_v4();
    let (rows, cols) = (layout.matrix.rows as usize, layout.matrix.cols as usize);

    match cli.cmd {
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
        Cmd::Daemon { .. } | Cmd::Signal { .. } | Cmd::Check { .. } => unreachable!("handled above"),
    }
    Ok(())
}

fn synapse_running() -> bool {
    win::process_running("RazerAppEngine.exe")
}
