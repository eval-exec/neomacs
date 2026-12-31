//! Regex engine and search primitives for the Elisp VM.
//!
//! Uses a direct translation of GNU Emacs's `regex-emacs.c` as the backend.
//! All pattern compilation, matching, and searching goes through the
//! `regex_emacs` module, ensuring 100% semantic compatibility with GNU.
//! Any pattern originating from Lisp must enter through this module; the
//! separately named `native-regex` dependency is reserved for patterns defined
//! entirely by Rust implementation code.
//!
//! # Audit-tracked boundaries vs GNU
//!
//! The audit at `drafts/regex-search-audit.md` tracks divergences
//! from GNU `src/search.c`. Audit findings 1, 2, 3, 4, 7, 8, 9, 10,
//! 11, 12, 14, 16, and 20 have been addressed. The remaining
//! intentionally-deferred items are:
//!
//! - **#5** (translate table byte-only) — full Unicode case-canon
//!   table refactor; covered by a doc comment in `regex_compile`.
//! - **#13** (replace-match multibyte/unibyte) — still routed
//!   through a storage-string compatibility seam instead of a
//!   direct GNU-style byte conversion loop; documented inline.
//! - **#15** (cache key narrow) — extra cache axes (syntax table
//!   identity, multibyte flag) are placeholders for features
//!   neomacs does not have yet; documented inline.
//! - **#17** (gap-aware `re_match_2`) — perf, not correctness.
//!   Each search currently materializes the buffer text via
//!   `Buffer::buffer_substring_range(Buffer::accessible_emacs_byte_range())`
//!   instead of walking across the gap boundary. GNU `regex-emacs.c:re_match_2` would save
//!   a buffer-sized allocation per search. Audit Phase D Task 4.1.
//! - **#18** (boyer_moore literal search) — perf, not correctness.
//!   `literal_find` uses naive `str::find` instead of GNU's
//!   Boyer-Moore-with-skip-table from `src/search.c:1761+`. Audit
//!   Phase D Task 4.2.
//! - **#19** (internal C helpers) — `save_search_regs`,
//!   `update_search_regs`, `freeze_pattern` / `unfreeze_pattern`,
//!   `find_newline1`, and `wordify` are GNU-internal helpers used
//!   on the `running_asynch_code` path and during async-signal
//!   handling. neomacs does not run user signal handlers in C
//!   code or expose `running_asynch_code`, so these helpers have
//!   no consumers. `wordify` (`\bword\b` from a literal word) is
//!   already implemented in elisp via the `wordify` function
//!   defined in `subr.el`.

use neovm_value::tagged::SymbolMode;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[doc(hidden)]
pub use super::regex_emacs::RegexQuitControl;
use crate::emacs_core::casefiddle::apply_replace_match_case;
use crate::emacs_core::regex_emacs::{
    self, BufferSyntaxLookup, CaseTranslation, CompiledPattern, DefaultSyntaxLookup,
    MatchRegisters, SyntaxCacheKey, SyntaxLookup,
};
use neovm_edit::buffer::{
    Buffer, BufferId, CharPos0, CharRange, EmacsBytePos, EmacsByteRange, LispCharPos1,
};
use neovm_value::heap_types::{GnuStringCharPos, LispString};

#[doc(hidden)]
pub const REPLACE_MATCH_SUBEXP_MISSING: &str = "replace-match subexpression does not exist";
#[cfg(not(any(test, feature = "test-support")))]
const GNU_SEARCH_REGS_BASE_CAPACITY: usize = 7;
#[cfg(any(test, feature = "test-support"))]
pub const GNU_SEARCH_REGS_BASE_CAPACITY: usize = 7;
// Compiled-pattern LRU caches. GNU's `regexp_cache` (search.c) holds 20 entries
// and that suffices there because GNU compiles a pattern into a cheap 256-byte
// fastmap. neomacs compiles into a `regex_automata` Teddy prefilter, which is far
// more expensive to build, so an eviction re-pays a much higher cost. font-lock
// searches with *every* regexp in `font-lock-keywords` per fontified region — a
// typical major mode has well over 20 — so a 20-entry cache thrashes and rebuilds
// prefilters on every redisplay. Size these to comfortably hold a few modes'
// worth of keyword patterns; a lookup is a hash probe (`pattern_cache`), so
// the size does not lengthen it. Each cache has its own constant so they can
// be tuned independently.
const SEARCH_PATTERN_CACHE_SIZE: usize = 128;
const LISP_REGEX_PATTERN_CACHE_SIZE: usize = 128;
// GNU's `\=` assertion compares against the current buffer's PT_BYTE even
// during `string-match` (`regex-emacs.c:5201`). A standalone string has no
// matching buffer byte address, so pass an unreachable point to the translated
// matcher instead of treating the START argument as point.
#[cfg(not(any(test, feature = "test-support")))]
const STRING_MATCH_AT_DOT_UNREACHABLE: usize = usize::MAX;
#[cfg(any(test, feature = "test-support"))]
pub const STRING_MATCH_AT_DOT_UNREACHABLE: usize = usize::MAX;

/// Failure while applying a Lisp-visible regexp as a boolean predicate.
///
/// Keeping this error at the Emacs-regexp boundary prevents callers from
/// exposing errors from an implementation-specific native regexp dialect.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum EmacsRegexpError {
    Compile(String),
    MatcherOverflow,
}

impl std::fmt::Display for EmacsRegexpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Compile(message) => f.write_str(message),
            Self::MatcherOverflow => f.write_str(regex_emacs::MATCHER_OVERFLOW_MESSAGE),
        }
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn buffer_syntax_lookup(buf: &Buffer) -> BufferSyntaxLookup {
    buffer_syntax_lookup_with_word_boundary(
        buf,
        crate::emacs_core::regex_emacs::WordBoundaryLookup::default(),
    )
}

fn buffer_syntax_lookup_with_word_boundary(
    buf: &Buffer,
    word_boundary: crate::emacs_core::regex_emacs::WordBoundaryLookup,
) -> BufferSyntaxLookup {
    let category_table = crate::emacs_core::category::active_category_table_for_buffer(Some(buf))
        .ok()
        .filter(|table| !table.is_nil());
    let case_table =
        crate::emacs_core::casetab::CaseTableOverride::for_buffer_readonly_with_symbols(
            buf,
            word_boundary.symbol_mode(),
        );
    BufferSyntaxLookup {
        syntax_table: crate::emacs_core::syntax::SyntaxTable::for_buffer(buf),
        category_table,
        word_boundary,
        case_table,
    }
}

/// Resolve only the buffer tables that `compiled` can actually consult.
///
/// Patterns without `\c`/`\C` never inspect the category table, and patterns
/// without POSIX `[[:upper:]]`/`[[:lower:]]` never inspect the buffer's
/// read-only case table override. Hand-assembled unsealed bytecode retains
/// every table conservatively.
#[inline]
fn buffer_syntax_lookup_for_pattern(
    buf: &Buffer,
    compiled: &CompiledPattern,
    word_boundary: crate::emacs_core::regex_emacs::WordBoundaryLookup,
) -> BufferSyntaxLookup {
    let category_table = if compiled.needs_category_table() {
        crate::emacs_core::category::active_category_table_for_buffer(Some(buf))
            .ok()
            .filter(|table| !table.is_nil())
    } else {
        None
    };
    let case_table = if compiled.needs_case_table() {
        crate::emacs_core::casetab::CaseTableOverride::for_buffer_readonly_with_symbols(
            buf,
            word_boundary.symbol_mode(),
        )
    } else {
        crate::emacs_core::casetab::CaseTableOverride::none()
    };
    BufferSyntaxLookup {
        syntax_table: crate::emacs_core::syntax::SyntaxTable::for_buffer(buf),
        category_table,
        word_boundary,
        case_table,
    }
}

#[inline]
fn buffer_syntax_cache_key(buf: &Buffer) -> SyntaxCacheKey {
    SyntaxCacheKey::Table {
        id: crate::emacs_core::syntax::SyntaxTable::for_buffer(buf)
            .chartable()
            .bits(),
        epoch: crate::emacs_core::syntax::syntax_table_mutation_epoch(),
    }
}

/// Position-independent syntax lookup backed by a pre-resolved 128-byte flat
/// ASCII class array (`FlatAsciiSyntaxTable`).
///
/// Used for plain buffer and plain string regex searches (when properties are
/// ignored or absent and no lazy propertize frontier is armed): ASCII
/// classification is a single byte load in both `SymbolMode::Bare` and
/// `SymbolMode::Positioned`, with zero per-call `SyntaxPropByteRun` or
/// `PropRunCells` overhead.
struct FlatAsciiBufferSyntaxLookup<'a> {
    base: BufferSyntaxLookup,
    ascii: &'a crate::emacs_core::syntax::FlatAsciiSyntaxTable,
}

impl SyntaxLookup for FlatAsciiBufferSyntaxLookup<'_> {
    #[inline]
    fn symbol_mode(&self) -> SymbolMode {
        self.base.symbol_mode()
    }

    #[inline]
    fn is_upper(&self, c: char) -> bool {
        self.base.is_upper(c)
    }

    #[inline]
    fn is_lower(&self, c: char) -> bool {
        self.base.is_lower(c)
    }

    #[inline]
    fn emacs_char_syntax(
        &self,
        c: neovm_value::emacs_char::EmacsChar,
    ) -> crate::emacs_core::syntax::SyntaxClass {
        let code = c.code();
        if code < 128 {
            return self.ascii.classes[code as usize];
        }
        self.base.emacs_char_syntax(c)
    }

    #[inline]
    fn emacs_char_syntax_at(
        &self,
        c: neovm_value::emacs_char::EmacsChar,
        _input_pos: usize,
    ) -> crate::emacs_core::syntax::SyntaxClass {
        self.emacs_char_syntax(c)
    }

    #[inline]
    fn emacs_word_boundary_between(
        &self,
        c1: neovm_value::emacs_char::EmacsChar,
        c2: neovm_value::emacs_char::EmacsChar,
    ) -> bool {
        self.base.emacs_word_boundary_between(c1, c2)
    }

    #[inline]
    fn char_syntax(&self, c: char) -> crate::emacs_core::syntax::SyntaxClass {
        let code = c as u32;
        if code < 128 {
            return self.ascii.classes[code as usize];
        }
        self.base.char_syntax(c)
    }

    #[inline]
    fn char_syntax_at(&self, c: char, _input_pos: usize) -> crate::emacs_core::syntax::SyntaxClass {
        self.char_syntax(c)
    }

    fn char_has_category(&self, c: char, cat: u8) -> bool {
        self.base.char_has_category(c, cat)
    }

    fn word_boundary_between(&self, c1: char, c2: char) -> bool {
        self.base.word_boundary_between(c1, c2)
    }

    fn cache_key(&self) -> SyntaxCacheKey {
        self.base.cache_key()
    }

    fn class_cache_key(&self) -> Option<regex_emacs::LookupClassKey> {
        self.base.class_cache_key()
    }

    fn position_dependent(&self) -> bool {
        false
    }
}

/// Position-aware syntax lookup for regexp matching over an accessible buffer.
///
/// `BufferSyntaxLookup` itself remains position-independent: it is the base
/// table both objects share, since GNU's `RE_SETUP_SYNTAX_TABLE_FOR_OBJECT`
/// calls `SETUP_BUFFER_SYNTAX_TABLE` whatever the object is. This wrapper adds
/// the buffer's own positional properties; [`StringRegexpSyntaxLookup`] adds a
/// searched string's.
struct BufferRegexpSyntaxLookup<'a> {
    base: BufferSyntaxLookup,
    ascii: &'a crate::emacs_core::syntax::FlatAsciiSyntaxTable,
    buffer: &'a Buffer,
    input_start: EmacsBytePos,
    /// One property-run cache for the whole match. GNU arms the same `gl_state`
    /// runs for a regexp over a buffer (`RE_SETUP_SYNTAX_TABLE_FOR_OBJECT`,
    /// src/syntax.c:277); without it every `\s` test did a fresh interval
    /// lookup and a byte->char conversion.
    property_lookup: crate::emacs_core::syntax::SyntaxPropByteRun<'a>,
    /// The lazy `syntax-propertize` frontier, when the caller propertizes on
    /// demand (see [`PropertizeFrontier`]).
    frontier: Option<PropertizeFrontier<'a>>,
}

/// GNU propertizes lazily: `UPDATE_SYNTAX_TABLE_FORWARD` inside the matcher's
/// syntax-reading ops calls `parse_sexp_propertize` the moment a read reaches
/// `syntax-propertize--done`. The Rust matcher cannot re-enter Lisp mid-match,
/// so a buffer lookup armed with a frontier instead RECORDS the first positional
/// syntax read at or past it; the builtin then propertizes that far and re-runs
/// the match. Only syntax-reading ops consult this (exactly the ops GNU's macro
/// guards), so a pattern that never reads syntax past the frontier never
/// propertizes — the `\s<\s<\s<` of `lisp-indent-line` reads three chars,
/// not the buffer tail.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct PropertizeFrontier<'a> {
    /// First absolute buffer byte that is NOT yet propertized.
    pub(crate) byte: EmacsBytePos,
    /// Lowest byte at/after `byte` the matcher read syntax for, if any.
    pub(crate) crossed: &'a std::cell::Cell<Option<EmacsBytePos>>,
}

impl PropertizeFrontier<'_> {
    #[inline]
    fn note_read(&self, abs: EmacsBytePos) {
        if abs >= self.byte && self.crossed.get().is_none_or(|seen| abs < seen) {
            self.crossed.set(Some(abs));
        }
    }
}

impl SyntaxLookup for BufferRegexpSyntaxLookup<'_> {
    fn symbol_mode(&self) -> SymbolMode {
        self.base.symbol_mode()
    }

    fn is_upper(&self, c: char) -> bool {
        self.base.is_upper(c)
    }

    fn is_lower(&self, c: char) -> bool {
        self.base.is_lower(c)
    }

    fn emacs_char_syntax(
        &self,
        c: neovm_value::emacs_char::EmacsChar,
    ) -> crate::emacs_core::syntax::SyntaxClass {
        let code = c.code();
        if code < 128 {
            return self.ascii.classes[code as usize];
        }
        self.base.emacs_char_syntax(c)
    }

    fn emacs_char_syntax_at(
        &self,
        c: neovm_value::emacs_char::EmacsChar,
        input_pos: usize,
    ) -> crate::emacs_core::syntax::SyntaxClass {
        let abs = EmacsBytePos::new(self.input_start.get().saturating_add(input_pos));
        if let Some(frontier) = self.frontier {
            frontier.note_read(abs);
        }
        let code = c.code();
        if code < 128 {
            if let Some(prop) = self
                .property_lookup
                .syntax_table_prop_at_emacs_byte(self.buffer, abs)
                && let Some(entry) =
                    crate::emacs_core::syntax::syntax_entry_from_syntax_property_with_symbols(
                        prop,
                        code as u8 as char,
                        self.symbol_mode(),
                    )
            {
                return entry.class;
            }
            return self.ascii.classes[code as usize];
        }
        crate::emacs_core::syntax::regexp_syntax_class_for_emacs_char_at_buffer_byte(
            self.buffer,
            &self.base.syntax_table,
            c,
            abs,
            &self.property_lookup,
            self.symbol_mode(),
        )
    }

    fn emacs_word_boundary_between(
        &self,
        c1: neovm_value::emacs_char::EmacsChar,
        c2: neovm_value::emacs_char::EmacsChar,
    ) -> bool {
        self.base.emacs_word_boundary_between(c1, c2)
    }

    fn char_syntax(&self, c: char) -> crate::emacs_core::syntax::SyntaxClass {
        let code = c as u32;
        if code < 128 {
            return self.ascii.classes[code as usize];
        }
        self.base.char_syntax(c)
    }

    fn char_syntax_at(&self, c: char, input_pos: usize) -> crate::emacs_core::syntax::SyntaxClass {
        let abs = EmacsBytePos::new(self.input_start.get().saturating_add(input_pos));
        if let Some(frontier) = &self.frontier {
            frontier.note_read(abs);
        }
        let code = c as u32;
        if code < 128 {
            if let Some(prop) = self
                .property_lookup
                .syntax_table_prop_at_emacs_byte(self.buffer, abs)
                && let Some(entry) =
                    crate::emacs_core::syntax::syntax_entry_from_syntax_property_with_symbols(
                        prop,
                        c,
                        self.symbol_mode(),
                    )
            {
                return entry.class;
            }
            return self.ascii.classes[code as usize];
        }
        crate::emacs_core::syntax::regexp_syntax_class_at_emacs_byte_with_symbols(
            self.buffer,
            &self.base.syntax_table,
            c,
            abs,
            &self.property_lookup,
            self.symbol_mode(),
        )
    }

    fn char_has_category(&self, c: char, cat: u8) -> bool {
        self.base.char_has_category(c, cat)
    }

    fn word_boundary_between(&self, c1: char, c2: char) -> bool {
        self.base.word_boundary_between(c1, c2)
    }

    fn cache_key(&self) -> SyntaxCacheKey {
        self.base.cache_key()
    }

    fn class_cache_key(&self) -> Option<regex_emacs::LookupClassKey> {
        self.base.class_cache_key()
    }

    fn position_dependent(&self) -> bool {
        self.property_lookup.honors_properties()
    }

    fn plain_syntax_until(&self, pos: usize) -> usize {
        if !self.property_lookup.honors_properties() {
            return usize::MAX;
        }
        let origin = self.input_start.get();
        let abs = EmacsBytePos::new(origin.saturating_add(pos));
        self.property_lookup
            .property_free_until(self.buffer, abs)
            .saturating_sub(origin)
    }

    fn syntax_read_limit(&self) -> usize {
        self.frontier.map_or(usize::MAX, |frontier| {
            frontier.byte.get().saturating_sub(self.input_start.get())
        })
    }
}

/// Position-aware syntax lookup for a regexp over a searched STRING.
///
/// GNU sets up syntax state for the object being searched, not only for buffers
/// (`RE_SETUP_SYNTAX_TABLE_FOR_OBJECT`, src/syntax.c:277, armed from
/// `re_match_object` in src/search.c), so `string-match` over a propertized
/// string honours that string's own `syntax-table` property exactly as a buffer
/// search honours the buffer's. The base table still comes from the current
/// buffer, and so does the `parse-sexp-lookup-properties` gate that decided
/// whether `syntax_properties` is a resolver at all.
///
/// The matcher's `input_pos` is already a byte offset from the string's first
/// byte -- the string path passes the whole string to `re_search` -- so no
/// origin shift is needed here, unlike the buffer wrapper above.
pub(crate) struct StringRegexpSyntaxLookup<'a> {
    base: BufferSyntaxLookup,
    ascii: &'a crate::emacs_core::syntax::FlatAsciiSyntaxTable,
    property_lookup: crate::emacs_core::syntax::StringSyntaxPropByteRun<'a>,
}

/// Run one matcher with GNU's string-object syntax setup (syntax.c:277–311).
///
/// Keeping each adapter local avoids returning a property-sized enum for an
/// ordinary table lookup. The higher-ranked callback borrow cannot escape in R.
/// The callback may run matcher/compile work only: it must not run Lisp or
/// publish match data before this helper has rejected the first deferred error.
/// Supplied-count state and property resolution keep their existing ownership.
#[inline]
#[doc(hidden)]
pub fn with_string_syntax_lookup<'a, R>(
    base: Option<BufferSyntaxLookup>,
    source: crate::emacs_core::syntax::StringSyntaxPositionSource<'a>,
    syntax_properties: crate::emacs_core::syntax::SyntaxProperties<'a>,
    with_lookup: impl for<'scan> FnOnce(&'scan dyn SyntaxLookup) -> R,
) -> Result<R, crate::emacs_core::syntax::StringSyntaxPositionError> {
    with_string_syntax_lookup_opt_ascii(base, source, syntax_properties, true, with_lookup)
}

/// Variant of [`with_string_syntax_lookup`] for callers that already know
/// whether the compiled pattern uses syntax opcodes: skips resolving the
/// persistent flat ASCII table when `uses_syntax` is false.
#[inline]
#[doc(hidden)]
pub fn with_string_syntax_lookup_for_pattern<'a, R>(
    base: Option<BufferSyntaxLookup>,
    source: crate::emacs_core::syntax::StringSyntaxPositionSource<'a>,
    syntax_properties: crate::emacs_core::syntax::SyntaxProperties<'a>,
    uses_syntax: bool,
    with_lookup: impl for<'scan> FnOnce(&'scan dyn SyntaxLookup) -> R,
) -> Result<R, crate::emacs_core::syntax::StringSyntaxPositionError> {
    with_string_syntax_lookup_opt_ascii(base, source, syntax_properties, uses_syntax, with_lookup)
}

#[inline]
fn with_string_syntax_lookup_opt_ascii<'a, R>(
    base: Option<BufferSyntaxLookup>,
    source: crate::emacs_core::syntax::StringSyntaxPositionSource<'a>,
    syntax_properties: crate::emacs_core::syntax::SyntaxProperties<'a>,
    use_flat_ascii: bool,
    with_lookup: impl for<'scan> FnOnce(&'scan dyn SyntaxLookup) -> R,
) -> Result<R, crate::emacs_core::syntax::StringSyntaxPositionError> {
    let Some(base) = base else {
        return Ok(with_lookup(&DefaultSyntaxLookup));
    };
    if !use_flat_ascii && !syntax_properties.honors_properties() {
        return Ok(with_lookup(&base));
    }
    let string = source.string();
    let intervals = string.intervals();
    let supplied_nonidentity = string.character_count_kind()
        == neovm_value::heap_types::StringCharacterCountKind::Supplied
        && string.is_multibyte()
        && string.schars() != string.sbytes();
    if !syntax_properties.honors_properties() || (intervals.is_empty() && !supplied_nonidentity) {
        // GNU syntax.h:154–167 skips object coordinates when properties are
        // ignored or absent.
        let syntax_table = base.syntax_table;
        return Ok(crate::emacs_core::syntax::with_flat_ascii_syntax_table(
            &syntax_table,
            |ascii| {
                let fast = FlatAsciiBufferSyntaxLookup { base, ascii };
                with_lookup(&fast)
            },
        ));
    }
    let ascii = crate::emacs_core::syntax::flat_ascii_syntax_table(&base.syntax_table);
    with_string_property_syntax_lookup(
        base,
        &ascii,
        source,
        syntax_properties,
        intervals.as_table(),
        with_lookup,
    )
}

/// Keep property-sized scan state off ordinary string matcher frames.
///
/// Threading: the existing adapter and callback remain mutator-local borrows.
/// Its first deferred position error still precedes match-data publication.
#[cold]
#[inline(never)]
fn with_string_property_syntax_lookup<'a, R>(
    base: BufferSyntaxLookup,
    ascii: &'a crate::emacs_core::syntax::FlatAsciiSyntaxTable,
    source: crate::emacs_core::syntax::StringSyntaxPositionSource<'a>,
    syntax_properties: crate::emacs_core::syntax::SyntaxProperties<'a>,
    intervals: Option<&'a neovm_edit::buffer::TextPropertyTable>,
    with_lookup: impl for<'scan> FnOnce(&'scan dyn SyntaxLookup) -> R,
) -> Result<R, crate::emacs_core::syntax::StringSyntaxPositionError> {
    let lookup = StringRegexpSyntaxLookup {
        property_lookup: crate::emacs_core::syntax::StringSyntaxPropByteRun::for_source(
            syntax_properties,
            source,
            intervals,
        ),
        ascii,
        base,
    };
    let result = with_lookup(&lookup);
    // GNU signals during syntax lookup, even when matching ultimately fails.
    // Preserve that error before returning a successful or failed match result.
    match lookup.property_lookup.position_error() {
        Some(error) => Err(error),
        None => Ok(result),
    }
}

impl SyntaxLookup for StringRegexpSyntaxLookup<'_> {
    fn symbol_mode(&self) -> SymbolMode {
        self.base.symbol_mode()
    }

    fn is_upper(&self, c: char) -> bool {
        self.base.is_upper(c)
    }

    fn is_lower(&self, c: char) -> bool {
        self.base.is_lower(c)
    }

    fn boundary_syntax_mode(&self) -> regex_emacs::BoundarySyntaxMode {
        self.property_lookup.boundary_syntax_mode()
    }

    fn emacs_char_syntax(
        &self,
        c: neovm_value::emacs_char::EmacsChar,
    ) -> crate::emacs_core::syntax::SyntaxClass {
        let code = c.code();
        if code < 128 {
            return self.ascii.classes[code as usize];
        }
        self.base.emacs_char_syntax(c)
    }

    fn emacs_char_syntax_at(
        &self,
        c: neovm_value::emacs_char::EmacsChar,
        input_pos: usize,
    ) -> crate::emacs_core::syntax::SyntaxClass {
        let code = c.code();
        if code < 128 {
            if let Some(prop) = self
                .property_lookup
                .syntax_table_prop_at_string_byte(input_pos)
                && let Some(entry) =
                    crate::emacs_core::syntax::syntax_entry_from_syntax_property_with_symbols(
                        prop,
                        code as u8 as char,
                        self.symbol_mode(),
                    )
            {
                return entry.class;
            }
            return self.ascii.classes[code as usize];
        }
        crate::emacs_core::syntax::regexp_syntax_class_for_emacs_char_at_string_byte(
            &self.base.syntax_table,
            c,
            input_pos,
            &self.property_lookup,
            self.symbol_mode(),
        )
    }

    fn emacs_word_boundary_between(
        &self,
        c1: neovm_value::emacs_char::EmacsChar,
        c2: neovm_value::emacs_char::EmacsChar,
    ) -> bool {
        self.base.emacs_word_boundary_between(c1, c2)
    }

    fn boundary_syntax_at(
        &self,
        request: crate::emacs_core::regex_emacs::BoundarySyntaxRequest,
    ) -> crate::emacs_core::regex_emacs::BoundarySyntaxClasses {
        self.property_lookup.boundary_syntax(
            &self.base.syntax_table,
            request,
            self.base.symbol_mode(),
            || request.physical_lookup(self),
        )
    }

    fn char_syntax(&self, c: char) -> crate::emacs_core::syntax::SyntaxClass {
        let code = c as u32;
        if code < 128 {
            return self.ascii.classes[code as usize];
        }
        self.base.char_syntax(c)
    }

    fn char_syntax_at(&self, c: char, input_pos: usize) -> crate::emacs_core::syntax::SyntaxClass {
        let code = c as u32;
        if code < 128 {
            if let Some(prop) = self
                .property_lookup
                .syntax_table_prop_at_string_byte(input_pos)
                && let Some(entry) =
                    crate::emacs_core::syntax::syntax_entry_from_syntax_property_with_symbols(
                        prop,
                        c,
                        self.symbol_mode(),
                    )
            {
                return entry.class;
            }
            return self.ascii.classes[code as usize];
        }
        crate::emacs_core::syntax::regexp_syntax_class_at_string_byte_with_symbols(
            &self.base.syntax_table,
            c,
            input_pos,
            &self.property_lookup,
            self.symbol_mode(),
        )
    }

    fn char_has_category(&self, c: char, cat: u8) -> bool {
        self.base.char_has_category(c, cat)
    }

    fn word_boundary_between(&self, c1: char, c2: char) -> bool {
        self.base.word_boundary_between(c1, c2)
    }

    fn cache_key(&self) -> SyntaxCacheKey {
        self.base.cache_key()
    }

    fn class_cache_key(&self) -> Option<regex_emacs::LookupClassKey> {
        self.base.class_cache_key()
    }

    fn plain_syntax_until(&self, pos: usize) -> usize {
        self.property_lookup.property_free_until(pos)
    }
}

fn buffer_regexp_syntax_lookup<'a>(
    buf: &'a Buffer,
    base: BufferSyntaxLookup,
    ascii: &'a crate::emacs_core::syntax::FlatAsciiSyntaxTable,
    input_start: EmacsBytePos,
    context: BufferRegexpMatchContext<'a>,
) -> BufferRegexpSyntaxLookup<'a> {
    BufferRegexpSyntaxLookup {
        base,
        ascii,
        buffer: buf,
        input_start,
        property_lookup: crate::emacs_core::syntax::SyntaxPropByteRun::new(
            context.syntax_properties,
        ),
        frontier: context.frontier,
    }
}

/// Execute a buffer regexp search using the narrowest `SyntaxLookup` required
/// by `compiled` and `match_context`:
/// - `!compiled.uses_syntax`: plain `BufferSyntaxLookup` (zero ASCII cache
///   fetch, zero `SyntaxPropByteRun`).
/// - Properties ignored (or empty buffer intervals) and no lazy propertize
///   frontier: `FlatAsciiBufferSyntaxLookup` (one flat ASCII lookup per call,
///   zero `SyntaxPropByteRun`).
/// - Active `syntax-table` properties or armed frontier: full
///   `BufferRegexpSyntaxLookup` sharing the same flat ASCII table.
#[inline]
#[allow(clippy::too_many_arguments)]
fn re_search_buffer_with_match_context(
    buf: &Buffer,
    compiled: &CompiledPattern,
    accessible: EmacsByteRange,
    start: EmacsBytePos,
    limit: EmacsBytePos,
    forward: bool,
    match_context: BufferRegexpMatchContext<'_>,
    quit_ctrl: &mut RegexQuitControl,
) -> Option<(EmacsBytePos, MatchRegisters)> {
    if !compiled.needs_buffer_tables() {
        return re_search_buffer_regexp_with_quit(
            buf,
            compiled,
            accessible,
            start,
            limit,
            forward,
            |_| DefaultSyntaxLookup,
            quit_ctrl,
        );
    }
    let base = buffer_syntax_lookup_for_pattern(buf, compiled, match_context.word_boundary);
    if !compiled.uses_syntax {
        return re_search_buffer_regexp_with_quit(
            buf,
            compiled,
            accessible,
            start,
            limit,
            forward,
            |_| base,
            quit_ctrl,
        );
    }
    if (!match_context.syntax_properties.honors_properties() || buf.text_props_is_empty())
        && match_context.frontier.is_none()
    {
        let syntax_table = base.syntax_table;
        return crate::emacs_core::syntax::with_flat_ascii_syntax_table(&syntax_table, |ascii| {
            re_search_buffer_regexp_with_quit(
                buf,
                compiled,
                accessible,
                start,
                limit,
                forward,
                |_| FlatAsciiBufferSyntaxLookup { base, ascii },
                quit_ctrl,
            )
        });
    }
    let ascii = crate::emacs_core::syntax::flat_ascii_syntax_table(&base.syntax_table);
    re_search_buffer_regexp_with_quit(
        buf,
        compiled,
        accessible,
        start,
        limit,
        forward,
        |input_start| buffer_regexp_syntax_lookup(buf, base, &ascii, input_start, match_context),
        quit_ctrl,
    )
}

