//! Argument access for GNU optional-argument conventions.
//!
//! GNU eval.c:2640-2691 distinguishes fixed subrs, whose missing slots are
//! padded with nil, from MANY subrs, which receive their actual argument count.
//! Use [`LispArgsExt::optional`] when a parameter treats nil as its default.
//! Keep the original argument vector intact: a MANY protocol can use its exact
//! length, as `sort` does in fns.c:2469-2476 to select its legacy two-argument
//! form. [`LispArgsExt::supplied`] preserves an individual raw nil value when
//! reading such a protocol; it does not normalize or change the vector's count.
//!
//! Source references are GNU Emacs 31.1, commit
//! a360712c9d272d950d8d8255ef74570f7e90b7d9.

use crate::value::Value;

/// Explicit access to defaulted optionals or raw argument-vector entries.
///
/// These methods copy tagged values. They allocate nothing, and apply equally
/// to slices and dereferenceable containers such as Vec and SmallVec.
pub trait LispArgsExt {
    /// Return the argument when present and non-nil; omission and nil both
    /// select the caller's default. Zero and t remain present values.
    fn optional(&self, index: usize) -> Option<Value>;

    /// Return the raw argument when its index exists, preserving explicit nil.
    /// Use only where the primitive's GNU contract needs the original vector.
    fn supplied(&self, index: usize) -> Option<Value>;
}

impl LispArgsExt for [Value] {
    #[inline]
    fn optional(&self, index: usize) -> Option<Value> {
        self.get(index).copied().filter(|value| !value.is_nil())
    }

    #[inline]
    fn supplied(&self, index: usize) -> Option<Value> {
        self.get(index).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::LispArgsExt;
    use crate::value::Value;
    use smallvec::SmallVec;

    fn assert_argument_contract(args: &[Value]) {
        assert_eq!(args.optional(0), None);
        assert_eq!(args.supplied(0), Some(Value::NIL));
        assert_eq!(args.optional(1), Some(Value::fixnum(0)));
        assert_eq!(args.supplied(1), Some(Value::fixnum(0)));
        assert_eq!(args.optional(2), Some(Value::T));
        assert_eq!(args.supplied(2), Some(Value::T));
        for missing in [3, usize::MAX] {
            assert_eq!(args.optional(missing), None);
            assert_eq!(args.supplied(missing), None);
        }
    }

    #[test]
    fn slice_optional_defaults_preserve_zero_and_t() {
        let args = [Value::NIL, Value::fixnum(0), Value::T];
        assert_argument_contract(&args);
        let empty: &[Value] = &[];
        assert_eq!(empty.optional(0), None);
        assert_eq!(empty.supplied(0), None);
        assert_eq!(empty.optional(usize::MAX), None);
        assert_eq!(empty.supplied(usize::MAX), None);
    }

    #[test]
    fn vec_uses_slice_argument_contract() {
        let args = vec![Value::NIL, Value::fixnum(0), Value::T];
        assert_argument_contract(&args);
        // Exercise method resolution through Vec's slice dereference too.
        assert_eq!(args.optional(0), None);
        assert_eq!(args.supplied(0), Some(Value::NIL));
    }

    #[test]
    fn smallvec_uses_slice_argument_contract() {
        let args: SmallVec<[Value; 4]> = [Value::NIL, Value::fixnum(0), Value::T]
            .into_iter()
            .collect();
        assert_argument_contract(&args);
        assert_eq!(args.optional(1), Some(Value::fixnum(0)));
        assert_eq!(args.supplied(0), Some(Value::NIL));
    }
}
