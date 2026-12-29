use super::pure::*;
use crate::test_utils::terminal_test_upper_layer_helpers::RecordingTerminalHost;
use crate::window::DisplayFrameManagerExt;
use neomacs_display_protocol::bell::BellStyle;
use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{FlowKind, FlowResultExt as _};
use neovm_value::value::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[cfg(test)]

struct FailingDeleteTerminalHost;

struct RecordingTtyFrameHostFactory {
    requests: Rc<RefCell<Vec<TtyFrameOpenRequest>>>,
    lifecycle: Rc<RefCell<Vec<&'static str>>>,
}

struct FailingTtyFrameHostFactory;

impl TtyFrameHostFactory for RecordingTtyFrameHostFactory {
    fn open_tty(&mut self, request: TtyFrameOpenRequest) -> Result<OpenedTtyFrameHost, String> {
        self.requests.borrow_mut().push(request);
        Ok(OpenedTtyFrameHost::new(
            TtyFrameSize::new(132, 43).expect("non-zero test dimensions"),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256),
            // 127 (DEL) is the common PTY default; the frame-creation path only
            // needs *an* answer to publish.
            127,
            Box::new(RecordingTerminalHost {
                log: Rc::clone(&self.lifecycle),
            }),
        ))
    }
}

impl TtyFrameHostFactory for FailingTtyFrameHostFactory {
    fn open_tty(&mut self, _request: TtyFrameOpenRequest) -> Result<OpenedTtyFrameHost, String> {
        Err("test TTY open failure".to_string())
    }
}

struct DeferredRedisplayFactory {
    runs: Rc<Cell<u32>>,
    open: bool,
}

impl TtyFrameHostFactory for DeferredRedisplayFactory {
    fn open_tty(&mut self, _request: TtyFrameOpenRequest) -> Result<OpenedTtyFrameHost, String> {
        if !self.open {
            return Err("test TTY open failure".to_string());
        }
        Ok(OpenedTtyFrameHost::new(
            TtyFrameSize::new(80, 25).expect("non-zero test dimensions"),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256),
            127,
            Box::new(RecordingTerminalHost {
                log: Rc::new(RefCell::new(Vec::new())),
            }),
        ))
    }

    fn take_deferred_redisplay(&mut self) -> Option<Box<dyn FnOnce(&mut Context)>> {
        let runs = Rc::clone(&self.runs);
        Some(Box::new(move |_| {
            runs.set(runs.get() + 1);
        }))
    }
}

impl TerminalHost for FailingDeleteTerminalHost {
    fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn delete_terminal(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
        Err("terminal already disappeared".to_string())
    }
}

#[test]
fn terminal_name_returns_string() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_terminal_name(&mut eval, &[]).unwrap();
    assert_eq!(result, Value::string(TERMINAL_NAME));
}

#[test]
fn terminal_name_accepts_nil() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_terminal_name(&mut eval, &[Value::NIL]).unwrap();
    assert_eq!(result, Value::string(TERMINAL_NAME));
}

#[test]
fn terminal_list_returns_singleton_list() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_terminal_list(&[]).unwrap();
    let items = neovm_value::value::list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 1);
    let live = builtin_terminal_live_p(&mut eval, &vec![items[0]]).unwrap();
    assert_eq!(live, Value::T);
}

#[test]
fn terminal_live_p_nil_is_live() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        builtin_terminal_live_p(&mut eval, &vec![Value::NIL]).unwrap(),
        Value::T
    );
}

#[test]
fn terminal_live_p_reports_frame_terminal_type_not_selected_global_type() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval.buffer_manager_mut().create_buffer("*scratch*");
    let gui_frame = eval.frame_manager_mut().create_frame("F1", 80, 25, buffer);
    eval.frame_manager_mut()
        .get_mut(gui_frame)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    let _ = eval.frame_manager_mut().select_frame(gui_frame);
    eval.set_variable("window-system", Value::symbol("neo"));
    eval.set_variable("initial-window-system", Value::symbol("neo"));

    let hidden_terminal =
        ensure_terminal_runtime_owner(1, "startup_terminal", TerminalRuntimeConfig::inactive());
    let hidden_frame =
        eval.frame_manager_mut()
            .create_frame_on_terminal("Fstartup-tty", 1, 80, 25, buffer);
    eval.frame_manager_mut()
        .get_mut(hidden_frame)
        .expect("hidden terminal frame")
        .set_window_system(None);

    let gui_terminal =
        builtin_frame_terminal(&mut eval, &[Value::make_frame(gui_frame.0)]).unwrap();

    assert_eq!(
        builtin_terminal_live_p(&mut eval, &vec![gui_terminal]).unwrap(),
        Value::symbol("neo")
    );
    assert_eq!(
        builtin_terminal_live_p(&mut eval, &vec![hidden_terminal]).unwrap(),
        Value::T
    );
}

#[test]
fn terminal_live_p_int_is_not_live() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_terminal_live_p(&mut eval, &vec![Value::fixnum(42)]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn terminal_parameter_roundtrip() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let prev = builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("test-param"), Value::fixnum(99)],
    )
    .unwrap();
    assert!(prev.is_nil());

    let val =
        builtin_terminal_parameter(&mut eval, &[Value::NIL, Value::symbol("test-param")]).unwrap();
    assert_eq!(val, Value::fixnum(99));
}

#[test]
fn terminal_parameter_defaults() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // GNU has no terminal-parameter defaults; normal-erase-is-backspace in
    // particular must start nil so the (unless (terminal-parameter ...))
    // guard in normal-erase-is-backspace-setup-frame lets the real decision
    // run during command-line (DIVERGENCES.md entry 67). A fabricated 0 here
    // permanently latched the mode off on ^H-erase terminals.
    let normal = builtin_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("normal-erase-is-backspace")],
    )
    .unwrap();
    assert!(normal.is_nil());
}

#[test]
fn tty_type_returns_nil() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert!(builtin_tty_type(&mut eval, &[]).unwrap().is_nil());
}

#[test]
fn tty_runtime_can_report_terminal_type_and_color_capability() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        builtin_tty_type(&mut eval, &[]).unwrap(),
        Value::string("xterm-256color")
    );
    assert_eq!(
        builtin_tty_display_color_p(&mut eval, &[]).unwrap(),
        Value::T
    );
    assert_eq!(
        builtin_tty_display_color_cells(&mut eval, &[]).unwrap(),
        Value::fixnum(256)
    );
    assert_eq!(builtin_controlling_tty_p(&mut eval, &[]).unwrap(), Value::T);
}

#[test]
fn tty_runtime_can_name_the_live_tty_terminal() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(
        TerminalRuntimeConfig::interactive(Some("xterm-256color".to_string()), neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256))
            .with_name("/dev/tty"),
    );

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        builtin_terminal_name(&mut eval, &[]).unwrap(),
        Value::string("/dev/tty")
    );
}

#[test]
fn graphical_terminal_adopts_its_display_name() {
    // GNU names a window-system terminal after its display connection, so
    // `(terminal-name)` distinguishes a real GUI display from the display-less
    // bootstrap "initial_terminal". indent-bars' theme-reset guard relies on it.
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        builtin_terminal_name(&mut eval, &[]).unwrap(),
        Value::string("initial_terminal")
    );
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":0",
        )
        .unwrap(),
    ));
    assert_eq!(
        builtin_terminal_name(&mut eval, &[]).unwrap(),
        Value::string(":0")
    );
}

/// GNU's `x-display-list` (xfns.c:7692) walks the open-connection chain, so
/// the answer is the live display connections' names -- never frames, never
/// the DISPLAY variable. A batch or TTY session has no connection, hence nil;
/// a GUI session lists its graphical terminal, display-less terminals
/// (bootstrap, GUI startup) excluded.
#[test]
fn x_display_list_names_the_live_graphical_connection_only() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        crate::emacs_core::display::builtin_x_display_list(&[]).unwrap(),
        Value::NIL
    );
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":42",
        )
        .unwrap(),
    ));
    // The display-less startup terminal that GUI startup keeps must not leak
    // into the connection list.
    ensure_terminal_runtime_owner(1, "startup_terminal", TerminalRuntimeConfig::inactive());
    let names = crate::emacs_core::display::builtin_x_display_list(&[]).unwrap();
    assert_eq!(names, Value::list(vec![Value::string(":42")]));
    // Consistency row from the display-name design: the connection list names
    // the same display the terminal reports.
    assert_eq!(
        builtin_terminal_name(&mut eval, &[]).unwrap(),
        Value::string(":42")
    );
}

/// A TTY session has no display connection: GNU keeps `x-display-list` nil
/// on text terminals, and so does the bootstrap-only (batch/daemon) runtime.
#[test]
fn x_display_list_stays_nil_for_tty_and_bootstrap_sessions() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();
    configure_terminal_runtime(
        TerminalRuntimeConfig::interactive(Some("xterm-256color".to_string()), neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256))
            .with_name("/dev/tty"),
    );
    assert_eq!(
        crate::emacs_core::display::builtin_x_display_list(&[]).unwrap(),
        Value::NIL
    );
}

/// An inherited Wayland connection is anonymous; its terminal name is the
/// backend label, and that label is what the connection list reports.
#[test]
fn x_display_list_keeps_an_anonymous_wayland_connection_under_its_label() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::Wayland),
    ));
    assert_eq!(
        crate::emacs_core::display::builtin_x_display_list(&[]).unwrap(),
        Value::list(vec![Value::string("wayland")])
    );
}

