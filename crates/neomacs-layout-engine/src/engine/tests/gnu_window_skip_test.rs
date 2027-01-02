//! Unit tests for GNU `needs_no_redisplay(w)` verbatim window skipping (F4,
//! `src/xdisp.c:14213-14231`, `:20479-20496`).

use super::*;
use crate::window_layout::WindowPartitionSignature;
use neovm_core::window::PresentedWindowRegions;
use std::cell::RefCell;
use std::rc::Rc;

fn split_two_window_eval() -> (
    Context,
    neovm_core::window::FrameId,
    neovm_core::window::WindowId,
    neovm_core::window::WindowId,
    BufferId,
    BufferId,
) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let b1 = eval.buffer_manager_mut().create_buffer("*f4-b1*");
    let b2 = eval.buffer_manager_mut().create_buffer("*f4-b2*");
    for (bid, text) in [(b1, "alpha one\nalpha two\n"), (b2, "beta one\nbeta two\n")] {
        let buf = eval.buffer_manager_mut().get_mut(bid).expect("buffer");
        buf.insert(text);
        buf.goto_emacs_byte_pos(neovm_core::buffer::EmacsBytePos::new(0));
    }
    eval.buffer_manager_mut().set_current(b1);
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("f4-unit", 800, 480, b1);
    bind_minibuffer_buffer(&mut eval, frame_id);
    let w1 = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let w2 = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            w1,
            neovm_core::window::SplitDirection::Horizontal,
            b2,
            None,
            neovm_core::window::SplitPlacement::AfterTarget,
        )
        .expect("split window");
    eval.eval_str(
        r#"(progn
             (add-variable-watcher 'header-line-format (symbol-function 'set-buffer-redisplay))
             (defvar f4u-hl1 0)
             (defvar f4u-hl2 0)
             (defvar f4u-ml1 0)
             (defvar f4u-ml2 0)
             (defvar f4u-wake-once nil)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (kill-local-variable 'header-line-format)
               (make-local-variable 'mode-line-format)
               (setq mode-line-format
                     '((:eval (progn (setq f4u-ml1 (1+ f4u-ml1)) " M1 ")))))
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (kill-local-variable 'header-line-format)
               (make-local-variable 'mode-line-format)
               (setq mode-line-format
                     '((:eval (progn (setq f4u-ml2 (1+ f4u-ml2)) " M2 ")))))
             (set-default 'header-line-format nil))"#,
    )
    .expect("setup buffers");
    (eval, frame_id, w1, w2, b1, b2)
}

fn run_redisplay_pass(
    eval: &mut Context,
    engine: &Rc<RefCell<LayoutEngine>>,
    frame_id: neovm_core::window::FrameId,
    force: bool,
) {
    let eng = Rc::clone(engine);
    eval.redisplay_fn = Some(neovm_core::emacs_core::eval::redisplay_painting(
        move |eval| {
            let mut engine = eng.borrow_mut();
            engine.layout_frame_rust(eval, frame_id);
            activate_last_engine_presentation(eval, &engine, frame_id);
        },
    ));
    eval.redisplay_with_force(force).expect("redisplay");
    eval.redisplay_fn = None;
}

fn counter(eval: &mut Context, name: &str) -> i64 {
    eval.eval_str(name)
        .expect("read counter")
        .as_fixnum()
        .expect("fixnum")
}

#[test]
fn partition_outer_and_non_chrome_match_ignores_chrome_height_only() {
    let base = PresentedWindowRegions {
        outer: Rect::new(0.0, 0.0, 400.0, 300.0),
        text_body: Rect::new(8.0, 0.0, 384.0, 283.0),
        tab_line: None,
        header_line: None,
        mode_line: Some(Rect::new(0.0, 283.0, 400.0, 17.0)),
        left_margin: None,
        right_margin: None,
        left_margin_columns: 0,
        right_margin_columns: 0,
        left_fringe: Some(Rect::new(0.0, 0.0, 8.0, 283.0)),
        right_fringe: Some(Rect::new(392.0, 0.0, 8.0, 283.0)),
        left_scroll_bar: None,
        right_scroll_bar: None,
        horizontal_scroll_bar: None,
        right_divider: None,
        bottom_divider: None,
    };
    let with_header = PresentedWindowRegions {
        text_body: Rect::new(8.0, 17.0, 384.0, 266.0),
        header_line: Some(Rect::new(0.0, 0.0, 400.0, 17.0)),
        left_fringe: Some(Rect::new(0.0, 17.0, 8.0, 266.0)),
        right_fringe: Some(Rect::new(392.0, 17.0, 8.0, 266.0)),
        ..base
    };
    let shifted_outer = PresentedWindowRegions {
        outer: Rect::new(10.0, 0.0, 400.0, 300.0),
        ..base
    };
    let wider_margin = PresentedWindowRegions {
        left_margin_columns: 2,
        ..base
    };
    let sig_base = WindowPartitionSignature::from_regions(base);
    let sig_header = WindowPartitionSignature::from_regions(with_header);
    let sig_outer = WindowPartitionSignature::from_regions(shifted_outer);
    let sig_margin = WindowPartitionSignature::from_regions(wider_margin);

    assert!(sig_base.outer_and_non_chrome_match(sig_header));
    assert!(!sig_base.outer_and_non_chrome_match(sig_outer));
    assert!(!sig_base.outer_and_non_chrome_match(sig_margin));
}

fn assert_f4_skip_and_wake_contract() {
    let (mut eval, frame_id, _w1, w2, _b1, _b2) = split_two_window_eval();
    let w2_disp = DisplayWindowId::new(w2.0 as i64);
    let engine = Rc::new(RefCell::new(
        crate::font::metrics::test_catalog::layout_engine(),
    ));

    // Initial full paint settles both windows.
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    let initial_accuracy = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.find_window(w2))
        .and_then(|w| w.display())
        .and_then(|d| d.redisplay_output())
        .and_then(|o| o.gnu_accuracy)
        .expect("initial w2 accuracy");

    // 1. set-default header-line-format nil -> (:eval ...) from b1 skips w2.
    eval.eval_str(
        r#"(progn
             (setq f4u-hl1 0 f4u-hl2 0 f4u-ml1 0 f4u-ml2 0)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (set-default 'header-line-format
                            '((:eval (progn
                                       (if (eq (current-buffer) (get-buffer "*f4-b1*"))
                                           (setq f4u-hl1 (1+ f4u-hl1))
                                         (setq f4u-hl2 (1+ f4u-hl2)))
                                       " HL "))))))"#,
    )
    .expect("set-default header-line-format");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl1"), 1, "w1 header-line evaluated");
    assert_eq!(counter(&mut eval, "f4u-hl2"), 0, "w2 header-line skipped");
    assert_eq!(counter(&mut eval, "f4u-ml1"), 1, "w1 mode-line evaluated");
    assert_eq!(counter(&mut eval, "f4u-ml2"), 0, "w2 mode-line skipped");
    assert!(
        engine.borrow().gnu_skipped_window_ids.contains(&w2_disp),
        "w2 must take GnuNoRedisplaySkip"
    );
    let carried_accuracy = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.find_window(w2))
        .and_then(|w| w.display())
        .and_then(|d| d.redisplay_output())
        .and_then(|o| o.gnu_accuracy)
        .expect("w2 accuracy carried forward across skip");
    assert_eq!(carried_accuracy, initial_accuracy);

    // 2. (force-mode-line-update t) wakes w2.
    eval.eval_str(
        "(progn (setq f4u-hl1 0 f4u-hl2 0 f4u-ml1 0 f4u-ml2 0) (force-mode-line-update t))",
    )
    .expect("force-mode-line-update t");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl1"), 1);
    assert_eq!(counter(&mut eval, "f4u-hl2"), 1);
    assert_eq!(counter(&mut eval, "f4u-ml1"), 1);
    assert_eq!(counter(&mut eval, "f4u-ml2"), 1);
    assert!(!engine.borrow().gnu_skipped_window_ids.contains(&w2_disp));

    // 3. Buffer edit in b2 wakes w2 after a prior skip.
    eval.eval_str(
        r#"(progn
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (set-default 'header-line-format nil))
             (force-mode-line-update t))"#,
    )
    .expect("reset");
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    eval.eval_str(
        r#"(progn
             (setq f4u-hl1 0 f4u-hl2 0 f4u-ml1 0 f4u-ml2 0)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (set-default 'header-line-format
                            '((:eval (progn
                                       (if (eq (current-buffer) (get-buffer "*f4-b1*"))
                                           (setq f4u-hl1 (1+ f4u-hl1))
                                         (setq f4u-hl2 (1+ f4u-hl2)))
                                       " HL2 "))))))"#,
    )
    .expect("set-default again");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl2"), 0);
    eval.eval_str(
        r#"(progn
             (setq f4u-hl1 0 f4u-hl2 0 f4u-ml1 0 f4u-ml2 0)
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (goto-char (point-min))
               (insert "Z")))"#,
    )
    .expect("edit b2");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl2"), 1, "edit in b2 wakes w2");
    assert_eq!(counter(&mut eval, "f4u-ml2"), 1, "edit in b2 wakes w2 ml");

    // 4. Mid-pass sibling :eval calling (force-mode-line-update t) wakes w2 in
    // the same pass via Phase B re-verification.
    eval.eval_str(
        r#"(progn
             (set-default 'header-line-format nil)
             (force-mode-line-update t))"#,
    )
    .expect("reset before sibling wake");
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    eval.eval_str(
        r#"(progn
             (setq f4u-hl1 0 f4u-hl2 0 f4u-ml1 0 f4u-ml2 0 f4u-wake-once t)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (set-default 'header-line-format
                            '((:eval (progn
                                       (if (eq (current-buffer) (get-buffer "*f4-b1*"))
                                           (progn
                                             (setq f4u-hl1 (1+ f4u-hl1))
                                             (if f4u-wake-once
                                                 (progn
                                                   (setq f4u-wake-once nil)
                                                   (force-mode-line-update t))))
                                         (setq f4u-hl2 (1+ f4u-hl2)))
                                       " HLW "))))))"#,
    )
    .expect("setup sibling wake");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl1"), 1);
    assert_eq!(counter(&mut eval, "f4u-hl2"), 1, "sibling wake reaches w2");
    assert_eq!(counter(&mut eval, "f4u-ml1"), 1);
    assert_eq!(
        counter(&mut eval, "f4u-ml2"),
        1,
        "sibling wake reaches w2 ml"
    );
}

