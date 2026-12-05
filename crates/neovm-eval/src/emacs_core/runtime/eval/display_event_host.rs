//! The host half of host-affine frontend events (S3b.1 class 8).
//!
//! A Green worker holds a host input receiver (CUT4C §1.7), so it can drain
//! a frontend event whose handler calls the display host: system font
//! changes, a display reset, an image-state change. GNU's kbd_buffer is
//! served to whichever thread reads first and the display is global, so the
//! reader services the event. Here the reader services it too, in queue
//! order; only the host method runs where the display host is:
//!
//! - an owner holding the display host (main) calls it directly;
//! - a Green worker in a hosted session sends a typed
//!   [`DisplayEventRequest`] over the C4b host-service hop, which main runs
//!   even while parked (`thread-join`, `sit-for`, `read-event`);
//! - an owner with no host and no hosted session has nothing to call.
//!
//! The host half is a plain function of `&mut dyn DisplayHost` and the
//! request: it cannot reach a `Context`, run Lisp or touch a `Value`
//! (the signature guard below). A hop that does not complete (closing
//! session, quit, thread signal) puts the event back at the head of the
//! queue and returns the Flow: the event is never consumed without its host
//! half.

use super::Context;
use super::keyboard::InputEvent;
use super::protocol::{DisplayHost, SystemFontName, SystemFontRole, SystemFonts};
use crate::host_effect::display_event::{DisplayEventReply, DisplayEventRequest};
use neomacs_display_protocol::{ImageId, ImageLoadAttempt, ImageLoadToken, ImageStateEvent};
use neovm_value::error::Flow;

/// The host half: the exact host calls the direct handlers make. No
/// `Context` parameter by construction (the signature guard below).
pub(crate) fn perform_display_event(
    host: &mut dyn DisplayHost,
    request: DisplayEventRequest,
) -> DisplayEventReply {
    match request {
        DisplayEventRequest::SystemFonts {
            monospace,
            application,
        } => {
            let fonts = system_fonts_from_names(monospace, application);
            let changed = |role| host.system_font(role) != fonts.get(role);
            let monospace = changed(SystemFontRole::Monospace);
            let application = changed(SystemFontRole::Application);
            // Queries must see the new facts even when font-use-system-font
            // is nil.
            host.update_system_fonts(fonts);
            DisplayEventReply::SystemFontsChanged {
                monospace,
                application,
            }
        }
        DisplayEventRequest::DisplayReset => {
            host.display_reset();
            DisplayEventReply::Done
        }
        DisplayEventRequest::ImageDecodeCompleted { image, attempt } => {
            match ImageLoadAttempt::new(attempt) {
                Some(attempt) => host.reconcile_image_catalog_for_media_rebuild(
                    ImageStateEvent::DecodeCompleted(ImageLoadToken::new(
                        ImageId::new(image),
                        attempt,
                    )),
                ),
                None => tracing::error!(image, "image decode completion with a zero attempt"),
            }
            DisplayEventReply::Done
        }
        DisplayEventRequest::ImageEvicted { image } => {
            host.reconcile_image_catalog_for_media_rebuild(ImageStateEvent::Evicted(ImageId::new(
                image,
            )));
            DisplayEventReply::Done
        }
    }
}

/// Structural guard (lead review, S3b.1 class 8 note b): the host half's
/// signature names only the host and the plain request. Adding a `Context`,
/// a Lisp callback or a `Value` to it fails to compile here.
const _: fn(&mut dyn DisplayHost, DisplayEventRequest) -> DisplayEventReply = perform_display_event;

static_assertions::assert_impl_all!(DisplayEventRequest: Send, Clone);
static_assertions::assert_impl_all!(DisplayEventReply: Send, Copy);

fn system_fonts_from_names(monospace: Option<String>, application: Option<String>) -> SystemFonts {
    // The names were validated by `SystemFontName::new` on the sending side.
    SystemFonts::new(
        monospace.and_then(SystemFontName::new),
        application.and_then(SystemFontName::new),
    )
}

pub(crate) fn system_fonts_request(fonts: &SystemFonts) -> DisplayEventRequest {
    let name = |role| {
        fonts
            .get(role)
            .map(|name: &SystemFontName| name.as_str().to_owned())
    };
    DisplayEventRequest::SystemFonts {
        monospace: name(SystemFontRole::Monospace),
        application: name(SystemFontRole::Application),
    }
}

pub(crate) fn image_state_request(event: ImageStateEvent) -> DisplayEventRequest {
    match event {
        ImageStateEvent::DecodeCompleted(token) => DisplayEventRequest::ImageDecodeCompleted {
            image: token.image().get(),
            attempt: token.attempt().get(),
        },
        ImageStateEvent::Evicted(image) => DisplayEventRequest::ImageEvicted { image: image.get() },
    }
}

/// Where the host half ran.
pub(crate) enum DisplayEventHost {
    /// The host method ran (directly or over the hop).
    Ran(DisplayEventReply),
    /// No display host and no hosted session: nothing to call (unchanged
    /// behaviour of an unhosted owner).
    NoHost,
}

impl Context {
    /// Run the host half of a host-affine frontend event. EVENT is the event
    /// being serviced: if a routed hop does not complete, it goes back to
    /// the head of the World queue before the Flow returns.
    pub(crate) fn run_display_event_host(
        &mut self,
        request: DisplayEventRequest,
        event: InputEvent,
    ) -> Result<DisplayEventHost, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                let reply = self
                    .with_local_display_host(|_ctx, host| perform_display_event(host, request))
                    .expect("LocalMain has host");
                return Ok(DisplayEventHost::Ran(reply));
            }
            super::HostRouteTier::NoHost => return Ok(DisplayEventHost::NoHost),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_display_event(request) {
            Ok(reply) => Ok(DisplayEventHost::Ran(reply)),
            Err(flow) => {
                // Not serviced: keep it for the next reader (main, or this
                // worker after the condition), never drop it.
                self.command_loop
                    .keyboard
                    .pending_input_events
                    .push_front(event);
                Err(flow)
            }
        }
    }
}
