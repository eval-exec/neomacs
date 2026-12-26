//! Shutdown hook walks requiring the canonical Core runtime.

use crate::emacs_core::error::EvalResult;
use crate::emacs_core::eval::keyboard::{FatalSignal, FatalSignalShutdown};
use crate::emacs_core::eval::{Context, ShutdownPhase, ShutdownRequest};
use crate::emacs_core::hook_runtime::{hook_symbol_by_name, hook_value_by_id, run_hook_value};
use crate::emacs_core::{SymId, Value};
use neovm_display::window::DisplayFrameManagerExt;

/// Lisp variable on the Context that ran the dispatch. Each Context has
/// its own binding, so two Contexts do not share a log.
fn dispatch_log_symbol(ctx: &Context) -> SymId {
    hook_symbol_by_name(ctx, "neomacs--shutdown-dispatch-log")
}

fn cons_list(items: Vec<Value>) -> Value {
    items
        .into_iter()
        .rev()
        .fold(Value::NIL, |cdr, car| Value::cons(car, cdr))
}

fn list_items(mut list: Value) -> Vec<Value> {
    let mut items = Vec::new();
    while !list.is_nil() {
        assert!(list.is_cons(), "dispatch list");
        items.push(list.cons_car());
        list = list.cons_cdr();
    }
    items
}

/// Records each shutdown auto-save upcall. Shutdown reaches the canonical
/// `Fdo_auto_save` body only through the eval-owned `AutoSaveHooks` table
/// (a redefined or unbound `do-auto-save` function cell cannot intercept
/// it), so the recorder sits on that one path: the calling thread's
/// auto-save body, installed through the evaluator's authority fence.
/// The record is a Lisp list on this Context:
/// `(args phase-fixnum . stored-flag)`, consed onto
/// `neomacs--shutdown-dispatch-log`.
fn recording_shutdown_auto_save(
    ctx: &mut Context,
    no_message: Value,
    current: Value,
) -> EvalResult {
    let phase = ctx.shutdown_phase;
    let request_stored = ctx.shutdown_request().is_some();
    let stored = if request_stored { Value::T } else { Value::NIL };
    let record = Value::cons(
        cons_list(vec![no_message, current]),
        Value::cons(Value::fixnum(phase as u8 as i64), stored),
    );
    let sym = dispatch_log_symbol(ctx);
    let prev = hook_value_by_id(ctx, sym).unwrap_or(Value::NIL);
    ctx.assign_by_id(sym, Value::cons(record, prev));
    Ok(Value::NIL)
}

/// Clear this Context's log and route the thread's auto-save upcalls to the
/// recorder until the returned guard drops.
#[must_use = "the recorder is removed when the guard drops"]
fn install_recording_shutdown_auto_save(ctx: &mut Context) -> impl Drop + use<> {
    ctx.assign_by_id(dispatch_log_symbol(ctx), Value::NIL);
    neovm_eval::test_support::authority::auto_save_body_scope_for_test(recording_shutdown_auto_save)
}

fn assert_shutdown_dispatches(ctx: &Context, count: usize) {
    let list = hook_value_by_id(ctx, dispatch_log_symbol(ctx)).unwrap_or(Value::NIL);
    let mut rows = list_items(list);
    rows.reverse();
    assert_eq!(rows.len(), count, "shutdown dispatch count");
    for (index, record) in rows.iter().enumerate() {
        assert!(record.is_cons(), "dispatch record");
        let args = list_items(record.cons_car());
        let tail = record.cons_cdr();
        assert!(tail.is_cons(), "dispatch phase");
        assert_eq!(
            args,
            vec![Value::T, Value::NIL],
            "dispatch {index} arguments"
        );
        assert_eq!(
            tail.cons_car().as_fixnum(),
            Some(ShutdownPhase::Dying as u8 as i64),
            "dispatch {index} phase"
        );
        assert!(
            tail.cons_cdr().is_nil(),
            "dispatch {index} saw a stored request"
        );
    }
}

