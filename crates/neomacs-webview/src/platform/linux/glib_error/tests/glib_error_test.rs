use super::GlibErrorSlot;
use crate::platform::linux::sys;

#[test]
fn empty_error_slot_uses_the_callers_fallback() {
    let slot = GlibErrorSlot::new();

    assert_eq!(
        slot.into_message("native call failed"),
        "native call failed"
    );
}

#[test]
fn error_slot_owns_and_formats_the_error_returned_by_glib() {
    let Some(api) = sys::require_wpe_for_test() else {
        return;
    };
    let mut slot = GlibErrorSlot::new();
    unsafe {
        let quark = (api.g_quark_from_static_string)(c"neomacs-test-error".as_ptr());
        *slot.out_ptr() = (api.g_error_new_literal)(quark, 1, c"native failure".as_ptr());
    }

    assert_eq!(slot.into_message("fallback"), "native failure");
}
