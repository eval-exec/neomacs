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
    let framep = builtin_framep(&mut ev, vec![frame]).expect("framep");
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
    let framep = builtin_framep(&mut ev, vec![frame]).expect("framep");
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
        builtin_framep(&mut ev, vec![frame]).expect("framep"),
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
        builtin_framep(&mut ev, vec![frame]).expect("framep"),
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
