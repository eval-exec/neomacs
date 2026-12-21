use super::*;
use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{FlowKind, FlowResultExt as _};
use neovm_value::intern::intern;

/// `x-create-frame` reads the `minibuffer` parameter as GNU's
/// `src/xfns.c:4980-4992` does: nil and `none` ask for the default minibuffer
/// frame, `only` for a minibuffer-only frame, a window for that window, and
/// anything else (including no parameter) for an own minibuffer.
#[test]
fn the_minibuffer_parameter_parses_like_x_create_frame() {
    crate::test_utils::init_test_tracing();
    let _eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(MinibufferRequest::parse(None), MinibufferRequest::Own);
    assert_eq!(
        MinibufferRequest::parse(Some(Value::NIL)),
        MinibufferRequest::Default
    );
    assert_eq!(
        MinibufferRequest::parse(Some(Value::symbol("none"))),
        MinibufferRequest::Default
    );
    assert_eq!(
        MinibufferRequest::parse(Some(Value::symbol("only"))),
        MinibufferRequest::Only
    );
    assert_eq!(
        MinibufferRequest::parse(Some(Value::T)),
        MinibufferRequest::Own
    );
    assert_eq!(
        MinibufferRequest::parse(Some(Value::fixnum(42))),
        MinibufferRequest::Own
    );
    let window = Value::make_window(7);
    assert_eq!(
        MinibufferRequest::parse(Some(window)),
        MinibufferRequest::Window(window)
    );
}

/// GNU stores `t', `only' or the window as the new frame's `minibuffer`
/// parameter, never the request (`src/frame.c:1239`, `:1348`, `:1386`).
#[test]
fn a_new_frame_stores_gnus_minibuffer_parameter() {
    crate::test_utils::init_test_tracing();
    let _eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(FrameMinibuffer::Own.parameter_value(), Value::T);
    assert_eq!(
        FrameMinibuffer::Only.parameter_value(),
        Value::symbol("only")
    );
    assert_eq!(
        FrameMinibuffer::Surrogate(WindowId(9)).parameter_value(),
        Value::make_window(9)
    );
}

/// GNU `make_frame_without_minibuffer` (`src/frame.c:1350-1358`) leaves the
/// chosen minibuffer window alone only when it already shows a member of
/// `Vminibuffer_list`. Membership is identity: a renamed pool buffer stays,
/// and a buffer merely named like one is replaced by ` *Minibuf-0*`.
#[test]
fn a_minibuffer_window_keeps_only_a_pooled_minibuffer() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("gui", 800, 600, scratch);
    let terminal = eval.frame_manager().get(frame).unwrap().terminal_id();
    let mini = eval
        .frame_manager()
        .get(frame)
        .and_then(|frame| frame.minibuffer_window)
        .expect("minibuffer window");
    let show = |eval: &mut Context, buffer| {
        let display = FreshWindowDisplay::of_buffer(eval.edit.buffers.get(buffer).unwrap());
        eval.frame_manager_mut()
            .get_mut(frame)
            .and_then(|frame| frame.find_window_mut(mini))
            .expect("minibuffer leaf")
            .show_fresh(display);
    };
    let shown = |eval: &Context| {
        eval.frame_manager()
            .get(frame)
            .and_then(|frame| frame.find_window(mini))
            .and_then(|leaf| leaf.buffer_id())
    };
    let resolve = |eval: &mut Context| {
        outcome(resolve_gui_frame_minibuffer(
            eval,
            Some(Value::make_window(mini.0)),
            Value::NIL,
            terminal,
        ))
    };

    let lookalike = eval.edit.buffers.create_buffer(" *Minibuf-5*");
    show(&mut eval, lookalike);
    assert_eq!(resolve(&mut eval), Ok(FrameMinibuffer::Surrogate(mini)));
    let inactive = eval.edit.buffers.inactive_minibuffer().buffer();
    assert_ne!(inactive, lookalike);
    assert_eq!(shown(&eval), Some(inactive), "the lookalike is replaced");

    let renamed = eval
        .edit
        .buffers
        .acquire_minibuffer(neovm_edit::buffer::MinibufferDepth::new(1))
        .minibuffer()
        .buffer();
    eval.edit
        .buffers
        .rename_buffer(renamed, Value::string("renamed-minibuffer"))
        .expect("rename");
    show(&mut eval, renamed);
    assert_eq!(resolve(&mut eval), Ok(FrameMinibuffer::Surrogate(mini)));
    assert_eq!(shown(&eval), Some(renamed), "a pooled minibuffer stays");
}