/// An inherited connection has no socket pathname to adopt, but is still a
/// named graphical terminal to both GNU's kind predicate and Lisp packages.
#[test]
fn anonymous_graphical_terminals_are_not_the_initial_terminal() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    crate::test_utils::init_test_tracing();
    for (backend, label) in [
        (GraphicalBackend::Wayland, "wayland"),
        (GraphicalBackend::X11, "x11"),
        (GraphicalBackend::Cocoa, "ns"),
        (GraphicalBackend::Windows, "w32"),
        (GraphicalBackend::Android, "android"),
        (GraphicalBackend::Web, "web"),
    ] {
        reset_terminal_thread_locals();
        reset_terminal_runtime();
        configure_terminal_runtime(TerminalRuntimeConfig::window_system(
            GraphicalDisplayIdentity::anonymous_connection(backend),
        ));
        let mut eval = Context::new(crate::test_utils::unit_runtime());
        assert_eq!(
            builtin_terminal_name(&mut eval, &[]).unwrap(),
            Value::string(label)
        );
        let terminal = builtin_frame_terminal(&mut eval, &[Value::NIL]).unwrap();
        assert_eq!(frame_initial_p(&mut eval, terminal), Ok(Value::NIL));
    }
}

/// The GUI startup keeps a SECOND, display-less terminal for the hidden
/// bootstrap frame (`ensure_terminal_runtime_owner(GUI_STARTUP_TERMINAL_ID,
/// "startup_terminal", …)` in neomacs-bin).  That one is GNU's initial terminal,
/// and GNU's doc string is about exactly it: "If FRAME is a terminal object,
/// return non-nil if it holds the initial frame."
#[test]
fn frame_initial_p_separates_the_display_terminal_from_the_startup_terminal() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":0",
        )
        .unwrap(),
    ));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // After the Context, which re-mints terminal handles.
    let startup_terminal =
        ensure_terminal_runtime_owner(1, "startup_terminal", TerminalRuntimeConfig::inactive());
    let display_terminal = builtin_frame_terminal(&mut eval, &[Value::NIL]).unwrap();
    assert_eq!(frame_initial_p(&mut eval, display_terminal), Ok(Value::NIL));
    assert_eq!(frame_initial_p(&mut eval, startup_terminal), Ok(Value::T));
}

#[test]
fn tty_display_color_cells_returns_zero() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        builtin_tty_display_color_cells(&mut eval, &[]).unwrap(),
        Value::fixnum(0)
    );
}

#[test]
fn tty_top_frame_tracks_selected_frame_when_tty_runtime_is_active() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.buffer_manager_mut().create_buffer("*scratch*");
    let frame_id = eval.frame_manager_mut().create_frame("F1", 80, 25, scratch);

    assert_eq!(
        builtin_tty_top_frame(&mut eval, &[]).unwrap(),
        Value::make_frame(frame_id.0)
    );
}

#[test]
fn suspend_tty_signals_error() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    match builtin_suspend_tty(&mut eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn resume_tty_signals_error() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    match builtin_resume_tty(&mut eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn suspend_tty_runs_hook_and_invokes_terminal_host() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    let log = Rc::new(RefCell::new(Vec::new()));
    set_terminal_host(Box::new(RecordingTerminalHost {
        log: Rc::clone(&log),
    }));
    eval.eval_str(
        r#"
(setq suspend-log nil)
(setq suspend-tty-functions
      (list (lambda (term) (setq suspend-log term))))
"#,
    )
    .expect("install suspend hook setup");

    assert_eq!(builtin_suspend_tty(&mut eval, &[]).unwrap(), Value::NIL);
    assert_eq!(log.borrow().as_slice(), &["suspend"]);
    assert_eq!(
        eval.eval_str("suspend-log").expect("suspend-log value"),
        terminal_handle_value()
    );
}

struct BellHost {
    rung: Rc<RefCell<Vec<BellStyle>>>,
}

impl TerminalHost for BellHost {
    fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn delete_terminal(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn ring_bell(&mut self, style: BellStyle) -> Result<(), String> {
        self.rung.borrow_mut().push(style);
        Err("a bell that fails is not a Lisp error".to_string())
    }
}

#[test]
fn ding_rings_the_selected_terminal_in_the_style_visible_bell_asks_for() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    let rung = Rc::new(RefCell::new(Vec::new()));
    set_terminal_host(Box::new(BellHost {
        rung: Rc::clone(&rung),
    }));

    eval.ring_bell().expect("audible bell");
    assert_eq!(
        std::mem::take(&mut *rung.borrow_mut()),
        [BellStyle::Audible]
    );

    eval.set_variable("visible-bell", Value::T);
    eval.ring_bell().expect("visible bell");
    assert_eq!(
        std::mem::take(&mut *rung.borrow_mut()),
        [BellStyle::Visible]
    );

    eval.eval_str("(setq ring-bell-function (lambda () nil))")
        .expect("install ring-bell-function");
    eval.ring_bell().expect("Lisp bell");
    assert!(rung.borrow().is_empty());

    eval.eval_str("(setq ring-bell-function nil)")
        .expect("remove ring-bell-function");
    builtin_suspend_tty(&mut eval, &[]).expect("suspend tty");
    eval.ring_bell().expect("bell on a suspended terminal");
    assert!(rung.borrow().is_empty());
}

#[test]
fn ding_rings_the_native_window_of_the_selected_child_frame() {
    use crate::emacs_core::display_host::DisplayHost;
    use neovm_eval::emacs_core::eval::GuiFrameHostRequest;

    struct WindowBellHost {
        rung: Rc<RefCell<Vec<(crate::window::FrameId, BellStyle)>>>,
    }

    impl DisplayHost for WindowBellHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn ring_gui_bell(
            &mut self,
            frame_id: crate::window::FrameId,
            style: BellStyle,
        ) -> Result<(), String> {
            self.rung.borrow_mut().push((frame_id, style));
            Err("a bell that fails is not a Lisp error".to_string())
        }
    }

    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    configure_terminal_runtime(TerminalRuntimeConfig::Graphical(
        neomacs_display_protocol::GraphicalDisplayIdentity::anonymous_connection(
            neomacs_display_protocol::GraphicalBackend::X11,
        ),
    ));
    let rung = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(WindowBellHost {
        rung: Rc::clone(&rung),
    }));
    let buffer = eval.buffer_manager().current_buffer_id().expect("buffer");
    let root = eval
        .frame_manager_mut()
        .create_frame("root", 800, 600, buffer);
    let child = eval
        .frame_manager_mut()
        .create_frame("child", 200, 100, buffer);
    eval.frame_manager_mut()
        .get_mut(child)
        .expect("child")
        .parent_frame = Value::make_frame(root.0);
    eval.frame_manager_mut().select_frame(child);

    eval.ring_bell().expect("audible bell");
    eval.set_variable("visible-bell", Value::T);
    eval.ring_bell().expect("visible bell");

    assert_eq!(
        *rung.borrow(),
        [(root, BellStyle::Audible), (root, BellStyle::Visible)]
    );
}

#[test]
fn resume_tty_runs_hook_after_terminal_host_resume() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    let log = Rc::new(RefCell::new(Vec::new()));
    set_terminal_host(Box::new(RecordingTerminalHost {
        log: Rc::clone(&log),
    }));
    builtin_suspend_tty(&mut eval, &[]).expect("suspend tty");
    eval.eval_str(
        r#"
(setq resume-log nil)
(setq resume-tty-functions
      (list (lambda (term) (setq resume-log term))))
"#,
    )
    .expect("install resume hook setup");

    assert_eq!(builtin_resume_tty(&mut eval, &[]).unwrap(), Value::NIL);
    assert_eq!(log.borrow().as_slice(), &["suspend", "resume"]);
    assert_eq!(
        eval.eval_str("resume-log").expect("resume-log value"),
        terminal_handle_value()
    );
}

#[test]
fn delete_terminal_nil_signals_sole_terminal_error() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    match builtin_delete_terminal(&mut eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string(
                    "Attempt to delete the sole active display terminal"
                )]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn delete_terminal_force_marks_terminal_dead_and_clears_terminal_list() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let handle = terminal_handle_value();

    assert_eq!(
        builtin_delete_terminal(&mut eval, &[Value::NIL, Value::T]).unwrap(),
        Value::NIL
    );
    assert!(
        builtin_terminal_live_p(&mut eval, &vec![handle])
            .unwrap()
            .is_nil(),
        "deleted terminal should no longer be live"
    );
    let terminals = builtin_terminal_list(&[]).unwrap();
    assert!(
        neovm_value::value::list_to_vec(&terminals)
            .expect("terminal-list result")
            .is_empty(),
        "deleted terminal should be removed from terminal-list"
    );
}

#[test]
fn delete_terminal_force_runs_hook_and_deletes_frames_on_terminal() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.buffer_manager_mut().create_buffer("*scratch*");
    let _ = eval
        .frame_manager_mut()
        .create_frame_on_terminal("F1", TERMINAL_ID, 80, 25, scratch);
    let handle = terminal_handle_value();
    eval.eval_str(
        r#"
(setq deleted-terminal-log nil)
(setq delete-terminal-functions
      (list (lambda (term) (setq deleted-terminal-log term))))
"#,
    )
    .expect("install hook setup");

    assert_eq!(
        builtin_delete_terminal(&mut eval, &[Value::NIL, Value::T]).unwrap(),
        Value::NIL
    );
    assert!(
        eval.frame_manager().frame_list().is_empty(),
        "delete-terminal should remove frames on the terminal"
    );
    assert_eq!(
        eval.eval_str("deleted-terminal-log")
            .expect("deleted-terminal-log value"),
        handle
    );
}

