//! Attested GNU Emacs 31.1 oracle parity tests for `font-spec` pseudovector
//! representation, `font-put`/`font-get`/`font-spec`/`font-face-attributes`,
//! and `set-fontset-font` partial ASCII range errors (PR #1528 Batch 10b).

use crate::common::assert_oracle_parity_expect;

#[test]
fn oracle_font_spec_opaque_pseudovector_predicates_and_printing() {
    let form = r#"
(let ((empty (font-spec))
      (full (font-spec :type 'xft :foundry "GNU" :family "Mono"
                       :adstyle "sans" :registry "ISO10646-1"
                       :weight 'bold :slant 'italic :width 'condensed
                       :size 12 :dpi 96 :spacing 'm :avgwidth 10))
      (named (font-spec :name "Monospace-12"))
      (extras (font-spec :family "Mono" :lang 'en :custom 42))
      (fake [:font-spec :family "Mono"]))
  (list
   (type-of empty)
   (fontp empty)
   (fontp empty 'font-spec)
   (fontp empty 'font-entity)
   (fontp empty 'font-object)
   (vectorp empty)
   (recordp empty)
   (arrayp empty)
   (sequencep empty)
   (fontp fake)
   (fontp fake 'font-spec)
   (condition-case e (font-get fake :family) (error (car e)))
   (condition-case e (font-put fake :family "Mono") (error (car e)))
   (condition-case e (font-xlfd-name fake) (error (car e)))
   (prin1-to-string empty)
   (prin1-to-string full)
   (prin1-to-string named)
   (prin1-to-string extras)))
"#;

    let expect = expect_test::expect![[
        r##""OK (font-spec t t nil nil nil nil nil nil nil nil wrong-type-argument wrong-type-argument wrong-type-argument \"#<font-spec nil nil nil nil nil nil nil nil nil nil nil nil nil>\" \"#<font-spec xft GNU Mono sans iso10646-1 bold italic condensed 12 96 100 10 nil>\" \"#<font-spec nil nil Monospace nil nil nil nil nil 12.0 nil nil nil ((:name . \\\"Monospace-12\\\"))>\" \"#<font-spec nil nil Mono nil nil nil nil nil nil nil nil nil ((:custom . 42) (:lang . en))>\")""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_font_spec_equal_sxhash_and_print_circle() {
    let form = r#"
(let ((a (font-spec :family "Mono" :size 12 :weight 'bold))
      (b (font-spec :weight 'bold :size 12 :family "Mono"))
      (c (font-spec :family "Mono" :size 14 :weight 'bold))
      (ht (make-hash-table :test 'equal))
      (cyc (font-spec)))
  (puthash a 'found ht)
  (font-put cyc :self cyc)
  (list
   (equal a b)
   (equal-including-properties a b)
   (equal a c)
   (= (sxhash-equal a) (sxhash-equal b))
   (gethash b ht)
   (let ((print-circle t))
     (prin1-to-string cyc))))
"#;

    let expect = expect_test::expect![[
        r##""OK (t t nil t found \"#1=#<font-spec nil nil nil nil nil nil nil nil nil nil nil nil ((:self . #1#))>\")""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_font_put_return_value_and_edge_keys() {
    let form = r#"
(let ((s (font-spec)))
  (list
   (font-put s :family "Mono")
   (font-get s :family)
   (font-put s :registry "ISO8859-1")
   (font-get s :registry)
   (font-put s :spacing 'm)
   (font-get s :spacing)
   (font-put s :foo nil)
   (prin1-to-string s)
   (font-put s :foo 99)
   (font-get s :foo)
   (font-put s 'family 123)
   (font-get s :family)
   (font-get s 'family)
   (font-put s :name "Mono-12")
   (font-get s :name)
   (font-put s :size nil)
   (condition-case e (font-put s nil 1) (error e))
   (condition-case e (font-spec nil 1) (error e))
   (condition-case e (font-spec t) (error e))
   (let ((ts (font-spec t 1)))
     (list (font-get ts t) (prin1-to-string ts)))))
"#;

    let expect = expect_test::expect![[
        r##""OK (\"Mono\" Mono \"ISO8859-1\" iso8859-1 m 100 nil \"#<font-spec nil nil Mono nil iso8859-1 nil nil nil nil nil 100 nil ((:foo))>\" 99 99 123 Mono 123 \"Mono-12\" \"Mono-12\" nil (error \"invalid font property\" (:type . 1)) (error \"invalid font property\" (:type . 1)) (error \"No value for key ‘t’\") (1 \"#<font-spec nil nil nil nil nil nil nil nil nil nil nil nil ((t . 1))>\"))""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_font_face_attributes_and_set_fontset_font_errors() {
    let form = r#"
(list
 (condition-case e (font-face-attributes nil) (error e))
 (condition-case e (font-face-attributes 123) (error e))
 (condition-case e (font-face-attributes "") (error e))
 (condition-case e (set-fontset-font t ?A "Monospace") (error e))
 (condition-case e (set-fontset-font t '(?A . ?Z) "Monospace") (error e)))
"#;

    let expect = expect_test::expect![[
        r#""OK ((error \"Invalid font object\") (error \"Invalid font object\" 123) (error \"Invalid font name\" \"\") (error \"Can’t set a font for partial ASCII range\") (error \"Can’t set a font for partial ASCII range\"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_font_spec_extra_sorting_multicolon_and_nil_key() {
    let form = r#"
(let ((a (font-spec :custom 1 :lang 'en :alpha 2 :zebra 3))
      (b (font-spec :zebra 3 :alpha 2 :lang 'en :custom 1))
      (mc (font-spec :family "Mono"))
      (k (intern "::family"))
      (ns (font-spec :type 'xft))
      (bad (font-spec :alpha 1)))
  (list
   (prin1-to-string a)
   (equal a b)
   (font-get mc k)
   (font-put mc k 42)
   (font-get mc k)
   (font-get mc :family)
   (prin1-to-string mc)
   (font-put ns nil 'foo)
   (font-get ns :type)
   (font-get ns nil)
   (prin1-to-string ns)
   (prin1-to-string (font-spec nil 'foo))
   (condition-case e (font-put bad 10 3) (error e))))
"#;

    let expect = expect_test::expect![[
        r##""OK (\"#<font-spec nil nil nil nil nil nil nil nil nil nil nil nil ((:alpha . 2) (:custom . 1) (:lang . en) (:zebra . 3))>\" t nil 42 42 Mono \"#<font-spec nil nil Mono nil nil nil nil nil nil nil nil nil ((::family . 42))>\" foo xft foo \"#<font-spec xft nil nil nil nil nil nil nil nil nil nil nil ((nil . foo))>\" \"#<font-spec nil nil nil nil nil nil nil nil nil nil nil nil ((nil . foo))>\" (wrong-type-argument stringp 10))""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_font_entity_rejects_forged_vectors() {
    let form = r#"
(let ((fake [:font-entity :family Mono :size 12])
      (fake-bare [font-entity :family Mono]))
  (list
   (type-of fake)
   (fontp fake)
   (fontp fake 'font-entity)
   (fontp fake-bare)
   (fontp fake-bare 'font-entity)
   (condition-case e (font-get fake :family) (error (car e)))
   (condition-case e (font-put fake :custom 1) (error (car e)))
   (condition-case e (font-xlfd-name fake) (error (car e)))
   (condition-case e (font-face-attributes fake) (error (car e)))
   (condition-case e (open-font fake 12) (error (list (car e) (cadr e))))))
"#;

    let expect = expect_test::expect![[
        r#""OK (vector nil nil nil nil wrong-type-argument wrong-type-argument wrong-type-argument error (wrong-type-argument font-entity))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
