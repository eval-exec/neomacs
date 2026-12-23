//! Terminal frames keep GNU's one-cell rows even when the layout engine has
//! font metrics, as it does in a daemon that also holds a graphical
//! connection (GH #1069).
//!
//! GNU gives a terminal frame `column_width = line_height = 1`
//! (`src/frame.c:1184-1185`) and realizes its faces without fonts
//! (`realize_tty_face`, `src/xfaces.c`), so no face can make a terminal row,
//! including the mode line, taller than one line.
use super::*;

fn tty_frame_mode_line_height(engine: &mut LayoutEngine) -> i64 {
    let (mut eval, frame, _buffer, window) = incr_editing_frame("hello\nworld\n", 80, 24);
    {
        let frame = eval.frame_manager_mut().get_mut(frame).unwrap();
        frame.set_window_system(None);
        frame.char_width = 1.0;
        frame.char_height = 1.0;
    }
    eval.eval_str("(setq mode-line-format '(\"%b\"))").unwrap();
    // GNU's default `mode-line' face (`lisp/faces.el'): the box a terminal
    // frame must ignore.
    eval.eval_str(
        "(progn (internal-make-lisp-face 'mode-line)
                (internal-set-lisp-face-attribute
                 'mode-line :box '(:line-width -1 :style released-button) nil))",
    )
    .unwrap();
    let FrameLayoutAttempt::Prepared(_) = engine.redisplay_frame_attempt(&mut eval, frame) else {
        panic!("the terminal frame should prepare");
    };
    eval.frame_manager()
        .get(frame)
        .unwrap()
        .redisplay_snapshot(window)
        .expect("redisplay publishes the window snapshot")
        .mode_line_height
}

#[test]
fn tty_frame_mode_line_is_one_row_when_the_engine_has_fonts() {
    let mut engine = LayoutEngine::new();
    assert!(
        engine.font_metrics_service().is_some(),
        "a GUI-capable engine has fonts"
    );

    assert_eq!(tty_frame_mode_line_height(&mut engine), 1);
    // The terminal pass must not take the service away from the
    // window-system frames the same engine lays out.
    assert!(engine.font_metrics_service().is_some());
}

#[test]
fn tty_frame_mode_line_is_one_row_without_fonts() {
    let mut engine = LayoutEngine::new_without_font_metrics();
    assert_eq!(tty_frame_mode_line_height(&mut engine), 1);
}

#[test]
fn tty_frame_redisplay_prunes_dead_gui_frame_fontsets() {
    // Regression: `retire_removed_frame_owners` runs inside a terminal frame's
    // `FrameFontScope` where `FontServiceSlot` is `Withheld`. It must still
    // inspect and prune dead GUI frame fontsets via `owned()`/`owned_mut()`
    // rather than skipping cleanup when `visible()` is `None`.
    let mut engine = LayoutEngine::new();
    let (mut eval, gui_frame, buf_id, _window) = incr_editing_frame("hello\nworld\n", 640, 480);
    {
        let frame = eval.frame_manager_mut().get_mut(gui_frame).unwrap();
        frame.set_window_system(Some(neovm_core::emacs_core::Value::symbol("x")));
        frame.char_width = 8.0;
        frame.char_height = 16.0;
    }
    let FrameLayoutAttempt::Prepared(_) = engine.redisplay_frame_attempt(&mut eval, gui_frame)
    else {
        panic!("the GUI frame should prepare");
    };
    assert!(
        engine
            .font_metrics_service()
            .expect("GUI engine has font service")
            .keyed_fontset_frames()
            .any(|id| id == gui_frame.0),
        "laying out the GUI frame must register its fontset frame id"
    );

    // Create a terminal frame on the same daemon context, then delete the GUI frame.
    let tty_frame = eval
        .frame_manager_mut()
        .create_frame("tty-client", 80, 24, buf_id);
    bind_minibuffer_buffer(&mut eval, tty_frame);
    {
        let frame = eval.frame_manager_mut().get_mut(tty_frame).unwrap();
        frame.set_window_system(None);
        frame.char_width = 1.0;
        frame.char_height = 1.0;
    }
    let _ = eval.frame_manager_mut().delete_frame(gui_frame);
    assert!(eval.frame_manager().get(gui_frame).is_none());

    // Simulate a nested retire / read-only process query while a terminal
    // frame's `FrameFontScope` is actively withholding fonts from layout.
    {
        let mut scope = engine.frame_font_scope(&eval, tty_frame);
        assert!(
            !scope.test_frame_fonts().is_some(),
            "terminal scope must withhold fonts from layout"
        );
        assert!(
            scope.font_metrics_service().is_some(),
            "font_metrics_service() is process-wide (matching font_metrics_service_mut()) even while Withheld"
        );
        scope.retire_removed_frame_owners(&eval);
    }
    assert!(
        !engine
            .font_metrics_service()
            .expect("GUI engine still owns font service")
            .keyed_fontset_frames()
            .any(|id| id == gui_frame.0),
        "retire_removed_frame_owners inside a terminal scope must still prune deleted GUI frame fontsets"
    );
}

#[test]
fn frame_font_scope_restores_service_on_unwind() {
    let mut engine = LayoutEngine::new();
    let (mut eval, tty_frame, _buf_id, _window) = incr_editing_frame("hello\n", 80, 24);
    {
        let frame = eval.frame_manager_mut().get_mut(tty_frame).unwrap();
        frame.set_window_system(None);
    }
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut scope = engine.frame_font_scope(&eval, tty_frame);
        assert!(
            !scope.test_frame_fonts().is_some(),
            "terminal scope must withhold fonts from layout"
        );
        panic!("simulated layout panic inside terminal scope");
    }));
    assert!(outcome.is_err());
    assert!(
        engine.test_frame_fonts().is_some(),
        "dropping FrameFontScope on unwind must restore active font visibility"
    );
}
