//! Zlib decompression support, matching GNU Emacs's decompress.c.
//!
//! Provides:
//! - `zlib-available-p`
//! - `zlib-decompress-region`

use neovm_value::error::LispCondition;
use std::io::Read;

use flate2::{Decompress, FlushDecompress, Status};
use neovm_edit::emacs_core::edit_host::EditHost;
use neovm_edit::emacs_core::editfns::{
    buffer_read_only_active_in_state, read_buffer_region_bytes_in_manager,
    replace_buffer_emacs_byte_range_lisp_string,
};
use neovm_edit::emacs_core::position::LispRegionArgs;
use neovm_value::error::{EvalResult, expect_args, expect_max_args, expect_min_args, signal};
use neovm_value::heap_types::LispString;
use neovm_value::value::*;

/// (zlib-available-p)
/// Return t if zlib decompression is available.
#[doc(hidden)]
#[inline]
pub fn builtin_zlib_available_p(args: Vec<Value>) -> EvalResult {
    builtin_zlib_available_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_zlib_available_p_slice(args: &[Value]) -> EvalResult {
    expect_args("zlib-available-p", &args, 0)?;
    Ok(Value::T)
}

/// (zlib-decompress-region START END &optional ALLOW-PARTIAL)
///
/// Decompress gzip- or zlib-compressed region, replacing text in-place.
/// Must be called in a unibyte buffer.
/// Returns t on success, the number of unconsumed bytes on partial success
/// (when ALLOW-PARTIAL is non-nil), or nil on failure.
#[doc(hidden)]
#[inline]
pub fn builtin_zlib_decompress_region<H: EditHost>(host: &mut H, args: Vec<Value>) -> EvalResult {
    builtin_zlib_decompress_region_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_zlib_decompress_region_slice<H: EditHost>(
    host: &mut H,
    args: &[Value],
) -> EvalResult {
    expect_min_args("zlib-decompress-region", &args, 2)?;
    expect_max_args("zlib-decompress-region", &args, 3)?;
    let allow_partial = args.get(2).is_some_and(|v| v.is_truthy());

    // Edit phase: the region reads and the read-only probe share one
    // disjoint-borrow pair; no host call runs while `edit`/`vars` live.
    let (buffer_id, byte_range, from_byte, to_byte, compressed) = {
        let (edit, vars) = host.edit_and_vars();
        let buffers = &mut edit.buffers;

        let Some(buf) = buffers.current_buffer() else {
            return Ok(Value::NIL);
        };

        let region = LispRegionArgs::from_values(buffers, args[0], args[1])?;

        // GNU `Fzlib_decompress_region` calls `validate_region` before the
        // unibyte-buffer check.
        let byte_range = region.accessible_byte_range(buf)?;

        // Check unibyte — GNU signals error in multibyte buffers.
        if buf.get_multibyte() {
            return Err(signal(
                "error",
                vec![Value::string(
                    "This function can be called only in unibyte buffers",
                )],
            ));
        }

        // Check read-only.
        if buffer_read_only_active_in_state(vars, &[], buf) {
            return Err(signal(
                LispCondition::BufferReadOnly,
                vec![Value::make_buffer(buf.id())],
            ));
        }

        let from_byte = byte_range.start().get();
        let to_byte = byte_range.end().get();

        let buffer_id = buf.id();
        let compressed = read_buffer_region_bytes_in_manager(buffers, buffer_id, byte_range)?;
        (buffer_id, byte_range, from_byte, to_byte, compressed)
    };

    // Try gzip first (most common for Emacs .gz files), then fall back to zlib.
    // GNU uses inflateInit2 with MAX_WBITS + 32 which auto-detects format.
    let decompressed = decompress_auto(&compressed, allow_partial);

    match decompressed {
        Some((data, 0)) => {
            let replacement = data.into_unibyte_string();
            // The modification callbacks may edit the buffer; the helper
            // replaces the range they leave, re-measured after them.
            replace_buffer_emacs_byte_range_lisp_string(host, buffer_id, byte_range, &replacement)?;
            Ok(Value::T)
        }
        Some((data, remaining)) if allow_partial => {
            let replacement = data.into_unibyte_string();
            // The modification callbacks may edit the buffer; the helper
            // replaces the range they leave, re-measured after them.
            replace_buffer_emacs_byte_range_lisp_string(host, buffer_id, byte_range, &replacement)?;
            Ok(Value::fixnum(remaining as i64))
        }
        Some(_) => unreachable!("non-partial successful decompression handled above"),
        None if allow_partial => Ok(Value::fixnum((to_byte - from_byte) as i64)),
        None => {
            // Failure without allow-partial — leave region unchanged, return nil.
            Ok(Value::NIL)
        }
    }
}

/// What inflate produced: bytes, and only bytes.
///
/// `zlib-decompress-region` is defined only for unibyte buffers -- GNU errors
/// otherwise -- and inserts its output with `insert_from_gap (decompressed,
/// decompressed, 0, false)` (src/decompress.c:311), passing the SAME count as
/// both nchars and nbytes because, in its own words, "this is a unibyte
/// buffer, so character positions and bytes are the same".
///
/// The wrapper exists because the wrong reading is silent. Handing these bytes
/// to a constructor that counts characters as multibyte text collapses each
/// UTF-8 sequence to one character and then narrows it to one byte: U+03A9
/// arrives as the lone byte A9 and a four-byte emoji arrives as NUL, with no
/// error anywhere. Keeping the payload in a type whose only exit is
/// [`Self::into_unibyte_string`] means a future caller cannot reach for a
/// decoding constructor by accident.
struct InflatedBytes(Vec<u8>);

impl InflatedBytes {
    /// The only conversion: one byte in, one character out.
    fn into_unibyte_string(self) -> LispString {
        LispString::from_unibyte(self.0)
    }
}

/// Auto-detect compression format and decompress.
/// Tries gzip first (most common in Emacs), then raw zlib.
fn decompress_auto(compressed: &[u8], allow_partial: bool) -> Option<(InflatedBytes, usize)> {
    if let Some(result) = decompress_streaming_auto(compressed, allow_partial) {
        return Some(result);
    }
    // Gzip magic number: 0x1f 0x8b
    if compressed.len() >= 2
        && compressed[0] == 0x1f
        && compressed[1] == 0x8b
        && let Ok(data) = decompress_gzip(compressed)
    {
        return Some((InflatedBytes(data), 0));
    }
    // Try zlib format.
    decompress_zlib(compressed)
        .ok()
        .map(|data| (InflatedBytes(data), 0))
}

fn decompress_streaming_auto(
    compressed: &[u8],
    allow_partial: bool,
) -> Option<(InflatedBytes, usize)> {
    if compressed.len() >= 2 && compressed[0] == 0x1f && compressed[1] == 0x8b {
        return None;
    }
    let mut decoder = Decompress::new(true);
    let mut output = Vec::new();
    loop {
        let before_in = decoder.total_in();
        let before_out = decoder.total_out();
        output.reserve(16 * 1024);
        match decoder.decompress_vec(compressed, &mut output, FlushDecompress::None) {
            Ok(Status::StreamEnd) => {
                return Some((InflatedBytes(output), 0));
            }
            Ok(Status::Ok) | Ok(Status::BufError) => {
                if decoder.total_in() == before_in && decoder.total_out() == before_out {
                    if allow_partial && !output.is_empty() {
                        let remaining =
                            compressed.len().saturating_sub(decoder.total_in() as usize);
                        return Some((InflatedBytes(output), remaining));
                    }
                    return None;
                }
            }
            Err(_) => {
                if allow_partial && !output.is_empty() {
                    let remaining = compressed.len().saturating_sub(decoder.total_in() as usize);
                    return Some((InflatedBytes(output), remaining));
                }
                return None;
            }
        }
    }
}

fn decompress_gzip(compressed: &[u8]) -> Result<Vec<u8>, std::io::Error> {
    let mut decoder = flate2::read::MultiGzDecoder::new(compressed);
    let mut output = Vec::new();
    decoder.read_to_end(&mut output)?;
    Ok(output)
}

fn decompress_zlib(compressed: &[u8]) -> Result<Vec<u8>, std::io::Error> {
    let mut decoder = flate2::read::ZlibDecoder::new(compressed);
    let mut output = Vec::new();
    decoder.read_to_end(&mut output)?;
    Ok(output)
}
