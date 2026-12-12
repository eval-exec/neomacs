//! GNU fit checks for `set-window-fringes` and `set-window-scroll-bars`.
//!
//! `set_window_fringes` (`window.c:8535-8560`) and `set_window_scroll_bars`
//! (`window.c:8764-8815`) share `fits_min_safe` with `set_window_margins`.
//! A width that does not fit is left unchanged. Fringe `outside-margins`
//! still changes. `persistent` is written only when nothing failed. A
//! scroll-bar axis that fits is stored even when the other axis does not.

use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerExt;
use crate::window::DisplayFrameTestExt;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::print::print_value;
use neovm_value::value::Value;

fn lisp(
    ev: &mut Context,
    call: impl FnOnce(&mut Context) -> Result<Value, neovm_value::error::Flow>,
) -> String {
    print_value(&call(ev).expect("lisp call")).into_lisp_text()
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

    // A negative fringe is `extract_dimension` (`window.c:8434`) and stores
    // nothing. The error data names 0..INT_MAX.
    let fringe_error = super::builtin_set_window_fringes(
        &mut ev,
        vec![Value::NIL, Value::fixnum(-1), Value::fixnum(4)],
    )
    .expect_err("negative fringe width");
    assert_eq!(signal_name(fringe_error), "args-out-of-range");
    assert_eq!(fringes(&mut ev), "(20 24 nil t)");

    // Width 0 forces a bogus vertical type to nil and still returns t
    // (`window.c:8755-8756`).
    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_scroll_bars(
            ev,
            vec![
                Value::NIL,
                Value::fixnum(0),
                Value::symbol("bogus"),
                Value::NIL,
                Value::T,
            ],
        )),
        "t"
    );
    let zero_width = scroll_bars(&mut ev);
    assert_eq!(
        tuple_field(&zero_width, 0),
        "0",
        "zero width was not stored: {zero_width}"
    );
    assert_eq!(
        tuple_field(&zero_width, 2),
        "nil",
        "bogus vertical type was not forced to nil: {zero_width}"
    );

    // A bogus horizontal type is checked after the vertical axis is stored
    // (`window.c:8764-8789`).
    let before_horizontal = scroll_bars(&mut ev);
    let horizontal_error = super::builtin_set_window_scroll_bars(
        &mut ev,
        vec![
            Value::NIL,
            Value::fixnum(16),
            Value::symbol("right"),
            Value::NIL,
            Value::symbol("nope"),
        ],
    )
    .expect_err("bogus horizontal type");
    assert_eq!(signal_name(horizontal_error), "error");
    let after_horizontal = scroll_bars(&mut ev);
    assert_eq!(
        tuple_field(&after_horizontal, 0),
        "16",
        "{after_horizontal}"
    );
    assert_eq!(
        tuple_field(&after_horizontal, 2),
        "right",
        "{after_horizontal}"
    );
    assert_eq!(
        tuple_field(&before_horizontal, 3),
        tuple_field(&after_horizontal, 3),
        "height changed on a horizontal type error: {after_horizontal}"
    );
    assert_eq!(
        tuple_field(&before_horizontal, 5),
        tuple_field(&after_horizontal, 5),
        "horizontal type changed on its own type error: {after_horizontal}"
    );

    // A negative height signals after the vertical store (`window.c:8781`).
    let negative_height = super::builtin_set_window_scroll_bars(
        &mut ev,
        vec![
            Value::NIL,
            Value::fixnum(12),
            Value::symbol("left"),
            Value::fixnum(-3),
            Value::symbol("bottom"),
        ],
    )
    .expect_err("negative scroll-bar height");
    assert_eq!(signal_name(negative_height), "args-out-of-range");
    let after_negative_height = scroll_bars(&mut ev);
    assert_eq!(
        tuple_field(&after_negative_height, 0),
        "12",
        "{after_negative_height}"
    );
    assert_eq!(
        tuple_field(&after_negative_height, 2),
        "left",
        "{after_negative_height}"
    );
    assert_eq!(
        tuple_field(&after_horizontal, 5),
        tuple_field(&after_negative_height, 5),
        "horizontal type changed on a negative height: {after_negative_height}"
    );

    // A negative width signals before either axis is stored (`window.c:8751`).
    let kept = scroll_bars(&mut ev);
    let negative_width = super::builtin_set_window_scroll_bars(
        &mut ev,
        vec![
            Value::NIL,
            Value::fixnum(-4),
            Value::symbol("left"),
            Value::fixnum(4),
            Value::symbol("bottom"),
        ],
    )
    .expect_err("negative scroll-bar width");
    assert_eq!(signal_name(negative_width), "args-out-of-range");
    assert_eq!(scroll_bars(&mut ev), kept);
}

