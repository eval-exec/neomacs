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
