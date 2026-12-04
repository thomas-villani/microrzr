//! Claude Code sessions on the keyboard: one key per session showing whether Claude is
//! working, waiting for you, or done.
//!
//! Claude Code runs `microrzr claude-hook` on session events (configured in its
//! settings.json by `microrzr claude install`). The hook forwards the event to the
//! daemon, which assigns sessions to slot keys and lights them.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::daemon::{self, Request};
use crate::input::{self, Event};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Idle,
    Working,
    Waiting,
    Done,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Working => "working",
            State::Waiting => "waiting",
            State::Done => "done",
        }
    }

    fn priority(self) -> u8 {
        match self {
            State::Idle => 0,
            State::Done => 1,
            State::Working => 2,
            State::Waiting => 3,
        }
    }
}

/// What the hook sends the daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookEvent {
    pub session: String,
    pub event: String,
    #[serde(default)]
    pub cwd: String,
    /// The Claude Code process (for liveness checks and jumping to its terminal tab).
    #[serde(default)]
    pub pid: Option<u32>,
    /// Notification events: permission_prompt, idle_prompt, ...
    #[serde(default)]
    pub notification: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub cwd: String,
    pub pid: Option<u32>,
    pub state: State,
    pub since: Instant,
    /// Terminal title, normalized (see `norm_title`).
    pub title: String,
    /// The name of its renamed tab, once recognized by screen text (normalized).
    pub tab: String,
}

/// Claude Code prefixes its title with a spinner that changes; compare the rest.
pub fn norm_title(t: &str) -> String {
    t.trim_start_matches(|c: char| !c.is_alphanumeric()).trim().to_string()
}

pub struct Sessions {
    pub slots: Vec<Option<Session>>,
    done_fade: Duration,
    next_liveness: Instant,
    /// What was last written to the state file (to skip identical writes).
    saved: String,
    /// The session you used last (typed into, started, jumped to, or focused): its id.
    pub current: Option<String>,
    /// The session whose terminal tab is in front right now: its id.
    pub focused: Option<String>,
}

/// A session as kept in the state file across daemon restarts.
#[derive(Serialize, Deserialize)]
struct Saved {
    slot: usize,
    id: String,
    cwd: String,
    pid: u32,
    state: State,
    /// Unix seconds.
    since: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    tab: String,
    #[serde(default)]
    current: bool,
}

/// Where the daemon keeps the sessions between restarts (upgrades, reloads, logins).
pub fn state_path() -> PathBuf {
    crate::config::app_dir().join("claude-sessions.json")
}

impl Sessions {
    pub fn new(slots: usize, done_fade: Duration) -> Self {
        Self { slots: vec![None; slots], done_fade, next_liveness: Instant::now(), saved: String::new(), current: None, focused: None }
    }

