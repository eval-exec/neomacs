//! World-owned host-call roots and the serial native transport.
//!
//! Host endpoints carry metadata only. Every live root publication remains in
//! the World's existing root owner, including when no Lisp owner is parked.
//! Main borrows its display host and executes each typed request a worker
//! routes here: the selection family (C4b) and the S3b.1 families (display
//! events, frames, fonts, images, popups, platform resources). Hosted worlds
//! start Green threads (C4c), so a worker in a GUI or TUI session reaches the
//! host only through this service.

use super::super::world::{TurnRight, WorldLease};
use super::scheduler::ThreadKey;
pub(crate) use crate::host_effect::contracts::HostRequestKey;
use crate::host_effect::contracts::{
    HostRequestGeneration, HostRequestId, HostSessionId, RecordKind, RegisteredRecord,
    RegisteredRootRef, RootRecordId,
};
use neovm_value::tagged::gc::{HeapIdentity, QuiescentCollector, TaggedHeap};
use neovm_value::tagged::transport::{RootBatchError, RootBatchLease};
use neovm_value::tagged::value::TaggedValue;
use rustc_hash::FxHashMap;
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

#[allow(
    dead_code,
    reason = "owner-step adapters remain dormant until hosted qualification"
)]
mod owner_steps;
mod pending;
mod registered_payload;
mod selection;
pub(super) use owner_steps::StepKey;
pub(super) use registered_payload::RegisteredPayload;
mod pump;
mod scheduling;
mod transport;
pub(super) use pump::{MainNativeDrain, OwnerReceive};
pub(super) use scheduling::RealWaitPermit;
pub(super) use scheduling::resume_owner_step;
pub(super) use scheduling::{HostResume, dispatch_host};
pub(super) use transport::{CancelReason, NativeOutcome, NativeSettlement};

/// Monotonic per-turn identity tying a parallel owner's host-service
/// reservation to the exact `SerialTurn` that submitted it so stale
/// completions cannot match a subsequent turn (`PARALLEL-IN-HOSTED-r6` §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct SerialTurnId(NonZeroU64);

impl SerialTurnId {
    #[inline]
    pub(crate) const fn new(raw: NonZeroU64) -> Self {
        Self(raw)
    }

    #[inline]
    pub(crate) const fn get(self) -> NonZeroU64 {
        self.0
    }
}

/// Target identity of a hosted parallel owner's routed host call
/// (`PARALLEL-IN-HOSTED-r6` §2.3 & §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct ParallelTarget {
    pub(crate) owner: ThreadKey,
    pub(crate) turn: SerialTurnId,
}

impl ParallelTarget {
    #[inline]
    pub(crate) const fn new(owner: ThreadKey, turn: SerialTurnId) -> Self {
        Self { owner, turn }
    }

    #[inline]
    pub(crate) const fn owner(self) -> ThreadKey {
        self.owner
    }

    #[inline]
    pub(crate) const fn turn(self) -> SerialTurnId {
        self.turn
    }
}

/// Who asked the host service to run an effect, and therefore where the
/// settlement must be delivered. H1 names Green Baton owners; P1 adds
/// `Parallel(ParallelTarget)` without changing the Green completion path. This
/// is deliberately not a third `ThreadKey` variant: a parallel owner has no
/// Green seat, reservation or wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum HostRequester {
    Green(ThreadKey),
    Parallel(ParallelTarget),
}

/// The mechanism that receives the settled effect. `Green` is the existing
/// scheduler route; `Parallel` delivers via `Control`'s `OwnerWake` +
/// settlement map so the parallel owner reacquires a `SerialTurn` from the
/// keeper. The service actor chooses its dispatch path from this value, never
/// from a raw `ThreadKey`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompletionTarget {
    Green(ThreadKey),
    Parallel(ParallelTarget),
}

impl HostRequester {
    #[doc(hidden)]
    pub(super) const fn green(owner: ThreadKey) -> Self {
        Self::Green(owner)
    }

    #[doc(hidden)]
    pub(super) const fn parallel(target: ParallelTarget) -> Self {
        Self::Parallel(target)
    }

    /// The owning `ThreadKey` for registry keys and scheduler comparisons.
    #[doc(hidden)]
    pub(super) const fn green_owner(self) -> ThreadKey {
        match self {
            Self::Green(owner) => owner,
            Self::Parallel(target) => target.owner,
        }
    }

    #[doc(hidden)]
    pub(super) const fn completion_target(self) -> CompletionTarget {
        match self {
            Self::Green(owner) => CompletionTarget::Green(owner),
            Self::Parallel(target) => CompletionTarget::Parallel(target),
        }
    }
}

impl CompletionTarget {
    /// Main's local service path; every routed Green worker or parallel owner
    /// is non-local.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub(super) const fn is_local(self) -> bool {
        matches!(self, Self::Green(ThreadKey::Main))
    }
}

/// Exclusive World authority authorizing host-root record operations without
/// requiring a `GreenSeat` on parallel owners (`PARALLEL-IN-HOSTED-r6` §2.4 &
/// §2.5.1). Verifies `WorldLease::world_held_here()` and matching
/// `HeapIdentity`.
pub(crate) enum HostOwnerAuthority<'a> {
    Baton(&'a TurnRight),
    Serial {
        world: &'a WorldLease,
        heap: HeapIdentity,
    },
}

impl<'a> HostOwnerAuthority<'a> {
    #[inline]
    pub(crate) fn from_baton(baton: &'a TurnRight) -> Self {
        Self::Baton(baton)
    }

    #[inline]
    pub(crate) fn from_serial_context(ctx: &'a super::super::Context) -> Self {
        Self::Serial {
            world: ctx.world_lease(),
            heap: ctx.tagged_heap.heap_identity(),
        }
    }

    #[inline]
    pub(crate) fn heap_identity(&self) -> HeapIdentity {
        match self {
            Self::Baton(baton) => baton.parallel_heap_identity(),
            Self::Serial { heap, .. } => *heap,
        }
    }

    pub(crate) fn verify(&self, expected_heap: HeapIdentity) -> Result<(), HostRootError> {
        let held_here = match self {
            Self::Baton(baton) => baton.held_here(),
            Self::Serial { world, .. } => world.world_held_here(),
        };
        if !held_here {
            return Err(HostRootError::BatonRequired);
        }
        let actual = self.heap_identity();
        if actual != expected_heap {
            return Err(HostRootError::ForeignHeap {
                expected: expected_heap,
                actual,
            });
        }
        Ok(())
    }
}

/// Strictly `Send` lifecycle stage for a parallel host-root record owned under
/// `Control`'s `Mutex<ControlState>` (`PARALLEL-IN-HOSTED-r6` §2.5.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParallelRecordState {
    Published,
    TerminalAwaitingOwner,
}

#[derive(Debug)]
pub(super) struct ParallelRegisteredSlot {
    pub(super) kind: RecordKind,
    pub(super) slot: RootSlot,
    pub(super) payload: RegisteredPayload,
}

#[derive(Debug)]
struct ParallelHostRootRecord {
    requester: HostRequester,
    state: ParallelRecordState,
    roots: Vec<RootBatchLease>,
    next_record: NonZeroU64,
    registered: BTreeMap<RootRecordId, ParallelRegisteredSlot>,
}

/// Strictly `Send` host-root record store owned under `Control`'s
/// `Mutex<ControlState>` (`PARALLEL-IN-HOSTED-r6` §2.5.1 N3).
///
/// Strict 4-step lock order:
/// 1. Acquire exclusive World access (`HostOwnerAuthority`, verified via
///    `WorldLease::world_held_here()`).
/// 2. Publish any `RootBatchLease` into `TaggedHeap`'s `TransportRootTable`
///    BEFORE locking `Control::state()`.
/// 3. Lock `Control::state()`, mutate `HostRootRecords`, immediately unlock.
/// 4. Decode `TaggedValue`s or retire popped `RootBatchLease`s AFTER unlocking
///    `Control::state()`.
///
/// GC traces `TransportRootTable` directly and never locks `Control::state()`.
#[derive(Debug, Default)]
pub(super) struct HostRootRecords {
    heap: Option<HeapIdentity>,
    session: SessionState,
    records: BTreeMap<HostRequestKey, ParallelHostRootRecord>,
}

