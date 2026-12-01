//! Eval-level regression tests for GNU `redisplay_internal` retry rules
//! (`src/xdisp.c:17352-18177`).
//!
//! Covers both `RedisplayHookPolicyGuard::gnu()` (`RedisplayTransaction::run`)
//! and `RedisplayHookPolicyGuard::legacy()` (`redisplay_with_force_legacy`):
//!
//! - Mid-pass `set_frame_garbaged` (`xdisp.c:17971-17973`) retries from top,
//!   preserves `windows_or_buffers_changed` across the retry, stops after
//!   GNU's `MAX_GARBAGED_FRAME_RETRIES = 2` (3 total passes), and exposes
//!   `garbaged_retry_budget_remaining()` so at the cap every remaining frame
//!   is presented and has `garbaged` cleared (`xdisp.c:18003`).
//! - `selected_window` changing after `prepare_menu_bars`
//!   (`pre-redisplay-function`) triggers an end-of-pass retry
//!   (`xdisp.c:17498-17499, 18174-18177`), whereas changing `selected_window`
//!   inside `pre-redisplay-function` itself does not; continuous flipping is
//!   bounded at `MAX_END_OF_PASS_RETRIES` (16).
//! - Visible-frame count follows GNU `frame_redisplay_p` (`frame.c:452-491`):
//!   revealing a hidden GUI frame raises cause 52 (`t`) and retries, while
//!   revealing a non-top TTY frame on the same terminal or an initial frame
//!   does not.
//! - Mid-pass `redraw-frame` retries on the single-window fast path
//!   (`xdisp.c:18054-18067`, cause 50) and does not retry when all windows
//!   were already considered.
//! - Mid-pass pending resize retries ONLY when a frame's bounds actually
//!   change, never on `ResizeRequestCompleted` or a same-size no-op `Resize`.

use crate::emacs_core::eval::*;
use crate::window::{DisplayFrameExt, DisplayFrameManagerExt, FrameId, FrameVisibility};
use neovm_value::value::Value;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

fn retry_fixture() -> Context {
    let mut eval = crate::test_utils::new_context();
    let buf_id = eval
        .buffer_manager()
        .current_buffer_id()
        .expect("current buffer");
    eval.frame_manager_mut()
        .create_frame("retry-fixture", 80 * 8, 24 * 16, buf_id);
    eval.eval_str(
        "(progn
           (defvar retry-pre-args nil)
           (setq retry-pre-args nil)
           (setq pre-redisplay-function
                 (lambda (w) (setq retry-pre-args (cons w retry-pre-args)))))",
    )
    .expect("setup pre-redisplay-function");
    eval
}

fn split_selected_window(eval: &mut Context) -> Value {
    eval.eval_str(
        "(let* ((old (selected-window))
                (size (/ (window-pixel-height old) 2)))
           (set-window-new-pixel old (- (window-pixel-height old) size))
           (split-window-internal old size nil nil))",
    )
    .expect("split-window-internal")
}

fn pre_args(eval: &mut Context) -> String {
    let v = eval.eval_str("(reverse retry-pre-args)").expect("args");
    crate::emacs_core::print::print_value(&v)
}

fn pre_count(eval: &mut Context) -> usize {
    eval.eval_str("(length retry-pre-args)")
        .expect("count")
        .as_fixnum()
        .expect("fixnum") as usize
}

fn reset_pre_args(eval: &mut Context) {
    eval.eval_str("(setq retry-pre-args nil)").expect("reset");
}

fn accept_selected_frame(eval: &mut Context) {
    if let Some(buffer) = eval.buffer_manager().current_buffer() {
        buffer.reset_unchanged_region();
    }
    if let Some((frame_id, windows)) = eval.frame_manager().selected_frame().map(|f| {
        let mut ws = f.window_list();
        if let Some(m) = f.minibuffer_window {
            ws.push(m);
        }
        (f.id, ws)
    }) {
        for &w in &windows {
            eval.note_chrome_generated(w);
        }
        eval.note_gnu_frame_display_accepted(frame_id, windows);
    }
}

