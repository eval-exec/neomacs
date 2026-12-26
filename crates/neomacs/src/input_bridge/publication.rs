//! Native publication into one evaluator's owned, unbounded input channel.
//!
//! Conversion and targeting stay in input_bridge. Publication owns the order:
//! shared primary size, conversion, early quit, enqueue, then one native wake.

use std::fmt;
use std::sync::{Arc, Mutex};

use neomacs_display_runtime::tty_input::Publication;
#[cfg(unix)]
use neomacs_display_runtime::tty_input::{PrimaryTtyInput, PrimaryTtyPublisher};
use neovm_core::emacs_core::eval::{QuitDisposition, QuitInputSource, QuitRequest};
use neovm_core::host_input::HostInputPublisher;
use neovm_core::window::FrameId;

use super::super::{SharedPrimaryWindowSize, record_primary_window_resize};
use super::{
    DisplayEvent, HostInputDelivery, KbInputEvent, convert_display_event,
    finish_host_input_publication, should_log_display_event,
};

/// An observation handle for the existing GUI startup/adoption authority.
/// It observes assignments at publication time; it never owns frame lifecycle.
#[derive(Debug)]
pub(crate) struct GuiPrimaryFrameObserver(Arc<Mutex<Option<FrameId>>>);

/// The original native GUI window uses frame zero until renderer adoption.
/// Primary TTY input instead belongs to terminal zero regardless of selection.
#[derive(Debug)]
pub(crate) enum InputRoute {
    Tty,
    Gui {
        primary_frame: GuiPrimaryFrameObserver,
    },
}

#[derive(Debug)]
enum RoutedInput {
    Deliver(KbInputEvent),
    AwaitingPrimaryResize,
}

impl InputRoute {
    pub(crate) fn gui(primary_frame: Arc<Mutex<Option<FrameId>>>) -> Self {
        Self::Gui {
            primary_frame: GuiPrimaryFrameObserver(primary_frame),
        }
    }

    fn resolve(&self, mut event: KbInputEvent) -> RoutedInput {
        match self {
            Self::Tty => {}
            Self::Gui { primary_frame } => {
                if let KbInputEvent::Resize { emacs_frame_id, .. }
                | KbInputEvent::ResizeRequestCompleted { emacs_frame_id, .. }
                | KbInputEvent::WindowMoved { emacs_frame_id, .. }
                | KbInputEvent::WindowFullscreenChanged { emacs_frame_id, .. }
                | KbInputEvent::WindowIconifyChanged { emacs_frame_id, .. }
                | KbInputEvent::WindowFrameInsetsChanged { emacs_frame_id, .. } = &mut event
                    && *emacs_frame_id == 0
                {
                    let primary = *primary_frame
                        .0
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    match primary {
                        Some(primary) => *emacs_frame_id = primary.0,
                        None => return RoutedInput::AwaitingPrimaryResize,
                    }
                }
            }
        }
        RoutedInput::Deliver(event)
    }
}

/// The production owner is the existing QuitRequest. Its atomic and global
/// attention accounting remain encapsulated by QuitRequest::request.
pub(crate) trait PublicationQuit: Send + fmt::Debug {
    fn request(&self);

    fn request_n(&self, count: u32) {
        for _ in 0..count {
            self.request();
        }
    }

    /// Active GNU `quit_char` (`0..=0o377`), defaulting to `C-g` (`7`).
    fn quit_char(&self) -> i64 {
        7
    }

    /// What a quit character typed at SOURCE does: GNU's store-time check
    /// against the keyboard input lock (`src/keyboard.c:3790-3812`).
    fn quit_disposition(&self, _source: QuitInputSource) -> QuitDisposition {
        QuitDisposition::Interrupt
    }
}

impl PublicationQuit for QuitRequest {
    fn request(&self) {
        QuitRequest::request(self);
    }

