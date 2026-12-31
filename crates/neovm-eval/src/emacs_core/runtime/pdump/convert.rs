//! Conversions between runtime types and pdump snapshot types.

use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::function_slots::FunctionParamsExt as _;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodePolicyExt;
use crate::emacs_core::eval::subr_abi::SubrValueExt;
use std::cell::RefCell;
use std::collections::HashMap;

use rustc_hash::{FxHashMap, FxHashSet};

use super::DumpError;
use super::mapped_heap::MappedHeapView;
use super::object_extra::FileObjectDescriptors;
use super::object_starts::{LoadedObjectSpan, LoadedSpans};
use super::types::*;
use super::value_fixups::{self, RawValueFixup};
use neovm_edit::buffer::MarkerRef;
use neovm_edit::buffer::buffer::{Buffer, BufferDumpParts, BufferId, BufferManager};
use neovm_edit::buffer::buffer_text::BufferText;
use neovm_edit::buffer::overlay::{Overlay, OverlayList};
use neovm_edit::buffer::shared::{SavedPointBeforeCommand, SharedUndoState};
use neovm_edit::buffer::text::{BufferTextBytesSnapshot, ImplementedBufferTextBackendKind};
use neovm_edit::buffer::text_props::{PropertyInterval, TextPropertyTable};
use neovm_edit::buffer::{
    CharLen, CharPos0, CharRange, EmacsBytePos, LispCharPos1, TextPositionAnchor,
};
// Undo state is now stored directly as a Lisp Value in buffer-local properties.
use crate::emacs_core::advice::{VariableWatcher, VariableWatcherList};
use crate::emacs_core::autoload::{AutoloadEntry, AutoloadManager, AutoloadType};
use crate::emacs_core::bytecode::chunk::ByteCodeFunction;
use crate::emacs_core::bytecode::{FunctionParams, StackDepth};
use crate::emacs_core::custom::CustomManager;
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::data::abbrev::{Abbrev, AbbrevManager, AbbrevTable};
use crate::emacs_core::eval::data::face::{
    BoxBorder, BoxStyle, Color, FaceHeight, Underline, UnderlinePosition, UnderlineStyle,
};
use crate::emacs_core::eval::data::face::{Face, FaceDecoration, FaceTable};
use crate::emacs_core::eval::data::fontset_state::{
    FontDefinitionMetadata, FontRepertory, FontSpecEntry, FontsetDataSnapshot,
    FontsetRangeEntrySnapshot, FontsetRegistrySnapshot, ScriptRepresentativeChars,
    StoredFontMatchProps, StoredFontScript, StoredFontSize, StoredFontSpec, StoredOtfFeatures,
    StoredOtfLangsys, StoredOtfSpec,
};
use crate::emacs_core::eval::data::register::{RegisterContent, RegisterManager};
use crate::emacs_core::eval::interactive_registry::{InteractiveRegistry, InteractiveSpec};
use crate::emacs_core::eval::subr_abi::SubrObj;
use neovm_edit::emacs_core::bookmark::{Bookmark, BookmarkManager};
use neovm_edit::emacs_core::mode::{
    CustomGroup as ModeCustomGroup, CustomType as ModeCustomType,
    CustomVariable as ModeCustomVariable, FontLockDefaults, FontLockKeyword, MajorMode, MinorMode,
    ModeRegistry,
};
use neovm_edit::emacs_core::rect::RectangleState;
use neovm_text::emacs_core::charset::{
    CharsetInfoSnapshot, CharsetMethodSnapshot, CharsetRegistrySnapshot, restore_charset_registry,
    snapshot_charset_registry,
};
use neovm_text::emacs_core::chartable::{
    char_table_external_slots, make_char_table_from_external_slots,
    make_sub_char_table_from_external_slots, sub_char_table_external_slots,
};
use neovm_text::emacs_core::coding::{self as coding, CodingSystemManager};
use neovm_value::display_vocab::{FontSlant, FontWeight, FontWidth};
use neovm_value::heap_types::LispString;
use neovm_value::intern::{self, NameId, SymId};
use neovm_value::kmacro::KmacroManager;
use neovm_value::symbol::{LispSymbol, Obarray, SymbolTrappedWrite};
use neovm_value::tagged::gc::with_tagged_heap;
use neovm_value::tagged::header::{
    BoolVectorObj, ByteCodeObj, ByteCodeSlotObject, ByteCodeSlotObjects, CLOSURE_MIN_SLOTS,
    CharTableObj, ConsCell, FloatObj, HeapObjectKind, LambdaObj, LispValueVec, MacroObj, MarkerObj,
    OverlayObj, RecordObj, StringObj, SubCharTableObj, VecLikeHeader, VectorObj,
};
use neovm_value::tagged::value::TaggedValue;
use neovm_value::value::{
    HashTableTest, HashTableWeakness, LambdaParams, LispHashTable, RuntimeBindingValue,
    StringTextPropertyRun, Value,
};
use neovm_value::value::{ValueKind, VecLikeType};
use neovm_value::value::{
    get_string_text_properties_for_value, set_string_text_properties_for_value,
};
thread_local! {
    static PDUMP_LOAD_NAME_REMAP: RefCell<Option<Vec<NameId>>> = const { RefCell::new(None) };
    static PDUMP_LOAD_SYM_REMAP: RefCell<Option<Vec<SymId>>> = const { RefCell::new(None) };
    /// True when the installed remap is the identity map — derived from a
    /// linear scan of the RETURNED remap (race-free by construction; a
    /// freshness heuristic outside the registry lock is not, and a
    /// seed-prefix match alone is not sufficient: the bootstrap cache-miss
    /// path reloads in-process with a seed-matching but shifted table).
    static PDUMP_LOAD_SYM_IDENTITY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TaggedHeapRef {
    index: u32,
}

struct MappedOffsetRun {
    start: Option<u64>,
    len: usize,
    expected_next: Option<u64>,
    object_size: u64,
    label: &'static str,
}

impl MappedOffsetRun {
    #[doc(hidden)]
    pub fn new(object_size: u64, label: &'static str) -> Self {
        Self {
            start: None,
            len: 0,
            expected_next: None,
            object_size,
            label,
        }
    }

    #[doc(hidden)]
    pub fn push(
        &mut self,
        offset: u64,
        mut finish: impl FnMut(u64, usize) -> Result<(), DumpError>,
    ) -> Result<(), DumpError> {
        if let Some(next) = self.expected_next {
            if offset < next {
                return Err(DumpError::ImageFormatError(format!(
                    "mapped {} offsets are not monotonic: got {offset}, expected at least {next}",
                    self.label
                )));
            }
            if offset != next {
                finish(self.start.unwrap(), self.len)?;
                self.start = Some(offset);
                self.len = 1;
            } else {
                self.len += 1;
            }
        } else {
            self.start = Some(offset);
            self.len = 1;
        }
        self.expected_next = Some(offset.checked_add(self.object_size).ok_or_else(|| {
            DumpError::ImageFormatError(format!("mapped {} offset range overflows", self.label))
        })?);
        Ok(())
    }

    #[doc(hidden)]
    pub fn finish(
        &mut self,
        mut finish: impl FnMut(u64, usize) -> Result<(), DumpError>,
    ) -> Result<(), DumpError> {
        if let Some(start) = self.start.take() {
            finish(start, self.len)?;
        }
        self.len = 0;
        self.expected_next = None;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DumpDrainState {
    Idle,
    Draining,
}

struct TaggedDumpState {
    objects: Vec<Option<DumpHeapObject>>,
    object_ids: HashMap<usize, TaggedHeapRef>,
    pending: std::collections::VecDeque<(TaggedHeapRef, Value)>,
    drain_state: DumpDrainState,
}

impl TaggedDumpState {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            objects: Vec::new(),
            object_ids: HashMap::new(),
            pending: std::collections::VecDeque::new(),
            drain_state: DumpDrainState::Idle,
        }
    }

    #[doc(hidden)]
    pub fn finalize(self) -> DumpTaggedHeap {
        debug_assert!(
            self.pending.is_empty(),
            "all enqueued heap objects must be drained before finalizing"
        );
        DumpTaggedHeap {
            objects: self
                .objects
                .into_iter()
                .map(|obj| obj.unwrap_or(DumpHeapObject::Free))
                .collect(),
            mapped_cons: Vec::new(),
            mapped_floats: Vec::new(),
            mapped_strings: Vec::new(),
            mapped_veclikes: Vec::new(),
            mapped_slots: Vec::new(),
        }
    }
}

pub(crate) struct DumpEncoder {
    state: TaggedDumpState,
    /// Dump-local marker ids, keyed by the runtime `MarkerObj` pointer.
    /// Assigned in a pre-pass over every buffer's intrusive chain (detached
    /// markers get an id lazily) so the heap-object marker decode and the
    /// per-buffer chain entries name one object on load.
    marker_ids: FxHashMap<usize, u64>,
    next_marker_id: u64,
}

impl DumpEncoder {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            state: TaggedDumpState::new(),
            marker_ids: FxHashMap::default(),
            next_marker_id: 0,
        }
    }

    /// The dump-local id for a runtime marker object, assigning one on first
    /// sight.
    #[doc(hidden)]
    pub fn marker_id_for(&mut self, ptr: *mut MarkerObj) -> u64 {
        debug_assert!(!ptr.is_null(), "a dump id needs a live MarkerObj");
        if let Some(id) = self.marker_ids.get(&(ptr as usize)) {
            return *id;
        }
        let id = self.next_marker_id;
        self.next_marker_id += 1;
        self.marker_ids.insert(ptr as usize, id);
        id
    }

    /// Dump id for a rooted marker reference; `None` when the slot is empty.
    #[doc(hidden)]
    pub fn marker_ref_id(&mut self, marker: MarkerRef) -> Option<u64> {
        if marker.is_null() {
            None
        } else {
            Some(self.marker_id_for(marker.as_ptr()))
        }
    }

    /// Give every chained marker its dump id before any heap object or buffer
    /// is serialized. Marker identity is the object pointer, so the chain
    /// walk (buffer id order, head→tail) is the one place that can enumerate
    /// the live marker objects and keep the image deterministic.
    #[doc(hidden)]
    pub fn assign_chain_marker_ids(&mut self, bm: &BufferManager) {
        for (_, buf) in bm.dump_buffers() {
            buf.walk_marker_chain_for_dump(|ptr, _| {
                self.marker_id_for(ptr);
            });
        }
    }

    #[doc(hidden)]
    pub fn finalize(self) -> DumpTaggedHeap {
        self.state.finalize()
    }

    #[doc(hidden)]
    pub(crate) fn value_to_heap_ref(&mut self, v: &Value) -> TaggedHeapRef {
        debug_assert!(v.is_heap_object());
        let bits = v.bits();
        if let Some(id) = self.state.object_ids.get(&bits).copied() {
            return id;
        }

        let id = self.reserve_object_slot(bits);
        self.state.pending.push_back((id, *v));
        if self.state.drain_state == DumpDrainState::Idle {
            self.drain_pending();
        }
        id
    }

    fn reserve_object_slot(&mut self, bits: usize) -> TaggedHeapRef {
        let id = TaggedHeapRef {
            index: self.state.objects.len() as u32,
        };
        self.state.object_ids.insert(bits, id);
        self.state.objects.push(None);
        id
    }

    /// Drain every enqueued heap object iteratively so native stack depth stays
    /// O(1) regardless of cons `car`/`cdr` nesting, deeply nested vectors,
    /// records, char-tables, hash-tables, closures, or cyclic object graphs.
    fn drain_pending(&mut self) {
        self.state.drain_state = DumpDrainState::Draining;
        while let Some((id, value)) = self.state.pending.pop_front() {
            let dumped = dump_heap_object_from_value(self, value);
            self.state.objects[id.index as usize] = Some(dumped);
        }
        self.state.drain_state = DumpDrainState::Idle;
    }

    #[doc(hidden)]
    pub fn dump_value(&mut self, v: &Value) -> DumpValue {
        match v.kind() {
            ValueKind::Nil => DumpValue::Nil,
            ValueKind::T => DumpValue::True,
            ValueKind::Fixnum(n) => DumpValue::Int(n),
            ValueKind::Float => DumpValue::Float(dump_heap_ref(self.value_to_heap_ref(v))),
            ValueKind::Symbol(s) => DumpValue::Symbol(dump_sym_id(s)),
            ValueKind::String => DumpValue::Str(dump_heap_ref(self.value_to_heap_ref(v))),
            ValueKind::Cons => DumpValue::Cons(dump_heap_ref(self.value_to_heap_ref(v))),
            ValueKind::Veclike(VecLikeType::Vector) => {
                DumpValue::Vector(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::CharTable) => {
                DumpValue::CharTable(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::SubCharTable) => {
                DumpValue::SubCharTable(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::Record)
            | ValueKind::Veclike(VecLikeType::WindowConfiguration) => {
                DumpValue::Record(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::TsParser) => {
                // GNU pdumper.c rejects PVEC_TS_PARSER: parsers hold live C
                // tree-sitter state and buffer handles and cannot be dumped.
                panic!("pdump: tree-sitter parser objects are not portable")
            }
            ValueKind::Veclike(VecLikeType::TsNode) => {
                // GNU pdumper.c rejects PVEC_TS_NODE: node handles belong to
                // a live parser and cannot be restored as ordinary records.
                panic!("pdump: tree-sitter node objects are not portable")
            }
            ValueKind::Veclike(VecLikeType::TsCompiledQuery) => {
                DumpValue::TsCompiledQuery(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::FontSpec) => {
                DumpValue::FontSpec(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::FontEntity) => {
                DumpValue::FontEntity(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::Font) => {
                panic!("pdump: opened font objects are runtime display resources")
            }
            ValueKind::Veclike(VecLikeType::HashTable) => {
                DumpValue::HashTable(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::Obarray) => {
                DumpValue::Obarray(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::BoolVector) => {
                DumpValue::BoolVector(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::Lambda) => {
                DumpValue::Lambda(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::Macro) => {
                DumpValue::Macro(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Subr(s) => DumpValue::Subr(dump_name_id(intern::symbol_name_id(s))),
            ValueKind::Veclike(VecLikeType::Subr) => {
                let s = v.as_subr_id().unwrap();
                DumpValue::Subr(dump_name_id(intern::symbol_name_id(s)))
            }
            ValueKind::Veclike(VecLikeType::ByteCode) => {
                DumpValue::ByteCode(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::Marker) => {
                DumpValue::Marker(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::Overlay) => {
                DumpValue::Overlay(dump_heap_ref(self.value_to_heap_ref(v)))
            }
            ValueKind::Veclike(VecLikeType::Buffer) => {
                DumpValue::Buffer(DumpBufferId(v.as_buffer_id().unwrap().0))
            }
            ValueKind::Veclike(VecLikeType::Window) => DumpValue::Window(v.as_window_id().unwrap()),
            ValueKind::Veclike(VecLikeType::Frame) => DumpValue::Frame(v.as_frame_id().unwrap()),
            ValueKind::Veclike(VecLikeType::Timer) => DumpValue::Timer(v.as_timer_id().unwrap()),
            ValueKind::Veclike(VecLikeType::Process) => {
                // Processes are live runtime objects (OS children, sockets);
                // they can never appear in a portable dump image.
                panic!("pdump: process objects are not portable")
            }
            ValueKind::Veclike(VecLikeType::Terminal) => {
                // Terminals are live runtime display objects; dump images must
                // rebuild the initial terminal for the host process.
                panic!("pdump: terminal objects are not portable")
            }
            ValueKind::Veclike(VecLikeType::Xwidget)
            | ValueKind::Veclike(VecLikeType::XwidgetView) => {
                panic!("pdump: xwidget objects are not portable")
            }
            ValueKind::Veclike(VecLikeType::SurfaceHandle) => {
                // Surface handles wrap live GPU objects owned by the host
                // process's render thread; they can never appear in a
                // portable dump image.
                panic!("pdump: shader-surface handles are not portable")
            }
            ValueKind::Veclike(VecLikeType::VideoHandle) => {
                panic!("pdump: video-session handles are not portable")
            }
            ValueKind::Veclike(VecLikeType::Bignum) => {
                DumpValue::Bignum(v.as_bignum().unwrap().to_string())
            }
            ValueKind::Veclike(VecLikeType::SymbolWithPos) => {
                // SymbolWithPos cannot be portably serialized in a pdump yet.
                // Signal an error so callers know this case is unimplemented.
                panic!("pdump: symbol-with-pos is not yet supported in portable dumps")
            }
            ValueKind::Veclike(VecLikeType::Finalizer) => {
                // A live finalizer must never be silently dropped from — or
                // inertly revived in — an image (GNU pdumper does the latter:
                // `dump_finalizer` writes the object but the child never runs
                // it). `dump-emacs-portable` pre-scans the heap's finalizer
                // registry — a superset of anything this walk can reach — and
                // signals an elisp error before writing, so this arm is an
                // unreachable backstop for non-builtin dump entry points.
                panic!("pdump: cannot dump finalizer objects")
            }
            ValueKind::Veclike(VecLikeType::Sqlite) => {
                panic!("pdump: sqlite objects are not portable")
            }
            ValueKind::Veclike(VecLikeType::Thread | VecLikeType::Mutex | VecLikeType::CondVar) => {
                // A handle names a live entry in the running `ThreadManager`,
                // and identity IS the heap object, so nothing it refers to can
                // survive into another process.  `main-thread` is the one that
                // reaches this walk, and it is among the names an image cannot
                // carry: `finish_runtime_activation` re-defines it from the
                // restored evaluator's own `ThreadManager`, which is why
                // `(eq main-thread (current-thread))` holds after a restore.
                // Writing nil here records the only thing that is true of the
                // dumped value -- it names nothing -- and activation replaces
                // it before Lisp can observe it.
                DumpValue::Nil
            }
            ValueKind::Veclike(VecLikeType::UserPtr) => {
                panic!("pdump: user-ptr objects are not portable")
            }
            ValueKind::Veclike(VecLikeType::ModuleFunction) => {
                panic!("pdump: module-function objects are not portable")
            }
            ValueKind::Unbound => DumpValue::Unbound,
            ValueKind::Unknown => DumpValue::Nil,
        }
    }

    #[doc(hidden)]
    pub fn dump_opt_value(&mut self, v: &Option<Value>) -> Option<DumpValue> {
        v.as_ref().map(|value| self.dump_value(value))
    }
}

enum LoadObjectDescriptors {
    /// In-memory snapshots carry one semantic descriptor for every object.
    Snapshot(Vec<DumpHeapObject>),
    /// File dumps omit descriptors for objects already complete in HeapImage.
    File(FileObjectDescriptors),
}

impl LoadObjectDescriptors {
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        match self {
            Self::Snapshot(objects) => objects.len(),
            Self::File(objects) => objects.len(),
        }
    }

    #[doc(hidden)]
    pub fn get(&self, index: usize) -> Option<&DumpHeapObject> {
        match self {
            Self::Snapshot(objects) => objects.get(index),
            Self::File(objects) => objects.get(index),
        }
    }

    #[doc(hidden)]
    pub fn take_or_free(&mut self, index: usize) -> DumpHeapObject {
        match self {
            Self::Snapshot(objects) => std::mem::replace(&mut objects[index], DumpHeapObject::Free),
            Self::File(objects) => objects.take(index).unwrap_or(DumpHeapObject::Free),
        }
    }
}

struct PreloadSpanPlan {
    placeholders: Vec<(u32, LoadedObjectSpan)>,
    bytecode_extras: Vec<(u32, DumpVecLikeSpan)>,
}

pub(crate) struct TaggedLoadState<'a> {
    objects: LoadObjectDescriptors,
    spans: LoadedSpans<'a>,
    value_fixups: Vec<RawValueFixup>,
    /// Per-object cached Value, stored as raw bits with a presence bitmap.
    /// `vec![0u64; n]` is calloc-backed, so pages materialize only as
    /// objects actually populate them — `Vec<Option<Value>>` was 2.7MB of
    /// per-page write faults for the same information.
    values: Vec<u64>,
    has_value: Vec<u64>,
    populated: Vec<u64>,
    mapped_heap: Option<MappedHeapView>,
    buffers: FxHashMap<u64, Value>,
    windows: FxHashMap<u64, Value>,
    frames: FxHashMap<u64, Value>,
    timers: FxHashMap<u64, Value>,
    /// O(1) `marker_id` → `MarkerObj*` index built during
    /// `preload_tagged_heap`. Replaces the post-T8
    /// `find_marker_by_id_during_load` heap scan that was used while
    /// reconstructing per-buffer marker chains and resolving state-marker
    /// pointers (`pt`/`begv`/`zv`). The pointer is only valid for the
    /// duration of the load — it points at a `MarkerObj` allocated in the
    /// tagged heap during `preload_tagged_heap` and reachable via the
    /// load-side `Value` cache, so the GC will not free it underneath us.
    pub(crate) markers_by_id: FxHashMap<u64, *mut neovm_value::tagged::header::MarkerObj>,
    /// Weak hash tables whose entries stay parked until every object is
    /// populated. An `equal` table files a structural key under the hash of
    /// its key OBJECT, which the populate pass may not have filled in yet
    /// when it reaches the table; [`LoadDecoder::hydrate_parked_weak_tables`]
    /// hydrates them once the pass is over, before anything can sweep them.
    weak_tables: Vec<Value>,
}

impl<'a> TaggedLoadState<'a> {
    #[doc(hidden)]
    pub fn new(
        heap: &DumpTaggedHeap,
        mapped_heap: Option<MappedHeapView>,
        value_fixups: Vec<RawValueFixup>,
    ) -> Self {
        let len = heap.objects.len();
        Self {
            objects: LoadObjectDescriptors::Snapshot(heap.objects.clone()),
            spans: LoadedSpans::from_heap(heap),
            value_fixups,
            values: vec![0u64; len],
            has_value: vec![0u64; len.div_ceil(64)],
            populated: vec![0u64; len.div_ceil(64)],
            mapped_heap,
            buffers: FxHashMap::default(),
            windows: FxHashMap::default(),
            frames: FxHashMap::default(),
            timers: FxHashMap::default(),
            markers_by_id: FxHashMap::default(),
            weak_tables: Vec::new(),
        }
    }

    #[doc(hidden)]
    pub fn from_file_descriptors_and_spans(
        objects: FileObjectDescriptors,
        spans: LoadedSpans<'a>,
        mapped_heap: Option<MappedHeapView>,
        value_fixups: Vec<RawValueFixup>,
    ) -> Self {
        let len = objects.len();
        debug_assert_eq!(spans.len(), len);
        Self {
            objects: LoadObjectDescriptors::File(objects),
            spans,
            value_fixups,
            values: vec![0u64; len],
            has_value: vec![0u64; len.div_ceil(64)],
            populated: vec![0u64; len.div_ceil(64)],
            mapped_heap,
            buffers: FxHashMap::default(),
            windows: FxHashMap::default(),
            frames: FxHashMap::default(),
            timers: FxHashMap::default(),
            markers_by_id: FxHashMap::default(),
            weak_tables: Vec::new(),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn cached_value(&self, index: usize) -> Option<Value> {
        (self.has_value[index >> 6] & (1u64 << (index & 63)) != 0).then(|| unsafe {
            /* SAFETY: dumped word */
            Value::from_bits(self.values[index] as usize)
        })
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_cached_value(&mut self, index: usize, value: Value) {
        self.has_value[index >> 6] |= 1u64 << (index & 63);
        self.values[index] = value.bits() as u64;
    }

    #[inline]
    #[doc(hidden)]
    pub fn is_populated(&self, index: usize) -> bool {
        self.populated[index >> 6] & (1u64 << (index & 63)) != 0
    }

    #[inline]
    #[doc(hidden)]
    pub fn mark_populated(&mut self, index: usize) {
        self.populated[index >> 6] |= 1u64 << (index & 63);
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct LoadDecoder<'a> {
    state: TaggedLoadState<'a>,
}

impl LoadDecoder<'_> {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn new(heap: &DumpTaggedHeap) -> Self {
        Self::new_with_mapped_heap(heap, None)
    }

    #[doc(hidden)]
    pub(crate) fn new_with_mapped_heap(
        heap: &DumpTaggedHeap,
        mapped_heap: Option<MappedHeapView>,
    ) -> Self {
        Self::new_with_mapped_heap_and_fixups(heap, mapped_heap, Vec::new())
    }

    #[doc(hidden)]
    pub(crate) fn new_with_mapped_heap_and_fixups(
        heap: &DumpTaggedHeap,
        mapped_heap: Option<MappedHeapView>,
        value_fixups: Vec<RawValueFixup>,
    ) -> Self {
        Self {
            state: TaggedLoadState::new(heap, mapped_heap, value_fixups),
        }
    }
}

impl<'a> LoadDecoder<'a> {
    #[doc(hidden)]
    pub(crate) fn from_file_descriptors_and_spans_with_mapped_heap_and_fixups(
        objects: FileObjectDescriptors,
        spans: LoadedSpans<'a>,
        mapped_heap: Option<MappedHeapView>,
        value_fixups: Vec<RawValueFixup>,
    ) -> Self {
        Self {
            state: TaggedLoadState::from_file_descriptors_and_spans(
                objects,
                spans,
                mapped_heap,
                value_fixups,
            ),
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn preload_tagged_heap(&mut self) -> Result<(), DumpError> {
        self.preload_tagged_heap_with_value_fixup_section(None)
    }

    #[doc(hidden)]
    pub fn preload_tagged_heap_with_value_fixup_section(
        &mut self,
        value_fixups_section: Option<&[u8]>,
    ) -> Result<(), DumpError> {
        let plan = self.register_mapped_objects_and_plan()?;
        for (index, span) in plan.placeholders {
            self.allocate_tagged_placeholder_with_span(TaggedHeapRef { index }, span)?;
        }
        if let Some(section) = value_fixups_section {
            self.apply_mapped_value_fixup_section(section)?;
        } else {
            self.apply_mapped_value_fixups()?;
        }
        match &self.state.objects {
            LoadObjectDescriptors::File(descriptors) => {
                // Visit only descriptor-backed objects and mapped bytecode
                // stubs with trailing extras — skipping all ~150K self-contained
                // conses, floats, strings, and plain vectors without 166K span
                // decodes or 35K sparse HashMap misses.
                let descriptor_indices: Vec<u32> = descriptors.object_indices().to_vec();
                for index in descriptor_indices {
                    if self.object_needs_no_post_fixup_population(index as usize) {
                        continue;
                    }
                    self.populate_tagged_object(TaggedHeapRef { index })?;
                }
                for (index, obj_span) in plan.bytecode_extras {
                    let idx = index as usize;
                    if self.state.is_populated(idx) {
                        continue;
                    }
                    let id = TaggedHeapRef { index };
                    if self.state.objects.get(idx).is_some() {
                        self.populate_tagged_object(id)?;
                        continue;
                    }
                    let value = match self.state.cached_value(idx) {
                        Some(v) => v,
                        None => self.allocate_tagged_placeholder_with_span(
                            id,
                            LoadedObjectSpan::Vectorlike {
                                object: obj_span,
                                slots: None,
                            },
                        )?,
                    };
                    self.state.mark_populated(idx);
                    self.populate_bytecode_from_extras_with_span(id, value, obj_span)?;
                }
            }
            LoadObjectDescriptors::Snapshot(_) => {
                for index in 0..self.state.objects.len() {
                    if self.object_needs_no_post_fixup_population(index) {
                        continue;
                    }
                    self.populate_tagged_object(TaggedHeapRef {
                        index: index as u32,
                    })?;
                }
            }
        }
        self.hydrate_parked_weak_tables();
        // Every heap object the loader reconstructed from an image row is an
        // image resident; the first partition cycle makes exactly these
        // permanent. Mapped rows are already permanent through the mapped
        // side tables, and the heap ignores conses, mapped objects and static
        // values.
        // SAFETY: pdump loader runs serially before exposing loaded values;
        // `note_image_object` only stamps image-resident metadata and never
        // collects, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing Lisp payloads.
        unsafe {
            with_tagged_heap(|heap| {
                for index in 0..self.state.values.len() {
                    if let Some(value) = self.state.cached_value(index) {
                        heap.note_image_object(value);
                    }
                }
            })
        };
        Ok(())
    }

    /// Hydrate the weak tables the populate pass parked: every object their
    /// keys reach is populated now. Weak tables are hydrated at load rather
    /// than on first access so the GC's weak sweep never meets a pending
    /// table.
    #[doc(hidden)]
    pub fn hydrate_parked_weak_tables(&mut self) {
        for table in std::mem::take(&mut self.state.weak_tables) {
            // `as_hash_table` hydrates a pending table.
            let _ = table.as_hash_table();
        }
    }

    #[doc(hidden)]
    pub fn discard_restored_file_object_descriptors(&mut self) {
        if self.state.mapped_heap.is_none() {
            return;
        }
        let LoadObjectDescriptors::File(objects) = &mut self.state.objects else {
            return;
        };
        if !objects
            .iter()
            .all(restored_file_object_descriptor_is_discardable)
        {
            return;
        }

        // File-pdump restore has already installed every live value into
        // `state.values` and the returned Context.  At this point the
        // remaining descriptors are only no-payload sentinels or mapped
        // descriptors whose bytes live in the mmap image, so running their
        // enum destructors is pure startup overhead.
        unsafe {
            objects.discard_without_drop();
        }
    }

    /// Whether the placeholder pass must visit `index`. Cons and float
    /// cells are fully mapped. So, in effect, is a string row carrying its
    /// byte span: it is self-contained (the object-extra reader rejects a
    /// descriptor for one, `mapped_object_is_self_contained`), and its
    /// placeholder only validates the span the registration pass just
    /// validated and returns a value it does not cache (a later reference
    /// derives it again). A release build skips that call -- 22K of the
    /// image's 35K non-cons rows, each decoded twice more and probed for a
    /// descriptor there. Debug builds still make it for the sidecar
    /// verification it carries.
    #[doc(hidden)]
    pub fn object_needs_placeholder(&self, index: usize) -> bool {
        match self.state.spans.get(index) {
            LoadedObjectSpan::Cons(_) | LoadedObjectSpan::Float(_) => false,
            #[cfg(not(debug_assertions))]
            LoadedObjectSpan::String { data: Some(_), .. } => false,
            #[cfg(debug_assertions)]
            LoadedObjectSpan::String { data: Some(_), .. } => true,
            LoadedObjectSpan::String { data: None, .. }
            | LoadedObjectSpan::None
            | LoadedObjectSpan::Vectorlike { .. }
            | LoadedObjectSpan::Unmapped
            | LoadedObjectSpan::SlotsOnly(_) => true,
        }
    }

    #[doc(hidden)]
    pub fn object_is_fully_mapped_without_load_work(&self, index: usize) -> bool {
        matches!(
            self.state.spans.get(index),
            LoadedObjectSpan::Cons(_) | LoadedObjectSpan::Float(_)
        )
    }

    #[doc(hidden)]
    pub fn object_needs_no_post_fixup_population(&self, index: usize) -> bool {
        if self.object_is_fully_mapped_without_load_work(index) {
            return true;
        }
        let Some(object) = self.state.objects.get(index) else {
            // No descriptor record: self-contained. Extended bytecode spans
            // still need their extras-driven population pass.
            return self
                .bytecode_extras_span(TaggedHeapRef {
                    index: index as u32,
                })
                .is_none();
        };
        match object {
            DumpHeapObject::Vector(_)
            | DumpHeapObject::Lambda(_)
            | DumpHeapObject::Macro(_)
            | DumpHeapObject::Record(_) => self.mapped_slots_exist(TaggedHeapRef {
                index: index as u32,
            }),
            DumpHeapObject::Str { text_props, .. } => {
                text_props.is_empty() && self.state.spans.string(index).is_some()
            }
            DumpHeapObject::Float(_) => true,
            DumpHeapObject::Cons { .. }
            | DumpHeapObject::CharTable { .. }
            | DumpHeapObject::SubCharTable { .. }
            | DumpHeapObject::HashTable(_)
            | DumpHeapObject::Obarray { .. }
            | DumpHeapObject::BoolVector { .. }
            | DumpHeapObject::TsCompiledQuery { .. }
            | DumpHeapObject::FontSpec(_)
            | DumpHeapObject::FontEntity { .. }
            | DumpHeapObject::ByteCode(_)
            | DumpHeapObject::Marker(_)
            | DumpHeapObject::Overlay(_)
            | DumpHeapObject::Buffer(_)
            | DumpHeapObject::Window(_)
            | DumpHeapObject::Frame(_)
            | DumpHeapObject::Timer(_)
            | DumpHeapObject::Subr { .. }
            | DumpHeapObject::Free => false,
        }
    }

    #[doc(hidden)]
    pub fn apply_mapped_value_fixup_section(&mut self, section: &[u8]) -> Result<(), DumpError> {
        let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
            DumpError::ImageFormatError("value fixups require a writable mapped heap image".into())
        })?;
        let parts = value_fixups::section_parts(section)?;
        let batch = mapped_heap.value_word_batch()?;
        // Identity load: the baked words are already final — skip the
        // 127K-entry offset walk (no per-entry section reads, zero word
        // writes). The Value-class entries below are dumped as NIL
        // placeholders and must be applied on EVERY load: they carry Subr
        // function cells and unresolvable heap refs, and skipping them is
        // total startup failure, not a perf choice.
        let identity = PDUMP_LOAD_SYM_IDENTITY.with(|flag| flag.get());
        if !identity {
            self.apply_symbol_offset_fixups(&batch, parts.symbol_offsets)?;
        }
        value_fixups::for_each_value_entry(&parts, |location_offset, value| {
            let word = batch.word_ptr(location_offset)?;
            let value = self.load_value(&value);
            unsafe { word.cast::<Value>().write_unaligned(value) };
            Ok(())
        })
    }

    /// Apply the Symbol-class fixups: each entry is just a heap-word offset;
    /// the word already holds the dump-local SymId, so the whole class is
    /// read -> remap -> re-tag. The remap is borrowed ONCE for the loop --
    /// `load_sym_id`'s per-call thread-local borrow was a large share of the
    /// ~50 Ir/fixup this class used to cost across ~113K entries.
    #[doc(hidden)]
    pub(crate) fn apply_symbol_offset_fixups(
        &mut self,
        batch: &crate::emacs_core::pdump::mapped_heap::ValueWordBatch,
        offsets_le: &[u8],
    ) -> Result<(), DumpError> {
        if offsets_le.is_empty() {
            return Ok(());
        }
        PDUMP_LOAD_SYM_REMAP.with(|slot| {
            let slot = slot.borrow();
            let remap = slot.as_deref().ok_or_else(|| {
                DumpError::ImageFormatError(
                    "symbol fixups applied before the dump symbol table was restored".into(),
                )
            })?;
            for chunk in offsets_le.chunks_exact(4) {
                let offset = u64::from(u32::from_le_bytes(chunk.try_into().expect("4-byte chunk")));
                let word = batch.word_ptr(offset)?;
                // Format v12 bakes the word as Value::symbol(dump_local_id)
                // bits; untag, remap, re-tag.
                let baked = unsafe {
                    /* SAFETY: dumped word */
                    Value::from_bits(word.read_unaligned())
                };
                let dump_id = baked.as_bare_symbol_id().ok_or_else(|| {
                    DumpError::ImageFormatError(format!(
                        "symbol fixup word at offset {offset} does not hold baked symbol bits"
                    ))
                })?;
                let sym = remap
                    .get(dump_id.to_raw() as usize)
                    .copied()
                    .ok_or_else(|| {
                        DumpError::ImageFormatError(format!(
                            "symbol fixup id {} is outside the remap of {} slots",
                            dump_id.to_raw(),
                            remap.len()
                        ))
                    })?;
                unsafe { word.cast::<Value>().write_unaligned(Value::symbol(sym)) };
            }
            Ok(())
        })
    }

    #[doc(hidden)]
    pub fn apply_mapped_value_fixups(&mut self) -> Result<(), DumpError> {
        if self.state.value_fixups.is_empty() {
            return Ok(());
        }
        let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
            DumpError::ImageFormatError("value fixups require a writable mapped heap image".into())
        })?;
        let fixups = std::mem::take(&mut self.state.value_fixups);
        for fixup in fixups {
            self.apply_mapped_value_fixup(mapped_heap, fixup)?;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub(crate) fn apply_mapped_value_fixup(
        &mut self,
        mapped_heap: MappedHeapView,
        fixup: RawValueFixup,
    ) -> Result<(), DumpError> {
        match fixup {
            RawValueFixup::Symbol { location_offset } => {
                // One validation for the read-modify-write pair. Format v12:
                // the word holds BAKED Value::symbol(dump_local_id) bits —
                // reading it as a raw id would silently resolve symbol
                // 8*dump_id. Untag first, like the section walk.
                let word = mapped_heap.value_word_ptr(location_offset)?;
                let baked = unsafe {
                    /* SAFETY: dumped word */
                    Value::from_bits(word.read_unaligned())
                };
                let dump_id = baked.as_bare_symbol_id().ok_or_else(|| {
                    DumpError::ImageFormatError(format!(
                        "symbol value-fixup word at offset {location_offset} does not hold baked symbol bits"
                    ))
                })?;
                let value = Value::symbol(load_sym_id(&DumpSymId(dump_id.to_raw())));
                unsafe { word.cast::<Value>().write_unaligned(value) };
                Ok(())
            }
            RawValueFixup::Value {
                location_offset,
                value,
            } => {
                let word = mapped_heap.value_word_ptr(location_offset)?;
                let value = self.load_value(&value);
                unsafe { word.cast::<Value>().write_unaligned(value) };
                Ok(())
            }
        }
    }

    #[doc(hidden)]
    pub fn register_mapped_objects(&self) -> Result<(), DumpError> {
        self.register_mapped_objects_and_plan().map(|_| ())
    }

    /// Single-pass mapped-object registration plus preload worklist collection.
    ///
    /// Acquires `with_tagged_heap` ONCE around the span walk (instead of ~35K
    /// TLS lookups), decodes each `SpanRow` once directly from the mapped
    /// slice, and records the sparse `placeholders` and `bytecode_extras` lists
    /// needed by subsequent preload passes.
    fn register_mapped_objects_and_plan(&self) -> Result<PreloadSpanPlan, DumpError> {
        let mapped_heap = self.state.mapped_heap;
        let mut cons_run = MappedOffsetRun::new(std::mem::size_of::<ConsCell>() as u64, "cons");
        let mut float_run = MappedOffsetRun::new(std::mem::size_of::<FloatObj>() as u64, "float");

        let summary = self.state.spans.summary();
        let mut placeholders = Vec::with_capacity(summary.veclikes + 1024);
        let mut bytecode_extras = Vec::new();
        let object_count = self.state.objects.len();
        let bc_obj_size = std::mem::size_of::<ByteCodeObj>();

        // SAFETY: pdump loader runs serially during restore; registration only
        // populates mapped-object metadata and never collects, re-enters
        // `with_tagged_heap`, mints capability tokens, or mutates Lisp payloads.
        unsafe {
            with_tagged_heap(|heap| -> Result<(), DumpError> {
                heap.reserve_mapped_object_capacity(summary.veclikes, summary.strings);
                if summary.has_mapped_objects
                    && let Some(mapped_heap) = mapped_heap
                {
                    let (ptr, len) = mapped_heap.backing_range();
                    heap.register_mapped_image_backing(ptr, len);
                }

                if let Some((payload, count)) = self.state.spans.mapped_payload() {
                    use crate::emacs_core::pdump::object_starts::{
                        FLAG_EXTRA_SPAN, ROW_SIZE, SPAN_CONS, SPAN_FLOAT, SPAN_SLOTS_ONLY,
                        SPAN_STRING, SPAN_VECTORLIKE, SpanRow,
                    };
                    for (index, chunk) in payload.chunks_exact(ROW_SIZE).take(count).enumerate() {
                        let row: SpanRow = bytemuck::pod_read_unaligned(chunk);
                        match row.tag {
                            SPAN_CONS => {
                                cons_run.push(u64::from(row.a), |run_start, run_len| {
                                    let mapped_heap = mapped_heap.ok_or_else(|| {
                                        DumpError::ImageFormatError(
                                            "dump reserves mapped cons objects but image has no heap section"
                                                .into(),
                                        )
                                    })?;
                                    let ptr = mapped_heap
                                        .cons_cell_mut(DumpConsSpan { offset: run_start })?;
                                    // SAFETY: `ptr..ptr+run_len` is a validated cons
                                    // span in the loaded mapped image.
                                    heap.register_mapped_cons_range(ptr, run_len);
                                    Ok(())
                                })?;
                            }
                            SPAN_FLOAT => {
                                float_run.push(u64::from(row.a), |run_start, run_len| {
                                    let mapped_heap = mapped_heap.ok_or_else(|| {
                                        DumpError::ImageFormatError(
                                            "dump reserves mapped float objects but image has no heap section"
                                                .into(),
                                        )
                                    })?;
                                    let ptr = mapped_heap
                                        .float_obj_mut(DumpFloatSpan { offset: run_start })?;
                                    // SAFETY: `ptr..ptr+run_len` is a validated float
                                    // span in the loaded mapped image.
                                    heap.register_mapped_float_range(ptr, run_len);
                                    Ok(())
                                })?;
                            }
                            SPAN_STRING => {
                                let span = DumpStringSpan {
                                    offset: u64::from(row.a),
                                    len: u64::from(row.b),
                                };
                                let mapped_heap = mapped_heap.ok_or_else(|| {
                                    DumpError::ImageFormatError(
                                        "dump reserves mapped string objects but image has no heap section"
                                            .into(),
                                    )
                                })?;
                                let ptr = mapped_heap.string_obj_mut(span)?;
                                // SAFETY: `ptr` is a validated mapped `StringObj` span
                                // in the loaded image.
                                heap.register_mapped_string_object(
                                    ptr,
                                    std::mem::size_of::<StringObj>(),
                                );
                                let extra = row.flags & FLAG_EXTRA_SPAN != 0;
                                #[cfg(debug_assertions)]
                                let needs_placeholder = true;
                                #[cfg(not(debug_assertions))]
                                let needs_placeholder = !extra;
                                if index < object_count && needs_placeholder {
                                    let data = extra.then(|| DumpByteSpan {
                                        offset: u64::from(row.c),
                                        len: u64::from(row.d),
                                    });
                                    placeholders.push((
                                        index as u32,
                                        LoadedObjectSpan::String { object: span, data },
                                    ));
                                }
                            }
                            SPAN_VECTORLIKE => {
                                let span = DumpVecLikeSpan {
                                    offset: u64::from(row.a),
                                    len: u64::from(row.b),
                                };
                                let mapped_heap = mapped_heap.ok_or_else(|| {
                                    DumpError::ImageFormatError(
                                        "dump reserves mapped vectorlike objects but image has no heap section"
                                            .into(),
                                    )
                                })?;
                                let ptr = mapped_heap.veclike_header_mut(span)?;
                                let byte_len = usize::try_from(span.len).map_err(|_| {
                                    DumpError::ImageFormatError(
                                        "mapped vectorlike span length overflows usize".into(),
                                    )
                                })?;
                                // SAFETY: `ptr` addresses `byte_len` validated bytes
                                // of a mapped veclike object in the loaded image.
                                heap.register_mapped_veclike_object(ptr, byte_len);
                                if index < object_count {
                                    let slots =
                                        (row.flags & FLAG_EXTRA_SPAN != 0).then(|| DumpSlotSpan {
                                            offset: u64::from(row.c),
                                            len: u64::from(row.d),
                                        });
                                    placeholders.push((
                                        index as u32,
                                        LoadedObjectSpan::Vectorlike {
                                            object: span,
                                            slots,
                                        },
                                    ));
                                    if byte_len > bc_obj_size
                                        && (*ptr).type_tag == VecLikeType::ByteCode
                                    {
                                        bytecode_extras.push((index as u32, span));
                                    }
                                }
                            }
                            SPAN_SLOTS_ONLY => {
                                if index < object_count {
                                    placeholders.push((
                                        index as u32,
                                        LoadedObjectSpan::SlotsOnly(DumpSlotSpan {
                                            offset: u64::from(row.a),
                                            len: u64::from(row.b),
                                        }),
                                    ));
                                }
                            }
                            _ => {
                                if index < object_count {
                                    placeholders.push((index as u32, LoadedObjectSpan::Unmapped));
                                }
                            }
                        }
                    }
                } else if let Some(records) = self.state.spans.owned_slice() {
                    for (index, &record) in records.iter().enumerate() {
                        let in_objects = index < object_count;
                        match record {
                            LoadedObjectSpan::SlotsOnly(_) => {
                                if in_objects {
                                    placeholders.push((index as u32, record));
                                }
                            }
                            LoadedObjectSpan::Cons(span) => {
                                cons_run.push(span.offset, |run_start, run_len| {
                                    let mapped_heap = mapped_heap.ok_or_else(|| {
                                        DumpError::ImageFormatError(
                                            "dump reserves mapped cons objects but image has no heap section"
                                                .into(),
                                        )
                                    })?;
                                    let ptr = mapped_heap
                                        .cons_cell_mut(DumpConsSpan { offset: run_start })?;
                                    // SAFETY: `ptr..ptr+run_len` is a validated cons
                                    // span in the loaded mapped image.
                                    heap.register_mapped_cons_range(ptr, run_len);
                                    Ok(())
                                })?;
                            }
                            LoadedObjectSpan::Float(span) => {
                                float_run.push(span.offset, |run_start, run_len| {
                                    let mapped_heap = mapped_heap.ok_or_else(|| {
                                        DumpError::ImageFormatError(
                                            "dump reserves mapped float objects but image has no heap section"
                                                .into(),
                                        )
                                    })?;
                                    let ptr = mapped_heap
                                        .float_obj_mut(DumpFloatSpan { offset: run_start })?;
                                    // SAFETY: `ptr..ptr+run_len` is a validated float
                                    // span in the loaded mapped image.
                                    heap.register_mapped_float_range(ptr, run_len);
                                    Ok(())
                                })?;
                            }
                            LoadedObjectSpan::String { object: span, data } => {
                                let mapped_heap = mapped_heap.ok_or_else(|| {
                                    DumpError::ImageFormatError(
                                        "dump reserves mapped string objects but image has no heap section"
                                            .into(),
                                    )
                                })?;
                                let ptr = mapped_heap.string_obj_mut(span)?;
                                // SAFETY: `ptr` is a validated mapped `StringObj` span
                                // in the loaded image.
                                heap.register_mapped_string_object(
                                    ptr,
                                    std::mem::size_of::<StringObj>(),
                                );
                                #[cfg(debug_assertions)]
                                let needs_placeholder = {
                                    let _ = data;
                                    true
                                };
                                #[cfg(not(debug_assertions))]
                                let needs_placeholder = data.is_none();
                                if in_objects && needs_placeholder {
                                    placeholders.push((index as u32, record));
                                }
                            }
                            LoadedObjectSpan::Vectorlike { object: span, .. } => {
                                let mapped_heap = mapped_heap.ok_or_else(|| {
                                    DumpError::ImageFormatError(
                                        "dump reserves mapped vectorlike objects but image has no heap section"
                                            .into(),
                                    )
                                })?;
                                let ptr = mapped_heap.veclike_header_mut(span)?;
                                let byte_len = usize::try_from(span.len).map_err(|_| {
                                    DumpError::ImageFormatError(
                                        "mapped vectorlike span length overflows usize".into(),
                                    )
                                })?;
                                // SAFETY: `ptr` addresses `byte_len` validated bytes
                                // of a mapped veclike object in the loaded image.
                                heap.register_mapped_veclike_object(ptr, byte_len);
                                if in_objects {
                                    placeholders.push((index as u32, record));
                                    if byte_len > bc_obj_size
                                        && (*ptr).type_tag == VecLikeType::ByteCode
                                    {
                                        bytecode_extras.push((index as u32, span));
                                    }
                                }
                            }
                            LoadedObjectSpan::None | LoadedObjectSpan::Unmapped => {
                                if in_objects {
                                    placeholders.push((index as u32, record));
                                }
                            }
                        }
                    }
                }

                cons_run.finish(|run_start, run_len| {
                    let mapped_heap = mapped_heap.ok_or_else(|| {
                        DumpError::ImageFormatError(
                            "dump reserves mapped cons objects but image has no heap section"
                                .into(),
                        )
                    })?;
                    let ptr = mapped_heap.cons_cell_mut(DumpConsSpan { offset: run_start })?;
                    // SAFETY: `ptr..ptr+run_len` is a validated trailing cons span
                    // in the loaded mapped image.
                    heap.register_mapped_cons_range(ptr, run_len);
                    Ok::<(), DumpError>(())
                })?;
                float_run.finish(|run_start, run_len| {
                    let mapped_heap = mapped_heap.ok_or_else(|| {
                        DumpError::ImageFormatError(
                            "dump reserves mapped float objects but image has no heap section"
                                .into(),
                        )
                    })?;
                    let ptr = mapped_heap.float_obj_mut(DumpFloatSpan { offset: run_start })?;
                    // SAFETY: `ptr..ptr+run_len` is a validated trailing float span
                    // in the loaded mapped image.
                    heap.register_mapped_float_range(ptr, run_len);
                    Ok::<(), DumpError>(())
                })?;
                Ok(())
            })?
        };
        Ok(PreloadSpanPlan {
            placeholders,
            bytecode_extras,
        })
    }

    #[doc(hidden)]
    pub(crate) fn allocate_mapped_self_contained_veclike_with_spans(
        &mut self,
        id: TaggedHeapRef,
        span: DumpVecLikeSpan,
        slots_span: Option<DumpSlotSpan>,
    ) -> Result<Option<Value>, DumpError> {
        let index = id.index as usize;
        if self.state.objects.get(index).is_some() {
            return Ok(None);
        }
        let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
            DumpError::ImageFormatError(
                "dump reserves mapped vectorlike objects but image has no heap section".into(),
            )
        })?;
        let slot_count = match slots_span {
            Some(s) => usize::try_from(s.len).map_err(|_| {
                DumpError::ImageFormatError("mapped slot span length overflows usize".into())
            })?,
            None => 0,
        };
        let mapped_slots_without_copy =
            |expected_len: usize| -> Result<Option<LispValueVec>, DumpError> {
                let Some(s) = slots_span else {
                    return Ok(None);
                };
                let ptr = mapped_heap.slots_mut(s, expected_len)?;
                // SAFETY: `slots_mut` returns an aligned `*mut TaggedValue` into
                // the private `PROT_READ | PROT_WRITE` pdump heap mapping covering
                // `expected_len` pre-baked words that outlives this `LispValueVec`.
                Ok(Some(unsafe {
                    LispValueVec::mapped_from_pdump_bytes(
                        ptr.cast::<u8>().cast_const(),
                        expected_len,
                    )
                }))
            };
        let value = match mapped_heap.veclike_type(span)? {
            VecLikeType::Vector => {
                let ptr = mapped_heap.typed_object_mut::<VectorObj>(span, "vector")?;
                let data = mapped_slots_without_copy(slot_count)?
                    .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; slot_count]));
                unsafe {
                    std::ptr::write(
                        ptr,
                        VectorObj {
                            header: VecLikeHeader::new(VecLikeType::Vector),
                            data,
                        },
                    );
                    Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                }
            }
            VecLikeType::Lambda => {
                let len = slot_count.max(CLOSURE_MIN_SLOTS);
                let ptr = mapped_heap.typed_object_mut::<LambdaObj>(span, "lambda")?;
                let data = mapped_slots_without_copy(slot_count)?
                    .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; len]));
                unsafe {
                    std::ptr::write(
                        ptr,
                        LambdaObj {
                            header: VecLikeHeader::new(VecLikeType::Lambda),
                            data,
                            parsed_params: std::sync::OnceLock::new(),
                        },
                    );
                    Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                }
            }
            VecLikeType::Macro => {
                let len = slot_count.max(CLOSURE_MIN_SLOTS);
                let ptr = mapped_heap.typed_object_mut::<MacroObj>(span, "macro")?;
                let data = mapped_slots_without_copy(slot_count)?
                    .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; len]));
                unsafe {
                    std::ptr::write(
                        ptr,
                        MacroObj {
                            header: VecLikeHeader::new(VecLikeType::Macro),
                            data,
                            parsed_params: std::sync::OnceLock::new(),
                        },
                    );
                    Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                }
            }
            VecLikeType::Record => {
                let ptr = mapped_heap.typed_object_mut::<RecordObj>(span, "record")?;
                let data = mapped_slots_without_copy(slot_count)?
                    .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; slot_count]));
                unsafe {
                    std::ptr::write(
                        ptr,
                        RecordObj {
                            header: VecLikeHeader::new(VecLikeType::Record),
                            data,
                        },
                    );
                    Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                }
            }
            VecLikeType::CharTable => {
                let ptr = mapped_heap.typed_object_mut::<CharTableObj>(span, "char-table")?;
                let extras = mapped_slots_without_copy(slot_count)?
                    .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; slot_count]));
                unsafe {
                    std::ptr::addr_of_mut!((*ptr).header)
                        .write(VecLikeHeader::new(VecLikeType::CharTable));
                    std::ptr::addr_of_mut!((*ptr).extras).write(extras);
                    Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                }
            }
            VecLikeType::SubCharTable => {
                let ptr =
                    mapped_heap.typed_object_mut::<SubCharTableObj>(span, "sub-char-table")?;
                let contents = mapped_slots_without_copy(slot_count)?
                    .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; slot_count]));
                unsafe {
                    std::ptr::addr_of_mut!((*ptr).header)
                        .write(VecLikeHeader::new(VecLikeType::SubCharTable));
                    std::ptr::addr_of_mut!((*ptr).contents).write(contents);
                    Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                }
            }
            VecLikeType::ByteCode => {
                let ptr = mapped_heap.typed_object_mut::<ByteCodeObj>(span, "bytecode")?;
                let extras_len =
                    (span.len as usize).saturating_sub(std::mem::size_of::<ByteCodeObj>());
                if extras_len > 0 {
                    unsafe { Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>()) }
                } else {
                    let function = unsafe {
                        /* SAFETY: ops_sealed may be true only for seal_ops-normalized ops and stack_verified only after verify_stack_effects proved the ops against max_stack and the entry depth */
                        ByteCodeFunction::from_parts(
                            crate::emacs_core::bytecode::fresh_bytecode_source_id(),
                            Vec::new(),
                            false,
                            false,
                            Vec::new().into(),
                            StackDepth::ZERO,
                            LambdaParams::simple(Vec::new()).into(),
                            Value::NIL,
                            false,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            4,
                            Vec::new(),
                        )
                    };
                    unsafe {
                        std::ptr::write(
                            ptr,
                            ByteCodeObj {
                                header: VecLikeHeader::new(VecLikeType::ByteCode),
                                data: function,
                                slot_objects: ByteCodeSlotObjects::EMPTY,
                            },
                        );
                        Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                    }
                }
            }
            VecLikeType::Marker | VecLikeType::Overlay | VecLikeType::BoolVector => {
                return Err(DumpError::ImageFormatError(
                    "mapped marker/overlay/bool-vector is missing ObjectExtra descriptor".into(),
                ));
            }
            other @ (VecLikeType::Bignum
            | VecLikeType::Finalizer
            | VecLikeType::SymbolWithPos
            | VecLikeType::UserPtr
            | VecLikeType::Process
            | VecLikeType::Frame
            | VecLikeType::Window
            | VecLikeType::Buffer
            | VecLikeType::HashTable
            | VecLikeType::Obarray
            | VecLikeType::Terminal
            | VecLikeType::WindowConfiguration
            | VecLikeType::Subr
            | VecLikeType::Xwidget
            | VecLikeType::XwidgetView
            | VecLikeType::Thread
            | VecLikeType::Mutex
            | VecLikeType::CondVar
            | VecLikeType::ModuleFunction
            | VecLikeType::TsParser
            | VecLikeType::TsNode
            | VecLikeType::TsCompiledQuery
            | VecLikeType::Sqlite
            | VecLikeType::Font
            | VecLikeType::FontSpec
            | VecLikeType::FontEntity
            | VecLikeType::Timer
            | VecLikeType::SurfaceHandle
            | VecLikeType::VideoHandle) => {
                return Err(DumpError::ImageFormatError(format!(
                    "unexpected self-contained mapped vectorlike type {other:?}"
                )));
            }
        };
        self.state.set_cached_value(index, value);
        Ok(Some(value))
    }

    #[doc(hidden)]
    pub(crate) fn heap_ref_to_value(&mut self, id: TaggedHeapRef) -> Value {
        self.allocate_tagged_placeholder(id)
            .expect("pdump placeholder allocation should succeed")
    }

    #[doc(hidden)]
    pub fn load_cached_buffer(&mut self, id: u64) -> Value {
        *self
            .state
            .buffers
            .entry(id)
            .or_insert_with(|| Value::make_buffer(BufferId(id)))
    }

    #[doc(hidden)]
    pub fn load_cached_window(&mut self, id: u64) -> Value {
        *self
            .state
            .windows
            .entry(id)
            .or_insert_with(|| Value::make_window(id))
    }

    #[doc(hidden)]
    pub fn load_cached_frame(&mut self, id: u64) -> Value {
        *self
            .state
            .frames
            .entry(id)
            .or_insert_with(|| Value::mint_frame(id))
    }

    #[doc(hidden)]
    pub fn load_cached_timer(&mut self, id: u64) -> Value {
        *self
            .state
            .timers
            .entry(id)
            .or_insert_with(|| Value::make_timer(id))
    }

    #[doc(hidden)]
    pub fn load_dump_string(
        &self,
        data: &DumpByteData,
        size: usize,
        size_byte: i64,
    ) -> Result<LispString, DumpError> {
        match data {
            DumpByteData::Owned(bytes) => Ok(LispString::from_dump(bytes.clone(), size, size_byte)),
            DumpByteData::Mapped(_) => {
                let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
                    DumpError::ImageFormatError(
                        "dump references mapped heap bytes but image has no heap section".into(),
                    )
                })?;
                let bytes = mapped_heap.bytes(data)?;
                unsafe { LispString::from_mapped_bytes(bytes.ptr, bytes.len, size, size_byte) }
                    .map_err(|err| DumpError::ImageFormatError(err.to_string()))
            }
            DumpByteData::StaticRoData { key, len } => {
                if size_byte != -2 {
                    return Err(DumpError::ImageFormatError(format!(
                        "static rodata string has non-rodata size_byte {size_byte}"
                    )));
                }
                let len = usize::try_from(*len).map_err(|_| {
                    DumpError::ImageFormatError(
                        "static rodata string length overflows usize".into(),
                    )
                })?;
                LispString::from_registered_rodata_unibyte(*key, len, size).ok_or_else(|| {
                    DumpError::ImageFormatError(format!(
                        "static rodata string key {key:#x} length {len} is not registered"
                    ))
                })
            }
        }
    }

    /// # Safety
    /// `ptr` must point to a valid, exclusively accessible mapped [`StringObj`]
    /// whose storage sidecar can be verified or installed for `data`.
    #[doc(hidden)]
    pub unsafe fn install_mapped_string_sidecars(
        &self,
        ptr: *mut StringObj,
        data: &DumpByteData,
    ) -> Result<(), DumpError> {
        match data {
            DumpByteData::Mapped(_) => {
                // The dump writer bakes the byte-span offset into the
                // StringObj data field and emits an ImageRelocation for it
                // (write_raw_string_obj), so the sidecar pointer is already
                // installed before reconstruction runs.
                // validate_storage_install's pointer-match arm proved exactly
                // that on every load: the pre-set pointer had to equal the
                // re-derived one. Verification-only, so debug builds (where
                // every round-trip test runs) keep it and release trusts the
                // relocation - ~30K strings' worth of span re-derivation,
                // NUL probes, and redundant re-stores per load.
                #[cfg(debug_assertions)]
                {
                    let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
                        DumpError::ImageFormatError(
                            "dump references mapped heap bytes but image has no heap section"
                                .into(),
                        )
                    })?;
                    let bytes = mapped_heap.bytes(data)?;
                    unsafe {
                        (*ptr)
                            .data
                            .install_mapped_storage_sidecar(bytes.ptr, bytes.len)
                            .map_err(DumpError::ImageFormatError)?;
                    }
                }
                Ok(())
            }
            DumpByteData::StaticRoData { key, len } => {
                let len = usize::try_from(*len).map_err(|_| {
                    DumpError::ImageFormatError(
                        "static rodata string length overflows usize".into(),
                    )
                })?;
                unsafe {
                    (*ptr)
                        .data
                        .install_registered_rodata_sidecar(*key, len)
                        .map_err(DumpError::ImageFormatError)?;
                }
                Ok(())
            }
            DumpByteData::Owned(_) => Err(DumpError::ImageFormatError(
                "mapped string object still references owned byte data".into(),
            )),
        }
    }

    #[doc(hidden)]
    pub(crate) fn mapped_slots_for_object(
        &self,
        id: TaggedHeapRef,
        slots: &[Value],
    ) -> Result<Option<LispValueVec>, DumpError> {
        let Some(ptr) = self.mapped_slots_ptr_for_object(id, slots.len())? else {
            return Ok(None);
        };
        if !slots.is_empty() {
            unsafe {
                std::ptr::copy_nonoverlapping(slots.as_ptr(), ptr, slots.len());
            }
        }
        // SAFETY: `mapped_slots_ptr_for_object` returns an aligned `*mut TaggedValue`
        // into the private `PROT_READ | PROT_WRITE` pdump heap mapping covering
        // `slots.len()` initialized words that outlives this `LispValueVec`.
        Ok(Some(unsafe {
            LispValueVec::mapped_from_pdump_bytes(ptr.cast::<u8>().cast_const(), slots.len())
        }))
    }

    #[doc(hidden)]
    pub(crate) fn mapped_slots_for_object_without_copy(
        &self,
        id: TaggedHeapRef,
        expected_len: usize,
    ) -> Result<Option<LispValueVec>, DumpError> {
        let Some(ptr) = self.mapped_slots_ptr_for_object(id, expected_len)? else {
            return Ok(None);
        };
        // SAFETY: `mapped_slots_ptr_for_object` returns an aligned `*mut TaggedValue`
        // into the private `PROT_READ | PROT_WRITE` pdump heap mapping covering
        // `expected_len` pre-baked words that outlives this `LispValueVec`.
        Ok(Some(unsafe {
            LispValueVec::mapped_from_pdump_bytes(ptr.cast::<u8>().cast_const(), expected_len)
        }))
    }

    #[doc(hidden)]
    pub(crate) fn mapped_slot_count_or(
        &self,
        id: TaggedHeapRef,
        fallback_len: usize,
    ) -> Result<usize, DumpError> {
        let Some(span) = self.state.spans.slots(id.index as usize) else {
            return Ok(fallback_len);
        };
        usize::try_from(span.len).map_err(|_| {
            DumpError::ImageFormatError("mapped slot span length overflows usize".into())
        })
    }

    #[doc(hidden)]
    pub(crate) fn mapped_slots_ptr_for_object(
        &self,
        id: TaggedHeapRef,
        expected_len: usize,
    ) -> Result<Option<*mut TaggedValue>, DumpError> {
        let Some(span) = self.state.spans.slots(id.index as usize) else {
            return Ok(None);
        };
        let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
            DumpError::ImageFormatError(
                "dump reserves mapped vector slots but image has no heap section".into(),
            )
        })?;
        mapped_heap.slots_mut(span, expected_len).map(Some)
    }

    #[doc(hidden)]
    pub(crate) fn mapped_float_obj_for_object(
        &self,
        id: TaggedHeapRef,
    ) -> Result<Option<*mut FloatObj>, DumpError> {
        let Some(span) = self.state.spans.float(id.index as usize) else {
            return Ok(None);
        };
        let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
            DumpError::ImageFormatError(
                "dump reserves mapped float objects but image has no heap section".into(),
            )
        })?;
        mapped_heap.float_obj_mut(span).map(Some)
    }

    /// Reconstruct a self-contained string directly from the heap image.
    ///
    /// Mirrors `allocate_mapped_self_contained_veclike`: property-free strings
    /// with mapped bytes have no object-extra descriptor; the object-starts
    /// span carries the byte-data span instead.  The
    /// StringObj header is already baked into the image with its data pointer
    /// relocated (`write_raw_string_obj`); the only load-time work is allocating
    /// the storage-sidecar box that marks the bytes as mapped.
    #[doc(hidden)]
    pub(crate) fn allocate_mapped_self_contained_string(
        &mut self,
        id: TaggedHeapRef,
    ) -> Result<Option<Value>, DumpError> {
        let index = id.index as usize;
        if self.state.objects.get(index).is_some() {
            return Ok(None);
        }
        let Some(byte_span) = self.state.spans.string_self_contained_data(index) else {
            return Ok(None);
        };
        let ptr = self.mapped_string_obj_for_object(id)?.ok_or_else(|| {
            DumpError::ImageFormatError(
                "self-contained string span has no mapped string object".into(),
            )
        })?;
        unsafe {
            debug_assert!(matches!((*ptr).header.kind, HeapObjectKind::String));
        }
        // Self-contained strings are always DumpByteData::Mapped, whose
        // sidecar the relocation pass already installed; the call is
        // verification-only (see install_mapped_string_sidecars) so release
        // skips even the empty-arm dispatch here.
        #[cfg(debug_assertions)]
        {
            let data = DumpByteData::Mapped(byte_span);
            // SAFETY: `ptr` is the live mapped `StringObj` resolved above.
            unsafe { self.install_mapped_string_sidecars(ptr, &data)? };
        }
        #[cfg(not(debug_assertions))]
        let _ = byte_span;
        Ok(Some(unsafe { Value::from_string_ptr(ptr) }))
    }

    #[doc(hidden)]
    pub(crate) fn mapped_string_obj_for_object(
        &self,
        id: TaggedHeapRef,
    ) -> Result<Option<*mut StringObj>, DumpError> {
        let Some(span) = self.state.spans.string(id.index as usize) else {
            return Ok(None);
        };
        let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
            DumpError::ImageFormatError(
                "dump reserves mapped string objects but image has no heap section".into(),
            )
        })?;
        mapped_heap.string_obj_mut(span).map(Some)
    }

    #[doc(hidden)]
    pub(crate) fn mapped_typed_object_for_object<T: 'static>(
        &self,
        id: TaggedHeapRef,
        label: &'static str,
    ) -> Result<Option<*mut T>, DumpError> {
        let Some(span) = self.state.spans.vectorlike(id.index as usize) else {
            return Ok(None);
        };
        let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
            DumpError::ImageFormatError(
                "dump reserves mapped vectorlike objects but image has no heap section".into(),
            )
        })?;
        mapped_heap.typed_object_mut::<T>(span, label).map(Some)
    }

    /// Install mapped slot storage on a freshly allocated vector placeholder.
    ///
    /// # Safety
    /// `value` must be a pre-publish pdump restore placeholder with no live
    /// shared references: this replaces `(*ptr).data` without a GC write
    /// barrier.
    #[doc(hidden)]
    pub unsafe fn install_mapped_vector_slots(value: Value, storage: LispValueVec) -> bool {
        if value.veclike_type() != Some(VecLikeType::Vector) {
            return false;
        }
        let ptr = value.as_veclike_ptr().unwrap() as *mut VectorObj;
        // SAFETY: type check established `VectorObj`; caller guarantees pre-publish exclusivity.
        unsafe {
            (*ptr).data = storage;
        }
        true
    }

    /// Install mapped slot storage on a freshly allocated record placeholder.
    ///
    /// # Safety
    /// `value` must be a pre-publish pdump restore placeholder with no live
    /// shared references: this replaces `(*ptr).data` without a GC write
    /// barrier.
    #[doc(hidden)]
    pub unsafe fn install_mapped_record_slots(value: Value, storage: LispValueVec) -> bool {
        if value.veclike_type() != Some(VecLikeType::Record) {
            return false;
        }
        let ptr = value.as_veclike_ptr().unwrap() as *mut RecordObj;
        // SAFETY: type check established `RecordObj`; caller guarantees pre-publish exclusivity.
        unsafe {
            (*ptr).data = storage;
        }
        true
    }

    /// Install mapped slot storage on a freshly allocated closure placeholder.
    ///
    /// # Safety
    /// `value` must be a pre-publish pdump restore placeholder with no live
    /// shared references: this clears `(*ptr).parsed_params` (`take()`) and
    /// replaces `(*ptr).data` without a GC write barrier.
    #[doc(hidden)]
    pub unsafe fn install_mapped_closure_slots(value: Value, storage: LispValueVec) -> bool {
        match value.veclike_type() {
            Some(VecLikeType::Lambda) => {
                let ptr = value.as_veclike_ptr().unwrap() as *mut LambdaObj;
                // SAFETY: type check established `LambdaObj`; caller guarantees pre-publish exclusivity.
                unsafe {
                    let obj = &mut *ptr;
                    let _ = obj.parsed_params.take();
                    obj.data = storage;
                }
                true
            }
            Some(VecLikeType::Macro) => {
                let ptr = value.as_veclike_ptr().unwrap() as *mut MacroObj;
                // SAFETY: type check established `MacroObj`; caller guarantees pre-publish exclusivity.
                unsafe {
                    let obj = &mut *ptr;
                    let _ = obj.parsed_params.take();
                    obj.data = storage;
                }
                true
            }
            Some(
                VecLikeType::Vector
                | VecLikeType::Bignum
                | VecLikeType::Marker
                | VecLikeType::Overlay
                | VecLikeType::Finalizer
                | VecLikeType::SymbolWithPos
                | VecLikeType::UserPtr
                | VecLikeType::Process
                | VecLikeType::Frame
                | VecLikeType::Window
                | VecLikeType::BoolVector
                | VecLikeType::Buffer
                | VecLikeType::HashTable
                | VecLikeType::Obarray
                | VecLikeType::Terminal
                | VecLikeType::WindowConfiguration
                | VecLikeType::Subr
                | VecLikeType::Xwidget
                | VecLikeType::XwidgetView
                | VecLikeType::Thread
                | VecLikeType::Mutex
                | VecLikeType::CondVar
                | VecLikeType::ModuleFunction
                | VecLikeType::TsParser
                | VecLikeType::TsNode
                | VecLikeType::TsCompiledQuery
                | VecLikeType::Sqlite
                | VecLikeType::CharTable
                | VecLikeType::SubCharTable
                | VecLikeType::Record
                | VecLikeType::Font
                | VecLikeType::FontSpec
                | VecLikeType::FontEntity
                | VecLikeType::ByteCode
                | VecLikeType::Timer
                | VecLikeType::SurfaceHandle
                | VecLikeType::VideoHandle,
            )
            | None => false,
        }
    }

    /// Install restored `ByteCodeFunction` data on a freshly allocated
    /// bytecode placeholder.
    ///
    /// # Safety
    /// `value` must be a pre-publish pdump restore placeholder with no live
    /// shared references: this replaces `(*ptr).data` without a GC write
    /// barrier.
    #[doc(hidden)]
    pub unsafe fn install_restored_bytecode_data(
        value: Value,
        data: ByteCodeFunction,
    ) -> Result<(), DumpError> {
        if value.veclike_type() != Some(VecLikeType::ByteCode) {
            return Err(DumpError::ImageFormatError(
                "pdump bytecode descriptor resolved to non-bytecode object".into(),
            ));
        }
        let ptr = value.as_veclike_ptr().unwrap() as *mut ByteCodeObj;
        // This is pdump restore-time initialization of a freshly allocated
        // placeholder.  GNU applies dump relocations directly into restored
        // objects here; no user-observable heap mutation has happened yet.
        // SAFETY: type check established `ByteCodeObj`; caller guarantees pre-publish exclusivity.
        unsafe {
            (*ptr).data = data;
        }
        Ok(())
    }

    /// Restore-time twin of `mutate::install_bytecode_slot_object`: the
    /// object is not yet user-observable (pre-publish), so no barrier.
    ///
    /// Returns false when `value` is not a bytecode object. The cast is
    /// unreachable for any other veclike type.
    ///
    /// # Safety
    /// `value` must be a pre-publish pdump restore placeholder (so skipping
    /// the GC write barrier is sound).
    #[doc(hidden)]
    pub unsafe fn install_restored_bytecode_slot_object(
        value: Value,
        slot: ByteCodeSlotObject,
        object: Value,
    ) -> bool {
        if value.veclike_type() != Some(VecLikeType::ByteCode) {
            return false;
        }
        let Some(header) = value.as_veclike_ptr() else {
            return false;
        };
        let ptr = header as *const ByteCodeObj;
        if slot == ByteCodeSlotObject::Constants {
            neovm_value::tagged::mutate::mark_vector_as_bytecode_constants(object);
            // If a dumped bytecode object's constants vector was already
            // mutated before dump (or differs from `data.constants()`), mark
            // the mutation epoch dirty so interpreter fast paths consult the
            // live `slot_objects.constants` vector.
            let differs = unsafe {
                let obj_ref = &*ptr;
                object
                    .as_veclike_ptr()
                    .is_some_and(|h| (*h).has_mutated_bytecode_constants())
                    || (!obj_ref.data.is_pdump_stub()
                        && object.as_vector_data().is_some_and(|items| {
                            let pool = obj_ref.data.constants().as_slice();
                            items.len() != pool.len()
                                || items.iter().zip(pool).any(|(a, b)| a.bits() != b.bits())
                        }))
            };
            if differs {
                neovm_value::tagged::mutate::note_bytecode_constants_epoch_dirty();
            }
        }
        // SAFETY: the type test established a live byte-code object. The
        // slot words are atomics. Caller guarantees this runs pre-publish.
        unsafe { (*ptr).slot_objects.set(slot, object) };
        true
    }

    #[doc(hidden)]
    pub(crate) fn mapped_cons_has_raw_words(
        &self,
        id: TaggedHeapRef,
        _car: &DumpValue,
        _cdr: &DumpValue,
    ) -> bool {
        // If a mapped cons span exists, the HeapImage bytes are the
        // source of truth (set by relocation).  The placeholder car/cdr
        // DumpValue is irrelevant for Category A objects.
        self.state.spans.cons(id.index as usize).is_some()
    }

    #[doc(hidden)]
    pub(crate) fn mapped_slots_exist(&self, id: TaggedHeapRef) -> bool {
        self.state.spans.slots(id.index as usize).is_some()
    }

    /// Populate a pre-publish pdump placeholder directly from mapped heap
    /// slots without cloning its descriptor. Only valid during restore before
    /// the object is published to Lisp or GC.
    pub(crate) fn populate_from_mapped_heap_without_descriptor_clone(
        &mut self,
        id: TaggedHeapRef,
        value: Value,
        object: &DumpHeapObject,
    ) -> Result<bool, DumpError> {
        match object {
            DumpHeapObject::Cons { .. } => {
                if self.state.spans.cons(id.index as usize).is_some() {
                    return Ok(true);
                }
            }
            DumpHeapObject::Vector(items) => {
                if self.mapped_slots_exist(id) {
                    let len = self.mapped_slot_count_or(id, items.len())?;
                    let storage = self
                        .mapped_slots_for_object_without_copy(id, len)?
                        .ok_or_else(|| {
                            DumpError::ImageFormatError(
                                "mapped vector object has no mapped slot storage".into(),
                            )
                        })?;
                    // SAFETY: `value` is a pre-publish pdump restore placeholder.
                    let _ = unsafe { Self::install_mapped_vector_slots(value, storage) };
                    return Ok(true);
                }
            }
            DumpHeapObject::Lambda(slots) | DumpHeapObject::Macro(slots) => {
                if self.mapped_slots_exist(id) {
                    let len = self.mapped_slot_count_or(id, slots.len())?;
                    let storage = self
                        .mapped_slots_for_object_without_copy(id, len)?
                        .ok_or_else(|| {
                            DumpError::ImageFormatError(
                                "mapped closure object has no mapped slot storage".into(),
                            )
                        })?;
                    // SAFETY: `value` is a pre-publish pdump restore placeholder.
                    let _ = unsafe { Self::install_mapped_closure_slots(value, storage) };
                    return Ok(true);
                }
            }
            DumpHeapObject::Record(items) => {
                if self.mapped_slots_exist(id) {
                    let len = self.mapped_slot_count_or(id, items.len())?;
                    let storage = self
                        .mapped_slots_for_object_without_copy(id, len)?
                        .ok_or_else(|| {
                            DumpError::ImageFormatError(
                                "mapped record object has no mapped slot storage".into(),
                            )
                        })?;
                    // SAFETY: `value` is a pre-publish pdump restore placeholder.
                    let _ = unsafe { Self::install_mapped_record_slots(value, storage) };
                    return Ok(true);
                }
            }
            DumpHeapObject::Str { text_props, .. } if text_props.is_empty() => {
                return Ok(true);
            }
            DumpHeapObject::Float(_) => {
                return Ok(true);
            }
            DumpHeapObject::Str { .. }
            | DumpHeapObject::CharTable { .. }
            | DumpHeapObject::SubCharTable { .. }
            | DumpHeapObject::HashTable(_)
            | DumpHeapObject::Obarray { .. }
            | DumpHeapObject::BoolVector { .. }
            | DumpHeapObject::TsCompiledQuery { .. }
            | DumpHeapObject::FontSpec(_)
            | DumpHeapObject::FontEntity { .. }
            | DumpHeapObject::ByteCode(_)
            | DumpHeapObject::Marker(_)
            | DumpHeapObject::Overlay(_)
            | DumpHeapObject::Buffer(_)
            | DumpHeapObject::Window(_)
            | DumpHeapObject::Frame(_)
            | DumpHeapObject::Timer(_)
            | DumpHeapObject::Subr { .. }
            | DumpHeapObject::Free => {}
        }

        Ok(false)
    }

    #[doc(hidden)]
    pub(crate) fn allocate_tagged_placeholder(
        &mut self,
        id: TaggedHeapRef,
    ) -> Result<Value, DumpError> {
        let span = self.state.spans.get(id.index as usize);
        self.allocate_tagged_placeholder_with_span(id, span)
    }

    pub(crate) fn allocate_tagged_placeholder_with_span(
        &mut self,
        id: TaggedHeapRef,
        span: crate::emacs_core::pdump::object_starts::LoadedObjectSpan,
    ) -> Result<Value, DumpError> {
        if let Some(value) = self.state.cached_value(id.index as usize) {
            return Ok(value);
        }
        // One span-table dispatch instead of sequential mapped probes.
        match span {
            crate::emacs_core::pdump::object_starts::LoadedObjectSpan::Cons(span) => {
                let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
                    DumpError::ImageFormatError(
                        "dump reserves mapped cons cells but image has no heap section".into(),
                    )
                })?;
                let cell = mapped_heap.cons_cell_mut(span)?;
                let value = unsafe { Value::from_cons_ptr(cell) };
                self.state.set_cached_value(id.index as usize, value);
                return Ok(value);
            }
            crate::emacs_core::pdump::object_starts::LoadedObjectSpan::Float(float_span) => {
                let mapped_heap = self.state.mapped_heap.ok_or_else(|| {
                    DumpError::ImageFormatError(
                        "dump reserves mapped float objects but image has no heap section".into(),
                    )
                })?;
                let ptr = mapped_heap.float_obj_mut(float_span)?;
                let value = unsafe { Value::from_float_ptr(ptr) };
                self.state.set_cached_value(id.index as usize, value);
                return Ok(value);
            }
            crate::emacs_core::pdump::object_starts::LoadedObjectSpan::Vectorlike {
                object,
                slots,
            } => {
                if let Some(value) =
                    self.allocate_mapped_self_contained_veclike_with_spans(id, object, slots)?
                {
                    return Ok(value);
                }
            }
            crate::emacs_core::pdump::object_starts::LoadedObjectSpan::String { .. } => {
                if let Some(value) = self.allocate_mapped_self_contained_string(id)? {
                    return Ok(value);
                }
            }
            crate::emacs_core::pdump::object_starts::LoadedObjectSpan::None
            | crate::emacs_core::pdump::object_starts::LoadedObjectSpan::Unmapped
            | crate::emacs_core::pdump::object_starts::LoadedObjectSpan::SlotsOnly(_) => {}
        }
        let object = self.state.objects.get(id.index as usize).ok_or_else(|| {
            DumpError::ImageFormatError(format!(
                "dump object {} has neither a mapped representation nor a descriptor",
                id.index
            ))
        })?;
        let value = match object {
            DumpHeapObject::Cons { .. } => Value::cons(Value::NIL, Value::NIL),
            DumpHeapObject::Vector(items) => {
                let len = self.mapped_slot_count_or(id, items.len())?;
                if let Some(ptr) = self.mapped_typed_object_for_object::<VectorObj>(id, "vector")? {
                    let data = self
                        .mapped_slots_for_object_without_copy(id, len)?
                        .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; len]));
                    unsafe {
                        std::ptr::write(
                            ptr,
                            VectorObj {
                                header: VecLikeHeader::new(VecLikeType::Vector),
                                data,
                            },
                        );
                        Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                    }
                } else {
                    Value::make_vector(vec![Value::NIL; len])
                }
            }
            DumpHeapObject::CharTable { extras, .. } => {
                let extra_len = extras.len();
                Value::make_char_table(Value::NIL, Value::NIL, extra_len)
            }
            DumpHeapObject::SubCharTable {
                depth,
                min_char,
                contents,
            } => {
                let depth = i32::try_from(*depth).map_err(|_| {
                    DumpError::ImageFormatError("sub-char-table depth overflows i32".into())
                })?;
                let min_char = i32::try_from(*min_char).map_err(|_| {
                    DumpError::ImageFormatError("sub-char-table min-char overflows i32".into())
                })?;
                Value::make_sub_char_table(depth, min_char, vec![Value::NIL; contents.len()])
            }
            // SAFETY: pure allocation (`alloc_hash_table`) during pdump load;
            // never collects, sweeps, re-enters `with_tagged_heap`, mints
            // capability tokens, or mutates existing payloads.
            DumpHeapObject::HashTable(ht) => unsafe {
                with_tagged_heap(|heap| {
                    // GNU pdumper restores the hash table header first and wires
                    // the key/value arrays via relocation.  This placeholder is
                    // only for identity during graph fixups, so avoid allocating
                    // maps that population immediately replaces.
                    heap.alloc_hash_table(LispHashTable::new_unpopulated_with_options(
                        load_hash_table_test(&ht.test),
                        ht.size,
                        ht.weakness.as_ref().map(load_hash_table_weakness),
                    ))
                })
            },
            DumpHeapObject::Obarray { buckets, .. } => Value::obarray(buckets.len()),
            // Self-contained: no Lisp children, so the one allocation is the
            // whole restore.
            DumpHeapObject::BoolVector { nbits, words } => {
                let nbits = usize::try_from(*nbits).map_err(|_| {
                    DumpError::ImageFormatError("bool-vector bit count overflows usize".into())
                })?;
                if words.len() != BoolVectorObj::words_for(nbits) {
                    return Err(DumpError::ImageFormatError(format!(
                        "bool-vector of {nbits} bits carries {} storage words",
                        words.len()
                    )));
                }
                // A mapped span is what every baked reference to this vector
                // points at, so the object must be built there, never in the
                // arena (that would split its identity in two).
                if let Some(ptr) =
                    self.mapped_typed_object_for_object::<BoolVectorObj>(id, "bool-vector")?
                {
                    unsafe {
                        // SAFETY: `ptr` is the validated, aligned, exclusively
                        // owned BoolVectorObj span of this pre-publish image
                        // object; nothing has read it yet.
                        std::ptr::write(ptr, BoolVectorObj::new(nbits, words.clone()));
                        Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                    }
                } else {
                    Value::make_bool_vector(nbits, words.clone())
                }
            }
            DumpHeapObject::Str {
                data,
                size,
                size_byte,
                ..
            } => {
                if let Some(ptr) = self.mapped_string_obj_for_object(id)? {
                    unsafe {
                        debug_assert!(matches!((*ptr).header.kind, HeapObjectKind::String));
                        debug_assert_eq!((*ptr).data.schars(), *size);
                        debug_assert_eq!((*ptr).data.size_byte(), *size_byte);
                    }
                    // SAFETY: `ptr` is the live mapped `StringObj` resolved above.
                    unsafe { self.install_mapped_string_sidecars(ptr, data)? };
                    unsafe { Value::from_string_ptr(ptr) }
                } else {
                    let string = self.load_dump_string(data, *size, *size_byte)?;
                    Value::heap_string(string)
                }
            }
            DumpHeapObject::Float(value) => Value::make_float(*value),
            DumpHeapObject::Lambda(slots) => {
                let slot_count = self.mapped_slot_count_or(id, slots.len())?;
                let len = slot_count.max(CLOSURE_MIN_SLOTS);
                if let Some(ptr) = self.mapped_typed_object_for_object::<LambdaObj>(id, "lambda")? {
                    let data = self
                        .mapped_slots_for_object_without_copy(id, slot_count)?
                        .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; len]));
                    unsafe {
                        std::ptr::write(
                            ptr,
                            LambdaObj {
                                header: VecLikeHeader::new(VecLikeType::Lambda),
                                data,
                                parsed_params: std::sync::OnceLock::new(),
                            },
                        );
                        Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                    }
                } else {
                    // SAFETY: pure arena allocation (`alloc_lambda`) during
                    // pdump load; never collects, sweeps, re-enters
                    // `with_tagged_heap`, or mints capability tokens.
                    unsafe { with_tagged_heap(|heap| heap.alloc_lambda(vec![Value::NIL; len])) }
                }
            }
            DumpHeapObject::Macro(slots) => {
                let slot_count = self.mapped_slot_count_or(id, slots.len())?;
                let len = slot_count.max(CLOSURE_MIN_SLOTS);
                if let Some(ptr) = self.mapped_typed_object_for_object::<MacroObj>(id, "macro")? {
                    let data = self
                        .mapped_slots_for_object_without_copy(id, slot_count)?
                        .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; len]));
                    unsafe {
                        std::ptr::write(
                            ptr,
                            MacroObj {
                                header: VecLikeHeader::new(VecLikeType::Macro),
                                data,
                                parsed_params: std::sync::OnceLock::new(),
                            },
                        );
                        Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                    }
                } else {
                    // SAFETY: pure arena allocation (`alloc_macro`) during
                    // pdump load; never collects, sweeps, re-enters
                    // `with_tagged_heap`, or mints capability tokens.
                    unsafe { with_tagged_heap(|heap| heap.alloc_macro(vec![Value::NIL; len])) }
                }
            }
            DumpHeapObject::ByteCode(_) => {
                let function = unsafe {
                    /* SAFETY: ops_sealed may be true only for seal_ops-normalized ops and stack_verified only after verify_stack_effects proved the ops against max_stack and the entry depth */
                    ByteCodeFunction::from_parts(
                        crate::emacs_core::bytecode::fresh_bytecode_source_id(),
                        Vec::new(),
                        false,
                        false,
                        Vec::new().into(),
                        StackDepth::ZERO,
                        LambdaParams::simple(Vec::new()).into(),
                        Value::NIL,
                        false,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        4,
                        Vec::new(),
                    )
                };
                // Install into the image-reserved ByteCodeObj when the dump
                // mapped one (same space-then-populate deal markers use);
                // populate overwrites the fields in place either way.
                if let Some(ptr) =
                    self.mapped_typed_object_for_object::<ByteCodeObj>(id, "bytecode")?
                {
                    unsafe {
                        std::ptr::write(
                            ptr,
                            ByteCodeObj {
                                header: VecLikeHeader::new(VecLikeType::ByteCode),
                                data: function,
                                slot_objects: ByteCodeSlotObjects::EMPTY,
                            },
                        );
                        Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                    }
                } else {
                    Value::make_bytecode(function)
                }
            }
            DumpHeapObject::Record(items) => {
                let len = self.mapped_slot_count_or(id, items.len())?;
                if let Some(ptr) = self.mapped_typed_object_for_object::<RecordObj>(id, "record")? {
                    let data = self
                        .mapped_slots_for_object_without_copy(id, len)?
                        .unwrap_or_else(|| LispValueVec::owned(vec![Value::NIL; len]));
                    unsafe {
                        std::ptr::write(
                            ptr,
                            RecordObj {
                                header: VecLikeHeader::new(VecLikeType::Record),
                                data,
                            },
                        );
                        Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                    }
                } else {
                    Value::make_record(vec![Value::NIL; len])
                }
            }
            DumpHeapObject::TsCompiledQuery { .. } => {
                // GNU `dump_treesit_compiled_query` (`src/pdumper.c:2244-2254`):
                // restored with cleared compiled handle (`id = 0`) and populated
                // with `(language, source)` in pass 2.
                neovm_text::emacs_core::treesit::make_query_value(0, Value::NIL, Value::NIL)
            }
            DumpHeapObject::FontSpec(_) => Value::make_empty_font_spec(),
            DumpHeapObject::FontEntity {
                file,
                postscript_name,
                ..
            } => {
                let internal = neovm_value::tagged::header::FontEntityInternal::new(
                    None,
                    file.as_ref().map(load_lisp_string),
                    postscript_name.as_ref().map(load_lisp_string),
                );
                Value::make_font_entity(neovm_value::tagged::header::FontEntityData::new(
                    [Value::NIL; neovm_value::display_vocab::FontEntitySlot::COUNT],
                    internal,
                ))
            }
            DumpHeapObject::Marker(marker) => {
                let data = neovm_value::heap_types::LispMarker::new(
                    match marker.buffer {
                        Some(id) => neovm_value::heap_types::MarkerBuffer::attached(BufferId(id.0)),
                        None => neovm_value::heap_types::MarkerBuffer::DETACHED,
                    },
                    neovm_edit::buffer::CharPos0::new(marker.charpos),
                    neovm_edit::buffer::EmacsBytePos::new(marker.bytepos),
                    marker.insertion_type,
                    marker.last_position_valid,
                );
                let value = if let Some(ptr) =
                    self.mapped_typed_object_for_object::<MarkerObj>(id, "marker")?
                {
                    unsafe {
                        std::ptr::write(
                            ptr,
                            MarkerObj {
                                header: VecLikeHeader::new(VecLikeType::Marker),
                                data,
                            },
                        );
                        Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>())
                    }
                } else {
                    Value::make_marker(data)
                };
                // Index by the dump-local id so per-buffer chain
                // reconstruction, state-marker resolution and mark-marker
                // resolution all land on this one MarkerObj; marker identity
                // in the loaded runtime is the pointer.
                if let Some(id) = marker.marker_id
                    && let Some(ptr) = value.as_veclike_ptr()
                {
                    self.state
                        .markers_by_id
                        .insert(id, ptr as *mut neovm_value::tagged::header::MarkerObj);
                }
                value
            }
            DumpHeapObject::Overlay(overlay) => {
                // The image preserves the overlay's creation-order precedence
                // identity; only the object's address is relocated.
                let serial = neovm_value::heap_types::OverlaySerial::from_u64(overlay.serial)
                    .ok_or_else(|| {
                        DumpError::ImageFormatError("overlay serial must be non-zero".to_string())
                    })?;
                // A mapped object is written in place instead of allocated by
                // `alloc_overlay`, so resume the World counter explicitly.
                // SAFETY: updates the heap's overlay serial high-water mark
                // only; never collects, re-enters `with_tagged_heap`, mints
                // capability tokens, or mutates Lisp payloads.
                unsafe { with_tagged_heap(|heap| heap.observe_overlay_serial(serial)) };
                let data = neovm_value::heap_types::OverlayData::new(
                    serial,
                    Value::NIL,
                    overlay.buffer.map(|id| BufferId(id.0)),
                    overlay.start,
                    overlay.end,
                    overlay.front_advance,
                    overlay.rear_advance,
                );
                if let Some(ptr) =
                    self.mapped_typed_object_for_object::<OverlayObj>(id, "overlay")?
                {
                    unsafe {
                        let value = Value::from_veclike_ptr(ptr.cast::<VecLikeHeader>());
                        // Initialize before the decoder publishes this fresh
                        // live object to its exclusively owned restoring heap.
                        std::ptr::write(
                            ptr,
                            OverlayObj {
                                header: VecLikeHeader::new(VecLikeType::Overlay),
                                data,
                            },
                        );
                        value
                    }
                } else {
                    Value::make_overlay(neovm_value::heap_types::OverlayDataInit {
                        serial: neovm_value::heap_types::OverlaySerialSource::Preserved(serial),
                        plist: data.plist,
                        buffer: data.buffer,
                        start: data.start,
                        end: data.end,
                        front_advance: data.front_advance,
                        rear_advance: data.rear_advance,
                    })
                }
            }
            DumpHeapObject::Buffer(id) => self.load_cached_buffer(id.0),
            DumpHeapObject::Window(id) => self.load_cached_window(*id),
            DumpHeapObject::Frame(id) => self.load_cached_frame(*id),
            DumpHeapObject::Timer(id) => self.load_cached_timer(*id),
            DumpHeapObject::Subr { name, .. } => {
                let name_id = load_name_id(name);
                if let Some(sym_id) = intern::canonical_symbol_for_name(name_id) {
                    <Value as SubrValueExt>::subr_from_sym_id(sym_id)
                } else {
                    let n = intern::resolve_name(name_id);
                    <Value as SubrValueExt>::subr_from_sym_id(intern::intern(n))
                }
            }
            DumpHeapObject::Free => Value::NIL,
        };
        self.state.set_cached_value(id.index as usize, value);
        Ok(value)
    }

    /// The extras span of a self-contained bytecode object (the veclike
    /// span's tail past `ByteCodeObj`), or `None`.
    #[doc(hidden)]
    pub(crate) fn bytecode_extras_span(
        &self,
        id: TaggedHeapRef,
    ) -> Option<super::types::DumpByteSpan> {
        let span = self.state.spans.vectorlike(id.index as usize)?;
        let obj_len = std::mem::size_of::<ByteCodeObj>() as u64;
        if span.len <= obj_len {
            return None;
        }
        let mapped_heap = self.state.mapped_heap?;
        if mapped_heap.veclike_type(span).ok()? != VecLikeType::ByteCode {
            return None;
        }
        Some(super::types::DumpByteSpan {
            offset: span.offset + obj_len,
            len: span.len - obj_len,
        })
    }

    /// Rebuild a ByteCodeFunction from the image extras region (see
    /// `tagged::pdump_image::BytecodeExtras`) — the self-contained replacement for
    /// the object-extra descriptor. Runs after the value-fixup pass, so the
    /// metadata and extra-slot words read as final tagged values.
    ///
    /// Crate-private: like `populate_tagged_object`, this invokes unsafe
    /// pre-publish placeholder installers and must not be exposed to external
    /// callers after publication.
    pub(crate) fn populate_bytecode_from_extras(
        &mut self,
        id: TaggedHeapRef,
        value: Value,
    ) -> Result<bool, DumpError> {
        let Some(obj_span) = self.state.spans.vectorlike(id.index as usize) else {
            return Ok(false);
        };
        self.populate_bytecode_from_extras_with_span(id, value, obj_span)
    }

    pub(crate) fn populate_bytecode_from_extras_with_span(
        &mut self,
        id: TaggedHeapRef,
        value: Value,
        obj_span: DumpVecLikeSpan,
    ) -> Result<bool, DumpError> {
        // (The lazy materializer `materialize_bytecode_from_extras_at` below
        // is the loader-state-free twin of this pass; keep their decode
        // logic in lockstep.)
        use crate::emacs_core::pdump::mapped_heap::unnamed_params;
        use neovm_value::tagged::pdump_image::{
            BC_FLAG_HAS_DOCSTRING, BC_FLAG_HAS_GNU, BC_FLAG_HAS_REST, BytecodeExtras,
        };
        let obj_len = std::mem::size_of::<ByteCodeObj>() as u64;
        if obj_span.len <= obj_len {
            return Ok(false);
        }
        let Some(mapped_heap) = self.state.mapped_heap else {
            return Ok(false);
        };
        if mapped_heap.veclike_type(obj_span).ok() != Some(VecLikeType::ByteCode) {
            return Ok(false);
        }
        let extras_span = super::types::DumpByteSpan {
            offset: obj_span.offset + obj_len,
            len: obj_span.len - obj_len,
        };

        // (a0) v15: the stub was BAKED at dump time and the loader wrote
        // nothing into the struct region, so this is the release-mode
        // integrity gate the old full-struct ptr::write used to provide for
        // free. Compare the mapped bytes against the canonical template —
        // byte-wise, never through typed bool/Vec reads on possibly-corrupt
        // bytes — with the per-object closure_slot_count word checked
        // against the loader-derived extras length. Costs no extra page
        // faults: the header page was read by the placeholder pass and the
        // trailing bytes by the extras validation below.
        {
            use crate::emacs_core::bytecode::chunk::ByteCodeFunction;
            static STUB_TEMPLATE_ZERO: std::sync::OnceLock<Box<[u8]>> = std::sync::OnceLock::new();
            let template = STUB_TEMPLATE_ZERO
                .get_or_init(|| crate::emacs_core::pdump::mapped_heap::baked_stub_template(0));
            let expected_ptr = mapped_heap.typed_object_mut::<ByteCodeObj>(obj_span, "bytecode")?;
            if value.veclike_type() != Some(VecLikeType::ByteCode)
                || value.as_veclike_ptr() != Some(expected_ptr.cast::<VecLikeHeader>())
            {
                return Err(DumpError::ImageFormatError(format!(
                    "bytecode finalize value does not match object {}'s mapped bytecode span",
                    id.index
                )));
            }
            let obj_ptr = expected_ptr.cast::<u8>();
            // SAFETY: `mapped_heap.typed_object_mut::<ByteCodeObj>` proved
            // `expected_ptr` covers a full `ByteCodeObj` inside `mapped_heap`,
            // so `data_ptr..data_ptr + template.len()` (`size_of::<ByteCodeFunction>()`)
            // lies within the validated mapped span.
            let data_ptr = unsafe {
                obj_ptr.add(std::mem::offset_of!(
                    neovm_value::tagged::header::ByteCodeObj,
                    data
                ))
            };
            let baked = unsafe { std::slice::from_raw_parts(data_ptr, template.len()) };
            let cnt = std::mem::offset_of!(ByteCodeFunction, closure_slot_count);
            let baked_count = usize::from_ne_bytes(
                baked[cnt..cnt + std::mem::size_of::<usize>()]
                    .try_into()
                    .expect("closure_slot_count word"),
            );
            if baked[..cnt] != template[..cnt]
                || baked[cnt + std::mem::size_of::<usize>()..]
                    != template[cnt + std::mem::size_of::<usize>()..]
                || baked_count != extras_span.len as usize
            {
                return Err(DumpError::ImageFormatError(format!(
                    "baked bytecode stub bytes are corrupt (object {}: extras len {} vs baked \
                     count {})",
                    id.index, extras_span.len, baked_count
                )));
            }
        }

        let extras = mapped_heap.bytes_unterminated(extras_span)?;
        let bytes = unsafe { std::slice::from_raw_parts(extras.ptr, extras.len) };
        let header_len = std::mem::size_of::<BytecodeExtras>();
        if bytes.len() < header_len {
            return Err(DumpError::ImageFormatError(
                "bytecode extras region shorter than its header".into(),
            ));
        }
        let header: BytecodeExtras = bytemuck::pod_read_unaligned(&bytes[..header_len]);
        StackDepth::try_from(header.max_stack).map_err(DumpError::BytecodeStackDepth)?;
        unnamed_params(&header)?;
        let flags = header.flags;

        // v14 STUB-FINALIZE: the placeholder already wrote the lazy stub;
        // this pass (a) BOUNDS-VALIDATES the whole region so first-call
        // materialization is infallible by construction, (b) rewrites the
        // packed param-id words in place on NON-IDENTITY loads (they are
        // 4-byte LE words no value fixup can patch; the mapping is
        // MAP_PRIVATE, so the rewrite is process-local), and (c) honors the
        // eager-GNU toggle by materializing immediately, preserving that
        // mode's load-time decode+validate timing.
        let n_ids = usize::try_from(header.n_required)
            .ok()
            .zip(usize::try_from(header.n_optional).ok())
            .and_then(|(required, optional)| required.checked_add(optional))
            .ok_or(DumpError::BytecodeParameterShape)?;
        let ids_end = n_ids
            .checked_mul(4)
            .and_then(|len| header_len.checked_add(len))
            .ok_or(DumpError::BytecodeParameterShape)?;
        if bytes.len() < ids_end {
            return Err(DumpError::ImageFormatError(
                "bytecode extras param ids exceed the region".into(),
            ));
        }
        let extra_start = ids_end
            .checked_add(7)
            .ok_or(DumpError::BytecodeParameterShape)?
            & !7;
        let extra_end = (header.n_extra_slots as usize)
            .checked_mul(8)
            .and_then(|len| extra_start.checked_add(len))
            .ok_or(DumpError::BytecodeParameterShape)?;
        if bytes.len() < extra_end {
            return Err(DumpError::ImageFormatError(
                "bytecode extras slot words exceed the region".into(),
            ));
        }
        if flags & BC_FLAG_HAS_DOCSTRING != 0 {
            let doc_len = if header.docstring_size_byte >= 0 {
                header.docstring_size_byte as usize
            } else {
                header.docstring_size as usize
            };
            if extra_end
                .checked_add(doc_len)
                .is_none_or(|end| bytes.len() < end)
            {
                return Err(DumpError::ImageFormatError(
                    "bytecode extras docstring exceeds the region".into(),
                ));
            }
        }
        if flags & BC_FLAG_HAS_GNU != 0 {
            let gnu_offset = i64::try_from(obj_span.offset)
                .ok()
                .and_then(|base| base.checked_add(header.gnu_rel))
                .and_then(|off| u64::try_from(off).ok())
                .ok_or_else(|| {
                    DumpError::ImageFormatError(
                        "bytecode GNU region offset overflows or underflows the heap image".into(),
                    )
                })?;
            // Structural presence check; decode-level validation happens at
            // materialization (or right below under the eager toggle).
            mapped_heap.bytes(&super::types::DumpByteData::Mapped(
                super::types::DumpByteSpan {
                    offset: gnu_offset,
                    len: header.gnu_len,
                },
            ))?;
        }
        if header.const_count > 0 {
            let const_offset = i64::try_from(obj_span.offset)
                .ok()
                .and_then(|base| base.checked_add(header.const_rel))
                .and_then(|off| u64::try_from(off).ok())
                .ok_or_else(|| {
                    DumpError::ImageFormatError(
                        "bytecode constants offset overflows or underflows the heap image".into(),
                    )
                })?;
            mapped_heap.slots_mut(
                super::types::DumpSlotSpan {
                    offset: const_offset,
                    len: u64::from(header.const_count),
                },
                header.const_count as usize,
            )?;
        }

        // (b) Non-identity loads: remap the packed param ids in place.
        if !PDUMP_LOAD_SYM_IDENTITY.with(|flag| flag.get()) {
            let ids_ptr = unsafe { extras.ptr.add(header_len) } as *mut u8;
            PDUMP_LOAD_SYM_REMAP.with(|slot| {
                let slot = slot.borrow();
                let remap = slot.as_deref().ok_or_else(|| {
                    DumpError::ImageFormatError(
                        "bytecode finalize ran before the dump symbol table was restored".into(),
                    )
                })?;
                let remap_one = |raw: u32| -> Result<u32, DumpError> {
                    remap
                        .get(raw as usize)
                        .map(|sym| sym.to_raw())
                        .ok_or_else(|| {
                            DumpError::ImageFormatError(format!(
                                "bytecode param symbol {raw} is outside the remap of {} slots",
                                remap.len()
                            ))
                        })
                };
                for i in 0..n_ids {
                    let word_ptr = unsafe { ids_ptr.add(i * 4) };
                    let raw = u32::from_le_bytes(unsafe {
                        std::ptr::read_unaligned(word_ptr.cast::<[u8; 4]>())
                    });
                    let mapped = remap_one(raw)?;
                    unsafe {
                        std::ptr::write_unaligned(word_ptr.cast::<[u8; 4]>(), mapped.to_le_bytes())
                    };
                }
                if flags & BC_FLAG_HAS_REST != 0 {
                    let rest_off = std::mem::offset_of!(BytecodeExtras, rest_sym);
                    let rest_ptr = unsafe { (extras.ptr as *mut u8).add(rest_off) };
                    let raw = u32::from_le_bytes(unsafe {
                        std::ptr::read_unaligned(rest_ptr.cast::<[u8; 4]>())
                    });
                    let mapped = remap_one(raw)?;
                    unsafe {
                        std::ptr::write_unaligned(rest_ptr.cast::<[u8; 4]>(), mapped.to_le_bytes())
                    };
                }
                Ok::<(), DumpError>(())
            })?;
        }

        // (c) Eager-GNU mode: materialize now, exactly as the old load did.
        if crate::emacs_core::bytecode::chunk::eager_gnu_bytecode() {
            // SAFETY: `value` was just verified above to match `id`'s validated
            // mapped `ByteCodeObj` span and extras region.
            let function = unsafe { materialize_bytecode_from_extras_at(value) };
            // SAFETY: `value` is a pre-publish pdump restore placeholder.
            unsafe { Self::install_restored_bytecode_data(value, function)? };
        }
        Ok(true)
    }

    /// Populate `id`'s pre-publish pdump restore placeholder once. Only valid
    /// during load before placeholders are published to Lisp or GC.
    pub(crate) fn populate_tagged_object(&mut self, id: TaggedHeapRef) -> Result<(), DumpError> {
        let index = id.index as usize;
        if self.state.is_populated(index) {
            return Ok(());
        }

        let value = self.allocate_tagged_placeholder(id)?;
        self.state.mark_populated(index);
        if self.state.objects.get(index).is_none()
            && self.populate_bytecode_from_extras(id, value)?
        {
            return Ok(());
        }
        let object = self.state.objects.take_or_free(index);
        if self.populate_from_mapped_heap_without_descriptor_clone(id, value, &object)? {
            return Ok(());
        }

        match object {
            DumpHeapObject::Cons { car, cdr } => {
                if !self.mapped_cons_has_raw_words(id, &car, &cdr) {
                    value.set_car(self.load_value(&car));
                    value.set_cdr(self.load_value(&cdr));
                }
            }
            DumpHeapObject::Vector(items) => {
                let len = self.mapped_slot_count_or(id, items.len())?;
                if let Some(storage) = self.mapped_slots_for_object_without_copy(id, len)? {
                    // SAFETY: `value` is a pre-publish pdump restore placeholder.
                    let _ = unsafe { Self::install_mapped_vector_slots(value, storage) };
                } else {
                    let slots: Vec<_> = items.iter().map(|item| self.load_value(item)).collect();
                    if let Some(storage) = self.mapped_slots_for_object(id, &slots)? {
                        // SAFETY: `value` is a pre-publish pdump restore placeholder.
                        let _ = unsafe { Self::install_mapped_vector_slots(value, storage) };
                    } else {
                        let _ = value.replace_vector_data(slots);
                    }
                }
            }
            DumpHeapObject::CharTable {
                defalt,
                parent,
                purpose,
                ascii,
                contents,
                extras,
            } => {
                if contents.len() != 64 {
                    return Err(DumpError::ImageFormatError(format!(
                        "char-table dump has {} content slots, expected 64",
                        contents.len()
                    )));
                }
                let mut slots = Vec::with_capacity(4 + contents.len() + extras.len());
                slots.push(self.load_value(&defalt));
                slots.push(self.load_value(&parent));
                slots.push(self.load_value(&purpose));
                slots.push(self.load_value(&ascii));
                slots.extend(contents.iter().map(|slot| self.load_value(slot)));
                slots.extend(extras.iter().map(|slot| self.load_value(slot)));
                // Image restoration copies physical slots; the stored purpose is retained,
                // and later Lisp accesses apply their Context policy.
                let restored = make_char_table_from_external_slots(&slots)
                    .map_err(DumpError::ImageFormatError)?;
                value.with_char_table_mut(|table| {
                    let restored_obj = restored
                        .as_char_table_obj()
                        .expect("make-char-table returned char-table");
                    table.set_default(restored_obj.defalt());
                    table.set_parent(restored_obj.parent());
                    table.set_purpose(restored_obj.purpose());
                    table.set_ascii(restored_obj.ascii());
                    table.copy_contents(&restored_obj.contents_values());
                    table.copy_extras(restored_obj.extras.as_slice());
                });
            }
            DumpHeapObject::SubCharTable {
                depth,
                min_char,
                contents,
            } => {
                let mut slots = Vec::with_capacity(2 + contents.len());
                slots.push(Value::fixnum(depth));
                slots.push(Value::fixnum(min_char));
                slots.extend(contents.iter().map(|slot| self.load_value(slot)));
                let restored = make_sub_char_table_from_external_slots(&slots)
                    .map_err(|error| DumpError::ImageFormatError(error.to_string()))?;
                value.with_sub_char_table_mut(|table| {
                    let restored_obj = restored
                        .as_sub_char_table_obj()
                        .expect("make-sub-char-table returned sub-char-table");
                    // The placeholder already has the dump's depth,
                    // min_char and slot count. Restore only its value slots.
                    table.copy_contents(restored_obj.contents.as_slice());
                });
            }
            DumpHeapObject::HashTable(ht) => {
                let DumpLispHashTable {
                    test,
                    test_name,
                    size,
                    weakness,
                    rehash_size: _,
                    rehash_threshold: _,
                    ordered_entries,
                } = ht;
                let entries: Vec<_> = ordered_entries
                    .into_iter()
                    .map(|(k, v)| (self.load_value_owned(k), self.load_value_owned(v)))
                    .collect();
                let weak = weakness.is_some();
                let _ = value.with_hash_table_mut(|table| {
                    table.test = load_hash_table_test(&test);
                    table.set_test_name(test_name.map(|s| load_sym_id(&s)));
                    table.size = size;
                    table.weakness = weakness.as_ref().map(load_hash_table_weakness);
                    // GNU pdumper's hash_rehash_needed, lazily: park the
                    // decoded entries; the first accessor hydrates. Most
                    // loaded tables are never touched at startup. The weak
                    // sweep enumerates and removes entries through the
                    // hydrated index, so a weak table is hydrated when this
                    // pass ends (`hydrate_parked_weak_tables`).
                    table.set_pending_dump_entries(entries);
                });
                if weak {
                    self.state.weak_tables.push(value);
                }
            }
            DumpHeapObject::Obarray { buckets, count } => {
                let buckets: Vec<_> = buckets
                    .into_iter()
                    .map(|bucket| self.load_value_owned(bucket))
                    .collect();
                let _ =
                    crate::emacs_core::builtins::symbols::replace_obarray_buckets(value, buckets);
                let _ = value.with_obarray_mut(|obj| obj.count = count);
            }
            // Complete at allocation (`allocate_tagged_placeholder`).
            DumpHeapObject::BoolVector { .. } => {}
            DumpHeapObject::Str { text_props, .. } => {
                if !text_props.is_empty() {
                    for run in &text_props {
                        self.populate_value_graph(&run.plist)?;
                    }
                    let runs = text_props
                        .iter()
                        .map(|run| StringTextPropertyRun {
                            start: run.start,
                            end: run.end,
                            plist: self.load_value(&run.plist),
                        })
                        .collect();
                    set_string_text_properties_for_value(value, runs);
                }
            }
            DumpHeapObject::Float(_) => {}
            DumpHeapObject::Lambda(slots) | DumpHeapObject::Macro(slots) => {
                let len = self.mapped_slot_count_or(id, slots.len())?;
                if let Some(storage) = self.mapped_slots_for_object_without_copy(id, len)? {
                    // SAFETY: `value` is a pre-publish pdump restore placeholder.
                    let _ = unsafe { Self::install_mapped_closure_slots(value, storage) };
                } else {
                    let slots: Vec<_> = slots.iter().map(|slot| self.load_value(slot)).collect();
                    if let Some(storage) = self.mapped_slots_for_object(id, &slots)? {
                        // SAFETY: `value` is a pre-publish pdump restore placeholder.
                        let _ = unsafe { Self::install_mapped_closure_slots(value, storage) };
                    } else {
                        let _ = value.replace_closure_slots(slots);
                    }
                }
            }
            DumpHeapObject::ByteCode(mut bc) => {
                // Alias the constants pool directly in the mapped image when
                // the dump reserved a slot span (same phase contract as
                // vector/record slots: fixups patch the image in place).
                let len = self.mapped_slot_count_or(id, bc.constants.len())?;
                let mapped = self.mapped_slots_for_object_without_copy(id, len)?;
                let code_object = bc.code_object.take();
                let constants_object = bc.constants_object.take();
                let doc_string_object = bc.doc_string_object.take();
                let data = load_bytecode_owned(self, bc, mapped)?;
                // SAFETY: `value` is a pre-publish pdump restore placeholder.
                unsafe { Self::install_restored_bytecode_data(value, data)? };
                for (slot, object) in [
                    (ByteCodeSlotObject::Code, code_object),
                    (ByteCodeSlotObject::Constants, constants_object),
                    (ByteCodeSlotObject::DocString, doc_string_object),
                ] {
                    if let Some(object) = object {
                        let object = self.load_value(&object);
                        // SAFETY: `value` is a pre-publish pdump restore placeholder.
                        if !unsafe {
                            Self::install_restored_bytecode_slot_object(value, slot, object)
                        } {
                            return Err(DumpError::ImageFormatError(
                                "pdump bytecode slot object resolved to a non-bytecode object"
                                    .into(),
                            ));
                        }
                    }
                }
            }
            DumpHeapObject::Record(items) => {
                let len = self.mapped_slot_count_or(id, items.len())?;
                if let Some(storage) = self.mapped_slots_for_object_without_copy(id, len)? {
                    // SAFETY: `value` is a pre-publish pdump restore placeholder.
                    let _ = unsafe { Self::install_mapped_record_slots(value, storage) };
                } else {
                    let slots: Vec<_> = items.iter().map(|item| self.load_value(item)).collect();
                    if let Some(storage) = self.mapped_slots_for_object(id, &slots)? {
                        // SAFETY: `value` is a pre-publish pdump restore placeholder.
                        let _ = unsafe { Self::install_mapped_record_slots(value, storage) };
                    } else {
                        let _ = value.replace_record_data(slots);
                    }
                }
            }
            DumpHeapObject::TsCompiledQuery { language, source } => {
                let lang = self.load_value(&language);
                let src = self.load_value(&source);
                let _ = neovm_text::emacs_core::treesit::set_query_language_and_source(
                    value, lang, src,
                );
            }
            DumpHeapObject::FontSpec(slots) => {
                debug_assert_eq!(
                    slots.len(),
                    neovm_value::display_vocab::FontSpecSlot::COUNT,
                    "validated font-spec dump must have exact slot count"
                );
                for (index, dump_slot) in slots
                    .iter()
                    .take(neovm_value::display_vocab::FontSpecSlot::COUNT)
                    .enumerate()
                {
                    let loaded = self.load_value(dump_slot);
                    let _ = value.set_font_spec_slot_index(index, loaded);
                }
            }
            DumpHeapObject::FontEntity { slots, .. } => {
                debug_assert_eq!(
                    slots.len(),
                    neovm_value::display_vocab::FontEntitySlot::COUNT,
                    "validated font-entity dump must have exact slot count"
                );
                for (index, dump_slot) in slots
                    .iter()
                    .take(neovm_value::display_vocab::FontEntitySlot::COUNT)
                    .enumerate()
                {
                    let loaded = self.load_value(dump_slot);
                    let _ = value.set_font_entity_slot_index(index, loaded);
                }
            }
            DumpHeapObject::Marker(marker) => {
                let _ = value.with_marker_data_mut(|data| {
                    match marker.buffer {
                        Some(id) => data.attach_to(BufferId(id.0)),
                        None => data.detach(),
                    }
                    data.charpos = neovm_edit::buffer::CharPos0::new(marker.charpos);
                    data.bytepos = neovm_edit::buffer::EmacsBytePos::new(marker.bytepos);
                    data.set_insertion_type(marker.insertion_type);
                    data.set_last_position_valid(marker.last_position_valid);
                });
            }
            DumpHeapObject::Overlay(overlay) => {
                let _ = value.with_overlay_data_mut(|data| {
                    data.plist = self.load_value(&overlay.plist);
                    data.buffer = overlay.buffer.map(|id| BufferId(id.0));
                    data.start = overlay.start;
                    data.end = overlay.end;
                    data.front_advance = overlay.front_advance;
                    data.rear_advance = overlay.rear_advance;
                });
            }
            DumpHeapObject::Buffer(_)
            | DumpHeapObject::Window(_)
            | DumpHeapObject::Frame(_)
            | DumpHeapObject::Timer(_)
            | DumpHeapObject::Subr { .. }
            | DumpHeapObject::Free => {}
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn populate_value_graph(&mut self, root: &DumpValue) -> Result<(), DumpError> {
        let mut stack = vec![root.clone()];
        let mut seen = FxHashSet::default();
        while let Some(value) = stack.pop() {
            let Some(id) = dump_value_heap_ref(&value) else {
                continue;
            };
            if !seen.insert(id.index) {
                continue;
            }
            self.populate_tagged_object(id)?;
            match self
                .state
                .objects
                .get(id.index as usize)
                .cloned()
                .unwrap_or(DumpHeapObject::Free)
            {
                DumpHeapObject::Cons { car, cdr } => {
                    stack.push(car);
                    stack.push(cdr);
                }
                DumpHeapObject::Vector(items)
                | DumpHeapObject::SubCharTable {
                    contents: items, ..
                }
                | DumpHeapObject::Lambda(items)
                | DumpHeapObject::Macro(items)
                | DumpHeapObject::Record(items) => {
                    stack.extend(items);
                }
                DumpHeapObject::CharTable {
                    defalt,
                    parent,
                    purpose,
                    ascii,
                    contents,
                    extras,
                } => {
                    stack.push(defalt);
                    stack.push(parent);
                    stack.push(purpose);
                    stack.push(ascii);
                    stack.extend(contents);
                    stack.extend(extras);
                }
                DumpHeapObject::HashTable(ht) => {
                    for (key, value) in ht.ordered_entries {
                        stack.push(key);
                        stack.push(value);
                    }
                }
                DumpHeapObject::Obarray { buckets, .. } => {
                    stack.extend(buckets);
                }
                DumpHeapObject::TsCompiledQuery { language, source } => {
                    stack.push(language);
                    stack.push(source);
                }
                DumpHeapObject::FontSpec(slots) => {
                    for slot in slots {
                        stack.push(slot);
                    }
                }
                DumpHeapObject::FontEntity { slots, .. } => {
                    for slot in slots {
                        stack.push(slot);
                    }
                }
                // No Lisp children.
                DumpHeapObject::BoolVector { .. } => {}
                DumpHeapObject::Str { text_props, .. } => {
                    for run in text_props {
                        stack.push(run.plist);
                    }
                }
                DumpHeapObject::ByteCode(bc) => {
                    stack.extend(bc.constants);
                    if let Some(arglist) = bc.arglist {
                        stack.push(arglist);
                    }
                    if let Some(env) = bc.env {
                        stack.push(env);
                    }
                    if let Some(doc_form) = bc.doc_form {
                        stack.push(doc_form);
                    }
                    if let Some(interactive) = bc.interactive {
                        stack.push(interactive);
                    }
                    stack.extend(bc.extra_slots);
                    stack.extend(bc.code_object);
                    stack.extend(bc.constants_object);
                }
                DumpHeapObject::Overlay(overlay) => {
                    stack.push(overlay.plist);
                }
                DumpHeapObject::Float(_)
                | DumpHeapObject::Marker(_)
                | DumpHeapObject::Buffer(_)
                | DumpHeapObject::Window(_)
                | DumpHeapObject::Frame(_)
                | DumpHeapObject::Timer(_)
                | DumpHeapObject::Subr { .. }
                | DumpHeapObject::Free => {}
            }
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn load_value(&mut self, v: &DumpValue) -> Value {
        match v {
            DumpValue::Nil => Value::NIL,
            DumpValue::True => Value::T,
            DumpValue::Int(n) => Value::fixnum(*n),
            DumpValue::Float(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Symbol(s) => Value::symbol(load_sym_id(s)),
            DumpValue::Str(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Cons(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Vector(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::CharTable(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::SubCharTable(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Record(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::TsCompiledQuery(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::FontSpec(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::FontEntity(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::HashTable(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Obarray(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::BoolVector(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Lambda(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Macro(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Subr(s) => {
                let name_id = load_name_id(s);
                // Convert NameId -> canonical SymId for the PVEC_SUBR-like
                // object constructor.
                if let Some(sym_id) = intern::canonical_symbol_for_name(name_id) {
                    <Value as SubrValueExt>::subr_from_sym_id(sym_id)
                } else {
                    // Fallback: intern the name to get a canonical SymId.
                    let name = intern::resolve_name(name_id);
                    <Value as SubrValueExt>::subr_from_sym_id(intern::intern(name))
                }
            }
            DumpValue::ByteCode(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Marker(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Overlay(id) => self.heap_ref_to_value(tagged_heap_ref(id)),
            DumpValue::Buffer(bid) => self.load_cached_buffer(bid.0),
            DumpValue::Window(w) => self.load_cached_window(*w),
            DumpValue::Frame(f) => self.load_cached_frame(*f),
            DumpValue::Timer(t) => self.load_cached_timer(*t),
            DumpValue::Bignum(text) => Value::make_integer_from_str_or_zero(text),
            DumpValue::Unbound => Value::UNBOUND,
        }
    }

    #[doc(hidden)]
    pub fn load_value_owned(&mut self, v: DumpValue) -> Value {
        match v {
            DumpValue::Nil => Value::NIL,
            DumpValue::True => Value::T,
            DumpValue::Int(n) => Value::fixnum(n),
            DumpValue::Float(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Symbol(s) => Value::symbol(load_sym_id(&s)),
            DumpValue::Str(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Cons(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Vector(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::CharTable(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::SubCharTable(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Record(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::TsCompiledQuery(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::FontSpec(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::FontEntity(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::HashTable(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Obarray(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::BoolVector(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Lambda(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Macro(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Subr(s) => {
                let name_id = load_name_id(&s);
                if let Some(sym_id) = intern::canonical_symbol_for_name(name_id) {
                    <Value as SubrValueExt>::subr_from_sym_id(sym_id)
                } else {
                    let name = intern::resolve_name(name_id);
                    <Value as SubrValueExt>::subr_from_sym_id(intern::intern(name))
                }
            }
            DumpValue::ByteCode(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Marker(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Overlay(id) => self.heap_ref_to_value(tagged_heap_ref(&id)),
            DumpValue::Buffer(bid) => self.load_cached_buffer(bid.0),
            DumpValue::Window(w) => self.load_cached_window(w),
            DumpValue::Frame(f) => self.load_cached_frame(f),
            DumpValue::Timer(t) => self.load_cached_timer(t),
            DumpValue::Bignum(text) => Value::make_integer_from_str_or_zero(&text),
            DumpValue::Unbound => Value::UNBOUND,
        }
    }

    #[doc(hidden)]
    pub fn load_opt_value(&mut self, v: &Option<DumpValue>) -> Option<Value> {
        v.as_ref().map(|value| self.load_value(value))
    }

    #[doc(hidden)]
    pub fn load_opt_value_owned(&mut self, v: Option<DumpValue>) -> Option<Value> {
        v.map(|value| self.load_value_owned(value))
    }
}

fn restored_file_object_descriptor_is_discardable(object: &DumpHeapObject) -> bool {
    match object {
        DumpHeapObject::Free => true,
        DumpHeapObject::Vector(slots)
        | DumpHeapObject::Lambda(slots)
        | DumpHeapObject::Macro(slots)
        | DumpHeapObject::Record(slots) => slots.is_empty(),
        DumpHeapObject::Str {
            data, text_props, ..
        } => {
            text_props.is_empty()
                && matches!(
                    data,
                    DumpByteData::Mapped(_) | DumpByteData::StaticRoData { .. }
                )
        }
        DumpHeapObject::Cons { .. }
        | DumpHeapObject::CharTable { .. }
        | DumpHeapObject::SubCharTable { .. }
        | DumpHeapObject::HashTable(_)
        | DumpHeapObject::Obarray { .. }
        | DumpHeapObject::BoolVector { .. }
        | DumpHeapObject::TsCompiledQuery { .. }
        | DumpHeapObject::FontSpec(_)
        | DumpHeapObject::FontEntity { .. }
        | DumpHeapObject::Float(_)
        | DumpHeapObject::ByteCode(_)
        | DumpHeapObject::Marker(_)
        | DumpHeapObject::Overlay(_)
        | DumpHeapObject::Buffer(_)
        | DumpHeapObject::Window(_)
        | DumpHeapObject::Frame(_)
        | DumpHeapObject::Timer(_)
        | DumpHeapObject::Subr { .. } => false,
    }
}

fn dump_value_heap_ref(value: &DumpValue) -> Option<TaggedHeapRef> {
    match value {
        DumpValue::Float(id)
        | DumpValue::Str(id)
        | DumpValue::Cons(id)
        | DumpValue::Vector(id)
        | DumpValue::CharTable(id)
        | DumpValue::SubCharTable(id)
        | DumpValue::Record(id)
        | DumpValue::TsCompiledQuery(id)
        | DumpValue::FontSpec(id)
        | DumpValue::FontEntity(id)
        | DumpValue::HashTable(id)
        | DumpValue::Obarray(id)
        | DumpValue::BoolVector(id)
        | DumpValue::Lambda(id)
        | DumpValue::Macro(id)
        | DumpValue::ByteCode(id)
        | DumpValue::Marker(id)
        | DumpValue::Overlay(id) => Some(tagged_heap_ref(id)),
        DumpValue::Nil
        | DumpValue::True
        | DumpValue::Int(_)
        | DumpValue::Symbol(_)
        | DumpValue::Subr(_)
        | DumpValue::Buffer(_)
        | DumpValue::Window(_)
        | DumpValue::Frame(_)
        | DumpValue::Timer(_)
        | DumpValue::Bignum(_)
        | DumpValue::Unbound => None,
    }
}

fn dump_heap_ref(id: TaggedHeapRef) -> DumpHeapRef {
    DumpHeapRef { index: id.index }
}

fn tagged_heap_ref(id: &DumpHeapRef) -> TaggedHeapRef {
    TaggedHeapRef { index: id.index }
}

// ===========================================================================
// Dump direction: Runtime → Dump
// ===========================================================================

// --- Primitives ---

pub(crate) fn dump_sym_id(id: SymId) -> DumpSymId {
    DumpSymId(id.to_raw())
}

pub(crate) fn dump_name_id(id: NameId) -> DumpNameId {
    DumpNameId(id.to_raw())
}

fn dump_lisp_string(string: &LispString) -> DumpLispString {
    DumpLispString {
        data: string.as_bytes().to_vec(),
        size: string.schars(),
        size_byte: string.size_byte(),
    }
}

/// Build the full ByteCodeFunction for a LAZY pdump stub, reading everything
/// from the mapped image via the object's own address — no loader state.
///
/// Preconditions (all established at load by the stub-finalize pass):
/// the object is a mapped `ByteCodeObj` whose data `is_pdump_stub()`;
/// `closure_slot_count` carries the extras length; the extras region is
/// bounds-validated; param-id words hold RUNTIME SymIds (identity loads by
/// construction, fallback loads rewrote them in place); relocations and
/// value fixups are long applied. Runs on the mutator thread only.
///
/// # Safety
/// `value` must satisfy the preconditions above.
pub(crate) unsafe fn materialize_bytecode_from_extras_at(value: Value) -> ByteCodeFunction {
    use crate::emacs_core::pdump::mapped_heap::unnamed_params;
    use neovm_value::tagged::pdump_image::{
        BC_FLAG_HAS_ARGLIST, BC_FLAG_HAS_DOC_FORM, BC_FLAG_HAS_DOCSTRING, BC_FLAG_HAS_ENV,
        BC_FLAG_HAS_GNU, BC_FLAG_HAS_INTERACTIVE, BC_FLAG_HAS_REST, BC_FLAG_LEXICAL,
        BC_FLAG_OPS_SEALED, BytecodeExtras,
    };
    let ptr = value
        .as_veclike_ptr()
        .expect("stub materialization requires a bytecode object")
        as *const neovm_value::tagged::header::ByteCodeObj;
    let base = ptr as *const u8;
    let extras_len = unsafe { (*ptr).data.closure_slot_count };
    let extras_ptr =
        unsafe { base.add(std::mem::size_of::<neovm_value::tagged::header::ByteCodeObj>()) };
    let bytes = unsafe { std::slice::from_raw_parts(extras_ptr, extras_len) };
    let header_len = std::mem::size_of::<BytecodeExtras>();
    let header: BytecodeExtras = bytemuck::pod_read_unaligned(&bytes[..header_len]);
    let flags = header.flags;

    let n_ids = header.n_required as usize + header.n_optional as usize;
    let ids_end = header_len + n_ids * 4;
    let mut ids = Vec::with_capacity(n_ids);
    for chunk in bytes[header_len..ids_end].chunks_exact(4) {
        // ALREADY-RUNTIME ids: no remap survives to first call, by design.
        // SAFETY: image remap validated by the loader (ALREADY-RUNTIME ids) (peer seal N8).
        ids.push(unsafe {
            neovm_value::intern::SymId::from_raw(u32::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3],
            ]))
        });
    }
    let optional = ids.split_off(header.n_required as usize);
    // SAFETY: stub finalization checked the tag, depth and fixed-up arglist
    // mode before publishing any stub to the evaluator or GC.
    let params = unnamed_params(&header)
        .expect("load-validated parameter metadata")
        .unwrap_or_else(|| {
            FunctionParams::Named(LambdaParams {
                required: ids,
                optional,
                rest: (flags & BC_FLAG_HAS_REST != 0)
                    // SAFETY: image remap validated by the loader (ALREADY-RUNTIME ids) (peer seal N8).
                    .then_some(unsafe { neovm_value::intern::SymId::from_raw(header.rest_sym) }),
            })
        });

    let mut cursor = (ids_end + 7) & !7;
    let n_extra = header.n_extra_slots as usize;
    let extra_end = cursor + n_extra * 8;
    let mut extra_slots = Vec::with_capacity(n_extra);
    for chunk in bytes[cursor..extra_end].chunks_exact(8) {
        let word = u64::from_ne_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        extra_slots.push(unsafe {
            /* SAFETY: dumped word */
            Value::from_bits(word as usize)
        });
    }
    cursor = extra_end;

    let docstring = (flags & BC_FLAG_HAS_DOCSTRING != 0).then(|| {
        let size_byte = header.docstring_size_byte;
        let doc_len = if size_byte >= 0 {
            size_byte as usize
        } else {
            header.docstring_size as usize
        };
        let mut data = Vec::with_capacity(doc_len + 1);
        data.extend_from_slice(&bytes[cursor..cursor + doc_len]);
        LispString::from_dump(data, header.docstring_size as usize, size_byte)
    });

    let gnu_bytecode_bytes = (flags & BC_FLAG_HAS_GNU != 0).then(|| {
        let gnu_ptr = unsafe { base.offset(header.gnu_rel as isize) };
        unsafe {
            neovm_value::tagged::header::LispByteVec::mapped(gnu_ptr, header.gnu_len as usize)
        }
    });

    let constants = if header.const_count > 0 {
        let slots_ptr = unsafe { base.offset(header.const_rel as isize) };
        // SAFETY: `const_rel` addresses `const_count` aligned, initialized
        // `TaggedValue` words in the live private `PROT_READ | PROT_WRITE` pdump image.
        unsafe {
            neovm_value::tagged::header::LispValueVec::mapped_from_pdump_bytes(
                slots_ptr,
                header.const_count as usize,
            )
        }
    } else {
        Vec::new().into()
    };

    let word_value = |word: u64| unsafe {
        /* SAFETY: dumped word */
        Value::from_bits(word as usize)
    };
    let arglist = if flags & BC_FLAG_HAS_ARGLIST != 0 {
        word_value(header.arglist_word)
    } else {
        // Fresh allocation at materialization time: born live under any
        // in-progress cycle (allocation coloring), so the stub walker's
        // "no synthesized child" stance is correct by construction.
        crate::emacs_core::builtins::lambda_params_to_value(
            params
                .named()
                .expect("only Named metadata can omit the original arglist"),
        )
    };

    let mut function = unsafe {
        /* SAFETY: ops_sealed may be true only for seal_ops-normalized ops and stack_verified only after verify_stack_effects proved the ops against max_stack and the entry depth */
        ByteCodeFunction::from_parts(
            crate::emacs_core::bytecode::fresh_bytecode_source_id(),
            Vec::new(),
            flags & BC_FLAG_OPS_SEALED != 0,
            false,
            constants,
            StackDepth::try_from(header.max_stack).expect("load-validated stack depth"),
            params,
            arglist,
            flags & BC_FLAG_LEXICAL != 0,
            (flags & BC_FLAG_HAS_ENV != 0).then(|| word_value(header.env_word)),
            None,
            gnu_bytecode_bytes,
            docstring,
            (flags & BC_FLAG_HAS_DOC_FORM != 0).then(|| word_value(header.doc_form_word)),
            (flags & BC_FLAG_HAS_INTERACTIVE != 0).then(|| word_value(header.interactive_word)),
            header.closure_slot_count as usize,
            extra_slots,
        )
    };
    if function.gnu_bytecode_bytes().is_some() {
        function
            .restore_gnu_decode_policy()
            .unwrap_or_else(|error| {
                // Structural bounds were validated at load; a decode-level
                // failure here is image corruption discovered on first call.
                panic!("pdump bytecode stub failed GNU decode at materialization: {error}")
            });
    }
    function
}

/// The sanctioned post-publish mutation of a mapped `ByteCodeObj`:
/// materialize a lazy stub in place. Mutator-only; once-guarded by the
/// stub discriminator; the SATB pre-image (the stub's image-word children)
/// is logged via `note_heap_write` BEFORE the write so a mid-cycle
/// materialization loses no child.
#[cold]
#[inline(never)]
pub(crate) fn materialize_and_publish_stub(value: Value) {
    if value.veclike_type() != Some(VecLikeType::ByteCode) {
        return;
    }
    let ptr = value
        .as_veclike_ptr()
        .expect("stub materialization requires a bytecode object")
        as *mut neovm_value::tagged::header::ByteCodeObj;
    // Once-guard: the single mutator thread is the only materializer; a
    // second look after the first publish sees a non-stub and returns.
    if unsafe { !(*ptr).data.is_pdump_stub() } {
        return;
    }
    neovm_value::tagged::gc::note_heap_write(
        unsafe {
            /* SAFETY: dumped word */
            neovm_value::tagged::value::TaggedValue::from_bits(value.bits())
        },
        neovm_value::tagged::gc::HeapWriteKind::ByteCodeData,
    );
    let function = unsafe { materialize_bytecode_from_extras_at(value) };
    // Single whole-data publish; dropping the stub releases only empty
    // vectors and the shared stub Runtime's refcount.
    unsafe {
        (*ptr).data = function;
    }
    // A preload member marked while still a stub takes its prewarm mark now
    // that it has a Runtime (P4.2 A2).
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::aot::note_materialized_stub(value);
}

/// The command-classification facts of a LAZY stub, from the raw mapped
/// extras header — replicating `observable_closure_slot_count` exactly (the
/// materialized twin's arithmetic, chunk.rs) without materializing.
///
/// # Safety
/// Same preconditions as [`materialize_bytecode_from_extras_at`].
pub(crate) unsafe fn stub_interactive_probe(
    obj: *const neovm_value::tagged::header::ByteCodeObj,
    extras_len: usize,
) -> neovm_value::value::BytecodeInteractiveProbe {
    use neovm_value::tagged::pdump_image::{
        BC_FLAG_HAS_DOC_FORM, BC_FLAG_HAS_DOCSTRING, BC_FLAG_HAS_INTERACTIVE, BytecodeExtras,
    };
    let base = obj as *const u8;
    let extras_ptr =
        unsafe { base.add(std::mem::size_of::<neovm_value::tagged::header::ByteCodeObj>()) };
    debug_assert!(extras_len >= std::mem::size_of::<BytecodeExtras>());
    let header: BytecodeExtras =
        unsafe { std::ptr::read_unaligned(extras_ptr.cast::<BytecodeExtras>()) };
    let flags = header.flags;
    let mut count = (header.closure_slot_count as usize).max(4);
    if flags & (BC_FLAG_HAS_DOCSTRING | BC_FLAG_HAS_DOC_FORM) != 0 {
        count = count.max(5);
    }
    if flags & BC_FLAG_HAS_INTERACTIVE != 0 {
        count = count.max(6);
    }
    if header.n_extra_slots > 0 {
        count = count.max(6 + header.n_extra_slots as usize);
    }
    let word_value = |word: u64| unsafe {
        /* SAFETY: dumped word */
        Value::from_bits(word as usize)
    };
    neovm_value::value::BytecodeInteractiveProbe::new(
        count,
        (flags & BC_FLAG_HAS_INTERACTIVE != 0).then(|| word_value(header.interactive_word)),
        (flags & BC_FLAG_HAS_DOC_FORM != 0).then(|| word_value(header.doc_form_word)),
    )
}

/// Raw-header check: does a LAZY stub declare a required-only signature?
/// (`n_optional == 0 && !HAS_REST` — provably equivalent to the materialized
/// `params.optional.is_empty() && params.rest.is_none()`.) Lets the AOT
/// mass scans reject ineligible functions without materializing them.
///
/// # Safety
/// Same preconditions as [`materialize_bytecode_from_extras_at`].
pub(crate) unsafe fn stub_params_required_only(
    obj: *const neovm_value::tagged::header::ByteCodeObj,
    extras_len: usize,
) -> bool {
    use crate::emacs_core::pdump::mapped_heap::unnamed_params;
    use neovm_value::tagged::pdump_image::{BC_FLAG_HAS_REST, BytecodeExtras};
    debug_assert!(extras_len >= std::mem::size_of::<BytecodeExtras>());
    let extras_ptr = unsafe {
        (obj as *const u8).add(std::mem::size_of::<neovm_value::tagged::header::ByteCodeObj>())
    };
    let header: BytecodeExtras =
        unsafe { std::ptr::read_unaligned(extras_ptr.cast::<BytecodeExtras>()) };
    unnamed_params(&header)
        .expect("load-validated parameter metadata")
        .map_or(
            header.n_optional == 0 && header.flags & BC_FLAG_HAS_REST == 0,
            |params| params.fixed_arity().is_some(),
        )
}

/// A LAZY stub's required-parameter count when it takes ONLY required
/// parameters (no `&optional`, no `&rest`), from the raw extras header,
/// without materializing; `None` otherwise.
///
/// # Safety
/// Same preconditions as [`materialize_bytecode_from_extras_at`].
pub(crate) unsafe fn stub_required_only_arity(
    obj: *const neovm_value::tagged::header::ByteCodeObj,
    extras_len: usize,
) -> Option<usize> {
    use crate::emacs_core::pdump::mapped_heap::unnamed_params;
    use neovm_value::tagged::pdump_image::{BC_FLAG_HAS_REST, BytecodeExtras};
    debug_assert!(extras_len >= std::mem::size_of::<BytecodeExtras>());
    let extras_ptr = unsafe {
        (obj as *const u8).add(std::mem::size_of::<neovm_value::tagged::header::ByteCodeObj>())
    };
    let header: BytecodeExtras =
        unsafe { std::ptr::read_unaligned(extras_ptr.cast::<BytecodeExtras>()) };
    match unnamed_params(&header).expect("load-validated parameter metadata") {
        Some(params) => params.fixed_arity(),
        None => (header.n_optional == 0 && header.flags & BC_FLAG_HAS_REST == 0)
            .then_some(header.n_required as usize),
    }
}

pub(super) fn load_lisp_string(dump: &DumpLispString) -> LispString {
    // One spare slot so the constructor's trailing-NUL push cannot force a
    // realloc + full re-copy of an exact-capacity clone.
    let mut data = Vec::with_capacity(dump.data.len() + 1);
    data.extend_from_slice(&dump.data);
    LispString::from_dump(data, dump.size, dump.size_byte)
}

fn load_lisp_string_owned(dump: DumpLispString) -> LispString {
    LispString::from_dump(dump.data, dump.size, dump.size_byte)
}

// --- Op ---

// --- Lambda / ByteCode ---

pub(crate) fn dump_lambda_params(p: &LambdaParams) -> DumpLambdaParams {
    DumpLambdaParams {
        required: p.required.iter().map(|s| dump_sym_id(*s)).collect(),
        optional: p.optional.iter().map(|s| dump_sym_id(*s)).collect(),
        rest: p.rest.map(dump_sym_id),
    }
}

pub(crate) fn dump_bytecode(
    encoder: &mut DumpEncoder,
    bc: &ByteCodeFunction,
) -> DumpByteCodeFunction {
    let instructions = match bc.gnu_bytecode_bytes() {
        Some(bytes) => {
            DumpByteCodeInstructions::Gnu(DumpByteData::owned(bytes.as_slice().to_vec()))
        }
        None => DumpByteCodeInstructions::Decoded(bc.executable_ops().to_vec()),
    };
    DumpByteCodeFunction {
        instructions,
        constants: bc
            .constants()
            .iter()
            .map(|value| encoder.dump_value(value))
            .collect(),
        max_stack: bc.max_stack().get() as u64,
        params: match bc.params() {
            FunctionParams::Stack(template) => DumpFunctionParams::Stack(template.raw()),
            FunctionParams::Dynamic(_) => DumpFunctionParams::Dynamic,
            FunctionParams::Named(params) => DumpFunctionParams::Named(dump_lambda_params(params)),
        },
        arglist: Some(encoder.dump_value(&bc.arglist())),
        lexical: bc.lexical(),
        env: encoder.dump_opt_value(&bc.env()),
        docstring: bc.docstring.as_ref().map(dump_lisp_string),
        doc_form: encoder.dump_opt_value(&bc.doc_form),
        interactive: encoder.dump_opt_value(&bc.interactive),
        closure_slot_count: bc.observable_closure_slot_count(),
        extra_slots: bc
            .extra_slots
            .iter()
            .map(|value| encoder.dump_value(value))
            .collect(),
        ops_sealed: bc.ops_sealed(),
        // Filled by the caller, which holds the object (`ByteCodeObj`).
        code_object: None,
        constants_object: None,
        doc_string_object: None,
    }
}

// --- Hash tables ---

pub(crate) fn dump_hash_table_test(t: &HashTableTest) -> DumpHashTableTest {
    match t {
        HashTableTest::Eq => DumpHashTableTest::Eq,
        HashTableTest::Eql => DumpHashTableTest::Eql,
        HashTableTest::Equal => DumpHashTableTest::Equal,
    }
}

pub(crate) fn dump_hash_table_weakness(w: &HashTableWeakness) -> DumpHashTableWeakness {
    match w {
        HashTableWeakness::Key => DumpHashTableWeakness::Key,
        HashTableWeakness::Value => DumpHashTableWeakness::Value,
        HashTableWeakness::KeyOrValue => DumpHashTableWeakness::KeyOrValue,
        HashTableWeakness::KeyAndValue => DumpHashTableWeakness::KeyAndValue,
    }
}

pub(crate) fn dump_hash_table(encoder: &mut DumpEncoder, ht: &LispHashTable) -> DumpLispHashTable {
    DumpLispHashTable {
        test: dump_hash_table_test(&ht.test),
        test_name: ht.test_name().map(dump_sym_id),
        size: ht.size,
        weakness: ht.weakness.as_ref().map(dump_hash_table_weakness),
        rehash_size: neovm_value::value::GNU_HASH_TABLE_REHASH_SIZE,
        rehash_threshold: neovm_value::value::GNU_HASH_TABLE_REHASH_THRESHOLD,
        // A dump-loaded table that was never touched still holds its parked
        // entries (lazy hydration); re-dump them directly - hydrating here
        // would mutate through a shared reference obtained from the raw heap
        // walk.
        ordered_entries: if let Some(pending) = ht.data.pending_entries() {
            pending
                .iter()
                .map(|(key, value)| (encoder.dump_value(key), encoder.dump_value(value)))
                .collect()
        } else {
            ht.data
                .entries_in_slot_order()
                .map(|entry| {
                    (
                        encoder.dump_value(&entry.key),
                        encoder.dump_value(&entry.value),
                    )
                })
                .collect()
        },
    }
}

// --- Heap objects ---

fn dump_closure_slots(encoder: &mut DumpEncoder, value: Value) -> Vec<DumpValue> {
    value
        .closure_slots()
        .map(|slots| slots.iter().map(|slot| encoder.dump_value(&slot)).collect())
        .unwrap_or_default()
}

fn dump_heap_object_from_value(encoder: &mut DumpEncoder, value: Value) -> DumpHeapObject {
    match value.kind() {
        ValueKind::Cons => DumpHeapObject::Cons {
            car: encoder.dump_value(&value.cons_car()),
            cdr: encoder.dump_value(&value.cons_cdr()),
        },
        ValueKind::String => {
            let string = value.as_lisp_string().expect("string");
            let data = if string.is_rodata() {
                let key = string
                    .rodata_key()
                    .expect("rodata strings must carry a static rodata key");
                DumpByteData::static_rodata(
                    key,
                    u64::try_from(string.sbytes()).expect("string byte length should fit into u64"),
                )
            } else {
                DumpByteData::owned(string.as_bytes().to_vec())
            };
            DumpHeapObject::Str {
                data,
                size: string.schars(),
                size_byte: string.size_byte(),
                text_props: get_string_text_properties_for_value(value)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|run| DumpStringTextPropertyRun {
                        start: run.start,
                        end: run.end,
                        plist: encoder.dump_value(&run.plist),
                    })
                    .collect(),
            }
        }
        ValueKind::Float => DumpHeapObject::Float(value.xfloat()),
        ValueKind::Veclike(VecLikeType::Vector) => DumpHeapObject::Vector(
            value
                .as_vector_data()
                .expect("vector")
                .iter()
                .map(|item| encoder.dump_value(&item))
                .collect(),
        ),
        ValueKind::Veclike(VecLikeType::CharTable) => {
            let slots = char_table_external_slots(&value).expect("char-table");
            let mut iter = slots.into_iter();
            let defalt = encoder.dump_value(&iter.next().expect("char-table default slot"));
            let parent = encoder.dump_value(&iter.next().expect("char-table parent slot"));
            let purpose = encoder.dump_value(&iter.next().expect("char-table purpose slot"));
            let ascii = encoder.dump_value(&iter.next().expect("char-table ascii slot"));
            let rest: Vec<_> = iter.collect();
            let (contents, extras) = rest.split_at(64);
            DumpHeapObject::CharTable {
                defalt,
                parent,
                purpose,
                ascii,
                contents: contents
                    .iter()
                    .map(|item| encoder.dump_value(item))
                    .collect(),
                extras: extras.iter().map(|item| encoder.dump_value(item)).collect(),
            }
        }
        ValueKind::Veclike(VecLikeType::SubCharTable) => {
            let (depth, min_char, contents) =
                sub_char_table_external_slots(&value).expect("sub-char-table");
            DumpHeapObject::SubCharTable {
                depth,
                min_char,
                contents: contents
                    .iter()
                    .map(|item| encoder.dump_value(item))
                    .collect(),
            }
        }
        ValueKind::Veclike(VecLikeType::HashTable) => DumpHeapObject::HashTable(dump_hash_table(
            encoder,
            value.as_hash_table().expect("hash-table"),
        )),
        ValueKind::Veclike(VecLikeType::Obarray) => {
            let obarray = value.as_obarray_obj().expect("obarray");
            DumpHeapObject::Obarray {
                buckets: obarray
                    .buckets
                    .iter()
                    .map(|item| encoder.dump_value(item))
                    .collect(),
                count: obarray.count,
            }
        }
        ValueKind::Veclike(VecLikeType::BoolVector) => {
            let bv = value.as_bool_vector_obj().expect("bool-vector");
            DumpHeapObject::BoolVector {
                nbits: bv.nbits as u64,
                words: bv.words().to_vec(),
            }
        }
        ValueKind::Veclike(VecLikeType::Lambda) => {
            DumpHeapObject::Lambda(dump_closure_slots(encoder, value))
        }
        ValueKind::Veclike(VecLikeType::Macro) => {
            DumpHeapObject::Macro(dump_closure_slots(encoder, value))
        }
        ValueKind::Veclike(VecLikeType::ByteCode) => {
            let mut function = dump_bytecode(encoder, value.get_bytecode_data().expect("bytecode"));
            // If a live constants vector was mutated after construction, keep
            // the dumped constant pool consistent with the live vector.
            let live_vec_val = value.bytecode_live_constants_vector();
            if let Some(live) = live_vec_val.as_ref().and_then(|v| v.as_vector_data())
                && value.bytecode_constants_mutated()
            {
                function.constants = live.iter().map(|v| encoder.dump_value(&v)).collect();
            }
            // The `aref` slot objects Lisp may hold: dumped so the loaded
            // function hands out the same objects (identity round trip).
            function.code_object = value
                .bytecode_slot_object_if_created(ByteCodeSlotObject::Code)
                .map(|object| encoder.dump_value(&object));
            function.constants_object = value
                .bytecode_slot_object_if_created(ByteCodeSlotObject::Constants)
                .map(|object| encoder.dump_value(&object));
            function.doc_string_object = value
                .bytecode_slot_object_if_created(ByteCodeSlotObject::DocString)
                .map(|object| {
                    if let Some(live_doc) = object.as_lisp_string() {
                        function.docstring = Some(dump_lisp_string(live_doc));
                    }
                    encoder.dump_value(&object)
                });
            DumpHeapObject::ByteCode(function)
        }
        ValueKind::Veclike(VecLikeType::Record) => DumpHeapObject::Record(
            value
                .as_record_data()
                .expect("record")
                .iter()
                .map(|item| encoder.dump_value(&item))
                .collect(),
        ),
        // A window-configuration is structurally a record; serialize its slots
        // the same way. (Runtime-only objects are not part of the loadup dump,
        // but this keeps the encoder total instead of silently dumping `Free`.)
        ValueKind::Veclike(VecLikeType::WindowConfiguration) => DumpHeapObject::Record(
            value
                .as_window_configuration_data()
                .expect("window-configuration")
                .iter()
                .map(|item| encoder.dump_value(&item))
                .collect(),
        ),
        ValueKind::Veclike(VecLikeType::TsParser) => {
            panic!("pdump: tree-sitter parser objects are not portable")
        }
        ValueKind::Veclike(VecLikeType::TsNode) => {
            panic!("pdump: tree-sitter node objects are not portable")
        }
        ValueKind::Veclike(VecLikeType::TsCompiledQuery) => {
            let (language, source) =
                neovm_text::emacs_core::treesit::query_language_and_source(value)
                    .expect("treesit-compiled-query slots");
            DumpHeapObject::TsCompiledQuery {
                language: encoder.dump_value(&language),
                source: encoder.dump_value(&source),
            }
        }
        ValueKind::Veclike(VecLikeType::FontSpec) => {
            let slots = value.as_font_spec_data().expect("font-spec slots").to_vec();
            DumpHeapObject::FontSpec(slots.iter().map(|slot| encoder.dump_value(slot)).collect())
        }
        ValueKind::Veclike(VecLikeType::FontEntity) => {
            let data = value.as_font_entity_data().expect("font-entity payload");
            let slots = value
                .as_font_entity_slots()
                .expect("font-entity slots")
                .to_vec();
            DumpHeapObject::FontEntity {
                slots: slots.iter().map(|slot| encoder.dump_value(slot)).collect(),
                file: data.internal.file.as_ref().map(dump_lisp_string),
                postscript_name: data.internal.postscript_name.as_ref().map(dump_lisp_string),
            }
        }
        ValueKind::Veclike(VecLikeType::Overlay) => DumpHeapObject::Overlay(dump_overlay(
            encoder,
            value.as_overlay_data().expect("overlay"),
        )),
        ValueKind::Veclike(VecLikeType::Marker) => DumpHeapObject::Marker(dump_marker_object(
            encoder,
            value
                .as_veclike_ptr()
                .expect("marker should have a veclike ptr") as *mut MarkerObj,
            value.as_marker_data().expect("marker"),
        )),
        ValueKind::Veclike(VecLikeType::Buffer) => {
            DumpHeapObject::Buffer(DumpBufferId(value.as_buffer_id().expect("buffer").0))
        }
        ValueKind::Veclike(VecLikeType::Window) => {
            DumpHeapObject::Window(value.as_window_id().expect("window"))
        }
        ValueKind::Veclike(VecLikeType::Frame) => {
            DumpHeapObject::Frame(value.as_frame_id().expect("frame"))
        }
        ValueKind::Veclike(VecLikeType::Timer) => {
            DumpHeapObject::Timer(value.as_timer_id().expect("timer"))
        }
        ValueKind::Veclike(VecLikeType::Xwidget) | ValueKind::Veclike(VecLikeType::XwidgetView) => {
            panic!("pdump: xwidget objects are not portable")
        }
        // Explicit (not the `Free` fallback): a surface handle wraps live GPU
        // objects owned by the host render thread and must never be silently
        // dumped as `Free`.
        ValueKind::Veclike(VecLikeType::SurfaceHandle) => {
            panic!("pdump: shader-surface handles are not portable")
        }
        ValueKind::Veclike(VecLikeType::VideoHandle) => {
            panic!("pdump: video-session handles are not portable")
        }
        // Explicit (not the `Free` fallback) so a live finalizer can never be
        // silently dropped from an image. `dump-emacs-portable` pre-scans the
        // finalizer registry and signals an elisp error before writing, so
        // this is an unreachable backstop for non-builtin dump entry points.
        ValueKind::Veclike(VecLikeType::Finalizer) => {
            panic!("pdump: cannot dump finalizer objects")
        }
        ValueKind::Veclike(VecLikeType::Subr) => {
            let ptr = value.as_veclike_ptr().expect("subr") as *const SubrObj;
            let subr = unsafe { &*ptr };
            DumpHeapObject::Subr {
                name: dump_name_id(subr.metadata().name_id()),
                min_args: subr.metadata().min_args(),
                max_args: subr.metadata().max_args(),
            }
        }
        // Non-heap immediates and inline/non-portable variants never have a
        // dedicated heap-table object in the dump image.
        ValueKind::Nil
        | ValueKind::T
        | ValueKind::Fixnum(_)
        | ValueKind::Symbol(_)
        | ValueKind::Subr(_)
        | ValueKind::Unbound
        | ValueKind::Unknown
        | ValueKind::Veclike(
            VecLikeType::Bignum
            | VecLikeType::SymbolWithPos
            | VecLikeType::UserPtr
            | VecLikeType::Process
            | VecLikeType::Terminal
            | VecLikeType::Thread
            | VecLikeType::Mutex
            | VecLikeType::CondVar
            | VecLikeType::ModuleFunction
            | VecLikeType::Sqlite
            | VecLikeType::Font,
        ) => DumpHeapObject::Free,
    }
}

// --- Dump-wide symbol table ---

pub(crate) fn dump_symbol_table() -> DumpSymbolTable {
    let (names, symbol_names, canonical, multibyte_ascii) =
        intern::dump_runtime_interner().into_parts_with_multibyte_ascii();
    DumpSymbolTable {
        names,
        symbols: symbol_names
            .into_iter()
            .zip(canonical)
            .map(|(name, canonical)| DumpSymbolEntry {
                name: DumpNameId(name),
                canonical,
            })
            .collect(),
        multibyte_ascii,
    }
}

// --- Symbol / Obarray ---

/// A live clone retains process history; a restart image starts GC statistics
/// afresh, as GNU `init_alloc` does after loading a dump (src/alloc.c).
#[derive(Clone, Copy, Debug)]
enum DumpSession {
    LiveSnapshot,
    RestartImage {
        elapsed: Option<SymId>,
        collections: Option<SymId>,
    },
}

impl DumpSession {
    #[doc(hidden)]
    pub fn restart_image() -> Self {
        // Look up existing canonical identities; do not intern during a walk.
        Self::RestartImage {
            elapsed: intern::lookup_interned("gc-elapsed"),
            collections: intern::lookup_interned("gcs-done"),
        }
    }

    #[doc(hidden)]
    pub fn source_for_symbol(self, id: SymId) -> SymbolDumpValue {
        match self {
            Self::LiveSnapshot => SymbolDumpValue::Stored,
            Self::RestartImage {
                elapsed,
                collections,
            } => {
                if elapsed == Some(id) {
                    SymbolDumpValue::FreshGcElapsed
                } else if collections == Some(id) {
                    SymbolDumpValue::FreshGcCount
                } else {
                    SymbolDumpValue::Stored
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum SymbolDumpValue {
    Stored,
    FreshGcElapsed,
    FreshGcCount,
}

impl SymbolDumpValue {
    #[doc(hidden)]
    pub fn encode(self, encoder: &mut DumpEncoder, stored: &Value) -> DumpValue {
        match self {
            Self::Stored => encoder.dump_value(stored),
            Self::FreshGcCount => DumpValue::Int(0),
            Self::FreshGcElapsed => {
                // A new restart-owned zero float, not the producer's old
                // elapsed object: aliases to that object retain their values.
                // No live heap mutation/allocation or restore guard is needed.
                let id = TaggedHeapRef {
                    index: encoder.state.objects.len() as u32,
                };
                encoder.state.objects.push(Some(DumpHeapObject::Float(0.0)));
                DumpValue::Float(dump_heap_ref(id))
            }
        }
    }
}

/// Which of a BLV's possible forwarders the image has to rebuild.
///
/// `None` for the forward types whose storage is not the descriptor
/// (`Lisp_Fwd_Obj`, `Lisp_Fwd_Buffer_Obj`, `Lisp_Fwd_Kboard_Obj`): those are
/// re-installed from `BUFFER_SLOT_INFO` and from the registration tables, and
/// carry no per-symbol state a dump could lose.
fn dump_localized_forwarder(
    ty: neovm_value::forward::LispFwdType,
) -> Option<crate::emacs_core::pdump::types::DumpLocalizedForwarder> {
    use crate::emacs_core::pdump::types::DumpLocalizedForwarder as Kind;
    use neovm_value::forward::LispFwdType;
    match ty {
        LispFwdType::Bool => Some(Kind::Bool),
        LispFwdType::Int => Some(Kind::Int),
        LispFwdType::Obj => Some(DumpLocalizedForwarder::Obj),
        LispFwdType::KboardObj => Some(DumpLocalizedForwarder::Kboard),
        // A per-buffer slot's descriptor is registration metadata rebuilt from
        // `BUFFER_SLOT_INFO`, and `make_blv` never copies one into a BLV.
        LispFwdType::BufferObj => None,
    }
}

fn dump_symbol_data(
    encoder: &mut DumpEncoder,
    sd: &LispSymbol,
    dynamic_default: Option<Option<Value>>,
    value_source: SymbolDumpValue,
) -> DumpSymbolData {
    // Phase I (pdump v21): encode redirect + flags directly.
    use neovm_value::symbol::ValueCell;
    let mut redirect = sd.redirect();
    let val = match sd.value_cell() {
        ValueCell::Plain(plain) => dump_plain_val(encoder, plain, dynamic_default, value_source),
        ValueCell::Alias(target) => DumpSymbolVal::Alias(dump_sym_id(target)),
        ValueCell::Localized(blv) => {
            dump_localized_val(encoder, blv, dynamic_default, value_source)
        }
        ValueCell::Forwarded(fwd) => match fwd.thread_projection() {
            None => dump_forwarded_val(encoder, fwd, value_source),
            // An image holds no owners: a thread projection is dumped as the
            // variable it projects, and loads unprojected.
            Some(projection) => {
                let (logical, val) =
                    dump_projected_val(encoder, projection, dynamic_default, value_source);
                redirect = logical;
                val
            }
        },
    };
    DumpSymbolData {
        redirect: redirect.into(),
        trapped_write: sd.flags().trapped_write().into(),
        interned: sd.flags().interned().into(),
        declared_special: sd.flags().declared_special(),
        val,
        function: encoder.dump_value(&sd.function()),
        plist: encoder.dump_value(&sd.plist()),
    }
}

/// SD's dumped redirect and value, printed, from a fresh encoder.
#[cfg(test)]
pub(crate) fn dumped_symbol_value_for_test(sd: &LispSymbol) -> String {
    let data = dump_symbol_data(&mut DumpEncoder::new(), sd, None, SymbolDumpValue::Stored);
    format!("{:?} {:?}", data.redirect, data.val)
}

fn dump_plain_val(
    encoder: &mut DumpEncoder,
    plain: Value,
    dynamic_default: Option<Option<Value>>,
    value_source: SymbolDumpValue,
) -> DumpSymbolVal {
    let v = match dynamic_default {
        Some(Some(value)) => value,
        Some(None) => Value::UNBOUND,
        None => plain,
    };
    // Preserve the UNBOUND sentinel — DumpValue::Unbound maps back to
    // Value::UNBOUND on load, which is the correct "unbound" state.
    DumpSymbolVal::Plain(value_source.encode(encoder, &v))
}

fn dump_localized_val(
    encoder: &mut DumpEncoder,
    blv: neovm_value::symbol::BlvPtr,
    dynamic_default: Option<Option<Value>>,
    value_source: SymbolDumpValue,
) -> DumpSymbolVal {
    // Read the BLV to get the global default, the local_if_set flag and
    // the forwarder `make_blv` copied across (`src/data.c:2112-2140`).
    // SAFETY: the BLV is a record of the dumped obarray's pool, valid while
    // the symbol naming it (or its projection) is alive.
    let (default_val, local_if_set, forwarder) = unsafe {
        let blv = &*blv.as_ptr();
        let default_val = blv.defcell().cons_cdr();
        (default_val, blv.local_if_set, blv.fwd.map(|fwd| fwd.ty()))
    };
    let default_val = match dynamic_default {
        Some(Some(value)) => value,
        Some(None) => Value::UNBOUND,
        None => default_val,
    };
    DumpSymbolVal::Localized {
        default: value_source.encode(encoder, &default_val),
        local_if_set,
        forwarder: forwarder.and_then(dump_localized_forwarder),
    }
}

fn dump_forwarded_val(
    encoder: &mut DumpEncoder,
    fwd: neovm_value::forward::FwdRef,
    value_source: SymbolDumpValue,
) -> DumpSymbolVal {
    use neovm_value::forward::ForwardSlot;
    match fwd.slot() {
        ForwardSlot::Bool(bool_fwd) => DumpSymbolVal::BoolForwarded(bool_fwd.get()),
        ForwardSlot::Int(int_fwd) => {
            DumpSymbolVal::IntForwarded(value_source.encode(encoder, &int_fwd.get()))
        }
        ForwardSlot::Obj(obj_fwd) => {
            DumpSymbolVal::ObjForwarded(value_source.encode(encoder, &obj_fwd.get_raw()))
        }
        ForwardSlot::KboardObj(kbd_fwd) => {
            DumpSymbolVal::KboardForwarded(value_source.encode(encoder, &kbd_fwd.get()))
        }
        // BUFFER_OBJFWD forwarders are re-installed from
        // BUFFER_SLOT_INFO in reconstruct_evaluator.
        ForwardSlot::BufferObj(_) => DumpSymbolVal::Forwarded,
    }
}

/// The redirect and value a thread-projected symbol dumps as: those of the
/// variable it projects.
#[cold]
fn dump_projected_val(
    encoder: &mut DumpEncoder,
    projection: &neovm_value::forward::ThreadProjectionDescriptor,
    dynamic_default: Option<Option<Value>>,
    value_source: SymbolDumpValue,
) -> (neovm_value::symbol::SymbolRedirect, DumpSymbolVal) {
    use neovm_value::forward::CanonicalArm;
    use neovm_value::symbol::SymbolRedirect;
    match projection.arm() {
        CanonicalArm::Plain => (
            SymbolRedirect::Plainval,
            dump_plain_val(
                encoder,
                projection.plain_value(),
                dynamic_default,
                value_source,
            ),
        ),
        CanonicalArm::Localized(blv) => (
            SymbolRedirect::Localized,
            dump_localized_val(encoder, blv.blv(), dynamic_default, value_source),
        ),
        CanonicalArm::Forwarded(builtin) => (
            SymbolRedirect::Forwarded,
            dump_forwarded_val(encoder, builtin.descriptor(), value_source),
        ),
    }
}

fn dynamic_default_for_dump(eval: &Context, sym_id: SymId) -> Option<Option<Value>> {
    use crate::emacs_core::eval::SpecBinding;
    eval.specpdl.iter().find_map(|binding| match binding {
        SpecBinding::Let {
            sym_id: binding_sym,
            old_value,
            ..
        }
        | SpecBinding::LetDefault {
            sym_id: binding_sym,
            old_value,
            ..
        } if *binding_sym == sym_id => Some(old_value.get()),
        SpecBinding::Let { .. }
        | SpecBinding::LetLocal { .. }
        | SpecBinding::LetDefault { .. }
        | SpecBinding::LexicalEnv { .. }
        | SpecBinding::GcRoot { .. }
        | SpecBinding::Backtrace { .. }
        | SpecBinding::Backtrace1 { .. }
        | SpecBinding::Backtrace2 { .. }
        | SpecBinding::BacktraceNative { .. }
        | SpecBinding::UnwindProtect { .. }
        | SpecBinding::SaveExcursion { .. }
        | SpecBinding::SaveCurrentBuffer { .. }
        | SpecBinding::SaveRestriction { .. }
        | SpecBinding::LoadsInProgress { .. }
        | SpecBinding::RequireStack { .. }
        | SpecBinding::NativeUnwind { .. }
        | SpecBinding::Nop => None,
    })
}

fn dump_obarray(encoder: &mut DumpEncoder, eval: &Context, session: DumpSession) -> DumpObarray {
    DumpObarray {
        symbols: eval
            .obarray
            .iter_symbols()
            .map(|(id, sd)| {
                (
                    dump_sym_id(id),
                    dump_symbol_data(
                        encoder,
                        sd,
                        dynamic_default_for_dump(eval, id),
                        session.source_for_symbol(id),
                    ),
                )
            })
            .collect(),
        // Membership order: `from_dump` rebuilds the obarray's completion
        // order from this list, and the list order must be GNU's `intern_sym`
        // order.
        global_members: eval.obarray.global_member_ids().map(dump_sym_id).collect(),
        function_unbound: eval
            .obarray
            .function_unbound_ids()
            .map(dump_sym_id)
            .collect(),
        function_epoch: eval.obarray.function_epoch(),
        // Filled by `extract_tagged_heap_payloads`, which partitions the
        // Plain/Alias symbols into fixed heap-image rows.
        plain_rows: None,
    }
}

// --- OrderedSymMap ---

fn dump_runtime_binding_value(
    encoder: &mut DumpEncoder,
    value: &RuntimeBindingValue,
) -> DumpRuntimeBindingValue {
    match value {
        RuntimeBindingValue::Bound(value) => {
            DumpRuntimeBindingValue::Bound(encoder.dump_value(value))
        }
        RuntimeBindingValue::Void => DumpRuntimeBindingValue::Void,
    }
}

fn load_runtime_binding_value(
    decoder: &mut LoadDecoder,
    value: &DumpRuntimeBindingValue,
) -> RuntimeBindingValue {
    match value {
        DumpRuntimeBindingValue::Bound(value) => {
            RuntimeBindingValue::Bound(decoder.load_value(value))
        }
        DumpRuntimeBindingValue::Void => RuntimeBindingValue::Void,
    }
}

// --- Buffer types ---

// `dump_insertion_type` / `load_insertion_type` were retired in v26: chain
// entries now serialize the `LispMarker::insertion_type` bool directly via
// `DumpMarker`. Together with the deletion of `DumpMarkerEntry` and the
// `DumpInsertionType` enum this removes the last consumer of the
// flat-tuple chain shape.
fn dump_property_interval(
    encoder: &mut DumpEncoder,
    pi: &PropertyInterval,
) -> DumpPropertyInterval {
    DumpPropertyInterval {
        start: pi.start,
        end: pi.end,
        properties: pi
            .properties
            .iter()
            .map(|(k, v)| (encoder.dump_value(k), encoder.dump_value(v)))
            .collect(),
    }
}

fn dump_text_property_table(
    encoder: &mut DumpEncoder,
    tpt: &TextPropertyTable,
) -> DumpTextPropertyTable {
    DumpTextPropertyTable {
        intervals: tpt
            .dump_intervals()
            .into_iter()
            .map(|iv| dump_property_interval(encoder, &iv))
            .collect(),
    }
}

fn dump_overlay(encoder: &mut DumpEncoder, o: &Overlay) -> DumpOverlay {
    let (start, end) = o.current_range();
    DumpOverlay {
        // The serial is the overlay's creation-order precedence identity.
        // Images preserve it, and load resumes the World counter above the
        // largest restored serial, so ties stay deterministic across a dump.
        serial: o.serial.get(),
        plist: encoder.dump_value(&o.plist),
        buffer: o.buffer.map(|id| DumpBufferId(id.0)),
        start,
        end,
        front_advance: o.front_advance,
        rear_advance: o.rear_advance,
    }
}

fn dump_marker_object(
    encoder: &mut DumpEncoder,
    ptr: *mut MarkerObj,
    marker: &neovm_value::heap_types::LispMarker,
) -> DumpMarker {
    // LispMarker fields are authoritative. The id is dump-local and comes
    // from the chain-walk table, so this heap object and the same marker's
    // chain entry resolve to one MarkerObj on load.
    DumpMarker {
        buffer: marker.buffer_id().map(|id| DumpBufferId(id.0)),
        insertion_type: marker.insertion_type(),
        marker_id: Some(encoder.marker_id_for(ptr)),
        bytepos: marker.bytepos.get(),
        charpos: marker.charpos.get(),
        last_position_valid: marker.last_position_valid(),
    }
}

fn dump_overlay_list(encoder: &mut DumpEncoder, ol: &OverlayList) -> DumpOverlayList {
    DumpOverlayList {
        overlays: ol
            .dump_overlays()
            .iter()
            .filter_map(|v| v.as_overlay_data())
            .map(|data| dump_overlay(encoder, data))
            .collect(),
    }
}

// dump_undo_record and dump_undo_list removed — undo state is now a
// buffer-local Lisp Value serialized through the properties map.

fn dump_buffer_text_backend_kind(
    kind: ImplementedBufferTextBackendKind,
) -> DumpBufferTextBackendKind {
    kind.public_kind().into()
}

fn load_buffer_text_backend_kind(
    kind: DumpBufferTextBackendKind,
) -> ImplementedBufferTextBackendKind {
    neovm_edit::buffer::BufferTextBackendKind::from(kind)
        .try_into()
        .expect("pdump buffer text backend tag must be implemented at runtime")
}

fn dump_lisp_char_pos(pos: LispCharPos1) -> usize {
    pos.to_one_based_usize()
}

fn load_lisp_char_pos(pos: Option<usize>) -> LispCharPos1 {
    LispCharPos1::from_one_based_usize(pos.unwrap_or(1))
}

fn dump_buffer(encoder: &mut DumpEncoder, buf: &Buffer) -> DumpBuffer {
    let is_shared_text_owner = buf.base_buffer().is_none();
    // The image format stores GNU's `struct timespec` as two optional halves;
    // an indirect buffer dumps its OWN (unknown) modtime and gets its base's
    // cell back on load, exactly like `text` and `undo_state`.
    let (modtime_sec, modtime_nsec) = buf.visited_file_modtime().to_dump_halves();
    DumpBuffer {
        id: DumpBufferId(buf.id().0),
        name_lisp: buf.name_value().as_lisp_string().map(dump_lisp_string),
        name: None,
        last_name_lisp: buf.last_name_value().as_lisp_string().map(dump_lisp_string),
        last_name: None,
        base_buffer: buf.base_buffer().map(|id| DumpBufferId(id.0)),
        text: {
            let (gap_pos_chars, gap_size_bytes) = buf.dump_gap_state();
            DumpBufferText {
                backend_kind: dump_buffer_text_backend_kind(buf.dump_text_backend_kind()),
                text: buf.dump_text_bytes(),
                gap_pos_chars,
                gap_size_bytes,
            }
        },
        pt: buf.point_emacs_byte_pos().get(),
        pt_char: Some(buf.point_char_pos().get()),
        mark: buf.mark_emacs_byte_pos().map(EmacsBytePos::get),
        mark_char: buf.mark_char_pos().map(|pos| pos.get()),
        begv: buf.point_min_emacs_byte_pos().get(),
        begv_char: Some(buf.point_min_char_pos().get()),
        zv: buf.point_max_emacs_byte_pos().get(),
        zv_char: Some(buf.point_max_char_pos().get()),
        modified: buf.is_modified(),
        modified_tick: buf.modified_tick(),
        chars_modified_tick: buf.chars_modified_tick(),
        save_modified_tick: Some(buf.save_modified_tick()),
        autosave_modified_tick: Some(buf.autosave_modified_tick()),
        auto_save_failure_time: buf.auto_save_failure_time(),
        long_line_optimizations_p: buf.long_line_optimizations_p(),
        modtime_sec,
        modtime_nsec,
        modtime_size: buf.modtime_size(),
        last_window_start: Some(dump_lisp_char_pos(buf.last_window_start())),
        read_only: buf.get_read_only(),
        multibyte: buf.get_multibyte(),
        file_name_lisp: buf.file_name_lisp_string().map(dump_lisp_string),
        file_name: None,
        auto_save_file_name_lisp: buf.auto_save_file_name_lisp_string().map(dump_lisp_string),
        auto_save_file_name: None,
        markers: if is_shared_text_owner {
            // v61: walk the intrusive chain head→tail and emit a
            // `DumpMarker` per node. The dump-local id comes from the same
            // table as the heap-object Marker encode (pre-assigned by the
            // chain-walk pre-pass), so the load side reuses one MarkerObj.
            let mut out = Vec::new();
            buf.walk_marker_chain_for_dump(|ptr, data| {
                out.push(DumpMarker {
                    buffer: data.buffer_id().map(|id| DumpBufferId(id.0)),
                    insertion_type: data.insertion_type(),
                    marker_id: Some(encoder.marker_id_for(ptr)),
                    bytepos: data.bytepos.get(),
                    charpos: data.charpos.get(),
                    last_position_valid: data.last_position_valid(),
                });
            });
            out
        } else {
            Vec::new()
        },
        state_pt_marker: encoder
            .marker_ref_id(buf.state_markers().map_or(MarkerRef::NONE, |m| m.pt_marker)),
        state_begv_marker: encoder.marker_ref_id(
            buf.state_markers()
                .map_or(MarkerRef::NONE, |m| m.begv_marker),
        ),
        state_zv_marker: encoder
            .marker_ref_id(buf.state_markers().map_or(MarkerRef::NONE, |m| m.zv_marker)),
        mark_marker: encoder.marker_ref_id(buf.mark_marker()),
        properties_syms: buf
            .ordered_buffer_local_bindings()
            .into_iter()
            .map(|(sym_id, value)| {
                (
                    dump_sym_id(sym_id),
                    dump_runtime_binding_value(encoder, &value),
                )
            })
            .collect(),
        properties: Vec::new(),
        local_binding_syms: buf
            .ordered_buffer_local_names()
            .into_iter()
            .map(dump_sym_id)
            .collect(),
        local_binding_names: Vec::new(),
        local_map: encoder.dump_value(&buf.local_map()),
        text_props: if is_shared_text_owner {
            dump_text_property_table(encoder, &buf.text_props_snapshot())
        } else {
            dump_text_property_table(encoder, &TextPropertyTable::new())
        },
        overlays: dump_overlay_list(encoder, &buf.overlays()),
        // Syntax table lives in `buf.slots[BUFFER_SLOT_SYNTAX_TABLE.index()]`
        // (serialized via the slots Vec below) — matches GNU where
        // `buffer->syntax_table` is a single Lisp_Object slot.
        undo_list: None,
        // Phase 11.1: round-trip the BUFFER_OBJFWD slot table.
        // Previously blocked on the BLV GC trace bug (5699c3569);
        // with BLVs traced as roots, slot round-trip is safe for
        // the slot vector overall.
        slots: buf
            .slots()
            .iter()
            .map(|slot| encoder.dump_value(slot))
            .collect(),
        // Phase 11: per-slot local-flag bitmap. Mirrors
        // `Buffer::local_flags` (Phase 10D bitset). Safe to
        // round-trip — it's a `u64`.
        local_flags: buf.local_flags(),
        // Phase 11: per-buffer alist for SYMBOL_LOCALIZED variables.
        // Mirrors GNU `BVAR(buf, local_var_alist)`. The cons cells
        // already round-trip safely via the dump heap.
        local_var_alist: encoder.dump_value(&buf.local_var_alist_value()),
    }
}

pub(crate) fn dump_buffer_manager(
    encoder: &mut DumpEncoder,
    bm: &BufferManager,
) -> DumpBufferManager {
    DumpBufferManager {
        buffers: bm
            .dump_buffers()
            .map(|(id, buf)| (DumpBufferId(id.0), dump_buffer(encoder, buf)))
            .collect(),
        buffer_order: bm
            .dump_buffer_order()
            .iter()
            .map(|id| DumpBufferId(id.0))
            .collect(),
        current: bm.dump_current().map(|id| DumpBufferId(id.0)),
        next_id: bm.dump_next_id(),
        // Mirror GNU's `buffer_defaults` C-static struct through the
        // dump. Without this, `setq-default` writes during loadup
        // (notably bindings.el's rich `mode-line-format`) are lost
        // on pdump-load, and `reset_buffer_local_variables` reverts
        // every conditional slot to its install-time seed.
        buffer_defaults: bm
            .buffer_defaults
            .iter()
            .map(|value| encoder.dump_value(value))
            .collect(),
        default_text_backend_kind: dump_buffer_text_backend_kind(
            bm.implemented_default_text_backend_kind(),
        ),
    }
}

// --- Sub-managers ---

/// A cold dump snapshot ordered before any value is passed to the encoder.
///
/// Object IDs are assigned on first visit. Sorting already encoded rows would
/// stabilize row order while leaving the heap layout dependent on map buckets.
/// This invocation-owned view never changes a live map or an ordered Lisp list.
/// The owning mutator holds immutable manager borrows throughout the walk;
/// no concurrent Lisp mutation is admitted by the dump caller.
#[derive(Debug)]
#[must_use]
struct OrderedDumpEntries<T> {
    entries: Vec<T>,
}

impl<T> OrderedDumpEntries<T> {
    #[doc(hidden)]
    pub fn by_key<K: Ord>(entries: impl IntoIterator<Item = T>, key: impl FnMut(&T) -> K) -> Self {
        let mut entries: Vec<_> = entries.into_iter().collect();
        entries.sort_unstable_by_key(key);
        Self { entries }
    }

    #[doc(hidden)]
    pub fn by(
        entries: impl IntoIterator<Item = T>,
        compare: impl FnMut(&T, &T) -> std::cmp::Ordering,
    ) -> Self {
        let mut entries: Vec<_> = entries.into_iter().collect();
        entries.sort_unstable_by(compare);
        Self { entries }
    }
}

impl<T> IntoIterator for OrderedDumpEntries<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

/// Lossless key order, consistent with LispString equality. Raw byte payloads
/// and the unibyte/multibyte distinction must not pass through UTF-8 display.
fn dump_string_key_cmp(left: &LispString, right: &LispString) -> std::cmp::Ordering {
    left.as_bytes()
        .cmp(right.as_bytes())
        .then_with(|| left.is_multibyte().cmp(&right.is_multibyte()))
}

pub(crate) fn dump_autoload_manager(
    encoder: &mut DumpEncoder,
    am: &AutoloadManager,
) -> DumpAutoloadManager {
    DumpAutoloadManager {
        entries_syms: OrderedDumpEntries::by_key(am.dump_entries(), |entry| entry.0.to_raw())
            .into_iter()
            .map(|(k, v)| {
                (
                    dump_sym_id(*k),
                    DumpAutoloadEntry {
                        file: dump_lisp_string(&v.file),
                        docstring: v.docstring.as_ref().map(dump_lisp_string),
                        interactive: v.interactive,
                        autoload_type: match v.autoload_type {
                            AutoloadType::Function => DumpAutoloadType::Function,
                            AutoloadType::Macro => DumpAutoloadType::Macro,
                            AutoloadType::Keymap => DumpAutoloadType::Keymap,
                        },
                    },
                )
            })
            .collect(),
        entries: Vec::new(),
        after_load_lisp: OrderedDumpEntries::by(am.dump_after_load(), |left, right| {
            dump_string_key_cmp(left.0.as_lisp_string(), right.0.as_lisp_string())
        })
        .into_iter()
        .map(|(k, v)| {
            (
                dump_lisp_string(k.as_lisp_string()),
                v.iter().map(|value| encoder.dump_value(value)).collect(),
            )
        })
        .collect(),
        after_load: Vec::new(),
        loaded_files: am
            .dump_loaded_files()
            .iter()
            .map(dump_lisp_string)
            .collect(),
        obsolete_functions_syms: OrderedDumpEntries::by_key(
            am.dump_obsolete_functions(),
            |entry| entry.0.to_raw(),
        )
        .into_iter()
        .map(|(name, (new_name, when))| {
            (
                dump_sym_id(*name),
                (dump_lisp_string(new_name), dump_lisp_string(when)),
            )
        })
        .collect(),
        obsolete_functions: Vec::new(),
        obsolete_variables_syms: OrderedDumpEntries::by_key(
            am.dump_obsolete_variables(),
            |entry| entry.0.to_raw(),
        )
        .into_iter()
        .map(|(name, (new_name, when))| {
            (
                dump_sym_id(*name),
                (dump_lisp_string(new_name), dump_lisp_string(when)),
            )
        })
        .collect(),
        obsolete_variables: Vec::new(),
    }
}

pub(crate) fn dump_custom_manager(_cm: &CustomManager) -> DumpCustomManager {
    // Phase D: auto_buffer_local mirror removed. Emit empty vecs so that
    // existing pdump readers that check the field for backward compat
    // still see a valid (empty) payload.
    DumpCustomManager {
        auto_buffer_local_syms: Vec::new(),
        auto_buffer_local: Vec::new(),
    }
}

fn dump_font_lock_keyword(kw: &FontLockKeyword) -> DumpFontLockKeyword {
    DumpFontLockKeyword {
        pattern_lisp: Some(dump_lisp_string(&kw.pattern)),
        pattern: None,
        face_sym: Some(dump_sym_id(kw.face)),
        face: None,
        group: kw.group,
        override_: kw.override_,
        laxmatch: kw.laxmatch,
    }
}

fn dump_font_lock_defaults(fld: &FontLockDefaults) -> DumpFontLockDefaults {
    DumpFontLockDefaults {
        keywords: fld.keywords.iter().map(dump_font_lock_keyword).collect(),
        case_fold: fld.case_fold,
        syntax_table_lisp: fld.syntax_table.as_ref().map(dump_lisp_string),
        syntax_table: None,
    }
}

fn dump_mode_custom_type(encoder: &mut DumpEncoder, ct: &ModeCustomType) -> DumpModeCustomType {
    match ct {
        ModeCustomType::Boolean => DumpModeCustomType::Boolean,
        ModeCustomType::Integer => DumpModeCustomType::Integer,
        ModeCustomType::Float => DumpModeCustomType::Float,
        ModeCustomType::String => DumpModeCustomType::String,
        ModeCustomType::Symbol => DumpModeCustomType::Symbol,
        ModeCustomType::Sexp => DumpModeCustomType::Sexp,
        ModeCustomType::Choice(choices) => DumpModeCustomType::Choice(
            choices
                .iter()
                .map(|(s, v)| (s.clone(), encoder.dump_value(v)))
                .collect(),
        ),
        ModeCustomType::List(inner) => {
            DumpModeCustomType::List(Box::new(dump_mode_custom_type(encoder, inner)))
        }
        ModeCustomType::Alist(k, v) => DumpModeCustomType::Alist(
            Box::new(dump_mode_custom_type(encoder, k)),
            Box::new(dump_mode_custom_type(encoder, v)),
        ),
        ModeCustomType::Plist(k, v) => DumpModeCustomType::Plist(
            Box::new(dump_mode_custom_type(encoder, k)),
            Box::new(dump_mode_custom_type(encoder, v)),
        ),
        ModeCustomType::Color => DumpModeCustomType::Color,
        ModeCustomType::Face => DumpModeCustomType::Face,
        ModeCustomType::File => DumpModeCustomType::File,
        ModeCustomType::Directory => DumpModeCustomType::Directory,
        ModeCustomType::Function => DumpModeCustomType::Function,
        ModeCustomType::Variable => DumpModeCustomType::Variable,
        ModeCustomType::Hook => DumpModeCustomType::Hook,
        ModeCustomType::Coding => DumpModeCustomType::Coding,
    }
}

pub(crate) fn dump_mode_registry(encoder: &mut DumpEncoder, mr: &ModeRegistry) -> DumpModeRegistry {
    DumpModeRegistry {
        major_modes: OrderedDumpEntries::by_key(mr.dump_major_modes(), |entry| entry.0.to_raw())
            .into_iter()
            .map(|(k, m)| {
                (
                    dump_sym_id(*k),
                    DumpMajorMode {
                        pretty_name: dump_lisp_string(&m.pretty_name),
                        parent: encoder.dump_opt_value(&m.parent),
                        mode_hook: encoder.dump_value(&m.mode_hook),
                        keymap_name: encoder.dump_opt_value(&m.keymap_name),
                        syntax_table_name: encoder.dump_opt_value(&m.syntax_table_name),
                        abbrev_table_name: encoder.dump_opt_value(&m.abbrev_table_name),
                        font_lock: m.font_lock.as_ref().map(dump_font_lock_defaults),
                        body: encoder.dump_opt_value(&m.body),
                    },
                )
            })
            .collect(),
        minor_modes: OrderedDumpEntries::by_key(mr.dump_minor_modes(), |entry| entry.0.to_raw())
            .into_iter()
            .map(|(k, m)| {
                (
                    dump_sym_id(*k),
                    DumpMinorMode {
                        lighter: m.lighter.as_ref().map(dump_lisp_string),
                        keymap_name: encoder.dump_opt_value(&m.keymap_name),
                        global: m.global,
                        body: encoder.dump_opt_value(&m.body),
                    },
                )
            })
            .collect(),
        buffer_major_modes: OrderedDumpEntries::by_key(mr.dump_buffer_major_modes(), |entry| {
            *entry.0
        })
        .into_iter()
        .map(|(k, v)| (*k, encoder.dump_value(v)))
        .collect(),
        buffer_minor_modes: OrderedDumpEntries::by_key(mr.dump_buffer_minor_modes(), |entry| {
            *entry.0
        })
        .into_iter()
        .map(|(k, v)| {
            (
                *k,
                v.iter().map(|value| encoder.dump_value(value)).collect(),
            )
        })
        .collect(),
        global_minor_modes: mr
            .dump_global_minor_modes()
            .iter()
            .map(|value| encoder.dump_value(value))
            .collect(),
        auto_mode_alist: Vec::new(),
        auto_mode_alist_lisp: mr
            .dump_auto_mode_alist()
            .iter()
            .map(|(pattern, value)| (dump_lisp_string(pattern), encoder.dump_value(value)))
            .collect(),
        custom_variables: OrderedDumpEntries::by_key(mr.dump_custom_variables(), |entry| {
            entry.0.to_raw()
        })
        .into_iter()
        .map(|(k, cv)| {
            (
                dump_sym_id(*k),
                DumpModeCustomVariable {
                    default_value: encoder.dump_value(&cv.default_value),
                    doc: cv.doc.as_ref().map(dump_lisp_string),
                    custom_type: dump_mode_custom_type(encoder, &cv.type_),
                    group: encoder.dump_opt_value(&cv.group),
                    set_function: encoder.dump_opt_value(&cv.set_function),
                    get_function: encoder.dump_opt_value(&cv.get_function),
                    tag: cv.tag.as_ref().map(dump_lisp_string),
                },
            )
        })
        .collect(),
        custom_groups: OrderedDumpEntries::by_key(mr.dump_custom_groups(), |entry| {
            entry.0.to_raw()
        })
        .into_iter()
        .map(|(k, g)| {
            (
                dump_sym_id(*k),
                DumpModeCustomGroup {
                    doc: g.doc.as_ref().map(dump_lisp_string),
                    parent: encoder.dump_opt_value(&g.parent),
                    members: g
                        .members
                        .iter()
                        .map(|value| encoder.dump_value(value))
                        .collect(),
                },
            )
        })
        .collect(),
        fundamental_mode: encoder.dump_value(&mr.dump_fundamental_mode()),
    }
}

fn dump_bootstrap_recipe(recipe: coding::BootstrapCodecRecipe) -> DumpBootstrapCodecRecipe {
    let bom = |bom| match bom {
        coding::CodecBom::Without => DumpCodecBom::Without,
        coding::CodecBom::Declared => DumpCodecBom::Declared,
        coding::CodecBom::Auto => DumpCodecBom::Auto,
    };
    match recipe {
        coding::BootstrapCodecRecipe::Utf8 { bom: value } => {
            DumpBootstrapCodecRecipe::Utf8 { bom: bom(value) }
        }
        coding::BootstrapCodecRecipe::Utf16 { endian, bom: value } => {
            DumpBootstrapCodecRecipe::Utf16 {
                endian: match endian {
                    coding::CodecEndian::Big => DumpCodecEndian::Big,
                    coding::CodecEndian::Little => DumpCodecEndian::Little,
                },
                bom: bom(value),
            }
        }
        coding::BootstrapCodecRecipe::RawText => DumpBootstrapCodecRecipe::RawText,
        coding::BootstrapCodecRecipe::RawTextMultibyte => {
            DumpBootstrapCodecRecipe::RawTextMultibyte
        }
        coding::BootstrapCodecRecipe::EmacsMule => DumpBootstrapCodecRecipe::EmacsMule,
        coding::BootstrapCodecRecipe::SingleByte(value) => {
            DumpBootstrapCodecRecipe::SingleByte(match value {
                coding::SingleByteCodec::Iso8859_1 => DumpSingleByteCodec::Iso8859_1,
                coding::SingleByteCodec::Iso8859_9 => DumpSingleByteCodec::Iso8859_9,
                coding::SingleByteCodec::Iso8859_15 => DumpSingleByteCodec::Iso8859_15,
            })
        }
        coding::BootstrapCodecRecipe::Ascii => DumpBootstrapCodecRecipe::Ascii,
        coding::BootstrapCodecRecipe::EncodingRs {
            encoding,
            source_charset,
        } => DumpBootstrapCodecRecipe::EncodingRs {
            canonical_label: encoding.name().to_owned(),
            source_charset: source_charset.map(dump_sym_id),
        },
    }
}

pub(crate) fn dump_coding_system_manager(
    encoder: &mut DumpEncoder,
    csm: &CodingSystemManager,
) -> DumpCodingSystemManager {
    // Snapshot indices are freshly assigned in creation order, independent of
    // reclaimed/reused registry slots. No runtime slot/generation crosses wire.
    let snapshot = csm.registry_snapshot();
    DumpCodingSystemManager {
        attrs: snapshot
            .attrs
            .iter()
            .map(|attrs| DumpCodingAttrs {
                base_name_sym: dump_sym_id(attrs.base_name),
                coding_type_sym: dump_sym_id(attrs.coding_type),
                mnemonic: attrs.mnemonic.code(),
                ascii_compatible_p: attrs.ascii_compatible_p,
                charset_list_syms: attrs
                    .charset_list
                    .iter()
                    .copied()
                    .map(dump_sym_id)
                    .collect(),
                post_read_conversion_sym: attrs.post_read_conversion.map(dump_sym_id),
                pre_write_conversion_sym: attrs.pre_write_conversion.map(dump_sym_id),
                default_char: attrs.default_char,
                for_unibyte: attrs.for_unibyte,
                properties_syms: OrderedDumpEntries::by_key(&attrs.properties, |entry| {
                    entry.0.to_raw()
                })
                .into_iter()
                .map(|(key, value)| (dump_sym_id(*key), encoder.dump_value(value)))
                .collect(),
                int_properties: OrderedDumpEntries::by_key(&attrs.int_properties, |entry| *entry.0)
                    .into_iter()
                    .map(|(key, value)| (*key, encoder.dump_value(value)))
                    .collect(),
                bootstrap_recipe: attrs.bootstrap_recipe.map(dump_bootstrap_recipe),
            })
            .collect(),
        specs: snapshot
            .specs
            .iter()
            .map(|spec| DumpCodingSpec {
                attrs: u32::try_from(spec.attrs_index)
                    .expect("coding snapshot attrs index exceeds wire range"),
                eol: match spec.eol {
                    coding::RegisteredEol::Fixed(value) => DumpRegisteredEol::Fixed(match value {
                        coding::FixedEol::Unix => DumpFixedEol::Unix,
                        coding::FixedEol::Dos => DumpFixedEol::Dos,
                        coding::FixedEol::Mac => DumpFixedEol::Mac,
                    }),
                    coding::RegisteredEol::Subsidiaries(names) => {
                        DumpRegisteredEol::Subsidiaries(names.map(dump_sym_id))
                    }
                },
                aliases: match &spec.aliases {
                    coding::AliasList::Pending(names) => {
                        DumpAliasList::Pending(names.iter().copied().map(dump_sym_id).collect())
                    }
                    // The SAME encoder already handling Lisp-held references is
                    // decisive: this is an object reference, never a rebuilt list.
                    coding::AliasList::Materialized(value) => {
                        DumpAliasList::Materialized(encoder.dump_value(value))
                    }
                },
            })
            .collect(),
        bindings: snapshot
            .bindings
            .iter()
            .map(|(name, spec)| {
                (
                    dump_sym_id(*name),
                    u32::try_from(*spec).expect("coding snapshot spec index exceeds wire range"),
                )
            })
            .collect(),
        definition_order_syms: snapshot
            .definition_order
            .into_iter()
            .map(dump_sym_id)
            .collect(),
        priority_syms: snapshot.priority.into_iter().map(dump_sym_id).collect(),
        keyboard_coding_sym: snapshot.keyboard_coding.map(dump_sym_id),
        terminal_coding_sym: snapshot.terminal_coding.map(dump_sym_id),
        sjis_coding_sym: snapshot.sjis_coding.map(dump_sym_id),
        big5_coding_sym: snapshot.big5_coding.map(dump_sym_id),
    }
}

pub(crate) fn dump_charset_registry(encoder: &mut DumpEncoder) -> DumpCharsetRegistry {
    let snapshot = snapshot_charset_registry();
    DumpCharsetRegistry {
        charsets: snapshot
            .charsets
            .into_iter()
            .map(|info| DumpCharsetInfo {
                id: info.id,
                name_sym: Some(dump_sym_id(info.name)),
                name: None,
                dimension: info.dimension,
                code_space: info.code_space,
                min_code: info.min_code,
                max_code: info.max_code,
                iso_final_char: info.iso_final_char,
                iso_revision: info.iso_revision,
                emacs_mule_id: info.emacs_mule_id,
                ascii_compatible_p: info.ascii_compatible_p,
                supplementary_p: info.supplementary_p,
                unified_p: info.unified_p,
                invalid_code: info.invalid_code,
                unify_map: encoder.dump_value(&info.unify_map),
                method: match info.method {
                    CharsetMethodSnapshot::Offset(offset) => DumpCharsetMethod::Offset(offset),
                    CharsetMethodSnapshot::Map(map_name) => DumpCharsetMethod::Map(map_name),
                    CharsetMethodSnapshot::Subset(subset) => {
                        DumpCharsetMethod::Subset(DumpCharsetSubsetSpec {
                            parent_sym: Some(dump_sym_id(subset.parent)),
                            parent: None,
                            parent_min_code: subset.parent_min_code,
                            parent_max_code: subset.parent_max_code,
                            offset: subset.offset,
                        })
                    }
                    CharsetMethodSnapshot::Superset(members) => DumpCharsetMethod::SupersetSyms(
                        members
                            .into_iter()
                            .map(|(name, offset)| (dump_sym_id(name), offset))
                            .collect(),
                    ),
                },
                plist_syms: info
                    .plist
                    .into_iter()
                    .map(|(key, value)| (dump_sym_id(key), encoder.dump_value(&value)))
                    .collect(),
                plist: Vec::new(),
            })
            .collect(),
        priority_syms: snapshot.priority.into_iter().map(dump_sym_id).collect(),
        priority: Vec::new(),
        emacs_mule_order_syms: Some(
            snapshot
                .emacs_mule_order
                .into_iter()
                .map(dump_sym_id)
                .collect(),
        ),
        emacs_mule_tables: (
            snapshot
                .emacs_mule_tables
                .0
                .into_iter()
                .map(|name| name.map(dump_sym_id))
                .collect(),
            snapshot.emacs_mule_tables.1.to_vec(),
        ),
        priority_identity_syms: snapshot
            .priority_identities
            .map(|names| names.into_iter().map(dump_sym_id).collect()),
        alias_syms: snapshot.aliases.map(|aliases| {
            aliases
                .into_iter()
                .map(|(alias, target)| (dump_sym_id(alias), dump_sym_id(target)))
                .collect()
        }),
        iso_designation_syms: snapshot.iso_designations.map(|entries| {
            entries
                .into_iter()
                .map(|(key, name)| (key, dump_sym_id(name)))
                .collect()
        }),
        published_names: snapshot.published_names.map(|names| {
            names
                .into_iter()
                .map(|(identity, published)| (dump_sym_id(identity), dump_sym_id(published)))
                .collect()
        }),
        binding_slots: snapshot.binding_slots.map(|records| {
            records
                .into_iter()
                .map(|(name, identity, slot)| (dump_sym_id(name), dump_sym_id(identity), slot))
                .collect()
        }),
        plist_slots: snapshot.plist_slots.map(|slots| {
            slots
                .into_iter()
                .map(|slot| {
                    slot.map(|pairs| {
                        pairs
                            .into_iter()
                            .map(|(key, value)| (dump_sym_id(key), encoder.dump_value(&value)))
                            .collect()
                    })
                })
                .collect()
        }),
        // Version 6 writes the member list and the cached plist objects even
        // when both are empty. An absent trailer would make an old reader
        // derive membership from the current ISO final.
        iso2022_members: Some(
            snapshot
                .iso2022_members
                .unwrap_or_default()
                .into_iter()
                .map(dump_sym_id)
                .collect(),
        ),
        plist_lisp: Some(
            snapshot
                .plist_lisp
                .unwrap_or_default()
                .into_iter()
                .map(|slot| slot.map(|value| encoder.dump_value(&value)))
                .collect(),
        ),
        next_id: snapshot.next_id,
    }
}

fn dump_font_width(width: &FontWidth) -> DumpFontWidth {
    match width {
        FontWidth::UltraCondensed => DumpFontWidth::UltraCondensed,
        FontWidth::ExtraCondensed => DumpFontWidth::ExtraCondensed,
        FontWidth::Condensed => DumpFontWidth::Condensed,
        FontWidth::SemiCondensed => DumpFontWidth::SemiCondensed,
        FontWidth::Normal => DumpFontWidth::Normal,
        FontWidth::SemiExpanded => DumpFontWidth::SemiExpanded,
        FontWidth::Expanded => DumpFontWidth::Expanded,
        FontWidth::ExtraExpanded => DumpFontWidth::ExtraExpanded,
        FontWidth::UltraExpanded => DumpFontWidth::UltraExpanded,
    }
}

fn dump_stored_otf_spec(spec: StoredOtfSpec) -> DumpStoredOtfSpec {
    let (langsys, langsys_unmatchable) = match spec.langsys {
        StoredOtfLangsys::Default => (None, false),
        StoredOtfLangsys::Named(langsys) => (Some(langsys), false),
        StoredOtfLangsys::Unmatchable => (None, true),
    };
    DumpStoredOtfSpec {
        script: spec.script,
        langsys,
        langsys_unmatchable,
        gsub: spec.gsub.map(dump_stored_otf_features),
        gpos: spec.gpos.map(dump_stored_otf_features),
    }
}

fn dump_stored_otf_features(features: StoredOtfFeatures) -> DumpStoredOtfFeatures {
    DumpStoredOtfFeatures {
        required: features.required,
        forbidden: features.forbidden,
    }
}

fn load_stored_otf_spec(spec: &DumpStoredOtfSpec) -> StoredOtfSpec {
    StoredOtfSpec {
        script: spec.script.clone(),
        langsys: if spec.langsys_unmatchable {
            StoredOtfLangsys::Unmatchable
        } else {
            spec.langsys
                .clone()
                .map(StoredOtfLangsys::Named)
                .unwrap_or_default()
        },
        gsub: spec.gsub.as_ref().map(load_stored_otf_features),
        gpos: spec.gpos.as_ref().map(load_stored_otf_features),
    }
}

fn load_stored_otf_features(features: &DumpStoredOtfFeatures) -> StoredOtfFeatures {
    StoredOtfFeatures {
        required: features.required.clone(),
        forbidden: features.forbidden.clone(),
    }
}

fn dump_font_repertory(repertory: FontRepertory) -> DumpFontRepertory {
    match repertory {
        FontRepertory::Charset(name) => DumpFontRepertory::CharsetSym(dump_sym_id(name)),
        FontRepertory::CharTableRanges(ranges) => DumpFontRepertory::CharTableRanges(ranges),
    }
}

fn dump_stored_font_size(size: StoredFontSize) -> DumpStoredFontSize {
    match size {
        StoredFontSize::Pixels(px) => DumpStoredFontSize::Pixels(px),
        StoredFontSize::Points { bits, dpi } => DumpStoredFontSize::Points { bits, dpi },
    }
}

fn load_stored_font_size(size: DumpStoredFontSize) -> StoredFontSize {
    match size {
        DumpStoredFontSize::Pixels(px) => StoredFontSize::Pixels(px),
        DumpStoredFontSize::Points { bits, dpi } => StoredFontSize::Points { bits, dpi },
    }
}

fn dump_stored_font_spec(spec: StoredFontSpec) -> DumpStoredFontSpec {
    DumpStoredFontSpec {
        family_sym: spec.family.map(dump_sym_id),
        family: None,
        registry_sym: spec.registry.map(dump_sym_id),
        registry: None,
        lang_sym: spec.lang.map(dump_sym_id),
        lang: None,
        weight: spec.weight.map(FontWeight::dump_code),
        slant: spec.slant.map(|slant| dump_font_slant(&slant)),
        width: spec.width.map(|width| dump_font_width(&width)),
        otf: spec.otf.map(dump_stored_otf_spec),
        size: spec.size.map(dump_stored_font_size),
        definition: spec
            .definition
            .map(|definition| DumpFontDefinitionMetadata {
                name: dump_sym_id(definition.name),
                encoding: dump_sym_id(definition.encoding),
                repertory: definition.repertory.map(dump_font_repertory),
            }),
        ascii_match: dump_stored_font_match_props(spec.ascii_match),
    }
}

fn dump_stored_font_match_props(props: StoredFontMatchProps) -> DumpStoredFontMatchProps {
    DumpStoredFontMatchProps {
        foundry: props.foundry.map(dump_sym_id),
        adstyle: props.adstyle.map(dump_sym_id),
        script: props.script.map(|script| DumpStoredFontScript {
            name: dump_sym_id(script.name),
            representative: match script.representative {
                ScriptRepresentativeChars::Unconstrained => {
                    DumpScriptRepresentativeChars::Unconstrained
                }
                ScriptRepresentativeChars::All(chars) => DumpScriptRepresentativeChars::All(chars),
                ScriptRepresentativeChars::Any(chars) => DumpScriptRepresentativeChars::Any(chars),
            },
        }),
    }
}

fn load_stored_font_match_props(props: &DumpStoredFontMatchProps) -> StoredFontMatchProps {
    StoredFontMatchProps {
        foundry: props.foundry.as_ref().map(load_sym_id),
        adstyle: props.adstyle.as_ref().map(load_sym_id),
        script: props.script.as_ref().map(|script| StoredFontScript {
            name: load_sym_id(&script.name),
            representative: match &script.representative {
                DumpScriptRepresentativeChars::Unconstrained => {
                    ScriptRepresentativeChars::Unconstrained
                }
                DumpScriptRepresentativeChars::All(chars) => {
                    ScriptRepresentativeChars::All(chars.clone())
                }
                DumpScriptRepresentativeChars::Any(chars) => {
                    ScriptRepresentativeChars::Any(chars.clone())
                }
            },
        }),
    }
}

fn dump_font_spec_entry(entry: FontSpecEntry) -> DumpFontSpecEntry {
    match entry {
        FontSpecEntry::Font(spec) => DumpFontSpecEntry::Font(dump_stored_font_spec(spec)),
        FontSpecEntry::ExplicitNone => DumpFontSpecEntry::ExplicitNone,
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn dump_fontset_registry() -> DumpFontsetRegistry {
    let snapshot = crate::emacs_core::eval::lifecycle::fontset_registry_snapshot();
    DumpFontsetRegistry {
        ordered_names_lisp: snapshot
            .ordered_names
            .iter()
            .map(dump_lisp_string)
            .collect(),
        alias_to_name_lisp: snapshot
            .alias_to_name
            .iter()
            .map(|(alias, name)| (dump_lisp_string(alias), dump_lisp_string(name)))
            .collect(),
        fontsets_lisp: snapshot
            .fontsets
            .iter()
            .map(|(name, data)| {
                (
                    dump_lisp_string(name),
                    DumpFontsetData {
                        ranges: data
                            .ranges
                            .iter()
                            .map(|range| DumpFontsetRangeEntry {
                                from: range.from,
                                to: range.to,
                                entries: range
                                    .entries
                                    .iter()
                                    .cloned()
                                    .map(dump_font_spec_entry)
                                    .collect(),
                            })
                            .collect(),
                        fallback: data.fallback.as_ref().map(|entries| {
                            entries.iter().cloned().map(dump_font_spec_entry).collect()
                        }),
                        ascii: data.ascii.as_ref().map(dump_lisp_string),
                    },
                )
            })
            .collect(),
        ordered_names: Vec::new(),
        alias_to_name: Vec::new(),
        fontsets: Vec::new(),
        generation: snapshot.generation,
    }
}

fn dump_color(c: &Color) -> DumpColor {
    DumpColor {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

fn dump_font_slant(s: &FontSlant) -> DumpFontSlant {
    match s {
        FontSlant::Normal => DumpFontSlant::Normal,
        FontSlant::Italic => DumpFontSlant::Italic,
        FontSlant::Oblique => DumpFontSlant::Oblique,
        FontSlant::ReverseItalic => DumpFontSlant::ReverseItalic,
        FontSlant::ReverseOblique => DumpFontSlant::ReverseOblique,
    }
}

fn dump_underline_style(s: &UnderlineStyle) -> DumpUnderlineStyle {
    match s {
        UnderlineStyle::Line => DumpUnderlineStyle::Line,
        UnderlineStyle::Wave => DumpUnderlineStyle::Wave,
        UnderlineStyle::Dots => DumpUnderlineStyle::Dot,
        UnderlineStyle::Dashes => DumpUnderlineStyle::Dash,
        UnderlineStyle::DoubleLine => DumpUnderlineStyle::DoubleLine,
    }
}

fn dump_box_style(s: &BoxStyle) -> DumpBoxStyle {
    match s {
        BoxStyle::Simple => DumpBoxStyle::Simple,
        BoxStyle::Flat => DumpBoxStyle::Flat,
        BoxStyle::Raised => DumpBoxStyle::Raised,
        BoxStyle::Pressed => DumpBoxStyle::Pressed,
    }
}

fn dump_face_height(h: &FaceHeight) -> DumpFaceHeight {
    match h {
        FaceHeight::Absolute(n) => DumpFaceHeight::Absolute(*n),
        FaceHeight::Relative(f) => DumpFaceHeight::Relative(*f),
    }
}

fn dump_face(encoder: &mut DumpEncoder, f: &Face) -> DumpFace {
    DumpFace {
        foreground: f.foreground.map(|c| dump_color(&c)),
        background: f.background.map(|c| dump_color(&c)),
        family_value: f.family.as_ref().map(|value| encoder.dump_value(value)),
        family: None,
        foundry_value: f.foundry.as_ref().map(|value| encoder.dump_value(value)),
        foundry: None,
        fontset_value: f.fontset.as_ref().map(|value| encoder.dump_value(value)),
        height: f.height.as_ref().map(dump_face_height),
        weight: f.weight.map(FontWeight::dump_code),
        slant: f.slant.as_ref().map(dump_font_slant),
        underline_disabled: matches!(&f.underline, FaceDecoration::Disabled),
        underline: f.underline.enabled().map(|u| DumpUnderline {
            style: dump_underline_style(&u.style),
            color: u.color.map(|c| dump_color(&c)),
            position: match u.position {
                UnderlinePosition::FontMetric => None,
                UnderlinePosition::DescentLine { pixels_above } => {
                    Some(i32::try_from(pixels_above).unwrap_or(i32::MAX))
                }
            },
        }),
        overline: f.overline,
        strike_through: f.strike_through,
        box_disabled: matches!(&f.box_border, FaceDecoration::Disabled),
        box_border: f.box_border.enabled().map(|b| DumpBoxBorder {
            color: b.color.map(|c| dump_color(&c)),
            width: b.width,
            vertical_width: b.vertical_width,
            style: dump_box_style(&b.style),
        }),
        inverse_video: f.inverse_video,
        stipple_value: f.stipple.as_ref().map(|value| encoder.dump_value(value)),
        stipple: None,
        extend: f.extend,
        // Legacy dump schema: flatten the face_ref into a symbol list.
        // A symbol becomes a one-element list; a list of symbols is
        // preserved; plists and nested refs are dropped (a later schema
        // revision should store the raw face_ref with full fidelity).
        inherit_syms: match f.inherit {
            None => Vec::new(),
            Some(v) => {
                if let Some(id) = v.as_bare_symbol_id() {
                    vec![dump_sym_id(id)]
                } else {
                    neovm_value::value::list_to_vec(&v)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|entry| entry.as_bare_symbol_id().map(dump_sym_id))
                                .collect()
                        })
                        .unwrap_or_default()
                }
            }
        },
        inherit: Vec::new(),
        overstrike: f.overstrike,
        doc_value: f.doc.as_ref().map(|value| encoder.dump_value(value)),
        doc: None,
    }
}

pub(crate) fn dump_face_table(encoder: &mut DumpEncoder, ft: &FaceTable) -> DumpFaceTable {
    DumpFaceTable {
        face_ids: OrderedDumpEntries::by_key(ft.dump_faces_by_sym_id(), |entry| entry.0.to_raw())
            .into_iter()
            .map(|(id, f)| (dump_sym_id(id), dump_face(encoder, &f)))
            .collect(),
        faces: Vec::new(),
    }
}

pub(crate) fn dump_rectangle(r: &RectangleState) -> DumpRectangleState {
    DumpRectangleState {
        killed: r.killed.iter().map(dump_lisp_string).collect(),
    }
}

pub(crate) fn dump_kmacro(encoder: &mut DumpEncoder, km: &KmacroManager) -> DumpKmacroManager {
    DumpKmacroManager {
        // Live recording/playback state is keyboard-runtime owned and is not
        // persisted in fresh dumps. Keep the fields for backward-compatible
        // decoding of older pdumps only.
        current_macro: Vec::new(),
        last_macro: None,
        macro_ring: km
            .macro_ring
            .iter()
            .map(|m| m.iter().map(|value| encoder.dump_value(value)).collect())
            .collect(),
        counter: km.counter,
        counter_format_lisp: Some(dump_lisp_string(&km.counter_format)),
        counter_format: None,
    }
}

pub(crate) fn dump_register_manager(
    encoder: &mut DumpEncoder,
    rm: &RegisterManager,
) -> DumpRegisterManager {
    DumpRegisterManager {
        registers: OrderedDumpEntries::by_key(rm.dump_registers(), |entry| *entry.0)
            .into_iter()
            .map(|(c, r)| {
                (
                    *c,
                    match r {
                        RegisterContent::Text(s) => DumpRegisterContent::Text {
                            data: s.as_bytes().to_vec(),
                            size: s.schars(),
                            size_byte: s.size_byte(),
                        },
                        RegisterContent::Number(n) => DumpRegisterContent::Number(*n),
                        RegisterContent::Marker(v) => {
                            DumpRegisterContent::Marker(encoder.dump_value(v))
                        }
                        RegisterContent::Rectangle(lines) => DumpRegisterContent::Rectangle(
                            lines.iter().map(dump_lisp_string).collect(),
                        ),
                        RegisterContent::FrameConfig(v) => {
                            DumpRegisterContent::FrameConfig(encoder.dump_value(v))
                        }
                        RegisterContent::File(s) => DumpRegisterContent::File(dump_lisp_string(s)),
                        RegisterContent::KbdMacro(keys) => DumpRegisterContent::KbdMacro(
                            keys.iter().map(|value| encoder.dump_value(value)).collect(),
                        ),
                    },
                )
            })
            .collect(),
    }
}

pub(crate) fn dump_bookmark_manager(bm: &BookmarkManager) -> DumpBookmarkManager {
    DumpBookmarkManager {
        bookmarks_lisp: OrderedDumpEntries::by(bm.dump_bookmarks(), |left, right| {
            dump_string_key_cmp(left.0.as_lisp_string(), right.0.as_lisp_string())
        })
        .into_iter()
        .map(|(k, b)| {
            (
                dump_lisp_string(k.as_lisp_string()),
                DumpBookmark {
                    name: dump_lisp_string(&b.name),
                    filename: b.filename.as_ref().map(dump_lisp_string),
                    position: b.position.as_i64().max(1) as usize,
                    front_context: b.front_context.as_ref().map(dump_lisp_string),
                    rear_context: b.rear_context.as_ref().map(dump_lisp_string),
                    annotation: b.annotation.as_ref().map(dump_lisp_string),
                    handler: b.handler.as_ref().map(dump_lisp_string),
                },
            )
        })
        .collect(),
        bookmarks: Vec::new(),
        recent: bm.dump_recent().iter().map(dump_lisp_string).collect(),
    }
}

pub(crate) fn dump_abbrev_manager(am: &AbbrevManager) -> DumpAbbrevManager {
    DumpAbbrevManager {
        tables_syms: OrderedDumpEntries::by_key(am.dump_tables(), |entry| entry.0.to_raw())
            .into_iter()
            .map(|(sym, t)| {
                (
                    dump_sym_id(*sym),
                    DumpAbbrevTable {
                        name: dump_lisp_string(&t.name),
                        abbrevs: OrderedDumpEntries::by(&t.abbrevs, |left, right| {
                            dump_string_key_cmp(left.0, right.0)
                        })
                        .into_iter()
                        .map(|(k, a)| {
                            (
                                dump_lisp_string(k),
                                DumpAbbrev {
                                    expansion: dump_lisp_string(&a.expansion),
                                    hook: a.hook.as_ref().map(dump_lisp_string),
                                    count: a.count,
                                    system: a.system,
                                },
                            )
                        })
                        .collect(),
                        parent: t.parent.as_ref().map(dump_lisp_string),
                        case_fixed: t.case_fixed,
                        enable_quoting: t.enable_quoting,
                    },
                )
            })
            .collect(),
        tables: Vec::new(),
        global_table_sym: Some(dump_sym_id(am.dump_global_table_sym())),
        global_table_name: dump_lisp_string(&am.global_table_name()),
        abbrev_mode: am.dump_abbrev_mode(),
    }
}

pub(crate) fn dump_interactive_registry(
    encoder: &mut DumpEncoder,
    ir: &InteractiveRegistry,
) -> DumpInteractiveRegistry {
    DumpInteractiveRegistry {
        specs: OrderedDumpEntries::by_key(ir.dump_specs(), |entry| entry.0.to_raw())
            .into_iter()
            .map(|(k, s)| {
                (
                    dump_sym_id(*k),
                    DumpInteractiveSpec {
                        spec: encoder.dump_value(&s.spec),
                    },
                )
            })
            .collect(),
    }
}

pub(crate) fn dump_watcher_list(
    encoder: &mut DumpEncoder,
    wl: &VariableWatcherList,
) -> DumpVariableWatcherList {
    DumpVariableWatcherList {
        watchers: OrderedDumpEntries::by_key(wl.dump_watchers(), |entry| entry.0.to_raw())
            .into_iter()
            .map(|(k, watchers)| {
                (
                    dump_sym_id(*k),
                    watchers
                        .iter()
                        .map(|w| encoder.dump_value(&w.callback))
                        .collect(),
                )
            })
            .collect(),
    }
}

// --- Top-level dump ---

/// Snapshot a live evaluator without resetting its process-local history.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn dump_evaluator(eval: &Context) -> DumpContextState {
    dump_evaluator_for_session(eval, DumpSession::LiveSnapshot)
}

/// Build a restart image with fresh GC statistics, preserving the live source.
pub(crate) fn dump_evaluator_for_restart(eval: &Context) -> DumpContextState {
    dump_evaluator_for_session(eval, DumpSession::restart_image())
}

fn dump_evaluator_for_session(eval: &Context, session: DumpSession) -> DumpContextState {
    let mut encoder = DumpEncoder::new();
    // Assign marker dump ids before anything is serialized: the obarray is
    // dumped ahead of the buffers and may already reference marker values.
    encoder.assign_chain_marker_ids(&eval.edit.buffers);

    let dump = DumpContextState {
        symbol_table: dump_symbol_table(),
        tagged_heap: DumpTaggedHeap {
            objects: Vec::new(),
            mapped_cons: Vec::new(),
            mapped_floats: Vec::new(),
            mapped_strings: Vec::new(),
            mapped_veclikes: Vec::new(),
            mapped_slots: Vec::new(),
        },
        obarray: dump_obarray(&mut encoder, eval, session),
        dynamic: Vec::new(),
        lexenv: encoder.dump_value(&eval.lexenv),
        features: eval.features.iter().copied().map(dump_sym_id).collect(),
        // The image keeps both stacks oldest first.
        require_stack: eval
            .require_stack
            .to_oldest_first()
            .into_iter()
            .map(dump_sym_id)
            .collect(),
        loads_in_progress: eval
            .loads_in_progress
            .to_oldest_first()
            .iter()
            .map(dump_lisp_string)
            .collect(),
        buffers: dump_buffer_manager(&mut encoder, &eval.edit.buffers),
        autoloads: dump_autoload_manager(&mut encoder, &eval.autoloads),
        custom: dump_custom_manager(&eval.custom),
        modes: dump_mode_registry(&mut encoder, &eval.modes),
        coding_systems: dump_coding_system_manager(&mut encoder, &eval.coding_systems),
        charset_registry: dump_charset_registry(&mut encoder),
        fontset_registry: dump_fontset_registry(),
        face_table: dump_face_table(&mut encoder, &eval.face_table),
        abbrevs: dump_abbrev_manager(&eval.abbrevs),
        interactive: dump_interactive_registry(&mut encoder, &eval.interactive),
        rectangle: dump_rectangle(&eval.rectangle),
        standard_syntax_table: encoder.dump_value(&eval.standard_syntax_table),
        syntax_code_objects: encoder.dump_value(&eval.syntax_code_objects),
        standard_category_table: encoder.dump_value(&eval.standard_category_table),
        current_local_map: encoder.dump_value(&eval.current_local_map),
        current_global_map: encoder.dump_value(&eval.current_global_map()),
        kmacro: dump_kmacro(&mut encoder, &eval.kmacro),
        registers: dump_register_manager(&mut encoder, &eval.registers),
        bookmarks: dump_bookmark_manager(&eval.bookmarks),
        watchers: dump_watcher_list(&mut encoder, &eval.watchers),
    };

    let tagged_heap = encoder.finalize();

    DumpContextState {
        tagged_heap,
        ..dump
    }
}

// ===========================================================================
// Load direction: Dump → Runtime
// ===========================================================================

// --- Primitives ---

pub(crate) fn load_sym_id(id: &DumpSymId) -> SymId {
    // Dump symbol slots are local to the serialized interner ordering. They
    // must be translated back into the current process interner before any
    // runtime value or object can safely refer to them.
    PDUMP_LOAD_SYM_REMAP.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|remap| remap.get(id.0 as usize))
            .copied()
            .unwrap_or_else(|| panic!("pdump symbol slot {} should have a runtime remap", id.0))
    })
}

pub(crate) fn load_name_id(id: &DumpNameId) -> NameId {
    PDUMP_LOAD_NAME_REMAP.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|remap| remap.get(id.0 as usize))
            .copied()
            .unwrap_or_else(|| panic!("pdump name slot {} should have a runtime remap", id.0))
    })
}

// --- Op ---

// --- Lambda / ByteCode ---

fn load_lambda_params_owned(p: DumpLambdaParams) -> LambdaParams {
    LambdaParams {
        required: p.required.into_iter().map(|s| load_sym_id(&s)).collect(),
        optional: p.optional.into_iter().map(|s| load_sym_id(&s)).collect(),
        rest: p.rest.map(|s| load_sym_id(&s)),
    }
}

fn load_bytecode_owned(
    decoder: &mut LoadDecoder,
    bc: DumpByteCodeFunction,
    mapped_constants: Option<LispValueVec>,
) -> Result<ByteCodeFunction, DumpError> {
    let (ops, gnu_bytecode_bytes) = match bc.instructions {
        DumpByteCodeInstructions::Decoded(ops) => (ops, None),
        DumpByteCodeInstructions::Gnu(data) => {
            let bytes = match data {
                DumpByteData::Owned(bytes) => {
                    neovm_value::tagged::header::LispByteVec::owned(bytes)
                }
                // The span points into the retained dump image; aliasing it
                // skips one Vec alloc + copy per dumped function.
                DumpByteData::Mapped(_) => {
                    let mapped_heap = decoder.state.mapped_heap.ok_or_else(|| {
                        DumpError::ImageFormatError(
                            "mapped gnu bytecode span without a heap image".into(),
                        )
                    })?;
                    let bytes = mapped_heap.bytes(&data)?;
                    unsafe {
                        neovm_value::tagged::header::LispByteVec::mapped(bytes.ptr, bytes.len)
                    }
                }
                DumpByteData::StaticRoData { .. } => {
                    return Err(DumpError::ImageFormatError(
                        "gnu bytecode bytes cannot come from static rodata".into(),
                    ));
                }
            };
            (Vec::new(), Some(bytes))
        }
    };
    let original_arglist = bc.arglist.map(|value| decoder.load_value_owned(value));
    let params = match bc.params {
        DumpFunctionParams::Stack(raw) => {
            if !(Value::MOST_NEGATIVE_FIXNUM..=Value::MOST_POSITIVE_FIXNUM).contains(&raw) {
                return Err(DumpError::BytecodeParameterShape);
            }
            if original_arglist.is_some_and(|arglist| arglist.as_fixnum() != Some(raw)) {
                return Err(DumpError::BytecodeParameterShape);
            }
            FunctionParams::Stack(raw.into())
        }
        DumpFunctionParams::Dynamic => {
            match FunctionParams::try_from(
                original_arglist.ok_or(DumpError::BytecodeParameterShape)?,
            ) {
                Ok(FunctionParams::Dynamic(params)) => FunctionParams::Dynamic(params),
                Ok(FunctionParams::Stack(_) | FunctionParams::Named(_)) | Err(_) => {
                    return Err(DumpError::BytecodeParameterShape);
                }
            }
        }
        DumpFunctionParams::Named(params) => {
            FunctionParams::Named(load_lambda_params_owned(params))
        }
    };
    let arglist = original_arglist.unwrap_or_else(|| match &params {
        FunctionParams::Stack(template) => Value::fixnum(template.raw()),
        FunctionParams::Dynamic(params) => params.value(),
        FunctionParams::Named(params) => {
            crate::emacs_core::builtins::lambda_params_to_value(params)
        }
    });
    let mut function = unsafe {
        /* SAFETY: ops_sealed may be true only for seal_ops-normalized ops and stack_verified only after verify_stack_effects proved the ops against max_stack and the entry depth */
        ByteCodeFunction::from_parts(
            crate::emacs_core::bytecode::fresh_bytecode_source_id(),
            ops,
            bc.ops_sealed,
            false,
            match mapped_constants {
                Some(mapped) => mapped,
                None => bc
                    .constants
                    .into_iter()
                    .map(|value| decoder.load_value_owned(value))
                    .collect::<Vec<_>>()
                    .into(),
            },
            StackDepth::try_from(bc.max_stack).map_err(DumpError::BytecodeStackDepth)?,
            params,
            arglist,
            bc.lexical,
            decoder.load_opt_value_owned(bc.env),
            None,
            gnu_bytecode_bytes,
            bc.docstring.map(load_lisp_string_owned),
            decoder.load_opt_value_owned(bc.doc_form),
            decoder.load_opt_value_owned(bc.interactive),
            bc.closure_slot_count,
            bc.extra_slots
                .into_iter()
                .map(|value| decoder.load_value_owned(value))
                .collect(),
        )
    };
    if function.gnu_bytecode_bytes().is_some() {
        function.restore_gnu_decode_policy().map_err(|error| {
            DumpError::DeserializationError(format!("invalid GNU bytecode in pdump: {error}"))
        })?;
    }
    Ok(function)
}

// --- Hash tables ---

pub(crate) fn load_hash_table_test(t: &DumpHashTableTest) -> HashTableTest {
    match t {
        DumpHashTableTest::Eq => HashTableTest::Eq,
        DumpHashTableTest::Eql => HashTableTest::Eql,
        DumpHashTableTest::Equal => HashTableTest::Equal,
    }
}

pub(crate) fn load_hash_table_weakness(w: &DumpHashTableWeakness) -> HashTableWeakness {
    match w {
        DumpHashTableWeakness::Key => HashTableWeakness::Key,
        DumpHashTableWeakness::Value => HashTableWeakness::Value,
        DumpHashTableWeakness::KeyOrValue => HashTableWeakness::KeyOrValue,
        DumpHashTableWeakness::KeyAndValue => HashTableWeakness::KeyAndValue,
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn load_hash_table(decoder: &mut LoadDecoder, ht: &DumpLispHashTable) -> LispHashTable {
    let entries: Vec<_> = ht
        .ordered_entries
        .iter()
        .map(|(k, v)| (decoder.load_value(k), decoder.load_value(v)))
        .collect();

    let mut table = LispHashTable::new_unpopulated_with_options(
        load_hash_table_test(&ht.test),
        ht.size,
        ht.weakness.as_ref().map(load_hash_table_weakness),
    );
    table.set_test_name(ht.test_name.map(|s| load_sym_id(&s)));
    table.rebuild_from_ordered_entries(entries);
    table
}

// --- Dump-wide symbol table ---

pub(crate) fn load_symbol_table(table: &DumpSymbolTable) -> Result<(), DumpError> {
    let symbol_names: Vec<u32> = table.symbols.iter().map(|entry| entry.name.0).collect();
    let canonical: Vec<bool> = table.symbols.iter().map(|entry| entry.canonical).collect();
    let mb = (!table.multibyte_ascii.is_empty()).then_some(table.multibyte_ascii.as_slice());
    let remap = intern::restore_runtime_interner_with_flags(
        &table.names,
        &symbol_names,
        Some(&canonical),
        mb,
    )
    .map_err(DumpError::DeserializationError)?;
    install_restored_symbol_table(remap);
    Ok(())
}

pub(crate) fn load_symbol_table_parts(
    names: &[LispString],
    symbol_names: &[u32],
    canonical: &[bool],
) -> Result<(), DumpError> {
    let remap = intern::restore_runtime_interner(names, symbol_names, Some(canonical))
        .map_err(DumpError::DeserializationError)?;
    install_restored_symbol_table(remap);
    Ok(())
}

/// Zero-copy symbol table restore from a mapped `SymbolTable` section.
///
/// # Safety
/// Every yielded [`intern::BorrowedDumpSymbolName`] must point to immutable
/// process-lifetime mapped bytes followed by a trailing NUL byte.
pub(crate) unsafe fn load_symbol_table_mapped<'a>(
    name_count: usize,
    next_name: impl FnMut(usize) -> Result<intern::BorrowedDumpSymbolName<'a>, String>,
    symbol_count: usize,
    next_symbol: impl FnMut(usize) -> Result<intern::BorrowedDumpSymbolEntry, String>,
) -> Result<(), DumpError> {
    let remap = unsafe {
        intern::restore_runtime_interner_mapped(name_count, next_name, symbol_count, next_symbol)
    }
    .map_err(DumpError::ImageFormatError)?;
    install_restored_symbol_table(remap);
    Ok(())
}

fn install_restored_symbol_table(remap: intern::RestoredDumpSymbolTable) {
    let (names, symbols) = remap.into_parts();
    PDUMP_LOAD_NAME_REMAP.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(
            slot.is_none(),
            "pdump name remap should not already be initialized"
        );
        *slot = Some(names);
    });
    PDUMP_LOAD_SYM_REMAP.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(
            slot.is_none(),
            "pdump symbol remap should not already be initialized"
        );
        let identity = symbols.iter().enumerate().all(|(i, id)| id.to_raw() as usize == i);
        PDUMP_LOAD_SYM_IDENTITY.with(|flag| flag.set(identity));
        if !identity {
            tracing::info!(
                slots = symbols.len(),
                "pdump symbol remap is not identity; symbol fixups will be applied"
            );
        }
        if std::env::var_os("NEOVM_PDUMP_REMAP_AUDIT").is_some() {
            let total = symbols.len();
            let mismatch_count = symbols
                .iter()
                .enumerate()
                .filter(|(i, id)| id.to_raw() as usize != *i)
                .count();
            let first: Vec<(usize, u32)> = symbols
                .iter()
                .enumerate()
                .filter(|(i, id)| id.to_raw() as usize != *i)
                .map(|(i, id)| (i, id.to_raw()))
                .take(8)
                .collect();
            eprintln!(
                "NEOVM_PDUMP_REMAP_AUDIT: {total} symbol slots, {mismatch_count} non-identity, first: {first:?}"
            );
        }
        *slot = Some(symbols);
    });
}

pub(crate) fn finish_load_interner() {
    PDUMP_LOAD_NAME_REMAP.with(|slot| {
        slot.borrow_mut().take();
    });
    PDUMP_LOAD_SYM_REMAP.with(|slot| {
        slot.borrow_mut().take();
    });
    PDUMP_LOAD_SYM_IDENTITY.with(|flag| flag.set(false));
}

// --- Symbol / Obarray ---

#[deny(clippy::wildcard_enum_match_arm)]
pub(crate) fn load_symbol_data(
    decoder: &mut LoadDecoder,
    sym_id: SymId,
    sd: &DumpSymbolData,
) -> Result<LispSymbol, DumpError> {
    let name_word = intern::open_symbol_slot_name_word_reader().name_word(sym_id);
    load_symbol_data_with_name_word(decoder, name_word, sd)
}

#[deny(clippy::wildcard_enum_match_arm)]
fn load_symbol_data_with_name_word(
    decoder: &mut LoadDecoder,
    name_word: u32,
    sd: &DumpSymbolData,
) -> Result<LispSymbol, DumpError> {
    use neovm_value::symbol::{DumpedCell, DumpedSymbolFlags, SymbolInterned, SymbolRedirect};
    let redirect = SymbolRedirect::try_from(sd.redirect)?;
    let (expected, cell) = match &sd.val {
        DumpSymbolVal::Plain(v) => (
            SymbolRedirect::Plainval,
            DumpedCell::Plain(decoder.load_value(v)),
        ),
        DumpSymbolVal::Alias(target) => (
            SymbolRedirect::Varalias,
            DumpedCell::Alias(load_sym_id(target)),
        ),
        DumpSymbolVal::Localized { default, .. } => (
            SymbolRedirect::Localized,
            DumpedCell::Plain(decoder.load_value(default)),
        ),
        DumpSymbolVal::Forwarded => (
            SymbolRedirect::Forwarded,
            DumpedCell::Plain(neovm_value::value::Value::UNBOUND),
        ),
        DumpSymbolVal::BoolForwarded(value) => (
            SymbolRedirect::Forwarded,
            DumpedCell::Plain(neovm_value::value::Value::bool_val(*value)),
        ),
        DumpSymbolVal::IntForwarded(value)
        | DumpSymbolVal::ObjForwarded(value)
        | DumpSymbolVal::KboardForwarded(value) => (
            SymbolRedirect::Forwarded,
            DumpedCell::Plain(decoder.load_value(value)),
        ),
    };
    if redirect != expected {
        return Err(DumpError::SymbolRedirectMismatch {
            expected,
            found: redirect,
        });
    }

    let flags = DumpedSymbolFlags::new(
        SymbolTrappedWrite::try_from(sd.trapped_write)?,
        SymbolInterned::try_from(sd.interned)?,
        sd.declared_special,
    );
    Ok(LispSymbol::from_dump_with_name_word(
        name_word,
        flags,
        cell,
        decoder.load_value(&sd.function),
        decoder.load_value(&sd.plist),
    ))
}

/// The symbol layer's forwarder-kind vocabulary for a wire tag.
fn localized_forwarder_kind(
    kind: crate::emacs_core::pdump::types::DumpLocalizedForwarder,
) -> neovm_value::symbol::LocalizedForwarderKind {
    use crate::emacs_core::pdump::types::DumpLocalizedForwarder as Dump;
    use neovm_value::symbol::LocalizedForwarderKind as Kind;
    match kind {
        Dump::Bool => Kind::Bool,
        Dump::Int => Kind::Int,
        Dump::Obj => Kind::Obj,
        Dump::Kboard => Kind::Kboard,
    }
}

// Check test fixtures' bounded restore phases using the current owner's clock.
#[cfg(test)]
pub(crate) fn assert_special_epoch_progress_for_test(
    stage: &str,
    before: u64,
    obarray: &Obarray,
) -> u64 {
    let after = obarray.special_var_epoch();
    assert!(
        after >= before,
        "pdump special declaration epoch moved backwards at {stage}: {before} -> {after}"
    );
    after
}

#[deny(clippy::wildcard_enum_match_arm)]
pub(crate) fn load_obarray(
    decoder: &mut LoadDecoder,
    dob: &DumpObarray,
) -> Result<Obarray, DumpError> {
    // Duplicate-slot detection is a property of the WRITER (each obarray
    // symbol is serialized once); like the object-extra completeness pass it
    // can only catch a dumper bug and a duplicate cannot corrupt memory --
    // from_dump just overwrites the slot. Debug builds (where every
    // round-trip test runs) keep the check; release trusts the dump.
    // (Member and function-unbound entries that name a missing slot are
    // checked by from_dump in every profile: it returns the typed error.)
    // Measured ~4M Ir across the dedup sets on a 17.6K-symbol load.
    #[cfg(debug_assertions)]
    let mut seen_symbol_ids = FxHashSet::default();
    // Collect (sym_id, dump_data) for a second pass over Localized symbols.
    let mut localized_entries = Vec::new();
    let mut bool_forwarded_entries: Vec<(SymId, bool)> = Vec::new();
    let mut int_forwarded_entries: Vec<(SymId, neovm_value::value::Value)> = Vec::new();
    let mut obj_forwarded_entries: Vec<(SymId, neovm_value::value::Value)> = Vec::new();
    let mut kboard_forwarded_entries: Vec<(SymId, neovm_value::value::Value)> = Vec::new();
    let mut symbols = Vec::with_capacity(dob.symbols.len());
    // Resolve `dob.symbols` name words in one shared read-lock pass, then drop
    // the guard BEFORE decoding `DumpValue` fields: `decoder.load_value` can
    // fall back to `intern(...)` for an uninterned `DumpValue::Subr`, which
    // acquires the registry write lock and would deadlock if the read guard
    // were still held on this thread.
    let decoded_symbol_ids: Vec<(SymId, u32)> = if dob.symbols.is_empty() {
        Vec::new()
    } else {
        let name_words = intern::open_symbol_slot_name_word_reader();
        dob.symbols
            .iter()
            .map(|(id, _)| {
                let sym_id = load_sym_id(id);
                (sym_id, name_words.name_word(sym_id))
            })
            .collect()
    };
    for ((_, sd), (sym_id, name_word)) in dob.symbols.iter().zip(decoded_symbol_ids) {
        #[cfg(debug_assertions)]
        if !seen_symbol_ids.insert(sym_id) {
            return Err(DumpError::DeserializationError(format!(
                "pdump obarray is inconsistent: duplicate symbol slot {}",
                sym_id.to_raw()
            )));
        }
        let symbol = load_symbol_data_with_name_word(decoder, name_word, sd)?;
        if matches!(sd.val, DumpSymbolVal::Localized { .. }) {
            // Carry already validated flags through BLV reconstruction.
            localized_entries.push((sym_id, sd, symbol.flags()));
        }
        if let DumpSymbolVal::BoolForwarded(value) = &sd.val {
            bool_forwarded_entries.push((sym_id, *value));
        }
        if let DumpSymbolVal::IntForwarded(value) = &sd.val {
            int_forwarded_entries.push((sym_id, decoder.load_value(value)));
        }
        if let DumpSymbolVal::ObjForwarded(value) = &sd.val {
            obj_forwarded_entries.push((sym_id, decoder.load_value(value)));
        }
        if let DumpSymbolVal::KboardForwarded(value) = &sd.val {
            kboard_forwarded_entries.push((sym_id, decoder.load_value(value)));
        }
        symbols.push((sym_id, symbol));
    }

    // Fixed symbol rows (Plain/Varalias): the value words were patched to
    // live runtime Values by the relocation/fixup passes at heap preload, so
    // each row is a header unpack plus three word reads - no DumpValue
    // decode and no registry write-lock calls. Hold one shared read lock over
    // the global symbol registry across all plain rows instead of acquiring
    // two read locks per symbol (~36K locks on a shipping pdump load).
    if let Some((rows_offset, rows_count)) = dob.plain_rows {
        use neovm_value::symbol::{DumpedCell, DumpedSymbolFlags, SymbolRedirect};
        let mapped_heap = decoder.state.mapped_heap.ok_or_else(|| {
            DumpError::ImageFormatError("obarray symbol rows require a mapped heap image".into())
        })?;
        let row_size = crate::emacs_core::pdump::mapped_heap::OBARRAY_ROW_SIZE as u64;
        // One validation per row (the batch hoists the writable check and
        // limits), then three raw word reads - read_value_word re-ran the
        // full validation for every word of every row.
        let batch = mapped_heap.value_word_batch()?;
        if rows_count > 0 {
            let row_end = rows_count
                .checked_mul(row_size)
                .and_then(|len| rows_offset.checked_add(len))
                .ok_or(DumpError::InvalidObarrayRowRange {
                    offset: rows_offset,
                    count: rows_count,
                })?;
            // Validate the entire row range before reserving storage or reading
            // its first header. The checked endpoint also proves that all
            // loop offset arithmetic below fits in u64.
            let _ = batch.word_ptr(rows_offset)?;
            let _ = batch.word_ptr(row_end - std::mem::size_of::<usize>() as u64)?;
        }
        let name_words = intern::open_symbol_slot_name_word_reader();
        symbols.reserve(rows_count as usize);
        for i in 0..rows_count {
            let base = rows_offset + i * row_size;
            let row = batch.word_ptr(base)?;
            // SAFETY: word_ptr validated this complete eight-byte header.
            // ObarrayRowHead is Pod, aligned to one, and decodes the id as LE.
            let head = unsafe {
                row.cast::<super::mapped_heap::ObarrayRowHead>()
                    .read_unaligned()
            };
            let redirect = head.redirect()?;
            let trapped_write = head.trapped_write()?;
            let interned = head.interned()?;
            let declared_special = head.declared_special()?;
            // The row is 32 bytes and `base` was validated against the word
            // limit; validate the LAST word so the three trailing reads are
            // covered, then read raw.
            let _ = batch.word_ptr(base + 24)?;
            // SAFETY: the first and last word checks above cover the
            // contiguous row, including all three trailing value words.
            let (val_word, function, plist) = unsafe {
                (
                    row.add(1).read_unaligned(),
                    row.add(2).read_unaligned(),
                    row.add(3).read_unaligned(),
                )
            };

            let sym_id = load_sym_id(&head.symbol_id());
            #[cfg(debug_assertions)]
            if !seen_symbol_ids.insert(sym_id) {
                return Err(DumpError::DeserializationError(format!(
                    "pdump obarray is inconsistent: duplicate symbol row {}",
                    sym_id.to_raw()
                )));
            }
            let val = unsafe {
                /* SAFETY: dumped word */
                neovm_value::tagged::value::TaggedValue::from_bits(val_word)
            };
            // The row's redirect and its word decode together into the cell.
            let cell = match redirect {
                SymbolRedirect::Varalias => {
                    DumpedCell::Alias(val.as_bare_symbol_id().ok_or_else(|| {
                        DumpError::DeserializationError(format!(
                            "obarray alias row {} target is not a symbol",
                            sym_id.to_raw()
                        ))
                    })?)
                }
                SymbolRedirect::Plainval => DumpedCell::Plain(val),
                SymbolRedirect::Localized | SymbolRedirect::Forwarded => {
                    return Err(DumpError::InvalidObarrayRowRedirect(redirect));
                }
            };
            let symbol = neovm_value::symbol::LispSymbol::from_dump_with_name_word(
                name_words.name_word(sym_id),
                DumpedSymbolFlags::new(trapped_write, interned, declared_special),
                cell,
                unsafe {
                    /* SAFETY: dumped word */
                    neovm_value::tagged::value::TaggedValue::from_bits(function)
                },
                unsafe {
                    /* SAFETY: dumped word */
                    neovm_value::tagged::value::TaggedValue::from_bits(plist)
                },
            );
            symbols.push((sym_id, symbol));
        }
    }

    #[cfg(not(debug_assertions))]
    let load_member_set = |_label: &str, ids: &[DumpSymId]| -> Result<Vec<SymId>, DumpError> {
        Ok(ids.iter().map(load_sym_id).collect())
    };
    #[cfg(debug_assertions)]
    let load_member_set = |label: &str, ids: &[DumpSymId]| -> Result<Vec<SymId>, DumpError> {
        let mut seen = FxHashSet::default();
        let mut loaded = Vec::with_capacity(ids.len());
        for id in ids {
            let sym_id = load_sym_id(id);
            if !seen.insert(sym_id) {
                return Err(DumpError::DeserializationError(format!(
                    "pdump obarray is inconsistent: duplicate {label} entry for symbol slot {}",
                    sym_id.to_raw()
                )));
            }
            loaded.push(sym_id);
        }
        Ok(loaded)
    };

    let global_members = load_member_set("global_members", &dob.global_members)?;
    let function_unbound = load_member_set("function_unbound", &dob.function_unbound)?;

    let mut obarray = Obarray::from_dump(
        symbols,
        global_members,
        function_unbound,
        dob.function_epoch,
    )
    .map_err(|error| DumpError::DeserializationError(error.to_string()))?;
    #[cfg(test)]
    let mut special_epoch_trace = obarray.special_var_epoch();
    // Second pass: reconstruct BLVs for LOCALIZED symbols.
    //
    // load_symbol_data temporarily stored the global default in val.plain
    // (with redirect=Plainval) because BLV allocation requires a live
    // &mut Obarray.  Now that the obarray is built we can call
    // make_symbol_localized to allocate and install the real BLV, then
    // optionally set local_if_set.
    for (sym_id, sd, flags) in &localized_entries {
        if let DumpSymbolVal::Localized {
            default,
            local_if_set,
            forwarder,
        } = &sd.val
        {
            let default_val = decoder.load_value(default);
            obarray.make_symbol_localized(*sym_id, default_val);
            if *local_if_set {
                obarray.set_blv_local_if_set(*sym_id, true);
            }
            // `make_blv` moved the declaration's descriptor into the BLV
            // (`src/data.c:2112-2140`) and a process-lifetime pointer cannot
            // travel in the image, so give the BLV an equivalent one back,
            // seeded from the default the dump did carry.  Without this a
            // `DEFVAR_BOOL`/`DEFVAR_INT` variable Lisp localized would come
            // back as an ordinary buffer-local cell that neither coerces nor
            // type-checks.
            if let Some(kind) = forwarder {
                obarray.reattach_localized_forwarder(*sym_id, localized_forwarder_kind(*kind));
            }
            // Restore non-redirect flags from the dump — make_symbol_localized
            // only sets the redirect bit, leaving trapped_write / interned /
            // declared_special as defaults.  Re-apply them from the dump.
            obarray.restore_dumped_symbol_flags(
                *sym_id,
                flags.trapped_write(),
                flags.interned(),
                sd.declared_special,
            );
        }
    }

    #[cfg(test)]
    {
        special_epoch_trace = assert_special_epoch_progress_for_test(
            "localized-reconstruction",
            special_epoch_trace,
            &obarray,
        );
    }

    // Native Boolean forwarders carry process-lifetime pointers and therefore
    // cannot be copied into a portable dump.  Rebuild one independent cell per
    // loaded evaluator from the serialized Boolean value.
    for (sym_id, value) in bool_forwarded_entries {
        let fwd = neovm_value::forward::alloc_boolfwd(value);
        obarray.install_boolfwd(sym_id, fwd);
    }

    #[cfg(test)]
    {
        special_epoch_trace = assert_special_epoch_progress_for_test(
            "bool-forwarder-reconstruction",
            special_epoch_trace,
            &obarray,
        );
    }

    // Integer forwarders, same contract as the Boolean ones above. The dumped
    // value went through `LispInteger::check` when it was stored, so it is
    // still an integer inside `intmax_t` range on the way back in; a corrupt
    // image falls back to the slot's zero rather than smuggling a non-integer
    // into a `DEFVAR_INT` variable.
    for (sym_id, value) in int_forwarded_entries {
        let checked = neovm_value::forward::LispInteger::check(value)
            .unwrap_or_else(|_| neovm_value::forward::LispInteger::from_i64(0));
        let fwd = neovm_value::forward::alloc_intfwd(checked);
        obarray.install_intfwd(sym_id, fwd);
    }

    #[cfg(test)]
    {
        special_epoch_trace = assert_special_epoch_progress_for_test(
            "int-forwarder-reconstruction",
            special_epoch_trace,
            &obarray,
        );
    }

    // `DEFVAR_LISP` and `DEFVAR_KBOARD` slots, same contract as the two above.
    // GNU dumps the forwarding pointer itself and relocates it
    // (`src/pdumper.c:2461-2462`); a process-lifetime `Box::leak` cannot
    // travel, so the image carries the value and the descriptor is rebuilt.
    for (sym_id, value) in obj_forwarded_entries {
        let fwd = neovm_value::forward::alloc_objfwd(value);
        obarray.install_objfwd(sym_id, fwd);
    }
    #[cfg(test)]
    {
        special_epoch_trace = assert_special_epoch_progress_for_test(
            "obj-forwarder-reconstruction",
            special_epoch_trace,
            &obarray,
        );
    }

    for (sym_id, value) in kboard_forwarded_entries {
        let fwd = neovm_value::forward::alloc_kboard_objfwd(value);
        obarray.install_kboard_objfwd(sym_id, fwd);
    }
    #[cfg(test)]
    let _ = assert_special_epoch_progress_for_test(
        "kboard-forwarder-reconstruction",
        special_epoch_trace,
        &obarray,
    );

    Ok(obarray)
}

// --- Buffer types ---

// `load_insertion_type` / `load_marker` were removed in v26: the per-buffer
// chain entries now serialize directly as `DumpMarker` (the same shape used
// by `DumpHeapObject::Marker`), so the dedicated tuple-decode helper has no
// remaining caller — `load_buffer` walks `db.markers` and feeds each
// `DumpMarker` straight to `BufferText::register_marker` after resolving
// the backing MarkerObj by `marker_id`.

fn load_property_interval(
    decoder: &mut LoadDecoder,
    pi: &DumpPropertyInterval,
) -> Result<PropertyInterval, DumpError> {
    let properties: std::collections::HashMap<
        neovm_value::value::Value,
        neovm_value::value::Value,
    > = pi
        .properties
        .iter()
        .map(|(k, v)| (decoder.load_value(k), decoder.load_value(v)))
        .collect();
    let key_order: Vec<neovm_value::value::Value> = pi
        .properties
        .iter()
        .map(|(k, _)| decoder.load_value(k))
        .collect();
    // The dump carries raw endpoints. Refuse an inverted interval instead of
    // clamping or panicking: deriving the length first rejects start > end,
    // and `CharRange::from_start_len` then holds start <= end by construction.
    let len = pi.end.checked_sub(pi.start).ok_or_else(|| {
        DumpError::ImageFormatError(format!(
            "text property interval start {} exceeds end {}",
            pi.start, pi.end
        ))
    })?;
    let range = CharRange::from_start_len(CharPos0::new(pi.start), CharLen::new(len));
    Ok(PropertyInterval::from_parts(range, properties, key_order))
}

// load_undo_record removed — undo state is loaded from buffer-local properties.

#[inline]
fn dump_buffer_byte_to_char_pos(text: &BufferText, byte_pos: EmacsBytePos) -> CharPos0 {
    text.emacs_byte_pos_to_char_pos(byte_pos)
}

#[inline]
fn dump_emacs_byte_pos(byte_pos: usize) -> EmacsBytePos {
    EmacsBytePos::new(byte_pos)
}

#[inline]
fn dump_text_position_anchor(char_pos: usize, byte_pos: usize) -> TextPositionAnchor {
    TextPositionAnchor::new(CharPos0::new(char_pos), dump_emacs_byte_pos(byte_pos))
}

fn load_buffer(
    decoder: &mut LoadDecoder,
    db: &DumpBuffer,
    saved_point_before_command: SavedPointBeforeCommand,
) -> Result<Buffer, DumpError> {
    let text = BufferText::from_snapshot_with_backend_kind_and_gap(
        BufferTextBytesSnapshot::new(db.text.text.clone(), db.multibyte),
        load_buffer_text_backend_kind(db.text.backend_kind),
        db.text.gap_pos_chars,
        db.text.gap_size_bytes,
    )
    .map_err(|err| DumpError::ImageFormatError(err.to_string()))?;
    let total_chars = text.char_count().get();
    let begv_char = db
        .begv_char
        .unwrap_or_else(|| dump_buffer_byte_to_char_pos(&text, dump_emacs_byte_pos(db.begv)).get());
    let zv_char = db.zv_char.unwrap_or_else(|| {
        if db.zv == text.emacs_byte_len().get() {
            total_chars
        } else {
            dump_buffer_byte_to_char_pos(&text, dump_emacs_byte_pos(db.zv)).get()
        }
    });
    let pt_char = db.pt_char.unwrap_or_else(|| {
        if db.pt == db.begv {
            begv_char
        } else if db.pt == db.zv {
            zv_char
        } else {
            dump_buffer_byte_to_char_pos(&text, dump_emacs_byte_pos(db.pt)).get()
        }
    });
    let _mark_char = db.mark.map(|mark| {
        db.mark_char.unwrap_or_else(|| {
            if mark == db.begv {
                begv_char
            } else if mark == db.zv {
                zv_char
            } else {
                dump_buffer_byte_to_char_pos(&text, dump_emacs_byte_pos(mark)).get()
            }
        })
    });
    // v61: walk `db.markers` in dumped chain order (head→tail). Each entry
    // names a dump-local marker id; `preload_tagged_heap` allocated the
    // MarkerObj for every marker that also appears as a Lisp value, and the
    // buffer mark / state markers are ordinary chain entries too. Allocate a
    // fresh MarkerObj only for a chained marker the heap section did not
    // carry (defensive — should not happen for self-consistent v61 dumps).
    //
    // We splice at head (`register_marker` uses `chain_splice_at_head`),
    // so iterate in reverse to restore head→tail order on the loaded
    // chain.
    for dump_marker in db.markers.iter().rev() {
        let Some(marker_id) = dump_marker.marker_id else {
            continue;
        };
        let buffer_id = match dump_marker.buffer {
            Some(id) => BufferId(id.0),
            None => BufferId(db.id.0),
        };
        let insertion_type = if dump_marker.insertion_type {
            neovm_edit::buffer::InsertionType::After
        } else {
            neovm_edit::buffer::InsertionType::Before
        };
        let marker_ptr = match decoder.state.markers_by_id.get(&marker_id).copied() {
            Some(ptr) => ptr,
            None => {
                let scratch = neovm_value::value::Value::make_marker(
                    neovm_value::heap_types::LispMarker::new(
                        neovm_value::heap_types::MarkerBuffer::attached(buffer_id),
                        CharPos0::new(dump_marker.charpos),
                        EmacsBytePos::new(dump_marker.bytepos),
                        dump_marker.insertion_type,
                        dump_marker.last_position_valid,
                    ),
                );
                let ptr = scratch
                    .as_veclike_ptr()
                    .expect("freshly allocated marker should have a veclike ptr")
                    as *mut neovm_value::tagged::header::MarkerObj;
                // The state-marker and mark-marker slots below resolve the
                // same dump id; index the scratch object so they name it.
                decoder.state.markers_by_id.insert(marker_id, ptr);
                ptr
            }
        };
        // The MarkerObj may already be on a chain from a prior load in
        // the same process (e.g. reload after a bootstrap). Unlink
        // defensively from this buffer's chain before splicing.
        text.chain_unlink(marker_ptr);
        // SAFETY: `marker_ptr` is the live `MarkerObj` the dump decoder above
        // allocated/indexed for this dump marker (`TaggedHeap::alloc_marker`
        // through `Value::make_marker`), and `chain_unlink` above removed it
        // from any chain before this re-bind.
        unsafe {
            text.register_marker(
                marker_ptr,
                buffer_id,
                TextPositionAnchor::new(
                    CharPos0::new(dump_marker.charpos),
                    EmacsBytePos::new(dump_marker.bytepos),
                ),
                insertion_type,
            );
        }
    }
    // Phase 10F: the legacy `BufferLocals` struct is gone.
    // Reconstruct per-buffer state from the dump's properties list
    // directly into the new storage model:
    //
    //   * `buffer-undo-list` → `SharedUndoState` (the one
    //     always-present non-slot non-alist binding).
    //   * Slot-backed names (BUFFER_OBJFWD) → already restored via
    //     the `slots: ...` round-trip below; skip here.
    //   * Everything else → `local_var_alist`, walked in the
    //     original `local_binding_syms` order so the dumped
    //     ordering is preserved.
    let loaded_keymap = decoder.load_value(&db.local_map);
    let mut loaded_properties: std::collections::HashMap<SymId, RuntimeBindingValue> =
        if db.properties_syms.is_empty() {
            db.properties
                .iter()
                .map(|(name, value)| {
                    (
                        intern::intern(name),
                        load_runtime_binding_value(decoder, value),
                    )
                })
                .collect()
        } else {
            db.properties_syms
                .iter()
                .map(|(sym_id, value)| {
                    (
                        load_sym_id(sym_id),
                        load_runtime_binding_value(decoder, value),
                    )
                })
                .collect()
        };
    let mut loaded_undo_list = Value::NIL;
    if let Some(RuntimeBindingValue::Bound(value)) =
        loaded_properties.remove(&intern::intern("buffer-undo-list"))
    {
        loaded_undo_list = value;
    }
    // Reconstruct the alist in the ordered sequence the dump recorded,
    // falling back to sorted remainder for any properties missing from
    // the ordered list. Skip entries that map to BUFFER_OBJFWD slots
    // (they live in the slot table).
    let mut loaded_local_var_alist = Value::NIL;
    let prepend_alist_entry = |alist: &mut Value, sym_id: SymId, binding: RuntimeBindingValue| {
        if neovm_edit::buffer::buffer::lookup_buffer_slot(intern::resolve_sym(sym_id)).is_some() {
            return;
        }
        let RuntimeBindingValue::Bound(value) = binding else {
            return;
        };
        let key = Value::from_sym_id(sym_id);
        let cell = Value::cons(key, value);
        *alist = Value::cons(cell, *alist);
    };
    // Walk ordered names first (preserves relative ordering).
    // Because we prepend, iterate in reverse to restore the
    // original head-first order.
    let ordered_local_bindings: Vec<SymId> = if db.local_binding_syms.is_empty() {
        db.local_binding_names
            .iter()
            .map(|name| intern::intern(name))
            .collect()
    } else {
        db.local_binding_syms.iter().map(load_sym_id).collect()
    };
    for sym_id in ordered_local_bindings.into_iter().rev() {
        if sym_id == intern::intern("buffer-undo-list") {
            continue;
        }
        if let Some(binding) = loaded_properties.remove(&sym_id) {
            prepend_alist_entry(&mut loaded_local_var_alist, sym_id, binding);
        }
    }
    // Any remaining unordered properties (older dumps that didn't
    // carry `local_binding_syms`) get appended in sorted order.
    let mut remaining: Vec<_> = loaded_properties.into_iter().collect();
    remaining.sort_by(|left, right| intern::resolve_sym(left.0).cmp(intern::resolve_sym(right.0)));
    for (sym_id, binding) in remaining.into_iter().rev() {
        if sym_id == intern::intern("buffer-undo-list") {
            continue;
        }
        prepend_alist_entry(&mut loaded_local_var_alist, sym_id, binding);
    }
    let undo_list = loaded_undo_list;

    let save_modified_tick = db.save_modified_tick.unwrap_or_else(|| {
        if db.modified {
            db.modified_tick.saturating_sub(1)
        } else {
            db.modified_tick
        }
    });
    let autosave_modified_tick = db.autosave_modified_tick.unwrap_or(save_modified_tick);
    let last_window_start = load_lisp_char_pos(db.last_window_start);

    let text_props = TextPropertyTable::from_dump(
        db.text_props
            .intervals
            .iter()
            .map(|interval| load_property_interval(decoder, interval))
            .collect::<Result<Vec<_>, DumpError>>()?,
    );
    let text = text.with_restored_text_properties(text_props);

    text.set_modification_state(db.modified_tick, db.chars_modified_tick, save_modified_tick);

    // v61: resolve state markers (pt/begv/zv) by dump-local id. The chain
    // walk above registered every state marker and indexed any scratch
    // allocation, so `markers_by_id` is the single resolution point.
    let state_markers = db
        .state_pt_marker
        .zip(db.state_begv_marker)
        .zip(db.state_zv_marker)
        .map(|((pt_marker, begv_marker), zv_marker)| {
            let resolve = |mid: u64| -> MarkerRef {
                let ptr = decoder
                    .state
                    .markers_by_id
                    .get(&mid)
                    .copied()
                    .unwrap_or_else(|| {
                        debug_assert!(false, "state marker id {mid} missing from the chain walk");
                        std::ptr::null_mut()
                    });
                // SAFETY: the dump decoder's marker table holds the loaded object.
                unsafe { MarkerRef::new(ptr) }
            };
            neovm_edit::buffer::buffer::BufferStateMarkers {
                pt_marker: resolve(pt_marker),
                begv_marker: resolve(begv_marker),
                zv_marker: resolve(zv_marker),
            }
        });

    let name = if let Some(ref name) = db.name_lisp {
        Value::heap_string(load_lisp_string(name))
    } else {
        Value::string(db.name.clone().unwrap_or_default())
    };
    let last_name = if let Some(ref last_name) = db.last_name_lisp {
        Value::heap_string(load_lisp_string(last_name))
    } else if let Some(ref last_name) = db.last_name {
        Value::string(last_name.clone())
    } else {
        Value::NIL
    };

    Ok(Buffer::from_dump_parts(BufferDumpParts {
        id: BufferId(db.id.0),
        name,
        last_name,
        base_buffer: db.base_buffer.map(|id| BufferId(id.0)),
        text,
        point: dump_text_position_anchor(pt_char, db.pt),
        mark_marker: db
            .mark_marker
            .and_then(|id| decoder.state.markers_by_id.get(&id).copied())
            .map(|ptr| {
                // SAFETY: the dump decoder's marker table holds the loaded object.
                unsafe { MarkerRef::new(ptr) }
            })
            .unwrap_or(MarkerRef::NONE),
        accessible_start: dump_text_position_anchor(begv_char, db.begv),
        accessible_end: dump_text_position_anchor(zv_char, db.zv),
        autosave_modified_tick,
        auto_save_failure_time: db.auto_save_failure_time,
        long_line_optimizations_p: db.long_line_optimizations_p,
        modtime: neovm_edit::buffer::VisitedFileModtime::from_dump_halves(
            db.modtime_sec,
            db.modtime_nsec,
        ),
        modtime_size: db.modtime_size,
        last_window_start,
        last_selected_window: None,
        inhibit_buffer_hooks: false,
        state_markers,
        // Phase 10F: per-buffer alist for SYMBOL_LOCALIZED variables.
        // Prefer the dump's `local_var_alist` field when present
        // (new format). Fall back to the alist we rebuilt from the
        // legacy `properties` table for older dumps that didn't
        // carry the alist directly.
        local_var_alist: {
            let dumped = decoder.load_value(&db.local_var_alist);
            if dumped.is_nil() && !loaded_local_var_alist.is_nil() {
                loaded_local_var_alist
            } else {
                dumped
            }
        },
        // Phase 10F: `BVAR(buf, keymap)` — the buffer's local
        // keymap, previously stored inside `BufferLocals::local_map`.
        keymap: loaded_keymap,
        // Phase 11.1: round-trip BUFFER_OBJFWD slots through pdump.
        // Previously blocked on the BLV GC trace bug (5699c3569);
        // with BLVs now traced as roots, slot Values stay live
        // through GCs in `apply_runtime_startup_state` and the
        // round-trip is safe. Falls back to per-slot defaults from
        // `BUFFER_SLOT_INFO` for any slot the dump didn't carry
        // (older format compatibility, or sentinel buffers without
        // a populated slot vector).
        slots: {
            let mut s =
                [neovm_value::value::Value::NIL; neovm_edit::buffer::buffer::BUFFER_SLOT_COUNT];
            for info in neovm_edit::buffer::buffer::BUFFER_SLOT_INFO {
                s[info.offset.index()] = info.default.to_value();
            }
            for (idx, dumped) in db.slots.iter().enumerate() {
                if idx >= neovm_edit::buffer::buffer::BUFFER_SLOT_COUNT {
                    break;
                }
                s[idx] = decoder.load_value(dumped);
            }
            // Legacy header field overrides (older dump compat).
            if let Some(ref fname) = db.file_name_lisp {
                s[neovm_edit::buffer::buffer::BUFFER_SLOT_FILE_NAME.index()] =
                    neovm_value::value::Value::heap_string(load_lisp_string(fname));
            } else if let Some(ref fname) = db.file_name {
                s[neovm_edit::buffer::buffer::BUFFER_SLOT_FILE_NAME.index()] =
                    neovm_value::value::Value::string(fname);
            }
            if let Some(ref asname) = db.auto_save_file_name_lisp {
                s[neovm_edit::buffer::buffer::BUFFER_SLOT_AUTO_SAVE_FILE_NAME.index()] =
                    neovm_value::value::Value::heap_string(load_lisp_string(asname));
            } else if let Some(ref asname) = db.auto_save_file_name {
                s[neovm_edit::buffer::buffer::BUFFER_SLOT_AUTO_SAVE_FILE_NAME.index()] =
                    neovm_value::value::Value::string(asname);
            }
            if db.read_only {
                s[neovm_edit::buffer::buffer::BUFFER_SLOT_READ_ONLY.index()] =
                    neovm_value::value::Value::T;
            }
            if db.multibyte {
                s[neovm_edit::buffer::buffer::BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS.index()] =
                    neovm_value::value::Value::T;
            }
            s
        },
        // Phase 11: per-buffer local-flags bitmap round-trip.
        local_flags: db.local_flags,
        overlays: OverlayList::from_dump(
            db.overlays
                .overlays
                .iter()
                .map(|d| {
                    let serial = neovm_value::heap_types::OverlaySerial::from_u64(d.serial)
                        .expect("a versioned image carries non-zero overlay serials");
                    Value::make_overlay(neovm_value::heap_types::OverlayDataInit {
                        serial: neovm_value::heap_types::OverlaySerialSource::Preserved(serial),
                        plist: decoder.load_value(&d.plist),
                        buffer: d.buffer.map(|id| BufferId(id.0)),
                        start: d.start,
                        end: d.end,
                        front_advance: d.front_advance,
                        rear_advance: d.rear_advance,
                    })
                })
                .collect(),
        ),
        overlay_modified_tick: 1,
        undo_state: SharedUndoState::from_parts(undo_list, false, false),
        saved_point_before_command,
    }))
}

pub(crate) fn load_buffer_manager(
    decoder: &mut LoadDecoder,
    dbm: &DumpBufferManager,
) -> Result<BufferManager, DumpError> {
    // GNU's `point_before_last_command_or_undo` pair are plain statics: they
    // start over on each startup and no command has run yet.  Mint the one
    // cell here and hand every restored buffer a clone of it.
    let saved_point_before_command = SavedPointBeforeCommand::new_editor_global();
    let buffers: FxHashMap<BufferId, Buffer> = dbm
        .buffers
        .iter()
        .map(|(id, buf)| {
            Ok((
                BufferId(id.0),
                load_buffer(decoder, buf, saved_point_before_command.clone())?,
            ))
        })
        .collect::<Result<_, DumpError>>()?;
    // New in the current dump format: `buffer_defaults` ride through
    // pdump so runtime `setq-default` writes survive. Older dumps
    // (no `buffer_defaults` field) deserialize as an empty Vec via
    // `#[serde(default)]`, and `BufferManager::from_dump` then falls
    // back to the install-time seeds from `BUFFER_SLOT_INFO`.
    let defaults_values: Vec<neovm_value::value::Value> = dbm
        .buffer_defaults
        .iter()
        .map(|value| decoder.load_value(value))
        .collect();
    let dumped_defaults = if defaults_values.is_empty() {
        None
    } else {
        Some(defaults_values.as_slice())
    };
    let order_values: Vec<BufferId> = dbm.buffer_order.iter().map(|id| BufferId(id.0)).collect();
    let dumped_order = if order_values.is_empty() {
        None
    } else {
        Some(order_values.as_slice())
    };
    Ok(BufferManager::from_dump(
        buffers,
        dbm.current.map(|id| BufferId(id.0)),
        dbm.next_id,
        dumped_order,
        dumped_defaults,
        load_buffer_text_backend_kind(dbm.default_text_backend_kind),
        saved_point_before_command,
    ))
}

// --- Sub-managers ---

// Restores exact Lisp-string keys from the dump into the runtime's non-moving
// GC representation.
#[allow(clippy::mutable_key_type)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn load_autoload_manager(
    decoder: &mut LoadDecoder,
    dam: &DumpAutoloadManager,
) -> AutoloadManager {
    let entries: HashMap<SymId, AutoloadEntry> = if dam.entries_syms.is_empty() {
        dam.entries
            .iter()
            .map(|(k, e)| {
                (
                    neovm_value::intern::intern(k),
                    AutoloadEntry {
                        file: load_lisp_string(&e.file),
                        docstring: e.docstring.as_ref().map(load_lisp_string),
                        interactive: e.interactive,
                        autoload_type: match e.autoload_type {
                            DumpAutoloadType::Function => AutoloadType::Function,
                            DumpAutoloadType::Macro => AutoloadType::Macro,
                            DumpAutoloadType::Keymap => AutoloadType::Keymap,
                        },
                    },
                )
            })
            .collect()
    } else {
        dam.entries_syms
            .iter()
            .map(|(k, e)| {
                (
                    load_sym_id(k),
                    AutoloadEntry {
                        file: load_lisp_string(&e.file),
                        docstring: e.docstring.as_ref().map(load_lisp_string),
                        interactive: e.interactive,
                        autoload_type: match e.autoload_type {
                            DumpAutoloadType::Function => AutoloadType::Function,
                            DumpAutoloadType::Macro => AutoloadType::Macro,
                            DumpAutoloadType::Keymap => AutoloadType::Keymap,
                        },
                    },
                )
            })
            .collect()
    };
    let after_load: HashMap<crate::emacs_core::autoload::AfterLoadKey, Vec<Value>> =
        if !dam.after_load_lisp.is_empty() {
            dam.after_load_lisp
                .iter()
                .map(|(k, v)| {
                    (
                        crate::emacs_core::autoload::AfterLoadKey::from_lisp_string(
                            &load_lisp_string(k),
                        ),
                        v.iter().map(|value| decoder.load_value(value)).collect(),
                    )
                })
                .collect()
        } else {
            dam.after_load
                .iter()
                .map(|(k, v)| {
                    (
                        crate::emacs_core::autoload::AfterLoadKey::from_runtime(k),
                        v.iter().map(|value| decoder.load_value(value)).collect(),
                    )
                })
                .collect()
        };
    AutoloadManager::from_dump(
        entries,
        after_load,
        dam.loaded_files.iter().map(load_lisp_string).collect(),
        if dam.obsolete_functions_syms.is_empty() {
            dam.obsolete_functions
                .iter()
                .map(|(k, (new_name, when))| {
                    (
                        neovm_value::intern::intern(k),
                        (
                            crate::emacs_core::builtins::plain_str_to_lisp_string(new_name, true),
                            crate::emacs_core::builtins::plain_str_to_lisp_string(when, true),
                        ),
                    )
                })
                .collect()
        } else {
            dam.obsolete_functions_syms
                .iter()
                .map(|(k, (new_name, when))| {
                    (
                        load_sym_id(k),
                        (load_lisp_string(new_name), load_lisp_string(when)),
                    )
                })
                .collect()
        },
        if dam.obsolete_variables_syms.is_empty() {
            dam.obsolete_variables
                .iter()
                .map(|(k, (new_name, when))| {
                    (
                        neovm_value::intern::intern(k),
                        (
                            crate::emacs_core::builtins::plain_str_to_lisp_string(new_name, true),
                            crate::emacs_core::builtins::plain_str_to_lisp_string(when, true),
                        ),
                    )
                })
                .collect()
        } else {
            dam.obsolete_variables_syms
                .iter()
                .map(|(k, (new_name, when))| {
                    (
                        load_sym_id(k),
                        (load_lisp_string(new_name), load_lisp_string(when)),
                    )
                })
                .collect()
        },
    )
}

pub(crate) fn load_custom_manager(_dcm: &DumpCustomManager) -> CustomManager {
    // Phase D: auto_buffer_local was a pure mirror of LOCALIZED BLV
    // local_if_set flags. Those are restored when symbols are loaded
    // from the dump via their BLV state. No runtime set needed.
    CustomManager {}
}

fn load_mode_custom_type(decoder: &mut LoadDecoder, ct: &DumpModeCustomType) -> ModeCustomType {
    match ct {
        DumpModeCustomType::Boolean => ModeCustomType::Boolean,
        DumpModeCustomType::Integer => ModeCustomType::Integer,
        DumpModeCustomType::Float => ModeCustomType::Float,
        DumpModeCustomType::String => ModeCustomType::String,
        DumpModeCustomType::Symbol => ModeCustomType::Symbol,
        DumpModeCustomType::Sexp => ModeCustomType::Sexp,
        DumpModeCustomType::Choice(choices) => ModeCustomType::Choice(
            choices
                .iter()
                .map(|(s, v)| (s.clone(), decoder.load_value(v)))
                .collect(),
        ),
        DumpModeCustomType::List(inner) => {
            ModeCustomType::List(Box::new(load_mode_custom_type(decoder, inner)))
        }
        DumpModeCustomType::Alist(k, v) => ModeCustomType::Alist(
            Box::new(load_mode_custom_type(decoder, k)),
            Box::new(load_mode_custom_type(decoder, v)),
        ),
        DumpModeCustomType::Plist(k, v) => ModeCustomType::Plist(
            Box::new(load_mode_custom_type(decoder, k)),
            Box::new(load_mode_custom_type(decoder, v)),
        ),
        DumpModeCustomType::Color => ModeCustomType::Color,
        DumpModeCustomType::Face => ModeCustomType::Face,
        DumpModeCustomType::File => ModeCustomType::File,
        DumpModeCustomType::Directory => ModeCustomType::Directory,
        DumpModeCustomType::Function => ModeCustomType::Function,
        DumpModeCustomType::Variable => ModeCustomType::Variable,
        DumpModeCustomType::Hook => ModeCustomType::Hook,
        DumpModeCustomType::Coding => ModeCustomType::Coding,
    }
}

pub(crate) fn load_mode_registry(
    decoder: &mut LoadDecoder,
    dmr: &DumpModeRegistry,
) -> ModeRegistry {
    let major_modes: HashMap<SymId, MajorMode> = dmr
        .major_modes
        .iter()
        .map(|(k, m)| {
            (
                load_sym_id(k),
                MajorMode {
                    pretty_name: load_lisp_string(&m.pretty_name),
                    parent: decoder.load_opt_value(&m.parent),
                    mode_hook: decoder.load_value(&m.mode_hook),
                    keymap_name: decoder.load_opt_value(&m.keymap_name),
                    syntax_table_name: decoder.load_opt_value(&m.syntax_table_name),
                    abbrev_table_name: decoder.load_opt_value(&m.abbrev_table_name),
                    font_lock: m.font_lock.as_ref().map(|fl| FontLockDefaults {
                        keywords: fl
                            .keywords
                            .iter()
                            .map(|kw| FontLockKeyword {
                                pattern: kw
                                    .pattern_lisp
                                    .as_ref()
                                    .map(load_lisp_string)
                                    .unwrap_or_else(|| {
                                        LispString::from_utf8(
                                            kw.pattern.as_deref().unwrap_or_default(),
                                        )
                                    }),
                                face: kw.face_sym.as_ref().map(load_sym_id).unwrap_or_else(|| {
                                    neovm_value::intern::intern(
                                        kw.face.as_deref().unwrap_or_default(),
                                    )
                                }),
                                group: kw.group,
                                override_: kw.override_,
                                laxmatch: kw.laxmatch,
                            })
                            .collect(),
                        case_fold: fl.case_fold,
                        syntax_table: fl
                            .syntax_table_lisp
                            .as_ref()
                            .map(load_lisp_string)
                            .or_else(|| fl.syntax_table.as_deref().map(LispString::from_utf8)),
                    }),
                    body: decoder.load_opt_value(&m.body),
                },
            )
        })
        .collect();
    let minor_modes: HashMap<SymId, MinorMode> = dmr
        .minor_modes
        .iter()
        .map(|(k, m)| {
            (
                load_sym_id(k),
                MinorMode {
                    lighter: m.lighter.as_ref().map(load_lisp_string),
                    keymap_name: decoder.load_opt_value(&m.keymap_name),
                    global: m.global,
                    body: decoder.load_opt_value(&m.body),
                },
            )
        })
        .collect();
    let custom_variables: HashMap<SymId, ModeCustomVariable> = dmr
        .custom_variables
        .iter()
        .map(|(k, cv)| {
            (
                load_sym_id(k),
                ModeCustomVariable {
                    default_value: decoder.load_value(&cv.default_value),
                    doc: cv.doc.as_ref().map(load_lisp_string),
                    type_: load_mode_custom_type(decoder, &cv.custom_type),
                    group: decoder.load_opt_value(&cv.group),
                    set_function: decoder.load_opt_value(&cv.set_function),
                    get_function: decoder.load_opt_value(&cv.get_function),
                    tag: cv.tag.as_ref().map(load_lisp_string),
                },
            )
        })
        .collect();
    let custom_groups: HashMap<SymId, ModeCustomGroup> = dmr
        .custom_groups
        .iter()
        .map(|(k, g)| {
            (
                load_sym_id(k),
                ModeCustomGroup {
                    doc: g.doc.as_ref().map(load_lisp_string),
                    parent: decoder.load_opt_value(&g.parent),
                    members: g
                        .members
                        .iter()
                        .map(|value| decoder.load_value(value))
                        .collect(),
                },
            )
        })
        .collect();
    ModeRegistry::from_dump(
        major_modes,
        minor_modes,
        dmr.buffer_major_modes
            .iter()
            .map(|(k, v)| (*k, decoder.load_value(v)))
            .collect(),
        dmr.buffer_minor_modes
            .iter()
            .map(|(k, v)| {
                (
                    *k,
                    v.iter().map(|value| decoder.load_value(value)).collect(),
                )
            })
            .collect(),
        dmr.global_minor_modes
            .iter()
            .map(|value| decoder.load_value(value))
            .collect(),
        if !dmr.auto_mode_alist_lisp.is_empty() {
            dmr.auto_mode_alist_lisp
                .iter()
                .map(|(pattern, value)| (load_lisp_string(pattern), decoder.load_value(value)))
                .collect()
        } else {
            dmr.auto_mode_alist
                .iter()
                .map(|(pattern, value)| (LispString::from_utf8(pattern), decoder.load_value(value)))
                .collect()
        },
        custom_variables,
        custom_groups,
        decoder.load_value(&dmr.fundamental_mode),
    )
}

fn check_coding_symbol(id: DumpSymId) -> Result<(), DumpError> {
    let valid = PDUMP_LOAD_SYM_REMAP.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|map| (id.0 as usize) < map.len())
    });
    if valid {
        Ok(())
    } else {
        Err(DumpError::ImageFormatError(format!(
            "coding symbol {} is outside dump symbol table",
            id.0
        )))
    }
}

fn check_coding_value_domains(
    decoder: &LoadDecoder<'_>,
    value: &DumpValue,
) -> Result<(), DumpError> {
    if let Some(id) = dump_value_heap_ref(value) {
        if id.index as usize >= decoder.state.objects.len()
            || id.index as usize >= decoder.state.spans.len()
        {
            return Err(DumpError::ImageFormatError(format!(
                "coding heap reference {} is outside dump object table",
                id.index
            )));
        }
    }
    match value {
        DumpValue::Symbol(id) => check_coding_symbol(*id)?,
        DumpValue::Subr(id) => {
            let valid = PDUMP_LOAD_NAME_REMAP.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|map| (id.0 as usize) < map.len())
            });
            if !valid {
                return Err(DumpError::ImageFormatError(format!(
                    "coding subr name {} is outside dump name table",
                    id.0
                )));
            }
        }
        DumpValue::Int(value)
            if *value < Value::MOST_NEGATIVE_FIXNUM || *value > Value::MOST_POSITIVE_FIXNUM =>
        {
            return Err(DumpError::ImageFormatError(
                "coding integer is outside fixnum range".into(),
            ));
        }
        DumpValue::Bignum(text) => {
            let digits = text.strip_prefix('-').unwrap_or(text);
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(DumpError::ImageFormatError(
                    "coding bignum is not decimal integer text".into(),
                ));
            }
        }
        DumpValue::Nil
        | DumpValue::True
        | DumpValue::Int(_)
        | DumpValue::Float(_)
        | DumpValue::Str(_)
        | DumpValue::Cons(_)
        | DumpValue::Vector(_)
        | DumpValue::CharTable(_)
        | DumpValue::SubCharTable(_)
        | DumpValue::BoolVector(_)
        | DumpValue::Record(_)
        | DumpValue::TsCompiledQuery(_)
        | DumpValue::FontSpec(_)
        | DumpValue::FontEntity(_)
        | DumpValue::HashTable(_)
        | DumpValue::Obarray(_)
        | DumpValue::Lambda(_)
        | DumpValue::Macro(_)
        | DumpValue::ByteCode(_)
        | DumpValue::Marker(_)
        | DumpValue::Overlay(_)
        | DumpValue::Buffer(_)
        | DumpValue::Window(_)
        | DumpValue::Frame(_)
        | DumpValue::Timer(_)
        | DumpValue::Unbound => {}
    }
    Ok(())
}

/// Validate direct coding metadata references before heap preload can resolve
/// any of them. Nested object payloads still use the common heap loader.
pub(crate) fn validate_coding_system_manager_dump(
    decoder: &LoadDecoder<'_>,
    snapshot: &DumpCodingSystemManager,
) -> Result<(), DumpError> {
    super::coding_system_image::validate_coding_system_manager_graph(snapshot)?;
    for attrs in &snapshot.attrs {
        for id in [
            Some(attrs.base_name_sym),
            Some(attrs.coding_type_sym),
            attrs.post_read_conversion_sym,
            attrs.pre_write_conversion_sym,
        ]
        .into_iter()
        .flatten()
        {
            check_coding_symbol(id)?;
        }
        for id in &attrs.charset_list_syms {
            check_coding_symbol(*id)?;
        }
        for (id, value) in &attrs.properties_syms {
            check_coding_symbol(*id)?;
            check_coding_value_domains(decoder, value)?;
        }
        for (_, value) in &attrs.int_properties {
            check_coding_value_domains(decoder, value)?;
        }
        if let Some(DumpBootstrapCodecRecipe::EncodingRs {
            source_charset: Some(id),
            ..
        }) = &attrs.bootstrap_recipe
        {
            check_coding_symbol(*id)?;
        }
    }
    for spec in &snapshot.specs {
        if let DumpRegisteredEol::Subsidiaries(ids) = &spec.eol {
            for id in ids {
                check_coding_symbol(*id)?;
            }
        }
        match &spec.aliases {
            DumpAliasList::Pending(ids) => {
                for id in ids {
                    check_coding_symbol(*id)?;
                }
            }
            DumpAliasList::Materialized(value) => check_coding_value_domains(decoder, value)?,
        }
    }
    for (id, _) in &snapshot.bindings {
        check_coding_symbol(*id)?;
    }
    for id in snapshot
        .definition_order_syms
        .iter()
        .chain(&snapshot.priority_syms)
    {
        check_coding_symbol(*id)?;
    }
    for id in [
        snapshot.keyboard_coding_sym,
        snapshot.terminal_coding_sym,
        snapshot.sjis_coding_sym,
        snapshot.big5_coding_sym,
    ]
    .into_iter()
    .flatten()
    {
        check_coding_symbol(id)?;
    }
    Ok(())
}

fn load_bootstrap_recipe(
    recipe: &DumpBootstrapCodecRecipe,
) -> Result<coding::BootstrapCodecRecipe, DumpError> {
    let bom = |bom| match bom {
        DumpCodecBom::Without => coding::CodecBom::Without,
        DumpCodecBom::Declared => coding::CodecBom::Declared,
        DumpCodecBom::Auto => coding::CodecBom::Auto,
    };
    Ok(match recipe {
        DumpBootstrapCodecRecipe::Utf8 { bom: value } => {
            coding::BootstrapCodecRecipe::Utf8 { bom: bom(*value) }
        }
        DumpBootstrapCodecRecipe::Utf16 { endian, bom: value } => {
            coding::BootstrapCodecRecipe::Utf16 {
                endian: match endian {
                    DumpCodecEndian::Big => coding::CodecEndian::Big,
                    DumpCodecEndian::Little => coding::CodecEndian::Little,
                },
                bom: bom(*value),
            }
        }
        DumpBootstrapCodecRecipe::RawText => coding::BootstrapCodecRecipe::RawText,
        DumpBootstrapCodecRecipe::RawTextMultibyte => {
            coding::BootstrapCodecRecipe::RawTextMultibyte
        }
        DumpBootstrapCodecRecipe::EmacsMule => coding::BootstrapCodecRecipe::EmacsMule,
        DumpBootstrapCodecRecipe::SingleByte(value) => {
            coding::BootstrapCodecRecipe::SingleByte(match value {
                DumpSingleByteCodec::Iso8859_1 => coding::SingleByteCodec::Iso8859_1,
                DumpSingleByteCodec::Iso8859_9 => coding::SingleByteCodec::Iso8859_9,
                DumpSingleByteCodec::Iso8859_15 => coding::SingleByteCodec::Iso8859_15,
            })
        }
        DumpBootstrapCodecRecipe::Ascii => coding::BootstrapCodecRecipe::Ascii,
        DumpBootstrapCodecRecipe::EncodingRs {
            canonical_label,
            source_charset,
        } => {
            let encoding = encoding_rs::Encoding::for_label(canonical_label.as_bytes())
                .filter(|encoding| encoding.name() == canonical_label.as_str())
                .ok_or_else(|| {
                    DumpError::ImageFormatError(
                        "coding recipe has invalid canonical encoding label".into(),
                    )
                })?;
            coding::BootstrapCodecRecipe::EncodingRs {
                encoding,
                source_charset: source_charset.as_ref().map(load_sym_id),
            }
        }
    })
}

fn load_coding_value(decoder: &mut LoadDecoder<'_>, value: &DumpValue) -> Result<Value, DumpError> {
    // Domain checks precede load_value, whose generic interface is infallible.
    check_coding_value_domains(decoder, value)?;
    let loaded = decoder.load_value(value);
    let matches = match value {
        DumpValue::Float(_) => matches!(loaded.kind(), ValueKind::Float),
        DumpValue::Str(_) => matches!(loaded.kind(), ValueKind::String),
        DumpValue::Cons(_) => matches!(loaded.kind(), ValueKind::Cons),
        DumpValue::Vector(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::Vector))
        }
        DumpValue::CharTable(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::CharTable))
        }
        DumpValue::SubCharTable(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::SubCharTable))
        }
        DumpValue::Record(_) => matches!(
            loaded.kind(),
            ValueKind::Veclike(VecLikeType::Record | VecLikeType::WindowConfiguration)
        ),
        DumpValue::TsCompiledQuery(_) => {
            matches!(
                loaded.kind(),
                ValueKind::Veclike(VecLikeType::TsCompiledQuery)
            )
        }
        DumpValue::FontSpec(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::FontSpec))
        }
        DumpValue::FontEntity(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::FontEntity))
        }
        DumpValue::HashTable(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::HashTable))
        }
        DumpValue::Obarray(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::Obarray))
        }
        DumpValue::BoolVector(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::BoolVector))
        }
        DumpValue::Lambda(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::Lambda))
        }
        DumpValue::Macro(_) => matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::Macro)),
        DumpValue::ByteCode(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::ByteCode))
        }
        DumpValue::Marker(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::Marker))
        }
        DumpValue::Overlay(_) => {
            matches!(loaded.kind(), ValueKind::Veclike(VecLikeType::Overlay))
        }
        DumpValue::Nil
        | DumpValue::True
        | DumpValue::Int(_)
        | DumpValue::Symbol(_)
        | DumpValue::Subr(_)
        | DumpValue::Buffer(_)
        | DumpValue::Window(_)
        | DumpValue::Frame(_)
        | DumpValue::Timer(_)
        | DumpValue::Bignum(_)
        | DumpValue::Unbound => true,
    };
    if !matches {
        return Err(DumpError::ImageFormatError(
            "coding value tag disagrees with referenced heap object".into(),
        ));
    }
    Ok(loaded)
}

