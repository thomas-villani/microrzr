//! Device layouts: which LED matrix cell belongs to which physical key.
//!
//! Layout files live in `devices/` and are produced by `research/tools/map_keys.py`.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Layout {
    pub device: String,
    pub matrix: MatrixSize,
    pub keys: Vec<Key>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct MatrixSize {
    pub rows: u8,
    pub cols: u8,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Key {
    pub id: String,
    pub row: u8,
    pub col: u8,
    /// Set-1 scan code as seen by a low-level keyboard hook (regular keys).
    pub scan: Option<u16>,
    #[serde(default)]
    pub ext: bool,
    /// Code reported on the vendor HID collection in driver mode (Fn, M-keys, media keys).
    pub code: Option<u8>,
}

const BLACKWIDOW_V4: &str = include_str!("../devices/blackwidow_v4.json");

impl Layout {
    pub fn blackwidow_v4() -> Self {
        serde_json::from_str(BLACKWIDOW_V4).expect("embedded layout is valid")
    }

    /// Case-insensitive lookup by key id ("Esc", "m1", "NumEnter", ...).
    pub fn key(&self, id: &str) -> Result<&Key> {
        self.keys
            .iter()
            .find(|k| k.id.eq_ignore_ascii_case(id))
            .with_context(|| format!("unknown key '{id}'"))
    }

    pub fn by_code(&self) -> HashMap<u8, &Key> {
        self.keys.iter().filter_map(|k| k.code.map(|c| (c, k))).collect()
    }
}

/// Parse "#rrggbb", "rrggbb", or a few named colors.
pub fn parse_color(s: &str) -> Result<[u8; 3]> {
    let named = match s.to_ascii_lowercase().as_str() {
        "off" | "black" => Some([0, 0, 0]),
        "white" => Some([255, 255, 255]),
        "red" => Some([255, 0, 0]),
        "green" => Some([0, 255, 0]),
        "blue" => Some([0, 0, 255]),
        "amber" => Some([255, 140, 0]),
        "yellow" => Some([255, 230, 0]),
        "cyan" => Some([0, 255, 255]),
        "magenta" => Some([255, 0, 255]),
        "purple" => Some([128, 0, 255]),
        _ => None,
    };
    if let Some(c) = named {
        return Ok(c);
    }
    let hex = s.trim_start_matches('#');
    if hex.len() != 6 {
        bail!("bad color '{s}' (use #rrggbb or a name)");
    }
    let v = u32::from_str_radix(hex, 16).with_context(|| format!("bad color '{s}'"))?;
    Ok([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}
