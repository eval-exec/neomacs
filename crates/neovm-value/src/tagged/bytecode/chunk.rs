//! Bytecode storage definitions and their storage-owned impls (T1).
//!
//! The storage vocabulary and every impl that depends only on it live here:
//! construction, clone, the pure projections and the assembly helpers. All
//! decoder/verifier/sealer/VM/JIT policy stays in `emacs_core::bytecode`; the
//! upper module reaches the policy methods through its extension trait and
//! everything else through these inherent impls (an upper crate may not add
//! an inherent impl on a type defined here after the crate move).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering as AtomicOrdering};

use crate::forward::OwnerPlainCell;
use crate::heap_types::LispString;
use crate::intern::SymId;
use crate::tagged::value::ValueKind;

use super::decode_data::StackProof;
use super::function_slots::{FunctionParams, StackDepth};
use super::opcode::Op;
use super::{LambdaParams, Value};

#[cfg(feature = "jit")]
use super::Runtime;

#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug)]
#[doc(hidden)]
pub struct DecodedGnuCode {
    pub(crate) ops: Vec<Op>,
    pub(crate) byte_offset_map: Vec<GnuByteOffsetMapEntry>,
    /// Result of `verify_stack_effects` for these instructions, proven once
    /// at decode against the owning function's entry depth and `max_stack`.
    pub(crate) stack_verified: bool,
}

impl DecodedGnuCode {
    /// Layout pin. The field stays `pub(crate)`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub const fn offset_of_ops() -> usize {
        std::mem::offset_of!(Self, ops)
    }

    /// Layout pin. The field stays `pub(crate)`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub const fn offset_of_byte_offset_map() -> usize {
        std::mem::offset_of!(Self, byte_offset_map)
    }

    /// Layout pin. The field stays `pub(crate)`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub const fn offset_of_stack_verified() -> usize {
        std::mem::offset_of!(Self, stack_verified)
    }
}

/// Lazily decoded IR for a GNU byte-code string.
///
/// Loading validates each byte-code string once before installing this cell,
/// so initialization here is infallible unless the decoder itself regresses.
/// Keeping the cell behind a box costs one pointer in every bytecode object
/// and allocates the synchronization state only for GNU-backed functions.
#[derive(Debug)]
#[repr(C)]
#[doc(hidden)]
pub struct LazyGnuCode {
    // Keep this first, with DecodedGnuCode's original payload unchanged:
    // run_loop inlines its projections, and their layout affects regalloc.
    pub(crate) decoded: OnceLock<DecodedGnuCode>,
    /// Immutable proof shared by closure clones and concurrent readers.
    /// Initialized inside `decoded.get_or_init`, before publishing decoded;
    /// every reader acquires decoded before consulting this sibling cell.
    pub(crate) proof: OnceLock<StackProof>,
    /// Source-invariant iterative admission, excluding the per-instance env.
    /// Append only: decoded/proof offsets are used by inlined VM projections.
    pub(crate) iterative_admission: OnceLock<Option<IterativeArgRange>>,
    /// Source-invariant `nmjit` SSA candidacy memo, appended beside
    /// `iterative_admission` so polymorphic non-candidates hit on the same
    /// cache line with one relaxed byte load and zero registry probes:
    /// - `0`: unknown (first open-era call classifies once)
    /// - `1`: permanently ineligible (absorbing)
    /// - `2`: eligible SSA candidate
    pub(crate) nmjit_ssa_memo: std::sync::atomic::AtomicU8,
    /// Memoized escape class for an unadmitted GNU byte-code body, stamped
    /// with the same [`OwnerAdmissionGeneration`] as `owner_admission`: `0` =
    /// never computed, else `((generation as u16) << 8) | (class_u8 as u16)`.
    /// Fits in the padding after `nmjit_ssa_memo` (`#[repr(C)]`). Stored with
    /// `Release`, loaded with `Acquire`.
    pub(crate) owner_escape_class: AtomicU16,
    /// Memoized owner-local admission: an upper policy's answer over the
    /// decoded instructions and the constants of the instance that computed
    /// it, with the key it holds under (the policy generation and, for an
    /// answer that depends on variable shapes, the World's variable-shape
    /// clock). The upper policy owns the encoding; `0` = never computed.
    /// Stored with `Release`, loaded with `Acquire`: that pair orders the word
    /// itself and, for an answer that names them, the resolved slots in
    /// `owner_var_cells`, initialized before it. The decoded payload it
    /// summarizes is guarded by its own `OnceLock` (`decoded`). Unlike the
    /// set-once cells above it is overwritten, by an answer under a newer key.
    pub(crate) owner_admission: AtomicU64,
    /// The resolved `varref` slots of an owner-admitted body (PVM step 5a):
    /// one per constant index, `Some` where a `varref` names the constant.
    /// Set once, by the first admission that resolved them; valid while
    /// `owner_admission` holds the upper policy's answer that names them for
    /// the World's current shape clock.
    pub(crate) owner_var_cells: OnceLock<Box<[Option<OwnerVarCell>]>>,
}

/// One resolved `varref` slot of a byte-code body a parallel owner runs (PVM
/// step 5a): the constant's symbol and its admitted projection, recorded
/// when the body was admitted at a shape clock. A slot is used only while
/// the function's admission memo holds the upper policy's "admitted reads"
/// answer for the World's current clock, and only for a `varref` whose
/// constant is the slot's symbol.
///
/// `make-closure` instances share their prototype's `LazyGnuCode`, so they
/// share the memo and these slots while having constant vectors of their
/// own. An instance whose `varref` constant differs from the resolving
/// instance's is admitted on its sibling's answer; its symbol misses the
/// slot's at every read, which then takes the table read and, for a variable
/// the table refuses, a per-op ticket. That is correct and only slower, and
/// the compiler never emits it (a `varref` constant is never in the captured
/// prefix `make-closure` replaces).
///
/// Single World: the memo key (policy generation, shape clock) and the slots
/// carry no World identity. They rest on a function's `LazyGnuCode` being
/// reachable from one World only: a byte-code object lives in one World's
/// heap, and its clones (the only sharers of the cell) are made there. Two
/// Worlds whose shape clocks happen to coincide must never run one cell.
/// Debug builds check every slot read against the live cell
/// (`plain_reads::debug_assert_admitted_shape_is_live`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct OwnerVarCell {
    sym: SymId,
    cell: OwnerPlainCell,
}

impl OwnerVarCell {
    #[inline]
    #[doc(hidden)]
    pub fn new(sym: SymId, cell: OwnerPlainCell) -> Self {
        Self { sym, cell }
    }

    /// The `varref` constant's symbol.
    #[inline(always)]
    #[doc(hidden)]
    pub fn sym(self) -> SymId {
        self.sym
    }

    /// Its admitted projection.
    #[inline(always)]
    #[doc(hidden)]
    pub fn cell(self) -> OwnerPlainCell {
        self.cell
    }
}

/// The generation of the upper owner-local admission policy a memoized
/// answer in [`LazyGnuCode`] was computed under: `1..=127`, so that it fits
/// in the low byte of the admission word with `0` reserved for "never
/// computed".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct OwnerAdmissionGeneration(u8);

impl OwnerAdmissionGeneration {
    /// # Panics
    /// At compile time (in a `const` item) or at run time when `generation`
    /// is outside `1..=127`.
    #[doc(hidden)]
    pub const fn new(generation: u8) -> Self {
        assert!(
            generation >= 1 && generation <= 127,
            "owner admission generation must be in 1..=127"
        );
        Self(generation)
    }

