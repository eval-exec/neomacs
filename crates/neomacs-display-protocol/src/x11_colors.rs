//! The X11 color-name database (`etc/rgb.txt`) and the value syntaxes that name
//! it, shared by every resolver in the workspace.
//!
//! GNU resolves a color name through the frame terminal's `defined_color_hook`
//! (`src/xfaces.c`, `tty_defined_color` / `x_defined_color`), and every platform
//! answers from the same X11R6 `rgb.txt` data: the X server's copy under X
//! (`XParseColor`), and `etc/rgb.txt` itself through `x-load-color-file`
//! (`src/xfaces.c:7251`) on NS, W32 and Android. Face realization, `color-values`
//! and the image formats that carry names (XPM `c` keys) are all that one hook.
//!
//! This module exists because that answer had two sources: `neovm-core` resolved
//! face colors from `etc/rgb.txt` while the renderer's XPM decoder carried a
//! private CSS-flavored palette. The two disagreed exactly where the databases
//! differ, so `gray14` and `light blue` rendered black (unknown to the CSS
//! table) and `green`/`maroon` took their CSS values instead of X11's
//! (issue #545). `docs/design/display-crate-layout.md` gives the rule: a value
//! two crates can disagree about belongs here, next to `xterm_palette`.
//!
//! Scope: the whole of GNU's `parse_color_spec` -- the `#`-hex forms and the
//! `rgb:R/G/B` / `rgbi:R/G/B` forms -- plus the name database. The evaluator
//! reads the 16-bit channels; a renderer takes each channel's high byte.

include!(concat!(env!("OUT_DIR"), "/x11_colors.rs"));

#[path = "x11_colors/w32_default_colors.rs"]
mod w32_default_colors;
#[path = "x11_colors/xcms_rgbi.rs"]
mod xcms_rgbi;

pub use w32_default_colors::W32_DEFAULT_COLOR_ENTRIES;

/// The `#`-hex form alone, reduced to 8-bit channels.
///
/// GNU's `parse_color_spec` (`src/xfaces.c:976`) accepts 1..=4 hex digits per
/// channel; each channel is scaled rather than zero-extended (`#f00` is
/// `#ff0000`, not `#f00000`, `src/xterm.c:9276-9280`) and then reduced to the
/// most significant 8 bits, which is what GNU does to the same 16-bit value
/// when it makes the pixel (`lookup_rgb_color`, `src/image.c:6884-6892`).
#[must_use]
pub fn x11_hex_color(spec: &str) -> Option<(u8, u8, u8)> {
    if !spec.starts_with('#') {
        return None;
    }
    x11_color_spec_16bit(spec.as_bytes()).map(reduce_to_8_bits)
}

/// Resolve one color *value* the way GNU hands it to its color hook: a numeric
/// spec (`#`-hex, `rgb:`, `rgbi:`) or a name in the X11 database.
///
/// `None` (the XPM transparency keyword) is the caller's to recognize, because
/// GNU checks it before the hook is ever consulted (`src/image.c:6505`).
#[must_use]
pub fn x11_color_value(value: &str) -> Option<(u8, u8, u8)> {
    x11_color_spec_16bit(value.as_bytes())
        .map(reduce_to_8_bits)
        .or_else(|| x11_color_lookup(value))
}

/// GNU `lookup_rgb_color` (`src/image.c:6884-6892`) at the only point that
/// matters to us: the hook's 16-bit channels become their high bytes.
fn reduce_to_8_bits((red, green, blue): (u16, u16, u16)) -> (u8, u8, u8) {
    ((red >> 8) as u8, (green >> 8) as u8, (blue >> 8) as u8)
}

/// `#`-prefixed hex payload split into three equal-length components:
/// GNU's `(len - 1) % 3 == 0` arm of `parse_color_spec` (src/xfaces.c:984).
fn parse_hex_color_payload(payload: &[u8]) -> Option<(u16, u16, u16)> {
    if payload.is_empty() || !payload.len().is_multiple_of(3) {
        return None;
    }
    let component_len = payload.len() / 3;
    let red = parse_hex_color_comp(&payload[..component_len])?;
    let green = parse_hex_color_comp(&payload[component_len..2 * component_len])?;
    let blue = parse_hex_color_comp(&payload[2 * component_len..])?;
    Some((red, green, blue))
}

