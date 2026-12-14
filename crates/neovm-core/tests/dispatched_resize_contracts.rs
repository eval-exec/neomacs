//! Compile-fail contract for GNU's resize-hook dispatch token: the
//! `DispatchedResizeRequest` carried by `HookDispatch::Dispatched` is minted
//! only by the window-size hook branch of
//! `request_live_gui_frame_resize_and_keep_pending` (GNU
//! `xg_frame_set_char_size` / `x_set_window_size`). No other module or crate
//! can construct one to wait for ConfigureNotify (`x_wait_for_event`,
//! `src/xterm.c:28432-28476`) on an unrelated request.

#[path = "thread_safety_ui/support/trybuild_lock.rs"]
mod trybuild_lock;

#[test]
fn dispatched_resize_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        cases.compile_fail("tests/dispatched_resize_ui/*.rs");
    });
}
