use super::*;
#[doc(hidden)]
pub use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};

#[test]
fn pending_targets_join_until_transaction_reset() {
    let mut scope = PendingScope::None;
    scope.raise(PendingScope::Some);
    scope.raise(PendingScope::None);
    assert_eq!(scope, PendingScope::Some);
    scope.raise(PendingScope::All);
    scope.raise(PendingScope::Some);
    assert_eq!(scope, PendingScope::All);
}

#[test]
fn callback_and_active_guard_restore_during_rust_unwind() {
    use std::cell::Cell;
    use std::rc::Rc;
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let restored = Rc::new(Cell::new(false));
    let observed = restored.clone();
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |_| {
        observed.set(true)
    }));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eval.gnu_redisplay_hooks.active = RedisplayActiveOwner::RedisplayTransaction;
        let binding_count = eval.specpdl.len();
        let restrictions = eval.edit.buffers.reset_outermost_restrictions();
        let callback = eval.redisplay_fn.take();
        let _guard = RedisplayTransaction {
            eval: &mut eval,
            restrictions: Some(restrictions),
            callback,
            preparation: None,
            binding_count,
        };
        panic!("simulated frontend unwind");
    }));
    assert!(outcome.is_err());
    assert!(!eval.gnu_redisplay_hooks.active.is_active());
    let mut callback = eval.redisplay_fn.take().expect("restored frontend");
    callback(&mut eval);
    assert!(restored.get());
}

#[test]
fn exceptional_layout_payload_remains_owned_until_taken() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let payload = Value::string("fresh layout throw");
    eval.defer_redisplay_hook_flow(Flow::throw(Value::symbol("layout-test"), payload));
    assert!(eval.redisplay_hook_flow_pending());
    eval.defer_redisplay_hook_flow(Flow::throw(Value::symbol("later"), Value::NIL));
    let flow = eval
        .gnu_redisplay_hooks
        .layout_flow
        .take()
        .expect("first flow retained");
    assert_eq!(flow.as_throw().expect("throw").value, payload);
    assert!(!eval.redisplay_hook_flow_pending());
}

#[test]
fn physical_redraw_waits_for_exact_rendered_frame_not_hook_or_display_ack() {
    let mut state = RedisplayHookOwnership::default();
    let first = FrameId(1);
    let second = FrameId(2);
    state.request_physical_redraw(first);
    state.request_physical_redraw(second);
    state.redisplay_frames.insert(first);
    state.acknowledge_frame_target(first);
    assert!(!state.redisplay_frames.contains(&first));
    assert!(state.take_physical_redraw(first));
    assert!(!state.take_physical_redraw(first));
    assert!(state.take_physical_redraw(second));
}

#[test]
fn committed_scroll_guard_keeps_outer_active_owner_and_restores_idle_owner() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    {
        let guard = eval.gnu_guard_committed_scroll();
        assert!(guard.eval.gnu_redisplay_hooks.active.is_active());
    }
    assert!(!eval.gnu_redisplay_hooks.active.is_active());
    eval.gnu_redisplay_hooks.active = RedisplayActiveOwner::RedisplayTransaction;
    {
        let _guard = eval.gnu_guard_committed_scroll();
    }
    assert!(eval.gnu_redisplay_hooks.active.is_active());
}

#[test]
fn redisplay_policy_guard_restores_nested_numeric_selector_on_unwind() {
    let initial = gnu_redisplay_hooks_enabled();
    {
        let _outer = RedisplayHookPolicyGuard::legacy();
        assert!(!gnu_redisplay_hooks_enabled());
        {
            let _inner = RedisplayHookPolicyGuard::gnu();
            assert!(gnu_redisplay_hooks_enabled());
        }
        assert!(!gnu_redisplay_hooks_enabled());
        let result = std::panic::catch_unwind(|| {
            let _inner = RedisplayHookPolicyGuard::gnu();
            assert!(gnu_redisplay_hooks_enabled());
            panic!("exercise numeric redisplay policy cleanup");
        });
        assert!(result.is_err());
        assert!(!gnu_redisplay_hooks_enabled());
    }
    assert_eq!(gnu_redisplay_hooks_enabled(), initial);
}

