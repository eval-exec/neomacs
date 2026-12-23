use super::*;

use crate::emacs_core::eval::Context;
use neovm_value::value::Value;
use neovm_value::value::list_to_vec;

use neovm_value::error::FlowKind;

use crate::test_utils::runtime_startup_eval_all;

use std::fs;

#[test]
fn eval_column_and_indentation_subset() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let col = ev
        .eval_str(
            r#"(with-temp-buffer (insert "abc") (goto-char (+ (point-min) 2)) (current-column))"#,
        )
        .expect("eval current-column");
    assert_eq!(col, Value::fixnum(2));

    let indent = ev
        .eval_str(
            r#"(with-temp-buffer (insert "  abc") (goto-char (point-max)) (current-indentation))"#,
        )
        .expect("eval current-indentation");
    assert_eq!(indent, Value::fixnum(2));

    let move_result = ev.eval_str(
        r#"(with-temp-buffer (insert "a\tb") (goto-char (point-min)) (move-to-column 5) (list (point) (current-column)))"#,
    )
    .expect("eval move-to-column");
    let items = list_to_vec(&move_result).expect("list result");
    assert_eq!(items, vec![Value::fixnum(3), Value::fixnum(8)]);
}

#[test]
fn current_column_and_move_to_column_treat_invisible_text_as_zero_width() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "aaaa\nbbbb\ncccc\n")
                 (put-text-property 5 10 'invisible t)
                 (list
                  (mapcar (lambda (p)
                            (goto-char p)
                            (current-column))
                          (number-sequence 5 11))
                  (progn
                    (goto-char 6)
                    (move-to-column 2)
                    (list (point) (current-column) (char-after)))))"#,
        )
        .expect("invisible column scan");
    assert_eq!(
        crate::emacs_core::print::print_value(&value),
        "((4 0 0 0 0 0 0) (10 0 10))"
    );
}

#[test]
fn current_column_counts_source_text_when_invisibility_requests_an_ellipsis() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "aaHIDDENbb")
                 (setq buffer-invisibility-spec '((fold . t)))
                 (put-text-property 3 9 'invisible 'fold)
                 (goto-char (point-max))
                 (current-column))"#,
        )
        .expect("ellipsis-bearing invisible column scan");

    // GNU `skip_invisible' receives a nil window from `current-column' and
    // deliberately leaves status-2 (ellipsis-bearing) source in the scan.
    assert_eq!(value, Value::fixnum(10));
}

#[test]
fn current_column_positions_on_a_long_newline_less_tail_match_short_lines() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    // A position-targeted column scan stops at its target and must not
    // resolve the line end: on a newline-less tail the line end is ZV, and
    // resolving it walked the whole buffer per probe (auto-hscroll's
    // pre-redisplay pass). Columns come from the line start, so every
    // position must answer exactly as it does on a short line.
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "xyz\n")
                 (insert (make-string 100000 ?a))
                 (list (progn (goto-char 5) (current-column))
                       (progn (goto-char 55) (current-column))
                       (progn (goto-char 100004) (current-column))
                       (progn (goto-char 2) (current-column))
                       (progn (goto-char 4) (current-column))
                       (progn (goto-char 100005)
                         (move-to-column 7)
                         (list (point) (current-column)))))"#,
        )
        .expect("eval long-line columns");
    let items = list_to_vec(&value).expect("list result");
    assert_eq!(
        items,
        vec![
            Value::fixnum(0),
            Value::fixnum(50),
            Value::fixnum(99999),
            Value::fixnum(1),
            Value::fixnum(3),
            Value::list(vec![Value::fixnum(12), Value::fixnum(7)]),
        ]
    );
}

#[test]
fn backward_vertical_motion_reaches_buffer_start_with_hidden_prefix() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
                 (dotimes (i 80) (insert (format "line %02d\n" i)))
                 (setq buffer-invisibility-spec '(hidden))
                 (put-text-property 1 3 'invisible 'hidden)
                 (goto-char 401)
                 (let ((moved (vertical-motion -60)))
                   (list moved (point))))"#,
        )
        .expect("backward motion past a hidden buffer prefix");
    // GNU Emacs 31.1, src/indent.c:vmotion: reaching BEGV preserves
    // the position reached and the actual row count, even if BEGV is hidden.
    assert_eq!(crate::emacs_core::print::print_value(&value), "(-50 1)");
}

#[test]
fn backward_vertical_motion_counts_hidden_prefix_rows_with_narrowing() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let value = ev
        .eval_str(
            r#"(mapcar
                 (lambda (case)
                   (with-temp-buffer
                     (dotimes (i 80) (insert (format "line %02d\n" i)))
                     (setq buffer-invisibility-spec (nth 0 case))
                     (when (nth 1 case) (narrow-to-region 81 641))
                     (let ((beg (point-min)))
                       (put-text-property beg (+ beg (nth 2 case))
                                          'invisible 'hidden))
                     (goto-char 401)
                     (let ((moved (vertical-motion -60)))
                       (list moved (point)))))
                 '(((hidden) nil 2)
                   ((hidden) t 2)
                   ((hidden) nil 80)
                   (((hidden . t)) nil 80)
                   ((hidden) t 80)))"#,
        )
        .expect("backward motion counts displayed, not hidden, rows");
    // GNU Emacs 31.1: a partially hidden first line still occupies a row;
    // whole hidden lines do not. Narrowing changes the accessible boundary.
    assert_eq!(
        crate::emacs_core::print::print_value(&value),
        "((-50 1) (-40 81) (-40 1) (-40 1) (-30 81))"
    );
}

#[test]
fn vertical_motion_skips_ellipsis_bearing_invisible_runs() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "head\nhidden1\nhidden2\ntail\n")
                 (setq buffer-invisibility-spec '((fold . t)))
                 (let ((overlay (make-overlay 5 21)))
                   (overlay-put overlay 'invisible 'fold))
                 (list
                  (progn (goto-char 1) (list (vertical-motion 1) (point)))
                  (progn (goto-char 1) (list (vertical-motion 2) (point)))))"#,
        )
        .expect("ellipsis-bearing invisible vertical motion");
    assert_eq!(
        crate::emacs_core::print::print_value(&value),
        "((1 22) (2 27))"
    );
}

#[test]
fn current_column_and_indentation_handle_unibyte_raw_bytes() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let buffer_id = ev.edit.buffers.current_buffer_id().expect("current buffer");
    ev.edit
        .buffers
        .set_buffer_multibyte_flag(buffer_id, false)
        .expect("set-buffer-multibyte should accept current buffer");
    ev.edit.buffers.insert_lisp_string_into_buffer_for_fixture(
        buffer_id,
        &neovm_value::heap_types::LispString::from_unibyte(vec![b' ', b'\t', 0xFF, b'a']),
    );

    let current_column = current_column(&mut ev).expect("current-column");
    assert_eq!(current_column, Value::fixnum(13));

    let current_indentation = current_indentation(&mut ev).expect("current-indentation");
    assert_eq!(current_indentation, Value::fixnum(8));
}

