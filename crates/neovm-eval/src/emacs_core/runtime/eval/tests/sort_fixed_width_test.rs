//! Buffered comparisons cannot bypass a finite alias's physical NIL suffix.
use super::*;
use crate::emacs_core::subr::{SubrArity, SubrSpec};

#[test]
fn fixed_physical_width_sort_numeric_proof_rejects_missing_slots() {
    let _ctx = Context::new(crate::test_utils::unit_runtime());
    let entry = |max_args| SubrEntry {
        function: Some(SubrFn::ManySlice(builtins::builtin_num_lt_slice)),
        min_args: 1,
        max_args,
        dispatch_kind: SubrDispatchKind::Builtin,
        interactive_spec: None,
    };
    for width in 3..=8 {
        assert!(
            VerifiedBufferedSortBody::verify(BufferedSortBody::NumericLessp, &entry(Some(width)))
                .is_none(),
            "a two-argument comparison must not bypass physical width {width}",
        );
    }
    for maximum in [None, Some(2), Some(9)] {
        assert!(
            VerifiedBufferedSortBody::verify(BufferedSortBody::NumericLessp, &entry(maximum))
                .is_some(),
            "the two supplied values are complete for maximum {maximum:?}",
        );
    }
}

#[test]
fn fixed_physical_width_sort_finite_numeric_alias_observes_nil_suffix() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::native(
        "sort-fixed-width-numeric-alias",
        SubrFn::ManySlice(builtins::builtin_num_lt_slice),
        SubrArity::new(1, Some(3)),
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
        crate::emacs_core::print::print_value(&result).into_lisp_text(),
        "((wrong-type-argument number-or-marker-p) (1 2 3))",
    );
}