/// One hex color component of 1-4 digits, normalized so the maximum value for
/// that digit count becomes 65535.
///
/// Mirrors GNU `parse_hex_color_comp` (src/xfaces.c:928): it walks the spec's
/// BYTES and fails on any non-hex byte, so a multi-byte character (whose UTF-8
/// bytes are all non-hex) is rejected rather than sliced.
fn parse_hex_color_comp(component: &[u8]) -> Option<u16> {
    let digits = component.len();
    if digits == 0 || digits > 4 {
        return None;
    }
    let mut value: u32 = 0;
    for &byte in component {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'A'..=b'F' => byte - b'A' + 10,
            b'a'..=b'f' => byte - b'a' + 10,
            _ => return None,
        };
        value = (value << 4) | u32::from(digit);
    }
    let max_value = (1u32 << (digits * 4)) - 1;
    Some((value * 65535 / max_value) as u16)
}

/// Decimal float component in [0,1], scaled to 16 bits.
///
/// Mirrors GNU `parse_float_color_comp` (src/xfaces.c:955): only decimal
/// literals without whitespace are accepted; an EMPTY component is `strtod`'s
/// 0.0 with `end == s == e`, so it parses as 0; and the scale uses `lrint`'s
/// round-half-to-even.
fn parse_float_color_comp(component: &[u8]) -> Option<u16> {
    if !component
        .iter()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'.' | b'+' | b'-' | b'e' | b'E'))
    {
        return None;
    }
    let value: f64 = if component.is_empty() {
        0.0
    } else {
        // Every accepted byte is ASCII, so the UTF-8 conversion cannot fail,
        // and `parse` consumes the whole component like GNU's `end == e`.
        std::str::from_utf8(component).ok()?.parse().ok()?
    };
    if (0.0..=1.0).contains(&value) {
        Some((value * 65535.0).round_ties_even() as u16)
    } else {
        None
    }
}

/// Parse GNU's numeric color forms into 16-bit channels, shared by the
/// evaluator's `color-values` and the renderers that resolve image color values
/// (XPM `c` keys).
///
/// The forms are GNU `parse_color_spec`'s (src/xfaces.c:976-1043): `#` with
/// 1..=4 hex digits per component, `rgb:R/G/B`, and `rgbi:R/G/B` with decimal
/// floats in [0,1].
///
/// One parser, so the evaluator's 16-bit channels and a renderer's 8-bit value
/// cannot drift: a renderer takes each channel's most significant 8 bits, which
/// is what GNU does to the same 16-bit value when it makes the pixel
/// (`lookup_rgb_color`, `src/image.c:6884-6892`).
#[must_use]
pub fn x11_color_spec_16bit(spec: &[u8]) -> Option<(u16, u16, u16)> {
    if let Some(payload) = spec.strip_prefix(b"#") {
        return parse_hex_color_payload(payload);
    }
    if let Some(rest) = spec.strip_prefix(b"rgb:") {
        let mut components = rest.splitn(3, |&byte| byte == b'/');
        let red = parse_hex_color_comp(components.next()?)?;
        let green = parse_hex_color_comp(components.next()?)?;
        // GNU measures the last component to the end of the string, so a
        // further '/' stays inside it and fails the hex validation.
        let blue = parse_hex_color_comp(components.next()?)?;
        return Some((red, green, blue));
    }
    if let Some(rest) = spec.strip_prefix(b"rgbi:") {
        let mut components = rest.splitn(3, |&byte| byte == b'/');
        let red = parse_float_color_comp(components.next()?)?;
        let green = parse_float_color_comp(components.next()?)?;
        let blue = parse_float_color_comp(components.next()?)?;
        return Some((red, green, blue));
    }
    None
}

