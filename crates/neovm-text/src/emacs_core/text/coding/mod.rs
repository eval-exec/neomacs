//! Emacs coding system support.
//!
//! Since Rust natively uses UTF-8, this module is primarily for API
//! compatibility. The coding system infrastructure tracks registered
//! systems and their aliases but all actual encoding/decoding passes
//! through as UTF-8 identity operations.
//!
//! Contains:
//! - CodingSystemManager: registry of coding systems, aliases, priority list
//! - CodingSystemInfo: per-system metadata (name, type, mnemonic, EOL)
//! - Pure builtins: coding-system-list, coding-system-aliases, coding-system-get,
//!   coding-system-put, coding-system-base, coding-system-eol-type,
//!   coding-system-type, coding-system-change-eol-conversion,
//!   coding-system-change-text-conversion,
//!   detect-coding-string, detect-coding-region, keyboard-coding-system,
//!   terminal-coding-system, set-keyboard-coding-system,
//!   set-terminal-coding-system, coding-system-priority-list

pub(crate) mod read_detection;

use super::text_host::{TextHost, TextVariableStore};
use neovm_edit::buffer::{Buffer, BufferManager, EmacsByteRange, LispCharPos1};
use neovm_edit::emacs_core::edit_host::EditVariableRead;
use neovm_value::emacs_char::EmacsChar;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_max_args, expect_min_args};
use neovm_value::heap_types::LispString;
use neovm_value::intern::WellKnown;
use neovm_value::intern::{SymId, intern, lookup_interned, resolve_sym};
use neovm_value::tagged::value::SymbolMode;
use neovm_value::value::*;
use num_enum::{IntoPrimitive, TryFromPrimitive};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{HashMap, HashSet};
use strum::{EnumString, IntoStaticStr};

// ---------------------------------------------------------------------------
// Argument helpers (local to this module)
// ---------------------------------------------------------------------------

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn expect_integer_or_marker(val: &Value) -> Result<(), Flow> {
    if val.is_marker() {
        return Ok(());
    }
    match val.kind() {
        ValueKind::Fixnum(_) => Ok(()),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), *val],
        )),
    }
}

/// Default coding-system membership, detached from every evaluator's mutable
/// registry. Only owned names survive initialization: no `Value`, `SymId`,
/// lookup cache, or reference to an owner's manager is retained here.
struct BuiltinCodingCatalog {
    names: FxHashSet<Box<str>>,
}

static_assertions::assert_impl_all!(BuiltinCodingCatalog: Send, Sync);

/// A construction-local snapshot of the literal default definitions. Name
/// atoms reached by an existing ID survive `unintern`; canonical name-to-ID
/// membership does not. Resolve only these detached owned names below.
struct BuiltinCodingDescriptors {
    systems: FxHashMap<Box<str>, EolType>,
    aliases: FxHashMap<Box<str>, Box<str>>,
}

static_assertions::assert_impl_all!(BuiltinCodingDescriptors: Send, Sync);

impl BuiltinCodingDescriptors {
    fn from_manager(manager: &CodingSystemManager) -> Self {
        Self {
            systems: manager
                .systems
                .iter()
                .map(|(id, info)| (Box::<str>::from(resolve_sym(*id)), info.eol_type))
                .collect(),
            // `add_alias` can retain a new namesake target ID if another owner
            // uninterns the target after registration. Its immutable spelling,
            // not whether that ID occurs in `systems`, identifies the default
            // definition. All default alias targets name direct systems.
            aliases: manager
                .aliases
                .iter()
                .map(|(alias, target)| {
                    (
                        Box::<str>::from(resolve_sym(*alias)),
                        Box::<str>::from(resolve_sym(*target)),
                    )
                })
                .collect(),
        }
    }

    fn resolve(&self, name: &str) -> Option<(&str, EolType)> {
        let entry = self.systems.get_key_value(name).or_else(|| {
            let target = self.aliases.get(name)?;
            self.systems.get_key_value(target.as_ref())
        })?;
        Some((entry.0.as_ref(), *entry.1))
    }

    fn contains(&self, name: &str) -> bool {
        let normalized = normalize_coding_name_for_lookup(name);
        if self.resolve(normalized).is_some() {
            return true;
        }
        let Some(eol) = EolType::from_suffix(normalized) else {
            return false;
        };
        let Some((base, base_eol)) = self.resolve(strip_eol_suffix(normalized)) else {
            return false;
        };
        if base_eol.specified_index().is_some() {
            return false;
        }
        derive_coding_for_eol(base, eol.to_int()).is_some_and(|derived| {
            self.resolve(&derived).is_some() && derived.ends_with(eol.suffix())
        })
    }
}

impl BuiltinCodingCatalog {
    fn from_default_manager() -> Self {
        let manager = CodingSystemManager::new();
        Self::from_manager(&manager)
    }

    fn from_manager(manager: &CodingSystemManager) -> Self {
        let descriptors = BuiltinCodingDescriptors::from_manager(manager);
        let mut names = FxHashSet::default();
        // `resolve_runtime_name` first accepts a declared system/alias. Its
        // only other path removes one EOL suffix and requires the remainder
        // to resolve directly. Enumerate exactly that finite candidate space,
        // then use the same EOL policy over the detached snapshot to reject
        // invalid derived names. Never consult canonical name-to-ID membership
        // while deciding the process-wide answer.
        for name in descriptors.systems.keys().chain(descriptors.aliases.keys()) {
            for eol in [
                EolType::Undecided,
                EolType::Unix,
                EolType::Dos,
                EolType::Mac,
            ] {
                let candidate = format!("{name}{}", eol.suffix());
                if descriptors.contains(&candidate) {
                    names.insert(candidate.into_boxed_str());
                }
            }
        }
        Self { names }
    }

    fn contains(&self, name: &str) -> bool {
        self.names.contains(normalize_coding_name_for_lookup(name))
    }
}

/// Whether the name belongs to the default catalog, including its aliases
/// and valid EOL-derived names. Runtime definitions and properties remain
/// authoritative in the current evaluator's separate `CodingSystemManager`.
pub(crate) fn is_builtin_coding_system(name: &str) -> bool {
    static CATALOG: std::sync::OnceLock<BuiltinCodingCatalog> = std::sync::OnceLock::new();
    CATALOG
        .get_or_init(BuiltinCodingCatalog::from_default_manager)
        .contains(name)
}

fn is_known_or_derived_coding_system(mgr: &CodingSystemManager, name: &str) -> bool {
    resolve_runtime_name(mgr, name).is_some()
}

fn normalize_keyboard_coding_system(name: &str) -> String {
    if let Some(eol) = EolType::from_suffix(name) {
        let base = strip_eol_suffix(name);
        return match eol {
            EolType::Unix => match base {
                "binary" | "no-conversion" => base.to_string(),
                _ => format!("{base}-unix"),
            },
            EolType::Dos | EolType::Mac => normalize_keyboard_coding_system(base),
            EolType::Undecided => unreachable!("suffix-based eol cannot be undecided"),
        };
    }
    match name {
        "binary" | "no-conversion" => name.to_string(),
        "emacs-internal" => "emacs-internal".to_string(),
        "ascii" | "us-ascii" => "us-ascii-unix".to_string(),
        "latin-1" | "iso-8859-1" | "iso-latin-1" => "iso-latin-1-unix".to_string(),
        "latin-5" | "iso-8859-9" | "iso-latin-5" => "iso-latin-5-unix".to_string(),
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => "iso-latin-9-unix".to_string(),
        _ => format!("{name}-unix"),
    }
}

/// Extract a coding system name from a symbol or string argument.
#[cfg(test)]
fn coding_system_name(val: &Value) -> Result<String, Flow> {
    match val.kind() {
        ValueKind::Symbol(id) => Ok(resolve_sym(id).to_owned()),
        ValueKind::String => coding_runtime_string(val),
        ValueKind::Nil => Ok("nil".to_string()),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *val],
        )),
    }
}

/// Extract a coding system name from a symbol-like argument.
/// Accepts symbols, keywords, nil, and t.
fn coding_symbol_name(val: &Value, mode: SymbolMode) -> Result<String, Flow> {
    match val.as_symbol_name(mode) {
        Some(name) => Ok(name.to_string()),
        None => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *val],
        )),
    }
}

fn coding_runtime_string(value: &Value) -> Result<String, Flow> {
    value
        .as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), *value],
            )
        })
}

// ---------------------------------------------------------------------------
// EOL types
// ---------------------------------------------------------------------------

/// End-of-line conversion types matching Emacs conventions.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr, IntoPrimitive, TryFromPrimitive,
)]
#[repr(i8)]
#[strum(serialize_all = "kebab-case")]
pub enum EolType {
    /// LF (Unix) -- value 0
    Unix = 0,
    /// CRLF (DOS/Windows) -- value 1
    Dos = 1,
    /// CR (Classic Mac) -- value 2
    Mac = 2,
    /// Undecided / detect automatically
    Undecided = -1,
}

impl EolType {
    pub(crate) fn from_specified_symbol_name(name: &str) -> Option<Self> {
        match name.parse().ok()? {
            EolType::Unix => Some(EolType::Unix),
            EolType::Dos => Some(EolType::Dos),
            EolType::Mac => Some(EolType::Mac),
            EolType::Undecided => None,
        }
    }

    pub(crate) fn from_specified_symbol_value(value: &Value, mode: SymbolMode) -> Option<Self> {
        Self::from_specified_symbol_name(value.as_symbol_name(mode)?)
    }

    pub fn name(self) -> &'static str {
        self.into()
    }

    pub(crate) fn to_int(self) -> i64 {
        self.specified_index().unwrap_or(0)
    }

    pub(crate) fn specified_index(self) -> Option<i64> {
        match self {
            EolType::Undecided => None,
            specified => Some(i8::from(specified) as i64),
        }
    }

    pub fn suffix(self) -> &'static str {
        match self {
            EolType::Unix => "-unix",
            EolType::Dos => "-dos",
            EolType::Mac => "-mac",
            EolType::Undecided => "",
        }
    }

    pub(crate) fn from_suffix(name: &str) -> Option<EolType> {
        if name.ends_with("-unix") {
            Some(EolType::Unix)
        } else if name.ends_with("-dos") {
            Some(EolType::Dos)
        } else if name.ends_with("-mac") {
            Some(EolType::Mac)
        } else {
            None
        }
    }

    /// The eol type an ENCODE converts with.
    ///
    /// GNU spends the decision before any encoder runs, and it spends an
    /// undecided one as `unix`: `consume_chars` (src/coding.c:7623-7625) and
    /// `encode_coding_iso_2022` (src/coding.c:4384-4386) both open with
    ///
    /// ```c
    ///   eol_type = inhibit_eol_conversion ? Qunix : CODING_ID_EOL_TYPE (coding->id);
    ///   if (VECTORP (eol_type))
    ///     eol_type = Qunix;
    /// ```
    ///
    /// so encoding never detects.  Only decoding does.  The first term of that
    /// expression is [`EolConversion`], which is why it is a parameter and not
    /// a lookup: see that type for why it cannot be a global here.
    pub(crate) fn for_encode(self, eol_conversion: EolConversion) -> ResolvedEol {
        match eol_conversion {
            EolConversion::Inhibited => ResolvedEol::Unix,
            EolConversion::Enabled => match self {
                EolType::Dos => ResolvedEol::Dos,
                EolType::Mac => ResolvedEol::Mac,
                EolType::Unix | EolType::Undecided => ResolvedEol::Unix,
            },
        }
    }

    /// The eol type a DECODE converts with, given the text the decoder produced.
    ///
    /// GNU's `decode_eol` (src/coding.c:6760) never converts with a vector: its
    /// first act is to resolve one by scanning the decoded text
    /// (src/coding.c:6783-6806) and calling `adjust_coding_eol_type`.  An
    /// undecided eol type therefore means DETECT, not "leave alone" -- the
    /// distinction this whole type exists to keep visible.
    pub(crate) fn for_decode(self, decoded: &[u8], eol_conversion: EolConversion) -> ResolvedEol {
        self.resolve_for_decode(decoded, eol_conversion).eol()
    }

    /// The same resolution, keeping GNU's OTHER half of it.
    ///
    /// `adjust_coding_eol_type` (src/coding.c:6471-6497) does two things in one
    /// call: it picks the eol type `decode_eol` converts with, and it REPLACES
    /// `coding->id` with the subsidiary that carries it.  Only the VECTOR case
    /// does the second -- `decode_eol` guards the call with
    /// `if (eol_seen != EOL_SEEN_NONE)` (src/coding.c:6805) -- and every
    /// reporting slot in Emacs is downstream of that rewrite:
    /// `last-coding-system-used` (src/coding.c:9497),
    /// `(process-coding-system P)` (src/process.c:6421-6425) and, through it,
    /// what the NEXT run of the same process decodes with.
    ///
    /// [`for_decode`](Self::for_decode) throws the second half away, which is
    /// safe only where nothing reports.  Anything that reports must take this
    /// one, because a `ResolvedEol` on its own cannot say whether the name
    /// moved with it.
    pub(crate) fn resolve_for_decode(
        self,
        decoded: &[u8],
        eol_conversion: EolConversion,
    ) -> DecodeEolResolution {
        // `decode_eol`'s first line, before the VECTOR branch and before the
        // conversion (src/coding.c:6767):
        //
        //   if (EQ (eol_type, Qunix) || inhibit_eol_conversion)
        //     return;
        //
        // so the flag suppresses `adjust_coding_eol_type` -- the NAME -- as
        // well as the byte transformation.  Measured under GNU 31.0.90:
        // `(let ((inhibit-eol-conversion t)) (decode-coding-string "a\r\n" 'utf-8))`
        // leaves `last-coding-system-used' at `utf-8', not `utf-8-dos'.
        if eol_conversion == EolConversion::Inhibited {
            return DecodeEolResolution::Inhibited;
        }
        match self {
            EolType::Unix => DecodeEolResolution::Specified(ResolvedEol::Unix),
            EolType::Dos => DecodeEolResolution::Specified(ResolvedEol::Dos),
            EolType::Mac => DecodeEolResolution::Specified(ResolvedEol::Mac),
            EolType::Undecided => match detected_decoded_eol(decoded) {
                Some(resolved) => DecodeEolResolution::Adjusted(resolved),
                None => DecodeEolResolution::NotSeen,
            },
        }
    }
}

/// GNU's `inhibit-eol-conversion` (`DEFVAR_BOOL`, src/coding.c:12022), carried
/// as a VALUE.
///
/// GNU reads a process-wide C global at every end-of-line decision -- eight
/// decoders' `eol_dos` (src/coding.c:1250-1251 and seven copies),
/// `consume_chars` (:7625), `decode_eol` (:6767), `decode_coding` (:7481),
/// `setup_coding_system` (:5681), `check_ascii` (:6181), `detect_coding`
/// (:6569) and `code_convert_string`'s identity fast path (:9619).  A global is
/// not available here and must not be faked: the obarray belongs to a
/// `Context`, `LispBoolFwd` cells are copied per thread
/// (`crates/neovm-core/src/emacs_core/runtime/forward/mod.rs`), and the unit suite runs many
/// `Context`s on parallel threads, so a static would be read by the wrong
/// session.
///
/// It is therefore a REQUIRED parameter of the two functions that resolve an
/// [`EolType`] -- [`EolType::for_encode`] and [`EolType::resolve_for_decode`]
/// -- which entry 139 made the only two ways to get a [`ResolvedEol`].  No
/// conversion in the editor can resolve an end-of-line type without having
/// been told what this variable holds, because there is no spelling that
/// omits it.
///
/// It is read at CONVERSION time, never at resolution time, because that is
/// where GNU reads it.  Measured under GNU 31.0.90: a subprocess created inside
/// `(let ((inhibit-eol-conversion t)) ...)` and read outside it CONVERTS, and
/// one created outside and read inside does NOT -- the binding that counts is
/// the one live when the bytes arrive, not the one live when the coding system
/// was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EolConversion {
    /// `inhibit-eol-conversion` is nil.
    Enabled,
    /// `inhibit-eol-conversion` is non-nil.
    Inhibited,
}

impl EolConversion {
    /// The variable's Lisp value, read the way GNU's C code sees a
    /// `DEFVAR_BOOL`: any non-nil value inhibits.
    #[doc(hidden)]
    pub fn from_lisp(value: Value) -> Self {
        if value.is_nil() {
            EolConversion::Enabled
        } else {
            EolConversion::Inhibited
        }
    }
}

/// What GNU's `decode_eol` (src/coding.c:6760-6806) decided, in one value:
/// which end-of-line type the conversion runs with, AND whether the coding
/// system's NAME moved with it.
///
/// The two are one decision in GNU because they are one call --
/// `adjust_coding_eol_type` returns the eol type and rewrites `coding->id` on
/// the way past.  Splitting them is how a decoder ends up converting CR LF
/// while still reporting the undecided name it started from, which is entry
/// 131's `Vlast_coding_system_used` residual and entry 134's per-chunk
/// detection, both fixed by returning this instead of a bare [`ResolvedEol`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecodeEolResolution {
    /// The coding system's eol type was already concrete, so
    /// `adjust_coding_eol_type` never ran and the name does not move.
    Specified(ResolvedEol),
    /// The eol type was a VECTOR and the scan saw a terminator: GNU replaces
    /// `coding->id` with the subsidiary carrying this type.
    Adjusted(ResolvedEol),
    /// The eol type was a VECTOR and the decoded text held no terminator at all
    /// (GNU `EOL_SEEN_NONE`).  Nothing converts, and -- because
    /// `adjust_coding_eol_type` is skipped -- the name stays undecided.
    NotSeen,
    /// `inhibit-eol-conversion` was non-nil, so `decode_eol` returned on its
    /// first line (src/coding.c:6767) -- before the VECTOR branch and before
    /// the conversion.  Nothing converts and the name does not move, whatever
    /// the coding system's own eol type was.
    ///
    /// This is a state of its own rather than [`Self::NotSeen`] because the two
    /// have different causes and only one of them is a property of the text:
    /// `NotSeen` says the decoded bytes held no terminator, `Inhibited` says
    /// nobody was allowed to look.
    Inhibited,
}

impl DecodeEolResolution {
    /// The eol type the conversion runs with.  `NotSeen` and `Inhibited`
    /// convert nothing, which is `Qunix` -- both are ways for `decode_eol` to
    /// finish without touching a byte (src/coding.c:6765 for the second,
    /// :6805's `eol_seen != EOL_SEEN_NONE` guard for the first).
    pub(crate) fn eol(self) -> ResolvedEol {
        match self {
            DecodeEolResolution::Specified(eol) | DecodeEolResolution::Adjusted(eol) => eol,
            DecodeEolResolution::NotSeen | DecodeEolResolution::Inhibited => ResolvedEol::Unix,
        }
    }

    /// The subsidiary GNU rewrote `coding->id` to, when it rewrote one.
    pub(crate) fn adjusted(self) -> Option<ResolvedEol> {
        match self {
            DecodeEolResolution::Adjusted(eol) => Some(eol),
            DecodeEolResolution::Specified(_)
            | DecodeEolResolution::NotSeen
            | DecodeEolResolution::Inhibited => None,
        }
    }
}

/// The end-of-line type a conversion actually runs with.
///
/// GNU's `eol_type` slot may hold a VECTOR of the three subsidiaries, which is
/// `EolType::Undecided` here; every conversion site in `coding.c` resolves that
/// vector before it converts a single byte -- encoders by forcing `Qunix`
/// (src/coding.c:7623), the decoder by detecting (src/coding.c:6785).  This type
/// is what remains after the resolution, so an unresolved eol type cannot reach
/// a byte transformation: there is no `Undecided` variant to pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum ResolvedEol {
    /// `Qunix`: `decode_eol` returns immediately (src/coding.c:6765).
    Unix,
    /// `Qdos`: CR LF collapses to LF (src/coding.c:6815-6847).
    Dos,
    /// `Qmac`: every CR becomes LF (src/coding.c:6809-6813).
    Mac,
}

impl ResolvedEol {
    /// The name suffix of the subsidiary `adjust_coding_eol_type` selects
    /// (src/coding.c:6480-6493, `AREF (eol_type, 0/1/2)`).
    pub(crate) fn suffix(self) -> &'static str {
        match self {
            ResolvedEol::Unix => "-unix",
            ResolvedEol::Dos => "-dos",
            ResolvedEol::Mac => "-mac",
        }
    }
}

/// GNU's `EOL_SEEN_*` bitmask (src/coding.c:1099-1102) reduced to the four
/// outcomes `decode_eol` can end its scan with.
///
/// `decode_eol` ORs a flag per line terminator over the WHOLE decoded text and
/// then folds the mask down: CR LF together with a stray CR is a DOS text
/// (src/coding.c:6798-6801), and any other mixture is unix
/// (src/coding.c:6800-6804).  Representing the fold's *result* rather than the
/// raw mask is what stops a caller from converting with a mixture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodeEolSeen {
    Lf,
    Crlf,
    Cr,
}

impl DecodeEolSeen {
    /// GNU `adjust_coding_eol_type` (src/coding.c:6471-6497): LF wins over
    /// CR LF wins over CR.  The fold in `detect_decoded_eol` has already made
    /// the outcome a single flag, so the priority is a total function here.
    fn adjust(self) -> ResolvedEol {
        match self {
            DecodeEolSeen::Lf => ResolvedEol::Unix,
            DecodeEolSeen::Crlf => ResolvedEol::Dos,
            DecodeEolSeen::Cr => ResolvedEol::Mac,
        }
    }
}

/// Port of the VECTOR branch of GNU `decode_eol` (src/coding.c:6783-6806).
///
/// Note what this is NOT: `detect_eol` (src/coding.c:6373) stops after
/// `MAX_EOL_CHECK_COUNT` (3) terminators and resolves a disagreement the moment
/// it meets one.  That function serves `Fdetect_coding_region`
/// (src/coding.c:8944) and answers a different question -- measured under GNU
/// 31.0.90, `(detect-coding-string "a\r\nb\r\nc\r\nd\r\ne\nf")` is
/// `(undecided-dos)` while `(decode-coding-string "a\r\nb\r\nc\r\nd\r\ne\nf"
/// 'undecided)` leaves every CR in place, because the decoder saw the fifth,
/// bare LF and called the text mixed.  Returns `None` for GNU's
/// `EOL_SEEN_NONE`, which leaves the coding system's eol type undecided -- the
/// case where `decode_eol` skips `adjust_coding_eol_type` altogether
/// (src/coding.c:6805) and the coding system's reported NAME keeps no suffix.
pub(crate) fn detected_decoded_eol(bytes: &[u8]) -> Option<ResolvedEol> {
    detect_decoded_eol_seen(bytes).map(DecodeEolSeen::adjust)
}

fn detect_decoded_eol_seen(bytes: &[u8]) -> Option<DecodeEolSeen> {
    const SEEN_LF: u8 = 1;
    const SEEN_CR: u8 = 2;
    const SEEN_CRLF: u8 = 4;
    let mut eol_seen = 0u8;
    let mut i = 0usize;
    // GNU walks every byte here (`for (p = ...; p < pend; p++)`), but the loop
    // only ever asks about two of the 256 values, so jumping between them
    // reaches the same answer while touching one position per line instead of
    // one per byte. On a 258 KB source file that is ~6,000 steps rather than
    // 258,413, and it is the whole decode-side cost of opening a file.
    while let Some(hit) = memchr::memchr2(b'\n', b'\r', &bytes[i..]) {
        i += hit;
        if bytes[i] == b'\n' {
            eol_seen |= SEEN_LF;
        } else if bytes.get(i + 1) == Some(&b'\n') {
            eol_seen |= SEEN_CRLF;
            i += 1;
        } else {
            eol_seen |= SEEN_CR;
        }
        i += 1;
    }
    // "Handle DOS-style EOLs in a file with stray ^M characters."
    if eol_seen & SEEN_CRLF != 0 && eol_seen & SEEN_CR != 0 && eol_seen & SEEN_LF == 0 {
        return Some(DecodeEolSeen::Crlf);
    }
    match eol_seen {
        0 => None,
        SEEN_LF => Some(DecodeEolSeen::Lf),
        SEEN_CRLF => Some(DecodeEolSeen::Crlf),
        SEEN_CR => Some(DecodeEolSeen::Cr),
        // Any other mixture: GNU falls back to EOL_SEEN_LF.
        _ => Some(DecodeEolSeen::Lf),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[doc(hidden)]
pub enum TextQuotingStyle {
    Grave,
    Straight,
    Curve,
}

impl TextQuotingStyle {
    #[doc(hidden)]
    pub fn from_symbol_value(value: Value, mode: SymbolMode) -> Option<Self> {
        value.as_symbol_name(mode)?.parse().ok()
    }

    pub(crate) fn symbol_name(self) -> &'static str {
        self.into()
    }

    const fn well_known(self) -> WellKnown {
        match self {
            Self::Grave => WellKnown::Grave,
            Self::Straight => WellKnown::Straight,
            Self::Curve => WellKnown::Curve,
        }
    }

    pub(crate) fn to_symbol(self) -> Value {
        Value::symbol(self.well_known())
    }
}

/// GNU `using_utf8` (`src/emacs.c:414-436`): whether the C library locale's
/// character set decodes UTF-8.
///
/// `main` reads the environment into the locale (`setlocale (LC_ALL, "")`,
/// `src/emacs.c:1653`) and snapshots this answer into `text_quoting_flag`
/// (`src/emacs.c:1656`), which Lisp sees as
/// `internal--text-quoting-flag` (`src/doc.c:735-736`).  The test is GNU's
/// own: `mbrtowc` must decode U+0100 from its UTF-8 bytes (`src/emacs.c:431`).
///
/// The answer is asked of a fresh `LC_CTYPE` locale object built from the
/// environment rather than of the process-wide locale.  GNU has already called
/// `setlocale` by this point, but changing this process's locale here would
/// silently change every other C-library caller in this runtime; a fresh
/// object reads the same environment without that side effect.  A locale the C
/// library cannot provide makes `newlocale` fail, which is the state GNU's
/// failed `setlocale` leaves in "C" as well (`src/emacs.c:1653-1656`).
#[cfg(unix)]
unsafe extern "C" {
    /// The C library's multibyte-to-wide conversion entry point.  GNU calls
    /// this exact function (`mbrtowc (&wc, "\xc4\x80", 2, &mbs)`,
    /// `src/emacs.c:431`); the libc crate does not bind it on Linux or Darwin.
    /// A null `ps` is the initial conversion state (C11 7.29.6.3.2), which is
    /// what GNU's zeroed `mbstate_t` gives for its one call.
    fn mbrtowc(
        pwc: *mut libc::wchar_t,
        s: *const libc::c_char,
        n: libc::size_t,
        ps: *mut core::ffi::c_void,
    ) -> libc::size_t;
}

#[cfg(unix)]
fn locale_uses_utf8() -> bool {
    use std::ptr;

    // `""` names the environment, exactly as in `setlocale` (`src/emacs.c:1653`).
    let locale = unsafe { libc::newlocale(libc::LC_CTYPE_MASK, c"".as_ptr(), ptr::null_mut()) };
    if locale.is_null() {
        return false;
    }
    let previous = unsafe { libc::uselocale(locale) };
    let mut wide: libc::wchar_t = 0;
    let bytes = [0xC4_u8, 0x80_u8];
    let decoded = unsafe {
        mbrtowc(
            &mut wide,
            bytes.as_ptr().cast(),
            bytes.len(),
            ptr::null_mut(),
        )
    };
    unsafe {
        libc::uselocale(previous);
        libc::freelocale(locale);
    }
    // `mbrtowc (&wc, "\xc4\x80", 2, &mbs) == 2 && wc == 0x100`
    // (`src/emacs.c:431`).  `wchar_t` is signed on some hosts, so compare the
    // numeric code point rather than a bit pattern.
    decoded == 2 && wide as u32 == 0x100
}

/// GNU compiles `mbrtowc` out on WINDOWSNT and returns false there
/// (`src/emacs.c:418-436`).
#[cfg(not(unix))]
fn locale_uses_utf8() -> bool {
    false
}

/// Whether GNU's `main` would have set `text_quoting_flag` in this process
/// (`src/emacs.c:1656`).
///
/// GNU snapshots the answer once, before any Lisp runs, so it is cached for
/// the life of the process; a later `setlocale` does not move it.
pub fn process_locale_uses_utf8() -> bool {
    static ANSWER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANSWER.get_or_init(locale_uses_utf8)
}

/// `LEFT_SINGLE_QUOTATION_MARK`, the character `default_to_grave_quoting_style`
/// asks the display table about (`src/doc.c:646-647`).
const LEFT_SINGLE_QUOTATION_MARK: i64 = 0x2018;

/// `DISP_TABLE_EXTRA_SLOTS` (`src/disptab.h:52`): a char-table whose purpose
/// is `display-table` must carry exactly these 18 extra slots before
/// `DISP_TABLE_P` (`src/disptab.h:26-29`) calls it a display table.
/// `display-table`'s `char-table-extra-slots` property is the same number
/// (`lisp/disp-table.el:31`), so this is what `make-display-table` produces.
const DISPLAY_TABLE_EXTRA_SLOTS: usize = 18;

/// GNU `text_quoting_flag` (`src/doc.c:735-736`), the first input of
/// `default_to_grave_quoting_style` (`src/doc.c:642-643`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextQuotingFlag {
    /// nil: a nil `text-quoting-style` is `grave`, and the display table is
    /// never consulted.
    Clear,
    /// non-nil: curved quotes may be displayable; the display table decides.
    Set,
}

impl TextQuotingFlag {
    fn from_value(value: Value) -> Self {
        if value.is_nil() {
            Self::Clear
        } else {
            Self::Set
        }
    }
}

/// What `standard-display-table` substitutes for U+2018, the second input of
/// `default_to_grave_quoting_style` (`src/doc.c:644-649`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeftSingleQuoteDisplay {
    /// `standard-display-table` is not a display table, has no entry for
    /// U+2018, or the entry is anything but a one-element vector holding the
    /// fixnum `` ` `` (`src/doc.c:644-649`).
    NotAsciiBacktick,
    /// The entry is `` [?`] ``: the table replaces the curved quote with the
    /// ASCII backtick character itself (`src/doc.c:648-649`).
    AsciiBacktick,
}

/// The two inputs of GNU `default_to_grave_quoting_style`
/// (`src/doc.c:638-650`), named so the decision reads as the C does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NilQuotingStyleInputs {
    flag: TextQuotingFlag,
    left_single_quote: LeftSingleQuoteDisplay,
}

impl NilQuotingStyleInputs {
    /// `default_to_grave_quoting_style` (`src/doc.c:638-650`).
    fn resolves_to_grave(self) -> bool {
        match self.flag {
            // `if (!text_quoting_flag) return true;` (`src/doc.c:642-643`).
            TextQuotingFlag::Clear => true,
            // `return (VECTORP (dv) && ASIZE (dv) == 1
            //          && BASE_EQ (AREF (dv, 0), make_fixnum ('\`')));`
            // (`src/doc.c:648-649`).  Only the literal backtick character
            // triggers `grave`; the homoglyph-faced glyph code that
            // `startup--setup-quote-display` installs (`lisp/startup.el:1026-1029`)
            // does not.
            TextQuotingFlag::Set => self.left_single_quote == LeftSingleQuoteDisplay::AsciiBacktick,
        }
    }
}

/// `DISP_TABLE_P` plus `DISP_CHAR_VECTOR` for U+2018 (`src/disptab.h:26-63`).
fn left_single_quote_display(table: Value, mode: SymbolMode) -> LeftSingleQuoteDisplay {
    // DISP_TABLE_P (`src/disptab.h:26-29`): a char-table, its purpose is the
    // interned symbol `display-table` (EQ, so an uninterned lookalike is not
    // one), and it has exactly DISP_TABLE_EXTRA_SLOTS extra slots.
    if !table.is_char_table() {
        return LeftSingleQuoteDisplay::NotAsciiBacktick;
    }
    let Some(obj) = table.as_char_table_obj() else {
        return LeftSingleQuoteDisplay::NotAsciiBacktick;
    };
    let purpose = obj.purpose();
    if !eq_value_swp(
        &purpose,
        &Value::symbol("display-table"),
        mode == SymbolMode::Positioned,
    ) {
        return LeftSingleQuoteDisplay::NotAsciiBacktick;
    }
    if obj.extras.len() != DISPLAY_TABLE_EXTRA_SLOTS {
        return LeftSingleQuoteDisplay::NotAsciiBacktick;
    }
    // DISP_CHAR_VECTOR (`src/disptab.h:56-63`): a non-ASCII character is
    // resolved by `disp_char_vector` (`src/xdisp.c:18413-18433`), which is
    // `char_table_ref` -- the entry, else the default, else the parent.
    let entry = crate::emacs_core::chartable::ct_ref(&table, LEFT_SINGLE_QUOTATION_MARK);
    if !entry.is_vector() {
        return LeftSingleQuoteDisplay::NotAsciiBacktick;
    }
    let Some(elements) = entry.as_vector_data() else {
        return LeftSingleQuoteDisplay::NotAsciiBacktick;
    };
    if elements.len() == 1 && elements.at(0).as_fixnum() == Some(i64::from(b'`')) {
        LeftSingleQuoteDisplay::AsciiBacktick
    } else {
        LeftSingleQuoteDisplay::NotAsciiBacktick
    }
}

/// GNU `Ftext_quoting_style` (`src/doc.c:652-678`) as one decision.
///
/// `grave`, `straight` and `curve` are returned verbatim; nil asks
/// `default_to_grave_quoting_style` (`src/doc.c:666-671`), and every other
/// non-nil value is `curve` (`src/doc.c:677`).  Both `(text-quoting-style)`
/// and the internal callers share this function so the Lisp answer and the
/// quoting actually applied to messages cannot disagree.
fn resolve_text_quoting_style(
    var: Value,
    flag: TextQuotingFlag,
    left_single_quote: LeftSingleQuoteDisplay,
    mode: SymbolMode,
) -> TextQuotingStyle {
    if var.is_nil() {
        let inputs = NilQuotingStyleInputs {
            flag,
            left_single_quote,
        };
        return if inputs.resolves_to_grave() {
            TextQuotingStyle::Grave
        } else {
            TextQuotingStyle::Curve
        };
    }
    TextQuotingStyle::from_symbol_value(var, mode).unwrap_or(TextQuotingStyle::Curve)
}

/// Resolve the effective text-quoting style from the current variables,
/// mirroring GNU `Ftext_quoting_style` (`src/doc.c:652-678`): the variable's
/// `grave`, `straight` and `curve` are returned verbatim, any other non-nil
/// value is `curve`, and nil reads `internal--text-quoting-flag` and the
/// standard display table's U+2018 entry (`src/doc.c:638-650`).
#[doc(hidden)]
pub fn effective_text_quoting_style<
    'a,
    V: neovm_edit::emacs_core::edit_host::EditVariableRead<'a>,
>(
    vars: V,
    mode: SymbolMode,
) -> TextQuotingStyle {
    let var = vars
        .value_by_name("text-quoting-style")
        .unwrap_or(Value::NIL);
    let flag = vars
        .value_by_name("internal--text-quoting-flag")
        .unwrap_or(Value::NIL);
    let table = vars
        .value_by_name("standard-display-table")
        .unwrap_or(Value::NIL);
    resolve_text_quoting_style(
        var,
        TextQuotingFlag::from_value(flag),
        // `default_to_grave_quoting_style` returns at the flag check without
        // looking at the table (`src/doc.c:642-645`); keep that short circuit
        // so a non-UTF-8 locale costs no char-table lookup.
        if flag.is_nil() {
            LeftSingleQuoteDisplay::NotAsciiBacktick
        } else {
            left_single_quote_display(table, mode)
        },
        mode,
    )
}

/// The `(text-quoting-style)` builtin's half of the same decision, from a
/// `Context` whose dynamic bindings must be respected.
pub(crate) fn context_text_quoting_style<H: TextHost>(eval: &H, args: Vec<Value>) -> EvalResult {
    expect_args("text-quoting-style", &args, 0)?;
    // GNU's fixed `Qtext_quoting_style`; the function is called for every
    // message that quotes text and previously interned the spelling per call.
    static TEXT_QUOTING_STYLE: WellKnown = WellKnown::TextQuotingStyle;
    let lookup = |name: &str| eval.eval_symbol_by_id(intern(name)).unwrap_or(Value::NIL);
    let var = eval
        .eval_symbol_by_id(TEXT_QUOTING_STYLE.id())
        .unwrap_or(Value::NIL);
    let flag = lookup("internal--text-quoting-flag");
    let table = lookup("standard-display-table");
    let style = resolve_text_quoting_style(
        var,
        TextQuotingFlag::from_value(flag),
        if flag.is_nil() {
            LeftSingleQuoteDisplay::NotAsciiBacktick
        } else {
            left_single_quote_display(table, eval.symbol_mode())
        },
        eval.symbol_mode(),
    );
    Ok(style.to_symbol())
}

