use neovm_value::error::{FlowKind, FlowResultExt as _};
#[path = "resources_test.rs"]
mod resources_test;

#[test]
fn window_system_symbol_for_backend_preserves_gnu_x11_name() {
    assert_eq!(
        crate::emacs_core::display::window_system_symbol_for_backend(GraphicalBackend::X11),
        "x"
    );
    // Only X11 installs Neo's GNU-identity Lisp dispatch. Other native
    // backends keep `neo` so their frame creation, selection methods, and
    // GUI admission continue to match the loaded Lisp layer.
    for backend in [
        GraphicalBackend::Cocoa,
        GraphicalBackend::Windows,
        GraphicalBackend::Android,
        GraphicalBackend::Wayland,
        GraphicalBackend::Web,
    ] {
        assert_eq!(
            crate::emacs_core::display::window_system_symbol_for_backend(backend),
            "neo"
        );
    }
}

use super::*;
use crate::emacs_core::dispnew::pure::{
    builtin_internal_show_cursor, builtin_internal_show_cursor_p, builtin_open_termscript,
    builtin_redraw_frame, builtin_send_string_to_terminal,
};
use crate::emacs_core::terminal::pure::{
    TerminalOutputMethod, builtin_controlling_tty_p, builtin_frame_terminal, builtin_resume_tty,
    builtin_selected_terminal, builtin_set_terminal_parameter, builtin_suspend_tty,
    builtin_terminal_list, builtin_terminal_live_p, builtin_terminal_name,
    builtin_terminal_parameter, builtin_terminal_parameters, builtin_tty_top_frame,
    builtin_tty_type, live_terminal_output_method_for_id, reset_terminal_thread_locals,
    terminal_handle_value,
};
use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity, SelectionOwner};
use neovm_eval::emacs_core::eval::{
    DisplayHost, GraphicalConnectionEstablisher, GuiFrameHostRequest, OpenedGraphicalConnection,
};
use neovm_value::error::EvalError;
use neovm_value::intern::resolve_sym;
use std::cell::RefCell;
use std::fs;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

struct ItalicCapableDisplayHost;

impl DisplayHost for ItalicCapableDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_frame_font(
        &mut self,
        _frame_id: crate::window::FrameId,
        _device_scale: neomacs_display_protocol::geometry::DeviceScale,
        request: crate::emacs_core::display_host::FrameFontRequest,
    ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, String> {
        let face = request.face();
        let metrics = neovm_eval::emacs_core::eval::FontPxProbeResult {
            pixel_size: 14,
            height: 16,
            ascent: 12,
            descent: 4,
            max_width: 8,
            space_width: 8,
            average_width: 8,
        };
        Ok(Some(neovm_eval::emacs_core::eval::ResolvedFrameFont {
            font: neovm_eval::emacs_core::eval::test_resolved_opened_font(
                "Noto Sans",
                None,
                None,
                face.weight.unwrap_or(crate::face::FontWeight::NORMAL),
                face.slant.unwrap_or(crate::face::FontSlant::Normal),
                face.width.unwrap_or(crate::face::FontWidth::Normal),
                None,
                metrics,
                None,
            ),
            height_tenths: 100,
        }))
    }
}

#[derive(Default)]
struct FreshIdSameFontDisplayHost {
    next_id: u32,
}

impl DisplayHost for FreshIdSameFontDisplayHost {
    fn supports_graphical_face_attribute(
        &self,
        _attribute: neovm_eval::emacs_core::eval::GraphicalFaceAttribute,
    ) -> bool {
        true
    }

    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_frame_font(
        &mut self,
        _frame_id: crate::window::FrameId,
        _device_scale: neomacs_display_protocol::geometry::DeviceScale,
        _request: crate::emacs_core::display_host::FrameFontRequest,
    ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, String> {
        let metrics = neovm_eval::emacs_core::eval::FontPxProbeResult {
            pixel_size: 14,
            height: 16,
            ascent: 12,
            descent: 4,
            max_width: 8,
            space_width: 8,
            average_width: 8,
        };
        let mut font = neovm_eval::emacs_core::eval::test_resolved_opened_font(
            "Noto Sans",
            None,
            None,
            crate::face::FontWeight::NORMAL,
            crate::face::FontSlant::Normal,
            crate::face::FontWidth::Normal,
            None,
            metrics,
            None,
        );
        self.next_id += 1;
        font.resolved.id = neomacs_display_protocol::font::ResolvedFontId(self.next_id);
        Ok(Some(neovm_eval::emacs_core::eval::ResolvedFrameFont {
            font,
            height_tenths: 100,
        }))
    }
}

struct FailingClipboardDisplayHost;

impl DisplayHost for FailingClipboardDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn set_clipboard_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Err("system clipboard unavailable".to_owned())
    }

    fn clipboard_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
        Err("system clipboard unavailable".to_owned())
    }

    fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Err("system clipboard unavailable".to_owned())
    }

    fn primary_selection_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
        Err("system clipboard unavailable".to_owned())
    }

    fn primary_selection_owner(&mut self) -> Result<SelectionOwner, String> {
        Err("system clipboard unavailable".to_owned())
    }
}

struct SelectionOwnerDisplayHost(SelectionOwner);

impl DisplayHost for SelectionOwnerDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn primary_selection_owner(&mut self) -> Result<SelectionOwner, String> {
        Ok(self.0)
    }
}

fn clear_terminal_parameters() {
    reset_terminal_thread_locals();
}

#[test]
fn raw_context_does_not_prebind_x_selection_aliases() {
    crate::test_utils::init_test_tracing();
    let eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    for name in [
        "x-select-text",
        "x-selection-value",
        "x-get-selection-value",
        "x-get-selection",
        "x-set-selection",
    ] {
        assert!(
            eval.obarray_view().symbol_function(name).is_none(),
            "{name} should come from GNU select.el, not Context::new",
        );
    }
}

#[test]
fn gui_clipboard_errors_are_visible_instead_of_returning_cached_text() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.eval_str(r#"(neomacs-clipboard-set "stale")"#)
        .expect("headless clipboard cache should remain available");
    eval.set_display_host(Box::new(FailingClipboardDisplayHost));

    for form in [
        r#"(neomacs-clipboard-set "new")"#,
        "(neomacs-clipboard-get)",
        r#"(neomacs-primary-selection-set "new")"#,
        "(neomacs-primary-selection-get)",
        "(neomacs-primary-selection-owner)",
    ] {
        let err = eval
            .eval_str(form)
            .expect_err("GUI clipboard backend failures must reach Lisp");
        let EvalError::Signal { symbol, data, .. } = err else {
            panic!("clipboard backend failure should signal an error");
        };
        assert_eq!(resolve_sym(symbol), "error");
        assert_eq!(data, vec![Value::string("system clipboard unavailable")]);
    }
}

#[test]
fn primary_selection_owner_reports_every_typed_host_state_to_lisp() {
    crate::test_utils::init_test_tracing();

    for (owner, expected_symbol) in [
        (SelectionOwner::ThisProcess, "this-process"),
        (SelectionOwner::OtherProcess, "other-process"),
        (SelectionOwner::None, "none"),
        (SelectionOwner::Unknown, "unknown"),
    ] {
        let mut eval =
            neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        eval.set_display_host(Box::new(SelectionOwnerDisplayHost(owner)));
        assert_eq!(
            eval.eval_str("(neomacs-primary-selection-owner)")
                .expect("ownership query should succeed"),
            Value::symbol(expected_symbol)
        );
    }
}

#[test]
fn headless_primary_selection_ownership_tracks_even_an_empty_value() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());

    assert_eq!(
        eval.eval_str("(neomacs-primary-selection-owner)")
            .expect("initial ownership query"),
        Value::symbol("none")
    );
    eval.eval_str(r#"(neomacs-primary-selection-set "")"#)
        .expect("own empty PRIMARY");
    assert_eq!(
        eval.eval_str("(neomacs-primary-selection-owner)")
            .expect("owned ownership query"),
        Value::symbol("this-process")
    );
    eval.eval_str("(neomacs-primary-selection-set nil)")
        .expect("disown PRIMARY");
    assert_eq!(
        eval.eval_str("(neomacs-primary-selection-owner)")
            .expect("vacant ownership query"),
        Value::symbol("none")
    );
}

#[test]
fn gnu_select_el_defines_x_selection_aliases() {
    crate::test_utils::init_test_tracing();
    let source = fs::read_to_string(crate::test_utils::workspace_root().join("lisp/select.el"))
        .expect("read select.el");
    assert!(
        source
            .contains("(define-obsolete-function-alias 'x-select-text 'gui-select-text \"25.1\")"),
        "GNU select.el should own the x-select-text alias",
    );
    assert!(
        source.contains(
            "(define-obsolete-function-alias 'x-selection-value 'gui-selection-value \"25.1\")",
        ),
        "GNU select.el should own the x-selection-value alias",
    );
    assert!(
        source.contains(
            "(define-obsolete-function-alias 'x-get-selection-value\n  'gui-get-primary-selection \"25.1\")",
        ),
        "GNU select.el should own the x-get-selection-value alias",
    );
    assert!(
        source.contains(
            "(define-obsolete-function-alias 'x-get-selection 'gui-get-selection \"25.1\")"
        ),
        "GNU select.el should own the x-get-selection alias",
    );
    assert!(
        source.contains(
            "(define-obsolete-function-alias 'x-set-selection 'gui-set-selection \"25.1\")"
        ),
        "GNU select.el should own the x-set-selection alias",
    );
}

#[test]
fn a_display_connection_falls_back_to_window_system_when_initial_is_nil() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("initial-window-system", Value::NIL);
    eval.set_variable("window-system", Value::symbol(gui_window_system_symbol()));

    assert!(DisplayConnection::is_open(&eval));
    assert!(DisplayConnection::require(&eval).is_ok());
}

/// GNU `check_window_system (NULL)` does not look at the selected frame: a
/// `-nw` frame of a process with an open display connection passes, and a
/// process with no connection signals GNU's error.
#[test]
fn a_display_connection_does_not_depend_on_the_selected_frame() {
    use crate::emacs_core::terminal::pure::{
        TerminalRuntimeConfig, configure_terminal_runtime, reset_terminal_runtime,
        reset_terminal_thread_locals,
    };
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let tty = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(tty)
        .unwrap()
        .set_window_system(None);
    eval.set_variable("initial-window-system", Value::NIL);
    eval.set_variable("window-system", Value::NIL);
    match DisplayConnection::require(&eval).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(
            sig.data,
            vec![Value::string(
                "Window system is not in use or not initialized"
            )]
        ),
        other => panic!("expected no display connection, got {other:?}"),
    }
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":96",
        )
        .unwrap(),
    ));
    assert!(DisplayConnection::require(&eval).is_ok());
    // `x-get-resource` is one of the `check_window_system (NULL)` callers
    // (`src/frame.c:6334`): from the -nw frame it now reads resources.
    assert!(
        builtin_x_get_resource(
            &mut eval,
            &[Value::string("geometry"), Value::string("Geometry")]
        )
        .is_ok(),
        "a -nw frame of a GUI-connected process may read X resources"
    );
}

/// The startup window system stands for the GUI connection only until its
/// terminal registers.  Once the last window-system terminal is deleted, GNU's
/// `display_available ()` is false, whatever `initial-window-system` still
/// says, and `check_window_system (NULL)` callers signal.
#[test]
fn deleting_the_last_gui_terminal_closes_the_startup_display_connection() {
    use crate::emacs_core::terminal::pure::{
        DeleteTerminalMode, TerminalRuntimeConfig, delete_terminal_owned,
        ensure_terminal_runtime_owner, reset_terminal_runtime, reset_terminal_thread_locals,
    };
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let tty = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(tty)
        .unwrap()
        .set_window_system(None);
    eval.set_variable("initial-window-system", Value::symbol("x"));
    // Before its terminal registers, the startup display is open.
    assert!(DisplayConnection::is_open(&eval));

    ensure_terminal_runtime_owner(
        7,
        "gui_terminal",
        TerminalRuntimeConfig::window_system(
            GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":96").unwrap(),
        ),
    );
    assert!(DisplayConnection::is_open(&eval));
    delete_terminal_owned(
        &mut eval,
        7,
        DeleteTerminalMode::Public {
            force_non_nil: true,
        },
    )
    .expect("delete the GUI terminal");

    assert_eq!(
        global_window_system_symbol(&eval),
        Some(Value::symbol("x")),
        "deleting a terminal leaves initial-window-system alone"
    );
    assert!(!DisplayConnection::is_open(&eval));
    // `x-get-resource` is a `check_window_system (NULL)` caller
    // (`src/frame.c:6334`), like `query-fontset` (`src/fontset.c:1248`).
    for result in [
        DisplayConnection::require(&eval).map(|_| Value::NIL),
        builtin_x_get_resource(
            &mut eval,
            &[Value::string("geometry"), Value::string("Geometry")],
        ),
    ] {
        match result.kinded() {
            Err(FlowKind::Signal(sig)) => assert_eq!(
                sig.data,
                vec![Value::string(
                    "Window system is not in use or not initialized"
                )]
            ),
            other => panic!("expected no display connection, got {other:?}"),
        }
    }
}

#[test]
fn terminal_parameter_exposes_oracle_defaults() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    // normal-erase-is-backspace has NO default: GNU leaves it unset until
    // normal-erase-is-backspace-setup-frame stores 0/1 during command-line,
    // and a fabricated 0 vetoed that decision (DIVERGENCES.md entry 67).
    let normal = builtin_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("normal-erase-is-backspace")],
    )
    .unwrap();
    assert!(normal.is_nil());

    let keyboard = builtin_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("keyboard-coding-saved-meta-mode")],
    )
    .unwrap();
    assert_eq!(keyboard, Value::list(vec![Value::T]));

    let missing =
        builtin_terminal_parameter(&mut eval, &[Value::NIL, Value::symbol("neovm-param")]).unwrap();
    assert!(missing.is_nil());
}

#[test]
fn terminal_parameter_round_trips() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let set_result = builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("neovm-param"), Value::fixnum(42)],
    )
    .unwrap();
    assert!(set_result.is_nil());

    let get_result =
        builtin_terminal_parameter(&mut eval, &[Value::NIL, Value::symbol("neovm-param")]).unwrap();
    assert_eq!(get_result, Value::fixnum(42));
}

#[test]
fn set_terminal_parameter_returns_previous_default_values() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    // No fabricated default for normal-erase-is-backspace: the previous
    // value of a never-set parameter is nil, as in GNU (entry 67).
    let previous_normal = builtin_set_terminal_parameter(
        &mut eval,
        &[
            Value::NIL,
            Value::symbol("normal-erase-is-backspace"),
            Value::fixnum(9),
        ],
    )
    .unwrap();
    assert!(previous_normal.is_nil());

    let previous_keyboard = builtin_set_terminal_parameter(
        &mut eval,
        &[
            Value::NIL,
            Value::symbol("keyboard-coding-saved-meta-mode"),
            Value::NIL,
        ],
    )
    .unwrap();
    assert_eq!(previous_keyboard, Value::list(vec![Value::T]));
}

#[test]
fn terminal_parameter_distinct_keys_do_not_alias() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("k1"), Value::fixnum(1)],
    )
    .unwrap();
    builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("k2"), Value::fixnum(2)],
    )
    .unwrap();

    let first = builtin_terminal_parameter(&mut eval, &[Value::NIL, Value::symbol("k1")]).unwrap();
    let second = builtin_terminal_parameter(&mut eval, &[Value::NIL, Value::symbol("k2")]).unwrap();
    assert_eq!(first, Value::fixnum(1));
    assert_eq!(second, Value::fixnum(2));
}

#[test]
fn terminal_parameter_rejects_non_symbol_key() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_terminal_parameter(&mut eval, &[Value::NIL, Value::string("k")]);
    assert!(result.is_err());
}

#[test]
fn set_terminal_parameter_ignores_non_symbol_key() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let set_result = builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::string("k"), Value::fixnum(9)],
    )
    .unwrap();
    assert!(set_result.is_nil());

    let second_result = builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::string("k"), Value::fixnum(1)],
    )
    .unwrap();
    assert!(second_result.is_nil());

    let get_result =
        builtin_terminal_parameter(&mut eval, &[Value::NIL, Value::symbol("k")]).unwrap();
    assert!(get_result.is_nil());
}

#[test]
fn set_terminal_parameter_returns_previous_for_repeat_non_symbol_key() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let first = builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::fixnum(1), Value::fixnum(9)],
    )
    .unwrap();
    assert!(first.is_nil());

    let second = builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::fixnum(1), Value::fixnum(1)],
    )
    .unwrap();
    assert_eq!(second, Value::fixnum(9));
}

#[test]
fn terminal_parameter_rejects_non_terminal_designator() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_terminal_parameter(&mut eval, &[Value::fixnum(1), Value::symbol("k")]);
    assert!(result.is_err());
}

#[test]
fn terminal_parameters_lists_mutated_symbol_entries() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let _ = builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("k1"), Value::fixnum(1)],
    )
    .unwrap();
    let _ = builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("k2"), Value::fixnum(2)],
    )
    .unwrap();

    let params = builtin_terminal_parameters(&mut eval, &[Value::NIL]).unwrap();
    let entries = list_to_vec(&params).expect("parameter alist");
    assert!(entries.len() >= 3);
    // normal-erase-is-backspace must NOT be listed until Lisp stores it
    // (entry 67): GNU's alist has no entry for a never-set parameter.
    assert!(
        !entries.iter().any(|entry| entry.is_cons()
            && entry.cons_car() == Value::symbol("normal-erase-is-backspace"))
    );
    assert!(entries.iter().any(|entry| entry.is_cons() && {
        entry.cons_car() == Value::symbol("keyboard-coding-saved-meta-mode")
            && entry.cons_cdr() == Value::list(vec![Value::T])
    }));
    assert!(entries.iter().any(|entry| entry.is_cons() && {
        entry.cons_car() == Value::symbol("k1") && entry.cons_cdr() == Value::fixnum(1)
    }));
    assert!(entries.iter().any(|entry| entry.is_cons() && {
        entry.cons_car() == Value::symbol("k2") && entry.cons_cdr() == Value::fixnum(2)
    }));

    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let via_frame = builtin_terminal_parameters(&mut eval, &[Value::make_frame(frame_id)])
        .expect("eval terminal-parameters");
    let eval_entries = list_to_vec(&via_frame).expect("parameter alist");
    assert!(eval_entries.len() >= 3);
}

#[test]
fn set_terminal_parameter_rejects_non_terminal_designator() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_set_terminal_parameter(
        &mut eval,
        &[Value::fixnum(1), Value::symbol("k"), Value::fixnum(1)],
    );
    assert!(result.is_err());
}

#[test]
fn eval_terminal_parameter_accepts_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    clear_terminal_parameters();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    builtin_set_terminal_parameter(
        &mut eval,
        &[
            Value::make_frame(frame_id),
            Value::symbol("neovm-frame-param"),
            Value::fixnum(7),
        ],
    )
    .unwrap();
    let value = builtin_terminal_parameter(
        &mut eval,
        &[
            Value::make_frame(frame_id),
            Value::symbol("neovm-frame-param"),
        ],
    )
    .unwrap();
    assert_eq!(value, Value::fixnum(7));
}

#[test]
fn terminal_live_p_reflects_designator_shape() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let live_nil = builtin_terminal_live_p(&mut eval, &vec![Value::NIL]).unwrap();
    let live_handle = builtin_terminal_live_p(&mut eval, &vec![terminal_handle_value()]).unwrap();
    let live_string =
        builtin_terminal_live_p(&mut eval, &vec![Value::string("initial_terminal")]).unwrap();
    let live_int = builtin_terminal_live_p(&mut eval, &vec![Value::fixnum(1)]).unwrap();
    assert_eq!(live_nil, Value::T);
    assert_eq!(live_handle, Value::T);
    assert!(live_string.is_nil());
    assert!(live_int.is_nil());
}

#[test]
fn eval_terminal_live_p_accepts_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let live = builtin_terminal_live_p(&mut eval, &vec![Value::make_frame(frame_id)]).unwrap();
    assert_eq!(live, Value::T);

    let stale = builtin_terminal_live_p(&mut eval, &vec![Value::fixnum(999_999)]).unwrap();
    assert!(stale.is_nil());
}

#[test]
fn terminal_name_rejects_invalid_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_terminal_name(&mut eval, &[Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn eval_terminal_name_accepts_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let result = builtin_terminal_name(&mut eval, &[Value::make_frame(frame_id)]).unwrap();
    assert_eq!(result, Value::string("initial_terminal"));
}

#[test]
fn frame_terminal_rejects_non_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_frame_terminal(&mut eval, &[Value::string("not-a-frame")]);
    assert!(result.is_err());
}

#[test]
fn frame_terminal_rejects_non_frame_arg_like_gnu() {
    crate::test_utils::init_test_tracing();
    // GNU `frame-terminal` only accepts nil or a live frame; integer
    // arguments signal `wrong-type-argument frame-live-p`. Mirror that.
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_frame_terminal(&mut eval, &[Value::fixnum(1)]);
    match result.kinded() {
        Err(neovm_value::error::FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("frame-live-p"));
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn frame_terminal_returns_live_terminal_handle() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let handle = builtin_frame_terminal(&mut eval, &[Value::NIL]).unwrap();
    let live = builtin_terminal_live_p(&mut eval, &vec![handle]).unwrap();
    assert_eq!(live, Value::T);
    assert_eq!(handle.type_name(), "terminal");
}

#[test]
fn selected_terminal_returns_live_terminal_handle() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let handle = builtin_selected_terminal(&[]).unwrap();
    let live = builtin_terminal_live_p(&mut eval, &vec![handle]).unwrap();
    assert_eq!(live, Value::T);
}

#[test]
fn frame_terminal_and_terminal_list_are_terminal_objects() {
    crate::test_utils::init_test_tracing();
    crate::emacs_core::terminal::pure::reset_terminal_thread_locals();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());

    let terminal = builtin_frame_terminal(&mut eval, &[Value::NIL]).unwrap();
    let terminals = builtin_terminal_list(&[]).unwrap();
    let listed = neovm_value::value::list_to_vec(&terminals).unwrap();

    assert_eq!(terminal.type_name(), "terminal");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].type_name(), "terminal");
    assert!(neovm_value::value::eq_value(&terminal, &listed[0]));
}

#[test]
fn selected_terminal_arity() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_selected_terminal(&[Value::NIL]).is_err());
}

#[test]
fn eval_frame_terminal_accepts_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let handle = builtin_frame_terminal(&mut eval, &[Value::make_frame(frame_id)]).unwrap();
    let live = builtin_terminal_live_p(&mut eval, &vec![handle]).unwrap();
    assert_eq!(live, Value::T);
}

#[test]
fn redraw_frame_rejects_non_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut ctx = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_redraw_frame(&mut ctx, &[Value::string("not-a-frame")]);
    assert!(result.is_err());
}

#[test]
fn eval_redraw_frame_accepts_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let result = builtin_redraw_frame(&mut eval, &[Value::make_frame(frame_id)]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn frame_edges_string_designator_uses_unquoted_live_frame_error_message() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_frame_edges(&mut eval, &[Value::string("x")]);
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string("x is not a live frame")]);
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn eval_frame_edges_numeric_designator_reports_numeric_message() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_frame_edges(&mut eval, &[Value::fixnum(999_999)]);
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string("999999 is not a live frame")]);
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn eval_frame_edges_live_window_designator_includes_buffer_context() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let _ = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let window =
        crate::emacs_core::window_cmds::builtin_selected_window(&mut eval, &vec![]).unwrap();
    let result = builtin_frame_edges(&mut eval, &[window]);
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            let message = match sig.data.as_slice() {
                [val] => val
                    .as_utf8_str()
                    .expect("expected string payload")
                    .to_string(),
                other => panic!("expected single error message payload, got {other:?}"),
            };
            assert!(message.starts_with("#<window "));
            assert!(message.contains(" on "));
            assert!(message.ends_with(" is not a live frame"));
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn open_termscript_uses_batch_tty_error_payload() {
    crate::test_utils::init_test_tracing();
    let result = builtin_open_termscript(&[Value::NIL]);
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Current frame is not on a tty device")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn send_string_to_terminal_rejects_invalid_terminal_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_send_string_to_terminal(&mut eval, &[Value::string(""), Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn send_string_to_terminal_accepts_live_terminal_handle() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let handle = terminal_handle_value();
    let result = builtin_send_string_to_terminal(&mut eval, &[Value::string(""), handle]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn eval_send_string_to_terminal_accepts_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let result = builtin_send_string_to_terminal(
        &mut eval,
        &[Value::string(""), Value::make_frame(frame_id)],
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_show_cursor_tracks_visibility_state() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let default_visible = builtin_internal_show_cursor_p(&mut eval, &[]).unwrap();
    assert_eq!(default_visible, Value::T);

    builtin_internal_show_cursor(&mut eval, &[Value::NIL, Value::NIL]).unwrap();
    let hidden = builtin_internal_show_cursor_p(&mut eval, &[]).unwrap();
    assert!(hidden.is_nil());

    builtin_internal_show_cursor(&mut eval, &[Value::NIL, Value::T]).unwrap();
    let visible = builtin_internal_show_cursor_p(&mut eval, &[]).unwrap();
    assert_eq!(visible, Value::T);
}

#[test]
fn internal_show_cursor_rejects_non_window_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_internal_show_cursor(&mut eval, &[Value::fixnum(1), Value::NIL]);
    assert!(result.is_err());
}

#[test]
fn eval_internal_show_cursor_accepts_live_window_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let _ = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let window =
        crate::emacs_core::window_cmds::builtin_selected_window(&mut eval, &vec![]).unwrap();
    let result = builtin_internal_show_cursor(&mut eval, &[window, Value::T]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn eval_internal_show_cursor_p_accepts_live_window_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let _ = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let window =
        crate::emacs_core::window_cmds::builtin_selected_window(&mut eval, &vec![]).unwrap();
    let result = builtin_internal_show_cursor_p(&mut eval, &[window]).unwrap();
    assert!((result.is_t() || result.is_nil()));
}

#[test]
fn eval_internal_show_cursor_tracks_per_window_state() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let _ = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let selected =
        crate::emacs_core::window_cmds::builtin_selected_window(&mut eval, &vec![]).unwrap();
    // GNU's `split-window` stages the old window's new size before calling
    // the primitive, which rejects an unstaged split.
    eval.eval_str("(set-window-new-pixel nil (- (window-pixel-height) 12))")
        .expect("stage the old window before a valid primitive split");
    let other = neovm_eval::emacs_core::builtins::dispatch_builtin(
        &mut eval,
        "split-window-internal",
        // PIXEL-SIZE is required; GNU's `split-window` computes one.
        vec![Value::NIL, Value::fixnum(12), Value::NIL, Value::NIL],
    )
    .unwrap()
    .unwrap();

    assert_eq!(
        builtin_internal_show_cursor_p(&mut eval, &[selected]).unwrap(),
        Value::T
    );
    assert_eq!(
        builtin_internal_show_cursor_p(&mut eval, &[other]).unwrap(),
        Value::T
    );

    builtin_internal_show_cursor(&mut eval, &[Value::NIL, Value::NIL]).unwrap();
    assert!(
        builtin_internal_show_cursor_p(&mut eval, &[selected])
            .unwrap()
            .is_nil()
    );
    assert_eq!(
        builtin_internal_show_cursor_p(&mut eval, &[other]).unwrap(),
        Value::T
    );
    assert!(
        builtin_internal_show_cursor_p(&mut eval, &[])
            .unwrap()
            .is_nil()
    );

    builtin_internal_show_cursor(&mut eval, &[other, Value::T]).unwrap();
    assert!(
        builtin_internal_show_cursor_p(&mut eval, &[selected])
            .unwrap()
            .is_nil()
    );
    assert_eq!(
        builtin_internal_show_cursor_p(&mut eval, &[other]).unwrap(),
        Value::T
    );
    assert!(
        builtin_internal_show_cursor_p(&mut eval, &[])
            .unwrap()
            .is_nil()
    );
}

