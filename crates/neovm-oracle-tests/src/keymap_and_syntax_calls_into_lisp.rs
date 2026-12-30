//! Oracle parity for what GNU's keymap.c, keyboard.c and syntax.c show to the
//! Lisp functions that they call, and what they report about bad events
//! (emacs-31.1, a360712c9d272d950d8d8255ef74570f7e90b7d9).

use crate::common::assert_oracle_parity_expect;

/// `describe-vector` calls DESCRIBER once for each range of equal elements,
/// with `standard-output` at the current buffer, and indents with `indent-to`
/// (src/keymap.c:3028-3060 and 3111-3330).
#[test]
fn oracle_describe_vector_ranges_and_columns() {
    let form = r#"(let (calls)
  (list
   (mapcar (lambda (tabs)
             (with-temp-buffer
               (setq indent-tabs-mode tabs)
               (describe-vector (vector nil 'a "b" "b" (list "menu" 'c) nil 7 7.5))
               (buffer-string)))
           '(t nil))
   (with-temp-buffer
     (describe-vector [x x y]
                      (lambda (e)
                        (push (list e (eq standard-output (current-buffer)) (point)) calls)
                        (insert "<" (symbol-name e) ">")))
     (list (buffer-string) (nreverse calls)))
   (with-temp-buffer (describe-vector []) (buffer-string))
   (condition-case e (describe-vector '(1)) (error e))))"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK ((\"\\nC-a\t\ta\\nC-b .. C-c\tb\\nC-d\t\t(c)\\nC-f\t\t7\\nC-g\t\t7.5\\n\" \"\\nC-a             a\\nC-b .. C-c      b\\nC-d             (c)\\nC-f             7\\nC-g             7.5\\n\") (\"\\nC-@ .. C-a\t<x>\\nC-b\t\t<y>\\n\" ((x t 13) (y t 22))) \"\" (wrong-type-argument vector-or-char-table-p (1)))""#
        ]],
    );
}

/// A char-table is described over all characters, raw bytes last, and then its
/// default (src/keymap.c:3155-3165 and 3322-3329).
#[test]
fn oracle_describe_vector_char_table() {
    let form = r#"(let ((table (make-char-table 'probe)))
  (aset table ?a 'one)
  (set-char-table-range table '(?c . ?f) 'two)
  (set-char-table-range table '(#x4e00 . #x4e10) 'three)
  (set-char-table-range table '(#x3fff70 . #x3fff90) 'four)
  (list (with-temp-buffer (describe-vector table) (buffer-string))
        (progn (set-char-table-range table nil 'default)
               (with-temp-buffer (describe-vector table) (buffer-string)))))"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK (\"\\na\t\tone\\nc .. f\t\ttwo\\n一 .. 丐\tthree\\n����� .. �����\t\tfour\\n\\200 .. \\220\tfour\\n\" \"\\nC-@ .. `\tdefault\\na\t\tone\\nb\t\tdefault\\nc .. f\t\ttwo\\ng .. ䷿\t\tdefault\\n一 .. 丐\tthree\\n丑 .. �����\t\tdefault\\n����� .. �����\t\tfour\\n\\200 .. \\220\tfour\\n\\221 .. \\377\tdefault\\ndefault\t\tdefault\\n\")""#
        ]],
    );
}