    fn request_n(&self, count: u32) {
        QuitRequest::request_n(self, count);
    }

    fn quit_char(&self) -> i64 {
        QuitRequest::quit_char(self)
    }

    fn quit_disposition(&self, source: QuitInputSource) -> QuitDisposition {
        QuitRequest::quit_disposition(self, source)
    }
}

/// Per-owner deterministic ordering witness; absent from production layouts.
#[cfg(test)]
enum BeforeEnqueue {
    Inactive,
    Observe(std::sync::Arc<dyn Fn(&KbInputEvent) + Send + Sync>),
}

#[cfg(test)]
impl fmt::Debug for BeforeEnqueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inactive => f.write_str("BeforeEnqueue::Inactive"),
            Self::Observe(_) => f.write_str("BeforeEnqueue::Observe"),
        }
    }
}

#[cfg(test)]
impl BeforeEnqueue {
    fn observe(&self, input: &KbInputEvent) {
        match self {
            Self::Inactive => {}
            Self::Observe(observer) => observer(input),
        }
    }
}

/// Application routing policy; queue and wake authority stay inseparable in core.
#[derive(Debug)]
pub(crate) struct InputPublisher<Q = QuitRequest> {
    input: HostInputPublisher,
    primary_window_size: SharedPrimaryWindowSize,
    route: InputRoute,
    quit_requested: Q,
    #[cfg(test)]
    before_enqueue: BeforeEnqueue,
}

static_assertions::assert_impl_all!(GuiPrimaryFrameObserver: Send, Sync, fmt::Debug);
static_assertions::assert_not_impl_any!(GuiPrimaryFrameObserver: Clone, Copy);
static_assertions::assert_impl_all!(InputPublisher: Send, Sync, fmt::Debug);
static_assertions::assert_not_impl_any!(InputPublisher: Clone, Copy);

impl<Q: PublicationQuit> InputPublisher<Q> {
    /// The Context owner installs this typed connection before constructing a router.
    pub(crate) fn new(
        input: HostInputPublisher,
        route: InputRoute,
        primary_window_size: SharedPrimaryWindowSize,
        quit_requested: Q,
    ) -> Self {
        Self {
            input,
            primary_window_size,
            route,
            quit_requested,
            #[cfg(test)]
            before_enqueue: BeforeEnqueue::Inactive,
        }
    }

    pub(crate) fn publish_display(&mut self, event: &DisplayEvent) -> Publication {
        let should_log = should_log_display_event(event);
        if should_log {
            tracing::debug!("input-bridge: received display event {:?}", event);
        }
        record_primary_window_resize(&self.primary_window_size, event);
        let route = &self.route;
        let converted = convert_display_event(event)
            .into_iter()
            .filter_map(|input| match route.resolve(input) {
                RoutedInput::Deliver(input) => {
                    if should_log {
                        tracing::debug!(
                            "input-bridge: converted display event {:?} to keyboard event {:?}",
                            event,
                            input
                        );
                    }
                    Some(input)
                }
                RoutedInput::AwaitingPrimaryResize => None,
            });
        self.publish_batch(converted)
    }

    /// Font events are already core input; avoid materializing a singleton iterator.
    pub(crate) fn publish_core(&mut self, input: KbInputEvent) -> Publication {
        let (quit_count, remainder) = self.prepare_enqueue(input);
        if let Some(event) = remainder {
            let delivery = finish_host_input_publication(self.input.send(event));
            if delivery == HostInputDelivery::ReceiverClosed {
                return publication_result(delivery);
            }
            if quit_count != 0 {
                return publication_result(finish_host_input_publication(self.input.notify_wake()));
            }
            return publication_result(delivery);
        }
        if quit_count != 0 {
            return publication_result(finish_host_input_publication(self.input.notify_wake()));
        }
        Publication::Delivered
    }

