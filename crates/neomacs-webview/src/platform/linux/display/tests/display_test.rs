use super::*;
use crate::platform::linux::sys;

#[test]
fn test_platform_display_types() {
    // Just verify types compile
    let _: *mut sys::WPEDisplay = std::ptr::null_mut();
    let _: *mut sys::WPEView = std::ptr::null_mut();
    let _: *mut sys::WPEBuffer = std::ptr::null_mut();
}

#[test]
fn display_adapter_constructs_the_frame_acknowledging_view_type() {
    let Some(api) = sys::require_wpe_for_test() else {
        return;
    };
    unsafe {
        let delegate = (api.wpe_display_headless_new)();
        assert!(!delegate.is_null());
        let display = super::native::new_display(delegate);
        (api.g_object_unref)(delegate.cast());
        assert!(!display.is_null());

        let view = (api.wpe_view_new)(display);
        assert!(!view.is_null());
        assert!(super::native::is_custom_view(view));
        assert_eq!((api.wpe_view_get_display)(view), display);

        let toplevel = (api.wpe_view_get_toplevel)(view);
        assert!(!toplevel.is_null());
        assert_eq!((api.wpe_toplevel_get_display)(toplevel), display);

        (api.g_object_unref)(view.cast());
        (api.g_object_unref)(display.cast());
    }
}

#[test]
fn linux_wpe_raw_pointer_boundaries_are_sound() {
    let view_src = include_str!("../../view.rs");
    let creation_block = view_src
        .split("pub(crate) struct WpeViewCreation")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("WpeViewCreation struct definition");
    assert!(
        creation_block.contains("network_session: &'a super::NetworkSession"),
        "WpeViewCreation must borrow &NetworkSession rather than accepting a raw pointer (B5)"
    );
    assert!(
        creation_block.contains("related_view: Option<&'a WpeWebView>"),
        "WpeViewCreation must borrow Option<&WpeWebView> rather than accepting a raw pointer (B5)"
    );
    assert!(
        !creation_block.contains("NonNull<"),
        "WpeViewCreation must not accept raw NonNull pointers (including sys::WebKitNetworkSession / sys::WebKitWebView) (B5)"
    );

    let display_src = include_str!("../../display.rs");
    assert!(
        display_src.contains("pub unsafe fn buffer_dmabuf_info("),
        "buffer_dmabuf_info dereferences a raw *mut WPEBuffer and must be `pub unsafe fn` (B5)"
    );
    // SAFETY: null is explicitly accepted and returns `None`.
    assert!(unsafe { buffer_dmabuf_info(std::ptr::null_mut()) }.is_none());

    let Some(api) = sys::require_wpe_for_test() else {
        return;
    };
    // SAFETY: `non_dmabuf` is a live GObject (`GTypeInstance`) for the duration
    // of the call; `buffer_dmabuf_info` checks `g_type_check_instance_is_a`
    // against `WPEBufferDMABuf` and returns `None` without calling DMA-BUF
    // getters.
    unsafe {
        let non_dmabuf = (api.wpe_display_headless_new)();
        assert!(!non_dmabuf.is_null());
        assert!(buffer_dmabuf_info(non_dmabuf.cast()).is_none());
        (api.g_object_unref)(non_dmabuf.cast());
    }
}
