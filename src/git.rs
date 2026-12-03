//! The git status of the repo you're working in, as a signal.
//!
//! "The repo you're working in" is the folder of the Claude Code session you used last
//! (see `Sessions::current`). A background thread runs `git status` there every few
//! seconds (and right away when the session changes) and reports the most important
//! state: conflict > dirty > ahead (unpushed commits) > clean. Outside a repo, or with
//! no current session, the signal is off.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use crate::input::{Event, Shared};

pub const STATES: [&str; 4] = ["conflict", "dirty", "ahead", "clean"];

/// Read `git status --porcelain=v2 --branch` output.
pub fn parse(out: &str) -> &'static str {
    let (mut dirty, mut ahead) = (false, false);
    for line in out.lines() {
        if line.starts_with("u ") {
            return "conflict";
        }
        if line.starts_with("1 ") || line.starts_with("2 ") || line.starts_with("? ") {
            dirty = true;
        }
        if let Some(ab) = line.strip_prefix("# branch.ab ") {
            // "+<ahead> -<behind>"
            ahead = ab.split_whitespace().next().and_then(|a| a.trim_start_matches('+').parse::<u32>().ok()).is_some_and(|n| n > 0);
        }
    }
    if dirty {
        "dirty"
    } else if ahead {
        "ahead"
    } else {
        "clean"
    }
}

/// The state of the repo containing `dir`, or None if it isn't in one.
pub fn status(dir: &str, untracked: bool) -> Option<&'static str> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = Command::new("git")
        // fsmonitor would run a program named in the repo's own config.
        .args(["-c", "core.fsmonitor=false", "-C", dir, "status", "--porcelain=v2", "--branch"])
        .arg(if untracked { "--untracked-files=normal" } else { "--untracked-files=no" })
        // Never take the index lock in the background (it would fail your own git commands).
        .env("GIT_OPTIONAL_LOCKS", "0")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| parse(&String::from_utf8_lossy(&out.stdout)))
}

/// Watch the current session's repo; sends `Event::Git` when its state changes.
/// The interval comes from `shared.git_interval_ms` (0: off), so config reloads apply.
pub fn start(shared: Arc<Shared>) {
    thread::Builder::new()
        .name("git".into())
        .spawn(move || {
            let mut last: (Option<String>, Option<&'static str>) = (None, None);
            let mut next = Instant::now();
            loop {
                thread::sleep(Duration::from_millis(500));
                let interval = shared.git_interval_ms.load(Ordering::Relaxed);
                if interval == 0 {
                    last = (None, None);
                    continue;
                }
                let dir = shared.claude.lock().unwrap().current_cwd();
                if dir == last.0 && Instant::now() < next {
                    continue;
                }
                next = Instant::now() + Duration::from_millis(interval);
                let untracked = shared.git_untracked.load(Ordering::Relaxed);
                let state = dir.as_deref().and_then(|d| status(d, untracked));
                if (dir.as_ref(), state) != (last.0.as_ref(), last.1) {
                    if state != last.1 {
                        shared.send(Event::Git(state));
                    }
                    last = (dir, state);
                }
            }
        })
        .expect("starting the git thread");
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn states() {
        let head = "# branch.oid abc\n# branch.head main\n# branch.upstream origin/main\n";
        assert_eq!(parse(&format!("{head}# branch.ab +0 -0\n")), "clean");
        assert_eq!(parse(&format!("{head}# branch.ab +2 -0\n")), "ahead");
        assert_eq!(parse(&format!("{head}# branch.ab +0 -3\n")), "clean");
        assert_eq!(parse(&format!("{head}# branch.ab +2 -0\n1 .M N... 100644 100644 100644 a b src/x.rs\n")), "dirty");
        assert_eq!(parse(&format!("{head}? new.txt\n")), "dirty");
        assert_eq!(parse(&format!("{head}1 .M N... a\nu UU N... 1 2 3 4 a b c f.rs\n")), "conflict");
        assert_eq!(parse("# branch.oid (initial)\n# branch.head main\n"), "clean");
    }
}