pub(crate) fn load_coding_system_manager(
    decoder: &mut LoadDecoder,
    dcsm: &DumpCodingSystemManager,
) -> Result<CodingSystemManager, DumpError> {
    validate_coding_system_manager_dump(decoder, dcsm)?;
    let attrs = dcsm
        .attrs
        .iter()
        .map(|attrs| {
            Ok(coding::CodingAttrsSnapshot {
                base_name: load_sym_id(&attrs.base_name_sym),
                coding_type: load_sym_id(&attrs.coding_type_sym),
                mnemonic: neovm_value::emacs_char::EmacsChar::from_code(attrs.mnemonic)
                    .ok_or_else(|| {
                        DumpError::ImageFormatError(format!(
                            "coding mnemonic {} is outside Emacs character range",
                            attrs.mnemonic,
                        ))
                    })?,
                ascii_compatible_p: attrs.ascii_compatible_p,
                charset_list: attrs.charset_list_syms.iter().map(load_sym_id).collect(),
                post_read_conversion: attrs.post_read_conversion_sym.as_ref().map(load_sym_id),
                pre_write_conversion: attrs.pre_write_conversion_sym.as_ref().map(load_sym_id),
                default_char: attrs.default_char,
                for_unibyte: attrs.for_unibyte,
                properties: attrs
                    .properties_syms
                    .iter()
                    .map(|(key, value)| Ok((load_sym_id(key), load_coding_value(decoder, value)?)))
                    .collect::<Result<_, DumpError>>()?,
                int_properties: attrs
                    .int_properties
                    .iter()
                    .map(|(key, value)| Ok((*key, load_coding_value(decoder, value)?)))
                    .collect::<Result<_, DumpError>>()?,
                bootstrap_recipe: attrs
                    .bootstrap_recipe
                    .as_ref()
                    .map(load_bootstrap_recipe)
                    .transpose()?,
            })
        })
        .collect::<Result<Vec<_>, DumpError>>()?;
    let specs = dcsm
        .specs
        .iter()
        .map(|spec| {
            Ok(coding::CodingSpecSnapshot {
                attrs_index: spec.attrs as usize,
                eol: match spec.eol {
                    DumpRegisteredEol::Fixed(value) => coding::RegisteredEol::Fixed(match value {
                        DumpFixedEol::Unix => coding::FixedEol::Unix,
                        DumpFixedEol::Dos => coding::FixedEol::Dos,
                        DumpFixedEol::Mac => coding::FixedEol::Mac,
                    }),
                    DumpRegisteredEol::Subsidiaries(names) => {
                        coding::RegisteredEol::Subsidiaries(names.map(|name| load_sym_id(&name)))
                    }
                },
                aliases: match &spec.aliases {
                    DumpAliasList::Pending(names) => {
                        coding::AliasList::Pending(names.iter().map(load_sym_id).collect())
                    }
                    DumpAliasList::Materialized(value) => {
                        let value = load_coding_value(decoder, value)?;
                        if !value.is_cons() {
                            return Err(DumpError::ImageFormatError(
                                "coding alias list has no cons head".into(),
                            ));
                        }
                        coding::AliasList::Materialized(value)
                    }
                },
            })
        })
        .collect::<Result<Vec<_>, DumpError>>()?;
    CodingSystemManager::from_registry_snapshot(coding::RegistrySnapshot {
        attrs,
        specs,
        bindings: dcsm
            .bindings
            .iter()
            .map(|(name, spec)| (load_sym_id(name), *spec as usize))
            .collect(),
        definition_order: dcsm.definition_order_syms.iter().map(load_sym_id).collect(),
        priority: dcsm.priority_syms.iter().map(load_sym_id).collect(),
        keyboard_coding: dcsm.keyboard_coding_sym.as_ref().map(load_sym_id),
        terminal_coding: dcsm.terminal_coding_sym.as_ref().map(load_sym_id),
        sjis_coding: dcsm.sjis_coding_sym.as_ref().map(load_sym_id),
        big5_coding: dcsm.big5_coding_sym.as_ref().map(load_sym_id),
    })
    .map_err(DumpError::ImageFormatError)
}

