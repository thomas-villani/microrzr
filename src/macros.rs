//! Macro engine: compiled steps, context variables, conditions, and execution.
//!
//! Safety rule: variables are substituted into *typed text*, `run` targets and conditions,
//! but never into shell command lines. pwsh/bash/cmd steps receive them as environment
//! variables (MRZR_CLIPBOARD, MRZR_URL, MRZR_<PROMPTVAR>, ...), which shells expand as data.

use std::collections::HashMap;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use regex_lite::Regex;

use crate::config::{self, Cond, Media, Shells, Step as StepSpec};
use crate::input::{Event, FeedbackKind};
use crate::{keys, prompt, win};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Pwsh,
    Bash,
    Cmd,
}

#[derive(Debug)]
pub enum Step {
    Keys { chords: Vec<Vec<u16>>, delay: Duration },
    Text(String),
    Run(String),
    Shell { kind: ShellKind, script: String, terminal: bool, background: bool },
    Media(u16),
    Focus { exe: String, run: Option<String> },
    Wait(Duration),
    If { cond: Condition, then: Vec<Step>, otherwise: Vec<Step> },
    Require(Condition),
    Prompt { label: String, var: String, default: Option<String>, remember: bool },
    Clipboard(String),
    Call(String),
    /// Jump to the Claude Code session in this slot (0-based).
    ClaudeJump(usize),
}

#[derive(Debug)]
pub struct Condition {
    focused: Option<Vec<String>>,
    title: Option<Regex>,
    running: Option<Vec<String>>,
    clipboard: Option<Regex>,
    not: Option<Box<Condition>>,
}

#[derive(Debug)]
pub struct Macro {
    pub name: String,
    pub steps: Vec<Step>,
    pub feedback: bool,
}

/// Everything macros need at run time; swapped atomically on config reload.
pub struct Runtime {
    pub macros: HashMap<String, Arc<Macro>>,
    pub env: HashMap<String, String>,
    pub shells: Shells,
}

// ------------------------------------------------------------------ compilation

impl Condition {
    fn compile(c: &Cond) -> Result<Self> {
        let re = |s: &Option<String>| s.as_deref().map(Regex::new).transpose().context("bad regex");
        Ok(Self {
            focused: c.focused.as_ref().map(|v| v.to_vec().iter().map(|e| win::normalize_exe(e)).collect()),
            title: re(&c.title)?,
            running: c.running.as_ref().map(|v| v.to_vec()),
            clipboard: re(&c.clipboard)?,
            not: c.not.as_deref().map(Condition::compile).transpose()?.map(Box::new),
        })
    }

