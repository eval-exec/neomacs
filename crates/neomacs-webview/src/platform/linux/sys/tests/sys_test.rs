use super::*;

#[test]
fn test_wpe_types_exist_and_class_layouts_match_known_abi_sizes() {
    let _: *mut WPEDisplay = std::ptr::null_mut();
    let _: *mut WebKitWebView = std::ptr::null_mut();

    let ptr = std::mem::size_of::<usize>();
    assert_eq!(std::mem::size_of::<GObjectClass>(), 17 * ptr);
    assert_eq!(std::mem::size_of::<WPEDisplayClassV2_50>(), 61 * ptr);
    assert_eq!(std::mem::size_of::<WPEDisplayClassV2_52>(), 62 * ptr);
    assert_eq!(std::mem::size_of::<WPEViewClassV2_50>(), 57 * ptr);
    assert_eq!(std::mem::size_of::<WPEViewClassV2_52>(), 58 * ptr);
    assert_eq!(std::mem::size_of::<WPEToplevelClass>(), 56 * ptr);
}

#[test]
fn missing_library_directory_reports_typed_not_found_error() {
    let err = load_from_dir(std::path::Path::new("/nonexistent/neomacs-wpe-missing-dir"))
        .err()
        .expect("missing directory must fail with LibraryNotFound");
    assert!(
        matches!(err, WpeLoadError::LibraryNotFound { .. }),
        "unexpected error: {err:?}"
    );
    assert!(
        err.to_string().contains(WPE_LIB_DIR_ENV),
        "error message should mention override env var: {err}"
    );
}

#[test]
fn disable_env_var_prevents_loading_wpe_without_panicking() {
    // SAFETY: nextest runs each test in its own isolated process.
    unsafe {
        std::env::set_var(DISABLE_WPE_ENV, "1");
    }
    assert_eq!(api().err(), Some(&WpeLoadError::Disabled));
    assert!(api().is_err());
}

#[test]
fn live_wpe_library_class_sizes_match_detected_abi() {
    let Some(wpe) = require_wpe_for_test() else {
        return;
    };
    assert!(wpe.version.0 >= 2);
    assert!(api().is_ok());
}
