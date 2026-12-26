use std::ffi::CString;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::NetworkSession;
use super::super::display::DmaBufPixelImportCapability;
use super::super::engine::WpeBackend;
use super::super::glib_error::GlibErrorSlot;
use super::super::native;
use super::super::sys;
use super::{
    CapturedFrame, FrameFailureNotice, MAX_WPE_BUFFER_DIMENSION, WpeFrameTransport,
    WpeViewCreation, WpeWebView, render_buffer_callback, validate_render_buffer_dimensions,
};
use crate::{
    StoragePartition, WebContentSize, WebProfileId, WebViewEvent, WebViewGeneration, WebViewId,
    WebViewPolicy, WebViewWake,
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

    // 1. Borrowed sink RefCell (must fail with ReentrantViewStateBorrow).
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
    let borrowed_msg = slot.into_message("");
    assert!(
        borrowed_msg.contains("already borrowed"),
        "expected ReentrantViewStateBorrow diagnostic, got: {borrowed_msg:?}"
    );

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

unsafe fn make_test_dmabuf(
    display: *mut sys::WPEDisplay,
    width: i32,
    height: i32,
) -> *mut sys::WPEBuffer {
    let api = sys::loaded_api();
    let fd = libc::memfd_create(c"neomacs-test-dmabuf".as_ptr(), libc::MFD_CLOEXEC);
    assert!(fd >= 0, "memfd_create failed");
    let mut fds = [fd];
    let mut offsets = [0u32];
    let mut strides = [(width.max(1) as u32) * 4];
    const DRM_FORMAT_ARGB8888: u32 = 0x34325241;
    let dmabuf = (api.wpe_buffer_dma_buf_new)(
        display,
        width,
        height,
        DRM_FORMAT_ARGB8888,
        1,
        fds.as_mut_ptr(),
        offsets.as_mut_ptr(),
        strides.as_mut_ptr(),
        0,
    );
    assert!(!dmabuf.is_null(), "wpe_buffer_dma_buf_new returned null");
    dmabuf.cast()
}

unsafe fn make_test_shm_buffer(
    display: *mut sys::WPEDisplay,
    width: i32,
    height: i32,
    pixels: &[u8],
) -> *mut sys::WPEBuffer {
    let api = sys::loaded_api();
    let bytes = (api.g_bytes_new)(pixels.as_ptr().cast(), pixels.len());
    assert!(!bytes.is_null(), "g_bytes_new returned null");
    const WPE_PIXEL_FORMAT_ARGB8888: u32 = 0;
    let stride = (width.max(1) as u32) * 4;
    let shm = (api.wpe_buffer_shm_new)(
        display,
        width,
        height,
        WPE_PIXEL_FORMAT_ARGB8888,
        bytes,
        stride,
    );
    (api.g_bytes_unref)(bytes);
    assert!(!shm.is_null(), "wpe_buffer_shm_new returned null");
    shm.cast()
}

unsafe extern "C" fn count_buffer_signal(
    _view: *mut sys::WPEView,
    _buffer: *mut sys::WPEBuffer,
    user_data: *mut libc::c_void,
) {
    if let Some(counter) = (user_data as *const AtomicUsize).as_ref() {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn frame_failure_notice_deduplicates_identical_reasons_and_resets_on_success() {
    let mut notice = FrameFailureNotice::default();
    assert_eq!(
        notice.record_failure("missing GBM".into()),
        Some("missing GBM".into())
    );
    assert_eq!(notice.record_failure("missing GBM".into()), None);
    assert_eq!(
        notice.record_failure("invalid size".into()),
        Some("invalid size".into())
    );
    assert_eq!(notice.record_failure("invalid size".into()), None);
    notice.record_success();
    assert_eq!(
        notice.record_failure("invalid size".into()),
        Some("invalid size".into())
    );
}

#[test]
fn unimportable_dmabuf_without_gbm_does_not_sigsegv_on_dispose() {
    if sys::require_wpe_for_test().is_none() {
        return;
    }
    let (backend, _session, view) = make_test_view(104);
    let api = sys::loaded_api();

    // Force the view's DMA-BUF pixel-import capability to Unavailable so this
    // regression runs deterministically regardless of whether host GBM works
    // in the test environment (and also passes when GBM_BACKENDS_PATH is broken).
    unsafe {
        *view.callbacks.as_ref().dmabuf_pixel_import.borrow_mut() =
            DmaBufPixelImportCapability::Unavailable {
                reason:
                    "Can't get EGL display: failed to create GBM device for /dev/dri/renderD129"
                        .to_owned(),
            };
    }

    let rendered_count = AtomicUsize::new(0);
    let released_count = AtomicUsize::new(0);
    let rendered_sig = CString::new("buffer-rendered").unwrap();
    let released_sig = CString::new("buffer-released").unwrap();
    let rendered_handler = unsafe {
        (api.g_signal_connect_data)(
            view.wpe_view.cast(),
            rendered_sig.as_ptr(),
            Some(std::mem::transmute::<
                unsafe extern "C" fn(*mut sys::WPEView, *mut sys::WPEBuffer, *mut libc::c_void),
                unsafe extern "C" fn(),
            >(count_buffer_signal)),
            (&raw const rendered_count).cast_mut().cast(),
            None,
            0,
        )
    };
    let released_handler = unsafe {
        (api.g_signal_connect_data)(
            view.wpe_view.cast(),
            released_sig.as_ptr(),
            Some(std::mem::transmute::<
                unsafe extern "C" fn(*mut sys::WPEView, *mut sys::WPEBuffer, *mut libc::c_void),
                unsafe extern "C" fn(),
            >(count_buffer_signal)),
            (&raw const released_count).cast_mut().cast(),
            None,
            0,
        )
    };

    let dmabuf_1 = unsafe { make_test_dmabuf(backend.platform_display().raw(), 64, 64) };
    let dmabuf_2 = unsafe { make_test_dmabuf(backend.platform_display().raw(), 64, 64) };

    for dmabuf in [dmabuf_1, dmabuf_2] {
        let mut slot = GlibErrorSlot::new();
        let ok = unsafe {
            native::invoke_render_buffer_for_test(
                view.wpe_view,
                dmabuf,
                ptr::null(),
                0,
                slot.out_ptr(),
            )
        };
        assert_eq!(
            ok, 1,
            "issue #1414: unimportable valid buffer must be accepted and dropped gracefully"
        );
        assert!(
            !slot.is_set(),
            "gracefully dropped frame must not set GError"
        );
    }

    // Acknowledgements are deferred out of render_buffer into reactor service.
    assert_eq!(rendered_count.load(Ordering::Relaxed), 0);
    assert_eq!(released_count.load(Ordering::Relaxed), 0);

    view.retire_dropped_frames();

    assert_eq!(rendered_count.load(Ordering::Relaxed), 2);
    assert_eq!(released_count.load(Ordering::Relaxed), 2);

    // Dispose both buffers after acknowledgement, matching
    // AcceleratedBackingStore::didDestroyBuffer. Because wpe_buffer_import_to_pixels
    // was never invoked on the DMA-BUF buffers, WPE 2.52's priv->device stays
    // disengaged and wpeBufferDMABufDispose never calls gbm_device_destroy(NULL).
    unsafe {
        (api.g_object_unref)(dmabuf_1.cast());
        (api.g_object_unref)(dmabuf_2.cast());
        (api.g_signal_handler_disconnect)(view.wpe_view.cast(), rendered_handler);
        (api.g_signal_handler_disconnect)(view.wpe_view.cast(), released_handler);
    }

    assert!(
        view.take_latest_frame().is_none(),
        "dropped frames must draw nothing"
    );
    let events = view.take_events();
    assert_eq!(
        events.len(),
        1,
        "repeated identical drop reasons must emit exactly one WebViewEvent::FrameDropped, got: {events:?}"
    );
    assert!(
        matches!(&events[0], WebViewEvent::FrameDropped { error, .. } if error.contains("failed to create GBM device")),
        "expected GBM diagnostic in WebViewEvent::FrameDropped, got: {events:?}"
    );
}

#[test]
fn shm_buffer_succeeds_without_gbm_and_oversize_buffer_drops_gracefully() {
    if sys::require_wpe_for_test().is_none() {
        return;
    }
    let (backend, _session, view) = make_test_view(105);
    let api = sys::loaded_api();

    unsafe {
        *view.callbacks.as_ref().dmabuf_pixel_import.borrow_mut() =
            DmaBufPixelImportCapability::Unavailable {
                reason: "no GBM device".to_owned(),
            };
    }

    // 1. Drop an unimportable DMA-BUF first to latch failure_notice.
    let dmabuf = unsafe { make_test_dmabuf(backend.platform_display().raw(), 4, 4) };
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        native::invoke_render_buffer_for_test(view.wpe_view, dmabuf, ptr::null(), 0, slot.out_ptr())
    };
    assert_eq!(ok, 1);
    assert!(!slot.is_set());
    view.retire_dropped_frames();
    unsafe { (api.g_object_unref)(dmabuf.cast()) };
    assert_eq!(view.take_events().len(), 1);

    // 2. A real WPEBufferSHM does not touch GBM and must still import cleanly,
    //    resetting failure_notice back to Healthy.
    let pixels = [0x10u8, 0x20, 0x30, 0x00].repeat(4 * 4);
    let shm = unsafe { make_test_shm_buffer(backend.platform_display().raw(), 4, 4, &pixels) };
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        native::invoke_render_buffer_for_test(view.wpe_view, shm, ptr::null(), 0, slot.out_ptr())
    };
    assert_eq!(ok, 1);
    assert!(!slot.is_set());
    let captured = view
        .take_latest_frame()
        .expect("WPEBufferSHM must still capture pixels when GBM is unavailable");
    match captured {
        CapturedFrame::Pixels(frame) => {
            assert_eq!((frame.width, frame.height), (4, 4));
            assert_eq!(&frame.pixels[..4], &[0x10, 0x20, 0x30, 0xff]);
        }
        CapturedFrame::DmaBuf(_) => panic!("expected software pixels frame"),
    }
    unsafe { (api.g_object_unref)(shm.cast()) };

    // 3. An oversize WPEBufferSHM is dropped gracefully and emits a fresh Failed
    //    event because the valid SHM frame above reset failure_notice.
    let oversize_pixels = [0u8; 4];
    let oversize_shm = unsafe {
        make_test_shm_buffer(
            backend.platform_display().raw(),
            (MAX_WPE_BUFFER_DIMENSION + 1) as i32,
            1,
            &oversize_pixels,
        )
    };
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        native::invoke_render_buffer_for_test(
            view.wpe_view,
            oversize_shm,
            ptr::null(),
            0,
            slot.out_ptr(),
        )
    };
    assert_eq!(ok, 1);
    assert!(!slot.is_set());
    view.retire_dropped_frames();
    unsafe { (api.g_object_unref)(oversize_shm.cast()) };
    assert!(view.take_latest_frame().is_none());
    let events = view.take_events();
    assert_eq!(events.len(), 1);
    assert!(
        matches!(&events[0], WebViewEvent::FrameDropped { error, .. } if error.contains("8193x1")),
        "expected dimension diagnostic, got: {events:?}"
    );
}
