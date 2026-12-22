//! Layered lighting: config layers -> app accent/layers -> bound-key overlays -> signals -> feedback.

use std::collections::HashMap;
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::config::{self, Config, Effect, StyleSpec};
use crate::bindings::BindKind;
use crate::input::FeedbackKind;
use crate::keys;
use crate::layout::{Layout, parse_color};

type Rgb = [f32; 3];
pub type Cell = (usize, usize);
pub type Frame = Vec<Vec<[u8; 3]>>;

enum Layer {
    Static(Vec<(Cell, Rgb)>),
    Wave { cells: Vec<Cell>, colors: Vec<Rgb>, dir: (f32, f32), wavelength: f32, period: f32, split: bool },
    Breathing { cells: Vec<Cell>, colors: Vec<Rgb>, period: f32 },
    /// `colors` is closed (last == first) so the cycle wraps smoothly.
    Cycle { groups: Vec<Vec<Cell>>, colors: Vec<Rgb>, period: f32 },
    Reactive { cells: Vec<Cell>, color: Rgb, fade: f32 },
}

#[derive(Clone, Copy)]
struct Style {
    color: Rgb,
    effect: Effect,
    ttl: Option<Duration>,
}

struct SignalDef {
    cell: Cell,
    states: HashMap<String, Style>,
}

struct Active {
    cell: Cell,
    style: Style,
    since: Instant,
    state: String,
}

pub struct Lighting {
    rows: usize,
    cols: usize,
    brightness: f32,
    layers: Vec<Layer>,
    pressed: HashMap<Cell, Instant>,
    signal_defs: HashMap<String, SignalDef>,
    active: HashMap<String, Active>,
    feedback: HashMap<Cell, (FeedbackKind, Instant)>,
    epoch: Instant,
    profiles: Vec<ProfileLook>,
    accent_strength: f32,
    show_bindings: bool,
    fn_overlay: bool,
    fn_dim: f32,
    /// keys, text, run, shell, media, macro
    kind_colors: [Rgb; 6],
    fn_cell: Option<Cell>,
    /// Claude Code session slots and their looks (idle, working, waiting, done).
    claude_cells: Vec<Cell>,
    claude_styles: [Style; 4],
    /// The look of the session whose terminal tab is in front (None: as its state).
    claude_focused: Option<Style>,
}

const CLAUDE_PREFIX: &str = "claude-slot#";

const OK_FLASH: f32 = 1.0;
const FAIL_FLASH: f32 = 2.0;

fn rgb(s: &str) -> Result<Rgb> {
    let c = parse_color(s)?;
    Ok([c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0])
}

fn colors(list: &[String]) -> Result<Vec<Rgb>> {
    if list.is_empty() {
        bail!("needs at least one color");
    }
    list.iter().map(|s| rgb(s)).collect()
}

fn style(spec: &StyleSpec) -> Result<Style> {
    Ok(match spec {
        StyleSpec::Color(c) => Style { color: rgb(c)?, effect: Effect::Solid, ttl: None },
        StyleSpec::Full { color, effect, ttl } => Style { color: rgb(color)?, effect: *effect, ttl: *ttl },
    })
}

fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn scale(c: Rgb, f: f32) -> Rgb {
    [c[0] * f, c[1] * f, c[2] * f]
}

/// Sample a color gradient at position p in [0, 1).
fn gradient(colors: &[Rgb], p: f32) -> Rgb {
    if colors.len() == 1 {
        return colors[0];
    }
    let x = p.rem_euclid(1.0) * (colors.len() - 1) as f32;
    let i = (x as usize).min(colors.len() - 2);
    lerp(colors[i], colors[i + 1], x - i as f32)
}

/// A profile's look: accent tint and extra layers while its app is focused.
struct ProfileLook {
    exes: Vec<String>,
    accent: Option<Rgb>,
    layers: Vec<Layer>,
}