#[test]
fn tty_queries_reject_invalid_terminal_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let tty_type = builtin_tty_type(&mut eval, &[Value::fixnum(1)]);
    let tty_top_frame = builtin_tty_top_frame(&mut eval, &[Value::fixnum(1)]);
    let controlling = builtin_controlling_tty_p(&mut eval, &[Value::fixnum(1)]);
    assert!(tty_type.is_err());
    assert!(tty_top_frame.is_err());
    assert!(controlling.is_err());
}

#[test]
fn eval_tty_queries_accept_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    assert!(
        builtin_tty_type(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_tty_top_frame(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_controlling_tty_p(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
}

#[test]
fn suspend_tty_signals_non_text_terminal_error() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    for args in [vec![], vec![Value::NIL], vec![terminal_handle_value()]] {
        let result = builtin_suspend_tty(&mut eval, &args);
        match result.kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string(
                        "Attempt to suspend a non-text terminal device"
                    )]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }
}

#[test]
fn eval_suspend_resume_accept_live_frame_and_signal_non_text_terminal_error() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let suspend = builtin_suspend_tty(&mut eval, &[Value::make_frame(frame_id)]);
    let resume = builtin_resume_tty(&mut eval, &[Value::make_frame(frame_id)]);
    assert!(suspend.is_err());
    assert!(resume.is_err());
}

#[test]
fn resume_tty_signals_non_text_terminal_error() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    for args in [vec![], vec![Value::NIL], vec![terminal_handle_value()]] {
        let result = builtin_resume_tty(&mut eval, &args);
        match result.kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string(
                        "Attempt to resume a non-text terminal device"
                    )]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }
}

// This models only the existing display-host admission seam. It does not open
// a native connection or establish actual GUI startup coverage.
#[derive(Clone, Debug, PartialEq, Eq)]
enum XOpenConnectionHostEvent {
    Admission(Option<String>),
    OpenGraphicalConnection(Option<String>),
    Install,
    Resources(String),
    RealizeFrame,
    ResizeFrame,
}

#[derive(Debug)]
struct XOpenConnectionHostState {
    events: Vec<XOpenConnectionHostEvent>,
    resources: String,
}

struct XOpenConnectionDisplayHost {
    identity: Option<GraphicalDisplayIdentity>,
    state: Arc<Mutex<XOpenConnectionHostState>>,
}

impl DisplayHost for XOpenConnectionDisplayHost {
    fn graphical_connection_identity(
        &self,
        display: Option<&str>,
    ) -> Result<Option<GraphicalDisplayIdentity>, String> {
        self.state
            .lock()
            .unwrap()
            .events
            .push(XOpenConnectionHostEvent::Admission(
                display.map(str::to_owned),
            ));
        let Some(identity) = &self.identity else {
            return Ok(None);
        };
        if display.is_some_and(|display| display != identity.terminal_name()) {
            return Err("private native connection refusal; do not expose to Lisp".to_owned());
        }
        Ok(Some(identity.clone()))
    }

    fn set_gui_resource_database(&mut self, resources: &str) {
        let mut state = self.state.lock().unwrap();
        state.resources = resources.to_owned();
        state
            .events
            .push(XOpenConnectionHostEvent::Resources(resources.to_owned()));
    }

    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        self.state
            .lock()
            .unwrap()
            .events
            .push(XOpenConnectionHostEvent::RealizeFrame);
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        self.state
            .lock()
            .unwrap()
            .events
            .push(XOpenConnectionHostEvent::ResizeFrame);
        Ok(())
    }
}

fn x_open_connection_test_context() -> neovm_eval::emacs_core::eval::Context {
    reset_terminal_thread_locals();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("initial-window-system", Value::symbol("neo"));
    assert!(eval.daemon().is_none());
    assert!(DisplayConnection::is_open(&eval));
    eval
}

fn install_x_open_connection_host(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    identity: Option<GraphicalDisplayIdentity>,
) -> Arc<Mutex<XOpenConnectionHostState>> {
    let state = Arc::new(Mutex::new(XOpenConnectionHostState {
        events: Vec::new(),
        resources: "original resources".to_owned(),
    }));
    eval.set_display_host(Box::new(XOpenConnectionDisplayHost {
        identity,
        state: Arc::clone(&state),
    }));
    state
}

/// Models the frontend's late connection: it opens one for a display that
/// appeared after startup and hands back the installation that completes it.
struct XOpenConnectionEstablisher {
    identity: GraphicalDisplayIdentity,
    state: Arc<Mutex<XOpenConnectionHostState>>,
}

impl GraphicalConnectionEstablisher for XOpenConnectionEstablisher {
    fn open(&mut self, display: Option<&str>) -> Result<Option<OpenedGraphicalConnection>, String> {
        self.state
            .lock()
            .unwrap()
            .events
            .push(XOpenConnectionHostEvent::OpenGraphicalConnection(
                display.map(str::to_owned),
            ));
        let install_identity = self.identity.clone();
        let identity = self.identity.clone();
        let state = Arc::clone(&self.state);
        Ok(Some(OpenedGraphicalConnection {
            identity,
            // Runs with the evaluator the connection is for, and installs the
            // host that takes over from the unhosted session.
            install: Box::new(move |eval: &mut neovm_eval::emacs_core::eval::Context| {
                state
                    .lock()
                    .unwrap()
                    .events
                    .push(XOpenConnectionHostEvent::Install);
                eval.set_display_host(Box::new(XOpenConnectionDisplayHost {
                    identity: Some(install_identity),
                    state: Arc::clone(&state),
                }));
                Ok(())
            }),
        }))
    }
}

/// Install an establisher on `eval` with no display host, which is what a
/// daemon runs with: it sits at `HostRouteTier::NoHost` until a connection
/// arrives.
fn install_late_connection_establisher(
    eval: &mut Context,
    late: GraphicalDisplayIdentity,
) -> Arc<Mutex<XOpenConnectionHostState>> {
    let state = Arc::new(Mutex::new(XOpenConnectionHostState {
        events: Vec::new(),
        resources: "original resources".to_owned(),
    }));
    eval.set_graphical_connection_establisher(Box::new(XOpenConnectionEstablisher {
        identity: late,
        state: Arc::clone(&state),
    }));
    state
}

fn x_open_connection_registry_counts(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> (usize, usize) {
    let terminals = builtin_terminal_list(&[]).unwrap();
    (
        neovm_value::value::list_to_vec(&terminals).unwrap().len(),
        eval.frame_manager().frame_list().len(),
    )
}

fn assert_x_open_connection_error(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
    expected: &str,
) {
    match builtin_x_open_connection(eval, &args).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            // Exact data also rejects leaking the host's private refusal reason
            // or changing U+2019 to an ASCII apostrophe.
            assert_eq!(sig.data, vec![Value::string(expected)]);
            assert_eq!(
                sig.data[0].as_utf8_str().unwrap().as_bytes(),
                expected.as_bytes()
            );
        }
        other => panic!("expected exact x-open-connection error, got {other:?}"),
    }
}

fn assert_x_open_connection_stringp(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
    invalid: Value,
) {
    match builtin_x_open_connection(eval, &args).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), invalid]);
        }
        other => panic!("expected wrong-type-argument stringp, got {other:?}"),
    }
}

#[test]
fn x_open_connection_requires_string_display_arg() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    assert_x_open_connection_stringp(&mut eval, vec![Value::NIL], Value::NIL);
}

#[test]
fn x_open_connection_checks_xrm_string_before_open() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    assert_x_open_connection_stringp(
        &mut eval,
        vec![Value::string(":987"), Value::fixnum(42)],
        Value::fixnum(42),
    );
}

#[test]
fn x_open_connection_active_arm_rejects_non_string_display() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("initial-window-system", Value::symbol("x"));
    for invalid in [Value::NIL, Value::fixnum(42), Value::symbol("not-a-string")] {
        assert_x_open_connection_stringp(&mut eval, vec![invalid], invalid);
    }
    assert_x_open_connection_stringp(
        &mut eval,
        vec![Value::string(":987"), Value::fixnum(42)],
        Value::fixnum(42),
    );
}

#[test]
fn x_open_connection_reuses_owned_x11_and_wayland_connections_before_setting_resources() {
    crate::test_utils::init_test_tracing();
    for identity in [
        GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap(),
        GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-7").unwrap(),
        GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::Wayland),
    ] {
        for resources in [None, Some("new resources")] {
            for must_succeed in [Value::NIL, Value::T] {
                let mut eval = x_open_connection_test_context();
                let display = identity.terminal_name().to_owned();
                let state = install_x_open_connection_host(&mut eval, Some(identity.clone()));
                let before = x_open_connection_registry_counts(&eval);
                let mut args = vec![Value::string(&display)];
                // Cover the one-argument startup call and explicit nil XRM.
                if resources.is_some() || !must_succeed.is_nil() {
                    args.push(resources.map(Value::string).unwrap_or(Value::NIL));
                    args.push(must_succeed);
                }
                assert!(
                    builtin_x_open_connection(&mut eval, &args)
                        .unwrap()
                        .is_nil()
                );
                assert_eq!(x_open_connection_registry_counts(&eval), before);
                let state = state.lock().unwrap();
                assert_eq!(state.resources, resources.unwrap_or("original resources"));
                let mut expected = vec![XOpenConnectionHostEvent::Admission(Some(display))];
                if let Some(resources) = resources {
                    expected.push(XOpenConnectionHostEvent::Resources(resources.to_owned()));
                }
                assert_eq!(state.events, expected);
            }
        }
    }
}

#[test]
fn x_open_connection_refuses_missing_host_for_nil_and_true_must_succeed() {
    crate::test_utils::init_test_tracing();
    for must_succeed in [Value::NIL, Value::T] {
        let mut eval = x_open_connection_test_context();
        let before = x_open_connection_registry_counts(&eval);
        assert_x_open_connection_error(
            &mut eval,
            vec![
                Value::string(":987"),
                Value::string("unadmitted resources"),
                must_succeed,
            ],
            "Display :987 can’t be opened",
        );
        assert_eq!(x_open_connection_registry_counts(&eval), before);
    }
}

#[test]
fn x_open_connection_refuses_unavailable_host_without_resource_or_terminal_changes() {
    crate::test_utils::init_test_tracing();
    for must_succeed in [Value::NIL, Value::T] {
        let mut eval = x_open_connection_test_context();
        let state = install_x_open_connection_host(&mut eval, None);
        let before = x_open_connection_registry_counts(&eval);
        assert_x_open_connection_error(
            &mut eval,
            vec![
                Value::string(":42"),
                Value::string("unadmitted resources"),
                must_succeed,
            ],
            "Display :42 can’t be opened",
        );
        assert_eq!(x_open_connection_registry_counts(&eval), before);
        let state = state.lock().unwrap();
        assert_eq!(state.resources, "original resources");
        assert_eq!(
            state.events,
            [XOpenConnectionHostEvent::Admission(Some(":42".to_owned()))]
        );
    }
}

#[test]
fn x_open_connection_masks_foreign_host_reason_for_nil_and_true_must_succeed() {
    crate::test_utils::init_test_tracing();
    for (display, expected) in [
        (":987", "Display :987 can’t be opened"),
        // Neo's empty name selects the hosted default, like GNU pgtk.
        // Explicit X11 empty-name refusal has its own regression below.
        ("bad\0display", "Display bad\0display can’t be opened"),
        (
            "initial_terminal",
            "Display initial_terminal can’t be opened",
        ),
    ] {
        for must_succeed in [Value::NIL, Value::T] {
            let mut eval = x_open_connection_test_context();
            let state = install_x_open_connection_host(
                &mut eval,
                Some(GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap()),
            );
            let before = x_open_connection_registry_counts(&eval);
            assert_x_open_connection_error(
                &mut eval,
                vec![
                    Value::string(display),
                    Value::string("unadmitted resources"),
                    must_succeed,
                ],
                expected,
            );
            assert_eq!(x_open_connection_registry_counts(&eval), before);
            let state = state.lock().unwrap();
            assert_eq!(state.resources, "original resources");
            assert_eq!(
                state.events,
                [XOpenConnectionHostEvent::Admission(Some(
                    display.to_owned()
                ))]
            );
        }
    }
}

#[test]
fn x_open_connection_checks_display_then_xrm_before_requesting_host_admission() {
    crate::test_utils::init_test_tracing();
    let mut eval = x_open_connection_test_context();
    let state = install_x_open_connection_host(
        &mut eval,
        Some(GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap()),
    );
    let before = x_open_connection_registry_counts(&eval);
    for (display, resources, invalid) in [
        // GNU pgtk maps nil DISPLAY to empty before checking its type
        // (src/pgtkfns.c:2140-2143), so XRM is the invalid argument here.
        (Value::NIL, Value::fixnum(42), Value::fixnum(42)),
        (Value::fixnum(41), Value::fixnum(42), Value::fixnum(41)),
        (Value::string(":42"), Value::fixnum(42), Value::fixnum(42)),
    ] {
        assert_x_open_connection_stringp(&mut eval, vec![display, resources, Value::T], invalid);
        assert_eq!(x_open_connection_registry_counts(&eval), before);
        let state = state.lock().unwrap();
        assert!(state.events.is_empty());
        assert_eq!(state.resources, "original resources");
    }
}

#[test]
fn x_open_connection_rejects_xwayland_name_despite_native_display_seed() {
    crate::test_utils::init_test_tracing();
    for must_succeed in [Value::NIL, Value::T] {
        let mut eval = x_open_connection_test_context();
        let state = install_x_open_connection_host(
            &mut eval,
            Some(GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-7").unwrap()),
        );
        // Model conflicting Lisp startup inputs without changing process env.
        // This checks primitive admission, not neo-win's fallback selection.
        eval.set_variable("x-display-name", Value::string("wayland-7"));
        eval.set_variable(
            "process-environment",
            Value::list(vec![Value::string("DISPLAY=:987")]),
        );
        let before = x_open_connection_registry_counts(&eval);
        assert_x_open_connection_error(
            &mut eval,
            vec![Value::string(":987"), Value::NIL, must_succeed],
            "Display :987 can’t be opened",
        );
        assert_eq!(x_open_connection_registry_counts(&eval), before);
        let state = state.lock().unwrap();
        assert_eq!(state.resources, "original resources");
        assert_eq!(
            state.events,
            [XOpenConnectionHostEvent::Admission(Some(":987".to_owned()))]
        );
    }
}

/// A native Wayland launch has no DISPLAY, so the `neo` frontend passes nil
/// to `x-open-connection`. GNU's pgtk arm replaces nil with the empty string
/// (`src/pgtkfns.c:2140-2143`), unlike the X11 arm, which rejects it
/// (`src/xfns.c:7645-7647`).
#[test]
fn x_open_connection_accepts_nil_display_for_the_neo_frontend() {
    crate::test_utils::init_test_tracing();
    for identity in [
        GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap(),
        GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-7").unwrap(),
        GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::Wayland),
    ] {
        for nil_display in [true, false] {
            for resources in [None, Some("new resources")] {
                for must_succeed in [Value::NIL, Value::T] {
                    let mut eval = x_open_connection_test_context();
                    let state = install_x_open_connection_host(&mut eval, Some(identity.clone()));
                    let before = x_open_connection_registry_counts(&eval);
                    let display = if nil_display {
                        Value::NIL
                    } else {
                        Value::string("")
                    };
                    let mut args = vec![display];
                    if resources.is_some() || !must_succeed.is_nil() {
                        args.push(resources.map(Value::string).unwrap_or(Value::NIL));
                        args.push(must_succeed);
                    }
                    assert!(
                        builtin_x_open_connection(&mut eval, &args)
                            .unwrap()
                            .is_nil()
                    );
                    assert_eq!(x_open_connection_registry_counts(&eval), before);
                    let state = state.lock().unwrap();
                    assert_eq!(state.resources, resources.unwrap_or("original resources"));
                    // GNU pgtk opens its empty name as the default display
                    // (src/gtkutil.c:246-250). The host protocol names that
                    // request None; explicit foreign names remain strict.
                    let mut expected = vec![XOpenConnectionHostEvent::Admission(None)];
                    if let Some(resources) = resources {
                        expected.push(XOpenConnectionHostEvent::Resources(resources.to_owned()));
                    }
                    assert_eq!(state.events, expected);
                }
            }
        }
    }
    // Only nil inherits the pgtk empty-name rule; other non-strings stay
    // invalid before admission, even when XRM is also invalid.
    let mut eval = x_open_connection_test_context();
    let state = install_x_open_connection_host(
        &mut eval,
        Some(GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-7").unwrap()),
    );
    let before = x_open_connection_registry_counts(&eval);
    for invalid in [Value::fixnum(42), Value::symbol("not-a-string")] {
        assert_x_open_connection_stringp(&mut eval, vec![invalid, Value::fixnum(43)], invalid);
        assert_eq!(x_open_connection_registry_counts(&eval), before);
    }
    let state = state.lock().unwrap();
    assert!(state.events.is_empty());
    assert_eq!(state.resources, "original resources");
}

#[test]
fn x_open_connection_neo_default_requires_an_owned_host_before_mutation() {
    crate::test_utils::init_test_tracing();
    for nil_display in [true, false] {
        for unavailable_host in [false, true] {
            for must_succeed in [Value::NIL, Value::T] {
                let mut eval = x_open_connection_test_context();
                let state =
                    unavailable_host.then(|| install_x_open_connection_host(&mut eval, None));
                let before = x_open_connection_registry_counts(&eval);
                let display = if nil_display {
                    Value::NIL
                } else {
                    Value::string("")
                };
                assert_x_open_connection_error(
                    &mut eval,
                    vec![display, Value::string("unadmitted resources"), must_succeed],
                    "Display  can’t be opened",
                );
                assert_eq!(x_open_connection_registry_counts(&eval), before);
                if let Some(state) = state {
                    let state = state.lock().unwrap();
                    assert_eq!(state.resources, "original resources");
                    assert_eq!(state.events, [XOpenConnectionHostEvent::Admission(None)]);
                }
            }
        }
    }
}

#[test]
fn x_open_connection_x11_empty_name_is_not_host_default() {
    crate::test_utils::init_test_tracing();
    for must_succeed in [Value::NIL, Value::T] {
        let mut eval = x_open_connection_test_context();
        eval.set_variable("initial-window-system", Value::symbol("x"));
        let state = install_x_open_connection_host(
            &mut eval,
            Some(GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap()),
        );
        let before = x_open_connection_registry_counts(&eval);
        assert_x_open_connection_error(
            &mut eval,
            vec![
                Value::string(""),
                Value::string("unadmitted resources"),
                must_succeed,
            ],
            "Display  can’t be opened",
        );
        assert_eq!(x_open_connection_registry_counts(&eval), before);
        let state = state.lock().unwrap();
        assert_eq!(state.resources, "original resources");
        assert_eq!(
            state.events,
            [XOpenConnectionHostEvent::Admission(Some(String::new()))]
        );
    }
}

// Daemon identity is host-owned. These fixtures exercise only the unit host
// seam, never a native display connection or daemon process startup.
fn x_open_connection_daemon_test_context() -> Context {
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.configure_daemon(None, None);
    assert!(eval.daemon().is_some());
    assert_eq!(
        live_terminal_output_method_for_id(TERMINAL_ID),
        Some(TerminalOutputMethod::Initial)
    );
    eval.set_variable("baud-rate", Value::fixnum(73));
    eval
}

#[derive(Debug, PartialEq, Eq)]
struct XOpenConnectionDaemonTerminalState {
    terminals: Value,
    selected_terminal: Value,
    name: Value,
    parameters: Value,
    output_method: Option<TerminalOutputMethod>,
    frames: Vec<Value>,
    baud_rate: Option<Value>,
    window_system: Option<Value>,
}

fn x_open_connection_daemon_terminal_state(
    eval: &mut Context,
) -> XOpenConnectionDaemonTerminalState {
    XOpenConnectionDaemonTerminalState {
        terminals: builtin_terminal_list(&[]).unwrap(),
        selected_terminal: builtin_selected_terminal(&[]).unwrap(),
        name: builtin_terminal_name(eval, &[terminal_handle_value()]).unwrap(),
        parameters: builtin_terminal_parameters(eval, &[terminal_handle_value()]).unwrap(),
        output_method: live_terminal_output_method_for_id(TERMINAL_ID),
        frames: eval
            .frame_manager()
            .frame_list()
            .into_iter()
            .map(|frame| Value::make_frame(frame.0))
            .collect(),
        baud_rate: eval
            .eval_symbol_by_id(neovm_value::intern::intern("baud-rate"))
            .ok(),
        window_system: eval
            .eval_symbol_by_id(neovm_value::intern::intern("window-system"))
            .ok(),
    }
}

#[test]
fn x_open_connection_daemon_empty_name_is_not_host_default() {
    crate::test_utils::init_test_tracing();
    for must_succeed in [Value::NIL, Value::T] {
        let mut eval = x_open_connection_daemon_test_context();
        let state = install_x_open_connection_host(
            &mut eval,
            Some(GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap()),
        );
        let before = x_open_connection_daemon_terminal_state(&mut eval);
        assert_x_open_connection_error(
            &mut eval,
            vec![
                Value::string(""),
                Value::string("unadmitted daemon resources"),
                must_succeed,
            ],
            "Display  can’t be opened",
        );
        assert_eq!(x_open_connection_daemon_terminal_state(&mut eval), before);
        let state = state.lock().unwrap();
        assert_eq!(state.resources, "original resources");
        assert_eq!(
            state.events,
            [XOpenConnectionHostEvent::Admission(Some(String::new()))]
        );
    }
}

#[test]
fn x_open_connection_daemon_refuses_missing_host_for_nil_and_true_must_succeed() {
    crate::test_utils::init_test_tracing();
    for must_succeed in [Value::NIL, Value::T] {
        let mut eval = x_open_connection_daemon_test_context();
        let before = x_open_connection_daemon_terminal_state(&mut eval);
        assert_x_open_connection_error(
            &mut eval,
            vec![
                Value::string(":987"),
                Value::string("unadmitted daemon resources"),
                must_succeed,
            ],
            "Display :987 can’t be opened",
        );
        assert_eq!(x_open_connection_daemon_terminal_state(&mut eval), before);
    }
}

#[test]
fn x_open_connection_daemon_refuses_unavailable_host_without_mutation() {
    crate::test_utils::init_test_tracing();
    for must_succeed in [Value::NIL, Value::T] {
        let mut eval = x_open_connection_daemon_test_context();
        let state = install_x_open_connection_host(&mut eval, None);
        let before = x_open_connection_daemon_terminal_state(&mut eval);
        assert_x_open_connection_error(
            &mut eval,
            vec![
                Value::string(":42"),
                Value::string("unadmitted daemon resources"),
                must_succeed,
            ],
            "Display :42 can’t be opened",
        );
        assert_eq!(x_open_connection_daemon_terminal_state(&mut eval), before);
        let state = state.lock().unwrap();
        assert_eq!(state.resources, "original resources");
        // The refusal stands without asking anyone to open a connection: no
        // establisher is installed, and a host alone does not open one.
        assert_eq!(
            state.events,
            [XOpenConnectionHostEvent::Admission(Some(":42".to_owned()))]
        );
    }
}

#[test]
fn x_open_connection_daemon_masks_foreign_reason_without_mutating_live_terminal() {
    crate::test_utils::init_test_tracing();
    for must_succeed in [Value::NIL, Value::T] {
        let mut eval = x_open_connection_daemon_test_context();
        let state = install_x_open_connection_host(
            &mut eval,
            Some(GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap()),
        );
        // Establish a model-owned graphical terminal before refusing another
        // name, so this also detects accidental reinitialization of a live one.
        assert!(
            builtin_x_open_connection(&mut eval, &[Value::string(":42")])
                .unwrap()
                .is_nil()
        );
        assert_eq!(
            live_terminal_output_method_for_id(TERMINAL_ID),
            Some(TerminalOutputMethod::WindowSystem)
        );
        eval.set_variable("baud-rate", Value::fixnum(73));
        builtin_set_terminal_parameter(
            &mut eval,
            &[
                terminal_handle_value(),
                Value::symbol("x-open-daemon-sentinel"),
                Value::fixnum(91),
            ],
        )
        .unwrap();
        state.lock().unwrap().events.clear();
        let before = x_open_connection_daemon_terminal_state(&mut eval);
        assert_x_open_connection_error(
            &mut eval,
            vec![
                Value::string(":987"),
                Value::string("unadmitted daemon resources"),
                must_succeed,
            ],
            "Display :987 can’t be opened",
        );
        assert_eq!(x_open_connection_daemon_terminal_state(&mut eval), before);
        let state = state.lock().unwrap();
        assert_eq!(state.resources, "original resources");
        assert_eq!(
            state.events,
            [XOpenConnectionHostEvent::Admission(Some(":987".to_owned()))]
        );
    }
}

#[test]
fn x_open_connection_daemon_checks_display_then_xrm_before_admission() {
    crate::test_utils::init_test_tracing();
    for must_succeed in [Value::NIL, Value::T] {
        let mut eval = x_open_connection_daemon_test_context();
        let state = install_x_open_connection_host(
            &mut eval,
            Some(GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap()),
        );
        let before = x_open_connection_daemon_terminal_state(&mut eval);
        for (display, resources, invalid) in [
            (Value::NIL, Value::fixnum(42), Value::NIL),
            (Value::fixnum(41), Value::fixnum(42), Value::fixnum(41)),
            (Value::string(":987"), Value::fixnum(42), Value::fixnum(42)),
        ] {
            assert_x_open_connection_stringp(
                &mut eval,
                vec![display, resources, must_succeed],
                invalid,
            );
            assert_eq!(x_open_connection_daemon_terminal_state(&mut eval), before);
            let state = state.lock().unwrap();
            assert!(state.events.is_empty());
            assert_eq!(state.resources, "original resources");
        }
    }
}

#[test]
fn x_open_connection_daemon_admits_owner_before_resources_and_preserves_reopen_state() {
    crate::test_utils::init_test_tracing();
    for identity in [
        GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap(),
        GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::Wayland),
    ] {
        for resources in [None, Some("new daemon resources")] {
            for must_succeed in [Value::NIL, Value::T] {
                let mut eval = x_open_connection_daemon_test_context();
                let display = identity.terminal_name().to_owned();
                let state = install_x_open_connection_host(&mut eval, Some(identity.clone()));
                let before_counts = x_open_connection_registry_counts(&eval);
                let mut args = vec![Value::string(&display)];
                if resources.is_some() || !must_succeed.is_nil() {
                    args.push(resources.map(Value::string).unwrap_or(Value::NIL));
                    args.push(must_succeed);
                }
                assert!(
                    builtin_x_open_connection(&mut eval, &args)
                        .unwrap()
                        .is_nil()
                );
                assert_eq!(x_open_connection_registry_counts(&eval), before_counts);
                assert_eq!(
                    live_terminal_output_method_for_id(TERMINAL_ID),
                    Some(TerminalOutputMethod::WindowSystem)
                );
                assert_eq!(
                    builtin_terminal_name(&mut eval, &[terminal_handle_value()]).unwrap(),
                    Value::string(&display)
                );
                {
                    let state = state.lock().unwrap();
                    assert_eq!(state.resources, resources.unwrap_or("original resources"));
                    let mut expected =
                        vec![XOpenConnectionHostEvent::Admission(Some(display.clone()))];
                    if let Some(resources) = resources {
                        expected.push(XOpenConnectionHostEvent::Resources(resources.to_owned()));
                    }
                    assert_eq!(state.events, expected);
                }
                eval.set_variable("baud-rate", Value::fixnum(73));
                builtin_set_terminal_parameter(
                    &mut eval,
                    &[
                        terminal_handle_value(),
                        Value::symbol("x-open-daemon-sentinel"),
                        Value::fixnum(91),
                    ],
                )
                .unwrap();
                state.lock().unwrap().events.clear();
                let before_reopen = x_open_connection_daemon_terminal_state(&mut eval);
                assert!(
                    builtin_x_open_connection(
                        &mut eval,
                        &[Value::string(&display), Value::NIL, must_succeed],
                    )
                    .unwrap()
                    .is_nil()
                );
                assert_eq!(
                    x_open_connection_daemon_terminal_state(&mut eval),
                    before_reopen
                );
                let state = state.lock().unwrap();
                assert_eq!(state.resources, resources.unwrap_or("original resources"));
                assert_eq!(
                    state.events,
                    [XOpenConnectionHostEvent::Admission(Some(display))]
                );
            }
        }
    }
}

