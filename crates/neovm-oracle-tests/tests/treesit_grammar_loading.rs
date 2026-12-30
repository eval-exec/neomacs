#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Real pinned grammar libraries through GNU 31.1's public Lisp API.
//!
//! The grammar cache is a pin, not a clone: 'cargo xtask treesit-grammars'
//! prefetches every revision below and verifies each generated parser.c
//! against its SHA-256 before publishing it. These rows read that cache
//! without the network -- a cold cache fails loudly naming the prefetch
//! command instead of flaking on a TLS hiccup mid-clone.

use neomacs_melpa_test_support::{
    EmacsRuntime, GNU31_TREE_SITTER_GRAMMARS, MelpaSandbox, TreeSitterGrammarCase, elisp_string,
    output_with_timeout, output_with_timeout_pinned,
};
use std::{fs, path::Path, time::Duration};

fn copy_grammar(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}

fn run_lisp(runtime: &EmacsRuntime, sandbox: &MelpaSandbox, form: &str) -> String {
    let mut command = sandbox.command(runtime);
    command.args(["--batch", "-Q", "--eval", form]);
    let output = output_with_timeout_pinned(&mut command, Duration::from_secs(60)).unwrap();
    assert!(
        output.status.success(),
        "{}: {}\n{}",
        runtime.name,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn grammar_case(language: &str) -> TreeSitterGrammarCase {
    *GNU31_TREE_SITTER_GRAMMARS
        .iter()
        .find(|case| case.language == language)
        .unwrap()
}

fn check_language(case: TreeSitterGrammarCase) {
    let language = case.language;
    let gnu = EmacsRuntime::gnu_emacs();
    let grammar = case.prepare().unwrap();
    let sandbox = MelpaSandbox::new(&format!("treesit-{language}")).unwrap();
    let destination = sandbox.home().join(".emacs.d/tree-sitter");
    copy_grammar(&grammar, &destination);
    let sample = elisp_string(case.sample);
    let root_type = elisp_string(case.root_type);
    let destination = elisp_string(&destination.to_string_lossy());
    let query = elisp_string(&format!("({}) @root", case.root_type));
    let form = format!(
        r#"(progn
      (require 'treesit)
      (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path nil)
      (with-temp-buffer
        (insert {sample})
        (let* ((available (treesit-language-available-p '{language} t))
               (parser (treesit-parser-create '{language}))
               (root (treesit-parser-root-node parser))
               (end (treesit-node-end root))
               (initial (list
                 (car available)
                 (file-in-directory-p (treesit-grammar-location '{language}) {destination})
                 (equal (treesit-node-type root) {root_type})
                 (not (treesit-node-check root 'has-error))
                 (= (length (treesit-query-capture root {query})) 1))))
          (goto-char (point-min))
          (insert "\n")
          (let ((updated (treesit-parser-root-node parser)))
            (prin1 (append initial
              (list (equal (treesit-node-type updated) {root_type})
                    (not (treesit-node-check updated 'has-error))
                    (= (treesit-node-end updated) (1+ end))))))))))"#
    );
    let expected = run_lisp(&gnu, &sandbox, &form);
    assert_eq!(expected, "(t t t t t t t t)", "GNU fixture for {language}");
    assert_eq!(
        run_lisp(&EmacsRuntime::neomacs(), &sandbox, &form),
        expected,
        "{language}"
    );
}

macro_rules! grammar_tests {
    ($($test:ident => $case:expr),* $(,)?) => {$ (
        #[test]
        fn $test() { check_language($case); }
    )*};
}
neomacs_melpa_test_support::gnu31_tree_sitter_grammar_cases!(grammar_tests);

#[test]
fn missing_grammar_parser_and_eager_query_signal_language_load_error() {
    let sandbox = MelpaSandbox::new("treesit-missing-language").unwrap();
    let form = r#"(progn (require 'treesit)
      (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path nil)
      (prin1 (list
        (condition-case err (treesit-parser-create 'issue543-missing-grammar)
          (error (list (car err) (cadr err))))
        (condition-case err
            (treesit-query-compile 'issue543-missing-grammar "(document) @root" t)
          (error (list (car err) (cadr err))))))))"#;
    let expected =
        "((treesit-load-language-error not-found) (treesit-load-language-error not-found))";
    assert_eq!(
        run_lisp(&EmacsRuntime::gnu_emacs(), &sandbox, form),
        expected
    );
    assert_eq!(run_lisp(&EmacsRuntime::neomacs(), &sandbox, form), expected);
}

#[test]
fn explicit_grammar_path_precedes_user_directory() {
    let gnu = EmacsRuntime::gnu_emacs();
    let grammar = grammar_case("go").prepare().unwrap();
    let sandbox = MelpaSandbox::new("treesit-precedence").unwrap();
    copy_grammar(&grammar, &sandbox.home().join(".emacs.d/tree-sitter"));
    let extra = sandbox.root().join("explicit");
    copy_grammar(&grammar, &extra);
    let form = format!(
        r#"(progn (require 'treesit)
      (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path '("explicit/"))
      (treesit-parser-create 'go)
      (prin1 (file-in-directory-p (treesit-grammar-location 'go) {})))"#,
        elisp_string(&extra.to_string_lossy())
    );
    assert_eq!(run_lisp(&gnu, &sandbox, &form), "t");
    assert_eq!(run_lisp(&EmacsRuntime::neomacs(), &sandbox, &form), "t");
}

#[test]
fn grammar_with_missing_entry_point_reports_symbol_error_without_fallback() {
    let gnu = EmacsRuntime::gnu_emacs();
    let go = grammar_case("go").prepare().unwrap();
    let json = grammar_case("json").prepare().unwrap();
    let sandbox = MelpaSandbox::new("treesit-symbol-error").unwrap();
    copy_grammar(&go, &sandbox.home().join(".emacs.d/tree-sitter"));
    let extra = sandbox.root().join("explicit");
    fs::create_dir_all(&extra).unwrap();
    // A real loadable library, deliberately exposing tree_sitter_json rather
    // than the entry point requested by the Go parser.
    for entry in fs::read_dir(json).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_str().unwrap().replace("json", "go");
        fs::copy(entry.path(), extra.join(name)).unwrap();
    }
    let form = r#"(progn (require 'treesit)
      (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path '("explicit/"))
      (let ((result (treesit-language-available-p 'go t)))
        (prin1 (list (car result) (cadr result)))))"#;
    assert_eq!(run_lisp(&gnu, &sandbox, form), "(nil symbol-error)");
    assert_eq!(
        run_lisp(&EmacsRuntime::neomacs(), &sandbox, form),
        "(nil symbol-error)"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn incompatible_grammar_reports_language_version_mismatch() {
    let gnu = EmacsRuntime::gnu_emacs();
    let case = grammar_case("json");
    let source = case.prepare_generated_source().unwrap();
    let sandbox = MelpaSandbox::new("treesit-abi-mismatch").unwrap();
    let parser = sandbox.root().join("parser.c");
    let generated = fs::read_to_string(source.join("parser.c")).unwrap();
    let generated: String = generated
        .lines()
        .map(|line| {
            if line.starts_with("#define LANGUAGE_VERSION ") {
                "#define LANGUAGE_VERSION 12\n".to_owned()
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    fs::write(&parser, generated).unwrap();
    let destination = sandbox.home().join(".emacs.d/tree-sitter");
    fs::create_dir_all(&destination).unwrap();
    let mut compiler = std::process::Command::new("cc");
    compiler
        .args(["-shared", "-fPIC", "-I"])
        .arg(&source)
        .arg(&parser)
        .arg("-o")
        .arg(destination.join("libtree-sitter-json.so"));
    let compiled = output_with_timeout(&mut compiler, Duration::from_secs(60)).unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let form = r#"(progn (require 'treesit)
      (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path nil)
      (let ((result (treesit-language-available-p 'json t)))
        (prin1 (list (car result) (cadr result)))))"#;
    assert_eq!(
        run_lisp(&gnu, &sandbox, form),
        "(nil language-grammar-version-mismatch)"
    );
    assert_eq!(
        run_lisp(&EmacsRuntime::neomacs(), &sandbox, form),
        "(nil language-grammar-version-mismatch)"
    );
}

#[test]
fn language_remap_alist_query_capture_matches_gnu_31() {
    let gnu = EmacsRuntime::gnu_emacs();
    let json = grammar_case("json").prepare().unwrap();
    let python = grammar_case("python").prepare().unwrap();
    let sandbox = MelpaSandbox::new("treesit-language-remap").unwrap();
    let destination = sandbox.home().join(".emacs.d/tree-sitter");
    copy_grammar(&json, &destination);
    copy_grammar(&python, &destination);
    let form = r#"(progn
      (require 'treesit)
      (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path nil)
      (with-temp-buffer
        (insert "{\"k\": 1}")
        (let* ((buf-local (local-variable-if-set-p 'treesit-language-remap-alist))
               (buf-isolation
                (let ((b1 (generate-new-buffer " *remap-b1*"))
                      (b2 (generate-new-buffer " *remap-b2*")))
                  (unwind-protect
                      (progn
                        (with-current-buffer b1
                          (setq treesit-language-remap-alist '((alias-json . json))))
                        (list (buffer-local-value 'treesit-language-remap-alist b1)
                              (buffer-local-value 'treesit-language-remap-alist b2)))
                    (kill-buffer b1)
                    (kill-buffer b2))))
               (unremapped-queries
                (let ((treesit-language-remap-alist '((alias-json . json))))
                  (list (treesit-language-available-p 'alias-json)
                        (treesit-language-abi-version 'alias-json)
                        (treesit-grammar-location 'alias-json))))
               (bad-parser
                (let ((treesit-language-remap-alist '((foo . 123))))
                  (condition-case err (treesit-parser-create 'foo) (error err))))
               (bad-query
                (let ((treesit-language-remap-alist '((foo . 123))))
                  (condition-case err (treesit-query-compile 'foo "(string) @s" t) (error err))))
               (circular-remap
                (let ((c (list (cons 'a 'b))))
                  (setcdr c c)
                  (let ((treesit-language-remap-alist c))
                    (list
                     (condition-case err (treesit-parser-create 'z) (error (car err)))
                     (condition-case err (treesit-query-compile 'z "(string) @s" t) (error (car err)))))))
               (improper-remap
                (let ((treesit-language-remap-alist '((a . b) . 42)))
                  (list
                   (condition-case err (treesit-parser-create 'c) (error err))
                   (condition-case err (treesit-query-compile 'c "(string) @s" t) (error err)))))
               (p (let ((treesit-language-remap-alist '((alias-json . json))))
                    (treesit-parser-create 'alias-json)))
               (plang (treesit-parser-language p))
               (cap-in-remap
                (let ((treesit-language-remap-alist '((alias-json . json))))
                  (mapcar (lambda (c) (cons (car c) (treesit-node-text (cdr c) t)))
                          (treesit-query-capture p "(string) @s"))))
               (cap-after-nil
                (let ((treesit-language-remap-alist nil))
                  (mapcar (lambda (c) (cons (car c) (treesit-node-text (cdr c) t)))
                          (treesit-query-capture p "(string) @s"))))
               (cap-after-python-remap
                (let ((treesit-language-remap-alist '((alias-json . python))))
                  (mapcar (lambda (c) (cons (car c) (treesit-node-text (cdr c) t)))
                          (treesit-query-capture p "(string) @s"))))
               (cap-sexp-after-python-remap
                (let ((treesit-language-remap-alist '((alias-json . python))))
                  (mapcar (lambda (c) (cons (car c) (treesit-node-text (cdr c) t)))
                          (treesit-query-capture p '((string) @s)))))
               (q-json (treesit-query-compile 'json "(string) @s" t))
               (cap-same-tslang-diff-sym
                (mapcar (lambda (c) (cons (car c) (treesit-node-text (cdr c) t)))
                        (treesit-query-capture p q-json))))
          (prin1 (list buf-local
                       buf-isolation
                       unremapped-queries
                       bad-parser
                       bad-query
                       circular-remap
                       improper-remap
                       plang
                       cap-in-remap
                       cap-after-nil
                       cap-after-python-remap
                       cap-sexp-after-python-remap
                       cap-same-tslang-diff-sym)))))"#;
    let expected = run_lisp(&gnu, &sandbox, form);
    assert_eq!(
        expected,
        r#"(t (((alias-json . json)) nil) (nil nil nil) (wrong-type-argument symbolp 123) (treesit-query-error "Invalid language symbol" 123) (circular-list circular-list) ((wrong-type-argument listp ((a . b) . 42)) (wrong-type-argument listp ((a . b) . 42))) alias-json ((s . "\"k\"")) ((s . "\"k\"")) ((s . "\"k\"")) ((s . "\"k\"")) ((s . "\"k\"")))"#
    );
    assert_eq!(run_lisp(&EmacsRuntime::neomacs(), &sandbox, form), expected);
}

#[test]
fn compiled_query_rejects_mismatched_loaded_tslanguage_across_remap() {
    // When `treesit-language-remap-alist` changes between `treesit-parser-create`
    // and `treesit-query-compile`, the parser and compiled query share the same
    // unremapped Lisp symbol (`alias-lang`) while holding different `TSLanguage`
    // grammars (`json` vs `python`).
    //
    // Note: GNU Emacs 31.1 (`src/treesit.c:3955-3964`) performs no `TSLanguage`
    // check on pre-compiled queries and silently executes `ts_query_cursor_exec`
    // across mismatched grammars (producing bogus symbol-ID collisions such as
    // Python `identifier` matching JSON `"{"`). Neomacs intentionally validates
    // loaded `TSLanguage` equality before `EmacsQuery::matches` to preserve its
    // language-compatibility safety invariant and reject cross-grammar queries
    // with `treesit-query-error`.
    let json = grammar_case("json").prepare().unwrap();
    let python = grammar_case("python").prepare().unwrap();
    let sandbox = MelpaSandbox::new("treesit-cross-tslanguage-remap").unwrap();
    let destination = sandbox.home().join(".emacs.d/tree-sitter");
    copy_grammar(&json, &destination);
    copy_grammar(&python, &destination);
    let form = r#"(progn
      (require 'treesit)
      (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path nil)
      (with-temp-buffer
        (insert "{\"k\": 1}")
        (let* ((p (let ((treesit-language-remap-alist '((alias-lang . json))))
                    (treesit-parser-create 'alias-lang)))
               (q-eager-remapped
                (let ((treesit-language-remap-alist '((alias-lang . python))))
                  (treesit-query-compile 'alias-lang "(identifier) @x" t)))
               (q-lazy-remapped
                (treesit-query-compile 'alias-lang "(identifier) @x"))
               (q-direct-python
                (treesit-query-compile 'python "(identifier) @x" t))
               (res-eager
                (condition-case err
                    (list 'ok (treesit-query-capture p q-eager-remapped))
                  (error (car err))))
               (res-lazy
                (let ((treesit-language-remap-alist '((alias-lang . python))))
                  (condition-case err
                      (list 'ok (treesit-query-capture p q-lazy-remapped))
                    (error (car err)))))
               (res-direct
                (condition-case err
                    (list 'ok (treesit-query-capture p q-direct-python))
                  (error (car err)))))
          (prin1 (list res-eager res-lazy res-direct)))))"#;
    assert_eq!(
        run_lisp(&EmacsRuntime::neomacs(), &sandbox, form),
        "(treesit-query-error treesit-query-error treesit-query-error)"
    );
}

#[test]
fn file_post_read_parser_edits_use_physical_production_before_lisp() {
    let grammar = grammar_case("python").prepare().unwrap();
    let sandbox = MelpaSandbox::new("treesit-file-post-read-production").unwrap();
    copy_grammar(&grammar, &sandbox.home().join(".emacs.d/tree-sitter"));
    // GNU insdel.c:insert_from_gap_1 records the physical edit before
    // coding.c:decode_coding_gap runs post-read Lisp. Fileio.c later reports
    // logical PT/produced endpoints, which do not describe another edit.
    // Exercise completed generic output, streamed Mule, optional line/column
    // tracking, hook point motion, nested edits, and parsing inside the hook.
    let form = concat!(
        r#"(progn (require 'treesit)
           (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path nil)
        "#,
        r###"(progn
  (require 'treesit)
  (defvar tr-file-parser nil)
  (defvar tr-file-action nil)
  (defvar tr-file-hook-ranges nil)
  (defun tr-file-post (n)
    (cond
     ((eq tr-file-action 'move) (goto-char 2))
     ((eq tr-file-action 'ownedit)
      (goto-char (point-max)) (insert "c=3\n") (goto-char 1))
     ((eq tr-file-action 'parse)
      (setq tr-file-hook-ranges
            (treesit-parser-changed-regions tr-file-parser))))
    n)
  (define-coding-system 'tr-file-utf8 "File production parser transaction"
    :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
    :post-read-conversion #'tr-file-post)
  (define-coding-system 'tr-file-mule "Mule production parser transaction"
    :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
    :post-read-conversion #'tr-file-post)
  (defun tr-file-case (file coding tracking action)
    (with-temp-buffer
      (insert "a=1\nb=2\n") (goto-char 1)
      (let* ((treesit-languages-require-line-column-tracking
              (when tracking '(python)))
             (tr-file-parser (treesit-parser-create 'python))
             (old (treesit-parser-root-node tr-file-parser))
             (tr-file-action action) (tr-file-hook-ranges nil)
             (coding-system-for-read coding)
             (set-auto-coding-function nil) (file-coding-system-alist nil)
             (count (nth 1 (insert-file-contents file)))
             (outdated (condition-case err (treesit-node-check old 'outdated)
                         (error (car err))))
             (ranges (treesit-parser-changed-regions tr-file-parser))
             (root (treesit-parser-root-node tr-file-parser)))
        (list action count (point) outdated tr-file-hook-ranges ranges
              (treesit-node-end root) (treesit-node-check root 'has-error)))))
  (let ((file (make-temp-file "file-gap-treesit-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region "9;\n\n" nil file nil 'silent))
          (prin1
           (mapcar
            (lambda (coding)
              (list coding
                    (mapcar
                     (lambda (tracking)
                       (list tracking
                             (mapcar
                              (lambda (action)
                                (tr-file-case file coding tracking action))
                              '(identity move ownedit parse))))
                     '(nil t))))
            '(tr-file-utf8 tr-file-mule))))
      (delete-file file))))"###,
        ")"
    );
    let gnu = run_lisp(&EmacsRuntime::gnu_emacs(), &sandbox, form);
    // Printed by the attested pinned GNU 31.1 oracle; no snapshot refresh.
    assert_eq!(
        gnu,
        r###"((tr-file-utf8 ((nil ((identity 4 1 nil nil ((1 . 5)) 13 nil) (move 4 2 nil nil ((1 . 5)) 13 nil) (ownedit 8 1 nil nil ((1 . 5) (13 . 16)) 17 nil) (parse 4 1 t ((1 . 5)) nil 13 nil))) (t ((identity 4 1 nil nil ((1 . 5)) 13 nil) (move 4 2 nil nil ((1 . 5)) 13 nil) (ownedit 8 1 nil nil ((1 . 5) (13 . 16)) 17 nil) (parse 4 1 t ((1 . 5)) nil 13 nil))))) (tr-file-mule ((nil ((identity 4 1 nil nil ((1 . 5)) 13 nil) (move 4 2 nil nil ((1 . 5)) 13 nil) (ownedit 8 1 nil nil ((1 . 5) (13 . 16)) 17 nil) (parse 4 1 t ((1 . 5)) nil 13 nil))) (t ((identity 4 1 nil nil ((1 . 5)) 13 nil) (move 4 2 nil nil ((1 . 5)) 13 nil) (ownedit 8 1 nil nil ((1 . 5) (13 . 16)) 17 nil) (parse 4 1 t ((1 . 5)) nil 13 nil))))))"###
    );
    assert_eq!(run_lisp(&EmacsRuntime::neomacs(), &sandbox, form), gnu);
}

#[test]
fn file_post_read_zero_production_preserves_parser_epoch() {
    let grammar = grammar_case("python").prepare().unwrap();
    let sandbox = MelpaSandbox::new("treesit-file-post-read-zero-production").unwrap();
    copy_grammar(&grammar, &sandbox.home().join(".emacs.d/tree-sitter"));
    // GNU produce_chars (coding.c:7195-7197) inserts only positive output.
    // BOM-only bytes still run custom post-read with zero, but identity hooks
    // must leave a previously parsed node current. Builtins are controls.
    let form = r####"(progn (require 'treesit)
 (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path nil)
 (prin1 (progn
(require 'treesit)
(defvar noop-events nil)
(defun noop-before (beg end) (push (list 'before beg end (point)) noop-events))
(defun noop-after (beg end old) (push (list 'after beg end old (point)) noop-events))
(defun noop-post (n) (push (list 'post n (point)) noop-events) n)
(define-coding-system 'noop-bom-utf8 "BOM-only UTF8 with post-read"
 :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?U :bom t
 :eol-type 'unix :post-read-conversion #'noop-post)
(define-coding-system 'noop-bom-utf16 "BOM-only UTF16LE with post-read"
 :coding-type 'utf-16 :charset-list '(unicode) :mnemonic ?W :bom t
 :endian 'little :eol-type 'unix :post-read-conversion #'noop-post)
(mapcar
 (lambda (case)
  (let ((coding (car case)) (bytes (cadr case))
        (file (make-temp-file "postread-bom-parser-")))
   (unwind-protect
    (progn
     (let ((coding-system-for-write 'no-conversion))
      (write-region bytes nil file nil 'silent))
     (with-temp-buffer
      (insert "a=1
b=2
") (goto-char 3)
      (let* ((parser (treesit-parser-create 'python))
             (old (treesit-parser-root-node parser))
             (origin (current-buffer))
             (noop-events nil)
             (coding-system-for-read coding)
             (set-auto-coding-function nil) (file-coding-system-alist nil)
             (before-change-functions (list #'noop-before))
             (after-change-functions (list #'noop-after))
             (count (nth 1 (insert-file-contents file)))
             (same-current (eq origin (current-buffer)))
             (at (point))
             (before-parse (condition-case e (treesit-node-check old 'outdated) (error (car e))))
             (regions (treesit-parser-changed-regions parser))
             (after-parse (condition-case e (treesit-node-check old 'outdated) (error (car e)))))
       (list coding count (nreverse noop-events) same-current at (buffer-string)
             before-parse regions after-parse))))
    (delete-file file))))
 (list (list 'utf-8-with-signature (unibyte-string 239 187 191))
       (list 'utf-16le-with-signature (unibyte-string 255 254))
       (list 'noop-bom-utf8 (unibyte-string 239 187 191))
       (list 'noop-bom-utf16 (unibyte-string 255 254)))))))"####;
    let gnu = run_lisp(&EmacsRuntime::gnu_emacs(), &sandbox, form);
    // Exact output from the checked pinned GNU 31.1/a360712c9d oracle.
    assert_eq!(
        gnu,
        r####"((utf-8-with-signature 0 ((before 3 3 3)) t 3 "a=1
b=2
" nil nil nil) (utf-16le-with-signature 0 ((before 3 3 3)) t 3 "a=1
b=2
" nil nil nil) (noop-bom-utf8 0 ((before 3 3 3) (post 0 3)) t 3 "a=1
b=2
" nil nil nil) (noop-bom-utf16 0 ((before 3 3 3) (post 0 3)) t 3 "a=1
b=2
" nil nil nil))"####
    );
    assert_eq!(run_lisp(&EmacsRuntime::neomacs(), &sandbox, form), gnu);
}

#[test]
fn file_plain_insertion_parser_edits_use_post_hook_point() {
    let grammar = grammar_case("python").prepare().unwrap();
    let sandbox = MelpaSandbox::new("treesit-file-plain-live-point").unwrap();
    copy_grammar(&grammar, &sandbox.home().join(".emacs.d/tree-sitter"));
    // A before-change hook moves point from the end to the start. The parser
    // change must follow the resulting insertion point for ordinary UTF-8 and
    // raw-text into a unibyte buffer, with and without line/column tracking.
    let form = concat!(
        r#"(progn
 (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path nil)
 (prin1 "#,
        r###"(progn
(require 'treesit)
(defvar plain-events nil)
(defun plain-before (beg end)
  (push (list 'before beg end (point)) plain-events)
  (goto-char 1))
(let ((file (make-temp-file "plain-parser-live-point-")))
 (unwind-protect
  (progn
   (let ((coding-system-for-write 'no-conversion))
     (write-region "x=0\n" nil file nil 'silent))
   (mapcar
    (lambda (case)
     (with-temp-buffer
      (set-buffer-multibyte (cadr case))
      (insert "a=1\nb=2\n") (goto-char 9)
      (let* ((treesit-languages-require-line-column-tracking
              (when (nth 2 case) '(python)))
             (parser (treesit-parser-create 'python))
             (old (treesit-parser-root-node parser))
             (plain-events nil)
             (coding-system-for-read (car case))
             (set-auto-coding-function nil) (file-coding-system-alist nil)
             (before-change-functions (list #'plain-before))
             (count (nth 1 (insert-file-contents file)))
             (text (buffer-string))
             (at (point))
             (regions (treesit-parser-changed-regions parser)))
        (list (car case) (nth 2 case) count
              (nreverse plain-events) at text regions))))
    '((utf-8-unix t nil) (utf-8-unix t t)
      (raw-text nil nil) (raw-text nil t))))
  (delete-file file))))"###,
        "))"
    );
    let gnu = run_lisp(&EmacsRuntime::gnu_emacs(), &sandbox, form);
    // Exact output from the checked pinned GNU 31.1/a360712c9d oracle.
    assert_eq!(
        gnu,
        r###"((utf-8-unix nil 4 ((before 9 9 9)) 1 "x=0
a=1
b=2
" ((1 . 5))) (utf-8-unix t 4 ((before 9 9 9)) 1 "x=0
a=1
b=2
" ((1 . 5))) (raw-text nil 4 ((before 9 9 9)) 1 "x=0
a=1
b=2
" ((1 . 5))) (raw-text t 4 ((before 9 9 9)) 1 "x=0
a=1
b=2
" ((1 . 5))))"###
    );
    assert_eq!(run_lisp(&EmacsRuntime::neomacs(), &sandbox, form), gnu);
}

#[test]
fn treesit_parser_is_opaque_pseudovector_like_gnu() {
    let grammar = grammar_case("python").prepare().unwrap();
    let sandbox = MelpaSandbox::new("treesit-parser-opaque-pvec").unwrap();
    copy_grammar(&grammar, &sandbox.home().join(".emacs.d/tree-sitter"));
    let form = concat!(
        r#"(progn
 (setq user-emacs-directory "~/.emacs.d/" treesit-extra-load-path nil)
 (prin1 "#,
        r###"(with-temp-buffer
  (insert "x = 1\n")
  (let ((p1 (treesit-parser-create 'python))
        (p2 (treesit-parser-create 'python nil t))
        (fake (record 'treesit-parser 1 'python (current-buffer) nil nil nil nil)))
    (treesit-parser-set-embed-level p1 2)
    (list
     (prin1-to-string p1)
     (with-output-to-string (princ p1))
     (type-of p1)
     (cl-type-of p1)
     (recordp p1)
     (vectorp p1)
     (arrayp p1)
     (sequencep p1)
     (treesit-parser-p p1)
     (treesit-parser-p fake)
     (equal p1 p1)
     (equal p1 p2)
     (treesit-parser-language p1)
     (treesit-parser-embed-level p1)
     (treesit-node-type (treesit-parser-root-node p1)))))"###,
        "))"
    );
    let gnu = run_lisp(&EmacsRuntime::gnu_emacs(), &sandbox, form);
    assert_eq!(
        gnu,
        r##"("#<treesit-parser for python>" "#<treesit-parser for python>" treesit-parser treesit-parser nil nil nil nil t nil t nil python 2 "module")"##
    );
    assert_eq!(run_lisp(&EmacsRuntime::neomacs(), &sandbox, form), gnu);
}