impl HostRootRecords {
    pub(super) fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.records.len()
    }

    fn next_key(&mut self) -> Result<HostRequestKey, HostRootError> {
        if matches!(self.session, SessionState::Dormant) {
            self.session = SessionState::Open(OpenSession {
                id: SESSIONS.issue()?,
                requests: RequestSequence(NonZeroU64::MIN),
            });
        }
        match &mut self.session {
            SessionState::Open(open) => Ok(HostRequestKey::from_owner_identity(
                open.id,
                open.requests.issue()?,
                HostRequestGeneration::from_owner_id(NonZeroU64::MIN),
            )),
            SessionState::Dormant | SessionState::Closing | SessionState::Closed => {
                Err(HostRootError::Closed)
            }
        }
    }

    pub(super) fn prepare_parallel(
        &mut self,
        authority: &HostOwnerAuthority<'_>,
        target: ParallelTarget,
        pre_published_leases: Vec<RootBatchLease>,
    ) -> Result<HostRequestKey, HostRootError> {
        let heap = match self.heap {
            Some(expected) => expected,
            None => {
                let id = authority.heap_identity();
                self.heap = Some(id);
                id
            }
        };
        authority.verify(heap)?;
        for lease in &pre_published_leases {
            let actual = lease.heap_identity();
            if actual != heap {
                return Err(HostRootError::ForeignHeap {
                    expected: heap,
                    actual,
                });
            }
        }
        let key = self.next_key()?;
        self.records.insert(
            key,
            ParallelHostRootRecord {
                requester: HostRequester::parallel(target),
                state: ParallelRecordState::Published,
                roots: pre_published_leases,
                next_record: NonZeroU64::MIN,
                registered: BTreeMap::new(),
            },
        );
        Ok(key)
    }

    pub(super) fn has_published_record(&self, key: HostRequestKey) -> bool {
        !matches!(self.session, SessionState::Closing | SessionState::Closed)
            && self
                .records
                .get(&key)
                .is_some_and(|r| r.state == ParallelRecordState::Published)
    }

    /// Attach a pre-published `RootBatchLease` + `RegisteredPayload` (built on
    /// Main OUTSIDE `Control::state()` lock, Step 2 -> Step 3) to an active
    /// parallel `MainJob` record. On refusal, returns the unused `lease` so
    /// the caller retires it AFTER unlocking `Control::state()`.
    pub(super) fn register_parallel_main_job_result(
        &mut self,
        key: HostRequestKey,
        lease: RootBatchLease,
        payload: RegisteredPayload,
    ) -> Result<crate::host_effect::contracts::RootedMainJobResult, (HostRootError, RootBatchLease)>
    {
        if matches!(self.session, SessionState::Closing | SessionState::Closed) {
            return Err((HostRootError::Closed, lease));
        }
        let Some(heap) = self.heap else {
            return Err((HostRootError::UnknownRequest, lease));
        };
        let actual = lease.heap_identity();
        if actual != heap {
            return Err((
                HostRootError::ForeignHeap {
                    expected: heap,
                    actual,
                },
                lease,
            ));
        }
        let Some(record) = self.records.get_mut(&key) else {
            return Err((HostRootError::UnknownRequest, lease));
        };
        if record.state != ParallelRecordState::Published {
            return Err((HostRootError::WrongStage, lease));
        }
        let id = RootRecordId::from_owner_id(record.next_record);
        let Some(next) = record.next_record.checked_add(1) else {
            return Err((HostRootError::IdentityExhausted, lease));
        };
        let slot = RootSlot(record.roots.len());
        record.roots.push(lease);
        // SAFETY: the just-published lease now belongs to `Control::host_roots`
        // and stays retained until the parallel requester acknowledges, decodes
        // outside `Control::state()`, and retires it.
        let reference = unsafe {
            RegisteredRootRef::<crate::host_effect::contracts::MainJobResultRecord>::from_registered(
                key, id,
            )
        };
        record.registered.insert(
            id,
            ParallelRegisteredSlot {
                kind: reference.kind(),
                slot,
                payload,
            },
        );
        record.next_record = next;
        Ok(crate::host_effect::contracts::RootedMainJobResult::from_registered(reference))
    }

    pub(super) fn mark_terminal(&mut self, key: HostRequestKey) {
        if let Some(record) = self.records.get_mut(&key) {
            record.state = ParallelRecordState::TerminalAwaitingOwner;
        }
    }

    /// Acknowledge a settled parallel host request and remove its record,
    /// returning its `RootBatchLease`s so the caller retires them AFTER
    /// unlocking `Control::state()`.
    pub(super) fn acknowledge_and_take_leases(
        &mut self,
        authority: &HostOwnerAuthority<'_>,
        target: ParallelTarget,
        key: HostRequestKey,
    ) -> Result<Vec<RootBatchLease>, HostRootError> {
        let (roots, _registered) = self.acknowledge_and_take_results(authority, target, key)?;
        Ok(roots)
    }

    /// Acknowledge a settled parallel `MainJob` request and remove its record,
    /// returning both its `RootBatchLease`s AND its registered result metadata
    /// so the parallel owner can decode `RootedMainJobResult` values OUTSIDE
    /// `Control::state()` lock before retiring the leases (Step 3 -> Step 4).
    pub(super) fn acknowledge_and_take_results(
        &mut self,
        authority: &HostOwnerAuthority<'_>,
        target: ParallelTarget,
        key: HostRequestKey,
    ) -> Result<
        (
            Vec<RootBatchLease>,
            BTreeMap<RootRecordId, ParallelRegisteredSlot>,
        ),
        HostRootError,
    > {
        let heap = self.heap.ok_or(HostRootError::UnknownRequest)?;
        authority.verify(heap)?;
        let record = self
            .records
            .get(&key)
            .ok_or(HostRootError::UnknownRequest)?;
        if record.requester != HostRequester::parallel(target) {
            return Err(HostRootError::ForeignOwner);
        }
        if record.state != ParallelRecordState::TerminalAwaitingOwner {
            return Err(HostRootError::WrongStage);
        }
        let record = self
            .records
            .remove(&key)
            .ok_or(HostRootError::UnknownRequest)?;
        Ok((record.roots, record.registered))
    }

    /// Remove a parallel host record regardless of phase when Main retires an
    /// abandoned claimed request (`#22126` M1), returning all leases to finish
    /// outside `Control::state()` lock.
    pub(super) fn abandon_and_take_leases(&mut self, key: HostRequestKey) -> Vec<RootBatchLease> {
        self.records
            .remove(&key)
            .map(|r| r.roots)
            .unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn is_terminal_awaiting_owner(&self, key: HostRequestKey) -> bool {
        self.records
            .get(&key)
            .is_some_and(|r| r.state == ParallelRecordState::TerminalAwaitingOwner)
    }

    /// Roll back a prepared parallel host record when pre-park detach fails
    /// before releasing `SerialTurn`.
    pub(super) fn abort_unstarted_and_take_leases(
        &mut self,
        owner: ThreadKey,
        key: HostRequestKey,
    ) -> Vec<RootBatchLease> {
        let matches_owner = self
            .records
            .get(&key)
            .is_some_and(|r| r.requester.green_owner() == owner);
        if !matches_owner {
            return Vec::new();
        }
        self.records
            .remove(&key)
            .map(|r| r.roots)
            .unwrap_or_default()
    }

    pub(super) fn begin_closing(&mut self) {
        match self.session {
            SessionState::Dormant | SessionState::Open(_) => {
                self.session = SessionState::Closing;
            }
            SessionState::Closing | SessionState::Closed => {}
        }
    }

    /// Drain all remaining `RootBatchLease`s during World teardown; caller
    /// retires them via `root_registry::finish` AFTER unlocking `Control::state()`.
    pub(super) fn close_and_drain(&mut self) -> Vec<RootBatchLease> {
        self.session = SessionState::Closed;
        let mut leases = Vec::new();
        let records = std::mem::take(&mut self.records);
        for (_, mut record) in records {
            leases.append(&mut record.roots);
        }
        leases
    }
}

/// Step 2 of `HostRootRecords` lock order for parallel `MainJob` result
/// registration: build `RegisteredPayload` and publish the `RootBatchLease`
/// into `TransportRootTable` on Main OUTSIDE `Control::state()` lock.
///
/// # Safety
/// Main holds the unique World Baton; `roots` are live same-heap values on
/// main's restored Context and stay live through publication with no GC,
/// callback, or handoff.
pub(super) unsafe fn prepare_parallel_main_job_result_lease(
    baton: &TurnRight,
    heap: &TaggedHeap,
    roots: &[TaggedValue],
) -> Result<(RootBatchLease, RegisteredPayload), HostRootError> {
    if !baton.held_here() {
        return Err(HostRootError::BatonRequired);
    }
    let payload = RegisteredPayload::new(roots);
    let prepared = baton.prepare_parked_batch(heap, roots.len())?;
    // SAFETY: main holds the unique World Baton; caller keeps same-heap
    // roots live through publication with no GC, callback, or handoff.
    let finalized = unsafe { prepared.finalize(roots) }.map_err(|failure| {
        let (_prepared, error) = failure.into_parts();
        HostRootError::Root(error)
    })?;
    let lease = finalized
        .publish_finalized_root_batch()
        .map_err(|failure| {
            let (_finalized, error) = failure.into_parts();
            HostRootError::Root(error)
        })?;
    Ok((lease, payload))
}

/// Step 4 of `HostRootRecords` lock order for parallel `MainJob` result
/// decoding: read registered `TaggedValue`s from live `RootBatchLease`s AFTER
/// unlocking `Control::state()` and BEFORE retiring those leases.
pub(super) fn read_parallel_registered_roots(
    heap: &TaggedHeap,
    key: HostRequestKey,
    roots: &[RootBatchLease],
    registered: &BTreeMap<RootRecordId, ParallelRegisteredSlot>,
    result: &crate::host_effect::contracts::RootedMainJobResult,
) -> Result<Vec<TaggedValue>, HostRootError> {
    let reference = result.record();
    if !reference.matches(key) {
        return Err(HostRootError::ForeignRecord);
    }
    let registration = registered
        .get(&reference.record())
        .ok_or(HostRootError::ForeignRecord)?;
    if registration.kind != reference.kind() {
        return Err(HostRootError::ForeignRecord);
    }
    let lease = roots
        .get(registration.slot.0)
        .ok_or(HostRootError::ForeignRecord)?;
    let mut traced = Vec::with_capacity(lease.root_count());
    let mut values = vec![TaggedValue::NIL; registration.payload.len()];
    let reader = lease.reader(heap)?;
    reader.append_roots(&mut traced);
    let decoded = registration.payload.copy_into(&traced, &mut values);
    reader.finish()?;
    decoded?;
    Ok(values)
}

/// `!Send` multi-step callback registry confined to `GreenRuntime::parked`
/// (`PARALLEL-IN-HOSTED-r6` §2.5.1 N3). Parallel owners do not use
/// `OwnerSteps`, preserving all `owner_step_*` UI compile-fail contracts.
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "explicit !Send registry seam for Green Baton OwnerSteps"
)]
pub(super) struct OwnerStepsRegistry {
    steps: BTreeMap<HostRequestKey, owner_steps::OwnerSteps>,
    _confined: PhantomData<Rc<()>>,
}

