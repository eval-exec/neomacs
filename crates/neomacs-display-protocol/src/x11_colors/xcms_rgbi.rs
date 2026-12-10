//! libX11 1.8.13 Xcms default `RGBi:` -> `RGB` conversion.
//!
//! Primary source: `libX11-1.8.13` (linked by the attested `linux-gtk3`
//! GNU Emacs 31.1 oracle binary):
//! - `src/ParseCol.c:93-102` (`XParseColor` -> `_XcmsResolveColorString(..., XcmsRGBFormat)`)
//! - `src/xcms/cmsColNm.c:219-233, 889-898` (`_XcmsCopyISOLatin1Lowered`, `_XcmsParseColorString`)
//! - `src/xcms/CvCols.c:631-697, 826-833` (`_XcmsDDConvertColors`: `XcmsRGBiFormat` -> `XcmsRGBFormat`
//!   runs `XcmsRGBiToRGB` directly)
//! - `src/xcms/LRGB.c:100-118` (`MASK[17]`, `MASK[8] = 0xff00`)
//! - `src/xcms/LRGB.c:225-414` (`Default_RGB_{Red,Green,Blue}Tuples`, Tektronix 19" Sony CRT,
//!   PART_NUMBER `119-2451-00`, MODEL `Tek4300, Tek4800`)
//! - `src/xcms/LRGB.c:1103-1141` (`_XcmsIntensityInterpolation`)
//! - `src/xcms/LRGB.c:1162-1226` (`_XcmsTableSearch`)
//! - `src/xcms/LRGB.c:1388-1456` (`XcmsLRGB_RGBi_ParseString`)
//! - `src/xcms/LRGB.c:1642-1714` (`XcmsRGBiToRGB`)
//! - `src/xcms/LRGB.c:1805-1844` (`_XcmsLRGB_InitScrnDefault`)

#[derive(Clone, Copy)]
struct IntensityRec {
    value: u16,
    intensity: f64,
}

/// `MASK[8]` from `libX11-1.8.13/src/xcms/LRGB.c:109` (8 bits per RGB on a
/// standard 24/32-bit TrueColor X11 visual).
const BITS_PER_RGB: u32 = 8;
const MASK_8BIT: u16 = 0xff00;