    fn eval(&self, ctx: &Ctx) -> Result<bool> {
        if let Some(f) = &self.focused {
            if !f.contains(&ctx.exe) {
                return Ok(false);
            }
        }
        if let Some(t) = &self.title {
            if !t.is_match(&ctx.title) {
                return Ok(false);
            }
        }
        if let Some(r) = &self.running {
            if !r.iter().any(|e| win::process_running(e)) {
                return Ok(false);
            }
        }
        if let Some(c) = &self.clipboard {
            if !c.is_match(&win::clipboard_get()?) {
                return Ok(false);
            }
        }
        if let Some(n) = &self.not {
            if n.eval(ctx)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Step {
    pub fn compile(s: &StepSpec) -> Result<Self> {
        s.validate()?;
        let steps = |v: &Option<Vec<StepSpec>>| -> Result<Vec<Step>> {
            v.iter().flatten().map(Step::compile).collect()
        };
        let shell = |kind, script: &String| Step::Shell {
            kind,
            script: script.clone(),
            terminal: s.terminal.unwrap_or(false),
            background: s.background.unwrap_or(false),
        };
        Ok(if let Some(k) = &s.keys {
            let chords = k.to_vec().iter().map(|c| keys::parse_chord(c)).collect::<Result<_>>()?;
            Step::Keys { chords, delay: s.delay.unwrap_or(Duration::from_millis(10)) }
        } else if let Some(t) = &s.text {
            check_template(t)?;
            Step::Text(t.clone())
        } else if let Some(r) = &s.run {
            check_template(r)?;
            Step::Run(r.clone())
        } else if let Some(p) = &s.pwsh {
            shell(ShellKind::Pwsh, p)
        } else if let Some(b) = &s.bash {
            shell(ShellKind::Bash, b)
        } else if let Some(c) = s.cmd.as_ref().or(s.shell.as_ref()) {
            shell(ShellKind::Cmd, c)
        } else if let Some(m) = s.media {
            Step::Media(match m {
                Media::Play => 0xB3,
                Media::Next => 0xB0,
                Media::Prev => 0xB1,
                Media::Mute => 0xAD,
                Media::VolumeUp => 0xAF,
                Media::VolumeDown => 0xAE,
            })
        } else if let Some(f) = &s.focus {
            Step::Focus { exe: win::normalize_exe(&f.exe), run: f.run.clone() }
        } else if let Some(w) = s.wait {
            Step::Wait(w)
        } else if let Some(c) = &s.if_ {
            Step::If { cond: Condition::compile(c)?, then: steps(&s.then)?, otherwise: steps(&s.else_)? }
        } else if let Some(c) = &s.require {
            Step::Require(Condition::compile(c)?)
        } else if let Some(label) = &s.prompt {
            if let Some(d) = &s.default {
                check_template(d)?;
            }
            Step::Prompt {
                label: label.clone(),
                var: s.var.clone().unwrap_or_default(),
                default: s.default.clone(),
                remember: s.remember.unwrap_or(true),
            }
        } else if let Some(c) = &s.clipboard {
            check_template(c)?;
            Step::Clipboard(c.clone())
        } else if let Some(m) = &s.macro_ {
            Step::Call(m.clone())
        } else if let Some(n) = s.claude {
            if n == 0 {
                bail!("claude slots are numbered from 1");
            }
            Step::ClaudeJump(n - 1)
        } else {
            bail!("empty step")
        })
    }
}

impl Macro {
    pub fn compile(name: &str, steps: &[StepSpec], feedback: bool) -> Result<Self> {
        let steps = steps
            .iter()
            .enumerate()
            .map(|(i, s)| Step::compile(s).with_context(|| format!("step {}", i + 1)))
            .collect::<Result<_>>()?;
        Ok(Self { name: name.to_string(), steps, feedback })
    }
}

impl Runtime {
    pub fn from_config(cfg: &config::Config) -> Result<Self> {
        let macros = cfg
            .macros
            .iter()
            .map(|(name, m)| {
                let mac = Macro::compile(name, &m.steps, m.feedback).with_context(|| format!("macro '{name}'"))?;
                Ok((name.clone(), Arc::new(mac)))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        for m in macros.values() {
            check_calls(&m.steps, &macros).with_context(|| format!("macro '{}'", m.name))?;
        }
        Ok(Self { macros, env: cfg.env_values()?, shells: cfg.shells.clone() })
    }
}

fn check_calls(steps: &[Step], macros: &HashMap<String, Arc<Macro>>) -> Result<()> {
    for s in steps {
        match s {
            Step::Call(name) if !macros.contains_key(name) => bail!("calls unknown macro '{name}'"),
            Step::If { then, otherwise, .. } => {
                check_calls(then, macros)?;
                check_calls(otherwise, macros)?;
            }
            _ => {}
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ templates

enum Piece {
    Lit(String),
    Var { name: String, filters: Vec<String> },
}

/// Parse "{name|filter}" placeholders; "{{" and "}}" are literal braces.
fn parse_template(t: &str) -> Result<Vec<Piece>> {
    let mut out = Vec::new();
    let mut lit = String::new();
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                lit.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                lit.push('}');
            }
            '{' => {
                let mut inner = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => inner.push(c),
                        None => bail!("unclosed '{{' in \"{t}\" (use '{{{{' for a literal brace)"),
                    }
                }
                if !lit.is_empty() {
                    out.push(Piece::Lit(std::mem::take(&mut lit)));
                }
                let mut parts = inner.split('|').map(|p| p.trim().to_string());
                let name = parts.next().unwrap_or_default();
                let filters: Vec<String> = parts.collect();
                for f in &filters {
                    if !["url", "trim", "lower", "upper", "first_line"].contains(&f.as_str()) {
                        bail!("unknown filter '{f}' in \"{t}\"");
                    }
                }
                out.push(Piece::Var { name, filters });
            }
            c => lit.push(c),
        }
    }
    if !lit.is_empty() {
        out.push(Piece::Lit(lit));
    }
    Ok(out)
}

fn check_template(t: &str) -> Result<()> {
    parse_template(t).map(|_| ())
}

fn apply_filter(v: String, f: &str) -> String {
    match f {
        "url" => v
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect(),
        "trim" => v.trim().to_string(),
        "lower" => v.to_lowercase(),
        "upper" => v.to_uppercase(),
        "first_line" => v.lines().next().unwrap_or("").to_string(),
        _ => v,
    }
}

// ------------------------------------------------------------------ state (remembered prompts)

fn state_path() -> PathBuf {
    config::app_dir().join("state.json")
}

fn state() -> &'static Mutex<HashMap<String, String>> {
    static STATE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    STATE.get_or_init(|| {
        let m = std::fs::read_to_string(state_path()).ok().and_then(|t| serde_json::from_str(&t).ok());
        Mutex::new(m.unwrap_or_default())
    })
}

fn remember(key: &str, value: &str) {
    let mut s = state().lock().unwrap();
    s.insert(key.to_string(), value.to_string());
    if let Ok(json) = serde_json::to_string_pretty(&*s) {
        let _ = std::fs::create_dir_all(config::app_dir());
        let _ = std::fs::write(state_path(), json);
    }
}

// ------------------------------------------------------------------ execution

pub enum Outcome {
    Done,
    /// A `require` failed or a prompt was cancelled: stop quietly.
    Stopped,
}

struct Ctx<'a> {
    rt: &'a Runtime,
    macro_name: String,
    exe: String,
    title: String,
    url: Option<String>,
    vars: HashMap<String, String>,
    depth: usize,
    /// The trigger's modifiers (see `Binding::mods`).
    mods: u8,
}

impl Ctx<'_> {
    fn var(&mut self, name: &str) -> Result<String> {
        Ok(match name {
            "exe" => self.exe.clone(),
            "title" => self.title.clone(),
            "clipboard" => win::clipboard_get()?,
            "url" => match &self.url {
                Some(u) => u.clone(),
                None => {
                    let u = win::browser_url(&self.exe)?;
                    self.url = Some(u.clone());
                    u
                }
            },
            "date" => now_fmt("%Y-%m-%d"),
            "time" => now_fmt("%H:%M"),
            n if n.starts_with("env.") => {
                let k = &n[4..];
                self.rt
                    .env
                    .get(k)
                    .cloned()
                    .or_else(|| std::env::var(k).ok())
                    .with_context(|| format!("{{{n}}}: {k} is not in env_file or the environment"))?
            }
            n => self.vars.get(n).cloned().with_context(|| format!("unknown variable {{{n}}}"))?,
        })
    }

