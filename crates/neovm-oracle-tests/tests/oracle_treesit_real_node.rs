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

#[test]
fn real_json_indirect_buffer_and_killed_buffer_parser_parity() {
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
  ;; 1. Indirect buffer linecol tracking attaches to base buffer.
  (let* ((base (generate-new-buffer " *ts-ind-base*"))
         (ind (make-indirect-buffer base " *ts-ind-child*"))
         (linecol-res
          (progn
            (let ((treesit-languages-require-line-column-tracking '(json)))
              (treesit-parser-create 'json ind))
            (list (treesit-tracking-line-column-p base)
                  (treesit-tracking-line-column-p ind)))))
    ;; 2. Editing base buffer updates indirect parser and vice versa.
    (with-current-buffer base (insert "[1, 2]"))
    (let* ((p-base (treesit-parser-create 'json base))
           (p-ind (car (treesit-parser-list ind)))
           (_ (treesit-parser-root-node p-base))
           (_ (treesit-parser-root-node p-ind)))
      (with-current-buffer base
        (goto-char (point-max))
        (delete-char -1)
        (insert ", 3]"))
      (let ((ind-count (treesit-node-child-count
                        (treesit-node-child (treesit-parser-root-node p-ind) 0) t)))
        (with-current-buffer ind
          (goto-char (point-max))
          (delete-char -1)
          (insert ", 4]"))
        (let ((base-count (treesit-node-child-count
                           (treesit-node-child (treesit-parser-root-node p-base) 0) t)))
          (kill-buffer ind)
          (let ((after-ind-kill (length (treesit-parser-list base))))
            (kill-buffer base)
            ;; 3. Killed buffer: parser-list -> nil, parser-root-node -> node,
            ;;    deleted parser tracking-line-column-p -> flag without error.
            (let* ((kb (generate-new-buffer " *ts-kb-p*"))
                   (kp (with-current-buffer kb
                         (insert "[1, 2]")
                         (let ((p (treesit-parser-create 'json)))
                           (treesit-parser-root-node p)
                           p)))
                   (kb2 (generate-new-buffer " *ts-kb-unparsed*"))
                   (kp2 (with-current-buffer kb2
                          (insert "[1, 2]")
                          (treesit-parser-create 'json)))
                   (kb3 (generate-new-buffer " *ts-kb-dirty*"))
                   kp3 old-root3)
              (with-current-buffer kb3
                (insert "[1, 2]")
                (setq kp3 (treesit-parser-create 'json))
                (setq old-root3 (treesit-parser-root-node kp3))
                (insert " "))
              (kill-buffer kb)
              (kill-buffer kb2)
              (kill-buffer kb3)
              (let* ((kr (treesit-parser-root-node kp))
                     (kr2 (treesit-parser-root-node kp2))
                     (dirty-before (treesit-node-check old-root3 'outdated))
                     (kr3 (treesit-parser-root-node kp3))
                     (dirty-after (treesit-node-check old-root3 'outdated))
                     (kb-res (list (treesit-parser-list kb)
                                   (treesit-node-p kr)
                                   (treesit-node-check kr 'outdated)
                                   (treesit-node-p kr2)
                                   (treesit-node-check kr2 'outdated)
                                   dirty-before
                                   (treesit-node-p kr3)
                                   dirty-after
                                   (treesit-node-check kr3 'outdated)
                                   (treesit-parser-tracking-line-column-p kp))))
                (treesit-parser-delete kp)
                (list linecol-res ind-count base-count after-ind-kill kb-res
                      (treesit-parser-tracking-line-column-p kp))))))))))"#
    );
    common::assert_oracle_parity_expect(
        &form,
        expect_test::expect![[r#""OK ((t nil) 3 4 1 (nil t nil t nil nil t t nil nil) nil)""#]],
    );
}