#[test]
fn gnu_no_redisplay_skip_and_wake_gnu_hooks_policy() {
    assert_f4_skip_and_wake_contract();
}

fn assert_set_window_cursor_type_wakes_and_repaints() {
    let (mut eval, frame_id, _w1, w2, _b1, _b2) = split_two_window_eval();
    let w2_disp = DisplayWindowId::new(w2.0 as i64);
    let engine = Rc::new(RefCell::new(
        crate::font::metrics::test_catalog::layout_engine(),
    ));

    // Initial full paint settles both windows.
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    let initial_cursor_kind = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.find_window(w2))
        .and_then(|w| w.display())
        .map(|d| d.phys_cursor_type);
    assert_eq!(
        initial_cursor_kind,
        Some(neovm_core::window::WindowCursorKind::HollowBox),
        "baseline non-selected w2 cursor is hollow box"
    );

    // 1. Set global header-line-format from b1 so w2 skips with pending chrome.
    eval.eval_str(
        r#"(progn
             (setq f4u-hl1 0 f4u-hl2 0 f4u-ml1 0 f4u-ml2 0)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (set-default 'header-line-format
                            '((:eval (progn
                                       (if (eq (current-buffer) (get-buffer "*f4-b1*"))
                                           (setq f4u-hl1 (1+ f4u-hl1))
                                         (setq f4u-hl2 (1+ f4u-hl2)))
                                       " HL "))))))"#,
    )
    .expect("set-default header-line-format");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl2"), 0);
    assert!(engine.borrow().gnu_skipped_window_ids.contains(&w2_disp));

    // 2. (set-window-cursor-type w2 'bar) marks w2 via `gnu_mark_window_redisplay`
    // only (GNU window.c:8658). Under BOTH policies, w2 must wake, repaint its
    // cursor as Bar, and evaluate its mode-line and pending header-line.
    eval.eval_str("(setq f4u-hl1 0 f4u-hl2 0 f4u-ml1 0 f4u-ml2 0)")
        .expect("reset counters");
    neovm_display::emacs_core::window_cmds::builtin_set_window_cursor_type(
        &mut eval,
        &[Value::make_window(w2.0), Value::symbol("bar")],
    )
    .expect("set-window-cursor-type bar");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(
        counter(&mut eval, "f4u-hl2"),
        1,
        "set-window-cursor-type wakes w2 header-line"
    );
    assert_eq!(
        counter(&mut eval, "f4u-ml2"),
        1,
        "set-window-cursor-type wakes w2 mode-line"
    );
    assert!(!engine.borrow().gnu_skipped_window_ids.contains(&w2_disp));
    let bar_cursor_kind = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.find_window(w2))
        .and_then(|w| w.display())
        .map(|d| d.phys_cursor_type);
    assert_eq!(
        bar_cursor_kind,
        Some(neovm_core::window::WindowCursorKind::Bar),
        "w2 physical cursor repainted to Bar"
    );

    // 3. Even a SAME-VALUE (set-window-cursor-type w2 'bar) after a new skip
    // must wake w2 (GNU window.c:8658 marks unconditionally).
    eval.eval_str(
        r#"(progn
             (setq f4u-hl1 0 f4u-hl2 0 f4u-ml1 0 f4u-ml2 0)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (set-default 'header-line-format nil)))"#,
    )
    .expect("set-default nil");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert!(engine.borrow().gnu_skipped_window_ids.contains(&w2_disp));
    eval.eval_str("(setq f4u-hl1 0 f4u-hl2 0 f4u-ml1 0 f4u-ml2 0)")
        .expect("reset counters");
    neovm_display::emacs_core::window_cmds::builtin_set_window_cursor_type(
        &mut eval,
        &[Value::make_window(w2.0), Value::symbol("bar")],
    )
    .expect("same-value set-window-cursor-type bar");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(
        counter(&mut eval, "f4u-ml2"),
        1,
        "same-value set-window-cursor-type still wakes w2"
    );
    assert!(!engine.borrow().gnu_skipped_window_ids.contains(&w2_disp));
}

