//! GUI frame native-window changes from any owner (S3b.1 class 2).
//!
//! GNU runs `set-frame-position`, `make-frame-visible`, `x-focus-frame`,
//! frame parameter changes and the rest on whichever thread calls them
//! (frame.c, xfns.c, xterm.c have no thread test). The Lisp frame model is
//! World state and every owner updates it as main does; only the native
//! window call needs the display host, which main holds:
//!
//! - an owner holding the display host (main) calls it directly;
//! - a Green worker in a hosted session sends a typed [`FrameHostRequest`]
//!   over the C4b host-service hop, which main serves even while parked;
//! - an owner with no host and no hosted session has no native window to
//!   change (unchanged: the model-only behaviour of an unhosted session).
//!
//! The host half is a plain function of `&mut dyn DisplayHost` and the
//! request (a signature guard below keeps a `Context`, Lisp and `Value`
//! out of it). A host refusal is the direct body's `(error MESSAGE)`.

use super::Context;
use super::protocol::DisplayHost;
pub use crate::host_effect::frame_host::{
    FrameFullscreenMode, FrameHostReply, FrameHostRequest, FrameVisibilityMode, GuiFrameResize,
};
use neovm_value::display_vocab::{FrameFullscreen, FrameId, FrameVisibility};
use neovm_value::error::{Flow, signal};
use neovm_value::value::Value;

/// The host half: exactly the host call the direct body makes.
pub(crate) fn perform_frame_host(
    host: &mut dyn DisplayHost,
    request: FrameHostRequest,
) -> FrameHostReply {
    let result = match request {
        FrameHostRequest::Position { frame, x, y } => {
            host.set_gui_frame_position(FrameId(frame), x, y)
        }
        FrameHostRequest::Undecorated { frame, undecorated } => {
            host.set_gui_frame_undecorated(FrameId(frame), undecorated)
        }
        FrameHostRequest::Fullscreen { frame, fullscreen } => {
            host.set_gui_frame_fullscreen(FrameId(frame), fullscreen_from_mode(fullscreen))
        }
        FrameHostRequest::Visibility { frame, visibility } => {
            host.set_gui_frame_visibility(FrameId(frame), visibility_from_mode(visibility))
        }
        FrameHostRequest::ShowChild { frame } => host.show_gui_child_frame(FrameId(frame)),
        FrameHostRequest::RemoveChild { frame } => host.remove_gui_child_frame(FrameId(frame)),
        FrameHostRequest::Focus { frame, no_activate } => {
            host.focus_gui_frame(FrameId(frame), no_activate)
        }
        FrameHostRequest::FocusRedirects(redirects) => host.set_gui_frame_focus_redirects(
            redirects
                .into_iter()
                .map(|(frame, target)| (FrameId(frame), target.map(FrameId)))
                .collect(),
        ),
        FrameHostRequest::Alpha {
            frame,
            alpha_bits,
            limit_bits,
        } => host.set_gui_frame_alpha(
            FrameId(frame),
            alpha_bits.map(f32::from_bits),
            f32::from_bits(limit_bits),
        ),
        FrameHostRequest::Resize(resize) => host.resize_gui_frame(gui_frame_request(resize)),
    };
    match result {
        Ok(()) => FrameHostReply::Done,
        Err(message) => FrameHostReply::HostError(message),
    }
}

/// Signature guard (S3b.1 note b): the host half names only the host and the
/// plain request; a `Context`, Lisp callback or `Value` fails to compile.
const _: fn(&mut dyn DisplayHost, FrameHostRequest) -> FrameHostReply = perform_frame_host;

static_assertions::assert_impl_all!(FrameHostRequest: Send, Clone);
static_assertions::assert_impl_all!(FrameHostReply: Send, Clone);

pub fn fullscreen_mode(fullscreen: FrameFullscreen) -> FrameFullscreenMode {
    match fullscreen {
        FrameFullscreen::Windowed => FrameFullscreenMode::Windowed,
        FrameFullscreen::Fullboth => FrameFullscreenMode::Fullboth,
        FrameFullscreen::Fullscreen => FrameFullscreenMode::Fullscreen,
        FrameFullscreen::Fullwidth => FrameFullscreenMode::Fullwidth,
        FrameFullscreen::Fullheight => FrameFullscreenMode::Fullheight,
        FrameFullscreen::Maximized => FrameFullscreenMode::Maximized,
    }
}

fn fullscreen_from_mode(mode: FrameFullscreenMode) -> FrameFullscreen {
    match mode {
        FrameFullscreenMode::Windowed => FrameFullscreen::Windowed,
        FrameFullscreenMode::Fullboth => FrameFullscreen::Fullboth,
        FrameFullscreenMode::Fullscreen => FrameFullscreen::Fullscreen,
        FrameFullscreenMode::Fullwidth => FrameFullscreen::Fullwidth,
        FrameFullscreenMode::Fullheight => FrameFullscreen::Fullheight,
        FrameFullscreenMode::Maximized => FrameFullscreen::Maximized,
    }
}

