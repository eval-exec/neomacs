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

mod bootstrap;
pub(crate) mod codec_view;
pub(crate) mod read_detection;
use read_detection::{FileUtf8Eol, FileUtf8Evidence};
mod registry;
pub use codec_view::{BootstrapCodecRecipe, CodecBom, CodecEndian, SingleByteCodec};
use codec_view::{CodingAttrs, RegisteredCodingView};
use neovm_value::gc_trace::GcTrace;
pub use registry::{AliasList, FixedEol, RegisteredEol};
use registry::{AttrsId, CodingRegistry, SpecId};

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
#[cfg(any(test, feature = "test-support"))]
struct BuiltinCodingCatalog {
    names: FxHashSet<Box<str>>,
}

#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(BuiltinCodingCatalog: Send, Sync);

/// A construction-local snapshot of the literal default definitions. Name
/// atoms reached by an existing ID survive `unintern`; canonical name-to-ID
/// membership does not. Resolve only these detached owned names below.
#[cfg(any(test, feature = "test-support"))]
struct BuiltinCodingDescriptors {
    systems: FxHashMap<Box<str>, EolType>,
    aliases: FxHashMap<Box<str>, Box<str>>,
}

#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(BuiltinCodingDescriptors: Send, Sync);

#[cfg(any(test, feature = "test-support"))]
impl BuiltinCodingDescriptors {
    fn from_bootstrap(manager: &bootstrap::BootstrapDefinitions) -> Self {
        let mut descriptors = Self {
            systems: manager
                .systems
                .iter()
                .map(|info| (Box::<str>::from(resolve_sym(info.name)), info.eol_type))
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
        };
        descriptors.add_native_subsidiaries();
        descriptors
    }

    /// Mirror the native constructor's default binding surface using only
    /// owned names. Runtime definitions and identity remain World-local.
    fn add_native_subsidiaries(&mut self) {
        let undecided: Vec<_> = self
            .systems
            .iter()
            .filter(|(_, eol)| **eol == EolType::Undecided)
            .map(|(name, _)| name.clone())
            .collect();
        for name in undecided {
            for eol in [EolType::Unix, EolType::Dos, EolType::Mac] {
                let child = format!("{name}{}", eol.suffix());
                self.systems.entry(child.into_boxed_str()).or_insert(eol);
            }
        }
        let aliases: Vec<_> = self
            .aliases
            .iter()
            .map(|(alias, target)| (alias.clone(), target.clone()))
            .collect();
        for (alias, target) in aliases {
            if self.systems.get(target.as_ref()) != Some(&EolType::Undecided) {
                continue;
            }
            for eol in [EolType::Unix, EolType::Dos, EolType::Mac] {
                self.aliases.insert(
                    format!("{alias}{}", eol.suffix()).into_boxed_str(),
                    format!("{target}{}", eol.suffix()).into_boxed_str(),
                );
            }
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

#[cfg(any(test, feature = "test-support"))]
impl BuiltinCodingCatalog {
    fn from_default_manager() -> Self {
        let manager = bootstrap::BootstrapDefinitions::new();
        Self::from_bootstrap(&manager)
    }

    fn from_bootstrap(manager: &bootstrap::BootstrapDefinitions) -> Self {
        let descriptors = BuiltinCodingDescriptors::from_bootstrap(manager);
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
#[cfg(any(test, feature = "test-support"))]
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

#[cfg(test)]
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

    #[cfg(test)]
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

// GNU `using_utf8` (`src/emacs.c:414-436`): whether the C library locale's
// character set decodes UTF-8.
//
// `main` reads the environment into the locale (`setlocale (LC_ALL, "")`,
// `src/emacs.c:1653`) and snapshots this answer into `text_quoting_flag`
// (`src/emacs.c:1656`), which Lisp sees as
// `internal--text-quoting-flag` (`src/doc.c:735-736`).  The test is GNU's
// own: `mbrtowc` must decode U+0100 from its UTF-8 bytes (`src/emacs.c:431`).
//
// The answer is asked of a fresh `LC_CTYPE` locale object built from the
// environment rather than of the process-wide locale.  GNU has already called
// `setlocale` by this point, but changing this process's locale here would
// silently change every other C-library caller in this runtime; a fresh
// object reads the same environment without that side effect.  A locale the C
// library cannot provide makes `newlocale` fail, which is the state GNU's
// failed `setlocale` leaves in "C" as well (`src/emacs.c:1653-1656`).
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
    buf: Option<&neovm_edit::buffer::Buffer>,
    mode: SymbolMode,
) -> TextQuotingStyle {
    let var = vars
        .value_in_buffer(buf, intern("text-quoting-style"))
        .unwrap_or(Value::NIL);
    let flag = vars
        .value_in_buffer(buf, intern("internal--text-quoting-flag"))
        .unwrap_or(Value::NIL);
    let table = vars
        .value_in_buffer(buf, intern("standard-display-table"))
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
pub(crate) fn context_text_quoting_style<H: TextHost>(eval: &H, args: &[Value]) -> EvalResult {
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
/// Legacy Rust definition-DTO input. Actual Lisp definitions consume the
/// tail into PUBLIC_PLIST_KEY and retain no competing verbatim root.
const PLIST_VERBATIM_KEY: i64 = i64::MIN + 4;
/// Legacy Rust DTO put history, read only when materializing pending metadata.
/// Public `coding-system-put` mutates PUBLIC_PLIST_KEY directly.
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
/// One public Lisp object per shared attrs. Missing only for native recipes
/// that have not been requested under an owner yet.
const PUBLIC_PLIST_KEY: i64 = i64::MIN + 18;
/// Definition-time compiled attributes, independent of public list mutations.
const COMPILED_CATEGORY_KEY: i64 = i64::MIN + 19;
const COMPILED_DEFAULT_CHAR_KEY: i64 = i64::MIN + 20;
const COMPILED_ASCII_COMPAT_KEY: i64 = i64::MIN + 21;

fn definition_property(info: &impl CodingInfo, key: SymId) -> Option<Value> {
    let info = info.as_metadata();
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
        let bom = definition_property(&attrs, intern(":bom"))?;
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

/// The compiled-program designators and byte-validity table carried by a CCL
/// coding system. These are the three type-specific attributes GNU's
/// `define-coding-system` passes after the common coding attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CclCodingSpec {
    pub(crate) decoder: Value,
    pub(crate) encoder: Value,
    pub(crate) valids: Value,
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
#[derive(Clone, Debug, PartialEq, Eq)]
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
pub(crate) fn iso2022_spec(info: &impl CodingInfo, mode: SymbolMode) -> Option<Iso2022Spec> {
    let info = info.as_metadata();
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
        safe_charsets: stored_iso2022_safe_charsets(&info, mode),
        full_support: coding_is_iso2022_full_support(&info),
    })
}

/// `None` when the key was never stored. An empty vector is still `Some`:
/// that coding system listed no charset.
pub(crate) fn iso2022_spec_attrs(info: &CodingAttrs, mode: SymbolMode) -> Option<Iso2022Spec> {
    iso2022_spec(&info, mode)
}

fn stored_iso2022_safe_charsets(info: &impl CodingInfo, mode: SymbolMode) -> Option<Vec<SymId>> {
    let info = info.as_metadata();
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
    if coding_is_iso2022_full_support(&info) {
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
    fn new(
        name: &str,
        coding_type: &str,
        mnemonic: impl Into<EmacsChar>,
        eol_type: EolType,
    ) -> Self {
        Self {
            name: intern(name),
            coding_type: intern(coding_type),
            mnemonic: mnemonic.into(),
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

/// Transient scalar accessor answers. After mode-aware operand projection,
/// base/type/fixed-EOL depend only on the selected spec and attrs, not on
/// SymbolMode. Public plists are attrs-owned Lisp objects, never cache entries.
#[derive(Default)]
struct CodingLookupCache {
    base: FxHashMap<SymId, Value>,
    eol_type: FxHashMap<SymId, Value>,
    coding_type: FxHashMap<SymId, Value>,
}

/// An owned graph projection. Indices are fresh snapshot-local references,
/// never runtime handles; Values retain existing graph identity for the dump encoder.
#[derive(Clone, Debug)]
pub struct CodingAttrsSnapshot {
    pub base_name: SymId,
    pub coding_type: SymId,
    pub mnemonic: EmacsChar,
    pub ascii_compatible_p: bool,
    pub charset_list: Vec<SymId>,
    pub post_read_conversion: Option<SymId>,
    pub pre_write_conversion: Option<SymId>,
    pub default_char: Option<char>,
    pub for_unibyte: bool,
    pub properties: HashMap<SymId, Value>,
    pub int_properties: HashMap<i64, Value>,
    pub bootstrap_recipe: Option<BootstrapCodecRecipe>,
}
#[derive(Clone, Debug)]
pub struct CodingSpecSnapshot {
    pub attrs_index: usize,
    pub eol: RegisteredEol,
    pub aliases: AliasList,
}
#[derive(Clone, Debug)]
pub struct RegistrySnapshot {
    pub attrs: Vec<CodingAttrsSnapshot>,
    pub specs: Vec<CodingSpecSnapshot>,
    pub bindings: Vec<(SymId, usize)>,
    pub definition_order: Vec<SymId>,
    pub priority: Vec<SymId>,
    pub keyboard_coding: Option<SymId>,
    pub terminal_coding: Option<SymId>,
    pub sjis_coding: Option<SymId>,
    pub big5_coding: Option<SymId>,
}
impl From<&CodingAttrs> for CodingAttrsSnapshot {
    fn from(a: &CodingAttrs) -> Self {
        Self {
            base_name: a.base_name,
            coding_type: a.coding_type,
            mnemonic: a.mnemonic,
            ascii_compatible_p: a.ascii_compatible_p,
            charset_list: a.charset_list.clone(),
            post_read_conversion: a.post_read_conversion,
            pre_write_conversion: a.pre_write_conversion,
            default_char: a.default_char,
            for_unibyte: a.for_unibyte,
            properties: a.properties.clone(),
            int_properties: a.int_properties.clone(),
            bootstrap_recipe: a.bootstrap_recipe,
        }
    }
}
impl From<CodingAttrsSnapshot> for CodingAttrs {
    fn from(a: CodingAttrsSnapshot) -> Self {
        Self {
            base_name: a.base_name,
            coding_type: a.coding_type,
            mnemonic: a.mnemonic,
            ascii_compatible_p: a.ascii_compatible_p,
            charset_list: a.charset_list,
            post_read_conversion: a.post_read_conversion,
            pre_write_conversion: a.pre_write_conversion,
            default_char: a.default_char,
            for_unibyte: a.for_unibyte,
            properties: a.properties,
            int_properties: a.int_properties,
            bootstrap_recipe: a.bootstrap_recipe,
        }
    }
}

/// Borrowed projection for legacy metadata helpers; no DTO or Value graph cloning.
#[derive(Clone, Copy)]
pub struct CodingSystemMetadata<'a> {
    pub name: SymId,
    pub coding_type: SymId,
    pub mnemonic: EmacsChar,
    pub eol_type: EolType,
    pub ascii_compatible_p: bool,
    pub charset_list: &'a Vec<SymId>,
    pub post_read_conversion: Option<SymId>,
    pub pre_write_conversion: Option<SymId>,
    pub default_char: Option<char>,
    pub for_unibyte: bool,
    pub properties: &'a HashMap<SymId, Value>,
    pub int_properties: &'a HashMap<i64, Value>,
}
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) trait CodingInfo {
    fn as_metadata(&self) -> CodingSystemMetadata<'_>;
}
impl<T: CodingInfo + ?Sized> CodingInfo for &T {
    fn as_metadata(&self) -> CodingSystemMetadata<'_> {
        (**self).as_metadata()
    }
}
impl CodingInfo for CodingSystemMetadata<'_> {
    fn as_metadata(&self) -> CodingSystemMetadata<'_> {
        *self
    }
}
impl CodingInfo for CodingSystemInfo {
    fn as_metadata(&self) -> CodingSystemMetadata<'_> {
        CodingSystemMetadata {
            name: self.name,
            coding_type: self.coding_type,
            mnemonic: self.mnemonic,
            eol_type: self.eol_type,
            ascii_compatible_p: self.ascii_compatible_p,
            charset_list: &self.charset_list,
            post_read_conversion: self.post_read_conversion,
            pre_write_conversion: self.pre_write_conversion,
            default_char: self.default_char,
            for_unibyte: self.for_unibyte,
            properties: &self.properties,
            int_properties: &self.int_properties,
        }
    }
}
impl CodingAttrs {
    fn metadata(&self, eol_type: EolType) -> CodingSystemMetadata<'_> {
        CodingSystemMetadata {
            name: self.base_name,
            coding_type: self.coding_type,
            mnemonic: self.mnemonic,
            eol_type,
            ascii_compatible_p: self.ascii_compatible_p,
            charset_list: &self.charset_list,
            post_read_conversion: self.post_read_conversion,
            pre_write_conversion: self.pre_write_conversion,
            default_char: self.default_char,
            for_unibyte: self.for_unibyte,
            properties: &self.properties,
            int_properties: &self.int_properties,
        }
    }
}
impl CodingInfo for CodingAttrs {
    fn as_metadata(&self) -> CodingSystemMetadata<'_> {
        self.metadata(EolType::Undecided)
    }
}

pub struct CodingSystemEdit<'a> {
    registry: &'a mut CodingRegistry<CodingAttrs>,
    attrs_id: AttrsId,
    original_eol: EolType,
    info: CodingSystemInfo,
}
impl std::ops::Deref for CodingSystemEdit<'_> {
    type Target = CodingSystemInfo;
    fn deref(&self) -> &CodingSystemInfo {
        &self.info
    }
}
impl std::ops::DerefMut for CodingSystemEdit<'_> {
    fn deref_mut(&mut self) -> &mut CodingSystemInfo {
        &mut self.info
    }
}
impl Drop for CodingSystemEdit<'_> {
    fn drop(&mut self) {
        let attrs = self
            .registry
            .attrs_mut(self.attrs_id)
            .unwrap_or_else(|| unreachable!("borrowed coding attrs reclaimed"));
        assert_eq!(
            self.info.name, attrs.base_name,
            "coding edit cannot replace definition identity; register a new definition"
        );
        assert_eq!(
            self.info.eol_type, self.original_eol,
            "coding edit cannot replace per-spec EOL; register a new definition"
        );
        if attrs.coding_type != self.info.coding_type {
            attrs.bootstrap_recipe = None;
        }
        attrs.coding_type = self.info.coding_type;
        attrs.mnemonic = self.info.mnemonic;
        attrs.ascii_compatible_p = self.info.ascii_compatible_p;
        attrs.charset_list = std::mem::take(&mut self.info.charset_list);
        attrs.post_read_conversion = self.info.post_read_conversion;
        attrs.pre_write_conversion = self.info.pre_write_conversion;
        attrs.default_char = self.info.default_char;
        attrs.for_unibyte = self.info.for_unibyte;
        attrs.properties = std::mem::take(&mut self.info.properties);
        attrs.int_properties = std::mem::take(&mut self.info.int_properties);
    }
}

