//! Resolves config bindings ("Fn+M6", "M2", "Ctrl+WheelUp") into triggers -> bindings
//! (tap / hold / double-tap macros), with per-app profile overrides.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::config::{self, BindingAction, Config, StepRef};
use crate::layout::Layout;
use crate::macros::{Macro, Runtime, Step};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Input {
    /// Driver-mode code from the vendor collection (M-keys, media keys).
    Special(u8),
    /// Regular key, as seen by the low-level keyboard hook.
    Scan(u16, bool),
    WheelUp,
    WheelDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Trigger {
    pub with_fn: bool,
    /// Held modifiers: CTRL | SHIFT | ALT.
    pub mods: u8,
    pub input: Input,
}

pub const CTRL: u8 = 1;
pub const SHIFT: u8 = 2;
pub const ALT: u8 = 4;

#[derive(Debug)]
pub struct Binding {
    pub tap: Option<Arc<Macro>>,
    pub hold: Option<Arc<Macro>>,
    pub double: Option<Arc<Macro>>,
    pub hold_time: Duration,
    pub double_time: Duration,
    /// Overrides the macro's own `feedback` setting.
    pub feedback: Option<bool>,
    /// Overrides the key's color in the overlays.
    pub color: Option<[u8; 3]>,
    /// The trigger's modifiers: let go of while the macro sends keys.
    pub mods: u8,
}

/// What a binding does, for color-coding bound keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindKind {
    Keys,
    Text,
    Run,
    Shell,
    Media,
    Macro,
    /// The binding sets its own color.
    Custom([u8; 3]),
}

impl Binding {
    /// Plain bindings fire on key-down; gesture bindings wait for release/timeouts.
    pub fn is_simple(&self) -> bool {
        self.hold.is_none() && self.double.is_none()
    }

    /// A binding's own color wins. Otherwise single-action bindings get that action's kind;
    /// gestures and multi-step macros are `Macro`.
    pub fn kind(&self) -> BindKind {
        if let Some(c) = self.color {
            return BindKind::Custom(c);
        }
        let Some(tap) = self.tap.as_ref().filter(|_| self.is_simple()) else { return BindKind::Macro };
        let actions: Vec<BindKind> = tap
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Keys { .. } => Some(BindKind::Keys),
                Step::Text(_) => Some(BindKind::Text),
                Step::Run(_) | Step::Focus { .. } | Step::ClaudeJump(_) => Some(BindKind::Run),
                Step::Shell { .. } => Some(BindKind::Shell),
                Step::Media(_) => Some(BindKind::Media),
                Step::Call(_) | Step::Prompt { .. } | Step::Clipboard(_) | Step::If { .. } => Some(BindKind::Macro),
                Step::Wait(_) | Step::Require(_) => None,
            })
            .collect();
        match actions.as_slice() {
            [one] => *one,
            _ => BindKind::Macro,
        }
    }
}

type Map = HashMap<Trigger, Arc<Binding>>;

/// Everything derived from the config that input handling needs; swapped on reload.
pub struct Bindings {
    default: Map,
    /// (normalized exe names, overrides)
    profiles: Vec<(Vec<String>, Map)>,
    pub runtime: Arc<Runtime>,
}

pub const FN_CODE: u8 = 0x01;

impl Bindings {
    pub fn from_config(cfg: &Config, layout: &Layout) -> Result<Self> {
        let runtime = Arc::new(Runtime::from_config(cfg)?);
        let mut default = compile(&cfg.bindings, layout, &runtime, "bindings")?;
        if cfg.claude.jump {
            // Fn+<slot key> jumps to that session, unless bound to something else.
            for (i, key) in cfg.claude.slots.iter().enumerate() {
                let t = parse_trigger(&format!("Fn+{key}"), layout).context("claude.slots")?;
                default.entry(t).or_insert_with(|| {
                    let tap = Macro { name: format!("claude.jump{}", i + 1), steps: vec![Step::ClaudeJump(i)], feedback: true };
                    Arc::new(Binding {
                        tap: Some(Arc::new(tap)),
                        hold: None,
                        double: None,
                        hold_time: Duration::ZERO,
                        double_time: Duration::ZERO,
                        feedback: Some(true),
                        color: None,
                        mods: 0,
                    })
                });
            }
        }
        let mut profiles = Vec::new();
        for (name, p) in &cfg.profiles {
            let exes = p.matcher.exe.to_vec().iter().map(|e| crate::win::normalize_exe(e)).collect();
            let map = compile(&p.bindings, layout, &runtime, name).with_context(|| format!("profile '{name}'"))?;
            profiles.push((exes, map));
        }
        Ok(Self { default, profiles, runtime })
    }