#[test]
fn move_to_column_handles_unibyte_raw_byte_display_width() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let buffer_id = ev.edit.buffers.current_buffer_id().expect("current buffer");
    ev.edit
        .buffers
        .set_buffer_multibyte_flag(buffer_id, false)
        .expect("set-buffer-multibyte should accept current buffer");
    ev.edit.buffers.insert_lisp_string_into_buffer_for_fixture(
        buffer_id,
        &neovm_value::heap_types::LispString::from_unibyte(vec![b' ', b'\t', 0xFF, b'a']),
    );
    ev.edit
        .buffers
        .goto_buffer_emacs_byte_pos(buffer_id, neovm_edit::buffer::EmacsBytePos::new(0));

    let reached = move_to_column(&mut ev, Value::fixnum(9), Value::NIL).expect("move-to-column");
    assert_eq!(reached, Value::fixnum(12));

    let buffer = ev.edit.buffers.get(buffer_id).expect("buffer");
    assert_eq!(buffer.point_emacs_byte_pos().get(), 3);
    let current_column = current_column(&mut ev).expect("current-column");
    assert_eq!(current_column, Value::fixnum(12));
}

#[test]
fn eval_move_to_column_wholenump_validation() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let err = move_to_column(&mut ev, Value::string("x"), Value::NIL).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("wholenump"), Value::string("x")]
            );
        }
        other => panic!("unexpected flow: {other:?}"),
    }
}

#[test]
fn eval_move_to_column_force_subset() {
    crate::test_utils::init_test_tracing();

    let mut ev = crate::test_utils::new_context();
    let buffer_id = ev.edit.buffers.current_buffer_id().expect("current buffer");
    ev.edit
        .buffers
        .insert_into_buffer(buffer_id, "abc")
        .expect("insert text");
    ev.edit
        .buffers
        .goto_buffer_emacs_byte_pos(buffer_id, neovm_edit::buffer::EmacsBytePos::new(0));

    let first = move_to_column(&mut ev, Value::fixnum(10), Value::T).expect("force eol");
    assert_eq!(first, Value::fixnum(10));
    let buffer = ev.edit.buffers.get(buffer_id).expect("buffer");
    assert_eq!(buffer.point_emacs_byte_pos().get(), 6);
    assert_eq!(buffer.buffer_string(), "abc\t  ");

    ev.edit
        .buffers
        .delete_buffer_emacs_byte_range(
            buffer_id,
            neovm_edit::buffer::EmacsByteRange::from_usize(
                0,
                ev.edit
                    .buffers
                    .get(buffer_id)
                    .unwrap()
                    .total_emacs_byte_len()
                    .get(),
            ),
        )
        .expect("clear buffer");
    ev.edit
        .buffers
        .insert_into_buffer(buffer_id, "a\tb")
        .expect("insert tab text");
    ev.edit
        .buffers
        .goto_buffer_emacs_byte_pos(buffer_id, neovm_edit::buffer::EmacsBytePos::new(0));
    let second = move_to_column(&mut ev, Value::fixnum(5), Value::T).expect("split tab");
    assert_eq!(second, Value::fixnum(5));
    let buffer = ev.edit.buffers.get(buffer_id).expect("buffer");
    assert_eq!(buffer.point_emacs_byte_pos().get(), 5);
    assert_eq!(buffer.buffer_string(), "a    \tb");

    ev.edit
        .buffers
        .delete_buffer_emacs_byte_range(
            buffer_id,
            neovm_edit::buffer::EmacsByteRange::from_usize(
                0,
                ev.edit
                    .buffers
                    .get(buffer_id)
                    .unwrap()
                    .total_emacs_byte_len()
                    .get(),
            ),
        )
        .expect("clear buffer");
    ev.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .set_buffer_local("indent-tabs-mode", Value::NIL);
    ev.edit
        .buffers
        .insert_into_buffer(buffer_id, "a\tb\n")
        .expect("insert tab line");
    ev.edit
        .buffers
        .goto_buffer_emacs_byte_pos(buffer_id, neovm_edit::buffer::EmacsBytePos::new(0));
    let third = move_to_column(&mut ev, Value::fixnum(4), Value::T).expect("split tab with spaces");
    assert_eq!(third, Value::fixnum(4));
    let buffer = ev.edit.buffers.get(buffer_id).expect("buffer");
    assert_eq!(buffer.point_emacs_byte_pos().get(), 4);
    assert_eq!(buffer.buffer_string(), "a       b\n");
}

#[test]
fn gnu_back_to_indentation_matches_simple_el() {
    crate::test_utils::init_test_tracing();
    let mut ev = gnu_simple_indent_eval();
    let results = eval_all(
        &mut ev,
        r#"(subrp (symbol-function 'back-to-indentation))
           (with-temp-buffer
             (insert "  abc")
             (goto-char (point-max))
             (back-to-indentation)
             (point))
           (with-temp-buffer
             (insert "   ")
             (goto-char (point-max))
             (back-to-indentation)
             (point))
           (with-temp-buffer
             (insert (string 9 97 98 99))
             (goto-char (point-max))
             (back-to-indentation)
             (point))
           (with-temp-buffer
             (insert (string 10 32 32 97 98 99))
             (goto-char (point-max))
             (back-to-indentation)
             (point))"#,
    );

    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], "OK 3");
    assert_eq!(results[2], "OK 4");
    assert_eq!(results[3], "OK 2");
    assert_eq!(results[4], "OK 4");
}

#[test]
fn gnu_indent_region_matches_indent_el() {
    crate::test_utils::init_test_tracing();
    let mut ev = gnu_indent_el_eval();
    let first = ev
        .eval_str(
            r#"(with-temp-buffer
          (insert (string 97 10 32 32 98 10 10 9 99))
          (indent-region (point-min) (point-max) 2)
          (append (buffer-string) nil))"#,
        )
        .expect("eval indent-region column");
    assert_eq!(
        list_to_vec(&first).expect("first byte list"),
        vec![
            Value::fixnum(32),
            Value::fixnum(32),
            Value::fixnum(97),
            Value::fixnum(10),
            Value::fixnum(32),
            Value::fixnum(32),
            Value::fixnum(98),
            Value::fixnum(10),
            Value::fixnum(10),
            Value::fixnum(32),
            Value::fixnum(32),
            Value::fixnum(99),
        ]
    );

    let second = ev
        .eval_str(
            r#"(with-temp-buffer
          (insert (string 97 10 32 32 98))
          (indent-region (point-min) (point-max))
          (append (buffer-string) nil))"#,
        )
        .expect("eval indent-region nil column");
    assert_eq!(
        list_to_vec(&second).expect("second byte list"),
        vec![Value::fixnum(97), Value::fixnum(10), Value::fixnum(98)]
    );

    let third = ev
        .eval_str(
            r#"(with-temp-buffer
          (insert (string 97 10 98))
          (indent-region (point-max) (point-min) 1)
          (append (buffer-string) nil))"#,
        )
        .expect("eval indent-region swapped bounds");
    assert_eq!(
        list_to_vec(&third).expect("third byte list"),
        vec![Value::fixnum(97), Value::fixnum(10), Value::fixnum(98)]
    );

    let fourth = ev
        .eval_str(
            r#"(with-temp-buffer
          (insert "a")
          (indent-region (point-min) (point-max) "x"))"#,
        )
        .expect("eval indent-region non-numeric column");
    assert_eq!(fourth, Value::T);
}