pub(crate) fn load_charset_registry(decoder: &mut LoadDecoder, dcr: &DumpCharsetRegistry) {
    let mut snapshot = CharsetRegistrySnapshot {
        charsets: dcr
            .charsets
            .iter()
            .map(|info| CharsetInfoSnapshot {
                id: info.id,
                name: info.name_sym.as_ref().map(load_sym_id).unwrap_or_else(|| {
                    neovm_value::intern::intern(
                        info.name
                            .as_deref()
                            .expect("legacy charset dump entry missing name"),
                    )
                }),
                dimension: info.dimension,
                code_space: info.code_space,
                min_code: info.min_code,
                max_code: info.max_code,
                iso_final_char: info.iso_final_char,
                iso_revision: info.iso_revision,
                emacs_mule_id: info.emacs_mule_id,
                ascii_compatible_p: info.ascii_compatible_p,
                supplementary_p: info.supplementary_p,
                unified_p: info.unified_p,
                invalid_code: info.invalid_code,
                unify_map: decoder.load_value(&info.unify_map),
                method: match &info.method {
                    DumpCharsetMethod::Offset(offset) => CharsetMethodSnapshot::Offset(*offset),
                    DumpCharsetMethod::Map(map_name) => {
                        CharsetMethodSnapshot::Map(map_name.clone())
                    }
                    DumpCharsetMethod::Subset(subset) => CharsetMethodSnapshot::Subset(
                        neovm_text::emacs_core::charset::CharsetSubsetSpecSnapshot {
                            parent: subset.parent_sym.as_ref().map(load_sym_id).unwrap_or_else(
                                || {
                                    neovm_value::intern::intern(
                                        subset
                                            .parent
                                            .as_deref()
                                            .expect("legacy charset subset missing parent"),
                                    )
                                },
                            ),
                            parent_min_code: subset.parent_min_code,
                            parent_max_code: subset.parent_max_code,
                            offset: subset.offset,
                        },
                    ),
                    DumpCharsetMethod::SupersetSyms(members) => CharsetMethodSnapshot::Superset(
                        members
                            .iter()
                            .map(|(name, offset)| (load_sym_id(name), *offset))
                            .collect(),
                    ),
                    DumpCharsetMethod::Superset(members) => CharsetMethodSnapshot::Superset(
                        members
                            .iter()
                            .map(|(name, offset)| (neovm_value::intern::intern(name), *offset))
                            .collect(),
                    ),
                },
                plist: if info.plist_syms.is_empty() {
                    info.plist
                        .iter()
                        .map(|(key, value)| {
                            (neovm_value::intern::intern(key), decoder.load_value(value))
                        })
                        .collect()
                } else {
                    info.plist_syms
                        .iter()
                        .map(|(key, value)| (load_sym_id(key), decoder.load_value(value)))
                        .collect()
                },
            })
            .collect(),
        priority: if dcr.priority_syms.is_empty() {
            dcr.priority
                .iter()
                .map(|name| neovm_value::intern::intern(name))
                .collect()
        } else {
            dcr.priority_syms.iter().map(load_sym_id).collect()
        },
        emacs_mule_order: dcr
            .emacs_mule_order_syms
            .as_ref()
            .map(|names| names.iter().map(load_sym_id).collect())
            .unwrap_or_default(),
        emacs_mule_tables: (
            dcr.emacs_mule_tables
                .0
                .iter()
                .map(|name| name.as_ref().map(load_sym_id))
                .collect::<Vec<_>>()
                .try_into()
                .expect("charset image validates 256 Mule charset slots"),
            dcr.emacs_mule_tables
                .1
                .clone()
                .try_into()
                .expect("charset image validates 256 Mule byte-width slots"),
        ),
        priority_identities: dcr
            .priority_identity_syms
            .as_ref()
            .map(|names| names.iter().map(load_sym_id).collect()),
        aliases: dcr.alias_syms.as_ref().map(|aliases| {
            aliases
                .iter()
                .map(|(alias, target)| (load_sym_id(alias), load_sym_id(target)))
                .collect()
        }),
        iso_designations: dcr.iso_designation_syms.as_ref().map(|entries| {
            entries
                .iter()
                .map(|(key, name)| (*key, load_sym_id(name)))
                .collect()
        }),
        published_names: dcr.published_names.as_ref().map(|names| {
            names
                .iter()
                .map(|(identity, published)| (load_sym_id(identity), load_sym_id(published)))
                .collect()
        }),
        binding_slots: dcr.binding_slots.as_ref().map(|records| {
            records
                .iter()
                .map(|(name, identity, slot)| (load_sym_id(name), load_sym_id(identity), *slot))
                .collect()
        }),
        plist_slots: dcr.plist_slots.as_ref().map(|slots| {
            slots
                .iter()
                .map(|slot| {
                    slot.as_ref().map(|pairs| {
                        pairs
                            .iter()
                            .map(|(key, value)| (load_sym_id(key), decoder.load_value(value)))
                            .collect()
                    })
                })
                .collect()
        }),
        plist_lisp: dcr.plist_lisp.as_ref().map(|slots| {
            slots
                .iter()
                .map(|slot| slot.as_ref().map(|value| decoder.load_value(value)))
                .collect()
        }),
        iso2022_members: dcr
            .iso2022_members
            .as_ref()
            .map(|names| names.iter().map(load_sym_id).collect()),
        // The dump does not carry the in-session Viso epoch. A reload starts
        // at 0 with an empty bind map, so the first use keeps the dumped
        // safe vector.
        iso2022_epoch: 0,
        iso2022_coding_epochs: Vec::new(),
        iso2022_coding_members: Vec::new(),
        next_id: dcr.next_id,
        // The binary dump does not carry GNU's `Vcharset_non_preferred_head`
        // boundary; a freshly loaded session reproduces GNU's dumped default
        // (only `ascii` preferred -> non-ASCII BMP chars classify as `unicode`),
        // and `set-charset-priority` / `set-language-environment` reset it at
        // runtime. Index 1 == everything after `ascii` (priority[0]) is
        // non-preferred, matching `CharsetRegistry::new`.
        non_preferred_head: Some(1),
    };
    // Version-1 charset sections recorded only global priority. Preserve
    // their existing Mule order approximation once at load; newly written
    // sections and live snapshots carry exact definition chronology instead.
    if dcr.emacs_mule_order_syms.is_none() {
        let mule_members: std::collections::HashSet<_> = snapshot
            .charsets
            .iter()
            .filter(|info| info.emacs_mule_id.is_some())
            .map(|info| info.name)
            .collect();
        snapshot.emacs_mule_order = snapshot
            .priority
            .iter()
            .copied()
            .filter(|name| mule_members.contains(name))
            .collect();
    }
    restore_charset_registry(snapshot);
}

