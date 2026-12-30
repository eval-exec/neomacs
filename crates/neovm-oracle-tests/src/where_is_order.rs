//! Oracle parity tests for `where-is-internal`: the order in which GNU goes
//! through the keymaps, how it compares a binding with the definition, and what
//! it does with keymaps that are not well formed (src/keymap.c:2497-2830).

use crate::common::assert_oracle_parity_expect;

/// `(wi DEFINITION KEYMAPS)` gives the answer of each mode: every key, FIRSTONLY
/// t and `non-ascii`, NOINDIRECT without and with FIRSTONLY, and NO-REMAP.
const WI: &str = r#"(defun wi (definition keymaps)
    (mapcar (lambda (rest)
              (condition-case err
                  (apply #'where-is-internal definition keymaps rest)
                (error err)))
            '(nil (t) (non-ascii) (nil t) (t t) (nil nil t) (t nil t))))"#;

fn assert_where_is(body: &str, expected: expect_test::Expect) {
    assert_oracle_parity_expect(&format!("(progn {WI} {body})"), expected);
}

/// GNU `map_keymap` goes into an embedded keymap where it finds it.
#[test]
fn oracle_where_is_bindings_after_an_embedded_keymap_come_after_its_bindings() {
    assert_where_is(
        r#"(let ((inner '(keymap (98 . foo) (97 . foo))) (p1 '(keymap (122 . foo))) (p2 '(keymap (121 . foo))))
             (list (wi 'foo (list (list 'keymap '(120 . foo) inner '(121 . foo))))
                   (wi 'foo (list (list 'keymap inner '(121 . foo) '(97 . bar))))
                   (wi 'foo (list (list 'keymap '(97 . bar) inner '(98 . bar))))
                   (wi 'foo (list (list 'keymap (cons 114 p2) (list 'keymap (cons 113 p1)) (cons 115 p2))))))"#,
        expect_test::expect![[
            r#""OK ((([120] [98] [97] [121]) [120] [120] ([120] [98] [97] [121]) [120] ([120] [98] [97] [121]) [120]) (([98] [97] [121]) [98] [98] ([98] [97] [121]) [98] ([98] [97] [121]) [98]) (([98]) [98] [98] ([98]) [98] ([98]) [98]) (([114 121] [113 122] [115 121]) [114 121] [114 121] ([114 121] [113 122] [115 121]) [114 121] ([114 121] [113 122] [115 121]) [114 121]))""#
        ]],
    );
}