#[test]
fn gnu_indent_according_to_mode_matches_indent_el() {
    crate::test_utils::init_test_tracing();
    let mut ev = gnu_indent_el_eval();
    let first = ev
        .eval_str(
            r#"(with-temp-buffer
          (insert (string 32 32 97))
          (goto-char (point-max))
          (indent-according-to-mode)
          (append (buffer-string) nil))"#,
        )
        .expect("eval indent-according-to-mode");
    assert_eq!(
        list_to_vec(&first).expect("first byte list"),
        vec![Value::fixnum(97)]
    );

    let second = ev
        .eval_str(
            r#"(with-temp-buffer
          (insert (string 32 32 97))
          (goto-char (point-max))
          (indent-according-to-mode)
          (point))"#,
        )
        .expect("eval indent-according-to-mode point");
    assert_eq!(second, Value::fixnum(2));
}

#[test]
fn bootstrap_self_insert_command_uses_last_command_event() {
    crate::test_utils::init_test_tracing();
    let results = bootstrap_eval_all(
        r#"(with-temp-buffer
             (let ((last-command-event 10))
               (list (self-insert-command 1)
                     (point)
                     (append (buffer-string) nil))))"#,
    );
    assert_eq!(results[0], "OK (nil 2 (10))");
}

#[test]
fn bootstrap_newline_inserts_lf_in_simple_el() {
    crate::test_utils::init_test_tracing();
    let results = bootstrap_eval_all(
        r#"(with-temp-buffer
             (insert "ab")
             (goto-char 2)
             (list (newline)
                   (point)
                   (append (buffer-string) nil)))"#,
    );
    assert_eq!(results[0], "OK (nil 3 (97 10 98))");
}

#[test]
fn bootstrap_newline_marker_round_trip_in_simple_el() {
    crate::test_utils::init_test_tracing();
    let results = bootstrap_eval_all(
        r#"(with-temp-buffer
             (insert "ab")
             (goto-char 2)
             (let ((pos (point-marker)))
               (newline)
               (goto-char pos)
               (list (point)
                     (marker-position pos)
                     (append (buffer-string) nil))))"#,
    );
    assert_eq!(results[0], "OK (2 2 (97 10 98))");
}

#[test]
fn bootstrap_newline_copy_marker_sequence_matches_simple_el() {
    crate::test_utils::init_test_tracing();
    let results = bootstrap_eval_all(
        r#"(with-temp-buffer
             (insert "a b")
             (goto-char 3)
             (let ((pos (point-marker)))
               (newline)
               (save-excursion
                 (goto-char pos)
                 (setq pos (copy-marker pos t))
                 (list (point)
                       (marker-position pos)
                       (marker-insertion-type pos)
                       (append (buffer-string) nil)))))"#,
    );
    assert_eq!(results[0], "OK (3 3 t (97 32 10 98))");
}

#[test]
fn bootstrap_reindent_delete_horizontal_space_step_matches_simple_el() {
    crate::test_utils::init_test_tracing();
    let results = bootstrap_eval_all(
        r#"(with-temp-buffer
             (insert "a b")
             (goto-char 3)
             (let ((pos (point-marker)))
               (newline)
               (save-excursion
                 (goto-char pos)
                 (setq pos (copy-marker pos t))
                 (indent-according-to-mode)
                 (goto-char pos)
                 (delete-horizontal-space t))
               (list (point)
                     (append (buffer-string) nil))))"#,
    );
    assert_eq!(results[0], "OK (3 (97 10 98))");
}

#[test]
fn reindent_then_newline_and_indent_normalizes_split_whitespace() {
    crate::test_utils::init_test_tracing();
    let results = bootstrap_eval_all(
        r#"(with-temp-buffer
             (insert "a b")
             (goto-char 3)
             (list (reindent-then-newline-and-indent)
                   (point)
                   (append (buffer-string) nil)))"#,
    );
    assert_eq!(results[0], "OK (nil 3 (97 10 98))");
}

#[test]
fn wrong_arg_count_errors() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    // current-indentation takes no args
    assert!(eval.eval_str("(current-indentation 1)").is_err());
    // indent-to requires at least 1 arg
    assert!(eval.eval_str("(indent-to)").is_err());
    // indent-to accepts at most 2 args
    assert!(eval.eval_str("(indent-to 1 2 3)").is_err());
    // current-column takes no args
    assert!(eval.eval_str("(current-column 1)").is_err());
}

#[test]
fn indent_to_rejects_non_integer() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    assert!(indent_to(&mut eval, Value::string("foo"), Value::NIL).is_err());
}

#[test]
fn init_indent_vars_sets_defaults() {
    crate::test_utils::init_test_tracing();
    let mut obarray = neovm_value::symbol::Obarray::new();
    init_indent_vars(&mut obarray);

    assert_eq!(
        obarray.symbol_value_copied("tab-width").unwrap().as_int(),
        Some(8)
    );
    // `indent-tabs-mode' is a GNU `DEFVAR_BOOL' (`src/indent.c:2575') that
    // `bindings.el:1048' then makes buffer-local, so it is declared by
    // `defvar_bool::GNU_BOOL_VARIABLES' rather than here.
    assert_eq!(
        obarray
            .symbol_value_copied("standard-indent")
            .unwrap()
            .as_int(),
        Some(4)
    );
    assert!(
        obarray
            .symbol_value_copied("tab-stop-list")
            .unwrap()
            .is_nil()
    );

    // All should be special (dynamically bound)
    assert!(obarray.is_special("tab-width"));
    assert!(obarray.is_special("standard-indent"));
    assert!(obarray.is_special("tab-stop-list"));
}

#[test]
fn indent_for_tab_command_inserts_tab() {
    crate::test_utils::init_test_tracing();
    let mut ev = gnu_indent_el_eval();
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
             (insert "x")
             (goto-char 1)
             (indent-for-tab-command)
             (buffer-string))"#,
        )
        .expect("eval");
    assert_eq!(value.as_utf8_str(), Some("\tx"));
}

#[test]
fn eval_indent_to_inserts_padding_and_returns_column() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let first = ev
        .eval_str(
            r#"(with-temp-buffer
             (insert "abcdef")
             (goto-char (point-max))
             (list (current-column)
                   (indent-to 2)
                   (current-column)))"#,
        )
        .expect("first indent-to");
    assert_eq!(crate::emacs_core::print::print_value(&first), "(6 6 6)");

    let second = ev
        .eval_str(
            r#"(with-temp-buffer
             (list (current-column)
                   (indent-to 2 5)
                   (current-column)))"#,
        )
        .expect("second indent-to");
    assert_eq!(crate::emacs_core::print::print_value(&second), "(0 5 5)");
}

#[test]
fn eval_indent_to_inherits_text_properties() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abc:tag:")
                 (put-text-property 1 4 'p 1)
                 (goto-char 4)
                 (let ((indent-tabs-mode nil))
                   (indent-to 10))
                 (buffer-string))"#,
        )
        .expect("eval");
    assert_eq!(
        crate::emacs_core::print::print_value(&value),
        r#"#("abc       :tag:" 0 10 (p 1))"#
    );
}

#[test]
fn eval_move_to_column_force_inherits_text_properties_in_both_insertion_branches() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let value = ev
        .eval_str(
            r#"(list
                 (with-temp-buffer
                   (insert (propertize "x" :time "STAMP"))
                   (move-to-column 5 t)
                   (buffer-string))
                 (with-temp-buffer
                   (let ((indent-tabs-mode nil))
                     (insert (propertize "x" :time "STAMP") "\tz")
                     (goto-char (point-min))
                     (move-to-column 5 t)
                     (buffer-string))))"#,
        )
        .expect("move-to-column force property inheritance");
    assert_eq!(
        crate::emacs_core::print::print_value(&value),
        r#"(#("x    " 0 5 (:time "STAMP")) #("x       z" 0 8 (:time "STAMP")))"#
    );
}

