//! GNU fit checks for `set-window-fringes` and `set-window-scroll-bars`.
//!
//! `set_window_fringes` (`window.c:8535-8560`) and `set_window_scroll_bars`
//! (`window.c:8764-8815`) share `fits_min_safe` with `set_window_margins`.
//! A width that does not fit is left unchanged. Fringe `outside-margins`
//! still changes. `persistent` is written only when nothing failed. A
//! scroll-bar axis that fits is stored even when the other axis does not.

use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerExt;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::print::print_value;
use neovm_value::value::Value;

fn lisp(
    ev: &mut Context,
    call: impl FnOnce(&mut Context) -> Result<Value, neovm_value::error::Flow>,
) -> String {
    print_value(&call(ev).expect("lisp call"))
}

#[test]
fn fits_min_safe_accepts_an_exact_remainder() {
    assert!(super::live_geometry::fits_min_safe(10, 8, 2));
    assert!(!super::live_geometry::fits_min_safe(10, 9, 2));
    assert!(!super::live_geometry::fits_min_safe(5, 8, 2));
}

#[test]
fn gui_fringe_and_scroll_bar_fit_matches_gnu_partial_updates() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buffer = ev.edit.buffers.create_buffer("*fit*");
    ev.edit.buffers.set_current(buffer);
    let frame_id = ev.frame_manager_mut().create_frame("fit", 800, 600, buffer);
    ev.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));

    let fringes =
        |ev: &mut Context| lisp(ev, |ev| super::builtin_window_fringes(ev, &[Value::NIL]));
    let scroll_bars = |ev: &mut Context| {
        lisp(ev, |ev| {
            super::builtin_window_scroll_bars(ev, &[Value::NIL])
        })
    };

    assert_eq!(fringes(&mut ev), "(8 8 nil nil)");
    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_fringes(
            ev,
            vec![Value::NIL, Value::fixnum(100_000), Value::fixnum(100_000),],
        )),
        "nil"
    );
    assert_eq!(fringes(&mut ev), "(8 8 nil nil)");

    // Width does not fit, so persistent stays nil, but outside-margins is
    // stored and the command returns t (window.c:8550-8560).
    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_fringes(
            ev,
            vec![
                Value::NIL,
                Value::fixnum(100_000),
                Value::fixnum(100_000),
                Value::T,
                Value::T,
            ],
        )),
        "t"
    );
    assert_eq!(fringes(&mut ev), "(8 8 t nil)");

    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_fringes(
            ev,
            vec![
                Value::NIL,
                Value::fixnum(20),
                Value::fixnum(24),
                Value::NIL,
                Value::T,
            ],
        )),
        "t"
    );
    assert_eq!(fringes(&mut ev), "(20 24 nil t)");

    let before_scroll = scroll_bars(&mut ev);
    // Width does not fit. Height nil is the raw sentinel -1, which GNU
    // compares with the current area (0) and therefore reports as a change
    // even though the stored fields stay put (window.c:8800-8802).
    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_scroll_bars(
            ev,
            vec![
                Value::NIL,
                Value::fixnum(100_000),
                Value::T,
                Value::NIL,
                Value::T,
                Value::T,
            ],
        )),
        "t"
    );
    assert_eq!(scroll_bars(&mut ev), before_scroll);

    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_scroll_bars(
            ev,
            vec![
                Value::NIL,
                Value::NIL,
                Value::T,
                Value::fixnum(100_000),
                Value::symbol("bottom"),
                Value::T,
            ],
        )),
        "t"
    );
    assert_eq!(scroll_bars(&mut ev), before_scroll);

    // Vertical width fails; horizontal height still applies. Persistent does
    // not, because one axis failed (window.c:8812-8815).
    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_scroll_bars(
            ev,
            vec![
                Value::NIL,
                Value::fixnum(100_000),
                Value::symbol("right"),
                Value::fixnum(12),
                Value::symbol("bottom"),
                Value::T,
            ],
        )),
        "t"
    );
    let partial = scroll_bars(&mut ev);
    assert!(
        partial.contains("12") && partial.contains("bottom") && partial.ends_with("nil)"),
        "partial scroll-bar update was {partial}"
    );
    assert!(
        !partial.contains("100000"),
        "refused vertical width was stored: {partial}"
    );

    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_scroll_bars(
            ev,
            vec![
                Value::NIL,
                Value::fixnum(20),
                Value::symbol("left"),
                Value::NIL,
                Value::T,
                Value::NIL,
            ],
        )),
        "t"
    );
    let fitted = scroll_bars(&mut ev);
    assert!(
        fitted.starts_with("(20 "),
        "fitting vertical width was not stored: {fitted}"
    );
}
