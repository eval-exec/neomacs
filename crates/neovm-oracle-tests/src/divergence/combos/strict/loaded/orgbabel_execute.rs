//! Strict combo oracle probes, batch 79: org-babel (source code block
//! execution — elisp and shell blocks).
//!
//! Tests are parity locks unless annotated with a surfaced divergence.

use crate::common::assert_oracle_parity_with_load;

#[test]
fn div_p3_org_babel_elisp_block() {
    crate::common::assert_oracle_parity_with_load(
        r##"
(with-temp-buffer
  (org-mode)
  (insert "* Test\n#+begin_src emacs-lisp\n(+ 1 2)\n#+end_src\n")
  (org-babel-execute-src-block))
"##,
        &["org/org.el", "org/ob.el", "org/ob-emacs-lisp.el"],
    );
}

#[test]
fn div_p3_org_babel_results() {
    crate::common::assert_oracle_parity_with_load(
        r##"
(with-temp-buffer
  (org-mode)
  (insert "* Test\n#+begin_src emacs-lisp\n(list 1 2 3)\n#+end_src\n")
  (org-babel-execute-src-block)
  (buffer-substring-no-properties (point-min) (point-max)))
"##,
        &["org/org.el", "org/ob.el", "org/ob-emacs-lisp.el"],
    );
}

#[test]
fn div_p3_org_babel_variables() {
    crate::common::assert_oracle_parity_with_load(
        r##"
(with-temp-buffer
  (org-mode)
  (insert "* Test\n#+begin_src emacs-lisp :var x=5 :var y=10\n(+ x y)\n#+end_src\n")
  (org-babel-execute-src-block))
"##,
        &["org/org.el", "org/ob.el", "org/ob-emacs-lisp.el"],
    );
}