    fn render(&mut self, t: &str) -> Result<String> {
        let mut out = String::new();
        for p in parse_template(t)? {
            match p {
                Piece::Lit(s) => out.push_str(&s),
                Piece::Var { name, filters } => {
                    let v = self.var(&name)?;
                    out.push_str(&filters.iter().fold(v, |v, f| apply_filter(v, f)));
                }
            }
        }
        Ok(out)
    }

    /// Environment for shell steps: context + prompt vars as MRZR_*, plus env_file
    /// entries and lazy values (clipboard, url) only when the script mentions them.
    fn shell_env(&mut self, script: &str) -> Result<Vec<(String, String)>> {
        let mut env = vec![
            ("MRZR_EXE".to_string(), self.exe.clone()),
            ("MRZR_TITLE".to_string(), self.title.clone()),
            ("MRZR_MACRO".to_string(), self.macro_name.clone()),
        ];
        if script.contains("MRZR_CLIPBOARD") {
            env.push(("MRZR_CLIPBOARD".into(), win::clipboard_get()?));
        }
        if script.contains("MRZR_URL") {
            env.push(("MRZR_URL".into(), self.var("url")?));
        }
        for (k, v) in &self.vars {
            env.push((format!("MRZR_{}", k.to_ascii_uppercase()), v.clone()));
        }
        for (k, v) in &self.rt.env {
            if script.contains(k.as_str()) {
                env.push((k.clone(), v.clone()));
            }
        }
        Ok(env)
    }
}

