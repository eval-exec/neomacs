#[doc(hidden)]
pub(crate) use super::{FixedMin2, NativeFn, NoEvalPolicy, SubrArity, SubrSpec, no_eval_policy};
use super::{FixedMin7, FixedMin8};
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::subr_abi::SubrFn;
use neovm_value::intern::intern;
use neovm_value::value::Value;

#[path = "subrs.rs"]
mod subrs;

// W-REG R0: the additive crate-private batch form.
#[path = "crate_private/subrs.rs"]
mod crate_private;

fn zero(_ctx: &mut Context) -> neovm_value::error::EvalResult {
    Ok(Value::NIL)
}

fn two(_ctx: &mut Context, left: Value, _right: Value) -> neovm_value::error::EvalResult {
    Ok(left)
}

fn vector(_ctx: &mut Context, arguments: Vec<Value>) -> neovm_value::error::EvalResult {
    Ok(arguments.into_iter().next().unwrap_or(Value::NIL))
}

const OPTIONAL_TWO_SLOT: SubrSpec = SubrSpec::fixed2("test-optional-two-slot", two, FixedMin2::One);

#[test]
fn compiled_subr_batch_is_the_executable_declaration_catalog() {
    assert_eq!(
        subrs::SUBRS.owner(),
        "neovm_eval::emacs_core::subr::tests::subrs"
    );
    assert!(subrs::SUBRS.source_file().ends_with("tests/subrs.rs"));
    assert_eq!(subrs::SUBRS.specs().len(), 1);

    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    subrs::register_subrs(&mut ctx);
    let value = ctx
        .eval_str("(test-batch-zero)")
        .expect("the catalog should install its declaration");
    assert!(value.is_nil());
}

/// W-REG R0: the crate-private form declares the same compiled batch and
/// registrar, visible inside the owning crate but with no public `SUBRS`.
#[test]
fn crate_private_batch_form_is_crate_visible_and_installable() {
    assert_eq!(
        crate_private::SUBRS.owner(),
        "neovm_eval::emacs_core::subr::tests::crate_private"
    );
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    crate_private::register_subrs(&mut ctx);
    let value = ctx
        .eval_str("(wreg-crate-private-probe)")
        .expect("the crate-private catalog should install its declaration");
    assert!(value.is_nil());
}

#[test]
fn vector_abi_does_not_imply_unbounded_lisp_arity() {
    let spec = SubrSpec::new(
        "test-fixed-vector",
        NativeFn::ContextVec(vector),
        SubrArity::new(1, Some(2)),
    );

    assert!(matches!(spec.function(), Some(SubrFn::Many(_))));
    assert_eq!(spec.arity(), SubrArity::new(1, Some(2)));
}

#[test]
fn fixed_native_function_derives_its_maximum_arity() {
    let spec = OPTIONAL_TWO_SLOT;

    assert!(matches!(spec.function(), Some(SubrFn::A2(_))));
    assert_eq!(spec.arity(), SubrArity::new(1, Some(2)));
}

#[test]
fn fixed_seven_and_eight_slot_entries_preserve_nil_defaults_and_original_arity() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::fixed7(
        "test-seven-slots",
        |_ctx, a, b, c, d, e, f, g| Ok(Value::list(vec![a, b, c, d, e, f, g])),
        FixedMin7::Six,
    ));
    ctx.register_subr(SubrSpec::fixed8(
        "test-eight-slots",
        |_ctx, a, b, c, d, e, f, g, h| Ok(Value::list(vec![a, b, c, d, e, f, g, h])),
        FixedMin8::Seven,
    ));
    let result = ctx
        .eval_str(
            "(list (subr-arity (symbol-function 'test-seven-slots))
               (subr-arity (symbol-function 'test-eight-slots))
               (test-seven-slots 1 2 3 4 5 6)
               (test-seven-slots 1 2 3 4 5 6 nil)
               (test-eight-slots 1 2 3 4 5 6 7)
               (test-eight-slots 1 2 3 4 5 6 7 8)
               (funcall 'test-seven-slots 1 2 3 4 5 6)
               (apply 'test-eight-slots '(1 2 3 4 5 6 7))
               (condition-case err (test-seven-slots 1 2 3 4 5)
                 (wrong-number-of-arguments (nth 2 err)))
               (condition-case err (test-eight-slots 1 2 3 4 5 6 7 8 9)
                 (wrong-number-of-arguments (nth 2 err))))",
        )
        .expect("fixed7/8 should use the ordinary Lisp call boundary");
    assert_eq!(
        crate::emacs_core::print::print_value(&result).into_lisp_text(),
        "((6 . 7) (7 . 8) (1 2 3 4 5 6 nil) (1 2 3 4 5 6 nil) (1 2 3 4 5 6 7 nil) (1 2 3 4 5 6 7 8) (1 2 3 4 5 6 nil) (1 2 3 4 5 6 7 nil) 5 9)"
    );
}

#[test]
fn registering_a_spec_installs_its_declared_metadata_and_function() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::fixed0("test-zero", zero));

    let value = ctx
        .eval_str("(list (subr-arity (symbol-function 'test-zero)) (test-zero))")
        .expect("registered subr should be callable from Lisp");

    assert_eq!(
        crate::emacs_core::print::print_value(&value).into_lisp_text(),
        "((0 . 0) nil)"
    );
}

#[test]
fn registered_spec_is_authoritative_even_for_a_known_compatibility_name() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::fixed0("message", zero));

    let arity = ctx
        .eval_str("(subr-arity (symbol-function 'message))")
        .expect("subr-arity should observe the descriptor");

    assert_eq!(
        crate::emacs_core::print::print_value(&arity).into_lisp_text(),
        "(0 . 0)"
    );
}

#[test]
fn registering_a_spec_replaces_its_previous_no_eval_policy() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let name = "test-authoritative-no-eval-policy";
    ctx.register_subr(SubrSpec::fixed0(name, zero).requires_eval_state());
    assert_eq!(
        no_eval_policy(intern(name)),
        NoEvalPolicy::RequiresEvalState
    );

    ctx.register_subr(SubrSpec::fixed0(name, zero));
    assert_eq!(no_eval_policy(intern(name)), NoEvalPolicy::Native);
}