/// RESULT with a signalled error reduced to its message.  Any other non-local
/// exit, or an error without a message string, fails the test.
fn outcome<T>(result: Result<T, Flow>) -> Result<T, String> {
    match result.kinded() {
        Ok(value) => Ok(value),
        Err(FlowKind::Signal(sig)) => Err(sig
            .data
            .first()
            .and_then(|message| message.as_lisp_string())
            .and_then(|string| string.as_utf8_str().map(str::to_owned))
            .unwrap_or_else(|| panic!("signal without a message: {sig:?}"))),
        Err(other) => panic!("unexpected flow {other:?}"),
    }
}

/// GNU `store_frame_param`'s `minibuffer` branch (`src/frame.c:3876-3920`).
#[test]
fn modify_frame_parameters_minibuffer_follows_store_frame_param() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let f1 = eval
        .frame_manager_mut()
        .create_frame("f1", 800, 600, scratch);
    let f2 = eval
        .frame_manager_mut()
        .create_frame("f2", 800, 600, scratch);
    for frame in [f1, f2] {
        eval.frame_manager_mut()
            .get_mut(frame)
            .unwrap()
            .set_window_system(Some(Value::symbol("x")));
    }
    let f1_mini = eval
        .frame_manager()
        .get(f1)
        .unwrap()
        .minibuffer_window
        .unwrap();
    let f2_mini = eval
        .frame_manager()
        .get(f2)
        .unwrap()
        .minibuffer_window
        .unwrap();
    let f1_root = eval.frame_manager().get(f1).unwrap().root_window().id();

    // A frame with its own minibuffer may only name that window, stored as t.
    assert_eq!(
        outcome(store_minibuffer_parameter(
            &mut eval,
            f2,
            Value::make_window(f1_mini.0)
        )),
        Err("Can't change the minibuffer window of a frame with its own minibuffer".to_owned())
    );
    assert_eq!(
        outcome(store_minibuffer_parameter(
            &mut eval,
            f2,
            Value::make_window(f2_mini.0)
        )),
        Ok(())
    );
    assert_eq!(
        eval.frame_manager()
            .get(f2)
            .unwrap()
            .parameters
            .get(&Value::symbol("minibuffer"))
            .copied(),
        Some(Value::T)
    );
    // A window that is not a minibuffer window is not a valid minibuffer.
    assert_eq!(
        outcome(store_minibuffer_parameter(
            &mut eval,
            f2,
            Value::make_window(f1_root.0)
        )),
        Err("The `minibuffer' parameter does not specify a valid minibuffer window".to_owned())
    );
    // A non-window value cannot change an existing parameter.
    assert_eq!(
        outcome(store_minibuffer_parameter(&mut eval, f2, Value::fixnum(42))),
        Err("Can't change the `minibuffer' parameter of this frame".to_owned())
    );

    // A minibuffer-less frame can be pointed at another minibuffer window,
    // and nil keeps the window it has.
    {
        let frame = eval.frame_manager_mut().get_mut(f2).unwrap();
        frame.minibuffer_leaf = None;
        frame.minibuffer_window = Some(f1_mini);
        frame.set_parameter(Value::symbol("minibuffer"), Value::make_window(f1_mini.0));
    }
    let f3 = eval
        .frame_manager_mut()
        .create_frame("f3", 800, 600, scratch);
    let f3_mini = eval
        .frame_manager()
        .get(f3)
        .unwrap()
        .minibuffer_window
        .unwrap();
    assert_eq!(
        outcome(store_minibuffer_parameter(
            &mut eval,
            f2,
            Value::make_window(f3_mini.0)
        )),
        Ok(())
    );
    assert_eq!(
        eval.frame_manager().get(f2).unwrap().minibuffer_window,
        Some(f3_mini)
    );
    assert_eq!(
        outcome(store_minibuffer_parameter(&mut eval, f2, Value::NIL)),
        Ok(())
    );
    assert_eq!(
        eval.frame_manager()
            .get(f2)
            .unwrap()
            .parameters
            .get(&Value::symbol("minibuffer"))
            .copied(),
        Some(Value::make_window(f3_mini.0))
    );
}

/// GNU `make_frame_without_minibuffer` (`src/frame.c:1322-1324`): a
/// `minibuffer` WINDOW must be on the new frame's terminal.  Frames with
/// different roots on that terminal may share it.
#[test]
fn a_minibuffer_window_must_be_on_the_new_frames_terminal() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let gui = eval
        .frame_manager_mut()
        .create_frame("gui", 800, 600, scratch);
    let tty = eval
        .frame_manager_mut()
        .create_frame_on_terminal("tty", 1, 80, 24, scratch);
    let window_of = |eval: &Context, frame| {
        eval.frame_manager()
            .get(frame)
            .and_then(|frame| frame.minibuffer_window)
            .expect("minibuffer window")
    };
    let gui_mini = window_of(&eval, gui);
    let tty_mini = window_of(&eval, tty);
    let terminal = eval.frame_manager().get(gui).unwrap().terminal_id();
    assert_ne!(
        eval.frame_manager().get(tty).unwrap().terminal_id(),
        terminal
    );

    assert_eq!(
        outcome(resolve_gui_frame_minibuffer_in_state(
            eval.frame_manager(),
            Some(Value::make_window(tty_mini.0)),
            terminal,
        )),
        Err("Frame and minibuffer must be on the same terminal".to_owned())
    );
    assert_eq!(
        outcome(resolve_gui_frame_minibuffer_in_state(
            eval.frame_manager(),
            Some(Value::make_window(gui_mini.0)),
            terminal,
        )),
        Ok(FrameMinibuffer::Surrogate(gui_mini))
    );
}