pub fn visibility_mode(visibility: FrameVisibility) -> FrameVisibilityMode {
    match visibility {
        FrameVisibility::Visible => FrameVisibilityMode::Visible,
        FrameVisibility::Iconified => FrameVisibilityMode::Iconified,
        FrameVisibility::Invisible => FrameVisibilityMode::Invisible,
    }
}

fn visibility_from_mode(mode: FrameVisibilityMode) -> FrameVisibility {
    match mode {
        FrameVisibilityMode::Visible => FrameVisibility::Visible,
        FrameVisibilityMode::Iconified => FrameVisibility::Iconified,
        FrameVisibilityMode::Invisible => FrameVisibility::Invisible,
    }
}

/// The plain image of REQUEST for the host-service boundary.
pub fn resize_request(request: super::GuiFrameHostRequest) -> FrameHostRequest {
    let hints = request.geometry_hints;
    FrameHostRequest::Resize(GuiFrameResize {
        frame: request.frame_id.0,
        resize_request_id: request.resize_request_id.map(|id| id.get()),
        width: request.width,
        height: request.height,
        title_multibyte: request.title.is_multibyte(),
        title: request.title.as_bytes().to_vec(),
        geometry_hints: [
            hints.base_width,
            hints.base_height,
            hints.min_width,
            hints.min_height,
            hints.width_inc,
            hints.height_inc,
        ],
        visibility: visibility_mode(request.visibility),
        decorated: request.decorated,
        fullscreen: request.fullscreen.map(fullscreen_mode),
    })
}

fn gui_frame_request(resize: GuiFrameResize) -> super::GuiFrameHostRequest {
    let [
        base_width,
        base_height,
        min_width,
        min_height,
        width_inc,
        height_inc,
    ] = resize.geometry_hints;
    super::GuiFrameHostRequest {
        frame_id: FrameId(resize.frame),
        resize_request_id: resize
            .resize_request_id
            .and_then(neovm_value::display_vocab::GuiResizeRequestId::new),
        width: resize.width,
        height: resize.height,
        title: if resize.title_multibyte {
            neovm_value::heap_types::LispString::from_emacs_bytes(resize.title)
        } else {
            neovm_value::heap_types::LispString::from_unibyte(resize.title)
        },
        geometry_hints: neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints {
            base_width,
            base_height,
            min_width,
            min_height,
            width_inc,
            height_inc,
        },
        visibility: visibility_from_mode(resize.visibility),
        decorated: resize.decorated,
        fullscreen: resize.fullscreen.map(fullscreen_from_mode),
    }
}

/// Where a frame host call ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameHostOutcome {
    /// The host method ran (directly or over the hop) and succeeded.
    Ran,
    /// No display host and no hosted session: no native window to change.
    NoHost,
}

impl Context {
    /// Run one GUI frame native-window change where the display host is.
    /// A host refusal is `(error MESSAGE)`, as the direct bodies signal it.
    pub fn frame_host(&mut self, request: FrameHostRequest) -> Result<FrameHostOutcome, Flow> {
        let reply = if let Some(host) = self.display_host.as_deref_mut() {
            perform_frame_host(host, request)
        } else if self.is_green_worker_owner() && self.in_hosted_green_session() {
            self.green_host_frame(request)?
        } else {
            return Ok(FrameHostOutcome::NoHost);
        };
        match reply {
            FrameHostReply::Done => Ok(FrameHostOutcome::Ran),
            FrameHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
        }
    }

    /// Run F, a body that makes host calls, with VALUES rooted while those
    /// calls hop (S3b.1 hop-roots).
    ///
    /// A routed host call parks this owner and gives up the Baton: other
    /// threads run, and a collection can run, before the owner reads what
    /// it kept. The park keeps this owner's roots (its specpdl, scratch
    /// roots and stack), but a `Value` held only in a Rust local is not one.
    /// Root every Value F reads after a hop that no argument, Lisp stack slot
    /// or root already holds. That covers a Value read from mutable shared
    /// state (frame parameters, face tables, variable values, an object's
    /// slots), since another thread may replace it, and a Value freshly
    /// allocated before the hop.
    ///
    /// The roots are specpdl entries, removed when F returns, on success or
    /// error. On main, where host calls do not hop, F runs unrooted as
    /// before.
    pub fn with_host_hop_roots<T>(
        &mut self,
        values: &[Value],
        f: impl FnOnce(&mut Self) -> Result<T, Flow>,
    ) -> Result<T, Flow> {
        if self.display_host.is_some() || !self.has_frame_host_route() {
            return f(self);
        }
        let scope = self.save_specpdl_roots();
        for value in values {
            self.push_specpdl_root(*value);
        }
        let result = f(self);
        self.restore_specpdl_roots(scope);
        result
    }

    /// Whether a frame host call from this owner reaches a native window
    /// (directly or routed). Callers that build a request only to discard
    /// it can skip the work when this is false.
    pub fn has_frame_host_route(&self) -> bool {
        self.display_host.is_some()
            || (self.is_green_worker_owner() && self.in_hosted_green_session())
    }
}
