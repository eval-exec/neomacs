//! Per-heap cons-write sink descriptors and engagement gate.
//!
//! `neovm-value` defines only the sink descriptor types; `neovm-eval` supplies
//! the static callback vtable and World-scoped `WorldItuWriteState` target
//! without introducing a `neovm-value -> neovm-eval` dependency.

use crate::tagged::gc::HeapIdentity;
use std::ptr::NonNull;
use std::sync::atomic::AtomicUsize;

/// Process-wide count of ITU-engaged heaps.
///
/// Fast-path gate ONLY (never sink routing). When zero, no heap anywhere in
/// the process has active ITU watches so ITU-Off cons stores skip per-heap
/// affinity probing.
pub(in crate::tagged) static ENGAGED_ITU_HEAPS: AtomicUsize = AtomicUsize::new(0);

/// Which word of a [`super::ConsCell`] is being mutated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ConsSlot {
    Car = 0,
    Cdr = 1,
}

/// Opaque reservation ticket minted by the World sink during `prepare`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct ConsWriteTicket(u64);

impl ConsWriteTicket {
    #[inline(always)]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    #[inline(always)]
    pub const fn into_raw(self) -> u64 {
        self.0
    }
}

/// Typed write route carried inside a prepared permit from the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub enum ConsWriteRoute {
    Reserved(ConsWriteTicket),
    Overflow,
}

/// Decision returned by the installed per-heap sink's `prepare` hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub enum ConsPrepareDecision {
    /// Proven zero-dependency (or non-watched) store: no receipt slot required.
    Unwatched,
    /// Watched store routed through a reserved ticket or pre-store overflow.
    Watched(ConsWriteRoute),
}

/// Static callback table supplied by `neovm-eval`.
///
/// Every callback is `unsafe extern "C" fn` so unwinding across the boundary
/// aborts immediately (no ticket hole on panic) and obeys the B5
/// no-alloc/no-poll/no-park/no-L1 contract.
#[derive(Clone, Copy)]
pub struct ConsWriteSinkVtable {
    pub prepare: unsafe extern "C" fn(
        ctx: NonNull<()>,
        cell_addr: usize,
        slot: ConsSlot,
    ) -> ConsPrepareDecision,
    pub premark: unsafe extern "C" fn(
        ctx: NonNull<()>,
        cell_addr: usize,
        slot: ConsSlot,
        ticket: ConsWriteTicket,
    ),
    pub publish: unsafe extern "C" fn(
        ctx: NonNull<()>,
        cell_addr: usize,
        slot: ConsSlot,
        ticket: ConsWriteTicket,
    ),
    pub cancel: unsafe extern "C" fn(ctx: NonNull<()>, ticket: ConsWriteTicket),
    pub bump_overflow: unsafe extern "C" fn(ctx: NonNull<()>, cell_addr: usize, slot: ConsSlot),
    pub complete_overflow: unsafe extern "C" fn(ctx: NonNull<()>, cell_addr: usize, slot: ConsSlot),
}

/// Inert per-heap sink descriptor. Constructing a `ConsWriteSink` grants no
/// write authority until published via `TaggedHeap::install_cons_write_sink`.
#[derive(Clone, Copy)]
pub struct ConsWriteSink {
    heap_identity: HeapIdentity,
    world_generation: u64,
    vtable: &'static ConsWriteSinkVtable,
    ctx: NonNull<()>,
}

impl ConsWriteSink {
    #[inline]
    pub const fn new(
        heap_identity: HeapIdentity,
        world_generation: u64,
        vtable: &'static ConsWriteSinkVtable,
        ctx: NonNull<()>,
    ) -> Self {
        Self {
            heap_identity,
            world_generation,
            vtable,
            ctx,
        }
    }

    #[inline]
    pub const fn heap_identity(self) -> HeapIdentity {
        self.heap_identity
    }

    #[inline]
    pub const fn world_generation(self) -> u64 {
        self.world_generation
    }

    #[inline]
    pub(in crate::tagged) fn same_binding(self, other: BoundConsWriteSink) -> bool {
        self.heap_identity == other.heap_identity
            && self.world_generation == other.world_generation
            && std::ptr::eq(self.vtable, other.vtable)
            && self.ctx == other.ctx
    }
}

/// Immutable per-heap sink handle minted exclusively by
/// `TaggedHeap::install_cons_write_sink` after validating `HeapIdentity`.
#[derive(Clone, Copy)]
pub struct BoundConsWriteSink {
    heap_identity: HeapIdentity,
    world_generation: u64,
    vtable: &'static ConsWriteSinkVtable,
    ctx: NonNull<()>,
}

// SAFETY: `TaggedHeap::install_cons_write_sink` requires `ctx` to point to a
// `Sync` World-scoped `WorldItuWriteState` allocation whose watch tables and
// `Pending` words outlive `TaggedHeap`, and every `vtable` callback
// (`unsafe extern "C" fn`) to use shared provenance only (serialized by World
// turn while the serial fence holds; full atomic/lock-free contract required
// before the thread fence is removed).
unsafe impl Send for BoundConsWriteSink {}
unsafe impl Sync for BoundConsWriteSink {}

impl BoundConsWriteSink {
    /// Mint a bound sink handle after validating `sink.heap_identity == heap_identity`.
    #[inline]
    pub(in crate::tagged) const fn from_validated(sink: ConsWriteSink) -> Self {
        Self {
            heap_identity: sink.heap_identity,
            world_generation: sink.world_generation,
            vtable: sink.vtable,
            ctx: sink.ctx,
        }
    }

    #[inline(always)]
    pub(super) unsafe fn prepare(self, cell_addr: usize, slot: ConsSlot) -> ConsPrepareDecision {
        unsafe { (self.vtable.prepare)(self.ctx, cell_addr, slot) }
    }

    #[inline(always)]
    pub(super) unsafe fn premark(self, cell_addr: usize, slot: ConsSlot, ticket: ConsWriteTicket) {
        unsafe { (self.vtable.premark)(self.ctx, cell_addr, slot, ticket) }
    }

    #[inline(always)]
    pub(super) unsafe fn publish(self, cell_addr: usize, slot: ConsSlot, ticket: ConsWriteTicket) {
        unsafe { (self.vtable.publish)(self.ctx, cell_addr, slot, ticket) }
    }

    #[inline(always)]
    pub(super) unsafe fn cancel(self, ticket: ConsWriteTicket) {
        unsafe { (self.vtable.cancel)(self.ctx, ticket) }
    }

    #[inline(always)]
    pub(super) unsafe fn bump_overflow(self, cell_addr: usize, slot: ConsSlot) {
        unsafe { (self.vtable.bump_overflow)(self.ctx, cell_addr, slot) }
    }

    #[inline(always)]
    pub(super) unsafe fn complete_overflow(self, cell_addr: usize, slot: ConsSlot) {
        unsafe { (self.vtable.complete_overflow)(self.ctx, cell_addr, slot) }
    }
}

/// Error returned by `TaggedHeap::install_cons_write_sink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsWriteSinkInstallError {
    HeapIdentityMismatch {
        heap: HeapIdentity,
        sink: HeapIdentity,
    },
    AlreadyBoundDifferent,
}

/// Error returned by `TaggedHeap::set_itu_cons_engaged`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsEngageError {
    SinkNotInstalled,
}

/// Dedicated error type for `TaggedHeap::verify_cons_affinity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsAffinityError {
    NotACons,
    ForeignHeap { expected: HeapIdentity },
}