#[test]
fn mid_pass_selected_window_change_retries_in_both_policies() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        let w2 = split_selected_window(&mut eval);
        let w2_id = neovm_edit::emacs_core::display_metrics::WindowId(
            w2.as_window_id().expect("window id"),
        );
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
            accept_selected_frame(eval)
        }));
        eval.eval_str("(redisplay t)").expect("warmup");
        reset_pre_args(&mut eval);

        let switched = Rc::new(Cell::new(false));
        let switched_cb = switched.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            accept_selected_frame(eval);
            if !switched_cb.replace(true)
                && let Some(frame) = eval.frame_manager_mut().selected_frame_mut()
            {
                let _ = frame.select_window(w2_id);
            }
        }));
        eval.eval_str("(progn (insert \"x\") (redisplay t))")
            .expect("redisplay");
        assert_eq!(
            pre_count(&mut eval),
            2,
            "use_gnu={use_gnu}: mid-pass selected_window change must retry once (args={})",
            pre_args(&mut eval)
        );
        assert_eq!(
            eval.eval_str("(selected-window)").expect("selwin"),
            w2,
            "use_gnu={use_gnu}: selected_window stays on w2"
        );

        reset_pre_args(&mut eval);
        eval.eval_str("(redisplay t)").expect("second");
        assert_eq!(
            pre_count(&mut eval),
            1,
            "use_gnu={use_gnu}: clean follow-up redisplay must not retry"
        );
    }
}

#[test]
fn selected_window_change_inside_pre_redisplay_does_not_retry() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        let w2 = split_selected_window(&mut eval);
        eval.set_variable("retry-w2", w2);
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
            accept_selected_frame(eval)
        }));
        eval.eval_str("(redisplay t)").expect("warmup");
        eval.eval_str(
            "(progn
               (defvar retry-pre-did nil)
               (setq retry-pre-did nil retry-pre-args nil)
               (setq pre-redisplay-function
                     (lambda (w)
                       (setq retry-pre-args (cons w retry-pre-args))
                       (if retry-pre-did
                           nil
                         (setq retry-pre-did t)
                         (select-window retry-w2)))))",
        )
        .expect("setup");
        eval.eval_str("(redisplay t)").expect("redisplay");
        assert_eq!(
            eval.eval_str("(eq (selected-window) retry-w2)")
                .expect("sel"),
            Value::T,
            "use_gnu={use_gnu}: pre-redisplay-function must have switched selected-window"
        );
        assert_eq!(
            pre_count(&mut eval),
            1,
            "use_gnu={use_gnu}: select-window inside pre-redisplay-function must not retry"
        );
    }
}

#[test]
fn mid_pass_window_configuration_change_hook_selwin_retries_in_gnu_policy() {
    let _policy = RedisplayHookPolicyGuard::gnu();
    let mut eval = retry_fixture();
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
        accept_selected_frame(eval)
    }));
    eval.eval_str("(redisplay t)").expect("warmup");
    reset_pre_args(&mut eval);
    let w2 = split_selected_window(&mut eval);
    eval.set_variable("retry-wcch-w2", w2);
    eval.eval_str(
        "(progn
           (defvar retry-wcch-did nil)
           (setq retry-wcch-did nil)
           (setq window-configuration-change-hook
                 (list (lambda ()
                         (if retry-wcch-did
                             nil
                           (setq retry-wcch-did t)
                           (select-window retry-wcch-w2))))))",
    )
    .expect("setup wcch");
    eval.eval_str("(redisplay t)").expect("redisplay");
    assert_eq!(
        pre_count(&mut eval),
        2,
        "selected_window changed in window-configuration-change-hook must retry (args={})",
        pre_args(&mut eval)
    );
    assert_eq!(
        eval.eval_str("(eq (selected-window) retry-wcch-w2)")
            .expect("sel"),
        Value::T
    );
}

#[test]
fn continuous_selected_window_flip_stops_at_end_of_pass_cap() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        let w1 = eval.eval_str("(selected-window)").expect("w1");
        let w2 = split_selected_window(&mut eval);
        let w1_id =
            neovm_edit::emacs_core::display_metrics::WindowId(w1.as_window_id().expect("w1 id"));
        let w2_id =
            neovm_edit::emacs_core::display_metrics::WindowId(w2.as_window_id().expect("w2 id"));
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
            accept_selected_frame(eval)
        }));
        eval.eval_str("(redisplay t)").expect("warmup");
        reset_pre_args(&mut eval);

        // Flip selected_window on every single pass: must stop at 1 + 16 = 17.
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            accept_selected_frame(eval);
            if let Some(frame) = eval.frame_manager_mut().selected_frame_mut() {
                let target = if frame.selected_window == w1_id {
                    w2_id
                } else {
                    w1_id
                };
                let _ = frame.select_window(target);
            }
        }));
        eval.eval_str("(progn (insert \"f\") (redisplay t))")
            .expect("capped end-of-pass retry");
        assert_eq!(
            pre_count(&mut eval),
            17,
            "use_gnu={use_gnu}: continuous selected_window flip must cap at 1 + 16 passes"
        );
    }
}