/// Process-wide correlation allocation, not host authority or a TLS slot.
struct SessionSequence(AtomicU64);
static SESSIONS: SessionSequence = SessionSequence(AtomicU64::new(1));

impl SessionSequence {
    #[doc(hidden)]
    pub fn issue(&self) -> Result<HostSessionId, HostRootError> {
        let value = self
            .0
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| HostRootError::IdentityExhausted)?;
        NonZeroU64::new(value)
            .map(HostSessionId::from_owner_id)
            .ok_or(HostRootError::IdentityExhausted)
    }
}

#[derive(Debug)]
struct RequestSequence(NonZeroU64);
impl RequestSequence {
    #[doc(hidden)]
    pub fn issue(&mut self) -> Result<HostRequestId, HostRootError> {
        let current = self.0;
        self.0 = current
            .checked_add(1)
            .ok_or(HostRootError::IdentityExhausted)?;
        Ok(HostRequestId::from_owner_id(current))
    }
}

#[derive(Debug)]
struct OpenSession {
    id: HostSessionId,
    requests: RequestSequence,
}

#[derive(Debug, Default)]
enum SessionState {
    #[default]
    Dormant,
    Open(OpenSession),
    Closing,
    Closed,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum HostRootError {
    #[error("host request identity space exhausted")]
    IdentityExhausted,
    #[error("display host is closed")]
    Closed,
    #[error("host request no longer belongs to this session")]
    UnknownRequest,
    #[error("host request belongs to another owner")]
    ForeignOwner,
    #[error("host request operation requires the current World Baton")]
    BatonRequired,
    #[error("host request operation requires its published parked owner")]
    OwnerNotParked,
    #[error("host request has not reached this lifecycle stage")]
    WrongStage,
    #[error("registered root record does not match this request or record kind")]
    ForeignRecord,
    #[error("host root registry of {expected:?} used with heap {actual:?}")]
    ForeignHeap {
        expected: HeapIdentity,
        actual: HeapIdentity,
    },
    #[error(transparent)]
    Root(#[from] RootBatchError),
    #[error(transparent)]
    Collector(#[from] neovm_value::tagged::gc::CollectorQuiescenceError),
}

/// A registry entry's root ownership, independent of native completion.
#[derive(Debug)]
enum RecordState {
    Prepared,
    Published(HostParkRegistration),
    TerminalAwaitingOwner,
    OwnerAcknowledged,
    /// Unpublished admission was consumed; remaining roots are drain-only.
    Abandoned,
}

#[derive(Debug)]
struct Record {
    owner: ThreadKey,
    state: RecordState,
    roots: Vec<RootBatchLease>,
    registered: BTreeMap<RootRecordId, RegisteredSlot>,
    next_record: NonZeroU64,
    steps: owner_steps::OwnerSteps,
}

/// A slot indexes the leases retained by one request, never a Lisp position.
#[derive(Debug, Clone, Copy)]
struct RootSlot(usize);

#[derive(Debug)]
struct RegisteredSlot {
    kind: RecordKind,
    slot: RootSlot,
    payload: RegisteredPayload,
    origin: RecordOrigin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordOrigin {
    Request,
    OwnerStep(owner_steps::StepKey),
    MainJob,
}

/// Authority borrowed from the actual restored owner, not a caller-supplied id.
/// Its Context borrow prevents another park during acknowledgement.
pub(super) struct RestoredHostOwner<'owner> {
    context: &'owner super::super::Context,
    baton: &'owner TurnRight,
    owner: ThreadKey,
}

impl std::fmt::Debug for RestoredHostOwner<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestoredHostOwner")
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

impl<'owner> RestoredHostOwner<'owner> {
    pub(crate) fn after_restore(
        context: &'owner mut super::super::Context,
        baton: &'owner TurnRight,
    ) -> Result<Self, HostRootError> {
        if !baton.held_here() {
            return Err(HostRootError::BatonRequired);
        }
        let owner = context.green_key().ok_or(HostRootError::ForeignOwner)?;
        if context.threads.current_thread_id() != owner.id() {
            return Err(HostRootError::ForeignOwner);
        }
        let actual = context.tagged_heap.heap_identity();
        let expected = baton.parallel_heap_identity();
        if actual != expected {
            return Err(HostRootError::ForeignHeap { expected, actual });
        }
        Ok(Self {
            context,
            baton,
            owner,
        })
    }

    #[doc(hidden)]
    pub fn with_registry<R>(&self, use_registry: impl FnOnce(&mut HostRegistry, &Self) -> R) -> R {
        self.context
            .with_green_runtime(|runtime| use_registry(runtime.parked.borrow_mut().hosts(), self))
    }

    pub(crate) fn with_parked<R>(
        &self,
        use_parked: impl FnOnce(&mut WorldRootRegistry, &Self) -> R,
    ) -> R {
        self.context
            .with_green_runtime(|runtime| use_parked(&mut runtime.parked.borrow_mut(), self))
    }

    /// Read Value result(s) rooted by main during a `MainJob` before
    /// `finish_owner_reply` acknowledges and retires the slot.
    pub(crate) fn read_main_job_result(
        &self,
        key: HostRequestKey,
        result: &crate::host_effect::contracts::RootedMainJobResult,
    ) -> Result<Vec<TaggedValue>, HostRootError> {
        self.with_registry(|registry, restored| {
            registry.with_registered_roots(restored, key, result.record(), |values| values.to_vec())
        })
    }
}

/// Linear request admission; dropping it leaves its World-owned roots intact.
#[derive(Debug)]
#[must_use = "publish or explicitly abandon the prepared host call"]
pub(super) struct PreparedHostCall {
    key: HostRequestKey,
    requester: HostRequester,
    _confined: PhantomData<Rc<()>>,
}

/// Original-owner admission consumed before publication; roots remain retained
/// until collector preflight and explicit retirement, or World quiescent drain.
#[must_use = "retire after collector preflight, or retain for quiescent drain"]
pub(super) struct AbandonedHostCall(PreparedHostCall);

/// Minted only after the owner's ordinary parked census is published.
#[derive(Debug)]
struct PublishedHostCall {
    key: HostRequestKey,
    requester: HostRequester,
}

/// Registry-owned linear scheduler registration, never sent through a channel.
#[derive(Debug)]
pub(super) struct HostParkRegistration {
    key: HostRequestKey,
    requester: HostRequester,
    _confined: PhantomData<Rc<()>>,
}

impl PublishedHostCall {
    pub(crate) fn into_registration(self) -> HostParkRegistration {
        HostParkRegistration {
            key: self.key,
            requester: self.requester,
            _confined: PhantomData,
        }
    }
}

impl HostParkRegistration {
    #[doc(hidden)]
    pub fn key(&self) -> HostRequestKey {
        self.key
    }
    #[doc(hidden)]
    pub fn requester(&self) -> HostRequester {
        self.requester
    }
    #[doc(hidden)]
    pub fn completion_target(&self) -> CompletionTarget {
        self.requester.completion_target()
    }
    #[doc(hidden)]
    pub fn owner(&self) -> ThreadKey {
        self.requester.green_owner()
    }
}

impl PreparedHostCall {
    #[doc(hidden)]
    pub fn key(&self) -> HostRequestKey {
        self.key
    }

    #[doc(hidden)]
    pub fn requester(&self) -> HostRequester {
        self.requester
    }

    #[doc(hidden)]
    pub fn completion_target(&self) -> CompletionTarget {
        self.requester.completion_target()
    }

    #[doc(hidden)]
    pub fn owner(&self) -> ThreadKey {
        self.requester.green_owner()
    }
}

/// Registry-issued terminal observation; a transport notification cannot mint it.
#[derive(Debug)]
#[must_use = "deliver terminal settlement to its scheduler reservation"]
pub(super) struct SettledHostCall {
    key: HostRequestKey,
    requester: HostRequester,
    _confined: PhantomData<Rc<()>>,
}

impl SettledHostCall {
    #[doc(hidden)]
    pub fn key(&self) -> HostRequestKey {
        self.key
    }
    #[doc(hidden)]
    pub fn requester(&self) -> HostRequester {
        self.requester
    }
    #[doc(hidden)]
    pub fn completion_target(&self) -> CompletionTarget {
        self.requester.completion_target()
    }
    #[doc(hidden)]
    pub fn owner(&self) -> ThreadKey {
        self.requester.green_owner()
    }
}

#[derive(Debug)]
#[must_use = "root retirement must follow owner acknowledgement"]
pub(super) struct OwnerAcknowledged<'owner> {
    key: HostRequestKey,
    restored: &'owner RestoredHostOwner<'owner>,
}

#[derive(Debug)]
pub(super) struct RootsRetired {
    key: HostRequestKey,
}

impl RootsRetired {
    #[doc(hidden)]
    pub fn key(&self) -> HostRequestKey {
        self.key
    }
}

#[derive(Debug)]
#[must_use = "preserve acknowledgement and roots until retirement succeeds"]
pub(super) struct RetirementBlocked<'owner> {
    ack: OwnerAcknowledged<'owner>,
    error: HostRootError,
}

impl<'owner> RetirementBlocked<'owner> {
    #[doc(hidden)]
    pub fn into_parts(self) -> (OwnerAcknowledged<'owner>, HostRootError) {
        (self.ack, self.error)
    }
}

#[derive(Debug)]
pub(super) struct DrainReceipt;

/// Allocation retention, not execution authority. A blocked caller must retain
/// or explicitly quarantine this obligation; it cannot destroy the World early.
#[derive(Debug)]
#[must_use = "unfinished roots must retain the World allocation"]
pub(super) struct DrainBlocked {
    retention: WorldLease,
    error: HostRootError,
}

impl DrainBlocked {
    #[doc(hidden)]
    pub fn new(retention: WorldLease, error: HostRootError) -> Self {
        Self { retention, error }
    }

