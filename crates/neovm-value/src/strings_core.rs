//! String-construction cores (GNU `fns.c` `substring` and `concat`).
//!
//! `substring_impl` and `concat_impl` are the probe-free cores of the two
//! hot string subrs, moved below the evaluator with the stage-3 split
//! (C12) so the buffer substrate (unique buffer names, mode-line suffix
//! concatenation) reaches them without the lisp layer. The subr wrappers
//! and their `perf_trace` probes stay in `builtins/strings.rs`; edit-layer
//! callers that bypass the wrappers run unprobed (a measurement-coverage
//! change, not a behavior change).
//!
//! The cores depend only on value-layer machinery: the position cache, the
//! text-property tables, `emacs_char` byte conversion, and the list-scan
//! length probe. `expect_int`/`expect_lisp_string` are local copies of the
//! builtins layer's argument extractors, keeping this module free of the
//! evaluator (the per-module copy is established practice: casefiddle,
//! chartable, network, and search each carry one).
//!
//! The unibyte/multibyte conversion subrs (`string-to-multibyte`,
//! `string-as-unibyte`, `string-as-multibyte`) also live here (C12): their
//! bodies are pure `Value` in / `Value` out over `emacs_char` byte
//! conversion, and `lisp/native/misc` re-exports them for its historical
//! callers while the buffer substrate calls them below the lisp layer.

use crate::emacs_char;
use crate::error::{EvalResult, Flow, LispCondition, expect_max_args, expect_min_args, signal};
use crate::list_scan::proper_list_length_or_signal;
use crate::value::positions::{CharLen, CharPos0, CharRange};
use crate::value::text_props::{
    PropertyPlistApplication, ShiftedTextPropertySource, TextPropertyTable,
};
use crate::value::{
    Value, ValueKind, VecLikeType, get_string_text_properties_table_for_value,
    set_string_text_properties_table_for_value,
};

/// Iterate Emacs character codes from a `LispString`.
///
/// For **multibyte** strings each character is decoded straight from the
/// Emacs-internal bytes via `string_char_unchecked`: standard UTF-8 code points
/// (including real Private-Use-Area glyphs such as nerd-font icons) and the
/// extended `0x3FFF00+byte` sequences for eight-bit raw bytes. There is no
/// in-Unicode "sentinel" remapping — that conflated real PUA characters with
/// raw bytes and corrupted them (issue #131). For **unibyte** strings each byte
/// maps to its value directly (0..255).
#[doc(hidden)]
pub fn lisp_string_char_codes(string: &crate::heap_types::LispString) -> Vec<u32> {
    let bytes = string.as_bytes();
    if !string.is_multibyte() {
        return bytes.iter().map(|&b| b as u32).collect();
    }
    let mut out = Vec::with_capacity(string.schars());
    let mut pos = 0;
    for _ in 0..string.schars() {
        let tail = bytes.get(pos..).unwrap_or_default();
        let (cp, len) = crate::heap_types::decode_declared_multibyte_char(tail);
        out.push(cp.code());
        pos += len;
    }
    out
}

/// Return the character code at character index `idx` in `string`, or
/// `None` if `idx` is out of range. Unlike `lisp_string_char_codes`, this
/// does not allocate a `Vec<u32>` — it walks bytes only as far as needed.
/// Mirrors the byte-level access pattern used by GNU's `Faref` on strings
/// (fns.c:3108-3123).
#[doc(hidden)]
pub fn lisp_string_char_at(string: &crate::heap_types::LispString, idx: usize) -> Option<u32> {
    let bytes = string.as_bytes();
    if !string.is_multibyte() {
        return bytes.get(idx).map(|&b| b as u32);
    }
    if idx >= string.schars() {
        return None;
    }
    // `LispString::char_to_byte_pos' answers an all-ASCII multibyte string
    // -- what `buffer-substring' returns for ASCII text -- in O(1).
    let byte_pos = string.char_to_byte_pos(idx);
    let tail = bytes.get(byte_pos..).unwrap_or_default();
    let (cp, _) = crate::heap_types::decode_declared_multibyte_char(tail);
    Some(cp.code())
}

/// Every Lisp-visible string built from a Rust `&str` (doc strings, parsed
/// file data, filenames, pdump payloads, printer output) goes through here:
/// the str carries no storage-String sentinels, so its bytes are already in
/// Emacs internal form and become the `LispString` directly. The legacy
/// storage-decode round-trip that this replaced has been retired (issue
/// #131); the storage codec now survives only inside the
/// buffer-text/runtime-reader layer (`storage_string_to_buffer_bytes`),
/// which is unrelated to the Lisp-string path.
#[doc(hidden)]
pub fn plain_str_to_lisp_string(text: &str, multibyte: bool) -> crate::heap_types::LispString {
    if multibyte {
        crate::heap_types::LispString::from_emacs_bytes(text.as_bytes().to_vec())
    } else {
        crate::heap_types::LispString::from_unibyte(text.as_bytes().to_vec())
    }
}