/// `Default_RGB_RedTuples` (`libX11-1.8.13/src/xcms/LRGB.c:230-284`, 52 entries).
const DEFAULT_RGB_RED_TUPLES: [IntensityRec; 52] = [
    IntensityRec {
        value: 0x0000,
        intensity: 0.000000,
    },
    IntensityRec {
        value: 0x0909,
        intensity: 0.000000,
    },
    IntensityRec {
        value: 0x0a0a,
        intensity: 0.000936,
    },
    IntensityRec {
        value: 0x0f0f,
        intensity: 0.001481,
    },
    IntensityRec {
        value: 0x1414,
        intensity: 0.002329,
    },
    IntensityRec {
        value: 0x1919,
        intensity: 0.003529,
    },
    IntensityRec {
        value: 0x1e1e,
        intensity: 0.005127,
    },
    IntensityRec {
        value: 0x2323,
        intensity: 0.007169,
    },
    IntensityRec {
        value: 0x2828,
        intensity: 0.009699,
    },
    IntensityRec {
        value: 0x2d2d,
        intensity: 0.012759,
    },
    IntensityRec {
        value: 0x3232,
        intensity: 0.016392,
    },
    IntensityRec {
        value: 0x3737,
        intensity: 0.020637,
    },
    IntensityRec {
        value: 0x3c3c,
        intensity: 0.025533,
    },
    IntensityRec {
        value: 0x4141,
        intensity: 0.031119,
    },
    IntensityRec {
        value: 0x4646,
        intensity: 0.037431,
    },
    IntensityRec {
        value: 0x4b4b,
        intensity: 0.044504,
    },
    IntensityRec {
        value: 0x5050,
        intensity: 0.052373,
    },
    IntensityRec {
        value: 0x5555,
        intensity: 0.061069,
    },
    IntensityRec {
        value: 0x5a5a,
        intensity: 0.070624,
    },
    IntensityRec {
        value: 0x5f5f,
        intensity: 0.081070,
    },
    IntensityRec {
        value: 0x6464,
        intensity: 0.092433,
    },
    IntensityRec {
        value: 0x6969,
        intensity: 0.104744,
    },
    IntensityRec {
        value: 0x6e6e,
        intensity: 0.118026,
    },
    IntensityRec {
        value: 0x7373,
        intensity: 0.132307,
    },
    IntensityRec {
        value: 0x7878,
        intensity: 0.147610,
    },
    IntensityRec {
        value: 0x7d7d,
        intensity: 0.163958,
    },
    IntensityRec {
        value: 0x8282,
        intensity: 0.181371,
    },
    IntensityRec {
        value: 0x8787,
        intensity: 0.199871,
    },
    IntensityRec {
        value: 0x8c8c,
        intensity: 0.219475,
    },
    IntensityRec {
        value: 0x9191,
        intensity: 0.240202,
    },
    IntensityRec {
        value: 0x9696,
        intensity: 0.262069,
    },
    IntensityRec {
        value: 0x9b9b,
        intensity: 0.285089,
    },
    IntensityRec {
        value: 0xa0a0,
        intensity: 0.309278,
    },
    IntensityRec {
        value: 0xa5a5,
        intensity: 0.334647,
    },
    IntensityRec {
        value: 0xaaaa,
        intensity: 0.361208,
    },
    IntensityRec {
        value: 0xafaf,
        intensity: 0.388971,
    },
    IntensityRec {
        value: 0xb4b4,
        intensity: 0.417945,
    },
    IntensityRec {
        value: 0xb9b9,
        intensity: 0.448138,
    },
    IntensityRec {
        value: 0xbebe,
        intensity: 0.479555,
    },
    IntensityRec {
        value: 0xc3c3,
        intensity: 0.512202,
    },
    IntensityRec {
        value: 0xc8c8,
        intensity: 0.546082,
    },
    IntensityRec {
        value: 0xcdcd,
        intensity: 0.581199,
    },
    IntensityRec {
        value: 0xd2d2,
        intensity: 0.617552,
    },
    IntensityRec {
        value: 0xd7d7,
        intensity: 0.655144,
    },
    IntensityRec {
        value: 0xdcdc,
        intensity: 0.693971,
    },
    IntensityRec {
        value: 0xe1e1,
        intensity: 0.734031,
    },
    IntensityRec {
        value: 0xe6e6,
        intensity: 0.775322,
    },
    IntensityRec {
        value: 0xebeb,
        intensity: 0.817837,
    },
    IntensityRec {
        value: 0xf0f0,
        intensity: 0.861571,
    },
    IntensityRec {
        value: 0xf5f5,
        intensity: 0.906515,
    },
    IntensityRec {
        value: 0xfafa,
        intensity: 0.952662,
    },
    IntensityRec {
        value: 0xffff,
        intensity: 1.000000,
    },
];