#[test]
fn mid_pass_new_visible_frame_retries_with_all_windows_scope() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        let first_id = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id;
        eval.frame_manager_mut()
            .get_mut(first_id)
            .expect("first frame")
            .set_window_system(Some(Value::symbol("neo")));
        let buf_id = eval
            .buffer_manager()
            .current_buffer_id()
            .expect("current buffer");
        let hidden_id =
            eval.frame_manager_mut()
                .create_frame("hidden-gui", 80 * 8, 24 * 16, buf_id);
        {
            let hidden = eval
                .frame_manager_mut()
                .get_mut(hidden_id)
                .expect("hidden frame");
            hidden.set_window_system(Some(Value::symbol("neo")));
            hidden.visibility = FrameVisibility::Invisible;
        }

        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
            accept_selected_frame(eval)
        }));
        eval.eval_str("(redisplay t)").expect("warmup");
        reset_pre_args(&mut eval);

        let revealed = Rc::new(Cell::new(false));
        let revealed_cb = revealed.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            accept_selected_frame(eval);
            if !revealed_cb.replace(true)
                && let Some(frame) = eval.frame_manager_mut().get_mut(hidden_id)
            {
                frame.visibility = FrameVisibility::Visible;
            }
        }));
        eval.eval_str("(progn (insert \"v\") (redisplay t))")
            .expect("redisplay");
        assert_eq!(
            pre_count(&mut eval),
            2,
            "use_gnu={use_gnu}: newly visible GUI frame mid-pass must retry (args={})",
            pre_args(&mut eval)
        );
        assert_eq!(
            eval.eval_str("(car retry-pre-args)").expect("second arg"),
            Value::T,
            "use_gnu={use_gnu}: Pass 2 must see all-windows scope `t` (args={})",
            pre_args(&mut eval)
        );
    }
}

#[test]
fn mid_pass_non_top_tty_and_initial_frames_do_not_trigger_visible_count_retry() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        let buf_id = eval
            .buffer_manager()
            .current_buffer_id()
            .expect("current buffer");
        let first_id = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id;
        // Create a second TTY frame on the same terminal; first_id stays top.
        let non_top_tty = eval
            .frame_manager_mut()
            .create_frame("non-top-tty", 80, 24, buf_id);
        eval.frame_manager_mut()
            .get_mut(non_top_tty)
            .expect("non-top tty")
            .visibility = FrameVisibility::Invisible;
        let hidden_initial_frame =
            eval.frame_manager_mut()
                .create_frame("hidden-initial-frame", 80, 24, buf_id);
        {
            let f = eval
                .frame_manager_mut()
                .get_mut(hidden_initial_frame)
                .expect("hidden initial");
            f.initial = true;
            f.visibility = FrameVisibility::Invisible;
        }
        assert!(eval.frame_redisplay_p(first_id));
        assert!(!eval.frame_redisplay_p(non_top_tty));
        assert!(!eval.frame_redisplay_p(hidden_initial_frame));
        assert_eq!(eval.visible_redisplay_frame_count(), 1);
        // A visible initial frame (GNU `make_initial_frame`, `src/frame.c:1443`)
        // is not a TTY frame (`src/dispnew.c:3491-3494`), so GNU `frame_redisplay_p`
        // (`src/frame.c:483`) returns `FRAME_VISIBLE_P (f)` == true (which
        // `redraw-display` relies on).
        eval.frame_manager_mut()
            .get_mut(hidden_initial_frame)
            .expect("initial")
            .visibility = FrameVisibility::Visible;
        assert!(eval.frame_redisplay_p(hidden_initial_frame));
        eval.frame_manager_mut()
            .get_mut(hidden_initial_frame)
            .expect("initial")
            .visibility = FrameVisibility::Invisible;
        assert_eq!(eval.visible_redisplay_frame_count(), 1);

        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
            accept_selected_frame(eval)
        }));
        eval.eval_str("(redisplay t)").expect("warmup");
        reset_pre_args(&mut eval);

        // Reveal the non-top TTY frame mid-pass: because it is not the
        // terminal's top frame, GNU frame_redisplay_p stays false and
        // number_of_visible_frames stays 1 -> no cause-52 retry.
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            accept_selected_frame(eval);
            if let Some(frame) = eval.frame_manager_mut().get_mut(non_top_tty) {
                frame.visibility = FrameVisibility::Visible;
            }
        }));
        eval.eval_str("(progn (insert \"t\") (redisplay t))")
            .expect("redisplay");
        assert_eq!(
            pre_count(&mut eval),
            1,
            "use_gnu={use_gnu}: non-top TTY frame must not trigger visible-count retry (args={})",
            pre_args(&mut eval)
        );
    }
}

