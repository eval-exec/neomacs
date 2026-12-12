//! S3b.1 class 5: a Green worker's tooltips and help-echo tooltip generation
//! reach main's display host (display-crate unit route rows).
//!
//! Full interactive `x-popup-menu` / `x-popup-dialog` / parked-worker rows live
//! alongside the other interactive popup host tests in
//! `crates/neovm-core/tests/moved_display_host/display_suite/popup_host_route_core_test.rs`,
//! where `neovm-core`'s command-input wait loop and menu shortcut hooks are
//! installed.
//!
//! GNU Emacs 31.1 (`a360712c9d`) has no thread check in `Fx_show_tip` /
//! `Fx_hide_tip` (`src/xfns.c:9026, 9370`; `src/pgtkfns.c`) or
//! `show_help_echo` (`src/keyboard.c:2259`).

use crate::emacs_core::display_host::FrameFontRequest;
use crate::window::DisplayFrameManagerExt;
use neomacs_display_protocol::tooltip::{TooltipGeneration, TooltipRequest};
use neovm_eval::emacs_core::eval::{
    Context, DisplayHost, FontPxProbeResult, GuiFrameHostRequest, ResolvedFrameFont,
};
use neovm_eval::emacs_core::print::print_value;
use neovm_value::display_vocab::FrameId;
use neovm_value::error::EvalResult;
use neovm_value::value::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Default)]
struct TooltipHostState {
    shown_tooltips: RefCell<Vec<(FrameId, TooltipRequest)>>,
    hide_tooltip_calls: Cell<u32>,
    hide_tooltip_result: Cell<bool>,
    tooltip_generation: Cell<Option<u64>>,
    font_resolutions: Cell<u32>,
    font_query_families: RefCell<Vec<Option<String>>>,
    fail_show_tooltip: Cell<bool>,
    fail_hide_tooltip: Cell<bool>,
}

struct RecordingTooltipHost {
    state: Rc<TooltipHostState>,
    resolved_font: ResolvedFrameFont,
}

impl DisplayHost for RecordingTooltipHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_frame_font(
        &mut self,
        _frame_id: FrameId,
        _device_scale: neomacs_display_protocol::geometry::DeviceScale,
        _request: FrameFontRequest,
    ) -> Result<Option<ResolvedFrameFont>, String> {
        self.state
            .font_resolutions
            .set(self.state.font_resolutions.get() + 1);
        Ok(Some(self.resolved_font.clone()))
    }

    fn resolve_frame_font_query(
        &mut self,
        query: neovm_eval::emacs_core::eval::FrameFontQuery,
    ) -> Result<Option<ResolvedFrameFont>, String> {
        self.state
            .font_resolutions
            .set(self.state.font_resolutions.get() + 1);
        self.state
            .font_query_families
            .borrow_mut()
            .push(query.family);
        Ok(Some(self.resolved_font.clone()))
    }

    fn show_tooltip(&mut self, frame_id: FrameId, request: TooltipRequest) -> Result<(), String> {
        if self.state.fail_show_tooltip.get() {
            return Err("tooltip host refused".to_owned());
        }
        self.state
            .shown_tooltips
            .borrow_mut()
            .push((frame_id, request));
        Ok(())
    }

    fn hide_tooltip(&mut self) -> Result<bool, String> {
        if self.state.fail_hide_tooltip.get() {
            return Err("hide tooltip host refused".to_owned());
        }
        self.state
            .hide_tooltip_calls
            .set(self.state.hide_tooltip_calls.get() + 1);
        Ok(self.state.hide_tooltip_result.get())
    }

    fn tooltip_generation(&self) -> Option<TooltipGeneration> {
        self.state
            .tooltip_generation
            .get()
            .map(TooltipGeneration::from_raw)
    }
}