/// Per-frame context from the input side.
pub struct View<'a> {
    pub exe: &'a str,
    /// Show the Fn cheat sheet (after a lone Fn tap).
    pub fn_held: bool,
    /// Keys to highlight: the Fn bindings during the cheat sheet, else the app's own bindings.
    pub bound: &'a [(Cell, BindKind)],
}

fn compile_layers(list: &[config::Layer], layout: &Layout, scope: &str) -> Result<Vec<Layer>> {
    let mut layers = Vec::new();
    for (i, l) in list.iter().enumerate() {
        let ctx = || format!("{scope} layer #{}", i + 1);
        layers.push(match l {
            config::Layer::Static { groups } => {
                let mut cells = Vec::new();
                for g in groups {
                    let c = rgb(&g.color).with_context(ctx)?;
                    cells.extend(keys::cells(layout, &g.keys).with_context(ctx)?.into_iter().map(|cell| (cell, c)));
                }
                Layer::Static(cells)
            }
            config::Layer::Wave { keys: k, colors: c, angle, wavelength, period, split } => Layer::Wave {
                cells: keys::cells(layout, k).with_context(ctx)?,
                colors: colors(c).with_context(ctx)?,
                dir: (angle.to_radians().cos(), angle.to_radians().sin()),
                wavelength: wavelength.max(0.1),
                period: period.as_secs_f32().max(0.05),
                split: *split,
            },
            config::Layer::Breathing { keys: k, colors: c, period } => Layer::Breathing {
                cells: keys::cells(layout, k).with_context(ctx)?,
                colors: colors(c).with_context(ctx)?,
                period: period.as_secs_f32().max(0.05),
            },
            config::Layer::Cycle { groups, colors: c, period } => {
                if groups.is_empty() {
                    return Err(anyhow::anyhow!("needs at least one group of keys")).with_context(ctx);
                }
                let mut colors = colors(c).with_context(ctx)?;
                if colors.len() > 1 && colors.first() != colors.last() {
                    colors.push(colors[0]);
                }
                Layer::Cycle {
                    groups: groups.iter().map(|g| keys::cells(layout, g)).collect::<Result<_>>().with_context(ctx)?,
                    colors,
                    period: period.as_secs_f32().max(0.05),
                }
            }
            config::Layer::Reactive { keys: k, color, fade } => Layer::Reactive {
                cells: keys::cells(layout, k).with_context(ctx)?,
                color: rgb(color).with_context(ctx)?,
                fade: fade.as_secs_f32().max(0.01),
            },
        });
    }
    Ok(layers)
}

/// Where `t` seconds falls in a cycle of `period` seconds, in [0, 1).
///
/// `t` is f64 and reduced before converting: as an f32, seconds since the last config
/// reload lose precision within days (62 ms steps after a week), and animations stutter.
fn phase(t: f64, period: f32) -> f32 {
    (t / period as f64).fract() as f32
}

/// Draw layers into `px`; returns whether anything is animating.
fn draw_layers(
    layers: &[Layer],
    px: &mut [Vec<Rgb>],
    t: f64,
    now: Instant,
    pressed: &HashMap<Cell, Instant>,
    cols: usize,
) -> bool {
    let mut animated = false;
    for layer in layers {
        match layer {
            Layer::Static(cells) => {
                for &((r, c), color) in cells {
                    px[r][c] = color;
                }
            }
            Layer::Wave { cells, colors, dir, wavelength, period, split } => {
                animated = true;
                let center = (cols as f32 - 1.0) / 2.0;
                for &(r, c) in cells {
                    let x = if *split { (c as f32 - center).abs() } else { c as f32 };
                    let pos = x * dir.0 + r as f32 * dir.1;
                    px[r][c] = gradient(colors, pos / wavelength - phase(t, *period));
                }
            }
            Layer::Breathing { cells, colors, period } => {
                animated = true;
                let color = colors[((t / *period as f64) as u64 % colors.len() as u64) as usize];
                let k = 0.5 - 0.5 * (phase(t, *period) * TAU).cos();
                for &(r, c) in cells {
                    px[r][c] = scale(color, k);
                }
            }
            Layer::Cycle { groups, colors, period } => {
                animated = true;
                let n = groups.len() as f32;
                for (i, cells) in groups.iter().enumerate() {
                    let color = gradient(colors, phase(t, *period) + i as f32 / n);
                    for &(r, c) in cells {
                        px[r][c] = color;
                    }
                }
            }
            Layer::Reactive { cells, color, fade } => {
                for &cell in cells {
                    if let Some(at) = pressed.get(&cell) {
                        let k = 1.0 - now.duration_since(*at).as_secs_f32() / fade;
                        if k > 0.0 {
                            animated = true;
                            px[cell.0][cell.1] = lerp(px[cell.0][cell.1], *color, k);
                        }
                    }
                }
            }
        }
    }
    animated
}