/// `default-minibuffer-frame` is per keyboard in GNU (`DEFVAR_KBOARD`,
/// `src/frame.c:7556`): a default on another terminal is not this terminal's,
/// so `minibuffer=nil` does not take that frame's minibuffer window.
#[test]
fn a_default_minibuffer_frame_on_another_terminal_is_not_used() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let gui = eval
        .frame_manager_mut()
        .create_frame("gui", 800, 600, scratch);
    let tty = eval
        .frame_manager_mut()
        .create_frame_on_terminal("tty", 1, 80, 24, scratch);
    let terminal = eval.frame_manager().get(gui).unwrap().terminal_id();

    // The evaluator path: with only the other terminal's keyboard naming a
    // default, GNU's `make-initial-minibuffer-frame' is asked for one (void in
    // a bare unit runtime, which is how this test observes the request).
    eval.kset(
        eval.terminal_kboard(1),
        neovm_value::forward::KeyboardVariable::DefaultMinibufferFrame,
        Value::make_frame(tty.0),
    );
    assert_eq!(
        live_default_minibuffer_frame_on(&eval, eval.terminal_kboard(1)),
        Some(tty)
    );
    let flow = resolve_gui_frame_minibuffer(&mut eval, Some(Value::NIL), Value::NIL, terminal)
        .expect_err("the other terminal's default must not be used");
    let FlowKind::Signal(sig) = Err::<(), _>(flow).kinded().unwrap_err() else {
        panic!("expected a signal");
    };
    assert_eq!(sig.symbol, intern("void-function"));
    assert_eq!(
        sig.data.first().copied(),
        Some(Value::symbol("make-initial-minibuffer-frame"))
    );

    // Registration fills this terminal's slot and leaves the other's.
    register_default_minibuffer_frame(&mut eval, gui);
    assert_eq!(
        live_default_minibuffer_frame_on(&eval, eval.terminal_kboard(terminal)),
        Some(gui)
    );
    assert_eq!(
        live_default_minibuffer_frame_on(&eval, eval.terminal_kboard(1)),
        Some(tty)
    );

    // The state-only entry: the selected frame on another terminal gives none.
    assert!(eval.frame_manager_mut().select_frame(tty));
    assert_eq!(
        outcome(resolve_gui_frame_minibuffer_in_state(
            eval.frame_manager(),
            Some(Value::NIL),
            terminal,
        )),
        Ok(FrameMinibuffer::Own)
    );
}

/// GNU `delete_frame` hands the default-minibuffer role over once the frame
/// is unlinked (`src/frame.c:3036-3091`).  A native release that fails after
/// the frame left the model must not leave `default-minibuffer-frame` naming
/// the deleted frame.
#[test]
fn a_failed_native_release_still_hands_over_the_default_minibuffer_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let first = eval
        .frame_manager_mut()
        .create_frame("first", 800, 600, scratch);
    let second = eval
        .frame_manager_mut()
        .create_frame("second", 800, 600, scratch);
    for frame in [first, second] {
        eval.frame_manager_mut()
            .get_mut(frame)
            .unwrap()
            .set_window_system(Some(Value::symbol("neo")));
    }
    let host = crate::test_utils::window_cmds_host::RecordingDisplayHost::new();
    host.fail_alpha_retire.set(true);
    eval.set_display_host(Box::new(host));
    eval.set_variable("default-minibuffer-frame", Value::make_frame(first.0));

    let result =
        super::super::delete_frame_owned(&mut eval, first, super::super::DeleteFrameMode::Noelisp);
    assert!(result.is_err(), "the failing release must surface");
    assert!(eval.frame_manager().get(first).is_none());
    let terminal = eval.frame_manager().get(second).unwrap().terminal_id();
    assert_eq!(
        live_default_minibuffer_frame_on(&eval, eval.terminal_kboard(terminal)),
        Some(second)
    );
    assert_eq!(
        eval.visible_runtime_variable_value_by_id(intern("default-minibuffer-frame"))
            .ok()
            .flatten(),
        Some(Value::make_frame(second.0))
    );
}