fn sample_resolved_font() -> ResolvedFrameFont {
    crate::test_utils::window_cmds_host::resolved_frame_font(
        "Tooltip Mono",
        "TooltipMono",
        140,
        FontPxProbeResult {
            pixel_size: 14,
            height: 17,
            ascent: 11,
            descent: 3,
            max_width: 8,
            space_width: 8,
            average_width: 8,
        },
    )
}

fn test_show_help_echo(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    let help = args.first().copied().unwrap_or(Value::NIL);
    ctx.show_help_echo(help, Value::NIL, Value::NIL, Value::fixnum(0))?;
    Ok(Value::NIL)
}

/// Mirrors `TtyMenuHelpUpdate::publish`, which passes a freshly allocated
/// `Value::string(...)` directly into `Context::show_help_echo` (not rooted in
/// any caller Lisp arg slot).
fn test_show_help_echo_fresh(ctx: &mut Context, _args: Vec<Value>) -> EvalResult {
    let help = Value::string("Fresh Help!");
    ctx.show_help_echo(help, Value::NIL, Value::NIL, Value::fixnum(0))?;
    Ok(Value::NIL)
}

fn register_test_subrs(ev: &mut Context) {
    use neovm_eval::emacs_core::builtins::SubrArity;
    use neovm_eval::emacs_core::subr::{NativeFn, SubrSpec};
    ev.register_subr(neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-show-tip",
        NativeFn::ContextVec(crate::emacs_core::display::builtin_x_show_tip_eval),
        SubrArity::new(1, Some(6)),
    )));
    ev.register_subr(neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-hide-tip",
        NativeFn::ContextVec(crate::emacs_core::display::builtin_x_hide_tip_eval),
        SubrArity::new(0, Some(0)),
    )));
    ev.register_subr(neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-test-show-help-echo",
        NativeFn::ContextVec(test_show_help_echo),
        SubrArity::new(1, Some(1)),
    )));
    ev.register_subr(neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-test-show-help-echo-fresh",
        NativeFn::ContextVec(test_show_help_echo_fresh),
        SubrArity::new(0, Some(0)),
    )));
}

fn hosted() -> (Context, Rc<TooltipHostState>, FrameId) {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    register_test_subrs(&mut ev);
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    let state = Rc::new(TooltipHostState::default());
    state.hide_tooltip_result.set(true);
    ev.set_display_host(Box::new(RecordingTooltipHost {
        state: Rc::clone(&state),
        resolved_font: sample_resolved_font(),
    }));
    (ev, state, root)
}