    #[doc(hidden)]
    pub fn error(&self) -> &HostRootError {
        &self.error
    }

    /// Used only when shutdown has no remaining owner able to retire roots.
    /// Keep allocation backing, report the refusal, and never block in Drop.
    pub(crate) fn retain_for_shutdown(self) {
        tracing::error!(error = %self.error, "retaining World with unfinished host roots");
        std::mem::forget(self.retention);
    }
}

/// Whether a parked Green/Baton owner currently has a live legacy JIT frame
/// or native extent on its OS thread stack.
///
/// While any parked owner is `InsideLegacyJit`, `ensure_live_parallel_era`
/// refuses to open a parallel era (`LiveEraOpenError::NativeActivation`) so
/// the parked worker cannot later resume into an open era and run
/// `carrier_tls::reset_carrier_tls()` underneath its live legacy JIT frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::emacs_core::eval) enum ParkedNativeJitState {
    OutsideNative,
    InsideLegacyJit,
}

#[derive(Debug)]
struct ParkedOwnerRecord {
    roots: RootBatchLease,
    native_jit: ParkedNativeJitState,
}

/// The existing root-owner field now owns BOTH kinds of World publication.
/// No Deref: emptiness must include host-only obligations for World Drop's
/// existing quiescent-drain guard to be complete.
#[derive(Debug)]
pub(in crate::emacs_core::eval) struct WorldRootRegistry {
    owners: FxHashMap<ThreadKey, ParkedOwnerRecord>,
    /// Active parked root leases for unseated parallel `SerialTurn` owners
    /// parked across a mid-turn keeper collection (L6.7c (c) F4). Stored in
    /// the World rather than solely on `DetachedOwner` so an abnormal owner
    /// unwind never triggers `RootBatchLease::drop`'s `std::mem::forget`;
    /// `GreenRuntime::finish_terminated_roots` retires any remaining lease at
    /// World teardown.
    serial_parked: FxHashMap<std::num::NonZeroU64, RootBatchLease>,
    /// Previously deferred owner leases that could not retire before a later
    /// park (e.g. due to a held reader or non-idle phase). Over-rooting is
    /// safe; drained at the next safe retirement point or World teardown.
    retained: Vec<RootBatchLease>,
    hosts: HostRegistry,
    pub(super) services: scheduling::ServiceRuntime,
}

impl WorldRootRegistry {
    #[doc(hidden)]
    pub fn new(heap: HeapIdentity) -> Self {
        Self {
            owners: FxHashMap::default(),
            serial_parked: FxHashMap::default(),
            retained: Vec::new(),
            hosts: HostRegistry::new(heap),
            services: scheduling::ServiceRuntime::default(),
        }
    }
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.owners.is_empty()
            && self.serial_parked.is_empty()
            && self.retained.is_empty()
            && self.hosts.records.is_empty()
    }
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.owners.len() + self.serial_parked.len() + self.retained.len()
    }
    #[doc(hidden)]
    pub fn values(&self) -> impl Iterator<Item = &RootBatchLease> {
        self.owners
            .values()
            .map(|record| &record.roots)
            .chain(self.serial_parked.values())
            .chain(self.retained.iter())
    }
    pub(crate) fn first_owner_key(&self) -> Option<ThreadKey> {
        self.owners.keys().next().copied()
    }
    pub(crate) fn first_serial_key(&self) -> Option<std::num::NonZeroU64> {
        self.serial_parked.keys().next().copied()
    }
    pub(crate) fn insert_serial(
        &mut self,
        id: std::num::NonZeroU64,
        roots: RootBatchLease,
    ) -> Option<RootBatchLease> {
        self.serial_parked.insert(id, roots)
    }
    pub(crate) fn remove_serial(&mut self, id: std::num::NonZeroU64) -> Option<RootBatchLease> {
        self.serial_parked.remove(&id)
    }
    pub(crate) fn pop_retained(&mut self) -> Option<RootBatchLease> {
        self.retained.pop()
    }
    pub(crate) fn has_retained(&self) -> bool {
        !self.retained.is_empty()
    }
    pub(crate) fn push_retained(&mut self, roots: RootBatchLease) {
        self.retained.push(roots);
    }
    pub(crate) fn drain_retained_with(
        &mut self,
        mut try_finish: impl FnMut(RootBatchLease) -> Result<(), RootBatchLease>,
    ) {
        let pending = std::mem::take(&mut self.retained);
        for lease in pending {
            if let Err(still_live) = try_finish(lease) {
                self.retained.push(still_live);
            }
        }
    }

    /// N2 abort seam: retire an acknowledged host record immediately when
    /// `allow_finish` holds (`prepare_parked_root_retirement()` succeeded), or
    /// — when root retirement preflight is blocked — move its `RootBatchLease`s
    /// (every prepared host record carries at least one lease) into
    /// `self.retained` (kept traced by GC and drained at the next safe
    /// retirement point) so the `HostRegistry` record itself never leaks.
    pub(crate) fn retire_aborted_host_record<'owner>(
        &mut self,
        ack: OwnerAcknowledged<'owner>,
        allow_finish: bool,
    ) -> Result<RootsRetired, RetirementBlocked<'owner>> {
        if allow_finish {
            return self.hosts.retire(ack);
        }
        let result = (|| {
            self.hosts
                .validate_access(ack.restored.baton, &ack.restored.context.tagged_heap)?;
            let record = self.hosts.record_mut(ack.key)?;
            if !matches!(record.state, RecordState::OwnerAcknowledged) {
                return Err(HostRootError::WrongStage);
            }
            while let Some(lease) = record.roots.pop() {
                self.retained.push(lease);
            }
            self.hosts.records.remove(&ack.key);
            Ok(RootsRetired { key: ack.key })
        })();
        result.map_err(|error| RetirementBlocked { ack, error })
    }
    #[cfg(test)]
    pub(crate) fn owner_lease_for_test(&self, key: &ThreadKey) -> Option<&RootBatchLease> {
        self.owners.get(key).map(|record| &record.roots)
    }
    #[doc(hidden)]
    pub fn contains_key(&self, key: &ThreadKey) -> bool {
        self.owners.contains_key(key)
    }
    pub(in crate::emacs_core::eval) fn insert(
        &mut self,
        key: ThreadKey,
        roots: RootBatchLease,
        native_jit: ParkedNativeJitState,
    ) -> Option<RootBatchLease> {
        self.owners
            .insert(key, ParkedOwnerRecord { roots, native_jit })
            .map(|previous| previous.roots)
    }
    pub(in crate::emacs_core::eval) fn clear_owner_native_jit(&mut self, key: &ThreadKey) {
        if let Some(record) = self.owners.get_mut(key) {
            record.native_jit = ParkedNativeJitState::OutsideNative;
        }
    }
    #[cfg(feature = "jit")]
    pub(in crate::emacs_core::eval) fn has_parked_owner_in_native_jit(&self) -> bool {
        self.owners
            .values()
            .any(|record| record.native_jit == ParkedNativeJitState::InsideLegacyJit)
    }
    #[doc(hidden)]
    pub fn remove(&mut self, key: &ThreadKey) -> Option<RootBatchLease> {
        self.owners.remove(key).map(|record| record.roots)
    }

    /// Issue Ready only after the ordinary owner census has committed.
    pub(crate) fn publish_host(
        &mut self,
        prepared: PreparedHostCall,
    ) -> Result<HostRequestKey, HostRootError> {
        if !self.owners.contains_key(&prepared.owner()) {
            return Err(HostRootError::OwnerNotParked);
        }
        let record = self.hosts.record_mut(prepared.key)?;
        if record.owner != prepared.owner() {
            return Err(HostRootError::ForeignOwner);
        }
        match record.state {
            RecordState::Prepared => {}
            RecordState::Published(_)
            | RecordState::TerminalAwaitingOwner
            | RecordState::OwnerAcknowledged
            | RecordState::Abandoned => return Err(HostRootError::WrongStage),
        }
        let key = prepared.key;
        record.state = RecordState::Published(
            PublishedHostCall {
                key,
                requester: prepared.requester(),
            }
            .into_registration(),
        );
        Ok(key)
    }

    /// Native settlement precedes collector-authorized dead-owner root drain.
    /// Refusal preserves the entire registry and its existing World retention.
    pub(crate) fn close_and_drain(
        &mut self,
        collector: &QuiescentCollector<'_>,
    ) -> Result<DrainReceipt, HostRootError> {
        self.services.prepare_shutdown()?;
        let receipt = self.hosts.close_and_drain(collector)?;
        self.services.finish_shutdown();
        Ok(receipt)
    }

    pub(crate) fn hosts(&mut self) -> &mut HostRegistry {
        &mut self.hosts
    }

    #[cfg(test)]
    pub(crate) fn host_record_count_for_test(&self) -> usize {
        self.hosts.records.len()
    }
}

#[derive(Debug)]
pub(super) struct HostRegistry {
    heap: HeapIdentity,
    session: SessionState,
    records: BTreeMap<HostRequestKey, Record>,
}

impl HostRegistry {
    #[doc(hidden)]
    pub fn new(heap: HeapIdentity) -> Self {
        Self {
            heap,
            session: SessionState::Dormant,
            records: BTreeMap::new(),
        }
    }

    /// Stop new admission while retaining already-published continuations.
    /// This is the cold close boundary; it grants no owner execution authority.
    pub(crate) fn begin_closing(&mut self, baton: &TurnRight) -> Result<(), HostRootError> {
        if !baton.held_here() {
            return Err(HostRootError::BatonRequired);
        }
        let actual = baton.parallel_heap_identity();
        if actual != self.heap {
            return Err(HostRootError::ForeignHeap {
                expected: self.heap,
                actual,
            });
        }
        match self.session {
            SessionState::Dormant | SessionState::Open(_) => {
                self.session = SessionState::Closing;
            }
            SessionState::Closing | SessionState::Closed => {}
        }
        Ok(())
    }

