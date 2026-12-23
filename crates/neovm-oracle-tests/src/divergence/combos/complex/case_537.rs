/// Batch 537: cl-loop complex, cl-iterate, do-all-symbols, do-symbols.
use crate::common::assert_oracle_parity;

#[test]
fn div_cx537_cl_loop_column() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i below 10 collect (* i i))
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_with() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop with a = 1 and b = 2
           return (+ a b))
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_append() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i in '((1) (2 3) (4 5 6)) append i)
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_nconc() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i in '((a) (b c) (d e f)) nconc i)
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_minimize() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i in '(7 2 9 1 5)
           minimize i)
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_maximize() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i in '(7 2 9 1 5)
           maximize i)
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_sum() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i from 1 to 100 sum i)
"##,
        expect,
    );
}

#[test]
fn div_cx537_do_all_symbols() {
    let expect = expect_test::expect![[r#""ERR (void-function do-all-symbols)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((count 0))
  (do-all-symbols (s) (setq count (1+ count)))
  count)
"##,
        expect,
    );
}

#[test]
fn div_cx537_do_symbols() {
    let expect = expect_test::expect![[r#""ERR (void-function do-symbols)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((obs (obarray-make 10)))
  (intern "hello" obs)
  (let ((found nil))
    (do-symbols (s obs) (setq found t))
    found))
"##,
        expect,
    );
}

#[test]
fn div_cx537_do_symbols_obarray() {
    let expect = expect_test::expect![[r#""ERR (void-function do-symbols)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((obs (obarray-make 10)))
  (intern "a" obs) (intern "b" obs) (intern "c" obs)
  (let ((count 0))
    (do-symbols (s obs) (setq count (1+ count)))
    count))
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_do() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i from 1 to 5
           do (print i)
           finally return 'done)
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_repeat() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop repeat 3 collect 'x)
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_always() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i in '(2 4 6)
           always (evenp i))
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_never() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i in '(2 4 5)
           never (oddp i))
"##,
        expect,
    );
}

#[test]
fn div_cx537_cl_loop_thereis_deep() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-loop)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-loop for i in '(1 2 3 4 5)
           thereis (when (> i 3) i))
"##,
        expect,
    );
}
