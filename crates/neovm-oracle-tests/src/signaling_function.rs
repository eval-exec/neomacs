//! The function that signaled, which GNU passes to `command-error-function`
//! (`src/eval.c:1983-1994`, `src/keyboard.c:1029-1047`).

use crate::common::assert_oracle_parity_expect;

/// Run each of FNS in a process filter and collect the third argument that
/// `command-error-function` gets. `DEFINITIONS` defines FNS.
const HARNESS: &str = r#"
(progn
  (require 'cl-lib)
  (require 'bytecomp)
  (defun sf-car () (car 1))
  (defun sf-error () (error "boom"))
  (defun sf-signal () (signal 'wrong-type-argument '(x)))
  (defun sf-user-error () (user-error "ue"))
  (defun sf-quit () (signal 'quit nil))
  (defun sf-void () (sf-no-such-function))
  (defun sf-void-variable () (symbol-value 'sf-no-such-variable))
  (defun sf-throw () (throw 'sf-nowhere 1))
  (defun sf-nested () (sf-error))
  ;; The last signal counts, even if something handled it.
  (defun sf-handled () (ignore-errors (car 1)) (sf-error))
  (defun sf-unwind () (unwind-protect (sf-error) (ignore-errors (sf-car))))
  (defun sf-handler-bind ()
    (handler-bind ((error (lambda (_e) (ignore-errors (sf-car))))) (sf-error)))
  (defun sf-signal-again ()
    (condition-case e (sf-car) (error (signal (car e) (cdr e)))))
  (defun sf-apply () (apply #'car '(1)))
  (defun sf-funcall () (funcall #'nth 1 2))
  (defun sf-mapcar () (mapcar #'car '(1)))
  (defun sf-arith () (+ 1 'a))
  (defun sf-aref () (aref [1] 5))
  (defun sf-eval () (eval '(car 1) t))
  (defun sf-assert () (cl-assert nil))
  (let ((fns '(sf-car sf-error sf-signal sf-user-error sf-quit sf-void
               sf-void-variable sf-throw sf-nested sf-handled sf-unwind
               sf-handler-bind sf-signal-again sf-apply sf-funcall sf-mapcar
               sf-arith sf-aref sf-eval sf-assert))
        (log nil))
    (when COMPILED
      (let ((byte-compile-warnings nil))
        (mapc #'byte-compile fns)))
    (let ((command-error-function
           (lambda (_data _context caller)
             (push (if (symbolp caller) caller 'not-a-symbol) log))))
      (dolist (fn fns)
        (push fn log)
        (let ((process (make-process :name "sf" :command '("echo" "x")
                                     :noquery t :connection-type 'pipe
                                     :sentinel #'ignore
                                     :filter (lambda (_p _s) (funcall fn)))))
          (while (accept-process-output process 5)))))
    (nreverse log)))
"#;

fn form(compiled: &str) -> String {
    HARNESS.replace("COMPILED", compiled)
}

#[cfg(unix)]
#[test]
fn oracle_command_error_function_gets_the_signaling_function() {
    assert_oracle_parity_expect(
        &form("nil"),
        expect_test::expect![[
            r#""OK (sf-car sf-car sf-error sf-error sf-signal sf-signal sf-user-error user-error sf-quit nil sf-void sf-void sf-void-variable sf-void-variable sf-throw sf-throw sf-nested sf-error sf-handled sf-error sf-unwind sf-car sf-handler-bind sf-car sf-signal-again condition-case sf-apply apply sf-funcall funcall sf-mapcar mapcar sf-arith sf-arith sf-aref sf-aref sf-eval eval sf-assert cl--assertion-failed)""#
        ]],
    );
}

#[cfg(unix)]
#[test]
fn oracle_command_error_function_gets_the_signaling_byte_code_function() {
    assert_oracle_parity_expect(
        &form("t"),
        expect_test::expect![[
            r#""OK (sf-car sf-car sf-error sf-error sf-signal sf-signal sf-user-error user-error sf-quit nil sf-void sf-void sf-void-variable funcall sf-throw sf-throw sf-nested sf-error sf-handled sf-error sf-unwind sf-car sf-handler-bind sf-car sf-signal-again sf-signal-again sf-apply sf-apply sf-funcall sf-funcall sf-mapcar mapcar sf-arith funcall sf-aref sf-aref sf-eval eval sf-assert cl--assertion-failed)""#
        ]],
    );
}