/// Anchored `looking-at` counterpart of [`re_search_buffer_with_match_context`],
/// writing match registers into caller-owned `regs` so misses never copy a
/// `MatchRegisters` across call frames.
#[inline]
fn re_match_buffer_with_match_context_into(
    buf: &Buffer,
    compiled: &CompiledPattern,
    accessible: EmacsByteRange,
    point_pos: EmacsBytePos,
    match_context: BufferRegexpMatchContext<'_>,
    regs: &mut MatchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> Option<EmacsBytePos> {
    let fastmap_policy = if match_context.frontier.is_none() {
        regex_emacs::AnchoredFastmapPolicy::Allow
    } else {
        regex_emacs::AnchoredFastmapPolicy::Bypass
    };
    if !compiled.needs_buffer_tables() {
        return re_match_buffer_regexp_into_with_quit(
            buf,
            compiled,
            accessible,
            point_pos,
            |_| DefaultSyntaxLookup,
            fastmap_policy,
            regs,
            quit_ctrl,
        );
    }
    let base = buffer_syntax_lookup_for_pattern(buf, compiled, match_context.word_boundary);
    if !compiled.uses_syntax {
        return re_match_buffer_regexp_into_with_quit(
            buf,
            compiled,
            accessible,
            point_pos,
            |_| base,
            fastmap_policy,
            regs,
            quit_ctrl,
        );
    }
    if (!match_context.syntax_properties.honors_properties() || buf.text_props_is_empty())
        && match_context.frontier.is_none()
    {
        let syntax_table = base.syntax_table;
        return crate::emacs_core::syntax::with_flat_ascii_syntax_table(&syntax_table, |ascii| {
            re_match_buffer_regexp_into_with_quit(
                buf,
                compiled,
                accessible,
                point_pos,
                |_| FlatAsciiBufferSyntaxLookup { base, ascii },
                fastmap_policy,
                regs,
                quit_ctrl,
            )
        });
    }
    let ascii = crate::emacs_core::syntax::flat_ascii_syntax_table(&base.syntax_table);
    re_match_buffer_regexp_into_with_quit(
        buf,
        compiled,
        accessible,
        point_pos,
        |input_start| buffer_regexp_syntax_lookup(buf, base, &ascii, input_start, match_context),
        fastmap_policy,
        regs,
        quit_ctrl,
    )
}

/// Convert GNU engine registers into private buffer/string-relative Emacs-byte
/// ranges by rebasing each participating [`SliceByteRange`] onto `base`.
///
/// This type cannot be stored in evaluator state. Buffer and string search
/// paths must publish it into source-specific character coordinates first.
fn engine_match_data_from_registers(regs: &MatchRegisters, base: EmacsBytePos) -> EngineMatchData {
    let num_groups = regs.num_regs();
    let mut groups =
        smallvec::SmallVec::<[Option<EmacsByteRange>; GNU_SEARCH_REGS_BASE_CAPACITY]>::new();
    groups.reserve(gnu_search_regs_capacity(num_groups));
    for range in regs.iter_groups() {
        groups.push(range.map(|range| range.to_buffer_byte_range(base)));
    }
    groups.resize(gnu_search_regs_capacity(groups.len()), None);
    EngineMatchData { groups }
}

fn buffer_engine_match_data_from_registers(
    regs: &MatchRegisters,
    base_emacs_byte: EmacsBytePos,
) -> EngineMatchData {
    engine_match_data_from_registers(regs, base_emacs_byte)
}

fn gnu_search_regs_capacity(required: usize) -> usize {
    if required <= GNU_SEARCH_REGS_BASE_CAPACITY {
        GNU_SEARCH_REGS_BASE_CAPACITY
    } else {
        required.max(GNU_SEARCH_REGS_BASE_CAPACITY + (GNU_SEARCH_REGS_BASE_CAPACITY >> 1))
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone)]
enum CompiledSearchPattern {
    /// GNU-translated engine (primary path for all patterns).
    Emacs(Rc<CompiledPattern>),
    /// Simple literal search. Holds the literal as Emacs internal-encoding bytes
    /// (issue #131: no storage round-trip).
    Literal(Vec<u8>),
}

/// Whether matching a compiled regexp depends on the current buffer's syntax.
///
/// Keep this as a semantic enum instead of leaking `CompiledPattern::uses_syntax`
/// to evaluator code.  A buffer-syntax-dependent pattern may need to call Lisp
/// to prepare `syntax-table` text properties before the matcher takes an
/// immutable buffer borrow; an independent pattern must not trigger that
/// observable work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumIs)]
#[doc(hidden)]
pub enum BufferRegexpSyntaxDependency {
    SyntaxIndependent,
    BufferSyntaxDependent,
}

/// Whether a buffer regexp may read positional `syntax-table` properties.
///
/// A semantic enum keeps this evaluator decision distinct from regexp syntax
/// dependency and prevents boolean argument swaps at the search/matcher seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumIs)]
#[doc(hidden)]
pub enum BufferRegexpSyntaxProperties {
    Ignore,
    Honor,
}

/// Match-time Lisp state consulted by a regexp over buffer text.
///
/// This state is deliberately separate from the compiled pattern: GNU reads
/// both positional syntax properties and word-boundary tables when matching,
/// so cached bytecode must remain reusable when either one changes.
///
/// The syntax properties are a resolver snapshot, not a flag: the matcher reads
/// each character's `syntax-table` property through the same GNU `textget`
/// fallbacks the sexp scanner and `get-char-property` use. It is taken AFTER
/// [`prepare_current_buffer_regexp_syntax_to`] has run `syntax-propertize`,
/// which is the last Lisp to run before the match.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct BufferRegexpMatchContext<'a> {
    syntax_properties: crate::emacs_core::syntax::SyntaxProperties<'a>,
    word_boundary: crate::emacs_core::regex_emacs::WordBoundaryLookup,
    frontier: Option<PropertizeFrontier<'a>>,
}

impl<'a> BufferRegexpMatchContext<'a> {
    #[doc(hidden)]
    pub fn new(
        syntax_properties: crate::emacs_core::syntax::SyntaxProperties<'a>,
        word_boundary: crate::emacs_core::regex_emacs::WordBoundaryLookup,
    ) -> Self {
        Self {
            syntax_properties,
            word_boundary,
            frontier: None,
        }
    }

    /// Arm the lazy-propertize frontier (see [`PropertizeFrontier`]).
    #[doc(hidden)]
    pub fn with_frontier(mut self, frontier: PropertizeFrontier<'a>) -> Self {
        self.frontier = Some(frontier);
        self
    }
}

/// Identity of a [`SEARCH_PATTERN_CACHE`] request apart from the syntax table.
/// `B` holds the pattern bytes: owned in an entry, borrowed in a lookup.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SearchPatternIdentity<B> {
    posix: bool,
    case_fold: bool,
    pattern_multibyte: bool,
    pattern: B,
}

impl pattern_cache::PatternKey for SearchPatternIdentity<Box<[u8]>> {
    type Probe<'a> = SearchPatternIdentity<&'a [u8]>;

    fn probe(&self) -> Self::Probe<'_> {
        SearchPatternIdentity {
            posix: self.posix,
            case_fold: self.case_fold,
            pattern_multibyte: self.pattern_multibyte,
            pattern: &self.pattern,
        }
    }

    fn matches(&self, probe: &Self::Probe<'_>) -> bool {
        self.probe() == *probe
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
type SearchPatternCache = pattern_cache::PatternCache<
    SearchPatternIdentity<Box<[u8]>>,
    CompiledSearchPattern,
    SEARCH_PATTERN_CACHE_SIZE,
>;

/// Packed compile-time flags for [`LispRegexIdentity`], so cache probes hash
/// and compare one byte instead of five separate boolean/enum fields.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
struct LispRegexFlags(u8);

impl LispRegexFlags {
    const POSIX: u8 = 1 << 0;
    const CASE_FOLD: u8 = 1 << 1;
    const PATTERN_MULTIBYTE: u8 = 1 << 2;
    const TARGET_MULTIBYTE: u8 = 1 << 3;
    const SYMBOL_POSITIONED: u8 = 1 << 4;
    const HAS_TRANSLATION_KEY: u8 = 1 << 5;
    const HAS_WHITESPACE_REGEXP: u8 = 1 << 6;

    #[inline(always)]
    const fn new(
        posix: bool,
        case_fold: bool,
        pattern_multibyte: bool,
        target_multibyte: bool,
        mode: SymbolMode,
        has_translation_key: bool,
        has_whitespace_regexp: bool,
    ) -> Self {
        let mut bits = 0u8;
        if posix {
            bits |= Self::POSIX;
        }
        if case_fold {
            bits |= Self::CASE_FOLD;
        }
        if pattern_multibyte {
            bits |= Self::PATTERN_MULTIBYTE;
        }
        if target_multibyte {
            bits |= Self::TARGET_MULTIBYTE;
        }
        if matches!(mode, SymbolMode::Positioned) {
            bits |= Self::SYMBOL_POSITIONED;
        }
        if has_translation_key {
            bits |= Self::HAS_TRANSLATION_KEY;
        }
        if has_whitespace_regexp {
            bits |= Self::HAS_WHITESPACE_REGEXP;
        }
        Self(bits)
    }
}

/// Identity of a [`LISP_REGEX_PATTERN_CACHE`] request apart from the syntax
/// table; `flags` packs posix, case-fold, multibyte, and symbol policy. `B`
/// holds the pattern and whitespace bytes: owned in an entry, borrowed in a
/// lookup.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct LispRegexIdentity<B> {
    flags: LispRegexFlags,
    translation_key: usize,
    pattern: B,
    whitespace_regexp: Option<B>,
}

impl std::hash::Hash for LispRegexIdentity<&[u8]> {
    #[inline(always)]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let header = ((self.flags.0 as u64) << 56) ^ (self.pattern.len() as u64);
        state.write_u64(header);
        if self.translation_key != 0 {
            state.write_usize(self.translation_key);
        }
        state.write(self.pattern);
        if let Some(ws) = self.whitespace_regexp {
            state.write_u8(0xff);
            state.write(ws);
        }
    }
}

impl pattern_cache::PatternKey for LispRegexIdentity<Box<[u8]>> {
    type Probe<'a> = LispRegexIdentity<&'a [u8]>;

    #[inline(always)]
    fn probe(&self) -> Self::Probe<'_> {
        LispRegexIdentity {
            flags: self.flags,
            translation_key: self.translation_key,
            pattern: &self.pattern,
            whitespace_regexp: self.whitespace_regexp.as_deref(),
        }
    }

    #[inline(always)]
    fn matches(&self, probe: &Self::Probe<'_>) -> bool {
        self.flags == probe.flags
            && self.translation_key == probe.translation_key
            && self.pattern.as_ref() == probe.pattern
            && self.whitespace_regexp.as_deref() == probe.whitespace_regexp
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
type LispRegexPatternCache = pattern_cache::PatternCache<
    LispRegexIdentity<Box<[u8]>>,
    Rc<CompiledPattern>,
    LISP_REGEX_PATTERN_CACHE_SIZE,
>;

/// Does a cached entry compiled under `stored` serve a request running
/// under `current`?
///
/// Mirrors GNU `compile_pattern`'s probe (search.c:222-224):
/// `EQ (cp->syntax_table, Qt) || EQ (cp->syntax_table, BVAR
/// (current_buffer, syntax_table))` — `None` is GNU's `Qt`
/// (table-independent pattern), and the epoch inside
/// [`SyntaxCacheKey::Table`] stands in for GNU's `clear_regexp_cache`
/// on `modify-syntax-entry`.
fn syntax_key_matches(stored: Option<SyntaxCacheKey>, current: SyntaxCacheKey) -> bool {
    match stored {
        None => true,
        Some(key) => key == current,
    }
}

thread_local! {
    // GNU `src/search.c:61` (`searchbuf_head`) uses a `regexp_cache`
    // record keyed on:
    //
    //   - the pattern Lisp string,
    //   - the buffer's syntax table for `used_syntax` patterns (the
    //     `[[:word:]]` / `[[:space:]]` classes bake table content into
    //     the compiled artifacts — for neomacs, into the fastmap),
    //   - the `whitespace-regexp` transform flag,
    //   - the `posix` flag,
    //   - the `multibyte` flag,
    //   - the translate table identity.
    //
    // Neomacs tracks (posix, case_fold[/translate identity], pattern
    // multibyteness, pattern bytes, syntax-table key). Remaining
    // intentional gaps vs GNU:
    //
    //   - We don't expose `whitespace-regexp`.
    //   - `charset_unibyte` has no neomacs analog (UTF-8 internal).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    static SEARCH_PATTERN_CACHE: RefCell<SearchPatternCache> =
        const { RefCell::new(SearchPatternCache::new()) };

    // Found by hash; see `pattern_cache` for why the list GNU walks is not
    // enough at this capacity.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    static LISP_REGEX_PATTERN_CACHE: RefCell<LispRegexPatternCache> =
        const { RefCell::new(LispRegexPatternCache::new()) };
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    static LITERAL_TRT_CACHE: RefCell<Option<(usize, Rc<CaseTranslation>)>> =
        const { RefCell::new(None) };
    // Activation establishes cache ownership once, outside every search lookup.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    static REGEX_CACHE_HEAP: Cell<usize> = const { Cell::new(0) };
    // Last collection whose root enumeration included this thread's cache,
    // or the completed count at which an empty cache was activated.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    static REGEX_CACHE_COLLECTION_EPOCH: Cell<Option<usize>> = const { Cell::new(None) };
}

mod pattern_cache;
#[doc(hidden)]
pub mod retirement;

pub(crate) fn clear_regex_caches() {
    SEARCH_PATTERN_CACHE.with(|cache| cache.borrow_mut().clear());
    LISP_REGEX_PATTERN_CACHE.with(|cache| cache.borrow_mut().clear());
    LITERAL_TRT_CACHE.with(|cache| *cache.borrow_mut() = None);
}

#[doc(hidden)]
pub fn reset_regex_thread_locals() {
    clear_regex_caches();
    REGEX_CACHE_COLLECTION_EPOCH.with(|epoch| epoch.set(None));
    REGEX_CACHE_HEAP.with(|owner| {
        owner.set(neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0))
    });
}

#[doc(hidden)]
pub fn activate_regex_thread_locals(
    heap_identity: usize,
    collection_epoch: usize,
    collection_in_progress: bool,
) {
    let covered = REGEX_CACHE_COLLECTION_EPOCH.with(Cell::get);
    let valid = covered == Some(collection_epoch + 1)
        || (!collection_in_progress && covered == Some(collection_epoch));
    if REGEX_CACHE_HEAP.with(Cell::get) != heap_identity || !valid {
        clear_regex_caches();
        REGEX_CACHE_HEAP.with(|owner| owner.set(heap_identity));
        REGEX_CACHE_COLLECTION_EPOCH.with(|epoch| epoch.set(Some(collection_epoch)));
    }
}

/// GNU roots both regexp-cache syntax identities and case translation tables.
/// Filter the cache's owner before reconstructing a Lisp word from a syntax key.
#[doc(hidden)]
pub fn collect_regex_gc_roots(
    roots: &mut Vec<neovm_value::value::Value>,
    heap_identity: usize,
    collection_epoch: usize,
    scan: neovm_value::tagged::gc::CacheRootScan,
) {
    if REGEX_CACHE_HEAP.with(Cell::get) != heap_identity {
        return;
    }
    match scan {
        neovm_value::tagged::gc::CacheRootScan::Collection => {
            // Every completed collection must have included us. A repeated
            // seed in this same collection also preserves the warm entries.
            REGEX_CACHE_COLLECTION_EPOCH.with(|epoch| {
                if epoch.get() != Some(collection_epoch)
                    && epoch.get() != Some(collection_epoch + 1)
                {
                    clear_regex_caches();
                }
                epoch.set(Some(collection_epoch + 1));
            });
        }
        neovm_value::tagged::gc::CacheRootScan::Parked => {
            // A publication preserves roots without advancing a collection stamp.
            activate_regex_thread_locals(heap_identity, collection_epoch, false);
        }
        neovm_value::tagged::gc::CacheRootScan::Snapshot {
            collection_in_progress,
            ..
        } => {
            activate_regex_thread_locals(heap_identity, collection_epoch, collection_in_progress);
        }
    }
    fn syntax_root(roots: &mut Vec<neovm_value::value::Value>, key: Option<SyntaxCacheKey>) {
        if let Some(SyntaxCacheKey::Table { id, .. }) = key {
            roots.push(unsafe {
                /* SAFETY: real Value word */
                neovm_value::value::Value::from_bits(id)
            });
        }
    }
    SEARCH_PATTERN_CACHE.with(|cache| {
        for entry in cache.borrow().iter() {
            syntax_root(roots, entry.syntax_key());
            if let CompiledSearchPattern::Emacs(pattern) = entry.value() {
                roots.extend(
                    pattern
                        .translate
                        .as_ref()
                        .and_then(CaseTranslation::gc_root),
                );
            }
        }
    });
    LISP_REGEX_PATTERN_CACHE.with(|cache| {
        for entry in cache.borrow().iter() {
            syntax_root(roots, entry.syntax_key());
            roots.extend(
                entry
                    .value()
                    .translate
                    .as_ref()
                    .and_then(CaseTranslation::gc_root),
            );
        }
    });
    LITERAL_TRT_CACHE.with(|cache| {
        if let Some((_, translation)) = cache.borrow().as_ref() {
            roots.extend(translation.gc_root());
        }
    });
}

// ---------------------------------------------------------------------------
// MatchData
// ---------------------------------------------------------------------------

/// Match data from the last successful search.
#[derive(Clone, Debug)]
pub struct MatchData {
    kind: MatchDataKind,
    /// Debug-only stats: bit N set once group N returned Some to a reader.
    /// Sizes the DISTINCT conversion demand for the lazy-match-data
    /// question (see `match_stats`); absent from optimized builds.
    #[cfg(debug_assertions)]
    read_mask: std::cell::Cell<u64>,
}

/// Lisp-visible provenance of published match positions.
///
/// Keep buffer identity attached to the buffer variant so callers cannot
/// represent the impossible combination "buffer match with no buffer ID" by
/// pairing a boolean with an `Option<BufferId>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumIs)]
#[doc(hidden)]
pub enum MatchDataSource {
    String,
    Buffer(BufferId),
}

/// Published match provenance and coordinates.
///
/// Raw regexp-engine byte registers deliberately have no variant here: every
/// value that can enter evaluator state is already in Lisp-visible character
/// coordinates for its source.
#[derive(Clone, Debug)]
enum MatchDataKind {
    /// GNU uses `last_thing_searched = Qt` for string match data.  A searched
    /// string object is available after `string-match`, but not after
    /// `set-match-data` restores an integer list saved by `match-data`.
    StringChars {
        groups: smallvec::SmallVec<[Option<StringMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY]>,
        searched: Option<SearchedString>,
    },
    /// Published Lisp positions retained in place across a failed string
    /// search. Provenance determines how extraction interprets the numbers.
    LispRegisters {
        source: LispRegisterSource,
        groups: smallvec::SmallVec<[Option<LispCharMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY]>,
    },
}

/// GNU retains register numbers when a failed string search changes
/// `last_thing_searched` from a buffer to `Qt` (search.c:422-427).
#[derive(Clone, Copy, Debug)]
enum LispRegisterSource {
    Buffer(BufferId),
    RetainedString,
}

/// Private, zero-based Emacs-byte ranges returned by the regexp engine.
///
/// Keeping this outside `MatchDataKind` makes it impossible to publish raw
/// registers accidentally.  It is consumed by a source-specific conversion
/// before a search success crosses the regex module's interface.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
struct EngineMatchData {
    groups: smallvec::SmallVec<[Option<EmacsByteRange>; GNU_SEARCH_REGS_BASE_CAPACITY]>,
}

/// The engine registers of a buffer search, held by the caller across the
/// search and its commit: the `_into` search entry points fill it and
/// return only where point goes, and [`Self::publish_buffer_into`] writes it
/// into the evaluator's match data in place -- GNU's global `search_regs`,
/// without the ~180-byte result a by-value search success copied at every
/// hop between the matcher and the match-data slot.
#[cfg(not(feature = "test-support"))]
#[doc(hidden)]
pub struct SearchRegisters(SearchRegistersKind);
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub struct SearchRegisters(pub SearchRegistersKind);

#[cfg_attr(feature = "test-support", visibility::make(pub))]
enum SearchRegistersKind {
    /// Registers as buffer byte ranges: a literal search, the zero-count
    /// match, and every regexp search with the U2.8 knob off.
    Groups(EngineMatchData),
    /// The regexp engine's registers, moved in untouched, and the buffer
    /// byte position their offsets count from. Publishing converts them to
    /// Lisp positions in one pass (U2.8), where the byte-range form walked
    /// them twice: into byte ranges here, then into positions at publish.
    Engine {
        regs: MatchRegisters,
        base: EmacsBytePos,
    },
}

impl Default for SearchRegisters {
    fn default() -> Self {
        Self(SearchRegistersKind::Groups(EngineMatchData::default()))
    }
}

impl SearchRegisters {
    /// An empty match at POS and no other register: GNU `search_buffer`'s
    /// `set_search_regs (pos_byte, 0)` for a search made zero times.
    #[doc(hidden)]
    pub fn empty_match_at(pos: EmacsBytePos) -> Self {
        Self(SearchRegistersKind::Groups(EngineMatchData::single(
            EmacsByteRange::new(pos, pos),
        )))
    }

    /// A literal match: one register, GNU's padded register count.
    fn set_single_group(&mut self, range: EmacsByteRange) {
        match &mut self.0 {
            SearchRegistersKind::Groups(groups) => groups.set_single_group(range),
            SearchRegistersKind::Engine { .. } => {
                self.0 = SearchRegistersKind::Groups(EngineMatchData::single(range));
            }
        }
    }

    /// Prepare engine-register storage in place so an anchored match writes
    /// registers directly without copying a `MatchRegisters` by value.
    #[inline]
    fn prepare_engine_registers_mut(&mut self) -> &mut MatchRegisters {
        if !matches!(self.0, SearchRegistersKind::Engine { .. }) {
            self.0 = SearchRegistersKind::Engine {
                regs: MatchRegisters::default(),
                base: EmacsBytePos::new(0),
            };
        }
        match &mut self.0 {
            SearchRegistersKind::Engine { regs, .. } => regs,
            SearchRegistersKind::Groups(_) => unreachable!(),
        }
    }

    /// Commit `base` for registers already written into [`Self::prepare_engine_registers_mut`].
    #[inline]
    fn finish_engine_registers(&mut self, base: EmacsBytePos) {
        if neovm_value::builtin_frontend::builtin_frontend_on() {
            if let SearchRegistersKind::Engine {
                base: stored_base, ..
            } = &mut self.0
            {
                *stored_base = base;
            }
        } else if let SearchRegistersKind::Engine { regs, .. } = &self.0 {
            self.0 =
                SearchRegistersKind::Groups(buffer_engine_match_data_from_registers(regs, base));
        }
    }

    /// Take a buffer regexp search's registers, found in text starting at
    /// buffer byte `base`, and answer where the match's group 0 lies.
    fn set_engine_registers(&mut self, regs: MatchRegisters, base: EmacsBytePos) -> EmacsByteRange {
        let group0 = regs
            .group_range(0)
            .expect("successful regexp search populates group 0")
            .to_buffer_byte_range(base);
        self.0 = if neovm_value::builtin_frontend::builtin_frontend_on() {
            SearchRegistersKind::Engine { regs, base }
        } else {
            SearchRegistersKind::Groups(buffer_engine_match_data_from_registers(&regs, base))
        };
        group0
    }

    /// These registers as byte ranges, for a caller that publishes a
    /// [`BufferSearchSuccess`].
    fn into_engine_match_data(self) -> EngineMatchData {
        match self.0 {
            SearchRegistersKind::Groups(groups) => groups,
            SearchRegistersKind::Engine { regs, base } => {
                buffer_engine_match_data_from_registers(&regs, base)
            }
        }
    }

    /// Publish these registers, in Lisp character positions of BUF, as the
    /// match data in TARGET, reusing TARGET's register storage when it
    /// already holds Lisp registers, including those retained by a failed
    /// string search.
    #[doc(hidden)]
    pub fn publish_buffer_into(&self, buf: &Buffer, target: &mut Option<MatchData>) {
        if let Some(match_data) = target
            && let MatchDataKind::LispRegisters { source, groups } = &mut match_data.kind
        {
            *source = LispRegisterSource::Buffer(buf.id());
            groups.clear();
            self.fill_buffer_groups(buf, groups);
            #[cfg(debug_assertions)]
            {
                match_data.read_mask = Default::default();
            }
            return;
        }
        let mut groups = smallvec::SmallVec::new();
        self.fill_buffer_groups(buf, &mut groups);
        *target = Some(MatchData {
            kind: MatchDataKind::LispRegisters {
                source: LispRegisterSource::Buffer(buf.id()),
                groups,
            },
            #[cfg(debug_assertions)]
            read_mask: Default::default(),
        });
    }

    fn fill_buffer_groups(
        &self,
        buf: &Buffer,
        groups: &mut smallvec::SmallVec<
            [Option<LispCharMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY],
        >,
    ) {
        match &self.0 {
            SearchRegistersKind::Groups(engine_match) => {
                engine_match.fill_buffer_groups(buf, groups)
            }
            SearchRegistersKind::Engine { regs, base } => {
                fill_buffer_groups_from_registers(buf, regs, *base, groups)
            }
        }
    }
}

impl SearchRegisters {
    /// Publish a string search's registers (filled by
    /// [`string_search_compiled_into`]) as match data over SEARCHED, in
    /// place when TARGET already holds string match data, and answer where
    /// the match starts: what `string-match` returns. `None` for TARGET
    /// (INHIBIT-MODIFY, `inhibit-changing-match-data`) publishes nothing.
    #[doc(hidden)]
    pub fn publish_string_into(
        &self,
        searched: SearchedString,
        target: Option<&mut Option<MatchData>>,
    ) -> GnuStringCharPos {
        let SearchRegistersKind::Engine { regs, base } = &self.0 else {
            unreachable!("a string search fills engine registers");
        };
        debug_assert_eq!(
            *base,
            EmacsBytePos::new(0),
            "string registers count from the string's start"
        );
        let string = searched.as_lisp_string();
        let identity = string
            .is_some_and(|string| !string.is_multibyte() || string.schars() == string.sbytes());
        // Engine byte registers are nonnegative indexes into initialized data,
        // whose length fits ptrdiff_t. This identity route changes no encoding.
        let to_char = |byte: usize| {
            if identity {
                GnuStringCharPos::new(byte as i64)
            } else {
                searched_byte_to_gnu_char(&searched, byte)
            }
        };
        let group0_start = regs
            .group_range(0)
            .expect("successful string regexp search populates group 0")
            .start();
        let Some(target) = target else {
            return to_char(group0_start);
        };
        let fill = |groups: &mut smallvec::SmallVec<
            [Option<StringMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY],
        >| {
            let capacity = gnu_search_regs_capacity(regs.num_regs());
            groups.reserve(capacity);
            for range in regs.iter_groups() {
                groups.push(range.map(|range| {
                    StringMatchRange::new(to_char(range.start()), to_char(range.end()))
                }));
            }
            groups.resize(groups.len().max(capacity), None);
        };
        // GNU search.c:430-439 converts registers before converting VAL again.
        // The shared cache makes this order observable for supplied counts.
        if let Some(data) = target
            && let MatchDataKind::StringChars {
                groups,
                searched: previous,
            } = &mut data.kind
        {
            groups.clear();
            fill(groups);
            let start = to_char(group0_start);
            *previous = Some(searched);
            #[cfg(debug_assertions)]
            {
                data.read_mask = Default::default();
            }
            return start;
        }
        let mut groups = smallvec::SmallVec::new();
        fill(&mut groups);
        let start = to_char(group0_start);
        *target = Some(MatchData {
            kind: MatchDataKind::StringChars {
                groups,
                searched: Some(searched),
            },
            #[cfg(debug_assertions)]
            read_mask: Default::default(),
        });
        start
    }
}