/// Requote the grave accent (`` ` ``) and apostrophe (`'`) in a C-level error
/// message according to STYLE, mirroring GNU `doprnt` (`src/doprnt.c:490-505`),
/// which every `error()`/`verror()` message passes through:
///   - `curve'    : `` ` `` -> ‘ (U+2018), `'` -> ’ (U+2019)
///   - `straight' : `` ` `` -> `'`, `'` unchanged
///   - `grave'    : unchanged
#[doc(hidden)]
pub fn requote_c_error_message(msg: &str, style: TextQuotingStyle) -> String {
    match style {
        TextQuotingStyle::Grave => msg.to_string(),
        TextQuotingStyle::Straight => msg.replace('`', "'"),
        TextQuotingStyle::Curve => {
            let mut out = String::with_capacity(msg.len());
            for ch in msg.chars() {
                match ch {
                    '`' => out.push('\u{2018}'),
                    '\'' => out.push('\u{2019}'),
                    other => out.push(other),
                }
            }
            out
        }
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn non_nil_symbol_id(value: &Value, mode: SymbolMode) -> Option<SymId> {
    if value.is_nil() {
        None
    } else {
        value.as_symbol_id(mode)
    }
}

/// Validate a coding-system hook argument exactly as GNU `CHECK_SYMBOL` does for
/// `:post-read-conversion` / `:pre-write-conversion`: `nil` and any symbol are
/// accepted (`nil` yields `None`, i.e. "no hook"); any other value — most often
/// a `lambda` — signals `wrong-type-argument (symbolp VALUE)`.  GNU performs
/// this check unconditionally in both `Fdefine_coding_system_internal`
/// (src/coding.c:11083, 11087) and `Fcoding_system_put` (11562, 11567).  neomacs
/// previously coerced a non-symbol silently to `None` via `non_nil_symbol_id`,
/// so e.g. `(define-coding-system … :post-read-conversion (lambda …))` defined
/// without error and then ignored the hook, whereas GNU rejects it at
/// definition time.
fn check_symbol_hook_arg(value: &Value, mode: SymbolMode) -> Result<Option<SymId>, Flow> {
    if value.is_nil() {
        Ok(None)
    } else if let Some(id) = value.as_symbol_id(mode) {
        Ok(Some(id))
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *value],
        ))
    }
}

// ---------------------------------------------------------------------------
// CodingSystemInfo
// ---------------------------------------------------------------------------

/// Information about a single coding system.
/// Reserved `int_properties` keys carrying a coding system's ISO-2022
/// designation/flags data. `int_properties` is pdump-serialized but not
/// surfaced by `coding-system-plist`, and these out-of-range keys cannot
/// collide with any integer a `coding-system-put` would use.
#[cfg(not(any(test, feature = "test-support")))]
const ISO2022_KEY_INITIAL: i64 = i64::MIN;
#[cfg(any(test, feature = "test-support"))]
pub const ISO2022_KEY_INITIAL: i64 = i64::MIN;
#[cfg(not(any(test, feature = "test-support")))]
const ISO2022_KEY_REQUEST: i64 = i64::MIN + 1;
#[cfg(any(test, feature = "test-support"))]
pub const ISO2022_KEY_REQUEST: i64 = i64::MIN + 1;
#[cfg(not(any(test, feature = "test-support")))]
const ISO2022_KEY_FLAGS: i64 = i64::MIN + 2;
#[cfg(any(test, feature = "test-support"))]
pub const ISO2022_KEY_FLAGS: i64 = i64::MIN + 2;
const ISO2022_KEY_REG_USAGE: i64 = i64::MIN + 3;
/// Reserved int_properties key holding the verbatim define-coding-system plist
/// (arg 11), used to reproduce GNU's stored plist order in coding-system-plist.
const PLIST_VERBATIM_KEY: i64 = i64::MIN + 4;
/// Reserved int_properties key holding the ordered plist of properties set via
/// `coding-system-put`.  GNU stores a coding system's plist directly on its
/// shared spec (`CODING_ATTR_PLIST`, src/coding.c) and `coding-system-put` does
/// `plist_put` on it; `coding-system-get`/`coding-system-plist` read it back.
/// neomacs reconstructs the bulk of that plist from typed fields, so the
/// put-time overrides are kept here as a live Lisp plist (preserving GNU's
/// `plist_put` order: in-place update for an existing key, append for a new
/// one) and folded onto every reconstructed `coding-system-plist`.
const PUT_OVERRIDES_KEY: i64 = i64::MIN + 5;
const CCL_KEY_DECODER: i64 = i64::MIN + 6;
const CCL_KEY_ENCODER: i64 = i64::MIN + 7;
const CCL_KEY_VALIDS: i64 = i64::MIN + 8;
// GNU encodes this definition-time attribute separately from the mutable plist.
const UNDECIDED_KEY_INHIBIT_NULL: i64 = i64::MIN + 9;
// Definition-time `coding_attr_utf_bom` retains the original Lisp object, so
// mutations of its cons remain shared with the compiled attribute. Only the
// bootstrap registry uses two symbol slots, avoiding allocation before Lisp
// initialization has supplied the real BOM object.
const UTF_BOM_KEY_FIRST: i64 = i64::MIN + 10;
const UTF_BOM_KEY_SECOND: i64 = i64::MIN + 11;
const UNDECIDED_KEY_PREFER_UTF8: i64 = i64::MIN + 12;
/// Charset identities marked safe when an ISO-2022 system is defined
/// (`coding.c:11064-11068`). Missing means live membership.
const ISO2022_KEY_SAFE_CHARSETS: i64 = i64::MIN + 13;
/// `t` when the original `:charset-list` argument was the symbol `iso-2022`
/// (`coding.c:11298-11299`). An explicit one-element list of a charset that
/// happens to be named `iso-2022` stores nil. Missing on an old dump falls
/// back to the symbol-name test.
const ISO2022_KEY_FULL: i64 = i64::MIN + 14;
/// Reserved `int_properties` keys storing GNU's typed `coding_attr_decode_tbl`
/// and `coding_attr_encode_tbl` (`src/coding.c:11075,11080,11552,11558`),
/// independent of the mutable plist.
const DECODE_TRANSLATION_TABLE_KEY: i64 = i64::MIN + 15;
const ENCODE_TRANSLATION_TABLE_KEY: i64 = i64::MIN + 16;
/// Reserved `int_properties` key storing GNU's `coding_attr_utf_16_endian`
/// (`src/coding.c:11241`: `'big` or `'little`) for custom `:coding-type 'utf-16`.
const UTF16_ENDIAN_KEY: i64 = i64::MIN + 17;

fn definition_property(info: &CodingSystemInfo, key: SymId) -> Option<Value> {
    let mut plist = *info.int_properties.get(&PLIST_VERBATIM_KEY)?;
    while plist.is_cons() {
        let property = plist.cons_car();
        let rest = plist.cons_cdr();
        if !rest.is_cons() {
            return None;
        }
        let value = rest.cons_car();
        if property == Value::from_sym_id(key) {
            return Some(value);
        }
        plist = rest.cons_cdr();
    }
    None
}

pub(crate) enum BomAutoCoding {
    Utf8 {
        signature: Value,
        without_signature: Value,
    },
    Utf16 {
        little: Value,
        big: Value,
    },
}

/// Resolve GNU's compiled UTF type/BOM pair, independently of the public plist.
pub(crate) fn bom_auto_coding(mgr: &CodingSystemManager, name: &str) -> Option<BomAutoCoding> {
    let resolved = resolve_runtime_name(mgr, name)?;
    let info = mgr.get(&resolved)?;
    let attrs = if info.int_properties.contains_key(&UTF_BOM_KEY_FIRST)
        || info.int_properties.contains_key(&PLIST_VERBATIM_KEY)
    {
        info
    } else {
        mgr.get(strip_eol_suffix(&resolved)).unwrap_or(info)
    };
    let pair = if let Some(first) = attrs.int_properties.get(&UTF_BOM_KEY_FIRST) {
        if first.is_cons() {
            (first.cons_car(), first.cons_cdr())
        } else {
            (*first, *attrs.int_properties.get(&UTF_BOM_KEY_SECOND)?)
        }
    } else {
        // Older dumps already retain the original definition plist separately
        // from put-time overrides. Recover its BOM without trusting a mutable
        // coding-system-put value or changing the dump format.
        let bom = definition_property(attrs, intern(":bom"))?;
        if !bom.is_cons() {
            return None;
        }
        (bom.cons_car(), bom.cons_cdr())
    };
    match resolve_sym(info.coding_type) {
        "utf-8" => Some(BomAutoCoding::Utf8 {
            signature: pair.0,
            without_signature: pair.1,
        }),
        "utf-16" => Some(BomAutoCoding::Utf16 {
            little: pair.0,
            big: pair.1,
        }),
        _ => None,
    }
}

/// GNU's compiled UTF-8 BOM requirement, independent of the mutable plist.
pub(crate) fn utf8_uses_signature(mgr: &CodingSystemManager, name: &str) -> bool {
    let Some(resolved) = resolve_runtime_name(mgr, name) else {
        return false;
    };
    let Some(info) = mgr.get(&resolved) else {
        return false;
    };
    let attrs = if info.int_properties.contains_key(&UTF_BOM_KEY_FIRST)
        || info.int_properties.contains_key(&PLIST_VERBATIM_KEY)
    {
        info
    } else {
        mgr.get(strip_eol_suffix(&resolved)).unwrap_or(info)
    };
    resolve_sym(info.coding_type) == "utf-8" && coding_has_bom(attrs)
}

pub(crate) fn undecided_prefers_utf8(mgr: &CodingSystemManager, name: &str) -> bool {
    let Some(resolved) = resolve_runtime_name(mgr, name) else {
        return false;
    };
    let Some(info) = mgr.get(&resolved) else {
        return false;
    };
    let attrs = if info.int_properties.contains_key(&UNDECIDED_KEY_PREFER_UTF8)
        || info.int_properties.contains_key(&PLIST_VERBATIM_KEY)
    {
        info
    } else {
        mgr.get(strip_eol_suffix(&resolved)).unwrap_or(info)
    };
    attrs
        .int_properties
        .get(&UNDECIDED_KEY_PREFER_UTF8)
        .copied()
        .or_else(|| definition_property(attrs, intern(":prefer-utf-8")))
        .is_some_and(|value| value.is_truthy())
}

/// The compiled-program designators and byte-validity table carried by a CCL
/// coding system. These are the three type-specific attributes GNU's
/// `define-coding-system` passes after the common coding attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CclCodingSpec {
    pub(crate) decoder: Value,
    pub(crate) encoder: Value,
    pub(crate) valids: Value,
}

pub(crate) fn ccl_coding_spec(info: &CodingSystemInfo) -> Option<CclCodingSpec> {
    Some(CclCodingSpec {
        decoder: *info.int_properties.get(&CCL_KEY_DECODER)?,
        encoder: *info.int_properties.get(&CCL_KEY_ENCODER)?,
        valids: *info.int_properties.get(&CCL_KEY_VALIDS)?,
    })
}

/// ISO-2022 control flags, one variant per bit. Bit values match
/// `coding-system-iso-2022-flags` (mule.el) and `CODING_ISO_FLAG_*` (coding.c).
/// Modelled as a real enum (via enumflags2) so individual flags can be matched
/// and a flag set is a `BitFlags<IsoFlag>`.
#[enumflags2::bitflags]
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum IsoFlag {
    LongForm = 0x0001,
    AsciiAtEol = 0x0002,
    AsciiAtCntl = 0x0004,
    SevenBits = 0x0008,
    LockingShift = 0x0010,
    SingleShift = 0x0020,
    Designation = 0x0040,
    Revision = 0x0080,
    InitAtBol = 0x0200,
    DesignateAtBol = 0x0400,
    Composition = 0x2000,
    UseRoman = 0x8000,
    UseOldjis = 0x10000,
    /// `8-bit-level-4` (`mule.el:658-662`, `CODING_ISO_FLAG_LEVEL_4`).
    /// An 8-bit single-shift accepts a GL lead. The default 8-bit level is
    /// 4A and accepts a GR lead.
    Level4 = 0x20000,
}

/// The ISO-2022 designation state of a coding system: the charset initially
/// loaded into each graphic register G0-G3 (`initial`), the charset->register
/// map consulted while encoding (`request`), and the control `flags`.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone)]
pub(crate) struct Iso2022Spec {
    pub initial: [Option<SymId>; 4],
    pub request: Vec<(SymId, u8)>,
    /// `(reg94, reg96)` — the graphic register that 94- and 96-character sets
    /// are designated to while encoding (GNU `coding_attr_iso_usage`). A value
    /// of 4 means "no fixed register"; such charsets fall back to G0.
    pub(crate) reg_usage: (u8, u8),
    pub flags: enumflags2::BitFlags<IsoFlag>,
    /// Identities safe at define time. `None` is live membership: a hand-built
    /// spec, an old dump, or a preloaded full-support system after loadup.
    pub(crate) safe_charsets: Option<Vec<SymId>>,
    /// The original argument was the symbol `iso-2022`, not a one-element
    /// list of a charset with that name (`coding.c:11020-11024`).
    pub(crate) full_support: bool,
}

impl Iso2022Spec {
    /// The graphic register (0-3) a charset is designated to while encoding.
    pub(crate) fn register_of(&self, charset: SymId) -> Option<u8> {
        self.request
            .iter()
            .find(|(cs, _)| *cs == charset)
            .map(|(_, reg)| *reg)
    }

    /// The graphic register a charset of the given set size is encoded into,
    /// following GNU's reg-usage rule (`setup_iso_safe_charsets`): a 96-set
    /// uses `reg96`, any other set uses `reg94`; a register of 4 ("none")
    /// falls back to G0.
    pub(crate) fn encode_register(&self, chars_96: bool) -> usize {
        let reg = if chars_96 {
            self.reg_usage.1
        } else {
            self.reg_usage.0
        };
        if reg < 4 { usize::from(reg) } else { 0 }
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// Parse a coding system's stored ISO-2022 designation/flags data, if present.
pub(crate) fn iso2022_spec(info: &CodingSystemInfo, mode: SymbolMode) -> Option<Iso2022Spec> {
    let initial_val = info.int_properties.get(&ISO2022_KEY_INITIAL)?;
    let request_val = info.int_properties.get(&ISO2022_KEY_REQUEST)?;
    let flags_bits = info.int_properties.get(&ISO2022_KEY_FLAGS)?.as_int()?;

    let mut initial = [None; 4];
    if let Some(vec) = initial_val.as_vector_data() {
        for (slot, elem) in initial.iter_mut().zip(vec.iter()) {
            *slot = if elem.is_nil() {
                None
            } else {
                elem.as_symbol_id(mode)
            };
        }
    }

    let mut request = Vec::new();
    if let Some(pairs) = neovm_value::value::list_to_vec(request_val) {
        for pair in pairs {
            if let (Some(cs), Some(reg)) =
                (pair.cons_car().as_symbol_id(mode), pair.cons_cdr().as_int())
                && (0..4).contains(&reg)
            {
                request.push((cs, reg as u8));
            }
        }
    }

    let reg_usage = info
        .int_properties
        .get(&ISO2022_KEY_REG_USAGE)
        .map(|v| {
            let car = v.cons_car().as_int().unwrap_or(4);
            let cdr = v.cons_cdr().as_int().unwrap_or(4);
            (car.clamp(0, 255) as u8, cdr.clamp(0, 255) as u8)
        })
        .unwrap_or((4, 4));

    Some(Iso2022Spec {
        initial,
        request,
        reg_usage,
        flags: enumflags2::BitFlags::from_bits_truncate(flags_bits as u32),
        safe_charsets: stored_iso2022_safe_charsets(info, mode),
        full_support: coding_is_iso2022_full_support(info),
    })
}

/// `None` when the key was never stored. An empty vector is still `Some`:
/// that coding system listed no charset.
fn stored_iso2022_safe_charsets(info: &CodingSystemInfo, mode: SymbolMode) -> Option<Vec<SymId>> {
    let stored = info.int_properties.get(&ISO2022_KEY_SAFE_CHARSETS)?;
    let names: Vec<SymId> = stored
        .as_vector_data()
        .map(|slots| {
            slots
                .iter()
                .filter_map(|elem| elem.as_symbol_id(mode))
                .collect()
        })
        .unwrap_or_default();
    if coding_is_iso2022_full_support(info) {
        Some(crate::emacs_core::charset::iso2022_refresh_full_support(
            info.name, &names,
        ))
    } else {
        Some(names)
    }
}

fn iso2022_safe_charset_value(charset_list: &[SymId], full: bool) -> Value {
    let names = if full {
        crate::emacs_core::charset::charset_iso2022_members()
    } else {
        charset_list.to_vec()
    };
    Value::vector(names.into_iter().map(Value::from_sym_id).collect())
}

/// GNU `error("Can't handle charset `%s'")` routed through `doprnt`, which
/// translates the C-level backtick/apostrophe pair according to the caller's
/// `text-quoting-style` (`doprnt.c:493-499`).
fn cant_handle_charset(name: &str, quoting_style: TextQuotingStyle) -> Flow {
    let message = requote_c_error_message(&format!("Can't handle charset `{name}'"), quoting_style);
    signal("error", vec![Value::string(message)])
}

/// Explicit `:charset-list` entries (`coding.c:11041-11060`).
///
/// Each entry must be a defined charset. An iso-2022 list rejects a charset
/// with no final, and an emacs-mule list rejects a charset with no mule id.
/// The bare `iso-2022` / `emacs-mule` symbols do not come through here.
fn explicit_charset_entries(
    items: &[Value],
    mode: SymbolMode,
    coding_type: &str,
    quoting_style: TextQuotingStyle,
) -> Result<Vec<SymId>, Flow> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(symbol) = item.as_symbol_id(mode) else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("charsetp"), *item],
            ));
        };
        let Some(identity) = crate::emacs_core::charset::charset_defined_identity(symbol) else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("charsetp"), Value::from_sym_id(symbol)],
            ));
        };
        if coding_type == "iso-2022" {
            match crate::emacs_core::charset::charset_iso_final_of(identity) {
                Some(final_char) if final_char >= 0 => {}
                _ => return Err(cant_handle_charset(resolve_sym(identity), quoting_style)),
            }
        } else if coding_type == "emacs-mule" {
            match crate::emacs_core::charset::charset_emacs_mule_id_of(identity) {
                Some(mule_id) if mule_id >= 0 => {}
                _ => return Err(cant_handle_charset(resolve_sym(identity), quoting_style)),
            }
        }
        out.push(identity);
    }
    Ok(out)
}

/// GNU's shift-jis and big5 charset-list shape checks, run at define time
/// before registration (`src/coding.c:11341-11392`): shift-jis takes three
/// or four charsets (dimensions 1, 1, 2[, 2]); big5 takes exactly two
/// (dimensions 1, 2).  The error data is GNU's formatted `error` string,
/// e.g. `(error "Dimension of charset X is not one")`.
fn validate_charset_coding_list(coding_type: &str, charsets: &[SymId]) -> Result<(), Flow> {
    let dimension_error = |charset: SymId, expected: &str| {
        signal(
            "error",
            vec![Value::string(format!(
                "Dimension of charset {} is not {}",
                resolve_sym(charset),
                expected
            ))],
        )
    };
    let check_dimension = |charset: SymId, expected: i64| {
        if super::charset::charset_dimension_by_sym(charset) != Some(expected) {
            return Err(dimension_error(
                charset,
                if expected == 1 { "one" } else { "two" },
            ));
        }
        Ok(())
    };
    match coding_type {
        "shift-jis" => {
            if charsets.len() != 3 && charsets.len() != 4 {
                return Err(signal(
                    "error",
                    vec![Value::string("There should be three or four charsets")],
                ));
            }
            check_dimension(charsets[0], 1)?;
            check_dimension(charsets[1], 1)?;
            check_dimension(charsets[2], 2)?;
            if let Some(&fourth) = charsets.get(3) {
                check_dimension(fourth, 2)?;
            }
        }
        "big5" => {
            if charsets.len() != 2 {
                return Err(signal(
                    "error",
                    vec![Value::string("There should be just two charsets")],
                ));
            }
            check_dimension(charsets[0], 1)?;
            check_dimension(charsets[1], 2)?;
        }
        _ => {}
    }
    Ok(())
}

pub use crate::encoding::CodingSystemInfo;

impl CodingSystemInfo {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn new(name: &str, coding_type: &str, mnemonic: char, eol_type: EolType) -> Self {
        Self {
            name: intern(name),
            coding_type: intern(coding_type),
            mnemonic,
            eol_type,
            ascii_compatible_p: false,
            charset_list: Vec::new(),
            post_read_conversion: None,
            pre_write_conversion: None,
            default_char: None,
            for_unibyte: false,
            properties: HashMap::new(),
            int_properties: HashMap::new(),
        }
    }

    /// Return the base name (strip -unix/-dos/-mac suffix).
    #[cfg(test)]
    fn base_name(&self) -> String {
        let name = resolve_sym(self.name);
        for suffix in &["-unix", "-dos", "-mac"] {
            if let Some(stripped) = name.strip_suffix(suffix) {
                return stripped.to_string();
            }
        }
        name.to_string()
    }
}

// ---------------------------------------------------------------------------
// CodingSystemManager
// ---------------------------------------------------------------------------

/// What the accessor builtins answer for one coding-system symbol, memoized.
///
/// GNU keeps a coding system's plist, base and eol-type in its spec vector
/// (`CODING_ATTR_PLIST`, `Fcoding_system_base`, `Fcoding_system_eol_type`:
/// one hash lookup and an `AREF`), and `coding-system-get` is Lisp over
/// `coding-system-plist`. Here every accessor resolved names through
/// strings -- symbol to `String`, alias walk, EOL-suffix stripping, bucket
/// name, then `intern` for each key of a freshly consed plist -- about 6,400
/// instructions per `coding-system-plist`, 20-40x GNU, and
/// `sort-coding-systems` (125 systems, every `org-mode` activation) took
/// 12 ms to GNU's 2.4 ms. The answers depend only on the registry, so they
/// are computed once per symbol and dropped whenever the registry changes
/// (`register`, `add_alias`, `get_mut` -- the only writers). `eol-type`
/// memoizes fixnums only: GNU returns a fresh copy of an undecided system's
/// vector, and so does the uncached path.
#[derive(Default)]
struct CodingLookupCache {
    plist: FxHashMap<SymId, Value>,
    base: FxHashMap<SymId, Value>,
    eol_type: FxHashMap<SymId, Value>,
    coding_type: FxHashMap<SymId, Value>,
}

/// Central registry for all coding systems and their aliases.
pub struct CodingSystemManager {
    /// Registered coding systems, keyed by canonical name.
    pub systems: FxHashMap<SymId, CodingSystemInfo>,
    /// Registration order of canonical names in `systems` (oldest-first).
    /// Preserved across pdump round-trips and used as the deterministic
    /// fallback when no Lisp `coding-system-list` variable is in scope,
    /// avoiding `FxHashMap` iteration order.
    definition_order: Vec<SymId>,
    /// Alias -> canonical name mapping.
    pub aliases: FxHashMap<SymId, SymId>,
    /// GNU stores aliases in each coding-system spec and appends new aliases
    /// at the tail.  Keep the same order for `coding-system-aliases`.
    pub alias_order: FxHashMap<SymId, Vec<SymId>>,
    /// Detection priority list (ordered list of system names).
    pub priority: Vec<SymId>,
    /// Current keyboard coding system.
    keyboard_coding: SymId,
    /// Current terminal coding system.
    terminal_coding: SymId,
    /// Most recently defined `:coding-type 'shift-jis` coding system
    /// (mirrors GNU `Vsjis_coding_system`, `src/coding.c:11373`).
    sjis_coding: Option<SymId>,
    /// Most recently defined `:coding-type 'big5` coding system
    /// (mirrors GNU `Vbig5_coding_system`, `src/coding.c:11396`).
    big5_coding: Option<SymId>,
    /// Memoized accessor answers (see [`CodingLookupCache`]); interior
    /// mutability because the accessors take `&self`.
    lookup_cache: std::cell::RefCell<CodingLookupCache>,
}