#[test]
fn mid_pass_garbaged_frame_retries_and_is_bounded_by_gnu_max() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        let frame_id = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id;

        let garbaged_once = Rc::new(Cell::new(false));
        let garbaged_cb = garbaged_once.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            if !garbaged_cb.replace(true) {
                eval.set_frame_garbaged(frame_id);
                return;
            }
            accept_selected_frame(eval);
        }));
        eval.eval_str("(redisplay t)").expect("first redisplay");
        assert_eq!(
            pre_count(&mut eval),
            2,
            "use_gnu={use_gnu}: mid-pass garbaged frame must retry once (args={})",
            pre_args(&mut eval)
        );
        assert_eq!(
            pre_args(&mut eval),
            "(t t)",
            "use_gnu={use_gnu}: Pass 2 must preserve Pass 1 all-windows scope"
        );

        reset_pre_args(&mut eval);
        eval.eval_str("(redisplay t)").expect("second redisplay");
        assert_eq!(
            pre_count(&mut eval),
            1,
            "use_gnu={use_gnu}: clean second redisplay must run once"
        );

        reset_pre_args(&mut eval);
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            eval.set_frame_garbaged(frame_id);
        }));
        eval.eval_str("(progn (insert \"g\") (redisplay t))")
            .expect("bounded retries");
        assert_eq!(
            pre_count(&mut eval),
            3,
            "use_gnu={use_gnu}: continuous garbaging must stop at 1 + MAX_GARBAGED_FRAME_RETRIES (3)"
        );
    }
}

/// B1 regression: when N > MAX_GARBAGED_FRAME_RETRIES + 1 (4) visible GUI
/// frames each garbage themselves on first display in a single `(redisplay t)`,
/// the first two retries abort before presenting, and at the cap (Pass 3,
/// `garbaged_retry_budget_remaining() == 0`) every remaining frame is presented
/// and has `garbaged` cleared (GNU `xdisp.c:17971-18003`).
#[test]
fn garbaged_cap_presents_all_remaining_frames_and_clears_garbaged() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        let buf_id = eval
            .buffer_manager()
            .current_buffer_id()
            .expect("current buffer");
        let f1 = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id;
        eval.frame_manager_mut()
            .get_mut(f1)
            .unwrap()
            .set_window_system(Some(Value::symbol("neo")));
        let mut all_frames = vec![f1];
        for i in 2..=4 {
            let fid =
                eval.frame_manager_mut()
                    .create_frame(&format!("gui-{i}"), 80 * 8, 24 * 16, buf_id);
            eval.frame_manager_mut()
                .get_mut(fid)
                .unwrap()
                .set_window_system(Some(Value::symbol("neo")));
            all_frames.push(fid);
        }

        let allocated: Rc<RefCell<HashSet<FrameId>>> = Rc::new(RefCell::new(HashSet::new()));
        let presented: Rc<RefCell<HashSet<FrameId>>> = Rc::new(RefCell::new(HashSet::new()));
        let allocated_cb = allocated.clone();
        let presented_cb = presented.clone();
        let frames_cb = all_frames.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            for &fid in &frames_cb {
                if allocated_cb.borrow_mut().insert(fid) {
                    eval.set_frame_garbaged(fid);
                }
                if eval.is_redisplay_pass_active()
                    && eval.garbaged_retry_budget_remaining() > 0
                    && eval.frame_garbaged(fid)
                {
                    break;
                }
                presented_cb.borrow_mut().insert(fid);
                eval.clear_frame_garbaged(fid);
                if let Some(windows) = eval.frame_manager().get(fid).map(|f| {
                    let mut ws = f.window_list();
                    if let Some(m) = f.minibuffer_window {
                        ws.push(m);
                    }
                    ws
                }) {
                    for &w in &windows {
                        eval.note_chrome_generated(w);
                    }
                    eval.note_gnu_frame_display_accepted(fid, windows);
                }
            }
        }));

        eval.eval_str("(redisplay t)").expect("first redisplay");
        assert_eq!(
            pre_count(&mut eval),
            3,
            "use_gnu={use_gnu}: 4 garbaged frames must run 1 + MAX_GARBAGED_FRAME_RETRIES (3) passes"
        );
        for &fid in &all_frames {
            assert!(
                presented.borrow().contains(&fid),
                "use_gnu={use_gnu}: frame {fid:?} must be presented at the cap"
            );
            assert!(
                !eval.frame_garbaged(fid),
                "use_gnu={use_gnu}: frame {fid:?} must not remain garbaged after cap pass"
            );
        }
        assert_eq!(eval.garbaged_retry_budget_remaining(), 0);

        // Follow-up redisplay must run once.
        reset_pre_args(&mut eval);
        eval.eval_str("(redisplay t)").expect("second redisplay");
        assert_eq!(
            pre_count(&mut eval),
            1,
            "use_gnu={use_gnu}: second redisplay after cap must run once"
        );
    }
}

