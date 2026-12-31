//! Portable dumper (pdump) for NeoVM.
//!
//! File-backed dumps use an mmap image container: a fixed header, build
//! fingerprint, section table, checksum, and private mmap on load.  File load
//! rebuilds the evaluator from explicit sections; it no longer deserializes a
//! monolithic `DumpContextState` payload.
//!
//! File format:
//! ```text
//! [fixed mmap image header]
//! [section table]
//! [symbol/runtime manager/root sections]
//! [heap/relocation sections]
//! ```

#![cfg_attr(not(test), deny(clippy::wildcard_enum_match_arm))]

pub(crate) mod autoloads_image;
pub(crate) mod buffer_image;
pub(crate) mod charset_image;
pub(crate) mod coding_system_image;
pub mod convert;
pub(crate) use convert::{
    materialize_and_publish_stub, stub_interactive_probe, stub_params_required_only,
    stub_required_only_arity,
};
pub(crate) mod face_image;
pub(crate) mod mapped_heap;
pub(crate) mod mmap_image;

/// Test-support facade for the re-homed rows-authority fixture: the real
/// mmap image writer/loader and its owned section types. The module stays
/// crate-private in production builds.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod mmap_image_test_support {
    pub use super::mmap_image::{
        DumpSectionKind, ImageSection, LoadedMmapImage, header_size_for_test, load_image,
        write_image,
    };
}

/// Test-support facade for the re-homed pdump mmap-reader oracle: the real
/// object-extra section decoder and the owned record it produces. The
/// module stays crate-private in production builds.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod object_extra_test_support {
    pub use super::object_extra::{ObjectExtra, load_object_extra};
}

pub(crate) mod obarray_image;
pub(crate) mod object_extra;
pub(crate) mod object_starts;
pub(crate) mod object_value_codec;
pub(crate) mod roots_image;
pub mod runtime;
pub(crate) mod runtime_managers_image;
pub(crate) mod symbol_table_image;
pub mod types;
pub(crate) mod value_fixups;

use std::path::Path;
use std::sync::OnceLock;

use self::convert::*;
use self::mmap_image::{DumpSectionKind, ImageSection};
use self::runtime::*;
use self::types::DumpContextState;
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::data::fontset_state::FontsetRegistrySnapshot;
use crate::emacs_core::eval::parked_context::ParkedContext;
use neovm_text::emacs_core::charset::{
    CharsetRegistrySnapshot, restore_charset_registry, snapshot_charset_registry,
};
#[cfg(test)]
use neovm_value::value;

