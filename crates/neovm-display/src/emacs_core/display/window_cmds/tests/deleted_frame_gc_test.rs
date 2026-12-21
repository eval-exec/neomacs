//! Deleted frames are reclaimed by an explicit `(garbage-collect)`, except
//! when a Lisp value still reaches the frame object or one of its
//! materialized window objects.
//!
//! `framep` of a held dead frame is the tombstone copied at deletion
//! (`DeletedFrameTombstone::lisp_value`). `unit_runtime` creates frames with
//! no window system, so the tombstone is `DeletedFrameOutput::Text` and
//! `framep` is `t`. That is the value
//! `framep_of_a_deleted_frame_keeps_its_output_method` locks. GNU on an X
//! build prints `x` for the same question (`frame.c:300-316`); this runtime
//! has no window system, so the assertion is `t`.

use crate::emacs_core::frame::builtin_framep;
use crate::window::DisplayFrameManagerExt;
use neovm_edit::buffer::BufferId;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::keyboard::InputEvent;
use neovm_value::display_vocab::FrameId;
use neovm_value::value::Value;

fn fresh() -> (Context, BufferId) {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    // A live frame stays selected so deleting the frames under test does not
    // clear the only frame the runtime has.
    ev.frame_manager_mut().create_frame("keeper", 80, 24, buf);
    (ev, buf)
}

fn root_window(ev: &Context, id: FrameId) -> neovm_edit::emacs_core::display_metrics::WindowId {
    ev.frame_manager().get(id).expect("frame").selected_window
}

fn text_tombstone() -> Value {
    // `DeletedFrameOutput::Text` -> `Value::T`. See the module comment.
    Value::T
}

#[test]
fn deleted_frames_with_no_reference_return_to_baseline_after_garbage_collect() {
    let (mut ev, buf) = fresh();
    let base_windows = ev.frame_manager().deleted_windows.len();
    let base_params = ev.frame_manager().deleted_window_parameters.len();
    let base_frames = ev.frame_manager().deleted_frames.len();
    let mut doomed = Vec::new();
    for i in 0..4 {
        let id = ev
            .frame_manager_mut()
            .create_frame(&format!("doomed-{i}"), 80, 24, buf);
        let wid = root_window(&ev, id);
        ev.frame_manager_mut().set_window_parameter(
            wid,
            Value::symbol("d8-marker"),
            Value::cons(Value::fixnum(i), Value::fixnum(1)),
        );
        doomed.push(id);
    }
    for id in doomed {
        assert!(ev.frame_manager_mut().delete_frame(id).was_deleted());
    }
    ev.eval_str("(garbage-collect)").expect("garbage-collect");
    assert_eq!(ev.frame_manager().deleted_windows.len(), base_windows);
    assert_eq!(
        ev.frame_manager().deleted_window_parameters.len(),
        base_params
    );
    assert_eq!(ev.frame_manager().deleted_frames.len(), base_frames);
}

#[test]
fn held_deleted_frame_keeps_its_object_registry_slot_and_parameters() {
    let (mut ev, buf) = fresh();
    let id = ev.frame_manager_mut().create_frame("held", 80, 24, buf);
    let frame = Value::make_frame(id.0);
    let wid = root_window(&ev, id);
    let marker = Value::cons(Value::symbol("held-param"), Value::fixnum(9));
    ev.frame_manager_mut()
        .set_window_parameter(wid, Value::symbol("d8-marker"), marker);
    assert!(ev.frame_manager_mut().delete_frame(id).was_deleted());
    ev.set_variable("held-frame", frame);

    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    assert_eq!(Value::make_frame(id.0), frame, "registry slot");
    assert_eq!(
        ev.frame_manager()
            .window_parameter(wid, &Value::symbol("d8-marker")),
        Some(marker)
    );
    assert!(ev.frame_manager().deleted_windows.contains_key(&wid));
    assert!(ev.frame_manager().deleted_frames.contains_key(&id));
    // Unit runtime: text tombstone, so `framep` is `t`. GNU X prints `x`.
    let framep = builtin_framep(&mut ev, &[frame]).expect("framep");
    assert_eq!(framep, text_tombstone());
    assert!(
        ev.eval_str("(frame-live-p held-frame)")
            .expect("frame-live-p")
            .is_nil()
    );
}

#[test]
fn materialized_window_keeps_its_deleted_frame_after_garbage_collect() {
    let (mut ev, buf) = fresh();
    let id = ev
        .frame_manager_mut()
        .create_frame("window-held", 80, 24, buf);
    let frame = Value::make_frame(id.0);
    let wid = root_window(&ev, id);
    // GNU `window-parameter` uses `decode_any_window` (window.c:2398). The
    // attested form is `(4 . 1)` under `d8-marker`, and it survives
    // `delete-frame` plus `(garbage-collect)`.
    let marker = Value::cons(Value::fixnum(4), Value::fixnum(1));
    ev.frame_manager_mut()
        .set_window_parameter(wid, Value::symbol("d8-marker"), marker);
    let window = Value::make_window(wid.0);
    assert!(ev.frame_manager_mut().delete_frame(id).was_deleted());
    // The frame value is not stored. The window object is the only hold.
    ev.set_variable("held-window", window);

    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    assert_eq!(Value::make_frame(id.0), frame, "registry slot");
    assert_eq!(
        ev.eval_str("(window-parameter held-window 'd8-marker)")
            .expect("window-parameter"),
        marker
    );
    assert!(
        ev.eval_str("(window-live-p held-window)")
            .expect("window-live-p")
            .is_nil()
    );
    // `Fwindow_frame` calls `decode_valid_window` (window.c:342-348). A
    // deleted frame's windows have nil contents, so this signals
    // `window-valid-p` and the datum is the window object.
    let signaled = ev
        .eval_str(
            "(condition-case e (window-frame held-window) \
              (error (list (car e) (car (cdr e)) (eq (car (cdr (cdr e))) held-window))))",
        )
        .expect("window-frame");
    assert_eq!(
        signaled,
        Value::list(vec![
            Value::symbol("wrong-type-argument"),
            Value::symbol("window-valid-p"),
            Value::T,
        ])
    );
    // The window object keeps the frame, so `framep` is still the tombstone.
    let framep = builtin_framep(&mut ev, &[frame]).expect("framep");
    assert_eq!(framep, text_tombstone());
    assert!(ev.frame_manager().deleted_frames.contains_key(&id));
    assert!(ev.frame_manager().deleted_windows.contains_key(&wid));
}