fn max_fade(layers: &[Layer]) -> f32 {
    layers
        .iter()
        .filter_map(|l| if let Layer::Reactive { fade, .. } = l { Some(*fade) } else { None })
        .fold(0.0, f32::max)
}

impl Lighting {
    pub fn from_config(cfg: &Config, layout: &Layout) -> Result<Self> {
        let layers = compile_layers(&cfg.lighting.layers, layout, "lighting")?;
        let mut profiles = Vec::new();
        for (name, p) in &cfg.profiles {
            let ctx = || format!("profile '{name}'");
            profiles.push(ProfileLook {
                exes: p.matcher.exe.to_vec().iter().map(|e| crate::win::normalize_exe(e)).collect(),
                accent: p.accent.as_deref().map(rgb).transpose().with_context(ctx)?,
                layers: compile_layers(&p.layers, layout, &format!("profile '{name}'"))?,
            });
        }
        let mut signal_defs = HashMap::new();
        for (name, s) in &cfg.signals {
            let ctx = || format!("signal '{name}'");
            let k = layout.key(&s.key).with_context(ctx)?;
            let states = s
                .states
                .iter()
                .map(|(n, spec)| Ok((n.clone(), style(spec).with_context(ctx)?)))
                .collect::<Result<_>>()?;
            signal_defs.insert(name.clone(), SignalDef { cell: (k.row as usize, k.col as usize), states });
        }
        let cl = &cfg.claude;
        for state in cl.states.keys() {
            if !config::CLAUDE_STATES.contains(&state.as_str()) {
                bail!("claude.states: unknown state '{state}' (use {})", config::CLAUDE_STATES.join(", "));
            }
        }
        if let Some(sig) = &cl.summary {
            if !signal_defs.contains_key(sig) {
                bail!("claude.summary: no signal named '{sig}' in [signals]");
            }
        }
        if let Some(sig) = &cfg.git.signal {
            let def = signal_defs.get(sig).with_context(|| format!("git.signal: no signal named '{sig}' in [signals]"))?;
            for st in crate::git::STATES {
                if !def.states.contains_key(st) {
                    bail!("git.signal: signal '{sig}' needs a '{st}' state (all of: {})", crate::git::STATES.join(", "));
                }
            }
        }
        let claude_cells = cl
            .slots
            .iter()
            .map(|k| layout.key(k).map(|k| (k.row as usize, k.col as usize)))
            .collect::<Result<Vec<_>>>()
            .context("claude.slots")?;
        let cs = |s: &str| style(&cl.style(s)).with_context(|| format!("claude.states.{s}"));
        let claude_styles = [cs("idle")?, cs("working")?, cs("waiting")?, cs("done")?];
        let claude_focused = cl.states.get("focused").map(style).transpose().context("claude.states.focused")?;
        let bc = &cfg.lighting.binding_colors;
        let kc = |s: &str| rgb(s).context("lighting.binding_colors");
        Ok(Self {
            rows: layout.matrix.rows as usize,
            cols: layout.matrix.cols as usize,
            brightness: cfg.lighting.brightness.clamp(0.0, 1.0),
            layers,
            profiles,
            accent_strength: cfg.lighting.accent_strength.clamp(0.0, 1.0),
            show_bindings: cfg.lighting.show_bindings,
            fn_overlay: cfg.lighting.fn_overlay,
            fn_dim: cfg.lighting.fn_dim.clamp(0.0, 1.0),
            kind_colors: [kc(&bc.keys)?, kc(&bc.text)?, kc(&bc.run)?, kc(&bc.shell)?, kc(&bc.media)?, kc(&bc.macro_)?],
            fn_cell: layout.key("Fn").ok().map(|k| (k.row as usize, k.col as usize)),
            claude_cells,
            claude_styles,
            claude_focused,
            pressed: HashMap::new(),
            signal_defs,
            active: HashMap::new(),
            feedback: HashMap::new(),
            epoch: Instant::now(),
        })
    }

