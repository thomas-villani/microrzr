//! Layered lighting: config layers (bottom) -> reactive flashes -> signals (top).

use std::collections::HashMap;
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::config::{self, Config, Effect, StyleSpec};
use crate::input::FeedbackKind;
use crate::keys;
use crate::layout::{Layout, parse_color};

type Rgb = [f32; 3];
type Cell = (usize, usize);
pub type Frame = Vec<Vec<[u8; 3]>>;

enum Layer {
    Static(Vec<(Cell, Rgb)>),
    Wave { cells: Vec<Cell>, colors: Vec<Rgb>, dir: (f32, f32), wavelength: f32, period: f32, split: bool },
    Breathing { cells: Vec<Cell>, colors: Vec<Rgb>, period: f32 },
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
}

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

impl Lighting {
    pub fn from_config(cfg: &Config, layout: &Layout) -> Result<Self> {
        let mut layers = Vec::new();
        for (i, l) in cfg.lighting.layers.iter().enumerate() {
            let ctx = || format!("lighting layer #{}", i + 1);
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
                config::Layer::Reactive { keys: k, color, fade } => Layer::Reactive {
                    cells: keys::cells(layout, k).with_context(ctx)?,
                    color: rgb(color).with_context(ctx)?,
                    fade: fade.as_secs_f32().max(0.01),
                },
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
        Ok(Self {
            rows: layout.matrix.rows as usize,
            cols: layout.matrix.cols as usize,
            brightness: cfg.lighting.brightness.clamp(0.0, 1.0),
            layers,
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
        self.active.insert(name.to_string(), Active { cell: def.cell, style, since: Instant::now() });
        Ok(())
    }

    /// Render a frame. `power` scales the base layers (1 = normal, 0 = off).
    /// Returns the frame and whether it is animating (needs re-rendering soon).
    pub fn render(&mut self, now: Instant, power: f32, keep_signals: bool) -> (Frame, bool) {
        let t = now.duration_since(self.epoch).as_secs_f32();
        let mut px = vec![vec![[0.0f32; 3]; self.cols]; self.rows];
        let base = self.brightness * power;
        let mut animated = false;

        if base > 0.0 {
            for layer in &self.layers {
                match layer {
                    Layer::Static(cells) => {
                        for &((r, c), color) in cells {
                            px[r][c] = color;
                        }
                    }
                    Layer::Wave { cells, colors, dir, wavelength, period, split } => {
                        animated = true;
                        let center = (self.cols as f32 - 1.0) / 2.0;
                        for &(r, c) in cells {
                            let x = if *split { (c as f32 - center).abs() } else { c as f32 };
                            let pos = x * dir.0 + r as f32 * dir.1;
                            px[r][c] = gradient(colors, pos / wavelength - t / period);
                        }
                    }
                    Layer::Breathing { cells, colors, period } => {
                        animated = true;
                        let cycle = t / period;
                        let color = colors[(cycle as usize) % colors.len()];
                        let k = 0.5 - 0.5 * (cycle * TAU).cos();
                        for &(r, c) in cells {
                            px[r][c] = scale(color, k);
                        }
                    }
                    Layer::Reactive { cells, color, fade } => {
                        for &cell in cells {
                            if let Some(at) = self.pressed.get(&cell) {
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
            for row in &mut px {
                for p in row.iter_mut() {
                    *p = scale(*p, base);
                }
            }
        }
        let longest_fade = self
            .layers
            .iter()
            .filter_map(|l| if let Layer::Reactive { fade, .. } = l { Some(*fade) } else { None })
            .fold(0.0, f32::max);
        self.pressed.retain(|_, at| now.duration_since(*at).as_secs_f32() < longest_fade);

        self.active.retain(|_, a| a.style.ttl.is_none_or(|ttl| now.duration_since(a.since) < ttl));
        let sig_scale = if keep_signals { self.brightness.max(0.3) } else { base };
        for a in self.active.values() {
            let age = now.duration_since(a.since).as_secs_f32();
            let k = match a.style.effect {
                Effect::Solid => 1.0,
                Effect::Pulse => 0.3 + 0.7 * (0.5 - 0.5 * (age / 1.6 * TAU).cos()),
                Effect::Blink => {
                    if (age % 1.0) < 0.5 { 1.0 } else { 0.05 }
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
        let (f, animated) = l.render(Instant::now(), 1.0, true);
        assert!(animated); // waves
        assert_eq!(f[esc.row as usize][esc.col as usize], [0xfe, 0x03, 0x00]);

        l.set_signal("git", "dirty").unwrap();
        let f12 = layout.key("F12").unwrap();
        let (f, _) = l.render(Instant::now(), 1.0, true);
        assert_eq!(f[f12.row as usize][f12.col as usize], [0xff, 0xa0, 0x00]);
        assert!(l.set_signal("git", "nonsense").is_err());
        l.set_signal("git", "#0000ff").unwrap();
        l.set_signal("git", "off").unwrap();
    }

    #[test]
    fn power_off_keeps_signals() {
        let (mut l, layout) = example();
        l.set_signal("git", "clean").unwrap();
        let (f, _) = l.render(Instant::now(), 0.0, true);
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
}
