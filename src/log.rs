//! Minimal logging: timestamped lines to stderr and, for the background daemon, a file.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

struct LogFile {
    path: PathBuf,
    file: File,
    size: u64,
}

static FILE: OnceLock<Mutex<LogFile>> = OnceLock::new();

/// The log is moved to `.log.old` (replacing the previous one) when it passes this size.
const MAX_SIZE: u64 = 1024 * 1024;

pub fn path() -> PathBuf {
    crate::config::app_dir().join("microrzr.log")
}

fn open(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// Also write log lines to `path`.
pub fn to_file(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = open(path)?;
    let size = file.metadata().map_or(0, |m| m.len());
    let _ = FILE.set(Mutex::new(LogFile { path: path.to_path_buf(), file, size }));
    Ok(())
}

pub fn write(args: std::fmt::Arguments) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {args}\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    // No console (background daemon) is fine: stderr writes are simply dropped.
    let _ = std::io::stderr().write_all(line.as_bytes());
    let Some(f) = FILE.get() else { return };
    // Logging must work even after a panic elsewhere (the panic hook logs).
    let mut f = f.lock().unwrap_or_else(PoisonError::into_inner);
    if f.size > MAX_SIZE {
        let old = f.path.with_extension("log.old");
        // Rust opens files with FILE_SHARE_DELETE, so it can be renamed while open.
        if std::fs::rename(&f.path, &old).is_ok() {
            if let Ok(fresh) = open(&f.path) {
                f.file = fresh;
            }
        }
        f.size = 0; // even if that failed: don't retry on every line
    }
    if f.file.write_all(line.as_bytes()).is_ok() {
        f.size += line.len() as u64;
    }
}

/// `log!("keyboard connected")` — like `eprintln!`, with a timestamp and the log file.
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::write(format_args!($($t)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_while_running() {
        let dir = std::env::temp_dir().join(format!("microrzr-logtest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.log");
        std::fs::write(&path, vec![b'x'; MAX_SIZE as usize + 1]).unwrap();
        to_file(&path).unwrap();
        crate::log!("after rotation");
        let fresh = std::fs::read_to_string(&path).unwrap();
        assert!(fresh.ends_with("after rotation\n") && fresh.len() < 100, "{fresh:?}");
        assert_eq!(std::fs::metadata(dir.join("t.log.old")).unwrap().len(), MAX_SIZE + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
