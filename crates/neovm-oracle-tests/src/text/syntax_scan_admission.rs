//! Oracle parity for scan-scoped syntax admission.
//!
//! A `Private` admission lets a syntax parse scan and a regexp syntax-class
//! search read the native `syntax-table` run index directly over the scan's
//! range. Exposing the plist to Lisp instead admits a neutral-exposure view.
//! Both paths must see the same properties GNU sees (`src/intervals.c:1706`
//! `textget`, `src/syntax.c:480` `parse_sexp_propertize` sharing contract).

use crate::common::assert_oracle_parity;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_syntax_scan_admission_sees_positional_properties() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(with-temp-buffer
  (insert "abcdefghijklmnopqrstuvwxyz")
  (let ((parse-sexp-lookup-properties t))
    (put-text-property 5 9 'syntax-table (string-to-syntax "<"))
    (list
      ;; Private admission: parse scan and regexp syntax-class reads.
      (nth 0 (parse-partial-sexp 1 20))
      (nth 4 (parse-partial-sexp 1 20))
      (progn (goto-char 1) (and (re-search-forward "\\s<" 20 t) (point)))
      (progn (goto-char 1) (and (re-search-forward "\\sw" 20 t) (point)))
      ;; Expose the spine, mutate its value cell in place, then re-scan:
      ;; the neutrality admission must read the live plist, not the summary.
      (let ((plist (text-properties-at 6)))
        (setcar (cdr (memq 'syntax-table plist)) (string-to-syntax "("))
        (list (nth 0 (parse-partial-sexp 1 20))
              (nth 4 (parse-partial-sexp 1 20))
              (progn (goto-char 1) (and (re-search-forward "\\s<" 20 t) (point)))
              (progn (goto-char 1) (and (re-search-forward "\\s(" 20 t) (point)))
              (get-text-property 6 'syntax-table))))))
"#;

    assert_oracle_parity(form);
}