/// A range of a char-table is the table's own: `describe-vector` and
/// `char-table-range` with a pair don't look at the parent, while a single
/// character does (src/chartab.c:320-366 and 589-606).
#[test]
fn oracle_char_table_ranges_leave_out_the_parent() {
    let form = r#"(let ((parent (make-char-table 'probe 'above))
      (table (make-char-table 'probe)))
  (aset parent ?a 'one)
  (set-char-table-parent table parent)
  (aset table ?b 'two)
  (list (with-temp-buffer (describe-vector table) (buffer-string))
        (mapcar (lambda (range) (char-table-range table range))
                '(?a ?b ?c (?a . ?c) (?b . ?c) (?c . ?d) nil))
        (progn (set-char-table-range table nil 'default)
               (mapcar (lambda (range) (char-table-range table range))
                       '(?a ?b (?a . ?c) (?b . ?c) nil)))
        (with-temp-buffer
          (describe-vector lisp-interaction-mode-syntax-table)
          (buffer-string))
        (with-temp-buffer
          (describe-vector emacs-lisp-mode-syntax-table)
          (buffer-string))))"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK (\"\\nb\t\ttwo\\n\" (one two above nil two nil nil) (default two default two default) \"\" \"\\n@\t\t(3)\\n\")""#
        ]],
    );
}

/// `help--describe-vector` leaves the column to DESCRIBER, puts the keys in the
/// help face, and compares the bindings of a range with the shadowing maps.
#[test]
fn oracle_help_describe_vector_shadowing() {
    let form = r#"(let ((map (make-keymap)) (shadow (make-sparse-keymap)) calls)
  (define-key map "a" 'one) (define-key map "b" 'one) (define-key map "c" 'one)
  (define-key map "d" 'two) (define-key map "e" 'undefined)
  (define-key map "f" '(menu-item "x" three :filter (lambda (d) (push d calls) 'filtered)))
  (define-key shadow "a" 'one) (define-key shadow "b" 'one) (define-key shadow "c" 'other)
  (define-key shadow "d" '(lambda () 1))
  (mapcar
   (lambda (args)
     (setq calls nil)
     (with-temp-buffer
       (help--describe-vector (nth 1 map) (nth 0 args)
                              (lambda (d) (push (eq standard-output (current-buffer)) calls)
                                (insert (format "\t%S\n" d)))
                              (nth 1 args) (nth 2 args) map (nth 3 args))
       (list (buffer-string) calls)))
   (list (list nil nil nil nil) (list [24] t nil nil)
         (list "\e" nil (list shadow) nil) (list nil t (list shadow) t))))"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK ((#(\"\\na .. c\tone\\nd\ttwo\\ne\tundefined\\n\" 1 2 (font-lock-face help-key-binding) 6 7 (font-lock-face help-key-binding) 12 13 (font-lock-face help-key-binding) 18 19 (font-lock-face help-key-binding)) (t t t)) (#(\"\\nC-x a .. C-x c\tone\\nC-x d\ttwo\\n\" 1 6 (font-lock-face help-key-binding) 10 15 (font-lock-face help-key-binding) 20 25 (font-lock-face help-key-binding)) (t t)) (#(\"\\nM-a .. M-c\tone\\nM-e\tundefined\\n\" 1 4 (font-lock-face help-key-binding) 8 11 (font-lock-face help-key-binding) 16 19 (font-lock-face help-key-binding)) (t t)) (#(\"\\na .. c\tone\\nd\ttwo  (currently shadowed)\\n\" 1 2 (font-lock-face help-key-binding) 6 7 (font-lock-face help-key-binding) 12 13 (font-lock-face help-key-binding)) (t t)))""#
        ]],
    );
}

/// Every integer has a description (src/keymap.c:2189-2310), and a list of
/// integers and symbols is an event description (src/keymap.c:2320-2323).
#[test]
fn oracle_key_descriptions_of_unusual_events() {
    let form = r#"(mapcar
 (lambda (key)
   (list (condition-case e (single-key-description key) (error e))
         (condition-case e (key-description (vector key)) (error e))))
 (list -1 #x10000061 #x3fffff #x400000 (ash 1 40) most-negative-fixnum
       '(control a) '(a b) '(a b control) '(nil f1) '(control . a) '(1 . 97) '(97 98)
       '(help-echo a) '(control é) '(control shift a) '(control ??) '((x)) 1.5 [1] ""))"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK ((\"A-C-H-M-S-s-\\377\" \"A-C-H-M-S-s-\\377\") (\"a\" \"a\") (\"\\377\" \"\\377\") (\"A-C-@\" \"A-C-@\") (\"C-@\" \"C-@\") (\"C-@\" \"C-@\") (\"C-a\" \"C-a\") ((error \"Two bases given in one event\") (error \"Two bases given in one event\")) ((error \"Two bases given in one event\") (error \"Two bases given in one event\")) (\"<f1>\" \"<f1>\") (\"<control>\" \"<control>\") (\"C-a..a\" \"C-a..a\") ((error \"Two bases given in one event\") (error \"Two bases given in one event\")) (\"<help-echo>\" \"<help-echo>\") (\"C-Ã\" \"C-Ã\") (\"C-S-a\" \"C-S-a\") (\"C-?\" \"C-?\") ((error \"KEY must be an integer, cons, symbol, or string\") (error \"KEY must be an integer, cons, symbol, or string\")) ((error \"KEY must be an integer, cons, symbol, or string\") (error \"KEY must be an integer, cons, symbol, or string\")) ((error \"KEY must be an integer, cons, symbol, or string\") (error \"KEY must be an integer, cons, symbol, or string\")) (\"\" \"\"))""#
        ]],
    );
}

