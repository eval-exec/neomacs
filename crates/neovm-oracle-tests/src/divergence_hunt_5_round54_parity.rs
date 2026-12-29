//! GNU Emacs 31.1 parity for runtime divergences, round 54.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fcolor_gray_p` (`src/xfaces.c:1265-1273`) asks
/// `face_color_gray_p` to resolve COLOR through the frame's
/// `defined_color_hook`.  On a tty frame the empty name resolves to
/// black, whose channels are all below 5000, so GNU returns t
/// (`src/xfaces.c:1214-1234`).
#[test]
fn oracle_color_gray_p_empty_string_is_gray() {
    let form = r#"(condition-case err
    (color-gray-p "")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcolor_supported_p` (`src/xfaces.c:1277-1289`) asks
/// `face_color_supported_p`.  On a tty frame that path calls
/// `tty_defined_color`, which accepts the empty name, so GNU returns t
/// (`src/xfaces.c:1241-1261`).
#[test]
fn oracle_color_supported_p_empty_string_is_supported() {
    let form = r#"(condition-case err
    (color-supported-p "")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcolor_distance` (`src/xfaces.c:4792-4825`) resolves each
/// string through `defined_color_hook`.  Two empty names both resolve
/// on a tty frame, so the distance is 0.
#[test]
fn oracle_color_distance_empty_strings_is_zero() {
    let form = r#"(condition-case err
    (color-distance "" "")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK 0""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcolor_distance` (`src/xfaces.c:4792-4825`) resolves `""` and
/// `"red"` on a tty frame and returns the integer RGB distance 163834.
#[test]
fn oracle_color_distance_empty_and_red_is_163834() {
    let form = r#"(condition-case err
    (color-distance "" "red")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK 163834""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `set-case-syntax` (`lisp/case-table.el:168-181`) makes C
/// case-invariant by storing C in both the downcase and upcase tables.
/// After that, `(upcase ?a)` is 97.
#[test]
fn oracle_set_case_syntax_makes_upcase_of_a_invariant() {
    let form = r#"(condition-case err
    (progn
      (set-case-syntax ?a "w" (standard-case-table))
      (upcase ?a))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK 97""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The same `set-case-syntax` update applies to string casing, so
/// `(upcase "abc")` leaves the first character unchanged and returns
/// `"aBC"` (`lisp/case-table.el:168-181`).
#[test]
fn oracle_set_case_syntax_makes_upcase_of_abc_keep_a() {
    let form = r#"(condition-case err
    (progn
      (set-case-syntax ?a "w" (standard-case-table))
      (upcase "abc"))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"aBC\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgarbage_collect_heapsize` (`src/alloc.c:6018-6063`) reports
/// each buffer object's size as `sizeof (struct buffer)`.  On this
/// attested linux-gtk3 build that size is 1064.
#[test]
fn oracle_garbage_collect_heapsize_buffer_size_is_1064() {
    let form = r#"(condition-case err
    (nth 1 (assq 'buffers (garbage-collect-heapsize)))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK 1064""#]];
    assert_oracle_parity_expect(form, expect);
}