#[test]
fn x_open_connection_daemon_preserves_general_helper_errors() {
    crate::test_utils::init_test_tracing();
    for case in 0..3 {
        let mut eval = x_open_connection_daemon_test_context();
        let state = match case {
            0 => None,
            1 => Some(install_x_open_connection_host(&mut eval, None)),
            _ => Some(install_x_open_connection_host(
                &mut eval,
                Some(GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap()),
            )),
        };
        let before = x_open_connection_daemon_terminal_state(&mut eval);
        match ensure_daemon_graphical_connection(&mut eval, Some(Value::string(":987"))).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                let expected = if case == 2 {
                    "private native connection refusal; do not expose to Lisp"
                } else {
                    "Graphical frames require a display-connected Neomacs daemon; use a TTY client"
                };
                assert_eq!(sig.data, vec![Value::string(expected)]);
            }
            other => panic!("expected unchanged daemon helper error, got {other:?}"),
        }
        assert_eq!(x_open_connection_daemon_terminal_state(&mut eval), before);
        if let Some(state) = state {
            let state = state.lock().unwrap();
            assert_eq!(state.resources, "original resources");
            // No establisher is installed, so no case asks anyone to open a
            // connection: the host is consulted and the refusal stands.
            assert_eq!(
                state.events,
                [XOpenConnectionHostEvent::Admission(Some(":987".to_owned()))]
            );
        }
    }
    let mut eval = x_open_connection_daemon_test_context();
    let state = install_x_open_connection_host(&mut eval, None);
    match ensure_daemon_graphical_connection(&mut eval, Some(Value::fixnum(42))).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(42)]);
        }
        other => panic!("expected unchanged helper stringp error, got {other:?}"),
    }
    assert!(state.lock().unwrap().events.is_empty());
}

/// A daemon started without a display can acquire one afterwards.
///
/// A compositor hosted in the same process boots after Emacs starts, so its
/// display exists only once the first graphical frame is asked for. The
/// establisher opens the connection then and its installation installs the
/// host that takes over; without an establisher the refusal stands, which is
/// what `x_open_connection_daemon_refuses_unavailable_host_without_mutation`
/// pins.
#[test]
fn daemon_admits_a_display_that_appears_after_startup() {
    crate::test_utils::init_test_tracing();
    let mut eval = x_open_connection_daemon_test_context();
    let Ok(late) =
        GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-ewm-headless")
    else {
        panic!("display name should be valid");
    };
    // A daemon runs unhosted until a connection arrives, so only the
    // establisher is installed; the admission path has no host to ask.
    let state = install_late_connection_establisher(&mut eval, late);
    assert!(!eval.has_hosted_display_session());

    let request = || Some(Value::string("wayland-ewm-headless"));

    // No startup connection: the path that refuses until the establisher opens
    // one. There is no host yet, so the admission path does not reach one.
    match ensure_daemon_graphical_connection(&mut eval, request()).kinded() {
        Ok(_) => {}
        other => panic!("a display that appeared after startup must be admissible, got {other:?}"),
    }

    // The installation installed the host that owns the connection, so a second
    // request is admitted by the ordinary host path with no second open.
    assert!(eval.has_hosted_display_session());
    match ensure_daemon_graphical_connection(&mut eval, request()).kinded() {
        Ok(_) => {}
        other => panic!("the installed host must admit the connection it owns, got {other:?}"),
    }

    let events = state.lock().unwrap().events.clone();
    assert_eq!(
        events,
        [
            XOpenConnectionHostEvent::OpenGraphicalConnection(Some(
                "wayland-ewm-headless".to_owned()
            )),
            XOpenConnectionHostEvent::Install,
            XOpenConnectionHostEvent::Admission(Some("wayland-ewm-headless".to_owned())),
        ]
    );
}

#[test]
fn late_establisher_rejects_noop_install_and_allows_retry_after_refused_display() {
    crate::test_utils::init_test_tracing();

    // 1. An establisher whose install callback fails to install a DisplayHost
    //    must error and exhaust the slot rather than admitting without a host.
    let mut eval = x_open_connection_daemon_test_context();
    struct NoopInstallEstablisher {
        identity: GraphicalDisplayIdentity,
    }
    impl GraphicalConnectionEstablisher for NoopInstallEstablisher {
        fn open(
            &mut self,
            _display: Option<&str>,
        ) -> Result<Option<OpenedGraphicalConnection>, String> {
            Ok(Some(OpenedGraphicalConnection {
                identity: self.identity.clone(),
                install: Box::new(|_eval| Ok(())),
            }))
        }
    }
    let late = GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-noop").unwrap();
    eval.set_graphical_connection_establisher(Box::new(NoopInstallEstablisher {
        identity: late.clone(),
    }));
    let err = ensure_daemon_graphical_connection(&mut eval, Some(Value::string("wayland-noop")));
    assert!(err.is_err(), "noop install must not admit a connection");
    assert!(!eval.has_hosted_display_session());
    drop(eval);

    // 2. A refused display name keeps the establisher Available so a later
    //    valid request succeeds without losing the slot.
    let mut eval = x_open_connection_daemon_test_context();
    struct ValidatingEstablisher {
        identity: GraphicalDisplayIdentity,
        state: Arc<Mutex<XOpenConnectionHostState>>,
    }
    impl GraphicalConnectionEstablisher for ValidatingEstablisher {
        fn open(
            &mut self,
            display: Option<&str>,
        ) -> Result<Option<OpenedGraphicalConnection>, String> {
            if display != Some("wayland-real") {
                return Err(format!("mismatched display {display:?}"));
            }
            let identity = self.identity.clone();
            let install_identity = self.identity.clone();
            let state = Arc::clone(&self.state);
            Ok(Some(OpenedGraphicalConnection {
                identity,
                install: Box::new(move |eval| {
                    eval.set_display_host(Box::new(XOpenConnectionDisplayHost {
                        identity: Some(install_identity),
                        state: Arc::clone(&state),
                    }));
                    Ok(())
                }),
            }))
        }
    }
    let real = GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-real").unwrap();
    let state = Arc::new(Mutex::new(XOpenConnectionHostState {
        events: Vec::new(),
        resources: "original resources".to_owned(),
    }));
    eval.set_graphical_connection_establisher(Box::new(ValidatingEstablisher {
        identity: real,
        state,
    }));
    assert!(
        ensure_daemon_graphical_connection(&mut eval, Some(Value::string("wayland-99"))).is_err()
    );
    assert!(!eval.has_hosted_display_session());
    assert!(
        ensure_daemon_graphical_connection(&mut eval, Some(Value::string("wayland-real"))).is_ok()
    );
    assert!(eval.has_hosted_display_session());
}

#[test]
fn x_list_fonts_validates_query_arguments_on_x_display() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("initial-window-system", Value::symbol("x"));

    for (args, predicate, invalid) in [
        (vec![Value::NIL], "stringp", Value::NIL),
        (
            vec![
                Value::string("*"),
                Value::NIL,
                Value::NIL,
                Value::fixnum(-1),
            ],
            "wholenump",
            Value::fixnum(-1),
        ),
        (
            vec![
                Value::string("*"),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::symbol("invalid-width"),
            ],
            "fixnump",
            Value::symbol("invalid-width"),
        ),
    ] {
        match builtin_x_list_fonts(&mut eval, &args).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(sig.data, vec![Value::symbol(predicate), invalid]);
            }
            other => panic!("expected {predicate} argument error, got {other:?}"),
        }
    }
}

#[test]
fn x_window_system_resource_queries_return_nil() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("initial-window-system", Value::symbol("x"));

    assert!(
        builtin_x_get_resource(
            &mut eval,
            &[Value::string("geometry"), Value::string("Geometry")]
        )
        .unwrap()
        .is_nil()
    );
    assert!(
        builtin_x_list_fonts(&mut eval, &[Value::string("*")])
            .unwrap()
            .is_nil()
    );
}

#[test]
fn x_open_connection_arity_errors() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let x_open_none = builtin_x_open_connection(&mut eval, &[]);
    let x_open_four = builtin_x_open_connection(
        &mut eval,
        &[
            Value::string("foo"),
            Value::string("xrm"),
            Value::T,
            Value::NIL,
        ],
    );
    assert!(x_open_none.is_err());
    assert!(x_open_four.is_err());
    match x_open_none.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-number-of-arguments");
        }
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match x_open_four.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-number-of-arguments");
        }
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn x_open_connection_publishes_gnu_window_identity_for_x11_and_wayland() {
    crate::test_utils::init_test_tracing();

    struct IdentityRecordingHost {
        identity: GraphicalDisplayIdentity,
        recorded: Arc<Mutex<Vec<(String, String)>>>,
    }

    impl DisplayHost for IdentityRecordingHost {
        fn graphical_connection_identity(
            &self,
            display: Option<&str>,
        ) -> Result<Option<GraphicalDisplayIdentity>, String> {
            if display.is_some_and(|d| d != self.identity.terminal_name()) {
                return Err("refused".to_owned());
            }
            Ok(Some(self.identity.clone()))
        }

        fn set_gui_window_identity(&mut self, instance: &str, class: &str) {
            self.recorded
                .lock()
                .unwrap()
                .push((instance.to_owned(), class.to_owned()));
        }

        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
    }

    // X11 validates `x-resource-name` via GNU `validate_x_resource_name`
    // (`src/xfns.c:7651`, `src/frame.c:6179-6242`).
    for (raw_name, expected_instance) in [
        (Some("scratch-emacs"), "scratch-emacs"),
        (Some("my.dot*name"), "my_dot_name"),
        (Some("..."), "emacs"),
        (Some(""), ""),
        (None, "emacs"),
    ] {
        let mut eval = x_open_connection_test_context();
        if let Some(name) = raw_name {
            eval.set_variable("x-resource-name", Value::string(name));
        } else {
            eval.set_variable("x-resource-name", Value::NIL);
        }
        let recorded = Arc::new(Mutex::new(Vec::new()));
        eval.set_display_host(Box::new(IdentityRecordingHost {
            identity: GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap(),
            recorded: Arc::clone(&recorded),
        }));
        assert!(
            builtin_x_open_connection(&mut eval, &[Value::string(":42")])
                .unwrap()
                .is_nil()
        );
        assert_eq!(
            recorded.lock().unwrap().as_slice(),
            &[(expected_instance.to_owned(), "Emacs".to_owned())]
        );
        assert_eq!(
            display_string_text(&eval.eval_str("x-resource-name").unwrap()).as_deref(),
            Some(expected_instance)
        );
    }

    // Wayland / PGTK passes `x-resource-name` directly without replacing dots
    // (GNU `src/pgtkfns.c:2145`), preserving reverse-DNS `app_id` values.
    for raw_name in ["scratch-emacs", "org.example.scratch"] {
        let mut eval = x_open_connection_test_context();
        eval.set_variable("x-resource-name", Value::string(raw_name));
        eval.set_variable("x-resource-class", Value::string("CustomClass"));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        eval.set_display_host(Box::new(IdentityRecordingHost {
            identity: GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-7")
                .unwrap(),
            recorded: Arc::clone(&recorded),
        }));
        assert!(
            builtin_x_open_connection(&mut eval, &[Value::string("wayland-7")])
                .unwrap()
                .is_nil()
        );
        assert_eq!(
            recorded.lock().unwrap().as_slice(),
            &[(raw_name.to_owned(), "CustomClass".to_owned())]
        );
        assert_eq!(
            display_string_text(&eval.eval_str("x-resource-name").unwrap()).as_deref(),
            Some(raw_name)
        );
    }
}

#[test]
fn x_open_connection_windows_strips_exe_from_invocation_and_resource_name() {
    crate::test_utils::init_test_tracing();

    struct IdentityRecordingHost {
        identity: GraphicalDisplayIdentity,
        recorded: Arc<Mutex<Vec<(String, String)>>>,
    }

    impl DisplayHost for IdentityRecordingHost {
        fn graphical_connection_identity(
            &self,
            display: Option<&str>,
        ) -> Result<Option<GraphicalDisplayIdentity>, String> {
            if display.is_some_and(|d| d != self.identity.terminal_name()) {
                return Err("refused".to_owned());
            }
            Ok(Some(self.identity.clone()))
        }

        fn set_gui_window_identity(&mut self, instance: &str, class: &str) {
            self.recorded
                .lock()
                .unwrap()
                .push((instance.to_owned(), class.to_owned()));
        }

        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
    }

    // GNU `src/w32fns.c:7205-7216` (`Fx_open_connection`): strip from the last
    // '.' onward from `invocation-name` (removing `.exe`), derive default
    // `x-resource-name` from the stripped name (never `"neomacs-exe"`), and
    // run `validate_x_resource_name()`.
    for (
        initial_invocation,
        initial_x_resource_name,
        expected_invocation,
        expected_resource_name,
    ) in [
        // Direct open with nil x-resource-name
        ("neomacs.exe", None, "neomacs", "neomacs"),
        // neo-win.el pre-populated x-resource-name with "[.*]" -> "-"
        ("neomacs.exe", Some("neomacs-exe"), "neomacs", "neomacs"),
        ("NEOMACS.EXE", Some("NEOMACS-EXE"), "NEOMACS", "NEOMACS"),
        // Versioned executable: strrchr strips only ".exe", then
        // validate_x_resource_name turns remaining dots into '_'.
        (
            "neomacs-0.0.22.exe",
            Some("neomacs-0-0-22-exe"),
            "neomacs-0.0.22",
            "neomacs-0_0_22",
        ),
        // Explicit -name custom is preserved and validated.
        ("neomacs.exe", Some("custom"), "neomacs", "custom"),
        ("neomacs.exe", Some("my.app"), "neomacs", "my_app"),
        // Already stripped invocation-name stays unchanged.
        ("neomacs", Some("neomacs"), "neomacs", "neomacs"),
    ] {
        let mut eval = x_open_connection_test_context();
        eval.set_variable("invocation-name", Value::string(initial_invocation));
        if let Some(name) = initial_x_resource_name {
            eval.set_variable("x-resource-name", Value::string(name));
        } else {
            eval.set_variable("x-resource-name", Value::NIL);
        }
        let recorded = Arc::new(Mutex::new(Vec::new()));
        eval.set_display_host(Box::new(IdentityRecordingHost {
            identity: GraphicalDisplayIdentity::named(GraphicalBackend::Windows, "w32").unwrap(),
            recorded: Arc::clone(&recorded),
        }));
        assert!(
            builtin_x_open_connection(&mut eval, &[Value::string("w32")])
                .unwrap()
                .is_nil()
        );
        assert_eq!(
            display_string_text(&eval.eval_str("invocation-name").unwrap()).as_deref(),
            Some(expected_invocation),
            "invocation-name for ({initial_invocation:?}, {initial_x_resource_name:?})"
        );
        assert_eq!(
            display_string_text(&eval.eval_str("x-resource-name").unwrap()).as_deref(),
            Some(expected_resource_name),
            "x-resource-name for ({initial_invocation:?}, {initial_x_resource_name:?})"
        );
        assert_eq!(
            display_string_text(&eval.eval_str("x-resource-class").unwrap()).as_deref(),
            Some("Emacs")
        );
        assert_eq!(
            recorded.lock().unwrap().as_slice(),
            &[(expected_resource_name.to_owned(), "Emacs".to_owned())]
        );
    }
}

#[test]
fn x_open_connection_initializes_system_key_alist_for_x11_only() {
    crate::test_utils::init_test_tracing();

    // X11 calls `vendor-specific-keysyms` (when fbound) and stores its return
    // value in the graphical terminal's (`TERMINAL_ID`) `system-key-alist`,
    // matching GNU `x_term_init` (`src/xterm.c:30888-30907`), without touching
    // other terminals' kboards.
    {
        let mut eval = x_open_connection_test_context();
        eval.eval_str(
            r#"(progn
                 (defvar test-vendor-arg nil)
                 (fset 'vendor-specific-keysyms
                       (lambda (vendor)
                         (setq test-vendor-arg vendor)
                         '((65280 . remove)))))"#,
        )
        .unwrap();
        let _state = install_x_open_connection_host(
            &mut eval,
            Some(GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap()),
        );
        assert!(
            builtin_x_open_connection(&mut eval, &[Value::string(":42")])
                .unwrap()
                .is_nil()
        );
        assert!(
            eval.eval_str("(stringp test-vendor-arg)")
                .unwrap()
                .is_truthy()
        );
        assert_eq!(
            eval.eval_str("(equal system-key-alist '((65280 . remove)))")
                .unwrap(),
            Value::T
        );
        if eval
            .keyboard_forwarder(neovm_value::forward::KeyboardVariable::SystemKeyAlist)
            .is_some()
        {
            let x11_kb = eval.terminal_kboard(TERMINAL_ID);
            let other_kb = eval.terminal_kboard(TERMINAL_ID + 1);
            assert!(
                eval.kvar(
                    x11_kb,
                    neovm_value::forward::KeyboardVariable::SystemKeyAlist
                )
                .unwrap()
                .is_cons()
            );
            assert!(
                eval.kvar(
                    other_kb,
                    neovm_value::forward::KeyboardVariable::SystemKeyAlist
                )
                .unwrap()
                .is_nil()
            );
        }

        // Reopening the same X11 display shares the live keyboard and must not
        // rerun `vendor-specific-keysyms` or overwrite user overrides (GNU
        // `src/xterm.c:30882-30907`).
        eval.eval_str(
            r#"(progn
                 (setq system-key-alist '((65280 . user-remove)))
                 (fset 'vendor-specific-keysyms
                       (lambda (_vendor) '((65280 . overwritten)))))"#,
        )
        .unwrap();
        assert!(
            builtin_x_open_connection(&mut eval, &[Value::string(":42")])
                .unwrap()
                .is_nil()
        );
        assert_eq!(
            eval.eval_str("(equal system-key-alist '((65280 . user-remove)))")
                .unwrap(),
            Value::T
        );
    }

    // An error inside `vendor-specific-keysyms` on a fresh X11 keyboard is
    // muted to nil (like GNU `safe_calln`) and does not fail `x-open-connection`.
    {
        let mut eval = x_open_connection_test_context();
        eval.eval_str(
            r#"(fset 'vendor-specific-keysyms (lambda (_vendor) (signal 'error '("boom"))))"#,
        )
        .unwrap();
        let _state = install_x_open_connection_host(
            &mut eval,
            Some(GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap()),
        );
        assert!(
            builtin_x_open_connection(&mut eval, &[Value::string(":42")])
                .unwrap()
                .is_nil()
        );
        assert!(eval.eval_str("system-key-alist").unwrap().is_nil());
    }

    // Wayland, Windows, and macOS do not call `vendor-specific-keysyms` and
    // leave `system-key-alist` untouched.
    for (backend, display_name) in [
        (GraphicalBackend::Wayland, "wayland-7"),
        (GraphicalBackend::Windows, "w32"),
        (GraphicalBackend::Cocoa, "macmini.local"),
    ] {
        let mut eval = x_open_connection_test_context();
        eval.eval_str(
            r#"(fset 'vendor-specific-keysyms
                     (lambda (_vendor)
                       '((65280 . should-not-be-called))))"#,
        )
        .unwrap();
        let _state = install_x_open_connection_host(
            &mut eval,
            Some(GraphicalDisplayIdentity::named(backend, display_name).unwrap()),
        );
        assert!(
            builtin_x_open_connection(&mut eval, &[Value::string(display_name)])
                .unwrap()
                .is_nil()
        );
        assert!(
            eval.eval_str("system-key-alist").unwrap().is_nil(),
            "{backend:?} must not populate system-key-alist"
        );
    }
}

#[test]
fn x_close_connection_argument_shape_errors() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let x_nil = builtin_x_close_connection(&mut eval, &[Value::NIL]);
    let x_int = builtin_x_close_connection(&mut eval, &[Value::fixnum(1)]);
    let x_str = builtin_x_close_connection(&mut eval, &[Value::string("")]);
    let x_raw = builtin_x_close_connection(
        &mut eval,
        &[Value::heap_string(
            neovm_value::heap_types::LispString::from_unibyte(vec![0xFF]),
        )],
    );
    let x_term = builtin_x_close_connection(&mut eval, &[terminal_handle_value()]);
    let x_close_none = builtin_x_close_connection(&mut eval, &[]);
    let x_close_two = builtin_x_close_connection(&mut eval, &[Value::string("foo"), Value::NIL]);
    assert!(x_nil.is_err());
    assert!(x_int.is_err());
    assert!(x_str.is_err());
    assert!(x_raw.is_err());
    assert!(x_close_none.is_err());
    assert!(x_close_two.is_err());
    match x_close_none.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-number-of-arguments");
        }
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match x_close_two.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-number-of-arguments");
        }
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match x_term.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Terminal 0 is not an X display")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn eval_x_close_connection_live_frame_uses_window_system_error() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;

    let result = builtin_x_close_connection(&mut eval, &[Value::make_frame(frame_id)]);
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn tty_menu_navigation_command_domain_matches_gnu_symbols() {
    assert_eq!(
        TtyMenuNavigationCommand::from_symbol_name("tty-menu-next-item"),
        Some(TtyMenuNavigationCommand::TtyMenuNextItem)
    );
    assert_eq!(
        TtyMenuNavigationCommand::from_symbol_name("tty-menu-prev-item"),
        Some(TtyMenuNavigationCommand::TtyMenuPrevItem)
    );
    assert_eq!(
        TtyMenuNavigationCommand::from_symbol_name("tty-menu-next-menu"),
        Some(TtyMenuNavigationCommand::TtyMenuNextMenu)
    );
    assert_eq!(
        TtyMenuNavigationCommand::from_symbol_name("tty-menu-prev-menu"),
        Some(TtyMenuNavigationCommand::TtyMenuPrevMenu)
    );
    assert_eq!(
        TtyMenuNavigationCommand::from_symbol_name("tty-menu-select"),
        Some(TtyMenuNavigationCommand::TtyMenuSelect)
    );
    assert_eq!(
        TtyMenuNavigationCommand::from_symbol_name("tty-menu-exit"),
        Some(TtyMenuNavigationCommand::TtyMenuExit)
    );
    assert_eq!(
        TtyMenuNavigationCommand::from_symbol_name("keyboard-quit"),
        Some(TtyMenuNavigationCommand::KeyboardQuit)
    );
    assert_eq!(
        TtyMenuNavigationCommand::from_symbol_name("keyboard-escape-quit"),
        Some(TtyMenuNavigationCommand::KeyboardEscapeQuit)
    );
    assert_eq!(
        TtyMenuNavigationCommand::from_symbol_name("menu-bar-open"),
        None
    );
    assert_eq!(
        <&'static str>::from(TtyMenuNavigationCommand::TtyMenuNextItem),
        "tty-menu-next-item"
    );
}

#[test]
fn window_system_kind_domain_matches_gnu_and_neomacs_symbols() {
    assert_eq!(
        WindowSystemKind::from_symbol_name("x"),
        Some(WindowSystemKind::X)
    );
    assert_eq!(
        WindowSystemKind::from_symbol_name("w32"),
        Some(WindowSystemKind::W32)
    );
    assert_eq!(
        WindowSystemKind::from_symbol_name("pc"),
        Some(WindowSystemKind::Pc)
    );
    assert_eq!(
        WindowSystemKind::from_symbol_name("ns"),
        Some(WindowSystemKind::Ns)
    );
    assert_eq!(
        WindowSystemKind::from_symbol_name("pgtk"),
        Some(WindowSystemKind::Pgtk)
    );
    assert_eq!(
        WindowSystemKind::from_symbol_name("haiku"),
        Some(WindowSystemKind::Haiku)
    );
    assert_eq!(
        WindowSystemKind::from_symbol_name("android"),
        Some(WindowSystemKind::Android)
    );
    assert_eq!(
        WindowSystemKind::from_symbol_name(gui_window_system_symbol()),
        Some(WindowSystemKind::Neo)
    );
    assert_eq!(WindowSystemKind::from_symbol_name("tty"), None);
    assert_eq!(<&'static str>::from(WindowSystemKind::Pgtk), "pgtk");
    assert!(WindowSystemKind::Neo.is_neomacs_gui_compatible());
    assert!(WindowSystemKind::X.is_neomacs_gui_compatible());
    assert!(!WindowSystemKind::W32.is_neomacs_gui_compatible());
    assert!(WindowSystemKind::Android.supports_selections());
    assert!(!WindowSystemKind::Pc.supports_selections());
}

#[cfg(not(windows))]
#[test]
fn x_display_pixel_size_errors_match_batch_shapes() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let width_none = builtin_x_display_pixel_width(&mut eval, &[]);
    let width_int = builtin_x_display_pixel_width(&mut eval, &[Value::fixnum(1)]);
    let width_str = builtin_x_display_pixel_width(&mut eval, &[Value::string("")]);
    let width_term = builtin_x_display_pixel_width(&mut eval, &[terminal_handle_value()]);
    let height_none = builtin_x_display_pixel_height(&mut eval, &[]);
    let height_int = builtin_x_display_pixel_height(&mut eval, &[Value::fixnum(1)]);
    let height_str = builtin_x_display_pixel_height(&mut eval, &[Value::string("")]);
    let height_term = builtin_x_display_pixel_height(&mut eval, &[terminal_handle_value()]);
    assert!(width_none.is_err());
    assert!(width_int.is_err());
    assert!(width_str.is_err());
    assert!(height_none.is_err());
    assert!(height_int.is_err());
    assert!(height_str.is_err());
    match width_term.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Terminal 0 is not an X display")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match height_term.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Terminal 0 is not an X display")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn x_backspace_delete_keys_p_accepts_a_live_x11_frame() {
    use crate::window::{DisplayFrameExt, FrameDisplayIdentity};

    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame");
    frame.set_window_system(Some(Value::symbol("x")));
    frame.set_display_identity(FrameDisplayIdentity::Graphical(
        GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap(),
    ));

    // Startup's normal-erase-is-backspace setup calls this through the X arm.
    // The synthetic display has no server, so the auxiliary query falls back
    // to the standard keyboard instead of failing startup.
    assert_eq!(
        builtin_x_backspace_delete_keys_p_eval(&mut eval, &[Value::make_frame(frame_id.0)],)
            .unwrap(),
        Value::T
    );
}

#[test]
fn x_missing_optional_display_queries_match_batch_no_x_shapes() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let term = terminal_handle_value();
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;

    type EvalXQuery = fn(&mut neovm_eval::emacs_core::eval::Context, &[Value]) -> EvalResult;
    let queries: &[EvalXQuery] = &[
        #[cfg(not(windows))]
        builtin_x_display_backing_store,
        #[cfg(not(windows))]
        builtin_x_display_color_cells,
        #[cfg(not(windows))]
        builtin_x_display_mm_height,
        #[cfg(not(windows))]
        builtin_x_display_mm_width,
        builtin_x_display_monitor_attributes_list,
        #[cfg(not(windows))]
        builtin_x_display_planes,
        #[cfg(not(windows))]
        builtin_x_display_save_under,
        #[cfg(not(windows))]
        builtin_x_display_screens,
        #[cfg(not(windows))]
        builtin_x_display_visual_class,
        builtin_x_server_input_extension_version,
        #[cfg(not(windows))]
        builtin_x_server_vendor,
    ];
    for &eval_query in queries {
        match eval_query(&mut eval, &[]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("X windows are not in use or not initialized")]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }

        match eval_query(&mut eval, &[term]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                // Terminal ID may vary; just check the message pattern.
                let msg = sig.data[0].as_utf8_str().unwrap_or_default();
                assert!(
                    msg.contains("is not an X display") || msg.contains("X windows are not in use"),
                    "expected terminal error, got: {msg}"
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }

        match eval_query(&mut eval, &[Value::string("x")]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                let actual_msg = sig.data[0].as_utf8_str().map(String::from);
                assert_eq!(
                    actual_msg.as_deref(),
                    Some("Display x can\u{2019}t be opened"),
                    "full data={:?}",
                    sig.data
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }

        match eval_query(&mut eval, &[Value::fixnum(1)]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(
                    sig.data,
                    vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
                );
            }
            other => panic!("expected wrong-type-argument signal, got {other:?}"),
        }

        match eval_query(&mut eval, &[Value::make_frame(frame_id)]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("Window system frame should be used")]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }
}

#[test]
fn x_gui_display_queries_accept_nil_and_live_frames_when_x_is_active() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = Value::make_frame(frame_id.0);
    eval.set_variable("initial-window-system", Value::NIL);
    eval.set_variable("window-system", Value::symbol(gui_window_system_symbol()));
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));

    assert_eq!(
        builtin_x_display_grayscale_p(&mut eval, &[]).unwrap(),
        Value::T
    );
    assert_eq!(
        builtin_x_display_grayscale_p(&mut eval, &[frame]).unwrap(),
        Value::T
    );
    #[cfg(windows)]
    {
        let caps = w32_server::query_active_color_caps();
        assert_eq!(
            builtin_x_display_color_cells(&mut eval, &[Value::NIL]).unwrap(),
            Value::fixnum(caps.color_cells())
        );
        assert_eq!(
            builtin_x_display_color_cells(&mut eval, &[frame]).unwrap(),
            Value::fixnum(caps.color_cells())
        );
        assert_eq!(
            builtin_x_display_planes(&mut eval, &[Value::NIL]).unwrap(),
            Value::fixnum(caps.total_planes())
        );
        assert_eq!(
            builtin_x_display_planes(&mut eval, &[frame]).unwrap(),
            Value::fixnum(caps.total_planes())
        );
        let expected_visual = caps.visual_class().map_or(Value::NIL, Value::symbol);
        assert_eq!(
            builtin_x_display_visual_class(&mut eval, &[Value::NIL]).unwrap(),
            expected_visual
        );
        assert_eq!(
            builtin_x_display_visual_class(&mut eval, &[frame]).unwrap(),
            expected_visual
        );
    }
    #[cfg(not(windows))]
    {
        assert_eq!(
            builtin_x_display_color_cells(&mut eval, &[Value::NIL]).unwrap(),
            Value::fixnum(16_777_216)
        );
        assert_eq!(
            builtin_x_display_color_cells(&mut eval, &[frame]).unwrap(),
            Value::fixnum(16_777_216)
        );
        assert_eq!(
            builtin_x_display_planes(&mut eval, &[Value::NIL]).unwrap(),
            Value::fixnum(24)
        );
        assert_eq!(
            builtin_x_display_planes(&mut eval, &[frame]).unwrap(),
            Value::fixnum(24)
        );
        assert_eq!(
            builtin_x_display_visual_class(&mut eval, &[Value::NIL]).unwrap(),
            Value::symbol("true-color")
        );
        assert_eq!(
            builtin_x_display_visual_class(&mut eval, &[frame]).unwrap(),
            Value::symbol("true-color")
        );
    }
}

