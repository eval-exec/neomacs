//! Attested GNU 31.1 parity tests for coding-system and charset edge cases:
//! - EUC-JP/EUC-KR invalid pair `charset` text-property retention (`src/coding.c:3882-3960`)
//! - Shift-JIS rejection of trail byte `0x7F` (`src/coding.c:4748`)
//! - ISO-2022-JP `ESC n`/`ESC o` replay without `locking-shift` (`src/coding.c:3695-3709`)
//! - UTF-16 surrogate state machine (`src/coding.c:1578-1698`)
//! - UTF-7 and HZ Lisp `:post-read-conversion` / `:pre-write-conversion` hooks
//!   and `safe_calln` + `CHECK_FIXNAT` error handling (`src/coding.c:8191-8193`)
//! - `char-charset` coding-system restriction (`src/charset.c:2032-2068`)
//! - `unencodable-char-position` validation order (`src/coding.c:9213-9279`)
//! - `keyboard-coding-system`, `terminal-coding-system`, and internal setters
//!   validating `TERMINAL` via `decode_live_terminal` (`src/coding.c:10686-10764`).

#[test]
fn oracle_euc_invalid_pair_and_sjis_7f_and_iso2022_ls2_parity() {
    let form = r#"
(list
 (get-text-property 0 'charset (decode-coding-string "\300B" 'euc-jp))
 (get-text-property 0 'charset (decode-coding-string "\300B" 'euc-kr))
 (get-text-property 0 'charset (decode-coding-string "\241\040" 'euc-jp))
 (with-temp-buffer
   (insert "\300B")
   (decode-coding-region 1 3 'euc-jp)
   (get-text-property 1 'charset))
 (string-to-list (decode-coding-string "\201\177" 'sjis))
 (string-to-list (decode-coding-string "\202\177" 'sjis))
 (with-temp-buffer
   (set-buffer-multibyte nil)
   (insert "\201\177")
   (decode-coding-region (point-min) (point-max) 'sjis)
   (string-to-list (buffer-string)))
 (string-to-list (decode-coding-string "\033n" 'iso-2022-jp))
 (string-to-list (decode-coding-string "\033o" 'iso-2022-jp)))
"#;
    let expect = expect_test::expect![[
        r#""OK (japanese-jisx0208 korean-ksc5601 japanese-jisx0208 japanese-jisx0208 (4194177 127) (4194178 127) (129 127) (27 110) (27 111))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_utf16_surrogate_and_utf7_and_hz_parity() {
    let form = r#"
(list
 (string-to-list (decode-coding-string "\330\0" 'utf-16be))
 (string-to-list (decode-coding-string "\0\330" 'utf-16le))
 (string-to-list (decode-coding-string "\334\0" 'utf-16be))
 (string-to-list (decode-coding-string "\330\0a\0" 'utf-16be))
 (string-to-list (decode-coding-string "\330\0\0a" 'utf-16be))
 (string-to-list (decode-coding-string "\330\0a\0b\0" 'utf-16be))
 (string-to-list (decode-coding-string "\376\377\330\0" 'utf-16))
 (with-temp-buffer
   (set-buffer-multibyte nil)
   (insert "\330\0")
   (decode-coding-region (point-min) (point-max) 'utf-16be)
   (string-to-list (buffer-string)))
 (string-to-list (decode-coding-string "~}a" 'hz))
 (string-to-list (decode-coding-string "~}" 'hz))
 (string-to-list (decode-coding-string "a~}b" 'hz))
 (condition-case err (decode-coding-string "~" 'hz) (error err))
 (string-to-list (decode-coding-string "+2A-" 'utf-7))
 (string-to-list (decode-coding-string "+IKwA-" 'utf-7))
 (string-to-list (decode-coding-string "+AA-" 'utf-7))
 (string-to-list (decode-coding-string "+AGE+" 'utf-7))
 (condition-case err (decode-coding-string "+A" 'utf-7) (error err))
 (string-to-list (encode-coding-string (string 4194176) 'utf-7))
 (string-to-list (encode-coding-string (string 55296) 'utf-7)))
"#;
    let expect = expect_test::expect![[
        r#""OK (nil nil (56320) (216 0 24832) (216 0 97) (216 0 24832 216 0 25088) nil nil (126 125 97) (126 125) (97 126 125 98) (wrong-type-argument wholenump nil) (4194264) (8364 0) (0) (97 62) (wrong-type-argument wholenump nil) (43 65 67 65) (43 50 65 65))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_char_charset_unencodable_and_terminal_coding_validation_parity() {
    let form = r#"
(list
 (char-charset ?A 'utf-8)
 (char-charset ?中 'chinese-iso-8bit)
 (char-charset ?中 'ascii)
 (char-charset ?A 'raw-text)
 (char-charset ?中 'raw-text)
 (char-charset ?中 'undecided)
 (char-charset ?中 'unix)
 (char-charset ?a 'unix)
 (progn
   (define-coding-system 'neovm-test-captured-unicode
     "test" :coding-type 'charset :mnemonic ?U :charset-list '(unicode))
   (define-charset-alias 'unicode 'ascii)
   (char-charset ?é 'neovm-test-captured-unicode))
 (progn
   (define-coding-system-alias 'ascii 'utf-8)
   (char-charset ?中 'ascii))
 (condition-case err (char-charset ?a (make-symbol "ascii")) (error err))
 (let ((sym (make-symbol "neovm-uninterned-coding")))
   (define-coding-system sym "test" :coding-type 'charset :mnemonic ?U :charset-list '(ascii))
   (list (char-charset ?a sym) (char-charset ?é sym)))
 (progn
   (set-charset-priority 'latin-iso8859-2)
   (list (char-charset ?é 'emacs-mule)
         (char-charset ?é 'iso-2022-7bit)))
 (progn
   (define-coding-system 'neovm-review-mule "test"
     :coding-type 'emacs-mule :mnemonic ?M :charset-list '(ascii))
   (set-charset-priority 'latin-iso8859-1)
   (char-charset ?é 'neovm-review-mule))
 (progn
   (define-charset 'neovm-post-iso "test"
     :short-name "PI" :dimension 1 :chars 96 :code-space [32 127]
     :iso-final-char ?~ :code-offset #x1F600)
   (char-charset #x1F600 'iso-2022-7bit))
 (let ((id 223) (ch #xffff))
   (while (aref emacs-mule-charset-table id) (setq id (1- id)))
   (let ((before (char-charset ch 'emacs-mule)))
     (define-charset 'neovm-mule-overlap "overlap"
       :dimension 1 :code-space [33 126] :code-offset ch :emacs-mule-id id)
     (let ((after-def (char-charset ch 'emacs-mule)))
       (set-charset-priority 'neovm-mule-overlap)
       (list before after-def (char-charset ch 'emacs-mule)))))
 (let ((ch #x1f680))
   (define-charset 'neovm-iso-supp "supp"
     :dimension 1 :chars 96 :code-space [32 127]
     :iso-final-char ?} :code-offset ch :supplementary-p t)
   (define-charset 'neovm-iso-ord "ord"
     :dimension 1 :chars 96 :code-space [32 127]
     :iso-final-char ?{ :code-offset ch)
   (let ((before-prio (char-charset ch 'iso-2022-7bit)))
     (set-charset-priority 'ascii)
     (list before-prio (char-charset ch 'iso-2022-7bit))))
 (condition-case err (char-charset ?中 'unicode) (error err))
 (condition-case err (char-charset ?A 42) (error err))
 (with-temp-buffer
   (let ((err (condition-case e (unencodable-char-position 0 3 'ascii "abc") (error e))))
     (list (car err) (bufferp (cadr err)) (cddr err))))
 (unencodable-char-position 1 1 'ascii "abc")
 (condition-case err (unencodable-char-position 1 2 'utf-8-with-signature 'bad "ĀA") (error err))
 (unencodable-char-position 1 2 'utf-8 'bad "ĀA")
 (condition-case err (keyboard-coding-system t) (error err))
 (condition-case err (keyboard-coding-system "tty") (error err))
 (condition-case err (keyboard-coding-system 0) (error err))
 (condition-case err (terminal-coding-system t) (error err))
 (condition-case err (terminal-coding-system "tty") (error err))
 (condition-case err (set-terminal-coding-system 'utf-8 t) (error err))
 (condition-case err (set-keyboard-coding-system-internal 'utf-8 "tty") (error err)))
"#;
    let expect = expect_test::expect![[
        r#""OK (unicode chinese-gb2312 nil unicode-bmp unicode-bmp nil nil ascii unicode unicode (coding-system-error ascii) (ascii nil) (latin-iso8859-2 latin-iso8859-2) latin-iso8859-1 neovm-post-iso (mule-unicode-e000-ffff mule-unicode-e000-ffff neovm-mule-overlap) (neovm-iso-supp neovm-iso-ord) (coding-system-error unicode) (wrong-type-argument symbolp 42) (args-out-of-range t (0 3)) nil (wrong-type-argument wholenump bad) nil (wrong-type-argument terminal-live-p t) (wrong-type-argument terminal-live-p \"tty\") (wrong-type-argument terminal-live-p 0) (wrong-type-argument terminal-live-p t) (wrong-type-argument terminal-live-p \"tty\") (wrong-type-argument terminal-live-p t) (wrong-type-argument terminal-live-p \"tty\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_iso2022_charset_text_property_and_hz_parity() {
    let form = r#"
(progn
  (define-charset-alias 'neovm-gb2312-alias 'chinese-gb2312)
  (let* ((s1 (propertize (string 99 97 102 233 19990 30028) 'charset 'chinese-gb2312))
         (s2 (concat (propertize (string 233) 'charset 'chinese-gb2312)
                     (string 233)
                     (propertize (string 233) 'charset 'chinese-gb2312)))
         (s3 (propertize (concat "a\n" (string 233) "\nb") 'charset 'chinese-gb2312))
         (s-alias (propertize (string 233) 'charset 'neovm-gb2312-alias))
         (s-bogus (propertize (string 233) 'charset 'not-a-real-charset))
         (s-fallback (propertize (string 169) 'charset 'chinese-gb2312))
         (s-kanji-78 (propertize (string #x4e9c) 'charset 'japanese-jisx0208-1978))
         (s-kanji-83 (propertize (string #x4e9c) 'charset 'japanese-jisx0208))
         (tbl (make-translation-table-from-alist (list (cons ?x (vector 233 233)))))
         (s-trans (propertize "x" 'charset 'chinese-gb2312)))
    (list
     (append (encode-coding-string s1 'iso-2022-7bit) nil)
     (with-temp-buffer
       (insert (string 99 97 102 233 19990 30028))
       (put-text-property (point-min) (point-max) 'charset 'chinese-gb2312)
       (encode-coding-region (point-min) (point-max) 'iso-2022-7bit)
       (append (buffer-string) nil))
     (append (encode-coding-string s2 'iso-2022-7bit) nil)
     (append (encode-coding-string s3 'iso-2022-7bit-dos) nil)
     (append (encode-coding-string s-alias 'iso-2022-7bit) nil)
     (append (encode-coding-string s-bogus 'iso-2022-7bit) nil)
     (append (encode-coding-string s-fallback 'iso-2022-7bit) nil)
     (append (encode-coding-string (propertize (string 233) 'charset 'chinese-gb2312) 'iso-2022-jp) nil)
     (append (encode-coding-string s-kanji-78 'iso-2022-jp) nil)
     (append (encode-coding-string s-kanji-83 'iso-2022-jp) nil)
     (append (encode-coding-string s-kanji-78 'iso-2022-7bit) nil)
     (let ((standard-translation-table-for-encode tbl))
       (append (encode-coding-string s-trans 'iso-2022-7bit) nil))
     (equal (encode-coding-string s1 'emacs-mule)
            (encode-coding-string (string 99 97 102 233 19990 30028) 'emacs-mule))
     (append (encode-coding-string (string 99 97 102 233 19990 30028) 'chinese-hz) nil))))
"#;
    let expect = expect_test::expect![[
        r#""OK ((99 97 102 27 36 65 40 38 74 64 61 103 27 40 66) (99 97 102 27 36 65 40 38 74 64 61 103 27 40 66) (27 36 65 40 38 27 44 65 105 27 36 65 40 38 27 40 66) (97 13 10 27 36 65 40 38 27 40 66 13 10 98) (27 36 65 40 38 27 40 66) (27 44 65 105 27 40 66) (27 44 65 41 27 40 66) (32) (27 36 64 48 33 27 40 66) (27 36 66 48 33 27 40 66) (27 36 64 48 33 27 40 66) (27 36 65 40 38 40 38 27 40 66) t (99 97 102 126 123 40 38 74 64 61 103 126 125))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