#[test]
fn delete_terminal_force_defers_frame_hooks_until_pending_safe_funcalls_flush() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.buffer_manager_mut().create_buffer("*scratch*");
    let _keep =
        eval.frame_manager_mut()
            .create_frame_on_terminal("F1", TERMINAL_ID, 80, 25, scratch);
    let terminal = ensure_terminal_runtime_owner(1, "secondary", TerminalRuntimeConfig::inactive());
    let doomed = eval
        .frame_manager_mut()
        .create_frame_on_terminal("F2", 1, 80, 25, scratch);
    eval.eval_str(
        r#"
(setq hook-log nil)
(setq delete-terminal-functions
      (list (lambda (term)
              (setq hook-log
                    (cons (list 'terminal (terminal-live-p term)) hook-log)))))
(setq delete-frame-functions
      (list (lambda (frame)
              (setq hook-log
                    (cons (list 'before (frame-live-p frame)) hook-log)))))
(setq after-delete-frame-functions
      (list (lambda (frame)
              (setq hook-log
                    (cons (list 'after (frame-live-p frame)) hook-log)))))
"#,
    )
    .expect("install hook setup");

    assert_eq!(
        builtin_delete_terminal(&mut eval, &[terminal, Value::T]).unwrap(),
        Value::NIL
    );
    assert!(
        eval.frame_manager().get(doomed).is_none(),
        "delete-terminal should remove frames on that terminal immediately"
    );
    assert_eq!(
        eval.eval_str("hook-log")
            .expect("hook-log after delete-terminal"),
        Value::list(vec![Value::list(vec![Value::symbol("terminal"), Value::T])])
    );

    eval.flush_pending_safe_funcalls();

    let post_flush = eval
        .eval_str("(nreverse hook-log)")
        .expect("hook-log after flush");
    assert_eq!(
        format!("{}", post_flush),
        "((terminal t) (after nil) (before nil))"
    );
}

#[test]
fn delete_terminal_force_invokes_terminal_host_delete_hook() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    let log = Rc::new(RefCell::new(Vec::new()));
    set_terminal_host(Box::new(RecordingTerminalHost {
        log: Rc::clone(&log),
    }));

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        builtin_delete_terminal(&mut eval, &[Value::NIL, Value::T]).unwrap(),
        Value::NIL
    );
    assert_eq!(log.borrow().as_slice(), &["delete"]);
}

#[test]
fn delete_terminal_noelisp_bypasses_sole_terminal_check_and_defers_hooks() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.buffer_manager_mut().create_buffer("*scratch*");
    eval.buffer_manager_mut().set_current(scratch);
    let _frame =
        eval.frame_manager_mut()
            .create_frame_on_terminal("F1", TERMINAL_ID, 80, 25, scratch);
    eval.eval_str(
        r#"
(setq hook-log nil)
(setq delete-terminal-functions
      (list (lambda (term)
              (setq hook-log
                    (cons (list 'terminal (terminal-live-p term)) hook-log)))))
(setq delete-frame-functions
      (list (lambda (frame)
              (setq hook-log
                    (cons (list 'before (frame-live-p frame)) hook-log)))))
(setq after-delete-frame-functions
      (list (lambda (frame)
              (setq hook-log
                    (cons (list 'after (frame-live-p frame)) hook-log)))))
"#,
    )
    .expect("install hook setup");

    assert_eq!(
        delete_terminal_noelisp_owned(&mut eval, TERMINAL_ID).unwrap(),
        Value::NIL
    );
    assert!(eval.frame_manager().frame_list().is_empty());
    assert!(
        builtin_terminal_live_p(&mut eval, &vec![terminal_handle_value()])
            .unwrap()
            .is_nil(),
        "noelisp delete should mark the terminal dead even when it is the sole terminal"
    );
    assert_eq!(
        eval.eval_str("hook-log").expect("hook-log before flush"),
        Value::NIL
    );

    eval.flush_pending_safe_funcalls();

    let post_flush = eval
        .eval_str("(nreverse hook-log)")
        .expect("hook-log after flush");
    assert_eq!(
        format!("{}", post_flush),
        "((after nil) (before nil) (terminal nil))"
    );
}

#[test]
fn delete_terminal_noelisp_ignores_host_delete_failures() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    set_terminal_host(Box::new(FailingDeleteTerminalHost));

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        delete_terminal_noelisp_owned(&mut eval, TERMINAL_ID).unwrap(),
        Value::NIL
    );
    assert!(
        builtin_terminal_live_p(&mut eval, &vec![terminal_handle_value()])
            .unwrap()
            .is_nil(),
        "noelisp delete should finish even if the host is already gone"
    );
}

#[test]
fn delete_terminal_noelisp_retires_all_frames_and_terminal_even_when_frame_host_errors() {
    struct FailingFrameReleaseHost;
    impl neovm_eval::emacs_core::eval::DisplayHost for FailingFrameReleaseHost {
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

        fn retire_gui_frame_alpha(&mut self, _frame: crate::window::FrameId) -> Result<(), String> {
            Err("display connection already gone".to_owned())
        }
    }

    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_display_host(Box::new(FailingFrameReleaseHost));
    let scratch = eval.buffer_manager_mut().create_buffer("*scratch*");
    eval.buffer_manager_mut().set_current(scratch);
    let _f1 = eval
        .frame_manager_mut()
        .create_frame_on_terminal("F1", TERMINAL_ID, 80, 25, scratch);
    let _f2 = eval
        .frame_manager_mut()
        .create_frame_on_terminal("F2", TERMINAL_ID, 80, 25, scratch);

    let err = delete_terminal_noelisp_owned(&mut eval, TERMINAL_ID)
        .expect_err("first frame release error must still be surfaced");
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert!(
                sig.data
                    .first()
                    .and_then(|v| v.as_utf8_str())
                    .is_some_and(|msg| msg.contains("display connection already gone")),
                "unexpected signal data: {:?}",
                sig.data
            );
        }
        other => panic!("expected frame release error signal, got {other:?}"),
    }
    assert!(
        eval.frame_manager().frame_list().is_empty(),
        "noelisp terminal deletion must retire every frame even after an earlier frame release error"
    );
    assert!(
        builtin_terminal_live_p(&mut eval, &vec![terminal_handle_value()])
            .unwrap()
            .is_nil(),
        "disconnected terminal record must not remain live after a frame release error"
    );
}

#[test]
fn make_terminal_frame_is_eval_backed_frame_creation() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    super::pure::mark_selected_terminal_usable_for_test(&eval);

    let frame = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[Value::NIL])
        .expect("make-terminal-frame");

    assert!(frame.as_frame_id().is_some());
    assert_eq!(eval.frame_manager().frame_list().len(), 1);
}

/// GH #1069: a daemon's `neomacsclient -nw` frame showed `*scratch*` in its
/// minibuffer window, which then grew to fit that buffer ("split screen").
/// GNU `make_frame` binds the mini-window to the car of `Vminibuffer_list`,
/// i.e. ` *Minibuf-0*`, never to the root window's current buffer
/// (`src/frame.c:1293-1297`); a TTY frame's mini-window starts one line tall.
#[test]
fn make_terminal_frame_binds_its_mini_window_to_the_minibuffer() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let minibuffer = eval.edit.buffers.create_buffer(" *Minibuf-0*");
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    super::pure::mark_selected_terminal_usable_for_test(&eval);

    let frame = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[Value::NIL])
        .expect("make-terminal-frame");
    let frame_id = crate::window::FrameId(frame.as_frame_id().expect("terminal frame"));
    let frame = eval.frame_manager().get(frame_id).expect("terminal frame");

    let crate::window::Window::Leaf {
        buffer_id: root_buffer,
        ..
    } = frame.root_window()
    else {
        panic!("a new terminal frame's root window is a leaf");
    };
    assert_eq!(*root_buffer, scratch);
    let mini = frame
        .minibuffer_leaf
        .as_ref()
        .expect("a terminal frame has its own minibuffer window");
    let crate::window::Window::Leaf {
        buffer_id: mini_buffer,
        ..
    } = mini
    else {
        panic!("the minibuffer window is a leaf");
    };
    assert_eq!(
        *mini_buffer, minibuffer,
        "the mini-window must show ` *Minibuf-0*`, not the root window's buffer"
    );
    assert_eq!(mini.bounds().height, 1.0);
}

#[test]
fn make_terminal_frame_opens_and_owns_an_explicit_secondary_tty() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":0",
        )
        .unwrap(),
    ));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    eval.set_tty_frame_host_factory(Box::new(RecordingTtyFrameHostFactory {
        requests: Rc::clone(&requests),
        lifecycle: Rc::clone(&lifecycle),
    }));

    let params = Value::list(vec![
        Value::cons(Value::symbol("tty"), Value::string("/dev/pts/42")),
        Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
    ]);
    let frame = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[params])
        .expect("make-terminal-frame should open the requested tty");
    let frame_id = crate::window::FrameId(frame.as_frame_id().expect("frame id"));
    let terminal_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .terminal_id();

    // GNU `init_sys_modes` publishes each initialized terminal's ERASE byte as
    // `tty-erase-char` (src/sysdep.c:1130); the recording host reports 127.
    // A fresh Context never seeded the variable, so this fails if the frame
    // creation path forgets to publish the attaching terminal's answer.
    assert_eq!(
        eval.obarray_view().symbol_value_copied("tty-erase-char"),
        Some(Value::fixnum(127)),
        "creating a tty frame must publish that terminal's ERASE byte"
    );

    assert_ne!(
        terminal_id, TERMINAL_ID,
        "the GUI terminal must remain distinct"
    );
    let opened_frame = eval.frame_manager().get(frame_id).expect("frame");
    assert_eq!(opened_frame.width, 132);
    assert_eq!(opened_frame.height, 43);
    assert_eq!(opened_frame.char_width, 1.0);
    assert_eq!(opened_frame.char_height, 1.0);
    assert!(opened_frame.displays_chrome);
    assert_eq!(
        opened_frame
            .minibuffer_leaf
            .as_ref()
            .expect("terminal minibuffer")
            .bounds()
            .height,
        1.0
    );
    let request = requests.borrow();
    assert_eq!(request.len(), 1);
    assert_eq!(request[0].terminal_id(), terminal_id);
    assert_eq!(request[0].frame_id(), frame_id);
    assert_eq!(request[0].device(), "/dev/pts/42");
    assert_eq!(request[0].terminal_type(), "xterm-256color");

    let terminal = builtin_frame_terminal(&mut eval, &[frame]).expect("frame-terminal");
    assert_eq!(
        builtin_terminal_name(&mut eval, &[terminal]).expect("terminal-name"),
        Value::string("/dev/pts/42")
    );
    assert_eq!(
        builtin_tty_type(&mut eval, &[terminal]).expect("tty-type"),
        Value::string("xterm-256color")
    );
    builtin_suspend_tty(&mut eval, &[terminal]).expect("suspend secondary tty");
    builtin_resume_tty(&mut eval, &[terminal]).expect("resume secondary tty");
    builtin_delete_terminal(&mut eval, &[terminal, Value::T]).expect("delete secondary tty");
    assert_eq!(&*lifecycle.borrow(), &["suspend", "resume", "delete"]);
}

/// GNU `init_sys_modes` (`src/sysdep.c:1112-1115`) sets `tty-erase-char` to
/// `nil` and returns when `noninteractive` is truthy (even if a prior value was
/// set), and `make_terminal_frame` (`src/frame.c:1602-1613`, `:1862`) seeds
/// `menu-bar-lines` / `tab-bar-lines` from `menu-bar-mode` / `tab-bar-mode`
/// and reserves them from `frame-height` on interactive root TTY frames.
#[test]
fn make_terminal_frame_new_tty_respects_noninteractive_erase_and_bar_modes() {
    use crate::window::DisplayFrameExt as _;

    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    eval.set_tty_frame_host_factory(Box::new(RecordingTtyFrameHostFactory {
        requests: Rc::clone(&requests),
        lifecycle: Rc::clone(&lifecycle),
    }));

    // Noninteractive (--batch): GNU `startup.el:1607` sets `menu-bar-mode`
    // to nil; opening a new TTY resets `tty-erase-char` to nil instead of
    // publishing the host's VERASE byte (127), and seeds integer 0 for
    // `menu-bar-lines` / `tab-bar-lines`.
    eval.set_variable("noninteractive", Value::T);
    eval.set_variable("menu-bar-mode", Value::NIL);
    eval.set_variable("tab-bar-mode", Value::NIL);
    eval.set_variable("tty-erase-char", Value::fixnum(99));
    let params_batch = Value::list(vec![
        Value::cons(Value::symbol("tty"), Value::string("/dev/pts/batch-1")),
        Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
    ]);
    let batch_frame =
        crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[params_batch])
            .expect("noninteractive make-terminal-frame");
    assert_eq!(
        eval.obarray_view().symbol_value_copied("tty-erase-char"),
        Some(Value::NIL),
        "GNU init_sys_modes sets tty-erase-char to nil when noninteractive"
    );
    let batch_fid = crate::window::FrameId(batch_frame.as_frame_id().expect("batch frame id"));
    let batch_rec = eval.frame_manager().get(batch_fid).expect("batch frame");
    assert_eq!(
        batch_rec.parameter("menu-bar-lines"),
        Some(Value::fixnum(0))
    );
    assert_eq!(batch_rec.parameter("tab-bar-lines"), Some(Value::fixnum(0)));
    assert_eq!(
        crate::emacs_core::window_cmds::frame_realized_lines(batch_rec),
        43,
        "noninteractive 132x43 TTY with no bars must report frame-height 43"
    );

    // Interactive with menu-bar-mode + tab-bar-mode: opening a new TTY
    // publishes the host's VERASE byte (127) and reserves 1 menu-bar row + 1
    // tab-bar row from frame-height (43 - 2 = 41).
    eval.set_variable("noninteractive", Value::NIL);
    eval.set_variable("menu-bar-mode", Value::T);
    eval.set_variable("tab-bar-mode", Value::T);
    let params_interactive = Value::list(vec![
        Value::cons(
            Value::symbol("tty"),
            Value::string("/dev/pts/interactive-2"),
        ),
        Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
    ]);
    let interactive_frame =
        crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[params_interactive])
            .expect("interactive make-terminal-frame");
    assert_eq!(
        eval.obarray_view().symbol_value_copied("tty-erase-char"),
        Some(Value::fixnum(127))
    );
    let interactive_fid = crate::window::FrameId(
        interactive_frame
            .as_frame_id()
            .expect("interactive frame id"),
    );
    let interactive_rec = eval
        .frame_manager()
        .get(interactive_fid)
        .expect("interactive frame");
    assert_eq!(
        interactive_rec.parameter("menu-bar-lines"),
        Some(Value::fixnum(1))
    );
    assert_eq!(
        interactive_rec.parameter("tab-bar-lines"),
        Some(Value::fixnum(1))
    );
    assert_eq!(
        crate::emacs_core::window_cmds::frame_realized_lines(interactive_rec),
        41,
        "interactive 132x43 TTY with menu-bar + tab-bar must report frame-height 41"
    );
}

fn open_explicit_tty(eval: &mut Context) -> Result<Value, neovm_value::error::Flow> {
    let params = Value::list(vec![
        Value::cons(Value::symbol("tty"), Value::string("/dev/pts/42")),
        Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
    ]);
    crate::emacs_core::frame::builtin_make_terminal_frame(eval, &[params])
}

#[test]
fn make_terminal_frame_arms_deferred_redisplay_only_after_the_host_opens() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":0",
        )
        .unwrap(),
    ));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let runs = Rc::new(Cell::new(0));
    eval.set_tty_frame_host_factory(Box::new(DeferredRedisplayFactory {
        runs: Rc::clone(&runs),
        open: false,
    }));
    assert!(open_explicit_tty(&mut eval).is_err());
    assert_eq!(runs.get(), 0, "a failed open must not arm batch redisplay");

    eval.set_tty_frame_host_factory(Box::new(DeferredRedisplayFactory {
        runs: Rc::clone(&runs),
        open: true,
    }));
    open_explicit_tty(&mut eval).expect("open the secondary TTY");
    assert_eq!(
        runs.get(),
        1,
        "the first successful open arms redisplay once"
    );
    crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[Value::NIL])
        .expect("reuse the open terminal");
    assert_eq!(
        runs.get(),
        1,
        "a frame on an already-open terminal does not arm redisplay again"
    );
}

#[test]
fn explicit_secondary_tty_survives_context_reactivation_without_handle_query() {
    if !crate::face::realization::enabled() {
        return;
    }
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    eval.set_tty_frame_host_factory(Box::new(RecordingTtyFrameHostFactory {
        requests: Rc::new(RefCell::new(Vec::new())),
        lifecycle: Rc::new(RefCell::new(Vec::new())),
    }));
    let params = Value::list(vec![
        Value::cons(Value::symbol("tty"), Value::string("/dev/pts/42")),
        Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
    ]);
    let frame = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[params])
        .expect("open the secondary TTY");

    // A frame-terminal query would publish its Lisp handle and mask the bug.
    // Reactivation must retain the native host before any such query occurs.
    // Invoke its reconciliation hook explicitly even if the same-Context
    // activation below takes the already-active fast path.
    let registry = current_terminal_registry_handle();
    install_terminal_registry_handle(&registry);
    eval.setup_thread_locals();
    assert_eq!(
        builtin_tty_display_color_cells(&mut eval, &[frame])
            .expect("a newly opened terminal remains live after Context activation"),
        Value::fixnum(256)
    );
}

#[test]
fn make_terminal_frame_without_a_device_reuses_the_selected_secondary_terminal() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":0",
        )
        .unwrap(),
    ));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let requests = Rc::new(RefCell::new(Vec::new()));
    eval.set_tty_frame_host_factory(Box::new(RecordingTtyFrameHostFactory {
        requests: Rc::clone(&requests),
        lifecycle: Rc::new(RefCell::new(Vec::new())),
    }));
    let params = Value::list(vec![
        Value::cons(Value::symbol("tty"), Value::string("/dev/pts/42")),
        Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
    ]);
    let first = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[params])
        .expect("open secondary terminal");
    let first_id = crate::window::FrameId(first.as_frame_id().expect("first frame id"));
    let terminal_id = eval
        .frame_manager()
        .get(first_id)
        .expect("first frame")
        .terminal_id();

    let second = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[Value::NIL])
        .expect("reuse selected secondary terminal");
    let second_id = crate::window::FrameId(second.as_frame_id().expect("second frame id"));
    let second_frame = eval.frame_manager().get(second_id).expect("second frame");
    assert_eq!(second_frame.terminal_id(), terminal_id);
    assert_eq!((second_frame.width, second_frame.height), (132, 43));
    assert_eq!(
        requests.borrow().len(),
        1,
        "reusing a terminal must not acquire a second OS host"
    );
}

/// A second root frame on a secondary terminal reads that terminal's fd,
/// not the cells stored on the frame the open path created.
#[test]
fn make_terminal_frame_on_a_secondary_terminal_reads_that_terminals_winsize() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":0",
        )
        .unwrap(),
    ));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    eval.set_tty_frame_host_factory(Box::new(ReportingWinsizeFactory));
    let params = Value::list(vec![
        Value::cons(Value::symbol("tty"), Value::string("/dev/pts/42")),
        Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
    ]);
    let first = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[params])
        .expect("open secondary terminal");
    let first_id = crate::window::FrameId(first.as_frame_id().expect("first frame id"));
    let (first_terminal, first_size) = {
        let first_frame = eval.frame_manager().get(first_id).expect("first frame");
        (
            first_frame.terminal_id(),
            (first_frame.width, first_frame.height),
        )
    };
    assert_eq!(first_size, (132, 43));

    let second = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[Value::NIL])
        .expect("reuse selected secondary terminal");
    let second_id = crate::window::FrameId(second.as_frame_id().expect("second frame id"));
    let second_frame = eval.frame_manager().get(second_id).expect("second frame");
    assert_eq!(second_frame.terminal_id(), first_terminal);
    assert_eq!((second_frame.width, second_frame.height), (20, 10));
}