#[test]
fn mid_pass_redraw_frame_retries_only_on_single_window_fast_path() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        eval.eval_str("(progn (insert \"abc\") (goto-char (point-min)))")
            .expect("seed text");
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
            accept_selected_frame(eval)
        }));
        eval.eval_str("(redisplay t)").expect("warmup");
        reset_pre_args(&mut eval);

        // Single-window fast path (point motion only, no all-windows dirtying):
        // mid-pass redraw-frame sets f->redisplay (and clears f->garbaged per
        // dispnew.c:3241), triggering GNU xdisp.c:18054-18067 cause 50 retry -> count == 2.
        let redrew = Rc::new(Cell::new(false));
        let redrew_cb = redrew.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            accept_selected_frame(eval);
            if !redrew_cb.replace(true) {
                let _ = eval.eval_str("(redraw-frame)");
            }
        }));
        eval.eval_str("(progn (goto-char (point-max)) (redisplay t))")
            .expect("single-window redraw");
        assert_eq!(
            pre_count(&mut eval),
            2,
            "use_gnu={use_gnu}: mid-pass redraw-frame on single-window fast path must retry once (args={})",
            pre_args(&mut eval)
        );

        // All-windows pass (`force-mode-line-update t`): redraw-frame clears
        // f->garbaged and does NOT enter xdisp.c:18054 -> count == 1.
        reset_pre_args(&mut eval);
        let redrew2 = Rc::new(Cell::new(false));
        let redrew2_cb = redrew2.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            accept_selected_frame(eval);
            if !redrew2_cb.replace(true) {
                let _ = eval.eval_str("(redraw-frame)");
            }
        }));
        eval.eval_str("(progn (force-mode-line-update t) (redisplay t))")
            .expect("all-windows redraw");
        assert_eq!(
            pre_count(&mut eval),
            1,
            "use_gnu={use_gnu}: mid-pass redraw-frame on all-windows pass must not retry (args={})",
            pre_args(&mut eval)
        );
    }
}

