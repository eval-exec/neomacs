//! Public controls for the shared coding plist correction.
//!
//! GNU 31.1 a360712c9d coding.c:11531-11577 changes compiled attributes only
//! through coding-system-put; direct cons edits change the public plist.
//! mule-conf.el:1402,1407 aliases and coding.c:11470-11500 subsidiaries share
//! the attributes. The final row covers an already loaded CLI coding system;
//! it is a control, not coverage of a pending native bootstrap plist.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn oracle_coding_raw_plist_edits_leave_compiled_default_and_ascii_attrs() {
    let form = r#"(progn
  (define-coding-system 'pb-f1 ""
    :coding-type 'charset :charset-list '(ascii) :mnemonic ?X
    :default-char ?Z :ascii-compatible-p t :eol-type 'unix)
  (let* ((p (coding-system-plist 'pb-f1))
         (s (string 65))
         (before
          (list (string-to-list (encode-coding-string (string #x3042) 'pb-f1))
                (eq s (encode-coding-string s 'pb-f1 t)))))
    (plist-put p :default-char ?A)
    (plist-put p :ascii-compatible-p nil)
    (list before
          (plist-get p :default-char)
          (plist-get p :ascii-compatible-p)
          (string-to-list (encode-coding-string (string #x3042) 'pb-f1))
          (eq s (encode-coding-string s 'pb-f1 t)))))"#;
    assert_oracle_parity_expect(form, expect![[r#""OK (((90) t) 65 nil (90) t)""#]]);
}

#[test]
fn oracle_coding_native_utf8_aliases_share_public_plist() {
    let form = r#"(list
  (eq (coding-system-plist 'utf-8) (coding-system-plist 'mule-utf-8))
  (eq (coding-system-plist 'utf-8) (coding-system-plist 'mule-utf-8-dos))
  (eq (coding-system-plist 'utf-8-dos) (coding-system-plist 'mule-utf-8-dos))
  (eq (coding-system-plist 'utf-8) (coding-system-plist 'cp65001)))"#;
    assert_oracle_parity_expect(form, expect![[r#""OK (t t t t)""#]]);
}

#[test]
fn oracle_coding_loaded_cp65001_retains_old_name_key_control() {
    // The CLI image has already loaded utf-8's plist before this form runs.
    // A separate native test must exercise first materialization after unintern.
    let form = r#"(let ((old (intern ":name")))
  (unintern old nil)
  (let* ((new (intern ":name"))
         (p (coding-system-plist 'cp65001)))
    (list (eq old new)
          (plist-get p old)
          (plist-get p new)
          (not (null (memq old p)))
          (not (null (memq new p))))))"#;
    assert_oracle_parity_expect(form, expect![[r#""OK (nil utf-8 nil t nil)""#]]);
}