/// Scan one `NSScanner scanFloat:`-compatible decimal float in `[0.0, 1.0]`
/// for GNU `ns_get_color` (`src/nsterm.m:2252-2265`).
fn scan_ns_float(mut bytes: &[u8]) -> Option<(f32, &[u8])> {
    while let Some(&b) = bytes.first() {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    let mut i = 0;
    if matches!(bytes.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let mut saw_digit = false;
    while matches!(bytes.get(i), Some(b'0'..=b'9')) {
        saw_digit = true;
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while matches!(bytes.get(i), Some(b'0'..=b'9')) {
            saw_digit = true;
            i += 1;
        }
    }
    if !saw_digit {
        return None;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        let mut exp_i = i + 1;
        if matches!(bytes.get(exp_i), Some(b'+' | b'-')) {
            exp_i += 1;
        }
        let exp_digits_start = exp_i;
        while matches!(bytes.get(exp_i), Some(b'0'..=b'9')) {
            exp_i += 1;
        }
        if exp_i > exp_digits_start {
            i = exp_i;
        }
    }
    let token = std::str::from_utf8(&bytes[..i]).ok()?;
    let value: f32 = token.parse().ok()?;
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Some((value, &bytes[i..]))
    } else {
        None
    }
}

/// Parse GNU `ns_get_color`'s RGB decimal triple (`src/nsterm.m:2252-2265`):
/// triggered only when `name[0]` is `'0'`, `'1'`, or `'.'`, scanning three
/// `[0.0, 1.0]` floats and ignoring any trailing text after the third float.
fn parse_ns_decimal_triple_raw(spec: &str) -> Option<(f32, f32, f32)> {
    let bytes = spec.as_bytes();
    if !matches!(bytes.first(), Some(b'0' | b'1' | b'.')) {
        return None;
    }
    let (r, rest) = scan_ns_float(bytes)?;
    let (g, rest) = scan_ns_float(rest)?;
    let (b, _rest) = scan_ns_float(rest)?;
    Some((r, g, b))
}

/// Convert GNU `ns_get_color` decimal triple to 16-bit channels for
/// `Fxw_color_values` (`src/nsfns.m:2642-2643`, `lrint(c * 65535)`).
fn parse_ns_decimal_triple_rounded(spec: &str) -> Option<(u16, u16, u16)> {
    let (r, g, b) = parse_ns_decimal_triple_raw(spec)?;
    let to_u16 = |c: f32| (f64::from(c) * 65535.0).round_ties_even() as u16;
    Some((to_u16(r), to_u16(g), to_u16(b)))
}

/// Convert GNU `ns_get_color` decimal triple to 16-bit channels for
/// `ns_defined_color` -> `ns_query_color` (`src/nsterm.m:2324-2326`,
/// `unsigned short = c * 65535`, truncating toward zero).
fn parse_ns_decimal_triple_truncated(spec: &str) -> Option<(u16, u16, u16)> {
    let (r, g, b) = parse_ns_decimal_triple_raw(spec)?;
    let to_u16 = |c: f32| (f64::from(c) * 65535.0) as u16;
    Some((to_u16(r), to_u16(g), to_u16(b)))
}

/// One named entry from macOS `[NSColorList availableColorLists]`
/// (GNU `ns_get_color`, `src/nsterm.m:2280-2294`).
///
/// Stores both 16-bit representations GNU computes from the same `NSColor`
/// converted to `sRGBColorSpace`:
/// - `xw_rgb16`: `Fxw_color_values` (`src/nsfns.m:2642-2643`, `lrint(c * 65535)`)
/// - `defined_rgb16`: `ns_query_color` (`src/nsterm.m:2324-2326`, `(unsigned short)(c * 65535)`)
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct NsColorEntry {
    pub name: String,
    pub xw_rgb16: (u16, u16, u16),
    pub defined_rgb16: (u16, u16, u16),
}

/// Backend color-resolution policy for [`PlatformColorMap`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum ColorResolutionPolicy {
    /// X11 / Wayland / portable GUI policy (GNU X11 `x_parse_color`,
    /// `src/xterm.c:9264-9330` + libX11-1.8.13 `XParseColor`/`XcmsLookupColor`):
    /// full 16-bit precision for lowercase `parse_color_spec` (`#hex`, `rgb:`,
    /// `rgbi:`), case-insensitive `RGB:` (16-bit hex scaling), non-lowercase
    /// `RGBI:`/`Rgbi:` via libX11's default `XcmsRGBiToRGB` screen
    /// characterization (`src/xcms/LRGB.c:225-414, 1103-1226, 1642-1714`), no
    /// whitespace trimming, and no trailing-digit approximation.
    ///
    /// Tracked gaps (`LOCAL-ISSUES.md`): X server color names absent from
    /// `etc/rgb.txt` and Xcms `CIEXYZ:`/`TekHVC:` specs.
    #[default]
    X11,
    /// macOS Cocoa / GNUstep GUI policy (GNU `ns_get_color`,
    /// `src/nsterm.m:2191-2297`): strict lowercase `parse_color_spec` prefixes
    /// only (`"RGB:"` / `"RGBI:"` are rejected), decimal `[0, 1]` triples
    /// starting with `'0' | '1' | '.'` (`"1 0 0"`, `".5 .5 .5"`, `"1 0 0 extra"`),
    /// `[NSColorList availableColorLists]` lookup (first match wins,
    /// case-insensitive), and `etc/rgb.txt` fallback without whitespace
    /// trimming. `resolve_16bit` mirrors `Fxw_color_values` (`lrint`,
    /// `src/nsfns.m:2642-2643`) while `resolve_defined_16bit` mirrors
    /// `ns_query_color` truncation (`src/nsterm.m:2324-2326`).
    ///
    /// Tracked gap (`LOCAL-ISSUES.md`): `ns_selection_{fg,bg}_color`.
    Ns,
    /// Win32 GUI policy (**UNATTESTED** against a Windows GNU Emacs 31.1
    /// binary; source contract from `src/w32fns.c:931-973, 6726-6729` at
    /// `a360712c9d`): strict lowercase `parse_color_spec` with 8-bit channel
    /// truncation (`(v >> 8) * 257`), case-insensitive `Vw32_color_map` lookup
    /// without whitespace trimming, and trailing ASCII digit stripping fallback
    /// (`"red7"` -> `"red"`, `"SystemWindow2"` -> `"SystemWindow"`).
    Win32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
enum PlatformColorData {
    X11 {
        entries: Vec<(String, (u8, u8, u8))>,
    },
    Ns {
        entries: Vec<NsColorEntry>,
    },
    /// Win32 `Control Panel\Colors` overlay paired with `etc/rgb.txt` fallback
    /// (used when `w32-color-map` is not bound in Lisp).
    Win32Overlay {
        entries: Vec<(String, (u8, u8, u8))>,
    },
    /// Live `w32-color-map` alist snapshot in forward alist order (first match
    /// wins, no `etc/rgb.txt` fallback, raw bytes for non-UTF-8 entries).
    Win32LiveAlist {
        entries: Vec<(Vec<u8>, (u8, u8, u8))>,
    },
}

impl Default for PlatformColorData {
    fn default() -> Self {
        Self::X11 {
            entries: Vec::new(),
        }
    }
}

/// Platform-supplied logical color table (for example Win32
/// `Control Panel\Colors` `"System*"` entries, **UNATTESTED** against a
/// Windows GNU Emacs 31.1 binary, source contract `src/w32fns.c:883-927` at
/// `a360712c9d`; or macOS `[NSColorList availableColorLists]`,
/// `src/nsterm.m:2280-2294`).
///
/// Paired with GNU's `parse_color_spec` (`#hex`, `rgb:`, `rgbi:`) and the X11
/// `etc/rgb.txt` table as the color-lookup authority across Lisp color
/// queries, face realization, frame parameters, tooltips, and image decoders.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct PlatformColorMap {
    data: PlatformColorData,
}

