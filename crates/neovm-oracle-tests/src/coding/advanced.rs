//! Advanced oracle parity tests for coding system primitives:
//! coding-system-p, check-coding-system, base/eol-type, aliases,
//! plist/put, priority-list, encode/decode roundtrips, and
//! cross-coding-system comparisons.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

use crate::common::{assert_err_kind, assert_ok_eq, assert_oracle_parity, eval_oracle_and_neovm};

// ---------------------------------------------------------------------------
// coding-system-p for various coding systems
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_coding_advanced_system_p_various() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (coding-system-p 'utf-8)
  (coding-system-p 'utf-8-unix)
  (coding-system-p 'utf-8-dos)
  (coding-system-p 'utf-8-mac)
  (coding-system-p 'latin-1)
  (coding-system-p 'iso-8859-1)
  (coding-system-p 'raw-text)
  (coding-system-p 'undecided)
  (coding-system-p 'no-conversion)
  (coding-system-p 'nonexistent-coding-system-xyz)
  (coding-system-p nil)
  (coding-system-p 42)
  (coding-system-p "utf-8"))"#;
    let expect = expect_test::expect![[r#""OK (t t t t t t t t t nil t nil nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// check-coding-system success and error cases
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_coding_advanced_check_coding_system() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Successful checks return the coding system symbol
    let form = r#"(list
  (check-coding-system 'utf-8)
  (check-coding-system 'utf-8-unix)
  (check-coding-system 'latin-1)
  (check-coding-system 'raw-text)
  (check-coding-system 'no-conversion)
  (check-coding-system nil))"#;
    let expect =
        expect_test::expect![[r#""OK (utf-8 utf-8-unix latin-1 raw-text no-conversion nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_coding_advanced_check_coding_system_errors() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""ERR (coding-system-error nonexistent-coding-xyz)""#]];
    let (oracle_bad, neovm_bad) = crate::common::eval_oracle_and_neovm_expect(
        "(check-coding-system 'nonexistent-coding-xyz)",
        expect,
    );
    assert_err_kind(&oracle_bad, &neovm_bad, "coding-system-error");

    let expect = expect_test::expect![[r#""ERR (wrong-type-argument symbolp 42)""#]];
    let (oracle_type, neovm_type) =
        crate::common::eval_oracle_and_neovm_expect("(check-coding-system 42)", expect);
    assert_err_kind(&oracle_type, &neovm_type, "wrong-type-argument");
}

// ---------------------------------------------------------------------------
// coding-system-base and coding-system-eol-type
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_coding_advanced_base_and_eol() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  ;; Base extraction
  (coding-system-base 'utf-8-unix)
  (coding-system-base 'utf-8-dos)
  (coding-system-base 'utf-8-mac)
  (coding-system-base 'utf-8)
  (coding-system-base 'latin-1-unix)
  ;; EOL type: 0=unix, 1=dos, 2=mac, or vector for auto-detect
  (coding-system-eol-type 'utf-8-unix)
  (coding-system-eol-type 'utf-8-dos)
  (coding-system-eol-type 'utf-8-mac)
  ;; Base coding system returns a vector of eol variants
  (vectorp (coding-system-eol-type 'utf-8)))"#;
    let expect = expect_test::expect![[r#""OK (utf-8 utf-8 utf-8 utf-8 iso-latin-1 0 1 2 t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// coding-system-aliases
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_coding_advanced_aliases() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Aliases should be a list containing the coding system itself
    let form = r#"(let ((aliases (coding-system-aliases 'utf-8)))
  (list
   (listp aliases)
   ;; utf-8 should be in its own alias list
   (if (memq 'utf-8 aliases) t nil)
   ;; All aliases should be valid coding systems
   (let ((all-valid t))
     (dolist (a aliases)
       (unless (coding-system-p a)
         (setq all-valid nil)))
     all-valid)
   ;; latin-1 aliases
   (let ((l1-aliases (coding-system-aliases 'latin-1)))
     (if (memq 'latin-1 l1-aliases) t nil))))"#;
    let expect = expect_test::expect![[r#""OK (t t t t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// coding-system-plist / coding-system-put roundtrip
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_coding_advanced_plist_put() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Read plist properties and modify with put
    let form = r#"(let ((plist (coding-system-plist 'utf-8)))
  (let ((name (plist-get plist :name))
        (has-mnemonic (integerp (plist-get plist :mnemonic)))
        ;; Put a custom property and read it back
        (_ (coding-system-put 'utf-8 :neovm-test-prop 'test-value))
        (readback (plist-get (coding-system-plist 'utf-8) :neovm-test-prop)))
    ;; Clean up the custom property
    (coding-system-put 'utf-8 :neovm-test-prop nil)
    (list name has-mnemonic readback)))"#;
    let expect = expect_test::expect![[r#""OK (utf-8 t test-value)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// coding-system-priority-list
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_coding_advanced_priority_list() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((plist (coding-system-priority-list)))
  (list
   ;; Should be a non-empty list
   (consp plist)
   ;; All entries should be valid coding systems
   (let ((all-valid t))
     (dolist (cs plist)
       (unless (coding-system-p cs)
         (setq all-valid nil)))
     all-valid)
   ;; Should contain at least utf-8
   (let ((has-utf8 nil))
     (dolist (cs plist)
       (when (eq (coding-system-base cs) 'utf-8)
         (setq has-utf8 t)))
     has-utf8)
   ;; Length should be positive
   (> (length plist) 0)))"#;
    let expect = expect_test::expect![[r#""OK (t t t t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// encode-coding-string / decode-coding-string roundtrips
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_coding_advanced_encode_decode_roundtrip() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  ;; ASCII roundtrip with utf-8
  (let* ((orig "hello world")
         (encoded (encode-coding-string orig 'utf-8))
         (decoded (decode-coding-string encoded 'utf-8)))
    (string= orig decoded))
  ;; UTF-8 with non-ASCII characters
  (let* ((orig "cafe\u0301")
         (encoded (encode-coding-string orig 'utf-8))
         (decoded (decode-coding-string encoded 'utf-8)))
    (string= orig decoded))
  ;; Empty string roundtrip
  (let* ((orig "")
         (encoded (encode-coding-string orig 'utf-8))
         (decoded (decode-coding-string encoded 'utf-8)))
    (string= orig decoded))
  ;; raw-text preserves bytes
  (let* ((orig "test\n")
         (encoded (encode-coding-string orig 'raw-text))
         (decoded (decode-coding-string encoded 'raw-text)))
    (string= orig decoded))
  ;; no-conversion
  (let* ((orig "binary data")
         (encoded (encode-coding-string orig 'no-conversion))
         (decoded (decode-coding-string encoded 'no-conversion)))
    (string= orig decoded))
  ;; Encoding produces same length for pure ASCII in utf-8
  (= (length (encode-coding-string "abc" 'utf-8)) 3))"#;
    let expect = expect_test::expect![[r#""OK (t t t t t t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_decode_coding_region_ascii_identity_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((cases '((utf-8 . "f00001")
                                 (utf-8 . "f00001\n")
                                 (utf-8 . "f00001\r\n")
                                 (utf-8 . "f00001\r")
                                 (utf-8-unix . "f00001")
                                 (utf-8-unix . "f00001\n")
                                 (mule-utf-8 . "f00001\n")
                                 (undecided . "f00001")
                                 (undecided . "f00001\n")
                                 (raw-text . "f00001")
                                 (raw-text . "f00001\n")
                                 (no-conversion . "f00001\r\n")
                                 (binary . "f00001\r\n")))
                        (results nil))
                    (dolist (disable-opt '(nil t))
                      (let ((disable-ascii-optimization disable-opt))
                        (dolist (c cases)
                          (with-temp-buffer
                            (setq buffer-undo-list nil)
                            (insert "XX")
                            (let ((beg (point)) (mid-m nil) (end-m nil) (hooks nil))
                              (insert (cdr c))
                              (let ((end (point)))
                                (insert "YY")
                                (add-text-properties 1 (point-max) '(face bold foo 1))
                                (setq mid-m (copy-marker (+ beg 2)))
                                (setq end-m (copy-marker end t))
                                (undo-boundary)
                                (let ((last-coding-system-used nil)
                                      (before-change-functions (list (lambda (b e) (push (list 'b b e) hooks))))
                                      (after-change-functions (list (lambda (b e l) (push (list 'a b e l) hooks)))))
                                  (decode-coding-region beg end (car c))
                                  (let ((after-bytes (append (buffer-substring-no-properties (point-min) (point-max)) nil))
                                        (cs last-coding-system-used)
                                        (p-before (get-text-property 1 'face))
                                        (p-inside (get-text-property beg 'face))
                                        (p-after (get-text-property (1- (point-max)) 'face))
                                        (m-mid (marker-position mid-m))
                                        (m-end (marker-position end-m))
                                        (h (nreverse hooks)))
                                    (undo-boundary)
                                    (primitive-undo 1 buffer-undo-list)
                                    (push (list disable-opt (car c) after-bytes cs
                                                p-before p-inside p-after
                                                m-mid m-end h
                                                (append (buffer-substring-no-properties (point-min) (point-max)) nil)
                                                (get-text-property beg 'face))
                                          results)))))))))
                    (list (nreverse results)
                          (with-temp-buffer
                            (set-buffer-multibyte nil)
                            (insert "abc\r\n")
                            (let ((inhibit-eol-conversion t) (last-coding-system-used nil))
                              (list (decode-coding-region 1 (point-max) 'utf-8)
                                    (append (buffer-substring-no-properties (point-min) (point-max)) nil)
                                    last-coding-system-used)))))"#;
    let expect = expect_test::expect![[
        r#""OK (((nil utf-8 (88 88 102 48 48 48 48 49 89 89) utf-8 bold nil bold 3 9 ((b 3 9) (a 3 9 6)) (88 88 102 48 48 48 48 49 89 89) nil) (nil utf-8 (88 88 102 48 48 48 48 49 10 89 89) utf-8-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (nil utf-8 (88 88 102 48 48 48 48 49 10 89 89) utf-8-dos bold nil bold 3 10 ((b 3 11) (a 3 10 8)) (88 88 102 48 48 48 48 49 10 89 89) nil) (nil utf-8 (88 88 102 48 48 48 48 49 10 89 89) utf-8-mac bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (nil utf-8-unix (88 88 102 48 48 48 48 49 89 89) utf-8-unix bold nil bold 3 9 ((b 3 9) (a 3 9 6)) (88 88 102 48 48 48 48 49 89 89) nil) (nil utf-8-unix (88 88 102 48 48 48 48 49 10 89 89) utf-8-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (nil mule-utf-8 (88 88 102 48 48 48 48 49 10 89 89) utf-8-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (nil undecided (88 88 102 48 48 48 48 49 89 89) undecided bold nil bold 3 9 ((b 3 9) (a 3 9 6)) (88 88 102 48 48 48 48 49 89 89) nil) (nil undecided (88 88 102 48 48 48 48 49 10 89 89) undecided-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (nil raw-text (88 88 102 48 48 48 48 49 89 89) raw-text bold nil bold 3 9 ((b 3 9) (a 3 9 6)) (88 88 102 48 48 48 48 49 89 89) nil) (nil raw-text (88 88 102 48 48 48 48 49 10 89 89) raw-text-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (nil no-conversion (88 88 102 48 48 48 48 49 13 10 89 89) no-conversion bold nil bold 3 11 ((b 3 11) (a 3 11 8)) (88 88 102 48 48 48 48 49 13 10 89 89) nil) (nil binary (88 88 102 48 48 48 48 49 13 10 89 89) binary bold nil bold 3 11 ((b 3 11) (a 3 11 8)) (88 88 102 48 48 48 48 49 13 10 89 89) nil) (t utf-8 (88 88 102 48 48 48 48 49 89 89) utf-8 bold nil bold 3 9 ((b 3 9) (a 3 9 6)) (88 88 102 48 48 48 48 49 89 89) nil) (t utf-8 (88 88 102 48 48 48 48 49 10 89 89) utf-8-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (t utf-8 (88 88 102 48 48 48 48 49 10 89 89) utf-8-dos bold nil bold 3 10 ((b 3 11) (a 3 10 8)) (88 88 102 48 48 48 48 49 10 89 89) nil) (t utf-8 (88 88 102 48 48 48 48 49 10 89 89) utf-8-mac bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (t utf-8-unix (88 88 102 48 48 48 48 49 89 89) utf-8-unix bold nil bold 3 9 ((b 3 9) (a 3 9 6)) (88 88 102 48 48 48 48 49 89 89) nil) (t utf-8-unix (88 88 102 48 48 48 48 49 10 89 89) utf-8-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (t mule-utf-8 (88 88 102 48 48 48 48 49 10 89 89) utf-8-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (t undecided (88 88 102 48 48 48 48 49 89 89) undecided bold nil bold 3 9 ((b 3 9) (a 3 9 6)) (88 88 102 48 48 48 48 49 89 89) nil) (t undecided (88 88 102 48 48 48 48 49 10 89 89) undecided-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (t raw-text (88 88 102 48 48 48 48 49 89 89) raw-text bold nil bold 3 9 ((b 3 9) (a 3 9 6)) (88 88 102 48 48 48 48 49 89 89) nil) (t raw-text (88 88 102 48 48 48 48 49 10 89 89) raw-text-unix bold nil bold 3 10 ((b 3 10) (a 3 10 7)) (88 88 102 48 48 48 48 49 10 89 89) nil) (t no-conversion (88 88 102 48 48 48 48 49 13 10 89 89) no-conversion bold nil bold 3 11 ((b 3 11) (a 3 11 8)) (88 88 102 48 48 48 48 49 13 10 89 89) nil) (t binary (88 88 102 48 48 48 48 49 13 10 89 89) binary bold nil bold 3 11 ((b 3 11) (a 3 11 8)) (88 88 102 48 48 48 48 49 13 10 89 89) nil)) (5 (97 98 99 13 10) utf-8))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_dired_read_regex_and_text_props_fast_paths_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  ;; (read BUFFER) ASCII fixnums, delimiters, point position, and fallback forms
  (with-temp-buffer
    (insert "  42 0)999999999999999999;comment\n1000000000000000000 12. 12.5 1e2 7foo -9")
    (goto-char (point-min))
    (let ((out nil))
      (dolist (_ '(1 2))
        (push (list (format "%S" (read (current-buffer))) (point)) out))
      (forward-char 1) ; skip ')'
      (push (list (format "%S" (read (current-buffer))) (point)) out)
      (forward-line 1)
      (while (< (point) (point-max))
        (push (list (format "%S" (read (current-buffer))) (point)) out))
      (nreverse out)))
  ;; SimpleCharClassRun regex search: case-fold nil/t, ASCII and multibyte
  (with-temp-buffer
    (insert "  drwxr-xr-x 2 root 4096 café file_01\n")
    (let ((res nil))
      (dolist (cf '(nil t))
        (let ((case-fold-search cf))
          (dolist (re '("[^ ]+" "[0-9]+" "[a-z]+" "[^ \t\n]+"))
            (goto-char (point-min))
            (let ((hit (re-search-forward re nil t)))
              (push (list cf hit (match-beginning 0) (match-end 0) (match-string 0)) res)))))
      (nreverse res)))
  ;; Buffer add-text-properties (single-pass distinct + undo + duplicate fallback + set-text-properties)
  (with-temp-buffer
    (setq buffer-undo-list nil)
    (insert "0123456789abcdef")
    (undo-boundary)
    (let* ((c1 (add-text-properties 3 11 '(dired-filename t mouse-face highlight help-echo ok)))
           (c2 (add-text-properties 5 9 '(dired-filename t mouse-face highlight help-echo ok)))
           (p1 (text-properties-at 6))
           (c3 (add-text-properties 4 8 '(a 1 b 2 a 3)))
           (p2 (text-properties-at 6))
           (_ (set-text-properties 5 7 '(x 9 y 8)))
           (p3 (text-properties-at 6)))
      (undo-boundary)
      (primitive-undo 1 buffer-undo-list)
      (list c1 c2 p1 c3 p2 p3 (text-properties-at 6))))
  ;; String add-text-properties + propertize (PreserveSuppliedOrder) + set-text-properties
  (let* ((s (copy-sequence "0123456789"))
         (sc1 (add-text-properties 2 8 '(p1 1 p2 2 p3 3) s))
         (sc2 (add-text-properties 3 6 '(p1 1 p2 2 p3 3) s))
         (sp1 (text-properties-at 4 s))
         (pr (propertize "hello" 'face 'bold 'help-echo "hi" 'mouse-face 'highlight))
         (sp2 (text-properties-at 2 pr)))
    (set-text-properties 2 5 '(k1 a k2 b) s)
    (list sc1 sc2 sp1 sp2 (text-properties-at 3 s))))"#;
    let expect = expect_test::expect![[
        r#""OK (((\"42\" 5) (\"0\" 7) (\"999999999999999999\" 26) (\"1000000000000000000\" 54) (\"12\" 58) (\"12.5\" 63) (\"100.0\" 67) (\"7foo\" 72) (\"-9\" 75)) ((nil 13 3 13 \"drwxr-xr-x\") (nil 15 14 15 \"2\") (nil 8 3 8 \"drwxr\") (nil 13 3 13 \"drwxr-xr-x\") (t 13 3 13 \"drwxr-xr-x\") (t 15 14 15 \"2\") (t 8 3 8 \"drwxr\") (t 13 3 13 \"drwxr-xr-x\")) (t nil (help-echo ok mouse-face highlight dired-filename t) t (b 2 a 3 help-echo ok mouse-face highlight dired-filename t) (x 9 y 8) (x 9 y 8)) (t nil (p3 3 p2 2 p1 1) (face bold help-echo \"hi\" mouse-face highlight) (k1 a k2 b)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