#[test]
fn eval_move_to_column_force_honors_category_rear_nonsticky() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
                  (put 'padding-boundary 'rear-nonsticky t)
                  (insert (propertize "x" 'category 'padding-boundary 'probe t))
                  (let ((indent-tabs-mode nil))
                    (move-to-column 3 t))
                  (list (buffer-substring-no-properties (point-min) (point-max))
                        (get-text-property 1 'probe)
                        (get-text-property 2 'probe)
                        (get-text-property 2 'category)))"#,
        )
        .expect("move-to-column category rear-nonsticky boundary");
    assert_eq!(
        crate::emacs_core::print::print_value(&value),
        r#"("x  " t nil nil)"#
    );
}

#[test]
fn eval_indent_to_rejects_non_fixnump_minimum() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let results = ev.eval_str_each(
        r#"(with-temp-buffer (condition-case err (indent-to 4 nil) (error err)))
           (with-temp-buffer (condition-case err (indent-to 4 "x") (error err)))
           (with-temp-buffer (condition-case err (indent-to 4 t) (error err)))
           (with-temp-buffer (condition-case err (indent-to "x") (error err)))"#,
    );
    let printed: Vec<String> = results
        .iter()
        .map(super::super::format_eval_result)
        .collect();

    assert_eq!(printed[0], "OK 4");
    assert_eq!(printed[1], r#"OK (wrong-type-argument fixnump "x")"#);
    assert_eq!(printed[2], "OK (wrong-type-argument fixnump t)");
    assert_eq!(printed[3], r#"OK (wrong-type-argument fixnump "x")"#);
}

#[test]
fn eval_indent_builtins_respect_dynamic_and_buffer_local_settings() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let results = ev.eval_str_each(
        r#"(let ((tab-width 4))
             (with-temp-buffer
               (insert "a\tb")
               (goto-char (point-min))
               (forward-char 2)
               (list (current-column)
                     (current-indentation)
                     (move-to-column 3)
                     (current-column))))
           (let ((tab-width 4) (indent-tabs-mode t))
             (with-temp-buffer
               (list (indent-to 6 1)
                     (current-column)
                     (append (buffer-string) nil))))
           (with-temp-buffer
             (setq tab-width 4)
             (insert "\tb")
             (goto-char (point-max))
             (list (current-indentation) (current-column)))
           (with-temp-buffer
             (setq tab-width 4)
             (list (local-variable-p 'tab-width (current-buffer))
                   tab-width
                   (default-value 'tab-width)))"#,
    );
    let printed: Vec<String> = results
        .iter()
        .map(super::super::format_eval_result)
        .collect();

    assert_eq!(printed[0], "OK (4 0 4 4)");
    assert_eq!(printed[1], "OK (6 6 (9 32 32))");
    assert_eq!(printed[2], "OK (4 5)");
    assert_eq!(printed[3], "OK (t 4 8)");
}

#[test]
fn indent_for_tab_command_normalizes_leading_whitespace_at_point() {
    crate::test_utils::init_test_tracing();
    let mut ev = gnu_indent_el_eval();
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
             (insert "  x")
             (goto-char 3)
             (list (indent-for-tab-command) (point) (append (buffer-string) nil)))"#,
        )
        .expect("eval");
    let printed = crate::emacs_core::print::print_value(&value);
    assert_eq!(printed, "(nil 2 (9 120))");
}

#[test]
fn save_restriction_restores_full_buffer_after_widen_insert() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let value = ev
        .eval_str(
            r#"(with-temp-buffer
             (insert "x")
             (save-restriction
               (widen)
               (goto-char 1)
               (insert "\t"))
             (append (buffer-string) nil))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&value), "(9 120)");
}

#[test]
fn current_column_counts_display_space_width() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    // a(1) + space(5) + c(1) = 7 at end; a(1)+space(5)=6 just before c.
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abc")
                 (put-text-property 2 3 'display '(space :width 5))
                 (list (current-column) (progn (goto-char 3) (current-column))))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "(7 6)");
}

#[test]
fn current_column_counts_display_space_align_to() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    // a(1) -> align-to 10 adds (10-1)=9 -> 10, then c -> 11; goto 2 -> col 1.
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abc")
                 (put-text-property 2 3 'display '(space :align-to 10))
                 (list (current-column) (progn (goto-char 2) (current-column))))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "(11 1)");
}

#[test]
fn current_column_counts_display_space_relative_width() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    // a(1) + relative-width 2 * width(b=1) = 2 -> 3, then c -> 4; goto 2 -> 1.
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abc")
                 (put-text-property 2 3 'display '(space :relative-width 2))
                 (list (current-column) (progn (goto-char 2) (current-column))))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "(4 1)");
}

#[test]
fn current_column_counts_display_image_as_tty_placeholder() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    // GNU's display iterator gives image specs one canonical column on TTY,
    // while the display property still replaces the whole covered range.
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abcdef")
                 (put-text-property 2 4 'display '(image :type xpm :file "test.xpm" :width 10 :height 1))
                 (current-column))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "5");
}

#[test]
fn current_column_counts_display_slice_as_tty_placeholder() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abcdef")
                 (put-text-property 2 5 'display '(slice 0 0 3 1))
                 (list (current-column)
                       (progn (goto-char 5) (current-column))))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "(4 2)");
}

#[test]
fn current_column_float_width_is_not_honored_but_float_align_is() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    // GNU: a float `:width` is NOT honored -> char b stays 1 -> a+b+c = 3.
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abc")
                 (put-text-property 2 3 'display '(space :width 2.4))
                 (current-column))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "3");
    // GNU: a float `:align-to` IS honored -> round(7.6)=8, 8-1=7 -> col 8, c -> 9.
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abc")
                 (put-text-property 2 3 'display '(space :align-to 7.6))
                 (current-column))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "9");
}

#[test]
fn move_to_column_stops_at_display_space_run_end() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    // Column 4 falls inside the 5-wide space run; GNU does not split the run and
    // stops at its end (buffer pos 3).
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abc")
                 (put-text-property 2 3 'display '(space :width 5))
                 (move-to-column 4)
                 (point))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "3");
}

#[test]
fn current_column_counts_overlay_display_string() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    // overlay display "ZZ" over char b: a(1)+"ZZ"(2)+c(1) = 4; goto 2 -> 1.
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abc")
                 (let ((ov (make-overlay 2 3))) (overlay-put ov 'display "ZZ"))
                 (list (current-column) (progn (goto-char 2) (current-column))))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "(4 1)");
}

#[test]
fn move_to_column_stops_at_overlay_display_run_end() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    // overlay display "XX" over char b (pos 2..3): move-to-column 3 lands inside
    // the run -> stop at run end (pos 3); col 5 reaches char c's tail (pos 4).
    let v = ev
        .eval_str(
            r#"(with-temp-buffer
                 (insert "abcde")
                 (let ((ov (make-overlay 2 3))) (overlay-put ov 'display "XX"))
                 (list (progn (move-to-column 3) (point))
                       (progn (move-to-column 5) (point))))"#,
        )
        .expect("eval");
    assert_eq!(crate::emacs_core::print::print_value(&v), "(3 5)");
}