#[test]
fn kill_emacs_hook_runs_once_before_dying_and_later_walks_stay_silent() {
    let mut ctx = crate::test_utils::new_context();
    ctx.eval_str(
        r#"(progn
  (setq n 0)
  (setq during nil)
  (setq probe-ran nil)
  (setq kill-emacs-hook (lambda ()
    (setq during inhibit-redisplay)
    (setq n (1+ n))))
  (setq probe-hook (lambda () (setq probe-ran t))))"#,
    )
    .expect("install hooks");
    let _recorder = install_recording_shutdown_auto_save(&mut ctx);
    let flow = ctx
        .shutdown_with_hooks(ShutdownRequest {
            exit_code: 0,
            restart: false,
        })
        .expect_err("shutdown");
    assert!(flow.is_shutdown());
    assert_eq!(ctx.shutdown_phase, ShutdownPhase::Dying);
    assert!(ctx.eval_str("during").expect("during").is_nil());
    assert_eq!(ctx.eval_str("n").expect("n"), Value::fixnum(1));
    assert!(ctx.eval_str("inhibit-redisplay").expect("inhibit").is_t());
    assert!(
        ctx.eval_str("(run-hooks 'probe-hook)")
            .expect("run-hooks")
            .is_nil()
    );
    assert!(
        ctx.eval_str("(run-hook-with-args-until-success 'probe-hook)")
            .expect("until-success")
            .is_nil()
    );
    assert!(
        ctx.eval_str("(run-hook-with-args-until-failure 'probe-hook)")
            .expect("until-failure")
            .is_t()
    );
    assert!(ctx.eval_str("probe-ran").expect("probe-ran").is_nil());
    assert_shutdown_dispatches(&ctx, 1);
}

#[test]
fn hook_callback_kill_emacs_does_not_run_the_remaining_callbacks() {
    // GNU-observable shape: `Fkill_emacs` does not return, so the rest of
    // the walk does not run. Here `Flow::shutdown` propagates through the
    // walker and is not swallowed.
    let mut ctx = crate::test_utils::new_context();
    ctx.eval_str(
        r#"(progn
  (setq first nil)
  (setq second nil)
  (setq probe-hook (list
    (lambda () (setq first t) (kill-emacs 0))
    (lambda () (setq second t)))))"#,
    )
    .expect("install probe");
    let _recorder = install_recording_shutdown_auto_save(&mut ctx);
    let sym = hook_symbol_by_name(&ctx, "probe-hook");
    let value = hook_value_by_id(&ctx, sym).expect("probe value");
    let flow = run_hook_value(&mut ctx, sym, value, &[], true).expect_err("shutdown flow");
    assert!(flow.is_shutdown());
    assert_eq!(ctx.eval_str("first").expect("first"), Value::T);
    assert!(ctx.eval_str("second").expect("second").is_nil());
    assert_eq!(ctx.shutdown_phase, ShutdownPhase::Dying);
    assert_shutdown_dispatches(&ctx, 1);
}

/// These liveness observers answer from this Context's frame table,
/// the same live-frame rule as
/// `frame-live-p`, and `t` for a terminal object while a frame is live
/// (TTY `terminal-live-p`).
fn install_display_liveness_standins(ctx: &mut Context) {
    use crate::emacs_core::subr::{FixedMin1, SubrSpec};
    use neovm_value::value::{ValueKind, VecLikeType};

    fn selected_frame(ctx: &mut Context, _args: &[Value]) -> EvalResult {
        Ok(match ctx.frame_manager().selected_frame() {
            Some(frame) => Value::make_frame(frame.id.0),
            None => Value::NIL,
        })
    }
    fn frame_live_p(ctx: &mut Context, args: &[Value]) -> EvalResult {
        let live = args
            .first()
            .and_then(|value| value.as_frame_id())
            .and_then(|id| {
                ctx.frame_manager()
                    .get(neovm_value::display_vocab::FrameId(id))
            })
            .is_some();
        Ok(Value::bool_val(live))
    }
    fn frame_terminal(ctx: &mut Context, _args: &[Value]) -> EvalResult {
        Ok(match ctx.frame_manager().selected_frame() {
            Some(frame) => Value::make_terminal(frame.terminal_id()),
            None => Value::NIL,
        })
    }
    fn terminal_live_p(ctx: &mut Context, args: &[Value]) -> EvalResult {
        let terminal = matches!(
            args.first().copied().map(Value::kind),
            Some(ValueKind::Veclike(VecLikeType::Terminal))
        );
        let frame_live = ctx
            .frame_manager()
            .frame_list()
            .into_iter()
            .any(|id| ctx.frame_manager().get(id).is_some());
        Ok(Value::bool_val(terminal && frame_live))
    }
    ctx.register_subr(SubrSpec::fixed0("selected-frame", |ctx| {
        selected_frame(ctx, &[])
    }));
    ctx.register_subr(SubrSpec::fixed1(
        "frame-live-p",
        |ctx, a0| frame_live_p(ctx, &[a0]),
        FixedMin1::One,
    ));
    ctx.register_subr(SubrSpec::fixed1(
        "frame-terminal",
        |ctx, a0| frame_terminal(ctx, &[a0]),
        FixedMin1::Zero,
    ));
    ctx.register_subr(SubrSpec::fixed1(
        "terminal-live-p",
        |ctx, a0| terminal_live_p(ctx, &[a0]),
        FixedMin1::One,
    ));
}

