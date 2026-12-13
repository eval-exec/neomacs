//! Pure Rust XPM (X PixMap) decoder
//!
//! Parses XPM2 and XPM3 format image data and produces RGBA pixel buffers.
//!
//! Color handling mirrors GNU `xpm_load_image` (src/image.c:6327-6591): each
//! color line's keys are walked in GNU's order, a value runs until the next key
//! token (so `light blue` is one name), and the value is resolved through the
//! same X11 `rgb.txt` database face colors come from
//! ([`neomacs_display_protocol::x11_color_value`]). `None` is transparency, and
//! a value that resolves to no color leaves its key out of the table, so those
//! pixels take the frame's foreground pixel (`fallback`) exactly as GNU paints
//! them — never a substitute like black.

use neomacs_display_protocol::{ImageColorSymbols, PlatformColorMap};
use std::collections::HashMap;
use std::path::Path;

/// Decode XPM image from in-memory data, returning (width, height, rgba_pixels).
///
/// `fallback` is what GNU paints a pixel whose color key has no resolvable
/// color with: `FRAME_FOREGROUND_PIXEL` read once at load (src/image.c:6518,
/// 6537-6538) -- the frame's `foreground-color` parameter, which GNU keeps
/// equal to the `default` face's foreground (src/xfaces.c:4394-4404). Callers
/// pass `ImageColorContext::frame_foreground`, which is that value; the face
/// the image is displayed under and the specification's `:foreground` are not
/// consulted, as in GNU. GNU's fallback is opaque, so no alpha travels.
pub fn decode_xpm_data(data: &[u8], fallback: [u8; 3]) -> Option<(u32, u32, Vec<u8>)> {
    decode_xpm_data_with_symbols(data, fallback, &ImageColorSymbols::empty())
}

/// Decode XPM image from in-memory data with an explicit `:color-symbols`
/// override table (GNU `xpm_load_image`, `src/image.c:6432, 6488-6514`).
pub fn decode_xpm_data_with_symbols(
    data: &[u8],
    fallback: [u8; 3],
    color_symbols: &ImageColorSymbols,
) -> Option<(u32, u32, Vec<u8>)> {
    decode_xpm_data_with_colors(data, fallback, color_symbols, &PlatformColorMap::empty())
}

/// Decode XPM image from in-memory data with an explicit `:color-symbols`
/// override table and backend [`PlatformColorMap`] authority (GNU
/// `xpm_load_image`, `src/image.c:6496, 6507`, routing color names through the
/// frame's `defined_color_hook`).
pub fn decode_xpm_data_with_colors(
    data: &[u8],
    fallback: [u8; 3],
    color_symbols: &ImageColorSymbols,
    platform_colors: &PlatformColorMap,
) -> Option<(u32, u32, Vec<u8>)> {
    let strings = extract_strings(data)?;
    decode_from_strings(&strings, fallback, color_symbols, platform_colors)
}

/// Decode XPM image from a file path. See [`decode_xpm_data`] for `fallback`.
pub fn decode_xpm_file(path: &Path, fallback: [u8; 3]) -> Option<(u32, u32, Vec<u8>)> {
    decode_xpm_file_with_symbols(path, fallback, &ImageColorSymbols::empty())
}

/// Decode XPM image from a file path with an explicit `:color-symbols`
/// override table.
pub fn decode_xpm_file_with_symbols(
    path: &Path,
    fallback: [u8; 3],
    color_symbols: &ImageColorSymbols,
) -> Option<(u32, u32, Vec<u8>)> {
    decode_xpm_file_with_colors(path, fallback, color_symbols, &PlatformColorMap::empty())
}

/// Decode XPM image from a file path with an explicit `:color-symbols`
/// override table and backend [`PlatformColorMap`] authority.
pub fn decode_xpm_file_with_colors(
    path: &Path,
    fallback: [u8; 3],
    color_symbols: &ImageColorSymbols,
    platform_colors: &PlatformColorMap,
) -> Option<(u32, u32, Vec<u8>)> {
    let data = std::fs::read(path).ok()?;
    decode_xpm_data_with_colors(&data, fallback, color_symbols, platform_colors)
}

/// Query XPM dimensions without full decode (header only).
pub fn query_xpm_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let strings = extract_strings(data)?;
    if strings.is_empty() {
        return None;
    }
    let header = parse_header(strings[0])?;
    Some((header.width, header.height))
}

struct XpmHeader {
    width: u32,
    height: u32,
    ncolors: u32,
    chars_per_pixel: u32,
}