/// Central registry for all coding systems and their aliases.
pub struct CodingSystemManager {
    registry: CodingRegistry<CodingAttrs>,
    definition_order: Vec<SymId>,
    pub priority: Vec<SymId>,
    keyboard_coding: SymId,
    terminal_coding: SymId,
    sjis_coding: Option<SymId>,
    big5_coding: Option<SymId>,
    lookup_cache: std::cell::RefCell<CodingLookupCache>,
}

fn registered_eol(name: SymId, eol: EolType) -> RegisteredEol {
    match eol {
        EolType::Unix => RegisteredEol::Fixed(FixedEol::Unix),
        EolType::Dos => RegisteredEol::Fixed(FixedEol::Dos),
        EolType::Mac => RegisteredEol::Fixed(FixedEol::Mac),
        EolType::Undecided => RegisteredEol::Subsidiaries([
            intern(&format!("{}-unix", resolve_sym(name))),
            intern(&format!("{}-dos", resolve_sym(name))),
            intern(&format!("{}-mac", resolve_sym(name))),
        ]),
    }
}
fn coarse_eol(eol: RegisteredEol) -> EolType {
    match eol {
        RegisteredEol::Fixed(FixedEol::Unix) => EolType::Unix,
        RegisteredEol::Fixed(FixedEol::Dos) => EolType::Dos,
        RegisteredEol::Fixed(FixedEol::Mac) => EolType::Mac,
        RegisteredEol::Subsidiaries(_) => EolType::Undecided,
    }
}

impl CodingSystemManager {
    pub fn new() -> Self {
        Self::from_bootstrap_definitions(bootstrap::BootstrapDefinitions::new())
    }

    /// Construct the native registry before Lisp loadup publishes its aliases.
    ///
    /// GNU initializes no-conversion without aliases in coding.c; mule-conf.el
    /// declares binary later. Keep the complete standalone defaults in new(),
    /// but do not pre-append that declaration to the surviving native spec.
    /// Repeated Lisp alias declarations still append normally.
    #[doc(hidden)]
    pub fn new_before_lisp_loadup() -> Self {
        let mut definitions = bootstrap::BootstrapDefinitions::new();
        definitions
            .aliases
            .retain(|(alias, _)| resolve_sym(*alias) != "binary");
        Self::from_bootstrap_definitions(definitions)
    }

    fn from_bootstrap_definitions(definitions: bootstrap::BootstrapDefinitions) -> Self {
        let mut literal_symbols: FxHashMap<String, SymId> = definitions
            .systems
            .iter()
            .map(|info| (resolve_sym(info.name).to_owned(), info.name))
            .chain(
                definitions
                    .aliases
                    .iter()
                    .map(|(alias, _)| (resolve_sym(*alias).to_owned(), *alias)),
            )
            .collect();
        let mut runtime_eols = FxHashMap::default();
        for info in &definitions.systems {
            let eol = if info.eol_type == EolType::Undecided {
                let spelling = resolve_sym(info.name);
                RegisteredEol::Subsidiaries(["-unix", "-dos", "-mac"].map(|suffix| {
                    let child = format!("{spelling}{suffix}");
                    *literal_symbols
                        .entry(child.clone())
                        .or_insert_with(|| intern(&child))
                }))
            } else {
                registered_eol(info.name, info.eol_type)
            };
            runtime_eols.insert(info.name, eol);
        }
        let mut registry = CodingRegistry::new();
        let mut definition_order = Vec::new();
        {
            let mut stage = registry.stage();
            let mut families: FxHashMap<String, AttrsId> = FxHashMap::default();
            let mut created_specs: FxHashMap<String, SpecId> = FxHashMap::default();
            let mut missing_children = Vec::new();
            for mut info in definitions.systems {
                // These native slots designate coding systems. Resolve only
                // against the captured declaration identities, never the
                // interner's later canonical name-to-ID membership.
                for key in [UTF_BOM_KEY_FIRST, UTF_BOM_KEY_SECOND] {
                    if let Some(value) = info.int_properties.get_mut(&key)
                        && let Some(reference) = value.as_symbol_id(SymbolMode::Bare)
                        && let Some(&captured) = literal_symbols.get(resolve_sym(reference))
                    {
                        *value = Value::from_sym_id(captured);
                    }
                }
                let name = info.name;
                let eol = runtime_eols[&name];
                let spelling = resolve_sym(name);
                let family = strip_eol_suffix(spelling).to_owned();
                let attrs = if let Some(&attrs) = families.get(&family) {
                    attrs
                } else {
                    let recipe = bootstrap::recipe(spelling);
                    let mut attrs = CodingAttrs::from_definition(name, info);
                    attrs.bootstrap_recipe = recipe;
                    if matches!(
                        recipe,
                        Some(BootstrapCodecRecipe::SingleByte(_) | BootstrapCodecRecipe::Ascii)
                    ) || family == "undecided"
                    {
                        attrs.ascii_compatible_p = true;
                    }
                    if family == "undecided" && attrs.charset_list.is_empty() {
                        attrs.charset_list = vec![
                            literal_symbols
                                .get("ascii")
                                .copied()
                                .unwrap_or_else(|| intern("ascii")),
                        ];
                    }
                    let id = stage.insert_attrs(attrs);
                    families.insert(family, id);
                    id
                };
                let spec = stage
                    .insert_spec(attrs, eol, AliasList::Pending(vec![name]))
                    .unwrap_or_else(|error| panic!("invalid bootstrap spec: {error:?}"));
                stage
                    .bind(name, spec)
                    .unwrap_or_else(|error| panic!("invalid bootstrap binding: {error:?}"));
                definition_order.push(name);
                created_specs.insert(spelling.to_owned(), spec);
                if let RegisteredEol::Subsidiaries(children) = eol {
                    missing_children.push((attrs, children));
                }
            }
            for (attrs, children) in missing_children {
                for (child, fixed) in
                    children
                        .into_iter()
                        .zip([FixedEol::Unix, FixedEol::Dos, FixedEol::Mac])
                {
                    if stage.view().binding(child).is_none() {
                        let spec = stage
                            .insert_spec(
                                attrs,
                                RegisteredEol::Fixed(fixed),
                                AliasList::Pending(vec![child]),
                            )
                            .unwrap_or_else(|e| panic!("derived bootstrap spec: {e:?}"));
                        stage
                            .bind(child, spec)
                            .unwrap_or_else(|e| panic!("derived bootstrap binding: {e:?}"));
                        created_specs.insert(resolve_sym(child).to_owned(), spec);
                        definition_order.push(child);
                    }
                }
            }
            for (alias, target) in definitions.aliases {
                let spec = *created_specs
                    .get(resolve_sym(target))
                    .unwrap_or_else(|| panic!("missing bootstrap alias target"));
                stage
                    .append_alias(spec, alias)
                    .unwrap_or_else(|error| panic!("invalid bootstrap aliases: {error:?}"));
                if let RegisteredEol::Subsidiaries(children) = stage.view().spec(spec).unwrap().eol
                {
                    for (suffix, child) in ["-unix", "-dos", "-mac"].into_iter().zip(children) {
                        let spelling = format!("{}{suffix}", resolve_sym(alias));
                        let child_alias = *literal_symbols
                            .entry(spelling.clone())
                            .or_insert_with(|| intern(&spelling));
                        let child_spec = stage
                            .view()
                            .binding(child)
                            .unwrap_or_else(|| panic!("missing bootstrap subsidiary"));
                        stage
                            .append_alias(child_spec, child_alias)
                            .unwrap_or_else(|e| panic!("bootstrap subsidiary aliases: {e:?}"));
                        stage
                            .bind(child_alias, child_spec)
                            .unwrap_or_else(|e| panic!("bootstrap subsidiary alias: {e:?}"));
                    }
                }
                stage
                    .bind(alias, spec)
                    .unwrap_or_else(|error| panic!("invalid bootstrap alias: {error:?}"));
            }
        }
        Self {
            registry,
            definition_order,
            priority: definitions
                .priority
                .into_iter()
                .map(|reference| {
                    // Several default categories intentionally have no native
                    // binding before Lisp loadup; preserve those captured IDs.
                    literal_symbols
                        .get(resolve_sym(reference))
                        .copied()
                        .unwrap_or(reference)
                })
                .collect(),
            keyboard_coding: literal_symbols["no-conversion"],
            terminal_coding: literal_symbols["undecided"],
            sjis_coding: None,
            big5_coding: Some(literal_symbols["chinese-big5"]),
            lookup_cache: Default::default(),
        }
    }

    pub(crate) fn registered_coding(
        &self,
        coding: crate::encoding::RuntimeCodingSystem,
    ) -> Option<RegisteredCodingView<'_>> {
        let symbol = if coding.symbol() == neovm_value::intern::NIL_SYM_ID {
            intern("no-conversion")
        } else {
            coding.symbol()
        };
        let spec = self.registry.spec(self.registry.binding(symbol)?)?;
        Some(RegisteredCodingView::new(
            self.registry.attrs(spec.attrs)?,
            spec.eol,
        ))
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn register(&mut self, info: CodingSystemInfo) {
        self.register_definition(info.name, info);
    }

    fn register_definition(&mut self, name: SymId, info: CodingSystemInfo) {
        self.invalidate_lookup_cache();
        let eol = registered_eol(name, info.eol_type);
        let mut stage = self.registry.stage();
        let attrs = stage.insert_attrs(CodingAttrs::from_definition(name, info));
        if let RegisteredEol::Subsidiaries(names) = eol {
            for (child, fixed) in
                names
                    .into_iter()
                    .zip([FixedEol::Unix, FixedEol::Dos, FixedEol::Mac])
            {
                let spec = stage
                    .insert_spec(
                        attrs,
                        RegisteredEol::Fixed(fixed),
                        AliasList::Pending(vec![child]),
                    )
                    .unwrap_or_else(|e| panic!("new coding subsidiary: {e:?}"));
                stage
                    .bind(child, spec)
                    .unwrap_or_else(|e| panic!("new coding binding: {e:?}"));
                if !self.definition_order.contains(&child) {
                    self.definition_order.push(child);
                }
            }
        }
        let spec = stage
            .insert_spec(attrs, eol, AliasList::Pending(vec![name]))
            .unwrap_or_else(|e| panic!("new coding spec: {e:?}"));
        stage
            .bind(name, spec)
            .unwrap_or_else(|e| panic!("new coding binding: {e:?}"));
        if !self.definition_order.contains(&name) {
            self.definition_order.push(name);
        }
    }

    /// Exact names published by the completed definition, in GNU's cons order.
    /// The World caller reads this immediately after registration, without a
    /// callback or park between mutation and query. Missing bindings are an
    /// invariant failure for that caller, rather than an empty publication.
    #[doc(hidden)]
    pub fn definition_publication_names(&self, name: SymId) -> Option<Vec<SymId>> {
        let spec = self.registry.spec(self.registry.binding(name)?)?;
        let mut names = match spec.eol {
            RegisteredEol::Fixed(_) => Vec::with_capacity(1),
            RegisteredEol::Subsidiaries(children) => Vec::from(children),
        };
        names.push(name);
        Some(names)
    }