/// Extract an integer, signaling wrong-type-argument if not.
fn expect_int(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        )),
    }
}

/// Extract a Lisp string payload, signaling wrong-type-argument if not.
/// The returned borrow is tied to the argument slice, which roots the
/// string for the whole subr call.
fn expect_lisp_string(value: &Value) -> Result<&crate::heap_types::LispString, Flow> {
    value.as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )
    })
}

#[doc(hidden)]
pub fn string_char_range(start: usize, end: usize) -> CharRange {
    CharRange::from_start_len(
        CharPos0::new(start),
        CharLen::new(end.saturating_sub(start)),
    )
}

#[doc(hidden)]
pub fn substring_impl(name: &'static str, args: &[Value], preserve_props: bool) -> EvalResult {
    expect_min_args(name, args, 1)?;
    expect_max_args(name, args, 3)?;
    match args[0].kind() {
        ValueKind::String => {
            // Borrowed, not cloned: the slice below only reads it, and the
            // source string (`args[0]') outlives the call.
            let src_props = if preserve_props {
                crate::value::borrow_string_text_properties_table_for_value(args[0])
            } else {
                None
            };
            let src = args[0].as_lisp_string().unwrap();
            let (result, sliced_props) = (|| {
                let src_bytes = src.as_bytes();
                let normalize_index =
                    |value: &Value, default: i64, len: i64| -> Result<i64, Flow> {
                        let raw = if value.is_nil() {
                            default
                        } else {
                            expect_int(value)?
                        };
                        let idx = if raw < 0 { len + raw } else { raw };
                        if idx < 0 || idx > len {
                            return Err(signal(
                                LispCondition::ArgsOutOfRange,
                                vec![args[0], args[1], args.get(2).cloned().unwrap_or(Value::NIL)],
                            ));
                        }
                        Ok(idx)
                    };

                // Unibyte strings count storage bytes as characters, even when
                // the underlying bytes are not valid UTF-8.
                if src_props.is_none() && !src.is_multibyte() {
                    let len = src_bytes.len() as i64;
                    let from = if args.len() > 1 {
                        normalize_index(&args[1], 0, len)?
                    } else {
                        0
                    } as usize;
                    let to = if args.len() > 2 {
                        normalize_index(&args[2], len, len)?
                    } else {
                        len
                    } as usize;
                    if from > to {
                        return Err(signal(
                            LispCondition::ArgsOutOfRange,
                            vec![
                                args[0],
                                args.get(1).cloned().unwrap_or(Value::fixnum(0)),
                                args.get(2).cloned().unwrap_or(Value::NIL),
                            ],
                        ));
                    }
                    let result = if preserve_props {
                        src.slice(from, to).expect("validated ascii slice")
                    } else {
                        src.slice_no_properties(from, to)
                            .expect("validated ascii slice")
                    };
                    return Ok::<_, Flow>((result, None));
                }

                let len = src.schars() as i64;
                let from = if args.len() > 1 {
                    normalize_index(&args[1], 0, len)?
                } else {
                    0
                } as usize;

                let to = if args.len() > 2 {
                    normalize_index(&args[2], len, len)?
                } else {
                    len
                } as usize;

                if from > to {
                    return Err(signal(
                        LispCondition::ArgsOutOfRange,
                        vec![
                            args[0],
                            args.get(1).cloned().unwrap_or(Value::fixnum(0)),
                            args.get(2).cloned().unwrap_or(Value::NIL),
                        ],
                    ));
                }
                let (byte_from, byte_to) = if src.is_multibyte() {
                    // Through the position cache: `split-string' and friends
                    // take pieces left to right.
                    let supplied = src.character_count_kind()
                        == crate::heap_types::StringCharacterCountKind::Supplied;
                    // GNU fns.c:1601-1604: these physical endpoint proofs
                    // bypass the cache, whose logical anchors may differ.
                    let bf = if supplied && from == 0 {
                        0
                    } else {
                        crate::string_pos_cache::string_char_to_byte(args[0], src, from)
                    };
                    let bt = if supplied && to == src.schars() {
                        src.sbytes()
                    } else {
                        crate::string_pos_cache::string_char_to_byte(args[0], src, to)
                    };
                    (bf, bt)
                } else {
                    (from, to)
                };
                if byte_to > src_bytes.len() || byte_from > byte_to {
                    return Err(signal(
                        LispCondition::ArgsOutOfRange,
                        vec![
                            args[0],
                            args.get(1).cloned().unwrap_or(Value::fixnum(0)),
                            args.get(2).cloned().unwrap_or(Value::NIL),
                        ],
                    ));
                }
                let result = if preserve_props {
                    src.slice_with_char_bounds(byte_from, byte_to, from, to)
                        .expect("validated storage substring bounds")
                } else {
                    src.slice_no_properties_with_char_bounds(byte_from, byte_to, from, to)
                        .expect("validated storage substring bounds")
                };
                let sliced_props = if let Some(src_table) = src_props {
                    let sliced = src_table
                        .slice_copy_text_properties_char_range(string_char_range(from, to));
                    (!sliced.is_empty()).then_some(sliced)
                } else {
                    None
                };
                Ok::<_, Flow>((result, sliced_props))
            })()?;
            let new_val = Value::heap_string(result);

            // Preserve text properties from source string
            if preserve_props
                && new_val.is_string()
                && let Some(sliced) = sliced_props
            {
                set_string_text_properties_table_for_value(new_val, sliced);
            }

            Ok(new_val)
        }
        ValueKind::Veclike(VecLikeType::Vector) if name == "substring" => {
            let items = args[0].as_vector_data().unwrap().clone();
            let len = items.len() as i64;
            let normalize_index = |value: &Value, default: i64| -> Result<i64, Flow> {
                let raw = if value.is_nil() {
                    default
                } else {
                    expect_int(value)?
                };
                let idx = if raw < 0 { len + raw } else { raw };
                if idx < 0 || idx > len {
                    return Err(signal(
                        LispCondition::ArgsOutOfRange,
                        vec![args[0], args[1], args.get(2).cloned().unwrap_or(Value::NIL)],
                    ));
                }
                Ok(idx)
            };
            let from = if args.len() > 1 {
                normalize_index(&args[1], 0)?
            } else {
                0
            } as usize;
            let to = if args.len() > 2 {
                normalize_index(&args[2], len)?
            } else {
                len
            } as usize;
            if from > to {
                return Err(signal(
                    LispCondition::ArgsOutOfRange,
                    vec![
                        args[0],
                        args.get(1).cloned().unwrap_or(Value::fixnum(0)),
                        args.get(2).cloned().unwrap_or(Value::NIL),
                    ],
                ));
            }
            Ok(Value::vector(items[from..to].to_vec()))
        }
        _ => {
            if name == "substring" {
                Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("arrayp"), args[0]],
                ))
            } else {
                let _ = expect_lisp_string(&args[0])?;
                unreachable!("expect_lisp_string either returns a string or signals")
            }
        }
    }
}