/// `Default_RGB_GreenTuples` (`libX11-1.8.13/src/xcms/LRGB.c:286-338`, 50 entries).
const DEFAULT_RGB_GREEN_TUPLES: [IntensityRec; 50] = [
    IntensityRec {
        value: 0x0000,
        intensity: 0.000000,
    },
    IntensityRec {
        value: 0x1313,
        intensity: 0.000000,
    },
    IntensityRec {
        value: 0x1414,
        intensity: 0.000832,
    },
    IntensityRec {
        value: 0x1919,
        intensity: 0.001998,
    },
    IntensityRec {
        value: 0x1e1e,
        intensity: 0.003612,
    },
    IntensityRec {
        value: 0x2323,
        intensity: 0.005736,
    },
    IntensityRec {
        value: 0x2828,
        intensity: 0.008428,
    },
    IntensityRec {
        value: 0x2d2d,
        intensity: 0.011745,
    },
    IntensityRec {
        value: 0x3232,
        intensity: 0.015740,
    },
    IntensityRec {
        value: 0x3737,
        intensity: 0.020463,
    },
    IntensityRec {
        value: 0x3c3c,
        intensity: 0.025960,
    },
    IntensityRec {
        value: 0x4141,
        intensity: 0.032275,
    },
    IntensityRec {
        value: 0x4646,
        intensity: 0.039449,
    },
    IntensityRec {
        value: 0x4b4b,
        intensity: 0.047519,
    },
    IntensityRec {
        value: 0x5050,
        intensity: 0.056520,
    },
    IntensityRec {
        value: 0x5555,
        intensity: 0.066484,
    },
    IntensityRec {
        value: 0x5a5a,
        intensity: 0.077439,
    },
    IntensityRec {
        value: 0x5f5f,
        intensity: 0.089409,
    },
    IntensityRec {
        value: 0x6464,
        intensity: 0.102418,
    },
    IntensityRec {
        value: 0x6969,
        intensity: 0.116485,
    },
    IntensityRec {
        value: 0x6e6e,
        intensity: 0.131625,
    },
    IntensityRec {
        value: 0x7373,
        intensity: 0.147853,
    },
    IntensityRec {
        value: 0x7878,
        intensity: 0.165176,
    },
    IntensityRec {
        value: 0x7d7d,
        intensity: 0.183604,
    },
    IntensityRec {
        value: 0x8282,
        intensity: 0.203140,
    },
    IntensityRec {
        value: 0x8787,
        intensity: 0.223783,
    },
    IntensityRec {
        value: 0x8c8c,
        intensity: 0.245533,
    },
    IntensityRec {
        value: 0x9191,
        intensity: 0.268384,
    },
    IntensityRec {
        value: 0x9696,
        intensity: 0.292327,
    },
    IntensityRec {
        value: 0x9b9b,
        intensity: 0.317351,
    },
    IntensityRec {
        value: 0xa0a0,
        intensity: 0.343441,
    },
    IntensityRec {
        value: 0xa5a5,
        intensity: 0.370580,
    },
    IntensityRec {
        value: 0xaaaa,
        intensity: 0.398747,
    },
    IntensityRec {
        value: 0xafaf,
        intensity: 0.427919,
    },
    IntensityRec {
        value: 0xb4b4,
        intensity: 0.458068,
    },
    IntensityRec {
        value: 0xb9b9,
        intensity: 0.489165,
    },
    IntensityRec {
        value: 0xbebe,
        intensity: 0.521176,
    },
    IntensityRec {
        value: 0xc3c3,
        intensity: 0.554067,
    },
    IntensityRec {
        value: 0xc8c8,
        intensity: 0.587797,
    },
    IntensityRec {
        value: 0xcdcd,
        intensity: 0.622324,
    },
    IntensityRec {
        value: 0xd2d2,
        intensity: 0.657604,
    },
    IntensityRec {
        value: 0xd7d7,
        intensity: 0.693588,
    },
    IntensityRec {
        value: 0xdcdc,
        intensity: 0.730225,
    },
    IntensityRec {
        value: 0xe1e1,
        intensity: 0.767459,
    },
    IntensityRec {
        value: 0xe6e6,
        intensity: 0.805235,
    },
    IntensityRec {
        value: 0xebeb,
        intensity: 0.843491,
    },
    IntensityRec {
        value: 0xf0f0,
        intensity: 0.882164,
    },
    IntensityRec {
        value: 0xf5f5,
        intensity: 0.921187,
    },
    IntensityRec {
        value: 0xfafa,
        intensity: 0.960490,
    },
    IntensityRec {
        value: 0xffff,
        intensity: 1.000000,
    },
];