struct ReportingWinsizeHost;

impl TerminalHost for ReportingWinsizeHost {
    fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn delete_terminal(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn tty_winsize_cells(&mut self) -> Option<(u32, u32)> {
        Some((20, 10))
    }
}

struct ReportingWinsizeFactory;

impl TtyFrameHostFactory for ReportingWinsizeFactory {
    fn open_tty(&mut self, _request: TtyFrameOpenRequest) -> Result<OpenedTtyFrameHost, String> {
        Ok(OpenedTtyFrameHost::new(
            TtyFrameSize::new(132, 43).expect("open size"),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256),
            127,
            Box::new(ReportingWinsizeHost),
        ))
    }
}

#[test]
fn make_terminal_frame_reuses_an_active_tty_already_open_on_the_named_device() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":0",
        )
        .unwrap(),
    ));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let requests = Rc::new(RefCell::new(Vec::new()));
    eval.set_tty_frame_host_factory(Box::new(RecordingTtyFrameHostFactory {
        requests: Rc::clone(&requests),
        lifecycle: Rc::new(RefCell::new(Vec::new())),
    }));
    let params = || {
        Value::list(vec![
            Value::cons(Value::symbol("tty"), Value::string("/dev/pts/42")),
            Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
        ])
    };
    let first = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[params()])
        .expect("open named terminal");
    let second = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[params()])
        .expect("reuse named terminal");
    let first_id = crate::window::FrameId(first.as_frame_id().expect("first frame id"));
    let second_id = crate::window::FrameId(second.as_frame_id().expect("second frame id"));

    assert_eq!(
        eval.frame_manager()
            .get(first_id)
            .expect("first frame")
            .terminal_id(),
        eval.frame_manager()
            .get(second_id)
            .expect("second frame")
            .terminal_id()
    );
    assert_eq!(
        requests.borrow().len(),
        1,
        "GNU init_tty reuses an active terminal with the same device name"
    );
}

