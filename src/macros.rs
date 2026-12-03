//! Macro engine: compiled steps, context variables, conditions, and execution.
//!
//! Safety rule: variables are substituted into *typed text*, `run` targets and conditions,
//! but never into shell command lines. pwsh/bash/cmd steps receive them as environment
//! variables (MRZR_CLIPBOARD, MRZR_URL, MRZR_<PROMPTVAR>, ...), which shells expand as data.
//! Window titles, the clipboard and URLs can be chosen by a web page, so this matters:
//! - cmd re-parses `%VAR%` expansions for `&`, `|`, ..., so cmd steps must use `!VAR!`
//!   (delayed expansion, which isn't re-parsed); `%MRZR_...%` is refused when compiling.
//! - terminal steps can't pass an environment to the new tab, so values are written into
//!   the script, encoded so the shell can't read them as code (see `prelude`).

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

/// A shell step that isn't `background` is stopped after this long, so a hung command
/// can't leave its macro (and the key's feedback) running forever.
pub const SHELL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

fn humantime(d: Duration) -> String {
    humantime_serde::re::humantime::format_duration(d).to_string()
}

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
            if let Some(m) = Regex::new(r"(?i)%(MRZR_\w+)%").unwrap().captures(c) {
                bail!(
                    "write !{0}! instead of %{0}% in cmd steps: cmd would run any & or | in its value as commands",
                    &m[1]
                );
            }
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
        let _ = config::write_atomic(&state_path(), json);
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
        self.render_with(t, |s| s.to_string())
    }

    /// Render a `run` target: `%VARS%` are expanded in the template's own text only, so a
    /// copied `%GITHUB_TOKEN%` stays literal.
    fn render_run(&mut self, t: &str) -> Result<String> {
        self.render_with(t, win::expand_env)
    }

    fn render_with(&mut self, t: &str, lit: impl Fn(&str) -> String) -> Result<String> {
        let mut out = String::new();
        for p in parse_template(t)? {
            match p {
                Piece::Lit(s) => out.push_str(&lit(&s)),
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
        let mut env = vec![("MRZR_MACRO".to_string(), self.macro_name.clone())];
        if mentions(script, "MRZR_EXE") {
            env.push(("MRZR_EXE".into(), self.exe.clone()));
        }
        if mentions(script, "MRZR_TITLE") {
            env.push(("MRZR_TITLE".into(), self.title.clone()));
        }
        if mentions(script, "MRZR_CLIPBOARD") {
            env.push(("MRZR_CLIPBOARD".into(), win::clipboard_get()?));
        }
        if mentions(script, "MRZR_URL") {
            env.push(("MRZR_URL".into(), self.var("url")?));
        }
        for (k, v) in &self.vars {
            env.push((format!("MRZR_{}", k.to_ascii_uppercase()), v.clone()));
        }
        for (k, v) in &self.rt.env {
            if mentions(script, k) {
                env.push((k.clone(), v.clone()));
            }
        }
        Ok(env)
    }
}

/// Whether `script` names the variable `name` as a whole word (so `A` in env_file isn't
/// handed to every script containing the letter A). Case-insensitive, like Windows.
fn mentions(script: &str, name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let (s, n) = (script.to_ascii_uppercase(), name.to_ascii_uppercase());
    s.match_indices(&n).any(|(i, _)| {
        !s[..i].chars().next_back().is_some_and(word) && !s[i + n.len()..].chars().next().is_some_and(word)
    })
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
        // The error names the template, not the result, which may hold {env.X} secrets.
        Step::Run(r) => win::run(&ctx.render_run(r)?).with_context(|| format!("could not run '{r}'"))?,
        Step::Shell { kind, script, terminal, background } => {
            let env = ctx.shell_env(script)?;
            run_shell(&ctx.rt.shells, *kind, script, &env, *terminal, *background, &ctx.macro_name)?;
        }
        Step::Media(vk) => win::send_chord_without(&[*vk], ctx.mods),
        Step::Focus { exe, run } => {
            let hwnd = match win::find_window(exe) {
                Some(h) => h,
                None => {
                    let target = run.as_deref().unwrap_or(exe);
                    win::run(&win::expand_env(target)).with_context(|| format!("could not run '{target}'"))?;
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

/// Lines that set `env` at the top of a terminal step's script. The values may come from a
/// window title or the clipboard, so none of them can be read as code:
/// - pwsh: base64, decoded at run time (pwsh also treats curly quotes as quotes, so
///   escaping `'` alone isn't enough);
/// - bash: single quotes, with `'` written as `'\''` (bash has no other quote rules there);
/// - cmd: every special character escaped with `^`, `%` doubled, line breaks dropped.
///   (The script itself runs with delayed expansion, which isn't re-parsed.)
fn prelude(kind: ShellKind, env: &[(String, String)]) -> String {
    env.iter()
        .map(|(k, v)| match kind {
            ShellKind::Pwsh => format!(
                "$env:{k} = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{}'))\n",
                base64(v.as_bytes())
            ),
            ShellKind::Bash => format!("export {k}='{}'\n", v.replace('\'', r"'\''")),
            ShellKind::Cmd => {
                let mut s = format!("set {k}=");
                for c in v.chars() {
                    match c {
                        '^' | '&' | '|' | '<' | '>' | '"' | '(' | ')' => {
                            s.push('^');
                            s.push(c);
                        }
                        '%' => s.push_str("%%"),
                        '\r' | '\n' => s.push(' '),
                        _ => s.push(c),
                    }
                }
                s + "\r\n"
            }
        })
        .collect()
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ABC[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Delete terminal-step scripts left over from a previous run (they may hold secrets
/// from env_file; normally each is deleted a minute after it starts).
pub fn clean_temp_scripts() {
    let Ok(dir) = std::fs::read_dir(temp_dir()) else { return };
    for e in dir.flatten() {
        if e.file_name().to_string_lossy().starts_with("step-") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn temp_dir() -> PathBuf {
    std::env::temp_dir().join("microrzr")
}

fn temp_script(ext: &str, body: &str) -> Result<PathBuf> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = temp_dir();
    std::fs::create_dir_all(&dir)?;
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("step-{}-{n}.{ext}", std::process::id()));
    std::fs::write(&path, body)?;
    Ok(path)
}

/// A batch file that sets `env` and then runs `script` with delayed expansion (`!VAR!`).
fn cmd_script(env: &[(String, String)], script: &str) -> String {
    format!("@echo off\r\n{}setlocal EnableDelayedExpansion\r\n{script}\r\n", prelude(ShellKind::Cmd, env))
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
                let p = temp_script("ps1", &format!("{}{script}\n", prelude(kind, env)))?;
                let args = vec![shells.pwsh.clone(), "-NoExit".into(), "-ExecutionPolicy".into(), "Bypass".into(), "-File".into(), p.display().to_string()];
                (args, p)
            }
            ShellKind::Bash => {
                let p = temp_script("sh", &format!("{}{script}\nexec bash -l -i\n", prelude(kind, env)))?;
                let unix = p.display().to_string().replace('\\', "/");
                (vec![shells.bash.clone(), "-l".into(), unix], p)
            }
            ShellKind::Cmd => {
                let p = temp_script("cmd", &cmd_script(env, script))?;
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
            // /V:ON: !VAR! expands after parsing, so its value can't add commands.
            let mut c = Command::new("cmd");
            c.args(["/V:ON", "/C"]).raw_arg(script);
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
    // Read stderr on the side: a process the script started in the background can hold
    // the pipe open long after the script itself has finished.
    let (err_tx, err_rx) = std::sync::mpsc::channel();
    if let Some(mut e) = child.stderr.take() {
        thread::spawn(move || {
            let mut err = String::new();
            let _ = e.read_to_string(&mut err);
            let _ = err_tx.send(err);
        });
    }
    let deadline = std::time::Instant::now() + SHELL_TIMEOUT;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(50));
    };
    let err = err_rx.recv_timeout(Duration::from_millis(500)).unwrap_or_default();
    if let Some(p) = path {
        let _ = std::fs::remove_file(p);
    }
    let Some(status) = status else {
        bail!("command still running after {}; stopped it (use background = true for long jobs)", humantime(SHELL_TIMEOUT));
    };
    if !status.success() {
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        bail!("command failed ({status}){}", if last.is_empty() { String::new() } else { format!(": {last}") });
    }
    Ok(())
}

/// Run a macro on its own thread, reporting progress as key feedback.
pub fn spawn(mac: Arc<Macro>, rt: Arc<Runtime>, cell: Option<(usize, usize)>, feedback: bool, mods: u8, tx: Sender<Event>) {
    thread::spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
        // `run` steps use ShellExecute, which wants COM on the calling thread.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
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
    fn mentions_whole_words() {
        assert!(mentions("echo $env:MRZR_TITLE", "MRZR_TITLE"));
        assert!(mentions("echo !mrzr_title!", "MRZR_TITLE"));
        assert!(!mentions("echo $env:MRZR_TITLES", "MRZR_TITLE"));
        assert!(!mentions("Get-Date", "A"));
        assert!(mentions("echo $A", "A"));
    }

    #[test]
    fn base64_matches_reference() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64("it’s".as_bytes()), "aXTigJlz");
    }

    #[test]
    fn cmd_steps_refuse_percent_vars() {
        let step = |c: &str| Step::compile(&StepSpec { cmd: Some(c.into()), ..Default::default() });
        let e = step("start %MRZR_URL%").unwrap_err().to_string();
        assert!(e.contains("!MRZR_URL!"), "{e}");
        assert!(step("start \"\" !MRZR_URL!").is_ok());
        assert!(step("echo %USERPROFILE%").is_ok());
    }

    /// Run a script file in a real shell and return what it printed.
    fn output(program: &str, args: &[&str]) -> String {
        let out = Command::new(program).args(args).creation_flags(CREATE_NO_WINDOW).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// A value a web page could put in its title: every quote and operator the shells
    /// care about. If any of it ran as code, PWNED would appear in the output.
    const HOSTILE: &str = "x’; echo PWNED; ‘ ' \" $(echo PWNED) `echo PWNED` & echo PWNED | %PATH% ^ < > (y) !z! \\";

    #[test]
    fn terminal_prelude_keeps_values_as_data() {
        let env = [("V".to_string(), HOSTILE.to_string())];
        let shells = Shells::default();

        let p = temp_script("ps1", &format!(
            "{}[Console]::OutputEncoding = [Text.Encoding]::UTF8\n[Console]::Out.Write($env:V)\n",
            prelude(ShellKind::Pwsh, &env)
        ))
        .unwrap();
        let got = output(&shells.pwsh, &["-NoProfile", "-NonInteractive", "-File", &p.display().to_string()]);
        let _ = std::fs::remove_file(&p);
        assert_eq!(got, HOSTILE);

        if std::path::Path::new(&shells.bash).exists() {
            let p = temp_script("sh", &format!("{}printf '%s' \"$V\"\n", prelude(ShellKind::Bash, &env))).unwrap();
            let got = output(&shells.bash, &[&p.display().to_string().replace('\\', "/")]);
            let _ = std::fs::remove_file(&p);
            assert_eq!(got, HOSTILE);
        }

        // cmd prints in the console code page, so check an ASCII version.
        let ascii = HOSTILE.replace(['’', '‘'], "'");
        let env = [("V".to_string(), ascii.clone())];
        let p = temp_script("cmd", &cmd_script(&env, "echo(!V!")).unwrap();
        let got = output("cmd", &["/C", &p.display().to_string()]);
        let _ = std::fs::remove_file(&p);
        assert_eq!(got.trim_end_matches("\r\n"), ascii);
    }

    #[test]
    fn background_child_does_not_hold_the_step() {
        // `start /b` hands the child our stderr pipe; it keeps it open for ~4 s.
        let started = std::time::Instant::now();
        run_shell(&Shells::default(), ShellKind::Cmd, "start /b ping -n 5 127.0.0.1 >nul & exit 0", &[], false, false, "t")
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    }

    #[test]
    fn cmd_steps_expand_values_as_data() {
        let shells = Shells::default();
        let env = [("MRZR_TITLE".to_string(), "a & echo PWNED".to_string())];
        // Background steps discard output, so write it to a file and read that back.
        let out = temp_dir().join(format!("test-{}.txt", std::process::id()));
        let script = format!("echo(!MRZR_TITLE!> \"{}\"", out.display());
        run_shell(&shells, ShellKind::Cmd, &script, &env, false, false, "t").unwrap();
        let got = std::fs::read_to_string(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        assert_eq!(got.trim_end(), "a & echo PWNED");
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
