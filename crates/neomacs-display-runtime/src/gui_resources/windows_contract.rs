//! Pure Win32 resource and logical system color rules, shared with the Windows
//! registry adapter and unit-tested on every host platform.
//!
//! All Windows GNU Emacs 31.1 behavioral contracts referenced in this module
//! (`src/w32reg.c`, `src/w32fns.c` at commit `a360712c9d`) are source contracts
//! and **UNATTESTED** against a Windows GNU Emacs 31.1 oracle binary.

/// Prefix GNU prepends onto each `Control Panel\Colors` registry value name
/// (`src/w32fns.c:125` `#define SYSTEM_COLOR_PREFIX "System"`, **UNATTESTED**).
pub const SYSTEM_COLOR_PREFIX: &str = "System";

/// GNU `SYSTEM_DEFAULT_RESOURCES` (`src/w32reg.c:32-44`, **UNATTESTED**), keyed
/// by attribute suffix after `<instance>.`.
const SYSTEM_DEFAULT_RESOURCES: &[(&str, &str)] = &[
    ("foreground", "SystemWindowText"),
    ("background", "SystemWindow"),
    ("tooltip.attributeForeground", "SystemInfoText"),
    ("tooltip.attributeBackground", "SystemInfoWindow"),
    ("tool-bar.attributeForeground", "SystemButtonText"),
    ("tool-bar.attributeBackground", "SystemButtonFace"),
    ("tab-bar.attributeForeground", "SystemButtonText"),
    ("tab-bar.attributeBackground", "SystemButtonFace"),
    ("menu.attributeForeground", "SystemMenuText"),
    ("menu.attributeBackground", "SystemMenu"),
    ("scroll-bar.attributeForeground", "SystemScrollbar"),
];

/// Look up a Windows `SYSTEM_DEFAULT_RESOURCES` fallback for a normalized
/// resource `name` (`<instance>.<attribute>`).
///
/// GNU Emacs (`src/w32reg.c:69, 137`, **UNATTESTED**) looks up `name` (never
/// `class`) case-insensitively against `"emacs.<attr>"` entries, so its default
/// `emacs.exe` invocation (`x-resource-name` `"emacs"`) receives Windows system
/// color defaults while a custom `-name foo` does not.
///
/// **Deliberate deviation (AGENTS.md §7):** Neomacs ships as `neomacs.exe`
/// (stripped `x-resource-name` `"neomacs"`), so this lookup accepts both
/// `"emacs."` and `"neomacs."` while preserving GNU's `None` result for any
/// custom instance name.
#[must_use]
pub fn system_default_resource(name: &str) -> Option<&'static str> {
    let (instance, attribute) = name.split_once('.')?;
    if !instance.eq_ignore_ascii_case("emacs") && !instance.eq_ignore_ascii_case("neomacs") {
        return None;
    }
    SYSTEM_DEFAULT_RESOURCES
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(attribute))
        .map(|(_, value)| *value)
}