    /// GNU `kbd_buffer_store_event_hold` (`src/keyboard.c:3776-3836`):
    /// intercept occurrences of the active `quit_char`, raise `QuitRequest`
    /// before any enqueue, and return only the remaining non-quit input event
    /// (if any) so a physical `quit_char` is never duplicated onto `input_rx`.
    ///
    /// While input is locked to another keyboard, a quit character typed
    /// here is stored as ordinary input instead; the evaluator queues it on
    /// its own keyboard (`src/keyboard.c:3794-3812`).
    fn prepare_enqueue(&self, input: KbInputEvent) -> (u32, Option<KbInputEvent>) {
        let quit_char = self.quit_requested.quit_char();
        // Ask only for input that carries the quit character: the check
        // reads the published lock.
        let disposition = match input.quit_input_source() {
            Some(source) if input.is_quit_input(quit_char) => {
                self.quit_requested.quit_disposition(source)
            }
            Some(_) | None => QuitDisposition::Interrupt,
        };
        let (quit_count, remainder) = match disposition {
            QuitDisposition::Interrupt => input.intercept_quit_char(quit_char),
            QuitDisposition::QueueForKeyboard => (0, Some(input)),
        };
        if quit_count != 0 {
            self.quit_requested.request_n(quit_count);
        }
        #[cfg(test)]
        if let Some(ref event) = remainder {
            self.before_enqueue.observe(event);
        }
        (quit_count, remainder)
    }

    fn publish_batch(&self, inputs: impl IntoIterator<Item = KbInputEvent>) -> Publication {
        let mut intercepted_quit = false;
        let prepared = inputs.into_iter().filter_map(|input| {
            let (quit_count, remainder) = self.prepare_enqueue(input);
            if quit_count != 0 {
                intercepted_quit = true;
            }
            remainder
        });
        let delivery = finish_host_input_publication(self.input.send_batch(prepared));
        if delivery == HostInputDelivery::ReceiverClosed {
            return publication_result(delivery);
        }
        if intercepted_quit {
            return publication_result(finish_host_input_publication(self.input.notify_wake()));
        }
        publication_result(delivery)
    }
}

fn publication_result(delivery: HostInputDelivery) -> Publication {
    match delivery {
        HostInputDelivery::Published => Publication::Delivered,
        HostInputDelivery::ReceiverClosed => Publication::ReceiverClosed,
    }
}

/// A GUI-route router cannot be used as the runtime's primary TTY publisher.
#[derive(Debug)]
#[repr(transparent)]
pub(crate) struct PrimaryInputPublisher<Q = QuitRequest> {
    inner: InputPublisher<Q>,
}

static_assertions::assert_impl_all!(PrimaryInputPublisher: Send, fmt::Debug);
static_assertions::assert_eq_size!(PrimaryInputPublisher, InputPublisher);
static_assertions::assert_not_impl_any!(PrimaryInputPublisher: Clone, Copy);
#[cfg(unix)]
static_assertions::assert_not_impl_any!(InputPublisher: PrimaryTtyPublisher);

impl<Q: PublicationQuit> PrimaryInputPublisher<Q> {
    pub(crate) fn new(
        input: HostInputPublisher,
        primary_window_size: SharedPrimaryWindowSize,
        quit_requested: Q,
    ) -> Self {
        Self {
            inner: InputPublisher::new(input, InputRoute::Tty, primary_window_size, quit_requested),
        }
    }
}

#[cfg(not(unix))]
impl PrimaryInputPublisher {
    pub(crate) fn into_legacy(self) -> InputPublisher {
        self.inner
    }
}

#[cfg(unix)]
impl<Q: PublicationQuit + 'static> PrimaryTtyPublisher for PrimaryInputPublisher<Q> {
    fn publish(&mut self, input: PrimaryTtyInput) -> Publication {
        self.inner.publish_display(&DisplayEvent::from(input))
    }
}

#[cfg(test)]
#[path = "publication/tests/publication_test.rs"]
mod tests;