fn concatenated_string_text_properties(
    string_sources: &[(Value, usize)],
) -> Option<TextPropertyTable> {
    let sources = string_sources
        .iter()
        .filter_map(|(source, offset)| {
            get_string_text_properties_table_for_value(*source)
                .map(|table| ShiftedTextPropertySource::new(table, CharLen::new(*offset)))
        })
        .collect::<Vec<_>>();
    (!sources.is_empty()).then(|| {
        TextPropertyTable::from_shifted_sources(sources, PropertyPlistApplication::AddProperties)
    })
}

fn concat_character_makes_multibyte(value: Value) -> Result<bool, Flow> {
    let Some(c) = value.as_fixnum().filter(|c| (0..=0x3FFFFF).contains(c)) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), value],
        ));
    };
    Ok(c >= 0x80 && !emacs_char::char_byte8_p(c as u32))
}

fn concat_arg_makes_multibyte(value: Value) -> Result<bool, Flow> {
    match value.kind() {
        ValueKind::String => Ok(value
            .as_lisp_string()
            .is_some_and(|string| string.is_multibyte())),
        ValueKind::Veclike(VecLikeType::Vector) => {
            let mut multibyte = false;
            if let Some(items) = value.as_vector_data() {
                for item in items.iter() {
                    multibyte |= concat_character_makes_multibyte(item)?;
                }
            }
            Ok(multibyte)
        }
        ValueKind::Cons => {
            // GNU fns.c:885 validates this list's complete spine
            // before inspecting its characters. Invalid earlier
            // arguments still take precedence over later cycles.
            proper_list_length_or_signal(value)?;
            let mut multibyte = false;
            let mut cursor = value;
            while cursor.is_cons() {
                multibyte |= concat_character_makes_multibyte(cursor.cons_car())?;
                cursor = cursor.cons_cdr();
            }
            Ok(multibyte)
        }
        ValueKind::Nil => Ok(false),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("sequencep"), value],
        )),
    }
}