    fn snapshot(&self) -> String {
        let now = (SystemTime::now(), Instant::now());
        let saved: Vec<Saved> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(slot, s)| {
                let s = s.as_ref()?;
                let since = now.0 - now.1.duration_since(s.since);
                Some(Saved {
                    slot,
                    id: s.id.clone(),
                    cwd: s.cwd.clone(),
                    pid: s.pid?,
                    state: s.state,
                    since: since.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                    title: s.title.clone(),
                    tab: s.tab.clone(),
                    current: self.current.as_ref() == Some(&s.id),
                })
            })
            .collect();
        serde_json::to_string_pretty(&saved).unwrap_or_default()
    }

    /// Write the sessions to `path` if they changed since the last write.
    pub fn save(&mut self, path: &Path) -> Result<()> {
        let snap = self.snapshot();
        if snap != self.saved {
            crate::config::write_atomic(path, &snap).with_context(|| format!("writing {}", path.display()))?;
            self.saved = snap;
        }
        Ok(())
    }

    /// Bring back the sessions saved by a previous daemon whose Claude Code process is
    /// still running. "Working" becomes idle: the turn may have ended while we were
    /// away (the next hook event corrects it). Returns how many came back.
    pub fn restore(&mut self, path: &Path, alive: impl Fn(u32) -> bool) -> usize {
        let Ok(text) = std::fs::read_to_string(path) else { return 0 };
        let Ok(saved) = serde_json::from_str::<Vec<Saved>>(&text) else { return 0 };
        let now = (SystemTime::now(), Instant::now());
        let mut n = 0;
        for s in saved {
            if s.slot >= self.slots.len() || self.slots[s.slot].is_some() || !alive(s.pid) {
                continue;
            }
            let age = now.0.duration_since(UNIX_EPOCH + Duration::from_secs(s.since)).unwrap_or_default();
            if s.current {
                self.current = Some(s.id.clone());
            }
            self.slots[s.slot] = Some(Session {
                id: s.id,
                cwd: s.cwd,
                pid: Some(s.pid),
                state: if s.state == State::Working { State::Idle } else { s.state },
                since: now.1.checked_sub(age).unwrap_or(now.1),
                title: s.title,
                tab: s.tab,
            });
            n += 1;
        }
        self.saved = text;
        n
    }

    /// Apply a new config, keeping the sessions that still fit.
    pub fn configure(&mut self, slots: usize, done_fade: Duration) {
        self.slots.resize(slots, None);
        self.done_fade = done_fade;
    }

    /// Update from a hook event; returns whether anything visible changed.
    pub fn handle(&mut self, ev: &HookEvent, now: Instant) -> bool {
        if ev.event == "SessionEnd" {
            return self.remove(|s| s.id == ev.session);
        }
        let next = match ev.event.as_str() {
            "SessionStart" => Some(State::Idle),
            "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "PreCompact" => Some(State::Working),
            "Stop" => Some(State::Done),
            "PermissionRequest" => Some(State::Waiting),
            "Notification" => match ev.notification.as_deref() {
                // Reminder after ~60 s at the prompt: nothing new (but if we still
                // think it's working, it was interrupted).
                Some("idle_prompt") => None,
                Some(_) => Some(State::Waiting),
                None => ev.message.as_deref().is_some_and(|m| m.contains("permission")).then_some(State::Waiting),
            },
            _ => None,
        };
        let slot = match self.find(ev) {
            Some(i) => i,
            None => match self.slots.iter().position(Option::is_none) {
                Some(i) => {
                    self.slots[i] = Some(Session {
                        id: ev.session.clone(),
                        cwd: ev.cwd.clone(),
                        pid: ev.pid,
                        state: State::Idle,
                        since: now,
                        title: String::new(),
                        tab: String::new(),
                    });
                    i
                }
                None => return false, // more sessions than keys
            },
        };
        let s = self.slots[slot].as_mut().unwrap();
        if self.current.as_ref() == Some(&s.id) || matches!(ev.event.as_str(), "SessionStart" | "UserPromptSubmit") {
            self.current = Some(ev.session.clone()); // follows /clear's new id too
        }
        if self.focused.as_ref() == Some(&s.id) {
            self.focused = Some(ev.session.clone());
        }
        s.id = ev.session.clone();

        if !ev.cwd.is_empty() {
            s.cwd = ev.cwd.clone();
        }
        s.pid = ev.pid.or(s.pid);
        let next = match next {
            Some(n) => n,
            None if ev.notification.as_deref() == Some("idle_prompt") && s.state == State::Working => State::Idle,
            None => return true,
        };
        if s.state != next {
            s.state = next;
            s.since = now;
        }
        true
    }

    /// Same session, or a new session id in the same Claude Code process (/clear, /resume).
    fn find(&self, ev: &HookEvent) -> Option<usize> {
        let by_id = self.slots.iter().position(|s| s.as_ref().is_some_and(|s| s.id == ev.session));
        by_id.or_else(|| {
            let pid = ev.pid?;
            self.slots.iter().position(|s| s.as_ref().is_some_and(|s| s.pid == Some(pid)))
        })
    }

    fn remove(&mut self, pred: impl Fn(&Session) -> bool) -> bool {
        let mut changed = false;
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(&pred) {
                if self.current.as_ref() == slot.as_ref().map(|s| &s.id) {
                    self.current = None;
                }
                if self.focused.as_ref() == slot.as_ref().map(|s| &s.id) {
                    self.focused = None;
                }
                *slot = None;
                changed = true;
            }
        }
        changed
    }

    /// Time-based changes: "done" fades to idle; sessions whose process died are freed.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for s in self.slots.iter_mut().flatten() {
            if s.state == State::Done && now.duration_since(s.since) >= self.done_fade {
                s.state = State::Idle;
                s.since = now;
                changed = true;
            }
        }
        if now >= self.next_liveness {
            self.next_liveness = now + Duration::from_secs(5);
            changed |= self.remove(|s| s.pid.is_some_and(|p| !crate::win::pid_alive(p)));
        }
        changed
    }

    /// The folder of the session you used last.
    pub fn current_cwd(&self) -> Option<String> {
        let id = self.current.as_ref()?;
        self.slots.iter().flatten().find(|s| &s.id == id).map(|s| s.cwd.clone()).filter(|c| !c.is_empty())
    }

    /// A terminal window titled `title` is focused: the session it shows (see `by_title`)
    /// becomes current.
    /// None: no session matches (titles may be stale); otherwise whether the current
    /// session changed. Ambiguous matches change nothing.
    pub fn focus_title(&mut self, title: &str) -> Option<bool> {
        let id = match self.by_title(title) {
            Ok(id) => id,
            Err(0) => return None,
            Err(_) => return Some(false),
        };
        if self.current.as_ref() == Some(&id) {
            return Some(false);
        }
        self.current = Some(id);
        Some(true)
    }

    /// Note which session's terminal tab is in front, from the focused terminal's title
    /// (None: no terminal is focused). Returns whether that changed.
    pub fn set_focused(&mut self, title: Option<&str>) -> bool {
        let id = title.and_then(|t| self.by_title(t).ok());
        if self.focused == id {
            return false;
        }
        self.focused = id;
        true
    }

    /// The session shown in a terminal titled `title`: by its terminal title or its
    /// renamed tab's recognized name, or else by its folder's name. Err(n): n sessions
    /// match, not one.
    fn by_title(&self, title: &str) -> Result<String, usize> {
        let t = norm_title(title);
        if t.is_empty() {
            return Err(0);
        }
        let squash = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
        let folder = |s: &Session| squash(s.cwd.rsplit(['\\', '/']).find(|p| !p.is_empty()).unwrap_or(""));
        let by_title: Vec<&Session> = self.slots.iter().flatten().filter(|s| s.title == t || s.tab == t).collect();
        let found = if by_title.is_empty() {
            let name = squash(&t);
            self.slots.iter().flatten().filter(|s| !name.is_empty() && folder(s) == name).collect()
        } else {
            by_title
        };
        match found.as_slice() {
            [s] => Ok(s.id.clone()),
            _ => Err(found.len()),
        }
    }

    /// Sessions' Claude Code processes (to read their terminal titles).
    pub fn pids(&self) -> Vec<u32> {
        self.slots.iter().flatten().filter_map(|s| s.pid).collect()
    }

    /// The renamed tab titled `title` shows the session of process `pid` (recognized by
    /// its screen text): remember that name for it, and only for it.
    pub fn set_tab(&mut self, pid: u32, title: &str) {
        let t = norm_title(title);
        for s in self.slots.iter_mut().flatten() {
            if s.pid == Some(pid) {
                s.tab = t.clone();
            } else if s.tab == t {
                s.tab.clear();
            }
        }
    }

    pub fn set_titles(&mut self, titles: &[(u32, String)]) {
        for s in self.slots.iter_mut().flatten() {
            if let Some((_, t)) = titles.iter().find(|(p, _)| Some(*p) == s.pid) {
                s.title = norm_title(t);
            }
        }
    }

    /// You looked at this session: it becomes current, and "done" becomes idle.
    pub fn seen(&mut self, slot: usize) -> bool {
        if let Some(Some(s)) = self.slots.get(slot) {
            self.current = Some(s.id.clone());
        }
        match self.slots.get_mut(slot) {
            Some(Some(s)) if s.state == State::Done => {
                s.state = State::Idle;
                s.since = Instant::now();
                true
            }
            _ => false,
        }
    }

    /// The most urgent state across sessions (None without sessions).
    pub fn summary(&self) -> Option<State> {
        self.slots.iter().flatten().map(|s| s.state).max_by_key(|s| s.priority())
    }
}

