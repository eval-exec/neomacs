//! Zlib decompression support, matching GNU Emacs's decompress.c.
//!
//! Provides:
//! - `zlib-available-p`
//! - `zlib-decompress-region`

use flate2::{Crc, Decompress, FlushDecompress, Status};
use neovm_edit::emacs_core::edit_host::EditHost;
use neovm_edit::emacs_core::editfns::{
    buffer_read_only_active_in_state, read_buffer_region_bytes_in_manager,
    replace_buffer_emacs_byte_range_lisp_string,
};
use neovm_edit::emacs_core::position::LispRegionArgs;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, expect_args, expect_max_args, expect_min_args, signal};
use neovm_value::heap_types::LispString;
use neovm_value::value::*;

/// (zlib-available-p)
/// Return t if zlib decompression is available.
#[doc(hidden)]
pub fn builtin_zlib_available_p(args: &[Value]) -> EvalResult {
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
pub fn builtin_zlib_decompress_region<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_min_args("zlib-decompress-region", &args, 2)?;
    expect_max_args("zlib-decompress-region", &args, 3)?;
    let allow_partial = args.get(2).is_some_and(|v| v.is_truthy());

    // Edit phase: the region reads and the read-only probe share one
    // disjoint-borrow pair; no host call runs while `edit`/`vars` live.
    let (buffer_id, byte_range, compressed) = {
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

        let buffer_id = buf.id();
        let compressed = read_buffer_region_bytes_in_manager(buffers, buffer_id, byte_range)?;
        (buffer_id, byte_range, compressed)
    };

    // GNU `Fzlib_decompress_region` (`src/decompress.c:277-335`) uses
    // `inflateInit2(&stream, MAX_WBITS + 32)`, which auto-detects a single
    // gzip (RFC 1952) or zlib (RFC 1950) member and stops at the first
    // `Z_STREAM_END` (ignoring trailing bytes, including concatenated members).
    match inflate_auto_single_member(&compressed) {
        InflateOutcome::StreamEnd(data) => {
            let replacement = data.into_unibyte_string();
            // The modification callbacks may edit the buffer; the helper
            // replaces the range they leave, re-measured after them.
            replace_buffer_emacs_byte_range_lisp_string(host, buffer_id, byte_range, &replacement)?;
            Ok(Value::T)
        }
        InflateOutcome::Partial { output, unconsumed } if allow_partial => {
            let replacement = output.into_unibyte_string();
            // With ALLOW-PARTIAL, GNU always replaces the original region with
            // whatever bytes were decompressed (including empty output) and
            // returns `stream.avail_in`.
            replace_buffer_emacs_byte_range_lisp_string(host, buffer_id, byte_range, &replacement)?;
            Ok(Value::fixnum(unconsumed as i64))
        }
        InflateOutcome::Partial { .. } => {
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
    fn empty() -> Self {
        Self(Vec::new())
    }

    /// The only conversion: one byte in, one character out.
    fn into_unibyte_string(self) -> LispString {
        LispString::from_unibyte(self.0)
    }
}

/// Result of inflating a single gzip or zlib stream member.
enum InflateOutcome {
    /// Reached `Z_STREAM_END` for the first member (any trailing bytes are
    /// ignored, matching GNU `src/decompress.c`).
    StreamEnd(InflatedBytes),
    /// Stopped before `Z_STREAM_END` due to truncated input or invalid header/
    /// stream data. `unconsumed` mirrors zlib's remaining `stream.avail_in`.
    Partial {
        output: InflatedBytes,
        unconsumed: usize,
    },
}

/// Auto-detect gzip (RFC 1952) or zlib (RFC 1950) format and inflate a single
/// member, matching zlib `inflateInit2(&stream, MAX_WBITS + 32)`.
fn inflate_auto_single_member(compressed: &[u8]) -> InflateOutcome {
    // Empty or 1-byte input: zlib's `NEEDBITS(16)` consumes the available byte
    // into the bit buffer and returns `Z_BUF_ERROR` with `avail_in == 0`.
    if compressed.len() < 2 {
        return InflateOutcome::Partial {
            output: InflatedBytes::empty(),
            unconsumed: 0,
        };
    }

    if compressed[0] == 0x1f && compressed[1] == 0x8b {
        inflate_single_gzip(compressed)
    } else {
        inflate_single_zlib(compressed)
    }
}

/// Parse an RFC 1952 gzip header, returning the byte offset of the raw deflate
/// payload or an early [`InflateOutcome::Partial`] with zlib-matching
/// `unconsumed` count.
fn parse_gzip_header(compressed: &[u8]) -> Result<usize, InflateOutcome> {
    const GZIP_FHCRC: u8 = 0x02;
    const GZIP_FEXTRA: u8 = 0x04;
    const GZIP_FNAME: u8 = 0x08;
    const GZIP_FCOMMENT: u8 = 0x10;
    const GZIP_RESERVED: u8 = 0xe0;

    // Bytes 0..2 are already verified to be 0x1f, 0x8b.
    // Next zlib reads CM (byte 2) and FLG (byte 3) via `NEEDBITS(16)`.
    if compressed.len() < 4 {
        return Err(InflateOutcome::Partial {
            output: InflatedBytes::empty(),
            unconsumed: 0,
        });
    }
    let cm = compressed[2];
    let flg = compressed[3];
    if cm != 8 || (flg & GZIP_RESERVED) != 0 {
        return Err(InflateOutcome::Partial {
            output: InflatedBytes::empty(),
            unconsumed: compressed.len() - 4,
        });
    }

    // Bytes 4..10: MTIME (4), XFL (1), OS (1).
    if compressed.len() < 10 {
        return Err(InflateOutcome::Partial {
            output: InflatedBytes::empty(),
            unconsumed: 0,
        });
    }
    let mut pos = 10;

    // Optional FEXTRA: 2-byte little-endian XLEN followed by XLEN bytes.
    if (flg & GZIP_FEXTRA) != 0 {
        if compressed.len() < pos + 2 {
            return Err(InflateOutcome::Partial {
                output: InflatedBytes::empty(),
                unconsumed: 0,
            });
        }
        let xlen = u16::from_le_bytes([compressed[pos], compressed[pos + 1]]) as usize;
        pos += 2;
        if compressed.len() < pos + xlen {
            return Err(InflateOutcome::Partial {
                output: InflatedBytes::empty(),
                unconsumed: 0,
            });
        }
        pos += xlen;
    }

    // Optional FNAME: NUL-terminated string.
    if (flg & GZIP_FNAME) != 0 {
        let Some(rel_nul) = compressed[pos..].iter().position(|&b| b == 0) else {
            return Err(InflateOutcome::Partial {
                output: InflatedBytes::empty(),
                unconsumed: 0,
            });
        };
        pos += rel_nul + 1;
    }

    // Optional FCOMMENT: NUL-terminated string.
    if (flg & GZIP_FCOMMENT) != 0 {
        let Some(rel_nul) = compressed[pos..].iter().position(|&b| b == 0) else {
            return Err(InflateOutcome::Partial {
                output: InflatedBytes::empty(),
                unconsumed: 0,
            });
        };
        pos += rel_nul + 1;
    }

    // Optional FHCRC: low 16 bits of CRC32 of header bytes up to this point.
    if (flg & GZIP_FHCRC) != 0 {
        if compressed.len() < pos + 2 {
            return Err(InflateOutcome::Partial {
                output: InflatedBytes::empty(),
                unconsumed: 0,
            });
        }
        let expected_crc16 = u16::from_le_bytes([compressed[pos], compressed[pos + 1]]);
        let mut header_crc = Crc::new();
        header_crc.update(&compressed[..pos]);
        pos += 2;
        if (header_crc.sum() as u16) != expected_crc16 {
            return Err(InflateOutcome::Partial {
                output: InflatedBytes::empty(),
                unconsumed: compressed.len() - pos,
            });
        }
    }

    Ok(pos)
}

/// Inflate a single RFC 1952 gzip member, stopping at the end of its 8-byte
/// CRC32+ISIZE trailer and ignoring any trailing bytes (including concatenated
/// gzip members).
fn inflate_single_gzip(compressed: &[u8]) -> InflateOutcome {
    let payload_start = match parse_gzip_header(compressed) {
        Ok(offset) => offset,
        Err(partial) => return partial,
    };

    let payload = &compressed[payload_start..];
    let mut decoder = Decompress::new(false);
    let mut output = Vec::new();
    let mut crc = Crc::new();

    loop {
        let before_in = decoder.total_in() as usize;
        let before_out = output.len();
        output.reserve(16 * 1024);
        let status =
            decoder.decompress_vec(&payload[before_in..], &mut output, FlushDecompress::None);
        if output.len() > before_out {
            crc.update(&output[before_out..]);
        }

        match status {
            Ok(Status::StreamEnd) => {
                let trailer_start = payload_start + decoder.total_in() as usize;
                // zlib checks the 4-byte CRC32 before reading the 4-byte ISIZE:
                // - Fewer than 4 bytes available -> consumed into bit buffer (`avail_in == 0`).
                // - CRC32 mismatch -> stop immediately, leaving ISIZE and any trailing bytes
                //   unconsumed (`compressed.len() - (trailer_start + 4)`).
                let Some(crc_bytes) = compressed.get(trailer_start..trailer_start + 4) else {
                    return InflateOutcome::Partial {
                        output: InflatedBytes(output),
                        unconsumed: 0,
                    };
                };
                let expected_crc =
                    u32::from_le_bytes([crc_bytes[0], crc_bytes[1], crc_bytes[2], crc_bytes[3]]);
                if crc.sum() != expected_crc {
                    return InflateOutcome::Partial {
                        output: InflatedBytes(output),
                        unconsumed: compressed.len() - (trailer_start + 4),
                    };
                }
                // CRC32 matched; now read and check the 4-byte ISIZE.
                let Some(isize_bytes) = compressed.get(trailer_start + 4..trailer_start + 8) else {
                    return InflateOutcome::Partial {
                        output: InflatedBytes(output),
                        unconsumed: 0,
                    };
                };
                let expected_isize = u32::from_le_bytes([
                    isize_bytes[0],
                    isize_bytes[1],
                    isize_bytes[2],
                    isize_bytes[3],
                ]);
                if crc.amount() == expected_isize {
                    return InflateOutcome::StreamEnd(InflatedBytes(output));
                }
                return InflateOutcome::Partial {
                    output: InflatedBytes(output),
                    unconsumed: compressed.len() - (trailer_start + 8),
                };
            }
            Ok(Status::Ok) | Ok(Status::BufError) => {
                if decoder.total_in() as usize == before_in && output.len() == before_out {
                    let consumed = payload_start + decoder.total_in() as usize;
                    return InflateOutcome::Partial {
                        output: InflatedBytes(output),
                        unconsumed: compressed.len().saturating_sub(consumed),
                    };
                }
            }
            Err(_) => {
                let consumed = payload_start + decoder.total_in() as usize;
                return InflateOutcome::Partial {
                    output: InflatedBytes(output),
                    unconsumed: compressed.len().saturating_sub(consumed),
                };
            }
        }
    }
}

/// Inflate a single RFC 1950 zlib member, matching zlib's header consumption
/// on invalid/truncated headers and stopping at the first `Z_STREAM_END`.
fn inflate_single_zlib(compressed: &[u8]) -> InflateOutcome {
    let cmf = compressed[0];
    let flg = compressed[1];
    let cm = cmf & 0x0f;
    let cinfo = cmf >> 4;
    let header_check = u16::from_be_bytes([cmf, flg]);
    if cm != 8 || cinfo > 7 || !header_check.is_multiple_of(31) {
        // zlib `NEEDBITS(16)` consumed the 2-byte header before returning
        // `Z_DATA_ERROR`, leaving `compressed.len() - 2` unconsumed.
        return InflateOutcome::Partial {
            output: InflatedBytes::empty(),
            unconsumed: compressed.len() - 2,
        };
    }

    // Valid 2-byte zlib header with no deflate payload yet: all 2 bytes are
    // consumed by zlib's header parser, leaving `avail_in == 0`.
    if compressed.len() == 2 {
        return InflateOutcome::Partial {
            output: InflatedBytes::empty(),
            unconsumed: 0,
        };
    }

    let mut decoder = Decompress::new(true);
    let mut output = Vec::new();
    loop {
        let before_in = decoder.total_in() as usize;
        let before_out = output.len();
        output.reserve(16 * 1024);
        match decoder.decompress_vec(&compressed[before_in..], &mut output, FlushDecompress::None) {
            Ok(Status::StreamEnd) => {
                return InflateOutcome::StreamEnd(InflatedBytes(output));
            }
            Ok(Status::Ok) | Ok(Status::BufError) => {
                if decoder.total_in() as usize == before_in && output.len() == before_out {
                    let consumed = decoder.total_in() as usize;
                    return InflateOutcome::Partial {
                        output: InflatedBytes(output),
                        unconsumed: compressed.len().saturating_sub(consumed),
                    };
                }
            }
            Err(_) => {
                let consumed = decoder.total_in() as usize;
                return InflateOutcome::Partial {
                    output: InflatedBytes(output),
                    unconsumed: compressed.len().saturating_sub(consumed),
                };
            }
        }
    }
}