#[test]
fn mid_pass_pending_resize_retries_only_when_size_changes() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        let frame_id = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id;
        let (cur_w, cur_h) = {
            let f = eval.frame_manager().get(frame_id).unwrap();
            (f.width, f.height)
        };
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
            accept_selected_frame(eval)
        }));
        eval.eval_str("(redisplay t)").expect("warmup");
        reset_pre_args(&mut eval);

        let tx = neovm_system::emacs_core::host_input::HostInputPublisher::install(&mut eval);

        // 1. ResizeRequestCompleted ACK alone must NOT retry (N2).
        let sent_ack = Rc::new(Cell::new(false));
        let sent_ack_cb = sent_ack.clone();
        let tx_ack = tx.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            accept_selected_frame(eval);
            if !sent_ack_cb.replace(true) {
                tx_ack
                    .send(
                        crate::emacs_core::eval::keyboard::InputEvent::ResizeRequestCompleted {
                            request_id: neovm_value::display_vocab::GuiResizeRequestId::FIRST,
                            emacs_frame_id: frame_id.0,
                        },
                    )
                    .expect("send ack");
            }
        }));
        eval.eval_str("(progn (insert \"a\") (redisplay t))")
            .expect("ack redisplay");
        assert_eq!(
            pre_count(&mut eval),
            1,
            "use_gnu={use_gnu}: ResizeRequestCompleted ACK must not trigger retry"
        );

        // 2. Same-dimensions no-op Resize must NOT retry (N2).
        reset_pre_args(&mut eval);
        let sent_noop = Rc::new(Cell::new(false));
        let sent_noop_cb = sent_noop.clone();
        let tx_noop = tx.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            accept_selected_frame(eval);
            if !sent_noop_cb.replace(true) {
                tx_noop
                    .send(crate::emacs_core::eval::keyboard::InputEvent::Resize {
                        width: cur_w,
                        height: cur_h,
                        scale_factor: 1.0,
                        emacs_frame_id: frame_id.0,
                    })
                    .expect("send noop resize");
            }
        }));
        eval.eval_str("(progn (insert \"b\") (redisplay t))")
            .expect("noop resize redisplay");
        assert_eq!(
            pre_count(&mut eval),
            1,
            "use_gnu={use_gnu}: same-dimensions no-op Resize must not trigger retry"
        );

        // 3. Real dimension-changing Resize MUST retry once.
        reset_pre_args(&mut eval);
        let resized_once = Rc::new(Cell::new(false));
        let resized_cb = resized_once.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
            accept_selected_frame(eval);
            if !resized_cb.replace(true) {
                tx.send(crate::emacs_core::eval::keyboard::InputEvent::Resize {
                    width: cur_w + 80,
                    height: cur_h + 96,
                    scale_factor: 1.0,
                    emacs_frame_id: frame_id.0,
                })
                .expect("send mid-pass resize");
            }
        }));
        eval.eval_str("(progn (insert \"r\") (redisplay t))")
            .expect("real resize redisplay");
        assert_eq!(
            pre_count(&mut eval),
            2,
            "use_gnu={use_gnu}: real dimension-changing Resize must retry once (args={})",
            pre_args(&mut eval)
        );
    }
}

#[test]
fn set_frame_garbaged_redirties_chrome_and_prepare_menu_bars_gates_frame_title() {
    for use_gnu in [false, true] {
        let _policy = if use_gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        let mut eval = retry_fixture();
        let frame_id = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id;
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .window_system = Some(Value::symbol("neomacs"));
        let window_id = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .selected_window;

        // Warmed clean state: neither prepare_menu_bars nor selected_window_wants_mode_line_update fires.
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
            accept_selected_frame(eval);
            if let Some(frame) = eval.frame_manager().selected_frame() {
                for wid in frame.window_list() {
                    eval.note_chrome_generated(wid);
                }
            }
        }));
        eval.eval_str("(redisplay t)").expect("warmup");
        assert!(
            !eval.prepare_menu_bars_wants_frame_title(frame_id),
            "use_gnu={use_gnu}: clean GUI frame must not trigger Call site 1"
        );
        assert!(
            !eval.selected_window_wants_mode_line_update(frame_id),
            "use_gnu={use_gnu}: clean GUI frame must not pre-trigger Call site 2"
        );

        // `set_frame_garbaged` must re-dirty the garbaged frame's windows for chrome
        // (mirroring GNU `clear_current_matrices + fset_redisplay`, xdisp.c:13700-13710)
        // and enable both Call site 1 and Call site 2.
        eval.set_frame_garbaged(frame_id);
        assert!(
            eval.chrome_dirty().is_dirty(window_id),
            "use_gnu={use_gnu}: set_frame_garbaged must mark frame windows chrome-dirty"
        );
        assert!(
            eval.prepare_menu_bars_wants_frame_title(frame_id),
            "use_gnu={use_gnu}: garbaged GUI frame must trigger Call site 1"
        );
        assert!(
            eval.selected_window_wants_mode_line_update(frame_id),
            "use_gnu={use_gnu}: garbaged GUI frame must trigger Call site 2"
        );

        // Re-clean, then verify `(force-mode-line-update t)` enables both sites.
        eval.eval_str("(redisplay t)").expect("re-clean");
        assert!(!eval.prepare_menu_bars_wants_frame_title(frame_id));
        eval.eval_str("(force-mode-line-update t)")
            .expect("force-mode-line-update t");
        assert!(eval.prepare_menu_bars_wants_frame_title(frame_id));
        assert!(eval.selected_window_wants_mode_line_update(frame_id));

        // TTY frames (`window_system == None`) never trigger GUI frame-title sync.
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .window_system = None;
        assert!(
            !eval.prepare_menu_bars_wants_frame_title(frame_id),
            "use_gnu={use_gnu}: TTY frame must not trigger GUI Call site 1"
        );
    }
}