/// A Rust panic through the frontend callback must not evaluate Lisp while
/// unwinding (P4.11): the transaction's Drop retires the pushed bindings
/// storage-only, so neither the unwind form nor the variable watcher runs.
#[test]
fn redisplay_transaction_panic_fallback_never_calls_panicking_lisp() {
    fn panic_on_recovery_lisp(eval: &mut Context, _: Vec<Value>) -> EvalResult {
        eval.obarray
            .set_symbol_value("redisplay-recovery-lisp-ran", Value::T);
        panic!("Lisp callback must not run during Rust panic recovery");
    }
    let _policy = RedisplayHookPolicyGuard::gnu();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let sentinel = neovm_value::intern::intern("redisplay-recovery-lisp-ran");
    let symbol = neovm_value::intern::intern("redisplay-recovery-watched");
    eval.obarray.set_symbol_value_id(sentinel, Value::NIL);
    eval.obarray.set_symbol_value_id(symbol, Value::fixnum(10));
    let count = eval.specpdl.len();
    eval.register_subr(SubrSpec::new(
        "redisplay-recovery-panic",
        NativeFn::ContextVec(panic_on_recovery_lisp),
        SubrArity::new(0, None),
    ));
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        eval.try_specbind(symbol, Value::fixnum(20))
            .expect("frontend binds saved value");
        crate::emacs_core::advice::builtin_add_variable_watcher(
            eval,
            vec![
                Value::from_sym_id(symbol),
                Value::symbol("redisplay-recovery-panic"),
            ],
        )
        .expect("register recovery watcher");
        let cleanup = Value::list(vec![Value::symbol("redisplay-recovery-panic")]);
        eval.specpdl.push(SpecBinding::UnwindProtect {
            forms: cleanup,
            lexenv: eval.lexenv,
        });
        panic!("simulate frontend panic");
    }));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = eval.redisplay_with_force_flow(true);
    }));
    assert!(outcome.is_err());
    assert_eq!(eval.obarray.symbol_value_id_or_nil(sentinel), Value::NIL);
    assert_eq!(
        eval.obarray.symbol_value_id_or_nil(symbol),
        Value::fixnum(10)
    );
    assert_eq!(eval.specpdl.len(), count);
    assert!(!eval.gnu_redisplay_hooks.active.is_active());
}

fn two_window_context() -> (Context, FrameId, WindowId, WindowId, BufferId, BufferId) {
    use crate::emacs_core::eval::data::window_state::{Frame, Window, WindowCellDimensions};
    use neovm_edit::emacs_core::display_metrics::Rect;
    use neovm_value::display_vocab::SplitDirection;
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let b1 = eval.edit.buffers.create_buffer("*skip-b1*");
    let b2 = eval.edit.buffers.create_buffer("*skip-b2*");
    eval.edit.buffers.set_current(b1);
    let fid = FrameId(77);
    let root_id = WindowId(770);
    let w1 = WindowId(771);
    let w2 = WindowId(772);
    let mini = WindowId(773);
    let mut frame = Frame::new(
        fid,
        Value::string("skip-frame"),
        0,
        800,
        480,
        Window::new_leaf(w1, b1, Rect::new(0.0, 0.0, 400.0, 464.0)),
        mini,
    );
    frame.tree.insert(Window::new_leaf(
        w2,
        b2,
        Rect::new(400.0, 0.0, 400.0, 464.0),
    ));
    frame.tree.insert(Window::Internal {
        id: root_id,
        direction: SplitDirection::Horizontal,
        children: vec![w1, w2],
        bounds: Rect::new(0.0, 0.0, 800.0, 464.0),
        parameters: Vec::new(),
        parameters_generation: 0,
        combination_limit: false,
        new_pixel: None,
        new_total: None,
        cell_dimensions: WindowCellDimensions::default(),
        new_normal: Value::make_float(1.0),
        normal_lines: Value::make_float(1.0),
        normal_cols: Value::make_float(1.0),
        top_line: 0,
        left_col: 0,
    });
    frame.tree.set_root(root_id);
    frame.selected_window = w1;
    frame.window_system = Some(Value::symbol("neomacs"));
    frame.redisplay_requested = false;
    frame.garbaged = false;
    eval.frames.frames.insert(fid, frame);
    eval.frames.selected = Some(fid);
    eval.note_chrome_generated(w1);
    eval.note_chrome_generated(w2);
    (eval, fid, w1, w2, b1, b2)
}

