//! GNU a360712c9d coding.c:10962-10984,11452-11498: definitions publish
//! all stored EOL subsidiaries, including suffix-looking bases; EOL vectors
//! are output metadata and signal (error "Invalid eol-type") as input.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn oracle_coding_definition_suffix_looking_base_publishes_all_children() {
    let form = r##"(progn
  (define-coding-system 'neovm-public-suffix-dos "Suffix-looking undecided base"
    :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode))
  (let ((children (coding-system-eol-type 'neovm-public-suffix-dos)))
    (list (vectorp children)
          (mapcar (lambda (child)
                    (list child
                          (coding-system-p child)
                          (and (memq child coding-system-list) t)
                          (and (assoc (symbol-name child) coding-system-alist) t)
                          (eq (coding-system-base child) 'neovm-public-suffix-dos)))
                  (append children nil)))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[
            r##""OK (t ((neovm-public-suffix-dos-unix t t t t) (neovm-public-suffix-dos-dos t t t t) (neovm-public-suffix-dos-mac t t t t)))""##
        ]],
    );
}

#[test]
fn oracle_coding_definition_rejects_vector_eol_before_publication() {
    let form = r##"(mapcar
 (lambda (entry)
   (let ((name (car entry)) (eol (cadr entry)))
     (list name
           (condition-case err
               (progn
                 (define-coding-system-internal
                   name ?R 'raw-text nil t nil nil nil nil 32 nil nil eol)
                 'accepted)
             (error err))
           (coding-system-p name)
           (and (memq name coding-system-list) t))))
 '((neovm-public-vector-empty [])
   (neovm-public-vector-symbols [unix dos mac])
   (neovm-public-vector-numbers [0 1 2])))"##;
    assert_oracle_parity_expect(
        form,
        expect![[
            r##""OK ((neovm-public-vector-empty (error \"Invalid eol-type\") nil nil) (neovm-public-vector-symbols (error \"Invalid eol-type\") nil nil) (neovm-public-vector-numbers (error \"Invalid eol-type\") nil nil))""##
        ]],
    );
}