fn parse_header(s: &[u8]) -> Option<XpmHeader> {
    let text = std::str::from_utf8(s).ok()?;
    let mut parts = text.split_whitespace();
    let width: u32 = parts.next()?.parse().ok()?;
    let height: u32 = parts.next()?.parse().ok()?;
    let ncolors: u32 = parts.next()?.parse().ok()?;
    let chars_per_pixel: u32 = parts.next()?.parse().ok()?;
    if width == 0 || height == 0 || ncolors == 0 || chars_per_pixel == 0 {
        return None;
    }
    Some(XpmHeader {
        width,
        height,
        ncolors,
        chars_per_pixel,
    })
}

/// Extract quoted strings from XPM data.
/// Handles both XPM3 (/* XPM */ with C string array) and XPM2 (! XPM2 with plain lines).
fn extract_strings(data: &[u8]) -> Option<Vec<&[u8]>> {
    // Check for XPM2 format: starts with "! XPM2"
    if data.starts_with(b"! XPM2") {
        return extract_xpm2_lines(data);
    }

    // XPM3 format: extract C string literals between double quotes
    let mut strings = Vec::new();
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'"' {
            i += 1;
            let start = i;
            while i < data.len() && data[i] != b'"' {
                // Handle backslash escapes
                if data[i] == b'\\' && i + 1 < data.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            strings.push(&data[start..i]);
            if i < data.len() {
                i += 1; // skip closing quote
            }
        } else {
            i += 1;
        }
    }

    if strings.is_empty() {
        None
    } else {
        Some(strings)
    }
}

/// Extract lines from XPM2 format (plain text, no C wrapper).
fn extract_xpm2_lines(data: &[u8]) -> Option<Vec<&[u8]>> {
    let mut lines: Vec<&[u8]> = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        let trimmed = trim_bytes(line);
        // Skip empty lines and the header line "! XPM2"
        if trimmed.is_empty() || trimmed.starts_with(b"! XPM2") || trimmed.starts_with(b"!") {
            continue;
        }
        lines.push(trimmed);
    }
    if lines.is_empty() { None } else { Some(lines) }
}

fn trim_bytes(b: &[u8]) -> &[u8] {
    let start = b
        .iter()
        .position(|&c| c != b' ' && c != b'\t' && c != b'\r')
        .unwrap_or(b.len());
    let end = b
        .iter()
        .rposition(|&c| c != b' ' && c != b'\t' && c != b'\r')
        .map_or(start, |p| p + 1);
    &b[start..end]
}

/// Upper bound on one decoded XPM RGBA buffer (256 MiB, matching a safe cap
/// well below allocator exhaustion alongside GNU `check_image_size` in
/// `src/image.c:6394`). Every pixel row is also validated against `width * cpp`
/// BEFORE allocating so a crafted header cannot trigger an out-of-memory abort.
const MAX_XPM_RGBA_BYTES: usize = 256 * 1024 * 1024;

