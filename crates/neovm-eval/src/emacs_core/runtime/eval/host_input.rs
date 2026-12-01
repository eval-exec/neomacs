//! Evaluator-bound input reception (stage-6 S6-2 split).
//!
//! `HostInputReceiver` is a `Context` field, so the receiving half and the
//! Context-owned test helper stay in eval.  The publisher service lives in
//! `emacs_core::host_input` (system) and re-exports this type for the
//! `crate::host_input` facade; the publisher reaches the receiver downward.

#[cfg(any(test, feature = "redisplay-test-policy", feature = "test-support"))]
use super::Context;
use super::keyboard::InputEvent;
use crossbeam_channel::Receiver;

/// The receiving half is constructed only with its notifying publisher.
/// Context owns this optional host connection; absence still denotes batch input.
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

    /// A second receiving half of the same connection (crossbeam channels
    /// are multi-consumer: each event goes to exactly one receiver). The
    /// World keeps one so every Green owner reads the host's input, as any
    /// GNU thread may (keyboard.c `read_char` has no thread test).
    pub(crate) fn share(&self) -> Self {
        Self(self.0.clone())
    }
}

impl super::Context {
    /// Make RECEIVER this Context's host input and the World's: owners
    /// built later adopt it ([`Self::adopt_host_input_at_construction`]).
    pub(super) fn publish_host_input(&mut self, receiver: HostInputReceiver) {
        *self.world_lease().host_input().borrow_mut() = receiver.share();
        self.input_rx = receiver;
    }

    /// The host input connection is gone: neither this owner nor a later one
    /// reads it. An owner that adopted it earlier sees the disconnect itself.
    pub(super) fn retract_host_input(&mut self) {
        self.world_lease().host_input().borrow_mut().clear();
        self.input_rx.clear();
    }

    /// A freshly built Green owner reads the World's host input, so a
    /// worker's `read-event` waits for the next key as any GNU thread does
    /// (keyboard.c `read_char`/`kbd_buffer_get_event` have no thread test).
    /// Construction only, like the frontend seams: an owner built before
    /// the host attached keeps none.
    pub(crate) fn adopt_host_input_at_construction(&mut self) {
        debug_assert!(
            self.input_rx.as_ref().is_none(),
            "a freshly built owner holds no host input"
        );
        let adopted = self.world_lease().host_input().borrow().share();
        self.input_rx = adopted;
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
        self.input_rx
            .as_ref()
            .ok_or(crossbeam_channel::RecvTimeoutError::Disconnected)?
            .recv_timeout(timeout)
    }
}
