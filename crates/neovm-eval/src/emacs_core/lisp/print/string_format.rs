//! Lisp string-literal formatting with the per-call print options.
//!
//! These are the print layer's `print_string` formatters (GNU `src/print.c`):
//! their escaping decisions come from [`PrintOptions`], which is per-call
//! evaluator/print state.  The option-free escaping helpers stay in the text
//! layer (`text/string_escape`), keeping the print options out of that crate.

use super::PrintOptions;
use neovm_edit::buffer::storage_string::{scan_storage_units_auto, storage_has_special_units};

fn push_unibyte_literal_byte(out: &mut Vec<u8>, byte: u8) {
    use neovm_value::emacs_char;
    match byte {
        b'"' => out.extend_from_slice(br#"\""#),
        b'\\' => out.extend_from_slice(br#"\\"#),
        // GNU `print_object' (print.c) prints a unibyte string's high byte as
        // `printchar (BYTE8_TO_CHAR (c))' when `print-escape-nonascii' is nil --
        // i.e. it emits the raw byte (in its byte8 internal encoding), not an
        // octal escape.  Octal escaping only happens when the print target is
        // multibyte (which sets `print-escape-nonascii'), handled by the caller.
        b if b >= 0x80 => {
            let mut buf = [0u8; emacs_char::MAX_MULTIBYTE_LENGTH];
            let n = emacs_char::char_string(emacs_char::byte8_to_char(b), &mut buf);
            out.extend_from_slice(&buf[..n]);
        }
        b => out.push(b),
    }
}

/// Like `push_octal_escape_contextual` but uses a `u32` Emacs character code
/// for the "next character" peek (avoids requiring Rust `char`).
pub(super) fn push_octal_escape_contextual_u32(
    out: &mut Vec<u8>,
    byte: u8,
    next_code: Option<u32>,
) {
    let need_three_digits =
        byte > 0o77 || next_code.is_some_and(|nc| nc < 0x80 && (b'0'..=b'7').contains(&(nc as u8)));
    let need_two_digits = byte > 0o7;

    out.push(b'\\');
    if need_three_digits {
        out.push(b'0' + ((byte >> 6) & 7));
        out.push(b'0' + ((byte >> 3) & 7));
        out.push(b'0' + (byte & 7));
    } else if need_two_digits {
        out.push(b'0' + ((byte >> 3) & 7));
        out.push(b'0' + (byte & 7));
    } else {
        out.push(b'0' + (byte & 7));
    }
}

/// Convert printed UTF-8/Emacs bytes to a `String` without copying when the
/// bytes are already valid UTF-8 (the overwhelmingly common case).
pub(super) fn bytes_into_lossy_string(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    }
}

/// Encoding mode governing how raw high bytes and non-ASCII sequences are
/// escaped while printing a Lisp string literal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StringEscapeMode {
    Multibyte,
    Unibyte,
}

#[inline]
fn ascii_byte_needs_escape(byte: u8, options: &PrintOptions) -> bool {
    byte == b'"'
        || byte == b'\\'
        || (options.print_escape_newlines && (byte == b'\n' || byte == 0x0c))
        || (options.print_escape_control_characters && (byte < 0x20 || byte == 0x7f))
}

#[inline]
fn peek_next_multibyte_code(rest: &[u8]) -> Option<u32> {
    if rest.is_empty() {
        None
    } else {
        let b0 = rest[0];
        if b0 < 0x80 {
            Some(u32::from(b0))
        } else {
            Some(neovm_value::emacs_char::string_char(rest).0.code())
        }
    }
}

/// Emit `\xNNNN` (at least 4 lowercase hex digits, up to 6 for Emacs's 22-bit
/// character domain) without heap allocation, matching `format!("\\x{:04x}", code)`.
#[inline]
fn push_hex_escape_4min(out: &mut Vec<u8>, code: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = [0u8; 10];
    let mut pos = buf.len();
    let mut value = code;
    let mut digits = 0usize;
    while value != 0 || digits < 4 {
        pos -= 1;
        buf[pos] = HEX[(value & 0xF) as usize];
        value >>= 4;
        digits += 1;
    }
    pos -= 2;
    buf[pos] = b'\\';
    buf[pos + 1] = b'x';
    out.extend_from_slice(&buf[pos..]);
}

