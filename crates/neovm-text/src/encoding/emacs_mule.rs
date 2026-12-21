//! Mule decoding over the original physical conversion source.
//!
//! GNU coding.c:2302-2543 resets the active charset for every charbuf call.
//! Its integer workspace counts characters and charset packets, not source
//! bytes or raw/literal segments. Composition status carries plain pending
//! tokens across conversion chunks; translation carryover remains separate.

use super::{DecodedSource, DosEolLookahead, SourceConsumed};
use crate::emacs_core::charset::{
    charset_by_emacs_mule_id, charset_canonical_name, charset_decode_char_physical,
    emacs_mule_leading_code_bytes,
};
use neovm_value::emacs_char::{
    MAX_MULTIBYTE_LENGTH, char_byte8_head_p, char_string, char_to_byte8, string_char,
    unibyte_to_char,
};
use neovm_value::intern::{SymId, intern};
use neovm_value::value::{StringTextPropertyRun, Value};

mod composition;
pub(super) use composition::State;
pub(super) use composition::{TranslationDestination, decode_translated};

const MAX_WORKSPACE_UNITS: usize = 0x4000;
const MAX_ANNOTATION_HEADER_UNITS: usize = 5;
const WORKSPACE_RESERVE_UNITS: usize = 3 * MAX_ANNOTATION_HEADER_UNITS + 1;
const CHARSET_PACKET_UNITS: usize = 4;

/// A single GNU conversion region, before byte8 collapse or segment splitting.
#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    ExternalBytes(&'a [u8]),
    InternalMultibyte(&'a [u8]),
}

impl<'a> Source<'a> {
    pub(super) fn physical_bytes(self) -> &'a [u8] {
        match self {
            Self::ExternalBytes(bytes) | Self::InternalMultibyte(bytes) => bytes,
        }
    }
}

#[derive(Clone, Copy)]
enum InputChar {
    Byte(u8),
    Literal(u32),
}

struct Cursor<'a> {
    source: Source<'a>,
    pos: usize,
}

impl Cursor<'_> {
    fn next(&mut self) -> Option<InputChar> {
        match self.source {
            Source::ExternalBytes(_) => self.next_for::<false>(),
            Source::InternalMultibyte(_) => self.next_for::<true>(),
        }
    }

    /// The scalar loop fixes this mode once for the whole original source.
    /// Composition readers can still dispatch through `next` after handoff.
    #[inline]
    fn next_for<const INTERNAL: bool>(&mut self) -> Option<InputChar> {
        let bytes = self.source.physical_bytes();
        let byte = *bytes.get(self.pos)?;
        if !INTERNAL || byte < 0x80 {
            self.pos += 1;
            return Some(InputChar::Byte(byte));
        }
        let (ch, width) = string_char(&bytes[self.pos..]);
        self.pos += width;
        Some(if char_byte8_head_p(byte) {
            InputChar::Byte(char_to_byte8(ch.code()))
        } else {
            InputChar::Literal(ch.code())
        })
    }

    fn byte_for<const INTERNAL: bool>(&mut self) -> Result<u8, ParseError> {
        match self.next_for::<INTERNAL>() {
            Some(InputChar::Byte(byte)) => Ok(byte),
            Some(InputChar::Literal(_)) => Err(ParseError::Invalid),
            None => Err(ParseError::Incomplete),
        }
    }
}

enum ParseError {
    Invalid,
    Incomplete,
}