#[test]
fn gnu_window_needs_no_redisplay_gnu_policy_contract() {
    let _policy = RedisplayHookPolicyGuard::gnu();
    let (mut eval, frame, w1, w2, b1, b2) = two_window_context();
    let p1 = eval.gnu_window_point(frame, w1).expect("w1 point");
    let p2 = eval.gnu_window_point(frame, w2).expect("w2 point");
    eval.gnu_redisplay_hooks.last_points.insert(w1, p1);
    eval.gnu_redisplay_hooks.last_points.insert(w2, p2);
    eval.gnu_redisplay_hooks.windows = PendingScope::None;
    eval.gnu_redisplay_hooks.mode_lines = PendingScope::None;

    // Outside an active redisplay pass, never skip.
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w1));
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));

    // Inside a transaction with PendingScope::None: selected window is visited
    // (`just_this_one_p`), non-selected untouched window may skip.
    eval.gnu_redisplay_hooks.active = RedisplayActiveOwner::RedisplayTransaction;
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w1));
    assert!(eval.gnu_window_needs_no_redisplay(frame, w2));

    // Marking b1 mode-line (PendingScope::Some + redisplay_text(b1) + chrome_dirty(w1)):
    // w1 wakes, w2 still skips.
    eval.gnu_mark_buffer_mode_line(b1);
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w1));
    assert!(eval.gnu_window_needs_no_redisplay(frame, w2));

    // Minibuffer window never skips.
    if let Some(mini) = eval.frames.get(frame).and_then(|f| f.minibuffer_window) {
        assert!(!eval.gnu_window_needs_no_redisplay(frame, mini));
    }

    // PendingScope::All wakes w2.
    eval.gnu_redisplay_hooks.mode_lines = PendingScope::All;
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));
    eval.gnu_redisplay_hooks.mode_lines = PendingScope::Some;
    assert!(eval.gnu_window_needs_no_redisplay(frame, w2));

    // Point drift on w2 wakes w2.
    eval.gnu_redisplay_hooks
        .last_points
        .insert(w2, LispCharPos1::new(p2.as_i64() + 1));
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));
    eval.gnu_redisplay_hooks.last_points.insert(w2, p2);
    assert!(eval.gnu_window_needs_no_redisplay(frame, w2));

    // Marking b2 text or frame redisplay wakes w2.
    eval.gnu_mark_buffer_mode_line(b2);
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));
}