fn load_font_width(width: &DumpFontWidth) -> FontWidth {
    match width {
        DumpFontWidth::UltraCondensed => FontWidth::UltraCondensed,
        DumpFontWidth::ExtraCondensed => FontWidth::ExtraCondensed,
        DumpFontWidth::Condensed => FontWidth::Condensed,
        DumpFontWidth::SemiCondensed => FontWidth::SemiCondensed,
        DumpFontWidth::Normal => FontWidth::Normal,
        DumpFontWidth::SemiExpanded => FontWidth::SemiExpanded,
        DumpFontWidth::Expanded => FontWidth::Expanded,
        DumpFontWidth::ExtraExpanded => FontWidth::ExtraExpanded,
        DumpFontWidth::UltraExpanded => FontWidth::UltraExpanded,
    }
}

fn load_font_repertory(repertory: &DumpFontRepertory) -> FontRepertory {
    match repertory {
        DumpFontRepertory::Charset(name) => {
            FontRepertory::Charset(neovm_value::intern::intern(name))
        }
        DumpFontRepertory::CharsetSym(name) => FontRepertory::Charset(load_sym_id(name)),
        DumpFontRepertory::CharTableRanges(ranges) => {
            FontRepertory::CharTableRanges(ranges.clone())
        }
    }
}