    /// Reflect the actor's FIFO close observation only after earlier individual
    /// cancellation observations have been recorded. Closing admission alone
    /// must not overtake an already enqueued requester intent.
    pub(crate) fn observe_session_closing(
        &mut self,
        baton: &TurnRight,
    ) -> Result<(), HostRootError> {
        self.begin_closing(baton)?;
        for record in self.records.values_mut() {
            match record.state {
                RecordState::Published(_) => {
                    record
                        .steps
                        .request_interruption(transport::CancelReason::SessionClosing);
                }
                RecordState::Prepared
                | RecordState::TerminalAwaitingOwner
                | RecordState::OwnerAcknowledged
                | RecordState::Abandoned => {}
            }
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn next_key(&mut self) -> Result<HostRequestKey, HostRootError> {
        if matches!(self.session, SessionState::Dormant) {
            self.session = SessionState::Open(OpenSession {
                id: SESSIONS.issue()?,
                requests: RequestSequence(NonZeroU64::MIN),
            });
        }
        match &mut self.session {
            SessionState::Open(open) => Ok(HostRequestKey::from_owner_identity(
                open.id,
                open.requests.issue()?,
                HostRequestGeneration::from_owner_id(NonZeroU64::MIN),
            )),
            SessionState::Dormant | SessionState::Closing | SessionState::Closed => {
                Err(HostRootError::Closed)
            }
        }
    }

    pub(crate) fn record_mut(&mut self, key: HostRequestKey) -> Result<&mut Record, HostRootError> {
        self.records
            .get_mut(&key)
            .ok_or(HostRootError::UnknownRequest)
    }

    /// Consume unpublished admission and revoke materialization before collector
    /// preflight. Dropping this handle retains the record for quiescent drain.
    pub(crate) fn abandon_prepared(
        &mut self,
        baton: &TurnRight,
        heap: &TaggedHeap,
        owner: ThreadKey,
        call: PreparedHostCall,
    ) -> Result<AbandonedHostCall, HostRootError> {
        self.validate_access(baton, heap)?;
        if call.owner() != owner {
            return Err(HostRootError::ForeignOwner);
        }
        let record = self.record_mut(call.key)?;
        if record.owner != owner {
            return Err(HostRootError::ForeignOwner);
        }
        match record.state {
            RecordState::Prepared => record.state = RecordState::Abandoned,
            RecordState::Published(_)
            | RecordState::TerminalAwaitingOwner
            | RecordState::OwnerAcknowledged
            | RecordState::Abandoned => return Err(HostRootError::WrongStage),
        }
        Ok(AbandonedHostCall(call))
    }

    /// Original owner has completed canonical collector preflight, outside all
    /// registry borrows. Never retire a lease directly from an active GC driver.
    pub(crate) fn retire_abandoned(
        &mut self,
        baton: &TurnRight,
        heap: &TaggedHeap,
        owner: ThreadKey,
        abandoned: AbandonedHostCall,
    ) -> Result<(), HostRootError> {
        self.validate_access(baton, heap)?;
        let call = abandoned.0;
        if call.owner() != owner {
            return Err(HostRootError::ForeignOwner);
        }
        let record = self.record_mut(call.key)?;
        if record.owner != owner {
            return Err(HostRootError::ForeignOwner);
        }
        if !matches!(record.state, RecordState::Abandoned) {
            return Err(HostRootError::WrongStage);
        }
        let before = record.roots.len();
        if let Err(error) = Self::finish_roots(record) {
            if record.roots.len() != before {
                // At least one liveness change committed. Keep every remaining
                // lease in the World and fail-stop, as restored-owner retirement
                // does, before exposing a partly-retired operation to Lisp.
                tracing::error!(%error, "prepared host abandonment partially retired its roots");
                std::process::abort();
            }
            return Err(error);
        }
        self.records.remove(&call.key);
        Ok(())
    }

    /// Register live original-owner roots; native endpoints receive only key.
    /// The caller's root slice stays live; reserve/fill/publish executes no
    /// Lisp, safepoint, collection or ownership handoff.
    ///
    /// # Safety
    /// Every input is a live root of this original same-heap owner. Keep the
    /// slice live until this publication returns; the metadata heap check
    /// cannot prove provenance of arbitrary raw Lisp words.
    #[doc(hidden)]
    pub unsafe fn prepare(
        &mut self,
        baton: &TurnRight,
        heap: &TaggedHeap,
        owner: ThreadKey,
        roots: &[TaggedValue],
    ) -> Result<PreparedHostCall, HostRootError> {
        if !baton.held_here() {
            return Err(HostRootError::BatonRequired);
        }
        for actual in [heap.heap_identity(), baton.parallel_heap_identity()] {
            if actual != self.heap {
                return Err(HostRootError::ForeignHeap {
                    expected: self.heap,
                    actual,
                });
            }
        }
        let key = self.next_key()?;
        let prepared = baton.prepare_parked_batch(heap, roots.len())?;
        // SAFETY: this private original-owner boundary holds the unique Baton;
        // inputs are live same-heap owner roots and stay live through publish.
        // No callback, GC or handoff occurs during this fill/publish extent.
        let finalized = unsafe { prepared.finalize(roots) }.map_err(|failure| {
            let (_prepared, error) = failure.into_parts();
            HostRootError::Root(error)
        })?;
        let lease = finalized
            .publish_finalized_root_batch()
            .map_err(|failure| {
                let (_finalized, error) = failure.into_parts();
                HostRootError::Root(error)
            })?;
        self.records.insert(
            key,
            Record {
                owner,
                state: RecordState::Prepared,
                roots: vec![lease],
                registered: BTreeMap::new(),
                next_record: NonZeroU64::MIN,
                steps: owner_steps::OwnerSteps::default(),
            },
        );
        Ok(PreparedHostCall {
            key,
            requester: HostRequester::green(owner),
            _confined: PhantomData,
        })
    }

    /// Publish an additional typed argument/result/error/signal record.
    /// The registry retains every lease independently of terminal settlement.
    ///
    /// # Safety
    /// These are the held Baton's original-owner live same-heap Lisp roots.
    /// Keep them live until publication completes, with no collection/handoff.
    #[doc(hidden)]
    pub unsafe fn register<K: RegisteredRecord>(
        &mut self,
        baton: &TurnRight,
        heap: &TaggedHeap,
        owner: ThreadKey,
        key: HostRequestKey,
        roots: &[TaggedValue],
    ) -> Result<RegisteredRootRef<'static, K>, HostRootError> {
        self.validate_access(baton, heap)?;
        if matches!(self.session, SessionState::Closing | SessionState::Closed) {
            return Err(HostRootError::Closed);
        }
        // SAFETY: the public-to-this-owner entry validated ordinary admission;
        // its caller guarantees live original-owner roots for this extent.
        unsafe { self.register_record(baton, heap, owner, key, roots) }
    }

    /// Single registration implementation for ordinary and validated admitted
    /// continuation access. The latter may finish cleanup during Closing.
    ///
    /// # Safety
    /// Same live original-owner roots and no-GC extent as `register`.
    pub(crate) unsafe fn register_record<K: RegisteredRecord>(
        &mut self,
        baton: &TurnRight,
        heap: &TaggedHeap,
        owner: ThreadKey,
        key: HostRequestKey,
        roots: &[TaggedValue],
    ) -> Result<RegisteredRootRef<'static, K>, HostRootError> {
        self.validate_access(baton, heap)?;
        let record = self.record_mut(key)?;
        if record.owner != owner {
            return Err(HostRootError::ForeignOwner);
        }
        if matches!(
            record.state,
            RecordState::OwnerAcknowledged | RecordState::Abandoned
        ) {
            return Err(HostRootError::WrongStage);
        }
        let id = RootRecordId::from_owner_id(record.next_record);
        let next = record
            .next_record
            .checked_add(1)
            .ok_or(HostRootError::IdentityExhausted)?;
        // RootBatch retains only traced words. Keep the semantic slot recipe
        // with this registered record so immediates and duplicate positions
        // survive decoding without retaining an unrooted heap-word copy.
        let payload = RegisteredPayload::new(roots);
        let prepared = baton.prepare_parked_batch(heap, roots.len())?;
        // SAFETY: original-owner input roots remain live under the held Baton;
        // the private caller promises no GC, callback or handoff in this extent.
        let finalized = unsafe { prepared.finalize(roots) }.map_err(|failure| {
            let (_prepared, error) = failure.into_parts();
            HostRootError::Root(error)
        })?;
        let lease = finalized
            .publish_finalized_root_batch()
            .map_err(|failure| {
                let (_finalized, error) = failure.into_parts();
                HostRootError::Root(error)
            })?;
        let slot = RootSlot(record.roots.len());
        record.roots.push(lease);
        // SAFETY: the just-published lease now belongs to this World registry,
        // and it remains retained through original-owner acknowledgement.
        let reference = unsafe { RegisteredRootRef::from_registered(key, id) };
        record.registered.insert(
            id,
            RegisteredSlot {
                kind: reference.kind(),
                slot,
                payload,
                origin: RecordOrigin::Request,
            },
        );
        record.next_record = next;
        Ok(reference)
    }