#[test]
fn deleted_frame_with_no_window_record_is_reclaimed() {
    let (mut ev, buf) = fresh();
    let id = ev.frame_manager_mut().create_frame("empty", 80, 24, buf);
    assert!(ev.frame_manager_mut().delete_frame(id).was_deleted());
    assert!(ev.frame_manager().deleted_frames.contains_key(&id));
    // A deleted frame that never recorded a window must still be armed.
    // Grouping `deleted_windows` by owner would skip this tombstone.
    ev.frame_manager_mut().deleted_windows.clear();
    ev.frame_manager_mut().deleted_window_parameters.clear();

    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    assert!(!ev.frame_manager().deleted_frames.contains_key(&id));
    assert!(Value::registered_frame(id.0).is_none());
}

#[test]
fn queued_toolbar_click_keeps_a_deleted_frame() {
    let (mut ev, buf) = fresh();
    let id = ev.frame_manager_mut().create_frame("queued", 80, 24, buf);
    let frame = Value::make_frame(id.0);
    ev.command_loop_mut()
        .keyboard
        .event_queue
        .push_back(InputEvent::ToolBarClick {
            index: 0,
            emacs_frame_id: id.0,
        });
    assert!(ev.frame_manager_mut().delete_frame(id).was_deleted());

    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    assert_eq!(ev.event_frame_value(id.0), frame);
    assert_eq!(
        builtin_framep(&mut ev, &[frame]).expect("framep"),
        text_tombstone()
    );
    assert!(ev.frame_manager().deleted_frames.contains_key(&id));
}

#[test]
fn mouse_pixel_position_keeps_a_deleted_frame() {
    let (mut ev, buf) = fresh();
    let id = ev.frame_manager_mut().create_frame("mouse", 80, 24, buf);
    let frame = Value::make_frame(id.0);
    ev.command_loop_mut()
        .keyboard
        .set_mouse_pixel_position(Some(id), 3, 5);
    assert!(ev.frame_manager_mut().delete_frame(id).was_deleted());

    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    // `unit_runtime` binds `mouse-pixel-position` to the absent-layer slot
    // `core::mouse-pixel-position`. The real builtin
    // (`current_mouse_position_value`) reads this state and
    // `Value::registered_frame`.
    assert_eq!(
        ev.command_loop()
            .keyboard
            .mouse_pixel_position()
            .and_then(|state| state.frame_id),
        Some(id)
    );
    assert_eq!(Value::registered_frame(id.0), Some(frame));
    assert_eq!(
        builtin_framep(&mut ev, &[frame]).expect("framep"),
        text_tombstone()
    );
    assert!(ev.frame_manager().deleted_frames.contains_key(&id));
}

#[test]
fn reclaimed_frame_id_does_not_reach_make_frame_from_an_event() {
    let (mut ev, buf) = fresh();
    let id = ev.frame_manager_mut().create_frame("unheld", 80, 24, buf);
    assert!(ev.frame_manager_mut().delete_frame(id).was_deleted());

    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    assert!(Value::registered_frame(id.0).is_none());
    assert_eq!(ev.event_frame_value(id.0), Value::NIL);
    assert!(!ev.frame_manager().deleted_frames.contains_key(&id));
}

#[test]
fn dead_frame_decode_any_frame_and_live_frame_primitives_match_gnu() {
    let (mut ev, buf) = fresh();
    let id = ev.frame_manager_mut().create_frame("F3", 90, 30, buf);
    let frame = Value::make_frame(id.0);
    let live = Value::make_frame(ev.frame_manager().selected_frame().expect("keeper").id.0);
    ev.set_variable("dead-f", frame);
    ev.set_variable("live-f", live);

    // Record live geometry before deleting via the public `delete-frame` path
    // so display-layer tombstone capture runs.
    let live_geom = ev
        .eval_str(
            "(list (frame-char-height dead-f) \
                   (frame-char-width dead-f) \
                   (frame-native-width dead-f) \
                   (frame-native-height dead-f) \
                   (frame-text-cols dead-f) \
                   (frame-text-lines dead-f) \
                   (frame-total-cols dead-f) \
                   (frame-total-lines dead-f) \
                   (frame-text-width dead-f) \
                   (frame-text-height dead-f) \
                   (frame-child-frame-border-width dead-f) \
                   (frame-internal-border-width dead-f) \
                   (frame-right-divider-width dead-f) \
                   (frame-bottom-divider-width dead-f))",
        )
        .expect("live geometry");
    ev.set_variable("live-geom", live_geom);
    assert_eq!(
        ev.eval_str("(frame-parameter dead-f 'name)")
            .expect("live name"),
        Value::string("F3")
    );

    assert_eq!(
        ev.eval_str("(delete-frame dead-f)").expect("delete-frame"),
        Value::NIL
    );

    // Verify both immediately after deletion and after a GC cycle.
    for _ in 0..2 {
        assert_eq!(
            ev.eval_str("(frame-parameters dead-f)")
                .expect("frame-parameters"),
            Value::NIL
        );
        assert_eq!(
            ev.eval_str("(frame-parameter dead-f 'name)")
                .expect("frame-parameter name"),
            Value::NIL
        );
        assert_eq!(
            ev.eval_str("(frame-parameter dead-f 'last-focus-update)")
                .expect("frame-parameter last-focus-update"),
            Value::NIL
        );
        assert_eq!(
            ev.eval_str(
                "(condition-case e (frame-parameter dead-f 123) (error (list (car e) (car (cdr e)))))"
            )
            .expect("frame-parameter non-symbol"),
            Value::list(vec![
                Value::symbol("wrong-type-argument"),
                Value::symbol("symbolp"),
            ])
        );
        assert_eq!(
            ev.eval_str("(window-system dead-f)")
                .expect("window-system"),
            Value::NIL
        );
        assert_eq!(
            ev.eval_str(
                "(equal live-geom \
                        (list (frame-char-height dead-f) \
                              (frame-char-width dead-f) \
                              (frame-native-width dead-f) \
                              (frame-native-height dead-f) \
                              (frame-text-cols dead-f) \
                              (frame-text-lines dead-f) \
                              (frame-total-cols dead-f) \
                              (frame-total-lines dead-f) \
                              (frame-text-width dead-f) \
                              (frame-text-height dead-f) \
                              (frame-child-frame-border-width dead-f) \
                              (frame-internal-border-width dead-f) \
                              (frame-right-divider-width dead-f) \
                              (frame-bottom-divider-width dead-f)))",
            )
            .expect("dead geometry equals live geometry"),
            Value::T
        );
        assert_eq!(
            ev.eval_str(
                "(list (tab-bar-height dead-f) (tool-bar-height dead-f) (delete-frame dead-f))"
            )
            .expect("dead any-frame misc"),
            Value::list(vec![Value::fixnum(0), Value::fixnum(0), Value::NIL])
        );
        // Neomacs-only safety invariant: GNU `Fredirect_frame_focus`
        // (src/frame.c:3732-3740) decodes arg1 with `decode_any_frame` and
        // arg2 with `CHECK_LIVE_FRAME`, then dereferences
        // `FRAME_TERMINAL(f)->frame_rehighlight_hook` with `f->terminal == 0`
        // (NULL deref / SIGSEGV on a dead frame), so no GNU oracle can confirm
        // a return value here; Neomacs returns nil safely after checking arg2.
        assert_eq!(
            ev.eval_str("(redirect-frame-focus dead-f live-f)")
                .expect("neomacs-only safe redirect-frame-focus on dead frame"),
            Value::NIL
        );
        assert_eq!(
            ev.eval_str(
                "(condition-case e (window-list dead-f) (error (list (car e) (car (cdr e)))))"
            )
            .expect("window-list dead"),
            Value::list(vec![
                Value::symbol("wrong-type-argument"),
                Value::symbol("window-live-p"),
            ])
        );

        // `decode_live_frame` / `CHECK_LIVE_FRAME` primitives must reject dead
        // frames with `(wrong-type-argument frame-live-p ...)`.
        for form in [
            "(raise-frame dead-f)",
            "(posn-at-x-y 0 0 dead-f)",
            "(color-distance \"red\" \"blue\" dead-f)",
            "(internal-lisp-face-equal-p 'default 'default dead-f)",
            "(internal-lisp-face-empty-p 'default dead-f)",
            "(internal-merge-in-global-face 'default dead-f)",
            "(let ((noninteractive nil)) (display-supports-face-attributes-p '(:weight bold) dead-f))",
            "(frame-terminal dead-f)",
            "(frame-visible-p dead-f)",
            "(select-frame dead-f)",
            "(redirect-frame-focus live-f dead-f)",
        ] {
            let expr = format!("(condition-case e {form} (error (list (car e) (car (cdr e)))))");
            assert_eq!(
                ev.eval_str(&expr)
                    .unwrap_or_else(|e| panic!("{form}: {e:?}")),
                Value::list(vec![
                    Value::symbol("wrong-type-argument"),
                    Value::symbol("frame-live-p"),
                ]),
                "expected frame-live-p rejection for {form}"
            );
        }

        ev.eval_str("(garbage-collect)").expect("garbage-collect");
    }
}

