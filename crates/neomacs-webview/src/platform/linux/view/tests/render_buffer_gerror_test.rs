use std::ptr;

use super::super::NetworkSession;
use super::super::engine::WpeBackend;
use super::super::glib_error::GlibErrorSlot;
use super::super::native;
use super::super::sys;
use super::{
    MAX_WPE_BUFFER_DIMENSION, WpeFrameTransport, WpeViewCreation, WpeWebView,
    render_buffer_callback, validate_render_buffer_dimensions,
};
use crate::{
    StoragePartition, WebContentSize, WebProfileId, WebViewGeneration, WebViewId, WebViewPolicy,
    WebViewWake,
};

fn make_test_view(id: u32) -> (WpeBackend, NetworkSession, WpeWebView) {
    let backend = unsafe { WpeBackend::new(ptr::null_mut()) }.expect("WPE backend");
    let session = NetworkSession::create(
        &StoragePartition::Ephemeral(WebProfileId::new(u64::from(id))),
        None,
    )
    .expect("ephemeral network session");
    let view = WpeWebView::new(WpeViewCreation {
        id: WebViewId::new(id),
        generation: WebViewGeneration::new(1),
        platform_display: backend.platform_display(),
        network_session: &session,
        related_view: None,
        size: WebContentSize::new(64, 64).expect("nonzero size"),
        policy: &WebViewPolicy::default(),
        frame_transport: WpeFrameTransport::SoftwarePixels,
        wake: WebViewWake::noop(),
    })
    .expect("WPE webview");
    (backend, session, view)
}

#[test]
fn render_buffer_sets_gerror_when_view_or_buffer_is_null() {
    if sys::require_wpe_for_test().is_none() {
        return;
    }
    let (_backend, _session, view) = make_test_view(101);

    // 1. Null view at the WPEViewClass::render_buffer vfunc boundary.
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        native::invoke_render_buffer_for_test(
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            0,
            slot.out_ptr(),
        )
    };
    assert_eq!(ok, 0, "null view must reject frame");
    assert!(
        slot.is_set(),
        "issue #1408: rejecting render_buffer with null view must populate GError"
    );
    assert!(!slot.into_message("").is_empty());

    // 2. Live view with null buffer through WPEViewClass::render_buffer -> render_buffer_callback.
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        native::invoke_render_buffer_for_test(
            view.wpe_view,
            ptr::null_mut(),
            ptr::null(),
            0,
            slot.out_ptr(),
        )
    };
    assert_eq!(ok, 0, "null buffer must reject frame");
    assert!(
        slot.is_set(),
        "issue #1408: rejecting render_buffer with null buffer must populate GError"
    );
    assert!(!slot.into_message("").is_empty());

    // 3. Direct render_buffer_callback with null user_data.
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        render_buffer_callback(
            view.wpe_view,
            ptr::null_mut(),
            ptr::null(),
            0,
            slot.out_ptr(),
            ptr::null_mut(),
        )
    };
    assert_eq!(ok, 0, "null user_data must reject frame");
    assert!(
        slot.is_set(),
        "issue #1408: rejecting render_buffer_callback with null user_data must populate GError"
    );
    assert!(!slot.into_message("").is_empty());

    // 4. Null GError** out-parameter is allowed by GLib and must not crash.
    let ok = unsafe {
        native::invoke_render_buffer_for_test(
            view.wpe_view,
            ptr::null_mut(),
            ptr::null(),
            0,
            ptr::null_mut(),
        )
    };
    assert_eq!(
        ok, 0,
        "rejection with null GError** must still return FALSE"
    );
}

#[test]
fn render_buffer_sets_gerror_when_callback_is_detached_or_borrowed() {
    if sys::require_wpe_for_test().is_none() {
        return;
    }
    let (_backend, _session, view) = make_test_view(102);

    // 1. Borrowed sink RefCell.
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        native::with_borrowed_render_buffer_sink(view.wpe_view, || {
            native::invoke_render_buffer_for_test(
                view.wpe_view,
                ptr::null_mut(),
                ptr::null(),
                0,
                slot.out_ptr(),
            )
        })
    };
    assert_eq!(ok, 0);
    assert!(
        slot.is_set(),
        "issue #1408: borrowed ViewState sink must populate GError on rejection"
    );
    assert!(!slot.into_message("").is_empty());

    // 2. Detached callback.
    assert!(unsafe { native::clear_render_buffer_callback(view.wpe_view) });
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        native::invoke_render_buffer_for_test(
            view.wpe_view,
            ptr::null_mut(),
            ptr::null(),
            0,
            slot.out_ptr(),
        )
    };
    assert_eq!(ok, 0);
    assert!(
        slot.is_set(),
        "issue #1408: detached render_buffer callback must populate GError on rejection"
    );
    assert!(!slot.into_message("").is_empty());
}