    /// Keep active signals across a config reload (where they still exist).
    pub fn adopt_signals(&mut self, old: Lighting) {
        for (name, mut a) in old.active {
            if let Some(def) = self.signal_defs.get(&name) {
                a.cell = def.cell;
                self.active.insert(name, a);
            }
        }
    }

    /// Macro progress on a key: pulse while running, then flash green/red.
    pub fn feedback(&mut self, cell: Cell, kind: FeedbackKind) {
        if kind == FeedbackKind::Clear {
            self.feedback.remove(&cell);
        } else {
            self.feedback.insert(cell, (kind, Instant::now()));
        }
    }

    pub fn press(&mut self, cell: Cell) {
        self.pressed.insert(cell, Instant::now());
    }

    pub fn wants_bindings(&self, fn_held: bool) -> bool {
        if fn_held { self.fn_overlay } else { self.show_bindings }
    }

    /// Set signal `name` to a configured state, an ad-hoc color, or "off".
    pub fn set_signal(&mut self, name: &str, state: &str) -> Result<()> {
        let def = self.signal_defs.get(name).with_context(|| format!("unknown signal '{name}' (define it in [signals])"))?;
        if state.eq_ignore_ascii_case("off") {
            self.active.remove(name);
            return Ok(());
        }
        let style = match def.states.get(state) {
            Some(s) => *s,
            None => Style {
                color: rgb(state).with_context(|| format!("signal '{name}' has no state '{state}', and it isn't a color"))?,
                effect: Effect::Solid,
                ttl: None,
            },
        };
        let active = Active { cell: def.cell, style, since: Instant::now(), state: state.to_string() };
        self.active.insert(name.to_string(), active);
        Ok(())
    }

    /// Active signals and their states (Claude slots excluded).
    pub fn signals(&self) -> Vec<(String, String)> {
        let mut v: Vec<_> = self
            .active
            .iter()
            .filter(|(n, _)| !n.starts_with(CLAUDE_PREFIX))
            .map(|(n, a)| (n.clone(), a.state.clone()))
            .collect();
        v.sort();
        v
    }

    /// Show Claude Code sessions: per slot, its state, when it entered it, and whether
    /// its terminal tab is in front.
    pub fn set_claude(&mut self, slots: &[Option<(crate::claude::State, Instant, bool)>]) {
        use crate::claude::State;
        for (i, &cell) in self.claude_cells.iter().enumerate() {
            let name = format!("{CLAUDE_PREFIX}{i}");
            match slots.get(i).copied().flatten() {
                None => {
                    self.active.remove(&name);
                }
                Some((state, since, focused)) => {
                    let style = self.claude_styles[match state {
                        State::Idle => 0,
                        State::Working => 1,
                        State::Waiting => 2,
                        State::Done => 3,
                    }];
                    let style = self.claude_focused.filter(|_| focused).unwrap_or(style);
                    self.active.insert(name, Active { cell, style, since, state: state.name().into() });
                }
            }
        }
    }