#[test]
fn x_display_set_last_user_time_batch_semantics() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());

    match builtin_x_display_set_last_user_time(&mut eval, &[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("X windows are not in use or not initialized")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    match builtin_x_display_set_last_user_time(&mut eval, &[Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("X windows are not in use or not initialized")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    match builtin_x_display_set_last_user_time(&mut eval, &[Value::string("x"), Value::NIL])
        .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("X windows are not in use or not initialized")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    match builtin_x_display_set_last_user_time(&mut eval, &[Value::NIL, Value::string("x")])
        .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string("Display x can’t be opened")]);
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    match builtin_x_display_set_last_user_time(&mut eval, &[Value::NIL, terminal_handle_value()])
        .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Terminal 0 is not an X display")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    match builtin_x_display_set_last_user_time(&mut eval, &[Value::NIL, Value::fixnum(1)]).kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }

    match builtin_x_display_set_last_user_time(&mut eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    match builtin_x_display_set_last_user_time(
        &mut eval,
        &[Value::NIL, Value::fixnum(1), Value::NIL],
    )
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn x_display_set_last_user_time_eval_uses_user_time_designator_payloads() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let term = terminal_handle_value();
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;

    for display in [
        Value::NIL,
        Value::string("display"),
        Value::fixnum(1),
        Value::symbol("foo"),
        Value::make_frame(frame_id),
        term,
    ] {
        match builtin_x_display_set_last_user_time(&mut eval, &[display, Value::string("x")])
            .kinded()
        {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(sig.data, vec![Value::string("Display x can’t be opened")]);
            }
            other => panic!("expected error signal, got {other:?}"),
        }

        match builtin_x_display_set_last_user_time(
            &mut eval,
            &[display, Value::make_frame(frame_id)],
        )
        .kinded()
        {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("Window system frame should be used")]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }

        match builtin_x_display_set_last_user_time(&mut eval, &[display, term]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("Terminal 0 is not an X display")]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }
}

#[test]
fn x_selection_queries_and_old_gtk_dialog_batch_semantics() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_x_selection_exists_p(&[]).unwrap().is_nil());
    assert!(builtin_x_selection_owner_p(&[]).unwrap().is_nil());
    assert!(
        builtin_x_selection_exists_p(&[Value::symbol("PRIMARY"), Value::symbol("STRING")])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_x_selection_owner_p(&[Value::symbol("PRIMARY"), Value::fixnum(1)])
            .unwrap()
            .is_nil()
    );
    match builtin_x_selection_exists_p(&[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_selection_owner_p(&[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }

    assert!(builtin_x_uses_old_gtk_dialog(&[]).unwrap().is_nil());
    match builtin_x_uses_old_gtk_dialog(&[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn x_geometry_fonts_and_resource_batch_semantics() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        builtin_x_parse_geometry(&[Value::string("80x24+10+20")]).unwrap(),
        Value::list(vec![
            Value::cons(Value::symbol("height"), Value::fixnum(24)),
            Value::cons(Value::symbol("width"), Value::fixnum(80)),
            Value::cons(Value::symbol("top"), Value::fixnum(20)),
            Value::cons(Value::symbol("left"), Value::fixnum(10)),
        ])
    );
    assert_eq!(
        builtin_x_parse_geometry(&[Value::string("80x24")]).unwrap(),
        Value::list(vec![
            Value::cons(Value::symbol("height"), Value::fixnum(24)),
            Value::cons(Value::symbol("width"), Value::fixnum(80)),
        ])
    );
    assert!(
        builtin_x_parse_geometry(&[Value::string("x")])
            .unwrap()
            .is_nil()
    );
    match builtin_x_parse_geometry(&[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(1)]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }

    assert!(builtin_x_family_fonts(&[]).unwrap().is_nil());
    assert!(
        builtin_x_family_fonts(&[Value::string("abc"), Value::NIL])
            .unwrap()
            .is_nil()
    );
    match builtin_x_family_fonts(&[Value::fixnum(1), Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_family_fonts(&[Value::fixnum(1), Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(1)]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }

    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());

    match builtin_x_list_fonts(&mut eval, &[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string(
                    "Window system is not in use or not initialized"
                )]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    match builtin_x_get_resource(&mut eval, &[Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string(
                    "Window system is not in use or not initialized"
                )]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_get_resource(&mut eval, &[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn x_property_and_frame_arg_batch_semantics() {
    crate::test_utils::init_test_tracing();
    for args in [vec![], vec![Value::NIL], vec![Value::mint_frame(1)]] {
        match builtin_x_backspace_delete_keys_p(&args).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("Window system frame should be used")]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }
    match builtin_x_backspace_delete_keys_p(&[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }

    match builtin_x_get_atom_name(&[Value::symbol("WM_CLASS")]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_get_atom_name(&[Value::symbol("WM_CLASS"), Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }

    match builtin_x_window_property(&[Value::string("WM_NAME")]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_window_property(&[Value::string("WM_NAME"), Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_window_property(&[
        Value::string("WM_NAME"),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    match builtin_x_window_property_attributes(&[Value::string("WM_NAME")]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_window_property_attributes(&[Value::string("WM_NAME"), Value::fixnum(1)])
        .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_window_property_attributes(&[
        Value::string("WM_NAME"),
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn x_coordinate_sync_and_message_batch_semantics() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let term = terminal_handle_value();

    for args in [
        vec![Value::NIL],
        vec![Value::NIL, Value::NIL],
        vec![Value::mint_frame(1)],
        vec![Value::fixnum(1), Value::NIL],
        vec![Value::string("x"), Value::NIL],
        vec![term, Value::NIL],
    ] {
        #[cfg(windows)]
        assert_eq!(builtin_x_synchronize(&mut eval, &args).unwrap(), Value::NIL);
        #[cfg(not(windows))]
        match builtin_x_synchronize(&mut eval, &args).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("X windows are not in use or not initialized")]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }
    match builtin_x_synchronize(&mut eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_synchronize(&mut eval, &[Value::T, Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    match builtin_x_translate_coordinates(&[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("X windows are not in use or not initialized")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_translate_coordinates(&[Value::mint_frame(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_translate_coordinates(&[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_translate_coordinates(&[Value::string("x")]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string("Display x can’t be opened")]);
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_translate_coordinates(&[term]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Terminal 0 is not an X display")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_translate_coordinates(&[]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_translate_coordinates(&[
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    match builtin_x_frame_list_z_order(&[]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("X windows are not in use or not initialized")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_frame_list_z_order(&[Value::mint_frame(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_frame_list_z_order(&[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_frame_list_z_order(&[Value::string("x")]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string("Display x can’t be opened")]);
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_frame_list_z_order(&[term]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Terminal 0 is not an X display")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_frame_list_z_order(&[Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    match builtin_x_send_client_message(&[
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("X windows are not in use or not initialized")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_send_client_message(&[
        Value::mint_frame(1),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_send_client_message(&[
        Value::fixnum(1),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_send_client_message(&[
        Value::string("x"),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string("Display x can’t be opened")]);
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_send_client_message(&[
        term,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Terminal 0 is not an X display")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_send_client_message(&[
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn x_popup_dialog_and_menu_batch_semantics() {
    crate::test_utils::init_test_tracing();
    // One Context for the whole test: constructing a Context resets the
    // tagged heap, so every Value below must be allocated after it exists.
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let term = terminal_handle_value();

    match builtin_x_popup_dialog(&mut eval, &[Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("windowp"), Value::NIL]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_popup_dialog(&mut eval, &[Value::mint_frame(1), Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::NIL]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_popup_dialog(
        &mut eval,
        &[Value::mint_frame(1), Value::list(vec![Value::string("A")])],
    )
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("consp"), Value::NIL]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    assert!(
        builtin_x_popup_dialog(
            &mut eval,
            &[
                Value::mint_frame(1),
                Value::list(vec![
                    Value::string("Title"),
                    Value::cons(Value::string("Yes"), Value::T),
                ]),
            ],
        )
        .unwrap()
        .is_nil()
    );
    assert!(
        builtin_x_popup_dialog(
            &mut eval,
            &[
                Value::T,
                Value::list(vec![
                    Value::string("Title"),
                    Value::cons(Value::string("Yes"), Value::T),
                ]),
            ],
        )
        .unwrap()
        .is_nil()
    );
    assert!(
        builtin_x_popup_dialog(
            &mut eval,
            &[
                Value::mint_frame(1),
                Value::list(vec![Value::string("A"), Value::fixnum(1)]),
            ],
        )
        .unwrap()
        .is_nil()
    );
    for arg in [Value::string("x"), Value::fixnum(1), term] {
        match builtin_x_popup_dialog(&mut eval, &[arg, Value::NIL]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(sig.data, vec![Value::symbol("windowp"), Value::NIL]);
            }
            other => panic!("expected wrong-type-argument signal, got {other:?}"),
        }
    }
    match builtin_x_popup_dialog(&mut eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_popup_dialog(&mut eval, &[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_popup_dialog(&mut eval, &[Value::NIL, Value::NIL, Value::NIL, Value::NIL])
        .kinded()
    {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    let assert_wta = |result: EvalResult, pred: &'static str, arg: Value| match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol(pred), arg]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    };
    let basic_menu = Value::list(vec![
        Value::string("A"),
        Value::cons(Value::string("Yes"), Value::T),
    ]);

    assert!(
        builtin_x_popup_menu(&mut eval, &[Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_x_popup_menu(&mut eval, &[Value::NIL, basic_menu])
            .unwrap()
            .is_nil()
    );
    for pos in [
        Value::mint_frame(1),
        Value::string("x"),
        Value::fixnum(1),
        term,
    ] {
        assert_wta(
            builtin_x_popup_menu(&mut eval, &[pos, Value::NIL]),
            "listp",
            pos,
        );
    }

    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::fixnum(0), Value::fixnum(0)]),
                Value::NIL,
            ],
        ),
        "listp",
        Value::fixnum(0),
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::fixnum(0), Value::fixnum(0)]),
                basic_menu,
            ],
        ),
        "listp",
        Value::fixnum(0),
    );
    assert_wta(
        builtin_x_popup_menu(&mut eval, &[Value::list(vec![Value::NIL]), Value::NIL]),
        "stringp",
        Value::NIL,
    );
    assert_wta(
        builtin_x_popup_menu(&mut eval, &[Value::list(vec![Value::NIL]), basic_menu]),
        "consp",
        Value::T,
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[Value::list(vec![Value::symbol("menu-bar")]), Value::NIL],
        ),
        "stringp",
        Value::NIL,
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[Value::list(vec![Value::symbol("menu-bar")]), basic_menu],
        ),
        "consp",
        Value::T,
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[Value::list(vec![Value::symbol("mouse-1")]), Value::NIL],
        ),
        "stringp",
        Value::NIL,
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[Value::list(vec![Value::symbol("mouse-1")]), basic_menu],
        ),
        "consp",
        Value::T,
    );

    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[Value::list(vec![Value::NIL, Value::NIL]), Value::NIL],
        ),
        "stringp",
        Value::NIL,
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[Value::list(vec![Value::NIL, Value::NIL]), basic_menu],
        ),
        "consp",
        Value::T,
    );
    assert!(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![Value::string("A")]),
            ]
        )
        .unwrap()
        .is_nil()
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![Value::string("A"), Value::fixnum(1)]),
            ],
        ),
        "listp",
        Value::fixnum(1),
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![
                    Value::fixnum(1),
                    Value::cons(Value::string("Yes"), Value::T),
                ]),
            ],
        ),
        "stringp",
        Value::fixnum(1),
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![Value::cons(Value::string("A"), Value::T)]),
            ],
        ),
        "stringp",
        Value::cons(Value::string("A"), Value::T),
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[Value::list(vec![Value::NIL, Value::NIL]), Value::fixnum(1)],
        ),
        "listp",
        Value::fixnum(1),
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::string("x"),
            ],
        ),
        "listp",
        Value::string("x"),
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![Value::string("A"), Value::NIL]),
            ],
        ),
        "stringp",
        Value::NIL,
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![
                    Value::string("A"),
                    Value::list(vec![Value::string("Pane")]),
                ]),
            ],
        ),
        "consp",
        Value::NIL,
    );
    assert!(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![
                    Value::string("A"),
                    Value::list(vec![Value::string("Pane"), Value::NIL]),
                ]),
            ]
        )
        .unwrap()
        .is_nil()
    );
    assert!(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![
                    Value::string("A"),
                    Value::list(vec![
                        Value::string("Pane"),
                        Value::cons(Value::string("Y"), Value::T),
                    ]),
                ]),
            ]
        )
        .unwrap()
        .is_nil()
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![
                    Value::string("A"),
                    Value::cons(Value::string("Pane"), Value::fixnum(1)),
                ]),
            ],
        ),
        "consp",
        Value::fixnum(1),
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::NIL, Value::NIL]),
                Value::list(vec![
                    Value::string("A"),
                    Value::cons(Value::fixnum(1), Value::fixnum(2)),
                ]),
            ],
        ),
        "stringp",
        Value::fixnum(1),
    );

    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::list(vec![Value::fixnum(0), Value::fixnum(0)])]),
                Value::NIL,
            ],
        ),
        "windowp",
        Value::NIL,
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![Value::list(vec![Value::fixnum(0), Value::fixnum(0)])]),
                basic_menu,
            ],
        ),
        "windowp",
        Value::NIL,
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![
                    Value::list(vec![Value::fixnum(0), Value::fixnum(0)]),
                    Value::fixnum(1),
                ]),
                Value::NIL,
            ],
        ),
        "windowp",
        Value::fixnum(1),
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::list(vec![
                    Value::list(vec![Value::fixnum(0), Value::fixnum(0)]),
                    Value::fixnum(1),
                ]),
                basic_menu,
            ],
        ),
        "windowp",
        Value::fixnum(1),
    );
    assert_wta(
        builtin_x_popup_menu(
            &mut eval,
            &[
                Value::cons(
                    Value::list(vec![Value::fixnum(0), Value::fixnum(0)]),
                    Value::fixnum(0),
                ),
                Value::NIL,
            ],
        ),
        "listp",
        Value::fixnum(0),
    );
    match builtin_x_popup_menu(&mut eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_popup_menu(&mut eval, &[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_popup_menu(&mut eval, &[Value::NIL, Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn x_popup_menu_accepts_current_mouse_position_sentinel_in_batch() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = eval
        .eval_str(r#"(x-popup-menu t '("Title" ("Pane" ("Item" . value))))"#)
        .expect("documented current-mouse POSITION should be accepted");

    assert!(result.is_nil());
}

/// GNU `x_popup_menu_1` (`src/menu.c:1239-1269`) decodes the `(XY WINDOW)`
/// POSITION into a place to put the menu, and that decode accepts a FRAME:
///
/// ```c
///     if (FRAMEP (window)) { f = XFRAME (window); xpos = 0; ypos = 0; }
///     else if (WINDOWP (window)) { CHECK_LIVE_WINDOW (window); ... }
///     else
///       /* ??? Not really clean; should be Qwindow_or_framep ... */
///       wrong_type_argument (Qwindowp, window);
/// ```
///
/// A frame is what `popup-menu` passes for a nil POSITION: it normalizes via
/// `(mouse-pixel-position)`, whose car is the frame (`lisp/menu-bar.el:2786`),
/// which is the shape `imenu`'s mouse path reaches with `last-nonmenu-event`
/// nil.  Neomacs' batch `x-popup-menu` rejected the second element outright
/// with `windowp` whenever the first was non-nil, so that whole path signalled
/// where GNU returns nil.
///
/// GNU also never looks at the designator when BOTH coordinates are nil: that
/// sets `get_current_pos_p` (`src/menu.c:1182-1184`) and replaces WINDOW with
/// the selected frame, so even a nonsense designator is accepted there.
///
/// Every expectation below was read from GNU Emacs 31.0.90 `-Q --batch`.

/// GNU `x_popup_menu_1` decodes MENU in three branches
/// (`src/menu.c:1294-1364`) and only the last one -- the "old-fashioned menu"
/// -- runs `CHECK_STRING (title)`.  A keymap becomes panes through
/// `keymap_panes` and takes its title from the keymap prompt; a list of
/// keymaps does the same after resolving every element with `get_keymap (...,
/// 1, 0)`, which is why a bad element there is `keymapp`, not `stringp`.
///
/// `imenu` reaches the first branch: `imenu--mouse-menu` builds a keymap and
/// `popup-menu` passes `(indirect-function map)` to `x-popup-menu`.  Neomacs
/// validated every MENU as the old-fashioned shape and answered
/// `(wrong-type-argument stringp keymap)`.
///
/// Every expectation below was read from GNU Emacs 31.0.90 `-Q --batch`.
#[test]
fn x_popup_menu_accepts_keymap_menus_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let probe = |eval: &mut Context, position: &str, menu: &str| -> String {
        let form = format!(
            r#"(let ((map (make-sparse-keymap "Index")))
                 (define-key map [item] '(menu-item "Item" ignore))
                 (fset 'p109-map map)
                 (condition-case e (x-popup-menu {position} {menu})
                   (error (list (car e) (cdr e)))))"#
        );
        neovm_eval::emacs_core::print::print_value(
            &eval.eval_str(&form).expect("probe should evaluate"),
        )
    };
    let at_frame = "(list (list 0 0) (selected-frame))";

    assert_eq!(probe(&mut eval, at_frame, "map"), "nil");
    assert_eq!(probe(&mut eval, "t", "map"), "nil");
    assert_eq!(probe(&mut eval, at_frame, "(list map)"), "nil");
    assert_eq!(probe(&mut eval, at_frame, "'p109-map"), "nil");
    assert_eq!(probe(&mut eval, at_frame, "(make-sparse-keymap)"), "nil");
    // A list that starts with a keymap resolves each element with GNU's
    // erroring `get_keymap`.
    assert_eq!(
        probe(&mut eval, at_frame, "(list map 42)"),
        "(wrong-type-argument (keymapp 42))"
    );
    assert_eq!(
        probe(&mut eval, at_frame, "(list map nil)"),
        "(wrong-type-argument (keymapp nil))"
    );
    // The old-fashioned branch still checks its title.
    assert_eq!(
        probe(&mut eval, at_frame, r#"'(1 ("Pane" ("i" . 1)))"#),
        "(wrong-type-argument (stringp 1))"
    );
}

/// GNU's old-fashioned `(TITLE PANE...)` menu (src/menu.c:1354-1364 ->
/// `list_of_panes` :496-515 -> `list_of_items` :459-484): the title and
/// pane names are labels, a string item is a disabled line, a
/// `(LABEL . VALUE)` item returns VALUE, and a non-cons item is a
/// left/right boundary.  The interactive `x-popup-menu` path displayed
/// none of this before: it resolved only a single keymap and sent the
/// list form to the batch validator, which returned nil.
#[test]
fn x_popup_menu_old_fashioned_list_decodes_panes_and_values() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let menu = eval
        .eval_str(
            r#"'("Repro Title"
                 ("Pane" "plain line" ("Choose Item" . choose) 42
                  ("Other Item" . (nested value))))"#,
        )
        .expect("menu literal");
    let resolved = crate::emacs_core::menu::resolve_popup(
        &mut eval,
        menu,
        crate::emacs_core::menu::MenuSurface::Toolkit,
    )
    .unwrap()
    .into_toolkit_rows(crate::emacs_core::menu::KeymapNames::Shown);
    let rows: Vec<_> = resolved
        .entries()
        .iter()
        .map(|entry| (entry.label.clone(), entry.kind))
        .collect();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0].0, "Repro Title");
    assert!(matches!(
        rows[0].1,
        neomacs_display_protocol::menu::MenuItemKind::Label {
            availability: neomacs_display_protocol::menu::MenuAvailability::Disabled,
        }
    ));
    assert_eq!(rows[1].0, "Pane");
    assert!(matches!(
        rows[1].1,
        neomacs_display_protocol::menu::MenuItemKind::Label {
            availability: neomacs_display_protocol::menu::MenuAvailability::Disabled,
        }
    ));
    assert_eq!(rows[2].0, "plain line");
    assert!(matches!(
        rows[2].1,
        neomacs_display_protocol::menu::MenuItemKind::Label {
            availability: neomacs_display_protocol::menu::MenuAvailability::Disabled,
        }
    ));
    assert_eq!(rows[3].0, "Choose Item");
    assert!(matches!(
        rows[3].1,
        neomacs_display_protocol::menu::MenuItemKind::Command { .. }
    ));
    assert!(matches!(
        rows[4].1,
        neomacs_display_protocol::menu::MenuItemKind::Separator {
            availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
        }
    ));
    assert_eq!(rows[5].0, "Other Item");
    let print = neovm_eval::emacs_core::print::print_value;
    assert_eq!(print(&resolved.events()[0]), "nil");
    assert_eq!(print(&resolved.events()[1]), "nil");
    assert_eq!(print(&resolved.events()[2]), "nil");
    assert_eq!(print(&resolved.events()[3]), "choose");
    assert_eq!(print(&resolved.events()[4]), "nil");
    assert_eq!(print(&resolved.events()[5]), "(nested value)");
}

/// GNU's list-of-keymaps branch (src/menu.c:1322-1350): every element is
/// resolved with the erroring `get_keymap`, the first prompt becomes the
/// menu title AND the first pane's name, and every keymap makes one pane.
#[test]
fn x_popup_menu_keymap_list_decodes_one_pane_per_keymap() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // Submenu bindings keep the shortcut resolver -- an ABSENT-LAYER in
    // this display-only runtime -- out of the walk; the pane structure and
    // event paths are what this test pins.
    let menu = eval
        .eval_str(
            r#"(let ((context (make-sparse-keymap "Context"))
                     (context-child (make-sparse-keymap))
                     (other (make-sparse-keymap "Other"))
                     (other-child (make-sparse-keymap)))
                 (define-key context-child [action] '(menu-item "Context Action"))
                 (define-key other-child [action] '(menu-item "Other Action"))
                 (define-key context [choose] (list 'menu-item "Repro Choose" context-child))
                 (define-key other [other] (list 'menu-item "Other Choose" other-child))
                 (list context other))"#,
        )
        .expect("keymap list");
    let resolved = crate::emacs_core::menu::resolve_popup(
        &mut eval,
        menu,
        crate::emacs_core::menu::MenuSurface::Toolkit,
    )
    .unwrap()
    .into_toolkit_rows(crate::emacs_core::menu::KeymapNames::Shown);
    let labels: Vec<_> = resolved
        .entries()
        .iter()
        .map(|entry| entry.label.clone())
        .collect();
    assert_eq!(
        labels,
        [
            "Context",
            "Repro Choose",
            "Context Action",
            "Other",
            "Other Choose",
            "Other Action"
        ]
    );
    let print = neovm_eval::emacs_core::print::print_value;
    assert_eq!(print(&resolved.events()[1]), "(choose)");
    assert_eq!(print(&resolved.events()[2]), "(choose action)");
    assert_eq!(print(&resolved.events()[4]), "(other)");
    assert_eq!(print(&resolved.events()[5]), "(other action)");

    // `get_keymap (XCAR (tem), 1, 0)` signals on a non-keymap element.
    let bad = eval.eval_str("(list (make-sparse-keymap) 42)").unwrap();
    let error = crate::emacs_core::menu::resolve_popup(
        &mut eval,
        bad,
        crate::emacs_core::menu::MenuSurface::Toolkit,
    )
    .kinded();
    match error {
        Err(FlowKind::Signal(signal)) => {
            assert_eq!(signal.symbol_name(), "wrong-type-argument");
            assert_eq!(
                signal.data,
                vec![Value::symbol("keymapp"), Value::fixnum(42)]
            );
        }
        Err(other) => panic!("expected keymapp signal, got {other:?}"),
        Ok(_) => panic!("expected keymapp signal, got a resolved menu"),
    }
}

/// POSITION `t` is GNU's `get_current_pos_p`: x-popup-menu uses the mouse's
/// current position (src/menu.c:1145-1148, 1182-1235), starting from (0, 0)
/// when no position was recorded.  Neomacs fell back to (0, 0) for every
/// non-list position, so a `t` popup opened at the frame origin instead of
/// at the pointer.
#[test]
fn x_popup_menu_t_position_uses_the_recorded_mouse_position() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.record_mouse_pixel_position(None, 60, 120);
    let origin = super::popup_menu_position(&mut eval, Value::T)
        .unwrap()
        .estimated_origin();
    assert_eq!(origin, neomacs_display_protocol::Point::new(60.0, 120.0));

    drop(eval);
    let mut fresh = Context::new(crate::test_utils::unit_runtime());
    let origin = super::popup_menu_position(&mut fresh, Value::T)
        .unwrap()
        .estimated_origin();
    assert_eq!(origin, neomacs_display_protocol::Point::ZERO);
}

/// A toolkit's popup shows a keymap's name as a row. A menu that drops down
/// from the menu bar does not.
#[test]
fn a_keymaps_name_is_a_row_of_a_toolkit_popup_only() {
    use crate::emacs_core::menu::{KeymapNames, MenuSurface, resolve_popup};
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let menu = eval
        .eval_str(
            r#"(let ((map (make-sparse-keymap "Context")))
                 (define-key map [choose] '(menu-item "Choose"))
                 map)"#,
        )
        .expect("keymap");
    let mut labels = |names| {
        let rows = resolve_popup(&mut eval, menu, MenuSurface::Toolkit)
            .unwrap()
            .into_toolkit_rows(names);
        assert_eq!(rows.entries().len(), rows.events().len());
        let labels = rows.entries().iter().map(|entry| entry.label.clone());
        labels.collect::<Vec<_>>()
    };
    assert_eq!(labels(KeymapNames::Shown), ["Context", "Choose"]);
    assert_eq!(labels(KeymapNames::Hidden), ["Choose"]);
}

/// GNU `single_menu_item` and `single_keymap_panes` (src/menu.c): an enabled
/// submenu whose name starts with `@` is a pane after its keymap's own, the
/// last one first.
#[test]
fn submenus_named_with_an_at_sign_are_panes() {
    use crate::emacs_core::menu::{KeymapNames, MenuSurface, resolve_popup};
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let menu = eval
        .eval_str(
            r#"'(keymap "Root"
                 (a menu-item "Item a" (keymap (x menu-item "X" (keymap))))
                 (p menu-item "@Pane p"
                    (keymap (b menu-item "Item b" (keymap))
                            (q menu-item "@Pane q" (keymap (c menu-item "Item c" (keymap))))))
                 (n menu-item "@Never" (keymap (y menu-item "Y" (keymap))) :enable nil)
                 (r menu-item "@Pane r" (keymap (d menu-item "Item d" (keymap)))))"#,
        )
        .expect("keymap");
    let print = neovm_eval::emacs_core::print::print_value;
    let resolved = resolve_popup(&mut eval, menu, MenuSurface::Terminal).unwrap();
    let panes: Vec<_> = resolved
        .panes()
        .iter()
        .map(|pane| {
            assert_eq!(pane.entries().len(), 1);
            let event = print(&pane.events()[0]);
            (pane.name(), pane.entries()[0].label.as_str(), event)
        })
        .collect();
    let row = |name, label, event: &str| (name, label, event.to_owned());
    assert_eq!(
        panes,
        [
            row("Root", "Item a >", "(a)"),
            row("Pane r", "Item d >", "(r d)"),
            row("Pane p", "Item b >", "(p b)"),
            row("Pane q", "Item c >", "(q c)"),
        ]
    );

    let rows = resolve_popup(&mut eval, menu, MenuSurface::Toolkit)
        .unwrap()
        .into_toolkit_rows(KeymapNames::Shown);
    let labels: Vec<_> = rows
        .entries()
        .iter()
        .map(|e| (e.label.as_str(), e.depth))
        .collect();
    assert_eq!(
        labels,
        [
            ("Root", 0),
            ("Item a", 0),
            ("X", 1),
            ("Item d", 0),
            ("Item b", 0),
            ("Item c", 0),
        ]
    );
    assert_eq!(print(&rows.events()[5]), "(q c)");
}

#[test]
fn x_clipboard_input_context_batch_semantics() {
    crate::test_utils::init_test_tracing();
    let term = terminal_handle_value();
    let frame = Value::mint_frame(1);

    let assert_wrong_type =
        |result: EvalResult, pred: &'static str, arg: Value| match result.kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(sig.data, vec![Value::symbol(pred), arg]);
            }
            other => panic!("expected wrong-type-argument signal, got {other:?}"),
        };
    let assert_error = |result: EvalResult, msg: &str| match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string(msg)]);
        }
        other => panic!("expected error signal, got {other:?}"),
    };
    let assert_wrong_number = |result: EvalResult| match result.kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    };

    assert!(builtin_x_get_clipboard(&[]).unwrap().is_nil());
    assert_wrong_number(builtin_x_get_clipboard(&[Value::NIL]));

    assert_error(
        builtin_x_get_modifier_masks(&[]),
        "X windows are not in use or not initialized",
    );
    assert_error(
        builtin_x_get_modifier_masks(&[Value::NIL]),
        "X windows are not in use or not initialized",
    );
    assert_error(
        builtin_x_get_modifier_masks(&[term]),
        "Terminal 0 is not an X display",
    );
    assert_wrong_type(
        builtin_x_get_modifier_masks(&[Value::fixnum(1)]),
        "frame-live-p",
        Value::fixnum(1),
    );
    assert_error(
        builtin_x_get_modifier_masks(&[Value::string("x")]),
        "Display x can’t be opened",
    );
    assert_error(
        builtin_x_get_modifier_masks(&[frame]),
        "Window system frame should be used",
    );
    assert_wrong_number(builtin_x_get_modifier_masks(&[Value::NIL, Value::NIL]));

    assert!(builtin_x_hide_tip(&[]).unwrap().is_nil());
    assert_wrong_number(builtin_x_hide_tip(&[Value::NIL]));

    for arg in [
        Value::NIL,
        term,
        Value::fixnum(1),
        Value::string("x"),
        frame,
    ] {
        assert!(
            builtin_x_internal_focus_input_context(&[arg])
                .unwrap()
                .is_nil()
        );
    }
    assert_wrong_number(builtin_x_internal_focus_input_context(&[]));
    assert_wrong_number(builtin_x_internal_focus_input_context(&[
        Value::NIL,
        Value::NIL,
    ]));

    assert_error(
        builtin_x_wm_set_size_hint(&[]),
        "Window system frame should be used",
    );
    assert_error(
        builtin_x_wm_set_size_hint(&[Value::NIL]),
        "Window system frame should be used",
    );
    assert_wrong_type(
        builtin_x_wm_set_size_hint(&[term]),
        "frame-live-p",
        terminal_handle_value(),
    );
    assert_wrong_type(
        builtin_x_wm_set_size_hint(&[Value::fixnum(1)]),
        "frame-live-p",
        Value::fixnum(1),
    );
    assert_wrong_type(
        builtin_x_wm_set_size_hint(&[Value::string("x")]),
        "frame-live-p",
        Value::string("x"),
    );
    assert_error(
        builtin_x_wm_set_size_hint(&[frame]),
        "Window system frame should be used",
    );
    assert_wrong_number(builtin_x_wm_set_size_hint(&[Value::NIL, Value::NIL]));
}