#[test]
fn gnu_window_needs_no_redisplay_legacy_policy_contract() {
    let _policy = RedisplayHookPolicyGuard::legacy();
    let (mut eval, frame, w1, w2, b1, _b2) = two_window_context();
    eval.gnu_redisplay_hooks.windows = PendingScope::None;
    eval.gnu_redisplay_hooks.mode_lines = PendingScope::None;

    // Outside an active redisplay pass, never skip.
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w1));
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));

    // Inside a legacy redisplay pass: global selected window never skips,
    // clean non-selected window skips.
    eval.gnu_redisplay_hooks.active = RedisplayActiveOwner::RedisplayTransaction;
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w1));
    assert!(eval.gnu_window_needs_no_redisplay(frame, w2));

    // Typed all-windows obligations (`PendingScope::All`) wake w2 under legacy policy.
    eval.gnu_mark_mode_lines_all();
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));
    eval.clear_all_windows_obligation();
    assert!(eval.gnu_window_needs_no_redisplay(frame, w2));
    eval.gnu_mark_windows_all();
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));
    eval.clear_all_windows_obligation();
    assert!(eval.gnu_window_needs_no_redisplay(frame, w2));

    // Marking only b1 chrome cache leaves w2 skippable.
    eval.gnu_mark_buffer_chrome_cache(b1);
    assert!(eval.gnu_window_needs_no_redisplay(frame, w2));

    // Marking all chrome dirty wakes w2.
    eval.mark_chrome_dirty_all();
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));
    eval.note_chrome_generated(w2);
    assert!(eval.gnu_window_needs_no_redisplay(frame, w2));

    // Frame redisplay_requested / garbaged wakes w2.
    eval.frames
        .get_mut(frame)
        .expect("frame")
        .redisplay_requested = true;
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));
    eval.frames
        .get_mut(frame)
        .expect("frame")
        .redisplay_requested = false;
    eval.frames.get_mut(frame).expect("frame").garbaged = true;
    assert!(!eval.gnu_window_needs_no_redisplay(frame, w2));
}

