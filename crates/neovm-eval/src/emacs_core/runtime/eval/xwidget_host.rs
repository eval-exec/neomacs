//! Webkit xwidget host calls from any owner (S3b.1 xwidget follow-up).
//!
//! GNU runs `make-xwidget`, `kill-xwidget`, `xwidget-resize`,
//! `xwidget-webkit-goto-uri` and `xwidget-webkit-execute-script` on whichever
//! thread calls them (`src/xwidget.c`: no thread check). The Lisp xwidget
//! model is World state (`GlobalState::xwidgets`); only the native webview
//! call needs the display host, which main holds:
//!
//! - an owner holding the display host (main) calls it directly;
//! - a Green worker in a hosted session sends a typed [`XwidgetHostRequest`]
//!   over the C4b host-service hop, which main serves even while parked;
//! - an owner with no host and no hosted session keeps today's behaviour.
//!
//! `DestroyWebkit` (`kill-xwidget`) defers cancellation (`defers_cancellation()`), matching
//! GNU `Fkill_xwidget`'s `block_input ()` release with no `QUIT`, so a
//! concurrent quit never leaks a native webview.
//!
//! The host half is a plain function of `&mut dyn DisplayHost` and the
//! request (a signature guard below keeps a `Context`, Lisp and `Value` out).

use super::Context;
use super::protocol::DisplayHost;
pub use crate::host_effect::xwidget_host::{
    WebkitHistoryNav, XwidgetFindAction, XwidgetHostReply, XwidgetHostRequest, XwidgetSyntheticKey,
    XwidgetZoomDelta,
};
use neomacs_display_protocol::WebViewId;
use neovm_value::display_vocab::XwidgetScriptRequestId;
use neovm_value::error::{Flow, signal};
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;

fn lisp_string_from_wire(bytes: Vec<u8>, multibyte: bool) -> LispString {
    if multibyte {
        LispString::from_emacs_bytes(bytes)
    } else {
        LispString::from_unibyte(bytes)
    }
}

/// The host half: exactly the host call the direct body makes.
pub(crate) fn perform_xwidget_host(
    host: &mut dyn DisplayHost,
    request: XwidgetHostRequest,
) -> XwidgetHostReply {
    let result = match request {
        XwidgetHostRequest::CreateWebkit { id, width, height } => {
            host.create_webkit_xwidget(WebViewId::new(id), width, height)
        }
        XwidgetHostRequest::DestroyWebkit { id } => host.destroy_webkit_xwidget(WebViewId::new(id)),
        XwidgetHostRequest::ResizeWebkit { id, width, height } => {
            host.resize_webkit_xwidget(WebViewId::new(id), width, height)
        }
        XwidgetHostRequest::LoadWebkitUri {
            id,
            uri,
            uri_multibyte,
        } => host.load_webkit_xwidget_uri(
            WebViewId::new(id),
            lisp_string_from_wire(uri, uri_multibyte),
        ),
        XwidgetHostRequest::LoadWebkitHtml {
            id,
            html,
            html_multibyte,
            base_uri,
            base_uri_multibyte,
        } => host.load_webkit_xwidget_html(
            WebViewId::new(id),
            lisp_string_from_wire(html, html_multibyte),
            lisp_string_from_wire(base_uri, base_uri_multibyte),
        ),
        XwidgetHostRequest::GotoWebkitHistory { id, nav } => {
            host.goto_webkit_xwidget_history(WebViewId::new(id), nav)
        }
        XwidgetHostRequest::ZoomWebkit { id, delta } => {
            host.zoom_webkit_xwidget(WebViewId::new(id), delta)
        }
        XwidgetHostRequest::StopWebkitLoading { id } => {
            host.stop_webkit_xwidget_loading(WebViewId::new(id))
        }
        XwidgetHostRequest::FindWebkit { id, action } => {
            host.find_webkit_xwidget(WebViewId::new(id), action)
        }
        XwidgetHostRequest::SetWebkitCookieStorageFile {
            id,
            file,
            file_multibyte,
        } => host.set_webkit_xwidget_cookie_storage_file(
            WebViewId::new(id),
            lisp_string_from_wire(file, file_multibyte),
        ),
        XwidgetHostRequest::PerformLispyEvent { id, key } => {
            host.perform_xwidget_lispy_event(WebViewId::new(id), key)
        }
        XwidgetHostRequest::ExecuteWebkitScript {
            id,
            request,
            script,
            script_multibyte,
        } => host.execute_webkit_xwidget_script(
            WebViewId::new(id),
            XwidgetScriptRequestId::new(request),
            lisp_string_from_wire(script, script_multibyte),
        ),
    };
    match result {
        Ok(()) => XwidgetHostReply::Done,
        Err(message) => XwidgetHostReply::HostError(message),
    }
}

/// Signature guard (S3b.1 note b): the host half names only the host and the
/// plain request; a `Context`, Lisp callback or `Value` fails to compile.
const _: fn(&mut dyn DisplayHost, XwidgetHostRequest) -> XwidgetHostReply = perform_xwidget_host;

static_assertions::assert_impl_all!(XwidgetHostRequest: Send, Clone);
static_assertions::assert_impl_all!(XwidgetHostReply: Send, Clone);

/// Where an xwidget host call ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XwidgetHostOutcome {
    /// The host method ran (directly or over the hop) and succeeded.
    Ran,
    /// No display host and no hosted session.
    NoHost,
}

impl Context {
    /// Run one webkit xwidget host call where the display host is. A host
    /// refusal is `(error MESSAGE)`, as the direct bodies signal it.
    pub fn xwidget_host(
        &mut self,
        request: XwidgetHostRequest,
    ) -> Result<XwidgetHostOutcome, Flow> {
        let reply = match self.host_route_tier() {
            super::HostRouteTier::LocalMain => self
                .with_local_display_host(|_ctx, host| perform_xwidget_host(host, request))
                .expect("LocalMain has host"),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {
                self.green_host_xwidget(request)?
            }
            super::HostRouteTier::NoHost => return Ok(XwidgetHostOutcome::NoHost),
        };
        match reply {
            XwidgetHostReply::Done => Ok(XwidgetHostOutcome::Ran),
            XwidgetHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
        }
    }
}