/// GNU's emacs_mule_char helper rereads from src_base, including after a DOS
/// peek. A literal at this helper's start uses charset table slot zero;
/// a literal in a position-byte slot instead invalidates the leading byte.
fn parse_character<const INTERNAL: bool>(
    cursor: &mut Cursor<'_>,
    eight_bit: SymId,
) -> Result<(u32, Option<SymId>), ParseError> {
    let first = cursor
        .next_for::<INTERNAL>()
        .ok_or(ParseError::Incomplete)?;
    let byte = match first {
        InputChar::Literal(code) => {
            return Ok((
                code,
                charset_by_emacs_mule_id(0).map(|(charset, _)| charset),
            ));
        }
        InputChar::Byte(byte) => byte,
    };
    if byte >= 0xA0 {
        return Err(ParseError::Invalid);
    }
    // GNU charset definitions update emacs_mule_bytes, even for former
    // private prefixes or default-one control bytes (charset.c:1181-1185).
    let width = emacs_mule_leading_code_bytes(byte);
    let (id, dimension) = match width {
        1 if byte < 0x80 => return Ok((u32::from(byte), None)),
        1 => {
            return charset_decode_char_physical(eight_bit, i64::from(byte))
                .and_then(|code| u32::try_from(code).ok())
                .map(|code| (code, Some(eight_bit)))
                .ok_or(ParseError::Invalid);
        }
        2 => (i64::from(byte), 1),
        3 if matches!(byte, 0x9A | 0x9B) => {
            let id = cursor.byte_for::<INTERNAL>()?;
            if id < 0xA0 {
                return Err(ParseError::Invalid);
            }
            (i64::from(id), 1)
        }
        3 => (i64::from(byte), 2),
        4 => (i64::from(cursor.byte_for::<INTERNAL>()?), 2),
        _ => return Err(ParseError::Invalid),
    };
    let (charset, _) = charset_by_emacs_mule_id(id).ok_or(ParseError::Invalid)?;
    let mut code = 0i64;
    for _ in 0..dimension {
        let position = cursor.byte_for::<INTERNAL>()?;
        if position < 0xA0 {
            return Err(ParseError::Invalid);
        }
        code = (code << 8) | i64::from(position & 0x7F);
    }
    charset_decode_char_physical(charset, code)
        .and_then(|ch| u32::try_from(ch).ok())
        .map(|ch| (ch, Some(charset)))
        .ok_or(ParseError::Invalid)
}

struct Output {
    bytes: Vec<u8>,
    runs: Vec<StringTextPropertyRun>,
    chars: usize,
    active: Option<(SymId, usize)>,
    last_published: Option<SymId>,
    ascii: SymId,
    used: usize,
    encoded: [u8; MAX_MULTIBYTE_LENGTH],
}

impl Output {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            runs: Vec::new(),
            chars: 0,
            active: None,
            last_published: None,
            ascii: intern("ascii"),
            used: 0,
            encoded: [0; MAX_MULTIBYTE_LENGTH],
        }
    }

    fn close_charset(&mut self) {
        if let Some((charset, start)) = self.active.take() {
            let canonical = charset_canonical_name(charset);
            if let Some(last) = self.runs.last_mut()
                && last.end == start
                && self.last_published == Some(canonical)
            {
                last.end = self.chars;
            } else {
                self.runs.push(StringTextPropertyRun {
                    start,
                    end: self.chars,
                    plist: Value::list(vec![
                        Value::symbol("charset"),
                        Value::from_sym_id(canonical),
                    ]),
                });
                self.last_published = Some(canonical);
            }
        }
    }

    fn append(&mut self, code: u32) {
        append_code(&mut self.bytes, &mut self.encoded, code);
        self.chars += 1;
        self.used += 1;
    }

    fn normal(&mut self, code: u32, charset: Option<SymId>) {
        let charset = charset.filter(|&charset| charset != self.ascii);
        if self.active.map(|(charset, _)| charset) != charset {
            if self.active.is_some() {
                self.close_charset();
                self.used += CHARSET_PACKET_UNITS;
            }
            self.active = charset.map(|charset| (charset, self.chars));
        }
        self.append(code);
    }

    fn refill(&mut self) {
        // This final packet uses the reserved workspace, not the next call's
        // usable budget. Every new call begins with charset_ascii.
        self.close_charset();
        self.used = 0;
    }
}

fn append_code(out: &mut Vec<u8>, encoded: &mut [u8; MAX_MULTIBYTE_LENGTH], code: u32) {
    if code < 0x80 {
        out.push(code as u8);
    } else {
        let width = char_string(code, encoded);
        out.extend_from_slice(&encoded[..width]);
    }
}

/// A nonnegative GNU byte_after_cr and its original character start, so a
/// refill can preserve complete expanded byte8 storage.
struct Peek {
    byte: u8,
    start: usize,
}

/// An idle scalar decode has already read a top-level composition starter.
/// Keep the original whole source and current charbuf accounting together.
/// `iteration_start` precedes a directly read starter but follows one returned
/// by DOS lookahead; recovery must restore that exact checkpoint.
struct MarkerPrefix<'a> {
    cursor: Cursor<'a>,
    output: Output,
    iteration_start: usize,
}

