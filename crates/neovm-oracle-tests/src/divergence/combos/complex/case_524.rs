/// Batch 524: vector operations - fill, map, map-into, reduce across types.
use crate::common::assert_oracle_parity;

#[test]
fn div_cx524_vector_fill() {
    let expect = expect_test::expect![[r#""OK [0 0 0]""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((v [1 2 3])) (fillarray v 0) v)
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_map() {
    let expect = expect_test::expect![[r#""ERR (void-function map)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(map 'vector #'1+ [1 2 3])
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_map_into() {
    let expect = expect_test::expect![[r#""ERR (void-function map-into)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((v (make-vector 3 0))) (map-into v 'list))
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_reduce() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-reduce)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-reduce #'+ [1 2 3 4])
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_some() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-some)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-some #'numberp [1 a 3])
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_every() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-every)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-every #'numberp [1 2 3])
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_position() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-position)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-position 3 [1 2 3 4])
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_find() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-find)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-find 3 [1 2 3 4])
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_count() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-count)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-count 2 [1 2 2 3])
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_subseq() {
    let expect = expect_test::expect![[r#""ERR (void-function cl-subseq)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(cl-subseq [1 2 3 4 5] 1 3)
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_concatenate() {
    let expect = expect_test::expect![[r#""OK [1 2 3 4]""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(vconcat [1 2] [3 4])
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_to_string() {
    let expect = expect_test::expect![[r#""OK \"\u{1}\u{2}\u{3}\"""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(concat [1 2 3])
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_aref_setf() {
    let expect = expect_test::expect![[r#""OK [a b nil]""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((v [nil nil nil]))
  (setf (aref v 0) 'a (aref v 1) 'b)
  v)
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_svref() {
    let expect = expect_test::expect![[r#""ERR (void-function svref)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(list (svref [1 2 3] 1) (svref [1 2 3] 0))
"##,
        expect,
    );
}

#[test]
fn div_cx524_vector_make_with_size() {
    let expect = expect_test::expect![[r#""OK ([0 0 0 0 0] [] [x x x])""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(list (make-vector 5 0) (make-vector 0 nil) (make-vector 3 'x))
"##,
        expect,
    );
}