fn load_font_spec_entry(entry: &DumpFontSpecEntry) -> FontSpecEntry {
    match entry {
        DumpFontSpecEntry::Font(spec) => FontSpecEntry::Font(StoredFontSpec {
            family: spec
                .family_sym
                .as_ref()
                .map(load_sym_id)
                .or_else(|| spec.family.as_deref().map(neovm_value::intern::intern)),
            registry: spec
                .registry_sym
                .as_ref()
                .map(load_sym_id)
                .or_else(|| spec.registry.as_deref().map(neovm_value::intern::intern)),
            lang: spec
                .lang_sym
                .as_ref()
                .map(load_sym_id)
                .or_else(|| spec.lang.as_deref().map(neovm_value::intern::intern)),
            weight: spec.weight.map(FontWeight::from_dump_code),
            slant: spec.slant.as_ref().map(load_font_slant),
            width: spec.width.as_ref().map(load_font_width),
            otf: spec.otf.as_ref().map(load_stored_otf_spec),
            size: spec.size.map(load_stored_font_size),
            definition: spec
                .definition
                .as_ref()
                .map(|definition| FontDefinitionMetadata {
                    name: load_sym_id(&definition.name),
                    encoding: load_sym_id(&definition.encoding),
                    repertory: definition.repertory.as_ref().map(load_font_repertory),
                }),
            ascii_match: load_stored_font_match_props(&spec.ascii_match),
        }),
        DumpFontSpecEntry::ExplicitNone => FontSpecEntry::ExplicitNone,
    }
}