enum PlainResult<'a> {
    Completed(DecodedSource, Tail<'a>),
    Marker(MarkerPrefix<'a>),
}

pub(super) fn decode<'a>(
    source: Source<'a>,
    eol: DosEolLookahead,
    last_block: bool,
    state: &mut State,
) -> (DecodedSource, Tail<'a>) {
    // Ordinary input stays on the scalar loop. Only an actual top-level raw
    // starter transfers its decoded prefix into the composition parser.
    if state.is_idle() {
        let plain = match source {
            Source::ExternalBytes(bytes) => decode_plain::<false>(bytes, eol),
            Source::InternalMultibyte(bytes) => decode_plain::<true>(bytes, eol),
        };
        match plain {
            PlainResult::Completed(decoded, tail) => (decoded, tail),
            PlainResult::Marker(prefix) => {
                composition::decode_after_prefix(prefix, eol, last_block, state)
            }
        }
    } else {
        composition::decode(source, eol, last_block, state)
    }
}

// Keep the measured scalar function boundary: fat-LTO inlining into the
// stateful dispatcher enlarges the loop frame and its per-character code.
#[inline(never)]
fn decode_plain<const INTERNAL: bool>(bytes: &[u8], eol: DosEolLookahead) -> PlainResult<'_> {
    // Both the reader mode and the Source retained by a marker/Tail are fixed
    // here. No runtime source-kind test belongs in the scalar character loop.
    let source = if INTERNAL {
        Source::InternalMultibyte(bytes)
    } else {
        Source::ExternalBytes(bytes)
    };
    // ALLOC_CONVERSION_WORK_AREA reserves three maximum annotation headers
    // and one extra character within its fixed-size integer work area.
    let budget = source
        .physical_bytes()
        .len()
        .min(MAX_WORKSPACE_UNITS - WORKSPACE_RESERVE_UNITS);
    let mut cursor = Cursor { source, pos: 0 };
    let mut output = Output::new(source.physical_bytes().len());
    let eight_bit = intern("eight-bit");
    let mut peek: Option<Peek> = None;

    while cursor.pos < source.physical_bytes().len() || peek.is_some() {
        if output.used >= budget {
            if let Some(buffered) = peek.take() {
                // GNU uses src_base-- here, which can land inside expanded
                // byte8 storage. Preserve the whole peek character instead.
                cursor.pos = buffered.start;
            }
            output.refill();
            continue;
        }
        let start = cursor.pos;
        let next = if let Some(buffered) = peek.take() {
            Some(InputChar::Byte(buffered.byte))
        } else {
            cursor.next_for::<INTERNAL>()
        };
        let Some(next) = next else { break };
        match next {
            InputChar::Literal(code) => output.append(code),
            InputChar::Byte(byte) if byte < 0x80 => {
                if byte == b'\r' && eol == DosEolLookahead::Required {
                    let peek_start = cursor.pos;
                    match cursor.next_for::<INTERNAL>() {
                        Some(InputChar::Byte(byte)) => {
                            peek = Some(Peek {
                                byte,
                                start: peek_start,
                            });
                        }
                        Some(InputChar::Literal(_)) => {
                            // ONE_MORE_BYTE returns a negative character;
                            // GNU's byte_after_cr>=0 branch does not reuse it.
                        }
                        None => {
                            cursor.pos = start;
                            break;
                        }
                    }
                }
                output.normal(u32::from(byte), None);
            }
            InputChar::Byte(0x80) => {
                // The byte was read once, including when it came from a saved
                // DOS peek. Do not close charset metadata or replay the prefix.
                return PlainResult::Marker(MarkerPrefix {
                    cursor,
                    output,
                    iteration_start: start,
                });
            }
            InputChar::Byte(_) => {
                // GNU calls emacs_mule_char at src_base. For a high DOS peek,
                // src_base is AFTER the saved byte, so that byte is discarded.
                cursor.pos = start;
                match parse_character::<INTERNAL>(&mut cursor, eight_bit) {
                    Ok((code, charset)) => output.normal(code, charset),
                    Err(ParseError::Incomplete) => {
                        cursor.pos = start;
                        break;
                    }
                    Err(ParseError::Invalid) => {
                        cursor.pos = start;
                        match cursor.next_for::<INTERNAL>() {
                            Some(InputChar::Byte(byte)) => output.append(unibyte_to_char(byte)),
                            Some(InputChar::Literal(code)) => output.append(code),
                            None => break,
                        }
                    }
                }
            }
        }
    }
    output.close_charset();
    let remaining = match source {
        Source::ExternalBytes(bytes) => Source::ExternalBytes(&bytes[cursor.pos..]),
        Source::InternalMultibyte(bytes) => Source::InternalMultibyte(&bytes[cursor.pos..]),
    };
    PlainResult::Completed(
        DecodedSource {
            bytes: output.bytes,
            runs: output.runs,
            consumed: SourceConsumed(cursor.pos),
        },
        Tail { remaining },
    )
}

