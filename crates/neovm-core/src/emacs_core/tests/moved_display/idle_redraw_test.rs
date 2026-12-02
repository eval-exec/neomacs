//! GNU `redraw_frame` (dispnew.c) invalidates all window display matrices,
//! even when Lisp-visible display state is unchanged.

use crate::window::DisplayFrameManagerExt;
use neovm_eval::emacs_core::eval::Context;
use std::cell::Cell;
use std::rc::Rc;

/// Restores a test-only override owned by the current test thread; it never
/// stores Lisp state or shares policy with another mutator.
struct IdleSkipOverride;

impl IdleSkipOverride {
    fn enable() -> Self {
        neovm_display::test_support::authority::set_redisplay_idle_skip_for_test(Some(true));
        Self
    }
}

impl Drop for IdleSkipOverride {
    fn drop(&mut self) {
        neovm_display::test_support::authority::set_redisplay_idle_skip_for_test(None);
    }
}

fn idle_context() -> (Context, Rc<Cell<usize>>) {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval
        .buffer_manager()
        .current_buffer_id()
        .expect("current buffer");
    eval.frame_manager_mut()
        .create_frame("idle-redraw", 640, 384, buffer);
    let layouts = Rc::new(Cell::new(0));
    let observed = Rc::clone(&layouts);
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        observed.set(observed.get() + 1);
        eval.buffer_manager()
            .current_buffer()
            .unwrap()
            .reset_unchanged_region();
        crate::test_utils::mock_redisplay::accept_all_frames(eval);
    }));
    eval.redisplay_with_force(true).expect("redisplay");
    eval.redisplay_with_force(true).expect("redisplay");
    assert_eq!(layouts.get(), 1, "the fixture must have an idle signature");
    (eval, layouts)
}

#[test]
fn redraw_frame_invalidates_idle_redisplay() {
    let _idle_skip = IdleSkipOverride::enable();
    let (mut eval, layouts) = idle_context();
    for form in ["(redraw-frame)", "(redraw-frame (selected-frame))"] {
        assert!(eval.eval_str(form).unwrap().is_nil());
        let before = layouts.get();
        eval.redisplay_with_force(true).expect("redisplay");
        assert_eq!(layouts.get(), before + 1, "{form} must schedule layout");
        eval.redisplay_with_force(true).expect("redisplay");
        assert_eq!(
            layouts.get(),
            before + 1,
            "unchanged redisplay remains idle"
        );
    }
}

#[test]
fn redraw_display_invalidates_idle_redisplay() {
    let _idle_skip = IdleSkipOverride::enable();
    let (mut eval, layouts) = idle_context();
    assert!(eval.eval_str("(redraw-display)").unwrap().is_nil());
    eval.redisplay_with_force(true).expect("redisplay");
    assert_eq!(layouts.get(), 2, "redraw-display must schedule layout");
    eval.redisplay_with_force(true).expect("redisplay");
    assert_eq!(layouts.get(), 2, "unchanged redisplay remains idle");
}

#[test]
fn recenter_redraw_invalidates_unchanged_idle_redisplay() {
    let _idle_skip = IdleSkipOverride::enable();
    let (mut eval, layouts) = idle_context();
    // An empty buffer keeps point and window-start at the same positions.
    eval.eval_str("(let ((recenter-redisplay t)) (recenter nil t))")
        .unwrap();
    eval.redisplay_with_force(true).expect("redisplay");
    assert_eq!(layouts.get(), 2, "full-frame recenter must schedule layout");
    eval.redisplay_with_force(true).expect("redisplay");
    assert_eq!(layouts.get(), 2, "unchanged redisplay remains idle");
}