fn now_fmt(fmt: &str) -> String {
    // Local time via the Windows API, formatted without pulling in a date crate.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    fmt.replace("%Y", &format!("{:04}", t.wYear))
        .replace("%m", &format!("{:02}", t.wMonth))
        .replace("%d", &format!("{:02}", t.wDay))
        .replace("%H", &format!("{:02}", t.wHour))
        .replace("%M", &format!("{:02}", t.wMinute))
}

fn run_steps(steps: &[Step], ctx: &mut Ctx) -> Result<Outcome> {
    for step in steps {
        if let Outcome::Stopped = run_step(step, ctx)? {
            return Ok(Outcome::Stopped);
        }
    }
    Ok(Outcome::Done)
}

fn run_step(step: &Step, ctx: &mut Ctx) -> Result<Outcome> {
    match step {
        Step::Keys { chords, delay } => {
            for (i, chord) in chords.iter().enumerate() {
                if i > 0 {
                    thread::sleep(*delay);
                }
                win::send_chord_without(chord, ctx.mods);
            }
        }
        Step::Text(t) => win::send_text(&ctx.render(t)?, ctx.mods),
        Step::Run(r) => win::run(&ctx.render(r)?)?,
        Step::Shell { kind, script, terminal, background } => {
            let env = ctx.shell_env(script)?;
            run_shell(&ctx.rt.shells, *kind, script, &env, *terminal, *background, &ctx.macro_name)?;
        }
        Step::Media(vk) => win::send_chord_without(&[*vk], ctx.mods),
        Step::Focus { exe, run } => {
            let hwnd = match win::find_window(exe) {
                Some(h) => h,
                None => {
                    win::run(run.as_deref().unwrap_or(exe))?;
                    win::wait_for_window(exe, Duration::from_secs(15))?
                }
            };
            win::focus(hwnd);
            thread::sleep(Duration::from_millis(150));
            ctx.exe = exe.clone();
            ctx.title = win::window_title(hwnd);
        }
        Step::Wait(d) => thread::sleep(*d),
        Step::If { cond, then, otherwise } => {
            let branch = if cond.eval(ctx)? { then } else { otherwise };
            return run_steps(branch, ctx);
        }
        Step::Require(cond) => {
            if !cond.eval(ctx)? {
                return Ok(Outcome::Stopped);
            }
        }
        Step::Prompt { label, var, default, remember: keep } => {
            let key = format!("{}.{var}", ctx.macro_name);
            let initial = match (keep.then(|| state().lock().unwrap().get(&key).cloned()).flatten(), default) {
                (Some(last), _) => last,
                (None, Some(d)) => ctx.render(d)?,
                (None, None) => String::new(),
            };
            let Some(answer) = prompt::ask(label, &initial)? else { return Ok(Outcome::Stopped) };
            if *keep {
                remember(&key, &answer);
            }
            ctx.vars.insert(var.clone(), answer);
        }
        Step::Clipboard(t) => win::clipboard_set(&ctx.render(t)?)?,
        Step::Call(name) => {
            if ctx.depth >= 8 {
                bail!("macros nested too deeply (recursion?)");
            }
            let m = ctx.rt.macros.get(name).with_context(|| format!("unknown macro '{name}'"))?.clone();
            ctx.depth += 1;
            let r = run_steps(&m.steps, ctx);
            ctx.depth -= 1;
            return r;
        }
        Step::ClaudeJump(slot) => crate::claude::jump(*slot)?,
    }
    Ok(Outcome::Done)
}

