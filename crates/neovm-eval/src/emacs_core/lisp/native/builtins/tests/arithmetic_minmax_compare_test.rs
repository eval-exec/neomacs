//! Tests for GNU-faithful `max`/`min` NaN propagation and exact
//! integer-vs-float comparison in `arithcompare`.
//!
//! Oracle values were produced with GNU Emacs:
//!   emacs --batch --eval '(prin1 ...)'

use crate::emacs_core::{Context, format_eval_result};

/// Evaluate `src` and return the printed result (mirrors `prin1`),
/// prefixed with `OK`/`ERR` by `format_eval_result`.
fn eval_one(src: &str) -> String {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    format_eval_result(&ev.eval_str(src))
}

/// The string GNU prints for an invalid division on this host: the x86
/// default NaN is negative (`-0.0e+NaN`), arm64's is positive
/// (`0.0e+NaN`).  `max`/`min` return that NaN unchanged.
fn host_invalid_nan_result() -> &'static str {
    // `black_box` keeps Rust from constant-folding the division: the folded
    // value is the compiler's canonical NaN, while the runtime instruction
    // produces the target's default NaN (negative x86, positive arm64).
    let zero = std::hint::black_box(0.0f64);
    // Deliberate 0.0 / 0.0 via `black_box` to observe the target's runtime NaN sign.
    #[allow(clippy::eq_op)]
    if (zero / zero).is_sign_negative() {
        "OK -0.0e+NaN"
    } else {
        "OK 0.0e+NaN"
    }
}

// -----------------------------------------------------------------------
// Bug A: max/min must propagate a NaN argument (not silently drop it),
// and once the NaN wins it is returned (so the result is a float NaN).
// -----------------------------------------------------------------------

#[test]
fn max_propagates_nan_in_middle() {
    // GNU: (max 1.0 (/ 0.0 0.0)) => the host's default NaN
    assert_eq!(eval_one("(max 1.0 (/ 0.0 0.0))"), host_invalid_nan_result());
}

#[test]
fn min_propagates_nan_in_middle() {
    // GNU: (min 1.0 2.0 (/ 0.0 0.0) 3.0) => the host's default NaN
    assert_eq!(
        eval_one("(min 1.0 2.0 (/ 0.0 0.0) 3.0)"),
        host_invalid_nan_result()
    );
}

#[test]
fn max_with_integer_accumulator_and_nan_returns_float_nan() {
    // GNU: (max 5 (/ 0.0 0.0)) => the host's default NaN (a float, not 5)
    assert_eq!(eval_one("(max 5 (/ 0.0 0.0))"), host_invalid_nan_result());
    // The returned value must be a float.
    assert_eq!(eval_one("(type-of (max 5 (/ 0.0 0.0)))"), "OK float");
}

#[test]
fn max_nan_first_still_propagates() {
    // GNU: (max (/ 0.0 0.0) 1.0) => the host's default NaN
    assert_eq!(eval_one("(max (/ 0.0 0.0) 1.0)"), host_invalid_nan_result());
}

#[test]
fn min_nan_first_still_propagates() {
    // GNU: (min (/ 0.0 0.0) 1.0) => the host's default NaN
    assert_eq!(eval_one("(min (/ 0.0 0.0) 1.0)"), host_invalid_nan_result());
}

#[test]
fn max_min_without_nan_return_unchanged_argument() {
    // No NaN present: the winning argument is returned verbatim, not
    // coerced to float just because a float was an argument.
    // GNU: (max 1 2.0 3) => 3 ; (min 1 2.0 3) => 1 ; (max 3 2 1) => 3
    assert_eq!(eval_one("(max 1 2.0 3)"), "OK 3");
    assert_eq!(eval_one("(min 1 2.0 3)"), "OK 1");
    assert_eq!(eval_one("(max 3 2 1)"), "OK 3");
    assert_eq!(eval_one("(min 1 2 3)"), "OK 1");
    // A float winner stays a float.
    assert_eq!(eval_one("(max 1 2.5 2)"), "OK 2.5");
}

// -----------------------------------------------------------------------
// Bug B: integer-vs-float comparison must be EXACT (no lossy coercion of
// the integer to a double before comparing).
// -----------------------------------------------------------------------

#[test]
fn eq_fixnum_vs_float_exact_beyond_2_pow_53() {
    // 2^53 + 1 is not representable as a double; float() rounds to 2^53.
    // GNU: (= (+ (expt 2 53) 1) (float (+ (expt 2 53) 1))) => nil
    assert_eq!(
        eval_one("(= (+ (expt 2 53) 1) (float (+ (expt 2 53) 1)))"),
        "OK nil"
    );
}

#[test]
fn gt_integer_vs_float_exact_beyond_2_pow_53() {
    // GNU: (> (1+ (expt 2 53)) 9007199254740992.0) => t
    assert_eq!(eval_one("(> (1+ (expt 2 53)) 9007199254740992.0)"), "OK t");
}

#[test]
fn eq_most_positive_fixnum_vs_its_float_is_nil() {
    // most-positive-fixnum (2^61-1) does not survive a float round-trip.
    // GNU: (= most-positive-fixnum (float most-positive-fixnum)) => nil
    assert_eq!(
        eval_one("(= most-positive-fixnum (float most-positive-fixnum))"),
        "OK nil"
    );
}

