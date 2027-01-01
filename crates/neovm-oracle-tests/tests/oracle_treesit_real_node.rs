//! Real pinned JSON nodes retain their intrinsic type and parser identity.
use crate::common;
use neomacs_melpa_test_support::{GNU31_TREE_SITTER_GRAMMARS, elisp_string};

#[test]
fn real_json_node_keeps_type_and_parser_through_gc_and_deletion() {
    let case = GNU31_TREE_SITTER_GRAMMARS
        .iter()
        .copied()
        .find(|case| case.language == "json")
        .expect("the pinned grammar catalog includes JSON");
    // This uses the same attested GNU resolver and pinned grammar preparation
    // as treesit_grammar_loading.rs. An unavailable grammar is a failure, not
    // a skipped positive case.
    let grammar = case
        .prepare()
        .expect("read the real pinned JSON grammar from the prefetched cache");
    let grammar_path = elisp_string(&grammar.to_string_lossy());
    let sample = elisp_string(case.sample);
    let form = format!(
        r#"(progn
  (require 'treesit)
  (setq treesit-extra-load-path (list {grammar_path}))
  (with-temp-buffer
    (insert {sample})
    (let* ((parser (treesit-parser-create 'json))
           (node (treesit-parser-root-node parser))
           (observe (lambda ()
                      (list (treesit-node-p node)
                            (eq (treesit-node-parser node) parser)
                            (recordp node)
                            (type-of node))))
           (initial (list (funcall observe)
                          (treesit-node-type node)
                          (treesit-node-start node)
                          (treesit-node-end node))))
      (garbage-collect)
      (let ((after-gc (funcall observe)))
        (goto-char (point-max))
        (insert " ")
        (let ((after-edit (funcall observe)))
          (treesit-parser-delete parser)
          (garbage-collect)
          (let ((fake (record 'treesit-node 1 parser)))
            (list initial after-gc after-edit (funcall observe)
                  (list (recordp fake) (treesit-node-p fake)
                        (condition-case err
                            (list 'value (eq (treesit-node-parser fake) parser))
                          (error (list (car err) (cadr err)
                                       (length (cdr err))
                                       (eq (caddr err) fake))))))))))))"#
    );
    // Compare the error's predicate, exact data arity and offending-object
    // identity without serializing the native parser inside the fake record.
    // Placeholder only: GNU refresh must generate the expectation.
    common::assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (((t t nil treesit-node) \"document\" 1 18) (t t nil treesit-node) (t t nil treesit-node) (t t nil treesit-node) (t nil (wrong-type-argument treesit-node-p 2 t)))""#
        ]],
    );
}

#[test]
fn real_json_deleted_parser_killed_buffer_and_parse_string_lifecycle() {
    let case = GNU31_TREE_SITTER_GRAMMARS
        .iter()
        .copied()
        .find(|case| case.language == "json")
        .expect("the pinned grammar catalog includes JSON");
    let grammar = case
        .prepare()
        .expect("read the real pinned JSON grammar from the prefetched cache");
    let grammar_path = elisp_string(&grammar.to_string_lossy());
    let form = format!(
        r#"(progn
  (require 'treesit)
  (setq treesit-extra-load-path (list {grammar_path}))
  (let ((probe (lambda (fn)
                 (condition-case err
                     (list 'ok (funcall fn))
                   (error (list 'err (car err)))))))
    ;; 1. Deleted parser with held node in live buffer.
    (let* ((buf-a (generate-new-buffer " *ts-life-a*"))
           (res-a
            (with-current-buffer buf-a
              (insert "[1, 2, 3]")
              (let* ((p (treesit-parser-create 'json))
                     (n (treesit-parser-root-node p)))
                (treesit-parser-delete p)
                (garbage-collect)
                (list
                 (length (treesit-parser-list))
                 (funcall probe (lambda () (treesit-parser-delete p)))
                 (funcall probe (lambda () (treesit-parser-buffer p)))
                 (funcall probe (lambda () (treesit-parser-language p)))
                 (eq (treesit-node-parser n) p)
                 (treesit-node-check n 'outdated)
                 (treesit-node-check n 'live)
                 (treesit-node-check n 'named)
                 (treesit-node-type n)
                 (treesit-node-start n))))))
      (kill-buffer buf-a)
      ;; 2. Killed buffer with held parser and node.
      (let* ((buf-b (generate-new-buffer " *ts-life-b*"))
             p-b n-b)
        (with-current-buffer buf-b
          (insert "[1, 2, 3]")
          (setq p-b (treesit-parser-create 'json))
          (setq n-b (treesit-parser-root-node p-b)))
        (kill-buffer buf-b)
        (garbage-collect)
        (let ((res-b
               (list
                (buffer-live-p (treesit-parser-buffer p-b))
                (treesit-parser-language p-b)
                (treesit-node-check n-b 'outdated)
                (funcall probe (lambda () (treesit-node-check n-b 'live)))
                (funcall probe (lambda () (treesit-node-type n-b)))
                (funcall probe (lambda () (treesit-parser-delete p-b)))
                (funcall probe (lambda () (treesit-parser-delete p-b))))))
          ;; 3. treesit-parse-string detaches parser from temp buffer list, and
          ;;    deleting its parser keeps the temp buffer alive while held.
          (let* ((n-c (treesit-parse-string "[1, 2]" 'json))
                 (p-c (treesit-node-parser n-c))
                 (b-c (treesit-parser-buffer p-c))
                 (list-len (length (treesit-parser-list b-c)))
                 (live-before (buffer-live-p b-c)))
            (treesit-parser-delete p-c)
            (let ((res-c (list list-len
                               live-before
                               (buffer-live-p b-c)
                               (treesit-node-type n-c))))
              (list res-a res-b res-c))))))))"#
    );
    common::assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((0 (err treesit-parser-deleted) (err treesit-parser-deleted) (err treesit-parser-deleted) t nil nil t \"document\" 1) (nil json nil (err treesit-node-buffer-killed) (err treesit-node-buffer-killed) (ok nil) (err treesit-parser-deleted)) (0 t t \"document\"))""#
        ]],
    );
}