fn append_lisp_string_bytes(
    result: &mut Vec<u8>,
    string: &crate::heap_types::LispString,
    dest_multibyte: bool,
) {
    if dest_multibyte && !string.is_multibyte() {
        result.extend_from_slice(&emacs_char::str_to_multibyte(string.as_bytes()));
    } else {
        result.extend_from_slice(string.as_bytes());
    }
}

fn push_concat_int(result: &mut Vec<u8>, n: i64, dest_multibyte: bool) -> Result<(), Flow> {
    if !(0..=0x3FFFFF).contains(&n) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), Value::fixnum(n)],
        ));
    }

    let cp = n as u32;
    if dest_multibyte {
        let mut buf = [0u8; emacs_char::MAX_MULTIBYTE_LENGTH];
        let len = emacs_char::char_string(cp, &mut buf);
        result.extend_from_slice(&buf[..len]);
    } else if let Some(byte) = emacs_char::char_to_byte_safe(cp) {
        result.push(byte);
    } else {
        let mut buf = [0u8; emacs_char::MAX_MULTIBYTE_LENGTH];
        let len = emacs_char::char_string(cp, &mut buf);
        result.extend_from_slice(&buf[..len]);
    }
    Ok(())
}

fn push_concat_element(
    result: &mut Vec<u8>,
    value: &Value,
    dest_multibyte: bool,
) -> Result<usize, Flow> {
    match value.kind() {
        ValueKind::Fixnum(c) => {
            push_concat_int(result, c, dest_multibyte)?;
            Ok(1)
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), *value],
        )),
    }
}

// GNU fns.c:853,903,934 retains SCHARS separately from copied bytes.
fn supplied_concat_count(
    chars: usize,
) -> Result<crate::heap_types::GnuDeclaredCharacterCount, Flow> {
    if chars > crate::tagged::value::TaggedValue::MOST_POSITIVE_FIXNUM as usize {
        return Err(concat_count_overflow());
    }
    crate::heap_types::GnuDeclaredCharacterCount::try_from(chars as i128).map_err(|error| {
        match error {
            crate::heap_types::GnuDeclaredCharacterCountError::Negative
            | crate::heap_types::GnuDeclaredCharacterCountError::TooLarge => {
                concat_count_overflow()
            }
        }
    })
}
fn concat_count_overflow() -> Flow {
    signal(
        LispCondition::Error,
        vec![Value::string(
            "Memory exhausted--use M-x save-some-buffers then exit and restart Emacs",
        )],
    )
}
fn checked_concat_chars(total: usize, more: usize) -> Result<usize, Flow> {
    let sum = total.checked_add(more).ok_or_else(concat_count_overflow)?;
    if sum > crate::tagged::value::TaggedValue::MOST_POSITIVE_FIXNUM as usize {
        return Err(concat_count_overflow());
    }
    Ok(sum)
}
fn concat_multibyte_result(
    bytes: Vec<u8>,
    chars: usize,
    kind: crate::heap_types::StringCharacterCountKind,
) -> Result<crate::heap_types::LispString, Flow> {
    Ok(match kind {
        crate::heap_types::StringCharacterCountKind::Computed => {
            crate::heap_types::LispString::from_emacs_bytes_with_chars(bytes, chars)
        }
        crate::heap_types::StringCharacterCountKind::Supplied => {
            crate::heap_types::LispString::from_emacs_bytes_with_declared_chars(
                bytes,
                supplied_concat_count(chars)?,
            )
        }
    })
}