#[test]
fn make_terminal_frame_rolls_back_the_provisional_frame_when_tty_open_fails() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":0",
        )
        .unwrap(),
    ));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let (mf_frames, mut mf_buffers) = eval.frame_manager_and_buffer_view_mut();
    let original_frame =
        crate::emacs_core::window_cmds::make_frame_plain(mf_frames, &mut mf_buffers, &[Value::NIL])
            .expect("initial frame");
    let original_frame_id = original_frame.as_frame_id().expect("frame id");
    eval.set_tty_frame_host_factory(Box::new(FailingTtyFrameHostFactory));

    let params = Value::list(vec![
        Value::cons(Value::symbol("tty"), Value::string("/dev/pts/404")),
        Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
    ]);
    let error = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[params])
        .expect_err("failed device open must fail frame creation");

    match error.into_kind() {
        FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "error");
            assert_eq!(signal.data, vec![Value::string("test TTY open failure")]);
        }
        other => panic!("expected TTY open error signal, got {other:?}"),
    }
    assert_eq!(
        eval.frame_manager().frame_list(),
        vec![crate::window::FrameId(original_frame_id)],
        "a failed host acquisition must not leak the provisional frame"
    );
    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(crate::window::FrameId(original_frame_id))
    );
    assert_eq!(
        neovm_value::value::list_to_vec(&builtin_terminal_list(&[]).expect("terminal-list"))
            .expect("terminal list")
            .len(),
        1,
        "a failed host acquisition must not publish a terminal"
    );
}

#[test]
fn selected_terminal_returns_live_handle() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let handle = builtin_selected_terminal(&[]).unwrap();
    let live = builtin_terminal_live_p(&mut eval, &vec![handle]).unwrap();
    assert_eq!(live, Value::T);
}

#[test]
fn frame_terminal_returns_live_handle() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let handle = builtin_frame_terminal(&mut eval, &[Value::NIL]).unwrap();
    let live = builtin_terminal_live_p(&mut eval, &vec![handle]).unwrap();
    assert_eq!(live, Value::T);
}

// ---------------------------------------------------------------------------
// `frame-initial-p` takes a TERMINAL as well as a FRAME (ledger 160)
// ---------------------------------------------------------------------------
//
// GNU's `Fframe_initial_p` (src/terminal.c:482-500) admits either shape:
//
//     if (NILP (frame))    frame = selected_frame;
//     if (FRAMEP (frame))  return FRAME_LIVE_P (f) && FRAME_INITIAL_P (f);
//     struct terminal *t = decode_terminal (frame);
//     return t && t->type == output_initial ? Qt : Qnil;
//
// and `decode_terminal` (src/terminal.c:223-233) never signals: it answers NULL
// for anything that is neither a terminal nor a frame, and for a terminal whose
// `name` has been freed by `delete_terminal`, so the subr answers nil for junk.
//
// The terminal branch is not decoration.  `turn-on-xterm-mouse-tracking-on-terminal`
// (lisp/xt-mouse.el:508-512) passes a TERMINAL deliberately, to skip "the
// initial terminal which is not a termcap device", and `xterm--init`
// (lisp/term/xterm.el:1035-1044) calls `(xterm-mouse-mode 1)` on every terminal
// whose TERM matches `xterm--auto-xt-mouse-allowed-types` -- alacritty, contour.
// A signal there aborts `command-line-1`, so `-l` and `--eval` never run.

/// Measured in GNU 31.0.90 `--batch -Q`:
/// `(frame-initial-p (car (terminal-list))) => t`.
#[test]
fn frame_initial_p_answers_t_for_the_bootstrap_terminal() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let terminal = builtin_frame_terminal(&mut eval, &[Value::NIL]).unwrap();
    assert_eq!(frame_initial_p(&mut eval, terminal), Ok(Value::T));
}

/// Measured in GNU 31.0.90, `emacs -nw -Q` on a pty with TERM=alacritty:
/// `(frame-initial-p (frame-terminal)) => nil`.  GNU is answering about an
/// `output_termcap` terminal `init_tty` created; its initial terminal is gone by
/// then.  We reuse terminal record 0 for the tty rather than allocating a second
/// one, so the answer has to come from the terminal's OUTPUT METHOD -- not from
/// its id (ours is 0, GNU's is 1) and not from its name.
#[test]
fn frame_initial_p_answers_nil_for_a_live_tty_terminal() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(
        TerminalRuntimeConfig::interactive(Some("alacritty".to_string()), neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256))
            .with_name("/dev/tty"),
    );
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let terminal = builtin_frame_terminal(&mut eval, &[Value::NIL]).unwrap();
    assert_eq!(frame_initial_p(&mut eval, terminal), Ok(Value::NIL));
}

/// `decode_terminal` answers NULL, so GNU answers nil.  Measured in GNU 31.0.90
/// `--batch -Q`: `"junk"`, `'sym` and `42` each answer nil, none signal.
#[test]
fn frame_initial_p_answers_nil_for_a_non_designator() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    for junk in [
        Value::string("junk"),
        Value::symbol("sym"),
        Value::fixnum(42),
    ] {
        assert_eq!(
            frame_initial_p(&mut eval, junk),
            Ok(Value::NIL),
            "frame-initial-p should answer nil for {junk:?}, as GNU's decode_terminal does"
        );
    }
}

/// A deleted terminal has no `name` in GNU, so `decode_terminal` answers NULL
/// and `frame-initial-p` answers nil instead of t.
#[test]
fn frame_initial_p_answers_nil_for_a_deleted_terminal() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // After the Context, which re-mints terminal handles.
    let secondary =
        ensure_terminal_runtime_owner(1, "secondary", TerminalRuntimeConfig::inactive());
    assert_eq!(frame_initial_p(&mut eval, secondary), Ok(Value::T));
    builtin_delete_terminal(&mut eval, &[secondary, Value::T]).expect("delete-terminal");
    assert_eq!(frame_initial_p(&mut eval, secondary), Ok(Value::NIL));
}

/// The FRAME branch keeps GNU's `FRAME_LIVE_P (f) && FRAME_INITIAL_P (f)`.
#[test]
fn frame_initial_p_still_answers_for_frames() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval.buffer_manager_mut().create_buffer("*scratch*");
    let real = eval.frame_manager_mut().create_frame("F1", 80, 25, buffer);
    assert_eq!(
        frame_initial_p(&mut eval, Value::make_frame(real.0)),
        Ok(Value::NIL)
    );
    eval.frame_manager_mut()
        .get_mut(real)
        .expect("frame")
        .initial = true;
    assert_eq!(
        frame_initial_p(&mut eval, Value::make_frame(real.0)),
        Ok(Value::T)
    );
}

/// `(frame-initial-p DESIGNATOR)`, with a signal rendered as text so a test can
/// state the ANSWER it expects and report the raise it got instead.
fn frame_initial_p(eval: &mut Context, designator: Value) -> Result<Value, String> {
    builtin_frame_initial_p(eval, &[designator]).map_err(|flow| format!("{flow:?}"))
}