impl CodingSystemManager {
    /// Create a new manager pre-populated with the standard coding systems.
    pub fn new() -> Self {
        let mut mgr = Self {
            systems: FxHashMap::default(),
            definition_order: Vec::new(),
            aliases: FxHashMap::default(),
            alias_order: FxHashMap::default(),
            priority: Vec::new(),
            // GNU `create_terminal` (terminal.c:309-318) defaults each
            // terminal's keyboard coding to `no-conversion` and its
            // terminal coding to `undecided`, consulting
            // `default-keyboard-coding-system` /
            // `default-terminal-coding-system` only when already bound to
            // a valid coding system (the daemon case).  This manager is
            // constructed before those variables exist, so the
            // unconditional defaults apply; mule.el's
            // `set-locale-environment` overrides them afterwards under
            // UTF-8 locales, exactly as GNU's does.
            keyboard_coding: intern("no-conversion"),
            terminal_coding: intern("undecided"),
            // `new()` pre-populates `chinese-big5` below and has no pre-populated
            // `shift-jis` coding system (loadup registers `japanese-shift-jis*`).
            sjis_coding: None,
            big5_coding: Some(intern("chinese-big5")),
            lookup_cache: Default::default(),
        };

        // Register standard coding systems
        mgr.register(CodingSystemInfo::new(
            "utf-8",
            "utf-8",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-unix",
            "utf-8",
            'U',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-dos",
            "utf-8",
            'U',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-mac",
            "utf-8",
            'U',
            EolType::Mac,
        ));
        for (name, eol) in [
            ("utf-8-with-signature", EolType::Undecided),
            ("utf-8-with-signature-unix", EolType::Unix),
            ("utf-8-with-signature-dos", EolType::Dos),
            ("utf-8-with-signature-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "utf-8", 'U', eol);
            info.charset_list = vec![intern("unicode")];
            info.properties.insert(intern(":bom"), Value::T);
            mgr.register(info);
        }
        mgr.register(CodingSystemInfo::new(
            "iso-latin-1",
            "charset",
            'l',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-1-unix",
            "charset",
            'l',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-1-dos",
            "charset",
            'l',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-1-mac",
            "charset",
            'l',
            EolType::Mac,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-5",
            "charset",
            '9',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-5-unix",
            "charset",
            '9',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-5-dos",
            "charset",
            '9',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-5-mac",
            "charset",
            '9',
            EolType::Mac,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-9",
            "charset",
            '0',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-9-unix",
            "charset",
            '0',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-9-dos",
            "charset",
            '0',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-9-mac",
            "charset",
            '0',
            EolType::Mac,
        ));
        mgr.register(CodingSystemInfo::new(
            "us-ascii",
            "charset",
            'A',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "us-ascii-unix",
            "charset",
            'A',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "us-ascii-dos",
            "charset",
            'A',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "us-ascii-mac",
            "charset",
            'A',
            EolType::Mac,
        ));
        for (name, eol) in [
            ("raw-text", EolType::Undecided),
            ("raw-text-unix", EolType::Unix),
            ("raw-text-dos", EolType::Dos),
            ("raw-text-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "raw-text", '=', eol);
            info.for_unibyte = true;
            mgr.register(info);
        }
        mgr.register(CodingSystemInfo::new(
            "undecided",
            "undecided",
            '-',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "undecided-unix",
            "undecided",
            '-',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "undecided-dos",
            "undecided",
            '-',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "undecided-mac",
            "undecided",
            '-',
            EolType::Mac,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-emacs",
            "utf-8",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-emacs-unix",
            "utf-8",
            'U',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-emacs-dos",
            "utf-8",
            'U',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-emacs-mac",
            "utf-8",
            'U',
            EolType::Mac,
        ));
        {
            let mut info = CodingSystemInfo::new("no-conversion", "raw-text", '=', EolType::Unix);
            info.for_unibyte = true;
            mgr.register(info);
        }
        for (name, eol) in [
            ("utf-8-auto", EolType::Undecided),
            ("utf-8-auto-unix", EolType::Unix),
            ("utf-8-auto-dos", EolType::Dos),
            ("utf-8-auto-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "utf-8", 'U', eol);
            info.int_properties
                .insert(UTF_BOM_KEY_FIRST, Value::symbol("utf-8-with-signature"));
            info.int_properties
                .insert(UTF_BOM_KEY_SECOND, Value::symbol("utf-8"));
            mgr.register(info);
        }
        let mut utf16 = CodingSystemInfo::new("utf-16", "utf-16", 'U', EolType::Undecided);
        utf16
            .int_properties
            .insert(UTF_BOM_KEY_FIRST, Value::symbol("utf-16le-with-signature"));
        utf16
            .int_properties
            .insert(UTF_BOM_KEY_SECOND, Value::symbol("utf-16be-with-signature"));
        mgr.register(utf16);
        mgr.register(CodingSystemInfo::new(
            "utf-16be",
            "utf-16",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-16le",
            "utf-16",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-16be-with-signature",
            "utf-16",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-16le-with-signature",
            "utf-16",
            'U',
            EolType::Undecided,
        ));
        for (name, eol) in [
            ("prefer-utf-8", EolType::Undecided),
            ("prefer-utf-8-unix", EolType::Unix),
            ("prefer-utf-8-dos", EolType::Dos),
            ("prefer-utf-8-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "undecided", '-', eol);
            info.int_properties
                .insert(UNDECIDED_KEY_PREFER_UTF8, Value::T);
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-iso-8bit", EolType::Undecided),
            ("chinese-iso-8bit-unix", EolType::Unix),
            ("chinese-iso-8bit-dos", EolType::Dos),
            ("chinese-iso-8bit-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "iso-2022", 'c', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![intern("ascii"), intern("chinese-gb2312")];
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-big5", EolType::Undecided),
            ("chinese-big5-unix", EolType::Unix),
            ("chinese-big5-dos", EolType::Dos),
            ("chinese-big5-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "big5", 'B', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![intern("ascii"), intern("big5")];
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-big5-hkscs", EolType::Undecided),
            ("chinese-big5-hkscs-unix", EolType::Unix),
            ("chinese-big5-hkscs-dos", EolType::Dos),
            ("chinese-big5-hkscs-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "charset", 'B', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![intern("ascii"), intern("big5-hkscs")];
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-gbk", EolType::Undecided),
            ("chinese-gbk-unix", EolType::Unix),
            ("chinese-gbk-dos", EolType::Dos),
            ("chinese-gbk-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "charset", 'c', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![intern("ascii"), intern("chinese-gbk")];
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-gb18030", EolType::Undecided),
            ("chinese-gb18030-unix", EolType::Unix),
            ("chinese-gb18030-dos", EolType::Dos),
            ("chinese-gb18030-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "charset", 'c', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![
                intern("ascii"),
                intern("gb18030-2-byte"),
                intern("gb18030-4-byte-bmp"),
                intern("gb18030-4-byte-smp"),
                intern("gb18030-4-byte-ext-1"),
                intern("gb18030-4-byte-ext-2"),
            ];
            mgr.register(info);
        }

        // Common aliases
        mgr.add_alias("mule-utf-8", "utf-8");
        mgr.add_alias("cp65001", "utf-8");
        mgr.add_alias("iso-8859-1", "iso-latin-1");
        mgr.add_alias("latin-1", "iso-latin-1");
        mgr.add_alias("iso-8859-9", "iso-latin-5");
        mgr.add_alias("latin-5", "iso-latin-5");
        mgr.add_alias("iso-8859-15", "iso-latin-9");
        mgr.add_alias("latin-9", "iso-latin-9");
        mgr.add_alias("latin-0", "iso-latin-9");
        mgr.add_alias("iso-safe", "us-ascii");
        mgr.add_alias("ascii", "us-ascii");
        mgr.add_alias("cn-gb-2312", "chinese-iso-8bit");
        mgr.add_alias("euc-china", "chinese-iso-8bit");
        mgr.add_alias("euc-cn", "chinese-iso-8bit");
        mgr.add_alias("cn-gb", "chinese-iso-8bit");
        mgr.add_alias("gb2312", "chinese-iso-8bit");
        mgr.add_alias("big5", "chinese-big5");
        mgr.add_alias("cn-big5", "chinese-big5");
        mgr.add_alias("cp950", "chinese-big5");
        mgr.add_alias("big5-hkscs", "chinese-big5-hkscs");
        mgr.add_alias("cn-big5-hkscs", "chinese-big5-hkscs");
        mgr.add_alias("gbk", "chinese-gbk");
        mgr.add_alias("cp936", "chinese-gbk");
        mgr.add_alias("windows-936", "chinese-gbk");
        mgr.add_alias("gb18030", "chinese-gb18030");
        mgr.add_alias("binary", "no-conversion");
        mgr.add_alias("emacs-internal", "utf-8-emacs-unix");
        mgr.add_alias("utf-16-le", "utf-16le-with-signature");
        mgr.add_alias("utf-16-be", "utf-16be-with-signature");

        // Default detection priority list.  GNU keeps one entry per coding
        // *category* (coding.c `coding_priorities`/`coding_categories`).  We
        // seed it with the post-startup order GNU reaches after
        // `reset-language-environment` runs `set-coding-system-priority`
        // (utf-8, iso-2022-7bit, iso-latin-1, ... first), so this matches the
        // booted runtime's `coding-system-priority-list`.  `coding-category-ccl`
        // has no bound coding system and is omitted (GNU skips id<0 entries),
        // giving 20 entries like GNU.  `set-coding-system-priority` reorders
        // these by category and is idempotent on this order.
        mgr.priority = vec![
            intern("utf-8"),                   // coding-category-utf-8
            intern("iso-2022-7bit"),           // coding-category-iso-7
            intern("iso-latin-1"),             // coding-category-charset
            intern("iso-2022-7bit-lock"),      // coding-category-iso-7-else
            intern("iso-2022-8bit-ss2"),       // coding-category-iso-8-else
            intern("emacs-mule"),              // coding-category-emacs-mule
            intern("raw-text"),                // coding-category-raw-text
            intern("iso-2022-jp"),             // coding-category-iso-7-tight
            intern("in-is13194-devanagari"),   // coding-category-iso-8-1
            intern("chinese-iso-8bit"),        // coding-category-iso-8-2
            intern("utf-8-auto"),              // coding-category-utf-8-auto
            intern("utf-8-with-signature"),    // coding-category-utf-8-sig
            intern("utf-16"),                  // coding-category-utf-16-auto
            intern("utf-16be-with-signature"), // coding-category-utf-16-be
            intern("utf-16le-with-signature"), // coding-category-utf-16-le
            intern("utf-16be"),                // coding-category-utf-16-be-nosig
            intern("utf-16le"),                // coding-category-utf-16-le-nosig
            intern("japanese-shift-jis"),      // coding-category-sjis
            intern("chinese-big5"),            // coding-category-big5
            intern("undecided"),               // coding-category-undecided
        ];

        mgr
    }

    /// Register a coding system.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn register(&mut self, info: CodingSystemInfo) {
        self.invalidate_lookup_cache();
        let name = info.name;
        let is_new = !self.systems.contains_key(&name);
        self.systems.insert(name, info);
        if is_new {
            self.definition_order.push(name);
        }
        self.alias_order.entry(name).or_insert_with(|| vec![name]);
    }

    /// Resolve a name through the alias table to a canonical name.
    /// Returns either the input name (if it's a direct system) or the
    /// canonical name from the alias table.
    pub fn resolve(&self, name: &str) -> Option<SymId> {
        let name = lookup_interned(name)?;
        if self.systems.contains_key(&name) {
            Some(name)
        } else {
            self.aliases
                .get(&name)
                .copied()
                .filter(|canonical| self.systems.contains_key(canonical))
        }
    }

    /// Look up a coding system by name (resolving aliases).
    pub fn get(&self, name: &str) -> Option<&CodingSystemInfo> {
        let canonical = self.resolve(name)?;
        self.systems.get(&canonical)
    }

    /// Drop define-time snapshots of preloaded full-support ISO-2022 systems.
    ///
    /// GNU's dumped `iso-2022-7bit` refreshes `Viso_2022_charset_list` on
    /// first use (`coding.c:2868-2874`) because the dumped list is not `eq`
    /// to the live one. These systems are defined from Lisp during loadup, so
    /// a snapshot taken then would reject a charset defined before the first
    /// decode. Removing the key restores live membership when `:charset-list`
    /// is the symbol `iso-2022`. An explicit list keeps its snapshot. A
    /// system defined after this call freezes at define time.
    pub fn release_preloaded_iso2022_safe_sets(&mut self) {
        self.invalidate_lookup_cache();
        for info in self.systems.values_mut() {
            if coding_is_iso2022_full_support(info) {
                info.int_properties.remove(&ISO2022_KEY_SAFE_CHARSETS);
                crate::emacs_core::charset::iso2022_forget_full_support(info.name);
            }
        }
    }

    /// Look up a coding system mutably by name (resolving aliases).
    pub fn get_mut(&mut self, name: &str) -> Option<&mut CodingSystemInfo> {
        // The caller may change anything the accessors memoize.
        self.invalidate_lookup_cache();
        let canonical = self.resolve(name)?;
        self.systems.get_mut(&canonical)
    }

    /// Return the default encoding character (`CODING_ATTR_DEFAULT_CHAR`,
    /// `src/coding.c:5702`) configured on `name`'s shared coding-system bucket.
    pub(crate) fn effective_default_char(&self, name: &str) -> Option<u32> {
        let resolved = resolve_runtime_name(self, name)?;
        let bucket = runtime_bucket_name(self, &resolved)?;
        let info = self.get(&bucket)?;
        if let Some(val) = info.properties.get(&intern(":default-char"))
            && let Some(code) = val.as_int()
            && (0..=0x3F_FFFF).contains(&code)
        {
            return Some(code as u32);
        }
        info.default_char.map(|c| c as u32)
    }

    /// Check if a name is a known coding system (or alias).
    pub fn is_known(&self, name: &str) -> bool {
        self.resolve(name).is_some()
    }

    /// Check if a name is a known coding system, alias, or derived EOL variant.
    pub fn is_known_or_derived(&self, name: &str) -> bool {
        is_known_or_derived_coding_system(self, name)
    }

    /// Whether the named coding system is ASCII-compatible (GNU
    /// `CODING_ATTR_ASCII_COMPAT`).  EOL variants share their base's value.
    /// Unknown coding systems are treated as ASCII-compatible (the byte-faithful
    /// default), matching how `call-process` only downgrades to `raw-text` when
    /// it can prove the coding is not ASCII-compatible.
    pub fn is_ascii_compatible(&self, name: &str, mode: SymbolMode) -> bool {
        let resolved = self
            .canonical_runtime_name(name)
            .unwrap_or_else(|| name.to_string());
        match runtime_bucket_name(self, &resolved).and_then(|bucket| self.get(&bucket)) {
            Some(info) => compute_coding_ascii_compat(info, mode),
            None => true,
        }
    }

    /// Return the canonical runtime name for a coding system or alias.
    pub(crate) fn canonical_runtime_name(&self, name: &str) -> Option<String> {
        canonical_runtime_name(self, name)
    }

    #[doc(hidden)]
    pub fn contains_runtime_symbol(&self, symbol: SymId) -> bool {
        self.systems.iter().any(|(name, info)| {
            *name == symbol
                || info.name == symbol
                || info.coding_type == symbol
                || info.charset_list.contains(&symbol)
                || info.post_read_conversion == Some(symbol)
                || info.pre_write_conversion == Some(symbol)
                || info.properties.contains_key(&symbol)
                || info
                    .int_properties
                    .values()
                    .any(|value| matches!(value.kind(), ValueKind::Symbol(id) if id == symbol))
                || info
                    .properties
                    .values()
                    .any(|value| matches!(value.kind(), ValueKind::Symbol(id) if id == symbol))
        }) || self
            .aliases
            .iter()
            .any(|(alias, target)| *alias == symbol || *target == symbol)
            || self
                .alias_order
                .iter()
                .any(|(base, aliases)| *base == symbol || aliases.contains(&symbol))
            || self.priority.contains(&symbol)
            || self.keyboard_coding == symbol
            || self.terminal_coding == symbol
    }

    /// Return the canonical coding system with EOL detected from file bytes.
    pub(crate) fn canonical_name_for_detected_eol(
        &self,
        name: &str,
        eol_suffix: &str,
    ) -> Option<String> {
        let normalized = normalize_coding_name_for_lookup(name);
        if EolType::from_suffix(normalized).is_some() {
            return resolve_runtime_name(self, normalized);
        }

        // A coding system whose eol_type is already a concrete value (e.g. the
        // bare `unix`/`dos`/`mac` EOL codings, or `coding-system-for-read 'unix`)
        // must NOT have its EOL overridden by detection: GNU only rewrites the
        // EOL when eol_type is a vector (undecided). Otherwise reading a CRLF
        // file with an explicit `unix` coding would wrongly strip the CR.
        if let Some(info) = self.get(normalized)
            && info.eol_type.specified_index().is_some()
        {
            return canonical_runtime_name(self, normalized);
        }

        let eol = match eol_suffix {
            "-unix" => 0,
            "-dos" => 1,
            "-mac" => 2,
            _ => return canonical_runtime_name(self, normalized),
        };
        let canonical_base = self.resolve(normalized)?;
        derive_coding_for_eol(resolve_sym(canonical_base), eol)
            .or_else(|| canonical_runtime_name(self, normalized))
    }

    /// Add an alias mapping.
    pub fn add_alias(&mut self, alias: &str, target: &str) {
        self.invalidate_lookup_cache();
        let alias_id = intern(alias);
        let target_id = self.resolve(target).unwrap_or_else(|| intern(target));
        self.aliases.insert(alias_id, target_id);
        let aliases = self
            .alias_order
            .entry(target_id)
            .or_insert_with(|| vec![target_id]);
        if !aliases.contains(&alias_id) {
            aliases.push(alias_id);
        }
    }

    /// Get all aliases that point to a given canonical name.
    pub(crate) fn aliases_for(&self, canonical: SymId) -> Vec<SymId> {
        self.alias_order
            .get(&canonical)
            .cloned()
            .unwrap_or_else(|| vec![canonical])
    }

    /// List all registered coding system names (canonical only).
    pub(crate) fn list_all(&self) -> Vec<SymId> {
        let mut names: Vec<SymId> = self.systems.keys().copied().collect();
        names.sort_by(|left, right| resolve_sym(*left).cmp(resolve_sym(*right)));
        names
    }

    /// Every coding-system name GNU interns at startup: the registered
    /// canonical names, their aliases, and the generated EOL subsidiaries
    /// (all of which live in `systems`). GNU `coding.c` creates each through
    /// `intern_c_string`, so each is an obarray member; the eval boot path
    /// uses this list to give the names the same membership here.
    #[doc(hidden)]
    pub fn lisp_visible_names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = self
            .systems
            .keys()
            .chain(self.aliases.keys())
            .map(|id| resolve_sym(*id))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    #[doc(hidden)]
    pub fn keyboard_coding_sym(&self) -> SymId {
        self.keyboard_coding
    }

    /// GNU's `CODING_FOR_UNIBYTE` predicate (`src/coding.c:8137`), resolving
    /// aliases and EOL subsidiaries to their shared base entry.
    pub(crate) fn is_for_unibyte(&self, coding: &str) -> bool {
        let Some(resolved) = resolve_runtime_name(self, coding) else {
            return false;
        };
        if let Some(info) = self.get(&resolved)
            && info.for_unibyte
        {
            return true;
        }
        runtime_bucket_name(self, &resolved)
            .and_then(|bucket| self.get(&bucket))
            .is_some_and(|info| info.for_unibyte)
    }

    /// GNU's `CODING_FOR_UNIBYTE` decision for a conversion destination.
    /// Keep this lookup on the registry so aliases and Lisp-defined coding
    /// systems cannot be reclassified by string matching at call sites.
    pub(crate) fn conversion_buffer_encoding(
        &self,
        coding_system: SymId,
    ) -> crate::code_conversion_workspace::ConversionBufferEncoding {
        if self.is_for_unibyte(resolve_sym(coding_system)) {
            crate::code_conversion_workspace::ConversionBufferEncoding::Unibyte
        } else {
            crate::code_conversion_workspace::ConversionBufferEncoding::Multibyte
        }
    }
    #[doc(hidden)]
    pub fn terminal_coding_sym(&self) -> SymId {
        self.terminal_coding
    }

    /// Return the mnemonic GNU stores in `CODING_ATTR_MNEMONIC` for a coding
    /// system, including derived EOL variants and aliases.
    ///
    /// Redisplay must ask the registry instead of inferring this from a coding
    /// system's name.  In particular, `prefer-utf-8` has coding type
    /// `undecided` and deliberately declares `-`, even though its name contains
    /// `utf-8`.
    #[doc(hidden)]
    pub fn mode_line_mnemonic(&self, coding_system: SymId) -> Option<char> {
        // GNU's mode line renders a nil coding system as undecided: xdisp.c
        // `decode_mode_spec_coding` emits `-` for any spec that is not a
        // vector, and nil is the furthest from a vector.  "nil" must not
        // reach the registry lookup, which normalizes it to
        // no-conversion for coding operations and would render `=`.
        if resolve_sym(coding_system) == "nil" {
            return None;
        }
        let resolved_name = resolve_runtime_name(self, resolve_sym(coding_system))?;
        let bucket = runtime_bucket_name(self, &resolved_name)?;
        let info = self.get(&bucket)?;
        let mnemonic = default_mnemonic_for_base(strip_eol_suffix(&resolved_name))
            .unwrap_or(info.mnemonic as i64);
        u32::try_from(mnemonic).ok().and_then(char::from_u32)
    }

    #[doc(hidden)]
    pub fn dump_keyboard_coding_sym(&self) -> SymId {
        self.keyboard_coding
    }

    /// Return GNU's `CODING_ATTR_ENCODE_TBL` / `CODING_ATTR_DECODE_TBL` for a
    /// coding system (resolving aliases and EOL subsidiaries to their shared
    /// attribute bucket).
    pub(crate) fn translation_table_attr(&self, coding_name: &str, encode: bool) -> Value {
        let Some(resolved) = resolve_runtime_name(self, coding_name) else {
            return Value::NIL;
        };
        let Some(info) = runtime_bucket_name(self, &resolved)
            .and_then(|bucket| self.get(&bucket))
            .or_else(|| self.get(&resolved))
            .or_else(|| self.get(strip_eol_suffix(&resolved)))
        else {
            return Value::NIL;
        };
        let int_key = if encode {
            ENCODE_TRANSLATION_TABLE_KEY
        } else {
            DECODE_TRANSLATION_TABLE_KEY
        };
        if let Some(&val) = info.int_properties.get(&int_key) {
            return val;
        }
        let prop_key = intern(if encode {
            ":encode-translation-table"
        } else {
            ":decode-translation-table"
        });
        info.properties
            .get(&prop_key)
            .copied()
            .unwrap_or(Value::NIL)
    }

    /// Return the `:coding-type` symbol name for a coding system (resolving
    /// aliases and EOL subsidiaries).
    pub(crate) fn coding_type_name(&self, coding_name: &str) -> Option<&'static str> {
        let resolved = resolve_runtime_name(self, coding_name)?;
        let info = runtime_bucket_name(self, &resolved)
            .and_then(|bucket| self.get(&bucket))
            .or_else(|| self.get(&resolved))
            .or_else(|| self.get(strip_eol_suffix(&resolved)))?;
        Some(resolve_sym(info.coding_type))
    }

    /// Return `(little_endian, has_declared_bom, detect_bom)` for a custom
    /// `:coding-type 'utf-16` coding system (`src/coding.c:11224-11241`).
    pub(crate) fn utf16_spec(
        &self,
        coding_name: &str,
        mode: SymbolMode,
    ) -> Option<(bool, bool, bool)> {
        let resolved = resolve_runtime_name(self, coding_name)?;
        let info = runtime_bucket_name(self, &resolved)
            .and_then(|bucket| self.get(&bucket))
            .or_else(|| self.get(&resolved))
            .or_else(|| self.get(strip_eol_suffix(&resolved)))?;
        if resolve_sym(info.coding_type) != "utf-16" {
            return None;
        }
        let endian_val = info
            .int_properties
            .get(&UTF16_ENDIAN_KEY)
            .copied()
            .or_else(|| definition_property(info, intern(":endian")))
            .or_else(|| info.properties.get(&intern(":endian")).copied())
            .unwrap_or(Value::NIL);
        let little = endian_val.as_symbol_name(mode) == Some("little");
        let bom_val = info
            .int_properties
            .get(&UTF_BOM_KEY_FIRST)
            .copied()
            .or_else(|| definition_property(info, intern(":bom")))
            .or_else(|| info.properties.get(&intern(":bom")).copied())
            .unwrap_or(Value::NIL);
        let detect_bom = bom_val.is_cons();
        let has_bom = !bom_val.is_nil() && !detect_bom;
        Some((little, has_bom, detect_bom))
    }
    #[doc(hidden)]
    pub fn dump_terminal_coding_sym(&self) -> SymId {
        self.terminal_coding
    }
    /// Return registered coding systems in deterministic registration order
    /// (`definition_order`), followed by any keys inserted directly into
    /// `systems` ordered by `SymId::to_raw()`.
    #[doc(hidden)]
    pub fn dump_ordered_systems(&self) -> Vec<(SymId, &CodingSystemInfo)> {
        let mut out = Vec::with_capacity(self.systems.len());
        let mut seen = FxHashSet::default();
        for &id in &self.definition_order {
            if let Some(info) = self.systems.get(&id)
                && seen.insert(id)
            {
                out.push((id, info));
            }
        }
        if out.len() < self.systems.len() {
            let mut extras: Vec<(SymId, &CodingSystemInfo)> = self
                .systems
                .iter()
                .filter(|(id, _)| !seen.contains(*id))
                .map(|(id, info)| (*id, info))
                .collect();
            extras.sort_by_key(|(id, _)| id.to_raw());
            out.extend(extras);
        }
        out
    }

    /// Registration order of canonical coding-system names (oldest-first).
    #[doc(hidden)]
    pub fn dump_definition_order(&self) -> &[SymId] {
        &self.definition_order
    }

    /// Resolve the active `Vsjis_coding_system` `(ascii_compatible, charset_list)`
    /// for `decode-sjis-char` / `encode-sjis-char` (`src/coding.c:10546-10606`).
    pub(crate) fn sjis_coding_system_spec(&self, mode: SymbolMode) -> Option<(bool, Vec<SymId>)> {
        let name = resolve_sym(self.sjis_coding?);
        let charsets = coding_system_charset_list_syms(self, name, mode)?;
        let ascii_compat = self.is_ascii_compatible(name, mode);
        Some((ascii_compat, charsets))
    }

    /// Resolve the active `Vbig5_coding_system` `(ascii_compatible, charset_list)`
    /// for `decode-big5-char` / `encode-big5-char` (`src/coding.c:10627-10677`).
    pub(crate) fn big5_coding_system_spec(&self, mode: SymbolMode) -> Option<(bool, Vec<SymId>)> {
        let name = resolve_sym(self.big5_coding?);
        let charsets = coding_system_charset_list_syms(self, name, mode)?;
        let ascii_compat = self.is_ascii_compatible(name, mode);
        Some((ascii_compat, charsets))
    }

    #[doc(hidden)]
    pub fn from_dump(
        systems: impl IntoIterator<Item = (SymId, CodingSystemInfo)>,
        aliases: impl IntoIterator<Item = (SymId, SymId)>,
        alias_order: impl IntoIterator<Item = (SymId, Vec<SymId>)>,
        priority: Vec<SymId>,
        keyboard_coding: SymId,
        terminal_coding: SymId,
    ) -> Self {
        let mut system_map = FxHashMap::default();
        let mut definition_order = Vec::new();
        for (id, info) in systems {
            if !system_map.contains_key(&id) {
                definition_order.push(id);
            }
            system_map.insert(id, info);
        }
        // `systems` arrives as an unordered map, so pdump reload cannot recover
        // GNU's "last defined" order. The preference list names the standard
        // loadup answers (`japanese-shift-jis-2004`, `chinese-big5`), and the
        // alphabetical fallback is a stable deterministic guess that can differ
        // from GNU for a custom dump defining another system of the same type.
        let find_active = |preferred: &[&str], coding_type: &str| -> Option<SymId> {
            for &name in preferred {
                if let Some(id) = lookup_interned(name)
                    && let Some(info) = system_map.get(&id)
                    && resolve_sym(info.coding_type) == coding_type
                {
                    return Some(id);
                }
            }
            let mut matches: Vec<SymId> = system_map
                .iter()
                .filter(|(_, info)| {
                    resolve_sym(info.coding_type) == coding_type
                        && EolType::from_suffix(resolve_sym(info.name)).is_none()
                })
                .map(|(id, _)| *id)
                .collect();
            matches.sort_by(|left, right| resolve_sym(*left).cmp(resolve_sym(*right)));
            matches.into_iter().next()
        };
        let sjis_coding = find_active(
            &["japanese-shift-jis-2004", "japanese-shift-jis"],
            "shift-jis",
        );
        let big5_coding = find_active(&["chinese-big5"], "big5");
        Self {
            systems: system_map,
            definition_order,
            aliases: aliases.into_iter().collect(),
            alias_order: alias_order.into_iter().collect(),
            priority,
            keyboard_coding,
            terminal_coding,
            sjis_coding,
            big5_coding,
            lookup_cache: Default::default(),
        }
    }

    /// Drop every memoized accessor answer: the registry -- or the charset
    /// registry two of the answers are computed from -- is about to change.
    #[doc(hidden)]
    pub fn invalidate_lookup_cache(&self) {
        let mut cache = self.lookup_cache.borrow_mut();
        cache.plist.clear();
        cache.base.clear();
        cache.eol_type.clear();
        cache.coding_type.clear();
    }

    /// Collect GC roots from coding system properties.
    pub fn trace_roots(&self, roots: &mut Vec<Value>) {
        for info in self.systems.values() {
            for value in info.properties.values() {
                roots.push(*value);
            }
            for value in info.int_properties.values() {
                roots.push(*value);
            }
        }
        // The memoized plists are consed lists; the other answers are
        // symbols and fixnums, rooted for uniformity.
        let cache = self.lookup_cache.borrow();
        for value in cache
            .plist
            .values()
            .chain(cache.base.values())
            .chain(cache.eol_type.values())
            .chain(cache.coding_type.values())
        {
            roots.push(*value);
        }
    }
}

fn cons_coding_system_variable<S: TextVariableStore>(vars: &mut S, name: SymId) {
    let var = intern("coding-system-list");
    let current = vars.view().value_or_nil(var);
    vars.store(var, Value::cons(Value::from_sym_id(name), current));
}

fn coding_system_alist_has_name(mut alist: Value, name: &str) -> bool {
    while alist.is_cons() {
        let entry = alist.cons_car();
        if entry.is_cons()
            && let Some(entry_name) = entry.cons_car().as_lisp_string()
            && entry_name.as_bytes() == name.as_bytes()
        {
            return true;
        }
        alist = alist.cons_cdr();
    }
    false
}

fn cons_coding_system_alist<S: TextVariableStore>(vars: &mut S, name: SymId) {
    let var = intern("coding-system-alist");
    let current = vars.view().value_or_nil(var);
    let name_str = resolve_sym(name);
    if coding_system_alist_has_name(current, name_str) {
        return;
    }
    let entry = Value::cons(Value::string(name_str), Value::NIL);
    vars.store(var, Value::cons(entry, current));
}

fn record_coding_system_name<S: TextVariableStore>(vars: &mut S, name: SymId) {
    // GNU interns every name it publishes on `coding-system-list` and
    // `coding-system-alist`: `make_subsidiaries` creates the
    // `-unix`/`-dos`/`-mac` systems with `intern` (src/coding.c:10968-10984),
    // and base/alias names arrive as Lisp symbols. The port used to create
    // the subsidiary ids in the name registry only, so 321 of the 642
    // variable entries were not obarray members. Mark membership here, at
    // the one point both define paths publish a name. Non-canonical ids
    // (`make-symbol` inputs) stay uninterned, as in GNU.
    vars.obarray().ensure_interned_global_id(name);
    cons_coding_system_variable(vars, name);
    cons_coding_system_alist(vars, name);
}

/// Resolve a runtime coding-system spelling to its canonical symbol value.
///
/// Coding-system names reach Lisp only through `record_coding_system_name`,
/// which publishes membership (GNU interns the `make_subsidiaries` names,
/// src/coding.c:10968-10984). The query paths below re-resolve those same
/// canonical ids; they never introduce a fresh Lisp-visible name.
fn coding_name_value(name: &str) -> Value {
    Value::from_sym_id(intern(name))
}

/// Mirror GNU `define-coding-system-internal`'s updates to
/// `Vcoding_system_list` and `Vcoding_system_alist` in `src/coding.c`.
/// When EOL is unspecified, GNU records the three subsidiary systems first
/// and then the base coding system, all by consing onto the front.
#[doc(hidden)]
pub fn record_lisp_define_coding_system_internal<S: TextVariableStore>(
    vars: &mut S,
    args: &[Value],
    mode: SymbolMode,
) {
    if args.len() < 13 {
        return;
    }
    let Some(name_id) = args[0].as_symbol_id(mode) else {
        return;
    };
    let name = resolve_sym(name_id);
    let eol_unspecified = args[12].is_nil();
    if eol_unspecified && EolType::from_suffix(name).is_none() {
        for suffix in ["-unix", "-dos", "-mac"] {
            record_coding_system_name(vars, intern(&format!("{name}{suffix}")));
        }
    }
    record_coding_system_name(vars, name_id);
}

/// Mirror GNU `define-coding-system-alias`: append alias metadata in the
/// runtime registry, then cons the alias onto the Lisp-visible list and alist.
#[doc(hidden)]
pub fn record_lisp_define_coding_system_alias<S: TextVariableStore>(
    vars: &mut S,
    args: &[Value],
    mode: SymbolMode,
) {
    if args.len() != 2 {
        return;
    }
    let Some(alias_id) = args[0].as_symbol_id(mode) else {
        return;
    };
    record_coding_system_name(vars, alias_id);
}

/// Record every name GNU's `define-coding-system-alias` publishes: the
/// alias's EOL subsidiaries first, then the alias (the order the registry
/// function returns). `record_coding_system_name` conses each onto
/// `coding-system-list`/`coding-system-alist` and publishes obarray
/// membership.
#[doc(hidden)]
pub fn record_lisp_define_coding_system_alias_with_subsidiaries<S: TextVariableStore>(
    vars: &mut S,
    names: &[SymId],
) {
    for name in names {
        record_coding_system_name(vars, *name);
    }
}

impl neovm_value::gc_trace::GcTrace for CodingSystemManager {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        CodingSystemManager::trace_roots(self, roots);
    }
}

fn property_lookup(info: &CodingSystemInfo, prop: SymId) -> Option<Value> {
    if let Some(value) = info.properties.get(&prop) {
        return Some(*value);
    }
    let prop_name = resolve_sym(prop);
    if !prop_name.starts_with(':') {
        let colon_key = intern(&format!(":{prop_name}"));
        return info.properties.get(&colon_key).copied();
    }
    None
}

/// GNU's definition-time nil/t/other NUL attributes mean never/always/inherit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NullByteInhibition {
    Never,
    Inherit,
    Always,
}

impl NullByteInhibition {
    fn from_definition(flag: Value) -> Self {
        if flag.is_nil() {
            Self::Never
        } else if flag.is_t() {
            Self::Always
        } else {
            Self::Inherit
        }
    }

    /// Preserve GNU's encoded attribute in the existing serialized map.
    fn into_stored(self) -> Value {
        Value::fixnum(match self {
            Self::Never => -1,
            Self::Inherit => 0,
            Self::Always => 1,
        })
    }

    /// Missing or invalid persisted attributes retain the built-in default.
    fn from_stored(value: Option<&Value>) -> Self {
        match value.and_then(|value| value.as_fixnum()) {
            Some(-1) => Self::Never,
            Some(1) => Self::Always,
            Some(0) => Self::Inherit,
            Some(_) | None => Self::Inherit,
        }
    }

    fn resolve(self, global: bool) -> bool {
        match self {
            Self::Never => false,
            Self::Inherit => global,
            Self::Always => true,
        }
    }
}

/// Resolve aliases and derived EOL names before applying the compiled policy
/// to the current dynamic global flag.
pub(crate) fn undecided_null_byte_inhibition(
    mgr: &CodingSystemManager,
    coding: &str,
    global: bool,
) -> Option<bool> {
    let resolved = resolve_runtime_name(mgr, coding)?;
    let info = mgr.get(&resolved)?;
    if resolve_sym(info.coding_type) != "undecided" {
        return None;
    }
    let attrs = if info
        .int_properties
        .contains_key(&UNDECIDED_KEY_INHIBIT_NULL)
        || info.int_properties.contains_key(&PLIST_VERBATIM_KEY)
    {
        info
    } else {
        mgr.get(strip_eol_suffix(&resolved)).unwrap_or(info)
    };
    let policy = match attrs.int_properties.get(&UNDECIDED_KEY_INHIBIT_NULL) {
        Some(stored) => NullByteInhibition::from_stored(Some(stored)),
        None if attrs.int_properties.contains_key(&PLIST_VERBATIM_KEY) => {
            // Older dumps retain the definition plist without the compiled
            // slot. An omitted definition flag is nil (mule.el:962-964),
            // whereas bootstrap entries with no definition inherit globally.
            // Positioned metadata cannot be reconstructed fully: old dumps
            // did not retain the definition-time symbol mode for wrapped keys.
            let flag = definition_property(attrs, intern(":inhibit-null-byte-detection"))
                .unwrap_or(Value::NIL);
            NullByteInhibition::from_definition(flag)
        }
        None => NullByteInhibition::Inherit,
    };
    Some(policy.resolve(global))
}

fn plist_push_key(plist: &mut Vec<Value>, key: SymId, value: Value) {
    plist.push(Value::from_sym_id(key));
    plist.push(value);
}

/// Fold the properties set via `coding-system-put` onto a freshly reconstructed
/// `coding-system-plist`.
///
/// GNU keeps one mutable plist on the shared coding spec; `coding-system-put`
/// does `plist_put` on it (src/coding.c `Fcoding_system_put`), so an
/// overwrite of an already-present property (e.g. `:mime-charset`) replaces it
/// in place while a brand-new property is appended at the tail.  neomacs
/// reconstructs the computed part of the plist, then applies each stored
/// override with the same `plist_put` semantics to match GNU's ordering for
/// both built-in (`define-coding-system-internal`) and reconstructed systems.
fn apply_put_overrides(
    info: &CodingSystemInfo,
    mut reconstructed: Vec<Value>,
    mode: SymbolMode,
) -> Value {
    let Some(overrides) = info.int_properties.get(&PUT_OVERRIDES_KEY) else {
        return Value::list(reconstructed);
    };
    let Some(pairs) = neovm_value::value::list_to_vec(overrides) else {
        return Value::list(reconstructed);
    };
    if pairs.is_empty() {
        return Value::list(reconstructed);
    }
    let mut plist = Value::list(std::mem::take(&mut reconstructed));
    let mut i = 0;
    while i + 1 < pairs.len() {
        if let Ok((next, _)) = neovm_value::plist::plist_put_swp(
            plist,
            pairs[i],
            pairs[i + 1],
            matches!(mode, SymbolMode::Positioned),
        ) {
            plist = next;
        }
        i += 2;
    }
    plist
}

fn first_emacs_char_code(value: Value) -> Option<i64> {
    match value.kind() {
        ValueKind::Fixnum(c) => Some(c),
        ValueKind::String => {
            let string = value.as_lisp_string()?;
            if string.is_empty() {
                return Some(0);
            }
            let (ch, _) = if string.is_multibyte() {
                let (c, n) = neovm_value::emacs_char::string_char(string.as_bytes());
                (c.code(), n)
            } else {
                (string.as_bytes()[0] as u32, 1)
            };
            Some(ch as i64)
        }
        _ => None,
    }
}

impl Default for CodingSystemManager {
    fn default() -> Self {
        Self::new()
    }
}

// ===========================================================================
// Pure builtins
// ===========================================================================

/// `(coding-system-list &optional BASE-ONLY)` -- return a list of all coding systems.
/// If BASE-ONLY is non-nil, only return base systems (no -unix/-dos/-mac variants).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_coding_system_list(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
) -> EvalResult {
    expect_max_args("coding-system-list", &args, 1)?;
    let base_only = args.first().is_some_and(|v| v.is_truthy());
    let names = mgr.list_all();
    let filtered: Vec<Value> = names
        .into_iter()
        .filter(|id| {
            let n = resolve_sym(*id);
            if base_only {
                !n.ends_with("-unix") && !n.ends_with("-dos") && !n.ends_with("-mac")
            } else {
                true
            }
        })
        .map(Value::symbol)
        .collect();
    Ok(Value::list(filtered))
}

/// `(coding-system-aliases CODING-SYSTEM)` -- return a list of aliases for a
/// coding system (including the name itself as the first element).
#[doc(hidden)]
pub fn builtin_coding_system_aliases(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-aliases", &args, 1)?;
    if args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        ));
    }
    let raw_name = coding_symbol_name(&args[0], mode)?;
    let resolved_name = resolve_runtime_name(mgr, &raw_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let base = strip_eol_suffix(&resolved_name);

    if matches!(base, "binary" | "no-conversion") {
        return Ok(Value::list(vec![
            Value::symbol("no-conversion"),
            Value::symbol("binary"),
        ]));
    }

    let suffix = EolType::from_suffix(&resolved_name)
        .map(|eol| eol.suffix())
        .unwrap_or("");
    let canonical = runtime_bucket_name(mgr, &resolved_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let display = display_base_name(strip_eol_suffix(&resolved_name)).to_string();
    let canonical_id = mgr
        .resolve(&canonical)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let aliases = mgr.aliases_for(canonical_id);
    let mut names = vec![format!("{display}{suffix}")];
    for alias in aliases {
        let alias = resolve_sym(alias);
        if alias != display {
            names.push(format!("{alias}{suffix}"));
        }
    }
    if canonical != display
        && !names
            .iter()
            .any(|name| name == &format!("{canonical}{suffix}"))
    {
        names.push(format!("{canonical}{suffix}"));
    }
    Ok(Value::list(
        names
            .into_iter()
            .map(|name| coding_name_value(&name))
            .collect(),
    ))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// `(coding-system-get CODING-SYSTEM PROP)` -- get a property of a coding system.
/// Recognized built-in properties: :name, :type, :mnemonic, :eol-type.
/// Other properties are looked up from the per-system property list.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_coding_system_get(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-get", &args, 2)?;
    let coding_name = coding_symbol_name(&args[0], mode)?;
    let resolved_name = resolve_runtime_name(mgr, &coding_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let bucket = runtime_bucket_name(mgr, &resolved_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let info = mgr
        .get(&bucket)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;

    if let Some(prop_id) = args[1].as_symbol_id(mode) {
        let prop_name = resolve_sym(prop_id);
        if let Some(value) = property_lookup(info, prop_id) {
            return Ok(value);
        }
        return match prop_name {
            ":name" | "name" => Ok(coding_name_value(&display_base_name(strip_eol_suffix(
                &resolved_name,
            )))),
            ":coding-type" | "coding-type" => Ok(coding_name_value(
                coding_type_for_base(strip_eol_suffix(&resolved_name))
                    .unwrap_or(resolve_sym(info.coding_type)),
            )),
            ":type" | "type" => Ok(Value::NIL),
            ":mnemonic" | "mnemonic" => Ok(Value::fixnum(
                default_mnemonic_for_base(strip_eol_suffix(&resolved_name))
                    .unwrap_or(info.mnemonic as i64),
            )),
            ":charset-list" | "charset-list" => Ok(Value::list(
                info.charset_list
                    .iter()
                    .copied()
                    .map(Value::from_sym_id)
                    .collect(),
            )),
            ":post-read-conversion" | "post-read-conversion" => Ok(info
                .post_read_conversion
                .map(Value::from_sym_id)
                .unwrap_or(Value::NIL)),
            ":pre-write-conversion" | "pre-write-conversion" => Ok(info
                .pre_write_conversion
                .map(Value::from_sym_id)
                .unwrap_or(Value::NIL)),
            ":eol-type" | "eol-type" => Ok(Value::NIL),
            _ => Ok(Value::NIL),
        };
    }

    if let Some(int_key) = args[1].as_int()
        && let Some(value) = info.int_properties.get(&int_key)
    {
        return Ok(*value);
    }

    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("symbolp"), args[1]],
    ))
}

fn coding_category_for_base(base: &str) -> &'static str {
    match base {
        "utf-8" | "utf-8-emacs" | "emacs-internal" => "coding-category-utf-8",
        "utf-8-auto" => "coding-category-utf-8-auto",
        "utf-8-with-signature" => "coding-category-utf-8-sig",
        // `chinese-iso-8bit` is `:coding-type iso-2022` with G1 = chinese-gb2312
        // (a dimension-2 charset), so GNU classifies it as `coding-category-iso-8-2`
        // (coding.c `setup_coding_system`), NOT charset.  Keeping it under charset
        // collides with `iso-latin-1` and gets it dropped from the priority list
        // when `set-coding-system-priority` fronts the charset category.
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            "coding-category-iso-8-2"
        }
        // `chinese-big5` is `:coding-type big5`, which GNU maps to
        // `coding-category-big5` (a distinct category from charset).  Note the
        // HKSCS variant (`chinese-big5-hkscs`) is `:coding-type charset` in GNU,
        // so it stays under the charset arm below.
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => "coding-category-big5",
        "latin-1" | "iso-8859-1" | "iso-latin-1" | "latin-5" | "iso-8859-9" | "iso-latin-5"
        | "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" | "ascii" | "us-ascii"
        | "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => "coding-category-charset",
        "raw-text" | "binary" | "no-conversion" => "coding-category-raw-text",
        "undecided" | "prefer-utf-8" => "coding-category-undecided",
        _ => "coding-category-undecided",
    }
}

fn coding_docstring_for_base(base: &str) -> Option<&'static str> {
    match base {
        "utf-8" | "utf-8-emacs" | "emacs-internal" => Some("UTF-8 (no signature (BOM))"),
        "utf-8-auto" => Some("UTF-8 (auto-detect signature (BOM))"),
        "utf-8-with-signature" => Some("UTF-8 (with signature (BOM))"),
        "latin-1" | "iso-8859-1" | "iso-latin-1" => {
            Some("ISO 2022 based 8-bit encoding for Latin-1 (MIME:ISO-8859-1).")
        }
        "latin-5" | "iso-8859-9" | "iso-latin-5" => {
            Some("ISO 2022 based 8-bit encoding for Latin-5 (MIME:ISO-8859-9).")
        }
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => {
            Some("ISO 2022 based 8-bit encoding for Latin-9 (MIME:ISO-8859-15).")
        }
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            Some("ISO 2022 based EUC encoding for Chinese GB2312 (MIME:GB2312).")
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => {
            Some("BIG5 8-bit encoding for Chinese (MIME:Big5)")
        }
        "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => {
            Some("BIG5-HKSCS 8-bit encoding for Chinese, Hong Kong supplement (MIME:Big5-HKSCS)")
        }
        "ascii" | "us-ascii" => Some("ASCII encoding."),
        "no-conversion" | "binary" | "raw-text" => Some("Do no conversion."),
        "undecided" => Some("Automatic conversion on decode."),
        _ => None,
    }
}

fn coding_charset_list_for_base(base: &str) -> Option<Vec<Value>> {
    match base {
        "utf-8" | "utf-8-auto" | "utf-8-with-signature" => Some(vec![Value::symbol("unicode")]),
        "utf-8-emacs" | "emacs-internal" => Some(vec![Value::symbol("emacs")]),
        "latin-1" | "iso-8859-1" | "iso-latin-1" => Some(vec![Value::symbol("iso-8859-1")]),
        "latin-5" | "iso-8859-9" | "iso-latin-5" => Some(vec![Value::symbol("iso-8859-9")]),
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => {
            Some(vec![Value::symbol("iso-8859-15")])
        }
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            Some(vec![
                Value::symbol("ascii"),
                Value::symbol("chinese-gb2312"),
            ])
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => {
            Some(vec![Value::symbol("ascii"), Value::symbol("big5")])
        }
        "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => {
            Some(vec![Value::symbol("ascii"), Value::symbol("big5-hkscs")])
        }
        "ascii" | "us-ascii" => Some(vec![Value::symbol("ascii")]),
        _ => None,
    }
}

fn coding_mime_charset_for_base(base: &str) -> Option<&'static str> {
    match base {
        "utf-8" | "utf-8-emacs" | "utf-8-auto" | "emacs-internal" => Some("utf-8"),
        "latin-1" | "iso-8859-1" | "iso-latin-1" => Some("iso-8859-1"),
        "latin-5" | "iso-8859-9" | "iso-latin-5" => Some("iso-8859-9"),
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => Some("iso-8859-15"),
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            Some("gb2312")
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => Some("big5"),
        "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => Some("big5-hkscs"),
        "ascii" | "us-ascii" => Some("us-ascii"),
        _ => None,
    }
}

/// Whether the coding system carries a byte-order mark (`:bom` non-nil).
fn coding_has_bom(info: &CodingSystemInfo) -> bool {
    !matches!(coding_bom_kind(info), BomKind::None)
}

/// `:bom` shape, mirroring GNU's `CONSP(bom)` / `NILP(bom)` discrimination in
/// `Fdefine_coding_system_internal`: a cons `(le-sig . be-sig)` means auto-detect
/// the signature, `t`/with-signature means always-signature, nil/absent means no
/// signature.
enum BomKind {
    None,
    Auto,
    Sig,
}

fn coding_bom_kind(info: &CodingSystemInfo) -> BomKind {
    if info.int_properties.contains_key(&UTF_BOM_KEY_SECOND) {
        return BomKind::Auto;
    }
    let bom = info
        .int_properties
        .get(&UTF_BOM_KEY_FIRST)
        .copied()
        .or_else(|| {
            if info.int_properties.contains_key(&PLIST_VERBATIM_KEY) {
                Some(definition_property(info, intern(":bom")).unwrap_or(Value::NIL))
            } else {
                info.properties.get(&intern(":bom")).copied()
            }
        });
    match bom {
        Some(v) if v.is_cons() => BomKind::Auto,
        Some(v) if v.is_truthy() => BomKind::Sig,
        _ => BomKind::None,
    }
}