/// `concat`'s core, probe-free: the body of the subr wrapper's
/// `perf_trace` closure, with its helper functions hoisted to module
/// level. `#[inline]` keeps the probe frame flat across the crate
/// boundary.
#[doc(hidden)]
#[inline]
pub fn concat_impl(args: &[Value]) -> EvalResult {
    if args.iter().all(|arg| arg.is_string()) {
        let dest_multibyte = args.iter().any(|arg| {
            arg.as_lisp_string()
                .is_some_and(|string| string.is_multibyte())
        });
        let mut combined = Vec::new();
        let mut string_sources: Vec<(Value, usize)> = Vec::new();
        let mut result_chars = 0usize;
        let mut count_kind = crate::heap_types::StringCharacterCountKind::Computed;
        for arg in args {
            if let Some(string) = arg.as_lisp_string() {
                string_sources.push((*arg, result_chars));
                result_chars = checked_concat_chars(result_chars, string.schars())?;
                if string.character_count_kind()
                    == crate::heap_types::StringCharacterCountKind::Supplied
                {
                    count_kind = crate::heap_types::StringCharacterCountKind::Supplied;
                }
                append_lisp_string_bytes(&mut combined, string, dest_multibyte);
            }
        }

        let new_val = Value::heap_string(if dest_multibyte {
            concat_multibyte_result(combined, result_chars, count_kind)?
        } else {
            crate::heap_types::LispString::from_unibyte(combined)
        });

        if let Some(combined_table) = concatenated_string_text_properties(&string_sources) {
            set_string_text_properties_table_for_value(new_val, combined_table);
        }
        return Ok(new_val);
    }

    let mut dest_multibyte = false;
    for arg in args {
        dest_multibyte |= concat_arg_makes_multibyte(*arg)?;
    }

    let preallocated_len = args.iter().fold(0usize, |acc, arg| match arg.kind() {
        ValueKind::String => acc + arg.as_lisp_string().map(|ls| ls.sbytes()).unwrap_or(0),
        _ => acc,
    });
    let mut result: Vec<u8> = Vec::with_capacity(preallocated_len);
    let mut result_chars = 0usize;
    let mut count_kind = crate::heap_types::StringCharacterCountKind::Computed;
    // Track string sources with their character offsets for property preservation.
    let mut string_sources: Vec<(Value, usize)> = Vec::new();

    for arg in args {
        match arg.kind() {
            ValueKind::String => {
                let offset = result_chars;
                if let Some(ls) = arg.as_lisp_string() {
                    append_lisp_string_bytes(&mut result, ls, dest_multibyte);
                    result_chars = checked_concat_chars(result_chars, ls.schars())?;
                    if ls.character_count_kind()
                        == crate::heap_types::StringCharacterCountKind::Supplied
                    {
                        count_kind = crate::heap_types::StringCharacterCountKind::Supplied;
                    }
                }
                string_sources.push((*arg, offset));
            }
            ValueKind::Nil => {}
            ValueKind::Cons => {
                let mut cursor = *arg;
                loop {
                    match cursor.kind() {
                        ValueKind::Nil => break,
                        ValueKind::Cons => {
                            let pair_car = cursor.cons_car();
                            let pair_cdr = cursor.cons_cdr();
                            result_chars = checked_concat_chars(
                                result_chars,
                                push_concat_element(&mut result, &pair_car, dest_multibyte)?,
                            )?;
                            cursor = pair_cdr;
                        }
                        _tail => {
                            return Err(signal(
                                LispCondition::WrongTypeArgument,
                                vec![Value::symbol("listp"), cursor],
                            ));
                        }
                    }
                }
            }
            ValueKind::Veclike(VecLikeType::Vector) => {
                let items = arg.as_vector_data().unwrap().clone();
                for item in items.iter() {
                    result_chars = checked_concat_chars(
                        result_chars,
                        push_concat_element(&mut result, item, dest_multibyte)?,
                    )?;
                }
            }
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("sequencep"), *arg],
                ));
            }
        }
    }

    let new_val = Value::heap_string(if dest_multibyte {
        concat_multibyte_result(result, result_chars, count_kind)?
    } else {
        crate::heap_types::LispString::from_unibyte(result)
    });

    // Preserve text properties from string sources
    if new_val.is_string()
        && let Some(combined_table) = concatenated_string_text_properties(&string_sources)
    {
        set_string_text_properties_table_for_value(new_val, combined_table);
    }

    Ok(new_val)
}

// ---------------------------------------------------------------------------
// Unibyte/multibyte conversion subrs (C12, moved from lisp/native/misc)
// ---------------------------------------------------------------------------

/// Convert unibyte LispString bytes to multibyte Emacs encoding.
fn convert_unibyte_to_multibyte_bytes(src: &[u8]) -> Vec<u8> {
    emacs_char::str_to_multibyte(src)
}

/// Reinterpret unibyte bytes as an Emacs multibyte sequence.
///
/// Valid non-eight-bit sequences are preserved. Each byte of a rejected
/// sequence, including a `C0`/`C1` raw-byte pair, becomes an eight-bit
/// character (`str_as_multibyte`, GNU `character.c:586`).
fn reinterpret_unibyte_as_multibyte_bytes(src: &[u8]) -> Vec<u8> {
    emacs_char::str_as_multibyte(src)
}

/// `(string-to-multibyte STRING)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_string_to_multibyte(value: Value) -> EvalResult {
    let ls = value.as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), value],
        )
    })?;
    if ls.is_multibyte() {
        return Ok(value);
    }
    let out = convert_unibyte_to_multibyte_bytes(ls.as_bytes());
    Ok(Value::heap_string(
        crate::heap_types::LispString::from_emacs_bytes(out),
    ))
}

