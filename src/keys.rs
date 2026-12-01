//! Key names -> Windows virtual-key codes, chord parsing, and named key groups.

use anyhow::{Context, Result, bail};

use crate::layout::Layout;

/// Virtual-key code for a key name (case-insensitive). Names match devices/*.json ids,
/// plus a few aliases and keys that aren't on the board (F13–F24, generic modifiers).
pub fn vk(name: &str) -> Option<u16> {
    let n = name.to_ascii_lowercase();
    let b = n.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphanumeric() {
        return Some(b[0].to_ascii_uppercase() as u16);
    }
    if let Some(num) = n.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()) {
        if (1..=24).contains(&num) {
            return Some(0x70 + num - 1);
        }
    }
    if let Some(num) = n.strip_prefix("num").and_then(|d| d.parse::<u16>().ok()) {
        if num <= 9 {
            return Some(0x60 + num);
        }
    }
    Some(match n.as_str() {
        "ctrl" | "control" => 0x11,
        "shift" => 0x10,
        "alt" => 0x12,
        "win" | "leftwin" | "super" => 0x5B,
        "leftctrl" => 0xA2,
        "rightctrl" => 0xA3,
        "leftshift" => 0xA0,
        "rightshift" => 0xA1,
        "leftalt" => 0xA4,
        "rightalt" => 0xA5,
        "menu" | "apps" => 0x5D,
        "enter" | "return" => 0x0D,
        "esc" | "escape" => 0x1B,
        "tab" => 0x09,
        "space" => 0x20,
        "backspace" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "arrowleft" | "left" => 0x25,
        "arrowup" | "up" => 0x26,
        "arrowright" | "right" => 0x27,
        "arrowdown" | "down" => 0x28,
        "capslock" => 0x14,
        "printscreen" => 0x2C,
        "scrolllock" => 0x91,
        "pause" => 0x13,
        "numlock" => 0x90,
        "nummultiply" => 0x6A,
        "numadd" => 0x6B,
        "numsubtract" => 0x6D,
        "numdecimal" => 0x6E,
        "numdivide" => 0x6F,
        "numenter" => 0x0D,
        "minus" => 0xBD,
        "equal" | "plus" => 0xBB,
        "comma" => 0xBC,
        "period" => 0xBE,
        "slash" => 0xBF,
        "semicolon" => 0xBA,
        "quote" => 0xDE,
        "grave" | "backtick" => 0xC0,
        "leftbracket" => 0xDB,
        "backslash" => 0xDC,
        "rightbracket" => 0xDD,
        "volumemute" => 0xAD,
        "volumedown" => 0xAE,
        "volumeup" => 0xAF,
        "medianext" => 0xB0,
        "mediaprev" => 0xB1,
        "mediastop" => 0xB2,
        "mediaplay" => 0xB3,
        _ => return None,
    })
}

/// Keys that need KEYEVENTF_EXTENDEDKEY when synthesized.
pub fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2C | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5 | 0xAD..=0xB3
    )
}

/// "Ctrl+Shift+T" -> [Ctrl, Shift, T]: modifiers first, main key last.
pub fn parse_chord(s: &str) -> Result<Vec<u16>> {
    s.split('+')
        .map(|p| p.trim())
        .map(|p| vk(p).with_context(|| format!("unknown key '{p}' in '{s}'")))
        .collect()
}

/// Expand key names and @groups into layout keys' (row, col) cells.
pub fn cells(layout: &Layout, names: &[String]) -> Result<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    for name in names {
        for id in expand_group(layout, name)? {
            let k = layout.key(&id)?;
            let cell = (k.row as usize, k.col as usize);
            if !out.contains(&cell) {
                out.push(cell);
            }
        }
    }
    Ok(out)
}

fn expand_group(layout: &Layout, name: &str) -> Result<Vec<String>> {
    let Some(group) = name.strip_prefix('@') else {
        return Ok(vec![name.to_string()]);
    };
    let ids: Vec<String> = match group.to_ascii_lowercase().as_str() {
        "letters" => ('A'..='Z').map(String::from).collect(),
        "numrow" => "1234567890".chars().map(String::from).collect(),
        "fkeys" => (1..=12).map(|i| format!("F{i}")).collect(),
        "numpad" => (0..=9)
            .map(|i| format!("Num{i}"))
            .chain(["NumLock", "NumDivide", "NumMultiply", "NumSubtract", "NumAdd", "NumEnter", "NumDecimal"].map(String::from))
            .collect(),
        "arrows" => ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"].map(String::from).into(),
        "mods" => ["LeftShift", "RightShift", "LeftCtrl", "RightCtrl", "LeftAlt", "RightAlt", "LeftWin", "Menu", "Fn"]
            .map(String::from)
            .into(),
        "media" => ["Prev", "Play", "Next", "Mute"].map(String::from).into(),
        "macro" => (1..=6).map(|i| format!("M{i}")).collect(),
        "all" => layout.keys.iter().map(|k| k.id.clone()).collect(),
        _ => bail!("unknown key group '{name}'"),
    };
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords() {
        assert_eq!(parse_chord("Ctrl+Shift+T").unwrap(), vec![0x11, 0x10, 0x54]);
        assert_eq!(parse_chord("F13").unwrap(), vec![0x7C]);
        assert_eq!(parse_chord("Win+D").unwrap(), vec![0x5B, 0x44]);
        assert!(parse_chord("Ctrl+Nope").is_err());
    }

    #[test]
    fn every_layout_key_has_a_vk_or_is_special() {
        let layout = Layout::blackwidow_v4();
        for k in &layout.keys {
            assert!(k.code.is_some() || vk(&k.id).is_some(), "no VK for {}", k.id);
        }
    }

    #[test]
    fn groups_resolve() {
        let layout = Layout::blackwidow_v4();
        for g in ["@letters", "@numrow", "@fkeys", "@numpad", "@arrows", "@mods", "@media", "@macro", "@all"] {
            assert!(!cells(&layout, &[g.to_string()]).unwrap().is_empty(), "{g}");
        }
        assert_eq!(cells(&layout, &["@letters".into()]).unwrap().len(), 26);
    }
}
