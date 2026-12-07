//! Evaluator-bound input reception (stage-6 S6-2 split).
//!
//! `HostInputReceiver` is the World's one host input slot, so the receiving
//! half and the Context accessors stay in eval.  The publisher service lives in
//! `emacs_core::host_input` (system) and re-exports this type for the
//! `crate::host_input` facade; the publisher reaches the receiver downward.

#[cfg(any(test, feature = "redisplay-test-policy", feature = "test-support"))]
use super::Context;
use super::keyboard::InputEvent;
use crossbeam_channel::Receiver;

/// The receiving half is constructed only with its notifying publisher.
/// The World owns this optional host connection; absence still denotes batch input.
#[derive(Default, Debug)]
#[repr(transparent)]
#[doc(hidden)]
pub struct HostInputReceiver(Option<Receiver<InputEvent>>);

impl HostInputReceiver {
    /// Pair a fresh receiver with the Context (the publisher service owns the
    /// sending half and installs through this constructor).
    #[inline]
    #[doc(hidden)]
    pub fn from_receiver(receiver: Receiver<InputEvent>) -> Self {
        Self(Some(receiver))
    }

    #[inline]
    #[doc(hidden)]
    pub fn as_ref(&self) -> Option<&Receiver<InputEvent>> {
        self.0.as_ref()
    }

    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.0 = None;
    }
}

impl super::Context {
    /// Make RECEIVER the World's host input.  Every owner reads this one
    /// slot through [`Self::host_input_receiver`]; none caches its own copy,
    /// so an owner that existed before the host attached (a daemon's startup
    /// worker, then `emacsclient`) reads it too.  GNU has one kbd_buffer for
    /// every thread and terminal, and `read_char`/`kbd_buffer_get_event` have
    /// no thread test (keyboard.c).
    pub(super) fn publish_host_input(&mut self, receiver: HostInputReceiver) {
        let attached = receiver.as_ref().is_some();
        let mut guard = self.world_lease().host_input();
        *guard = receiver;
        self.world_lease().set_host_input_attached(attached);
    }

    /// The host input connection is gone for every owner.
    pub(super) fn retract_host_input(&mut self) {
        let mut guard = self.world_lease().host_input();
        guard.clear();
        self.world_lease().set_host_input_attached(false);
    }

    /// The World's host input receiver, or `None` without a host (batch).
    /// A handle on the one channel (crossbeam receivers are multi-consumer:
    /// each event goes to exactly one receive), so the caller holds no World
    /// borrow while it waits or runs Lisp.
    #[inline]
    #[doc(hidden)]
    pub fn host_input_receiver(&self) -> Option<Receiver<InputEvent>> {
        if !self.world_lease().has_host_input_fast() {
            return None;
        }
        self.world_lease().host_input().as_ref().cloned()
    }

    /// Whether a host input connection is attached to the World.
    #[inline(always)]
    #[doc(hidden)]
    pub fn has_host_input(&self) -> bool {
        self.world_lease().has_host_input_fast()
    }

    /// Whether host input is queued and not yet received by any owner.
    #[inline(always)]
    #[doc(hidden)]
    pub fn host_input_queued(&self) -> bool {
        self.world_lease().has_host_input_fast()
            && self
                .world_lease()
                .host_input()
                .as_ref()
                .is_some_and(|rx| !rx.is_empty())
    }
}

static_assertions::assert_eq_size!(HostInputReceiver, Option<Receiver<InputEvent>>);
static_assertions::assert_eq_align!(HostInputReceiver, Option<Receiver<InputEvent>>);

#[cfg(any(test, feature = "redisplay-test-policy", feature = "test-support"))]
impl Context {
    /// Observe host input in dependent frontend fixtures without a raw receiver.
    #[doc(hidden)]
    pub fn receive_host_input_for_test(
        &self,
        timeout: std::time::Duration,
    ) -> Result<InputEvent, crossbeam_channel::RecvTimeoutError> {
        self.host_input_receiver()
            .ok_or(crossbeam_channel::RecvTimeoutError::Disconnected)?
            .recv_timeout(timeout)
    }
}