/// Return the byte length of a canonical non-byte8 Emacs multibyte sequence at
/// the start of `bytes` whose `emacs_char::char_string(string_char(s).0)`
/// round-trips identically to `s`, or `None` for raw-byte overlong sequences
/// (`0xC0..=0xC1`), stray continuations, 5-byte sequences, or truncated/overlong
/// sequences that must go through `emacs_char::string_char`.
#[inline]
fn canonical_non_byte8_utf8_len(bytes: &[u8]) -> Option<usize> {
    let b0 = *bytes.first()?;
    match b0 {
        0xC2..=0xDF if bytes.len() >= 2 && (bytes[1] & 0xC0) == 0x80 => Some(2),
        0xE0 if bytes.len() >= 3
            && (0xA0..=0xBF).contains(&bytes[1])
            && (bytes[2] & 0xC0) == 0x80 =>
        {
            Some(3)
        }
        0xE1..=0xEF
            if bytes.len() >= 3 && (bytes[1] & 0xC0) == 0x80 && (bytes[2] & 0xC0) == 0x80 =>
        {
            Some(3)
        }
        0xF0 if bytes.len() >= 4
            && (0x90..=0xBF).contains(&bytes[1])
            && (bytes[2] & 0xC0) == 0x80
            && (bytes[3] & 0xC0) == 0x80 =>
        {
            Some(4)
        }
        0xF1..=0xF7
            if bytes.len() >= 4
                && (bytes[1] & 0xC0) == 0x80
                && (bytes[2] & 0xC0) == 0x80
                && (bytes[3] & 0xC0) == 0x80 =>
        {
            Some(4)
        }
        _ => None,
    }
}

/// Fast path for valid UTF-8 (including pure ASCII) payloads when only `"` and
/// `\` require escaping. Valid UTF-8 guarantees no raw `byte8` (`0xC0`/`0xC1`),
/// overlong, 5-byte `0xF8`, or surrogate sequences, and `"` / `\` never appear
/// as multi-byte UTF-8 continuation bytes.
#[inline]
fn write_utf8_quotes_and_backslashes(out: &mut Vec<u8>, data: &[u8]) {
    let mut pos = 0;
    while let Some(offset) = memchr::memchr2(b'"', b'\\', &data[pos..]) {
        let hit = pos + offset;
        if hit > pos {
            out.extend_from_slice(&data[pos..hit]);
        }
        out.push(b'\\');
        out.push(data[hit]);
        pos = hit + 1;
    }
    if pos < data.len() {
        out.extend_from_slice(&data[pos..]);
    }
}

/// Emit one escaped ASCII byte when `ascii_byte_needs_escape(b, options)` is true.
#[inline]
fn write_escaped_ascii_byte(
    out: &mut Vec<u8>,
    b: u8,
    next_code: Option<u32>,
    options: &PrintOptions,
) {
    if b == b'\n' && options.print_escape_newlines {
        out.extend_from_slice(b"\\n");
    } else if b == 0x0c && options.print_escape_newlines {
        out.extend_from_slice(b"\\f");
    } else if b == b'"' || b == b'\\' {
        out.push(b'\\');
        out.push(b);
    } else if options.print_escape_control_characters && (b < 0x20 || b == 0x7f) {
        push_octal_escape_contextual_u32(out, b, next_code);
    } else {
        out.push(b);
    }
}

#[inline]
fn write_multibyte_ascii_byte(
    out: &mut Vec<u8>,
    b: u8,
    rest: &[u8],
    need_nonhex: &mut bool,
    options: &PrintOptions,
) {
    if is_hex_digit(b) && *need_nonhex {
        out.extend_from_slice(b"\\ ");
        out.push(b);
        *need_nonhex = false;
        return;
    }
    *need_nonhex = false;
    let next_code = if options.print_escape_control_characters
        && (b < 0x20 || b == 0x7f)
        && !(options.print_escape_newlines && (b == b'\n' || b == 0x0c))
    {
        peek_next_multibyte_code(rest)
    } else {
        None
    };
    write_escaped_ascii_byte(out, b, next_code, options);
}