#[test]
fn x_selection_property_tip_batch_semantics() {
    crate::test_utils::init_test_tracing();
    let assert_wrong_type =
        |result: EvalResult, pred: &'static str, arg: Value| match result.kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(sig.data, vec![Value::symbol(pred), arg]);
            }
            other => panic!("expected wrong-type-argument signal, got {other:?}"),
        };
    let assert_error = |result: EvalResult, msg: &str| match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string(msg)]);
        }
        other => panic!("expected error signal, got {other:?}"),
    };
    let assert_wrong_number = |result: EvalResult| match result.kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    };

    assert_error(
        builtin_x_change_window_property(&[Value::string("P"), Value::string("V")]),
        "Window system frame should be used",
    );
    assert_error(
        builtin_x_change_window_property(&[Value::string("P"), Value::string("V"), Value::NIL]),
        "Window system frame should be used",
    );
    assert_error(
        builtin_x_change_window_property(&[
            Value::string("P"),
            Value::string("V"),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ]),
        "Window system frame should be used",
    );
    assert_wrong_number(builtin_x_change_window_property(&[
        Value::string("P"),
        Value::string("V"),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]));

    assert_error(
        builtin_x_delete_window_property(&[Value::string("P")]),
        "Window system frame should be used",
    );
    assert_error(
        builtin_x_delete_window_property(&[Value::string("P"), Value::NIL]),
        "Window system frame should be used",
    );
    assert_error(
        builtin_x_delete_window_property(&[Value::string("P"), Value::NIL, Value::NIL]),
        "Window system frame should be used",
    );
    assert_wrong_number(builtin_x_delete_window_property(&[
        Value::string("P"),
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]));

    assert!(
        builtin_x_disown_selection_internal(&[Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_x_disown_selection_internal(&[Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_x_disown_selection_internal(&[Value::NIL, Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert_wrong_number(builtin_x_disown_selection_internal(&[]));
    assert_wrong_number(builtin_x_disown_selection_internal(&[
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]));

    assert_wrong_type(builtin_x_get_local_selection(&[]), "consp", Value::NIL);
    assert_wrong_type(
        builtin_x_get_local_selection(&[Value::NIL]),
        "consp",
        Value::NIL,
    );
    assert_wrong_type(
        builtin_x_get_local_selection(&[Value::NIL, Value::NIL]),
        "consp",
        Value::NIL,
    );
    assert_wrong_number(builtin_x_get_local_selection(&[
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]));

    assert_error(
        builtin_x_get_selection_internal(&[Value::NIL, Value::NIL]),
        "X selection unavailable for this frame",
    );
    assert_error(
        builtin_x_get_selection_internal(&[Value::NIL, Value::NIL, Value::NIL]),
        "X selection unavailable for this frame",
    );
    assert_error(
        builtin_x_get_selection_internal(&[Value::NIL, Value::NIL, Value::NIL, Value::NIL]),
        "X selection unavailable for this frame",
    );
    assert_wrong_number(builtin_x_get_selection_internal(&[]));
    assert_wrong_number(builtin_x_get_selection_internal(&[
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]));

    assert_error(
        builtin_x_own_selection_internal(&[Value::NIL, Value::NIL]),
        "X selection unavailable for this frame",
    );
    assert_error(
        builtin_x_own_selection_internal(&[Value::NIL, Value::NIL, Value::NIL]),
        "X selection unavailable for this frame",
    );
    assert_wrong_number(builtin_x_own_selection_internal(&[Value::NIL]));
    assert_wrong_number(builtin_x_own_selection_internal(&[
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]));

    assert_error(
        builtin_x_show_tip(&[Value::string("m")]),
        "Window system frame should be used",
    );
    assert_wrong_type(
        builtin_x_show_tip(&[Value::fixnum(1)]),
        "stringp",
        Value::fixnum(1),
    );
    assert_error(
        builtin_x_show_tip(&[
            Value::string("m"),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ]),
        "Window system frame should be used",
    );
    assert_wrong_number(builtin_x_show_tip(&[]));
    assert_wrong_number(builtin_x_show_tip(&[
        Value::string("m"),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]));
}

#[test]
fn gui_selection_batch_semantics() {
    crate::test_utils::init_test_tracing();
    let assert_error = |result: EvalResult, msg: &str| match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string(msg)]);
        }
        other => panic!("expected error signal, got {other:?}"),
    };
    let assert_wrong_number = |result: EvalResult| match result.kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    };

    assert!(builtin_gui_get_selection(&[]).unwrap().is_nil());
    assert!(builtin_gui_get_selection(&[Value::NIL]).unwrap().is_nil());
    assert!(
        builtin_gui_get_selection(&[Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert_wrong_number(builtin_gui_get_selection(&[
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]));

    assert_error(
        builtin_gui_get_primary_selection(&[]),
        "No selection is available",
    );
    assert_wrong_number(builtin_gui_get_primary_selection(&[Value::NIL]));

    assert!(
        builtin_gui_select_text(&[Value::string("a")])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_gui_select_text(&[Value::fixnum(1)])
            .unwrap()
            .is_nil()
    );
    assert_wrong_number(builtin_gui_select_text(&[Value::string("a"), Value::NIL]));

    assert!(builtin_gui_selection_value(&[]).unwrap().is_nil());
    assert_wrong_number(builtin_gui_selection_value(&[Value::NIL]));

    assert!(
        builtin_gui_set_selection(&[Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert_wrong_number(builtin_gui_set_selection(&[
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]));
}

#[test]
fn x_frame_restack_safe_arity_surface() {
    crate::test_utils::init_test_tracing();
    match builtin_x_frame_restack(&[Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_frame_restack(&[Value::NIL, Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    match builtin_x_frame_restack(&[]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_frame_restack(&[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_frame_restack(&[Value::NIL, Value::NIL, Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn x_frame_mouse_and_dnd_batch_semantics() {
    crate::test_utils::init_test_tracing();
    let term = terminal_handle_value();

    for args in [
        vec![],
        vec![Value::NIL],
        vec![Value::mint_frame(1)],
        vec![Value::NIL, Value::NIL],
    ] {
        match builtin_x_export_frames(&args).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("Window system frame should be used")]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }
    for arg in [Value::fixnum(1), Value::string("x"), term] {
        match builtin_x_export_frames(&[arg]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(sig.data, vec![Value::symbol("frame-live-p"), arg]);
            }
            other => panic!("expected wrong-type-argument signal, got {other:?}"),
        }
    }
    match builtin_x_export_frames(&[Value::NIL, Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    let mut focus_eval =
        neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let focus_frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut focus_eval);
    for args in [
        vec![Value::NIL],
        vec![Value::make_frame(focus_frame_id.0)],
        vec![Value::NIL, Value::NIL],
    ] {
        match builtin_x_focus_frame(&mut focus_eval, &args).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("Window system frame should be used")]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }
    for arg in [Value::fixnum(999999), Value::string("x"), term] {
        match builtin_x_focus_frame(&mut focus_eval, &[arg]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(sig.data, vec![Value::symbol("frame-live-p"), arg]);
            }
            other => panic!("expected wrong-type-argument signal, got {other:?}"),
        }
    }
    match builtin_x_focus_frame(&mut focus_eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    // A terminal frame has no window-system rectangle; nil FRAME selects it.
    assert!(
        builtin_x_frame_edges(&mut focus_eval, &[])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_x_frame_edges(&mut focus_eval, &[Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_x_frame_edges(&mut focus_eval, &[Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );
    // GNU `frame_geometry` starts with `decode_live_frame (frame)`
    // (src/xfns.c:6783): a frame value whose id was never registered is dead,
    // so it signals instead of reporting no edges.  The pre-edges stub
    // answered nil here.
    match builtin_x_frame_edges(&mut focus_eval, &[Value::mint_frame(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::mint_frame(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_frame_edges(&mut focus_eval, &[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_frame_edges(&mut focus_eval, &[Value::string("x")]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::string("x")]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_frame_edges(&mut focus_eval, &[Value::NIL, Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    assert!(
        builtin_x_frame_geometry(&mut focus_eval, &[])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_x_frame_geometry(&mut focus_eval, &[Value::NIL])
            .unwrap()
            .is_nil()
    );
    // GNU `frame_geometry` starts with `decode_live_frame (frame)`
    // (src/xfns.c:6783): a frame value whose id was never registered is dead,
    // so it signals instead of reporting no geometry.  The pre-geometry stub
    // answered nil here.
    match builtin_x_frame_geometry(&mut focus_eval, &[Value::mint_frame(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::mint_frame(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_frame_geometry(&mut focus_eval, &[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_frame_geometry(&mut focus_eval, &[Value::string("x")]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::string("x")]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
    match builtin_x_frame_geometry(&mut focus_eval, &[Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    assert!(
        builtin_x_mouse_absolute_pixel_position(&mut focus_eval, &[])
            .unwrap()
            .is_nil()
    );
    match builtin_x_mouse_absolute_pixel_position(&mut focus_eval, &[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    assert!(
        builtin_x_set_mouse_absolute_pixel_position(&mut focus_eval, &[Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_x_set_mouse_absolute_pixel_position(
            &mut focus_eval,
            &[Value::fixnum(1), Value::fixnum(2)],
        )
        .unwrap()
        .is_nil()
    );
    match builtin_x_set_mouse_absolute_pixel_position(&mut focus_eval, &[Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_set_mouse_absolute_pixel_position(
        &mut focus_eval,
        &[Value::NIL, Value::NIL, Value::NIL],
    )
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }

    for args in [
        vec![Value::NIL],
        vec![Value::mint_frame(1)],
        vec![Value::fixnum(1)],
        vec![terminal_handle_value()],
        vec![Value::NIL, Value::NIL],
    ] {
        match builtin_x_register_dnd_atom(&args).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("Window system frame should be used")]
                );
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }
    match builtin_x_register_dnd_atom(&[]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
    match builtin_x_register_dnd_atom(&[Value::NIL, Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn eval_x_display_queries_accept_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;

    let width = builtin_x_display_pixel_width(&mut eval, &[Value::make_frame(frame_id)]);
    let height = builtin_x_display_pixel_height(&mut eval, &[Value::make_frame(frame_id)]);
    assert!(width.is_err());
    assert!(height.is_err());
}

#[test]
fn graphical_display_dimensions_use_monitor_extent() {
    crate::test_utils::init_test_tracing();
    use neovm_eval::emacs_core::builtins::{NeomacsMonitorInfo, set_neomacs_monitor_info};
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let fid = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(fid)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    set_neomacs_monitor_info(vec![NeomacsMonitorInfo {
        id: neomacs_display_protocol::monitor::MonitorId::default(),
        x: 0,
        y: 0,
        width: 3024,
        height: 1964,
        workarea: None,
        scale: 2.0,
        width_mm: 0,
        height_mm: 0,
        name: Some("Retina".into()),
    }]);
    let expected = if cfg!(target_os = "macos") {
        (1512, 982)
    } else {
        (3024, 1964)
    };
    assert_eq!(
        builtin_x_display_pixel_width(&mut eval, &[]).unwrap(),
        Value::fixnum(expected.0)
    );
    assert_eq!(
        builtin_x_display_pixel_height(&mut eval, &[Value::make_frame(fid.0)]).unwrap(),
        Value::fixnum(expected.1)
    );
    set_neomacs_monitor_info(vec![]);
}

#[test]
fn graphical_display_without_monitor_snapshot_does_not_invent_dimensions() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));

    neovm_eval::emacs_core::builtins::set_neomacs_monitor_info(vec![]);
    for designator in [vec![], vec![Value::make_frame(frame_id.0)]] {
        assert!(builtin_x_display_pixel_width(&mut eval, &designator.clone()).is_err());
        assert!(builtin_x_display_pixel_height(&mut eval, &designator).is_err());
    }
}

#[test]
fn eval_x_display_mm_queries_accept_selected_gui_display() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));

    for result in [
        builtin_x_display_mm_width(&mut eval, &[]),
        builtin_x_display_mm_height(&mut eval, &[]),
        builtin_x_display_mm_width(&mut eval, &[Value::make_frame(frame_id.0)]),
        builtin_x_display_mm_height(&mut eval, &[Value::make_frame(frame_id.0)]),
    ] {
        let dimension = result.expect("a live GUI display is a valid millimeter query target");
        assert!(
            dimension.is_nil() || dimension.as_fixnum().is_some(),
            "an unavailable physical dimension is nil; an available one is an integer"
        );
    }
}

/// GNU `src/nsfns.m:1944-1982`.
#[cfg(target_os = "macos")]
#[test]
fn graphical_server_queries_describe_the_ns_window_server() {
    struct NsServerTestHost {
        app_kit_version: i64,
    }

    impl neovm_eval::emacs_core::eval::DisplayHost for NsServerTestHost {
        fn realize_gui_frame(
            &mut self,
            _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(
            &mut self,
            _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn ns_app_kit_version(&self) -> Option<i64> {
            Some(self.app_kit_version)
        }
    }

    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    assert!(builtin_x_server_vendor(&mut eval, &[]).is_err());
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));
    let terminal = crate::emacs_core::terminal::pure::builtin_frame_terminal(
        &mut eval,
        &[Value::make_frame(frame_id.0)],
    )
    .expect("frame-terminal");

    // Without a native Cocoa DisplayHost, x-server-version fails closed rather
    // than fabricating an AppKit release number.
    assert!(builtin_x_server_version(&mut eval, &[]).is_err());

    let expected_app_kit = 2575;
    eval.set_display_host(Box::new(NsServerTestHost {
        app_kit_version: expected_app_kit,
    }));

    for designator in [vec![], vec![Value::make_frame(frame_id.0)], vec![terminal]] {
        let vendor = builtin_x_server_vendor(&mut eval, &designator).unwrap();
        assert_eq!(vendor.as_lisp_string().unwrap().as_bytes(), b"Apple");
        let version = builtin_x_server_version(&mut eval, &designator).unwrap();
        let version = neovm_value::value::list_to_vec(&version).unwrap();
        assert_eq!(
            version,
            [
                Value::fixnum(10),
                Value::fixnum(3),
                Value::fixnum(expected_app_kit),
            ]
        );
        assert_eq!(
            builtin_x_server_max_request_size(&mut eval, &designator).unwrap(),
            Value::NIL
        );
    }
}

#[test]
fn graphical_display_queries_accept_live_graphical_terminal_designator() {
    crate::test_utils::init_test_tracing();
    use neovm_eval::emacs_core::builtins::{NeomacsMonitorInfo, set_neomacs_monitor_info};
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let fid = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(fid)
        .unwrap()
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));
    let terminal = crate::emacs_core::terminal::pure::builtin_frame_terminal(
        &mut eval,
        &[Value::make_frame(fid.0)],
    )
    .expect("frame-terminal");

    set_neomacs_monitor_info(vec![NeomacsMonitorInfo {
        id: neomacs_display_protocol::monitor::MonitorId::default(),
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        workarea: None,
        scale: 1.0,
        width_mm: 325,
        height_mm: 203,
        name: Some("Single".into()),
    }]);

    assert_eq!(
        builtin_x_display_mm_width(&mut eval, &[terminal]).unwrap(),
        Value::fixnum(325)
    );
    assert_eq!(
        builtin_x_display_mm_height(&mut eval, &[terminal]).unwrap(),
        Value::fixnum(203)
    );
    assert_eq!(
        builtin_x_display_screens(&mut eval, &[terminal]).unwrap(),
        Value::fixnum(1)
    );
    // Frame-only X primitives must still reject terminal handles.
    assert!(builtin_x_backspace_delete_keys_p_eval(&mut eval, &[terminal]).is_err());

    // A frameless live graphical X11 terminal must still resolve its X display
    // from terminal-owned connection metadata.
    let frameless_tid = 9_876_543;
    let x11_identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
        neomacs_display_protocol::GraphicalBackend::X11,
        ":77",
    )
    .expect("valid X11 display name");
    let frameless_terminal = crate::emacs_core::terminal::pure::ensure_terminal_runtime_owner(
        frameless_tid,
        ":77",
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::Graphical(x11_identity),
    );
    let resolved =
        resolve_gui_x_query_target_eval(&mut eval, "x-display-screens", &[frameless_terminal])
            .expect("frameless terminal target")
            .expect("live graphical terminal");
    assert_eq!(resolved, GuiDisplayTarget::Terminal(frameless_tid));
    assert_eq!(
        gui_x_display_for_target(&eval, resolved).as_deref(),
        Some(":77")
    );
    assert_eq!(
        gui_x_display_for_frame(&eval, Some(&frameless_terminal)),
        None,
        "frame-only display lookup must ignore terminal handles"
    );
}

#[test]
fn desktop_mm_main_display_density_handles_mixed_retina_and_non_retina_offsets() {
    use neovm_eval::emacs_core::builtins::NeomacsMonitorInfo;

    // Main display is a 2x Retina panel (3456x2234 device px = 1728x1117 pt)
    // at origin (0, 0), paired with a 1x external monitor (2560x1440 device px
    // = 2560x1440 pt) offset at x = 1728 pt (1728 device px at scale 1.0) and
    // shifted vertically by -120 pt.
    let monitors = vec![
        NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 0,
            y: 0,
            width: 3456,
            height: 2234,
            workarea: None,
            scale: 2.0,
            width_mm: 344,
            height_mm: 222,
            name: Some("Built-in Retina".into()),
        },
        NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 1728,
            y: -120,
            width: 2560,
            height: 1440,
            workarea: None,
            scale: 1.0,
            width_mm: 597,
            height_mm: 336,
            name: Some("External 1x".into()),
        },
    ];

    // Total desktop in points:
    //   x: [0, 1728 + 2560] = 4288 pt
    //   y: [-120, max(1117, 1320)] = 1440 pt
    // Main display density:
    //   width_mm  = trunc(4288 * 344 / 1728) = trunc(853.6296...) = 853
    //   height_mm = trunc(1440 * 222 / 1117) = trunc(286.1951...) = 286
    let ns_extent = desktop::DesktopMmExtent::from_monitors_with_convention(
        &monitors,
        desktop::DisplayMmConvention::MainDisplayDensity,
    )
    .expect("NS desktop mm extent");
    assert_eq!(ns_extent.width, Some(853));
    assert_eq!(ns_extent.height, Some(286));

    // PGTK/X convention sums aligned monitor millimeters independently of scale.
    let sum_extent = desktop::DesktopMmExtent::from_monitors_with_convention(
        &monitors,
        desktop::DisplayMmConvention::SumAlignedMonitors,
    )
    .expect("Sum desktop mm extent");
    assert_eq!(sum_extent.width, Some(344 + 597));
    assert_eq!(sum_extent.height, Some(336 + 222));
}

#[test]
fn graphical_display_mm_dimensions_aggregate_monitor_geometry() {
    crate::test_utils::init_test_tracing();
    use neovm_eval::emacs_core::builtins::{NeomacsMonitorInfo, set_neomacs_monitor_info};
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let fid = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(fid)
        .unwrap()
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));

    // Single monitor at origin: returns its exact physical mm dimensions.
    set_neomacs_monitor_info(vec![NeomacsMonitorInfo {
        id: neomacs_display_protocol::monitor::MonitorId::default(),
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        workarea: None,
        scale: 1.0,
        width_mm: 325,
        height_mm: 203,
        name: Some("Single".into()),
    }]);
    assert_eq!(
        builtin_x_display_mm_width(&mut eval, &[]).unwrap(),
        Value::fixnum(325)
    );
    assert_eq!(
        builtin_x_display_mm_height(&mut eval, &[Value::make_frame(fid.0)]).unwrap(),
        Value::fixnum(203)
    );

    // Side-by-side monitors (same y = 0): widths sum, height takes max (GNU pgtkfns.c:2040-2105).
    // GNU NS scales the desktop by the main display's density (nsfns.m:1994-2033).
    set_neomacs_monitor_info(vec![
        NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            workarea: None,
            scale: 1.0,
            width_mm: 527,
            height_mm: 296,
            name: Some("Left".into()),
        },
        NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 1920,
            y: 0,
            width: 2560,
            height: 1440,
            workarea: None,
            scale: 1.0,
            width_mm: 597,
            height_mm: 336,
            name: Some("Right".into()),
        },
    ]);
    assert_eq!(
        builtin_x_display_mm_width(&mut eval, &[]).unwrap(),
        Value::fixnum(if cfg!(target_os = "macos") {
            (1920 + 2560) * 527 / 1920
        } else {
            527 + 597
        })
    );
    assert_eq!(
        builtin_x_display_mm_height(&mut eval, &[]).unwrap(),
        Value::fixnum(if cfg!(target_os = "macos") {
            1440 * 296 / 1080
        } else {
            336
        })
    );

    // Vertically stacked monitors (same x = 0): heights sum, width takes max.
    set_neomacs_monitor_info(vec![
        NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            workarea: None,
            scale: 1.0,
            width_mm: 527,
            height_mm: 296,
            name: Some("Top".into()),
        },
        NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 0,
            y: 1080,
            width: 1280,
            height: 800,
            workarea: None,
            scale: 1.0,
            width_mm: 344,
            height_mm: 215,
            name: Some("Bottom".into()),
        },
    ]);
    assert_eq!(
        builtin_x_display_mm_width(&mut eval, &[]).unwrap(),
        Value::fixnum(527)
    );
    assert_eq!(
        builtin_x_display_mm_height(&mut eval, &[]).unwrap(),
        Value::fixnum(if cfg!(target_os = "macos") {
            (1080 + 800) * 296 / 1080
        } else {
            296 + 215
        })
    );

    // Unknown / zero physical dimensions must return nil rather than invent a DPI.
    set_neomacs_monitor_info(vec![NeomacsMonitorInfo {
        id: neomacs_display_protocol::monitor::MonitorId::default(),
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        workarea: None,
        scale: 1.0,
        width_mm: 0,
        height_mm: 0,
        name: Some("Unknown".into()),
    }]);
    assert_eq!(
        builtin_x_display_mm_width(&mut eval, &[]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        builtin_x_display_mm_height(&mut eval, &[]).unwrap(),
        Value::NIL
    );
    set_neomacs_monitor_info(vec![]);
}

#[test]
fn graphical_display_screens_backing_store_and_save_under_accept_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let fid = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(fid)
        .unwrap()
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));

    for designator in [vec![], vec![Value::make_frame(fid.0)]] {
        assert_eq!(
            builtin_x_display_screens(&mut eval, &designator.clone()).unwrap(),
            Value::fixnum(1)
        );
        let expected_backing_store = if cfg!(target_os = "macos") {
            Value::symbol("buffered")
        } else if cfg!(target_os = "linux") {
            Value::symbol("when-mapped")
        } else if cfg!(windows) {
            Value::symbol("not-useful")
        } else {
            Value::NIL
        };
        assert_eq!(
            builtin_x_display_backing_store(&mut eval, &designator.clone()).unwrap(),
            expected_backing_store
        );
        assert_eq!(
            builtin_x_display_save_under(&mut eval, &designator).unwrap(),
            Value::NIL
        );
    }
}

#[test]
fn w32_server_version_formats_major_minor_build_triplet() {
    let version = w32_server::WindowsOsVersion {
        major: 10,
        minor: 0,
        build: 26300,
    };
    assert_eq!(version.as_list_elements(), [10, 0, 26300]);
    assert_eq!(w32_server::VENDOR, "Microsoft Corp.");
    assert_eq!(w32_server::MAX_REQUEST_SIZE, 1);
    assert_eq!(w32_server::SCREENS, 1);
    assert_eq!(w32_server::BACKING_STORE, "not-useful");

    // Verify pure W32ColorCaps formulas matching GNU `src/w32fns.c:6746-6895`.
    assert_eq!(w32_server::W32ColorCaps::ZERO.total_planes(), 0);
    assert_eq!(w32_server::W32ColorCaps::ZERO.color_cells(), 1);
    assert!(!w32_server::W32ColorCaps::ZERO.is_grayscale());
    assert_eq!(w32_server::W32ColorCaps::ZERO.visual_class(), None);

    let mono = w32_server::W32ColorCaps {
        planes: 1,
        bits_per_pixel: 1,
        has_palette: false,
    };
    assert!(!mono.is_grayscale());
    assert_eq!(mono.color_cells(), 2);
    assert_eq!(mono.visual_class(), Some("static-gray"));

    let four_bit = w32_server::W32ColorCaps {
        planes: 1,
        bits_per_pixel: 4,
        has_palette: false,
    };
    assert!(four_bit.is_grayscale());
    assert_eq!(four_bit.color_cells(), 16);
    assert_eq!(four_bit.visual_class(), Some("static-color"));

    let paletted = w32_server::W32ColorCaps {
        planes: 1,
        bits_per_pixel: 8,
        has_palette: true,
    };
    assert_eq!(paletted.visual_class(), Some("pseudo-color"));

    let deep = w32_server::W32ColorCaps {
        planes: 1,
        bits_per_pixel: 32,
        has_palette: false,
    };
    assert_eq!(deep.total_planes(), 32);
    assert_eq!(deep.color_cells(), 1 << 24);
    assert_eq!(deep.visual_class(), Some("true-color"));

    assert_eq!(w32_server::mm_from_device_caps(1024, 271, 1024), 271);
    assert_eq!(w32_server::mm_from_device_caps(768, 203, 768), 203);
    assert_eq!(w32_server::mm_from_device_caps(1024, 271, 0), 0);

    // Verify `W32ColorCaps::from_device_caps` (measured screen DC readings +
    // fallback to ACTIVE_GUI_DEFAULT on invalid/non-positive readings).
    let measured_16 = w32_server::W32ColorCaps::from_device_caps(1, 16, 0);
    assert_eq!(measured_16.total_planes(), 16);
    assert_eq!(measured_16.color_cells(), 65_536);
    assert_eq!(measured_16.visual_class(), Some("true-color"));

    let measured_pal8 = w32_server::W32ColorCaps::from_device_caps(1, 8, 0x0100);
    assert_eq!(measured_pal8.total_planes(), 8);
    assert_eq!(measured_pal8.color_cells(), 256);
    assert_eq!(measured_pal8.visual_class(), Some("pseudo-color"));

    assert_eq!(
        w32_server::W32ColorCaps::from_device_caps(0, 32, 0),
        w32_server::W32ColorCaps::ACTIVE_GUI_DEFAULT
    );
}

#[cfg(windows)]
#[test]
fn w32_server_and_display_queries_match_gnu_w32fns_without_gui() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let term = terminal_handle_value();

    // GNU `src/w32fns.c:6806-6903` answers all six queries unconditionally
    // without calling `check_x_display_info`, even in batch/TUI sessions and
    // regardless of the optional display/terminal designator.
    for designator in [
        vec![],
        vec![Value::NIL],
        vec![Value::fixnum(42)],
        vec![Value::make_frame(frame_id.0)],
        vec![term],
    ] {
        let vendor = builtin_x_server_vendor(&mut eval, &designator).unwrap();
        assert_eq!(
            vendor.as_lisp_string().unwrap().as_bytes(),
            b"Microsoft Corp."
        );

        let version = builtin_x_server_version(&mut eval, &designator).unwrap();
        let elems = neovm_value::value::list_to_vec(&version).unwrap();
        assert_eq!(elems.len(), 3);
        let major = elems[0].as_fixnum().expect("major fixnum");
        let minor = elems[1].as_fixnum().expect("minor fixnum");
        let build = elems[2].as_fixnum().expect("build fixnum");
        assert!(major >= 6, "expected Windows major >= 6, got {major}");
        assert!(minor >= 0, "expected Windows minor >= 0, got {minor}");
        assert!(build > 0, "expected Windows build > 0, got {build}");

        assert_eq!(
            builtin_x_server_max_request_size(&mut eval, &designator).unwrap(),
            Value::fixnum(1)
        );
        assert_eq!(
            builtin_x_display_screens(&mut eval, &designator).unwrap(),
            Value::fixnum(1)
        );
        assert_eq!(
            builtin_x_display_backing_store(&mut eval, &designator).unwrap(),
            Value::symbol("not-useful")
        );
        assert_eq!(
            builtin_x_display_save_under(&mut eval, &designator).unwrap(),
            Value::NIL
        );
    }

    // Passing too many arguments still signals wrong-number-of-arguments.
    let too_many = [Value::NIL, Value::NIL];
    assert!(builtin_x_server_version(&mut eval, &too_many).is_err());
    assert!(builtin_x_server_vendor(&mut eval, &too_many).is_err());
    assert!(builtin_x_server_max_request_size(&mut eval, &too_many).is_err());
    assert!(builtin_x_display_screens(&mut eval, &too_many).is_err());
    assert!(builtin_x_display_backing_store(&mut eval, &too_many).is_err());
    assert!(builtin_x_display_save_under(&mut eval, &too_many).is_err());

    // GNU `src/w32fns.c:384-417, 6746-6895`: the eight `check_x_display_info`
    // queries return static `one_w32_display_info` defaults + live virtual
    // screen metrics for nil/omitted, while rejecting non-W32 frames, non-W32
    // terminals, and non-frame values with W32-specific error messages.
    for omitted_or_nil in [vec![], vec![Value::NIL]] {
        assert_eq!(
            builtin_x_display_grayscale_p(&mut eval, &omitted_or_nil).unwrap(),
            Value::NIL
        );
        assert_eq!(
            builtin_x_display_planes(&mut eval, &omitted_or_nil).unwrap(),
            Value::fixnum(0)
        );
        assert_eq!(
            builtin_x_display_color_cells(&mut eval, &omitted_or_nil).unwrap(),
            Value::fixnum(1)
        );
        assert_eq!(
            builtin_x_display_visual_class(&mut eval, &omitted_or_nil).unwrap(),
            Value::NIL
        );
        assert!(
            builtin_x_display_pixel_width(&mut eval, &omitted_or_nil)
                .unwrap()
                .as_fixnum()
                .is_some_and(|w| w > 0)
        );
        assert!(
            builtin_x_display_pixel_height(&mut eval, &omitted_or_nil)
                .unwrap()
                .as_fixnum()
                .is_some_and(|h| h > 0)
        );
        assert!(
            builtin_x_display_mm_width(&mut eval, &omitted_or_nil)
                .unwrap()
                .as_fixnum()
                .is_some_and(|w| w > 0)
        );
        assert!(
            builtin_x_display_mm_height(&mut eval, &omitted_or_nil)
                .unwrap()
                .as_fixnum()
                .is_some_and(|h| h > 0)
        );
    }

    type EvalXQuery = fn(&mut neovm_eval::emacs_core::eval::Context, &[Value]) -> EvalResult;
    for query in [
        builtin_x_display_grayscale_p as EvalXQuery,
        builtin_x_display_planes,
        builtin_x_display_color_cells,
        builtin_x_display_visual_class,
        builtin_x_display_pixel_width,
        builtin_x_display_pixel_height,
        builtin_x_display_mm_width,
        builtin_x_display_mm_height,
    ] {
        match query(&mut eval, &[Value::fixnum(42)]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(
                    sig.data,
                    vec![Value::symbol("frame-live-p"), Value::fixnum(42)]
                );
            }
            other => panic!("expected wrong-type-argument frame-live-p, got {other:?}"),
        }
        match query(&mut eval, &[Value::make_frame(frame_id.0)]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(sig.data, vec![Value::string("Non-W32 frame used")]);
            }
            other => panic!("expected Non-W32 frame used, got {other:?}"),
        }
        match query(&mut eval, &[term]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data,
                    vec![Value::string("Terminal 0 is not a W32 display")]
                );
            }
            other => panic!("expected Terminal 0 is not a W32 display, got {other:?}"),
        }
        match query(&mut eval, &[Value::string("bad")]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(sig.data, vec![Value::string("Display bad can’t be opened")]);
            }
            other => panic!("expected Display bad can’t be opened, got {other:?}"),
        }
    }

    // When a second live GUI frame exists (e.g. a Windows daemon with a TTY
    // frame currently selected), nil/omitted resolves to the live W32 GUI
    // display rather than the zero-initialized static struct.
    let buf_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let gui_frame_id = eval.frame_manager_mut().create_frame("gui", 80, 24, buf_id);
    eval.frame_manager_mut()
        .get_mut(gui_frame_id)
        .expect("gui frame")
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));
    assert!(
        builtin_x_display_planes(&mut eval, &[])
            .unwrap()
            .as_fixnum()
            .is_some_and(|planes| planes > 0)
    );
    assert!(
        builtin_x_display_color_cells(&mut eval, &[Value::NIL])
            .unwrap()
            .as_fixnum()
            .is_some_and(|cells| cells > 1)
    );
    assert_eq!(
        builtin_x_display_grayscale_p(&mut eval, &[]).unwrap(),
        Value::T
    );
    assert!(
        builtin_x_display_visual_class(&mut eval, &[])
            .unwrap()
            .is_truthy()
    );
}

#[test]
fn x_focus_frame_accepts_live_neomacs_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));

    assert_eq!(
        builtin_x_focus_frame(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        builtin_x_focus_frame(&mut eval, &[Value::NIL]).unwrap(),
        Value::NIL
    );
}

/// Records the host-side activation requests `x-focus-frame` emits.
#[derive(Default, Clone)]
struct FocusRecordingDisplayHost {
    requests: Rc<
        RefCell<
            Vec<(
                neovm_eval::emacs_core::eval::GuiFrameFocusTarget,
                neovm_eval::emacs_core::eval::GuiFrameFocusActivation,
            )>,
        >,
    >,
}

impl DisplayHost for FocusRecordingDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn focus_gui_frame(
        &mut self,
        target: neovm_eval::emacs_core::eval::GuiFrameFocusTarget,
        activation: neovm_eval::emacs_core::eval::GuiFrameFocusActivation,
    ) -> Result<(), String> {
        self.requests.borrow_mut().push((target, activation));
        Ok(())
    }
}

/// GNU `x-focus-frame` calls the terminal's `focus_frame_hook`
/// (`src/frame.c:3767`); the win32 hook activates the frame window
/// (`src/w32term.c:7386`). Selection alone must not stand in for that call:
/// that was #641, where `other-frame` changed the Lisp frame and left the OS
/// focus on the old window.
#[test]
fn x_focus_frame_activates_the_host_window() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));
    let requests = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(FocusRecordingDisplayHost {
        requests: Rc::clone(&requests),
    }));

    builtin_x_focus_frame(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap();
    builtin_x_focus_frame(&mut eval, &[Value::make_frame(frame_id.0), Value::T]).unwrap();

    assert_eq!(
        &*requests.borrow(),
        &[
            (
                neovm_eval::emacs_core::eval::GuiFrameFocusTarget::TopLevel(frame_id),
                neovm_eval::emacs_core::eval::GuiFrameFocusActivation::Activate,
            ),
            (
                neovm_eval::emacs_core::eval::GuiFrameFocusTarget::TopLevel(frame_id),
                neovm_eval::emacs_core::eval::GuiFrameFocusActivation::ActivateNoRaise,
            ),
        ]
    );
}

#[test]
fn x_focus_frame_no_activate_skips_x11_host_activation() {
    use crate::window::{DisplayFrameExt, FrameDisplayIdentity};

    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame");
    frame.set_window_system(Some(Value::symbol("x")));
    frame.set_display_identity(FrameDisplayIdentity::Graphical(
        GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap(),
    ));
    let requests = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(FocusRecordingDisplayHost {
        requests: Rc::clone(&requests),
    }));

    // GNU NOACTIVATE on X11 only sets input focus; sending `_NET_ACTIVE_WINDOW`
    // would make EXWM's workspace handler call x-focus-frame NOACTIVATE again.
    builtin_x_focus_frame(&mut eval, &[Value::make_frame(frame_id.0), Value::T]).unwrap();
    assert!(requests.borrow().is_empty());

    builtin_x_focus_frame(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap();
    assert_eq!(
        &*requests.borrow(),
        &[(
            neovm_eval::emacs_core::eval::GuiFrameFocusTarget::TopLevel(frame_id),
            neovm_eval::emacs_core::eval::GuiFrameFocusActivation::Activate,
        )]
    );
}

#[test]
fn x_focus_frame_targets_child_and_grandchild_with_owning_root() {
    use neovm_eval::emacs_core::eval::{GuiFrameFocusActivation, GuiFrameFocusTarget};

    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let root_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let buf_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let child_id = eval
        .frame_manager_mut()
        .create_frame("child", 200, 120, buf_id);
    let grandchild_id = eval
        .frame_manager_mut()
        .create_frame("grandchild", 100, 80, buf_id);
    let ws = Some(Value::symbol(gui_window_system_symbol()));
    eval.frame_manager_mut()
        .get_mut(root_id)
        .unwrap()
        .set_window_system(ws);
    {
        let child = eval.frame_manager_mut().get_mut(child_id).unwrap();
        child.set_window_system(ws);
        child.parent_frame = Value::make_frame(root_id.0);
    }
    {
        let grandchild = eval.frame_manager_mut().get_mut(grandchild_id).unwrap();
        grandchild.set_window_system(ws);
        grandchild.parent_frame = Value::make_frame(child_id.0);
    }

    let requests = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(FocusRecordingDisplayHost {
        requests: Rc::clone(&requests),
    }));

    builtin_x_focus_frame(&mut eval, &[Value::make_frame(child_id.0)]).unwrap();
    builtin_x_focus_frame(&mut eval, &[Value::make_frame(grandchild_id.0)]).unwrap();

    assert_eq!(
        &*requests.borrow(),
        &[
            (
                GuiFrameFocusTarget::Child {
                    root_frame: root_id,
                    child_frame: child_id,
                },
                GuiFrameFocusActivation::Activate,
            ),
            (
                GuiFrameFocusTarget::Child {
                    root_frame: root_id,
                    child_frame: grandchild_id,
                },
                GuiFrameFocusActivation::Activate,
            ),
        ]
    );
}

#[test]
fn x_focus_frame_no_activate_on_x11_child_uses_logical_only() {
    use crate::window::{DisplayFrameExt, FrameDisplayIdentity};
    use neovm_eval::emacs_core::eval::{GuiFrameFocusActivation, GuiFrameFocusTarget};

    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let root_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let buf_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let child_id = eval
        .frame_manager_mut()
        .create_frame("child", 200, 120, buf_id);
    let x_ident = FrameDisplayIdentity::Graphical(
        GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":42").unwrap(),
    );
    {
        let root = eval.frame_manager_mut().get_mut(root_id).unwrap();
        root.set_window_system(Some(Value::symbol("x")));
        root.set_display_identity(x_ident.clone());
    }
    {
        let child = eval.frame_manager_mut().get_mut(child_id).unwrap();
        child.set_window_system(Some(Value::symbol("x")));
        child.set_display_identity(x_ident);
        child.parent_frame = Value::make_frame(root_id.0);
    }

    let requests = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(FocusRecordingDisplayHost {
        requests: Rc::clone(&requests),
    }));

    builtin_x_focus_frame(&mut eval, &[Value::make_frame(child_id.0), Value::T]).unwrap();
    builtin_x_focus_frame(&mut eval, &[Value::make_frame(root_id.0), Value::T]).unwrap();

    assert_eq!(
        &*requests.borrow(),
        &[
            (
                GuiFrameFocusTarget::Child {
                    root_frame: root_id,
                    child_frame: child_id,
                },
                GuiFrameFocusActivation::LogicalOnly,
            ),
            (
                GuiFrameFocusTarget::TopLevel(root_id),
                GuiFrameFocusActivation::LogicalOnly,
            ),
        ]
    );
}

#[test]
fn x_focus_frame_rejects_live_tty_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(None);

    let err = builtin_x_focus_frame(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn eval_monitor_attributes_include_bootstrapped_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let list = builtin_display_monitor_attributes_list(&mut eval, &[]).unwrap();
    let monitors = list_to_vec(&list).expect("monitor list");
    let attrs = list_to_vec(monitors.first().expect("first monitor")).expect("monitor attrs");

    let mut frames_value = Value::NIL;
    for attr in attrs {
        if attr.is_cons() {
            let pair_car = attr.cons_car();
            let pair_cdr = attr.cons_cdr();
            if pair_car.is_bare_symbol_named("frames") {
                frames_value = pair_cdr;
                break;
            }
        }
    }

    let frames = list_to_vec(&frames_value).expect("frames list");
    assert_eq!(frames.len(), 1);
    assert!(frames.first().is_some_and(|v| v.is_frame()));
    assert!(!frames[0].is_integer());
    assert_eq!(
        crate::emacs_core::frame::builtin_framep(&mut eval, &[frames[0]]).unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_live_p(&mut eval, &vec![frames[0]]).unwrap(),
        Value::T
    );
}

#[test]
fn eval_monitor_queries_accept_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;

    let list =
        builtin_display_monitor_attributes_list(&mut eval, &[Value::make_frame(frame_id)]).unwrap();
    let monitors = list_to_vec(&list).expect("monitor list");
    assert_eq!(monitors.len(), 1);

    let attrs =
        builtin_frame_monitor_attributes(&mut eval, &[Value::make_frame(frame_id)]).unwrap();
    let attr_list = list_to_vec(&attrs).expect("monitor attrs");
    assert!(!attr_list.is_empty());
}

#[test]
fn eval_monitor_queries_accept_frame_handle_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let list = builtin_display_monitor_attributes_list(&mut eval, &[]).unwrap();
    let monitors = list_to_vec(&list).expect("monitor list");
    let attrs = list_to_vec(monitors.first().expect("first monitor")).expect("monitor attrs");

    let mut frame = Value::NIL;
    for attr in attrs {
        if attr.is_cons() {
            let pair_car = attr.cons_car();
            let pair_cdr = attr.cons_cdr();
            if pair_car.is_bare_symbol_named("frames") {
                let frames = list_to_vec(&pair_cdr).expect("frames list");
                frame = frames.first().cloned().expect("first frame");
                break;
            }
        }
    }
    assert!(frame.is_frame());

    let by_display = builtin_display_monitor_attributes_list(&mut eval, &[frame]).unwrap();
    let display_list = list_to_vec(&by_display).expect("monitor list");
    assert_eq!(display_list.len(), 1);

    let by_frame = builtin_frame_monitor_attributes(&mut eval, &[frame]).unwrap();
    let frame_attrs = list_to_vec(&by_frame).expect("monitor attrs");
    assert!(!frame_attrs.is_empty());
}

#[test]
fn eval_display_queries_accept_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;

    assert!(
        builtin_display_graphic_p(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
    assert_eq!(
        builtin_display_pixel_width(&mut eval, &[Value::make_frame(frame_id)]).unwrap(),
        Value::fixnum(80)
    );
    assert_eq!(
        builtin_display_pixel_height(&mut eval, &[Value::make_frame(frame_id)]).unwrap(),
        Value::fixnum(25)
    );
    assert!(
        builtin_display_mm_width(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_display_mm_height(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
    assert_eq!(
        builtin_display_screens(&mut eval, &[Value::make_frame(frame_id)]).unwrap(),
        Value::fixnum(1)
    );
    // No window system, so `display-color-cells' (lisp/frame.el:2966) falls to
    // the `t' arm of its `cond' and calls the C `tty-display-color-cells'
    // (src/term.c:2226).  DIVERGENCES.md 157 deleted the Rust subr for the
    // Lisp name; the primitive beneath it is what a bare evaluator asks.
    assert_eq!(
        crate::emacs_core::terminal::pure::builtin_tty_display_color_cells(
            &mut eval,
            &[Value::make_frame(frame_id)]
        )
        .unwrap(),
        Value::fixnum(0)
    );
    assert_eq!(
        builtin_display_planes(&mut eval, &[Value::make_frame(frame_id)]).unwrap(),
        Value::fixnum(3)
    );
    assert_eq!(
        builtin_display_visual_class(&mut eval, &[Value::make_frame(frame_id)]).unwrap(),
        Value::symbol("static-gray")
    );
    assert_eq!(
        builtin_display_backing_store(&mut eval, &[Value::make_frame(frame_id)]).unwrap(),
        Value::symbol("not-useful")
    );
    assert_eq!(
        builtin_display_save_under(&mut eval, &[Value::make_frame(frame_id)]).unwrap(),
        Value::symbol("not-useful")
    );
    assert!(
        builtin_display_selections_p(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_display_supports_face_attributes_p(
            &mut eval,
            &[Value::list(vec![
                Value::symbol(":weight"),
                Value::symbol("bold")
            ])]
        )
        .unwrap()
        .is_nil()
    );
}

#[test]
fn window_system_prefers_selected_frame_then_global_fallback() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());

    assert_eq!(builtin_window_system(&mut eval, &[]).unwrap(), Value::NIL);
    assert!(
        eval.frame_manager().frame_list().is_empty(),
        "window-system should not synthesize a frame when no frame exists"
    );

    eval.set_variable("window-system", Value::symbol("tty"));
    assert_eq!(
        builtin_window_system(&mut eval, &[]).unwrap(),
        Value::symbol("tty")
    );
    assert!(
        eval.frame_manager().frame_list().is_empty(),
        "window-system should use the global fallback without synthesizing a frame"
    );

    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    // GNU 31.1 src/frame.c:415-436: Fwindow_system reads the frame's output
    // method, never the Lisp `window-system` frame parameter. Peer oracle on
    // the pinned a360712c9d build for a termcap frame:
    //   (modify-frame-parameters f '((window-system . x)))
    //   => (:mfp-x nil nil x t nil t): (window-system) and (window-system f)
    //      are nil, (frame-parameter f 'window-system) is x, framep is t.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_parameter(Value::symbol("window-system"), Value::symbol("x"));
    assert_eq!(
        builtin_window_system(&mut eval, &[]).unwrap(),
        Value::NIL,
        "the Lisp window-system frame parameter must not become the output method"
    );
    assert_eq!(
        builtin_window_system(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap(),
        Value::NIL,
        "an explicit termcap frame stays nil after the parameter write"
    );

    // The typed fixture constructor is the one path that gives a
    // backend-less frame a GUI output method; the selected frame then wins
    // over the global window-system value set above.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);
    assert_eq!(
        builtin_window_system(&mut eval, &[]).unwrap(),
        Value::symbol("x")
    );
    assert_eq!(
        builtin_window_system(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap(),
        Value::symbol("x")
    );
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(None);
    assert_eq!(
        builtin_window_system(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap(),
        Value::NIL,
        "an explicit non-window-system frame must not fall back to global window-system"
    );

    let err = builtin_window_system(&mut eval, &[Value::string("x")]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("framep"), Value::string("x")]);
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }
}

#[test]
fn window_system_ignores_the_deprecated_variable_when_a_frame_is_selected() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    assert!(
        eval.frame_manager()
            .selected_frame()
            .is_some_and(|frame| frame.effective_window_system().is_none()),
        "the synthesized selected frame must model a termcap frame"
    );

    // GNU 31.1 src/frame.c:415-436 (Fwindow_system): the value comes from
    // Fframep of the frame. A termcap frame answers nil, and the deprecated
    // window-system variable is never consulted. Oracle on the pinned
    // a360712c9d build (tty/batch):
    //   (progn (setq window-system 'tty) (window-system)) => nil
    //   (let ((f (selected-frame)))
    //     (list (window-system) (window-system f)))       => (nil nil)
    for label in ["tty", "neo"] {
        eval.set_variable("window-system", Value::symbol(label));
        assert_eq!(
            builtin_window_system(&mut eval, &[]).unwrap(),
            Value::NIL,
            "a selected termcap frame must answer nil; GNU ignores the window-system variable"
        );
        assert_eq!(
            builtin_window_system(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap(),
            Value::NIL,
            "an explicit termcap frame must answer nil like GNU"
        );
    }
}

#[test]
fn window_system_ignores_the_frame_parameter_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);

    // GNU 31.1 src/frame.c:415-436: Fwindow_system reads the frame's output
    // method (Fframep). The Lisp `window-system` frame parameter is ordinary
    // frame data. Peer oracle on the pinned a360712c9d build (tty frame):
    //   (modify-frame-parameters f '((window-system . x)))
    //   => (:mfp-x nil nil x t nil t)
    //      (window-system) nil, (window-system f) nil,
    //      (frame-parameter f 'window-system) x, (framep f) t,
    //      (display-graphic-p) nil
    eval.eval_str("(modify-frame-parameters nil '((window-system . x)))")
        .unwrap();
    assert_eq!(
        eval.eval_str("(frame-parameter nil 'window-system)")
            .unwrap(),
        Value::symbol("x"),
        "the parameter write is stored, it just is not the output method"
    );
    assert_eq!(
        builtin_window_system(&mut eval, &[]).unwrap(),
        Value::NIL,
        "the Lisp window-system frame parameter must not become the output method"
    );
    assert_eq!(
        builtin_window_system(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap(),
        Value::NIL,
        "an explicit termcap frame stays nil after the parameter write"
    );
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap(),
        Value::NIL,
        "display-graphic-p for the frame follows its output method, not the Lisp parameter"
    );
}

#[test]
fn display_graphic_p_without_a_display_uses_the_selected_frames_output_method() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    assert!(
        eval.frame_manager()
            .selected_frame()
            .is_some_and(|frame| frame.effective_window_system().is_none()),
        "the synthesized selected frame must model a termcap frame"
    );

    // GNU 31.1 lisp/frame.el:2735-2743: display-graphic-p is
    // (not (null (memq (framep-on-display DISPLAY)
    //                  '(x w32 ns pgtk haiku android))))
    // and nil/omitted DISPLAY means the selected frame's terminal
    // (lisp/frame.el:1231-1239). Oracle on the pinned a360712c9d build
    // (batch/tty):
    //   (:state t nil nil nil nil)  ; framep t, (display-graphic-p) nil,
    //                               ; (display-graphic-p nil) nil
    //   (:param-x nil nil nil x t)  ; the frame parameter does not change it
    //   (:pc nil)                   ; `pc is NOT in GNU's graphic list
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[]).unwrap(),
        Value::NIL,
        "a selected termcap frame is not a graphic display"
    );
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[Value::NIL]).unwrap(),
        Value::NIL,
        "an explicit nil DISPLAY means the same selected termcap frame"
    );
    eval.eval_str("(modify-frame-parameters nil '((window-system . x)))")
        .unwrap();
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[]).unwrap(),
        Value::NIL,
        "the Lisp window-system frame parameter must not make the display graphic"
    );

    // A backend-less GUI fixture flips the answer, and `pc is excluded
    // exactly as GNU's list excludes it.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[]).unwrap(),
        Value::T,
        "a GUI output method is graphic"
    );
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap(),
        Value::T,
        "an explicit GUI frame is graphic"
    );
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .install_backend_less_gui_kind(WindowSystemKind::Pc);
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[]).unwrap(),
        Value::NIL,
        "GNU's display-graphic-p list excludes the pc output method"
    );
}