fn winsize_zero() -> (u32, u32) {
    (0, 0)
}

fn winsize_eighty_by_twenty_four() -> (u32, u32) {
    (80, 24)
}

fn winsize_other() -> (u32, u32) {
    (7, 9)
}

fn install_initial_winsize(query: fn() -> (u32, u32)) {
    set_initial_terminal_winsize_query(query).expect("install the terminal's winsize query");
}

/// GNU `Fmake_terminal_frame` sizes a root frame from `TIOCGWINSZ`, then
/// `adjust_frame_size`'s safe floor (`frame.c:1861-1863`, `frame.c:562-570`).
/// Attested on the pinned oracle, menu bar on, 0x0 pty: the new frame is live,
/// `frame-width` 2, `frame-height` 3. The selected frame is a different size
/// so a copy of that record cannot satisfy the assertion.
#[test]
fn make_terminal_frame_on_zero_winsize_stays_live_at_the_safe_floor() {
    let mut eval = tty_root_frame_context();
    install_initial_winsize(winsize_zero);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    eval.frame_manager_mut().create_frame("F1", 40, 12, scratch);

    let made = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[Value::NIL])
        .expect("a 0x0 winsize must not panic");
    let made = made_frame(&eval, made);
    assert_eq!(made.width, 2);
    assert_eq!(
        crate::emacs_core::window_cmds::frame_realized_lines(made),
        3
    );
    assert_eq!(made.height, 4);
}

/// Menu bar off, 0x0 pty. Attested GNU `frame-width` 2, `frame-height` 2.
#[test]
fn make_terminal_frame_on_zero_winsize_without_a_menu_bar_uses_the_text_floor() {
    let mut eval = tty_root_frame_context();
    eval.set_variable("menu-bar-mode", Value::NIL);
    install_initial_winsize(winsize_zero);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    eval.frame_manager_mut().create_frame("F1", 40, 12, scratch);

    let made = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[Value::NIL])
        .expect("a 0x0 winsize must not panic");
    let made = made_frame(&eval, made);
    assert_eq!(made.width, 2);
    assert_eq!(
        crate::emacs_core::window_cmds::frame_realized_lines(made),
        2
    );
    assert_eq!(made.height, 2);
}

/// An 80x24 winsize is above the floor. Attested `frame-height` is 23 because
/// the menu bar occupies one of the 24 rows (`frame.c:1862`).
#[test]
fn make_terminal_frame_on_eighty_by_twenty_four_keeps_the_winsize() {
    let mut eval = tty_root_frame_context();
    install_initial_winsize(winsize_eighty_by_twenty_four);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    eval.frame_manager_mut().create_frame("F1", 40, 12, scratch);

    let made = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[Value::NIL])
        .expect("80x24 make-frame");
    let made = made_frame(&eval, made);
    assert_eq!(made.width, 80);
    assert_eq!(made.height, 24);
    assert_eq!(
        crate::emacs_core::window_cmds::frame_realized_lines(made),
        23
    );
}

/// The query is publish-once on the terminal record. The same function is
/// idempotent. A different function is a typed refusal.
#[test]
fn a_different_initial_winsize_query_is_refused() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    assert_eq!(
        set_initial_terminal_winsize_query(winsize_zero),
        Ok(WinsizeQueryInstall::Installed)
    );
    assert_eq!(
        set_initial_terminal_winsize_query(winsize_zero),
        Ok(WinsizeQueryInstall::AlreadyInstalled)
    );
    assert_eq!(
        set_initial_terminal_winsize_query(winsize_other),
        Err(WinsizeQueryError::DifferentQuery)
    );
}

fn tty_root_frame_context() -> Context {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    super::pure::mark_selected_terminal_usable_for_test(&eval);
    eval.set_variable("noninteractive", Value::NIL);
    eval.set_variable("menu-bar-mode", Value::T);
    eval.set_variable("tab-bar-mode", Value::NIL);
    eval
}

fn made_frame(eval: &Context, made: Value) -> &crate::window::Frame {
    let id = crate::window::FrameId(made.as_frame_id().expect("frame id"));
    eval.frame_manager().get(id).expect("new frame is live")
}

struct EmergencyEscapeProbeHost {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    trigger_auto_save: bool,
    recorded_mode_strings: Option<Rc<RefCell<Vec<(Vec<u8>, Vec<u8>)>>>>,
}

impl TerminalHost for EmergencyEscapeProbeHost {
    fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn supports_emergency_escape(&self) -> bool {
        true
    }

    fn run_emergency_escape(
        &mut self,
        reset_strings: &[u8],
        ops: &mut dyn EmergencyEscapeOps,
    ) -> bool {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.trigger_auto_save {
            ops.auto_save();
        }
        if let Some(recorded) = &self.recorded_mode_strings {
            recorded
                .borrow_mut()
                .push((reset_strings.to_vec(), ops.tty_mode_set_strings()));
        }
        true
    }
}

fn interactive_controlling_tty_context() -> Context {
    let eval = tty_root_frame_context();
    configure_terminal_runtime(
        TerminalRuntimeConfig::interactive(
            Some("xterm-256color".to_string()),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
                256,
            ),
        )
        .with_name("/dev/tty"),
    );
    eval
}

#[test]
fn controlling_tty_second_quit_interrupt_triggers_emergency_escape() {
    let mut eval = interactive_controlling_tty_context();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let recorded_mode_strings = Rc::new(RefCell::new(Vec::new()));
    set_terminal_host(Box::new(EmergencyEscapeProbeHost {
        calls: std::sync::Arc::clone(&calls),
        trigger_auto_save: true,
        recorded_mode_strings: Some(Rc::clone(&recorded_mode_strings)),
    }));
    builtin_set_terminal_parameter(
        &mut eval,
        &[
            Value::NIL,
            Value::symbol("tty-mode-reset-strings"),
            Value::list(vec![Value::string("<R1>"), Value::string("<R2>")]),
        ],
    )
    .expect("set tty-mode-reset-strings");
    builtin_set_terminal_parameter(
        &mut eval,
        &[
            Value::NIL,
            Value::symbol("tty-mode-set-strings"),
            Value::list(vec![Value::string("<S1>"), Value::string("<S2>")]),
        ],
    )
    .expect("set tty-mode-set-strings");
    eval.set_variable("inhibit-quit", Value::T);

    // 1st C-g sets quit-flag without entering emergency escape.
    eval.record_quit_interrupts(1);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(eval.quit_flag_value().is_truthy());
    assert!(eval.inhibit_quit.is_truthy());

    // 2nd C-g while quit-flag is non-nil enters controlling-TTY emergency escape
    // instead of incrementing force_quit_count or clearing inhibit-quit, and
    // forwards GNU's tty-mode-reset-strings / tty-mode-set-strings.
    eval.record_quit_interrupts(1);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(eval.quit_flag_value().is_truthy());
    assert!(eval.inhibit_quit.is_truthy());
    assert_eq!(
        recorded_mode_strings.borrow().as_slice(),
        &[(b"<R1><R2>".to_vec(), b"<S1><S2>".to_vec())]
    );

    // A 3rd C-g still enters emergency escape rather than clearing inhibit-quit.
    eval.record_quit_interrupts(1);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(eval.quit_flag_value().is_truthy());
    assert!(eval.inhibit_quit.is_truthy());

    // Batched presses (3 at once from quit-flag == nil): press 1 sets
    // quit-flag, presses 2 and 3 both invoke emergency escape without dropping
    // the trailing press.
    eval.set_quit_flag_value(Value::NIL);
    eval.record_quit_interrupts(3);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);
    assert!(eval.quit_flag_value().is_truthy());
    assert!(eval.inhibit_quit.is_truthy());

    reset_terminal_host();
}

#[test]
fn suspended_or_non_tty_terminal_falls_back_to_force_quit_count() {
    let mut eval = interactive_controlling_tty_context();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    set_terminal_host(Box::new(EmergencyEscapeProbeHost {
        calls: std::sync::Arc::clone(&calls),
        trigger_auto_save: false,
        recorded_mode_strings: None,
    }));
    // GNU get_named_terminal(dev_tty) returns NULL when the controlling tty
    // is suspended (src/terminal.c:274 TERMINAL_ACTIVE_P).
    builtin_suspend_tty(&mut eval, &[]).expect("suspend controlling tty");
    eval.set_variable("inhibit-quit", Value::T);

    eval.record_quit_interrupts(1);
    eval.record_quit_interrupts(1);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(eval.inhibit_quit.is_truthy());

    // 3rd C-g clears inhibit-quit via force_quit_count == 3.
    eval.record_quit_interrupts(1);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(eval.inhibit_quit.is_nil());

    // A secondary termcap TTY (name != "/dev/tty") must NOT trigger
    // controlling-TTY emergency escape even if its host implements it.
    configure_terminal_runtime(
        TerminalRuntimeConfig::interactive(
            Some("xterm-256color".to_string()),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
                256,
            ),
        )
        .with_name("/dev/pts/9"),
    );
    eval.set_quit_flag_value(Value::NIL);
    eval.set_variable("inhibit-quit", Value::T);
    eval.record_quit_interrupts(3);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(eval.inhibit_quit.is_nil());

    // Window-system terminal falls back to force_quit_count == 3.
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":0",
        )
        .expect("X11 display identity"),
    ));
    eval.set_quit_flag_value(Value::NIL);
    eval.set_variable("inhibit-quit", Value::T);
    eval.record_quit_interrupts(3);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(eval.inhibit_quit.is_nil());

    // Inactive/batch (non-termcap) initial terminal also falls back.
    reset_terminal_thread_locals();
    // rt A3: a Context heap cannot be installed while another is installed on
    // this thread. Suspend the interactive Context (consuming park) before
    // constructing the batch one; the parked value is not evaluated again.
    let _parked_eval = eval.park_for_test();
    let mut batch_eval = Context::new(crate::test_utils::unit_runtime());
    set_terminal_host(Box::new(EmergencyEscapeProbeHost {
        calls: std::sync::Arc::clone(&calls),
        trigger_auto_save: false,
        recorded_mode_strings: None,
    }));
    batch_eval.set_variable("inhibit-quit", Value::T);
    batch_eval.record_quit_interrupts(3);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(batch_eval.inhibit_quit.is_nil());

    reset_terminal_host();
}