#[test]
fn set_window_cursor_type_wakes_and_repaints_gnu_hooks_policy() {
    assert_set_window_cursor_type_wakes_and_repaints();
}

fn run_counted_redisplay_pass(
    eval: &mut Context,
    engine: &Rc<RefCell<LayoutEngine>>,
    frame_id: neovm_core::window::FrameId,
    force: bool,
) -> usize {
    let paints = Rc::new(std::cell::Cell::new(0usize));
    let paints_cb = Rc::clone(&paints);
    let eng = Rc::clone(engine);
    eval.redisplay_fn = Some(neovm_core::emacs_core::eval::redisplay_painting(
        move |eval| {
            paints_cb.set(paints_cb.get() + 1);
            let mut engine = eng.borrow_mut();
            engine.layout_frame_rust(eval, frame_id);
            activate_last_engine_presentation(eval, &engine, frame_id);
        },
    ));
    eval.redisplay_with_force(force).expect("redisplay");
    eval.redisplay_fn = None;
    paints.get()
}

/// Regression (#20099 item 2):
/// (a) A redisplay mark on an invisible frame (e.g. hidden posframe/corfu
///     child frame) must not defeat the idle fast-exit on visible frames.
/// (b) A redisplay mark on a <=1-row non-retained window must be acknowledged
///     when laid out so subsequent idle redisplays take the fast-exit again.
#[test]
fn invisible_frame_and_one_row_window_marks_restore_idle_fast_exit() {
    let (mut eval, frame_id, _w1, w2, b1, b2) = split_two_window_eval();
    let engine = Rc::new(RefCell::new(
        crate::font::metrics::test_catalog::layout_engine(),
    ));

    // Settle initial paint and verify idle fast-exit works.
    assert_eq!(
        run_counted_redisplay_pass(&mut eval, &engine, frame_id, true),
        1
    );
    assert_eq!(
        run_counted_redisplay_pass(&mut eval, &engine, frame_id, false),
        0,
        "settled frame takes idle fast-exit"
    );

    // (a) Create an invisible frame (and settle its initial GNU
    // window-change hook pass once) and then mark its root window (same path
    // as `(set-window-start (frame-root-window hidden) 1)`).
    let hidden_fid = eval
        .frame_manager_mut()
        .create_frame("hidden-posframe", 200, 100, b1);
    let hidden_root = {
        let frame = eval
            .frame_manager_mut()
            .get_mut(hidden_fid)
            .expect("hidden frame");
        frame.visibility = neovm_core::window::FrameVisibility::Invisible;
        frame.selected_window
    };
    run_counted_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(
        run_counted_redisplay_pass(&mut eval, &engine, frame_id, false),
        0,
        "settled frame with invisible child frame takes idle fast-exit"
    );
    eval.gnu_mark_window_redisplay(hidden_root);
    assert_eq!(
        run_counted_redisplay_pass(&mut eval, &engine, frame_id, false),
        0,
        "invisible-frame window mark must not disable idle fast-exit"
    );

    // (b) Confirm both a 1-row zero-chrome editing window (now retained so
    // `GnuNoRedisplaySkip` works on it) and a genuinely non-retained window
    // (the minibuffer window with `mini_window_still` disabled) acknowledge
    // pending redisplay marks on layout so the next idle redisplay takes the
    // fast-exit again.
    eval.eval_str(
        r#"(save-current-buffer
             (set-buffer "*f4-b2*")
             (erase-buffer)
             (setq mode-line-format nil))"#,
    )
    .expect("make b2 single-row zero-chrome");
    let _ = b2;
    struct RestoreMiniStill;
    impl Drop for RestoreMiniStill {
        fn drop(&mut self) {
            crate::incremental_layout::set_mini_window_still_for_test(None);
        }
    }
    crate::incremental_layout::set_mini_window_still_for_test(Some(false));
    let _restore_mini_still = RestoreMiniStill;
    assert_eq!(
        run_counted_redisplay_pass(&mut eval, &engine, frame_id, true),
        1
    );
    let w2_disp = DisplayWindowId::new(w2.0 as i64);
    assert!(
        engine
            .borrow()
            .retained_window_matrices
            .contains_key(&w2_disp),
        "single-row zero-chrome editing window is retained for GnuNoRedisplaySkip"
    );
    eval.gnu_mark_window_redisplay(w2);
    assert_eq!(
        run_counted_redisplay_pass(&mut eval, &engine, frame_id, false),
        1,
        "marked single-row editing window triggers one redisplay"
    );
    assert_eq!(
        run_counted_redisplay_pass(&mut eval, &engine, frame_id, false),
        0,
        "single-row editing window mark was acknowledged so idle fast-exit returns"
    );

    let mini_wid = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.minibuffer_window)
        .expect("minibuffer window");
    let mini_disp = DisplayWindowId::new(mini_wid.0 as i64);
    assert!(
        !engine
            .borrow()
            .retained_window_matrices
            .contains_key(&mini_disp),
        "confirm minibuffer window exercised the non-retained path"
    );
    eval.gnu_mark_window_redisplay(mini_wid);
    assert_eq!(
        run_counted_redisplay_pass(&mut eval, &engine, frame_id, false),
        1,
        "marked non-retained window triggers one redisplay"
    );
    assert_eq!(
        run_counted_redisplay_pass(&mut eval, &engine, frame_id, false),
        0,
        "non-retained window mark was acknowledged on layout so idle fast-exit returns"
    );
}