fn sq_pwsh(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

fn sq_bash(v: &str) -> String {
    format!("'{}'", v.replace('\'', r"'\''"))
}

fn temp_script(ext: &str, body: &str) -> Result<PathBuf> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join("microrzr");
    std::fs::create_dir_all(&dir)?;
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("step-{}-{n}.{ext}", std::process::id()));
    std::fs::write(&path, body)?;
    Ok(path)
}

fn delete_later(path: PathBuf, after: Duration) {
    thread::spawn(move || {
        thread::sleep(after);
        let _ = std::fs::remove_file(path);
    });
}

fn run_shell(
    shells: &Shells,
    kind: ShellKind,
    script: &str,
    env: &[(String, String)],
    terminal: bool,
    background: bool,
    title: &str,
) -> Result<()> {
    if terminal {
        // The new tab belongs to Windows Terminal's process, not ours, so environment
        // variables don't carry over: put them at the top of the script instead.
        let (shell_args, path): (Vec<String>, PathBuf) = match kind {
            ShellKind::Pwsh => {
                let prelude: String = env.iter().map(|(k, v)| format!("$env:{k} = {}\n", sq_pwsh(v))).collect();
                let p = temp_script("ps1", &format!("{prelude}{script}\n"))?;
                let args = vec![shells.pwsh.clone(), "-NoExit".into(), "-ExecutionPolicy".into(), "Bypass".into(), "-File".into(), p.display().to_string()];
                (args, p)
            }
            ShellKind::Bash => {
                let prelude: String = env.iter().map(|(k, v)| format!("export {k}={}\n", sq_bash(v))).collect();
                let p = temp_script("sh", &format!("{prelude}{script}\nexec bash -l -i\n"))?;
                let unix = p.display().to_string().replace('\\', "/");
                (vec![shells.bash.clone(), "-l".into(), unix], p)
            }
            ShellKind::Cmd => {
                let p = temp_script("cmd", &format!("@echo off\r\n{script}\r\n"))?;
                (vec!["cmd".into(), "/K".into(), p.display().to_string()], p)
            }
        };
        let mut cmd = Command::new(&shells.terminal);
        cmd.args(["-w", "0", "new-tab", "--title", title]).args(&shell_args);
        cmd.spawn().with_context(|| format!("starting {}", shells.terminal))?;
        delete_later(path, Duration::from_secs(60));
        return Ok(());
    }

    let (mut cmd, path) = match kind {
        ShellKind::Pwsh => {
            let p = temp_script("ps1", script)?;
            let mut c = Command::new(&shells.pwsh);
            c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(&p);
            (c, Some(p))
        }
        ShellKind::Bash => {
            let p = temp_script("sh", script)?;
            let mut c = Command::new(&shells.bash);
            c.arg("-l").arg(p.display().to_string().replace('\\', "/"));
            (c, Some(p))
        }
        ShellKind::Cmd => {
            let mut c = Command::new("cmd");
            c.arg("/C").raw_arg(script);
            (c, None)
        }
    };
    cmd.envs(env.iter().map(|(k, v)| (k, v))).creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
    if background {
        cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        if let Some(p) = path {
            delete_later(p, Duration::from_secs(60));
        }
        return Ok(());
    }
    let mut child = cmd.stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let status = child.wait()?;
    if let Some(p) = path {
        let _ = std::fs::remove_file(p);
    }
    if !status.success() {
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        bail!("command failed ({status}){}", if last.is_empty() { String::new() } else { format!(": {last}") });
    }
    Ok(())
}