#[test]
fn scroll_bar_height_fit_uses_live_chrome_not_the_snapshot_sum() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buffer_id = ev.edit.buffers.create_buffer("*chrome-fit*");
    ev.edit.buffers.set_current(buffer_id);
    let frame_id = ev
        .frame_manager_mut()
        .create_frame("chrome-fit", 800, 600, buffer_id);
    let (window_id, pixel_height, line) = {
        let frame = ev.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        let window_id = frame.selected_window;
        let pixel_height = frame
            .find_window(window_id)
            .expect("selected window")
            .bounds()
            .height
            .max(0.0) as i64;
        let line = frame.char_height.max(1.0).round() as i64;
        // Stale publication: mode line 17px, header absent. `regions_materialized`
        // stays false, so the measured heights are the ones a snapshot sum would use.
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            mode_line_height: 17,
            header_line_height: 0,
            tab_line_height: 0,
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
        (window_id, pixel_height, line.max(1))
    };
    let scroll_bars = |ev: &mut Context| {
        lisp(ev, |ev| {
            super::builtin_window_scroll_bars(ev, &[Value::NIL])
        })
    };

    // Mode line off. Live chrome is 0, so an exact one-line remainder fits.
    // A snapshot sum of 17px refuses that same height.
    ev.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .set_buffer_local("mode-line-format", Value::NIL);
    let exact = pixel_height - line;
    assert!(
        exact > 0,
        "window {pixel_height}px cannot reserve one {line}px line"
    );
    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_scroll_bars(
            ev,
            vec![
                Value::NIL,
                Value::NIL,
                Value::T,
                Value::fixnum(exact),
                Value::symbol("bottom"),
            ],
        )),
        "t",
        "ml-off exact height {exact} was refused"
    );
    let stored = scroll_bars(&mut ev);
    assert!(
        stored.contains(&format!(" {exact} ")),
        "ml-off exact height was not stored: {stored}"
    );

    // Header on, snapshot header still 0. Live chrome is the measured mode
    // line plus one estimated header line, so one pixel past that remainder
    // does not fit. A snapshot sum of only the mode line would accept it.
    ev.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .set_buffer_local("mode-line-format", Value::T);
    ev.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .set_buffer_local("header-line-format", Value::string("HEADER"));
    let estimate = {
        let frame = ev.frame_manager().get(frame_id).expect("frame");
        frame.char_height.max(1.0) as i64
    };
    let over = pixel_height - (17 + estimate) - line + 1;
    assert!(
        over > 0,
        "window {pixel_height}px line {line} estimate {estimate} produced no over-height"
    );
    let mode_height = lisp(&mut ev, |ev| {
        super::builtin_window_mode_line_height(ev, vec![])
    });
    let header_height = lisp(&mut ev, |ev| {
        super::builtin_window_header_line_height(ev, &[])
    });
    assert_eq!(
        mode_height, "17",
        "live mode line ignored the 17px measurement"
    );
    assert_eq!(
        header_height,
        estimate.to_string(),
        "live header line did not estimate one canonical line"
    );
    // A nil width is the sentinel -1, which GNU compares with the effective
    // area, so the command can return t while leaving the height unchanged.
    // The stored height is the contract: one pixel past the live chrome does
    // not replace the exact height stored while the mode line was off.
    let _ = lisp(&mut ev, |ev| {
        super::builtin_set_window_scroll_bars(
            ev,
            vec![
                Value::NIL,
                Value::NIL,
                Value::T,
                Value::fixnum(over),
                Value::symbol("bottom"),
            ],
        )
    });
    let refused = scroll_bars(&mut ev);
    let expected_height = exact.to_string();
    assert_eq!(
        tuple_field(&refused, 3),
        expected_height.as_str(),
        "hl-on over height {over} was stored ({refused}); mode {mode_height} header {header_height} estimate {estimate} line {line} px {pixel_height}"
    );
    let _ = window_id;
}

#[test]
fn minibuffer_scroll_bar_forces_a_non_bottom_type_to_nil() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buffer_id = ev.edit.buffers.create_buffer("*mini-bar*");
    ev.edit.buffers.set_current(buffer_id);
    let frame_id = ev
        .frame_manager_mut()
        .create_frame("mini-bar", 800, 600, buffer_id);
    let mini = {
        let frame = ev.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.minibuffer_window.expect("minibuffer")
    };
    let mini_value = Value::make_window(mini.0);
    assert_eq!(
        lisp(&mut ev, |ev| super::builtin_set_window_scroll_bars(
            ev,
            vec![
                mini_value,
                Value::NIL,
                Value::T,
                Value::NIL,
                Value::symbol("bogus"),
            ],
        )),
        "t"
    );
    let bars = lisp(&mut ev, |ev| {
        super::builtin_window_scroll_bars(ev, &[mini_value])
    });
    assert_eq!(
        tuple_field(&bars, 5),
        "nil",
        "minibuffer kept a non-bottom horizontal type: {bars}"
    );
}

fn signal_name(error: neovm_value::error::Flow) -> String {
    let neovm_value::error::FlowKind::Signal(signal) = error.into_kind() else {
        panic!("expected a Lisp signal");
    };
    signal.symbol_name().to_string()
}

fn tuple_field(tuple: &str, index: usize) -> &str {
    tuple
        .trim_matches(|ch: char| ch == '(' || ch == ')')
        .split_whitespace()
        .nth(index)
        .unwrap_or("")
}