    /// Base-name metadata only. The returned public name can now be bound to
    /// a different spec: never resolve it again to select a conversion.
    /// Runtime selection uses the original exact symbol or bound_name below.
    pub fn resolve(&self, name: &str) -> Option<SymId> {
        self.get(name).map(|info| info.name)
    }
    fn bound_name(&self, name: &str) -> Option<SymId> {
        let symbol = lookup_interned(normalize_coding_name_for_lookup(name))?;
        self.registry.binding(symbol).map(|_| symbol)
    }
    pub fn get(&self, name: &str) -> Option<CodingSystemMetadata<'_>> {
        self.metadata_symbol(self.bound_name(name)?)
    }
    pub fn metadata_symbol(&self, name: SymId) -> Option<CodingSystemMetadata<'_>> {
        let spec = self.registry.spec(self.registry.binding(name)?)?;
        Some(
            self.registry
                .attrs(spec.attrs)?
                .metadata(coarse_eol(spec.eol)),
        )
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
        let ids: Vec<_> = self.registry.iter_attrs().map(|(id, _)| id).collect();
        for id in ids {
            let info = self.registry.attrs_mut(id).unwrap();
            if coding_is_iso2022_full_support(info) {
                info.int_properties.remove(&ISO2022_KEY_SAFE_CHARSETS);
                crate::emacs_core::charset::iso2022_forget_full_support(info.base_name);
            }
        }
    }
    pub fn get_mut(&mut self, name: &str) -> Option<CodingSystemEdit<'_>> {
        let symbol = self.bound_name(name)?;
        self.get_mut_symbol(symbol)
    }
    fn get_mut_symbol(&mut self, symbol: SymId) -> Option<CodingSystemEdit<'_>> {
        self.invalidate_lookup_cache();
        let spec_id = self.registry.binding(symbol)?;
        let spec = self.registry.spec(spec_id)?;
        let attrs_id = spec.attrs;
        let eol = coarse_eol(spec.eol);
        let info = self.registry.attrs(attrs_id)?.to_definition_dto(eol);
        Some(CodingSystemEdit {
            registry: &mut self.registry,
            attrs_id,
            original_eol: eol,
            info,
        })
    }

    /// Return the default encoding character (`CODING_ATTR_DEFAULT_CHAR`,
    /// `src/coding.c:5702`) configured on `name`'s shared coding-system bucket.
    #[cfg(test)]
    pub(crate) fn effective_default_char(&self, name: &str) -> Option<u32> {
        let symbol = self.bound_name(name)?;
        self.registered_coding(crate::encoding::RuntimeCodingSystem::from_symbol(symbol))
            .and_then(|view| view.attrs().effective_default_char())
    }

    /// Check if a name is a known coding system (or alias).
    pub fn is_known(&self, name: &str) -> bool {
        self.bound_name(name).is_some()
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
            Some(info) => compute_coding_ascii_compat(&info, mode),
            None => true,
        }
    }

    /// Return the canonical runtime name for a coding system or alias.
    pub(crate) fn canonical_runtime_name(&self, name: &str) -> Option<String> {
        canonical_runtime_name(self, name)
    }

    #[doc(hidden)]
    /// Structural surface check for registry symbols and cons/vector metadata.
    /// Opaque object internals are handled by the caller's general Lisp-graph
    /// surface traversal; this predicate is not the collector's root walker.
    pub fn contains_runtime_symbol(&self, symbol: SymId) -> bool {
        let mut roots = Vec::new();
        self.trace_roots(&mut roots);
        let mut seen = FxHashSet::default();
        while let Some(value) = roots.pop() {
            if !seen.insert(value.bits()) {
                continue;
            }
            if matches!(value.kind(),ValueKind::Symbol(id) if id==symbol) {
                return true;
            }
            if value.is_cons() {
                roots.push(value.cons_car());
                roots.push(value.cons_cdr());
            } else if let Some(items) = value.as_vector_data() {
                roots.extend(items.iter());
            }
        }
        self.priority.contains(&symbol)
            || self.keyboard_coding == symbol
            || self.terminal_coding == symbol
            || self.sjis_coding == Some(symbol)
            || self.big5_coding == Some(symbol)
    }

    /// Select the detected EOL from the actual spec's subsidiary vector.
    pub(crate) fn canonical_name_for_detected_eol(
        &self,
        symbol: SymId,
        eol: FixedEol,
    ) -> Option<SymId> {
        let spec = self.registry.spec(self.registry.binding(symbol)?)?;
        Some(match spec.eol {
            RegisteredEol::Fixed(_) => symbol,
            RegisteredEol::Subsidiaries(names) => {
                let index = match eol {
                    FixedEol::Unix => 0,
                    FixedEol::Dos => 1,
                    FixedEol::Mac => 2,
                };
                names[index]
            }
        })
    }

    pub fn add_alias(&mut self, alias: &str, target: &str) {
        let alias = intern(alias);
        let Some(target) = self.bound_name(target) else {
            return;
        };
        let spec = self.registry.binding(target).unwrap();
        self.invalidate_lookup_cache();
        self.registry
            .append_alias(spec, alias)
            .unwrap_or_else(|e| panic!("invalid coding aliases: {e:?}"));
        self.registry
            .bind(alias, spec)
            .unwrap_or_else(|e| panic!("invalid coding alias binding: {e:?}"));
    }
    pub(crate) fn list_all(&self) -> Vec<SymId> {
        let mut names: Vec<_> = self
            .registry
            .iter_bindings()
            .map(|(name, _)| name)
            .collect();
        names.sort_by_key(|id| resolve_sym(*id));
        names
    }
    #[doc(hidden)]
    pub fn lisp_visible_names(&self) -> Vec<&'static str> {
        let mut names: Vec<_> = self
            .registry
            .iter_bindings()
            .map(|(name, _)| resolve_sym(name))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    #[doc(hidden)]
    pub fn keyboard_coding_sym(&self) -> SymId {
        self.keyboard_coding
    }

    /// GNU's `CODING_FOR_UNIBYTE` decision for a conversion destination.
    /// Keep this lookup on the registry so aliases and Lisp-defined coding
    /// systems cannot be reclassified by string matching at call sites.
    pub(crate) fn conversion_buffer_encoding(
        &self,
        coding_system: SymId,
    ) -> crate::code_conversion_workspace::ConversionBufferEncoding {
        // This helper selects the conversion workspace's raw-NIL policy;
        // it is distinct from querying the mutable no-conversion spec.
        if coding_system == neovm_value::intern::NIL_SYM_ID {
            return crate::code_conversion_workspace::ConversionBufferEncoding::Unibyte;
        }
        if self
            .metadata_symbol(coding_system)
            .is_some_and(|info| info.for_unibyte)
        {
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
    pub fn mode_line_mnemonic(&self, coding_system: SymId) -> Option<EmacsChar> {
        if coding_system == neovm_value::intern::NIL_SYM_ID {
            return None;
        }
        Some(self.metadata_symbol(coding_system)?.mnemonic)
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
    #[cfg(test)]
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
    #[cfg(test)]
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
            .or_else(|| definition_property(&info, intern(":endian")))
            .or_else(|| info.properties.get(&intern(":endian")).copied())
            .unwrap_or(Value::NIL);
        let little = endian_val.as_symbol_name(mode) == Some("little");
        let bom_val = info
            .int_properties
            .get(&UTF_BOM_KEY_FIRST)
            .copied()
            .or_else(|| definition_property(&info, intern(":bom")))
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
    #[doc(hidden)]
    pub fn dump_ordered_systems(&self) -> Vec<(SymId, CodingSystemMetadata<'_>)> {
        let mut names = self.definition_order.clone();
        let mut seen: FxHashSet<_> = names.iter().copied().collect();
        let mut extras: Vec<_> = self
            .registry
            .iter_bindings()
            .map(|(name, _)| name)
            .filter(|id| seen.insert(*id))
            .collect();
        extras.sort_by_key(|id| id.to_raw());
        names.extend(extras);
        names
            .into_iter()
            .filter_map(|name| Some((name, self.metadata_symbol(name)?)))
            .collect()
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

    pub fn registry_snapshot(&self) -> RegistrySnapshot {
        let mut attrs: Vec<_> = self.registry.iter_attrs().collect();
        attrs.sort_by_key(|(id, _)| self.registry.attrs_creation_order(*id));
        let attrs_indices: FxHashMap<_, _> = attrs
            .iter()
            .enumerate()
            .map(|(index, (id, _))| (*id, index))
            .collect();
        let mut specs: Vec<_> = self.registry.iter_specs().collect();
        specs.sort_by_key(|(_, spec)| spec.creation_order);
        let spec_indices: FxHashMap<_, _> = specs
            .iter()
            .enumerate()
            .map(|(index, (id, _))| (*id, index))
            .collect();
        let mut bindings: Vec<_> = self
            .registry
            .iter_bindings()
            .map(|(name, id)| (name, spec_indices[&id]))
            .collect();
        bindings.sort_by_key(|(name, _)| name.to_raw());
        RegistrySnapshot {
            attrs: attrs
                .into_iter()
                .map(|(_, a)| CodingAttrsSnapshot::from(a))
                .collect(),
            specs: specs
                .into_iter()
                .map(|(_, spec)| CodingSpecSnapshot {
                    attrs_index: attrs_indices[&spec.attrs],
                    eol: spec.eol,
                    aliases: spec.aliases.clone(),
                })
                .collect(),
            bindings,
            definition_order: self.definition_order.clone(),
            priority: self.priority.clone(),
            keyboard_coding: Some(self.keyboard_coding),
            terminal_coding: Some(self.terminal_coding),
            sjis_coding: self.sjis_coding,
            big5_coding: self.big5_coding,
        }
    }

    pub fn from_registry_snapshot(snapshot: RegistrySnapshot) -> Result<Self, String> {
        for attrs in &snapshot.attrs {
            if let Some(head) = attrs.int_properties.get(&PUBLIC_PLIST_KEY)
                && !head.is_cons()
            {
                return Err("coding public plist head is not a cons".into());
            }
        }
        let mut names = FxHashSet::default();
        let mut referenced_specs = FxHashSet::default();
        let mut referenced_attrs = FxHashSet::default();
        for &(name, index) in &snapshot.bindings {
            if index >= snapshot.specs.len() {
                return Err("coding binding spec index out of bounds".into());
            }
            if !names.insert(name) {
                return Err("duplicate coding name binding".into());
            }
            referenced_specs.insert(index);
        }
        for spec in &snapshot.specs {
            if spec.attrs_index >= snapshot.attrs.len() {
                return Err("coding attrs index out of bounds".into());
            }
            referenced_attrs.insert(spec.attrs_index);
            match &spec.aliases {
                AliasList::Pending(names) if names.is_empty() => {
                    return Err("empty pending coding alias list".into());
                }
                AliasList::Materialized(list) if !list.is_cons() => {
                    return Err("coding aliases head is not a cons".into());
                }
                _ => {}
            }
        }
        if referenced_specs.len() != snapshot.specs.len()
            || referenced_attrs.len() != snapshot.attrs.len()
        {
            return Err("unreachable coding registry row".into());
        }
        let mut registry = CodingRegistry::new();
        {
            let mut stage = registry.stage();
            let attrs: Vec<_> = snapshot
                .attrs
                .into_iter()
                .map(|a| stage.insert_attrs(CodingAttrs::from(a)))
                .collect();
            let mut specs = Vec::new();
            for spec in snapshot.specs {
                specs.push(
                    stage
                        .insert_spec(attrs[spec.attrs_index], spec.eol, spec.aliases)
                        .map_err(|e| format!("invalid coding spec: {e:?}"))?,
                );
            }
            for (name, index) in snapshot.bindings {
                stage
                    .bind(name, specs[index])
                    .map_err(|e| format!("invalid coding binding: {e:?}"))?;
            }
        }
        Ok(Self {
            registry,
            definition_order: snapshot.definition_order,
            priority: snapshot.priority,
            keyboard_coding: snapshot
                .keyboard_coding
                .unwrap_or_else(|| intern("no-conversion")),
            terminal_coding: snapshot
                .terminal_coding
                .unwrap_or_else(|| intern("undecided")),
            sjis_coding: snapshot.sjis_coding,
            big5_coding: snapshot.big5_coding,
            lookup_cache: Default::default(),
        })
    }

    /// Drop every memoized accessor answer: the registry -- or the charset
    /// registry two of the answers are computed from -- is about to change.
    #[doc(hidden)]
    pub fn invalidate_lookup_cache(&self) {
        let mut cache = self.lookup_cache.borrow_mut();
        cache.base.clear();
        cache.eol_type.clear();
        cache.coding_type.clear();
    }

    pub fn trace_roots(&self, roots: &mut Vec<Value>) {
        self.trace_roots_with(&mut |value| roots.push(value));
    }
    pub fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        self.registry.trace_symbol_and_alias_roots(visit);
        for (_, attrs) in self.registry.iter_attrs() {
            attrs.trace_roots_with(visit);
        }
        for &name in self.definition_order.iter().chain(self.priority.iter()) {
            visit(Value::symbol(name));
        }
        for name in [
            Some(self.keyboard_coding),
            Some(self.terminal_coding),
            self.sjis_coding,
            self.big5_coding,
        ]
        .into_iter()
        .flatten()
        {
            visit(Value::symbol(name));
        }
        let cache = self.lookup_cache.borrow();
        for (&sym, &value) in cache
            .base
            .iter()
            .chain(cache.eol_type.iter())
            .chain(cache.coding_type.iter())
        {
            visit(Value::from_sym_id(sym));
            visit(value);
        }
    }
}

fn cons_coding_system_variable<S: TextVariableStore>(vars: &mut S, name: SymId) {
    let var = intern("coding-system-list");
    let current = vars.view().value_or_nil_without_buffer(
        neovm_value::symbol::BufferlessAccess::ProcessOrFrameGlobal,
        var,
    );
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
    let current = vars.view().value_or_nil_without_buffer(
        neovm_value::symbol::BufferlessAccess::ProcessOrFrameGlobal,
        var,
    );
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

/// Publish exact registered names on `coding-system-list` and
/// `coding-system-alist`. Definitions and aliases supply their stored
/// subsidiary identities first, then the original definition/alias symbol.
#[doc(hidden)]
pub fn record_lisp_coding_system_names<S: TextVariableStore>(vars: &mut S, names: &[SymId]) {
    for &name in names {
        record_coding_system_name(vars, name);
    }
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
    record_lisp_coding_system_names(vars, names);
}

impl neovm_value::gc_trace::GcTrace for CodingSystemManager {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        CodingSystemManager::trace_roots(self, roots);
    }
}

fn property_lookup(info: &impl CodingInfo, prop: SymId) -> Option<Value> {
    let info = info.as_metadata();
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
    // Generated subsidiaries already share attrs. An explicit definition of
    // a suffixed name owns separate attrs and must not consult the old parent.
    let attrs = info;
    let policy = match attrs.int_properties.get(&UNDECIDED_KEY_INHIBIT_NULL) {
        Some(stored) => NullByteInhibition::from_stored(Some(stored)),
        None if attrs.int_properties.contains_key(&PLIST_VERBATIM_KEY) => {
            // Older dumps retain the definition plist without the compiled
            // slot. An omitted definition flag is nil (mule.el:962-964),
            // whereas bootstrap entries with no definition inherit globally.
            // Positioned metadata cannot be reconstructed fully: old dumps
            // did not retain the definition-time symbol mode for wrapped keys.
            let flag = definition_property(&attrs, intern(":inhibit-null-byte-detection"))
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
    info: &impl CodingInfo,
    mut reconstructed: Vec<Value>,
    mode: SymbolMode,
) -> Value {
    let info = info.as_metadata();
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

/// GNU CHECK_CHARACTER accepts every code through MAX_CHAR, including
/// surrogates and byte8 characters; a Rust scalar is not this domain.
fn checked_coding_mnemonic(value: Value) -> Result<EmacsChar, Flow> {
    first_emacs_char_code(value)
        .and_then(|code| u32::try_from(code).ok())
        .and_then(EmacsChar::from_code)
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("characterp"), value],
            )
        })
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
pub(crate) fn builtin_coding_system_list(mgr: &CodingSystemManager, args: &[Value]) -> EvalResult {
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

fn coding_symbol_id(value: Value, mode: SymbolMode) -> Result<SymId, Flow> {
    value.as_symbol_id(mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), value],
        )
    })
}

/// Raw NIL queries of these attributes read the current no-conversion spec.
/// Positioned NIL remains its actual symbol identity; base has a separate
/// constant-NIL policy and deliberately does not use this cache key helper.
fn coding_metadata_cache_key(value: Value, mode: SymbolMode) -> Option<SymId> {
    if value.is_nil() {
        Some(intern("no-conversion"))
    } else {
        value.as_symbol_id(mode)
    }
}

fn checked_metadata<'a>(
    mgr: &'a CodingSystemManager,
    value: Value,
    mode: SymbolMode,
) -> Result<CodingSystemMetadata<'a>, Flow> {
    let symbol = if value.is_nil() {
        intern("no-conversion")
    } else {
        coding_symbol_id(value, mode)?
    };
    mgr.metadata_symbol(symbol)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![value]))
}

/// `(coding-system-aliases CODING-SYSTEM)` -- return a list of aliases for a
/// coding system (including the name itself as the first element).
#[doc(hidden)]
pub fn builtin_coding_system_aliases(
    mgr: &mut CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-aliases", &args, 1)?;
    let name = if args[0].is_nil() {
        intern("no-conversion")
    } else {
        coding_symbol_id(args[0], mode)?
    };
    let spec = mgr
        .registry
        .binding(name)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    mgr.registry.materialize_aliases(spec).map_err(|e| {
        signal(
            "error",
            vec![Value::string(format!("Invalid coding aliases: {e:?}"))],
        )
    })
}

