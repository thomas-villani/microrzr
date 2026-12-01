//! Resolves config bindings ("Fn+M6", "M2", "Fn+WheelUp") into triggers -> actions,
//! with per-app profile overrides.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::actions::Act;
use crate::config::{self, Config};
use crate::layout::Layout;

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
    pub input: Input,
}

type Map = HashMap<Trigger, Arc<Act>>;

#[derive(Default)]
pub struct Bindings {
    default: Map,
    /// (lowercased exe names, overrides)
    profiles: Vec<(Vec<String>, Map)>,
}

pub const FN_CODE: u8 = 0x01;

impl Bindings {
    pub fn from_config(cfg: &Config, layout: &Layout) -> Result<Self> {
        let default = compile(&cfg.bindings, layout)?;
        let mut profiles = Vec::new();
        for (name, p) in &cfg.profiles {
            let exes = p.matcher.exe.to_vec().iter().map(|e| e.to_ascii_lowercase()).collect();
            let map = compile(&p.bindings, layout).with_context(|| format!("profile '{name}'"))?;
            profiles.push((exes, map));
        }
        Ok(Self { default, profiles })
    }

    /// Action for `trigger` given the focused app's exe name (lowercase).
    pub fn lookup(&self, trigger: &Trigger, fg_exe: &str) -> Option<Arc<Act>> {
        self.profiles
            .iter()
            .filter(|(exes, _)| exes.iter().any(|e| e == fg_exe))
            .find_map(|(_, m)| m.get(trigger))
            .or_else(|| self.default.get(trigger))
            .cloned()
    }
}

fn compile(bindings: &HashMap<String, config::Action>, layout: &Layout) -> Result<Map> {
    bindings
        .iter()
        .map(|(k, a)| {
            let t = parse_trigger(k, layout).with_context(|| format!("binding '{k}'"))?;
            let act = Act::compile(a).with_context(|| format!("binding '{k}'"))?;
            Ok((t, Arc::new(act)))
        })
        .collect()
}

pub fn parse_trigger(s: &str, layout: &Layout) -> Result<Trigger> {
    let (with_fn, name) = match s.split_once('+') {
        Some((m, rest)) if m.trim().eq_ignore_ascii_case("fn") => (true, rest.trim()),
        Some(_) => bail!("only Fn+<key> combinations are supported as triggers"),
        None => (false, s.trim()),
    };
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
    Ok(Trigger { with_fn, input })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers() {
        let l = Layout::blackwidow_v4();
        assert_eq!(parse_trigger("Fn+M6", &l).unwrap(), Trigger { with_fn: true, input: Input::Special(0x25) });
        assert_eq!(parse_trigger("M1", &l).unwrap(), Trigger { with_fn: false, input: Input::Special(0x20) });
        assert_eq!(parse_trigger("Fn+Enter", &l).unwrap(), Trigger { with_fn: true, input: Input::Scan(0x1C, false) });
        assert_eq!(parse_trigger("Fn+WheelUp", &l).unwrap(), Trigger { with_fn: true, input: Input::WheelUp });
        assert!(parse_trigger("Ctrl+A", &l).is_err());
    }

    #[test]
    fn profile_overrides_fall_through() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config.toml");
        let cfg = Config::load(&path).unwrap();
        let b = Bindings::from_config(&cfg, &Layout::blackwidow_v4()).unwrap();
        let m2 = Trigger { with_fn: false, input: Input::Special(0x21) };
        let m3 = Trigger { with_fn: false, input: Input::Special(0x22) };
        assert!(matches!(*b.lookup(&m2, "msedge.exe").unwrap(), Act::Keys { .. }));
        assert!(matches!(*b.lookup(&m2, "windowsterminal.exe").unwrap(), Act::Run(_)));
        assert!(matches!(*b.lookup(&m3, "msedge.exe").unwrap(), Act::Run(_)));
    }
}
