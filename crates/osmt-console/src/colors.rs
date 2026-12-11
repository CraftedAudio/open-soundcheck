// SPDX-License-Identifier: GPL-3.0-or-later

//! Console colors → the nearest FR-25 preset (FR-28).
//!
//! Each console has a small fixed palette; every entry is mapped by hand to
//! the preset that looks closest. "Off" (no color) maps to `None`, which
//! leaves a track's color unchanged on import.

use osmt_core::preset_color;

/// X32/M32 `/ch/NN/config/color` values 0–15: OFF, RD, GN, YE, BL, MG, CY,
/// WH, then the same eight inverted. Preset names (see
/// [`osmt_core::PRESET_NAMES`]); `None` is off.
pub const X32_PALETTE: [Option<&str>; 8] = [
    None,
    Some("red"),
    Some("green"),
    Some("yellow"),
    Some("blue"),
    Some("purple"),
    Some("cyan"),
    Some("light gray"),
];

/// Wing `col` values 1–12 (strips and input sources; 1 is the default,
/// 0 is not used), in the order of the color picker (left column top to
/// bottom, then the right): gray blue, light blue, dark blue, turquoise,
/// green, olive, yellow, orange, red, coral, magenta, purple. Checked
/// against the maintainer's Wing (firmware 3.1 picker and snapshot).
/// Later firmware adds colors above 12; those are not mapped yet.
pub const WING_PALETTE: [&str; 12] = [
    "indigo", "blue", "violet", "cyan", "green", "lime", "yellow", "orange", "red", "red", "pink",
    "purple",
];

/// Yamaha `InCh/Label/Color` names (TF: Blue, Orange, Yellow, Purple,
/// SkyBlue, Pink, Red, Green, Off; CL/QL/DM: Cyan and Magenta in place of
/// SkyBlue and Pink), matched with case ignored.
pub const YAMAHA_PALETTE: [(&str, &str); 11] = [
    ("blue", "blue"),
    ("orange", "orange"),
    ("yellow", "yellow"),
    ("purple", "purple"),
    ("skyblue", "cyan"),
    ("cyan", "cyan"),
    ("pink", "pink"),
    ("magenta", "pink"),
    ("red", "red"),
    ("green", "green"),
    ("white", "light gray"),
];

/// Allen & Heath dLive / Avantis channel colour values 0–7: off, red,
/// green, yellow, blue, purple, light blue, white.
pub const AH_PALETTE: [Option<&str>; 8] = [
    None,
    Some("red"),
    Some("green"),
    Some("yellow"),
    Some("blue"),
    Some("purple"),
    Some("cyan"),
    Some("light gray"),
];

/// Preset color for an Allen & Heath colour value (0–7), or `None` for off
/// or an unknown value.
pub fn ah_color(value: u8) -> Option<String> {
    AH_PALETTE
        .get(usize::from(value))
        .copied()
        .flatten()
        .and_then(preset)
}

/// Preset color for an X32/M32 color value (0–15), or `None` for off or an
/// unknown value.
pub fn x32_color(value: i32) -> Option<String> {
    let i = usize::try_from(value).ok().filter(|&v| v < 16)? % 8;
    X32_PALETTE[i].and_then(preset)
}

/// Preset color for a Wing color value (1–12), or `None` for an unknown
/// value.
pub fn wing_color(value: i32) -> Option<String> {
    let i = usize::try_from(value)
        .ok()
        .filter(|v| (1..=12).contains(v))?;
    preset(WING_PALETTE[i - 1])
}

/// Preset color for a Yamaha color name (`"Blue"`, `"SKYBLUE"`…), or
/// `None` for off, empty or unknown.
pub fn yamaha_color(name: &str) -> Option<String> {
    let key: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    YAMAHA_PALETTE
        .iter()
        .find(|(n, _)| *n == key)
        .and_then(|(_, p)| preset(p))
}

fn preset(name: &str) -> Option<String> {
    preset_color(name).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmt_core::PRESET_COLORS;

    fn named(name: &str) -> Option<String> {
        preset(name)
    }

    #[test]
    fn every_palette_entry_is_a_preset() {
        for v in 1..8 {
            let c = x32_color(v);
            assert!(c.is_some(), "x32 {v}");
            assert_eq!(c, x32_color(v + 8), "inverted {v}");
        }
        for v in 1..=12 {
            let c = wing_color(v).unwrap_or_default();
            assert!(PRESET_COLORS.contains(&c.as_str()), "wing {v}");
        }
        for v in 1..8 {
            assert!(ah_color(v).is_some(), "a&h {v}");
        }
        for (name, _) in YAMAHA_PALETTE {
            assert!(yamaha_color(name).is_some(), "yamaha {name}");
        }
    }

    #[test]
    fn off_and_unknown_values_are_none() {
        assert_eq!(x32_color(0), None);
        assert_eq!(x32_color(8), None, "OFFi");
        assert_eq!(x32_color(16), None);
        assert_eq!(x32_color(-1), None);
        assert_eq!(wing_color(0), None);
        assert_eq!(wing_color(13), None);
        assert_eq!(wing_color(-1), None);
        assert_eq!(yamaha_color("Off"), None);
        assert_eq!(yamaha_color(""), None);
        assert_eq!(yamaha_color("Chartreuse"), None);
        assert_eq!(ah_color(0), None);
        assert_eq!(ah_color(8), None);
    }

    #[test]
    fn colors_land_on_the_obvious_preset() {
        assert_eq!(x32_color(1), named("red"));
        assert_eq!(x32_color(12), named("blue"), "BLi");
        assert_eq!(wing_color(1), named("indigo"), "gray blue, the default");
        assert_eq!(wing_color(4), named("cyan"), "turquoise");
        assert_eq!(wing_color(7), named("yellow"));
        assert_eq!(wing_color(8), named("orange"));
        assert_eq!(wing_color(12), named("purple"));
        assert_eq!(yamaha_color("SKYBLUE"), named("cyan"));
        assert_eq!(yamaha_color("Sky Blue"), named("cyan"));
        assert_eq!(yamaha_color("\"Yellow\""), named("yellow"));
        assert_eq!(ah_color(6), named("cyan"), "light blue");
        assert_eq!(ah_color(7), named("light gray"), "white");
    }
}