/// Stream Emacs-encoded bytes as a Lisp string literal directly into `out`.
///
/// This is the canonical string printer.  It accepts `&[u8]` in Emacs internal
/// encoding (UTF-8 superset with C0/C1 overlong sequences for raw bytes).
/// The `is_multibyte` flag controls whether raw-byte characters are printed
/// with octal escapes (multibyte) or as literal bytes (unibyte).
pub(crate) fn write_lisp_string_bytes_inner_emacs(
    out: &mut Vec<u8>,
    data: &[u8],
    is_multibyte: bool,
    options: &PrintOptions,
) {
    use neovm_value::emacs_char;

    out.reserve(data.len().saturating_add(2));
    out.push(b'"');

    // SIMD `memchr2` fast path when only `"` and `\` need escaping:
    // - For multibyte strings with `!print_escape_multibyte`, `str::from_utf8`
    //   (SIMD-validated) proves every non-ASCII sequence is canonical 2..4-byte
    //   UTF-8 (no raw `byte8` C0/C1, no 5-byte F8, no surrogates), so `memchr2`
    //   applies to all valid Unicode text (ASCII, Latin, CJK, emoji).
    // - For unibyte strings, high bytes 0x80..=0xFF require octal or byte8
    //   encoding, so only pure ASCII qualifies.
    let simd_fast_eligible = !options.print_escape_newlines
        && !options.print_escape_control_characters
        && if is_multibyte {
            !options.print_escape_multibyte && std::str::from_utf8(data).is_ok()
        } else {
            data.is_ascii()
        };
    if simd_fast_eligible {
        write_utf8_quotes_and_backslashes(out, data);
        out.push(b'"');
        return;
    }

    let mode = if is_multibyte {
        StringEscapeMode::Multibyte
    } else {
        StringEscapeMode::Unibyte
    };

    match mode {
        StringEscapeMode::Multibyte => {
            // Track whether we just emitted a hex escape.  If so, the next
            // character might be taken as part of the hex literal; GNU Emacs
            // inserts `\ ` (backslash-space) to disambiguate.
            let mut need_nonhex = false;
            let mut pos = 0;
            while pos < data.len() {
                if !need_nonhex {
                    let run_start = pos;
                    while pos < data.len() {
                        let b0 = data[pos];
                        if b0 < 0x80 {
                            if ascii_byte_needs_escape(b0, options) {
                                break;
                            }
                            pos += 1;
                        } else if !options.print_escape_multibyte
                            && let Some(utf8_len) = canonical_non_byte8_utf8_len(&data[pos..])
                        {
                            pos += utf8_len;
                        } else {
                            break;
                        }
                    }
                    if pos > run_start {
                        out.extend_from_slice(&data[run_start..pos]);
                    }
                    if pos >= data.len() {
                        break;
                    }
                }

                let b0 = data[pos];
                if b0 < 0x80 {
                    pos += 1;
                    write_multibyte_ascii_byte(out, b0, &data[pos..], &mut need_nonhex, options);
                    continue;
                }

                let (code, len) = emacs_char::string_char(&data[pos..]);
                pos += len;

                // Raw-byte character in multibyte string → octal escape
                if emacs_char::char_byte8_p(code.code()) {
                    let byte = emacs_char::char_to_byte8(code.code());
                    let next_code = peek_next_multibyte_code(&data[pos..]);
                    push_octal_escape_contextual_u32(out, byte, next_code);
                    need_nonhex = false;
                    continue;
                }

                // print-escape-multibyte: non-ASCII in multibyte strings → \xNNNN
                if options.print_escape_multibyte && code.code() > 0x7F {
                    push_hex_escape_4min(out, code.code());
                    need_nonhex = true;
                    continue;
                }

                // Overlong non-canonical sequence decoding to ASCII (0x00..=0x7F)
                if code.code() <= 0x7F {
                    write_multibyte_ascii_byte(
                        out,
                        code.code() as u8,
                        &data[pos..],
                        &mut need_nonhex,
                        options,
                    );
                    continue;
                }

                // Non-ASCII Emacs character (e.g. 5-byte extended char or
                // non-canonical sequence): emit in canonical Emacs encoding.
                let mut buf = [0u8; emacs_char::MAX_MULTIBYTE_LENGTH];
                let n = emacs_char::char_string(code.code(), &mut buf);
                out.extend_from_slice(&buf[..n]);
                need_nonhex = false;
            }
        }
        StringEscapeMode::Unibyte => {
            let mut pos = 0;
            while pos < data.len() {
                let run_start = pos;
                while pos < data.len() {
                    let byte = data[pos];
                    if byte < 0x80 && !ascii_byte_needs_escape(byte, options) {
                        pos += 1;
                    } else {
                        break;
                    }
                }
                if pos > run_start {
                    out.extend_from_slice(&data[run_start..pos]);
                }
                if pos >= data.len() {
                    break;
                }

                let byte = data[pos];
                let next_byte = data.get(pos + 1).copied();
                pos += 1;

                if byte >= 0x80 {
                    if options.print_escape_nonascii {
                        push_octal_escape_contextual_u32(out, byte, next_byte.map(u32::from));
                    } else {
                        push_unibyte_literal_byte(out, byte);
                    }
                    continue;
                }

                write_escaped_ascii_byte(out, byte, next_byte.map(u32::from), options);
            }
        }
    }

    out.push(b'"');
}

