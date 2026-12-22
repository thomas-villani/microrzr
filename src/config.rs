//! TOML configuration (see examples/config.toml).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// KEY=VALUE file whose values are available as {env.KEY} (e.g. API tokens).
    pub env_file: Option<String>,
    #[serde(default)]
    pub shells: Shells,
    #[serde(default)]
    pub power: Power,
    #[serde(default)]
    pub lighting: Lighting,
    #[serde(default)]
    pub signals: HashMap<String, Signal>,
    #[serde(default)]
    pub macros: HashMap<String, MacroDef>,
    /// Values are either a single step, or gestures ({ tap, hold, double }).
    #[serde(default)]
    pub bindings: HashMap<String, toml::Value>,
    #[serde(default)]
    pub profiles: HashMap<String, Profile>,
    #[serde(default)]
    pub claude: Claude,
    #[serde(default)]
    pub git: Git,
}

/// The git status of the current Claude Code session's repo, as a signal.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Git {
    /// The signal to drive (states: conflict, dirty, ahead, clean). None: off.
    pub signal: Option<String>,
    /// How often to run `git status`.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Untracked files count as dirty.
    pub untracked: bool,
}

impl Default for Git {
    fn default() -> Self {
        Self { signal: None, interval: Duration::from_secs(3), untracked: true }
    }
}

/// Claude Code sessions, one key each (fed by `microrzr claude-hook`).
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Claude {
    /// Keys for session slots, in allocation order. Empty: the feature is off.
    pub slots: Vec<String>,
    /// Signal to drive with the overall state: waiting > working > done.
    pub summary: Option<String>,
    /// After this long, "done" settles to "idle".
    #[serde(with = "humantime_serde")]
    pub done_fade: Duration,
    /// Bind Fn+<slot key> to jump to that session's terminal tab.
    pub jump: bool,
    /// Looks for idle / working / waiting / done, and optionally `focused`: the session
    /// whose terminal tab is in front, whatever its state.
    pub states: HashMap<String, StyleSpec>,
}

pub const CLAUDE_STATES: [&str; 5] = ["idle", "working", "waiting", "done", "focused"];

impl Default for Claude {
    fn default() -> Self {
        Self { slots: Vec::new(), summary: None, done_fade: Duration::from_secs(600), jump: true, states: HashMap::new() }
    }
}

