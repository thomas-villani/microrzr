//! `microrzrd`: the background daemon. No console window; logs to
//! %APPDATA%\microrzr\microrzr.log and shows a notification-area icon.

#![windows_subsystem = "windows"]

use std::path::PathBuf;

use microrzr::{config, daemon, log, service};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut config = None;
    while let Some(a) = args.next() {
        if a == "--config" {
            config = args.next().map(PathBuf::from);
        }
    }
    let config = config.unwrap_or_else(config::Config::default_path);
    let _ = log::to_file(&log::path());
    if std::env::var_os(daemon::RESTARTED_ENV).is_some() {
        // Restarted after a crash: the old process may still be exiting.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while service::running() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    if service::running() {
        microrzr::log!("already running; exiting");
        return;
    }
    if let Err(e) = daemon::run(config, daemon::Options { tray: true }) {
        microrzr::log!("fatal: {e:#}");
        let text = HSTRING::from(format!("microrzr couldn't start:\n\n{e:#}\n\nSee {}", log::path().display()));
        unsafe {
            MessageBoxW(None, &text, w!("microrzr"), MB_OK | MB_ICONERROR);
        }
    }
}