/// An explicit `:ascii-compatible-p` value carried in the coding system's
/// property list — either passed to `define-coding-system` or set afterward via
/// `coding-system-put`.  GNU's `Fdefine_coding_system_internal` auto-sets the
/// attribute to `t` for a BOM-less utf-8 coding (src/coding.c:11420), and codings
/// that must NOT be treated as ASCII-compatible (utf-7, utf-7-imap, chinese-hz)
/// override it back to nil with a `coding-system-put` in their Lisp definitions
/// (mule-conf.el / chinese.el).  `vietnamese-viqr` does no such override, so it
/// keeps the auto-set `t` — which is why a pure-ASCII VIQR encode/decode is an
/// identity pass-through.
fn coding_explicit_ascii_compat(info: &CodingSystemInfo) -> Option<bool> {
    info.properties
        .get(&intern(":ascii-compatible-p"))
        .map(|v| v.is_truthy())
}

/// Whether the original `:charset-list` argument was the symbol `iso-2022`.
///
/// A missing flag keeps the name test so a dump from before the flag, and
/// the loadup release of `iso-2022-7bit`, still count as full support.
fn coding_is_iso2022_full_support(info: &CodingSystemInfo) -> bool {
    match info.int_properties.get(&ISO2022_KEY_FULL) {
        Some(flag) => flag.is_truthy(),
        None => info.charset_list.len() == 1 && resolve_sym(info.charset_list[0]) == "iso-2022",
    }
}

/// Compute the detector category symbol for a coding system, mirroring GNU's
/// `Fdefine_coding_system_internal` (coding.c).
fn compute_coding_category(info: &CodingSystemInfo, mode: SymbolMode) -> &'static str {
    match resolve_sym(info.coding_type) {
        "charset" => "coding-category-charset",
        "ccl" => "coding-category-ccl",
        "utf-8" => match coding_bom_kind(info) {
            BomKind::Auto => "coding-category-utf-8-auto",
            BomKind::Sig => "coding-category-utf-8-sig",
            BomKind::None => "coding-category-utf-8",
        },
        "utf-16" => {
            // GNU defaults endian to big when unspecified.
            let little = info
                .properties
                .get(&intern(":endian"))
                .and_then(|v| v.as_symbol_id(mode))
                .map(resolve_sym)
                == Some("little");
            match coding_bom_kind(info) {
                BomKind::Auto => "coding-category-utf-16-auto",
                BomKind::None if little => "coding-category-utf-16-le-nosig",
                BomKind::None => "coding-category-utf-16-be-nosig",
                BomKind::Sig if little => "coding-category-utf-16-le",
                BomKind::Sig => "coding-category-utf-16-be",
            }
        }
        "iso-2022" => {
            let Some(spec) = iso2022_spec(info, mode) else {
                return "coding-category-undecided";
            };
            let full = coding_is_iso2022_full_support(info);
            let lock_or_single = spec.flags.contains(IsoFlag::LockingShift)
                || spec.flags.contains(IsoFlag::SingleShift);
            if spec.flags.contains(IsoFlag::SevenBits) {
                if lock_or_single {
                    "coding-category-iso-7-else"
                } else if full {
                    "coding-category-iso-7"
                } else {
                    "coding-category-iso-7-tight"
                }
            } else {
                let g1_dim = spec.initial[1].and_then(super::charset::charset_dimension_by_sym);
                if spec.flags.contains(IsoFlag::LockingShift) || full || spec.initial[1].is_none() {
                    "coding-category-iso-8-else"
                } else if g1_dim == Some(1) {
                    "coding-category-iso-8-1"
                } else {
                    "coding-category-iso-8-2"
                }
            }
        }
        "emacs-mule" => "coding-category-emacs-mule",
        "shift-jis" => "coding-category-sjis",
        "big5" => "coding-category-big5",
        "raw-text" => "coding-category-raw-text",
        _ => "coding-category-undecided",
    }
}

/// Return the detection category symbol name for a coding system named `name`,
/// mirroring exactly the `:category` value that `coding-system-plist` reports
/// (which `coding-system-category` reads).  This is the runtime equivalent of
/// GNU's `XFIXNUM (CODING_ATTR_CATEGORY (attrs))` in coding.c.
///
/// Returns `None` if `name` does not resolve to a known coding system.
fn coding_category_of(
    mgr: &CodingSystemManager,
    name: &str,
    mode: SymbolMode,
) -> Option<&'static str> {
    let resolved = resolve_runtime_name(mgr, name)?;
    let bucket = runtime_bucket_name(mgr, &resolved)?;
    let info = mgr.get(&bucket)?;
    // Systems defined via `define-coding-system-internal` carry a verbatim
    // plist; their category is computed from the full coding-type info.
    if info.int_properties.contains_key(&PLIST_VERBATIM_KEY) {
        return Some(compute_coding_category(info, mode));
    }
    // Built-in `no-conversion`/`undecided` and the statically registered
    // systems fall back to the per-coding-type mapping used by the generic
    // `coding-system-plist` reconstruction (see `builtin_coding_system_plist`).
    let base = strip_eol_suffix(&resolved);
    let coding_type = coding_type_for_base(base).unwrap_or(resolve_sym(info.coding_type));
    Some(if coding_type == "charset" {
        "coding-category-charset"
    } else {
        coding_category_for_base(base)
    })
}

/// GNU `Fdefine_coding_system_internal`'s stored CODING_ATTR_ASCII_COMPAT
/// for the coding types whose rule reads the charset registry.  The
/// argument (already in `info.ascii_compatible_p`, `src/coding.c:11070`)
/// is raised by the type's rule at define time:
///
/// * `charset`: any ASCII-compatible charset in :charset-list
///   (`src/coding.c:11119-11129`).
/// * `big5` and `shift-jis`: only the FIRST charset is tested
///   (`:11380-11387`, `:11344-11349`).
/// * `iso-2022`: the G0 initial charset (`:11271-11272`), and the whole
///   attribute is forced to nil unless the computed category is
///   iso-8-1/iso-8-2 (`:11325-11329`).
fn define_time_ascii_compat(info: &CodingSystemInfo, iso_initial: Value, mode: SymbolMode) -> bool {
    let charset_ascii = |charset: SymId| super::charset::charset_is_ascii_compatible(charset);
    let first_ascii = || {
        info.charset_list
            .first()
            .is_some_and(|&charset| charset_ascii(charset))
    };
    match resolve_sym(info.coding_type) {
        "charset" => {
            info.ascii_compatible_p
                || info
                    .charset_list
                    .iter()
                    .any(|&charset| charset_ascii(charset))
        }
        "big5" | "shift-jis" => info.ascii_compatible_p || first_ascii(),
        "iso-2022" => {
            if !matches!(
                compute_coding_category(info, mode),
                "coding-category-iso-8-1" | "coding-category-iso-8-2"
            ) {
                return false;
            }
            let g0_ascii = iso_initial
                .as_vector_data()
                .and_then(|slots| slots.first())
                .and_then(|slot| slot.as_symbol_id(mode))
                .is_some_and(charset_ascii);
            info.ascii_compatible_p || g0_ascii
        }
        _ => info.ascii_compatible_p,
    }
}

/// Whether `info` came from `define-coding-system-internal` (it carries the
/// verbatim definition plist) rather than a static built-in registration.
fn is_defined_coding(info: &CodingSystemInfo) -> bool {
    info.int_properties.contains_key(&PLIST_VERBATIM_KEY)
}

/// Compute `:ascii-compatible-p` for a coding system, mirroring GNU's
/// per-type overrides (the stored value is the `:ascii-compatible-p` argument).
fn compute_coding_ascii_compat(info: &CodingSystemInfo, mode: SymbolMode) -> bool {
    let charsets = &info.charset_list;
    let first_ascii = || {
        charsets
            .first()
            .is_some_and(|&c| super::charset::charset_is_ascii_compatible(c))
    };
    match resolve_sym(info.coding_type) {
        // `info.ascii_compatible_p` is the define-time snapshot GNU stores in
        // CODING_ATTR_ASCII_COMPAT (`src/coding.c:11070`, :11119-11129); the
        // live charset registry is deliberately not consulted again.
        "charset" => info.ascii_compatible_p,
        // GNU auto-sets `:ascii-compatible-p t` for a BOM-less utf-8 coding
        // (utf-8-with-signature / utf-8-auto carry a BOM and are not), unless the
        // coding's Lisp definition explicitly overrode it (utf-7, utf-7-imap and
        // chinese-hz `coding-system-put` it back to nil; vietnamese-viqr does
        // not).
        "utf-8" => coding_explicit_ascii_compat(info).unwrap_or_else(|| !coding_has_bom(info)),
        "utf-16" => false,
        // An iso-2022 coding defined through define-coding-system-internal
        // carries the define-time snapshot (see define_time_ascii_compat);
        // a later charset redefinition must not change it.
        "iso-2022" if is_defined_coding(info) => info.ascii_compatible_p,
        // Static built-ins keep the live rule: coding.c:11271-11272 sets
        // the attribute when initial G0 is ASCII-compatible.
        // coding.c:11327-11329 clears it unless the category is iso-8-1 or
        // iso-8-2. A non-ASCII G0 keeps the caller's argument
        // (coding.c:11070), which is nil when the Lisp definition omits
        // `:ascii-compatible-p`.
        "iso-2022" => coding_explicit_ascii_compat(info).unwrap_or_else(|| {
            // A coding-system-put on a static registration is an explicit
            // override (GNU coding.c:11570-11572 applies it to every
            // coding system); otherwise use the live rule above.
            let category = compute_coding_category(info, mode);
            if !matches!(
                category,
                "coding-category-iso-8-1" | "coding-category-iso-8-2"
            ) {
                false
            } else if iso2022_spec(info, mode)
                .and_then(|spec| spec.initial[0])
                .is_some_and(super::charset::charset_is_ascii_compatible)
            {
                true
            } else {
                info.ascii_compatible_p
            }
        }),
        "emacs-mule" | "raw-text" => true,
        "shift-jis" | "big5" if is_defined_coding(info) => info.ascii_compatible_p,
        "shift-jis" | "big5" => coding_explicit_ascii_compat(info).unwrap_or_else(first_ascii),
        // `undecided` is defined in C with `:ascii-compatible-p t`
        // (src/coding.c `syms_of_coding`), which is what
        // `coding-system-plist` already reports for it here.  Its attribute has
        // to agree, because `code_convert_string`'s identity fast path tests
        // `CODING_ATTR_ASCII_COMPAT` (src/coding.c:9610) and an `undecided`
        // decode of pure ASCII must take it.  `prefer-utf-8` shares the
        // `undecided` coding TYPE but is defined in mule-conf.el WITHOUT the
        // attribute -- measured, GNU 31.0.90 answers t for `undecided` and nil
        // for `prefer-utf-8` -- so this is keyed on the name, not the type.
        "undecided" if strip_eol_suffix(resolve_sym(info.name)) == "undecided" => true,
        _ => info.ascii_compatible_p, // ccl, prefer-utf-8
    }
}

/// The exact `coding-system-plist` for the C-defined `no-conversion` and
/// `undecided` coding systems, mirroring GNU `coding.c` `syms_of_coding`
/// (field order, doubled `:ascii-compatible-p`, docstrings, `:eol-type`).
fn c_init_coding_system_plist(name: &str) -> Option<Vec<Value>> {
    match name {
        "no-conversion" => Some(vec![
            Value::symbol(":ascii-compatible-p"),
            Value::T,
            Value::symbol(":category"),
            Value::symbol("coding-category-raw-text"),
            Value::symbol(":name"),
            Value::symbol("no-conversion"),
            Value::symbol(":mnemonic"),
            Value::fixnum(b'=' as i64),
            Value::symbol(":coding-type"),
            Value::symbol("raw-text"),
            Value::symbol(":ascii-compatible-p"),
            Value::T,
            Value::symbol(":default-char"),
            Value::fixnum(0),
            Value::symbol(":for-unibyte"),
            Value::T,
            Value::symbol(":docstring"),
            Value::string(
                "Do no conversion.\n\nWhen you visit a file with this coding, the file is read into a\nunibyte buffer as is, thus each byte of a file is treated as a\ncharacter.",
            ),
            Value::symbol(":eol-type"),
            Value::symbol("unix"),
        ]),
        "undecided" => Some(vec![
            Value::symbol(":ascii-compatible-p"),
            Value::T,
            Value::symbol(":category"),
            Value::symbol("coding-category-undecided"),
            Value::symbol(":name"),
            Value::symbol("undecided"),
            Value::symbol(":mnemonic"),
            Value::fixnum(b'-' as i64),
            Value::symbol(":coding-type"),
            Value::symbol("undecided"),
            Value::symbol(":ascii-compatible-p"),
            Value::T,
            Value::symbol(":charset-list"),
            Value::list(vec![Value::symbol("ascii")]),
            Value::symbol(":for-unibyte"),
            Value::NIL,
            Value::symbol(":docstring"),
            Value::string("No conversion on encoding, automatic conversion on decoding."),
            Value::symbol(":eol-type"),
            Value::NIL,
        ]),
        _ => None,
    }
}

/// `(coding-system-plist CODING-SYSTEM)` -- return a plist describing
/// CODING-SYSTEM metadata.
#[doc(hidden)]
pub fn builtin_coding_system_plist(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    // Memoized per coding-system symbol (see `CodingLookupCache`); an
    // argument that is not a symbol, and any error, takes the full path.
    let key = args.first().and_then(|value| value.as_symbol_id(mode));
    if let Some(key) = key
        && let Some(value) = mgr.lookup_cache.borrow().plist.get(&key)
    {
        return Ok(*value);
    }
    let value = builtin_coding_system_plist_uncached(mgr, args, mode)?;
    if let Some(key) = key {
        mgr.lookup_cache.borrow_mut().plist.insert(key, value);
    }
    Ok(value)
}

fn builtin_coding_system_plist_uncached(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-plist", &args, 1)?;
    if args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        ));
    }

    let coding_name = coding_symbol_name(&args[0], mode)?;
    let resolved_name = resolve_runtime_name(mgr, &coding_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let bucket = runtime_bucket_name(mgr, &resolved_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let info = mgr
        .get(&bucket)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;

    // Coding systems defined via `define-coding-system-internal` carry their
    // verbatim plist (arg 11, already led with :name/:docstring by mule.el).
    // Reproduce GNU's stored plist exactly: prepend `:ascii-compatible-p` then
    // `:category` (computed per coding-type), followed by the verbatim plist.
    if let Some(verbatim) = info.int_properties.get(&PLIST_VERBATIM_KEY) {
        let mut plist = vec![
            Value::symbol(":ascii-compatible-p"),
            if compute_coding_ascii_compat(info, mode) {
                Value::T
            } else {
                Value::NIL
            },
            Value::symbol(":category"),
            Value::symbol(compute_coding_category(info, mode)),
        ];
        if let Some(items) = neovm_value::value::list_to_vec(verbatim) {
            plist.extend(items);
        }
        return Ok(apply_put_overrides(info, plist, mode));
    }

    // `no-conversion` and `undecided` are built in C (coding.c `syms_of_coding`)
    // with a fixed plist that the generic reconstruction below cannot reproduce
    // (specific field order, the doubled `:ascii-compatible-p`, the multi-line
    // docstring, and `:eol-type`). Emit GNU's exact plist for them.
    if let Some(plist) = c_init_coding_system_plist(&resolved_name) {
        return Ok(apply_put_overrides(info, plist, mode));
    }

    let base = strip_eol_suffix(&resolved_name);
    let display_name = display_base_name(base);
    let coding_type = coding_type_for_base(base).unwrap_or(resolve_sym(info.coding_type));
    let mnemonic = default_mnemonic_for_base(base).unwrap_or(info.mnemonic as i64);

    let mut plist = Vec::new();
    // NOTE: keep `:ascii-compatible-p` as t here. `coding-system-get` resolves
    // through `coding-system-plist`, and the keyboard-coding suitability check
    // (mule.el `set-keyboard-coding-system`) errors unless the coding system is
    // ascii-compatible; `info.ascii_compatible_p` is not yet computed the way
    // GNU does (it is unreliably nil for utf-8 and EOL variants), so reading it
    // here would make startup fail. Correcting that field is a separate change.
    plist_push_key(&mut plist, intern(":ascii-compatible-p"), Value::T);
    // GNU derives the category from the coding type; charset-type coding
    // systems are `coding-category-charset` (coding.c). Other types keep the
    // per-base mapping.
    let category = if coding_type == "charset" {
        "coding-category-charset"
    } else {
        coding_category_for_base(base)
    };
    plist_push_key(&mut plist, intern(":category"), Value::symbol(category));
    plist_push_key(&mut plist, intern(":name"), coding_name_value(display_name));
    // `:docstring` keeps GNU's position right after `:name`; fall back to the
    // stored property when there is no built-in docstring for this base.
    if let Some(doc) = coding_docstring_for_base(base)
        .map(Value::string)
        .or_else(|| property_lookup(info, intern(":docstring")))
    {
        plist_push_key(&mut plist, intern(":docstring"), doc);
    }
    plist_push_key(
        &mut plist,
        intern(":coding-type"),
        coding_name_value(coding_type),
    );
    plist_push_key(&mut plist, intern(":mnemonic"), Value::fixnum(mnemonic));
    if let Some(charset_list) = coding_charset_list_for_base(base).or_else(|| {
        (!info.charset_list.is_empty()).then(|| {
            info.charset_list
                .iter()
                .copied()
                .map(Value::from_sym_id)
                .collect()
        })
    }) {
        plist_push_key(
            &mut plist,
            intern(":charset-list"),
            Value::list(charset_list),
        );
    }
    if let Some(mime_charset) = coding_mime_charset_for_base(base)
        .map(Value::symbol)
        .or_else(|| property_lookup(info, intern(":mime-charset")))
    {
        plist_push_key(&mut plist, intern(":mime-charset"), mime_charset);
    }
    let put_overrides = info
        .int_properties
        .get(&PUT_OVERRIDES_KEY)
        .copied()
        .unwrap_or(Value::NIL);
    if let Some(post_read_conversion) = info.post_read_conversion
        && !plist_has_symbol_key(put_overrides, intern(":post-read-conversion"), mode)
    {
        plist_push_key(
            &mut plist,
            intern(":post-read-conversion"),
            Value::from_sym_id(post_read_conversion),
        );
    }
    if let Some(pre_write_conversion) = info.pre_write_conversion
        && !plist_has_symbol_key(put_overrides, intern(":pre-write-conversion"), mode)
    {
        plist_push_key(
            &mut plist,
            intern(":pre-write-conversion"),
            Value::from_sym_id(pre_write_conversion),
        );
    }
    if matches!(base, "no-conversion" | "binary" | "raw-text") {
        plist_push_key(&mut plist, intern(":default-char"), Value::fixnum(0));
        plist_push_key(&mut plist, intern(":for-unibyte"), Value::T);
    }

    // Fold in caller-provided properties from `coding-system-put`, preserving
    // GNU's `plist_put` ordering (in-place update for keys already present,
    // append at the tail for new keys).
    Ok(apply_put_overrides(info, plist, mode))
}

/// `(coding-system-put CODING-SYSTEM PROP VAL)` -- set a property of a coding system.
#[doc(hidden)]
pub fn builtin_coding_system_put(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-put", &args, 3)?;
    let val = args[2];

    if args[0].is_nil() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("coding-system-p"), Value::NIL],
        ));
    }

    let coding_name = coding_symbol_name(&args[0], mode)?;
    let resolved_name = resolve_runtime_name(mgr, &coding_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let bucket = runtime_bucket_name(mgr, &resolved_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let info = mgr
        .get_mut(&bucket)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;

    if let Some(prop_id) = args[1].as_symbol_id(mode) {
        let prop_name = resolve_sym(prop_id);
        // GNU `Fcoding_system_put` validates only the keyword conversion hooks
        // `:post-read-conversion` and `:pre-write-conversion` with
        // `CHECK_SYMBOL` and updates the typed attributes on the shared spec
        // (`src/coding.c:11560-11569`). Bare symbols like `post-read-conversion`
        // are ordinary plist keys and accept any value.
        match prop_name {
            ":post-read-conversion" => {
                info.post_read_conversion = check_symbol_hook_arg(&val, mode)?;
            }
            ":pre-write-conversion" => {
                info.pre_write_conversion = check_symbol_hook_arg(&val, mode)?;
            }
            _ => {}
        }
        if matches!(
            prop_name,
            ":decode-translation-table" | ":encode-translation-table"
        ) && !val.is_char_table()
            && !val.is_cons()
            && val.as_symbol_id(mode).is_none()
        {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), val],
            ));
        }
        // GNU coerces a `:mnemonic` string to its first character (coding.c
        // `Fcoding_system_put`), and `:default-char` coerces `nil` to `? `
        // (32) and validates non-nil values with `CHECK_CHARACTER`
        // (`src/coding.c:11540-11547`). The stored value is the coerced one.
        let stored_val = if matches!(prop_name, ":mnemonic" | "mnemonic") {
            let Some(code) = first_emacs_char_code(val) else {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("characterp"), val],
                ));
            };
            Value::fixnum(code)
        } else if prop_name == ":default-char" {
            if val.is_nil() {
                info.default_char = Some(' ');
                Value::fixnum(i64::from(b' '))
            } else if let ValueKind::Fixnum(code) = val.kind()
                && (0..=0x3F_FFFF).contains(&code)
            {
                info.default_char = char::from_u32(code as u32);
                val
            } else {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("characterp"), val],
                ));
            }
        } else {
            val
        };
        // GNU `Fcoding_system_put` also moves the typed attribute for the
        // properties listed in its docstring, including
        // `:ascii-compatible-p` (src/coding.c:11570-11572).  Keep the stored
        // attribute in step so the answer is stable after a later charset
        // redefinition.
        if matches!(prop_name, ":ascii-compatible-p" | "ascii-compatible-p") {
            info.ascii_compatible_p = stored_val.is_truthy();
        }
        if prop_name == ":decode-translation-table" {
            info.int_properties
                .insert(DECODE_TRANSLATION_TABLE_KEY, stored_val);
        } else if prop_name == ":encode-translation-table" {
            info.int_properties
                .insert(ENCODE_TRANSLATION_TABLE_KEY, stored_val);
        }
        info.properties.insert(prop_id, stored_val);
        record_put_override(info, args[1], stored_val, mode);
        return Ok(stored_val);
    }

    if let Some(int_key) = args[1].as_int() {
        info.int_properties.insert(int_key, val);
        record_put_override(info, args[1], val, mode);
        return Ok(val);
    }

    Ok(val)
}

/// Record a `coding-system-put` into the override plist with GNU `plist_put`
/// semantics (in-place update of an existing key, append for a new one), so
/// `coding-system-plist` (and the `coding-system-get` defun that reads it)
/// surfaces it in the same order as GNU's shared spec plist.
fn record_put_override(info: &mut CodingSystemInfo, prop: Value, val: Value, mode: SymbolMode) {
    let current = info
        .int_properties
        .get(&PUT_OVERRIDES_KEY)
        .copied()
        .unwrap_or(Value::NIL);
    if let Ok((updated, _)) = neovm_value::plist::plist_put_swp(
        current,
        prop,
        val,
        matches!(mode, SymbolMode::Positioned),
    ) {
        info.int_properties.insert(PUT_OVERRIDES_KEY, updated);
    }
}

fn plist_has_symbol_key(mut plist: Value, key: SymId, mode: SymbolMode) -> bool {
    while plist.is_cons() {
        let prop = plist.cons_car();
        let rest = plist.cons_cdr();
        if !rest.is_cons() {
            return false;
        }
        if prop.as_symbol_id(mode) == Some(key) {
            return true;
        }
        plist = rest.cons_cdr();
    }
    false
}

/// `(coding-system-base CODING-SYSTEM)` -- return the base coding system
/// (stripping -unix, -dos, -mac suffixes).
#[doc(hidden)]
pub fn builtin_coding_system_base(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    // Memoized per coding-system symbol (see `CodingLookupCache`); an
    // argument that is not a symbol, and any error, takes the full path.
    let key = args.first().and_then(|value| value.as_symbol_id(mode));
    if let Some(key) = key
        && let Some(value) = mgr.lookup_cache.borrow().base.get(&key)
    {
        return Ok(*value);
    }
    let value = builtin_coding_system_base_uncached(mgr, args, mode)?;
    if let Some(key) = key {
        mgr.lookup_cache.borrow_mut().base.insert(key, value);
    }
    Ok(value)
}

fn builtin_coding_system_base_uncached(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-base", &args, 1)?;
    let name = coding_symbol_name(&args[0], mode)?;
    let resolved_name = resolve_runtime_name(mgr, &name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    Ok(coding_name_value(&display_base_name(strip_eol_suffix(
        &resolved_name,
    ))))
}

/// `(coding-system-eol-type CODING-SYSTEM)` -- return the EOL type.
/// Returns 0 (unix), 1 (dos), 2 (mac), or a vector of three sub-coding-systems
/// if the EOL type is undecided.
#[doc(hidden)]
pub fn builtin_coding_system_eol_type(
    mgr: &CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    // Memoized per coding-system symbol (see `CodingLookupCache`); an
    // argument that is not a symbol, and any error, takes the full path.
    let key = args.first().and_then(|value| value.as_symbol_id(mode));
    if let Some(key) = key
        && let Some(value) = mgr.lookup_cache.borrow().eol_type.get(&key)
    {
        return Ok(*value);
    }
    let value = builtin_coding_system_eol_type_uncached(mgr, &args, mode)?;
    if let Some(key) = key
        && value.is_fixnum()
    {
        mgr.lookup_cache.borrow_mut().eol_type.insert(key, value);
    }
    Ok(value)
}

fn builtin_coding_system_eol_type_uncached(
    mgr: &CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-eol-type", &args, 1)?;
    let Some(name) = args[0].as_symbol_name(mode) else {
        return Ok(Value::NIL);
    };
    let resolved_name = match resolve_runtime_name(mgr, name) {
        Some(resolved) => resolved,
        None => return Ok(Value::NIL),
    };
    if let Some(eol) = EolType::from_suffix(&resolved_name) {
        return Ok(Value::fixnum(eol.to_int()));
    }
    let bucket = match runtime_bucket_name(mgr, &resolved_name) {
        Some(bucket) => bucket,
        None => return Ok(Value::NIL),
    };
    let Some(info) = mgr.get(&bucket) else {
        return Ok(Value::NIL);
    };

    if let Some(index) = info.eol_type.specified_index() {
        return Ok(Value::fixnum(index));
    }
    // Return [base-unix base-dos base-mac] using Emacs display base names.
    let base = eol_vector_base(strip_eol_suffix(&resolved_name));
    let vec = vec![
        coding_name_value(&format!("{base}-unix")),
        coding_name_value(&format!("{base}-dos")),
        coding_name_value(&format!("{base}-mac")),
    ];
    Ok(Value::vector(vec))
}

/// The classification GNU's write path gives a selected coding system.
///
/// `choose_write_coding_system` (src/fileio.c) distinguishes exactly two
/// worlds for the *selected* coding: a `raw_text` type is byte-faithful and
/// skips `select-safe-coding-system-function`, while everything else is
/// handed to that selector.  Naming the two outcomes makes the rule a type
/// instead of a boolean flag, and gives `write-region` and
/// `unencodable-char-position` one definition to share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WriteCodingClass {
    /// GNU `CODING_ATTR_TYPE == Qraw_text`: every byte is written verbatim.
    RawText,
    /// Any other coding type: the text must be checked for safe encoding.
    Selectable,
}

/// `true` when NAME has the `raw_text` coding type GNU's write path tests.
///
/// The resolved runtime name is reduced to its base (the `-unix`/`-dos`/
/// `-mac` variants share their base's type), then compared with the
/// `raw-text` type GNU gives `raw-text`, `no-conversion` and `binary`.
fn coding_name_is_raw_text(mgr: &CodingSystemManager, name: &str) -> bool {
    let resolved = resolve_runtime_name(mgr, name).unwrap_or_else(|| name.to_string());
    coding_type_for_base(strip_eol_suffix(&resolved)) == Some("raw-text")
}

/// Classify NAME by the rule GNU's write path uses.
#[doc(hidden)]
pub fn classify_write_coding(mgr: &CodingSystemManager, name: &str) -> WriteCodingClass {
    if coding_name_is_raw_text(mgr, name) {
        WriteCodingClass::RawText
    } else {
        WriteCodingClass::Selectable
    }
}

/// The concrete end-of-line type a coding system definition fixes, if any.
///
/// GNU reads `AREF (spec, 2)`: a vector there means undecided.  Names carry
/// the EOL suffix, and dynamic definitions can fix it through
/// `coding-system-put`, so both sources are consulted.
fn concrete_eol(mgr: &CodingSystemManager, resolved_name: &str) -> Option<EolType> {
    if let Some(eol) = EolType::from_suffix(resolved_name) {
        return Some(eol);
    }
    let bucket = runtime_bucket_name(mgr, resolved_name)?;
    let info = mgr.get(&bucket)?;
    match info.eol_type {
        EolType::Undecided => None,
        eol => Some(eol),
    }
}

/// GNU `raw_text_coding_system` (src/coding.c:5934-5955).
///
/// A coding system that already has the raw-text type is returned unchanged
/// (`no-conversion` stays itself); otherwise the result is `raw-text` with
/// CODING's concrete end-of-line type, or the plain `raw-text` when its EOL
/// is undecided.
#[doc(hidden)]
pub fn raw_text_coding_system(mgr: &CodingSystemManager, coding: SymId) -> SymId {
    let name = resolve_sym(coding);
    if coding_name_is_raw_text(mgr, name) {
        return coding;
    }
    let resolved = resolve_runtime_name(mgr, name).unwrap_or_else(|| name.to_string());
    match concrete_eol(mgr, &resolved) {
        Some(EolType::Unix) => intern("raw-text-unix"),
        Some(EolType::Dos) => intern("raw-text-dos"),
        Some(EolType::Mac) => intern("raw-text-mac"),
        Some(EolType::Undecided) | None => intern("raw-text"),
    }
}

/// The parent whose end-of-line type an undecided coding system inherits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum EolParent {
    /// GNU `parent == nil`: the system's EOL (Unix on this platform).
    System,
    /// GNU `parent == CODING`: its concrete EOL, or the system's when it has
    /// none.
    Coding(SymId),
}

/// GNU `coding_inherit_eol_type (coding_system, parent)` (src/coding.c:5972).
///
/// An undecided coding system becomes its subsidiary with the parent's
/// concrete end-of-line type (`raw-text` -> `raw-text-unix` with the system
/// parent, `raw-text` + `utf-8-dos` -> `raw-text-dos`); a coding system that
/// already fixes its EOL is returned unchanged.
#[doc(hidden)]
pub fn coding_inherit_eol_type(
    mgr: &CodingSystemManager,
    coding: SymId,
    parent: EolParent,
) -> SymId {
    let name = resolve_sym(coding);
    let Some(resolved) = resolve_runtime_name(mgr, name) else {
        return coding;
    };
    if concrete_eol(mgr, &resolved).is_some() {
        return coding;
    }
    let parent_eol = match parent {
        EolParent::System => EolType::Unix,
        EolParent::Coding(parent) => {
            let parent_name = resolve_sym(parent);
            resolve_runtime_name(mgr, parent_name)
                .as_deref()
                .and_then(|resolved| concrete_eol(mgr, resolved))
                .unwrap_or(EolType::Unix)
        }
    };
    let base = eol_vector_base(strip_eol_suffix(&resolved));
    intern(&format!("{base}{}", parent_eol.suffix()))
}

/// Port of GNU `coding_inherit_eol_type` (src/coding.c) with PARENT == nil.
///
/// If CODING-SYSTEM is nil it becomes `raw-text`.  Then, if its end-of-line
/// type is still undecided (GNU's `VECTORP (AREF (spec, 2))`), it inherits the
/// system EOL (Qunix on Unix/Mac) and is replaced by the unix-suffixed variant
/// (`AREF (eol_type, 0)`, e.g. `latin-1` -> `iso-latin-1-unix`,
/// `raw-text` -> `raw-text-unix`).  A coding system that already carries a
/// concrete EOL is returned unchanged.  Used for the ENCODE side of process
/// coding systems (`set-process-coding-system`), not the DECODE side.
#[doc(hidden)]
pub fn coding_inherit_eol_type_unix(
    mgr: &CodingSystemManager,
    coding_system: Value,
    mode: SymbolMode,
) -> Value {
    // GNU: NILP (coding_system) -> coding_system = Qraw_text.
    let coding_system = if coding_system.is_nil() {
        Value::symbol("raw-text")
    } else {
        coding_system
    };
    let Some(name) = coding_system.as_symbol_name(mode) else {
        return coding_system;
    };
    let Some(id) = lookup_interned(name) else {
        return coding_system;
    };
    Value::from_sym_id(coding_inherit_eol_type(mgr, id, EolParent::System))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// `(coding-system-type CODING-SYSTEM)` -- return the type symbol of the
/// coding system (e.g. utf-8, charset, raw-text, undecided).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_coding_system_type(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    // Memoized per coding-system symbol (see `CodingLookupCache`); an
    // argument that is not a symbol, and any error, takes the full path.
    let key = args.first().and_then(|value| value.as_symbol_id(mode));
    if let Some(key) = key
        && let Some(value) = mgr.lookup_cache.borrow().coding_type.get(&key)
    {
        return Ok(*value);
    }
    let value = builtin_coding_system_type_uncached(mgr, args, mode)?;
    if let Some(key) = key {
        mgr.lookup_cache.borrow_mut().coding_type.insert(key, value);
    }
    Ok(value)
}

fn builtin_coding_system_type_uncached(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-type", &args, 1)?;
    let name = coding_symbol_name(&args[0], mode)?;
    let resolved_name = resolve_runtime_name(mgr, &name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let base = strip_eol_suffix(&resolved_name);
    if let Some(kind) = coding_type_for_base(base) {
        return Ok(Value::symbol(kind));
    }
    let bucket = runtime_bucket_name(mgr, &resolved_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    let info = mgr
        .get(&bucket)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    Ok(Value::from_sym_id(info.coding_type))
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
enum EolConversionRequest {
    Nil,
    Integer(i64),
    Float { value: Value, number: f64 },
    NonNumber(Value),
}

impl EolConversionRequest {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn from_lisp_value(value: Value, mode: SymbolMode) -> Self {
        if value.is_nil() {
            return Self::Nil;
        }
        if let Some(eol) = EolType::from_specified_symbol_value(&value, mode) {
            return Self::Integer(eol.to_int());
        }
        match value.kind() {
            ValueKind::Fixnum(n) => Self::Integer(n),
            ValueKind::Float => Self::Float {
                value,
                number: value.xfloat(),
            },
            _ => Self::NonNumber(value),
        }
    }

    fn vector_index(self) -> Result<i64, Flow> {
        match self {
            Self::Integer(index) => Ok(index),
            Self::Nil => Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("fixnump"), Value::NIL],
            )),
            Self::Float { value, .. } | Self::NonNumber(value) => Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("fixnump"), value],
            )),
        }
    }

    fn numeric_equals(self, rhs: i64) -> Result<bool, Flow> {
        match self {
            Self::Integer(value) => Ok(value == rhs),
            Self::Float { number, .. } => Ok(number == rhs as f64),
            Self::Nil => Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("number-or-marker-p"), Value::NIL],
            )),
            Self::NonNumber(value) => Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("number-or-marker-p"), value],
            )),
        }
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn eol_vector_ref(vector: Value, request: EolConversionRequest) -> EvalResult {
    let index = request.vector_index()?;
    let data = vector
        .as_vector_data()
        .expect("coding-system-eol-type vector value");
    if index < 0 || index as usize >= data.len() {
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![vector, Value::fixnum(index)],
        ));
    }
    Ok(data.at(index as usize))
}

/// `(coding-system-change-eol-conversion CODING-SYSTEM EOL-TYPE)` -- return
/// a coding system derived from CODING-SYSTEM but with a different EOL type.
/// EOL-TYPE is 0 (unix), 1 (dos), or 2 (mac), or a symbol.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_coding_system_change_eol_conversion(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-change-eol-conversion", &args, 2)?;
    if args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        ));
    }
    let raw_name = coding_symbol_name(&args[0], mode)?;
    if resolve_runtime_name(mgr, &raw_name).is_none() {
        return Err(signal(LispCondition::CodingSystemError, vec![args[0]]));
    }

    let request = EolConversionRequest::from_lisp_value(args[1], mode);
    let base = builtin_coding_system_base(mgr, vec![args[0]], mode)?;
    let orig_eol_type = builtin_coding_system_eol_type(mgr, &[args[0]], mode)?;

    if matches!(
        orig_eol_type.kind(),
        ValueKind::Veclike(VecLikeType::Vector)
    ) {
        return match request {
            EolConversionRequest::Nil => Ok(args[0]),
            _ => eol_vector_ref(orig_eol_type, request),
        };
    }

    if matches!(request, EolConversionRequest::Nil) {
        return Ok(base);
    }

    let orig_eol = orig_eol_type
        .as_fixnum()
        .expect("coding-system-eol-type fixed value");
    if request.numeric_equals(orig_eol)? {
        return Ok(args[0]);
    }

    let base_eol_type = builtin_coding_system_eol_type(mgr, &[base], mode)?;
    if matches!(
        base_eol_type.kind(),
        ValueKind::Veclike(VecLikeType::Vector)
    ) {
        return eol_vector_ref(base_eol_type, request);
    }
    Ok(Value::NIL)
}