/// `event-convert-list` accepts any object, takes modifier names after the base
/// too, and has two errors (src/keyboard.c:7829-7887).
#[test]
fn oracle_event_convert_list_bases_and_modifiers() {
    let form = r#"(mapcar
 (lambda (event) (condition-case e (event-convert-list event) (error e)))
 (list nil 5 'a '(a) '(control) '(control control) '(a control b) '(foo control bar)
       '(control . a) '(nil a) '(nil nil) '(shift ?a) '(control shift ?a) '(control ?A)
       '(control ??) '(control 64) '(control 32) '(control 200) '(control é) '(up ?a)
       '(meta 1.5) '(meta "a") '(double down mouse-1) '(click f1)
       '(control #x8000061) '(shift f1) '(control -1)))"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK (nil nil nil 97 control C-control (error \"Two bases given in one event\") (error \"Two bases given in one event\") control 97 nil 65 33554433 33554433 67108927 0 67108896 67109064 67109059 97 (error \"Invalid base event\") (error \"Invalid base event\") double-down-mouse-1 f1 201326689 S-f1 -1)""#
        ]],
    );
}

/// The walks through a keymap report an event that cannot be one when they get
/// there: a string with a message, any other object with an error
/// (src/keymap.c:1181-1185 and 1271-1274, src/xdisp.c:12719-12721).
#[test]
fn oracle_invalid_events_in_key_sequences() {
    let form = r#"(let ((run (lambda (f)
             (with-current-buffer (messages-buffer)
               (let ((inhibit-read-only t)) (erase-buffer)))
             (list (condition-case e (funcall f) (error e))
                   (with-current-buffer (messages-buffer) (buffer-string))))))
  (mapcar
   (lambda (key)
     (let ((map (make-sparse-keymap)))
       (define-key map "a" (make-sparse-keymap))
       (list key
             (funcall run (lambda () (define-key map key 'x)))
             map
             (funcall run (lambda () (lookup-key map key))))))
   (list ["C-c a" "b"] ["zz zz"] [?a "b"] [1.5] [?a 1.5] [?z 1.5] [(3 . 4)]
             [(3 . 4) ?a] [[1]] [(a b)] [(x (y))])))"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK (([\"C-c a\" \"b\"] (x \"\") (keymap (\"C-c a\" keymap (\"b\" . x)) (97 keymap)) (x \"\")) ([\"zz zz\"] (x \"\") (keymap (\"zz zz\" . x) (97 keymap)) (x \"\")) ([97 \"b\"] (x \"\") (keymap (97 keymap (\"b\" . x))) (x \"\")) ([1.5] ((wrong-type-argument stringp 1.5) \"\") (keymap (97 keymap)) ((wrong-type-argument stringp 1.5) \"\")) ([97 1.5] ((wrong-type-argument stringp 1.5) \"\") (keymap (97 keymap)) ((wrong-type-argument stringp 1.5) \"\")) ([122 1.5] ((wrong-type-argument stringp 1.5) \"\") (keymap (122 keymap) (97 keymap)) ((wrong-type-argument stringp 1.5) \"\")) ([(3 . 4)] (x \"\") (keymap #^[nil nil keymap #^^[3 0 nil nil nil x x nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil] #^^[1 0 #^^[2 0 #^^[3 0 nil nil nil x x nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil] nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil] nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil] nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil] (97 keymap)) (x \"\")) ([(3 . 4) 97] ((wrong-type-argument stringp (3 . 4)) \"\") (keymap (97 keymap)) (1 \"\")) ([[1]] ((wrong-type-argument stringp [1]) \"\") (keymap (97 keymap)) ((wrong-type-argument stringp [1]) \"\")) ([(a b)] ((error \"Two bases given in one event\") \"\") (keymap (97 keymap)) ((error \"Two bases given in one event\") \"\")) ([(x (y))] (x \"\") (keymap (x . x) (97 keymap)) (x \"\")))""#
        ]],
    );
}