// Phase 21 bump: phase 16 introduced an explicit dump-local symbol table,
// phase 17 fixed the on-disk `DumpSymbolData` layout, phase 18 stores subr
// names as dump-local name atoms instead of dump-local symbol slots,
// phase 19 stores `loads_in_progress` as Lisp strings instead of UTF-8 paths,
// phase 20 was the Phase H SymbolValue deletion (in-memory only, no wire-format
// change needed at that time), and phase 21 redesigns `DumpSymbolData` to
// drop the legacy `name`/`value`/`symbol_value`/`special`/`constant` fields
// and encode redirect + flags + value cell directly.  Old dumps are discarded
// and regenerated (no backward compatibility required per project memory S105).
// v22: LispSymbol::plist flipped to Value cons list (DumpSymbolData::plist is now DumpValue).
// v23: LispSymbol::function flipped to Value with NIL sentinel (DumpSymbolData::function is now DumpValue).
// v25: see commit history (slot/local_var_alist round-trip).
// v26: marker GNU-parity refactor (T10). DumpMarker now carries `bytepos`/`charpos`
//   directly (the legacy `position: Option<i64>` field is gone) and `DumpBuffer.markers`
//   is `Vec<DumpMarker>` walked in head→tail chain order. The retired
//   `DumpMarkerEntry` shape (per-buffer flat tuple) is no longer accepted; old v25
//   dumps fail with `UnsupportedVersion` and are regenerated from scratch
//   per the project's "no backward compat for pdump" policy.
// v27: GNU low-tag parity: fixnums use tags 010/110, cons is 011,
//   vectorlike is 101, float is 111. `Qunbound` is a noncanonical symbol
//   value, and subrs are PVEC_SUBR-like vectorlike objects instead of
//   Neomacs-only immediate tag 111 values.
// v28: Heap string bytes move out of the runtime-state bincode payload into
//   the mmap heap section, matching GNU pdumper's hot string header plus cold
//   string data split.
// v29: Vector, record, lambda, and macro slot arrays are installed from
//   mmap heap spans during file pdump load.
// v30: Cons cells are loaded as real tagged pointers into the mmap heap image
//   with external GC mark bits, matching GNU pdumper's dumped-object marking
//   model for conses instead of reconstructing them as fresh heap allocations.
// v31: Float DumpValues now refer to heap objects, and those FloatObj payloads
//   load as real tagged pointers into the mmap heap image with external GC mark
//   bits, matching GNU pdumper's `dump_float` object-shaped cold dump.
// v32: Vector, record, lambda, and macro object headers load from the mmap heap
//   image too; their slot payloads remain in mapped slot spans, mirroring GNU's
//   vectorlike header + Lisp_Object content dump shape.
// v33: String object headers also load from the mmap heap image; string bytes
//   stay in mapped byte spans and text-property roots are marked externally.
// v34: Marker and overlay vectorlike object headers load from the mmap heap
//   image and use the same external mapped-object mark bits as other dumped
//   vectorlike objects.
// v35: mmap relocations carry a tagged-value addend, and dump writes raw cons,
//   float, and vector slot payload contents into the heap image instead of
//   reserving empty arenas for load-time reconstruction.
// v36: Dump-local symbol interner metadata moves out of RuntimeState bincode
//   and into a fixed-layout SymbolTable mmap section.
// v37: Mapped heap object/slot spans move out of RuntimeState bincode. File
//   load rebuilds them from the dumped object list and the fixed heap-image
//   layout algorithm instead of deserializing five span vectors.
// v38: DumpTaggedHeap.objects moved out of RuntimeState bincode and into an
//   explicit heap/value-tag section. This intermediate section was superseded
//   by v47's ObjectStarts/ObjectExtra/ValueRelocations layout.
// v39: Obarray symbol state moves out of RuntimeState bincode and into a
//   fixed-layout Obarray mmap section.
// v40: Top-level Lisp roots move out of RuntimeState bincode and into the
//   fixed-layout Roots mmap section.
// v41: Autoload manager state moves out of RuntimeState bincode and into a
//   fixed-layout Autoloads mmap section.
// v42: Charset registry state moves out of RuntimeState bincode and into the
//   fixed-layout CharsetRegistry mmap section.
// v43: Coding-system manager state moves out of RuntimeState bincode and into
//   the fixed-layout CodingSystems mmap section.
// v44: Lisp face table state moves out of RuntimeState bincode and into the
//   fixed-layout FaceTable mmap section.
// v45: Buffer manager state moves out of RuntimeState bincode and into the
//   fixed-layout Buffers mmap section.
// v46: The remaining runtime managers move out of RuntimeState bincode and
//   into the fixed-layout RuntimeManagers mmap section. File pdumps no longer
//   write or read RuntimeState.
// v47: The monolithic HeapObjects section is removed. HeapImage keeps raw
//   object bytes, ObjectStarts records exact mapped object starts/types, and
//   ValueRelocations patches mapped value words whose value cannot be a plain
//   heap-image pointer relocation.
// v48: HeapImage pointer relocations match GNU pdumper's dump_reloc shape more
//   closely: the dump word stores the target heap offset, while compact
//   relocation metadata stores only the location offset and Lisp tag.
// v49: Symbol ValueRelocations use the same shape: the dump word stores the
//   dump-local symbol slot, and compact metadata stores only aligned location
//   offset plus fixup type. Full DumpValue fixups remain only for rare runtime
//   values such as subrs and non-mapped heap objects.
// v50: ObjectStarts span offsets and lengths use checked 32-bit dump offsets,
//   matching GNU pdumper's dump_off instead of serializing every field as u64.
// v51: ObjectExtra no longer duplicates mapped vectorlike slot counts; mapped
//   ObjectStarts slot spans are the source of truth, like GNU's mapped objects.
// v52: ObjectExtra string metadata uses checked 32-bit dump fields for sizes,
//   spans, and text-property run bounds, matching GNU pdumper's dump_off model.
// v53: ObjectExtra is sparse: category-A mapped objects come from ObjectStarts
//   and mapped heap headers instead of one semantic descriptor tag per object.
// v55: Runtime VecLikeType discriminants now mirror GNU `enum pvec_type` for
//   all shared vectorlike tags; old mmap heap headers used Neomacs-local codes.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
// v56: preserve native Boolean (`Lisp_Boolfwd`) symbol storage and rebuild
// its stable descriptor when loading the obarray image.
// v57: same for integer (`Lisp_Intfwd`) symbol storage, now that every GNU
// `DEFVAR_INT` variable is forwarded rather than a plain obarray cell.
// v58: a `Localized` symbol records WHICH forwarder `make_blv` copied into its
// BLV (`src/data.c:2112-2140`), so a `DEFVAR_BOOL`/`DEFVAR_INT` variable Lisp
// made buffer-local gets an equivalent descriptor back from the image instead
// of from a hand-maintained name list.
// v59: `DEFVAR_LISP` and `DEFVAR_KBOARD` names are `SYMBOL_FORWARDED` too, so
// the image carries their slot value and rebuilds the descriptor -- the same
// contract v56 and v57 gave Boolean and integer slots, and the same two new
// kinds for a BLV that `make_blv` copied one of them into.
// v60: full-width bytecode depth and explicit parameter-domain codecs.
// v61: two identity changes share this bump. Overlay precedence identity is
//   the overlay's creation serial (`OverlaySerial`, minted from the World's
//   counter), not the tagged object address. The image preserves each serial
//   and load resumes the counter above the largest one; a zero serial is
//   rejected. GNU's final `compare_overlays` branch is address order, which
//   GNU documents as arbitrary; later creation now deterministically wins.
//   Marker identity is the MarkerObj pointer (64-byte zero-slack arena
//   class). The object stores no integer id; the dump assigns ephemeral ids
//   in a pre-pass over every buffer's intrusive chain and records the
//   buffer's mark marker id, so marker positions, insertion types and the
//   mark round-trip. `DumpBufferManager::next_marker_id` is gone.
// v62: charset section carries GNU emacs_mule_charset/emacs_mule_bytes tables.
// v63: charset IDs are sequential physical slots; allocator state is validated.
// v64: hash-table entries are serialized as `(key, value)` `DumpValue` pairs;
//   `DumpHashKey` is removed because `HashTableStorage` indexes live `Value`s.
// v65: `DumpByteCodeFunction` adds `doc_string_object` (and mapped `ByteCodeObj`
//   grows by 8 bytes).
// v66: `DumpBufferText` adds `gap_pos_chars` and `gap_size_bytes` so dumped
//   buffers preserve GNU `own_text.gpt` and `own_text.gap_size`.
// v67: `DumpHeapObject::TsCompiledQuery` and `DumpValue::TsCompiledQuery`
//   serialize compiled tree-sitter queries `(language, source)` like GNU
//   `dump_treesit_compiled_query` (`src/pdumper.c:2244-2254`).
// v68: `DumpHeapObject::FontSpec` and `DumpValue::FontSpec` serialize opaque
//   13-slot `font-spec` pseudovectors (`PVEC_FONT`, `FONT_SPEC_MAX = 13`).
// v69: `DumpHeapObject::FontEntity` and `DumpValue::FontEntity` serialize
//   opaque 14-slot `font-entity` pseudovectors (`PVEC_FONT`, `FONT_ENTITY_MAX = 14`).
const FORMAT_VERSION: u32 = 69;

const FINGERPRINT_PLACEHOLDER: [u8; 32] = *b"NEOMACS_PDUMP_FINGERPRINT_SLOT!!";

#[repr(C)]
struct ExecutableFingerprintRecord {
    magic_start: [u8; 16],
    fingerprint: [u8; 32],
    magic_end: [u8; 16],
}

#[used]
static NEOMACS_PDUMP_FINGERPRINT_RECORD: ExecutableFingerprintRecord =
    ExecutableFingerprintRecord {
        magic_start: *b"NEOMACS-FP-START",
        fingerprint: FINGERPRINT_PLACEHOLDER,
        magic_end: *b"NEOMACS-FP-END!!",
    };

pub fn fingerprint_hex() -> &'static str {
    static HEX: OnceLock<String> = OnceLock::new();
    HEX.get_or_init(|| hex_string(&fingerprint_bytes()))
}

fn fingerprint_bytes() -> [u8; 32] {
    unsafe {
        std::ptr::read_volatile(std::ptr::addr_of!(
            NEOMACS_PDUMP_FINGERPRINT_RECORD.fingerprint
        ))
    }
}

