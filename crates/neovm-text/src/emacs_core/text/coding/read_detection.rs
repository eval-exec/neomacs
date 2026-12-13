//! Registered read-coding selection and setup policy.
//!
//! GNU detects before conversion, preserving the difference between replacing
//! a decoder and changing only its reported category identity. EOL is resolved
//! after the lower codec has produced characters.

use super::{CodingSystemManager, EolType};
use crate::encoding::{CodingReadSelection, RuntimeCodingSystem};
use neovm_value::intern::intern;

/// Scalar conclusions collected during the existing file detection reads.
/// Complete describes the entire source even when detection used `More`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FileUtf8Evidence {
    #[default]
    Unavailable,
    Partial,
    Complete {
        chars: usize,
        eol: FileUtf8Eol,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FileUtf8Eol {
    #[default]
    None,
    Lf,
    CarriageReturn,
}

impl FileUtf8Eol {
    pub(super) fn note(&mut self, byte: u8) {
        match byte {
            b'\r' => *self = Self::CarriageReturn,
            b'\n' if *self == Self::None => *self = Self::Lf,
            _ => {}
        }
    }
}

/// Evidence stays attached to the exact immutable source that was scanned.
/// Only read selection can construct this; consumers cannot attach a trusted
/// count to another slice. It retains no Lisp value or buffer reference.
pub(crate) struct DetectedFileInput<'a> {
    bytes: &'a [u8],
    evidence: FileUtf8Evidence,
}

impl<'a> DetectedFileInput<'a> {
    pub(crate) fn bytes(&self) -> &'a [u8] {
        self.bytes
    }
    /// The detection evidence bound to this exact source. The fast-branch
    /// constructors read it without consuming the source, so one
    /// `DetectedFileInput` can feed both the unchanged-bytes proof and the
    /// ASCII-gap proof.
    pub(crate) fn evidence(&self) -> FileUtf8Evidence {
        self.evidence
    }
    #[cfg(test)]
    pub(crate) fn into_parts(self) -> (&'a [u8], FileUtf8Evidence) {
        (self.bytes, self.evidence)
    }
}

pub(crate) struct FileReadSelection<'a> {
    selection: Option<CodingReadSelection>,
    input: DetectedFileInput<'a>,
}

impl<'a> FileReadSelection<'a> {
    pub(crate) fn selection(&self) -> Option<CodingReadSelection> {
        self.selection
    }
    pub(crate) fn into_input(self) -> DetectedFileInput<'a> {
        self.input
    }
}

pub(crate) fn select(
    coding_systems: &CodingSystemManager,
    coding_system: RuntimeCodingSystem,
    bytes: &[u8],
    block: super::SourceBlock,
    mode: neovm_value::tagged::SymbolMode,
    global: bool,
) -> Option<CodingReadSelection> {
    select_with_evidence::<false>(coding_systems, coding_system, bytes, block, mode, global)
        .selection
}

pub(crate) fn select_for_file_gap<'a>(
    coding_systems: &CodingSystemManager,
    coding_system: RuntimeCodingSystem,
    bytes: &'a [u8],
    block: super::SourceBlock,
    mode: neovm_value::tagged::SymbolMode,
    global: bool,
) -> FileReadSelection<'a> {
    select_with_evidence::<true>(coding_systems, coding_system, bytes, block, mode, global)
}

fn select_with_evidence<'a, const CARRY_FILE_GAP: bool>(
    coding_systems: &CodingSystemManager,
    coding_system: RuntimeCodingSystem,
    bytes: &'a [u8],
    block: super::SourceBlock,
    mode: neovm_value::tagged::SymbolMode,
    global: bool,
) -> FileReadSelection<'a> {
    let eol = runtime_coding_eol(coding_systems, coding_system);
    let mut evidence = FileUtf8Evidence::Unavailable;
    let selection = match coding_systems
        .registered_coding(coding_system)
        .and_then(|view| view.attrs().undecided_null_policy(global))
    {
        Some(inhibit_null) => {
            let (detected, collected) = detect_undecided_coding::<CARRY_FILE_GAP>(
                coding_systems,
                bytes,
                coding_systems
                    .registered_coding(coding_system)
                    .is_some_and(|view| view.attrs().prefers_utf8()),
                inhibit_null,
                block,
                mode,
            );
            use super::DetectedBase;
            match detected {
                DetectedBase::Unchanged => None,
                DetectedBase::IdentityOnly(name) => Some(CodingReadSelection::IdentityOnly(
                    RuntimeCodingSystem::from_symbol(name),
                )),
                DetectedBase::Rebase(name) => {
                    evidence = collected;
                    Some(CodingReadSelection::Rebase(inherit_detection_eol(
                        coding_systems,
                        RuntimeCodingSystem::from_symbol(name),
                        eol,
                    )))
                }
            }
        }
        // BOM-auto selection has no file proof. Keep its existing decoder,
        // including the strict three-byte BOM boundary, on the ordinary path.
        None => {
            detect_bom_auto_coding(coding_systems, coding_system, bytes, block, mode).map(|found| {
                CodingReadSelection::Rebase(inherit_detection_eol(coding_systems, found, eol))
            })
        }
    };
    FileReadSelection {
        selection,
        input: DetectedFileInput { bytes, evidence },
    }
}