/// `(string-as-unibyte STRING)` -- reinterpret as unibyte byte sequence.
#[doc(hidden)]
pub fn builtin_string_as_unibyte(value: Value) -> EvalResult {
    let ls = value.as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), value],
        )
    })?;
    if !ls.is_multibyte() {
        return Ok(value);
    }
    // Reinterpret: raw-byte chars become their byte value, other chars keep
    // their UTF-8 encoding as raw bytes.
    let src = ls.as_bytes();
    let mut bytes = Vec::with_capacity(src.len());
    let mut pos = 0;
    while pos < src.len() {
        let (cp, len) = emacs_char::string_char(&src[pos..]);
        if emacs_char::char_byte8_p(cp.code()) {
            bytes.push(emacs_char::char_to_byte8(cp.code()));
        } else {
            // Keep the raw encoding bytes
            bytes.extend_from_slice(&src[pos..pos + len]);
        }
        pos += len;
    }
    Ok(Value::heap_string(
        crate::heap_types::LispString::from_unibyte(bytes),
    ))
}

/// `(string-as-multibyte STRING)` -- reinterpret unibyte storage as multibyte.
#[doc(hidden)]
pub fn builtin_string_as_multibyte(value: Value) -> EvalResult {
    let ls = value.as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), value],
        )
    })?;
    if ls.is_multibyte() {
        return Ok(value);
    }
    let out = reinterpret_unibyte_as_multibyte_bytes(ls.as_bytes());
    Ok(Value::heap_string(
        crate::heap_types::LispString::from_emacs_bytes(out),
    ))
}

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// Base64 codec (stage-3b T2: moved verbatim from the lisp fns layer; the
// Value-flavored multibyte wrappers stay in core and call down)
// ---------------------------------------------------------------------------

/// Standard Base64 alphabet (RFC 4648 §4).
pub const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// URL-safe Base64 alphabet (RFC 4648 §5).
pub const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Build a GNU-style decode table.
///
/// GNU `base64_char_to_value` uses:
/// - `-1` for always-ignored whitespace,
/// - `0` for invalid input and `=`,
/// - `1..=64` for represented values plus one.
pub fn build_decode_table(alphabet: &[u8; 64]) -> [i8; 256] {
    let mut table = [0i8; 256];
    for b in [b'\t', b'\n', 0x0c, b'\r', b' '] {
        table[b as usize] = -1;
    }
    for (i, &ch) in alphabet.iter().enumerate() {
        table[ch as usize] = i as i8 + 1;
    }
    table
}

/// MIME line length used by GNU's base64 line-breaking (fns.c).
const MIME_LINE_LENGTH: usize = 76;

pub fn base64_encode(input: &[u8], alphabet: &[u8; 64], pad: bool, line_break: bool) -> String {
    assert!(
        alphabet.iter().all(|byte| byte.is_ascii()),
        "base64 alphabet must be ASCII so the encoded text is UTF-8"
    );
    let mut out = Vec::with_capacity(input.len().div_ceil(3) * 4 + input.len() / 57);
    // Mirror GNU `base64_encode_1` (fns.c): wrap a line every
    // MIME_LINE_LENGTH/4 base64 groups, inserting '\n' *between* lines only.
    // `counter` counts the groups emitted on the current line; the separator
    // is emitted before a group when the previous line is full, so a final
    // full line never gets a trailing newline.
    let mut counter = 0usize;

    let chunks = input.chunks(3);
    for chunk in chunks {
        if line_break {
            if counter < MIME_LINE_LENGTH / 4 {
                counter += 1;
            } else {
                out.push(b'\n');
                counter = 1;
            }
        }

        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(alphabet[((triple >> 18) & 0x3F) as usize]);
        out.push(alphabet[((triple >> 12) & 0x3F) as usize]);

        if chunk.len() > 1 {
            out.push(alphabet[((triple >> 6) & 0x3F) as usize]);
        } else if pad {
            out.push(b'=');
        }

        if chunk.len() > 2 {
            out.push(alphabet[(triple & 0x3F) as usize]);
        } else if pad {
            out.push(b'=');
        }
    }

    // Safety: the alphabet assertion rejected every non-ASCII byte, and the
    // only other bytes pushed are '\n' and '='.
    unsafe { String::from_utf8_unchecked(out) }
}

fn base64_next_non_ignorable(input: &[u8], pos: &mut usize, table: &[i8; 256]) -> Option<u8> {
    while *pos < input.len() {
        let byte = input[*pos];
        *pos += 1;
        if table[byte as usize] < 0 {
            continue;
        }
        return Some(byte);
    }
    None
}