    /// Keys to highlight in the focused app. With `with_fn`: every Fn binding (profile
    /// overrides included). Without: only the profile's own (non-Fn) bindings.
    pub fn overlay(&self, fg_exe: &str, with_fn: bool) -> Vec<(Input, BindKind)> {
        let mut out: HashMap<Input, BindKind> = HashMap::new();
        let mut add = |m: &Map| {
            for (t, b) in m {
                if t.with_fn == with_fn && t.mods == 0 {
                    out.insert(t.input, b.kind());
                }
            }
        };
        if with_fn {
            add(&self.default);
        }
        // Earlier profiles win in lookup(), so apply them last.
        for (_, m) in self.profiles.iter().filter(|(exes, _)| exes.iter().any(|e| e == fg_exe)).rev() {
            add(m);
        }
        out.into_iter().collect()
    }

    /// Binding for `trigger` given the focused app's exe name (lowercase). A binding
    /// without modifiers also fires while some are held, unless there's one for them.
    pub fn lookup(&self, trigger: &Trigger, fg_exe: &str) -> Option<Arc<Binding>> {
        let find = |t: &Trigger| {
            self.profiles
                .iter()
                .filter(|(exes, _)| exes.iter().any(|e| e == fg_exe))
                .find_map(|(_, m)| m.get(t))
                .or_else(|| self.default.get(t))
                .cloned()
        };
        find(trigger).or_else(|| find(&Trigger { mods: 0, ..*trigger }))
    }
}

fn resolve(r: &StepRef, runtime: &Runtime, label: String) -> Result<Arc<Macro>> {
    match r {
        StepRef::Name(n) => runtime.macros.get(n).cloned().with_context(|| format!("unknown macro '{n}'")),
        StepRef::Inline(step) => {
            step.validate()?;
            Ok(Arc::new(Macro::compile(&label, std::slice::from_ref(step), false)?))
        }
    }
}

fn compile(bindings: &HashMap<String, toml::Value>, layout: &Layout, runtime: &Runtime, scope: &str) -> Result<Map> {
    bindings
        .iter()
        .map(|(k, v)| {
            let ctx = || format!("binding '{k}'");
            let t = parse_trigger(k, layout).with_context(ctx)?;
            let label = |g: &str| format!("{scope}.{k}{g}");
            let spec = config::parse_binding(v).with_context(ctx)?;
            let color = spec.color;
            let binding = match spec.action {
                BindingAction::Single(step) => Binding {
                    tap: Some(Arc::new(Macro::compile(&label(""), std::slice::from_ref(&step), false).with_context(ctx)?)),
                    hold: None,
                    double: None,
                    hold_time: Duration::ZERO,
                    double_time: Duration::ZERO,
                    feedback: step.feedback,
                    color,
                    mods: t.mods,
                },
                BindingAction::Gestures(g) => {
                    for (name, d) in [("hold_time", g.hold_time), ("double_time", g.double_time)] {
                        crate::config::at_most(name, d, Duration::from_secs(10)).with_context(ctx)?;
                    }
                    let get = |r: &Option<StepRef>, name: &str| {
                        r.as_ref().map(|r| resolve(r, runtime, label(&format!(".{name}")))).transpose().with_context(ctx)
                    };
                    Binding {
                        tap: get(&g.tap, "tap")?,
                        hold: get(&g.hold, "hold")?,
                        double: get(&g.double, "double")?,
                        hold_time: g.hold_time.unwrap_or(Duration::from_millis(350)),
                        double_time: g.double_time.unwrap_or(Duration::from_millis(250)),
                        feedback: g.feedback,
                        color,
                        mods: t.mods,
                    }
                }
            };
            Ok((t, Arc::new(binding)))
        })
        .collect()
}

