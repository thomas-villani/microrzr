//! Minimal logging: timestamped lines to stderr and, for the background daemon, a file.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

static FILE: OnceLock<Mutex<File>> = OnceLock::new();

const MAX_SIZE: u64 = 1024 * 1024;

pub fn path() -> PathBuf {
    crate::config::app_dir().join("microrzr.log")
}

/// Also write log lines to `path` (rotated to `.old` once it passes 1 MB).
pub fn to_file(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_SIZE) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    let f = OpenOptions::new().create(true).append(true).open(path)?;
    let _ = FILE.set(Mutex::new(f));
    Ok(())
}

pub fn write(args: std::fmt::Arguments) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {args}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    // No console (background daemon) is fine: stderr writes are simply dropped.
    let _ = writeln!(std::io::stderr(), "{line}");
    if let Some(f) = FILE.get() {
        let _ = writeln!(f.lock().unwrap(), "{line}");
    }
}

/// `log!("keyboard connected")` — like `eprintln!`, with a timestamp and the log file.
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::write(format_args!($($t)*)) };
}
