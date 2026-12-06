//! GNU fixed-subr physical width is independent of visible frame arguments.
//! Reference: GNU Emacs 31.1 a360712c9d272d950d8d8255ef74570f7e90b7d9:
//! eval.c:2638-2693 freezes the subr, evaluates all fixed slots, and publishes
//! original numargs; eval.c:3254-3311 pads funcall_subr without changing its
//! caller's frame; bytecode.c:795-823 publishes call_nargs before that seam.
//! lread.c:5150-5167 invokes mapatoms callbacks with the primitive still active.
//! lisp/subr.el:6867-6957 defines called-interactively-p by reading Lisp frames.
//! Byte-code construction is asserted; these rows do not claim a JIT fast hit.
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

fn check(form: &str, expected: expect_test::Expect) {
    crate::common::assert_oracle_parity_under_envs_expect(
        form,
        &[
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "off")],
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "on")],
        ],
        expected,
    );
}

// An omitted optional obarray is physical NIL, but must remain absent from
// the intern frame; explicit NIL is present on all four public routes.
#[test]
fn fixed_dispatch_error_frames_keep_supplied_count() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (require 'bytecomp)
  (let* ((compiled-one (byte-compile '(lambda (x) (intern x))))
         (compiled-two (byte-compile '(lambda (x) (intern x nil))))
         (thunks (list (lambda () (intern 'bad))
                  (lambda () (intern 'bad nil))
                  (lambda () (funcall 'intern 'bad))
                  (lambda () (funcall 'intern 'bad nil))
                  (lambda () (apply 'intern '(bad)))
                  (lambda () (apply 'intern '(bad nil)))
                  (lambda () (funcall compiled-one 'bad))
                  (lambda () (funcall compiled-two 'bad))))
         out seen)
    (unless (and (byte-code-function-p compiled-one)
                 (byte-code-function-p compiled-two))
      (error "Expected byte-code intern callers"))
    (dolist (thunk thunks)
      (setq seen nil)
      (let ((signal-hook-function
             (lambda (kind data)
               (when (eq kind 'wrong-type-argument)
                 (setq seen (backtrace-frame 0 'intern))))))
        (condition-case err (funcall thunk) (error (push (list err seen) out)))))
    (nreverse out)))"##,
        expect_test::expect![[
            r#""OK (((wrong-type-argument stringp bad) (t intern bad)) ((wrong-type-argument stringp bad) (t intern bad nil)) ((wrong-type-argument stringp bad) (t intern bad)) ((wrong-type-argument stringp bad) (t intern bad nil)) ((wrong-type-argument stringp bad) (t intern bad)) ((wrong-type-argument stringp bad) (t intern bad nil)) ((wrong-type-argument stringp bad) (t intern bad)) ((wrong-type-argument stringp bad) (t intern bad nil)))""#
        ]],
    );
}

// The same distinction must survive an ordinary Rust-to-Lisp callback while
// a finite native entry is active.  The callback itself is not interactive.
#[test]
fn fixed_dispatch_callback_frames_keep_supplied_count() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (require 'bytecomp)
  (let* ((compiled-one (byte-compile '(lambda (fn) (mapatoms fn))))
         (compiled-two (byte-compile '(lambda (fn) (mapatoms fn nil))))
         (obarray (make-vector 7 0))
         (target (intern "neovm--fd-target" obarray))
         callback seen out thunks)
    (setq callback
          (lambda (sym)
            (when (eq sym target)
              (let ((frame (backtrace-frame 0 'mapatoms)))
                (setq seen (list (car frame)
                                 (eq (nth 1 frame) 'mapatoms)
                                 (length (cddr frame))
                                 (called-interactively-p 'any)))))))
    (setq thunks
          (list (lambda () (mapatoms callback))
                (lambda () (mapatoms callback nil))
                (lambda () (funcall 'mapatoms callback))
                (lambda () (funcall 'mapatoms callback nil))
                (lambda () (apply 'mapatoms (list callback)))
                (lambda () (apply 'mapatoms (list callback nil)))
                (lambda () (funcall compiled-one callback))
                (lambda () (funcall compiled-two callback))))
    (dolist (thunk thunks)
      (setq seen nil)
      (funcall thunk)
      (push seen out))
    (nreverse out)))"##,
        expect_test::expect![[
            r#""OK ((t t 1 nil) (t t 2 nil) (t t 1 nil) (t t 2 nil) (t t 1 nil) (t t 2 nil) (t t 1 nil) (t t 2 nil))""#
        ]],
    );
}

// An argument appends a live second slot and redefines the symbol to MANY.
// The in-flight call still uses intern, physical width two, and frame count one.
#[test]
fn fixed_dispatch_frozen_entry_width_and_original_frame_count() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (defvar neovm--fd-form nil)
  (defvar neovm--fd-extra nil)
  (defvar neovm--fd-seen nil)
  (fset 'neovm--fd-frozen (symbol-function 'intern))
  (unwind-protect
      (let ((signal-hook-function
             (lambda (kind data)
               (when (eq kind 'wrong-type-argument)
                 (setq neovm--fd-seen
                       (backtrace-frame 0 'neovm--fd-frozen))))))
        (setq neovm--fd-extra nil neovm--fd-seen nil
              neovm--fd-form
              '(neovm--fd-frozen
                (progn
                  (fset 'neovm--fd-frozen (symbol-function 'list))
                  (setcdr (cdr neovm--fd-form)
                          '((progn (setq neovm--fd-extra t) 'bad-obarray)))
                  "neovm--fd-name")))
        (list
         (condition-case err (eval neovm--fd-form) (error err))
         neovm--fd-extra
         neovm--fd-seen
         (eq (symbol-function 'neovm--fd-frozen) (symbol-function 'list))))
    (fmakunbound 'neovm--fd-frozen)))"##,
        expect_test::expect![[
            r#""OK ((wrong-type-argument obarrayp bad-obarray) t (t neovm--fd-frozen \"neovm--fd-name\") t)""#
        ]],
    );
}

// Exercise the real Lisp frame reader, ordinary and interactive calls, omitted
// and explicit NIL arguments, and the batch/dynamic interactive gates.
#[test]
fn fixed_dispatch_real_called_interactively_frame_controls() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (require 'bytecomp)
  (defun neovm--fd-command (&optional value)
    (interactive)
    (let ((frame (backtrace-frame 0 'neovm--fd-command)))
      (list (length (cddr frame)) value
            (called-interactively-p)
            (called-interactively-p 'any)
            (called-interactively-p 'interactive)
            (let ((noninteractive nil))
              (called-interactively-p 'interactive)))))
  (unwind-protect
      (let* ((compiled (byte-compile '(lambda (fn args) (apply fn args))))
             (thunks
              (list (lambda () (neovm--fd-command))
                    (lambda () (neovm--fd-command nil))
                    (lambda () (funcall 'neovm--fd-command))
                    (lambda () (apply 'neovm--fd-command '(nil)))
                    (lambda () (funcall compiled 'neovm--fd-command nil))
                    (lambda () (call-interactively 'neovm--fd-command))
                    (lambda () (funcall-interactively 'neovm--fd-command))
                    (lambda () (funcall-interactively 'neovm--fd-command nil))))
             out)
        (unless (byte-code-function-p compiled)
          (error "Expected byte-code apply caller"))
        (dolist (thunk thunks)
          (push (funcall thunk) out))
        (list (not (subrp (symbol-function 'called-interactively-p)))
              (nreverse out)))
    (fmakunbound 'neovm--fd-command)))"##,
        expect_test::expect![[
            r#""OK (t ((0 nil nil nil nil nil) (1 nil nil nil nil nil) (0 nil nil nil nil nil) (1 nil nil nil nil nil) (0 nil nil nil nil nil) (0 nil t t nil t) (0 nil t t nil t) (1 nil t t nil t)))""#
        ]],
    );
}

// The three lifecycle-sensitive entries keep their healthy-session defaults.
// GNU exits while deleting its last terminal; post-deletion Neo observations
// belong to the separate lifecycle investigation, not a fabricated GNU value.
#[test]
fn fixed_dispatch_held_entries_keep_healthy_nil_defaults() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(let* ((frame (selected-frame))
                 (terminal (frame-terminal frame))
                 (before (length (frame-list))))
          (list
           (list 'healthy (not (null (frame-live-p frame)))
                 (not (null (terminal-live-p terminal))))
           (list 'tty-no-underline
                 (tty-no-underline) (tty-no-underline nil)
                 (tty-no-underline frame) (tty-no-underline terminal))
           (list 'lower-frame (lower-frame) (lower-frame nil) (lower-frame frame))
           (if (fboundp 'frame-font-cache)
               (let ((omitted (frame-font-cache)))
                 (list 'frame-font-cache (equal omitted (frame-font-cache nil))
                       (equal omitted (frame-font-cache frame))))
             '(frame-font-cache unbound))
           (list 'sole-frame-refusal
                 (condition-case err (delete-frame frame t) (error (car err)))
                 (= before (length (frame-list))) (eq frame (selected-frame)))
           (list 'sole-terminal-refusal
                 (condition-case err (delete-terminal terminal nil) (error (car err)))
                 (= before (length (frame-list))) (eq frame (selected-frame)))
           (list 'state-preserved (= before (length (frame-list)))
                 (eq frame (selected-frame))
                 (eq terminal (frame-terminal frame)))))"#,
        expect_test::expect![[
            r#""OK ((healthy t t) (tty-no-underline nil nil nil nil) (lower-frame nil nil nil) (frame-font-cache t t) (sole-frame-refusal error t t) (sole-terminal-refusal error t t) (state-preserved t t t))""#
        ]],
    );
}

// Source-derived expectations, UNATTESTED until an explicit VERIFY run.
// GNU eval.c:2585-2594 looks in lexical bindings even when FORM is NIL.
// Fixed eval.c:2686-2689 therefore evaluates omitted NIL slots in that world.
#[test]
fn fixed_dispatch_nil_suffix_respects_lexical_nil_shadow() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    crate::common::assert_oracle_parity_under_envs_expect(
        r##"(list
  (eval '(substring "abc") '((nil . 1)))
  (condition-case err
      (eval '(intern "itu-fd-nil-shadow-invalid") '((nil . 42)))
    (error err))
  (let* ((obarray (make-vector 7 0))
         (symbol
          (eval '(intern (progn (garbage-collect) "itu-fd-nil-shadow"))
                (list (cons nil obarray)))))
    (list (symbol-name symbol)
          (eq symbol (intern "itu-fd-nil-shadow" obarray)))))"##,
        &[
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "off")],
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "on")],
            &[("NEOVM_ITU", "on"), ("NEOVM_JIT", "off")],
            &[("NEOVM_ITU", "on"), ("NEOVM_JIT", "on")],
        ],
        expect_test::expect![[
            r#""OK (\"\" (wrong-type-argument obarrayp 42) (\"itu-fd-nil-shadow\" t))""#
        ]],
    );
}

// Multi-slot omitted fixed-subr suffix under a shadowed lexical `nil` binding,
// plus live `setcdr` mutation of the shared binding cell across calls.
#[test]
fn fixed_dispatch_nil_suffix_multi_slot_shadow_and_live_setcdr() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    crate::common::assert_oracle_parity_under_envs_expect(
        r##"(let ((env (list (cons nil 2) (cons 'x 1))))
  (list
   (eval '(substring "abcdef") env)
   (progn
     (setcdr (car env) 99)
     (condition-case err
         (eval '(substring "abcdef") env)
       (error err)))
   (progn
     (setcdr (car env) 2)
     (with-temp-buffer
       (insert "abbb")
       (goto-char 1)
       (list
        (eval '(search-forward "b") t)
        (progn
          (goto-char 1)
          (eval '(search-forward "b") env))
        (progn
          (setcdr (car env) 4)
          (goto-char 1)
          (eval '(search-forward "b") env)))))))"##,
        &[
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "off")],
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "on")],
            &[("NEOVM_ITU", "on"), ("NEOVM_JIT", "off")],
            &[("NEOVM_ITU", "on"), ("NEOVM_JIT", "on")],
        ],
        expect_test::expect![[r#""OK (\"\" (args-out-of-range \"abcdef\" 99 99) (3 nil nil))""#]],
    );
}

// Source-derived expectations, UNATTESTED until an explicit VERIFY run.
// GNU eval.c:2686-2689 reads the live CDR after each child. An atom is an
// error only if another physical slot tries to take its CAR.
#[test]
fn fixed_dispatch_live_nil_suffix_and_improper_tail_boundaries() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (defvar itu-fd-boundary-code nil)
  (list
   (progn
     (setq itu-fd-boundary-code
           (list 'substring
                 '(progn
                    (setcdr (cdr itu-fd-boundary-code) nil)
                    "abcdef")
                 '(error "detached optional FROM")
                 '(error "detached optional TO")))
     (eval itu-fd-boundary-code t))
   (progn
     (setq itu-fd-boundary-code
           (list 'substring
                 '(progn
                    (setcdr (cdr itu-fd-boundary-code) 'bad-tail)
                    "abc")))
     (condition-case err (eval itu-fd-boundary-code t) (error err)))
   (progn
     (setq itu-fd-boundary-code
           (list 'substring "abc" 0
                 '(progn
                    (setcdr (cdddr itu-fd-boundary-code) 'unused-tail)
                    2)))
     (eval itu-fd-boundary-code t))
   (progn
     (setq itu-fd-boundary-code
           (list 'substring "abc" 0
                 '(progn
                    (setcdr (cdddr itu-fd-boundary-code)
                            '((error "beyond fixed width")))
                    2)))
     (eval itu-fd-boundary-code t))))"##,
        expect_test::expect![[
            r#""OK (\"abcdef\" (wrong-type-argument listp bad-tail) \"ab\" \"ab\")""#
        ]],
    );
}

#[test]
fn fixed_dispatch_wrong_arity_preserves_count_and_skips_argument_effects() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (defvar itu-fd-arity-effects nil)
  (setq itu-fd-arity-effects nil)
  (fset 'itu-fd-arity-alias (symbol-function 'cons))
  (unwind-protect
      (list
       (condition-case err
           (cons (progn (push 'too-few itu-fd-arity-effects) 1))
         (error err))
       (condition-case err
           (cons (progn (push 'too-many itu-fd-arity-effects) 1) 2 3)
         (error err))
       (condition-case err
           (itu-fd-arity-alias
            (progn (push 'alias itu-fd-arity-effects) 1) 2 3)
         (error err))
       itu-fd-arity-effects)
    (fmakunbound 'itu-fd-arity-alias)))"##,
        expect_test::expect![[
            r#""OK ((wrong-number-of-arguments cons 1) (wrong-number-of-arguments cons 3) (wrong-number-of-arguments itu-fd-arity-alias 3) nil)""#
        ]],
    );
}