#[test]
fn render_buffer_sets_gerror_when_callback_panics_or_returns_false_silently() {
    if sys::require_wpe_for_test().is_none() {
        return;
    }
    let (_backend, _session, view) = make_test_view(103);

    unsafe fn panicking_callback(
        _view: *mut sys::WPEView,
        _buffer: *mut sys::WPEBuffer,
        _damage_rects: *const sys::WPERectangle,
        _damage_rect_count: sys::guint,
        _error: *mut *mut sys::GError,
        _user_data: sys::gpointer,
    ) -> sys::gboolean {
        panic!("simulated callback panic\0with nul");
    }

    unsafe fn silent_false_callback(
        _view: *mut sys::WPEView,
        _buffer: *mut sys::WPEBuffer,
        _damage_rects: *const sys::WPERectangle,
        _damage_rect_count: sys::guint,
        _error: *mut *mut sys::GError,
        _user_data: sys::gpointer,
    ) -> sys::gboolean {
        0
    }

    assert!(unsafe {
        native::set_render_buffer_callback(view.wpe_view, panicking_callback, ptr::null_mut())
    });
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        native::invoke_render_buffer_for_test(
            view.wpe_view,
            ptr::null_mut(),
            ptr::null(),
            0,
            slot.out_ptr(),
        )
    };
    assert_eq!(ok, 0);
    assert!(
        slot.is_set(),
        "issue #1408: panicking render_buffer callback must populate GError"
    );
    let msg = slot.into_message("");
    assert!(
        msg.contains("panicked"),
        "expected panic diagnostic in GError message, got: {msg}"
    );

    assert!(unsafe {
        native::set_render_buffer_callback(view.wpe_view, silent_false_callback, ptr::null_mut())
    });
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        native::invoke_render_buffer_for_test(
            view.wpe_view,
            ptr::null_mut(),
            ptr::null(),
            0,
            slot.out_ptr(),
        )
    };
    assert_eq!(ok, 0);
    assert!(
        slot.is_set(),
        "issue #1408: native render_buffer boundary must populate fallback GError if callback returned FALSE without one"
    );
    assert!(!slot.into_message("").is_empty());
}

#[test]
fn display_vfuncs_set_gerror_when_delegate_is_missing() {
    if sys::require_wpe_for_test().is_none() {
        return;
    }

    let mut connect_slot = GlibErrorSlot::new();
    let connected =
        unsafe { native::invoke_connect_display_for_test(ptr::null_mut(), connect_slot.out_ptr()) };
    assert_eq!(connected, 0);
    assert!(
        connect_slot.is_set(),
        "connect_display must populate GError when delegate is missing"
    );
    assert!(!connect_slot.into_message("").is_empty());

    let mut egl_slot = GlibErrorSlot::new();
    let egl = unsafe { native::invoke_egl_display_for_test(ptr::null_mut(), egl_slot.out_ptr()) };
    assert!(egl.is_null());
    assert!(
        egl_slot.is_set(),
        "egl_display must populate GError when delegate is missing"
    );
    assert!(!egl_slot.into_message("").is_empty());
}

#[test]
fn validate_render_buffer_dimensions_rejects_zero_and_oversize_frames() {
    assert!(validate_render_buffer_dimensions(1, 1).is_ok());
    assert!(
        validate_render_buffer_dimensions(MAX_WPE_BUFFER_DIMENSION, MAX_WPE_BUFFER_DIMENSION)
            .is_ok()
    );
    assert!(validate_render_buffer_dimensions(0, 64).is_err());
    assert!(validate_render_buffer_dimensions(64, 0).is_err());
    assert!(validate_render_buffer_dimensions(MAX_WPE_BUFFER_DIMENSION + 1, 64).is_err());
    assert!(validate_render_buffer_dimensions(64, MAX_WPE_BUFFER_DIMENSION + 1).is_err());
}
