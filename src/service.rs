//! Running in the background: install (copy binaries + start at login), start, stop, status.
//!
//! Windows: the binaries go to %LOCALAPPDATA%\Programs\microrzr and a per-user "Run"
//! registry entry starts `microrzrd.exe` (no console window) at login. No admin rights.
//! (Linux/macOS, later: a systemd user service / a LaunchAgent.)

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
use windows::core::{HSTRING, w};

use crate::daemon::{self, Request};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "microrzr";
pub const CLI_EXE: &str = "microrzr.exe";
pub const DAEMON_EXE: &str = "microrzrd.exe";

/// Where `install` puts the binaries.
pub fn install_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Programs").join("microrzr")
}

fn sibling(name: &str) -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let path = exe.with_file_name(name);
    if !path.exists() {
        bail!("{} not found next to {}", name, exe.display());
    }
    Ok(path)
}

/// The command-line binary (for helpers the daemon starts).
pub fn cli_exe() -> Result<PathBuf> {
    sibling(CLI_EXE)
}

/// The installed CLI if there is one, else this one (for Claude Code's hook command).
pub fn preferred_cli() -> Result<PathBuf> {
    let installed = install_dir().join(CLI_EXE);
    if installed.exists() { Ok(installed) } else { cli_exe() }
}

pub fn running() -> bool {
    daemon::request(&Request::Status, Duration::from_millis(300)).is_ok()
}

fn wait_until(timeout: Duration, f: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if f() {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Start `daemon_exe` in the background and wait for it to answer.
pub fn start_with(daemon_exe: &Path, config: Option<&Path>) -> Result<()> {
    if running() {
        let st = daemon::status()?;
        println!("microrzr is already running (pid {}).", st.pid);
        return Ok(());
    }
    let mut cmd = Command::new(daemon_exe);
    if let Some(c) = config {
        cmd.arg("--config").arg(c);
    }
    // Don't share our console handles: the daemon logs to its file. Our own std handles
    // must not be inherited either, or a caller capturing our output (a pipe) would wait
    // for the daemon to exit.
    for std in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            if let Ok(h) = GetStdHandle(std) {
                let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            }
        }
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.spawn().with_context(|| format!("starting {}", daemon_exe.display()))?;
    if !wait_until(Duration::from_secs(5), running) {
        bail!("the daemon didn't come up; see {}", crate::log::path().display());
    }
    let st = daemon::status()?;
    println!(
        "microrzr started (pid {}, keyboard {}).",
        st.pid,
        if st.keyboard { "connected" } else { "not found yet" }
    );
    Ok(())
}

pub fn start(config: Option<&Path>) -> Result<()> {
    start_with(&sibling(DAEMON_EXE)?, config)
}

pub fn stop() -> Result<bool> {
    if !running() {
        return Ok(false);
    }
    daemon::request(&Request::Quit, Duration::from_millis(500))?;
    if !wait_until(Duration::from_secs(3), || !running()) {
        bail!("the daemon didn't stop");
    }
    // The port closes slightly before the process is gone; let it release its files.
    thread::sleep(Duration::from_millis(300));
    Ok(true)
}

fn set_run_entry(command: &str) -> Result<()> {
    let data: Vec<u16> = command.encode_utf16().chain([0]).collect();
    let err = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_KEY),
            &HSTRING::from(RUN_VALUE),
            REG_SZ.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        )
    };
    err.ok().context("writing the startup registry entry")
}

fn delete_run_entry() -> Result<bool> {
    let err = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), w!("microrzr")) };
    if err == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    err.ok().context("removing the startup registry entry")?;
    Ok(true)
}

/// The user guide's start page next to this executable, if it was built.
pub fn guide() -> Option<PathBuf> {
    let page = std::env::current_exe().ok()?.with_file_name("docs").join("index.html");
    page.exists().then_some(page)
}

fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Replace the installed user guide with the one next to this executable.
fn install_guide(dir: &Path) -> Result<()> {
    let Some(src) = guide().and_then(|p| p.parent().map(Path::to_path_buf)) else {
        println!("No user guide to install (it wasn't built).");
        return Ok(());
    };
    let dst = dir.join("docs");
    if src != dst {
        if dst.exists() {
            std::fs::remove_dir_all(&dst)?; // pages that no longer exist
        }
        copy_dir(&src, &dst)?;
    }
    Ok(())
}

/// Copy the binaries to the install dir, start at login, and (re)start the daemon.
/// Running it again upgrades in place.
pub fn install() -> Result<()> {
    let dir = install_dir();
    std::fs::create_dir_all(&dir)?;
    let was_running = stop()?;
    if was_running {
        println!("Stopped the running daemon.");
    }
    for name in [CLI_EXE, DAEMON_EXE] {
        let src = sibling(name)?;
        let dst = dir.join(name);
        if src != dst {
            std::fs::copy(&src, &dst).with_context(|| format!("copying {} to {}", src.display(), dst.display()))?;
        }
    }
    if let Err(e) = install_guide(&dir) {
        println!("Couldn't install the user guide: {e:#}");
    }
    let daemon_exe = dir.join(DAEMON_EXE);
    set_run_entry(&format!("\"{}\"", daemon_exe.display()))?;
    println!("Installed to {}; it will start at login.", dir.display());
    start_with(&daemon_exe, None)?;

    let norm = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let on_path = std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| norm(&d) == norm(&dir)));
    if !on_path {
        println!("Tip: add {} to your PATH to run `microrzr` from anywhere.", dir.display());
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    if stop()? {
        println!("Stopped the daemon; the keyboard is back in normal mode.");
    }
    if delete_run_entry()? {
        println!("Removed the startup entry.");
    } else {
        println!("No startup entry to remove.");
    }
    println!(
        "Binaries are still in {} and your config in {} (delete them if you like).",
        install_dir().display(),
        crate::config::app_dir().display()
    );
    Ok(())
}