impl Claude {
    /// The configured look for `state`, or the built-in one.
    pub fn style(&self, state: &str) -> StyleSpec {
        self.states.get(state).cloned().unwrap_or_else(|| {
            let full = |color: &str, effect| StyleSpec::Full { color: color.into(), effect, ttl: None };
            match state {
                "working" => full("#0060ff", Effect::Pulse),
                "waiting" => full("#ffa000", Effect::Blink),
                "done" => full("#00ff40", Effect::Solid),
                _ => full("#101828", Effect::Solid),
            }
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Shells {
    pub pwsh: String,
    pub bash: String,
    /// Terminal used for `terminal = true` steps (Windows Terminal).
    pub terminal: String,
}

impl Default for Shells {
    fn default() -> Self {
        let git_bash = r"C:\Program Files\Git\bin\bash.exe";
        Self {
            pwsh: "pwsh".into(),
            bash: if Path::new(git_bash).exists() { git_bash.into() } else { "bash".into() },
            terminal: "wt".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Power {
    #[serde(with = "humantime_serde")]
    pub dim_after: Option<Duration>,
    pub dim_brightness: f32,
    #[serde(with = "humantime_serde")]
    pub off_after: Option<Duration>,
    pub keep_signals: bool,
}

impl Default for Power {
    fn default() -> Self {
        Self { dim_after: None, dim_brightness: 0.25, off_after: None, keep_signals: true }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Lighting {
    pub brightness: f32,
    pub fps: u32,
    #[serde(rename = "layer")]
    pub layers: Vec<Layer>,
    /// How strongly a profile's `accent` tints the base layers (0..1).
    pub accent_strength: f32,
    /// Light keys that have app-specific bindings in the focused app.
    pub show_bindings: bool,
    /// Tap Fn alone to show a cheat sheet: dim everything and light the Fn bindings.
    /// (Not while Fn is held: the keyboard's firmware owns the lights then.)
    pub fn_overlay: bool,
    #[serde(with = "humantime_serde")]
    pub fn_overlay_time: Duration,
    /// Brightness of unbound keys during the Fn overlay.
    pub fn_dim: f32,
    pub binding_colors: BindingColors,
}

impl Default for Lighting {
    fn default() -> Self {
        Self {
            brightness: 1.0,
            fps: 30,
            layers: Vec::new(),
            accent_strength: 0.5,
            show_bindings: true,
            fn_overlay: true,
            fn_overlay_time: Duration::from_secs(4),
            fn_dim: 0.08,
            binding_colors: BindingColors::default(),
        }
    }
}

/// Colors for bound keys in the overlays, by what the binding does.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BindingColors {
    pub keys: String,
    pub text: String,
    pub run: String,
    pub shell: String,
    pub media: String,
    #[serde(rename = "macro")]
    pub macro_: String,
}

impl Default for BindingColors {
    fn default() -> Self {
        Self {
            keys: "#ffffff".into(),
            text: "#00c8ff".into(),
            run: "#00ff50".into(),
            shell: "#ffa000".into(),
            media: "#ff40ff".into(),
            macro_: "#a060ff".into(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Layer {
    Static {
        groups: Vec<Group>,
    },
    Wave {
        keys: Vec<String>,
        colors: Vec<String>,
        #[serde(default)]
        angle: f32,
        #[serde(default = "default_wavelength")]
        wavelength: f32,
        #[serde(default = "default_period", with = "humantime_serde")]
        period: Duration,
        #[serde(default)]
        split: bool,
    },
    Breathing {
        keys: Vec<String>,
        colors: Vec<String>,
        #[serde(default = "default_period", with = "humantime_serde")]
        period: Duration,
    },
    /// Each group shows one color, moving through `colors` (the spectrum by default),
    /// with the groups spaced evenly around the cycle.
    Cycle {
        groups: Vec<Vec<String>>,
        #[serde(default = "spectrum")]
        colors: Vec<String>,
        #[serde(default = "default_cycle_period", with = "humantime_serde")]
        period: Duration,
    },
    Reactive {
        keys: Vec<String>,
        color: String,
        #[serde(default = "default_fade", with = "humantime_serde")]
        fade: Duration,
    },
}

fn default_wavelength() -> f32 {
    12.0
}
fn default_period() -> Duration {
    Duration::from_secs(3)
}
fn spectrum() -> Vec<String> {
    ["#ff0000", "#ffff00", "#00ff00", "#00ffff", "#0000ff", "#ff00ff"].map(String::from).to_vec()
}
fn default_cycle_period() -> Duration {
    Duration::from_secs(30)
}
fn default_fade() -> Duration {
    Duration::from_millis(800)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub color: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signal {
    pub key: String,
    #[serde(default)]
    pub states: HashMap<String, StyleSpec>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StyleSpec {
    Color(String),
    Full {
        color: String,
        #[serde(default)]
        effect: Effect,
        #[serde(default, with = "humantime_serde")]
        ttl: Option<Duration>,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    #[default]
    Solid,
    Pulse,
    Blink,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    pub fn to_vec(&self) -> Vec<String> {
        match self {
            OneOrMany::One(s) => vec![s.clone()],
            OneOrMany::Many(v) => v.clone(),
        }
    }
}

// ------------------------------------------------------------------ macros

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacroDef {
    pub steps: Vec<Step>,
    #[serde(default)]
    pub feedback: bool,
}

/// One macro step. Exactly one of the "kind" fields must be set; the rest are options.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    // kinds
    pub keys: Option<OneOrMany>,
    pub text: Option<String>,
    pub run: Option<String>,
    pub pwsh: Option<String>,
    pub bash: Option<String>,
    pub cmd: Option<String>,
    /// Alias for `cmd` (hidden).
    pub shell: Option<String>,
    pub media: Option<Media>,
    pub focus: Option<Focus>,
    #[serde(default, with = "humantime_serde")]
    pub wait: Option<Duration>,
    #[serde(rename = "if")]
    pub if_: Option<Cond>,
    pub require: Option<Cond>,
    pub prompt: Option<String>,
    pub clipboard: Option<String>,
    #[serde(rename = "macro")]
    pub macro_: Option<String>,
    /// Jump to the Claude Code session in slot N (1-based).
    pub claude: Option<usize>,

    // options
    /// keys: pause between chords
    #[serde(default, with = "humantime_serde")]
    pub delay: Option<Duration>,
    /// pwsh/bash/cmd: run visibly in a new terminal tab
    pub terminal: Option<bool>,
    /// pwsh/bash/cmd: don't wait for the command to finish
    pub background: Option<bool>,
    /// if: steps when the condition holds / doesn't
    pub then: Option<Vec<Step>>,
    #[serde(rename = "else")]
    pub else_: Option<Vec<Step>>,
    /// prompt: variable name, default value, remember last answer
    pub var: Option<String>,
    pub default: Option<String>,
    pub remember: Option<bool>,
    /// binding-level: light the key while running, then green/red
    pub feedback: Option<bool>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Media {
    Play,
    Next,
    Prev,
    Mute,
    VolumeUp,
    VolumeDown,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Focus {
    pub exe: String,
    pub run: Option<String>,
}

/// All given checks must pass.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cond {
    /// focused app's exe name(s)
    pub focused: Option<OneOrMany>,
    /// regex on the focused window's title
    pub title: Option<String>,
    /// exe name(s), any of which is running
    pub running: Option<OneOrMany>,
    /// regex on the clipboard text
    pub clipboard: Option<String>,
    pub not: Option<Box<Cond>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StepRef {
    /// name of a [macros.*] entry
    Name(String),
    Inline(Box<Step>),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gestures {
    pub tap: Option<StepRef>,
    pub hold: Option<StepRef>,
    pub double: Option<StepRef>,
    #[serde(default, with = "humantime_serde")]
    pub hold_time: Option<Duration>,
    #[serde(default, with = "humantime_serde")]
    pub double_time: Option<Duration>,
    pub feedback: Option<bool>,
}

pub struct BindingSpec {
    pub action: BindingAction,
    /// Lights the key in this color instead of the one for what it does.
    pub color: Option<[u8; 3]>,
}

pub enum BindingAction {
    Single(Step),
    Gestures(Gestures),
}

pub fn parse_binding(v: &toml::Value) -> Result<BindingSpec> {
    let mut table = v.as_table().context("a binding must be a table, e.g. { keys = \"Ctrl+T\" }")?.clone();
    // Taken out here because it belongs to the key: steps inside macros can't have one.
    let color = table
        .remove("color")
        .map(|c| crate::layout::parse_color(c.as_str().context("must be a string, e.g. \"#ff0000\"")?))
        .transpose()
        .context("color")?;
    let gestures = ["tap", "hold", "double"].iter().any(|k| table.contains_key(*k));
    let v = toml::Value::Table(table);
    let action = if gestures {
        BindingAction::Gestures(v.try_into()?)
    } else {
        let step: Step = v.try_into()?;
        step.validate()?;
        BindingAction::Single(step)
    };
    Ok(BindingSpec { action, color })
}

impl Step {
    pub fn validate(&self) -> Result<()> {
        let kinds = [
            ("keys", self.keys.is_some()),
            ("text", self.text.is_some()),
            ("run", self.run.is_some()),
            ("pwsh", self.pwsh.is_some()),
            ("bash", self.bash.is_some()),
            ("cmd", self.cmd.is_some()),
            ("shell", self.shell.is_some()),
            ("media", self.media.is_some()),
            ("focus", self.focus.is_some()),
            ("wait", self.wait.is_some()),
            ("if", self.if_.is_some()),
            ("require", self.require.is_some()),
            ("prompt", self.prompt.is_some()),
            ("clipboard", self.clipboard.is_some()),
            ("macro", self.macro_.is_some()),
            ("claude", self.claude.is_some()),
        ];
        let set: Vec<&str> = kinds.iter().filter(|(_, s)| *s).map(|(k, _)| *k).collect();
        match set.as_slice() {
            [_] => {}
            [] => bail!("a step needs one of: {}", kinds.map(|(k, _)| k).join(", ")),
            many => bail!("a step can only do one thing, but has: {}", many.join(", ")),
        }
        let kind = set[0];
        let only = |field: &str, present: bool, allowed: &[&str]| -> Result<()> {
            if present && !allowed.contains(&kind) {
                bail!("'{field}' only applies to {} steps", allowed.join("/"));
            }
            Ok(())
        };
        only("delay", self.delay.is_some(), &["keys"])?;
        only("terminal", self.terminal.is_some(), &["pwsh", "bash", "cmd"])?;
        only("background", self.background.is_some(), &["pwsh", "bash", "cmd", "shell"])?;
        only("then", self.then.is_some(), &["if"])?;
        only("else", self.else_.is_some(), &["if"])?;
        only("var", self.var.is_some(), &["prompt"])?;
        only("default", self.default.is_some(), &["prompt"])?;
        only("remember", self.remember.is_some(), &["prompt"])?;
        if kind == "prompt" && self.var.is_none() {
            bail!("a prompt step needs `var = \"name\"`");
        }
        for s in self.then.iter().chain(self.else_.iter()).flatten() {
            s.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(rename = "match")]
    pub matcher: Match,
    #[serde(default)]
    pub bindings: HashMap<String, toml::Value>,
    /// Tint the base lighting toward this color while the app is focused.
    pub accent: Option<String>,
    /// Extra lighting layers drawn over the base layers while the app is focused.
    #[serde(default, rename = "layer")]
    pub layers: Vec<Layer>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Match {
    pub exe: OneOrMany,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let cfg: Config = toml::from_str(text)?;
        // Durations end up added to clock times; far-off ones would overflow.
        at_most("lighting.fn_overlay_time", Some(cfg.lighting.fn_overlay_time), Duration::from_secs(60))?;
        at_most("git.interval", Some(cfg.git.interval), Duration::from_secs(86400))?;
        for (name, m) in &cfg.macros {
            for s in &m.steps {
                s.validate().with_context(|| format!("macro '{name}'"))?;
            }
        }
        Ok(cfg)
    }

    pub fn default_path() -> PathBuf {
        app_dir().join("config.toml")
    }

    /// Values from `env_file` (KEY=VALUE lines; # comments; optional quotes).
    pub fn env_values(&self) -> Result<HashMap<String, String>> {
        let Some(path) = &self.env_file else { return Ok(HashMap::new()) };
        let path = expand_home(path);
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading env_file {}", path.display()))?;
        Ok(parse_env(&text))
    }
}

pub fn app_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("microrzr")
}

/// Refuse a duration setting longer than `max`.
pub fn at_most(name: &str, d: Option<Duration>, max: Duration) -> Result<()> {
    if d.is_some_and(|d| d > max) {
        bail!("{name} can be at most {}", humantime_serde::re::humantime::format_duration(max));
    }
    Ok(())
}

/// Replace `path` with `contents` all at once: a crash or power cut mid-write leaves the
/// old file, not half of the new one.
pub fn write_atomic(path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

pub fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix("~") {
        Some(rest) => {
            let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        None => PathBuf::from(p),
    }
}

pub fn parse_env(text: &str) -> HashMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("export ").unwrap_or(l).split_once('='))
        .map(|(k, v)| {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(v);
            (k.trim().to_string(), v.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn example() -> Config {
        Config::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config.toml")).unwrap()
    }

    #[test]
    fn example_config_parses() {
        let cfg = example();
        assert!(!cfg.lighting.layers.is_empty());
        for (k, v) in cfg.bindings.iter().chain(cfg.profiles.values().flat_map(|p| p.bindings.iter())) {
            parse_binding(v).unwrap_or_else(|e| panic!("binding {k}: {e:#}"));
        }
    }

    /// Every TOML block in the user guide is a config that loads.
    #[test]
    fn docs_examples_load() {
        let layout = crate::layout::Layout::blackwidow_v4();
        let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
        let mut checked = 0;
        for entry in std::fs::read_dir(docs).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "md") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let mut lines = text.lines();
            while let Some(line) = lines.next() {
                if line.trim() != "```toml" {
                    continue;
                }
                let block: Vec<&str> = lines.by_ref().take_while(|l| l.trim() != "```").collect();
                let block = block.join("\n");
                if block.contains("--8<--") {
                    continue; // includes examples/config.toml, tested above
                }
                let load = || -> Result<()> {
                    let mut cfg = Config::parse(&block)?;
                    cfg.env_file = None;
                    crate::bindings::Bindings::from_config(&cfg, &layout)?;
                    crate::lighting::Lighting::from_config(&cfg, &layout)?;
                    Ok(())
                };
                load().unwrap_or_else(|e| panic!("{}: {e:#}\n{block}", path.display()));
                checked += 1;
            }
        }
        assert!(checked >= 15, "only found {checked} examples");
    }

    #[test]
    fn durations_have_limits() {
        let e = Config::parse("[git]\ninterval = \"1000y\"").unwrap_err().to_string();
        assert!(e.contains("git.interval can be at most 1day"), "{e}");
        assert!(Config::parse("[lighting]\nfn_overlay_time = \"2h\"").is_err());
        let layout = crate::layout::Layout::blackwidow_v4();
        let cfg = Config::parse("[bindings]\nM1 = { tap = { keys = \"A\" }, hold_time = \"1h\" }").unwrap();
        let Err(e) = crate::bindings::Bindings::from_config(&cfg, &layout) else { panic!("accepted a 1h hold_time") };
        let e = format!("{e:#}");
        assert!(e.contains("hold_time can be at most 10s"), "{e}");
    }

    #[test]
    fn step_validation() {
        let bad = |s: &str| {
            let cfg = format!("[macros.x]\nsteps = [{s}]");
            Config::parse(&cfg).is_err()
        };
        assert!(bad("{ }"));
        assert!(bad("{ keys = \"A\", text = \"b\" }"));
        assert!(bad("{ text = \"b\", delay = \"1s\" }"));
        assert!(bad("{ prompt = \"Name?\" }"));
        assert!(!bad("{ prompt = \"Name?\", var = \"name\" }"));
        assert!(!bad("{ if = { focused = \"x.exe\" }, then = [{ text = \"a\" }], else = [{ wait = \"1s\" }] }"));
    }

    #[test]
    fn env_file_parsing() {
        let env = parse_env("# c\nA=1\nexport B = \"two words\"\nC='x=y'\n\n");
        assert_eq!(env["A"], "1");
        assert_eq!(env["B"], "two words");
        assert_eq!(env["C"], "x=y");
    }
}
