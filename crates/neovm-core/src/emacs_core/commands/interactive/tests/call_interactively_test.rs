//! Rows for [`super::builtin_call_interactively_3`] that need no Lisp library.
//! The observable GNU behavior is in `neovm-oracle-tests`
//! (`call_interactively.rs`).

use super::*;
use crate::emacs_core::print::print_value;

fn eval_to_string(eval: &mut Context, source: &str) -> String {
    match eval.eval_str(source) {
        Ok(value) => print_value(&value),
        Err(error) => format!("{error:?}"),
    }
}

/// The letters that read nothing, with their arguments and what the command
/// history has for them.
#[test]
fn letters_that_read_no_input() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = eval_to_string(
        &mut eval,
        r#"(progn
             (fset 'use-region-p #'(lambda () t))
             (fset 'add-to-history
                   #'(lambda (var entry &rest _) (set var (list entry))))
             (setq current-prefix-arg '(4) command-history nil)
             (fset 'ci-probe
                   #'(lambda (&rest args)
                       (interactive "P\np\nd\nm\nr\nR\ne\nU\ni\nZCoding: ")
                       (mapcar #'(lambda (arg) (if (markerp arg) (list (marker-position arg)) arg))
                               args)))
             (insert "abcd")
             (goto-char 3)
             (set-marker (mark-marker) 2 (current-buffer))
             (setq current-prefix-arg nil)
             (list (call-interactively 'ci-probe t [?x (mouse-1 pos)])
                   command-history))"#,
    );
    assert_eq!(
        result,
        concat!(
            "((nil 1 3 2 2 3 (2) (3) (mouse-1 pos) nil nil nil) ",
            "((ci-probe nil 1 (point) (mark) (region-beginning) (region-end) ",
            "(use-region-beginning) (use-region-end) '(mouse-1 pos) nil nil nil)))"
        )
    );
}

/// GNU reads a `c` argument with `Fread_char` and the up event after a down
/// event with `Fread_event`.  Both check `inhibit-interaction` first, so
/// neither takes an unread event.
#[test]
fn inhibited_reads_leave_the_unread_events() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = eval_to_string(
        &mut eval,
        r#"(progn
             (setq unread-command-events (list ?a))
             (list (condition-case error
                       (let ((inhibit-interaction t))
                         (call-interactively #'(lambda (c) (interactive "c") c)))
                     (error error))
                   unread-command-events))"#,
    );
    assert_eq!(result, "((inhibited-interaction) (97))");
}

/// `position` arguments become integers when all of them have been read, and
/// a point marker that the command does not receive stops following edits.
#[test]
fn position_origin_decides_how_the_command_receives_it() {
    use PositionPassing::{AsRead, Integer};
    for (source, function, passing) in [
        (PositionSource::Point, "point", Integer),
        (PositionSource::Mark, "mark", Integer),
        (PositionSource::RegionBeginning, "region-beginning", Integer),
        (PositionSource::RegionEnd, "region-end", Integer),
        (
            PositionSource::UseRegionBeginning,
            "use-region-beginning",
            AsRead,
        ),
        (PositionSource::UseRegionEnd, "use-region-end", AsRead),
    ] {
        assert_eq!(<&'static str>::from(source), function);
        assert_eq!(source.passing(), passing);
    }
}