#[test]
fn display_graphic_p_reads_the_terminal_type_for_a_terminal_designator() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::terminal::pure::{TerminalRuntimeConfig, ensure_terminal_runtime_owner};
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};

    // GNU src/terminal.c:443-480: terminal-live-p returns the terminal's TYPE
    // symbol; lisp/frame.el:1231-1239 framep-on-display ORs it; frame.el:
    // 2735-2743 display-graphic-p memqs it. Oracle on the pinned a360712c9d
    // build:
    //   batch/tty: (:term t :framep t :dgp-frame nil :dgp-term nil :dgp-noarg nil)
    //   GUI :0:    (:gui x :term x :dgp-frame t :dgp-term t :dgp-noarg t)
    // The Context must exist first: the unit-runtime construction installs the
    // tagged heap the terminal registry needs.
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_terminal_runtime_owner(
        0,
        "gui_terminal",
        TerminalRuntimeConfig::window_system(GraphicalDisplayIdentity::anonymous_connection(
            GraphicalBackend::X11,
        )),
    );
    ensure_terminal_runtime_owner(1, "tty_terminal", TerminalRuntimeConfig::inactive());
    let scratch = eval.buffer_manager_mut().create_buffer("*terminal-type*");
    eval.buffer_manager_mut().set_current(scratch);
    let gui = eval
        .frame_manager_mut()
        .create_frame_on_terminal("gui", 0, 800, 600, scratch);
    eval.frame_manager_mut()
        .get_mut(gui)
        .expect("gui frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);
    let gui_terminal = builtin_frame_terminal(&mut eval, &[Value::make_frame(gui.0)]).unwrap();
    assert_eq!(
        builtin_terminal_live_p(&mut eval, &[gui_terminal]).unwrap(),
        Value::symbol("x"),
        "a live GUI terminal's type is its window-system symbol"
    );
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[gui_terminal]).unwrap(),
        Value::T,
        "(display-graphic-p (frame-terminal gui-frame)) is t on a GUI terminal"
    );

    let tty = eval
        .frame_manager_mut()
        .create_frame_on_terminal("tty", 1, 80, 25, scratch);
    eval.frame_manager_mut()
        .get_mut(tty)
        .expect("tty frame")
        .set_window_system(None);
    eval.frame_manager_mut().select_frame(tty);
    let tty_terminal = builtin_frame_terminal(&mut eval, &[Value::make_frame(tty.0)]).unwrap();
    assert_eq!(
        builtin_terminal_live_p(&mut eval, &[tty_terminal]).unwrap(),
        Value::T,
        "a live TTY terminal's type is t"
    );
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[tty_terminal]).unwrap(),
        Value::NIL,
        "(display-graphic-p (frame-terminal tty-frame)) is nil on a TTY"
    );
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[]).unwrap(),
        Value::NIL,
        "the no-argument form on the selected TTY frame agrees"
    );
    assert_eq!(
        builtin_display_graphic_p(&mut eval, &[Value::NIL]).unwrap(),
        Value::NIL
    );
}