    /// The generation number.
    #[doc(hidden)]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl LazyGnuCode {
    #[doc(hidden)]
    pub const NMJIT_SSA_MEMO_UNKNOWN: u8 = 0;
    #[doc(hidden)]
    pub const NMJIT_SSA_MEMO_INELIGIBLE: u8 = 1;
    #[doc(hidden)]
    pub const NMJIT_SSA_MEMO_CANDIDATE: u8 = 2;

    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            decoded: OnceLock::new(),
            proof: OnceLock::new(),
            iterative_admission: OnceLock::new(),
            nmjit_ssa_memo: std::sync::atomic::AtomicU8::new(Self::NMJIT_SSA_MEMO_UNKNOWN),
            owner_escape_class: AtomicU16::new(0),
            owner_admission: AtomicU64::new(0),
            owner_var_cells: OnceLock::new(),
        }
    }

    /// Ready-state projection for the hot decoded path: `Some` once the
    /// payload is published. Inline on purpose: a decoded hit costs one
    /// atomic load and a reference, never an out-of-line ready/cold factory
    /// call. Only a `None` here may enter the upper cold decode boundary
    /// (`decode_lazy_gnu_code`), which is where the constant slice and the
    /// byte-offset map are built.
    #[inline]
    #[doc(hidden)]
    pub fn decoded_ready(&self) -> Option<&DecodedGnuCode> {
        self.decoded.get()
    }

    /// SEAL read: the published decoded payload, if any.
    #[inline]
    #[doc(hidden)]
    pub fn decoded(&self) -> Option<&DecodedGnuCode> {
        self.decoded.get()
    }

    /// SEAL read: the published stack proof, if any.
    #[inline]
    #[doc(hidden)]
    pub fn proof(&self) -> Option<&StackProof> {
        self.proof.get()
    }

    /// SEAL read: the published iterative admission range, if any.
    #[inline]
    #[doc(hidden)]
    pub fn iterative_admission(&self) -> Option<&Option<IterativeArgRange>> {
        self.iterative_admission.get()
    }

    /// Lock-free read of the per-source `nmjit` SSA candidacy memo.
    #[inline(always)]
    #[doc(hidden)]
    pub fn nmjit_ssa_memo(&self) -> u8 {
        self.nmjit_ssa_memo
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Permanently memoize this GNU source as ineligible for `nmjit` SSA
    /// compilation (absorbing).
    #[inline]
    #[doc(hidden)]
    pub fn set_nmjit_ssa_ineligible(&self) {
        self.nmjit_ssa_memo.store(
            Self::NMJIT_SSA_MEMO_INELIGIBLE,
            std::sync::atomic::Ordering::Release,
        );
    }

    /// Memoize this GNU source as an eligible `nmjit` SSA candidate if not
    /// already marked permanently ineligible.
    #[inline]
    #[doc(hidden)]
    pub fn set_nmjit_ssa_candidate(&self) {
        let _ = self.nmjit_ssa_memo.compare_exchange(
            Self::NMJIT_SSA_MEMO_UNKNOWN,
            Self::NMJIT_SSA_MEMO_CANDIDATE,
            std::sync::atomic::Ordering::Release,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// SEAL read: the memoized owner-local admission word (`0`: never
    /// computed); the upper policy decodes it under its key.
    ///
    /// `Acquire` pairs with the `Release` in
    /// [`Self::publish_owner_admission_word`], so the word is never a data
    /// race between the writer and the owners that read it between their
    /// tickets, and a word that names the resolved slots is read after them.
    /// It does not guard the decoded instructions: those are published once
    /// through `decoded`'s `OnceLock`, and a reader reaches them through that
    /// cell.
    #[inline(always)]
    #[doc(hidden)]
    pub fn owner_admission_word(&self) -> u64 {
        self.owner_admission.load(AtomicOrdering::Acquire)
    }

    /// SEAL: publish an owner-local admission word, replacing any other.
    ///
    /// # Safety
    /// `word` is the upper owner-local admission policy's encoding of its
    /// answer for exactly the decoded instructions published in `decoded`
    /// and the constants of the instance it classified, under the key the
    /// word names; an answer that names the resolved slots holds for every
    /// slot in [`Self::owner_var_cells`] at that key. A wrong "admitted" lets a
    /// parallel owner run an instruction outside its owner-local set without
    /// a ticket, or read a variable through a slot that is not its admitted
    /// projection.
    #[inline]
    #[doc(hidden)]
    pub unsafe fn publish_owner_admission_word(&self, word: u64) {
        self.owner_admission.store(word, AtomicOrdering::Release);
    }

    /// SEAL read: the resolved `varref` slots, once set.
    #[inline(always)]
    #[doc(hidden)]
    pub fn owner_var_cells(&self) -> Option<&[Option<OwnerVarCell>]> {
        self.owner_var_cells.get().map(|cells| &cells[..])
    }

    /// SEAL: set the resolved `varref` slots unless they are set; returns the
    /// slots the cell holds (`cells` or the earlier ones).
    ///
    /// # Safety
    /// Every `Some` slot of `cells` names its symbol's admitted projection
    /// in the World that owns this function, at the shape clock the caller
    /// classified at. A reader uses a slot only under a published word that
    /// re-establishes this for every slot the cell holds at the reader's
    /// clock ([`Self::publish_owner_admission_word`]).
    #[inline]
    #[doc(hidden)]
    pub unsafe fn owner_var_cells_or_init(
        &self,
        cells: Box<[Option<OwnerVarCell>]>,
    ) -> &[Option<OwnerVarCell>] {
        &self.owner_var_cells.get_or_init(|| cells)[..]
    }

    /// SEAL read: the memoized escape-class tag (`TicketEscapeClass as u8`)
    /// for an unadmitted body computed under `generation`, or `None` when not
    /// yet computed or computed under another generation.
    #[inline]
    #[doc(hidden)]
    pub fn peek_owner_escape_class(&self, generation: OwnerAdmissionGeneration) -> Option<u8> {
        let stamp = self.owner_escape_class.load(AtomicOrdering::Acquire);
        ((stamp >> 8) == u16::from(generation.get())).then_some((stamp & 0xFF) as u8)
    }

    /// Store the memoized escape-class tag (`TicketEscapeClass as u8`) for an
    /// unadmitted body under `generation`.
    #[inline]
    #[doc(hidden)]
    pub fn store_owner_escape_class(&self, generation: OwnerAdmissionGeneration, class_tag: u8) {
        let stamp = (u16::from(generation.get()) << 8) | u16::from(class_tag);
        self.owner_escape_class
            .store(stamp, AtomicOrdering::Release);
    }

    /// Layout pin. The field stays `pub(crate)`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub const fn offset_of_decoded() -> usize {
        std::mem::offset_of!(Self, decoded)
    }

    /// Layout pin. The field stays `pub(crate)`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub const fn offset_of_proof() -> usize {
        std::mem::offset_of!(Self, proof)
    }

    /// SEAL: publish decoded + proof together in the existing order.
    ///
    /// # Safety
    /// the returned StackProof is the verifier's result for exactly the
    /// returned ops, and `DecodedGnuCode::stack_verified` may be true only
    /// when that same proof is the verifier's result for exactly these ops:
    /// once the payload is published, the VM trusts the flag.
    #[doc(hidden)]
    pub unsafe fn decoded_or_init_with(
        &self,
        init: impl FnOnce() -> (DecodedGnuCode, StackProof),
    ) -> &DecodedGnuCode {
        self.decoded.get_or_init(|| {
            let (decoded, proof) = init();
            let _ = self.proof.set(proof);
            decoded
        })
    }

    /// SEAL: set-once iterative admission proof.
    ///
    /// # Safety
    /// Some(range) only when the upper admission analysis proved sealed +
    /// verified ops, no rest param, and nonrest <= max_stack <=
    /// ITERATIVE_FRAME_LIMIT for this source; None (refusal) is always
    /// allowed.
    #[doc(hidden)]
    pub unsafe fn init_iterative_admission(&self, range: Option<IterativeArgRange>) {
        let _ = self.iterative_admission.set(range);
    }
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct IterativeArgRange {
    pub(crate) required: u16,
    pub(crate) nonrest: u16,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct GnuByteOffsetMapEntry {
    pub byte_offset: usize,
    pub instruction_index: usize,
}

/// One piece of evidence used for structural byte-code equality and hashing.
///
/// This is deliberately named a "part", not a GNU closure "slot": Neomacs
/// keeps some execution state (notably the captured environment) beside the
/// GNU-compatible slot projection.  Consumers must compare that state too,
/// because it affects execution even when it has no independently observable
/// GNU slot.
#[derive(Clone, Copy, Debug)]
pub enum ByteCodeStructuralPart<'a> {
    /// GNU's observable pseudovector size.  Keeping shape in the sequence
    /// makes it impossible for a consumer to forget the `ASIZE` comparison.
    ObservableSlotCount(usize),
    /// A Lisp value compared, hashed and keyed as any other.
    Value(Value),
    /// The GNU bytecode string, byte-exact.
    Bytes(&'a [u8]),
    /// Decoded instructions of a function with no retained GNU bytes.
    Ops(&'a [Op]),
    /// The constants vector, element-wise like a Lisp vector.
    Values(&'a [Value]),
    /// A docstring, under GNU string equality: characters, bytes, contents.
    Text(&'a LispString),
    /// An optional structural part that is not present.
    Absent,
}

/// Allocation-free iterator over a byte-code function's structural evidence.
#[doc(hidden)]
pub struct ByteCodeStructuralParts<'a> {
    pub(crate) fixed: std::array::IntoIter<ByteCodeStructuralPart<'a>, 8>,
    pub(crate) extras: std::slice::Iter<'a, Value>,
}

/// A compiled bytecode function.
#[derive(Debug)]
pub struct ByteCodeFunction {
    /// Runtime identity of the source code object, preserved by `make-closure`.
    pub(crate) source_id: u64,
    /// The bytecode instructions.
    ///
    /// Private. [`Self::set_ops`] and [`Self::ops_mut`] clear `ops_sealed`
    /// and `stack_verified`. `Clone` and the make-closure image copy both.
    ops: Vec<Op>,
    /// Whether `ops` is `seal_ops`-normalized (trailing `Return`, in-bounds
    /// branch targets, in-range `Constant` indices). Set exclusively by the
    /// decode installers; the unchecked-fetch driver refuses eager
    /// instruction vectors without it, so a hand-assembled chunk can never
    /// reach an unchecked read. Lazy GNU-backed IR needs no marker: the
    /// deferred decoder is its only writer.
    pub(crate) ops_sealed: bool,
    /// Whether `verify_stack_effects` proved these eager instructions'
    /// operand-stack behavior against `max_stack` and the entry depth. Not
    /// serialized: recomputed wherever eager instructions are installed. The
    /// lazy path stores its proof beside the decoded instructions instead.
    pub(crate) stack_verified: bool,
    /// Constant pool: values referenced by Constant/VarRef/VarSet/etc.
    /// `LispValueVec` so a pdump load can alias the pool directly in the
    /// mapped image instead of materializing an owned Vec per function.
    ///
    /// Private. [`Self::set_constants`] and [`Self::constants_mut`] clear
    /// `ops_sealed` and `stack_verified`. `Clone` copies both; the
    /// make-closure image copies them and installs the instance pool.
    constants: crate::tagged::header::LispValueVec,
    /// Maximum stack depth needed (for pre-allocation).
    ///
    /// Private. [`Self::set_max_stack`] clears `ops_sealed` and
    /// `stack_verified`. `Clone` and the make-closure image copy both.
    max_stack: StackDepth,
    /// Parameter specification.
    ///
    /// Private. [`Self::set_params`] clears the execution certificate.
    /// Entry depth depends on this value. `Clone` and the make-closure
    /// image copy it and keep the certificate.
    params: FunctionParams,
    /// Original GNU byte-code slot 0 value.
    ///
    /// Lexical byte-code uses an integer arg descriptor here, while old-style
    /// dynamic byte-code uses an arglist.  Bytecomp's inliner distinguishes
    /// those cases through `(aref fn 0)`, so this must round-trip exactly.
    ///
    /// Private. [`Self::set_arglist`] clears the execution certificate.
    /// A fixnum arglist selects params-on-stack entry depth.
    arglist: Value,
    /// Whether the function was compiled with lexical binding enabled.
    ///
    /// Private. [`Self::set_lexical`] clears the execution certificate.
    /// Lexical binding changes verifier entry depth.
    lexical: bool,
    /// For closures: captured lexical environment as a cons alist.
    ///
    /// Private. [`Self::set_env`] clears the execution certificate.
    /// A present environment changes verifier entry depth. The make-closure
    /// image writes this place directly and keeps the certificate: lexical
    /// prototypes already have params on the stack, so the captured env does
    /// not change entry depth.
    env: Option<Value>,
    /// GNU `.elc` bytecode stores branch targets as byte offsets.
    /// Decoded runtime uses instruction indices, so GNU-decoded functions
    /// retain a sorted byte-offset -> instruction-index table for `switch`.
    ///
    /// GNU does not allocate a hash table for this: it executes directly from
    /// the byte string.  Keep Neomacs' bridge representation compact and cheap
    /// to restore; `Bswitch` is the only runtime user.
    ///
    /// Crate-private. A write cannot change a shared lazy cell: its map is
    /// decoded from the byte string, and this Vec is cloned per value.
    pub(crate) gnu_byte_offset_map: Option<Vec<GnuByteOffsetMapEntry>>,
    /// Original GNU-format bytecode bytes from the .elc file or `make-byte-code`
    /// call.  NeoVM normally executes from `ops` (decoded IR), but elisp code
    /// like `byte-compile-make-closure` does `(aref FUN 1)` to read the raw
    /// bytecode string and pass it to `make-byte-code` for closure prototype
    /// generation.  Without preserving the original bytes, those round-trips
    /// produce empty bytecode functions.
    ///
    /// Private. [`Self::set_gnu_bytecode_bytes`] replaces a shared lazy cell
    /// with a cold one, so a clone's bytes are not decoded into the prototype.
    gnu_bytecode_bytes: Option<crate::tagged::header::LispByteVec>,
    /// Optional docstring.
    pub docstring: Option<LispString>,
    /// Optional documentation form (e.g., oclosure type symbol in slot 4).
    pub doc_form: Option<Value>,
    /// Interactive spec from GNU closure slot 5 (CLOSURE_INTERACTIVE).
    /// Can be a string code, a form to evaluate, or a vector [spec, modes].
    pub interactive: Option<Value>,
    /// GNU closure pseudovector size for observable sequence operations.
    ///
    /// GNU `make-byte-code` allocates a vector with exactly the number of
    /// arguments supplied, then marks it as `PVEC_CLOSURE`.  Explicit nil slots
    /// therefore still count for `length`, `aref`, `append`, printing, etc.
    pub closure_slot_count: usize,
    /// GNU accepts `&rest ELEMENTS` after the interactive slot.  They have no
    /// execution significance, but remain observable through closure slots.
    pub extra_slots: Vec<Value>,
    /// Runtime tiering/profiling state (the JIT path): a handle SHARED with
    /// every `make-closure` instance of this source (same lifetime as
    /// `source_id`). NOT part of the dumped representation — pure runtime
    /// state, started cold each session. Present only under the `jit`
    /// feature. See `jit::Runtime`.
    ///
    /// `None` ONLY on a pdump stub (see [`Self::is_pdump_stub`]): stubs are
    /// baked byte-for-byte into the dump image, and `None` is the one
    /// process-independent bit pattern an `Arc`-backed handle has. Every
    /// executable function carries `Some`; read through
    /// [`Self::jit_runtime`], never the field.
    #[cfg(feature = "jit")]
    pub(crate) runtime: Option<Runtime>,
    /// Present for GNU-backed functions whose validated decoded IR has been
    /// released until first execution. One pointer (an `Arc`), so ordinary
    /// bytecode objects continue to fit the existing 384-byte arena slot —
    /// and SHARED by `clone` (i.e. by every `make-closure` instance of one
    /// prototype): the decoded IR depends only on the original bytes, the
    /// constant-pool LENGTH and the stack contract, all of which the clone
    /// copies unchanged, so re-decoding per instance was pure waste (1,366
    /// decodes = 8% of the type-sim window; GNU runs its byte string directly
    /// and never pays a decode at all).
    pub(crate) lazy_gnu_code: Option<std::sync::Arc<LazyGnuCode>>,
}

impl ByteCodeFunction {
    /// Layout pin. The field stays `pub(crate)`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub const fn offset_of_lazy_gnu_code() -> usize {
        std::mem::offset_of!(Self, lazy_gnu_code)
    }

    /// Layout pin. The field is private; the certificate accessors own it.
    #[doc(hidden)]
    pub const fn offset_of_ops() -> usize {
        std::mem::offset_of!(Self, ops)
    }

    /// Layout pin. The field is private; the certificate accessors own it.
    #[doc(hidden)]
    pub const fn offset_of_constants() -> usize {
        std::mem::offset_of!(Self, constants)
    }

    /// Layout pin. The field is private; the certificate accessors own it.
    #[doc(hidden)]
    pub const fn offset_of_max_stack() -> usize {
        std::mem::offset_of!(Self, max_stack)
    }

    /// Layout pin. The field is private; the certificate accessors own it.
    #[doc(hidden)]
    pub const fn offset_of_params() -> usize {
        std::mem::offset_of!(Self, params)
    }

    /// Layout pin. The field is private; the certificate accessors own it.
    #[doc(hidden)]
    pub const fn offset_of_arglist() -> usize {
        std::mem::offset_of!(Self, arglist)
    }

    /// Layout pin. The field is private; the certificate accessors own it.
    #[doc(hidden)]
    pub const fn offset_of_lexical() -> usize {
        std::mem::offset_of!(Self, lexical)
    }

    /// Layout pin. The field is private; the certificate accessors own it.
    #[doc(hidden)]
    pub const fn offset_of_env() -> usize {
        std::mem::offset_of!(Self, env)
    }

    /// Layout pin. The field is private; [`Self::set_gnu_bytecode_bytes`] owns it.
    #[doc(hidden)]
    pub const fn offset_of_gnu_bytecode_bytes() -> usize {
        std::mem::offset_of!(Self, gnu_bytecode_bytes)
    }

    /// Layout pin. The field is crate-private; [`Self::set_gnu_byte_offset_map`] assigns it.
    #[doc(hidden)]
    pub const fn offset_of_gnu_byte_offset_map() -> usize {
        std::mem::offset_of!(Self, gnu_byte_offset_map)
    }
}

#[cfg(any(test, feature = "test-support"))]
static BYTECODE_FUNCTION_CLONE_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_bytecode_function_clone_count_for_test() {
    BYTECODE_FUNCTION_CLONE_COUNT.store(0, Ordering::Relaxed);
}

/// Test-only: count a whole-function copy made without `Clone` (the
/// in-place `make-closure` instance writer).
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn note_bytecode_function_clone_for_test() {
    BYTECODE_FUNCTION_CLONE_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn bytecode_function_clone_count_for_test() -> usize {
    BYTECODE_FUNCTION_CLONE_COUNT.load(Ordering::Relaxed)
}

static NEXT_SOURCE_ID: AtomicU64 = AtomicU64::new(1);

#[doc(hidden)]
pub fn fresh_bytecode_source_id() -> u64 {
    NEXT_SOURCE_ID.fetch_add(1, AtomicOrdering::Relaxed)
}

impl IterativeArgRange {
    /// PC1-D constructor for the upper admission analysis.
    #[inline]
    #[doc(hidden)]
    pub const fn new(required: u16, nonrest: u16) -> Self {
        Self { required, nonrest }
    }

    /// Copy the admission bounds as `(required, nonrest)`.
    ///
    /// The pair is the only cross-crate view of these fields. A caller that
    /// compares arity keeps that comparison; this reader does not decide it.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[inline]
    pub(crate) fn bounds_for_test(&self) -> (u16, u16) {
        (self.required, self.nonrest)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn accepts(self, nargs: usize) -> bool {
        let required = usize::from(self.required);
        let nonrest = usize::from(self.nonrest);
        // Installation proved required <= nonrest <= u16::MAX.
        // Values below required wrap above this bounded interval's width.
        debug_assert!(required <= nonrest);
        nargs.wrapping_sub(required) <= nonrest - required
    }
}

impl DecodedGnuCode {
    /// The instruction a jump-table value outside the proof's admitted set
    /// names: a GNU byte offset resolved through the byte-offset map exactly
    /// as the checked driver resolves every hit, or (natively indexed code)
    /// the value itself. Only a table mutated after sealing gets here.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn unadmitted_switch_target(&self, raw: i64) -> Option<usize> {
        let raw_addr = usize::try_from(raw).ok()?;
        let map = &self.byte_offset_map;
        if map.is_empty() {
            return Some(raw_addr);
        }
        map.binary_search_by_key(&raw_addr, |entry| entry.byte_offset)
            .ok()
            .map(|index| map[index].instruction_index)
    }
}

impl GnuByteOffsetMapEntry {
    pub const fn new(byte_offset: usize, instruction_index: usize) -> Self {
        Self {
            byte_offset,
            instruction_index,
        }
    }
}

impl<'a> Iterator for ByteCodeStructuralParts<'a> {
    type Item = ByteCodeStructuralPart<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.fixed.next().or_else(|| {
            self.extras
                .next()
                .copied()
                .map(ByteCodeStructuralPart::Value)
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.fixed.len() + self.extras.len();
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for ByteCodeStructuralParts<'_> {}
impl std::iter::FusedIterator for ByteCodeStructuralParts<'_> {}

fn arglist_value_from_params(params: &LambdaParams) -> Value {
    let mut elements = Vec::new();
    for sym in &params.required {
        elements.push(Value::from_sym_id(*sym));
    }
    if !params.optional.is_empty() {
        elements.push(Value::symbol("&optional"));
        for sym in &params.optional {
            elements.push(Value::from_sym_id(*sym));
        }
    }
    if let Some(rest) = params.rest {
        elements.push(Value::symbol("&rest"));
        elements.push(Value::from_sym_id(rest));
    }
    Value::list(elements)
}

// `TaggedHeap::alloc_bytecode_instance` (`make-closure`) copies the same
// fields in place; its exhaustive destructure keeps the two in step.
impl Clone for ByteCodeFunction {
    #[inline(never)]
    fn clone(&self) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        note_bytecode_function_clone_for_test();

        // A stub must be materialized before anything clones it (print and
        // make-closure both go through the chokepoint); a cloned stub would
        // carry `runtime: None` into an arena object where only debug
        // asserts guard the invariant.
        debug_assert!(
            !self.is_pdump_stub(),
            "cloning an unmaterialized pdump stub"
        );

        Self {
            source_id: self.source_id,
            ops: self.ops.clone(),
            ops_sealed: self.ops_sealed,
            stack_verified: self.stack_verified,
            constants: self.constants.clone(),
            max_stack: self.max_stack,
            params: self.params.clone(),
            arglist: self.arglist,
            lexical: self.lexical,
            env: self.env,
            gnu_byte_offset_map: self.gnu_byte_offset_map.clone(),
            gnu_bytecode_bytes: self.gnu_bytecode_bytes.clone(),
            docstring: self.docstring.clone(),
            doc_form: self.doc_form,
            interactive: self.interactive,
            closure_slot_count: self.closure_slot_count,
            extra_slots: self.extra_slots.clone(),
            // A clone SHARES the source's tiering state (heat, feedback,
            // compiled leaf, patched-prefix record): `make-closure` clones the
            // prototype per instantiation, and per-instance state meant closure
            // code never tiered. Overturns the earlier "starts cold" rule — see
            // `jit::Runtime`. The identity this follows is `source_id` above.
            #[cfg(feature = "jit")]
            runtime: self.runtime.clone(),
            // Shares the deferred-decode cell (see the field doc).
            lazy_gnu_code: self.lazy_gnu_code.clone(),
        }
    }
}

impl ByteCodeFunction {
    pub fn new(params: impl Into<FunctionParams>) -> Self {
        let params = params.into();
        let arglist = match &params {
            FunctionParams::Named(params) => arglist_value_from_params(params),
            FunctionParams::Stack(template) => Value::fixnum(template.raw()),
            FunctionParams::Dynamic(arglist) => arglist.value(),
        };
        Self {
            source_id: fresh_bytecode_source_id(),
            ops: Vec::new(),
            ops_sealed: false,
            stack_verified: false,
            constants: Vec::new().into(),
            max_stack: StackDepth::ZERO,
            params,
            arglist,
            lexical: false,
            env: None,
            gnu_byte_offset_map: None,
            gnu_bytecode_bytes: None,
            docstring: None,
            doc_form: None,
            interactive: None,
            closure_slot_count: 4,
            extra_slots: Vec::new(),
            #[cfg(feature = "jit")]
            runtime: Some(Runtime::new()),
            lazy_gnu_code: None,
        }
    }

    /// Test-only forge of the saved-image marker shape: no resident ops and
    /// the sealed marker set. Callers go through
    /// `neovm_value::test_support::authority::forge_pdump_marker_ops_for_test`.
    pub fn forge_pdump_marker_ops_for_test(&mut self) {
        self.ops.clear();
        self.ops_sealed = true;
    }

    /// Whether `executable_ops` returns `seal_ops`-normalized instructions.
    ///
    /// This is the release-safety gate for the unchecked-fetch dispatch
    /// driver; see the field documentation on [`Self::ops_sealed`].
    #[inline(always)]
    #[doc(hidden)]
    pub fn executes_sealed_ops(&self) -> bool {
        self.lazy_gnu_code.is_some() || self.ops_sealed
    }

    /// A lazy pdump stub awaiting materialization from its mapped extras.
    ///
    /// The discriminator is the SEALED-EMPTY niche: `seal_ops` appends a
    /// trailing `Return` unconditionally (decode.rs), so every genuinely
    /// sealed function has at least one op; the lazy-GNU arms leave
    /// `ops_sealed` false. `ops_sealed && ops.is_empty()` is therefore
    /// unconstructible except by the dump's baked stub template
    /// (`baked_stub_template` in `pdump::mapped_heap`). Two plain field
    /// loads — cheap enough for the `get_bytecode_data` chokepoint, and safe
    /// under the GC's plain reads because the concurrent tracer never touches
    /// mapped bytecode data (its arm defers to the mutator-side legs).
    ///
    /// On a stub, `closure_slot_count` carries the extras region LENGTH (the
    /// materializer and the GC stub walker need it; a stub has no observable
    /// closure slots — every reader goes through the chokepoint, which
    /// materializes first).
    ///
    /// The stub is the form of a mapped `ByteCodeObj` carrying an extras
    /// region: no per-function allocations, no decoded state, and — since
    /// the dump-time bake — no process-specific bit pattern at all
    /// (`runtime` is `None`), so the dump writes those exact bytes into the
    /// image and the loader writes NOTHING into bytecode struct spans.
    /// `source_id` 0 is a debug second-witness (real ids start at 1).
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_pdump_stub(&self) -> bool {
        self.ops_sealed && self.ops.is_empty()
    }

    /// Decoded instructions that are resident now, without materializing a
    /// cold function. Used by heap diagnostics and capacity accounting.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn resident_ops(&self) -> &[Op] {
        match &self.lazy_gnu_code {
            Some(lazy) => lazy
                .decoded
                .get()
                .map(|decoded| decoded.ops.as_slice())
                .unwrap_or_default(),
            None => &self.ops,
        }
    }

    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn resident_ops_capacity(&self) -> usize {
        match &self.lazy_gnu_code {
            Some(lazy) => lazy
                .decoded
                .get()
                .map(|decoded| decoded.ops.capacity())
                .unwrap_or(0),
            None => self.ops.capacity(),
        }
    }

    /// Resident GNU offset map without forcing deferred IR initialization.
    #[inline]
    pub(crate) fn resident_gnu_byte_offset_map(&self) -> Option<&[GnuByteOffsetMapEntry]> {
        match &self.lazy_gnu_code {
            Some(lazy) => lazy
                .decoded
                .get()
                .map(|decoded| decoded.byte_offset_map.as_slice())
                .filter(|map| !map.is_empty()),
            None => self.gnu_byte_offset_map.as_deref(),
        }
    }

    #[inline]
    pub(crate) fn resident_gnu_byte_offset_map_capacity(&self) -> usize {
        match &self.lazy_gnu_code {
            Some(lazy) => lazy
                .decoded
                .get()
                .map(|decoded| decoded.byte_offset_map.capacity())
                .unwrap_or(0),
            None => self.gnu_byte_offset_map.as_ref().map_or(0, Vec::capacity),
        }
    }

    /// The structural evidence for this function: GNU's observable shape and
    /// closure slots, in GNU's order, plus the environment this port keeps
    /// beside the constants vector.
    ///
    /// GNU's `internal_equal_1` compares a `PVEC_CLOSURE` element-wise
    /// (src/fns.c:2984-2998 in emacs-31.1) and `sxhash_obj` hashes it through
    /// `sxhash_vector` (:5525-5536); `equal` hash tables therefore key on the
    /// same elements.  Neomacs stores those elements in typed fields, so
    /// `equal`, its fallible twin, `sxhash-equal` and the `equal`-table key
    /// all read THIS sequence rather than each re-deriving the schema:
    ///
    /// | part | GNU representation  | Neomacs structural evidence             |
    /// |------|---------------------|------------------------------------------|
    /// | 0    | pseudovector ASIZE  | `ObservableSlotCount`                    |
    /// | 1    | arglist             | `Value`                                  |
    /// | 2    | bytecode string     | `Bytes`, or `Ops` when none is retained  |
    /// | 3    | constants vector    | `Values`                                 |
    /// | 4    | inside constants    | captured `env`: `Value`, else `Absent`   |
    /// | 5    | max stack depth     | `Value` (a fixnum)                       |
    /// | 6    | docstring / form    | `Text`, `Value`, or `Absent`             |
    /// | 7    | interactive spec    | `Value` or `Absent`                      |
    /// | 8..  | `&rest ELEMENTS`    | `Value` each                             |
    ///
    /// `Absent` is distinct from a present `nil`: `Op::MakeClosure` stores
    /// `Some(lexenv)`, and a closure over no variables has a present, `nil`
    /// environment that `(aref FN 2)` reports as `nil` rather than as the
    /// constants vector.  A function with no retained GNU bytes compares its
    /// decoded instructions instead, so two functions with different code are
    /// never equal even though GNU's slot 1 would be `nil` for both.
    #[doc(hidden)]
    pub fn structural_parts(&self) -> ByteCodeStructuralParts<'_> {
        use ByteCodeStructuralPart as Part;

        ByteCodeStructuralParts {
            fixed: [
                Part::ObservableSlotCount(self.observable_closure_slot_count()),
                Part::Value(self.arglist),
                match &self.gnu_bytecode_bytes {
                    Some(bytes) => Part::Bytes(bytes.as_slice()),
                    None => Part::Ops(&self.ops),
                },
                Part::Values(self.constants.as_slice()),
                self.env.map_or(Part::Absent, Part::Value),
                Part::Value(self.max_stack.value()),
                match (self.doc_form, &self.docstring) {
                    (Some(form), _) => Part::Value(form),
                    (None, Some(doc)) => Part::Text(doc),
                    (None, None) => Part::Absent,
                },
                self.interactive.map_or(Part::Absent, Part::Value),
            ]
            .into_iter(),
            extras: self.extra_slots.iter(),
        }
    }

    pub fn observable_closure_slot_count(&self) -> usize {
        let mut count = self.closure_slot_count.max(4);
        if self.docstring.is_some() || self.doc_form.is_some() {
            count = count.max(5);
        }
        if self.interactive.is_some() {
            count = count.max(6);
        }
        if !self.extra_slots.is_empty() {
            count = count.max(6 + self.extra_slots.len());
        }
        count
    }

    /// Add a constant to the pool and return its index.
    /// Deduplicates by value equality for symbols and integers.
    pub fn add_constant(&mut self, value: Value) -> u16 {
        // Check for existing constant (simple dedup for common types)
        for (i, existing) in self.constants.iter().enumerate() {
            match (value.kind(), existing.kind()) {
                (ValueKind::Fixnum(a), ValueKind::Fixnum(b)) if a == b => return i as u16,
                (ValueKind::Symbol(a), ValueKind::Symbol(b)) if a == b => return i as u16,
                (ValueKind::Symbol(a), ValueKind::Symbol(b)) if a == b => return i as u16,
                (ValueKind::Symbol(a), ValueKind::Symbol(b)) if a == b => return i as u16,
                (ValueKind::Nil, ValueKind::Nil) => return i as u16,
                (ValueKind::T, ValueKind::T) => return i as u16,
                (ValueKind::Symbol(a), ValueKind::Symbol(b)) if a == b => return i as u16,
                _ => {}
            }
        }
        let idx = self.constants.len() as u16;
        self.clear_execution_certificate();
        self.constants.ensure_owned().push(value);
        self.reinstall_lazy_gnu_code();
        idx
    }

    /// Add a symbol name to the constant pool and return its index.
    ///
    /// The bytecode compiler has no obarray; the loader publishes the
    /// constants through `intern_member_symbols_in` (its ByteCode branch),
    /// which is where GNU's `intern`-on-read effect lands.
    pub fn add_symbol(&mut self, name: &str) -> u16 {
        self.add_constant(Value::from_sym_id(crate::intern::intern(name)))
    }

    /// Emit an instruction.
    pub fn emit(&mut self, op: Op) {
        self.clear_execution_certificate();
        self.ops.push(op);
        self.reinstall_lazy_gnu_code();
    }

    /// Current instruction count (used for jump target calculation).
    pub fn current_offset(&self) -> u32 {
        self.ops.len() as u32
    }

    /// Patch a jump target at the given instruction index.
    pub fn patch_jump(&mut self, instr_idx: u32, target: u32) {
        let idx = instr_idx as usize;
        match &mut self.ops[idx] {
            Op::Goto(addr)
            | Op::GotoIfNil(addr)
            | Op::GotoIfNotNil(addr)
            | Op::GotoIfNilElsePop(addr)
            | Op::GotoIfNotNilElsePop(addr)
            | Op::PushConditionCase(addr)
            | Op::PushConditionCaseRaw(addr)
            | Op::PushCatch(addr) => {
                *addr = target;
            }
            _ => panic!("patch_jump on non-jump instruction at {}", idx),
        }
        // The borrow of `ops` ends with the match. A retarget is a new
        // instruction vector for the seal and the stack proof.
        self.clear_execution_certificate();
        self.reinstall_lazy_gnu_code();
    }
}

impl ByteCodeFunction {
    fn clear_execution_certificate(&mut self) {
        self.ops_sealed = false;
        self.stack_verified = false;
    }

    /// Replace a shared lazy decode with a cold cell. Eager code has none.
    /// `set_env` and a decoded `set_max_stack` do not call this: those keep
    /// the Arc, and the live shape is checked against the proof at use.
    fn reinstall_lazy_gnu_code(&mut self) {
        if self.lazy_gnu_code.is_some() {
            self.lazy_gnu_code = Some(std::sync::Arc::new(LazyGnuCode::new()));
        }
    }

    /// Instruction vector. The unchecked driver reads this only after
    /// [`Self::executes_sealed_ops`] and the stack proof.
    #[inline(always)]
    pub fn ops(&self) -> &Vec<Op> {
        &self.ops
    }

    /// Replace the instruction vector and drop the execution certificate.
    #[inline]
    pub fn set_ops(&mut self, ops: Vec<Op>) {
        self.clear_execution_certificate();
        self.ops = ops;
        self.reinstall_lazy_gnu_code();
    }

    /// Mutable instruction vector. Clears `ops_sealed` and `stack_verified`.
    #[inline]
    pub fn ops_mut(&mut self) -> &mut Vec<Op> {
        self.clear_execution_certificate();
        self.reinstall_lazy_gnu_code();
        &mut self.ops
    }

    /// Constant pool.
    #[inline(always)]
    pub fn constants(&self) -> &crate::tagged::header::LispValueVec {
        &self.constants
    }

    /// Replace the constant pool and drop the execution certificate.
    #[inline]
    pub fn set_constants(&mut self, constants: crate::tagged::header::LispValueVec) {
        self.clear_execution_certificate();
        self.constants = constants;
        self.reinstall_lazy_gnu_code();
    }

    /// Mutable constant pool. Clears `ops_sealed` and `stack_verified`.
    #[inline]
    pub fn constants_mut(&mut self) -> &mut crate::tagged::header::LispValueVec {
        self.clear_execution_certificate();
        self.reinstall_lazy_gnu_code();
        &mut self.constants
    }

    /// Replace leading constant values. The pool length, the ops, the lazy
    /// cell, and the execution certificate stay.
    ///
    /// Constant values never enter that certificate. `seal_ops` reads only
    /// the pool length, and the stack proof is op arithmetic. The exception
    /// is a switch jump table: the verified driver re-checks the table at
    /// run time and signals unless the target's depth is already proved.
    pub fn overwrite_constant_prefix(&mut self, values: &[crate::value::Value]) {
        debug_assert!(values.len() <= self.constants.len());
        for (i, value) in values.iter().enumerate() {
            self.constants[i] = *value;
        }
    }

    /// Declared operand-stack depth.
    #[inline(always)]
    pub fn max_stack(&self) -> StackDepth {
        self.max_stack
    }

    /// Replace the declared stack depth and drop the execution certificate.
    #[inline]
    pub fn set_max_stack(&mut self, max_stack: StackDepth) {
        self.clear_execution_certificate();
        self.max_stack = max_stack;
        // A decoded cell stays shared so a resume clone still sees one Arc.
        // A cold cell would publish this limit into every other clone.
        if self
            .lazy_gnu_code
            .as_ref()
            .is_some_and(|lazy| lazy.decoded_ready().is_none())
        {
            self.reinstall_lazy_gnu_code();
        }
    }

    /// Parameter specification. Entry depth reads this through the getter.
    #[inline(always)]
    pub fn params(&self) -> &FunctionParams {
        &self.params
    }

    /// Replace the parameter specification and drop the execution certificate.
    #[inline]
    pub fn set_params(&mut self, params: FunctionParams) {
        self.clear_execution_certificate();
        self.params = params;
        self.reinstall_lazy_gnu_code();
    }

    /// GNU byte-code slot 0. `Value` is `Copy`.
    #[inline(always)]
    pub fn arglist(&self) -> Value {
        self.arglist
    }

    /// Replace slot 0 and drop the execution certificate.
    #[inline]
    pub fn set_arglist(&mut self, arglist: Value) {
        self.clear_execution_certificate();
        self.arglist = arglist;
        self.reinstall_lazy_gnu_code();
    }

    /// Whether this function was compiled with lexical binding.
    #[inline(always)]
    pub fn lexical(&self) -> bool {
        self.lexical
    }

    /// Replace the lexical-binding flag and drop the execution certificate.
    #[inline]
    pub fn set_lexical(&mut self, lexical: bool) {
        self.clear_execution_certificate();
        self.lexical = lexical;
        self.reinstall_lazy_gnu_code();
    }

    /// Captured lexical environment, if this value is a closure.
    #[inline(always)]
    pub fn env(&self) -> Option<Value> {
        self.env
    }

    /// Replace the captured environment and drop the execution certificate.
    #[inline]
    pub fn set_env(&mut self, env: Option<Value>) {
        self.clear_execution_certificate();
        self.env = env;
    }

    /// Original GNU byte string, when this function was loaded from one.
    #[inline(always)]
    pub fn gnu_bytecode_bytes(&self) -> Option<&crate::tagged::header::LispByteVec> {
        self.gnu_bytecode_bytes.as_ref()
    }

    /// Replace the original GNU byte string. A shared lazy cell becomes a
    /// cold cell on this value only, so these bytes are not decoded into
    /// the prototype's cell.
    #[inline]
    pub fn set_gnu_bytecode_bytes(&mut self, bytes: Option<crate::tagged::header::LispByteVec>) {
        self.gnu_bytecode_bytes = bytes;
        self.reinstall_lazy_gnu_code();
    }

    /// Remove the original GNU byte string and drop a shared lazy cell.
    #[inline]
    pub fn take_gnu_bytecode_bytes(&mut self) -> Option<crate::tagged::header::LispByteVec> {
        let bytes = self.gnu_bytecode_bytes.take();
        self.reinstall_lazy_gnu_code();
        bytes
    }

    /// Eager GNU byte-offset table. A lazy cell ignores this Vec.
    #[inline(always)]
    pub fn gnu_byte_offset_map(&self) -> Option<&[GnuByteOffsetMapEntry]> {
        self.gnu_byte_offset_map.as_deref()
    }

    /// Replace the eager GNU byte-offset table. Does not reinstall a lazy
    /// cell: the cell's map is decoded from the byte string, and this Vec is
    /// not shared with that cell.
    #[inline]
    pub fn set_gnu_byte_offset_map(&mut self, map: Option<Vec<GnuByteOffsetMapEntry>>) {
        self.gnu_byte_offset_map = map;
    }

    #[inline]
    #[doc(hidden)]
    pub fn lazy_gnu_code(&self) -> &Option<std::sync::Arc<LazyGnuCode>> {
        &self.lazy_gnu_code
    }

    /// Lock-free fast-path check for open-era Bcall tiering (`S4`): true when
    /// this callee is already memoized as permanently ineligible for `nmjit`
    /// SSA compilation. For GNU-backed `.elc` functions this reads the
    /// `nmjit_ssa_memo` byte right beside `LazyGnuCode::iterative_admission`
    /// (already hot in L1 from iterative admission); eager hand-assembled
    /// functions fall back to `RuntimeState::is_nmjit_loop_ineligible_relaxed`.
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_nmjit_ssa_ineligible_fast(&self) -> bool {
        if let Some(lazy) = self.lazy_gnu_code.as_deref() {
            lazy.nmjit_ssa_memo() == LazyGnuCode::NMJIT_SSA_MEMO_INELIGIBLE
        } else if let Some(rt) = self.runtime.as_deref() {
            rt.is_nmjit_loop_ineligible_relaxed()
        } else {
            true
        }
    }

    /// Lock-free check whether this GNU source was already classified as an
    /// eligible `nmjit` SSA candidate (avoids re-scanning ops while warming).
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_nmjit_ssa_candidate_memo(&self) -> bool {
        self.lazy_gnu_code
            .as_deref()
            .is_some_and(|lazy| lazy.nmjit_ssa_memo() == LazyGnuCode::NMJIT_SSA_MEMO_CANDIDATE)
    }

    /// Mirror permanent `nmjit` SSA ineligibility onto the per-source
    /// `LazyGnuCode` memo cell when present.
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn mark_nmjit_ssa_ineligible_memo(&self) {
        if let Some(lazy) = self.lazy_gnu_code.as_deref() {
            lazy.set_nmjit_ssa_ineligible();
        }
    }

    /// Record positive `nmjit` SSA candidacy onto the per-source `LazyGnuCode`
    /// memo cell when present (never overwrites `INELIGIBLE`).
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn mark_nmjit_ssa_candidate_memo(&self) {
        if let Some(lazy) = self.lazy_gnu_code.as_deref() {
            lazy.set_nmjit_ssa_candidate();
        }
    }
    #[inline]
    #[doc(hidden)]
    pub fn ops_sealed(&self) -> bool {
        self.ops_sealed
    }
    /// # Safety
    /// `seal_ops` succeeded on exactly `self.ops`.
    #[doc(hidden)]
    pub unsafe fn mark_ops_sealed(&mut self) {
        self.ops_sealed = true;
    }
    #[doc(hidden)]
    pub fn clear_ops_sealed(&mut self) {
        self.ops_sealed = false;
    }
    /// PC11-F raw place accessor for core's raw template initializer.
    ///
    /// # Safety
    /// `this` must point to a valid, live `ByteCodeFunction`.
    #[doc(hidden)]
    pub unsafe fn ops_sealed_ptr(this: *mut Self) -> *mut bool {
        // SAFETY: the caller guarantees `this` is a valid object.
        unsafe { &raw mut (*this).ops_sealed }
    }
    /// Place of `ops` for an initializer that writes the field before the
    /// object is a live value. Writing the place does not clear the
    /// execution certificate: there is no `&mut self`, and the caller sets
    /// `ops_sealed` itself.
    ///
    /// # Safety
    /// `this` is aligned for `ByteCodeFunction` and the `ops` place is valid to write.
    #[doc(hidden)]
    pub unsafe fn ops_ptr(this: *mut Self) -> *mut Vec<Op> {
        // SAFETY: the caller guarantees the place.
        unsafe { &raw mut (*this).ops }
    }
    /// Place of `constants`. Same contract as [`Self::ops_ptr`].
    ///
    /// # Safety
    /// `this` is aligned for `ByteCodeFunction` and the `constants` place is valid to write.
    #[doc(hidden)]
    pub unsafe fn constants_ptr(this: *mut Self) -> *mut crate::tagged::header::LispValueVec {
        // SAFETY: the caller guarantees the place.
        unsafe { &raw mut (*this).constants }
    }
    /// Place of `params` for the pdump stub initializer. Writing the place
    /// does not clear the execution certificate: there is no `&mut self`.
    ///
    /// # Safety
    /// `this` is aligned for `ByteCodeFunction` and the `params` place is valid to write.
    #[doc(hidden)]
    pub unsafe fn params_ptr(this: *mut Self) -> *mut FunctionParams {
        // SAFETY: the caller guarantees the place.
        unsafe { &raw mut (*this).params }
    }
    /// Place of `env`. Same contract as [`Self::params_ptr`].
    ///
    /// # Safety
    /// `this` is aligned for `ByteCodeFunction` and the `env` place is valid to write.
    #[doc(hidden)]
    pub unsafe fn env_ptr(this: *mut Self) -> *mut Option<Value> {
        // SAFETY: the caller guarantees the place.
        unsafe { &raw mut (*this).env }
    }
    /// Place of `gnu_bytecode_bytes` for the pdump stub initializer.
    /// Writing the place does not reinstall a lazy cell: there is no
    /// `&mut self`.
    ///
    /// # Safety
    /// `this` is aligned for `ByteCodeFunction` and the place is valid to write.
    #[doc(hidden)]
    pub unsafe fn gnu_bytecode_bytes_ptr(
        this: *mut Self,
    ) -> *mut Option<crate::tagged::header::LispByteVec> {
        // SAFETY: the caller guarantees the place.
        unsafe { &raw mut (*this).gnu_bytecode_bytes }
    }
    /// Place of `gnu_byte_offset_map` for the pdump stub initializer.
    /// Writing the place does not reinstall a lazy cell: there is no
    /// `&mut self`.
    ///
    /// # Safety
    /// `this` is aligned for `ByteCodeFunction` and the place is valid to write.
    #[doc(hidden)]
    pub unsafe fn gnu_byte_offset_map_ptr(
        this: *mut Self,
    ) -> *mut Option<Vec<GnuByteOffsetMapEntry>> {
        // SAFETY: the caller guarantees the place.
        unsafe { &raw mut (*this).gnu_byte_offset_map }
    }
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn runtime(&self) -> &Option<Runtime> {
        &self.runtime
    }
    /// Test-support setter for the tiering handle on a bytecode function the
    /// test owns: the moved eval bench gives a local clone its own `Runtime`
    /// so a hot/cold pin does not reach the sibling copy.  The field stays
    /// `pub(crate)` with no A-prime; this method is the test-support route.
    #[cfg(all(feature = "jit", any(test, feature = "test-support")))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_jit_runtime_for_test(&mut self, runtime: Option<Runtime>) {
        self.runtime = runtime;
    }
    /// Copied identity of the SHARED JIT runtime state for the value
    /// arena-reuse test. Identity only; never rebuild a pointer from it.
    #[cfg(all(feature = "jit", any(test, feature = "test-support")))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn jit_runtime_identity_for_test(&self) -> usize {
        std::sync::Arc::as_ptr(
            &self
                .runtime
                .as_ref()
                .expect("jit runtime on a materialized function")
                .shared,
        )
        .addr()
    }
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub const RUNTIME_OFFSET: usize = core::mem::offset_of!(Self, runtime);
    #[inline]
    #[doc(hidden)]
    pub fn source_id(&self) -> u64 {
        self.source_id
    }
    #[inline]
    #[doc(hidden)]
    pub fn stack_verified(&self) -> bool {
        self.stack_verified
    }
    /// # Safety
    /// `verified` may be true only when `verify_stack_effects` proved
    /// `self.ops` at the verifier entry depth.
    #[doc(hidden)]
    pub unsafe fn set_stack_verified(&mut self, verified: bool) {
        self.stack_verified = verified;
    }
    /// Reset the deferred-GNU flags and install a fresh lazy cell.
    #[doc(hidden)]
    pub fn reset_to_deferred_gnu(&mut self) {
        self.ops_sealed = false;
        self.stack_verified = false;
        self.lazy_gnu_code = Some(std::sync::Arc::new(LazyGnuCode::new()));
    }
    /// Clear the lazy decode cell (deferred restore).
    #[doc(hidden)]
    pub fn clear_lazy_gnu_code(&mut self) {
        self.lazy_gnu_code = None;
    }
}

impl DecodedGnuCode {
    #[inline]
    #[doc(hidden)]
    pub fn byte_offset_map(&self) -> &Vec<GnuByteOffsetMapEntry> {
        &self.byte_offset_map
    }
    #[inline]
    #[doc(hidden)]
    pub fn ops(&self) -> &Vec<Op> {
        &self.ops
    }
    #[inline]
    #[doc(hidden)]
    pub fn stack_verified(&self) -> bool {
        self.stack_verified
    }
}

impl ByteCodeFunction {
    /// # Safety
    /// ops_sealed may be true only for seal_ops-normalized ops and stack_verified only after verify_stack_effects proved the ops against max_stack and the entry depth.
    #[doc(hidden)]
    pub unsafe fn from_parts(
        source_id: u64,
        ops: Vec<Op>,
        ops_sealed: bool,
        stack_verified: bool,
        constants: crate::tagged::header::LispValueVec,
        max_stack: StackDepth,
        params: FunctionParams,
        arglist: Value,
        lexical: bool,
        env: Option<Value>,
        gnu_byte_offset_map: Option<Vec<GnuByteOffsetMapEntry>>,
        gnu_bytecode_bytes: Option<crate::tagged::header::LispByteVec>,
        docstring: Option<LispString>,
        doc_form: Option<Value>,
        interactive: Option<Value>,
        closure_slot_count: usize,
        extra_slots: Vec<Value>,
    ) -> Self {
        Self {
            source_id,
            ops,
            ops_sealed,
            stack_verified,
            constants,
            max_stack,
            params,
            arglist,
            lexical,
            env,
            gnu_byte_offset_map,
            gnu_bytecode_bytes,
            docstring,
            doc_form,
            interactive,
            closure_slot_count,
            extra_slots,
            #[cfg(feature = "jit")]
            runtime: Some(Runtime::new()),
            lazy_gnu_code: None,
        }
    }

    /// Field-by-field copy `make-closure` writes into an arena slot.
    ///
    /// Built before the slot is claimed, so a panic while cloning does not
    /// leave a half-initialized object. The image keeps `ops_sealed` and
    /// `stack_verified`. The instance's constant pool is supplied at
    /// [`ByteCodeInstanceImage::write`], not copied from the prototype.
    /// The destructure is exhaustive: a new field fails here until the image
    /// carries it.
    /// Inlined so the image struct can dissolve into `make-closure` instead
    /// of a forced out-of-line temporary. The field clones stay: the closure
    /// owns its own instruction vector.
    #[inline]
    pub(crate) fn instance_image(&self) -> ByteCodeInstanceImage {
        debug_assert!(
            !self.is_pdump_stub(),
            "instantiating an unmaterialized pdump stub"
        );
        #[cfg(any(test, feature = "test-support"))]
        note_bytecode_function_clone_for_test();
        let Self {
            source_id,
            ops,
            ops_sealed,
            stack_verified,
            constants: _,
            max_stack,
            params,
            arglist,
            lexical,
            env,
            gnu_byte_offset_map,
            gnu_bytecode_bytes,
            docstring,
            doc_form,
            interactive,
            closure_slot_count,
            extra_slots,
            #[cfg(feature = "jit")]
            runtime,
            lazy_gnu_code,
        } = self;
        ByteCodeInstanceImage {
            source_id: *source_id,
            ops: ops.clone(),
            ops_sealed: *ops_sealed,
            stack_verified: *stack_verified,
            max_stack: *max_stack,
            params: params.clone(),
            arglist: *arglist,
            lexical: *lexical,
            env: *env,
            gnu_byte_offset_map: gnu_byte_offset_map.clone(),
            gnu_bytecode_bytes: gnu_bytecode_bytes.clone(),
            docstring: docstring.clone(),
            doc_form: *doc_form,
            interactive: *interactive,
            closure_slot_count: *closure_slot_count,
            extra_slots: extra_slots.clone(),
            #[cfg(feature = "jit")]
            runtime: runtime.clone(),
            lazy_gnu_code: lazy_gnu_code.clone(),
        }
    }
}

/// Owned `make-closure` image. See [`ByteCodeFunction::instance_image`].
pub(crate) struct ByteCodeInstanceImage {
    source_id: u64,
    ops: Vec<Op>,
    ops_sealed: bool,
    stack_verified: bool,
    max_stack: StackDepth,
    params: FunctionParams,
    arglist: Value,
    lexical: bool,
    env: Option<Value>,
    gnu_byte_offset_map: Option<Vec<GnuByteOffsetMapEntry>>,
    gnu_bytecode_bytes: Option<crate::tagged::header::LispByteVec>,
    docstring: Option<LispString>,
    doc_form: Option<Value>,
    interactive: Option<Value>,
    closure_slot_count: usize,
    extra_slots: Vec<Value>,
    #[cfg(feature = "jit")]
    runtime: Option<Runtime>,
    lazy_gnu_code: Option<std::sync::Arc<LazyGnuCode>>,
}

impl ByteCodeInstanceImage {
    /// # Safety
    /// `data` is uninitialized `ByteCodeFunction` storage. Every field is
    /// written exactly once through a raw field pointer. The caller must not
    /// read `data` until this returns, and must write the header before the
    /// value becomes reachable.
    pub(crate) unsafe fn write(
        self,
        data: *mut ByteCodeFunction,
        constants: crate::tagged::header::LispValueVec,
    ) {
        let Self {
            source_id,
            ops,
            ops_sealed,
            stack_verified,
            max_stack,
            params,
            arglist,
            lexical,
            env,
            gnu_byte_offset_map,
            gnu_bytecode_bytes,
            docstring,
            doc_form,
            interactive,
            closure_slot_count,
            extra_slots,
            #[cfg(feature = "jit")]
            runtime,
            lazy_gnu_code,
        } = self;
        // SAFETY: the caller guarantees `data` is uninitialized storage that
        // is not read until every field below has been written.
        unsafe {
            use std::ptr::addr_of_mut;
            addr_of_mut!((*data).source_id).write(source_id);
            addr_of_mut!((*data).ops).write(ops);
            addr_of_mut!((*data).ops_sealed).write(ops_sealed);
            addr_of_mut!((*data).stack_verified).write(stack_verified);
            addr_of_mut!((*data).constants).write(constants);
            addr_of_mut!((*data).max_stack).write(max_stack);
            addr_of_mut!((*data).params).write(params);
            addr_of_mut!((*data).arglist).write(arglist);
            addr_of_mut!((*data).lexical).write(lexical);
            addr_of_mut!((*data).env).write(env);
            addr_of_mut!((*data).gnu_byte_offset_map).write(gnu_byte_offset_map);
            addr_of_mut!((*data).gnu_bytecode_bytes).write(gnu_bytecode_bytes);
            addr_of_mut!((*data).docstring).write(docstring);
            addr_of_mut!((*data).doc_form).write(doc_form);
            addr_of_mut!((*data).interactive).write(interactive);
            addr_of_mut!((*data).closure_slot_count).write(closure_slot_count);
            addr_of_mut!((*data).extra_slots).write(extra_slots);
            #[cfg(feature = "jit")]
            addr_of_mut!((*data).runtime).write(runtime);
            addr_of_mut!((*data).lazy_gnu_code).write(lazy_gnu_code);
        }
    }
}

impl DecodedGnuCode {
    #[doc(hidden)]
    pub fn new(
        ops: Vec<Op>,
        byte_offset_map: Vec<GnuByteOffsetMapEntry>,
        stack_verified: bool,
    ) -> Self {
        Self {
            ops,
            byte_offset_map,
            stack_verified,
        }
    }
}

#[cfg(test)]
mod certificate_tests {
    use super::*;

    fn certified() -> ByteCodeFunction {
        let mut original = ByteCodeFunction::new(LambdaParams::simple(vec![]));
        original.set_ops(vec![Op::Return]);
        original.set_max_stack(StackDepth::for_test(1));
        unsafe { original.mark_ops_sealed() };
        unsafe { original.set_stack_verified(true) };
        assert!(original.ops_sealed() && original.stack_verified());
        original
    }

    fn assert_dropped(func: &ByteCodeFunction, label: &str) {
        assert!(
            !func.ops_sealed() && !func.stack_verified(),
            "{label} kept the certificate: sealed={} stack_verified={}",
            func.ops_sealed(),
            func.stack_verified()
        );
    }

    /// A `make-closure` clone copies the execution certificate. Each mutating
    /// accessor must drop both flags. The red row assigned `ops` in place and
    /// observed `sealed=true stack_verified=true`.
    #[test]
    fn mutating_ops_after_clone_drops_the_execution_certificate() {
        let original = certified();

        let mut cloned = original.clone();
        assert!(cloned.ops_sealed() && cloned.stack_verified());
        cloned.set_ops(vec![Op::List(255), Op::Return]);
        assert_dropped(&cloned, "set_ops");

        let mut cloned = original.clone();
        cloned.set_constants(Vec::<Value>::new().into());
        assert_dropped(&cloned, "set_constants");

        let mut cloned = original.clone();
        cloned.set_max_stack(StackDepth::for_test(2));
        assert_dropped(&cloned, "set_max_stack");

        let mut cloned = original.clone();
        cloned.ops_mut().push(Op::List(255));
        assert_dropped(&cloned, "ops_mut");

        let mut cloned = original.clone();
        let _ = cloned.constants_mut();
        assert_dropped(&cloned, "constants_mut");
    }
}