#[test]
fn small_integer_vs_float_still_compares_correctly() {
    // Sanity: ordinary in-range comparisons are unchanged.
    assert_eq!(eval_one("(= 2 2.0)"), "OK t");
    assert_eq!(eval_one("(< 2 2.5)"), "OK t");
    assert_eq!(eval_one("(> 3 2.5)"), "OK t");
    assert_eq!(eval_one("(<= 2 2.0)"), "OK t");
    assert_eq!(eval_one("(>= 2 2.0)"), "OK t");
    // NaN comparisons are all false except /=.
    assert_eq!(eval_one("(= 1 (/ 0.0 0.0))"), "OK nil");
    assert_eq!(eval_one("(/= 1 (/ 0.0 0.0))"), "OK t");
    assert_eq!(eval_one("(< 1 (/ 0.0 0.0))"), "OK nil");
}

#[test]
fn bignum_vs_float_comparison_stays_exact() {
    // The refactored arithcompare float-branch must keep handling
    // bignum-vs-float exactly (was already correct; guard the path).
    // GNU: (< (expt 10 30) 1.0e40) => t ; (> (expt 10 30) 1.0e20) => t
    assert_eq!(eval_one("(< (expt 10 30) 1.0e40)"), "OK t");
    assert_eq!(eval_one("(> (expt 10 30) 1.0e20)"), "OK t");
    // GNU: (= (expt 2 70) (expt 2.0 70)) => t
    assert_eq!(eval_one("(= (expt 2 70) (expt 2.0 70))"), "OK t");
    // max/min over bignum + float still pick the right value.
    // GNU: (max 1.0e40 (expt 10 30)) => 1e+40 ; (min (expt 10 30) 5) => 5
    assert_eq!(eval_one("(max 1.0e40 (expt 10 30))"), "OK 1e+40");
    assert_eq!(eval_one("(min (expt 10 30) 5)"), "OK 5");
}

// -----------------------------------------------------------------------
// A NaN against a non-number.  GNU `arithcompare` settles the other
// operand's type before its NaN rule: the isnan test sits inside the
// bignum arm and a non-number signals first (data.c:2760-2773, 2814,
// 2847, 2850), on either side of the NaN.
// -----------------------------------------------------------------------

#[test]
fn nan_compared_with_a_non_number_signals_with_nan_first() {
    // GNU: (< (/ 0.0 0.0) nil) signals (wrong-type-argument number-or-marker-p nil)
    for op in ["<", "<=", "=", "/=", ">", ">="] {
        assert_eq!(
            eval_one(&format!("({op} (/ 0.0 0.0) nil)")),
            "ERR (wrong-type-argument (number-or-marker-p nil))"
        );
    }
    // GNU: (< (/ 0.0 0.0) t) ; (< (/ 0.0 0.0) "s")
    assert_eq!(
        eval_one("(< (/ 0.0 0.0) t)"),
        "ERR (wrong-type-argument (number-or-marker-p t))"
    );
    assert_eq!(
        eval_one("(< (/ 0.0 0.0) \"s\")"),
        "ERR (wrong-type-argument (number-or-marker-p \"s\"))"
    );
}

#[test]
fn nan_compared_with_a_non_number_signals_with_nan_second() {
    // GNU: (< nil (/ 0.0 0.0)) signals (wrong-type-argument number-or-marker-p nil)
    for op in ["<", "<=", "=", "/=", ">", ">="] {
        assert_eq!(
            eval_one(&format!("({op} nil (/ 0.0 0.0))")),
            "ERR (wrong-type-argument (number-or-marker-p nil))"
        );
    }
    // GNU: (< t (/ 0.0 0.0)) ; (< "s" (/ 0.0 0.0))
    assert_eq!(
        eval_one("(< t (/ 0.0 0.0))"),
        "ERR (wrong-type-argument (number-or-marker-p t))"
    );
    assert_eq!(
        eval_one("(< \"s\" (/ 0.0 0.0))"),
        "ERR (wrong-type-argument (number-or-marker-p \"s\"))"
    );
}

#[test]
fn nan_compared_with_a_number_or_marker_stays_false() {
    // The NaN rule proper (data.c:2762, 2821) and the float-vs-fixnum arms:
    // every relation is false on either side, only /= passes.
    for op in ["<", "<=", "=", ">", ">="] {
        assert_eq!(eval_one(&format!("({op} (/ 0.0 0.0) 0)")), "OK nil");
        assert_eq!(eval_one(&format!("({op} 0 (/ 0.0 0.0))")), "OK nil");
    }
    assert_eq!(eval_one("(/= (/ 0.0 0.0) 0)"), "OK t");
    assert_eq!(eval_one("(/= 0 (/ 0.0 0.0))"), "OK t");
    // A bignum and a marker are numbers for this rule.
    // GNU: (< (/ 0.0 0.0) (1+ most-positive-fixnum)) => nil
    assert_eq!(
        eval_one("(< (/ 0.0 0.0) (1+ most-positive-fixnum))"),
        "OK nil"
    );
    assert_eq!(
        eval_one("(< (1+ most-positive-fixnum) (/ 0.0 0.0))"),
        "OK nil"
    );
    // GNU: (with-temp-buffer (insert "abc") (< (/ 0.0 0.0) (point-marker))) => nil
    // (the unit runtime has a current buffer; `with-temp-buffer` is Lisp).
    assert_eq!(
        eval_one("(progn (erase-buffer) (insert \"abc\") (< (/ 0.0 0.0) (point-marker)))"),
        "OK nil"
    );
    assert_eq!(
        eval_one("(progn (erase-buffer) (insert \"abc\") (< (point-marker) (/ 0.0 0.0)))"),
        "OK nil"
    );
}