#[test]
fn identical_overlay_rebuild_reuses_body_while_matching_gnu_mode_line_scope() {
    let (mut eval, frame_id, w1, w2, _b1, _b2) = split_two_window_eval();
    let w1_disp = DisplayWindowId::new(w1.0 as i64);
    let w2_disp = DisplayWindowId::new(w2.0 as i64);
    let engine = Rc::new(RefCell::new(
        crate::font::metrics::test_catalog::layout_engine(),
    ));

    // Seed identical overlays on b1 (selected w1) and b2 (non-selected w2).
    eval.eval_str(
        r#"(progn
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (let ((ov (make-overlay 1 6))) (overlay-put ov 'face 'bold)))
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (let ((ov (make-overlay 1 5))) (overlay-put ov 'face 'bold))))"#,
    )
    .expect("seed overlays");
    run_redisplay_pass(&mut eval, &engine, frame_id, true);

    // 1. Identical overlay rebuild in selected-only b1: reuses BOTH body and
    //    mode-line (`:ml (0 0)`, GNU xdisp.c:892 leaves windows_or_buffers_changed = 0).
    eval.eval_str(
        r#"(progn
             (setq f4u-ml1 0 f4u-ml2 0)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (delete-overlay (car (overlays-in 1 6)))
               (let ((ov (make-overlay 1 6))) (overlay-put ov 'face 'bold))))"#,
    )
    .expect("rebuild b1 overlay identically");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-ml1"), 0);
    assert_eq!(counter(&mut eval, "f4u-ml2"), 0);
    assert!(
        engine.borrow().verbatim_body_replays.contains_key(&w1_disp),
        "identical overlay rebuild in plain buffer keeps cursor-only body reuse"
    );

    // 2. Identical overlay rebuild in non-selected b2: bset_redisplay(b2)
    //    raises windows = Some (promoted to update_mode_lines = Some at
    //    xdisp.c:17565-17570), so w2 refreshes its mode-line while STILL
    //    reusing its identical-overlay body via cursor_only, and w1 stays 0.
    eval.eval_str(
        r#"(progn
             (setq f4u-ml1 0 f4u-ml2 0)
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (delete-overlay (car (overlays-in 1 5)))
               (let ((ov (make-overlay 1 5))) (overlay-put ov 'face 'bold))))"#,
    )
    .expect("rebuild b2 overlay identically");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-ml1"), 0, "untouched w1 ml stays 0");
    assert_eq!(
        counter(&mut eval, "f4u-ml2"),
        1,
        "non-selected b2 identical overlay rebuild updates w2 mode-line like GNU"
    );
    assert!(
        engine.borrow().verbatim_body_replays.contains_key(&w2_disp),
        "w2 still reuses its identical-overlay body rows via cursor_only"
    );

    // 3. Same-row point move in selected w1 while non-selected b2 changes:
    //    `windows = Some` makes `gnu_window_needs_mode_line_update` true for
    //    every non-skipped window, including w1 whose point moved (GNU
    //    xdisp.c:20479-20496), while w1 still reuses its body via cursor_only.
    eval.eval_str(
        r#"(progn
             (setq f4u-ml1 0 f4u-ml2 0)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (forward-char 1))
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (delete-overlay (car (overlays-in 1 5)))
               (let ((ov (make-overlay 1 5))) (overlay-put ov 'face 'bold))))"#,
    )
    .expect("same-row move in b1 + b2 overlay rebuild");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(
        counter(&mut eval, "f4u-ml1"),
        1,
        "moved-point w1 must refresh mode-line when another window raised windows=Some"
    );
    assert_eq!(counter(&mut eval, "f4u-ml2"), 1);
    assert!(
        engine.borrow().verbatim_body_replays.contains_key(&w1_disp),
        "w1 still reuses its body via cursor_only on same-row point move"
    );

    // 4. Untouched w1 with display (when ...) + display-line-numbers +
    //    show-trailing-whitespace while w2 is selected and rebuilds an overlay
    //    identically (frame_other_windows_changed == false): w1 must take
    //    GnuNoRedisplaySkip and evaluate zero (when ...) forms.
    eval.eval_str(
        r#"(progn
             (defvar f4u-wh1 0)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (make-local-variable 'display-line-numbers)
               (setq display-line-numbers t)
               (make-local-variable 'show-trailing-whitespace)
               (setq show-trailing-whitespace t)
               (put-text-property 1 4 'display
                                  '(when (progn (setq f4u-wh1 (1+ f4u-wh1)) nil) . "X")))
             (select-window (next-window)))"#,
    )
    .expect("setup w1 display-when + line-numbers + select w2");
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    eval.eval_str(
        r#"(progn
             (setq f4u-ml1 0 f4u-ml2 0 f4u-wh1 0)
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (delete-overlay (car (overlays-in 1 5)))
               (let ((ov (make-overlay 1 5))) (overlay-put ov 'face 'bold))))"#,
    )
    .expect("rebuild b2 overlay while w2 selected");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(
        counter(&mut eval, "f4u-wh1"),
        0,
        "untouched w1 with display-when + line-numbers must skip (when ...) evaluation"
    );
    assert_eq!(counter(&mut eval, "f4u-ml1"), 0);
    assert_eq!(counter(&mut eval, "f4u-ml2"), 0);
    assert!(
        engine.borrow().gnu_skipped_window_ids.contains(&w1_disp),
        "untouched w1 with display-when sites must take GnuNoRedisplaySkip"
    );
}