    fn kind_color(&self, k: BindKind) -> Rgb {
        self.kind_colors[match k {
            BindKind::Keys => 0,
            BindKind::Text => 1,
            BindKind::Run => 2,
            BindKind::Shell => 3,
            BindKind::Media => 4,
            BindKind::Macro => 5,
            BindKind::Custom(c) => return c.map(|v| v as f32 / 255.0),
        }]
    }

    /// Render a frame. `power` scales the base layers (1 = normal, 0 = off).
    /// Order: base layers -> accent tint -> profile layers -> bound keys / Fn overlay
    /// -> signals -> macro feedback. Returns the frame and whether it is animating.
    pub fn render(&mut self, now: Instant, power: f32, keep_signals: bool, view: &View) -> (Frame, bool) {
        let t = now.duration_since(self.epoch).as_secs_f64();
        let mut px = vec![vec![[0.0f32; 3]; self.cols]; self.rows];
        let base = self.brightness * power;
        let mut animated = false;
        let look = self.profiles.iter().find(|p| p.exes.iter().any(|e| e == view.exe));

        if base > 0.0 {
            animated |= draw_layers(&self.layers, &mut px, t, now, &self.pressed, self.cols);
            if let Some(accent) = look.and_then(|l| l.accent) {
                // Shift hue toward the accent but keep each key's brightness.
                for p in px.iter_mut().flatten() {
                    let lum = p[0].max(p[1]).max(p[2]);
                    *p = lerp(*p, scale(accent, lum), self.accent_strength);
                }
            }
            if let Some(look) = look {
                animated |= draw_layers(&look.layers, &mut px, t, now, &self.pressed, self.cols);
            }
            if view.fn_held && self.fn_overlay {
                for p in px.iter_mut().flatten() {
                    *p = scale(*p, self.fn_dim);
                }
                if let Some((r, c)) = self.fn_cell {
                    px[r][c] = [1.0, 1.0, 1.0];
                }
            }
            if self.wants_bindings(view.fn_held) {
                for &((r, c), kind) in view.bound {
                    px[r][c] = self.kind_color(kind);
                }
            }
            for p in px.iter_mut().flatten() {
                *p = scale(*p, base);
            }
        }
        let fade = max_fade(&self.layers).max(look.map_or(0.0, |l| max_fade(&l.layers)));
        self.pressed.retain(|_, at| now.duration_since(*at).as_secs_f32() < fade);

        self.active.retain(|_, a| a.style.ttl.is_none_or(|ttl| now.duration_since(a.since) < ttl));
        let sig_scale = if keep_signals { self.brightness.max(0.3) } else { base };
        for a in self.active.values() {
            // Signals can stay on for days: keep their age as f64 (see `phase`).
            let age = now.duration_since(a.since).as_secs_f64();
            let k = match a.style.effect {
                Effect::Solid => 1.0,
                Effect::Pulse => 0.3 + 0.7 * (0.5 - 0.5 * (phase(age, 1.6) * TAU).cos()),
                Effect::Blink => {
                    if phase(age, 1.0) < 0.5 { 1.0 } else { 0.05 }
                }
            };
            animated |= a.style.effect != Effect::Solid || a.style.ttl.is_some();
            px[a.cell.0][a.cell.1] = scale(a.style.color, k * sig_scale);
        }

        // Feedback is always full brightness: you just pressed the key.
        self.feedback.retain(|_, (kind, at)| {
            let age = now.duration_since(*at).as_secs_f32();
            match kind {
                FeedbackKind::Ok => age < OK_FLASH,
                FeedbackKind::Fail => age < FAIL_FLASH,
                // A macro can't run longer than a shell step's timeout (plus a margin).
                FeedbackKind::Running => age < crate::macros::SHELL_TIMEOUT.as_secs_f32() + 60.0,
                _ => true,
            }
        });
        for (&(r, c), &(kind, at)) in &self.feedback {
            let age = now.duration_since(at).as_secs_f32();
            animated = true;
            px[r][c] = match kind {
                FeedbackKind::Running => scale([1.0, 1.0, 1.0], 0.25 + 0.75 * (0.5 - 0.5 * (age / 0.8 * TAU).cos())),
                FeedbackKind::Ok => scale([0.0, 1.0, 0.2], 1.0 - age / OK_FLASH),
                FeedbackKind::Fail => {
                    let on = (age % 0.4) < 0.25;
                    if on { [1.0, 0.0, 0.0] } else { [0.15, 0.0, 0.0] }
                }
                FeedbackKind::Clear => px[r][c],
            };
        }

        let frame = px
            .iter()
            .map(|row| row.iter().map(|p| p.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)).collect())
            .collect();
        (frame, animated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_VIEW: View = View { exe: "", fn_held: false, bound: &[] };

    fn example() -> (Lighting, Layout) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config.toml");
        let cfg = Config::load(&path).unwrap();
        let layout = Layout::blackwidow_v4();
        (Lighting::from_config(&cfg, &layout).unwrap(), layout)
    }