    /// Register Value result(s) allocated on main's restored Context for an
    /// active `MainJob` request (`key`). The lease is retained in the
    /// requester's `Record` until the requester restores, reads, acknowledges,
    /// and retires it.
    ///
    /// # Safety
    /// Main holds the unique World Baton; `roots` are live same-heap values on
    /// main's restored Context and stay live through publication with no GC,
    /// callback, or handoff.
    pub(crate) unsafe fn register_main_job_result(
        &mut self,
        baton: &TurnRight,
        heap: &TaggedHeap,
        key: HostRequestKey,
        roots: &[TaggedValue],
    ) -> Result<crate::host_effect::contracts::RootedMainJobResult, HostRootError> {
        self.validate_access(baton, heap)?;
        if matches!(self.session, SessionState::Closing | SessionState::Closed) {
            return Err(HostRootError::Closed);
        }
        let record = self.record_mut(key)?;
        if !matches!(record.state, RecordState::Published(_)) {
            return Err(HostRootError::WrongStage);
        }
        let id = RootRecordId::from_owner_id(record.next_record);
        let next = record
            .next_record
            .checked_add(1)
            .ok_or(HostRootError::IdentityExhausted)?;
        let payload = RegisteredPayload::new(roots);
        let prepared = baton.prepare_parked_batch(heap, roots.len())?;
        // SAFETY: main holds the unique World Baton; caller keeps same-heap
        // roots live through publication with no GC, callback, or handoff.
        let finalized = unsafe { prepared.finalize(roots) }.map_err(|failure| {
            let (_prepared, error) = failure.into_parts();
            HostRootError::Root(error)
        })?;
        let lease = finalized
            .publish_finalized_root_batch()
            .map_err(|failure| {
                let (_finalized, error) = failure.into_parts();
                HostRootError::Root(error)
            })?;
        let slot = RootSlot(record.roots.len());
        record.roots.push(lease);
        // SAFETY: the just-published lease now belongs to this World registry,
        // and it remains retained through the requester's acknowledgement.
        let reference = unsafe {
            RegisteredRootRef::<crate::host_effect::contracts::MainJobResultRecord>::from_registered(
                key, id,
            )
        };
        record.registered.insert(
            id,
            RegisteredSlot {
                kind: reference.kind(),
                slot,
                payload,
                origin: RecordOrigin::MainJob,
            },
        );
        record.next_record = next;
        Ok(crate::host_effect::contracts::RootedMainJobResult::from_registered(reference))
    }

    pub(crate) fn validate_access(
        &self,
        baton: &TurnRight,
        heap: &TaggedHeap,
    ) -> Result<(), HostRootError> {
        if !baton.held_here() {
            return Err(HostRootError::BatonRequired);
        }
        for actual in [heap.heap_identity(), baton.parallel_heap_identity()] {
            if actual != self.heap {
                return Err(HostRootError::ForeignHeap {
                    expected: self.heap,
                    actual,
                });
            }
        }
        Ok(())
    }

    /// Read only on the held same-World Baton. A native endpoint never receives
    /// the reader or the heap, only its registered reference metadata.
    pub(crate) fn with_registered_roots<K: RegisteredRecord, R>(
        &self,
        restored: &RestoredHostOwner<'_>,
        key: HostRequestKey,
        reference: &RegisteredRootRef<'_, K>,
        read: impl FnOnce(&[TaggedValue]) -> R,
    ) -> Result<R, HostRootError> {
        let heap = &restored.context.tagged_heap;
        self.validate_access(restored.baton, heap)?;
        if matches!(self.session, SessionState::Closing | SessionState::Closed) {
            return Err(HostRootError::Closed);
        }
        if !reference.matches(key) {
            return Err(HostRootError::ForeignRecord);
        }
        let record = self
            .records
            .get(&key)
            .ok_or(HostRootError::UnknownRequest)?;
        if record.owner != restored.owner {
            return Err(HostRootError::ForeignOwner);
        }
        if matches!(
            record.state,
            RecordState::OwnerAcknowledged | RecordState::Abandoned
        ) {
            return Err(HostRootError::WrongStage);
        }
        let registration = record
            .registered
            .get(&reference.record())
            .ok_or(HostRootError::ForeignRecord)?;
        if registration.kind != reference.kind() {
            return Err(HostRootError::ForeignRecord);
        }
        let lease = record
            .roots
            .get(registration.slot.0)
            .ok_or(HostRootError::ForeignRecord)?;
        let mut roots = Vec::with_capacity(lease.root_count());
        let mut values = vec![TaggedValue::NIL; registration.payload.len()];
        let reader = lease.reader(heap)?;
        reader.append_roots(&mut roots);
        let decoded = registration.payload.copy_into(&roots, &mut values);
        // Finish even if checked decoding rejects a corrupt slot recipe. A
        // reader's Drop records abandonment; it is not successful completion.
        reader.finish()?;
        decoded?;
        Ok(read(&values))
    }

    #[doc(hidden)]
    pub fn registration(
        &self,
        key: HostRequestKey,
    ) -> Result<&HostParkRegistration, HostRootError> {
        match &self
            .records
            .get(&key)
            .ok_or(HostRootError::UnknownRequest)?
            .state
        {
            RecordState::Published(registration) => Ok(registration),
            RecordState::Prepared
            | RecordState::TerminalAwaitingOwner
            | RecordState::OwnerAcknowledged
            | RecordState::Abandoned => Err(HostRootError::WrongStage),
        }
    }

    pub(crate) fn settle(&mut self, key: HostRequestKey) -> Result<SettledHostCall, HostRootError> {
        let record = self.record_mut(key)?;
        if !record.steps.can_settle() {
            return Err(HostRootError::WrongStage);
        }
        match record.state {
            RecordState::Published(_) => {
                record.state = RecordState::TerminalAwaitingOwner;
                Ok(SettledHostCall {
                    key,
                    requester: HostRequester::green(record.owner),
                    _confined: PhantomData,
                })
            }
            RecordState::Prepared
            | RecordState::TerminalAwaitingOwner
            | RecordState::OwnerAcknowledged
            | RecordState::Abandoned => Err(HostRootError::WrongStage),
        }
    }

    /// N1 abort seam: settle an unfinished main-local host record when main
    /// aborts out of `green_park_impl` before the local host call completes.
    pub(crate) fn settle_aborted_local(
        &mut self,
        key: HostRequestKey,
    ) -> Result<SettledHostCall, HostRootError> {
        let record = self.record_mut(key)?;
        if record.owner != ThreadKey::Main {
            return Err(HostRootError::ForeignOwner);
        }
        record.steps.abort_for_owner_cleanup();
        match record.state {
            RecordState::Published(_) => {
                record.state = RecordState::TerminalAwaitingOwner;
                Ok(SettledHostCall {
                    key,
                    requester: HostRequester::green(record.owner),
                    _confined: PhantomData,
                })
            }
            RecordState::TerminalAwaitingOwner => Ok(SettledHostCall {
                key,
                requester: HostRequester::green(record.owner),
                _confined: PhantomData,
            }),
            RecordState::Prepared | RecordState::OwnerAcknowledged | RecordState::Abandoned => {
                Err(HostRootError::WrongStage)
            }
        }
    }

    /// Called by the original owner's restore path, never by native service.
    #[doc(hidden)]
    pub fn acknowledge<'owner>(
        &mut self,
        restored: &'owner RestoredHostOwner<'owner>,
        key: HostRequestKey,
    ) -> Result<OwnerAcknowledged<'owner>, HostRootError> {
        self.validate_access(restored.baton, &restored.context.tagged_heap)?;
        let record = self.record_mut(key)?;
        if record.owner != restored.owner {
            return Err(HostRootError::ForeignOwner);
        }
        match record.state {
            RecordState::TerminalAwaitingOwner => {
                record.state = RecordState::OwnerAcknowledged;
                Ok(OwnerAcknowledged { key, restored })
            }
            RecordState::Prepared
            | RecordState::Published(_)
            | RecordState::OwnerAcknowledged
            | RecordState::Abandoned => Err(HostRootError::WrongStage),
        }
    }

    #[doc(hidden)]
    pub fn retire<'owner>(
        &mut self,
        ack: OwnerAcknowledged<'owner>,
    ) -> Result<RootsRetired, RetirementBlocked<'owner>> {
        let retired = (|| {
            self.validate_access(ack.restored.baton, &ack.restored.context.tagged_heap)?;
            let record = self.record_mut(ack.key)?;
            if !matches!(record.state, RecordState::OwnerAcknowledged) {
                return Err(HostRootError::WrongStage);
            }
            Self::finish_roots(record)?;
            self.records.remove(&ack.key);
            Ok(RootsRetired { key: ack.key })
        })();
        retired.map_err(|error| RetirementBlocked { ack, error })
    }

    pub(crate) fn finish_roots(record: &mut Record) -> Result<(), HostRootError> {
        while let Some(lease) = record.roots.pop() {
            match super::root_registry::finish(lease) {
                Ok(()) => {}
                Err(failure) => {
                    let (lease, error) = failure.into_parts();
                    record.roots.push(lease);
                    return Err(HostRootError::Root(error));
                }
            }
        }
        Ok(())
    }

    /// Every continuation has ended; quiescence authorizes dead-owner retirement.
    #[doc(hidden)]
    pub fn close_and_drain(
        &mut self,
        collector: &QuiescentCollector<'_>,
    ) -> Result<DrainReceipt, HostRootError> {
        self.session = SessionState::Closing;
        for record in self.records.values_mut() {
            for lease in &record.roots {
                if lease.heap_identity() != collector.heap_identity() {
                    return Err(HostRootError::ForeignHeap {
                        expected: lease.heap_identity(),
                        actual: collector.heap_identity(),
                    });
                }
            }
            Self::finish_roots(record)?;
        }
        self.records.clear();
        self.session = SessionState::Closed;
        Ok(DrainReceipt)
    }
}

/// Why main aborted an already-claimed `MainJob` before running its body.
pub(super) enum MainJobAbortReason {
    SessionClosing,
    RetirementFailed,
}

/// Completion handle returned by [`execute_restored_main_job`] so
/// `green_park_impl` dispatches either the Green Baton requester handoff or
/// the parallel-owner re-park path (`Step 11 P4`).
pub(super) enum MainJobCompletion {
    Baton(super::scheduler::ReservedServiceSlice),
    Parallel(HostRequestKey),
}