/// A per-character display scan must resolve its well-known symbol names once,
/// not on every advance. `display_advance_at` and the property probes it runs
/// per display stop (`display_run_at`, `composition_run_at` ->
/// `composition_width_at`, `invisible_source_run_end_byte`) used to spell
/// their names out (`Value::symbol("composition")`,
/// `Obarray::symbol_value("standard-display-table")`, ...), re-interning the
/// same handful of literals per character/probe -- ~4M `intern()` calls in a
/// single ELB `scroll` run, whose short-string memcmp cost also swung with
/// unrelated .rodata layout shifts. After one warm-up advance resolves the
/// cached `SymId`s, scanning a plain buffer must not intern at all.
#[test]
fn display_advance_interns_no_symbols_per_character() {
    crate::test_utils::init_test_tracing();

    let mut ev = crate::test_utils::new_context();
    let buffer_id = ev.edit.buffers.current_buffer_id().expect("current buffer");
    // 40 lines of 80 chars: the scan crosses DISPLAY_STOP_CHAR_CAP (100) many
    // times, so the stop branch -- and every property probe in it -- re-runs
    // during the scan, not only on the first character.
    let line = format!("{}\n", "x".repeat(80));
    ev.edit
        .buffers
        .insert_into_buffer(buffer_id, &line.repeat(40))
        .expect("insert text");
    ev.edit
        .buffers
        .goto_buffer_emacs_byte_pos(buffer_id, neovm_edit::buffer::EmacsBytePos::new(0));

    // Warm-up: the first advance resolves and caches every well-known id and
    // runs one full stop-probe pass.
    let stop = DisplayStopCache::new();
    display_advance_at(&mut ev, buffer_id, 0, 0, &stop).expect("warm-up advance");

    neovm_value::intern::reset_intern_calls();
    let mut byte = 0usize;
    let mut column = 0usize;
    let end = ev
        .edit
        .buffers
        .get(buffer_id)
        .expect("buffer")
        .accessible_emacs_byte_region()
        .end()
        .get();
    while byte < end {
        let Some(advance) =
            display_advance_at(&mut ev, buffer_id, byte, column, &stop).expect("advance")
        else {
            break;
        };
        assert!(
            advance.next_byte_for_test() > byte,
            "advance must progress at byte {byte}"
        );
        byte = advance.next_byte_for_test();
        column = column.saturating_add(advance.width_for_test());
    }
    assert_eq!(byte, end, "scan must reach the buffer end");
    let calls = neovm_value::intern::intern_calls();
    assert_eq!(
        calls,
        0,
        "per-character display scan interned symbol name(s): {:?}",
        neovm_value::intern::intern_call_names(),
    );
}

fn bootstrap_eval_all(src: &str) -> Vec<String> {
    runtime_startup_eval_all(src)
}

fn gnu_simple_indent_eval() -> Context {
    let project_root = crate::test_utils::workspace_root();
    let simple_path = project_root.join("lisp/simple.el");
    let simple_source = fs::read_to_string(&simple_path).expect("read GNU simple.el");

    let mut ev = crate::test_utils::new_context();
    install_bare_elisp_shims(&mut ev);
    ev.set_lexical_binding(true);
    eval_first_form_after_marker(&mut ev, &simple_source, "(defun back-to-indentation ()");
    ev
}

fn gnu_indent_el_eval() -> Context {
    let project_root = crate::test_utils::workspace_root();
    let indent_path = project_root.join("lisp/indent.el");
    let indent_source = fs::read_to_string(&indent_path).expect("read GNU indent.el");
    let simple_path = project_root.join("lisp/simple.el");
    let simple_source = fs::read_to_string(&simple_path).expect("read GNU simple.el");
    let subr_path = project_root.join("lisp/subr.el");
    let subr_source = fs::read_to_string(&subr_path).expect("read GNU subr.el");
    let syntax_path = project_root.join("lisp/emacs-lisp/syntax.el");
    let syntax_source = fs::read_to_string(&syntax_path).expect("read GNU syntax.el");

    let mut ev = crate::test_utils::new_context();
    install_bare_elisp_shims(&mut ev);
    ev.set_lexical_binding(true);
    ev.eval_str(
        r#"
        (setq fill-prefix nil)
        (setq abbrev-mode nil)
        (defvar tab-always-indent t)
        (defvar tab-first-completion nil)
        (fset 'use-region-p (lambda () nil))
        (fset 'make-progress-reporter (lambda (&rest _args) nil))
        (fset 'progress-reporter-update (lambda (&rest _args) nil))
        (fset 'progress-reporter-done (lambda (&rest _args) nil))
        "#,
    )
    .expect("eval progress reporter stubs");
    eval_first_form_after_marker(
        &mut ev,
        &syntax_source,
        "(defvar syntax-propertize-function nil",
    );
    eval_first_form_after_marker(&mut ev, &syntax_source, "(defun syntax-propertize (pos)");
    eval_first_form_after_marker(&mut ev, &indent_source, "(defvar indent-line-function ");
    eval_first_form_after_marker(
        &mut ev,
        &indent_source,
        "(defvar indent-line-ignored-functions ",
    );
    eval_first_form_after_marker(
        &mut ev,
        &indent_source,
        "(defun indent-according-to-mode (&optional inhibit-widen)",
    );
    eval_first_form_after_marker(
        &mut ev,
        &indent_source,
        "(defun indent--default-inside-comment ()",
    );
    eval_first_form_after_marker(
        &mut ev,
        &simple_source,
        "(defun delete-horizontal-space (&optional backward-only)",
    );
    eval_first_form_after_marker(
        &mut ev,
        &simple_source,
        "(defun delete-space--internal (chars backward-only)",
    );
    eval_first_form_after_marker(&mut ev, &subr_source, "(defun cadr (x)");
    eval_first_form_after_marker(&mut ev, &subr_source, "(defun last (list &optional n)");
    eval_first_form_after_marker(&mut ev, &indent_source, "(defun indent-line-to (column)");
    eval_first_form_after_marker(
        &mut ev,
        &indent_source,
        "(defun indent--funcall-widened (func)",
    );
    eval_first_form_after_marker(&mut ev, &indent_source, "(defun insert-tab (&optional arg)");
    eval_first_form_after_marker(
        &mut ev,
        &indent_source,
        "(defun indent-next-tab-stop (column &optional prev)",
    );
    eval_first_form_after_marker(&mut ev, &indent_source, "(defun tab-to-tab-stop ()");
    eval_first_form_after_marker(
        &mut ev,
        &indent_source,
        "(defun indent-region-line-by-line (start end)",
    );
    eval_first_form_after_marker(
        &mut ev,
        &indent_source,
        "(defvar indent-region-function #'indent-region-line-by-line",
    );
    eval_first_form_after_marker(
        &mut ev,
        &indent_source,
        "(defun indent-region (start end &optional column)",
    );
    eval_first_form_after_marker(&mut ev, &indent_source, "(defun indent-relative (&optional");
    eval_first_form_after_marker(
        &mut ev,
        &indent_source,
        "(defun indent-for-tab-command (&optional arg)",
    );
    ev
}

fn eval_all(ev: &mut Context, src: &str) -> Vec<String> {
    ev.eval_str_each(src)
        .iter()
        .map(super::super::format_eval_result)
        .collect()
}

fn eval_first_form_after_marker(eval: &mut Context, source: &str, marker: &str) {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing GNU simple.el marker: {marker}"));
    let (form, _) = crate::emacs_core::value_reader::read_one(
        &source[start..],
        0,
        crate::emacs_core::eval::VariableView::canonical(
            neovm_value::symbol::CanonicalAccess::TEST,
            &test_ob(),
        ),
    )
    .unwrap_or_else(|err| panic!("parse GNU simple.el from {marker} failed: {:?}", err))
    .unwrap_or_else(|| panic!("no GNU simple.el form found after marker: {marker}"));
    eval.eval_form(form)
        .unwrap_or_else(|err| panic!("evaluate GNU simple.el form {marker} failed: {:?}", err));
}

/// Install minimal `defun`/`defmacro`/`when`/`unless` shims so a bare
/// evaluator can evaluate forms extracted from GNU `.el` source files.
/// Also installs a minimal `with-temp-buffer` macro because many GNU
/// elisp helpers (`back-to-indentation`, `indent-region`, etc.) used
/// by these tests are wrapped in `(with-temp-buffer ...)` blocks.
fn install_bare_elisp_shims(ev: &mut Context) {
    let shims = r#"
;; `subr.el' creates these five with `defalias'; GNU has no C version of any
;; of them (lisp/subr.el:71 and :2277-2280), so a bare evaluator standing in
;; for a loaded one has to be given the same aliases subr.el gives it.
;; DIVERGENCES.md 148.
(defalias 'not #'null)
(defalias 'string= #'string-equal)
(defalias 'string< #'string-lessp)
(defalias 'string> #'string-greaterp)
(defalias 'move-marker #'set-marker)
(defalias 'defun (cons 'macro #'(lambda (name arglist &rest body)
  (list 'defalias (list 'quote name) (cons 'function (list (cons 'lambda (cons arglist body))))))))