#[test]
fn terminal_live_p_reports_a_frameless_gui_terminals_type() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::terminal::pure::{TerminalRuntimeConfig, ensure_terminal_runtime_owner};
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};

    // GNU src/terminal.c:443-480 (Fterminal_live_p): a live display terminal
    // answers its type from t->type regardless of how many frames it has --
    // Qx for output_x_window, Qns, Qw32, Qandroid, ... . A GUI terminal with
    // no frame on it must not degrade to t.
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let x11 = ensure_terminal_runtime_owner(
        0,
        "x11_terminal",
        TerminalRuntimeConfig::window_system(GraphicalDisplayIdentity::anonymous_connection(
            GraphicalBackend::X11,
        )),
    );
    assert_eq!(
        builtin_terminal_live_p(&mut eval, &[x11]).unwrap(),
        Value::symbol("x"),
        "a frameless live X terminal answers the X type, like GNU Qx"
    );
    let wayland = ensure_terminal_runtime_owner(
        1,
        "wayland_terminal",
        TerminalRuntimeConfig::window_system(GraphicalDisplayIdentity::anonymous_connection(
            GraphicalBackend::Wayland,
        )),
    );
    assert_eq!(
        builtin_terminal_live_p(&mut eval, &[wayland]).unwrap(),
        Value::symbol("neo"),
        "Neo's own winit GUI identity is `neo` in the graphic list"
    );
    let initial =
        ensure_terminal_runtime_owner(2, "initial_terminal", TerminalRuntimeConfig::inactive());
    assert_eq!(
        builtin_terminal_live_p(&mut eval, &[initial]).unwrap(),
        Value::T,
        "the initial termcap/termcap-like terminal still answers t"
    );
}

#[test]
fn display_queries_signal_for_a_deleted_terminal_like_gnu() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::terminal::pure::{
        TerminalRuntimeConfig, builtin_delete_terminal, ensure_terminal_runtime_owner,
    };
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};

    // GNU oracle (gnu-dead-terminal-probe.el on the pinned 31.1 build): after
    // the terminal is dead, display-graphic-p / display-planes /
    // display-selections-p all signal
    //   (error "Invalid argument #<terminal N> in ‘get-device-terminal’")
    // because framep-on-display's frames-on-display-list reaches
    // get-device-terminal (lisp/frame.el:1205-1215).
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let handle = ensure_terminal_runtime_owner(
        0,
        "x11_terminal",
        TerminalRuntimeConfig::window_system(GraphicalDisplayIdentity::anonymous_connection(
            GraphicalBackend::X11,
        )),
    );
    // FORCE: the public guard counts live active terminals; the unit runtime
    // has none, so the unforced call refuses. GNU's own forced deletion is the
    // state whose dead-handle behavior the oracle above records.
    builtin_delete_terminal(&mut eval, &[handle, Value::T]).expect("delete the graphical terminal");
    for query in [
        builtin_display_graphic_p
            as fn(&mut neovm_eval::emacs_core::eval::Context, &[Value]) -> EvalResult,
        builtin_display_planes,
        builtin_display_selections_p,
    ] {
        match query(&mut eval, &[handle]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                let message = sig
                    .data
                    .first()
                    .map(neovm_eval::emacs_core::print::print_value)
                    .unwrap_or_default();
                assert!(
                    message.contains("Invalid argument ")
                        && message.contains("get-device-terminal"),
                    "unexpected dead-terminal error: {message:?}"
                );
            }
            other => panic!("expected the GNU get-device-terminal error, got {other:?}"),
        }
    }
}

#[test]
fn display_graphic_p_uses_global_window_system_without_live_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("initial-window-system", Value::symbol("neo"));

    assert_eq!(builtin_display_graphic_p(&mut eval, &[]).unwrap(), Value::T);
    assert!(
        eval.frame_manager().frame_list().is_empty(),
        "display-graphic-p should not synthesize a frame when only the global backend is known"
    );
}

#[test]
fn eval_display_queries_reject_invalid_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let _ = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let result = builtin_display_pixel_width(&mut eval, &[Value::fixnum(999_999)]);
    assert!(result.is_err());
}

#[test]
fn eval_display_queries_string_designator_reports_missing_display() {
    crate::test_utils::init_test_tracing();
    fn assert_missing_display(result: EvalResult) {
        match result.kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(sig.data, vec![Value::string("Display x does not exist")]);
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }

    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    assert_missing_display(builtin_display_graphic_p(&mut eval, &[Value::string("x")]));
    assert_missing_display(builtin_display_pixel_width(
        &mut eval,
        &[Value::string("x")],
    ));
    assert_missing_display(builtin_display_pixel_height(
        &mut eval,
        &[Value::string("x")],
    ));
    assert_missing_display(builtin_display_mm_width(&mut eval, &[Value::string("x")]));
    assert_missing_display(builtin_display_mm_height(&mut eval, &[Value::string("x")]));
    assert_missing_display(builtin_display_screens(&mut eval, &[Value::string("x")]));
    // No `display-color-cells' row: it is lisp/frame.el:2966 and has no Rust
    // subr any more (DIVERGENCES.md 157).  Nor does its C neighbour stand in
    // for it here -- the two answer DIFFERENT errors, measured on GNU 31.0.90
    // `-Q --batch':
    //
    //     (display-color-cells "x")   => (error "Display x does not exist")
    //     (x-display-color-cells "x") => (error "Display x can't be opened")
    //
    // GNU's message in the first line is raised by `framep-on-display', the
    // Lisp its body opens with, not by the primitive its `memq' arm reaches --
    // so repointing this row at `x-display-color-cells' would assert the wrong
    // string.  Ours already answers GNU's second line.
    assert_missing_display(builtin_display_planes(&mut eval, &[Value::string("x")]));
    assert_missing_display(builtin_display_visual_class(
        &mut eval,
        &[Value::string("x")],
    ));
    assert_missing_display(builtin_display_backing_store(
        &mut eval,
        &[Value::string("x")],
    ));
    assert_missing_display(builtin_display_save_under(&mut eval, &[Value::string("x")]));
    assert_missing_display(builtin_display_selections_p(
        &mut eval,
        &[Value::string("x")],
    ));
}

#[test]
fn eval_display_monitor_errors_render_window_designators() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let _ = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let window =
        crate::emacs_core::window_cmds::builtin_selected_window(&mut eval, &vec![]).unwrap();

    let list_err = builtin_display_monitor_attributes_list(&mut eval, &[window])
        .expect_err("window designator should be rejected");
    let frame_err = builtin_frame_monitor_attributes(&mut eval, &[window])
        .expect_err("window designator should be rejected");

    for err in [list_err, frame_err] {
        match err.into_kind() {
            FlowKind::Signal(sig) => {
                assert_eq!(sig.symbol_name(), "error");
                match sig.data.as_slice() {
                    [val] => {
                        let msg = val
                            .as_utf8_str()
                            .expect("expected string payload")
                            .to_string();
                        assert!(msg.contains("get-device-terminal"));
                        assert!(msg.contains("#<window"));
                        assert!(msg.contains("*scratch*"));
                    }
                    other => panic!("unexpected signal payload: {other:?}"),
                }
            }
            other => panic!("expected signal, got {other:?}"),
        }
    }
}

#[test]
fn get_device_terminal_formatter_keeps_integer_literals() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let _ = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let window =
        crate::emacs_core::window_cmds::builtin_selected_window(&mut eval, &vec![]).unwrap();

    let rendered_window = format_get_device_terminal_arg_eval(&eval, &window);
    assert!(rendered_window.contains("#<window"));
    assert!(rendered_window.contains("*scratch*"));

    let rendered_integer = format_get_device_terminal_arg_eval(&eval, &Value::fixnum(1));
    assert_eq!(rendered_integer, "1");
}

#[test]
fn display_save_under_and_display_selections_p_shapes_and_errors() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());

    assert_eq!(
        builtin_display_save_under(&mut eval, &[]).unwrap(),
        Value::symbol("not-useful")
    );
    assert_eq!(
        builtin_display_save_under(&mut eval, &[Value::NIL]).unwrap(),
        Value::symbol("not-useful")
    );
    assert!(
        builtin_display_selections_p(&mut eval, &[])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_display_selections_p(&mut eval, &[Value::NIL])
            .unwrap()
            .is_nil()
    );

    match builtin_display_save_under(&mut eval, &[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Invalid argument 1 in ‘get-device-terminal’")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    match builtin_display_selections_p(&mut eval, &[Value::fixnum(1)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Invalid argument 1 in ‘get-device-terminal’")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    match builtin_display_save_under(&mut eval, &[Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments, got {other:?}"),
    }

    match builtin_display_selections_p(&mut eval, &[Value::NIL, Value::NIL]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments, got {other:?}"),
    }
}

#[test]
fn display_optional_capability_queries_match_color_shapes() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());

    for query in [
        builtin_display_grayscale_p
            as fn(&mut neovm_eval::emacs_core::eval::Context, &[Value]) -> EvalResult,
        builtin_display_mouse_p,
        builtin_display_popup_menus_p,
        builtin_display_symbol_keys_p,
    ] {
        assert!(query(&mut eval, &[]).unwrap().is_nil());
        assert!(query(&mut eval, &[Value::NIL]).unwrap().is_nil());
        assert!(
            query(&mut eval, &[terminal_handle_value()])
                .unwrap()
                .is_nil()
        );

        match query(&mut eval, &[Value::fixnum(1)]).kinded() {
            Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "error"),
            other => panic!("expected error signal, got {other:?}"),
        }

        match query(&mut eval, &[Value::string("x")]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(sig.data, vec![Value::string("Display x does not exist")]);
            }
            other => panic!("expected error signal, got {other:?}"),
        }
    }

    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    assert!(
        builtin_display_grayscale_p(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_display_mouse_p(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_display_popup_menus_p(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_display_symbol_keys_p(&mut eval, &[Value::make_frame(frame_id)])
            .unwrap()
            .is_nil()
    );
}

#[test]
fn display_supports_face_attributes_p_arity_and_nil_result() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let attrs = Value::list(vec![Value::symbol(":weight"), Value::symbol("bold")]);
    assert!(
        builtin_display_supports_face_attributes_p(&mut eval, &[attrs])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_display_supports_face_attributes_p(&mut eval, &[attrs, Value::fixnum(999_999)])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_display_supports_face_attributes_p(&mut eval, &[Value::fixnum(1)])
            .unwrap()
            .is_nil()
    );

    match builtin_display_supports_face_attributes_p(&mut eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments, got {other:?}"),
    }
    match builtin_display_supports_face_attributes_p(&mut eval, &[attrs, Value::NIL, Value::NIL])
        .kinded()
    {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments, got {other:?}"),
    }
}

#[test]
fn display_supports_face_attributes_p_uses_live_gui_font_capabilities() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("gui-face-support", 800, 600, scratch);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(frame_id);
    eval.set_display_host(Box::new(ItalicCapableDisplayHost));

    let attrs = Value::list(vec![Value::keyword("slant"), Value::symbol("italic")]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[attrs]).unwrap(),
        Value::T,
        "a GUI host that realizes the requested italic font must report the face spec as supported",
    );
}

#[test]
fn display_supports_face_attributes_p_ignores_fresh_handles_for_the_same_font() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("gui-face-support-same-font", 800, 600, scratch);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(frame_id);
    eval.set_display_host(Box::new(FreshIdSameFontDisplayHost::default()));

    let attrs = Value::list(vec![
        Value::keyword("family"),
        Value::string("Definitely Missing Font"),
    ]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[attrs]).unwrap(),
        Value::NIL,
        "fresh native handles for the same opened font must not make an unavailable font look supported",
    );
}

#[test]
fn display_supports_face_attributes_p_reports_gui_wave_underline() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("gui-face-support-wave-underline", 800, 600, scratch);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(frame_id);
    eval.set_display_host(Box::new(FreshIdSameFontDisplayHost::default()));

    let attrs = Value::list(vec![
        Value::keyword("underline"),
        Value::list(vec![Value::keyword("style"), Value::symbol("wave")]),
    ]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[attrs]).unwrap(),
        Value::T,
        "the graphical renderer supports Flyspell's wave underline without changing fonts",
    );
}

#[test]
fn display_supports_face_attributes_p_requires_every_gui_attribute_to_be_supported() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("gui-face-support-mixed-request", 800, 600, scratch);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(frame_id);
    eval.set_display_host(Box::new(FreshIdSameFontDisplayHost::default()));

    let attrs = Value::list(vec![
        Value::keyword("underline"),
        Value::list(vec![Value::keyword("style"), Value::symbol("wave")]),
        Value::keyword("family"),
        Value::string("Definitely Missing Font"),
    ]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[attrs]).unwrap(),
        Value::NIL,
        "a supported decoration must not hide an unsupported font request",
    );
}

#[test]
fn display_supports_face_attributes_p_rejects_gui_attribute_equal_to_default() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let mut default_face = eval.face_table().resolve("default");
    default_face.extend = Some(true);
    eval.face_table_mut().define("default", default_face);

    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame_id = eval.frame_manager_mut().create_frame(
        "gui-face-support-default-equality",
        800,
        600,
        scratch,
    );
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(frame_id);
    eval.set_display_host(Box::new(FreshIdSameFontDisplayHost::default()));

    let attrs = Value::list(vec![Value::keyword("extend"), Value::T]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[attrs]).unwrap(),
        Value::NIL,
        "an explicitly requested decoration equal to the default is not a visible difference",
    );
}

#[test]
fn display_supports_face_attributes_p_uses_graphical_host_capabilities() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("gui-face-support-no-decorations", 800, 600, scratch);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(frame_id);
    // This host opts into italic font materialization only; the default
    // DisplayHost capability answer for graphical decorations is false.
    eval.set_display_host(Box::new(ItalicCapableDisplayHost));

    let attrs = Value::list(vec![
        Value::keyword("underline"),
        Value::list(vec![Value::keyword("style"), Value::symbol("wave")]),
    ]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[attrs]).unwrap(),
        Value::NIL,
        "core must ask the concrete graphical host instead of assuming renderer capabilities",
    );
}

#[test]
fn display_supports_face_attributes_p_accepts_disabling_nondefault_gui_decoration() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let mut default_face = eval.face_table().resolve("default");
    default_face.underline = crate::face::FaceDecoration::Enabled(crate::face::Underline {
        style: crate::face::UnderlineStyle::Line,
        color: None,
        position: crate::face::UnderlinePosition::FontMetric,
    });
    eval.face_table_mut().define("default", default_face);

    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame_id = eval.frame_manager_mut().create_frame(
        "gui-face-support-disable-decoration",
        800,
        600,
        scratch,
    );
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(frame_id);
    eval.set_display_host(Box::new(FreshIdSameFontDisplayHost::default()));

    let attrs = Value::list(vec![Value::keyword("underline"), Value::NIL]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[attrs]).unwrap(),
        Value::T,
        "explicitly removing a default decoration is a representable visible difference",
    );
}

#[test]
fn old_style_menu_help_keeps_the_real_submenu_definition() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let submenu = neovm_eval::emacs_core::eval::keymap_lookup::make_sparse_list_keymap();
    let definition = Value::cons(
        Value::string("Parent"),
        Value::cons(Value::string("Open child choices"), submenu),
    );

    let menu = neovm_eval::emacs_core::eval::keymap_lookup::make_sparse_list_keymap();
    neovm_eval::emacs_core::eval::keymap_lookup::list_keymap_define(
        menu,
        Value::symbol("parent"),
        definition,
        neovm_value::tagged::SymbolMode::Bare,
    );
    let resolved = crate::emacs_core::menu::resolve_popup(
        &mut eval,
        menu,
        crate::emacs_core::menu::MenuSurface::Terminal,
    )
    .unwrap();
    let entry = &resolved.panes()[0].entries()[0];

    assert_eq!(entry.help.as_deref(), Some("Open child choices"));
    assert!(
        entry.submenu(),
        "GNU parse_menu_item removes the old-format help cell before reading DEF"
    );
}

#[test]
fn tty_menu_help_tracker_distinguishes_no_publication_from_a_clear() {
    let mut help = super::TtyMenuHelpTracker::default();

    assert_eq!(help.select(None), super::TtyMenuHelpUpdate::Unchanged);
    assert_eq!(
        help.select(Some("First help")),
        super::TtyMenuHelpUpdate::Show("First help".to_owned())
    );
    assert_eq!(
        help.select(Some("First help")),
        super::TtyMenuHelpUpdate::Unchanged
    );
    assert_eq!(help.select(None), super::TtyMenuHelpUpdate::Clear);
}

// ---------------------------------------------------------------------------
// display-supports-face-attributes-p on a TTY frame
// ---------------------------------------------------------------------------

/// GNU `tty_supports_face_attributes_p` (src/xfaces.c) answers this predicate on
/// a terminal frame from the terminal's own capabilities (`tty_capable_p`), so a
/// package asking whether it may use bold or underline in `-nw` gets the same
/// answer GNU gives. neomacs implemented only the GUI branch and returned nil for
/// everything on a tty -- verified against GNU 31 under TERM=screen-256color,
/// where GNU reports bold and underline supported and italic not.
#[test]
fn tty_frame_uses_terminal_capabilities_even_with_a_frontend_host() {
    use neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities;

    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    // A terminal frame must exist, as it always does in a real session.
    let buffer = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame = eval.frame_manager_mut().create_frame("F1", 80, 25, buffer);
    eval.frame_manager_mut().select_frame(frame);
    // The live `-nw` frontend installs a display host for popup interaction.
    // That integration object does not turn its frame into a window-system
    // frame: GNU dispatches this predicate from `is_tty_frame (f)`.
    eval.set_display_host(Box::new(ItalicCapableDisplayHost));
    // screen-256color: bold, dim, underline and standout, but no `sitm' and no
    // `smxx'.
    crate::emacs_core::terminal::pure::configure_terminal_runtime(
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::interactive(
            Some("screen-256color".to_string()),
            TtyAttributeCapabilities {
                italic_sequence: None,
                strike_through_sequence: None,
                styled_underline: None,
                ..TtyAttributeCapabilities::full()
            },
        ),
    );

    let supported = |eval: &mut neovm_eval::emacs_core::eval::Context, attrs: Vec<Value>| -> bool {
        builtin_display_supports_face_attributes_p(eval, &[Value::list(attrs)])
            .expect("predicate should not signal")
            .is_truthy()
    };

    assert!(
        supported(
            &mut eval,
            vec![Value::keyword("weight"), Value::symbol("bold")]
        ),
        "bold is supported: the terminal has `md'"
    );
    assert!(
        supported(&mut eval, vec![Value::keyword("underline"), Value::T]),
        "underline is supported: the terminal has `us'"
    );
    assert!(
        !supported(
            &mut eval,
            vec![Value::keyword("slant"), Value::symbol("italic")]
        ),
        "italic is NOT supported: the terminal has no `sitm'"
    );
    assert!(
        !supported(&mut eval, vec![Value::keyword("strike-through"), Value::T]),
        "strike-through is NOT supported: the terminal has no `smxx'"
    );
    // GNU rejects these outright on a tty, whatever the capabilities say.
    assert!(
        !supported(&mut eval, vec![Value::keyword("height"), Value::fixnum(2)]),
        ":height is meaningless on a tty"
    );
    assert!(
        !supported(
            &mut eval,
            vec![Value::keyword("family"), Value::string("Monospace")]
        ),
        ":family is meaningless on a tty"
    );
    // "Same as the default face" is not support, per GNU's early returns.
    assert!(
        !supported(
            &mut eval,
            vec![Value::keyword("weight"), Value::symbol("normal")]
        ),
        "the default weight is not a supported difference"
    );

    crate::emacs_core::terminal::pure::reset_terminal_runtime();
}

#[test]
fn display_supports_face_attributes_p_accepts_nested_face_refs_like_magit_supports_box() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("gui-face-ref-support", 800, 600, scratch);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(frame_id);
    eval.set_display_host(Box::new(FreshIdSameFontDisplayHost::default()));

    // Issue #1318: Magit's `magit-branch-remote-head` writes
    // `(((supports (:box t))) :inherit magit-branch-remote :box t)`.
    // `face-spec-set-match-display` passes `options = '((:box t))` (a list of
    // face-refs containing a plist) to `display-supports-face-attributes-p`.
    let nested_box = Value::list(vec![Value::list(vec![Value::keyword("box"), Value::T])]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[nested_box]).unwrap(),
        Value::T,
        "GUI frame must report nested face-ref `'((:box t))` as supported"
    );

    // Deeply nested list of face-refs with multiple plists.
    let multi_nested = Value::list(vec![
        Value::list(vec![Value::keyword("box"), Value::T]),
        Value::list(vec![Value::keyword("underline"), Value::T]),
    ]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[multi_nested]).unwrap(),
        Value::T,
        "GUI frame must merge every face-ref in a list"
    );

    // Legacy `(foreground-color . "red")` cons form, both bare and nested.
    let legacy_fg = Value::cons(Value::symbol("foreground-color"), Value::string("red"));
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[legacy_fg]).unwrap(),
        Value::T,
        "legacy `(foreground-color . \"red\")` cons form must be merged"
    );
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[Value::list(vec![legacy_fg])])
            .unwrap(),
        Value::T,
        "nested legacy `(foreground-color . \"red\")` list form must be merged"
    );

    // Head-wins precedence in a list of face-refs (GNU `merge_face_ref` merges
    // CDR first, then CAR). Set default foreground to `"blue"`.
    let mut default_face = eval.face_table().resolve("default");
    default_face.foreground = crate::face::Color::parse("blue");
    eval.face_table_mut().define("default", default_face);

    let head_red_tail_blue = Value::list(vec![
        Value::list(vec![Value::keyword("foreground"), Value::string("red")]),
        Value::list(vec![Value::keyword("foreground"), Value::string("blue")]),
    ]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[head_red_tail_blue]).unwrap(),
        Value::T,
        "head `\"red\"` overrides tail `\"blue\"`, differing from default `\"blue\"`"
    );

    let head_blue_tail_red = Value::list(vec![
        Value::list(vec![Value::keyword("foreground"), Value::string("blue")]),
        Value::list(vec![Value::keyword("foreground"), Value::string("red")]),
    ]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[head_blue_tail_red]).unwrap(),
        Value::NIL,
        "head `\"blue\"` overrides tail `\"red\"`, matching default `\"blue\"`"
    );

    // Named face symbol (`italic`) and `:inherit` inside an inline plist.
    eval.set_display_host(Box::new(ItalicCapableDisplayHost));
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[Value::symbol("italic")]).unwrap(),
        Value::T,
        "named face symbol `italic` must be resolved through GNU `merge_face_ref`"
    );
    let inherit_italic = Value::list(vec![Value::keyword("inherit"), Value::symbol("italic")]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[inherit_italic]).unwrap(),
        Value::T,
        "inline `(:inherit italic)` must be resolved through GNU `merge_face_ref`"
    );
}