pub fn parse_trigger(s: &str, layout: &Layout) -> Result<Trigger> {
    let (mut with_fn, mut mods) = (false, 0);
    let mut name = s.trim();
    while let Some((m, rest)) = name.split_once('+') {
        match m.trim().to_ascii_lowercase().as_str() {
            "fn" => with_fn = true,
            "ctrl" => mods |= CTRL,
            "shift" => mods |= SHIFT,
            "alt" => mods |= ALT,
            m => bail!("'{m}+' isn't supported in triggers (use Fn, Ctrl, Shift or Alt)"),
        }
        name = rest.trim();
    }
    let input = match name.to_ascii_lowercase().as_str() {
        "wheelup" => Input::WheelUp,
        "wheeldown" => Input::WheelDown,
        "fn" => bail!("Fn on its own can't be bound"),
        _ => {
            let k = layout.key(name)?;
            match (k.code, k.scan) {
                (Some(code), _) => Input::Special(code),
                (None, Some(scan)) => Input::Scan(scan, k.ext),
                _ => bail!("key '{name}' has no input code"),
            }
        }
    };
    Ok(Trigger { with_fn, mods, input })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers() {
        let l = Layout::blackwidow_v4();
        assert_eq!(parse_trigger("Fn+M6", &l).unwrap(), Trigger { with_fn: true, mods: 0, input: Input::Special(0x25) });
        assert_eq!(parse_trigger("M1", &l).unwrap(), Trigger { with_fn: false, mods: 0, input: Input::Special(0x20) });
        assert_eq!(parse_trigger("Fn+Enter", &l).unwrap(), Trigger { with_fn: true, mods: 0, input: Input::Scan(0x1C, false) });
        assert_eq!(parse_trigger("Fn+WheelUp", &l).unwrap(), Trigger { with_fn: true, mods: 0, input: Input::WheelUp });
        assert_eq!(parse_trigger("Ctrl+WheelUp", &l).unwrap(), Trigger { with_fn: false, mods: CTRL, input: Input::WheelUp });
        assert_eq!(parse_trigger("Ctrl+Fn+M6", &l).unwrap(), Trigger { with_fn: true, mods: CTRL, input: Input::Special(0x25) });
        assert!(parse_trigger("Win+A", &l).is_err());
    }

    #[test]
    fn modifiers() {
        let cfg = Config::parse(
            r#"
            [bindings]
            M1 = { keys = "F13" }
            "Ctrl+M1" = { keys = "F14" }
            M2 = { keys = "F15" }
            "Ctrl+M3" = { keys = "F16" }
            "#,
        )
        .unwrap();
        let b = Bindings::from_config(&cfg, &Layout::blackwidow_v4()).unwrap();
        let mods = |mods, code| b.lookup(&Trigger { with_fn: false, mods, input: Input::Special(code) }, "").map(|b| b.mods);
        assert_eq!(mods(CTRL, 0x20), Some(CTRL));
        assert_eq!(mods(0, 0x20), Some(0));
        assert_eq!(mods(CTRL | SHIFT, 0x20), Some(0), "only exact combinations match");
        assert_eq!(mods(CTRL, 0x21), Some(0), "falls back to the plain binding");
        assert_eq!(mods(0, 0x22), None);
    }

    fn example() -> Bindings {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config.toml");
        Bindings::from_config(&Config::load(&path).unwrap(), &Layout::blackwidow_v4()).unwrap()
    }

    #[test]
    fn profile_overrides_fall_through() {
        let b = example();
        let m2 = Trigger { with_fn: false, mods: 0, input: Input::Special(0x21) };
        let m3 = Trigger { with_fn: false, mods: 0, input: Input::Special(0x22) };
        let first = |b: Arc<Binding>| b.tap.as_ref().unwrap().steps.first().map(|s| format!("{s:?}")).unwrap();
        assert!(first(b.lookup(&m2, "msedge.exe").unwrap()).starts_with("Keys"));
        assert!(first(b.lookup(&m2, "windowsterminal.exe").unwrap()).starts_with("Run"));
        assert!(first(b.lookup(&m3, "msedge.exe").unwrap()).starts_with("Run"));
    }

    #[test]
    fn gestures_compile() {
        let cfg = Config::parse(
            r#"
            [macros.hello]
            steps = [{ text = "hi" }]
            [bindings]
            M5 = { tap = "hello", hold = { keys = "Ctrl+C" }, hold_time = "500ms", feedback = true }
            "#,
        )
        .unwrap();
        let b = Bindings::from_config(&cfg, &Layout::blackwidow_v4()).unwrap();
        let m5 = b.lookup(&Trigger { with_fn: false, mods: 0, input: Input::Special(0x24) }, "").unwrap();
        assert!(!m5.is_simple());
        assert_eq!(m5.hold_time, Duration::from_millis(500));
        assert!(matches!(m5.hold.as_ref().unwrap().steps[0], Step::Keys { .. }));
        assert_eq!(m5.tap.as_ref().unwrap().name, "hello");

        let bad = Config::parse("[bindings]\nM5 = { tap = \"missing\" }").unwrap();
        assert!(Bindings::from_config(&bad, &Layout::blackwidow_v4()).is_err());
    }

    #[test]
    fn binding_colors() {
        let layout = Layout::blackwidow_v4();
        let cfg = Config::parse(
            r##"
            [bindings]
            "Fn+M4" = { keys = "A", color = "#0000ff" }
            [profiles.teams]
            match = { exe = "ms-teams.exe" }
            [profiles.teams.bindings]
            M1 = { keys = "Ctrl+Shift+M", color = "#ff0000" }
            M2 = { keys = "Ctrl+Shift+O" }
            M3 = { tap = { keys = "A" }, hold = { keys = "B" }, color = "#00ff00" }
            "##,
        )
        .unwrap();
        let b = Bindings::from_config(&cfg, &layout).unwrap();
        let kind = |with_fn, code| {
            let keys = b.overlay("ms-teams.exe", with_fn);
            keys.into_iter().find(|(i, _)| *i == Input::Special(code)).map(|(_, k)| k)
        };
        assert_eq!(kind(false, 0x20), Some(BindKind::Custom([255, 0, 0])));
        assert_eq!(kind(false, 0x21), Some(BindKind::Keys), "others keep their usual color");
        assert_eq!(kind(false, 0x22), Some(BindKind::Custom([0, 255, 0])));
        assert_eq!(kind(true, 0x23), Some(BindKind::Custom([0, 0, 255])));

        for bad in ["\"nope\"", "5"] {
            let cfg = Config::parse(&format!("[bindings]\nM1 = {{ keys = \"A\", color = {bad} }}")).unwrap();
            let Err(e) = Bindings::from_config(&cfg, &layout) else { panic!("accepted color {bad}") };
            let e = format!("{e:#}");
            assert!(e.contains("binding 'M1': color"), "{e}");
        }
        // Only the key has a color, not the steps it runs.
        assert!(Config::parse("[macros.x]\nsteps = [{ keys = \"A\", color = \"red\" }]").is_err());
    }

    #[test]
    fn overlay_and_kinds() {
        let b = example();
        // Edge's own bindings: M2 (keys) and M5 (keys) in the example config
        let edge = b.overlay("msedge.exe", false);
        assert_eq!(edge.len(), 2);
        assert!(edge.iter().all(|(_, k)| *k == BindKind::Keys));
        assert!(b.overlay("notepad.exe", false).is_empty());
        // Fn layer: defaults (Fn+C, Fn+Backspace, Fn+Esc, wheel, Fn+M6)
        let fns = b.overlay("notepad.exe", true);
        assert!(fns.len() >= 5);
        let m6 = fns.iter().find(|(i, _)| *i == Input::Special(0x25)).unwrap();
        assert_eq!(m6.1, BindKind::Run); // focus counts as run
    }
}