/// Settle and release scheduler state for an already-claimed `MainJob` when
/// `green_park_impl` must return early on `exit` or parked-root `retirement`
/// failure, so neither the job nor its requester is stranded.
pub(super) fn abort_claimed_main_job(
    ctx: &mut super::super::Context,
    key: HostRequestKey,
    tier: super::scheduler::ServiceTier,
    reason: MainJobAbortReason,
) {
    let outcome = match reason {
        MainJobAbortReason::SessionClosing => {
            transport::NativeOutcome::Interrupted(transport::CancelReason::SessionClosing)
        }
        MainJobAbortReason::RetirementFailed => transport::NativeOutcome::HostClosed,
    };
    let baton = ctx
        .green_seat()
        .and_then(|seat| seat.baton_ref())
        .expect("restored main holds the Baton");
    let control = baton
        .green_runtime()
        .as_ref()
        .map(|runtime| std::sync::Arc::clone(&runtime.control))
        .expect("Green runtime present");
    match tier {
        super::scheduler::ServiceTier::Parallel => {
            let _ = control.take_parallel_main_job_request(key);
            let abandoned_leases = control.abort_unrun_parallel_main_job(key, outcome, baton);
            ctx.retire_parallel_host_leases(abandoned_leases);
        }
        super::scheduler::ServiceTier::Baton => {
            let slice = scheduling::settle_aborted_main_job(baton, key, outcome);
            control.abort_serving_main_job(slice, baton);
        }
    }
}

/// Execute one queued `MainJob` on main's ALREADY-RESTORED `&mut Context`.
///
/// Called ONLY from `green_park_impl` after main has restored its owner state
/// and retired its parked roots, never from `receive_owner_turn` or a native
/// `ServiceTurn`. Settles the job (either Green Baton or hosted parallel owner,
/// discriminated strictly by typed `ServiceTier`) and returns its
/// [`MainJobCompletion`] so `green_park_impl` can re-park main cleanly.
pub(super) fn execute_restored_main_job(
    ctx: &mut super::super::Context,
    key: HostRequestKey,
    tier: super::scheduler::ServiceTier,
) -> MainJobCompletion {
    debug_assert_eq!(
        ctx.green_key(),
        Some(ThreadKey::Main),
        "MainJob must execute on main's restored owner"
    );
    let control = ctx
        .green_seat()
        .and_then(|seat| seat.baton_ref())
        .and_then(|baton| {
            baton
                .green_runtime()
                .as_ref()
                .map(|runtime| std::sync::Arc::clone(&runtime.control))
        })
        .expect("restored main holds the Baton and Green runtime");
    match tier {
        super::scheduler::ServiceTier::Parallel => {
            let Some(request) = control.take_parallel_main_job_request(key) else {
                // Unreachable while `Control::close()` is Main-only and
                // `abort_unstarted_parallel_host_request` refuses non-Reserved
                // entries; kept strictly on the Parallel tier so a missing
                // payload can never fall through to Baton's `take_main_job_turn`.
                let abandoned_leases = control
                    .settle_parallel_main_job_outcome(key, transport::NativeOutcome::HostClosed);
                ctx.retire_parallel_host_leases(abandoned_leases);
                return MainJobCompletion::Parallel(key);
            };
            #[cfg(any(test, feature = "test-support"))]
            let forced_outcome = {
                let baton = ctx
                    .green_seat()
                    .and_then(|seat| seat.baton_ref())
                    .expect("restored main holds the Baton");
                baton.green_runtime().as_ref().and_then(|runtime| {
                    let mut parked = runtime.parked.borrow_mut();
                    parked.services.note_served_host_call();
                    parked.services.take_next_interruption()
                })
            };
            #[cfg(not(any(test, feature = "test-support")))]
            let forced_outcome: Option<transport::NativeOutcome> = None;

            // Note: `is_closing()` is also unreachable while `Control::close()`
            // is Main-only; if ever reached, settle `SessionClosing` cleanly.
            let outcome = if control.is_closing() {
                drop(request);
                transport::NativeOutcome::Interrupted(transport::CancelReason::SessionClosing)
            } else if let Some(outcome) = forced_outcome {
                drop(request);
                outcome
            } else {
                let forbid_lisp = request.is_production_native();
                match ctx.run_within_main_job_guard(key, forbid_lisp, |ctx| {
                    crate::emacs_core::eval::main_job::perform_main_job(ctx, key, request)
                }) {
                    Ok(reply) => transport::NativeOutcome::Reply(
                        crate::host_effect::native_outcome::NativeReply::Returned(
                            crate::host_effect::contracts::OwnedNativeData::MainJobReply(reply),
                        ),
                    ),
                    // D7 fail-closed: if `inhibit-quit` specbind fails, never
                    // run the MainJob body unbound; settle HostClosed cleanly.
                    Err(_) => transport::NativeOutcome::HostClosed,
                }
            };
            let abandoned_leases = control.settle_parallel_main_job_outcome(key, outcome);
            ctx.retire_parallel_host_leases(abandoned_leases);
            return MainJobCompletion::Parallel(key);
        }
        super::scheduler::ServiceTier::Baton => {}
    }

    let turn = {
        let baton = ctx
            .green_seat()
            .and_then(|seat| seat.baton_ref())
            .expect("restored main holds the Baton");
        scheduling::take_main_job_turn(baton, key)
    };
    match turn {
        scheduling::MainJobTurn::AlreadySettled { slice, unstarted } => {
            let baton = ctx
                .green_seat()
                .and_then(|seat| seat.baton_ref())
                .expect("restored main holds the Baton");
            scheduling::settle_main_job_unstarted(baton, &slice, unstarted);
            MainJobCompletion::Baton(slice)
        }
        scheduling::MainJobTurn::ForcedOutcome {
            slice,
            ticket,
            outcome,
        } => {
            let baton = ctx
                .green_seat()
                .and_then(|seat| seat.baton_ref())
                .expect("restored main holds the Baton");
            scheduling::settle_main_job_dispatch(baton, &slice, ticket, outcome);
            MainJobCompletion::Baton(slice)
        }
        scheduling::MainJobTurn::Run {
            slice,
            ticket,
            request,
        } => {
            let forbid_lisp = request.is_production_native();
            let outcome = match ctx.run_within_main_job_guard(key, forbid_lisp, |ctx| {
                crate::emacs_core::eval::main_job::perform_main_job(ctx, key, request)
            }) {
                Ok(reply) => transport::NativeOutcome::Reply(
                    crate::host_effect::native_outcome::NativeReply::Returned(
                        crate::host_effect::contracts::OwnedNativeData::MainJobReply(reply),
                    ),
                ),
                // D7 fail-closed: if `inhibit-quit` specbind fails, never
                // run the MainJob body unbound; settle HostClosed cleanly.
                Err(_) => transport::NativeOutcome::HostClosed,
            };
            let baton = ctx
                .green_seat()
                .and_then(|seat| seat.baton_ref())
                .expect("restored main holds the Baton");
            scheduling::settle_main_job_dispatch(baton, &slice, ticket, outcome);
            MainJobCompletion::Baton(slice)
        }
    }
}