// ------------------------------------------------------------------ the hook

/// Entry point for `microrzr claude-hook`: forward Claude Code's event to the daemon.
/// Never fails loudly and prints nothing: hook output can end up in Claude's context.
pub fn hook() -> Result<()> {
    if !daemon::is_running() {
        return Ok(());
    }
    let mut input = String::new();
    std::io::stdin().take(1 << 20).read_to_string(&mut input)?;
    let v: Value = serde_json::from_str(&input).context("hook input is not JSON")?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let ev = HookEvent {
        session: s("session_id").context("no session_id")?,
        event: s("hook_event_name").context("no hook_event_name")?,
        cwd: s("cwd").unwrap_or_default(),
        pid: crate::win::ancestor_named("claude.exe"),
        notification: s("notification_type"),
        message: s("message"),
    };
    let _ = daemon::request(&Request::Claude(ev), Duration::from_millis(300));
    Ok(())
}

/// The terminal titles of these Claude Code processes, read by a helper process
/// (`microrzr claude-titles`), since reading one means attaching to its console.
pub fn fetch_titles(pids: &[u32]) -> Result<Vec<(u32, String)>> {
    const DETACHED_PROCESS: u32 = 0x8;
    let out = Command::new(crate::service::cli_exe()?)
        .arg("claude-titles")
        .args(pids.iter().map(u32::to_string))
        .creation_flags(DETACHED_PROCESS)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("starting the title helper")?;
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Which of these Claude Code processes the focused terminal tab shows, by screen text,
/// read by a helper process (`microrzr claude-shown`) like `fetch_titles`.
pub fn fetch_shown(pids: &[u32]) -> Result<Option<u32>> {
    const DETACHED_PROCESS: u32 = 0x8;
    let out = Command::new(crate::service::cli_exe()?)
        .arg("claude-shown")
        .args(pids.iter().map(u32::to_string))
        .creation_flags(DETACHED_PROCESS)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("starting the screen-text helper")?;
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Bring the terminal tab of the session in `slot` to the front (runs in a macro thread).
pub fn jump(slot: usize) -> Result<()> {
    let shared = input::shared().context("the daemon is not running")?;
    let pid = {
        let sessions = shared.claude.lock().unwrap();
        let session = sessions.slots.get(slot).and_then(Option::as_ref);
        let session = session.with_context(|| format!("no Claude Code session in slot {}", slot + 1))?;
        session.pid.context("this session's Claude Code process is unknown")?
    };
    // A separate process, since attaching to the session's console would redirect our output.
    const DETACHED_PROCESS: u32 = 0x8;
    crate::win::allow_foreground();
    let mut child = Command::new(crate::service::cli_exe()?)
        .args(["claude-jump", &pid.to_string()])
        .creation_flags(DETACHED_PROCESS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("starting the jump helper")?;
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() > Duration::from_secs(8) {
            let _ = child.kill();
            bail!("jump helper timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        bail!("couldn't find the session's terminal tab (details in the log)");
    }
    if shared.claude.lock().unwrap().seen(slot) {
        shared.send(Event::ClaudeChanged);
    }
    Ok(())
}

// ------------------------------------------------------------------ settings.json

/// Events we listen to. PostToolUse moves a session from "waiting" back to "working"
/// once you've answered a permission prompt.
const HOOK_EVENTS: [&str; 6] = ["SessionStart", "UserPromptSubmit", "PostToolUse", "Notification", "Stop", "SessionEnd"];

pub fn settings_path() -> PathBuf {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join(".claude")
    });
    dir.join("settings.json")
}

fn is_ours(hook: &Value) -> bool {
    hook.get("command").and_then(Value::as_str).is_some_and(|c| c.contains("microrzr") && c.contains("claude-hook"))
}

/// Remove our hooks from `settings`; returns whether anything was removed.
fn strip_hooks(settings: &mut Value) -> bool {
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else { return false };
    let mut removed = false;
    for groups in hooks.values_mut() {
        let Some(groups) = groups.as_array_mut() else { continue };
        for g in groups.iter_mut() {
            if let Some(list) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                let before = list.len();
                list.retain(|h| !is_ours(h));
                removed |= list.len() != before;
            }
        }
        groups.retain(|g| g.get("hooks").and_then(Value::as_array).is_none_or(|l| !l.is_empty()));
    }
    hooks.retain(|_, groups| groups.as_array().is_none_or(|g| !g.is_empty()));
    if hooks.is_empty() {
        settings.as_object_mut().unwrap().remove("hooks");
    }
    removed
}

fn add_hooks(settings: &mut Value, exe: &Path) {
    let command = format!("\"{}\" claude-hook", exe.display().to_string().replace('\\', "/"));
    let obj = settings.as_object_mut().unwrap();
    let hooks = obj.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    let hooks = hooks.as_object_mut().unwrap();
    for event in HOOK_EVENTS {
        let groups = hooks.entry(event).or_insert_with(|| json!([]));
        if let Some(groups) = groups.as_array_mut() {
            groups.push(json!({ "hooks": [{ "type": "command", "command": command, "timeout": 5 }] }));
        }
    }
}

fn edit_settings(f: impl FnOnce(&mut Value) -> bool) -> Result<Option<PathBuf>> {
    let path = settings_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".into(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut settings: Value = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    if !settings.is_object() {
        bail!("{} is not a JSON object", path.display());
    }
    if !f(&mut settings) {
        return Ok(None);
    }
    if path.exists() {
        std::fs::copy(&path, path.with_extension("json.microrzr-backup"))?;
    } else if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::config::write_atomic(&path, serde_json::to_string_pretty(&settings)? + "\n")?;
    Ok(Some(path))
}