/// The original source remainder captured by decoding. Its private field keeps
/// callers from pairing a source with a consumed offset from another decode.
pub(super) struct Tail<'a> {
    remaining: Source<'a>,
}

impl Tail<'_> {
    /// Flush a final incomplete prefix outside its completed charset annotation.
    /// GNU recognizes expanded byte8 characters but emits other tail bytes raw.
    /// Consuming the tail also prevents flushing the same remainder twice.
    pub(super) fn flush_into(self, out: &mut Vec<u8>) {
        let bytes = self.remaining.physical_bytes();
        let mut pos = 0;
        let mut encoded = [0; MAX_MULTIBYTE_LENGTH];
        while pos < bytes.len() {
            let code = if matches!(self.remaining, Source::InternalMultibyte(_))
                && char_byte8_head_p(bytes[pos])
                && pos + 1 < bytes.len()
            {
                let (ch, width) = string_char(&bytes[pos..]);
                pos += width;
                ch.code()
            } else {
                let byte = bytes[pos];
                pos += 1;
                unibyte_to_char(byte)
            };
            append_code(out, &mut encoded, code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_once(source: Source<'_>, eol: DosEolLookahead) -> (DecodedSource, Tail<'_>) {
        decode(source, eol, true, &mut State::default())
    }

    fn init() {
        crate::test_utils::init_test_tracing();
        crate::emacs_core::charset::reset_charset_registry();
        // Latin is a Lisp charset, not one of GNU's five C definitions.
        // Install the mule-conf.el:118 shape used by these scalar fixtures.
        let mut args = vec![Value::NIL; 17];
        args[0] = Value::symbol("latin-iso8859-1");
        args[1] = Value::fixnum(1);
        args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
        args[5] = Value::fixnum(65);
        args[7] = Value::fixnum(129);
        args[11] = Value::fixnum(160);
        crate::emacs_core::charset::builtin_define_charset_internal(&args).unwrap();
    }

    fn internal(codes: &[u32]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoded = [0; MAX_MULTIBYTE_LENGTH];
        for &code in codes {
            append_code(&mut bytes, &mut encoded, code);
        }
        bytes
    }

    fn codes(bytes: &[u8]) -> Vec<u32> {
        let mut result = Vec::new();
        let mut pos = 0;
        while pos < bytes.len() {
            let (ch, width) = string_char(&bytes[pos..]);
            result.push(ch.code());
            pos += width;
        }
        result
    }

    fn ranges(decoded: &DecodedSource) -> Vec<(usize, usize, SymId)> {
        decoded
            .runs
            .iter()
            .map(|run| {
                (
                    run.start,
                    run.end,
                    run.plist.cons_cdr().cons_car().as_bare_symbol_id().unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn physical_byte8_width_changes_the_short_workspace_boundary() {
        init();
        let raw = [0x81, 0xE9, 0x9E, 0xFF];
        let expanded = internal(&raw.map(unibyte_to_char));
        let (short, _) = decode_once(Source::ExternalBytes(&raw), DosEolLookahead::NotRequired);
        let (wide, _) = decode_once(
            Source::InternalMultibyte(&expanded),
            DosEolLookahead::NotRequired,
        );
        assert_eq!(codes(&short.bytes), vec![233, 0x3FFF9E, 0x3FFFFF]);
        assert_eq!(short.bytes, wide.bytes);
        assert_eq!(
            ranges(&short),
            vec![
                (0, 1, intern("latin-iso8859-1")),
                (1, 2, intern("eight-bit"))
            ]
        );
        assert_eq!(
            ranges(&wide),
            vec![
                (0, 1, intern("latin-iso8859-1")),
                (1, 3, intern("eight-bit"))
            ]
        );
        assert_eq!(short.consumed.bytes(), 4);
        assert_eq!(wide.consumed.bytes(), 8);
    }

    #[test]
    fn raw_and_literal_characters_keep_the_run_but_ascii_closes_it() {
        init();
        let bytes = internal(&[
            unibyte_to_char(0x81),
            unibyte_to_char(0xE9),
            0x2603,
            unibyte_to_char(0xFF),
            u32::from(b'A'),
            unibyte_to_char(0xFF),
        ]);
        let (decoded, _) = decode_once(
            Source::InternalMultibyte(&bytes),
            DosEolLookahead::NotRequired,
        );
        assert_eq!(
            codes(&decoded.bytes),
            vec![233, 0x2603, 0x3FFFFF, 65, 0x3FFFFF]
        );
        assert_eq!(ranges(&decoded), vec![(0, 3, intern("latin-iso8859-1"))]);
    }

    #[test]
    fn incomplete_internal_tail_flushes_one_byte8_character_once() {
        init();
        let bytes = internal(&[unibyte_to_char(0x81)]);
        let source = Source::InternalMultibyte(&bytes);
        let (mut decoded, tail) = decode_once(source, DosEolLookahead::NotRequired);
        assert_eq!(decoded.consumed.bytes(), 0);
        assert!(decoded.bytes.is_empty());
        assert!(decoded.runs.is_empty());
        tail.flush_into(&mut decoded.bytes);
        assert_eq!(codes(&decoded.bytes), vec![0x3FFF81]);
        assert_eq!(decoded.bytes.len(), 2);
    }

    #[test]
    fn invalid_position_is_reexamined_as_ascii_after_the_raw_lead() {
        init();
        let bytes = [0x81, 0xE9, 0x81, b'A', 0xFF];
        let (decoded, _) = decode_once(Source::ExternalBytes(&bytes), DosEolLookahead::NotRequired);
        assert_eq!(codes(&decoded.bytes), vec![233, 0x3FFF81, 65, 0x3FFFFF]);
        assert_eq!(ranges(&decoded), vec![(0, 2, intern("latin-iso8859-1"))]);
    }

    #[test]
    fn refill_stops_raw_inheritance_at_the_gnu_workspace_limit() {
        init();
        let mut bytes = vec![0x81, 0xE9];
        bytes.extend(std::iter::repeat_n(0xFF, 40000));
        let (decoded, _) = decode_once(Source::ExternalBytes(&bytes), DosEolLookahead::NotRequired);
        assert_eq!(codes(&decoded.bytes).len(), 40001);
        assert_eq!(
            ranges(&decoded),
            vec![(0, 16368, intern("latin-iso8859-1"))]
        );
    }

    #[test]
    fn dos_high_peek_is_not_reused_as_the_parser_header() {
        init();
        for (bytes, expected) in [
            (&b"\r\xffZ"[..], vec![13, 90]),
            (&b"\r\x81\xe9Z"[..], vec![13, 0x3FFFE9, 90]),
        ] {
            let (decoded, _) = decode_once(Source::ExternalBytes(bytes), DosEolLookahead::Required);
            assert_eq!(codes(&decoded.bytes), expected);
            assert_eq!(decoded.consumed.bytes(), bytes.len());
        }
    }

    #[test]
    fn dos_literal_lookahead_is_consumed_without_being_buffered() {
        init();
        let bytes = internal(&[13, 233, 90]);
        let (decoded, _) =
            decode_once(Source::InternalMultibyte(&bytes), DosEolLookahead::Required);
        assert_eq!(codes(&decoded.bytes), vec![13, 90]);
        assert_eq!(decoded.consumed.bytes(), bytes.len());
    }

    #[test]
    fn dos_refill_preserves_the_whole_expanded_byte8_peek() {
        init();
        let mut bytes = vec![b'A'; 16367];
        bytes.push(b'\r');
        bytes.extend(internal(&[unibyte_to_char(0xFF), 90]));
        let (decoded, _) =
            decode_once(Source::InternalMultibyte(&bytes), DosEolLookahead::Required);
        let chars = codes(&decoded.bytes);
        assert_eq!(chars.len(), 16370);
        assert_eq!(&chars[16367..], &[13, 0x3FFFFF, 90]);
        assert_eq!(decoded.consumed.bytes(), bytes.len());
    }

    #[test]
    fn empty_source_terminates_without_an_annotation() {
        init();
        let (decoded, _) = decode_once(Source::ExternalBytes(&[]), DosEolLookahead::NotRequired);
        assert!(decoded.bytes.is_empty());
        assert!(decoded.runs.is_empty());
        assert_eq!(decoded.consumed.bytes(), 0);
    }
}