/// Compile PATTERN for a search over STRING, through the pattern cache,
/// exactly as `string_search_full_with_case_fold_source_lisp_pattern_posix_
/// syntax` compiles it: SYNTAX supplies only the cache key (the current
/// buffer's syntax table) and the table a `[[:word:]]` fastmap is baked
/// against.
#[doc(hidden)]
pub fn compile_string_search_pattern(
    pattern: &LispString,
    string: &LispString,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    syntax: &dyn SyntaxLookup,
) -> Result<Rc<CompiledPattern>, String> {
    compile_string_search_pattern_with_whitespace(
        pattern,
        string,
        case_fold,
        posix,
        translation_table,
        None,
        syntax,
    )
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn compile_string_search_pattern_with_whitespace(
    pattern: &LispString,
    string: &LispString,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    whitespace_regexp: Option<&[u8]>,
    syntax: &dyn SyntaxLookup,
) -> Result<Rc<CompiledPattern>, String> {
    compile_lisp_pattern_with_posix_translation_and_whitespace(
        pattern,
        case_fold,
        posix,
        string.is_multibyte(),
        translation_table,
        whitespace_regexp,
        syntax,
    )
}

/// `string-match`'s search for a pattern the caller compiled
/// ([`compile_string_search_pattern`]): the matcher run of
/// `string_search_full_with_case_fold_source_lisp_pattern_posix_syntax`,
/// its registers left in OUT for [`SearchRegisters::publish_string_into`].
#[doc(hidden)]
pub fn string_search_compiled_into(
    compiled: &CompiledPattern,
    string: &LispString,
    start: usize,
    syntax: &dyn SyntaxLookup,
    out: &mut SearchRegisters,
) -> Result<bool, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    string_search_compiled_into_with_quit(compiled, string, start, syntax, out, &mut quit_ctrl)
}

#[doc(hidden)]
pub fn string_search_compiled_into_with_quit(
    compiled: &CompiledPattern,
    string: &LispString,
    start: usize,
    syntax: &dyn SyntaxLookup,
    out: &mut SearchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<bool, String> {
    if start > string.byte_len() {
        return Ok(false);
    }
    let text_bytes = string.as_bytes();
    let range = (text_bytes.len() - start) as isize;
    if let Some((_pos, regs)) = regex_emacs::re_search_with_quit(
        compiled,
        text_bytes,
        start,
        range,
        syntax,
        STRING_MATCH_AT_DOT_UNREACHABLE,
        quit_ctrl,
    ) {
        out.0 = SearchRegistersKind::Engine {
            regs,
            base: EmacsBytePos::new(0),
        };
        Ok(true)
    } else if regex_emacs::take_matcher_overflow() {
        Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string())
    } else {
        Ok(false)
    }
}

/// [`EngineMatchData::fill_buffer_groups`] of
/// [`buffer_engine_match_data_from_registers`]`(REGS, BASE)`, in one pass:
/// each participating register pair converted straight to Lisp positions of
/// BUF, then GNU's padding of unset registers.
fn fill_buffer_groups_from_registers(
    buf: &Buffer,
    regs: &MatchRegisters,
    base: EmacsBytePos,
    groups: &mut smallvec::SmallVec<[Option<LispCharMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY]>,
) {
    let num_regs = regs.num_regs();
    let capacity = gnu_search_regs_capacity(num_regs);
    groups.reserve(capacity);
    #[cfg(debug_assertions)]
    match_stats::count_publish(&buffer_engine_match_data_from_registers(regs, base).groups);
    // As `EngineMatchData::fill_buffer_groups`: one `Z == Z_BYTE` test for
    // the whole set.
    if let Some(end) = buf.text_single_byte_chars_end() {
        for range in regs.iter_groups() {
            groups.push(range.map(|range| {
                let byte_range = range.to_buffer_byte_range(base);
                LispCharMatchRange::new(
                    LispMatchPosition::from_char_pos(end.byte_to_char_pos(byte_range.start())),
                    LispMatchPosition::from_char_pos(end.byte_to_char_pos(byte_range.end())),
                )
            }));
        }
    } else {
        for range in regs.iter_groups() {
            groups.push(range.map(|range| {
                let byte_range = range.to_buffer_byte_range(base);
                LispCharMatchRange::new(
                    LispMatchPosition::from_buffer_position(
                        buf.emacs_byte_pos_to_lisp_char_pos(byte_range.start()),
                    ),
                    LispMatchPosition::from_buffer_position(
                        buf.emacs_byte_pos_to_lisp_char_pos(byte_range.end()),
                    ),
                )
            }));
        }
    }
    groups.resize(groups.len().max(capacity), None);
}

/// Published buffer match registers bound to their owning [`BufferId`] by
/// construction. Kept private so [`BufferSearchSuccess::into_parts`] cannot
/// observe a non-buffer source.
#[derive(Clone, Debug)]
struct BufferMatchData {
    buffer_id: BufferId,
    groups: smallvec::SmallVec<[Option<LispCharMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY]>,
}

/// A successful buffer search ready to commit to evaluator state.
///
/// Construction consumes private engine registers and publishes them against
/// the still-unchanged buffer, so callers can move point and store match data
/// without knowing any coordinate-conversion rules.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct BufferSearchSuccess {
    point: EmacsBytePos,
    match_data: BufferMatchData,
}

/// A successful byte match awaiting optional string-register publication.
/// Predicate callers consume only the signed return position; stateful callers
/// publish registers first. No callback or GC boundary may outlive the source.
/// Threading: this carrier retains a mutator-owned searched Value and is confined.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct StringSearchSuccess {
    byte_start: EmacsBytePos,
    bytes: EngineMatchData,
    searched: SearchedString,
    _mutator: std::marker::PhantomData<*const ()>,
}

/// GNU string match registers are signed and need not be ordered after
/// a declared SCHARS/SBYTES conversion. They are not substring bounds.
/// Threading: numeric metadata only, with no Lisp state or heap borrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StringMatchRange {
    start: GnuStringCharPos,
    end: GnuStringCharPos,
}

impl StringMatchRange {
    fn new(start: GnuStringCharPos, end: GnuStringCharPos) -> Self {
        Self { start, end }
    }

    fn from_char_range(range: CharRange) -> Option<Self> {
        Self::try_from(range).ok()
    }

    fn checked_char_range(self) -> Option<CharRange> {
        CharRange::try_from(self).ok()
    }

    fn lisp_endpoints(self) -> Option<LispMatchEndpoints> {
        (self.start.get() >= 0).then(|| LispMatchEndpoints {
            start: self.start.get(),
            end: self.end.get(),
        })
    }
}

/// A signed register pair that cannot be used as substring bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
enum StringMatchRangeError {
    #[error(transparent)]
    Position(#[from] neovm_value::heap_types::GnuStringCharPosError),
    #[error("String match endpoints are reversed")]
    Reversed,
}

impl TryFrom<CharRange> for StringMatchRange {
    type Error = neovm_value::heap_types::GnuStringCharPosError;
    fn try_from(range: CharRange) -> Result<Self, Self::Error> {
        Ok(Self::new(
            GnuStringCharPos::try_from(range.start())?,
            GnuStringCharPos::try_from(range.end())?,
        ))
    }
}

impl TryFrom<StringMatchRange> for CharRange {
    type Error = StringMatchRangeError;
    fn try_from(range: StringMatchRange) -> Result<Self, Self::Error> {
        let start = CharPos0::try_from(range.start)?;
        let end = CharPos0::try_from(range.end)?;
        if start > end {
            return Err(StringMatchRangeError::Reversed);
        }
        Ok(CharRange::new(start, end))
    }
}
static_assertions::assert_impl_all!(StringMatchRangeError: Send, Sync);

/// Lisp-visible match endpoints. Buffer origins remain one-based; string
/// origins remain zero-based signed GNU registers. Only start<0 means unset.
/// Threading: immutable numeric metadata, containing no Lisp state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct LispMatchEndpoints {
    start: i64,
    end: i64,
}

impl LispMatchEndpoints {
    #[doc(hidden)]
    pub fn start(self) -> i64 {
        self.start
    }
    #[doc(hidden)]
    pub fn end(self) -> i64 {
        self.end
    }
}

/// Saved string registers contain no searched source Value or property table.
/// GNU unwind restoration keeps signed metadata independently of Lisp parsing.
/// Threading: owned numeric metadata only; no Lisp state or callback lifetime.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct StringMatchRegisterSnapshot {
    groups: smallvec::SmallVec<[Option<StringMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY]>,
}
static_assertions::assert_impl_all!(StringMatchRegisterSnapshot: Send, Sync);
static_assertions::assert_impl_all!(StringMatchRange: Send, Sync);
static_assertions::assert_impl_all!(LispMatchEndpoints: Send, Sync);

/// Convert only a byte position produced within the searched payload. All
/// payload lengths fit GNU ptrdiff_t; owned/mapped bytes never exceed isizeMAX.
fn searched_byte_to_gnu_char(searched: &SearchedString, byte: usize) -> GnuStringCharPos {
    match searched {
        SearchedString::Heap(value) => {
            let string = value
                .as_lisp_string()
                .expect("searched heap string remains rooted");
            neovm_value::string_pos_cache::string_byte_to_gnu_char(*value, string, byte)
        }
        SearchedString::Owned(string) => string.byte_to_gnu_char_pos(byte),
    }
}

/// A character position as stored in Lisp-visible buffer match registers.
///
/// Successful buffer searches produce ordinary 1-based buffer positions, but
/// `match-data--translate` may subsequently move them to zero.  Keeping this
/// distinct from both `LispCharPos1` and zero-based string `CharPos0` prevents
/// either coordinate convention from silently clamping or reinterpreting it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct LispMatchPosition(usize);

impl LispMatchPosition {
    #[doc(hidden)]
    pub const fn new(position: usize) -> Self {
        Self(position)
    }

    #[doc(hidden)]
    pub const fn get(self) -> usize {
        self.0
    }

    pub(crate) const fn from_char_pos(position: CharPos0) -> Self {
        Self(position.get() + 1)
    }

    pub(crate) fn from_buffer_position(position: LispCharPos1) -> Self {
        Self(
            usize::try_from(position.as_i64())
                .expect("a buffer match position is nonnegative and fits usize"),
        )
    }

    pub(crate) const fn zero_based(self) -> CharPos0 {
        CharPos0::new(self.0.saturating_sub(1))
    }

    const fn translate_saturating(self, delta: i64) -> Self {
        if delta >= 0 {
            Self(self.0.saturating_add(delta as usize))
        } else {
            Self(self.0.saturating_sub(delta.unsigned_abs() as usize))
        }
    }
}

/// A 1-based buffer match register pair stored in `MatchDataKind::LispRegisters`.
///
/// Distinct from 0-based string [`CharRange`], haystack-relative byte
/// [`SliceByteRange`], and buffer-absolute [`EmacsByteRange`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct LispCharMatchRange {
    start: LispMatchPosition,
    end: LispMatchPosition,
}

impl LispCharMatchRange {
    #[doc(hidden)]
    pub const fn new(start: LispMatchPosition, end: LispMatchPosition) -> Self {
        Self { start, end }
    }

    #[doc(hidden)]
    pub const fn start(self) -> LispMatchPosition {
        self.start
    }

    #[doc(hidden)]
    pub const fn end(self) -> LispMatchPosition {
        self.end
    }

    pub(crate) const fn zero_based(self) -> CharRange {
        CharRange::new(self.start.zero_based(), self.end.zero_based())
    }

    /// Reinterpret a 1-based buffer register pair verbatim as 0-based string
    /// indices (GNU `src/search.c:422-427`, `2396`).
    pub(crate) const fn raw_as_char_range(self) -> CharRange {
        CharRange::new(
            CharPos0::new(self.start.get()),
            CharPos0::new(self.end.get()),
        )
    }

    const fn translate_saturating(self, delta: i64) -> Self {
        Self {
            start: self.start.translate_saturating(delta),
            end: self.end.translate_saturating(delta),
        }
    }
}

/// Zero-based Emacs-byte range relative to a searched slice (string payload,
/// literal haystack window, or regexp engine haystack starting at `base`).
///
/// Converting to buffer-absolute [`EmacsByteRange`] requires supplying the
/// haystack's starting [`EmacsBytePos`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SliceByteRange {
    start: usize,
    end: usize,
}

impl SliceByteRange {
    #[doc(hidden)]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    #[doc(hidden)]
    pub const fn start(self) -> usize {
        self.start
    }

    #[doc(hidden)]
    pub const fn end(self) -> usize {
        self.end
    }

    #[doc(hidden)]
    pub const fn as_range(self) -> std::ops::Range<usize> {
        self.start..self.end
    }

    /// Shift a sub-slice match into the enclosing slice's byte coordinates.
    #[doc(hidden)]
    pub const fn shift(self, delta: usize) -> Self {
        Self {
            start: self.start + delta,
            end: self.end + delta,
        }
    }

    /// Rebase a haystack-relative byte range into buffer-absolute Emacs-byte
    /// coordinates by adding the haystack's starting [`EmacsBytePos`].
    #[doc(hidden)]
    pub const fn to_buffer_byte_range(self, base: EmacsBytePos) -> EmacsByteRange {
        EmacsByteRange::new(
            EmacsBytePos::new(self.start + base.get()),
            EmacsBytePos::new(self.end + base.get()),
        )
    }

    const fn to_string_byte_range(self) -> EmacsByteRange {
        self.to_buffer_byte_range(EmacsBytePos::new(0))
    }
}

fn translate_usize_saturating(pos: usize, delta: i64) -> usize {
    if delta >= 0 {
        pos.saturating_add(delta as usize)
    } else {
        pos.saturating_sub(delta.unsigned_abs() as usize)
    }
}

