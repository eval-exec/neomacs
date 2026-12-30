//! Oracle parity tests for GNU `add-hook` and `remove-hook` mutation rules.
//!
//! GNU implements these helpers in `lisp/subr.el`.  These tests pin the
//! observable ordering and cleanup behavior around depth metadata, duplicate
//! detection by `equal`, and buffer-local hook bindings.

use crate::common::assert_oracle_parity;

#[test]
fn oracle_c_defvar_lisp_hook_state_is_declared_special() {
    // GNU DEFVAR_LISP sets the declared_special bit as part of registering
    // each C-backed Lisp variable.  Merely prebinding the value cell is not
    // equivalent: lexical package code would capture a `let` binding instead
    // of dynamically exposing it to separately defined package functions.
    let form = r#"
(mapcar
 (lambda (symbol)
   (list symbol
         (boundp symbol)
         (special-variable-p symbol)))
 '(kbd-macro-termination-hook
   mouse-leave-buffer-hook
   prefix-help-command
   pre-command-hook
   post-command-hook
   window-size-change-functions))
"#;

    let expect = expect_test::expect![[
        r#""OK ((kbd-macro-termination-hook t t) (mouse-leave-buffer-hook t t) (prefix-help-command t t) (pre-command-hook t t) (post-command-hook t t) (window-size-change-functions t t))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_c_defvar_hook_mutation_targets_active_lexical_file_let() {
    // Define the mutator outside the lexical `let`, as a package function
    // would be.  When kbd-macro-termination-hook is special, add-hook and
    // remove-hook operate on the active dynamic binding through
    // default-value/set-default.  If the C variable was only prebound but not
    // declared special, the helper instead mutates the unrelated global cell.
    let form = r#"
(let ((saved-default (default-value 'kbd-macro-termination-hook)))
  (fset 'neomacs--oracle-mutate-kbd-hook
        (lambda (operation)
          (if (eq operation 'add)
              (add-hook 'kbd-macro-termination-hook
                        'neomacs--oracle-kbd-hook-function)
            (remove-hook 'kbd-macro-termination-hook
                         'neomacs--oracle-kbd-hook-function))))
  (unwind-protect
      (progn
        (set-default 'kbd-macro-termination-hook nil)
        (eval
         '(let ((kbd-macro-termination-hook '(base-function)))
            (neomacs--oracle-mutate-kbd-hook 'add)
            (let ((after-add
                   (list kbd-macro-termination-hook
                         (symbol-value 'kbd-macro-termination-hook))))
              (neomacs--oracle-mutate-kbd-hook 'remove)
              (list
               after-add
               (list kbd-macro-termination-hook
                     (symbol-value 'kbd-macro-termination-hook)))))
         t))
    (set-default 'kbd-macro-termination-hook saved-default)
    (fmakunbound 'neomacs--oracle-mutate-kbd-hook)))
"#;

    let expect = expect_test::expect![[
        r#""OK (((neomacs--oracle-kbd-hook-function base-function) (neomacs--oracle-kbd-hook-function base-function)) ((base-function) (base-function)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_add_hook_depth_order_and_metadata() {
    let form = r#"
(progn
  (defvar neomacs--oracle-hook-depth nil)
  (unwind-protect
      (progn
        (setq-default neomacs--oracle-hook-depth nil)
        (put 'neomacs--oracle-hook-depth 'hook--depth-alist nil)
        (add-hook 'neomacs--oracle-hook-depth 'zero-a)
        (add-hook 'neomacs--oracle-hook-depth 'zero-b)
        (add-hook 'neomacs--oracle-hook-depth 'pos-a 10)
        (add-hook 'neomacs--oracle-hook-depth 'pos-b 10)
        (add-hook 'neomacs--oracle-hook-depth 'neg-a -20)
        (add-hook 'neomacs--oracle-hook-depth 'legacy-depth t)
        (let* ((depth-sym (get 'neomacs--oracle-hook-depth 'hook--depth-alist))
               (depths (and depth-sym (default-value depth-sym))))
          (list
           (default-value 'neomacs--oracle-hook-depth)
           (symbolp depth-sym)
           (boundp depth-sym)
           (mapcar (lambda (fn) (alist-get fn depths :missing nil #'eq))
                   '(neg-a zero-b zero-a pos-a pos-b legacy-depth)))))
    (setq-default neomacs--oracle-hook-depth nil)
    (put 'neomacs--oracle-hook-depth 'hook--depth-alist nil)
    (makunbound 'neomacs--oracle-hook-depth)))
"#;

    let expect = expect_test::expect![[
        r#""OK ((neg-a zero-b zero-a pos-a pos-b legacy-depth) t t (-20 :missing :missing 10 10 90))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_add_hook_duplicate_detection_uses_equal() {
    let form = r#"
(progn
  (defvar neomacs--oracle-hook-duplicates nil)
  (unwind-protect
      (let ((fn1 (lambda () 'same))
            (fn2 (lambda () 'same)))
        (setq-default neomacs--oracle-hook-duplicates nil)
        (put 'neomacs--oracle-hook-duplicates 'hook--depth-alist nil)
        (add-hook 'neomacs--oracle-hook-duplicates fn1 30)
        (add-hook 'neomacs--oracle-hook-duplicates fn2 -30)
        (list
         (length (default-value 'neomacs--oracle-hook-duplicates))
         (eq (car (default-value 'neomacs--oracle-hook-duplicates)) fn1)
         (eq (car (default-value 'neomacs--oracle-hook-duplicates)) fn2)))
    (setq-default neomacs--oracle-hook-duplicates nil)
    (put 'neomacs--oracle-hook-duplicates 'hook--depth-alist nil)
    (makunbound 'neomacs--oracle-hook-duplicates)))
"#;

    let expect = expect_test::expect![[r#""OK (1 t nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_remove_hook_removes_depth_metadata() {
    let form = r#"
(progn
  (defvar neomacs--oracle-hook-remove nil)
  (unwind-protect
      (progn
        (setq-default neomacs--oracle-hook-remove nil)
        (put 'neomacs--oracle-hook-remove 'hook--depth-alist nil)
        (add-hook 'neomacs--oracle-hook-remove 'keep 5)
        (add-hook 'neomacs--oracle-hook-remove 'drop 20)
        (let* ((depth-sym (get 'neomacs--oracle-hook-remove 'hook--depth-alist))
               (before (and depth-sym (default-value depth-sym))))
          (remove-hook 'neomacs--oracle-hook-remove 'drop)
          (let ((after (and depth-sym (default-value depth-sym))))
            (list
             (default-value 'neomacs--oracle-hook-remove)
             (alist-get 'keep before :missing nil #'eq)
             (alist-get 'drop before :missing nil #'eq)
             (alist-get 'keep after :missing nil #'eq)
             (alist-get 'drop after :missing nil #'eq)))))
    (setq-default neomacs--oracle-hook-remove nil)
    (put 'neomacs--oracle-hook-remove 'hook--depth-alist nil)
    (makunbound 'neomacs--oracle-hook-remove)))
"#;

    let expect = expect_test::expect![[r#""OK ((keep) 5 20 5 :missing)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_remove_hook_local_binding_cleanup() {
    let form = r#"
(progn
  (defvar neomacs--oracle-hook-local nil)
  (unwind-protect
      (progn
        (setq-default neomacs--oracle-hook-local '(global-fn))
        (with-temp-buffer
          (list
           (local-variable-p 'neomacs--oracle-hook-local)
           (progn
             (add-hook 'neomacs--oracle-hook-local 'local-fn 10 t)
             (list neomacs--oracle-hook-local
                   (local-variable-p 'neomacs--oracle-hook-local)))
           (progn
             (remove-hook 'neomacs--oracle-hook-local 'local-fn t)
             (list neomacs--oracle-hook-local
                   (local-variable-p 'neomacs--oracle-hook-local)
                   (default-value 'neomacs--oracle-hook-local))))))
    (setq-default neomacs--oracle-hook-local nil)
    (put 'neomacs--oracle-hook-local 'hook--depth-alist nil)
    (makunbound 'neomacs--oracle-hook-local)))
"#;

    let expect =
        expect_test::expect![[r#""OK (nil ((t local-fn) t) ((global-fn) nil (global-fn)))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_add_hook_coerces_single_function_values() {
    let form = r#"
(progn
  (defvar neomacs--oracle-hook-single nil)
  (unwind-protect
      (progn
        (setq-default neomacs--oracle-hook-single 'existing-fn)
        (put 'neomacs--oracle-hook-single 'hook--depth-alist nil)
        (list
         (add-hook 'neomacs--oracle-hook-single 'new-fn)
         (default-value 'neomacs--oracle-hook-single)
         (progn
           (setq-default neomacs--oracle-hook-single
                         (lambda () 'lambda-value))
           (add-hook 'neomacs--oracle-hook-single 'after-lambda 20)
           (default-value 'neomacs--oracle-hook-single))))
    (setq-default neomacs--oracle-hook-single nil)
    (put 'neomacs--oracle-hook-single 'hook--depth-alist nil)
    (makunbound 'neomacs--oracle-hook-single)))
"#;

    let expect = expect_test::expect![[
        r#""OK ((new-fn existing-fn) (new-fn existing-fn) ((closure (t) nil 'lambda-value) after-lambda))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_remove_hook_local_without_local_binding_is_noop() {
    let form = r#"
(progn
  (defvar neomacs--oracle-hook-local-noop nil)
  (unwind-protect
      (progn
        (setq-default neomacs--oracle-hook-local-noop '(global-fn))
        (with-temp-buffer
          (list
           (local-variable-p 'neomacs--oracle-hook-local-noop)
           (remove-hook 'neomacs--oracle-hook-local-noop 'global-fn t)
           (local-variable-p 'neomacs--oracle-hook-local-noop)
           (symbol-value 'neomacs--oracle-hook-local-noop)
           (default-value 'neomacs--oracle-hook-local-noop))))
    (setq-default neomacs--oracle-hook-local-noop nil)
    (put 'neomacs--oracle-hook-local-noop 'hook--depth-alist nil)
    (makunbound 'neomacs--oracle-hook-local-noop)))
"#;

    let expect = expect_test::expect![[r#""OK (nil nil nil (global-fn) (global-fn))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_add_hook_detects_legacy_local_hook_binding() {
    let form = r#"
(progn
  (defvar neomacs--oracle-hook-legacy-local nil)
  (unwind-protect
      (progn
        (setq-default neomacs--oracle-hook-legacy-local '(global-fn))
        (with-temp-buffer
          (make-local-variable 'neomacs--oracle-hook-legacy-local)
          (setq neomacs--oracle-hook-legacy-local '(legacy-local-fn))
          (list
           (add-hook 'neomacs--oracle-hook-legacy-local 'new-local-fn 5)
           neomacs--oracle-hook-legacy-local
           (default-value 'neomacs--oracle-hook-legacy-local)
           (local-variable-p 'neomacs--oracle-hook-legacy-local))))
    (setq-default neomacs--oracle-hook-legacy-local nil)
    (put 'neomacs--oracle-hook-legacy-local 'hook--depth-alist nil)
    (makunbound 'neomacs--oracle-hook-legacy-local)))
"#;

    let expect = expect_test::expect![[
        r#""OK ((legacy-local-fn new-local-fn) (legacy-local-fn new-local-fn) (global-fn) t)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_add_hook_local_permanent_hook_property() {
    let form = r#"
(progn
  (defvar neomacs--oracle-hook-permanent nil)
  (unwind-protect
      (progn
        (setq-default neomacs--oracle-hook-permanent '(global-fn))
        (put 'neomacs--oracle-hook-permanent 'hook--depth-alist nil)
        (put 'neomacs--oracle-hook-permanent 'permanent-local nil)
        (put 'neomacs--oracle-hook-permanent-fn 'permanent-local-hook t)
        (with-temp-buffer
          (list
           (add-hook 'neomacs--oracle-hook-permanent
                     'neomacs--oracle-hook-permanent-fn
                     7
                     t)
           neomacs--oracle-hook-permanent
           (local-variable-p 'neomacs--oracle-hook-permanent)
           (get 'neomacs--oracle-hook-permanent 'permanent-local)
           (let* ((depth-sym
                   (get 'neomacs--oracle-hook-permanent 'hook--depth-alist))
                  (local-depths (and depth-sym (symbol-value depth-sym))))
             (list (local-variable-p depth-sym)
                   (alist-get 'neomacs--oracle-hook-permanent-fn
                              local-depths :missing nil #'eq)))
           (default-value 'neomacs--oracle-hook-permanent))))
    (setq-default neomacs--oracle-hook-permanent nil)
    (put 'neomacs--oracle-hook-permanent 'hook--depth-alist nil)
    (put 'neomacs--oracle-hook-permanent 'permanent-local nil)
    (put 'neomacs--oracle-hook-permanent-fn 'permanent-local-hook nil)
    (makunbound 'neomacs--oracle-hook-permanent)))
"#;

    let expect = expect_test::expect![[
        r#""OK ((t neomacs--oracle-hook-permanent-fn) (t neomacs--oracle-hook-permanent-fn) t permanent-local-hook (t 7) (global-fn))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_run_hooks_walks_live_cons_and_lazy_default_value() {
    // GNU `run_hook_with_args` (`src/eval.c:3023-3061`) walks cons cells live
    // without pre-snapshotting or signaling `circular-list`, and resolves
    // `Fdefault_value` lazily only when `t` is encountered.
    let form = r#"
(progn
  (defvar neomacs--oracle-live-hook nil)
  (unwind-protect
      (list
       ;; 1. Live `setcdr` on current cell replaces remaining callbacks.
       (let ((log nil))
         (setq neomacs--oracle-live-hook
               (list (lambda ()
                       (push 'first log)
                       (setcdr neomacs--oracle-live-hook
                               (list (lambda () (push 'spliced log)))))
                     (lambda () (push 'second log))))
         (run-hooks 'neomacs--oracle-live-hook)
         (nreverse log))
       ;; 2. `setq-default` before `t` in a buffer-local hook is observed lazily.
       (let ((log nil))
         (with-temp-buffer
           (setq-default neomacs--oracle-live-hook
                         (list (lambda () (push 'early-global log))))
           (setq-local neomacs--oracle-live-hook
                       (list (lambda ()
                               (push 'local log)
                               (setq-default neomacs--oracle-live-hook
                                             (list (lambda () (push 'late-global log)))))
                             t))
           (run-hooks 'neomacs--oracle-live-hook))
         (nreverse log))
       ;; 3. Void `default-value` signals `void-variable` only when `t` is reached.
       (let ((log nil))
         (with-temp-buffer
           (makunbound 'neomacs--oracle-live-void-hook)
           (set (make-local-variable 'neomacs--oracle-live-void-hook)
                (list (lambda () (push 'local-ran log)) t))
           (condition-case err
               (progn (run-hooks 'neomacs--oracle-live-void-hook) 'ok)
             (error (list err (nreverse log))))))
       ;; 4. Circular hook terminates cleanly under `run-hook-with-args-until-success`.
       (let ((count 0) (cell nil))
         (setq cell (list (lambda ()
                            (setq count (1+ count))
                            (if (>= count 3) 'stopped nil))))
         (setcdr cell cell)
         (setq neomacs--oracle-live-hook cell)
         (list (run-hook-with-args-until-success 'neomacs--oracle-live-hook) count))
       ;; 5. Global hook containing `t` runs `default-value` (skipping inner `t`).
       (let ((log nil))
         (setq-default neomacs--oracle-live-hook
                       (list (lambda () (push 1 log))
                             t
                             (lambda () (push 2 log))))
         (run-hooks 'neomacs--oracle-live-hook)
         (nreverse log)))
    (setq-default neomacs--oracle-live-hook nil)
    (makunbound 'neomacs--oracle-live-hook)
    (makunbound 'neomacs--oracle-live-void-hook)))
"#;

    let expect = expect_test::expect![[
        r#""OK ((first spliced) (local late-global) ((void-variable neomacs--oracle-live-void-hook) (local-ran)) (stopped 3) (1 1 2 2))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
