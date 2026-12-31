use crate::emacs_core::window_cmds::SplitWindowSide;
use crate::face::{FontSlant, FontWeight, FontWidth};
pub use crate::test_utils::window_cmds_host::{
    RecordingDisplayHost, remapped_mono_font_metrics, resolved_frame_font,
};
use crate::window::DisplayFrameTestExt;
use crate::window::display::WindowDisplayContextExt;
use crate::window::{DisplayFrameExt, DisplayFrameManagerCrateExt, DisplayFrameManagerExt};
use crate::window::{FrameFullscreen, FrameParam};
use neomacs_display_protocol::{WindowEdgeOffset, WindowPlacement};
use neovm_edit::buffer::{EmacsBytePos, LispCharPos1};
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::{FontPxProbeResult, GuiFrameHostSize};
use neovm_eval::emacs_core::print::format_eval_result;
use neovm_value::display_vocab::WindowSystemKind;
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;
use std::cell::Cell;
use std::fs;
use std::rc::Rc;

#[cfg(test)]
#[path = "core_hook_defaults_test.rs"]
mod core_hook_defaults;

#[path = "body_geometry_test.rs"]
mod body_geometry_test;
#[path = "font_host_route_test.rs"]
mod font_host_route_test;
#[path = "frame_host_route_test.rs"]
mod frame_host_route_test;
#[path = "frame_position_test.rs"]
mod frame_position_test;
#[path = "frame_resize_test.rs"]
mod frame_resize_test;
#[path = "image_host_route_test.rs"]
mod image_host_route_test;
#[path = "popup_host_route_test.rs"]
mod popup_host_route_test;

#[path = "initial_gui_lifecycle_test.rs"]
mod initial_gui_lifecycle_test;
#[path = "neo_host_class7_test.rs"]
mod neo_host_class7_test;
#[path = "platform_host_route_test.rs"]
mod platform_host_route_test;
#[cfg(feature = "xwidgets")]
#[path = "xwidget_host_route_test.rs"]
mod xwidget_host_route_test;

#[test]
fn gui_frame_position_requests_move_the_native_window() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    let host = RecordingDisplayHost::new();
    let positions = host.positions.clone();
    ev.set_display_host(Box::new(host));
    let results = ev.eval_str_each(
        "(set-frame-position nil 0 0) \
         (set-frame-size-and-position-pixelwise nil 400 300 120 80) \
         (modify-frame-parameters nil '((left . 10) (top . 20))) \
         (modify-frame-parameters nil '((left . 30))) \
         (modify-frame-parameters nil '((top . 50))) \
         (set-frame-position nil -10 40) \
         (modify-frame-parameters nil '((top . 60))) \
         (modify-frame-parameters nil '((left . (- 0)))) \
         (modify-frame-parameters nil '((left . (+ -30)) (top . (- 5)))) \
         (modify-frame-parameters nil '((left . 0.5) (top . 5)))",
    );
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    // `modify-frame-parameters` leaves an omitted axis as `Keep` so the native
    // window owner preserves its live coordinate (including any in-flight
    // far-edge placement) without racing against asynchronous `WindowMoved`
    // reports.
    let keep = WindowEdgeOffset::Keep;
    let near = WindowEdgeOffset::Near;
    let far = WindowEdgeOffset::Far;
    let expected: Vec<_> = [
        (near(0), near(0)),
        (near(120), near(80)),
        (near(10), near(20)),
        (near(30), keep),
        (keep, near(50)),
        (far(-10), near(40)),
        (keep, near(60)),
        (far(0), keep),
        (near(-30), far(-5)),
    ]
    .into_iter()
    .map(|(left, top)| (root, WindowPlacement { left, top }))
    .collect();
    // The proportional position needs the workarea and moves nothing.
    assert_eq!(*positions.borrow(), expected);

    // An older `WindowMoved` arriving after a far-edge request still cannot
    // overwrite that untouched axis when a follow-up single-axis move runs,
    // because the follow-up emits `Keep` on the untouched axis.
    positions.borrow_mut().clear();
    ev.frame_manager_mut()
        .get_mut(root)
        .expect("root frame")
        .record_position(Some(200), Some(620));
    let results = ev.eval_str_each(
        "(modify-frame-parameters nil '((left . 140))) \
         (modify-frame-parameters nil '((top . -100))) \
         (modify-frame-parameters nil '((left . 180)))",
    );
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    let expected_partial: Vec<_> = [(near(140), keep), (keep, far(-100)), (near(180), keep)]
        .into_iter()
        .map(|(left, top)| (root, WindowPlacement { left, top }))
        .collect();
    assert_eq!(*positions.borrow(), expected_partial);
}

#[test]
fn alpha_lower_limit_variable_projects_without_replaying_alpha_policy() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let host = RecordingDisplayHost::new();
    let operations = host.alpha_operations.clone();
    let observer = host.clone();
    ev.set_display_host(Box::new(host));
    // The display reads the World cell when it applies alpha (GNU reads the
    // variable inside x_set_frame_alpha). Every binding change, unwind
    // restoration and aliased store leaves the cell at the variable's value;
    // none of them replays an alpha policy.
    assert_eq!(observer.alpha_limit(), Some(0.2), "published at attach");
    let cases: [(&str, f32); 4] = [
        ("(setq frame-alpha-lower-limit 30)", 0.3),
        (
            "(let ((frame-alpha-lower-limit 60)) (setq frame-alpha-lower-limit 70))",
            0.3,
        ),
        (
            "(defvaralias 'alpha-limit-alias 'frame-alpha-lower-limit)",
            0.3,
        ),
        ("(set 'alpha-limit-alias 40)", 0.4),
    ];
    for (form, expected) in cases {
        let result = ev.eval_str(form);
        assert!(result.is_ok(), "{form}: {result:?}");
        assert_eq!(observer.alpha_limit(), Some(expected), "{form}");
    }
    assert!(operations.borrow().is_empty());
}

#[test]
fn accepted_root_and_child_alpha_operations_survive_numeric_then_nil_without_layout() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    let host = RecordingDisplayHost::new();
    let operations = host.alpha_operations.clone();
    ev.set_display_host(Box::new(host));
    let values = ev.eval_str_each("(let* ((root (selected-frame)) (child (x-create-frame (list (cons 'parent-frame root))))) (modify-frame-parameters root '((alpha . 50))) (modify-frame-parameters root '((alpha . nil))) (modify-frame-parameters child '((alpha . 50))) (modify-frame-parameters child '((alpha . nil))) (list (frame-parameter root 'alpha) (frame-parameter child 'alpha)))");
    assert_eq!(format_eval_result(&values[0]), "OK (nil nil)");
    let operations = operations.borrow();
    assert_eq!(operations.len(), 5); // child creation, then both accepted setters per frame
    assert_eq!(operations[1].0, root);
    assert_eq!(operations[1].1, [0.5; 2]);
    assert_eq!(operations[2].1, [-1.0; 2]);
    assert_ne!(operations[3].0, root);
    assert_eq!(operations[3].1, [0.5; 2]);
    assert_eq!(operations[4].1, [-1.0; 2]);
}

#[test]
fn x_create_frame_returns_the_realized_frame_when_alpha_sync_fails() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let host = RecordingDisplayHost {
        fail_alpha_sync: true,
        ..RecordingDisplayHost::new()
    };
    let realized = host.realized.clone();
    let operations = host.alpha_operations.clone();
    ev.set_display_host(Box::new(host));
    let result = ev.eval_str_each(
        "(let ((frame (x-create-frame '((alpha . 50))))) (list (and (framep frame) t) (and (frame-live-p frame) t) (and (memq frame (frame-list)) t)))",
    );
    assert_eq!(format_eval_result(&result[0]), "OK (t t t)");
    assert_eq!(realized.borrow().len(), 1);
    assert_eq!(operations.borrow().len(), 1);
}

#[test]
fn x_create_frame_resolves_alpha_defaults_and_explicit_nil() {
    for (parameter, value, explicit, expected, background) in [
        ("alpha", "50", "nil", [0.5, 0.5], 1.0),
        ("alpha", "(80 . 40)", "nil", [0.8, 0.4], 1.0),
        ("alpha-background", "50", "nil", [-1.0, -1.0], 0.5),
        ("alpha", "50", "'((alpha . nil))", [-1.0, -1.0], 1.0),
        ("alpha", "invalid", "'((alpha . nil))", [-1.0, -1.0], 1.0),
        (
            "alpha-background",
            "invalid",
            "'((alpha-background . nil))",
            [-1.0, -1.0],
            1.0,
        ),
        (
            "alpha-background",
            "50",
            "'((alpha-background . nil))",
            [-1.0, -1.0],
            1.0,
        ),
    ] {
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        let buf = ev.edit.buffers.create_buffer("*scratch*");
        ev.edit.buffers.set_current(buf);
        ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
        ev.set_display_host(Box::new(RecordingDisplayHost::new()));
        let src = format!(
            "(let ((default-frame-alist '(({parameter} . {value})))) (x-create-frame {explicit}))"
        );
        let result = ev.eval_str_each(&src);
        let frame_value = result[0].as_ref().expect("valid inherited/default alpha");
        let id = crate::window::FrameId(frame_value.as_frame_id().expect("created frame"));
        let frame = ev.frame_manager().get(id).unwrap();
        assert_eq!(frame.frame_alpha, expected, "{src}");
        assert_eq!(frame.background_alpha, background, "{src}");
    }
    for parameter in ["alpha", "alpha-background"] {
        let out = eval_with_gui_frame(&format!(
            "(let ((default-frame-alist '(({parameter} . invalid)))) (condition-case err (x-create-frame nil) (error (car err))))"
        ));
        assert_eq!(out, vec!["OK wrong-type-argument"], "{parameter}");
    }
}

#[test]
fn frame_scale_factor_reads_the_selected_frames_presented_device_scale() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = super::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .device_scale_factor = 1.75;

    let value =
        crate::emacs_core::frame::builtin_frame_scale_factor(&mut eval, &[]).expect("scale factor");

    assert_eq!(value, Value::make_float(1.75));
}

/// Evaluate all forms with a fresh evaluator that has a frame+window set up.
/// Harness-bound wrapper over the shared upper-layer helper (one home:
/// display test_utils); display tests keep their unit-runtime Context.
fn eval_with_frame(src: &str) -> Vec<String> {
    crate::test_utils::window_cmds_upper_layer_helpers::eval_with_frame(
        || Context::new(crate::test_utils::unit_runtime()),
        src,
    )
}

fn eval_one_with_frame(src: &str) -> String {
    crate::test_utils::window_cmds_upper_layer_helpers::eval_one_with_frame(
        || Context::new(crate::test_utils::unit_runtime()),
        src,
    )
}

fn eval_with_gui_frame(src: &str) -> Vec<String> {
    crate::test_utils::window_cmds_upper_layer_helpers::eval_with_gui_frame(
        || Context::new(crate::test_utils::unit_runtime()),
        src,
    )
}

fn publish_selected_gui_window_regions(
    ev: &mut Context,
    fid: crate::window::FrameId,
    presentation: u64,
    regions: crate::window::PresentedWindowRegions,
) {
    let window_id = ev.frame_manager().get(fid).expect("frame").selected_window;
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .prepare_and_activate_display_presentation_for_test(
            crate::window::geometry::PresentationId::new(presentation),
            vec![crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                regions,
                regions_materialized: true,
                ..Default::default()
            }],
        )
        .expect("presented GUI geometry");
}

#[test]
fn active_minibuffer_window_tracks_live_minibuffer_state() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.frame_manager_mut().create_frame("F1", 800, 600, buf);

    let (ef_frames, mut ef_buffers) = ev.frame_manager_and_buffer_view_mut();
    super::ensure_selected_frame_id_in_state(ef_frames, &mut ef_buffers);
    // `read-from-minibuffer` at depth 1 edits the pool's ` *Minibuf-1*`.
    let depth_one = ev
        .edit
        .buffers
        .acquire_minibuffer(neovm_edit::buffer::MinibufferDepth::new(1))
        .minibuffer()
        .buffer();
    ev.activate_minibuffer_window_for_buffer(depth_one, LispString::from_utf8("M-x "), None)
        .expect("active minibuffer state");

    let minibuffer_window = super::builtin_minibuffer_window(&mut ev, &[]).unwrap();
    let active_minibuffer_window = super::builtin_active_minibuffer_window(&mut ev, &[]).unwrap();
    assert_eq!(active_minibuffer_window, minibuffer_window);
    assert!(!active_minibuffer_window.is_nil());
}

// -- Window queries --

#[test]
fn selected_window_returns_window_handle() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(selected-window)");
    assert!(
        r.starts_with("OK #<window "),
        "expected window handle, got: {r}"
    );
}

#[test]
fn selected_window_bootstraps_initial_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each("(window-live-p (selected-window))")
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK t");
}

#[test]
fn frame_selected_window_arity_and_designators() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(windowp (frame-selected-window))
         (windowp (frame-selected-window nil))
         (windowp (frame-selected-window (selected-frame)))
         (condition-case err (frame-selected-window \"x\") (error err))
         (condition-case err (frame-selected-window 999999) (error err))
         (condition-case err (frame-selected-window nil nil) (error (car err)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK t");
    assert_eq!(out[1], "OK t");
    assert_eq!(out[2], "OK t");
    assert_eq!(out[3], "OK (wrong-type-argument frame-live-p \"x\")");
    assert_eq!(out[4], "OK (wrong-type-argument frame-live-p 999999)");
    assert_eq!(out[5], "OK wrong-number-of-arguments");
}

#[test]
fn minibuffer_window_frame_first_window_and_window_minibuffer_p_semantics() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
        "(window-minibuffer-p)
         (windowp (minibuffer-window))
         (windowp (minibuffer-window (selected-frame)))
         (window-minibuffer-p (minibuffer-window))
         (eq (frame-first-window) (selected-window))
         (eq (frame-first-window (selected-window)) (selected-window))
         (eq (frame-first-window (minibuffer-window)) (selected-window))
         (eq (minibuffer-window) (car (nthcdr (1- (length (window-list nil t))) (window-list nil t))))
         (condition-case err (minibuffer-window 999999) (error err))
         (condition-case err (window-minibuffer-p 999999) (error err))
         (condition-case err (frame-first-window 999999) (error err))
         (condition-case err (minibuffer-window (selected-window)) (error (car err)))
         (condition-case err (window-minibuffer-p nil nil) (error (car err)))
         (condition-case err (frame-first-window nil nil) (error (car err)))",
    )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK nil");
    assert_eq!(out[1], "OK t");
    assert_eq!(out[2], "OK t");
    assert_eq!(out[3], "OK t");
    assert_eq!(out[4], "OK t");
    assert_eq!(out[5], "OK t");
    assert_eq!(out[6], "OK t");
    assert_eq!(out[7], "OK t");
    assert_eq!(out[8], "OK (wrong-type-argument frame-live-p 999999)");
    assert_eq!(out[9], "OK (wrong-type-argument window-valid-p 999999)");
    assert_eq!(out[10], "OK (wrong-type-argument frame-live-p 999999)");
    assert_eq!(out[11], "OK wrong-type-argument");
    assert_eq!(out[12], "OK wrong-number-of-arguments");
    assert_eq!(out[13], "OK wrong-number-of-arguments");
}

#[test]
fn window_at_matches_batch_coordinate_and_error_semantics() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(windowp (window-at 0 0))
         (windowp (window-at 79 0))
         (null (window-at 80 0))
         (windowp (window-at 0 23))
         (let ((w (window-at 0 24))) (and w (window-minibuffer-p w)))
         (null (window-at 0 25))
         (null (window-at -1 0))
         (null (window-at 0 -1))
         (condition-case err (window-at 79.9 0) (error err))
         (condition-case err (window-at 80.0 0) (error err))
         (condition-case err (window-at 0 24.1) (error err))
         (condition-case err (window-at 'foo 0) (error err))
         (condition-case err (window-at 0 'foo) (error err))
         (condition-case err (window-at 0 0 999999) (error err))
         (condition-case err (window-at 0) (error (car err)))
         (condition-case err (window-at 0 0 nil nil) (error (car err)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK t");
    assert_eq!(out[1], "OK t");
    assert_eq!(out[2], "OK t");
    assert_eq!(out[3], "OK t");
    assert_eq!(out[4], "OK t");
    assert_eq!(out[5], "OK t");
    assert_eq!(out[6], "OK t");
    assert_eq!(out[7], "OK t");
    assert_eq!(out[8], "OK (wrong-type-argument integerp 79.9)");
    assert_eq!(out[9], "OK (wrong-type-argument integerp 80.0)");
    assert_eq!(out[10], "OK (wrong-type-argument integerp 24.1)");
    assert_eq!(out[11], "OK (wrong-type-argument integerp foo)");
    assert_eq!(out[12], "OK (wrong-type-argument integerp foo)");
    assert_eq!(out[13], "OK (wrong-type-argument frame-live-p 999999)");
    assert_eq!(out[14], "OK wrong-number-of-arguments");
    assert_eq!(out[15], "OK wrong-number-of-arguments");
}

#[test]
fn window_frame_arity_and_designators() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(framep (window-frame))
         (framep (window-frame nil))
         (framep (window-frame (selected-window)))
         (condition-case err (window-frame \"x\") (error err))
         (condition-case err (window-frame 999999) (error err))
         (condition-case err (window-frame nil nil) (error (car err)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK t");
    assert_eq!(out[1], "OK t");
    assert_eq!(out[2], "OK t");
    assert_eq!(out[3], "OK (wrong-type-argument window-valid-p \"x\")");
    assert_eq!(out[4], "OK (wrong-type-argument window-valid-p 999999)");
    assert_eq!(out[5], "OK wrong-number-of-arguments");
}

#[test]
fn window_designators_bootstrap_nil_and_validate_invalid_window_handles() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(window-start nil)
         (window-point nil)
         (window-buffer nil)
         (condition-case err (window-start 999999) (error err))
         (condition-case err (window-buffer 999999) (error err))
         (condition-case err (set-window-start nil 1) (error err))
         (condition-case err (set-window-point nil 1) (error err))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK 1");
    assert_eq!(out[1], "OK 1");
    assert!(
        out[2].starts_with("OK #<buffer "),
        "unexpected value: {}",
        out[2]
    );
    assert_eq!(out[3], "OK (wrong-type-argument window-live-p 999999)");
    assert_eq!(out[4], "OK (wrong-type-argument windowp 999999)");
    assert_eq!(out[5], "OK 1");
    assert_eq!(out[6], "OK 1");
}

#[test]
fn windowp_true() {
    crate::test_utils::init_test_tracing();
    let r = eval_with_frame("(windowp (selected-window))");
    assert_eq!(r[0], "OK t");
}

#[test]
fn windowp_false() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(windowp 999999)");
    assert_eq!(r, "OK nil");
}

#[test]
fn window_live_p_true() {
    crate::test_utils::init_test_tracing();
    let r = eval_with_frame("(window-live-p (selected-window))");
    assert_eq!(r[0], "OK t");
}

#[test]
fn window_live_p_false_for_non_window() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(window-live-p 999999)");
    assert_eq!(r, "OK nil");
}

#[test]
fn window_start_default() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(window-start)");
    assert_eq!(r, "OK 1");
}

#[test]
fn window_point_default() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(window-point)");
    assert_eq!(r, "OK 1");
}

#[test]
fn selected_window_sync_prefers_live_current_buffer_point_before_resync() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut ev);
    let selected_wid = ev
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let buffer_id = ev
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(selected_wid))
        .and_then(|window| window.buffer_id())
        .expect("selected window buffer");

    ev.buffer_manager_mut()
        .replace_buffer_contents(buffer_id, "abc\ndef\n")
        .expect("replace selected buffer contents");
    ev.buffer_manager_mut()
        .goto_buffer_emacs_byte_pos(buffer_id, neovm_edit::buffer::EmacsBytePos::new(4))
        .expect("move selected buffer point");
    if let Some(crate::window::Window::Leaf { point, .. }) = ev
        .frame_manager_mut()
        .get_mut(frame_id)
        .and_then(|frame| frame.find_window_mut(selected_wid))
    {
        *point = LispCharPos1::ONE;
    }

    let pre_buffer_point = ev
        .buffer_manager()
        .get(buffer_id)
        .expect("selected buffer")
        .point_char_pos()
        .get()
        + 1;
    assert_eq!(pre_buffer_point, 5);

    let (rw_frames, mut rw_buffers) = ev.frame_manager_and_buffer_view_mut();
    crate::emacs_core::window_cmds::remember_selected_window_point_in_state(
        rw_frames,
        &mut rw_buffers,
        frame_id,
    );
    crate::emacs_core::window_cmds::select_selected_window_buffer(&mut ev, frame_id);

    let selected_point = ev
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(selected_wid))
        .and_then(|window| match window {
            crate::window::Window::Leaf { point, .. } => Some(*point),
            crate::window::Window::Internal { .. } => None,
        })
        .expect("selected window point");
    let buffer_point = ev
        .buffer_manager()
        .get(buffer_id)
        .expect("selected buffer")
        .point_char_pos()
        .get()
        + 1;

    assert_eq!(selected_point, LispCharPos1::from_one_based_usize(5));
    assert_eq!(buffer_point, 5);
}

#[test]
fn window_height_positive() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(window-total-height)");
    assert!(r.starts_with("OK "));
    let val: i64 = r.strip_prefix("OK ").unwrap().trim().parse().unwrap();
    assert!(val > 0, "window-total-height should be positive, got {val}");
}

#[test]
fn window_width_positive() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(window-body-width)");
    assert!(r.starts_with("OK "));
    let val: i64 = r.strip_prefix("OK ").unwrap().trim().parse().unwrap();
    assert!(val > 0, "window-body-width should be positive, got {val}");
}

#[test]
fn window_body_height_pixelwise() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(window-body-height nil t)");
    assert!(r.starts_with("OK "));
    let val: i64 = r.strip_prefix("OK ").unwrap().trim().parse().unwrap();
    // PIXELWISE=t returns pixel height of the root window body.  GNU frames
    // reserve the minibuffer line outside the root window, then exclude the
    // mode-line from the root window's text area.
    assert_eq!(val, 568);
}

#[test]
fn window_body_width_pixelwise() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(window-body-width nil t)");
    assert!(r.starts_with("OK "));
    let val: i64 = r.strip_prefix("OK ").unwrap().trim().parse().unwrap();
    // PIXELWISE=t returns pixel width (frame 800).
    assert_eq!(val, 800);
}

#[test]
fn window_body_width_remap_without_face_remapping_returns_columns() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(window-body-width nil 'remap)");
    assert_eq!(r, "OK 100");
}

#[test]
fn window_body_remap_uses_the_current_buffer_default_face_metrics() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval.edit.buffers.create_buffer("*remapped-window-body*");
    eval.edit.buffers.set_current(buffer);
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("F1", 800, 600, buffer);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingDisplayHost::with_resolved_frame_font(
        remapped_mono_font_metrics(),
    )));

    let value = eval
        .eval_str(
            "(progn
               (set (make-local-variable 'face-remapping-alist)
                    '((default (:height 2.0))))
               (list (window-body-width)
                     (window-body-width nil 'remap)
                     (window-body-height)
                     (window-body-height nil 'remap)))",
        )
        .expect("window body units");

    // Body = 800 px - 2x8 px fringes - the 16 px scroll-bar band, x_set_scroll_bar_default_width
    // (src/xfns.c:2393-2407), so 768 px: 96 columns at 8 px, 48 at the remapped 16 px.
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&value),
        "(96 48 35 17)"
    );
}

#[test]
fn window_body_remap_uses_the_current_buffers_face_remapping_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let displayed = eval.edit.buffers.create_buffer("*displayed-window-body*");
    eval.edit.buffers.set_current(displayed);
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("F1", 800, 600, displayed);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));

    // GNU's `window_body_width` reads the buffer-local
    // `Vface_remapping_alist` of the current buffer.  The WINDOW argument
    // supplies geometry; it does not switch buffers as a side effect.
    let query_buffer = eval.edit.buffers.create_buffer("*query-window-body*");
    eval.edit.buffers.set_current(query_buffer);
    eval.set_display_host(Box::new(RecordingDisplayHost::with_resolved_frame_font(
        remapped_mono_font_metrics(),
    )));

    let value = eval
        .eval_str(
            "(progn
               (set (make-local-variable 'face-remapping-alist)
                    '((default (:height 2.0))))
               (window-body-width nil 'remap))",
        )
        .expect("remapped width");

    assert_eq!(value, Value::fixnum(48));
}

#[test]
fn batch_window_body_width_excludes_margins() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame(
        "(progn
           (set-window-margins nil 3 2)
           (list (window-total-width) (window-body-width) (window-body-width nil t)))",
    );
    assert_eq!(r, "OK (100 95 760)");
}

#[test]
fn tty_text_width_keeps_the_separator_column() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 80, 24, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
    }
    let left = ev.frame_manager().get(fid).expect("frame").selected_window;
    let right = ev
        .frame_manager_mut()
        .split_window(
            fid,
            left,
            crate::window::SplitDirection::Horizontal,
            buf,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split");
    let row = |ev: &mut Context, wid: crate::window::WindowId| {
        let window = Value::make_window(wid.0);
        let body = super::builtin_window_body_width(ev, &[window, Value::NIL]).expect("body");
        let text = super::builtin_window_text_width(ev, &[window, Value::NIL]).expect("text");
        let body_px = super::builtin_window_body_width(ev, &[window, Value::T]).expect("body px");
        let text_px = super::builtin_window_text_width(ev, &[window, Value::T]).expect("text px");
        let total = super::builtin_window_total_width(ev, &[window]).expect("total");
        let bar_w = super::builtin_window_scroll_bar_width(ev, &[window]).expect("bar width");
        let bar_h = super::builtin_window_scroll_bar_height(ev, &[window]).expect("bar height");
        (body, text, body_px, text_px, total, bar_w, bar_h)
    };
    let left_row = row(&mut ev, left);
    let right_row = row(&mut ev, right);
    assert_eq!(
        (
            left_row.0,
            left_row.1,
            left_row.2,
            left_row.3,
            left_row.4,
            right_row.0,
            right_row.1,
            left_row.5,
            left_row.6,
        ),
        (
            Value::fixnum(39),
            Value::fixnum(40),
            Value::fixnum(39),
            Value::fixnum(40),
            Value::fixnum(40),
            Value::fixnum(40),
            Value::fixnum(40),
            Value::fixnum(0),
            Value::fixnum(0),
        )
    );
}

#[test]
fn window_scroll_bar_dimensions_ignore_publication() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    ev.eval_str("(set-window-scroll-bars nil 13 'left 9 'bottom t)")
        .expect("set scroll bars");
    publish_selected_gui_window_regions(
        &mut ev,
        fid,
        1,
        crate::window::PresentedWindowRegions {
            outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
            text_body: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 700.0, 500.0),
            left_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                0.0, 0.0, 30.0, 500.0,
            )),
            horizontal_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                0.0, 560.0, 800.0, 4.0,
            )),
            ..Default::default()
        },
    );
    assert_eq!(
        ev.eval_str(
            "(list (window-scroll-bar-width) (window-scroll-bar-height) (window-body-width nil t))"
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("live scroll bars"),
        "(13 9 771)"
    );
}

#[test]
fn gui_window_body_geometry_excludes_fringes_and_margins() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
    }

    assert_eq!(
        super::builtin_set_window_margins(
            &mut ev,
            &[Value::NIL, Value::fixnum(1), Value::fixnum(2)]
        )
        .expect("set-window-margins"),
        Value::T
    );
    assert_eq!(
        super::builtin_set_window_fringes(
            &mut ev,
            &[Value::NIL, Value::fixnum(8), Value::fixnum(12)]
        )
        .expect("set-window-fringes"),
        Value::T
    );
    let window_id = ev.frame_manager().get(fid).expect("frame").selected_window;
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .prepare_and_activate_display_presentation_for_test(
            crate::window::geometry::PresentationId::new(1),
            vec![crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                regions: crate::window::PresentedWindowRegions {
                    outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
                    text_body: neomacs_display_protocol::types::Rect::new(16.0, 0.0, 748.0, 568.0),
                    left_margin_columns: 1,
                    right_margin_columns: 2,
                    left_margin: Some(neomacs_display_protocol::types::Rect::new(
                        0.0, 0.0, 8.0, 568.0,
                    )),
                    right_margin: Some(neomacs_display_protocol::types::Rect::new(
                        764.0, 0.0, 16.0, 568.0,
                    )),
                    left_fringe: Some(neomacs_display_protocol::types::Rect::new(
                        8.0, 0.0, 8.0, 568.0,
                    )),
                    right_fringe: Some(neomacs_display_protocol::types::Rect::new(
                        780.0, 0.0, 12.0, 568.0,
                    )),
                    right_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                        792.0, 0.0, 8.0, 568.0,
                    )),
                    mode_line: Some(neomacs_display_protocol::types::Rect::new(
                        0.0, 568.0, 800.0, 16.0,
                    )),
                    ..Default::default()
                },
                regions_materialized: true,
                ..Default::default()
            }],
        )
        .expect("presented GUI geometry");
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &vec![Value::NIL, Value::T])
            .expect("window-body-width"),
        // The publication above says 748 and an 8 px scroll bar. The live
        // window still has the 16 px frame default:
        // 800 - 16 scroll - 8 - 12 fringes - (1+2)*8 margins = 740.
        Value::fixnum(740)
    );
    assert_eq!(
        super::builtin_window_text_width(&mut ev, &[Value::NIL, Value::T])
            .expect("window-text-width"),
        Value::fixnum(740)
    );
    assert_eq!(
        super::builtin_window_scroll_bar_width(&mut ev, &[Value::NIL])
            .expect("window-scroll-bar-width"),
        Value::fixnum(16),
        "the published 8 px scroll bar must not replace the live area"
    );
    // `window-edges' is lisp/window.el:3839 and has no Rust subr any more
    // (DIVERGENCES.md 154).  Its BODY/PIXELWISE right edge is
    // `left-body + (window-body-width W t)' and its bottom is
    // `top-body + (window-body-height W t)', so the two numbers it would have
    // added come from these C primitives; the width is asserted above.
    assert_eq!(
        super::builtin_window_body_height(&mut ev, &vec![Value::NIL, Value::T])
            .expect("window-body-height"),
        Value::fixnum(568)
    );
    assert_eq!(
        super::builtin_window_fringes(&mut ev, &vec![Value::NIL]).expect("window-fringes"),
        Value::list(vec![
            Value::fixnum(8),
            Value::fixnum(12),
            Value::NIL,
            Value::NIL,
        ])
    );
    assert_eq!(
        super::builtin_window_margins(&mut ev, &vec![Value::NIL]).expect("window-margins"),
        Value::cons(Value::fixnum(1), Value::fixnum(2))
    );
}

#[test]
fn gui_window_fringes_and_margins_read_new_values_before_redisplay() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    super::builtin_set_window_margins(&mut ev, &[Value::NIL, Value::fixnum(8), Value::fixnum(8)])
        .expect("initial margins");
    publish_selected_gui_window_regions(
        &mut ev,
        fid,
        1,
        crate::window::PresentedWindowRegions {
            outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
            text_body: neomacs_display_protocol::types::Rect::new(72.0, 0.0, 656.0, 568.0),
            left_margin_columns: 8,
            right_margin_columns: 8,
            left_fringe: Some(neomacs_display_protocol::types::Rect::new(
                0.0, 0.0, 8.0, 568.0,
            )),
            right_fringe: Some(neomacs_display_protocol::types::Rect::new(
                784.0, 0.0, 8.0, 568.0,
            )),
            ..Default::default()
        },
    );

    super::builtin_set_window_fringes(
        &mut ev,
        &[Value::NIL, Value::fixnum(123), Value::fixnum(45), Value::T],
    )
    .expect("set fringes");
    super::builtin_set_window_margins(&mut ev, &[Value::NIL, Value::fixnum(0), Value::fixnum(3)])
        .expect("set margins");

    // GNU reads the window's own fields, so no redisplay is needed.
    assert_eq!(
        super::builtin_window_fringes(&mut ev, &vec![Value::NIL]).expect("window-fringes"),
        Value::list(vec![
            Value::fixnum(123),
            Value::fixnum(45),
            Value::T,
            Value::NIL,
        ])
    );
    assert_eq!(
        super::builtin_window_margins(&mut ev, &vec![Value::NIL]).expect("window-margins"),
        Value::cons(Value::NIL, Value::fixnum(3))
    );
}

#[test]
fn gui_window_body_width_reads_new_margins_before_redisplay() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    super::builtin_set_window_fringes(&mut ev, &[Value::NIL, Value::fixnum(8), Value::fixnum(12)])
        .expect("set fringes");
    super::builtin_set_window_margins(&mut ev, &[Value::NIL, Value::fixnum(1), Value::fixnum(2)])
        .expect("set margins");
    // 800 - (8+12) fringes - (1+2)*8 margins - 16 default scroll bar = 740.
    publish_selected_gui_window_regions(
        &mut ev,
        fid,
        1,
        crate::window::PresentedWindowRegions {
            outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
            text_body: neomacs_display_protocol::types::Rect::new(16.0, 0.0, 740.0, 568.0),
            left_margin_columns: 1,
            right_margin_columns: 2,
            ..Default::default()
        },
    );
    // Fresh publication agrees with the live fields: GNU
    // `window_body_width` (window.c:1096-1113) = pixel width less divider,
    // scroll bar area, margins and (on GUI frames) fringes.
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &vec![Value::NIL, Value::T])
            .expect("window-body-width"),
        Value::fixnum(740)
    );

    // No redisplay has run since this change, exactly as when
    // `visual-fill-column` re-derives margins as the minibuffer activates:
    // GNU reads the window's own margin fields, so the answer must already
    // reflect 20/20. 800 - 40 cols * 8 px - fringes 20 - scroll bar 16 = 444.
    super::builtin_set_window_margins(&mut ev, &[Value::NIL, Value::fixnum(20), Value::fixnum(20)])
        .expect("set wide margins");
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &[Value::NIL, Value::T])
            .expect("window-body-width after margins"),
        Value::fixnum(444)
    );
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &[Value::NIL])
            .expect("window-body-width canonical"),
        Value::fixnum(55)
    );
    assert_eq!(
        super::builtin_window_text_width(&mut ev, &[Value::NIL, Value::T])
            .expect("window-text-width pixelwise after margins"),
        Value::fixnum(444)
    );
    assert_eq!(
        super::builtin_window_text_width(&mut ev, &[Value::NIL])
            .expect("window-text-width columns after margins"),
        Value::fixnum(55)
    );
    assert_eq!(
        super::builtin_window_total_width(&mut ev, &[Value::NIL]).expect("window-total-width"),
        Value::fixnum(100)
    );

    // A zeroed publication (outer rect no longer matches the live bounds)
    // must not drag the answer to 0 either.
    publish_selected_gui_window_regions(
        &mut ev,
        fid,
        2,
        crate::window::PresentedWindowRegions {
            left_margin_columns: 20,
            right_margin_columns: 20,
            ..Default::default()
        },
    );
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &vec![Value::NIL, Value::T])
            .expect("window-body-width after zeroed publication"),
        Value::fixnum(444)
    );

    // GNU `Fwindow_margins` (window.c:8491-8506) reports a zero margin
    // width as nil: (0 . 0) reads back as (nil . nil), never (0 . 0).
    super::builtin_set_window_margins(&mut ev, &[Value::NIL, Value::fixnum(0), Value::fixnum(0)])
        .expect("clear margins");
    assert_eq!(
        super::builtin_window_margins(&mut ev, &vec![Value::NIL]).expect("window-margins"),
        Value::cons(Value::NIL, Value::NIL)
    );
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &vec![Value::NIL, Value::T])
            .expect("window-body-width cleared margins"),
        Value::fixnum(764)
    );

    // GNU `set_window_margins` (window.c:8447) refuses a pair that does not
    // fit and leaves the previous margins in place. 60 + 60 columns do not
    // fit in this window, so the width stays the cleared-margin width.
    assert_eq!(
        super::builtin_set_window_margins(
            &mut ev,
            &[Value::NIL, Value::fixnum(60), Value::fixnum(60)],
        )
        .expect("refuse excessive margins"),
        Value::NIL
    );
    assert_eq!(
        super::builtin_window_margins(&mut ev, &vec![Value::NIL]).expect("margins unchanged"),
        Value::cons(Value::NIL, Value::NIL)
    );
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &vec![Value::NIL, Value::T])
            .expect("width unchanged after a refused margin pair"),
        Value::fixnum(764)
    );

    // The clamp in `window_body_width` (window.c:1137) is reached by narrowing
    // a window whose margins already fit, not by storing a pair GNU refuses.
    assert_eq!(
        super::builtin_set_window_margins(
            &mut ev,
            &[Value::NIL, Value::fixnum(1), Value::fixnum(1)],
        )
        .expect("fitting margins"),
        Value::T
    );
    let window_id = ev.frame_manager().get(fid).expect("frame").selected_window;
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        let window = frame.find_window_mut(window_id).expect("window");
        let bounds = *window.bounds();
        window.set_bounds(crate::window::Rect::new(
            bounds.x,
            bounds.y,
            40.0,
            bounds.height,
        ));
    }
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &vec![Value::NIL, Value::T])
            .expect("window-body-width clamped to zero"),
        Value::fixnum(0)
    );
    assert_eq!(
        super::builtin_window_text_width(&mut ev, &[Value::NIL])
            .expect("window-text-width clamped to zero"),
        Value::fixnum(0)
    );

    // Restore a width where 1+1 columns fit, then use an integer column
    // width. 8.5 rounds to 9 (GNU `FRAME_COLUMN_WIDTH` is an int):
    // 800 - 20 fringes - 16 scroll - (1+1)*9 = 746.
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        let window = frame.find_window_mut(window_id).expect("window");
        let bounds = *window.bounds();
        window.set_bounds(crate::window::Rect::new(
            bounds.x,
            bounds.y,
            800.0,
            bounds.height,
        ));
        frame.char_width = 8.5;
    }
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &vec![Value::NIL, Value::T])
            .expect("window-body-width integer column width"),
        Value::fixnum(746)
    );
    assert_eq!(
        super::builtin_window_body_width(&mut ev, &vec![Value::NIL])
            .expect("canonical columns use the rounded column width"),
        Value::fixnum(746 / 9)
    );
}

#[test]
fn gui_window_fringes_default_to_frame_defaults_when_reset() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));

    let regions_with_fringes = |left_width: f32, right_width: f32| {
        let left_fringe = (left_width > 0.0)
            .then(|| neomacs_display_protocol::types::Rect::new(0.0, 0.0, left_width, 568.0));
        let right_fringe = (right_width > 0.0).then(|| {
            neomacs_display_protocol::types::Rect::new(792.0 - right_width, 0.0, right_width, 568.0)
        });
        crate::window::PresentedWindowRegions {
            outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
            text_body: neomacs_display_protocol::types::Rect::new(
                left_width,
                0.0,
                792.0 - left_width - right_width,
                568.0,
            ),
            left_fringe,
            right_fringe,
            right_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                792.0, 0.0, 8.0, 568.0,
            )),
            mode_line: Some(neomacs_display_protocol::types::Rect::new(
                0.0, 568.0, 800.0, 16.0,
            )),
            ..Default::default()
        }
    };

    publish_selected_gui_window_regions(&mut ev, fid, 1, regions_with_fringes(8.0, 8.0));
    assert_eq!(
        super::builtin_window_fringes(&mut ev, &vec![Value::NIL]).expect("default fringes"),
        Value::list(vec![
            Value::fixnum(8),
            Value::fixnum(8),
            Value::NIL,
            Value::NIL,
        ])
    );

    super::builtin_set_window_fringes(&mut ev, &[Value::NIL, Value::fixnum(0), Value::fixnum(4)])
        .expect("set explicit fringes");
    publish_selected_gui_window_regions(&mut ev, fid, 2, regions_with_fringes(0.0, 4.0));
    assert_eq!(
        super::builtin_window_fringes(&mut ev, &vec![Value::NIL]).expect("explicit fringes"),
        Value::list(vec![
            Value::fixnum(0),
            Value::fixnum(4),
            Value::NIL,
            Value::NIL,
        ])
    );

    super::builtin_set_window_fringes(&mut ev, &[Value::NIL, Value::NIL, Value::NIL])
        .expect("reset fringes");
    publish_selected_gui_window_regions(&mut ev, fid, 3, regions_with_fringes(8.0, 8.0));
    assert_eq!(
        super::builtin_window_fringes(&mut ev, &vec![Value::NIL]).expect("reset fringes"),
        Value::list(vec![
            Value::fixnum(8),
            Value::fixnum(8),
            Value::NIL,
            Value::NIL,
        ])
    );
}

#[test]
fn gui_window_scroll_bars_round_trip_explicit_state() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));

    assert_eq!(
        ev.eval_str("(window-scroll-bars)")
            .map(|value| neovm_eval::emacs_core::print::print_value(&value))
            .expect("default scroll bars"),
        // COLUMNS is FRAME_CONFIG_SCROLL_BAR_COLS = ceil(16 / 8) = 2 for the 16 px toolkit
        // default (src/xfns.c:2393-2407, src/window.h:934-939).
        "(nil 2 t nil 0 t nil)"
    );
    ev.eval_str("(set-window-scroll-bars nil 13 'left 9 'bottom t)")
        .expect("set scroll bars");
    publish_selected_gui_window_regions(
        &mut ev,
        fid,
        1,
        crate::window::PresentedWindowRegions {
            outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
            text_body: neomacs_display_protocol::types::Rect::new(13.0, 0.0, 787.0, 575.0),
            left_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                0.0, 0.0, 13.0, 575.0,
            )),
            horizontal_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                0.0, 575.0, 800.0, 9.0,
            )),
            mode_line: Some(neomacs_display_protocol::types::Rect::new(
                0.0, 584.0, 800.0, 16.0,
            )),
            ..Default::default()
        },
    );
    assert_eq!(
        ev.eval_str(
            "(list (window-scroll-bars)
                   (window-scroll-bar-width)
                   (window-scroll-bar-height))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("realized scroll bars"),
        "((13 2 left 9 1 bottom t) 13 9)"
    );
}

#[test]
fn gui_window_body_geometry_excludes_scroll_bar_area() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    ev.eval_str("(set-window-scroll-bars nil 13 'left)")
        .expect("set scroll bars");
    publish_selected_gui_window_regions(
        &mut ev,
        fid,
        1,
        crate::window::PresentedWindowRegions {
            outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
            text_body: neomacs_display_protocol::types::Rect::new(21.0, 0.0, 771.0, 568.0),
            left_fringe: Some(neomacs_display_protocol::types::Rect::new(
                13.0, 0.0, 8.0, 568.0,
            )),
            right_fringe: Some(neomacs_display_protocol::types::Rect::new(
                792.0, 0.0, 8.0, 568.0,
            )),
            left_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                0.0, 0.0, 13.0, 568.0,
            )),
            mode_line: Some(neomacs_display_protocol::types::Rect::new(
                0.0, 568.0, 800.0, 16.0,
            )),
            ..Default::default()
        },
    );
    assert_eq!(
        ev.eval_str("(list (window-body-width nil t) (window-text-width nil t))")
            .map(|value| neovm_eval::emacs_core::print::print_value(&value))
            .expect("body geometry"),
        "(771 771)"
    );
}

#[test]
fn gui_set_window_buffer_applies_buffer_local_display_defaults() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
    }
    let buffer_name = " *gui-swb-display*";
    let buffer_id = ev.edit.buffers.create_buffer(buffer_name);
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "left-fringe-width", Value::fixnum(3))
        .expect("left fringe");
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "right-fringe-width", Value::fixnum(5))
        .expect("right fringe");
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "fringes-outside-margins", Value::T)
        .expect("outside margins");
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "scroll-bar-width", Value::fixnum(11))
        .expect("scroll bar width");
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "vertical-scroll-bar", Value::symbol("left"))
        .expect("vertical scroll bar");
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "scroll-bar-height", Value::fixnum(7))
        .expect("scroll bar height");
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "horizontal-scroll-bar", Value::symbol("bottom"))
        .expect("horizontal scroll bar");

    ev.eval_str("(set-window-buffer (selected-window) \" *gui-swb-display*\")")
        .expect("set-window-buffer");
    let window_id = ev.frame_manager().get(fid).expect("frame").selected_window;
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .prepare_and_activate_display_presentation_for_test(
            crate::window::geometry::PresentationId::new(1),
            vec![crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                regions: crate::window::PresentedWindowRegions {
                    outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
                    text_body: neomacs_display_protocol::types::Rect::new(14.0, 0.0, 781.0, 577.0),
                    left_fringe: Some(neomacs_display_protocol::types::Rect::new(
                        11.0, 0.0, 3.0, 577.0,
                    )),
                    right_fringe: Some(neomacs_display_protocol::types::Rect::new(
                        795.0, 0.0, 5.0, 577.0,
                    )),
                    left_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                        0.0, 0.0, 11.0, 577.0,
                    )),
                    horizontal_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                        0.0, 577.0, 800.0, 7.0,
                    )),
                    mode_line: Some(neomacs_display_protocol::types::Rect::new(
                        0.0, 584.0, 800.0, 16.0,
                    )),
                    ..Default::default()
                },
                regions_materialized: true,
                ..Default::default()
            }],
        )
        .expect("presented GUI geometry");
    let out = ev
        .eval_str(
            "(let ((w (selected-window)))
               (list (window-fringes w)
                     (window-scroll-bars w)
                     (window-scroll-bar-width w)
                     (window-scroll-bar-height w)))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("geometry query");
    assert_eq!(out, "((3 5 t nil) (11 2 left 7 1 bottom nil) 11 7)");
}

#[test]
fn window_total_size_queries_work() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_frame(
        "(list (integerp (window-total-height))
               (integerp (window-total-width))
               (integerp (window-total-height nil t))
               (integerp (window-total-width nil t)))",
    );
    assert_eq!(results[0], "OK (t t t t)");
}

#[test]
fn get_buffer_window_finds_selected_window_for_current_buffer() {
    crate::test_utils::init_test_tracing();
    let result = eval_one_with_frame(
        "(let ((w (selected-window)))
           (eq w (get-buffer-window (window-buffer w))))",
    );
    assert_eq!(result, "OK t");
}

#[test]
fn get_buffer_window_list_includes_active_minibuffer_by_default() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let (sb_frames, mut sb_buffers) = ev.frame_manager_and_buffer_view_mut();
    super::seed_batch_startup_frame_in_state(sb_frames, &mut sb_buffers);
    // The active session shows the pool's depth-1 buffer in the mini-window
    // and makes it current, as `read-from-minibuffer` does.
    let depth_one = ev
        .edit
        .buffers
        .acquire_minibuffer(neovm_edit::buffer::MinibufferDepth::new(1))
        .minibuffer()
        .buffer();
    ev.activate_minibuffer_window_for_buffer(depth_one, LispString::from_utf8("M-x "), None)
        .expect("active minibuffer state");

    let active_minibuffer =
        super::builtin_active_minibuffer_window(&mut ev, &[]).expect("active minibuffer");
    let default_list =
        super::builtin_window_list_1(&mut ev, &vec![Value::NIL, Value::NIL, Value::NIL])
            .expect("window-list-1 with nil minibuf");
    let default_windows =
        neovm_value::value::list_to_vec(&default_list).expect("default window list");
    assert!(
        default_windows.contains(&active_minibuffer),
        "nil MINIBUF should include the active minibuffer"
    );

    let excluded_list =
        super::builtin_window_list_1(&mut ev, &vec![Value::NIL, Value::symbol("not"), Value::NIL])
            .expect("window-list-1 with non-nil non-t minibuf");
    let excluded_windows =
        neovm_value::value::list_to_vec(&excluded_list).expect("excluded window list");
    assert!(
        !excluded_windows.contains(&active_minibuffer),
        "non-t MINIBUF should exclude the active minibuffer"
    );
}

#[test]
fn applying_character_totals_preserves_pixel_geometry() {
    crate::test_utils::init_test_tracing();
    let result = eval_with_gui_frame(
        "(let* ((w (selected-window))
                (edges (list (window-pixel-width w) (window-pixel-height w))))
           (set-window-new-total w 3)
           (window-resize-apply-total nil nil)
           (list (equal edges (list (window-pixel-width w) (window-pixel-height w)))
                 (window-total-height w)))",
    );
    assert_eq!(result, vec!["OK (t 3)"]);
}

#[test]
fn rounded_window_totals_measure_pixels_independently_of_assigned_cells() {
    let result = eval_with_gui_frame(
        "(let* ((w (selected-window))
                (height (window-total-height w 'floor))
                (width (window-total-width w 'ceiling)))
           (set-window-new-total w 3)
           (window-resize-apply-total nil nil)
           (set-window-new-total w 4)
           (window-resize-apply-total nil t)
           (list (window-total-height w) (window-total-width w)
                 (= height (window-total-height w 'floor))
                 (= width (window-total-width w 'ceiling))))",
    );
    assert_eq!(result, vec!["OK (3 4 t t)"]);
}

#[test]
fn window_list_1_callable_paths_return_live_windows() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame(
        "(let* ((fn (indirect-function 'window-list-1))
                (a (funcall #'window-list-1 nil nil))
                (b (apply #'window-list-1 '(nil nil)))
                (c (funcall fn nil nil)))
           (list (listp a)
                 (consp a)
                 (equal a b)
                 (equal a c)
                 (null (memq nil (mapcar #'windowp a)))))",
    );
    assert_eq!(r, "OK (t t t t t)");
}

#[test]
fn window_list_returns_list() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(listp (window-list))");
    assert_eq!(r, "OK t");
}

#[test]
fn window_list_has_one_entry() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(length (window-list))");
    assert_eq!(r, "OK 1");
}

#[test]
fn window_list_matches_frame_minibuffer_and_all_frames_batch_semantics() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(condition-case err (length (window-list)) (error err))
         (condition-case err (length (window-list (selected-frame))) (error err))
         (condition-case err (window-list 999999) (error err))
         (condition-case err (window-list 'foo) (error err))
         (condition-case err (window-list (selected-window)) (error err))
         (condition-case err (window-list 999999 nil t) (error err))
         (condition-case err (window-list nil nil t) (error err))
         (condition-case err (window-list nil nil 0) (error err))
         (length (window-list nil t))
         (length (window-list (selected-frame) t))
         (length (window-list nil nil (selected-window)))
         (length (window-list nil t (selected-window)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK 1");
    assert_eq!(out[1], "OK 1");
    assert_eq!(out[2], "OK (error \"Window is on a different frame\")");
    assert_eq!(out[3], "OK (error \"Window is on a different frame\")");
    assert_eq!(out[4], "OK (error \"Window is on a different frame\")");
    assert_eq!(out[5], "OK (wrong-type-argument windowp t)");
    assert_eq!(out[6], "OK (wrong-type-argument windowp t)");
    assert_eq!(out[7], "OK (wrong-type-argument windowp 0)");
    assert_eq!(out[8], "OK 2");
    assert_eq!(out[9], "OK 2");
    assert_eq!(out[10], "OK 1");
    assert_eq!(out[11], "OK 2");
}

#[test]
fn window_dedicated_p_default() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(window-dedicated-p)");
    assert_eq!(r, "OK nil");
}

#[test]
fn window_accessors_enforce_max_arity() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(condition-case err (window-buffer nil nil) (error (car err)))
         (condition-case err (window-start nil nil) (error (car err)))
         (condition-case err (window-end nil nil nil) (error (car err)))
         (condition-case err (window-point nil nil) (error (car err)))
         (condition-case err (window-dedicated-p nil nil) (error (car err)))
         (condition-case err (set-window-start nil 1 nil nil) (error (car err)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK wrong-number-of-arguments");
    assert_eq!(out[1], "OK wrong-number-of-arguments");
    assert_eq!(out[2], "OK wrong-number-of-arguments");
    assert_eq!(out[3], "OK wrong-number-of-arguments");
    assert_eq!(out[4], "OK wrong-number-of-arguments");
    assert_eq!(out[5], "OK wrong-number-of-arguments");
}

#[test]
fn set_window_dedicated_p() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_frame(
        "(set-window-dedicated-p (selected-window) t)
         (window-dedicated-p)",
    );
    assert_eq!(results[0], "OK t");
    assert_eq!(results[1], "OK t");
}

#[test]
fn set_window_dedicated_p_bootstraps_nil_and_validates_designators() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(condition-case err (set-window-dedicated-p nil t) (error err))
         (window-dedicated-p nil)
         (condition-case err (set-window-dedicated-p 'foo t) (error err))
         (condition-case err (set-window-dedicated-p 999999 t) (error err))
         (condition-case err (set-window-dedicated-p nil nil) (error err))
         (window-dedicated-p nil)",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK t");
    assert_eq!(out[1], "OK t");
    assert_eq!(out[2], "OK (wrong-type-argument window-live-p foo)");
    assert_eq!(out[3], "OK (wrong-type-argument window-live-p 999999)");
    assert_eq!(out[4], "OK nil");
    assert_eq!(out[5], "OK nil");
}

// -- Window manipulation --

#[test]
fn split_window_side_domain_matches_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        SplitWindowSide::from_side_argument(&Value::NIL),
        SplitWindowSide::Below
    );
    assert_eq!(
        SplitWindowSide::from_side_argument(&Value::T),
        SplitWindowSide::Right
    );
    assert_eq!(
        SplitWindowSide::from_side_argument(&Value::symbol("above")),
        SplitWindowSide::Above
    );
    assert_eq!(
        SplitWindowSide::from_side_argument(&Value::symbol("below")),
        SplitWindowSide::Below
    );
    assert_eq!(
        SplitWindowSide::from_side_argument(&Value::symbol("left")),
        SplitWindowSide::Left
    );
    assert_eq!(
        SplitWindowSide::from_side_argument(&Value::symbol("right")),
        SplitWindowSide::Right
    );
    assert_eq!(SplitWindowSide::Right.name(), "right");
    assert!(SplitWindowSide::Right.is_horizontal());
    assert!(SplitWindowSide::Left.is_horizontal());
    assert!(!SplitWindowSide::Above.is_horizontal());
    assert!(!SplitWindowSide::Below.is_horizontal());
    // Unrecognised values are not an error, they are `below' -- GNU's
    // `horflag'/before tests are `EQ' against a closed set and reject nothing,
    // so a stray symbol, a fixnum and a string all split vertically.
    assert_eq!(
        SplitWindowSide::from_side_argument(&Value::symbol("other")),
        SplitWindowSide::Below
    );
    assert_eq!(
        SplitWindowSide::from_side_argument(&Value::fixnum(9)),
        SplitWindowSide::Below
    );
    assert_eq!(
        SplitWindowSide::from_side_argument(&Value::string("x")),
        SplitWindowSide::Below
    );
}

/// Which decoder GNU opens each single-argument WINDOW subr with, extracted
/// from `src/window.c`, `src/dispnew.c`, `src/xdisp.c` and `src/minibuf.c` by
/// splitting on `DEFUN (` and reading the `decode_*_window` / `CHECK_*_WINDOW`
/// in each body.
///
/// This table IS the contract.  Keeping it in the tree turns what used to be a
/// 336-process differential probe against a GNU binary into an ordinary unit
/// test -- one that runs on every commit, needs no GNU build, and cannot be
/// fooled by the three ways that probe produced false results (a
/// build-configuration `#ifdef`, mutating subrs contaminating each other inside
/// one process, and an argument-position assumption that hid
/// `buffer-text-pixel-size` entirely).

/// Which decoder GNU opens each FRAME-taking subr with, from `src/frame.c`,
/// `src/window.c`, `src/dispnew.c` and `src/xdisp.c`.
///
/// `decode_any_frame` is `CHECK_FRAME` -- a bare type test that a DELETED frame
/// still passes -- while `decode_live_frame` is `CHECK_LIVE_FRAME`, i.e.
/// `FRAME_LIVE_P`, testing `f->terminal` (`src/frame.c:98,107`).
///
/// Four subrs GNU decodes here are deliberately ABSENT: `frame-char-height`,
/// `frame-char-width`, `tool-bar-height` and `tool-bar-pixel-width` all decode
/// inside an `#ifdef`, so the reference binary's answer depends on how it was
/// configured rather than on the contract.  `tool-bar-height` is the one that
/// wasted an afternoon earlier in this campaign, looking for all the world like
/// a divergence; the extractor that built this table now detects the guard and
/// drops such subrs automatically, so that mistake cannot be repeated by hand.

/// The multi-argument half of the same contract.  WINDOW is not always the
/// first argument -- `buffer-text-pixel-size` and `window-line-height` take it
/// second, `format-mode-line` third -- and that is not a detail: the
/// differential probe this replaces only ever put its value in argument 0, and
/// `buffer-text-pixel-size` carried a real divergence it therefore could not
/// see.  The third field is the Lisp argument list, `{w}` marking the slot.

#[test]
fn select_window_validates_designators_and_arity() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(condition-case err (select-window nil) (error err))
         (condition-case err (select-window 'foo) (error err))
         (condition-case err (select-window 999999) (error err))
         (windowp (select-window (selected-window)))
         (condition-case err (select-window (selected-window) nil nil) (error (car err)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK (wrong-type-argument window-live-p nil)");
    assert_eq!(out[1], "OK (wrong-type-argument window-live-p foo)");
    assert_eq!(out[2], "OK (wrong-type-argument window-live-p 999999)");
    assert_eq!(out[3], "OK t");
    assert_eq!(out[4], "OK wrong-number-of-arguments");
}

#[test]
fn selected_frame_bootstraps_initial_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let results = ev.eval_str_each("(list (framep (selected-frame)) (length (frame-list)))");
    assert_eq!(format_eval_result(&results[0]), "OK (t 1)");
}

#[test]
fn window_size_queries_bootstrap_initial_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let results = ev.eval_str_each(
        "(list (integerp (window-total-height))
               (integerp (window-total-width))
               (integerp (window-body-height))
               (integerp (window-body-width)))",
    );
    assert_eq!(format_eval_result(&results[0]), "OK (t t t t)");
}

#[test]
fn window_size_queries_match_batch_defaults_and_invalid_window_predicates() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(window-total-height nil)
         (window-total-width nil)
         (window-body-height nil)
         (window-body-width nil)
         (condition-case err (window-total-height 999999) (error err))
         (condition-case err (window-total-width 999999) (error err))
         (condition-case err (window-body-height 999999) (error err))
         (condition-case err (window-body-width 999999) (error err))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK 24");
    assert_eq!(out[1], "OK 80");
    assert_eq!(out[2], "OK 23");
    assert_eq!(out[3], "OK 80");
    assert_eq!(out[4], "OK (wrong-type-argument window-valid-p 999999)");
    assert_eq!(out[5], "OK (wrong-type-argument window-valid-p 999999)");
    assert_eq!(out[6], "OK (wrong-type-argument window-live-p 999999)");
    assert_eq!(out[7], "OK (wrong-type-argument window-live-p 999999)");
}

#[test]
fn window_geometry_helper_queries_match_batch_defaults_and_error_predicates() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(let* ((w (selected-window))
                (m (minibuffer-window)))
           (list (window-left-column w)
                 (window-left-column m)
                 (window-top-line w)
                 (window-top-line m)
                 (window-hscroll w)
                 (window-hscroll m)
                 (window-margins w)
                 (window-margins m)
                 (window-fringes w)
                 (window-fringes m)
                 (window-scroll-bars w)
                 (window-scroll-bars m)))
         (list (condition-case err (window-left-column 999999) (error err))
               (condition-case err (window-top-line 999999) (error err))
               (condition-case err (window-hscroll 999999) (error err))
               (condition-case err (window-margins 999999) (error err))
               (condition-case err (window-fringes 999999) (error err))
               (condition-case err (window-scroll-bars 999999) (error err))
               (condition-case err (window-left-column nil nil) (error err))
               (condition-case err (window-top-line nil nil) (error err))
               (condition-case err (window-hscroll nil nil) (error err))
               (condition-case err (window-margins nil nil) (error err))
               (condition-case err (window-fringes nil nil) (error err))
               (condition-case err (window-scroll-bars nil nil) (error err)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(
        out[0],
        "OK (0 0 0 24 0 0 (nil) (nil) (0 0 nil nil) (0 0 nil nil) (nil 0 t nil 0 t nil) (nil 0 t nil 0 t nil))"
    );
    assert_eq!(
        out[1],
        "OK ((wrong-type-argument window-valid-p 999999) (wrong-type-argument window-valid-p 999999) (wrong-type-argument window-live-p 999999) (wrong-type-argument window-live-p 999999) (wrong-type-argument window-live-p 999999) (wrong-type-argument window-live-p 999999) (wrong-number-of-arguments window-left-column 2) (wrong-number-of-arguments window-top-line 2) (wrong-number-of-arguments window-hscroll 2) (wrong-number-of-arguments window-margins 2) (wrong-number-of-arguments window-fringes 2) (wrong-number-of-arguments window-scroll-bars 2))"
    );
}

#[test]
fn window_scroll_state_shared_state_smoke() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(let* ((w (selected-window))
                (m (minibuffer-window)))
           (list (window-vscroll w)
                 (window-vscroll m)
                 (window-vscroll w t)
                 (window-vscroll m t)
                 (set-window-vscroll w 1)
                 (set-window-vscroll w 2 t)
                 (set-window-vscroll w 3 t t)
                 (set-window-vscroll nil 1.5)
                 (window-vscroll w)
                 (window-vscroll w t)
                 (window-hscroll w)
                 (set-window-hscroll w 3)
                 (window-hscroll w)
                 (set-window-hscroll w -1)
                 (window-hscroll w)
                 (set-window-hscroll w ?a)
                 (window-hscroll w)
                 (window-margins w)
                 (set-window-margins w 1 2)
                 (window-margins w)
                 (set-window-margins w 1 2)
                 (set-window-margins w nil nil)
                 (window-margins w)
                 (set-window-margins w 3)
                 (window-margins w)
                 (set-window-margins w 3)
                 (window-fringes w)
                 (window-fringes m)
                 (set-window-fringes w 0 0)
                 (set-window-fringes w 1 2)
                 (set-window-fringes w nil nil)
                 (window-fringes w)
                 (window-scroll-bars w)
                 (window-scroll-bars m)
                 (set-window-scroll-bars w nil nil nil nil)
                 (set-window-scroll-bars w 'left)
                 (window-scroll-bars w)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(
        out[0],
        "OK (0 0 0 0 0 0 0 0 0 0 0 3 3 0 0 97 97 (nil) t (1 . 2) nil t (nil) t (3) nil (0 0 nil nil) (0 0 nil nil) nil nil nil (0 0 nil nil) (nil 0 t nil 0 t nil) (nil 0 t nil 0 t nil) nil nil (nil 0 t nil 0 t nil))"
    );
}

#[test]
fn window_parameter_helpers_match_batch_defaults_and_key_semantics() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(let* ((w (selected-window))
                (m (minibuffer-window)))
           (list (window-parameters w)
                 (window-parameters m)
                 (window-parameter w 'foo)
                 (window-parameter m 'foo)
                 (set-window-parameter w 'foo 'bar)
                 (window-parameter w 'foo)
                 (window-parameters w)
                 (set-window-parameter m 'foo 42)
                 (window-parameter m 'foo)
                 (window-parameters m)
                 (set-window-parameter w 'foo nil)
                 (window-parameter w 'foo)
                 (window-parameters w)
                 (set-window-parameter w 1 2)
                 (window-parameter w 1)
                 (window-parameters w)))
         (list (condition-case err (window-parameter 999999 'foo) (error err))
               (condition-case err (set-window-parameter 999999 'foo 'bar) (error err))
               (condition-case err (window-parameters 999999) (error err))
               (condition-case err (window-parameter nil) (error err))
               (condition-case err (window-parameter nil nil nil) (error err))
               (condition-case err (set-window-parameter nil nil) (error err))
               (condition-case err (set-window-parameter nil nil nil nil) (error err))
               (condition-case err (window-parameters nil nil) (error err))
               (condition-case err (window-parameter 'foo 'bar) (error err))
               (condition-case err (set-window-parameter 'foo 'bar 'baz) (error err)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(
        out[0],
        "OK (nil nil nil nil bar bar ((foo . bar)) 42 42 ((foo . 42)) nil nil ((foo)) 2 2 ((1 . 2) (foo)))"
    );
    assert_eq!(
        out[1],
        "OK ((wrong-type-argument windowp 999999) (wrong-type-argument windowp 999999) (wrong-type-argument window-valid-p 999999) (wrong-number-of-arguments window-parameter 1) (wrong-number-of-arguments window-parameter 3) (wrong-number-of-arguments set-window-parameter 2) (wrong-number-of-arguments set-window-parameter 4) (wrong-number-of-arguments window-parameters 2) (wrong-type-argument windowp foo) (wrong-type-argument windowp foo))"
    );
}

// Cursor audit Finding 2: window-cursor-info returns nil in
// batch mode because GNU `phys_cursor_on_p` is false until a
// real redisplay has drawn the cursor.
//
// Mirrors GNU src/window.c:8671-8672:
//   if (!w->phys_cursor_on_p)
//     return Qnil;
//
// Verified against GNU Emacs 31.0.50:
//   $ emacs -Q --batch --eval '(princ (window-cursor-info))'
//   nil
//   $ emacs -Q --batch --eval '(progn
//       (set-window-cursor-type (selected-window) (quote bar))
//       (princ (window-cursor-info)))'
//   nil
//
// GNU returns nil in batch when no live redisplay cursor geometry exists.
// neomacs now mirrors that through the frame snapshot path: without a
// `WindowCursorSnapshot`, `window-cursor-info` still returns nil.
#[test]
fn window_cursor_info_returns_nil_in_batch_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(list (window-cursor-info (selected-window))
                   (window-cursor-info nil)
                   (progn
                     (set-window-cursor-type (selected-window) 'bar)
                     (window-cursor-info (selected-window)))
                   (progn
                     (set-window-cursor-type (selected-window) nil)
                     (window-cursor-info (selected-window)))
                   (progn
                     (set-window-cursor-type (selected-window) t)
                     (window-cursor-info (selected-window))))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK (nil nil nil nil nil)");
}

#[test]
fn window_cursor_info_returns_last_redisplay_cursor_geometry() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;

    ev.frame_manager_mut()
        .set_window_cursor_type(wid, Value::symbol("bar"));
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: wid,
            phys_cursor: Some(crate::window::WindowCursorSnapshot {
                kind: crate::window::WindowCursorKind::Bar,
                x: 11,
                y: 29,
                width: 3,
                height: 16,
                ascent: 12,
                row: 1,
                col: 4,
            }),
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let out = super::builtin_window_cursor_info(&mut ev, &[]).expect("window-cursor-info");
    let items = out.as_vector_data().expect("cursor-info vector");
    assert_eq!(items.len(), 6);
    assert_eq!(items.at(0), Value::symbol("bar"));
    assert_eq!(items.at(1), Value::fixnum(11));
    assert_eq!(items.at(2), Value::fixnum(29));
    assert_eq!(items.at(3), Value::fixnum(3));
    assert_eq!(items.at(4), Value::fixnum(16));
    assert_eq!(items.at(5), Value::fixnum(12));
}

#[test]
fn window_cursor_info_hides_and_restores_live_cursor_geometry() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;

    ev.frame_manager_mut()
        .set_window_cursor_type(wid, Value::symbol("bar"));
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: wid,
            phys_cursor: Some(crate::window::WindowCursorSnapshot {
                kind: crate::window::WindowCursorKind::Bar,
                x: 11,
                y: 29,
                width: 3,
                height: 16,
                ascent: 12,
                row: 1,
                col: 4,
            }),
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    crate::emacs_core::dispnew::pure::builtin_internal_show_cursor(
        &mut ev,
        &[Value::NIL, Value::NIL],
    )
    .expect("hide cursor");
    assert_eq!(
        super::builtin_window_cursor_info(&mut ev, &[]).expect("window-cursor-info"),
        Value::NIL
    );

    crate::emacs_core::dispnew::pure::builtin_internal_show_cursor(
        &mut ev,
        &[Value::NIL, Value::T],
    )
    .expect("show cursor");
    let out = super::builtin_window_cursor_info(&mut ev, &[]).expect("window-cursor-info");
    let items = out.as_vector_data().expect("cursor-info vector");
    assert_eq!(items.at(0), Value::symbol("bar"));
    assert_eq!(items.at(1), Value::fixnum(11));
    assert_eq!(items.at(2), Value::fixnum(29));
    assert_eq!(items.at(3), Value::fixnum(3));
    assert_eq!(items.at(4), Value::fixnum(16));
    assert_eq!(items.at(5), Value::fixnum(12));
}

#[test]
fn window_cursor_info_validates_window_designator_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(list (condition-case err (window-cursor-info 'foo) (error (car err)))
                   (condition-case err (window-cursor-info 999999) (error (car err)))
                   (condition-case err (window-cursor-info nil nil) (error (car err))))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(
        out[0],
        "OK (wrong-type-argument wrong-type-argument wrong-number-of-arguments)"
    );
}

// Cursor audit Finding 3: set-window-cursor-type validates TYPE.
//
// Mirrors GNU src/window.c:8616-8627: TYPE must be one of
//   nil | t | box | hollow | bar | hbar
//   (box . INTEGER) | (bar . INTEGER) | (hbar . INTEGER)
// otherwise GNU signals (error "Invalid cursor type"). Before this
// fix neomacs accepted any value silently.
#[test]
fn set_window_cursor_type_signals_error_on_invalid_type_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(list
               ;; Symbol that isn't a recognized shape.
               (condition-case err
                   (set-window-cursor-type (selected-window) 'tunafish)
                 (error err))
               ;; A bare integer.
               (condition-case err
                   (set-window-cursor-type (selected-window) 42)
                 (error err))
               ;; A string.
               (condition-case err
                   (set-window-cursor-type (selected-window) \"box\")
                 (error err))
               ;; (box . NON-INTEGER) is rejected.
               (condition-case err
                   (set-window-cursor-type (selected-window) '(box . foo))
                 (error err))
               ;; (foo . 3) head must be box/bar/hbar.
               (condition-case err
                   (set-window-cursor-type (selected-window) '(foo . 3))
                 (error err))
               ;; (box . 5) is the canonical valid cons form.
               (set-window-cursor-type (selected-window) '(box . 5))
               (window-cursor-type (selected-window))
               ;; Reset.
               (set-window-cursor-type (selected-window) t))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(
        out[0],
        "OK ((error \"Invalid cursor type\") \
            (error \"Invalid cursor type\") \
            (error \"Invalid cursor type\") \
            (error \"Invalid cursor type\") \
            (error \"Invalid cursor type\") \
            (box . 5) \
            (box . 5) \
            t)"
    );
}

#[test]
fn window_metadata_shared_state_smoke() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(let* ((w (selected-window))
                (m (minibuffer-window))
                (dt '(1 2 3)))
           (list (window-dedicated-p w)
                 (set-window-dedicated-p w t)
                 (window-dedicated-p w)
                 (set-window-dedicated-p w nil)
                 (window-dedicated-p w)
                 (null (window-parameters w))
                 (set-window-parameter w 'foo 'bar)
                 (window-parameter w 'foo)
                 (equal (window-parameters w) '((foo . bar)))
                 (set-window-parameter w 'foo nil)
                 (equal (window-parameters w) '((foo)))
                 (null (window-display-table w))
                 (let ((rv (set-window-display-table w dt))) (equal rv dt))
                 (equal (window-display-table w) dt)
                 (null (set-window-display-table w nil))
                 (null (window-display-table w))
                 (window-cursor-type w)
                 (set-window-cursor-type w 'bar)
                 (window-cursor-type w)
                 (set-window-cursor-type w t)
                 (window-cursor-type w)
                 (set-window-cursor-type m nil)
                 (window-cursor-type m)))
         (list (condition-case err (window-parameter 999999 'foo) (error err))
               (condition-case err (set-window-parameter 999999 'foo 'bar) (error err))
               (condition-case err (window-display-table 999999) (error err))
               (condition-case err (set-window-display-table 999999 nil) (error err))
               (condition-case err (window-cursor-type 999999) (error err))
               (condition-case err (set-window-cursor-type 999999 nil) (error err))
               (condition-case err (set-window-dedicated-p 999999 t) (error err)))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(
        out[0],
        "OK (nil t t nil nil t bar bar t nil t t t t t t t bar bar t t nil nil)"
    );
    assert_eq!(
        out[1],
        "OK ((wrong-type-argument windowp 999999) (wrong-type-argument windowp 999999) (wrong-type-argument window-live-p 999999) (wrong-type-argument window-live-p 999999) (wrong-type-argument window-live-p 999999) (wrong-type-argument window-live-p 999999) (wrong-type-argument window-live-p 999999))"
    );
}

#[test]
fn raw_context_does_not_prebind_window_inside_aliases() {
    crate::test_utils::init_test_tracing();
    let eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    for name in ["window-inside-pixel-edges", "window-inside-edges"] {
        assert!(
            eval.obarray_view().symbol_function(name).is_none(),
            "{name} should come from GNU window.el, not Context::new"
        );
    }
}

#[test]
fn gnu_window_el_defines_window_inside_aliases() {
    crate::test_utils::init_test_tracing();
    let source = fs::read_to_string(crate::test_utils::workspace_root().join("lisp/window.el"))
        .expect("read window.el");
    assert!(
        source.contains("(defun window-body-edges (&optional window)"),
        "GNU window.el should define window-body-edges",
    );
    assert!(
        source.contains("(defalias 'window-inside-edges 'window-body-edges)"),
        "GNU window.el should own the window-inside-edges alias",
    );
    assert!(
        source.contains("(defun window-body-pixel-edges (&optional window)"),
        "GNU window.el should define window-body-pixel-edges",
    );
    assert!(
        source.contains("(defalias 'window-inside-pixel-edges 'window-body-pixel-edges)"),
        "GNU window.el should own the window-inside-pixel-edges alias",
    );
}

// -- Frame operations --

#[test]
fn frame_visible_p_enforces_arity_and_designators() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(condition-case err (frame-visible-p) (error (car err)))
         (condition-case err (frame-visible-p nil) (error err))
         (condition-case err (frame-visible-p 999999) (error err))
         (frame-visible-p (selected-frame))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK wrong-number-of-arguments");
    assert_eq!(out[1], "OK (wrong-type-argument frame-live-p nil)");
    assert_eq!(out[2], "OK (wrong-type-argument frame-live-p 999999)");
    assert_eq!(out[3], "OK t");
}

#[test]
fn frame_designator_errors_use_emacs_predicates() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            "(condition-case err (frame-parameter \"x\" 'name) (error err))
         (condition-case err (frame-parameter 999999 'name) (error err))
         (condition-case err (frame-parameters \"x\") (error err))
         (condition-case err (frame-parameters 999999) (error err))
         (condition-case err (modify-frame-parameters \"x\" nil) (error err))
         (condition-case err (modify-frame-parameters 999999 nil) (error err))
         (condition-case err (delete-frame \"x\") (error err))
         (condition-case err (delete-frame 999999) (error err))
         (frame-parameter nil 'name)
         (condition-case err (modify-frame-parameters nil nil) (error err))",
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK (wrong-type-argument framep \"x\")");
    assert_eq!(out[1], "OK (wrong-type-argument framep 999999)");
    assert_eq!(out[2], "OK (wrong-type-argument framep \"x\")");
    assert_eq!(out[3], "OK (wrong-type-argument framep 999999)");
    assert_eq!(out[4], "OK (wrong-type-argument frame-live-p \"x\")");
    assert_eq!(out[5], "OK (wrong-type-argument frame-live-p 999999)");
    assert_eq!(out[6], "OK (wrong-type-argument framep \"x\")");
    assert_eq!(out[7], "OK (wrong-type-argument framep 999999)");
    assert_eq!(out[8], "OK \"F1\"");
    assert_eq!(out[9], "OK nil");
}

#[test]
fn frame_query_builtins_match_gnu_batch_startup_geometry() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let out = ev
        .eval_str_each(
            r#"(list (frame-char-height)
                 (frame-char-width)
                 (frame-native-height)
                 (frame-native-width)
                 (frame-text-cols)
                 (frame-text-lines)
                 (frame-text-width)
                 (frame-text-height)
                 (frame-total-cols)
                 (frame-total-lines)
                 (frame-position))"#,
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(out[0], "OK (1 1 25 80 80 25 80 25 80 25 (0 . 0))");
}

#[test]
fn frame_query_builtins_report_pixel_sizes_for_gui_frames() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("gui", 800, 600, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("gui frame");
        frame.set_window_system(Some(Value::symbol("x")));
    }

    assert_eq!(
        crate::emacs_core::frame::builtin_frame_native_width(&mut ev, &[Value::make_frame(fid.0)])
            .unwrap(),
        Value::fixnum(800)
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_native_height(&mut ev, &[Value::make_frame(fid.0)])
            .unwrap(),
        Value::fixnum(600)
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_text_width(&mut ev, &[Value::make_frame(fid.0)])
            .unwrap(),
        // FRAME_PIXEL_TO_TEXT_WIDTH (src/frame.h:1804-1808): 800 - 16 px scroll-bar area
        // (the toolkit default, src/xfns.c:2393-2407) - 2x8 px fringes.
        Value::fixnum(768)
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_text_height(&mut ev, &[Value::make_frame(fid.0)])
            .unwrap(),
        Value::fixnum(600)
    );
}

#[test]
fn frame_text_width_ignores_window_local_fringe_overrides_for_gui_frames() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("gui", 800, 600, buf);
    let selected_window = {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("gui frame");
        frame.set_window_system(Some(Value::symbol("x")));
        frame.selected_window
    };

    assert!(
        ev.frame_manager_mut()
            .set_window_fringes(
                selected_window,
                &Value::fixnum(5),
                &Value::fixnum(5),
                false,
                false,
            )
            .expect("fringe widths"),
        "window-local fringes should change"
    );

    assert_eq!(
        crate::emacs_core::frame::builtin_frame_text_width(&mut ev, &[Value::make_frame(fid.0)])
            .unwrap(),
        // FRAME_PIXEL_TO_TEXT_WIDTH (src/frame.h:1804-1808): 800 - 16 px scroll-bar area
        // (the toolkit default, src/xfns.c:2393-2407) - 2x8 px fringes.
        Value::fixnum(768)
    );
}

#[test]
fn frame_query_builtins_use_internal_window_system_state() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("gui", 800, 600, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("gui frame");
        frame.set_window_system(Some(Value::symbol("x")));
        frame.remove_parameter(Value::symbol("window-system"));
    }

    assert_eq!(
        crate::emacs_core::frame::builtin_frame_native_width(&mut ev, &[Value::make_frame(fid.0)])
            .unwrap(),
        Value::fixnum(800)
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_native_height(&mut ev, &[Value::make_frame(fid.0)])
            .unwrap(),
        Value::fixnum(600)
    );
}

#[test]
fn frame_old_selected_window_direct_wrapper_matches_batch_nil_semantics() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let fid = super::ensure_selected_frame_id(&mut ev);

    assert_eq!(
        super::builtin_frame_old_selected_window(&mut ev, &[]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        super::builtin_frame_old_selected_window(&mut ev, &[Value::NIL]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        super::builtin_frame_old_selected_window(&mut ev, &[Value::make_frame(fid.0)]).unwrap(),
        Value::NIL
    );

    let err = super::builtin_frame_old_selected_window(&mut ev, &[Value::fixnum(999999)])
        .expect_err("invalid frame should signal");
    match err.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("frame-live-p"), Value::fixnum(999999)]
            );
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }
}

#[test]
fn selected_frame_returns_frame_handle() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame(
        "(let ((f (selected-frame)))
           (list (framep f)
                 (frame-live-p f)
                 (integerp f)
                 (eq f (window-frame))))",
    );
    assert_eq!(r, "OK (t t nil t)");
}

#[test]
fn frame_list_has_one() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(length (frame-list))");
    assert_eq!(r, "OK 1");
}

#[test]
fn make_terminal_frame_creates_tty_child_frame_with_gnu_geometry_semantics() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let root_id = ev.frame_manager_mut().create_frame("F1", 80, 25, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.char_width = 1.0;
        root.char_height = 1.0;
        root.font_pixel_size = 1.0;
    }

    let root = Value::make_frame(root_id.0);
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), root),
        Value::cons(Value::symbol("left"), Value::fixnum(4)),
        Value::cons(Value::symbol("top"), Value::fixnum(2)),
        Value::cons(Value::symbol("width"), Value::fixnum(6)),
        Value::cons(Value::symbol("height"), Value::fixnum(3)),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);
    let child = crate::emacs_core::frame::builtin_make_terminal_frame(&mut ev, &[params])
        .expect("make-terminal-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));

    assert_eq!(
        crate::emacs_core::frame::builtin_frame_parent(&mut ev, &[child]).expect("frame-parent"),
        root
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_ancestor_p(&mut ev, &[root, child])
            .expect("frame-ancestor-p"),
        Value::T
    );

    let position = crate::emacs_core::frame::builtin_frame_position(&mut ev, &[child])
        .expect("frame-position");
    assert_eq!(position.cons_car(), Value::fixnum(4));
    assert_eq!(position.cons_cdr(), Value::fixnum(2));

    let edges = super::builtin_tty_frame_edges(&mut ev, &[child]).expect("tty-frame-edges");
    assert_eq!(
        neovm_value::value::list_to_vec(&edges).expect("edges list"),
        vec![
            Value::fixnum(4),
            Value::fixnum(2),
            Value::fixnum(10),
            Value::fixnum(5),
        ]
    );

    let root_minibuffer = ev
        .frame_manager()
        .get(root_id)
        .expect("root frame")
        .minibuffer_window
        .expect("root minibuffer");
    let child_frame = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(child_frame.minibuffer_window, Some(root_minibuffer));
    assert!(child_frame.minibuffer_leaf.is_none());
    assert_eq!(
        child_frame.parameter("minibuffer"),
        Some(Value::make_window(root_minibuffer.0))
    );

    let hidden_z_order =
        super::builtin_tty_frame_list_z_order(&mut ev, &[root]).expect("hidden z-order");
    assert_eq!(
        neovm_value::value::list_to_vec(&hidden_z_order).expect("hidden z-order list"),
        vec![root]
    );

    assert_eq!(
        crate::emacs_core::frame::builtin_make_frame_visible(&mut ev, &[child])
            .expect("make-frame-visible"),
        child
    );

    let visible_z_order =
        super::builtin_tty_frame_list_z_order(&mut ev, &[root]).expect("visible z-order");
    assert_eq!(
        neovm_value::value::list_to_vec(&visible_z_order).expect("visible z-order list"),
        vec![child, root]
    );

    let hit = super::builtin_tty_frame_at(&mut ev, &[Value::fixnum(5), Value::fixnum(3)])
        .expect("tty-frame-at");
    assert_eq!(
        neovm_value::value::list_to_vec(&hit).expect("hit list"),
        vec![child, Value::fixnum(1), Value::fixnum(1)]
    );

    let border_hit = super::builtin_tty_frame_at(&mut ev, &[Value::fixnum(4), Value::fixnum(1)])
        .expect("tty-frame-at border");
    assert_eq!(
        neovm_value::value::list_to_vec(&border_hit).expect("border hit list"),
        vec![child, Value::fixnum(0), Value::fixnum(-1)]
    );
}

#[test]
fn make_terminal_frame_accepts_tty_minibuffer_window_parameter() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let root_id = ev.frame_manager_mut().create_frame("F1", 80, 25, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.char_width = 1.0;
        root.char_height = 1.0;
        root.font_pixel_size = 1.0;
    }

    let root = Value::make_frame(root_id.0);
    let root_minibuffer = ev
        .frame_manager()
        .get(root_id)
        .expect("root frame")
        .minibuffer_window
        .expect("root minibuffer");
    let root_minibuffer_value = Value::make_window(root_minibuffer.0);
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), root),
        Value::cons(Value::symbol("width"), Value::fixnum(6)),
        Value::cons(Value::symbol("height"), Value::fixnum(3)),
        Value::cons(Value::symbol("minibuffer"), root_minibuffer_value),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);

    let child = crate::emacs_core::frame::builtin_make_terminal_frame(&mut ev, &[params])
        .expect("make-terminal-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));
    let child_frame = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(child_frame.minibuffer_window, Some(root_minibuffer));
    assert!(child_frame.minibuffer_leaf.is_none());
    assert_eq!(
        child_frame.parameter("minibuffer"),
        Some(root_minibuffer_value)
    );
}

#[test]
fn tty_child_frame_accepts_text_pixel_size_parameters() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let root_id = ev.frame_manager_mut().create_frame("F1", 80, 25, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.char_width = 1.0;
        root.char_height = 1.0;
        root.font_pixel_size = 1.0;
    }

    let root = Value::make_frame(root_id.0);
    let root_minibuffer = ev
        .frame_manager()
        .get(root_id)
        .expect("root frame")
        .minibuffer_window
        .expect("root minibuffer");
    let root_minibuffer_value = Value::make_window(root_minibuffer.0);
    let text_pixels = |n| Value::cons(Value::symbol("text-pixels"), Value::fixnum(n));
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), root),
        Value::cons(Value::symbol("width"), text_pixels(17)),
        Value::cons(Value::symbol("height"), text_pixels(4)),
        Value::cons(Value::symbol("minibuffer"), root_minibuffer_value),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);

    let child = crate::emacs_core::frame::builtin_make_terminal_frame(&mut ev, &[params])
        .expect("make-terminal-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));
    let child_frame = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(child_frame.width, 17);
    assert_eq!(child_frame.height, 4);
    assert_eq!(child_frame.parameter("width"), Some(Value::fixnum(17)));
    assert_eq!(child_frame.parameter("height"), Some(Value::fixnum(4)));
    assert_eq!(
        *child_frame.root_window().bounds(),
        crate::window::Rect::new(0.0, 0.0, 17.0, 4.0)
    );
}

#[test]
fn modify_frame_parameters_accepts_text_pixel_size_on_tty_child_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let root_id = ev.frame_manager_mut().create_frame("F1", 80, 25, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.char_width = 1.0;
        root.char_height = 1.0;
        root.font_pixel_size = 1.0;
    }

    let root = Value::make_frame(root_id.0);
    let root_minibuffer = ev
        .frame_manager()
        .get(root_id)
        .expect("root frame")
        .minibuffer_window
        .expect("root minibuffer");
    let root_minibuffer_value = Value::make_window(root_minibuffer.0);
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), root),
        Value::cons(Value::symbol("width"), Value::fixnum(1)),
        Value::cons(Value::symbol("height"), Value::fixnum(1)),
        Value::cons(Value::symbol("minibuffer"), root_minibuffer_value),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);
    let child = crate::emacs_core::frame::builtin_make_terminal_frame(&mut ev, &[params])
        .expect("make-terminal-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));
    let text_pixels = |n| Value::cons(Value::symbol("text-pixels"), Value::fixnum(n));
    let alist = Value::list(vec![
        Value::cons(Value::symbol("width"), text_pixels(91)),
        Value::cons(Value::symbol("height"), text_pixels(18)),
    ]);

    crate::emacs_core::frame::builtin_modify_frame_parameters(&mut ev, &[child, alist])
        .expect("modify-frame-parameters");
    let child_frame = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(child_frame.width, 91);
    assert_eq!(child_frame.height, 18);
    assert_eq!(child_frame.parameter("width"), Some(Value::fixnum(91)));
    assert_eq!(child_frame.parameter("height"), Some(Value::fixnum(18)));
    assert_eq!(
        *child_frame.root_window().bounds(),
        crate::window::Rect::new(0.0, 0.0, 91.0, 18.0)
    );
}

#[test]
fn window_text_pixel_size_uses_supplied_child_window_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let root_id = ev.frame_manager_mut().create_frame("F1", 80, 25, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.char_width = 1.0;
        root.char_height = 1.0;
        root.font_pixel_size = 1.0;
    }

    let root = Value::make_frame(root_id.0);
    let root_minibuffer = ev
        .frame_manager()
        .get(root_id)
        .expect("root frame")
        .minibuffer_window
        .expect("root minibuffer");
    let child_buffer = ev.edit.buffers.create_buffer("*child-measure*");
    ev.edit
        .buffers
        .insert_into_buffer(child_buffer, "abcd\nxy")
        .expect("insert child buffer");
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), root),
        Value::cons(Value::symbol("width"), Value::fixnum(20)),
        Value::cons(Value::symbol("height"), Value::fixnum(5)),
        Value::cons(
            Value::symbol("minibuffer"),
            Value::make_window(root_minibuffer.0),
        ),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);
    let child = crate::emacs_core::frame::builtin_make_terminal_frame(&mut ev, &[params])
        .expect("make-terminal-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));
    let child_window = {
        let frame = ev
            .frame_manager_mut()
            .get_mut(child_id)
            .expect("child frame");
        let child_window = frame.root_window().id();
        frame
            .find_window_mut(child_window)
            .expect("child root window")
            .set_buffer(child_buffer);
        child_window
    };

    let size = crate::emacs_core::xdisp::builtin_window_text_pixel_size_ctx(
        &mut ev,
        &[Value::make_window(child_window.0)],
    )
    .expect("window-text-pixel-size");
    assert_eq!(size.cons_car(), Value::fixnum(4));
    assert_eq!(size.cons_cdr(), Value::fixnum(2));
}

#[test]
fn shared_tty_child_minibuffer_window_apis_use_owner_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let root_id = ev.frame_manager_mut().create_frame("F1", 80, 25, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.char_width = 1.0;
        root.char_height = 1.0;
        root.font_pixel_size = 1.0;
    }

    let root = Value::make_frame(root_id.0);
    let root_minibuffer = ev
        .frame_manager()
        .get(root_id)
        .expect("root frame")
        .minibuffer_window
        .expect("root minibuffer");
    let root_minibuffer_value = Value::make_window(root_minibuffer.0);
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), root),
        Value::cons(Value::symbol("width"), Value::fixnum(10)),
        Value::cons(Value::symbol("height"), Value::fixnum(4)),
        Value::cons(Value::symbol("minibuffer"), root_minibuffer_value),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);

    let child = crate::emacs_core::frame::builtin_make_terminal_frame(&mut ev, &[params])
        .expect("make-terminal-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));
    let child_frame = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(child_frame.minibuffer_window, Some(root_minibuffer));
    assert!(child_frame.minibuffer_leaf.is_none());

    assert_eq!(
        ev.frame_manager().find_window_frame_id(root_minibuffer),
        Some(root_id)
    );
    assert_eq!(
        ev.frame_manager()
            .find_valid_window_frame_id(root_minibuffer),
        Some(root_id)
    );
    assert!(ev.frame_manager().lookup_window(root_minibuffer).is_some());
    assert_eq!(
        super::builtin_window_frame(&mut ev, &vec![root_minibuffer_value]).expect("window-frame"),
        root
    );
    assert!(
        super::builtin_window_buffer(&mut ev, &vec![root_minibuffer_value])
            .expect("window-buffer")
            .is_buffer()
    );
    let width =
        super::builtin_window_total_width(&mut ev, &[root_minibuffer_value]).expect("width");
    assert!(width.as_int().is_some_and(|value| value > 0));
}

#[test]
fn x_create_frame_creates_live_frame_and_preserves_char_geometry_params() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev
        .frame_manager_mut()
        .create_frame("bootstrap", 800, 600, scratch);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("bootstrap frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);

    let params = Value::list(vec![
        Value::cons(Value::symbol("name"), Value::string("GUI")),
        Value::cons(Value::symbol("width"), Value::fixnum(80)),
        Value::cons(Value::symbol("height"), Value::fixnum(25)),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");

    let created_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    assert_ne!(created_id, fid);
    let frame = ev.frame_manager().get(created_id).expect("created frame");
    assert_eq!(ev.frame_manager().frame_list().len(), 2);
    assert_eq!(frame.name_runtime_string_owned(), "GUI");
    assert_eq!(frame.parameter("width"), Some(Value::fixnum(80)));
    assert_eq!(frame.parameter("height"), Some(Value::fixnum(25)));
    assert_eq!(frame.visibility, crate::window::FrameVisibility::Invisible);
    assert_eq!(frame.char_width, 8.0);
    assert_eq!(frame.char_height, 16.0);
}

#[test]
fn x_create_frame_creates_opening_frame_and_notifies_host() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev
        .frame_manager_mut()
        .create_frame("bootstrap", 960, 640, scratch);
    {
        let frame = ev
            .frame_manager_mut()
            .get_mut(fid)
            .expect("bootstrap frame");
        frame.install_backend_less_gui_kind(WindowSystemKind::X);
        if let Some(mini_leaf) = frame.minibuffer_leaf.as_mut() {
            mini_leaf.set_bounds(crate::window::Rect::new(0.0, 608.0, 960.0, 32.0));
        }
    }
    ev.set_variable("terminal-frame", Value::make_frame(fid.0));
    let host = RecordingDisplayHost::new();
    let requests = host.realized.clone();
    ev.set_display_host(Box::new(host));

    let title = Value::heap_string(LispString::from_utf8("Neomacs"));
    let params = Value::list(vec![
        Value::cons(Value::symbol("name"), title),
        Value::cons(Value::symbol("title"), title),
        Value::cons(Value::symbol("width"), Value::fixnum(80)),
        Value::cons(Value::symbol("height"), Value::fixnum(25)),
    ]);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");

    let created_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    assert_ne!(created_id, fid);
    assert_eq!(ev.frame_manager().frame_list().len(), 2);
    let frame = ev
        .frame_manager()
        .get(created_id)
        .expect("created opening frame");
    assert_eq!(frame.parameter("width"), Some(Value::fixnum(80)));
    assert_eq!(frame.parameter("height"), Some(Value::fixnum(25)));
    let requests = requests.borrow();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].frame_id, created_id);
    assert_eq!(requests[0].title, LispString::from_utf8("Neomacs"));
    assert_eq!(requests[0].width, frame.width);
    assert_eq!(requests[0].height, frame.height);
    assert_eq!(
        ev.frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id,
        created_id
    );
}

#[test]
fn x_create_frame_fullscreen_maximized_param_reaches_display_host() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev
        .frame_manager_mut()
        .create_frame("bootstrap", 960, 640, scratch);
    {
        let frame = ev
            .frame_manager_mut()
            .get_mut(fid)
            .expect("bootstrap frame");
        frame.install_backend_less_gui_kind(WindowSystemKind::X);
    }
    ev.set_variable("terminal-frame", Value::make_frame(fid.0));
    let host = RecordingDisplayHost::new();
    let requests = host.realized.clone();
    ev.set_display_host(Box::new(host));

    let params = Value::list(vec![
        Value::cons(Value::symbol("name"), Value::string("Neomacs")),
        Value::cons(Value::symbol("fullscreen"), Value::symbol("maximized")),
    ]);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");

    let created_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    let frame = ev
        .frame_manager()
        .get(created_id)
        .expect("created opening frame");
    assert_eq!(
        frame.known_parameter(FrameParam::Fullscreen),
        Some(Value::symbol("maximized"))
    );

    let requests = requests.borrow();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].frame_id, created_id);
    assert_eq!(requests[0].fullscreen, Some(FrameFullscreen::Maximized));
}

#[test]
fn x_create_frame_with_parent_frame_creates_gui_child_overlay_without_host_window() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.set_display_identity(crate::window::FrameDisplayIdentity::wayland("wayland-7"));
        parent.char_width = 10.0;
        parent.char_height = 20.0;
        parent.font_pixel_size = 20.0;
        if let Some(mini_leaf) = parent.minibuffer_leaf.as_mut() {
            mini_leaf.set_bounds(crate::window::Rect::new(0.0, 600.0, 960.0, 40.0));
        }
    }
    ev.frame_manager_mut().select_frame(parent_id);
    let host = RecordingDisplayHost::new();
    let requests = host.realized.clone();
    ev.set_display_host(Box::new(host));

    let params = Value::list(vec![
        Value::cons(Value::symbol("name"), Value::string("child")),
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("left"), Value::fixnum(30)),
        Value::cons(Value::symbol("top"), Value::fixnum(40)),
        Value::cons(Value::symbol("width"), Value::fixnum(20)),
        Value::cons(Value::symbol("height"), Value::fixnum(5)),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
        Value::cons(Value::symbol("undecorated"), Value::T),
        Value::cons(Value::symbol("no-accept-focus"), Value::T),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");

    let child_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    let parent_minibuffer = ev
        .frame_manager()
        .get(parent_id)
        .and_then(|frame| frame.minibuffer_window)
        .expect("parent minibuffer");
    let child = ev.frame_manager().get(child_id).expect("child frame");

    assert_eq!(requests.borrow().len(), 0);
    assert_eq!(child.parent_frame, Value::make_frame(parent_id.0));
    assert_eq!(
        child.parameter("parent-frame"),
        Some(Value::make_frame(parent_id.0))
    );
    assert_eq!(child.left_pos, 30);
    assert_eq!(child.top_pos, 40);
    // 20 text columns x 10 px plus default fringes (8+8) and the 16 px toolkit scroll-bar
    // area (src/xfns.c:2393-2407; FRAME_TEXT_TO_PIXEL_WIDTH, src/frame.h:1790-1794).
    assert_eq!(
        child.width,
        232 + 2 * crate::window::GUI_DEFAULT_INTERNAL_BORDER_WIDTH
    );
    assert_eq!(
        child.height,
        100 + 2 * crate::window::GUI_DEFAULT_INTERNAL_BORDER_WIDTH
    );
    assert_eq!(child.char_width, 10.0);
    assert_eq!(child.char_height, 20.0);
    assert_eq!(child.parameter("display"), Some(Value::string("wayland-7")));
    assert_eq!(child.display_identity().x_display(), None);
    assert!(child.undecorated);
    assert!(child.no_accept_focus);
    assert_eq!(child.minibuffer_window, Some(parent_minibuffer));
    assert!(child.minibuffer_leaf.is_none());
}

#[test]
fn x_create_frame_inherits_x11_window_system_symbol_from_x11_parent() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("x")));
        parent.set_display_identity(crate::window::FrameDisplayIdentity::Graphical(
            neomacs_display_protocol::GraphicalDisplayIdentity::named(
                neomacs_display_protocol::GraphicalBackend::X11,
                ":90",
            )
            .expect("synthetic X11 display"),
        ));
        parent.char_width = 10.0;
        parent.char_height = 20.0;
        parent.font_pixel_size = 20.0;
        if let Some(mini_leaf) = parent.minibuffer_leaf.as_mut() {
            mini_leaf.set_bounds(crate::window::Rect::new(0.0, 600.0, 960.0, 40.0));
        }
    }
    ev.frame_manager_mut().select_frame(parent_id);
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));

    let params = Value::list(vec![
        Value::cons(Value::symbol("name"), Value::string("child")),
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("width"), Value::fixnum(20)),
        Value::cons(Value::symbol("height"), Value::fixnum(5)),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    let child = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(child.effective_window_system(), Some(Value::symbol("x")));
    assert_eq!(child.parameter("display"), Some(Value::string(":90")));
}

#[test]
fn x_create_frame_root_window_positions_follow_buffer_edits() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let input = "M-x ifconfig";
    let scratch = ev.edit.buffers.create_buffer("*x-child-marker*");
    ev.edit.buffers.set_current(scratch);
    ev.edit.buffers.insert_into_buffer(scratch, input);
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
    }
    ev.frame_manager_mut().select_frame(parent_id);

    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    let old_end = LispCharPos1::from_one_based_usize(input.chars().count() + 1);
    {
        let (cf_frames, mut cf_buffers) = ev.frame_manager_and_buffer_view_mut();
        let child = cf_frames.get_mut(child_id).expect("child frame");
        crate::window::window_markers::set_window_point_with_marker(
            &mut cf_buffers,
            child.root_window_mut(),
            old_end,
        );
    }

    // Backspace at EOB moves GNU's w->pointm marker with the deletion.  A
    // child frame must therefore observe the new EOB before its next
    // redisplay, without waiting for a later `set-window-point` call.
    ev.edit
        .buffers
        .get_mut(scratch)
        .expect("child buffer")
        .delete_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(
            input.len() - 1,
            input.len(),
        ));
    ev.sync_window_positions(scratch);

    let child = ev.frame_manager().get(child_id).expect("child frame");
    let crate::window::Window::Leaf {
        point,
        position_markers,
        ..
    } = &child.root_window()
    else {
        panic!("fresh frame root must be a live leaf window");
    };
    assert!(
        position_markers.is_attached(),
        "x-create-frame must atomically attach all GNU window-position markers"
    );
    assert_eq!(
        *point,
        LispCharPos1::from_one_based_usize(input.chars().count()),
        "the child window point must follow deletion of the character before EOB"
    );
}

#[test]
fn x_create_frame_root_window_position_markers_survive_garbage_collection() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let input = "M-x ifconfig";
    let minibuffer = ev.edit.buffers.create_buffer(" *Minibuf-vertico-gc*");
    ev.edit.buffers.set_current(minibuffer);
    ev.edit.buffers.insert_into_buffer(minibuffer, input);

    let parent_id = ev
        .frame_manager_mut()
        .create_frame("vertico-parent", 960, 640, minibuffer);
    let parent_minibuffer = ev
        .frame_manager()
        .get(parent_id)
        .expect("parent frame")
        .selected_window;
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.minibuffer_window = Some(parent_minibuffer);
    }
    ev.frame_manager_mut().select_frame(parent_id);

    // This is the shape used by posframe: a child frame with no minibuffer of
    // its own, sharing the parent's minibuffer window, whose ordinary root
    // window displays that same minibuffer buffer.
    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(
            Value::symbol("minibuffer"),
            Value::make_window(parent_minibuffer.0),
        ),
    ]);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {created:?}")),
    );
    let child_window = ev
        .frame_manager()
        .get(child_id)
        .expect("child frame")
        .selected_window;
    super::builtin_set_window_buffer(
        &mut ev,
        &[
            Value::make_window(child_window.0),
            Value::make_buffer(minibuffer),
        ],
    )
    .expect("set child root buffer");
    super::builtin_set_window_point(
        &mut ev,
        &[
            Value::make_window(child_window.0),
            Value::fixnum(input.chars().count() as i64 + 1),
        ],
    )
    .expect("set child point to minibuffer EOB");

    // Completion allocates heavily between posframe creation and the next
    // edit.  GNU's live Window roots w->start/pointm/old_pointm, so a
    // collection cannot unlink them from the buffer marker chain.
    ev.eval_str("(garbage-collect)")
        .expect("collect while the child frame remains live");

    ev.edit
        .buffers
        .get_mut(minibuffer)
        .expect("minibuffer")
        .delete_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(
            input.len() - 1,
            input.len(),
        ));
    ev.sync_window_positions(minibuffer);

    let child = ev.frame_manager().get(child_id).expect("child frame");
    let crate::window::Window::Leaf { point, .. } = &child.root_window() else {
        panic!("child root must remain a live leaf window");
    };
    assert_eq!(
        *point,
        LispCharPos1::from_one_based_usize(input.chars().count()),
        "a live child window must keep its point marker rooted across GC so a Backspace edit moves it to the new EOB"
    );
}

#[test]
fn x_create_frame_with_parent_frame_inherits_parent_font_state() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    let parent_font_name = Value::string("-*-Hack-regular-normal-*-*-102-*-*-*-m-0-iso10646-1");
    let mut parent_font_face = crate::face::Face::new("default");
    parent_font_face.family = Some(Value::string("Hack"));
    parent_font_face.weight = Some(FontWeight::NORMAL);
    parent_font_face.slant = Some(FontSlant::Normal);
    parent_font_face.width = Some(FontWidth::Normal);
    parent_font_face.height = Some(crate::face::FaceHeight::Absolute(102));
    let parent_font_object = crate::emacs_core::font::build_font_object(&parent_font_face);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.set_known_parameter(FrameParam::Font, parent_font_name);
        parent.frame_font = Some(parent_font_object);
        parent.char_width = 7.2;
        parent.char_height = 17.0;
        parent.font_pixel_size = 13.0;
    }
    ev.frame_manager_mut().select_frame(parent_id);
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));

    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    let child = ev.frame_manager().get(child_id).expect("child frame");

    assert_eq!(
        child.known_parameter(FrameParam::Font),
        Some(parent_font_name)
    );
    assert_eq!(child.frame_font, Some(parent_font_object));
    // Inheriting the parent's font is not a user `font` request.
    assert_eq!(child.parameter("font-parameter"), None);
}

#[test]
fn x_create_frame_with_explicit_font_resolves_internal_font_parameter() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.set_known_parameter(FrameParam::Font, Value::string("JetBrains Mono-9"));
        parent.char_width = 7.2;
        parent.char_height = 17.0;
        parent.font_pixel_size = 13.0;
    }
    ev.frame_manager_mut().select_frame(parent_id);
    ev.set_display_host(Box::new(RecordingDisplayHost::with_resolved_frame_font(
        resolved_frame_font(
            "JetBrains Mono",
            "JetBrainsMono-Regular",
            90,
            FontPxProbeResult {
                pixel_size: 13,
                height: 17,
                ascent: 13,
                descent: 4,
                max_width: 7,
                space_width: 7,
                average_width: 7,
            },
        ),
    )));

    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("font"), Value::string("JetBrains Mono-9")),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    let child = ev.frame_manager().get(child_id).expect("child frame");

    assert!(
        child.frame_font.is_some_and(|value| value.is_font_object()),
        "explicit x-create-frame font must be opened into FRAME_FONT"
    );
    // GNU `x_default_font_parameter` stores the request itself
    // (`gui_set_frame_parameters_1`, src/frame.c:5241-5245).
    assert_eq!(
        child.parameter("font-parameter"),
        Some(Value::string("JetBrains Mono-9")),
        "font-parameter keeps the user's request, not the opened font"
    );
    assert_eq!(child.char_width, 7.0);
    assert_eq!(child.char_height, 17.0);
    assert_eq!(child.font_pixel_size, 13.0);
}

fn opened_noto_host() -> RecordingDisplayHost {
    RecordingDisplayHost::with_resolved_frame_font(resolved_frame_font(
        "Noto Sans Mono",
        "NotoSansMono-Regular",
        160,
        FontPxProbeResult {
            pixel_size: 22,
            height: 31,
            ascent: 23,
            descent: 8,
            max_width: 13,
            space_width: 13,
            average_width: 13,
        },
    ))
}

fn gui_frame_for_font_change(ev: &mut Context) -> crate::window::FrameId {
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.char_width = 8.0;
        frame.char_height = 16.0;
        frame.font_pixel_size = 11.0;
    }
    fid
}

#[test]
fn modify_frame_parameters_font_reopens_the_initial_frame_font() {
    // GNU `frame-notice-user-settings' applies a `font' set in
    // `default-frame-alist' after the initial frame exists by calling
    // `modify-frame-parameters'. That must reopen the font like
    // `gui_set_font', not merely store the parameter (#639).
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let host = opened_noto_host();
    let resized = host.resized.clone();
    let font_requests = host.font_requests().clone();
    ev.set_display_host(Box::new(host));
    let fid = gui_frame_for_font_change(&mut ev);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_known_parameter(FrameParam::Font, Value::string("Initial-11"));
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");

    let out = ev.eval_str_each(
        r#"(modify-frame-parameters (selected-frame) '((font . "Noto Sans Mono-16")))"#,
    );
    assert!(out[0].is_ok(), "font update failed: {:?}", out[0]);

    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!(frame.char_width, 13.0);
    assert_eq!(frame.char_height, 31.0);
    assert_eq!(frame.font_pixel_size, 22.0);
    let opened = frame
        .frame_font
        .expect("the opened font object is FRAME_FONT");
    assert!(
        crate::emacs_core::font::is_font_object(&opened),
        "FRAME_FONT must hold the opened font object, got {opened:?}"
    );
    assert_eq!(
        frame.parameter("font-parameter"),
        Some(Value::string("Noto Sans Mono-16")),
        "font-parameter keeps the user's request (src/frame.c:5241-5245)"
    );
    assert_eq!(
        frame.known_parameter(FrameParam::Font),
        Some(crate::emacs_core::font::public_frame_font_parameter_value(
            opened
        )),
        "the frame parameter must be the opened font's public name"
    );
    assert_eq!(
        resized.borrow().len(),
        1,
        "a live frame font change must request the implied resize"
    );

    let requests = font_requests.borrow();
    assert_eq!(requests.len(), 1, "one frame font resolution expected");
    assert_eq!(requests[0].0, fid);
    assert_eq!(
        requests[0].1.face().family,
        Some(Value::string("Noto Sans Mono")),
        "the requested family must be parsed from the parameter"
    );
    let size = requests[0].1.size();
    assert_eq!(
        size,
        crate::emacs_core::display_host::FrameFontSize::points(16.0).expect("16pt is a valid size")
    );

    let table =
        crate::emacs_core::xfaces::runtime_face_table_from_frame_lisp_faces(&ev, fid, false);
    let default_face = table.merge_faces(&["default"]);
    assert_eq!(
        default_face.family,
        Some(Value::string("Noto Sans Mono")),
        "redisplay's default face must follow the opened font"
    );
    assert_eq!(
        default_face.height,
        Some(crate::face::FaceHeight::Absolute(160)),
        "the default face must carry the opened font's height"
    );
}

/// GNU `font-parameter` is the user's `(font . VALUE)` request only.  The
/// default face taking over the font clears it (`set_font_frame_param`,
/// src/xfaces.c:3975-3980), and `frame-parameters` reports it like any
/// stored parameter.
#[test]
fn a_default_face_font_clears_the_frame_parameter_font_request() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_display_host(Box::new(opened_noto_host()));
    let fid = gui_frame_for_font_change(&mut ev);
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");
    let out = ev.eval_str_each(
        r#"(modify-frame-parameters (selected-frame) '((font . "Noto Sans Mono-16")))"#,
    );
    assert!(out[0].is_ok(), "font update failed: {:?}", out[0]);
    assert_eq!(
        ev.eval_str("(assq 'font-parameter (frame-parameters))")
            .map(|value| neovm_eval::emacs_core::print::print_value(&value))
            .expect("frame-parameters"),
        "(font-parameter . \"Noto Sans Mono-16\")",
    );

    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("family"),
            Value::string("Other Family"),
            Value::make_frame(fid.0),
        ],
    )
    .expect("set the default face family");

    let frame = ev.frame_manager().get(fid).expect("frame");
    assert!(
        frame.frame_font.is_some_and(|font| font.is_font_object()),
        "the face's font is still FRAME_FONT"
    );
    assert_eq!(
        ev.eval_str("(assq 'font-parameter (frame-parameters))")
            .map(|value| neovm_eval::emacs_core::print::print_value(&value))
            .expect("frame-parameters"),
        "(font-parameter)",
        "the face now specifies the font, so the request is gone"
    );
}

/// `set_font_frame_param` does nothing while the default face names no
/// font (`src/xfaces.c:3961-3965`), so the user's request survives.
#[test]
fn a_default_face_without_a_font_keeps_the_frame_parameter_font_request() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_display_host(Box::new(opened_noto_host()));
    let fid = gui_frame_for_font_change(&mut ev);
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");
    let out = ev.eval_str_each(
        r#"(modify-frame-parameters (selected-frame) '((font . "Noto Sans Mono-16")))"#,
    );
    assert!(out[0].is_ok(), "font update failed: {:?}", out[0]);
    let vector = crate::emacs_core::xfaces::lookup_frame_lisp_face_vector(&ev, fid, "default")
        .expect("frame default face");
    crate::emacs_core::xfaces::set_lisp_face_vector_attr(
        vector,
        crate::face::LFaceAttr::Font,
        crate::emacs_core::xfaces::unspecified_face_symbol(),
    );

    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("family"),
            Value::string("Other Family"),
            Value::make_frame(fid.0),
        ],
    )
    .expect("set the default face family");

    assert_eq!(
        ev.frame_manager()
            .get(fid)
            .expect("frame")
            .parameter("font-parameter"),
        Some(Value::string("Noto Sans Mono-16")),
    );
}

#[test]
fn font_change_realizes_the_opened_font_over_explicit_default_face_attributes() {
    // GNU `realize_default_face` passes `f->default_face_done_p` as
    // `set_lface_from_font`'s FORCE_P (src/xfaces.c:6029).  Once the default
    // face has been realized, a frame font change replaces even explicitly
    // set font-derived slots with the opened font's values; only the first
    // realization fills unspecified slots.  The Font slot always follows the
    // opened font.
    //
    // Oracle (linux-gtk3, Gtk3, Xvfb 100 dpi, pinned fonts): after
    // `(set-face-attribute 'default nil :family "DejaVu Sans Mono" :height 100)`
    // and `(modify-frame-parameters nil '((font . "Ubuntu Mono-16")))`,
    // `(face-attribute 'default :family)` is "Ubuntu Mono" and `:height` is
    // 159 (PIXEL_TO_POINT(22*10, 100)), not the explicit family or 100.
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let host = opened_noto_host();
    ev.set_display_host(Box::new(host));
    let fid = gui_frame_for_font_change(&mut ev);
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");
    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("family"),
            Value::string("Explicit Family"),
            Value::make_frame(fid.0),
        ],
    )
    .expect("set an explicit default-face family");

    let out = ev.eval_str_each(
        r#"(modify-frame-parameters (selected-frame) '((font . "Noto Sans Mono-16")))"#,
    );
    assert!(out[0].is_ok(), "font update failed: {:?}", out[0]);

    let table =
        crate::emacs_core::xfaces::runtime_face_table_from_frame_lisp_faces(&ev, fid, false);
    let default_face = table.merge_faces(&["default"]);
    assert_eq!(
        default_face.family,
        Some(Value::string("Noto Sans Mono")),
        "the realized default face must take the opened font's family"
    );
    assert_eq!(
        default_face.height,
        Some(crate::face::FaceHeight::Absolute(160)),
        "the realized default face must take the opened font's point height"
    );

    let opened = ev
        .frame_manager()
        .get(fid)
        .expect("frame")
        .frame_font
        .expect("opened font object");
    let font_attr = crate::emacs_core::xfaces::builtin_internal_get_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("font"),
            Value::make_frame(fid.0),
        ],
    )
    .expect("default face font");
    assert_eq!(
        font_attr, opened,
        "the Font slot must still follow the opened font"
    );

    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("family"),
            Value::symbol("unspecified"),
            Value::make_frame(fid.0),
        ],
    )
    .expect("clear the explicit family");
    let out = ev.eval_str_each(
        r#"(modify-frame-parameters (selected-frame) '((font . "Noto Sans Mono-17")))"#,
    );
    assert!(out[0].is_ok(), "second font update failed: {:?}", out[0]);
    let table =
        crate::emacs_core::xfaces::runtime_face_table_from_frame_lisp_faces(&ev, fid, false);
    let default_face = table.merge_faces(&["default"]);
    assert_eq!(
        default_face.family,
        Some(Value::string("Noto Sans Mono")),
        "an explicit unspecified family must not block the font-derived value"
    );
}

#[test]
fn set_face_attribute_height_adopts_the_realized_font_point_height() {
    // GNU records `set_lface_from_font`'s
    // PIXEL_TO_POINT(font->pixel_size * 10, FRAME_RES(f)) in the default
    // face's `:height` slot (src/xfaces.c:2218,6029; src/font.h:579).  The
    // caller's `:height 100` therefore survives on the synchronous path but
    // is replaced by the opened font's point height at the next realization.
    //
    // Oracle (linux-gtk3, Xvfb 100 dpi, pinned fonts): DejaVu Sans Mono at
    // :height 100 opens at 14 px, and `(face-attribute 'default :height)`
    // reads 100 immediately after `set-face-attribute` and 101 after
    // `(redisplay t)`.  The mock host records 160 for its Noto 16 pt face.
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_display_host(Box::new(opened_noto_host()));
    let fid = gui_frame_for_font_change(&mut ev);
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");
    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("height"),
            Value::fixnum(100),
            Value::make_frame(fid.0),
        ],
    )
    .expect("set an explicit default-face height");

    // The redisplay realization forces the opened font's derived height.
    // `sync_runtime_face_table_from_frame_lisp_faces` is the redisplay entry
    // point that calls `realize_default_lisp_face_for_frame` first; the raw
    // table builder only re-derives the vectors it is given.
    crate::emacs_core::xfaces::sync_runtime_face_table_from_frame_lisp_faces(&mut ev, fid);
    let default_face = ev.face_table().merge_faces(&["default"]);
    assert_eq!(
        default_face.height,
        Some(crate::face::FaceHeight::Absolute(160)),
        "realization must replace the explicit height with the opened font's \
         recorded point height"
    );
}

#[test]
fn modify_frame_parameters_font_refreshes_geometry_when_the_host_rejects_resize() {
    // A rejected implied resize leaves no acknowledgement to recompute the
    // window tree. The new character metrics must still be adopted locally
    // at the frame's current pixel allocation.
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let host = opened_noto_host();
    let resized = host.resized.clone();
    host.fail_resize().set(true);
    ev.set_display_host(Box::new(host));
    let fid = gui_frame_for_font_change(&mut ev);
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");
    let before = *ev
        .frame_manager()
        .get(fid)
        .expect("frame")
        .root_window()
        .bounds();

    let out = ev.eval_str_each(
        r#"(modify-frame-parameters (selected-frame) '((font . "Noto Sans Mono-16")))"#,
    );
    assert!(
        out[0].is_ok(),
        "a rejected implied resize must not signal: {:?}",
        out[0]
    );

    let frame = ev.frame_manager().get(fid).expect("frame");
    assert_eq!(
        (frame.width, frame.height),
        (800, 600),
        "a rejected resize must keep the frame's pixel allocation"
    );
    assert_eq!(frame.char_width, 13.0);
    assert_eq!(frame.char_height, 31.0);
    assert_eq!(
        resized.borrow().len(),
        1,
        "the implied resize must have been attempted"
    );
    assert_ne!(
        *frame.root_window().bounds(),
        before,
        "the window tree must adopt the new metrics at the kept allocation"
    );
}

#[test]
fn modify_frame_parameters_font_signals_like_gui_set_font_on_failure() {
    // GNU `gui_set_font' signals `Font NAME is not defined' for a string
    // that cannot be opened and `Invalid font' for any other non-font value.
    // The previous parameter is restored in both cases.
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));
    let fid = gui_frame_for_font_change(&mut ev);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_known_parameter(FrameParam::Font, Value::string("Initial-11"));

    let out = ev.eval_str_each(
        r#"(list
            (condition-case err
                (progn (modify-frame-parameters nil '((font . "No Such Font"))) 'ok)
              (error (car (cdr err))))
            (condition-case err
                (progn (modify-frame-parameters nil '((font . monospace))) 'ok)
              (error (car (cdr err))))
            (frame-parameter nil 'font))"#,
    );
    assert_eq!(
        format_eval_result(&out[0]),
        r#"OK ("Font `No Such Font' is not defined" "Invalid font" "Initial-11")"#
    );
}

#[test]
fn modify_frame_parameters_font_rejects_a_symbol_before_resolution() {
    // GNU gui_set_font signals Invalid font for a symbol and includes the
    // value in the error data. A host that can open fonts must not be asked.
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let host = opened_noto_host();
    let font_requests = host.font_requests().clone();
    ev.set_display_host(Box::new(host));
    let fid = gui_frame_for_font_change(&mut ev);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_known_parameter(FrameParam::Font, Value::string("Initial-11"));
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");

    let out = ev.eval_str_each(
        r#"(list
            (condition-case err
                (progn (modify-frame-parameters nil '((font . monospace))) 'ok)
              (error (cdr err)))
            (condition-case err
                (progn (modify-frame-parameters nil '((font . 42))) 'ok)
              (error (cdr err)))
            (frame-parameter nil 'font))"#,
    );
    assert_eq!(
        format_eval_result(&out[0]),
        r#"OK (("Invalid font" monospace) ("Invalid font" 42) "Initial-11")"#
    );
    assert!(
        font_requests.borrow().is_empty(),
        "a rejected selector must not be opened"
    );
}

#[test]
fn modify_frame_parameters_font_keeps_each_frames_explicit_face() {
    // set_lface_from_font reads the target frame's own lface slot. An
    // explicit family on another frame must not block this frame's font.
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_display_host(Box::new(opened_noto_host()));
    let kept = gui_frame_for_font_change(&mut ev);
    let changed = gui_frame_for_font_change(&mut ev);
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");
    // Materialize the changed frame's face before the other frame's override
    // lands in the shared map.
    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("family"),
            Value::symbol("unspecified"),
            Value::make_frame(changed.0),
        ],
    )
    .expect("materialize the changed frame's family slot");
    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("family"),
            Value::string("Explicit Family"),
            Value::make_frame(kept.0),
        ],
    )
    .expect("set an explicit family on the other frame");
    ev.frame_manager_mut().select_frame(changed);

    let out = ev.eval_str_each(
        r#"(modify-frame-parameters (selected-frame) '((font . "Noto Sans Mono-16")))"#,
    );
    assert!(out[0].is_ok(), "font update failed: {:?}", out[0]);

    let family = |ev: &Context, fid: crate::window::FrameId| {
        crate::emacs_core::xfaces::runtime_face_table_from_frame_lisp_faces(ev, fid, false)
            .merge_faces(&["default"])
            .family
    };
    assert_eq!(
        family(&ev, changed),
        Some(Value::string("Noto Sans Mono")),
        "the changed frame's unspecified family must follow its opened font"
    );
    assert_eq!(
        family(&ev, kept),
        Some(Value::string("Explicit Family")),
        "the other frame's explicit family must stay"
    );
}

#[test]
fn modify_frame_parameters_font_updates_a_previously_seeded_family() {
    // A family written by opening a font is not a user setting. The next
    // font must replace it. The frame has not realized its default face yet,
    // so the first font change fills only unspecified slots (GNU FORCE_P is
    // `default_face_done_p`, false here); that realization then sets the
    // flag, so the following font change forces every font-derived slot.
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_display_host(Box::new(opened_noto_host()));
    let fid = gui_frame_for_font_change(&mut ev);
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");
    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("height"),
            Value::fixnum(1),
            Value::make_frame(fid.0),
        ],
    )
    .expect("set an explicit height equal to the base value");

    let out = ev.eval_str_each(
        r#"(modify-frame-parameters (selected-frame) '((font . "Noto Sans Mono-16")))"#,
    );
    assert!(out[0].is_ok(), "first font update failed: {:?}", out[0]);

    let face = |ev: &Context| {
        crate::emacs_core::xfaces::runtime_face_table_from_frame_lisp_faces(ev, fid, false)
            .merge_faces(&["default"])
    };
    assert_eq!(
        face(&ev).family,
        Some(Value::string("Noto Sans Mono")),
        "the first opened font fills an unset family"
    );
    let explicit_height = face(&ev).height;
    assert_ne!(
        explicit_height,
        Some(crate::face::FaceHeight::Absolute(160)),
        "an explicit base height must not be replaced by the opened font"
    );

    ev.set_display_host(Box::new(RecordingDisplayHost::with_resolved_frame_font(
        resolved_frame_font(
            "Other Mono",
            "OtherMono-Regular",
            180,
            FontPxProbeResult {
                pixel_size: 24,
                height: 33,
                ascent: 24,
                descent: 9,
                max_width: 14,
                space_width: 14,
                average_width: 14,
            },
        ),
    )));
    let out = ev
        .eval_str_each(r#"(modify-frame-parameters (selected-frame) '((font . "Other Mono-18")))"#);
    assert!(out[0].is_ok(), "second font update failed: {:?}", out[0]);
    let face = face(&ev);
    assert_eq!(
        face.family,
        Some(Value::string("Other Mono")),
        "a family seeded by the previous font must follow the new font"
    );
    // The first font update completed this frame's default-face realization
    // (GNU `realize_default_face` sets `default_face_done_p`), so the next
    // font change is forcing and replaces the explicit height with the
    // opened font's recorded point height.
    assert_eq!(
        face.height,
        Some(crate::face::FaceHeight::Absolute(180)),
        "after the first realization the opened font's height replaces the \
         explicit slot"
    );
}

#[test]
fn modify_frame_parameters_font_honors_a_copied_default_face() {
    // `internal-copy-lisp-face` installs the source vector on this frame.
    // A concrete copied family must stick, and a copied `unspecified`
    // height must let the next font fill it. FRAME t copies only the
    // global definition, so it must leave this frame's mask alone.
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_display_host(Box::new(opened_noto_host()));
    let fid = gui_frame_for_font_change(&mut ev);
    let frame = Value::make_frame(fid.0);
    ev.eval_str("(fset 'frame-windows-min-size (lambda (&rest _) 1))")
        .expect("stub the absent window-minimum subr");
    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("source-face"),
            Value::keyword("family"),
            Value::string("Copied Family"),
            frame,
        ],
    )
    .expect("create the source face");
    crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
        &mut ev,
        &[
            Value::symbol("default"),
            Value::keyword("height"),
            Value::fixnum(1),
            frame,
        ],
    )
    .expect("mark an explicit height on this frame");

    let out = ev.eval_str_each(
        r#"(modify-frame-parameters (selected-frame) '((font . "Noto Sans Mono-16")))"#,
    );
    assert!(out[0].is_ok(), "first font update failed: {:?}", out[0]);

    crate::emacs_core::xfaces::builtin_internal_copy_lisp_face(
        &mut ev,
        &[
            Value::symbol("source-face"),
            Value::symbol("default"),
            Value::T,
            Value::NIL,
        ],
    )
    .expect("a global copy must not touch this frame");
    let face = |ev: &Context| {
        crate::emacs_core::xfaces::runtime_face_table_from_frame_lisp_faces(ev, fid, false)
            .merge_faces(&["default"])
    };
    let height_after_global_copy = face(&ev).height;
    assert_ne!(
        height_after_global_copy,
        Some(crate::face::FaceHeight::Absolute(160)),
        "FRAME t must not clear this frame's explicit height"
    );

    crate::emacs_core::xfaces::builtin_internal_copy_lisp_face(
        &mut ev,
        &[
            Value::symbol("source-face"),
            Value::symbol("default"),
            frame,
            Value::NIL,
        ],
    )
    .expect("copy the source face onto this frame's default");
    assert_eq!(
        face(&ev).family,
        Some(Value::string("Copied Family")),
        "the copy installs the source family"
    );

    ev.set_display_host(Box::new(RecordingDisplayHost::with_resolved_frame_font(
        resolved_frame_font(
            "Other Mono",
            "OtherMono-Regular",
            180,
            FontPxProbeResult {
                pixel_size: 24,
                height: 33,
                ascent: 24,
                descent: 9,
                max_width: 14,
                space_width: 14,
                average_width: 14,
            },
        ),
    )));
    let out = ev
        .eval_str_each(r#"(modify-frame-parameters (selected-frame) '((font . "Other Mono-18")))"#);
    assert!(out[0].is_ok(), "second font update failed: {:?}", out[0]);
    let face = face(&ev);
    // This frame's default face was realized by the first font update, so
    // the next font change forces its opened-font family over the copied
    // one (GNU `set_lface_from_font` with `default_face_done_p` true;
    // oracle: an explicit "DejaVu Sans Mono" is replaced by "Ubuntu Mono"
    // after `(modify-frame-parameters nil '((font . "Ubuntu Mono-16")))`).
    assert_eq!(
        face.family,
        Some(Value::string("Other Mono")),
        "the realized default face takes the next opened font's family"
    );
    assert_eq!(
        face.height,
        Some(crate::face::FaceHeight::Absolute(180)),
        "a copied unspecified height must be filled by the next font"
    );
}

#[test]
fn x_create_frame_accepts_text_pixel_size_on_gui_child_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.char_width = 10.0;
        parent.char_height = 20.0;
        parent.font_pixel_size = 20.0;
    }
    ev.frame_manager_mut().select_frame(parent_id);
    let host = RecordingDisplayHost::new();
    let requests = host.realized.clone();
    ev.set_display_host(Box::new(host));

    let text_pixels = |n| Value::cons(Value::symbol("text-pixels"), Value::fixnum(n));
    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("width"), text_pixels(190)),
        Value::cons(Value::symbol("height"), text_pixels(78)),
        Value::cons(Value::symbol("child-frame-border-width"), Value::fixnum(2)),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(created.as_frame_id().expect("child frame"));

    let child = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(requests.borrow().len(), 0);
    // FRAME_TEXT_TO_PIXEL_WIDTH (src/frame.h:1790-1794): 190 text pixels + 2x8 px fringes +
    // the 16 px toolkit scroll-bar area (src/xfns.c:2393-2407) + two 2 px borders.
    assert_eq!(child.width, 226);
    assert_eq!(child.height, 82);
    assert_eq!(child.internal_border_width(), 2);
    assert_eq!(
        *child.root_window().bounds(),
        crate::window::Rect::new(2.0, 2.0, 222.0, 78.0)
    );
}

#[test]
fn modify_frame_parameters_resizes_gui_child_frame_text_pixels() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.char_width = 10.0;
        parent.char_height = 20.0;
        parent.font_pixel_size = 20.0;
    }
    ev.frame_manager_mut().select_frame(parent_id);
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));

    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("width"), Value::fixnum(1)),
        Value::cons(Value::symbol("height"), Value::fixnum(1)),
        Value::cons(Value::symbol("child-frame-border-width"), Value::fixnum(2)),
        Value::cons(Value::symbol("vertical-scroll-bars"), Value::NIL),
        Value::cons(Value::symbol("left-fringe"), Value::fixnum(0)),
        Value::cons(Value::symbol("right-fringe"), Value::fixnum(0)),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(created.as_frame_id().expect("child frame"));
    let text_pixels = |n| Value::cons(Value::symbol("text-pixels"), Value::fixnum(n));
    let alist = Value::list(vec![
        Value::cons(Value::symbol("width"), text_pixels(190)),
        Value::cons(Value::symbol("height"), text_pixels(78)),
    ]);

    crate::emacs_core::frame::builtin_modify_frame_parameters(&mut ev, &[created, alist])
        .expect("modify-frame-parameters");

    let child = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(child.width, 194);
    assert_eq!(child.height, 82);
    assert_eq!(child.internal_border_width(), 2);
    assert_eq!(
        *child.root_window().bounds(),
        crate::window::Rect::new(2.0, 2.0, 190.0, 78.0)
    );
}

#[test]
fn modify_frame_parameters_resolves_child_fractional_size_before_position() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 624, 648, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.char_width = 8.0;
        parent.char_height = 16.0;
        parent.font_pixel_size = 16.0;
    }
    ev.frame_manager_mut().select_frame(parent_id);
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));

    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("width"), Value::fixnum(10)),
        Value::cons(Value::symbol("height"), Value::fixnum(1)),
        Value::cons(Value::symbol("child-frame-border-width"), Value::fixnum(3)),
        Value::cons(Value::symbol("left-fringe"), Value::fixnum(0)),
        Value::cons(Value::symbol("right-fringe"), Value::fixnum(0)),
        Value::cons(Value::symbol("vertical-scroll-bars"), Value::NIL),
        Value::cons(Value::symbol("horizontal-scroll-bars"), Value::NIL),
        Value::cons(Value::symbol("minibuffer"), Value::symbol("only")),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);
    let child = ev
        .with_local_display_host_opt(|ev, xf_host| {
            let (xf_frames, mut xf_buffers) = ev.frame_manager_and_buffer_view_mut();
            super::x_create_frame_impl(xf_frames, &mut xf_buffers, xf_host, &vec![params], false)
        })
        .expect("x-create-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));

    let alist = Value::list(vec![
        Value::cons(Value::symbol("width"), Value::make_float(0.5)),
        Value::cons(Value::symbol("height"), Value::fixnum(1)),
        Value::cons(Value::symbol("left"), Value::make_float(0.5)),
        Value::cons(Value::symbol("top"), Value::make_float(0.0)),
    ]);
    crate::emacs_core::frame::builtin_modify_frame_parameters(&mut ev, &[child, alist])
        .expect("modify-frame-parameters");

    let child_native_width =
        crate::emacs_core::frame::builtin_frame_native_width(&mut ev, &[child])
            .expect("frame-native-width");
    let child_frame = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(
        (
            child_native_width,
            child_frame.left_pos,
            child_frame.top_pos
        ),
        (Value::fixnum(312), 156, 0)
    );
}

#[test]
fn delete_frame_removes_gui_child_overlay_from_display_host() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("x")));
        parent.char_width = 10.0;
        parent.char_height = 20.0;
        parent.font_pixel_size = 20.0;
    }
    ev.frame_manager_mut().select_frame(parent_id);
    let host = RecordingDisplayHost::new();
    let removed_child_frames = host.removed_child_frames.clone();
    ev.set_display_host(Box::new(host));

    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("width"), Value::fixnum(20)),
        Value::cons(Value::symbol("height"), Value::fixnum(5)),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(created.as_frame_id().expect("child frame id"));

    crate::emacs_core::frame::builtin_delete_frame(&mut ev, &[created])
        .expect("delete child frame");

    assert!(ev.frame_manager().get(child_id).is_none());
    assert_eq!(*removed_child_frames.borrow(), vec![child_id]);
}

#[test]
fn make_frame_invisible_removes_gui_child_overlay_from_display_host() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.char_width = 10.0;
        parent.char_height = 20.0;
        parent.font_pixel_size = 20.0;
    }
    ev.frame_manager_mut().select_frame(parent_id);
    let host = RecordingDisplayHost::new();
    let removed_child_frames = host.removed_child_frames.clone();
    ev.set_display_host(Box::new(host));

    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("width"), Value::fixnum(20)),
        Value::cons(Value::symbol("height"), Value::fixnum(5)),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(created.as_frame_id().expect("child frame id"));

    crate::emacs_core::frame::builtin_make_frame_invisible(&mut ev, &[created])
        .expect("make child frame invisible");

    let child = ev
        .frame_manager()
        .get(child_id)
        .expect("child frame remains live");
    assert_eq!(child.visibility, crate::window::FrameVisibility::Invisible);
    assert_eq!(*removed_child_frames.borrow(), vec![child_id]);
}

#[test]
fn make_frame_visible_shows_gui_child_overlay_from_display_host() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.char_width = 10.0;
        parent.char_height = 20.0;
        parent.font_pixel_size = 20.0;
    }
    ev.frame_manager_mut().select_frame(parent_id);
    let host = RecordingDisplayHost::new();
    let shown_child_frames = host.shown_child_frames.clone();
    ev.set_display_host(Box::new(host));

    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("width"), Value::fixnum(20)),
        Value::cons(Value::symbol("height"), Value::fixnum(5)),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(created.as_frame_id().expect("child frame id"));

    crate::emacs_core::frame::builtin_make_frame_invisible(&mut ev, &[created])
        .expect("make child frame invisible");
    crate::emacs_core::frame::builtin_make_frame_visible(&mut ev, &[created])
        .expect("make child frame visible");

    let child = ev
        .frame_manager()
        .get(child_id)
        .expect("child frame remains live");
    assert_eq!(child.visibility, crate::window::FrameVisibility::Visible);
    assert_eq!(*shown_child_frames.borrow(), vec![child_id]);
}

#[test]
fn delete_frame_destroys_top_level_gui_window_from_display_host() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let first_id = ev
        .frame_manager_mut()
        .create_frame("first", 960, 640, scratch);
    let second_id = ev
        .frame_manager_mut()
        .create_frame("second", 800, 500, scratch);
    for frame_id in [first_id, second_id] {
        ev.frame_manager_mut()
            .get_mut(frame_id)
            .expect("gui frame")
            .set_window_system(Some(Value::symbol("x")));
    }
    ev.frame_manager_mut().select_frame(first_id);
    let host = RecordingDisplayHost::new();
    let destroyed_gui_frames = host.destroyed_gui_frames.clone();
    let removed_child_frames = host.removed_child_frames.clone();
    ev.set_display_host(Box::new(host));

    crate::emacs_core::frame::builtin_delete_frame(&mut ev, &[Value::make_frame(second_id.0)])
        .expect("delete top-level gui frame");

    assert!(ev.frame_manager().get(first_id).is_some());
    assert!(ev.frame_manager().get(second_id).is_none());
    assert_eq!(*destroyed_gui_frames.borrow(), vec![second_id]);
    assert!(removed_child_frames.borrow().is_empty());
}

/// GNU `delete_frame` (`src/frame.c:2811-2822`): on macOS (Cocoa) the frame
/// selected instead becomes the key window strictly BEFORE the deleted window
/// is destroyed. Real Cocoa frames carry `GraphicalBackend::Cocoa` with the
/// `neo` window-system symbol; other backends leave key selection to the WM.
#[test]
fn delete_frame_makes_the_replacement_key_only_on_ns() {
    use crate::test_utils::window_cmds_host::RecordedHostEvent;
    use crate::window::{DisplayFrameExt, FrameDisplayIdentity};
    use neovm_eval::emacs_core::eval::frame_host::{
        FrameFocusActivation, FrameFocusTarget, FrameHostRequest,
    };
    use neovm_eval::emacs_core::eval::{GuiFrameFocusActivation, GuiFrameFocusTarget};

    crate::test_utils::init_test_tracing();

    // `KeyWindowOnly` must defer cancellation like `Destroy` so a worker quit
    // cannot abort `delete-frame` after moving selection.
    assert!(
        FrameHostRequest::Focus {
            target: FrameFocusTarget::TopLevel { frame: 1 },
            activation: FrameFocusActivation::KeyWindowOnly,
        }
        .defers_cancellation()
    );
    for cancellable in [
        FrameFocusActivation::Activate,
        FrameFocusActivation::ActivateNoRaise,
        FrameFocusActivation::LogicalOnly,
    ] {
        assert!(
            !FrameHostRequest::Focus {
                target: FrameFocusTarget::TopLevel { frame: 1 },
                activation: cancellable,
            }
            .defers_cancellation(),
            "{cancellable:?} should remain cancellable"
        );
    }

    let cases = [
        (
            "cocoa-neo-selected",
            "neo",
            FrameDisplayIdentity::cocoa("macmini.local"),
            true,
            true,
        ),
        (
            "cocoa-neo-unselected",
            "neo",
            FrameDisplayIdentity::cocoa("macmini.local"),
            false,
            false,
        ),
        (
            "synthetic-ns-selected",
            "ns",
            FrameDisplayIdentity::None,
            true,
            true,
        ),
        (
            "wayland-neo-selected",
            "neo",
            FrameDisplayIdentity::wayland("wayland-0"),
            true,
            false,
        ),
        (
            "x11-x-selected",
            "x",
            FrameDisplayIdentity::x11(":0"),
            true,
            false,
        ),
    ];

    for (label, window_system, identity, delete_selected, expect_key_handoff) in cases {
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        let scratch = ev.edit.buffers.create_buffer("*scratch*");
        let [kept, deleted] = ["kept", "deleted"].map(|name| {
            let id = ev.frame_manager_mut().create_frame(name, 800, 500, scratch);
            let frame = ev.frame_manager_mut().get_mut(id).expect("gui frame");
            frame.set_window_system(Some(Value::symbol(window_system)));
            frame.set_display_identity(identity.clone());
            id
        });
        ev.frame_manager_mut()
            .select_frame(if delete_selected { deleted } else { kept });
        let host = RecordingDisplayHost::new();
        let focus_requests = host.focus_requests.clone();
        let events = host.events.clone();
        ev.set_display_host(Box::new(host));

        crate::emacs_core::frame::builtin_delete_frame(&mut ev, &[Value::make_frame(deleted.0)])
            .expect("delete frame");

        if expect_key_handoff {
            assert_eq!(
                *focus_requests.borrow(),
                vec![(
                    GuiFrameFocusTarget::TopLevel(kept),
                    GuiFrameFocusActivation::KeyWindowOnly,
                )],
                "{label}"
            );
            let log = events.borrow();
            let key_pos = log
                .iter()
                .position(|event| {
                    *event
                        == RecordedHostEvent::Focus {
                            target: GuiFrameFocusTarget::TopLevel(kept),
                            activation: GuiFrameFocusActivation::KeyWindowOnly,
                        }
                })
                .expect("KeyWindowOnly focus recorded");
            let destroy_pos = log
                .iter()
                .position(|event| *event == RecordedHostEvent::Destroy(deleted))
                .expect("Destroy recorded");
            assert!(
                key_pos < destroy_pos,
                "{label}: KeyWindowOnly must precede Destroy ({log:?})"
            );
        } else {
            assert!(focus_requests.borrow().is_empty(), "{label}");
        }
    }
}

#[test]
fn later_frame_width_uses_opened_font_and_full_non_text_width() {
    crate::test_utils::init_test_tracing();

    // Case 1: fringes wider than the requested text width must not undercount
    // reserved chrome through `frame_text_width_pixels`'s 1-pixel clamp.
    {
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        let scratch = ev.edit.buffers.create_buffer("*scratch*");
        let opening = ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
        {
            let frame = ev.frame_manager_mut().get_mut(opening).expect("opening");
            frame.set_window_system(Some(Value::symbol("neo")));
            frame.char_width = 8.0;
            frame.char_height = 16.0;
            frame.font_pixel_size = 16.0;
        }
        ev.frame_manager_mut().select_frame(opening);
        let host = RecordingDisplayHost::new();
        host.opening_state.set(Some(Err(opening)));
        ev.set_display_host(Box::new(host));

        let params = Value::list(vec![
            Value::cons(Value::symbol("width"), Value::fixnum(10)),
            Value::cons(Value::symbol("height"), Value::fixnum(10)),
            Value::cons(Value::symbol("left-fringe"), Value::fixnum(200)),
            Value::cons(Value::symbol("right-fringe"), Value::fixnum(200)),
        ]);
        let created =
            super::builtin_x_create_frame(&mut ev, &[params]).expect("create narrow frame");
        let fid = crate::window::FrameId(created.as_frame_id().expect("frame id"));
        let frame = ev.frame_manager().get(fid).expect("created frame");
        let expected_text_width = 80;
        assert_eq!(
            frame.width,
            expected_text_width + frame.non_text_width(),
            "frame.width must preserve full text width plus wide fringes"
        );
        assert_eq!(
            crate::emacs_core::window_cmds::frame_text_width_pixels(frame),
            expected_text_width
        );
    }

    // Case 2: an explicit wider font opened on the new frame must determine
    // the pixel width of a requested column count, not the selected frame's
    // narrower char_width.
    {
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        let scratch = ev.edit.buffers.create_buffer("*scratch*");
        let opening = ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
        {
            let frame = ev.frame_manager_mut().get_mut(opening).expect("opening");
            frame.set_window_system(Some(Value::symbol("neo")));
            frame.char_width = 8.0;
            frame.char_height = 16.0;
            frame.font_pixel_size = 16.0;
        }
        ev.frame_manager_mut().select_frame(opening);
        let host = opened_noto_host();
        host.opening_state.set(Some(Err(opening)));
        ev.set_display_host(Box::new(host));

        let params = Value::list(vec![
            Value::cons(Value::symbol("font"), Value::string("Noto Sans Mono-16")),
            Value::cons(Value::symbol("width"), Value::fixnum(40)),
            Value::cons(Value::symbol("height"), Value::fixnum(10)),
        ]);
        let created =
            super::builtin_x_create_frame(&mut ev, &[params]).expect("create wide-font frame");
        let fid = crate::window::FrameId(created.as_frame_id().expect("frame id"));
        let frame = ev.frame_manager().get(fid).expect("created frame");
        assert_eq!(frame.char_width, 13.0);
        let expected_text_width = 40 * 13;
        assert_eq!(frame.width, expected_text_width + frame.non_text_width());
        assert_eq!(
            crate::emacs_core::window_cmds::frame_text_width_pixels(frame),
            expected_text_width
        );
    }
}

/// A child frame has no native window here, so changing `parent-frame` has to
/// create or destroy one. GNU changes the parent of the window it has
/// (`src/nsterm.m:1996`).
#[test]
fn parent_frame_change_creates_and_destroys_the_native_window() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let [root, other, moved] = ["root", "other", "moved"].map(|name| {
        let id = ev.frame_manager_mut().create_frame(name, 800, 500, scratch);
        let frame = ev.frame_manager_mut().get_mut(id).expect("gui frame");
        frame.set_window_system(Some(Value::symbol("ns")));
        id
    });
    ev.frame_manager_mut().select_frame(root);
    let host = RecordingDisplayHost::new();
    let destroyed = host.destroyed_gui_frames.clone();
    let removed = host.removed_child_frames.clone();
    let shown = host.shown_child_frames.clone();
    let realized = host.realized.clone();
    let positions = host.positions.clone();
    ev.set_display_host(Box::new(host));
    let mut set_parent = |parent: Value| {
        crate::emacs_core::frame::builtin_modify_frame_parameters(
            &mut ev,
            &[
                Value::make_frame(moved.0),
                Value::list(vec![Value::cons(Value::symbol("parent-frame"), parent)]),
            ],
        )
    };

    set_parent(Value::make_frame(root.0)).expect("make a child frame");
    assert_eq!(*destroyed.borrow(), vec![moved]);
    assert_eq!(*shown.borrow(), vec![moved]);
    assert!(removed.borrow().is_empty());

    // The same parent again asks the host for nothing.
    set_parent(Value::make_frame(root.0)).expect("keep the parent");
    assert_eq!(shown.borrow().len(), 1);

    set_parent(Value::make_frame(other.0)).expect("change the parent");
    assert_eq!(*removed.borrow(), vec![moved]);
    assert_eq!(*shown.borrow(), vec![moved, moved]);
    assert!(realized.borrow().is_empty());

    set_parent(Value::NIL).expect("make a top-level frame");
    assert_eq!(*removed.borrow(), vec![moved, moved]);
    let requested: Vec<_> = realized.borrow().iter().map(|r| r.frame_id).collect();
    assert_eq!(requested, vec![moved]);
    assert_eq!(
        *positions.borrow(),
        vec![(moved, WindowPlacement::at(0, 0))]
    );
    assert_eq!(destroyed.borrow().len(), 1);
}

#[test]
fn parent_frame_change_preserves_policy_and_resumes_failed_host_transitions() {
    use neovm_eval::emacs_core::eval::data::window_state::GuiFrameHostParentState;

    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let [root, moved] = ["root", "moved"].map(|name| {
        let id = ev.frame_manager_mut().create_frame(name, 800, 500, scratch);
        let frame = ev.frame_manager_mut().get_mut(id).expect("gui frame");
        frame.set_window_system(Some(Value::symbol("x")));
        id
    });
    ev.frame_manager_mut().select_frame(root);
    ev.set_variable("x-no-window-manager", Value::T);
    {
        let frame = ev.frame_manager_mut().get_mut(moved).expect("moved frame");
        frame.undecorated = true;
        frame.set_known_parameter(FrameParam::Undecorated, Value::T);
    }

    let host = RecordingDisplayHost::new();
    let fail_remove_child = host.fail_remove_child.clone();
    let fail_realize = host.fail_realize.clone();
    let fail_focus_sync = host.fail_focus_sync.clone();
    let removed = host.removed_child_frames.clone();
    let realized = host.realized.clone();
    let positions = host.positions.clone();
    ev.set_display_host(Box::new(host));

    let set_parent = |ev: &mut Context, parent: Value| {
        crate::emacs_core::frame::builtin_modify_frame_parameters(
            ev,
            &[
                Value::make_frame(moved.0),
                Value::list(vec![Value::cons(Value::symbol("parent-frame"), parent)]),
            ],
        )
    };

    // Move to child normally first.
    set_parent(&mut ev, Value::make_frame(root.0)).expect("make child");
    assert_eq!(
        ev.frame_manager().get(moved).unwrap().host_parent_state,
        GuiFrameHostParentState::Synced
    );

    // 1. Fail teardown (`RemoveChild`) on detach to top-level.
    fail_remove_child.set(true);
    set_parent(&mut ev, Value::NIL).expect_err("teardown failure propagates");
    assert_eq!(
        ev.frame_manager().get(moved).unwrap().host_parent_state,
        GuiFrameHostParentState::NeedsTeardown {
            previous_parent: Some(root),
        }
    );
    assert_eq!(removed.borrow().len(), 1);
    assert!(realized.borrow().is_empty());

    // 2. Allow teardown to succeed, but fail `Realize`.
    fail_remove_child.set(false);
    fail_realize.set(true);
    set_parent(&mut ev, Value::NIL).expect_err("realize failure propagates");
    assert_eq!(
        ev.frame_manager().get(moved).unwrap().host_parent_state,
        GuiFrameHostParentState::Detached {
            previous_parent: Some(root),
        }
    );
    assert_eq!(removed.borrow().len(), 2);
    assert!(realized.borrow().is_empty());

    // 3. Allow `Realize` + `Position`/alpha/chrome to succeed, but fail
    // `sync_gui_frame_focus_redirects`: must remain at `NeedsFocusRedirectSync`
    // rather than prematurely marking `Synced`.
    fail_realize.set(false);
    fail_focus_sync.set(true);
    set_parent(&mut ev, Value::NIL).expect_err("focus redirect failure propagates");
    assert_eq!(
        ev.frame_manager().get(moved).unwrap().host_parent_state,
        GuiFrameHostParentState::NeedsFocusRedirectSync {
            previous_parent: Some(root),
        }
    );
    assert_eq!(
        removed.borrow().len(),
        2,
        "retry from Detached must not repeat completed RemoveChild"
    );
    assert_eq!(realized.borrow().len(), 1);
    assert_eq!(positions.borrow().len(), 1);

    // 4. Retry with the same `nil` parent once focus sync succeeds: must skip
    // `RemoveChild`, `Realize`, and `Position`, and finish `Synced`.
    fail_focus_sync.set(false);
    set_parent(&mut ev, Value::NIL).expect("same-value retry finishes focus sync");
    assert_eq!(
        ev.frame_manager().get(moved).unwrap().host_parent_state,
        GuiFrameHostParentState::Synced
    );
    assert_eq!(removed.borrow().len(), 2);
    let requests = realized.borrow();
    assert_eq!(
        requests.len(),
        1,
        "retry from NeedsFocusRedirectSync must not repeat Realize"
    );
    assert_eq!(
        positions.borrow().len(),
        1,
        "retry from NeedsFocusRedirectSync must not repeat Position"
    );
    assert_eq!(requests[0].frame_id, moved);
    assert!(
        requests[0].override_redirect,
        "x-no-window-manager must propagate to replacement top-level window"
    );
    assert!(
        !requests[0].decorated,
        "undecorated must propagate to replacement top-level window"
    );
}

/// The insets belong to the window. The next window reports its own only when
/// it has some.
#[test]
fn new_child_frame_drops_the_insets_of_its_old_window() {
    use neovm_value::display_vocab::NativeFrameInsets;
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let [root, moved] = ["root", "moved"].map(|name| {
        let id = ev.frame_manager_mut().create_frame(name, 800, 500, scratch);
        let frame = ev.frame_manager_mut().get_mut(id).expect("gui frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        assert!(frame.apply_host_native_frame_insets(NativeFrameInsets::new(0, 32, 0, 0)));
        id
    });
    ev.frame_manager_mut().select_frame(root);
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));
    crate::emacs_core::frame::builtin_modify_frame_parameters(
        &mut ev,
        &[
            Value::make_frame(moved.0),
            Value::list(vec![Value::cons(
                Value::symbol("parent-frame"),
                Value::make_frame(root.0),
            )]),
        ],
    )
    .expect("make a child frame");
    let insets = |id| {
        ev.frame_manager()
            .get(id)
            .expect("frame")
            .effective_native_frame_insets()
    };
    assert_eq!(insets(moved), NativeFrameInsets::ZERO);
    assert!(
        ev.frame_manager()
            .get(moved)
            .expect("moved")
            .native_window()
            .is_none()
    );
    assert_eq!(insets(root), NativeFrameInsets::new(0, 32, 0, 0));
}

/// A superseded parked `Destroy` must not wipe fresh insets published by a
/// replacement top-level window, and late host inset events must be ignored
/// while a frame is a child or detached from its native window.
#[test]
fn superseded_teardown_and_late_host_insets_respect_window_ownership() {
    use neovm_eval::emacs_core::eval::data::window_state::GuiFrameHostParentState;
    use neovm_value::display_vocab::NativeFrameInsets;

    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let root = ev
        .frame_manager_mut()
        .create_frame("root", 800, 500, scratch);
    let moved = ev
        .frame_manager_mut()
        .create_frame("moved", 800, 500, scratch);
    for id in [root, moved] {
        let frame = ev.frame_manager_mut().get_mut(id).expect("gui frame");
        frame.set_window_system(Some(Value::symbol("neo")));
    }

    let fresh_insets = NativeFrameInsets::new(0, 44, 0, 0);
    let old_insets = NativeFrameInsets::new(0, 32, 0, 0);

    // 1. Superseded parked Destroy: epoch moved on and a replacement top-level
    // window already reported fresh insets; finishing the stale teardown must
    // return false and preserve both Synced state and fresh_insets.
    {
        let frame = ev.frame_manager_mut().get_mut(moved).expect("moved");
        frame.host_parent_epoch = 2;
        frame.host_parent_state = GuiFrameHostParentState::Synced;
        frame.parent_frame = Value::NIL;
        assert!(frame.apply_host_native_frame_insets(fresh_insets));
        assert!(!frame.finish_host_parent_teardown(1, None));
        assert_eq!(frame.host_parent_state, GuiFrameHostParentState::Synced);
        assert_eq!(frame.effective_native_frame_insets(), fresh_insets);
        assert_eq!(
            frame.native_window().map(|w| w.insets()),
            Some(fresh_insets)
        );
    }

    // 2. Owned child teardown (`previous_parent == Some(root)`) does not clear
    // insets unconditionally; owned native-window teardown (`None`) drops
    // native_window state completely.
    {
        let frame = ev.frame_manager_mut().get_mut(moved).expect("moved");
        frame.host_parent_epoch = 3;
        frame.host_parent_state = GuiFrameHostParentState::NeedsTeardown {
            previous_parent: None,
        };
        assert!(frame.finish_host_parent_teardown(3, None));
        assert_eq!(
            frame.host_parent_state,
            GuiFrameHostParentState::Detached {
                previous_parent: None,
            }
        );
        assert!(frame.native_window().is_none());
        assert_eq!(
            frame.effective_native_frame_insets(),
            NativeFrameInsets::ZERO
        );
    }

    // 3. Late queued WindowFrameInsetsChanged events are ignored while
    // Detached, NeedsTeardown, or attached as a child frame, and accepted once
    // back to a live top-level native window.
    {
        let frame = ev.frame_manager_mut().get_mut(moved).expect("moved");
        assert!(!frame.owns_live_native_window());
        assert!(!frame.apply_host_native_frame_insets(old_insets));
        assert!(frame.native_window().is_none());
        assert_eq!(
            frame.effective_native_frame_insets(),
            NativeFrameInsets::ZERO
        );

        frame.parent_frame = Value::make_frame(root.0);
        frame.host_parent_state = GuiFrameHostParentState::Synced;
        assert!(!frame.owns_live_native_window());
        assert!(!frame.apply_host_native_frame_insets(old_insets));
        assert!(frame.native_window().is_none());
        assert_eq!(
            frame.effective_native_frame_insets(),
            NativeFrameInsets::ZERO
        );

        // Child frame in NeedsFocusRedirectSync still owns no native window.
        frame.host_parent_state = GuiFrameHostParentState::NeedsFocusRedirectSync {
            previous_parent: None,
        };
        assert!(!frame.owns_live_native_window());
        assert!(!frame.apply_host_native_frame_insets(old_insets));
        assert!(frame.native_window().is_none());
        assert_eq!(
            frame.effective_native_frame_insets(),
            NativeFrameInsets::ZERO
        );

        // Restoring top-level ownership allows fresh host insets again across
        // both NeedsTopLevelSync and NeedsFocusRedirectSync (e.g. if focus
        // redirect sync fails transiently after the replacement window is live).
        frame.parent_frame = Value::NIL;
        frame.host_parent_state = GuiFrameHostParentState::NeedsTopLevelSync {
            previous_parent: Some(root),
        };
        assert!(frame.owns_live_native_window());
        assert!(frame.apply_host_native_frame_insets(fresh_insets));
        assert_eq!(frame.effective_native_frame_insets(), fresh_insets);

        frame.clear_native_window_insets();
        frame.host_parent_state = GuiFrameHostParentState::NeedsFocusRedirectSync {
            previous_parent: Some(root),
        };
        assert!(frame.owns_live_native_window());
        assert!(frame.apply_host_native_frame_insets(fresh_insets));
        assert_eq!(frame.effective_native_frame_insets(), fresh_insets);
    }
}

/// GNU `store_frame_param` (`src/frame.c:3939-3943`).
#[test]
fn parent_frame_has_to_be_a_live_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let [root, child, dead] = ["root", "child", "dead"]
        .map(|name| ev.frame_manager_mut().create_frame(name, 800, 500, scratch));
    ev.frame_manager_mut().select_frame(root);
    let mut set_parent = |parent: Value| {
        crate::emacs_core::frame::builtin_modify_frame_parameters(
            &mut ev,
            &[
                Value::make_frame(child.0),
                Value::list(vec![Value::cons(Value::symbol("parent-frame"), parent)]),
            ],
        )
    };
    set_parent(Value::make_frame(root.0)).expect("make a child frame");
    set_parent(Value::symbol("x")).expect_err("a symbol is no frame");
    let dead_value = Value::make_frame(dead.0);
    crate::emacs_core::frame::builtin_delete_frame(&mut ev, &[dead_value]).expect("delete");
    crate::emacs_core::frame::builtin_modify_frame_parameters(
        &mut ev,
        &[
            Value::make_frame(child.0),
            Value::list(vec![Value::cons(Value::symbol("parent-frame"), dead_value)]),
        ],
    )
    .expect_err("a dead frame is no parent");
    assert_eq!(
        ev.frame_manager().frame_parent_id(child),
        Some(root),
        "a refused parent changes nothing"
    );
}

#[test]
fn delete_parent_frame_cascades_to_gui_child_overlays() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let parent_id = ev
        .frame_manager_mut()
        .create_frame("parent", 960, 640, scratch);
    let other_id = ev
        .frame_manager_mut()
        .create_frame("other", 960, 640, scratch);
    {
        let parent = ev
            .frame_manager_mut()
            .get_mut(parent_id)
            .expect("parent frame");
        parent.set_window_system(Some(Value::symbol("x")));
        parent.char_width = 10.0;
        parent.char_height = 20.0;
        parent.font_pixel_size = 20.0;
    }
    ev.frame_manager_mut().select_frame(parent_id);
    let host = RecordingDisplayHost::new();
    let removed_child_frames = host.removed_child_frames.clone();
    ev.set_display_host(Box::new(host));

    let params = Value::list(vec![
        Value::cons(
            Value::symbol("parent-frame"),
            Value::make_frame(parent_id.0),
        ),
        Value::cons(Value::symbol("width"), Value::fixnum(20)),
        Value::cons(Value::symbol("height"), Value::fixnum(5)),
        Value::cons(Value::symbol("minibuffer"), Value::NIL),
    ]);
    crate::test_utils::window_cmds_host::register_startup_minibuffer_frame(&mut ev, parent_id);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let child_id = crate::window::FrameId(created.as_frame_id().expect("child frame id"));

    crate::emacs_core::frame::builtin_delete_frame(&mut ev, &[Value::make_frame(parent_id.0)])
        .expect("delete parent frame");

    assert!(ev.frame_manager().get(parent_id).is_none());
    assert!(ev.frame_manager().get(child_id).is_none());
    assert!(ev.frame_manager().get(other_id).is_some());
    assert_eq!(*removed_child_frames.borrow(), vec![child_id]);
}

/// GNU `gui_figure_window_size` (`src/frame.c:6708`): `width` counts text
/// columns, and `left` and `top` place the window.
#[test]
fn x_create_frame_gives_a_later_window_its_columns_and_position() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let first = ev
        .frame_manager_mut()
        .create_frame("first", 960, 640, scratch);
    ev.frame_manager_mut()
        .get_mut(first)
        .expect("first frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);
    let host = RecordingDisplayHost::new();
    let realized = host.realized.clone();
    let positions = host.positions.clone();
    ev.set_display_host(Box::new(host));

    let mut create = |parameters: &[(&'static str, i64)]| {
        let mut params = vec![
            Value::cons(Value::symbol("name"), Value::string("GUI")),
            Value::cons(Value::symbol("width"), Value::fixnum(40)),
            Value::cons(Value::symbol("height"), Value::fixnum(10)),
            Value::cons(Value::symbol("left-fringe"), Value::fixnum(8)),
            Value::cons(Value::symbol("right-fringe"), Value::fixnum(8)),
        ];
        params.extend(
            parameters
                .iter()
                .map(|(name, value)| Value::cons(Value::symbol(*name), Value::fixnum(*value))),
        );
        let created =
            super::builtin_x_create_frame(&mut ev, &[Value::list(params)]).expect("x-create-frame");
        crate::window::FrameId(created.as_frame_id().expect("frame"))
    };
    let placed = create(&[("left", 500), ("top", 400)]);
    let unplaced = create(&[]);

    for id in [placed, unplaced] {
        let frame = ev.frame_manager().get(id).expect("created frame");
        assert_eq!(
            super::frame_text_width_pixels(frame),
            40 * frame.char_width as u32
        );
        let requests = realized.borrow();
        let request = requests
            .iter()
            .find(|request| request.frame_id == id)
            .expect("window request");
        assert_eq!(request.width, frame.width);
    }
    assert_eq!(
        *positions.borrow(),
        vec![(placed, WindowPlacement::at(500, 400))]
    );
}

/// GNU `gui_figure_window_size` (`src/frame.c`): a new frame's negative
/// `left` counts from the right edge, and an edge that is not given is zero.
#[test]
fn a_new_gui_frame_passes_far_edges_to_its_window() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let host = RecordingDisplayHost::new();
    let positions = host.positions.clone();
    ev.set_display_host(Box::new(host));
    let mut create = |left: Option<i64>, top: Option<i64>| {
        let params = [("left", left), ("top", top)]
            .into_iter()
            .filter_map(|(name, value)| {
                value.map(|value| Value::cons(Value::symbol(name), Value::fixnum(value)))
            })
            .collect();
        super::builtin_x_create_frame(&mut ev, &[Value::list(params)]).expect("x-create-frame");
    };
    create(Some(-10), Some(-20));
    create(Some(-10), None);
    create(None, Some(-20));
    let near = WindowEdgeOffset::Near;
    let far = WindowEdgeOffset::Far;
    let placed: Vec<_> = positions
        .borrow()
        .iter()
        .map(|(_, placement)| (placement.left, placement.top))
        .collect();
    assert_eq!(
        placed,
        vec![
            (far(-10), far(-20)),
            (far(-10), near(0)),
            (near(0), far(-20)),
        ]
    );
}

/// `ns_set_offset` (`src/nsterm.m`) does not record the sign, so on Cocoa
/// `set-frame-position` takes a negative offset literally; X11 and W32 count
/// it from the far edge.  GNU reports a position off the near edge as
/// `(+ N)`, which `modify-frame-parameters` reads back as the same place.
#[test]
fn set_frame_position_is_literal_on_cocoa() {
    for (window_system, left) in [
        ("ns", WindowEdgeOffset::Near(-30)),
        ("x", WindowEdgeOffset::Far(-30)),
    ] {
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        let buf = ev.buffer_manager_mut().create_buffer("*scratch*");
        let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
        ev.frame_manager_mut()
            .get_mut(root)
            .unwrap()
            .set_window_system(Some(Value::symbol(window_system)));
        let host = RecordingDisplayHost::new();
        let positions = host.positions.clone();
        ev.set_display_host(Box::new(host));
        ev.eval_str("(set-frame-position nil -30 40)")
            .expect("set-frame-position");
        let top = WindowEdgeOffset::Near(40);
        assert_eq!(
            *positions.borrow(),
            vec![(root, WindowPlacement { left, top })],
            "{window_system}"
        );
        let reported = ev
            .eval_str(
                "(and (equal (frame-parameter nil 'left) '(+ -30)) \
                      (equal (frame-parameter nil 'top) 40))",
            )
            .expect("frame-parameter");
        assert_eq!(reported, Value::T, "{window_system}");
    }
}

#[test]
fn x_create_frame_reserves_tab_bar_space_above_root_window() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev
        .frame_manager_mut()
        .create_frame("bootstrap", 960, 640, scratch);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("bootstrap frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);

    let params = Value::list(vec![
        Value::cons(Value::symbol("name"), Value::string("GUI")),
        Value::cons(Value::symbol("width"), Value::fixnum(80)),
        Value::cons(Value::symbol("height"), Value::fixnum(25)),
        // Isolate tab-bar space from the GUI menu/tool bars enabled by default.
        Value::cons(Value::symbol("menu-bar-lines"), Value::fixnum(0)),
        Value::cons(Value::symbol("tool-bar-lines"), Value::fixnum(0)),
        Value::cons(Value::symbol("tab-bar-lines"), Value::fixnum(1)),
        // Isolate the tab band from the mode-derived defaults installed at
        // frame creation; menu/tool bars have their own geometry tests.
        Value::cons(Value::symbol("menu-bar-lines"), Value::fixnum(0)),
        Value::cons(Value::symbol("tool-bar-lines"), Value::fixnum(0)),
    ]);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");

    let created_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    let frame = ev.frame_manager().get(created_id).expect("created frame");

    assert_eq!(frame.tab_bar_height, 16);
    // The root window starts inside the platform's internal border.
    let border = crate::window::GUI_DEFAULT_INTERNAL_BORDER_WIDTH as f32;
    // 80 columns of text, with the fringes and the scroll bar beside them.
    assert_eq!(super::frame_text_width_pixels(frame), 640);
    let width = frame.width as f32 - 2.0 * border;
    assert!(width > 640.0);
    assert_eq!(
        *frame.root_window().bounds(),
        crate::window::Rect::new(border, 16.0 + border, width, 368.0)
    );
    assert_eq!(
        *frame.minibuffer_leaf.as_ref().expect("minibuffer").bounds(),
        crate::window::Rect::new(border, 384.0 + border, width, 16.0)
    );
}

#[test]
fn x_create_frame_realizes_the_gui_frame_make_frame_delegates_to() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev
        .frame_manager_mut()
        .create_frame("bootstrap", 960, 640, scratch);
    {
        let frame = ev
            .frame_manager_mut()
            .get_mut(fid)
            .expect("bootstrap frame");
        frame.set_window_system(Some(Value::symbol("x")));
        frame.char_width = 10.0;
        frame.char_height = 20.0;
        if let Some(mini_leaf) = frame.minibuffer_leaf.as_mut() {
            mini_leaf.set_bounds(crate::window::Rect::new(0.0, 600.0, 960.0, 40.0));
        }
    }
    ev.set_variable("terminal-frame", Value::make_frame(fid.0));

    let host = RecordingDisplayHost::new();
    let requests = host.realized.clone();
    ev.set_display_host(Box::new(host));

    let params = Value::list(vec![
        Value::cons(Value::symbol("name"), Value::string("GUI")),
        Value::cons(Value::symbol("width"), Value::fixnum(80)),
        Value::cons(Value::symbol("height"), Value::fixnum(25)),
    ]);
    // GNU owns `make-frame' in Lisp (lisp/frame.el:1019) and it funcalls
    // `frame-creation-function', which for a window system reaches the C
    // primitive `x-create-frame' (src/xfns.c).  DIVERGENCES.md 154 deleted the
    // Rust `make-frame' subr, whose GUI arm was one line -- a call to exactly
    // this -- so the test asks the primitive frame.el delegates to.
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");

    let created_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    let frame = ev
        .frame_manager()
        .get(created_id)
        .expect("created opening frame");
    assert_eq!(frame.effective_window_system(), Some(Value::symbol("neo")));
    // `width` counts text columns; the fringes and the scroll bar are extra.
    assert_eq!(super::frame_text_width_pixels(frame), 800);
    let frame_width = frame.width;
    assert!(frame_width > 800 + 2 * crate::window::GUI_DEFAULT_INTERNAL_BORDER_WIDTH);
    // Linux adds the menu bar outside the 500px text box and leaves the
    // still-empty tool bar out (gtkutil.c:1181-1182). Other ports keep the
    // text box as the realized window.
    let borders = 2 * crate::window::GUI_DEFAULT_INTERNAL_BORDER_WIDTH;
    let expected_height = if cfg!(target_os = "linux") {
        500 + frame.menu_bar_height + borders
    } else {
        500 + borders
    };
    assert_eq!(frame.height, expected_height);
    #[cfg(target_os = "linux")]
    assert_eq!(frame.reserved_tool_bar_height(), 0);
    assert_eq!(
        ev.frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id,
        created_id
    );

    let requests = requests.borrow();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].frame_id, created_id);
    assert_eq!(requests[0].width, frame_width);
    assert_eq!(requests[0].height, expected_height);
}

#[test]
fn x_create_frame_prefers_display_host_primary_window_size_without_explicit_geometry() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev
        .frame_manager_mut()
        .create_frame("bootstrap", 960, 640, scratch);
    {
        let frame = ev
            .frame_manager_mut()
            .get_mut(fid)
            .expect("bootstrap frame");
        frame.install_backend_less_gui_kind(WindowSystemKind::X);
        frame.char_width = 10.0;
        frame.char_height = 20.0;
        if let Some(mini_leaf) = frame.minibuffer_leaf.as_mut() {
            mini_leaf.set_bounds(crate::window::Rect::new(0.0, 600.0, 960.0, 40.0));
        }
    }
    ev.set_variable("terminal-frame", Value::make_frame(fid.0));

    let host = RecordingDisplayHost::with_primary_size(1500, 1900);
    let requests = host.realized.clone();
    ev.set_display_host(Box::new(host));

    let params = Value::list(vec![
        Value::cons(Value::symbol("name"), Value::string("Neomacs")),
        Value::cons(Value::symbol("title"), Value::string("Neomacs")),
    ]);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");

    let created_id = crate::window::FrameId(
        created
            .as_frame_id()
            .unwrap_or_else(|| panic!("expected frame object, got {:?}", created)),
    );
    let frame = ev
        .frame_manager()
        .get(created_id)
        .expect("created opening frame");
    assert_eq!(frame.width, 1500);
    assert_eq!(frame.height, 1900);

    let requests = requests.borrow();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].width, 1500);
    assert_eq!(requests[0].height, 1900);
    assert_eq!(
        ev.frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id,
        created_id
    );
}

#[test]
fn delete_frame_uses_mru_only_for_the_mru_symbol() {
    // GNU 31.1 frame.c tests EQ(value, Qmru), not truthiness.  Its fallback
    // walks Vframe_list, where newly created frames are prepended.
    for (setting, expected) in [
        ("'mru", "OK t"),
        ("nil", "OK nil"),
        ("t", "OK nil"),
        ("'custom", "OK nil"),
    ] {
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        let buffer = ev.edit.buffers.create_buffer("*scratch*");
        ev.edit.buffers.set_current(buffer);
        let recent = ev
            .frame_manager_mut()
            .create_frame("recent", 800, 600, buffer);
        ev.frame_manager_mut()
            .create_frame("fallback", 800, 600, buffer);
        let victim = ev
            .frame_manager_mut()
            .create_frame("victim", 800, 600, buffer);
        ev.obarray_mut()
            .set_symbol_value("test-recent-frame", Value::make_frame(recent.0));
        ev.obarray_mut()
            .set_symbol_value("test-victim-frame", Value::make_frame(victim.0));
        let form = format!(
            r##"
(progn
  ;; GNU do_switch_frame returns immediately for the selected frame. Leave
  ;; recent first so the next selection genuinely records its use time.
  (select-frame test-victim-frame)
  (select-frame test-recent-frame)
  (select-frame test-victim-frame)
  (let ((delete-frame-choose-selected {setting}))
    (delete-frame test-victim-frame))
  (eq (selected-frame) test-recent-frame))
"##
        );
        assert_eq!(
            format_eval_result(&ev.eval_str(&form)),
            expected,
            "setting {setting}"
        );
    }
}

#[test]
fn delete_frame_errors_on_sole_frame_without_force() {
    crate::test_utils::init_test_tracing();
    let result = eval_one_with_frame(
        "(condition-case err
             (delete-frame nil)
           (error err))",
    );
    assert_eq!(
        result,
        "OK (error \"Attempt to delete the sole visible or iconified frame\")"
    );
}

#[test]
fn delete_frame_force_errors_on_only_frame() {
    crate::test_utils::init_test_tracing();
    let result = eval_one_with_frame(
        "(condition-case err
             (delete-frame nil t)
           (error err))",
    );
    assert_eq!(result, "OK (error \"Attempt to delete the only frame\")");
}

#[test]
fn deleting_last_frame_on_terminal_deletes_terminal_too() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let _primary = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    crate::emacs_core::terminal::pure::ensure_terminal_runtime_owner(
        7,
        "tty-7",
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::interactive(
            Some("xterm-256color".to_string()),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256),
        ),
    );
    let secondary = ev
        .frame_manager_mut()
        .create_frame_on_terminal("F2", 7, 800, 600, buf);
    let secondary_terminal =
        crate::emacs_core::terminal::pure::terminal_handle_value_for_id(7).expect("terminal 7");

    assert_eq!(
        crate::emacs_core::frame::builtin_delete_frame(&mut ev, &[Value::make_frame(secondary.0)])
            .unwrap(),
        Value::NIL
    );
    assert!(
        crate::emacs_core::terminal::pure::builtin_terminal_live_p(
            &mut ev,
            &vec![secondary_terminal]
        )
        .unwrap()
        .is_nil(),
        "deleting the last frame on a terminal should tear down that terminal"
    );
}

#[test]
fn framep_true() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(framep (selected-frame))");
    assert_eq!(r, "OK t");
}

#[test]
fn framep_returns_window_system_symbol_for_gui_frames() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let frame_id = super::ensure_selected_frame_id(&mut ev);
    ev.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);

    let result =
        crate::emacs_core::frame::builtin_framep(&mut ev, &[Value::make_frame(frame_id.0)])
            .unwrap();
    assert_eq!(result, Value::symbol("x"));
}

/// GNU `Fframe_live_p` (frame.c:326-337) returns `Fframep` for a live frame.
/// A GUI frame's `framep` is the output-method symbol, so `frame-live-p`
/// must return that symbol and not a bare `t`.
#[test]
fn frame_live_p_returns_framep_for_a_live_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let frame_id = super::ensure_selected_frame_id(&mut ev);
    ev.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);
    let frame = Value::make_frame(frame_id.0);

    let live = crate::emacs_core::frame::builtin_frame_live_p(&mut ev, &vec![frame]).unwrap();
    let framep = crate::emacs_core::frame::builtin_framep(&mut ev, &[frame]).unwrap();
    assert_eq!(framep, Value::symbol("x"));
    assert_eq!(live, framep);

    ev.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .install_backend_less_gui_kind(WindowSystemKind::Neo);
    let live = crate::emacs_core::frame::builtin_frame_live_p(&mut ev, &vec![frame]).unwrap();
    assert_eq!(live, Value::symbol("neo"));
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_live_p(&mut ev, &[Value::fixnum(999999)]).unwrap(),
        Value::NIL
    );
}

/// GNU `Fframep` still switches on `output_method` after `delete_frame`
/// clears `f->terminal` (frame.c:2940, frame.c:300-316). `frame-live-p`
/// stays nil. The saved method is the frame field, not the parameter.
#[test]
fn framep_of_a_deleted_frame_keeps_its_output_method() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let _primary = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);

    let text = ev.frame_manager_mut().create_frame("F2", 800, 600, buf);
    let text_value = Value::make_frame(text.0);
    let _ = ev.frame_manager_mut().delete_frame(text);
    assert_eq!(
        crate::emacs_core::frame::builtin_framep(&mut ev, &[text_value]).unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_live_p(&mut ev, &[text_value]).unwrap(),
        Value::NIL
    );

    let gui = ev.frame_manager_mut().create_frame("F3", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(gui)
        .expect("gui frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);
    ev.frame_manager_mut()
        .get_mut(gui)
        .expect("gui frame")
        .set_parameter(Value::symbol("window-system"), Value::symbol("w32"));
    let gui_value = Value::make_frame(gui.0);
    let _ = ev.frame_manager_mut().delete_frame(gui);
    assert_eq!(
        crate::emacs_core::frame::builtin_framep(&mut ev, &[gui_value]).unwrap(),
        Value::symbol("x")
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_live_p(&mut ev, &[gui_value]).unwrap(),
        Value::NIL
    );

    let neo = ev.frame_manager_mut().create_frame("F4", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(neo)
        .expect("neo frame")
        .install_backend_less_gui_kind(WindowSystemKind::Neo);
    let neo_value = Value::make_frame(neo.0);
    let _ = ev.frame_manager_mut().delete_frame(neo);
    assert_eq!(
        crate::emacs_core::frame::builtin_framep(&mut ev, &[neo_value]).unwrap(),
        Value::symbol("neo")
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_live_p(&mut ev, &[neo_value]).unwrap(),
        Value::NIL
    );
}

#[test]
fn framep_false() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(framep 999999)");
    assert_eq!(r, "OK nil");
}

#[test]
fn frame_live_p_true() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(frame-live-p (selected-frame))");
    assert_eq!(r, "OK t");
}

#[test]
fn frame_live_p_false() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(frame-live-p 999999)");
    assert_eq!(r, "OK nil");
}

/// GNU `Fframe_live_p` returns `Fframep`'s value for a live frame, so a GUI
/// frame reports its terminal type rather than `t` (src/frame.c:326-338).
#[test]
fn frame_live_p_reports_gui_terminal_type() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let frame_id = super::ensure_selected_frame_id(&mut ev);
    ev.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);

    let live =
        crate::emacs_core::frame::builtin_frame_live_p(&mut ev, &[Value::make_frame(frame_id.0)])
            .unwrap();
    assert_eq!(live, Value::symbol("x"));
    let not_a_frame =
        crate::emacs_core::frame::builtin_frame_live_p(&mut ev, &[Value::NIL]).unwrap();
    assert_eq!(not_a_frame, Value::NIL);
}

#[test]
fn frame_builtins_accept_frame_handle_values() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let fid = super::ensure_selected_frame_id(&mut ev);
    let frame = Value::make_frame(fid.0);

    assert_eq!(
        crate::emacs_core::frame::builtin_framep(&mut ev, &[frame]).unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_live_p(&mut ev, &vec![frame]).unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_visible_p(&mut ev, &[frame]).unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_select_frame(&mut ev, &[frame]).unwrap(),
        Value::make_frame(fid.0)
    );
    // `select-frame-set-input-focus' is lisp/frame.el:1262 and has no Rust
    // subr any more (DIVERGENCES.md 154).  Its body is `select-frame' --
    // asserted just above -- plus `raise-frame' and `x-focus-frame'.
    // `raise-frame' is the one of those two a NON-graphical frame handle must
    // still be accepted by; `x-focus-frame' signals unless the frame has a
    // window system, and is asserted in display_test.rs where one does.
    assert_eq!(
        neovm_eval::emacs_core::builtins::symbols::builtin_raise_frame(&mut ev, &[frame]).unwrap(),
        Value::NIL
    );
}

#[test]
fn iconify_top_level_tty_frame_is_a_noop() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let fid = super::ensure_selected_frame_id(&mut ev);
    let frame = Value::make_frame(fid.0);

    assert_eq!(
        crate::emacs_core::frame::builtin_iconify_frame(&mut ev, &[frame]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_visible_p(&mut ev, &[frame]).unwrap(),
        Value::T
    );
}

#[test]
fn iconify_top_level_gui_frame_reports_iconified_state() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let fid = super::ensure_selected_frame_id(&mut ev);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    let host = RecordingDisplayHost::new();
    let visibility_changes = host.visibility_changes.clone();
    ev.set_display_host(Box::new(host));
    let frame = Value::make_frame(fid.0);

    assert_eq!(
        crate::emacs_core::frame::builtin_iconify_frame(&mut ev, &[frame]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_visible_p(&mut ev, &[frame]).unwrap(),
        Value::symbol("icon")
    );
    assert_eq!(
        *visibility_changes.borrow(),
        vec![(fid, crate::window::FrameVisibility::Iconified)]
    );
}

#[test]
fn select_frame_moves_the_binding_owner_but_not_the_current_kboard() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let primary = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    ev.command_loop_mut()
        .keyboard
        .set_input_decode_map(Value::symbol("primary-map"));

    crate::emacs_core::terminal::pure::ensure_terminal_runtime_owner(
        7,
        "tty-7",
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::interactive(
            Some("xterm-256color".to_string()),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256),
        ),
    );
    let secondary = ev
        .frame_manager_mut()
        .create_frame_on_terminal("F2", 7, 800, 600, buf);

    assert_eq!(
        crate::emacs_core::frame::builtin_select_frame(&mut ev, &[Value::make_frame(secondary.0)])
            .expect("select secondary frame"),
        Value::make_frame(secondary.0)
    );
    // GNU `do_switch_frame` leaves `current_kboard` alone; Lisp reads go to
    // the selected frame's keyboard (`kboard_for_bindings`).
    assert_eq!(ev.current_kboard(), ev.terminal_kboard(0));
    assert_eq!(
        ev.command_loop().keyboard.input_decode_map(),
        Value::symbol("primary-map")
    );
    // GNU init_kboard (src/keyboard.c:13130) initializes each new terminal's
    // input-decode-map to a fresh sparse keymap, isolated from terminal 0.
    let secondary_initial_idm = ev.eval_str("input-decode-map").unwrap();
    assert_ne!(secondary_initial_idm, Value::symbol("primary-map"));
    assert_eq!(secondary_initial_idm.cons_car(), Value::symbol("keymap"));

    // Input from the secondary terminal makes its keyboard current, with the
    // board holding that keyboard's map.
    ev.set_current_kboard(ev.terminal_kboard(7));
    assert_eq!(
        ev.command_loop().keyboard.input_decode_map(),
        secondary_initial_idm
    );
    ev.command_loop_mut()
        .keyboard
        .set_input_decode_map(Value::symbol("secondary-map"));

    crate::emacs_core::frame::builtin_select_frame(&mut ev, &[Value::make_frame(primary.0)])
        .expect("reselect primary frame");
    assert_eq!(ev.current_kboard(), ev.terminal_kboard(7));
    ev.set_current_kboard(ev.terminal_kboard(0));
    assert_eq!(
        ev.command_loop().keyboard.input_decode_map(),
        Value::symbol("primary-map")
    );
    ev.set_current_kboard(ev.terminal_kboard(7));
    assert_eq!(
        ev.command_loop().keyboard.input_decode_map(),
        Value::symbol("secondary-map")
    );
}

/// A primary frame on terminal 0 and a secondary frame on tty terminal 7.
fn two_terminal_context() -> (Context, crate::window::FrameId, crate::window::FrameId) {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let primary = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    crate::emacs_core::terminal::pure::ensure_terminal_runtime_owner(
        7,
        "tty-7",
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::interactive(
            Some("xterm-256color".to_string()),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256),
        ),
    );
    let secondary = ev
        .frame_manager_mut()
        .create_frame_on_terminal("F2", 7, 800, 600, buf);
    (ev, primary, secondary)
}

/// GNU `temporarily_switch_to_single_kboard`, `restore_kboard_configuration`
/// and `pop_kboard` (src/keyboard.c:871-958): a locked scope admits only the
/// current keyboard, refuses another terminal's frame, and a nested scope
/// returns to the keyboard it began with, or to the selected frame's when
/// that keyboard was deleted meanwhile.
#[test]
fn single_kboard_scopes_lock_input_to_the_keyboard_they_began_with() {
    use neovm_eval::emacs_core::eval::SingleKboardScope;

    crate::test_utils::init_test_tracing();
    let (mut ev, primary, secondary) = two_terminal_context();
    let (inner, outer) = (ev.terminal_kboard(7), ev.terminal_kboard(0));
    assert_eq!(ev.current_kboard(), outer);
    assert!(
        ev.input_lock_admits(inner),
        "unlocked input reads every keyboard"
    );

    let count = ev.specpdl().len();
    ev.lock_input_to_single_kboard(SingleKboardScope::InteractiveCall)
        .expect("lock the current keyboard");
    assert!(ev.input_lock_admits(outer));
    assert!(!ev.input_lock_admits(inner));
    let refused = ev
        .lock_input_to_single_kboard(SingleKboardScope::MinibufferRead(secondary))
        .expect_err("another terminal's frame is locked out");
    assert_eq!(
        neovm_eval::emacs_core::print::format_eval_result_with_eval(
            &ev,
            &Err(neovm_eval::emacs_core::print::map_flow(refused))
        ),
        r#"ERR (error ("Terminal 7 is locked, cannot read from it"))"#
    );
    ev.lock_input_to_single_kboard(SingleKboardScope::RecursiveEdit(primary))
        .expect("the current keyboard's frame may nest");
    ev.unbind_to_with_result(count, Ok(Value::NIL))
        .expect("unwind both scopes");
    assert_eq!(ev.current_kboard(), outer);
    assert!(ev.input_lock_admits(inner), "the outermost scope unlocks");

    // Unlocked, a scope makes its frame's keyboard current and leaves it so.
    ev.lock_input_to_single_kboard(SingleKboardScope::MinibufferRead(secondary))
        .expect("lock the secondary keyboard");
    assert_eq!(ev.current_kboard(), inner);
    assert!(!ev.input_lock_admits(outer));
    ev.unbind_to_with_result(count, Ok(Value::NIL))
        .expect("unwind the minibuffer scope");
    assert_eq!(ev.current_kboard(), inner);
    assert!(ev.input_lock_admits(outer));

    // The remembered keyboard is deleted inside a nested scope.
    ev.lock_input_to_single_kboard(SingleKboardScope::InteractiveCall)
        .expect("lock the secondary keyboard");
    ev.lock_input_to_single_kboard(SingleKboardScope::RecursiveEdit(secondary))
        .expect("nest on the secondary keyboard");
    crate::emacs_core::frame::builtin_select_frame(&mut ev, &[Value::make_frame(primary.0)])
        .expect("select the primary frame");
    ev.delete_kboard(inner);
    assert_eq!(ev.current_kboard(), outer, "delete_kboard hands over");
    assert!(
        ev.input_lock_admits(inner),
        "deleting the locked keyboard unlocks"
    );
    ev.unbind_to_with_result(count, Ok(Value::NIL))
        .expect("unwind past the deleted keyboard");
    assert_eq!(ev.current_kboard(), outer);
    assert!(ev.input_lock_admits(inner));
}

/// GNU `read_event_from_main_queue` (src/keyboard.c:2350-2385): while input
/// is locked to one keyboard, input from another terminal waits on that
/// keyboard and is read once the lock is released.
#[test]
fn locked_out_input_waits_until_the_lock_is_released() {
    use neovm_eval::emacs_core::eval::SingleKboardScope;
    use neovm_eval::emacs_core::eval::keyboard::{IdleTransitionPolicy, InputEvent};

    crate::test_utils::init_test_tracing();
    let (mut ev, _primary, secondary) = two_terminal_context();
    let count = ev.specpdl().len();
    ev.lock_input_to_single_kboard(SingleKboardScope::InteractiveCall)
        .expect("lock the current keyboard");
    ev.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::Pinch {
            dx: 0.0,
            dy: 0.0,
            scale: 2.0,
            angle: 0.0,
            x: 0.0,
            y: 0.0,
            modifiers: Default::default(),
            target_frame_id: secondary.0,
            time: neomacs_display_protocol::frame_time::observe_platform_now(),
        });
    assert!(
        ev.drain_ready_input_event_for_read_char(IdleTransitionPolicy::Preserve)
            .expect("drain")
            .is_none(),
        "the secondary terminal's pinch is not read while the primary holds the lock"
    );
    assert_eq!(ev.current_kboard(), ev.terminal_kboard(0));

    ev.unbind_to_with_result(count, Ok(Value::NIL))
        .expect("release the lock");
    assert!(matches!(
        ev.drain_ready_input_event_for_read_char(IdleTransitionPolicy::Preserve)
            .expect("drain"),
        Some(InputEvent::Pinch { scale: 2.0, .. })
    ));
    assert_eq!(
        ev.current_kboard(),
        ev.terminal_kboard(7),
        "reading the released input makes its keyboard current"
    );
}

#[test]
fn frame_visible_p_requires_one_arg() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(condition-case err (frame-visible-p) (error (car err)))");
    assert_eq!(r, "OK wrong-number-of-arguments");
}

#[test]
fn frame_parameter_name() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(frame-parameter (selected-frame) 'name)");
    assert_eq!(r, r#"OK "F1""#);
}

#[test]
fn frame_parameter_explicit_name_defaults_to_nil() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(frame-parameter (selected-frame) 'explicit-name)");
    assert_eq!(r, "OK nil");
}

#[test]
fn frame_parameter_icon_name_defaults_to_nil() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(frame-parameter (selected-frame) 'icon-name)");
    assert_eq!(r, "OK nil");
}

#[test]
fn frame_parameter_minibuffer_defaults_to_t() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(frame-parameter (selected-frame) 'minibuffer)");
    assert_eq!(r, "OK t");
}

#[test]
fn frame_parameter_reads_native_x11_window_ids_from_display_host() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("GUI", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("x")));
    let host = RecordingDisplayHost::new();
    let ids = host.native_x11_ids.clone();
    ev.set_display_host(Box::new(host));
    ids.borrow_mut().push((fid, (20_971_56, 20_971_56)));

    let frame_value = Value::make_frame(fid.0);
    let window_id = crate::emacs_core::frame::builtin_frame_parameter(
        &mut ev,
        &[frame_value, Value::symbol("window-id")],
    )
    .expect("window-id");
    let outer_id = crate::emacs_core::frame::builtin_frame_parameter(
        &mut ev,
        &[frame_value, Value::symbol("outer-window-id")],
    )
    .expect("outer-window-id");
    assert_eq!(window_id.as_utf8_str(), Some("2097156"));
    assert_eq!(outer_id.as_utf8_str(), Some("2097156"));

    // An uninterned symbol with the same name is an ordinary parameter key,
    // not GNU's Qwindow_id special case.
    let uninterned = ev
        .eval_str("(make-symbol \"window-id\")")
        .expect("make-symbol");
    let uninterned_id =
        crate::emacs_core::frame::builtin_frame_parameter(&mut ev, &[frame_value, uninterned])
            .expect("uninterned window-id");
    assert!(uninterned_id.is_nil());

    // A frame the host knows nothing about stays nil, like a non-X11 backend.
    let other = ev.frame_manager_mut().create_frame("Other", 40, 10, buf);
    let other_value = Value::make_frame(other.0);
    let missing = crate::emacs_core::frame::builtin_frame_parameter(
        &mut ev,
        &[other_value, Value::symbol("window-id")],
    )
    .expect("missing window-id");
    assert!(missing.is_nil());
}

#[test]
fn frame_focus_defaults_to_nil() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(frame-focus)");
    assert_eq!(r, "OK nil");
}

#[test]
fn redirect_frame_focus_tracks_frame_state_and_selection_redirects() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let primary = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let secondary = ev.frame_manager_mut().create_frame("F2", 800, 600, buf);

    assert_eq!(
        crate::emacs_core::frame::builtin_frame_focus(&mut ev, &[Value::make_frame(primary.0)])
            .unwrap(),
        Value::NIL
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_redirect_frame_focus(
            &mut ev,
            &[Value::make_frame(primary.0), Value::make_frame(primary.0)],
        )
        .unwrap(),
        Value::NIL
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_focus(&mut ev, &[Value::make_frame(primary.0)])
            .unwrap(),
        Value::make_frame(primary.0)
    );

    crate::emacs_core::frame::builtin_select_frame(&mut ev, &[Value::make_frame(secondary.0)])
        .expect("select secondary frame");
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_focus(&mut ev, &[Value::make_frame(primary.0)])
            .unwrap(),
        Value::make_frame(secondary.0)
    );

    assert_eq!(
        crate::emacs_core::frame::builtin_redirect_frame_focus(
            &mut ev,
            &[Value::make_frame(primary.0)]
        )
        .unwrap(),
        Value::NIL
    );
    assert_eq!(
        crate::emacs_core::frame::builtin_frame_focus(&mut ev, &[Value::make_frame(primary.0)])
            .unwrap(),
        Value::NIL
    );
}

#[test]
fn frame_parameter_width() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(frame-parameter (selected-frame) 'width)");
    assert_eq!(r, "OK 100");
}

#[test]
fn frame_parameter_height() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(frame-parameter (selected-frame) 'height)");
    assert_eq!(r, "OK 37");
}

#[test]
fn frame_parameters_returns_alist() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame("(listp (frame-parameters))");
    assert_eq!(r, "OK t");
}

#[test]
fn tty_frame_font_and_cursor_parameters_match_gnu_defaults() {
    crate::test_utils::init_test_tracing();
    let r = eval_one_with_frame(
        r#"(let ((f (selected-frame)))
             (list (frame-parameter f 'font)
                   (cdr (assq 'font (frame-parameters f)))
                   (frame-parameter f 'cursor-color)
                   (frame-parameter f 'foreground-color)
                   (frame-parameter f 'background-color)))"#,
    );
    assert_eq!(
        r,
        r#"OK ("tty" "tty" "white" "unspecified-fg" "unspecified-bg")"#
    );
}

#[test]
fn gui_frame_font_parameter_exposes_font_name_not_font_object() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let mut font_face = crate::face::Face::new("default");
    font_face.family = Some(Value::string("Hack"));
    font_face.weight = Some(FontWeight::NORMAL);
    font_face.slant = Some(FontSlant::Normal);
    font_face.height = Some(crate::face::FaceHeight::Absolute(27));
    let font_object = crate::emacs_core::font::build_font_object(&font_face);
    // `font-get' does not expose the object-only FONT_NAME_INDEX slot in GNU
    // (src/font.c Ffont_get), so project the public frame parameter from the
    // font object directly, exactly as `builtin_frame_parameter' does.
    let public_font_name =
        crate::emacs_core::font::font_name_value(&font_object).expect("opened font name");
    let public_font_name_text = public_font_name
        .as_utf8_str()
        .expect("opened font name string")
        .to_owned();
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.set_known_parameter(FrameParam::Font, font_object);
    }

    let frame_value = Value::make_frame(fid.0);
    let direct = crate::emacs_core::frame::builtin_frame_parameter(
        &mut ev,
        &vec![frame_value, FrameParam::Font.symbol()],
    )
    .expect("frame-parameter");
    assert_eq!(direct.as_utf8_str(), Some(public_font_name_text.as_str()));

    let via_lisp = ev
        .eval_str_each(
            r#"(list (frame-parameter (selected-frame) 'font)
                     (cdr (assq 'font (frame-parameters (selected-frame)))))"#,
        )
        .iter()
        .map(format_eval_result)
        .collect::<Vec<_>>();
    assert_eq!(
        via_lisp[0],
        format!("OK (\"{public_font_name_text}\" \"{public_font_name_text}\")")
    );
}

#[test]
fn modify_frame_parameters_name() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_frame(
        "(modify-frame-parameters (selected-frame) '((name . \"NewName\")))
         (frame-parameter (selected-frame) 'name)
         (frame-parameter (selected-frame) 'explicit-name)
         (assq 'explicit-name (frame-parameters))",
    );
    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], r#"OK "NewName""#);
    assert_eq!(results[2], "OK nil");
    assert_eq!(results[3], "OK nil");
}

#[test]
fn modify_frame_parameters_name_nil_restores_generated_name() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_frame(
        "(modify-frame-parameters (selected-frame) '((name . \"NewName\")))
         (modify-frame-parameters (selected-frame) '((name . nil)))
         (frame-parameter (selected-frame) 'name)
         (frame-parameter (selected-frame) 'explicit-name)",
    );
    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], "OK nil");
    assert_eq!(results[2], r#"OK "F1""#);
    assert_eq!(results[3], "OK nil");
}

#[test]
fn modify_frame_parameters_top_level_tty_visibility_reports_live_state() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_frame(
        "(modify-frame-parameters (selected-frame) '((visibility . nil)))
         (frame-visible-p (selected-frame))
         (frame-parameter nil 'visibility)
         (assq 'visibility (frame-parameters))",
    );
    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], "OK t");
    assert_eq!(results[2], "OK t");
    assert_eq!(results[3], "OK (visibility . t)");
}

#[test]
fn modify_frame_parameters_icon_name_tracks_frame_field() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_frame(
        "(modify-frame-parameters (selected-frame) '((icon-name . \"frame-icon\")))
         (frame-parameter (selected-frame) 'icon-name)
         (modify-frame-parameters (selected-frame) '((icon-name . nil)))
         (frame-parameter (selected-frame) 'icon-name)",
    );
    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], r#"OK "frame-icon""#);
    assert_eq!(results[2], "OK nil");
    assert_eq!(results[3], "OK nil");
}

#[test]
fn tty_divider_width_builtins_return_zero_but_keep_parameters_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_frame(
        "(modify-frame-parameters
           (selected-frame)
           '((right-divider-width . 6) (bottom-divider-width . 4)))
         (list (frame-right-divider-width)
               (frame-bottom-divider-width)
               (cdr (assq 'right-divider-width (frame-parameters)))
               (cdr (assq 'bottom-divider-width (frame-parameters))))",
    );
    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], "OK (0 0 6 4)");
}

#[test]
fn gui_divider_width_builtins_read_effective_gnu_values() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_gui_frame(
        "(modify-frame-parameters
           (selected-frame)
           '((right-divider-width . 6) (bottom-divider-width . 4)))
         (list (frame-right-divider-width)
               (frame-bottom-divider-width))",
    );
    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], "OK (6 4)");
}

#[test]
fn tty_frame_border_width_builtins_return_zero_but_keep_parameters_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_frame(
        "(modify-frame-parameters
           (selected-frame)
           '((internal-border-width . 4) (child-frame-border-width . 2)))
         (list (frame-internal-border-width)
               (frame-child-frame-border-width)
               (cdr (assq 'internal-border-width (frame-parameters)))
               (cdr (assq 'child-frame-border-width (frame-parameters))))",
    );
    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], "OK (0 0 4 2)");
}

#[test]
fn gui_frame_border_width_builtins_read_effective_gnu_values() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_gui_frame(
        "(modify-frame-parameters
           (selected-frame)
           '((internal-border-width . 4) (child-frame-border-width . 2)))
         (list (frame-internal-border-width)
               (frame-child-frame-border-width))",
    );
    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], "OK (4 2)");
}

#[test]
fn neomacs_frame_edges_return_numeric_gui_edges_like_gnu_toolkits() {
    crate::test_utils::init_test_tracing();
    let results = eval_with_gui_frame(
        "(modify-frame-parameters (selected-frame) '((internal-border-width . 4)))
         (list (neomacs-frame-edges)
               (neomacs-frame-edges nil 'native-edges)
               (neomacs-frame-edges nil 'outer-edges)
               (neomacs-frame-edges nil 'inner-edges))",
    );
    assert_eq!(results[0], "OK nil");
    // GNU preserves the 800x600 text allocation when the uninhibited
    // internal border grows to 4 (GTK xfns.c:1998-2015, NS nsfns.m:826-836,
    // both through adjust_frame_size, frame.c:889-925). The attested 31.1 GUI
    // row gives native/outer 808x608 and inner 800x600.
    assert_eq!(
        results[1],
        "OK ((0 0 808 608) (0 0 808 608) (0 0 808 608) (4 4 804 604))"
    );
}

#[test]
fn modify_frame_parameters_top_level_tty_reports_live_width_height() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let (initial_width, initial_height) = {
        let frame = ev.frame_manager().get(fid).expect("frame should exist");
        (
            Value::fixnum(frame.columns() as i64),
            Value::fixnum(frame.lines() as i64),
        )
    };
    let out = ev.eval_str_each(
        "(progn
           (modify-frame-parameters
            (selected-frame) '((width . 90) (height . 30) (left . 7) (top . 8)))
           (list (frame-parameter nil 'width)
                 (frame-parameter nil 'height)
                 (frame-parameter nil 'left)
                 (frame-parameter nil 'top)))",
    );
    assert!(
        out[0].is_ok(),
        "modify-frame-parameters failed: {:?}",
        out[0]
    );

    let value = out[0].as_ref().expect("eval result");
    let items = neovm_value::value::list_to_vec(value).expect("result list");
    assert_eq!(items[0], initial_width);
    assert_eq!(items[1], initial_height);
    assert_eq!(items[2], Value::fixnum(7));
    assert_eq!(items[3], Value::fixnum(8));
}

#[test]
fn modify_frame_parameters_width_height_resizes_live_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let host = RecordingDisplayHost::new();
    let resized = host.resized.clone();
    ev.set_display_host(Box::new(host));
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.char_width = 8.0;
        frame.char_height = 16.0;
    }

    let out = ev
        .eval_str_each("(modify-frame-parameters (selected-frame) '((width . 80) (height . 25)))");
    assert!(
        out[0].is_ok(),
        "modify-frame-parameters failed: {:?}",
        out[0]
    );

    let resize_requests = resized.borrow();
    assert_eq!(resize_requests.len(), 1);
    assert_eq!(resize_requests[0].frame_id, fid);
    // FRAME_TEXT_TO_PIXEL_WIDTH (src/frame.h:1790-1794): 80 columns x 8 px + 2x8 px
    // fringes + the 16 px toolkit scroll-bar area (src/xfns.c:2393-2407).
    assert_eq!(resize_requests[0].width, 672);
    assert_eq!(resize_requests[0].height, 400);
    assert_eq!(
        resize_requests[0].geometry_hints,
        ev.frame_manager()
            .get(fid)
            .expect("frame should exist")
            .gui_geometry_hints(Default::default())
    );

    // GNU Emacs 31.1 (`src/frame.c:929-999, 4135-4148`, `src/xterm.c:28565-28593`,
    // `src/gtkutil.c:1262-1275`; attested on linux-gtk3 X11 with
    // `x-wait-for-event-timeout = nil`): sending a resize to a live GUI host
    // preserves the committed geometry until ConfigureNotify arrives.
    {
        let frame = ev.frame_manager().get(fid).expect("frame should exist");
        assert_eq!(frame.width, 800);
        assert_eq!(frame.height, 600);
        assert!(frame.pending_gui_resize.is_some());
    }
    let pending_params = ev.eval_str_each(
        "(list (frame-native-width) (frame-native-height) (frame-parameter nil 'width) (frame-parameter nil 'height))",
    );
    assert_eq!(
        pending_params[0].as_ref().expect("pending frame params"),
        &Value::list(vec![
            Value::fixnum(800),
            Value::fixnum(600),
            Value::fixnum(96),
            Value::fixnum(37),
        ])
    );

    // Once the native host acknowledges with ConfigureNotify (`Resize`), the
    // requested geometry commits and `pending_gui_resize` clears.
    ev.apply_resize_input_event(672, 400, 1.0, fid.0, false)
        .expect("apply ConfigureNotify resize");

    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!(frame.width, 672);
    assert_eq!(frame.height, 400);
    assert!(frame.pending_gui_resize.is_none());
    assert_eq!(frame.parameter("width"), Some(Value::fixnum(80)));
    assert_eq!(frame.parameter("height"), Some(Value::fixnum(25)));
    let settled_params = ev.eval_str_each(
        "(list (frame-native-width) (frame-native-height) (frame-parameter nil 'width) (frame-parameter nil 'height))",
    );
    assert_eq!(
        settled_params[0].as_ref().expect("settled frame params"),
        &Value::list(vec![
            Value::fixnum(672),
            Value::fixnum(400),
            Value::fixnum(80),
            Value::fixnum(25),
        ])
    );
}

#[test]
fn modify_frame_parameters_fullscreen_maximized_updates_live_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let host = RecordingDisplayHost::new();
    let fullscreen_changes = host.fullscreen_changes.clone();
    ev.set_display_host(Box::new(host));
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
    }

    let out = ev.eval_str_each(
        "(progn
           (modify-frame-parameters
            (selected-frame) '((fullscreen . maximized)))
           (frame-parameter nil 'fullscreen))",
    );

    assert!(out[0].is_ok(), "fullscreen update failed: {:?}", out[0]);
    assert_eq!(
        out[0].as_ref().expect("result"),
        &Value::symbol("maximized")
    );
    assert_eq!(
        fullscreen_changes.borrow().as_slice(),
        &[(fid, FrameFullscreen::Maximized)]
    );
}

/// GNU reads `ns-use-native-fullscreen` while it changes the frame
/// (`src/nsterm.m:8958`), so a `let` around the change decides, and a new
/// frame uses the value that was current when Lisp created it.
#[test]
fn fullscreen_requests_carry_the_current_ns_use_native_fullscreen() {
    crate::test_utils::init_test_tracing();
    neovm_eval::test_support::authority::with_platform_surface_for_test("ns", &mut || {
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        let host = RecordingDisplayHost::new();
        let native = host.native_fullscreen_at_request.clone();
        ev.set_display_host(Box::new(host));
        let buf = ev.edit.buffers.create_buffer("*scratch*");
        ev.edit.buffers.set_current(buf);
        let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
        ev.frame_manager_mut()
            .get_mut(fid)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        ev.set_variable("terminal-frame", Value::make_frame(fid.0));

        let out = ev.eval_str_each(
            "(progn
               (defvar ns-use-native-fullscreen t)
               (let ((ns-use-native-fullscreen nil))
                 (modify-frame-parameters nil '((fullscreen . fullboth))))
               (modify-frame-parameters nil '((fullscreen . nil)))
               (let ((ns-use-native-fullscreen nil))
                 (x-create-frame '((fullscreen . fullboth))))
               nil)",
        );

        assert!(out[0].is_ok(), "fullscreen requests failed: {:?}", out[0]);
        assert_eq!(*native.borrow(), [false, true, false]);
    });
}

#[test]
fn x_create_frame_preserves_outer_ns_use_native_fullscreen_across_minibuffer_callback() {
    crate::test_utils::init_test_tracing();
    neovm_eval::test_support::authority::with_platform_surface_for_test("ns", &mut || {
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        let host = RecordingDisplayHost::new();
        let native = host.native_fullscreen_at_request.clone();
        ev.set_display_host(Box::new(host));
        let buf = ev.edit.buffers.create_buffer("*scratch*");
        ev.edit.buffers.set_current(buf);
        let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
        ev.frame_manager_mut()
            .get_mut(fid)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        ev.set_variable("terminal-frame", Value::make_frame(fid.0));

        // If `make-initial-minibuffer-frame` creates a frame under the opposite
        // `ns-use-native-fullscreen` binding, the outer `x-create-frame` must
        // still carry its own `let`-bound `nil` preference.
        let out = ev.eval_str_each(
            "(progn
               (defvar ns-use-native-fullscreen t)
               (defvar default-minibuffer-frame nil)
               (fset 'make-initial-minibuffer-frame
                     (lambda (&optional _display)
                       (let ((ns-use-native-fullscreen t))
                         (x-create-frame '((minibuffer . only))))))
               (let ((ns-use-native-fullscreen nil))
                 (x-create-frame '((minibuffer . nil) (fullscreen . fullboth))))
               nil)",
        );

        assert!(
            out[0].is_ok(),
            "nested minibuffer creation failed: {:?}",
            out[0]
        );
        assert_eq!(
            *native.borrow(),
            [true, false],
            "minibuffer frame sees inner t, outer frame still carries its own nil"
        );
    });
}

#[test]
fn gui_frame_metrics_default_minibuffer_is_one_line() {
    // Regression for the Doom "echo area is two lines" bug. A frame without its
    // own minibuffer_leaf (e.g. one sharing the parent's minibuffer) used to
    // default its minibuffer height to TWO text lines. Every GUI frame seeded
    // from those metrics then started with a two-line echo area, and grow-only
    // `resize-mini-windows` never shrinks an over-allocated mini-window, so it
    // stayed two lines forever. GNU `make-frame` defaults the minibuffer to a
    // single line.
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.char_height = 20.0;
        frame.minibuffer_leaf = None;
    }
    ev.frame_manager_mut().select_frame(fid);

    let metrics = super::current_gui_frame_metrics_in_state(&ev.frame_manager());
    assert_eq!(
        metrics.minibuffer_height, 20.0,
        "a frame's default minibuffer must be one text line (char_height), not two"
    );
}

#[test]
fn modify_frame_parameters_resize_ignores_window_local_fringes_for_gui_frames() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let host = RecordingDisplayHost::new();
    let resized = host.resized.clone();
    ev.set_display_host(Box::new(host));
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let selected_window = {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.char_width = 8.0;
        frame.char_height = 16.0;
        frame.selected_window
    };
    assert!(
        ev.frame_manager_mut()
            .set_window_fringes(
                selected_window,
                &Value::fixnum(5),
                &Value::fixnum(5),
                false,
                false,
            )
            .expect("fringe widths"),
        "window-local fringes should change"
    );

    let out = ev
        .eval_str_each("(modify-frame-parameters (selected-frame) '((width . 80) (height . 25)))");
    assert!(
        out[0].is_ok(),
        "modify-frame-parameters failed: {:?}",
        out[0]
    );

    let resize_requests = resized.borrow();
    assert_eq!(resize_requests.len(), 1);
    assert_eq!(resize_requests[0].frame_id, fid);
    // FRAME_TEXT_TO_PIXEL_WIDTH (src/frame.h:1790-1794): 80 columns x 8 px + 2x8 px
    // fringes + the 16 px toolkit scroll-bar area (src/xfns.c:2393-2407).
    assert_eq!(resize_requests[0].width, 672);
    assert_eq!(resize_requests[0].height, 400);
    assert_eq!(
        resize_requests[0].geometry_hints,
        ev.frame_manager()
            .get(fid)
            .expect("frame should exist")
            .gui_geometry_hints(Default::default())
    );
}

#[test]
fn modify_frame_parameters_tab_bar_lines_reflows_root_window_tree() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.char_width = 10.0;
        frame.char_height = 20.0;
        // GNU offsets the tab/tool-bar only on a displayed frame (commit
        // 1030f559b); mark this test frame displayed so the reflow reserves
        // the bar above the root window.
        frame.displays_chrome = true;
    }

    let out = ev.eval_str_each("(modify-frame-parameters (selected-frame) '((tab-bar-lines . 1)))");
    assert!(
        out[0].is_ok(),
        "modify-frame-parameters failed: {:?}",
        out[0]
    );

    // GNU `set_tab_bar_lines` (`src/frame.c:266-282`) on a non-window frame
    // updates `FRAME_TAB_BAR_HEIGHT` immediately and queues
    // `change_frame_size(..., delay=true)`, deferring window-tree reflow until
    // `do_pending_window_change` runs at redisplay start (`src/xdisp.c:17485`).
    {
        let frame = ev.frame_manager().get(fid).expect("frame should exist");
        assert_eq!(frame.tab_bar_height, 20);
        assert_eq!(
            frame.pending_delayed_size_change,
            Some(
                neovm_eval::emacs_core::eval::data::window_state::PendingDelayedFrameResize {
                    width: 800,
                    height: 600,
                }
            )
        );
        assert_eq!(
            *frame.root_window().bounds(),
            crate::window::Rect::new(0.0, 0.0, 800.0, 584.0)
        );
    }

    assert!(ev.do_pending_window_change(true));

    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!(frame.tab_bar_height, 20);
    assert_eq!(frame.pending_delayed_size_change, None);
    assert_eq!(
        *frame.root_window().bounds(),
        crate::window::Rect::new(0.0, 20.0, 800.0, 564.0)
    );
    assert_eq!(
        *frame.minibuffer_leaf.as_ref().expect("minibuffer").bounds(),
        crate::window::Rect::new(0.0, 584.0, 800.0, 16.0)
    );
}

#[test]
fn modify_frame_parameters_tty_menu_bar_lines_defers_and_clamps_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("F1", 120, 40, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        if let Some(mini) = frame.minibuffer_leaf.as_mut() {
            mini.set_bounds(crate::window::Rect::new(0.0, 39.0, 120.0, 1.0));
        }
        frame.set_known_parameter(FrameParam::MenuBarLines, Value::fixnum(1));
        frame.menu_bar_height = 1;
        frame.displays_chrome = true;
        frame.resize_pixelwise(120, 40);
    }

    // Clamping 2 -> 1 on TTY is a no-op and queues no delayed resize.
    let out =
        ev.eval_str_each("(modify-frame-parameters (selected-frame) '((menu-bar-lines . 2)))");
    assert!(out[0].is_ok());
    {
        let frame = ev.frame_manager().get(fid).expect("frame");
        assert_eq!(frame.parameter("menu-bar-lines"), Some(Value::fixnum(1)));
        assert_eq!(frame.pending_delayed_size_change, None);
    }

    // Turning menu bar off queues a delayed resize without resizing yet.
    let out =
        ev.eval_str_each("(modify-frame-parameters (selected-frame) '((menu-bar-lines . 0)))");
    assert!(out[0].is_ok());
    {
        let frame = ev.frame_manager().get(fid).expect("frame");
        assert_eq!(frame.parameter("menu-bar-lines"), Some(Value::fixnum(0)));
        assert_eq!(frame.menu_bar_height, 0);
        assert!(frame.pending_delayed_size_change.is_some());
        assert_eq!(frame.root_window().top_line(), 1);
        assert_eq!(
            *frame.root_window().bounds(),
            crate::window::Rect::new(0.0, 1.0, 120.0, 38.0)
        );
    }

    assert!(ev.do_pending_window_change(true));
    let frame = ev.frame_manager().get(fid).expect("frame");
    assert_eq!(frame.pending_delayed_size_change, None);
    assert_eq!(frame.root_window().top_line(), 0);
    assert_eq!(
        *frame.root_window().bounds(),
        crate::window::Rect::new(0.0, 0.0, 120.0, 39.0)
    );
}

#[test]
fn modify_frame_parameters_tool_bar_lines_reflows_root_window_tree() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.char_width = 10.0;
        frame.char_height = 20.0;
        // GNU offsets the tab/tool-bar only on a displayed frame (commit
        // 1030f559b); mark this test frame displayed so the reflow reserves
        // the bar above the root window.
        frame.displays_chrome = true;
    }

    let out =
        ev.eval_str_each("(modify-frame-parameters (selected-frame) '((tool-bar-lines . 2)))");
    assert!(
        out[0].is_ok(),
        "modify-frame-parameters failed: {:?}",
        out[0]
    );

    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!(frame.tool_bar_height, 40);
    assert_eq!(
        *frame.root_window().bounds(),
        crate::window::Rect::new(0.0, 40.0, 800.0, 544.0)
    );
    assert_eq!(
        *frame.minibuffer_leaf.as_ref().expect("minibuffer").bounds(),
        crate::window::Rect::new(0.0, 584.0, 800.0, 16.0)
    );
}

#[test]
fn set_frame_size_builtins_leave_top_level_tty_size_unchanged() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let out = ev.eval_str_each(
        "(progn
           (set-frame-width (selected-frame) 90)
           (set-frame-height (selected-frame) 30)
           (set-frame-size (selected-frame) 100 35))",
    );
    assert!(
        out[0].is_ok(),
        "set-frame-size builtins failed: {:?}",
        out[0]
    );

    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!(frame.width, 800);
    assert_eq!(frame.height, 600);
    assert_eq!(frame.parameter("width"), None);
    assert_eq!(frame.parameter("height"), None);
    // GNU `adjust_frame_size` (`src/frame.c:1094-1101`) keeps delayed batch
    // `width`/`height` frame parameters unchanged while updating
    // `FRAME_TEXT_LINES`/`FRAME_TOTAL_COLS`/`FRAME_TOTAL_LINES` so
    // `frame-text-height` / `frame-pixel-height` reflect the resized text area.
    assert_eq!(
        frame.parameter("neovm--frame-text-lines"),
        Some(Value::fixnum(35))
    );
    assert_eq!(
        frame.parameter("neovm--frame-total-cols"),
        Some(Value::fixnum(100))
    );
}

#[test]
fn set_frame_size_builtins_resize_live_top_level_tty_frame_and_honor_pretend() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("F1", 200, 30, buf);
    {
        let frame = ev
            .frame_manager_mut()
            .get_mut(fid)
            .expect("frame should exist");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.displays_chrome = true;
        frame.menu_bar_height = 1;
        frame.set_parameter(Value::symbol("menu-bar-lines"), Value::fixnum(1));
        frame.resize_pixelwise(200, 30);
    }

    // GNU `set-frame-size` (`pretend = false`, `src/frame.c:1051-1101`):
    // updates both frame dimensions (`FRAME_COLS=180`, `FRAME_LINES=30`,
    // `FRAME_TOTAL_LINES=31`) and TTY device size (`FrameCols=180`,
    // `FrameRows=31`).
    let out = ev.eval_str_each("(set-frame-size nil 180 30)");
    assert!(out[0].is_ok(), "set-frame-size failed: {:?}", out[0]);
    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!((frame.width, frame.height), (180, 31));
    assert_eq!(
        frame.tty_device_size,
        Some(crate::window::TtyDeviceSize {
            cols: 180,
            rows: 31,
        })
    );
    assert_eq!(frame.parameter("width"), Some(Value::fixnum(180)));
    assert_eq!(frame.parameter("height"), Some(Value::fixnum(30)));
    assert_eq!(
        frame.parameter("neovm--frame-total-cols"),
        Some(Value::fixnum(180))
    );
    assert_eq!(
        frame.parameter("neovm--frame-total-lines"),
        Some(Value::fixnum(31))
    );
    assert_eq!(
        *frame.root_window().bounds(),
        crate::window::Rect::new(0.0, 1.0, 180.0, 29.0)
    );
    assert_eq!(
        *frame.minibuffer_leaf.as_ref().expect("minibuffer").bounds(),
        crate::window::Rect::new(0.0, 30.0, 180.0, 1.0)
    );

    // GNU `set-frame-width` / `set-frame-height` with `pretend = t`:
    // updates frame dimensions and windows, preserves `FrameCols`/`FrameRows`.
    let out = ev.eval_str_each("(progn (set-frame-width nil 170 t) (set-frame-height nil 28 t))");
    assert!(out[0].is_ok(), "pretend resize failed: {:?}", out[0]);
    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!((frame.width, frame.height), (170, 29));
    assert_eq!(
        frame.tty_device_size,
        Some(crate::window::TtyDeviceSize {
            cols: 180,
            rows: 31,
        })
    );

    // Non-pretend `set-frame-width` updates only the changed axis on the TTY
    // device, matching GNU `src/frame.c:1045-1089`.
    let out = ev.eval_str_each("(set-frame-width nil 160 nil)");
    assert!(out[0].is_ok(), "set-frame-width failed: {:?}", out[0]);
    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!((frame.width, frame.height), (160, 29));
    assert_eq!(
        frame.tty_device_size,
        Some(crate::window::TtyDeviceSize {
            cols: 160,
            rows: 31,
        })
    );

    // Physical terminal resize clears the explicit TTY device override.
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame should exist")
        .resize_pixelwise(120, 40);
    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!((frame.width, frame.height), (120, 40));
    assert_eq!(frame.tty_device_size, None);
}

#[test]
fn set_frame_size_builtins_resize_live_gui_frames_and_notify_host() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    {
        let frame = ev
            .frame_manager_mut()
            .get_mut(fid)
            .expect("frame should exist");
        frame.install_backend_less_gui_kind(WindowSystemKind::X);
    }
    let host = RecordingDisplayHost::new();
    let resized = host.resized.clone();
    ev.set_display_host(Box::new(host));

    let out = ev.eval_str_each("(set-frame-size (selected-frame) 100 35)");
    assert!(
        out[0].is_ok(),
        "set-frame-size builtins failed: {:?}",
        out[0]
    );

    let frame = ev.frame_manager().get(fid).expect("frame should exist");
    assert_eq!(frame.width, 800);
    assert_eq!(frame.height, 600);
    assert_eq!(frame.parameter("width"), None);
    assert_eq!(frame.parameter("height"), None);
    assert_eq!(frame.parameter("neovm--frame-text-lines"), None);

    let requests = resized.borrow();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.frame_id, fid);
    // 100 columns x 8 px + 2x8 px fringes + the 16 px toolkit scroll-bar area
    // (FRAME_TEXT_TO_PIXEL_WIDTH, src/frame.h:1790-1794; src/xfns.c:2393-2407).
    assert_eq!(request.width, 832);
    assert_eq!(request.height, 560);
    assert_eq!(
        request.geometry_hints,
        ev.frame_manager()
            .get(fid)
            .expect("frame should exist")
            .gui_geometry_hints(Default::default())
    );

    drop(requests);

    ev.apply_resize_input_event(832, 560, 1.0, fid.0, false)
        .expect("resize redisplay");

    let frame = ev
        .frame_manager()
        .get(fid)
        .expect("frame should exist after host ack");
    assert_eq!(frame.width, 832);
    assert_eq!(frame.height, 560);
    assert_eq!(frame.parameter("width"), Some(Value::fixnum(100)));
    assert_eq!(frame.parameter("height"), Some(Value::fixnum(35)));
    assert_eq!(
        frame.parameter("neovm--frame-text-lines"),
        Some(Value::fixnum(34))
    );
}

#[test]
fn x_create_frame_minibuffer_only_uses_root_as_minibuffer() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root_id = ev.frame_manager_mut().create_frame("F1", 624, 648, buf);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.set_window_system(Some(Value::symbol("neo")));
        root.char_width = 7.2;
        root.char_height = 17.0;
        root.font_pixel_size = 12.0;
    }
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));

    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), Value::make_frame(root_id.0)),
        Value::cons(Value::symbol("minibuffer"), Value::symbol("only")),
        Value::cons(Value::symbol("height"), Value::fixnum(1)),
        Value::cons(Value::symbol("child-frame-border-width"), Value::fixnum(3)),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);
    let child = ev
        .with_local_display_host_opt(|ev, xf_host| {
            let (xf_frames, mut xf_buffers) = ev.frame_manager_and_buffer_view_mut();
            super::x_create_frame_impl(xf_frames, &mut xf_buffers, xf_host, &vec![params], false)
        })
        .expect("x-create-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));
    let child_frame = ev.frame_manager().get(child_id).expect("child frame");
    let root_window_id = child_frame.root_window().id();

    assert!(child_frame.minibuffer_leaf.is_none());
    assert_eq!(child_frame.minibuffer_window, Some(root_window_id));
    let crate::window::Window::Leaf { buffer_id, .. } = &child_frame.root_window() else {
        panic!("child frame root must be a leaf window");
    };
    assert!(
        ev.edit
            .buffers
            .get(*buffer_id)
            .expect("root buffer")
            .has_name(" *Minibuf-0*")
    );
    assert!(child_frame.no_split);
    assert_eq!(
        child_frame.parameter("minibuffer"),
        Some(Value::symbol("only"))
    );
}

/// GNU `x-create-frame` reads `minibuffer` through `gui_display_get_arg`,
/// which falls back to `default-frame-alist` (`src/frame.c:6367-6403`,
/// `src/xfns.c:4980-4982`); a minibuffer-only frame then has no menu bar
/// (`src/xfns.c:1695`).
#[test]
fn x_create_frame_reads_minibuffer_from_default_frame_alist() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let fid = ev
        .frame_manager_mut()
        .create_frame("bootstrap", 960, 640, scratch);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("bootstrap frame")
        .install_backend_less_gui_kind(WindowSystemKind::X);
    ev.set_variable("terminal-frame", Value::make_frame(fid.0));
    ev.set_variable("menu-bar-mode", Value::T);
    ev.set_variable(
        "default-frame-alist",
        Value::list(vec![Value::cons(
            Value::symbol("minibuffer"),
            Value::symbol("only"),
        )]),
    );
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));

    let params = Value::list(vec![Value::cons(
        Value::symbol("name"),
        Value::string("mini"),
    )]);
    let created = super::builtin_x_create_frame(&mut ev, &[params]).expect("x-create-frame");
    let created_id = crate::window::FrameId(created.as_frame_id().expect("frame object"));
    let frame = ev.frame_manager().get(created_id).expect("created frame");

    assert_eq!(frame.minibuffer_window, Some(frame.root_window().id()));
    assert_eq!(frame.parameter("minibuffer"), Some(Value::symbol("only")));
    assert_eq!(frame.parameter("menu-bar-lines"), Some(Value::fixnum(0)));
}

#[test]
fn pixelwise_child_frame_resize_preserves_requested_text_pixels() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root_id = ev.frame_manager_mut().create_frame("F1", 624, 648, buf);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.set_window_system(Some(Value::symbol("neo")));
        root.char_width = 7.2;
        root.char_height = 17.0;
        root.font_pixel_size = 12.0;
    }
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));
    let root_minibuffer = ev
        .frame_manager()
        .get(root_id)
        .expect("root frame")
        .minibuffer_window
        .expect("root minibuffer");
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), Value::make_frame(root_id.0)),
        Value::cons(Value::symbol("width"), Value::fixnum(1)),
        Value::cons(Value::symbol("height"), Value::fixnum(1)),
        Value::cons(Value::symbol("child-frame-border-width"), Value::fixnum(1)),
        Value::cons(Value::symbol("left-fringe"), Value::fixnum(0)),
        Value::cons(Value::symbol("right-fringe"), Value::fixnum(0)),
        Value::cons(Value::symbol("vertical-scroll-bars"), Value::NIL),
        Value::cons(Value::symbol("horizontal-scroll-bars"), Value::NIL),
        Value::cons(
            Value::symbol("minibuffer"),
            Value::make_window(root_minibuffer.0),
        ),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);
    let child = ev
        .with_local_display_host_opt(|ev, xf_host| {
            let (xf_frames, mut xf_buffers) = ev.frame_manager_and_buffer_view_mut();
            super::x_create_frame_impl(xf_frames, &mut xf_buffers, xf_host, &vec![params], false)
        })
        .expect("x-create-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));

    crate::emacs_core::frame::builtin_set_frame_size(
        &mut ev,
        &[child, Value::fixnum(525), Value::fixnum(374), Value::T],
    )
    .expect("first pixelwise set-frame-size");
    crate::emacs_core::frame::builtin_set_frame_size(
        &mut ev,
        &[child, Value::fixnum(525), Value::fixnum(374), Value::T],
    )
    .expect("second pixelwise set-frame-size");

    let child_frame = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(
        super::frame_text_width_pixels_in_state(&ev.frame_manager(), child_id),
        525
    );
    assert_eq!(super::frame_text_height_pixels(child_frame), 374);
    assert_eq!(child_frame.width, 527);
    assert_eq!(child_frame.height, 376);
}

#[test]
fn set_frame_size_and_position_pixelwise_resizes_gui_child_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root_id = ev.frame_manager_mut().create_frame("F1", 624, 648, buf);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.set_window_system(Some(Value::symbol("neo")));
        root.char_width = 7.2;
        root.char_height = 17.0;
        root.font_pixel_size = 12.0;
    }
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));
    let root_minibuffer = ev
        .frame_manager()
        .get(root_id)
        .expect("root frame")
        .minibuffer_window
        .expect("root minibuffer");
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), Value::make_frame(root_id.0)),
        Value::cons(Value::symbol("width"), Value::fixnum(0)),
        Value::cons(Value::symbol("height"), Value::fixnum(0)),
        Value::cons(Value::symbol("child-frame-border-width"), Value::fixnum(1)),
        Value::cons(Value::symbol("left-fringe"), Value::fixnum(0)),
        Value::cons(Value::symbol("right-fringe"), Value::fixnum(0)),
        Value::cons(Value::symbol("vertical-scroll-bars"), Value::NIL),
        Value::cons(Value::symbol("horizontal-scroll-bars"), Value::NIL),
        Value::cons(
            Value::symbol("minibuffer"),
            Value::make_window(root_minibuffer.0),
        ),
        Value::cons(Value::symbol("visibility"), Value::NIL),
    ]);
    let child = ev
        .with_local_display_host_opt(|ev, xf_host| {
            let (xf_frames, mut xf_buffers) = ev.frame_manager_and_buffer_view_mut();
            super::x_create_frame_impl(xf_frames, &mut xf_buffers, xf_host, &vec![params], false)
        })
        .expect("x-create-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));

    crate::emacs_core::frame::builtin_set_frame_size_and_position_pixelwise(
        &mut ev,
        &[
            child,
            Value::fixnum(525),
            Value::fixnum(374),
            Value::fixnum(21),
            Value::fixnum(31),
        ],
    )
    .expect("set-frame-size-and-position-pixelwise");

    let child_frame = ev.frame_manager().get(child_id).expect("child frame");
    assert_eq!(
        super::frame_text_width_pixels_in_state(&ev.frame_manager(), child_id),
        525
    );
    assert_eq!(super::frame_text_height_pixels(child_frame), 374);
    assert_eq!(child_frame.width, 527);
    assert_eq!(child_frame.height, 376);
    assert_eq!(child_frame.left_pos, 21);
    assert_eq!(child_frame.top_pos, 31);
    assert_eq!(child_frame.parameter("left"), Some(Value::fixnum(21)));
    assert_eq!(child_frame.parameter("top"), Some(Value::fixnum(31)));
}

#[test]
fn set_frame_size_clamps_zero_and_negative_dimensions_on_gui_child_frame() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root_id = ev.frame_manager_mut().create_frame("F1", 624, 648, buf);
    {
        let root = ev.frame_manager_mut().get_mut(root_id).expect("root frame");
        root.set_window_system(Some(Value::symbol("neo")));
        root.char_width = 8.0;
        root.char_height = 17.0;
        root.font_pixel_size = 12.0;
    }
    ev.set_display_host(Box::new(RecordingDisplayHost::new()));
    // Stub `frame-windows-min-size` to mirror GNU's child-frame pixel minimums
    // (80px horizontal, 68px vertical).
    ev.eval_str("(fset 'frame-windows-min-size (lambda (_f horiz _ign _px) (if horiz 80 68)))")
        .expect("stub frame-windows-min-size");
    let root_minibuffer = ev
        .frame_manager()
        .get(root_id)
        .expect("root frame")
        .minibuffer_window
        .expect("root minibuffer");
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), Value::make_frame(root_id.0)),
        Value::cons(Value::symbol("width"), Value::fixnum(20)),
        Value::cons(Value::symbol("height"), Value::fixnum(5)),
        Value::cons(Value::symbol("child-frame-border-width"), Value::fixnum(6)),
        Value::cons(Value::symbol("left-fringe"), Value::fixnum(16)),
        Value::cons(Value::symbol("right-fringe"), Value::fixnum(16)),
        Value::cons(Value::symbol("vertical-scroll-bars"), Value::NIL),
        Value::cons(Value::symbol("horizontal-scroll-bars"), Value::NIL),
        Value::cons(
            Value::symbol("minibuffer"),
            Value::make_window(root_minibuffer.0),
        ),
        Value::cons(Value::symbol("visibility"), Value::T),
    ]);
    let child = ev
        .with_local_display_host_opt(|ev, xf_host| {
            let (xf_frames, mut xf_buffers) = ev.frame_manager_and_buffer_view_mut();
            super::x_create_frame_impl(xf_frames, &mut xf_buffers, xf_host, &vec![params], false)
        })
        .expect("x-create-frame");
    let child_id = crate::window::FrameId(child.as_frame_id().expect("child frame"));

    // Zero / negative dimensions clamp to min_inner - fringes = (48, 68).
    crate::emacs_core::frame::builtin_set_frame_size(
        &mut ev,
        &[child, Value::fixnum(0), Value::fixnum(0)],
    )
    .expect("set-frame-size 0 0 must clamp");
    assert_eq!(
        super::frame_text_width_pixels_in_state(&ev.frame_manager(), child_id),
        48
    );
    assert_eq!(
        super::frame_text_height_pixels(ev.frame_manager().get(child_id).expect("child")),
        68
    );

    crate::emacs_core::frame::builtin_set_frame_size(
        &mut ev,
        &[child, Value::fixnum(80), Value::fixnum(-16), Value::T],
    )
    .expect("set-frame-size 80 -16 t must clamp height");
    assert_eq!(
        super::frame_text_width_pixels_in_state(&ev.frame_manager(), child_id),
        80
    );
    assert_eq!(
        super::frame_text_height_pixels(ev.frame_manager().get(child_id).expect("child")),
        68
    );

    crate::emacs_core::frame::builtin_set_frame_size(
        &mut ev,
        &[child, Value::fixnum(-1), Value::fixnum(-1), Value::T],
    )
    .expect("set-frame-size -1 -1 t must clamp");
    assert_eq!(
        super::frame_text_width_pixels_in_state(&ev.frame_manager(), child_id),
        48
    );
    assert_eq!(
        super::frame_text_height_pixels(ev.frame_manager().get(child_id).expect("child")),
        68
    );

    // GUI `set-frame-size-and-position-pixelwise` rejects <= 0 per GNU
    // `src/frame.c:4733-4734` (`check_integer_range (width, 1, INT_MAX)`).
    let err = crate::emacs_core::frame::builtin_set_frame_size_and_position_pixelwise(
        &mut ev,
        &[
            child,
            Value::fixnum(0),
            Value::fixnum(10),
            Value::fixnum(5),
            Value::fixnum(5),
        ],
    )
    .expect_err("GUI set-frame-size-and-position-pixelwise rejects 0 width");
    match err.kind() {
        neovm_value::error::FlowRef::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "args-out-of-range");
        }
        other => panic!("expected args-out-of-range signal, got: {other:?}"),
    }
}

#[test]
fn window_end_reads_the_atomic_record_when_a_snapshot_disagrees() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    ev.edit
        .buffers
        .get_mut(buf)
        .expect("scratch buffer")
        .insert("hello\nworld\nmore\n");
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;
    let point_max = ev
        .edit
        .buffers
        .get(buf)
        .expect("scratch buffer")
        .point_max_char_pos()
        .get();
    let buffer_z_byte = ev
        .edit
        .buffers
        .get(buf)
        .expect("scratch buffer")
        .point_max_emacs_byte_pos();

    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        let Some(window) = frame.find_window_mut(wid) else {
            panic!("selected window should exist");
        };
        let crate::window::Window::Leaf { window_start, .. } = window else {
            panic!("selected window should be a leaf");
        };
        *window_start = LispCharPos1::ONE;
        window.set_window_end_from_positions(
            LispCharPos1::from_one_based_usize(point_max.saturating_add(1)),
            buffer_z_byte,
            LispCharPos1::new(8),
            EmacsBytePos::new(7),
            0,
        );

        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: wid,
            rows: vec![crate::window::DisplayRowSnapshot {
                truncated_end_buffer_pos: None,
                row: 0,
                y: 0,
                height: 16,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: 0,
                end_col: 0,
                start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(12)),
                end_source: Default::default(),
                leading_skip: Default::default(),
                scrolled_start: None,
                fringe: Default::default(),
            }],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let result = super::builtin_window_end(&mut ev, &[]).expect("window-end");
    assert_eq!(
        result,
        Value::fixnum(8),
        "the atomically published GNU window-end tuple is the sole authority"
    );
}

#[test]
fn window_end_record_at_eob_never_exceeds_point_max() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    ev.edit
        .buffers
        .get_mut(buf)
        .expect("scratch buffer")
        .insert("hello");
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;
    let point_max = ev
        .edit
        .buffers
        .get(buf)
        .expect("scratch buffer")
        .point_max_char_pos()
        .get()
        .saturating_add(1);

    let buffer_z_byte = ev
        .edit
        .buffers
        .get(buf)
        .expect("scratch buffer")
        .point_max_emacs_byte_pos();
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .find_window_mut(wid)
        .expect("selected window")
        .set_window_end_from_positions(
            LispCharPos1::from_one_based_usize(point_max),
            buffer_z_byte,
            LispCharPos1::from_one_based_usize(point_max),
            buffer_z_byte,
            0,
        );

    let result = super::builtin_window_end(&mut ev, &[]).expect("window-end");
    assert_eq!(result, Value::fixnum(point_max as i64));
}

#[test]
fn window_end_update_in_batch_returns_stored_end_without_estimate() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_variable("noninteractive", Value::T);
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    ev.edit
        .buffers
        .get_mut(buf)
        .expect("scratch buffer")
        .insert(&vec!["line of content"; 50].join("\n"));
    let fid = ev.frame_manager_mut().create_frame("F1", 80, 25, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;
    let point_max = ev
        .edit
        .buffers
        .get(buf)
        .expect("scratch buffer")
        .point_max_char_pos()
        .get();

    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        if let Some(crate::window::Window::Leaf { window_start, .. }) = frame.find_window_mut(wid) {
            *window_start = LispCharPos1::from_one_based_usize(50);
        } else {
            panic!("selected window should be a leaf");
        }
    }

    let result = super::builtin_window_end(&mut ev, &[Value::NIL, Value::T]).expect("window-end");
    assert_eq!(result, Value::fixnum(point_max as i64 + 1));
}

#[test]
fn window_end_update_returns_the_query_record_without_publishing_it() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_variable("noninteractive", Value::NIL);
    let buf = ev.edit.buffers.create_buffer("*window-end-layout-query*");
    ev.edit.buffers.set_current(buf);
    ev.edit
        .buffers
        .get_mut(buf)
        .expect("window-end buffer")
        .insert("//! Unicode — repro\nsecond line\nthird line\n");
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;
    ev.frame_manager_mut().get_mut(fid).expect("frame").initial = false;
    let buffer_z_char = LispCharPos1::from_one_based_usize(
        ev.edit
            .buffers
            .get(buf)
            .expect("window-end buffer")
            .point_max_char_pos()
            .get()
            .saturating_add(1),
    );
    let buffer_z_byte = ev
        .edit
        .buffers
        .get(buf)
        .expect("window-end buffer")
        .point_max_emacs_byte_pos();
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .find_window_mut(wid)
        .expect("selected window")
        .set_window_end_from_positions(
            buffer_z_char,
            buffer_z_byte,
            LispCharPos1::new(5),
            EmacsBytePos::new(4),
            0,
        );

    let calls = Rc::new(Cell::new(0));
    let observed_calls = Rc::clone(&calls);
    ev.install_window_layout_query(move |_eval, frame_id, window_id, _scope| {
        assert_eq!(frame_id, fid);
        assert_eq!(window_id, wid);
        observed_calls.set(observed_calls.get() + 1);
        crate::window::WindowLayoutQueryOutcome::Ready(crate::window::WindowLayoutQuery::new(
            LispCharPos1::new(17),
            None,
        ))
    })
    .expect("install the layout-query handler");

    let result = super::builtin_window_end(&mut ev, &[Value::NIL, Value::T]).expect("window-end");

    assert_eq!(
        result,
        Value::fixnum(17),
        "window-end UPDATE must return the stack-local query record"
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(
        super::builtin_window_end(&mut ev, &[Value::NIL, Value::NIL]).expect("stored window-end"),
        Value::fixnum(5),
        "a synchronous query must not overwrite retained redisplay state"
    );
}

#[test]
fn window_end_update_signals_when_installed_layout_query_does_not_converge() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_variable("noninteractive", Value::NIL);
    let buf = ev.edit.buffers.create_buffer("*window-end-layout-failure*");
    ev.edit.buffers.set_current(buf);
    ev.edit
        .buffers
        .get_mut(buf)
        .expect("buffer")
        .insert("one\ntwo\n");
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    ev.frame_manager_mut().get_mut(fid).expect("frame").initial = false;
    ev.install_window_layout_query(|_eval, _frame_id, _window_id, _scope| {
        crate::window::WindowLayoutQueryOutcome::Failed(
            crate::window::WindowLayoutQueryFailure::DidNotConverge,
        )
    })
    .expect("install the layout-query handler");

    let error = super::builtin_window_end(&mut ev, &[Value::NIL, Value::T])
        .expect_err("an installed adapter failure must not return stale retained state");
    let error = error.into_kind();
    let neovm_value::error::FlowKind::Signal(signal) = error else {
        panic!("expected a Lisp error signal, got {error:?}")
    };
    assert_eq!(signal.symbol_name(), "error");
    assert_eq!(
        signal
            .data
            .first()
            .copied()
            .and_then(Value::as_str_owned)
            .as_deref(),
        Some("Window layout query did not converge")
    );
}

#[test]
fn window_chrome_height_queries_prefer_last_redisplay_snapshot_when_available() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;

    // Recorded heights measure requested chrome; they do not create chrome
    // whose buffer format is nil (GNU WINDOW_*_LINE_HEIGHT predicates).
    let buffer = ev.edit.buffers.get_mut(buf).expect("buffer");
    buffer.set_buffer_local("header-line-format", Value::string("HEADER"));
    buffer.set_buffer_local("tab-line-format", Value::string("TAB"));

    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: wid,
            mode_line_height: 35,
            header_line_height: 35,
            tab_line_height: 34,
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    assert_eq!(
        super::builtin_window_mode_line_height(&mut ev, &[]).expect("mode-line height"),
        Value::fixnum(35)
    );
    assert_eq!(
        super::builtin_window_header_line_height(&mut ev, &vec![]).expect("header-line height"),
        Value::fixnum(35)
    );
    assert_eq!(
        super::builtin_window_tab_line_height(&mut ev, &vec![]).expect("tab-line height"),
        Value::fixnum(34)
    );
}

#[test]
fn window_body_pixel_edges_begin_below_rendered_header_and_tab_lines() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;

    // Rendered regions measure requested chrome (GNU WINDOW_*_LINE_HEIGHT
    // predicates require non-nil buffer formats for header/tab lines).
    let buffer = ev.edit.buffers.get_mut(buf).expect("buffer");
    buffer.set_buffer_local("header-line-format", Value::string("HEADER"));
    buffer.set_buffer_local("tab-line-format", Value::string("TAB"));

    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: wid,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            0.0, 22.0, 800.0, 562.0,
                        ),
                        tab_line: Some(neomacs_display_protocol::types::Rect::new(
                            0.0, 0.0, 800.0, 17.0,
                        )),
                        header_line: Some(neomacs_display_protocol::types::Rect::new(
                            0.0, 17.0, 800.0, 5.0,
                        )),
                        mode_line: Some(neomacs_display_protocol::types::Rect::new(
                            0.0, 584.0, 800.0, 16.0,
                        )),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    header_line_height: 999,
                    tab_line_height: 999,
                    points: vec![crate::window::DisplayPointSnapshot {
                        role: crate::window::DisplayPointRole::Glyph,
                        buffer_pos: neovm_edit::buffer::LispCharPos1::new(1),
                        x: 54,
                        y: 999,
                        width: 7,
                        height: 17,
                        row: 17,
                        col: 0,
                    }],
                    body_rows: vec![crate::window::PresentedBodyRowSnapshot {
                        output_row: 17,
                        body_row: 17,
                        body_y: 291,
                    }],
                    ..crate::window::WindowDisplaySnapshot::default()
                }],
            )
            .expect("presented geometry");
    }

    // GNU's `window-edges' (lisp/window.el:3839) computes a body's TOP as
    //   (window-pixel-top W) + (frame-internal-border-width FRAME)
    //   + (window-header-line-height W) + (window-tab-line-height W)
    // and it is Lisp there and here -- DIVERGENCES.md 154 deleted the Rust
    // subr.  Ask the four C primitives the Lisp reads: the RENDERED tab line
    // (17) and header line (5) must beat the stale 999s in the snapshot's
    // scalar fields, which is what this test is about.
    let top_body = ev
        .eval_str(
            "(+ (window-pixel-top) (frame-internal-border-width)
                (window-header-line-height) (window-tab-line-height))",
        )
        .expect("body top from the C primitives `window-edges' reads");
    assert_eq!(top_body, Value::fixnum(22));

    let posn = crate::emacs_core::xdisp::builtin_posn_at_point(
        &mut ev,
        &[Value::fixnum(1), Value::make_window(wid.0)],
    )
    .expect("posn-at-point");
    let posn = neovm_value::value::list_to_vec(&posn).expect("position list");
    assert!(posn[2].is_cons(), "position coordinates");
    assert!(posn[9].is_cons(), "position geometry");
    let glyph_y = posn[2].cons_cdr().as_fixnum().expect("glyph y");
    let glyph_height = posn[9].cons_cdr().as_fixnum().expect("glyph height");

    assert_eq!(
        top_body.as_fixnum().expect("body top") + glyph_y + glyph_height,
        330
    );
}

#[test]
fn gui_geometry_queries_distinguish_logical_layout_from_presented_output() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buffer = ev.edit.buffers.create_buffer("*geometry-invariant*");
    ev.edit.buffers.set_current(buffer);
    let frame_id = ev.frame_manager_mut().create_frame("gui", 800, 600, buffer);
    let window_id = ev
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let frame = ev.frame_manager_mut().get_mut(frame_id).expect("frame");
    frame.set_window_system(Some(Value::symbol("neo")));
    frame
        .find_window_mut(window_id)
        .expect("window")
        .set_bounds(crate::window::Rect::new(901.0, 902.0, 903.0, 904.0));

    assert_eq!(
        super::builtin_window_pixel_width(&mut ev, &vec![])
            .expect("GNU exposes the synchronous logical pixel width")
            .as_int(),
        Some(903),
        "window-pixel-width reads the window's current layout before first presentation"
    );
    assert_eq!(
        super::builtin_window_pixel_height(&mut ev, &vec![])
            .expect("GNU exposes the synchronous logical pixel height")
            .as_int(),
        Some(904),
        "window-pixel-height reads the window's current layout before first presentation"
    );
    assert_eq!(
        super::builtin_window_pixel_left(&mut ev, &vec![])
            .expect("GNU exposes the synchronous logical pixel origin")
            .as_int(),
        Some(901)
    );
    assert_eq!(
        super::builtin_window_pixel_top(&mut ev, &vec![])
            .expect("GNU exposes the synchronous logical pixel origin")
            .as_int(),
        Some(902)
    );
    assert_eq!(
        super::builtin_window_body_height(&mut ev, &vec![Value::NIL, Value::T])
            .expect("logical body geometry exists before first presentation")
            .as_int(),
        Some(888),
        "pre-presentation body height derives from synchronous layout and chrome state"
    );
}

#[test]
fn gui_window_pixel_edges_are_relative_to_the_window_area() {
    // GNU's root `w->pixel_top` is `FRAME_TOP_MARGIN_HEIGHT` and carries no
    // internal-border offset (window.c:5077-5105; window-edges adds the
    // border itself, lisp/window.el:3839).  A GTK3 frame's menu/tool bars are
    // toolkit widgets outside the native frame, so the oracle reports
    // `(window-pixel-top)` 0 with both bars on; Neomacs's own client-drawn
    // bars and border sit inside its window and must not leak into the Lisp
    // coordinate: a (cells 1 1) posframe anchor then lands at one character
    // height in both engines instead of 68 px lower.
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buffer = ev.edit.buffers.create_buffer("*pixel-top-chrome*");
    ev.edit.buffers.set_current(buffer);
    let frame_id = ev.frame_manager_mut().create_frame("gui", 800, 600, buffer);
    let window_id = ev
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    ev.eval_str("(modify-frame-parameters nil '((internal-border-width . 2)))")
        .expect("set the frame's internal border");
    {
        // Set the realized bar heights after the parameter write: reprojecting
        // bar geometry from parameters resets them to the frame's (absent)
        // `menu-bar-lines`/`tool-bar-lines`.
        let frame = ev.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.menu_bar_height = 17;
        frame.tool_bar_height = 34;
        frame.tab_bar_height = 20;
        frame.displays_chrome = true;
    }
    {
        let frame = ev.frame_manager_mut().get_mut(frame_id).expect("frame");
        // The window tree starts after the client-drawn chrome band
        // (17 + 34 + 20) and the 2 px internal border.
        frame
            .find_window_mut(window_id)
            .expect("window")
            .set_bounds(crate::window::Rect::new(2.0, 73.0, 800.0, 500.0));
    }
    // GNU's window-area origin is `FRAME_TOP_MARGIN_HEIGHT`, which keeps the
    // tab bar (20) but not the external menu/tool bars; the internal border is
    // added by `window-edges`, not part of any window's pixel origin
    // (lisp/window.el:3839).  So the root reports (0, 20) where the same
    // window is stored 73 px below the frame's top edge here.
    assert_eq!(
        super::builtin_window_pixel_left(&mut ev, &vec![])
            .expect("GUI window-pixel-left")
            .as_int(),
        Some(0),
        "the 2 px internal border is not part of the window-area origin"
    );
    assert_eq!(
        super::builtin_window_pixel_top(&mut ev, &vec![])
            .expect("GUI window-pixel-top")
            .as_int(),
        Some(20),
        "73 px from the frame origin is the 51 px external bar band plus the \
         2 px border below GNU's tab-bar-only top margin"
    );
}

#[test]
fn graphical_logical_window_origin_is_available_before_first_presentation() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        eval_with_gui_frame("(list (window-left-column) (window-top-line))"),
        ["OK (0 0)"],
        "GNU logical window edges exist before redisplay publishes pixel geometry"
    );
}

#[test]
fn presented_fringe_geometry_and_scrollbar_tuple_keep_live_gnu_configuration() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buffer = ev.edit.buffers.create_buffer("*geometry-tuples*");
    ev.edit.buffers.set_current(buffer);
    let frame_id = ev.frame_manager_mut().create_frame("gui", 800, 600, buffer);
    let window_id = ev
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let frame = ev.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
    }
    assert!(
        ev.frame_manager_mut()
            .set_window_fringes(window_id, &Value::fixnum(8), &Value::fixnum(0), true, true)
            .expect("fringe widths")
    );
    assert!(
        ev.frame_manager_mut()
            .set_window_scroll_bars(
                window_id,
                &Value::fixnum(0),
                Value::symbol("left"),
                &Value::fixnum(0),
                Value::symbol("bottom"),
                true,
                super::live_geometry::ScrollBarFitChrome::for_test(0),
            )
            .expect("zero scroll bars fit")
    );
    // Exercise a valid published zero-width realization while retaining the
    // live Lisp configuration fields.  The geometry tuple must not infer
    // these non-geometric values from absence of a positive-area rectangle.
    {
        let display = ev
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .find_window_mut(window_id)
            .expect("window")
            .display_mut()
            .expect("leaf display state");
        display.vertical_scroll_bar_type = Value::symbol("left");
        display.horizontal_scroll_bar_type = Value::symbol("bottom");
    }
    ev.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .prepare_and_activate_display_presentation_for_test(
            crate::window::geometry::PresentationId::new(1),
            vec![crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                regions: crate::window::PresentedWindowRegions {
                    outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
                    text_body: neomacs_display_protocol::types::Rect::new(8.0, 0.0, 792.0, 584.0),
                    left_fringe: Some(neomacs_display_protocol::types::Rect::new(
                        0.0, 0.0, 8.0, 584.0,
                    )),
                    left_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                        0.0, 0.0, 13.0, 577.0,
                    )),
                    horizontal_scroll_bar: Some(neomacs_display_protocol::types::Rect::new(
                        0.0, 577.0, 800.0, 7.0,
                    )),
                    ..Default::default()
                },
                regions_materialized: true,
                ..Default::default()
            }],
        )
        .expect("presented geometry");

    let fringes = super::builtin_window_fringes(&mut ev, &vec![]).expect("fringes");
    let scrollbars = super::builtin_window_scroll_bars(&mut ev, &vec![]).expect("scrollbars");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&fringes),
        "(8 0 t t)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&scrollbars),
        "(0 0 left 0 0 bottom t)"
    );

    {
        let display = ev
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .find_window_mut(window_id)
            .expect("window")
            .display_mut()
            .expect("leaf display state");
        display.scroll_bar_width = -1;
        display.vertical_scroll_bar_type = Value::T;
        display.scroll_bar_height = -1;
        display.horizontal_scroll_bar_type = Value::T;
        display.scroll_bars_persistent = false;
    }
    let inherited = super::builtin_window_scroll_bars(&mut ev, &vec![]).expect("scrollbars");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&inherited),
        // Inherited COLUMNS = FRAME_CONFIG_SCROLL_BAR_COLS = ceil(16 / 8) = 2 (src/xfns.c:2393-2407,
        // src/window.h:934-939); the 13 px presented band must not leak into it.
        "(nil 2 t nil 0 t nil)",
        "realized rectangles must not replace GNU's raw inherited tuple fields"
    );
}

/// `recenter` walks backward `target_line` screen lines from point. Exercises
/// the multi-line backward walk and the begv clamp -- the paths the 0-line /
/// 1-line cases above miss.

/// `recenter` counts SCREEN lines, so invisible text does not consume one.
///
/// GNU's positive-ARG branch runs the display iterator --
/// `start_display`, `move_it_by_lines (&it, 0)` to the head of the screen line
/// holding point, then `move_it_by_lines (&it, -nlines)` (src/window.c:7395-7407)
/// -- the same machinery `vertical-motion` uses, which steps over invisible
/// text without counting it. Verified under GNU in a PTY: with line 10 of a
/// 23-line buffer hidden by an `invisible` overlay and point on line 20,
/// `(recenter 12)` puts window-start on line 7, exactly where
/// `(vertical-motion -12)` lands; a buffer with nothing hidden puts it on
/// line 8. Neomacs answered line 8 in BOTH cases, because `recenter` walked
/// raw buffer newlines instead of screen lines.
///
/// `helm-css-scss--recenter` is `(recenter (/ (window-height) 2))`, which is
/// how this reached the terminal parity suite.

/// Multiple wheel events can dispatch their `scroll-up` commands before the
/// asynchronous GUI redisplay publishes a fresh window-end.  GNU keeps using
/// the explicit window-start in that interval, so same-direction commands
/// must advance monotonically rather than recentering around point.

/// Reproduces the interactive `-nw` bug: `M-x view-hello-file`, `C-v` to the
/// end of the buffer, then `M-v` appears to do nothing. Root cause: after
/// scroll-down recomputes window-start, GNU pulls point UP into the window
/// when it ended up BELOW the last visible line (window.c
/// `window_scroll_line_based`: opoint at/after the bottom is moved to the
/// start of the last visible line); point left outside the window makes the
/// next redisplay recenter around eob, snapping the view back.
///
/// GNU Emacs 31.0.90 ground truth (batch, body-height pinned to match this
/// harness), 200 x "line %03d\n" buffer, point at point-max:
///   scroll-down => start = point-of-last-window-full, point = start of the
///   LAST fully-visible window line (exact line start, no +1).

/// A near-full-screen scroll is measured in displayed screen rows, not raw
/// buffer newlines.  This matters for folded Org subtrees: invisible logical
/// lines occupy no part of the window and therefore cannot consume a page.

/// Page-up near the end of a large buffer must not restart display scanning at
/// `point-min` for every requested screen row.  That made one `C-b` in a
/// 149-KiB Org journal execute roughly `page_height * buffer_size` display
/// iterator steps and block the command loop for about 25 seconds.
#[test]
fn scroll_down_page_scans_buffer_once_not_once_per_screen_row() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buffer_id = ev.edit.buffers.create_buffer("*scroll-complexity*");
    ev.edit.buffers.set_current(buffer_id);
    let frame_id = ev
        .frame_manager_mut()
        .create_frame("scroll-complexity", 800, 600, buffer_id);
    ev.edit
        .buffers
        .insert_into_buffer(buffer_id, &"some journal text on this line\n".repeat(400));
    let end = ev
        .edit
        .buffers
        .get(buffer_id)
        .expect("scroll buffer")
        .emacs_byte_pos_to_lisp_char_pos(
            ev.edit
                .buffers
                .get(buffer_id)
                .expect("scroll buffer")
                .accessible_emacs_byte_region()
                .end(),
        );
    let window_id = ev
        .frame_manager()
        .get(frame_id)
        .expect("scroll frame")
        .selected_window;
    let (wm_frames, mut wm_buffers) = ev.frame_manager_and_buffer_view_mut();
    let window = wm_frames
        .get_mut(frame_id)
        .expect("scroll frame")
        .find_window_mut(window_id)
        .expect("scroll window");
    crate::window::window_markers::set_window_point_with_marker(&mut wm_buffers, window, end);
    crate::window::window_markers::set_window_start_with_marker(&mut wm_buffers, window, end);

    neovm_edit::test_support::authority::reset_screen_line_scan_steps_for_test();
    neovm_edit::test_support::authority::reset_display_stop_recomputes_for_test();
    super::builtin_scroll_down(&mut ev, &[Value::NIL]).expect("page up from end");
    let after_start = super::builtin_window_start(&mut ev, &vec![Value::make_window(window_id.0)])
        .expect("window-start after page up")
        .as_fixnum()
        .expect("window-start is an integer");
    let scan_steps = neovm_edit::emacs_core::indent::screen_line_scan_steps_for_test();
    let buffer_bytes = ev
        .edit
        .buffers
        .get(buffer_id)
        .expect("scroll buffer")
        .accessible_emacs_byte_region()
        .range()
        .len()
        .get();

    assert!(
        after_start < end.as_i64(),
        "page-up must move window-start backward: before={} after={after_start}",
        end.as_i64()
    );
    assert!(
        scan_steps < buffer_bytes.saturating_mul(2),
        "page-up rescanned the buffer per screen row: {scan_steps} display steps for \
         {buffer_bytes} buffer bytes"
    );
    // The DisplayStopCache must coalesce the invisible/display/composition
    // probes: over plain text they run once per stop (~one per screen line here,
    // since each line is far shorter than DISPLAY_STOP_CHAR_CAP), not once per
    // scanned character. Guard against regressing to per-char probing.
    let recomputes = neovm_edit::emacs_core::indent::display_stop_recomputes_for_test();
    assert!(
        recomputes.saturating_mul(4) < scan_steps,
        "display-stop cache did not coalesce property probes: {recomputes} stop recomputes \
         for {scan_steps} per-char scan steps (expected far fewer recomputes)"
    );
}

// ---------------------------------------------------------------------------
// `window-combination-limit` / side-window placement parity with GNU.
//
// GNU `Fsplit_window_internal` (src/window.c:5423-5431) decides whether a
// split wraps the target in a fresh parent from THREE inputs:
//
//     combination_limit = (Vwindow_combination_limit == Qt)   // dynamic var
//                        || NILP (o->parent)                  // splitting root
//                        || parent is ortho-combined;
//
// The per-window stored slot `w->combination_limit` is NOT consulted here; it
// only guards `recombine_windows` on the delete path (src/window.c:2616).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// `delete-window` space reclamation.
//
// `lisp/window.el`'s `delete-window` picks ONE sibling to absorb the deleted
// window's space -- `(or (window-left window) (window-right window))`, i.e. the
// previous sibling when there is one, else the next -- and stages the new size
// with `window--resize-this-window`.  GNU's `Fdelete_window_internal` then
// commits the staged `new_pixel` values with `window_resize_apply`.
//
// neomacs stages the same values (verified identical to GNU via an advice
// probe on `delete-window-internal`), so the primitive must apply them rather
// than invent a layout of its own.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// window-lines-pixel-dimensions
//
// Expected values are GNU 31.1's, recorded from the real binary on a 9x20 cell
// (`tmp/textsize2/gnu-wlpd.txt`).  The fixture below uses a 10x20 cell, so a
// pure-text width is GNU's scaled by 10/9.
// ---------------------------------------------------------------------------

/// A window holding `ab\n`, `abcd\n`, `abcdef\n` plus the empty row the final
/// newline opens, and the mode line below it -- the buffer GNU's `basic` run
/// measured.
///
/// Returns the evaluator, the window id, and the window's body width in pixels
/// (GNU's `window_width` under BODY, and the width an INVERSE answer measures
/// back from).
fn window_lines_pixel_dimensions_fixture() -> (Context, crate::window::WindowId, i64) {
    // `noninteractive' is what GNU's first bail tests, so the fixture has to
    // look like an interactive session for the matrix to be readable at all.
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_variable("noninteractive", Value::NIL);
    let buf = ev.edit.buffers.create_buffer("*wlpd*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("wlpd", 745, 422, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.char_width = 10.0;
        frame.char_height = 20.0;
        frame.font_pixel_size = 20.0;
        frame.font_ascent = 15.0;
        frame.set_window_system(Some(Value::symbol("x")));
        frame
            .root_window_mut()
            .set_bounds(crate::window::Rect::new(0.0, 0.0, 800.0, 442.0));
        // The rows the walk would have produced: `ab`, `abcd`, `abcdef`, the
        // empty last line, and the mode line at the window's foot.
        let row = |row: i64, y: i64, used: i64| crate::window::DisplayRowSnapshot {
            row,
            y,
            height: 20,
            start_x: 0,
            end_x: used,
            ..crate::window::DisplayRowSnapshot::default()
        };
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: wid,
            mode_line_height: 20,
            rows: vec![
                row(0, 0, 20),
                row(1, 20, 40),
                row(2, 40, 60),
                row(3, 60, 0),
                crate::window::DisplayRowSnapshot {
                    row: 21,
                    y: 422,
                    height: 20,
                    ..crate::window::DisplayRowSnapshot::default()
                },
            ],
            points: vec![
                crate::window::DisplayPointSnapshot {
                    buffer_pos: LispCharPos1::new(1),
                    role: crate::window::DisplayPointRole::Glyph,
                    x: 0,
                    y: 0,
                    width: 10,
                    height: 20,
                    row: 0,
                    col: 0,
                },
                crate::window::DisplayPointSnapshot {
                    buffer_pos: LispCharPos1::new(2),
                    role: crate::window::DisplayPointRole::Glyph,
                    x: 10,
                    y: 0,
                    width: 10,
                    height: 20,
                    row: 0,
                    col: 1,
                },
            ],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }
    let window = ev
        .frame_manager()
        .get(fid)
        .expect("frame")
        .find_window(wid)
        .cloned();
    let body = window_lines_pixel_dimensions_body_width(&ev, fid, window.as_ref().expect("window"));
    (ev, wid, body)
}

fn window_lines_pixel_dimensions_body_width(
    ev: &Context,
    fid: crate::window::FrameId,
    window: &crate::window::Window,
) -> i64 {
    super::window_body_width_pixels(&ev.frame_manager(), fid, window)
}

fn wlpd(eval: &mut Context, args: Vec<Value>) -> Value {
    super::builtin_window_lines_pixel_dimensions(eval, &args)
        .expect("window-lines-pixel-dimensions")
}

#[test]
fn window_lines_pixel_dimensions_reports_each_rows_width_and_bottom_edge() {
    crate::test_utils::init_test_tracing();
    let (mut ev, wid, _body) = window_lines_pixel_dimensions_fixture();
    let value = wlpd(&mut ev, vec![Value::make_window(wid.0)]);
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&value),
        // GNU: ((27 . 20) (45 . 40) (63 . 60) (9 . 80)) at a 9-pixel cell.
        "((30 . 20) (50 . 40) (70 . 60) (10 . 80))",
        "row width is the row's right edge; y is its bottom"
    );

    // BODY moves the two vertical boundaries, not the rows here (this window
    // has no tab or header line).
    let body = wlpd(
        &mut ev,
        vec![Value::make_window(wid.0), Value::NIL, Value::NIL, Value::T],
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&body),
        "((30 . 20) (50 . 40) (70 . 60) (10 . 80))",
        "GNU's body answer for this window"
    );

    // FIRST and LAST are matrix indices, not text-row indices.
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&wlpd(
            &mut ev,
            vec![Value::make_window(wid.0), Value::fixnum(1)]
        )),
        "((50 . 40) (70 . 60) (10 . 80))"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&wlpd(
            &mut ev,
            vec![
                Value::make_window(wid.0),
                Value::fixnum(0),
                Value::fixnum(1)
            ]
        )),
        "((30 . 20) (50 . 40))"
    );
}

#[test]
fn window_lines_pixel_dimensions_inverts_against_the_window_edge() {
    crate::test_utils::init_test_tracing();
    let (mut ev, wid, body) = window_lines_pixel_dimensions_fixture();
    // The window is 800 px wide; GNU's INVERSE measures from the row's right
    // edge back to it (`window_width - row->pixel_width`).
    let value = wlpd(
        &mut ev,
        vec![
            Value::make_window(wid.0),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::T,
        ],
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&value),
        "((770 . 20) (750 . 40) (730 . 60) (790 . 80))"
    );
    // ... and back from the BODY edge when BODY is non-nil.
    let value = wlpd(
        &mut ev,
        vec![
            Value::make_window(wid.0),
            Value::NIL,
            Value::NIL,
            Value::T,
            Value::T,
        ],
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&value),
        format!(
            "(({} . 20) ({} . 40) ({} . 60) ({} . 80))",
            body - 30,
            body - 50,
            body - 70,
            body - 10
        ),
        "INVERSE under BODY measures from `window_body_width (w, PIXELS)`"
    );
}

#[test]
fn window_lines_pixel_dimensions_left_reports_the_leftmost_glyph() {
    crate::test_utils::init_test_tracing();
    let (mut ev, wid, _body) = window_lines_pixel_dimensions_fixture();
    // LEFT reads the row's FIRST glyph, not the row: `window_width -
    // glyph->pixel_width`.  The fixture's first two rows publish a 10-pixel
    // span each; the rows with no span (the empty line) fall back to one cell.
    let value = wlpd(
        &mut ev,
        vec![
            Value::make_window(wid.0),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::T,
        ],
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&value),
        "((790 . 20) (790 . 40) (790 . 60) (790 . 80))"
    );
    let value = wlpd(
        &mut ev,
        vec![
            Value::make_window(wid.0),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::T,
            Value::T,
        ],
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&value),
        "((10 . 20) (10 . 40) (10 . 60) (10 . 80))"
    );
}

#[test]
fn window_lines_pixel_dimensions_stops_at_the_window_edge_and_the_mode_line() {
    crate::test_utils::init_test_tracing();
    let (mut ev, wid, body) = window_lines_pixel_dimensions_fixture();
    // A row that reaches the body's right edge has no room for the cursor
    // cell GNU appends at end of line, so it reports exactly what it drew.
    {
        let fid = ev.frame_manager().find_window_frame_id(wid).expect("frame");
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        let mut snapshot = frame.redisplay_snapshot(wid).expect("snapshot").clone();
        snapshot.rows[0].end_x = body;
        frame.replace_redisplay_cache_for_test(vec![snapshot]);
    }
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&wlpd(&mut ev, vec![Value::make_window(wid.0)])),
        format!("(({} . 20) (50 . 40) (70 . 60) (10 . 80))", body),
        "a full row is measured as it was drawn"
    );
}

#[test]
fn window_lines_pixel_dimensions_refuses_what_gnu_refuses() {
    crate::test_utils::init_test_tracing();
    let (mut ev, wid, _body) = window_lines_pixel_dimensions_fixture();
    // GNU `check_integer_range (first, 0, matrix->nrows)`.
    let err = super::builtin_window_lines_pixel_dimensions(
        &mut ev,
        &[Value::make_window(wid.0), Value::fixnum(100)],
    )
    .expect_err("an out-of-range FIRST signals");
    match err.into_kind() {
        // GNU `check_integer_range (first, 0, matrix->nrows)`: the upper bound
        // is the matrix's own row count.
        neovm_value::error::FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "args-out-of-range");
            assert_eq!(
                sig.data,
                vec![Value::fixnum(100), Value::fixnum(0), Value::fixnum(5)]
            );
        }
        other => panic!("expected args-out-of-range, got {other:?}"),
    }

    // A dead window is `window-live-p`, whatever the other arguments say.
    let fid = ev.frame_manager().find_window_frame_id(wid).expect("frame");
    let buffer = ev.edit.buffers.current_buffer().expect("buffer").id();
    let dead = ev
        .frame_manager_mut()
        .split_window(
            fid,
            wid,
            crate::window::SplitDirection::Vertical,
            buffer,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split the fixture window");
    assert!(ev.frame_manager_mut().delete_window(fid, dead));
    let err = super::builtin_window_lines_pixel_dimensions(
        &mut ev,
        &[Value::make_window(dead.0), Value::fixnum(0)],
    )
    .expect_err("a dead window signals");
    match err.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data.first(), Some(&Value::symbol("window-live-p")));
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }
}

/// GNU returns nil when there is no current matrix to read: a pseudo window,
/// batch, or a redisplay that has not run since the last change.
#[test]
fn window_lines_pixel_dimensions_returns_nil_without_a_current_matrix() {
    crate::test_utils::init_test_tracing();
    let (mut ev, wid, _body) = window_lines_pixel_dimensions_fixture();
    // Batch -- GNU's `if (noninteractive || w->pseudo_window_p) return Qnil;`
    // comes before the matrix is even looked at.
    ev.set_variable("noninteractive", Value::T);
    assert!(wlpd(&mut ev, vec![Value::make_window(wid.0)]).is_nil());
    ev.set_variable("noninteractive", Value::NIL);

    drop(ev);
    // A window whose rows were never committed.
    let mut fresh = Context::new(crate::test_utils::unit_runtime());
    let buf = fresh.edit.buffers.create_buffer("*empty*");
    fresh.edit.buffers.set_current(buf);
    let fid = fresh
        .frame_manager_mut()
        .create_frame("wlpd-empty", 800, 442, buf);
    let wid = fresh
        .frame_manager()
        .get(fid)
        .expect("frame")
        .selected_window;
    assert!(wlpd(&mut fresh, vec![Value::make_window(wid.0)]).is_nil());
}

/// #873: GNU's `WINDOW_HEADER_LINE_HEIGHT` / `WINDOW_MODE_LINE_HEIGHT` /
/// `WINDOW_TAB_LINE_HEIGHT` (window.h:1020-1043) and `window_box_height`
/// (xdisp.c:1307-1370) check live `window_wants_*_line` before reading the
/// last redisplay's chrome height. Setting or clearing a chrome format after
/// a materialized presentation must update chrome and body heights before the
/// next redisplay.
#[test]
fn window_chrome_and_body_heights_reflect_live_format_changes_before_redisplay() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 612, buf);
    let wid = ev.frame_manager().get(fid).expect("frame").selected_window;

    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.char_height = 17.0;
        frame
            .find_window_mut(wid)
            .expect("leaf")
            .bounds_mut()
            .height = 595.0;
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: wid,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 595.0),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            0.0, 0.0, 800.0, 578.0,
                        ),
                        mode_line: Some(neomacs_display_protocol::types::Rect::new(
                            0.0, 578.0, 800.0, 17.0,
                        )),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    mode_line_height: 17,
                    ..crate::window::WindowDisplaySnapshot::default()
                }],
            )
            .expect("presented geometry");
    }

    assert_eq!(
        super::builtin_window_mode_line_height(&mut ev, &[]).expect("baseline mode-line"),
        Value::fixnum(17)
    );
    assert_eq!(
        super::builtin_window_header_line_height(&mut ev, &vec![]).expect("baseline header-line"),
        Value::fixnum(0)
    );
    assert_eq!(
        super::builtin_window_body_height(&mut ev, &[Value::NIL, Value::T])
            .expect("baseline body px"),
        Value::fixnum(578)
    );

    // Adding a header line before redisplay estimates its height using
    // frame.char_height (17) and reduces body/text height immediately.
    ev.edit
        .buffers
        .get_mut(buf)
        .expect("buffer")
        .set_buffer_local("header-line-format", Value::string("cursor row walk"));
    assert_eq!(
        super::builtin_window_header_line_height(&mut ev, &vec![])
            .expect("header-line before redisplay"),
        Value::fixnum(17)
    );
    assert_eq!(
        super::builtin_window_mode_line_height(&mut ev, &[]).expect("mode-line before redisplay"),
        Value::fixnum(17)
    );
    assert_eq!(
        super::builtin_window_body_height(&mut ev, &[Value::NIL, Value::T])
            .expect("body px before redisplay"),
        Value::fixnum(561)
    );
    assert_eq!(
        super::builtin_window_body_height(&mut ev, &[]).expect("body lines before redisplay"),
        Value::fixnum(33)
    );
    assert_eq!(
        super::builtin_window_text_height(&mut ev, &[Value::NIL, Value::T])
            .expect("text px before redisplay"),
        Value::fixnum(561)
    );

    // Clearing mode-line-format before redisplay drops its height to 0
    // immediately even though the last presentation rendered a mode line.
    ev.edit
        .buffers
        .get_mut(buf)
        .expect("buffer")
        .set_buffer_local("mode-line-format", Value::NIL);
    assert_eq!(
        super::builtin_window_mode_line_height(&mut ev, &[])
            .expect("cleared mode-line before redisplay"),
        Value::fixnum(0)
    );
    assert_eq!(
        super::builtin_window_body_height(&mut ev, &[Value::NIL, Value::T])
            .expect("body px after clearing mode-line"),
        Value::fixnum(578)
    );

    // With a taller published mode line (23 px), adding a header line before
    // redisplay keeps the published 23 px mode line and adds 17 px header line.
    ev.edit
        .buffers
        .get_mut(buf)
        .expect("buffer")
        .set_buffer_local("mode-line-format", Value::string("MODE"));
    {
        let frame = ev.frame_manager_mut().get_mut(fid).expect("frame");
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(2),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: wid,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 595.0),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            0.0, 0.0, 800.0, 572.0,
                        ),
                        mode_line: Some(neomacs_display_protocol::types::Rect::new(
                            0.0, 572.0, 800.0, 23.0,
                        )),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    mode_line_height: 23,
                    ..crate::window::WindowDisplaySnapshot::default()
                }],
            )
            .expect("presented tall mode-line");
    }
    assert_eq!(
        super::builtin_window_mode_line_height(&mut ev, &[]).expect("tall mode-line"),
        Value::fixnum(23)
    );
    assert_eq!(
        super::builtin_window_header_line_height(&mut ev, &vec![]).expect("estimated header-line"),
        Value::fixnum(17)
    );
    assert_eq!(
        super::builtin_window_body_height(&mut ev, &[Value::NIL, Value::T])
            .expect("body px with tall mode-line and new header-line"),
        Value::fixnum(555)
    );
}

#[test]
fn delete_other_windows_internal_non_selected_frame_uses_fset_selected_window_semantics() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let b_f1 = ev.edit.buffers.create_buffer("*dow-f1*");
    let b_f2_a = ev.edit.buffers.create_buffer("*dow-f2-a*");
    let b_f2_b = ev.edit.buffers.create_buffer("*dow-f2-b*");
    let b_f2_c = ev.edit.buffers.create_buffer("*dow-f2-c*");
    ev.edit.buffers.switch_current(b_f1);

    let f1 = ev.frame_manager_mut().create_frame("F1", 800, 600, b_f1);
    let f2 = ev.frame_manager_mut().create_frame("F2", 800, 600, b_f2_a);
    assert!(ev.frame_manager_mut().select_frame(f1));
    assert_eq!(ev.frame_manager().selected_frame().map(|f| f.id), Some(f1));

    let w2a = ev.frame_manager().get(f2).expect("f2").selected_window;
    let w2b = ev
        .frame_manager_mut()
        .split_window(
            f2,
            w2a,
            crate::window::SplitDirection::Horizontal,
            b_f2_b,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split f2 horizontally");
    assert_eq!(
        super::builtin_window_use_time(&mut ev, &[super::window_value(w2b)])
            .expect("use-time before"),
        Value::fixnum(0)
    );

    // Leaf kept window on non-selected frame f2: updates f2's selected window
    // without switching selected-frame, current-buffer, or bumping use-time.
    super::builtin_delete_other_windows_internal(&mut ev, &[super::window_value(w2b)])
        .expect("delete-other-windows-internal on non-selected frame");
    assert_eq!(ev.frame_manager().selected_frame().map(|f| f.id), Some(f1));
    assert_eq!(ev.edit.buffers.current_buffer_id(), Some(b_f1));
    assert_eq!(ev.frame_manager().get(f2).expect("f2").selected_window, w2b);
    assert_eq!(
        super::builtin_window_use_time(&mut ev, &[super::window_value(w2b)])
            .expect("use-time after"),
        Value::fixnum(0)
    );

    // Internal kept window on non-selected frame f2 whose subtree excludes
    // f2's selected window: selects its LAST leaf (GNU Fprevious_window order)
    // without switching selected-frame, current-buffer, or bumping use-time.
    let w2_left = ev
        .frame_manager_mut()
        .split_window(
            f2,
            w2b,
            crate::window::SplitDirection::Horizontal,
            b_f2_a,
            None,
            crate::window::SplitPlacement::BeforeTarget,
        )
        .expect("split f2 again");
    let w2_left_bottom = ev
        .frame_manager_mut()
        .split_window(
            f2,
            w2_left,
            crate::window::SplitDirection::Vertical,
            b_f2_c,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split w2_left vertically");
    let int_win = ev
        .frame_manager()
        .get(f2)
        .expect("f2")
        .tree()
        .parent_of(w2_left)
        .expect("internal parent of w2_left");
    assert_eq!(ev.frame_manager().get(f2).expect("f2").selected_window, w2b);

    super::builtin_delete_other_windows_internal(&mut ev, &[super::window_value(int_win)])
        .expect("delete-other-windows-internal internal on non-selected frame");
    assert_eq!(ev.frame_manager().selected_frame().map(|f| f.id), Some(f1));
    assert_eq!(ev.edit.buffers.current_buffer_id(), Some(b_f1));
    assert_eq!(
        ev.frame_manager().get(f2).expect("f2").selected_window,
        w2_left_bottom
    );
    assert_eq!(
        super::builtin_window_use_time(&mut ev, &[super::window_value(w2_left_bottom)])
            .expect("last leaf use-time stays 0 on non-selected frame"),
        Value::fixnum(0)
    );
}

#[test]
fn delete_other_windows_internal_selected_frame_records_selection_and_validates_errors() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let b1 = ev.edit.buffers.create_buffer("*dow-sel-1*");
    let b2 = ev.edit.buffers.create_buffer("*dow-sel-2*");
    let b3 = ev.edit.buffers.create_buffer("*dow-sel-3*");
    ev.edit.buffers.switch_current(b1);

    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, b1);
    let w1 = ev.frame_manager().get(fid).expect("f1").selected_window;
    let w2 = ev
        .frame_manager_mut()
        .split_window(
            fid,
            w1,
            crate::window::SplitDirection::Horizontal,
            b2,
            None,
            crate::window::SplitPlacement::BeforeTarget,
        )
        .expect("split w1");
    let u1_before = super::builtin_window_use_time(&mut ev, &[super::window_value(w1)])
        .expect("u1 before")
        .as_fixnum()
        .expect("fixnum");
    assert_eq!(
        super::builtin_window_use_time(&mut ev, &[super::window_value(w2)]).expect("u2 before"),
        Value::fixnum(0)
    );

    // Keeping non-selected leaf w2 selects it and bumps its use-time.
    super::builtin_delete_other_windows_internal(&mut ev, &[super::window_value(w2)])
        .expect("delete-other-windows-internal w2");
    assert_eq!(ev.frame_manager().get(fid).expect("f1").selected_window, w2);
    assert_eq!(ev.edit.buffers.current_buffer_id(), Some(b2));
    let u2_after = super::builtin_window_use_time(&mut ev, &[super::window_value(w2)])
        .expect("u2 after")
        .as_fixnum()
        .expect("fixnum");
    assert!(u2_after > u1_before);

    // Keeping already-selected leaf w2 does NOT bump its use-time.
    let _w_extra = ev
        .frame_manager_mut()
        .split_window(
            fid,
            w2,
            crate::window::SplitDirection::Horizontal,
            b1,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split w2");
    super::builtin_delete_other_windows_internal(&mut ev, &[super::window_value(w2)])
        .expect("delete-other-windows-internal already-selected w2");
    assert_eq!(
        super::builtin_window_use_time(&mut ev, &[super::window_value(w2)]).expect("u2 unchanged"),
        Value::fixnum(u2_after)
    );

    // Explicit root == window errors; nil root on sole window is a no-op;
    // minibuffer window errors with GNU's exact message.
    assert_eq!(
        super::builtin_delete_other_windows_internal(
            &mut ev,
            &[super::window_value(w2), Value::NIL]
        )
        .expect("sole window nil root is no-op"),
        Value::NIL
    );
    let same_root_err = super::builtin_delete_other_windows_internal(
        &mut ev,
        &[super::window_value(w2), super::window_value(w2)],
    )
    .expect_err("explicit root == window must error");
    match same_root_err.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string(
                    "Specified root is not an ancestor of specified window"
                )]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
    let mini = ev
        .frame_manager()
        .get(fid)
        .expect("f1")
        .minibuffer_window
        .expect("minibuffer window");
    let mini_err =
        super::builtin_delete_other_windows_internal(&mut ev, &[super::window_value(mini)])
            .expect_err("minibuffer must error");
    match mini_err.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Can't expand minibuffer to full frame")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    // Internal kept window with selected window outside selects its LAST leaf
    // and bumps that leaf's use-time.
    let w_a = ev
        .frame_manager_mut()
        .split_window(
            fid,
            w2,
            crate::window::SplitDirection::Horizontal,
            b1,
            None,
            crate::window::SplitPlacement::BeforeTarget,
        )
        .expect("split w2 -> w_a");
    let w_b = ev
        .frame_manager_mut()
        .split_window(
            fid,
            w_a,
            crate::window::SplitDirection::Vertical,
            b3,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split w_a -> w_b");
    let int_win = ev
        .frame_manager()
        .get(fid)
        .expect("f1")
        .tree()
        .parent_of(w_a)
        .expect("internal parent");
    super::builtin_delete_other_windows_internal(&mut ev, &[super::window_value(int_win)])
        .expect("delete-other-windows-internal internal");
    assert_eq!(
        ev.frame_manager().get(fid).expect("f1").selected_window,
        w_b
    );
    assert_eq!(ev.edit.buffers.current_buffer_id(), Some(b3));
    let u_b = super::builtin_window_use_time(&mut ev, &[super::window_value(w_b)])
        .expect("u_b")
        .as_fixnum()
        .expect("fixnum");
    assert!(u_b > u2_after);
}

#[test]
fn delete_window_internal_switches_current_buffer_only_on_selected_frame_without_recording() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let b1 = ev.edit.buffers.create_buffer("*dwi-1*");
    let b2 = ev.edit.buffers.create_buffer("*dwi-2*");
    let b3 = ev.edit.buffers.create_buffer("*dwi-3*");
    ev.edit.buffers.switch_current(b1);

    let f1 = ev.frame_manager_mut().create_frame("F1", 800, 600, b1);
    let f2 = ev.frame_manager_mut().create_frame("F2", 800, 600, b3);
    assert!(ev.frame_manager_mut().select_frame(f1));

    // Delete the selected window on non-selected frame f2: must NOT change
    // current-buffer or bump use-time.
    let w2a = ev.frame_manager().get(f2).expect("f2").selected_window;
    let w2b = ev
        .frame_manager_mut()
        .split_window(
            f2,
            w2a,
            crate::window::SplitDirection::Horizontal,
            b2,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split f2");
    crate::test_support::window_deletion::delete_window_with_staged_sizes(&mut ev, w2a)
        .expect("delete selected window on non-selected frame");
    assert_eq!(ev.frame_manager().selected_frame().map(|f| f.id), Some(f1));
    assert_eq!(ev.edit.buffers.current_buffer_id(), Some(b1));
    assert_eq!(ev.frame_manager().get(f2).expect("f2").selected_window, w2b);
    assert_eq!(
        super::builtin_window_use_time(&mut ev, &[super::window_value(w2b)]).expect("w2b use-time"),
        Value::fixnum(0)
    );

    // Delete the globally selected window on f1: switches current-buffer to
    // surviving w1b without bumping w1b's use-time (GNU Fselect_window(..., Qt)).
    let w1a = ev.frame_manager().get(f1).expect("f1").selected_window;
    let w1b = ev
        .frame_manager_mut()
        .split_window(
            f1,
            w1a,
            crate::window::SplitDirection::Horizontal,
            b2,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split f1");
    crate::test_support::window_deletion::delete_window_with_staged_sizes(&mut ev, w1a)
        .expect("delete globally selected window");
    assert_eq!(ev.frame_manager().get(f1).expect("f1").selected_window, w1b);
    assert_eq!(ev.edit.buffers.current_buffer_id(), Some(b2));
    assert_eq!(
        super::builtin_window_use_time(&mut ev, &[super::window_value(w1b)])
            .expect("w1b use-time stays 0"),
        Value::fixnum(0)
    );
}

/// r2 MEDIUM 1 + 2: GNU `set_window_buffer` installs the buffer and runs its
/// bookkeeping (display count/time, weak-dedication clear, markers,
/// last-selected) BEFORE the fallible chrome setters, and applies margins
/// LAST (src/window.c:4347-4411, 4473). A fringe signal therefore leaves the
/// new buffer installed with GNU's bookkeeping, but the margins unchanged.
#[test]
fn set_window_buffer_bookkeeping_precedes_a_fallible_chrome_step() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));

    let name = " *swb-fneg-margin*";
    let buffer_id = ev.edit.buffers.create_buffer(name);
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "left-fringe-width", Value::fixnum(-5))
        .expect("left fringe");
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "left-margin-width", Value::fixnum(3))
        .expect("left margin");

    let pre_margins = ev
        .eval_str("(window-margins (selected-window))")
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("initial margins");
    let pre_fringes = ev
        .eval_str("(window-fringes (selected-window))")
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("initial fringes");
    ev.eval_str("(set-window-dedicated-p (selected-window) 'side)")
        .expect("weak dedication");
    let error = ev
        .eval_str(
            "(condition-case err
                 (set-window-buffer (selected-window) \" *swb-fneg-margin*\")
               (error (list (car err) (cdr err))))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("set-window-buffer");
    assert_eq!(
        error, "(args-out-of-range (-5 0 2147483647))",
        "the fringe width is extracted after the install"
    );

    let state = ev
        .eval_str(
            "(let ((w (selected-window)))
               (list (buffer-name (window-buffer w))
                     (window-margins w)
                     (window-dedicated-p w)
                     (buffer-local-value 'buffer-display-count
                                         (window-buffer w))
                     (and (buffer-local-value 'buffer-display-time
                                              (window-buffer w))
                          t)
                     (window-fringes w)))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("state after the signal");
    assert_eq!(
        state,
        format!("(\" *swb-fneg-margin*\" {pre_margins} nil 1 t {pre_fringes})"),
        "buffer installed, margins untouched, display count/time set and the weak dedication cleared"
    );

    // GNU marks the window for redisplay and a mode-line update BEFORE the
    // fallible chrome setters (src/window.c:4385-4386), so the fringe error
    // above must not skip either mark.
    let window_id = ev.frame_manager().get(fid).expect("frame").selected_window;
    assert!(
        !ev.gnu_window_needs_no_redisplay(fid, window_id),
        "a chrome error must not skip the redisplay mark"
    );
    assert!(
        ev.chrome_dirty().is_dirty(window_id),
        "a chrome error must not skip the mode-line mark"
    );

    // The horizontal scroll-bar kind takes the same path: the buffer is
    // installed and the margins stay unchanged.
    let name = " *swb-hbogus-margin*";
    let buffer_id = ev.edit.buffers.create_buffer(name);
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "left-margin-width", Value::fixnum(3))
        .expect("left margin");
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "horizontal-scroll-bar", Value::symbol("bogus"))
        .expect("horizontal scroll bar");
    let error = ev
        .eval_str(
            "(condition-case err
                 (set-window-buffer (selected-window) \" *swb-hbogus-margin*\")
               (error (list (car err) (cdr err))))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("set-window-buffer");
    assert_eq!(error, "(error (\"Invalid type of horizontal scroll bar\"))");
    let pre_margins = ev
        .eval_str("(window-margins (selected-window))")
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("margins before the horizontal signal");
    let state = ev
        .eval_str(
            "(list (buffer-name (window-buffer (selected-window)))
                   (window-margins (selected-window)))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("state after the horizontal signal");
    assert_eq!(state, format!("(\" *swb-hbogus-margin*\" {pre_margins})"));
}

/// r2 LOW 3, batch/TTY half: GNU `set_window_margins` is not TTY-guarded, so
/// a negative buffer-local margin installs the buffer and then signals
/// (src/window.c:8438-8443), leaving the margins unchanged.
#[test]
fn tty_set_window_buffer_negative_margin_installs_then_signals() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    // No `set_window_system`: this is a terminal frame.
    let name = " *swb-margin-neg-tty*";
    let buffer_id = ev.edit.buffers.create_buffer(name);
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "left-margin-width", Value::fixnum(-1))
        .expect("left margin");
    let error = ev
        .eval_str(
            "(condition-case err
                 (set-window-buffer (selected-window) \" *swb-margin-neg-tty*\")
               (error (list (car err) (cdr err))))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("set-window-buffer");
    assert_eq!(error, "(args-out-of-range (-1 0 2147483647))");
    let pre_margins = ev
        .eval_str("(window-margins (selected-window))")
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("initial margins");
    let state = ev
        .eval_str(
            "(list (buffer-name (window-buffer (selected-window)))
                   (window-margins (selected-window))
                   (buffer-local-value 'buffer-display-count
                                       (window-buffer (selected-window))))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("state after the signal");
    assert_eq!(
        state,
        format!("(\" *swb-margin-neg-tty*\" {pre_margins} 1)")
    );
}

/// r2 LOW 4: GNU `extract_dimension` is `check_integer_range (d, 0, INT_MAX)`;
/// a bignum is an integer, so it signals `args-out-of-range` with the original
/// value instead of `wrong-type-argument integerp`.
#[test]
fn bignum_dimensions_signal_args_out_of_range_from_both_entry_points() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    let bignum = Value::bignum(malachite::Integer::from(1u64) << 70u32);

    let name = " *swb-fbig*";
    let buffer_id = ev.edit.buffers.create_buffer(name);
    ev.edit
        .buffers
        .set_buffer_local_property(buffer_id, "left-fringe-width", bignum)
        .expect("bignum fringe");
    let error = ev
        .eval_str(
            "(condition-case err
                 (set-window-buffer (selected-window) \" *swb-fbig*\")
               (error (list (car err) (cdr err))))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("set-window-buffer");
    assert_eq!(
        error,
        "(args-out-of-range (1180591620717411303424 0 2147483647))"
    );

    let direct = ev
        .eval_str(
            "(condition-case err
                 (set-window-fringes (selected-window) 1180591620717411303424)
               (error (list (car err) (cdr err))))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("set-window-fringes");
    assert_eq!(
        direct, "(args-out-of-range (1180591620717411303424 0 2147483647))",
        "the shared extractor must reject the bignum the same way"
    );
}

/// GNU `Fset_window_fringes` passes an omitted RIGHT as nil, which
/// `extract_dimension` maps to -1 (the frame default width), not a copy of
/// LEFT (src/window.c:8533-8560).
#[test]
fn set_window_fringes_omitted_right_uses_the_frame_default() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let fid = ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    let default_right = ev
        .eval_str(
            "(progn (set-window-fringes (selected-window) nil nil)
                    (nth 1 (window-fringes (selected-window))))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("default fringes");
    let omitted = ev
        .eval_str(
            "(progn (set-window-fringes (selected-window) 5)
                    (window-fringes (selected-window)))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("omitted right");
    assert_eq!(
        omitted,
        format!("(5 {default_right} nil nil)"),
        "the omitted right width is the frame default, not a copy of the left"
    );
    let explicit = ev
        .eval_str(
            "(progn (set-window-fringes (selected-window) 5 5)
                    (window-fringes (selected-window)))",
        )
        .map(|value| neovm_eval::emacs_core::print::print_value(&value))
        .expect("explicit right");
    assert_eq!(explicit, "(5 5 nil nil)");
}

/// GNU `make_frame` shows the current buffer in the new root window through
/// `set_window_buffer` (`src/frame.c:1276-1289`, `src/window.c:4375-4381`):
/// the window's point is the buffer's point, so selecting the new window
/// leaves the buffer's point where it was.
#[test]
fn a_new_frame_window_shows_the_current_buffer_at_its_point() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    let probe = ev.edit.buffers.create_buffer("probe");
    ev.edit.buffers.set_current(probe);
    ev.edit.buffers.get_mut(probe).unwrap().insert("abcdef");
    let point = |ev: &Context| {
        ev.edit
            .buffers
            .get(probe)
            .unwrap()
            .point_char_pos()
            .to_lisp()
    };
    assert_eq!(point(&ev), LispCharPos1::new(7));
    let (frames, mut buffers) = ev.frame_manager_and_buffer_view_mut();
    let frame =
        crate::emacs_core::window_cmds::make_frame_plain(frames, &mut buffers, &[Value::NIL])
            .expect("make-frame");
    let frame_id = crate::window::FrameId(frame.as_frame_id().expect("frame id"));
    let window_id = ev.frame_manager().get(frame_id).unwrap().selected_window;
    match ev
        .frame_manager()
        .get(frame_id)
        .unwrap()
        .find_window(window_id)
    {
        Some(crate::window::Window::Leaf {
            buffer_id,
            point,
            window_start,
            ..
        }) => {
            assert_eq!(*buffer_id, probe);
            assert_eq!(
                (*point, *window_start),
                (LispCharPos1::new(7), LispCharPos1::ONE)
            );
        }
        other => panic!("expected the new root leaf, got {other:?}"),
    }
    crate::emacs_core::window_cmds::builtin_select_window(
        &mut ev,
        &[Value::make_window(window_id.0)],
    )
    .expect("select-window");
    // Selecting the new window left the buffer's point where it was.
    assert_eq!(point(&ev), LispCharPos1::new(7));
}

/// GNU `set_window_buffer` restricts the saved start to the buffer
/// (`set_marker_restricted`): a `last_window_start` past the end of a buffer
/// that shrank since is clamped to its accessible region.
#[test]
fn a_new_frame_window_start_is_restricted_to_the_buffer() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    let probe = ev.edit.buffers.create_buffer("probe");
    ev.edit.buffers.set_current(probe);
    ev.edit.buffers.get_mut(probe).unwrap().insert("abc");
    let _ = ev
        .edit
        .buffers
        .set_buffer_last_window_start(probe, LispCharPos1::new(7));
    let (frames, mut buffers) = ev.frame_manager_and_buffer_view_mut();
    let frame =
        crate::emacs_core::window_cmds::make_frame_plain(frames, &mut buffers, &[Value::NIL])
            .expect("make-frame");
    let frame_id = crate::window::FrameId(frame.as_frame_id().expect("frame id"));
    let frame = ev.frame_manager().get(frame_id).unwrap();
    assert_eq!(
        frame
            .find_window(frame.selected_window)
            .and_then(|w| w.window_start()),
        Some(LispCharPos1::new(4))
    );
}

/// A minibuffer-only child frame's root window is its minibuffer window,
/// shown with `set_window_buffer` on ` *Minibuf-0*` (GNU
/// `make_minibuffer_frame`): its point is that buffer's, not the current
/// buffer's.
#[test]
fn a_minibuffer_only_frame_root_shows_the_minibuffer_at_its_point() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let parent = ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    let minibuffer = ev.edit.buffers.create_buffer(" *Minibuf-0*");
    ev.edit.buffers.get_mut(minibuffer).unwrap().insert("ab");
    let probe = ev.edit.buffers.create_buffer("probe");
    ev.edit.buffers.set_current(probe);
    ev.edit.buffers.get_mut(probe).unwrap().insert("abcdef");
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), Value::make_frame(parent.0)),
        Value::cons(Value::symbol("minibuffer"), Value::symbol("only")),
    ]);
    let (frames, mut buffers) = ev.frame_manager_and_buffer_view_mut();
    let frame = crate::emacs_core::window_cmds::make_frame_plain(frames, &mut buffers, &[params])
        .expect("make-frame");
    let frame_id = crate::window::FrameId(frame.as_frame_id().expect("frame id"));
    let frame = ev.frame_manager().get(frame_id).unwrap();
    match frame.find_window(frame.root_window().id()) {
        Some(crate::window::Window::Leaf {
            buffer_id, point, ..
        }) => assert_eq!((*buffer_id, *point), (minibuffer, LispCharPos1::new(3))),
        other => panic!("expected the minibuffer root leaf, got {other:?}"),
    }
}

/// GNU `make_frame` (`src/frame.c:1274-1281`) does not show a hidden current
/// buffer (one whose name starts with a space) in the new frame unless
/// `expose-hidden-buffer` is non-nil; it shows `other_buffer_safely`'s choice.
#[test]
fn a_new_frame_avoids_a_hidden_current_buffer_unless_exposed() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    ev.frame_manager_mut().create_frame("F1", 800, 600, scratch);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(&ev);
    let hidden = ev.edit.buffers.create_buffer(" hidden");
    ev.edit.buffers.set_current(hidden);
    let root_buffer = |ev: &mut Context, policy| {
        let (frames, mut buffers) = ev.frame_manager_and_buffer_view_mut();
        let root = crate::emacs_core::window_cmds::NewFrameRootBuffer::choose(&mut buffers, policy);
        let frame = crate::emacs_core::window_cmds::make_frame_plain_on_terminal(
            frames,
            &mut buffers,
            &[Value::NIL],
            root,
            0,
            800,
            600,
        )
        .expect("make-frame");
        let frame_id = crate::window::FrameId(frame.as_frame_id().expect("frame id"));
        let frame = ev.frame_manager().get(frame_id).unwrap();
        frame
            .find_window(frame.selected_window)
            .and_then(|window| window.buffer_id())
    };
    use crate::emacs_core::window_cmds::HiddenBufferPolicy;
    assert_eq!(
        HiddenBufferPolicy::current(&ev),
        HiddenBufferPolicy::Avoid,
        "expose-hidden-buffer defaults to nil"
    );
    assert_eq!(
        root_buffer(&mut ev, HiddenBufferPolicy::Avoid),
        Some(scratch)
    );
    assert_eq!(
        root_buffer(&mut ev, HiddenBufferPolicy::Expose),
        Some(hidden)
    );
    // The current buffer stays the hidden one either way.
    assert_eq!(ev.edit.buffers.current_buffer_id(), Some(hidden));
}

/// Frames for the surrogate-minibuffer tests: F1 and F2 on the X window
/// system, and a child created under F1 with F1's minibuffer window.
fn surrogate_minibuffer_frames(
    ev: &mut Context,
) -> (
    crate::window::FrameId,
    crate::window::FrameId,
    crate::window::FrameId,
) {
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(scratch);
    let gui_frame = |ev: &mut Context, name: &str| {
        let id = ev.frame_manager_mut().create_frame(name, 800, 600, scratch);
        let frame = ev.frame_manager_mut().get_mut(id).expect("frame");
        frame.set_window_system(Some(Value::symbol("x")));
        frame.char_width = 10.0;
        frame.char_height = 20.0;
        id
    };
    let f1 = gui_frame(ev, "f1");
    let f2 = gui_frame(ev, "f2");
    ev.frame_manager_mut().select_frame(f1);
    crate::emacs_core::terminal::pure::mark_selected_terminal_usable_for_test(ev);
    let f1_minibuffer = ev
        .frame_manager()
        .get(f1)
        .and_then(|frame| frame.minibuffer_window)
        .expect("f1 minibuffer window");
    let params = Value::list(vec![
        Value::cons(Value::symbol("parent-frame"), Value::make_frame(f1.0)),
        Value::cons(
            Value::symbol("minibuffer"),
            Value::make_window(f1_minibuffer.0),
        ),
    ]);
    let (frames, mut buffers) = ev.frame_manager_and_buffer_view_mut();
    let child = crate::emacs_core::window_cmds::make_frame_plain(frames, &mut buffers, &[params])
        .expect("child frame");
    let child = crate::window::FrameId(child.as_frame_id().expect("child id"));
    assert_eq!(
        ev.frame_manager()
            .get(child)
            .and_then(|frame| frame.minibuffer_window),
        Some(f1_minibuffer),
        "the child shares f1's minibuffer window"
    );
    (f1, f2, child)
}

fn delete_frame_error(
    ev: &mut Context,
    frame: crate::window::FrameId,
    mode: crate::emacs_core::window_cmds::DeleteFrameMode,
) -> Option<String> {
    use neovm_value::error::{FlowKind, FlowResultExt as _};
    match crate::emacs_core::window_cmds::delete_frame_owned(ev, frame, mode).kinded() {
        Ok(_) => None,
        Err(FlowKind::Signal(sig)) => sig.data.first().and_then(|message| {
            message
                .as_lisp_string()
                .and_then(|string| string.as_utf8_str().map(str::to_owned))
        }),
        Err(other) => panic!("unexpected flow {other:?}"),
    }
}

/// GNU `delete_frame` (`src/frame.c:2683-2699`) refuses to delete a frame
/// whose minibuffer window another live frame uses, even with FORCE `t`.  A
/// posframe-style child reparented away from F1 keeps F1's minibuffer, so F1
/// must stay (GH #1110).
#[test]
fn delete_frame_refuses_a_surrogate_minibuffer_frame() {
    use crate::emacs_core::window_cmds::DeleteFrameMode;
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let (f1, f2, child) = surrogate_minibuffer_frames(&mut ev);
    crate::emacs_core::frame::builtin_modify_frame_parameters(
        &mut ev,
        &[
            Value::make_frame(child.0),
            Value::list(vec![Value::cons(
                Value::symbol("parent-frame"),
                Value::make_frame(f2.0),
            )]),
        ],
    )
    .expect("reparent");
    for force_non_nil in [false, true] {
        assert_eq!(
            delete_frame_error(&mut ev, f1, DeleteFrameMode::Public { force_non_nil }).as_deref(),
            Some("Attempt to delete a surrogate minibuffer frame"),
            "force {force_non_nil}"
        );
        assert!(ev.frame_manager().get(f1).is_some());
        assert!(ev.frame_manager().get(child).is_some());
    }
    // `noelisp` deletes the dependent frame first, then F1.
    assert_eq!(
        delete_frame_error(&mut ev, f1, DeleteFrameMode::Noelisp),
        None
    );
    assert!(ev.frame_manager().get(f1).is_none());
    assert!(ev.frame_manager().get(child).is_none());
    assert!(ev.frame_manager().get(f2).is_some());
}

/// A child still under F1 is deleted with it before the surrogate check, so
/// deleting F1 succeeds (`src/frame.c:2646-2672`).
#[test]
fn delete_frame_takes_its_own_child_minibuffer_users_with_it() {
    use crate::emacs_core::window_cmds::DeleteFrameMode;
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let (f1, f2, child) = surrogate_minibuffer_frames(&mut ev);
    assert_eq!(
        delete_frame_error(
            &mut ev,
            f1,
            DeleteFrameMode::Public {
                force_non_nil: false
            }
        ),
        None
    );
    assert!(ev.frame_manager().get(f1).is_none());
    assert!(ev.frame_manager().get(child).is_none());
    assert!(ev.frame_manager().get(f2).is_some());
}

#[test]
fn next_and_previous_window_honor_minibuf_and_all_frames_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let scratch = ev.edit.buffers.create_buffer("*scratch*");
    let inactive_mini_buf = ev.edit.buffers.inactive_minibuffer().buffer();
    ev.edit.buffers.set_current(scratch);
    let make_gui_frame = |ev: &mut Context, name: &str| {
        let id = ev.frame_manager_mut().create_frame(name, 800, 600, scratch);
        let frame = ev.frame_manager_mut().get_mut(id).expect("frame");
        frame.set_window_system(Some(Value::symbol("x")));
        frame.char_width = 10.0;
        frame.char_height = 20.0;
        if let Some(mini) = frame.minibuffer_leaf.as_mut() {
            mini.replace_buffer_id(scratch, inactive_mini_buf);
        }
        id
    };
    let f1 = make_gui_frame(&mut ev, "f1");
    let f2 = make_gui_frame(&mut ev, "f2");
    ev.frame_manager_mut().select_frame(f1);

    let split_half = |ev: &mut Context,
                      fid: crate::window::FrameId|
     -> (
        crate::window::WindowId,
        crate::window::WindowId,
        crate::window::WindowId,
    ) {
        let w1 = ev.frame_manager().get(fid).unwrap().selected_window;
        let mini = ev
            .frame_manager()
            .get(fid)
            .unwrap()
            .minibuffer_window
            .unwrap();
        let half_h = ev
            .frame_manager()
            .get(fid)
            .unwrap()
            .find_window(w1)
            .unwrap()
            .bounds()
            .height as i64
            / 2;
        super::builtin_set_window_new_pixel(ev, &[Value::make_window(w1.0), Value::fixnum(half_h)])
            .expect("set-window-new-pixel");
        let w2_val = super::builtin_split_window_internal(
            ev,
            &[
                Value::make_window(w1.0),
                Value::fixnum(half_h),
                Value::NIL,
                Value::NIL,
            ],
        )
        .expect("split-window-internal");
        let w2 = crate::window::WindowId(w2_val.as_window_id().unwrap());
        (w1, w2, mini)
    };

    let (w1, w2, m1) = split_half(&mut ev, f1);
    let (w3, w4, m2) = split_half(&mut ev, f2);

    // GNU `frame-list` is newest-first: (f2 f1), so canonical window order is
    // [w3, w4, m2, w1, w2, m1].
    let tag = |val: Value| -> &'static str {
        let wid = crate::window::WindowId(val.as_window_id().expect("window"));
        if wid == w1 {
            "w1"
        } else if wid == w2 {
            "w2"
        } else if wid == m1 {
            "m1"
        } else if wid == w3 {
            "w3"
        } else if wid == w4 {
            "w4"
        } else if wid == m2 {
            "m2"
        } else {
            panic!("unexpected window {wid:?}")
        }
    };

    let run_seq =
        |ev: &mut Context, next: bool, minibuf: Value, all_frames: Value| -> Vec<&'static str> {
            [w1, w2, m1, w3, w4, m2]
                .into_iter()
                .map(|start| {
                    let args = [Value::make_window(start.0), minibuf, all_frames];
                    let res = if next {
                        super::builtin_next_window(ev, &args)
                    } else {
                        super::builtin_previous_window(ev, &args)
                    }
                    .expect("cycle window");
                    tag(res)
                })
                .collect()
        };

    let f1_val = Value::make_frame(f1.0);
    let f2_val = Value::make_frame(f2.0);
    let nomini = Value::symbol("nomini");
    let visible = Value::symbol("visible");
    let zero = Value::fixnum(0);
    let other = Value::symbol("other");

    // 1. Inactive minibuffers: match GNU Emacs 31.1 across all MINIBUF/ALL-FRAMES combinations.
    assert_eq!(
        run_seq(&mut ev, true, Value::NIL, Value::NIL),
        ["w2", "w1", "w1", "w4", "w3", "w3"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::NIL, Value::T),
        ["w2", "w3", "w3", "w4", "w1", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::NIL, visible),
        ["w2", "w3", "w3", "w4", "w1", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::NIL, zero),
        ["w2", "w3", "w3", "w4", "w1", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::NIL, f1_val),
        ["w2", "w1", "w1", "w1", "w1", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::NIL, f2_val),
        ["w3", "w3", "w3", "w4", "w3", "w3"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::NIL, other),
        ["w2", "w1", "w1", "w4", "w3", "w3"]
    );

    assert_eq!(
        run_seq(&mut ev, true, Value::T, Value::NIL),
        ["w2", "m1", "w1", "w4", "m2", "w3"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::T, Value::T),
        ["w2", "m1", "w3", "w4", "m2", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::T, f1_val),
        ["w2", "m1", "w1", "w1", "w1", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::T, f2_val),
        ["w3", "w3", "w3", "w4", "m2", "w3"]
    );

    assert_eq!(
        run_seq(&mut ev, true, nomini, Value::NIL),
        ["w2", "w1", "w1", "w4", "w3", "w3"]
    );
    assert_eq!(
        run_seq(&mut ev, true, nomini, Value::T),
        ["w2", "w3", "w3", "w4", "w1", "w1"]
    );

    assert_eq!(
        run_seq(&mut ev, false, Value::NIL, Value::NIL),
        ["w2", "w1", "w2", "w4", "w3", "w4"]
    );
    assert_eq!(
        run_seq(&mut ev, false, Value::NIL, Value::T),
        ["w4", "w1", "w2", "w2", "w3", "w4"]
    );
    assert_eq!(
        run_seq(&mut ev, false, Value::NIL, f1_val),
        ["w2", "w1", "w2", "w1", "w1", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, false, Value::NIL, f2_val),
        ["w3", "w3", "w3", "w4", "w3", "w4"]
    );

    assert_eq!(
        run_seq(&mut ev, false, Value::T, Value::NIL),
        ["m1", "w1", "w2", "m2", "w3", "w4"]
    );
    assert_eq!(
        run_seq(&mut ev, false, Value::T, Value::T),
        ["m2", "w1", "w2", "m1", "w3", "w4"]
    );
    assert_eq!(
        run_seq(&mut ev, false, Value::T, f1_val),
        ["m1", "w1", "w2", "w1", "w1", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, false, Value::T, f2_val),
        ["w3", "w3", "w3", "m2", "w3", "w4"]
    );

    assert_eq!(
        run_seq(&mut ev, false, nomini, Value::NIL),
        ["w2", "w1", "w2", "w4", "w3", "w4"]
    );
    assert_eq!(
        run_seq(&mut ev, false, nomini, Value::T),
        ["w4", "w1", "w2", "w2", "w3", "w4"]
    );

    // 2. Cross-frame explicit frame ALWAYS returns `frame-first-window`, even
    // when `frame-selected-window` is NOT the first window (GNU src/window.c:2879-2881).
    ev.frame_manager_mut().get_mut(f1).unwrap().selected_window = w2;
    assert_eq!(
        tag(
            super::builtin_next_window(&mut ev, &[Value::make_window(w3.0), Value::NIL, f1_val])
                .unwrap()
        ),
        "w1"
    );
    assert_eq!(
        tag(
            super::builtin_previous_window(&mut ev, &[Value::make_window(w3.0), Value::T, f1_val])
                .unwrap()
        ),
        "w1"
    );
    ev.frame_manager_mut().get_mut(f1).unwrap().selected_window = w1;

    // 3. Visibility / iconified filtering on ALL-FRAMES = 'visible vs 0 vs t.
    ev.frame_manager_mut().get_mut(f2).unwrap().visibility =
        crate::window::FrameVisibility::Iconified;
    assert_eq!(
        tag(
            super::builtin_next_window(&mut ev, &[Value::make_window(w2.0), Value::NIL, visible])
                .unwrap()
        ),
        "w1",
        "'visible skips iconified frame f2"
    );
    assert_eq!(
        tag(
            super::builtin_next_window(&mut ev, &[Value::make_window(w2.0), Value::NIL, zero])
                .unwrap()
        ),
        "w3",
        "0 includes iconified frame f2"
    );
    ev.frame_manager_mut().get_mut(f2).unwrap().visibility =
        crate::window::FrameVisibility::Invisible;
    assert_eq!(
        tag(
            super::builtin_next_window(&mut ev, &[Value::make_window(w2.0), Value::NIL, zero])
                .unwrap()
        ),
        "w1",
        "0 skips invisible frame f2"
    );
    assert_eq!(
        tag(
            super::builtin_next_window(&mut ev, &[Value::make_window(w2.0), Value::NIL, Value::T])
                .unwrap()
        ),
        "w3",
        "t includes invisible frame f2"
    );
    ev.frame_manager_mut().get_mut(f2).unwrap().visibility =
        crate::window::FrameVisibility::Visible;

    // 4. Active minibuffer on f1 (inactive m2 on f2): matches GNU Emacs 31.1 oracle table!
    // Notably, starting from w3/w4/m2 on f2 with MINIBUF=nil checks f2's minibuffer (m2, inactive),
    // so `(previous-window w3 nil t)` returns w2 (NOT m1), while starting on f1 includes m1!
    let depth_one = ev
        .edit
        .buffers
        .acquire_minibuffer(neovm_edit::buffer::MinibufferDepth::new(1))
        .minibuffer()
        .buffer();
    ev.activate_minibuffer_window_for_buffer(depth_one, LispString::from_utf8("M-x "), None)
        .expect("activate minibuffer on f1");
    assert_eq!(
        run_seq(&mut ev, true, Value::NIL, Value::NIL),
        ["w2", "m1", "w1", "w4", "w3", "w3"]
    );
    assert_eq!(
        run_seq(&mut ev, true, Value::NIL, Value::T),
        ["w2", "m1", "w3", "w4", "w1", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, true, nomini, Value::NIL),
        ["w2", "w1", "w1", "w4", "w3", "w3"]
    );
    assert_eq!(
        run_seq(&mut ev, true, nomini, Value::T),
        ["w2", "w3", "w3", "w4", "w1", "w1"]
    );
    assert_eq!(
        run_seq(&mut ev, false, Value::NIL, Value::NIL),
        ["m1", "w1", "w2", "w4", "w3", "w4"]
    );
    assert_eq!(
        run_seq(&mut ev, false, Value::NIL, Value::T),
        ["w4", "w1", "w2", "w2", "w3", "w4"]
    );
    assert_eq!(
        run_seq(&mut ev, false, nomini, Value::NIL),
        ["w2", "w1", "w2", "w4", "w3", "w4"]
    );
    assert_eq!(
        run_seq(&mut ev, false, nomini, Value::T),
        ["w4", "w1", "w2", "w2", "w3", "w4"]
    );

    // `window-list` with MINIBUF=nil also includes the active minibuffer (GNU Fwindow_list),
    // and `window-list-1` rotates minibuffer start windows to the front.
    let wl_active =
        super::builtin_window_list(&mut ev, &[f1_val, Value::NIL, Value::make_window(w1.0)])
            .expect("window-list active");
    let wl_active_tags: Vec<&str> = neovm_value::value::list_to_vec(&wl_active)
        .unwrap()
        .into_iter()
        .map(tag)
        .collect();
    assert_eq!(wl_active_tags, ["w1", "w2", "m1"]);

    let wl1_from_mini =
        super::builtin_window_list_1(&mut ev, &[Value::make_window(m1.0), Value::T, Value::NIL])
            .expect("window-list-1 from mini");
    let wl1_tags: Vec<&str> = neovm_value::value::list_to_vec(&wl1_from_mini)
        .unwrap()
        .into_iter()
        .map(tag)
        .collect();
    assert_eq!(wl1_tags, ["m1", "w1", "w2"]);

    // 5. Error conditions: non-window, dead window, dead frame.
    let dead_f = make_gui_frame(&mut ev, "dead");
    let dead_w = ev.frame_manager().get(dead_f).unwrap().selected_window;
    let _ = ev.frame_manager_mut().delete_frame(dead_f);
    let err_non_win = super::builtin_next_window(&mut ev, &[Value::fixnum(42)]).unwrap_err();
    assert_eq!(
        err_non_win.as_signal().unwrap().data[0],
        Value::symbol("window-live-p")
    );
    let err_dead_win =
        super::builtin_next_window(&mut ev, &[Value::make_window(dead_w.0)]).unwrap_err();
    assert_eq!(
        err_dead_win.as_signal().unwrap().data[0],
        Value::symbol("window-live-p")
    );
    let err_dead_frame_next = super::builtin_next_window(
        &mut ev,
        &[
            Value::make_window(w1.0),
            Value::NIL,
            Value::make_frame(dead_f.0),
        ],
    )
    .unwrap_err();
    assert_eq!(
        err_dead_frame_next.as_signal().unwrap().data[0],
        Value::symbol("frame-live-p")
    );
    let err_dead_frame_prev = super::builtin_previous_window(
        &mut ev,
        &[
            Value::make_window(w1.0),
            Value::NIL,
            Value::make_frame(dead_f.0),
        ],
    )
    .unwrap_err();
    assert_eq!(
        err_dead_frame_prev.as_signal().unwrap().data[0],
        Value::symbol("frame-live-p")
    );
    // GNU `window-list-1` on a dead frame returns `nil` (does not signal).
    let dead_wl1 = super::builtin_window_list_1(
        &mut ev,
        &[
            Value::make_window(w1.0),
            Value::NIL,
            Value::make_frame(dead_f.0),
        ],
    )
    .expect("window-list-1 dead frame");
    assert_eq!(dead_wl1, Value::NIL);
}

#[test]
fn next_window_visible_and_zero_filter_by_selected_frame_terminal_and_surrogate_focus() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let (f1, f2, child) = surrogate_minibuffer_frames(&mut ev);
    let w1 = ev.frame_manager().get(f1).unwrap().selected_window;
    let m1 = ev
        .frame_manager()
        .get(f1)
        .unwrap()
        .minibuffer_window
        .unwrap();
    let w_child = ev.frame_manager().get(child).unwrap().selected_window;

    // Surrogate minibuffer (`child` shares `m1` owned by `f1`):
    // With `focus_frame` redirected to `f1`, `ALL-FRAMES = nil` and `MINIBUF = t`
    // includes `child`'s window in `f1`'s cycle (GNU src/window.c:2806-2814).
    ev.frame_manager_mut().get_mut(child).unwrap().focus_frame = Value::make_frame(f1.0);
    let list_with_focus =
        super::builtin_window_list_1(&mut ev, &[Value::make_window(w1.0), Value::T, Value::NIL])
            .expect("window-list-1 surrogate focused");
    let focused_vec = neovm_value::value::list_to_vec(&list_with_focus).unwrap();
    assert!(focused_vec.contains(&Value::make_window(w_child.0)));
    assert!(focused_vec.contains(&Value::make_window(m1.0)));

    // Without focus redirection (`focus_frame = nil`), `child` is excluded from
    // `f1`'s `ALL-FRAMES = nil` cycle (Bug#24500).
    ev.frame_manager_mut().get_mut(child).unwrap().focus_frame = Value::NIL;
    let list_without_focus =
        super::builtin_window_list_1(&mut ev, &[Value::make_window(w1.0), Value::T, Value::NIL])
            .expect("window-list-1 surrogate unfocused");
    let unfocused_vec = neovm_value::value::list_to_vec(&list_without_focus).unwrap();
    assert!(!unfocused_vec.contains(&Value::make_window(w_child.0)));

    // GNU `Fwindow_list` on a surrogate-minibuffer frame does NOT include the
    // surrogate owner's minibuffer window `m1` (which belongs to `f1`, not `child`).
    let child_wl = super::builtin_window_list(&mut ev, &[Value::make_frame(child.0), Value::T])
        .expect("window-list surrogate frame");
    assert_eq!(
        neovm_value::value::list_to_vec(&child_wl).unwrap(),
        vec![Value::make_window(w_child.0)],
        "(window-list child t) must not include surrogate owner f1's minibuffer"
    );

    // Minibuffer-only frame (`FrameMinibuffer::Only` / `(minibuffer . only)`):
    // cross-frame `next-window` returns `frame-first-window` (`m_only`),
    // inactive `(window-list f_only nil)` is `nil`, and `MINIBUF = t` lists `(m_only)`.
    let inactive_mini_buf = ev.edit.buffers.inactive_minibuffer().buffer();
    let only_params = Value::list(vec![Value::cons(
        Value::symbol("minibuffer"),
        Value::symbol("only"),
    )]);
    let f_only_val = {
        let (frames, mut buffers) = ev.frame_manager_and_buffer_view_mut();
        crate::emacs_core::window_cmds::make_frame_plain(frames, &mut buffers, &[only_params])
            .expect("minibuffer-only frame")
    };
    let f_only = crate::window::FrameId(f_only_val.as_frame_id().expect("f_only id"));
    let m_only = ev.frame_manager().get(f_only).unwrap().selected_window;
    {
        let frame_only = ev.frame_manager_mut().get_mut(f_only).unwrap();
        frame_only.minibuffer_leaf = None;
        frame_only.minibuffer_window = Some(m_only);
        if let Some(root) = frame_only.find_window_mut(m_only)
            && let Some(cur_buf) = root.buffer_id()
        {
            root.replace_buffer_id(cur_buf, inactive_mini_buf);
        }
    }
    assert_eq!(
        super::builtin_next_window(&mut ev, &[Value::make_window(w1.0), Value::NIL, f_only_val])
            .unwrap(),
        Value::make_window(m_only.0),
        "cross-frame next-window to a minibuffer-only frame returns its first window"
    );
    assert_eq!(
        super::builtin_next_window(
            &mut ev,
            &[Value::make_window(m_only.0), Value::NIL, f_only_val]
        )
        .unwrap(),
        Value::make_window(m_only.0),
        "single-window minibuffer-only frame returns itself when inactive"
    );
    assert_eq!(
        super::builtin_window_list(&mut ev, &[f_only_val, Value::NIL]).unwrap(),
        Value::NIL,
        "inactive minibuffer-only frame has empty (window-list f_only nil)"
    );
    assert_eq!(
        neovm_value::value::list_to_vec(
            &super::builtin_window_list(&mut ev, &[f_only_val, Value::T]).unwrap()
        )
        .unwrap(),
        vec![Value::make_window(m_only.0)],
        "minibuffer-only frame lists its sole window when MINIBUF=t"
    );
    let _ = ev.frame_manager_mut().delete_frame(f_only);

    // Different terminal ID: `'visible` and `0` restrict to `selected_frame`'s terminal,
    // while `t` spans all terminals (GNU src/window.c:2782-2805).
    let _ = ev.frame_manager_mut().delete_frame(child);
    let _ = ev.frame_manager_mut().delete_frame(f2);
    ev.frame_manager_mut().select_frame(f1);
    let scratch = ev.edit.buffers.current_buffer_id().expect("current buffer");
    let other_tid = ev.frame_manager().get(f1).unwrap().terminal_id() + 99;
    let f_other = ev.frame_manager_mut().create_frame_on_terminal(
        "f-other-term",
        other_tid,
        800,
        600,
        scratch,
    );
    let w2 = ev.frame_manager().get(f_other).unwrap().selected_window;

    assert_eq!(
        super::builtin_next_window(
            &mut ev,
            &[
                Value::make_window(w1.0),
                Value::NIL,
                Value::symbol("visible")
            ]
        )
        .unwrap(),
        Value::make_window(w1.0),
        "'visible must exclude frames on another terminal"
    );
    assert_eq!(
        super::builtin_next_window(
            &mut ev,
            &[Value::make_window(w1.0), Value::NIL, Value::fixnum(0)]
        )
        .unwrap(),
        Value::make_window(w1.0),
        "0 must exclude frames on another terminal"
    );
    assert_eq!(
        super::builtin_next_window(&mut ev, &[Value::make_window(w1.0), Value::NIL, Value::T])
            .unwrap(),
        Value::make_window(w2.0),
        "t must include frames on other terminals"
    );
}