/// Each scan asks `internal--syntax-propertize` for the position that GNU's
/// `SETUP_SYNTAX_TABLE` and `parse_sexp_propertize` ask for
/// (src/syntax.c:249-269 and 479-513), and asks again only at the end of the
/// propertized text.
#[test]
fn oracle_syntax_scans_ask_for_the_same_positions() {
    let form = r#"(let (calls)
  (require 'cl-lib)
  (cl-letf (((symbol-function 'internal--syntax-propertize)
             (lambda (pos)
               (push (list pos (point)) calls)
               (setq syntax-propertize--done (min (point-max) (+ pos STEP))))))
    (mapcar
     (lambda (scan)
       (with-temp-buffer
         (insert "ab (cd ef) gh \"ij\" kl  ")
         (setq-local parse-sexp-lookup-properties t)
         (goto-char (car scan))
         (setq calls nil)
         (setq-local syntax-propertize--done -1)
         (let ((value (condition-case e (eval (cadr scan) t) (error e))))
           (list (cadr scan) value (point) (nreverse calls)))))
     '((1 (forward-sexp 1)) (4 (forward-sexp 1)) (11 (forward-sexp -1)) (1 (scan-sexps 1 -1))
       (1 (scan-lists 1 1 0)) (1 (scan-lists 11 -1 0)) (1 (scan-lists -5 1 0))
       (1 (scan-lists 90 -1 0)) (1 (scan-lists 5 0 0)) (1 (scan-sexps 5 0))
       (5 (skip-syntax-backward "w")) (5 (skip-syntax-backward "w" 5)) (1 (skip-syntax-backward "w"))
       (1 (skip-syntax-forward "w")) (1 (skip-syntax-forward "w" 2)) (1 (skip-syntax-forward "w" 1))
       (1 (skip-syntax-forward "w ()\"")) (1 (skip-syntax-forward "w (" 7)) (24 (skip-syntax-forward "w"))
       (3 (forward-comment 1)) (4 (forward-comment -1)) (1 (forward-comment -1)) (3 (forward-comment 0))
       (1 (forward-word 1)) (4 (forward-word -1)) (1 (forward-word -1))))))"#;
    for (step, expect) in [
        (
            "0",
            expect_test::expect![[
                r#""OK (((forward-sexp 1) nil 3 ((2 1) (3 1) (4 1))) ((forward-sexp 1) nil 11 ((5 4) (6 4) (7 4) (8 4) (9 4) (10 4) (11 4) (12 4))) ((forward-sexp -1) nil 4 ((11 11))) ((scan-sexps 1 -1) nil 1 nil) ((scan-lists 1 1 0) 11 1 ((2 1) (3 1) (4 1) (5 1) (6 1) (7 1) (8 1) (9 1) (10 1) (11 1) (12 1))) ((scan-lists 11 -1 0) 4 1 ((11 1))) ((scan-lists -5 1 0) 11 1 ((2 1) (3 1) (4 1) (5 1) (6 1) (7 1) (8 1) (9 1) (10 1) (11 1) (12 1))) ((scan-lists 90 -1 0) 4 1 ((24 1))) ((scan-lists 5 0 0) 5 1 ((5 1))) ((scan-sexps 5 0) 5 1 ((5 1))) ((skip-syntax-backward \"w\") 0 5 ((5 5))) ((skip-syntax-backward \"w\" 5) 0 5 nil) ((skip-syntax-backward \"w\") 0 1 nil) ((skip-syntax-forward \"w\") 2 3 ((2 1) (3 1) (4 1))) ((skip-syntax-forward \"w\" 2) 1 2 ((2 1) (3 1))) ((skip-syntax-forward \"w\" 1) 0 1 nil) ((skip-syntax-forward \"w ()\\\"\") 23 24 ((2 1) (3 1) (4 1) (5 1) (6 1) (7 1) (8 1) (9 1) (10 1) (11 1) (12 1) (13 1) (14 1) (15 1) (16 1) (17 1) (18 1) (19 1) (20 1) (21 1) (22 1) (23 1) (24 1))) ((skip-syntax-forward \"w (\" 7) 6 7 ((2 1) (3 1) (4 1) (5 1) (6 1) (7 1) (8 1))) ((skip-syntax-forward \"w\") 0 24 nil) ((forward-comment 1) nil 4 ((4 3) (5 3) (6 3))) ((forward-comment -1) nil 3 ((4 4))) ((forward-comment -1) nil 1 nil) ((forward-comment 0) t 3 ((3 3))) ((forward-word 1) t 3 ((2 1) (3 1) (4 1))) ((forward-word -1) t 1 ((4 4))) ((forward-word -1) nil 1 nil))""#
            ]],
        ),
        (
            "3",
            expect_test::expect![[
                r#""OK (((forward-sexp 1) nil 3 ((2 1))) ((forward-sexp 1) nil 11 ((5 4) (9 4))) ((forward-sexp -1) nil 4 ((11 11))) ((scan-sexps 1 -1) nil 1 nil) ((scan-lists 1 1 0) 11 1 ((2 1) (6 1) (10 1))) ((scan-lists 11 -1 0) 4 1 ((11 1))) ((scan-lists -5 1 0) 11 1 ((2 1) (6 1) (10 1))) ((scan-lists 90 -1 0) 4 1 ((24 1))) ((scan-lists 5 0 0) 5 1 ((5 1))) ((scan-sexps 5 0) 5 1 ((5 1))) ((skip-syntax-backward \"w\") 0 5 ((5 5))) ((skip-syntax-backward \"w\" 5) 0 5 nil) ((skip-syntax-backward \"w\") 0 1 nil) ((skip-syntax-forward \"w\") 2 3 ((2 1))) ((skip-syntax-forward \"w\" 2) 1 2 ((2 1))) ((skip-syntax-forward \"w\" 1) 0 1 nil) ((skip-syntax-forward \"w ()\\\"\") 23 24 ((2 1) (6 1) (10 1) (14 1) (18 1) (22 1))) ((skip-syntax-forward \"w (\" 7) 6 7 ((2 1) (6 1))) ((skip-syntax-forward \"w\") 0 24 nil) ((forward-comment 1) nil 4 ((4 3))) ((forward-comment -1) nil 3 ((4 4))) ((forward-comment -1) nil 1 nil) ((forward-comment 0) t 3 ((3 3))) ((forward-word 1) t 3 ((2 1))) ((forward-word -1) t 1 ((4 4))) ((forward-word -1) nil 1 nil))""#
            ]],
        ),
    ] {
        assert_oracle_parity_expect(&form.replace("STEP", step), expect);
    }
}

