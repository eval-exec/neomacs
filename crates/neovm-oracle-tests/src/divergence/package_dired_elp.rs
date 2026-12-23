//! Divergence tests: package system, dired, and ELP (Emacs Lisp Profiler).

use crate::common::assert_oracle_parity;

#[test]
fn divergence_package_functions() {
    let expect = expect_test::expect![[r#""ERR (void-variable package-alist)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'package-initialize)
  (fboundp 'package-install)
  (fboundp 'package-delete)
  (fboundp 'package-list-packages)
  (fboundp 'package-installed-p)
  (boundp 'package-alist)
  (listp package-alist))"#,
        expect,
    );
}

#[test]
fn divergence_package_archives() {
    let expect = expect_test::expect![[r#""ERR (void-variable package-archives)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (boundp 'package-archives)
  (listp package-archives)
  (consp (car package-archives)))"#,
        expect,
    );
}

#[test]
fn divergence_package_desc() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'package-desc-create)
  (fboundp 'package-desc-name)
  (fboundp 'package-desc-version))"#,
        expect,
    );
}

#[test]
fn divergence_use_package() {
    let expect = expect_test::expect![[r#""OK (t nil t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'use-package)
  (featurep 'use-package)
  (fboundp 'require))"#,
        expect,
    );
}

#[test]
fn divergence_dired_functions() {
    let expect = expect_test::expect![[r#""OK (t t nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'dired)
  (fboundp 'dired-other-window)
  (fboundp 'dired-get-filename)
  (fboundp 'dired-mark)
  (fboundp 'dired-unmark))"#,
        expect,
    );
}

#[test]
fn divergence_dired_mode_vars() {
    let expect = expect_test::expect![[r#""OK (t t nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (boundp 'dired-listing-switches)
  (stringp dired-listing-switches)
  (boundp 'dired-recursive-deletes)
  (boundp 'dired-recursive-copies))"#,
        expect,
    );
}

#[test]
fn divergence_elp_profiler() {
    let expect = expect_test::expect![[r#""OK (t t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'elp-instrument-function)
  (fboundp 'elp-instrument-package)
  (fboundp 'elp-results)
  (fboundp 'elp-reset-all))"#,
        expect,
    );
}

#[test]
fn divergence_elisp_benchmark() {
    let expect = expect_test::expect![[r#""OK (t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'benchmark-run)
  (fboundp 'benchmark-run-compiled)
  (fboundp 'benchmark-elapse))"#,
        expect,
    );
}

#[test]
fn divergence_info_functions() {
    let expect = expect_test::expect![[r#""ERR (wrong-number-of-arguments fboundp 2)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'info)
  (fboundp 'info lookup-symbol)
  (featurep 'info))"#,
        expect,
    );
}

#[test]
fn divergence_eshell_functions() {
    let expect = expect_test::expect![[r#""OK (t nil t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'eshell)
  (featurep 'eshell)
  (fboundp 'eshell-command))"#,
        expect,
    );
}