(defalias 'defmacro (cons 'macro #'(lambda (name arglist &rest body)
  (list 'defalias (list 'quote name)
        (list 'cons ''macro (cons 'function (list (cons 'lambda (cons arglist body)))))))))
(defalias 'when (cons 'macro #'(lambda (cond &rest body)
  (list 'if cond (cons 'progn body)))))
(defalias 'unless (cons 'macro #'(lambda (cond &rest body)
  (cons 'if (cons cond (cons nil body))))))
(defalias 'with-temp-buffer (cons 'macro #'(lambda (&rest body)
  ;; Minimal shim — uses get-buffer-create with a fixed unique name.
  ;; Sufficient for the bare-shim indent tests, which don't nest
  ;; with-temp-buffer calls.
  (list 'let
        (list (list 'vm-temp-buf
                    (list 'get-buffer-create " *vm-shim-temp*" t)))
        (list 'unwind-protect
              (list 'save-current-buffer
                    (list 'set-buffer 'vm-temp-buf)
                    (list 'erase-buffer)
                    (cons 'progn body))
              (list 'kill-buffer 'vm-temp-buf))))))
"#;
    ev.eval_str(shims).expect("install bare elisp shims");
}

fn test_ob() -> neovm_value::symbol::Obarray {
    neovm_value::symbol::Obarray::new()
}

/// Build a buffer with 1000 'a', one TAB, then `rest` 'a', set the buffer's
/// long-line flag as redisplay would, and leave point at `point` (1-based).
fn long_line_with_tab(line_len: usize, point: i64) -> (Context, neovm_edit::buffer::BufferId) {
    let mut ev = crate::test_utils::runtime_startup_context();
    ev.eval_str("(setq long-line-threshold 50000)")
        .expect("set the long-line threshold");
    let buffer_id = ev.edit.buffers.current_buffer_id().expect("current buffer");
    {
        let buf = ev.edit.buffers.get_mut(buffer_id).expect("buffer");
        buf.insert("a".repeat(1000).as_str());
        buf.insert("\t");
        buf.insert("a".repeat(line_len).as_str());
    }
    assert!(
        ev.edit
            .buffers
            .get_mut(buffer_id)
            .expect("buffer")
            .refresh_long_line_optimizations(50_000),
        "the test line must set long_line_optimizations_p"
    );
    ev.eval_str(&format!("(goto-char {point})"))
        .expect("move point");
    (ev, buffer_id)
}

/// GNU `current_column` returns the character distance on a long-line buffer
/// past `long-line-threshold` (`src/indent.c:348-351`), ignoring the TAB's
/// width, and does NOT cache that approximation: with the same point and
/// MODIFF, binding `long-line-threshold` to nil makes GNU recompute the exact
/// column.
#[test]
fn current_column_approximates_a_long_line_without_caching() {
    crate::test_utils::init_test_tracing();
    let (mut ev, _buffer) = long_line_with_tab(200_000, 150_001);
    let approximate = ev
        .eval_str("(current-column)")
        .expect("approximate column")
        .as_int()
        .expect("fixnum");
    assert_eq!(
        approximate, 150_000,
        "GNU returns the character distance on a long line"
    );
    // The TAB at position 1001 expands to column 1008, so the exact column is
    // 150007.  An implementation that cached the approximation would return
    // 150000 here.
    let exact_after_nil_threshold = ev
        .eval_str("(let ((long-line-threshold nil)) (current-column))")
        .expect("exact column")
        .as_int()
        .expect("fixnum");
    assert_eq!(
        exact_after_nil_threshold, 150_007,
        "the approximation must not enter the last_known_column cache"
    );
}

/// The approximation's gates: it needs the buffer flag, a non-nil
/// `long-line-threshold`, and a distance strictly greater than it.
#[test]
fn current_column_long_line_approximation_gates() {
    crate::test_utils::init_test_tracing();
    // Distance 40000 <= threshold 50000: exact (TAB counted).
    let (mut ev, _buffer) = long_line_with_tab(200_000, 40_001);
    let below = ev
        .eval_str("(current-column)")
        .expect("column below threshold")
        .as_int()
        .expect("fixnum");
    assert_eq!(below, 40_007, "below the threshold GNU scans the line");
    drop(ev);

    // Distance 150000 > threshold, but the variable is nil: exact.
    let (mut ev, _buffer) = long_line_with_tab(200_000, 150_001);
    let nil_threshold = ev
        .eval_str("(let ((long-line-threshold nil)) (current-column))")
        .expect("column with nil threshold")
        .as_int()
        .expect("fixnum");
    assert_eq!(nil_threshold, 150_007, "nil disables the approximation");
    drop(ev);

    // Flag clear (line below the threshold): exact even past the distance.
    let mut ev = crate::test_utils::runtime_startup_context();
    ev.eval_str("(setq long-line-threshold 50000)")
        .expect("threshold");
    let buffer_id = ev.edit.buffers.current_buffer_id().expect("buffer");
    {
        let buf = ev.edit.buffers.get_mut(buffer_id).expect("buffer");
        buf.insert("a".repeat(1000).as_str());
        buf.insert("\t");
        buf.insert("a".repeat(20_000).as_str());
    }
    ev.eval_str("(goto-char 20001)").expect("point");
    let flag_clear = ev
        .eval_str("(current-column)")
        .expect("column with flag clear")
        .as_int()
        .expect("fixnum");
    assert_eq!(flag_clear, 20_007, "no approximation without the flag");
}

/// The approximation must be constant work: it must not decode the line.
#[test]
fn current_column_long_line_approximation_is_constant_work() {
    crate::test_utils::init_test_tracing();
    let mut work = Vec::new();
    for line_len in [200_000usize, 400_000] {
        let (mut ev, _buffer) = long_line_with_tab(line_len, line_len as i64 + 1);
        neovm_edit::test_support::authority::reset_column_scan_characters();
        let value = ev
            .eval_str("(current-column)")
            .expect("approximate column")
            .as_int()
            .expect("fixnum");
        assert_eq!(value, line_len as i64, "character distance");
        work.push(neovm_edit::test_support::authority::column_scan_characters());
    }
    assert_eq!(
        work[0], work[1],
        "current-column work must not grow with the line: {work:?}"
    );
    assert_eq!(
        work[0], 0,
        "the approximation must not decode the line: {work:?}"
    );
}

/// One long line: `head` 'a', one TAB, then `rest` 'a' and a newline.
/// `long-line-threshold` is 50000 and `large-hscroll-threshold` 10000, the GNU
/// defaults the fast paths compare against.
fn long_line_scan_buffer(
    rest: usize,
    truncate_lines: bool,
    set_long_line_flag: bool,
) -> (Context, neovm_edit::buffer::BufferId) {
    let mut ev = crate::test_utils::runtime_startup_context();
    ev.eval_str("(setq long-line-threshold 50000 large-hscroll-threshold 10000)")
        .expect("set the long-line variables");
    let buffer_id = ev.edit.buffers.current_buffer_id().expect("current buffer");
    {
        let buf = ev.edit.buffers.get_mut(buffer_id).expect("buffer");
        buf.insert("a".repeat(1000).as_str());
        buf.insert("\t");
        buf.insert("a".repeat(rest).as_str());
        buf.insert("\n");
        if truncate_lines {
            buf.set_buffer_local("truncate-lines", Value::T);
        }
    }
    if set_long_line_flag {
        assert!(
            ev.edit
                .buffers
                .get_mut(buffer_id)
                .expect("buffer")
                .refresh_long_line_optimizations(50_000),
            "the test line must set long_line_optimizations_p"
        );
    }
    ev.eval_str("(goto-char 1)").expect("beginning of line");
    (ev, buffer_id)
}

/// GNU `scan_for_column`'s long+truncated shortcut (`src/indent.c:629-668`)
/// replaces the width walk with `BOL + goal` arithmetic once the clamped
/// column exceeds `large-hscroll-threshold`.  `move-to-column` therefore
/// returns the goal column and ignores the TAB, at constant work.
#[test]
fn move_to_column_long_truncated_fast_path_is_flat() {
    crate::test_utils::init_test_tracing();
    let mut work = Vec::new();
    for line_len in [200_000usize, 400_000] {
        let (mut ev, _buffer) = long_line_scan_buffer(line_len, true, true);
        neovm_edit::test_support::authority::reset_column_scan_characters();
        let reached = ev
            .eval_str(&format!("(move-to-column {line_len})"))
            .expect("move to the line's column")
            .as_int()
            .expect("fixnum");
        assert_eq!(
            reached, line_len as i64,
            "GNU's approximation returns one column per character"
        );
        work.push(neovm_edit::test_support::authority::column_scan_characters());
    }
    assert_eq!(
        work[0], work[1],
        "move-to-column work must not grow with the line: {work:?}"
    );
    assert_eq!(
        work[0], 0,
        "the long+truncated shortcut must not decode the line: {work:?}"
    );
}

/// The shortcut's gates: it needs the flag, truncated lines, and a clamped
/// column above `large-hscroll-threshold`.  `move-to-column` RETURNS the goal
/// column on both paths, so the distinguishing observation is POINT:
/// the exact walk counts the TAB (149994 for goal 150000; 4994 for goal 5000)
/// and the fast path treats every character as one column (150001).
#[test]
fn move_to_column_long_truncated_fast_path_gates() {
    crate::test_utils::init_test_tracing();

    // Not truncated: GNU counts the TAB exactly.
    let (mut ev, _buffer) = long_line_scan_buffer(200_000, false, true);
    let wrapped_point = ev
        .eval_str("(progn (move-to-column 150000) (point))")
        .expect("wrapped move")
        .as_int()
        .expect("fixnum");
    assert_eq!(
        wrapped_point, 149_994,
        "untruncated lines take the exact walk"
    );
    drop(ev);

    // Truncated but the buffer flag is clear.
    let (mut ev, _buffer) = long_line_scan_buffer(200_000, true, false);
    let flag_clear_point = ev
        .eval_str("(progn (move-to-column 150000) (point))")
        .expect("move without the flag")
        .as_int()
        .expect("fixnum");
    assert_eq!(
        flag_clear_point, 149_994,
        "no shortcut without the long-line flag"
    );
    drop(ev);

    // Truncated with the flag, goal at or below large-hscroll-threshold.
    let (mut ev, _buffer) = long_line_scan_buffer(200_000, true, true);
    let below_threshold_point = ev
        .eval_str("(progn (move-to-column 5000) (point))")
        .expect("move below the hscroll threshold")
        .as_int()
        .expect("fixnum");
    assert_eq!(
        below_threshold_point, 4_994,
        "below large-hscroll-threshold GNU walks exactly"
    );
}

/// `current-column` reaches `scan_for_column` only through
/// `current_column_1` (intervals/overlays/multibyte, `src/indent.c:365-370`),
/// where GNU's long+truncated shortcut then applies when
/// `long-line-threshold` is nil and the flag is set.  The interval tree is
/// what `buffer_intervals` reports, so removing the last property still takes
/// that branch; a buffer that never had a tree takes the simple backward
/// scan, which counts the TAB.
#[test]
fn current_column_1_long_truncated_fast_path_like_gnu() {
    crate::test_utils::init_test_tracing();
    // GNU dispatches to `current_column_1` on `buffer_intervals
    // (current_buffer) != NULL` (src/indent.c:365-370), and the interval
    // tree outlives `remove-text-properties` (src/textprop.c:1607 validates
    // with `soft`; only whole-text deletion NULLs the tree,
    // src/intervals.c:1324-1346).  So the removed-property buffer still
    // reaches the long+truncated shortcut.
    let (mut ev, buffer) = long_line_scan_buffer(200_000, true, true);
    ev.eval_str("(put-text-property 1 2 'p640 t)")
        .expect("create the interval tree");
    ev.eval_str("(remove-text-properties 1 2 '(p640 nil))")
        .expect("remove the property but keep the tree");
    assert!(
        ev.edit
            .buffers
            .get(buffer)
            .expect("buffer")
            .text_props_tree_present(),
        "GNU's interval tree survives removing the last property"
    );
    ev.eval_str("(goto-char 30001)").expect("move point");
    neovm_edit::test_support::authority::reset_column_scan_characters();
    let with_removed_property = ev
        .eval_str("(let ((long-line-threshold nil)) (current-column))")
        .expect("current-column through current_column_1")
        .as_int()
        .expect("fixnum");
    let work = neovm_edit::test_support::authority::column_scan_characters();
    assert_eq!(
        with_removed_property, 30_000,
        "current_column_1 takes the one-column-per-character shortcut"
    );
    assert_eq!(work, 0, "the shortcut must not decode the line");
    drop(ev);

    // Control: a buffer that never had an interval tree -> current_column's
    // simple backward scan, which counts the TAB.
    let (mut ev, control) = long_line_scan_buffer(200_000, true, true);
    assert!(
        !ev.edit
            .buffers
            .get(control)
            .expect("buffer")
            .text_props_tree_present(),
        "the control buffer must never have had an interval tree"
    );
    ev.eval_str("(goto-char 30001)").expect("move point");
    let no_property = ev
        .eval_str("(let ((long-line-threshold nil)) (current-column))")
        .expect("exact current-column")
        .as_int()
        .expect("fixnum");
    assert_eq!(
        no_property, 30_007,
        "without intervals GNU's simple scan counts the TAB"
    );
}

#[test]
fn current_column_invalidates_on_buffer_switch_restriction_and_redisplay() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();

    let batch_result = ev
        .eval_str(
            r#"(format "%S"
                 (let ((b1 (generate-new-buffer "*cc-u1*"))
                       (b2 (generate-new-buffer "*cc-u2*")))
                   (unwind-protect
                       (with-current-buffer b1
                         (insert "\tX\n")
                         (goto-char 2)
                         (let* ((c0 (current-column))
                                (_ (setq-local tab-width 4))
                                (c1-same (current-column))
                                (_ (set-buffer (current-buffer)))
                                (c2-same-set (current-column))
                                (_ (with-current-buffer b2 nil))
                                (c3-switch (current-column))
                                (_ (narrow-to-region 2 3))
                                (c4-narrow (current-column))
                                (_ (widen))
                                (c5-widen (current-column))
                                (_ (setq-local tab-width 6))
                                (_ (widen))
                                (c6-noop-widen (current-column))
                                (_ (setq-local tab-width 8))
                                (_ (save-restriction nil))
                                (c7-noop-save-restr (current-column))
                                (_ (setq-local tab-width 4))
                                (_ (let ((noninteractive t)) (redisplay t)))
                                (c8-batch-redisp (current-column)))
                           (list c0 c1-same c2-same-set c3-switch c4-narrow
                                 c5-widen c6-noop-widen c7-noop-save-restr
                                 c8-batch-redisp)))
                     (kill-buffer b1)
                     (kill-buffer b2))))"#,
        )
        .expect("eval batch current-column matrix");
    assert_eq!(
        batch_result.as_utf8_str(),
        Some("(8 8 8 4 0 4 6 8 8)"),
        "batch current-column matrix diverged"
    );

    // With an active display callback on a non-initial frame (GUI/TUI),
    // `(redisplay t)` runs layout across windows/minibuffer and must invalidate
    // `last_known_column` just as GNU `redisplay_internal` does via
    // `set_buffer_internal`.
    if let Some(frame_id) = ev.frame_manager().selected_frame().map(|f| f.id)
        && let Some(frame) = ev.frame_manager_mut().get_mut(frame_id)
    {
        frame.initial = false;
    }
    ev.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|_| {}));
    let gui_result = ev
        .eval_str(
            r#"(format "%S"
                 (with-temp-buffer
                   (insert "\tX\n")
                   (goto-char 2)
                   (let* ((c0 (current-column))
                          (_ (setq-local tab-width 4))
                          (_ (redisplay t))
                          (c1 (current-column)))
                     (list c0 c1))))"#,
        )
        .expect("eval active-redisplay current-column");
    assert_eq!(
        gui_result.as_utf8_str(),
        Some("(8 4)"),
        "active redisplay must invalidate current-column after tab-width change"
    );
}

#[test]
fn current_column_reflects_other_thread_narrow_and_widen() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();

    // Thread A measures `(current-column)` on `buf`, then Thread B narrows and
    // widens the exact same buffer on another OS thread (`modiff` and `point`
    // unchanged; only `BEGV`/`ZV` move). Because `LastKnownColumn` keys on
    // `(begv, zv)`, Thread A's TLS cache self-invalidates and matches a fresh
    // scan from `BEGV` rather than serving a stale pre-narrow column.
    let result = ev
        .eval_str(
            r#"(format "%S"
                 (let ((buf (generate-new-buffer "*cc-mt*")))
                   (unwind-protect
                       (with-current-buffer buf
                         (insert "\tX\n")
                         (goto-char 2)
                         (let* ((c0 (current-column))
                                (_ (thread-join
                                    (make-thread
                                     (lambda ()
                                       (with-current-buffer buf
                                         (narrow-to-region 2 3))))))
                                (c1-after-b-narrow (current-column))
                                (_ (thread-join
                                    (make-thread
                                     (lambda ()
                                       (with-current-buffer buf
                                         (widen))))))
                                (c2-after-b-widen (current-column)))
                           (list c0 c1-after-b-narrow c2-after-b-widen)))
                     (kill-buffer buf))))"#,
        )
        .expect("eval two-thread current-column narrow/widen");
    assert_eq!(
        result.as_utf8_str(),
        Some("(8 0 8)"),
        "thread A's current-column must reflect thread B's narrow/widen of the shared buffer"
    );
}

