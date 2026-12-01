//! TOML configuration (see examples/config.toml).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub power: Power,
    #[serde(default)]
    pub lighting: Lighting,
    #[serde(default)]
    pub signals: HashMap<String, Signal>,
    #[serde(default)]
    pub bindings: HashMap<String, Action>,
    #[serde(default)]
    pub profiles: HashMap<String, Profile>,
}

#[derive(Debug, Deserialize)]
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
}

impl Default for Lighting {
    fn default() -> Self {
        Self { brightness: 1.0, fps: 30, layers: Vec::new() }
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

/// An action as written in the config: exactly one of the action fields must be set.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub keys: Option<OneOrMany>,
    pub text: Option<String>,
    pub run: Option<String>,
    pub shell: Option<String>,
    pub media: Option<Media>,
    pub focus: Option<Box<Focus>>,
    #[serde(default, with = "humantime_serde")]
    pub delay: Option<Duration>,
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
    pub then: Option<Action>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(rename = "match")]
    pub matcher: Match,
    #[serde(default)]
    pub bindings: HashMap<String, Action>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Match {
    pub exe: OneOrMany,
}

impl Action {
    pub fn validate(&self) -> Result<()> {
        let n = [
            self.keys.is_some(),
            self.text.is_some(),
            self.run.is_some(),
            self.shell.is_some(),
            self.media.is_some(),
            self.focus.is_some(),
        ]
        .iter()
        .filter(|b| **b)
        .count();
        if n != 1 {
            bail!("an action needs exactly one of keys/text/run/shell/media/focus");
        }
        if let Some(f) = &self.focus {
            if let Some(t) = &f.then {
                t.validate()?;
            }
        }
        Ok(())
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        for (k, a) in cfg.bindings.iter().chain(cfg.profiles.values().flat_map(|p| p.bindings.iter())) {
            a.validate().with_context(|| format!("binding '{k}'"))?;
        }
        Ok(cfg)
    }

    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        base.join("microrzr").join("config.toml")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config.toml");
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.lighting.layers.len(), 4);
        assert!(cfg.bindings.contains_key("Fn+M6"));
        assert_eq!(cfg.profiles["edge"].bindings.len(), 1);
    }
}