fn eval(ev: &mut Context, form: &str) -> String {
    match ev.eval_str(form) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn on_worker(form: &str) -> String {
    format!(
        "(thread-join (make-thread (lambda () \
           (condition-case e {form} \
             (error (list 'err (car (cdr e)))) \
             (quit (list 'quit e))))))"
    )
}

/// A worker's `x-show-tip` (with styled face triggering frame font resolution
/// in `tooltip.rs:293`) and `x-hide-tip` reach main's host and produce the
/// exact same return values and `TooltipRequest` as main on a fresh World.
#[test]
fn a_worker_shows_and_hides_a_tooltip_like_main() {
    let form = "(let ((s (copy-sequence \"Help!\"))) \
                  (put-text-property 0 5 'face 'bold s) \
                  (list (x-show-tip s nil nil 5 10 20) (x-hide-tip)))";

    let (mut main_ev, main_state, _main_root) = hosted();
    let main_out = eval(&mut main_ev, form);
    assert_eq!(main_out, "(nil t)");
    let main_tooltips = main_state.shown_tooltips.borrow().clone();
    let main_hides = main_state.hide_tooltip_calls.get();
    let main_fonts = main_state.font_resolutions.get();
    assert_eq!(main_tooltips.len(), 1);
    assert_eq!(main_tooltips[0].1.runs.len(), 1);
    assert!(
        main_tooltips[0].1.runs[0].font.is_some(),
        "main resolves tooltip run font"
    );
    drop(main_ev);

    let (mut worker_ev, worker_state, _worker_root) = hosted();
    let worker_out = eval(&mut worker_ev, &on_worker(form));
    assert_eq!(worker_out, main_out);
    assert_eq!(*worker_state.shown_tooltips.borrow(), main_tooltips);
    assert_eq!(worker_state.hide_tooltip_calls.get(), main_hides);
    assert_eq!(worker_state.font_resolutions.get(), main_fonts);
}

/// Host refusals on `x-show-tip` and `x-hide-tip` surface on a worker with the
/// exact `(error MESSAGE)` main produces.
#[test]
fn a_worker_sees_tooltip_host_errors_like_main() {
    let (mut ev, state, _root) = hosted();

    state.fail_show_tooltip.set(true);
    let show_form = "(x-show-tip \"boom\")";
    let main_show = eval(
        &mut ev,
        &format!("(condition-case e {show_form} (error (car (cdr e))))"),
    );
    assert_eq!(main_show, "\"tooltip host refused\"");
    assert_eq!(
        eval(&mut ev, &on_worker(show_form)),
        format!("(err {main_show})")
    );
    state.fail_show_tooltip.set(false);

    state.fail_hide_tooltip.set(true);
    let hide_form = "(x-hide-tip)";
    let main_hide = eval(
        &mut ev,
        &format!("(condition-case e {hide_form} (error (car (cdr e))))"),
    );
    assert_eq!(main_hide, "\"hide tooltip host refused\"");
    assert_eq!(
        eval(&mut ev, &on_worker(hide_form)),
        format!("(err {main_hide})")
    );
}

/// An unhosted owner (no host, no hosted session) preserves today's behaviour.
#[test]
fn an_unhosted_owner_keeps_existing_tooltip_and_popup_behaviour() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    register_test_subrs(&mut ev);
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let _root = ev.frame_manager_mut().create_frame("Batch", 80, 24, buf);
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");

    assert_eq!(
        eval(&mut ev, &on_worker("(x-show-tip \"hello\")")),
        "(err \"Window system frame should be used\")"
    );
    assert_eq!(eval(&mut ev, &on_worker("(x-hide-tip)")), "nil");
    assert_eq!(
        eval(
            &mut ev,
            &on_worker("(x-popup-menu t '(\"T\" (\"P\" (\"A\" . alpha))))")
        ),
        "nil"
    );
    assert_eq!(
        eval(
            &mut ev,
            &on_worker("(x-popup-dialog t '(\"Confirm\" (\"Yes\" . t)))")
        ),
        "nil"
    );
}

/// A quit arriving while a worker's tooltip hop waits on main propagates as a
/// `quit` condition, and the next call succeeds cleanly.
#[test]
fn a_quit_during_a_workers_tooltip_hops_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };

    let (mut ev, _state, _root) = hosted();

    let hide_form = on_worker("(list 'answered (x-hide-tip))");
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, &hide_form), "(quit (quit))");
    assert_eq!(eval(&mut ev, &hide_form), "(answered t)");

    let show_form = on_worker("(list 'answered (x-show-tip \"hello\"))");
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, &show_form), "(quit (quit))");
    assert_eq!(eval(&mut ev, &show_form), "(answered nil)");
}

