/// Batch 474: vc-deep, smerge, diff-mode, ediff, log-view, log-edit, add-log.
use crate::common::assert_oracle_parity;

#[test]
fn div_cx474_vc_register() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'vc)
  (list (fboundp 'vc-register) (fboundp 'vc-next-action)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_vc_dir() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'vc-dir)
  (list (fboundp 'vc-dir) (boundp 'vc-dir-mode-map)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_vc_annotate() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'vc-annotate)
  (list (fboundp 'vc-annotate) (boundp 'vc-annotate-mode-map)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_smerge_basic() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'smerge-mode)
  (list (fboundp 'smerge-mode) (boundp 'smerge-basic-map)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_diff_mode_basic() {
    let expect = expect_test::expect![[r#""OK (lisp-interaction-mode nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'diff-mode)
  (list major-mode (derived-mode-p 'fundamental-mode)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_ediff_buffers() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'ediff)
  (list (fboundp 'ediff-buffers) (fboundp 'ediff-files)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_ediff_merge() {
    let expect = expect_test::expect![[
        r#""ERR (file-missing \"Cannot open load file\" \"No such file or directory\" \"ediff-merge\")""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'ediff-merge)
  (list (fboundp 'ediff-merge-files) (fboundp 'ediff-merge-buffers)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_log_view_basic() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'log-view)
  (list (fboundp 'log-view-mode) (boundp 'log-view-mode-map)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_log_edit_basic() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'log-edit)
  (list (fboundp 'log-edit) (boundp 'log-edit-mode-map)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_add_log_basic() {
    let expect = expect_test::expect![[r#""OK (nil t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'add-log)
  (list (fboundp 'add-log) (boundp 'change-log-default-name)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_pcvs_basic() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'pcvs)
  (list (fboundp 'cvs-examine) (fboundp 'cvs-update)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_eshell_basic() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'esh-mode)
  (list (boundp 'eshell-mode-map) (fboundp 'eshell)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_shell_mode_basic() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'shell)
  (list (boundp 'shell-mode-map) (fboundp 'shell)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_term_basic() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'term)
  (list (boundp 'term-mode-map) (fboundp 'term)))
"##,
        expect,
    );
}

#[test]
fn div_cx474_comint_basic() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(progn (require 'comint)
  (list (boundp 'comint-mode-map) (fboundp 'comint-send-string)))
"##,
        expect,
    );
}