#[test]
fn force_window_update_invalidates_idle_redisplay() {
    let _idle_skip = IdleSkipOverride::enable();
    let (mut eval, layouts) = idle_context();
    for form in [
        "(force-window-update)",
        "(force-window-update (selected-window))",
    ] {
        assert!(eval.eval_str(form).unwrap().is_truthy());
        let before = layouts.get();
        eval.redisplay_with_force(true).expect("redisplay");
        assert_eq!(layouts.get(), before + 1, "{form} must schedule layout");
        eval.redisplay_with_force(true).expect("redisplay");
        assert_eq!(
            layouts.get(),
            before + 1,
            "unchanged redisplay remains idle"
        );
    }
    let before = layouts.get();
    assert!(eval.eval_str("(force-window-update t)").unwrap().is_nil());
    eval.redisplay_with_force(true).expect("redisplay");
    assert_eq!(
        layouts.get(),
        before,
        "an invalid designator must not repaint"
    );
}

#[test]
fn paint_frame_parameters_invalidate_idle_redisplay_on_main_and_worker() {
    use crate::emacs_core::eval::RedisplayHookPolicyGuard;
    use crate::window::DisplayFrameExt;
    use neovm_value::value::Value;

    let _idle_skip = IdleSkipOverride::enable();
    for gnu in [false, true] {
        let _policy = if gnu {
            RedisplayHookPolicyGuard::gnu()
        } else {
            RedisplayHookPolicyGuard::legacy()
        };
        for from_worker in [false, true] {
            crate::test_utils::init_test_tracing();
            let mut eval = crate::test_utils::new_green_context();
            let buffer = eval
                .buffer_manager()
                .current_buffer_id()
                .expect("current buffer");
            let fid = eval
                .frame_manager_mut()
                .create_frame("idle-frame-params", 640, 384, buffer);
            eval.frame_manager_mut()
                .get_mut(fid)
                .expect("frame")
                .set_window_system(Some(Value::symbol("x")));
            neovm_eval::test_support::authority::start_green_threads_for_test(&mut eval)
                .expect("start Green runtime");
            eval.eval_str("(setq frame-inhibit-implied-resize t)")
                .expect("inhibit implied resize");

            let layouts = Rc::new(Cell::new(0usize));
            let observed = Rc::clone(&layouts);
            eval.install_frontend_redisplay(move |eval| {
                observed.set(observed.get() + 1);
                eval.buffer_manager()
                    .current_buffer()
                    .unwrap()
                    .reset_unchanged_region();
                crate::test_utils::mock_redisplay::accept_all_frames(eval);
                neovm_eval::emacs_core::eval::RedisplayOutcome::Painted
            });

            eval.eval_str("(redisplay t)").expect("warmup 1");
            eval.eval_str("(redisplay t)").expect("warmup 2");
            assert_eq!(
                layouts.get(),
                1,
                "gnu={gnu} worker={from_worker}: unchanged (redisplay t) must idle-skip"
            );

            let run_modify = |eval: &mut Context, alist: &str| {
                let form = if from_worker {
                    format!(
                        "(thread-join (make-thread (lambda () (modify-frame-parameters (selected-frame) '{alist}))))"
                    )
                } else {
                    format!("(modify-frame-parameters (selected-frame) '{alist})")
                };
                eval.eval_str(&form).unwrap_or_else(|err| {
                    panic!("gnu={gnu} worker={from_worker} {alist}: {err:?}")
                });
            };

            // Both generic-fallthrough paint parameters and matrix-geometry
            // parameters (even with root bounds unchanged) must defeat idle-skip,
            // matching GNU `x_frame_parm_handlers` / `gui_set_*`.
            let paint_cases: &[(&str, &str)] = &[
                ("cursor-color", "((cursor-color . \"#ff0000\"))"),
                ("border-color", "((border-color . \"#00ff00\"))"),
                ("mouse-color", "((mouse-color . \"#0000ff\"))"),
                (
                    "child-frame-border-width",
                    "((child-frame-border-width . 3))",
                ),
                ("line-spacing", "((line-spacing . 4))"),
                ("alpha-background", "((alpha-background . 80))"),
                ("screen-gamma", "((screen-gamma . 1.5))"),
                (
                    "scroll-bar-foreground",
                    "((scroll-bar-foreground . \"#112233\"))",
                ),
                (
                    "scroll-bar-background",
                    "((scroll-bar-background . \"#445566\"))",
                ),
                ("internal-border-width", "((internal-border-width . 6))"),
                ("right-divider-width", "((right-divider-width . 4))"),
                ("bottom-divider-width", "((bottom-divider-width . 4))"),
                ("left-fringe", "((left-fringe . 12))"),
                ("right-fringe", "((right-fringe . 12))"),
                ("vertical-scroll-bars", "((vertical-scroll-bars . nil))"),
                ("horizontal-scroll-bars", "((horizontal-scroll-bars . t))"),
                ("scroll-bar-width", "((scroll-bar-width . 16))"),
                ("scroll-bar-height", "((scroll-bar-height . 14))"),
                ("menu-bar-lines", "((menu-bar-lines . 0))"),
                ("tab-bar-lines", "((tab-bar-lines . 1))"),
                ("tool-bar-lines", "((tool-bar-lines . 1))"),
                ("tool-bar-position", "((tool-bar-position . bottom))"),
                (
                    "inhibit-double-buffering",
                    "((inhibit-double-buffering . t))",
                ),
                ("foreground-color", "((foreground-color . \"#eeeeee\"))"),
                ("background-color", "((background-color . \"#111111\"))"),
                ("cursor-type", "((cursor-type . bar))"),
            ];

            for (label, alist) in paint_cases {
                let before = layouts.get();
                run_modify(&mut eval, alist);
                eval.eval_str("(redisplay t)")
                    .expect("redisplay after param");
                assert_eq!(
                    layouts.get(),
                    before + 1,
                    "gnu={gnu} worker={from_worker}: {label} must defeat idle-skip on (redisplay t)"
                );
                eval.eval_str("(redisplay t)")
                    .expect("second idle redisplay");
                assert_eq!(
                    layouts.get(),
                    before + 1,
                    "gnu={gnu} worker={from_worker}: {label} must return to idle after painting"
                );
            }

            // Control: parameters whose GNU handlers do not mark redisplay/garbaged
            // must keep idle-skip intact.
            let non_paint_cases: &[(&str, &str)] = &[
                ("auto-raise", "((auto-raise . t))"),
                ("auto-lower", "((auto-lower . t))"),
                ("unsplittable", "((unsplittable . t))"),
                ("wait-for-wm", "((wait-for-wm . nil))"),
                ("sticky", "((sticky . t))"),
                ("skip-taskbar", "((skip-taskbar . t))"),
                ("no-accept-focus", "((no-accept-focus . t))"),
            ];
            for (label, alist) in non_paint_cases {
                let before = layouts.get();
                run_modify(&mut eval, alist);
                eval.eval_str("(redisplay t)").expect("idle redisplay");
                assert_eq!(
                    layouts.get(),
                    before,
                    "gnu={gnu} worker={from_worker}: non-paint {label} must not spuriously repaint"
                );
            }
        }
    }
}