fn insert_live_tty_frame(ctx: &mut Context) {
    use crate::emacs_core::eval::data::window_state::{Frame, Window};
    use neovm_edit::emacs_core::display_metrics::{Rect, WindowId};

    let scratch = ctx.buffer_manager_mut().create_buffer("*scratch*");
    let frames = ctx.frame_manager_mut();
    let frame_id = neovm_value::display_vocab::FrameId(frames.next_frame_id);
    frames.next_frame_id += 1;
    // Frame ids are not reused. Drop a tombstone anyway so a wrapped id
    // cannot answer `framep` with a previous frame's output method.
    frames.deleted_frames.remove(&frame_id);
    // Frame creation is the mint. This helper inserts the Frame struct
    // directly, so it mints the heap object the same way create_frame does.
    let _frame_object = Value::mint_frame(frame_id.0);
    let window_id = WindowId(frames.next_window_id);
    frames.next_window_id += 1;
    let minibuffer_id = WindowId(frames.next_window_id);
    frames.next_window_id += 1;
    let root = Window::new_leaf(window_id, scratch, Rect::new(0.0, 0.0, 80.0, 24.0));
    let frame = Frame::new(
        frame_id,
        Value::string("F1"),
        crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID,
        80,
        24,
        root,
        minibuffer_id,
    );
    frames.frames.insert(frame_id, frame);
    frames.selected = Some(frame_id);
    frames.terminal_top_frames.insert(
        crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID,
        frame_id,
    );
}

#[must_use = "the recorder is removed when the guard drops"]
fn install_last_terminal_hook(ctx: &mut Context) -> impl Drop + use<> {
    insert_live_tty_frame(ctx);
    install_display_liveness_standins(ctx);
    ctx.eval_str(
        r#"(progn
  (setq n 0)
  (setq during nil)
  (setq frame-was-live nil)
  (setq terminal-was-live nil)
  (setq kill-emacs-hook (lambda ()
    (setq during inhibit-redisplay)
    (setq n (1+ n))
    (setq frame-was-live (frame-live-p (selected-frame)))
    (setq terminal-was-live (terminal-live-p (frame-terminal))))))"#,
    )
    .expect("install hook");
    install_recording_shutdown_auto_save(ctx)
}

fn assert_last_terminal_exit(ctx: &mut Context) {
    assert_eq!(ctx.shutdown_phase, ShutdownPhase::Dying);
    assert!(ctx.eval_str("during").expect("during").is_nil());
    assert_eq!(ctx.eval_str("n").expect("n"), Value::fixnum(1));
    assert!(ctx.eval_str("frame-was-live").expect("frame").is_t());
    assert!(ctx.eval_str("terminal-was-live").expect("terminal").is_t());
    assert!(ctx.eval_str("inhibit-redisplay").expect("inhibit").is_t());
    assert_eq!(
        ctx.shutdown_request().expect("request"),
        ShutdownRequest::fatal_signal(FatalSignal::Hangup)
    );
    assert_shutdown_dispatches(ctx, 1);
}