#[test]
fn window_list_on_dead_frame_preserves_selected_window_eq_identity() {
    let (mut ev, buf) = fresh();
    // Case 1: dead frame whose selected window was never materialized before
    // deletion — repeated `(window-list dead-f)` calls must signal the same
    // `eq` Lisp window object, matching GNU's single `f->selected_window`.
    let id1 = ev
        .frame_manager_mut()
        .create_frame("dead-unmaterialized", 80, 24, buf);
    ev.set_variable("dead-f1", Value::make_frame(id1.0));
    assert_eq!(
        ev.eval_str("(delete-frame dead-f1)")
            .expect("delete-frame 1"),
        Value::NIL
    );
    assert_eq!(
        ev.eval_str(
            "(let (a b) \
               (condition-case e (window-list dead-f1) (error (setq a (car (cdr (cdr e)))))) \
               (condition-case e (window-list dead-f1) (error (setq b (car (cdr (cdr e)))))) \
               (list (windowp a) (eq a b)))"
        )
        .expect("window-list eq identity on unmaterialized dead frame"),
        Value::list(vec![Value::T, Value::T])
    );

    // Case 2: dead frame whose selected window was already materialized before
    // deletion — `(window-list dead-f)` must signal a datum `eq` to that window.
    let id2 = ev
        .frame_manager_mut()
        .create_frame("dead-materialized", 80, 24, buf);
    ev.set_variable("dead-f2", Value::make_frame(id2.0));
    ev.eval_str("(setq orig-w (frame-selected-window dead-f2))")
        .expect("frame-selected-window");
    assert_eq!(
        ev.eval_str("(delete-frame dead-f2)")
            .expect("delete-frame 2"),
        Value::NIL
    );
    assert_eq!(
        ev.eval_str(
            "(let (a b) \
               (condition-case e (window-list dead-f2) (error (setq a (car (cdr (cdr e)))))) \
               (condition-case e (window-list dead-f2) (error (setq b (car (cdr (cdr e)))))) \
               (list (eq a orig-w) (eq a b)))"
        )
        .expect("window-list eq identity on materialized dead frame"),
        Value::list(vec![Value::T, Value::T])
    );
}

#[test]
fn window_list_on_dead_frame_preserves_eq_across_gc_and_reclaims_when_dropped() {
    let (mut ev, buf) = fresh();
    let id = ev
        .frame_manager_mut()
        .create_frame("ephemeral-eq-gc", 80, 24, buf);
    let wid = root_window(&ev, id);
    let frame = Value::make_frame(id.0);
    ev.set_variable("dead-f", frame);

    assert_eq!(
        ev.eval_str("(delete-frame dead-f)").expect("delete-frame"),
        Value::NIL
    );
    // Materialize the deleted frame's selected window via `(window-list dead-f)`
    // without keeping any Lisp reference to the window object itself.
    let signaled_before = ev
        .eval_str("(condition-case e (window-list dead-f) (error (car (cdr (cdr e)))))")
        .expect("first window-list on dead frame");
    assert_eq!(Value::registered_window(wid.0), Some(signaled_before));

    // Phase 1: `dead-f` is still rooted, so GC must keep both `dead-f` and its
    // materialized `selected_window` alive, preserving `eq` across GC.
    ev.eval_str("(garbage-collect)")
        .expect("gc while dead-f rooted");
    assert_eq!(Value::registered_frame(id.0), Some(frame));
    assert_eq!(Value::registered_window(wid.0), Some(signaled_before));
    let signaled_after = ev
        .eval_str("(condition-case e (window-list dead-f) (error (car (cdr (cdr e)))))")
        .expect("second window-list on dead frame after gc");
    assert_eq!(
        signaled_after, signaled_before,
        "selected window must remain eq across GC while its dead frame is reachable"
    );

    // Phase 2: drop `dead-f`; neither frame nor materialized window is rooted,
    // so GC must reclaim both registry entries and manager records.
    ev.set_variable("dead-f", Value::NIL);
    ev.eval_str("(garbage-collect)")
        .expect("gc after dropping dead-f");
    assert!(
        Value::registered_frame(id.0).is_none(),
        "deleted frame must not stay pinned in frame_registry after (window-list dead-f)"
    );
    assert!(
        Value::registered_window(wid.0).is_none(),
        "deleted frame's window must not stay pinned in window_registry after drop"
    );
    assert!(!ev.frame_manager().deleted_frames.contains_key(&id));
    assert!(!ev.frame_manager().deleted_windows.contains_key(&wid));
}

