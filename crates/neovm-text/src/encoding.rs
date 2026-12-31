//! Character encoding, multibyte support, and character utilities.
//!
//! Neomacs uses UTF-8 internally.  This module provides Emacs-compatible
//! character classification, width calculation, and encoding conversion
//! APIs.
//!
//! | Knob | Default | Behavior |
//! |---|---|---|
//! | `NEOVM_EMACS_MULE_PREPARED` | off | Prepare emacs-mule encoder candidates once per conversion, honoring charset priority. |

mod emacs_mule;
mod mule_destination;

use crate::emacs_core::coding::codec_view::{
    BootstrapCodecRecipe, CodecBom, CodecEndian, RegisteredCodingView, SingleByteCodec,
};

use crate::emacs_core::coding::read_detection::{adjusted_coding_name, runtime_coding_eol};
use crate::emacs_core::coding::{EolType, Iso2022Spec};
use crate::emacs_core::text_host::TextHost;
use neovm_value::error::LispCondition;
use neovm_value::error::{expect_args, expect_args_range, expect_min_args};
use neovm_value::intern::{SymId, intern, resolve_sym};
/// Resolve a runtime coding-system spelling to its canonical symbol value.
/// Coding-system names reach Lisp through the member publication in the
/// coding manager (record_coding_system_name / lisp_visible_names); these
/// argument and result conversions resolve those same ids and never create
/// a fresh Lisp-visible name.
fn coding_symbol_value(name: &str) -> Value {
    Value::from_sym_id(intern(name))
}

use std::collections::HashMap;
// encoding.rs: sentinel imports removed; using emacs_char + LispString directly
use encoding_rs::{BIG5, GBK};
use neovm_edit::buffer::{CharLen, EmacsBytePos, EmacsByteRange, LispCharPos1, TextPositionAnchor};
use neovm_edit::emacs_core::display_metrics::display_glyph_character;
pub use neovm_value::emacs_char::char_width;
use neovm_value::emacs_char::{GNU_DEFAULT_WIDE_RANGES, ZERO_WIDTH_RANGES};
use neovm_value::value::{StringTextPropertyRun, Value, ValueKind};

const MAX_CHAR_CODE: i64 = 0x3F_FFFF;
const RAW_BYTE_SENTINEL_BASE: u32 = 0xE000;
const RAW_BYTE_SENTINEL_MIN: u32 = 0xE080;
const RAW_BYTE_SENTINEL_MAX: u32 = 0xE0FF;
const UNIBYTE_BYTE_SENTINEL_MIN: u32 = 0xE300;
const UNIBYTE_BYTE_SENTINEL_BASE: u32 = 0xE300;
const UNIBYTE_BYTE_SENTINEL_MAX: u32 = 0xE3FF;

// ---------------------------------------------------------------------------
// Character classification
// ---------------------------------------------------------------------------

fn char_width_for_code_without_display_table(code: i64) -> usize {
    if let Ok(cp) = u32::try_from(code)
        && neovm_value::emacs_char::char_byte8_p(cp)
    {
        return 4;
    }
    if code > 0x10_FFFF {
        return 1;
    }
    char::from_u32(code as u32).map(char_width).unwrap_or(1)
}

fn display_table_replacement_width(disp: Value) -> Option<usize> {
    let items = disp.as_vector_data()?;
    Some(
        items
            .iter()
            .filter_map(display_glyph_character)
            .map(|character| char_width_for_code_without_display_table(i64::from(character.code())))
            .sum(),
    )
}

pub(crate) fn active_display_table<H: TextHost>(ctx: &H) -> Option<Value> {
    if let Some(table) = ctx
        .buffers()
        .current_buffer()
        .and_then(|buffer| buffer.buffer_local_value("buffer-display-table"))
        .filter(crate::emacs_core::chartable::is_char_table)
    {
        return Some(table);
    }
    ctx.eval_symbol_by_id(neovm_value::intern::intern("standard-display-table"))
        .ok()
        .filter(crate::emacs_core::chartable::is_char_table)
}

pub(crate) fn char_width_for_code_with_display_table(
    code: i64,
    display_table: Option<Value>,
) -> usize {
    let default_width = char_width_for_code_without_display_table(code);
    let Some(table) = display_table else {
        return default_width;
    };
    crate::emacs_core::chartable::ct_lookup(&table, code)
        .ok()
        .and_then(display_table_replacement_width)
        .unwrap_or(default_width)
}

/// Character display settings borrowed from one mutator's current context.
///
/// This view is local to one builtin invocation, never cached or shared between
/// mutators. Its borrow prevents Lisp callbacks/GC from invalidating table Values.
/// GNU's CHARACTER_WIDTH (src/buffer.h:1708-1715) gives printable ASCII its fixed
/// width, then consults the live char-width-table for non-ASCII characters.
#[doc(hidden)]
pub struct CharacterWidthPolicy<'ctx, H: TextHost> {
    width_table: std::cell::OnceCell<CharacterWidthTable>,
    display_table: Option<Value>,
    control: std::cell::OnceCell<ControlCharacterDisplay>,
    tab_width: std::cell::OnceCell<usize>,
    context: &'ctx H,
}

impl<H: TextHost> std::fmt::Debug for CharacterWidthPolicy<'_, H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CharacterWidthPolicy")
            .field("width_table", &self.width_table)
            .field("display_table", &self.display_table)
            .field("control", &self.control)
            .field("tab_width", &self.tab_width)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlCharacterDisplay {
    Caret,
    Octal,
}

impl<'ctx, H: TextHost> CharacterWidthPolicy<'ctx, H> {
    #[doc(hidden)]
    pub fn from_context(ctx: &'ctx H) -> Self {
        Self {
            width_table: std::cell::OnceCell::new(),
            display_table: active_display_table(ctx),
            control: std::cell::OnceCell::new(),
            tab_width: std::cell::OnceCell::new(),
            context: ctx,
        }
    }

    #[doc(hidden)]
    pub fn composition_width_env(&self) -> neovm_edit::buffer::composition::CompositionWidthEnv {
        let control = self.control.get_or_init(|| {
            if self
                .context
                .eval_symbol_by_id(intern("ctl-arrow"))
                .ok()
                .is_none_or(|value| value.is_truthy())
            {
                ControlCharacterDisplay::Caret
            } else {
                ControlCharacterDisplay::Octal
            }
        });
        neovm_edit::buffer::composition::CompositionWidthEnv {
            char_width_table: char_width_table_value(self.context),
            control_char_width: match control {
                ControlCharacterDisplay::Caret => {
                    neovm_edit::buffer::composition::ControlCharWidth::Caret
                }
                ControlCharacterDisplay::Octal => {
                    neovm_edit::buffer::composition::ControlCharWidth::Octal
                }
            },
        }
    }

    #[inline(always)]
    pub(crate) fn character_width(&self, code: u32) -> usize {
        match code {
            0x20..=0x7e => 1,
            0x09 => *self.tab_width.get_or_init(|| {
                // GNU SANE_TAB_WIDTH: the current buffer's `tab-width`
                // slot with the 1..=1000-else-8 validation the edit
                // layer owns (`indent::sane_tab_width_from_value`).
                neovm_edit::emacs_core::indent::sane_tab_width_from_value(
                    self.context
                        .variable_value_in_current_buffer(
                            neovm_edit::emacs_core::indent::tab_width_sym_id(),
                        )
                        .unwrap_or(Value::NIL),
                )
            }),
            0x0a => 0,
            0x00..=0x1f | 0x7f => match self.control.get_or_init(|| {
                if self
                    .context
                    .eval_symbol_by_id(intern("ctl-arrow"))
                    .ok()
                    .is_none_or(|value| value.is_truthy())
                {
                    ControlCharacterDisplay::Caret
                } else {
                    ControlCharacterDisplay::Octal
                }
            }) {
                ControlCharacterDisplay::Caret => 2,
                ControlCharacterDisplay::Octal => 4,
            },
            _ => self
                .width_table
                .get_or_init(|| CharacterWidthTable::from_context(self.context))
                .width(code),
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn width(&self, code: u32) -> usize {
        if let Some(table) = self.display_table
            && let Ok(value) = crate::emacs_core::chartable::ct_lookup(&table, i64::from(code))
            && let Some(glyphs) = value.as_vector_data()
        {
            // GNU char_width (src/character.c:232-257) measures each valid
            // display glyph with CHARACTER_WIDTH, without recursive remapping.
            return glyphs
                .iter()
                .filter_map(display_glyph_character)
                .map(|character| self.character_width(character.code()))
                .sum();
        }
        self.character_width(code)
    }
}

/// Call-local view of GNU's live non-ASCII character widths. Table entries
/// remain live; only the table identity is captured. Used by scans without Lisp
/// callbacks. Value confines this view to its owning mutator; no shared cache
/// of Lisp state is introduced.
#[derive(Debug)]
pub(crate) struct CharacterWidthTable {
    table: Option<Value>,
}

impl CharacterWidthTable {
    pub(crate) fn from_context<H: TextHost>(ctx: &H) -> Self {
        Self {
            table: char_width_table_value(ctx),
        }
    }

    #[inline(always)]
    pub(crate) fn width(&self, code: u32) -> usize {
        char_width_in_table(self.table, code)
    }
}

/// The live `char-width-table` value for one mutator (GNU `Vchar_width_table`).
///
/// Only the process-global symbol identity is shared among mutators; the table
/// itself stays a mutator-owned object.
#[doc(hidden)]
pub fn char_width_table_value<H: TextHost>(ctx: &H) -> Option<Value> {
    static SYMBOL: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    let symbol = *SYMBOL.get_or_init(|| intern("char-width-table"));
    ctx.eval_symbol_by_id(symbol)
        .ok()
        .filter(crate::emacs_core::chartable::is_char_table)
}

/// GNU `CHARACTER_WIDTH` under `TABLE`: the live char-width-table entry when
/// it carries a sane fixnum, else the built-in width for CODE.
#[inline(always)]
#[doc(hidden)]
pub fn char_width_in_table(table: Option<Value>, code: u32) -> usize {
    table
        .and_then(|table| crate::emacs_core::chartable::ct_lookup(&table, i64::from(code)).ok())
        .and_then(|width| width.as_fixnum())
        .map(|width| {
            if (0..=1000).contains(&width) {
                width as usize
            } else {
                1000
            }
        })
        .unwrap_or_else(|| char_width_for_code_without_display_table(i64::from(code)))
}

/// GNU's initial char-width-table (character.c:1112-1119), including
/// characters.el:992-1429's Unicode ranges.
/// Each context owns its table; construction does not cache mutator Lisp state.
#[doc(hidden)]
pub fn default_char_width_table() -> Value {
    use crate::emacs_core::chartable::{builtin_set_char_table_range, make_char_table_value};
    let table = make_char_table_value(Value::NIL, Value::fixnum(1));
    let set = |start: u32, end: u32, width: i64| {
        let range = Value::cons(
            Value::fixnum(i64::from(start)),
            Value::fixnum(i64::from(end)),
        );
        // This bootstrap-only constructor has no Lisp input. The fresh table,
        // fixed arity and compile-time range bounds prove validation succeeds.
        builtin_set_char_table_range(&[table, range, Value::fixnum(width)], None)
            .expect("fresh char table and static GNU width ranges are valid");
    };
    // Same assignment order as characters.el: zero-width first, wide second.
    for &(start, end) in ZERO_WIDTH_RANGES {
        set(start, end, 0);
    }
    for &(start, end) in GNU_DEFAULT_WIDE_RANGES {
        set(start, end, 2);
    }
    set(0x80, 0x9f, 4);
    set(
        neovm_value::emacs_char::MAX_5_BYTE_CHAR + 1,
        MAX_CHAR_CODE as u32,
        4,
    );
    table
}

/// GNU's initial `printable-chars` char-table (`src/character.c:1128-1136`):
/// subtype nil, default nil, with `32..=126` and `160..=MAX_5_BYTE_CHAR` set to t.
#[doc(hidden)]
pub fn default_printable_chars_table() -> Value {
    use crate::emacs_core::chartable::{builtin_set_char_table_range, make_char_table_value};
    let table = make_char_table_value(Value::NIL, Value::NIL);
    for (start, end) in [
        (32i64, 126i64),
        (160i64, i64::from(neovm_value::emacs_char::MAX_5_BYTE_CHAR)),
    ] {
        let range = Value::cons(Value::fixnum(start), Value::fixnum(end));
        builtin_set_char_table_range(&[table, range, Value::T], None)
            .expect("fresh printable-chars table and static GNU ranges are valid");
    }
    table
}

const _: () = {
    let sets = [ZERO_WIDTH_RANGES, GNU_DEFAULT_WIDE_RANGES];
    let mut set = 0;
    while set < sets.len() {
        let mut range = 0;
        while range < sets[set].len() {
            let (start, end) = sets[set][range];
            assert!(start <= end);
            assert!(end <= neovm_value::emacs_char::EmacsChar::MAX);
            range += 1;
        }
        set += 1;
    }
    assert!(0x9f <= neovm_value::emacs_char::EmacsChar::MAX);
    assert!(neovm_value::emacs_char::MAX_5_BYTE_CHAR < MAX_CHAR_CODE as u32);
    assert!(MAX_CHAR_CODE as u32 <= neovm_value::emacs_char::EmacsChar::MAX);
};

/// String display width (sum of char widths).
pub fn string_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

#[cfg(test)]
/// Whether a character is printable (not a control char).
pub(crate) fn is_printable(c: char) -> bool {
    let cp = c as u32;
    cp >= 0x20 && cp != 0x7f && !(0x80..=0x9f).contains(&cp)
}

/// Whether a character is a whitespace character.
pub fn is_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// Resolve the EOL conversion type of a coding-system NAME.
///
/// GNU keys EOL conversion off `CODING_ID_EOL_TYPE` (the resolved coding
/// system's eol_type slot — `setup_coding_system`/`consume_chars`/`decode_eol`,
/// src/coding.c), not off the spelling of the name.  Neomacs reaches the EOL
/// step with the coding system already spelled as a name string, so the eol
/// type is recovered here:
///   * an explicit `-unix`/`-dos`/`-mac` suffix maps to the matching type, and
///   * the three bare built-in EOL aliases `unix`/`dos`/`mac` (defined by GNU
///     `mule-conf.el` as `undecided-unix`/`-dos`/`-mac`) map to their type too.
///
/// Every other name (no suffix) yields `Undecided`, GNU's VECTOR eol_type: no
/// EOL conversion on encode (`consume_chars` forces `Qunix` for a vector,
/// src/coding.c:7623) and DETECTION on decode (`decode_eol` scans the decoded
/// text for a vector, src/coding.c:6785).  Centralizing this here means
/// encode-coding-string, decode-coding-string, write-region, call-process-region
/// and process send/filter all share one resolution and the bare aliases stop
/// being silently dropped.
///
/// The three exceptions are the C-defined byte-faithful systems.  GNU gives
/// `no-conversion` (and its `binary` alias, and `no-conversion-multibyte`)
/// `:eol-type unix` outright, so they are the only shipped coding systems whose
/// eol type is concrete while their NAME carries no suffix -- verified by
/// listing `coding-system-eol-type` over all 269 systems in GNU 31.0.90, where
/// exactly `binary`, `no-conversion` and `no-conversion-multibyte` come back
/// concrete without a suffix.  Reading them as undecided was harmless for as
/// long as undecided meant "do nothing"; it stops being harmless the moment it
/// means "detect", which is why entry 131 recorded the conflation in advance.
pub(crate) fn coding_name_eol(coding_system: &str) -> EolType {
    match coding_system {
        "unix" => EolType::Unix,
        "dos" => EolType::Dos,
        "mac" => EolType::Mac,
        "binary" | "no-conversion" | "no-conversion-multibyte" => EolType::Unix,
        _ => EolType::from_suffix(coding_system).unwrap_or(EolType::Undecided),
    }
}

/// SOURCE with each carriage return as a newline, or `None` without any.
fn show_hidden_newlines(
    source: &neovm_value::heap_types::LispString,
) -> Option<neovm_value::heap_types::LispString> {
    let bytes = source.as_bytes();
    if !bytes.contains(&b'\r') {
        return None;
    }
    let shown = bytes
        .iter()
        .map(|&byte| if byte == b'\r' { b'\n' } else { byte })
        .collect();
    Some(if source.is_multibyte() {
        neovm_value::heap_types::LispString::from_emacs_bytes(shown)
    } else {
        neovm_value::heap_types::LispString::from_unibyte(shown)
    })
}

/// The `&str` twin of `expand_source_eol`: the single EOL pass for the
/// `encode_string` entry point.  Same rule, same GNU reference
/// (`consume_chars`, src/coding.c:7607) -- convert the SOURCE once, above the
/// codec match, so no codec branch is ever offered the decision.
fn expand_source_eol_text(
    s: &str,
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> String {
    use crate::emacs_core::coding::ResolvedEol;
    match coding_name_eol(coding_system).for_encode(eol_conversion) {
        ResolvedEol::Dos => {
            let mut out = String::with_capacity(s.len() + s.matches('\n').count());
            for ch in s.chars() {
                if ch == '\n' {
                    out.push('\r');
                }
                out.push(ch);
            }
            out
        }
        ResolvedEol::Mac => s.replace('\n', "\r"),
        ResolvedEol::Unix => s.to_string(),
    }
}

/// The coding-system NAME with its EOL leg spent.
///
/// Everything below the single EOL pass must be handed this name rather than
/// the caller's: `coding_name_eol` resolves it to `Unix`, so a second EOL pass
/// anywhere downstream is a no-op *by construction* and CR CR LF cannot be
/// produced however the encoders are later rearranged.  This is the naming
/// counterpart of GNU spending `CODING_ID_EOL_TYPE` inside `consume_chars`
/// (src/coding.c:7607): once the charbuf is filled, no `encode_coding_*` ever
/// looks at the eol type again.
fn coding_name_with_eol_spent(coding_system: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    match coding_name_eol(coding_system) {
        EolType::Unix => Cow::Borrowed(coding_system),
        // The three bare built-in EOL aliases (`mule-conf.el`) are
        // `undecided-unix`/`-dos`/`-mac`; spending the leg leaves `unix`.
        // An UNDECIDED leg is spent the same way, because on the decode side it
        // is not a no-op any more: it detects, and a detection that ran above
        // must not run again below.  The `-unix` names this produces are the
        // same ones the dos/mac case has always produced (`utf-8-dos` spends to
        // `utf-8-unix`), so every family/codec lookup below already handles them.
        EolType::Dos | EolType::Mac | EolType::Undecided => match coding_system {
            "dos" | "mac" => Cow::Borrowed("unix"),
            named => Cow::Owned(format!("{}-unix", coding_system_base(named))),
        },
    }
}

/// Apply EOL conversion to the SOURCE text, once, before any encoder runs.
///
/// GNU applies EOL conversion in no encoder at all.  `consume_chars`
/// (src/coding.c:7607) expands the newline while filling the character buffer
/// that every encoder then reads (src/coding.c:7683):
///
/// ```c
/// if (! EQ (eol_type, Qunix))
///   { if (c == '\n') { if (EQ (eol_type, Qdos)) *buf++ = '\r'; else c = '\r'; } }
/// ```
///
/// so `encode_coding_utf_8`, `encode_coding_utf_16`, `encode_coding_iso_2022`
/// and the rest are structurally incapable of skipping it -- they never see a
/// bare newline.  (The buffer headroom comment at src/coding.c:7646,
/// "Compensate for CRLF and conversion", is there for this expansion.)
///
/// Returns `None` when there is nothing to do, so the caller keeps the original
/// string and its identity.  Newline and carriage return are ASCII, and no
/// Emacs-internal multibyte sequence contains an ASCII byte, so substituting at
/// the byte level is exactly a substitution at the character level; the
/// multibyteness of the source is preserved.
fn expand_source_eol(
    s: &neovm_value::heap_types::LispString,
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> Option<neovm_value::heap_types::LispString> {
    expand_source_eol_policy(s, coding_name_eol(coding_system).for_encode(eol_conversion))
}

fn expand_source_eol_policy(
    s: &neovm_value::heap_types::LispString,
    eol: crate::emacs_core::coding::ResolvedEol,
) -> Option<neovm_value::heap_types::LispString> {
    use crate::emacs_core::coding::ResolvedEol;
    if matches!(eol, ResolvedEol::Unix) {
        return None;
    }
    let bytes = s.as_bytes();
    if !bytes.contains(&b'\n') {
        return None;
    }
    let expanded: Vec<u8> = match eol {
        ResolvedEol::Dos => {
            let mut out =
                Vec::with_capacity(bytes.len() + bytes.iter().filter(|b| **b == b'\n').count());
            for &byte in bytes {
                if byte == b'\n' {
                    out.push(b'\r');
                }
                out.push(byte);
            }
            out
        }
        ResolvedEol::Mac => bytes
            .iter()
            .map(|&byte| if byte == b'\n' { b'\r' } else { byte })
            .collect(),
        ResolvedEol::Unix => unreachable!("early-returned above"),
    };
    Some(if s.is_multibyte() {
        neovm_value::heap_types::LispString::from_emacs_bytes(expanded)
    } else {
        neovm_value::heap_types::LispString::from_unibyte(expanded)
    })
}

/// GNU's whole `decode_eol` (src/coding.c:6760) for a coding-system NAME:
/// resolve the eol type against the text -- detecting when the name leaves it
/// undecided -- and then convert.
pub(crate) fn decode_eol_text(
    bytes: &[u8],
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> Vec<u8> {
    decode_eol_bytes(
        bytes,
        coding_name_eol(coding_system).for_decode(bytes, eol_conversion),
    )
}

/// GNU `CODING_REQUIRE_DETECTION` (src/coding.h:553-554) for a registered
/// coding system.
///
/// `setup_coding_system` raises the mask for exactly three kinds of coding
/// system, and for nothing else:
///
/// * the `undecided` TYPE (src/coding.c:5713), which `prefer-utf-8` and the
///   bare `unix`/`dos`/`mac` aliases share, and which the `-unix`/`-dos`/`-mac`
///   subsidiaries of `undecided` share too -- `undecided-dos` is still type
///   `Qundecided`, so a chunk that has settled the END OF LINE has not settled
///   the character code;
/// * `utf-8` whose `:bom` is a CONS, i.e. `utf-8-auto` (:5786);
/// * `utf-16` whose `:bom` is a CONS, i.e. the bare `utf-16` (:5804).
///
/// `raw-text` is deliberately absent, for the same reason it is absent from
/// `process_coding_name_converts_nothing`: the half of it that is undecided is
/// the end of line, not the character code.  Measured under GNU 31.0.90 rather
/// than recalled --
///
/// ```text
/// (coding-system-type 'raw-text)      => raw-text
/// (coding-system-type 'undecided)     => undecided
/// (coding-system-type 'undecided-dos) => undecided
/// (coding-system-type 'prefer-utf-8)  => undecided
/// (coding-system-get 'utf-8-auto :bom) => (utf-8-with-signature . utf-8)
/// (coding-system-get 'utf-16 :bom)     => (utf-16le-with-signature . utf-16be-with-signature)
/// ```
///
/// -- and visible in behaviour too: a subprocess whose buffer is unibyte, i.e.
/// the `raw_text_coding_system` downgrade, reports `raw-text-dos` for
/// `caf <c3> <a9> CR LF`, never `utf-8-dos`.
#[doc(hidden)]
pub fn coding_name_requires_detection(
    coding_systems: &crate::emacs_core::coding::CodingSystemManager,
    coding_system: &str,
) -> bool {
    crate::emacs_core::coding::read_detection::requires_detection(
        coding_systems,
        RuntimeCodingSystem::from_symbol(intern(coding_system)),
    )
}

/// The reported coding identity selected by GNU's `detect_coding`.
///
/// This name-only compatibility API does not describe the effective decoder.
/// A non-nil selected target replaces the setup, but a nil BOM target in the
/// priority walk can change only the reported category identity while retaining
/// the original decoder. Consequently `Some(name)` need not mean a decoder
/// rebase. `None` means the reported identity was left alone.
///
/// Callers that decode bytes must use the typed
/// [`detected_coding_name_with_null_policy`] result and preserve its setup
/// operation through [`decode_process_run_in_context`]. This convenience entry
/// uses the default nil global NUL-inhibition setting; evaluator-driven reads
/// pass their live dynamic flag to the typed API.
#[doc(hidden)]
pub fn detected_coding_name(
    coding_systems: &crate::emacs_core::coding::CodingSystemManager,
    coding_system: &str,
    bytes: &[u8],
    block: crate::emacs_core::coding::SourceBlock,
    mode: neovm_value::tagged::SymbolMode,
) -> Option<&'static str> {
    detected_coding_name_with_null_policy(coding_systems, coding_system, bytes, block, mode, false)
        .map(|selection| selection.name())
}

/// One read's coding identity and the setup operation GNU performed on its decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodingReadSelection {
    /// Continue the previous decoder; only its ordinary EOL pass may change its name.
    Existing(RuntimeCodingSystem),
    /// A non-nil detector result ran `setup_coding_system`.
    Rebase(RuntimeCodingSystem),
    /// The priority walk changed the id, but nil `found` retained the original decoder.
    IdentityOnly(RuntimeCodingSystem),
}

impl CodingReadSelection {
    #[doc(hidden)]
    pub fn coding(self) -> RuntimeCodingSystem {
        match self {
            Self::Existing(coding) | Self::Rebase(coding) | Self::IdentityOnly(coding) => coding,
        }
    }
    fn name(self) -> &'static str {
        resolve_sym(self.coding().symbol())
    }
}

/// Detect before a subprocess decoder runs, using the dynamic NUL flag read by
/// its evaluator. Definition-time coding attributes still override this flag.
#[doc(hidden)]
pub fn detected_coding_with_null_policy(
    coding_systems: &crate::emacs_core::coding::CodingSystemManager,
    coding_system: RuntimeCodingSystem,
    bytes: &[u8],
    block: crate::emacs_core::coding::SourceBlock,
    mode: neovm_value::tagged::SymbolMode,
    global: bool,
) -> Option<CodingReadSelection> {
    crate::emacs_core::coding::read_detection::select(
        coding_systems,
        coding_system,
        bytes,
        block,
        mode,
        global,
    )
}

#[doc(hidden)]
pub fn detected_coding_name_with_null_policy(
    systems: &crate::emacs_core::coding::CodingSystemManager,
    name: &str,
    bytes: &[u8],
    block: crate::emacs_core::coding::SourceBlock,
    mode: neovm_value::tagged::SymbolMode,
    global: bool,
) -> Option<CodingReadSelection> {
    detected_coding_with_null_policy(
        systems,
        RuntimeCodingSystem::from_symbol(intern(name)),
        bytes,
        block,
        mode,
        global,
    )
}

/// One run of a subprocess's output, decoded, together with the coding system
/// the decode ENDED on.
///
/// This is GNU's `decode_coding` (src/coding.c:7398-7484) for the one caller
/// that has to REPORT what it decoded with: the decoder runs first, then
/// `decode_eol` scans the text the decoder produced (:7481), and
/// `read_process_output_set_last_coding_system` (src/process.c:6417-6425) reads
/// the resulting `coding->id` back out into `Vlast_coding_system_used` and into
/// the process's own decode slot.
///
/// Returning that name rather than only the text is the whole point.  A
/// subprocess is decoded through ONE `struct coding_system` in GNU, so once
/// `detect_coding` or `adjust_coding_eol_type` has rewritten `coding->id` the
/// choice is sticky for that process; the only way to be sticky here -- where
/// each read is a separate call -- is for the call to hand its answer back to
/// the process record.
#[derive(Debug)]
#[doc(hidden)]
pub struct DecodedProcessRun {
    /// The text to insert, after both conversions.
    pub(crate) text: neovm_value::heap_types::LispString,
    /// GNU `CODING_ID_NAME (coding->id)` once both rewrites have had their
    /// turn: the detected base carrying the resolved end-of-line type.
    pub(crate) used: RuntimeCodingSystem,
    /// GNU `coding->carryover` (src/coding.c:7466-7474): the trailing bytes
    /// the DECODER could not consume, which
    /// `read_process_output_set_last_coding_system` copies onto the process
    /// after the decode (src/process.c:6448-6457) and the next read prepends.
    ///
    /// It comes back with the text and not with the read, because only the
    /// decoder knows it -- which is the whole point of [`SourceConsumed`].  The
    /// read that produced these bytes has already given the process record up,
    /// and would have had to guess.
    pub(crate) carryover: Vec<u8>,
}

/// GNU `coding_inherit_eol_type (CODING_SYSTEM, Qnil)` (src/coding.c:5972-6008).
///
/// A coding system whose eol type is already concrete is returned unchanged; a
/// VECTOR one takes the SYSTEM's end-of-line type, which is `Qunix` everywhere
/// but DOS/Windows, i.e. `AREF (eol_type, 0)`.  `read_process_output_set_last_coding_system`
/// uses it to complete a process's ENCODE coding system from the coding its
/// output was just decoded with (src/process.c:6442-6444).
#[doc(hidden)]
pub fn coding_inherit_unix_eol_type(
    systems: &crate::emacs_core::coding::CodingSystemManager,
    name: &str,
) -> String {
    resolve_sym(
        RuntimeCodingSystem::from_symbol(intern(name))
            .inherit_unix_eol_type(systems)
            .symbol(),
    )
    .to_owned()
}

/// The decode-side mirror of `expand_source_eol`, keyed on the RESOLVED EOL type
/// rather than on a coding-system name.
///
/// GNU is symmetric here: `decode_coding` (src/coding.c:7481) calls
/// `decode_eol` AFTER the decoder has run, for every coding system, so no
/// `decode_coding_*` decides this any more than an encoder does.  Taking a
/// `ResolvedEol` is what makes GNU's other half unskippable: an undecided eol
/// type has no representation here, so it cannot arrive and be quietly copied
/// through -- it has to be resolved by `EolType::for_decode` first.
fn decode_eol_bytes_in_place(bytes: &mut Vec<u8>, eol: crate::emacs_core::coding::ResolvedEol) {
    use crate::emacs_core::coding::ResolvedEol;
    match eol {
        ResolvedEol::Unix => {}
        ResolvedEol::Mac => {
            let mut pos = 0usize;
            while let Some(offset) = memchr::memchr(b'\r', &bytes[pos..]) {
                let idx = pos + offset;
                bytes[idx] = b'\n';
                pos = idx + 1;
            }
        }
        ResolvedEol::Dos => {
            let Some(first_cr) = memchr::memchr(b'\r', bytes) else {
                return;
            };
            let len = bytes.len();
            let mut read = first_cr;
            let mut write = first_cr;
            while read < len {
                if bytes[read] == b'\r' && read + 1 < len && bytes[read + 1] == b'\n' {
                    bytes[write] = b'\n';
                    write += 1;
                    read += 2;
                } else {
                    bytes[write] = bytes[read];
                    write += 1;
                    read += 1;
                }
                if let Some(offset) = memchr::memchr(b'\r', &bytes[read..]) {
                    if offset > 0 {
                        bytes.copy_within(read..read + offset, write);
                        write += offset;
                        read += offset;
                    }
                } else {
                    let rem = len - read;
                    if rem > 0 {
                        bytes.copy_within(read..len, write);
                        write += rem;
                    }
                    break;
                }
            }
            bytes.truncate(write);
        }
    }
}

/// Perform GNU `decode_eol` (`src/coding.c:6761-6849`) on `bytes` while
/// adjusting text-property interval boundaries across deleted `\r` bytes
/// (mirroring GNU's `del_range_2` at `:6839`), and return the number of `\r`
/// bytes deleted.
///
/// When `dst_multibyte` is true, `bytes` holds Emacs internal multibyte bytes
/// and `runs` are character-indexed; stepping uses `bytes_by_char_head` so
/// each `\r` deletion records its character index. When `dst_multibyte` is
/// false, `bytes` holds the unibyte buffer's bytes (where 1 byte == 1 buffer
/// position) and `runs` are indexed in those unibyte buffer positions, so
/// stepping advances byte-by-byte (`src/coding.c:6832-6835`).
fn decode_eol_bytes_and_adjust_runs(
    bytes: &mut Vec<u8>,
    runs: &mut Vec<StringTextPropertyRun>,
    eol: crate::emacs_core::coding::ResolvedEol,
    dst_multibyte: bool,
) -> usize {
    use crate::emacs_core::coding::ResolvedEol;
    if !matches!(eol, ResolvedEol::Dos) {
        decode_eol_bytes_in_place(bytes, eol);
        return 0;
    }
    if runs.is_empty() {
        let before = bytes.len();
        decode_eol_bytes_in_place(bytes, eol);
        return before - bytes.len();
    }
    let Some(first_cr) = memchr::memchr(b'\r', bytes) else {
        return 0;
    };
    let mut deleted_positions = Vec::new();
    let mut read = 0usize;
    let mut unit_idx = 0usize;
    let len = bytes.len();
    if first_cr > 0 {
        if dst_multibyte {
            while read < first_cr {
                let step = neovm_value::emacs_char::bytes_by_char_head(bytes[read])
                    .max(1)
                    .min(len - read);
                read += step;
                unit_idx += 1;
            }
        } else {
            read = first_cr;
            unit_idx = first_cr;
        }
    }
    let mut write = read;
    while read < len {
        if bytes[read] == b'\r' && read + 1 < len && bytes[read + 1] == b'\n' {
            deleted_positions.push(unit_idx);
            bytes[write] = b'\n';
            write += 1;
            read += 2;
            unit_idx += 2;
        } else {
            let step = if dst_multibyte {
                neovm_value::emacs_char::bytes_by_char_head(bytes[read])
                    .max(1)
                    .min(len - read)
            } else {
                1
            };
            if write != read {
                bytes.copy_within(read..read + step, write);
            }
            write += step;
            read += step;
            unit_idx += 1;
        }
    }
    bytes.truncate(write);
    let deleted_count = deleted_positions.len();
    if deleted_count == 0 {
        return 0;
    }
    for run in runs.iter_mut() {
        let shift_start = deleted_positions.partition_point(|&d| d < run.start);
        let shift_end = deleted_positions.partition_point(|&d| d < run.end);
        run.start -= shift_start;
        run.end -= shift_end;
    }
    runs.retain(|run| run.start < run.end);
    deleted_count
}

/// Under GNU's `eol_dos` lookahead (`src/coding.c:5511-5521`), `decode_coding_charset`
/// performs `ONE_MORE_BYTE (byte_after_cr)` only when consuming a CR directly from
/// the input stream (`byte_after_cr < 0`), not when consuming a previously buffered
/// `byte_after_cr`. Consecutive CR bytes therefore pair up, so a trailing run of CR
/// bytes leaves its final CR unconsumed (flushed unannotated by
/// `CODING_MODE_LAST_BLOCK`) if and only if the trailing run has odd length.
fn has_unconsumed_trailing_cr_under_dos(bytes: &[u8]) -> bool {
    let trailing_crs = bytes.iter().rev().take_while(|&&b| b == b'\r').count();
    trailing_crs % 2 == 1
}

fn decode_eol_bytes(bytes: &[u8], eol: crate::emacs_core::coding::ResolvedEol) -> Vec<u8> {
    use crate::emacs_core::coding::ResolvedEol;
    match eol {
        ResolvedEol::Dos => {
            let Some(first_cr) = memchr::memchr(b'\r', bytes) else {
                return bytes.to_vec();
            };
            let mut out = Vec::with_capacity(bytes.len());
            out.extend_from_slice(&bytes[..first_cr]);
            let mut i = first_cr;
            while i < bytes.len() {
                if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                    out.push(b'\n');
                    i += 2;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
                if let Some(offset) = memchr::memchr(b'\r', &bytes[i..]) {
                    out.extend_from_slice(&bytes[i..i + offset]);
                    i += offset;
                } else {
                    out.extend_from_slice(&bytes[i..]);
                    break;
                }
            }
            out
        }
        ResolvedEol::Mac => {
            let mut out = bytes.to_vec();
            decode_eol_bytes_in_place(&mut out, ResolvedEol::Mac);
            out
        }
        ResolvedEol::Unix => bytes.to_vec(),
    }
}

/// Canonical coding-system family used by the name-driven codecs.
///
/// Aliases and EOL suffixes collapse here once, so dispatch code matches a
/// closed enum instead of repeating string comparisons. `Other` keeps unknown
/// user-defined families on the legacy UTF-8/raw fallback path.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumString, strum::IntoStaticStr)]
pub enum CodingFamily {
    #[strum(serialize = "utf-8")]
    Utf8,
    #[strum(serialize = "utf-8-emacs")]
    Utf8Emacs,
    #[strum(serialize = "utf-16")]
    Utf16,
    #[strum(serialize = "utf-16be")]
    Utf16Be,
    #[strum(serialize = "utf-16le")]
    Utf16Le,
    #[strum(serialize = "iso-latin-1")]
    IsoLatin1,
    #[strum(serialize = "iso-latin-5")]
    IsoLatin5,
    #[strum(serialize = "iso-latin-9")]
    IsoLatin9,
    #[strum(serialize = "chinese-iso-8bit")]
    ChineseIso8bit,
    #[strum(serialize = "chinese-big5")]
    ChineseBig5,
    #[strum(serialize = "chinese-big5-hkscs")]
    ChineseBig5Hkscs,
    #[strum(serialize = "ascii")]
    Ascii,
    #[strum(serialize = "undecided")]
    Undecided,
    #[strum(serialize = "prefer-utf-8")]
    PreferUtf8,
    #[strum(serialize = "raw-text")]
    RawText,
    #[strum(serialize = "binary")]
    Binary,
    #[strum(serialize = "no-conversion")]
    NoConversion,
    #[strum(serialize = "emacs-mule")]
    EmacsMule,
    #[strum(serialize = "iso-2022")]
    Iso2022,
    #[strum(serialize = "shift-jis")]
    ShiftJis,
    #[strum(serialize = "ccl")]
    Ccl,
    /// Any other/unknown family keeps the legacy default behavior.
    Other,
}

#[doc(hidden)]
pub fn coding_system_family(coding_system: &str) -> CodingFamily {
    let base = coding_system_base(coding_system);
    let canonical = match base {
        "utf-8-with-signature" => "utf-8",
        "latin-1" | "iso-8859-1" | "iso-latin-1" => "iso-latin-1",
        "latin-5" | "iso-8859-9" | "iso-latin-5" => "iso-latin-5",
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => "iso-latin-9",
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            "chinese-iso-8bit"
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => "chinese-big5",
        "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => "chinese-big5-hkscs",
        "emacs-internal" => "utf-8-emacs",
        "us-ascii" => "ascii",
        other => other,
    };
    if canonical.starts_with("utf-16be") {
        return CodingFamily::Utf16Be;
    }
    if canonical.starts_with("utf-16") && canonical != "utf-16" {
        return CodingFamily::Utf16Le;
    }
    canonical
        .parse::<CodingFamily>()
        .unwrap_or(CodingFamily::Other)
}

fn coding_system_base(coding_system: &str) -> &str {
    // The three bare built-in EOL aliases (`unix`/`dos`/`mac`) are GNU
    // `mule-conf.el` aliases of `undecided-{unix,dos,mac}`, so their base coding
    // system is `undecided` (raw-text-style byte pass-through plus EOL
    // conversion).  Without this the bare names fall through to the per-charset
    // encoders with an unknown family and drop every character (the `dos`
    // alias would encode to the empty string).
    match coding_system {
        "unix" | "dos" | "mac" => "undecided",
        _ => coding_system
            .strip_suffix("-unix")
            .or_else(|| coding_system.strip_suffix("-dos"))
            .or_else(|| coding_system.strip_suffix("-mac"))
            .unwrap_or(coding_system),
    }
}

fn coding_system_consumes_utf8_signature(coding_system: &str) -> bool {
    coding_system_base(coding_system) == "utf-8-with-signature"
}

/// Whether encoding through `coding_system` must prepend a UTF-8 BOM
/// (`EF BB BF`).  `utf-8-with-signature` always does; `utf-8-auto` does on
/// encode (GNU `encode_coding_utf_8`, BOM type `utf_with_bom`).
fn coding_system_prepends_utf8_signature(coding_system: &str) -> bool {
    matches!(
        coding_system_base(coding_system),
        "utf-8-with-signature" | "utf-8-auto"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Utf16Endian {
    Big,
    Little,
}

/// GNU's `enum utf_bom_type` (src/coding.c) for the UTF-16 family, which has
/// all THREE of its values in play -- measured under GNU 31.0.90 as
/// `(coding-system-get CS :bom)` over the six shipped systems.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Utf16Bom {
    /// `:bom nil` -- `utf-16be`, `utf-16le`.  A leading `FE FF` is DATA.
    Without,
    /// `:bom t` -- `utf-16be-with-signature`, `utf-16le-with-signature` and
    /// their `utf-16-be`/`utf-16-le` aliases.  `decode_coding_utf_16` reads two
    /// bytes and consumes them ONLY if they are the BOM for the system's own
    /// endianness, rewinding otherwise (src/coding.c:1594-1609).
    Declared,
    /// `:bom (LE . BE)` -- `utf-16`, the auto system.  The decoder consumes
    /// nothing: "We have already tried to detect BOM and failed in
    /// detect_coding" (src/coding.c:1612-1617).  A BOM is consumed only because
    /// `detect_coding` re-based the coding system to one of the two
    /// `-with-signature` systems first, and those are [`Utf16Bom::Declared`].
    Detect,
}

fn utf16_coding_variant(coding_system: &str) -> Option<(Utf16Endian, Utf16Bom)> {
    let base = coding_system
        .strip_suffix("-unix")
        .or_else(|| coding_system.strip_suffix("-dos"))
        .or_else(|| coding_system.strip_suffix("-mac"))
        .unwrap_or(coding_system);
    match base {
        "utf-16" => Some((Utf16Endian::Big, Utf16Bom::Detect)),
        "utf-16-be" | "utf-16be-with-signature" => Some((Utf16Endian::Big, Utf16Bom::Declared)),
        "utf-16-le" | "utf-16le-with-signature" => Some((Utf16Endian::Little, Utf16Bom::Declared)),
        "utf-16be" => Some((Utf16Endian::Big, Utf16Bom::Without)),
        "utf-16le" => Some((Utf16Endian::Little, Utf16Bom::Without)),
        _ => None,
    }
}

fn push_utf16_unit(out: &mut Vec<u8>, endian: Utf16Endian, unit: u16) {
    match endian {
        Utf16Endian::Big => out.extend_from_slice(&unit.to_be_bytes()),
        Utf16Endian::Little => out.extend_from_slice(&unit.to_le_bytes()),
    }
}

fn push_utf16_codepoint(out: &mut Vec<u8>, endian: Utf16Endian, code: u32) {
    let code = if neovm_value::emacs_char::char_byte8_p(code) {
        neovm_value::emacs_char::char_to_byte8(code) as u32
    } else if (0xD800..=0xDFFF).contains(&code) || code > 0x10FFFF {
        0xFFFD
    } else {
        code
    };

    if code <= 0xFFFF {
        push_utf16_unit(out, endian, code as u16);
    } else {
        let scalar = code - 0x1_0000;
        let high = 0xD800 | ((scalar >> 10) as u16);
        let low = 0xDC00 | ((scalar & 0x3FF) as u16);
        push_utf16_unit(out, endian, high);
        push_utf16_unit(out, endian, low);
    }
}

fn encode_utf16_lisp_string(
    s: &neovm_value::heap_types::LispString,
    endian: Utf16Endian,
    bom: bool,
    default_char: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.sbytes() * 2 + 2);
    if bom {
        match endian {
            Utf16Endian::Big => out.extend_from_slice(&[0xFE, 0xFF]),
            Utf16Endian::Little => out.extend_from_slice(&[0xFF, 0xFE]),
        }
    }

    // Mirrors GNU `encode_coding_utf_16` (`src/coding.c:1728-1749`): any char
    // above `MAX_UNICODE_CHAR` (`0x10_FFFF`, including raw byte8 chars) is
    // replaced unconditionally with `coding->default_char` without clamping,
    // and values >= `0x1_0000` emit `(c - 0x1_0000) >> 10 + 0xD800` and
    // `((c - 0x1_0000) & 0x3FF) + 0xDC00`.
    for code in coding_source_codepoints(s) {
        let c = if code > 0x10_FFFF { default_char } else { code };
        if c < 0x1_0000 {
            push_utf16_unit(&mut out, endian, c as u16);
        } else {
            let scalar = c - 0x1_0000;
            let high = ((scalar >> 10) + 0xD800) as u16;
            let low = ((scalar & 0x3FF) + 0xDC00) as u16;
            push_utf16_unit(&mut out, endian, high);
            push_utf16_unit(&mut out, endian, low);
        }
    }

    out
}

fn encode_utf16_text(s: &str, endian: Utf16Endian, bom: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2 + 2);
    if bom {
        match endian {
            Utf16Endian::Big => out.extend_from_slice(&[0xFE, 0xFF]),
            Utf16Endian::Little => out.extend_from_slice(&[0xFF, 0xFE]),
        }
    }
    for code in s.chars().map(|ch| ch as u32) {
        push_utf16_codepoint(&mut out, endian, code);
    }
    out
}

/// GNU `decode_coding_utf_16` (src/coding.c:1580-1690).
///
/// The BOM rule is the coding system's, not the bytes': only a
/// [`Utf16Bom::Declared`] system reads a signature, and only when it is the
/// signature for that system's OWN endianness -- otherwise the two bytes are
/// rewound and decoded as data (:1601-1609).  Measured under GNU 31.0.90:
///
/// ```text
/// (decode-coding-string "\xff\xfe a\0 \r\0 \n\0 b\0" 'utf-16le)  => (65279 97 10 98)
/// (decode-coding-string "\xff\xfe a\0 b\0"           'utf-16-be) => (65534 24832 25088)
/// ```
///
/// The first keeps U+FEFF because `utf-16le`'s `:bom` is nil; the second reads
/// the little-endian signature big-endianly, as U+FFFE, because `utf-16-be`
/// declares a BIG-endian one and this is not it.
fn decode_utf16_bytes(bytes: &[u8], default_endian: Utf16Endian, bom: Utf16Bom) -> String {
    let (endian, body) = match (bom, bytes) {
        (Utf16Bom::Declared, [0xFE, 0xFF, rest @ ..])
            if matches!(default_endian, Utf16Endian::Big) =>
        {
            (Utf16Endian::Big, rest)
        }
        (Utf16Bom::Declared, [0xFF, 0xFE, rest @ ..])
            if matches!(default_endian, Utf16Endian::Little) =>
        {
            (Utf16Endian::Little, rest)
        }
        _ => (default_endian, bytes),
    };

    let mut units = Vec::with_capacity(body.len() / 2);
    let mut chunks = body.chunks_exact(2);
    for chunk in &mut chunks {
        let pair = [chunk[0], chunk[1]];
        units.push(match endian {
            Utf16Endian::Big => u16::from_be_bytes(pair),
            Utf16Endian::Little => u16::from_le_bytes(pair),
        });
    }
    if let &[trailing] = chunks.remainder() {
        // An odd trailing byte is not a unit.  GNU runs out of source mid-pair,
        // and the last block flushes the byte as a character of its own
        // (src/coding.c:7433-7458): `ASCII_CHAR_P (c) ? c : BYTE8_TO_CHAR (c)`.
        // Measured, `(decode-coding-string "\xfe\xff\0" 'utf-16)` is
        // `(65279 0)`.  A trailing byte >= 0x80 becomes an eight-bit character
        // in GNU, which this `String`-returning decoder cannot represent; that
        // one case still answers U+FFFD.
        units.push(if trailing < 0x80 {
            u16::from(trailing)
        } else {
            0xFFFD
        });
    }

    std::char::decode_utf16(units)
        .map(|item| item.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// A Latin single-byte coding family and the GNU charset that supplies its
/// characters.  Keeping the codec and source-charset identity in one type
/// prevents a family from being decoded correctly while silently losing the
/// `(charset NAME)` property produced by GNU's `decode_coding_charset`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SingleByteCharset {
    Iso8859_1,
    Iso8859_9,
    Iso8859_15,
}

impl SingleByteCharset {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn for_coding_system(coding_system: &str) -> Option<Self> {
        match coding_system_family(coding_system) {
            CodingFamily::IsoLatin1 => Some(Self::Iso8859_1),
            CodingFamily::IsoLatin5 => Some(Self::Iso8859_9),
            CodingFamily::IsoLatin9 => Some(Self::Iso8859_15),
            _ => None,
        }
    }

    fn source_charset_name(self) -> &'static str {
        match self {
            Self::Iso8859_1 => "iso-8859-1",
            Self::Iso8859_9 => "iso-8859-9",
            Self::Iso8859_15 => "iso-8859-15",
        }
    }

    fn decode_byte(self, byte: u8) -> char {
        match self {
            Self::Iso8859_1 => byte as char,
            Self::Iso8859_9 => match byte {
                0xD0 => '\u{011E}',
                0xDD => '\u{0130}',
                0xDE => '\u{015E}',
                0xF0 => '\u{011F}',
                0xFD => '\u{0131}',
                0xFE => '\u{015F}',
                _ => byte as char,
            },
            Self::Iso8859_15 => match byte {
                0xA4 => '\u{20AC}',
                0xA6 => '\u{0160}',
                0xA8 => '\u{0161}',
                0xB4 => '\u{017D}',
                0xB8 => '\u{017E}',
                0xBC => '\u{0152}',
                0xBD => '\u{0153}',
                0xBE => '\u{0178}',
                _ => byte as char,
            },
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn encode_char(self, code: u32) -> Option<u8> {
        match self {
            Self::Iso8859_1 => (code <= 0xFF).then_some(code as u8),
            Self::Iso8859_9 => match code {
                0x011E => Some(0xD0),
                0x0130 => Some(0xDD),
                0x015E => Some(0xDE),
                0x011F => Some(0xF0),
                0x0131 => Some(0xFD),
                0x015F => Some(0xFE),
                _ if code <= 0xFF => Some(code as u8),
                _ => None,
            },
            Self::Iso8859_15 => match code {
                0x20AC => Some(0xA4),
                0x0160 => Some(0xA6),
                0x0161 => Some(0xA8),
                0x017D => Some(0xB4),
                0x017E => Some(0xB8),
                0x0152 => Some(0xBC),
                0x0153 => Some(0xBD),
                0x0178 => Some(0xBE),
                _ if code <= 0xFF => Some(code as u8),
                _ => None,
            },
        }
    }
}

/// GNU `decode_coding_utf_8` (src/coding.c:1238-1425), as one character per
/// call into [`decode_units`].
///
/// Every continuation byte is a `ONE_MORE_BYTE` (:1358, :1368, :1381, :1396),
/// so a sequence cut by the end of a read leaves `coding->consumed` at its
/// leading byte -- which is what makes the next read complete the character
/// instead of seeing four eight-bit ones.  A leading byte whose continuation
/// bytes are present but wrong is `invalid_code:` and produces exactly one
/// eight-bit character (:1334-1338).
fn decode_via_utf8(bytes: &[u8], eol: DosEolLookahead) -> DecodedSource {
    decode_units_with(bytes, eol, AsciiRuns::Identity, |unit, sink| {
        let b0 = unit.byte()?;
        if b0 < 0x80 {
            sink.push(u32::from(b0), None);
            return Ok(());
        }
        // `(payload bits of the leading byte, how many continuation bytes,
        //   minimum non-overlong code point, maximum code point)`.
        // Mirrors GNU `decode_coding_utf_8` (`src/coding.c:1357-1406`).
        let form = match b0 {
            0xC2..=0xDF => Some((u32::from(b0 & 0x1F), 1, 0x80, 0x7FF)),
            0xE0..=0xEF => Some((u32::from(b0 & 0x0F), 2, 0x800, 0xFFFF)),
            0xF0..=0xF7 => Some((u32::from(b0 & 0x07), 3, 0x1_0000, 0x1F_FFFF)),
            0xF8..=0xFB => Some((
                u32::from(b0 & 0x03),
                4,
                0x20_0000,
                neovm_value::emacs_char::MAX_5_BYTE_CHAR,
            )),
            _ => None,
        };
        let Some((mut code, continuations, min, max)) = form else {
            sink.push_raw(b0);
            return Ok(());
        };
        let mut valid = true;
        for _ in 0..continuations {
            let byte = unit.byte()?;
            if (byte & 0xC0) != 0x80 {
                valid = false;
                break;
            }
            code = (code << 6) | u32::from(byte & 0x3F);
        }
        let is_surrogate = (0xD800..=0xDFFF).contains(&code);
        if valid && (min..=max).contains(&code) && !is_surrogate {
            sink.push(code, None);
            return Ok(());
        }
        invalid_code(unit, sink)
    })
}

/// Decode UTF-8(-emacs) `bytes` directly into Emacs-internal storage bytes
/// (the representation `LispString::from_emacs_bytes` expects).
///
/// This never goes through the Rust-`String` "storage string" with its
/// in-Unicode PUA sentinels, so eight-bit raw bytes
/// become the extended `0x3FFF00+byte` sequence while genuine Private-Use-Area
/// characters (nerd-font glyphs in U+E000..F8FF) keep their real code points —
/// the two can never be confused (issue #131).
///
/// The source is a COMPLETE one here, so a truncated trailing sequence is
/// flushed as eight-bit characters the way GNU's `CODING_MODE_LAST_BLOCK` arm
/// does (src/coding.c:7434-7462); [`decode_via_utf8`] is the door for a source
/// that may still be continued.
fn decode_utf8_to_emacs_bytes(bytes: &[u8]) -> Vec<u8> {
    let decoded = decode_via_utf8(bytes, DosEolLookahead::NotRequired);
    let mut out = decoded.bytes;
    flush_last_block_into(&mut out, &bytes[decoded.consumed.bytes()..]);
    out
}

/// GNU's `CODING_MODE_LAST_BLOCK` arm of `decode_coding`
/// (src/coding.c:7434-7462): the bytes no decoder could consume are appended
/// as characters, an ASCII byte as itself and anything else as the eight-bit
/// character `BYTE8_TO_CHAR (c)`.
fn flush_last_block_into(out: &mut Vec<u8>, tail: &[u8]) {
    let mut buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
    for &byte in tail {
        let code = if byte < 0x80 {
            u32::from(byte)
        } else {
            neovm_value::emacs_char::unibyte_to_char(byte)
        };
        let len = neovm_value::emacs_char::char_string(code, &mut buf);
        out.extend_from_slice(&buf[..len]);
    }
}

/// Prepare raw bytes for utf-8(-emacs) decoding (EOL conversion + optional BOM
/// strip) and decode straight to Emacs storage bytes — the sentinel-free
/// counterpart of the utf-8 arm of [`decode_bytes`].
fn decode_utf8_coding_to_emacs_bytes(
    bytes: &[u8],
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> Vec<u8> {
    let mut prepared = decode_eol_text(bytes, coding_system, eol_conversion);
    if coding_system_consumes_utf8_signature(coding_system)
        && prepared.starts_with(&[0xEF, 0xBB, 0xBF])
    {
        prepared.drain(..3);
    }
    decode_utf8_to_emacs_bytes(&prepared)
}

fn encode_emacs_utf8_codepoint(code: u32, out: &mut Vec<u8>) {
    if code <= 0x7F {
        out.push(code as u8);
    } else if code <= 0x7FF {
        out.push(0xC0 | ((code >> 6) as u8));
        out.push(0x80 | ((code & 0x3F) as u8));
    } else if code <= 0xFFFF {
        out.push(0xE0 | ((code >> 12) as u8));
        out.push(0x80 | (((code >> 6) & 0x3F) as u8));
        out.push(0x80 | ((code & 0x3F) as u8));
    } else if code <= 0x1F_FFFF {
        out.push(0xF0 | (((code >> 18) & 0x07) as u8));
        out.push(0x80 | (((code >> 12) & 0x3F) as u8));
        out.push(0x80 | (((code >> 6) & 0x3F) as u8));
        out.push(0x80 | ((code & 0x3F) as u8));
    } else if code <= 0x3F_FFFF {
        out.push(0xF8 | (((code >> 24) & 0x03) as u8));
        out.push(0x80 | (((code >> 18) & 0x3F) as u8));
        out.push(0x80 | (((code >> 12) & 0x3F) as u8));
        out.push(0x80 | (((code >> 6) & 0x3F) as u8));
        out.push(0x80 | ((code & 0x3F) as u8));
    } else if code <= 0x7FFF_FFFF {
        out.push(0xFC | (((code >> 30) & 0x01) as u8));
        out.push(0x80 | (((code >> 24) & 0x3F) as u8));
        out.push(0x80 | (((code >> 18) & 0x3F) as u8));
        out.push(0x80 | (((code >> 12) & 0x3F) as u8));
        out.push(0x80 | (((code >> 6) & 0x3F) as u8));
        out.push(0x80 | ((code & 0x3F) as u8));
    }
}

fn encode_utf8_emacs_text(s: &str) -> Vec<u8> {
    // For standard UTF-8 strings (which is what we get from as_str()),
    // the Emacs internal encoding for Unicode chars IS UTF-8.
    // Sentinel codepoints are translated back to their raw byte values
    // before encoding.
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let cp = ch as u32;
        // Translate sentinel codepoints back to raw byte values
        if (RAW_BYTE_SENTINEL_MIN..=RAW_BYTE_SENTINEL_MAX).contains(&cp) {
            let byte = (cp - RAW_BYTE_SENTINEL_BASE) as u8;
            out.push(byte);
        } else if (UNIBYTE_BYTE_SENTINEL_MIN..=UNIBYTE_BYTE_SENTINEL_MAX).contains(&cp) {
            let byte = (cp - UNIBYTE_BYTE_SENTINEL_BASE) as u8;
            out.push(byte);
        } else {
            encode_emacs_utf8_codepoint(cp, &mut out);
        }
    }
    out
}

#[doc(hidden)]
pub fn encode_lisp_string(
    s: &neovm_value::heap_types::LispString,
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> Vec<u8> {
    encode_lisp_string_with_default_char(s, coding_system, eol_conversion, None)
}

fn encode_lisp_string_with_default_char(
    s: &neovm_value::heap_types::LispString,
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
    default_char: Option<u32>,
) -> Vec<u8> {
    // The single EOL pass, mirroring GNU `consume_chars` (src/coding.c:7607):
    // convert the SOURCE once, here, above every codec branch, and hand the
    // branches a coding name whose EOL leg is spent.  No branch below can skip
    // EOL conversion because no branch is given the chance to perform it.
    let expanded = expand_source_eol(s, coding_system, eol_conversion);
    encode_lisp_string_eol_spent(
        expanded.as_ref().unwrap_or(s),
        &coding_name_with_eol_spent(coding_system),
        eol_conversion,
        default_char,
    )
}

/// The codec dispatch proper.  Its `coding_system` has already had its EOL leg
/// spent by `encode_lisp_string`, and its source already carries the CR, so
/// nothing here may perform EOL conversion.
fn encode_lisp_string_eol_spent(
    s: &neovm_value::heap_types::LispString,
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
    default_char: Option<u32>,
) -> Vec<u8> {
    if let Some((endian, bom)) = utf16_coding_variant(coding_system) {
        // GNU `encode_coding_utf_16` writes a signature whenever the coding
        // system's `:bom` is not nil (src/coding.c), so the auto `utf-16` -- whose
        // `:bom` is a cons -- writes one too, in its own big-endian order.
        return encode_utf16_lisp_string(
            s,
            endian,
            bom != Utf16Bom::Without,
            default_char.unwrap_or(0x20),
        );
    }

    let family = coding_system_family(coding_system);
    // `utf-8` and `utf-8-emacs` (and `emacs-internal`, which is that family)
    // are not raw-text.  GNU `consume_chars` therefore reads a unibyte source
    // with `multibyte_length(src, src_end, true, true)` (src/coding.c:7666-7676)
    // and `encode_coding_utf_8` writes each `CHAR_BYTE8_P` character as one raw
    // byte (src/coding.c:1456-1459).  Copying the unibyte bytes verbatim left
    // a `C0 80` pair as the two octets 192 128; GNU emits the single byte 128.
    // `encode_utf8_plain` is that consume-and-write.  A signature system still
    // prepends one BOM afterwards (`encode_coding_utf_8` at src/coding.c:1439).
    if matches!(family, CodingFamily::Utf8 | CodingFamily::Utf8Emacs) {
        let mut out = encode_utf8_plain(s);
        if coding_system_prepends_utf8_signature(coding_system)
            && !out.starts_with(&[0xEF, 0xBB, 0xBF])
        {
            let mut with_bom = vec![0xEF, 0xBB, 0xBF];
            with_bom.append(&mut out);
            out = with_bom;
        }
        return out;
    }
    // `prefer-utf-8` and `undecided` select `encode_coding_raw_text`
    // (src/coding.c:5708-5712), which copies each unibyte octet unchanged.
    if matches!(family, CodingFamily::Undecided | CodingFamily::PreferUtf8)
        || is_byte_preserving_coding_system(coding_system)
    {
        return lisp_string_coding_source_bytes(s).into_owned();
    }

    if matches!(
        family,
        CodingFamily::ChineseBig5 | CodingFamily::ChineseBig5Hkscs
    ) && let Some(codec) = legacy_charset_codec(coding_system)
    {
        return codec.encode(s, default_char, true);
    }

    if matches!(
        family,
        CodingFamily::ChineseIso8bit | CodingFamily::ChineseBig5 | CodingFamily::ChineseBig5Hkscs
    ) {
        // The GBK encoder (and the pre-bootstrap Big5 test shape where the
        // charset registry has no Big5 definition yet) operates on Unicode
        // text; decode the LispString's Emacs bytes to a display string.
        let text = neovm_value::emacs_char::to_utf8_lossy(s.as_bytes());
        return encode_string(&text, coding_system, eol_conversion);
    }

    let single_byte_charset = SingleByteCharset::for_coding_system(coding_system);
    let latin_fallback = (default_char.unwrap_or(0x20) & 0xFF) as u8;
    let ascii_fallback = (default_char.unwrap_or(u32::from(b'?')) & 0xFF) as u8;
    let mut out = Vec::with_capacity(s.sbytes());
    let mut push_encoded = |code: u32| {
        if let Some(charset) = single_byte_charset {
            if let Some(byte) = charset.encode_char(code) {
                out.push(byte);
            } else if neovm_value::emacs_char::char_byte8_p(code) {
                out.push(neovm_value::emacs_char::char_to_byte8(code));
            } else {
                // GNU `encode_coding_charset` (`src/coding.c:5648-5649`) emits
                // the low byte of `coding->default_char` (defaults to 0x20).
                out.push(latin_fallback);
            }
            return;
        }
        match family {
            CodingFamily::Ascii => {
                if code <= 0x7F {
                    out.push(code as u8);
                } else if neovm_value::emacs_char::char_byte8_p(code) {
                    // GNU `encode_coding_charset': a raw byte goes out as itself.
                    out.push(neovm_value::emacs_char::char_to_byte8(code));
                } else {
                    out.push(ascii_fallback);
                }
            }
            // Single-byte / codepage coding systems we do not fully model -- notably
            // the Windows ANSI codepages (windows-1252/cp1252/cp437), which
            // `default-file-name-coding-system` is set to on Windows. GNU round-trips
            // ASCII unchanged. The previous empty arm dropped the WHOLE string, so a
            // pure-ASCII input encoded to "" (e.g. make-temp-file-internal returned a
            // bare nonce because its encoded PREFIX came back empty, leaving
            // `org-persist-directory' separator-less and crashing org's load on
            // Windows). Pass ASCII and raw byte8 through; substitute `?` (or
            // `:default-char`) for characters this codec does not model.
            _ => {
                if code <= 0x7F {
                    out.push(code as u8);
                } else if neovm_value::emacs_char::char_byte8_p(code) {
                    out.push(neovm_value::emacs_char::char_to_byte8(code));
                } else {
                    out.push(ascii_fallback);
                }
            }
        }
    };

    for code in coding_source_codepoints(s) {
        push_encoded(code);
    }

    out
}

/// Resolve a Big5-family coding-system NAME to the same typed codec the
/// context-driven path uses. Legacy byte/string helpers only have a name; the
/// charset maps themselves still come from the charset registry.
fn legacy_charset_codec(coding_system: &str) -> Option<CharsetCodec> {
    match coding_system_family(coding_system) {
        CodingFamily::ChineseBig5 => {
            Big5CharsetList::new(&[intern("ascii"), intern("big5")]).map(CharsetCodec::Big5)
        }
        CodingFamily::ChineseBig5Hkscs => {
            let charsets = vec![intern("ascii"), intern("big5-hkscs")];
            if charsets
                .iter()
                .all(|&charset| crate::emacs_core::charset::charset_decoder(charset).is_some())
            {
                OrderedCharsetList::new(charsets).map(CharsetCodec::Ordered)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Decode through a Big5-family [`CharsetCodec`] for the legacy entry points
/// that carry a coding-system name instead of a `ResolvedCodecs`.
fn decode_legacy_charset_source(
    bytes: &[u8],
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> Option<DecodedSource> {
    let codec = legacy_charset_codec(coding_system)?;
    // These helpers spend the EOL leg on the raw source before the codec, as
    // GNU `decode_eol` runs after decoding but only ASCII CR/LF bytes are
    // affected; pass NotRequired so the codec does not look ahead twice.
    let bytes = decode_eol_text(bytes, coding_system, eol_conversion);
    let mut decoded = codec.decode(&bytes, DosEolLookahead::NotRequired);
    flush_last_block_into(&mut decoded.bytes, &bytes[decoded.consumed.bytes()..]);
    Some(decoded)
}

/// [`decode_legacy_charset_source`] for callers that already spent the EOL leg.
fn decode_legacy_charset_source_eol_spent(
    bytes: &[u8],
    coding_system: &str,
) -> Option<DecodedSource> {
    let codec = legacy_charset_codec(coding_system)?;
    let mut decoded = codec.decode(bytes, DosEolLookahead::NotRequired);
    flush_last_block_into(&mut decoded.bytes, &bytes[decoded.consumed.bytes()..]);
    Some(decoded)
}

// ---------------------------------------------------------------------------
// Encoding conversion
// ---------------------------------------------------------------------------

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// Encode a string to bytes using the specified coding system.
/// Currently only UTF-8 is supported.
pub(crate) fn encode_string(
    s: &str,
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> Vec<u8> {
    let eol_text = expand_source_eol_text(s, coding_system, eol_conversion);
    if let Some((endian, bom)) = utf16_coding_variant(coding_system) {
        return encode_utf16_text(&eol_text, endian, bom != Utf16Bom::Without);
    }

    if let Some(charset) = SingleByteCharset::for_coding_system(coding_system) {
        return eol_text
            .chars()
            .map(|ch| {
                // GNU substitutes a space (0x20) for unencodable characters in
                // Latin charset coding systems.
                charset.encode_char(ch as u32).unwrap_or(b' ')
            })
            .collect();
    }

    if let Some(codec) = legacy_charset_codec(coding_system) {
        let source = neovm_value::heap_types::LispString::from_emacs_bytes(eol_text.into_bytes());
        return codec.encode(&source, None, true);
    }

    match coding_system_family(coding_system) {
        CodingFamily::Utf8 | CodingFamily::Utf8Emacs => encode_utf8_emacs_text(&eol_text),
        CodingFamily::ChineseBig5 | CodingFamily::ChineseBig5Hkscs => {
            let (encoded, _, _) = BIG5.encode(&eol_text);
            encoded.into_owned()
        }
        CodingFamily::ChineseIso8bit => {
            let (encoded, _, _) = GBK.encode(&eol_text);
            encoded.into_owned()
        }
        CodingFamily::Ascii => eol_text
            .chars()
            .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
            .collect(),
        _ => eol_text.as_bytes().to_vec(), // default to UTF-8
    }
}

/// Decode bytes to a string using the specified coding system.
/// Currently only UTF-8 is supported.
#[doc(hidden)]
pub fn decode_bytes(
    bytes: &[u8],
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> String {
    if let Some((endian, bom)) = utf16_coding_variant(coding_system) {
        return decode_utf16_bytes(bytes, endian, bom);
    }

    let mut bytes = decode_eol_text(bytes, coding_system, eol_conversion);
    if coding_system_consumes_utf8_signature(coding_system)
        && bytes.starts_with(&[0xEF, 0xBB, 0xBF])
    {
        bytes.drain(..3);
    }
    if let Some(charset) = SingleByteCharset::for_coding_system(coding_system) {
        return bytes
            .iter()
            .map(|&byte| charset.decode_byte(byte))
            .collect();
    }

    if let Some(decoded) = decode_legacy_charset_source_eol_spent(&bytes, coding_system) {
        return neovm_value::emacs_char::to_utf8_lossy(&decoded.bytes);
    }

    match coding_system_family(coding_system) {
        CodingFamily::Utf8 | CodingFamily::Utf8Emacs => {
            // `decode_bytes` is the lossy `String` boundary; the faithful,
            // byte-exact path is `decode_bytes_to_lisp_string` /
            // `decode_bytes_emacs`, which never touch this arm (issue #131).
            // Non-Unicode Emacs bytes collapse to U+FFFD here, so do NOT route
            // any reader/source path through this — they use the LispString
            // reader instead.
            neovm_value::emacs_char::to_utf8_lossy(&decode_utf8_to_emacs_bytes(&bytes))
        }
        CodingFamily::ChineseBig5 | CodingFamily::ChineseBig5Hkscs => {
            let (decoded, _, _) = BIG5.decode(&bytes);
            decoded.into_owned()
        }
        CodingFamily::ChineseIso8bit => {
            let (decoded, _, _) = GBK.decode(&bytes);
            decoded.into_owned()
        }
        CodingFamily::Ascii => bytes
            .iter()
            .map(|&b| if b < 128 { b as char } else { '?' })
            .collect(),
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// Decode `bytes` under `coding_system` directly to canonical Emacs internal
/// bytes (issue #131) — never through the in-Unicode "storage string". UTF-8
/// uses the sentinel-free decoder (eight-bit -> 0x3FFF00+ extended, real PUA
/// glyphs keep their code points); the other families decode to real Unicode
/// text whose UTF-8 already IS the Emacs internal encoding.
pub(crate) fn decode_bytes_emacs(
    bytes: &[u8],
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> Vec<u8> {
    if matches!(
        coding_system_family(coding_system),
        CodingFamily::Utf8 | CodingFamily::Utf8Emacs
    ) {
        return decode_utf8_coding_to_emacs_bytes(bytes, coding_system, eol_conversion);
    }
    if is_byte_preserving_coding_system(coding_system) {
        // `binary`/`no-conversion`/`raw-text*` perform NO character-code
        // conversion: GNU's `setup_coding_system` gives them
        // `decode_coding_raw_text`, which copies the source bytes and (with
        // `dst_multibyte`) turns every byte >= 0x80 into an eight-bit
        // character (src/coding.c, `decode_coding_raw_text`).  Routing them
        // through `decode_bytes` instead would hand the bytes to
        // `String::from_utf8_lossy`, which silently *decodes* well-formed
        // UTF-8 — the very conversion the caller asked us not to do.  The EOL
        // half of the coding system still applies, because GNU runs
        // `decode_eol` after every decoder.
        return neovm_value::emacs_char::str_to_multibyte(&decode_eol_text(
            bytes,
            coding_system,
            eol_conversion,
        ));
    }
    if let Some(decoded) = decode_legacy_charset_source(&bytes, coding_system, eol_conversion) {
        return decoded.bytes;
    }
    decode_bytes(bytes, coding_system, eol_conversion).into_bytes()
}

#[doc(hidden)]
pub fn decode_bytes_to_lisp_string(
    bytes: &[u8],
    coding_system: &str,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> neovm_value::heap_types::LispString {
    neovm_value::heap_types::LispString::from_emacs_bytes(decode_bytes_emacs(
        bytes,
        coding_system,
        eol_conversion,
    ))
}

fn is_byte_preserving_coding_system(coding_system: &str) -> bool {
    matches!(
        coding_system,
        "binary" | "no-conversion" | "raw-text" | "raw-text-unix" | "raw-text-dos" | "raw-text-mac"
    )
}

/// The byte sequence a coding operation consumes from a Lisp string.
///
/// A unibyte string already stores exactly the bytes GNU's `SDATA` exposes, so
/// the common process/file-output conversion borrows them; only multibyte
/// internal text needs the byte8 un-representation, which is materialized
/// once. Callers that publish a new Lisp string ask for the owned form, paying
/// exactly the copy the result object needs and nothing for detection,
/// length-only or read-only consumers.
#[derive(Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum CodingSourceBytes<'a> {
    /// The string's own payload: nothing was copied.
    Borrowed(&'a [u8]),
    /// Internal multibyte text converted to its unibyte source form.
    Converted(Vec<u8>),
}

impl<'a> CodingSourceBytes<'a> {
    #[inline]
    pub(crate) fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Borrowed(bytes) => bytes,
            Self::Converted(bytes) => bytes,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn len(&self) -> usize {
        self.as_bytes().len()
    }

    /// The owned form, for a consumer that must retain or publish the bytes.
    #[inline]
    pub(crate) fn into_owned(self) -> Vec<u8> {
        match self {
            Self::Borrowed(bytes) => bytes.to_vec(),
            Self::Converted(bytes) => bytes,
        }
    }
}

impl std::ops::Deref for CodingSourceBytes<'_> {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_bytes()
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn lisp_string_coding_source_bytes(
    s: &neovm_value::heap_types::LispString,
) -> CodingSourceBytes<'_> {
    if s.is_multibyte() {
        CodingSourceBytes::Converted(neovm_value::emacs_char::str_as_unibyte(s.as_bytes()))
    } else {
        CodingSourceBytes::Borrowed(s.as_bytes())
    }
}

fn charset_property_runs(
    text: &str,
    charset: &str,
    source_charset_decodes_ascii: bool,
) -> Vec<StringTextPropertyRun> {
    let mut char_count = 0usize;
    let mut first_non_ascii = None;
    for (idx, ch) in text.chars().enumerate() {
        if first_non_ascii.is_none() && (ch as u32) > 0x7f {
            first_non_ascii = Some(idx);
        }
        char_count = idx + 1;
    }

    if char_count == 0 {
        return Vec::new();
    }
    // GNU `decode_coding_charset` (`src/coding.c:5470-5593`) + `produce_charset`
    // (`src/coding.c:7252-7261`) records the charset selected by the decoder for
    // every decoded character, not a property inferred from the resulting Unicode
    // scalar. Every byte in an ISO-8859 coding, including pure ASCII once the
    // identity fast path is bypassed (e.g. CRLF/CR EOL conversion or a buffer
    // destination), is decoded by that ISO charset and receives `(charset NAME)`.
    let start = if source_charset_decodes_ascii {
        0
    } else if let Some(first_non_ascii) = first_non_ascii {
        first_non_ascii
    } else {
        return Vec::new();
    };

    vec![StringTextPropertyRun {
        start,
        end: char_count,
        plist: Value::list(vec![Value::symbol("charset"), coding_symbol_value(charset)]),
    }]
}

// ---------------------------------------------------------------------------
// Byte/char position conversion
// ---------------------------------------------------------------------------

/// Convert character position to byte position in a UTF-8 string.
pub fn char_to_byte_pos(s: &str, char_pos: usize) -> usize {
    s.char_indices()
        .nth(char_pos)
        .map(|(byte_pos, _)| byte_pos)
        .unwrap_or(s.len())
}

/// Convert byte position to character position in a UTF-8 string.
pub fn byte_to_char_pos(s: &str, byte_pos: usize) -> usize {
    s[..byte_pos.min(s.len())].chars().count()
}

// ---------------------------------------------------------------------------
// Glyphless character representation
// ---------------------------------------------------------------------------

#[cfg(test)]
/// How to display a glyphless (control/non-printable) character.
pub(crate) fn glyphless_char_display(c: char) -> String {
    let cp = c as u32;
    if cp < 0x20 {
        format!("^{}", (cp + 0x40) as u8 as char)
    } else if cp == 0x7f {
        "^?".to_string()
    } else if cp < 0x100 {
        format!("\\{:03o}", cp)
    } else if cp < 0x10000 {
        format!("\\u{:04X}", cp)
    } else {
        format!("\\U{:08X}", cp)
    }
}

// ---------------------------------------------------------------------------
// Builtins
// ---------------------------------------------------------------------------

use neovm_value::error::{EvalResult, signal};

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn known_coding_system(name: &str) -> bool {
    crate::emacs_core::coding::is_builtin_coding_system(name)
}

#[cfg(any(test, feature = "test-support"))]
fn validate_coding_system(
    name: &str,
    arg: Value,
    known: impl FnOnce(&str) -> bool,
) -> Result<(), neovm_value::error::Flow> {
    if known(name) {
        Ok(())
    } else {
        Err(signal(LispCondition::CodingSystemError, vec![arg]))
    }
}

fn coding_string_nocopy(args: &[Value]) -> bool {
    args.get(2).is_some_and(|value| value.is_truthy())
}

#[cfg(any(test, feature = "test-support"))]
fn coding_string_trivial_ascii_nocopy(bytes: &[u8], coding: &str, encode: bool) -> bool {
    if !bytes.is_ascii() {
        return false;
    }
    if encode && bytes.contains(&b'\n') {
        return false;
    }
    if !encode && bytes.contains(&b'\r') {
        return false;
    }
    is_byte_preserving_coding_system(coding)
        || matches!(
            coding_system_family(coding),
            CodingFamily::Utf8
                | CodingFamily::Utf8Emacs
                | CodingFamily::IsoLatin1
                | CodingFamily::IsoLatin5
                | CodingFamily::IsoLatin9
                | CodingFamily::Ascii
                | CodingFamily::Undecided
                | CodingFamily::PreferUtf8
        )
}

fn copy_lisp_string_value(value: Value) -> Result<Value, neovm_value::error::Flow> {
    let string = value.as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), value],
        )
    })?;
    Ok(Value::heap_string(string.clone()))
}

fn context_coding_name<H: TextHost>(
    ctx: &H,
    coding_arg: Value,
) -> Result<RuntimeCodingSystem, neovm_value::error::Flow> {
    let symbol = if coding_arg.is_nil() {
        intern("no-conversion")
    } else {
        coding_arg.as_symbol_id(ctx.symbol_mode()).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), coding_arg],
            )
        })?
    };
    let coding = RuntimeCodingSystem::from_symbol(symbol);
    if ctx.coding_systems().registered_coding(coding).is_none() {
        return Err(signal(LispCondition::CodingSystemError, vec![coding_arg]));
    }
    Ok(coding)
}

fn coding_region_destination(
    arg: Option<Value>,
    mode: neovm_value::tagged::SymbolMode,
) -> Result<Option<Option<neovm_edit::buffer::BufferId>>, neovm_value::error::Flow> {
    let Some(value) = arg else {
        return Ok(Some(None));
    };
    if value.is_nil() {
        return Ok(Some(None));
    }
    if mode.unwrap(value).is_t() {
        return Ok(None);
    }
    if let Some(buffer_id) = value.as_buffer_id() {
        Ok(Some(Some(buffer_id)))
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("bufferp"), value],
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CodingDirection {
    Encode,
    Decode,
}

/// Which of GNU's two entries into the conversion engine a call arrives by.
///
/// `code_convert_string` (src/coding.c:9578) -- the one behind
/// `encode-coding-string` and `decode-coding-string` -- opens with an identity
/// fast path (src/coding.c:9609-9628) that returns the string WITHOUT running
/// `decode_coding_object` at all, and records the ARGUMENT's coding system in
/// `last-coding-system-used` rather than the one the conversion would have
/// resolved to.  File text I/O has a distinct entry: `insert-file-contents`
/// calls `decode_coding_gap` / `decode_coding_object` itself (src/fileio.c), so
/// it always converts and always reports the resolved subsidiary.
///
/// The difference is measurable and is not about the text.  Under GNU 31.0.90,
/// decoding the ASCII text `"a\nb\n"` as `undecided` leaves
/// `last-coding-system-used' at `undecided' through `decode-coding-string' and
/// at `undecided-unix' through `insert-file-contents' or a BUFFER destination.
/// Naming the entry makes that a match arm rather than something a shared
/// helper has to guess from its arguments.
/// Which of GNU's conversion entry points this call IS.
///
/// It answers two questions that are decided by the entry and not by the
/// coding system: whether the identity fast path exists, and WHERE
/// `detect_coding` runs -- at this entry, and if so with what
/// `CODING_MODE_LAST_BLOCK`, or before the call arrived at all.  The four
/// variants are four named C functions, because GNU gives them different
/// answers and every difference is observable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CodingEntry {
    /// GNU `code_convert_string` (src/coding.c:9580): the identity fast path is
    /// available, and the flag is raised at :9606 before the conversion.
    CodeConvertString,
    /// GNU filename conversion uses `code_convert_string` with NOCOPY and
    /// NORECORD (coding.c:10425-10428). It keeps the identity fast path but
    /// does not write last-coding-system-used.
    CodeConvertStringNoRecord,
    /// GNU `code_convert_region` (src/coding.c:9455): no identity fast path,
    /// flag raised at :9480 before the conversion.
    CodeConvertRegion,
    /// GNU `decode_coding_gap` (src/coding.c:7905) and its encode twin, which
    /// file I/O reaches.  No identity fast path, and -- the part that is easy to
    /// miss -- detection runs at :7927-7928 BEFORE `coding->mode |=
    /// CODING_MODE_LAST_BLOCK` at :8009.
    FileGap,
    /// GNU `decode_coding_object` reached through the `decode_coding_c_string`
    /// macro (src/coding.h:750-755) from the three subprocess doors:
    /// `read_and_insert_process_output` (src/process.c:6502),
    /// `read_and_dispose_of_process_output`'s filter branch (:6562) and
    /// `Fcall_process` (src/callproc.c:856).  All three are literally the same
    /// call, which is why there is one arm here and not three.
    ///
    /// No identity fast path: that belongs to `code_convert_string` and to
    /// nobody else (:9609-9628), so a `vietnamese-viqr` process read runs its
    /// `:post-read-conversion` where the same bytes through
    /// `decode-coding-string` do not.
    ///
    /// Detection has ALREADY run when a call arrives here, and that is the one
    /// place this port's shape differs from GNU's rather than mirrors it.  GNU
    /// decodes with the decoder deciding for itself how many trailing bytes it
    /// could not consume (`coding->carryover_bytes`); here the read boundary is
    /// computed from the coding system's NAME before the bytes are handed over,
    /// so the name has to be settled first.  Detection therefore happens at the
    /// read, through the same `detected_coding_name` this function would have
    /// called, and running it a SECOND time here -- on the prefix rather than on
    /// the whole read, which are different bytes -- is exactly the class of
    /// second-copy bug this chain keeps finding.
    ProcessRun,
    ProcessSend(ProcessPreWriteStage),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcessPreWriteStage {
    Pending,
    Prepared,
}

/// Where `detect_coding` runs for a call, and with which
/// `CODING_MODE_LAST_BLOCK` if it runs here.
///
/// GNU asks `if (CODING_REQUIRE_DETECTION (coding)) detect_coding (coding);`
/// exactly once per conversion (src/coding.c:8129-8130).  Making the answer an
/// enum rather than a bare `SourceBlock` is what stops a door from detecting
/// twice: `AlreadyRun` has no `SourceBlock` to offer, so there is no flag to
/// pass to a second detector call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EntryDetection {
    /// `CODING_REQUIRE_DETECTION` still holds when this entry reaches
    /// `decode_coding_object`, so the detector runs here, with the flag in the
    /// state this entry left it.
    Here(crate::emacs_core::coding::SourceBlock),
    /// The caller has already run `detect_coding` for this conversion and the
    /// answer is in the coding system's name.
    AlreadyRun,
}

impl CodingEntry {
    /// GNU's identity fast path is `code_convert_string`'s alone
    /// (src/coding.c:9609-9628); nothing else has one.
    fn has_identity_fast_path(self) -> bool {
        matches!(
            self,
            Self::CodeConvertString | Self::CodeConvertStringNoRecord
        )
    }

    /// `CODING_MODE_LAST_BLOCK` as `detect_coding` sees it at this entry.
    ///
    /// A file is a complete source in every sense that matters to a reader, and
    /// yet GNU detects it as though more bytes were coming, because
    /// `decode_coding_gap` simply has not raised the flag yet when it calls
    /// `detect_coding`.  That is not a subtlety without consequences -- it is
    /// the difference between `utf-8` and `iso-latin-1` for any file whose last
    /// character is a truncated multibyte sequence.  Measured under GNU Emacs
    /// 31.0.90 on the four bytes `c a f <c3>`:
    ///
    /// ```elisp
    /// (decode-coding-string "caf\303" 'undecided)   ; => iso-latin-1, four bytes kept
    /// ;; the same four bytes in a file, insert-file-contents
    /// ;; => utf-8, and the orphan <c3> lands as the eight-bit character 4194243
    /// ```
    ///
    /// A subprocess read answers `AlreadyRun`: its flag was spent at the read,
    /// where GNU raises it only at EOF (src/process.c:6321), and it was spent
    /// on the carryover PLUS this read rather than on the prefix that survives
    /// the read boundary.
    fn detection(self) -> EntryDetection {
        match self {
            Self::CodeConvertString | Self::CodeConvertStringNoRecord | Self::CodeConvertRegion => {
                EntryDetection::Here(crate::emacs_core::coding::SourceBlock::Last)
            }
            Self::FileGap => EntryDetection::Here(crate::emacs_core::coding::SourceBlock::More),
            Self::ProcessRun | Self::ProcessSend(_) => EntryDetection::AlreadyRun,
        }
    }

    fn reports_coding_result(self) -> bool {
        !matches!(self, Self::ProcessSend(_) | Self::CodeConvertStringNoRecord)
    }
}

/// How `write-region` writes a carriage return
/// (GNU `CODING_MODE_SELECTIVE_DISPLAY`).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CarriageReturn {
    /// As it is.
    Literal,
    /// As a newline, because `selective-display` is t in the buffer: the
    /// carriage return only hides the line after it.
    HiddenNewline,
}

/// Whether an encoding operation owns the end of the input stream.
///
/// GNU sets `CODING_MODE_LAST_BLOCK` for string and region conversion, but
/// deliberately leaves it clear while `write-region` feeds text to `e_write`.
/// Stateful encoders such as ISO-2022 use that distinction to decide whether
/// to emit a final reset sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EncodingBoundary {
    CompleteText,
    FileRegion(CarriageReturn),
    /// GNU `send_process` does not finish its coding stream after a write.
    ProcessChunk {
        process: neovm_value::heap_types::ProcessId,
    },
}

impl EncodingBoundary {
    fn owns_end_of_stream(self) -> bool {
        matches!(self, Self::CompleteText)
    }
}

impl CodingDirection {
    fn string_function_name(self) -> &'static str {
        match self {
            Self::Encode => "encode-coding-string",
            Self::Decode => "decode-coding-string",
        }
    }

    fn region_function_name(self) -> &'static str {
        match self {
            Self::Encode => "encode-coding-region",
            Self::Decode => "decode-coding-region",
        }
    }

    fn is_encode(self) -> bool {
        matches!(self, Self::Encode)
    }

    /// The edit-side role for a gap insert into another buffer.
    ///
    /// `CodingDirection` stays in this crate. The buffer lease only needs to
    /// know which coding.c entry is inserting.
    fn gap_role(self) -> neovm_edit::emacs_core::editfns::CodingGapRole {
        match self {
            Self::Encode => neovm_edit::emacs_core::editfns::CodingGapRole::Encode,
            Self::Decode => neovm_edit::emacs_core::editfns::CodingGapRole::Decode,
        }
    }
}

/// Convert the text of a buffer region through the same context-aware codec
/// the string functions use, so `encode-coding-region` / `decode-coding-region`
/// support every coding system `encode-coding-string` / `decode-coding-string`
/// do (euc-jp/shift_jis/iso-2022-jp and the other dedicated codecs).  GNU's
/// `code_convert_region` and `code_convert_string` share the same
/// `encode_coding_object`/`decode_coding_object` engine; this restores that
/// shared path.  The standalone `encode_lisp_string` / `decode` fallbacks below
/// only know the UTF-8 / single-byte / Big5 families and silently drop CJK text
/// for the charset/ISO-2022 codings.
fn transformed_region_string_in_context<H: TextHost>(
    ctx: &mut H,
    source: neovm_value::heap_types::LispString,
    coding: RuntimeCodingSystem,
    direction: CodingDirection,
    target_multibyte: bool,
    destination: Option<mule_destination::Request>,
    defer_post_read: bool,
) -> Result<
    (
        Value,
        Option<i64>,
        Option<mule_destination::Written>,
        Option<SymId>,
        Option<SymId>,
    ),
    neovm_value::error::Flow,
> {
    // Destination nil => the codec returns the converted string, which
    // `builtin_coding_region` carries back into the region.  The ENTRY is still
    // `code_convert_region`, not `code_convert_string`: GNU's region function
    // (src/coding.c:9455-9502) has no identity fast path and always records the
    // resolved `CODING_ID_NAME (coding.id)` (:9497), which is why
    // `(decode-coding-region ... 'undecided)` over `"a\nb\n"` reports
    // `undecided-unix' where `decode-coding-string' reports `undecided'.
    //
    // Thread `target_multibyte` onto `CodingRun` (GNU `coding->dst_multibyte`,
    // src/coding.c:8155-8156) so `:post-read-conversion` hooks run in a unibyte
    // temp buffer when decoding into a unibyte region destination, and carry
    // back GNU's post-hook `coding->produced_char` (`:8194`).
    let mut run = CodingRun::complete_source().with_dst_multibyte(target_multibyte);
    run.defer_post_read = defer_post_read;
    run.mule_destination = destination.map(MuleDestination::Requested);
    let result = builtin_coding_string_in_context(
        ctx,
        &[
            Value::heap_string(source),
            Value::from_sym_id(coding.symbol()),
            Value::NIL,
            Value::NIL,
        ],
        direction,
        EncodingBoundary::CompleteText,
        CodingEntry::CodeConvertRegion,
        &mut run,
    )?;
    let written = match run.mule_destination.take() {
        Some(MuleDestination::Written(written)) => Some(*written),
        _ => None,
    };
    Ok((
        result,
        run.produced_chars(),
        written,
        run.deferred_post_read.take(),
        run.take_region_result(),
    ))
}

fn publish_region_coding_result<H: TextHost>(ctx: &mut H, symbol: Option<SymId>) {
    // coding.c:9496. One write, after the object function's hooks.
    if let Some(symbol) = symbol {
        ctx.set_variable_by_name("last-coding-system-used", Value::from_sym_id(symbol));
    }
}

fn insert_coding_result<H, After>(
    ctx: &mut H,
    buffer_id: neovm_edit::buffer::BufferId,
    text: Value,
    role: neovm_edit::emacs_core::editfns::CodingGapRole,
    after_change: After,
) -> Result<(), neovm_value::error::Flow>
where
    H: TextHost,
    After: FnOnce(
        &mut H,
        neovm_edit::buffer::TextPositionAnchor,
    ) -> Result<(), neovm_value::error::Flow>,
{
    // GNU `decode_coding_object`/`encode_coding_object` set `coding->dst_multibyte`
    // from the destination buffer's `enable-multibyte-characters` (coding.c:8144-8145),
    // and `produce_chars` writes internal UTF-8 bytes for normal characters and
    // raw bytes for `CHAR_BYTE8_P` characters when inserting into a unibyte buffer
    // (coding.c:7060-7064). Reconcile here so every buffer destination caller
    // (`decode-coding-string`, `encode-coding-string`, `decode-coding-region`,
    // `encode-coding-region`) shares one seam.
    //
    // `text` is the converted heap string as a Lisp `Value`; the caller keeps it
    // rooted for this call. Building `stored` copies it, and the lease roots
    // that copy across the before-change hooks.
    let target_multibyte = ctx
        .buffers()
        .get(buffer_id)
        .ok_or_else(|| signal("error", vec![Value::string("Selecting deleted buffer")]))?
        .get_multibyte();
    let stored = {
        let source = text.as_lisp_string().ok_or_else(|| {
            signal(
                neovm_value::error::LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), text],
            )
        })?;
        coding_result_for_buffer_multibyte(source, target_multibyte)
    };
    // Gap insert: hooks see BEG = END = the post-callback point, after-change
    // runs with point still there, and an empty result still notifies.
    neovm_edit::emacs_core::editfns::ModificationLease::insert_coding_gap(
        ctx,
        buffer_id,
        Value::heap_string(stored),
        role,
        after_change,
    )
}

fn coding_string_destination(
    arg: Option<Value>,
    mode: neovm_value::tagged::SymbolMode,
) -> Result<Option<neovm_edit::buffer::BufferId>, neovm_value::error::Flow> {
    let Some(value) = arg else {
        return Ok(None);
    };
    if value.is_nil() || mode.unwrap(value).is_t() {
        return Ok(None);
    }
    value.as_buffer_id().map(Some).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("bufferp"), value],
        )
    })
}

/// One `:coding-type charset` coding system's ordered `:charset-list`.
///
/// GNU rejects an empty list at `define-coding-system` time
/// (`src/coding.c:11122-11165`), so the wrapper carries that invariant and
/// callers do not have to re-check emptiness.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OrderedCharsetList(Vec<SymId>);

impl OrderedCharsetList {
    fn new(charsets: Vec<SymId>) -> Option<Self> {
        (!charsets.is_empty()).then_some(Self(charsets))
    }

    fn as_slice(&self) -> &[SymId] {
        &self.0
    }
}

/// The two charsets of a `:coding-type big5` coding system, in GNU order:
/// a dimension-1 roman charset and the dimension-2 Big5 charset.
///
/// GNU `define-coding-system` validates exactly these dimensions
/// (`src/coding.c:11376-11395`); keeping the roles in distinct fields means
/// the decoder and encoder cannot accidentally swap them or fall back to a
/// single flat charset list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Big5CharsetList {
    charsets: [SymId; 2],
}

impl Big5CharsetList {
    fn new(charsets: &[SymId]) -> Option<Self> {
        let [roman, big5] = charsets else {
            return None;
        };
        if crate::emacs_core::charset::charset_dimension_by_sym(*roman)? != 1
            || crate::emacs_core::charset::charset_dimension_by_sym(*big5)? != 2
        {
            return None;
        }
        Some(Self {
            charsets: [*roman, *big5],
        })
    }

    fn roman(self) -> SymId {
        self.charsets[0]
    }

    fn big5(self) -> SymId {
        self.charsets[1]
    }

    fn as_slice(&self) -> &[SymId] {
        &self.charsets
    }
}

/// A validated Big5 leading byte, GNU `decode_coding_big5`'s
/// `0xA1 <= c <= 0xFE` (`src/coding.c:4833-4836`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Big5Lead(u8);

impl Big5Lead {
    fn parse(byte: u8) -> Option<Self> {
        (0xA1..=0xFE).contains(&byte).then_some(Self(byte))
    }

    fn byte(self) -> u8 {
        self.0
    }
}

/// A valid two-byte Big5 code: a [`Big5Lead`] followed by a trailing byte in
/// `0x40..=0x7E` or `0xA1..=0xFE` (`src/coding.c:4837-4839`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Big5Code(u16);

impl Big5Code {
    fn parse(lead: Big5Lead, trail: u8) -> Option<Self> {
        let valid_trail = (0x40..=0x7E).contains(&trail) || (0xA1..=0xFE).contains(&trail);
        valid_trail.then(|| Self((u16::from(lead.byte()) << 8) | u16::from(trail)))
    }

    fn bytes(self) -> [u8; 2] {
        self.0.to_be_bytes()
    }
}

/// Which charset of a `big5` coding system encoded a character
/// (`encode_coding_big5`, `src/coding.c:5039-5054`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Big5CharsetRole {
    Roman,
    Big5,
}

/// The byte-oriented codecs for `:coding-type charset` and `:coding-type big5`
/// (`setup_coding_system`, `src/coding.c:5765-5855`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum CharsetCodec {
    /// `decode_coding_charset` / `encode_coding_charset` over an ordered list.
    Ordered(OrderedCharsetList),
    /// `decode_coding_big5` / `encode_coding_big5` with a fixed byte grammar.
    Big5(Big5CharsetList),
}

impl CharsetCodec {
    fn resolve<H: TextHost>(
        ctx: &H,
        coding: RuntimeCodingSystem,
        for_encode: bool,
    ) -> Option<Self> {
        let view = ctx.coding_systems().registered_coding(coding)?;
        let info = view.attrs();
        match resolve_sym(info.coding_type) {
            "charset" => {
                if info.charset_list.is_empty() {
                    return None;
                }
                // GNU's single-byte charset systems have their own fallback.
                if matches!(native_fallback(view), NativeFallback::SingleByte(_)) {
                    return None;
                }
                if for_encode && info.charset_list.as_slice() == [intern("ascii")] {
                    return None;
                }
                OrderedCharsetList::new(info.charset_list.clone()).map(Self::Ordered)
            }
            "big5" => Big5CharsetList::new(&info.charset_list).map(Self::Big5),
            _ => None,
        }
    }

    fn charsets(&self) -> &[SymId] {
        match self {
            Self::Ordered(list) => list.as_slice(),
            Self::Big5(big5) => big5.as_slice(),
        }
    }

    fn decode(&self, bytes: &[u8], eol: DosEolLookahead) -> DecodedSource {
        match self {
            Self::Ordered(list) => decode_via_charset_list(bytes, list.as_slice(), eol),
            Self::Big5(big5) => decode_via_big5(bytes, *big5, eol),
        }
    }

    fn encode(
        &self,
        s: &neovm_value::heap_types::LispString,
        default_char: Option<u32>,
        ascii_compatible: bool,
    ) -> Vec<u8> {
        match self {
            Self::Ordered(list) => {
                encode_via_charset_list(s, list.as_slice(), default_char, ascii_compatible)
            }
            Self::Big5(big5) => encode_via_big5(s, *big5, default_char, ascii_compatible),
        }
    }
}

/// Encode `s` through GNU `encode_coding_charset` (src/coding.c:5594-5657):
/// ASCII is emitted directly when the coding system is ASCII-compatible, raw
/// eight-bit bytes go out as themselves, and every other character is emitted
/// as the big-endian bytes of the first charset in the list that encodes it.
/// Unencodable characters emit the low byte of `coding->default_char`.
fn encode_via_charset_list(
    s: &neovm_value::heap_types::LispString,
    charset_list: &[SymId],
    default_char: Option<u32>,
    ascii_compatible: bool,
) -> Vec<u8> {
    let dc = default_char.unwrap_or(0x20);
    let mut out = Vec::with_capacity(s.sbytes());
    let emit_from_charsets = |code: i64, out: &mut Vec<u8>| -> bool {
        for &charset in charset_list {
            if let Some(bytes) =
                crate::emacs_core::charset::charset_encode_char_bytes(charset, code)
            {
                out.extend(bytes);
                return true;
            }
        }
        false
    };
    for code in coding_source_codepoints(s) {
        if ascii_compatible && code < 0x80 {
            out.push(code as u8);
            continue;
        }
        // GNU `encode_coding_charset': a raw 8-bit byte goes out as itself.
        if neovm_value::emacs_char::char_byte8_p(code) {
            out.push(neovm_value::emacs_char::char_to_byte8(code));
            continue;
        }
        if !emit_from_charsets(i64::from(code), &mut out) {
            out.push((dc & 0xFF) as u8);
        }
    }
    out
}

/// Encode `s` through GNU `encode_coding_big5` (src/coding.c:4992-5059).
///
/// Unlike the generic charset encoder, the coding type fixes the two charset
/// roles: the dimension-1 roman charset emits `(code & 0x7F)` as one byte, the
/// dimension-2 Big5 charset emits `(code >> 8, code & 0xFF)`, and an
/// unencodable character first re-encodes `coding->default_char` through the
/// same two charsets.
fn encode_via_big5(
    s: &neovm_value::heap_types::LispString,
    charsets: Big5CharsetList,
    default_char: Option<u32>,
    ascii_compatible: bool,
) -> Vec<u8> {
    let dc = default_char.unwrap_or(0x20);
    let mut out = Vec::with_capacity(s.sbytes());
    let select_charset = |code: i64| -> Option<(Big5CharsetRole, i64)> {
        if let Some(encoded) =
            crate::emacs_core::charset::charset_encode_char(charsets.roman(), code)
        {
            return Some((Big5CharsetRole::Roman, encoded));
        }
        crate::emacs_core::charset::charset_encode_char(charsets.big5(), code)
            .map(|encoded| (Big5CharsetRole::Big5, encoded))
    };
    for code in coding_source_codepoints(s) {
        if ascii_compatible && code < 0x80 {
            out.push(code as u8);
            continue;
        }
        if neovm_value::emacs_char::char_byte8_p(code) {
            out.push(neovm_value::emacs_char::char_to_byte8(code));
            continue;
        }
        let selected = select_charset(i64::from(code)).or_else(|| select_charset(i64::from(dc)));
        match selected {
            Some((Big5CharsetRole::Big5, encoded)) => {
                out.push((encoded >> 8) as u8);
                out.push((encoded & 0xFF) as u8);
            }
            Some((Big5CharsetRole::Roman, encoded)) => out.push((encoded & 0x7F) as u8),
            // GNU dereferences a null charset when a non-ASCII default_char
            // cannot be re-encoded either; emitting its low byte is this
            // port's deliberate safety divergence.
            None => out.push((dc & 0xFF) as u8),
        }
    }
    out
}

/// Decode `bytes` through an explicit ordered charset list (a charset-type
/// coding system): at each position, consume the bytes of the first charset in
/// the list that yields an assigned code point and emit that character; a byte
/// that no charset can decode becomes an eight-bit raw character, matching GNU.
/// The result is Emacs internal multibyte bytes plus the `(charset NAME)`
/// text-property runs GNU's `decode_coding_charset` attaches (`produce_charset`,
/// src/coding.c).
/// Accumulates `(charset NAME)` text-property runs while a decoder emits
/// characters, mirroring GNU's `decode_coding_*` charset annotation.  GNU only
/// touches its `last_id`/`last_offset` pair for a non-ASCII charset:
///
/// ```c
/// if (charset->id != charset_ascii && last_id != charset->id)
///   {
///     if (last_id != charset_ascii)
///       ADD_CHARSET_DATA (charbuf, char_offset - last_offset, last_id);
///     last_id = charset->id;
///     last_offset = char_offset;
///   }
/// ```
///
/// so an ASCII character (or an eight-bit raw byte taken through the
/// `invalid_code` path) never terminates the run being accumulated: it is
/// absorbed into it.  A run therefore starts at the first character of a
/// non-ASCII charset and ends only where the *next different* non-ASCII charset
/// starts, or at the end of the decoded text — trailing ASCII included.
struct CharsetRunBuilder {
    runs: Vec<StringTextPropertyRun>,
    /// The charset of the run currently being accumulated, with its start char
    /// index.  `None` means no non-ASCII charset has been seen yet, or the last
    /// one was already flushed.
    current: Option<(SymId, usize)>,
    /// GNU's `charset_ascii`: a decoder may hand us this charset explicitly
    /// (an ISO 2022 register designated to `ascii`), and it must behave like an
    /// unannotated ASCII character.
    ascii: SymId,
}

impl CharsetRunBuilder {
    fn new() -> Self {
        Self {
            runs: Vec::new(),
            current: None,
            ascii: intern("ascii"),
        }
    }

    /// Record the source charset (`None` for ASCII / eight-bit) of the character
    /// at output position `char_index`.
    fn push(&mut self, char_index: usize, charset: Option<SymId>) {
        // GNU's guard is `charset->id != charset_ascii && last_id !=
        // charset->id`: ASCII characters and eight-bit raw bytes leave
        // `last_id`/`last_offset` alone, so they extend the current run instead
        // of ending it.
        let Some(cs) = charset else { return };
        if cs == self.ascii || self.current.map(|(c, _)| c) == Some(cs) {
            return;
        }
        self.flush(char_index);
        self.current = Some((cs, char_index));
    }

    fn flush(&mut self, end: usize) {
        if let Some((charset, start)) = self.current.take() {
            self.runs.push(StringTextPropertyRun {
                start,
                end,
                plist: Value::list(vec![
                    Value::symbol("charset"),
                    // GNU publishes the charset's CANONICAL name, not the one
                    // the coding system's `:charset-list' happened to use, so
                    // a `koi8-r' decode says `koi8-r' and not `koi8'. Resolved
                    // here, once per RUN -- the per-character `push' below
                    // compares the symbols as the decoder handed them.
                    Value::symbol(resolve_sym(
                        crate::emacs_core::charset::charset_canonical_name(charset),
                    )),
                ]),
            });
        }
    }

    fn finish(mut self, end: usize) -> Vec<StringTextPropertyRun> {
        self.flush(end);
        self.runs
    }
}

/// The part of GNU's `coding->spec.iso_2022` that outlives one call into the
/// decoder: the four graphic registers' designations, which of them is invoked
/// into GL, and a single shift that has been seen but not yet spent.
///
/// GNU never has to think about this, because a subprocess decodes through the
/// process's own `struct coding_system` for the process's whole life
/// (`proc_decode_coding_system[channel]`, src/process.c:6242) and
/// `setup_coding_system` seeds the registers once
/// (`CODING_ISO_INITIAL`, src/coding.c:5760-5775).  This port decodes each run
/// as a separate call, so the state has to be an object with the same
/// lifetime, and [`CodingDecoderState`] is where a process keeps it.
///
/// A designation is not carryover.  `ESC $ B` at the end of a read is a
/// COMPLETE escape sequence: GNU consumes it and records it, and the next
/// read's `$ "` is then a JIS X 0208 character rather than two ASCII ones.
/// Holding the escape back instead would give the same answer for that one
/// case and the wrong answer as soon as a character follows the designation in
/// the same read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Iso2022DecodeState {
    /// GNU `CODING_ISO_DESIGNATION (coding, reg)`.  `None` in every register
    /// means the state has not been seeded from the coding system yet.
    designation: [Option<SymId>; 4],
    seeded: bool,
    /// GNU `CODING_ISO_INVOCATION (coding, 0)`.
    gl: usize,
    /// GNU `CODING_ISO_SINGLE_SHIFTING (coding)`, as the register it selects.
    single_shift: Option<usize>,
    /// GNU `CODING_ISO_EXTSEGMENT_LEN (coding)` (`src/coding.c:3500-3516, 3827`):
    /// remaining raw payload bytes of an `ESC % / [0-4] M L` CTEXT extended segment.
    extsegment_len: usize,
    /// GNU `CODING_ISO_EMBEDDED_UTF_8 (coding)` (`src/coding.c:3518-3547, 3840`):
    /// inside an `ESC % G ... ESC % @` CTEXT UTF-8 extended segment.
    embedded_utf8: bool,
}

impl Iso2022DecodeState {
    /// GNU `setup_coding_system`'s seeding of the registers from the coding
    /// system's `:initial` designations (src/coding.c:5760-5775), which
    /// happens once per `struct coding_system` and not once per decode.
    fn designate_initially(&mut self, spec: &crate::emacs_core::coding::Iso2022Spec) {
        if self.seeded {
            return;
        }
        self.designation = spec.initial;
        self.seeded = true;
    }

    /// GNU `invalid_code` reset (`src/coding.c:3955-3960`): encountering a
    /// literal multibyte character (`c1 < 0`) resets GL to register 0 and
    /// designates ASCII to G0 while preserving G1..G3 and any active extended
    /// segment state.
    fn reset_for_literal_multibyte(&mut self) {
        debug_assert!(self.seeded);
        self.gl = 0;
        self.single_shift = None;
        self.designation[0] = Some(neovm_value::intern::intern("ascii"));
    }
}

/// GNU `coding->spec`: the decoder state a `struct coding_system` carries
/// between calls.
///
/// ISO-2022 retains its designations and UTF-8 retains its initial-signature
/// decision. A priority walk can also change the reported id without replacing
/// the original undecided decoder. Incomplete characters travel separately as
/// `coding->carryover`, represented by [`SourceConsumed`]. Mule composition
/// parser and pending work-buffer state contain only plain data; Lisp values
/// are materialized by the producer and never retained in decoder state.
/// UTF-16 endianness remains outside this continuation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodingDecoderState {
    iso_2022: Iso2022DecodeState,
    utf8_signature: Utf8SignatureState,
    utf16: Utf16DecodeState,
    emacs_mule: emacs_mule::State,
    effective_decoder: EffectiveDecoder,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Utf16DecodeState {
    bom_consumed: bool,
    surrogate: Option<u16>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Utf8SignatureState {
    #[default]
    Initial,
    Started,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EffectiveDecoder {
    #[default]
    Configured,
    RetainedUndecided,
}

/// Consume the signature only at stream start. A truncated first character
/// consumes nothing and leaves the decision pending for the next read.
fn decode_utf8_signature_source(
    bytes: &[u8],
    state: &mut Utf8SignatureState,
    dos_eol: DosEolLookahead,
) -> DecodedSource {
    let signature =
        if *state == Utf8SignatureState::Initial && bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            3
        } else {
            0
        };
    let mut decoded = decode_via_utf8(&bytes[signature..], dos_eol);
    decoded.consumed = SourceConsumed(signature + decoded.consumed.bytes());
    if decoded.consumed.bytes() > 0 {
        *state = Utf8SignatureState::Started;
    }
    decoded
}

/// The encoder continuation retained between subprocess writes. A fresh
/// conversion has no designation or signature; each codec starts its stream once.
#[derive(Clone, Debug, Default)]
pub enum CodingEncoderState {
    #[default]
    Initial,
    Iso2022(Iso2022EncodeState),
    Utf8SignatureStarted,
}

#[derive(Clone, Debug)]
pub struct Iso2022EncodeState {
    designation: [Option<SymId>; 4],
    gl: usize,
}

impl CodingEncoderState {
    fn iso_2022_mut(
        &mut self,
        spec: &crate::emacs_core::coding::Iso2022Spec,
    ) -> &mut Iso2022EncodeState {
        if !matches!(self, Self::Iso2022(_)) {
            *self = Self::Iso2022(Iso2022EncodeState {
                designation: spec.initial,
                gl: 0,
            });
        }
        match self {
            Self::Iso2022(state) => state,
            Self::Initial | Self::Utf8SignatureStarted => {
                unreachable!("ISO-2022 state was initialized above")
            }
        }
    }
}

impl CodingDecoderState {
    fn iso_2022_mut(&mut self) -> &mut Iso2022DecodeState {
        &mut self.iso_2022
    }
}

/// The mutable half of GNU's `struct coding_system` for ONE conversion: what a
/// decoder may carry IN from the previous run, and what it must carry OUT of
/// this one.
///
/// GNU has no such type because it does not need one: `decode_coding_object`
/// takes a `struct coding_system *`, and for a subprocess that pointer is the
/// process's own struct with its `spec`, its `mode` and its `consumed` already
/// in it (src/process.c:6242).  This port decodes each run as a separate call
/// through a door that answers a Lisp string, so the three have to travel
/// alongside the call.
///
/// [`Self::complete_source`] is what every door but a subprocess read passes,
/// and it is a statement rather than a convenience: a string, a region and a
/// file are `CODING_MODE_LAST_BLOCK` sources with no previous run to continue
/// from and no next run to continue into.
pub(crate) struct CodingRun<'a> {
    /// GNU `coding->mode & CODING_MODE_LAST_BLOCK`.  With it set, bytes the
    /// decoder could not consume are flushed as eight-bit characters
    /// (src/coding.c:7434-7462); with it clear they become
    /// `coding->carryover` (:7466-7474).
    block: crate::emacs_core::coding::SourceBlock,
    /// GNU `coding->spec`.  `None` at a door whose decoder has no previous
    /// state to continue from, which is every door but a subprocess read.
    state: Option<&'a mut CodingDecoderState>,
    /// GNU `coding->consumed`, written by whichever decoder ran.
    consumed: Option<SourceConsumed>,
    /// GNU `coding->dst_multibyte` (src/coding.c:8155-8156): multibyteness of
    /// the destination buffer for `:post-read-conversion` hooks.
    dst_multibyte: bool,
    /// GNU `coding->produced_char` (`ptrdiff_t`, signed) after
    /// `:post-read-conversion` (`coding->produced_char += Z - prev_Z`,
    /// src/coding.c:8194). Can go negative when a hook deletes more buffer
    /// units than the decoder produced characters.
    produced_chars: Option<i64>,
    mule_destination: Option<MuleDestination>,
    /// A buffer destination runs `:post-read-conversion` after after-change,
    /// in the buffer that hook left current (coding.c:8178). The string-return
    /// path keeps the with-temp-buffer form.
    defer_post_read: bool,
    deferred_post_read: Option<SymId>,
    /// Resolved coding name for `code_convert_region`. The string engine
    /// must not publish it: `code_convert_region` writes
    /// `Vlast_coding_system_used` only after the object function, so
    /// change hooks still see the previous value (coding.c:9496).
    region_result: Option<SymId>,
}

enum MuleDestination {
    Requested(mule_destination::Request),
    Written(Box<mule_destination::Written>),
}

impl<'a> CodingRun<'a> {
    /// A source that is complete in every sense: the flag is set, so nothing
    /// is ever held back, and there is no decoder state on either side of the
    /// call.
    pub(crate) fn complete_source() -> Self {
        Self {
            block: crate::emacs_core::coding::SourceBlock::Last,
            state: None,
            consumed: None,
            dst_multibyte: true,
            produced_chars: None,
            mule_destination: None,
            defer_post_read: false,
            deferred_post_read: None,
            region_result: None,
        }
    }

    /// One read of a subprocess: GNU's per-process `struct coding_system`,
    /// with the `CODING_MODE_LAST_BLOCK` the read raised (or did not).
    pub(crate) fn process_read(
        state: &'a mut CodingDecoderState,
        block: crate::emacs_core::coding::SourceBlock,
    ) -> Self {
        Self {
            block,
            state: Some(state),
            consumed: None,
            dst_multibyte: true,
            produced_chars: None,
            mule_destination: None,
            defer_post_read: false,
            deferred_post_read: None,
            region_result: None,
        }
    }

    fn with_dst_multibyte(mut self, dst_multibyte: bool) -> Self {
        self.dst_multibyte = dst_multibyte;
        self
    }

    fn record_produced_chars(&mut self, produced_chars: i64) {
        self.produced_chars = Some(produced_chars);
    }

    fn produced_chars(&self) -> Option<i64> {
        self.produced_chars
    }

    fn take_region_result(&mut self) -> Option<SymId> {
        self.region_result.take()
    }

    /// Whether the tail no decoder consumed is flushed here or waits for the
    /// next read.
    fn flushes_last_block(&self) -> bool {
        matches!(self.block, crate::emacs_core::coding::SourceBlock::Last)
    }

    fn record(&mut self, consumed: SourceConsumed) {
        self.consumed = Some(consumed);
    }

    /// The decoder state to continue from, borrowed for one decode.  A door
    /// with none gets a scratch one, which is the same thing GNU's
    /// `setup_coding_system` hands a fresh `struct coding_system`.
    fn decoder_state<'s>(
        &'s mut self,
        scratch: &'s mut CodingDecoderState,
    ) -> &'s mut CodingDecoderState {
        match self.state {
            Some(ref mut state) => state,
            None => scratch,
        }
    }

    /// GNU `coding->carryover_bytes` (src/coding.c:7473): the bytes of the
    /// character the decoder stopped in the middle of.
    ///
    /// A `Last` block has none by construction -- its tail was flushed as
    /// characters -- and a run in which no decoder that CAN stop short ever
    /// ran reports none either, which is the honest answer for a decoder in
    /// which every byte is a character.
    pub(crate) fn carryover_bytes(&self, source_len: usize) -> usize {
        if self.flushes_last_block() {
            return 0;
        }
        match self.consumed {
            Some(consumed) => source_len.saturating_sub(consumed.bytes()),
            None => 0,
        }
    }
}

// ---------------------------------------------------------------------------
// GNU's decoder loop: `src_base`, `ONE_MORE_BYTE` and `coding->consumed`
// ---------------------------------------------------------------------------

/// GNU `coding->consumed` (src/coding.c:7477): how many of a source's bytes a
/// decoder turned into characters.
///
/// It is a newtype rather than a bare `usize` because there is exactly one
/// correct way to produce one -- take it off the cursor that drove the decode
/// ([`decode_units`]) -- and a hand-computed count is the byte-length table
/// this port keeps deleting.  Everything downstream is `src_bytes - consumed`:
/// a process read's `coding->carryover` when `CODING_MODE_LAST_BLOCK` is clear
/// (src/coding.c:7466-7474), and the binary flush when it is set (:7434-7462).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SourceConsumed(usize);

impl SourceConsumed {
    /// Every byte of the source.
    ///
    /// This is a DECODER's answer and not a default: a decoder in which every
    /// byte is a character (`raw-text`, the ISO-8859 charsets) genuinely
    /// cannot stop short, and neither can one GNU implements in Lisp through
    /// `:post-read-conversion` over `raw-text` (`utf-7`, `chinese-hz`) --
    /// measured, GNU decodes each chunk of those independently, because the C
    /// decoder underneath consumed the run before the hook ever saw it.
    fn all(bytes: &[u8]) -> Self {
        Self(bytes.len())
    }

    pub(crate) fn bytes(self) -> usize {
        self.0
    }
}

/// The source ran out in the middle of a character: GNU's
/// `goto no_more_source` (src/coding.c:184).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NoMoreSource;

/// One character's worth of source, as GNU's `ONE_MORE_BYTE` reads it.
///
/// Its position is private: a decoder can take bytes and it can put back the
/// character it is on, but it cannot say where that character ended, because
/// where it ended is what the cursor reports and not what the decoder reports.
struct UnitReader<'a> {
    bytes: &'a [u8],
    /// GNU `src_base - coding->source`.
    start: usize,
    /// GNU `src - coding->source`.
    pos: usize,
    /// Decoder-specific override for the driver's `eol_dos` lookahead trigger.
    /// `None` keeps the default "produced a CR character" rule; decoders whose
    /// GNU loop tests the SOURCE byte before decoding set `Some(...)`.
    dos_lookahead: Option<bool>,
}

impl<'a> UnitReader<'a> {
    /// GNU `ONE_MORE_BYTE (c)` (src/coding.c:169-190).
    fn byte(&mut self) -> Result<u8, NoMoreSource> {
        let byte = *self.bytes.get(self.pos).ok_or(NoMoreSource)?;
        self.pos += 1;
        Ok(byte)
    }

    /// N more bytes at once, all or nothing -- the shape of a charset whose
    /// dimension says how many position bytes follow its leading code.
    fn take(&mut self, n: usize) -> Result<&'a [u8], NoMoreSource> {
        let end = self.pos.checked_add(n).ok_or(NoMoreSource)?;
        let slice = self.bytes.get(self.pos..end).ok_or(NoMoreSource)?;
        self.pos = end;
        Ok(slice)
    }

    /// GNU's `src = src_base`: several decoders read a byte, decide it is not
    /// theirs, and put it back -- `decode_coding_utf_16`'s signature check
    /// (src/coding.c:1601-1609), `decode_coding_utf_8`'s BOM check
    /// (:1256-1272), and every `invalid_code:` label (:1334-1335).
    fn rewind(&mut self) {
        self.pos = self.start;
    }

    /// Make the driver attempt `eol_dos` lookahead after this unit only when
    /// `needed` is true, instead of inspecting the emitted character.
    fn override_dos_lookahead(&mut self, needed: bool) {
        self.dos_lookahead = Some(needed);
    }
}

/// Where a [`DecodeSink`] was before a unit ran, so the unit can be undone
/// whole.  GNU never needs this: its decoders write into `coding->charbuf`
/// only once `ONE_MORE_BYTE` has succeeded for every byte of the character.
#[derive(Clone, Copy, Debug)]
struct DecodeMark {
    out_len: usize,
    char_index: usize,
    last_char: Option<u32>,
}

/// The characters a decoder has produced, in Emacs's internal encoding, with
/// the `(charset NAME)` runs GNU's `decode_coding_*` annotate them with
/// (`ADD_CHARSET_DATA`, src/coding.c:7060-7078).
struct DecodeSink {
    out: Vec<u8>,
    runs: CharsetRunBuilder,
    char_index: usize,
    buf: [u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH],
    last_char: Option<u32>,
}

impl DecodeSink {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
            runs: CharsetRunBuilder::new(),
            char_index: 0,
            buf: [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH],
            last_char: None,
        }
    }

    /// One decoded character and the charset that decoded it.  `None` is
    /// GNU's unannotated case: an ASCII character, or an eight-bit raw byte
    /// taken through `invalid_code:`.
    fn push(&mut self, code: u32, charset: Option<SymId>) {
        self.runs.push(self.char_index, charset);
        // ASCII is its own internal encoding -- `char_string` writes the byte
        // and returns 1 -- and it is the overwhelming majority of everything
        // decoded.  Staging it through the multibyte buffer and handing a
        // one-byte slice to `extend_from_slice` turned each such character
        // into a `memcpy` call: `decode_via_utf8` was the single largest
        // source of them in the tree, 2,533,195 calls in ten magit-status
        // operations, where GNU's `decode_coding_utf_8` takes a bulk ASCII
        // path instead.
        if code < 0x80 {
            self.out.push(code as u8);
        } else {
            let len = neovm_value::emacs_char::char_string(code, &mut self.buf);
            self.out.extend_from_slice(&self.buf[..len]);
        }
        self.char_index += 1;
        self.last_char = Some(code);
    }

    /// A run of characters that are their own encoding, appended in one copy.
    ///
    /// [`CharsetRunBuilder::push`] returns immediately for the `None` charset,
    /// so a run of ASCII needs no per-character charset bookkeeping at all --
    /// only the byte copy and the character count.
    fn push_ascii_run(&mut self, run: &[u8]) {
        debug_assert!(
            run.iter().all(|&byte| byte < 0x80),
            "an ASCII run must hold only bytes that are their own encoding"
        );
        self.out.extend_from_slice(run);
        self.char_index += run.len();
        if let Some(&last) = run.last() {
            self.last_char = Some(u32::from(last));
        }
    }

    /// GNU's `invalid_code:` arm: a byte no rule of this decoder accepts
    /// becomes the eight-bit character `BYTE8_TO_CHAR (c)`
    /// (src/coding.c:1334-1338).
    fn push_raw(&mut self, byte: u8) {
        self.push(neovm_value::emacs_char::unibyte_to_char(byte), None);
    }

    /// Record a charset run start at the current output position before reading
    /// remaining position bytes, matching GNU `decode_coding_iso_2022`
    /// (`src/coding.c:3882-3902, 3946-3960`) where `last_id` is updated before
    /// `c2` validation and not cleared on `invalid_code:`.
    fn note_charset(&mut self, charset: Option<SymId>) {
        self.runs.push(self.char_index, charset);
    }

    fn mark(&self) -> DecodeMark {
        DecodeMark {
            out_len: self.out.len(),
            char_index: self.char_index,
            last_char: self.last_char,
        }
    }

    /// Undo everything a unit produced.  Only the byte buffer and the
    /// character count need undoing: [`CharsetRunBuilder::push`] is a no-op for
    /// the `None` charset, and a rolled-back unit either produced nothing (it
    /// ran out of source) or produced a carriage return, which is ASCII.
    fn rollback(&mut self, mark: DecodeMark) {
        self.out.truncate(mark.out_len);
        self.char_index = mark.char_index;
        self.last_char = mark.last_char;
    }

    fn finish(self) -> (Vec<u8>, Vec<StringTextPropertyRun>) {
        let char_index = self.char_index;
        (self.out, self.runs.finish(char_index))
    }
}

/// GNU's `eol_dos`, which every decoder computes for itself at the top rather
/// than leaving to `decode_eol`:
///
/// ```c
///   bool eol_dos
///     = !inhibit_eol_conversion && EQ (CODING_ID_EOL_TYPE (coding->id), Qdos);
/// ```
///
/// (src/coding.c:1250-1251 for UTF-8, and the same two lines in seven more
/// decoders.)  A decoder with it set does `ONE_MORE_BYTE (byte_after_cr)` after
/// producing a CR (:1348-1349), so a CR that ends the source is left
/// UNCONSUMED and becomes `coding->carryover`.
///
/// It is an argument and not something a decoder here can work out, because
/// this port spends the coding system's end-of-line leg BEFORE the decoder
/// runs -- `decode_coding` calls `decode_eol` after the decoder
/// (src/coding.c:7481), so the name the decoder is handed no longer carries the
/// subsidiary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
enum DosEolLookahead {
    /// The coding system's eol type is `dos` and `inhibit-eol-conversion' is
    /// nil, so a trailing CR waits for the next read.
    Required,
    /// Anything else.  Note which case this is NOT: a VECTOR eol type -- one
    /// still waiting to be detected -- does not hold a CR back either, because
    /// `CODING_ID_EOL_TYPE` is compared against `Qdos` and a vector is not it
    /// (entry 134 measured this and got it wrong in the other direction).
    NotRequired,
}

/// GNU's decoder loop, with `coding->consumed` as its return value.
///
/// Every `decode_coding_*` in src/coding.c is a `while (1)` whose first
/// statement is `src_base = src;` and whose byte reads are `ONE_MORE_BYTE`, a
/// macro that jumps to `no_more_source:` when the source runs out
/// (src/coding.c:169-190).  The label's whole job is one line --
/// `coding->consumed = src_base - coding->source;` (:1423, :1696, :2541,
/// :3982, :4791, :4886, :5591) -- so the count is always the start of the
/// character the decoder was in the middle of, and never something the decoder
/// worked out for itself.
///
/// This is that shape, and it is the answer to the residual entry 159 handed
/// over: a decoder here cannot report the wrong `consumed`, because it never
/// reports one.  BODY decodes exactly one character (or one state change) per
/// call; a BODY that runs off the end says [`NoMoreSource`], and the bytes it
/// had taken are put back along with anything it had already pushed.
/// Whether a run of bytes below `0x80` decodes to itself, one character per
/// byte, carrying no state from one to the next.
///
/// True of UTF-8, which is why GNU's `decode_coding_utf_8` runs a bulk ASCII
/// path instead of its per-character loop. NOT true in general, so this is
/// opt-in per decoder rather than a property of the driver: ISO-2022 reads
/// escape sequences out of the same byte range, and the Shift-JIS variants
/// remap `0x5C` and `0x7E`. Those decoders must see every byte.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AsciiRuns {
    Identity,
    PerUnit,
}

/// How many bytes from `start` decode as themselves under [`AsciiRuns::Identity`].
///
/// A carriage return is excluded when the source is being read with GNU's
/// `eol_dos` lookahead, because a CR that ends the source must be left
/// UNCONSUMED (it becomes `coding->carryover`) and only the per-unit path
/// knows how to unwind it.
fn ascii_run_len(bytes: &[u8], start: usize, eol: DosEolLookahead) -> usize {
    let stop_at_cr = eol == DosEolLookahead::Required;
    bytes[start..]
        .iter()
        .position(|&byte| byte >= 0x80 || (stop_at_cr && byte == b'\r'))
        .unwrap_or(bytes.len() - start)
}

fn decode_units<F>(bytes: &[u8], eol: DosEolLookahead, body: F) -> DecodedSource
where
    F: FnMut(&mut UnitReader<'_>, &mut DecodeSink) -> Result<(), NoMoreSource>,
{
    decode_units_with(bytes, eol, AsciiRuns::PerUnit, body)
}

fn decode_units_with<F>(
    bytes: &[u8],
    eol: DosEolLookahead,
    ascii: AsciiRuns,
    mut body: F,
) -> DecodedSource
where
    F: FnMut(&mut UnitReader<'_>, &mut DecodeSink) -> Result<(), NoMoreSource>,
{
    let mut sink = DecodeSink::with_capacity(bytes.len());
    let mut consumed = 0usize;
    let mut buffered_after_cr = false;
    while consumed < bytes.len() {
        // The bulk ASCII path. Every byte here would otherwise cost a mark, a
        // `UnitReader`, a closure call, a bounds-checked read and a one-byte
        // push; source text is overwhelmingly this case, so the per-byte
        // scaffolding was most of the decode.
        if ascii == AsciiRuns::Identity && !buffered_after_cr {
            let run = ascii_run_len(bytes, consumed, eol);
            if run > 0 {
                sink.push_ascii_run(&bytes[consumed..consumed + run]);
                consumed += run;
                continue;
            }
        }
        let mark = sink.mark();
        let mut unit = UnitReader {
            bytes,
            start: consumed,
            pos: consumed,
            dos_lookahead: None,
        };
        if body(&mut unit, &mut sink).is_err() {
            sink.rollback(mark);
            break;
        }
        if unit.pos <= consumed {
            // A body that took nothing would spin forever.  GNU cannot write
            // this down -- every path through a `decode_coding_*` loop passes
            // at least one `ONE_MORE_BYTE` -- so treat it as the source having
            // run out rather than as a reason to hang.
            debug_assert!(
                false,
                "a decoder unit must consume at least one byte or the loop cannot terminate"
            );
            sink.rollback(mark);
            break;
        }
        // GNU's `eol_dos` lookahead (`src/coding.c:5511-5521` and peers), in
        // one place instead of the eight places GNU has it: when a CR is
        // produced from the input stream (not from a previously buffered
        // `byte_after_cr`), `ONE_MORE_BYTE (byte_after_cr)` is attempted; an
        // exhausted source unwinds the CR into carryover, otherwise the next
        // byte is buffered and the following iteration consumes it without
        // triggering another lookahead.
        let lookahead_after_cr = unit
            .dos_lookahead
            .unwrap_or_else(|| sink.last_char == Some(u32::from(b'\r')));
        if buffered_after_cr {
            buffered_after_cr = false;
        } else if eol == DosEolLookahead::Required && lookahead_after_cr {
            if unit.pos == bytes.len() {
                sink.rollback(mark);
                break;
            }
            buffered_after_cr = true;
        }
        consumed = unit.pos;
    }
    let (out, runs) = sink.finish();
    DecodedSource {
        bytes: out,
        runs,
        consumed: SourceConsumed(consumed),
    }
}

/// GNU's `invalid_code:` label, which every byte-oriented decoder ends with
/// (src/coding.c:1334-1338, :4614-4618, :5577-5581):
///
/// ```c
///  invalid_code:
///   src = src_base;
///   consumed_chars = consumed_chars_base;
///   ONE_MORE_BYTE (c);
///   *charbuf++ = ASCII_CHAR_P (c) ? c : BYTE8_TO_CHAR (c);
/// ```
///
/// It rewinds to the start of the character, takes exactly ONE byte, and emits
/// it as itself -- so a two-byte sequence whose second byte is not valid is
/// re-examined from its second byte rather than skipped.
fn invalid_code(unit: &mut UnitReader<'_>, sink: &mut DecodeSink) -> Result<(), NoMoreSource> {
    unit.rewind();
    let byte = unit.byte()?;
    if byte < 0x80 {
        sink.push(u32::from(byte), None);
    } else {
        sink.push_raw(byte);
    }
    Ok(())
}

#[cfg(not(any(test, feature = "test-support")))]
/// What one decoder produced: the characters, their `(charset NAME)` runs, and
/// GNU's `coding->consumed`.
pub(crate) struct DecodedSource {
    bytes: Vec<u8>,
    runs: Vec<StringTextPropertyRun>,
    consumed: SourceConsumed,
}
#[cfg(any(test, feature = "test-support"))]
/// What one decoder produced: the characters, their `(charset NAME)` runs, and
/// GNU's `coding->consumed`.
pub struct DecodedSource {
    pub(crate) bytes: Vec<u8>,
    pub(crate) runs: Vec<StringTextPropertyRun>,
    consumed: SourceConsumed,
}

impl DecodedSource {
    /// A decoder that consumed its whole source, which is a statement about
    /// that decoder and not a default -- see [`SourceConsumed::all`].
    fn whole(bytes: Vec<u8>, source: &[u8]) -> Self {
        Self {
            bytes,
            runs: Vec::new(),
            consumed: SourceConsumed::all(source),
        }
    }
}

/// GNU `decode_coding_utf_16` (src/coding.c:1578-1698), for a source that may
/// still be continued.
///
/// Each 16-bit unit is two `ONE_MORE_BYTE`s; a leading high surrogate is stored
/// in `surrogate` (`CODING_UTF_16_SURROGATE`) and consumed immediately, so a
/// trailing unpaired high surrogate at EOF is dropped rather than flushed as
/// raw bytes. A lone low surrogate is kept verbatim, and a high surrogate
/// followed by a non-low-surrogate emits the high surrogate's two endian bytes
/// as code points `0..=255` (`src/coding.c:1656-1676`).
fn decode_via_utf16(
    bytes: &[u8],
    default_endian: Utf16Endian,
    bom: Utf16Bom,
    state: &mut Utf16DecodeState,
    eol: DosEolLookahead,
) -> DecodedSource {
    let (endian, signature) = if !state.bom_consumed && bytes.len() >= 2 {
        state.bom_consumed = true;
        match (bom, bytes) {
            (Utf16Bom::Declared, [0xFE, 0xFF, ..])
                if matches!(default_endian, Utf16Endian::Big) =>
            {
                (Utf16Endian::Big, 2)
            }
            (Utf16Bom::Declared, [0xFF, 0xFE, ..])
                if matches!(default_endian, Utf16Endian::Little) =>
            {
                (Utf16Endian::Little, 2)
            }
            _ => (default_endian, 0),
        }
    } else {
        (default_endian, 0)
    };
    let body = &bytes[signature..];
    let unit_at = move |pair: &[u8]| -> u16 {
        let pair = [pair[0], pair[1]];
        match endian {
            Utf16Endian::Big => u16::from_be_bytes(pair),
            Utf16Endian::Little => u16::from_le_bytes(pair),
        }
    };
    let surrogate = &mut state.surrogate;
    let mut decoded = decode_units(body, eol, |unit, sink| {
        let c = unit_at(unit.take(2)?);
        if let Some(hi) = *surrogate {
            unit.override_dos_lookahead(false);
            if (0xDC00..=0xDFFF).contains(&c) {
                let code = 0x1_0000 + ((u32::from(hi) - 0xD800) << 10) + (u32::from(c) - 0xDC00);
                *surrogate = None;
                sink.push(code, None);
            } else {
                let [b0, b1] = match endian {
                    Utf16Endian::Big => hi.to_be_bytes(),
                    Utf16Endian::Little => hi.to_le_bytes(),
                };
                sink.push(u32::from(b0), None);
                sink.push(u32::from(b1), None);
                if (0xD800..=0xDBFF).contains(&c) {
                    *surrogate = Some(c);
                } else {
                    // GNU `src/coding.c:1666-1670` emits `c` without clearing
                    // `CODING_UTF_16_SURROGATE (coding)`.
                    sink.push(u32::from(c), None);
                }
            }
        } else if (0xD800..=0xDBFF).contains(&c) {
            *surrogate = Some(c);
            unit.override_dos_lookahead(false);
        } else {
            sink.push(u32::from(c), None);
        }
        Ok(())
    });
    decoded.consumed = SourceConsumed(signature + decoded.consumed.bytes());
    decoded
}

/// The two multi-byte decoders that this port reaches through
/// [`decode_bytes`] rather than through a `decode_via_*` arm of its own, given
/// a `coding->consumed` of their own.
///
/// `None` means the fall-through really is a decoder in which every byte is a
/// character, or a source in which every byte is ASCII -- either way one that
/// cannot stop short, so the caller may say `SourceConsumed::all` and mean it.
/// Build a decoded multibyte Lisp string from Emacs internal `bytes`, attaching
/// the `(charset NAME)` text-property `runs` GNU's `decode_coding_*` produce.
fn decoded_string_with_charset_runs(bytes: Vec<u8>, runs: Vec<StringTextPropertyRun>) -> Value {
    let value = Value::heap_string(neovm_value::heap_types::LispString::from_emacs_bytes(bytes));
    if !runs.is_empty() {
        neovm_value::value::set_string_text_properties_for_value(value, runs);
    }
    value
}

/// GNU `decode_coding_charset` (src/coding.c:5470-5590).
///
/// Its loop reads the leading byte with `ONE_MORE_BYTE`, LOOKS THAT BYTE UP,
/// and only then reads the `dim - 1` bytes the charset it found needs
/// (:5518-5545).  The order is the whole rule:
///
/// ```c
///       ONE_MORE_BYTE (c);
///       ...
///       val = AREF (valids, c);
///       if (! FIXNUMP (val) && ! CONSP (val))
///         goto invalid_code;
/// ```
///
/// so a byte no charset in the list can START becomes an eight-bit character
/// in the read it arrived in, even when a longer charset in the same list
/// would have needed bytes the source does not have yet.  A byte that CAN
/// start a charset and then runs out of source does stop the decoder, and
/// `coding->consumed` is the start of that character -- which is what makes a
/// `chinese-gbk` or `cp936` subprocess pick up in the next read where the
/// previous one left off.
///
/// `valids` is a 256-entry vector GNU builds once per coding system, each
/// element the charsets that byte can begin, sorted by dimension with the
/// smaller first (src/coding.c:11122-11165).  Here it is the same data asked
/// per charset instead of per byte -- [`CharsetLeadingByte`] is built from the
/// charset's own `code_space`, which is what GNU builds the vector FROM -- so
/// nothing below is a second copy of a decoding rule.
fn decode_via_charset_list(
    bytes: &[u8],
    charset_list: &[SymId],
    eol: DosEolLookahead,
) -> DecodedSource {
    // Resolve each candidate charset ONCE per call, decoder included. GNU
    // holds a `struct charset *` for the whole decode and indexes its decoder
    // vector (`CODING_DECODE_CHAR', src/charset.h:436-440); we used to go back
    // through the thread-local registry for every character, twice over.
    //
    // `charset_decoder` declines only for an unregistered charset, which
    // `charset_leading_byte` declines too, so requiring both drops exactly the
    // charsets that were already dropped -- if it dropped more, a charset
    // would silently leave the candidate list and another would claim its
    // bytes.
    //
    // INVARIANT: nothing in the loop below runs Lisp, so a charset cannot be
    // redefined underneath these. A sink callback that did would invalidate
    // every decoder held here.
    let mut leads: Vec<(
        SymId,
        crate::emacs_core::charset::CharsetLeadingByte,
        crate::emacs_core::charset::CharsetDecoder,
    )> = charset_list
        .iter()
        .filter_map(|&charset| {
            Some((
                charset,
                crate::emacs_core::charset::charset_leading_byte(charset)?,
                crate::emacs_core::charset::charset_decoder(charset)?,
            ))
        })
        .collect();
    // GNU inserts each charset ahead of the first entry with a LARGER
    // dimension, so a byte's candidate list is ascending by dimension and ties
    // keep `:charset-list` order.  `sort_by_key` is stable, so this is that.
    leads.sort_by_key(|(_, lead, _)| lead.dimension);

    decode_units(bytes, eol, |unit, sink| {
        let start = unit.pos;
        let rest = &unit.bytes[start..];
        let Some(&leading) = rest.first() else {
            return Err(NoMoreSource);
        };
        unit.override_dos_lookahead(leading == b'\r');
        let mut short = false;
        let decoded = leads
            .iter()
            .filter(|(_, lead, _)| lead.accepts(leading))
            .find_map(|(charset, lead, decoder)| {
                if rest.len() < lead.dimension {
                    // `ONE_MORE_BYTE` would have jumped to `no_more_source`
                    // here -- but only for a charset this byte can begin,
                    // which is why the filter above comes first.
                    short = true;
                    return None;
                }
                decoder
                    .decode_from_bytes(rest)
                    .map(|(ch, consumed)| (*charset, ch, consumed))
            });
        match decoded {
            // GNU annotates a run with the charset that decoded it, but ASCII
            // characters (`charset->id == charset_ascii`) carry no property.
            //
            // The test is on the CHARSET, never on the decoded character, and
            // `CharsetRunBuilder::push` is where it lives (GNU's
            // `charset->id != charset_ascii`, src/coding.c:5563). Testing
            // `ch < 0x80` here instead asked a different question and got a
            // different answer for every 8-bit charset: `iso-8859-2` decodes
            // the byte `A` itself -- its code space is [0 255] -- so GNU's run
            // covers position 0, while under `euc-jp` that byte really is
            // decoded by charset `ascii` and GNU's run starts later. Both
            // follow from handing the charset over and letting `push` decide.
            Some((charset, ch, consumed)) => {
                let annotation = Some(charset);
                unit.take(consumed)?;
                sink.push(ch as u32, annotation);
                Ok(())
            }
            // A byte no charset can decode becomes an eight-bit raw character
            // with no `charset` annotation (GNU's `invalid_code` path) -- but
            // only once the source is known to be complete, because a charset
            // that ran out of bytes has not been refuted yet.
            None if short => Err(NoMoreSource),
            None => {
                let byte = unit.byte()?;
                sink.push_raw(byte);
                Ok(())
            }
        }
    })
}

/// Decode `bytes` through GNU `decode_coding_big5` (src/coding.c:4796-4886).
///
/// The coding type, not the charset map, owns the byte grammar: a leading
/// byte below `0x80` is decoded through the roman charset, a leading byte in
/// `0xA1..=0xFE` followed by a trailing byte in `0x40..=0x7E` or
/// `0xA1..=0xFE` is decoded through the Big5 charset, and every other byte or
/// pair falls through `invalid_code:`, which rewinds and emits ONE eight-bit
/// raw character. In particular `0xA1 0x7F`, `0xA1 0x80` and `0xFE 0x80` are
/// invalid Big5 pairs even though their codes lie inside the Big5 charset's
/// raw code-space; the Unix charset model would map them through the offset
/// fallback instead.
fn decode_via_big5(bytes: &[u8], charsets: Big5CharsetList, eol: DosEolLookahead) -> DecodedSource {
    let roman_decoder = crate::emacs_core::charset::charset_decoder(charsets.roman());
    let big5_decoder = crate::emacs_core::charset::charset_decoder(charsets.big5());
    decode_units(bytes, eol, |unit, sink| {
        let lead = unit.byte()?;
        // GNU checks `eol_dos && c == '\r'` on the SOURCE byte before the
        // charset lookup (`src/coding.c:4844-4869`), so a mapped character
        // cannot turn a non-CR source byte into a lookahead trigger or hide a
        // source CR.
        unit.override_dos_lookahead(lead == b'\r');
        if lead < 0x80 {
            // GNU decodes ASCII through `charset_roman` and annotates it with
            // that charset; the run builder suppresses `charset_ascii` runs.
            let ch = roman_decoder
                .as_ref()
                .and_then(|decoder| decoder.decode_from_bytes(&[lead]))
                .map(|(ch, _)| ch)
                .unwrap_or_else(|| i64::from(lead));
            sink.push(ch as u32, Some(charsets.roman()));
            return Ok(());
        }
        let Some(lead) = Big5Lead::parse(lead) else {
            return invalid_code(unit, sink);
        };
        let trail = unit.byte()?;
        let Some(code) = Big5Code::parse(lead, trail) else {
            return invalid_code(unit, sink);
        };
        let decoded = big5_decoder
            .as_ref()
            .and_then(|decoder| decoder.decode_from_bytes(&code.bytes()))
            .map(|(ch, _)| ch);
        match decoded {
            Some(ch) => {
                sink.push(ch as u32, Some(charsets.big5()));
                Ok(())
            }
            None => invalid_code(unit, sink),
        }
    })
}

/// If `coding` is an EUC-profile ISO-2022 coding system, return its designation
/// state and charset list. The EUC profile is 8-bit with fixed designations
/// (graphic registers loaded once, characters selected by the high bit and the
/// SS2/SS3 single shifts) — euc-jp, euc-kr, … The full ISO-2022 escape-sequence
/// machine (iso-2022-jp/cn/kr, 7-bit, escape designations) is not handled here.
fn euc_iso2022_spec<H: TextHost>(
    ctx: &H,
    coding: RuntimeCodingSystem,
) -> Option<(crate::emacs_core::coding::Iso2022Spec, Vec<SymId>)> {
    let view = ctx.coding_systems().registered_coding(coding)?;
    let info = view.attrs();
    if resolve_sym(info.coding_type) != "iso-2022" {
        return None;
    }
    let spec = crate::emacs_core::coding::iso2022_spec_attrs(info, ctx.symbol_mode())?;
    use crate::emacs_core::coding::IsoFlag;
    if spec.flags.contains(IsoFlag::SevenBits) || spec.flags.contains(IsoFlag::Designation) {
        return None;
    }
    Some((spec, info.charset_list.clone()))
}

/// Encode `s` as 8-bit EUC: ASCII stays in G0; a character of the charset
/// designated to G1 is emitted with the high bit set, and a character of the G2
/// or G3 charset is prefixed by SS2 (`0x8E`) or SS3 (`0x8F`).
fn encode_via_euc(
    s: &neovm_value::heap_types::LispString,
    spec: &crate::emacs_core::coding::Iso2022Spec,
    charset_list: &[SymId],
    default_char: Option<u32>,
) -> Vec<u8> {
    let dc = default_char.unwrap_or(0x20);
    let mut out = Vec::with_capacity(s.sbytes());
    let emit_char = |code: u32, out: &mut Vec<u8>| -> bool {
        if code < 0x80 {
            out.push(code as u8);
            return true;
        }
        for &charset in charset_list {
            // Prefer the register this charset is the *initial* designation of
            // (GNU's ISO-2022 engine designates by initial/reg-usage, not by the
            // request alist): e.g. euc-tw's cns11643-1 is G1, so it must use the
            // GR high-bit form rather than the SS2 (0x8E) the request would pick.
            let reg = (0..4)
                .find(|&g| spec.initial[g] == Some(charset))
                .map(|g| g as u8)
                .or_else(|| spec.register_of(charset));
            let Some(reg) = reg else {
                continue;
            };
            let Some(bytes) =
                crate::emacs_core::charset::charset_encode_char_bytes(charset, i64::from(code))
            else {
                continue;
            };
            match reg {
                0 => out.extend(bytes),
                1 => out.extend(bytes.iter().map(|b| b | 0x80)),
                2 => {
                    out.push(0x8E);
                    out.extend(bytes.iter().map(|b| b | 0x80));
                }
                3 => {
                    out.push(0x8F);
                    out.extend(bytes.iter().map(|b| b | 0x80));
                }
                _ => return false,
            }
            return true;
        }
        false
    };
    for code in coding_source_codepoints(s) {
        // GNU `encode_coding_iso_2022': a raw 8-bit byte goes out as itself.
        if neovm_value::emacs_char::char_byte8_p(code) {
            out.push(neovm_value::emacs_char::char_to_byte8(code));
            continue;
        }
        if !emit_char(code, &mut out) && !emit_char(dc, &mut out) {
            // Deliberate safety divergence from GNU Emacs 31.1: when
            // re-encoding an unencodable non-ASCII `default_char` fails in
            // `encode_coding_iso_2022` (`src/coding.c:4515-4520`), GNU
            // dereferences a NULL charset pointer; Neomacs falls back to ASCII
            // space.
            out.push(b' ');
        }
    }
    out
}

/// Decode the GR bytes of a single-shifted / G1 EUC sequence: strip the high
/// bit to recover the GL code, then look the character up in the charset.
fn decode_euc_register(
    decoder: Option<&crate::emacs_core::charset::CharsetDecoder>,
    bytes: &[u8],
) -> Option<(u32, usize)> {
    let decoder = decoder?;
    // A fixed buffer, not a heap `Vec`: this runs once per decoded character,
    // and the window is the same three bytes the registry path used to take.
    let mut stripped = [0u8; 3];
    let take = bytes.len().min(stripped.len());
    for (slot, &byte) in stripped[..take].iter_mut().zip(bytes) {
        *slot = byte & 0x7F;
    }
    let (ch, consumed) = decoder.decode_from_bytes(&stripped[..take])?;
    Some((ch as u32, consumed))
}

/// Decode 8-bit EUC bytes through the coding system's G0-G3 designations.
fn decode_via_euc(
    bytes: &[u8],
    spec: &crate::emacs_core::coding::Iso2022Spec,
    eol: DosEolLookahead,
) -> DecodedSource {
    // Resolve each designated register ONCE per call rather than per decoded
    // character. `charset_dimension_by_sym` is a thread-local borrow plus two
    // registry probes, and this loop ran it for every character it decoded.
    //
    // Sound because an EUC designation cannot change mid-string: the profile
    // has no escape sequences at all, which `euc_iso2022_spec` enforces by
    // refusing any coding system carrying `IsoFlag::Designation` (or
    // `SevenBits`). Do NOT copy this hoist into the full ISO-2022 decoder,
    // where an escape sequence re-designates a register as the string is read.
    let resolved = |register: Option<neovm_value::intern::SymId>| {
        let width = register
            .and_then(crate::emacs_core::charset::charset_dimension_by_sym)
            .unwrap_or(1) as usize;
        // The decoder too, so the loop neither re-resolves the charset nor
        // allocates for the stripped code point.
        let decoder = register.and_then(crate::emacs_core::charset::charset_decoder);
        (register, width, decoder)
    };
    let g1 = resolved(spec.initial[1]);
    let g2 = resolved(spec.initial[2]);
    let g3 = resolved(spec.initial[3]);
    decode_units(bytes, eol, move |unit, sink| {
        let b = unit.byte()?;
        if b < 0x80 {
            sink.push(u32::from(b), None);
            return Ok(());
        }
        // `(register, does the single shift eat a byte of its own)`.  A
        // successful register decode annotates the run with that register's
        // designated charset; ASCII and raw bytes carry no `charset` property
        // (GNU's `decode_coding_iso_2022`).
        // SS2/SS3 spend a byte of their own; a plain GR byte is itself the
        // first byte of the register's code point.
        let (slot, shift_bytes) = match b {
            0x8E => (&g2, 1),
            0x8F => (&g3, 1),
            _ => (&g1, 0),
        };
        let (register, width) = (slot.0, slot.1);
        // GNU `decode_coding_iso_2022` (`src/coding.c:3588-3602, 3882-3902`):
        // C1 bytes (`0x80..=0x9F` other than SS2/SS3) jump straight to
        // `invalid_code:` without touching `last_id`. Graphic GR lead bytes
        // (`0xA1..=0xFE`, or `0xA0`/`0xFF` for 96-char charsets) select G1's
        // charset and update `last_id` BEFORE reading and validating `c2`, so
        // an invalid second byte still keeps that charset run active.
        if shift_bytes == 0 && (0x80..0xA0).contains(&b) {
            return invalid_code(unit, sink);
        }
        if shift_bytes == 0 && (0xA1..=0xFE).contains(&b) {
            sink.note_charset(register);
        }
        let from = unit.start + shift_bytes;
        let rest = &unit.bytes[from.min(unit.bytes.len())..];
        // `ONE_MORE_BYTE` has to succeed for every position byte of the
        // register's charset (src/coding.c:5533-5538); a source that ends
        // inside one leaves the whole character for the next read.
        if rest.len() < width {
            return Err(NoMoreSource);
        }
        // GNU checks each POSITION byte before it decodes the character
        // (`decode_coding_iso_2022', src/coding.c:3895-3901): a C0 byte, a
        // byte in the C1 hole 0x80..0x9F, or one whose high bit disagrees
        // with the lead byte's is `invalid_code'. We decoded the pair
        // regardless, so `0xC0 0x42' under euc-jp came out as ONE character
        // where GNU emits 0xC0 as a raw byte and then decodes `B' normally.
        //
        // Restricted to a plain GR sequence: the byte after SS2/SS3 has its
        // own rules (src/coding.c:3720-3742) which are not implemented here,
        // and those rows already agree with GNU.
        if shift_bytes == 0
            && rest[1..width].iter().any(|&position| {
                position < 0x20
                    || (0x80..0xA0).contains(&position)
                    || (b & 0x80) != (position & 0x80)
            })
        {
            return invalid_code(unit, sink);
        }
        match decode_euc_register(slot.2.as_ref(), rest) {
            Some((ch, consumed)) => {
                unit.rewind();
                unit.take(shift_bytes + consumed)?;
                sink.push(ch, register);
                Ok(())
            }
            None => invalid_code(unit, sink),
        }
    })
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// JIS code point (jisx0208 row/cell) -> the two Shift-JIS bytes. Mirrors
/// `JIS_TO_SJIS` (coding.h).
fn jis_to_sjis(code: u32) -> (u8, u8) {
    let j1 = (code >> 8) as i32;
    let j2 = (code & 0xFF) as i32;
    let (s1, s2) = if j1 & 1 != 0 {
        (
            j1 / 2 + if j1 < 0x5F { 0x71 } else { 0xB1 },
            j2 + if j2 >= 0x60 { 0x20 } else { 0x1F },
        )
    } else {
        (j1 / 2 + if j1 < 0x5F { 0x70 } else { 0xB0 }, j2 + 0x7E)
    };
    (s1 as u8, s2 as u8)
}

/// Two Shift-JIS bytes -> the JIS code point. Mirrors `SJIS_TO_JIS` (coding.h).
fn sjis_to_jis(s1: u8, s2: u8) -> u32 {
    let s1 = s1 as i32;
    let s2 = s2 as i32;
    let (j1, j2) = if s2 >= 0x9F {
        (s1 * 2 - if s1 >= 0xE0 { 0x160 } else { 0xE0 }, s2 - 0x7E)
    } else {
        (
            s1 * 2 - if s1 >= 0xE0 { 0x161 } else { 0xE1 },
            s2 - if s2 >= 0x7F { 0x20 } else { 0x1F },
        )
    };
    ((j1 << 8) | j2) as u32
}

/// Charset list of a Shift-JIS coding system (`(ascii katakana-jisx0201
/// japanese-jisx0208 …)`), or `None` if `coding` is not a shift-jis type.
fn sjis_charsets<H: TextHost>(ctx: &H, coding: RuntimeCodingSystem) -> Option<Vec<SymId>> {
    let view = ctx.coding_systems().registered_coding(coding)?;
    let info = view.attrs();
    if resolve_sym(info.coding_type) != "shift-jis" || info.charset_list.len() < 3 {
        return None;
    }
    Some(info.charset_list.clone())
}

/// Encode `s` as Shift-JIS: ASCII as-is, half-width katakana as `code | 0x80`,
/// and JISX0208 kanji through the `JIS_TO_SJIS` shift into two bytes.
fn encode_via_sjis(
    s: &neovm_value::heap_types::LispString,
    charsets: &[SymId],
    default_char: Option<u32>,
) -> Vec<u8> {
    use crate::emacs_core::charset::charset_encode_char;
    let kana = charsets[1];
    let kanji = charsets[2];
    let dc = default_char.unwrap_or(0x20);
    let mut out = Vec::with_capacity(s.sbytes());
    let emit_char = |code: u32, out: &mut Vec<u8>| -> bool {
        if code < 0x80 {
            out.push(code as u8);
            true
        } else if let Some(k) = charset_encode_char(kana, i64::from(code)) {
            out.push((k as u8) | 0x80);
            true
        } else if let Some(j) = charset_encode_char(kanji, i64::from(code)) {
            let (s1, s2) = jis_to_sjis(j as u32);
            out.push(s1);
            out.push(s2);
            true
        } else {
            false
        }
    };
    for code in coding_source_codepoints(s) {
        if neovm_value::emacs_char::char_byte8_p(code) {
            out.push(neovm_value::emacs_char::char_to_byte8(code));
            continue;
        }
        if !emit_char(code, &mut out) && !emit_char(dc, &mut out) {
            // Deliberate safety divergence from GNU Emacs 31.1: when
            // re-encoding an unencodable non-ASCII `default_char` fails in
            // `encode_coding_sjis` (`src/coding.c:4949-4982`), GNU dereferences
            // a NULL charset pointer; Neomacs falls back to ASCII space.
            out.push(b' ');
        }
    }
    out
}

/// Two Shift-JIS-2004 plane-2 bytes -> JISX0213-2 code point. Mirrors
/// `SJIS_TO_JIS2` (`src/coding.h:582-605`).
fn sjis_to_jis2(s1: u8, s2: u8) -> u32 {
    let s1 = s1 as i32;
    let s2 = s2 as i32;
    let (j1, j2) = if s2 >= 0x9F {
        let j1 = match s1 {
            0xF0 => 0x28,
            0xF1 => 0x24,
            0xF2 => 0x2C,
            0xF3 => 0x2E,
            _ => 0x6E + (s1 - 0xF4) * 2,
        };
        (j1, s2 - 0x7E)
    } else {
        let j1 = if s1 <= 0xF2 {
            0x21 + (s1 - 0xF0) * 2
        } else if s1 <= 0xF4 {
            0x2D + (s1 - 0xF3) * 2
        } else {
            0x6F + (s1 - 0xF5) * 2
        };
        (j1, s2 - if s2 >= 0x7F { 0x20 } else { 0x1F })
    };
    ((j1 << 8) | j2) as u32
}

/// Decode Shift-JIS bytes: ASCII, half-width katakana (0xA1-0xDF), and the
/// two-byte JISX0208/JISX0213 sequences (`SJIS_TO_JIS` / `SJIS_TO_JIS2`);
/// other bytes become eight-bit raw.
/// GNU `decode_coding_sjis` (src/coding.c:4679-4785).
///
/// A Shift-JIS lead byte is followed by `ONE_MORE_BYTE (c1)` (:4747), so a
/// lead byte that ends the source stops the decoder at `src_base` -- which is
/// the whole reason this function reports what it consumed.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn decode_via_sjis(bytes: &[u8], charsets: &[SymId], eol: DosEolLookahead) -> DecodedSource {
    let kana = charsets[1];
    let kanji = charsets[2];
    let kanji2 = charsets.get(3).copied();
    decode_units(bytes, eol, |unit, sink| {
        let b = unit.byte()?;
        // Half-width katakana annotates the `katakana-jisx0201` charset,
        // two-byte sequences annotate the JISX0208/JISX0213 charset; ASCII and
        // raw bytes carry no `charset` property.
        if b < 0x80 {
            sink.push(u32::from(b), None);
            return Ok(());
        }
        if (0xA1..=0xDF).contains(&b) {
            return match crate::emacs_core::charset::charset_decode_char(kana, i64::from(b & 0x7F))
            {
                Some(ch) => {
                    sink.push(ch as u32, Some(kana));
                    Ok(())
                }
                None => invalid_code(unit, sink),
            };
        }
        if (0x81..=0x9F).contains(&b) || (0xE0..=0xEF).contains(&b) {
            let trail = unit.byte()?;
            // GNU `src/coding.c:4748`: `if (c1 < 0x40 || c1 == 0x7F || c1 > 0xFC)`.
            if !(0x40..=0xFC).contains(&trail) || trail == 0x7F {
                return invalid_code(unit, sink);
            }
            let jis = sjis_to_jis(b, trail);
            return match crate::emacs_core::charset::charset_decode_char(kanji, i64::from(jis)) {
                Some(ch) => {
                    sink.push(ch as u32, Some(kanji));
                    Ok(())
                }
                None => invalid_code(unit, sink),
            };
        }
        if (0xF0..=0xFC).contains(&b)
            && let Some(kanji2) = kanji2
        {
            let trail = unit.byte()?;
            if !(0x40..=0xFC).contains(&trail) || trail == 0x7F {
                return invalid_code(unit, sink);
            }
            let jis = sjis_to_jis2(b, trail);
            return match crate::emacs_core::charset::charset_decode_char(kanji2, i64::from(jis)) {
                Some(ch) => {
                    sink.push(ch as u32, Some(kanji2));
                    Ok(())
                }
                None => invalid_code(unit, sink),
            };
        }
        invalid_code(unit, sink)
    })
}

/// Returns `Some(imap)` if `coding` is utf-7 (`imap=false`) or utf-7-imap.
/// Whether a byte is in UTF-7's directly-encoded set (passed through literally).
fn utf7_direct(c: u8, imap: bool) -> bool {
    matches!(c, b'\t' | b'\n' | b'\r')
        || if imap {
            (0x20..=0x25).contains(&c) || (0x27..=0x7E).contains(&c)
        } else {
            (0x20..=0x2A).contains(&c) || (0x2C..=0x5B).contains(&c) || (0x5D..=0x7D).contains(&c)
        }
}

/// Encode a single Emacs character code into UTF-16BE units matching GNU
/// `encode_coding_utf_16` (`src/coding.c:1728-1749`) as invoked by
/// `utf-7-encode` (`lisp/international/utf-7.el:104`).
///
/// Any code above `MAX_UNICODE_CHAR` (`0x10_FFFF`, including raw byte8 chars)
/// is replaced with `default_char` (space, `0x20`), while surrogates and BMP
/// scalars emit their 16-bit unit verbatim.
fn push_utf16be_emacs_char(out: &mut Vec<u8>, code: u32, default_char: u32) {
    let c = if code > 0x10_FFFF { default_char } else { code };
    if c < 0x1_0000 {
        push_utf16_unit(out, Utf16Endian::Big, c as u16);
    } else {
        let scalar = c - 0x1_0000;
        let high = ((scalar >> 10) + 0xD800) as u16;
        let low = ((scalar & 0x3FF) + 0xDC00) as u16;
        push_utf16_unit(out, Utf16Endian::Big, high);
        push_utf16_unit(out, Utf16Endian::Big, low);
    }
}

/// Encode `s` as UTF-7 (RFC 2152) / modified UTF-7 (IMAP, RFC 2060): direct
/// characters pass through; runs of other characters are emitted as modified
/// Base64 of their UTF-16BE units between the shift char (`+`/`&`) and `-`.
fn encode_via_utf7(s: &neovm_value::heap_types::LispString, imap: bool) -> Vec<u8> {
    let esc = if imap { b'&' } else { b'+' };
    let chars: Vec<u32> = coding_source_codepoints(s).collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c < 0x80 && utf7_direct(c as u8, imap) {
            out.push(c as u8);
            i += 1;
        } else if c == u32::from(esc) {
            out.push(esc);
            out.push(b'-');
            i += 1;
        } else {
            out.push(esc);
            let mut units = Vec::new();
            while i < chars.len() {
                let cc = chars[i];
                if (cc < 0x80 && utf7_direct(cc as u8, imap)) || cc == u32::from(esc) {
                    break;
                }
                push_utf16be_emacs_char(&mut units, cc, 0x20);
                i += 1;
            }
            let mut b64 = neovm_value::strings_core::base64_standard_encode_unpadded(&units);
            if imap {
                b64 = b64.replace('/', ",");
            }
            // Match `utf-7-encode` (`lisp/international/utf-7.el:104-112`):
            // `base64-encode-region` wraps at 76 columns and `(skip-chars-forward "^= \t\n")`
            // deletes everything from the first newline onward.
            let truncated = &b64.as_bytes()[..b64.len().min(76)];
            out.extend_from_slice(truncated);
            if imap || i < chars.len() {
                out.push(b'-');
            }
        }
    }
    out
}

/// Charset list of the chinese-hz (HZ-GB-2312) coding system, or `None`.
fn chinese_hz_charset<H: TextHost>(ctx: &H, coding: RuntimeCodingSystem) -> Option<SymId> {
    let view = ctx.coding_systems().registered_coding(coding)?;
    let info = view.attrs();
    if info.coding_type != intern("utf-8") {
        return None;
    }
    let hooks = [info.pre_write_conversion, info.post_read_conversion];
    if hooks[0] != Some(intern("pre-write-encode-hz"))
        && hooks[1] != Some(intern("post-read-decode-hz"))
    {
        return None;
    }
    info.charset_list.get(1).copied()
}

/// Encode `s` as HZ-GB-2312 (RFC 1843), matching `pre-write-encode-hz`
/// (`lisp/language/china-util.el:136-180`): ASCII passes through (`~` doubled
/// to `~~`), GB2312 switches via `~{`...`~}`, and non-GB2312 non-ASCII chars
/// are formatted as `\uXXXX` / `\UXXXXXXXX`.
fn encode_via_hz(
    s: &neovm_value::heap_types::LispString,
    gb2312: SymId,
    _default_char: Option<u32>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.sbytes());
    let mut in_gb = false;
    for code in coding_source_codepoints(s) {
        if code < 0x80 {
            if in_gb {
                out.extend_from_slice(b"~}");
                in_gb = false;
            }
            if code == u32::from(b'~') {
                out.extend_from_slice(b"~~");
            } else {
                out.push(code as u8);
            }
        } else if let Some(gbcode) =
            crate::emacs_core::charset::charset_encode_char(gb2312, i64::from(code))
        {
            if !in_gb {
                out.extend_from_slice(b"~{");
                in_gb = true;
            }
            out.push(((gbcode >> 8) & 0x7F) as u8);
            out.push((gbcode & 0x7F) as u8);
        } else {
            if in_gb {
                out.extend_from_slice(b"~}");
                in_gb = false;
            }
            let escaped = if code < 0x1_0000 {
                format!("\\u{code:04X}")
            } else {
                format!("\\U{code:08X}")
            };
            out.extend_from_slice(escaped.as_bytes());
        }
    }
    if in_gb {
        out.extend_from_slice(b"~}");
    }
    out
}

/// Characters consumed by GNU's non-CCL coding encoders.
///
/// `consume_chars` in GNU `src/coding.c` reads a multibyte source normally. For
/// a unibyte source, however, it recognizes any valid embedded Emacs multibyte
/// sequence as one character and promotes every other high octet to a byte8
/// character. Keeping that policy in one iterator prevents individual codecs
/// from accidentally treating unibyte octets as Latin-1 Unicode scalars.
struct CodingSourceCodepoints<'a> {
    bytes: &'a [u8],
    pos: usize,
    char_idx: usize,
    multibyte: bool,
}

impl CodingSourceCodepoints<'_> {
    /// Advance and return `(property_pos, codepoint)`, where `property_pos` is
    /// the character index for multibyte strings and the byte offset for
    /// unibyte strings (matching GNU `consume_chars`, `src/coding.c:7665-7680`).
    fn next_with_pos(&mut self) -> Option<(usize, u32)> {
        let source = self.bytes.get(self.pos..)?;
        if source.is_empty() {
            return None;
        }
        let prop_pos = if self.multibyte {
            self.char_idx
        } else {
            self.pos
        };
        let (code, len) = if self.multibyte
            || neovm_value::emacs_char::multibyte_length(source, true).is_some()
        {
            let (c, n) = neovm_value::emacs_char::string_char(source);
            (c.code(), n)
        } else {
            (neovm_value::emacs_char::unibyte_to_char(source[0]), 1)
        };
        self.pos += len;
        self.char_idx += 1;
        Some((prop_pos, code))
    }
}

impl Iterator for CodingSourceCodepoints<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_with_pos().map(|(_, code)| code)
    }
}

fn coding_source_codepoints(s: &neovm_value::heap_types::LispString) -> CodingSourceCodepoints<'_> {
    CodingSourceCodepoints {
        bytes: s.as_bytes(),
        pos: 0,
        char_idx: 0,
        multibyte: s.is_multibyte(),
    }
}

/// Whether `coding` is the emacs-mule coding system (Emacs's old internal
/// multibyte representation as a coding system).
fn is_emacs_mule<H: TextHost>(ctx: &H, coding: RuntimeCodingSystem) -> bool {
    ctx.coding_systems()
        .registered_coding(coding)
        .is_some_and(|view| view.coding_type() == intern("emacs-mule"))
}

/// True when an in-place encode runs a Lisp `:pre-write-conversion`.
///
/// Built-in `utf-7` / `utf-7-imap` and `chinese-hz` hooks execute in Lisp just
/// as in GNU Emacs (`lisp/international/utf-7.el`, `lisp/language/china-util.el`).
/// Any Lisp pre-write hook runs between the deleting after-change and the
/// insertion after-change (`coding.c:8349-8358, 8466`).
fn in_place_encode_runs_lisp_pre_write<H: TextHost>(ctx: &H, coding: RuntimeCodingSystem) -> bool {
    let Some((hook, _)) = coding_conversion_hook(ctx, coding, true) else {
        return false;
    };
    !matches!(resolve_sym(hook), "in-is13194-pre-write-conversion")
}

/// Return the `:pre-write-conversion` (when `encode`) or `:post-read-conversion`
/// (otherwise) hook function of `coding`, together with the coding system's
/// base `:coding-type` name, when the hook should be run by the generic
/// codec path.
///
/// GNU's coding pipeline runs `CODING_ATTR_PRE_WRITE` before encoding and
/// `CODING_ATTR_POST_READ` after decoding (src/coding.c
/// `encode_coding_object` / `decode_coding_object`).  The mnemonic VIQR coding
/// (`vietnamese-viqr`, base `:coding-type` utf-8) and a few others rely on
/// these elisp hooks for the actual character translation; without them the
/// generic codec is a pass-through (and, for VIQR specifically, would drop
/// every non-ASCII character because the family is unknown).
///
/// Codings that neomacs already routes through a dedicated codec (utf-7, hz,
/// emacs-mule, …) reimplement their conversion entirely in Rust and must NOT
/// re-run the hook, so this returns `None` for them; the caller only consults
/// it on the otherwise-generic branch.
fn coding_conversion_hook<H: TextHost>(
    ctx: &H,
    coding: RuntimeCodingSystem,
    encode: bool,
) -> Option<(SymId, SymId)> {
    let view = ctx.coding_systems().registered_coding(coding)?;
    let hook = if encode {
        view.pre_write_conversion()
    } else {
        view.post_read_conversion()
    }?;
    Some((hook, view.coding_type()))
}

/// True only when Neomacs's native Rust codec already subsumes the exact
/// built-in Lisp conversion hook attached to `coding`:
/// - `utf-7` / `utf-7-imap` and `chinese-hz` reimplement their built-in Lisp
///   hooks in Rust.
/// - `compound-text-with-extensions` and `in-is13194-devanagari` are pre-existing
///   `full_iso` codecs whose built-in Lisp hooks (`ctext-*`, `in-is13194-*`)
///   were previously bypassed by `!dedicated_codec`.
///
/// User-installed hooks via `coding-system-put` (including overrides on `utf-7`,
/// `chinese-hz`, `compound-text-with-extensions`, and any hook on `iso-latin-1`,
/// `euc-jp`, `shift_jis`, `iso-2022`, `ccl`, etc.) are NOT subsumed and execute
/// in Lisp.
fn codec_subsumes_conversion_hook(codecs: &ResolvedCodecs, hook: SymId, encode: bool) -> bool {
    if codecs.full_iso.is_some() || codecs.euc.is_some() {
        return if encode {
            hook == intern("in-is13194-pre-write-conversion")
        } else {
            hook == intern("in-is13194-post-read-conversion")
        };
    }
    false
}

/// True when GNU's `code_convert_string` identity fast path applies: the coding
/// is `:ascii-compatible-p`, the input `args[0]` is pure ASCII, and no
/// end-of-line conversion is required (unix EOL, or no `\n`/`\r` to convert).
/// In that case GNU returns the string unchanged and never enters
/// encode/decode_coding_object, so the pre/post-conversion hooks do not run.
fn coding_ascii_identity_fast_path<H: TextHost>(
    ctx: &H,
    coding: RuntimeCodingSystem,
    args: &[Value],
    encode: bool,
    eol_conversion: crate::emacs_core::coding::EolConversion,
) -> bool {
    let Some(view) = ctx.coding_systems().registered_coding(coding) else {
        return false;
    };
    if !view.ascii_compatible_p() {
        return false;
    }
    let Some(string) = args[0].as_lisp_string() else {
        return false;
    };
    let bytes = string.as_bytes();
    // For both unibyte and all-ASCII multibyte strings every storage byte is
    // < 0x80 (eight-bit and multibyte chars use >= 0x80 lead bytes).
    if !bytes.is_ascii() {
        return false;
    }
    // EOL conversion forces the slow path unless the coding is unix EOL or the
    // relevant newline byte is absent.  GNU tests `CODING_ID_EOL_TYPE
    // (coding.id)` (src/coding.c:9612), which is the eol type of the RESOLVED
    // system -- `raw-text-unix`'s own `Qunix`, not the undecided one its base
    // `raw-text` carries.  `coding_name_eol` is that resolution, and it is the
    // same function the conversion itself uses, so the fast path and the
    // conversion cannot disagree about whether EOL work is owed.
    //
    // `inhibit_eol_conversion` is the middle term of GNU's three-way escape
    // (src/coding.c:9613-9615), and it is observable through this path rather
    // than only through the text: taking the fast path returns a MULTIBYTE
    // string on decode where the slow `raw-text` decoder builds a unibyte one.
    // Measured under GNU 31.0.90, `(decode-coding-string "a\r\n" 'raw-text)` is
    // unibyte normally and multibyte under `inhibit-eol-conversion'.
    if eol_conversion == crate::emacs_core::coding::EolConversion::Inhibited {
        return true;
    }
    match runtime_coding_eol(ctx.coding_systems(), coding) {
        EolType::Unix => true,
        _ => {
            let needle = if encode { b'\n' } else { b'\r' };
            !bytes.contains(&needle)
        }
    }
}

#[derive(Clone, Copy)]
enum PreWriteFailurePolicy {
    Propagate,
    IgnoreSignals,
}

/// Build (and evaluate) the elisp form that mirrors GNU's
/// `encode_coding_object` pre-write protocol: insert `src` into a fresh
/// conversion work buffer, call `(FN (point-min) (point-max))`, and return the
/// text of whatever buffer is current afterwards (the hook is allowed to switch
/// to its own buffer, as `viqr-pre-write-conversion` does).  Both work buffers
/// are killed.  Returns the transformed multibyte string `Value`.
fn run_pre_write_conversion<H: TextHost>(
    ctx: &mut H,
    hook: SymId,
    src: Value,
    failure_policy: PreWriteFailurePolicy,
) -> EvalResult {
    // `src` is a heap Value that must survive the allocations performed while
    // building the form below (exact GC does not scan Rust locals).  Root it on
    // the specpdl for the duration of construction; `eval_sub` then roots the
    // finished form itself.
    let root_scope = ctx.save_specpdl_roots();
    ctx.push_specpdl_root(src);
    let form = build_pre_write_form(hook, src, failure_policy);
    ctx.restore_specpdl_roots(root_scope);
    ctx.eval_sub(form)
}

fn build_pre_write_form(hook: SymId, src: Value, failure_policy: PreWriteFailurePolicy) -> Value {
    // (save-current-buffer
    //   (let ((src-buf (generate-new-buffer " *code-conversion-work*")))
    //     (unwind-protect
    //         (progn
    //           (with-current-buffer src-buf (insert SRC))
    //           (set-buffer src-buf)
    //           (funcall 'FN (point-min) (point-max))
    //           (prog1 (buffer-string)
    //             (unless (eq (current-buffer) src-buf)
    //               (kill-buffer (current-buffer)))))
    //       (when (buffer-live-p src-buf) (kill-buffer src-buf)))))
    // `save-current-buffer` restores the caller's buffer after the hook (which
    // may `set-buffer` to its own work buffer and which we then kill).
    let src_buf = Value::symbol("--neovm-cc-src-buf");
    let gen_buf = Value::list(vec![
        Value::symbol("generate-new-buffer"),
        Value::string(" *code-conversion-work*"),
    ]);
    let binding = Value::list(vec![Value::list(vec![src_buf, gen_buf])]);
    let insert_form = Value::list(vec![
        Value::symbol("with-current-buffer"),
        src_buf,
        Value::list(vec![Value::symbol("insert"), src]),
    ]);
    let set_buf = Value::list(vec![Value::symbol("set-buffer"), src_buf]);
    let call = Value::list(vec![
        Value::symbol("funcall"),
        quote_value(Value::symbol(resolve_sym(hook))),
        Value::list(vec![Value::symbol("point-min")]),
        Value::list(vec![Value::symbol("point-max")]),
    ]);
    // GNU safe_calln catches signals while the conversion buffer is live,
    // so even a failed hook contributes edits it made before signaling.
    // A matched throw remains a nonlocal exit and skips byte publication.
    let call = match failure_policy {
        PreWriteFailurePolicy::Propagate => call,
        PreWriteFailurePolicy::IgnoreSignals => Value::list(vec![
            Value::symbol("condition-case"),
            Value::NIL,
            call,
            Value::list(vec![Value::T, Value::NIL]),
        ]),
    };
    let kill_current = Value::list(vec![
        Value::symbol("unless"),
        Value::list(vec![
            Value::symbol("eq"),
            Value::list(vec![Value::symbol("current-buffer")]),
            src_buf,
        ]),
        Value::list(vec![
            Value::symbol("kill-buffer"),
            Value::list(vec![Value::symbol("current-buffer")]),
        ]),
    ]);
    let result = Value::list(vec![
        Value::symbol("prog1"),
        Value::list(vec![Value::symbol("buffer-string")]),
        kill_current,
    ]);
    let body = Value::list(vec![
        Value::symbol("progn"),
        insert_form,
        set_buf,
        call,
        result,
    ]);
    let cleanup = Value::list(vec![
        Value::symbol("when"),
        Value::list(vec![Value::symbol("buffer-live-p"), src_buf]),
        Value::list(vec![Value::symbol("kill-buffer"), src_buf]),
    ]);
    let unwind = Value::list(vec![Value::symbol("unwind-protect"), body, cleanup]);
    let let_form = Value::list(vec![Value::symbol("let"), binding, unwind]);
    Value::list(vec![Value::symbol("save-current-buffer"), let_form])
}

/// Mirror GNU's `decode_coding_object` post-read protocol (`src/coding.c:8152-8197`):
/// when decoding into a unibyte destination buffer (`!target_multibyte`), the
/// decoder writes internal UTF-8 bytes (and raw single bytes for `CHAR_BYTE8_P`)
/// into that unibyte buffer and runs `CODING_ATTR_POST_READ` IN that unibyte
/// buffer so hook-inserted multibyte characters truncate to their low byte,
/// passing `coding->produced_char` (decoded character count, not byte length)
/// as `LEN` and updating `coding->produced_char += Z - prev_Z` afterwards.
fn run_post_read_conversion<H: TextHost>(
    ctx: &mut H,
    hook: SymId,
    text: Value,
    target_multibyte: bool,
) -> Result<(Value, i64), neovm_value::error::Flow> {
    let decoded_ls = ctx.lisp_string(text).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), text],
        )
    })?;
    let decoded_chars = decoded_ls.schars();
    let (hook_input, initial_units) = if target_multibyte {
        (text, decoded_chars)
    } else {
        let unibyte_ls = coding_result_for_buffer_multibyte(decoded_ls, false);
        let initial_bytes = unibyte_ls.sbytes();
        (Value::heap_string(unibyte_ls), initial_bytes)
    };
    // `hook_input` is a heap Value that must survive form-construction allocations.
    let root_scope = ctx.save_specpdl_roots();
    ctx.push_specpdl_root(hook_input);
    let form = build_post_read_form(hook, hook_input, decoded_chars, target_multibyte);
    ctx.restore_specpdl_roots(root_scope);
    let pair = ctx.eval_sub(form)?;
    let hook_val = pair.cons_car();
    check_post_read_return(hook_val)?;
    let result = pair.cons_cdr();
    let result_ls = ctx.lisp_string(result).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), result],
        )
    })?;
    // GNU `coding->produced_char += Z - prev_Z` (src/coding.c:8194): signed
    // (`ptrdiff_t`), NOT clamped at zero; in a unibyte buffer `Z - BEG` is the
    // byte count (`schars() == sbytes()`); in a multibyte buffer it is the char
    // count (`schars()`).
    let final_units = result_ls.schars();
    let delta = final_units as i64 - initial_units as i64;
    let produced_chars = decoded_chars as i64 + delta;
    Ok((result, produced_chars))
}

/// How GNU invokes a buffer `:post-read-conversion`.
///
/// `decode_coding_object` uses `safe_calln` (coding.c:8191). `decode_coding_gap`
/// (`insert-file-contents`) uses `calln` (coding.c:8024). Both then run
/// `CHECK_FIXNAT` only if the call returned.
enum PostReadSignalPolicy {
    /// `safe_calln`: a signal becomes nil. A throw still escapes.
    MuteSignals,
    /// `calln`: a signal escapes as itself.
    Propagate,
}

fn post_read_call_form(hook: SymId, produced: i64, policy: PostReadSignalPolicy) -> Value {
    let call = Value::list(vec![
        Value::symbol("funcall"),
        quote_value(Value::from_sym_id(hook)),
        Value::fixnum(produced),
    ]);
    match policy {
        PostReadSignalPolicy::Propagate => call,
        // Qt handler, matching `internal_condition_case_n` in `safe_calln`.
        // `CHECK_FIXNAT` then runs outside it (coding.c:8193), so a muted
        // error reaches the caller as `wrong-type-argument` and
        // `decode_coding_object` does not restore `Vdeactivate_mark`
        // (coding.c:8260).
        PostReadSignalPolicy::MuteSignals => Value::list(vec![
            Value::symbol("condition-case"),
            Value::NIL,
            call,
            Value::list(vec![Value::T, Value::NIL]),
        ]),
    }
}

/// Validate the return value of a `:post-read-conversion` hook against GNU
/// `CHECK_FIXNAT (val)` (`src/coding.c:8026, 8193`).
fn check_post_read_return(value: Value) -> Result<(), neovm_value::error::Flow> {
    if !matches!(value.as_fixnum(), Some(n) if n >= 0) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), value],
        ));
    }
    Ok(())
}

/// Evaluate the post-read hook and apply `CHECK_FIXNAT` to a returned value.
fn eval_post_read_hook<H: TextHost>(
    ctx: &mut H,
    hook: SymId,
    produced: i64,
    policy: PostReadSignalPolicy,
) -> Result<(), neovm_value::error::Flow> {
    let form = post_read_call_form(hook, produced, policy);
    let value = ctx.eval_sub(form)?;
    check_post_read_return(value)
}

/// `:post-read-conversion` in the buffer after-change left current.
///
/// GNU calls the hook with `coding->produced_char`, point at the insertion
/// origin, and undo disabled, then adds `Z - prev_Z` (coding.c:8180-8195).
/// The caller has already placed point when the hook must not see a
/// `set-buffer` from after-change.
fn run_post_read_in_current_buffer<H: TextHost>(
    ctx: &mut H,
    hook: SymId,
    produced: i64,
) -> Result<i64, neovm_value::error::Flow> {
    let buffer_id = ctx
        .buffers()
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("Selecting deleted buffer")]))?;
    let buffer = ctx
        .buffers()
        .get(buffer_id)
        .ok_or_else(|| signal("error", vec![Value::string("Selecting deleted buffer")]))?;
    let old_chars = buffer.total_char_len().get() as i64;
    let undo = neovm_value::error::RetainedLispValue::from(buffer.get_undo_list());
    ctx.buffers_view_mut()
        .set_buffer_undo_list(buffer_id, Value::T)
        .ok_or_else(|| signal("error", vec![Value::string("Selecting deleted buffer")]))?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Buffer insertion and in-place region conversion are
        // `decode_coding_object` (coding.c:8191), not the file gap.
        eval_post_read_hook(ctx, hook, produced, PostReadSignalPolicy::MuteSignals)?;
        let measured = ctx
            .buffers()
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("Selecting deleted buffer")]))?;
        let char_delta = measured.total_char_len().get() as i64 - old_chars;
        produced.checked_add(char_delta).ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Invalid decoded buffer endpoint")],
            )
        })
    }));
    let restored = ctx
        .buffers_view_mut()
        .set_buffer_undo_list(buffer_id, undo.current());
    let produced = match result {
        Ok(result) => result?,
        Err(panic) => std::panic::resume_unwind(panic),
    };
    restored.ok_or_else(|| signal("error", vec![Value::string("Selecting deleted buffer")]))?;
    Ok(produced)
}

/// True when this decode will run a Lisp `:post-read-conversion` after the
/// object notification. The built-in hooks a native codec already performed
/// are not that call.
fn buffer_post_read_follows<H: TextHost>(
    ctx: &H,
    coding: RuntimeCodingSystem,
    codecs: &ResolvedCodecs,
) -> bool {
    coding_conversion_hook(ctx, coding, false)
        .is_some_and(|(hook, _)| !codec_subsumes_conversion_hook(codecs, hook, false))
}

fn build_post_read_form(
    hook: SymId,
    text: Value,
    produced_chars: usize,
    target_multibyte: bool,
) -> Value {
    // (with-temp-buffer
    //   [(set-buffer-multibyte nil)]   ; when !target_multibyte
    //   (insert TEXT)
    //   (goto-char (point-min))
    //   (cons (condition-case nil (funcall 'FN PRODUCED_CHARS) (t nil))
    //         (buffer-string)))
    // Matches GNU `decode_coding_object` (`src/coding.c:8191-8193`): `safe_calln`
    // followed by `CHECK_FIXNAT`.
    let call = post_read_call_form(
        hook,
        produced_chars as i64,
        PostReadSignalPolicy::MuteSignals,
    );
    let mut forms = Vec::with_capacity(if target_multibyte { 4 } else { 5 });
    forms.push(Value::symbol("with-temp-buffer"));
    if !target_multibyte {
        forms.push(Value::list(vec![
            Value::symbol("set-buffer-multibyte"),
            Value::NIL,
        ]));
    }
    forms.push(Value::list(vec![Value::symbol("insert"), text]));
    forms.push(Value::list(vec![
        Value::symbol("goto-char"),
        Value::list(vec![Value::symbol("point-min")]),
    ]));
    forms.push(Value::list(vec![
        Value::symbol("cons"),
        call,
        Value::list(vec![Value::symbol("buffer-string")]),
    ]));
    Value::list(forms)
}

/// `'value` -> `(quote value)`.
fn quote_value(value: Value) -> Value {
    Value::list(vec![Value::symbol("quote"), value])
}

/// Standard UTF-8 encoding of a Lisp string (GNU `CHAR_STRING` per character):
/// eight-bit characters become their single raw byte, everything else its
/// plain UTF-8 bytes. This is what raw-text/no-conversion and the UTF-8 codec
/// emit for the character payload.
fn encode_utf8_plain(s: &neovm_value::heap_types::LispString) -> Vec<u8> {
    if s.is_multibyte() {
        // Canonical Emacs UTF-8 already has the bytes GNU emits; only byte8
        // characters shrink (coding.c:1456-1479, character.c:710-738).
        return neovm_value::emacs_char::str_as_unibyte(s.as_bytes());
    }
    // GNU consume_chars recognizes embedded sequences in unibyte text
    // (coding.c:7666-7676). Only valid C0/C1 byte8 pairs change their bytes
    // when encode_coding_utf_8 emits them. Other valid sequences and isolated
    // high bytes round-trip unchanged, so copy the runs between those pairs.
    // Unlike canonical multibyte input, unibyte input can contain malformed
    // or truncated C0/C1 leads; preserve those octets instead of consuming two.
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(s.sbytes());
    let mut position = 0;
    while position < bytes.len() {
        let next = memchr::memchr2(0xc0, 0xc1, &bytes[position..])
            .map_or(bytes.len(), |offset| position + offset);
        out.extend_from_slice(&bytes[position..next]);
        position = next;
        if position == bytes.len() {
            break;
        }
        if let Some(&continuation) = bytes.get(position + 1)
            && continuation & 0xc0 == 0x80
        {
            out.push(0x80 | ((bytes[position] & 1) << 6) | (continuation & 0x3f));
            position += 2;
        } else {
            out.push(bytes[position]);
            position += 1;
        }
    }
    out
}

/// Decode raw-text / no-conversion: ASCII bytes stay ASCII, every other byte
/// becomes an eight-bit raw character.
fn decode_raw_text_multibyte(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
    for &b in bytes {
        let code = if b < 0x80 {
            u32::from(b)
        } else {
            neovm_value::emacs_char::unibyte_to_char(b)
        };
        let n = neovm_value::emacs_char::char_string(code, &mut buf);
        out.extend_from_slice(&buf[..n]);
    }
    out
}

/// GNU's retained undecided decoder is raw text, including the DOS decoder's
/// unconsumed terminal CR (coding.c:5267). The next read supplies its lookahead.
fn decode_raw_text_source(bytes: &[u8], eol: DosEolLookahead) -> DecodedSource {
    decode_units_with(bytes, eol, AsciiRuns::Identity, invalid_code)
}

/// The emacs-mule leading byte(s) for a charset's emacs-mule id
/// (`EMACS_MULE_LEADING_CODES`, coding.c): direct (`id`) for id < 0xA0, else a
/// private leading code 0x9A-0x9D followed by `id`.
fn emacs_mule_leading(id: i64) -> Vec<u8> {
    let id = id as u8;
    match id {
        _ if id < 0xA0 => vec![id],
        0xA0..=0xDF => vec![0x9A, id],
        0xE0..=0xEF => vec![0x9B, id],
        0xF0..=0xF4 => vec![0x9C, id],
        _ => vec![0x9D, id],
    }
}

/// Encode `s` as emacs-mule.
fn encode_via_emacs_mule(
    s: &neovm_value::heap_types::LispString,
    default_char: Option<u32>,
) -> Vec<u8> {
    let dc = default_char.unwrap_or(0x20);
    if emacs_mule_prepared_enabled() {
        return encode_via_emacs_mule_prepared_with_default(s, dc);
    }
    encode_via_emacs_mule_legacy(s, dc)
}

/// Process configuration only, shared by all mutators. OnceLock publishes the
/// initialized boolean safely; it holds no Lisp values or runtime registry.
fn emacs_mule_prepared_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("NEOVM_EMACS_MULE_PREPARED")
            .is_ok_and(|value| matches!(value.as_str(), "1" | "on" | "true"))
    })
}

fn encode_via_emacs_mule_legacy(s: &neovm_value::heap_types::LispString, dc: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.sbytes());
    let emit_char = |code: u32, out: &mut Vec<u8>| -> bool {
        if code < 0x80 {
            out.push(code as u8);
            true
        } else if let Some((id, dim, cs_code)) =
            crate::emacs_core::charset::emacs_mule_encode_char(i64::from(code))
        {
            out.extend(emacs_mule_leading(id));
            if dim >= 2 {
                let c = (cs_code | 0x8080) as u32;
                out.push((c >> 8) as u8);
                out.push((c & 0xFF) as u8);
            } else {
                out.push((cs_code | 0x80) as u8);
            }
            true
        } else {
            false
        }
    };
    for code in coding_source_codepoints(s) {
        if neovm_value::emacs_char::char_byte8_p(code) {
            out.push(neovm_value::emacs_char::char_to_byte8(code));
        } else if !emit_char(code, &mut out) && !emit_char(dc, &mut out) {
            // Deliberate safety divergence from GNU Emacs 31.1 (`src/coding.c:2641-2650`):
            // when re-encoding a non-ASCII `default_char` fails, GNU leaves
            // `charset == NULL` and dereferences `CHARSET_DIMENSION(NULL)`.
            // Neomacs falls back to ASCII space (pinned by a Neo-only unit test).
            out.push(b' ');
        }
    }
    out
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// GNU keeps the ordered Mule charset list for the entire encode. This view
/// belongs to this conversion's mutator and resolves candidate maps lazily;
/// the loop runs no Lisp, so the registry cannot change beneath its fallback
/// encoders. Other mutators own independent views and may share immutable maps.
fn encode_via_emacs_mule_prepared(s: &neovm_value::heap_types::LispString) -> Vec<u8> {
    encode_via_emacs_mule_prepared_with_default(s, 0x20)
}

fn encode_via_emacs_mule_prepared_with_default(
    s: &neovm_value::heap_types::LispString,
    dc: u32,
) -> Vec<u8> {
    let mut encoder = crate::emacs_core::charset::EmacsMuleEncoder::new();
    let mut out = Vec::with_capacity(s.sbytes());
    let mut emit_char = |code: u32, out: &mut Vec<u8>| -> bool {
        if code < 0x80 {
            out.push(code as u8);
            true
        } else if let Some((id, dimension, charset_code)) = encoder.encode_char(i64::from(code)) {
            let id = id as u8;
            match id {
                _ if id < 0xa0 => out.push(id),
                0xa0..=0xdf => out.extend_from_slice(&[0x9a, id]),
                0xe0..=0xef => out.extend_from_slice(&[0x9b, id]),
                0xf0..=0xf4 => out.extend_from_slice(&[0x9c, id]),
                _ => out.extend_from_slice(&[0x9d, id]),
            }
            if dimension >= 2 {
                let charset_code = (charset_code | 0x8080) as u32;
                out.push((charset_code >> 8) as u8);
                out.push(charset_code as u8);
            } else {
                out.push((charset_code | 0x80) as u8);
            }
            true
        } else {
            false
        }
    };
    for code in coding_source_codepoints(s) {
        if neovm_value::emacs_char::char_byte8_p(code) {
            out.push(neovm_value::emacs_char::char_to_byte8(code));
        } else if !emit_char(code, &mut out) && !emit_char(dc, &mut out) {
            // Deliberate safety divergence from GNU Emacs 31.1 (`src/coding.c:2641-2650`):
            // when re-encoding a non-ASCII `default_char` fails, GNU leaves
            // `charset == NULL` and dereferences `CHARSET_DIMENSION(NULL)`.
            // Neomacs falls back to ASCII space (pinned by a Neo-only unit test).
            out.push(b' ');
        }
    }
    out
}

/// Decode emacs-mule to Emacs internal bytes.
/// If `coding` is an ISO-2022 coding system that uses escape-sequence
/// designations and/or 7-bit output (iso-2022-jp/cn/kr, the 7bit / 8bit-ss2
/// variants, compound-text/ctext), return its designation state + charset list.
/// The fixed-designation 8-bit EUC profile is handled by `euc_iso2022_spec`.
fn full_iso2022_spec<H: TextHost>(
    ctx: &H,
    coding: RuntimeCodingSystem,
) -> Option<(crate::emacs_core::coding::Iso2022Spec, Vec<SymId>)> {
    let view = ctx.coding_systems().registered_coding(coding)?;
    let info = view.attrs();
    if resolve_sym(info.coding_type) != "iso-2022" {
        return None;
    }
    let spec = crate::emacs_core::coding::iso2022_spec_attrs(info, ctx.symbol_mode())?;
    use crate::emacs_core::coding::IsoFlag;
    if !(spec.flags.contains(IsoFlag::SevenBits) || spec.flags.contains(IsoFlag::Designation)) {
        return None;
    }
    Some((spec, info.charset_list.clone()))
}

fn ccl_encoding_input_eol(source: &neovm_value::heap_types::LispString, eol: EolType) -> Vec<i64> {
    let mut input = Vec::with_capacity(source.schars());
    for code in coding_source_codepoints(source) {
        if code == u32::from(b'\n') {
            match eol {
                EolType::Dos => input.extend([i64::from(b'\r'), i64::from(b'\n')]),
                EolType::Mac => input.push(i64::from(b'\r')),
                EolType::Unix | EolType::Undecided => input.push(i64::from(code)),
            }
        } else {
            input.push(i64::from(code));
        }
    }
    input
}

fn decode_ccl_eol_policy(mut codes: Vec<i64>, eol: EolType) -> Vec<i64> {
    match eol {
        EolType::Dos => {
            let mut decoded = Vec::with_capacity(codes.len());
            let mut index = 0usize;
            while index < codes.len() {
                if codes[index] == i64::from(b'\r')
                    && codes.get(index + 1) == Some(&i64::from(b'\n'))
                {
                    decoded.push(i64::from(b'\n'));
                    index += 2;
                } else {
                    decoded.push(codes[index]);
                    index += 1;
                }
            }
            decoded
        }
        EolType::Mac => {
            for code in &mut codes {
                if *code == i64::from(b'\r') {
                    *code = i64::from(b'\n');
                }
            }
            codes
        }
        EolType::Unix | EolType::Undecided => codes,
    }
}

fn encode_via_ccl_eol(
    source: &neovm_value::heap_types::LispString,
    spec: crate::emacs_core::coding::CclCodingSpec,
    eol: EolType,
    boundary: EncodingBoundary,
    mode: neovm_value::tagged::SymbolMode,
) -> Result<Vec<u8>, neovm_value::error::Flow> {
    let input = ccl_encoding_input_eol(source, eol);
    let output = crate::emacs_core::ccl::execute_compiled_ccl_with_symbols(
        spec.encoder,
        &input,
        boundary.owns_end_of_stream(),
        mode,
    )?;
    Ok(output.into_iter().map(|code| code as u8).collect())
}

fn decode_via_ccl_eol(
    source: &[u8],
    spec: crate::emacs_core::coding::CclCodingSpec,
    eol: EolType,
    mode: neovm_value::tagged::SymbolMode,
) -> Result<Vec<u8>, neovm_value::error::Flow> {
    let input = source
        .iter()
        .map(|byte| i64::from(*byte))
        .collect::<Vec<_>>();
    let output = crate::emacs_core::ccl::execute_compiled_ccl_with_symbols(
        spec.decoder,
        &input,
        true,
        mode,
    )?;
    let output = decode_ccl_eol_policy(output, eol);
    let mut bytes = Vec::with_capacity(output.len());
    let mut buffer = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
    for code in output {
        let code = u32::try_from(code)
            .ok()
            .filter(|code| *code <= neovm_value::emacs_char::MAX_CHAR)
            .unwrap_or(char::REPLACEMENT_CHARACTER as u32);
        let length = neovm_value::emacs_char::char_string(code, &mut buffer);
        bytes.extend_from_slice(&buffer[..length]);
    }
    Ok(bytes)
}

/// The ESC designation sequence loading `charset` into graphic register `reg`
/// (`ENCODE_DESIGNATION`, coding.c): `ESC <I> F` for 94/96-sets, `ESC $ [I] F`
/// for the multi-byte sets (the intermediate `I` is omitted only for the
/// short-form dim-2 G0 case).
fn iso2022_designation_escape(
    reg: usize,
    final_char: i64,
    dim: i64,
    chars_96: bool,
    long_form: bool,
) -> Vec<u8> {
    const I94: [u8; 4] = [b'(', b')', b'*', b'+'];
    const I96: [u8; 4] = [b',', b'-', b'.', b'/'];
    let mut out = vec![0x1B];
    if dim <= 1 {
        out.push(if chars_96 { I96[reg] } else { I94[reg] });
    } else {
        out.push(b'$');
        if chars_96 {
            out.push(I96[reg]);
        } else if long_form || reg != 0 || !(0x40..=0x42).contains(&final_char) {
            out.push(I94[reg]);
        }
    }
    out.push(final_char as u8);
    out
}

/// Append a character's position code as ISO-2022 bytes: graphic-left
/// (`& 0x7F`) or graphic-right (`| 0x80`), one byte per charset dimension.
fn iso2022_emit_code(out: &mut Vec<u8>, code: i64, dim: i64, graphic_right: bool) {
    let mask = |b: i64| {
        if graphic_right {
            (b | 0x80) as u8
        } else {
            (b & 0x7F) as u8
        }
    };
    if dim >= 2 {
        out.push(mask((code >> 8) & 0xFF));
    }
    out.push(mask(code & 0xFF));
}

/// Encode `s` through the full ISO-2022 escape-sequence machine.
#[cfg(test)]
fn encode_via_iso2022(
    s: &neovm_value::heap_types::LispString,
    spec: &crate::emacs_core::coding::Iso2022Spec,
    charset_list: &[SymId],
    boundary: EncodingBoundary,
    state: &mut CodingEncoderState,
) -> Vec<u8> {
    let preferred = if spec
        .flags
        .contains(crate::emacs_core::coding::IsoFlag::Designation)
    {
        crate::emacs_core::coding::PreferredCharsetRuns::from_source(
            s,
            neovm_value::tagged::SymbolMode::Bare,
        )
    } else {
        crate::emacs_core::coding::PreferredCharsetRuns::default()
    };
    encode_via_iso2022_with_default(s, spec, charset_list, boundary, state, None, &preferred)
}

fn encode_via_iso2022_with_default(
    s: &neovm_value::heap_types::LispString,
    spec: &crate::emacs_core::coding::Iso2022Spec,
    charset_list: &[SymId],
    boundary: EncodingBoundary,
    state: &mut CodingEncoderState,
    default_char: Option<u32>,
    preferred_charsets: &crate::emacs_core::coding::PreferredCharsetRuns,
) -> Vec<u8> {
    use crate::emacs_core::charset::{
        charset_defined_identity, charset_encode_char, charset_encode_char_physical,
        charset_iso2022_designation, charset_iso2022_designation_physical,
        iso2022_encode_candidates_among,
    };
    use crate::emacs_core::coding::IsoFlag;
    let seven = spec.flags.contains(IsoFlag::SevenBits);
    let single_shift = spec.flags.contains(IsoFlag::SingleShift);
    let long_form = spec.flags.contains(IsoFlag::LongForm);
    let reset_eol = spec.flags.contains(IsoFlag::AsciiAtEol);
    let reset_cntl = spec.flags.contains(IsoFlag::AsciiAtCntl);
    let use_roman = spec.flags.contains(IsoFlag::UseRoman);
    let annotate_charset = spec.flags.contains(IsoFlag::Designation);
    let ascii = intern("ascii");
    let designate_at_bol = spec.flags.contains(IsoFlag::DesignateAtBol);
    // The symbol `iso-2022` and a charset of that name share one symbol id.
    // `full_support` is the original argument (`coding.c:11298-11299`).
    let full_support = spec.full_support;
    // A define-time snapshot keeps the members that were safe then. A cleared
    // final drops out of the encode set and stays decodable. No snapshot
    // (preloaded 7bit, a hand-built spec) still walks the live candidate set.
    let candidates: Vec<SymId> = if full_support {
        if let Some(safe) = &spec.safe_charsets {
            iso2022_encode_candidates_among(safe)
        } else {
            crate::emacs_core::charset::iso2022_full_charset_candidates()
        }
    } else {
        charset_list.to_vec()
    };

    let initial = spec.initial;
    let state = state.iso_2022_mut(spec);
    let mut desig = state.designation;
    let mut gl = state.gl; // register currently invoked to the GL plane
    let gr: i32 = if seven { -1 } else { 1 }; // G1 -> GR plane in 8-bit

    let mut out = Vec::with_capacity(s.sbytes());
    // Reset planes/registers to their initial designations (used at EOL and at
    // end of input when RESET_AT_EOL is set).
    let reset = |out: &mut Vec<u8>, desig: &mut [Option<SymId>; 4], gl: &mut usize| {
        if *gl != 0 {
            out.push(0x0F); // SI
            *gl = 0;
        }
        for r in 0..4 {
            if initial[r].is_some() && desig[r] != initial[r] {
                if let Some((fc, d, c96)) = initial[r].and_then(charset_iso2022_designation) {
                    out.extend(iso2022_designation_escape(r, fc, d, c96, long_form));
                }
                desig[r] = initial[r];
            }
        }
    };

    let try_encode_with = |cs: SymId, c: u32| -> Option<(SymId, i64, i64, bool)> {
        // FULL_SUPPORT walks `Viso_2022_charset_list` by id. That list
        // holds table slots, so an alias of the public name does not
        // retarget the encoder. A concrete `:charset-list` is public
        // names and still resolves once.
        let desig_of = if full_support {
            charset_iso2022_designation_physical(cs)
        } else {
            charset_iso2022_designation(cs)
        };
        let encoded = if full_support {
            charset_encode_char_physical(cs, i64::from(c))
        } else {
            charset_encode_char(cs, i64::from(c))
        };
        match (desig_of, encoded) {
            (Some((_, dim, c96)), Some(code)) => Some((cs, code, dim, c96)),
            _ => None,
        }
    };

    // Match GNU `encode_coding_iso_2022` (`src/coding.c:4436-4442`):
    // `preferred_charset_id` is honored only when it belongs to this coding
    // system's `charset_list`.
    let resolve_preferred_candidate = |preferred_identity: SymId| -> Option<SymId> {
        if full_support {
            let allowed_by_snapshot = spec
                .safe_charsets
                .as_ref()
                .is_none_or(|safe| safe.contains(&preferred_identity));
            allowed_by_snapshot.then_some(preferred_identity)
        } else {
            candidates
                .iter()
                .copied()
                .find(|&cs| charset_defined_identity(cs) == Some(preferred_identity))
        }
    };

    let dc = default_char.unwrap_or(0x20);
    let try_classify = |c: u32, preferred: Option<SymId>| -> Option<(SymId, i64, i64, bool)> {
        if c < 0x80 {
            // The use-roman flag (japanese-iso-7bit-1978-irv / old-jis) maps
            // ASCII through latin-jisx0201 — the G0 initial designation — so the
            // byte is emitted with no re-designation. GNU keeps the position
            // code = c (it does not re-encode through latin-jisx0201).
            if use_roman {
                Some((intern("latin-jisx0201"), i64::from(c), 1, false))
            } else {
                Some((ascii, i64::from(c), 1, false))
            }
        } else {
            // GNU `encode_coding_iso_2022` (`src/coding.c:4493-4505`): try the
            // active `charset` text-property preference first if it is in
            // `charset_list`, then fall back to scanning `charset_list`.
            if let Some(pref_cs) = preferred.and_then(resolve_preferred_candidate)
                && let Some(hit) = try_encode_with(pref_cs, c)
            {
                return Some(hit);
            }
            // Iterate the coding's charset list in order (GNU char_charset
            // over `:charset-list`): the first charset that can represent the
            // character wins. The list order is what distinguishes, e.g.,
            // iso-2022-jp (jisx0208 before -1978) from japanese-iso-7bit-1978-irv
            // (-1978 first). For FULL_SUPPORT codings `candidates` is the broad
            // id-ordered set (with -1978 already dropped).
            for &cs in &candidates {
                if let Some(hit) = try_encode_with(cs, c) {
                    return Some(hit);
                }
            }
            None
        }
    };
    let classify = |c: u32, preferred: Option<SymId>| -> (SymId, i64, i64, bool) {
        try_classify(c, preferred)
            .or_else(|| try_classify(dc, None))
            .unwrap_or((ascii, 0x20, 1, false))
    };

    let track_preferred = annotate_charset && !preferred_charsets.is_empty();
    let mut chars: Vec<u32> = Vec::with_capacity(s.schars());
    let mut prop_positions: Vec<usize> =
        Vec::with_capacity(if track_preferred { s.schars() } else { 0 });
    let mut positioned_iter = coding_source_codepoints(s);
    if track_preferred {
        while let Some((prop_pos, code)) = positioned_iter.next_with_pos() {
            prop_positions.push(prop_pos);
            chars.push(code);
        }
    } else {
        chars.extend(positioned_iter);
    }
    let mut preferred_cursor = track_preferred.then(|| preferred_charsets.cursor());
    let mut at_bol = true;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        let char_idx = index;
        index += 1;
        if at_bol && designate_at_bol {
            // coding.c:4312-4360 writes designations before the line. The
            // define-time safe byte is 0, so only register 0 is filled, and
            // only the first graphic on the line is designated there. GNU's
            // on-path crashes when charset annotations are present, so a
            // multi-register lookahead split is not attested.
            if let Some(graphic) = chars[index - 1..]
                .iter()
                .copied()
                .take_while(|ch| *ch != 0x0A)
                .find(|ch| {
                    !(*ch < 0x20 || *ch == 0x7F || neovm_value::emacs_char::char_byte8_p(*ch))
                })
            {
                let (charset, _, _, chars_96) = classify(graphic, None);
                let reg = desig
                    .iter()
                    .position(|&d| d == Some(charset))
                    .unwrap_or_else(|| spec.encode_register(chars_96));
                if reg == 0 && desig[0] != Some(charset) {
                    let escape_desig = if full_support {
                        charset_iso2022_designation_physical(charset)
                    } else {
                        charset_iso2022_designation(charset)
                    };
                    if let Some((fc, d, c96)) = escape_desig {
                        out.extend(iso2022_designation_escape(0, fc, d, c96, long_form));
                    }
                    desig[0] = Some(charset);
                }
            }
            at_bol = false;
        }
        if c < 0x20 || c == 0x7F {
            if c == 0x0A {
                if reset_eol {
                    reset(&mut out, &mut desig, &mut gl);
                }
                at_bol = true;
            } else if reset_cntl {
                reset(&mut out, &mut desig, &mut gl);
            }
            out.push(c as u8);
            continue;
        }
        if neovm_value::emacs_char::char_byte8_p(c) {
            out.push(neovm_value::emacs_char::char_to_byte8(c));
            continue;
        }
        let preferred = preferred_cursor
            .as_mut()
            .and_then(|cursor| cursor.at(prop_positions[char_idx]));
        let (charset, code, dim, chars_96) = classify(c, preferred);
        // Register the charset is designated to: an existing designation, else
        // the reg-usage rule for its set size (GNU `setup_iso_safe_charsets`).
        let reg = desig
            .iter()
            .position(|&d| d == Some(charset))
            .unwrap_or_else(|| spec.encode_register(chars_96));
        if desig[reg] != Some(charset) {
            let escape_desig = if full_support {
                charset_iso2022_designation_physical(charset)
            } else {
                charset_iso2022_designation(charset)
            };
            if let Some((fc, d, c96)) = escape_desig {
                out.extend(iso2022_designation_escape(reg, fc, d, c96, long_form));
            }
            desig[reg] = Some(charset);
        }
        if gl == reg {
            iso2022_emit_code(&mut out, code, dim, false);
        } else if gr == reg as i32 {
            iso2022_emit_code(&mut out, code, dim, true);
        } else {
            match reg {
                0 => {
                    out.push(0x0F); // SI
                    gl = 0;
                    iso2022_emit_code(&mut out, code, dim, false);
                }
                1 => {
                    out.push(0x0E); // SO
                    gl = 1;
                    iso2022_emit_code(&mut out, code, dim, false);
                }
                _ if single_shift => {
                    if seven {
                        out.push(0x1B);
                        out.push(if reg == 2 { 0x4E } else { 0x4F }); // ESC N / ESC O
                    } else {
                        out.push(if reg == 2 { 0x8E } else { 0x8F }); // SS2 / SS3
                    }
                    iso2022_emit_code(&mut out, code, dim, !seven);
                }
                _ => {
                    out.push(0x1B);
                    out.push(if reg == 2 { 0x6E } else { 0x6F }); // LS2 / LS3
                    gl = reg;
                    iso2022_emit_code(&mut out, code, dim, false);
                }
            }
        }
    }
    if reset_eol && boundary.owns_end_of_stream() {
        reset(&mut out, &mut desig, &mut gl);
    }
    state.designation = desig;
    state.gl = gl;
    out
}

/// Decode bytes through the ISO-2022 escape-sequence machine to Emacs internal
/// bytes (GNU `decode_coding_iso_2022`, src/coding.c:3200-3990), plus the
/// `(charset NAME)` text-property runs GNU attaches for each maximal run of
/// characters from the same non-ASCII charset.
///
/// STATE is the part of GNU's `coding->spec.iso_2022` that survives a read:
/// the four graphic registers' designations, which register is invoked into
/// GL, and a pending single shift.  GNU keeps it in the process's own
/// `struct coding_system`, so a designation set by one read is still in force
/// in the next; here the caller owns it and hands it in, which is the same
/// lifetime by a different route.
fn decode_via_iso2022(
    bytes: &[u8],
    spec: &crate::emacs_core::coding::Iso2022Spec,
    charset_list: &[SymId],
    state: &mut Iso2022DecodeState,
    eol: DosEolLookahead,
) -> DecodedSource {
    use crate::emacs_core::charset::{
        charset_by_iso_final, charset_decode_char, charset_decode_char_physical,
        charset_dimension_by_sym, charset_iso2022_member, charset_table_shape,
    };
    use crate::emacs_core::coding::IsoFlag;
    // GNU `DECODE_DESIGNATION` (coding.c:3186-3217) accepts a final only when
    // the table id is safe. A charset joins `Viso_2022_charset_list` only when
    // it has an ISO final (charset.c:1163-1168), so a declared charset with no
    // final is written to the table and still replayed. Failure is
    // `invalid_code` (coding.c:3946-3961): rewind, emit one byte, and put
    // ASCII back in G0. The charset names stay on the use above: a new
    // `charset::` path here is an upward layering edge.
    // GNU `setup_iso_safe_charsets` (coding.c:2856-2917). Full support is the
    // single symbol `iso-2022`. Otherwise the charset must be named by the
    // list. A listed charset is safe when the request names it, or when its
    // own 94/96 width has a register below 4. The escape's width is not the
    // charset's width: `ESC ( Z` can name `latin-iso8859-1`, and `iso-2022-jp`
    // still rejects it because that charset is not in the list.
    fn iso2022_charset_is_safe(cs: SymId, spec: &Iso2022Spec, charset_list: &[SymId]) -> bool {
        // GNU writes a safe byte for every listed id at define time
        // (`coding.c:11064-11068`) and `setup_iso_safe_charsets` returns
        // immediately when that string already exists (`coding.c:2876-2877`).
        // The reg-usage filter does not run. A missing snapshot is the live
        // membership path used by hand-built specs and preloaded 7bit.
        if let Some(safe) = &spec.safe_charsets {
            return safe.contains(&cs);
        }
        // Full support is membership of `Viso_2022_charset_list`, which a
        // later redefinition does not revoke. The current ISO final is not
        // that membership. The flag, not the symbol name, decides it: a
        // charset can be named `iso-2022`.
        if spec.full_support {
            if !charset_iso2022_member(cs) {
                return false;
            }
        } else if !charset_list.contains(&cs) {
            return false;
        }
        if spec.request.iter().any(|(name, _)| *name == cs) {
            return true;
        }
        let Some((_, chars_96)) = charset_table_shape(cs) else {
            return false;
        };
        let reg = if chars_96 {
            spec.reg_usage.1
        } else {
            spec.reg_usage.0
        };
        reg < 4
    }
    // GNU `invalid_code` in the ISO decoder resets invocation 0 and
    // designation 0 to ASCII after emitting one byte (`coding.c:3946-3961`).
    // The shared `invalid_code` only rewinds and emits; the reset is ISO state.
    fn iso2022_reject(
        unit: &mut UnitReader<'_>,
        sink: &mut DecodeSink,
        state: &mut Iso2022DecodeState,
        ascii: SymId,
    ) -> Result<(), NoMoreSource> {
        state.gl = 0;
        state.designation[0] = Some(ascii);
        invalid_code(unit, sink)
    }
    // GNU reads an SS2/SS3 character in the same loop iteration as the
    // escape (`coding.c:3711-3726`, `3888-3913`). `src_base` stays on the
    // escape, so a short read leaves the escape unconsumed and a finished
    // string emits those bytes. The shift is not a flag that outlives the
    // character.
    // A finished graphic or single-shift unit with no mapping emits every
    // consumed byte and leaves G0 alone (`coding.c:3916-3926`). `invalid_code`
    // is the other path: one byte, then ASCII in G0.
    fn iso2022_replay_consumed(unit: &UnitReader<'_>, sink: &mut DecodeSink) {
        for &byte in &unit.bytes[unit.start..unit.pos] {
            if byte < 0x80 {
                sink.push(u32::from(byte), None);
            } else {
                sink.push_raw(byte);
            }
        }
    }
    // coding.c:3721-3725. Seven-bit accepts GL and GR. 8-bit level 4 accepts
    // only GL. The default 8-bit level (4A) accepts only GR.
    fn iso2022_shift_lead_ok(lead: u8, seven: bool, level4: bool) -> bool {
        if lead < 0x20 || (lead >= 0x80 && lead < 0xA0) {
            return false;
        }
        if seven {
            return true;
        }
        if level4 { lead < 0x80 } else { lead >= 0x80 }
    }
    fn iso2022_shift_charset(
        unit: &mut UnitReader<'_>,
        sink: &mut DecodeSink,
        state: &mut Iso2022DecodeState,
        ascii: SymId,
        reg: usize,
        enabled: bool,
        seven: bool,
        level4: bool,
    ) -> Result<(), NoMoreSource> {
        let Some(cs) = state.designation[reg] else {
            return iso2022_reject(unit, sink, state, ascii);
        };
        if !enabled {
            return iso2022_reject(unit, sink, state, ascii);
        }
        let shape = charset_table_shape(cs);
        let Some(dim) = shape
            .map(|(dim, _)| dim)
            .or_else(|| charset_dimension_by_sym(cs))
        else {
            return iso2022_reject(unit, sink, state, ascii);
        };
        let positions: usize = if dim <= 1 {
            1
        } else if dim == 2 {
            2
        } else {
            3
        };
        let c1 = unit.byte()?;
        if !iso2022_shift_lead_ok(c1, seven, level4) {
            return iso2022_reject(unit, sink, state, ascii);
        }
        let code = if positions == 1 {
            i64::from(c1 & 0x7F)
        } else {
            let c2 = unit.byte()?;
            if !iso2022_continuation_ok(c1, c2) {
                return iso2022_reject(unit, sink, state, ascii);
            }
            if positions == 2 {
                (i64::from(c1 & 0x7F) << 8) | i64::from(c2 & 0x7F)
            } else {
                let c3 = unit.byte()?;
                if !iso2022_continuation_ok(c1, c3) {
                    return iso2022_reject(unit, sink, state, ascii);
                }
                (i64::from(c1 & 0x7F) << 16) | (i64::from(c2 & 0x7F) << 8) | i64::from(c2 & 0x7F)
            }
        };
        let decoded = if shape.is_some() {
            charset_decode_char_physical(cs, code)
        } else {
            charset_decode_char(cs, code)
        };
        if let Some(ch) = decoded {
            sink.push(ch as u32, Some(cs));
            return Ok(());
        }
        iso2022_replay_consumed(unit, sink);
        Ok(())
    }
    // GNU coding.c:3898-3910. A continuation below 0x20, in 0x80..0xA0, or on
    // the other high-bit plane is `invalid_code`, which replays the first
    // graphic byte and leaves the rest of the unit unread.
    fn iso2022_continuation_ok(lead: u8, next: u8) -> bool {
        if next < 0x20 || (next >= 0x80 && next < 0xA0) {
            return false;
        }
        (lead & 0x80) == (next & 0x80)
    }
    fn iso2022_designate_or_replay(
        unit: &mut UnitReader<'_>,
        sink: &mut DecodeSink,
        state: &mut Iso2022DecodeState,
        ascii: SymId,
        reg: usize,
        final_byte: u8,
        dimension: i64,
        chars_96: bool,
        spec: &Iso2022Spec,
        charset_list: &[SymId],
    ) -> Result<(), NoMoreSource> {
        if let Some((cs, _)) = charset_by_iso_final(i64::from(final_byte), dimension, chars_96)
            && iso2022_charset_is_safe(cs, spec, charset_list)
        {
            state.designation[reg] = Some(cs);
            return Ok(());
        }
        state.designation[reg] = None;
        state.gl = 0;
        state.designation[0] = Some(ascii);
        invalid_code(unit, sink)
    }
    let seven = spec.flags.contains(IsoFlag::SevenBits);
    let level4 = spec.flags.contains(IsoFlag::Level4);
    // GNU honours the shifts only when the coding system asks for them
    // (src/coding.c:3604-3625); otherwise the byte is `invalid_code' and comes
    // out as an ordinary control character. We honoured all four
    // unconditionally, so under iso-2022-jp -- which has neither flag -- a
    // `0x0F' was silently swallowed as a shift-in instead of being decoded.
    let locking_shift = spec.flags.contains(IsoFlag::LockingShift);
    let single_shift = spec.flags.contains(IsoFlag::SingleShift);
    let ascii = intern("ascii");
    let gr: i32 = if seven { -1 } else { 1 };
    state.designate_initially(spec);

    decode_units(bytes, eol, |unit, sink| {
        // GNU `decode_coding_iso_2022` (`src/coding.c:3500-3547`): inside an
        // `ESC % / [0-4] M L` or `ESC % G ... ESC % @` CTEXT extended segment,
        // keep bytes verbatim as ASCII / raw eight-bit characters so
        // `ctext-post-read-conversion` can decode them.
        if state.extsegment_len > 0 {
            let b = unit.byte()?;
            state.extsegment_len -= 1;
            if b < 0x80 {
                sink.push(u32::from(b), None);
            } else {
                sink.push_raw(b);
            }
            return Ok(());
        }
        if state.embedded_utf8 {
            let b = unit.byte()?;
            if b == 0x1B {
                if unit.pos + 1 >= unit.bytes.len() {
                    return Err(NoMoreSource);
                }
                sink.push(0x1B, None);
                if unit.bytes[unit.pos] == b'%' && unit.bytes[unit.pos + 1] == b'@' {
                    let _ = unit.byte()?;
                    let _ = unit.byte()?;
                    sink.push(u32::from(b'%'), None);
                    sink.push(u32::from(b'@'), None);
                    state.embedded_utf8 = false;
                }
            } else if b < 0x80 {
                sink.push(u32::from(b), None);
            } else {
                sink.push_raw(b);
            }
            return Ok(());
        }
        let b = unit.byte()?;
        // --- Escape sequences ---------------------------------------------
        if b == 0x1B {
            // Every byte of an escape sequence is a `ONE_MORE_BYTE`
            // (src/coding.c:3320-3460), so a sequence cut by the end of a read
            // is left whole for the next one.
            let e = unit.byte()?;
            match e {
                0x25 => {
                    // GNU `src/coding.c:3798-3844`: CTEXT extended segment
                    // (`ESC % / [0-4] M L`) or embedded UTF-8 (`ESC % G`).
                    let c1 = unit.byte()?;
                    if c1 == b'/' {
                        let dim = unit.byte()?;
                        if !(b'0'..=b'4').contains(&dim) {
                            return iso2022_reject(unit, sink, state, ascii);
                        }
                        let m = unit.byte()?;
                        if m < 128 {
                            return iso2022_reject(unit, sink, state, ascii);
                        }
                        let l = unit.byte()?;
                        if l < 128 {
                            return iso2022_reject(unit, sink, state, ascii);
                        }
                        let size = (usize::from(m - 128) * 128) + usize::from(l - 128);
                        sink.push(0x1B, None);
                        sink.push(u32::from(b'%'), None);
                        sink.push(u32::from(b'/'), None);
                        sink.push(u32::from(dim), None);
                        sink.push_raw(m);
                        sink.push_raw(l);
                        state.extsegment_len = size;
                        return Ok(());
                    } else if c1 == b'G' {
                        sink.push(0x1B, None);
                        sink.push(u32::from(b'%'), None);
                        sink.push(u32::from(b'G'), None);
                        state.embedded_utf8 = true;
                        return Ok(());
                    } else {
                        return iso2022_reject(unit, sink, state, ascii);
                    }
                }
                0x4E | 0x4F => {
                    let reg = if e == 0x4E { 2 } else { 3 };
                    return iso2022_shift_charset(
                        unit,
                        sink,
                        state,
                        ascii,
                        reg,
                        single_shift,
                        seven,
                        level4,
                    );
                }
                0x6E | 0x6F => {
                    let reg = if e == 0x6E { 2 } else { 3 };
                    // GNU `decode_coding_iso_2022` (`src/coding.c:3695-3709`):
                    // LS2/LS3 require `CODING_ISO_FLAG_LOCKING_SHIFT` and a
                    // designated register; otherwise replay as `invalid_code`.
                    if !locking_shift || state.designation[reg].is_none() {
                        return iso2022_reject(unit, sink, state, ascii);
                    }
                    state.gl = reg;
                    return Ok(());
                }
                0x24 => {
                    // Multi-byte (dim-2) designations.
                    let i2 = unit.byte()?;
                    let (reg, chars_96, final_byte) = match i2 {
                        0x28..=0x2B => (usize::from(i2 - 0x28), false, unit.byte()?),
                        0x2C..=0x2F => (usize::from(i2 - 0x2C), true, unit.byte()?),
                        // Short form `ESC $ F` (F in @ A B) -> dim-2 94-set, G0.
                        0x40..=0x42 => (0, false, i2),
                        _ => {
                            unit.rewind();
                            unit.byte()?;
                            sink.push(0x1B, None);
                            return Ok(());
                        }
                    };
                    return iso2022_designate_or_replay(
                        unit,
                        sink,
                        state,
                        ascii,
                        reg,
                        final_byte,
                        2,
                        chars_96,
                        spec,
                        charset_list,
                    );
                }
                0x28..=0x2B => {
                    let reg = usize::from(e - 0x28);
                    let final_byte = unit.byte()?;
                    return iso2022_designate_or_replay(
                        unit,
                        sink,
                        state,
                        ascii,
                        reg,
                        final_byte,
                        1,
                        false,
                        spec,
                        charset_list,
                    );
                }
                0x2C..=0x2F => {
                    let reg = usize::from(e - 0x2C);
                    let final_byte = unit.byte()?;
                    return iso2022_designate_or_replay(
                        unit,
                        sink,
                        state,
                        ascii,
                        reg,
                        final_byte,
                        1,
                        true,
                        spec,
                        charset_list,
                    );
                }
                _ => {
                    unit.rewind();
                    unit.byte()?;
                    sink.push(0x1B, None);
                    return Ok(());
                }
            }
        }
        if b == 0x0E {
            // Shift-out also requires G1 to be designated (src/coding.c:3605).
            if !locking_shift || state.designation[1].is_none() {
                return iso2022_reject(unit, sink, state, ascii);
            }
            state.gl = 1;
            return Ok(());
        }
        if b == 0x0F {
            if !locking_shift {
                return iso2022_reject(unit, sink, state, ascii);
            }
            state.gl = 0;
            return Ok(());
        }
        if !seven && b == 0x8E {
            return iso2022_shift_charset(unit, sink, state, ascii, 2, single_shift, seven, level4);
        }
        if !seven && b == 0x8F {
            return iso2022_shift_charset(unit, sink, state, ascii, 3, single_shift, seven, level4);
        }
        // coding.c:3601-3602. C1 other than SS2/SS3 is `invalid_code` before
        // graphic lookup, including CSI (`0x9B`), and G0 returns to ASCII.
        if (0x80..0xA0).contains(&b) {
            return iso2022_reject(unit, sink, state, ascii);
        }
        if b < 0x20 || b == 0x7F {
            sink.push(u32::from(b), None);
            return Ok(());
        }
        // --- Graphic character --------------------------------------------
        let reg = if let Some(r) = state.single_shift.take() {
            r
        } else if b < 0x80 {
            state.gl
        } else if gr >= 0 {
            gr as usize
        } else {
            // 7-bit codec: stray high byte -> eight-bit raw (no `charset`).
            sink.push_raw(b);
            return Ok(());
        };
        let charset = state.designation[reg];
        if charset == Some(ascii) {
            sink.push(u32::from(b & 0x7F), None);
            return Ok(());
        }
        if let Some(cs) = charset {
            // The register holds the table slot. A cleared ISO final still
            // has a shape (`charset.c:1163-1168`). An initial alias that is
            // not itself a table slot falls back to the resolved identity.
            let shape = charset_table_shape(cs);
            let dim = shape
                .map(|(dim, _)| dim)
                .or_else(|| charset_dimension_by_sym(cs));
            if let Some(dim) = dim {
                // GNU reads two extra bytes when `CHARSET_DIMENSION > 2`
                // (coding.c:3892-3913). The 3-byte formula validates `c3` and
                // then uses `c2` twice: `c1 = (c1 << 16) | (c2 << 8) | c2`.
                // The attested oracle decodes both `!!!` and `!!A` as the
                // charset's code-offset.
                let positions: usize = if dim <= 1 {
                    1
                } else if dim == 2 {
                    2
                } else {
                    3
                };
                unit.rewind();
                let c1 = unit.byte()?;
                let code = if positions == 1 {
                    i64::from(c1 & 0x7F)
                } else {
                    let c2 = unit.byte()?;
                    if !iso2022_continuation_ok(c1, c2) {
                        return iso2022_reject(unit, sink, state, ascii);
                    }
                    if positions == 2 {
                        (i64::from(c1 & 0x7F) << 8) | i64::from(c2 & 0x7F)
                    } else {
                        let c3 = unit.byte()?;
                        if !iso2022_continuation_ok(c1, c3) {
                            return iso2022_reject(unit, sink, state, ascii);
                        }
                        (i64::from(c1 & 0x7F) << 16)
                            | (i64::from(c2 & 0x7F) << 8)
                            | i64::from(c2 & 0x7F)
                    }
                };
                let decoded = if shape.is_some() {
                    charset_decode_char_physical(cs, code)
                } else {
                    charset_decode_char(cs, code)
                };
                if let Some(ch) = decoded {
                    sink.push(ch as u32, Some(cs));
                    return Ok(());
                }
                // coding.c:3916-3926. The bytes of a complete unmapped unit
                // are emitted and G0 stays on this charset.
                iso2022_replay_consumed(unit, sink);
                return Ok(());
            }
        }
        if b < 0x80 {
            sink.push(u32::from(b), None);
        } else {
            sink.push_raw(b);
        }
        Ok(())
    })
}

/// Charset annotations for the context-free fallback codecs.
#[cfg(any(test, feature = "test-support"))]
fn fallback_charset_property_runs(decoded: &str, coding: &str) -> Vec<StringTextPropertyRun> {
    let charset = match SingleByteCharset::for_coding_system(coding) {
        Some(single_byte) => Some((single_byte.source_charset_name(), true)),
        None => match coding_system_family(coding) {
            CodingFamily::ChineseIso8bit => Some(("chinese-gb2312", false)),
            CodingFamily::ChineseBig5 => Some(("big5", false)),
            CodingFamily::ChineseBig5Hkscs => Some(("big5-hkscs", false)),
            _ => None,
        },
    };
    let Some((charset, source_charset_decodes_ascii)) = charset else {
        return Vec::new();
    };
    charset_property_runs(decoded, charset, source_charset_decodes_ascii)
}

/// Apply entry-point coding detection (`detect_coding`, src/coding.c:8129-8130)
/// when `entry` runs detection here. Returns `true` when `coding` was rewritten.
fn apply_entry_detection<H: TextHost>(
    ctx: &H,
    entry: CodingEntry,
    bytes: &[u8],
    coding: &mut RuntimeCodingSystem,
    reported_coding: &mut RuntimeCodingSystem,
    effective_decoder: &mut EffectiveDecoder,
) -> bool {
    let EntryDetection::Here(block) = entry.detection() else {
        return false;
    };
    let selection = detected_coding_with_null_policy(
        ctx.coding_systems(),
        *coding,
        bytes,
        block,
        ctx.symbol_mode(),
        ctx.forwarded_variable_value(intern("inhibit-null-byte-detection"))
            .unwrap_or(Value::NIL)
            .is_truthy(),
    );
    apply_read_selection(selection, coding, reported_coding, effective_decoder)
}

fn apply_read_selection(
    selection: Option<CodingReadSelection>,
    coding: &mut RuntimeCodingSystem,
    reported_coding: &mut RuntimeCodingSystem,
    effective_decoder: &mut EffectiveDecoder,
) -> bool {
    match selection {
        None | Some(CodingReadSelection::Existing(_)) => false,
        Some(CodingReadSelection::IdentityOnly(candidate)) => {
            *coding = candidate;
            *reported_coding = candidate;
            *effective_decoder = EffectiveDecoder::RetainedUndecided;
            true
        }
        Some(CodingReadSelection::Rebase(candidate)) => {
            *coding = candidate;
            *reported_coding = candidate;
            *effective_decoder = EffectiveDecoder::Configured;
            true
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeFallback {
    Utf8,
    RawText,
    SingleByte(SingleByteCharset),
    Ascii,
    EncodingRs(&'static encoding_rs::Encoding, Option<SymId>),
}

fn native_fallback(view: RegisteredCodingView<'_>) -> NativeFallback {
    let attrs = view.attrs();
    match view.bootstrap_recipe() {
        Some(BootstrapCodecRecipe::SingleByte(single)) => {
            return NativeFallback::SingleByte(match single {
                SingleByteCodec::Iso8859_1 => SingleByteCharset::Iso8859_1,
                SingleByteCodec::Iso8859_9 => SingleByteCharset::Iso8859_9,
                SingleByteCodec::Iso8859_15 => SingleByteCharset::Iso8859_15,
            });
        }
        Some(BootstrapCodecRecipe::Ascii) => return NativeFallback::Ascii,
        Some(BootstrapCodecRecipe::EncodingRs {
            encoding,
            source_charset,
        }) => return NativeFallback::EncodingRs(encoding, source_charset),
        _ => {}
    }
    if matches!(resolve_sym(attrs.coding_type), "raw-text" | "undecided") {
        return NativeFallback::RawText;
    }
    if attrs.coding_type == intern("charset") && attrs.charset_list.len() == 1 {
        return match resolve_sym(attrs.charset_list[0]) {
            "iso-8859-1" => NativeFallback::SingleByte(SingleByteCharset::Iso8859_1),
            "iso-8859-9" => NativeFallback::SingleByte(SingleByteCharset::Iso8859_9),
            "iso-8859-15" => NativeFallback::SingleByte(SingleByteCharset::Iso8859_15),
            "ascii" => NativeFallback::Ascii,
            _ => NativeFallback::Utf8,
        };
    }
    NativeFallback::Utf8
}

impl NativeFallback {
    fn decode(self, bytes: &[u8]) -> String {
        match self {
            Self::SingleByte(charset) => bytes
                .iter()
                .map(|&byte| charset.decode_byte(byte))
                .collect(),
            Self::Ascii => bytes
                .iter()
                .map(|&byte| if byte < 128 { byte as char } else { '?' })
                .collect(),
            Self::EncodingRs(encoding, _) => encoding.decode(bytes).0.into_owned(),
            Self::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
            Self::RawText => {
                neovm_value::emacs_char::to_utf8_lossy(&decode_raw_text_multibyte(bytes))
            }
        }
    }
    fn property_runs(self, decoded: &str) -> Vec<StringTextPropertyRun> {
        match self {
            Self::SingleByte(charset) => {
                charset_property_runs(decoded, charset.source_charset_name(), true)
            }
            Self::EncodingRs(_, Some(charset)) => {
                charset_property_runs(decoded, resolve_sym(charset), false)
            }
            _ => Vec::new(),
        }
    }
    fn encode(
        self,
        source: &neovm_value::heap_types::LispString,
        default_char: Option<u32>,
    ) -> Vec<u8> {
        match self {
            Self::Utf8 => encode_utf8_plain(source),
            Self::RawText => lisp_string_coding_source_bytes(source).into_owned(),
            Self::EncodingRs(encoding, _) => encoding
                .encode(&neovm_value::emacs_char::to_utf8_lossy(source.as_bytes()))
                .0
                .into_owned(),
            Self::SingleByte(charset) => coding_source_codepoints(source)
                .map(|code| {
                    charset.encode_char(code).unwrap_or_else(|| {
                        if neovm_value::emacs_char::char_byte8_p(code) {
                            neovm_value::emacs_char::char_to_byte8(code)
                        } else {
                            default_char.unwrap_or(0x20) as u8
                        }
                    })
                })
                .collect(),
            Self::Ascii => coding_source_codepoints(source)
                .map(|code| {
                    if code < 128 {
                        code as u8
                    } else if neovm_value::emacs_char::char_byte8_p(code) {
                        neovm_value::emacs_char::char_to_byte8(code)
                    } else {
                        default_char.unwrap_or(u32::from(b'?')) as u8
                    }
                })
                .collect(),
        }
    }
}

/// Native codec specs resolved once from the coding system table for both
/// `builtin_coding_string_in_context` and `decode_raw_bytes_in_context`.
struct ResolvedCodecs {
    utf7: Option<bool>,
    hz: Option<SymId>,
    emacs_mule: bool,
    no_conv_multibyte: bool,
    utf8_signature: bool,
    custom_utf8_plain: bool,
    custom_utf16: Option<(Utf16Endian, Utf16Bom)>,
    custom_raw_text: bool,
    full_iso: Option<(crate::emacs_core::coding::Iso2022Spec, Vec<SymId>)>,
    ccl: Option<crate::emacs_core::coding::CclCodingSpec>,
    euc: Option<(crate::emacs_core::coding::Iso2022Spec, Vec<SymId>)>,
    sjis: Option<Vec<SymId>>,
    charset: Option<CharsetCodec>,
    fallback: NativeFallback,
    ascii_compatible: bool,
    for_unibyte: bool,
    default_char: Option<u32>,
    coding_type: SymId,
    eol: EolType,
}

impl ResolvedCodecs {
    fn resolve<H: TextHost>(
        ctx: &H,
        coding: RuntimeCodingSystem,
        encode: bool,
        effective_decoder: EffectiveDecoder,
    ) -> Self {
        let view = ctx
            .coding_systems()
            .registered_coding(coding)
            .expect("validated registered coding");
        let attrs = view.attrs();
        let configured = effective_decoder == EffectiveDecoder::Configured;
        let utf8 = attrs.coding_type == intern("utf-8");
        let bom = attrs.bom();
        let utf7 = if utf8
            && bom == CodecBom::Without
            && attrs.charset_list.as_slice() == [intern("unicode")]
        {
            let hook = if encode {
                attrs.pre_write_conversion
            } else {
                attrs.post_read_conversion
            };
            if hook
                == Some(intern(if encode {
                    "utf-7-pre-write-conversion"
                } else {
                    "utf-7-post-read-conversion"
                }))
            {
                Some(false)
            } else if hook
                == Some(intern(if encode {
                    "utf-7-imap-pre-write-conversion"
                } else {
                    "utf-7-imap-post-read-conversion"
                }))
            {
                Some(true)
            } else {
                None
            }
        } else {
            None
        };
        let custom_utf16 = (configured && attrs.coding_type == intern("utf-16")).then(|| {
            let endian = match attrs.utf16_endian() {
                CodecEndian::Big => Utf16Endian::Big,
                CodecEndian::Little => Utf16Endian::Little,
            };
            let bom = match bom {
                CodecBom::Without => Utf16Bom::Without,
                CodecBom::Declared => Utf16Bom::Declared,
                CodecBom::Auto => Utf16Bom::Detect,
            };
            (endian, bom)
        });
        Self {
            utf7,
            hz: chinese_hz_charset(ctx, coding),
            emacs_mule: is_emacs_mule(ctx, coding),
            no_conv_multibyte: matches!(
                view.bootstrap_recipe(),
                Some(BootstrapCodecRecipe::RawTextMultibyte)
            ),
            utf8_signature: configured && utf8 && bom != CodecBom::Without,
            custom_utf8_plain: configured && utf8 && bom == CodecBom::Without,
            custom_utf16,
            custom_raw_text: attrs.coding_type == intern("raw-text"),
            full_iso: full_iso2022_spec(ctx, coding),
            ccl: (attrs.coding_type == intern("ccl"))
                .then(|| attrs.ccl_spec())
                .flatten(),
            euc: euc_iso2022_spec(ctx, coding),
            sjis: sjis_charsets(ctx, coding),
            charset: CharsetCodec::resolve(ctx, coding, encode),
            fallback: native_fallback(view),
            ascii_compatible: view.ascii_compatible_p(),
            for_unibyte: view.for_unibyte(),
            default_char: attrs.effective_default_char(),
            coding_type: attrs.coding_type,
            eol: view.eol_type(),
        }
    }

    fn trivial_ascii(&self, bytes: &[u8], encode: bool) -> bool {
        self.ascii_compatible
            && bytes.is_ascii()
            && !bytes.contains(&if encode { b'\n' } else { b'\r' })
    }

    fn push_roots<H: TextHost>(&self, ctx: &mut H) {
        ctx.push_specpdl_root(Value::from_sym_id(self.coding_type));
        if let Some(ccl) = self.ccl {
            for value in [ccl.decoder, ccl.encoder, ccl.valids] {
                ctx.push_specpdl_root(value);
            }
        }
        for charset in self.hz.iter().chain(self.sjis.iter().flatten()) {
            ctx.push_specpdl_root(Value::from_sym_id(*charset));
        }
        if let Some(codec) = &self.charset {
            for &charset in codec.charsets() {
                ctx.push_specpdl_root(Value::from_sym_id(charset));
            }
        }
        for (spec, charsets) in self.full_iso.iter().chain(self.euc.iter()) {
            for &charset in charsets {
                ctx.push_specpdl_root(Value::from_sym_id(charset));
            }
            for &charset in spec.initial.iter().flatten() {
                ctx.push_specpdl_root(Value::from_sym_id(charset));
            }
            for &(charset, _) in &spec.request {
                ctx.push_specpdl_root(Value::from_sym_id(charset));
            }
            if let Some(safe) = &spec.safe_charsets {
                for &charset in safe {
                    ctx.push_specpdl_root(Value::from_sym_id(charset));
                }
            }
        }
        if let NativeFallback::EncodingRs(_, Some(charset)) = self.fallback {
            ctx.push_specpdl_root(Value::from_sym_id(charset));
        }
    }
}

/// Output of the shared non-hook decode core: lets raw-byte callers take an
/// owned [`LispString`] without GC boxing/cloning while string callers keep
/// `NOCOPY` identity and `(charset ...)` text-property attachments.
enum DecodedCoreText {
    /// Caller's own Lisp string object returned unchanged (`NOCOPY` hit).
    Original(Value),
    /// Fresh owned `LispString` (no GC allocation until a `Value` caller needs one).
    Owned(neovm_value::heap_types::LispString),
    /// Boxed `Value` carrying `(charset ...)` text property runs.
    WithProperties(Value),
}

impl DecodedCoreText {
    fn into_value(self) -> Value {
        match self {
            Self::Original(value) | Self::WithProperties(value) => value,
            Self::Owned(text) => Value::heap_string(text),
        }
    }

    fn into_lisp_string(self) -> neovm_value::heap_types::LispString {
        match self {
            Self::Owned(text) => text,
            Self::Original(value) | Self::WithProperties(value) => value
                .as_lisp_string()
                .expect("decoded text must be a Lisp string")
                .clone(),
        }
    }
}

/// Finalize decoded multibyte Emacs internal `bytes` and `(charset ...)`
/// property `runs` for `eol` and `dst_multibyte`, matching GNU `decode_coding`
/// (`src/coding.c:6832-6844`, `:7060-7068`, `:7252-7261`, `:7481`, `:8155-8156`).
///
/// When `dst_multibyte` is false (unibyte buffer destination), the returned
/// `LispString` is already in unibyte storage form (`str_as_unibyte`), its
/// property intervals are clamped to and adjusted in that unibyte coordinate
/// space (guaranteeing every interval satisfies `end <= schars()`), and GNU's
/// `coding->produced_char` (decoded character count minus deleted DOS `\r`s)
/// is recorded on `run`.
fn decoded_core_text_for_destination(
    mut bytes: Vec<u8>,
    mut runs: Vec<StringTextPropertyRun>,
    eol: crate::emacs_core::coding::ResolvedEol,
    dst_multibyte: bool,
    run: &mut CodingRun<'_>,
) -> DecodedCoreText {
    if dst_multibyte {
        decode_eol_bytes_and_adjust_runs(&mut bytes, &mut runs, eol, true);
        // Same count the unibyte arm records. A later `str_as_unibyte` of
        // this text is longer, and that byte length is not `produced_char`.
        run.record_produced_chars(neovm_value::emacs_char::chars_in_multibyte(&bytes) as i64);
        if runs.is_empty() {
            DecodedCoreText::Owned(neovm_value::heap_types::LispString::from_emacs_bytes(bytes))
        } else {
            DecodedCoreText::WithProperties(decoded_string_with_charset_runs(bytes, runs))
        }
    } else {
        let pre_eol_chars = neovm_value::emacs_char::chars_in_multibyte(&bytes) as i64;
        let mut unibyte = neovm_value::emacs_char::str_as_unibyte(&bytes);
        let unibyte_len = unibyte.len();
        for prop_run in &mut runs {
            prop_run.start = prop_run.start.min(unibyte_len);
            prop_run.end = prop_run.end.min(unibyte_len);
        }
        runs.retain(|prop_run| prop_run.start < prop_run.end);
        let deleted_crs = decode_eol_bytes_and_adjust_runs(&mut unibyte, &mut runs, eol, false);
        run.record_produced_chars(pre_eol_chars - deleted_crs as i64);
        let ls = neovm_value::heap_types::LispString::from_unibyte(unibyte);
        if runs.is_empty() {
            DecodedCoreText::Owned(ls)
        } else {
            let value = Value::heap_string(ls);
            neovm_value::value::set_string_text_properties_for_value(value, runs);
            DecodedCoreText::WithProperties(value)
        }
    }
}

/// True iff `s` is a multibyte `LispString` containing at least one
/// already-decoded non-ASCII, non-byte8 character (`>= 0x80` and not
/// `0x3FFF80..=0x3FFFFF`).  GNU `ONE_MORE_BYTE` (`src/coding.c:633-656`)
/// returns `-char_code` for those characters instead of raw bytes, passing them
/// through decoding unchanged and terminating any partial byte sequence.
fn lisp_string_has_literal_multibyte_chars(s: &neovm_value::heap_types::LispString) -> bool {
    if !s.is_multibyte() {
        return false;
    }
    let bytes = s.as_bytes();
    if bytes.is_ascii() {
        return false;
    }
    let mut pos = 0usize;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b < 0x80 {
            pos += 1;
        } else if neovm_value::emacs_char::char_byte8_head_p(b) && pos + 1 < bytes.len() {
            pos += 2;
        } else {
            return true;
        }
    }
    false
}

/// One contiguous segment of a multibyte decode source under GNU's
/// `ONE_MORE_BYTE` rule (`src/coding.c:633-656`).
#[derive(Debug, PartialEq, Eq)]
enum MultibyteDecodeSegment<'a> {
    /// Contiguous ASCII (`< 0x80`) and raw eight-bit chars un-encoded back to
    /// raw bytes `0x00..=0xFF` for the decoder.
    RawBytes(Vec<u8>),
    /// Contiguous already-decoded non-ASCII, non-byte8 Emacs multibyte bytes
    /// that pass through decoding unchanged.
    LiteralMultibyte(&'a [u8]),
}

fn split_multibyte_decode_segments(
    s: &neovm_value::heap_types::LispString,
) -> Vec<MultibyteDecodeSegment<'_>> {
    debug_assert!(s.is_multibyte());
    let bytes = s.as_bytes();
    let mut segments = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b < 0x80 || (neovm_value::emacs_char::char_byte8_head_p(b) && pos + 1 < bytes.len()) {
            let mut raw = Vec::new();
            while pos < bytes.len() {
                let cur = bytes[pos];
                if cur < 0x80 {
                    raw.push(cur);
                    pos += 1;
                } else if neovm_value::emacs_char::char_byte8_head_p(cur) && pos + 1 < bytes.len() {
                    let (ch, len) = neovm_value::emacs_char::string_char(&bytes[pos..]);
                    raw.push(neovm_value::emacs_char::char_to_byte8(ch.code()));
                    pos += len;
                } else {
                    break;
                }
            }
            segments.push(MultibyteDecodeSegment::RawBytes(raw));
        } else {
            let start = pos;
            while pos < bytes.len() {
                let cur = bytes[pos];
                if cur < 0x80
                    || (neovm_value::emacs_char::char_byte8_head_p(cur) && pos + 1 < bytes.len())
                {
                    break;
                }
                let (_, len) = neovm_value::emacs_char::string_char(&bytes[pos..]);
                pos += len;
            }
            segments.push(MultibyteDecodeSegment::LiteralMultibyte(&bytes[start..pos]));
        }
    }
    segments
}

/// Build the raw-byte view `detect_coding` inspects for a multibyte source:
/// raw-byte segments stay verbatim, while each literal multibyte run becomes a
/// single ASCII space separator so already-decoded chars never inject spurious
/// SJIS/UTF-8 bytes and never glue non-adjacent raw bytes together.  When no
/// raw-byte segment contains a high byte (`>= 0x80`), GNU `check_ascii`
/// (`src/coding.c:6185`) still sees the literal multibyte character's high byte
/// and `detect_coding_utf_8` (`:1161`) accepts `c < 0`, so emit a valid 2-byte
/// UTF-8 marker for the first literal run to match GNU's `utf-8` detection
/// instead of falling back to pure-ASCII `undecided`.
fn multibyte_detection_bytes(segments: &[MultibyteDecodeSegment<'_>]) -> Vec<u8> {
    let raw_has_non_ascii = segments.iter().any(|seg| match seg {
        MultibyteDecodeSegment::RawBytes(raw) => raw.iter().any(|&b| b >= 0x80),
        MultibyteDecodeSegment::LiteralMultibyte(_) => false,
    });
    let mut emitted_utf8_marker = false;
    let mut out = Vec::new();
    for seg in segments {
        match seg {
            MultibyteDecodeSegment::RawBytes(raw) => out.extend_from_slice(raw),
            MultibyteDecodeSegment::LiteralMultibyte(_) => {
                if !raw_has_non_ascii && !emitted_utf8_marker {
                    out.extend_from_slice(&[0xC3, 0xA9]);
                    emitted_utf8_marker = true;
                } else {
                    out.push(b' ');
                }
            }
        }
    }
    out
}

/// Decode one contiguous raw-byte segment of a multibyte source using the
/// active codec, flushing any incomplete trailing bytes as eight-bit chars
/// (GNU `ONE_MORE_BYTE` returning `-char_code` terminates an incomplete
/// multi-byte sequence).
#[allow(clippy::too_many_arguments)]
fn decode_registered_fallthrough_source(
    bytes: &[u8],
    codecs: &ResolvedCodecs,
    eol: DosEolLookahead,
) -> Option<DecodedSource> {
    if codecs.trivial_ascii(bytes, false) {
        return None;
    }
    match codecs.fallback {
        NativeFallback::RawText => Some(decode_raw_text_source(bytes, eol)),
        NativeFallback::Utf8 => Some(decode_via_utf8(bytes, eol)),
        _ => None,
    }
}

fn decode_raw_bytes_segment<H: TextHost>(
    ctx: &H,
    bytes: &[u8],
    _coding: RuntimeCodingSystem,
    codecs: &ResolvedCodecs,
    decoder_state: &mut CodingDecoderState,
    dos_eol: DosEolLookahead,
    at_stream_start: bool,
) -> Result<(Vec<u8>, Vec<StringTextPropertyRun>), neovm_value::error::Flow> {
    if !at_stream_start {
        decoder_state.utf8_signature = Utf8SignatureState::Started;
        decoder_state.utf16.bom_consumed = true;
    }
    let decoded = if codecs.no_conv_multibyte {
        Some(DecodedSource::whole(
            decode_raw_text_multibyte(bytes),
            bytes,
        ))
    } else if codecs.utf8_signature {
        Some(decode_utf8_signature_source(
            bytes,
            &mut decoder_state.utf8_signature,
            dos_eol,
        ))
    } else if codecs.custom_utf8_plain {
        Some(decode_via_utf8(bytes, dos_eol))
    } else if let Some((endian, bom)) = codecs.custom_utf16 {
        Some(decode_via_utf16(
            bytes,
            endian,
            bom,
            &mut decoder_state.utf16,
            dos_eol,
        ))
    } else if let Some(spec) = &codecs.ccl {
        Some(DecodedSource::whole(
            decode_via_ccl_eol(bytes, *spec, EolType::Unix, ctx.symbol_mode())?,
            bytes,
        ))
    } else if let Some((spec, charsets)) = &codecs.full_iso {
        Some(decode_via_iso2022(
            bytes,
            spec,
            charsets,
            decoder_state.iso_2022_mut(),
            dos_eol,
        ))
    } else if let Some((spec, _)) = &codecs.euc {
        Some(decode_via_euc(bytes, spec, dos_eol))
    } else if let Some(charsets) = &codecs.sjis {
        Some(decode_via_sjis(bytes, charsets, dos_eol))
    } else if let Some(codec) = &codecs.charset {
        Some(codec.decode(bytes, dos_eol))
    } else {
        decode_registered_fallthrough_source(bytes, codecs, dos_eol)
    };

    if let Some(mut decoded) = decoded {
        let tail = &bytes[decoded.consumed.bytes()..];
        if !tail.is_empty() {
            flush_last_block_into(&mut decoded.bytes, tail);
        }
        Ok((decoded.bytes, decoded.runs))
    } else {
        // Single-byte / ASCII fallback (`iso-latin-1`, etc.): inhibit EOL here
        // because the caller performs the single post-assembly `decode_eol`.
        let decoded_str = codecs.fallback.decode(bytes);
        let runs = codecs.fallback.property_runs(&decoded_str);
        Ok((decoded_str.into_bytes(), runs))
    }
}

/// Decode a multibyte `LispString` that contains already-decoded non-ASCII,
/// non-byte8 characters, preserving them per GNU `ONE_MORE_BYTE`
/// (`src/coding.c:633-656`) and `produce_chars` (`src/coding.c:7096-7135`).
#[allow(clippy::too_many_arguments)]
fn decode_multibyte_literal_source_core<H: TextHost>(
    ctx: &H,
    source: &neovm_value::heap_types::LispString,
    coding: RuntimeCodingSystem,
    mut reported_coding: RuntimeCodingSystem,
    effective_decoder: EffectiveDecoder,
    codecs: &ResolvedCodecs,
    decode_translation: &crate::emacs_core::coding::ResolvedTranslationTables,
    dst_multibyte: bool,
    run: &mut CodingRun<'_>,
) -> Result<(DecodedCoreText, RuntimeCodingSystem), neovm_value::error::Flow> {
    debug_assert!(
        !codecs.emacs_mule,
        "Mule decoding requires the original whole-source view"
    );
    let decoded_eol = runtime_coding_eol(ctx.coding_systems(), coding);
    let dos_eol = if matches!(decoded_eol, EolType::Dos)
        && ctx.eol_conversion() == crate::emacs_core::coding::EolConversion::Enabled
    {
        DosEolLookahead::Required
    } else {
        DosEolLookahead::NotRequired
    };

    let segments = split_multibyte_decode_segments(source);
    run.record(SourceConsumed::all(source.as_bytes()));

    // GNU `produce_chars` (`src/coding.c:7096-7135`) for `raw-text` /
    // `no-conversion` (`chars_at_source == 1`): when `dst_multibyte` is true,
    // literal multibyte chars pass through verbatim; when `dst_multibyte` is
    // false, `ONE_MORE_BYTE` returns `-char_code` and `*dst++ = (unsigned char)c`.
    if effective_decoder == EffectiveDecoder::RetainedUndecided
        || codecs.custom_raw_text
        || matches!(codecs.fallback, NativeFallback::RawText)
    {
        if dst_multibyte {
            let mut combined = Vec::with_capacity(source.sbytes());
            for seg in &segments {
                match seg {
                    MultibyteDecodeSegment::RawBytes(raw) => {
                        combined.extend_from_slice(&decode_raw_text_multibyte(raw));
                    }
                    MultibyteDecodeSegment::LiteralMultibyte(lit) => {
                        combined.extend_from_slice(lit);
                    }
                }
            }
            let resolution = decoded_eol.resolve_for_decode(&combined, ctx.eol_conversion());
            reported_coding =
                adjusted_coding_name(ctx.coding_systems(), reported_coding, resolution);
            return Ok((
                decoded_core_text_for_destination(
                    combined,
                    Vec::new(),
                    resolution.eol(),
                    true,
                    run,
                ),
                reported_coding,
            ));
        } else {
            let mut unibyte = Vec::with_capacity(source.schars());
            for seg in &segments {
                match seg {
                    MultibyteDecodeSegment::RawBytes(raw) => unibyte.extend_from_slice(raw),
                    MultibyteDecodeSegment::LiteralMultibyte(lit) => {
                        let mut pos = 0usize;
                        while pos < lit.len() {
                            let (ch, len) = neovm_value::emacs_char::string_char(&lit[pos..]);
                            unibyte.push(0u8.wrapping_sub(ch.code() as u8));
                            pos += len;
                        }
                    }
                }
            }
            let resolution = decoded_eol.resolve_for_decode(&unibyte, ctx.eol_conversion());
            reported_coding =
                adjusted_coding_name(ctx.coding_systems(), reported_coding, resolution);
            decode_eol_bytes_in_place(&mut unibyte, resolution.eol());
            run.record_produced_chars(unibyte.len() as i64);
            return Ok((
                DecodedCoreText::Owned(neovm_value::heap_types::LispString::from_unibyte(unibyte)),
                reported_coding,
            ));
        }
    }

    let mut combined_bytes = Vec::with_capacity(source.sbytes());
    let mut runs: Vec<StringTextPropertyRun> = Vec::new();
    let mut char_offset = 0usize;
    let mut at_stream_start = true;
    let mut decoder_state = CodingDecoderState::default();
    if let Some((spec, _)) = &codecs.full_iso {
        decoder_state.iso_2022_mut().designate_initially(spec);
    }
    for seg in &segments {
        match seg {
            MultibyteDecodeSegment::RawBytes(raw) => {
                let (seg_bytes, seg_runs) = decode_raw_bytes_segment(
                    ctx,
                    raw,
                    coding,
                    codecs,
                    &mut decoder_state,
                    dos_eol,
                    at_stream_start,
                )?;
                at_stream_start = false;
                let seg_chars = neovm_value::emacs_char::chars_in_multibyte(&seg_bytes);
                if seg_runs.is_empty() {
                    if seg_chars > 0
                        && let Some(last) = runs.last_mut()
                        && last.end == char_offset
                    {
                        last.end += seg_chars;
                    }
                } else {
                    for mut r in seg_runs {
                        r.start += char_offset;
                        r.end += char_offset;
                        if let Some(last) = runs.last_mut()
                            && last.end == r.start
                            && last.plist.is_cons()
                            && r.plist.is_cons()
                            && last.plist.cons_car() == r.plist.cons_car()
                            && last.plist.cons_cdr().is_cons()
                            && r.plist.cons_cdr().is_cons()
                            && last.plist.cons_cdr().cons_car() == r.plist.cons_cdr().cons_car()
                            && last.plist.cons_cdr().cons_cdr().is_nil()
                            && r.plist.cons_cdr().cons_cdr().is_nil()
                        {
                            last.end = r.end;
                        } else {
                            runs.push(r);
                        }
                    }
                }
                combined_bytes.extend_from_slice(&seg_bytes);
                char_offset += seg_chars;
            }
            MultibyteDecodeSegment::LiteralMultibyte(lit) => {
                at_stream_start = false;
                decoder_state.utf8_signature = Utf8SignatureState::Started;
                if codecs.full_iso.is_some() {
                    decoder_state.iso_2022_mut().reset_for_literal_multibyte();
                }
                let lit_chars = neovm_value::emacs_char::chars_in_multibyte(lit);
                if lit_chars > 0
                    && let Some(last) = runs.last_mut()
                    && last.end == char_offset
                {
                    last.end += lit_chars;
                }
                combined_bytes.extend_from_slice(lit);
                char_offset += lit_chars;
            }
        }
    }

    if !decode_translation.is_empty() {
        combined_bytes =
            decode_translation.translate_for_decode(&combined_bytes, ctx.symbol_mode())?;
        let new_chars = neovm_value::emacs_char::chars_in_multibyte(&combined_bytes);
        for prop_run in &mut runs {
            prop_run.start = prop_run.start.min(new_chars);
            prop_run.end = prop_run.end.min(new_chars);
        }
        runs.retain(|r| r.start < r.end);
    }

    let resolution = decoded_eol.resolve_for_decode(&combined_bytes, ctx.eol_conversion());
    reported_coding = adjusted_coding_name(ctx.coding_systems(), reported_coding, resolution);
    Ok((
        decoded_core_text_for_destination(
            combined_bytes,
            runs,
            resolution.eol(),
            dst_multibyte,
            run,
        ),
        reported_coding,
    ))
}

/// Raw input, detector-bound file input, or an original Mule source view.
enum DecodeInput<'a> {
    Raw(&'a [u8]),
    FileGap(crate::emacs_core::coding::read_detection::DetectedFileInput<'a>),
    EmacsMule {
        source: emacs_mule::Source<'a>,
        object: Value,
    },
}

impl<'a> DecodeInput<'a> {
    fn bytes(&self) -> &'a [u8] {
        match self {
            Self::Raw(bytes) => bytes,
            Self::FileGap(input) => input.bytes(),
            Self::EmacsMule { source, .. } => source.physical_bytes(),
        }
    }
}

/// A fully validated, unchanged-byte FileGap conversion. Its constructor is
/// private and consumes the detector-bound source; no count can be rebound to
/// another byte slice. The general decoder remains the only fallback.
struct ValidatedFileGap<'a> {
    bytes: &'a [u8],
    chars: usize,
    eol: crate::emacs_core::coding::DecodeEolResolution,
}

fn file_gap_unchanged_eol(
    evidence: crate::emacs_core::coding::read_detection::FileUtf8Eol,
    configured: crate::emacs_core::coding::EolType,
    conversion: crate::emacs_core::coding::EolConversion,
) -> Option<crate::emacs_core::coding::DecodeEolResolution> {
    use crate::emacs_core::coding::read_detection::FileUtf8Eol;
    use crate::emacs_core::coding::{DecodeEolResolution, EolConversion, EolType, ResolvedEol};
    if conversion != EolConversion::Enabled {
        return None;
    }
    match (configured, evidence) {
        (EolType::Unix, FileUtf8Eol::None | FileUtf8Eol::Lf) => {
            Some(DecodeEolResolution::Specified(ResolvedEol::Unix))
        }
        (EolType::Undecided, FileUtf8Eol::Lf) => {
            Some(DecodeEolResolution::Adjusted(ResolvedEol::Unix))
        }
        (EolType::Undecided, FileUtf8Eol::None) => Some(DecodeEolResolution::NotSeen),
        (_, FileUtf8Eol::CarriageReturn)
        | (EolType::Dos | EolType::Mac, FileUtf8Eol::None | FileUtf8Eol::Lf) => None,
    }
}

impl<'a> ValidatedFileGap<'a> {
    #[allow(clippy::too_many_arguments)]
    fn from_detected<H: TextHost>(
        input: &crate::emacs_core::coding::read_detection::DetectedFileInput<'a>,
        ctx: &H,
        entry: CodingEntry,
        coding: RuntimeCodingSystem,
        codecs: &ResolvedCodecs,
        dst_multibyte: bool,
        translation: &crate::emacs_core::coding::ResolvedTranslationTables,
        configured_eol: crate::emacs_core::coding::EolType,
    ) -> Option<Self> {
        use crate::emacs_core::coding::read_detection::FileUtf8Evidence;
        let FileUtf8Evidence::Complete { chars, eol } = input.evidence() else {
            return None;
        };
        let bytes = input.bytes();
        // Match GNU coding.c:7930 before considering any payload copy.
        if entry != CodingEntry::FileGap
            || !dst_multibyte
            || !codecs.custom_utf8_plain
            // These dispatch arms precede custom_utf8_plain. In particular,
            // HZ can be recognized by a pre-write hook even with no post-read
            // hook; keep that existing codec on its ordinary decode path.
            || codecs.utf7.is_some()
            || codecs.hz.is_some()
            || codecs.emacs_mule
            || codecs.no_conv_multibyte
            || codecs.utf8_signature
            || codecs.custom_raw_text
            || !codecs.ascii_compatible
            || !translation.is_empty()
            || ctx
                .forwarded_variable_value(intern("disable-ascii-optimization"))
                .unwrap_or_else(|| {
                    ctx.visible_variable_value_or_nil(intern("disable-ascii-optimization"))
                })
                .is_truthy()
            || ctx
                .coding_systems()
                .registered_coding(coding)
                .is_none_or(|view| view.attrs().post_read_conversion.is_some())
        {
            return None;
        }
        let eol = file_gap_unchanged_eol(eol, configured_eol, ctx.eol_conversion())?;
        Some(Self { bytes, chars, eol })
    }

    fn into_text(self) -> neovm_value::heap_types::LispString {
        neovm_value::heap_types::LispString::from_emacs_bytes_with_chars(
            self.bytes.to_vec(),
            self.chars,
        )
    }
}

/// Exercise the actual source-bound constructor from an evaluator test host.
/// The override changes only codec policy after complete-source detection, so
/// a rejected codec cannot hide behind unavailable detector evidence.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn validated_file_gap_chars_for_test<H: TextHost>(
    ctx: &H,
    bytes: &[u8],
    coding_override: Option<RuntimeCodingSystem>,
) -> Option<usize> {
    use crate::emacs_core::coding::read_detection::{FileUtf8Evidence, select_for_file_gap};
    let entry = CodingEntry::FileGap;
    let EntryDetection::Here(block) = entry.detection() else {
        panic!("file-gap test fixture must own detection");
    };
    let mut coding = RuntimeCodingSystem::from_symbol(intern("prefer-utf-8"));
    let mut reported = coding;
    let mut effective = EffectiveDecoder::Configured;
    let selected = select_for_file_gap(
        ctx.coding_systems(),
        coding,
        bytes,
        block,
        ctx.symbol_mode(),
        false,
    );
    apply_read_selection(
        selected.selection(),
        &mut coding,
        &mut reported,
        &mut effective,
    );
    let input = selected.into_input();
    assert!(matches!(
        input.evidence(),
        FileUtf8Evidence::Complete { .. }
    ));
    assert!(std::ptr::eq(input.bytes(), bytes));
    let (coding, effective) = match coding_override {
        Some(override_coding) => (override_coding, EffectiveDecoder::Configured),
        None => (coding, effective),
    };
    let codecs = ResolvedCodecs::resolve(ctx, coding, false, effective);
    let translation = crate::emacs_core::coding::ResolvedTranslationTables::resolve_registered(
        ctx, coding, false,
    );
    let dst_multibyte = ctx
        .buffers()
        .current_buffer()
        .map_or(true, |buffer| buffer.get_multibyte());
    ValidatedFileGap::from_detected(
        &input,
        ctx,
        entry,
        coding,
        &codecs,
        dst_multibyte,
        &translation,
        runtime_coding_eol(ctx.coding_systems(), coding),
    )
    .map(|validated| validated.chars)
}

/// Whether the FileGap detector attached whole-source UTF-8 evidence to
/// `bytes`. `select_with_evidence` carries evidence only when the undecided
/// detector re-bases to a concrete coding, so a pure-ASCII source answers
/// `false` and the untouched-bytes proof declines by construction. The ASCII
/// gap proof (GNU `decode_coding_gap`'s shortcut) is the proof for that
/// source.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn file_gap_detector_evidence_is_complete_for_test<H: TextHost>(
    ctx: &H,
    bytes: &[u8],
    coding: RuntimeCodingSystem,
) -> bool {
    use crate::emacs_core::coding::read_detection::{FileUtf8Evidence, select_for_file_gap};
    let EntryDetection::Here(block) = CodingEntry::FileGap.detection() else {
        panic!("file-gap test fixture must own detection");
    };
    let selected = select_for_file_gap(
        ctx.coding_systems(),
        coding,
        bytes,
        block,
        ctx.symbol_mode(),
        false,
    );
    matches!(
        selected.into_input().evidence(),
        FileUtf8Evidence::Complete { .. }
    )
}

/// GNU `decode_coding_gap`'s pure-ASCII fast branch (`src/coding.c:7930-7999`),
/// bound to the exact detector-scanned source.
///
/// The constructor is the ONE place the rest of GNU's guard is evaluated:
/// `!disable-ascii-optimization`, an ASCII-compatible coding system with no
/// `:post-read-conversion`, a nil translation table, and an actual file-gap
/// destination. Its only consumer builds the text in ONE pass: the EOL
/// rewrite is fused with the copy and the character count is the produced
/// byte count (pure ASCII is one character per byte), so the payload is never
/// walked again.
struct AsciiFileGap<'a> {
    bytes: &'a [u8],
    eol: crate::emacs_core::coding::DecodeEolResolution,
}

impl<'a> AsciiFileGap<'a> {
    #[allow(clippy::too_many_arguments)]
    fn from_detected<H: TextHost>(
        input: &crate::emacs_core::coding::read_detection::DetectedFileInput<'a>,
        ctx: &H,
        entry: CodingEntry,
        coding: RuntimeCodingSystem,
        configured_eol: crate::emacs_core::coding::EolType,
        run: &CodingRun<'_>,
    ) -> Option<Self> {
        use crate::emacs_core::coding::{EolConversion, ResolvedTranslationTables};
        // GNU evaluates this guard before any payload copy
        // (`src/coding.c:7930-7935`), and only a requested gap destination
        // runs `decode_coding_gap` at all. `disable-ascii-optimization` is
        // read through the forwarded-then-visible chain the decoder uses.
        if entry != CodingEntry::FileGap
            || !matches!(
                run.mule_destination,
                Some(MuleDestination::Requested(
                    mule_destination::Request::FileGap { .. }
                ))
            )
            || !input.bytes().is_ascii()
            || !ResolvedTranslationTables::registered_table_is_nil(ctx, coding, false)
            || ctx
                .forwarded_variable_value(intern("disable-ascii-optimization"))
                .unwrap_or_else(|| {
                    ctx.visible_variable_value_or_nil(intern("disable-ascii-optimization"))
                })
                .is_truthy()
            || ctx
                .coding_systems()
                .registered_coding(coding)
                .is_none_or(|view| {
                    !view.ascii_compatible_p() || view.post_read_conversion().is_some()
                })
        {
            return None;
        }
        // GNU's gap shortcut converts a fixed DOS/Mac EOL even when the live
        // `inhibit-eol-conversion` variable is set (`src/coding.c:7967-7999`).
        // Full non-ASCII decoding still consults the live variable.
        let conversion = if configured_eol == crate::emacs_core::coding::EolType::Undecided {
            ctx.eol_conversion()
        } else {
            EolConversion::Enabled
        };
        let eol = configured_eol.resolve_for_decode(input.bytes(), conversion);
        Some(Self {
            bytes: input.bytes(),
            eol,
        })
    }

    /// The produced text bytes: GNU `decode_eol` fused with the copy. Pure
    /// ASCII keeps one character per produced byte, so the caller can take the
    /// length as the character count.
    fn materialize(self) -> Vec<u8> {
        use crate::emacs_core::coding::ResolvedEol;
        let bytes = self.bytes;
        // One allocation for the whole payload, including the terminator
        // `from_owned_payload` appends. `push_terminator` reallocates when
        // `len == capacity`, so spare exactly that byte here.
        let mut text = Vec::with_capacity(bytes.len() + 1);
        match self.eol.eol() {
            ResolvedEol::Unix => text.extend_from_slice(bytes),
            ResolvedEol::Mac => {
                for &byte in bytes {
                    text.push(if byte == b'\r' { b'\n' } else { byte });
                }
            }
            ResolvedEol::Dos => {
                let mut pos = 0usize;
                while pos < bytes.len() {
                    if bytes[pos] == b'\r' && pos + 1 < bytes.len() && bytes[pos + 1] == b'\n' {
                        text.push(b'\n');
                        pos += 2;
                    } else {
                        text.push(bytes[pos]);
                        pos += 1;
                    }
                }
            }
        }
        debug_assert!(
            text.is_ascii(),
            "a proven ASCII gap stays ASCII through every EOL rewrite"
        );
        text
    }

    fn into_text(self, dst_multibyte: bool, run: &mut CodingRun<'_>) -> DecodedCoreText {
        let text = self.materialize();
        if dst_multibyte {
            // Pure ASCII: character count == produced byte length, no rescan.
            DecodedCoreText::Owned(neovm_value::heap_types::LispString::from_ascii_emacs_bytes(
                text,
            ))
        } else {
            run.record_produced_chars(text.len() as i64);
            DecodedCoreText::Owned(neovm_value::heap_types::LispString::from_unibyte(text))
        }
    }
}

/// The two facts that let a file-gap source skip a decoder (GNU
/// `decode_coding_gap`'s fast branch, `src/coding.c:7930-7999`). One proof per
/// fact; the constructors are the only policy evaluation.
enum ProvenFileGap<'a> {
    /// The whole source decodes to itself: the detector's exact character
    /// count, and an EOL resolution that rewrites no byte.
    Unchanged(ValidatedFileGap<'a>),
    /// Pure ASCII under the gap optimization: the character count is the
    /// produced length and Mac/DOS EOL is rewritten while the text is built.
    Ascii(AsciiFileGap<'a>),
}

impl<'a> ProvenFileGap<'a> {
    #[allow(clippy::too_many_arguments)]
    fn from_detected<H: TextHost>(
        input: &DecodeInput<'a>,
        ctx: &H,
        entry: CodingEntry,
        coding: RuntimeCodingSystem,
        codecs: &ResolvedCodecs,
        dst_multibyte: bool,
        translation: &crate::emacs_core::coding::ResolvedTranslationTables,
        configured_eol: crate::emacs_core::coding::EolType,
        run: &CodingRun<'_>,
    ) -> Option<Self> {
        let DecodeInput::FileGap(gap) = input else {
            return None;
        };
        if let Some(unchanged) = ValidatedFileGap::from_detected(
            gap,
            ctx,
            entry,
            coding,
            codecs,
            dst_multibyte,
            translation,
            configured_eol,
        ) {
            return Some(Self::Unchanged(unchanged));
        }
        AsciiFileGap::from_detected(gap, ctx, entry, coding, configured_eol, run).map(Self::Ascii)
    }

    fn bytes(&self) -> &'a [u8] {
        match self {
            Self::Unchanged(validated) => validated.bytes,
            Self::Ascii(ascii) => ascii.bytes,
        }
    }

    fn eol(&self) -> crate::emacs_core::coding::DecodeEolResolution {
        match self {
            Self::Unchanged(validated) => validated.eol,
            Self::Ascii(ascii) => ascii.eol,
        }
    }

    /// When this proof leaves the caller's exact input slice byte-for-byte
    /// unchanged (valid canonical UTF-8 Unix or pure ASCII Unix), return its
    /// exact character count so file-I/O callers can insert the source bytes
    /// directly without allocating and copying a temporary `LispString`.
    fn unchanged_source_chars(&self) -> Option<usize> {
        use crate::emacs_core::coding::ResolvedEol;
        match self {
            Self::Unchanged(validated) => Some(validated.chars),
            Self::Ascii(ascii) if ascii.eol.eol() == ResolvedEol::Unix => Some(ascii.bytes.len()),
            Self::Ascii(_) => None,
        }
    }

    fn into_text(self, dst_multibyte: bool, run: &mut CodingRun<'_>) -> DecodedCoreText {
        match self {
            Self::Unchanged(validated) => DecodedCoreText::Owned(validated.into_text()),
            Self::Ascii(ascii) => ascii.into_text(dst_multibyte, run),
        }
    }
}

/// Shared non-hook decode pipeline used by both
/// [`builtin_coding_string_in_context`] (decode path) and
/// [`decode_raw_bytes_in_context`] (file and subprocess I/O).
///
/// Runs the single native decoder dispatch, `CODING_MODE_LAST_BLOCK` tail
/// flush, and single post-decoder EOL resolution (`decode_eol`,
/// src/coding.c:7481) without duplicating codec or EOL rules across entry
/// points.
#[allow(clippy::too_many_arguments)]
fn decode_non_hook_bytes_core<H: TextHost>(
    ctx: &mut H,
    input: DecodeInput<'_>,
    coding: RuntimeCodingSystem,
    mut reported_coding: RuntimeCodingSystem,
    effective_decoder: EffectiveDecoder,
    codecs: &ResolvedCodecs,
    entry: CodingEntry,
    mut dst_multibyte: bool,
    run: &mut CodingRun<'_>,
    nocopy_source: Option<Value>,
) -> Result<(DecodedCoreText, RuntimeCodingSystem), neovm_value::error::Flow> {
    let skips_decode_translation = effective_decoder == EffectiveDecoder::RetainedUndecided
        || codecs.custom_raw_text
        || matches!(codecs.fallback, NativeFallback::RawText)
        || codecs.coding_type == intern("raw-text");
    let prepare_mule_destination =
        codecs.emacs_mule && matches!(run.mule_destination, Some(MuleDestination::Requested(_)));
    let decode_translation = if skips_decode_translation || prepare_mule_destination {
        crate::emacs_core::coding::ResolvedTranslationTables::empty()
    } else {
        crate::emacs_core::coding::ResolvedTranslationTables::resolve_registered(ctx, coding, false)
    };
    // Preparing an actual buffer destination runs before-change callbacks.
    // Only that translated route needs an owned physical source across GC.
    let owned_source = if prepare_mule_destination {
        Some(input.bytes().to_vec())
    } else {
        None
    };
    let bytes = owned_source.as_deref().unwrap_or_else(|| input.bytes());
    // Preserve internal byte8/literal interpretation before detector evidence
    // is spent. Owning physical bytes does not change the source mode.
    let mule_source = match &input {
        DecodeInput::EmacsMule {
            source: emacs_mule::Source::InternalMultibyte(_),
            ..
        } => Some(emacs_mule::Source::InternalMultibyte(bytes)),
        DecodeInput::EmacsMule {
            source: emacs_mule::Source::ExternalBytes(_),
            ..
        } => Some(emacs_mule::Source::ExternalBytes(bytes)),
        DecodeInput::Raw(_) | DecodeInput::FileGap(_) => None,
    };

    let source_object = match &input {
        DecodeInput::EmacsMule { object, .. } => Some(*object),
        DecodeInput::Raw(_) | DecodeInput::FileGap(_) => None,
    };
    let decoded_eol = runtime_coding_eol(ctx.coding_systems(), coding);
    // GNU `decode_coding_gap`'s fast branch (`src/coding.c:7930-7999`): one
    // proof per file-gap fact, then ONE consumer that builds the text from the
    // exact source the detector scanned. The unchanged-bytes proof (UTF-8
    // rebase evidence) keeps its detector character count and rewrites no
    // byte; the ASCII proof takes the produced byte length as the character
    // count and fuses the EOL rewrite with the copy.
    if let Some(proven) = ProvenFileGap::from_detected(
        &input,
        ctx,
        entry,
        coding,
        codecs,
        dst_multibyte,
        &decode_translation,
        decoded_eol,
        run,
    ) {
        run.record(SourceConsumed::all(proven.bytes()));
        let reported = adjusted_coding_name(ctx.coding_systems(), reported_coding, proven.eol());
        return Ok((proven.into_text(dst_multibyte, run), reported));
    }

    // The decode-side mirror, and the same single-pass rule: GNU's
    // `decode_coding` (src/coding.c:7481) runs the decoder and then calls
    // `decode_eol` once, outside every `decode_coding_*`.  The pass has to be
    // AFTER the decoder, not before it: in UTF-16 a CR is the byte pair 0D 00,
    // so collapsing CR LF in the SOURCE bytes would never see it.  The name is
    // spent up front so the arms and the fall-through cannot collapse a second
    // time -- decoding is not idempotent ("\r\r\n\n" collapses twice).
    // GNU's decoders, each of which reports `coding->consumed` for itself;
    // see `decode_units`.  The end-of-line lookahead is passed in rather
    // than derived from the name because the name's EOL leg was spent
    // above -- GNU's decoders read it off `CODING_ID_EOL_TYPE (coding->id)`
    // before the same conversion happens (src/coding.c:1250-1251).
    let dos_eol = if matches!(decoded_eol, EolType::Dos)
        && ctx.eol_conversion() == crate::emacs_core::coding::EolConversion::Enabled
    {
        DosEolLookahead::Required
    } else {
        DosEolLookahead::NotRequired
    };

    let mut scratch = CodingDecoderState::default();
    let mut mule_tail = None;
    // The prepared source owns post-before-change bytes until LAST tail flush.
    let mut prepared_source = None;
    let decoded = if effective_decoder == EffectiveDecoder::RetainedUndecided
        || codecs.custom_raw_text
    {
        Some(decode_raw_text_source(bytes, dos_eol))
    } else if codecs.emacs_mule {
        let last_block = run.flushes_last_block();
        let source = mule_source.unwrap_or(emacs_mule::Source::ExternalBytes(bytes));
        let destination = match run.mule_destination.as_ref() {
            Some(MuleDestination::Requested(request)) => Some(*request),
            _ => None,
        };
        let state = &mut run.decoder_state(&mut scratch).emacs_mule;
        let (decoded, tail) = if let Some(destination) = destination {
            let leave_destination_current_on_error =
                !matches!(destination, mule_destination::Request::FileGap { .. });
            let mut sink = mule_destination::Sink::begin(
                ctx,
                destination,
                leave_destination_current_on_error,
            )?;
            if let Some(source) = sink.source() {
                prepared_source = Some(source.clone());
            } else if let Some(object) = source_object {
                prepared_source = Some(
                    object
                        .as_lisp_string()
                        .expect("rooted source remains a string")
                        .clone(),
                );
            }
            let source = prepared_source.as_ref().map_or(source, |text| {
                if text.is_multibyte() {
                    emacs_mule::Source::InternalMultibyte(text.as_bytes())
                } else {
                    emacs_mule::Source::ExternalBytes(text.as_bytes())
                }
            });
            // Tables and mutable source contents are read only AFTER preparation.
            let live_translation = sink.translation(coding);
            // Eligible ASCII FileGap input returned above. This production
            // therefore uses the full decoder undo protocol.
            sink.select_production(coding, false)?;
            let _live_tables = live_translation.retain_tables();
            let mode = sink.symbol_mode();
            let origin = sink.origin();
            let (mut decoded, tail) = if live_translation.is_empty() {
                // Keep the existing empty-table scalar parser and workspace budget.
                // Its completed bytes/intervals are committed once at production finish.
                emacs_mule::decode(source, dos_eol, last_block, state)
            } else {
                emacs_mule::decode_translated(
                    source,
                    dos_eol,
                    last_block,
                    state,
                    &live_translation,
                    mode,
                    origin,
                    Some(&mut sink),
                )?
            };
            let written = sink.written();
            drop(sink);
            // GNU reads the destination mode after preparation, which
            // may have changed it in a before-change callback.
            dst_multibyte = ctx
                .buffers()
                .get(written.buffer)
                .ok_or_else(|| signal("error", vec![Value::string("Selecting deleted buffer")]))?
                .get_multibyte();
            run.dst_multibyte = dst_multibyte;
            if !live_translation.is_empty() {
                decoded.runs = written.runs(ctx)?;
            }
            run.mule_destination = Some(MuleDestination::Written(Box::new(written)));
            (decoded, tail)
        } else if decode_translation.is_empty() {
            emacs_mule::decode(source, dos_eol, last_block, state)
        } else {
            emacs_mule::decode_translated(
                source,
                dos_eol,
                last_block,
                state,
                &decode_translation,
                ctx.symbol_mode(),
                1,
                None,
            )?
        };
        mule_tail = Some(tail);
        Some(decoded)
    } else if codecs.no_conv_multibyte {
        Some(DecodedSource::whole(
            decode_raw_text_multibyte(bytes),
            bytes,
        ))
    } else if codecs.utf8_signature {
        Some(decode_utf8_signature_source(
            bytes,
            &mut run.decoder_state(&mut scratch).utf8_signature,
            dos_eol,
        ))
    } else if codecs.custom_utf8_plain {
        Some(decode_via_utf8(bytes, dos_eol))
    } else if let Some((endian, bom)) = codecs.custom_utf16 {
        Some(decode_via_utf16(
            bytes,
            endian,
            bom,
            &mut run.decoder_state(&mut scratch).utf16,
            dos_eol,
        ))
    } else if let Some(spec) = &codecs.ccl {
        // A CCL program decides for itself how many bytes it reads, and
        // this port drives it to the end of the source; GNU's
        // `decode_coding_ccl` does report `coding->consumed`
        // (src/coding.c:5185), so a CCL coding system across a subprocess
        // read boundary is the one decoder still owed an answer.
        Some(DecodedSource::whole(
            decode_via_ccl_eol(bytes, *spec, EolType::Unix, ctx.symbol_mode())?,
            bytes,
        ))
    } else if let Some((spec, charsets)) = &codecs.full_iso {
        Some(decode_via_iso2022(
            bytes,
            spec,
            charsets,
            run.decoder_state(&mut scratch).iso_2022_mut(),
            dos_eol,
        ))
    } else if let Some((spec, _)) = &codecs.euc {
        Some(decode_via_euc(bytes, spec, dos_eol))
    } else if let Some(charsets) = &codecs.sjis {
        Some(decode_via_sjis(bytes, charsets, dos_eol))
    } else if let Some(codec) = &codecs.charset {
        Some(codec.decode(bytes, dos_eol))
    } else {
        decode_registered_fallthrough_source(bytes, codecs, dos_eol)
    };

    // The single decode-side EOL pass (GNU `decode_coding`, src/coding.c:7481).
    // `for_decode` resolves a VECTOR eol_type by scanning the decoded text
    // (src/coding.c:6785-6806) and updates `reported_coding` in the same step
    // (`adjust_coding_eol_type`, src/coding.c:6471).
    let text = match decoded {
        Some(mut decoded) => {
            run.record(decoded.consumed);
            if !codecs.emacs_mule && !decode_translation.is_empty() {
                decoded.bytes =
                    decode_translation.translate_for_decode(&decoded.bytes, ctx.symbol_mode())?;
                let new_chars = neovm_value::emacs_char::chars_in_multibyte(&decoded.bytes);
                for prop_run in &mut decoded.runs {
                    prop_run.start = prop_run.start.min(new_chars);
                    prop_run.end = prop_run.end.min(new_chars);
                }
                decoded
                    .runs
                    .retain(|prop_run| prop_run.start < prop_run.end);
            }
            if run.flushes_last_block() {
                // GNU `decode_coding`'s `CODING_MODE_LAST_BLOCK` arm
                // (src/coding.c:7434-7462): what no decoder could consume
                // is produced as characters, ASCII as itself and anything
                // else as an eight-bit character (with `translation_table = Qnil`).
                if let Some(tail) = mule_tail {
                    let before = decoded.bytes.len();
                    tail.flush_into(&mut decoded.bytes);
                    if let Some(MuleDestination::Written(ref mut written)) = run.mule_destination {
                        written.append(ctx, &decoded.bytes[before..])?;
                    }
                } else {
                    let tail = &bytes[decoded.consumed.bytes()..];
                    flush_last_block_into(&mut decoded.bytes, tail);
                }
            }
            let resolution = decoded_eol.resolve_for_decode(&decoded.bytes, ctx.eol_conversion());
            reported_coding =
                adjusted_coding_name(ctx.coding_systems(), reported_coding, resolution);
            let core = decoded_core_text_for_destination(
                decoded.bytes,
                decoded.runs,
                resolution.eol(),
                dst_multibyte,
                run,
            );
            let production_chars = run.produced_chars();
            if let Some(MuleDestination::Written(written)) = run.mule_destination.as_mut() {
                let value = core.into_value();
                let retained = neovm_value::error::RetainedLispValue::from(value);
                let text = value
                    .as_lisp_string()
                    .expect("decoded text is a string")
                    .clone();
                let produced = match production_chars {
                    Some(chars) => {
                        // This phase only counts emitted characters minus
                        // deleted EOL characters. Only the later post-read
                        // hook may make coding->produced_char negative.
                        debug_assert!(chars >= 0, "production precedes post-read conversion");
                        CharLen::new(chars as usize)
                    }
                    None => CharLen::new(text.schars()),
                };
                written.complete_production(ctx, &text, produced)?;
                if entry != CodingEntry::FileGap {
                    let defer = buffer_post_read_follows(ctx, coding, codecs);
                    written.notify_after_change(ctx, defer)?;
                }
                let produced = written.logical_produced();
                run.record_produced_chars(produced);
                DecodedCoreText::WithProperties(*retained.as_ref())
            } else {
                core
            }
        }
        // Every remaining coding system is one in which each byte is a
        // character (the ISO-8859 charsets, `raw-text`, `binary`), so its
        // decoder cannot stop short and `coding->consumed` is the whole
        // source by construction rather than by default.
        None => {
            run.record(SourceConsumed::all(bytes));
            if decode_translation.is_empty() && codecs.trivial_ascii(bytes, false) {
                let resolution = decoded_eol.resolve_for_decode(bytes, ctx.eol_conversion());
                reported_coding =
                    adjusted_coding_name(ctx.coding_systems(), reported_coding, resolution);
                // Pure ASCII contains no CR (checked by trivial_ascii_nocopy), so
                // EOL resolution never transforms bytes and char count == byte len.
                // On non-Unix EOL rebuilds, construct a fresh LispString without
                // copying source text-property intervals (matching GNU's
                // `decode_coding_object` / `decode_eol` rebuild).
                if let Some(orig) = nocopy_source {
                    if matches!(
                        resolution.eol(),
                        crate::emacs_core::coding::ResolvedEol::Unix
                    ) {
                        DecodedCoreText::Original(orig)
                    } else {
                        let orig_str = orig
                            .as_lisp_string()
                            .expect("string argument validated above");
                        let raw = orig_str.as_bytes().to_vec();
                        DecodedCoreText::Owned(if orig_str.is_multibyte() {
                            neovm_value::heap_types::LispString::from_emacs_bytes(raw)
                        } else {
                            neovm_value::heap_types::LispString::from_unibyte(raw)
                        })
                    }
                } else {
                    let ascii_str = std::str::from_utf8(bytes)
                        .expect("coding_string_trivial_ascii_nocopy guarantees ASCII");
                    let runs = codecs.fallback.property_runs(ascii_str);
                    if dst_multibyte && runs.is_empty() {
                        DecodedCoreText::Owned(
                            neovm_value::heap_types::LispString::from_emacs_bytes_with_chars(
                                bytes.to_vec(),
                                bytes.len(),
                            ),
                        )
                    } else {
                        decoded_core_text_for_destination(
                            bytes.to_vec(),
                            runs,
                            resolution.eol(),
                            dst_multibyte,
                            run,
                        )
                    }
                }
            } else if matches!(codecs.fallback, NativeFallback::RawText) {
                let resolution = decoded_eol.resolve_for_decode(bytes, ctx.eol_conversion());
                reported_coding =
                    adjusted_coding_name(ctx.coding_systems(), reported_coding, resolution);
                let mut converted = bytes.to_vec();
                decode_eol_bytes_in_place(&mut converted, resolution.eol());
                DecodedCoreText::Owned(neovm_value::heap_types::LispString::from_unibyte(converted))
            } else {
                let decoded = codecs.fallback.decode(bytes);
                let unannotated_trailing_cr = dos_eol == DosEolLookahead::Required
                    && has_unconsumed_trailing_cr_under_dos(bytes);
                let annotated_slice = if unannotated_trailing_cr {
                    decoded.strip_suffix('\r').unwrap_or(&decoded)
                } else {
                    &decoded
                };
                let mut runs = codecs.fallback.property_runs(annotated_slice);
                let mut decoded_bytes = decoded.into_bytes();
                if !decode_translation.is_empty() {
                    decoded_bytes = decode_translation
                        .translate_for_decode(&decoded_bytes, ctx.symbol_mode())?;
                    let new_chars = neovm_value::emacs_char::chars_in_multibyte(&decoded_bytes);
                    for prop_run in &mut runs {
                        prop_run.start = prop_run.start.min(new_chars);
                        prop_run.end = prop_run.end.min(new_chars);
                    }
                    runs.retain(|prop_run| prop_run.start < prop_run.end);
                }
                let resolution =
                    decoded_eol.resolve_for_decode(&decoded_bytes, ctx.eol_conversion());
                reported_coding =
                    adjusted_coding_name(ctx.coding_systems(), reported_coding, resolution);
                decoded_core_text_for_destination(
                    decoded_bytes,
                    runs,
                    resolution.eol(),
                    dst_multibyte,
                    run,
                )
            }
        }
    };

    Ok((text, reported_coding))
}

/// `if (eol_seen != EOL_SEEN_NONE)` (src/coding.c:6805), which is why
/// `(decode-coding-string "abc" 'undecided)` still reports plain `undecided'.
fn builtin_coding_string_in_context<H: TextHost>(
    ctx: &mut H,
    args: &[Value],
    direction: CodingDirection,
    encoding_boundary: EncodingBoundary,
    entry: CodingEntry,
    run: &mut CodingRun<'_>,
) -> EvalResult {
    let roots = ctx.save_specpdl_roots();
    for &value in args {
        ctx.push_specpdl_root(value);
    }
    let result =
        builtin_coding_string_in_context_body(ctx, args, direction, encoding_boundary, entry, run);
    ctx.restore_specpdl_roots(roots);
    result
}

fn builtin_coding_string_in_context_body<H: TextHost>(
    ctx: &mut H,
    args: &[Value],
    direction: CodingDirection,
    encoding_boundary: EncodingBoundary,
    entry: CodingEntry,
    run: &mut CodingRun<'_>,
) -> EvalResult {
    let name = direction.string_function_name();
    let encode = direction.is_encode();
    expect_min_args(name, args, 2)?;
    if args.len() > 4 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![Value::symbol(name), Value::fixnum(args.len() as i64)],
        ));
    }
    let mut args_buf = [Value::NIL; 4];
    let argc = args.len();
    args_buf[..argc].copy_from_slice(args);
    let args = &mut args_buf[..argc];
    let _ = args[0].as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;
    // GNU CHECK_CODING_SYSTEM/setup_coding_system precedes Lisp conversion
    // callbacks (coding.c:9601-9605); the selected coding remains valid even
    // if a callback later changes symbols-with-pos-enabled.
    let coding_symbol_mode = ctx.symbol_mode();
    let requested_coding = args[1];
    let dst_is_nil = args.get(3).is_none_or(|value| value.is_nil());
    // GNU `code_convert_string` (src/coding.c:9588-9597): when CODING-SYSTEM is
    // nil and BUFFER is nil, return STRING (if NOCOPY) or a copy preserving its
    // multibyteness and text properties. When BUFFER is non-nil (`t` or a
    // buffer), rewrite CODING-SYSTEM to `no-conversion` and convert normally.
    if entry.has_identity_fast_path() && requested_coding.is_nil() && dst_is_nil {
        run.record(SourceConsumed::all(&lisp_string_coding_source_bytes(
            args[0].as_lisp_string().expect("string validated above"),
        )));
        if entry.reports_coding_result() {
            ctx.set_variable_by_name("last-coding-system-used", Value::symbol("no-conversion"));
        }
        return if coding_string_nocopy(&args) {
            Ok(args[0])
        } else {
            copy_lisp_string_value(args[0])
        };
    }
    if requested_coding.is_nil() {
        args[1] = Value::symbol("no-conversion");
    }
    let mut coding = context_coding_name(ctx, args[1])?;
    // `last-coding-system-used' reports the name the caller passed, not the
    // system the codec resolved to, so keep it before any rewriting below.
    let mut reported_coding = coding;
    let mut effective_decoder = run
        .state
        .as_deref()
        .map_or(EffectiveDecoder::Configured, |state| {
            state.effective_decoder
        });
    let destination = coding_string_destination(args.get(3).copied(), coding_symbol_mode)?;
    if !encode && let Some(buffer) = destination {
        run.mule_destination = Some(MuleDestination::Requested(
            mule_destination::Request::Insert(buffer),
        ));
    }
    // GNU `code_convert_string`'s identity fast path (src/coding.c:9609-9628).
    // It runs BEFORE detection and before any conversion, and only for a `Qt`
    // destination -- which is why a BUFFER destination reports the resolved
    // coding system where a returned string reports the argument's.  It also
    // decides the result's multibyteness: `make_multibyte_string` on decode,
    // `make_unibyte_string` on encode (src/coding.c:9625-9627).
    if entry.has_identity_fast_path()
        && destination.is_none()
        && coding_ascii_identity_fast_path(ctx, coding, &args, encode, ctx.eol_conversion())
    {
        // Nothing was decoded, so nothing was left over: `code_convert_string`
        // returns the argument's own bytes (src/coding.c:9609-9628).
        run.record(SourceConsumed::all(&lisp_string_coding_source_bytes(
            args[0].as_lisp_string().expect("string validated above"),
        )));
        if entry.reports_coding_result() {
            ctx.set_variable_by_name(
                "last-coding-system-used",
                if requested_coding.is_nil() {
                    Value::symbol("no-conversion")
                } else {
                    requested_coding
                },
            );
        }
        if coding_string_nocopy(&args) {
            return Ok(args[0]);
        }
        let bytes = lisp_string_coding_source_bytes(
            args[0].as_lisp_string().expect("string validated above"),
        )
        .into_owned();
        return Ok(Value::heap_string(if encode {
            neovm_value::heap_types::LispString::from_unibyte(bytes)
        } else {
            neovm_value::heap_types::LispString::from_emacs_bytes(bytes)
        }));
    }
    // `undecided` / `prefer-utf-8` decode by detecting the byte pattern and
    // decoding as the resolved concrete coding system (GNU detect_coding).
    if !encode {
        let source = ctx.lisp_string(args[0]).expect("validated source string");
        let det_storage;
        let source_bytes;
        let bytes: &[u8] = if lisp_string_has_literal_multibyte_chars(source) {
            det_storage = multibyte_detection_bytes(&split_multibyte_decode_segments(source));
            &det_storage
        } else {
            source_bytes = lisp_string_coding_source_bytes(source);
            &source_bytes
        };
        if apply_entry_detection(
            ctx,
            entry,
            bytes,
            &mut coding,
            &mut reported_coding,
            &mut effective_decoder,
        ) {
            args[1] = Value::from_sym_id(coding.symbol());
        }
    }
    // Charset-type coding systems (cp437, koi8-r, chinese-gbk, …) encode and
    // decode each character through their charset list, and EUC-profile
    // ISO-2022 coding systems (euc-jp/kr/…) through their G0-G3 designations;
    // the legacy family-based paths leave them empty / undecoded.  Other
    // families keep their existing handling.
    context_coding_name(ctx, Value::from_sym_id(coding.symbol()))?;
    let mut codecs = ResolvedCodecs::resolve(ctx, coding, encode, effective_decoder);
    ctx.push_specpdl_root(Value::from_sym_id(coding.symbol()));
    codecs.push_roots(ctx);
    // GNU runs a coding system's :pre-write-conversion before encoding and its
    // :post-read-conversion after decoding (src/coding.c encode_coding_object /
    // decode_coding_object).  Only the built-in `utf-7` and `chinese-hz` hooks
    // are reimplemented in Rust; if a caller replaces them via
    // `coding-system-put`, drop the Rust emulation so the base `:coding-type`
    // codec (`utf-8`) runs with the caller's hook instead.
    let active_hook = coding_conversion_hook(ctx, coding, encode)
        .filter(|(hook, _)| !codec_subsumes_conversion_hook(&codecs, *hook, encode));
    if let Some((hook, _)) = active_hook {
        ctx.push_specpdl_root(Value::from_sym_id(hook));
    }
    if active_hook.is_some() {
        codecs.utf7 = None;
        codecs.hz = None;
    }
    if encode
        && entry == CodingEntry::ProcessSend(ProcessPreWriteStage::Pending)
        && let Some((hook, _)) = active_hook.as_ref()
        && let EncodingBoundary::ProcessChunk { process } = encoding_boundary
    {
        let transformed =
            run_pre_write_conversion(ctx, *hook, args[0], PreWriteFailurePolicy::IgnoreSignals)?;
        // A hook can send recursively or replace this descriptor's coding.
        // Reacquire both its coding and its continuation after the callback.
        let latest = ctx.process_encoding_coding(process)?;
        args[0] = transformed;
        args[1] = Value::symbol(latest.symbol());
        let roots = ctx.save_specpdl_roots();
        ctx.push_specpdl_root(transformed);
        let result = builtin_coding_string_in_context(
            ctx,
            args,
            direction,
            encoding_boundary,
            CodingEntry::ProcessSend(ProcessPreWriteStage::Prepared),
            run,
        );
        ctx.restore_specpdl_roots(roots);
        return result;
    }
    // GNU `decode_coding_object` (`src/coding.c:8137, 8155-8156`): for a buffer
    // destination, `dst_multibyte` comes from the buffer; for a string return
    // (`Qt`), `dst_multibyte = !CODING_FOR_UNIBYTE(coding)` (`raw-text`,
    // `no-conversion`, or any `:for-unibyte t` coding uses a unibyte temp buf).
    let hook_dst_multibyte = match destination {
        Some(buffer_id) => ctx
            .buffers()
            .get(buffer_id)
            .map(|buf| buf.get_multibyte())
            .unwrap_or(true),
        None if matches!(entry, CodingEntry::CodeConvertRegion | CodingEntry::FileGap) => {
            run.dst_multibyte
        }
        None => !codecs.for_unibyte,
    };
    // All codecs share the same hook orchestration. The selected attrs supply
    // the codec parameters directly; a coding-type symbol never selects a
    // different public coding-system binding for the hook's body.
    let dedicated_hook = if entry != CodingEntry::ProcessSend(ProcessPreWriteStage::Prepared) {
        active_hook.map(|(hook, _)| hook)
    } else {
        None
    };
    let dedicated_pre_write_roots = if encode && let Some(hook) = dedicated_hook {
        let transformed =
            run_pre_write_conversion(ctx, hook, args[0], PreWriteFailurePolicy::Propagate)?;
        if transformed.as_lisp_string().is_none() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), transformed],
            ));
        }
        let roots = ctx.save_specpdl_roots();
        ctx.push_specpdl_root(transformed);
        args[0] = transformed;
        if let Some(nocopy) = args.get_mut(2) {
            *nocopy = Value::NIL;
        }
        Some(roots)
    } else {
        None
    };
    // The single EOL pass for the codec chain below, mirroring GNU
    // A bypass descriptor never enters GNU's encoding engine. Eligibility is
    // captured at setup and includes hooks and codec requirements, not just EOL.
    let encode_eol_conversion = if let EncodingBoundary::ProcessChunk { process } =
        encoding_boundary
        && ctx.process_encoding_bypasses(process)
    {
        crate::emacs_core::coding::EolConversion::Inhibited
    } else {
        ctx.eol_conversion()
    };
    // `consume_chars` (src/coding.c:7607, eol block at :7683, translation at
    // :7695): the newline is expanded ONCE (with DOS's `\r` untranslated and
    // Mac's `\n -> \r` translated) and `:encode-translation-table` /
    // `standard-translation-table-for-encode` runs into the source every codec
    // then reads.
    let mut preferred_charsets = crate::emacs_core::coding::PreferredCharsetRuns::default();
    if encode {
        // GNU `setup_coding_system` (`src/coding.c:5750-5751`) enables
        // `CODING_ANNOTATE_CHARSET_MASK` only for ISO-2022 coding systems with
        // `CODING_ISO_FLAG_DESIGNATION`. Extract `charset` text-property runs
        // before EOL expansion or translation replaces `args[0]`.
        if codecs.full_iso.as_ref().is_some_and(|(spec, _)| {
            spec.flags
                .contains(crate::emacs_core::coding::IsoFlag::Designation)
        }) && let Some(source) = args[0].as_lisp_string()
        {
            preferred_charsets = crate::emacs_core::coding::PreferredCharsetRuns::from_source(
                source,
                ctx.symbol_mode(),
            );
        }
        // GNU maps a hidden newline first, so the end-of-line conversion
        // below sees a newline (src/coding.c:7681). This is 1-to-1 per
        // character, so `preferred_charsets` indices remain unchanged.
        if encoding_boundary == EncodingBoundary::FileRegion(CarriageReturn::HiddenNewline)
            && let Some(shown) = args[0].as_lisp_string().and_then(show_hidden_newlines)
        {
            args[0] = Value::heap_string(shown);
        }
        let coding_type = Some(resolve_sym(codecs.coding_type));
        let skips_encode_translation = codecs.custom_raw_text
            || matches!(codecs.fallback, NativeFallback::RawText)
            || matches!(coding_type, Some("raw-text" | "undecided"));
        let encode_translation = if skips_encode_translation {
            crate::emacs_core::coding::ResolvedTranslationTables::empty()
        } else {
            crate::emacs_core::coding::ResolvedTranslationTables::resolve_registered(
                ctx, coding, true,
            )
        };
        let source = args[0]
            .as_lisp_string()
            .expect("string argument validated above");
        if !encode_translation.is_empty() {
            let resolved_eol =
                runtime_coding_eol(ctx.coding_systems(), coding).for_encode(encode_eol_conversion);
            let (translated, remapped_preferred) = encode_translation.translate_for_encode(
                source,
                resolved_eol,
                ctx.symbol_mode(),
                (!preferred_charsets.is_empty()).then_some(&preferred_charsets),
            );
            preferred_charsets = remapped_preferred;
            args[0] = Value::heap_string(translated);
            if let Some(nocopy) = args.get_mut(2) {
                *nocopy = Value::NIL;
            }
        } else {
            let resolved_eol = codecs.eol.for_encode(encode_eol_conversion);
            if let Some(expanded) = expand_source_eol_policy(source, resolved_eol) {
                if !preferred_charsets.is_empty()
                    && matches!(resolved_eol, crate::emacs_core::coding::ResolvedEol::Dos)
                {
                    preferred_charsets = preferred_charsets.remap_dos_eol(source);
                }
                args[0] = Value::heap_string(expanded);
                // The fall-through arm re-reads `args[1]`, so the name has to be
                // spent there too or `encode_lisp_string` would expand a second
                // time and emit CR CR LF.
                args[1] = Value::from_sym_id(coding.symbol());
                // NOCOPY promises the caller's own string object back.  A source
                // that needed EOL expansion is a fresh object already, so the
                // promise no longer applies and the identity fast path downstream
                // must not fire on the expanded bytes.
                if let Some(nocopy) = args.get_mut(2) {
                    *nocopy = Value::NIL;
                }
            }
        }
    }
    ctx.push_specpdl_root(args[0]);
    // A completed FileGap output value must stay rooted after its live
    // destination is published and arbitrary post-read callbacks can collect.
    let mut _file_output_root = None;
    let result_res: EvalResult = (|| {
        if encode {
            let default_char = codecs.default_char;
            let source_string = || {
                args[0]
                    .as_lisp_string()
                    .expect("string argument validated above")
            };
            if codecs.emacs_mule {
                let bytes = encode_via_emacs_mule(source_string(), default_char);
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else if codecs.no_conv_multibyte || codecs.custom_utf8_plain {
                let bytes = encode_utf8_plain(source_string());
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else if codecs.custom_raw_text {
                let bytes = lisp_string_coding_source_bytes(source_string()).into_owned();
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else if let Some((endian, bom)) = codecs.custom_utf16 {
                let bytes = encode_utf16_lisp_string(
                    source_string(),
                    endian,
                    bom != Utf16Bom::Without,
                    default_char.unwrap_or(0x20),
                );
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else if codecs.utf8_signature {
                let source = source_string();
                let mut scratch = CodingEncoderState::default();
                let state = match encoding_boundary {
                    EncodingBoundary::ProcessChunk { process } => {
                        ctx.process_encoder_state(process)?
                    }
                    EncodingBoundary::CompleteText | EncodingBoundary::FileRegion(_) => {
                        &mut scratch
                    }
                };
                let mut bytes = if matches!(state, CodingEncoderState::Utf8SignatureStarted) {
                    Vec::new()
                } else {
                    vec![0xEF, 0xBB, 0xBF]
                };
                *state = CodingEncoderState::Utf8SignatureStarted;
                bytes.extend(encode_utf8_plain(source));
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else if let Some(spec) = codecs.ccl {
                let bytes = encode_via_ccl_eol(
                    source_string(),
                    spec,
                    EolType::Unix,
                    encoding_boundary,
                    ctx.symbol_mode(),
                )?;
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else if let Some((spec, charsets)) = &codecs.full_iso {
                let source = source_string();
                let mut scratch = CodingEncoderState::default();
                // No process borrow spans Lisp callbacks. The conversion hooks ran
                // above; only this pure codec borrows the latest continuation.
                let state = match encoding_boundary {
                    EncodingBoundary::ProcessChunk { process } => {
                        ctx.process_encoder_state(process)?
                    }
                    EncodingBoundary::CompleteText | EncodingBoundary::FileRegion(_) => {
                        &mut scratch
                    }
                };
                let bytes = encode_via_iso2022_with_default(
                    source,
                    spec,
                    charsets,
                    encoding_boundary,
                    state,
                    default_char,
                    &preferred_charsets,
                );
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else if let Some((spec, charsets)) = &codecs.euc {
                let bytes = encode_via_euc(source_string(), spec, charsets, default_char);
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else if let Some(charsets) = &codecs.sjis {
                let bytes = encode_via_sjis(source_string(), charsets, default_char);
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else if let Some(codec) = &codecs.charset {
                let bytes = codec.encode(source_string(), default_char, codecs.ascii_compatible);
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(bytes),
                ))
            } else {
                Ok(Value::heap_string(
                    neovm_value::heap_types::LispString::from_unibyte(
                        codecs.fallback.encode(source_string(), default_char),
                    ),
                ))
            }
        } else {
            let source_lisp_str = args[0]
                .as_lisp_string()
                .expect("string argument validated above");
            // GNU `code_convert_string` (src/coding.c:9610) gates NOCOPY strictly
            // on `EQ (dst_object, Qt)` (string return); buffer destinations always
            // decode fresh text without copying source string text properties.
            let nocopy_source =
                (dedicated_hook.is_none() && destination.is_none() && coding_string_nocopy(&args))
                    .then_some(args[0]);
            // When `dedicated_hook` is about to run, keep `decoded_value`
            // multibyte so `run_post_read_conversion` sees true `decoded_chars`
            // for GNU `LEN = coding->produced_char` and performs its own
            // unibyte conversion via `coding_result_for_buffer_multibyte`.
            let core_dst_multibyte = if dedicated_hook.is_some() {
                true
            } else {
                destination
                    .and_then(|buffer_id| {
                        ctx.buffers().get(buffer_id).map(|buf| buf.get_multibyte())
                    })
                    .unwrap_or_else(|| {
                        if matches!(entry, CodingEntry::CodeConvertRegion | CodingEntry::FileGap) {
                            run.dst_multibyte
                        } else {
                            !codecs.for_unibyte
                        }
                    })
            };
            let (decoded, updated_reported) = if codecs.emacs_mule {
                // GNU sizes its work area from the selected source's
                // original physical extent. Byte8 collapse and literal
                // segment assembly would discard that information.
                let source = if source_lisp_str.is_multibyte() {
                    emacs_mule::Source::InternalMultibyte(source_lisp_str.as_bytes())
                } else {
                    emacs_mule::Source::ExternalBytes(source_lisp_str.as_bytes())
                };
                decode_non_hook_bytes_core(
                    ctx,
                    DecodeInput::EmacsMule {
                        source,
                        object: args[0],
                    },
                    coding,
                    reported_coding,
                    effective_decoder,
                    &codecs,
                    entry,
                    core_dst_multibyte,
                    run,
                    nocopy_source,
                )?
            } else if lisp_string_has_literal_multibyte_chars(source_lisp_str) {
                let skips_decode_translation = effective_decoder
                    == EffectiveDecoder::RetainedUndecided
                    || codecs.custom_raw_text
                    || matches!(codecs.fallback, NativeFallback::RawText)
                    || Some(resolve_sym(codecs.coding_type)) == Some("raw-text");
                let decode_translation = if skips_decode_translation {
                    crate::emacs_core::coding::ResolvedTranslationTables::empty()
                } else {
                    crate::emacs_core::coding::ResolvedTranslationTables::resolve_registered(
                        ctx, coding, false,
                    )
                };
                decode_multibyte_literal_source_core(
                    ctx,
                    source_lisp_str,
                    coding,
                    reported_coding,
                    effective_decoder,
                    &codecs,
                    &decode_translation,
                    core_dst_multibyte,
                    run,
                )?
            } else {
                let source_bytes = lisp_string_coding_source_bytes(source_lisp_str);
                decode_non_hook_bytes_core(
                    ctx,
                    DecodeInput::Raw(&source_bytes),
                    coding,
                    reported_coding,
                    effective_decoder,
                    &codecs,
                    entry,
                    core_dst_multibyte,
                    run,
                    nocopy_source,
                )?
            };
            reported_coding = updated_reported;
            let decoded_value = decoded.into_value();
            if !encode && destination.is_some() && matches!(entry, CodingEntry::CodeConvertString) {
                run.defer_post_read = true;
            }
            if let Some(hook) = dedicated_hook {
                if entry == CodingEntry::FileGap
                    && let Some(MuleDestination::Requested(mule_destination::Request::FileGap {
                        buffer,
                    })) = run.mule_destination.as_ref()
                {
                    let buffer = *buffer;
                    let retained = neovm_value::error::RetainedLispValue::from(decoded_value);
                    let text = retained
                        .as_ref()
                        .as_lisp_string()
                        .expect("decoded text is a string")
                        .clone();
                    let produced = run.produced_chars().unwrap_or(text.schars() as i64);
                    _file_output_root = Some(retained);
                    let written = mule_destination::Written::from_completed_file_text(
                        ctx, buffer, coding, &text, produced,
                    )?;
                    run.mule_destination = Some(MuleDestination::Written(Box::new(written)));
                }
                if let Some(MuleDestination::Written(written)) = run.mule_destination.as_mut() {
                    let produced = run.produced_chars.unwrap_or_else(|| {
                        decoded_value
                            .as_lisp_string()
                            .expect("decoded string")
                            .schars() as i64
                    });
                    let produced = written.post_read_conversion(ctx, hook, produced)?;
                    run.record_produced_chars(produced);
                    Ok(decoded_value)
                } else if run.defer_post_read {
                    // The coding-object owner runs this hook in the destination
                    // after after-change (coding.c:8178). The temp-buffer form
                    // would run it too early and in the wrong buffer.
                    run.deferred_post_read = Some(hook);
                    Ok(decoded_value)
                } else {
                    let (converted, produced_chars) =
                        run_post_read_conversion(ctx, hook, decoded_value, hook_dst_multibyte)?;
                    run.record_produced_chars(produced_chars);
                    Ok(converted)
                }
            } else {
                Ok(decoded_value)
            }
        }
    })();
    if let Some(roots) = dedicated_pre_write_roots {
        ctx.restore_specpdl_roots(roots);
    }
    let result = result_res?;
    if result.as_lisp_string().is_none() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), result],
        ));
    }
    let Some(buffer_id) = destination else {
        if entry.reports_coding_result() {
            if entry == CodingEntry::CodeConvertRegion {
                // The region door publishes after its own hooks (coding.c:9496).
                // Writing here would make those hooks see this name, and a
                // pre-write's `setq` of the same variable would be overwritten
                // before the insertion's after-change.
                run.region_result = Some(reported_coding.symbol());
            } else {
                // No buffer hooks run on the string-return path. GNU still
                // publishes last-coding-system-used after the conversion
                // (coding.c:9643).
                ctx.set_variable_by_name(
                    "last-coding-system-used",
                    Value::from_sym_id(reported_coding.symbol()),
                );
            }
        }
        return Ok(result);
    };
    // Read the character count before any hook runs. `result` is the Lisp
    // object; keep it rooted for the insert below instead of cloning it into a
    // Rust-owned `LispString`, whose interval plists a `garbage-collect` in a
    // change hook could collect.
    let fallback_chars = result
        .as_lisp_string()
        .expect("string validated above")
        .schars();
    if let Some(MuleDestination::Written(written)) = run.mule_destination.take() {
        written.finish(ctx, false)?;
        if entry.reports_coding_result() {
            ctx.set_variable_by_name(
                "last-coding-system-used",
                Value::from_sym_id(reported_coding.symbol()),
            );
        }
        return Ok(Value::fixnum(
            run.produced_chars().unwrap_or(fallback_chars as i64),
        ));
    }
    if ctx.buffers().get(buffer_id).is_none() {
        return Err(signal(
            "error",
            vec![Value::string("Selecting deleted buffer")],
        ));
    }
    let result_root = neovm_value::error::RetainedLispValue::from(result);
    let deferred_post_read = run.deferred_post_read.take();
    let produced = std::cell::Cell::new(run.produced_chars().unwrap_or(fallback_chars as i64));
    insert_coding_result(ctx, buffer_id, result, direction.gap_role(), |ctx, at| {
        if let Some(hook) = deferred_post_read {
            // coding.c:8190 sets the current buffer's point to the insertion
            // origin before the hook, including when after-change selected
            // another buffer (`TEMP_SET_PT_BOTH (dst_pos, dst_pos_byte)`).
            if let Some(current) = ctx.buffers().current_buffer_id() {
                let _ = ctx.buffers_view_mut().set_buffer_point_anchor(current, at);
            }
            produced.set(run_post_read_in_current_buffer(ctx, hook, produced.get())?);
        }
        Ok(())
    })?;
    // Hooks and a read-only barf must observe the previous value
    // (coding.c:9643-9644). Publish only after the insertion returns.
    if entry.reports_coding_result() {
        ctx.set_variable_by_name(
            "last-coding-system-used",
            Value::from_sym_id(reported_coding.symbol()),
        );
    }
    let produced_chars = produced.get();
    drop(result_root);
    Ok(Value::fixnum(produced_chars))
}

#[doc(hidden)]
pub fn builtin_encode_coding_string_in_context<H: TextHost>(
    ctx: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_coding_string_in_context(
        ctx,
        args,
        CodingDirection::Encode,
        EncodingBoundary::CompleteText,
        CodingEntry::CodeConvertString,
        &mut CodingRun::complete_source(),
    )
}

/// GNU `code_convert_string_norecord (STRING, Vlocale_coding_system, 0)`
/// (`src/coding.c:9656`): the decode a system message goes through where it
/// reaches Lisp, for example the `%Z` zone abbreviation that
/// `format_time_string` takes from `strftime` (`src/timefns.c:1411`).  The
/// destination is a string and `last-coding-system-used` is not written.  A
/// nil `locale-coding-system` is `no-conversion` (`src/coding.c:9586-9593`),
/// so ASCII stays multibyte through the identity fast path and a byte above
/// 127 stays a unibyte byte.
#[doc(hidden)]
pub fn decode_system_message_in_context<H: TextHost>(ctx: &mut H, bytes: &[u8]) -> EvalResult {
    let coding = ctx.visible_variable_value_or_nil(intern("locale-coding-system"));
    let coding = if coding.is_nil() {
        Value::symbol("no-conversion")
    } else {
        coding
    };
    decode_foreign_text_in_context(ctx, bytes, coding)
}

/// GNU `code_convert_string_norecord (STRING, Qutf_8, false)`
/// (`src/coding.c`): the decode of UTF-8 text that a library hands to Lisp,
/// for example a text column of a database (`row_to_value`, `src/sqlite.c`).
/// Bytes that are not UTF-8 become raw bytes, and `utf-8` detects the ends of
/// the lines, so text that ends its lines with CRLF gets newlines.
#[doc(hidden)]
pub fn decode_utf8_text_in_context<H: TextHost>(ctx: &mut H, bytes: &[u8]) -> EvalResult {
    decode_foreign_text_in_context(ctx, bytes, Value::symbol("utf-8"))
}

fn decode_foreign_text_in_context<H: TextHost>(
    ctx: &mut H,
    bytes: &[u8],
    coding: Value,
) -> EvalResult {
    let source = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(
        bytes.to_vec(),
    ));
    builtin_coding_string_in_context(
        ctx,
        &[source, coding],
        CodingDirection::Decode,
        EncodingBoundary::CompleteText,
        CodingEntry::CodeConvertStringNoRecord,
        &mut CodingRun::complete_source(),
    )
}

/// The coding system GNU's `encode_file_name_1` and `decode_file_name` use
/// in a specific buffer, or nil when names pass through unchanged
/// (`src/coding.c:10410-10470`).
#[doc(hidden)]
pub fn file_name_coding_system_for_buffer<H: TextHost>(
    ctx: &H,
    buffer_id: Option<neovm_edit::buffer::BufferId>,
) -> Value {
    std::cfg_select! {
        windows => {
            let _ = buffer_id;
            if ctx.coding_systems().is_known_or_derived("utf-8") {
                Value::symbol("utf-8")
            } else {
                Value::NIL
            }
        }
        _ => {
            use neovm_edit::emacs_core::edit_host::EditVariableRead;
            let vars = ctx.variables();
            let buf = buffer_id
                .and_then(|id| ctx.buffers().get(id))
                .or_else(|| ctx.buffers().current_buffer());
            let explicit = vars
                .value_in_buffer(buf, intern("file-name-coding-system"))
                .unwrap_or(Value::NIL);
            if explicit.is_nil() {
                vars.value_in_buffer(buf, intern("default-file-name-coding-system"))
                    .unwrap_or(Value::NIL)
            } else {
                explicit
            }
        }
    }
}

/// The coding system GNU's `encode_file_name_1` and `decode_file_name` use,
/// or nil when names pass through unchanged (coding.c:10410-10470).
#[doc(hidden)]
pub fn file_name_coding_system<H: TextHost>(ctx: &H) -> Value {
    file_name_coding_system_for_buffer(ctx, None)
}

/// Pure, GC-free snapshot of `ResolvedCodecs` for hook-free `ENCODE_FILE`
/// (used during read-only layout walks).
#[derive(Clone, Debug, PartialEq, Eq)]
struct PureFileNameCodec {
    utf7: Option<bool>,
    hz: Option<SymId>,
    emacs_mule: bool,
    no_conv_multibyte: bool,
    utf8_signature: bool,
    custom_utf8_plain: bool,
    custom_utf16: Option<(Utf16Endian, Utf16Bom)>,
    custom_raw_text: bool,
    full_iso: Option<(crate::emacs_core::coding::Iso2022Spec, Vec<SymId>)>,
    euc: Option<(crate::emacs_core::coding::Iso2022Spec, Vec<SymId>)>,
    sjis: Option<Vec<SymId>>,
    charset: Option<CharsetCodec>,
    fallback: NativeFallback,
    ascii_compatible: bool,
    default_char: Option<u32>,
    eol: EolType,
    eol_conversion: crate::emacs_core::coding::EolConversion,
}

impl PureFileNameCodec {
    fn from_resolved(
        codecs: ResolvedCodecs,
        eol_conversion: crate::emacs_core::coding::EolConversion,
    ) -> Self {
        Self {
            utf7: codecs.utf7,
            hz: codecs.hz,
            emacs_mule: codecs.emacs_mule,
            no_conv_multibyte: codecs.no_conv_multibyte,
            utf8_signature: codecs.utf8_signature,
            custom_utf8_plain: codecs.custom_utf8_plain,
            custom_utf16: codecs.custom_utf16,
            custom_raw_text: codecs.custom_raw_text,
            full_iso: codecs.full_iso,
            euc: codecs.euc,
            sjis: codecs.sjis,
            charset: codecs.charset,
            fallback: codecs.fallback,
            ascii_compatible: codecs.ascii_compatible,
            default_char: codecs.default_char,
            eol: codecs.eol,
            eol_conversion,
        }
    }

    fn encode_bytes(&self, source: &neovm_value::heap_types::LispString) -> Vec<u8> {
        let resolved_eol = self.eol.for_encode(self.eol_conversion);
        let mut preferred_charsets = if self.full_iso.as_ref().is_some_and(|(spec, _)| {
            spec.flags
                .contains(crate::emacs_core::coding::IsoFlag::Designation)
        }) {
            crate::emacs_core::coding::PreferredCharsetRuns::from_source(
                source,
                neovm_value::tagged::SymbolMode::Bare,
            )
        } else {
            crate::emacs_core::coding::PreferredCharsetRuns::default()
        };
        let expanded = expand_source_eol_policy(source, resolved_eol);
        if expanded.is_some()
            && !preferred_charsets.is_empty()
            && matches!(resolved_eol, crate::emacs_core::coding::ResolvedEol::Dos)
        {
            preferred_charsets = preferred_charsets.remap_dos_eol(source);
        }
        let source = expanded.as_ref().unwrap_or(source);
        let default_char = self.default_char;
        if let Some(imap) = self.utf7 {
            encode_via_utf7(source, imap)
        } else if let Some(gb2312) = self.hz {
            encode_via_hz(source, gb2312, default_char)
        } else if self.emacs_mule {
            encode_via_emacs_mule(source, default_char)
        } else if self.no_conv_multibyte || self.custom_utf8_plain {
            encode_utf8_plain(source)
        } else if self.custom_raw_text {
            lisp_string_coding_source_bytes(source).into_owned()
        } else if let Some((endian, bom)) = self.custom_utf16 {
            encode_utf16_lisp_string(
                source,
                endian,
                bom != Utf16Bom::Without,
                default_char.unwrap_or(0x20),
            )
        } else if self.utf8_signature {
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend(encode_utf8_plain(source));
            bytes
        } else if let Some((spec, charsets)) = &self.full_iso {
            let mut scratch = CodingEncoderState::default();
            encode_via_iso2022_with_default(
                source,
                spec,
                charsets,
                EncodingBoundary::CompleteText,
                &mut scratch,
                default_char,
                &preferred_charsets,
            )
        } else if let Some((spec, charsets)) = &self.euc {
            encode_via_euc(source, spec, charsets, default_char)
        } else if let Some(charsets) = &self.sjis {
            encode_via_sjis(source, charsets, default_char)
        } else if let Some(codec) = &self.charset {
            codec.encode(source, default_char, self.ascii_compatible)
        } else {
            self.fallback.encode(source, default_char)
        }
    }
}

/// Read-only snapshot of a buffer's active `file-name-coding-system` codec,
/// mirroring GNU `ENCODE_FILE` (`encode_file_name_in_context`) across every
/// pure codec (`utf-8`, `iso-8859-1`, `japanese-shift-jis`, `euc-jp`,
/// `iso-2022`, `chinese-gbk`, `big5`, `utf-16`, `charset`, `raw-text`,
/// `emacs-mule`, `utf-7`, `chinese-hz`, etc.) without mutating evaluator state.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileNameCodecSnapshot {
    codec: Option<PureFileNameCodec>,
}

impl FileNameCodecSnapshot {
    /// Identity snapshot (raw bytes pass through; NUL bytes are still rejected).
    #[must_use]
    pub const fn identity() -> Self {
        Self { codec: None }
    }

    /// Capture the active `file-name-coding-system` codec visible in `buffer_id`
    /// (or the current buffer when `None`).
    #[must_use]
    pub fn capture_for_buffer<H: TextHost>(
        ctx: &H,
        buffer_id: Option<neovm_edit::buffer::BufferId>,
    ) -> Self {
        let coding_val = file_name_coding_system_for_buffer(ctx, buffer_id);
        if coding_val.is_nil() {
            return Self::identity();
        }
        let Ok(coding) = context_coding_name(ctx, coding_val) else {
            return Self::identity();
        };
        let resolved = ResolvedCodecs::resolve(ctx, coding, true, EffectiveDecoder::Configured);
        Self {
            codec: Some(PureFileNameCodec::from_resolved(
                resolved,
                ctx.eol_conversion(),
            )),
        }
    }

    /// Encode `filename` according to GNU `ENCODE_FILE` rules: unibyte strings
    /// pass through unchanged, multibyte strings use the captured codec, and
    /// any NUL byte is rejected (`None`).
    #[must_use]
    pub fn encode_file_name(
        &self,
        filename: &neovm_value::heap_types::LispString,
    ) -> Option<Vec<u8>> {
        let bytes = if !filename.is_multibyte() {
            filename.as_bytes().to_vec()
        } else if let Some(codec) = &self.codec {
            codec.encode_bytes(filename)
        } else {
            filename.as_bytes().to_vec()
        };
        if bytes.contains(&0) {
            return None;
        }
        Some(bytes)
    }
}

/// GNU DECODE_FILE: the Lisp name of the file the system calls BYTES. It runs
/// the coding system's conversion functions, so it can run Lisp and collect.
/// ASCII names and names nothing converts stay unibyte. Text properties a
/// conversion function adds are dropped, so the result owns no Lisp values and
/// callers can hold it while the next name is decoded.
#[doc(hidden)]
pub fn decode_file_name_in_context<H: TextHost>(
    ctx: &mut H,
    bytes: &[u8],
) -> Result<neovm_value::heap_types::LispString, neovm_value::error::Flow> {
    let source = neovm_value::heap_types::LispString::from_unibyte(bytes.to_vec());
    let coding = file_name_coding_system(ctx);
    if coding.is_nil() {
        return Ok(source);
    }
    let decoded = builtin_coding_string_in_context(
        ctx,
        &[Value::heap_string(source.clone()), coding, Value::T],
        CodingDirection::Decode,
        EncodingBoundary::CompleteText,
        CodingEntry::CodeConvertStringNoRecord,
        &mut CodingRun::complete_source(),
    )?;
    let decoded = decoded
        .as_lisp_string()
        .expect("decoding a string to a string returns a string");
    // `convert_string_nocopy' returns the original object when the text is
    // unchanged, which Lisp observes through `multibyte-string-p'. Equal bytes
    // are not enough: the internal form of "\u{e9}" is its UTF-8 bytes.
    if decoded.schars() == bytes.len() && decoded.as_bytes() == bytes {
        Ok(source)
    } else if decoded.is_multibyte() {
        Ok(neovm_value::heap_types::LispString::from_emacs_bytes(
            decoded.as_bytes().to_vec(),
        ))
    } else {
        Ok(neovm_value::heap_types::LispString::from_unibyte(
            decoded.as_bytes().to_vec(),
        ))
    }
}

/// GNU ENCODE_FILE: retain the filename object when conversion is unnecessary,
/// use the complete runtime coding engine without recording its coding result,
/// and validate NUL only after encoding (coding.c:10454-10490).
#[doc(hidden)]
pub fn encode_file_name_in_context<H: TextHost>(ctx: &mut H, filename: Value) -> EvalResult {
    let multibyte = filename
        .as_lisp_string()
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), filename],
            )
        })?
        .is_multibyte();
    let encoded = if !multibyte {
        filename
    } else {
        let coding = file_name_coding_system(ctx);
        if coding.is_nil() {
            filename
        } else {
            builtin_coding_string_in_context(
                ctx,
                &[filename, coding, Value::T],
                CodingDirection::Encode,
                EncodingBoundary::CompleteText,
                CodingEntry::CodeConvertStringNoRecord,
                &mut CodingRun::complete_source(),
            )?
        }
    };
    let string = encoded.as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), encoded],
        )
    })?;
    if string.as_bytes().contains(&0) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("filenamep"), encoded],
        ));
    }
    Ok(encoded)
}

#[doc(hidden)]
pub fn builtin_decode_coding_string_in_context<H: TextHost>(
    ctx: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_coding_string_in_context(
        ctx,
        args,
        CodingDirection::Decode,
        EncodingBoundary::CompleteText,
        CodingEntry::CodeConvertString,
        &mut CodingRun::complete_source(),
    )
}

/// An externally encoded byte stream together with the concrete coding system
/// that produced it.
#[doc(hidden)]
pub struct EncodedTextBytes {
    pub(crate) bytes: Vec<u8>,
    pub(crate) coding_system: neovm_value::intern::SymId,
}

/// A coding-system symbol that must be interpreted by the current evaluator.
///
/// The inner symbol stays private so external byte consumers cannot
/// accidentally turn a runtime coding protocol back into a name and feed it
/// to the context-free family encoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeCodingSystem(neovm_value::intern::SymId);

impl RuntimeCodingSystem {
    #[doc(hidden)]
    pub fn from_symbol(symbol: neovm_value::intern::SymId) -> Self {
        Self(symbol)
    }

    #[doc(hidden)]
    pub fn symbol(self) -> neovm_value::intern::SymId {
        self.0
    }
    #[doc(hidden)]
    pub fn is_registered(self, systems: &crate::emacs_core::coding::CodingSystemManager) -> bool {
        systems.registered_coding(self).is_some()
    }
    #[doc(hidden)]
    pub fn requires_detection(
        self,
        systems: &crate::emacs_core::coding::CodingSystemManager,
    ) -> bool {
        crate::emacs_core::coding::read_detection::requires_detection(systems, self)
    }
    #[doc(hidden)]
    pub fn inherit_unix_eol_type(
        self,
        systems: &crate::emacs_core::coding::CodingSystemManager,
    ) -> Self {
        systems
            .registered_coding(self)
            .and_then(|view| view.subsidiaries())
            .map_or(self, |names| Self::from_symbol(names[0]))
    }
    #[doc(hidden)]
    pub fn raw_text_equivalent(
        self,
        systems: &crate::emacs_core::coding::CodingSystemManager,
    ) -> Self {
        Self::from_symbol(crate::emacs_core::coding::raw_text_coding_system(
            systems,
            self.symbol(),
        ))
    }
    #[doc(hidden)]
    pub fn read_converts_nothing(
        self,
        systems: &crate::emacs_core::coding::CodingSystemManager,
    ) -> bool {
        systems.registered_coding(self).is_some_and(|view| {
            // Undecided also uses the raw-text backend, but GNU setup still
            // sets CODING_REQUIRE_DETECTION_MASK (coding.c:5708-5714).
            view.coding_type() == intern("raw-text")
                && matches!(view.bootstrap_recipe(), Some(BootstrapCodecRecipe::RawText))
                && view.eol_type() == EolType::Unix
                && view.pre_write_conversion().is_none()
                && view.post_read_conversion().is_none()
                && view.attrs().translation_attr(false).is_nil()
        })
    }
}

#[derive(Clone, Debug)]
pub struct CodingSystemInfo {
    /// Canonical name of the coding system (e.g. "utf-8").
    pub name: SymId,
    /// Type category (e.g. "utf-8", "charset", "raw-text", "undecided").
    pub coding_type: SymId,
    /// Mnemonic character shown in the mode line.
    pub mnemonic: neovm_value::emacs_char::EmacsChar,
    /// End-of-line conversion type.
    pub eol_type: EolType,
    /// Whether this coding system is ASCII compatible.
    pub ascii_compatible_p: bool,
    /// Charset list (names of supported charsets).
    pub charset_list: Vec<SymId>,
    /// Post-read conversion function name.
    pub post_read_conversion: Option<SymId>,
    /// Pre-write conversion function name.
    pub pre_write_conversion: Option<SymId>,
    /// Default character for encoding.
    pub default_char: Option<char>,
    /// Whether this is for unibyte buffers.
    pub for_unibyte: bool,
    /// Arbitrary property list for coding-system-get / coding-system-put.
    pub properties: HashMap<SymId, Value>,
    /// Integer property slots used by coding-system-get / coding-system-put.
    pub int_properties: HashMap<i64, Value>,
}

/// Runtime attributes of a coding, including an implicit EOL subsidiary.
/// The registry stores some subsidiary names through their registered base.
#[doc(hidden)]
pub struct RuntimeCodingMetadata<'a> {
    pub(crate) info: &'a crate::emacs_core::coding::codec_view::CodingAttrs,
    pub(crate) eol_type: EolType,
}

impl RuntimeCodingSystem {
    #[doc(hidden)]
    pub fn metadata(
        self,
        systems: &crate::emacs_core::coding::CodingSystemManager,
    ) -> Option<RuntimeCodingMetadata<'_>> {
        let view = systems.registered_coding(self)?;
        Some(RuntimeCodingMetadata {
            info: view.attrs(),
            eol_type: view.eol_type(),
        })
    }
}

#[derive(Clone, Copy)]
enum ExternalEncodingBoundary {
    CompleteText,
    FileRegion(CarriageReturn),
}

impl ExternalEncodingBoundary {
    fn encoding_boundary(self) -> EncodingBoundary {
        match self {
            Self::CompleteText => EncodingBoundary::CompleteText,
            Self::FileRegion(carriage_return) => EncodingBoundary::FileRegion(carriage_return),
        }
    }
}

/// Encode Lisp text through the complete runtime coding engine.
///
/// External byte consumers must use this seam instead of the context-free
/// `encode_lisp_string` family switch: ISO-2022, EUC, Shift-JIS, charset
/// codings, and conversion hooks depend on definitions stored in the current
/// evaluator.  `RuntimeCodingSystem` preserves that requirement across the
/// call boundary.  The result also carries GNU's concrete
/// `last-coding-system-used` value, so callers can report aliases and EOL
/// subsidiaries consistently.
fn encode_external_text_with_boundary<H: TextHost>(
    ctx: &mut H,
    text: neovm_value::heap_types::LispString,
    coding: RuntimeCodingSystem,
    boundary: ExternalEncodingBoundary,
) -> Result<EncodedTextBytes, neovm_value::error::Flow> {
    let encoded = builtin_coding_string_in_context(
        ctx,
        &[Value::heap_string(text), Value::symbol(coding.0)],
        CodingDirection::Encode,
        boundary.encoding_boundary(), // Both external writes reach encode_coding_object without the
        // code_convert_string identity shortcut.
        CodingEntry::FileGap,
        &mut CodingRun::complete_source(),
    )?;
    let bytes = encoded
        .as_lisp_string()
        .expect("encode-coding-string must return a Lisp string")
        .as_bytes()
        .to_vec();
    let coding_system = ctx
        .visible_variable_value_or_nil(intern("last-coding-system-used"))
        .as_bare_symbol_id()
        .filter(|&symbol| symbol != intern("nil"))
        .expect("a successful context-aware encode records its concrete coding system");
    Ok(EncodedTextBytes {
        bytes,
        coding_system,
    })
}

#[doc(hidden)]
pub fn encode_external_text_in_context<H: TextHost>(
    ctx: &mut H,
    text: neovm_value::heap_types::LispString,
    coding: RuntimeCodingSystem,
) -> Result<EncodedTextBytes, neovm_value::error::Flow> {
    encode_external_text_with_boundary(ctx, text, coding, ExternalEncodingBoundary::CompleteText)
}

/// Encode one subprocess write through runtime coding definitions and hooks.
/// A send is a stream chunk, so it must not append an end-of-stream reset.
#[doc(hidden)]
pub fn encode_process_text_in_context<H: TextHost>(
    ctx: &mut H,
    text: neovm_value::heap_types::LispString,
    coding: RuntimeCodingSystem,
    process: neovm_value::heap_types::ProcessId,
) -> Result<Vec<u8>, neovm_value::error::Flow> {
    let encoded = builtin_coding_string_in_context(
        ctx,
        &[Value::heap_string(text), Value::symbol(coding.0)],
        CodingDirection::Encode,
        EncodingBoundary::ProcessChunk { process },
        CodingEntry::ProcessSend(ProcessPreWriteStage::Pending),
        &mut CodingRun::complete_source(),
    )?;
    Ok(encoded
        .as_lisp_string()
        .expect("process encoding returns a byte string")
        .as_bytes()
        .to_vec())
}

/// Encode the text passed to GNU's `write-region`/`e_write` path.
///
/// Unlike complete string or region conversion, this operation does not claim
/// the final coding block. Stateful encoders therefore preserve their ending
/// designation instead of appending a synthetic stream terminator.
#[doc(hidden)]
pub fn encode_file_region_in_context<H: TextHost>(
    ctx: &mut H,
    text: neovm_value::heap_types::LispString,
    coding: RuntimeCodingSystem,
    carriage_return: CarriageReturn,
) -> Result<EncodedTextBytes, neovm_value::error::Flow> {
    encode_external_text_with_boundary(
        ctx,
        text,
        coding,
        ExternalEncodingBoundary::FileRegion(carriage_return),
    )
}

/// File decode output that preserves zero-copy unchanged source proofs for
/// file-I/O callers that own the raw byte buffer.
#[doc(hidden)]
pub enum DecodedFileStorage {
    /// The decoder proved the caller's exact input bytes decode unchanged
    /// (valid canonical UTF-8 Unix or pure ASCII Unix) with `produced_chars`
    /// characters and `multibyte` representation.
    UnchangedSource {
        coding_system: neovm_value::intern::SymId,
        produced_chars: i64,
        multibyte: bool,
    },
    Text {
        text: neovm_value::heap_types::LispString,
        coding_system: neovm_value::intern::SymId,
        produced_chars: i64,
    },
    AlreadyInserted {
        coding_system: neovm_value::intern::SymId,
        produced_chars: i64,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RawDecodeOutput {
    LispString,
    AllowUnchangedSource,
}

enum RawDecodeResult {
    Text(neovm_value::heap_types::LispString, SymId),
    UnchangedSource {
        coding_system: SymId,
        chars: usize,
        multibyte: bool,
    },
}

/// A file decode result whose coding-system selection remains an interned
/// protocol value until the file-I/O boundary needs its Lisp name.
#[doc(hidden)]
pub enum DecodedFileBytes {
    Text {
        text: neovm_value::heap_types::LispString,
        coding_system: neovm_value::intern::SymId,
        produced_chars: i64,
    },
    AlreadyInserted {
        coding_system: neovm_value::intern::SymId,
        produced_chars: i64,
    },
}

/// The common decoding requirement captured by GNU setup_coding_system.
/// Attributes used once decoding starts remain live; this value only decides
/// whether FileGap enters decoding at all (fileio.c:5107, coding.h:535-561).
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum FileReadDecoding {
    RawIfUnibyte,
    Convert,
    Flush,
}

#[doc(hidden)]
pub fn file_read_decoding_in_context<H: TextHost>(
    ctx: &H,
    coding: RuntimeCodingSystem,
) -> FileReadDecoding {
    let Some(view) = ctx.coding_systems().registered_coding(coding) else {
        return FileReadDecoding::Convert;
    };
    let kind = view.coding_type();
    if kind == intern("iso-2022") || kind == intern("ccl") {
        FileReadDecoding::Flush
    } else if kind != intern("raw-text")
        || view.post_read_conversion().is_some()
        || (ctx.eol_conversion() == crate::emacs_core::coding::EolConversion::Enabled
            && view.eol_type() != EolType::Unix)
    {
        FileReadDecoding::Convert
    } else {
        FileReadDecoding::RawIfUnibyte
    }
}

/// Numerical file-read budget, distinct from decoded output or physical EOF.
/// A zero budget can still flush CCL/ISO-2022 output, but never notifies the
/// file-level after-change callbacks (GNU fileio.c:5132-5136).
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum FileReadBudget {
    Zero,
    Positive,
}

/// File providers keep replacement/affix handling outside the native gap path.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum FileDecodeTarget {
    Text,
    /// File I/O completed preparation before acquiring the payload.
    PreparedInsert(
        neovm_edit::buffer::BufferId,
        FileReadDecoding,
        FileReadBudget,
    ),
    Visit(neovm_edit::buffer::BufferId),
}

/// Decode raw file bytes through the complete context-aware coding engine.
///
/// File I/O must use this seam rather than the context-free `decode_bytes`
/// family switch: ISO-2022, EUC, Shift-JIS, charset codings, and conversion
/// hooks depend on coding-system definitions stored in the current evaluator.
/// Encapsulate GNU's `last-coding-system-used` protocol here and return the
/// concrete interned coding-system symbol together with the decoded text, so
/// file-I/O callers cannot accidentally report the unresolved input alias.
/// Decode raw external bytes directly into an owned [`LispString`] without
/// boxing the input slice into an intermediate GC string or cloning the
/// decoded result back out of the GC heap.
///
/// Shares [`apply_entry_detection`], [`ResolvedCodecs`], and
/// [`decode_non_hook_bytes_core`] with [`builtin_coding_string_in_context`],
/// delegating back to it only when a Lisp `:post-read-conversion` hook runs.
fn decode_raw_bytes_in_context<H: TextHost>(
    ctx: &mut H,
    bytes: &[u8],
    coding: RuntimeCodingSystem,
    entry: CodingEntry,
    run: &mut CodingRun<'_>,
) -> Result<(neovm_value::heap_types::LispString, SymId), neovm_value::error::Flow> {
    match decode_raw_bytes_in_context_mode(
        ctx,
        bytes,
        coding,
        entry,
        run,
        RawDecodeOutput::LispString,
    )? {
        RawDecodeResult::Text(text, used) => Ok((text, used)),
        RawDecodeResult::UnchangedSource { .. } => {
            unreachable!("LispString mode never returns UnchangedSource")
        }
    }
}

fn decode_raw_bytes_in_context_mode<H: TextHost>(
    ctx: &mut H,
    bytes: &[u8],
    coding: RuntimeCodingSystem,
    entry: CodingEntry,
    run: &mut CodingRun<'_>,
    output_mode: RawDecodeOutput,
) -> Result<RawDecodeResult, neovm_value::error::Flow> {
    let roots = ctx.save_specpdl_roots();
    ctx.push_specpdl_root(Value::from_sym_id(coding.symbol()));
    let result = decode_raw_bytes_in_context_body(ctx, bytes, coding, entry, run, output_mode);
    ctx.restore_specpdl_roots(roots);
    result
}

fn decode_raw_bytes_in_context_body<H: TextHost>(
    ctx: &mut H,
    bytes: &[u8],
    coding_name: RuntimeCodingSystem,
    entry: CodingEntry,
    run: &mut CodingRun<'_>,
    output_mode: RawDecodeOutput,
) -> Result<RawDecodeResult, neovm_value::error::Flow> {
    debug_assert!(!entry.has_identity_fast_path());
    debug_assert!(entry.reports_coding_result());

    let coding_arg = Value::from_sym_id(coding_name.symbol());
    let mut coding = context_coding_name(ctx, coding_arg)?;
    let mut reported_coding = coding;
    let mut effective_decoder = run
        .state
        .as_deref()
        .map_or(EffectiveDecoder::Configured, |state| {
            state.effective_decoder
        });

    let input = match (entry, entry.detection()) {
        (CodingEntry::FileGap, EntryDetection::Here(block)) => {
            let selected = crate::emacs_core::coding::read_detection::select_for_file_gap(
                ctx.coding_systems(),
                coding,
                bytes,
                block,
                ctx.symbol_mode(),
                ctx.forwarded_variable_value(intern("inhibit-null-byte-detection"))
                    .unwrap_or(Value::NIL)
                    .is_truthy(),
            );
            apply_read_selection(
                selected.selection(),
                &mut coding,
                &mut reported_coding,
                &mut effective_decoder,
            );
            DecodeInput::FileGap(selected.into_input())
        }
        _ => {
            apply_entry_detection(
                ctx,
                entry,
                bytes,
                &mut coding,
                &mut reported_coding,
                &mut effective_decoder,
            );
            DecodeInput::Raw(bytes)
        }
    };

    context_coding_name(ctx, Value::from_sym_id(coding.symbol()))?;
    let codecs = ResolvedCodecs::resolve(ctx, coding, false, effective_decoder);
    ctx.push_specpdl_root(Value::from_sym_id(coding.symbol()));
    codecs.push_roots(ctx);
    if let Some((hook, _)) = coding_conversion_hook(ctx, coding, false)
        && !codec_subsumes_conversion_hook(&codecs, hook, false)
    {
        let source = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(
            bytes.to_vec(),
        ));
        let decoded = builtin_coding_string_in_context(
            ctx,
            &[source, Value::from_sym_id(coding.symbol())],
            CodingDirection::Decode,
            EncodingBoundary::CompleteText,
            entry,
            run,
        )?;
        let text = decoded
            .as_lisp_string()
            .expect("decode-coding-string must return a Lisp string")
            .clone();
        let used = ctx
            .visible_variable_value_or_nil(intern("last-coding-system-used"))
            .as_bare_symbol_id()
            .filter(|&symbol| symbol != intern("nil"))
            .expect("a successful context-aware decode records its concrete coding system");
        return Ok(RawDecodeResult::Text(text, used));
    }

    if output_mode == RawDecodeOutput::AllowUnchangedSource {
        let skips_decode_translation = effective_decoder == EffectiveDecoder::RetainedUndecided
            || codecs.custom_raw_text
            || matches!(codecs.fallback, NativeFallback::RawText)
            || codecs.coding_type == intern("raw-text");
        let prepare_mule_destination = codecs.emacs_mule
            && matches!(run.mule_destination, Some(MuleDestination::Requested(_)));
        let decode_translation = if skips_decode_translation || prepare_mule_destination {
            crate::emacs_core::coding::ResolvedTranslationTables::empty()
        } else {
            crate::emacs_core::coding::ResolvedTranslationTables::resolve_registered(
                ctx, coding, false,
            )
        };
        let decoded_eol = runtime_coding_eol(ctx.coding_systems(), coding);
        if let Some(proven) = ProvenFileGap::from_detected(
            &input,
            ctx,
            entry,
            coding,
            &codecs,
            run.dst_multibyte,
            &decode_translation,
            decoded_eol,
            run,
        ) {
            run.record(SourceConsumed::all(proven.bytes()));
            let reported =
                adjusted_coding_name(ctx.coding_systems(), reported_coding, proven.eol());
            let used = reported.symbol();
            ctx.set_variable_by_name("last-coding-system-used", Value::from_sym_id(used));
            if let Some(chars) = proven.unchanged_source_chars() {
                if !run.dst_multibyte {
                    run.record_produced_chars(chars as i64);
                }
                return Ok(RawDecodeResult::UnchangedSource {
                    coding_system: used,
                    chars,
                    multibyte: run.dst_multibyte,
                });
            }
            let text = proven.into_text(run.dst_multibyte, run).into_lisp_string();
            return Ok(RawDecodeResult::Text(text, used));
        }
    }

    let (decoded, reported_coding) = decode_non_hook_bytes_core(
        ctx,
        input,
        coding,
        reported_coding,
        effective_decoder,
        &codecs,
        entry,
        run.dst_multibyte,
        run,
        None,
    )?;
    let text = decoded.into_lisp_string();
    let used = reported_coding.symbol();
    ctx.set_variable_by_name("last-coding-system-used", Value::from_sym_id(used));
    Ok(RawDecodeResult::Text(text, used))
}

#[doc(hidden)]
pub fn decode_file_storage_in_context<H: TextHost>(
    ctx: &mut H,
    bytes: &[u8],
    coding: RuntimeCodingSystem,
    target: FileDecodeTarget,
) -> Result<DecodedFileStorage, neovm_value::error::Flow> {
    decode_file_bytes_impl(
        ctx,
        bytes,
        coding,
        target,
        RawDecodeOutput::AllowUnchangedSource,
    )
}

#[doc(hidden)]
pub fn decode_file_bytes_in_context<H: TextHost>(
    ctx: &mut H,
    bytes: &[u8],
    coding: RuntimeCodingSystem,
    target: FileDecodeTarget,
) -> Result<DecodedFileBytes, neovm_value::error::Flow> {
    match decode_file_bytes_impl(ctx, bytes, coding, target, RawDecodeOutput::LispString)? {
        DecodedFileStorage::Text {
            text,
            coding_system,
            produced_chars,
        } => Ok(DecodedFileBytes::Text {
            text,
            coding_system,
            produced_chars,
        }),
        DecodedFileStorage::AlreadyInserted {
            coding_system,
            produced_chars,
        } => Ok(DecodedFileBytes::AlreadyInserted {
            coding_system,
            produced_chars,
        }),
        DecodedFileStorage::UnchangedSource { .. } => {
            unreachable!("LispString mode never returns UnchangedSource")
        }
    }
}

fn decode_file_bytes_impl<H: TextHost>(
    ctx: &mut H,
    bytes: &[u8],
    coding: RuntimeCodingSystem,
    target: FileDecodeTarget,
    output_mode: RawDecodeOutput,
) -> Result<DecodedFileStorage, neovm_value::error::Flow> {
    let visit_requirement = if let FileDecodeTarget::Visit(buffer) = target {
        let requirement = file_read_decoding_in_context(ctx, coding);
        // GNU fileio.c:5088-5105 changes VISIT (without REPLACE) to unibyte
        // only after coding setup. Preserve that decoder while changing its
        // actual destination storage mode, including when input is empty.
        if ctx
            .coding_systems()
            .registered_coding(coding)
            .is_some_and(|view| view.for_unibyte())
        {
            if bytes.is_empty() {
                // GNU fileio.c:5094-5097 uses Fset_buffer_multibyte for
                // zero input: keep its undo and indirect-buffer effects.
                debug_assert_eq!(ctx.buffers().current_buffer_id(), Some(buffer));
                ctx.set_current_buffer_multibyte(
                    neovm_edit::emacs_core::buffer::BufferMultibyteConversionMode::AsUnibyte,
                )?;
            } else {
                ctx.buffers_view_mut()
                    .set_buffer_multibyte_flag(buffer, false)
                    .ok_or_else(|| {
                        signal("error", vec![Value::string("Selecting deleted buffer")])
                    })?;
            }
        }
        Some(requirement)
    } else {
        None
    };
    // GNU captures the common requirement at setup, then combines it with
    // the LIVE destination mode and actual source length at the read boundary.
    let dst_multibyte = ctx
        .buffers()
        .current_buffer()
        .is_none_or(|buffer| buffer.get_multibyte());
    let requirement = match target {
        FileDecodeTarget::PreparedInsert(_, requirement, _) => Some(requirement),
        FileDecodeTarget::Visit(_) => visit_requirement,
        FileDecodeTarget::Text => None,
    };
    if let Some(requirement) = requirement {
        let decode = match requirement {
            FileReadDecoding::Flush => true,
            FileReadDecoding::Convert => !bytes.is_empty(),
            FileReadDecoding::RawIfUnibyte => !bytes.is_empty() && dst_multibyte,
        };
        if !decode {
            let coding = context_coding_name(ctx, Value::from_sym_id(coding.symbol()))?;
            if output_mode == RawDecodeOutput::AllowUnchangedSource {
                return Ok(DecodedFileStorage::UnchangedSource {
                    coding_system: coding.symbol(),
                    produced_chars: bytes.len() as i64,
                    multibyte: false,
                });
            }
            return Ok(DecodedFileStorage::Text {
                text: neovm_value::heap_types::LispString::from_unibyte(bytes.to_vec()),
                coding_system: coding.symbol(),
                produced_chars: bytes.len() as i64,
            });
        }
    }
    let mut run = CodingRun::complete_source().with_dst_multibyte(dst_multibyte);
    let request = match target {
        FileDecodeTarget::Text => None,
        // Reaching this point proves the captured decoding/flushing gate.
        // Flush may need an actual destination even with zero source bytes.
        FileDecodeTarget::PreparedInsert(buffer, _, _) => {
            Some(mule_destination::Request::FileGap { buffer })
        }
        FileDecodeTarget::Visit(buffer) => Some(mule_destination::Request::FileGap { buffer }),
    };
    run.mule_destination = request.map(MuleDestination::Requested);
    let decoded = decode_raw_bytes_in_context_mode(
        ctx,
        bytes,
        coding,
        // `insert-file-contents` reaches `decode_coding_gap` (src/coding.c:7905),
        // so it never takes `code_convert_string`'s identity fast path, always
        // reports the resolved coding system -- including the end-of-line
        // subsidiary `decode_eol` detected -- and detects with
        // `CODING_MODE_LAST_BLOCK` still CLEAR.
        CodingEntry::FileGap,
        &mut run,
        output_mode,
    )?;
    if let Some(MuleDestination::Written(mut written)) = run.mule_destination.take() {
        let (coding_system, produced_chars) = match decoded {
            RawDecodeResult::Text(text, coding_system) => (
                coding_system,
                run.produced_chars().unwrap_or(text.schars() as i64),
            ),
            RawDecodeResult::UnchangedSource {
                coding_system,
                chars,
                ..
            } => (coding_system, run.produced_chars().unwrap_or(chars as i64)),
        };
        if matches!(
            target,
            FileDecodeTarget::PreparedInsert(_, _, FileReadBudget::Positive)
        ) && produced_chars > 0
        {
            written.notify_after_change(ctx, false)?;
        }
        written.finish(ctx, false)?;
        Ok(DecodedFileStorage::AlreadyInserted {
            coding_system,
            produced_chars,
        })
    } else {
        match decoded {
            RawDecodeResult::Text(text, coding_system) => Ok(DecodedFileStorage::Text {
                produced_chars: run.produced_chars().unwrap_or(text.schars() as i64),
                text,
                coding_system,
            }),
            RawDecodeResult::UnchangedSource {
                coding_system,
                chars,
                multibyte,
            } => Ok(DecodedFileStorage::UnchangedSource {
                coding_system,
                produced_chars: run.produced_chars().unwrap_or(chars as i64),
                multibyte,
            }),
        }
    }
}

/// Decode one run of a subprocess's output through the SAME engine
/// `decode-coding-string`, `decode-coding-region` and `insert-file-contents`
/// go through.
///
/// GNU has no restricted process decoder to mirror.  Its three subprocess doors
/// -- `read_and_insert_process_output` (src/process.c:6502), the filter branch
/// of `read_and_dispose_of_process_output` (:6562) and `Fcall_process`
/// (src/callproc.c:856) -- all decode by expanding the `decode_coding_c_string`
/// macro, whose body is `decode_coding_object (coding, Qnil, 0, 0, bytes,
/// bytes, dst_object)` (src/coding.h:750-755): the same C function
/// `code_convert_string` calls.  So a subprocess gets ISO-2022, `emacs-mule`,
/// Shift-JIS, GBK, CCL and the charset codings, and it runs the coding system's
/// `:post-read-conversion` (src/coding.c:8180-8194), because there is nowhere
/// else for those to live.
///
/// SELECTION records the detection/setup operation for this read; see
/// [`CodingEntry::ProcessRun`] for why detection cannot be deferred to here.
///
/// This function takes a `&mut Context` and that is the whole point of the
/// [`crate::emacs_core::process::PendingProcessRun`] hand-off: the evaluator
/// owns the `ProcessManager`, so the read has to have let go of the process
/// before this can be called.
#[doc(hidden)]
pub fn decode_process_run_in_context<H: TextHost>(
    ctx: &mut H,
    bytes: &[u8],
    selection: CodingReadSelection,
    state: &mut CodingDecoderState,
    block: crate::emacs_core::coding::SourceBlock,
) -> Result<DecodedProcessRun, neovm_value::error::Flow> {
    match selection {
        CodingReadSelection::Existing(_) => {}
        CodingReadSelection::Rebase(_) => *state = CodingDecoderState::default(),
        CodingReadSelection::IdentityOnly(_) => {
            state.effective_decoder = EffectiveDecoder::RetainedUndecided;
        }
    }
    let coding = selection.coding();
    let mut run = CodingRun::process_read(state, block);
    let (text, used) =
        decode_raw_bytes_in_context(ctx, bytes, coding, CodingEntry::ProcessRun, &mut run)?;
    let carryover_bytes = run.carryover_bytes(bytes.len());
    let carryover = if carryover_bytes == 0 {
        Vec::new()
    } else {
        bytes[bytes.len() - carryover_bytes..].to_vec()
    };
    Ok(DecodedProcessRun {
        text,
        used: RuntimeCodingSystem::from_symbol(used),
        carryover,
    })
}

/// Reconcile a coding result string with the multibyteness of the buffer it is
/// about to be stored into.  GNU `decode_coding_object`/`encode_coding_object`
/// set `coding->dst_multibyte` from the destination buffer's
/// `enable-multibyte-characters` (coding.c:8153): decoding into a *unibyte*
/// buffer stores each decoded character's internal byte sequence
/// (`str_as_unibyte`), and encoding into a *multibyte* buffer turns raw bytes
/// into characters (`str_as_multibyte`).  Storing a multibyte string straight
/// into a unibyte buffer would otherwise truncate each character to one byte,
/// which is what breaks the `tit-dic-convert` LEIM idiom
/// (`set-buffer-multibyte nil` / `decode-coding-region` / `set-buffer-multibyte t`).
fn coding_result_for_buffer_multibyte(
    text: &neovm_value::heap_types::LispString,
    target_multibyte: bool,
) -> neovm_value::heap_types::LispString {
    if text.is_multibyte() == target_multibyte {
        return text.clone();
    }
    let converted = if target_multibyte {
        // Encoded bytes stored into a multibyte buffer become eight-bit
        // characters (GNU `string-to-multibyte` / BYTE8_STRING), NOT re-parsed
        // as a UTF-8 sequence (`string-as-multibyte`), which would wrongly turn
        // e.g. the UTF-8 encoding of "é" back into the character "é".
        neovm_value::heap_types::LispString::from_emacs_bytes(
            neovm_value::emacs_char::str_to_multibyte(text.as_bytes()),
        )
    } else {
        neovm_value::heap_types::LispString::from_unibyte(neovm_value::emacs_char::str_as_unibyte(
            text.as_bytes(),
        ))
    };
    // Changing the multibyteness only re-encodes the bytes; the character count
    // is unchanged, so the (char-indexed) text-property intervals — e.g. the
    // `charset` property a charset-type coding (latin-1) attaches at decode time
    // — remain valid and must ride along into the buffer.  This is the
    // `decode-coding-region`/`decode-coding-string` path; GNU keeps the charset
    // annotation across `code_convert_region`'s dst multibyteness adjustment.
    if text.has_intervals() {
        let intervals = text.intervals().to_owned_table();
        if !intervals.is_empty() {
            return converted.with_text_properties(intervals);
        }
    }
    converted
}

/// Zero-copy in-place ASCII identity eligibility check for
/// `decode-coding-region` (GNU `coding.c:7930-7935`).
///
/// Returns `Some(resolved_coding_symbol)` when the bytes in `byte_range` of
/// `buffer_id` decode identically in place with no text-property annotations,
/// no translation table, no `:post-read-conversion` hook, and no EOL byte
/// rewriting. Otherwise returns `None` so the caller runs the general codec.
fn try_in_place_ascii_decode_identity<H: TextHost>(
    ctx: &H,
    buffer_id: neovm_edit::buffer::BufferId,
    byte_range: neovm_edit::buffer::EmacsByteRange,
    coding: RuntimeCodingSystem,
) -> Option<SymId> {
    use crate::emacs_core::coding::{EolConversion, EolType, ResolvedTranslationTables};

    let disable_ascii = ctx
        .forwarded_variable_value(intern("disable-ascii-optimization"))
        .unwrap_or_else(|| ctx.visible_variable_value_or_nil(intern("disable-ascii-optimization")));
    if disable_ascii.is_truthy() {
        return None;
    }
    let view = ctx.coding_systems().registered_coding(coding)?;
    if !view.ascii_compatible_p() || view.post_read_conversion().is_some() {
        return None;
    }
    let coding_type = view.coding_type();
    if coding_type != intern("utf-8") && coding_type != intern("raw-text") {
        return None;
    }
    if !ResolvedTranslationTables::registered_table_is_nil(ctx, coding, false) {
        return None;
    }

    let eol_type = view.eol_type();
    let eol_conversion = ctx.eol_conversion();
    let (requires_no_cr, track_lf) = match eol_type {
        EolType::Unix => (false, false),
        EolType::Undecided => match eol_conversion {
            EolConversion::Inhibited => (false, false),
            EolConversion::Enabled => (true, true),
        },
        EolType::Dos | EolType::Mac => return None,
    };

    let buf = ctx.buffers().get(buffer_id)?;
    let mut has_lf = false;
    let scan = buf.try_for_each_emacs_byte_range_chunk::<()>(byte_range, |chunk| {
        if !chunk.is_ascii() {
            return Err(());
        }
        if requires_no_cr && memchr::memchr(b'\r', chunk).is_some() {
            return Err(());
        }
        if track_lf && !has_lf && memchr::memchr(b'\n', chunk).is_some() {
            has_lf = true;
        }
        Ok(())
    });
    if scan.is_err() {
        return None;
    }

    let resolved = match eol_type {
        EolType::Unix => coding,
        EolType::Undecided => {
            let sample: &[u8] = if has_lf { b"\n" } else { b"" };
            let resolution = eol_type.resolve_for_decode(sample, eol_conversion);
            adjusted_coding_name(ctx.coding_systems(), coding, resolution)
        }
        EolType::Dos | EolType::Mac => unreachable!("excluded above"),
    };
    Some(resolved.symbol())
}

fn builtin_coding_region<H: TextHost>(
    ctx: &mut H,
    args: &[Value],
    direction: CodingDirection,
) -> EvalResult {
    let name = direction.region_function_name();
    expect_args_range(name, &args, 3, 4)?;

    let coding = context_coding_name(ctx, args[2])?;
    let mut destination = coding_region_destination(args.get(3).copied(), ctx.symbol_mode())?;
    // A DESTINATION that is the current buffer means in-place conversion
    // (GNU `code_convert_region` with dst_object == the source buffer), not an
    // insertion that would duplicate the text.
    if let Some(Some(dest_id)) = destination
        && Some(dest_id) == ctx.buffers().current_buffer_id()
    {
        destination = Some(None);
    }
    let Some(byte_range) =
        neovm_edit::emacs_core::editfns::current_buffer_accessible_char_region_in_buffers(
            &ctx.buffers(),
            &args[0],
            &args[1],
        )?
    else {
        return Ok(Value::NIL);
    };
    let Some(current_id) = ctx.buffers().current_buffer_id() else {
        return Ok(Value::NIL);
    };
    // Generic in-place conversion prepares first and encodes the text the
    // hooks left in the range (coding.c:8114-8118, 8382-8390). emacs-mule
    // decode already does that inside the sink, including its post-read.
    // Encode of emacs-mule has no sink, so it takes this owner too.
    let generic_in_place = matches!(destination, Some(None))
        && !(direction == CodingDirection::Decode && is_emacs_mule(ctx, coding));
    if generic_in_place {
        let deferred_post_read = std::cell::Cell::new(None);
        // `code_convert_region` publishes this name only after the object
        // function's hooks (coding.c:9496). The produce closure records it.
        let region_symbol = std::cell::Cell::new(None);
        // A same-buffer encode with a Lisp pre-write deletes through both
        // hooks before the hook runs (coding.c:8349-8353). The native utf-7
        // and HZ codecs subsume their built-in hook symbols and keep the
        // single replacement.
        let protocol = if direction == CodingDirection::Encode
            && in_place_encode_runs_lisp_pre_write(ctx, coding)
        {
            neovm_edit::emacs_core::editfns::InPlaceWrite::PreWriteDelete
        } else {
            neovm_edit::emacs_core::editfns::InPlaceWrite::Replace
        };
        let produced = neovm_edit::emacs_core::editfns::ModificationLease::replace_coding_region(
            ctx,
            current_id,
            byte_range,
            direction.gap_role(),
            protocol,
            |ctx, source| {
                let text = match source {
                    neovm_edit::emacs_core::editfns::CodingRegionSource::PreparedRange {
                        range: prepared,
                        identity_token,
                    } => {
                        if direction == CodingDirection::Decode
                            && let Some(resolved_sym) = try_in_place_ascii_decode_identity(
                                ctx,
                                current_id,
                                prepared.byte_range(),
                                coding,
                            )
                        {
                            region_symbol.set(Some(resolved_sym));
                            return Ok(
                                neovm_edit::emacs_core::editfns::CodingReplacement::in_place_identity(
                                    identity_token,
                                    neovm_edit::emacs_core::editfns::ProducedChars::new(
                                        prepared.char_len().get() as i64,
                                    ),
                                ),
                            );
                        }
                        ctx.buffers()
                            .get(current_id)
                            .ok_or_else(|| {
                                signal("error", vec![Value::string("Selecting deleted buffer")])
                            })?
                            .buffer_substring_lisp_string_range(prepared.byte_range())
                    }
                    neovm_edit::emacs_core::editfns::CodingRegionSource::RootedString(rooted) => {
                        rooted
                            .as_lisp_string()
                            .ok_or_else(|| {
                                signal(
                                    LispCondition::WrongTypeArgument,
                                    vec![Value::symbol("stringp"), rooted],
                                )
                            })?
                            .clone()
                    }
                };
                let target_multibyte = ctx
                    .buffers()
                    .get(current_id)
                    .map(|buf| buf.get_multibyte())
                    .unwrap_or(true);
                let (result, produced, written, hook, resolved) =
                    transformed_region_string_in_context(
                        ctx,
                        text,
                        coding,
                        direction,
                        target_multibyte,
                        None,
                        direction == CodingDirection::Decode,
                    )?;
                let _written = written;
                deferred_post_read.set(hook);
                region_symbol.set(resolved);
                let decoded = result.as_lisp_string().ok_or_else(|| {
                    signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("stringp"), result],
                    )
                })?;
                // `produced` is `coding->produced_char`. `decoded.schars()` is
                // that count when the core stayed multibyte (a deferred
                // post-read forces that) and the stored byte length when the
                // core already wrote unibyte. Never substitute the stored
                // length for the character count.
                let logical = produced.unwrap_or(decoded.schars() as i64);
                let stored = coding_result_for_buffer_multibyte(decoded, target_multibyte);
                Ok(neovm_edit::emacs_core::editfns::CodingReplacement::text(
                    Value::heap_string(stored),
                    neovm_edit::emacs_core::editfns::ProducedChars::new(logical),
                ))
            },
            |ctx, at, inserted| {
                let Some(hook) = deferred_post_read.take() else {
                    return Ok(inserted);
                };
                // coding.c:8190 sets the current buffer's point to `dst_pos`
                // before post-read, including when after-change selected
                // another buffer.
                if let Some(current) = ctx.buffers().current_buffer_id() {
                    let _ = ctx.buffers_view_mut().set_buffer_point_anchor(current, at);
                }
                run_post_read_in_current_buffer(ctx, hook, inserted)
            },
        )?;
        // After the object function, including a pre-write's `setq` of this
        // variable and both after-change hooks (coding.c:9496).
        publish_region_coding_result(ctx, region_symbol.take());
        return Ok(Value::fixnum(produced));
    }
    let source = ctx
        .buffers()
        .get(current_id)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?
        .buffer_substring_lisp_string_range(byte_range);
    let start_byte = byte_range.start().get();
    let end_byte = byte_range.end().get();
    // GNU's decode-coding-region DESTINATION=t branch passes Qt through to
    // `decode_coding_object`.  That is a request for the reusable conversion
    // buffer, unlike nil/in-place and BUFFER destinations.  Acquire before the
    // decoder runs so recursive Lisp conversion hooks receive a nested
    // temporary rather than clobbering the outer conversion's storage.
    let workspace_lease = if direction == CodingDirection::Decode && destination.is_none() {
        let encoding = ctx
            .coding_systems()
            .conversion_buffer_encoding(coding.symbol());
        Some(ctx.acquire_code_conversion_buffer(encoding)?)
    } else {
        None
    };
    let hook_target_multibyte = match destination {
        None => !ctx
            .coding_systems()
            .registered_coding(coding)
            .is_some_and(|view| view.for_unibyte()),
        Some(None) => ctx
            .buffers()
            .get(current_id)
            .map(|buf| buf.get_multibyte())
            .unwrap_or(true),
        Some(Some(buffer_id)) => ctx
            .buffers()
            .get(buffer_id)
            .map(|buf| buf.get_multibyte())
            .unwrap_or(true),
    };
    let mule_destination = if direction == CodingDirection::Decode {
        match destination {
            None => None,
            Some(None) => Some(mule_destination::Request::Replace(current_id, byte_range)),
            Some(Some(buffer)) => Some(mule_destination::Request::Insert(buffer)),
        }
    } else {
        None
    };
    // GNU publishes `last-coding-system-used` once, after the object function
    // returns (coding.c:9496). The conversion writes that name. Restoring the
    // previous value across the destination insert made hooks see the old
    // symbol and ran the variable's watcher an extra time.
    // Other-buffer decode runs `:post-read-conversion` after after-change, in
    // the buffer that hook left current (coding.c:8178-8195). emacs-mule does
    // that inside the sink. String-return still uses the temp buffer.
    let other_buffer = matches!(destination, Some(Some(_)));
    let defer_post_read =
        other_buffer && direction == CodingDirection::Decode && !is_emacs_mule(ctx, coding);
    let conversion = transformed_region_string_in_context(
        ctx,
        source,
        coding,
        direction,
        hook_target_multibyte,
        mule_destination,
        defer_post_read,
    );
    let (result, hook_produced_chars, direct_written, deferred_hook, region_symbol) =
        match conversion {
            Ok((result, hook_produced_chars, direct_written, deferred_hook, region_symbol)) => {
                if let Some(lease) = workspace_lease.as_ref()
                    && let Some(text) = result.as_lisp_string()
                {
                    ctx.set_code_conversion_buffer_contents(lease, text);
                }
                if let Some(lease) = workspace_lease {
                    ctx.release_code_conversion_buffer(lease);
                }
                (
                    result,
                    hook_produced_chars,
                    direct_written,
                    deferred_hook,
                    region_symbol,
                )
            }
            Err(flow) => {
                if let Some(lease) = workspace_lease {
                    ctx.release_code_conversion_buffer(lease);
                }
                return Err(flow);
            }
        };
    // Keep the converted Lisp object rooted for the whole function instead of
    // cloning it into a Rust-owned `LispString`. Both branches below run change
    // hooks that can `garbage-collect`; a hook must not be able to collect the
    // text or its interval plists.
    let result_chars = match result.as_lisp_string() {
        Some(text) => text.schars(),
        None => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), result],
            ));
        }
    };
    let _result_root = neovm_value::error::RetainedLispValue::from(result);
    // `code_convert_region` writes `Vlast_coding_system_used` once, after the
    // object function returns (coding.c:9496). The inner conversion recorded
    // `CODING_ID_NAME` — the system as detection left it, so an undecided
    // end-of-line type is the subsidiary `decode_eol` found (coding.c:6806) —
    // and did not publish it. Hooks therefore still saw the previous value.
    // A signalled conversion never reaches this write.
    match destination {
        None => {
            publish_region_coding_result(ctx, region_symbol);
            Ok(result)
        }
        Some(None) => {
            neovm_edit::emacs_core::editfns::ensure_current_buffer_writable_in_state(
                ctx.variables(),
                &[],
                &ctx.buffers(),
            )?;
            // GNU sets `coding->dst_multibyte` from the destination buffer, so
            // the stored text must match the buffer's multibyteness
            // (coding.c:8153).
            let target_multibyte = ctx
                .buffers()
                .get(current_id)
                .map(|buf| buf.get_multibyte())
                .unwrap_or(true);
            let stored = coding_result_for_buffer_multibyte(
                result.as_lisp_string().expect("string validated above"),
                target_multibyte,
            );
            // In-place point restoration uses buffer position units (bytes in a
            // unibyte buffer, chars in a multibyte buffer — GNU `src/coding.c:8228-8233`),
            // while `code_convert_region` returns `coding.produced_char` (decoded/encoded
            // character count, `src/coding.c:9497-9499`).
            let stored_chars = stored.schars() as i64;
            let inserted_units = match direct_written.as_ref() {
                Some(written) => written.storage_units(ctx)?,
                None => stored_chars,
            };
            let produced_chars = hook_produced_chars.unwrap_or(result_chars as i64);
            // Capture point geometry BEFORE the replacement so we can mirror
            // GNU's in-place point restoration (coding.c
            // `decode_coding_object`/`encode_coding_object`, the `saved_pt >= 0`
            // block).  All three are 1-based char positions.
            let geometry = || {
                ctx.buffers()
                    .get(current_id)
                    .map(|buf| {
                        let saved_pt = buf.point_lisp_char_pos().as_i64();
                        let from_char = buf
                            .emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(start_byte))
                            .as_i64();
                        let to_char = buf
                            .emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(end_byte))
                            .as_i64();
                        (saved_pt, from_char, to_char - from_char)
                    })
                    .unwrap_or((1, 1, 0))
            };
            let (saved_pt, from_char, chars) = direct_written
                .as_ref()
                .map(mule_destination::Written::original_point_geometry)
                .unwrap_or_else(geometry);
            if let Some(written) = direct_written {
                written.finish(ctx, false)?;
            } else {
                neovm_edit::emacs_core::editfns::replace_buffer_emacs_byte_range_lisp_string_rooted(
                    ctx,
                    current_id,
                    EmacsByteRange::new(EmacsBytePos::new(start_byte), EmacsBytePos::new(end_byte)),
                    Value::heap_string(stored),
                )?;
            }
            // GNU restores PT after replacing the region in place:
            //   saved_pt < from               -> point unchanged (before region)
            //   from <= saved_pt < from+chars  -> point moves to the region START
            //   saved_pt >= from+chars         -> point shifts by the size delta
            // (coding.c, the `if (saved_pt >= 0)` branch).  Without this the
            // del+insert replacement leaves point at the region END.
            let new_pt = if saved_pt < from_char {
                saved_pt
            } else if saved_pt < from_char + chars {
                from_char
            } else {
                saved_pt + (inserted_units as i64 - chars)
            };
            let byte_pos = ctx
                .buffers()
                .get(current_id)
                .map(|buf| buf.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(new_pt)));
            if let Some(byte_pos) = byte_pos {
                let _ = ctx
                    .buffers_view_mut()
                    .goto_buffer_emacs_byte_pos(current_id, byte_pos);
            }
            publish_region_coding_result(ctx, region_symbol);
            Ok(Value::fixnum(produced_chars))
        }
        Some(Some(buffer_id)) => {
            if let Some(written) = direct_written {
                written.finish(ctx, false)?;
                publish_region_coding_result(ctx, region_symbol);
                Ok(Value::fixnum(
                    hook_produced_chars.unwrap_or(result_chars as i64),
                ))
            } else if ctx.buffers().get(buffer_id).is_none() {
                Err(signal(
                    "error",
                    vec![Value::string("Selecting deleted buffer")],
                ))
            } else {
                let produced = std::rc::Rc::new(std::cell::Cell::new(
                    hook_produced_chars.unwrap_or(result_chars as i64),
                ));
                let produced_for_hook = std::rc::Rc::clone(&produced);
                insert_coding_result(ctx, buffer_id, result, direction.gap_role(), |ctx, at| {
                    if let Some(hook) = deferred_hook {
                        // coding.c:8190. The origin is the destination's
                        // point; the buffer is whichever after-change left
                        // current.
                        if let Some(current) = ctx.buffers().current_buffer_id() {
                            let _ = ctx.buffers_view_mut().set_buffer_point_anchor(current, at);
                        }
                        produced_for_hook.set(run_post_read_in_current_buffer(
                            ctx,
                            hook,
                            produced_for_hook.get(),
                        )?);
                    }
                    Ok(())
                })?;
                publish_region_coding_result(ctx, region_symbol);
                Ok(Value::fixnum(produced.get()))
            }
        }
    }
}

#[doc(hidden)]
pub fn builtin_encode_coding_region<H: TextHost>(ctx: &mut H, args: &[Value]) -> EvalResult {
    builtin_coding_region(ctx, args, CodingDirection::Encode)
}

#[doc(hidden)]
pub fn builtin_decode_coding_region<H: TextHost>(ctx: &mut H, args: &[Value]) -> EvalResult {
    builtin_coding_region(ctx, args, CodingDirection::Decode)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// `(char-width CHAR)` -> integer without a current display table.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_char_width(args: &[Value]) -> EvalResult {
    builtin_char_width_with_display_table(None, args)
}

/// `(char-width CHAR)` -> integer in the current buffer.
#[doc(hidden)]
pub fn builtin_char_width_in_context<H: TextHost>(ctx: &H, args: &[Value]) -> EvalResult {
    expect_args("char-width", &args, 1)?;
    let code = args[0]
        .as_fixnum()
        .filter(|code| (0..=MAX_CHAR_CODE).contains(code))
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("characterp"), args[0]],
            )
        })?;
    let policy = CharacterWidthPolicy::from_context(ctx);
    Ok(Value::fixnum(policy.width(code as u32) as i64))
}

fn builtin_char_width_with_display_table(
    display_table: Option<Value>,
    args: &[Value],
) -> EvalResult {
    expect_args("char-width", &args, 1)?;
    let code = match args[0].kind() {
        ValueKind::Fixnum(c) => c,
        _other => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("characterp"), args[0]],
            ));
        }
    };
    if !(0..=MAX_CHAR_CODE).contains(&code) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), Value::fixnum(code)],
        ));
    }
    let width = char_width_for_code_with_display_table(code, display_table);
    Ok(Value::fixnum(width as i64))
}

/// `(string-bytes STRING)` -> integer byte length of STRING.
#[doc(hidden)]
pub fn builtin_string_bytes_1<H: TextHost>(_ctx: &mut H, arg: Value) -> EvalResult {
    let string = arg.as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), arg],
        )
    })?;
    Ok(Value::fixnum(string.sbytes() as i64))
}

/// `(multibyte-string-p STRING)` -> t or nil
#[doc(hidden)]
pub fn builtin_multibyte_string_p_1<H: TextHost>(_ctx: &mut H, arg: Value) -> EvalResult {
    match arg.kind() {
        ValueKind::String => Ok(Value::bool_val(arg.string_is_multibyte())),
        _ => Ok(Value::NIL),
    }
}

/// `(unibyte-string-p STRING)` -> t or nil
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_unibyte_string_p(args: &[Value]) -> EvalResult {
    expect_args("unibyte-string-p", &args, 1)?;
    match args[0].kind() {
        ValueKind::String => Ok(Value::bool_val(!args[0].string_is_multibyte())),
        _ => Ok(Value::NIL),
    }
}

/// `(encode-coding-string STRING CODING-SYSTEM)` -> string, with end-of-line
/// conversion ENABLED.
///
/// Test-only, and `#[cfg(test)]` for the reason entry 143 records: an
/// un-parameterised spelling of a coding conversion is a spelling that has
/// decided what `inhibit-eol-conversion' holds without asking.  Production code
/// reaches the codec through `builtin_encode_coding_string_with_known`, which
/// cannot be called without saying.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_encode_coding_string(args: &[Value]) -> EvalResult {
    builtin_encode_coding_string_with_known(
        args,
        known_coding_system,
        crate::emacs_core::coding::EolConversion::Enabled,
        neovm_value::tagged::SymbolMode::Bare,
    )
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_encode_coding_string_with_known(
    args: &[Value],
    known: impl FnOnce(&str) -> bool,
    eol_conversion: crate::emacs_core::coding::EolConversion,
    mode: neovm_value::tagged::SymbolMode,
) -> EvalResult {
    builtin_encode_coding_string_with_known_and_default(args, known, eol_conversion, mode, None)
}

#[cfg(any(test, feature = "test-support"))]
fn builtin_encode_coding_string_with_known_and_default(
    args: &[Value],
    known: impl FnOnce(&str) -> bool,
    eol_conversion: crate::emacs_core::coding::EolConversion,
    mode: neovm_value::tagged::SymbolMode,
    default_char: Option<u32>,
) -> EvalResult {
    expect_min_args("encode-coding-string", &args, 2)?;
    if args.len() > 4 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("encode-coding-string"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let string = args[0].as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;
    if args[1].is_nil() {
        return if coding_string_nocopy(&args) {
            Ok(args[0])
        } else {
            copy_lisp_string_value(args[0])
        };
    }
    let coding = args[1]
        .as_symbol_id(mode)
        .map(|id| resolve_sym(id).to_owned())
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), args[1]],
            )
        })?;
    validate_coding_system(&coding, args[1], known)?;
    if coding_string_nocopy(&args)
        && coding_string_trivial_ascii_nocopy(string.as_bytes(), &coding, true)
    {
        return Ok(args[0]);
    }
    let bytes = encode_lisp_string_with_default_char(string, &coding, eol_conversion, default_char);
    Ok(Value::heap_string(
        neovm_value::heap_types::LispString::from_unibyte(bytes),
    ))
}

/// `(decode-coding-string STRING CODING-SYSTEM)` -> string, with end-of-line
/// conversion ENABLED.  Test-only; see
/// [`builtin_encode_coding_string`] for why it is `#[cfg(test)]`.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_decode_coding_string(args: &[Value]) -> EvalResult {
    builtin_decode_coding_string_with_known(
        args,
        known_coding_system,
        crate::emacs_core::coding::EolConversion::Enabled,
        neovm_value::tagged::SymbolMode::Bare,
    )
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_decode_coding_string_with_known(
    args: &[Value],
    known: impl FnOnce(&str) -> bool,
    eol_conversion: crate::emacs_core::coding::EolConversion,
    mode: neovm_value::tagged::SymbolMode,
) -> EvalResult {
    expect_min_args("decode-coding-string", &args, 2)?;
    if args.len() > 4 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("decode-coding-string"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let s = args[0].as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;
    if args[1].is_nil() {
        return if coding_string_nocopy(&args) {
            Ok(args[0])
        } else {
            copy_lisp_string_value(args[0])
        };
    }
    let coding = args[1]
        .as_symbol_id(mode)
        .map(|id| resolve_sym(id).to_owned())
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), args[1]],
            )
        })?;
    validate_coding_system(&coding, args[1], known)?;
    let bytes = lisp_string_coding_source_bytes(s);
    if coding_string_nocopy(&args) && coding_string_trivial_ascii_nocopy(&bytes, &coding, false) {
        return Ok(args[0]);
    }
    if coding_string_trivial_ascii_nocopy(&bytes, &coding, false) {
        return Ok(Value::multibyte_string(
            String::from_utf8(bytes.into_owned()).expect("ASCII bytes are valid UTF-8"),
        ));
    }
    if is_byte_preserving_coding_system(&coding) {
        let bytes = if coding.starts_with("raw-text") {
            decode_eol_text(&bytes, &coding, eol_conversion)
        } else {
            bytes.into_owned()
        };
        return Ok(Value::heap_string(
            neovm_value::heap_types::LispString::from_unibyte(bytes),
        ));
    }
    if matches!(
        coding_system_family(&coding),
        CodingFamily::Utf8 | CodingFamily::Utf8Emacs
    ) {
        // Decode straight to Emacs storage bytes so eight-bit raw bytes use the
        // 0x3FFF00+ extended form and real Private-Use-Area glyphs keep their
        // code points — never the colliding in-Unicode sentinels (issue #131).
        return Ok(Value::heap_string(
            neovm_value::heap_types::LispString::from_emacs_bytes(
                decode_utf8_coding_to_emacs_bytes(&bytes, &coding, eol_conversion),
            ),
        ));
    }
    if let Some(decoded) = decode_legacy_charset_source(&bytes, &coding, eol_conversion) {
        let value = Value::heap_string(neovm_value::heap_types::LispString::from_emacs_bytes(
            decoded.bytes,
        ));
        if !decoded.runs.is_empty() {
            neovm_value::value::set_string_text_properties_for_value(value, decoded.runs);
        }
        return Ok(value);
    }
    let decoded = decode_bytes(&bytes, &coding, eol_conversion);
    let runs = fallback_charset_property_runs(&decoded, &coding);
    if !runs.is_empty() {
        return Ok(Value::multibyte_string_with_text_properties(decoded, runs));
    }
    Ok(Value::multibyte_string(decoded))
}

/// `(char-or-string-p OBJ)` -> t or nil
#[doc(hidden)]
pub fn builtin_char_or_string_p_1<H: TextHost>(_ctx: &mut H, arg: Value) -> EvalResult {
    // GNU `Fchar_or_string_p` (`src/data.c`) only accepts fixnums in
    // the valid character code range [0, MAX_CHAR_CODE = 0x3FFFFF].
    // Negative or out-of-range integers must return nil.
    let is_char_or_string = match arg.kind() {
        ValueKind::Fixnum(n) => (0..=MAX_CHAR_CODE).contains(&n),
        ValueKind::String => true,
        _ => false,
    };
    Ok(Value::bool_val(is_char_or_string))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// `(char-displayable-p CHAR)` -> t, nil, or `unicode`
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_char_displayable_p(args: &[Value]) -> EvalResult {
    expect_args("char-displayable-p", &args, 1)?;
    let code = match args[0].kind() {
        ValueKind::Fixnum(c) => c,
        _other => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("number-or-marker-p"), args[0]],
            ));
        }
    };
    if !(0..=MAX_CHAR_CODE).contains(&code) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), Value::fixnum(code)],
        ));
    }
    if code <= 0x7F {
        return Ok(Value::T);
    }
    if code <= 0x10_FFFF {
        return Ok(Value::symbol("unicode"));
    }
    Ok(Value::NIL)
}

/// `(max-char)` -> integer
#[doc(hidden)]
pub fn builtin_max_char(args: &[Value]) -> EvalResult {
    if args.len() > 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![Value::symbol("max-char"), Value::fixnum(args.len() as i64)],
        ));
    }
    let unicode_only = args.first().is_some_and(|v| !v.is_nil());
    Ok(Value::fixnum(if unicode_only {
        0x10_FFFF
    } else {
        MAX_CHAR_CODE
    }))
}

// ===========================================================================
// Tests
// ===========================================================================

#[doc(hidden)]
impl EncodedTextBytes {
    #[doc(hidden)]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[doc(hidden)]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    #[doc(hidden)]
    pub fn coding_system(&self) -> neovm_value::intern::SymId {
        self.coding_system
    }
}

#[doc(hidden)]
impl DecodedProcessRun {
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        neovm_value::heap_types::LispString,
        RuntimeCodingSystem,
        Vec<u8>,
    ) {
        (self.text, self.used, self.carryover)
    }
}

#[doc(hidden)]
impl<'a> RuntimeCodingMetadata<'a> {
    #[doc(hidden)]
    pub fn eol_type(&self) -> EolType {
        self.eol_type
    }
    #[doc(hidden)]
    pub fn coding_type(&self) -> SymId {
        self.info.coding_type
    }
    #[doc(hidden)]
    pub fn pre_write_conversion(&self) -> Option<SymId> {
        self.info.pre_write_conversion
    }
    #[doc(hidden)]
    pub fn post_read_conversion(&self) -> Option<SymId> {
        self.info.post_read_conversion
    }
    #[doc(hidden)]
    pub fn for_unibyte(&self) -> bool {
        self.info.for_unibyte
    }
    #[doc(hidden)]
    pub fn base_name(&self) -> SymId {
        self.info.base_name
    }
}

#[cfg(test)]
#[path = "encoding/tests/encoding_test.rs"]
mod tests;

/// VIS read rows (lead #1052): reference getters for the decoder output.
#[cfg(any(test, feature = "test-support"))]
impl DecodedSource {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn runs(&self) -> &[StringTextPropertyRun] {
        &self.runs
    }
}

#[cfg(test)]
#[path = "encoding/tests/file_gap_eol.rs"]
mod file_gap_eol_tests;