/// Whether `xtask` has not replaced the link-time placeholder. Every such
/// binary shares one pdump identity, so a layout-sensitive cache must not
/// key on the fingerprint alone.
#[cfg(test)]
pub(crate) fn fingerprint_is_placeholder() -> bool {
    fingerprint_bytes() == FINGERPRINT_PLACEHOLDER
}

fn hex_string(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02X}");
    }
    out
}

/// The GNU `report_file_error` site an I/O failure belongs to.  GNU reports
/// a failed dump-target open as "Opening dump output" (`src/pdumper.c:4204`)
/// and a failed write of the dump image as "Could not write to dump file"
/// (`src/pdumper.c:4348`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpIoPhase {
    Open,
    Write,
}

impl DumpIoPhase {
    /// The ACTION string GNU passes to `report_file_error` at this phase.
    pub fn action(self) -> &'static str {
        match self {
            DumpIoPhase::Open => "Opening dump output",
            DumpIoPhase::Write => "Could not write to dump file",
        }
    }
}

/// Errors from dump/load operations.
#[derive(Debug, thiserror::Error)]
pub enum DumpError {
    /// An I/O failure tagged with the GNU report phase it belongs to, so the
    /// Lisp boundary can signal `report_file_error`'s condition and
    /// `(ACTION STRERROR NAME...)` DATA for the right site.
    #[error("I/O error during {phase:?}: {source}")]
    Io {
        phase: DumpIoPhase,
        #[source]
        source: std::io::Error,
    },
    #[error("not a valid pdump file (bad magic)")]
    BadMagic,
    #[error("unsupported pdump version {0}")]
    UnsupportedVersion(u32),
    #[error("pdump fingerprint mismatch (expected {expected}, found {found})")]
    FingerprintMismatch { expected: String, found: String },
    #[error("pdump checksum mismatch (corrupted file)")]
    ChecksumMismatch,
    #[error("pdump image format error: {0}")]
    ImageFormatError(String),
    #[error("serialization error: {0}")]
    SerializationError(String),
    #[error("deserialization error: {0}")]
    DeserializationError(String),
    #[error("invalid symbol trapped-write code: {0}")]
    InvalidSymbolTrappedWrite(
        #[from] num_enum::TryFromPrimitiveError<neovm_value::symbol::SymbolTrappedWrite>,
    ),
    #[error("invalid symbol interned code: {0}")]
    InvalidSymbolInterned(
        #[from] num_enum::TryFromPrimitiveError<neovm_value::symbol::SymbolInterned>,
    ),
    #[error("obarray row range overflows: offset {offset}, count {count}")]
    InvalidObarrayRowRange { offset: u64, count: u64 },
    #[error("mapped heap section is shorter than one value word")]
    MappedHeapTooShort,
    #[error("invalid symbol redirect code: {0}")]
    InvalidSymbolRedirect(
        #[from] num_enum::TryFromPrimitiveError<neovm_value::symbol::SymbolRedirect>,
    ),
    #[error("symbol redirect {found:?} does not match its value descriptor {expected:?}")]
    SymbolRedirectMismatch {
        expected: neovm_value::symbol::SymbolRedirect,
        found: neovm_value::symbol::SymbolRedirect,
    },
    #[error("invalid obarray row redirect {0:?}: only plain and alias rows are permitted")]
    InvalidObarrayRowRedirect(neovm_value::symbol::SymbolRedirect),
    #[error("invalid obarray declared-special byte {0}: expected 0 or 1")]
    InvalidObarrayDeclaredSpecial(u8),
    #[error("invalid dump section kind: {0}")]
    InvalidSectionKind(#[from] num_enum::TryFromPrimitiveError<DumpSectionKind>),
    #[error("invalid mapped vectorlike type: {0}")]
    InvalidVecLikeType(
        #[from] num_enum::TryFromPrimitiveError<neovm_value::tagged::header::VecLikeType>,
    ),
    #[error("invalid hash table test: {0}")]
    InvalidHashTableTest(#[from] num_enum::TryFromPrimitiveError<types::DumpHashTableTest>),
    #[error("invalid hash table weakness: {0}")]
    InvalidHashTableWeakness(#[from] num_enum::TryFromPrimitiveError<types::DumpHashTableWeakness>),
    #[error("invalid buffer text backend kind: {0}")]
    InvalidBufferTextBackendKind(
        #[from] num_enum::TryFromPrimitiveError<types::DumpBufferTextBackendKind>,
    ),
    #[error("invalid autoload type: {0}")]
    InvalidAutoloadType(#[from] num_enum::TryFromPrimitiveError<types::DumpAutoloadType>),
    #[error("invalid underline style: {0}")]
    InvalidUnderlineStyle(#[from] num_enum::TryFromPrimitiveError<types::DumpUnderlineStyle>),
    #[error("invalid box style: {0}")]
    InvalidBoxStyle(#[from] num_enum::TryFromPrimitiveError<types::DumpBoxStyle>),
    #[error("invalid localized forwarder: {0}")]
    InvalidLocalizedForwarder(
        #[from] num_enum::TryFromPrimitiveError<types::DumpLocalizedForwarder>,
    ),
    #[error("invalid font width: {0}")]
    InvalidFontWidth(#[from] num_enum::TryFromPrimitiveError<types::DumpFontWidth>),
    #[error("invalid font slant: {0}")]
    InvalidFontSlant(#[from] num_enum::TryFromPrimitiveError<types::DumpFontSlant>),
    #[error("invalid bytecode stack depth: {0}")]
    BytecodeStackDepth(#[source] crate::emacs_core::bytecode::StackDepthError),
    #[error("invalid bytecode parameter kind: {0}")]
    BytecodeParameterKind(#[source] num_enum::TryFromPrimitiveError<types::DumpFunctionParamsKind>),
    #[error("bytecode parameter kind and original arglist disagree")]
    BytecodeParameterShape,
}

impl From<std::io::Error> for DumpError {
    /// `?` on an I/O result defaults to the open phase: that covers the
    /// dump-target probe/temp-file creation and the load paths.  The writer
    /// tags its write-phase failures explicitly with [`DumpError::write_io`].
    fn from(source: std::io::Error) -> Self {
        DumpError::Io {
            phase: DumpIoPhase::Open,
            source,
        }
    }
}

impl DumpError {
    /// Tag an I/O failure from the dump-output write phase: GNU reports it
    /// at `src/pdumper.c:4348` with "Could not write to dump file".
    pub fn write_io(source: std::io::Error) -> Self {
        DumpError::Io {
            phase: DumpIoPhase::Write,
            source,
        }
    }
}

fn empty_lisp_string() -> types::DumpLispString {
    types::DumpLispString {
        data: Vec::new(),
        size: 0,
        size_byte: 0,
    }
}

fn empty_context_state() -> DumpContextState {
    DumpContextState {
        symbol_table: types::DumpSymbolTable {
            names: Vec::new(),
            symbols: Vec::new(),
            multibyte_ascii: Vec::new(),
        },
        tagged_heap: types::DumpTaggedHeap {
            objects: Vec::new(),
            mapped_cons: Vec::new(),
            mapped_floats: Vec::new(),
            mapped_strings: Vec::new(),
            mapped_veclikes: Vec::new(),
            mapped_slots: Vec::new(),
        },
        obarray: types::DumpObarray {
            symbols: Vec::new(),
            global_members: Vec::new(),
            function_unbound: Vec::new(),
            function_epoch: 0,
            plain_rows: None,
        },
        dynamic: Vec::new(),
        lexenv: types::DumpValue::Nil,
        features: Vec::new(),
        require_stack: Vec::new(),
        loads_in_progress: Vec::new(),
        buffers: buffer_image::empty_buffer_manager(),
        autoloads: autoloads_image::empty_autoloads(),
        custom: types::DumpCustomManager {
            auto_buffer_local_syms: Vec::new(),
            auto_buffer_local: Vec::new(),
        },
        modes: types::DumpModeRegistry {
            major_modes: Vec::new(),
            minor_modes: Vec::new(),
            buffer_major_modes: Vec::new(),
            buffer_minor_modes: Vec::new(),
            global_minor_modes: Vec::new(),
            auto_mode_alist_lisp: Vec::new(),
            auto_mode_alist: Vec::new(),
            custom_variables: Vec::new(),
            custom_groups: Vec::new(),
            fundamental_mode: types::DumpValue::Nil,
        },
        coding_systems: coding_system_image::empty_coding_system_manager(),
        charset_registry: charset_image::empty_charset_registry(),
        fontset_registry: types::DumpFontsetRegistry {
            ordered_names_lisp: Vec::new(),
            alias_to_name_lisp: Vec::new(),
            fontsets_lisp: Vec::new(),
            ordered_names: Vec::new(),
            alias_to_name: Vec::new(),
            fontsets: Vec::new(),
            generation: 0,
        },
        face_table: face_image::empty_face_table(),
        abbrevs: types::DumpAbbrevManager {
            tables_syms: Vec::new(),
            tables: Vec::new(),
            global_table_sym: None,
            global_table_name: empty_lisp_string(),
            abbrev_mode: false,
        },
        interactive: types::DumpInteractiveRegistry { specs: Vec::new() },
        rectangle: types::DumpRectangleState { killed: Vec::new() },
        standard_syntax_table: types::DumpValue::Nil,
        syntax_code_objects: types::DumpValue::Nil,
        standard_category_table: types::DumpValue::Nil,
        current_local_map: types::DumpValue::Nil,
        current_global_map: types::DumpValue::Nil,
        kmacro: types::DumpKmacroManager {
            current_macro: Vec::new(),
            last_macro: None,
            macro_ring: Vec::new(),
            counter: 0,
            counter_format_lisp: None,
            counter_format: None,
        },
        registers: types::DumpRegisterManager {
            registers: Vec::new(),
        },
        bookmarks: types::DumpBookmarkManager {
            bookmarks_lisp: Vec::new(),
            bookmarks: Vec::new(),
            recent: Vec::new(),
        },
        watchers: types::DumpVariableWatcherList {
            watchers: Vec::new(),
        },
    }
}

/// Thread-local semantic runtime state that must be restored when switching
/// back from a cloned evaluator to the live evaluator on the same thread.
#[derive(Clone, Debug)]
pub struct ActiveRuntimeSnapshot {
    charset_registry: CharsetRegistrySnapshot,
    fontset_registry: FontsetRegistrySnapshot,
}

struct RestoreCleanup;

impl Drop for RestoreCleanup {
    fn drop(&mut self) {
        finish_load_interner();
    }
}

/// Serialize the evaluator state to a pdump file.
pub fn dump_to_file(eval: &Context, path: &Path) -> Result<(), DumpError> {
    let mut state = dump_evaluator_for_restart(eval);
    let symbol_table_payload = symbol_table_image::symbol_table_section_bytes(&state.symbol_table)?;
    let heap_payload = mapped_heap::extract_mapped_heap_payloads(&mut state);
    let object_starts_payload = object_starts::build_object_starts(&state.tagged_heap)?;
    let object_extra_payload = object_extra::build_object_extra(
        &state.tagged_heap.objects,
        &state.tagged_heap.mapped_slots,
    )?;
    let value_fixups_payload =
        value_fixups::value_fixups_section_bytes(&heap_payload.value_fixups)?;
    let obarray_payload = obarray_image::obarray_section_bytes(&state.obarray)?;
    let charset_payload = charset_image::charset_section_bytes(&state.charset_registry)?;
    let coding_system_payload =
        coding_system_image::coding_system_section_bytes(&state.coding_systems)?;
    let face_payload = face_image::face_table_section_bytes(&state.face_table)?;
    let buffer_payload = buffer_image::buffer_manager_section_bytes(&state.buffers)?;
    let autoloads_payload = autoloads_image::autoloads_section_bytes(&state.autoloads)?;
    let runtime_managers_payload = runtime_managers_image::runtime_managers_section_bytes(
        &runtime_managers_image::RuntimeManagersState::from_context_state(&state),
    )?;
    let roots_payload = roots_image::roots_section_bytes(&roots_image::DumpRootState {
        dynamic: state.dynamic.clone(),
        lexenv: state.lexenv.clone(),
        features: state.features.clone(),
        require_stack: state.require_stack.clone(),
        loads_in_progress: state.loads_in_progress.clone(),
        standard_syntax_table: state.standard_syntax_table.clone(),
        syntax_code_objects: state.syntax_code_objects.clone(),
        standard_category_table: state.standard_category_table.clone(),
        current_local_map: state.current_local_map.clone(),
        current_global_map: state.current_global_map.clone(),
    })?;
    let relocation_payload = mmap_image::relocation_section_bytes(&heap_payload.relocations);

    let mut sections = Vec::with_capacity(
        11 + usize::from(!heap_payload.bytes.is_empty())
            + usize::from(!relocation_payload.is_empty()),
    );
    sections.push(ImageSection {
        kind: DumpSectionKind::SymbolTable,
        flags: 0,
        bytes: &symbol_table_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::ObjectStarts,
        flags: 0,
        bytes: &object_starts_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::ObjectExtra,
        flags: 0,
        bytes: &object_extra_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::Obarray,
        flags: 0,
        bytes: &obarray_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::CharsetRegistry,
        flags: 0,
        bytes: &charset_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::CodingSystems,
        flags: 0,
        bytes: &coding_system_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::FaceTable,
        flags: 0,
        bytes: &face_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::Buffers,
        flags: 0,
        bytes: &buffer_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::Roots,
        flags: 0,
        bytes: &roots_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::Autoloads,
        flags: 0,
        bytes: &autoloads_payload,
    });
    sections.push(ImageSection {
        kind: DumpSectionKind::RuntimeManagers,
        flags: 0,
        bytes: &runtime_managers_payload,
    });
    if !heap_payload.bytes.is_empty() {
        sections.push(ImageSection {
            kind: DumpSectionKind::HeapImage,
            flags: 0,
            bytes: &heap_payload.bytes,
        });
    }
    if !relocation_payload.is_empty() {
        sections.push(ImageSection {
            kind: DumpSectionKind::Relocations,
            flags: 0,
            bytes: &relocation_payload,
        });
    }
    if !value_fixups_payload.is_empty() {
        sections.push(ImageSection {
            kind: DumpSectionKind::ValueRelocations,
            flags: 0,
            bytes: &value_fixups_payload,
        });
    }

    mmap_image::write_image(path, &sections)
}

/// Load evaluator state from a pdump file.
///
/// This reconstructs a full `Context` from explicit mmap sections, setting up
/// thread-local pointers and resetting caches.
pub fn load_from_dump_with_proof(
    path: &Path,
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    load_from_dump_inner(path, false, proof)
}

/// Like [`load_from_dump_with_proof`], but defers opening OS poller/signal
/// descriptors until post-image activation (`ProcessManager::ensure_wait_backend`).
/// Used before a zygote `fork()` so children never share epoll/timerfd/kqueue/pipe
/// kernel objects.
pub(crate) fn load_from_dump_deferred_io_with_proof(
    path: &Path,
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    load_from_dump_inner(path, true, proof)
}

fn load_from_dump_inner(
    path: &Path,
    defer_process_wait_backend: bool,
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    // Refuse before touching symbol tables or mapping the image if another
    // live Context's heap is already installed on this thread (rt A3).
    neovm_value::tagged::gc::refuse_if_live_heap_installed();
    let load_start = std::time::Instant::now();
    let mut image = mmap_image::load_image(path)?;
    let charset_registry = preflight_image_sections(&image)?;
    image.apply_relocations()?;
    let mut eval = match load_from_mapped_image(
        &mut image,
        charset_registry,
        defer_process_wait_backend,
        proof,
    ) {
        Ok(eval) => eval,
        Err(err) => {
            // A failed load may already have installed process-lifetime
            // `LispString::borrowed_alias` symbol names into the GLOBAL
            // interner (`intern_dump_lisp_string`). Unmapping now would
            // leave those registry keys dangling — the fallback loadup's
            // very first `intern` memcmps freed memory and SEGVs. Leak the
            // mapping instead: failure is rare (version mismatch or a
            // corrupt file, once per process), and the aliases were
            // promised the image's bytes for the process lifetime.
            std::mem::forget(image);
            return Err(err);
        }
    };
    record_loaded_dump(path, load_start.elapsed());
    mark_after_pdump_load_hook_pending(&mut eval);
    eval.install_pdump_image(image);
    Ok(eval)
}

/// Validate every section contract before dump names can enter the global
/// interner. Charset metadata is parsed once here and retained for restore.
/// This does not make later heap/payload restoration transactional.
fn preflight_image_sections(
    image: &mmap_image::LoadedMmapImage,
) -> Result<types::DumpCharsetRegistry, DumpError> {
    let mut seen = std::collections::HashSet::new();
    let mut charset_registry = None;
    let mut symbol_count = None;
    for (raw_kind, section) in image.sections() {
        let kind = DumpSectionKind::try_from(raw_kind)?;
        if !seen.insert(raw_kind) {
            return Err(DumpError::ImageFormatError(format!(
                "duplicate pdump section {kind:?}"
            )));
        }
        match kind {
            DumpSectionKind::SymbolTable => {
                symbol_count = Some(symbol_table_image::validate_section_header(section)?);
            }
            DumpSectionKind::ObjectStarts => {
                object_starts::load_object_starts(section)?;
            }
            DumpSectionKind::ObjectExtra => object_extra::validate_section_header(section)?,
            DumpSectionKind::Obarray => obarray_image::validate_section_header(section)?,
            DumpSectionKind::CharsetRegistry => {
                charset_registry = Some(charset_image::load_charset_section(section)?);
            }
            DumpSectionKind::CodingSystems => {
                coding_system_image::validate_section_header(section)?
            }
            DumpSectionKind::FaceTable => face_image::validate_section_header(section)?,
            DumpSectionKind::Buffers => buffer_image::validate_section_header(section)?,
            DumpSectionKind::Roots => roots_image::validate_section_header(section)?,
            DumpSectionKind::Autoloads => autoloads_image::validate_section_header(section)?,
            DumpSectionKind::RuntimeManagers => {
                runtime_managers_image::validate_section_header(section)?
            }
            DumpSectionKind::ValueRelocations => {
                value_fixups::section_parts(section)?;
            }
            // Raw sections have no independent section version.
            DumpSectionKind::HeapImage | DumpSectionKind::Relocations => {}
            DumpSectionKind::Metadata
            | DumpSectionKind::EmacsRelocations
            | DumpSectionKind::RuntimeState => {
                return Err(DumpError::ImageFormatError(format!(
                    "retired pdump section {kind:?}"
                )));
            }
        }
    }
    for required in [
        DumpSectionKind::SymbolTable,
        DumpSectionKind::ObjectStarts,
        DumpSectionKind::ObjectExtra,
        DumpSectionKind::Obarray,
        DumpSectionKind::CharsetRegistry,
        DumpSectionKind::CodingSystems,
        DumpSectionKind::FaceTable,
        DumpSectionKind::Buffers,
        DumpSectionKind::Roots,
        DumpSectionKind::Autoloads,
        DumpSectionKind::RuntimeManagers,
    ] {
        if !seen.contains(&u32::from(required)) {
            return Err(DumpError::ImageFormatError(format!(
                "missing required pdump section {required:?}"
            )));
        }
    }
    let charset_registry = charset_registry
        .ok_or_else(|| DumpError::ImageFormatError("missing charset-registry section".into()))?;
    let symbol_count = symbol_count
        .ok_or_else(|| DumpError::ImageFormatError("missing symbol-table section".into()))?;
    charset_image::validate_symbol_bounds(&charset_registry, symbol_count)?;
    Ok(charset_registry)
}

fn load_from_mapped_image(
    image: &mut mmap_image::LoadedMmapImage,
    charset_registry: types::DumpCharsetRegistry,
    defer_process_wait_backend: bool,
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    let mut state = empty_context_state();

    let _cleanup = RestoreCleanup;
    let symbol_table_payload = image
        .section(DumpSectionKind::SymbolTable)
        .ok_or_else(|| DumpError::ImageFormatError("missing symbol-table section".into()))?;
    symbol_table_image::load_symbol_table_section(symbol_table_payload)?;
    // Take the writable heap base before any section borrow is held.
    // `LoadedSpans` keeps the object-starts bytes, so a later `&mut`
    // on the image cannot overlap that borrow. `as_mut_ptr` needs the
    // mutable borrow; the view keeps only the raw pointer.
    let mapped_heap = image
        .section_mut_ptr(DumpSectionKind::HeapImage)
        .map(|(ptr, len)| unsafe { mapped_heap::MappedHeapView::from_raw_parts(ptr, len, true) });
    let object_starts_payload = image
        .section(DumpSectionKind::ObjectStarts)
        .ok_or_else(|| DumpError::ImageFormatError("missing object-starts section".into()))?;
    let spans = object_starts::load_object_starts(object_starts_payload)?;
    let object_extra_payload = image
        .section(DumpSectionKind::ObjectExtra)
        .ok_or_else(|| DumpError::ImageFormatError("missing object-extra section".into()))?;
    let object_descriptors =
        object_extra::load_file_object_descriptors(object_extra_payload, &spans, mapped_heap)?;
    if spans.len() != object_descriptors.len() {
        return Err(DumpError::ImageFormatError(format!(
            "object-starts count {} does not match object-extra count {}",
            spans.len(),
            object_descriptors.len()
        )));
    }
    let obarray_payload = image
        .section(DumpSectionKind::Obarray)
        .ok_or_else(|| DumpError::ImageFormatError("missing obarray section".into()))?;
    state.obarray = obarray_image::load_obarray_section(obarray_payload)?;
    state.charset_registry = charset_registry;
    let coding_system_payload = image
        .section(DumpSectionKind::CodingSystems)
        .ok_or_else(|| DumpError::ImageFormatError("missing coding-systems section".into()))?;
    state.coding_systems = coding_system_image::load_coding_system_section(coding_system_payload)?;
    let face_payload = image
        .section(DumpSectionKind::FaceTable)
        .ok_or_else(|| DumpError::ImageFormatError("missing face-table section".into()))?;
    state.face_table = face_image::load_face_table_section(face_payload)?;
    let buffer_payload = image
        .section(DumpSectionKind::Buffers)
        .ok_or_else(|| DumpError::ImageFormatError("missing buffers section".into()))?;
    state.buffers = buffer_image::load_buffer_manager_section(buffer_payload)?;
    let roots_payload = image
        .section(DumpSectionKind::Roots)
        .ok_or_else(|| DumpError::ImageFormatError("missing roots section".into()))?;
    let roots = roots_image::load_roots_section(roots_payload)?;
    state.dynamic = roots.dynamic;
    state.lexenv = roots.lexenv;
    state.features = roots.features;
    state.require_stack = roots.require_stack;
    state.loads_in_progress = roots.loads_in_progress;
    state.standard_syntax_table = roots.standard_syntax_table;
    state.syntax_code_objects = roots.syntax_code_objects;
    state.standard_category_table = roots.standard_category_table;
    state.current_local_map = roots.current_local_map;
    state.current_global_map = roots.current_global_map;
    let autoloads_payload = image
        .section(DumpSectionKind::Autoloads)
        .ok_or_else(|| DumpError::ImageFormatError("missing autoloads section".into()))?;
    state.autoloads = autoloads_image::load_autoloads_section(autoloads_payload)?;
    let runtime_managers_payload = image
        .section(DumpSectionKind::RuntimeManagers)
        .ok_or_else(|| DumpError::ImageFormatError("missing runtime-managers section".into()))?;
    runtime_managers_image::load_runtime_managers_section(runtime_managers_payload)?
        .install_into(&mut state);

    let value_fixups_section = image.section(DumpSectionKind::ValueRelocations);

    let eval = reconstruct_evaluator_after_symbol_table_with_tagged_heap_parts(
        &state,
        object_descriptors,
        spans,
        mapped_heap,
        value_fixups_section,
        defer_process_wait_backend,
        proof,
    )?;
    drop(_cleanup);
    Ok(eval)
}

/// Clone a live evaluator through the pdump conversion pipeline.
///
/// This gives bootstrap/load code an isolated working evaluator with the same
/// logical runtime state, without sharing heap objects that can be mutated
/// during eager macroexpansion.
pub fn snapshot_evaluator(eval: &Context) -> DumpContextState {
    dump_evaluator(eval)
}

/// Snapshot an evaluator after activating its thread-local runtime bindings.
///
/// Use this entry point when multiple `Context`s may share the current thread.
/// The pdump conversion pipeline relies on thread-local tagged-heap state, so
/// the source evaluator must be active before we walk its heap-backed values.
pub fn snapshot_active_evaluator(eval: &mut Context) -> DumpContextState {
    eval.setup_thread_locals();
    dump_evaluator(eval)
}

/// Snapshot thread-local semantic runtime registries for the active evaluator.
///
/// Cloning an evaluator through pdump reconstructs these registries for the
/// cloned heap. Callers that later switch the current thread back to the live
/// evaluator must restore this snapshot as part of runtime reactivation.
pub fn snapshot_active_runtime(eval: &mut Context) -> ActiveRuntimeSnapshot {
    eval.setup_thread_locals();
    ActiveRuntimeSnapshot {
        charset_registry: snapshot_charset_registry(),
        fontset_registry: crate::emacs_core::eval::lifecycle::fontset_registry_snapshot(),
    }
}

/// Reactivate a live evaluator after using a cloned evaluator on the same
/// thread, restoring thread-local semantic registries alongside heap state.
pub fn restore_active_runtime(eval: &mut Context, snapshot: &ActiveRuntimeSnapshot) {
    eval.setup_thread_locals();
    // The other evaluator's pdump restore replaced the terminal thread-locals
    // with a fresh terminal whose handle it allocated in ITS heap, so the
    // live evaluator's `terminal-list` would point into that heap, and into
    // freed memory once it is dropped. The terminal manager owns its host and
    // cannot be snapshotted, so rebuild the fresh state in the live heap: the
    // state every pdump restore leaves. (A load that failed before its restore
    // step left the live terminal intact; it is reset all the same, to what a
    // successful load would have produced.)
    crate::emacs_core::eval::lifecycle::reset_terminal_thread_locals();
    restore_charset_registry(snapshot.charset_registry.clone());
    crate::emacs_core::eval::lifecycle::restore_fontset_registry(snapshot.fontset_registry.clone());
    eval.sync_thread_runtime_bindings();
    eval.sync_current_thread_buffer_state();
}

/// Reconstruct an evaluator from a previously captured in-memory pdump snapshot.
///
/// Refuses if another live `Context`'s heap is already installed on this
/// thread (rt A3).
pub fn restore_snapshot(
    state: &DumpContextState,
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    neovm_value::tagged::gc::refuse_if_live_heap_installed();
    reconstruct_evaluator(state, None, proof)
}

struct RestoreActiveSourceAfterClone<'a> {
    eval: &'a mut Context,
    saved_fontset: Option<FontsetRegistrySnapshot>,
    saved_loaded_dump: Option<SavedLoadedDumpStats>,
}

impl<'a> RestoreActiveSourceAfterClone<'a> {
    fn enter(eval: &'a mut Context) -> Self {
        let saved_fontset = Some(crate::emacs_core::eval::lifecycle::fontset_registry_snapshot());
        let saved_loaded_dump = Some(snapshot_loaded_dump_stats());
        // SAFETY: `self.eval` is mutably borrowed for the entire clone nest and
        // `Drop` unconditionally reactivates `eval` before control returns to it.
        unsafe { neovm_value::tagged::gc::clear_tagged_heap_if_installed(&eval.tagged_heap) };
        Self {
            eval,
            saved_fontset,
            saved_loaded_dump,
        }
    }
}

impl Drop for RestoreActiveSourceAfterClone<'_> {
    fn drop(&mut self) {
        self.eval.finish_runtime_activation(true);
        if let Some(fontset) = self.saved_fontset.take() {
            crate::emacs_core::eval::lifecycle::restore_fontset_registry(fontset);
        }
        if let Some(stats) = self.saved_loaded_dump.take() {
            restore_loaded_dump_stats(stats);
        }
        self.eval.sync_thread_runtime_bindings();
        self.eval.sync_current_thread_buffer_state();
    }
}

/// Clone a live evaluator through the pdump conversion pipeline.
///
/// Builds the clone under a scoped nest that fully reactivates `eval` (heap,
/// thread-local registries, heap-keyed caches, integer-width context, JIT
/// stack limit, fontset registry, and loaded-dump stats) on exit, and returns
/// the clone parked ([`ParkedContext`]). The caller keeps `eval` active and
/// resumes the clone only after parking or dropping `eval`.
///
/// Refuses if a foreign live `Context`'s heap (other than `eval`) is installed.
pub fn clone_evaluator(eval: &mut Context) -> Result<ParkedContext, DumpError> {
    if !neovm_value::tagged::gc::tagged_heap_is_current(&eval.tagged_heap) {
        neovm_value::tagged::gc::refuse_if_live_heap_installed();
    }
    let state = snapshot_evaluator(eval);
    let proof = eval.hooks_installed();
    let _guard = RestoreActiveSourceAfterClone::enter(eval);
    let cloned = reconstruct_evaluator(&state, None, proof)?;
    Ok(cloned.park())
}

/// Clone an evaluator after activating its thread-local runtime bindings.
///
/// Builds the clone under a scoped nest that restores `eval` as the active
/// `Context` on exit, and returns the clone parked ([`ParkedContext`]).
/// The caller resumes the clone only after parking or dropping `eval`.
///
/// Refuses if a foreign live `Context`'s heap (other than `eval`) is installed.
pub fn clone_active_evaluator(eval: &mut Context) -> Result<ParkedContext, DumpError> {
    if !neovm_value::tagged::gc::tagged_heap_is_current(&eval.tagged_heap) {
        neovm_value::tagged::gc::refuse_if_live_heap_installed();
    }
    let state = snapshot_active_evaluator(eval);
    let proof = eval.hooks_installed();
    let _guard = RestoreActiveSourceAfterClone::enter(eval);
    let cloned = reconstruct_evaluator(&state, None, proof)?;
    Ok(cloned.park())
}

/// Reconstruct an `Context` from deserialized dump state.
fn reconstruct_evaluator(
    state: &DumpContextState,
    mapped_heap: Option<mapped_heap::MappedHeapView>,
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    // 1. Reconstruct the dump-local symbol table before any values that refer
    // to dump-local `DumpSymId`s are loaded.
    let _cleanup = RestoreCleanup;
    load_symbol_table(&state.symbol_table)?;
    let eval = reconstruct_evaluator_after_symbol_table(state, mapped_heap, &[], proof)?;
    drop(_cleanup);
    Ok(eval)
}

fn reconstruct_evaluator_after_symbol_table(
    state: &DumpContextState,
    mapped_heap: Option<mapped_heap::MappedHeapView>,
    value_fixups: &[value_fixups::RawValueFixup],
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    let decoder = LoadDecoder::new_with_mapped_heap_and_fixups(
        &state.tagged_heap,
        mapped_heap,
        value_fixups.to_vec(),
    );
    reconstruct_evaluator_after_symbol_table_with_decoder(state, decoder, proof)
}

fn reconstruct_evaluator_after_symbol_table_with_tagged_heap_parts(
    state: &DumpContextState,
    object_descriptors: object_extra::FileObjectDescriptors,
    spans: object_starts::LoadedSpans<'_>,
    mapped_heap: Option<mapped_heap::MappedHeapView>,
    value_fixups_section: Option<&[u8]>,
    defer_process_wait_backend: bool,
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    let decoder = LoadDecoder::from_file_descriptors_and_spans_with_mapped_heap_and_fixups(
        object_descriptors,
        spans,
        mapped_heap,
        Vec::new(),
    );
    reconstruct_evaluator_after_symbol_table_with_decoder_and_value_fixups(
        state,
        decoder,
        value_fixups_section,
        defer_process_wait_backend,
        proof,
    )
}

fn reconstruct_evaluator_after_symbol_table_with_decoder(
    state: &DumpContextState,
    decoder: LoadDecoder<'_>,
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    reconstruct_evaluator_after_symbol_table_with_decoder_and_value_fixups(
        state, decoder, None, false, proof,
    )
}

fn reconstruct_evaluator_after_symbol_table_with_decoder_and_value_fixups(
    state: &DumpContextState,
    mut decoder: LoadDecoder<'_>,
    value_fixups_section: Option<&[u8]>,
    defer_process_wait_backend: bool,
    proof: crate::emacs_core::eval::hooks_proof::EvalHooksInstalled,
) -> Result<Context, DumpError> {
    validate_coding_system_manager_dump(&decoder, &state.coding_systems)?;

    // 2. Reconstruct the tagged heap before any heap-backed value/object loads
    // so tagged dump references can resolve directly to live tagged objects.
    let tagged_heap =
        neovm_value::tagged::gc::AliasableBox::new(neovm_value::tagged::gc::TaggedHeap::new());
    // SAFETY: the dump loader owns this AliasableBox. The root stays live
    // until the loaded Context, or this heap's Drop on the error path, clears
    // it. Drop calls clear_tagged_heap_if_installed, so the `?` below cannot
    // leave the thread-local installed. No heap reference is live yet.
    // The refusing predicate ensures pdump never overwrites a live foreign heap.
    unsafe {
        neovm_value::tagged::gc::install_tagged_heap_root_refusing_foreign(tagged_heap.root())
    };
    decoder.preload_tagged_heap_with_value_fixup_section(value_fixups_section)?;

    // 3. Reset thread-local runtime caches before replaying semantic state.
    reset_runtime_for_new_heap(HeapResetMode::PdumpRestore);

    // 4b. Restore thread-local registries whose contents are semantic runtime
    // state, not disposable caches.
    load_charset_registry(&mut decoder, &state.charset_registry);
    load_fontset_registry(&state.fontset_registry);

    // 5. Reconstruct all subsystems
    let obarray = load_obarray(&mut decoder, &state.obarray)?;
    let lexenv = decoder.load_value(&state.lexenv);
    let features: Vec<_> = state.features.iter().map(load_sym_id).collect();
    let require_stack: Vec<_> = state.require_stack.iter().map(load_sym_id).collect();
    let loads_in_progress: Vec<_> = state
        .loads_in_progress
        .iter()
        .map(load_lisp_string)
        .collect();
    let selected_global_map = crate::emacs_core::eval::keymap_lookup::SelectedGlobalMap::from_dump(
        decoder.load_value(&state.current_global_map),
    )
    .ok_or_else(|| {
        DumpError::DeserializationError(
            "selected global map is neither nil nor a resolved keymap".into(),
        )
    })?;

    let mut eval = Context::from_dump(
        tagged_heap,
        obarray,
        lexenv,
        features,
        require_stack,
        loads_in_progress,
        neovm_edit::buffer::buffer::OwnedBufferStorageParts::try_from(load_buffer_manager(
            &mut decoder,
            &state.buffers,
        )?)
        .map_err(|error| DumpError::DeserializationError(error.to_string()))?,
        load_autoload_manager(&mut decoder, &state.autoloads),
        load_custom_manager(&state.custom),
        load_mode_registry(&mut decoder, &state.modes),
        load_coding_system_manager(&mut decoder, &state.coding_systems)?,
        load_face_table(&mut decoder, &state.face_table),
        load_abbrev_manager(&state.abbrevs),
        load_interactive_registry(&mut decoder, &state.interactive),
        load_rectangle(&state.rectangle),
        decoder.load_value(&state.standard_syntax_table),
        decoder.load_value(&state.syntax_code_objects),
        decoder.load_value(&state.standard_category_table),
        decoder.load_value(&state.current_local_map),
        selected_global_map,
        load_kmacro(&mut decoder, &state.kmacro),
        load_register_manager(&mut decoder, &state.registers),
        load_bookmark_manager(&state.bookmarks),
        load_watcher_list(&mut decoder, &state.watchers),
        defer_process_wait_backend,
        proof,
    );

    #[cfg(test)]
    let special_epoch_before_buffer_forwarders = eval.obarray.special_var_epoch();

    // Phase 10E follow-up: re-install BUFFER_OBJFWD forwarders.
    // `pdump::convert::load_symbol_data` leaves SymbolValue::Forwarded
    // entries at redirect=Plainval (the descriptor pointer is a
    // 'static reference and is rebuilt from BUFFER_SLOT_INFO at
    // install time, so the dump never carried it). Without this
    // loop, every per-buffer C-slot variable behaves like a plain
    // global after a snapshot restore, breaking writes routed via
    // `Buffer::set_buffer_local`. Mirrors the matching loop in
    // `Context::new_inner` and `finalize_cached_bootstrap_eval`.
    {
        use neovm_edit::buffer::buffer::BUFFER_SLOT_INFO;
        use neovm_value::forward::alloc_buffer_objfwd;
        use neovm_value::intern::intern;
        let mut obarray = eval.obarray_mut();
        for info in BUFFER_SLOT_INFO {
            if !info.install_as_forwarder {
                continue;
            }
            let id = intern(info.name);
            let fwd = alloc_buffer_objfwd(
                info.offset,
                info.local_flags_idx,
                info.predicate,
                info.default.to_value(),
            );
            obarray.install_buffer_objfwd(id, fwd);
        }
    }

    #[cfg(test)]
    let _ = assert_special_epoch_progress_for_test(
        "reconstruct/per-buffer-forwarders",
        special_epoch_before_buffer_forwarders,
        &eval.obarray,
    );
    decoder.discard_restored_file_object_descriptors();
    // Late forwarder/native reconstruction belongs to the image baseline;
    // only births and allocations after this complete activation join the
    // runtime GC row and pacing budget (matching GNU `lisp/loadup.el`'s
    // pre-dump `(garbage-collect)` and direct pdump load).
    eval.capture_gc_symbol_census_after_activation();
    eval.tagged_heap.reset_bytes_since_gc();
    Ok(eval)
}

fn mark_after_pdump_load_hook_pending(eval: &mut Context) {
    eval.after_pdump_load_hook_pending = true;
}

pub(crate) fn take_after_pdump_load_hook_pending(eval: &mut Context) -> bool {
    let pending = eval.after_pdump_load_hook_pending;
    eval.after_pdump_load_hook_pending = false;
    pending
}

#[cfg(test)]
#[path = "tests/pdump_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/deterministic_order_test.rs"]
mod deterministic_order_tests;

#[cfg(test)]
#[path = "tests/section_preflight_test.rs"]
mod section_preflight_tests;
