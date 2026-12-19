use super::*;
use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{FlowKind, FlowResultExt as _};

fn x11_frame(eval: &mut Context) -> FrameId {
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("x")));
    // The X build's boot defines this (`src/ftcrfont.c:769`); a macOS or
    // Windows build compiles no ftcr driver and leaves it unset.
    eval.eval_str("(put 'ftcr 'font-driver-superseded-by 'ftcrhb)")
        .expect("seed the X build's supersession");
    let plan = FontBackendPlan::prepare(eval, FontDriverPort::X11, Value::NIL)
        .expect("default font-backend");
    plan.commit(eval.frame_manager_mut().get_mut(frame_id).expect("frame"));
    frame_id
}

fn font_backend(eval: &mut Context) -> String {
    neovm_eval::emacs_core::print::print_value(
        &eval
            .eval_str("(frame-parameter nil 'font-backend)")
            .expect("font-backend"),
    )
}

/// The attested GNU 31.1 X11 (Cairo) sequence: each value is what
/// `(frame-parameter nil 'font-backend)` reads after the assignment.
#[test]
fn font_backend_follows_gnus_attested_x11_sequence() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let _ = x11_frame(&mut eval);
    assert_eq!(font_backend(&mut eval), "(ftcrhb x)");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(
            &eval
                .eval_str("(assq 'font-backend (frame-parameters))")
                .unwrap()
        ),
        "(font-backend ftcrhb x)"
    );
    for (value, expected) in [
        ("'(x)", "(x)"),
        ("\"ftcr, x\"", "(ftcr x)"),
        ("'(no-such-driver)", "(x ftcrhb)"),
        ("nil", "(x ftcrhb)"),
    ] {
        eval.eval_str(&format!(
            "(modify-frame-parameters nil (list (cons 'font-backend {value})))"
        ))
        .unwrap_or_else(|error| panic!("{value}: {error:?}"));
        assert_eq!(font_backend(&mut eval), expected, "after {value}");
    }
}

/// `gui_set_font_backend` checks a non-list, non-nil value as a string.
#[test]
fn a_non_string_font_backend_is_a_wrong_type_argument() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = x11_frame(&mut eval);
    match set_frame_font_backend(&mut eval, frame_id, Value::fixnum(42)).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(42)]);
        }
        other => panic!("expected stringp, got {other:?}"),
    }
}

/// A terminal frame has no font drivers; its handler only stores the value.
#[test]
fn a_terminal_frame_stores_font_backend_verbatim() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let _ = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.eval_str("(modify-frame-parameters nil '((font-backend . \"ftcr, x\")))")
        .unwrap();
    assert_eq!(font_backend(&mut eval), "\"ftcr, x\"");
}

/// GNU splits the string's bytes on `c_isspace`, which includes \v and \f,
/// and on commas, dropping empty names; the names are interned symbols.
#[test]
fn a_font_backend_string_splits_on_c_isspace_and_commas() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let _ = x11_frame(&mut eval);
    eval.eval_str(
        "(modify-frame-parameters nil (list (cons 'font-backend \"\\v x,,\\f\\tftcr ,\")))",
    )
    .unwrap();
    assert_eq!(font_backend(&mut eval), "(x ftcr)");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(
            &eval
                .eval_str("(eq (car (frame-parameter nil 'font-backend)) 'x)")
                .unwrap()
        ),
        "t"
    );
}

/// GNU matches driver symbols with `EQ`: an uninterned `x` names no driver,
/// so the request falls back to every default driver.
#[test]
fn an_uninterned_driver_name_is_no_driver() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let _ = x11_frame(&mut eval);
    eval.eval_str(
        "(modify-frame-parameters nil (list (cons 'font-backend (list (make-symbol \"x\")))))",
    )
    .unwrap();
    assert_eq!(font_backend(&mut eval), "(ftcrhb x)");
    // Nor does an uninterned supersession name supersede anything.
    eval.eval_str("(put 'ftcr 'font-driver-superseded-by (make-symbol \"ftcrhb\"))")
        .unwrap();
    eval.eval_str("(modify-frame-parameters nil '((font-backend x)))")
        .unwrap();
    eval.eval_str("(modify-frame-parameters nil '((font-backend)))")
        .unwrap();
    // Every driver is a default now, in the list's current order.
    assert_eq!(font_backend(&mut eval), "(x ftcrhb ftcr)");
}

/// `Fmemq` over a dotted list signals `listp` at the first driver it does
/// not find; the parameter keeps its old value, and the drivers found before
/// the error stay on.
#[test]
fn a_dotted_font_backend_list_signals_listp() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = x11_frame(&mut eval);
    let value = eval.eval_str("'(ftcrhb . t)").unwrap();
    match set_frame_font_backend(&mut eval, frame_id, value).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("listp"), value]);
        }
        other => panic!("expected listp, got {other:?}"),
    }
    assert_eq!(font_backend(&mut eval), "(ftcrhb x)");
    // The list is ftcrhb, x, ftcr: ftcrhb is found, then the walk signals at
    // x, which keeps the state it had.
    {
        use neovm_value::font_driver::FontDriverKind::{FtCrHb, X};
        assert_eq!(
            eval.frame_manager()
                .get(frame_id)
                .unwrap()
                .font_drivers
                .active(),
            [FtCrHb, X]
        );
    }
}

#[test]
fn a_circular_font_backend_list_signals_circular_list() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = x11_frame(&mut eval);
    let value = eval
        .eval_str("(let ((l (list 'x 'ftcr))) (setcdr (cdr l) l) l)")
        .unwrap();
    match set_frame_font_backend(&mut eval, frame_id, value).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "circular-list"),
        other => panic!("expected circular-list, got {other:?}"),
    }
    assert_eq!(font_backend(&mut eval), "(ftcrhb x)");
}

/// A frame's creation parameter is resolved before the frame exists, so an
/// invalid one signals without leaving any frame behind.
#[test]
fn an_invalid_creation_font_backend_signals_before_any_frame_exists() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    match FontBackendPlan::prepare(&mut eval, FontDriverPort::X11, Value::fixnum(42)).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(42)])
        }
        other => panic!("expected stringp, got {other:?}"),
    }
}