/// Regression (LOCAL-ISSUES.md:1463): windows with all chrome formats `nil`
/// (including multi-line, 1-line, empty, and 1-row-tall windows) must
/// acknowledge `chrome_dirty` on layout (GNU `mark_window_display_accurate_1`,
/// `src/xdisp.c:18371`) and retain their matrix so `GnuNoRedisplaySkip` skips
/// them when another buffer changes default `header-line-format` /
/// `mode-line-format` / `tab-line-format`.
#[test]
fn zero_chrome_and_single_row_windows_take_gnu_no_redisplay_skip() {
    let (mut eval, frame_id, _w1, w2, _b1, _b2) = split_two_window_eval();
    let w2_disp = DisplayWindowId::new(w2.0 as i64);
    let engine = Rc::new(RefCell::new(
        crate::font::metrics::test_catalog::layout_engine(),
    ));

    // Also attach `set-buffer-redisplay` to `mode-line-format` as `lisp/frame.el` does.
    eval.eval_str(
        r#"(progn
             (add-variable-watcher 'mode-line-format (symbol-function 'set-buffer-redisplay))
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (kill-local-variable 'mode-line-format)
               (kill-local-variable 'header-line-format)
               (kill-local-variable 'tab-line-format))
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (kill-local-variable 'mode-line-format)
               (kill-local-variable 'header-line-format)
               (kill-local-variable 'tab-line-format))
             (set-default 'mode-line-format nil)
             (set-default 'header-line-format nil)
             (set-default 'tab-line-format nil))"#,
    )
    .expect("clear all chrome formats");

    // 1. Multi-line zero-chrome w2 acknowledges chrome_dirty and skips on set-default HL.
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    assert!(
        !eval.chrome_dirty().is_dirty(w2),
        "laid-out zero-chrome w2 must clear chrome_dirty (GNU mark_window_display_accurate_1)"
    );
    eval.eval_str(
        r#"(progn
             (setq f4u-hl1 0 f4u-hl2 0)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (set-default 'header-line-format
                            '((:eval (progn
                                       (if (eq (current-buffer) (get-buffer "*f4-b1*"))
                                           (setq f4u-hl1 (1+ f4u-hl1))
                                         (setq f4u-hl2 (1+ f4u-hl2)))
                                       " HL "))))))"#,
    )
    .expect("set-default header-line-format from b1");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl1"), 1);
    assert_eq!(
        counter(&mut eval, "f4u-hl2"),
        0,
        "zero-chrome multi-line w2 must skip default header-line-format from b1"
    );
    assert!(
        engine.borrow().gnu_skipped_window_ids.contains(&w2_disp),
        "zero-chrome multi-line w2 must take GnuNoRedisplaySkip"
    );

    // 2. (force-mode-line-update t) wakes zero-chrome w2.
    eval.eval_str("(progn (setq f4u-hl1 0 f4u-hl2 0) (force-mode-line-update t))")
        .expect("force-mode-line-update t");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl1"), 1);
    assert_eq!(counter(&mut eval, "f4u-hl2"), 1);

    // 3. Empty buffer and 1-line no-newline buffer with zero chrome are retained and skipped.
    for (label, text, var) in [
        ("empty-hl", "", "header-line-format"),
        ("empty-ml", "", "mode-line-format"),
        ("one-line-hl", "only-line", "header-line-format"),
        ("one-line-ml", "only-line", "mode-line-format"),
    ] {
        eval.eval_str(&format!(
            r#"(progn
                 (set-default 'header-line-format nil)
                 (set-default 'mode-line-format nil)
                 (set-default 'tab-line-format nil)
                 (save-current-buffer
                   (set-buffer "*f4-b2*")
                   (erase-buffer)
                   (insert {text:?})
                   (goto-char (point-min)))
                 (force-mode-line-update t))"#
        ))
        .expect("reset single-row zero-chrome case");
        run_redisplay_pass(&mut eval, &engine, frame_id, true);
        assert!(
            engine
                .borrow()
                .retained_window_matrices
                .contains_key(&w2_disp),
            "{label}: 1-row zero-chrome editing window must be retained"
        );
        assert!(
            !eval.chrome_dirty().is_dirty(w2),
            "{label}: zero-chrome w2 must clear chrome_dirty"
        );
        eval.eval_str(&format!(
            r#"(progn
                 (setq f4u-hl1 0 f4u-hl2 0)
                 (save-current-buffer
                   (set-buffer "*f4-b1*")
                   (set-default '{var}
                                '((:eval (progn
                                           (if (eq (current-buffer) (get-buffer "*f4-b1*"))
                                               (setq f4u-hl1 (1+ f4u-hl1))
                                             (setq f4u-hl2 (1+ f4u-hl2)))
                                           " C "))))))"#
        ))
        .expect("set-default chrome from b1");
        run_redisplay_pass(&mut eval, &engine, frame_id, false);
        assert_eq!(counter(&mut eval, "f4u-hl1"), 1, "{label}: w1 evaluated");
        assert_eq!(
            counter(&mut eval, "f4u-hl2"),
            0,
            "{label}: w2 must be skipped"
        );
        assert!(
            engine.borrow().gnu_skipped_window_ids.contains(&w2_disp),
            "{label}: w2 must take GnuNoRedisplaySkip"
        );
    }

    // 4. Sibling `:eval` calling `(force-mode-line-update t)` mid-pass wakes zero-chrome w2.
    eval.eval_str(
        r#"(progn
             (set-default 'header-line-format nil)
             (set-default 'mode-line-format nil)
             (force-mode-line-update t))"#,
    )
    .expect("reset before sibling wake");
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    eval.eval_str(
        r#"(progn
             (setq f4u-hl1 0 f4u-hl2 0 f4u-wake-once t)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (set-default 'header-line-format
                            '((:eval (progn
                                       (if (eq (current-buffer) (get-buffer "*f4-b1*"))
                                           (progn
                                             (setq f4u-hl1 (1+ f4u-hl1))
                                             (if f4u-wake-once
                                                 (progn
                                                   (setq f4u-wake-once nil)
                                                   (force-mode-line-update t))))
                                         (setq f4u-hl2 (1+ f4u-hl2)))
                                       " HLW "))))))"#,
    )
    .expect("arm sibling wake on zero-chrome w2");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl1"), 1);
    assert_eq!(
        counter(&mut eval, "f4u-hl2"),
        1,
        "mid-pass sibling force-mode-line-update must wake zero-chrome w2"
    );

    // 5. Zero-chrome w1 FIRST in window order swallows a later sibling w2's
    //    mid-pass `(force-mode-line-update t)` at commit (matching GNU
    //    `mark_window_display_accurate`, `src/xdisp.c:18013-18024, 18371`),
    //    leaving w1 clean on the next idle redisplay.
    eval.eval_str(
        r#"(progn
             (defvar f4u-fire-once nil)
             (set-default 'mode-line-format nil)
             (set-default 'header-line-format nil)
             (set-default 'tab-line-format nil)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (make-local-variable 'mode-line-format)
               (setq mode-line-format nil)
               (make-local-variable 'header-line-format)
               (setq header-line-format nil)
               (make-local-variable 'tab-line-format)
               (setq tab-line-format nil))
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (make-local-variable 'mode-line-format)
               (setq mode-line-format nil)
               (make-local-variable 'tab-line-format)
               (setq tab-line-format nil)
               (make-local-variable 'header-line-format)
               (setq header-line-format
                     '((:eval (progn
                                (setq f4u-hl2 (1+ f4u-hl2))
                                (if f4u-fire-once
                                    (progn
                                      (setq f4u-fire-once nil)
                                      (force-mode-line-update t)))
                                " W2-HL ")))))
             (force-mode-line-update t))"#,
    )
    .expect("setup zero-chrome w1 first + w2 force-update sibling");
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    eval.eval_str(
        r#"(progn
             (setq f4u-hl2 0 f4u-fire-once t)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (goto-char (point-max))
               (insert "x"))
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (goto-char (point-max))
               (insert "y")))"#,
    )
    .expect("dirty both buffers so w1 renders clean first then w2 forces update");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert_eq!(counter(&mut eval, "f4u-hl2"), 1);
    assert!(
        !eval.chrome_dirty().is_dirty(_w1),
        "zero-chrome w1 displayed before sibling force-mode-line-update must be acked at commit like GNU"
    );
    assert!(
        !eval.chrome_dirty().is_dirty(w2),
        "w2 must be acked at commit"
    );
}