/// Apply GNU `update_search_regs` (`src/search.c:3115-3145`) to one Lisp-visible
/// register pair for a replacement of `[old_start, old_end)` that now ends at
/// `new_end`.
fn update_register_pair(
    start: usize,
    end: usize,
    old_start: i64,
    old_end: i64,
    new_end: i64,
) -> (usize, usize) {
    let change = new_end - old_end;
    let start = start as i64;
    let start = if start <= old_start {
        start
    } else if start >= old_end {
        start + change
    } else {
        old_start
    };
    let end = end as i64;
    let end = if end >= old_end {
        end + change
    } else if end > old_start {
        old_start
    } else {
        end
    };
    (
        usize::try_from(start).unwrap_or(0),
        usize::try_from(end).unwrap_or(0),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchedString {
    Heap(neovm_value::value::Value),
    Owned(LispString),
}

impl SearchedString {
    #[doc(hidden)]
    pub fn as_lisp_string(&self) -> Option<&LispString> {
        match self {
            Self::Heap(val) => val.as_lisp_string(),
            Self::Owned(text) => Some(text),
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn to_owned(&self) -> String {
        let Some(string) = self.as_lisp_string() else {
            return String::new();
        };
        string
            .as_utf8_str()
            .map(str::to_owned)
            .unwrap_or_else(|| String::from_utf8_lossy(string.as_bytes()).into_owned())
    }
}

pub fn char_pos_to_byte_lisp_string(
    s: &neovm_value::heap_types::LispString,
    char_pos: usize,
) -> usize {
    s.char_to_byte_pos(char_pos)
}

impl MatchData {
    #[doc(hidden)]
    pub fn string_register_snapshot(&self) -> Option<StringMatchRegisterSnapshot> {
        match &self.kind {
            MatchDataKind::StringChars { groups, .. } => Some(StringMatchRegisterSnapshot {
                groups: groups.clone(),
            }),
            MatchDataKind::LispRegisters { .. } => None,
        }
    }

    #[doc(hidden)]
    pub fn from_string_register_snapshot(snapshot: StringMatchRegisterSnapshot) -> Self {
        Self {
            kind: MatchDataKind::StringChars {
                groups: snapshot.groups,
                searched: None,
            },
            #[cfg(debug_assertions)]
            read_mask: Default::default(),
        }
    }

    #[doc(hidden)]
    pub fn string(groups: Vec<Option<CharRange>>, searched: Option<SearchedString>) -> Self {
        Self {
            kind: MatchDataKind::StringChars {
                groups: groups
                    .into_iter()
                    .map(|group| group.and_then(StringMatchRange::from_char_range))
                    .collect(),
                searched,
            },
            #[cfg(debug_assertions)]
            read_mask: Default::default(),
        }
    }

    #[doc(hidden)]
    pub fn buffer_lisp_chars(groups: Vec<Option<LispCharMatchRange>>, buffer_id: BufferId) -> Self {
        Self {
            kind: MatchDataKind::LispRegisters {
                source: LispRegisterSource::Buffer(buffer_id),
                groups: groups.into_iter().collect(),
            },
            #[cfg(debug_assertions)]
            read_mask: Default::default(),
        }
    }

    #[doc(hidden)]
    pub fn searched_string(&self) -> Option<&SearchedString> {
        match &self.kind {
            MatchDataKind::StringChars { searched, .. } => searched.as_ref(),
            MatchDataKind::LispRegisters { .. } => None,
        }
    }

    #[doc(hidden)]
    pub fn source(&self) -> MatchDataSource {
        match self.kind {
            MatchDataKind::StringChars { .. } => MatchDataSource::String,
            MatchDataKind::LispRegisters { source, .. } => match source {
                LispRegisterSource::Buffer(id) => MatchDataSource::Buffer(id),
                LispRegisterSource::RetainedString => MatchDataSource::String,
            },
        }
    }

    /// A failed string search changes GNU's `last_thing_searched` to `Qt`
    /// while retaining the register numbers (search.c:422-427). The old
    /// buffer positions now name string indices; do not subtract one.
    #[doc(hidden)]
    pub fn record_failed_string_search(&mut self) {
        match &mut self.kind {
            MatchDataKind::StringChars { searched, .. } => *searched = None,
            MatchDataKind::LispRegisters { source, .. } => {
                *source = LispRegisterSource::RetainedString;
            }
        }
    }

    #[doc(hidden)]
    pub fn group_count(&self) -> usize {
        match &self.kind {
            MatchDataKind::StringChars { groups, .. } => groups.len(),
            MatchDataKind::LispRegisters { groups, .. } => groups.len(),
        }
    }

    /// Return group `index` as a 1-based buffer register pair.
    ///
    /// GNU's `Freplace_match` (`src/search.c:2396`) and `match-string` with nil
    /// `STRING` read whatever numbers live in `search_regs` as 1-based buffer
    /// positions even when installed by `set-match-data` from plain integers
    /// (which carry no buffer marker and therefore reside in `StringChars`).
    #[doc(hidden)]
    pub fn buffer_group(&self, index: usize) -> Option<LispCharMatchRange> {
        #[cfg(debug_assertions)]
        match_stats::count_group_read(index);
        let result = match &self.kind {
            MatchDataKind::LispRegisters { groups, .. } => groups.get(index).copied().flatten(),
            MatchDataKind::StringChars { groups, .. } => groups
                .get(index)
                .copied()
                .flatten()
                .and_then(StringMatchRange::checked_char_range)
                .map(|range| {
                    LispCharMatchRange::new(
                        LispMatchPosition::new(range.start().get()),
                        LispMatchPosition::new(range.end().get()),
                    )
                }),
        };
        #[cfg(debug_assertions)]
        if result.is_some() {
            match_stats::count_first_some_read(&self.read_mask, index);
        }
        result
    }

    /// True when group `index` is Lisp-visible (`start >= 0`) but has signed
    /// endpoints that cannot be checked as an ordered non-negative [`CharRange`]
    /// (e.g. negative end or reversed bounds from a supplied-count string).
    #[doc(hidden)]
    pub fn has_unchecked_signed_group(&self, index: usize) -> bool {
        match &self.kind {
            MatchDataKind::StringChars { groups, .. } => {
                groups.get(index).copied().flatten().is_some_and(|range| {
                    range.lisp_endpoints().is_some() && range.checked_char_range().is_none()
                })
            }
            MatchDataKind::LispRegisters { .. } => false,
        }
    }

    /// GNU match_limit/Fmatch_data filter only the signed start register.
    /// A negative end or reversed endpoints still belong to a matched group.
    ///
    /// This is the sole Lisp-boundary accessor that erases the buffer-vs-string
    /// coordinate base into raw Lisp fixnum endpoints.
    #[doc(hidden)]
    pub fn lisp_group(&self, index: usize) -> Option<LispMatchEndpoints> {
        #[cfg(debug_assertions)]
        match_stats::count_group_read(index);
        let result = match &self.kind {
            MatchDataKind::StringChars { groups, .. } => groups
                .get(index)
                .copied()
                .flatten()
                .and_then(StringMatchRange::lisp_endpoints),
            MatchDataKind::LispRegisters { groups, .. } => groups
                .get(index)
                .copied()
                .flatten()
                .map(|range| LispMatchEndpoints {
                    start: range.start.get() as i64,
                    end: range.end.get() as i64,
                }),
        };
        #[cfg(debug_assertions)]
        if result.is_some() {
            match_stats::count_first_some_read(&self.read_mask, index);
        }
        result
    }

    /// Return a group's endpoints as zero-based character offsets into its
    /// source text, regardless of the Lisp-visible coordinate convention.
    ///
    /// String registers are already zero-based. Buffer registers are stored as
    /// one-based Lisp positions and are converted here, keeping that convention
    /// out of replacement and extraction code.
    #[doc(hidden)]
    pub fn group_zero_based_char_range(&self, index: usize) -> Option<CharRange> {
        match &self.kind {
            MatchDataKind::StringChars { groups, .. } => groups
                .get(index)
                .copied()
                .flatten()
                .and_then(StringMatchRange::checked_char_range),
            MatchDataKind::LispRegisters { source, groups } => groups
                .get(index)
                .copied()
                .flatten()
                .map(|range| match source {
                    LispRegisterSource::Buffer(_) => range.zero_based(),
                    LispRegisterSource::RetainedString => range.raw_as_char_range(),
                }),
        }
    }

    /// Reinterpret match registers as 0-based string indices for `replace-match`
    /// with an explicit `STRING` argument (GNU `src/search.c:2396`).
    #[doc(hidden)]
    pub fn reinterpreted_as_string(&self) -> Self {
        match &self.kind {
            MatchDataKind::StringChars { .. } => self.clone(),
            MatchDataKind::LispRegisters { groups, .. } => Self {
                kind: MatchDataKind::StringChars {
                    groups: groups
                        .iter()
                        .copied()
                        .map(|group| {
                            group.and_then(|range| {
                                StringMatchRange::from_char_range(range.raw_as_char_range())
                            })
                        })
                        .collect(),
                    searched: None,
                },
                #[cfg(debug_assertions)]
                read_mask: Default::default(),
            },
        }
    }

    /// Re-base buffer match registers onto a materialized group-0 slice starting
    /// at `group0_start`, yielding 0-based `StringChars` offsets into `source`.
    #[doc(hidden)]
    pub fn rebased_onto_group0(
        &self,
        group0_start: LispMatchPosition,
        source: SearchedString,
    ) -> Self {
        let base = group0_start.get();
        let groups = match &self.kind {
            MatchDataKind::LispRegisters { groups, .. } => groups
                .iter()
                .copied()
                .map(|group| {
                    group.and_then(|range| {
                        StringMatchRange::from_char_range(CharRange::new(
                            CharPos0::new(range.start().get().saturating_sub(base)),
                            CharPos0::new(range.end().get().saturating_sub(base)),
                        ))
                    })
                })
                .collect(),
            MatchDataKind::StringChars { groups, .. } => groups
                .iter()
                .copied()
                .map(|group| {
                    group
                        .and_then(StringMatchRange::checked_char_range)
                        .and_then(|range| {
                            StringMatchRange::from_char_range(CharRange::new(
                                CharPos0::new(range.start().get().saturating_sub(base)),
                                CharPos0::new(range.end().get().saturating_sub(base)),
                            ))
                        })
                })
                .collect(),
        };
        Self {
            kind: MatchDataKind::StringChars {
                groups,
                searched: Some(source),
            },
            #[cfg(debug_assertions)]
            read_mask: Default::default(),
        }
    }

    /// Translate match registers by `delta` onto a newly sliced searched string
    /// (for `replace-regexp-in-string`).
    #[doc(hidden)]
    pub fn translated_to_substring(&self, delta: i64, searched: SearchedString) -> Self {
        let groups = match &self.kind {
            MatchDataKind::StringChars { groups, .. } => groups
                .iter()
                .copied()
                .map(|group| {
                    group
                        .and_then(StringMatchRange::checked_char_range)
                        .and_then(|range| {
                            StringMatchRange::from_char_range(CharRange::new(
                                CharPos0::new(translate_usize_saturating(
                                    range.start().get(),
                                    delta,
                                )),
                                CharPos0::new(translate_usize_saturating(range.end().get(), delta)),
                            ))
                        })
                })
                .collect(),
            MatchDataKind::LispRegisters { groups, .. } => groups
                .iter()
                .copied()
                .map(|group| {
                    group.and_then(|range| {
                        StringMatchRange::from_char_range(
                            range.translate_saturating(delta).raw_as_char_range(),
                        )
                    })
                })
                .collect(),
        };
        Self {
            kind: MatchDataKind::StringChars {
                groups,
                searched: Some(searched),
            },
            #[cfg(debug_assertions)]
            read_mask: Default::default(),
        }
    }

    #[doc(hidden)]
    pub fn translate_positions(
        &mut self,
        delta: i64,
    ) -> Result<(), neovm_value::heap_types::GnuStringCharPosError> {
        match &mut self.kind {
            MatchDataKind::StringChars { groups, .. } => {
                for range in groups.iter_mut().flatten() {
                    if range.start.get() < 0 {
                        continue;
                    }
                    // GNU search.c:3073 explicitly applies max(0, position+N).
                    let shifted = |position: GnuStringCharPos| {
                        i64::try_from((position.get() as i128 + delta as i128).max(0))
                            .map(GnuStringCharPos::new)
                            .map_err(|_| neovm_value::heap_types::GnuStringCharPosError::TooLarge)
                    };
                    *range = StringMatchRange::new(shifted(range.start)?, shifted(range.end)?);
                }
            }
            MatchDataKind::LispRegisters { groups, .. } => {
                for range in groups.iter_mut().flatten() {
                    *range = range.translate_saturating(delta);
                }
            }
        }
        Ok(())
    }

    /// Update every group per GNU `update_search_regs` (`src/search.c:3115-3145`)
    /// after replacing buffer positions `[old_start, old_end)` so the replaced
    /// region now ends at `new_end`.
    ///
    /// Both variants are updated because `replace-match` with `STRING` nil edits
    /// the current buffer regardless of `last_thing_searched` — e.g. plain
    /// integers installed via `set-match-data` reside in `StringChars` yet still
    /// address buffer positions.
    #[doc(hidden)]
    pub fn update_search_regs(&mut self, old_start: i64, old_end: i64, new_end: i64) {
        match &mut self.kind {
            MatchDataKind::StringChars { groups, .. } => {
                for range in groups.iter_mut().flatten() {
                    if let Some(valid) = range.checked_char_range() {
                        let (start, end) = update_register_pair(
                            valid.start().get(),
                            valid.end().get(),
                            old_start,
                            old_end,
                            new_end,
                        );
                        if let Some(mapped) = StringMatchRange::from_char_range(CharRange::new(
                            CharPos0::new(start),
                            CharPos0::new(end),
                        )) {
                            *range = mapped;
                        }
                    }
                }
            }
            MatchDataKind::LispRegisters { groups, .. } => {
                for range in groups.iter_mut().flatten() {
                    let (start, end) = update_register_pair(
                        range.start().get(),
                        range.end().get(),
                        old_start,
                        old_end,
                        new_end,
                    );
                    *range = LispCharMatchRange::new(
                        LispMatchPosition::new(start),
                        LispMatchPosition::new(end),
                    );
                }
            }
        }
    }

    /// Shift registers by `delta` and clamp into the accessible buffer region
    /// `[begv, zv]` after before-change hooks moved the replacement range.
    #[doc(hidden)]
    pub fn rebase_buffer_registers(&mut self, delta: i64, begv: LispCharPos1, zv: LispCharPos1) {
        let begv = begv.to_one_based_usize();
        let zv = zv.to_one_based_usize();
        match &mut self.kind {
            MatchDataKind::StringChars { groups, .. } => {
                for range in groups.iter_mut().flatten() {
                    if let Some(valid) = range.checked_char_range() {
                        let start =
                            translate_usize_saturating(valid.start().get(), delta).clamp(begv, zv);
                        let end =
                            translate_usize_saturating(valid.end().get(), delta).clamp(start, zv);
                        if let Some(mapped) = StringMatchRange::from_char_range(CharRange::new(
                            CharPos0::new(start),
                            CharPos0::new(end),
                        )) {
                            *range = mapped;
                        }
                    }
                }
            }
            MatchDataKind::LispRegisters { groups, .. } => {
                for range in groups.iter_mut().flatten() {
                    let shifted = range.translate_saturating(delta);
                    let start = shifted.start().get().clamp(begv, zv);
                    let end = shifted.end().get().clamp(start, zv);
                    *range = LispCharMatchRange::new(
                        LispMatchPosition::new(start),
                        LispMatchPosition::new(end),
                    );
                }
            }
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn searched_string_text(&self) -> Option<String> {
        self.searched_string().map(SearchedString::to_owned)
    }
}

impl EngineMatchData {
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn from_emacs_byte_ranges(
        groups: smallvec::SmallVec<[Option<EmacsByteRange>; GNU_SEARCH_REGS_BASE_CAPACITY]>,
    ) -> Self {
        Self { groups }
    }

    fn single(range: EmacsByteRange) -> Self {
        let mut groups = smallvec::SmallVec::new();
        groups.push(Some(range));
        groups.extend(std::iter::repeat_with(|| None).take(GNU_SEARCH_REGS_BASE_CAPACITY - 1));
        Self { groups }
    }

    /// Fill a literal result directly into the caller's register storage.
    /// Keep GNU's padded register count and clear all captures from a prior
    /// result.
    fn set_single_group(&mut self, range: EmacsByteRange) {
        self.groups.clear();
        self.groups.push(Some(range));
        // Supply the complete padding length to SmallVec's bulk extension,
        // with a distinct iterator from the regexp converter's Clone helper.
        self.groups
            .extend(std::iter::repeat_with(|| None).take(GNU_SEARCH_REGS_BASE_CAPACITY - 1));
    }

    fn group(&self, index: usize) -> Option<EmacsByteRange> {
        self.groups.get(index).copied().flatten()
    }

    fn publish_string(self, searched_string: SearchedString) -> MatchData {
        crate::emacs_core::substrate_hooks::time_op(
            crate::emacs_core::substrate_hooks::TextPerfOp::RegexMatchDataChars,
            || {
                let string = searched_string.as_lisp_string();
                let identity = string.is_some_and(|string| {
                    !string.is_multibyte() || string.schars() == string.sbytes()
                });
                let to_char = |byte: usize| {
                    if identity {
                        GnuStringCharPos::new(byte as i64)
                    } else {
                        searched_byte_to_gnu_char(&searched_string, byte)
                    }
                };
                let groups = self
                    .groups
                    .into_iter()
                    .map(|range| {
                        range.map(|range| {
                            StringMatchRange::new(
                                to_char(range.start().get()),
                                to_char(range.end().get()),
                            )
                        })
                    })
                    .collect();
                MatchData {
                    kind: MatchDataKind::StringChars {
                        groups,
                        searched: Some(searched_string),
                    },
                    #[cfg(debug_assertions)]
                    read_mask: Default::default(),
                }
            },
        )
    }

    fn publish_buffer(&self, buf: &Buffer) -> MatchData {
        let mut groups = smallvec::SmallVec::<
            [Option<LispCharMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY],
        >::with_capacity(self.groups.len());
        self.fill_buffer_groups(buf, &mut groups);
        MatchData {
            kind: MatchDataKind::LispRegisters {
                source: LispRegisterSource::Buffer(buf.id()),
                groups,
            },
            #[cfg(debug_assertions)]
            read_mask: Default::default(),
        }
    }

    /// Append these registers to GROUPS in Lisp character positions of BUF.
    fn fill_buffer_groups(
        &self,
        buf: &Buffer,
        groups: &mut smallvec::SmallVec<
            [Option<LispCharMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY],
        >,
    ) {
        #[cfg(debug_assertions)]
        match_stats::count_publish(&self.groups);
        groups.reserve(self.groups.len());
        // GNU `search_buffer_re` converts each register with `BYTE_TO_CHAR`,
        // whose first test is `Z == Z_BYTE`. That test is made once for the
        // whole set here: where every character is one byte, a register's
        // Lisp position is its clamped byte position plus one.
        if let Some(end) = buf.text_single_byte_chars_end() {
            let lisp =
                |pos: EmacsBytePos| LispMatchPosition::from_char_pos(end.byte_to_char_pos(pos));
            for range in &self.groups {
                groups.push(range.map(|range| LispCharMatchRange {
                    start: lisp(range.start()),
                    end: lisp(range.end()),
                }));
            }
        } else {
            let lisp = |pos: EmacsBytePos| {
                LispMatchPosition::from_buffer_position(buf.emacs_byte_pos_to_lisp_char_pos(pos))
            };
            for range in &self.groups {
                groups.push(range.map(|range| LispCharMatchRange {
                    start: lisp(range.start()),
                    end: lisp(range.end()),
                }));
            }
        }
    }
}

impl BufferSearchSuccess {
    fn new(buf: &Buffer, point: EmacsBytePos, engine_match: EngineMatchData) -> Self {
        let mut groups = smallvec::SmallVec::<
            [Option<LispCharMatchRange>; GNU_SEARCH_REGS_BASE_CAPACITY],
        >::with_capacity(engine_match.groups.len());
        engine_match.fill_buffer_groups(buf, &mut groups);
        Self {
            point,
            match_data: BufferMatchData {
                buffer_id: buf.id(),
                groups,
            },
        }
    }

    #[doc(hidden)]
    pub fn into_parts(self) -> (BufferId, EmacsBytePos, MatchData) {
        let BufferMatchData { buffer_id, groups } = self.match_data;
        (
            buffer_id,
            self.point,
            MatchData {
                kind: MatchDataKind::LispRegisters {
                    source: LispRegisterSource::Buffer(buffer_id),
                    groups,
                },
                #[cfg(debug_assertions)]
                read_mask: Default::default(),
            },
        )
    }
}

impl StringSearchSuccess {
    fn from_byte_match(searched: SearchedString, bytes: EngineMatchData) -> Self {
        let byte_start = engine_match_byte_start(&bytes);
        Self {
            byte_start,
            bytes,
            searched,
            _mutator: std::marker::PhantomData,
        }
    }

    /// An inhibited search converts only its returned position, as GNU does.
    #[doc(hidden)]
    pub fn into_start(self) -> GnuStringCharPos {
        searched_byte_to_gnu_char(&self.searched, self.byte_start.get())
    }

    /// Publish registers first, then convert VAL again using the same source.
    #[doc(hidden)]
    pub fn into_parts(self) -> (GnuStringCharPos, MatchData) {
        let match_data = self.bytes.publish_string(self.searched);
        let start = searched_byte_to_gnu_char(
            match_data
                .searched_string()
                .expect("published string search retains its source"),
            self.byte_start.get(),
        );
        (start, match_data)
    }
}

// ---------------------------------------------------------------------------
// Emacs → Rust regex translation
// ---------------------------------------------------------------------------

#[cfg(test)]
/// Translate basic Emacs regex syntax to Rust regex syntax.
///
/// Key differences handled:
/// - Emacs `\(` `\)` for groups  →  Rust `(` `)`
/// - Emacs `\|` for alternation  →  Rust `|`
/// - Emacs `\{` `\}` for repetition  →  Rust `{` `}`
/// - Emacs `\1`..`\9` for back-references  →  not supported by `regex` crate,
///   but we translate the syntax anyway for completeness
/// - Emacs literal `(` `)` `{` `}` `|`  →  Rust `\(` `\)` `\{` `\}` `\|`
/// - Emacs `\w` (word char)  →  Rust `\w`
/// - Emacs `\W` (non-word char)  →  Rust `\W`
/// - Emacs `\b` (word boundary)  →  Rust `\b`
/// - Emacs `\B` (non-word boundary)  →  Rust `\B`
/// - Emacs `\s-` etc. (syntax classes)  →  simplified to `\s` (whitespace)
/// - Emacs `\<` `\>` (word boundaries)  →  Rust `\b`
/// - Emacs character classes inside `[...]` are kept as-is.
pub(crate) fn translate_emacs_regex(pattern: &str) -> String {
    fn next_char_at(s: &str, byte_idx: usize) -> Option<(char, usize)> {
        s.get(byte_idx..)
            .and_then(|tail| tail.chars().next().map(|ch| (ch, ch.len_utf8())))
    }

    fn push_rust_class_char(out: &mut String, ch: char) {
        match ch {
            '\\' => out.push_str("\\\\"),
            '[' => out.push_str("\\["),
            _ => out.push(ch),
        }
    }

    let mut out = String::with_capacity(pattern.len() + 8);
    let bytes = pattern.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_bracket = false;
    let mut bracket_negated = false;
    // Position in `out` where bracket content starts (after `[` / `[^`).
    // Used to detect empty classes after removing reversed ranges.
    let mut bracket_content_start: usize = 0;

    while i < len {
        let (ch, ch_len) = next_char_at(pattern, i).expect("byte index must be char boundary");

        // Non-ASCII literal bytes should be preserved as full UTF-8 scalar values.
        if !ch.is_ascii() {
            out.push(ch);
            i += ch_len;
            continue;
        }

        // Inside a character class [...], handle Emacs/Rust differences:
        //  - `\` is literal in Emacs and can still participate in ranges
        //  - Reversed ranges like `z-a` are empty in Emacs but error in Rust → remove
        //  - `]` at first position is literal in Emacs → escape it for Rust
        if in_bracket {
            if ch == ']' {
                in_bracket = false;
                if out.len() == bracket_content_start {
                    // Bracket has no content (all ranges were reversed/removed).
                    // [^] → matches anything, [] → matches nothing.
                    // Truncate the opening `[` or `[^` and emit a replacement.
                    let open_len = if bracket_negated { 2 } else { 1 };
                    out.truncate(bracket_content_start - open_len);
                    if bracket_negated {
                        out.push_str("[\\s\\S]");
                    } else {
                        // Empty positive class — can never match.
                        // Use a character class that accepts no character to
                        // avoid unsupported look-around constructs.
                        out.push_str("[^\\s\\S]");
                    }
                } else {
                    out.push(']');
                }
                i += 1;
                continue;
            }
            if ch == '\\' {
                if i + 1 < len && bytes[i + 1] == b']' {
                    // GNU Emacs does not treat \] inside [...] as a literal ].
                    // Keep the backslash as a literal class member and let the
                    // following ] close the class on the next iteration.
                    push_rust_class_char(&mut out, ch);
                    i += 1;
                    continue;
                }
                if i + 2 < len && bytes[i + 1] == b'-' && bytes[i + 2] != b']' {
                    let (end_ch, end_len) =
                        next_char_at(pattern, i + 2).expect("byte index must be char boundary");
                    if ch > end_ch {
                        // GNU Emacs treats `\-x` like a range from `\` to `x`.
                        // If the range is reversed, it is empty.
                        i += 1 + 1 + end_len;
                        continue;
                    }
                    push_rust_class_char(&mut out, ch);
                    out.push('-');
                    push_rust_class_char(&mut out, end_ch);
                    i += 1 + 1 + end_len;
                } else {
                    push_rust_class_char(&mut out, ch);
                    i += 1;
                }
                continue;
            }
            if ch == '[' {
                // In Emacs, `[` inside [...] is literal.  In Rust regex
                // it starts a nested character class.  Escape it.
                // Exception: POSIX classes like [:alpha:] — pass through.
                if i + 1 < len && bytes[i + 1] == b':' {
                    // Looks like a POSIX class `[:...:` — pass through.
                    out.push('[');
                } else {
                    out.push_str("\\[");
                }
                i += 1;
                continue;
            }
            // Check for ranges: if next is `-` and then a non-`]` char,
            // validate the range direction.
            if i + 2 < len && bytes[i + 1] == b'-' && bytes[i + 2] != b']' {
                let (end_ch, end_len) =
                    next_char_at(pattern, i + 2).expect("byte index must be char boundary");
                if ch > end_ch {
                    // Reversed range (e.g. z-a): empty in Emacs, skip entirely.
                    i += 1 + 1 + end_len;
                    continue;
                }
            }
            out.push(ch);
            i += ch_len;
            continue;
        }

        match ch {
            '[' => {
                in_bracket = true;
                bracket_negated = false;
                out.push('[');
                i += 1;
                // Handle `[^` — consume the negation prefix.
                if i < len && bytes[i] == b'^' {
                    out.push('^');
                    bracket_negated = true;
                    i += 1;
                }
                bracket_content_start = out.len();
                // `]` as first char (or first after `^`) is literal in Emacs.
                // In Rust regex it would close the class.  Escape it.
                if i < len && bytes[i] == b']' {
                    out.push_str("\\]");
                    i += 1;
                }
            }
            // Emacs uses literal `(`, `)`, `{`, `}`, `|` — escape them for Rust regex.
            '(' => {
                out.push_str("\\(");
                i += 1;
            }
            ')' => {
                out.push_str("\\)");
                i += 1;
            }
            '{' => {
                out.push_str("\\{");
                i += 1;
            }
            '}' => {
                out.push_str("\\}");
                i += 1;
            }
            '|' => {
                out.push_str("\\|");
                i += 1;
            }
            '\\' if i + 1 < len => {
                let (next, next_len) =
                    next_char_at(pattern, i + 1).expect("byte index must be char boundary");
                match next {
                    // Emacs group → Rust group
                    '(' => {
                        let group_idx = i + 1 + next_len;
                        if group_idx < len && bytes[group_idx] == b'?' {
                            if group_idx + 1 < len && bytes[group_idx + 1] == b':' {
                                out.push_str("(?:");
                                i = group_idx + 2;
                                continue;
                            }

                            let digits_start = group_idx + 1;
                            let mut digits_end = digits_start;
                            while digits_end < len && bytes[digits_end].is_ascii_digit() {
                                digits_end += 1;
                            }
                            if digits_end > digits_start
                                && digits_end < len
                                && bytes[digits_end] == b':'
                            {
                                out.push('(');
                                i = digits_end + 1;
                                continue;
                            }
                        }

                        out.push('(');
                        i += 1 + next_len;
                    }
                    ')' => {
                        out.push(')');
                        i += 1 + next_len;
                    }
                    // Emacs alternation → Rust alternation
                    '|' => {
                        out.push('|');
                        i += 1 + next_len;
                    }
                    // Emacs repetition braces → Rust repetition braces
                    '{' => {
                        let interval_start = i + 1 + next_len;
                        let mut scan = interval_start;
                        let mut closed_interval = false;
                        while scan < len {
                            if bytes[scan] == b'\\' && scan + 1 < len && bytes[scan + 1] == b'}' {
                                let interval = &pattern[interval_start..scan];
                                out.push('{');
                                if let Some(rest) = interval.strip_prefix(',') {
                                    out.push('0');
                                    out.push(',');
                                    out.push_str(rest);
                                } else {
                                    out.push_str(interval);
                                }
                                out.push('}');
                                i = scan + 2;
                                closed_interval = true;
                                break;
                            }
                            scan += 1;
                        }
                        if closed_interval {
                            continue;
                        }
                        out.push('{');
                        i += 1 + next_len;
                    }
                    '}' => {
                        out.push('}');
                        i += 1 + next_len;
                    }
                    // GNU regex.c: \` matches beginning of string (like \A in PCRE)
                    '`' => {
                        out.push_str("\\A");
                        i += 1 + next_len;
                    }
                    // GNU regex.c: \' matches end of string (like \z in PCRE)
                    '\'' => {
                        out.push_str("\\z");
                        i += 1 + next_len;
                    }
                    // Word boundaries
                    '<' => {
                        out.push_str("\\b");
                        i += 1 + next_len;
                    }
                    '>' => {
                        out.push_str("\\b");
                        i += 1 + next_len;
                    }
                    '_' => {
                        i += 1 + next_len;
                        if i < len {
                            let (boundary_ch, boundary_len) =
                                next_char_at(pattern, i).expect("byte index must be char boundary");
                            match boundary_ch {
                                '<' | '>' => {
                                    i += boundary_len;
                                    out.push_str("\\b");
                                }
                                _ => {
                                    out.push('_');
                                }
                            }
                        } else {
                            out.push('_');
                        }
                    }
                    // Back-references (1-9) — not supported by `regex` crate,
                    // but translate the syntax for pattern acceptance.
                    '1'..='9' => {
                        // Rust `regex` doesn't support back-refs; drop silently.
                        // In practice, patterns using \1..\9 will fail to compile
                        // which is acceptable for now.
                        out.push('\\');
                        out.push(next);
                        i += 1 + next_len;
                    }
                    // Emacs syntax classes (\s-, \sw, etc.)
                    // Map to the closest Rust regex equivalents.
                    's' => {
                        i += 1 + next_len;
                        // Consume the syntax-class character and map appropriately
                        if i < len {
                            let (class_ch, class_len) =
                                next_char_at(pattern, i).expect("byte index must be char boundary");
                            match class_ch {
                                '-' | ' ' => {
                                    // \s- or \s  → whitespace
                                    i += class_len;
                                    out.push_str("\\s");
                                }
                                'w' => {
                                    // \sw → word constituent
                                    i += class_len;
                                    out.push_str("\\w");
                                }
                                '_' => {
                                    // \s_ → symbol constituent (word + underscore)
                                    i += class_len;
                                    out.push_str("[\\w_]");
                                }
                                '.' => {
                                    // \s. → punctuation
                                    i += class_len;
                                    out.push_str("[[:punct:]]");
                                }
                                '(' => {
                                    // \s( → open delimiter
                                    i += class_len;
                                    out.push_str("[\\[\\(\\{]");
                                }
                                ')' => {
                                    // \s) → close delimiter
                                    i += class_len;
                                    out.push_str("[\\]\\)\\}]");
                                }
                                '"' => {
                                    // \s" → string quote character
                                    i += class_len;
                                    out.push_str("[\"']");
                                }
                                '\'' | '<' | '>' | '!' | '|' | '/' => {
                                    // Other syntax classes — approximate as whitespace
                                    i += class_len;
                                    out.push_str("\\s");
                                }
                                _ => {
                                    // No valid syntax-class char follows; treat as bare \s
                                    out.push_str("\\s");
                                }
                            }
                        } else {
                            out.push_str("\\s");
                        }
                    }
                    'S' => {
                        i += 1 + next_len;
                        // Consume the syntax-class character and map appropriately
                        if i < len {
                            let (class_ch, class_len) =
                                next_char_at(pattern, i).expect("byte index must be char boundary");
                            match class_ch {
                                '-' | ' ' => {
                                    // \S- or \S  → non-whitespace
                                    i += class_len;
                                    out.push_str("\\S");
                                }
                                'w' => {
                                    // \Sw → non-word constituent
                                    i += class_len;
                                    out.push_str("\\W");
                                }
                                '_' => {
                                    // \S_ → non-symbol constituent
                                    i += class_len;
                                    out.push_str("[^\\w_]");
                                }
                                '.' => {
                                    // \S. → non-punctuation
                                    i += class_len;
                                    out.push_str("[^[:punct:]]");
                                }
                                '(' => {
                                    // \S( → non-open-delimiter
                                    i += class_len;
                                    out.push_str("[^\\[\\(\\{]");
                                }
                                ')' => {
                                    // \S) → non-close-delimiter
                                    i += class_len;
                                    out.push_str("[^\\]\\)\\}]");
                                }
                                '"' => {
                                    // \S" → non-string-quote
                                    i += class_len;
                                    out.push_str("[^\"']");
                                }
                                '\'' | '<' | '>' | '!' | '|' | '/' => {
                                    // Other syntax classes — approximate as non-whitespace
                                    i += class_len;
                                    out.push_str("\\S");
                                }
                                _ => {
                                    // No valid syntax-class char follows; treat as bare \S
                                    out.push_str("\\S");
                                }
                            }
                        } else {
                            out.push_str("\\S");
                        }
                    }
                    'c' => {
                        i += 1 + next_len;
                        if i < len {
                            let (_, class_len) =
                                next_char_at(pattern, i).expect("byte index must be char boundary");
                            i += class_len;
                        }
                        // GNU Emacs category regexps are implemented in C and depend on
                        // the active category table. Rust's `regex` backend has no
                        // equivalent dynamic character-category predicate, so approximate
                        // category escapes as non-ASCII until the native engine is ported.
                        out.push_str("[^\\x00-\\x7F]");
                    }
                    // \= (match at point) → \A (match at start of search region)
                    '=' => {
                        out.push_str("\\A");
                        i += 1 + next_len;
                    }
                    // Known escape sequences — pass through
                    'w' | 'W' | 'b' | 'B' | 'd' | 'D' | 'n' | 't' | 'r' => {
                        out.push('\\');
                        out.push(next);
                        i += 1 + next_len;
                    }
                    // Literal backslash
                    '\\' => {
                        out.push_str("\\\\");
                        i += 1 + next_len;
                    }
                    // Anything else after `\` — pass through the escape
                    _ => {
                        if next.is_ascii() {
                            out.push('\\');
                        }
                        out.push(next);
                        i += 1 + next_len;
                    }
                }
            }
            // Lone trailing backslash — pass through
            '\\' => {
                out.push('\\');
                i += 1;
            }
            // All other chars — pass through as-is
            _ => {
                out.push(ch);
                i += 1;
            }
        }
    }

    out
}

fn trivial_regexp_p(pattern: &[u8]) -> bool {
    // Issue #131: pattern is Emacs internal-encoding bytes; every regex
    // metacharacter is ASCII (< 0x80) and UTF-8 / eight-bit bytes are >= 0x80,
    // so scanning raw bytes never false-matches a metacharacter.
    let mut i = 0;
    while i < pattern.len() {
        match pattern[i] {
            b'.' | b'*' | b'+' | b'?' | b'[' | b'^' | b'$' => return false,
            b'\\' => {
                i += 1;
                let Some(&next) = pattern.get(i) else {
                    return false;
                };
                match next {
                    // Exact GNU `trivial_regexp_p` (`src/search.c:1108-1135`):
                    // `\n`, `\t`, `\r` are NOT special in Emacs regexps and
                    // match literal `'n'`, `'t'`, `'r'`.
                    b'|' | b'(' | b')' | b'`' | b'\'' | b'b' | b'B' | b'<' | b'>' | b'w' | b'W'
                    | b's' | b'S' | b'=' | b'{' | b'}' | b'_' | b'c' | b'C' | b'1' | b'2'
                    | b'3' | b'4' | b'5' | b'6' | b'7' | b'8' | b'9' => {
                        return false;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        i += 1;
    }
    true
}

/// Result of classifying a trivial regexp (matching GNU `trivial_regexp_p` in
/// `src/search.c:1108-1135`) for literal buffer search dispatch
/// (`src/search.c:1533-1538`).
#[doc(hidden)]
pub enum TrivialRegexpLiteral {
    /// Pattern contains no backslash escapes; the caller can search with the
    /// original `Value` directly without allocating.
    Unchanged,
    /// Pattern contained backslash escapes that were unescaped into a literal
    /// `LispString` preserving the original multibyte/unibyte flag.
    Unescaped(LispString),
}

/// Classify and, when needed, unescape a trivial regexp into a literal
/// `LispString` preserving the pattern's multibyte/unibyte flag, so literal
/// search can coerce it to the target buffer's multibyteness
/// (`src/search.c:1319-1343, 1533-1538`).
#[doc(hidden)]
pub fn trivial_regexp_literal_lisp(pattern: &LispString) -> Option<TrivialRegexpLiteral> {
    let bytes = pattern.as_bytes();
    let mut has_backslash = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'.' | b'*' | b'+' | b'?' | b'[' | b'^' | b'$' => return None,
            b'\\' => {
                has_backslash = true;
                i += 1;
                let &next = bytes.get(i)?;
                match next {
                    b'|' | b'(' | b')' | b'`' | b'\'' | b'b' | b'B' | b'<' | b'>' | b'w' | b'W'
                    | b's' | b'S' | b'=' | b'{' | b'}' | b'_' | b'c' | b'C' | b'1' | b'2'
                    | b'3' | b'4' | b'5' | b'6' | b'7' | b'8' | b'9' => return None,
                    _ => {}
                }
            }
            _ => {}
        }
        i += 1;
    }
    if !has_backslash {
        return Some(TrivialRegexpLiteral::Unchanged);
    }
    if !pattern.is_multibyte() {
        let mut out = Vec::with_capacity(bytes.len());
        let mut pos = 0;
        while pos < bytes.len() {
            if bytes[pos] == b'\\' {
                pos += 1;
                if pos >= bytes.len() {
                    return None;
                }
                out.push(bytes[pos]);
                pos += 1;
            } else {
                out.push(bytes[pos]);
                pos += 1;
            }
        }
        return Some(TrivialRegexpLiteral::Unescaped(LispString::from_unibyte(
            out,
        )));
    }
    unescape_trivial_regexp_multibyte(bytes)
        .map(LispString::from_emacs_bytes)
        .map(TrivialRegexpLiteral::Unescaped)
}

fn literal_from_trivial_regexp(pattern: &[u8]) -> Option<Vec<u8>> {
    if !trivial_regexp_p(pattern) {
        return None;
    }
    unescape_trivial_regexp_multibyte(pattern)
}

fn unescape_trivial_regexp_multibyte(pattern: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(pattern.len());
    let mut pos = 0;
    while pos < pattern.len() {
        let (code, len) = neovm_value::emacs_char::string_char(&pattern[pos..]);
        if code.code() == '\\' as u32 {
            pos += len;
            if pos >= pattern.len() {
                return None;
            }
            let (_next, next_len) = neovm_value::emacs_char::string_char(&pattern[pos..]);
            out.extend_from_slice(&pattern[pos..pos + next_len]);
            pos += next_len;
        } else {
            out.extend_from_slice(&pattern[pos..pos + len]);
            pos += len;
        }
    }
    Some(out)
}

/// Issue #131: build the multibyte `LispString` to compile a search pattern from
/// (GNU/the old `from_utf8` path always compiled multibyte; a unibyte pattern
/// promotes its raw bytes to eight-bit characters).
#[allow(dead_code)] // crate-private raw search seam exercised by unit tests
fn pattern_for_compile(pattern: &LispString) -> LispString {
    if pattern.is_multibyte() {
        LispString::from_emacs_bytes(pattern.as_bytes().to_vec())
    } else {
        LispString::from_emacs_bytes(neovm_value::emacs_char::str_to_multibyte(
            pattern.as_bytes(),
        ))
    }
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn compile_search_pattern(
    pattern: &LispString,
    case_fold: bool,
) -> Result<CompiledSearchPattern, String> {
    compile_search_pattern_with_posix(pattern, case_fold, false, &DefaultSyntaxLookup)
}

/// Compile PATTERN for a `posix-*` search builtin.
///
/// GNU's `posix-looking-at`, `posix-search-forward`, `posix-search-backward`,
/// and `posix-string-match` all pass `posix=1` to the underlying
/// `looking_at_1` / `search_buffer` / `string_match_1` helpers
/// (see GNU `src/search.c:Fposix_looking_at` etc.). That flag is then
/// threaded through `compile_pattern` into `regex_compile` and
/// ultimately into `re_match_2_internal`, where the POSIX longest-
/// match algorithm (regex-emacs.c:4143-4344, 5278) kicks in.
///
/// Neomacs's `compile_search_pattern` used to hardcode `posix=false`
/// on the call to `regex_emacs::regex_compile`, which is audit
/// finding #2 in `drafts/regex-search-audit.md`. Callers that want
/// POSIX semantics must go through this helper. The pattern cache is
/// keyed on `(posix, case_fold, pattern)` so a non-POSIX entry never
/// satisfies a POSIX request or vice versa.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn compile_search_pattern_with_posix(
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    syntax: &dyn SyntaxLookup,
) -> Result<CompiledSearchPattern, String> {
    let syntax_key = syntax.cache_key();
    if let Some(cached) = crate::emacs_core::substrate_hooks::time_op(
        crate::emacs_core::substrate_hooks::TextPerfOp::RegexCompileHit,
        || {
            SEARCH_PATTERN_CACHE.with(|cache| {
                cache
                    .borrow_mut()
                    .get(
                        &SearchPatternIdentity {
                            posix,
                            case_fold,
                            pattern_multibyte: pattern.is_multibyte(),
                            pattern: pattern.as_bytes(),
                        },
                        syntax_key,
                    )
                    .cloned()
            })
        },
    ) {
        return Ok(cached);
    }

    let compiled = crate::emacs_core::substrate_hooks::time_op(
        crate::emacs_core::substrate_hooks::TextPerfOp::RegexCompileMiss,
        || {
            // Use the GNU-translated engine for all patterns.
            // Only optimize plain literals (no regex metacharacters).
            // A trivial literal is unaffected by POSIX vs non-POSIX
            // semantics because there is nothing to backtrack over,
            // so we can keep the Literal fast-path even when posix
            // is requested.
            if let Some(literal) = literal_from_trivial_regexp(pattern.as_bytes())
                && (!case_fold || literal.is_ascii())
            {
                Ok(CompiledSearchPattern::Literal(literal))
            } else {
                regex_emacs::regex_compile_lisp(pattern, posix, case_fold)
                    .map_err(|e| e.message)
                    .map(|mut cp| {
                        // `used_syntax`: the fastmap bakes ASCII
                        // membership of `[[:word:]]`/`[[:space:]]`.
                        // `regex_compile_lisp` baked the standard
                        // mapping; rebake against the active table
                        // (GNU bakes the buffer table directly at
                        // compile time, regex-emacs.c:2081-2092).
                        if cp.used_syntax && syntax_key != SyntaxCacheKey::Standard {
                            regex_emacs::recompute_fastmap(&mut cp, syntax);
                        }
                        CompiledSearchPattern::Emacs(Rc::new(cp))
                    })
            }
        },
    )?;

    // GNU `compile_pattern_1`: `cp->syntax_table = cp->buf.used_syntax
    // ? BVAR (current_buffer, syntax_table) : Qt;` — only patterns whose
    // compiled artifacts hardcode table content get the syntax axis.
    let entry_syntax_key = match &compiled {
        CompiledSearchPattern::Emacs(cp) if cp.used_syntax => Some(syntax_key),
        _ => None,
    };

    SEARCH_PATTERN_CACHE.with(|cache| {
        cache.borrow_mut().insert(
            SearchPatternIdentity {
                posix,
                case_fold,
                pattern_multibyte: pattern.is_multibyte(),
                pattern: pattern.as_bytes().into(),
            },
            entry_syntax_key,
            compiled.clone(),
        );
    });

    Ok(compiled)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn compile_lisp_pattern_with_posix(
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    target_multibyte: bool,
) -> Result<Rc<CompiledPattern>, String> {
    compile_lisp_pattern_with_posix_translation(
        pattern,
        case_fold,
        posix,
        target_multibyte,
        None,
        &DefaultSyntaxLookup,
    )
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn compile_lisp_pattern_with_posix_translation(
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    target_multibyte: bool,
    translation_table: Option<neovm_value::value::Value>,
    syntax: &dyn SyntaxLookup,
) -> Result<Rc<CompiledPattern>, String> {
    compile_lisp_pattern_with_posix_translation_and_whitespace(
        pattern,
        case_fold,
        posix,
        target_multibyte,
        translation_table,
        None,
        syntax,
    )
}

#[allow(clippy::too_many_arguments)]
fn compile_lisp_pattern_with_posix_translation_and_whitespace(
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    target_multibyte: bool,
    // The case-canon CHAR-TABLE, not a built CaseTranslation: a
    // CaseTranslation is a 1KB memo the cache-hit path never reads, and
    // building + cloning one per search call was ~170 Ir of pure waste.
    // The compiled pattern (cached) owns the built translation instead,
    // so its memo warms across calls.
    translation_table: Option<neovm_value::value::Value>,
    whitespace_regexp: Option<&[u8]>,
    syntax: &dyn SyntaxLookup,
) -> Result<Rc<CompiledPattern>, String> {
    compile_lisp_pattern_with_lazy_syntax(
        pattern,
        case_fold,
        posix,
        target_multibyte,
        translation_table,
        whitespace_regexp,
        syntax.cache_key(),
        syntax.symbol_mode(),
        || syntax,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn compile_lisp_pattern_with_lazy_syntax<'a>(
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    target_multibyte: bool,
    translation_table: Option<neovm_value::value::Value>,
    whitespace_regexp: Option<&[u8]>,
    syntax_key: SyntaxCacheKey,
    mode: SymbolMode,
    make_syntax: impl FnOnce() -> &'a dyn SyntaxLookup,
) -> Result<Rc<CompiledPattern>, String> {
    let translation_key = if case_fold {
        translation_table.map_or(0, |table| table.bits())
    } else {
        0
    };
    let flags = LispRegexFlags::new(
        posix,
        case_fold,
        pattern.is_multibyte(),
        target_multibyte,
        mode,
        case_fold,
        whitespace_regexp.is_some(),
    );

    if let Some(cached) = crate::emacs_core::substrate_hooks::time_op(
        crate::emacs_core::substrate_hooks::TextPerfOp::RegexCompileHit,
        || {
            LISP_REGEX_PATTERN_CACHE.with(|cache| {
                cache
                    .borrow_mut()
                    .get(
                        &LispRegexIdentity {
                            flags,
                            translation_key,
                            pattern: pattern.as_bytes(),
                            whitespace_regexp,
                        },
                        syntax_key,
                    )
                    .cloned()
            })
        },
    ) {
        return Ok(cached);
    }
    compile_lisp_pattern_miss(
        pattern,
        case_fold,
        posix,
        target_multibyte,
        translation_table,
        whitespace_regexp,
        flags,
        translation_key,
        syntax_key,
        mode,
        make_syntax,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn compile_lisp_pattern_miss<'a>(
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    target_multibyte: bool,
    translation_table: Option<neovm_value::value::Value>,
    whitespace_regexp: Option<&[u8]>,
    flags: LispRegexFlags,
    translation_key: usize,
    syntax_key: SyntaxCacheKey,
    mode: SymbolMode,
    make_syntax: impl FnOnce() -> &'a dyn SyntaxLookup,
) -> Result<Rc<CompiledPattern>, String> {
    let effective_translation = if case_fold {
        translation_table
            .map(|table| CaseTranslation::from_char_table_with_symbols(table, mode))
            .or_else(|| Some(CaseTranslation::standard()))
    } else {
        None
    };
    let mut compiled = crate::emacs_core::substrate_hooks::time_op(
        crate::emacs_core::substrate_hooks::TextPerfOp::RegexCompileMiss,
        || {
            regex_emacs::regex_compile_lisp_with_options(
                pattern,
                posix,
                effective_translation,
                whitespace_regexp,
            )
            .map_err(|e| e.message)
        },
    )?;
    compiled.target_multibyte = target_multibyte;
    // Rebake the fastmap of `[[:word:]]`/`[[:space:]]` patterns against
    // the active syntax table (GNU compiles them with the buffer table
    // directly; see `compile_search_pattern_with_posix`).
    if compiled.used_syntax && syntax_key != SyntaxCacheKey::Standard {
        let syntax = make_syntax();
        regex_emacs::recompute_fastmap(&mut compiled, syntax);
    }
    let entry_syntax_key = compiled.used_syntax.then_some(syntax_key);
    let compiled = Rc::new(compiled);

    LISP_REGEX_PATTERN_CACHE.with(|cache| {
        cache.borrow_mut().insert(
            LispRegexIdentity {
                flags,
                translation_key,
                pattern: pattern.as_bytes().into(),
                whitespace_regexp: whitespace_regexp.map(Box::<[u8]>::from),
            },
            entry_syntax_key,
            compiled.clone(),
        );
    });
    Ok(compiled)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn compile_lisp_pattern_for_buffer(
    buf: &Buffer,
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    whitespace_regexp: Option<&[u8]>,
    mode: SymbolMode,
) -> Result<Rc<CompiledPattern>, String> {
    let syntax_key = buffer_syntax_cache_key(buf);
    let translation_table = buffer_search_translation_table_with_symbols(buf, case_fold, mode);
    let translation_key = if case_fold {
        translation_table.map_or(0, |table| table.bits())
    } else {
        0
    };
    let flags = LispRegexFlags::new(
        posix,
        case_fold,
        pattern.is_multibyte(),
        buf.get_multibyte(),
        mode,
        case_fold,
        whitespace_regexp.is_some(),
    );

    if let Some(cached) = crate::emacs_core::substrate_hooks::time_op(
        crate::emacs_core::substrate_hooks::TextPerfOp::RegexCompileHit,
        || {
            LISP_REGEX_PATTERN_CACHE.with(|cache| {
                cache
                    .borrow_mut()
                    .get(
                        &LispRegexIdentity {
                            flags,
                            translation_key,
                            pattern: pattern.as_bytes(),
                            whitespace_regexp,
                        },
                        syntax_key,
                    )
                    .cloned()
            })
        },
    ) {
        return Ok(cached);
    }
    compile_lisp_pattern_for_buffer_miss(
        buf,
        pattern,
        case_fold,
        posix,
        translation_table,
        whitespace_regexp,
        flags,
        translation_key,
        syntax_key,
        mode,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn compile_lisp_pattern_for_buffer_miss(
    buf: &Buffer,
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    whitespace_regexp: Option<&[u8]>,
    flags: LispRegexFlags,
    translation_key: usize,
    syntax_key: SyntaxCacheKey,
    mode: SymbolMode,
) -> Result<Rc<CompiledPattern>, String> {
    let syntax = buffer_syntax_lookup_with_word_boundary(
        buf,
        regex_emacs::WordBoundaryLookup::default().with_symbol_mode(mode),
    );
    compile_lisp_pattern_miss(
        pattern,
        case_fold,
        posix,
        buf.get_multibyte(),
        translation_table,
        whitespace_regexp,
        flags,
        translation_key,
        syntax_key,
        mode,
        || &syntax,
    )
}

#[doc(hidden)]
pub fn buffer_regexp_syntax_dependency_compiled_with_symbols(
    buf: &Buffer,
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    mode: SymbolMode,
) -> Result<(BufferRegexpSyntaxDependency, Rc<CompiledPattern>), String> {
    buffer_regexp_syntax_dependency_compiled_with_symbols_and_whitespace(
        buf, pattern, case_fold, posix, None, mode,
    )
}

#[doc(hidden)]
pub fn buffer_regexp_syntax_dependency_compiled_with_symbols_and_whitespace(
    buf: &Buffer,
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    whitespace_regexp: Option<&[u8]>,
    mode: SymbolMode,
) -> Result<(BufferRegexpSyntaxDependency, Rc<CompiledPattern>), String> {
    let compiled =
        compile_lisp_pattern_for_buffer(buf, pattern, case_fold, posix, whitespace_regexp, mode)?;
    let dependency = if compiled.uses_syntax {
        BufferRegexpSyntaxDependency::BufferSyntaxDependent
    } else {
        BufferRegexpSyntaxDependency::SyntaxIndependent
    };
    Ok((dependency, compiled))
}

#[doc(hidden)]
pub fn buffer_regexp_syntax_dependency_and_span(
    buf: &Buffer,
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
) -> Result<(BufferRegexpSyntaxDependency, Option<usize>), String> {
    buffer_regexp_syntax_dependency_and_span_with_whitespace(buf, pattern, case_fold, posix, None)
}

#[doc(hidden)]
pub fn buffer_regexp_syntax_dependency_and_span_with_whitespace(
    buf: &Buffer,
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    whitespace_regexp: Option<&[u8]>,
) -> Result<(BufferRegexpSyntaxDependency, Option<usize>), String> {
    let syntax = buffer_syntax_lookup(buf);
    let compiled = compile_lisp_pattern_with_posix_translation_and_whitespace(
        pattern,
        case_fold,
        posix,
        buf.get_multibyte(),
        buffer_search_translation_table(buf, case_fold),
        whitespace_regexp,
        &syntax,
    )?;
    let dependency = if compiled.uses_syntax {
        BufferRegexpSyntaxDependency::BufferSyntaxDependent
    } else {
        BufferRegexpSyntaxDependency::SyntaxIndependent
    };
    let span = regex_emacs::pattern_max_match_chars(&compiled);
    Ok((dependency, span))
}

#[cfg(test)]
fn string_char_match_data(searched_string: SearchedString, byte_md: EngineMatchData) -> MatchData {
    byte_md.publish_string(searched_string)
}

fn single_group_match_data(range: SliceByteRange) -> EngineMatchData {
    EngineMatchData::single(range.to_string_byte_range())
}

/// Leftmost ASCII-case-insensitive occurrence of `needle` in `haystack`,
/// in guaranteed O(n+m) via KMP over ASCII-folded bytes (the sliding
/// `windows()` scan this replaces was O(n*m) on adversarial repetitive
/// inputs). An ASCII needle byte can never fold-match a UTF-8
/// continuation byte (>= 0x80), so on valid UTF-8 haystacks every match
/// offset is a char boundary.
fn ascii_fold_find_bytes(
    haystack: &[u8],
    needle: &[u8],
    translation: &CaseTranslation,
) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    // SIMD scan for the first byte's two case variants, then verify the
    // remainder at each candidate. On repetitive inputs where candidates
    // are dense and verification keeps failing late, the spent-work budget
    // drops to the guaranteed-linear KMP instead (no match starts before
    // the first unresolved candidate, so resuming there is exact).
    let fold = |b: u8| translation.translate(b as u32);
    // Callers prove ASCII-only preimages. Derive candidates through the
    // translator too; larger equivalence classes use the linear backstop.
    let Some((count, anchors)) = ascii_canon_anchors(translation, fold(needle[0])) else {
        return ascii_fold_find_bytes_kmp(haystack, needle, translation);
    };
    if count == 0 {
        return None;
    }
    let lo = anchors[0];
    let up = if count == 2 { anchors[1] } else { lo };
    let tail = &needle[1..];
    let mut budget = haystack.len().saturating_mul(2).saturating_add(256);
    let mut at = 0usize;
    while at + needle.len() <= haystack.len() {
        let rel = if lo == up {
            memchr::memchr(lo, &haystack[at..])
        } else {
            memchr::memchr2(lo, up, &haystack[at..])
        };
        let start = match rel {
            Some(rel) => at + rel,
            None => return None,
        };
        if start + needle.len() > haystack.len() {
            return None;
        }
        let mut used = 1usize;
        let mut ok = true;
        for (i, &nb) in tail.iter().enumerate() {
            used += 1;
            if fold(haystack[start + 1 + i]) != fold(nb) {
                ok = false;
                break;
            }
        }
        if ok {
            return Some(start);
        }
        budget = budget.saturating_sub(used);
        if budget == 0 {
            return ascii_fold_find_bytes_kmp(&haystack[start..], needle, translation)
                .map(|found| start + found);
        }
        at = start + 1;
    }
    None
}

/// Guaranteed O(n+m) ASCII-case-insensitive find: KMP over the folded
/// sequences. Backstop for [`ascii_fold_find_bytes`] on adversarial
/// repetitive inputs.
fn ascii_fold_find_bytes_kmp(
    haystack: &[u8],
    needle: &[u8],
    translation: &CaseTranslation,
) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    let fold = |b: u8| translation.translate(b as u32);
    // KMP failure table over the folded needle.
    let mut table = vec![0usize; needle.len()];
    let mut k = 0;
    for i in 1..needle.len() {
        let b = fold(needle[i]);
        while k > 0 && fold(needle[k]) != b {
            k = table[k - 1];
        }
        if fold(needle[k]) == b {
            k += 1;
        }
        table[i] = k;
    }
    let mut k = 0;
    for (i, &hb) in haystack.iter().enumerate() {
        let hb = fold(hb);
        while k > 0 && fold(needle[k]) != hb {
            k = table[k - 1];
        }
        if fold(needle[k]) == hb {
            k += 1;
            if k == needle.len() {
                return Some(i + 1 - k);
            }
        }
    }
    None
}

/// Rightmost ASCII-case-insensitive occurrence: KMP over the reversed
/// folded sequences, mapping the reversed hit back to the original start.
fn ascii_fold_rfind_bytes(
    haystack: &[u8],
    needle: &[u8],
    translation: &CaseTranslation,
) -> Option<usize> {
    if needle.is_empty() {
        return Some(haystack.len());
    }
    let n = haystack.len();
    let m = needle.len();
    if m > n {
        return None;
    }
    let rn = |idx: usize| translation.translate(needle[m - 1 - idx] as u32);
    let mut table = vec![0usize; m];
    let mut k = 0;
    for i in 1..m {
        let b = rn(i);
        while k > 0 && rn(k) != b {
            k = table[k - 1];
        }
        if rn(k) == b {
            k += 1;
        }
        table[i] = k;
    }
    let mut k = 0;
    for i in 0..n {
        let hb = translation.translate(haystack[n - 1 - i] as u32);
        while k > 0 && rn(k) != hb {
            k = table[k - 1];
        }
        if rn(k) == hb {
            k += 1;
            if k == m {
                return Some(n - 1 - i);
            }
        }
    }
    None
}

/// Find a literal using the same representation-aware translation as search.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn literal_find(text: &str, literal: &str, case_fold: bool) -> Option<SliceByteRange> {
    literal_find_emacs_bytes(text.as_bytes(), literal.as_bytes(), true, case_fold)
}

/// Decode the next character at byte offset `at`. In a unibyte target every
/// byte is its own character (raw bytes must not be decoded as multibyte leads);
/// in a multibyte target
/// decode one Emacs char.
fn next_char_at(text: &[u8], at: usize, multibyte: bool) -> (u32, usize) {
    if multibyte {
        let (code, len) = neovm_value::emacs_char::string_char(&text[at..]);
        (code.code(), len.max(1))
    } else {
        (text[at] as u32, 1)
    }
}

/// Canonicalize `literal` char-by-char through the buffer case-canon table.
fn canon_fold_pattern(literal: &[u8], multibyte: bool, trt: &CaseTranslation) -> Vec<u32> {
    let mut pat = Vec::new();
    let mut i = 0;
    while i < literal.len() {
        let (code, len) = next_char_at(literal, i, multibyte);
        pat.push(trt.translate(code));
        i += len;
    }
    pat
}

/// True if `pat` (already canonicalized) matches `text` at byte offset `at`,
/// canonicalizing each text char through `trt`. Returns the end byte offset.
fn canon_fold_match_at(
    text: &[u8],
    at: usize,
    pat: &[u32],
    multibyte: bool,
    trt: &CaseTranslation,
) -> Option<usize> {
    let mut ti = at;
    for &pc in pat {
        if ti >= text.len() {
            return None;
        }
        let (code, len) = next_char_at(text, ti, multibyte);
        if trt.translate(code) != pc {
            return None;
        }
        ti += len;
    }
    Some(ti)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// Forward literal search that folds through the buffer's case-canon table
/// (including the installed standard table). GNU's
/// `simple_search` canonicalizes each char through the search `trt`.
fn canon_fold_literal_find(
    text: &[u8],
    literal: &[u8],
    multibyte: bool,
    trt: &CaseTranslation,
) -> Option<SliceByteRange> {
    // Preserve the bounded SIMD/KMP path when an installed standard table
    // replaces the old hardwired shortcut. This proof also excludes matches
    // starting inside multibyte characters; custom wide folds stay decoded.
    if literal.is_ascii()
        && trt.ascii_preimage_for_span(text.len()) == regex_emacs::AsciiPreimage::AsciiOnly
    {
        return ascii_fold_find_bytes(text, literal, trt)
            .map(|start| SliceByteRange::new(start, start + literal.len()));
    }
    let pat = canon_fold_pattern(literal, multibyte, trt);
    if pat.is_empty() {
        return Some(SliceByteRange::new(0, 0));
    }
    // Anchor lane instead of verifying at every char: enumerate the ASCII
    // bytes that canonicalize to the pattern's first char (memo lookups),
    // then scan ASCII stretches with SIMD (is_ascii + memchr) and verify
    // only at anchor bytes. A non-ASCII char can also canonicalize into
    // the anchor (e.g. U+212A KELVIN SIGN -> k), so any non-ASCII window
    // falls back to the per-char verify walk for its span.
    if let Some((n_anchors, anchors)) = ascii_canon_anchors(trt, pat[0]) {
        const WINDOW: usize = 512;
        let mut at = 0usize;
        while at < text.len() {
            let wend = at.saturating_add(WINDOW).min(text.len());
            let window = &text[at..wend];
            if window.is_ascii() {
                let hit = match n_anchors {
                    0 => None,
                    1 => memchr::memchr(anchors[0], window),
                    _ => memchr::memchr2(anchors[0], anchors[1], window),
                };
                match hit {
                    Some(rel) => {
                        let cand = at + rel;
                        if let Some(end) = canon_fold_match_at(text, cand, &pat, multibyte, trt) {
                            return Some(SliceByteRange::new(cand, end));
                        }
                        at = cand + 1;
                    }
                    None => at = wend,
                }
            } else {
                let mut wat = at;
                while wat < wend {
                    let b = text[wat];
                    if (b >= 0x80
                        || (n_anchors >= 1 && b == anchors[0])
                        || (n_anchors == 2 && b == anchors[1]))
                        && let Some(end) = canon_fold_match_at(text, wat, &pat, multibyte, trt)
                    {
                        return Some(SliceByteRange::new(wat, end));
                    }
                    let (_code, len) = next_char_at(text, wat, multibyte);
                    wat += len;
                }
                at = wat;
            }
        }
        return None;
    }
    // Odd tables (3+ ASCII sources for one canonical char): original walk.
    let mut at = 0;
    loop {
        if let Some(end) = canon_fold_match_at(text, at, &pat, multibyte, trt) {
            return Some(SliceByteRange::new(at, end));
        }
        if at >= text.len() {
            return None;
        }
        let (_code, len) = next_char_at(text, at, multibyte);
        at += len;
    }
}

/// Backward analogue of `canon_fold_literal_find`: returns the rightmost match.
/// The ASCII bytes that canonicalize to `canon` under `trt` — the anchor
/// set for SIMD candidate scans. `None` when more than two do (odd table);
/// callers fall back to the verify-every-char walk then.
fn ascii_canon_anchors(trt: &CaseTranslation, canon: u32) -> Option<(usize, [u8; 2])> {
    let mut anchors = [0u8; 2];
    let mut n_anchors = 0usize;
    for b in 0..128u8 {
        if trt.translate(b as u32) == canon {
            if n_anchors == 2 {
                return None;
            }
            anchors[n_anchors] = b;
            n_anchors += 1;
        }
    }
    Some((n_anchors, anchors))
}

fn canon_fold_literal_rfind(
    text: &[u8],
    literal: &[u8],
    multibyte: bool,
    trt: &CaseTranslation,
) -> Option<SliceByteRange> {
    if literal.is_ascii()
        && trt.ascii_preimage_for_span(text.len()) == regex_emacs::AsciiPreimage::AsciiOnly
    {
        return ascii_fold_rfind_bytes(text, literal, trt)
            .map(|start| SliceByteRange::new(start, start + literal.len()));
    }
    let pat = canon_fold_pattern(literal, multibyte, trt);
    if pat.is_empty() {
        return Some(SliceByteRange::new(text.len(), text.len()));
    }
    let Some((n_anchors, anchors)) = ascii_canon_anchors(trt, pat[0]) else {
        // Odd tables (3+ ASCII sources for one canonical char): the
        // original verify-every-char walk, keeping the last hit.
        let mut last = None;
        let mut at = 0;
        loop {
            if let Some(end) = canon_fold_match_at(text, at, &pat, multibyte, trt) {
                last = Some(SliceByteRange::new(at, end));
            }
            if at >= text.len() {
                return last;
            }
            let (_code, len) = next_char_at(text, at, multibyte);
            at += len;
        }
    };
    // Reverse windows, candidates checked right-to-left: the first verified
    // candidate is the rightmost match start, which is what the forward
    // walk's keep-the-last produced. An ASCII window implies its start is a
    // char boundary (a multibyte char reaching in would put a continuation
    // byte >= 0x80 inside); mixed windows walk forward per char and check
    // their collected candidates in reverse — a non-ASCII char can
    // canonicalize into the anchor (e.g. U+212A -> k), so every one is a
    // candidate.
    const WINDOW: usize = 512;
    let mut wend = text.len();
    while wend > 0 {
        let mut wstart = wend.saturating_sub(WINDOW);
        if multibyte {
            let mut steps = 0;
            while wstart > 0 && steps < 4 && text[wstart] & 0xC0 == 0x80 {
                wstart -= 1;
                steps += 1;
            }
        }
        let window = &text[wstart..wend];
        if window.is_ascii() {
            let mut upto = window.len();
            while upto > 0 {
                let rel = match n_anchors {
                    0 => None,
                    1 => memchr::memrchr(anchors[0], &window[..upto]),
                    _ => memchr::memrchr2(anchors[0], anchors[1], &window[..upto]),
                };
                let Some(rel) = rel else { break };
                let cand = wstart + rel;
                if let Some(end) = canon_fold_match_at(text, cand, &pat, multibyte, trt) {
                    return Some(SliceByteRange::new(cand, end));
                }
                upto = rel;
            }
        } else {
            let mut cands: smallvec::SmallVec<[usize; 32]> = smallvec::SmallVec::new();
            let mut wat = wstart;
            while wat < wend {
                let b = text[wat];
                if b >= 0x80
                    || (n_anchors >= 1 && b == anchors[0])
                    || (n_anchors == 2 && b == anchors[1])
                {
                    cands.push(wat);
                }
                let (_code, len) = next_char_at(text, wat, multibyte);
                wat += len;
            }
            for &cand in cands.iter().rev() {
                if let Some(end) = canon_fold_match_at(text, cand, &pat, multibyte, trt) {
                    return Some(SliceByteRange::new(cand, end));
                }
            }
        }
        wend = wstart;
    }
    None
}

/// Internal literal seam without an installed buffer table. Folded callers
/// use the matcher's standard translation; public buffer searches select the
/// actual installed case-canon table before reaching this fallback.
fn literal_find_emacs_bytes(
    text: &[u8],
    literal: &[u8],
    multibyte: bool,
    case_fold: bool,
) -> Option<SliceByteRange> {
    crate::emacs_core::substrate_hooks::time_op(
        crate::emacs_core::substrate_hooks::TextPerfOp::RegexLiteralFind,
        || {
            if !case_fold {
                return memchr::memmem::find(text, literal)
                    .map(|start| SliceByteRange::new(start, start + literal.len()));
            }
            let translation = CaseTranslation::standard();
            if literal.is_ascii() {
                return ascii_fold_find_bytes(text, literal, &translation)
                    .map(|start| SliceByteRange::new(start, start + literal.len()));
            }
            canon_fold_literal_find(text, literal, multibyte, &translation)
        },
    )
}

fn literal_rfind_emacs_bytes(
    text: &[u8],
    literal: &[u8],
    multibyte: bool,
    case_fold: bool,
) -> Option<SliceByteRange> {
    crate::emacs_core::substrate_hooks::time_op(
        crate::emacs_core::substrate_hooks::TextPerfOp::RegexLiteralFind,
        || {
            if !case_fold {
                return memchr::memmem::rfind(text, literal)
                    .map(|start| SliceByteRange::new(start, start + literal.len()));
            }
            let translation = CaseTranslation::standard();
            if literal.is_ascii() {
                return ascii_fold_rfind_bytes(text, literal, &translation)
                    .map(|start| SliceByteRange::new(start, start + literal.len()));
            }
            canon_fold_literal_rfind(text, literal, multibyte, &translation)
        },
    )
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn next_search_char_boundary(text: &[u8], pos: usize) -> Option<usize> {
    if pos >= text.len() {
        return None;
    }
    let (_code, len) = neovm_value::emacs_char::string_char(&text[pos..]);
    Some(pos + len)
}

// ---------------------------------------------------------------------------
// Buffer search primitives
// ---------------------------------------------------------------------------

/// Bytes a buffer search has copied out of a buffer because the range was not
/// contiguous: the literal [`search_literal_span`] fallback and
/// [`with_buffer_emacs_bytes`].  Test-only: the literal-search gap tests
/// assert that a search loop copies nothing.
#[cfg(test)]
static SEARCH_COPIED_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn with_buffer_emacs_bytes<R>(
    buf: &Buffer,
    range: EmacsByteRange,
    f: impl FnOnce(&[u8]) -> R,
) -> R {
    if buf.has_contiguous_emacs_byte_range(range) {
        return buf
            .with_contiguous_emacs_byte_range(range, f)
            .expect("checked contiguous buffer range should borrow");
    }

    let mut text = Vec::new();
    buf.copy_emacs_byte_range_to(range, &mut text);
    #[cfg(test)]
    SEARCH_COPIED_BYTES.fetch_add(text.len(), std::sync::atomic::Ordering::Relaxed);
    f(&text)
}

/// [`with_buffer_emacs_bytes`] for the bounded single-slice fallback of the
/// buffer regex paths.
///
/// The two-chunk readers ([`re_search_buffer_regexp`],
/// [`re_match_buffer_regexp`]) handle a gap inside the span in place, as
/// GNU `re_search_2` does; this helper is reached only when the accessible
/// region is already one piece (so making a subrange contiguous cannot move
/// the gap) or when a chunked backend lends no window (and then there is no
/// gap to move).  [`search_literal_span`] similarly reads both gap halves in
/// place.
fn with_buffer_emacs_bytes_for_search<R>(
    buf: &Buffer,
    range: EmacsByteRange,
    f: impl FnOnce(&[u8]) -> R,
) -> R {
    buf.try_make_emacs_byte_range_contiguous(range);
    with_buffer_emacs_bytes(buf, range, f)
}

/// Search an already-compiled regexp across a buffer's accessible region the
/// way GNU `re_search_2` (`regex-emacs.c:3408`) does: `left` and `right` are
/// the two gap halves, read in place, and the gap never moves.
///
/// `start` is where GNU's `startpos` falls (`PT_BYTE - BEGV_BYTE`), `limit`
/// the search bound; the signed range is `limit - start`, which is negative
/// for a backward search.  On success the registers are returned with the
/// origin [`EmacsBytePos`] they are relative to, so callers can publish them
/// without knowing which storage path ran.
///
/// A bounded window whose assertion context fits one physical half borrows
/// that slice directly. Otherwise the full gap halves preserve the context;
/// a backend without either borrow uses the bounded copy fallback.
fn re_search_buffer_regexp<S: SyntaxLookup>(
    buf: &Buffer,
    compiled: &CompiledPattern,
    accessible: EmacsByteRange,
    start: EmacsBytePos,
    limit: EmacsBytePos,
    forward: bool,
    syntax_at: impl Fn(EmacsBytePos) -> S,
) -> Option<(EmacsBytePos, MatchRegisters)> {
    let mut quit_ctrl = RegexQuitControl::default();
    re_search_buffer_regexp_with_quit(
        buf,
        compiled,
        accessible,
        start,
        limit,
        forward,
        syntax_at,
        &mut quit_ctrl,
    )
}

#[allow(clippy::too_many_arguments)]
fn re_search_buffer_regexp_with_quit<S: SyntaxLookup>(
    buf: &Buffer,
    compiled: &CompiledPattern,
    accessible: EmacsByteRange,
    start: EmacsBytePos,
    limit: EmacsBytePos,
    forward: bool,
    syntax_at: impl Fn(EmacsBytePos) -> S,
    quit_ctrl: &mut RegexQuitControl,
) -> Option<(EmacsBytePos, MatchRegisters)> {
    let (slice_from, slice_to) = if forward {
        (start, limit)
    } else {
        (limit, start)
    };
    let search_range = forward_search_slice_range(buf, accessible, slice_from, slice_to);
    let region_start = search_range.start();
    let slice_start = start.get() - region_start.get();
    let slice_limit = limit.get() - region_start.get();
    // Include assertion context before selecting storage. A failed borrow
    // leaves the gap untouched and falls through to the full two-half view.
    if let Some(found) = buf.with_contiguous_emacs_byte_range(search_range, |text| {
        let syntax = syntax_at(region_start);
        regex_emacs::re_search_with_quit(
            compiled,
            text,
            slice_start,
            slice_limit as isize - slice_start as isize,
            &syntax,
            slice_start,
            quit_ctrl,
        )
    }) {
        return found.map(|(_pos, regs)| (region_start, regs));
    }
    let start_rel = start.get() - accessible.start().get();
    let range_signed = limit.get() as isize - start.get() as isize;
    if let Some(found) = with_gap_halves(buf, accessible, |left, right| {
        let syntax = syntax_at(accessible.start());
        regex_emacs::re_search_segments_with_quit(
            compiled,
            left,
            right,
            start_rel,
            range_signed,
            &syntax,
            start_rel,
            quit_ctrl,
        )
    }) {
        return found.map(|(_pos, regs)| (accessible.start(), regs));
    }
    let syntax = syntax_at(region_start);
    with_buffer_emacs_bytes_for_search(buf, search_range, |text| {
        regex_emacs::re_search_with_quit(
            compiled,
            text,
            slice_start,
            slice_limit as isize - slice_start as isize,
            &syntax,
            slice_start,
            quit_ctrl,
        )
    })
    .map(|(_pos, regs)| (region_start, regs))
}

/// `looking-at`'s counterpart to [`re_search_buffer_regexp`]: one match
/// attempt at `point_pos` over the two gap halves, with GNU's
/// `re_match_2` stop of ZV (`search.c:318`). The gap never moves.
fn re_match_buffer_regexp<S: SyntaxLookup>(
    buf: &Buffer,
    compiled: &CompiledPattern,
    accessible: EmacsByteRange,
    point_pos: EmacsBytePos,
    syntax_at: impl Fn(EmacsBytePos) -> S,
) -> Option<(EmacsBytePos, MatchRegisters)> {
    let mut quit_ctrl = RegexQuitControl::default();
    let mut regs = MatchRegisters::default();
    let base = re_match_buffer_regexp_into_with_quit(
        buf,
        compiled,
        accessible,
        point_pos,
        syntax_at,
        regex_emacs::AnchoredFastmapPolicy::Allow,
        &mut regs,
        &mut quit_ctrl,
    )?;
    Some((base, regs))
}

/// Borrowed view of the buffer's accessible text obtained in a single window
/// query, distinguishing contiguous storage from a two-half gap split.
enum AccessibleTextView<'a> {
    Contiguous(&'a [u8]),
    Split { left: &'a [u8], right: &'a [u8] },
}

#[inline]
fn with_accessible_text_view<R>(
    buf: &Buffer,
    range: EmacsByteRange,
    f: impl FnOnce(AccessibleTextView<'_>) -> R,
) -> Option<R> {
    let start = range.start().get();
    let end = range.end().get();
    if start >= end {
        return Some(f(AccessibleTextView::Contiguous(&[])));
    }
    let (window_start, window_ptr, window_len) = buf.contiguous_window_at(start)?;
    if start < window_start || start - window_start >= window_len {
        return None;
    }
    let left_end = window_start + window_len;
    if left_end >= end {
        // SAFETY: `contiguous_window_at` points at the storage slice covering
        // `[start, end)` and nothing mutates the buffer while `f` runs.
        let slice = unsafe {
            std::slice::from_raw_parts(window_ptr.add(start - window_start), end - start)
        };
        return Some(f(AccessibleTextView::Contiguous(slice)));
    }
    let (right_start, right_ptr, right_len) = buf.contiguous_window_at(left_end)?;
    if right_start != left_end || right_start + right_len < end {
        return None;
    }
    let left_len = left_end - start;
    let right_bytes = end - left_end;
    // SAFETY: both pointers come from `contiguous_window_at` and stay valid
    // until the next buffer mutation.
    let (left, right) = unsafe {
        (
            std::slice::from_raw_parts(window_ptr.add(start - window_start), left_len),
            std::slice::from_raw_parts(right_ptr, right_bytes),
        )
    };
    Some(f(AccessibleTextView::Split { left, right }))
}

#[allow(clippy::too_many_arguments)]
fn re_match_buffer_regexp_into_with_quit<S: SyntaxLookup>(
    buf: &Buffer,
    compiled: &CompiledPattern,
    accessible: EmacsByteRange,
    point_pos: EmacsBytePos,
    syntax_at: impl Fn(EmacsBytePos) -> S,
    fastmap_policy: regex_emacs::AnchoredFastmapPolicy,
    regs: &mut MatchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> Option<EmacsBytePos> {
    let start_rel = point_pos.get() - accessible.start().get();
    let stop_rel = accessible.end().get() - accessible.start().get();
    if let Some(found) = with_accessible_text_view(buf, accessible, |view| match view {
        AccessibleTextView::Contiguous(text) => {
            let syntax = syntax_at(accessible.start());
            regex_emacs::re_match_into_with_quit(
                compiled,
                text,
                start_rel,
                text.len(),
                &syntax,
                start_rel,
                fastmap_policy,
                regs,
                quit_ctrl,
            )
            .map(|_| accessible.start())
        }
        AccessibleTextView::Split { left, right } => {
            // When point sits strictly inside `right`, `left.len()` is a
            // character boundary so at least one full character precedes point
            // inside `right` (`slice_start >= 1`), preserving `^`/`\``/`\b`
            // assertions while running on a contiguous `&[u8]` slice.
            if start_rel > left.len() {
                let region_start = EmacsBytePos::new(accessible.start().get() + left.len());
                let slice_start = start_rel - left.len();
                let syntax = syntax_at(region_start);
                regex_emacs::re_match_into_with_quit(
                    compiled,
                    right,
                    slice_start,
                    right.len(),
                    &syntax,
                    slice_start,
                    fastmap_policy,
                    regs,
                    quit_ctrl,
                )
                .map(|_| region_start)
            } else {
                let syntax = syntax_at(accessible.start());
                regex_emacs::re_match_segments_into_with_quit(
                    compiled,
                    left,
                    right,
                    start_rel,
                    stop_rel,
                    &syntax,
                    start_rel,
                    fastmap_policy,
                    regs,
                    quit_ctrl,
                )
                .map(|_| accessible.start())
            }
        }
    }) {
        return found;
    }
    let region_start = forward_search_slice_start(buf, accessible, point_pos);
    let slice_start = point_pos.get() - region_start.get();
    let slice_range = EmacsByteRange::new(region_start, accessible.end());
    let syntax = syntax_at(region_start);
    with_buffer_emacs_bytes_for_search(buf, slice_range, |text| {
        regex_emacs::re_match_into_with_quit(
            compiled,
            text,
            slice_start,
            text.len(),
            &syntax,
            slice_start,
            fastmap_policy,
            regs,
            quit_ctrl,
        )
    })
    .map(|_| region_start)
}

/// The previous complete character needed by assertions at START.
///
/// The caller first tries the existing contiguous context window, then the
/// two gap halves. Inspecting context must never move the gap: when the
/// preceding character belongs to the other half, the caller keeps the full
/// segmented view. GNU `re_search_2` similarly retains the actual accessible
/// edges and the character before each candidate (`regex-emacs.c:3662`).
///
/// A nonzero window origin keeps that previous character before every
/// candidate, so a local offset zero cannot masquerade as GNU's BEGV.
fn forward_search_slice_start(
    buf: &Buffer,
    accessible: EmacsByteRange,
    start: EmacsBytePos,
) -> EmacsBytePos {
    let region_start = accessible.start();
    // When the region is already one piece -- no edit has parked the gap
    // inside it -- the search reads it as it always did, and the position
    // conversions below are not worth paying for.
    if start <= region_start || buf.has_contiguous_emacs_byte_range(accessible) {
        return region_start;
    }
    // Where the character before START begins.  Reading back over the
    // continuation bytes costs at most four steps; converting START to a
    // character position and back would walk from the nearest stride anchor,
    // which a search must not pay for.
    let previous = start.get() - 1;
    let Some((window_start, window, window_len)) = buf.contiguous_window_at(previous) else {
        return region_start;
    };
    if previous < window_start || previous - window_start >= window_len {
        return region_start;
    }
    let mut context_start = previous;
    if buf.get_multibyte() {
        // SAFETY: the window covers [window_start, window_start + window_len)
        // and nothing mutates the buffer while this reads it.  A window never
        // begins inside a character -- the gap sits on a character boundary --
        // so this stops at the character's first byte.
        while context_start > window_start
            && unsafe { *window.add(context_start - window_start) } & 0xC0 == 0x80
        {
            context_start -= 1;
        }
    }
    let context_start = EmacsBytePos::new(context_start).max(region_start);
    if context_start >= accessible.end() {
        return region_start;
    }
    let context = EmacsByteRange::new(context_start, accessible.end());
    if buf.has_contiguous_emacs_byte_range(context) {
        context_start
    } else {
        // Context crosses storage chunks. Keep the accessible origin so
        // the caller uses the full segmented view or the copy fallback.
        region_start
    }
}

/// A forward match cannot consume beyond LIMIT, but assertions there still
/// inspect the following character. Keep that complete character so `$',
/// `\b' and `\'' see the same context as the full accessible region.
///
/// Requesting the whole suffix moves a distant gap into a bounded search;
/// alternating edits and short searches then move unrelated text every time.
/// Limiting both ends also bounds the copy fallback for chunked backends.
fn forward_search_slice_range(
    buf: &Buffer,
    accessible: EmacsByteRange,
    start: EmacsBytePos,
    limit: EmacsBytePos,
) -> EmacsByteRange {
    let mut context_end = accessible.end();
    if limit < context_end {
        let context_len = if buf.get_multibyte() {
            buf.emacs_byte_at_pos(limit)
                // Lisp bounds are character positions. Keep the full suffix
                // if a raw byte-position caller supplies a non-character bound.
                .filter(|&head| neovm_value::emacs_char::char_head_p(head) && head <= 0xf8)
                .map(neovm_value::emacs_char::bytes_by_char_head)
        } else {
            Some(1)
        };
        if let Some(len) = context_len {
            context_end = EmacsBytePos::new(limit.get().saturating_add(len)).min(context_end);
        }
    }
    let context = EmacsByteRange::new(accessible.start(), context_end);
    EmacsByteRange::new(forward_search_slice_start(buf, context, start), context_end)
}

/// Apply a Lisp-originated regexp to UTF-8 text as a boolean predicate.
///
/// This is the compatibility seam for Lisp-facing APIs that receive an Emacs
/// regexp but do not need match data.  It mirrors GNU's `fast_c_string_match`:
/// matching is case-sensitive, uses the standard syntax table, and reuses the
/// shared compiled-pattern cache.
#[doc(hidden)]
pub fn predicate_match(pattern: &LispString, text: &str) -> Result<bool, EmacsRegexpError> {
    if pattern.is_multibyte() {
        let unibyte_pattern =
            LispString::from_unibyte(neovm_value::emacs_char::str_to_unibyte(pattern.as_bytes()));
        predicate_match_with_case_fold(&unibyte_pattern, text, false, false)
    } else {
        predicate_match_with_case_fold(pattern, text, false, false)
    }
}

/// Case-insensitive counterpart to [`predicate_match`].
///
/// GNU's font APIs use `fast_string_match_ignore_case` for Lisp-supplied
/// patterns.  Keeping that policy as a named operation avoids exposing engine
/// flags or translation tables to callers.
#[doc(hidden)]
pub fn predicate_match_ignore_case(
    pattern: &LispString,
    text: &str,
) -> Result<bool, EmacsRegexpError> {
    predicate_match_with_case_fold(pattern, text, true, true)
}

fn predicate_match_with_case_fold(
    pattern: &LispString,
    text: &str,
    case_fold: bool,
    target_multibyte: bool,
) -> Result<bool, EmacsRegexpError> {
    let syntax = DefaultSyntaxLookup;
    let compiled = compile_lisp_pattern_with_posix_translation(
        pattern,
        case_fold,
        false,
        target_multibyte,
        None,
        &syntax,
    )
    .map_err(EmacsRegexpError::Compile)?;
    let found = regex_emacs::re_search(
        compiled.as_ref(),
        text.as_bytes(),
        0,
        text.len() as isize,
        &syntax,
        STRING_MATCH_AT_DOT_UNREACHABLE,
    );
    if found.is_none() && regex_emacs::take_matcher_overflow() {
        return Err(EmacsRegexpError::MatcherOverflow);
    }
    Ok(found.is_some())
}

/// Match a Tree-sitter predicate regexp against a captured buffer region.
///
/// GNU narrows the parser buffer to the captured node and calls its buffer
/// regexp engine.  Supplying only that region to the matcher gives anchors
/// the same narrowed-buffer bounds while retaining the buffer's syntax and
/// current point for assertions such as `\\=`.
#[doc(hidden)]
pub fn treesit_predicate_match_lisp(
    buf: &Buffer,
    pattern: &LispString,
    range: EmacsByteRange,
) -> Result<bool, String> {
    let syntax = buffer_syntax_lookup(buf);
    let compiled = compile_lisp_pattern_with_posix_translation(
        pattern,
        false,
        false,
        buf.get_multibyte(),
        None,
        &syntax,
    )?;
    let point = buf.point_emacs_byte_pos();
    let point_relative = if point >= range.start() && point <= range.end() {
        point.get() - range.start().get()
    } else {
        usize::MAX
    };
    let found = match with_gap_halves(buf, range, |left, right| {
        regex_emacs::re_search_segments(
            compiled.as_ref(),
            left,
            right,
            0,
            (range.len().get()) as isize,
            &syntax,
            point_relative,
        )
    }) {
        Some(found) => found,
        None => with_buffer_emacs_bytes_for_search(buf, range, |text| {
            regex_emacs::re_search(
                compiled.as_ref(),
                text,
                0,
                text.len() as isize,
                &syntax,
                point_relative,
            )
        }),
    };
    if found.is_none() && regex_emacs::take_matcher_overflow() {
        return Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string());
    }
    Ok(found.is_some())
}

/// Search forward from point for a literal string PATTERN.
///
/// If found, returns the end of match as the point position the caller should
/// apply. If not found, behaviour depends on `noerror`:
/// - `noerror` false: signals `search-failed`
/// - `noerror` true: returns `None` without signaling
///
/// `bound` optionally limits the search to positions <= bound.
/// [`search_forward_into`] with its registers published into a
/// [`BufferSearchSuccess`].
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn search_forward(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
) -> Result<Option<BufferSearchSuccess>, String> {
    let mut regs = SearchRegisters::default();
    let point = search_forward_into(buf, pattern, bound, noerror, case_fold, &mut regs)?;
    Ok(point.map(|point| BufferSearchSuccess::new(buf, point, regs.into_engine_match_data())))
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn search_forward_into(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    out: &mut SearchRegisters,
) -> Result<Option<EmacsBytePos>, String> {
    search_forward_into_with_symbols(
        buf,
        pattern,
        bound,
        noerror,
        case_fold,
        out,
        SymbolMode::Bare,
    )
}

/// How many Emacs characters `bytes` holds. A unibyte buffer counts bytes.
fn emacs_char_count(bytes: &[u8], multibyte: bool) -> usize {
    if !multibyte {
        return bytes.len();
    }
    let mut count = 0;
    let mut at = 0;
    while at < bytes.len() {
        at += emacs_char_step(bytes, at, true);
        count += 1;
    }
    count
}

fn emacs_char_step(bytes: &[u8], at: usize, multibyte: bool) -> usize {
    if !multibyte || at >= bytes.len() {
        return 1;
    }
    let (_code, len) = neovm_value::emacs_char::string_char(&bytes[at..]);
    len.max(1)
}

/// Index of the suffix that holds the last `nchars` characters.
///
/// The gap sits on a character boundary, so walking back over continuation
/// bytes (`10xxxxxx`) lands on character heads. `search.c`'s `boyer_moore`
/// stops each fast scan at `BUFFER_CEILING_OF` (search.c:1940-1957) and the
/// match that crosses the gap is counted in characters, not raw bytes.
fn rewind_emacs_chars(bytes: &[u8], nchars: usize, multibyte: bool) -> usize {
    if nchars == 0 {
        return bytes.len();
    }
    if !multibyte {
        return bytes.len().saturating_sub(nchars);
    }
    let mut at = bytes.len();
    for _ in 0..nchars {
        if at == 0 {
            return 0;
        }
        at -= 1;
        while at > 0 && bytes[at] & 0xC0 == 0x80 {
            at -= 1;
        }
    }
    at
}

fn take_emacs_chars(bytes: &[u8], nchars: usize, multibyte: bool) -> usize {
    if !multibyte {
        return nchars.min(bytes.len());
    }
    let mut at = 0;
    for _ in 0..nchars {
        if at >= bytes.len() {
            break;
        }
        at += emacs_char_step(bytes, at, true);
    }
    at
}

/// A match that starts in `left` and ends in `right`. The window is
/// `nchars - 1` characters on each side of the gap: GNU compares one
/// translated character at a time (`simple_search`, search.c:1556), so a
/// match of N characters can take at most N-1 from one side.
fn straddling_match(
    left: &[u8],
    right: &[u8],
    literal: &[u8],
    multibyte: bool,
    forward: bool,
    find: &impl Fn(&[u8]) -> Option<SliceByteRange>,
) -> Option<SliceByteRange> {
    if literal.is_empty() || left.is_empty() || right.is_empty() {
        return None;
    }
    let nchars = emacs_char_count(literal, multibyte);
    if nchars < 2 {
        return None;
    }
    let keep = nchars - 1;
    let suffix_at = rewind_emacs_chars(left, keep, multibyte);
    let prefix_len = take_emacs_chars(right, keep, multibyte);
    let mut window = Vec::with_capacity(left.len() - suffix_at + prefix_len);
    window.extend_from_slice(&left[suffix_at..]);
    window.extend_from_slice(&right[..prefix_len]);
    let boundary = left.len() - suffix_at;
    let mut off = 0;
    let mut best = None;
    while off < boundary {
        if let Some(matched) = find(&window[off..]) {
            if matched.start() == 0 && matched.end() > boundary - off {
                let hit = matched.shift(suffix_at + off);
                if forward {
                    return Some(hit);
                }
                best = Some(hit);
            }
        }
        let step = emacs_char_step(&window, off, multibyte);
        off += step;
        if step == 0 {
            break;
        }
    }
    best
}

fn match_across_segments(
    left: &[u8],
    right: &[u8],
    literal: &[u8],
    multibyte: bool,
    forward: bool,
    find: &impl Fn(&[u8]) -> Option<SliceByteRange>,
) -> Option<SliceByteRange> {
    if forward {
        if let Some(matched) = find(left) {
            return Some(matched);
        }
        if let Some(matched) = straddling_match(left, right, literal, multibyte, true, find) {
            return Some(matched);
        }
        return find(right).map(|matched| matched.shift(left.len()));
    }
    if let Some(matched) = find(right) {
        return Some(matched.shift(left.len()));
    }
    if let Some(matched) = straddling_match(left, right, literal, multibyte, false, find) {
        return Some(matched);
    }
    find(left)
}

/// The two gap halves of `range`, when the gap is the only split.
///
/// `search_buffer_non_re` (search.c:1298) reads both halves through
/// `BYTE_POS_ADDR` and never calls `move_gap`. A rope or piece-tree range
/// with more than two chunks returns `None` so the caller copies, which is
/// the path those backends already had.
fn with_gap_halves<R>(
    buf: &Buffer,
    range: EmacsByteRange,
    f: impl FnOnce(&[u8], &[u8]) -> R,
) -> Option<R> {
    let start = range.start().get();
    let end = range.end().get();
    if start >= end {
        return None;
    }
    let (window_start, window_ptr, window_len) = buf.contiguous_window_at(start)?;
    if start < window_start || start - window_start >= window_len {
        return None;
    }
    let left_end = window_start + window_len;
    if left_end >= end {
        return None;
    }
    let (right_start, right_ptr, right_len) = buf.contiguous_window_at(left_end)?;
    if right_start != left_end || right_start + right_len < end {
        return None;
    }
    let left_len = left_end - start;
    let right_bytes = end - left_end;
    // SAFETY: `contiguous_window_at` points at the gap half that contains
    // the logical position, and that pointer stays valid until the next
    // text mutation. The two halves do not overlap. This read does not
    // mutate the buffer.
    let left =
        unsafe { std::slice::from_raw_parts(window_ptr.add(start - window_start), left_len) };
    let right = unsafe { std::slice::from_raw_parts(right_ptr, right_bytes) };
    Some(f(left, right))
}

/// Literal search over a buffer span. A contiguous span is borrowed. A span
/// the gap splits is searched in both halves, plus a character-counted
/// window across the gap. The gap stays where the last edit left it.
fn search_literal_span(
    buf: &Buffer,
    range: EmacsByteRange,
    literal: &[u8],
    multibyte: bool,
    forward: bool,
    find: impl Fn(&[u8]) -> Option<SliceByteRange>,
) -> Option<SliceByteRange> {
    if buf.has_contiguous_emacs_byte_range(range) {
        return buf
            .with_contiguous_emacs_byte_range(range, |text| find(text))
            .expect("contiguous buffer range should borrow");
    }
    if let Some(found) = with_gap_halves(buf, range, |left, right| {
        match_across_segments(left, right, literal, multibyte, forward, &find)
    }) {
        return found;
    }
    let mut text = Vec::new();
    buf.copy_emacs_byte_range_to(range, &mut text);
    #[cfg(test)]
    SEARCH_COPIED_BYTES.fetch_add(text.len(), std::sync::atomic::Ordering::Relaxed);
    find(&text)
}

#[doc(hidden)]
pub fn search_forward_into_with_symbols(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    out: &mut SearchRegisters,
    mode: SymbolMode,
) -> Result<Option<EmacsBytePos>, String> {
    let start = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    let limit = bound
        .map(EmacsBytePos::new)
        .unwrap_or(accessible.end())
        .min(accessible.end());

    if start > limit {
        if noerror {
            return Ok(None);
        }
        return Err(format!(
            "Search failed: \"{}\"",
            neovm_value::emacs_char::to_utf8_lossy(pattern.as_bytes())
        ));
    }

    let multibyte = buf.get_multibyte();
    let literal = coerce_pattern_to_buffer_bytes(pattern, multibyte);
    // Both standard and buffer-local tables define the folding equivalence.
    // The fallback is only for a buffer without a valid installed table.
    let translation = buffer_search_translation_with_symbols(buf, case_fold, mode);
    let found = search_literal_span(
        buf,
        EmacsByteRange::new(start, limit),
        &literal,
        multibyte,
        true,
        |text| match &translation {
            Some(trt) => canon_fold_literal_find(text, &literal, multibyte, trt),
            None => literal_find_emacs_bytes(text, &literal, multibyte, case_fold),
        },
    );

    if let Some(found) = found {
        let matched = found.to_buffer_byte_range(start);
        out.set_single_group(matched);
        Ok(Some(matched.end()))
    } else if noerror {
        // When noerror is t, don't move point.
        // When noerror is a value, move point to bound.
        Ok(None)
    } else {
        Err(format!(
            "Search failed: \"{}\"",
            neovm_value::emacs_char::to_utf8_lossy(pattern.as_bytes())
        ))
    }
}

/// Search backward from point for a literal string PATTERN.
///
/// If found, returns the beginning of match as the point position the caller
/// should apply.
/// [`search_backward_into`] with its registers published into a
/// [`BufferSearchSuccess`].
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn search_backward(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
) -> Result<Option<BufferSearchSuccess>, String> {
    let mut regs = SearchRegisters::default();
    let point = search_backward_into(buf, pattern, bound, noerror, case_fold, &mut regs)?;
    Ok(point.map(|point| BufferSearchSuccess::new(buf, point, regs.into_engine_match_data())))
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn search_backward_into(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    out: &mut SearchRegisters,
) -> Result<Option<EmacsBytePos>, String> {
    search_backward_into_with_symbols(
        buf,
        pattern,
        bound,
        noerror,
        case_fold,
        out,
        SymbolMode::Bare,
    )
}

#[doc(hidden)]
pub fn search_backward_into_with_symbols(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    out: &mut SearchRegisters,
    mode: SymbolMode,
) -> Result<Option<EmacsBytePos>, String> {
    let end = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    let limit = bound
        .map(EmacsBytePos::new)
        .unwrap_or(accessible.start())
        .max(accessible.start());

    if end < limit {
        if noerror {
            return Ok(None);
        }
        return Err(format!(
            "Search failed: \"{}\"",
            neovm_value::emacs_char::to_utf8_lossy(pattern.as_bytes())
        ));
    }

    let multibyte = buf.get_multibyte();
    let literal = coerce_pattern_to_buffer_bytes(pattern, multibyte);
    let translation = buffer_search_translation_with_symbols(buf, case_fold, mode);
    let found = search_literal_span(
        buf,
        EmacsByteRange::new(limit, end),
        &literal,
        multibyte,
        false,
        |text| match &translation {
            Some(trt) => canon_fold_literal_rfind(text, &literal, multibyte, trt),
            None => literal_rfind_emacs_bytes(text, &literal, multibyte, case_fold),
        },
    );

    if let Some(found) = found {
        let matched = found.to_buffer_byte_range(limit);
        out.set_single_group(matched);
        Ok(Some(matched.start()))
    } else if noerror {
        Ok(None)
    } else {
        Err(format!(
            "Search failed: \"{}\"",
            neovm_value::emacs_char::to_utf8_lossy(pattern.as_bytes())
        ))
    }
}

/// Issue #131: coerce a literal search pattern to the buffer's multibyteness the
/// way GNU does, producing Emacs internal-encoding bytes directly — no storage
/// round-trip.
///
/// This mirrors GNU `search_buffer_non_re` (search.c:1319-1343), which coerces
/// the *pattern* to the *buffer's* multibyteness via `copy_text` before the
/// byte/char comparison:
///   - same multibyteness  → raw bytes as-is;
///   - unibyte pattern, multibyte buffer → widen via `str_to_multibyte`
///     (each raw byte becomes an eight-bit character);
///   - multibyte pattern, unibyte buffer → narrow via `str_to_unibyte`
///     (each char collapses to its low byte `c & 0xFF`, one byte per char).
///
/// The last case is what makes a genuine multibyte sequence fail to match the
/// equal raw bytes in a unibyte buffer: e.g. searching for the multibyte char
/// é (internal bytes C3 A9) in a unibyte buffer narrows the pattern to the
/// single byte 0xE9, so it cannot spuriously match the C3 A9 byte pair. (GNU
/// uses `copy_text`, NOT `string-as-unibyte`, which would reinterpret the
/// internal bytes and produce the wrong, raw-byte match.)
fn coerce_pattern_to_buffer_bytes(
    pattern: &neovm_value::heap_types::LispString,
    buf_multibyte: bool,
) -> std::borrow::Cow<'_, [u8]> {
    // U2.8: the pattern's own bytes whenever the coercion is the identity --
    // the same multibyteness, or all ASCII, whose bytes both conversions
    // keep -- instead of a copy per search call.
    if neovm_value::builtin_frontend::builtin_frontend_on()
        && (pattern.is_multibyte() == buf_multibyte || pattern.as_bytes().is_ascii())
    {
        return std::borrow::Cow::Borrowed(pattern.as_bytes());
    }
    std::borrow::Cow::Owned(if pattern.is_multibyte() == buf_multibyte {
        pattern.as_bytes().to_vec()
    } else if buf_multibyte {
        neovm_value::emacs_char::str_to_multibyte(pattern.as_bytes())
    } else {
        neovm_value::emacs_char::str_to_unibyte(pattern.as_bytes())
    })
}

/// Search forward from point for a regex PATTERN.
///
/// If found, returns the end of match as the point position the caller should
/// apply.
/// Updates match data with capture groups.
#[allow(dead_code)] // crate-private raw search seam exercised by unit tests
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn re_search_forward(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
) -> Result<Option<BufferSearchSuccess>, String> {
    re_search_forward_with_posix(buf, pattern, bound, noerror, case_fold, false)
}

/// POSIX longest-match variant of [`re_search_forward`] used by
/// `posix-search-forward`. See GNU `src/search.c:Fposix_search_forward`.
#[allow(dead_code)] // crate-private raw search seam exercised by unit tests
pub(crate) fn re_search_forward_with_posix(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
) -> Result<Option<BufferSearchSuccess>, String> {
    let start = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    let limit = bound
        .map(EmacsBytePos::new)
        .unwrap_or(accessible.end())
        .min(accessible.end());

    if start > limit {
        if noerror {
            return Ok(None);
        }
        return Err(format!(
            "Search failed: \"{}\"",
            neovm_value::emacs_char::to_utf8_lossy(pattern.as_bytes())
        ));
    }

    let multibyte = buf.get_multibyte();
    let syn = buffer_syntax_lookup(buf);
    let compiled =
        compile_search_pattern_with_posix(&pattern_for_compile(pattern), case_fold, posix, &syn)?;

    let md_opt = match &compiled {
        // A literal pattern is searched over the gap halves in place, like
        // `search-forward`: GNU's literal search reads both halves through
        // BYTE_POS_ADDR and never moves the gap (search.c:1298/1556).
        CompiledSearchPattern::Literal(literal) => search_literal_span(
            buf,
            EmacsByteRange::new(start, limit),
            literal,
            multibyte,
            true,
            |text| literal_find_emacs_bytes(text, literal, multibyte, case_fold),
        )
        .map(|matched| EngineMatchData::single(matched.to_buffer_byte_range(start))),
        CompiledSearchPattern::Emacs(cp) => re_search_buffer_regexp(
            buf,
            cp.as_ref(),
            accessible.range(),
            start,
            limit,
            true,
            |_| buffer_syntax_lookup(buf),
        )
        .map(|(base, regs)| buffer_engine_match_data_from_registers(&regs, base)),
    };

    if md_opt.is_none()
        && matches!(compiled, CompiledSearchPattern::Emacs(_))
        && regex_emacs::take_matcher_overflow()
    {
        // GNU search.c:matcher_overflow — a -2 from the matcher is an
        // error, not a search failure.
        return Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string());
    }
    if let Some(engine_match) = md_opt {
        let point = engine_match.group(0).unwrap().end();
        Ok(Some(BufferSearchSuccess::new(buf, point, engine_match)))
    } else if noerror {
        Ok(None)
    } else {
        Err(format!(
            "Search failed: \"{}\"",
            neovm_value::emacs_char::to_utf8_lossy(pattern.as_bytes())
        ))
    }
}

/// Search backward from point for a regex PATTERN.
///
/// If found, returns the beginning of match as the point position the caller
/// should apply.
/// Updates match data with capture groups.
#[allow(dead_code)] // crate-private raw search seam exercised by unit tests
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn re_search_backward(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
) -> Result<Option<BufferSearchSuccess>, String> {
    re_search_backward_with_posix(buf, pattern, bound, noerror, case_fold, false)
}

/// POSIX longest-match variant of [`re_search_backward`] used by
/// `posix-search-backward`. See GNU `src/search.c:Fposix_search_backward`.
#[allow(dead_code)] // crate-private raw search seam exercised by unit tests
pub(crate) fn re_search_backward_with_posix(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
) -> Result<Option<BufferSearchSuccess>, String> {
    let end = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    let limit = bound
        .map(EmacsBytePos::new)
        .unwrap_or(accessible.start())
        .max(accessible.start());

    if end < limit {
        if noerror {
            return Ok(None);
        }
        return Err(format!(
            "Search failed: \"{}\"",
            neovm_value::emacs_char::to_utf8_lossy(pattern.as_bytes())
        ));
    }

    let multibyte = buf.get_multibyte();
    let syn = buffer_syntax_lookup(buf);
    let compiled =
        compile_search_pattern_with_posix(&pattern_for_compile(pattern), case_fold, posix, &syn)?;

    let md_opt = match &compiled {
        CompiledSearchPattern::Literal(literal) => search_literal_span(
            buf,
            EmacsByteRange::new(limit, end),
            literal,
            multibyte,
            false,
            |text| literal_rfind_emacs_bytes(text, literal, multibyte, case_fold),
        )
        .map(|matched| EngineMatchData::single(matched.to_buffer_byte_range(limit))),
        CompiledSearchPattern::Emacs(cp) => re_search_buffer_regexp(
            buf,
            cp.as_ref(),
            accessible.range(),
            end,
            limit,
            false,
            |_| buffer_syntax_lookup(buf),
        )
        .map(|(base, regs)| buffer_engine_match_data_from_registers(&regs, base)),
    };

    if md_opt.is_none()
        && matches!(compiled, CompiledSearchPattern::Emacs(_))
        && regex_emacs::take_matcher_overflow()
    {
        return Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string());
    }
    if let Some(engine_match) = md_opt {
        let point = engine_match.group(0).unwrap().start();
        Ok(Some(BufferSearchSuccess::new(buf, point, engine_match)))
    } else if noerror {
        Ok(None)
    } else {
        Err(format!(
            "Search failed: \"{}\"",
            neovm_value::emacs_char::to_utf8_lossy(pattern.as_bytes())
        ))
    }
}

/// Build the case-fold translate table for a search in `buf`: the buffer's
/// case-canon table (GNU's search `trt`), including an installed standard
/// table. Mirrors GNU search.c installing `BVAR (current_buffer, case_canon_table)`.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn buffer_search_translation(
    buf: &Buffer,
    case_fold: bool,
) -> Option<std::rc::Rc<CaseTranslation>> {
    buffer_search_translation_with_symbols(buf, case_fold, SymbolMode::Bare)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn buffer_search_translation_with_symbols(
    buf: &Buffer,
    case_fold: bool,
    mode: SymbolMode,
) -> Option<std::rc::Rc<CaseTranslation>> {
    let table = buffer_search_translation_table_with_symbols(buf, case_fold, mode)?;
    // One-entry per-thread cache keyed by table IDENTITY: rebuilding the
    // translation per search left its lazy 0..256 memo permanently cold, so
    // every anchor-enumeration and verify lookup walked the char-table
    // (+650M Ir on a literal-search sweep). Identity keying is the
    // established policy — the compiled-pattern cache and GNU's own
    // `compile_pattern` (search.c, `EQ (cp->buf.translate, translate)`)
    // both key cached translations the same way. The existing translation
    // owns its policy, so checking it also prevents cross-policy memo reuse.
    Some(LITERAL_TRT_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((bits, trt)) = cache.as_ref()
            && *bits == table.bits()
            && trt.symbol_mode() == mode
        {
            return trt.clone();
        }
        let trt = std::rc::Rc::new(CaseTranslation::from_char_table_with_symbols(table, mode));
        *cache = Some((table.bits(), trt.clone()));
        trt
    }))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// The case-canon table alone, for the regexp-compile path: the compiled
/// pattern builds (and caches) its own `CaseTranslation`, so handing compile
/// a prebuilt 1KB memo per call would be waste the cache-hit path discards.
fn buffer_search_translation_table(
    buf: &Buffer,
    case_fold: bool,
) -> Option<neovm_value::value::Value> {
    if !case_fold {
        return None;
    }
    crate::emacs_core::casetab::buffer_case_canon_table(buf)
}

/// [`re_search_forward_lisp_with_posix_into`] with its registers published into a
/// [`BufferSearchSuccess`].
#[doc(hidden)]
pub fn re_search_forward_lisp_with_posix(
    buf: &Buffer,
    pattern: &LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
    match_context: BufferRegexpMatchContext<'_>,
) -> Result<Option<BufferSearchSuccess>, String> {
    let mut regs = SearchRegisters::default();
    let point = re_search_forward_lisp_with_posix_into(
        buf,
        pattern,
        bound,
        noerror,
        case_fold,
        posix,
        match_context,
        &mut regs,
    )?;
    Ok(point.map(|point| BufferSearchSuccess::new(buf, point, regs.into_engine_match_data())))
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn re_search_forward_lisp_with_posix_into(
    buf: &Buffer,
    pattern: &LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
) -> Result<Option<EmacsBytePos>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    re_search_forward_lisp_with_posix_into_with_quit(
        buf,
        pattern,
        bound,
        noerror,
        case_fold,
        posix,
        match_context,
        out,
        &mut quit_ctrl,
    )
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn re_search_forward_lisp_with_posix_and_whitespace(
    buf: &Buffer,
    pattern: &LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
    whitespace_regexp: Option<&[u8]>,
    match_context: BufferRegexpMatchContext<'_>,
) -> Result<Option<BufferSearchSuccess>, String> {
    let mut regs = SearchRegisters::default();
    let mut quit_ctrl = RegexQuitControl::default();
    let point = re_search_forward_lisp_with_posix_and_whitespace_into_with_quit(
        buf,
        pattern,
        bound,
        noerror,
        case_fold,
        posix,
        whitespace_regexp,
        match_context,
        &mut regs,
        &mut quit_ctrl,
    )?;
    Ok(point.map(|point| BufferSearchSuccess::new(buf, point, regs.into_engine_match_data())))
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn re_search_forward_lisp_with_posix_into_with_quit(
    buf: &Buffer,
    pattern: &LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<EmacsBytePos>, String> {
    re_search_forward_lisp_with_posix_and_whitespace_into_with_quit(
        buf,
        pattern,
        bound,
        noerror,
        case_fold,
        posix,
        None,
        match_context,
        out,
        quit_ctrl,
    )
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn re_search_forward_lisp_with_posix_and_whitespace_into_with_quit(
    buf: &Buffer,
    pattern: &LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
    whitespace_regexp: Option<&[u8]>,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<EmacsBytePos>, String> {
    // GNU `re-search-forward` on a buffer drives the matcher with raw buffer
    // byte positions (`PT_BYTE`, `BEGV_BYTE`, `ZV_BYTE`), even when the
    // pattern itself is a Lisp string.
    let start = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    let limit = bound
        .map(EmacsBytePos::new)
        .unwrap_or(accessible.end())
        .min(accessible.end());

    if start > limit {
        if noerror {
            return Ok(None);
        }
        return Err("Search failed".to_string());
    }

    let syn = buffer_syntax_lookup_with_word_boundary(buf, match_context.word_boundary);
    let compiled = compile_lisp_pattern_with_posix_translation_and_whitespace(
        pattern,
        case_fold,
        posix,
        buf.get_multibyte(),
        buffer_search_translation_table_with_symbols(buf, case_fold, syn.symbol_mode()),
        whitespace_regexp,
        &syn,
    )?;

    let search_result = re_search_buffer_with_match_context(
        buf,
        compiled.as_ref(),
        accessible.range(),
        start,
        limit,
        true,
        match_context,
        quit_ctrl,
    );
    if search_result.is_none() && regex_emacs::take_matcher_overflow() {
        return Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string());
    }
    if let Some((base, regs)) = search_result {
        let group0 = out.set_engine_registers(regs, base);
        Ok(Some(group0.end()))
    } else if noerror {
        Ok(None)
    } else {
        Err("Search failed".to_string())
    }
}

/// `re_search_forward_lisp_with_posix` for a pattern the caller already
/// compiled: the same search, no second pattern-cache probe.
#[doc(hidden)]
pub fn re_search_forward_compiled_into(
    buf: &Buffer,
    compiled: &CompiledPattern,
    bound: Option<usize>,
    noerror: bool,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
) -> Result<Option<EmacsBytePos>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    re_search_forward_compiled_into_with_quit(
        buf,
        compiled,
        bound,
        noerror,
        match_context,
        out,
        &mut quit_ctrl,
    )
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn re_search_forward_compiled_into_with_quit(
    buf: &Buffer,
    compiled: &CompiledPattern,
    bound: Option<usize>,
    noerror: bool,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<EmacsBytePos>, String> {
    // GNU `re-search-forward` on a buffer drives the matcher with raw buffer
    // byte positions (`PT_BYTE`, `BEGV_BYTE`, `ZV_BYTE`), even when the
    // pattern itself is a Lisp string.
    let start = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    let limit = bound
        .map(EmacsBytePos::new)
        .unwrap_or(accessible.end())
        .min(accessible.end());

    if start > limit {
        if noerror {
            return Ok(None);
        }
        return Err("Search failed".to_string());
    }

    let search_result = re_search_buffer_with_match_context(
        buf,
        compiled,
        accessible.range(),
        start,
        limit,
        true,
        match_context,
        quit_ctrl,
    );
    if search_result.is_none() && regex_emacs::take_matcher_overflow() {
        return Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string());
    }
    if let Some((base, regs)) = search_result {
        let group0 = out.set_engine_registers(regs, base);
        Ok(Some(group0.end()))
    } else if noerror {
        Ok(None)
    } else {
        Err("Search failed".to_string())
    }
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn re_search_backward_lisp_with_posix_into(
    buf: &Buffer,
    pattern: &LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
) -> Result<Option<EmacsBytePos>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    re_search_backward_lisp_with_posix_into_with_quit(
        buf,
        pattern,
        bound,
        noerror,
        case_fold,
        posix,
        match_context,
        out,
        &mut quit_ctrl,
    )
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn re_search_backward_lisp_with_posix_into_with_quit(
    buf: &Buffer,
    pattern: &LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<EmacsBytePos>, String> {
    re_search_backward_lisp_with_posix_and_whitespace_into_with_quit(
        buf,
        pattern,
        bound,
        noerror,
        case_fold,
        posix,
        None,
        match_context,
        out,
        quit_ctrl,
    )
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn re_search_backward_lisp_with_posix_and_whitespace_into_with_quit(
    buf: &Buffer,
    pattern: &LispString,
    bound: Option<usize>,
    noerror: bool,
    case_fold: bool,
    posix: bool,
    whitespace_regexp: Option<&[u8]>,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<EmacsBytePos>, String> {
    // GNU `re-search-backward` likewise uses buffer byte positions
    // throughout, not character positions.
    let end = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    let limit = bound
        .map(EmacsBytePos::new)
        .unwrap_or(accessible.start())
        .max(accessible.start());

    if end < limit {
        if noerror {
            return Ok(None);
        }
        return Err("Search failed".to_string());
    }

    let syn = buffer_syntax_lookup_with_word_boundary(buf, match_context.word_boundary);
    let compiled = compile_lisp_pattern_with_posix_translation_and_whitespace(
        pattern,
        case_fold,
        posix,
        buf.get_multibyte(),
        buffer_search_translation_table_with_symbols(buf, case_fold, syn.symbol_mode()),
        whitespace_regexp,
        &syn,
    )?;

    let search_result = re_search_buffer_with_match_context(
        buf,
        compiled.as_ref(),
        accessible.range(),
        end,
        limit,
        false,
        match_context,
        quit_ctrl,
    );
    if search_result.is_none() && regex_emacs::take_matcher_overflow() {
        return Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string());
    }
    if let Some((base, regs)) = search_result {
        let group0 = out.set_engine_registers(regs, base);
        Ok(Some(group0.start()))
    } else if noerror {
        Ok(None)
    } else {
        Err("Search failed".to_string())
    }
}

/// Backward search with an already prepared pattern; no second cache probe.
#[doc(hidden)]
pub fn re_search_backward_compiled_into(
    buf: &Buffer,
    compiled: &CompiledPattern,
    bound: Option<usize>,
    noerror: bool,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
) -> Result<Option<EmacsBytePos>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    re_search_backward_compiled_into_with_quit(
        buf,
        compiled,
        bound,
        noerror,
        match_context,
        out,
        &mut quit_ctrl,
    )
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn re_search_backward_compiled_into_with_quit(
    buf: &Buffer,
    compiled: &CompiledPattern,
    bound: Option<usize>,
    noerror: bool,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<EmacsBytePos>, String> {
    // GNU `re-search-backward` likewise uses buffer byte positions
    // throughout, not character positions.
    let end = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    let limit = bound
        .map(EmacsBytePos::new)
        .unwrap_or(accessible.start())
        .max(accessible.start());

    if end < limit {
        if noerror {
            return Ok(None);
        }
        return Err("Search failed".to_string());
    }

    let search_result = re_search_buffer_with_match_context(
        buf,
        compiled,
        accessible.range(),
        end,
        limit,
        false,
        match_context,
        quit_ctrl,
    );
    if search_result.is_none() && regex_emacs::take_matcher_overflow() {
        return Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string());
    }
    if let Some((base, regs)) = search_result {
        let group0 = out.set_engine_registers(regs, base);
        Ok(Some(group0.start()))
    } else if noerror {
        Ok(None)
    } else {
        Err("Search failed".to_string())
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// Test if text after point matches PATTERN (without moving point).
///
/// Returns `true` if the regex matches starting exactly at point, and
/// updates match data.
#[allow(dead_code)] // crate-private raw search seam exercised by unit tests
pub(crate) fn looking_at(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    case_fold: bool,
) -> Result<Option<MatchData>, String> {
    looking_at_with_posix(buf, pattern, case_fold, false)
}

/// POSIX longest-match variant of [`looking_at`] used by
/// `posix-looking-at`. See GNU `src/search.c:Fposix_looking_at`.
#[allow(dead_code)] // crate-private raw search seam exercised by unit tests
pub(crate) fn looking_at_with_posix(
    buf: &Buffer,
    pattern: &neovm_value::heap_types::LispString,
    case_fold: bool,
    posix: bool,
) -> Result<Option<MatchData>, String> {
    let start = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    if start > accessible.end() {
        return Ok(None);
    }

    let multibyte = buf.get_multibyte();
    let syn = buffer_syntax_lookup(buf);
    let compiled =
        compile_search_pattern_with_posix(&pattern_for_compile(pattern), case_fold, posix, &syn)?;

    let engine_match = match &compiled {
        CompiledSearchPattern::Literal(literal) => {
            // `looking-at' compares only a bounded prefix at point. Gather
            // just that prefix: a literal whose match crosses the gap needs
            // no region copy, and the gap never moves. Case folding may map
            // a literal character to a haystack character of up to four
            // bytes, hence the 4x bound.
            let window_end = EmacsBytePos::new(
                start
                    .get()
                    .saturating_add(literal.len().saturating_mul(4))
                    .saturating_add(4)
                    .min(accessible.end().get()),
            );
            let window = EmacsByteRange::new(start, window_end);
            let matched = if let Some(matched) =
                buf.with_contiguous_emacs_byte_range(window, |text| {
                    literal_find_emacs_bytes(text, literal, multibyte, case_fold)
                        .is_some_and(|matched| matched.start() == 0)
                }) {
                matched
            } else {
                let mut text = Vec::with_capacity(window.len().get());
                buf.copy_emacs_byte_range_to(window, &mut text);
                #[cfg(test)]
                SEARCH_COPIED_BYTES.fetch_add(text.len(), std::sync::atomic::Ordering::Relaxed);
                literal_find_emacs_bytes(&text, literal, multibyte, case_fold)
                    .is_some_and(|matched| matched.start() == 0)
            };
            matched.then(|| {
                let full_match = SliceByteRange::new(0, literal.len()).to_buffer_byte_range(start);
                EngineMatchData::single(full_match)
            })
        }
        CompiledSearchPattern::Emacs(cp) => {
            re_match_buffer_regexp(buf, cp.as_ref(), accessible.range(), start, |_| {
                buffer_syntax_lookup(buf)
            })
            .map(|(base, regs)| buffer_engine_match_data_from_registers(&regs, base))
        }
    };
    Ok(engine_match.map(|engine_match| engine_match.publish_buffer(buf)))
}

#[doc(hidden)]
pub fn looking_at_lisp_with_posix(
    buf: &Buffer,
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    match_context: BufferRegexpMatchContext<'_>,
) -> Result<Option<MatchData>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    looking_at_lisp_with_posix_with_quit(
        buf,
        pattern,
        case_fold,
        posix,
        match_context,
        &mut quit_ctrl,
    )
}

#[doc(hidden)]
pub fn looking_at_lisp_with_posix_with_quit(
    buf: &Buffer,
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    match_context: BufferRegexpMatchContext<'_>,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<MatchData>, String> {
    looking_at_lisp_with_posix_and_whitespace_with_quit(
        buf,
        pattern,
        case_fold,
        posix,
        None,
        match_context,
        quit_ctrl,
    )
}

#[doc(hidden)]
pub fn looking_at_lisp_with_posix_and_whitespace_with_quit(
    buf: &Buffer,
    pattern: &LispString,
    case_fold: bool,
    posix: bool,
    whitespace_regexp: Option<&[u8]>,
    match_context: BufferRegexpMatchContext<'_>,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<MatchData>, String> {
    // GNU `Flooking_at` (`src/search.c:fast_looking_at`) operates on
    // byte offsets throughout: `BEGV_BYTE`, `PT_BYTE`, `ZV_BYTE`, and
    // the matcher's start/limit are all byte positions into the raw
    // gap-buffer text. Neomacs `buf.pt` / `buf.begv` / `buf.zv` are
    // *character* positions, so feeding them straight into the
    // byte-based regex engine breaks on any multibyte buffer — the
    // start position lands mid-UTF-8-sequence and the pattern fails
    // to match even when the char at `buf.pt` would have matched.
    let start = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    if start > accessible.end() {
        return Ok(None);
    }

    let compiled = compile_lisp_pattern_for_buffer(
        buf,
        pattern,
        case_fold,
        posix,
        whitespace_regexp,
        match_context.word_boundary.symbol_mode(),
    )?;

    let mut regs = MatchRegisters::default();
    let engine_match = re_match_buffer_with_match_context_into(
        buf,
        compiled.as_ref(),
        accessible.range(),
        start,
        match_context,
        &mut regs,
        quit_ctrl,
    )
    .map(|base| buffer_engine_match_data_from_registers(&regs, base));
    Ok(engine_match.map(|engine_match| engine_match.publish_buffer(buf)))
}

/// `looking_at_lisp_with_posix` for a pattern the caller already compiled
/// (from `buffer_regexp_syntax_dependency_compiled`): the same match with no
/// second pattern-cache probe.
#[doc(hidden)]
pub fn looking_at_compiled(
    buf: &Buffer,
    compiled: &CompiledPattern,
    match_context: BufferRegexpMatchContext<'_>,
) -> Result<Option<MatchData>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    looking_at_compiled_with_quit(buf, compiled, match_context, &mut quit_ctrl)
}

#[doc(hidden)]
pub fn looking_at_compiled_with_quit(
    buf: &Buffer,
    compiled: &CompiledPattern,
    match_context: BufferRegexpMatchContext<'_>,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<MatchData>, String> {
    let start = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    if start > accessible.end() {
        return Ok(None);
    }
    let mut regs = MatchRegisters::default();
    let engine_match = re_match_buffer_with_match_context_into(
        buf,
        compiled,
        accessible.range(),
        start,
        match_context,
        &mut regs,
        quit_ctrl,
    )
    .map(|base| buffer_engine_match_data_from_registers(&regs, base));
    Ok(engine_match.map(|engine_match| engine_match.publish_buffer(buf)))
}

/// Length in Emacs bytes of COMPILED's match at AT, or `None` when the text
/// there does not match: GNU `fast_looking_at` (`src/search.c`) on a buffer.
///
/// The match may look back to BEGV and forward to ZV, and it leaves the match
/// data alone.
#[doc(hidden)]
pub fn match_len_at_compiled(
    buf: &Buffer,
    compiled: &CompiledPattern,
    at: EmacsBytePos,
    match_context: BufferRegexpMatchContext<'_>,
) -> Option<neovm_edit::buffer::EmacsByteLen> {
    let accessible = buf.accessible_emacs_byte_region();
    if at < accessible.start() || at > accessible.end() {
        return None;
    }
    let mut regs = MatchRegisters::default();
    let base = re_match_buffer_with_match_context_into(
        buf,
        compiled,
        accessible.range(),
        at,
        match_context,
        &mut regs,
        &mut RegexQuitControl::default(),
    )?;
    let whole = regs.iter_groups().next().flatten()?;
    Some(
        whole
            .to_buffer_byte_range(base)
            .end()
            .saturating_offset_from(at),
    )
}

/// [`looking_at_compiled`] into the caller's register storage: `true` when
/// the pattern matches at point, with the match's registers in OUT for
/// [`SearchRegisters::publish_buffer_into`]. The match data is published in
/// place instead of built and moved (U2.8).
#[doc(hidden)]
pub fn looking_at_compiled_into(
    buf: &Buffer,
    compiled: &CompiledPattern,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
) -> bool {
    let mut quit_ctrl = RegexQuitControl::default();
    looking_at_compiled_into_with_quit(buf, compiled, match_context, out, &mut quit_ctrl)
}

#[doc(hidden)]
pub fn looking_at_compiled_into_with_quit(
    buf: &Buffer,
    compiled: &CompiledPattern,
    match_context: BufferRegexpMatchContext<'_>,
    out: &mut SearchRegisters,
    quit_ctrl: &mut RegexQuitControl,
) -> bool {
    let start = buf.point_emacs_byte_pos();
    let accessible = buf.accessible_emacs_byte_region();
    if start > accessible.end() {
        return false;
    }
    let regs = out.prepare_engine_registers_mut();
    match re_match_buffer_with_match_context_into(
        buf,
        compiled,
        accessible.range(),
        start,
        match_context,
        regs,
        quit_ctrl,
    ) {
        Some(base) => {
            out.finish_engine_registers(base);
            true
        }
        None => false,
    }
}

#[cfg(test)]
/// Test whether STRING matches PATTERN starting at byte offset 0.
///
/// Returns `true` if the regex matches at the beginning of STRING and updates
/// match data using character positions, mirroring `looking-at` semantics on a
/// string-backed source.
pub(crate) fn looking_at_string(
    pattern: &str,
    string: &str,
    case_fold: bool,
    match_data: &mut Option<MatchData>,
) -> Result<bool, String> {
    looking_at_string_with_syntax(pattern, string, case_fold, &DefaultSyntaxLookup, match_data)
}

/// Match a native Lisp regexp against a Rust-owned Unicode string using the
/// explicitly captured syntax and category tables, without case folding.
///
/// The `LispString` pattern preserves Emacs multibyte and raw-byte regexp
/// characters.  Lisp-generated regexps can be valid Lisp strings without
/// being valid UTF-8; forcing them through `&str` would either reject or alter
/// the pattern before the Emacs regexp compiler sees it.  GNU's internal
/// `fast_looking_at` also classifies `\s` and `\c` through the current buffer
/// even when its bytes come from a separate string, so its classification
/// remains an explicit input instead of falling back to standard tables.
///
/// Return only the match's character length. Composition tries rules against
/// successive suffixes of a layout chunk; owning each searched suffix and
/// publishing all capture groups would repeatedly copy and count the whole
/// remaining chunk even when the rule fails immediately.
pub(crate) fn looking_at_lisp_pattern_length_with_syntax(
    pattern: &LispString,
    string: &str,
    syntax: &dyn SyntaxLookup,
) -> Result<Option<usize>, String> {
    let compiled =
        compile_lisp_pattern_with_posix_translation(pattern, false, false, true, None, syntax)?;
    let text_bytes = string.as_bytes();
    Ok(regex_emacs::re_match(
        compiled.as_ref(),
        text_bytes,
        0,
        text_bytes.len(),
        syntax,
        0,
    )
    .map(|(end, _regs)| neovm_value::emacs_char::byte_to_char_pos(text_bytes, end)))
}

#[cfg(test)]
fn looking_at_string_with_syntax(
    pattern: &str,
    string: &str,
    case_fold: bool,
    syntax: &dyn SyntaxLookup,
    match_data: &mut Option<MatchData>,
) -> Result<bool, String> {
    match compile_search_pattern_with_posix(
        &neovm_value::heap_types::LispString::from_utf8(pattern),
        case_fold,
        false,
        syntax,
    )? {
        CompiledSearchPattern::Literal(literal) => {
            let matched = literal_find_emacs_bytes(string.as_bytes(), &literal, true, case_fold)
                .is_some_and(|matched| matched.start() == 0);
            if !matched {
                return Ok(false);
            }
            *match_data = Some(string_char_match_data(
                SearchedString::Owned(LispString::from_utf8(string)),
                single_group_match_data(SliceByteRange::new(0, literal.len())),
            ));
            Ok(true)
        }
        CompiledSearchPattern::Emacs(cp) => {
            let text_bytes = string.as_bytes();
            if let Some((_end, regs)) =
                regex_emacs::re_match(cp.as_ref(), text_bytes, 0, text_bytes.len(), syntax, 0)
            {
                let byte_md = engine_match_data_from_registers(&regs, EmacsBytePos::new(0));
                *match_data = Some(string_char_match_data(
                    SearchedString::Owned(LispString::from_utf8(string)),
                    byte_md,
                ));
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
/// Match a regex against a string (not a buffer).
///
/// `start` is the byte offset within `string` to begin matching.
/// Returns the CHARACTER position of the start of the match (relative
/// to the whole string, not `start`), or `None` if no match.
/// Updates match data with capture groups in CHARACTER positions;
/// stores the searched string.
pub(crate) fn string_match_full_with_case_fold(
    pattern: &str,
    string: &str,
    start: usize,
    case_fold: bool,
    match_data: &mut Option<MatchData>,
) -> Result<Option<usize>, String> {
    string_match_full_with_case_fold_and_posix(pattern, string, start, case_fold, false, match_data)
}

#[cfg(any(test, feature = "test-support"))]
/// POSIX longest-match variant of [`string_match_full_with_case_fold`]
/// used by `posix-string-match`. See GNU `src/search.c:Fposix_string_match`.
pub(crate) fn string_match_full_with_case_fold_and_posix(
    pattern: &str,
    string: &str,
    start: usize,
    case_fold: bool,
    posix: bool,
    match_data: &mut Option<MatchData>,
) -> Result<Option<usize>, String> {
    string_match_full_with_case_fold_source_posix(
        pattern,
        string,
        SearchedString::Owned(LispString::from_utf8(string)),
        start,
        case_fold,
        posix,
        match_data,
    )
}

/// Engine-test convenience: match under [`DefaultSyntaxLookup`]. Production
/// string matches must carry their syntax state -- the `string-match`
/// builtins thread the current buffer's tables explicitly, and the internal
/// `fast_string_match` analogues go through
/// `crate::emacs_core::builtins::search::FastStringMatchSyntax` -- so this
/// bypass exists only for tests of the matcher itself.
#[cfg(test)]
pub(crate) fn string_match_full_with_case_fold_source_lisp(
    pattern: &str,
    string: &neovm_value::heap_types::LispString,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    match_data: &mut Option<MatchData>,
) -> Result<Option<usize>, String> {
    string_match_full_with_case_fold_source_lisp_posix(
        pattern,
        string,
        searched_string,
        start,
        case_fold,
        false,
        match_data,
    )
}

/// POSIX longest-match variant of
/// [`string_match_full_with_case_fold_source_lisp`]; same test-only bypass.
#[cfg(test)]
pub(crate) fn string_match_full_with_case_fold_source_lisp_posix(
    pattern: &str,
    string: &neovm_value::heap_types::LispString,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    posix: bool,
    match_data: &mut Option<MatchData>,
) -> Result<Option<usize>, String> {
    let pattern = LispString::from_utf8(pattern);
    string_match_full_with_case_fold_source_lisp_pattern_posix(
        &pattern,
        string,
        searched_string,
        start,
        case_fold,
        posix,
        match_data,
    )
}

/// Engine-test convenience: see
/// [`string_match_full_with_case_fold_source_lisp`] for why this
/// [`DefaultSyntaxLookup`] bypass is test-only.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn string_match_full_with_case_fold_source_lisp_pattern_posix(
    pattern: &LispString,
    string: &neovm_value::heap_types::LispString,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    posix: bool,
    match_data: &mut Option<MatchData>,
) -> Result<Option<usize>, String> {
    string_match_full_with_case_fold_source_lisp_pattern_posix_syntax(
        pattern,
        string,
        searched_string,
        start,
        case_fold,
        posix,
        None,
        &DefaultSyntaxLookup,
        match_data,
    )
}

#[cfg(any(test, feature = "test-support"))] // production match-data callers commit through StringSearchSuccess
#[allow(clippy::too_many_arguments)] // matching options remain explicit at the GNU-regexp boundary
pub(crate) fn string_match_full_with_case_fold_source_lisp_pattern_posix_syntax(
    pattern: &LispString,
    string: &neovm_value::heap_types::LispString,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    syntax: &dyn SyntaxLookup,
    match_data: &mut Option<MatchData>,
) -> Result<Option<usize>, String> {
    let success = string_search_full_with_case_fold_source_lisp_pattern_posix_syntax(
        pattern,
        string,
        searched_string,
        start,
        case_fold,
        posix,
        translation_table,
        syntax,
    )?;
    success
        .map(|success| {
            let (start, published_match_data) = success.into_parts();
            // These inherited Rust APIs promise unsigned positions. Their Lisp
            // callers use StringSearchSuccess directly and retain signed results.
            let start = CharPos0::try_from(start).map_err(|error| error.to_string())?;
            *match_data = Some(published_match_data);
            Ok(start.get())
        })
        .transpose()
}

/// The engine search behind every string `re_search` entry: compile the
/// Lisp pattern for this string's text representation, run the engine, and
/// hand back the raw register set. The caller decides whether the searched
/// payload must be retained (`StringSearchSuccess`) or only its start is
/// wanted (`string_search_start_...`), so a caller that publishes no match
/// data never copies the string into a `SearchedString` just to retain it.
#[allow(clippy::too_many_arguments)] // matching options remain explicit at the GNU-regexp boundary
fn string_search_engine(
    pattern: &LispString,
    string: &neovm_value::heap_types::LispString,
    start: usize,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    whitespace_regexp: Option<&[u8]>,
    syntax: &dyn SyntaxLookup,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<EngineMatchData>, String> {
    if start > string.byte_len() {
        return Ok(None);
    }

    let compiled = compile_lisp_pattern_with_posix_translation_and_whitespace(
        pattern,
        case_fold,
        posix,
        string.is_multibyte(),
        translation_table,
        whitespace_regexp,
        syntax,
    )?;
    let text_bytes = string.as_bytes();
    let range = (text_bytes.len() - start) as isize;
    if let Some((_pos, regs)) = regex_emacs::re_search_with_quit(
        compiled.as_ref(),
        text_bytes,
        start,
        range,
        syntax,
        STRING_MATCH_AT_DOT_UNREACHABLE,
        quit_ctrl,
    ) {
        Ok(Some(engine_match_data_from_registers(
            &regs,
            EmacsBytePos::new(0),
        )))
    } else if regex_emacs::take_matcher_overflow() {
        Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string())
    } else {
        Ok(None)
    }
}

fn engine_match_byte_start(bytes: &EngineMatchData) -> EmacsBytePos {
    bytes
        .group(0)
        .expect("successful engine search has group zero")
        .start()
}

#[allow(clippy::too_many_arguments)] // matching options remain explicit at the GNU-regexp boundary
#[doc(hidden)]
pub fn string_search_full_with_case_fold_source_lisp_pattern_posix_syntax(
    pattern: &LispString,
    string: &neovm_value::heap_types::LispString,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    syntax: &dyn SyntaxLookup,
) -> Result<Option<StringSearchSuccess>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    string_search_full_with_case_fold_source_lisp_pattern_posix_syntax_with_quit(
        pattern,
        string,
        searched_string,
        start,
        case_fold,
        posix,
        translation_table,
        syntax,
        &mut quit_ctrl,
    )
}

#[allow(clippy::too_many_arguments)] // matching options remain explicit at the GNU-regexp boundary
#[doc(hidden)]
pub fn string_search_full_with_case_fold_source_lisp_pattern_posix_syntax_with_quit(
    pattern: &LispString,
    string: &neovm_value::heap_types::LispString,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    syntax: &dyn SyntaxLookup,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<StringSearchSuccess>, String> {
    string_search_full_with_case_fold_source_lisp_pattern_posix_whitespace_syntax_with_quit(
        pattern,
        string,
        searched_string,
        start,
        case_fold,
        posix,
        translation_table,
        None,
        syntax,
        quit_ctrl,
    )
}

#[allow(clippy::too_many_arguments)] // matching options remain explicit at the GNU-regexp boundary
#[doc(hidden)]
pub fn string_search_full_with_case_fold_source_lisp_pattern_posix_whitespace_syntax_with_quit(
    pattern: &LispString,
    string: &neovm_value::heap_types::LispString,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    whitespace_regexp: Option<&[u8]>,
    syntax: &dyn SyntaxLookup,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<StringSearchSuccess>, String> {
    Ok(string_search_engine(
        pattern,
        string,
        start,
        case_fold,
        posix,
        translation_table,
        whitespace_regexp,
        syntax,
        quit_ctrl,
    )?
    .map(|bytes| StringSearchSuccess::from_byte_match(searched_string, bytes)))
}

/// Engine search that publishes no match data: only the match's byte start.
/// GNU `fast_string_match_internal` answers exactly this to
/// `find-file-name-handler` and consumes the string by pointer, so callers
/// with a borrowed `&LispString` need no owned copy to match.
#[allow(clippy::too_many_arguments)] // matching options remain explicit at the GNU-regexp boundary
#[doc(hidden)]
pub fn string_search_start_with_case_fold_source_lisp_pattern_posix_syntax(
    pattern: &LispString,
    string: &neovm_value::heap_types::LispString,
    start: usize,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    syntax: &dyn SyntaxLookup,
) -> Result<Option<EmacsBytePos>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    string_search_start_with_case_fold_source_lisp_pattern_posix_syntax_with_quit(
        pattern,
        string,
        start,
        case_fold,
        posix,
        translation_table,
        syntax,
        &mut quit_ctrl,
    )
}

/// Same as [`string_search_start_with_case_fold_source_lisp_pattern_posix_syntax`],
/// threading an explicit [`RegexQuitControl`] so callers running inside
/// `run_with_tty_escape_retry` observe `C-g` aborts instead of mistaking an
/// interrupted match for "no match".
#[allow(clippy::too_many_arguments)] // matching options remain explicit at the GNU-regexp boundary
#[doc(hidden)]
pub fn string_search_start_with_case_fold_source_lisp_pattern_posix_syntax_with_quit(
    pattern: &LispString,
    string: &neovm_value::heap_types::LispString,
    start: usize,
    case_fold: bool,
    posix: bool,
    translation_table: Option<neovm_value::value::Value>,
    syntax: &dyn SyntaxLookup,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<EmacsBytePos>, String> {
    Ok(string_search_engine(
        pattern,
        string,
        start,
        case_fold,
        posix,
        translation_table,
        None,
        syntax,
        quit_ctrl,
    )?
    .map(|bytes| engine_match_byte_start(&bytes)))
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn string_match_full_with_case_fold_source_posix(
    pattern: &str,
    string: &str,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    posix: bool,
    match_data: &mut Option<MatchData>,
) -> Result<Option<usize>, String> {
    let success = string_search_full_with_case_fold_source_posix(
        pattern,
        string,
        searched_string,
        start,
        case_fold,
        posix,
    )?;
    success
        .map(|success| {
            let (start, published_match_data) = success.into_parts();
            // These inherited Rust APIs promise unsigned positions. Their Lisp
            // callers use StringSearchSuccess directly and retain signed results.
            let start = CharPos0::try_from(start).map_err(|error| error.to_string())?;
            *match_data = Some(published_match_data);
            Ok(start.get())
        })
        .transpose()
}

#[doc(hidden)]
pub fn string_search_full_with_case_fold_and_posix(
    pattern: &str,
    string: &str,
    start: usize,
    case_fold: bool,
    posix: bool,
) -> Result<Option<StringSearchSuccess>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    string_search_full_with_case_fold_and_posix_with_quit(
        pattern,
        string,
        start,
        case_fold,
        posix,
        &mut quit_ctrl,
    )
}

#[doc(hidden)]
pub fn string_search_full_with_case_fold_and_posix_with_quit(
    pattern: &str,
    string: &str,
    start: usize,
    case_fold: bool,
    posix: bool,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<StringSearchSuccess>, String> {
    string_search_full_with_case_fold_source_posix_with_quit(
        pattern,
        string,
        SearchedString::Owned(LispString::from_utf8(string)),
        start,
        case_fold,
        posix,
        quit_ctrl,
    )
}

#[cfg(any(test, feature = "test-support"))]
fn string_search_full_with_case_fold_source_posix(
    pattern: &str,
    string: &str,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    posix: bool,
) -> Result<Option<StringSearchSuccess>, String> {
    let mut quit_ctrl = RegexQuitControl::default();
    string_search_full_with_case_fold_source_posix_with_quit(
        pattern,
        string,
        searched_string,
        start,
        case_fold,
        posix,
        &mut quit_ctrl,
    )
}

fn string_search_full_with_case_fold_source_posix_with_quit(
    pattern: &str,
    string: &str,
    searched_string: SearchedString,
    start: usize,
    case_fold: bool,
    posix: bool,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<StringSearchSuccess>, String> {
    if start > string.len() {
        return Ok(None);
    }

    string_search_full_with_case_fold_source_compiled_syntax(
        compile_search_pattern_with_posix(
            &neovm_value::heap_types::LispString::from_utf8(pattern),
            case_fold,
            posix,
            &DefaultSyntaxLookup,
        )?,
        string,
        searched_string,
        start,
        case_fold,
        &DefaultSyntaxLookup,
        quit_ctrl,
    )
}

fn string_search_full_with_case_fold_source_compiled_syntax(
    compiled: CompiledSearchPattern,
    string: &str,
    searched_string: SearchedString,
    start: usize,
    _case_fold: bool,
    syntax: &dyn SyntaxLookup,
    quit_ctrl: &mut RegexQuitControl,
) -> Result<Option<StringSearchSuccess>, String> {
    if quit_ctrl.poll_abort() {
        return Ok(None);
    }
    match compiled {
        CompiledSearchPattern::Literal(literal) => {
            let byte_match =
                literal_find_emacs_bytes(&string.as_bytes()[start..], &literal, true, _case_fold)
                    .map(|matched| matched.shift(start));
            if let Some(byte_match) = byte_match {
                Ok(Some(StringSearchSuccess::from_byte_match(
                    searched_string,
                    single_group_match_data(byte_match),
                )))
            } else {
                Ok(None)
            }
        }
        CompiledSearchPattern::Emacs(cp) => {
            let text_bytes = string.as_bytes();
            let range = (text_bytes.len() - start) as isize;
            if let Some((_pos, regs)) = regex_emacs::re_search_with_quit(
                cp.as_ref(),
                text_bytes,
                start,
                range,
                syntax,
                STRING_MATCH_AT_DOT_UNREACHABLE,
                quit_ctrl,
            ) {
                let byte_md = engine_match_data_from_registers(&regs, EmacsBytePos::new(0));
                Ok(Some(StringSearchSuccess::from_byte_match(
                    searched_string,
                    byte_md,
                )))
            } else if regex_emacs::take_matcher_overflow() {
                Err(regex_emacs::MATCHER_OVERFLOW_MESSAGE.to_string())
            } else {
                Ok(None)
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
/// Match a regex against a string using Emacs default case-fold behavior.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn string_match_full(
    pattern: &str,
    string: &str,
    start: usize,
    match_data: &mut Option<MatchData>,
) -> Result<Option<usize>, String> {
    string_match_full_with_case_fold(pattern, string, start, true, match_data)
}

/// Replace the last match in a buffer and return `nil`-style success.
#[cfg(any(test, feature = "test-support"))]
pub fn replace_match_buffer(
    buf: &mut Buffer,
    newtext: &str,
    fixedcase: bool,
    literal: bool,
    subexp: usize,
    match_data: &Option<MatchData>,
) -> Result<(), String> {
    replace_match_buffer_with_syntax(buf, newtext, fixedcase, literal, subexp, match_data, false)
}

/// Variant that also honors `case-symbols-as-words` for the
/// `fixedcase=nil` path. Mirrors GNU `src/search.c:2485,2494,2504`;
/// the buffer's own syntax table is always consulted via `buf`.
/// See audit findings #14/#20 in `drafts/regex-search-audit.md`.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn replace_match_buffer_with_syntax(
    buf: &mut Buffer,
    newtext: &str,
    fixedcase: bool,
    literal: bool,
    subexp: usize,
    match_data: &Option<MatchData>,
    case_symbols_as_words: bool,
) -> Result<(), String> {
    let (match_start, match_end, replacement) = compute_buffer_replacement_with_syntax(
        buf,
        newtext,
        fixedcase,
        literal,
        subexp,
        match_data,
        case_symbols_as_words,
    )?;

    let match_range =
        EmacsByteRange::new(EmacsBytePos::new(match_start), EmacsBytePos::new(match_end));
    buf.replace_emacs_byte_range_lisp_string(match_range, &replacement);
    Ok(())
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn compute_buffer_replacement_with_syntax(
    buf: &Buffer,
    newtext: &str,
    fixedcase: bool,
    literal: bool,
    subexp: usize,
    match_data: &Option<MatchData>,
    case_symbols_as_words: bool,
) -> Result<(usize, usize, neovm_value::heap_types::LispString), String> {
    let md = match match_data {
        Some(md) => md,
        None => return Err(REPLACE_MATCH_SUBEXP_MISSING.to_string()),
    };

    // Faithful Emacs-bytes view of the whole buffer; the replace core now
    // indexes/slices it by Emacs-byte offsets directly (issue #131).
    let source = buf.buffer_substring_bytes_range(buf.full_emacs_byte_range());
    let buf_syntax = crate::emacs_core::syntax::SyntaxTable::for_buffer(buf);
    let Some(char_range) = md.group_zero_based_char_range(subexp) else {
        return Err(REPLACE_MATCH_SUBEXP_MISSING.to_string());
    };
    let buffer_start = buf
        .char_pos_to_emacs_byte_pos_clamped(char_range.start())
        .get();
    let buffer_end = buf
        .char_pos_to_emacs_byte_pos_clamped(char_range.end())
        .get();

    let (_byte_start, _byte_end, replacement_bytes) = compute_replacement_with_syntax(
        newtext,
        fixedcase,
        literal,
        subexp,
        match_data,
        &source,
        buf.get_multibyte(),
        Some(&buf_syntax),
        case_symbols_as_words,
    )?;
    let replacement = if buf.get_multibyte() {
        neovm_value::heap_types::LispString::from_emacs_bytes(replacement_bytes)
    } else {
        neovm_value::heap_types::LispString::from_unibyte(replacement_bytes)
    };

    Ok((buffer_start, buffer_end, replacement))
}

#[cfg(feature = "test-support")]
/// Replace the last match in SOURCE (Emacs-bytes) and return the resulting
/// Emacs-bytes. `source_multibyte` mirrors the source Lisp string's
/// `STRING_MULTIBYTE` flag and governs how the result is reassembled.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn replace_match_string(
    source: &[u8],
    source_multibyte: bool,
    newtext: &str,
    fixedcase: bool,
    literal: bool,
    subexp: usize,
    match_data: &Option<MatchData>,
) -> Result<Vec<u8>, String> {
    replace_match_string_with_syntax(
        source,
        source_multibyte,
        newtext,
        fixedcase,
        literal,
        subexp,
        match_data,
        None,
        false,
    )
}

#[cfg(feature = "test-support")]
/// Variant of [`replace_match_string`] that threads the syntax table
/// and `case-symbols-as-words` into the case-preservation decision.
/// For pure string replacement (no buffer in scope), pass `None` for
/// the table to get GNU's standard-table baseline behavior.
#[allow(clippy::too_many_arguments)] // public replacement options mirror Lisp replace-match semantics
pub(crate) fn replace_match_string_with_syntax(
    source: &[u8],
    source_multibyte: bool,
    newtext: &str,
    fixedcase: bool,
    literal: bool,
    subexp: usize,
    match_data: &Option<MatchData>,
    syntax_table: Option<&crate::emacs_core::syntax::SyntaxTable>,
    case_symbols_as_words: bool,
) -> Result<Vec<u8>, String> {
    let (byte_start, byte_end, replacement) = compute_replacement_with_syntax(
        newtext,
        fixedcase,
        literal,
        subexp,
        match_data,
        source,
        source_multibyte,
        syntax_table,
        case_symbols_as_words,
    )?;
    if byte_end > source.len() || byte_start > byte_end {
        return Err(REPLACE_MATCH_SUBEXP_MISSING.to_string());
    }
    let mut out = Vec::with_capacity(byte_start + replacement.len() + (source.len() - byte_end));
    out.extend_from_slice(&source[..byte_start]);
    out.extend_from_slice(&replacement);
    out.extend_from_slice(&source[byte_end..]);
    Ok(out)
}

/// Convert a character position to a byte offset in a string.
pub fn char_pos_to_byte(s: &str, char_pos: usize) -> usize {
    s.char_indices()
        .nth(char_pos)
        .map(|(byte_pos, _)| byte_pos)
        .unwrap_or(s.len())
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn compute_replacement(
    newtext: &str,
    fixedcase: bool,
    literal: bool,
    subexp: usize,
    match_data: &Option<MatchData>,
    source: &[u8],
    source_multibyte: bool,
) -> Result<(usize, usize, Vec<u8>), String> {
    compute_replacement_with_syntax(
        newtext,
        fixedcase,
        literal,
        subexp,
        match_data,
        source,
        source_multibyte,
        None,
        false,
    )
}

/// Variant of [`compute_replacement`] that also threads a syntax
/// table and the `case-symbols-as-words` flag into
/// `apply_replace_match_case`.
///
/// GNU `src/search.c:2485-2505` checks `SYNTAX(prevc) == Sword` (or
/// `Ssymbol` when `case-symbols-as-words` is non-nil) on the buffer
/// syntax table. Audit findings #14 and #20 in
/// `drafts/regex-search-audit.md` track neomacs's divergence; this
/// helper is the threading point callers must hit to keep parity.
///
/// # Multibyte / unibyte handling (audit #13, issue #131)
///
/// GNU `src/search.c:2622-2720` runs an explicit byte conversion
/// loop over the replacement, branching on both the replacement
/// string's representation and the target buffer's
/// `enable-multibyte-characters` flag.
///
/// `source` is now the faithful Emacs-bytes view of the searched
/// text and is indexed/sliced directly by Emacs-byte offsets. The
/// match-group positions are converted to Emacs-byte offsets the same
/// way the matcher decodes characters (`emacs_char::string_char`), so
/// eight-bit raw bytes and Private-Use-Area glyphs survive intact
/// instead of round-tripping through the legacy PUA-sentinel storage
/// form.
#[allow(clippy::too_many_arguments)] // private worker carries the same explicit replacement semantics
fn compute_replacement_with_syntax(
    newtext: &str,
    fixedcase: bool,
    literal: bool,
    subexp: usize,
    match_data: &Option<MatchData>,
    source: &[u8],
    source_multibyte: bool,
    syntax_table: Option<&crate::emacs_core::syntax::SyntaxTable>,
    case_symbols_as_words: bool,
) -> Result<(usize, usize, Vec<u8>), String> {
    use neovm_value::emacs_char::char_to_byte_pos;

    let md = match match_data {
        Some(md) => md,
        None => return Err(REPLACE_MATCH_SUBEXP_MISSING.to_string()),
    };

    let Some(char_range) = md.group_zero_based_char_range(subexp) else {
        return Err(REPLACE_MATCH_SUBEXP_MISSING.to_string());
    };
    let byte_start = char_to_byte_pos(source, char_range.start().get());
    let byte_end = char_to_byte_pos(source, char_range.end().get());

    if byte_end > source.len() || byte_start > byte_end {
        return Err(REPLACE_MATCH_SUBEXP_MISSING.to_string());
    }

    let mut replacement = if literal {
        newtext.as_bytes().to_vec()
    } else {
        build_replacement(newtext, md, source)?
    };

    if !fixedcase {
        let matched = &source[byte_start..byte_end];
        replacement = apply_match_case_with_syntax(
            replacement,
            matched,
            source_multibyte,
            syntax_table,
            case_symbols_as_words,
        );
    }

    Ok((byte_start, byte_end, replacement))
}

/// Build a replacement string handling `\&` (whole match) and
/// `\N` (group N, 1-9 only).
///
/// Error semantics mirror GNU `src/search.c:2545-2714` exactly:
///
/// - `\&` → the whole match (`md.groups[0]`). See search.c:2560
///   and search.c:2701.
/// - `\1`..`\9` → the Nth subgroup. `\0` is NOT accepted: GNU's
///   `Freplace_match` loop at search.c:2565 explicitly checks
///   `c >= '1' && c <= '9'`, mirrored at search.c:2703. Any `\0`
///   falls into the `"Invalid use of \\ in replacement text"`
///   error branch at search.c:2584 and 2713. This was audit
///   finding #11 in `drafts/regex-search-audit.md`: before this
///   fix, our `'0'..='9'` range accepted `\0` and returned the
///   whole match.
/// - `\\` → a literal backslash (search.c:2581-2582 and 2708-2709).
/// - `\?` → GNU's string path at search.c:2583 has an explicit
///   `else if (c != '?')` exception: when `c == '?'` neither
///   `substart >= 0` nor `delbackslash` is set, so `lastpos`
///   doesn't advance and the `\?` bytes fall through into the
///   next "middle" copy, effectively emitting the literal `\?`.
///   We mirror that here for both code paths (buffer/string).
/// - Any other `\X` → the same "Invalid use of `\\' in replacement
///   text" error. This was audit finding #12: before this fix, our
///   catch-all silently emitted the literal `\X`.
///
/// The caller (`compute_replacement`) propagates the error; the
/// outer search builtin signals a Lisp error with the GNU-shaped
/// message.
fn build_replacement(template: &str, md: &MatchData, source: &[u8]) -> Result<Vec<u8>, String> {
    use neovm_value::emacs_char::char_to_byte_pos;

    const INVALID_BACKSLASH_MSG: &str = "Invalid use of `\\' in replacement text";

    fn next_char_at(s: &str, byte_idx: usize) -> Option<(char, usize)> {
        s.get(byte_idx..)
            .and_then(|tail| tail.chars().next().map(|ch| (ch, ch.len_utf8())))
    }

    /// Extract the matched group's Emacs-bytes from `source`.
    fn extract_group<'a>(source: &'a [u8], md: &MatchData, group: usize) -> Option<&'a [u8]> {
        let range = md.group_zero_based_char_range(group)?;
        let bs = char_to_byte_pos(source, range.start().get());
        let be = char_to_byte_pos(source, range.end().get());
        if be <= source.len() && bs <= be {
            Some(&source[bs..be])
        } else {
            None
        }
    }

    let mut out: Vec<u8> = Vec::with_capacity(template.len());
    let bytes = template.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'\\' && i + 1 < len {
            let (next, next_len) =
                next_char_at(template, i + 1).expect("byte index must be char boundary");
            match next {
                '&' => {
                    // Whole match
                    if let Some(text) = extract_group(source, md, 0) {
                        out.extend_from_slice(text);
                    }
                    i += 1 + next_len;
                }
                '1'..='9' => {
                    // GNU search.c:2549 — explicit `c >= '1' && c <= '9'`.
                    // `\0` intentionally falls through to the error arm.
                    let group = (next as u8 - b'0') as usize;
                    if let Some(text) = extract_group(source, md, group) {
                        out.extend_from_slice(text);
                    }
                    i += 1 + next_len;
                }
                '\\' => {
                    // GNU search.c:2581-2582, 2708-2709.
                    out.push(b'\\');
                    i += 1 + next_len;
                }
                '?' => {
                    // GNU search.c:2583 `else if (c != '?')`.
                    // `\?` is passed through literally in the
                    // string path; we honor that for both paths.
                    out.push(b'\\');
                    out.push(b'?');
                    i += 1 + next_len;
                }
                _ => {
                    // GNU search.c:2584, 2713 — any other backslash
                    // sequence (`\0`, `\n`, `\X`, …) signals an
                    // `error ("Invalid use of `\\' in replacement
                    // text")`.
                    return Err(INVALID_BACKSLASH_MSG.to_string());
                }
            }
        } else {
            // Template bytes are UTF-8 (valid Emacs-bytes); copy verbatim.
            out.push(bytes[i]);
            i += 1;
        }
    }

    Ok(out)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn apply_match_case(replacement: &str, matched: &str) -> String {
    apply_replace_match_case(replacement, matched)
}

/// Byte-faithful case preservation for the replace core (issue #131).
///
/// `replacement` and `matched` are Emacs-bytes; `source_multibyte` mirrors the
/// searched text's `STRING_MULTIBYTE` flag so eight-bit raw bytes and
/// Private-Use-Area glyphs are analyzed/cased through the LispString case
/// primitives instead of the legacy PUA-sentinel storage form.
fn apply_match_case_with_syntax(
    replacement: Vec<u8>,
    matched: &[u8],
    source_multibyte: bool,
    syntax_table: Option<&crate::emacs_core::syntax::SyntaxTable>,
    case_symbols_as_words: bool,
) -> Vec<u8> {
    use crate::emacs_core::casefiddle::{
        apply_replace_match_case_lisp, apply_replace_match_case_lisp_with,
    };
    use crate::emacs_core::syntax::SyntaxClass;
    use neovm_value::heap_types::LispString;

    let make_lisp = |bytes: Vec<u8>| {
        if source_multibyte {
            LispString::from_emacs_bytes(bytes)
        } else {
            LispString::from_unibyte(bytes)
        }
    };
    let replacement_lisp = make_lisp(replacement);
    let matched_lisp = make_lisp(matched.to_vec());

    let result = match syntax_table {
        None => apply_replace_match_case_lisp(&replacement_lisp, &matched_lisp),
        Some(table) => {
            apply_replace_match_case_lisp_with(&replacement_lisp, &matched_lisp, move |ch| {
                let class = table.char_syntax(ch);
                class == SyntaxClass::Word
                    || (case_symbols_as_words && class == SyntaxClass::Symbol)
            })
        }
    };
    result.as_bytes().to_vec()
}

/// Debug-only publish/read counters sizing the lazy-match-data redesign:
/// how many group endpoints are byte->char converted at publish vs how many
/// are ever read back. Read by the ignored probe test
/// `match_publish_read_stats_probe`; absent from optimized builds.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub mod match_stats {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) static PUBLISHES: AtomicUsize = AtomicUsize::new(0);
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) static PUBLISHED_GROUP0: AtomicUsize = AtomicUsize::new(0);
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) static PUBLISHED_SUB: AtomicUsize = AtomicUsize::new(0);
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) static READ_GROUP0: AtomicUsize = AtomicUsize::new(0);
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) static READ_SUB: AtomicUsize = AtomicUsize::new(0);
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) static FULL_EXPORTS: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn count_publish(groups: &[Option<super::EmacsByteRange>]) {
        PUBLISHES.fetch_add(1, Ordering::Relaxed);
        let live = groups.iter().filter(|g| g.is_some()).count();
        if !groups.is_empty() && groups[0].is_some() {
            PUBLISHED_GROUP0.fetch_add(1, Ordering::Relaxed);
            PUBLISHED_SUB.fetch_add(live - 1, Ordering::Relaxed);
        } else {
            PUBLISHED_SUB.fetch_add(live, Ordering::Relaxed);
        }
    }

    pub(crate) fn count_group_read(index: usize) {
        if index == 0 {
            READ_GROUP0.fetch_add(1, Ordering::Relaxed);
        } else {
            READ_SUB.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[doc(hidden)]
    pub fn count_full_export() {
        FULL_EXPORTS.fetch_add(1, Ordering::Relaxed);
    }

    /// Distinct converted-group demand: bump once per (match-data, group)
    /// pair whose Some value a reader actually saw. Under lazy conversion
    /// exactly these groups would still convert.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) static FIRST_SOME_G0: AtomicUsize = AtomicUsize::new(0);
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) static FIRST_SOME_SUB: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn count_first_some_read(mask: &std::cell::Cell<u64>, index: usize) {
        if index >= 64 {
            return;
        }
        let bits = mask.get();
        let bit = 1u64 << index;
        if bits & bit == 0 {
            mask.set(bits | bit);
            if index == 0 {
                FIRST_SOME_G0.fetch_add(1, Ordering::Relaxed);
            } else {
                FIRST_SOME_SUB.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Zero every debug-only match-data counter (a counter reset; cross-crate
    /// callers use the `test_support::authority` fence).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn reset() {
        for counter in [
            &PUBLISHES,
            &PUBLISHED_GROUP0,
            &PUBLISHED_SUB,
            &READ_GROUP0,
            &READ_SUB,
            &FULL_EXPORTS,
            &FIRST_SOME_G0,
            &FIRST_SOME_SUB,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

fn buffer_search_translation_table_with_symbols(
    buf: &Buffer,
    case_fold: bool,
    mode: SymbolMode,
) -> Option<neovm_value::value::Value> {
    if !case_fold {
        return None;
    }
    crate::emacs_core::casetab::buffer_case_canon_table_with_symbols(buf, mode)
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        h,
        LISP_REGEX_PATTERN_CACHE.with(|slot| slot.borrow().len() as u64),
    );
    neovm_value::tls_fingerprint::mix(
        h,
        LITERAL_TRT_CACHE.with(|slot| slot.borrow().is_some() as u64),
    );
    neovm_value::tls_fingerprint::mix(
        h,
        SEARCH_PATTERN_CACHE.with(|slot| slot.borrow().len() as u64),
    );
}

#[doc(hidden)]
impl<'a> PropertizeFrontier<'a> {
    #[doc(hidden)]
    pub fn new(byte: EmacsBytePos, crossed: &'a std::cell::Cell<Option<EmacsBytePos>>) -> Self {
        Self { byte, crossed }
    }
}

#[cfg(test)]
#[path = "tests/regex_test.rs"]
mod tests;
