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
use num_enum::{IntoPrimitive, TryFromPrimitive};

/// Input-wait contract for the World's host input slot.
///
/// Separates three states that a single `bool` conflated:
/// - [`HostInputMode::DetachedEof`]: embedded / in-process evaluator with no
///   host input source attached (default for `Context::new()`, and entered on
///   `retract_host_input()` / display terminal disconnect). Unbounded
///   `read_char` services pending timers, watches, and live subprocesses, then
///   returns EOF (`Ok(None)`) once no wake source remains.
/// - [`HostInputMode::BatchBlocking`]: real CLI noninteractive / `--batch`
///   process with no frontend channel. Mirrors GNU Emacs 31.1
///   (`src/keyboard.c:4055-4154`): unbounded reads block indefinitely in
///   `wait_reading_process_output`.
/// - [`HostInputMode::Attached`]: live interactive GUI/TTY/daemon frontend
///   channel installed in `World.host_input`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, IntoPrimitive, TryFromPrimitive)]
#[repr(u8)]
#[doc(hidden)]
pub enum HostInputMode {
    #[default]
    DetachedEof = 0,
    BatchBlocking = 1,
    Attached = 2,
}

/// The receiving half is constructed only with its notifying publisher.
/// The World owns this optional host connection; when absent, [`HostInputMode`]
/// distinguishes embedded `DetachedEof` from CLI `BatchBlocking`.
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
        let mode = if receiver.as_ref().is_some() {
            HostInputMode::Attached
        } else {
            HostInputMode::DetachedEof
        };
        let mut guard = self.world_lease().host_input();
        *guard = receiver;
        self.world_lease().set_host_input_mode(mode);
    }

    /// Opt a real CLI `--batch` / noninteractive process into GNU Emacs 31.1's
    /// blocking wait semantics (`src/keyboard.c:4055-4154`) when no interactive
    /// host input channel is attached.
    #[doc(hidden)]
    pub fn enable_batch_blocking_input(&mut self) {
        let guard = self.world_lease().host_input();
        if guard.as_ref().is_none() {
            self.world_lease()
                .set_host_input_mode(HostInputMode::BatchBlocking);
        }
        drop(guard);
    }

    /// Current host input wait mode for this World.
    #[inline(always)]
    #[doc(hidden)]
    pub fn host_input_mode(&self) -> HostInputMode {
        self.world_lease().host_input_mode()
    }

    /// The host input connection is gone for every owner.
    pub(super) fn retract_host_input(&mut self) {
        let mut guard = self.world_lease().host_input();
        guard.clear();
        self.world_lease()
            .set_host_input_mode(HostInputMode::DetachedEof);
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