fn decode_from_strings(
    strings: &[&[u8]],
    fallback: [u8; 3],
    color_symbols: &ImageColorSymbols,
    platform_colors: &PlatformColorMap,
) -> Option<(u32, u32, Vec<u8>)> {
    if strings.is_empty() {
        return None;
    }

    let header = parse_header(strings[0])?;
    let w = usize::try_from(header.width).ok()?;
    let h = usize::try_from(header.height).ok()?;
    let ncolors = usize::try_from(header.ncolors).ok()?;
    let cpp = usize::try_from(header.chars_per_pixel).ok()?;
    let pixel_start = 1usize.checked_add(ncolors)?;
    let expected_strings = pixel_start.checked_add(h)?;
    if strings.len() < expected_strings {
        tracing::warn!(
            "XPM: expected {} strings, got {}",
            expected_strings,
            strings.len()
        );
        return None;
    }

    // Validate header dimensions against row byte lengths and allocation bounds
    // BEFORE allocating the RGBA buffer (GNU `xpm_load_image` checks
    // `check_image_size`, `src/image.c:6394`; never abort on a huge header).
    let row_bytes = w.checked_mul(cpp)?;
    let rgba_bytes = w.checked_mul(h)?.checked_mul(4)?;
    if rgba_bytes > MAX_XPM_RGBA_BYTES {
        tracing::warn!(
            "XPM: decoded size {}x{} ({} bytes) exceeds limit ({} bytes)",
            header.width,
            header.height,
            rgba_bytes,
            MAX_XPM_RGBA_BYTES
        );
        return None;
    }
    let pixel_rows = &strings[pixel_start..expected_strings];
    for (y, row) in pixel_rows.iter().enumerate() {
        if row.len() < row_bytes {
            tracing::warn!(
                "XPM: row {} too short (need {} bytes, have {})",
                y,
                row_bytes,
                row.len()
            );
            return None;
        }
    }

    // Parse color table. GNU fails the whole image for a malformed line
    // (`goto failure`, src/image.c:6440-6516) but keeps walking for a line
    // whose color merely does not resolve: that key stays out of the table.
    let mut colors: HashMap<Vec<u8>, XpmColorValue> = HashMap::with_capacity(ncolors);
    for i in 0..ncolors {
        let line = strings[1 + i];
        // `len <= chars_per_pixel` is GNU's failure test: a color line must
        // carry definitions after its pixel key (src/image.c:6448).
        if line.len() <= cpp {
            tracing::warn!("XPM: color line {} has no definitions", i);
            return None;
        }
        let key = line[..cpp].to_vec();
        match parse_color_line(&line[cpp..], color_symbols, platform_colors)? {
            ColorLine::Defined(color) => {
                colors.insert(key, color);
            }
            ColorLine::Unresolved => tracing::debug!(
                "XPM: color line {:?} defines no resolvable color; \
                 pixels using it take the fallback",
                String::from_utf8_lossy(&line[cpp..])
            ),
        }
    }

    // Parse pixel data (every row length was validated above).
    let mut rgba = vec![0u8; rgba_bytes];
    let fallback = XpmColorValue::Rgb(fallback);

    for (y, row) in pixel_rows.iter().enumerate() {
        for x in 0..w {
            let start = x * cpp;
            let pixel_key = &row[start..start + cpp];
            let color = colors.get(pixel_key).copied().unwrap_or(fallback).rgba8();
            let idx = (y * w + x) * 4;
            rgba[idx] = color[0];
            rgba[idx + 1] = color[1];
            rgba[idx + 2] = color[2];
            rgba[idx + 3] = color[3];
        }
    }

    let width = header.width;
    let height = header.height;

    Some((width, height, rgba))
}

/// GNU's XPM color keys (src/image.c:6288-6296), in GNU's priority order: a
/// line may carry several, and a color display uses the highest one present
/// (`best_key` is `c` whenever the display has color, src/image.c:6416-6417),
/// the first occurrence of it winning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum XpmColorKey {
    /// `s`: the symbolic name looked up in `:color-symbols` (`src/image.c:6473-6477,
    /// 6488-6502`). When `:color-symbols` maps it to a resolvable color (or
    /// `None`), it overrides any other key on the line; otherwise the highest
    /// visual key (`c > g > g4 > m`) is used.
    Symbol,
    /// `m`: monochrome.
    Mono,
    /// `g4`: four gray levels.
    Gray4,
    /// `g`: grayscale.
    Gray,
    /// `c`: color.
    Color,
}

impl XpmColorKey {
    /// GNU compares keys with `strcmp` (`xpm_str_to_color_key`,
    /// src/image.c:6298): case matters.
    fn from_token(token: &[u8]) -> Option<Self> {
        match token {
            b"s" => Some(Self::Symbol),
            b"m" => Some(Self::Mono),
            b"g4" => Some(Self::Gray4),
            b"g" => Some(Self::Gray),
            b"c" => Some(Self::Color),
            _ => None,
        }
    }
}

/// One color a color line resolved to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum XpmColorValue {
    /// `None`: GNU records `Qt` and the pixel is masked out (src/image.c:6505).
    Transparent,
    /// A color the display hook resolved.
    Rgb([u8; 3]),
}

impl XpmColorValue {
    fn rgba8(self) -> [u8; 4] {
        match self {
            Self::Transparent => [0, 0, 0, 0],
            Self::Rgb([red, green, blue]) => [red, green, blue, 255],
        }
    }
}

/// What one color line contributes to the color table
/// (GNU src/image.c:6487-6513).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColorLine {
    Defined(XpmColorValue),
    /// No key this display uses, or a value that resolved to nothing: GNU
    /// leaves the key out of the table, and pixels carrying it are painted with
    /// the frame's foreground (src/image.c:6537-6538).
    Unresolved,
}

