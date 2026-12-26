//! Validated float-output-format and GNU print.c:1222-1284 rendering.
//! All state is scalar or owned per call; no Lisp state is cached.

use super::Value;
use neovm_value::strings_core::write_format_float;

/// Stream a float directly into `out` honoring `float-output-format` without
/// intermediate heap allocations.
pub(crate) fn write_float_with_output_format(
    f: f64,
    output_format: Option<Value>,
    out: &mut Vec<u8>,
) {
    if f.is_nan() || f.is_infinite() {
        write_format_float(f, out);
        return;
    }

    let Some(format) = output_format.and_then(|value| FloatOutputFormat::try_from(value).ok())
    else {
        write_format_float(f, out);
        return;
    };

    let start = out.len();
    if !format.render_into(f, out) {
        out.truncate(start);
        write_format_float(f, out);
        return;
    }
    finish_float_output_format_bytes(out, start, format.precision);
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn format_float_with_output_format(f: f64, output_format: Option<Value>) -> String {
    let mut out = Vec::with_capacity(24);
    write_float_with_output_format(f, output_format, &mut out);
    // SAFETY: float formatting only emits ASCII bytes.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Validated notation in GNU print.c:1253; adding a notation forces every
/// renderer to choose its precision semantics explicitly.
#[derive(Clone, Copy, Debug, Eq, PartialEq, num_enum::TryFromPrimitive)]
#[repr(u8)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum FloatNotation {
    Scientific = b'e',
    Fixed = b'f',
    General = b'g',
}

/// An omitted precision differs from explicit zero in GNU print.c:1266:
/// only explicit %.0f suppresses the float readability suffix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum FloatPrecision {
    Omitted,
    Explicit(u8),
}

impl FloatPrecision {
    #[doc(hidden)]
    pub fn digits(self) -> u8 {
        match self {
            Self::Omitted => 0,
            Self::Explicit(digits) => digits,
        }
    }
}

/// Constructor guarantees precision <= DBL_DIG, and permits explicit zero
/// only for Fixed. This per-call scalar has no shared or mutator-local state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct FloatOutputFormat {
    pub(crate) notation: FloatNotation,
    pub(crate) precision: FloatPrecision,
}

static_assertions::assert_impl_all!(FloatOutputFormat: Send, Sync);

#[derive(Debug, thiserror::Error)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum InvalidFloatOutputFormat {
    #[error("invalid float-output-format syntax")]
    Syntax,
    #[error("invalid float-output-format precision")]
    Precision,
}

impl TryFrom<Value> for FloatOutputFormat {
    type Error = InvalidFloatOutputFormat;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        let bytes = value
            .as_lisp_string()
            .ok_or(InvalidFloatOutputFormat::Syntax)?
            .as_bytes();
        let nul = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        let format = &bytes[..nul];
        if format.len() < 3 || format[0] != b'%' || format[1] != b'.' {
            return Err(InvalidFloatOutputFormat::Syntax);
        }

        let mut index = 2;
        let precision = if format.get(index).is_some_and(u8::is_ascii_digit) {
            let mut digits = 0u8;
            while let Some(byte) = format.get(index).filter(|byte| byte.is_ascii_digit()) {
                digits = digits * 10 + (byte - b'0');
                if u32::from(digits) > f64::DIGITS {
                    return Err(InvalidFloatOutputFormat::Precision);
                }
                index += 1;
            }
            FloatPrecision::Explicit(digits)
        } else {
            FloatPrecision::Omitted
        };

        let notation =
            FloatNotation::try_from(*format.get(index).ok_or(InvalidFloatOutputFormat::Syntax)?)
                .map_err(|_| InvalidFloatOutputFormat::Syntax)?;
        if index + 1 != format.len()
            || (precision == FloatPrecision::Explicit(0) && notation != FloatNotation::Fixed)
        {
            return Err(InvalidFloatOutputFormat::Syntax);
        }
        Ok(Self {
            notation,
            precision,
        })
    }
}

impl FloatOutputFormat {
    /// Stream the formatted float directly into `out`, returning `false` if
    /// formatting should fall back to `dtoastr`.
    #[doc(hidden)]
    pub fn render_into(self, value: f64, out: &mut Vec<u8>) -> bool {
        use std::io::Write as _;

        let precision = usize::from(self.precision.digits());
        match self.notation {
            FloatNotation::Scientific => {
                // Max length for f64 with precision <= 15: sign(1) + d(1) + dot(1)
                // + digits(15) + e-308(5) = 23 bytes.
                let mut tmp = [0u8; 64];
                let mut cursor = std::io::Cursor::new(&mut tmp[..]);
                if write!(cursor, "{value:.precision$e}").is_err() {
                    return false;
                }
                let len = cursor.position() as usize;
                let Ok(rendered) = std::str::from_utf8(&tmp[..len]) else {
                    return false;
                };
                write_normalized_float_exponent(rendered, out);
                true
            }
            FloatNotation::Fixed => write!(out, "{value:.precision$}").is_ok(),
            FloatNotation::General => {
                // GNU print.c:1259 uses sprintf. A constant C format preserves
                // significant digits, rounded exponent selection, subnormal
                // rounding and mantissa-only zero trimming exactly. Startup
                // fixes LC_NUMERIC to C, as does GNU (main.rs:5807).
                let mut buffer = [0u8; 64];
                // SAFETY: destination is writable for buffer.len() bytes;
                // constant format consumes precisely an int and a double.
                // snprintf bounds the output, including the terminating NUL.
                let len = unsafe {
                    libc::snprintf(
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                        c"%.*g".as_ptr(),
                        libc::c_int::from(self.precision.digits()),
                        value,
                    )
                };
                let Ok(len) = usize::try_from(len) else {
                    return false;
                };
                if len >= buffer.len() {
                    return false;
                }
                out.extend_from_slice(&buffer[..len]);
                true
            }
        }
    }
}

/// Read surfaces for the moved float-format oracle (peer #1005 field
/// remediation): every field is `pub(crate)` in every arm; the oracle reads
/// the parsed notation and precision through these getters.
#[cfg(any(test, feature = "test-support"))]
impl FloatOutputFormat {
    /// Copied parsed notation.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn notation_for_test(&self) -> FloatNotation {
        self.notation
    }

    /// Copied parsed precision.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn precision_for_test(&self) -> FloatPrecision {
        self.precision
    }
}

fn write_normalized_float_exponent(s: &str, out: &mut Vec<u8>) {
    use std::io::Write as _;

    let Some((mantissa, exponent)) = s.split_once('e') else {
        out.extend_from_slice(s.as_bytes());
        return;
    };

    let exp = exponent.parse::<i32>().unwrap_or(0);
    out.extend_from_slice(mantissa.as_bytes());
    if exp >= 0 {
        let _ = write!(out, "e+{exp:02}");
    } else {
        let _ = write!(out, "e-{abs:02}", abs = -exp);
    }
}

fn finish_float_output_format_bytes(out: &mut Vec<u8>, start: usize, precision: FloatPrecision) {
    if precision == FloatPrecision::Explicit(0) {
        return;
    }

    let bytes = &out[start..];
    let mut index = 0;
    while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'-') {
        index += 1;
    }

    if bytes.get(index) == Some(&b'.') && index + 1 == bytes.len() {
        out.push(b'0');
    } else if index == bytes.len() {
        out.extend_from_slice(b".0");
    }
}