/// #18052 r10 Item 2: when a controlling `/dev/tty` terminal has a host whose
/// `run_emergency_escape` returns `false` — either via the default trait impl
/// (`supports_emergency_escape() == false`) or by advertising support and
/// declining dynamically — `maybe_quit()` MUST fall back to GNU's
/// `force_quit_count` path (`src/keyboard.c:12712-12720`) so 3 `C-g` presses
/// under `inhibit-quit = t` clear `inhibit-quit` and signal `quit`.
#[test]
fn controlling_tty_declining_emergency_escape_host_falls_back_to_force_quit_count() {
    struct DefaultNoEscapeHost;
    impl TerminalHost for DefaultNoEscapeHost {
        fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    struct DynamicDeclineEscapeHost {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl TerminalHost for DynamicDeclineEscapeHost {
        fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn supports_emergency_escape(&self) -> bool {
            true
        }
        fn run_emergency_escape(
            &mut self,
            _reset_strings: &[u8],
            _ops: &mut dyn EmergencyEscapeOps,
        ) -> bool {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            false
        }
    }

    // Case 1: default TerminalHost (supports_emergency_escape() == false).
    let mut eval = interactive_controlling_tty_context();
    eval.setup_thread_locals();
    set_terminal_host(Box::new(DefaultNoEscapeHost));
    assert!(!has_active_controlling_tty_emergency_escape());
    eval.set_variable("inhibit-quit", Value::T);
    eval.quit_requested.request_n(2);
    eval.maybe_quit()
        .expect("2 C-g under inhibit-quit with non-escaping host must not quit");
    assert!(eval.is_inhibit_quit_live());
    eval.quit_requested.request();
    assert!(
        eval.maybe_quit().is_err(),
        "3rd C-g with default non-escaping host must fall back to force_quit_count and quit"
    );
    assert!(!eval.is_inhibit_quit_live());

    // Case 2: host advertises supports_emergency_escape() == true but
    // dynamically returns false from run_emergency_escape().
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    set_terminal_host(Box::new(DynamicDeclineEscapeHost {
        calls: std::sync::Arc::clone(&calls),
    }));
    assert!(has_active_controlling_tty_emergency_escape());
    eval.overwrite_owned_quit_flag(Value::NIL);
    eval.set_variable("inhibit-quit", Value::T);
    eval.quit_requested.request_n(2);
    eval.maybe_quit()
        .expect("2 C-g when host declines emergency escape must not quit");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(eval.is_inhibit_quit_live());
    assert_eq!(eval.quit_requested.owned_pending(), 2);

    eval.quit_requested.request();
    assert!(
        eval.maybe_quit().is_err(),
        "3rd C-g when host declines emergency escape must fall back to force_quit_count and quit"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(!eval.is_inhibit_quit_live());

    reset_terminal_host();
}

#[test]
fn tty_mode_strings_forwarded_on_suspend_resume_suspend_emacs_and_delete() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();

    struct ModeRecordingHost {
        events: Rc<RefCell<Vec<(&'static str, Vec<u8>)>>>,
        suspend_requests: Rc<RefCell<Vec<(Option<Vec<u8>>, bool, Option<std::path::PathBuf>)>>>,
    }
    impl TerminalHost for ModeRecordingHost {
        fn suspend_tty(&mut self, reset_strings: &[u8]) -> Result<(), String> {
            self.events
                .borrow_mut()
                .push(("suspend", reset_strings.to_vec()));
            Ok(())
        }
        fn resume_tty(&mut self, set_strings: &[u8]) -> Result<(), String> {
            self.events
                .borrow_mut()
                .push(("resume", set_strings.to_vec()));
            Ok(())
        }
        fn delete_terminal(&mut self, reset_strings: &[u8]) -> Result<(), String> {
            self.events
                .borrow_mut()
                .push(("delete", reset_strings.to_vec()));
            Ok(())
        }
        fn sys_suspend(&mut self, request: SuspendRequest<'_>) -> Result<(), String> {
            self.events.borrow_mut().push(("sys_suspend", Vec::new()));
            self.suspend_requests.borrow_mut().push((
                request.stuffstring.map(|s| s.to_vec()),
                request.cannot_suspend,
                request.cwd.map(|p| p.to_path_buf()),
            ));
            Ok(())
        }
    }

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    let events = Rc::new(RefCell::new(Vec::new()));
    let suspend_requests = Rc::new(RefCell::new(Vec::new()));
    set_terminal_host(Box::new(ModeRecordingHost {
        events: Rc::clone(&events),
        suspend_requests: Rc::clone(&suspend_requests),
    }));

    // Mix strings, non-strings, and improper list tail; GNU walks car-to-cdr,
    // emits only STRINGP elements verbatim, and stops on non-cons tails.
    let reset_list = Value::cons(
        Value::string("<R1>"),
        Value::cons(
            Value::fixnum(42),
            Value::cons(Value::string("<R2>"), Value::string("tail-ignored")),
        ),
    );
    let set_list = Value::list(vec![
        Value::string("<S1>"),
        Value::NIL,
        Value::string("<S2>"),
    ]);
    builtin_set_terminal_parameter(
        &mut eval,
        &[
            Value::NIL,
            Value::symbol("tty-mode-reset-strings"),
            reset_list,
        ],
    )
    .unwrap();
    builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("tty-mode-set-strings"), set_list],
    )
    .unwrap();

    builtin_suspend_tty(&mut eval, &[]).unwrap();
    builtin_resume_tty(&mut eval, &[]).unwrap();
    eval.set_variable("cannot-suspend", Value::T);
    eval.set_variable("default-directory", Value::string("/tmp"));
    builtin_suspend_emacs(&mut eval, &[Value::string("echo hi")]).unwrap();
    builtin_delete_terminal(&mut eval, &[Value::NIL, Value::T]).unwrap();

    assert_eq!(
        events.borrow().as_slice(),
        &[
            ("suspend", b"<R1><R2>".to_vec()),
            ("resume", b"<S1><S2>".to_vec()),
            ("suspend", b"<R1><R2>".to_vec()),
            ("sys_suspend", Vec::new()),
            ("resume", b"<S1><S2>".to_vec()),
            ("delete", b"<R1><R2>".to_vec()),
        ]
    );
    assert_eq!(
        suspend_requests.borrow().as_slice(),
        &[(
            Some(b"echo hi".to_vec()),
            true,
            Some(std::path::PathBuf::from("/tmp")),
        )]
    );
}

#[test]
fn suspend_emacs_rejects_bad_stuffstring_and_suspended_other_tty() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    let log = Rc::new(RefCell::new(Vec::new()));
    set_terminal_host(Box::new(RecordingTerminalHost {
        log: Rc::clone(&log),
    }));
    eval.eval_str(
        r#"
(setq suspend-events nil)
(setq suspend-hook (list (lambda () (setq suspend-events (cons 'suspend suspend-events)))))
(setq suspend-resume-hook (list (lambda () (setq suspend-events (cons 'resume suspend-events)))))
"#,
    )
    .expect("install suspend hooks");

    // Non-string stuffstring must signal wrong-type-argument before suspend-hook runs.
    match builtin_suspend_emacs(&mut eval, &[Value::fixnum(123)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(123)]);
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }
    assert_eq!(
        eval.eval_str("suspend-events").unwrap(),
        Value::NIL,
        "bad stuffstring must error before suspend-hook runs"
    );

    // Open a second Termcap TTY via make-terminal-frame and suspend it; GNU
    // checks `tty_list && tty_list->next` across ALL live TTYs (including
    // suspended ones).
    eval.set_variable("noninteractive", Value::NIL);
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let sec_requests = Rc::new(RefCell::new(Vec::new()));
    let sec_log = Rc::new(RefCell::new(Vec::new()));
    eval.set_tty_frame_host_factory(Box::new(RecordingTtyFrameHostFactory {
        requests: Rc::clone(&sec_requests),
        lifecycle: Rc::clone(&sec_log),
    }));
    let sec_params = Value::list(vec![
        Value::cons(Value::symbol("tty"), Value::string("/dev/pts/7")),
        Value::cons(Value::symbol("tty-type"), Value::string("xterm-256color")),
    ]);
    let sec_frame = crate::emacs_core::frame::builtin_make_terminal_frame(&mut eval, &[sec_params])
        .expect("open secondary tty");
    let secondary = builtin_frame_terminal(&mut eval, &[sec_frame]).expect("secondary terminal");
    builtin_suspend_tty(&mut eval, &[secondary]).unwrap();
    match builtin_suspend_emacs(&mut eval, &[]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string(
                    "There are other tty frames open; close them before suspending Emacs"
                )]
            );
        }
        other => panic!("expected other tty error, got {other:?}"),
    }
    assert_eq!(
        eval.eval_str("suspend-events").unwrap(),
        Value::NIL,
        "other tty error must signal before suspend-hook runs"
    );

    // Deleting the suspended second TTY without `force` must succeed while the
    // primary TTY is still active (GNU `src/terminal.c:395-403`), after which
    // suspend-emacs runs hooks in order.
    builtin_delete_terminal(&mut eval, &[secondary]).unwrap();
    assert_eq!(builtin_suspend_emacs(&mut eval, &[]).unwrap(), Value::NIL);
    assert_eq!(
        format!("{}", eval.eval_str("(nreverse suspend-events)").unwrap()),
        "(suspend resume)"
    );
}

#[test]
fn suspend_emacs_resizes_selected_frame_before_resume_hook_when_tty_resized() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();

    struct ResizingSuspendHost {
        size: Rc<Cell<(u32, u32)>>,
        resized_to: (u32, u32),
    }
    impl TerminalHost for ResizingSuspendHost {
        fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn sys_suspend(&mut self, _request: SuspendRequest<'_>) -> Result<(), String> {
            // Simulate the terminal resizing while Emacs is stopped.
            self.size.set(self.resized_to);
            Ok(())
        }
        fn tty_winsize_cells(&mut self) -> Option<(u32, u32)> {
            Some(self.size.get())
        }
    }

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("noninteractive", Value::NIL);
    eval.set_variable("menu-bar-mode", Value::NIL);
    eval.set_variable("tab-bar-mode", Value::NIL);
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let frame_id = eval.frame_manager_mut().create_frame("F1", 80, 24, scratch);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.set_window_system(None);
    }
    let _ = eval.frame_manager_mut().select_frame(frame_id);

    let size = Rc::new(Cell::new((80, 24)));
    set_terminal_host(Box::new(ResizingSuspendHost {
        size: Rc::clone(&size),
        resized_to: (100, 32),
    }));

    eval.eval_str(
        r#"
(setq observed-resume-dims nil)
(setq observed-resume-hook-count 0)
(setq suspend-resume-hook
      (list (lambda ()
              (setq observed-resume-hook-count (1+ observed-resume-hook-count))
              (setq observed-resume-dims
                    (list (frame-parameter nil 'width)
                          (frame-parameter nil 'height))))))
"#,
    )
    .expect("install suspend-resume-hook");

    builtin_suspend_emacs(&mut eval, &[]).expect("suspend-emacs");
    let frame = eval.frame_manager().get(frame_id).expect("frame");
    assert_eq!((frame.width, frame.height), (100, 32));
    assert_eq!(
        format!("{}", eval.eval_str("observed-resume-dims").unwrap()),
        "(100 32)",
        "suspend-resume-hook must observe the post-resume TTY dimensions (GNU src/keyboard.c:12470-12474)"
    );
    assert_eq!(
        format!("{}", eval.eval_str("observed-resume-hook-count").unwrap()),
        "1",
        "suspend-resume-hook must run exactly once on post-resume resize"
    );
}

#[test]
fn suspend_emacs_ignores_zero_or_missing_post_resume_winsize() {
    crate::test_utils::init_test_tracing();

    struct OptionalSizeSuspendHost {
        size: Rc<Cell<Option<(u32, u32)>>>,
        post_resume_size: Option<(u32, u32)>,
    }
    impl TerminalHost for OptionalSizeSuspendHost {
        fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn sys_suspend(&mut self, _request: SuspendRequest<'_>) -> Result<(), String> {
            self.size.set(self.post_resume_size);
            Ok(())
        }
        fn tty_winsize_cells(&mut self) -> Option<(u32, u32)> {
            self.size.get()
        }
    }

    for post_resume_size in [Some((0, 0)), None] {
        reset_terminal_thread_locals();
        let mut eval = Context::new(crate::test_utils::unit_runtime());
        eval.set_variable("noninteractive", Value::NIL);
        eval.set_variable("menu-bar-mode", Value::NIL);
        eval.set_variable("tab-bar-mode", Value::NIL);
        configure_terminal_runtime(TerminalRuntimeConfig::interactive(
            Some("xterm-256color".to_string()),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
                256,
            ),
        ));
        let scratch = eval.edit.buffers.create_buffer("*scratch*");
        eval.edit.buffers.set_current(scratch);
        let frame_id = eval.frame_manager_mut().create_frame("F1", 80, 24, scratch);
        {
            let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
            frame.char_width = 1.0;
            frame.char_height = 1.0;
            frame.set_window_system(None);
        }
        let _ = eval.frame_manager_mut().select_frame(frame_id);

        let size = Rc::new(Cell::new(Some((80, 24))));
        set_terminal_host(Box::new(OptionalSizeSuspendHost {
            size: Rc::clone(&size),
            post_resume_size,
        }));

        eval.eval_str(
            r#"
(setq observed-resume-dims nil)
(setq observed-resume-hook-count 0)
(setq suspend-resume-hook
      (list (lambda ()
              (setq observed-resume-hook-count (1+ observed-resume-hook-count))
              (setq observed-resume-dims
                    (list (frame-parameter nil 'width)
                          (frame-parameter nil 'height))))))
"#,
        )
        .expect("install suspend-resume-hook");

        builtin_suspend_emacs(&mut eval, &[]).expect("suspend-emacs");
        let frame = eval.frame_manager().get(frame_id).expect("frame");
        assert_eq!(
            (frame.width, frame.height),
            (80, 24),
            "post-resume size {post_resume_size:?} must leave frame size unchanged"
        );
        assert_eq!(
            format!("{}", eval.eval_str("observed-resume-dims").unwrap()),
            "(80 24)",
            "suspend-resume-hook must still see original size for {post_resume_size:?}"
        );
        assert_eq!(
            format!("{}", eval.eval_str("observed-resume-hook-count").unwrap()),
            "1",
            "suspend-resume-hook must run exactly once for {post_resume_size:?}"
        );
    }
}

#[test]
fn tty_mode_strings_circular_list_terminates_without_hanging() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let pure_cycle = eval
        .eval_str(r#"(let ((x (list "<A>" "<B>"))) (setcdr (cdr x) x) x)"#)
        .expect("build pure circular list");
    builtin_set_terminal_parameter(
        &mut eval,
        &[
            Value::NIL,
            Value::symbol("tty-mode-reset-strings"),
            pure_cycle,
        ],
    )
    .expect("set pure circular tty-mode-reset-strings");

    // Deliberate safety divergence from GNU `tty_send_additional_strings`
    // (which has no cycle guard and loops indefinitely): collection must
    // terminate deterministically via Floyd's cycle detector.
    let pure_bytes = terminal_mode_strings_bytes(TERMINAL_ID, "tty-mode-reset-strings");
    assert_eq!(
        pure_bytes, b"<A><B><A><B>",
        "Floyd cycle guard must terminate after 4 steps on 2-node cycle"
    );

    // Also verify a lasso/rho-shaped list with a non-cyclic prefix (`A -> B -> C -> B -> ...`).
    let lasso = eval
        .eval_str(
            r#"(let* ((loop (list "<B>" "<C>")) (head (cons "<A>" loop))) (setcdr (cdr loop) loop) head)"#,
        )
        .expect("build lasso circular list");
    builtin_set_terminal_parameter(
        &mut eval,
        &[Value::NIL, Value::symbol("tty-mode-set-strings"), lasso],
    )
    .expect("set lasso circular tty-mode-set-strings");
    let lasso_bytes = terminal_mode_strings_bytes(TERMINAL_ID, "tty-mode-set-strings");
    assert_eq!(
        lasso_bytes, b"<A><B><C><B>",
        "Floyd cycle guard must terminate deterministically on lasso-shaped list"
    );
}

struct OutputBufferRecordingHost {
    events: Rc<RefCell<Vec<String>>>,
}

impl TerminalHost for OutputBufferRecordingHost {
    fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
        self.events.borrow_mut().push("suspend".to_string());
        Ok(())
    }

    fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
        self.events.borrow_mut().push("resume".to_string());
        Ok(())
    }

    fn set_output_buffer_size(&mut self, size: usize) {
        self.events.borrow_mut().push(format!("buffer:{size}"));
    }
}

#[test]
fn tty_output_buffer_size_updates_pinned_terminal_and_notifies_host() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::none(),
    ));
    let events = Rc::new(RefCell::new(Vec::new()));
    set_terminal_host(Box::new(OutputBufferRecordingHost {
        events: Rc::clone(&events),
    }));

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(scratch);
    let f1 = eval.frame_manager_mut().create_frame("F1", 80, 24, scratch);
    let _ = eval.frame_manager_mut().select_frame(f1);

    assert_eq!(
        builtin_tty_output_buffer_size_eval(&eval, &[Value::NIL]).unwrap(),
        Value::fixnum(0)
    );
    builtin_tty_set_output_buffer_size_eval(&mut eval, &[Value::fixnum(4096), Value::NIL])
        .expect("set output buffer size on live tty");
    assert_eq!(
        builtin_tty_output_buffer_size_eval(&eval, &[Value::NIL]).unwrap(),
        Value::fixnum(4096)
    );
    assert_eq!(
        events.borrow().as_slice(),
        &["suspend", "buffer:4096", "resume"]
    );
}

#[test]
fn has_controlling_tty_matches_only_dev_tty_not_secondary_devices() {
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    assert!(!has_controlling_tty());

    configure_terminal_runtime(
        TerminalRuntimeConfig::interactive(
            Some("xterm".to_string()),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::none(),
        )
        .with_name("/dev/pts/42"),
    );
    assert!(
        !has_controlling_tty(),
        "secondary tty device must not satisfy controlling dev_tty check"
    );

    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("xterm".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::none(),
    ));
    assert!(has_controlling_tty());
}

#[path = "gc_heap_ownership_test.rs"]
mod gc_heap_ownership;
