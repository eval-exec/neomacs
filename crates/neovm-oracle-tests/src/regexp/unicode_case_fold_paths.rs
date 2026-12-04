//! GNU case-folding parity across regexp matching and candidate scans.
//!
//! Pinned GNU 31.1 source contracts: regex-emacs.c:4436 (exactn), :4536
//! (charsets), :4639 (duplicate), :5297 (bcmp_translate), and :3490
//! (translated candidate skipping). search.c:1345 translates literal search
//! patterns. All expected results below were observed on the attested oracle.
//!
//! In particular, default Turkish dotted/dotless I are not folded together.
//! Eszett matches its uppercase partner in literals and sets, but GNU's
//! byte-extent backreference comparison rejects the unequal-length pair.

use crate::common::{assert_oracle_parity_expect, return_if_neovm_enable_oracle_proptest_not_set};

#[test]
fn oracle_prop_regexp_unicode_case_fold_paths() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Pair rows record folded literal/backref/set results, their nil controls,
    // and plain/regexp forward/backward searches after a long candidate skip.
    // The other tables cover ranges, BOL/whole-string anchors, and high raw
    // unibyte backreferences (including same-byte controls).
    let form = r#"(list
 (let ((case-fold-search t))
   (mapcar
    (lambda (pair)
      (let* ((a (car pair)) (b (cadr pair))
             (quoted (regexp-quote a))
             (literal (concat "\\`" quoted "\\'"))
             (backref (concat "\\`\\(" quoted "\\)\\1\\'")))
        (list a b
              (string-match literal b)
              (string-match backref (concat a b))
              (and (= (length a) 1)
                   (string-match (concat "\\`[" a "]\\'") b))
              (let ((case-fold-search nil))
                (list (string-match literal b)
                      (string-match backref (concat a b))
                      (and (= (length a) 1)
                           (string-match (concat "\\`[" a "]\\'") b))))
              (with-temp-buffer
                (insert (make-string 384 ?!) b "!")
                (let ((case-fold-search t)
                      (scan (concat "\\(?:" quoted "\\)")))
                  (list
                   (progn (goto-char (point-min))
                          (re-search-forward quoted nil t))
                   (progn (goto-char (point-max))
                          (re-search-backward quoted nil t))
                   (progn (goto-char (point-min))
                          (re-search-forward scan nil t))
                   (progn (goto-char (point-max))
                          (re-search-backward scan nil t))))))))
    '(("ä" "Ä") ("Ä" "ä") ("σ" "ς") ("σ" "Σ") ("ς" "Σ")
      ("i" "I") ("i" "İ") ("i" "ı") ("I" "İ") ("I" "ı") ("İ" "ı")
      ("ß" "ẞ") ("ẞ" "ß") ("ß" "ss") ("ss" "ß"))))
 (mapcar
  (lambda (entry)
    (let ((regexp (cadr entry)) (text (caddr entry)))
      (list (car entry)
            (let ((case-fold-search t)) (string-match regexp text))
            (let ((case-fold-search nil)) (string-match regexp text)))))
  '((latin-range "\\`[ä-ö]\\'" "Ä")
    (greek-upper-range "\\`[α-ω]\\'" "Σ")
    (greek-final-range "\\`[α-ω]\\'" "ς")
    (ascii-dotted-range "\\`[a-z]\\'" "İ")
    (ascii-dotless-range "\\`[a-z]\\'" "ı")
    (eszett-singleton "\\`[ß]\\'" "ẞ")))
 (mapcar
  (lambda (fold)
    (let ((case-fold-search fold))
      (list fold
            (string-match "^ä" "Ä")
            (string-match "^ä$" "Ä")
            (string-match "\\`ä\\'" "Ä")
            (with-temp-buffer
              (insert "!\nÄ\n")
              (let ((case-fold-search fold))
                (list
                 (progn (goto-char (point-min))
                        (re-search-forward "^ä$" nil t))
                 (progn (goto-char (point-max))
                        (re-search-backward "^ä$" nil t))))))))
  '(t nil))
 (mapcar
  (lambda (fold)
    (let ((case-fold-search fold))
      (list fold
            (string-match "\\`\\(.\\)\\1\\'" (unibyte-string #xc4 #xe4))
            (string-match "\\`\\(.\\)\\1\\'" (unibyte-string #xc4 #xc4))
            (string-match "\\`\\(.\\)\\1\\'" (unibyte-string #xe4 #xe4))
            (string-match (unibyte-string #xc4) (unibyte-string #xe4)))))
  '(t nil)))"#;

    let expect = expect_test::expect![[
        r#""OK (((\"ä\" \"Ä\" 0 0 0 (nil nil nil) (386 385 386 385)) (\"Ä\" \"ä\" 0 0 0 (nil nil nil) (386 385 386 385)) (\"σ\" \"ς\" 0 0 0 (nil nil nil) (386 385 386 385)) (\"σ\" \"Σ\" 0 0 0 (nil nil nil) (386 385 386 385)) (\"ς\" \"Σ\" 0 0 0 (nil nil nil) (386 385 386 385)) (\"i\" \"I\" 0 0 0 (nil nil nil) (386 385 386 385)) (\"i\" \"İ\" nil nil nil (nil nil nil) (nil nil nil nil)) (\"i\" \"ı\" nil nil nil (nil nil nil) (nil nil nil nil)) (\"I\" \"İ\" nil nil nil (nil nil nil) (nil nil nil nil)) (\"I\" \"ı\" nil nil nil (nil nil nil) (nil nil nil nil)) (\"İ\" \"ı\" nil nil nil (nil nil nil) (nil nil nil nil)) (\"ß\" \"ẞ\" 0 nil 0 (nil nil nil) (386 385 386 385)) (\"ẞ\" \"ß\" 0 nil 0 (nil nil nil) (386 385 386 385)) (\"ß\" \"ss\" nil nil nil (nil nil nil) (nil nil nil nil)) (\"ss\" \"ß\" nil nil nil (nil nil nil) (nil nil nil nil))) ((latin-range 0 nil) (greek-upper-range 0 nil) (greek-final-range 0 0) (ascii-dotted-range nil nil) (ascii-dotless-range nil nil) (eszett-singleton 0 nil)) ((t 0 0 0 (4 3)) (nil nil nil nil (nil nil))) ((t nil 0 0 nil) (nil nil 0 0 nil)))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_regexp_folded_backrefs_preserve_gap_byte_extents() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU duplicate compares one common byte span per physical text segment
    // (regex-emacs.c:4677-4707). bcmp_translate also requires both decoded
    // walks to finish at their span endpoints (:5301-5326). The compensating
    // widths below match as a string, but a gap at position 2 or 4 makes GNU
    // reject a chunk with mismatched decoded byte endpoints. Record the actual
    // gap before and after matching so moving it cannot hide this behavior.
    let form = r#"(mapcar
 (lambda (case)
   (let ((label (car case)) (text (cadr case)) (regexp (caddr case)))
     (list label
           (mapcar
            (lambda (fold)
              (let ((case-fold-search fold))
                (list fold
                      (string-match regexp text)
                      (mapcar
                       (lambda (gap)
                         (with-temp-buffer
                           (insert text)
                           (goto-char gap)
                           (insert "x")
                           (delete-char -1)
                           (let ((before (gap-position))
                                 (case-fold-search fold))
                             (goto-char (point-min))
                             (let ((matched (looking-at regexp)))
                               (list gap before matched (gap-position))))))
                       (number-sequence 1 (1+ (length text)))))))
            '(t nil)))))
 '((compensating-width "ßẞẞß" "\\`\\(ßẞ\\)\\1\\'")
   (same-width "äÄ" "\\`\\(ä\\)\\1\\'")))"#;

    let expect = expect_test::expect![[
        r#""OK ((compensating-width ((t 0 ((1 1 t 1) (2 2 nil 2) (3 3 t 3) (4 4 nil 4) (5 5 t 5))) (nil nil ((1 1 nil 1) (2 2 nil 2) (3 3 nil 3) (4 4 nil 4) (5 5 nil 5))))) (same-width ((t 0 ((1 1 t 1) (2 2 t 2) (3 3 t 3))) (nil nil ((1 1 nil 1) (2 2 nil 2) (3 3 nil 3))))))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_regexp_installed_standard_and_buffer_local_case_canon() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU search.c uses the installed case-canon table even when the
    // downcase object is also the standard table (casetab.c:set_case_table).
    // Cover its identity fast path, local tables, simple vs expanding folds,
    // mutation of the installed table, and forward/backward literal scans.
    let form = r#"(let ((saved (standard-case-table)))
 (unwind-protect
   (mapcar
 (lambda (mode)
 (let ((table (copy-case-table saved)))
     (when (eq mode 'standard) (set-standard-case-table table))
     (list
      (mapcar
       (lambda (pair)
        (let ((pattern (car pair)) (text (cadr pair)))
         (with-temp-buffer
          (set-case-table table)
          (insert (make-string 384 ?!) text "!")
          (mapcar
           (lambda (fold)
            (let ((case-fold-search fold))
             (list fold
              (string-match (regexp-quote pattern) text)
              (progn (goto-char (point-min)) (search-forward pattern nil t))
              (progn (goto-char (point-max)) (search-backward pattern nil t))
              (progn (goto-char (point-min)) (re-search-forward (regexp-quote pattern) nil t))
              (progn (goto-char (point-max)) (re-search-backward (regexp-quote pattern) nil t)))))
           '(t nil)))))
       '(("σ" "ς") ("µ" "Μ") ("ſ" "S") ("K" "k") ("i" "I")
         ("i" "İ") ("İ" "i̇") ("ß" "ẞ") ("ss" "ß")))
      (progn
       (set-case-syntax-pair ?@ ?! table)
       (with-temp-buffer
        (set-case-table table)
        (insert "!")
        (mapcar
         (lambda (fold)
          (let ((case-fold-search fold))
           (list fold (string-match "@" "!") (string-match "[@]" "!")
            (progn (goto-char 1) (search-forward "@" nil t))
            (progn (goto-char (point-max)) (search-backward "@" nil t))
            (progn (goto-char 1) (re-search-forward "@" nil t))
            (progn (goto-char (point-max)) (re-search-backward "[@]" nil t)))))
         '(t nil)))))))
 '(standard buffer-local))
   (set-standard-case-table saved)))"#;
    let expect = expect_test::expect![[
        r#""OK (((((t 0 386 385 386 385) (nil nil nil nil nil nil)) ((t 0 386 385 386 385) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil)) ((t 0 386 385 386 385) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil)) ((t 0 386 385 386 385) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil))) ((t 0 0 2 1 2 1) (nil nil nil nil nil nil nil))) ((((t 0 386 385 386 385) (nil nil nil nil nil nil)) ((t 0 386 385 386 385) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil)) ((t 0 386 385 386 385) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil)) ((t 0 386 385 386 385) (nil nil nil nil nil nil)) ((t nil nil nil nil nil) (nil nil nil nil nil nil))) ((t 0 0 2 1 2 1) (nil nil nil nil nil nil nil))))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