#[test]
fn last_terminal_disconnect_enters_dying_after_kill_emacs_hook() {
    // GNU Emacs 31.1 a360712c9d, keyboard.c:8113-8124 and emacs.c:441-462.
    // Last-terminal hangup exits with SIGHUP (code 1) after one
    // kill-emacs-hook call that still sees a live frame and terminal.
    // Delete hooks do not run. Accepted pty evidence:
    // escape-gnu-tty-hangup-2821-artifacts-20261110T210907Z
    // Unattested GNU, not the attested oracle. Source contract at a360712c9d,
    // kill.log "KILL frame=t terminal=t", delete.log absent, exit 1.
    let mut ctx = crate::test_utils::new_context();
    let _recorder = install_last_terminal_hook(&mut ctx);
    ctx.handle_display_terminal_disconnect();
    assert_last_terminal_exit(&mut ctx);
    drop(_recorder);
    drop(ctx);

    // GNU's SIGHUP path calls `Fkill_emacs` again while the first call
    // is still on the stack (`emacs.c:453-460`). A disconnect during
    // InProgress re-enters the hook instead of returning nil.
    let mut during = crate::test_utils::new_context();
    let _during_recorder = install_last_terminal_hook(&mut during);
    during.shutdown_phase = ShutdownPhase::InProgress;
    during.handle_display_terminal_disconnect();
    assert_last_terminal_exit(&mut during);
}

#[test]
fn nested_kill_emacs_inside_the_hook_reenters_and_keeps_the_inner_code() {
    // GNU probe: hook A calls `(kill-emacs 5)` on its first run, hook B
    // is later on the list, outer `(kill-emacs 0)`. The inner call runs
    // the list again and the process exits 5. Log shape: HOOK 1, HOOK 2,
    // SECOND-HOOK. B runs once, inside the inner run.
    let mut ctx = crate::test_utils::new_context();
    ctx.eval_str(
        r#"(progn
  (setq n 0)
  (setq second 0)
  (setq kill-emacs-hook (list
    (lambda ()
      (setq n (1+ n))
      (if (= n 1) (progn (kill-emacs 5))))
    (lambda ()
      (setq second (1+ second))))))"#,
    )
    .expect("install hooks");
    let _recorder = install_recording_shutdown_auto_save(&mut ctx);
    ctx.eval_str("(kill-emacs 0)")
        .expect_err("inner shutdown propagates");
    assert_eq!(ctx.shutdown_request().expect("inner").exit_code, 5);
    assert_eq!(ctx.eval_str("n").expect("n"), Value::fixnum(2));
    assert_eq!(ctx.eval_str("second").expect("second"), Value::fixnum(1));
    assert_eq!(ctx.shutdown_phase, ShutdownPhase::Dying);
    assert!(ctx.eval_str("inhibit-redisplay").expect("inhibit").is_t());
    assert_shutdown_dispatches(&ctx, 1);
}

#[test]
fn dying_retry_skips_the_hook_and_keeps_a_published_request() {
    let mut ctx = crate::test_utils::new_context();
    ctx.eval_str(
        r#"(progn
  (setq n 0)
  (setq kill-emacs-hook (lambda () (setq n (1+ n)))))"#,
    )
    .expect("install hook");
    let _recorder = install_recording_shutdown_auto_save(&mut ctx);
    ctx.shutdown_phase = ShutdownPhase::Dying;
    let flow = ctx
        .shutdown_with_hooks(ShutdownRequest {
            exit_code: 3,
            restart: false,
        })
        .expect_err("retry");
    assert!(flow.is_shutdown());
    assert_eq!(ctx.shutdown_request().expect("published").exit_code, 3);
    assert_eq!(ctx.eval_str("n").expect("n"), Value::fixnum(0));
    assert_eq!(ctx.shutdown_phase, ShutdownPhase::Dying);
    let again = ctx
        .shutdown_with_hooks(ShutdownRequest {
            exit_code: 0,
            restart: false,
        })
        .expect_err("published request stays");
    assert!(again.is_shutdown());
    assert_eq!(ctx.shutdown_request().expect("still 3").exit_code, 3);
    assert_eq!(ctx.eval_str("n").expect("n"), Value::fixnum(0));
    assert_eq!(ctx.shutdown_phase, ShutdownPhase::Dying);
    assert_shutdown_dispatches(&ctx, 1);
}