pub(crate) fn runtime_coding_eol(
    systems: &super::CodingSystemManager,
    coding: RuntimeCodingSystem,
) -> EolType {
    systems
        .registered_coding(coding)
        .map_or(EolType::Undecided, |view| view.eol_type())
}

/// Inherit fixed EOL by selecting the actual registered subsidiary symbol.
fn inherit_detection_eol(
    systems: &super::CodingSystemManager,
    selected: RuntimeCodingSystem,
    requested: EolType,
) -> RuntimeCodingSystem {
    let Some(index) = requested.specified_index() else {
        return selected;
    };
    systems
        .registered_coding(selected)
        .and_then(|view| view.subsidiaries())
        .map_or(selected, |names| {
            RuntimeCodingSystem::from_symbol(names[index as usize])
        })
}

/// Resolve `undecided` / `prefer-utf-8` to a concrete coding system by
/// inspecting the byte pattern, mirroring GNU's `detect_coding`: walk the
/// configured detection categories in priority order and return the first
/// defined coding system whose category accepts the bytes.
fn detect_undecided_coding<const CARRY_FILE_GAP: bool>(
    coding_systems: &super::CodingSystemManager,
    bytes: &[u8],
    prefer_utf_8: bool,
    inhibit_null: bool,
    block: super::SourceBlock,
    mode: neovm_value::tagged::SymbolMode,
) -> (super::DetectedBase, FileUtf8Evidence) {
    if CARRY_FILE_GAP {
        super::detect_highest_coding_system_with_file_evidence::<true>(
            coding_systems,
            bytes,
            block,
            mode,
            inhibit_null,
            prefer_utf_8,
        )
    } else {
        (
            super::detect_highest_coding_system_for_unibyte_bytes(
                coding_systems,
                bytes,
                block,
                mode,
                inhibit_null,
                prefer_utf_8,
            ),
            FileUtf8Evidence::Unavailable,
        )
    }
}