/// `show_help_echo_with_idle_policy` (`keyboard.rs:6715`) stamps the host's
/// `tooltip_generation` onto the help string as `neomacs-tooltip-generation`
/// on a worker identically to main, and delivers a quit during the hop.
#[test]
fn a_worker_show_help_echo_carries_hosts_tooltip_generation_like_main() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };

    let setup = "(progn \
                   (defvar captured-gen 'unset) \
                   (setq show-help-function \
                         (lambda (help) \
                           (setq captured-gen \
                                 (and (stringp help) \
                                      (get-text-property 0 'neomacs-tooltip-generation help))))))";
    let form = "(progn (setq captured-gen 'unset) \
                       (neomacs-test-show-help-echo \"Open doc\") \
                       captured-gen)";

    let (mut main_ev, main_state, _r) = hosted();
    main_state.tooltip_generation.set(Some(42));
    main_ev.eval_str(setup).expect("setup");
    let main_gen = eval(&mut main_ev, form);
    assert_eq!(main_gen, "42");
    drop(main_ev);

    let (mut worker_ev, worker_state, _r) = hosted();
    worker_state.tooltip_generation.set(Some(42));
    worker_ev.eval_str(setup).expect("setup");
    assert_eq!(eval(&mut worker_ev, &on_worker(form)), main_gen);

    interrupt_next_host_call_for_test(&worker_ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut worker_ev, &on_worker(form)), "(quit (quit))");
    assert_eq!(eval(&mut worker_ev, &on_worker(form)), "42");
}

/// S3b.1 hop-roots: `tooltip.rs::text_runs` resolves `base = face_table().resolve("tooltip")`
/// (which holds `Option<Value>` fields like `family`) once before looping over
/// runs and calling `font::frame_font_for_request` per run. While the worker is
/// parked at the first run's font hop return, main replaces the `tooltip` face's
/// `:family` string and collects + reuses heap cells. `base` and `text` must
/// remain rooted across the hop so the second run still sees the original family.
#[test]
fn a_workers_multi_run_tooltip_keeps_base_face_rooted_across_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;

    let (mut ev, state, _r) = hosted();
    assert_eq!(
        eval(
            &mut ev,
            "(internal-set-lisp-face-attribute 'tooltip :family (copy-sequence \"Tooltip Base\") 0)"
        ),
        "tooltip"
    );
    let form = "(let ((s (copy-sequence \"ABCD\"))) \
                  (put-text-property 0 2 'face 'bold s) \
                  (put-text-property 2 4 'face 'italic s) \
                  (x-show-tip s))";
    park_worker_at_next_host_call_return_for_test(&mut ev, "tip-worker", form);
    assert_eq!(
        eval(
            &mut ev,
            "(internal-set-lisp-face-attribute 'tooltip :family \"Replaced\" 0)"
        ),
        "tooltip"
    );
    ev.gc_collect_exact();
    eval(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (make-string 12 ?x) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    assert_eq!(eval(&mut ev, "(thread-join tip-worker)"), "nil");
    assert_eq!(
        *state.font_query_families.borrow(),
        vec![
            Some("Tooltip Base".to_owned()),
            Some("Tooltip Base".to_owned()),
        ]
    );
}

/// S3b.1 hop-roots: `show_help_echo_with_idle_policy` calls `tooltip_generation_host()`
/// before reading `help`, `window`, `object`, `pos`. Callers such as
/// `TtyMenuHelpUpdate::publish` pass a freshly allocated unrooted `Value::string`.
/// A GC while parked at `tooltip_generation_host` must not collect it.
#[test]
fn a_workers_show_help_echo_keeps_fresh_help_string_rooted_across_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;

    let (mut ev, state, _r) = hosted();
    state.tooltip_generation.set(Some(42));
    eval(
        &mut ev,
        "(progn \
           (defvar captured-help nil) \
           (setq show-help-function \
                 (lambda (help) \
                   (setq captured-help \
                         (list (substring-no-properties help) \
                               (get-text-property 0 'neomacs-tooltip-generation help))))))",
    );
    park_worker_at_next_host_call_return_for_test(
        &mut ev,
        "help-worker",
        "(neomacs-test-show-help-echo-fresh)",
    );
    ev.gc_collect_exact();
    eval(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (make-string 12 ?x) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    assert_eq!(eval(&mut ev, "(thread-join help-worker)"), "nil");
    assert_eq!(eval(&mut ev, "captured-help"), "(\"Fresh Help!\" 42)");
}
