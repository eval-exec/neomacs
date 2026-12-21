//! Advanced oracle parity tests for `current-column` and `move-to-column`.
//!
//! Covers: current-column at various positions, with tab characters,
//! move-to-column basic movement, FORCE parameter, past end of line,
//! and column-based text alignment.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

use crate::common::{assert_ok_eq, assert_oracle_parity, eval_oracle_and_neovm};

// ---------------------------------------------------------------------------
// current-column at various positions in a multi-line buffer
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_current_column_various_positions() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Walk through a buffer and record current-column at every character
    // position on a given line. Verify column increments correctly.
    let form = r#"(with-temp-buffer
                    (insert "abcdefghij\nKLMNOP\nxyz\n")
                    (let ((results nil))
                      ;; Record column at each char of line 1
                      (goto-char (point-min))
                      (let ((line1-cols nil))
                        (dotimes (_ 10)
                          (setq line1-cols (cons (current-column) line1-cols))
                          (forward-char 1))
                        (setq results (cons (nreverse line1-cols) results)))
                      ;; At the newline itself
                      (setq results (cons (current-column) results))
                      ;; Line 2: start
                      (forward-char 1)
                      (let ((line2-start-col (current-column)))
                        (end-of-line)
                        (let ((line2-end-col (current-column)))
                          (setq results (cons (list line2-start-col line2-end-col) results))))
                      ;; Line 3
                      (forward-line 1)
                      (setq results (cons (current-column) results))
                      (end-of-line)
                      (setq results (cons (current-column) results))
                      (nreverse results)))"#;
    let expect = expect_test::expect![[r#""OK ((0 1 2 3 4 5 6 7 8 9) 10 (0 6) 0 3)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// current-column with tab characters and custom tab-width
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_current_column_tabs_custom_width() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Tabs expand to the next tab stop. With default tab-width=8,
    // a tab at column 0 goes to column 8, at column 1 goes to column 8, etc.
    // Also test with tab-width=4.
    let form = r#"(let ((results nil))
                    ;; Default tab-width (8)
                    (with-temp-buffer
                      (insert "a\tb\tc\n")
                      (insert "\t\tX\n")
                      (insert "1234567\tY\n")
                      (goto-char (point-min))
                      ;; 'a' at col 0
                      (setq results (cons (current-column) results))
                      ;; after tab: col 8
                      (forward-char 2)
                      (setq results (cons (current-column) results))
                      ;; 'b' at col 8, after tab: col 16
                      (forward-char 2)
                      (setq results (cons (current-column) results))
                      ;; Line 2: two tabs then X
                      (forward-line 1)
                      (beginning-of-line)
                      (forward-char 2)
                      (setq results (cons (current-column) results))
                      ;; Line 3: "1234567" (7 chars) then tab -> col 8 then Y
                      (forward-line 1)
                      (beginning-of-line)
                      (forward-char 7)
                      (setq results (cons (current-column) results))
                      (forward-char 1)
                      (setq results (cons (current-column) results)))
                    ;; tab-width = 4
                    (with-temp-buffer
                      (setq tab-width 4)
                      (insert "a\tb\n")
                      (insert "\tX\n")
                      (insert "123\tY\n")
                      (goto-char (point-min))
                      ;; 'a' at col 0, after tab col 4
                      (forward-char 2)
                      (setq results (cons (current-column) results))
                      ;; Line 2: tab then X -> col 4
                      (forward-line 1)
                      (beginning-of-line)
                      (forward-char 1)
                      (setq results (cons (current-column) results))
                      ;; Line 3: "123" (3 chars) then tab -> col 4
                      (forward-line 1)
                      (beginning-of-line)
                      (forward-char 3)
                      (setq results (cons (current-column) results))
                      (forward-char 1)
                      (setq results (cons (current-column) results)))
                    (nreverse results))"#;
    let expect = expect_test::expect![[r#""OK (0 8 16 16 7 8 4 4 3 4)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// move-to-column basic movement
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_move_to_column_basic() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // move-to-column returns the column actually reached. Without FORCE,
    // it stops at the closest column without modifying the buffer.
    let form = r#"(with-temp-buffer
                    (insert "0123456789abcdef\n")
                    (insert "short\n")
                    (insert "\t\tindented\n")
                    (let ((results nil))
                      ;; Move to column 5 on line 1
                      (goto-char (point-min))
                      (let ((r (move-to-column 5)))
                        (setq results (cons (list r (current-column) (point)) results)))
                      ;; Move to column 12 on line 1
                      (goto-char (point-min))
                      (let ((r (move-to-column 12)))
                        (setq results (cons (list r (current-column) (point)) results)))
                      ;; Move to column 0 (beginning)
                      (goto-char (point-min))
                      (let ((r (move-to-column 0)))
                        (setq results (cons (list r (current-column) (point)) results)))
                      ;; Move past end of "short" line (without FORCE)
                      (goto-char (point-min))
                      (forward-line 1)
                      (let ((r (move-to-column 20)))
                        (setq results (cons (list r (current-column) (point)) results)))
                      ;; Move to column on tabbed line
                      (goto-char (point-min))
                      (forward-line 2)
                      (let ((r (move-to-column 16)))
                        (setq results (cons (list r (current-column) (point)) results)))
                      (nreverse results)))"#;
    let expect = expect_test::expect![[r#""OK ((5 5 6) (12 12 13) (0 0 1) (5 5 23) (16 16 26))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// move-to-column with FORCE parameter
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_move_to_column_force_detailed() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // With FORCE non-nil:
    // - If column is past EOL, spaces are inserted to reach it
    // - If column falls inside a tab, the tab is split into spaces
    // Verify buffer modification in both cases.
    let form = r#"(let ((results nil))
                    ;; Case 1: FORCE past end of line inserts spaces
                    (with-temp-buffer
                      (insert "abc\ndef\n")
                      (goto-char (point-min))
                      (let ((r (move-to-column 8 t)))
                        (setq results
                              (cons (list 'past-eol r (current-column) (point)
                                          (buffer-string))
                                    results))))
                    ;; Case 2: FORCE into a tab splits it
                    (with-temp-buffer
                      (insert "\thello\n")
                      (goto-char (point-min))
                      (let ((r (move-to-column 3 t)))
                        (setq results
                              (cons (list 'split-tab r (current-column) (point)
                                          (buffer-string))
                                    results))))
                    ;; Case 3: FORCE at exact tab boundary does not split
                    (with-temp-buffer
                      (insert "\thello\n")
                      (goto-char (point-min))
                      (let ((r (move-to-column 8 t)))
                        (setq results
                              (cons (list 'exact-tab r (current-column) (point)
                                          (buffer-string))
                                    results))))
                    ;; Case 4: FORCE on empty line
                    (with-temp-buffer
                      (insert "\n")
                      (goto-char (point-min))
                      (let ((r (move-to-column 5 t)))
                        (setq results
                              (cons (list 'empty-line r (current-column) (point)
                                          (buffer-string))
                                    results))))
                    (nreverse results))"#;
    let expect = expect_test::expect![[
        r#""OK ((past-eol 8 8 5 \"abc\t\\ndef\\n\") (split-tab 3 3 4 \"   \thello\\n\") (exact-tab 8 8 2 \"\thello\\n\") (empty-line 5 5 6 \"     \\n\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// move-to-column past end of line (without FORCE)
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_move_to_column_past_eol_no_force() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Without FORCE, move-to-column stops at end of line and returns the
    // column it reached (not the target column). Buffer is NOT modified.
    let form = r#"(with-temp-buffer
                    (insert "ab\ncd\n\nefghijkl\n")
                    (let ((results nil))
                      ;; Line 1: "ab" (2 chars) - move to col 10
                      (goto-char (point-min))
                      (let ((r (move-to-column 10)))
                        (setq results
                              (cons (list r (current-column) (point)
                                          (buffer-string))
                                    results)))
                      ;; Line 2: "cd" - move to col 1 (should succeed)
                      (goto-char (point-min))
                      (forward-line 1)
                      (let ((r (move-to-column 1)))
                        (setq results
                              (cons (list r (current-column) (point))
                                    results)))
                      ;; Line 3: empty - move to col 5
                      (goto-char (point-min))
                      (forward-line 2)
                      (let ((r (move-to-column 5)))
                        (setq results
                              (cons (list r (current-column) (point))
                                    results)))
                      ;; Line 4: "efghijkl" (8 chars) - move to col 4
                      (goto-char (point-min))
                      (forward-line 3)
                      (let ((r (move-to-column 4)))
                        (setq results
                              (cons (list r (current-column) (point))
                                    results)))
                      (nreverse results)))"#;
    let expect = expect_test::expect![[
        r#""OK ((2 2 3 \"ab\\ncd\\n\\nefghijkl\\n\") (1 1 5) (0 0 7) (4 4 12))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// Complex: column-based text alignment with cleanup
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_column_alignment_complex() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Implement a function that takes rows of data and formats them into
    // aligned columns by computing the max width of each column, then
    // padding each field to align. Uses move-to-column with FORCE.
    let form = r#"(progn
      (fset 'neovm--test-format-table
        (lambda (rows)
          ;; rows is a list of lists of strings
          ;; 1. Compute max width per column
          (let ((ncols (length (car rows)))
                (widths nil))
            (dotimes (c ncols)
              (let ((max-w 0))
                (dolist (row rows)
                  (let ((cell (nth c row)))
                    (when (> (length cell) max-w)
                      (setq max-w (length cell)))))
                (setq widths (append widths (list (+ max-w 2))))))
            ;; 2. Compute column start positions
            (let ((positions (list 0))
                  (acc 0))
              (dolist (w widths)
                (setq acc (+ acc w))
                (setq positions (append positions (list acc))))
              ;; 3. Format each row
              (with-temp-buffer
                (dolist (row rows)
                  (let ((col-idx 0))
                    (dolist (cell row)
                      (move-to-column (nth col-idx positions) t)
                      (insert cell)
                      (setq col-idx (1+ col-idx))))
                  (insert "\n"))
                ;; 4. Verify alignment by reading back column positions
                (goto-char (point-min))
                (let ((verify nil))
                  (dotimes (_ (length rows))
                    (let ((row-check nil))
                      (dotimes (c ncols)
                        (move-to-column (nth c positions))
                        (setq row-check (cons (current-column) row-check)))
                      (setq verify (cons (nreverse row-check) verify)))
                    (forward-line 1))
                  (list (buffer-string) positions (nreverse verify))))))))
      (unwind-protect
          (let ((data '(("Name" "Age" "City" "Role")
                        ("Alice" "30" "NYC" "Engineer")
                        ("Bob" "25" "SF" "Designer")
                        ("Charlemagne" "45" "LA" "Director")
                        ("Di" "22" "Chicago" "Intern"))))
            (funcall 'neovm--test-format-table data))
        (fmakunbound 'neovm--test-format-table)))"#;
    let expect = expect_test::expect![[
        r#""OK (\"Name\t     Age  City\t   Role\\nAlice\t     30\t  NYC\t   Engineer\\nBob\t     25\t  SF\t   Designer\\nCharlemagne  45\t  LA\t   Director\\nDi\t     22\t  Chicago  Intern\\n\" (0 13 18 27 37) ((0 13 18 27) (0 13 18 27) (0 13 18 27) (0 13 18 27) (0 13 18 27)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// current-column and move-to-column interaction with control characters
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_current_column_control_chars() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Control characters like ^A (char 1) display as "^A" (2 columns)
    // in Emacs. Verify current-column accounts for this display width.
    // Also test backspace (char 8) behavior.
    let form = r#"(with-temp-buffer
                    ;; Insert some control chars: char 1 = ^A, char 2 = ^B
                    (insert (string 1 2 ?a ?b ?c ?\n))
                    (goto-char (point-min))
                    (let ((results nil))
                      ;; At ^A: col 0
                      (setq results (cons (current-column) results))
                      ;; After ^A: col 2 (^A displays as 2 columns)
                      (forward-char 1)
                      (setq results (cons (current-column) results))
                      ;; After ^B: col 4
                      (forward-char 1)
                      (setq results (cons (current-column) results))
                      ;; After 'a': col 5
                      (forward-char 1)
                      (setq results (cons (current-column) results))
                      ;; After 'b': col 6
                      (forward-char 1)
                      (setq results (cons (current-column) results))
                      ;; move-to-column 3 should land inside ^B display
                      (goto-char (point-min))
                      (move-to-column 3)
                      (setq results (cons (list 'mtc-3 (current-column) (point)) results))
                      (nreverse results)))"#;
    let expect = expect_test::expect![[r#""OK (0 2 4 5 6 (mtc-3 4 3))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// current-column's simple scan on plain buffers (GNU src/indent.c:352-357):
// no intervals, no overlays, Z == Z_BYTE.  Lines longer than one 64-byte scan
// block, with TAB, control characters, CR and DEL inside blocks, under
// tab-width/ctl-arrow variants, a restriction that starts mid-line, and a
// unibyte buffer holding raw bytes >= 0x80.
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_current_column_plain_buffer_long_lines() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((line (concat (make-string 70 ?a) "\t" (make-string 61 ?b)
                               (string 1) "x" (string 127) "\r" "\t\t"
                               (make-string 130 ?c) "\tend"))
                    (probes '(1 50 70 71 72 100 133 134 135 136 137 138 139 140 141 200 270 274 275)))
                (list
                 (with-temp-buffer
                   (insert "first line\n" line "\nlast")
                   (let ((bol 12) out)
                     (dolist (tab '(1 3 8))
                       (dolist (ctl '(t nil))
                         (setq-local tab-width tab ctl-arrow ctl)
                         (push (list tab ctl
                                     (mapcar (lambda (off)
                                               (goto-char (+ bol off))
                                               (current-column))
                                             probes))
                               out)))
                     (nreverse out)))
                 (with-temp-buffer
                   (insert "first line\n" line "\nlast")
                   (narrow-to-region 50 260)
                   (mapcar (lambda (pos) (goto-char pos) (current-column))
                           '(50 60 120 150 200 259)))
                 (with-temp-buffer
                   (set-buffer-multibyte nil)
                   (insert (make-string 80 ?a) (unibyte-string 200 255 128) "\t"
                           (make-string 10 ?z))
                   (list (= (buffer-size) (string-bytes (buffer-string)))
                         (mapcar (lambda (pos) (goto-char pos) (current-column))
                                 '(81 82 83 84 85 90 95))))))"#;
    let expect = expect_test::expect![[
        r#""OK (((1 t (1 50 70 71 72 100 134 135 137 139 140 141 142 143 144 203 273 1 2)) (1 nil (1 50 70 71 72 100 136 137 141 145 146 147 148 149 150 209 279 1 2)) (3 t (1 50 70 72 73 101 135 136 138 140 141 144 145 146 147 206 277 1 2)) (3 nil (1 50 70 72 73 101 137 138 142 146 147 150 151 152 153 212 283 1 2)) (8 t (1 50 70 72 73 101 135 136 138 140 144 152 153 154 155 214 289 1 2)) (8 nil (1 50 70 72 73 101 137 138 142 146 152 160 161 162 163 222 297 1 2))) (0 10 77 120 170 229) (t (80 84 88 92 96 101 106)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn current_column_cache_invalidation_after_tab_width_and_restrictions() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // GNU Emacs 31.1 (`src/indent.c:323-342`, `src/buffer.c:2333-2351`,
    // `src/editfns.c:2941,3001,3126`): `last_known_column` stays valid across
    // bare `tab-width` changes, same-buffer `set-buffer`, batch `redisplay`,
    // and dynamic `let` unwind, but is invalidated by switching to another
    // buffer, narrowing, widening (including no-op widen), and
    // `save-restriction` unwind (including no-op save-restriction).
    let form = r#"(let ((b1 (generate-new-buffer "*cc-b1*"))
                        (b2 (generate-new-buffer "*cc-b2*")))
                    (unwind-protect
                        (with-current-buffer b1
                          (insert "\tX\n")
                          (goto-char 2)
                          (let* ((c0 (current-column))
                                 (_ (setq-local tab-width 4))
                                 (c1-same-buf (current-column))
                                 (_ (set-buffer (current-buffer)))
                                 (c2-same-set-buf (current-column))
                                 (_ (with-current-buffer b2 nil))
                                 (c3-after-switch (current-column))
                                 (_ (narrow-to-region 2 3))
                                 (c4-narrowed (current-column))
                                 (_ (widen))
                                 (c5-widened (current-column))
                                 (_ (setq-local tab-width 6))
                                 (_ (widen))
                                 (c6-noop-widen (current-column))
                                 (_ (setq-local tab-width 8))
                                 (_ (save-restriction nil))
                                 (c7-noop-save-restr (current-column))
                                 (_ (setq-local tab-width 4))
                                 (_ (redisplay t))
                                 (c8-batch-redisp (current-column))
                                 (_ (with-current-buffer b2 nil))
                                 (c9-let-inside (let ((tab-width 2)) (current-column)))
                                 (c10-let-after (current-column)))
                            (list c0 c1-same-buf c2-same-set-buf c3-after-switch
                                  c4-narrowed c5-widened c6-noop-widen c7-noop-save-restr
                                  c8-batch-redisp c9-let-inside c10-let-after)))
                      (kill-buffer b1)
                      (kill-buffer b2)))"#;
    let expect = expect_test::expect![[r#""OK (8 8 8 4 0 4 6 8 8 2 2)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn current_column_cache_invalidation_across_threads() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((buf (generate-new-buffer "*cc-mt*")))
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
                      (kill-buffer buf)))"#;
    let expect = expect_test::expect![[r#""OK (8 0 8)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn redisplay_skip_initial_frame_controls_batch_hooks_and_pre_redisplay() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // GNU Emacs 31.1 (`src/xdisp.c:17375-17378`, `39295-39301`): on the
    // initial batch frame, `redisplay-skip-initial-frame` defaults to t and
    // skips `redisplay_internal` before window-change hooks and
    // `pre-redisplay-function`; binding `redisplay-skip-initial-frame` to nil
    // lets both hook families run.
    let form = r#"(let ((res nil)
                        (orig-wscf window-state-change-functions)
                        (orig-wsch window-state-change-hook)
                        (orig-pre pre-redisplay-function))
                    (unwind-protect
                        (progn
                          (let ((hook-log nil))
                            (setq window-state-change-functions
                                  (list (lambda (_f) (push 'state hook-log))))
                            (setq window-state-change-hook
                                  (list (lambda () (push 'state-hook hook-log))))
                            (set-frame-window-state-change nil t)
                            (redisplay)
                            (push (list :default-skip
                                        redisplay-skip-initial-frame
                                        (nreverse hook-log))
                                  res))
                          (let ((hook-log nil))
                            (setq window-state-change-functions
                                  (list (lambda (_f) (push 'state hook-log))))
                            (setq window-state-change-hook
                                  (list (lambda () (push 'state-hook hook-log))))
                            (set-frame-window-state-change nil t)
                            (let ((redisplay-skip-initial-frame nil))
                              (redisplay))
                            (push (list :skip-nil (nreverse hook-log)) res))
                          (let ((pre-log nil))
                            (setq pre-redisplay-function
                                  (lambda (w) (push (windowp w) pre-log)))
                            (redisplay)
                            (let ((after-default pre-log))
                              (let ((redisplay-skip-initial-frame nil))
                                (redisplay))
                              (push (list :pre-default after-default
                                          :pre-skip-nil (not (null pre-log)))
                                    res)))
                          (nreverse res))
                      (setq window-state-change-functions orig-wscf
                            window-state-change-hook orig-wsch
                            pre-redisplay-function orig-pre)))"#;
    let expect = expect_test::expect![[
        r#""OK ((:default-skip t nil) (:skip-nil (state state-hook)) (:pre-default nil :pre-skip-nil t))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn call_debugger_during_redisplay_binds_may_continue_nil_and_aborts_on_nested_redisplay() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // GNU Emacs 31.1 (`src/eval.c:303-332`, `src/xdisp.c:3127-3138, 17399`):
    // entering `call_debugger` while redisplaying binds `debugger-may-continue`
    // to nil, resets `redisplaying_p`, and aborts to `top-level` if a nested
    // redisplay advances `redisplay_counter` before the debugger returns.
    let form = r#"(progn
  (defvar b2-obs nil)
  (defvar b2-entered nil)
  (defun b2-trigger () (setq debug-on-next-call t) (identity 1))
  (list
    ;; Case 1: call_debugger from pre-redisplay-function, NO nested redisplay
    (let ((redisplay-skip-initial-frame nil)
          (b2-obs nil)
          (b2-entered nil)
          (debugger (lambda (&rest _args)
                      (push (list :dbg :may-continue debugger-may-continue
                                  :inhibit-redisplay inhibit-redisplay)
                            b2-obs)
                      'dbg-ret)))
      (let ((pre-redisplay-function
             (lambda (_w)
               (push :outer-pre b2-obs)
               (unless b2-entered
                 (setq b2-entered t)
                 (b2-trigger)
                 (push :after-debug b2-obs)))))
        (let ((outer (catch 'top-level (redisplay t) :finished)))
          (list :case1 :outer outer :obs (nreverse b2-obs)))))
    ;; Case 2: call_debugger from pre-redisplay-function, WITH nested (redisplay t)
    (let ((redisplay-skip-initial-frame nil)
          (b2-obs nil)
          (b2-entered nil)
          (debugger (lambda (&rest _args)
                      (push (list :dbg :may-continue debugger-may-continue
                                  :inhibit-redisplay inhibit-redisplay)
                            b2-obs)
                      (let ((pre-redisplay-function (lambda (_w) (push :nested-pre b2-obs))))
                        (redisplay t))
                      'dbg-ret)))
      (let ((pre-redisplay-function
             (lambda (_w)
               (push :outer-pre b2-obs)
               (unless b2-entered
                 (setq b2-entered t)
                 (b2-trigger)
                 (push :after-debug b2-obs)))))
        (let ((outer (catch 'top-level (redisplay t) :finished)))
          (list :case2 :outer outer :obs (nreverse b2-obs)))))
    ;; Case 3: call_debugger OUTSIDE redisplay (control: debugger-may-continue is t)
    (let ((b2-obs nil)
          (debugger (lambda (&rest _args)
                      (push (list :dbg :may-continue debugger-may-continue) b2-obs)
                      'dbg-ret)))
      (b2-trigger)
      (list :case3 :obs (nreverse b2-obs)))))"#;
    let expect = expect_test::expect![[
        r#""OK ((:case1 :outer :finished :obs (:outer-pre (:dbg :may-continue nil :inhibit-redisplay nil) (:dbg :may-continue t :inhibit-redisplay nil) :after-debug)) (:case2 :outer nil :obs (:outer-pre (:dbg :may-continue nil :inhibit-redisplay nil) :nested-pre)) (:case3 :obs ((:dbg :may-continue t) (:dbg :may-continue t))))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn window_state_change_safe_calln_continues_while_pre_redisplay_dsafe_aborts_on_nested_redisplay() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // GNU Emacs 31.1:
    // - `window-state-change-functions` runs via `safe_calln` (`src/window.c:4018`,
    //   `src/eval.c:3229-3242`), which binds `inhibit-redisplay` and catches signals
    //   with `Qt` but does NOT abort on a nested `redisplay_counter` change.
    // - `pre-redisplay-function` runs via `dsafe_calln` (`src/xdisp.c:14258`,
    //   `src/xdisp.c:3113-3142`), which DOES call `Ftop_level ()` when a nested
    //   redisplay advances `redisplay_counter`.
    let form = r#"(let ((redisplay-skip-initial-frame nil))
  (let* ((wsc-log nil)
         (wsc-done nil)
         (wsc-res
          (let ((window-state-change-functions
                 (list (lambda (_frame)
                         (unless wsc-done
                           (setq wsc-done t)
                           (push (list 'wsc-enter (bound-and-true-p inhibit-redisplay)) wsc-log)
                           (let ((inhibit-redisplay nil)
                                 (unread-command-events (list (aref (kbd "C-M-c") 0)))
                                 (pre-command-hook
                                  (list (lambda ()
                                          (push 'nested-redisplay wsc-log)
                                          (redisplay t)))))
                             (recursive-edit))
                           (push 'wsc-after wsc-log))))))
            (catch 'top-level
              (redisplay t)
              'continued)))
         (pre-log nil)
         (pre-done nil)
         (pre-res
          (let ((pre-redisplay-function
                 (lambda (_windows)
                   (unless pre-done
                     (setq pre-done t)
                     (push (list 'pre-enter (bound-and-true-p inhibit-redisplay)) pre-log)
                     (let ((inhibit-redisplay nil)
                           (unread-command-events (list (aref (kbd "C-M-c") 0)))
                           (pre-command-hook
                            (list (lambda ()
                                    (push 'nested-redisplay pre-log)
                                    (redisplay t)))))
                       (recursive-edit))
                     (push 'pre-after pre-log)))))
            (catch 'top-level
              (redisplay t)
              'continued))))
    (list :wsc-res wsc-res :wsc-log (nreverse wsc-log)
          :pre-res pre-res :pre-log (nreverse pre-log))))"#;
    let expect = expect_test::expect![[
        r#""OK (:wsc-res continued :wsc-log ((wsc-enter t) nested-redisplay wsc-after) :pre-res nil :pre-log ((pre-enter t) nested-redisplay pre-after))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn dsafe_f2_f3_f4_when_signal_abort_inhibit_eval_and_clear_message() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // GNU Emacs 31.1 (`src/xdisp.c:3113-3173, 6162, 13647, 14258`):
    // - F2: `(when FORM . SPEC)` runs via `dsafe_eval` (`dsafe__call`), so a
    //   nested redisplay followed by an error signal still aborts to `top-level`
    //   after `Qt` catches the signal to `nil`.
    // - F3: `inhibit-eval-during-redisplay` short-circuits `dsafe__call` before
    //   invoking `pre-redisplay-function` or any other `dsafe` callback.
    // - F4: `clear-message-function` runs via `dsafe_calln (false, ...)` under
    //   `inhibit-quit`, binding `inhibit-redisplay`, propagating throws,
    //   aborting to `top-level` on nested redisplay, and honoring
    //   `inhibit-eval-during-redisplay`.
    let form = r#"(progn
  (defvar f2-done nil)
  (setq f2-done nil)
  (list
   (let* ((redisplay-skip-initial-frame nil)
          (res (catch 'top-level
                 (with-temp-buffer
                   (insert "abc\n")
                   (put-text-property
                    1 2 'display
                    '(when (progn
                             (unless f2-done
                               (setq f2-done t)
                               (let ((inhibit-redisplay nil))
                                 (redisplay t)))
                             (error "boom"))
                       . "Q"))
                   (switch-to-buffer (current-buffer))
                   (window-text-pixel-size nil)
                   'no-abort))))
     (list :f2 res))
   (let ((redisplay-skip-initial-frame nil)
         (n 0))
     (let ((pre-redisplay-function (lambda (_w) (setq n (1+ n))))
           (inhibit-eval-during-redisplay t))
       (redisplay t))
     (let ((n-inhibited n))
       (let ((pre-redisplay-function (lambda (_w) (setq n (1+ n))))
             (inhibit-eval-during-redisplay nil))
         (redisplay t))
       (list :f3 n-inhibited n)))
   (let ((redisplay-skip-initial-frame nil)
         (noninteractive nil)
         (inhibit-message nil))
     (let* ((obs nil)
            (r-inhibit
             (let ((clear-message-function
                    (lambda () (setq obs (list inhibit-redisplay inhibit-quit)) nil)))
               (message nil)
               obs))
            (r-throw
             (let ((clear-message-function (lambda () (throw 'f4-tag 'escaped))))
               (catch 'f4-tag (message nil) 'swallowed)))
            (r-abort
             (let ((clear-message-function
                    (lambda ()
                      (let ((inhibit-redisplay nil)) (redisplay t))
                      nil)))
               (catch 'top-level (message nil) 'no-abort)))
            (r-eval-inh
             (let* ((called 0)
                    (inhibit-eval-during-redisplay t)
                    (clear-message-function (lambda () (setq called (1+ called)) nil)))
               (message nil)
               called)))
       (list :f4 :inhibit r-inhibit :throw r-throw :abort r-abort :eval-inh r-eval-inh)))))"#;
    let expect = expect_test::expect![[
        r#""OK ((:f2 nil) (:f3 0 1) (:f4 :inhibit (t t) :throw escaped :abort nil :eval-inh 0))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