fn base64_next_value(
    input: &[u8],
    pos: &mut usize,
    table: &[i8; 256],
    ignore_invalid: bool,
) -> Option<(u8, i8)> {
    while *pos < input.len() {
        let byte = input[*pos];
        *pos += 1;
        let value = table[byte as usize];
        if value < 0 || (value == 0 && ignore_invalid) {
            continue;
        }
        return Some((byte, value));
    }
    None
}

pub fn base64_decode_bytes(
    input: &[u8],
    table: &[i8; 256],
    base64url: bool,
    ignore_invalid: bool,
) -> Result<Vec<u8>, ()> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut pos = 0usize;

    loop {
        let Some((_c1, v1)) = base64_next_value(input, &mut pos, table, ignore_invalid) else {
            return Ok(out);
        };
        if v1 == 0 {
            return Err(());
        }
        let mut value = ((v1 - 1) as u32) << 18;

        let Some((_c2, v2)) = base64_next_value(input, &mut pos, table, ignore_invalid) else {
            return Err(());
        };
        if v2 == 0 {
            return Err(());
        }
        value |= ((v2 - 1) as u32) << 12;
        out.push(((value >> 16) & 0xff) as u8);

        let Some((c3, v3)) = base64_next_value(input, &mut pos, table, ignore_invalid) else {
            if !base64url && !ignore_invalid {
                return Err(());
            }
            return Ok(out);
        };
        if c3 == b'=' {
            let Some(c4) = base64_next_non_ignorable(input, &mut pos, table) else {
                return Err(());
            };
            if c4 != b'=' {
                return Err(());
            }
            continue;
        }
        if v3 == 0 {
            return Err(());
        }
        value |= ((v3 - 1) as u32) << 6;
        out.push(((value >> 8) & 0xff) as u8);

        let Some((c4, v4)) = base64_next_value(input, &mut pos, table, ignore_invalid) else {
            if !base64url && !ignore_invalid {
                return Err(());
            }
            return Ok(out);
        };
        if c4 == b'=' {
            continue;
        }
        if v4 == 0 {
            return Err(());
        }
        value |= (v4 - 1) as u32;
        out.push((value & 0xff) as u8);
    }
}

pub fn base64_decode(
    input: &[u8],
    table: &[i8; 256],
    base64url: bool,
    ignore_invalid: bool,
) -> Result<Vec<u8>, ()> {
    base64_decode_bytes(input, table, base64url, ignore_invalid)
}

/// Standard-alphabet Base64 with no padding and no line breaks — used by the
/// UTF-7 codec (RFC 2152 modified Base64).
pub fn base64_standard_encode_unpadded(input: &[u8]) -> String {
    base64_encode(input, B64_STD, false, false)
}

/// Decode standard-alphabet Base64 (the caller re-pads to a multiple of 4),
/// returning the bytes or `None` on malformed input. Used by the UTF-7 codec.
pub fn base64_standard_decode(input: &[u8]) -> Option<Vec<u8>> {
    let table = build_decode_table(B64_STD);
    base64_decode(input, &table, false, false).ok()
}

// Float formatting (stage-3b T2: moved verbatim from the print layer;
// GNU float_to_string semantics, f64 -> String, value-pure)
// ---------------------------------------------------------------------------

/// Fixed-capacity stack ASCII buffer for zero-allocation float formatting.
struct StackAsciiBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackAsciiBuf<N> {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.len = 0;
    }

    #[inline]
    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    #[inline]
    fn as_str(&self) -> &str {
        // SAFETY: all writes come from `&str` via `fmt::Write::write_str`.
        unsafe { std::str::from_utf8_unchecked(&self.buf[..self.len]) }
    }
}

impl<const N: usize> std::fmt::Write for StackAsciiBuf<N> {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let next = self.len.checked_add(bytes.len()).ok_or(std::fmt::Error)?;
        if next > N {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..next].copy_from_slice(bytes);
        self.len = next;
        Ok(())
    }
}

/// Stream a float in GNU Emacs `dtoastr` / `float_to_string` syntax directly
/// into `out` without intermediate heap allocations.
pub fn write_format_float(f: f64, out: &mut Vec<u8>) {
    use std::fmt::Write as _;

    const NAN_QUIET_BIT: u64 = 1u64 << 51;
    const NAN_PAYLOAD_MASK: u64 = (1u64 << 51) - 1;

    if f.is_nan() {
        let bits = f.to_bits();
        let frac = bits & ((1u64 << 52) - 1);
        if (frac & NAN_QUIET_BIT) != 0 {
            let payload = frac & NAN_PAYLOAD_MASK;
            let mut buf = StackAsciiBuf::<32>::new();
            if f.is_sign_negative() {
                let _ = write!(buf, "-{payload}.0e+NaN");
            } else {
                let _ = write!(buf, "{payload}.0e+NaN");
            }
            out.extend_from_slice(buf.as_bytes());
            return;
        }
        out.extend_from_slice(if f.is_sign_negative() {
            b"-0.0e+NaN"
        } else {
            b"0.0e+NaN"
        });
        return;
    }
    if f.is_infinite() {
        out.extend_from_slice(if f > 0.0 { b"1.0e+INF" } else { b"-1.0e+INF" });
        return;
    }
    write_format_float_dtoastr(f, out);
}