/// Decode and acknowledge only after the requester's complete restore. The
/// consumer gets no mutable evaluator, so no Lisp, GC or recursive park can
/// intervene between decoding a registered reply and closing its root reader.
pub(super) fn finish_owner_reply<R>(
    context: &mut super::super::Context,
    baton: &TurnRight,
    resume: HostResume,
    consume: impl FnOnce(&RestoredHostOwner<'_>, &NativeSettlement) -> Result<R, super::super::Flow>,
) -> Result<R, super::super::Flow> {
    use neovm_value::error::{LispCondition, signal};
    use neovm_value::value::Value;
    let as_flow =
        |error: HostRootError| signal(LispCondition::Error, vec![Value::string(error.to_string())]);
    context.prepare_parked_root_retirement()?;
    let restored = RestoredHostOwner::after_restore(context, baton).map_err(as_flow)?;
    enum RestoredReply {
        Actor(scheduling::HostTerminal),
        Refused {
            key: HostRequestKey,
            settlement: NativeSettlement,
        },
        NestedMainJob {
            key: HostRequestKey,
        },
    }
    let reply = match resume {
        HostResume::Actor(key) => {
            let terminal = {
                let runtime = baton.green_runtime();
                let runtime = runtime
                    .as_ref()
                    .ok_or(HostRootError::BatonRequired)
                    .map_err(as_flow)?;
                runtime
                    .parked
                    .borrow_mut()
                    .services
                    .take_terminal(key)
                    .map_err(as_flow)?
            };
            RestoredReply::Actor(terminal)
        }
        HostResume::Refused { key, settlement } => RestoredReply::Refused { key, settlement },
        HostResume::NestedMainJob { key } => RestoredReply::NestedMainJob { key },
    };
    let (key, decoded) = match &reply {
        RestoredReply::Actor(terminal) => (terminal.key, consume(&restored, &terminal.settlement)),
        RestoredReply::Refused { key, settlement } => (*key, consume(&restored, settlement)),
        RestoredReply::NestedMainJob { key } => (
            *key,
            Err(signal(
                LispCondition::Error,
                vec![Value::string(
                    "Main-Context job refused: cannot run inside an active host-call continuation",
                )],
            )),
        ),
    };
    let roots = restored.with_registry(|registry, owner| {
        let ack = match registry.acknowledge(owner, key) {
            Ok(ack) => ack,
            Err(error) => {
                tracing::error!(%error, "restored host reply cannot acknowledge its registered roots");
                std::process::abort();
            }
        };
        match registry.retire(ack) {
            Ok(roots) => roots,
            Err(blocked) => {
                // This scope has closed every root reader and completed the
                // collector preflight. Retirement may already have closed an
                // earlier lease; preserve the returned linear obligation and
                // stop rather than exposing a partly-retired reply to Lisp.
                let (_acknowledgement, error) = blocked.into_parts();
                tracing::error!(%error, "restored host root retirement invariant failed");
                std::process::abort();
            }
        }
    });
    if let RestoredReply::Actor(terminal) = reply {
        let runtime = baton.green_runtime();
        let runtime = runtime
            .as_ref()
            .ok_or(HostRootError::BatonRequired)
            .map_err(as_flow)?;
        if let Err(refusal) = runtime.parked.borrow_mut().services.retire(roots, terminal) {
            tracing::error!(error = %refusal.error, "retired root receipt rejected by host transport");
            // Root retirement has committed. Preserve both rejected receipts
            // until fail-stop; this metadata mismatch is never a replay.
            let _obligation = refusal;
            std::process::abort();
        }
    }
    decoded
}

/// Unified N1 + N2 abort seam for `green_park_impl` (`exit`, `retirement`, and
/// `abort_main_job_repark!`): cleans up any pending main-local `HostResume`
/// before unwinding out of `green_park_impl`:
/// - For an already-terminal `Refused`, `NestedMainJob`, or settled `Actor`
///   resume, acknowledges and retires its `HostRegistry` record even if
///   `prepare_parked_root_retirement()` is currently blocked (N2: moves the
///   record's `RootBatchLease`s into `WorldRootRegistry::retained`, kept traced
///   by GC and drained at the next safe retirement point).
/// - For an UNFINISHED `HostResume::Actor(key)` (`PendingNative`, pump
///   `RealWait`, `Continuing`, `Resuming`, or `Reserved`), extracts and drops
///   any pending pump operation (so a late `producer.complete(...)` observes
///   `NativePublication::ReceiverClosed`; its `wake.notify()` is a harmless
///   re-check and never delivers `return_from_local_service` / `ResumeMain`),
///   settles transport + `HostRegistry`, removes `key` from `Control::services`
///   / `pending_acquires`, and retires its host record and transport receipt (N1).
pub(super) fn abort_pending_owner_resume(
    context: &mut super::super::Context,
    baton: &TurnRight,
    resume: HostResume,
) {
    let (key, terminal) = match resume {
        HostResume::Refused { key, .. } | HostResume::NestedMainJob { key } => (key, None),
        HostResume::Actor(key) => {
            let existing_terminal = context.with_green_runtime(|runtime| {
                runtime.parked.borrow_mut().services.take_terminal(key).ok()
            });
            let terminal = if let Some(terminal) = existing_terminal {
                Some(terminal)
            } else {
                // Unfinished main-local host call (N1): extract linear authority
                // from main's pump (`pending` / `ready`), `owner_continuations`,
                // or `suppress_before_transfer`.
                let from_pump = context
                    .green_seat()
                    .and_then(|seat| seat.receiver_mut())
                    .and_then(|receiver| receiver.abort_local_native_request(key));
                let active_authority = if let Some(pair) = from_pump {
                    Some(pair)
                } else {
                    context.with_green_runtime(|runtime| {
                        runtime
                            .parked
                            .borrow_mut()
                            .services
                            .take_owner_continuation(key)
                            .ok()
                            .map(|saved| (saved.slice, saved.ticket))
                    })
                };
                if let Some((slice, ticket)) = active_authority {
                    let (settled, terminal, control) = context.with_green_runtime(|runtime| {
                        let mut parked = runtime.parked.borrow_mut();
                        let terminal = parked.services.settle_aborted_local_actor(key, ticket).ok();
                        let settled = parked.hosts().settle_aborted_local(key).ok();
                        (settled, terminal, std::sync::Arc::clone(&runtime.control))
                    });
                    if let Some(settled) = settled {
                        control.abort_local_native_service(slice, settled, baton);
                    }
                    terminal
                } else {
                    let (slice, settled, terminal, control) =
                        context.with_green_runtime(|runtime| {
                            let mut parked = runtime.parked.borrow_mut();
                            let slice = parked.services.suppress_before_transfer(key).ok();
                            let terminal = parked.services.take_terminal(key).ok();
                            let settled = parked.hosts().settle_aborted_local(key).ok();
                            (
                                slice,
                                settled,
                                terminal,
                                std::sync::Arc::clone(&runtime.control),
                            )
                        });
                    if let (Some(slice), Some(settled)) = (slice, settled) {
                        control.abort_local_native_service(slice, settled, baton);
                    }
                    terminal
                }
            };
            (key, terminal)
        }
    };

    let allow_finish = context.prepare_parked_root_retirement().is_ok();
    let Ok(restored) = RestoredHostOwner::after_restore(context, baton) else {
        tracing::error!("abort_pending_owner_resume could not construct RestoredHostOwner");
        return;
    };
    let roots = restored.with_parked(|parked, owner| {
        let ack = match parked.hosts().acknowledge(owner, key) {
            Ok(ack) => ack,
            Err(error) => {
                tracing::error!(%error, "abort_pending_owner_resume failed to acknowledge host record");
                return None;
            }
        };
        match parked.retire_aborted_host_record(ack, allow_finish) {
            Ok(roots) => Some(roots),
            Err(blocked) => {
                let (_ack, error) = blocked.into_parts();
                tracing::error!(%error, "abort_pending_owner_resume failed to retire host record");
                None
            }
        }
    });
    if let (Some(roots), Some(terminal)) = (roots, terminal) {
        restored.with_parked(|parked, _| {
            if let Err(refusal) = parked.services.retire(roots, terminal) {
                tracing::error!(error = %refusal.error, "abort_pending_owner_resume transport retire rejected");
            }
        });
    }
}

/// Production `thread-signal` cancellation for a worker parked in
/// `Wait::HostRequest(key)` (S3b.3 F8 + B1 + S3).
///
/// Requires `&TurnRight` (the held Baton) so the check-then-act sequence
/// (`is_service_reserved` -> `cancel_before_service`) cannot race with a
/// concurrent main service turn.
///
/// - When `key` is still `ServicePhase::Reserved` and cancellable
///   (`!native.defers_cancellation()`), suppresses it before dispatch via
///   [`scheduling::ServiceRuntime::cancel_for_target_signal`], settles its
///   `HostRegistry` record, and wakes the requester via
///   [`super::scheduler::Control::cancel_before_service`] without ever running
///   the native callback.
/// - When `key` is uncancellable (`native.defers_cancellation()`) or already
///   dispatched (`Serving`, `PendingNative`, `RealWait`, etc.), records
///   `CancelReason::TargetSignal` on the transport actor and nudges main's
///   native pump if `key` is in a pump-driven wait.
pub(super) fn cancel_host_request_for_signal(
    baton: &TurnRight,
    requester: ThreadKey,
    key: HostRequestKey,
) {
    let runtime = baton.green_runtime();
    let Some(runtime) = runtime.as_ref() else {
        return;
    };
    enum CancelAction {
        SuppressReserved {
            slice: super::scheduler::ReservedServiceSlice,
            settled: SettledHostCall,
            control: std::sync::Arc<super::scheduler::Control>,
        },
        NudgeInFlight {
            control: std::sync::Arc<super::scheduler::Control>,
        },
        None,
    }

    let action = {
        let control = std::sync::Arc::clone(&runtime.control);
        let mut parked = runtime.parked.borrow_mut();
        match parked.services.cancel_for_target_signal(key, &control) {
            scheduling::TargetSignalCancel::SuppressedBeforeDispatch(slice) => {
                debug_assert_eq!(slice.requester(), requester);
                match parked.hosts().settle(key) {
                    Ok(settled) => CancelAction::SuppressReserved {
                        slice,
                        settled,
                        control,
                    },
                    Err(error) => {
                        tracing::error!(
                            ?key,
                            %error,
                            "cancel_host_request_for_signal failed to settle host record for suppressed request"
                        );
                        std::process::abort();
                    }
                }
            }
            scheduling::TargetSignalCancel::InFlight => CancelAction::NudgeInFlight { control },
            scheduling::TargetSignalCancel::Ignored => CancelAction::None,
        }
    };

    match action {
        CancelAction::SuppressReserved {
            slice,
            settled,
            control,
        } => {
            if let Err(refusal) = control.cancel_before_service(slice, settled) {
                tracing::error!(
                    reason = ?refusal.reason,
                    "cancel_before_service refused an already-suppressed reserved request"
                );
                std::process::abort();
            }
        }
        CancelAction::NudgeInFlight { control } => {
            control.nudge_for_host_request_cancel(key);
        }
        CancelAction::None => {}
    }
}

static_assertions::assert_impl_all!(HostRootRecords: Send);
static_assertions::assert_not_impl_any!(OwnerStepsRegistry: Send, Sync);
static_assertions::assert_not_impl_any!(SettledHostCall: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(RestoredHostOwner<'static>: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(OwnerAcknowledged<'static>: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(RetirementBlocked<'static>: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(PreparedHostCall: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(AbandonedHostCall: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(HostParkRegistration: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(DrainBlocked: Send, Sync, Clone, Copy);

#[cfg(test)]
#[path = "host_service/tests/records.rs"]
mod tests;

#[cfg(test)]
#[path = "host_service/tests/runtime.rs"]
mod runtime_tests;

#[cfg(test)]
#[path = "host_service/tests/owner_runtime.rs"]
mod owner_runtime_tests;

#[cfg(test)]
#[path = "host_service/tests/prepublication.rs"]
mod prepublication_tests;

#[cfg(test)]
#[path = "host_service/tests/display_event.rs"]
mod display_event_tests;

#[cfg(test)]
#[path = "host_service/tests/requester.rs"]
mod requester_tests;

#[cfg(test)]
#[path = "host_service/tests/main_job.rs"]
mod main_job_tests;

#[cfg(test)]
#[path = "host_service/tests/parallel_host.rs"]
mod parallel_host_tests;