/// GNU `current_column` (src/indent.c:352-357) reaches its simple backward
/// scan only when the buffer has no intervals, no overlays and no multibyte
/// characters; otherwise `current_column_1` scans forward. On ASCII text the
/// two must agree. An empty overlay changes no width, so it routes the same
/// line through the general scan. The line mixes TAB, control characters,
/// CR and DEL, the gap sits inside it, and every position is compared for
/// several `tab-width` and `ctl-arrow` settings.
#[test]
fn current_column_simple_scan_matches_general_scan_on_ascii() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::runtime_startup_context();
    let mismatches = ev
        .eval_str(
            r#"(with-temp-buffer
                 (let ((pieces ["a" "b" " " "\t" "\C-a" "\C-?" "\r" "{"])
                       (seed 17) line mismatches)
                   (dotimes (_ 600)
                     (setq seed (% (+ (* seed 1103515245) 12345) 2147483648))
                     (push (aref pieces (% (/ seed 65536) (length pieces))) line))
                   (insert "prefix line\n" (apply #'concat line) "\nsuffix")
                   ;; Park the gap in the middle of the long line.
                   (goto-char 300) (insert "x") (delete-char -1)
                   (dolist (tab '(1 4 8))
                     (dolist (ctl '(t nil))
                       (setq-local tab-width tab ctl-arrow ctl)
                       (let ((simple nil) (general nil) (bol 13)
                             (eol (save-excursion (goto-char 13) (line-end-position))))
                         (goto-char bol)
                         (while (<= (point) eol)
                           (push (current-column) simple) (forward-char 1))
                         (let ((ov (make-overlay 1 2)))
                           ;; Overlays do not bump MODIFF; force a fresh scan.
                           (goto-char (point-max)) (insert "z") (delete-char -1)
                           (goto-char bol)
                           (while (<= (point) eol)
                             (push (current-column) general) (forward-char 1))
                           (delete-overlay ov))
                         (unless (equal simple general)
                           (push (list tab ctl (length simple)) mismatches)))))
                   (format "%S" mismatches)))"#,
        )
        .expect("compare simple and general column scans");
    assert_eq!(
        mismatches.as_utf8_str(),
        Some("nil"),
        "simple and general scans disagree as (tab-width ctl-arrow positions)"
    );
}