/// `(coding-system-change-text-conversion CODING-SYSTEM TEXT-CODING)` -- return
/// a coding system derived from TEXT-CODING but preserving the EOL type of
/// CODING-SYSTEM.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_coding_system_change_text_conversion(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-change-text-conversion", &args, 2)?;
    let first_eol = match args[0].kind() {
        ValueKind::Nil => Some(0),
        ValueKind::String => None,
        _ => match args[0].as_symbol_name(mode) {
            Some("nil") => Some(0),
            Some(name) => {
                if let Some(resolved) = resolve_runtime_name(mgr, name) {
                    if let Some(eol) = EolType::from_suffix(&resolved) {
                        Some(eol.to_int())
                    } else if let Some(info) = mgr.get(&resolved) {
                        info.eol_type.specified_index()
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            None => None,
        },
    };

    let text_raw = coding_symbol_name(&args[1], mode)?;
    let text_name = if text_raw == "nil" {
        "undecided".to_string()
    } else {
        text_raw.clone()
    };
    let resolved_text = resolve_runtime_name(mgr, &text_name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[1]]))?;
    let resolved_text_base = strip_eol_suffix(&resolved_text);

    if let Some(eol) = first_eol {
        if let Some(derived) = derive_coding_for_eol(resolved_text_base, eol) {
            return Ok(coding_name_value(&derived));
        }
        return Ok(Value::NIL);
    }

    if EolType::from_suffix(&text_name).is_some() {
        return Ok(coding_name_value(&display_base_name(strip_eol_suffix(
            &text_name,
        ))));
    }

    match text_name.as_str() {
        "binary" => Ok(Value::symbol("no-conversion")),
        "emacs-internal" => Ok(Value::symbol("utf-8-emacs")),
        _ => Ok(coding_name_value(&text_name)),
    }
}

/// `(coding-system-p OBJECT)` -- return t when OBJECT names a known coding
/// system or alias, nil otherwise.
#[doc(hidden)]
pub fn builtin_coding_system_p(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-p", &args, 1)?;
    // GNU coding.c:8604-8611: NILP is a raw identity check; only the
    // coding-system hash/SYMBOLP branch unwraps positioned symbols.
    let known = args[0].is_nil()
        || args[0]
            .as_symbol_name(mode)
            .is_some_and(|name| is_known_or_derived_coding_system(mgr, name));
    Ok(Value::bool_val(known))
}

/// `(check-coding-system CODING-SYSTEM)` -- validate CODING-SYSTEM.
/// Returns CODING-SYSTEM when valid, nil for nil, and signals on invalid input.
#[doc(hidden)]
pub fn builtin_check_coding_system(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("check-coding-system", &args, 1)?;
    // Fcheck_coding_system uses Fget/CHECK_SYMBOL, then returns its original
    // argument (GNU coding.c:8659-8668), including a positioned symbol.
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let name = coding_symbol_name(&args[0], mode)?;
    if is_known_or_derived_coding_system(mgr, &name) {
        Ok(args[0])
    } else {
        Err(signal(LispCondition::CodingSystemError, vec![args[0]]))
    }
}

fn validate_coding_system_list_cars_for_non_ascii(
    mgr: &CodingSystemManager,
    coding_systems: Value,
    mode: SymbolMode,
) -> Result<(), Flow> {
    let mut tail = coding_systems;
    while tail.is_cons() {
        let coding_system = tail.cons_car();
        let Some(name) = coding_system.as_symbol_name(mode) else {
            return Err(signal(
                LispCondition::CodingSystemError,
                vec![coding_system],
            ));
        };
        if !is_known_or_derived_coding_system(mgr, name) {
            return Err(signal(
                LispCondition::CodingSystemError,
                vec![coding_system],
            ));
        }
        tail = tail.cons_cdr();
    }
    Ok(())
}

/// The effective `:charset-list` symbols of a coding system (alias-resolved),
/// mirroring `CODING_ATTR_CHARSET_LIST` / what `coding-system-get :charset-list`
/// returns.  Used by the encodability scan of `check-coding-systems-region` and
/// `unencodable-char-position`.  Returns `None` for an unknown coding system.
fn coding_system_charset_list_syms(
    mgr: &CodingSystemManager,
    name: &str,
    mode: SymbolMode,
) -> Option<Vec<SymId>> {
    let resolved_name = resolve_runtime_name(mgr, name)?;
    let base = strip_eol_suffix(&resolved_name);
    if let Some(list) = coding_charset_list_for_base(base) {
        return Some(list.iter().filter_map(|v| v.as_symbol_id(mode)).collect());
    }
    let bucket = runtime_bucket_name(mgr, &resolved_name)?;
    let info = mgr.get(&bucket)?;
    Some(info.charset_list.clone())
}

/// The concrete set of charsets through which a coding system can represent
/// characters.  GNU derives both `char_encodable_p` and ASCII compatibility
/// from `CODING_ATTR_CHARSET_LIST`; keeping them together prevents callers from
/// approximating repertoire with coding-system names or code-point ranges.
struct CodingRepertoire {
    charsets: Vec<SymId>,
    ascii_compatible: bool,
}

impl CodingRepertoire {
    fn for_coding_system(mgr: &CodingSystemManager, name: &str, mode: SymbolMode) -> Option<Self> {
        let mut charsets = coding_system_charset_list_syms(mgr, name, mode)?;
        // GNU `Fdefine_coding_system_internal` (`src/coding.c:11018-11031`)
        // expands the symbolic `:charset-list` markers `iso-2022` and
        // `emacs-mule` into `Viso_2022_charset_list` / `Vemacs_mule_charset_list`.
        if charsets.len() == 1 {
            match resolve_sym(charsets[0]) {
                "iso-2022" => {
                    charsets = resolve_runtime_name(mgr, name)
                        .and_then(|resolved| runtime_bucket_name(mgr, &resolved))
                        .and_then(|bucket| mgr.get(&bucket))
                        .and_then(|info| stored_iso2022_safe_charsets(info, mode))
                        .unwrap_or_else(super::charset::charset_iso2022_members);
                }
                "emacs-mule" => {
                    charsets = super::charset::charset_emacs_mule_members();
                }
                _ => {}
            }
        }
        let ascii_compatible = charsets
            .iter()
            .any(|&charset| super::charset::charset_is_ascii_compatible(charset));
        Some(Self {
            charsets,
            ascii_compatible,
        })
    }

    /// GNU `char_encodable_p`: whether `ch` belongs to any charset in this
    /// coding system's effective charset list.
    fn encodes(&self, ch: EmacsChar) -> bool {
        self.charsets.iter().any(|&charset| {
            super::charset::charset_encode_char_bytes(charset, i64::from(ch.code())).is_some()
        })
    }
}

/// Resolved GNU `get_translation_table` chain (`src/coding.c:6862-6926`).
pub(crate) struct ResolvedTranslationTables {
    tables: Vec<Value>,
    max_lookup: usize,
}

enum TranslationMatch {
    Single(u32, usize),
    Multiple(Vec<u32>, usize),
    Incomplete,
    NoMatch,
}

impl ResolvedTranslationTables {
    pub(crate) fn empty() -> Self {
        Self {
            tables: Vec::new(),
            max_lookup: 0,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    /// Mirror GNU `get_translation_table(attrs, encodep, &max_lookup)`
    /// (`src/coding.c:6862-6926`).
    pub(crate) fn resolve<H: TextHost>(ctx: &H, coding_name: &str, encode: bool) -> Self {
        if ctx
            .visible_variable_value_or_nil(intern("enable-character-translation"))
            .is_nil()
        {
            return Self::empty();
        }
        let mode = ctx.symbol_mode();
        let coding_tbl = ctx
            .coding_systems()
            .translation_table_attr(coding_name, encode);
        let std_var = if encode {
            "standard-translation-table-for-encode"
        } else {
            "standard-translation-table-for-decode"
        };
        let standard = ctx.visible_variable_value_or_nil(intern(std_var));

        fn push_table_or_list(val: Value, out: &mut Vec<Value>) {
            if val.is_char_table() {
                out.push(val);
            } else if val.is_cons() {
                let mut tail = val;
                while tail.is_cons() {
                    let elem = tail.cons_car();
                    if elem.is_char_table() {
                        out.push(elem);
                    }
                    tail = tail.cons_cdr();
                }
            }
        }

        let mut tables = Vec::new();
        if coding_tbl.is_nil() {
            push_table_or_list(standard, &mut tables);
        } else {
            let tt_prop = intern("translation-table");
            if coding_tbl.is_char_table() {
                tables.push(coding_tbl);
            } else if let Some(sym) = coding_tbl.as_symbol_id(mode) {
                let prop = ctx
                    .variables()
                    .obarray()
                    .get_property_id(sym, tt_prop)
                    .unwrap_or(Value::NIL);
                push_table_or_list(prop, &mut tables);
            } else if coding_tbl.is_cons() {
                let vars = ctx.variables();
                let obarray = vars.obarray();
                let mut tail = coding_tbl;
                while tail.is_cons() {
                    let elem = tail.cons_car();
                    if elem.is_char_table() {
                        tables.push(elem);
                    } else if let Some(sym) = elem.as_symbol_id(mode)
                        && let Some(prop) = obarray.get_property_id(sym, tt_prop)
                        && prop.is_char_table()
                    {
                        tables.push(prop);
                    }
                    tail = tail.cons_cdr();
                }
            }
            if standard.is_char_table() {
                tables.push(standard);
            }
        }

        if tables.is_empty() {
            return Self::empty();
        }

        // GNU `src/coding.c:6901-6924` reads `extras[1]` (the max sequence
        // length `make-translation-table-from-alist` records), capped by
        // `MAX_LOOKUP_MAX`.
        const MAX_LOOKUP_CAP: usize = 1024;
        let mut max_lookup = 1usize;
        for &tbl in &tables {
            if let Some(obj) = tbl.as_char_table_obj()
                && obj.extras.len() > 1
                && let Some(n) = obj.extras[1].as_fixnum()
                && n > 0
            {
                max_lookup = max_lookup.max((n as usize).min(MAX_LOOKUP_CAP));
            }
        }

        Self { tables, max_lookup }
    }

    /// GNU `translate_char(table, c)` (`src/character.c:151-167`), used by
    /// `char_encodable_p`, `unencodable-char-position`,
    /// `check-coding-systems-region`, and `find-coding-systems-region-internal`.
    /// Only single-character (`CHARACTERP`) entries replace `c`; vectors and
    /// multi-char alists leave `c` unchanged.
    pub(crate) fn translate_char(&self, mut c: u32, mode: SymbolMode) -> u32 {
        for &tbl in &self.tables {
            if let Ok((val, _, _)) =
                super::chartable::char_table_ref_and_range_with_symbols(&tbl, i64::from(c), mode)
                && let Some(n) = val
                    .as_fixnum()
                    .filter(|&n| (0..=neovm_value::emacs_char::MAX_CHAR as i64).contains(&n))
            {
                c = n as u32;
            }
        }
        c
    }

    /// GNU `LOOKUP_TRANSLATION_TABLE(table, c, trans)` (`src/coding.c:6928-6951`).
    fn lookup_step(&self, mut c: u32, mode: SymbolMode) -> (u32, Value) {
        for &tbl in &self.tables {
            if let Ok((val, _, _)) =
                super::chartable::char_table_ref_and_range_with_symbols(&tbl, i64::from(c), mode)
            {
                if let Some(n) = val
                    .as_fixnum()
                    .filter(|&n| (0..=neovm_value::emacs_char::MAX_CHAR as i64).contains(&n))
                {
                    c = n as u32;
                } else if !val.is_nil() {
                    return (c, val);
                }
            }
        }
        (c, Value::NIL)
    }

    /// GNU `get_translation(trans, buf, buf_end, &nchars)` (`src/coding.c:6962-6991`).
    fn match_translation(trans: Value, first: u32, rest: &[u32]) -> TranslationMatch {
        if let Some(n) = trans
            .as_fixnum()
            .filter(|&n| (0..=neovm_value::emacs_char::MAX_CHAR as i64).contains(&n))
        {
            return TranslationMatch::Single(n as u32, 1);
        }
        if let Some(vec) = trans.as_vector_data() {
            let chars: Vec<u32> = vec
                .iter()
                .filter_map(|v| v.as_fixnum().map(|n| n as u32))
                .collect();
            return TranslationMatch::Multiple(chars, 1);
        }
        let mut tail = trans;
        while tail.is_cons() {
            let pair = tail.cons_car();
            tail = tail.cons_cdr();
            if !pair.is_cons() {
                continue;
            }
            let from = pair.cons_car();
            let to = pair.cons_cdr();
            let Some(from_vec) = from.as_vector_data() else {
                continue;
            };
            let len = from_vec.len();
            if len == 0 {
                continue;
            }
            let mut matched = true;
            for (i, elem) in from_vec.iter().enumerate() {
                let candidate = if i == 0 {
                    first
                } else if let Some(&ch) = rest.get(i - 1) {
                    ch
                } else {
                    return TranslationMatch::Incomplete;
                };
                if elem.as_fixnum().map(|n| n as u32) != Some(candidate) {
                    matched = false;
                    break;
                }
            }
            if matched {
                if let Some(n) = to.as_fixnum() {
                    return TranslationMatch::Single(n as u32, len);
                }
                if let Some(to_vec) = to.as_vector_data() {
                    let chars: Vec<u32> = to_vec
                        .iter()
                        .filter_map(|v| v.as_fixnum().map(|n| n as u32))
                        .collect();
                    return TranslationMatch::Multiple(chars, len);
                }
                return TranslationMatch::NoMatch;
            }
        }
        TranslationMatch::NoMatch
    }

    /// Translate decoded Emacs multibyte bytes (`produce_chars`,
    /// `src/coding.c:7017-7075`, with `last_block = true`).
    pub(crate) fn translate_for_decode(&self, emacs_bytes: &[u8], mode: SymbolMode) -> Vec<u8> {
        if self.is_empty() || emacs_bytes.is_empty() {
            return emacs_bytes.to_vec();
        }
        let mut chars = Vec::with_capacity(emacs_bytes.len());
        let mut byte = 0usize;
        while byte < emacs_bytes.len() {
            let (ch, len) = neovm_value::emacs_char::string_char(&emacs_bytes[byte..]);
            chars.push(ch.code());
            byte += len;
        }
        let mut out = Vec::with_capacity(emacs_bytes.len());
        let mut buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
        let mut push_char = |code: u32, out: &mut Vec<u8>| {
            let n = neovm_value::emacs_char::char_string(code, &mut buf);
            out.extend_from_slice(&buf[..n]);
        };
        let mut idx = 0usize;
        while idx < chars.len() {
            let (c, trans) = self.lookup_step(chars[idx], mode);
            if trans.is_nil() {
                push_char(c, &mut out);
                idx += 1;
            } else {
                match Self::match_translation(trans, c, &chars[idx + 1..]) {
                    TranslationMatch::Single(tc, from_n) => {
                        push_char(tc, &mut out);
                        idx += from_n;
                    }
                    TranslationMatch::Multiple(tcs, from_n) => {
                        for tc in tcs {
                            push_char(tc, &mut out);
                        }
                        idx += from_n;
                    }
                    TranslationMatch::Incomplete | TranslationMatch::NoMatch => {
                        // GNU `produce_chars` (`src/coding.c:7028-7040`): on
                        // `last_block`, an unmatched or incomplete sequence
                        // falls through and emits `c`.
                        push_char(c, &mut out);
                        idx += 1;
                    }
                }
            }
        }
        out
    }

    /// Translate source text for encoding while applying GNU `consume_chars`
    /// EOL expansion (`src/coding.c:7665-7728`).
    ///
    /// Note GNU's exact EOL-vs-translation interaction:
    /// - DOS (`Qdos`): when `c == '\n'`, GNU emits an UNTRANSLATED `'\r'` and
    ///   then passes `'\n'` through `LOOKUP_TRANSLATION_TABLE`.
    /// - Mac (`Qmac`): when `c == '\n'`, GNU replaces `c = '\r'` and then
    ///   passes `'\r'` through `LOOKUP_TRANSLATION_TABLE`.
    /// - Unmatched/incomplete multi-char alist entry: GNU `consume_chars`
    ///   (`src/coding.c:7720-7721`) breaks out of the loop after already
    ///   advancing `src`/`pos`, dropping that prefix character.
    pub(crate) fn translate_for_encode(
        &self,
        source: &LispString,
        eol: ResolvedEol,
        mode: SymbolMode,
    ) -> LispString {
        let bytes = source.as_bytes();
        let multibyte = source.is_multibyte();
        let mut chars = Vec::with_capacity(bytes.len());
        let mut pos = 0usize;
        while pos < bytes.len() {
            let rest = &bytes[pos..];
            if multibyte || neovm_value::emacs_char::multibyte_length(rest, true).is_some() {
                let (c, len) = neovm_value::emacs_char::string_char(rest);
                chars.push(c.code());
                pos += len;
            } else {
                let b = bytes[pos];
                let code = if b < 0x80 {
                    u32::from(b)
                } else {
                    neovm_value::emacs_char::unibyte_to_char(b)
                };
                chars.push(code);
                pos += 1;
            }
        }

        let mut out = Vec::with_capacity(bytes.len());
        let mut buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
        let mut push_char = |code: u32, out: &mut Vec<u8>| {
            let n = neovm_value::emacs_char::char_string(code, &mut buf);
            out.extend_from_slice(&buf[..n]);
        };
        let mut idx = 0usize;
        while idx < chars.len() {
            let mut c = chars[idx];
            if c == u32::from(b'\n') {
                match eol {
                    ResolvedEol::Dos => {
                        push_char(u32::from(b'\r'), &mut out);
                    }
                    ResolvedEol::Mac => {
                        c = u32::from(b'\r');
                    }
                    ResolvedEol::Unix => {}
                }
            }
            let (c, trans) = self.lookup_step(c, mode);
            if trans.is_nil() {
                push_char(c, &mut out);
                idx += 1;
            } else {
                let lookahead_end = (idx + self.max_lookup).min(chars.len());
                let lookahead = if idx + 1 < lookahead_end {
                    &chars[idx + 1..lookahead_end]
                } else {
                    &[]
                };
                match Self::match_translation(trans, c, lookahead) {
                    TranslationMatch::Single(tc, from_n) => {
                        push_char(tc, &mut out);
                        idx += from_n;
                    }
                    TranslationMatch::Multiple(tcs, from_n) => {
                        for tc in tcs {
                            push_char(tc, &mut out);
                        }
                        idx += from_n;
                    }
                    TranslationMatch::Incomplete | TranslationMatch::NoMatch => {
                        // GNU `consume_chars` (`src/coding.c:7720-7721`) breaks
                        // out after `src`/`pos` have already advanced past `c`,
                        // so `c` is consumed without being emitted.
                        idx += 1;
                    }
                }
            }
        }
        LispString::from_emacs_bytes(out)
    }
}

/// Scan the multibyte Emacs bytes of `text` (a region/string already known to be
/// multibyte) and collect the 1-based positions (offset by `base_pos`) of every
/// character that `charset_list` cannot encode, mirroring GNU's per-character
/// `char_encodable_p` loop in `Fcheck_coding_systems_region` /
/// `Funencodable_char_position`.  ASCII characters are always encodable when the
/// coding is `ascii_compatible` and are skipped.  Stops after `limit` hits.
fn scan_unencodable_positions(
    text: &[u8],
    repertoire: &CodingRepertoire,
    translation: &ResolvedTranslationTables,
    mode: SymbolMode,
    base_pos: i64,
    limit: usize,
) -> Vec<i64> {
    let mut positions = Vec::new();
    let mut byte = 0usize;
    let mut char_index = 0i64;
    while byte < text.len() {
        let (ch, len) = neovm_value::emacs_char::string_char(&text[byte..]);
        byte += len;
        let is_ascii = ch.code() < 0x80;
        let encodable = if is_ascii && repertoire.ascii_compatible {
            true
        } else {
            let translated = if translation.is_empty() {
                ch
            } else {
                EmacsChar::from_code(translation.translate_char(ch.code(), mode)).unwrap_or(ch)
            };
            repertoire.encodes(translated)
        };
        if !encodable {
            positions.push(base_pos + char_index);
            if positions.len() >= limit {
                break;
            }
        }
        char_index += 1;
    }
    positions
}

/// `(check-coding-systems-region START END CODING-SYSTEMS)` -- check whether
/// CODING-SYSTEMS can encode the region.  The ASCII/unibyte fast paths mirror
/// GNU `Fcheck_coding_systems_region`: they return nil before validating the
/// coding-system list.
#[doc(hidden)]
pub fn builtin_check_coding_systems_region<H: TextHost>(
    eval: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("check-coding-systems-region", &args, 3)?;

    // Resolve the region/string text plus the 1-based base position GNU reports
    // (0 for a string START).  GNU returns nil early for unibyte / pure-ASCII
    // text *before* touching the coding-system list.
    let (text, base_pos) = if args[0].is_string() {
        let string = args[0]
            .as_lisp_string()
            .expect("string checked above")
            .clone();
        if !args[0].string_is_multibyte() || string.as_bytes().is_ascii() {
            return Ok(Value::NIL);
        }
        (string, 0i64)
    } else {
        let start = marker_or_integer_position(&args[0])?;
        let end = marker_or_integer_position(&args[1])?;

        let buffer = eval
            .buffers()
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let buffer_start = 1;
        let buffer_end = buffer.total_char_len().get() as i64 + 1;
        if !(buffer_start <= start && start <= end && end <= buffer_end) {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![args[0], args[1]],
            ));
        }

        if !buffer.get_multibyte() {
            return Ok(Value::NIL);
        }
        let byte_range = EmacsByteRange::new(
            buffer.lisp_pos_to_full_buffer_emacs_byte_pos(LispCharPos1::new(start)),
            buffer.lisp_pos_to_full_buffer_emacs_byte_pos(LispCharPos1::new(end)),
        );
        let string = buffer.buffer_substring_lisp_string_range(byte_range);
        if string.as_bytes().is_ascii() {
            return Ok(Value::NIL);
        }
        (string, start)
    };

    // Validate the coding-system list (GNU `CODING_SYSTEM_SPEC` would signal
    // `coding-system-error` for a non-coding-system) before scanning.
    validate_coding_system_list_cars_for_non_ascii(
        eval.coding_systems(),
        args[2],
        eval.symbol_mode(),
    )?;

    // For each coding system, collect the positions of unencodable characters.
    // GNU builds the result preserving the input list order, with positions
    // ascending and only coding systems that have at least one unencodable
    // character included.
    let mut result_entries = Vec::new();
    let mut tail = args[2];
    while tail.is_cons() {
        let coding_system = tail.cons_car();
        tail = tail.cons_cdr();
        let Some(name) = coding_system.as_symbol_name(eval.symbol_mode()) else {
            continue;
        };
        let Some(repertoire) =
            CodingRepertoire::for_coding_system(eval.coding_systems(), name, eval.symbol_mode())
        else {
            continue;
        };
        let translation = ResolvedTranslationTables::resolve(eval, name, true);
        let positions = scan_unencodable_positions(
            text.as_bytes(),
            &repertoire,
            &translation,
            eval.symbol_mode(),
            base_pos,
            usize::MAX,
        );
        if !positions.is_empty() {
            let mut entry = vec![coding_system];
            entry.extend(positions.into_iter().map(Value::fixnum));
            result_entries.push(Value::list(entry));
        }
    }

    Ok(Value::list(result_entries))
}

/// `(unencodable-char-position START END CODING-SYSTEM &optional COUNT STRING)`
///
/// GNU `Funencodable_char_position` (src/coding.c): return the position of the
/// first character between START and END that CODING-SYSTEM cannot encode, or
/// nil if it encodes the whole region.  With COUNT non-nil, return a list of at
/// most COUNT such positions.  With STRING non-nil, START and END index STRING
/// (`substring`-style) and the returned positions are 0-based char indices.
#[doc(hidden)]
pub fn builtin_unencodable_char_position<H: TextHost>(
    eval: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    expect_min_args("unencodable-char-position", &args, 3)?;
    expect_max_args("unencodable-char-position", &args, 5)?;

    // GNU calls `setup_coding_system (Fcheck_coding_system (coding_system))`:
    // validate first (signalling on an unknown coding system), then short-circuit
    // for raw-text which encodes every byte verbatim.
    let coding_name = coding_symbol_name(&args[2], eval.symbol_mode())?;
    if !is_known_or_derived_coding_system(eval.coding_systems(), &coding_name) {
        return Err(signal(LispCondition::CodingSystemError, vec![args[2]]));
    }
    match classify_write_coding(eval.coding_systems(), &coding_name) {
        WriteCodingClass::RawText => return Ok(Value::NIL),
        WriteCodingClass::Selectable => {}
    }
    let Some(repertoire) = CodingRepertoire::for_coding_system(
        eval.coding_systems(),
        &coding_name,
        eval.symbol_mode(),
    ) else {
        return Ok(Value::NIL);
    };

    let string_arg = args.get(4).copied().unwrap_or(Value::NIL);
    let count = args.get(3).copied().unwrap_or(Value::NIL);

    // COUNT nil => find one (and return it bare via car); else a fixnat limit.
    let (limit, return_list) = if count.is_nil() {
        (1usize, false)
    } else {
        match count.kind() {
            ValueKind::Fixnum(n) if n >= 0 => (n as usize, true),
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("natnump"), count],
                ));
            }
        }
    };

    let (text, base_pos) = if !string_arg.is_nil() {
        let string = eval.lisp_string(string_arg).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), string_arg],
            )
        })?;
        let size = string.schars() as i64;
        let (from, to) = substring_char_bounds(string_arg, args[0], args[1], size)?;
        if !string_arg.string_is_multibyte() {
            return Ok(Value::NIL);
        }
        // Slice the [from, to) char range out of the string's Emacs bytes.
        let bytes = string_char_range_bytes(string.as_bytes(), from as usize, to as usize);
        (bytes, from)
    } else {
        let start_raw = marker_or_integer_position(&args[0])?;
        let end_raw = marker_or_integer_position(&args[1])?;
        let (start, end) = if start_raw <= end_raw {
            (start_raw, end_raw)
        } else {
            (end_raw, start_raw)
        };
        let buffer = eval
            .buffers()
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let buffer_end = buffer.total_char_len().get() as i64 + 1;
        if !(1 <= start && start <= end && end <= buffer_end) {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![args[0], args[1]],
            ));
        }
        if !buffer.get_multibyte() {
            return Ok(Value::NIL);
        }
        let byte_range = EmacsByteRange::new(
            buffer.lisp_pos_to_full_buffer_emacs_byte_pos(LispCharPos1::new(start)),
            buffer.lisp_pos_to_full_buffer_emacs_byte_pos(LispCharPos1::new(end)),
        );
        let string = buffer.buffer_substring_lisp_string_range(byte_range);
        // GNU returns nil for an ASCII-compatible coding when the region has no
        // multibyte characters (byte length == char length).
        if repertoire.ascii_compatible && string.as_bytes().is_ascii() {
            return Ok(Value::NIL);
        }
        (string.as_bytes().to_vec(), start)
    };

    let translation = ResolvedTranslationTables::resolve(eval, &coding_name, true);
    let positions = scan_unencodable_positions(
        &text,
        &repertoire,
        &translation,
        eval.symbol_mode(),
        base_pos,
        limit,
    );

    if return_list {
        Ok(Value::list(
            positions.into_iter().map(Value::fixnum).collect(),
        ))
    } else {
        Ok(positions
            .first()
            .map(|p| Value::fixnum(*p))
            .unwrap_or(Value::NIL))
    }
}

/// `substring`-style bounds for a string of `size` chars: nil START => 0, nil END
/// => size, negative indices count from the end; signals `args-out-of-range` when
/// the result is not `0 <= from <= to <= size`.
fn substring_char_bounds(
    array: Value,
    from: Value,
    to: Value,
    size: i64,
) -> Result<(i64, i64), Flow> {
    fn normalize(value: Value, default: i64, size: i64) -> Result<i64, Flow> {
        if value.is_nil() {
            return Ok(default);
        }
        let raw = match value.kind() {
            ValueKind::Fixnum(n) => n,
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("integerp"), value],
                ));
            }
        };
        Ok(if raw < 0 { raw + size } else { raw })
    }
    let from_idx = normalize(from, 0, size)?;
    let to_idx = normalize(to, size, size)?;
    if !(0 <= from_idx && from_idx <= to_idx && to_idx <= size) {
        return Err(signal(LispCondition::ArgsOutOfRange, vec![array, from, to]));
    }
    Ok((from_idx, to_idx))
}

/// The Emacs multibyte bytes of the `[from_char, to_char)` char slice of `bytes`.
fn string_char_range_bytes(bytes: &[u8], from_char: usize, to_char: usize) -> Vec<u8> {
    let mut byte = 0usize;
    let mut char_index = 0usize;
    let mut start_byte = bytes.len();
    let mut end_byte = bytes.len();
    while byte < bytes.len() {
        if char_index == from_char {
            start_byte = byte;
        }
        if char_index == to_char {
            end_byte = byte;
            break;
        }
        let (_, len) = neovm_value::emacs_char::string_char(&bytes[byte..]);
        byte += len;
        char_index += 1;
    }
    if char_index <= from_char {
        start_byte = bytes.len();
    }
    bytes[start_byte.min(end_byte)..end_byte].to_vec()
}

/// `(find-coding-system CODING-SYSTEM)` -- resolve CODING-SYSTEM to a known
/// canonical symbol, or return nil when unknown.
#[cfg(test)]
pub(crate) fn builtin_find_coding_system(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("find-coding-system", &args, 1)?;
    let name = coding_system_name(&args[0])?;
    if name == "nil" {
        return Ok(Value::NIL);
    }
    match mgr.resolve(&name) {
        Some(canonical) => Ok(Value::symbol(canonical)),
        None => Ok(Value::NIL),
    }
}

/// GNU `CHECK_CHARSET_GET_CHARSET` (`coding.c:11048`) reads the attribute
/// vector on this name. Two charsets may share an `:emacs-mule-id`, so the
/// stored key is that binding, not the first charset found with the id.
/// An unknown symbol stays as given.
fn captured_charset_symbol(symbol: SymId) -> SymId {
    use crate::emacs_core::charset::charset_defined_identity;
    charset_defined_identity(symbol).unwrap_or(symbol)
}

fn capture_charset_in_value(value: Value, mode: SymbolMode) -> Value {
    match value.as_symbol_id(mode) {
        Some(symbol) => Value::from_sym_id(captured_charset_symbol(symbol)),
        None => value,
    }
}

fn capture_iso2022_initial(value: Value, mode: SymbolMode) -> Value {
    let Some(slots) = value.as_vector_data() else {
        return value;
    };
    Value::vector(
        slots
            .iter()
            .map(|slot| capture_charset_in_value(slot, mode))
            .collect(),
    )
}

fn capture_iso2022_request(value: Value, mode: SymbolMode) -> Value {
    let Some(pairs) = neovm_value::value::list_to_vec(&value) else {
        return value;
    };
    Value::list(
        pairs
            .into_iter()
            .map(|pair| {
                Value::cons(
                    capture_charset_in_value(pair.cons_car(), mode),
                    pair.cons_cdr(),
                )
            })
            .collect(),
    )
}

/// `(define-coding-system-internal NAME MNEMONIC CODING-TYPE CHARSET-LIST
///    ASCII-COMPAT DECODE-TL ENCODE-TL POST-READ PRE-WRITE DEFAULT-CHAR
///    FOR-UNIBYTE PLIST EOL-TYPE &rest TYPE-SPECIFIC-ATTRS)`
///
/// Internal entry point for registering a coding system.
/// Called by the `define-coding-system` macro in mule.el with ≥13 positional args.
#[doc(hidden)]
pub fn builtin_define_coding_system_internal(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    // Direct callers with no variable store use GNU's batch default. The
    // eval builtin resolves the current `text-quoting-style` and calls the
    // styled variant below.
    builtin_define_coding_system_internal_with_quoting_style(
        mgr,
        args,
        mode,
        TextQuotingStyle::Curve,
    )
}