/// The BOM-detecting arms of GNU's `detect_coding` (src/coding.c:6702-6742).
///
/// Two coding systems are "auto" in a way `undecided` is not: their `:bom`
/// property is a CONS of the two concrete systems the byte-order mark chooses
/// between, and their detection category is `coding_category_utf_8_auto` /
/// `coding_category_utf_16_auto` rather than `coding_category_undecided`.
/// `detect_coding` gives each its own arm, and each arm ends in
/// `setup_coding_system (found, coding)` -- so the coding system a `utf-16`
/// decode actually RUNS with, and reports, is one of the two concrete ones.
/// Measured under GNU 31.0.90:
///
/// ```text
/// (decode-coding-string "\xfe\xff\0a\0\r\0\n\0b" 'utf-16) => last-coding-system-used  utf-16be-with-signature-dos
/// (decode-coding-string "\xff\xfe" ... 'utf-16)           => last-coding-system-used  utf-16le-with-signature-dos
/// (decode-coding-string "\0a\0\r\0\n\0b" 'utf-16)         => last-coding-system-used  utf-16-dos
/// ```
///
/// The third row is the one that says what "found" means: with no BOM,
/// `detect_coding_utf_16` sets neither `CATEGORY_MASK_UTF_16_LE` nor `_BE` --
/// those two flags come ONLY from the two BOM branches (src/coding.c:1513-1526)
/// -- so `found` stays nil and the coding system keeps its own name and its own
/// default (big-endian) byte order.  The `_NOSIG` categories that the pattern
/// scan below those branches can set are a different pair of flags and the auto
/// arm does not look at them.
///
/// Returns `None` when GNU's `found` would be nil, i.e. when nothing re-bases.
fn detect_bom_auto_coding(
    coding_systems: &super::CodingSystemManager,
    coding_system: RuntimeCodingSystem,
    bytes: &[u8],
    block: super::SourceBlock,
    mode: neovm_value::tagged::SymbolMode,
) -> Option<RuntimeCodingSystem> {
    use super::BomAutoCoding;
    let attrs = coding_systems.registered_coding(coding_system)?.attrs();
    let (first, second) = attrs.bom_targets()?;
    let auto = if attrs.coding_type == intern("utf-8") {
        BomAutoCoding::Utf8 {
            signature: first,
            without_signature: second,
        }
    } else if attrs.coding_type == intern("utf-16") {
        BomAutoCoding::Utf16 {
            little: first,
            big: second,
        }
    } else {
        return None;
    };
    let found = match auto {
        // src/coding.c:6724-6742.  `coding->head_ascii = 0` and then
        // `detect_coding_utf_16`, which REFUSES an odd-length last block
        // outright (src/coding.c:1501-1507) before it looks at a signature --
        // measured, `(decode-coding-string "\xfe\xff\0" 'utf-16)` answers
        // `utf-16` and keeps U+FEFF as a character.
        BomAutoCoding::Utf16 { .. }
            if bytes.len() % 2 == 1 && matches!(block, super::SourceBlock::Last) =>
        {
            None
        }
        BomAutoCoding::Utf16 { little, big } => match bytes {
            [0xFF, 0xFE, ..] => Some(little),
            [0xFE, 0xFF, ..] => Some(big),
            _ => None,
        },
        // src/coding.c:6702-6722.  All-ASCII takes `XCDR` without even running
        // the detector; otherwise `detect_coding_utf_8` decides, and a BOM
        // takes `XCAR`.  Either way `found` is non-nil whenever the text is
        // valid UTF-8, so `utf-8-auto` re-bases to a system that is not `auto`.
        BomAutoCoding::Utf8 {
            signature,
            without_signature,
        } => {
            let mut detection = super::DetectInfo::default();
            if bytes.iter().all(|byte| byte.is_ascii()) {
                Some(without_signature)
            } else if !super::detect_utf_8::<false>(bytes, 0, false, block, &mut detection) {
                None
            } else if detection.found & super::cat_mask(super::CodingCat::Utf8Sig) != 0 {
                // GNU's strict `src + 3 < src_end` requires a following byte.
                // Exact three-byte input selects the other target, retaining U+FEFF.
                Some(signature)
            } else {
                Some(without_signature)
            }
        }
    }?;
    if found.is_nil() {
        return None;
    }
    found
        .as_symbol_id(mode)
        .map(RuntimeCodingSystem::from_symbol)
}

/// Registered setup raises detection for undecided or BOM-auto definitions.
pub(crate) fn requires_detection(mgr: &CodingSystemManager, coding: RuntimeCodingSystem) -> bool {
    mgr.registered_coding(coding).is_some_and(|view| {
        view.attrs().undecided_null_policy(false).is_some()
            || ((view.coding_type() == intern("utf-8") || view.coding_type() == intern("utf-16"))
                && view.attrs().bom_targets().is_some())
    })
}

/// GNU `CODING_ID_NAME (coding->id)` after a decode: the coding system the
/// decode reports having used, read out of the resolution that ran it.
///
/// This is the name behind `last-coding-system-used` (src/coding.c:9497 for a
/// region, :9644 for a string) and
/// behind `(process-coding-system P)` (src/process.c:6421) alike, because in
/// GNU they are one field of one object.  When `adjust_coding_eol_type` fired,
/// it is the SUBSIDIARY that call rewrote the id to -- and the subsidiary comes
/// out of the coding system's own eol vector, which holds canonical names, so
/// an alias reports its base's subsidiary (measured under GNU 31.0.90:
/// `coding-system-for-read` `latin-1` over a CR-only child answers
/// `iso-latin-1-mac`).  When it did not fire -- a concrete eol type, no
/// terminator in the text, or `inhibit-eol-conversion` -- the name is the one
/// the coding system was set up with, verbatim.
///
/// Taking the [`DecodeEolResolution`](super::DecodeEolResolution)
/// rather than re-scanning the text is what keeps the reported name and the
/// conversion the same decision: GNU makes them one call, and every caller here
/// has to make them one value.
pub(crate) fn adjusted_coding_name(
    systems: &super::CodingSystemManager,
    coding: RuntimeCodingSystem,
    eol: super::DecodeEolResolution,
) -> RuntimeCodingSystem {
    let Some(adjusted) = eol.adjusted() else {
        return coding;
    };
    let index = match adjusted {
        super::ResolvedEol::Unix => 0,
        super::ResolvedEol::Dos => 1,
        super::ResolvedEol::Mac => 2,
    };
    systems
        .registered_coding(coding)
        .and_then(|view| view.subsidiaries())
        .map_or(coding, |names| {
            RuntimeCodingSystem::from_symbol(names[index as usize])
        })
}

#[cfg(test)]
#[path = "tests/file_gap_reuse.rs"]
mod file_gap_reuse_tests;