/// `(coding-system-get CODING-SYSTEM PROP)` -- get a property of a coding system.
/// Recognized built-in properties: :name, :type, :mnemonic, :eol-type.
/// Other properties are looked up from the per-system property list.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_coding_system_get(
    mgr: &mut CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-get", &args, 2)?;
    let plist = builtin_coding_system_plist(mgr, &[args[0]], mode)?;
    let lookup = |prop| {
        neovm_value::plist::plist_get_swp(plist, &prop, matches!(mode, SymbolMode::Positioned))
            .unwrap_or(Value::NIL)
    };
    let direct = lookup(args[1]);
    if direct.is_truthy() {
        return Ok(direct);
    }
    let prop = coding_symbol_id(args[1], mode)?;
    let name = resolve_sym(prop);
    if name.starts_with(':') {
        return Ok(Value::NIL);
    }
    if prop == intern("ascii-incompatible") {
        return Ok(
            if lookup(Value::from_sym_id(
                WellKnown::KeywordCodingAsciiCompatibleP.id(),
            ))
            .is_nil()
            {
                Value::T
            } else {
                Value::NIL
            },
        );
    }
    Ok(lookup(Value::from_sym_id(intern(&format!(":{name}")))))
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
fn coding_has_bom(info: &impl CodingInfo) -> bool {
    let info = info.as_metadata();
    !matches!(coding_bom_kind(&info), BomKind::None)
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

fn coding_bom_kind(info: &impl CodingInfo) -> BomKind {
    let info = info.as_metadata();
    if info.int_properties.contains_key(&UTF_BOM_KEY_SECOND) {
        return BomKind::Auto;
    }
    let bom = info
        .int_properties
        .get(&UTF_BOM_KEY_FIRST)
        .copied()
        .or_else(|| {
            if info.int_properties.contains_key(&PLIST_VERBATIM_KEY) {
                Some(definition_property(&info, intern(":bom")).unwrap_or(Value::NIL))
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
fn coding_explicit_ascii_compat(info: &impl CodingInfo) -> Option<bool> {
    let info = info.as_metadata();
    info.properties
        .get(&intern(":ascii-compatible-p"))
        .map(|v| v.is_truthy())
}

/// Whether the original `:charset-list` argument was the symbol `iso-2022`.
///
/// A missing flag keeps the name test so a dump from before the flag, and
/// the loadup release of `iso-2022-7bit`, still count as full support.
fn coding_is_iso2022_full_support(info: &impl CodingInfo) -> bool {
    let info = info.as_metadata();
    match info.int_properties.get(&ISO2022_KEY_FULL) {
        Some(flag) => flag.is_truthy(),
        None => info.charset_list.len() == 1 && resolve_sym(info.charset_list[0]) == "iso-2022",
    }
}

/// Compute the detector category symbol for a coding system, mirroring GNU's
/// `Fdefine_coding_system_internal` (coding.c).
fn compute_coding_category(info: &impl CodingInfo, mode: SymbolMode) -> &'static str {
    let info = info.as_metadata();
    if let Some(category) = info
        .int_properties
        .get(&COMPILED_CATEGORY_KEY)
        .and_then(|value| value.as_bare_symbol_id())
    {
        return resolve_sym(category);
    }
    match resolve_sym(info.coding_type) {
        "charset" => "coding-category-charset",
        "ccl" => "coding-category-ccl",
        "utf-8" => match coding_bom_kind(&info) {
            BomKind::Auto => "coding-category-utf-8-auto",
            BomKind::Sig => "coding-category-utf-8-sig",
            BomKind::None => "coding-category-utf-8",
        },
        "utf-16" => {
            // GNU defaults endian to big when unspecified.
            let little = info
                .int_properties
                .get(&UTF16_ENDIAN_KEY)
                .or_else(|| info.properties.get(&intern(":endian")))
                .and_then(|v| v.as_symbol_id(mode))
                .map(resolve_sym)
                == Some("little");
            match coding_bom_kind(&info) {
                BomKind::Auto => "coding-category-utf-16-auto",
                BomKind::None if little => "coding-category-utf-16-le-nosig",
                BomKind::None => "coding-category-utf-16-be-nosig",
                BomKind::Sig if little => "coding-category-utf-16-le",
                BomKind::Sig => "coding-category-utf-16-be",
            }
        }
        "iso-2022" => {
            let Some(spec) = iso2022_spec(&info, mode) else {
                return "coding-category-undecided";
            };
            let full = coding_is_iso2022_full_support(&info);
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
    if is_defined_coding(&info) {
        return Some(compute_coding_category(&info, mode));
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
fn define_time_ascii_compat(info: &impl CodingInfo, iso_initial: Value, mode: SymbolMode) -> bool {
    let info = info.as_metadata();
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
                compute_coding_category(&info, mode),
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

/// A captured compiled category identifies a real Lisp definition. The
/// verbatim key remains accepted for legacy synthetic Rust definition DTOs;
/// materializing a native bootstrap plist never changes its origin.
fn is_defined_coding(info: &impl CodingInfo) -> bool {
    let info = info.as_metadata();
    info.int_properties.contains_key(&COMPILED_CATEGORY_KEY)
        || info.int_properties.contains_key(&PLIST_VERBATIM_KEY)
}

/// Compute `:ascii-compatible-p` for a coding system, mirroring GNU's
/// per-type overrides (the stored value is the `:ascii-compatible-p` argument).
fn compute_coding_ascii_compat(info: &impl CodingInfo, mode: SymbolMode) -> bool {
    let info = info.as_metadata();
    if let Some(value) = info.int_properties.get(&COMPILED_ASCII_COMPAT_KEY) {
        return value.is_truthy();
    }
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
        "utf-8" => coding_explicit_ascii_compat(&info).unwrap_or_else(|| !coding_has_bom(&info)),
        "utf-16" => false,
        // An iso-2022 coding defined through define-coding-system-internal
        // carries the define-time snapshot (see define_time_ascii_compat);
        // a later charset redefinition must not change it.
        "iso-2022" if is_defined_coding(&info) => info.ascii_compatible_p,
        // Static built-ins keep the live rule: coding.c:11271-11272 sets
        // the attribute when initial G0 is ASCII-compatible.
        // coding.c:11327-11329 clears it unless the category is iso-8-1 or
        // iso-8-2. A non-ASCII G0 keeps the caller's argument
        // (coding.c:11070), which is nil when the Lisp definition omits
        // `:ascii-compatible-p`.
        "iso-2022" => coding_explicit_ascii_compat(&info).unwrap_or_else(|| {
            // A coding-system-put on a static registration is an explicit
            // override (GNU coding.c:11570-11572 applies it to every
            // coding system); otherwise use the live rule above.
            let category = compute_coding_category(&info, mode);
            if !matches!(
                category,
                "coding-category-iso-8-1" | "coding-category-iso-8-2"
            ) {
                false
            } else if iso2022_spec(&info, mode)
                .and_then(|spec| spec.initial[0])
                .is_some_and(super::charset::charset_is_ascii_compatible)
            {
                true
            } else {
                info.ascii_compatible_p
            }
        }),
        "emacs-mule" | "raw-text" => true,
        "shift-jis" | "big5" if is_defined_coding(&info) => info.ascii_compatible_p,
        "shift-jis" | "big5" => coding_explicit_ascii_compat(&info).unwrap_or_else(first_ascii),
        // `undecided` is defined in C with `:ascii-compatible-p t`
        // (src/coding.c `syms_of_coding`), which is what
        // `coding-system-plist` already reports for it here.  Its attribute has
        // to agree, because `code_convert_string`'s identity fast path tests
        // `CODING_ATTR_ASCII_COMPAT` (src/coding.c:9610) and an `undecided`
        // decode of pure ASCII must take it.  `prefer-utf-8` shares the
        // `undecided` coding TYPE but is defined in mule-conf.el WITHOUT the
        // attribute. Bootstrap records that distinction on the actual attrs;
        // a later definition must not inherit policy from the old spelling.
        "undecided" => info.ascii_compatible_p,
        _ => info.ascii_compatible_p, // ccl, prefer-utf-8
    }
}

/// Preserve the actual GNU ASCII attribute object when a type rule does
/// not replace it (coding.c:11070,11129,11219,11272,11329-11421).
fn definition_ascii_compat_value(
    info: &CodingSystemInfo,
    supplied: Value,
    mode: SymbolMode,
) -> Value {
    let charset_ascii = |id| super::charset::charset_is_ascii_compatible(id);
    let force = match resolve_sym(info.coding_type) {
        "utf-16" => Some(false),
        "emacs-mule" | "raw-text" => Some(true),
        "utf-8" if !coding_has_bom(info) => Some(true),
        "charset" if info.charset_list.iter().copied().any(charset_ascii) => Some(true),
        "shift-jis" | "big5"
            if info
                .charset_list
                .first()
                .copied()
                .is_some_and(charset_ascii) =>
        {
            Some(true)
        }
        "iso-2022" => {
            if !matches!(
                compute_coding_category(info, mode),
                "coding-category-iso-8-1" | "coding-category-iso-8-2"
            ) {
                Some(false)
            } else if iso2022_spec(info, mode)
                .and_then(|spec| spec.initial[0])
                .is_some_and(charset_ascii)
            {
                Some(true)
            } else {
                None
            }
        }
        _ => None,
    };
    match force {
        Some(true) => Value::T,
        Some(false) => Value::NIL,
        None => supplied,
    }
}

/// The exact `coding-system-plist` for the C-defined `no-conversion` and
/// `undecided` coding systems, mirroring GNU `coding.c` `syms_of_coding`
/// (field order, doubled `:ascii-compatible-p`, docstrings, `:eol-type`).
fn c_init_coding_system_plist(name: &str) -> Option<Vec<Value>> {
    match name {
        "no-conversion" => Some(vec![
            Value::from_sym_id(WellKnown::KeywordCodingAsciiCompatibleP.id()),
            Value::T,
            Value::from_sym_id(WellKnown::KeywordCodingCategory.id()),
            Value::symbol("coding-category-raw-text"),
            Value::from_sym_id(WellKnown::KeywordCodingName.id()),
            Value::symbol("no-conversion"),
            Value::from_sym_id(WellKnown::KeywordCodingMnemonic.id()),
            Value::fixnum(b'=' as i64),
            Value::from_sym_id(WellKnown::KeywordCodingType.id()),
            Value::symbol("raw-text"),
            Value::from_sym_id(WellKnown::KeywordCodingAsciiCompatibleP.id()),
            Value::T,
            Value::from_sym_id(WellKnown::KeywordCodingDefaultChar.id()),
            Value::fixnum(0),
            Value::from_sym_id(WellKnown::KeywordCodingForUnibyte.id()),
            Value::T,
            Value::from_sym_id(WellKnown::KeywordCodingDocstring.id()),
            Value::string(
                "Do no conversion.\n\nWhen you visit a file with this coding, the file is read into a\nunibyte buffer as is, thus each byte of a file is treated as a\ncharacter.",
            ),
            Value::from_sym_id(WellKnown::KeywordCodingEolType.id()),
            Value::symbol("unix"),
        ]),
        "undecided" => Some(vec![
            Value::from_sym_id(WellKnown::KeywordCodingAsciiCompatibleP.id()),
            Value::T,
            Value::from_sym_id(WellKnown::KeywordCodingCategory.id()),
            Value::symbol("coding-category-undecided"),
            Value::from_sym_id(WellKnown::KeywordCodingName.id()),
            Value::symbol("undecided"),
            Value::from_sym_id(WellKnown::KeywordCodingMnemonic.id()),
            Value::fixnum(b'-' as i64),
            Value::from_sym_id(WellKnown::KeywordCodingType.id()),
            Value::symbol("undecided"),
            Value::from_sym_id(WellKnown::KeywordCodingAsciiCompatibleP.id()),
            Value::T,
            Value::from_sym_id(WellKnown::KeywordCodingCharsetList.id()),
            Value::list(vec![Value::symbol("ascii")]),
            Value::from_sym_id(WellKnown::KeywordCodingForUnibyte.id()),
            Value::NIL,
            Value::from_sym_id(WellKnown::KeywordCodingDocstring.id()),
            Value::string("No conversion on encoding, automatic conversion on decoding."),
            Value::from_sym_id(WellKnown::KeywordCodingEolType.id()),
            Value::NIL,
        ]),
        _ => None,
    }
}

/// `(coding-system-plist CODING-SYSTEM)` -- return a plist describing
/// CODING-SYSTEM metadata.
#[doc(hidden)]
pub fn builtin_coding_system_plist(
    mgr: &mut CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-plist", &args, 1)?;
    let info = checked_metadata(mgr, args[0], mode)?;
    if let Some(&head) = info.int_properties.get(&PUBLIC_PLIST_KEY) {
        return Ok(head);
    }
    // Pure native bootstrap recipes cannot allocate Lisp conses before an
    // owner exists. Materialize exactly once, using their bare-symbol policy;
    // the first reader's mode must not choose the object's contents.
    let symbol = coding_metadata_cache_key(args[0], mode)
        .unwrap_or_else(|| unreachable!("checked coding operand has a key"));
    let attrs_id = mgr
        .registry
        .spec(
            mgr.registry
                .binding(symbol)
                .unwrap_or_else(|| unreachable!("checked coding binding")),
        )
        .unwrap_or_else(|| unreachable!("bound coding spec"))
        .attrs;
    let head = build_pending_coding_plist(&info);
    mgr.registry
        .attrs_mut(attrs_id)
        .unwrap_or_else(|| unreachable!("bound coding attrs"))
        .int_properties
        .insert(PUBLIC_PLIST_KEY, head);
    Ok(head)
}

fn build_pending_coding_plist(metadata: &impl CodingInfo) -> Value {
    // Pending native recipes have a fixed bare-symbol construction policy.
    // Actual Lisp definitions are materialized eagerly in their defining mode.
    let info = metadata.as_metadata();
    let mode = SymbolMode::Bare;
    let resolved_name = resolve_sym(info.name).to_owned();
    // Legacy Rust DTO fixtures can still supply verbatim metadata. Actual
    // Lisp definitions already own their complete head and never enter this
    // materializer; they preserve the original tail without copying it.
    if let Some(verbatim) = info.int_properties.get(&PLIST_VERBATIM_KEY) {
        let mut plist = vec![
            Value::from_sym_id(WellKnown::KeywordCodingAsciiCompatibleP.id()),
            if compute_coding_ascii_compat(&info, mode) {
                Value::T
            } else {
                Value::NIL
            },
            Value::from_sym_id(WellKnown::KeywordCodingCategory.id()),
            Value::symbol(compute_coding_category(&info, mode)),
        ];
        if let Some(items) = neovm_value::value::list_to_vec(verbatim) {
            plist.extend(items);
        }
        return apply_put_overrides(&info, plist, mode);
    }

    // `no-conversion` and `undecided` are built in C (coding.c `syms_of_coding`)
    // with a fixed plist that the generic reconstruction below cannot reproduce
    // (specific field order, the doubled `:ascii-compatible-p`, the multi-line
    // docstring, and `:eol-type`). Emit GNU's exact plist for them.
    if let Some(plist) = c_init_coding_system_plist(&resolved_name) {
        return apply_put_overrides(&info, plist, mode);
    }

    let base = strip_eol_suffix(&resolved_name);
    let display_name = display_base_name(base);
    let coding_type = coding_type_for_base(base).unwrap_or(resolve_sym(info.coding_type));
    let mnemonic = default_mnemonic_for_base(base).unwrap_or(i64::from(info.mnemonic.code()));

    let mut plist = Vec::new();
    // NOTE: keep `:ascii-compatible-p` as t here. `coding-system-get` resolves
    // through `coding-system-plist`, and the keyboard-coding suitability check
    // (mule.el `set-keyboard-coding-system`) errors unless the coding system is
    // ascii-compatible; `info.ascii_compatible_p` is not yet computed the way
    // GNU does (it is unreliably nil for utf-8 and EOL variants), so reading it
    // here would make startup fail. Correcting that field is a separate change.
    plist_push_key(
        &mut plist,
        WellKnown::KeywordCodingAsciiCompatibleP.id(),
        Value::T,
    );
    // GNU derives the category from the coding type; charset-type coding
    // systems are `coding-category-charset` (coding.c). Other types keep the
    // per-base mapping.
    let category = if coding_type == "charset" {
        "coding-category-charset"
    } else {
        coding_category_for_base(base)
    };
    plist_push_key(
        &mut plist,
        WellKnown::KeywordCodingCategory.id(),
        Value::symbol(category),
    );
    plist_push_key(
        &mut plist,
        WellKnown::KeywordCodingName.id(),
        coding_name_value(display_name),
    );
    // `:docstring` keeps GNU's position right after `:name`; fall back to the
    // stored property when there is no built-in docstring for this base.
    if let Some(doc) = coding_docstring_for_base(base)
        .map(Value::string)
        .or_else(|| property_lookup(&info, WellKnown::KeywordCodingDocstring.id()))
    {
        plist_push_key(&mut plist, WellKnown::KeywordCodingDocstring.id(), doc);
    }
    plist_push_key(
        &mut plist,
        WellKnown::KeywordCodingType.id(),
        coding_name_value(coding_type),
    );
    plist_push_key(
        &mut plist,
        WellKnown::KeywordCodingMnemonic.id(),
        Value::fixnum(mnemonic),
    );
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
            WellKnown::KeywordCodingCharsetList.id(),
            Value::list(charset_list),
        );
    }
    if let Some(mime_charset) = coding_mime_charset_for_base(base)
        .map(Value::symbol)
        .or_else(|| property_lookup(&info, WellKnown::KeywordCodingMimeCharset.id()))
    {
        plist_push_key(
            &mut plist,
            WellKnown::KeywordCodingMimeCharset.id(),
            mime_charset,
        );
    }
    let put_overrides = info
        .int_properties
        .get(&PUT_OVERRIDES_KEY)
        .copied()
        .unwrap_or(Value::NIL);
    if let Some(post_read_conversion) = info.post_read_conversion
        && !plist_has_symbol_key(
            put_overrides,
            WellKnown::KeywordCodingPostReadConversion.id(),
            mode,
        )
    {
        plist_push_key(
            &mut plist,
            WellKnown::KeywordCodingPostReadConversion.id(),
            Value::from_sym_id(post_read_conversion),
        );
    }
    if let Some(pre_write_conversion) = info.pre_write_conversion
        && !plist_has_symbol_key(
            put_overrides,
            WellKnown::KeywordCodingPreWriteConversion.id(),
            mode,
        )
    {
        plist_push_key(
            &mut plist,
            WellKnown::KeywordCodingPreWriteConversion.id(),
            Value::from_sym_id(pre_write_conversion),
        );
    }
    if matches!(base, "no-conversion" | "binary" | "raw-text") {
        plist_push_key(
            &mut plist,
            WellKnown::KeywordCodingDefaultChar.id(),
            Value::fixnum(0),
        );
        plist_push_key(
            &mut plist,
            WellKnown::KeywordCodingForUnibyte.id(),
            Value::T,
        );
    }

    // Fold in caller-provided properties from `coding-system-put`, preserving
    // GNU's `plist_put` ordering (in-place update for keys already present,
    // append at the tail for new keys).
    apply_put_overrides(&info, plist, mode)
}

/// `(coding-system-put CODING-SYSTEM PROP VAL)` -- set a property of a coding system.
#[doc(hidden)]
pub fn builtin_coding_system_put(
    mgr: &mut CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-put", &args, 3)?;
    if args[0].is_nil() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("coding-system-p"), Value::NIL],
        ));
    }
    let symbol = coding_symbol_id(args[0], mode)?;
    let head = builtin_coding_system_plist(mgr, &[args[0]], mode)?;
    let mut info = mgr
        .get_mut_symbol(symbol)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![args[0]]))?;
    // Compare actual keyword identity. An uninterned namesake or a bare
    // compatibility spelling is an ordinary property, as are non-symbol keys.
    let special = args[1].as_symbol_id(mode).and_then(|id| {
        [
            (WellKnown::KeywordCodingMnemonic, ":mnemonic"),
            (WellKnown::KeywordCodingDefaultChar, ":default-char"),
            (
                WellKnown::KeywordCodingPostReadConversion,
                ":post-read-conversion",
            ),
            (
                WellKnown::KeywordCodingPreWriteConversion,
                ":pre-write-conversion",
            ),
            (
                WellKnown::KeywordCodingDecodeTranslationTable,
                ":decode-translation-table",
            ),
            (
                WellKnown::KeywordCodingEncodeTranslationTable,
                ":encode-translation-table",
            ),
            (
                WellKnown::KeywordCodingAsciiCompatibleP,
                ":ascii-compatible-p",
            ),
        ]
        .into_iter()
        .find(|(keyword, _)| keyword.id() == id)
        .map(|(_, name)| name)
    });
    let mut val = args[2];
    match special {
        Some(":mnemonic") => {
            let mnemonic = checked_coding_mnemonic(val)?;
            val = Value::fixnum(i64::from(mnemonic.code()));
            info.mnemonic = mnemonic;
        }
        Some(":default-char") => {
            let code = if val.is_nil() {
                32
            } else {
                val.as_fixnum()
                    .filter(|c| (0..=0x3f_ffff).contains(c))
                    .ok_or_else(|| {
                        signal(
                            LispCondition::WrongTypeArgument,
                            vec![Value::symbol("characterp"), val],
                        )
                    })?
            };
            val = Value::fixnum(code);
            info.default_char = char::from_u32(code as u32);
            info.int_properties.insert(COMPILED_DEFAULT_CHAR_KEY, val);
        }
        Some(":post-read-conversion") => {
            info.post_read_conversion = check_symbol_hook_arg(&val, mode)?
        }
        Some(":pre-write-conversion") => {
            info.pre_write_conversion = check_symbol_hook_arg(&val, mode)?
        }
        Some(":decode-translation-table" | ":encode-translation-table") => {
            if !val.is_char_table() && !val.is_cons() && val.as_symbol_id(mode).is_none() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("symbolp"), val],
                ));
            }
            let key = if special == Some(":decode-translation-table") {
                DECODE_TRANSLATION_TABLE_KEY
            } else {
                ENCODE_TRANSLATION_TABLE_KEY
            };
            info.int_properties.insert(key, val);
        }
        Some(":ascii-compatible-p") => {
            info.ascii_compatible_p = val.is_truthy();
            info.int_properties.insert(COMPILED_ASCII_COMPAT_KEY, val);
        }
        _ => {}
    }
    // GNU updates compiled special slots before walking the public plist.
    // A malformed list signals without rolling those attribute writes back.
    let (updated, _) = neovm_value::plist::plist_put_swp(
        head,
        args[1],
        val,
        matches!(mode, SymbolMode::Positioned),
    )?;
    info.int_properties.insert(PUBLIC_PLIST_KEY, updated);
    Ok(val)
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
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-base", &args, 1)?;

    // Memoized per coding-system symbol (see `CodingLookupCache`); an
    // argument that is not a symbol, and any error, takes the full path.
    // Raw NIL returns the constant no-conversion name, whereas positioned
    // NIL is an actual symbol query. Never merge those two policies.
    let key = args
        .first()
        .filter(|value| !value.is_nil())
        .and_then(|value| value.as_symbol_id(mode));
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
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    if args[0].is_nil() {
        return Ok(Value::symbol("no-conversion"));
    }
    Ok(Value::symbol(checked_metadata(mgr, args[0], mode)?.name))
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
    expect_args("coding-system-eol-type", args, 1)?;

    // Memoized per coding-system symbol (see `CodingLookupCache`); an
    // argument that is not a symbol, and any error, takes the full path.
    let key = args
        .first()
        .and_then(|value| coding_metadata_cache_key(*value, mode));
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
    let Some(name) = (if args[0].is_nil() {
        Some(intern("no-conversion"))
    } else {
        args[0].as_symbol_id(mode)
    }) else {
        return Ok(Value::NIL);
    };
    let Some(spec) = mgr
        .registry
        .binding(name)
        .and_then(|id| mgr.registry.spec(id))
    else {
        return Ok(Value::NIL);
    };
    Ok(match spec.eol {
        RegisteredEol::Fixed(eol) => Value::fixnum(match eol {
            FixedEol::Unix => 0,
            FixedEol::Dos => 1,
            FixedEol::Mac => 2,
        }),
        RegisteredEol::Subsidiaries(names) => {
            Value::vector(names.into_iter().map(Value::symbol).collect())
        }
    })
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
#[doc(hidden)]
pub fn classify_write_coding_symbol(mgr: &CodingSystemManager, symbol: SymId) -> WriteCodingClass {
    if mgr
        .metadata_symbol(symbol)
        .is_some_and(|info| resolve_sym(info.coding_type) == "raw-text")
    {
        WriteCodingClass::RawText
    } else {
        WriteCodingClass::Selectable
    }
}
#[doc(hidden)]
pub fn classify_write_coding(mgr: &CodingSystemManager, name: &str) -> WriteCodingClass {
    lookup_interned(normalize_coding_name_for_lookup(name))
        .map_or(WriteCodingClass::Selectable, |symbol| {
            classify_write_coding_symbol(mgr, symbol)
        })
}