fn daemon_context_with_graphical_terminal() -> (
    Context,
    crate::window::FrameId,
    crate::window::FrameId,
    crate::host_input::HostInputPublisher,
) {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};

    let mut ctx = crate::test_utils::new_context();
    ctx.configure_daemon(Some("test-daemon".to_owned()), None);
    let scratch = ctx.buffer_manager_mut().create_buffer("*scratch*");
    ctx.buffer_manager_mut().set_current(scratch);
    let initial_frame = ctx.frame_manager_mut().create_frame("F1", 80, 25, scratch);
    if let Some(frame) = ctx.frame_manager_mut().get_mut(initial_frame) {
        frame.initial = true;
    }
    crate::emacs_core::terminal::pure::ensure_terminal_runtime_owner(
        1,
        "initial_terminal",
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::inactive(),
    );
    ctx.frame_manager_mut()
        .move_frame_to_terminal(initial_frame, 1);
    crate::emacs_core::terminal::pure::retire_unattached_initial_terminal(&mut ctx)
        .expect("daemon startup retires unattached terminal 0");

    let identity = GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-test")
        .expect("valid Wayland display name");
    ctx.initialize_graphical_terminal(identity);
    let gui_frame = ctx.frame_manager_mut().create_frame_on_terminal(
        "F2",
        crate::emacs_core::terminal::pure::TERMINAL_ID,
        80,
        25,
        scratch,
    );
    if let Some(frame) = ctx.frame_manager_mut().get_mut(gui_frame) {
        frame.set_window_system(Some(Value::symbol("neo")));
    }
    ctx.frame_manager_mut().select_frame(gui_frame);
    ctx.sync_keyboard_terminal_owner();

    let publisher = crate::host_input::HostInputPublisher::install(&mut ctx);
    (ctx, initial_frame, gui_frame, publisher)
}

#[test]
fn display_disconnected_during_daemon_kill_emacs_hook_preserves_exit_status_and_initial_frame() {
    // Issue #1439: daemon hook deletes graphical frames, compositor stops,
    // DisplayDisconnected arrives during sleep-for inside kill-emacs-hook.
    // Must NOT invoke handle-delete-frame on F1 or clobber exit status 15.
    let (mut ctx, initial_frame, gui_frame, publisher) = daemon_context_with_graphical_terminal();
    let _recorder = install_recording_shutdown_auto_save(&mut ctx);
    ctx.set_variable("test-gui-frame", Value::make_frame(gui_frame.0));
    ctx.eval_str(
        r#"(progn
  (setq hook-runs 0)
  (setq delete-frame-events 0)
  (define-key special-event-map [delete-frame]
    (lambda (_ev) (setq delete-frame-events (1+ delete-frame-events)) (kill-emacs 0)))
  (setq kill-emacs-hook
        (list (lambda ()
                (setq hook-runs (1+ hook-runs))
                (sleep-for 0.02)))))"#,
    )
    .expect("install hooks");

    // Delete graphical frame first (leaving empty graphical terminal + F1).
    ctx.eval_str("(delete-frame test-gui-frame t)")
        .expect("delete graphical frame");
    assert_eq!(ctx.frame_manager().frame_list(), vec![initial_frame]);

    publisher
        .send(crate::keyboard::InputEvent::DisplayDisconnected)
        .expect("publish DisplayDisconnected");

    ctx.eval_str("(kill-emacs 15)")
        .expect_err("kill-emacs unwinds with shutdown");
    assert_eq!(
        ctx.shutdown_request().expect("shutdown request").exit_code,
        15,
        "DisplayDisconnected during kill-emacs-hook must preserve outer exit code 15"
    );
    assert_eq!(
        ctx.eval_str("hook-runs").expect("hook-runs"),
        Value::fixnum(1),
        "kill-emacs-hook must not re-enter"
    );
    assert_eq!(
        ctx.eval_str("delete-frame-events")
            .expect("delete-frame-events"),
        Value::fixnum(0),
        "DisplayDisconnected must not dispatch delete-frame onto F1"
    );
    assert!(
        ctx.frame_manager().get(initial_frame).is_some(),
        "daemon initial frame F1 must remain intact"
    );
}