/// Parse one C `sscanf` `%u` field: skip ASCII whitespace (` `, `\t`, `\n`,
/// `\r`, `\x0b`, `\x0c`), accept an optional `'+'` or `'-'` sign followed by
/// one or more ASCII decimal digits, wrap modulo `2^32` on overflow or `'-'`,
/// and stop at the first non-digit byte.
///
/// Note: decimal overflow beyond `u32::MAX` wraps here; in C `sscanf("%u")`,
/// overflow is undefined behavior / implementation-defined.
fn scan_c_uint(mut bytes: &[u8]) -> Option<(u32, &[u8])> {
    while let Some(&b) = bytes.first() {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    let negative = match bytes.first() {
        Some(b'-') => {
            bytes = &bytes[1..];
            true
        }
        Some(b'+') => {
            bytes = &bytes[1..];
            false
        }
        _ => false,
    };
    let mut digits = 0usize;
    let mut acc = 0u32;
    while let Some(&b) = bytes.first() {
        if b.is_ascii_digit() {
            acc = acc.wrapping_mul(10).wrapping_add(u32::from(b - b'0'));
            digits += 1;
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    if digits == 0 {
        return None;
    }
    let value = if negative { acc.wrapping_neg() } else { acc };
    Some((value, bytes))
}

/// Parse one `Control Panel\Colors` registry string (`"R G B"`) into 8-bit RGB
/// channels, matching GNU `add_system_logical_colors_to_map`
/// (`src/w32fns.c:914-916`: `sscanf(color_buffer, " %u %u %u", &r, &g, &b) == 3`
/// followed by `RGB(r, g, b)`).
#[must_use]
pub fn parse_control_panel_color_rgb(value: &str) -> Option<(u8, u8, u8)> {
    let (r, rest) = scan_c_uint(value.as_bytes())?;
    let (g, rest) = scan_c_uint(rest)?;
    let (b, _) = scan_c_uint(rest)?;
    Some(((r & 0xff) as u8, (g & 0xff) as u8, (b & 0xff) as u8))
}

/// Build one `(name, (r, g, b))` entry from a `Control Panel\Colors` registry
/// value name and string payload, prepending [`SYSTEM_COLOR_PREFIX`].
#[must_use]
pub fn system_logical_color_entry(
    registry_name: &str,
    value: &str,
) -> Option<(String, (u8, u8, u8))> {
    let rgb = parse_control_panel_color_rgb(value)?;
    Some((format!("{SYSTEM_COLOR_PREFIX}{registry_name}"), rgb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_default_resources_match_emacs_and_neomacs_case_insensitively() {
        for (query, expected) in [
            ("emacs.foreground", Some("SystemWindowText")),
            ("neomacs.foreground", Some("SystemWindowText")),
            ("NEOMACS.FOREGROUND", Some("SystemWindowText")),
            ("Emacs.Background", Some("SystemWindow")),
            ("neomacs.background", Some("SystemWindow")),
            (
                "neomacs.tooltip.attributeForeground",
                Some("SystemInfoText"),
            ),
            (
                "neomacs.tooltip.attributeBackground",
                Some("SystemInfoWindow"),
            ),
            (
                "neomacs.tool-bar.attributeForeground",
                Some("SystemButtonText"),
            ),
            (
                "neomacs.tool-bar.attributeBackground",
                Some("SystemButtonFace"),
            ),
            (
                "neomacs.tab-bar.attributeForeground",
                Some("SystemButtonText"),
            ),
            (
                "neomacs.tab-bar.attributeBackground",
                Some("SystemButtonFace"),
            ),
            ("neomacs.menu.attributeForeground", Some("SystemMenuText")),
            ("neomacs.menu.attributeBackground", Some("SystemMenu")),
            (
                "neomacs.scroll-bar.attributeForeground",
                Some("SystemScrollbar"),
            ),
            // Custom `-name foo` and unstripped `neomacs-exe` do not get system defaults.
            ("foo.foreground", None),
            ("custom.background", None),
            ("neomacs-exe.foreground", None),
            ("foreground", None),
            ("neomacs.unknown", None),
        ] {
            assert_eq!(system_default_resource(query), expected, "{query}");
        }
    }

    #[test]
    fn control_panel_color_parser_matches_gnu_sscanf_contract() {
        assert_eq!(parse_control_panel_color_rgb("0 0 0"), Some((0, 0, 0)));
        assert_eq!(
            parse_control_panel_color_rgb("  240 240 240  "),
            Some((240, 240, 240))
        );
        assert_eq!(
            parse_control_panel_color_rgb("12\t34\t56 trailing"),
            Some((12, 34, 56))
        );
        // C `sscanf(" %u %u %u")` accepts signs, ignores trailing junk after the 3rd
        // field, and Win32 `RGB(r, g, b)` truncates each `unsigned` to `(BYTE)`.
        assert_eq!(parse_control_panel_color_rgb("256 1 2"), Some((0, 1, 2)));
        assert_eq!(parse_control_panel_color_rgb("-1 0 0"), Some((255, 0, 0)));
        assert_eq!(
            parse_control_panel_color_rgb("+10 20 30"),
            Some((10, 20, 30))
        );
        assert_eq!(
            parse_control_panel_color_rgb("10 20 30x"),
            Some((10, 20, 30))
        );
        assert_eq!(
            parse_control_panel_color_rgb("10+20+30"),
            Some((10, 20, 30))
        );

        for invalid in ["", "10 20", "abc 0 0", "10x 20 30", "10,20,30", "- 0 0"] {
            assert_eq!(parse_control_panel_color_rgb(invalid), None, "{invalid:?}");
        }

        assert_eq!(
            system_logical_color_entry("WindowText", "10 20 30"),
            Some(("SystemWindowText".into(), (10, 20, 30)))
        );
        assert_eq!(system_logical_color_entry("WindowText", "bad"), None);
    }
}
