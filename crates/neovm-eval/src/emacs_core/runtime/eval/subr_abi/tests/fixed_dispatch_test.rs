//! The resolved subr's physical width survives argument-side registration.
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use neovm_value::error::EvalResult;
use neovm_value::value::Value;

fn operands(_: &mut Context, args: Vec<Value>) -> EvalResult {
    Ok(Value::list(args))
}

fn slice_operands(_: &mut Context, args: &[Value]) -> EvalResult {
    Ok(Value::list(args.to_vec()))
}

fn plain_operands(args: Vec<Value>) -> EvalResult {
    Ok(Value::list(args))
}

#[test]
fn fixed_dispatch_legacy_source_funcall_apply_and_callback_slots() {
    use crate::emacs_core::eval::CheckedNativeCallback;
    for function in [
        NativeFn::ContextVec(operands),
        NativeFn::ContextSlice(slice_operands),
        NativeFn::NoContextVec(plain_operands),
    ] {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        ctx.register_subr(SubrSpec::new(
            "fixed-dispatch-legacy-operands",
            function,
            SubrArity::new(1, Some(3)),
        ));
        for form in [
            "(fixed-dispatch-legacy-operands 42)",
            "(funcall 'fixed-dispatch-legacy-operands 42)",
            "(apply 'fixed-dispatch-legacy-operands '(42))",
        ] {
            let result = ctx.eval_str(form).expect("valid optional native call");
            assert_eq!(
                print_value(&result).into_lisp_text(),
                "(42 nil nil)",
                "{form}"
            );
        }
        let subr = ctx
            .obarray()
            .symbol_function("fixed-dispatch-legacy-operands")
            .unwrap();
        let proof = CheckedNativeCallback::resolve(subr, 1).unwrap();
        let epoch = ctx.obarray().function_epoch();
        let result = ctx
            .apply1_checked_subr(
                Value::symbol("fixed-dispatch-legacy-operands"),
                subr,
                epoch,
                proof,
                Value::fixnum(42),
            )
            .expect("valid cached Rust callback");
        assert_eq!(print_value(&result).into_lisp_text(), "(42 nil nil)");
    }
}

fn replace_width(ctx: &mut Context) -> EvalResult {
    // Same entrypoint, different public arity. Both must remain frozen for
    // the outer call; a late name lookup would wrongly pass only one slot.
    ctx.register_subr(SubrSpec::new(
        "fixed-dispatch-frozen-width",
        NativeFn::ContextVec(operands),
        SubrArity::new(1, None),
    ));
    Ok(Value::fixnum(42))
}

#[test]
fn fixed_dispatch_freezes_width_before_argument_registration() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::new(
        "fixed-dispatch-frozen-width",
        NativeFn::ContextVec(operands),
        SubrArity::new(1, Some(3)),
    ));
    ctx.register_subr(SubrSpec::fixed0(
        "fixed-dispatch-replace-width",
        replace_width,
    ));
    let result = ctx
        .eval_str("(fixed-dispatch-frozen-width (fixed-dispatch-replace-width))")
        .expect("the already resolved native function runs");
    assert_eq!(print_value(&result).into_lisp_text(), "(42 nil nil)");
    let next = ctx
        .eval_str("(fixed-dispatch-frozen-width 7)")
        .expect("the following call sees the replacement MANY entry");
    assert_eq!(print_value(&next).into_lisp_text(), "(7)");
}

fn collect_live_suffix_after_gc(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    let payload = args[1];
    // Detach the newly supplied source form before exact collection. Its
    // evaluated value remains in the full physical operand span even though
    // the backtrace exposes only the original one-argument call.
    ctx.eval_str("(setcdr (cdr fixed-dispatch-growing-form) nil)")
        .expect("detach the live source tail");
    let old_stack = std::mem::take(&mut ctx.bc_buf);
    let new_stack = old_stack.clone();
    assert_ne!(new_stack.as_ptr(), old_stack.as_ptr());
    ctx.bc_buf = new_stack;
    drop(old_stack);
    ctx.gc_collect_exact();
    assert!(ctx.tagged_heap.owns_heap_value_for_test(payload));
    Ok(Value::list(args))
}

#[test]
fn fixed_dispatch_live_suffix_survives_exact_gc_beyond_visible_frame() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::new(
        "fixed-dispatch-growing",
        NativeFn::ContextVec(collect_live_suffix_after_gc),
        SubrArity::new(1, Some(3)),
    ));
    let before = ctx.gc_count;
    let result = ctx
        .eval_str(
            "(progn
           (defvar fixed-dispatch-growing-form nil)
           (setq fixed-dispatch-growing-form
                 '(fixed-dispatch-growing
                   (progn
                     (setcdr (cdr fixed-dispatch-growing-form)
                             (list (list 'quote (list 71))))
                     42)))
           (eval fixed-dispatch-growing-form))",
        )
        .expect("the live extra slot stays rooted during native reentry");
    assert!(ctx.gc_count > before);
    assert_eq!(print_value(&result).into_lisp_text(), "(42 (71) nil)");
}
