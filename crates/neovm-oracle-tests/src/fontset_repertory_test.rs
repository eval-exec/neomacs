//! Fontset query metadata remains separate from native rendering coverage.

use crate::common::assert_oracle_parity_expect;

/// GNU `check_fontset_name` (`src/fontset.c:1364-1391`): a nil fontset on a
/// non-GUI frame and an unknown fontset name both signal. In batch, `t` is the
/// default fontset and is the only way to name one.
#[test]
fn oracle_fontset_name_resolution_matches_check_fontset_name() {
    let form = r#"
(list
 (condition-case e (set-fontset-font nil 'han "DejaVu Serif")
   (error (error-message-string e)))
 (condition-case e (set-fontset-font "Nonexistent Font-12" 'han "DejaVu Serif")
   (error (error-message-string e))))
"#;
    let expected = expect_test::expect![[
        r#""OK (\"Can’t use fontsets in non-GUI frames\" \"Fontset ‘Nonexistent Font-12’ does not exist\")""#
    ]];
    assert_oracle_parity_expect(form, expected);
}

#[test]
fn oracle_fontset_family_only_registry_preserves_query_encoding() {
    let form = r#"
(let ((font-encoding-alist '(("-iso10646-1\\'" . unicode)))
      (family "Issue514 Family Only"))
  (set-fontset-font t '(#x80 . #x10ffff) nil)
  (set-fontset-font t nil nil)
  (let ((absent (font-spec :family family))
        (explicit (font-spec :family family :registry "iso10646-1")))
    (set-fontset-font t '(#x4e00 . #x9fff) absent)
    (let ((family-only (list (font-get absent :family)
                             (font-get absent :registry)
                             (fontset-font t #x4e2d)
                             (fontset-font t #x4e2d t))))
      (set-fontset-font t '(#x4e00 . #x9fff) explicit)
      (list family-only
            (list (font-get explicit :family)
                  (font-get explicit :registry)
                  (fontset-font t #x4e2d)
                  (fontset-font t #x4e2d t))))))
"#;
    let expected = expect_test::expect![[
        r#""OK ((Issue514\\ Family\\ Only nil nil nil) (Issue514\\ Family\\ Only iso10646-1 (\"Issue514 Family Only\" . \"iso10646-1\") nil))""#
    ]];
    assert_oracle_parity_expect(form, expected);
}

#[test]
fn oracle_fontset_encoding_and_repertory_have_distinct_query_roles() {
    let form = r#"
(let ((family "Issue514 Repertory")
      (repertory (make-char-table nil nil))
      (results nil))
  (aset repertory #x4e2d t)
  (set-fontset-font t '(#x80 . #x10ffff) nil)
  (set-fontset-font t nil nil)
  (dolist (encoding (list 'unicode
                         (cons 'ascii 'unicode)
                         (cons 'unicode 'ascii)
                         (cons 'unicode repertory)
                         (cons 'ascii repertory)))
    (let ((font-encoding-alist
           (list (cons "\\`Issue514 Repertory-\\'" encoding))))
      (set-fontset-font t '(#x4e00 . #x9fff) (font-spec :family family))
      (setq results
            (cons (list (fontset-font t #x4e2d)
                        (fontset-font t #x65e5)
                        (fontset-font t #x4e2d t))
                  results))))
  (nreverse results))
"#;
    let expected = expect_test::expect![[
        r#""OK (((\"Issue514 Repertory\") (\"Issue514 Repertory\") nil) (nil nil nil) ((\"Issue514 Repertory\") (\"Issue514 Repertory\") nil) ((\"Issue514 Repertory\") (\"Issue514 Repertory\") nil) (nil nil nil))""#
    ]];
    assert_oracle_parity_expect(form, expected);
}

#[test]
fn oracle_fontset_range_script_and_charset_targets_preserve_metadata() {
    let form = r#"
(let ((font-encoding-alist '(("-iso10646-1\\'" . unicode)))
      (results nil))
  (dolist (target (list '(#x4e00 . #x4eff) 'han 'japanese-jisx0208))
    (set-fontset-font t '(#x80 . #x10ffff) nil)
    (set-fontset-font t nil nil)
    (set-fontset-font t target
                      (font-spec :family "Issue514 Target" :registry "iso10646-1"))
    (setq results
          (cons (list target
                      (fontset-font t #x4e2d)
                      (fontset-font t #x65e5)
                      (fontset-font t #x1f600))
                results)))
  (nreverse results))
"#;
    let expected = expect_test::expect![[
        r#""OK (((19968 . 20223) (\"Issue514 Target\" . \"iso10646-1\") nil nil) (han (\"Issue514 Target\" . \"iso10646-1\") (\"Issue514 Target\" . \"iso10646-1\") nil) (japanese-jisx0208 (\"Issue514 Target\" . \"iso10646-1\") (\"Issue514 Target\" . \"iso10646-1\") nil))""#
    ]];
    assert_oracle_parity_expect(form, expected);
}

/// Script and charset targets expand to many disjoint ranges that one
/// `set-fontset-font` call updates together; `append`, `prepend` and
/// `overwrite` keep GNU's per-range `fontset_add` order next to the existing
/// range and fallback entries.
#[test]
fn oracle_fontset_multi_range_targets_keep_add_mode_order() {
    let form = r#"
(let ((font-encoding-alist '(("-iso10646-1\\'" . unicode))))
  (set-fontset-font t '(#x80 . #x10ffff)
                    (font-spec :family "PR808 Base" :registry "iso10646-1"))
  (set-fontset-font t nil (font-spec :family "PR808 Fallback" :registry "iso10646-1"))
  (set-fontset-font t 'han (font-spec :family "PR808 Han" :registry "iso10646-1")
                    nil 'append)
  (set-fontset-font t 'japanese-jisx0208
                    (font-spec :family "PR808 JIS" :registry "iso10646-1")
                    nil 'prepend)
  (set-fontset-font t 'kana (font-spec :family "PR808 Kana" :registry "iso10646-1"))
  (mapcar (lambda (ch) (cons ch (mapcar #'car (fontset-font t ch t))))
          (list #x4e2d #x65e5 #x3042 #x30a2 #x2460 #x2015 #x20000 #x1f600)))
"#;
    let expected = expect_test::expect![[
        r#""OK ((20013 \"PR808 JIS\" \"PR808 Base\" \"PR808 Han\" \"PR808 Fallback\") (26085 \"PR808 JIS\" \"PR808 Base\" \"PR808 Han\" \"PR808 Fallback\") (12354 \"PR808 Kana\" \"PR808 Fallback\") (12450 \"PR808 Kana\" \"PR808 Fallback\") (9312 \"PR808 Base\" \"PR808 Fallback\") (8213 \"PR808 Base\" \"PR808 Fallback\") (131072 \"PR808 Base\" \"PR808 Han\" \"PR808 Fallback\") (128512 \"PR808 Base\" \"PR808 Fallback\"))""#
    ]];
    assert_oracle_parity_expect(form, expected);
}

/// GNU `font_parse_fcname` (`src/font.c:1866-1906`) parses integer `:size=13`
/// and `:pixelsize=13` as pixel fixnum `13`, whereas `-13` is point float `13.0`.
#[test]
fn oracle_font_fcname_size_keyval_matches_gnu() {
    let form = r#"
(list
 (font-get (font-spec :name "Monospace:size=13") :size)
 (font-get (font-spec :name "Monospace:pixelsize=13") :size)
 (font-get (font-spec :name "Monospace-13") :size))
"#;
    let expected = expect_test::expect![[r#""OK (13 13 13.0)""#]];
    assert_oracle_parity_expect(form, expected);
}

/// GNU `Ffontset_font` (`src/fontset.c:2038-2080`) + `fontset_ref`
/// (`src/fontset.c:300-311`): a base fontset inherits `fontset-default`'s
/// character-specific slot when it has none of its own, walks its fallback,
/// and continues into `fontset-default`; `nil` (`ExplicitNone`) aborts and
/// returns `nil`.
#[test]
fn oracle_fontset_font_non_default_base_inherits_and_appends_default() {
    let form = r#"
(let ((font-encoding-alist '(("-iso10646-1\\'" . unicode))))
  (set-fontset-font t '(#x0e00 . #x0e7f)
                    (font-spec :family "Default Thai" :registry "iso10646-1"))
  (set-fontset-font t nil
                    (font-spec :family "Default Fallback" :registry "iso10646-1"))
  (let ((fs1 (create-fontset-from-fontset-spec
              "-*-test1-*-*-*-*-13-*-*-*-*-*-fontset-issue1483a"))
        (fs2 (create-fontset-from-fontset-spec
              "-*-test2-*-*-*-*-13-*-*-*-*-*-fontset-issue1483b"))
        (fs3 (create-fontset-from-fontset-spec
              "-*-test3-*-*-*-*-13-*-*-*-*-*-fontset-issue1483c")))
    (set-fontset-font fs1 nil
                      (font-spec :family "Base1 Fallback" :registry "iso10646-1"))
    (set-fontset-font fs2 '(#x0e00 . #x0e7f)
                      (font-spec :family "Base2 Thai" :registry "iso10646-1"))
    (set-fontset-font fs2 nil
                      (font-spec :family "Base2 Fallback" :registry "iso10646-1"))
    (set-fontset-font fs3 '(#x0e00 . #x0e7f)
                      (font-spec :family "Base3 Thai" :registry "iso10646-1"))
    (set-fontset-font fs3 '(#x0e00 . #x0e7f) nil nil 'append)
    (list
     (list 'case1 (fontset-font fs1 #x0e2a) (fontset-font fs1 #x0e2a t))
     (list 'case2 (fontset-font fs2 #x0e2a) (fontset-font fs2 #x0e2a t))
     (list 'case3 (fontset-font fs3 #x0e2a) (fontset-font fs3 #x0e2a t)))))
"#;
    let expected = expect_test::expect![[
        r#""OK ((case1 (\"Default Thai\" . \"iso10646-1\") ((\"Default Thai\" . \"iso10646-1\") (\"Base1 Fallback\" . \"iso10646-1\") (\"Default Thai\" . \"iso10646-1\") (\"Default Fallback\" . \"iso10646-1\"))) (case2 (\"Base2 Thai\" . \"iso10646-1\") ((\"Base2 Thai\" . \"iso10646-1\") (\"Base2 Fallback\" . \"iso10646-1\") (\"Default Thai\" . \"iso10646-1\") (\"Default Fallback\" . \"iso10646-1\"))) (case3 (\"Base3 Thai\" . \"iso10646-1\") nil))""#
    ]];
    assert_oracle_parity_expect(form, expected);
}
