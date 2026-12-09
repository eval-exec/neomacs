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

/// The compound-form entry poll of an owner-local tree walker. PVM step 4
/// deleted the E4 tree-walk stepper that called it; the poll rows still drive
/// it as a plain `Mutator::poll` wrapper, so the compiler sees it as dead.
#[cfg_attr(not(test), expect(dead_code, reason = "only the poll rows call this"))]
pub(crate) fn poll_interp_call_entry(
    owner: &mut Mutator<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    owner.poll(roots)
}

/// The body-step poll of an owner-local tree walker. PVM step 4 deleted the
/// E4 tree-walk stepper that called it; the poll rows still drive it as a
/// plain `Mutator::poll` wrapper, so the compiler sees it as dead.
#[cfg_attr(not(test), expect(dead_code, reason = "only the poll rows call this"))]
pub(crate) fn poll_interp_back_edge(
    owner: &mut Mutator<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    owner.poll(roots)
}

/// Called at a parallel owner's poll edge: the serial VM's owner mode takes
/// it in its slow path (`SerialOwnerPort::stop_or_interrupt`), at a backward
/// branch or a `Call` whose poll words were set.
pub(crate) fn poll_vm_back_edge(
    owner: &mut Mutator<'_>,
    roots: impl FnOnce() -> Result<Vec<SharedRoot>, RendezvousError>,
) -> Result<PollOutcome, RendezvousError> {
    crate::emacs_core::jit::parallel::assert_not_in_nmjit_leaf_call("poll_vm_back_edge");
    owner.poll(roots)
}

/// Called by the `nmjit` `CallConv::PreserveAll` safepoint slow path
/// (`JIT-MODERN-r1` Q3) after linking `NativeFrameAnchor` into
/// `OwnerRuntimeV2::last_native_frame`, so `roots` publishes BOTH the owner
/// engine's roots and exact Cranelift `UserStackMap` native roots.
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