/// Read one color line's `KEY VALUE [KEY VALUE ...]` tail — everything after
/// the pixel key — as GNU does (src/image.c:6453-6485).
///
/// A value runs until the next key token, which is what makes `c light blue`
/// one name instead of a name and a stray token. `None` means the line is
/// malformed, which fails the whole image in GNU too, rather than substituting
/// a color for it.
fn parse_color_line(
    rest: &[u8],
    color_symbols: &ImageColorSymbols,
    platform_colors: &PlatformColorMap,
) -> Option<ColorLine> {
    // GNU tokenizes with `strtok (buffer, " \t")`, so runs of blanks and tabs
    // separate and disappear.
    let mut tokens = rest
        .split(|byte| *byte == b' ' || *byte == b'\t')
        .filter(|token| !token.is_empty());

    let mut key = XpmColorKey::from_token(tokens.next()?)?;
    let mut symbol_color: Option<Vec<u8>> = None;
    let mut chosen: Option<(XpmColorKey, Vec<u8>)> = None;

    loop {
        // GNU requires a value after every key (`color == NULL` fails).
        let mut value = tokens.next()?.to_vec();
        let mut next_key = None;
        for token in tokens.by_ref() {
            if let Some(found) = XpmColorKey::from_token(token) {
                next_key = Some(found);
                break;
            }
            // `color[strlen (color)] = ' '`: continue the value across the
            // blank `strtok` replaced.
            value.push(b' ');
            value.extend_from_slice(token);
        }

        // First `s` key records `symbol_color` (`if (NILP (symbol_color))`,
        // src/image.c:6473-6477); otherwise a strictly higher visual key
        // replaces the choice (`max_key < key && key <= best_key`, :6478-6482).
        if key == XpmColorKey::Symbol {
            if symbol_color.is_none() {
                symbol_color = Some(value);
            }
        } else if chosen.as_ref().is_none_or(|(best, _)| *best < key) {
            chosen = Some((key, value));
        }

        match next_key {
            Some(found) => key = found,
            None => break,
        }
    }

    // GNU checks `:color-symbols` first (`src/image.c:6488-6502`) via exact
    // `Fassoc`. If the mapped color resolves (or is `None`), it overrides any
    // visual key on the line; otherwise fall back to `max_color` (:6503-6511).
    if !color_symbols.is_empty()
        && let Some(symbol) = symbol_color.as_deref()
        && let Ok(symbol) = std::str::from_utf8(symbol)
        && let Some(specified) = color_symbols.lookup(symbol)
        && let Some(color) = resolve_color_value(specified.as_bytes(), platform_colors)
    {
        return Some(ColorLine::Defined(color));
    }

    Some(match chosen {
        Some((_, value)) => match resolve_color_value(&value, platform_colors) {
            Some(color) => ColorLine::Defined(color),
            None => ColorLine::Unresolved,
        },
        None => ColorLine::Unresolved,
    })
}

/// Resolve one color value the way GNU hands it to the frame's
/// `defined_color_hook` (src/image.c:6505-6510): `None` is transparency,
/// everything else is resolved through the backend [`PlatformColorMap`]
/// (X11/Ns/Win32 numeric specs, platform logical colors, and `etc/rgb.txt`).
///
/// `opaque` is deliberately not special-cased. The libXpm loader maps that name
/// to the frame foreground explicitly (src/image.c:5634-5641); the hand-written
/// loader this decoder mirrors leaves it unresolved, which paints the same
/// pixel (src/image.c:6512-6538). `etc/images/letter.xpm` ships that name and
/// is covered by the corpus cross-check beside these tests.
fn resolve_color_value(value: &[u8], platform_colors: &PlatformColorMap) -> Option<XpmColorValue> {
    // GNU's `xstrcasecmp (max_color, "None")`.
    let value = std::str::from_utf8(value).ok()?;
    if value.eq_ignore_ascii_case("none") {
        return Some(XpmColorValue::Transparent);
    }
    platform_colors
        .resolve_rgb8(value)
        .map(|(r, g, b)| XpmColorValue::Rgb([r, g, b]))
}

#[cfg(test)]
#[path = "xpm/tests/xpm_test.rs"]
mod tests;

/// The independent-decoder cross-check lives beside the GNU-shaped tests:
/// GNU is the specification, so it is a smoke check rather than an oracle.
#[cfg(test)]
#[path = "xpm/tests/corpus_test.rs"]
mod corpus_tests;

/// The issue's upstream artwork, prefetched by `cargo xtask image-fixtures`
/// and verified from the cache at test time (nyan-mode, issue #545).
#[cfg(test)]
#[path = "xpm/tests/nyan_mode_test.rs"]
mod nyan_mode_tests;