#[test]
fn display_disconnected_during_daemon_kill_emacs_hook_retires_live_gui_frame_without_aborting_exit()
{
    // Issue #1440: daemon hook stops compositor while a graphical frame is
    // still live. DisplayDisconnected must retire the graphical frame via
    // noelisp, restore F1 as selected frame, and let (kill-emacs 15) finish.
    let (mut ctx, initial_frame, gui_frame, publisher) = daemon_context_with_graphical_terminal();
    let _recorder = install_recording_shutdown_auto_save(&mut ctx);
    ctx.eval_str(
        r#"(progn
  (setq hook-runs 0)
  (setq delete-frame-events 0)
  (define-key special-event-map [delete-frame]
    (lambda (_ev) (setq delete-frame-events (1+ delete-frame-events))))
  (setq kill-emacs-hook
        (list (lambda ()
                (setq hook-runs (1+ hook-runs))
                (sleep-for 0.02)))))"#,
    )
    .expect("install hooks");

    publisher
        .send(crate::keyboard::InputEvent::DisplayDisconnected)
        .expect("publish DisplayDisconnected");

    ctx.eval_str("(kill-emacs 15)")
        .expect_err("kill-emacs unwinds with shutdown");
    assert_eq!(
        ctx.shutdown_request().expect("shutdown request").exit_code,
        15
    );
    assert_eq!(
        ctx.eval_str("hook-runs").expect("hook-runs"),
        Value::fixnum(1)
    );
    assert_eq!(
        ctx.eval_str("delete-frame-events")
            .expect("delete-frame-events"),
        Value::fixnum(0)
    );
    assert!(
        ctx.frame_manager().get(gui_frame).is_none(),
        "dead graphical frame must be retired via noelisp"
    );
    assert_eq!(
        ctx.frame_manager().selected_frame().map(|f| f.id),
        Some(initial_frame),
        "selected frame must fall back to daemon initial frame F1"
    );
}

#[test]
fn display_disconnected_outside_kill_emacs_retires_gui_frame_and_keeps_daemon_alive() {
    let (mut ctx, initial_frame, gui_frame, publisher) = daemon_context_with_graphical_terminal();
    publisher
        .send(crate::keyboard::InputEvent::DisplayDisconnected)
        .expect("publish DisplayDisconnected");

    ctx.eval_str("(sleep-for 0.02)")
        .expect("daemon stays alive when graphical display disconnects");

    assert!(
        ctx.shutdown_request().is_none(),
        "daemon with live initial terminal must not exit on graphical disconnect"
    );
    assert!(
        ctx.frame_manager().get(gui_frame).is_none(),
        "lost display's graphical frame must be retired"
    );
    assert_eq!(
        ctx.frame_manager().frame_list(),
        vec![initial_frame],
        "only the daemon's initial frame should remain"
    );
    assert_eq!(
        ctx.frame_manager().selected_frame().map(|f| f.id),
        Some(initial_frame)
    );
}