    #[test]
    fn renders_static_and_signals() {
        let (mut l, layout) = example();
        let esc = layout.key("Esc").unwrap();
        let (f, animated) = l.render(Instant::now(), 1.0, true, &NO_VIEW);
        assert!(animated); // waves
        assert_eq!(f[esc.row as usize][esc.col as usize], [0xfe, 0x03, 0x00]);

        l.set_signal("git", "dirty").unwrap();
        let f12 = layout.key("F12").unwrap();
        let (f, _) = l.render(Instant::now(), 1.0, true, &NO_VIEW);
        assert_eq!(f[f12.row as usize][f12.col as usize], [0xff, 0xa0, 0x00]);
        assert!(l.set_signal("git", "nonsense").is_err());
        l.set_signal("git", "#0000ff").unwrap();
        l.set_signal("git", "off").unwrap();
    }

    #[test]
    fn power_off_keeps_signals() {
        let (mut l, layout) = example();
        l.set_signal("git", "clean").unwrap();
        let (f, _) = l.render(Instant::now(), 0.0, true, &NO_VIEW);
        let esc = layout.key("Esc").unwrap();
        let f12 = layout.key("F12").unwrap();
        assert_eq!(f[esc.row as usize][esc.col as usize], [0, 0, 0]);
        assert_ne!(f[f12.row as usize][f12.col as usize], [0, 0, 0]);
    }