#[test]
fn cursor_border_mouse_color_parameters_update_faces_and_face_change_count() {
    use crate::window::DisplayFrameExt;
    use neovm_value::value::Value;

    let mut eval = crate::test_utils::new_context();
    let buffer = eval
        .buffer_manager()
        .current_buffer_id()
        .expect("current buffer");
    let fid = eval
        .frame_manager_mut()
        .create_frame("face-color-sync", 640, 384, buffer);
    eval.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("x")));

    eval.eval_str(
        "(progn
           (internal-make-lisp-face 'cursor (selected-frame))
           (internal-make-lisp-face 'border (selected-frame))
           (internal-make-lisp-face 'mouse (selected-frame)))",
    )
    .expect("seed cursor/border/mouse faces");

    for (param, face, color) in [
        ("cursor-color", "cursor", "#ff0000"),
        ("border-color", "border", "#00ff00"),
        ("mouse-color", "mouse", "#0000ff"),
    ] {
        let before = eval.face_change_count();
        eval.eval_str(&format!(
            "(modify-frame-parameters (selected-frame) '(({param} . \"{color}\")))"
        ))
        .expect("modify color param");
        assert!(
            eval.face_change_count() > before,
            "{param} must bump face_change_count (GNU update_face_from_frame_parameter)"
        );
        let bg = eval
            .eval_str(&format!(
                "(internal-get-lisp-face-attribute '{face} :background (selected-frame))"
            ))
            .expect("internal-get-lisp-face-attribute");
        assert_eq!(
            bg.as_utf8_str(),
            Some(color),
            "{param} must sync {face} face :background"
        );
    }
}

/// Regression for the 77de UAF in `builtin_modify_frame_parameters`:
/// `update_face_from_frame_parameter` invokes Lisp `frame-set-background-mode`
/// after `frame.set_known_parameter(BackgroundColor, new_value)` has dropped
/// the frame's reference to the old color string. If GC runs inside
/// `frame-set-background-mode` (both for direct `modify-frame-parameters` and
/// for the internal Rust caller `internal-merge-in-global-face` ->
/// `publish_default_face_colors` -> `publish_face_attribute_to_frame_parameter`),
/// neither the overwritten old parameter value nor the Rust-constructed alist
/// / remaining alist entries may be reclaimed while still in use.
#[test]
fn modify_frame_parameters_survives_gc_inside_frame_set_background_mode() {
    use crate::window::DisplayFrameExt;
    use neovm_value::value::Value;

    let mut eval = crate::test_utils::new_context();
    let buffer = eval
        .buffer_manager()
        .current_buffer_id()
        .expect("current buffer");
    let fid = eval
        .frame_manager_mut()
        .create_frame("bg-mode-gc-uaf", 640, 384, buffer);
    eval.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .set_window_system(Some(Value::symbol("x")));

    eval.eval_str(
        "(progn
           (internal-make-lisp-face 'default nil)
           (internal-make-lisp-face 'default (selected-frame))
           (internal-make-lisp-face 'cursor (selected-frame))
           (defvar bg-gc-calls 0)
           (fset 'frame-set-background-mode
                 (lambda (_frame)
                   (setq bg-gc-calls (1+ bg-gc-calls))
                   (garbage-collect)))
           ;; Seed a fresh heap string as the initial background-color so the
           ;; only root is the frame parameter table.
           (modify-frame-parameters
            (selected-frame)
            (list (cons 'background-color (concat \"#\" \"ffffff\"))))
           ;; 1. Direct modify-frame-parameters with a fresh multi-entry alist:
           ;;    background-color runs first (reversed alist), overwrites the
           ;;    frame slot, and triggers GC inside frame-set-background-mode.
           (modify-frame-parameters
            (selected-frame)
            (list (cons 'cursor-color (concat \"#\" \"ff0000\"))
                  (cons 'background-color (concat \"#\" \"102030\"))))
           ;; 2. Internal Rust caller path (face_background_mode_gui_oracle):
           ;;    internal-merge-in-global-face -> publish_default_face_colors ->
           ;;    publish_face_attribute_to_frame_parameter ->
           ;;    builtin_modify_frame_parameters with a Rust-allocated alist.
           (internal-set-lisp-face-attribute
            'default :background (concat \"#\" \"080808\") 0)
           (internal-merge-in-global-face 'default (selected-frame)))",
    )
    .expect("modify-frame-parameters and internal-merge-in-global-face must survive GC");

    let bg = eval
        .eval_str("(frame-parameter (selected-frame) 'background-color)")
        .expect("read background-color");
    assert_eq!(bg.as_utf8_str(), Some("#080808"));
    let cursor = eval
        .eval_str("(frame-parameter (selected-frame) 'cursor-color)")
        .expect("read cursor-color");
    assert_eq!(cursor.as_utf8_str(), Some("#ff0000"));
    let calls = eval
        .eval_str("bg-gc-calls")
        .expect("read bg-gc-calls")
        .as_int();
    assert!(
        calls.unwrap_or(0) >= 3,
        "expected frame-set-background-mode GC hook to run on every background-color update, got {calls:?}"
    );
}