/// GNU `raw_text_coding_system` (src/coding.c:5934-5955).
///
/// A coding system that already has the raw-text type is returned unchanged
/// (`no-conversion` stays itself); otherwise the result is `raw-text` with
/// CODING's concrete end-of-line type, or the plain `raw-text` when its EOL
/// is undecided.
#[doc(hidden)]
pub fn raw_text_coding_system(mgr: &CodingSystemManager, coding: SymId) -> SymId {
    let info = mgr.metadata_symbol(coding);
    if info.is_some_and(|info| resolve_sym(info.coding_type) == "raw-text") {
        return coding;
    }
    match info.map(|info| info.eol_type) {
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
    let Some(RegisteredEol::Subsidiaries(names)) = mgr
        .registry
        .binding(coding)
        .and_then(|id| mgr.registry.spec(id))
        .map(|spec| spec.eol)
    else {
        return coding;
    };
    // GNU reads both EOL fields from their exact specs. An alias shares its
    // target's subsidiary vector; its spelling never constructs new targets.
    let index = match parent {
        EolParent::System => 0,
        EolParent::Coding(parent) => mgr
            .metadata_symbol(parent)
            .and_then(|info| info.eol_type.specified_index())
            .unwrap_or(0),
    };
    names[index as usize]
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
    let Some(symbol) = coding_system.as_symbol_id(mode) else {
        return coding_system;
    };
    let inherited = coding_inherit_eol_type(mgr, symbol, EolParent::System);
    if inherited == symbol {
        coding_system
    } else {
        Value::from_sym_id(inherited)
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// `(coding-system-type CODING-SYSTEM)` -- return the type symbol of the
/// coding system (e.g. utf-8, charset, raw-text, undecided).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_coding_system_type(
    mgr: &CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-type", &args, 1)?;

    // Memoized per coding-system symbol (see `CodingLookupCache`); an
    // argument that is not a symbol, and any error, takes the full path.
    let key = args
        .first()
        .and_then(|value| coding_metadata_cache_key(*value, mode));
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
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    Ok(Value::symbol(
        checked_metadata(mgr, args[0], mode)?.coding_type,
    ))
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
    args: &[Value],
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
    let base = builtin_coding_system_base(mgr, &[args[0]], mode)?;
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
    args: &[Value],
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
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("coding-system-p", &args, 1)?;
    // GNU coding.c:8604-8611: NILP is a raw identity check; only the
    // coding-system hash/SYMBOLP branch unwraps positioned symbols.
    let known = args[0].is_nil()
        || args[0]
            .as_symbol_id(mode)
            .is_some_and(|name| mgr.registry.binding(name).is_some());
    Ok(Value::bool_val(known))
}

/// `(check-coding-system CODING-SYSTEM)` -- validate CODING-SYSTEM.
/// Returns CODING-SYSTEM when valid, nil for nil, and signals on invalid input.
#[doc(hidden)]
pub fn builtin_check_coding_system(
    mgr: &CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("check-coding-system", &args, 1)?;
    // Fcheck_coding_system uses Fget/CHECK_SYMBOL, then returns its original
    // argument (GNU coding.c:8659-8668), including a positioned symbol.
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let name = coding_symbol_id(args[0], mode)?;
    if mgr.registry.binding(name).is_some() {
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
    if let Some(bucket) = runtime_bucket_name(mgr, &resolved_name)
        && let Some(info) = mgr.get(&bucket)
    {
        if !info.charset_list.is_empty() {
            return Some(info.charset_list.clone());
        }
        let canonical_base = strip_eol_suffix(resolve_sym(info.name));
        if let Some(list) = coding_charset_list_for_base(canonical_base) {
            return Some(list.iter().filter_map(|v| v.as_symbol_id(mode)).collect());
        }
        return Some(Vec::new());
    }
    let base = strip_eol_suffix(&resolved_name);
    if let Some(list) = coding_charset_list_for_base(base) {
        return Some(list.iter().filter_map(|v| v.as_symbol_id(mode)).collect());
    }
    None
}

/// Result of GNU `coding_system_charset_list` (`src/coding.c:5901-5927`) for
/// `char-charset`'s coding-system restriction argument.
pub(crate) enum CodingCharsetRestriction {
    /// Coding system has `nil` `:charset-list` (e.g. `raw-text`,
    /// `no-conversion`), so GNU `char_charset` falls back to the unrestricted
    /// charset priority order (`Vcharset_ordered_list`).
    Unrestricted,
    /// Concrete ordered list of charsets supported by the coding system.
    Charsets(Vec<SymId>),
}

/// Resolve a non-nil, non-cons `RESTRICTION` for `char-charset` as a coding
/// system, mirroring GNU `coding_system_charset_list` (`src/coding.c:5901-5927`).
pub(crate) fn coding_system_charsets_for_restriction(
    mgr: &CodingSystemManager,
    restriction: Value,
    mode: SymbolMode,
) -> Result<CodingCharsetRestriction, Flow> {
    let from_metadata = |info: &CodingSystemMetadata<'_>| -> Vec<SymId> {
        match resolve_sym(info.coding_type) {
            "iso-2022" if coding_is_iso2022_full_support(info) => {
                super::charset::charset_iso2022_priority_members()
            }
            "emacs-mule" => super::charset::charset_emacs_mule_priority_members(),
            _ => CodingRepertoire::from_metadata(info, mode).charsets,
        }
    };

    let sym = coding_symbol_id(restriction, mode)?;
    let charsets = if let Some(info) = mgr.metadata_symbol(sym) {
        from_metadata(&info)
    } else {
        // Only interned symbols can match derived EOL-suffix coding names; an
        // unregistered uninterned symbol like `(make-symbol "ascii")` must
        // never resolve to the interned coding system of the same spelling.
        let name = resolve_sym(sym);
        if lookup_interned(name) != Some(sym) || !is_known_or_derived_coding_system(mgr, name) {
            return Err(signal(LispCondition::CodingSystemError, vec![restriction]));
        }
        if let Some(resolved) = resolve_runtime_name(mgr, name)
            && let Some(bucket) = runtime_bucket_name(mgr, &resolved)
            && let Some(info) = mgr.get(&bucket)
        {
            from_metadata(&info.as_metadata())
        } else {
            let Some(repertoire) = CodingRepertoire::for_coding_system(mgr, name, mode) else {
                return Err(signal(LispCondition::CodingSystemError, vec![restriction]));
            };
            repertoire.charsets
        }
    };

    if charsets.is_empty() {
        Ok(CodingCharsetRestriction::Unrestricted)
    } else {
        Ok(CodingCharsetRestriction::Charsets(charsets))
    }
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
    fn from_charset_list(mut charsets: Vec<SymId>, iso2022_safe: Option<Vec<SymId>>) -> Self {
        // GNU `Fdefine_coding_system_internal` (`src/coding.c:11018-11031`)
        // expands the symbolic `:charset-list` markers `iso-2022` and
        // `emacs-mule` into `Viso_2022_charset_list` / `Vemacs_mule_charset_list`.
        if charsets.len() == 1 {
            match resolve_sym(charsets[0]) {
                "iso-2022" => {
                    charsets = iso2022_safe.unwrap_or_else(super::charset::charset_iso2022_members);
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
        Self {
            charsets,
            ascii_compatible,
        }
    }

    fn from_metadata(info: &CodingSystemMetadata<'_>, mode: SymbolMode) -> Self {
        let charsets = if !info.charset_list.is_empty() {
            info.charset_list.clone()
        } else {
            let canonical_base = strip_eol_suffix(resolve_sym(info.name));
            coding_charset_list_for_base(canonical_base)
                .map(|list| list.iter().filter_map(|v| v.as_symbol_id(mode)).collect())
                .unwrap_or_default()
        };
        let iso2022_safe = stored_iso2022_safe_charsets(info, mode);
        Self::from_charset_list(charsets, iso2022_safe)
    }

    fn for_coding_system(mgr: &CodingSystemManager, name: &str, mode: SymbolMode) -> Option<Self> {
        let resolved_name = resolve_runtime_name(mgr, name)?;
        if let Some(bucket) = runtime_bucket_name(mgr, &resolved_name)
            && let Some(info) = mgr.get(&bucket)
        {
            return Some(Self::from_metadata(&info, mode));
        }
        let charsets = coding_system_charset_list_syms(mgr, name, mode)?;
        Some(Self::from_charset_list(charsets, None))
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

pub(crate) enum TranslationMatch {
    Single(u32, usize),
    Multiple(Vec<u32>, usize),
    Incomplete,
    NoMatch,
}

/// Decode matching keeps consumed units even when TO is not a character.
/// Deferred distinguishes a matched `t` target from an incomplete prefix by
/// retaining its FROM length; the producer alone owns LAST/refill policy.
pub(crate) enum DecodeTranslationMatch {
    Single(u32, usize),
    Multiple(Vec<u32>, usize),
    Fallback { from_units: usize },
    Deferred { from_units: usize },
    NoMatch,
}

pub(crate) enum DecodeTranslationStall {
    EmptyFrom,
    WorkspaceCarryover,
}

/// Bounded divergence for source-level GNU nonprogress, not an attested GNU
/// error. Do not grow the immutable charbuf or silently change match priority.
pub(crate) fn decode_translation_stalled(reason: DecodeTranslationStall) -> Flow {
    let message = match reason {
        DecodeTranslationStall::EmptyFrom => {
            "Character translation made no progress (empty FROM vector)"
        }
        DecodeTranslationStall::WorkspaceCarryover => {
            "Character translation made no progress (workspace carryover)"
        }
    };
    signal("error", vec![Value::string(message)])
}

impl DecodeTranslationMatch {
    pub(crate) fn ensure_progress(&self) -> Result<(), Flow> {
        let from_units = match self {
            Self::Single(_, n) | Self::Multiple(_, n) => *n,
            Self::Fallback { from_units } | Self::Deferred { from_units } => *from_units,
            Self::NoMatch => 1,
        };
        if from_units == 0 {
            Err(decode_translation_stalled(
                DecodeTranslationStall::EmptyFrom,
            ))
        } else {
            Ok(())
        }
    }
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

    /// Keep captured table objects live while destination preparation calls
    /// Lisp. Ordinary decodes never need these additional owning handles.
    pub(crate) fn retain_tables(&self) -> Vec<neovm_value::error::RetainedLispValue> {
        self.tables.iter().copied().map(Into::into).collect()
    }

    /// Mirror GNU `get_translation_table(attrs, encodep, &max_lookup)`
    /// (`src/coding.c:6862-6926`).
    pub(crate) fn resolve<H: TextHost>(ctx: &H, coding_name: &str, encode: bool) -> Self {
        Self::resolve_designator(
            ctx,
            ctx.coding_systems()
                .translation_table_attr(coding_name, encode),
            encode,
        )
    }
    /// Whether GNU get_translation_table would return nil, independently of
    /// whether a non-nil list contains any usable character tables. File gap
    /// shortcut eligibility tests nil, while translation matching uses tables.
    pub(crate) fn registered_table_is_nil<H: TextHost>(
        ctx: &H,
        coding: crate::encoding::RuntimeCodingSystem,
        encode: bool,
    ) -> bool {
        if ctx
            .visible_variable_value_or_nil(intern("enable-character-translation"))
            .is_nil()
        {
            return true;
        }
        let table = ctx
            .coding_systems()
            .registered_coding(coding)
            .map_or(Value::NIL, |view| view.attrs().translation_attr(encode));
        let standard = ctx.visible_variable_value_or_nil(intern(if encode {
            "standard-translation-table-for-encode"
        } else {
            "standard-translation-table-for-decode"
        }));
        if table.is_nil() {
            return standard.is_nil();
        }
        if table.is_cons() || standard.is_char_table() {
            return false;
        }
        if let Some(symbol) = table.as_symbol_id(ctx.symbol_mode()) {
            ctx.variables()
                .obarray()
                .get_property_id(symbol, intern("translation-table"))
                .unwrap_or(Value::NIL)
                .is_nil()
        } else {
            false
        }
    }

    pub(crate) fn resolve_registered<H: TextHost>(
        ctx: &H,
        coding: crate::encoding::RuntimeCodingSystem,
        encode: bool,
    ) -> Self {
        let table = ctx
            .coding_systems()
            .registered_coding(coding)
            .map_or(Value::NIL, |view| view.attrs().translation_attr(encode));
        Self::resolve_designator(ctx, table, encode)
    }
    fn resolve_designator<H: TextHost>(ctx: &H, coding_tbl: Value, encode: bool) -> Self {
        if ctx
            .visible_variable_value_or_nil(intern("enable-character-translation"))
            .is_nil()
        {
            return Self::empty();
        }
        let mode = ctx.symbol_mode();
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

    /// Lookup one decode head while matching against the original GNU int
    /// words. The caller handles annotations and supplies a nonempty slice
    /// whose first word is nonnegative. The returned scalar is the fallback
    /// after chained single-character mappings; FROM vectors still compare
    /// against the original head, not that transformed scalar.
    ///
    /// Match lengths count integer units, including any annotation words in
    /// the slice. Incomplete leaves LAST/refill policy to the producer. No
    /// Lisp values escape this call; replacement vectors own plain scalars.
    pub(crate) fn translate_decode_units(
        &self,
        original_units: &[i32],
        mode: SymbolMode,
    ) -> (u32, DecodeTranslationMatch) {
        let head = original_units[0];
        debug_assert!(head >= 0, "the producer handles annotation heads");
        let (scalar, trans) = self.lookup_step(head as u32, mode);
        let matched = if trans.is_nil() {
            DecodeTranslationMatch::NoMatch
        } else {
            Self::match_decode_translation(trans, original_units)
        };
        (scalar, matched)
    }

    /// GNU get_translation compares signed buffer words without skipping
    /// annotation packets (coding.c:6963-6991). Keep the encode matcher above
    /// separate: consume_chars prepares a different lookup buffer.
    fn match_decode_translation(trans: Value, original_units: &[i32]) -> DecodeTranslationMatch {
        if let Some(n) = trans
            .as_fixnum()
            .filter(|&n| (0..=neovm_value::emacs_char::MAX_CHAR as i64).contains(&n))
        {
            return DecodeTranslationMatch::Single(n as u32, 1);
        }
        if let Some(vector) = trans.as_vector_data() {
            let chars = vector
                .iter()
                .filter_map(|value| value.as_fixnum().map(|n| n as u32))
                .collect();
            return DecodeTranslationMatch::Multiple(chars, 1);
        }
        let mut tail = trans;
        while tail.is_cons() {
            let pair = tail.cons_car();
            tail = tail.cons_cdr();
            if !pair.is_cons() {
                continue;
            }
            let from_value = pair.cons_car();
            let Some(from) = from_value.as_vector_data() else {
                continue;
            };
            let mut matched = true;
            for (index, value) in from.iter().enumerate() {
                let Some(&word) = original_units.get(index) else {
                    // GNU stops on the first incomplete candidate; a later
                    // shorter alternative does not override this prefix.
                    return DecodeTranslationMatch::Deferred { from_units: 1 };
                };
                if value.as_fixnum() != Some(i64::from(word)) {
                    matched = false;
                    break;
                }
            }
            if !matched {
                continue;
            }
            let consumed = from.len();
            let to = pair.cons_cdr();
            if let Some(n) = to.as_fixnum() {
                return DecodeTranslationMatch::Single(n as u32, consumed);
            }
            if let Some(vector) = to.as_vector_data() {
                let chars = vector
                    .iter()
                    .filter_map(|value| value.as_fixnum().map(|n| n as u32))
                    .collect();
                return DecodeTranslationMatch::Multiple(chars, consumed);
            }
            // GNU stores FROM length before inspecting TO. Nonnumeric TO
            // retains the scalar fallback; `t` additionally defers non-LAST.
            return if to.is_t() {
                DecodeTranslationMatch::Deferred {
                    from_units: consumed,
                }
            } else {
                DecodeTranslationMatch::Fallback {
                    from_units: consumed,
                }
            };
        }
        DecodeTranslationMatch::NoMatch
    }

    /// Translate decoded Emacs multibyte bytes (`produce_chars`,
    /// `src/coding.c:7017-7075`, with `last_block = true`).
    pub(crate) fn translate_for_decode(
        &self,
        emacs_bytes: &[u8],
        mode: SymbolMode,
    ) -> Result<Vec<u8>, Flow> {
        if self.is_empty() || emacs_bytes.is_empty() {
            return Ok(emacs_bytes.to_vec());
        }
        let mut chars = Vec::with_capacity(emacs_bytes.len());
        let mut byte = 0usize;
        while byte < emacs_bytes.len() {
            let (ch, len) = neovm_value::emacs_char::string_char(&emacs_bytes[byte..]);
            chars.push(ch.code() as i32);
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
            let (c, translated) = self.translate_decode_units(&chars[idx..], mode);
            translated.ensure_progress()?;
            match translated {
                DecodeTranslationMatch::Single(tc, from_n) => {
                    push_char(tc, &mut out);
                    idx += from_n;
                }
                DecodeTranslationMatch::Multiple(tcs, from_n) => {
                    for tc in tcs {
                        push_char(tc, &mut out);
                    }
                    idx += from_n;
                }
                DecodeTranslationMatch::Fallback { from_units }
                | DecodeTranslationMatch::Deferred { from_units } => {
                    // This complete-string producer is GNU's LAST pass.
                    push_char(c, &mut out);
                    idx += from_units;
                }
                DecodeTranslationMatch::NoMatch => {
                    push_char(c, &mut out);
                    idx += 1;
                }
            }
        }
        Ok(out)
    }

    /// Translate source text for encoding while applying GNU `consume_chars`
    /// EOL expansion (`src/coding.c:7665-7728`), and remap `preferred_charsets`
    /// into the output character indices (`src/coding.c:7659-7725`).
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
        preferred_charsets: Option<&PreferredCharsetRuns>,
    ) -> (LispString, PreferredCharsetRuns) {
        let bytes = source.as_bytes();
        let multibyte = source.is_multibyte();
        let track_preferred = preferred_charsets.is_some_and(|runs| !runs.is_empty());
        let mut chars = Vec::with_capacity(bytes.len());
        let mut src_positions = Vec::with_capacity(if track_preferred { bytes.len() } else { 0 });
        let mut pos = 0usize;
        let mut char_idx = 0usize;
        while pos < bytes.len() {
            let rest = &bytes[pos..];
            let prop_pos = if multibyte { char_idx } else { pos };
            if multibyte || neovm_value::emacs_char::multibyte_length(rest, true).is_some() {
                let (c, len) = neovm_value::emacs_char::string_char(rest);
                chars.push(c.code());
                if track_preferred {
                    src_positions.push(prop_pos);
                }
                pos += len;
                char_idx += 1;
            } else {
                let b = bytes[pos];
                let code = if b < 0x80 {
                    u32::from(b)
                } else {
                    neovm_value::emacs_char::unibyte_to_char(b)
                };
                chars.push(code);
                if track_preferred {
                    src_positions.push(prop_pos);
                }
                pos += 1;
                char_idx += 1;
            }
        }

        let mut pref_cursor = preferred_charsets
            .filter(|runs| !runs.is_empty())
            .map(PreferredCharsetRuns::cursor);
        let mut out_preferred = PreferredCharsetRuns::default();
        let mut out = Vec::with_capacity(bytes.len());
        let mut out_chars = 0usize;
        let mut buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
        let mut push_char = |code: u32, out: &mut Vec<u8>, out_chars: &mut usize| {
            let n = neovm_value::emacs_char::char_string(code, &mut buf);
            out.extend_from_slice(&buf[..n]);
            *out_chars += 1;
        };
        let mut idx = 0usize;
        while idx < chars.len() {
            let out_start = out_chars;
            let active_preferred = pref_cursor
                .as_mut()
                .and_then(|cursor| cursor.at(src_positions[idx]));
            let mut c = chars[idx];
            if c == u32::from(b'\n') {
                match eol {
                    ResolvedEol::Dos => {
                        push_char(u32::from(b'\r'), &mut out, &mut out_chars);
                    }
                    ResolvedEol::Mac => {
                        c = u32::from(b'\r');
                    }
                    ResolvedEol::Unix => {}
                }
            }
            let (c, trans) = self.lookup_step(c, mode);
            if trans.is_nil() {
                push_char(c, &mut out, &mut out_chars);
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
                        push_char(tc, &mut out, &mut out_chars);
                        idx += from_n;
                    }
                    TranslationMatch::Multiple(tcs, from_n) => {
                        for tc in tcs {
                            push_char(tc, &mut out, &mut out_chars);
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
            if let Some(charset) = active_preferred {
                out_preferred.push_run(out_start, out_chars, charset);
            }
        }
        (LispString::from_emacs_bytes(out), out_preferred)
    }
}

/// One maximal source-position span `[start, end)` carrying a validated
/// `charset` text-property preference for ISO-2022 encoding
/// (`handle_charset_annotation`, `src/coding.c:7585-7603`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreferredCharsetRun {
    start: usize,
    end: usize,
    /// Physical charset identity resolved via `charset::charset_defined_identity`.
    charset: SymId,
}

/// Ordered, non-overlapping `charset` text-property runs extracted from an
/// encoding source. Empty when the source carries no valid `charset` property
/// (zero allocation on the common path).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PreferredCharsetRuns {
    runs: Vec<PreferredCharsetRun>,
}

/// Monotonic O(1)-amortized lookup cursor over [`PreferredCharsetRuns`].
pub(crate) struct PreferredCharsetCursor<'a> {
    runs: &'a [PreferredCharsetRun],
    index: usize,
}

impl PreferredCharsetCursor<'_> {
    /// Return the preferred physical charset identity at `pos`, advancing the
    /// cursor monotonically.
    #[inline]
    pub(crate) fn at(&mut self, pos: usize) -> Option<SymId> {
        while let Some(run) = self.runs.get(self.index) {
            if pos < run.start {
                return None;
            }
            if pos < run.end {
                return Some(run.charset);
            }
            self.index += 1;
        }
        None
    }
}

impl PreferredCharsetRuns {
    /// Extract validated `charset` text-property runs from `source`.
    pub(crate) fn from_source(source: &LispString, symbol_mode: SymbolMode) -> Self {
        let intervals = source.intervals();
        if intervals.is_empty() {
            return Self::default();
        }
        let charset_key = Value::symbol("charset");
        let mut out = Self::default();
        intervals.for_each_interval_from_char_pos(
            neovm_value::value::positions::CharPos0::new(0),
            |start, end, plist| {
                if let Some(val) = plist.get_eq(charset_key)
                    && let Some(sym) = val.as_symbol_id(symbol_mode)
                    && let Some(identity) =
                        crate::emacs_core::charset::charset_defined_identity(sym)
                {
                    out.push_run(start.get(), end.get(), identity);
                }
                true
            },
        );
        out
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    #[inline]
    pub(crate) fn push_run(&mut self, start: usize, end: usize, charset: SymId) {
        if start >= end {
            return;
        }
        if let Some(last) = self.runs.last_mut()
            && last.end == start
            && last.charset == charset
        {
            last.end = end;
        } else {
            self.runs.push(PreferredCharsetRun {
                start,
                end,
                charset,
            });
        }
    }

    #[inline]
    pub(crate) fn cursor(&self) -> PreferredCharsetCursor<'_> {
        PreferredCharsetCursor {
            runs: &self.runs,
            index: 0,
        }
    }

    /// Remap run boundaries after DOS EOL expansion (`\n` -> `\r\n`) on `source`.
    /// Each `\n` in `source` expands to two characters (`\r`, `\n`), shifting
    /// subsequent positions right by 1 while keeping the same preferred charset.
    pub(crate) fn remap_dos_eol(&self, source: &LispString) -> Self {
        let Some(last_end) = self.runs.last().map(|run| run.end) else {
            return Self::default();
        };
        let bytes = source.as_bytes();
        let multibyte = source.is_multibyte();
        let mut cursor = self.cursor();
        let mut out = Self::default();
        let mut byte_pos = 0usize;
        let mut src_pos = 0usize;
        let mut dst_pos = 0usize;
        while byte_pos < bytes.len() && src_pos < last_end {
            let b = bytes[byte_pos];
            let step = if !multibyte || b < 0x80 {
                1
            } else {
                neovm_value::emacs_char::string_char(&bytes[byte_pos..]).1
            };
            let dst_len = if b == b'\n' { 2 } else { 1 };
            if let Some(charset) = cursor.at(src_pos) {
                out.push_run(dst_pos, dst_pos + dst_len, charset);
            }
            byte_pos += step;
            src_pos += 1;
            dst_pos += dst_len;
        }
        out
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
    args: &[Value],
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
pub fn builtin_unencodable_char_position<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    expect_min_args("unencodable-char-position", &args, 3)?;
    expect_max_args("unencodable-char-position", &args, 5)?;

    // GNU calls `setup_coding_system (Fcheck_coding_system (coding_system))`:
    // validate first (signalling on an unknown coding system), then short-circuit
    // for raw-text which encodes every byte verbatim.
    let coding_name = coding_symbol_name(&args[2], eval.symbol_mode())?;
    if !is_known_or_derived_coding_system(eval.coding_systems(), &coding_name) {
        return Err(signal(LispCondition::CodingSystemError, vec![args[2]]));
    }
    match classify_write_coding_symbol(
        eval.coding_systems(),
        coding_symbol_id(args[2], eval.symbol_mode())?,
    ) {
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
    let ascii_compatible = eval
        .coding_systems()
        .is_ascii_compatible(&coding_name, eval.symbol_mode());

    // GNU `Funencodable_char_position` (`src/coding.c:9245-9279`): validate
    // the string/buffer range and apply the unibyte / ASCII-only fast-returns
    // BEFORE checking `COUNT` with `CHECK_FIXNAT`.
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
        if ascii_compatible && bytes.is_ascii() {
            return Ok(Value::NIL);
        }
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
        let point_min = buffer.point_min_lisp_char_pos().as_i64();
        let point_max = buffer.point_max_lisp_char_pos().as_i64();
        if !(point_min <= start && start <= end && end <= point_max) {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![Value::make_buffer(buffer.id()), args[0], args[1]],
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
        if ascii_compatible && string.as_bytes().is_ascii() {
            return Ok(Value::NIL);
        }
        (string.as_bytes().to_vec(), start)
    };

    // COUNT nil => find one (and return it bare via car); else a fixnat limit.
    let (limit, return_list) = if count.is_nil() {
        (1usize, false)
    } else {
        match count.kind() {
            ValueKind::Fixnum(n) if n >= 0 => (n as usize, true),
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("wholenump"), count],
                ));
            }
        }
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
pub(crate) fn builtin_find_coding_system(mgr: &CodingSystemManager, args: &[Value]) -> EvalResult {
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
    args: &[Value],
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
    args: &[Value],
    mode: SymbolMode,
    quoting_style: TextQuotingStyle,
) -> EvalResult {
    expect_min_args("define-coding-system-internal", &args, 13)?;

    // arg[0]: name (symbol)
    let supplied_name = coding_symbol_id(args[0], mode)?;
    let name = resolve_sym(supplied_name).to_owned();

    // GNU stores the first string character or a validated full Emacs code.
    let mnemonic = checked_coding_mnemonic(args[1])?;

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

    // GNU CHECK_LIST allows nil/cons, including an unusual user-owned tail.
    if !args[11].is_nil() && !args[11].is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), args[11]],
        ));
    }
    // Temporary definition inputs, discarded after compiled slots are captured.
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

    // GNU coding.c:11452-11458 accepts only nil or unix/dos/mac.
    // Subsidiary vectors are output metadata, never valid definition input.
    let eol_type = if args[12].is_nil() {
        EolType::Undecided
    } else {
        EolType::from_specified_symbol_value(&args[12], mode)
            .ok_or_else(|| signal("error", vec![Value::string("Invalid eol-type")]))?
    };

    // Build the base coding system info.
    let mut info = CodingSystemInfo::new(&name, resolve_sym(coding_type), mnemonic, eol_type);
    info.name = supplied_name;
    info.coding_type = coding_type;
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

    // GNU's compiled slots and public graph have independent lifetimes.
    let category = compute_coding_category(&info, mode);
    let ascii = definition_ascii_compat_value(&info, args[4], mode);
    info.ascii_compatible_p = ascii.is_truthy();
    info.int_properties.insert(COMPILED_ASCII_COMPAT_KEY, ascii);
    info.int_properties
        .insert(COMPILED_CATEGORY_KEY, Value::symbol(category));
    info.int_properties.insert(
        COMPILED_DEFAULT_CHAR_KEY,
        if args[9].is_nil() {
            Value::fixnum(32)
        } else {
            args[9]
        },
    );
    let head = Value::cons(
        Value::from_sym_id(WellKnown::KeywordCodingAsciiCompatibleP.id()),
        Value::cons(
            ascii,
            Value::cons(
                Value::from_sym_id(WellKnown::KeywordCodingCategory.id()),
                Value::cons(Value::symbol(category), args[11]),
            ),
        ),
    );
    info.int_properties.insert(PUBLIC_PLIST_KEY, head);
    // The head is the sole root of ordinary public keys/values. Retaining
    // copied maps or the old tail here would keep destructively unlinked
    // values alive and create a second authority for public metadata.
    info.properties.clear();
    info.int_properties.remove(&PLIST_VERBATIM_KEY);
    info.int_properties.remove(&PUT_OVERRIDES_KEY);

    // Register the base coding system.
    let base_sym = supplied_name;
    mgr.register_definition(supplied_name, info);

    // Mirror GNU `src/coding.c:11373,11396`: track the most recently defined
    // `shift-jis` and `big5` coding systems for `decode/encode-{sjis,big5}-char`.
    match resolve_sym(coding_type) {
        "shift-jis" => mgr.sjis_coding = Some(base_sym),
        "big5" => mgr.big5_coding = Some(base_sym),
        _ => {}
    }

    Ok(Value::NIL)
}