    #[test]
    fn gradient_wraps() {
        let g = [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        assert_eq!(gradient(&g, 0.0), [1.0, 0.0, 0.0]);
        assert_eq!(gradient(&g, 0.5), [0.5, 0.0, 0.5]);
        assert_eq!(gradient(&g, 1.25), gradient(&g, 0.25));
    }

    #[test]
    fn cycle_spaces_groups() {
        let cfg = Config::parse(
            r##"
            [[lighting.layer]]
            type = "cycle"
            period = "6s"
            groups = [["A"], ["B"], ["C"]]
            "##,
        )
        .unwrap();
        let layout = Layout::blackwidow_v4();
        let mut l = Lighting::from_config(&cfg, &layout).unwrap();
        let at = |f: &Frame, k: &str| {
            let k = layout.key(k).unwrap();
            f[k.row as usize][k.col as usize]
        };
        // At t = 0 the groups are a third of the spectrum apart: red, green, blue.
        let (f, animated) = l.render(l.epoch, 1.0, true, &NO_VIEW);
        assert!(animated);
        assert_eq!((at(&f, "A"), at(&f, "B"), at(&f, "C")), ([255, 0, 0], [0, 255, 0], [0, 0, 255]));
        // A third of a period later, each has moved on to the next one's color.
        let (f, _) = l.render(l.epoch + Duration::from_secs(2), 1.0, true, &NO_VIEW);
        assert_eq!((at(&f, "A"), at(&f, "B"), at(&f, "C")), ([0, 255, 0], [0, 0, 255], [255, 0, 0]));
        // Still smooth after a month without a reload: frames 50 ms apart differ.
        let month = l.epoch + Duration::from_secs(30 * 86400);
        let (f, _) = l.render(month, 1.0, true, &NO_VIEW);
        assert_eq!(at(&f, "A"), [255, 0, 0]);
        let (g, _) = l.render(month + Duration::from_millis(50), 1.0, true, &NO_VIEW);
        assert_ne!(at(&f, "A"), at(&g, "A"));
    }

    #[test]
    fn claude_focused_look() {
        use crate::claude::State;
        let cfg = Config::parse(
            r##"
            [claude]
            slots = ["Num7", "Num8"]
            states.idle = "#000010"
            states.focused = "#ffff00"
            "##,
        )
        .unwrap();
        let layout = Layout::blackwidow_v4();
        let mut l = Lighting::from_config(&cfg, &layout).unwrap();
        let cell = |k: &str| layout.key(k).map(|k| (k.row as usize, k.col as usize)).unwrap();
        let (n7, n8) = (cell("Num7"), cell("Num8"));
        let now = Instant::now();
        l.set_claude(&[Some((State::Idle, now, false)), Some((State::Idle, now, true))]);
        let (f, _) = l.render(now, 1.0, true, &NO_VIEW);
        assert_eq!(f[n7.0][n7.1], [0, 0, 16]);
        assert_eq!(f[n8.0][n8.1], [255, 255, 0]);
        l.set_claude(&[Some((State::Idle, now, true)), Some((State::Idle, now, false))]);
        let (f, _) = l.render(now, 1.0, true, &NO_VIEW);
        assert_eq!(f[n7.0][n7.1], [255, 255, 0]);
        assert_eq!(f[n8.0][n8.1], [0, 0, 16]);
    }

    #[test]
    fn accent_and_fn_overlay() {
        let cfg = Config::parse(
            r##"
            [lighting]
            fn_dim = 0.0
            [[lighting.layer]]
            type = "static"
            groups = [{ color = "#ffffff", keys = ["@all"] }]
            [profiles.edge]
            match = { exe = "msedge.exe" }
            accent = "#0000ff"
            "##,
        )
        .unwrap();
        let layout = Layout::blackwidow_v4();
        let mut l = Lighting::from_config(&cfg, &layout).unwrap();
        let a = layout.key("A").unwrap();
        let (ar, ac) = (a.row as usize, a.col as usize);
        let fnk = layout.key("Fn").unwrap();

        let (f, _) = l.render(Instant::now(), 1.0, true, &View { exe: "msedge.exe", fn_held: false, bound: &[] });
        assert_eq!(f[ar][ac], [128, 128, 255]); // white tinted halfway to blue

        let bound = [((ar, ac), BindKind::Shell)];
        let (f, _) = l.render(Instant::now(), 1.0, true, &View { exe: "notepad.exe", fn_held: true, bound: &bound });
        assert_eq!(f[ar][ac], [255, 160, 0]); // shell color
        let own = [((ar, ac), BindKind::Custom([1, 128, 254]))];
        let (g, _) = l.render(Instant::now(), 1.0, true, &View { exe: "notepad.exe", fn_held: false, bound: &own });
        assert_eq!(g[ar][ac], [1, 128, 254]); // the binding's own color
        assert_eq!(f[fnk.row as usize][fnk.col as usize], [255, 255, 255]);
        let esc = layout.key("Esc").unwrap();
        assert_eq!(f[esc.row as usize][esc.col as usize], [0, 0, 0]); // dimmed
    }
}