#[test]
fn display_supports_face_attributes_p_nested_face_refs_on_tty_frame() {
    use neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities;

    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let buffer = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame = eval.frame_manager_mut().create_frame("F1", 80, 25, buffer);
    eval.frame_manager_mut().select_frame(frame);
    crate::emacs_core::terminal::pure::configure_terminal_runtime(
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::interactive(
            Some("screen-256color".to_string()),
            TtyAttributeCapabilities {
                italic_sequence: None,
                strike_through_sequence: None,
                styled_underline: None,
                ..TtyAttributeCapabilities::full()
            },
        ),
    );

    // Nested `'((:box t))` must remain unsupported on a TTY frame (so Magit
    // falls back to `:inverse-video t` in `-nw`).
    let nested_box = Value::list(vec![Value::list(vec![Value::keyword("box"), Value::T])]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[nested_box]).unwrap(),
        Value::NIL,
        "TTY frame does not support `:box` even when wrapped in `'((:box t))`"
    );

    // Nested `'((:weight bold))` and bare named face `'bold` ARE supported on
    // a bold-capable TTY frame.
    let nested_bold = Value::list(vec![Value::list(vec![
        Value::keyword("weight"),
        Value::symbol("bold"),
    ])]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[nested_bold]).unwrap(),
        Value::T,
        "TTY frame must support nested `'((:weight bold))`"
    );
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[Value::symbol("bold")]).unwrap(),
        Value::T,
        "TTY frame must support named face `'bold`"
    );
    // Named face `'italic` is NOT supported when `sitm` is absent.
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[Value::symbol("italic")]).unwrap(),
        Value::NIL,
        "TTY frame without `sitm` must reject named face `'italic`"
    );

    crate::emacs_core::terminal::pure::reset_terminal_runtime();
}

#[test]
fn display_supports_face_attributes_p_filtered_reset_and_display_name_lookup() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("gui-display-lookup", 800, 600, scratch);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("GUI frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.set_parameter(Value::symbol("display"), Value::string(":42"));
    }
    eval.frame_manager_mut().select_frame(frame_id);
    eval.set_display_host(Box::new(FreshIdSameFontDisplayHost::default()));

    // `(:filtered nil (:box t))` matches.
    let filtered_match = Value::list(vec![
        Value::keyword("filtered"),
        Value::NIL,
        Value::list(vec![Value::keyword("box"), Value::T]),
    ]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[filtered_match]).unwrap(),
        Value::T,
        "`(:filtered nil (:box t))` must evaluate its inner face-ref"
    );

    // `(:filtered (:window foo bar) (:extend t))` does not match without a
    // window, so when combined with `(:box t)` (while `default` has
    // `:extend t`), only `(:box t)` applies and the query still succeeds.
    // If the `:window` filter had mistakenly matched, `:extend t` would match
    // `default` and reject the query.
    let mut default_face = eval.face_table().resolve("default");
    default_face.extend = Some(true);
    eval.face_table_mut().define("default", default_face);
    let filtered_window_plus_box = Value::list(vec![
        Value::list(vec![
            Value::keyword("filtered"),
            Value::list(vec![
                Value::keyword("window"),
                Value::symbol("foo"),
                Value::symbol("bar"),
            ]),
            Value::list(vec![Value::keyword("extend"), Value::T]),
        ]),
        Value::list(vec![Value::keyword("box"), Value::T]),
    ]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[filtered_window_plus_box]).unwrap(),
        Value::T,
        "`(:filtered (:window ...))` must not apply its inner face-ref without a window"
    );

    // String DISPLAY parameter resolves to the matching live frame.
    let nested_box = Value::list(vec![Value::list(vec![Value::keyword("box"), Value::T])]);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[nested_box, Value::string(":42")])
            .unwrap(),
        Value::T,
        "display name string `:42` must find the live GUI frame on that display"
    );
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[nested_box, Value::string(":99")])
            .unwrap(),
        Value::NIL,
        "unknown display name string must return nil"
    );

    // Named face with `:box reset` expands `'reset` to `default`'s `:box` (nil),
    // which matches `default` and therefore reports unsupported (`nil`).
    crate::emacs_core::xfaces::builtin_internal_make_lisp_face(
        &mut eval,
        &[
            Value::symbol("test-reset-box"),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("test-reset-box"),
            Value::keyword("box"),
            Value::symbol("reset"),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[Value::symbol("test-reset-box")])
            .unwrap(),
        Value::NIL,
        "a named face whose attribute is `'reset` equals default and is not a visible difference"
    );

    // GNU `xfaces.c:5742`: when `noninteractive` is non-nil, short-circuit to
    // `nil` before touching `merge_face_ref` (so `:height` lambdas do not run).
    eval.set_variable("noninteractive", Value::T);
    assert_eq!(
        builtin_display_supports_face_attributes_p(&mut eval, &[nested_box]).unwrap(),
        Value::NIL,
        "noninteractive mode must short-circuit display-supports-face-attributes-p to nil"
    );
}

#[test]
fn a_nil_message_prints_an_empty_line_in_batch_unless_the_cursor_is_in_the_echo_area() {
    // GNU `message_to_stderr' (src/xdisp.c:12579-12602) writes the message text
    // only when it is a string, then emits the trailing newline
    // `if (STRINGP (m) || !cursor_in_echo_area)'.  Its own comment says the
    // consequence: "Log the message M to stderr.  Log an empty line if M is not
    // a string."
    //
    // `(message nil)' reaches it through Fmessage's nil arm -> message1 (0) ->
    // message3 (Qnil) -> message3_nolog -> message_to_stderr, so an echo-area
    // clear is NOT silent in batch.  Measured under GNU 31.0.90
    // (tmp/coord-echo-probe2.el): `(message nil)' emits one blank line, and a
    // keyboard macro emits one per keystroke because the command loop clears
    // the echo area per iteration.
    crate::test_utils::init_test_tracing();
    use neovm_eval::emacs_core::builtins::misc_pure::stderr_message_ends_with_newline;

    // A string message always ends with a newline, whatever the cursor does.
    assert!(stderr_message_ends_with_newline(true, false));
    assert!(stderr_message_ends_with_newline(true, true));
    // A nil message prints the bare newline only when the cursor is not in the
    // echo area -- this is the arm that was missing entirely.
    assert!(stderr_message_ends_with_newline(false, false));
    assert!(!stderr_message_ends_with_newline(false, true));
}
#[test]
fn native_menu_result_rejects_a_previous_session_or_revision() {
    crate::test_utils::init_test_tracing();
    use neomacs_display_protocol::menu::MenuToken;
    let expected = MenuToken {
        session: 42,
        revision: 3,
    };
    let keys = |session, revision| {
        vec![Value::list(vec![
            Value::symbol("menu-selection"),
            Value::fixnum(1),
            Value::fixnum(session),
            Value::fixnum(revision),
        ])]
    };
    assert!(matches!(
        super::popup_menu_selection(&keys(41, 3), expected),
        Some(super::NativePopupSelection::Stale)
    ));
    assert!(matches!(
        super::popup_menu_selection(&keys(42, 2), expected),
        Some(super::NativePopupSelection::Stale)
    ));
    assert!(matches!(
        super::popup_menu_selection(&keys(42, 3), expected),
        Some(super::NativePopupSelection::Entry(1))
    ));
}
#[test]
fn classify_ns_hide_emacs_arg_matches_gnu_contract() {
    crate::test_utils::init_test_tracing();
    use neomacs_display_protocol::NsApplicationHideAction;

    assert_eq!(
        super::classify_ns_hide_emacs_arg(Value::NIL),
        NsApplicationHideAction::Unhide
    );
    assert_eq!(
        super::classify_ns_hide_emacs_arg(Value::symbol("activate")),
        NsApplicationHideAction::Activate
    );
    assert_eq!(
        super::classify_ns_hide_emacs_arg(Value::symbol("activate-front")),
        NsApplicationHideAction::ActivateFront
    );
    assert_eq!(
        super::classify_ns_hide_emacs_arg(Value::T),
        NsApplicationHideAction::Hide
    );
    assert_eq!(
        super::classify_ns_hide_emacs_arg(Value::fixnum(1)),
        NsApplicationHideAction::Hide
    );
    assert_eq!(
        super::classify_ns_hide_emacs_arg(Value::symbol("other")),
        NsApplicationHideAction::Hide
    );
}

#[test]
fn build_ns_file_panel_request_matches_gnu_contract() {
    crate::test_utils::init_test_tracing();
    use neomacs_display_protocol::NsFilePanelKind;

    // 1. Save panel: mustmatch nil, dir-only-p nil; falls back to default-directory.
    let save = super::build_ns_file_panel_request(
        Value::string("Save As"),
        Some(Value::NIL),
        Some(Value::NIL),
        Some(Value::string("/nonexistent/dir/report.txt")),
        Some(Value::NIL),
        Some("/tmp"),
    );
    assert_eq!(save.kind, NsFilePanelKind::Save);
    assert_eq!(save.prompt.as_deref(), Some("Save As"));
    assert_eq!(save.directory.as_deref(), Some("/tmp"));
    assert_eq!(save.initial_name.as_deref(), Some("report.txt"));

    // 2. Open file panel: mustmatch t, dir-only-p nil; init pointing to an existing
    //    directory produces empty/None initial name (GNU nsfns.m:1836).
    let open = super::build_ns_file_panel_request(
        Value::string("Select File to Load"),
        Some(Value::string("/var")),
        Some(Value::T),
        Some(Value::string("/tmp")),
        Some(Value::NIL),
        Some("/fallback"),
    );
    assert_eq!(open.kind, NsFilePanelKind::OpenFile);
    assert_eq!(open.prompt.as_deref(), Some("Select File to Load"));
    assert_eq!(open.directory.as_deref(), Some("/var"));
    assert_eq!(open.initial_name, None);

    // 3. Open directory panel: dir-only-p t takes precedence over mustmatch; non-string prompt -> None.
    let dir_only = super::build_ns_file_panel_request(
        Value::NIL,
        None,
        Some(Value::NIL),
        None,
        Some(Value::T),
        Some("/tmp"),
    );
    assert_eq!(dir_only.kind, NsFilePanelKind::OpenDirectory);
    assert_eq!(dir_only.prompt, None);
    assert_eq!(dir_only.directory.as_deref(), Some("/tmp"));
    assert_eq!(dir_only.initial_name, None);
}

#[test]
#[cfg(not(windows))]
fn x_synchronize_matches_gnu_x11_and_batch_contract() {
    use crate::emacs_core::terminal::pure::{
        TerminalRuntimeConfig, configure_terminal_runtime, reset_terminal_runtime,
        reset_terminal_thread_locals,
    };

    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();

    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let tty_frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let tty_frame = Value::make_frame(tty_frame_id.0);
    let tty_term = terminal_handle_value();

    // Batch / TTY context: matches GNU xfns.c:172-205 check_x_display_info.
    for (args, expected_sym, expected_data) in [
        (
            vec![Value::T],
            "error",
            vec![Value::string("X windows are not in use or not initialized")],
        ),
        (
            vec![Value::NIL, Value::NIL],
            "error",
            vec![Value::string("X windows are not in use or not initialized")],
        ),
        (
            vec![Value::T, tty_frame],
            "error",
            vec![Value::string("Window system frame should be used")],
        ),
        (
            vec![Value::T, tty_term],
            "error",
            vec![Value::string("Terminal 0 is not an X display")],
        ),
        (
            vec![Value::T, Value::string(":99999")],
            "error",
            vec![Value::string("Display :99999 can’t be opened")],
        ),
        (
            vec![Value::T, Value::fixnum(42)],
            "wrong-type-argument",
            vec![Value::symbol("frame-live-p"), Value::fixnum(42)],
        ),
    ] {
        match builtin_x_synchronize(&mut eval, &args).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), expected_sym);
                assert_eq!(sig.data, expected_data);
            }
            other => panic!("expected signal {expected_sym}, got {other:?}"),
        }
    }

    // Active X11 GUI display: nil, omitted, live GUI frame, live GUI terminal,
    // and matching display name all return nil; unknown display / non-frame
    // still signal GNU errors.
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":245",
        )
        .unwrap(),
    ));
    let gui_frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let gui_frame = Value::make_frame(gui_frame_id.0);
    eval.set_variable("initial-window-system", Value::NIL);
    eval.set_variable("window-system", Value::symbol(gui_window_system_symbol()));
    eval.frame_manager_mut()
        .get_mut(gui_frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));
    let gui_term = terminal_handle_value();

    for args in [
        vec![Value::T],
        vec![Value::NIL],
        vec![Value::T, Value::NIL],
        vec![Value::T, gui_frame],
        vec![Value::T, gui_term],
        vec![Value::T, Value::string(":245")],
    ] {
        assert_eq!(builtin_x_synchronize(&mut eval, &args).unwrap(), Value::NIL);
    }

    match builtin_x_synchronize(&mut eval, &[Value::T, Value::string(":99999")]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Display :99999 can’t be opened")]
            );
        }
        other => panic!("expected Display :99999 error, got {other:?}"),
    }
    match builtin_x_synchronize(&mut eval, &[Value::T, Value::fixnum(42)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(42)]
            );
        }
        other => panic!("expected frame-live-p error, got {other:?}"),
    }

    reset_terminal_runtime();
    reset_terminal_thread_locals();
}

#[test]
fn popup_menu_position_resolves_window_posn_spaces_to_frame_pixels() {
    use crate::window::geometry::PresentationId;
    use crate::window::{
        DisplayFrameManagerExt, DisplayFrameTestExt, SplitDirection, SplitPlacement,
    };
    use neomacs_display_protocol::Rect;
    use neomacs_display_protocol::frame_glyphs::PresentedWindowRegions;
    use neovm_eval::emacs_core::eval::data::window_state::WindowDisplaySnapshot;

    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buf = eval.buffer_manager_mut().create_buffer("popup-anchor");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("popup-anchor", 800, 600, buf);
    let top_left = eval.frame_manager().get(frame_id).unwrap().selected_window;
    let right = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            top_left,
            SplitDirection::Horizontal,
            buf,
            None,
            SplitPlacement::AfterTarget,
        )
        .expect("horizontal split");
    let bottom_right = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            right,
            SplitDirection::Vertical,
            buf,
            None,
            SplitPlacement::AfterTarget,
        )
        .expect("vertical split");

    // Publish concrete geometry for the bottom-right window:
    // outer = (400, 300, 400, 280), left fringe 12, tab-line 20, header-line 18
    // -> text_body origin = (412, 338).
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_and_activate_display_presentation_for_test(
                PresentationId::new(11),
                vec![WindowDisplaySnapshot {
                    window_id: bottom_right,
                    regions: PresentedWindowRegions {
                        outer: Rect::new(400.0, 300.0, 400.0, 280.0),
                        text_body: Rect::new(412.0, 338.0, 388.0, 222.0),
                        tab_line: Some(Rect::new(400.0, 300.0, 400.0, 20.0)),
                        header_line: Some(Rect::new(400.0, 320.0, 400.0, 18.0)),
                        mode_line: Some(Rect::new(400.0, 560.0, 400.0, 20.0)),
                        left_fringe: Some(Rect::new(400.0, 338.0, 12.0, 222.0)),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    text_area_left_offset: 12,
                    tab_line_height: 20,
                    header_line_height: 18,
                    mode_line_height: 20,
                    ..Default::default()
                }],
            )
            .unwrap();
    }

    let win_val = Value::make_window(bottom_right.0);
    let frame_val = Value::make_frame(frame_id.0);
    let mouse_event = |posn_or_area: Value, x: i64, y: i64| {
        Value::list(vec![
            Value::symbol("down-mouse-3"),
            Value::list(vec![
                win_val,
                posn_or_area,
                Value::cons(Value::fixnum(x), Value::fixnum(y)),
                Value::fixnum(0),
            ]),
        ])
    };

    // 1. Text-area click: POSN_POSN is a buffer position -> adds text_body origin (412, 338).
    let text_pos = popup_menu_position(&mut eval, mouse_event(Value::fixnum(42), 50, 60)).unwrap();
    assert_eq!(text_pos.frame, frame_id);
    assert_eq!(
        text_pos.estimated_origin(),
        neomacs_display_protocol::Point::new(462.0, 398.0)
    );

    // 2. Chrome line click (header-line / mode-line): adds outer origin (400, 300).
    let header_pos =
        popup_menu_position(&mut eval, mouse_event(Value::symbol("header-line"), 50, 25)).unwrap();
    assert_eq!(
        header_pos.estimated_origin(),
        neomacs_display_protocol::Point::new(450.0, 325.0)
    );
    let mode_pos =
        popup_menu_position(&mut eval, mouse_event(Value::symbol("mode-line"), 50, 265)).unwrap();
    assert_eq!(
        mode_pos.estimated_origin(),
        neomacs_display_protocol::Point::new(450.0, 565.0)
    );

    // 3. Fringe/margin click: GNU x_popup_menu_1 does not distinguish these from
    //    other non-fixnum POSN_POSN values, so it adds outer origin (400, 300).
    let fringe_pos =
        popup_menu_position(&mut eval, mouse_event(Value::symbol("left-fringe"), 6, 60)).unwrap();
    assert_eq!(
        fringe_pos.estimated_origin(),
        neomacs_display_protocol::Point::new(406.0, 360.0)
    );

    // 4. ((X Y) WINDOW): offsets from the window's outer corner (400, 300).
    let xy_win = Value::list(vec![
        Value::list(vec![Value::fixnum(10), Value::fixnum(20)]),
        win_val,
    ]);
    let xy_win_pos = popup_menu_position(&mut eval, xy_win).unwrap();
    assert_eq!(
        xy_win_pos.estimated_origin(),
        neomacs_display_protocol::Point::new(410.0, 320.0)
    );

    // 5. ((X Y) FRAME): frame pixels directly, no window offset added.
    let xy_frame = Value::list(vec![
        Value::list(vec![Value::fixnum(10), Value::fixnum(20)]),
        frame_val,
    ]);
    let xy_frame_pos = popup_menu_position(&mut eval, xy_frame).unwrap();
    assert_eq!(xy_frame_pos.frame, frame_id);
    assert_eq!(
        xy_frame_pos.estimated_origin(),
        neomacs_display_protocol::Point::new(10.0, 20.0)
    );

    // 6. `t`, frame-bar heads, and nil (X . Y) fall back to recorded mouse position.
    eval.command_loop_mut()
        .keyboard
        .set_mouse_pixel_position(Some(frame_id), 222, 333);
    for pos in [
        Value::T,
        Value::list(vec![Value::symbol("tab-bar")]),
        Value::list(vec![
            Value::symbol("down-mouse-1"),
            Value::list(vec![
                win_val,
                Value::symbol("tool-bar"),
                Value::cons(Value::NIL, Value::NIL),
                Value::fixnum(0),
            ]),
        ]),
    ] {
        let resolved = popup_menu_position(&mut eval, pos).unwrap();
        assert_eq!(
            resolved.estimated_origin(),
            neomacs_display_protocol::Point::new(222.0, 333.0)
        );
    }

    // 7. Window without a published snapshot falls back to `window_part_geometry_from`.
    let fallback_pos = popup_menu_position(
        &mut eval,
        Value::list(vec![
            Value::list(vec![Value::fixnum(15), Value::fixnum(25)]),
            Value::make_window(top_left.0),
        ]),
    )
    .unwrap();
    assert_eq!(fallback_pos.frame, frame_id);
    assert_eq!(
        fallback_pos.estimated_origin(),
        neomacs_display_protocol::Point::new(15.0, 25.0)
    );

    // 8. x-popup-dialog accepts a live window, ((X Y) WINDOW), and a mouse event.
    let dlg_contents = Value::list(vec![
        Value::string("Confirm"),
        Value::cons(Value::string("Yes"), Value::T),
    ]);
    for pos in [
        win_val,
        xy_win,
        mouse_event(Value::fixnum(42), 50, 60),
        frame_val,
        Value::T,
    ] {
        assert!(
            builtin_x_popup_dialog(&mut eval, &[pos, dlg_contents])
                .unwrap()
                .is_nil()
        );
    }

    // 9. Error conditions match GNU: dead window -> window-live-p, non-window -> windowp,
    //    non-integer -> integerp.
    assert!(
        eval.frame_manager_mut()
            .delete_window(frame_id, bottom_right)
    );
    match popup_menu_position(&mut eval, mouse_event(Value::fixnum(1), 5, 5)).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("window-live-p"), win_val]);
        }
        other => panic!("expected window-live-p for dead window, got {other:?}"),
    }
    match builtin_x_popup_dialog(&mut eval, &[win_val, dlg_contents]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("window-live-p"), win_val]);
        }
        other => panic!("expected window-live-p for dialog dead window, got {other:?}"),
    }
    let bad_window = Value::list(vec![
        Value::list(vec![Value::fixnum(1), Value::fixnum(2)]),
        Value::fixnum(99),
    ]);
    match popup_menu_position(&mut eval, bad_window).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("windowp"), Value::fixnum(99)]);
        }
        other => panic!("expected windowp, got {other:?}"),
    }
    let bad_coord = Value::list(vec![
        Value::list(vec![Value::string("bad"), Value::fixnum(2)]),
        frame_val,
    ]);
    match popup_menu_position(&mut eval, bad_coord).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("integerp"), Value::string("bad")]
            );
        }
        other => panic!("expected integerp, got {other:?}"),
    }

    // 10. The frame-bar cadr test accepts only `tab-bar` (src/menu.c:1136-1137),
    //     so `(foo menu-bar)` and `(foo tool-bar)` fall through to the event
    //     decode, whose `POSN_*` reads signal. GNU 31.1 (linux-gtk3 oracle):
    //     (wrong-type-argument listp menu-bar) and listp tool-bar.
    for (name, bar) in [
        ("(foo menu-bar)", "menu-bar"),
        ("(foo tool-bar)", "tool-bar"),
    ] {
        let position = Value::list(vec![Value::symbol("foo"), Value::symbol(bar)]);
        match popup_menu_position(&mut eval, position).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(
                    sig.symbol_name(),
                    "wrong-type-argument",
                    "{name}: GNU signals listp"
                );
                assert_eq!(sig.data, vec![Value::symbol("listp"), Value::symbol(bar)]);
            }
            other => panic!("{name}: expected (wrong-type-argument listp {bar}), got {other:?}"),
        }
    }
    // `(foo tab-bar)` is the one cadr that means the current mouse position.
    let tab_bar_cadr = Value::list(vec![Value::symbol("foo"), Value::symbol("tab-bar")]);
    assert!(
        matches!(
            decode_popup_position(&eval, tab_bar_cadr),
            Ok(PopupPosition::CurrentMouse)
        ),
        "(foo tab-bar) must decode to the current mouse position"
    );

    // 11. `EVENT_START` is safe and yields nil for `(foo . 5)`, so x and y are
    //     nil and the mouse's current position stands in. GNU: nil.
    let improper_tail = Value::cons(Value::symbol("foo"), Value::fixnum(5));
    assert!(
        matches!(
            decode_popup_position(&eval, improper_tail),
            Ok(PopupPosition::CurrentMouse)
        ),
        "(foo . 5) must decode to the current mouse position, as GNU does"
    );
    // After `EVENT_START` the reads signal: GNU answers listp 5 for `(foo 5)`
    // and listp 6 for `(5 6)`.
    for position in [
        Value::list(vec![Value::symbol("foo"), Value::fixnum(5)]),
        Value::list(vec![Value::fixnum(5), Value::fixnum(6)]),
    ] {
        let bad = position.cons_cdr().cons_car();
        match decode_popup_position(&eval, position).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(sig.data, vec![Value::symbol("listp"), bad]);
            }
            other => panic!("expected (wrong-type-argument listp {bad:?}), got {other:?}"),
        }
    }

    // 12. A touch-screen event's position is `CDR_SAFE (CAR_SAFE (CDR_SAFE
    //     (event)))` (src/keyboard.h:417-421): the frame id follows the head.
    //     GNU: nil, where the mouse arm signaled listp 1.
    let live_window = eval.frame_manager().get(frame_id).unwrap().selected_window;
    let touch = move |head: &'static str, area: Value| {
        Value::list(vec![
            Value::symbol(head),
            Value::cons(
                Value::fixnum(0),
                Value::list(vec![
                    Value::make_window(live_window.0),
                    area,
                    Value::cons(Value::fixnum(5), Value::fixnum(7)),
                    Value::fixnum(0),
                ]),
            ),
        ])
    };
    for position in [
        touch("touchscreen-begin", Value::fixnum(1)),
        touch("touchscreen-end", Value::symbol("mode-line")),
    ] {
        assert!(
            decode_popup_position(&eval, position).is_ok(),
            "a touch-screen event must decode like a mouse event"
        );
    }
}

/// A publication may place a window at a fractional logical pixel. A posn
/// payload is whole pixels, so something must round: the difference is
/// composed in the publication's units first and rounded once. A click of
/// 20.4 over a corner of 10.5 reports 10 (20.4 - 10.5 = 9.9), never 9
/// (20 - 11), which is what rounding the two terms apart gives.
#[test]
fn posn_payload_rounds_the_composed_difference_once() {
    use crate::window::geometry::{FrameLogicalSpace, LogicalPx, PixelPoint, PosnOrigins};
    use neovm_eval::emacs_core::eval::data::window_state::WindowPart;
    use std::marker::PhantomData;

    let point = |x: f32, y: f32| PixelPoint::<FrameLogicalSpace> {
        x: LogicalPx(x),
        y: LogicalPx(y),
        space: PhantomData,
    };
    let origins = PosnOrigins::from_points(point(10.5, 40.25), point(34.5, 74.25));
    let click = (20.4, 84.65);

    // Text: (20.4 - 34.5, 84.65 - 74.25) = (-14.1, 10.4).
    assert_eq!(
        WindowPart::Text.posn_coordinate(click, origins).xy(),
        (-14, 10)
    );
    // A margin or fringe: X from the outer corner, Y from the text body's:
    // (20.4 - 10.5, 84.65 - 74.25) = (9.9, 10.4).
    assert_eq!(
        WindowPart::LeftMargin.posn_coordinate(click, origins).xy(),
        (10, 10)
    );
    // A chrome line: both from the outer corner, (9.9, 44.4).
    assert_eq!(
        WindowPart::ModeLine.posn_coordinate(click, origins).xy(),
        (10, 44)
    );

    // The inverse adds ONE corner to both coordinates, composed and rounded
    // the same way. GNU adds the window's own corner to a margin payload
    // (src/menu.c:1256-1259), whose Y counts from the text body's top, so the
    // menu does not open at the click: it rises by the tab and header lines.
    // payload 10 + corner 10.5 is 20.5, which rounds to 21; payload 10 +
    // corner 40.25 is 50.
    let payload = WindowPart::LeftMargin.posn_coordinate(click, origins);
    assert_eq!(
        payload.in_frame(origins),
        (
            crate::window::geometry::FramePx::round(10.0 + origins.outer().0),
            crate::window::geometry::FramePx::round(10.0 + origins.outer().1),
        )
    );

    // A text payload adds the text body's corner, both coordinates of it.
    // The payload is whole pixels, so at a fractional corner the anchor can
    // differ from the rounded click by a pixel (here 21 against 20); GNU has
    // only integer pixels, so it has no such case.
    let payload = WindowPart::Text.posn_coordinate(click, origins);
    assert_eq!(payload.xy(), (-14, 10));
    assert_eq!(
        payload.in_frame(origins),
        (
            crate::window::geometry::FramePx::round(-14.0 + origins.text_body().0),
            crate::window::geometry::FramePx::round(10.0 + origins.text_body().1),
        )
    );

    // With integral corners nothing rounds: the margin payload is the exact
    // difference (62, 30) and its corner the window's own, 34 px above the
    // click.
    let integral = PosnOrigins::from_integral((10, 40), (34, 74));
    let payload = WindowPart::LeftMargin.posn_coordinate((72.0, 104.0), integral);
    assert_eq!(payload.xy(), (62, 30));
    let (x, y) = payload.in_frame(integral);
    assert_eq!((x.get(), y.get()), (72, 70));
    let payload = WindowPart::Text.posn_coordinate((72.0, 104.0), integral);
    assert_eq!(payload.xy(), (38, 30));
    let (x, y) = payload.in_frame(integral);
    assert_eq!((x.get(), y.get()), (72, 104));
}