#[doc(hidden)]
pub fn builtin_define_coding_system_internal_with_quoting_style(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
    quoting_style: TextQuotingStyle,
) -> EvalResult {
    expect_min_args("define-coding-system-internal", &args, 13)?;

    // arg[0]: name (symbol)
    let name = coding_symbol_name_required(&args[0], mode)?;

    // arg[1]: mnemonic (char)
    let mnemonic = match args[1].kind() {
        ValueKind::Fixnum(c) => {
            neovm_value::emacs_char::character_code_to_rust_char(c).unwrap_or('?')
        }
        _ => '?',
    };

    // arg[2]: coding-type (symbol)
    let coding_type = args[2].as_symbol_id(mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[2]],
        )
    })?;

    // arg[3]: charset-list. GNU matches the symbols `iso-2022` and
    // `emacs-mule` before any charset lookup (`coding.c:11017-11031`), so an
    // alias of that name cannot swallow the marker. An explicit list stores
    // each name's own attribute vector (`coding.c:11041-11057`).
    let (charset_list, iso2022_full) =
        if let Some(id) = args[3].as_symbol_id(mode).filter(|_| !args[3].is_nil()) {
            let marker = resolve_sym(id);
            if marker == "iso-2022" || marker == "emacs-mule" {
                let coding_name = resolve_sym(coding_type);
                let marker_matches = (marker == "iso-2022" && coding_name == "iso-2022")
                    || (marker == "emacs-mule" && coding_name == "emacs-mule");
                if !marker_matches {
                    return Err(signal("error", vec![Value::string("Invalid charset-list")]));
                }
                (vec![id], marker == "iso-2022")
            } else {
                (vec![captured_charset_symbol(id)], false)
            }
        } else if let Some(items) = neovm_value::value::list_to_vec(&args[3]) {
            (
                explicit_charset_entries(&items, mode, resolve_sym(coding_type), quoting_style)?,
                false,
            )
        } else {
            (Vec::new(), false)
        };

    // GNU validates a shift-jis/big5 list's size and dimensions before the
    // coding system is registered (src/coding.c:11341-11392).
    validate_charset_coding_list(resolve_sym(coding_type), &charset_list)?;

    // arg[4]: ascii-compatible-p
    let ascii_compatible_p = args[4].is_truthy();

    // GNU coding.c:11071-11079 accepts a char-table/cons, otherwise
    // CHECK_SYMBOL. Keep the operand for any wrong-type signal.
    for translation_table in &args[5..7] {
        if !translation_table.is_char_table()
            && !translation_table.is_cons()
            && translation_table.as_symbol_id(mode).is_none()
        {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), *translation_table],
            ));
        }
    }

    // arg[7]: post-read-conversion (GNU `CHECK_SYMBOL`, coding.c:11083)
    let post_read_conversion = check_symbol_hook_arg(&args[7], mode)?;

    // arg[8]: pre-write-conversion (GNU `CHECK_SYMBOL`, coding.c:11087)
    let pre_write_conversion = check_symbol_hook_arg(&args[8], mode)?;

    // arg[9]: default-char (GNU `src/coding.c:11090-11096`: nil -> ' ', else CHECK_CHARACTER)
    let default_char = if args[9].is_nil() {
        Some(' ')
    } else if let ValueKind::Fixnum(c) = args[9].kind()
        && (0..=0x3F_FFFF).contains(&c)
    {
        char::from_u32(c as u32)
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), args[9]],
        ));
    };

    // arg[10]: for-unibyte
    let for_unibyte = args[10].is_truthy();

    // arg[11]: plist
    let mut properties = HashMap::new();
    if let Some(items) = neovm_value::value::list_to_vec(&args[11]) {
        let mut i = 0;
        while i + 1 < items.len() {
            if let Some(key) = items[i].as_symbol_id(mode) {
                properties.insert(key, items[i + 1]);
            }
            i += 2;
        }
    }

    // arg[12]: eol-type (symbol: unix/dos/mac, nil, or vector for auto-detect)
    let eol_type = if args[12].is_nil() || args[12].as_vector_data().is_some() {
        EolType::Undecided
    } else {
        EolType::from_specified_symbol_value(&args[12], mode)
            .ok_or_else(|| signal("error", vec![Value::string("Invalid eol-type")]))?
    };

    // Build the base coding system info.
    let mut info = CodingSystemInfo::new(&name, resolve_sym(coding_type), mnemonic, eol_type);
    info.ascii_compatible_p = ascii_compatible_p;
    info.charset_list = charset_list;
    info.post_read_conversion = post_read_conversion;
    info.pre_write_conversion = pre_write_conversion;
    info.default_char = default_char;
    info.for_unibyte = for_unibyte;
    info.properties = properties;
    info.int_properties
        .insert(DECODE_TRANSLATION_TABLE_KEY, args[5]);
    info.int_properties
        .insert(ENCODE_TRANSLATION_TABLE_KEY, args[6]);

    if matches!(resolve_sym(coding_type), "utf-8" | "utf-16") {
        let bom = mode.unwrap(args.get(13).copied().unwrap_or(Value::NIL));
        info.int_properties.insert(UTF_BOM_KEY_FIRST, bom);
    }

    if resolve_sym(coding_type) == "utf-16" {
        // GNU `src/coding.c:11219,11235-11241`: UTF-16 is never ASCII-compatible,
        // and `endian` defaults nil -> 'big.
        info.ascii_compatible_p = false;
        let endian = mode.unwrap(args.get(14).copied().unwrap_or(Value::NIL));
        let stored_endian = if endian.is_nil() {
            Value::symbol("big")
        } else {
            endian
        };
        info.int_properties.insert(UTF16_ENDIAN_KEY, stored_endian);
    }

    if resolve_sym(coding_type) == "undecided" {
        let flag = mode.unwrap(args.get(13).copied().unwrap_or(Value::NIL));
        info.int_properties.insert(
            UNDECIDED_KEY_INHIBIT_NULL,
            NullByteInhibition::from_definition(flag).into_stored(),
        );
        info.int_properties.insert(
            UNDECIDED_KEY_PREFER_UTF8,
            if mode
                .unwrap(args.get(15).copied().unwrap_or(Value::NIL))
                .is_truthy()
            {
                Value::T
            } else {
                Value::NIL
            },
        );
    }

    // Stash the verbatim plist (arg 11) so coding-system-plist can reproduce
    // GNU's stored plist order exactly: GNU prepends `:ascii-compatible-p` and
    // `:category` onto this list (which mule.el already led with :name and
    // :docstring). See `builtin_coding_system_plist`.
    if args.len() > 11 {
        info.int_properties.insert(PLIST_VERBATIM_KEY, args[11]);
    }

    // arg[13..17] (iso-2022 only): [initial-designation-vector, reg-usage,
    // request-alist, flags-bitmask].  Stash them so the ISO-2022 codec can read
    // the G0-G3 designations; see `iso2022_spec`.
    if resolve_sym(coding_type) == "iso-2022" && args.len() > 16 {
        info.int_properties
            .insert(ISO2022_KEY_INITIAL, capture_iso2022_initial(args[13], mode));
        info.int_properties.insert(ISO2022_KEY_REG_USAGE, args[14]);
        info.int_properties
            .insert(ISO2022_KEY_REQUEST, capture_iso2022_request(args[15], mode));
        info.int_properties.insert(ISO2022_KEY_FLAGS, args[16]);
        // coding.c:11020-11024 copies Viso for the symbol `iso-2022`.
        // coding.c:11064-11068 then marks every listed id safe, including a
        // 96-set whose reg-usage register is 4. The reg filter inside
        // `setup_iso_safe_charsets` does not run on this path.
        info.int_properties.insert(
            ISO2022_KEY_FULL,
            if iso2022_full { Value::T } else { Value::NIL },
        );
        let safe = iso2022_safe_charset_value(&info.charset_list, iso2022_full);
        info.int_properties.insert(ISO2022_KEY_SAFE_CHARSETS, safe);
        if iso2022_full {
            let members = crate::emacs_core::charset::charset_iso2022_members();
            crate::emacs_core::charset::iso2022_note_full_support(info.name, &members);
        }
    }

    // arg[13..16] (CCL only): decoder program, encoder program, and the
    // optional 256-entry byte-validity table. Keep the raw Lisp designators in
    // pdump-backed internal slots and expose them through `CclCodingSpec`.
    if resolve_sym(coding_type) == "ccl" && args.len() > 15 {
        info.int_properties.insert(CCL_KEY_DECODER, args[13]);
        info.int_properties.insert(CCL_KEY_ENCODER, args[14]);
        info.int_properties.insert(CCL_KEY_VALIDS, args[15]);
    }

    // GNU stores CODING_ATTR_ASCII_COMPAT at define time: the
    // :ascii-compatible-p argument (`src/coding.c:11070`) is then raised by
    // each coding type's own rule.  Snapshot the result for the types whose
    // rule reads the charset registry, so a later charset redefinition
    // cannot change an existing coding system's answer.
    if matches!(
        resolve_sym(coding_type),
        "charset" | "big5" | "shift-jis" | "iso-2022"
    ) {
        let iso_initial = info
            .int_properties
            .get(&ISO2022_KEY_INITIAL)
            .copied()
            .unwrap_or(Value::NIL);
        info.ascii_compatible_p = define_time_ascii_compat(&info, iso_initial, mode);
    }

    // Register the base coding system.
    let base_sym = info.name;
    mgr.register(info);

    // Mirror GNU `src/coding.c:11373,11396`: track the most recently defined
    // `shift-jis` and `big5` coding systems for `decode/encode-{sjis,big5}-char`.
    match resolve_sym(coding_type) {
        "shift-jis" => mgr.sjis_coding = Some(base_sym),
        "big5" => mgr.big5_coding = Some(base_sym),
        _ => {}
    }

    // Auto-create EOL variants (-unix, -dos, -mac) unless the eol_type
    // is already specific or the name already has an EOL suffix.
    if matches!(eol_type, EolType::Undecided) && EolType::from_suffix(&name).is_none() {
        for (suffix, et) in [
            ("-unix", EolType::Unix),
            ("-dos", EolType::Dos),
            ("-mac", EolType::Mac),
        ] {
            let variant_name = format!("{name}{suffix}");
            if !mgr.is_known(&variant_name) {
                let variant =
                    CodingSystemInfo::new(&variant_name, resolve_sym(coding_type), mnemonic, et);
                mgr.register(variant);
            }
        }
    }

    Ok(Value::NIL)
}

/// Extract a coding system name from a symbol argument, signaling on non-symbol.
fn coding_symbol_name_required(val: &Value, mode: SymbolMode) -> Result<String, Flow> {
    coding_symbol_name(val, mode)
}

/// `(define-coding-system-alias ALIAS CODING-SYSTEM)` -- register ALIAS for
/// CODING-SYSTEM and return nil.
#[doc(hidden)]
pub fn builtin_define_coding_system_alias(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    define_coding_system_alias_with_subsidiaries(mgr, args, mode)?;
    Ok(Value::NIL)
}

/// GNU `Fdefine_coding_system_alias` including its subsidiary propagation.
///
/// When CODING-SYSTEM's spec carries the subsidiary VECTOR (an undecided
/// base, the `make_subsidiaries` output stored at define time), GNU creates
/// `<alias>-unix`/`-dos`/`-mac` and recursively aliases each to the base's
/// corresponding subsidiary (`src/coding.c:11581-11610`). Returns the names
/// GNU publishes, in its creation order: the three subsidiaries, then the
/// alias itself.
#[doc(hidden)]
pub fn define_coding_system_alias_with_subsidiaries(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> Result<Vec<SymId>, Flow> {
    expect_args("define-coding-system-alias", &args, 2)?;

    let alias = coding_symbol_name(&args[0], mode)?;
    // GNU CHECK_CODING_SYSTEM_GET_SPEC preserves the raw NILP special case.
    if args[1].is_nil() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("coding-system-p"), args[1]],
        ));
    }
    let target = coding_symbol_name(&args[1], mode)?;

    let canonical = mgr.resolve(&target).ok_or_else(|| {
        signal(
            LispCondition::CodingSystemError,
            vec![coding_name_value(&target)],
        )
    })?;
    let canonical_name = resolve_sym(canonical);
    // GNU appends ALIAS to the shared spec's alias list before creating the
    // alias's subsidiaries.
    mgr.add_alias(&alias, canonical_name);

    let mut names = Vec::with_capacity(4);
    let has_subsidiaries = mgr
        .get(canonical_name)
        .is_some_and(|info| matches!(info.eol_type, EolType::Undecided));
    if has_subsidiaries {
        for suffix in ["-unix", "-dos", "-mac"] {
            let subsidiary_alias = format!("{alias}{suffix}");
            let subsidiary_target = format!("{canonical_name}{suffix}");
            // The base's variants are registered at define time. A base whose
            // own name already carries an EOL suffix deliberately has none,
            // so it has no subsidiary to alias.
            if mgr.resolve(&subsidiary_target).is_some() {
                mgr.add_alias(&subsidiary_alias, &subsidiary_target);
                names.push(intern(&subsidiary_alias));
            }
        }
    }
    names.push(intern(&alias));
    Ok(names)
}

/// `(set-coding-system-priority &rest CODING-SYSTEMS)` -- assign higher
/// priority to the categories of CODING-SYSTEMS, in order.  Mirrors GNU's
/// `Fset_coding_system_priority` (coding.c): the priority list has one entry
/// per detection *category*; the named coding systems' categories move to the
/// front (the first system seen for a category wins, later ones of the same
/// category are ignored), and the remaining categories keep their prior order.
/// A category is also rebound to the named coding system (GNU `setup_coding_system`).
#[doc(hidden)]
pub fn builtin_set_coding_system_priority(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    if args.is_empty() {
        return Ok(Value::NIL);
    }

    // Validate and resolve each argument to its category + the coding system
    // name to bind to that category (GNU `CHECK_CODING_SYSTEM_GET_SPEC`).
    let mut requested: Vec<(&'static str, SymId)> = Vec::with_capacity(args.len());
    for arg in &args {
        if arg.is_nil() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("coding-system-p"), Value::NIL],
            ));
        }
        let Some(name) = arg.as_symbol_name(mode).map(|s| s.to_string()) else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), *arg],
            ));
        };
        // Resolve through aliases / EOL variants; GNU prefers the base name.
        resolve_runtime_name(mgr, &name)
            .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![*arg]))?;
        let category = coding_category_of(mgr, &name, mode)
            .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![*arg]))?;
        // The category's live coding struct retains the requested coding,
        // including a fixed EOL. Only coding-system-priority-list projects
        // its base name (GNU coding.c:10904,10957).
        requested.push((category, intern(&name)));
    }

    // Determine, per priority entry, the category it currently occupies.
    let entry_categories: Vec<Option<&'static str>> = mgr
        .priority
        .iter()
        .map(|&sym| coding_category_of(mgr, resolve_sym(sym), mode))
        .collect();

    // Front part: requested categories, first occurrence wins (GNU `changed[]`).
    let mut fronted: HashSet<&'static str> = HashSet::with_capacity(requested.len());
    let mut reordered: Vec<SymId> = Vec::with_capacity(mgr.priority.len());
    for (category, bound) in &requested {
        if fronted.insert(category) {
            // GNU rebinds the category to the named system.
            reordered.push(*bound);
        }
    }

    // Tail: remaining priority entries in their prior order, skipping the ones
    // whose category was just fronted.
    for (idx, &sym) in mgr.priority.iter().enumerate() {
        match entry_categories[idx] {
            Some(cat) if fronted.contains(cat) => {}
            _ => reordered.push(sym),
        }
    }

    mgr.priority = reordered;
    Ok(Value::NIL)
}

/// Return the base (no-EOL) coding-system name that GNU would store in the
/// priority list for `name`, resolving aliases and EOL variants.
fn coding_system_base_name(mgr: &CodingSystemManager, name: &str) -> String {
    let resolved = resolve_runtime_name(mgr, name)
        .unwrap_or_else(|| normalize_coding_name_for_lookup(name).to_string());
    let base = strip_eol_suffix(&resolved);
    mgr.resolve(base)
        .map(|id| resolve_sym(id).to_string())
        .unwrap_or_else(|| base.to_string())
}

// ===========================================================================
// Coding-system detection (port of GNU coding.c `detect_coding_system` and the
// per-category detectors, for unibyte source bytes).
//
// `detect-coding-string`/`detect-coding-region` return the list of coding
// systems (one per detection category) that *could* have produced the bytes,
// ordered by priority.  The category result for given bytes is computed by
// running each category's byte-level detector and collecting found/rejected
// bits, exactly as GNU does.  See coding.c:8690 `detect_coding_system`.
// ===========================================================================

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// The 21 detection categories, in `enum coding_category` order (coding.c:476).
#[derive(Clone, Copy, PartialEq, Eq)]
enum CodingCat {
    Iso7,
    Iso7Tight,
    Iso81,
    Iso82,
    Iso7Else,
    Iso8Else,
    Utf8Auto,
    Utf8Nosig,
    Utf8Sig,
    Utf16Auto,
    Utf16Be,
    Utf16Le,
    Utf16BeNosig,
    Utf16LeNosig,
    Charset,
    Sjis,
    Big5,
    Ccl,
    EmacsMule,
    RawText,
    Undecided,
}

#[cfg(not(any(test, feature = "test-support")))]
const CODING_CAT_MAX: usize = 21;
#[cfg(any(test, feature = "test-support"))]
pub const CODING_CAT_MAX: usize = 21;
const CODING_CAT_RAW_TEXT: usize = CodingCat::RawText as usize;

/// Map a category symbol name (`:category` value) to the enum index.
fn coding_cat_index(category: &str) -> Option<usize> {
    Some(match category {
        "coding-category-iso-7" => CodingCat::Iso7 as usize,
        "coding-category-iso-7-tight" => CodingCat::Iso7Tight as usize,
        "coding-category-iso-8-1" => CodingCat::Iso81 as usize,
        "coding-category-iso-8-2" => CodingCat::Iso82 as usize,
        "coding-category-iso-7-else" => CodingCat::Iso7Else as usize,
        "coding-category-iso-8-else" => CodingCat::Iso8Else as usize,
        "coding-category-utf-8-auto" => CodingCat::Utf8Auto as usize,
        "coding-category-utf-8" => CodingCat::Utf8Nosig as usize,
        "coding-category-utf-8-sig" => CodingCat::Utf8Sig as usize,
        "coding-category-utf-16-auto" => CodingCat::Utf16Auto as usize,
        "coding-category-utf-16-be" => CodingCat::Utf16Be as usize,
        "coding-category-utf-16-le" => CodingCat::Utf16Le as usize,
        "coding-category-utf-16-be-nosig" => CodingCat::Utf16BeNosig as usize,
        "coding-category-utf-16-le-nosig" => CodingCat::Utf16LeNosig as usize,
        "coding-category-charset" => CodingCat::Charset as usize,
        "coding-category-sjis" => CodingCat::Sjis as usize,
        "coding-category-big5" => CodingCat::Big5 as usize,
        "coding-category-ccl" => CodingCat::Ccl as usize,
        "coding-category-emacs-mule" => CodingCat::EmacsMule as usize,
        "coding-category-raw-text" => CodingCat::RawText as usize,
        "coding-category-undecided" => CodingCat::Undecided as usize,
        _ => return None,
    })
}

/// Map a category enum index back to its category symbol name (inverse of
/// `coding_cat_index`).  Used to build `coding-category-list`.
fn coding_cat_name(cat: usize) -> Option<&'static str> {
    Some(match cat {
        x if x == CodingCat::Iso7 as usize => "coding-category-iso-7",
        x if x == CodingCat::Iso7Tight as usize => "coding-category-iso-7-tight",
        x if x == CodingCat::Iso81 as usize => "coding-category-iso-8-1",
        x if x == CodingCat::Iso82 as usize => "coding-category-iso-8-2",
        x if x == CodingCat::Iso7Else as usize => "coding-category-iso-7-else",
        x if x == CodingCat::Iso8Else as usize => "coding-category-iso-8-else",
        x if x == CodingCat::Utf8Auto as usize => "coding-category-utf-8-auto",
        x if x == CodingCat::Utf8Nosig as usize => "coding-category-utf-8",
        x if x == CodingCat::Utf8Sig as usize => "coding-category-utf-8-sig",
        x if x == CodingCat::Utf16Auto as usize => "coding-category-utf-16-auto",
        x if x == CodingCat::Utf16Be as usize => "coding-category-utf-16-be",
        x if x == CodingCat::Utf16Le as usize => "coding-category-utf-16-le",
        x if x == CodingCat::Utf16BeNosig as usize => "coding-category-utf-16-be-nosig",
        x if x == CodingCat::Utf16LeNosig as usize => "coding-category-utf-16-le-nosig",
        x if x == CodingCat::Charset as usize => "coding-category-charset",
        x if x == CodingCat::Sjis as usize => "coding-category-sjis",
        x if x == CodingCat::Big5 as usize => "coding-category-big5",
        x if x == CodingCat::Ccl as usize => "coding-category-ccl",
        x if x == CodingCat::EmacsMule as usize => "coding-category-emacs-mule",
        x if x == CodingCat::RawText as usize => "coding-category-raw-text",
        x if x == CodingCat::Undecided as usize => "coding-category-undecided",
        _ => return None,
    })
}

/// Build the value of the `coding-category-list` variable: all detection
/// categories (one per `enum coding_category`) ordered by the current
/// detection priority, mirroring GNU's `Vcoding_category_list`
/// (coding.c `Fset_coding_system_priority`).  The priority list stores coding
/// systems; we map each to its category (first occurrence wins) and append any
/// categories not represented, in enum order, so the result always covers all
/// `CODING_CAT_MAX` categories like GNU's fixed-size `coding_priorities` array.
#[doc(hidden)]
pub fn coding_category_priority_list(mgr: &CodingSystemManager, mode: SymbolMode) -> Vec<SymId> {
    let mut order: Vec<usize> = Vec::with_capacity(CODING_CAT_MAX);
    for &sym in &mgr.priority {
        if let Some(cat) =
            coding_category_of(mgr, resolve_sym(sym), mode).and_then(coding_cat_index)
            && !order.contains(&cat)
        {
            order.push(cat);
        }
    }
    insert_unbound_categories(&mut order);
    order
        .into_iter()
        .filter_map(|cat| coding_cat_name(cat).map(intern))
        .collect()
}

/// Insert every detection category missing from `order` (those with no bound
/// coding system, e.g. `coding-category-ccl`) so that `order` covers all
/// `CODING_CAT_MAX` categories.  GNU's fixed-size `coding_priorities` array
/// always carries every category (Fset_coding_system_priority); categories not
/// fronted by `set-coding-system-priority` keep their prior — i.e. `enum
/// coding_category` — order, forming an ascending run at the tail.  Insert each
/// missing category into that ascending tail just after the last entry with a
/// smaller enum index (scanning from the right so the fronted, non-ascending
/// prefix never captures it).  For the lone unbound `ccl` (index 17) this
/// yields GNU's tail `... big5 ccl undecided`.
fn insert_unbound_categories(order: &mut Vec<usize>) {
    for cat in 0..CODING_CAT_MAX {
        if order.contains(&cat) {
            continue;
        }
        let pos = order.iter().rposition(|&c| c < cat).map_or(0, |i| i + 1);
        order.insert(pos, cat);
    }
}

// Category bit-mask helpers (coding.c:504).
const fn cat_mask(c: CodingCat) -> u32 {
    1 << (c as u32)
}
const MASK_UTF_8: u32 =
    cat_mask(CodingCat::Utf8Auto) | cat_mask(CodingCat::Utf8Nosig) | cat_mask(CodingCat::Utf8Sig);
const MASK_UTF_16: u32 = cat_mask(CodingCat::Utf16Auto)
    | cat_mask(CodingCat::Utf16Be)
    | cat_mask(CodingCat::Utf16Le)
    | cat_mask(CodingCat::Utf16BeNosig)
    | cat_mask(CodingCat::Utf16LeNosig);
const MASK_ISO_7BIT: u32 = cat_mask(CodingCat::Iso7) | cat_mask(CodingCat::Iso7Tight);
const MASK_ISO_8BIT: u32 = cat_mask(CodingCat::Iso81) | cat_mask(CodingCat::Iso82);
const MASK_ISO_ELSE: u32 = cat_mask(CodingCat::Iso7Else) | cat_mask(CodingCat::Iso8Else);
const MASK_ISO: u32 = MASK_ISO_7BIT | MASK_ISO_8BIT | MASK_ISO_ELSE;
const MASK_ANY: u32 = MASK_ISO
    | MASK_UTF_8
    | MASK_UTF_16
    | cat_mask(CodingCat::Charset)
    | cat_mask(CodingCat::Sjis)
    | cat_mask(CodingCat::Big5)
    | cat_mask(CodingCat::Ccl)
    | cat_mask(CodingCat::EmacsMule);

/// Bookkeeping for the detectors (coding.c `struct coding_detection_info`).
#[derive(Default, Clone, Copy)]
struct DetectInfo {
    checked: u32,
    found: u32,
    rejected: u32,
}

/// `latin-extra-code-table` entry test (mule-conf.el sets 0x91-0x96).
fn latin_extra_code_p(c: u8) -> bool {
    matches!(c, 0x91..=0x96)
}

/// `emacs_mule_bytes[c]`: bytes consumed by an emacs-mule leading code
/// (coding.c:11725 + charset.c:1183).  Built from the charset registry's
/// emacs-mule ids; default 1.
fn emacs_mule_bytes(c: u8) -> i32 {
    // Private composition leading codes (charset.h:538).
    match c {
        0x9A | 0x9B => return 3,
        0x9C | 0x9D => return 4,
        _ => {}
    }
    super::charset::emacs_mule_leading_code_bytes(c).unwrap_or(1)
}

/// A source cursor implementing GNU's `ONE_MORE_BYTE` semantics (coding.c:633).
/// In unibyte mode every byte is yielded verbatim.  In multibyte mode an
/// eight-bit raw byte (stored as a 0xC0/0xC1 2-byte lead) is yielded as its
/// 0x80-0xFF value, and any other multibyte character is yielded *negated*
/// (the detectors treat negative codes specially).
struct DetectSrc<'a> {
    bytes: &'a [u8],
    pos: usize,
    multibytep: bool,
}

impl<'a> DetectSrc<'a> {
    fn new(bytes: &'a [u8], pos: usize, multibytep: bool) -> Self {
        Self {
            bytes,
            pos,
            multibytep,
        }
    }

    /// `ONE_MORE_BYTE`: return the next code, or `None` at end of source.
    fn next(&mut self) -> Option<i32> {
        if self.pos >= self.bytes.len() {
            return None;
        }
        let c = self.bytes[self.pos];
        self.pos += 1;
        if self.multibytep && (c & 0x80) != 0 {
            if (c & 0xFE) == 0xC0 {
                // Eight-bit raw byte: ((c & 1) << 6) | next.
                let next = self.bytes.get(self.pos).copied().unwrap_or(0);
                self.pos += 1;
                return Some(i32::from(((c & 1) << 6) | next));
            }
            // A genuine multibyte character: decode and negate.
            self.pos -= 1;
            let ch = neovm_value::emacs_char::string_char_advance(self.bytes, &mut self.pos);
            return Some(-(ch.code() as i32));
        }
        Some(i32::from(c))
    }

    /// Peek the raw byte at the current position without consuming it.  Only
    /// meaningful for the unibyte fast paths that inspect the next raw byte
    /// (e.g. CR/LF and the ISO-8-2 run length).
    fn peek_raw(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn at_end(&self) -> bool {
        self.pos >= self.bytes.len()
    }
}

/// GNU's `CODING_MODE_LAST_BLOCK` (src/coding.h:264-267) as a required
/// argument of detection: "the decoding/encoding routines treat the current
/// data as the last block of the whole text to be converted".
///
/// It is the one thing the bytes cannot tell a detector.  Four of GNU's
/// detectors end on `if (src_base < src && coding->mode & CODING_MODE_LAST_BLOCK)`
/// -- UTF-8 at src/coding.c:1215, `emacs-mule` at :1910, Shift-JIS at :4620 and
/// Big5 at :4667 -- and the conjunct is the whole difference between "these
/// bytes are not this coding system" and "this chunk stopped in the middle of a
/// character and the rest is coming".  Dropping it, which is what this port did
/// until DIVERGENCES.md entry 151, is invisible for a string or a region and
/// wrong for a subprocess, whose reads split wherever the kernel split them:
/// measured under GNU 31.0.90, a child writing `caf <c3>` and then `<a9> CR LF`
/// detects `utf-8` and holds the `<c3>` back, where
/// `(decode-coding-string "caf\303" 'undecided)` on the very same bytes answers
/// `iso-latin-1`.
///
/// A FIFTH detector reads the flag and does not end on that line:
/// `detect_coding_utf_16` spends it at the TOP of its body, on an odd byte count
/// (:1505-1511).  And a file is NOT a `Last` block, which entry 151's version of
/// this comment got wrong: `insert-file-contents` reaches `decode_coding_gap`,
/// which calls `detect_coding` at :7927-7928 and raises the flag only at :8009.
/// See DIVERGENCES.md entry 156 and `CodingEntry::detection_block`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SourceBlock {
    /// More bytes may follow: a subprocess read that is not the EOF read.  A
    /// trailing partial character is CARRYOVER, not evidence.
    More,
    /// The source is complete -- a string, a region, `call-process` output
    /// after the child exited, or a process at EOF -- so a trailing partial
    /// character really is malformed.  A FILE is not one of these; see
    /// `CodingEntry::detection_block`.
    Last,
}

impl SourceBlock {
    /// GNU's `coding->mode & CODING_MODE_LAST_BLOCK` as a bool, spelled out at
    /// the sites that test it so the C reads the same as the Rust.
    fn is_last(self) -> bool {
        matches!(self, Self::Last)
    }
}

/// Port of coding.c `detect_coding_utf_8`.
fn detect_utf_8(
    bytes: &[u8],
    head_ascii: usize,
    multibytep: bool,
    block: SourceBlock,
    di: &mut DetectInfo,
) -> bool {
    di.checked |= MASK_UTF_8;
    let nbytes = bytes.len();
    let mut nchars = head_ascii;
    let mut bom_found = false;
    let mut start = head_ascii;
    if start == 0 && start + 3 < nbytes && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF
    {
        bom_found = true;
        start += 3;
        nchars += 1;
    }
    let mut src = DetectSrc::new(bytes, start, multibytep);

    loop {
        let src_base = src.pos;
        let Some(c) = src.next() else {
            return detect_utf_8_no_more(nbytes, src_base, src.pos, bom_found, nchars, block, di);
        };
        if c < 0 || c < 0x80 {
            nchars += 1;
            if c == i32::from(b'\r') && src.peek_raw() == Some(b'\n') {
                src.pos += 1;
                nchars += 1;
            }
            continue;
        }
        // c is a positive 8-bit lead; read continuation octets as raw bytes.
        let c = c as u8;
        let Some(c1) = src.next() else {
            return detect_utf_8_no_more(nbytes, src_base, src.pos, bom_found, nchars, block, di);
        };
        if c1 < 0 || (c1 as u8 & 0xC0) != 0x80 {
            di.rejected |= MASK_UTF_8;
            return false;
        }
        if (c & 0xE0) == 0xC0 {
            nchars += 1;
            continue;
        }
        let Some(c2) = src.next() else {
            return detect_utf_8_no_more(nbytes, src_base, src.pos, bom_found, nchars, block, di);
        };
        if c2 < 0 || (c2 as u8 & 0xC0) != 0x80 {
            di.rejected |= MASK_UTF_8;
            return false;
        }
        if (c & 0xF0) == 0xE0 {
            nchars += 1;
            continue;
        }
        let Some(c3) = src.next() else {
            return detect_utf_8_no_more(nbytes, src_base, src.pos, bom_found, nchars, block, di);
        };
        if c3 < 0 || (c3 as u8 & 0xC0) != 0x80 {
            di.rejected |= MASK_UTF_8;
            return false;
        }
        if (c & 0xF8) == 0xF0 {
            nchars += 1;
            continue;
        }
        let Some(c4) = src.next() else {
            return detect_utf_8_no_more(nbytes, src_base, src.pos, bom_found, nchars, block, di);
        };
        if c4 < 0 || (c4 as u8 & 0xC0) != 0x80 {
            di.rejected |= MASK_UTF_8;
            return false;
        }
        // 5-octet leads are above MAX_MULTIBYTE_LEADING_CODE -> reject.
        di.rejected |= MASK_UTF_8;
        return false;
    }
}

/// The coding.c `no_more_source:` tail of `detect_coding_utf_8`, reached when
/// the source ends mid-character (`src_base < src`).
fn detect_utf_8_no_more(
    nbytes: usize,
    src_base: usize,
    src: usize,
    bom_found: bool,
    nchars: usize,
    block: SourceBlock,
    di: &mut DetectInfo,
) -> bool {
    // `if (src_base < src && coding->mode & CODING_MODE_LAST_BLOCK)`, :1215.
    if src_base < src && block.is_last() {
        di.rejected |= MASK_UTF_8;
        return false;
    }
    if bom_found {
        di.found |= MASK_UTF_8;
    } else {
        di.rejected |= cat_mask(CodingCat::Utf8Sig);
        if nchars < nbytes {
            di.found |= cat_mask(CodingCat::Utf8Auto) | cat_mask(CodingCat::Utf8Nosig);
        }
    }
    true
}

/// Port of coding.c `detect_coding_utf_16` (src/coding.c:1494).  Operates on raw
/// bytes (the macro `TWO_MORE_BYTES` skips heading multibyte characters, but
/// UTF-16 detection inspects the literal byte pairs).
///
/// BLOCK is `CODING_MODE_LAST_BLOCK`, and it is a REQUIRED argument for the same
/// reason it is required by the five detectors that spend it at
/// `no_more_source:`.  This one spends it at the TOP instead:
///
/// ```c
///   if (coding->mode & CODING_MODE_LAST_BLOCK
///       && (coding->src_chars & 1))
///     { detect_info->rejected |= CATEGORY_MASK_UTF_16; return 0; }
/// ```
///
/// (src/coding.c:1505-1511.)  That different position is why DIVERGENCES.md
/// entry 151 -- which found the conjunct missing at the `no_more_source:` sites
/// and fixed all five -- did not find it here.  An odd byte count refutes UTF-16
/// only when the source is COMPLETE; in a subprocess read it is an ordinary
/// chunk boundary.  Measured under GNU Emacs 31.0.90 on the five bytes
/// `FF FE 61 00 0D`: `(decode-coding-string ... 'undecided)` answers
/// `no-conversion` and keeps all five bytes, while a pipe delivering the same
/// five bytes answers `utf-16le-with-signature-mac` and produces `(97 10)`.
fn detect_utf_16(bytes: &[u8], src_chars: usize, block: SourceBlock, di: &mut DetectInfo) -> bool {
    di.checked |= MASK_UTF_16;
    if block.is_last() && src_chars & 1 != 0 {
        di.rejected |= MASK_UTF_16;
        return false;
    }
    if bytes.len() < 2 {
        // TWO_MORE_BYTES would hit no_more_source.
        return true;
    }
    let c1 = bytes[0];
    let c2 = bytes[1];
    if c1 == 0xFF && c2 == 0xFE {
        di.found |= cat_mask(CodingCat::Utf16Le) | cat_mask(CodingCat::Utf16Auto);
        di.rejected |= cat_mask(CodingCat::Utf16Be)
            | cat_mask(CodingCat::Utf16BeNosig)
            | cat_mask(CodingCat::Utf16LeNosig);
        return true;
    } else if c1 == 0xFE && c2 == 0xFF {
        di.found |= cat_mask(CodingCat::Utf16Be) | cat_mask(CodingCat::Utf16Auto);
        di.rejected |= cat_mask(CodingCat::Utf16Le)
            | cat_mask(CodingCat::Utf16BeNosig)
            | cat_mask(CodingCat::Utf16LeNosig);
        return true;
    }
    // Dispersion heuristic for the no-signature variants.
    let mut e = [false; 256];
    let mut o = [false; 256];
    let mut e_num = 1u32;
    let mut o_num = 1u32;
    e[c1 as usize] = true;
    o[c2 as usize] = true;
    di.rejected |= cat_mask(CodingCat::Utf16Auto)
        | cat_mask(CodingCat::Utf16Be)
        | cat_mask(CodingCat::Utf16Le);
    let mut i = 2;
    while (di.rejected & MASK_UTF_16) != MASK_UTF_16 {
        if i + 1 >= bytes.len() {
            break;
        }
        let c1 = bytes[i] as usize;
        let c2 = bytes[i + 1] as usize;
        i += 2;
        if !e[c1] {
            e[c1] = true;
            e_num += 1;
            if e_num >= 128 {
                di.rejected |= cat_mask(CodingCat::Utf16BeNosig);
            }
        }
        if !o[c2] {
            o[c2] = true;
            o_num += 1;
            if o_num >= 128 {
                di.rejected |= cat_mask(CodingCat::Utf16LeNosig);
            }
        }
    }
    true
}

/// The `no_more_source:` tail that `detect_coding_emacs_mule` (src/coding.c:1908),
/// `detect_coding_sjis` (:4618) and `detect_coding_big5` (:4665) share, spelled
/// ONCE.
///
/// In C the sharing is free: every `ONE_MORE_BYTE` in those loops is a `goto
/// no_more_source`, so the LAST_BLOCK conjunct guards the LEAD byte's
/// exhaustion and the TRAIL byte's alike.  Ported by hand it was not free, and
/// DIVERGENCES.md entry 151 -- which added the conjunct to these detectors --
/// added it only at the lead-byte site of each.  A source ending on a lone
/// valid lead byte therefore came back "this is Big5" where GNU says "this is
/// not", measured under GNU Emacs 31.0.90 on `hello caf <c3> <a9> world caf <c3>`:
///
/// ```elisp
/// (detect-coding-string "hello caf\303\251 world caf\303")
/// ;; GNU     => (iso-latin-1 emacs-mule in-is13194-devanagari chinese-iso-8bit
/// ;;             japanese-shift-jis iso-2022-8bit-ss2)
/// ;; Neomacs => (... japanese-shift-jis chinese-big5 iso-2022-8bit-ss2)
/// ```
///
/// SRC_BASE is GNU's `src_base`, assigned once per LOOP ITERATION at the top --
/// not once per byte read -- which is what makes `src_base < src` mean "the
/// source ran out in the middle of a character" at every site alike.
fn detector_no_more_source(
    cat: CodingCat,
    src_base: usize,
    src_pos: usize,
    found: u32,
    block: SourceBlock,
    di: &mut DetectInfo,
) -> bool {
    if src_base < src_pos && block.is_last() {
        di.rejected |= cat_mask(cat);
        return false;
    }
    di.found |= found;
    true
}

/// Port of coding.c `detect_coding_emacs_mule`.
fn detect_emacs_mule(
    bytes: &[u8],
    head_ascii: usize,
    multibytep: bool,
    block: SourceBlock,
    di: &mut DetectInfo,
) -> bool {
    di.checked |= cat_mask(CodingCat::EmacsMule);
    let mut src = DetectSrc::new(bytes, head_ascii, multibytep);
    let mut found = 0u32;
    loop {
        let src_base = src.pos;
        let Some(mut c) = src.next() else {
            return detector_no_more_source(
                CodingCat::EmacsMule,
                src_base,
                src.pos,
                found,
                block,
                di,
            );
        };
        if c < 0 {
            continue;
        }
        if c == 0x80 {
            // Perhaps the start of a composite character.
            loop {
                let src_start = src.pos;
                loop {
                    match src.next() {
                        None => {
                            return detector_no_more_source(
                                CodingCat::EmacsMule,
                                src_base,
                                src.pos,
                                found,
                                block,
                                di,
                            );
                        }
                        Some(v) => {
                            c = v;
                            if c < 0xA0 {
                                break;
                            }
                        }
                    }
                }
                if src.pos - 1 - src_start <= 4 {
                    di.rejected |= cat_mask(CodingCat::EmacsMule);
                    return false;
                }
                found = cat_mask(CodingCat::EmacsMule);
                if c == 0x80 {
                    continue;
                }
                break;
            }
        }
        if c < 0x80 {
            if c < 0x20 && (c == 0x1B || c == 0x0F || c == 0x0E) {
                di.rejected |= cat_mask(CodingCat::EmacsMule);
                return false;
            }
        } else {
            let mut more_bytes = emacs_mule_bytes(c as u8) - 1;
            while more_bytes > 0 {
                let before = src.pos;
                match src.next() {
                    None => {
                        // GNU's `ONE_MORE_BYTE` jumps to `no_more_source` here.
                        return detector_no_more_source(
                            CodingCat::EmacsMule,
                            src_base,
                            src.pos,
                            found,
                            block,
                            di,
                        );
                    }
                    Some(v) => {
                        c = v;
                        if c < 0xA0 {
                            src.pos = before; // unread the last byte
                            break;
                        }
                    }
                }
                more_bytes -= 1;
            }
            if more_bytes != 0 {
                di.rejected |= cat_mask(CodingCat::EmacsMule);
                return false;
            }
            found = cat_mask(CodingCat::EmacsMule);
        }
    }
}

/// Port of coding.c `detect_coding_sjis` (japanese-shift-jis has 2 charsets, so
/// the max first byte of a 2-byte code is 0xEF).
fn detect_sjis(
    bytes: &[u8],
    head_ascii: usize,
    multibytep: bool,
    block: SourceBlock,
    di: &mut DetectInfo,
) -> bool {
    di.checked |= cat_mask(CodingCat::Sjis);
    let max_first = 0xEF;
    let mut src = DetectSrc::new(bytes, head_ascii, multibytep);
    let mut found = 0u32;
    loop {
        let src_base = src.pos;
        let Some(c) = src.next() else {
            return detector_no_more_source(CodingCat::Sjis, src_base, src.pos, found, block, di);
        };
        if c < 0x80 {
            continue;
        }
        let c = c as u32;
        if (0x81..=0x9F).contains(&c) || (0xE0..=max_first).contains(&c) {
            let Some(c) = src.next() else {
                return detector_no_more_source(
                    CodingCat::Sjis,
                    src_base,
                    src.pos,
                    found,
                    block,
                    di,
                );
            };
            if c < 0x40 || c == 0x7F || c > 0xFC {
                di.rejected |= cat_mask(CodingCat::Sjis);
                return false;
            }
            found = cat_mask(CodingCat::Sjis);
        } else if (0xA0..0xE0).contains(&c) {
            found = cat_mask(CodingCat::Sjis);
        } else {
            di.rejected |= cat_mask(CodingCat::Sjis);
            return false;
        }
    }
}