pub(crate) fn load_fontset_registry(dfr: &DumpFontsetRegistry) {
    let snapshot = FontsetRegistrySnapshot {
        ordered_names: if dfr.ordered_names_lisp.is_empty() {
            dfr.ordered_names
                .iter()
                .map(|name| LispString::from_utf8(name))
                .collect()
        } else {
            dfr.ordered_names_lisp
                .iter()
                .map(load_lisp_string)
                .collect()
        },
        alias_to_name: if dfr.alias_to_name_lisp.is_empty() {
            dfr.alias_to_name
                .iter()
                .map(|(alias, name)| (LispString::from_utf8(alias), LispString::from_utf8(name)))
                .collect()
        } else {
            dfr.alias_to_name_lisp
                .iter()
                .map(|(alias, name)| (load_lisp_string(alias), load_lisp_string(name)))
                .collect()
        },
        fontsets: if dfr.fontsets_lisp.is_empty() {
            dfr.fontsets
                .iter()
                .map(|(name, data)| {
                    (
                        LispString::from_utf8(name),
                        FontsetDataSnapshot {
                            ranges: data
                                .ranges
                                .iter()
                                .map(|range| FontsetRangeEntrySnapshot {
                                    from: range.from,
                                    to: range.to,
                                    entries: range
                                        .entries
                                        .iter()
                                        .map(load_font_spec_entry)
                                        .collect(),
                                })
                                .collect(),
                            fallback: data
                                .fallback
                                .as_ref()
                                .map(|entries| entries.iter().map(load_font_spec_entry).collect()),
                            ascii: data.ascii.as_ref().map(load_lisp_string),
                        },
                    )
                })
                .collect()
        } else {
            dfr.fontsets_lisp
                .iter()
                .map(|(name, data)| {
                    (
                        load_lisp_string(name),
                        FontsetDataSnapshot {
                            ranges: data
                                .ranges
                                .iter()
                                .map(|range| FontsetRangeEntrySnapshot {
                                    from: range.from,
                                    to: range.to,
                                    entries: range
                                        .entries
                                        .iter()
                                        .map(load_font_spec_entry)
                                        .collect(),
                                })
                                .collect(),
                            fallback: data
                                .fallback
                                .as_ref()
                                .map(|entries| entries.iter().map(load_font_spec_entry).collect()),
                            ascii: data.ascii.as_ref().map(load_lisp_string),
                        },
                    )
                })
                .collect()
        },
        generation: dfr.generation,
    };
    crate::emacs_core::eval::lifecycle::restore_fontset_registry(snapshot);
}