#[test]
fn oracle_where_is_full_keymaps_vectors_and_ranges() {
    assert_where_is(
        r#"(let ((m (make-keymap)) (sub '(keymap (120 . foo))))
             (set-char-table-range (nth 1 m) '(200 . 300) 'foo)
             (set-char-table-range (nth 1 m) 500 'foo)
             (define-key m "b" 'foo) (define-key m [f5] 'foo) (define-key m "\C-b" 'foo)
             (list (wi 'foo (list m))
                   (progn (set-char-table-range (nth 1 m) '(400 . 410) sub) (wi 'foo (list m)))
                   (wi 'foo (list (list 'keymap (vector 'foo nil 'foo t (list 'menu-item "x" 'foo)) '(f7 . foo))))
                   (wi nil (list (list 'keymap (vector nil 'foo nil))))))"#,
        expect_test::expect![[
            r#""OK ((([2] [98] [(200 . 300)] [500] [f5]) [2] [2] ([2] [98] [(200 . 300)] [500] [f5]) [2] ([2] [98] [(200 . 300)] [500] [f5]) [2]) (([2] [98] [(200 . 300)] [500] [f5] [(400 . 410) 120]) [2] [2] ([2] [98] [(200 . 300)] [500] [f5] [(400 . 410) 120]) [2] ([2] [98] [(200 . 300)] [500] [f5] [(400 . 410) 120]) [2]) (([0] [2] [4] [f7]) [0] [0] ([0] [2] [f7]) [0] ([0] [2] [4] [f7]) [0]) (([0] [2]) [0] [0] ([0] [2]) [0] ([0] [2]) [0]))""#
        ]],
    );
}

/// `accessible-keymaps` and `where-is-internal` read `meta-prefix-char`, and nil means no key is one.
#[test]
fn oracle_where_is_meta_prefix_char() {
    assert_where_is(
        r#"(let ((m (make-sparse-keymap)) (s (make-sparse-keymap)))
             (define-key s "x" 'foo) (define-key s [f6] 'foo) (define-key s "z" '(keymap (49 . foo)))
             (define-key m "\e" s) (define-key m "\C-c" s) (define-key m "\e\e" '(keymap (50 . foo)))
             (mapcar (lambda (char)
                       (let ((meta-prefix-char char))
                         (list (mapcar #'car (accessible-keymaps m))
                               (mapcar #'car (accessible-keymaps m "\e"))
                               (wi 'foo (list m)))))
                     '(27 ?\C-c nil)))"#,
        expect_test::expect![[
            r#""OK ((([] [3] [27] [134217850] [134217755] [3 27] [3 122]) ([27] [27 27] [27 122]) (([3 f6] [3 120] [27 f6] [134217848] [134217850 49] [134217755 50] [3 134217778] [3 122 49]) [3 120] [3 f6] ([3 f6] [3 120] [27 f6] [134217848] [134217850 49] [134217755 50] [3 134217778] [3 122 49]) [3 120] ([3 f6] [3 120] [27 f6] [134217848] [134217850 49] [134217755 50] [3 134217778] [3 122 49]) [3 120])) (([] [3] [134217850] [134217755] [27] [27 27] [27 122]) ([27] [27 27] [27 122]) (([3 f6] [134217848] [134217850 49] [134217755 50] [27 f6] [27 120] [27 27 50] [27 122 49]) [134217848] [3 f6] ([3 f6] [134217848] [134217850 49] [134217755 50] [27 f6] [27 120] [27 27 50] [27 122 49]) [134217848] ([3 f6] [134217848] [134217850 49] [134217755 50] [27 f6] [27 120] [27 27 50] [27 122 49]) [134217848])) (([] [3] [27] [3 27] [3 122] [27 27] [27 122]) ([27] [27 27] [27 122]) (([3 f6] [3 120] [27 f6] [27 120] [3 27 50] [3 122 49] [27 27 50] [27 122 49]) [3 120] [3 f6] ([3 f6] [3 120] [27 f6] [27 120] [3 27 50] [3 122 49] [27 27 50] [27 122 49]) [3 120] ([3 f6] [3 120] [27 f6] [27 120] [3 27 50] [3 122 49] [27 27 50] [27 122 49]) [3 120])))""#
        ]],
    );
}

/// With FIRSTONLY t GNU looks in a hash table with the test `eql`.
#[test]
fn oracle_where_is_definitions_are_compared_with_eq_and_lists_with_equal() {
    assert_where_is(
        r#"(let* ((s (make-sparse-keymap)) (l (list 'lambda () 1)) (str (copy-sequence "mac")) (v (vector 1 2))
                  (m (list 'keymap (cons 97 s) (cons 98 l) (cons 99 str) (cons 100 v) '(101 . 1.5)
                           (cons 102 (expt 2 70)) '(103 . forward-char)
                           (cons 104 (symbol-function 'forward-char)))))
             (mapcar (lambda (definition) (wi definition (list m)))
                     (list s l str v (list 'lambda () 1) (copy-sequence "mac") (vector 1 2)
                           (/ 3.0 2) (expt 2 70) (make-sparse-keymap)
                           'forward-char (symbol-function 'forward-char))))"#,
        expect_test::expect![[
            r#""OK ((([97]) [97] [97] ([97]) [97] ([97]) [97]) (([98]) [98] [98] ([98]) [98] ([98]) [98]) (([99]) [99] [99] ([99]) [99] ([99]) [99]) (([100]) [100] [100] ([100]) [100] ([100]) [100]) (([98]) nil [98] ([98]) [98] ([98]) nil) (nil nil nil nil nil nil nil) (nil nil nil nil nil nil nil) (nil [101] nil nil nil nil [101]) (nil [102] nil nil nil nil [102]) (([97]) nil [97] ([97]) [97] ([97]) nil) (([103]) [103] [103] ([103]) [103] ([103]) [103]) (([104]) [104] [104] ([104]) [104] ([104]) [104]))""#
        ]],
    );
}

#[test]
fn oracle_where_is_strings_of_a_menu_become_any_string() {
    assert_where_is(
        r#"(let ((m '(keymap (menu-bar keymap ("one" . foo) ("two" . foo) (three . foo)) (97 . foo)))
                 (n '(keymap (27 keymap ("str" . foo) (97 . foo) (134217825 . foo) ((97 . 99) . foo)))))
             (list (wi 'foo (list m)) (wi 'foo (list n))
                   (where-is-internal 'foo (list '(keymap ("one" . foo) ("two" . foo)))) m))"#,
        expect_test::expect![[
            r#""OK ((([97] [menu-bar \"(any string)\"] [menu-bar three]) [97] [97] ([97] [menu-bar \"(any string)\"] [menu-bar three]) [97] ([97] [menu-bar \"(any string)\"] [menu-bar three]) [97]) (([27 \"(any string)\"] [134217825] [27 (97 . 99)]) [134217825] [27 \"(any string)\"] ([27 \"(any string)\"] [134217825] [27 (97 . 99)]) [134217825] ([27 \"(any string)\"] [134217825] [27 (97 . 99)]) [134217825]) ([\"(any string)\"]) (keymap (menu-bar keymap (\"one\" . foo) (\"two\" . foo) (three . foo)) (97 . foo)))""#
        ]],
    );
}

#[test]
fn oracle_where_is_menus_and_mouse_areas_are_skipped() {
    assert_where_is(
        r#"(let ((m (make-sparse-keymap)))
             (dolist (event '(double-down-mouse-1 triple-drag-mouse-2 C-double-mouse-3 M-S-down-mouse-1
                              up-mouse-1 mouse-6 mouse-11 double-wheel-up s-tab-bar C-mode-line right-fringe
                              down-menu-bar drag-header-line A-H-tab-line))
               (define-key m (vector event ?z) 'foo)
               (define-key m (vector ?a event ?z) 'bar))
             (list (wi 'foo (list m)) (wi 'bar (list m))
                   (let ((r (list 'keymap)))
                     (dolist (event '(double-down-mouse-1 triple-drag-mouse-2 up-mouse-1 mouse-6 right-fringe))
                       (let ((one (make-sparse-keymap)))
                         (define-key one (vector event ?z) 'foo)
                         (push (cons event (where-is-internal 'foo (list one) t)) r)))
                     (nreverse r))))"#,
        expect_test::expect![[
            r#""OK ((([A-H-tab-line 122] [drag-header-line 122] [down-menu-bar 122] [right-fringe 122] [C-mode-line 122] [s-tab-bar 122] [double-wheel-up 122] [mouse-11 122] [mouse-6 122] [up-mouse-1 122] [M-S-down-mouse-1 122] [C-double-mouse-3 122] [triple-drag-mouse-2 122] [double-down-mouse-1 122]) [right-fringe 122] [A-H-tab-line 122] ([A-H-tab-line 122] [drag-header-line 122] [down-menu-bar 122] [right-fringe 122] [C-mode-line 122] [s-tab-bar 122] [double-wheel-up 122] [mouse-11 122] [mouse-6 122] [up-mouse-1 122] [M-S-down-mouse-1 122] [C-double-mouse-3 122] [triple-drag-mouse-2 122] [double-down-mouse-1 122]) [right-fringe 122] ([A-H-tab-line 122] [drag-header-line 122] [down-menu-bar 122] [right-fringe 122] [C-mode-line 122] [s-tab-bar 122] [double-wheel-up 122] [mouse-11 122] [mouse-6 122] [up-mouse-1 122] [M-S-down-mouse-1 122] [C-double-mouse-3 122] [triple-drag-mouse-2 122] [double-down-mouse-1 122]) [right-fringe 122]) (([97 A-H-tab-line 122] [97 drag-header-line 122] [97 down-menu-bar 122] [97 right-fringe 122] [97 C-mode-line 122] [97 s-tab-bar 122] [97 double-wheel-up 122] [97 mouse-11 122] [97 mouse-6 122] [97 up-mouse-1 122] [97 M-S-down-mouse-1 122] [97 C-double-mouse-3 122] [97 triple-drag-mouse-2 122] [97 double-down-mouse-1 122]) [97 A-H-tab-line 122] [97 A-H-tab-line 122] ([97 A-H-tab-line 122] [97 drag-header-line 122] [97 down-menu-bar 122] [97 right-fringe 122] [97 C-mode-line 122] [97 s-tab-bar 122] [97 double-wheel-up 122] [97 mouse-11 122] [97 mouse-6 122] [97 up-mouse-1 122] [97 M-S-down-mouse-1 122] [97 C-double-mouse-3 122] [97 triple-drag-mouse-2 122] [97 double-down-mouse-1 122]) [97 A-H-tab-line 122] ([97 A-H-tab-line 122] [97 drag-header-line 122] [97 down-menu-bar 122] [97 right-fringe 122] [97 C-mode-line 122] [97 s-tab-bar 122] [97 double-wheel-up 122] [97 mouse-11 122] [97 mouse-6 122] [97 up-mouse-1 122] [97 M-S-down-mouse-1 122] [97 C-double-mouse-3 122] [97 triple-drag-mouse-2 122] [97 double-down-mouse-1 122]) [97 A-H-tab-line 122]) (keymap (double-down-mouse-1) (triple-drag-mouse-2) (up-mouse-1) (mouse-6 . [mouse-6 122]) (right-fringe . [right-fringe 122])))""#
        ]],
    );
}

#[test]
fn oracle_where_is_the_keymap_argument() {
    assert_where_is(
        r#"(progn
             (fset 'wi-map '(keymap (97 . foo)))
             (autoload 'wi-stuck "/nonexistent-where-is" nil nil 'keymap)
             (mapcar (lambda (maps) (wi 'foo maps))
                     '(wi-map (wi-map) ((keymap (98 . foo)) wi-map) ((keymap (97 . foo)) . 5)
                       (1 2) ((keymap (97 . foo)) 5) 5 t "x" (keymap . 5) wi-stuck (wi-stuck))))"#,
        expect_test::expect![[
            r#""OK ((([97]) [97] [97] ([97]) [97] ([97]) [97]) (([97]) [97] [97] ([97]) [97] ([97]) [97]) (([98] [97]) [98] [98] ([98] [97]) [98] ([98] [97]) [98]) (([97]) [97] [97] ([97]) [97] ([97]) [97]) ((wrong-type-argument keymapp (1 2)) (wrong-type-argument keymapp (1 2)) (wrong-type-argument keymapp (1 2)) (wrong-type-argument keymapp (1 2)) (wrong-type-argument keymapp (1 2)) (wrong-type-argument keymapp (1 2)) (wrong-type-argument keymapp (1 2))) ((wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5)) ((wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5) (wrong-type-argument keymapp 5)) ((wrong-type-argument keymapp t) (wrong-type-argument keymapp t) (wrong-type-argument keymapp t) (wrong-type-argument keymapp t) (wrong-type-argument keymapp t) (wrong-type-argument keymapp t) (wrong-type-argument keymapp t)) ((wrong-type-argument keymapp \"x\") (wrong-type-argument keymapp \"x\") (wrong-type-argument keymapp \"x\") (wrong-type-argument keymapp \"x\") (wrong-type-argument keymapp \"x\") (wrong-type-argument keymapp \"x\") (wrong-type-argument keymapp \"x\")) (nil nil nil nil nil nil nil) ((file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\")) ((file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\")))""#
        ]],
    );
}

/// A tail that is not loaded ends the keymap, and an element that is not loaded is an error.
#[test]
fn oracle_where_is_a_keymap_that_is_not_loaded() {
    assert_where_is(
        r#"(progn
             (autoload 'wi-stuck "/nonexistent-where-is" nil nil 'keymap)
             (mapcar (lambda (map) (list (wi 'foo (list map)) (wi '(lambda ()) (list map))
                                         (condition-case err (mapcar #'car (accessible-keymaps map)) (error err))))
                     (list '(keymap (120 . foo) (remap) keymap wi-stuck)
                           '(keymap (120 . foo) (remap) . wi-stuck)
                           '(keymap (120 . foo) (112 . wi-stuck))
                           '(keymap (120 . foo) wi-stuck)
                           '(keymap (120 . foo) . wi-stuck)
                           '(keymap (remap . wi-stuck) (120 . foo))
                           '(keymap (120 . foo) (remap . ignore) . wi-stuck))))"#,
        expect_test::expect![[
            r#""OK ((((wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck)) ((wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck)) (wrong-type-argument keymapp wi-stuck)) (((file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\")) (nil nil nil nil nil nil nil) ([])) ((([120]) [120] [120] ([120]) [120] ([120]) [120]) (nil nil nil nil nil nil nil) ([] [112])) (((file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\")) ((wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck) (wrong-type-argument keymapp wi-stuck)) (wrong-type-argument keymapp wi-stuck)) (((file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\")) (nil nil nil nil nil nil nil) ([])) (((file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\") (file-missing \"Cannot open load file\" \"No such file or directory\" \"/nonexistent-where-is\")) (nil nil nil nil nil nil nil) ([] [remap])) ((([120]) [120] [120] ([120]) [120] ([120]) [120]) (nil nil nil nil nil nil nil) ([])))""#
        ]],
    );
}

#[test]
fn oracle_where_is_remapped_commands() {
    assert_where_is(
        r#"(let ((m (make-sparse-keymap)) (g (make-sparse-keymap)))
             (define-key m [remap foo] 'bar) (define-key g "a" 'foo) (define-key g "b" 'bar)
             (define-key g "\C-c" 'foo) (define-key m [remap baz] 'bar) (define-key g "z" 'baz) (define-key m "y" 'baz)
             (list (mapcar (lambda (command) (wi command (list m g))) '(foo bar baz))
                   (progn (define-key m [remap bar] 'qux)
                          (mapcar (lambda (command) (wi command (list m g))) '(foo bar baz qux)))
                   (progn (define-key m "\C-c" 'other) (wi 'qux (list m g)))))"#,
        expect_test::expect![[
            r#""OK (((([98] [3] [97] [121] [122]) [98] [98] ([98] [3] [97] [121] [122]) [98] ([3] [97]) [3]) (([98] [3] [97] [121] [122]) [98] [98] ([98] [3] [97] [121] [122]) [98] ([remap baz] [remap foo] [98]) [98]) (([98] [3] [97] [121] [122]) [98] [98] ([98] [3] [97] [121] [122]) [98] ([121] [122]) [121])) ((([98] [3] [97] [121] [122]) [98] [98] ([98] [3] [97] [121] [122]) [98] ([3] [97]) [3]) (([remap baz] [remap foo] [98]) [98] [remap baz] ([remap baz] [remap foo] [98]) [98] ([remap baz] [remap foo] [98]) [98]) (([98] [3] [97] [121] [122]) [98] [98] ([98] [3] [97] [121] [122]) [98] ([121] [122]) [121]) (([remap baz] [remap foo] [98]) [98] [remap baz] ([remap baz] [remap foo] [98]) [98] ([remap bar]) [remap bar])) (([remap baz] [remap foo] [98]) [98] [remap baz] ([remap baz] [remap foo] [98]) [98] ([remap bar]) [remap bar]))""#
        ]],
    );
}

#[test]
fn oracle_where_is_firstonly_and_the_preferred_modifier() {
    assert_where_is(
        r#"(let ((m (make-sparse-keymap)))
             (dolist (key '("\C-x\C-f" [?\M-x] [?\A-x] [?\s-x] [f1] [?\H-a ?b] [?\C-%]))
               (define-key m key 'foo))
             (put 'wi-signal 'non-key-event t) (define-key m [wi-signal] 'foo)
             (mapcar (lambda (modifier)
                       (let ((where-is-preferred-modifier modifier)) (wi 'foo (list m))))
                     '(nil control meta alt super hyper shift bogus)))"#,
        expect_test::expect![[
            r#""OK ((([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848] [wi-signal] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848]) (([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [67108901] [wi-signal] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [67108901] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [67108901]) (([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848] [wi-signal] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848]) (([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [4194424] [wi-signal] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [4194424] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [4194424]) (([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [8388728] [wi-signal] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [8388728] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [8388728]) (([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [16777313 98] [wi-signal] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [16777313 98] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [16777313 98]) (([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848] [wi-signal] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848]) (([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848] [wi-signal] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848] ([67108901] [f1] [8388728] [4194424] [16777313 98] [134217848] [24 6]) [134217848]))""#
        ]],
    );
}

#[test]
fn oracle_where_is_cycles_and_parents() {
    assert_where_is(
        r#"(let ((m (make-sparse-keymap)) (s (make-sparse-keymap)) (c (make-sparse-keymap)) (p (make-sparse-keymap)))
             (define-key m "a" s) (define-key s "b" m) (define-key s "c" s) (define-key s "d" 'foo) (define-key m "e" s)
             (define-key p "a" 'foo) (define-key p "x" p) (set-keymap-parent c p)
             (define-key c "a" 'foo) (define-key c "b" 'foo) (define-key c "x" p)
             (list (mapcar #'car (accessible-keymaps m)) (wi 'foo (list m))
                   (mapcar #'car (accessible-keymaps c)) (wi 'foo (list c))
                   (progn (define-key c "a" nil) (wi 'foo (list c)))
                   (progn (define-key c "a" 'undefined) (wi 'foo (list c)))))"#,
        expect_test::expect![[
            r#""OK (([] [101] [97]) (([101 100] [97 100]) [101 100] [101 100] ([101 100] [97 100]) [101 100] ([101 100] [97 100]) [101 100]) ([] [120] [120]) (([98] [97] [120 97]) [98] [98] ([98] [97] [120 97]) [98] ([98] [97] [120 97]) [98]) (([98] [120 97]) [98] [98] ([98] [120 97]) [98] ([98] [120 97]) [98]) (([98] [120 97]) [98] [98] ([98] [120 97]) [98] ([98] [120 97]) [98]))""#
        ]],
    );
}