/// The global map and the listing of all bindings, whose columns depend on the
/// widest key, agree with the build of GNU for the same window system.
#[test]
fn oracle_touch_screen_is_preloaded_as_in_gnu() {
    let form = r#"(list (featurep 'touch-screen)
  (lookup-key global-map [touchscreen-pinch])
  (with-temp-buffer
    (describe-buffer-bindings (current-buffer))
    (goto-char (point-min))
    (search-forward "move-beginning-of-line")
    (buffer-substring (line-beginning-position) (point))))"#;
    // The answer is not the same on all systems, so only the comparison counts.
    crate::common::assert_oracle_parity(form);
}

/// Forward `forward-comment`, `scan-lists`, `scan-sexps`, and
/// `parse-partial-sexp` honor `quit-flag` and apply lazy `syntax-table`
/// properties installed incrementally across chunks (`src/syntax.c:2499`,
/// `2683`, `3218`).
#[test]
fn oracle_syntax_scanners_incremental_propertize_and_quit() {
    let form = r#"(list
 ;; 1. Lazy syntax-table properties installed incrementally across chunks
 ;;    for comment delimiters and quoted string delimiters inside lists.
 (let ((chunk (apply #'concat (make-list 80 "aaaaaaaaa\n")))
       (tail (apply #'concat (make-list 200 "zzzzzzzzz\n"))))
   (list
    (with-temp-buffer
      (setq-local parse-sexp-lookup-properties t)
      (setq-local syntax-propertize-function
                  (lambda (s e)
                    (let ((case-fold-search nil))
                      (save-excursion
                        (goto-char s)
                        (while (re-search-forward "[AZ]" e t)
                          (put-text-property
                           (match-beginning 0) (match-end 0)
                           'syntax-table
                           (string-to-syntax (if (equal (match-string 0) "A") "< b" "> b"))))))))
      (insert "A" chunk chunk "Z\n" tail)
      (goto-char (point-min))
      (list (forward-comment 1) (point) (< syntax-propertize--done (point-max))))
    (with-temp-buffer
      (setq-local parse-sexp-lookup-properties t)
      (setq-local syntax-propertize-function
                  (lambda (s e)
                    (save-excursion
                      (goto-char s)
                      (while (re-search-forward "!" e t)
                        (put-text-property
                         (match-beginning 0) (match-end 0)
                         'syntax-table
                         (string-to-syntax "\""))))))
      (insert "(" chunk "!)!\n" chunk ")\n" tail)
      (list (scan-lists 1 1 0) (< syntax-propertize--done (point-max))))
    (with-temp-buffer
      (setq-local parse-sexp-lookup-properties t)
      (setq-local syntax-propertize-function
                  (lambda (s e)
                    (save-excursion
                      (goto-char s)
                      (while (re-search-forward "!" e t)
                        (put-text-property
                         (match-beginning 0) (match-end 0)
                         'syntax-table
                         (string-to-syntax "\""))))))
      (insert "(" chunk "!)!\n" chunk ")\n" tail)
      (list (scan-sexps 1 1) (< syntax-propertize--done (point-max))))))
 ;; 2. `quit-flag` interrupts all four scanners.
 (with-temp-buffer
   (insert "(foo bar)")
   (list
    (condition-case err (let ((quit-flag t) (inhibit-quit nil)) (goto-char 1) (forward-comment 1)) (quit (car err)))
    (condition-case err (let ((quit-flag t) (inhibit-quit nil)) (scan-lists 1 1 0)) (quit (car err)))
    (condition-case err (let ((quit-flag t) (inhibit-quit nil)) (scan-sexps 1 1)) (quit (car err)))
    (condition-case err (let ((quit-flag t) (inhibit-quit nil)) (parse-partial-sexp 1 5)) (quit (car err))))))"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[r#""OK (((t 1603 t) (1607 t) (1607 t)) (quit quit quit quit))""#]],
    );
}