#[test]
fn display_disconnected_on_sole_gui_terminal_exits_70_when_running_and_preserves_code_in_hook() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};

    // 1. Standalone GUI Emacs outside kill-emacs: GNU x_connection_closed
    //    (src/xterm.c:26981) exits with status 70 after running kill-emacs-hook.
    let mut ctx = crate::test_utils::new_context();
    let _recorder = install_recording_shutdown_auto_save(&mut ctx);
    let scratch = ctx.buffer_manager_mut().create_buffer("*scratch*");
    ctx.buffer_manager_mut().set_current(scratch);
    let identity = GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-solo")
        .expect("valid Wayland display name");
    ctx.initialize_graphical_terminal(identity);
    let gui_frame = ctx.frame_manager_mut().create_frame_on_terminal(
        "F1",
        crate::emacs_core::terminal::pure::TERMINAL_ID,
        80,
        25,
        scratch,
    );
    if let Some(frame) = ctx.frame_manager_mut().get_mut(gui_frame) {
        frame.set_window_system(Some(Value::symbol("neo")));
    }
    ctx.frame_manager_mut().select_frame(gui_frame);
    ctx.sync_keyboard_terminal_owner();
    ctx.set_variable("test-solo-gui-frame", Value::make_frame(gui_frame.0));
    ctx.eval_str(
        "(progn
  (setq hook-runs 0)
  (setq hook-saw-gui-frame-live 'unset)
  (setq hook-saw-terminals 'unset)
  (setq kill-emacs-hook
        (list (lambda ()
                (setq hook-runs (1+ hook-runs))
                (setq hook-saw-gui-frame-live (frame-live-p test-solo-gui-frame))
                (setq hook-saw-terminals (terminal-list))))))",
    )
    .expect("install hook");
    let publisher = crate::host_input::HostInputPublisher::install(&mut ctx);
    publisher
        .send(crate::keyboard::InputEvent::DisplayDisconnected)
        .expect("publish DisplayDisconnected");

    ctx.eval_str("(sleep-for 0.02)")
        .expect_err("sole graphical disconnect must initiate shutdown");
    assert_eq!(
        ctx.shutdown_request().expect("shutdown request").exit_code,
        70
    );
    assert_eq!(
        ctx.eval_str("hook-runs").expect("hook-runs"),
        Value::fixnum(1)
    );
    assert!(
        ctx.eval_str("hook-saw-gui-frame-live")
            .expect("hook-saw-gui-frame-live")
            .is_nil(),
        "GNU x_connection_closed retires dead graphical frames before running kill-emacs-hook"
    );
    assert!(
        ctx.eval_str("hook-saw-terminals")
            .expect("hook-saw-terminals")
            .is_nil(),
        "GNU x_connection_closed retires the dead graphical terminal before running kill-emacs-hook"
    );
    drop(_recorder);
    drop(ctx);

    // 2. Non-local exit (`throw`) from `kill-emacs-hook` on sole graphical
    //    disconnect must propagate to its enclosing `catch` rather than being
    //    swallowed after retiring the graphical terminal.
    let mut throwing = crate::test_utils::new_context();
    let _throwing_recorder = install_recording_shutdown_auto_save(&mut throwing);
    let scratch = throwing.buffer_manager_mut().create_buffer("*scratch*");
    throwing.buffer_manager_mut().set_current(scratch);
    let identity = GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-throw")
        .expect("valid Wayland display name");
    throwing.initialize_graphical_terminal(identity);
    let gui_frame = throwing.frame_manager_mut().create_frame_on_terminal(
        "F1",
        crate::emacs_core::terminal::pure::TERMINAL_ID,
        80,
        25,
        scratch,
    );
    if let Some(frame) = throwing.frame_manager_mut().get_mut(gui_frame) {
        frame.set_window_system(Some(Value::symbol("neo")));
    }
    throwing.frame_manager_mut().select_frame(gui_frame);
    throwing.sync_keyboard_terminal_owner();
    throwing
        .eval_str("(setq kill-emacs-hook (list (lambda () (throw 'abort-exit 'caught-throw))))")
        .expect("install throwing hook");
    let publisher = crate::host_input::HostInputPublisher::install(&mut throwing);
    publisher
        .send(crate::keyboard::InputEvent::DisplayDisconnected)
        .expect("publish DisplayDisconnected");
    let caught = throwing
        .eval_str("(catch 'abort-exit (sleep-for 0.02) 'swallowed)")
        .expect("throw from kill-emacs-hook must reach enclosing catch");
    assert_eq!(caught, Value::symbol("caught-throw"));
    assert!(throwing.shutdown_request().is_none());
    drop(_throwing_recorder);
    drop(throwing);

    // 3. Standalone GUI Emacs whose kill-emacs-hook stops its own compositor:
    //    must NOT re-enter kill-emacs-hook or overwrite (kill-emacs 15) with 70.
    let mut in_hook = crate::test_utils::new_context();
    let _in_hook_recorder = install_recording_shutdown_auto_save(&mut in_hook);
    let scratch = in_hook.buffer_manager_mut().create_buffer("*scratch*");
    in_hook.buffer_manager_mut().set_current(scratch);
    let identity = GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-solo-2")
        .expect("valid Wayland display name");
    in_hook.initialize_graphical_terminal(identity);
    let gui_frame = in_hook.frame_manager_mut().create_frame_on_terminal(
        "F1",
        crate::emacs_core::terminal::pure::TERMINAL_ID,
        80,
        25,
        scratch,
    );
    if let Some(frame) = in_hook.frame_manager_mut().get_mut(gui_frame) {
        frame.set_window_system(Some(Value::symbol("neo")));
    }
    in_hook.frame_manager_mut().select_frame(gui_frame);
    in_hook.sync_keyboard_terminal_owner();
    in_hook
        .eval_str(
            "(progn (setq hook-runs 0) (setq kill-emacs-hook (list (lambda () (setq hook-runs (1+ hook-runs)) (sleep-for 0.02)))))",
        )
        .expect("install hook");
    let publisher = crate::host_input::HostInputPublisher::install(&mut in_hook);
    publisher
        .send(crate::keyboard::InputEvent::DisplayDisconnected)
        .expect("publish DisplayDisconnected");

    in_hook
        .eval_str("(kill-emacs 15)")
        .expect_err("outer kill-emacs completes");
    assert_eq!(
        in_hook
            .shutdown_request()
            .expect("shutdown request")
            .exit_code,
        15,
        "DisplayDisconnected during standalone kill-emacs-hook must preserve exit code 15"
    );
    assert_eq!(
        in_hook.eval_str("hook-runs").expect("hook-runs"),
        Value::fixnum(1)
    );
}