/// Run a macro on its own thread, reporting progress as key feedback.
pub fn spawn(mac: Arc<Macro>, rt: Arc<Runtime>, cell: Option<(usize, usize)>, feedback: bool, mods: u8, tx: Sender<Event>) {
    thread::spawn(move || {
        let fb = |kind| {
            if let (true, Some(cell)) = (feedback, cell) {
                let _ = tx.send(Event::Feedback { cell, kind });
            }
        };
        fb(FeedbackKind::Running);
        let hwnd = win::foreground();
        let mut ctx = Ctx {
            rt: &rt,
            macro_name: mac.name.clone(),
            exe: win::window_exe(hwnd).unwrap_or_default(),
            title: win::window_title(hwnd),
            url: None,
            vars: HashMap::new(),
            depth: 0,
            mods,
        };
        match run_steps(&mac.steps, &mut ctx) {
            Ok(Outcome::Done) => fb(FeedbackKind::Ok),
            Ok(Outcome::Stopped) => fb(FeedbackKind::Clear),
            Err(e) => {
                crate::log!("macro '{}' failed: {e:#}", mac.name);
                fb(FeedbackKind::Fail);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(rt: &Runtime) -> Ctx<'_> {
        Ctx {
            rt,
            macro_name: "t".into(),
            exe: "x.exe".into(),
            title: "T".into(),
            url: Some("https://a.b/c?d=e".into()),
            vars: HashMap::from([("name".into(), "My Note".into())]),
            depth: 0,
            mods: 0,
        }
    }

    fn rt() -> Runtime {
        Runtime {
            macros: HashMap::new(),
            env: HashMap::from([("TOKEN".into(), "s3cret".into())]),
            shells: Shells::default(),
        }
    }

    #[test]
    fn templates() {
        let rt = rt();
        let mut c = ctx(&rt);
        assert_eq!(c.render("n={name} {exe}").unwrap(), "n=My Note x.exe");
        assert_eq!(c.render("{name|url}").unwrap(), "My%20Note");
        assert_eq!(c.render("q={url|url}").unwrap(), "q=https%3A%2F%2Fa.b%2Fc%3Fd%3De");
        assert_eq!(c.render("{{literal}}").unwrap(), "{literal}");
        assert_eq!(c.render("{env.TOKEN}").unwrap(), "s3cret");
        assert!(c.render("{nope}").is_err());
        assert!(check_template("{name|bogus}").is_err());
        assert!(check_template("{unclosed").is_err());
        let d = c.render("{date}").unwrap();
        assert_eq!(d.len(), 10);
    }

    #[test]
    fn shell_env_only_includes_referenced_secrets() {
        let rt = rt();
        let mut c = ctx(&rt);
        let env = c.shell_env("echo $env:MRZR_NAME").unwrap();
        assert!(env.iter().any(|(k, v)| k == "MRZR_NAME" && v == "My Note"));
        assert!(!env.iter().any(|(k, _)| k == "TOKEN"));
        let env = c.shell_env("curl -H $env:TOKEN").unwrap();
        assert!(env.iter().any(|(k, _)| k == "TOKEN"));
    }

    #[test]
    fn quoting() {
        assert_eq!(sq_pwsh("it's"), "'it''s'");
        assert_eq!(sq_bash("it's"), r"'it'\''s'");
    }

    #[test]
    fn conditions() {
        let rt = rt();
        let c = ctx(&rt);
        let cond = |toml: &str| Condition::compile(&toml::from_str::<Cond>(toml).unwrap()).unwrap();
        assert!(cond("focused = \"X\"").eval(&c).unwrap());
        assert!(!cond("focused = [\"y.exe\", \"z\"]").eval(&c).unwrap());
        assert!(cond("title = \"^T$\"").eval(&c).unwrap());
        assert!(cond("not = { focused = \"y\" }").eval(&c).unwrap());
    }

    #[test]
    fn real_shell_reports_failure() {
        let shells = Shells::default();
        assert!(run_shell(&shells, ShellKind::Cmd, "exit 0", &[], false, false, "t").is_ok());
        let e = run_shell(&shells, ShellKind::Cmd, "echo boom 1>&2 & exit 3", &[], false, false, "t").unwrap_err();
        assert!(format!("{e}").contains("boom"), "{e}");
    }
}