/// `Default_RGB_BlueTuples` (`libX11-1.8.13/src/xcms/LRGB.c:340-393`, 51 entries).
const DEFAULT_RGB_BLUE_TUPLES: [IntensityRec; 51] = [
    IntensityRec {
        value: 0x0000,
        intensity: 0.000000,
    },
    IntensityRec {
        value: 0x0e0e,
        intensity: 0.000000,
    },
    IntensityRec {
        value: 0x0f0f,
        intensity: 0.001341,
    },
    IntensityRec {
        value: 0x1414,
        intensity: 0.002080,
    },
    IntensityRec {
        value: 0x1919,
        intensity: 0.003188,
    },
    IntensityRec {
        value: 0x1e1e,
        intensity: 0.004729,
    },
    IntensityRec {
        value: 0x2323,
        intensity: 0.006766,
    },
    IntensityRec {
        value: 0x2828,
        intensity: 0.009357,
    },
    IntensityRec {
        value: 0x2d2d,
        intensity: 0.012559,
    },
    IntensityRec {
        value: 0x3232,
        intensity: 0.016424,
    },
    IntensityRec {
        value: 0x3737,
        intensity: 0.021004,
    },
    IntensityRec {
        value: 0x3c3c,
        intensity: 0.026344,
    },
    IntensityRec {
        value: 0x4141,
        intensity: 0.032489,
    },
    IntensityRec {
        value: 0x4646,
        intensity: 0.039481,
    },
    IntensityRec {
        value: 0x4b4b,
        intensity: 0.047357,
    },
    IntensityRec {
        value: 0x5050,
        intensity: 0.056154,
    },
    IntensityRec {
        value: 0x5555,
        intensity: 0.065903,
    },
    IntensityRec {
        value: 0x5a5a,
        intensity: 0.076634,
    },
    IntensityRec {
        value: 0x5f5f,
        intensity: 0.088373,
    },
    IntensityRec {
        value: 0x6464,
        intensity: 0.101145,
    },
    IntensityRec {
        value: 0x6969,
        intensity: 0.114968,
    },
    IntensityRec {
        value: 0x6e6e,
        intensity: 0.129862,
    },
    IntensityRec {
        value: 0x7373,
        intensity: 0.145841,
    },
    IntensityRec {
        value: 0x7878,
        intensity: 0.162915,
    },
    IntensityRec {
        value: 0x7d7d,
        intensity: 0.181095,
    },
    IntensityRec {
        value: 0x8282,
        intensity: 0.200386,
    },
    IntensityRec {
        value: 0x8787,
        intensity: 0.220791,
    },
    IntensityRec {
        value: 0x8c8c,
        intensity: 0.242309,
    },
    IntensityRec {
        value: 0x9191,
        intensity: 0.264937,
    },
    IntensityRec {
        value: 0x9696,
        intensity: 0.288670,
    },
    IntensityRec {
        value: 0x9b9b,
        intensity: 0.313499,
    },
    IntensityRec {
        value: 0xa0a0,
        intensity: 0.339410,
    },
    IntensityRec {
        value: 0xa5a5,
        intensity: 0.366390,
    },
    IntensityRec {
        value: 0xaaaa,
        intensity: 0.394421,
    },
    IntensityRec {
        value: 0xafaf,
        intensity: 0.423481,
    },
    IntensityRec {
        value: 0xb4b4,
        intensity: 0.453547,
    },
    IntensityRec {
        value: 0xb9b9,
        intensity: 0.484592,
    },
    IntensityRec {
        value: 0xbebe,
        intensity: 0.516587,
    },
    IntensityRec {
        value: 0xc3c3,
        intensity: 0.549498,
    },
    IntensityRec {
        value: 0xc8c8,
        intensity: 0.583291,
    },
    IntensityRec {
        value: 0xcdcd,
        intensity: 0.617925,
    },
    IntensityRec {
        value: 0xd2d2,
        intensity: 0.653361,
    },
    IntensityRec {
        value: 0xd7d7,
        intensity: 0.689553,
    },
    IntensityRec {
        value: 0xdcdc,
        intensity: 0.726454,
    },
    IntensityRec {
        value: 0xe1e1,
        intensity: 0.764013,
    },
    IntensityRec {
        value: 0xe6e6,
        intensity: 0.802178,
    },
    IntensityRec {
        value: 0xebeb,
        intensity: 0.840891,
    },
    IntensityRec {
        value: 0xf0f0,
        intensity: 0.880093,
    },
    IntensityRec {
        value: 0xf5f5,
        intensity: 0.919723,
    },
    IntensityRec {
        value: 0xfafa,
        intensity: 0.959715,
    },
    IntensityRec {
        value: 0xffff,
        intensity: 1.00000,
    },
];

/// Scan one C `sscanf("%lf")` floating-point value from `bytes`, returning
/// `(value, remaining_bytes)` or `None` if no valid C float starts at `bytes`.
///
/// Mirrors glibc `sscanf("%lf")` as invoked by `XcmsLRGB_RGBi_ParseString`
/// (`libX11-1.8.13/src/xcms/LRGB.c:1426`):
/// - skips leading ASCII whitespace (`isspace`),
/// - accepts optional `+`/`-`, decimal digits with optional `.` and digits,
/// - if `e`/`E` immediately follows, requires a valid signed exponent (so
///   `0extra` fails `%lf`, whereas `0z` parses `0.0` and leaves `z`).
fn scan_c_double(mut bytes: &[u8]) -> Option<(f64, &[u8])> {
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
        if exp_i == exp_digits_start {
            // glibc `sscanf("%lf")` consumes the `e`/`E` as part of a failed
            // exponent match and reports a matching failure (e.g. `0extra`).
            return None;
        }
        i = exp_i;
    }
    let token = std::str::from_utf8(&bytes[..i]).ok()?;
    let value: f64 = token.parse().ok()?;
    if value.is_finite() {
        Some((value, &bytes[i..]))
    } else {
        None
    }
}