/// Format Emacs-encoded bytes as a Lisp string literal.
///
/// This is the canonical string printer.  It accepts `&[u8]` in Emacs internal
/// encoding (UTF-8 superset with C0/C1 overlong sequences for raw bytes).
/// The `is_multibyte` flag controls whether raw-byte characters are printed
/// with octal escapes (multibyte) or as literal bytes (unibyte).
pub(crate) fn format_lisp_string_bytes_inner_emacs(
    data: &[u8],
    is_multibyte: bool,
    options: &PrintOptions,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len().saturating_add(2));
    write_lisp_string_bytes_inner_emacs(&mut out, data, is_multibyte, options);
    out
}

/// Backward-compat wrapper: format a Rust `&str` (old sentinel-encoded strings).
/// This delegates to the new Emacs-byte-based formatter via a simple UTF-8 →
/// Emacs encoding pass (for pure Unicode text this is a no-op).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn format_lisp_string_bytes_inner(s: &str, options: &PrintOptions) -> Vec<u8> {
    if storage_has_special_units(s) {
        use neovm_value::emacs_char;

        let units = scan_storage_units_auto(s);
        let is_multibyte = units.iter().any(|unit| unit.code > 0xFF);
        let mut data = Vec::with_capacity(s.len());
        for unit in units {
            if !is_multibyte {
                data.push(unit.code as u8);
                continue;
            }

            let mut buf = [0u8; emacs_char::MAX_MULTIBYTE_LENGTH];
            let n = emacs_char::char_string(unit.code, &mut buf);
            data.extend_from_slice(&buf[..n]);
        }
        return format_lisp_string_bytes_inner_emacs(&data, is_multibyte, options);
    }

    format_lisp_string_bytes_inner_emacs(s.as_bytes(), true, options)
}

/// Stream a `LispString` as an Emacs Lisp string literal directly into `out`.
pub(crate) fn write_lisp_string_bytes_emacs(
    out: &mut Vec<u8>,
    ls: &neovm_value::heap_types::LispString,
    options: &PrintOptions,
) {
    write_lisp_string_bytes_inner_emacs(out, ls.as_bytes(), ls.is_multibyte(), options);
}

fn is_hex_digit(b: u8) -> bool {
    b.is_ascii_hexdigit()
}