/// `(define-coding-system-alias ALIAS CODING-SYSTEM)` -- register ALIAS for
/// CODING-SYSTEM and return nil.
#[doc(hidden)]
pub fn builtin_define_coding_system_alias(
    mgr: &mut CodingSystemManager,
    args: &[Value],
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
    args: &[Value],
    mode: SymbolMode,
) -> Result<Vec<SymId>, Flow> {
    expect_args("define-coding-system-alias", &args, 2)?;
    let alias = coding_symbol_id(args[0], mode)?;
    if args[1].is_nil() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("coding-system-p"), args[1]],
        ));
    }
    let target = coding_symbol_id(args[1], mode)?;
    fn publish(
        stage: &mut registry::RegistryStage<'_, CodingAttrs>,
        alias: SymId,
        target: SymId,
        names: &mut Vec<SymId>,
    ) -> Result<(), Flow> {
        let id = stage.view().binding(target).ok_or_else(|| {
            signal(
                LispCondition::CodingSystemError,
                vec![Value::symbol(target)],
            )
        })?;
        stage.pin_spec(id).map_err(|e| {
            signal(
                "error",
                vec![Value::string(format!("Invalid coding spec: {e:?}"))],
            )
        })?;
        let eol = stage.view().spec(id).unwrap().eol;
        stage.append_alias(id, alias).map_err(|e| {
            signal(
                "error",
                vec![Value::string(format!("Invalid coding aliases: {e:?}"))],
            )
        })?;
        if let RegisteredEol::Subsidiaries(children) = eol {
            for (suffix, child) in ["-unix", "-dos", "-mac"].into_iter().zip(children) {
                publish(
                    stage,
                    intern(&format!("{}{suffix}", resolve_sym(alias))),
                    child,
                    names,
                )?;
            }
        }
        stage.bind(alias, id).map_err(|e| {
            signal(
                "error",
                vec![Value::string(format!("Invalid coding alias: {e:?}"))],
            )
        })?;
        names.push(alias);
        Ok(())
    }
    mgr.invalidate_lookup_cache();
    let mut stage = mgr.registry.stage();
    let mut names = Vec::new();
    publish(&mut stage, alias, target, &mut names)?;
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
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    builtin_set_coding_system_priority_with_category_updates(mgr, args, mode)
        .map(|(value, _)| value)
}