/// Rule: window-only redisplay/mode-line marks (`gnu_mark_window_redisplay`,
/// `gnu_mark_window_mode_line`) must NEVER be invisible to the default/legacy
/// policy, and must stay pending until acknowledged for that window.
#[test]
fn window_only_redisplay_marks_are_visible_under_both_policies() {
    for gnu_policy in [false, true] {
        let _policy = if gnu_policy {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let (mut eval, frame, w1, w2, _b1, _b2) = two_window_context();
        let p1 = eval.gnu_window_point(frame, w1).expect("w1 point");
        let p2 = eval.gnu_window_point(frame, w2).expect("w2 point");
        eval.gnu_redisplay_hooks.last_points.insert(w1, p1);
        eval.gnu_redisplay_hooks.last_points.insert(w2, p2);
        eval.gnu_redisplay_hooks.windows = PendingScope::None;
        eval.gnu_redisplay_hooks.mode_lines = PendingScope::None;
        eval.gnu_redisplay_hooks.active = RedisplayActiveOwner::RedisplayTransaction;

        assert!(
            eval.gnu_window_needs_no_redisplay(frame, w2),
            "baseline clean w2 skips (gnu_policy={gnu_policy})"
        );

        // Window-only redisplay mark (e.g. `set-window-cursor-type`, GNU window.c:8658).
        eval.gnu_mark_window_redisplay(w2);
        assert!(
            !eval.gnu_window_needs_no_redisplay(frame, w2),
            "gnu_mark_window_redisplay must wake w2 (gnu_policy={gnu_policy})"
        );

        // Acknowledging another window does NOT clear w2's mark.
        eval.note_gnu_frame_display_accepted(frame, [w1]);
        assert!(
            !eval.gnu_window_needs_no_redisplay(frame, w2),
            "unacknowledged w2 stays awake (gnu_policy={gnu_policy})"
        );

        // Acknowledging w2 clears its mark so w2 becomes skippable again.
        eval.note_gnu_frame_display_accepted(frame, [w2]);
        eval.gnu_redisplay_hooks.windows = PendingScope::None;
        assert!(
            eval.gnu_window_needs_no_redisplay(frame, w2),
            "acknowledged w2 skips again (gnu_policy={gnu_policy})"
        );

        // Window-only mode-line mark likewise wakes w2 under both policies.
        eval.gnu_mark_window_mode_line(w2);
        assert!(
            !eval.gnu_window_needs_no_redisplay(frame, w2),
            "gnu_mark_window_mode_line must wake w2 (gnu_policy={gnu_policy})"
        );
        eval.note_chrome_generated(w2);
        eval.note_gnu_frame_display_accepted(frame, [w2]);
        eval.gnu_redisplay_hooks.windows = PendingScope::None;
        assert!(
            eval.gnu_window_needs_no_redisplay(frame, w2),
            "acknowledged mode-line mark clears (gnu_policy={gnu_policy})"
        );
    }
}

/// Marks on windows belonging to invisible frames (e.g. hidden posframe/corfu
/// child frames) must NOT disable the idle fast-exit on visible frames.
#[test]
fn invisible_frame_window_mark_does_not_defeat_legacy_idle_fast_exit() {
    use crate::emacs_core::eval::data::window_state::{Frame, Window};
    use neovm_edit::emacs_core::display_metrics::Rect;
    use neovm_value::display_vocab::FrameVisibility;
    let _policy = RedisplayHookPolicyGuard::legacy();
    let (mut eval, visible_frame, _w1, _w2, b1, _b2) = two_window_context();
    eval.clear_all_windows_obligation();

    let hidden_fid = FrameId(88);
    let hidden_w = WindowId(881);
    let hidden_mini = WindowId(882);
    let mut hidden = Frame::new(
        hidden_fid,
        Value::string("hidden-child"),
        0,
        200,
        100,
        Window::new_leaf(hidden_w, b1, Rect::new(0.0, 0.0, 200.0, 84.0)),
        hidden_mini,
    );
    hidden.window_system = Some(Value::symbol("neomacs"));
    hidden.visibility = FrameVisibility::Invisible;
    hidden.redisplay_requested = false;
    hidden.garbaged = false;
    eval.frames.frames.insert(hidden_fid, hidden);

    assert!(eval.frames.frame_redisplay_p(visible_frame));
    assert!(!eval.frames.frame_redisplay_p(hidden_fid));

    // Mark the invisible frame's root window.
    eval.gnu_mark_window_redisplay(hidden_w);
    assert!(
        !eval.has_pending_visible_window_redisplay_marks(),
        "invisible-frame window mark must not block visible idle fast-exit"
    );
    // Marking a visible window DOES report pending visible work.
    eval.gnu_mark_window_redisplay(_w2);
    assert!(eval.has_pending_visible_window_redisplay_marks());
    eval.note_gnu_frame_display_accepted(visible_frame, [_w2]);
    assert!(
        !eval.has_pending_visible_window_redisplay_marks(),
        "after visible window is acknowledged, only invisible-frame mark remains and idle fast-exit returns"
    );
}

#[test]
fn buffer_window_count_fast_path_handles_regular_and_indirect_buffers() {
    let (mut eval, _frame, _w1, _w2, b1, b2) = two_window_context();
    let hidden = eval.edit.buffers.create_buffer(" *hidden-count-buf*");

    assert!(!eval.edit.buffers.any_indirect_buffers());
    // `two_window_context` places `b1` in both `w1` and the minibuffer leaf, `b2` in `w2`.
    assert_eq!(eval.frames.buffer_window_count(&eval.edit.buffers, b1), 2);
    assert_eq!(eval.frames.buffer_window_count(&eval.edit.buffers, b2), 1);
    assert_eq!(
        eval.frames.buffer_window_count(&eval.edit.buffers, hidden),
        0
    );

    let indirect_b1 = eval
        .edit
        .buffers
        .create_indirect_buffer(b1, "b1-indirect", false)
        .expect("create indirect buffer for b1");
    let indirect_b2 = eval
        .edit
        .buffers
        .create_indirect_buffer(b2, "b2-indirect", false)
        .expect("create indirect buffer for b2");
    assert!(eval.edit.buffers.any_indirect_buffers());
    assert_eq!(
        eval.frames
            .buffer_window_count(&eval.edit.buffers, indirect_b1),
        2,
        "indirect buffer must share base buffer window count (leaf + mini)"
    );
    assert_eq!(
        eval.frames
            .buffer_window_count(&eval.edit.buffers, indirect_b2),
        1,
        "indirect buffer must share base buffer window count (single leaf)"
    );
    assert_eq!(
        eval.frames.buffer_window_count(&eval.edit.buffers, hidden),
        0
    );
}