fn load_color(c: &DumpColor) -> Color {
    // No `terminal` in the dump, and none is wanted: a realized terminal colour
    // is the index `tty-color-desc` returned for a palette that a *terminal*
    // registered, and a dump is written in batch with no terminal at all. The
    // face table is re-realized per frame by
    // `sync_runtime_face_table_from_frame_lisp_faces`, which is where the index
    // is filled in.
    Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
        terminal: None,
    }
}

fn load_font_slant(s: &DumpFontSlant) -> FontSlant {
    match s {
        DumpFontSlant::Normal => FontSlant::Normal,
        DumpFontSlant::Italic => FontSlant::Italic,
        DumpFontSlant::Oblique => FontSlant::Oblique,
        DumpFontSlant::ReverseItalic => FontSlant::ReverseItalic,
        DumpFontSlant::ReverseOblique => FontSlant::ReverseOblique,
    }
}

fn load_face(decoder: &mut LoadDecoder, df: &DumpFace) -> Face {
    Face {
        // Retained color input is reconstructed from the frame's authoritative
        // Lisp face vectors when its runtime face table is synchronized.
        color_specifications: Default::default(),
        foreground: df.foreground.map(|c| load_color(&c)),
        background: df.background.map(|c| load_color(&c)),
        family: df
            .family_value
            .as_ref()
            .map(|value| decoder.load_value(value))
            .or_else(|| df.family.as_ref().map(Value::string)),
        height: df.height.as_ref().map(|h| match h {
            DumpFaceHeight::Absolute(n) => FaceHeight::Absolute(*n),
            DumpFaceHeight::Relative(f) => FaceHeight::Relative(*f),
        }),
        weight: df.weight.map(FontWeight::from_dump_code),
        slant: df.slant.as_ref().map(load_font_slant),
        underline: if df.underline_disabled {
            FaceDecoration::Disabled
        } else if let Some(u) = &df.underline {
            FaceDecoration::Enabled(Underline {
                style: match u.style {
                    DumpUnderlineStyle::Line => UnderlineStyle::Line,
                    DumpUnderlineStyle::Wave => UnderlineStyle::Wave,
                    DumpUnderlineStyle::Dot => UnderlineStyle::Dots,
                    DumpUnderlineStyle::Dash => UnderlineStyle::Dashes,
                    DumpUnderlineStyle::DoubleLine => UnderlineStyle::DoubleLine,
                },
                color: u.color.map(|c| load_color(&c)),
                position: u
                    .position
                    .map(|pixels_above| UnderlinePosition::DescentLine {
                        pixels_above: pixels_above.max(0) as u32,
                    })
                    .unwrap_or(UnderlinePosition::FontMetric),
            })
        } else {
            FaceDecoration::Unspecified
        },
        overline: df.overline,
        strike_through: df.strike_through,
        box_border: if df.box_disabled {
            FaceDecoration::Disabled
        } else if let Some(b) = df.box_border.as_ref() {
            FaceDecoration::Enabled(BoxBorder {
                color: b.color.map(|c| load_color(&c)),
                width: b.width,
                vertical_width: b.vertical_width,
                style: match b.style {
                    DumpBoxStyle::Simple => BoxStyle::Simple,
                    DumpBoxStyle::Flat => BoxStyle::Flat,
                    DumpBoxStyle::Raised => BoxStyle::Raised,
                    DumpBoxStyle::Pressed => BoxStyle::Pressed,
                },
            })
        } else {
            FaceDecoration::Unspecified
        },
        inverse_video: df.inverse_video,
        stipple: df
            .stipple_value
            .as_ref()
            .map(|value| decoder.load_value(value))
            .or_else(|| df.stipple.as_ref().map(Value::string)),
        extend: df.extend,
        inherit: {
            // Dump legacy schema: Vec<symbol-name>. Reconstruct as a
            // single symbol if exactly one, or a face_ref list otherwise,
            // matching GNU's LFACE_INHERIT_INDEX value shape.
            let syms: Vec<Value> = if !df.inherit_syms.is_empty() {
                df.inherit_syms
                    .iter()
                    .map(|name| Value::from_sym_id(load_sym_id(name)))
                    .collect()
            } else {
                df.inherit
                    .iter()
                    .map(|name| Value::from_sym_id(neovm_value::intern::intern(name.as_str())))
                    .collect()
            };
            match syms.len() {
                0 => None,
                1 => Some(syms[0]),
                _ => Some(Value::list(syms)),
            }
        },
        overstrike: df.overstrike,
        doc: df
            .doc_value
            .as_ref()
            .map(|value| decoder.load_value(value))
            .or_else(|| df.doc.as_ref().map(Value::string)),
        overline_color: None,
        strike_through_color: None,
        distant_foreground: None,
        foundry: df
            .foundry_value
            .as_ref()
            .map(|value| decoder.load_value(value))
            .or_else(|| df.foundry.as_ref().map(Value::string)),
        fontset: df
            .fontset_value
            .as_ref()
            .map(|value| decoder.load_value(value)),
        width: None,
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn load_face_table(decoder: &mut LoadDecoder, dft: &DumpFaceTable) -> FaceTable {
    if !dft.face_ids.is_empty() {
        FaceTable::from_dump_sym_ids(
            dft.face_ids
                .iter()
                .map(|(k, f)| (load_sym_id(k), load_face(decoder, f)))
                .collect(),
        )
    } else {
        FaceTable::from_dump(
            dft.faces
                .iter()
                .map(|(k, f)| (k.clone(), load_face(decoder, f)))
                .collect(),
        )
    }
}

pub(crate) fn load_rectangle(dr: &DumpRectangleState) -> RectangleState {
    RectangleState {
        killed: dr.killed.iter().map(load_lisp_string).collect(),
    }
}

pub(crate) fn load_kmacro(decoder: &mut LoadDecoder, dkm: &DumpKmacroManager) -> KmacroManager {
    KmacroManager {
        macro_ring: dkm
            .macro_ring
            .iter()
            .map(|m| m.iter().map(|value| decoder.load_value(value)).collect())
            .collect(),
        counter: dkm.counter,
        counter_format: dkm
            .counter_format_lisp
            .as_ref()
            .map(load_lisp_string)
            .or_else(|| {
                dkm.counter_format
                    .as_ref()
                    .map(|text| crate::emacs_core::builtins::plain_str_to_lisp_string(text, true))
            })
            .unwrap_or_else(|| neovm_value::heap_types::LispString::from_utf8("%d")),
    }
}

pub(crate) fn load_register_manager(
    decoder: &mut LoadDecoder,
    drm: &DumpRegisterManager,
) -> RegisterManager {
    let registers: HashMap<char, RegisterContent> = drm
        .registers
        .iter()
        .map(|(c, r)| {
            (
                *c,
                match r {
                    DumpRegisterContent::Text {
                        data,
                        size,
                        size_byte,
                    } => RegisterContent::Text(LispString::from_dump(
                        data.clone(),
                        *size,
                        *size_byte,
                    )),
                    DumpRegisterContent::Number(n) => RegisterContent::Number(*n),
                    DumpRegisterContent::Marker(v) => {
                        RegisterContent::Marker(decoder.load_value(v))
                    }
                    DumpRegisterContent::Rectangle(lines) => {
                        RegisterContent::Rectangle(lines.iter().map(load_lisp_string).collect())
                    }
                    DumpRegisterContent::FrameConfig(v) => {
                        RegisterContent::FrameConfig(decoder.load_value(v))
                    }
                    DumpRegisterContent::File(s) => RegisterContent::File(load_lisp_string(s)),
                    DumpRegisterContent::KbdMacro(keys) => RegisterContent::KbdMacro(
                        keys.iter().map(|value| decoder.load_value(value)).collect(),
                    ),
                },
            )
        })
        .collect();
    RegisterManager::from_dump(registers)
}

#[allow(clippy::mutable_key_type)] // restores exact Lisp bookmark-key semantics
pub(crate) fn load_bookmark_manager(dbm: &DumpBookmarkManager) -> BookmarkManager {
    let bookmarks: HashMap<neovm_edit::emacs_core::bookmark::BookmarkKey, Bookmark> =
        if !dbm.bookmarks_lisp.is_empty() {
            dbm.bookmarks_lisp
                .iter()
                .map(|(k, b)| {
                    (
                        neovm_edit::emacs_core::bookmark::BookmarkKey::from_lisp_string(
                            &load_lisp_string(k),
                        ),
                        Bookmark {
                            name: load_lisp_string(&b.name),
                            filename: b.filename.as_ref().map(load_lisp_string),
                            position: LispCharPos1::from_one_based_usize(b.position),
                            front_context: b.front_context.as_ref().map(load_lisp_string),
                            rear_context: b.rear_context.as_ref().map(load_lisp_string),
                            annotation: b.annotation.as_ref().map(load_lisp_string),
                            handler: b.handler.as_ref().map(load_lisp_string),
                        },
                    )
                })
                .collect()
        } else {
            dbm.bookmarks
                .iter()
                .map(|(k, b)| {
                    (
                        neovm_edit::emacs_core::bookmark::BookmarkKey::from_lisp_string(
                            &crate::emacs_core::builtins::plain_str_to_lisp_string(k, true),
                        ),
                        Bookmark {
                            name: load_lisp_string(&b.name),
                            filename: b.filename.as_ref().map(load_lisp_string),
                            position: LispCharPos1::from_one_based_usize(b.position),
                            front_context: b.front_context.as_ref().map(load_lisp_string),
                            rear_context: b.rear_context.as_ref().map(load_lisp_string),
                            annotation: b.annotation.as_ref().map(load_lisp_string),
                            handler: b.handler.as_ref().map(load_lisp_string),
                        },
                    )
                })
                .collect()
        };
    BookmarkManager::from_dump(bookmarks, dbm.recent.iter().map(load_lisp_string).collect())
}

pub(crate) fn load_abbrev_manager(dam: &DumpAbbrevManager) -> AbbrevManager {
    let tables: HashMap<SymId, AbbrevTable> = if !dam.tables_syms.is_empty() {
        dam.tables_syms
            .iter()
            .map(|(sym, t)| {
                (
                    load_sym_id(sym),
                    AbbrevTable {
                        name: load_lisp_string(&t.name),
                        abbrevs: t
                            .abbrevs
                            .iter()
                            .map(|(k, a)| {
                                (
                                    load_lisp_string(k),
                                    Abbrev {
                                        expansion: load_lisp_string(&a.expansion),
                                        hook: a.hook.as_ref().map(load_lisp_string),
                                        count: a.count,
                                        system: a.system,
                                    },
                                )
                            })
                            .collect(),
                        parent: t.parent.as_ref().map(load_lisp_string),
                        case_fixed: t.case_fixed,
                        enable_quoting: t.enable_quoting,
                    },
                )
            })
            .collect()
    } else {
        dam.tables
            .iter()
            .map(|(k, t)| {
                (
                    intern::intern(k),
                    AbbrevTable {
                        name: load_lisp_string(&t.name),
                        abbrevs: t
                            .abbrevs
                            .iter()
                            .map(|(k, a)| {
                                (
                                    load_lisp_string(k),
                                    Abbrev {
                                        expansion: load_lisp_string(&a.expansion),
                                        hook: a.hook.as_ref().map(load_lisp_string),
                                        count: a.count,
                                        system: a.system,
                                    },
                                )
                            })
                            .collect(),
                        parent: t.parent.as_ref().map(load_lisp_string),
                        case_fixed: t.case_fixed,
                        enable_quoting: t.enable_quoting,
                    },
                )
            })
            .collect()
    };
    let global_table_sym = dam
        .global_table_sym
        .map(|sym| load_sym_id(&sym))
        .unwrap_or_else(|| intern::intern_lisp_string(&load_lisp_string(&dam.global_table_name)));
    AbbrevManager::from_dump(tables, global_table_sym, dam.abbrev_mode)
}

pub(crate) fn load_interactive_registry(
    decoder: &mut LoadDecoder,
    dir: &DumpInteractiveRegistry,
) -> InteractiveRegistry {
    let specs: HashMap<SymId, InteractiveSpec> = dir
        .specs
        .iter()
        .map(|(k, s)| {
            (
                load_sym_id(k),
                InteractiveSpec {
                    spec: decoder.load_value(&s.spec),
                },
            )
        })
        .collect();
    InteractiveRegistry::from_dump(specs)
}

pub(crate) fn load_watcher_list(
    decoder: &mut LoadDecoder,
    dwl: &DumpVariableWatcherList,
) -> VariableWatcherList {
    let watchers: FxHashMap<SymId, Vec<VariableWatcher>> = dwl
        .watchers
        .iter()
        .map(|(k, callbacks)| {
            (
                load_sym_id(k),
                callbacks
                    .iter()
                    .map(|v| VariableWatcher {
                        callback: decoder.load_value(v),
                    })
                    .collect(),
            )
        })
        .collect();
    VariableWatcherList::from_dump(watchers)
}

#[cfg(test)]
#[path = "convert/tests/convert_test.rs"]
mod tests;

/// Carrier park: drop the pdump load remaps (fresh-thread values).
pub(crate) fn reset_carrier_tls() {
    PDUMP_LOAD_NAME_REMAP.with(|slot| *slot.borrow_mut() = None);
    PDUMP_LOAD_SYM_REMAP.with(|slot| *slot.borrow_mut() = None);
    PDUMP_LOAD_SYM_IDENTITY.with(|slot| slot.set(false));
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        h,
        PDUMP_LOAD_NAME_REMAP.with(|slot| slot.borrow().is_some() as u64),
    );
    neovm_value::tls_fingerprint::mix(h, PDUMP_LOAD_SYM_IDENTITY.with(|slot| slot.get() as u64));
    neovm_value::tls_fingerprint::mix(
        h,
        PDUMP_LOAD_SYM_REMAP.with(|slot| slot.borrow().is_some() as u64),
    );
}

/// A1 test-surface rows (post-split option A, peer sign-off batch).
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support {
    use super::*;

    pub fn dump_custom_manager(cm: &CustomManager) -> DumpCustomManager {
        super::dump_custom_manager(cm)
    }

    pub fn load_custom_manager(dcm: &DumpCustomManager) -> CustomManager {
        super::load_custom_manager(dcm)
    }
}
