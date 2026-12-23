//! Buffered comparisons cannot bypass a finite alias's physical NIL suffix.
use super::*;
use crate::emacs_core::subr::{FixedMin3, SubrSpec};

#[test]
fn fixed_physical_width_sort_numeric_proof_rejects_finite_max_args() {
    let _ctx = Context::new(crate::test_utils::unit_runtime());
    let entry = |max_args| SubrEntry {
        function: Some(SubrFn::ManySlice(builtins::builtin_num_lt_slice)),
        min_args: 1,
        max_args,
        dispatch_kind: SubrDispatchKind::Builtin,
        interactive_spec: None,
    };
    for width in 0..=9 {
        assert!(
            VerifiedBufferedSortBody::verify(BufferedSortBody::NumericLessp, &entry(Some(width)))
                .is_none(),
            "NumericLessp proof only accepts genuine variadic ManySlice entries, not max={width}",
        );
    }
    assert!(
        VerifiedBufferedSortBody::verify(BufferedSortBody::NumericLessp, &entry(None)).is_some(),
        "genuine variadic `<` must verify",
    );
}

#[test]
fn fixed_physical_width_sort_finite_numeric_alias_observes_nil_suffix() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::fixed3(
        "sort-fixed-width-numeric-alias",
        |ctx, a0, a1, a2| builtins::builtin_num_lt_slice(ctx, &[a0, a1, a2]),
        FixedMin3::One,
    ));
    let result = ctx
        .eval_str(
            "(list
               (condition-case err
                   (sort (list 3 1 2) #'sort-fixed-width-numeric-alias)
                 (error (list (car err) (car (cdr err)))))
               (sort (list 3 1 2) #'<))",
        )
        .expect("public sort on finite alias and genuine MANY control");
    assert_eq!(
        crate::emacs_core::print::print_value(&result),
        "((wrong-type-argument number-or-marker-p) (1 2 3))",
    );
}
