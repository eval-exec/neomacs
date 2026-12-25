use std::ptr;

use super::{
    GlibErrorSlot, WpeVfuncError, run_gerror_gboolean_vfunc, run_gerror_pointer_vfunc,
    sanitize_c_message,
};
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
fn sanitize_c_message_replaces_interior_nuls() {
    let sanitized = sanitize_c_message("before\0after");
    assert_eq!(sanitized.to_str().expect("valid UTF-8"), "before?after");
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

#[test]
fn run_gerror_vfunc_preserves_existing_error_and_populates_on_err_or_panic() {
    let Some(api) = sys::require_wpe_for_test() else {
        return;
    };

    // Ok path returns TRUE and leaves slot unset.
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe { run_gerror_gboolean_vfunc("ok-test", slot.out_ptr(), |_| Ok(())) };
    assert_eq!(ok, 1);
    assert!(!slot.is_set());

    // Err path returns FALSE and populates slot.
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        run_gerror_gboolean_vfunc("err-test", slot.out_ptr(), |_| {
            Err(WpeVfuncError::InvalidDimensions {
                width: 0,
                height: 8193,
                max: 8192,
            })
        })
    };
    assert_eq!(ok, 0);
    assert!(slot.is_set());
    assert!(slot.into_message("").contains("0x8193"));

    // Existing *error written by a callee is preserved (never overwritten/leaked).
    let mut slot = GlibErrorSlot::new();
    let ok = unsafe {
        run_gerror_gboolean_vfunc("preserve-test", slot.out_ptr(), |out| {
            let quark = (api.g_quark_from_static_string)(c"neomacs-test-existing".as_ptr());
            *out.raw() = (api.g_error_new_literal)(quark, 7, c"specific callee error".as_ptr());
            Err(WpeVfuncError::CallbackReturnedFailureWithoutError {
                name: "preserve-test",
            })
        })
    };
    assert_eq!(ok, 0);
    assert_eq!(slot.into_message(""), "specific callee error");

    // Pointer vfunc panic populates slot and returns NULL; null GError** is a safe no-op.
    let mut slot = GlibErrorSlot::new();
    let raw = unsafe {
        run_gerror_pointer_vfunc::<libc::c_void>("ptr-panic", slot.out_ptr(), |_| {
            panic!("pointer panic")
        })
    };
    assert!(raw.is_null());
    assert!(slot.into_message("").contains("pointer panic"));

    let raw_null_err = unsafe {
        run_gerror_pointer_vfunc::<libc::c_void>("ptr-null-err", ptr::null_mut(), |_| {
            Err(WpeVfuncError::MissingDelegateDisplay)
        })
    };
    assert!(raw_null_err.is_null());
}