#[test]
fn materialized_window_and_deleted_frame_cycle_reclaimed_when_both_dropped() {
    let (mut ev, buf) = fresh();
    let id = ev
        .frame_manager_mut()
        .create_frame("cycle-dead", 80, 24, buf);
    let wid = root_window(&ev, id);
    let frame = Value::make_frame(id.0);
    let window = Value::make_window(wid.0);
    ev.frame_manager_mut().set_window_parameter(
        wid,
        Value::symbol("self-cycle"),
        Value::cons(frame, window),
    );
    assert!(ev.frame_manager_mut().delete_frame(id).was_deleted());

    // Neither frame nor window is referenced from any Lisp root; their mutual
    // cycle through `deleted_window_parameters` and `w->frame` must not pin.
    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    assert!(Value::registered_frame(id.0).is_none());
    assert!(Value::registered_window(wid.0).is_none());
    assert!(!ev.frame_manager().deleted_frames.contains_key(&id));
    assert!(!ev.frame_manager().deleted_windows.contains_key(&wid));
    assert!(
        !ev.frame_manager()
            .deleted_window_parameters
            .contains_key(&wid)
    );
}

#[test]
fn reached_dead_frame_reclaims_unreached_non_selected_materialized_window() {
    let (mut ev, buf) = fresh();
    let id = ev
        .frame_manager_mut()
        .create_frame("split-dead", 80, 24, buf);
    let frame = Value::make_frame(id.0);
    ev.set_variable("held-f", frame);
    ev.frame_manager_mut().select_frame(id);

    // Split the frame's root window so it has two leaves: `sel_wid` (selected)
    // and `other_wid` (non-selected). Materialize both and attach a parameter
    // to `other_wid`, then delete the frame while keeping only `held-f` rooted.
    let sel_wid = root_window(&ev, id);
    let sel_val = Value::make_window(sel_wid.0);
    let other_wid = ev
        .frame_manager_mut()
        .split_window(
            id,
            sel_wid,
            crate::window::SplitDirection::Vertical,
            buf,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split fixture window");
    let other_val = Value::make_window(other_wid.0);
    assert_ne!(sel_wid, other_wid);
    assert_eq!(Value::registered_window(sel_wid.0), Some(sel_val));
    assert_eq!(Value::registered_window(other_wid.0), Some(other_val));
    ev.frame_manager_mut().set_window_parameter(
        other_wid,
        Value::symbol("other-marker"),
        Value::cons(Value::fixnum(9), Value::fixnum(9)),
    );

    assert_eq!(
        ev.eval_str("(delete-frame held-f)").expect("delete-frame"),
        Value::NIL
    );
    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    // `held-f` and its materialized `selected_window` survive.
    assert_eq!(Value::registered_frame(id.0), Some(frame));
    assert_eq!(Value::registered_window(sel_wid.0), Some(sel_val));
    assert!(ev.frame_manager().deleted_frames.contains_key(&id));
    assert!(ev.frame_manager().deleted_windows.contains_key(&sel_wid));

    // The unreached non-selected window is reclaimed and its manager records dropped.
    assert!(
        Value::registered_window(other_wid.0).is_none(),
        "unreached non-selected window of a reached dead frame must be reclaimed"
    );
    assert!(!ev.frame_manager().deleted_windows.contains_key(&other_wid));
    assert!(
        !ev.frame_manager()
            .deleted_window_parameters
            .contains_key(&other_wid)
    );
}

#[test]
fn weak_hash_tables_with_deleted_window_match_all_weakness_kinds() {
    let (mut ev, buf) = fresh();
    let make_dead_window = |ev: &mut neovm_eval::emacs_core::eval::Context, name: &str| {
        let fid = ev.frame_manager_mut().create_frame(name, 80, 24, buf);
        let wid = root_window(ev, fid);
        let fval = Value::make_frame(fid.0);
        let wval = Value::make_window(wid.0);
        assert!(ev.frame_manager_mut().delete_frame(fid).was_deleted());
        (fid, wid, fval, wval)
    };

    // 1. `:weakness key`
    // - (dead-win -> strong-val): key unreached -> swept, window+frame reclaimed.
    // - (strong-key -> dead-win): key reached -> kept, window+frame survive.
    let (f_key_drop, w_key_drop, _, w_key_drop_v) = make_dead_window(&mut ev, "wk-drop");
    let (f_key_keep, w_key_keep, f_key_keep_v, w_key_keep_v) = make_dead_window(&mut ev, "wk-keep");
    let t_key = ev
        .eval_str("(make-hash-table :test 'eq :weakness 'key)")
        .unwrap();
    ev.set_variable("t-key", t_key);
    ev.set_variable("strong-k", Value::cons(Value::fixnum(1), Value::NIL));
    ev.set_variable("strong-v", Value::cons(Value::fixnum(2), Value::NIL));
    ev.set_variable("tmp-w1", w_key_drop_v);
    ev.set_variable("tmp-w2", w_key_keep_v);
    ev.eval_str("(puthash tmp-w1 strong-v t-key)").unwrap();
    ev.eval_str("(puthash strong-k tmp-w2 t-key)").unwrap();
    ev.set_variable("tmp-w1", Value::NIL);
    ev.set_variable("tmp-w2", Value::NIL);

    // 2. `:weakness value`
    // - (strong-key -> dead-win): value unreached -> swept, window+frame reclaimed.
    // - (dead-win -> strong-val): value reached -> kept, window+frame survive.
    let (f_val_drop, w_val_drop, _, w_val_drop_v) = make_dead_window(&mut ev, "wv-drop");
    let (f_val_keep, w_val_keep, f_val_keep_v, w_val_keep_v) = make_dead_window(&mut ev, "wv-keep");
    let t_val = ev
        .eval_str("(make-hash-table :test 'eq :weakness 'value)")
        .unwrap();
    ev.set_variable("t-val", t_val);
    ev.set_variable("tmp-w1", w_val_drop_v);
    ev.set_variable("tmp-w2", w_val_keep_v);
    ev.eval_str("(puthash strong-k tmp-w1 t-val)").unwrap();
    ev.eval_str("(puthash tmp-w2 strong-v t-val)").unwrap();
    ev.set_variable("tmp-w1", Value::NIL);
    ev.set_variable("tmp-w2", Value::NIL);

    // 3. `:weakness key-or-value`
    // - (dead-win -> unrooted-cons): neither reached -> swept, window+frame reclaimed.
    // - (dead-win -> strong-val): value reached -> kept, window+frame survive.
    let (f_or_drop, w_or_drop, _, w_or_drop_v) = make_dead_window(&mut ev, "wor-drop");
    let (f_or_keep, w_or_keep, f_or_keep_v, w_or_keep_v) = make_dead_window(&mut ev, "wor-keep");
    let t_or = ev
        .eval_str("(make-hash-table :test 'eq :weakness 'key-or-value)")
        .unwrap();
    ev.set_variable("t-or", t_or);
    ev.set_variable("tmp-w1", w_or_drop_v);
    ev.set_variable("tmp-w2", w_or_keep_v);
    ev.eval_str("(puthash tmp-w1 (cons 99 nil) t-or)").unwrap();
    ev.eval_str("(puthash tmp-w2 strong-v t-or)").unwrap();
    ev.set_variable("tmp-w1", Value::NIL);
    ev.set_variable("tmp-w2", Value::NIL);

    // 4. `:weakness key-and-value`
    // - (dead-win -> strong-val) with frame unrooted: key unreached -> swept, reclaimed.
    // - (dead-win -> strong-val) with dead frame rooted: ephemeron marks selected_window -> kept.
    let (f_and_drop, w_and_drop, _, w_and_drop_v) = make_dead_window(&mut ev, "wand-drop");
    let (f_and_keep, w_and_keep, f_and_keep_v, w_and_keep_v) =
        make_dead_window(&mut ev, "wand-keep");
    let t_and = ev
        .eval_str("(make-hash-table :test 'eq :weakness 'key-and-value)")
        .unwrap();
    ev.set_variable("t-and", t_and);
    ev.set_variable("held-and-f", f_and_keep_v);
    ev.set_variable("tmp-w1", w_and_drop_v);
    ev.set_variable("tmp-w2", w_and_keep_v);
    ev.eval_str("(puthash tmp-w1 strong-v t-and)").unwrap();
    ev.eval_str("(puthash tmp-w2 strong-v t-and)").unwrap();
    ev.set_variable("tmp-w1", Value::NIL);
    ev.set_variable("tmp-w2", Value::NIL);

    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    // Dropped entries & their dead windows/frames must be reclaimed.
    for (label, fid, wid) in [
        ("key-drop", f_key_drop, w_key_drop),
        ("value-drop", f_val_drop, w_val_drop),
        ("key-or-value-drop", f_or_drop, w_or_drop),
        ("key-and-value-drop", f_and_drop, w_and_drop),
    ] {
        assert!(
            Value::registered_window(wid.0).is_none(),
            "{label}: window must be reclaimed"
        );
        assert!(
            Value::registered_frame(fid.0).is_none(),
            "{label}: frame must be reclaimed"
        );
    }

    // Surviving entries & their dead windows/frames must remain registered.
    for (label, fid, wid, fval, wval) in [
        (
            "key-keep",
            f_key_keep,
            w_key_keep,
            f_key_keep_v,
            w_key_keep_v,
        ),
        (
            "value-keep",
            f_val_keep,
            w_val_keep,
            f_val_keep_v,
            w_val_keep_v,
        ),
        (
            "key-or-value-keep",
            f_or_keep,
            w_or_keep,
            f_or_keep_v,
            w_or_keep_v,
        ),
        (
            "key-and-value-keep",
            f_and_keep,
            w_and_keep,
            f_and_keep_v,
            w_and_keep_v,
        ),
    ] {
        assert_eq!(
            Value::registered_window(wid.0),
            Some(wval),
            "{label}: window"
        );
        assert_eq!(Value::registered_frame(fid.0), Some(fval), "{label}: frame");
    }

    // Exact entry counts: 1 surviving entry per weak table.
    for (name, table) in [
        ("t-key", t_key),
        ("t-val", t_val),
        ("t-or", t_or),
        ("t-and", t_and),
    ] {
        assert_eq!(
            table.as_hash_table().expect("hash table").data.len(),
            1,
            "{name} should retain exactly 1 surviving entry"
        );
    }
}

#[test]
fn frame_fringe_width_and_pointer_visibility_match_gnu_live_and_dead() {
    let (mut ev, buf) = fresh();

    // 1. TTY/batch frame: fringe width is always 0 even when left/right-fringe
    // parameters are modified, and typing does not hide the pointer.
    let tty_id = ev
        .frame_manager_mut()
        .create_frame("tty-fringe", 80, 24, buf);
    ev.frame_manager_mut().select_frame(tty_id);
    ev.set_variable("tty-f", Value::make_frame(tty_id.0));
    ev.set_variable("make-pointer-invisible", Value::T);
    assert_eq!(
        ev.eval_str("(frame-fringe-width tty-f)")
            .expect("tty fringe"),
        Value::fixnum(0)
    );
    assert_eq!(
        ev.eval_str("(frame-pointer-visible-p tty-f)")
            .expect("tty ptr"),
        Value::T
    );
    ev.eval_str("(modify-frame-parameters tty-f '((left-fringe . 12) (right-fringe . 4)))")
        .expect("modify tty fringes");
    assert_eq!(
        ev.eval_str("(frame-fringe-width tty-f)")
            .expect("tty fringe after modify"),
        Value::fixnum(0)
    );
    ev.make_selected_frame_pointer_invisible();
    assert_eq!(
        ev.eval_str("(frame-pointer-visible-p tty-f)")
            .expect("tty ptr stays visible"),
        Value::T
    );

    // 2. Graphical frame: default 8+8=16, respects 0, abs(-10), nil->8, and
    // preserves total fringe width on dead frame tombstone.
    let gui_id = ev
        .frame_manager_mut()
        .create_frame("gui-fringe", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(gui_id)
        .expect("gui frame")
        .set_window_system(Some(Value::symbol("x")));
    ev.frame_manager_mut().select_frame(gui_id);
    ev.set_variable("gui-f", Value::make_frame(gui_id.0));

    assert_eq!(
        ev.eval_str("(frame-fringe-width gui-f)")
            .expect("gui default fringe"),
        Value::fixnum(16)
    );
    ev.eval_str("(modify-frame-parameters gui-f '((left-fringe . 0) (right-fringe . 12)))")
        .expect("gui 0/12");
    assert_eq!(
        ev.eval_str("(frame-fringe-width gui-f)").expect("gui 0+12"),
        Value::fixnum(12)
    );
    ev.eval_str("(modify-frame-parameters gui-f '((left-fringe . -10)))")
        .expect("gui -10");
    assert_eq!(
        ev.eval_str("(frame-fringe-width gui-f)")
            .expect("gui abs(-10)+12"),
        Value::fixnum(22)
    );
    ev.eval_str("(modify-frame-parameters gui-f '((left-fringe . nil)))")
        .expect("gui nil");
    assert_eq!(
        ev.eval_str("(frame-fringe-width gui-f)")
            .expect("gui default 8+12"),
        Value::fixnum(20)
    );

    // 3. Graphical pointer visibility transitions: respects
    // `make-pointer-invisible`, restored unconditionally on mouse movement,
    // and restored to `t` on frame deletion (GNU xterm.c:29612).
    ev.set_variable("make-pointer-invisible", Value::NIL);
    ev.make_selected_frame_pointer_invisible();
    assert_eq!(
        ev.eval_str("(frame-pointer-visible-p gui-f)")
            .expect("ptr visible when make-pointer-invisible nil"),
        Value::T
    );

    ev.set_variable("make-pointer-invisible", Value::T);
    ev.make_selected_frame_pointer_invisible();
    assert_eq!(
        ev.eval_str("(frame-pointer-visible-p gui-f)")
            .expect("ptr invisible after typing"),
        Value::NIL
    );

    // Clearing `make-pointer-invisible` while hidden must still let mouse move
    // restore visibility (GNU frame.c:6990-6997).
    ev.set_variable("make-pointer-invisible", Value::NIL);
    ev.note_mouse_move_for_frame(Some(gui_id), 10, 20);
    assert_eq!(
        ev.eval_str("(frame-pointer-visible-p gui-f)")
            .expect("ptr visible after mouse move"),
        Value::T
    );

    // Hide again, then delete the frame: dead frame keeps fringe_width=20 and
    // reports pointer visible (`t`).
    ev.set_variable("make-pointer-invisible", Value::T);
    ev.make_selected_frame_pointer_invisible();
    assert_eq!(
        ev.eval_str("(frame-pointer-visible-p gui-f)")
            .expect("ptr invisible before delete"),
        Value::NIL
    );
    assert_eq!(
        ev.eval_str("(delete-frame gui-f)").expect("delete gui-f"),
        Value::NIL
    );
    assert_eq!(
        ev.eval_str("(frame-fringe-width gui-f)")
            .expect("dead gui fringe preserved"),
        Value::fixnum(20)
    );
    assert_eq!(
        ev.eval_str("(frame-pointer-visible-p gui-f)")
            .expect("dead gui ptr restored to t"),
        Value::T
    );

    // 4. Non-frame arguments signal `(wrong-type-argument framep ...)`.
    for form in ["(frame-fringe-width 42)", "(frame-pointer-visible-p 42)"] {
        let expr = format!("(condition-case e {form} (error (list (car e) (car (cdr e)))))");
        assert_eq!(
            ev.eval_str(&expr).expect(form),
            Value::list(vec![
                Value::symbol("wrong-type-argument"),
                Value::symbol("framep"),
            ])
        );
    }
}

#[test]
fn pointer_visibility_transitions_dispatch_to_display_host_only_on_edges() {
    use neovm_eval::emacs_core::eval::protocol::DisplayHost;
    use std::sync::{Arc, Mutex};

    struct RecordingPointerHost {
        events: Arc<Mutex<Vec<(neovm_value::display_vocab::FrameId, bool)>>>,
    }

    impl DisplayHost for RecordingPointerHost {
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

        fn set_gui_frame_pointer_visible(
            &mut self,
            frame_id: neovm_value::display_vocab::FrameId,
            visible: bool,
        ) -> Result<(), String> {
            self.events.lock().unwrap().push((frame_id, visible));
            Ok(())
        }
    }

    let (mut ev, buf) = fresh();
    let events = Arc::new(Mutex::new(Vec::new()));
    ev.set_display_host(Box::new(RecordingPointerHost {
        events: Arc::clone(&events),
    }));

    // TTY frame never calls the GUI host even when make-pointer-invisible is t.
    let tty_id = ev
        .frame_manager_mut()
        .create_frame("tty-ptr-host", 80, 24, buf);
    ev.frame_manager_mut().select_frame(tty_id);
    ev.set_variable("make-pointer-invisible", Value::T);
    ev.make_selected_frame_pointer_invisible();
    ev.note_mouse_move_for_frame(Some(tty_id), 1, 2);
    assert!(events.lock().unwrap().is_empty());

    // Graphical frame: nil make-pointer-invisible emits no host call.
    let gui_id = ev
        .frame_manager_mut()
        .create_frame("gui-ptr-host", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(gui_id)
        .expect("gui frame")
        .set_window_system(Some(Value::symbol("x")));
    ev.frame_manager_mut().select_frame(gui_id);

    ev.set_variable("make-pointer-invisible", Value::NIL);
    ev.make_selected_frame_pointer_invisible();
    assert!(events.lock().unwrap().is_empty());

    // Transition Visible -> Invisible notifies host exactly once even across
    // repeated self-inserts.
    ev.set_variable("make-pointer-invisible", Value::T);
    ev.make_selected_frame_pointer_invisible();
    ev.make_selected_frame_pointer_invisible();
    assert_eq!(*events.lock().unwrap(), vec![(gui_id, false)]);

    // Mouse movement restores visibility once even after make-pointer-invisible
    // is cleared; subsequent mouse moves do not emit duplicate host calls.
    ev.set_variable("make-pointer-invisible", Value::NIL);
    ev.note_mouse_move_for_frame(Some(gui_id), 10, 20);
    ev.note_mouse_move_for_frame(Some(gui_id), 12, 24);
    assert_eq!(
        *events.lock().unwrap(),
        vec![(gui_id, false), (gui_id, true)]
    );
}

#[test]
fn deleted_internal_parent_window_preserves_params_keeps_frame_alive_and_reclaims_when_dropped() {
    let (mut ev, buf) = fresh();
    let base_frames = ev.frame_manager().deleted_frames.len();
    let base_windows = ev.frame_manager().deleted_windows.len();
    let base_params = ev.frame_manager().deleted_window_parameters.len();

    let id = ev
        .frame_manager_mut()
        .create_frame("internal-parent-dead", 80, 24, buf);
    let frame = Value::make_frame(id.0);
    ev.set_variable("tmp-f", frame);
    ev.frame_manager_mut().select_frame(id);

    let sel_wid = root_window(&ev, id);
    let _other_wid = ev
        .frame_manager_mut()
        .split_window(
            id,
            sel_wid,
            crate::window::SplitDirection::Vertical,
            buf,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split fixture window");
    let parent_wid = ev
        .frame_manager()
        .get(id)
        .expect("live frame")
        .tree()
        .parent_of(sel_wid)
        .expect("split creates an internal parent window");
    assert!(
        !ev.frame_manager()
            .get(id)
            .expect("live frame")
            .find_window(parent_wid)
            .expect("internal parent window")
            .is_leaf(),
        "parent window must be an internal (non-leaf) combination window"
    );

    let parent_val = Value::make_window(parent_wid.0);
    let param_val = Value::cons(Value::symbol("bar"), Value::fixnum(42));
    ev.frame_manager_mut()
        .set_window_parameter(parent_wid, Value::symbol("foo"), param_val);
    ev.set_variable("held-parent", parent_val);

    assert_eq!(
        ev.eval_str("(delete-frame tmp-f)").expect("delete-frame"),
        Value::NIL
    );
    // Drop every reference to the frame and its leaves; keep only the internal parent.
    ev.set_variable("tmp-f", Value::NIL);

    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    // Holding the deleted internal parent preserves its window parameter and keeps
    // its owning deleted frame alive across GC (GNU `mark_window` marks `w->frame`).
    assert_eq!(
        ev.eval_str("(window-parameter held-parent 'foo)")
            .expect("window-parameter on dead internal parent"),
        param_val
    );
    assert_eq!(
        Value::registered_window(parent_wid.0),
        Some(parent_val),
        "rooted internal parent window must stay registered"
    );
    assert_eq!(
        Value::registered_frame(id.0),
        Some(frame),
        "deleted internal parent must keep its owning frame alive across GC"
    );
    assert!(ev.frame_manager().deleted_frames.contains_key(&id));
    assert!(ev.frame_manager().deleted_windows.contains_key(&parent_wid));

    // Dropping the internal parent must allow both the internal parent and its
    // deleted frame to be fully reclaimed back to baseline.
    ev.set_variable("held-parent", Value::NIL);
    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    assert!(
        Value::registered_window(parent_wid.0).is_none(),
        "dropped internal parent window must not pin window_registry"
    );
    assert!(
        Value::registered_frame(id.0).is_none(),
        "deleted frame must be reclaimed once its internal parent is dropped"
    );
    assert_eq!(ev.frame_manager().deleted_frames.len(), base_frames);
    assert_eq!(ev.frame_manager().deleted_windows.len(), base_windows);
    assert_eq!(
        ev.frame_manager().deleted_window_parameters.len(),
        base_params
    );
}

#[test]
fn reached_dead_frame_reclaims_unreached_internal_parent_window() {
    let (mut ev, buf) = fresh();
    let id = ev
        .frame_manager_mut()
        .create_frame("internal-parent-unreached", 80, 24, buf);
    let frame = Value::make_frame(id.0);
    ev.set_variable("held-f", frame);
    ev.frame_manager_mut().select_frame(id);

    let sel_wid = root_window(&ev, id);
    let _other_wid = ev
        .frame_manager_mut()
        .split_window(
            id,
            sel_wid,
            crate::window::SplitDirection::Vertical,
            buf,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split fixture window");
    let parent_wid = ev
        .frame_manager()
        .get(id)
        .expect("live frame")
        .tree()
        .parent_of(sel_wid)
        .expect("split creates an internal parent window");
    let parent_val = Value::make_window(parent_wid.0);
    assert_eq!(Value::registered_window(parent_wid.0), Some(parent_val));

    assert_eq!(
        ev.eval_str("(delete-frame held-f)").expect("delete-frame"),
        Value::NIL
    );
    ev.eval_str("(garbage-collect)").expect("garbage-collect");

    // `held-f` stays alive, while the unreached materialized internal parent is reclaimed.
    assert_eq!(Value::registered_frame(id.0), Some(frame));
    assert!(
        Value::registered_window(parent_wid.0).is_none(),
        "unreached internal parent window of a reached dead frame must be reclaimed"
    );
    assert!(!ev.frame_manager().deleted_windows.contains_key(&parent_wid));
    assert!(
        !ev.frame_manager()
            .deleted_window_parameters
            .contains_key(&parent_wid)
    );
}

#[test]
fn automatic_major_gc_reclaims_unreferenced_deleted_frames_and_refreshes_mid_mark_params() {
    let (mut ev, buf) = fresh();
    // Bootstrap past the first partition cycle.
    ev.eval_str("(setq frame-auto-boot (cons 1 2))")
        .expect("bootstrap root");
    let alloc_garbage = || {
        let mut list = Value::NIL;
        for i in 0..64 {
            list = Value::cons(Value::fixnum(i), list);
        }
        list
    };
    // SAFETY: test owns this Context exclusively on its thread.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        let _ = alloc_garbage();
        ev.gc_safe_point();
    }

    // 1. Orphan deleted frame + materialized window: no Lisp roots.
    let orphan_id = ev
        .frame_manager_mut()
        .create_frame("auto-gc-orphan-frame", 80, 24, buf);
    let orphan_frame = Value::make_frame(orphan_id.0);
    let orphan_wid = root_window(&ev, orphan_id);
    let _orphan_win = Value::make_window(orphan_wid.0);
    ev.set_variable("tmp-orphan-frame", orphan_frame);
    assert_eq!(
        ev.eval_str("(delete-frame tmp-orphan-frame)")
            .expect("delete orphan frame"),
        Value::NIL
    );
    ev.set_variable("tmp-orphan-frame", Value::NIL);

    // 2. Referenced deleted frame + materialized window: survives automatic GC
    //    and retains a window parameter written mid-concurrent-mark.
    let held_id = ev
        .frame_manager_mut()
        .create_frame("auto-gc-held-frame", 80, 24, buf);
    let held_frame = Value::make_frame(held_id.0);
    let held_wid = root_window(&ev, held_id);
    let held_win = Value::make_window(held_wid.0);
    let initial_param = Value::cons(Value::symbol("init"), Value::fixnum(1));
    ev.frame_manager_mut()
        .set_window_parameter(held_wid, Value::symbol("auto-tag"), initial_param);
    ev.set_variable("held-auto-frame", held_frame);
    ev.set_variable("held-auto-win", held_win);
    assert_eq!(
        ev.eval_str("(delete-frame held-auto-frame)")
            .expect("delete held frame"),
        Value::NIL
    );

    // 3. Deleted frame whose window is `old_selected_window` (no Lisp root):
    //    GNU `staticpro(&Vold_selected_window)` keeps it rooted until
    //    `old_selected_window` moves on.
    let old_sel_frame_id =
        ev.frame_manager_mut()
            .create_frame("auto-gc-old-sel-frame", 80, 24, buf);
    let old_sel_frame = Value::make_frame(old_sel_frame_id.0);
    let old_sel_wid = root_window(&ev, old_sel_frame_id);
    let old_sel_param = Value::cons(Value::symbol("old-sel"), Value::fixnum(7));
    ev.frame_manager_mut().set_window_parameter(
        old_sel_wid,
        Value::symbol("old-sel-tag"),
        old_sel_param,
    );
    ev.set_variable("tmp-old-sel-frame", old_sel_frame);
    assert_eq!(
        ev.eval_str("(delete-frame tmp-old-sel-frame)")
            .expect("delete old-sel frame"),
        Value::NIL
    );
    ev.set_variable("tmp-old-sel-frame", Value::NIL);
    ev.frame_manager_mut().old_selected_window = Some(old_sel_wid);

    assert!(ev.frame_manager().deleted_frames.contains_key(&orphan_id));
    assert!(ev.frame_manager().deleted_windows.contains_key(&orphan_wid));
    assert!(ev.frame_manager().deleted_frames.contains_key(&held_id));
    assert!(
        ev.frame_manager()
            .deleted_frames
            .contains_key(&old_sel_frame_id)
    );

    // Drive automatic GC cycles (without calling `garbage-collect`) until a
    // natural major cycle completes.
    // SAFETY: test owns this Context exclusively on its thread.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1024);
    let mut updated_mid_mark = false;
    let start_gcs = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() < start_gcs + 70 && std::time::Instant::now() < deadline {
        let _ = alloc_garbage();
        ev.gc_safe_point();
        if ev.tagged_heap().concurrent_mark_running() && !updated_mid_mark {
            // Mutate a window parameter on the referenced deleted window while
            // the concurrent mark is running; the value must survive termination.
            ev.eval_str(
                r#"(progn
                     (set-window-parameter held-auto-win 'mid-mark (cons 'fresh 99))
                     (setq mid-mark-weak (make-hash-table :test 'eq :weakness 'key))
                     (puthash (window-parameter held-auto-win 'mid-mark) t mid-mark-weak))"#,
            )
            .expect("mid-mark window-parameter mutation");
            updated_mid_mark = true;
        }
        if !ev.frame_manager().deleted_frames.contains_key(&orphan_id) && updated_mid_mark {
            break;
        }
    }

    assert!(
        updated_mid_mark,
        "test must observe an in-flight concurrent major mark"
    );
    assert!(
        !ev.frame_manager().deleted_frames.contains_key(&orphan_id),
        "automatic major GC must reclaim unreferenced deleted frame tombstones"
    );
    assert!(
        !ev.frame_manager().deleted_windows.contains_key(&orphan_wid),
        "automatic major GC must reclaim unreferenced deleted frame windows"
    );
    assert!(
        Value::registered_frame(orphan_id.0).is_none(),
        "automatic major GC must clear orphan frame from frame_registry"
    );
    assert!(
        Value::registered_window(orphan_wid.0).is_none(),
        "automatic major GC must clear orphan window from window_registry"
    );
    assert!(
        ev.tagged_heap().explicit_ephemeron_arm_is_clear(),
        "automatic major GC settlement must leave heap ephemeron arm clear"
    );
    assert!(ev.frame_manager().deleted_frames.contains_key(&held_id));
    assert_eq!(Value::registered_frame(held_id.0), Some(held_frame));
    assert_eq!(Value::registered_window(held_wid.0), Some(held_win));
    assert_eq!(
        ev.eval_str("(window-parameter held-auto-win 'auto-tag)")
            .expect("initial param survives"),
        initial_param
    );
    assert_eq!(
        ev.eval_str("(cdr (window-parameter held-auto-win 'mid-mark))")
            .expect("mid-mark param survives"),
        Value::fixnum(99)
    );
    let weak = ev.eval_str("mid-mark-weak").expect("mid-mark weak table");
    let count = weak
        .with_hash_table_mut(|ht| ht.data.len())
        .expect("mid-mark weak hash table");
    assert_eq!(count, 1, "mid-mark param object stayed marked");

    // `old_selected_window` kept its deleted frame and window parameters rooted.
    assert!(
        ev.frame_manager()
            .deleted_frames
            .contains_key(&old_sel_frame_id)
    );
    assert_eq!(
        ev.eval_str("(cdr (window-parameter (old-selected-window) 'old-sel-tag))")
            .expect("old-selected-window param must remain live"),
        Value::fixnum(7)
    );
    // Once `old_selected_window` moves on, GC reclaims the deleted frame.
    ev.frame_manager_mut().old_selected_window = None;
    ev.eval_str("(garbage-collect)")
        .expect("explicit GC after clearing old_selected_window");
    assert!(
        !ev.frame_manager()
            .deleted_frames
            .contains_key(&old_sel_frame_id)
    );
    assert!(
        !ev.frame_manager()
            .deleted_windows
            .contains_key(&old_sel_wid)
    );
}