/// Add (or refresh) our hooks in Claude Code's user settings.
pub fn install(exe: &Path) -> Result<PathBuf> {
    let path = edit_settings(|s| {
        strip_hooks(s);
        add_hooks(s, exe);
        true
    })?;
    Ok(path.unwrap_or_else(settings_path))
}

/// Remove our hooks; returns the settings path if anything changed.
pub fn uninstall() -> Result<Option<PathBuf>> {
    edit_settings(strip_hooks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_session() {
        let now = Instant::now();
        let mut s = Sessions::new(3, Duration::from_secs(60));
        let busy = |id: &str, pid| HookEvent { cwd: format!("C:\\{id}"), ..ev(id, "PostToolUse", Some(pid)) };
        s.handle(&ev("a", "SessionStart", Some(10)), now);
        s.handle(&ev("b", "SessionStart", Some(20)), now);
        assert_eq!(s.current.as_deref(), Some("b"), "the session you just started");
        s.handle(&busy("a", 10), now);
        s.handle(&busy("b", 20), now);
        assert_eq!(s.current.as_deref(), Some("b"), "background activity doesn't change it");
        assert_eq!(s.focus_title("✶ Fix the parser"), None, "titles not known yet");
        s.set_titles(&[(10, "✳ Fix the parser".into()), (20, "⠂ Write docs".into())]);
        assert_eq!(s.focus_title("✶ Fix the parser"), Some(true));
        assert_eq!(s.focus_title("✻ Fix the parser"), Some(false));
        assert_eq!(s.current_cwd().as_deref(), Some("C:\\a"));
        assert_eq!(s.focus_title("Windows PowerShell"), None);
        assert_eq!(s.focus_title("B"), Some(true), "a renamed tab named after the folder");
        assert_eq!(s.current.as_deref(), Some("b"));
        s.handle(&ev("b", "UserPromptSubmit", Some(20)), now);
        assert_eq!(s.current.as_deref(), Some("b"));
        s.handle(&ev("b2", "SessionStart", Some(20)), now); // /clear: new id, same process
        assert_eq!(s.current.as_deref(), Some("b2"));
        assert!(s.set_focused(Some("✢ Fix the parser")));
        assert_eq!(s.focused.as_deref(), Some("a"));
        assert_eq!(s.current.as_deref(), Some("b2"), "focus alone doesn't change the current session");
        assert!(!s.set_focused(Some("✳ Fix the parser")));
        assert!(s.set_focused(Some("Windows PowerShell")));
        assert_eq!(s.focused, None);
        s.set_focused(Some("Write docs"));
        assert_eq!(s.focused.as_deref(), Some("b2"));
        assert!(s.set_focused(None));
        assert_eq!(s.focus_title("keys"), None, "a renamed tab named unlike the folder");
        s.set_tab(10, "keys");
        assert_eq!(s.focus_title("keys"), Some(true));
        assert_eq!(s.current.as_deref(), Some("a"));
        s.set_tab(20, "keys"); // the name moved to another session's tab
        assert!(s.set_focused(Some("keys")));
        assert_eq!(s.focused.as_deref(), Some("b2"));
        s.set_focused(Some("Fix the parser"));
        s.seen(0);
        assert_eq!(s.current.as_deref(), Some("a"));
        s.handle(&ev("a", "SessionEnd", Some(10)), now);
        assert_eq!(s.current, None);
        assert_eq!(s.focused, None);
    }

    #[test]
    fn save_and_restore() {
        let path = std::env::temp_dir().join(format!("microrzr-test-sessions-{}.json", std::process::id()));
        let now = Instant::now();
        let mut s = Sessions::new(3, Duration::from_secs(60));
        s.handle(&ev("a", "SessionStart", Some(10)), now);
        s.handle(&ev("b", "SessionStart", Some(20)), now);
        s.handle(&ev("c", "SessionStart", Some(30)), now);
        s.handle(&ev("a", "UserPromptSubmit", Some(10)), now);
        s.handle(&ev("b", "Stop", Some(20)), now);
        s.save(&path).unwrap();

        let mut r = Sessions::new(3, Duration::from_secs(60));
        assert_eq!(r.restore(&path, |pid| pid != 30), 2);
        let _ = std::fs::remove_file(&path);
        let a = r.slots[0].as_ref().unwrap();
        assert_eq!((a.id.as_str(), a.pid, a.state), ("a", Some(10), State::Idle));
        assert_eq!(r.slots[1].as_ref().unwrap().state, State::Done);
        assert!(r.slots[2].is_none(), "dead process dropped");
    }

    fn ev(session: &str, event: &str, pid: Option<u32>) -> HookEvent {
        HookEvent { session: session.into(), event: event.into(), cwd: String::new(), pid, notification: None, message: None }
    }

    fn state(s: &Sessions, slot: usize) -> Option<State> {
        s.slots[slot].as_ref().map(|s| s.state)
    }

    #[test]
    fn lifecycle() {
        let now = Instant::now();
        let mut s = Sessions::new(2, Duration::from_secs(60));
        s.handle(&ev("a", "SessionStart", None), now);
        s.handle(&ev("b", "UserPromptSubmit", None), now);
        assert_eq!(state(&s, 0), Some(State::Idle));
        assert_eq!(state(&s, 1), Some(State::Working));
        assert!(!s.handle(&ev("c", "SessionStart", None), now)); // no free slot
        assert_eq!(s.summary(), Some(State::Working));

        let mut perm = ev("b", "Notification", None);
        perm.notification = Some("permission_prompt".into());
        s.handle(&perm, now);
        assert_eq!(state(&s, 1), Some(State::Waiting));
        s.handle(&ev("b", "PostToolUse", None), now);
        assert_eq!(state(&s, 1), Some(State::Working));
        s.handle(&ev("b", "Stop", None), now);
        assert_eq!(state(&s, 1), Some(State::Done));

        let mut idle = ev("b", "Notification", None);
        idle.notification = Some("idle_prompt".into());
        s.handle(&idle, now);
        assert_eq!(state(&s, 1), Some(State::Done)); // idle reminders don't change "done"
        s.tick(now + Duration::from_secs(61));
        assert_eq!(state(&s, 1), Some(State::Idle));

        s.handle(&ev("a", "SessionEnd", None), now);
        assert_eq!(state(&s, 0), None);
        s.handle(&ev("c", "SessionStart", None), now);
        assert_eq!(state(&s, 0), Some(State::Idle)); // reuses the freed slot
    }

    #[test]
    fn clear_keeps_slot() {
        let now = Instant::now();
        let mut s = Sessions::new(3, Duration::from_secs(60));
        s.handle(&ev("x", "SessionStart", Some(1)), now);
        s.handle(&ev("y", "SessionStart", Some(2)), now);
        // /clear: the old session ends, a new id appears in the same process.
        s.handle(&ev("y2", "SessionStart", Some(2)), now);
        assert_eq!(s.slots[1].as_ref().unwrap().id, "y2");
        assert!(s.slots[2].is_none());
    }

    #[test]
    fn interrupted_turn_settles() {
        let now = Instant::now();
        let mut s = Sessions::new(1, Duration::from_secs(60));
        s.handle(&ev("a", "UserPromptSubmit", None), now);
        let mut idle = ev("a", "Notification", None);
        idle.notification = Some("idle_prompt".into());
        s.handle(&idle, now);
        assert_eq!(state(&s, 0), Some(State::Idle));
    }

    #[test]
    fn settings_round_trip() {
        let mut v = json!({
            "model": "opus",
            "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "notify-send done" }] }] }
        });
        add_hooks(&mut v, Path::new(r"C:\bin\microrzr.exe"));
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(v["hooks"]["SessionStart"][0]["hooks"][0]["command"], "\"C:/bin/microrzr.exe\" claude-hook");
        assert!(strip_hooks(&mut v));
        assert_eq!(v, json!({
            "model": "opus",
            "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "notify-send done" }] }] }
        }));
        let mut empty = json!({});
        add_hooks(&mut empty, Path::new("microrzr.exe"));
        strip_hooks(&mut empty);
        assert_eq!(empty, json!({}));
    }
}