pub fn format_float(f: f64) -> String {
    let mut out = Vec::with_capacity(24);
    write_format_float(f, &mut out);
    // SAFETY: `write_format_float` only emits ASCII digits, sign, `.`, `e`, `+`, `-`, `INF`, `NaN`.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Format a finite float matching GNU Emacs's `dtoastr` / `float_to_string`:
/// use `%g`-style formatting with the minimum precision (starting from DBL_DIG=15)
/// that round-trips through strtod, then ensure a decimal point or exponent is present.
fn write_format_float_dtoastr(f: f64, out: &mut Vec<u8>) {
    use std::fmt::Write as _;

    let abs_f = f.abs();
    let start_prec = if abs_f != 0.0 && abs_f < f64::MIN_POSITIVE {
        1
    } else {
        15 // DBL_DIG
    };
    let mut sci = StackAsciiBuf::<64>::new();
    for prec in start_prec..=20 {
        // %g: uses %e if exponent < -4 or >= precision, otherwise %f.
        // %g also trims trailing zeros.
        sci.clear();
        let _ = write!(sci, "{:.prec$e}", f, prec = prec - 1);
        // Parse back and check round-trip
        if let Ok(parsed) = sci.as_str().parse::<f64>()
            && parsed.to_bits() == f.to_bits()
        {
            write_rust_sci_to_emacs_g(f, sci.as_str(), prec, out);
            return;
        }
    }
    // Fallback: maximum precision
    sci.clear();
    let _ = write!(sci, "{:.20e}", f);
    write_rust_sci_to_emacs_g(f, sci.as_str(), 21, out);
}

/// Convert Rust scientific notation string to GNU Emacs %g-style output
/// directly into `out`.
/// %g rules: use fixed notation unless exponent >= precision or exponent < -4.
/// %g trims trailing zeros (but keeps at least one digit after decimal point
/// for Emacs's post-processing).
fn write_rust_sci_to_emacs_g(f: f64, sci: &str, prec: usize, out: &mut Vec<u8>) {
    use std::fmt::Write as _;

    // Parse the exponent from Rust's scientific notation (e.g., "3.14e2")
    let (mantissa_str, exp_str) = sci.split_once('e').unwrap_or((sci, "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);

    let start = out.len();
    // %g uses fixed notation when -4 <= exp < prec
    if exp >= -4 && exp < prec as i32 {
        // Fixed notation: digits_after_dot = prec - exp - 1 (<= 24 for prec <= 21, exp >= -4)
        let digits_after_dot = (prec as i32 - exp - 1).max(0) as usize;
        let mut fixed = StackAsciiBuf::<64>::new();
        let _ = write!(fixed, "{:.digits$}", f, digits = digits_after_dot);
        let trimmed = trim_trailing_zeros_g_slice(fixed.as_str());
        out.extend_from_slice(trimmed.as_bytes());
    } else {
        // Scientific notation with Emacs-style exponent formatting
        let trimmed = trim_trailing_zeros_g_slice(mantissa_str);
        out.extend_from_slice(trimmed.as_bytes());
        let mut exp_buf = StackAsciiBuf::<16>::new();
        if exp >= 0 {
            let _ = write!(exp_buf, "e+{exp:02}");
        } else {
            let _ = write!(exp_buf, "e-{:02}", -exp);
        }
        out.extend_from_slice(exp_buf.as_bytes());
    }

    // Emacs post-processing: ensure decimal point or exponent is present
    let slice = &out[start..];
    let has_dot_or_exp = slice.iter().any(|&b| b == b'.' || b == b'e' || b == b'E');
    if !has_dot_or_exp {
        out.extend_from_slice(b".0");
    } else if slice.last() == Some(&b'.') {
        out.push(b'0');
    }
}

/// Trim trailing zeros after decimal point (%g style) without allocating.
/// "3.1400" -> "3.14", "3.0000" -> "3", "100" -> "100"
#[inline]
fn trim_trailing_zeros_g_slice(s: &str) -> &str {
    if !s.as_bytes().contains(&b'.') {
        return s;
    }
    s.trim_end_matches('0').trim_end_matches('.')
}

#[cfg(test)]
#[path = "strings_core/tests/base64_alphabet.rs"]
mod base64_alphabet;