/// Port of coding.c `detect_coding_big5`.
fn detect_big5(
    bytes: &[u8],
    head_ascii: usize,
    multibytep: bool,
    block: SourceBlock,
    di: &mut DetectInfo,
) -> bool {
    di.checked |= cat_mask(CodingCat::Big5);
    let mut src = DetectSrc::new(bytes, head_ascii, multibytep);
    let mut found = 0u32;
    loop {
        let src_base = src.pos;
        let Some(c) = src.next() else {
            return detector_no_more_source(CodingCat::Big5, src_base, src.pos, found, block, di);
        };
        if c < 0x80 {
            continue;
        }
        if c >= 0xA1 {
            let Some(c) = src.next() else {
                return detector_no_more_source(
                    CodingCat::Big5,
                    src_base,
                    src.pos,
                    found,
                    block,
                    di,
                );
            };
            if c < 0x40 || (0x7F..=0xA0).contains(&c) {
                return false;
            }
            found = cat_mask(CodingCat::Big5);
        } else {
            di.rejected |= cat_mask(CodingCat::Big5);
            return false;
        }
    }
}

/// ISO Latin codings restrict C1 bytes; other charset codings use their own
/// code space, including GBK lead bytes and Windows-1252 punctuation.
enum CharsetControlPolicy {
    CodeSpace,
    LatinExtra,
}

/// GNU's charset-valids entry: nil, one charset id, or an ordered id list.
enum CharsetLead {
    Invalid,
    Single(usize),
    Alternatives(Vec<usize>),
}

enum CharsetContinuation {
    Complete,
    Mismatch,
    Incomplete,
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
struct CharsetDetectionPlan {
    code_spaces: Vec<super::charset::CharsetCodeSpace>,
    leads: [CharsetLead; 256],
    ascii_compatible: bool,
    controls: CharsetControlPolicy,
}

impl CharsetDetectionPlan {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn for_coding_system(mgr: &CodingSystemManager, name: SymId, mode: SymbolMode) -> Option<Self> {
        let resolved = canonical_runtime_name(mgr, resolve_sym(name))?;
        let charsets = coding_system_charset_list_syms(mgr, &resolved, mode)?;
        let ascii_compatible = mgr.is_ascii_compatible(&resolved, mode);
        let mut code_spaces: Vec<_> = charsets
            .into_iter()
            .filter_map(super::charset::charset_code_space)
            .collect();
        // GNU's charset-valids candidates are stably ordered by dimension.
        code_spaces.sort_by_key(super::charset::CharsetCodeSpace::dimension);
        let leads = std::array::from_fn(|byte| {
            let mut candidates = code_spaces
                .iter()
                .enumerate()
                .filter_map(|(index, space)| space.accepts(0, byte as i32).then_some(index));
            let Some(first) = candidates.next() else {
                return CharsetLead::Invalid;
            };
            let Some(second) = candidates.next() else {
                return CharsetLead::Single(first);
            };
            CharsetLead::Alternatives([first, second].into_iter().chain(candidates).collect())
        });
        let controls = if resolved.starts_with("iso-latin-") || resolved.starts_with("iso-8859-") {
            CharsetControlPolicy::LatinExtra
        } else {
            CharsetControlPolicy::CodeSpace
        };
        Some(Self {
            code_spaces,
            leads,
            ascii_compatible,
            controls,
        })
    }

    fn continue_unit(
        &self,
        candidate: usize,
        src: &mut DetectSrc<'_>,
        index: &mut usize,
    ) -> CharsetContinuation {
        let space = &self.code_spaces[candidate];
        while *index < space.dimension() {
            let Some(trail) = src.next() else {
                return CharsetContinuation::Incomplete;
            };
            if !space.accepts(*index, trail) {
                return CharsetContinuation::Mismatch;
            }
            *index += 1;
        }
        CharsetContinuation::Complete
    }

    fn accepts_unit(&self, lead: u8, src: &mut DetectSrc<'_>) -> bool {
        let mut index = 1;
        match &self.leads[usize::from(lead)] {
            CharsetLead::Invalid => false,
            CharsetLead::Single(candidate) => matches!(
                self.continue_unit(*candidate, src, &mut index),
                CharsetContinuation::Complete
            ),
            CharsetLead::Alternatives(candidates) => {
                // GNU shares its cursor/index across candidates: no rewind on
                // mismatch. Exhausting the list succeeds, but a short source
                // rejects it. These distinctions are observable in Lisp.
                for &candidate in candidates {
                    match self.continue_unit(candidate, src, &mut index) {
                        CharsetContinuation::Complete => return true,
                        CharsetContinuation::Mismatch => {}
                        CharsetContinuation::Incomplete => return false,
                    }
                }
                true
            }
        }
    }
}

/// GNU `detect_coding_charset`: validate the currently bound coding's byte
/// grammar, not a startup default or whether its Unicode map has an entry.
fn detect_charset(
    plan: &CharsetDetectionPlan,
    bytes: &[u8],
    head_ascii: usize,
    multibytep: bool,
    di: &mut DetectInfo,
) -> bool {
    di.checked |= cat_mask(CodingCat::Charset);
    let mut src = DetectSrc::new(
        bytes,
        if plan.ascii_compatible { head_ascii } else { 0 },
        multibytep,
    );
    let mut found = 0u32;
    loop {
        let src_base = src.pos;
        let Some(c) = src.next() else {
            if src_base < src.pos {
                di.rejected |= cat_mask(CodingCat::Charset);
                return false;
            }
            di.found |= found;
            return true;
        };
        if c < 0 {
            continue;
        }
        let lead = u8::try_from(c).expect("byte source yielded a nonnegative byte");
        if matches!(plan.leads[usize::from(lead)], CharsetLead::Invalid) {
            di.rejected |= cat_mask(CodingCat::Charset);
            return false;
        }
        if c >= 0x80 {
            if c < 0xA0
                && matches!(plan.controls, CharsetControlPolicy::LatinExtra)
                && !latin_extra_code_p(lead)
            {
                di.rejected |= cat_mask(CodingCat::Charset);
                return false;
            }
            found = cat_mask(CodingCat::Charset);
        }
        if !plan.accepts_unit(lead, &mut src) {
            di.rejected |= cat_mask(CodingCat::Charset);
            return false;
        }
    }
}

/// A bare `1 << coding_category_iso_7` etc. for the four categories a valid
/// ISO-2022 *escape designation* can indicate (coding.c `CATEGORY_MASK_ISO_ESCAPE`).
const MASK_ISO_ESCAPE: u32 = cat_mask(CodingCat::Iso7)
    | cat_mask(CodingCat::Iso7Tight)
    | cat_mask(CodingCat::Iso7Else)
    | cat_mask(CodingCat::Iso8Else);

/// Validate an ISO-2022 charset designation final byte, mirroring GNU's
/// `iso_charset_table[dim][chars_96][final]` lookup in `detect_coding_iso_2022`.
/// Returns `true` when FINAL designates a known charset of the given dimension
/// and 94/96-char register (so GNU treats the designation as valid).
fn iso_2022_designation_known(final_byte: u8, dimension: i64, chars_96: bool) -> bool {
    super::charset::charset_by_iso_final(i64::from(final_byte), dimension, chars_96).is_some()
}

/// Record a valid ISO-2022 charset designation, mirroring the tail of GNU's
/// `detect_coding_iso_2022` ESC handling.  A valid designation rejects the
/// 8-bit categories (`CATEGORY_MASK_ISO_8BIT`) and is `found` for each of the
/// four escape-indicated categories whose coding system can safely encode the
/// designated charset.  GNU consults `SAFE_CHARSET_P` per category; the default
/// `iso-2022-7bit` / `iso-2022-7bit-tight` / `iso-2022-7bit-lock` /
/// `iso-2022-8bit-ss2` categories all accept the standard ISO-2022 charsets, so
/// every recognized designation marks all four found.
fn iso_designation_found(rejected: &mut u32, found: &mut u32) {
    *rejected |= MASK_ISO_8BIT;
    *found |= MASK_ISO_ESCAPE;
}

/// Port of coding.c `detect_coding_iso_2022`.  Handles both the escape-sequence
/// path (ESC designations / locking shifts), which is what `detect-coding-string`
/// exercises for 7-bit ISO-2022 input, and the GL/GR high-byte path used for
/// 8-bit input.
fn detect_iso_2022(bytes: &[u8], head_ascii: usize, multibytep: bool, di: &mut DetectInfo) -> bool {
    di.checked |= MASK_ISO;
    let mut src = DetectSrc::new(bytes, head_ascii, multibytep);
    let mut rejected = 0u32;
    let mut found = 0u32;
    while rejected != MASK_ISO {
        let Some(c) = src.next() else {
            // no_more_source
            di.rejected |= rejected;
            di.found |= found & !rejected;
            return true;
        };
        match c {
            // ISO_CODE_ESC: a designation or shift sequence.  GNU parses the
            // sequence rather than rejecting all of ISO_7BIT|ISO_8BIT.
            0x1B => {
                let Some(c) = src.next() else {
                    di.rejected |= rejected;
                    di.found |= found & !rejected;
                    return true;
                };
                if c == i32::from(b'N') || c == i32::from(b'O') {
                    // ESC N / ESC O: SS2 / SS3.
                    rejected |= MASK_ISO_7BIT | MASK_ISO_8BIT;
                } else if c == i32::from(b'1') {
                    // End of composition.
                    found |= MASK_ISO;
                } else if (i32::from(b'0')..=i32::from(b'4')).contains(&c) {
                    // ESC <Fp>: start/end composition -- no effect on masks.
                } else if (i32::from(b'(')..=i32::from(b'/')).contains(&c) {
                    // Designation sequence for a charset of dimension 1.
                    let chars_96 = c >= i32::from(b',');
                    match src.next() {
                        None => {
                            di.rejected |= rejected;
                            di.found |= found & !rejected;
                            return true;
                        }
                        Some(c1) => {
                            if c1 < i32::from(b' ')
                                || c1 >= 0x80
                                || !iso_2022_designation_known(c1 as u8, 1, chars_96)
                            {
                                // Invalid designation; just ignore (reject 7bit
                                // categories only when the final byte is 8-bit).
                                if c1 >= 0x80 {
                                    rejected |= MASK_ISO_7BIT | cat_mask(CodingCat::Iso7Else);
                                }
                            } else {
                                iso_designation_found(&mut rejected, &mut found);
                            }
                        }
                    }
                } else if c == i32::from(b'$') {
                    // Designation sequence for a charset of dimension 2.
                    match src.next() {
                        None => {
                            di.rejected |= rejected;
                            di.found |= found & !rejected;
                            return true;
                        }
                        Some(c) => {
                            let valid = if (i32::from(b'@')..=i32::from(b'B')).contains(&c) {
                                // JISX0208.1978, GB2312, or JISX0208.
                                iso_2022_designation_known(c as u8, 2, false)
                            } else if (i32::from(b'(')..=i32::from(b'/')).contains(&c) {
                                let chars_96 = c >= i32::from(b',');
                                match src.next() {
                                    None => {
                                        di.rejected |= rejected;
                                        di.found |= found & !rejected;
                                        return true;
                                    }
                                    Some(c1) => {
                                        if c1 < i32::from(b' ')
                                            || c1 >= 0x80
                                            || !iso_2022_designation_known(c1 as u8, 2, chars_96)
                                        {
                                            if c1 >= 0x80 {
                                                rejected |=
                                                    MASK_ISO_7BIT | cat_mask(CodingCat::Iso7Else);
                                            }
                                            false
                                        } else {
                                            true
                                        }
                                    }
                                }
                            } else {
                                if c >= 0x80 {
                                    rejected |= MASK_ISO_7BIT | cat_mask(CodingCat::Iso7Else);
                                }
                                false
                            };
                            if valid {
                                iso_designation_found(&mut rejected, &mut found);
                            }
                        }
                    }
                } else {
                    // Invalid escape sequence; just ignore it.
                    if c >= 0x80 {
                        rejected |= MASK_ISO_7BIT | cat_mask(CodingCat::Iso7Else);
                    }
                }
            }
            // ISO_CODE_SO / ISO_CODE_SI: locking shift out/in.
            0x0E | 0x0F => {
                rejected |= MASK_ISO_7BIT | MASK_ISO_8BIT;
            }
            _ => {
                if c < 0x80 {
                    // ASCII or a decoded multibyte char (c < 0): no effect.
                    continue;
                }
                let c = c as u32;
                rejected |= MASK_ISO_7BIT | cat_mask(CodingCat::Iso7Else);
                if c >= 0xA0 {
                    found |= cat_mask(CodingCat::Iso81);
                    if (rejected & cat_mask(CodingCat::Iso82)) == 0 {
                        let mut len = 1usize;
                        while let Some(cc) = src.peek_raw() {
                            if cc < 0xA0 {
                                break;
                            }
                            src.pos += 1;
                            len += 1;
                        }
                        if len & 1 != 0 && !src.at_end() {
                            rejected |= cat_mask(CodingCat::Iso82);
                        } else {
                            found |= cat_mask(CodingCat::Iso82);
                        }
                    }
                } else if !latin_extra_code_p(c as u8) {
                    rejected = MASK_ISO;
                } else {
                    rejected |= cat_mask(CodingCat::Iso81) | cat_mask(CodingCat::Iso82);
                }
            }
        }
    }
    di.rejected |= MASK_ISO;
    false
}

#[cfg(not(any(test, feature = "test-support")))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// GNU's two detection globals, `coding_priorities` and `coding_categories`
/// (src/coding.c:586, :590), coupled to the bound charset coding's byte grammar.
/// Reporting and decoding build the same runtime bindings before scanning.
struct CodingDetectionBindings {
    priorities: Vec<usize>,
    systems: [Option<SymId>; CODING_CAT_MAX],
    charset: Option<CharsetDetectionPlan>,
}
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// GNU's two detection globals, `coding_priorities` and `coding_categories`
/// (src/coding.c:586, :590), coupled to the bound charset coding's byte grammar.
/// Reporting and decoding build the same runtime bindings before scanning.
pub struct CodingDetectionBindings {
    pub(crate) priorities: Vec<usize>,
    // The whole struct exists only in test builds (struct-level cfg split);
    // its production twin keeps these fields private.
    pub(crate) systems: [Option<SymId>; CODING_CAT_MAX],
    pub(crate) charset: Option<CharsetDetectionPlan>,
}

fn coding_category_bindings(
    mgr: &CodingSystemManager,
    mode: SymbolMode,
) -> CodingDetectionBindings {
    let mut cat_system: [Option<SymId>; CODING_CAT_MAX] = [None; CODING_CAT_MAX];
    let mut priorities: Vec<usize> = Vec::with_capacity(CODING_CAT_MAX);
    for &sym in &mgr.priority {
        if let Some(cat) =
            coding_category_of(mgr, resolve_sym(sym), mode).and_then(coding_cat_index)
        {
            if cat_system[cat].is_none() {
                cat_system[cat] = Some(sym);
            }
            priorities.push(cat);
        }
    }
    // Append any categories not represented in the priority list, in enum order
    // (so the priority walk covers all categories like GNU's fixed-size array).
    for cat in 0..CODING_CAT_MAX {
        if !priorities.contains(&cat) {
            priorities.push(cat);
        }
    }
    let charset = cat_system[CodingCat::Charset as usize]
        .and_then(|name| CharsetDetectionPlan::for_coding_system(mgr, name, mode));
    CodingDetectionBindings {
        priorities,
        systems: cat_system,
        charset,
    }
}

/// Report the possible codings of original Emacs text, retaining its byte
/// interpretation and applying detected EOL subsidiaries as GNU does.
fn detect_coding_systems(
    mgr: &CodingSystemManager,
    text: &LispString,
    highest: bool,
    block: SourceBlock,
    mode: SymbolMode,
    inhibit_null: bool,
) -> Value {
    let bindings = coding_category_bindings(mgr, mode);
    let bytes = text.as_bytes();

    let detected = detect_categories(
        &bindings,
        bytes,
        text.schars(),
        text.is_multibyte(),
        highest,
        block,
        inhibit_null,
    );

    // GNU `detect_coding_system` finishes by detecting the end-of-line format
    // (src/coding.c:8932) and rewriting every result coding system whose
    // eol_type is still a subsidiary VECTOR (e.g. `undecided`) to its detected
    // `-unix`/`-dos`/`-mac` variant.  Apply the same here so an all-ASCII string
    // with CRLF/CR terminators reports `undecided-dos` / `undecided-mac` rather
    // than the bare `undecided`.
    apply_detected_eol(mgr, detected, bytes, highest)
}

/// The coding system a DECODE of raw BYTES re-bases itself to: GNU
/// `detect_coding` (src/coding.c:6502), the detector `decode_coding_object`
/// runs, NOT the one `detect-coding-string` reports.
///
/// The two are separate functions in GNU and are separate functions here, for
/// the reason [`scan_undecided`] records: their tails disagree about a null
/// byte, and a decode that borrowed the reporting tail answered
/// `no-conversion` for every UTF-16 signature.  They cannot be confused for one
/// another by accident any more, because they no longer have the same result
/// type: this one distinguishes decoder replacement, category-identity-only
/// change, and an unchanged setup; the reporting one answers a Lisp list.
///
/// The result distinguishes full setup from a category-id change that retains
/// the original decoder. EOL resolution belongs to the contextual decode after
/// character conversion, so this result preserves the target's original EOL.
pub(crate) fn detect_highest_coding_system_for_unibyte_bytes(
    mgr: &CodingSystemManager,
    bytes: &[u8],
    block: SourceBlock,
    mode: SymbolMode,
    inhibit_null: bool,
    prefer_utf_8: bool,
) -> DetectedBase {
    let bindings = coding_category_bindings(mgr, mode);
    let scan = scan_undecided(
        &bindings,
        bytes,
        bytes.len(),
        false,
        block,
        if prefer_utf_8 {
            WalkStop::AtFirstFoundPreferUtf8
        } else {
            WalkStop::AtFirstFound
        },
        inhibit_null,
    );
    // A decoder resolves EOL after character conversion. Decorating the name
    // from raw bytes here loses whether its EOL was fixed by the definition.
    detect_coding_found(mgr, &bindings.priorities, &bindings.systems, &scan, mode)
}

/// GNU `EOL_SEEN_*` summary of the line terminators found in DATA.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DetectedEol {
    None,
    Lf,
    Crlf,
    Cr,
}

/// Port of GNU `detect_eol` (src/coding.c:6375) for the non-UTF-16 categories:
/// scan up to `MAX_EOL_CHECK_COUNT` line terminators and classify the file as
/// LF, CRLF, or CR, with the stray-^M tolerance GNU applies for DOS files.
fn detect_eol_seen(bytes: &[u8]) -> DetectedEol {
    const MAX_EOL_CHECK_COUNT: usize = 3;
    let mut eol_seen = DetectedEol::None;
    let mut total = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        i += 1;
        if c == b'\n' || c == b'\r' {
            let this_eol = if c == b'\n' {
                DetectedEol::Lf
            } else if i >= bytes.len() || bytes[i] != b'\n' {
                DetectedEol::Cr
            } else {
                i += 1;
                DetectedEol::Crlf
            };
            if eol_seen == DetectedEol::None {
                eol_seen = this_eol;
            } else if eol_seen != this_eol {
                if (eol_seen == DetectedEol::Cr && this_eol == DetectedEol::Crlf)
                    || (eol_seen == DetectedEol::Crlf && this_eol == DetectedEol::Cr)
                {
                    eol_seen = DetectedEol::Crlf;
                } else {
                    eol_seen = DetectedEol::Lf;
                    break;
                }
            }
            total += 1;
            if total == MAX_EOL_CHECK_COUNT {
                break;
            }
        }
    }
    eol_seen
}

/// Rewrite each detected coding system to its detected EOL subsidiary, mirroring
/// the tail of GNU `detect_coding_system`.  Only coding systems with an
/// undecided (vector) eol_type are rewritten; a coding system that already
/// carries a concrete EOL keeps its name.
fn apply_detected_eol(
    mgr: &CodingSystemManager,
    detected: Value,
    bytes: &[u8],
    highest: bool,
) -> Value {
    let eol_suffix = match detect_eol_seen(bytes) {
        DetectedEol::Lf => Some("-unix"),
        DetectedEol::Crlf => Some("-dos"),
        DetectedEol::Cr => Some("-mac"),
        DetectedEol::None => None,
    };
    let Some(eol_suffix) = eol_suffix else {
        return detected;
    };
    let rewrite = |sym: Value| -> Value {
        let Some(name) = sym.as_bare_symbol_name() else {
            return sym;
        };
        // A coding system that already names a concrete EOL is left untouched
        // (GNU rewrites only when `VECTORP (eol_type)`).
        if EolType::from_suffix(name).is_some() {
            return sym;
        }
        match mgr.canonical_name_for_detected_eol(name, eol_suffix) {
            Some(resolved) => coding_name_value(&resolved),
            None => sym,
        }
    };
    if highest {
        return rewrite(detected);
    }
    let Some(items) = neovm_value::value::list_to_vec(&detected) else {
        return detected;
    };
    Value::list(items.into_iter().map(rewrite).collect())
}

/// How the category priority walk selects or collects its detected categories.
///
/// GNU's two undecided detectors differ here and the difference is not
/// cosmetic: `detect_coding` always stops, because it wants ONE coding system
/// to become (src/coding.c:6642-6643, a `break` guarded only by
/// `detect_info.found & (1 << category)`); `detect_coding_system` stops only
/// under HIGHEST, because otherwise it has to run every detector to report the
/// whole list (src/coding.c:8818-8831).  It is a required argument so that a
/// new caller has to say which of the two it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WalkStop {
    /// GNU's unconditional `break`, and its `highest` one.
    AtFirstFound,
    /// Decode-time UTF-8 preference narrows the categories when UTF-8 accepts
    /// the source, then the same priority walk chooses their configured coding.
    AtFirstFoundPreferUtf8,
    /// GNU's `highest == 0`: keep going and collect every category's verdict.
    RunEveryDetector,
}

/// GNU `detect_coding`'s `found` (src/coding.c:6507, tested at :6743): what a
/// decode-time detection can answer.
///
/// `Unchanged` is GNU's nil, and it is a DIFFERENT statement from "the answer
/// is `undecided`": it says the detector declined to replace the coding system,
/// which is the normal outcome for text that is nothing but ASCII.  Keeping the
/// two apart in the type is what stops `undecided` -- a name whose whole meaning
/// is "this is not the coding system yet" -- from being returned as though it
/// were a detection result, the same lie entry 151 removed from
/// `ProcessOutputDecoding`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DetectedBase {
    /// `setup_coding_system (found, coding)` replaces the whole object
    /// (src/coding.c:6751).
    Rebase(SymId),
    /// The category walk changed `coding->id`, but nil `found` skipped setup.
    /// Its reported identity changes while the original decoder remains.
    IdentityOnly(SymId),
    /// `found` stayed nil: the decode keeps the coding system it was given.
    Unchanged,
}

/// GNU's detection state at the point where its two undecided detectors' result
/// rules diverge -- everything the two share, and nothing either decides.
struct UndecidedScan {
    di: DetectInfo,
    /// `null_byte_found` (src/coding.c:6523, :8702).  Both tails read it; they
    /// do NOT read it the same way, which is this entry's divergence.
    null_byte_found: bool,
    /// GNU's `category` / `this` where the priority walk broke -- the
    /// `i < coding_category_raw_text` test both tails make afterwards.  `None`
    /// is GNU's `i == coding_category_raw_text`: the walk ran to the end
    /// without settling on one.
    found_at: Option<usize>,
}

/// The half of GNU's undecided detection that is literally the same code in
/// both of its detectors: the ASCII / ISO-escape scan and the category priority
/// walk.
///
/// GNU has TWO undecided detectors, and they are different functions with
/// different answers -- not one function called twice:
///
/// * `detect_coding` (src/coding.c:6502) is the one a DECODE runs, through
///   `decode_coding_object`'s `if (CODING_REQUIRE_DETECTION (coding))`
///   (:8128-8129).  Its result is a coding system the decode then BECOMES
///   (`setup_coding_system (found, coding)`, :6751), and `found` may be nil,
///   which means "nothing re-bases this".
/// * `detect_coding_system` (src/coding.c:8686) is the one
///   `detect-coding-string` and `detect-coding-region` REPORT.  Its result is a
///   list, and it always has one.
///
/// Their scan loops (:6529-6594 and :8731-8773) and their priority walks
/// (:6622-6645 and :8801-8832) agree line for line.  Their TAILS do not, and
/// the difference is observable from Lisp -- both rows measured under GNU Emacs
/// 31.0.90:
///
/// ```elisp
/// (decode-coding-string "\377\376a\0\r\0\n\0" 'undecided)
/// ;; => "a\n", last-coding-system-used  utf-16le-with-signature-dos
/// (detect-coding-string "\377\376a\0\r\0\n\0" t)
/// ;; => no-conversion
/// ```
///
/// `detect_coding_system` forces `no-conversion` whenever a null byte was seen,
/// unconditionally (src/coding.c:8836-8842); `detect_coding` reaches that answer
/// only as a FALLBACK, after a priority walk that the null byte NARROWED to the
/// UTF-16 categories rather than closed (:6614-6618 narrowing, :6683-6684
/// fallback).
fn scan_undecided(
    bindings: &CodingDetectionBindings,
    bytes: &[u8],
    src_chars: usize,
    multibytep: bool,
    block: SourceBlock,
    stop: WalkStop,
    inhibit_null: bool,
) -> UndecidedScan {
    let priorities = &bindings.priorities;
    let cat_system = &bindings.systems;
    let mut di = DetectInfo::default();
    let mut null_byte_found = false;
    let mut eight_bit_found = false;
    let mut head_ascii = 0usize;

    // ASCII skip loop (coding.c:8732).  ISO escape early-detection runs the ISO
    // detector when an ESC/SI/SO appears before any 8-bit byte.
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if c & 0x80 != 0 {
            eight_bit_found = true;
            if null_byte_found {
                break;
            }
        } else if c < 0x20 {
            if (c == 0x1B || c == 0x0F || c == 0x0E) && di.checked == 0 {
                if detect_iso_2022(bytes, 0, multibytep, &mut di) {
                    if (di.rejected & cat_mask(CodingCat::Iso7Else)) == 0 {
                        i = bytes.len();
                        head_ascii = i;
                    }
                    di.rejected |= !(MASK_ISO_7BIT | MASK_ISO_ELSE);
                    break;
                }
            } else if c == 0 && !inhibit_null {
                null_byte_found = true;
                if eight_bit_found {
                    break;
                }
            }
            if !eight_bit_found {
                head_ascii += 1;
            }
        } else if !eight_bit_found {
            head_ascii += 1;
        }
        i += 1;
    }

    let mut found_at = None;
    if null_byte_found || eight_bit_found || head_ascii < bytes.len() || di.found != 0 {
        if head_ascii == bytes.len() {
            // "As all bytes are 7-bit, we can ignore non-ISO-2022 codings": no
            // detector runs, and the walk only looks for what the ISO escape
            // scan above already found (coding.c:6603-6612, :8781-8788).
            found_at = priorities
                .iter()
                .take(CODING_CAT_RAW_TEXT)
                .copied()
                .find(|&cat| di.found & (1 << cat) != 0);
        } else {
            if null_byte_found {
                // GNU NARROWS here, it does not decide (coding.c:6614-6618,
                // :8790-8794).  The four UTF-16 categories stay unchecked and
                // unrejected, and the walk below still runs -- which is how a
                // UTF-16 signature survives a source full of null bytes.  The
                // previous port stopped here and let the tail answer
                // `no-conversion`, which is `detect_coding_system`'s rule
                // applied to `detect_coding`'s door.
                di.checked |= !MASK_UTF_16;
                di.rejected |= !MASK_UTF_16;
            } else if stop == WalkStop::AtFirstFoundPreferUtf8
                && detect_utf_8(bytes, head_ascii, multibytep, block, &mut di)
            {
                // GNU prefers the UTF-8 categories, preserving their bound
                // coding systems and priority order (coding.c:6619-6624).
                di.checked |= !MASK_UTF_8;
                di.rejected |= !MASK_UTF_8;
            }
            // Run each category detector for the first `coding_category_raw_text`
            // PRIORITY POSITIONS (coding.c:6622 / :8801
            // `i < coding_category_raw_text`), skipping categories whose enum
            // value is >= raw_text (:6631 / :8813) and categories with no bound
            // coding system (:6626 / :8808).
            let scan = priorities.len().min(CODING_CAT_RAW_TEXT);
            for &cat in &priorities[..scan] {
                if cat_system[cat].is_none() {
                    di.rejected |= 1 << cat;
                    continue;
                }
                if cat >= CODING_CAT_RAW_TEXT {
                    continue;
                }
                let accepted = if di.checked & (1 << cat) != 0 {
                    // Already answered by an earlier detector; GNU does not run
                    // it again and treats the recorded verdict as its return
                    // value (coding.c:6632-6636, :8815-8820).
                    true
                } else if cat == CodingCat::Charset as usize {
                    match &bindings.charset {
                        Some(plan) => detect_charset(plan, bytes, head_ascii, multibytep, &mut di),
                        None => {
                            di.checked |= cat_mask(CodingCat::Charset);
                            di.rejected |= cat_mask(CodingCat::Charset);
                            false
                        }
                    }
                } else {
                    run_detector(
                        cat, bytes, head_ascii, src_chars, multibytep, block, &mut di,
                    )
                };
                if stop != WalkStop::RunEveryDetector && accepted && di.found & (1 << cat) != 0 {
                    found_at = Some(cat);
                    break;
                }
            }
        }
    }

    UndecidedScan {
        di,
        null_byte_found,
        found_at,
    }
}

/// GNU `detect_coding`'s result rule (src/coding.c:6647-6699): the coding system
/// a DECODE re-bases itself to.
fn detect_coding_found(
    mgr: &CodingSystemManager,
    priorities: &[usize],
    cat_system: &[Option<SymId>; CODING_CAT_MAX],
    scan: &UndecidedScan,
    mode: SymbolMode,
) -> DetectedBase {
    if let Some(cat) = scan.found_at {
        let Some(this) = cat_system[cat] else {
            return DetectedBase::Unchanged;
        };
        // The two "auto" categories do not answer with their own name.  Their
        // `:bom` attribute is a CONS of the two concrete coding systems the
        // signature chooses between, and `detect_coding` returns one of those
        // (src/coding.c:6649-6680); only a non-cons `:bom` falls back to the
        // category's own name.
        if cat == CodingCat::Utf8Auto as usize {
            let selected = match coding_bom_auto_pair(mgr, this, mode) {
                Some((sig, nosig)) => {
                    if scan.di.found & cat_mask(CodingCat::Utf8Sig) != 0 {
                        sig
                    } else {
                        nosig
                    }
                }
                None => this,
            };
            return if selected == intern("nil") {
                DetectedBase::IdentityOnly(this)
            } else {
                DetectedBase::Rebase(selected)
            };
        }
        if cat == CodingCat::Utf16Auto as usize {
            return match coding_bom_auto_pair(mgr, this, mode) {
                Some((le, be)) => {
                    if scan.di.found & cat_mask(CodingCat::Utf16Le) != 0 {
                        if le == intern("nil") {
                            DetectedBase::IdentityOnly(this)
                        } else {
                            DetectedBase::Rebase(le)
                        }
                    } else if scan.di.found & cat_mask(CodingCat::Utf16Be) != 0 {
                        if be == intern("nil") {
                            DetectedBase::IdentityOnly(this)
                        } else {
                            DetectedBase::Rebase(be)
                        }
                    } else {
                        // GNU's `found` stays nil: the cons was there and
                        // neither endianness was signalled.
                        DetectedBase::IdentityOnly(this)
                    }
                }
                None => DetectedBase::Rebase(this),
            };
        }
        return DetectedBase::Rebase(this);
    }
    if scan.null_byte_found {
        // The FALLBACK, not the rule (src/coding.c:6683-6684): reached only
        // because the UTF-16-narrowed walk above settled on nothing.
        return DetectedBase::Rebase(intern("no-conversion"));
    }
    if (scan.di.rejected & MASK_ANY) == MASK_ANY {
        // `found = Qraw_text` (src/coding.c:6686).  `detect_coding_system`
        // answers `no-conversion` for the same state (:8836-8842); with
        // `coding-category-raw-text` in the priority list neither is reachable,
        // because that category is never rejected and the clause below claims
        // it first.
        return DetectedBase::Rebase(intern("raw-text"));
    }
    if scan.di.rejected != 0 {
        // "the highest-priority category that was not rejected"
        // (src/coding.c:6687-6699).
        for &cat in priorities.iter().take(CODING_CAT_RAW_TEXT) {
            if scan.di.rejected & (1 << cat) == 0
                && let Some(sym) = cat_system[cat]
            {
                return DetectedBase::Rebase(sym);
            }
        }
    }
    DetectedBase::Unchanged
}

/// GNU's `AREF (CODING_ID_ATTRS (id), coding_attr_utf_bom)` when it is a CONS:
/// the pair `define-coding-system`'s `:bom` argument stores, e.g.
/// `(utf-16le-with-signature . utf-16be-with-signature)` for `utf-16`
/// (lisp/international/mule-conf.el:1463).  `None` is GNU's `! CONSP`.
fn coding_bom_auto_pair(
    mgr: &CodingSystemManager,
    name: SymId,
    mode: SymbolMode,
) -> Option<(SymId, SymId)> {
    let pair = match bom_auto_coding(mgr, resolve_sym(name))? {
        BomAutoCoding::Utf8 {
            signature,
            without_signature,
        } => (signature, without_signature),
        BomAutoCoding::Utf16 { little, big } => (little, big),
    };
    Some((pair.0.as_symbol_id(mode)?, pair.1.as_symbol_id(mode)?))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// The pure detection core for `detect-coding-string` / `detect-coding-region`:
/// GNU `detect_coding_system`'s result rule (src/coding.c:8836-8886) over the
/// shared scan.  Split out from `detect_coding_systems` so it can be
/// unit-tested against GNU's bindings without a fully-booted coding manager.
fn detect_categories(
    bindings: &CodingDetectionBindings,
    bytes: &[u8],
    src_chars: usize,
    multibytep: bool,
    highest: bool,
    block: SourceBlock,
    inhibit_null: bool,
) -> Value {
    let priorities = &bindings.priorities;
    let cat_system = &bindings.systems;
    let UndecidedScan {
        di,
        null_byte_found,
        found_at: _,
    } = scan_undecided(
        bindings,
        bytes,
        src_chars,
        multibytep,
        block,
        if highest {
            WalkStop::AtFirstFound
        } else {
            WalkStop::RunEveryDetector
        },
        inhibit_null,
    );

    // Result construction (coding.c:8838).
    let mut val: Vec<SymId> = Vec::new();
    if (di.rejected & MASK_ANY) == MASK_ANY || null_byte_found {
        // Binary / undetectable -> no-conversion.
        val.push(intern("no-conversion"));
    } else if di.rejected == 0 && di.found == 0 {
        val.push(intern("undecided"));
    } else {
        // The `highest == nil` branch (coding.c:8868), iterating the first
        // `coding_category_raw_text` PRIORITY POSITIONS (NOT filtered by the
        // category enum value -- so the coding system bound to e.g. the
        // raw-text category at a high priority position is included).
        let scan = priorities.len().min(CODING_CAT_RAW_TEXT);
        let mask = di.rejected | di.found;
        // Tail: GNU's first reverse loop overwrites `val = list1i(id)` for every
        // "neither rejected nor found" position with id >= 0, so the final tail
        // is the single highest-priority such category.
        let mut neither: Option<SymId> = None;
        for &cat in priorities[..scan].iter().rev() {
            if mask & (1 << cat) == 0
                && let Some(sym) = cat_system[cat]
            {
                neither = Some(sym);
            }
        }
        // Found categories, prepended in reverse -> priority order.
        let mut found_list: Vec<SymId> = Vec::new();
        for &cat in priorities[..scan].iter().rev() {
            if di.found & (1 << cat) != 0
                && let Some(sym) = cat_system[cat]
            {
                found_list.insert(0, sym);
            }
        }
        val = found_list;
        if let Some(sym) = neither {
            val.push(sym);
        }
    }

    if highest {
        return val
            .first()
            .map_or(Value::NIL, |&s| Value::symbol(resolve_sym(s)));
    }
    Value::list(
        val.into_iter()
            .map(|s| Value::symbol(resolve_sym(s)))
            .collect(),
    )
}

/// GNU's `(*(this->detector)) (coding, &detect_info)` (src/coding.c:6641,
/// :8827).  The RETURN VALUE is half of the walk's break condition -- GNU
/// requires the detector to return non-zero AND the category's `found` bit --
/// so it is returned here rather than dropped.
fn run_detector(
    cat: usize,
    bytes: &[u8],
    head_ascii: usize,
    src_chars: usize,
    multibytep: bool,
    block: SourceBlock,
    di: &mut DetectInfo,
) -> bool {
    if cat == CodingCat::Utf8Nosig as usize
        || cat == CodingCat::Utf8Auto as usize
        || cat == CodingCat::Utf8Sig as usize
    {
        detect_utf_8(bytes, head_ascii, multibytep, block, di)
    } else if (CodingCat::Utf16Auto as usize..=CodingCat::Utf16LeNosig as usize).contains(&cat) {
        detect_utf_16(bytes, src_chars, block, di)
    } else if cat == CodingCat::EmacsMule as usize {
        detect_emacs_mule(bytes, head_ascii, multibytep, block, di)
    } else if cat == CodingCat::Sjis as usize {
        detect_sjis(bytes, head_ascii, multibytep, block, di)
    } else if cat == CodingCat::Big5 as usize {
        detect_big5(bytes, head_ascii, multibytep, block, di)
    } else if (CodingCat::Iso7 as usize..=CodingCat::Iso8Else as usize).contains(&cat) {
        detect_iso_2022(bytes, head_ascii, multibytep, di)
    } else {
        // ccl has no byte-level detector; it stays unchecked.
        false
    }
}

/// `(detect-coding-string STRING &optional HIGHEST)` -- detect the coding
/// system(s) of STRING.  See `detect_coding_systems` (port of coding.c).
#[doc(hidden)]
pub fn builtin_detect_coding_string(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    detect_coding_string_with_null_policy(mgr, args, mode, false)
}

/// Detect with the evaluator's current dynamic NUL-inhibition binding.
pub fn builtin_detect_coding_string_in_context<H: TextHost>(
    ctx: &H,
    args: Vec<Value>,
) -> EvalResult {
    detect_coding_string_with_null_policy(
        ctx.coding_systems(),
        args,
        ctx.symbol_mode(),
        ctx.forwarded_variable_value(intern("inhibit-null-byte-detection"))
            .unwrap_or(Value::NIL)
            .is_truthy(),
    )
}

fn detect_coding_string_with_null_policy(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
    global: bool,
) -> EvalResult {
    expect_min_args("detect-coding-string", &args, 1)?;
    expect_max_args("detect-coding-string", &args, 2)?;
    let Some(s) = args[0].as_lisp_string() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    };
    let highest = args.get(1).is_some_and(|v| v.is_truthy());
    // A string is complete by construction, which is GNU setting
    // `CODING_MODE_LAST_BLOCK` in `Fdetect_coding_string` (src/coding.c:8716).
    Ok(detect_coding_systems(
        mgr,
        s,
        highest,
        SourceBlock::Last,
        mode,
        undecided_null_byte_inhibition(mgr, "undecided", global).unwrap_or(false),
    ))
}