fn parse_rgbi_triple_raw(payload: &[u8]) -> Option<(f64, f64, f64)> {
    let (r, rest) = scan_c_double(payload)?;
    let rest = rest.strip_prefix(b"/")?;
    let (g, rest) = scan_c_double(rest)?;
    let rest = rest.strip_prefix(b"/")?;
    let (b, _rest) = scan_c_double(rest)?;
    Some((r, g, b))
}

/// Parse the payload after an `RGBi:` prefix (any non-lowercase casing),
/// mirroring `XcmsLRGB_RGBi_ParseString` (`libX11-1.8.13/src/xcms/LRGB.c:1426-1448`),
/// including its `.` <-> `,` locale retry.
fn parse_rgbi_triple(payload: &[u8]) -> Option<(f64, f64, f64)> {
    if let Some(rgb) = parse_rgbi_triple_raw(payload) {
        return Some(rgb);
    }
    if payload.iter().any(|&b| b == b'.' || b == b',') {
        let swapped: Vec<u8> = payload
            .iter()
            .map(|&b| match b {
                b'.' => b',',
                b',' => b'.',
                other => other,
            })
            .collect();
        return parse_rgbi_triple_raw(&swapped);
    }
    None
}

/// Exact transcription of `_XcmsIntensityInterpolation`
/// (`libX11-1.8.13/src/xcms/LRGB.c:1103-1141`) with `bitsPerRGB = 8`.
fn xcms_intensity_interpolation(intensity: f64, lo: IntensityRec, hi: IntensityRec) -> u16 {
    let shift = 16 - BITS_PER_RGB;
    let max_color: i64 = (1i64 << BITS_PER_RGB) - 1;
    let ratio = (intensity - lo.intensity) / (hi.intensity - lo.intensity);
    let mut target: i64 = i64::from(hi.value) - i64::from(lo.value);
    target = ((target as f64) * ratio) as i64;
    target += i64::from(lo.value);

    let mut up = ((target >> shift) * 0xFFFF) / max_color;
    let down;
    if up < target {
        down = up;
        up = (((down >> shift) + 1).min(max_color) * 0xFFFF) / max_color;
    } else {
        down = (((up >> shift) - 1).max(0) * 0xFFFF) / max_color;
    }
    let val = if (up - target) < (target - down) {
        up
    } else {
        down
    };
    (val as u16) & MASK_8BIT
}

/// Exact transcription of `_XcmsTableSearch` with `_XcmsIntensityCmp` and
/// `_XcmsIntensityInterpolation` (`libX11-1.8.13/src/xcms/LRGB.c:1162-1226`).
fn xcms_table_search(intensity: f64, table: &[IntensityRec]) -> u16 {
    let mut lo: usize = 0;
    let mut hi: usize = table.len() - 1;
    let mut mid: usize = 0;
    let mut last: usize = hi;

    if intensity <= table[0].intensity {
        return table[0].value & MASK_8BIT;
    }
    while mid != last {
        last = mid;
        mid = lo + (hi - lo) / 2;
        if intensity == table[mid].intensity {
            return table[mid].value & MASK_8BIT;
        } else if intensity < table[mid].intensity {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    xcms_intensity_interpolation(intensity, table[lo], table[hi])
}

/// Parse and convert a non-lowercase `RGBI:` / `Rgbi:` color spec under
/// `ColorResolutionPolicy::X11` using libX11's default `XcmsRGBiToRGB`
/// characterization (`libX11-1.8.13/src/xcms/LRGB.c:1642-1714`).
pub(super) fn parse_x11_xcms_rgbi_16bit(spec: &str) -> Option<(u16, u16, u16)> {
    let bytes = spec.as_bytes();
    if bytes.len() < 5 || !bytes[..5].eq_ignore_ascii_case(b"rgbi:") {
        return None;
    }
    let (r, g, b) = parse_rgbi_triple(&bytes[5..])?;
    Some((
        xcms_table_search(r, &DEFAULT_RGB_RED_TUPLES),
        xcms_table_search(g, &DEFAULT_RGB_GREEN_TUPLES),
        xcms_table_search(b, &DEFAULT_RGB_BLUE_TUPLES),
    ))
}