impl PlatformColorMap {
    /// An empty platform logical color map with [`ColorResolutionPolicy::X11`].
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            data: PlatformColorData::X11 {
                entries: Vec::new(),
            },
        }
    }

    /// Canonical shared empty map handle, avoiding per-table allocation and
    /// keeping `Arc::ptr_eq` true between freshly constructed owners.
    #[must_use]
    pub fn empty_arc() -> std::sync::Arc<Self> {
        static EMPTY: std::sync::OnceLock<std::sync::Arc<PlatformColorMap>> =
            std::sync::OnceLock::new();
        std::sync::Arc::clone(EMPTY.get_or_init(|| std::sync::Arc::new(Self::empty())))
    }

    /// Construct a logical color map with [`ColorResolutionPolicy::X11`].
    #[must_use]
    pub fn new(entries: Vec<(String, (u8, u8, u8))>) -> Self {
        Self {
            data: PlatformColorData::X11 { entries },
        }
    }

    /// Construct a macOS Cocoa / GNUstep color map with
    /// [`ColorResolutionPolicy::Ns`] and no `NSColorList` entries (falls back
    /// to `etc/rgb.txt`).
    #[must_use]
    pub const fn ns() -> Self {
        Self {
            data: PlatformColorData::Ns {
                entries: Vec::new(),
            },
        }
    }

    /// Construct a macOS Cocoa / GNUstep color map populated from
    /// `[NSColorList availableColorLists]` in forward OS order.
    #[must_use]
    pub fn ns_with_entries(entries: Vec<NsColorEntry>) -> Self {
        Self {
            data: PlatformColorData::Ns { entries },
        }
    }

    /// Construct a Win32 logical color map (`Control Panel\Colors` entries in
    /// enumeration order) with [`ColorResolutionPolicy::Win32`].
    #[must_use]
    pub fn win32(entries: Vec<(String, (u8, u8, u8))>) -> Self {
        Self {
            data: PlatformColorData::Win32Overlay { entries },
        }
    }

    /// Construct a Win32 color map directly from a live `w32-color-map` alist
    /// in forward alist order (first match wins, no `etc/rgb.txt` fallback).
    #[must_use]
    pub fn win32_live(entries: Vec<(Vec<u8>, (u8, u8, u8))>) -> Self {
        Self {
            data: PlatformColorData::Win32LiveAlist { entries },
        }
    }

    #[must_use]
    pub const fn policy(&self) -> ColorResolutionPolicy {
        match &self.data {
            PlatformColorData::X11 { .. } => ColorResolutionPolicy::X11,
            PlatformColorData::Ns { .. } => ColorResolutionPolicy::Ns,
            PlatformColorData::Win32Overlay { .. } | PlatformColorData::Win32LiveAlist { .. } => {
                ColorResolutionPolicy::Win32
            }
        }
    }

    #[must_use]
    pub const fn is_win32(&self) -> bool {
        matches!(
            self.data,
            PlatformColorData::Win32Overlay { .. } | PlatformColorData::Win32LiveAlist { .. }
        )
    }

    #[must_use]
    pub const fn is_ns(&self) -> bool {
        matches!(self.data, PlatformColorData::Ns { .. })
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        match &self.data {
            PlatformColorData::X11 { entries } | PlatformColorData::Win32Overlay { entries } => {
                entries.is_empty()
            }
            PlatformColorData::Ns { entries } => entries.is_empty(),
            PlatformColorData::Win32LiveAlist { entries } => entries.is_empty(),
        }
    }

    #[must_use]
    pub fn entries(&self) -> &[(String, (u8, u8, u8))] {
        match &self.data {
            PlatformColorData::X11 { entries } | PlatformColorData::Win32Overlay { entries } => {
                entries
            }
            PlatformColorData::Ns { .. } | PlatformColorData::Win32LiveAlist { .. } => &[],
        }
    }

    /// Case-insensitive lookup in the platform logical map alone, matching GNU
    /// `w32_color_map_lookup` (`src/w32fns.c:867` `lstrcmpi`, **UNATTESTED**
    /// on Windows).
    ///
    /// For `Win32Overlay` / `X11`, searches in reverse enumeration order
    /// because GNU `add_system_logical_colors_to_map` conses each enumerated
    /// value onto the front of `Vw32_color_map`. For `Win32LiveAlist`,
    /// searches in forward alist order (first match wins).
    #[must_use]
    pub fn lookup_logical(&self, name: &str) -> Option<(u8, u8, u8)> {
        match &self.data {
            PlatformColorData::X11 { entries } | PlatformColorData::Win32Overlay { entries } => {
                entries
                    .iter()
                    .rev()
                    .find(|(entry_name, _)| entry_name.eq_ignore_ascii_case(name))
                    .map(|(_, rgb)| *rgb)
            }
            PlatformColorData::Win32LiveAlist { entries } => entries
                .iter()
                .find(|(entry_name, _)| entry_name.eq_ignore_ascii_case(name.as_bytes()))
                .map(|(_, rgb)| *rgb),
            PlatformColorData::Ns { entries } => entries
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case(name))
                .map(|entry| reduce_to_8_bits(entry.defined_rgb16)),
        }
    }

    /// Resolve a named color against the platform map first, then `etc/rgb.txt`
    /// (except `Win32LiveAlist`, where `w32-color-map` is the sole named table
    /// per GNU `w32_color_map_lookup`, `src/w32fns.c:852-879`).
    #[must_use]
    pub fn lookup_name(&self, name: &str) -> Option<(u8, u8, u8)> {
        match &self.data {
            PlatformColorData::Win32LiveAlist { .. } => self.lookup_logical(name),
            _ => self.lookup_logical(name).or_else(|| x11_color_lookup(name)),
        }
    }

    fn resolve_win32_16bit(&self, spec: &str) -> Option<(u16, u16, u16)> {
        let expand_8bit =
            |(r, g, b): (u8, u8, u8)| (u16::from(r) * 257, u16::from(g) * 257, u16::from(b) * 257);
        // GNU `x_to_w32_color` (`src/w32fns.c:938-943`, **UNATTESTED** on
        // Windows) calls `parse_color_spec` directly and truncates to 8-bit
        // `COLORREF`; `Fxw_color_values` (`src/w32fns.c:6727-6729`) re-expands
        // via `(v << 8) | v`.
        if let Some(rgb16) = x11_color_spec_16bit(spec.as_bytes()) {
            return Some(expand_8bit(reduce_to_8_bits(rgb16)));
        }
        if let Some(rgb8) = self.lookup_name(spec) {
            return Some(expand_8bit(rgb8));
        }
        // GNU `x_to_w32_color` (`src/w32fns.c:954-969`, **UNATTESTED** on
        // Windows): if a lookup fails and the name ends in ASCII digits, strip
        // trailing digits (leaving at least one byte) and retry.
        let bytes = spec.as_bytes();
        if let Some(&last) = bytes.last()
            && last.is_ascii_digit()
        {
            let mut end = bytes.len();
            while end > 1 && bytes[end - 1].is_ascii_digit() {
                end -= 1;
            }
            if let Some(approx) = spec.get(..end) {
                return self.lookup_name(approx).map(expand_8bit);
            }
        }
        None
    }

    fn resolve_x11_16bit(&self, spec: &str) -> Option<(u16, u16, u16)> {
        let expand_8bit =
            |(r, g, b): (u8, u8, u8)| (u16::from(r) * 257, u16::from(g) * 257, u16::from(b) * 257);
        // GNU `x_parse_color` (`src/xterm.c:9281`): lowercase `parse_color_spec`
        // (`#hex`, `rgb:`, `rgbi:`) runs before `XParseColor`.
        if let Some(rgb) = x11_color_spec_16bit(spec.as_bytes()) {
            return Some(rgb);
        }
        // Non-lowercase `RGB:` bypasses `parse_color_spec` and hits libX11
        // `XParseColor` -> `_XcmsParseColorString` -> `XcmsLRGB_RGB_ParseString`
        // (`libX11-1.8.13/src/xcms/LRGB.c:1332-1377`), which produces the same
        // scaled 16-bit RGB channels as lowercase `rgb:`.
        if spec.len() >= 4 && spec.as_bytes()[..4].eq_ignore_ascii_case(b"rgb:") {
            let mut normalized = Vec::with_capacity(spec.len());
            normalized.extend_from_slice(b"rgb:");
            normalized.extend_from_slice(&spec.as_bytes()[4..]);
            if let Some(rgb) = x11_color_spec_16bit(&normalized) {
                return Some(rgb);
            }
        }
        // Non-lowercase `RGBI:` / `Rgbi:` bypasses `parse_color_spec` and hits
        // libX11 `XParseColor` -> `XcmsRGBiToRGB` with the default Tektronix
        // CRT screen characterization (`libX11-1.8.13/src/xcms/LRGB.c:225-414,
        // 1103-1226, 1642-1714`).
        if let Some(rgb) = xcms_rgbi::parse_x11_xcms_rgbi_16bit(spec) {
            return Some(rgb);
        }
        self.lookup_name(spec).map(expand_8bit)
    }

    /// Resolve any color string into 16-bit `(R, G, B)` channels for Lisp color
    /// value queries (`xw-color-values` / `color-values`) without trimming
    /// leading or trailing whitespace.
    ///
    /// On [`ColorResolutionPolicy::Ns`], matches GNU `Fxw_color_values`
    /// (`src/nsfns.m:2639-2643`, `lrint(c * 65535)`). For `defined_color_hook`
    /// callers (`color-distance`, `color-gray-p`, face realization), use
    /// [`Self::resolve_defined_16bit`].
    #[must_use]
    pub fn resolve_16bit(&self, spec: &str) -> Option<(u16, u16, u16)> {
        let expand_8bit =
            |(r, g, b): (u8, u8, u8)| (u16::from(r) * 257, u16::from(g) * 257, u16::from(b) * 257);
        match &self.data {
            PlatformColorData::X11 { .. } => self.resolve_x11_16bit(spec),
            PlatformColorData::Ns { entries } => {
                if let Some(rgb) = x11_color_spec_16bit(spec.as_bytes()) {
                    return Some(rgb);
                }
                if let Some(rgb) = parse_ns_decimal_triple_rounded(spec) {
                    return Some(rgb);
                }
                if let Some(entry) = entries
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case(spec))
                {
                    return Some(entry.xw_rgb16);
                }
                x11_color_lookup(spec).map(expand_8bit)
            }
            PlatformColorData::Win32Overlay { .. } | PlatformColorData::Win32LiveAlist { .. } => {
                self.resolve_win32_16bit(spec)
            }
        }
    }

    /// Resolve any color string into 16-bit `(R, G, B)` channels for GNU's
    /// `FRAME_TERMINAL(f)->defined_color_hook` (`color-distance`,
    /// `color-gray-p`, face realization).
    ///
    /// Identical to [`Self::resolve_16bit`] under `X11` and `Win32`. Under
    /// `Ns`, mirrors GNU `ns_defined_color` -> `ns_query_color`
    /// (`src/nsterm.m:2324-2326`), which truncates `(unsigned short)(c * 65535)`
    /// rather than calling `lrint`.
    #[must_use]
    pub fn resolve_defined_16bit(&self, spec: &str) -> Option<(u16, u16, u16)> {
        let expand_8bit =
            |(r, g, b): (u8, u8, u8)| (u16::from(r) * 257, u16::from(g) * 257, u16::from(b) * 257);
        match &self.data {
            PlatformColorData::X11 { .. } => self.resolve_x11_16bit(spec),
            PlatformColorData::Ns { entries } => {
                if let Some(rgb) = x11_color_spec_16bit(spec.as_bytes()) {
                    return Some(rgb);
                }
                if let Some(rgb) = parse_ns_decimal_triple_truncated(spec) {
                    return Some(rgb);
                }
                if let Some(entry) = entries
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case(spec))
                {
                    return Some(entry.defined_rgb16);
                }
                x11_color_lookup(spec).map(expand_8bit)
            }
            PlatformColorData::Win32Overlay { .. } | PlatformColorData::Win32LiveAlist { .. } => {
                self.resolve_win32_16bit(spec)
            }
        }
    }

    /// Resolve any color string into 8-bit `(R, G, B)` channels using the same
    /// authority as [`Self::resolve_defined_16bit`].
    #[must_use]
    pub fn resolve_rgb8(&self, spec: &str) -> Option<(u8, u8, u8)> {
        self.resolve_defined_16bit(spec).map(reduce_to_8_bits)
    }
}

#[cfg(test)]
#[path = "x11_colors/tests/x11_colors_test.rs"]
mod tests;