/// `(detect-coding-region START END &optional HIGHEST)` -- detect the encoding
/// of a buffer region.
fn validate_detect_coding_region(buffers: &BufferManager, args: &[Value]) -> Result<(), Flow> {
    let start = neovm_edit::emacs_core::position::fix_position_with_buffers(buffers, &args[0])?;
    let end = neovm_edit::emacs_core::position::fix_position_with_buffers(buffers, &args[1])?;
    let (beg, end) = if end < start {
        (end, start)
    } else {
        (start, end)
    };
    let buf = buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let point_min = buf.point_min_lisp_char_pos().as_i64();
    let point_max = buf.point_max_lisp_char_pos().as_i64();
    if !(point_min <= beg && end <= point_max) {
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![Value::make_buffer(buf.id()), args[0], args[1]],
        ));
    }
    Ok(())
}

#[doc(hidden)]
pub fn builtin_detect_coding_region(
    mgr: &CodingSystemManager,
    buffers: &BufferManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    detect_coding_region_with_null_policy(mgr, buffers, args, mode, false)
}

/// Detect a region using the evaluator's current dynamic NUL-inhibition binding.
pub fn builtin_detect_coding_region_in_context<H: TextHost>(
    ctx: &H,
    args: Vec<Value>,
) -> EvalResult {
    detect_coding_region_with_null_policy(
        ctx.coding_systems(),
        ctx.buffers(),
        args,
        ctx.symbol_mode(),
        ctx.forwarded_variable_value(intern("inhibit-null-byte-detection"))
            .unwrap_or(Value::NIL)
            .is_truthy(),
    )
}

fn detect_coding_region_with_null_policy(
    mgr: &CodingSystemManager,
    buffers: &BufferManager,
    args: Vec<Value>,
    mode: SymbolMode,
    global: bool,
) -> EvalResult {
    expect_min_args("detect-coding-region", &args, 2)?;
    expect_max_args("detect-coding-region", &args, 3)?;
    validate_detect_coding_region(buffers, &args)?;
    let highest = args.get(2).is_some_and(|v| v.is_truthy());

    let start = neovm_edit::emacs_core::position::fix_position_with_buffers(buffers, &args[0])?;
    let end = neovm_edit::emacs_core::position::fix_position_with_buffers(buffers, &args[1])?;
    let (start, end) = if end < start {
        (end, start)
    } else {
        (start, end)
    };
    let buffer = buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let byte_range = EmacsByteRange::new(
        buffer.lisp_pos_to_full_buffer_emacs_byte_pos(LispCharPos1::new(start)),
        buffer.lisp_pos_to_full_buffer_emacs_byte_pos(LispCharPos1::new(end)),
    );
    let string = buffer.buffer_substring_lisp_string_range(byte_range);
    // Likewise `Fdetect_coding_region` (src/coding.c:8009).
    Ok(detect_coding_systems(
        mgr,
        &string,
        highest,
        SourceBlock::Last,
        mode,
        undecided_null_byte_inhibition(mgr, "undecided", global).unwrap_or(false),
    ))
}

/// `(keyboard-coding-system &optional TERMINAL)` -- return the current
/// keyboard coding system. The TERMINAL argument is ignored.
#[doc(hidden)]
pub fn builtin_keyboard_coding_system(mgr: &CodingSystemManager, args: Vec<Value>) -> EvalResult {
    expect_max_args("keyboard-coding-system", &args, 1)?;
    Ok(Value::symbol(mgr.keyboard_coding))
}

/// `(terminal-coding-system &optional TERMINAL)` -- return the current
/// terminal coding system. The TERMINAL argument is ignored.
#[doc(hidden)]
pub fn builtin_terminal_coding_system(mgr: &CodingSystemManager, args: Vec<Value>) -> EvalResult {
    expect_max_args("terminal-coding-system", &args, 1)?;
    Ok(Value::symbol(mgr.terminal_coding))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// `(set-keyboard-coding-system CODING-SYSTEM &optional TERMINAL)` -- set the
/// keyboard coding system. Raw TTY byte batches are decoded incrementally with
/// this coding system before entering the key-sequence translation maps.
pub(crate) fn builtin_set_keyboard_coding_system(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_min_args("set-keyboard-coding-system", &args, 1)?;
    expect_max_args("set-keyboard-coding-system", &args, 2)?;
    if args[0].is_nil() {
        mgr.keyboard_coding = intern("no-conversion");
        return Ok(Value::NIL);
    }
    let Some(name) = args[0].as_symbol_name(mode).map(|s| s.to_string()) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        ));
    };
    if !is_known_or_derived_coding_system(mgr, &name) {
        return Err(signal(LispCondition::CodingSystemError, vec![args[0]]));
    }
    let normalization_input =
        if matches!(EolType::from_suffix(&name), Some(EolType::Unix)) || name == "emacs-internal" {
            name.clone()
        } else {
            canonical_runtime_name(mgr, &name)
                .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?
        };
    let base = strip_eol_suffix(&normalization_input);
    if matches!(base, "utf-8-auto" | "prefer-utf-8") {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Unsuitable coding system for keyboard: {name}"
            ))],
        ));
    }
    if base == "undecided" {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Unsupported coding system for keyboard: {normalization_input}"
            ))],
        ));
    }
    let normalized = normalize_keyboard_coding_system(&normalization_input);
    mgr.keyboard_coding = intern(&normalized);
    Ok(Value::symbol(mgr.keyboard_coding))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// `(set-terminal-coding-system CODING-SYSTEM &optional TERMINAL)` -- set the
/// terminal coding system. Stub: records the value but has no functional effect.
pub(crate) fn builtin_set_terminal_coding_system(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_min_args("set-terminal-coding-system", &args, 1)?;
    expect_max_args("set-terminal-coding-system", &args, 3)?;
    if args[0].is_nil() {
        mgr.terminal_coding = intern("nil");
        return Ok(Value::NIL);
    }
    let Some(name) = args[0].as_symbol_name(mode).map(|s| s.to_string()) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        ));
    };
    if !is_known_or_derived_coding_system(mgr, &name) {
        return Err(signal(LispCondition::CodingSystemError, vec![args[0]]));
    }
    mgr.terminal_coding = intern(&name);
    Ok(Value::NIL)
}

/// `(set-keyboard-coding-system-internal CODING-SYSTEM &optional TERMINAL)` --
/// internal keyboard coding setter. Mirrors the surface validation but always
/// returns nil.
#[doc(hidden)]
pub fn builtin_set_keyboard_coding_system_internal(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_min_args("set-keyboard-coding-system-internal", &args, 1)?;
    expect_max_args("set-keyboard-coding-system-internal", &args, 2)?;
    let _ = builtin_set_keyboard_coding_system(mgr, args, mode)?;
    Ok(Value::NIL)
}

/// `(set-terminal-coding-system-internal CODING-SYSTEM &optional TERMINAL)` --
/// internal terminal coding setter.
#[doc(hidden)]
pub fn builtin_set_terminal_coding_system_internal(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_min_args("set-terminal-coding-system-internal", &args, 1)?;
    expect_max_args("set-terminal-coding-system-internal", &args, 2)?;
    let _ = builtin_set_terminal_coding_system(mgr, args, mode)?;
    Ok(Value::NIL)
}

/// `(set-safe-terminal-coding-system-internal CODING-SYSTEM)` -- internal safe
/// terminal coding setter.
#[doc(hidden)]
pub fn builtin_set_safe_terminal_coding_system_internal(
    mgr: &mut CodingSystemManager,
    args: Vec<Value>,
    mode: SymbolMode,
) -> EvalResult {
    expect_args("set-safe-terminal-coding-system-internal", &args, 1)?;
    let _ = builtin_set_terminal_coding_system(mgr, args, mode)?;
    Ok(Value::NIL)
}

/// `(text-quoting-style)` -- return the current effective text quoting style.
///
/// Mirrors GNU `Ftext_quoting_style` (`src/doc.c:652-678`):
///   - If `text-quoting-style' is `grave', `straight', or `curve', return it.
///   - If nil (the default), return `grave' when curved quotes cannot be
///     displayed, otherwise `curve' (`default_to_grave_quoting_style',
///     `src/doc.c:638-650`, reading `internal--text-quoting-flag' and the
///     standard display table's U+2018 entry).
///   - Any other value is treated as `curve'.
///   - Never returns nil.
#[doc(hidden)]
pub fn builtin_text_quoting_style<H: TextHost>(eval: &H, args: Vec<Value>) -> EvalResult {
    context_text_quoting_style(eval, args)
}

/// `(set-text-conversion-style STYLE &optional WHERE)` -- set conversion style.
/// NeoVM currently accepts all values and returns nil.
#[doc(hidden)]
pub fn builtin_set_text_conversion_style(args: Vec<Value>) -> EvalResult {
    expect_min_args("set-text-conversion-style", &args, 1)?;
    expect_max_args("set-text-conversion-style", &args, 2)?;
    Ok(Value::NIL)
}

/// `(coding-system-priority-list &optional HIGHESTP)` -- return the current
/// priority list of coding systems for detection. If HIGHESTP is non-nil,
/// return only the highest-priority system.
#[doc(hidden)]
pub fn builtin_coding_system_priority_list(
    mgr: &CodingSystemManager,
    args: Vec<Value>,
) -> EvalResult {
    expect_max_args("coding-system-priority-list", &args, 1)?;
    let highest_only = args.first().is_some_and(|v| v.is_truthy());
    if highest_only {
        // GNU `Fcoding_system_priority_list` returns the BARE base-name symbol
        // of the highest-priority category when HIGHESTP is non-nil
        // (`return CODING_ATTR_BASE_NAME (attrs)`), not a one-element list.
        if let Some(first) = mgr.priority.first() {
            Ok(coding_name_value(&coding_system_base_name(
                mgr,
                resolve_sym(*first),
            )))
        } else {
            Ok(Value::NIL)
        }
    } else {
        let items: Vec<Value> = mgr
            .priority
            .iter()
            .map(|id| coding_name_value(&coding_system_base_name(mgr, resolve_sym(*id))))
            .collect();
        Ok(Value::list(items))
    }
}

// ---------------------------------------------------------------------------
// Helper functions
// ---------------------------------------------------------------------------

/// Strip -unix, -dos, or -mac suffix from a coding system name.
fn strip_eol_suffix(name: &str) -> &str {
    for suffix in &["-unix", "-dos", "-mac"] {
        if let Some(base) = name.strip_suffix(suffix) {
            return base;
        }
    }
    name
}

fn normalize_coding_name_for_lookup(name: &str) -> &str {
    if name == "nil" { "no-conversion" } else { name }
}

fn display_base_name(base: &str) -> &str {
    match base {
        "latin-1" | "iso-8859-1" | "iso-latin-1" => "iso-latin-1",
        "latin-5" | "iso-8859-9" | "iso-latin-5" => "iso-latin-5",
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => "iso-latin-9",
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            "chinese-iso-8bit"
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => "chinese-big5",
        "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => "chinese-big5-hkscs",
        "gbk" | "cp936" | "windows-936" | "chinese-gbk" => "chinese-gbk",
        "gb18030" | "chinese-gb18030" => "chinese-gb18030",
        "ascii" | "us-ascii" => "us-ascii",
        "binary" | "no-conversion" | "nil" => "no-conversion",
        "emacs-internal" | "utf-8-emacs" => "utf-8-emacs",
        "mule-utf-8" => "utf-8",
        other => other,
    }
}

fn coding_type_for_base(base: &str) -> Option<&'static str> {
    match base {
        "utf-8"
        | "mule-utf-8"
        | "utf-8-auto"
        | "utf-8-with-signature"
        | "emacs-internal"
        | "utf-8-emacs" => Some("utf-8"),
        "latin-1" | "iso-8859-1" | "iso-latin-1" | "latin-5" | "iso-8859-9" | "iso-latin-5"
        | "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" | "ascii" | "us-ascii"
        | "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => Some("charset"),
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            Some("iso-2022")
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => Some("big5"),
        "gbk" | "cp936" | "windows-936" | "chinese-gbk" | "gb18030" | "chinese-gb18030" => {
            Some("charset")
        }
        "raw-text" | "binary" | "no-conversion" => Some("raw-text"),
        "undecided" | "prefer-utf-8" => Some("undecided"),
        _ => None,
    }
}

fn default_mnemonic_for_base(base: &str) -> Option<i64> {
    match base {
        "utf-8"
        | "mule-utf-8"
        | "utf-8-auto"
        | "utf-8-with-signature"
        | "emacs-internal"
        | "utf-8-emacs" => Some('U' as i64),
        "latin-1" | "iso-8859-1" | "iso-latin-1" => Some('1' as i64),
        "latin-5" | "iso-8859-9" | "iso-latin-5" => Some('9' as i64),
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => Some('0' as i64),
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            Some('c' as i64)
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" | "big5-hkscs" | "cn-big5-hkscs"
        | "chinese-big5-hkscs" => Some('B' as i64),
        "gbk" | "cp936" | "windows-936" | "chinese-gbk" | "gb18030" | "chinese-gb18030" => {
            Some('c' as i64)
        }
        "ascii" | "us-ascii" | "undecided" | "prefer-utf-8" => Some('-' as i64),
        "raw-text" => Some('t' as i64),
        "binary" | "no-conversion" => Some('=' as i64),
        _ => None,
    }
}

fn properties_bucket_base(base: &str) -> &str {
    match base {
        "latin-1" | "iso-8859-1" | "iso-latin-1" => "iso-latin-1",
        "latin-5" | "iso-8859-9" | "iso-latin-5" => "iso-latin-5",
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => "iso-latin-9",
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            "chinese-iso-8bit"
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => "chinese-big5",
        "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => "chinese-big5-hkscs",
        "gbk" | "cp936" | "windows-936" | "chinese-gbk" => "chinese-gbk",
        "gb18030" | "chinese-gb18030" => "chinese-gb18030",
        "ascii" | "us-ascii" => "us-ascii",
        "binary" | "no-conversion" | "nil" => "no-conversion",
        "emacs-internal" | "utf-8-emacs" => "utf-8-emacs",
        "mule-utf-8" => "utf-8",
        other => other,
    }
}

fn eol_vector_base(base: &str) -> &str {
    match base {
        "latin-1" | "iso-8859-1" | "iso-latin-1" => "iso-latin-1",
        "latin-5" | "iso-8859-9" | "iso-latin-5" => "iso-latin-5",
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => "iso-latin-9",
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            "chinese-iso-8bit"
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => "chinese-big5",
        "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => "chinese-big5-hkscs",
        "gbk" | "cp936" | "windows-936" | "chinese-gbk" => "chinese-gbk",
        "gb18030" | "chinese-gb18030" => "chinese-gb18030",
        "ascii" | "us-ascii" => "us-ascii",
        "mule-utf-8" => "utf-8",
        "emacs-internal" | "utf-8-emacs" => "utf-8-emacs",
        other => other,
    }
}

fn derive_coding_for_eol(base: &str, eol: i64) -> Option<String> {
    let suffix = match eol {
        0 => "-unix",
        1 => "-dos",
        2 => "-mac",
        _ => return None,
    };
    let derived = match base {
        "latin-1" | "iso-8859-1" | "iso-latin-1" => format!("iso-latin-1{suffix}"),
        "latin-5" | "iso-8859-9" | "iso-latin-5" => format!("iso-latin-5{suffix}"),
        "latin-0" | "latin-9" | "iso-8859-15" | "iso-latin-9" => {
            format!("iso-latin-9{suffix}")
        }
        "ascii" | "us-ascii" => format!("us-ascii{suffix}"),
        "cn-gb-2312" | "euc-china" | "euc-cn" | "cn-gb" | "gb2312" | "chinese-iso-8bit" => {
            format!("chinese-iso-8bit{suffix}")
        }
        "big5" | "cn-big5" | "cp950" | "chinese-big5" => format!("chinese-big5{suffix}"),
        "big5-hkscs" | "cn-big5-hkscs" | "chinese-big5-hkscs" => {
            format!("chinese-big5-hkscs{suffix}")
        }
        "gbk" | "cp936" | "windows-936" | "chinese-gbk" => format!("chinese-gbk{suffix}"),
        "gb18030" | "chinese-gb18030" => format!("chinese-gb18030{suffix}"),
        "mule-utf-8" | "utf-8" => format!("utf-8{suffix}"),
        "utf-8-auto" => format!("utf-8-auto{suffix}"),
        "utf-8-with-signature" => format!("utf-8-with-signature{suffix}"),
        "prefer-utf-8" => format!("prefer-utf-8{suffix}"),
        "undecided" => format!("undecided{suffix}"),
        "raw-text" => format!("raw-text{suffix}"),
        "utf-8-emacs" => format!("utf-8-emacs{suffix}"),
        "emacs-internal" => match eol {
            0 => "emacs-internal".to_string(),
            1 => "utf-8-emacs-dos".to_string(),
            2 => "utf-8-emacs-mac".to_string(),
            _ => unreachable!("validated above"),
        },
        "no-conversion" => {
            if eol == 0 {
                "no-conversion".to_string()
            } else {
                return None;
            }
        }
        "binary" => {
            if eol == 0 {
                "binary".to_string()
            } else {
                return None;
            }
        }
        // If `other` already carries an EOL suffix (e.g. utf-8-emacs-unix)
        // strip it first to avoid duplicating it (utf-8-emacs-unix-unix).
        // This can happen when the coding system was passed through a path
        // that retained the suffix before requesting a new EOL conversion,
        // or when the canonical name of a derived variant (which includes
        // the suffix) is used as the base for further derivation.
        other => {
            let base = strip_eol_suffix(other);
            format!("{base}{suffix}")
        }
    };
    Some(derived)
}

fn resolve_runtime_name(mgr: &CodingSystemManager, name: &str) -> Option<String> {
    let normalized = normalize_coding_name_for_lookup(name);
    if let Some(canonical) = mgr.resolve(normalized) {
        return Some(resolve_sym(canonical).to_string());
    }

    let eol = EolType::from_suffix(normalized)?;
    let base = strip_eol_suffix(normalized);
    let canonical_base = mgr.resolve(base)?;
    // GNU registers EOL-suffixed names only for coding systems whose
    // eol-type is undecided; stacking another suffix on a concrete-EOL base
    // (`utf-8-unix-dos`) is not a coding system at all (coding.c
    // `Fcoding_system_eol_type` requires CODING_SYSTEM_P).
    if mgr
        .get(resolve_sym(canonical_base))
        .is_some_and(|info| info.eol_type.specified_index().is_some())
    {
        return None;
    }
    let derived = derive_coding_for_eol(resolve_sym(canonical_base), eol.to_int())?;
    if mgr.resolve(&derived).is_some() && derived.ends_with(eol.suffix()) {
        Some(derived)
    } else {
        None
    }
}

fn canonical_runtime_name(mgr: &CodingSystemManager, name: &str) -> Option<String> {
    let normalized = normalize_coding_name_for_lookup(name);
    if let Some(eol) = EolType::from_suffix(normalized) {
        let base = strip_eol_suffix(normalized);
        let canonical_base = mgr.resolve(base)?;
        // As in `resolve_runtime_name`: a concrete-EOL base cannot take
        // another suffix.
        if mgr
            .get(resolve_sym(canonical_base))
            .is_some_and(|info| info.eol_type.specified_index().is_some())
        {
            return None;
        }
        let derived = derive_coding_for_eol(resolve_sym(canonical_base), eol.to_int())?;
        return mgr.resolve(&derived).map(|id| resolve_sym(id).to_string());
    }

    mgr.resolve(normalized)
        .map(|id| resolve_sym(id).to_string())
}

fn runtime_bucket_name(mgr: &CodingSystemManager, resolved_name: &str) -> Option<String> {
    let base = if EolType::from_suffix(resolved_name).is_some() {
        let stripped = strip_eol_suffix(resolved_name);
        let stripped_bucket = properties_bucket_base(stripped);
        let is_undecided_base = mgr
            .resolve(stripped_bucket)
            .and_then(|id| mgr.systems.get(&id))
            .is_some_and(|info| matches!(info.eol_type, EolType::Undecided));
        if is_undecided_base {
            stripped_bucket
        } else if mgr.is_known(resolved_name) {
            resolved_name
        } else {
            stripped_bucket
        }
    } else {
        properties_bucket_base(resolved_name)
    };
    let bucket_name = mgr
        .resolve(base)
        .map(|id| resolve_sym(id).to_string())
        .unwrap_or_else(|| base.to_string());
    if mgr.is_known(bucket_name.as_str()) {
        Some(bucket_name)
    } else {
        None
    }
}

fn coding_exclude_list(exclude: Option<Value>) -> Result<Option<Vec<Value>>, Flow> {
    match exclude {
        None => Ok(None),
        Some(value) if value.is_nil() => Ok(None),
        Some(value) => neovm_value::value::list_to_vec(&value)
            .map(Some)
            .ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("listp"), value],
                )
            }),
    }
}

/// Mirror GNU `EQ (XCAR (tail), CODING_ATTR_BASE_NAME (attrs))`
/// (`src/coding.c:9141`): true for canonical base coding systems (including
/// fixed-EOL bases), false for aliases and auto-generated `-unix`/`-dos`/`-mac`
/// subsidiaries of an `Undecided` base.
fn is_canonical_base_coding(mgr: &CodingSystemManager, sym: SymId) -> bool {
    if !mgr.systems.contains_key(&sym) || mgr.aliases.contains_key(&sym) {
        return false;
    }
    let name = resolve_sym(sym);
    if EolType::from_suffix(name).is_some() {
        let base = strip_eol_suffix(name);
        if let Some(base_id) = lookup_interned(base)
            && let Some(base_info) = mgr.systems.get(&base_id)
            && matches!(base_info.eol_type, EolType::Undecided)
        {
            return false;
        }
    }
    true
}

fn raw_coding_candidates(
    mgr: &CodingSystemManager,
    coding_system_list: Option<Value>,
    exclude: Option<&[Value]>,
    mode: SymbolMode,
) -> Vec<SymId> {
    let excluded: HashSet<SymId> = exclude
        .unwrap_or(&[])
        .iter()
        .filter_map(|value| value.as_symbol_id(mode))
        .collect();

    let mut candidates = Vec::new();
    match coding_system_list {
        Some(mut tail) => {
            // Walk GNU `Vcoding_system_list` in list order (`src/coding.c:9134-9147`).
            while tail.is_cons() {
                let entry = tail.cons_car();
                tail = tail.cons_cdr();
                let Some(sym) = entry.as_symbol_id(mode) else {
                    continue;
                };
                if !excluded.contains(&sym) && is_canonical_base_coding(mgr, sym) {
                    candidates.push(sym);
                }
            }
        }
        None => {
            // Deterministic fallback when called outside a Lisp evaluator:
            // walk `definition_order` newest-first, mirroring `Vcoding_system_list`.
            for &sym in mgr.definition_order.iter().rev() {
                if !excluded.contains(&sym) && is_canonical_base_coding(mgr, sym) {
                    candidates.push(sym);
                }
            }
        }
    }
    candidates
}

/// Safely represent the original Emacs characters, without a Unicode display
/// projection. LispString owns both the bytes and their multibyte interpretation.
fn safe_coding_systems_for_text_with_translator(
    mgr: &CodingSystemManager,
    coding_system_list: Option<Value>,
    text: &LispString,
    exclude: Option<Value>,
    mode: SymbolMode,
    mut translate_for_coding: impl FnMut(&str) -> ResolvedTranslationTables,
) -> Result<Value, Flow> {
    if !text.is_multibyte() || text.schars() == text.sbytes() {
        return Ok(Value::T);
    }

    let exclude = coding_exclude_list(exclude)?;
    // Each distinct character once, as GNU's work_table skips repeated codes.
    // Preserve charset-only and byte8 identities: neither is a Rust char.
    let mut chars: Vec<EmacsChar> = Vec::new();
    let mut byte = 0;
    while byte < text.sbytes() {
        let (code, len) = neovm_value::emacs_char::string_char(&text.as_bytes()[byte..]);
        byte += len;
        if code.code() >= 0x80 {
            chars.push(code);
        }
    }
    chars.sort_unstable();
    chars.dedup();
    let mut safe_codings = Vec::new();
    for sym in raw_coding_candidates(mgr, coding_system_list, exclude.as_deref(), mode) {
        let coding = resolve_sym(sym);
        let Some(repertoire) = CodingRepertoire::for_coding_system(mgr, coding, mode) else {
            continue;
        };
        let translation = translate_for_coding(coding);
        let encodable = if translation.is_empty() {
            chars.iter().all(|&ch| repertoire.encodes(ch))
        } else {
            chars.iter().all(|&ch| {
                let translated =
                    EmacsChar::from_code(translation.translate_char(ch.code(), mode)).unwrap_or(ch);
                repertoire.encodes(translated)
            })
        };
        if encodable {
            safe_codings.push(Value::from_sym_id(sym));
        }
    }
    safe_codings.push(Value::symbol("raw-text"));
    safe_codings.push(Value::symbol("no-conversion"));
    Ok(Value::list(safe_codings))
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn safe_coding_systems_for_text(
    mgr: &CodingSystemManager,
    coding_system_list: Option<Value>,
    text: &LispString,
    exclude: Option<Value>,
    mode: SymbolMode,
) -> Result<Value, Flow> {
    safe_coding_systems_for_text_with_translator(
        mgr,
        coding_system_list,
        text,
        exclude,
        mode,
        |_| ResolvedTranslationTables::empty(),
    )
}

fn marker_or_integer_position(value: &Value) -> Result<i64, Flow> {
    if value.is_marker() {
        return neovm_edit::emacs_core::marker::marker_position_as_int(value);
    }
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), *value],
        )),
    }
}

#[doc(hidden)]
pub fn builtin_find_coding_systems_region_internal<H: TextHost>(
    eval: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    expect_min_args("find-coding-systems-region-internal", &args, 2)?;
    expect_max_args("find-coding-systems-region-internal", &args, 3)?;

    let coding_system_list = eval.visible_variable_value_or_nil(intern("coding-system-list"));
    if let Some(text) = args[0].as_lisp_string() {
        return safe_coding_systems_for_text_with_translator(
            eval.coding_systems(),
            Some(coding_system_list),
            text,
            args.get(2).copied(),
            eval.symbol_mode(),
            |coding| ResolvedTranslationTables::resolve(eval, coding, true),
        );
    }

    let start = marker_or_integer_position(&args[0])?;
    let end = marker_or_integer_position(&args[1])?;

    let buffer = eval
        .buffers()
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    safe_coding_systems_for_region_with_translator(
        eval.coding_systems(),
        Some(coding_system_list),
        buffer,
        (start, end),
        &args,
        eval.symbol_mode(),
        |coding| ResolvedTranslationTables::resolve(eval, coding, true),
    )
}

/// The buffer branch of `find-coding-systems-region-internal`: START and END
/// are the resolved positions of `args[0]` and `args[1]`, which also form the
/// `args-out-of-range` data.
fn safe_coding_systems_for_region_with_translator(
    mgr: &CodingSystemManager,
    coding_system_list: Option<Value>,
    buffer: &Buffer,
    (start, end): (i64, i64),
    args: &[Value],
    mode: SymbolMode,
    translate_for_coding: impl FnMut(&str) -> ResolvedTranslationTables,
) -> Result<Value, Flow> {
    if !buffer.get_multibyte() {
        return Ok(Value::T);
    }

    let char_count = buffer.total_char_len().get() as i64;
    if !(1..=char_count + 1).contains(&start) || !(1..=char_count + 1).contains(&end) || start > end
    {
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![args[0], args[1]],
        ));
    }

    let byte_range = EmacsByteRange::new(
        buffer.lisp_pos_to_full_buffer_emacs_byte_pos(LispCharPos1::new(start)),
        buffer.lisp_pos_to_full_buffer_emacs_byte_pos(LispCharPos1::new(end)),
    );
    // Every non-ASCII character takes at least two bytes, so a region with as
    // many bytes as characters is ASCII: answer before copying it.
    if byte_range.len().get() as i64 == end - start {
        return Ok(Value::T);
    }
    let text = buffer.buffer_substring_lisp_string_range(byte_range);
    safe_coding_systems_for_text_with_translator(
        mgr,
        coding_system_list,
        &text,
        args.get(2).copied(),
        mode,
        translate_for_coding,
    )
}

#[cfg(any(test, feature = "test-support"))]
fn safe_coding_systems_for_region(
    mgr: &CodingSystemManager,
    coding_system_list: Option<Value>,
    buffer: &Buffer,
    (start, end): (i64, i64),
    args: &[Value],
    mode: SymbolMode,
) -> Result<Value, Flow> {
    safe_coding_systems_for_region_with_translator(
        mgr,
        coding_system_list,
        buffer,
        (start, end),
        args,
        mode,
        |_| ResolvedTranslationTables::empty(),
    )
}

// ===========================================================================
// Bootstrap variables
// ===========================================================================

/// Initialize coding-system-related variables that official Emacs sets
/// in C code (coding.c syms_of_coding).
pub fn register_bootstrap_vars<S: TextVariableStore>(vars: &mut S) {
    fn defvar_lisp<S: TextVariableStore>(vars: &mut S, name: &str, value: Value) {
        let obarray = vars.obarray();
        obarray.seed_value(name, value);
        obarray.make_special(name);
    }

    // latin-extra-code-table: 256-element nil vector (coding.c:12065).
    defvar_lisp(
        vars,
        "latin-extra-code-table",
        Value::vector(vec![Value::NIL; 256]),
    );

    // coding.c:11927 — DEFVAR_LISP (Vcoding_system_list)
    defvar_lisp(vars, "coding-system-list", Value::NIL);
    // coding.c:11930 — DEFVAR_LISP (Vcoding_system_alist)
    defvar_lisp(vars, "coding-system-alist", Value::NIL);
    // `syms_of_coding` defines these two coding systems in C before
    // `mule-conf.el` adds aliases and the rest of the language codings.
    // Bootstrap: the core caller constructed the store with no owner.
    record_coding_system_name(vars, intern("no-conversion"));
    for name in [
        "undecided-unix",
        "undecided-dos",
        "undecided-mac",
        "undecided",
    ] {
        record_coding_system_name(vars, intern(name));
    }
    // coding.c:11935 — DEFVAR_LISP (Vcoding_category_list)
    defvar_lisp(vars, "coding-category-list", Value::NIL);
    // coding.c:11941 — DEFVAR_LISP (Vcoding_system_for_read)
    defvar_lisp(vars, "coding-system-for-read", Value::NIL);
    // coding.c:11949 — DEFVAR_LISP (Vcoding_system_for_write)
    defvar_lisp(vars, "coding-system-for-write", Value::NIL);
    // coding.c:11956 — DEFVAR_LISP (Vlast_coding_system_used).
    vars.obarray().make_special("last-coding-system-used");
    // coding.c:11959 — DEFVAR_LISP (Vlast_code_conversion_error)
    defvar_lisp(vars, "last-code-conversion-error", Value::NIL);
    // coding.c:11999 — DEFVAR_LISP (Vlocale_coding_system)
    defvar_lisp(vars, "locale-coding-system", Value::NIL);
    // coding.c:12014 — DEFVAR_LISP (Veol_mnemonic_unix)
    defvar_lisp(vars, "eol-mnemonic-unix", Value::string(":"));
    // coding.c:12019 — DEFVAR_LISP (Veol_mnemonic_dos)
    defvar_lisp(vars, "eol-mnemonic-dos", Value::string("\\"));
    // coding.c:12024 — DEFVAR_LISP (Veol_mnemonic_mac)
    defvar_lisp(vars, "eol-mnemonic-mac", Value::string("/"));
    // coding.c:12029 — DEFVAR_LISP (Veol_mnemonic_undecided)
    defvar_lisp(vars, "eol-mnemonic-undecided", Value::string(":"));
    // coding.c:12036 — DEFVAR_LISP (Venable_character_translation)
    defvar_lisp(vars, "enable-character-translation", Value::T);
    // coding.c:12046 — DEFVAR_LISP (Vstandard_translation_table_for_decode)
    defvar_lisp(vars, "standard-translation-table-for-decode", Value::NIL);
    // coding.c:12050 — DEFVAR_LISP (Vstandard_translation_table_for_encode)
    defvar_lisp(vars, "standard-translation-table-for-encode", Value::NIL);
    // coding.c:12054 — DEFVAR_LISP (Vcharset_revision_table)
    defvar_lisp(vars, "charset-revision-table", Value::NIL);
    // coding.c:12072 — DEFVAR_LISP (Vselect_safe_coding_system_function)
    defvar_lisp(vars, "select-safe-coding-system-function", Value::NIL);
    // coding.c:12085 — DEFVAR_LISP (Vtranslation_table_for_input)
    defvar_lisp(vars, "translation-table-for-input", Value::NIL);
    // coding.c:11993 — DEFVAR_LISP (Vnetwork_coding_system_alist)
    defvar_lisp(vars, "network-coding-system-alist", Value::NIL);
    // coding.c:11996 — DEFVAR_LISP (Vprocess_coding_system_alist)
    defvar_lisp(vars, "process-coding-system-alist", Value::NIL);
    // coding.c:12008 — DEFVAR_LISP (Vfile_coding_system_alist)
    defvar_lisp(vars, "file-coding-system-alist", Value::NIL);

    let target_idx = intern("target-idx");
    for (operation, index) in [
        ("insert-file-contents", 0),
        ("write-region", 2),
        ("call-process", 0),
        ("call-process-region", 2),
        ("start-process", 2),
        ("open-network-stream", 3),
    ] {
        let _ = vars
            .obarray()
            .put_property_id(intern(operation), target_idx, Value::fixnum(index));
    }
}

// `set-buffer-file-coding-system' is not here.  GNU has no C version: it is
// `(defun set-buffer-file-coding-system (coding-system &optional force
// nomodify) ...)' at lisp/international/mule.el:1302, and its body does four
// things beyond the assignment -- `check-coding-system', `merge-coding-systems'
// when FORCE is nil, `buffer-file-coding-system-explicit', and
// `set-buffer-modified-p' unless NOMODIFY.  The Rust subr did the assignment
// and documented FORCE and NOMODIFY as "accepted for arity compatibility but
// currently ignored" (DIVERGENCES.md 152).

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
#[path = "tests/coding_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/allocation_test.rs"]
mod allocation_tests;

/// VIS write route (lead #1052): the priorities field stays pub(crate) for
/// this crate; the authority fence delegates here instead of touching it.
#[cfg(any(test, feature = "test-support"))]
impl CodingDetectionBindings {
    pub(crate) fn with_priorities_mut_for_test<R>(
        &mut self,
        f: impl FnOnce(&mut Vec<usize>) -> R,
    ) -> R {
        f(&mut self.priorities)
    }
}
