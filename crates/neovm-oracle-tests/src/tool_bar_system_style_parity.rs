//! GNU Emacs 31.1 parity for `tool-bar-get-system-style`.
//!
//! Source contract (`src/xsettings.c:1345-1361`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! when `tool-bar-style` is set to a known style (`image`, `text`, `both`,
//! `both-horiz`, `text-image-horiz`), return it; otherwise return the system
//! style if known, else `image`.

#[cfg(not(any(windows, target_os = "macos")))]
use crate::common::assert_oracle_parity_expect;
#[cfg(not(any(windows, target_os = "macos")))]
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[cfg(not(any(windows, target_os = "macos")))]
#[test]
fn oracle_tool_bar_get_system_style_defaults_to_image() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (tool-bar-get-system-style)
  (let ((tool-bar-style 'text)) (tool-bar-get-system-style))
  (let ((tool-bar-style 'both)) (tool-bar-get-system-style))
  (let ((tool-bar-style 'both-horiz)) (tool-bar-get-system-style))
  (let ((tool-bar-style 'text-image-horiz)) (tool-bar-get-system-style))
  (let ((tool-bar-style 'unknown-style)) (tool-bar-get-system-style))
  (let ((tool-bar-style (make-symbol "text"))) (tool-bar-get-system-style))
  (let ((symbols-with-pos-enabled t)
        (tool-bar-style (position-symbol 'text 5)))
    (let ((res (tool-bar-get-system-style)))
      (list (symbol-with-pos-p res) (bare-symbol res)))))"#;

    let expect = expect_test::expect![[
        r#""OK (image text both both-horiz text-image-horiz image image (t text))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