/// Like [`builtin_set_coding_system_priority`], also returning the
/// `(coding-category-*, coding-system-arg)` pairs whose Lisp variables GNU
/// `Fset_coding_system_priority` updates (`src/coding.c:10911`).
#[doc(hidden)]
pub fn builtin_set_coding_system_priority_with_category_updates(
    mgr: &mut CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> Result<(Value, Vec<(&'static str, Value)>), Flow> {
    if args.is_empty() {
        return Ok((Value::NIL, Vec::new()));
    }

    // Validate and resolve each argument to its category + the coding system
    // name to bind to that category (GNU `CHECK_CODING_SYSTEM_GET_SPEC`).
    let mut requested: Vec<(&'static str, SymId, Value)> = Vec::with_capacity(args.len());
    for arg in args {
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
        requested.push((category, intern(&name), *arg));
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
    let mut category_updates: Vec<(&'static str, Value)> = Vec::with_capacity(requested.len());
    for (category, bound, arg) in &requested {
        if fronted.insert(category) {
            // GNU rebinds the category to the named system (`coding.c:10911`).
            reordered.push(*bound);
            category_updates.push((*category, *arg));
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
    Ok((Value::NIL, category_updates))
}

/// Return the base (no-EOL) coding-system name that GNU would store in the
/// priority list for `name`, resolving aliases and EOL variants.
fn coding_system_base_name(mgr: &CodingSystemManager, name: &str) -> String {
    let selected = resolve_runtime_name(mgr, name)
        .unwrap_or_else(|| normalize_coding_name_for_lookup(name).to_owned());
    mgr.resolve(&selected)
        .map(|id| resolve_sym(id).to_owned())
        .unwrap_or(selected)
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

/// All GNU `coding-category-*` Lisp variable names (`src/coding.c:11844-11887`).
#[doc(hidden)]
pub const CODING_CATEGORY_NAMES: [&str; CODING_CAT_MAX] = [
    "coding-category-iso-7",
    "coding-category-iso-7-tight",
    "coding-category-iso-8-1",
    "coding-category-iso-8-2",
    "coding-category-iso-7-else",
    "coding-category-iso-8-else",
    "coding-category-utf-8-auto",
    "coding-category-utf-8",
    "coding-category-utf-8-sig",
    "coding-category-utf-16-auto",
    "coding-category-utf-16-be",
    "coding-category-utf-16-le",
    "coding-category-utf-16-be-nosig",
    "coding-category-utf-16-le-nosig",
    "coding-category-charset",
    "coding-category-sjis",
    "coding-category-big5",
    "coding-category-ccl",
    "coding-category-emacs-mule",
    "coding-category-raw-text",
    "coding-category-undecided",
];

/// Map a category enum index back to its category symbol name (inverse of
/// `coding_cat_index`).  Used to build `coding-category-list`.
fn coding_cat_name(cat: usize) -> Option<&'static str> {
    CODING_CATEGORY_NAMES.get(cat).copied()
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
    utf8_extent: CanonicalUtf8Extent,
}

/// Strict scalar UTF-8 extent. The detector also accepts raw C0/C1 forms,
/// overlong encodings, surrogates and out-of-Unicode four-byte sequences;
/// those retain the existing decoder path. Five-byte forms are rejected
/// outright rather than accepted with unavailable reuse evidence.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum CanonicalUtf8Extent {
    #[default]
    Unavailable,
    Partial,
    Complete {
        chars: usize,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CanonicalUtf8 {
    Supported,
    Unsupported,
}

/// `latin-extra-code-table` entry test (mule-conf.el sets 0x91-0x96).
fn latin_extra_code_p(c: u8) -> bool {
    matches!(c, 0x91..=0x96)
}

/// `emacs_mule_bytes[c]`: bytes consumed by an emacs-mule leading code
/// (coding.c:11725 + charset.c:1183).  Built from the charset registry's
/// historical definition writes and initial defaults.
fn emacs_mule_bytes(c: u8) -> i32 {
    i32::from(super::charset::emacs_mule_leading_code_bytes(c))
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

/// True iff every byte in `word` is printable ASCII (`0x20..=0x7F`):
/// neither high-bit (`>= 0x80`) nor control (`< 0x20`, including `\0`, `\n`,
/// `\r`, `ESC`, `SO`, `SI`).
///
/// Proof: when `(word & HIGH_BITS) == 0`, every byte `b < 0x80`. Subtracting
/// `0x20` from each lane borrows into bit 7 iff that lane has `b < 0x20`; the
/// least-significant lane with `b < 0x20` receives no incoming borrow, so its
/// bit 7 is guaranteed `1`.
#[inline]
fn is_printable_ascii_word(word: u64) -> bool {
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    const CTRL_FLOOR: u64 = 0x2020_2020_2020_2020;
    ((word & HIGH_BITS) | (word.wrapping_sub(CTRL_FLOOR) & HIGH_BITS)) == 0
}

/// Port of coding.c `detect_coding_utf_8`.
fn detect_utf_8<const CARRY_FILE_GAP: bool>(
    bytes: &[u8],
    head_ascii: usize,
    multibytep: bool,
    block: SourceBlock,
    di: &mut DetectInfo,
) -> bool {
    di.checked |= MASK_UTF_8;
    if CARRY_FILE_GAP {
        di.utf8_extent = CanonicalUtf8Extent::Unavailable;
    }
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
    let mut canonical = if !multibytep && !bom_found {
        CanonicalUtf8::Supported
    } else {
        CanonicalUtf8::Unsupported
    };
    let mut src = DetectSrc::new(bytes, start, multibytep);

    loop {
        // Fast 8-byte ASCII skip for raw external bytes (`!multibytep`): every
        // byte `< 0x80` (including `\r`, `\n`, `\t`, `\0`) advances both `pos`
        // and `nchars` by 1 and leaves `canonical` unchanged.
        if !multibytep {
            while src.pos + 8 <= nbytes {
                let word = u64::from_ne_bytes(
                    bytes[src.pos..src.pos + 8]
                        .try_into()
                        .expect("8-byte slice"),
                );
                if (word & 0x8080_8080_8080_8080) != 0 {
                    break;
                }
                src.pos += 8;
                nchars += 8;
            }
        }
        let src_base = src.pos;
        let Some(c) = src.next() else {
            return detect_utf_8_no_more::<CARRY_FILE_GAP>(
                nbytes, src_base, src.pos, bom_found, nchars, canonical, block, di,
            );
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
            return detect_utf_8_no_more::<CARRY_FILE_GAP>(
                nbytes, src_base, src.pos, bom_found, nchars, canonical, block, di,
            );
        };
        if c1 < 0 || (c1 as u8 & 0xC0) != 0x80 {
            di.rejected |= MASK_UTF_8;
            return false;
        }
        if (c & 0xE0) == 0xC0 {
            if CARRY_FILE_GAP && c < 0xC2 {
                canonical = CanonicalUtf8::Unsupported;
            }
            nchars += 1;
            continue;
        }
        let Some(c2) = src.next() else {
            return detect_utf_8_no_more::<CARRY_FILE_GAP>(
                nbytes, src_base, src.pos, bom_found, nchars, canonical, block, di,
            );
        };
        if c2 < 0 || (c2 as u8 & 0xC0) != 0x80 {
            di.rejected |= MASK_UTF_8;
            return false;
        }
        if (c & 0xF0) == 0xE0 {
            if CARRY_FILE_GAP
                && ((c == 0xE0 && c1 < 0xA0)
                || (c == 0xED && c1 >= 0xA0)
                // Exact three-byte BOM is not `bom_found` in GNU, but it
                // remains outside the bounded no-signature reuse contract.
                || (src_base == 0 && c == 0xEF && c1 == 0xBB && c2 == 0xBF))
            {
                canonical = CanonicalUtf8::Unsupported;
            }
            nchars += 1;
            continue;
        }
        let Some(c3) = src.next() else {
            return detect_utf_8_no_more::<CARRY_FILE_GAP>(
                nbytes, src_base, src.pos, bom_found, nchars, canonical, block, di,
            );
        };
        if c3 < 0 || (c3 as u8 & 0xC0) != 0x80 {
            di.rejected |= MASK_UTF_8;
            return false;
        }
        if (c & 0xF8) == 0xF0 {
            if CARRY_FILE_GAP && (c > 0xF4 || (c == 0xF0 && c1 < 0x90) || (c == 0xF4 && c1 >= 0x90))
            {
                canonical = CanonicalUtf8::Unsupported;
            }
            nchars += 1;
            continue;
        }
        let Some(c4) = src.next() else {
            return detect_utf_8_no_more::<CARRY_FILE_GAP>(
                nbytes, src_base, src.pos, bom_found, nchars, canonical, block, di,
            );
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
fn detect_utf_8_no_more<const CARRY_FILE_GAP: bool>(
    nbytes: usize,
    src_base: usize,
    src: usize,
    bom_found: bool,
    nchars: usize,
    canonical: CanonicalUtf8,
    block: SourceBlock,
    di: &mut DetectInfo,
) -> bool {
    if CARRY_FILE_GAP {
        di.utf8_extent = if src_base < src {
            CanonicalUtf8Extent::Partial
        } else if src_base == nbytes && canonical == CanonicalUtf8::Supported {
            CanonicalUtf8Extent::Complete { chars: nchars }
        } else {
            CanonicalUtf8Extent::Unavailable
        };
    }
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
pub(crate) struct CharsetDetectionPlan {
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
    detect_highest_coding_system_with_file_evidence::<false>(
        mgr,
        bytes,
        block,
        mode,
        inhibit_null,
        prefer_utf_8,
    )
    .0
}

fn detect_highest_coding_system_with_file_evidence<const CARRY_FILE_GAP: bool>(
    mgr: &CodingSystemManager,
    bytes: &[u8],
    block: SourceBlock,
    mode: SymbolMode,
    inhibit_null: bool,
    prefer_utf_8: bool,
) -> (DetectedBase, FileUtf8Evidence) {
    let bindings = coding_category_bindings(mgr, mode);
    let scan = scan_undecided::<CARRY_FILE_GAP>(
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
    (
        detect_coding_found(mgr, &bindings.priorities, &bindings.systems, &scan, mode),
        scan.file_utf8,
    )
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
    let eol = match detect_eol_seen(bytes) {
        DetectedEol::Lf => FixedEol::Unix,
        DetectedEol::Crlf => FixedEol::Dos,
        DetectedEol::Cr => FixedEol::Mac,
        DetectedEol::None => return detected,
    };
    let rewrite = |value: Value| -> Value {
        value
            .as_bare_symbol_id()
            .and_then(|symbol| mgr.canonical_name_for_detected_eol(symbol, eol))
            .map_or(value, Value::from_sym_id)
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
    file_utf8: FileUtf8Evidence,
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
fn scan_undecided<const CARRY_FILE_GAP: bool>(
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
    let mut file_eol = FileUtf8Eol::None;

    // ASCII skip loop (coding.c:8732).  ISO escape early-detection runs the ISO
    // detector when an ESC/SI/SO appears before any 8-bit byte.
    let mut i = 0usize;
    while i < bytes.len() {
        // Skip 8-byte chunks of printable ASCII (`0x20..=0x7F`): none of them
        // can be 8-bit, NUL, EOL (`\r`/`\n`), or ISO-2022 escape (`ESC`/`SO`/`SI`).
        if !eight_bit_found {
            while i + 8 <= bytes.len() {
                let word = u64::from_ne_bytes(bytes[i..i + 8].try_into().expect("8-byte slice"));
                if !is_printable_ascii_word(word) {
                    break;
                }
                i += 8;
                head_ascii += 8;
            }
            if i >= bytes.len() {
                break;
            }
        } else {
            while i + 8 <= bytes.len() {
                let word = u64::from_ne_bytes(bytes[i..i + 8].try_into().expect("8-byte slice"));
                if !is_printable_ascii_word(word) {
                    break;
                }
                i += 8;
            }
            if i >= bytes.len() {
                break;
            }
        }
        let c = bytes[i];
        if c & 0x80 != 0 {
            eight_bit_found = true;
            if null_byte_found {
                break;
            }
        } else if c < 0x20 {
            if CARRY_FILE_GAP {
                file_eol.note(c);
            }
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
                && detect_utf_8::<CARRY_FILE_GAP>(bytes, head_ascii, multibytep, block, &mut di)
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
                    run_detector::<CARRY_FILE_GAP>(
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

    let file_utf8 = if CARRY_FILE_GAP && i == bytes.len() {
        match di.utf8_extent {
            CanonicalUtf8Extent::Complete { chars } => FileUtf8Evidence::Complete {
                chars,
                eol: file_eol,
            },
            CanonicalUtf8Extent::Partial => FileUtf8Evidence::Partial,
            CanonicalUtf8Extent::Unavailable => FileUtf8Evidence::Unavailable,
        }
    } else {
        FileUtf8Evidence::Unavailable
    };
    UndecidedScan {
        file_utf8,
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
        file_utf8: _,
    } = scan_undecided::<false>(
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
fn run_detector<const CARRY_FILE_GAP: bool>(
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
        detect_utf_8::<CARRY_FILE_GAP>(bytes, head_ascii, multibytep, block, di)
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
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    detect_coding_string_with_null_policy(mgr, &args, mode, false)
}

/// Detect with the evaluator's current dynamic NUL-inhibition binding.
pub fn builtin_detect_coding_string_in_context<H: TextHost>(ctx: &H, args: &[Value]) -> EvalResult {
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
    args: &[Value],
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
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    detect_coding_region_with_null_policy(mgr, buffers, &args, mode, false)
}

/// Detect a region using the evaluator's current dynamic NUL-inhibition binding.
pub fn builtin_detect_coding_region_in_context<H: TextHost>(ctx: &H, args: &[Value]) -> EvalResult {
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
    args: &[Value],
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
pub fn builtin_keyboard_coding_system(mgr: &CodingSystemManager, args: &[Value]) -> EvalResult {
    expect_max_args("keyboard-coding-system", &args, 1)?;
    Ok(Value::symbol(mgr.keyboard_coding))
}

/// `(terminal-coding-system &optional TERMINAL)` -- return the current
/// terminal coding system. The TERMINAL argument is ignored.
#[doc(hidden)]
pub fn builtin_terminal_coding_system(mgr: &CodingSystemManager, args: &[Value]) -> EvalResult {
    expect_max_args("terminal-coding-system", &args, 1)?;
    Ok(Value::symbol(mgr.terminal_coding))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// `(set-keyboard-coding-system CODING-SYSTEM &optional TERMINAL)` -- set the
/// keyboard coding system. Raw TTY byte batches are decoded incrementally with
/// this coding system before entering the key-sequence translation maps.
pub(crate) fn builtin_set_keyboard_coding_system(
    mgr: &mut CodingSystemManager,
    args: &[Value],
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
    args: &[Value],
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
    args: &[Value],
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
    args: &[Value],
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
    args: &[Value],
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
pub fn builtin_text_quoting_style<H: TextHost>(eval: &H, args: &[Value]) -> EvalResult {
    context_text_quoting_style(eval, args)
}

/// `(set-text-conversion-style STYLE &optional WHERE)` -- set conversion style.
/// NeoVM currently accepts all values and returns nil.
#[doc(hidden)]
pub fn builtin_set_text_conversion_style(args: &[Value]) -> EvalResult {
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
    args: &[Value],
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
    if let Some(canonical) = mgr.bound_name(normalized) {
        return Some(resolve_sym(canonical).to_string());
    }

    let eol = EolType::from_suffix(normalized)?;
    let base = strip_eol_suffix(normalized);
    let canonical_base = mgr.bound_name(base)?;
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
    if mgr.bound_name(&derived).is_some() && derived.ends_with(eol.suffix()) {
        Some(derived)
    } else {
        None
    }
}

fn canonical_runtime_name(mgr: &CodingSystemManager, name: &str) -> Option<String> {
    resolve_runtime_name(mgr, name)
}
fn runtime_bucket_name(mgr: &CodingSystemManager, name: &str) -> Option<String> {
    resolve_runtime_name(mgr, name)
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
    mgr.metadata_symbol(sym)
        .is_some_and(|info| info.name == sym)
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
    args: &[Value],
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
#[cfg(test)]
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

#[cfg(test)]
mod bootstrap_reference_coherence_tests {
    use super::*;

    #[test]
    fn bootstrap_coding_designators_use_captured_definition_symbols() {
        crate::test_utils::init_test_tracing();
        // Source-permitted constructor schedule modeled without uninterning
        // globals: definitions retain one identity, while later literal
        // references hold different namesakes. This is not an observed race.
        let mut definitions = bootstrap::BootstrapDefinitions::new();
        let original_priority = definitions.priority.clone();
        let mut captured = FxHashMap::default();
        for info in &mut definitions.systems {
            let spelling = resolve_sym(info.name).to_owned();
            info.name = neovm_value::intern::make_uninterned_symbol(&spelling);
            captured.insert(spelling, info.name);
        }
        for (alias, target) in &mut definitions.aliases {
            let spelling = resolve_sym(*alias).to_owned();
            *alias = neovm_value::intern::make_uninterned_symbol(&spelling);
            captured.insert(spelling, *alias);
            *target = neovm_value::intern::make_uninterned_symbol(resolve_sym(*target));
        }
        let mut bom_references = Vec::new();
        for info in &definitions.systems {
            for key in [UTF_BOM_KEY_FIRST, UTF_BOM_KEY_SECOND] {
                if let Some(reference) = info
                    .int_properties
                    .get(&key)
                    .and_then(|value| value.as_symbol_id(SymbolMode::Bare))
                {
                    if let Some(&expected) = captured.get(resolve_sym(reference)) {
                        assert_ne!(
                            reference, expected,
                            "fixture must contain distinct explicit designator IDs"
                        );
                        bom_references.push((info.name, key, expected));
                    }
                }
            }
        }
        assert!(!bom_references.is_empty());
        let manager = CodingSystemManager::from_bootstrap_definitions(definitions);
        let mut mismatches = Vec::new();
        {
            let mut check = |role: String, actual: SymId, expected: SymId| {
                assert!(
                    manager.registry.binding(expected).is_some(),
                    "captured declared target must be bound"
                );
                if actual != expected || manager.registry.binding(actual).is_none() {
                    mismatches.push(format!(
                        "{role}: actual {actual:?}, expected captured {expected:?}"
                    ));
                }
            };
            check(
                "keyboard".into(),
                manager.keyboard_coding,
                captured["no-conversion"],
            );
            check(
                "terminal".into(),
                manager.terminal_coding,
                captured["undecided"],
            );
            check(
                "big5".into(),
                manager.big5_coding.expect("native Big5 selection"),
                captured["chinese-big5"],
            );
            assert_eq!(manager.priority.len(), original_priority.len());
            for (index, &actual) in manager.priority.iter().enumerate() {
                let original = original_priority[index];
                match captured.get(resolve_sym(original)) {
                    Some(&expected) => check(format!("priority[{index}]"), actual, expected),
                    None => assert_eq!(
                        actual, original,
                        "intentionally unbound priority defaults remain unchanged"
                    ),
                }
            }
            for (definition, key, expected) in bom_references {
                let attrs = manager
                    .metadata_symbol(definition)
                    .expect("captured definition metadata");
                let actual = attrs.int_properties[&key]
                    .as_symbol_id(SymbolMode::Bare)
                    .expect("native BOM target is a symbol");
                check(
                    format!("BOM {} slot {key}", resolve_sym(definition)),
                    actual,
                    expected,
                );
            }
        }
        assert!(
            mismatches.is_empty(),
            "constructor coding-designator coherence failures: {mismatches:#?}"
        );
    }
}