/// `#982 r4` follow-up 1: GNU `needs_no_redisplay` skip requires an accepted
/// `SizedChromeMetrics` entry equal to the retained snapshot chrome
/// (`incremental_layout.rs:1560-1572`, `engine.rs:4545`). Prove the skip still
/// fires across consecutive idle frames and rejects a mismatched chrome entry.
#[test]
fn idle_frame_takes_gnu_no_redisplay_skip_with_accepted_chrome() {
    let (mut eval, frame_id, w1, w2, _b1, _b2) = split_two_window_eval();
    let w1_disp = DisplayWindowId::new(w1.0 as i64);
    let w2_disp = DisplayWindowId::new(w2.0 as i64);
    let engine = Rc::new(RefCell::new(
        crate::font::metrics::test_catalog::layout_engine(),
    ));

    // Attach a `display (when ...)` property to both buffers so
    // `window_has_display_when_sites` is true, forcing `cursor_only_is_lisp_free`
    // to false so an idle frame MUST route through `GnuNoRedisplaySkip` (and its
    // accepted-chrome gate at `engine.rs:4545` / `incremental_layout.rs:1560-1572`).
    eval.eval_str(
        r#"(progn
             (defvar f4u-wh1 0)
             (defvar f4u-wh2 0)
             (save-current-buffer
               (set-buffer "*f4-b1*")
               (put-text-property 1 4 'display
                                  '(when (progn (setq f4u-wh1 (1+ f4u-wh1)) nil) . "X")))
             (save-current-buffer
               (set-buffer "*f4-b2*")
               (put-text-property 1 4 'display
                                  '(when (progn (setq f4u-wh2 (1+ f4u-wh2)) nil) . "X"))))"#,
    )
    .expect("attach display-when sites");

    // Initial full paint populates retained matrices and accepted chrome for
    // both windows.
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    let ml1_after_initial = counter(&mut eval, "f4u-ml1");
    let ml2_after_initial = counter(&mut eval, "f4u-ml2");
    let wh1_after_initial = counter(&mut eval, "f4u-wh1");
    let wh2_after_initial = counter(&mut eval, "f4u-wh2");
    assert!(
        ml1_after_initial >= 1,
        "initial paint evaluated w1 mode-line"
    );
    assert!(
        ml2_after_initial >= 1,
        "initial paint evaluated w2 mode-line"
    );
    assert!(
        wh1_after_initial >= 1,
        "initial paint evaluated w1 display-when"
    );
    assert!(
        wh2_after_initial >= 1,
        "initial paint evaluated w2 display-when"
    );
    {
        let eng = engine.borrow();
        let w1_chrome = eng
            .retained_window_chrome_metrics
            .get(&w1_disp)
            .expect("initial paint must publish accepted chrome for w1");
        let w2_chrome = eng
            .retained_window_chrome_metrics
            .get(&w2_disp)
            .expect("initial paint must publish accepted chrome for w2");
        let w1_prev = eng
            .retained_window_matrices
            .get(&w1_disp)
            .expect("retained matrix for w1");
        let w2_prev = eng
            .retained_window_matrices
            .get(&w2_disp)
            .expect("retained matrix for w2");
        assert_eq!(
            w1_chrome.metrics(),
            crate::window_layout::WindowChromeMetrics::from_snapshot(&w1_prev.display_snapshot),
            "accepted chrome for w1 must match snapshot chrome"
        );
        assert_eq!(
            w2_chrome.metrics(),
            crate::window_layout::WindowChromeMetrics::from_snapshot(&w2_prev.display_snapshot),
            "accepted chrome for w2 must match snapshot chrome"
        );
        let mut mismatched = w1_chrome.metrics();
        mismatched.header_line_height += 16.0;
        assert!(
            w1_prev
                .gnu_no_redisplay_skip(crate::window_layout::SizedChromeMetrics::for_test(
                    mismatched
                ))
                .is_none(),
            "gnu_no_redisplay_skip must reject accepted chrome disagreeing with snapshot chrome"
        );
    }

    // Two consecutive non-forced redisplay passes driven by a cursor move in
    // selected `w1` while `w2` stays completely idle: GNU `just_this_one_p`
    // (`src/xdisp.c:17578-17580`) visits `w1`, while idle `w2` must take
    // `GnuNoRedisplaySkip` (through the accepted `SizedChromeMetrics` gate at
    // `incremental_layout.rs:1560-1572` and `engine.rs:4545`) without
    // re-evaluating its `(:eval ...)` mode-line or `display (when ...)` Lisp,
    // and retain its accepted chrome across each skip.
    for (pass, move_expr) in [(1, "(forward-char 1)"), (2, "(backward-char 1)")] {
        eval.eval_str(move_expr)
            .expect("move cursor in selected w1");
        run_redisplay_pass(&mut eval, &engine, frame_id, false);
        assert_eq!(
            counter(&mut eval, "f4u-ml2"),
            ml2_after_initial,
            "idle pass {pass} must not re-evaluate w2 mode-line"
        );
        assert_eq!(
            counter(&mut eval, "f4u-wh2"),
            wh2_after_initial,
            "idle pass {pass} must not re-evaluate w2 display-when"
        );
        let eng = engine.borrow();
        assert!(
            eng.gnu_skipped_window_ids.contains(&w2_disp),
            "idle pass {pass}: untouched w2 must take GnuNoRedisplaySkip"
        );
        assert!(
            eng.retained_window_chrome_metrics.get(&w2_disp).is_some(),
            "idle pass {pass}: accepted chrome for w2 must persist across GnuNoRedisplaySkip"
        );
    }
}

/// The background a window's blank cells have on the terminal: the color of
/// the last fill that covers its text area.
fn blank_cell_terminal_background(
    engine: &LayoutEngine,
    window: DisplayWindowId,
) -> Option<neomacs_display_protocol::TerminalColor> {
    let state = engine
        .last_frame_display_state
        .as_ref()
        .expect("frame display state");
    let fill = state
        .face_fills
        .iter()
        .rev()
        .find(|fill| fill.window_id == window)
        .expect("a remapped default face fills its window");
    state
        .faces
        .get(&fill.face_id)
        .expect("the face of a fill is published")
        .terminal_background
}

/// Issue 1770: a window that redisplay keeps as it is must paint its blank
/// cells as the redisplay before did. GNU `lookup_basic_face` (src/xfaces.c)
/// returns a realized face, so its color exists on the terminal either way.
#[test]
fn a_reused_window_keeps_the_terminal_background_of_its_remapped_default() {
    let (mut eval, frame_id, _w1, w2, _b1, _b2) = split_two_window_eval();
    let w2_disp = DisplayWindowId::new(w2.0 as i64);
    use neovm_core::emacs_core::terminal::pure;
    pure::configure_terminal_runtime(pure::TerminalRuntimeConfig::interactive(
        Some("xterm-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    install_window_fill_test_tty_palette(&mut eval);
    eval.eval_str(
        r##"(save-current-buffer
             (set-buffer "*f4-b2*")
             (make-local-variable 'face-remapping-alist)
             (setq face-remapping-alist
                   '((default (:background "#000000") default))))"##,
    )
    .expect("remap the default face of the second buffer");
    let engine = Rc::new(RefCell::new(
        crate::font::metrics::test_catalog::layout_engine(),
    ));
    run_redisplay_pass(&mut eval, &engine, frame_id, true);
    let laid_out = blank_cell_terminal_background(&engine.borrow(), w2_disp);
    assert!(
        laid_out.is_some(),
        "the remapped background is a terminal color"
    );

    eval.eval_str(
        r#"(save-current-buffer
             (set-buffer "*f4-b1*")
             (set-default 'header-line-format " HL "))"#,
    )
    .expect("change the other window only");
    run_redisplay_pass(&mut eval, &engine, frame_id, false);
    assert!(
        engine.borrow().gnu_skipped_window_ids.contains(&w2_disp),
        "the second window must be reused"
    );
    assert_eq!(
        blank_cell_terminal_background(&engine.borrow(), w2_disp),
        laid_out
    );
}
