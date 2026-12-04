//! Production safepoint polls (E4-DESIGN §5).
//!
//! Each name is one call. The batch closure runs only inside [`Mutator::poll`]
//! after this owner's per-owner poll word has `POLL_STOP_REQUESTED` set and
//! the canonical gate confirms a targeting stop. `poll_region_refill` is the
//! only one that requests a stop, and only the keeper collects.

#![forbid(unsafe_code)]

use std::num::NonZeroU64;

use neovm_value::tagged::gc::{Mutator, Rendezvous, RendezvousError, Request};
use neovm_value::tagged::transport::SharedRoot;

pub(crate) use neovm_value::tagged::gc::PollOutcome;

/// Called by the E4 engine's compound-form entry and its form-return
/// boundary. The engine is test-only until the executor lands, so the compiler
/// still sees this as dead.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the test-only E4 engine calls this")
)]
pub(crate) fn poll_interp_call_entry(
    owner: &mut Mutator<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    owner.poll(roots)
}

/// Called by the E4 engine's `progn` body step. The engine is test-only until
/// the executor lands, so the compiler still sees this as dead.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the test-only E4 engine calls this")
)]
pub(crate) fn poll_interp_back_edge(
    owner: &mut Mutator<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    owner.poll(roots)
}

/// Called by the VM executor at every taken backward branch (`VmExec::jump`
/// through `OwnerPoll`, the production caller since phase 4 slice 1b).
pub(crate) fn poll_vm_back_edge(
    owner: &mut Mutator<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    crate::emacs_core::jit::parallel::assert_not_in_nmjit_leaf_call("poll_vm_back_edge");
    owner.poll(roots)
}

/// Called by the VM executor before `Call`, `Apply`, `CallBuiltin` and
/// `CallBuiltinSym` (GNU `Bcall`'s `maybe_quit`, bytecode.c:781); the
/// production caller is `VmExec::step_call` through `OwnerPoll`.
pub(crate) fn poll_vm_call(
    owner: &mut Mutator<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    crate::emacs_core::jit::parallel::assert_not_in_nmjit_leaf_call("poll_vm_call");
    owner.poll(roots)
}

/// Does not release the witness. The E2 stop protocol does that.
///
/// Called before every serial escape: the VM executor's `escape_inner` and
/// unwind escapes through `OwnerPoll` in production, the E4 engine in tests.
pub(crate) fn poll_serial_request(
    owner: &mut Mutator<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    crate::emacs_core::jit::parallel::assert_not_in_nmjit_leaf_call("poll_serial_request");
    owner.poll(roots)
}

/// Called by the `nmjit` `CallConv::PreserveAll` safepoint slow path
/// (`JIT-MODERN-r1` Q3) after linking `NativeFrameAnchor` into
/// `OwnerRuntimeV2::last_native_frame`, so `roots` publishes BOTH `FrameArena`
/// and exact Cranelift `UserStackMap` native roots.
pub(crate) fn poll_nmjit_safepoint(
    owner: &mut Mutator<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    crate::emacs_core::jit::parallel::assert_not_in_nmjit_leaf_call("poll_nmjit_safepoint");
    owner.poll(roots)
}

/// Allocation-region refill. Requests a stop, then parks through [`Mutator::poll`].
/// The closure is the complete `publish_scan` batch and runs only on that slow path.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the test-only owner reserve refill calls this")
)]
pub(crate) fn poll_region_refill(
    owner: &mut Mutator<'_>,
    rendezvous: Rendezvous<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    let _epoch = request_active(rendezvous)?;
    owner.poll(roots)
}

fn request_active(rendezvous: Rendezvous<'_>) -> Result<NonZeroU64, RendezvousError> {
    loop {
        match rendezvous.request() {
            Ok(Request::Active(epoch)) => return Ok(epoch),
            Ok(Request::Queued) => std::thread::yield_now(),
            Err(RendezvousError::Busy) => std::thread::yield_now(),
            Err(error) => return Err(error),
        }
    }
}
