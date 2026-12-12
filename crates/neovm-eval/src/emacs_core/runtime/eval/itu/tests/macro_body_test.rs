use super::{Context, ItuMode, ItuTrigger};
use crate::emacs_core::print::print_value;
use neovm_value::intern::intern;
use neovm_value::value::{LambdaData, LambdaParams, Value, list_to_vec};

fn eval_value(ctx: &mut Context, source: &str) -> Value {
    ctx.eval_str(source)
        .unwrap_or_else(|error| panic!("evaluating {source}: {error:?}"))
}

fn fixture() -> (Context, LambdaData) {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_itu_mode_for_test(Some(ItuMode::Off));
    eval_value(&mut ctx, "(setq itu-macro-body-seen nil)");
    let body = eval_value(
        &mut ctx,
        "'((setq itu-macro-body-seen (cons form itu-macro-body-seen))
           (list 'quote form))",
    );
    let expander = LambdaData {
        params: LambdaParams::simple(vec![intern("form")]),
        body: list_to_vec(&body).expect("literal macro body is a proper list"),
        env: None,
        docstring: None,
        doc_form: None,
        interactive: None,
    };
    (ctx, expander)
}

fn assert_expander_tiers_up(ctx: &mut Context, expander: Value) {
    ctx.obarray_mut()
        .set_symbol_function("itu-macro-body-probe", expander);
    ctx.set_itu_mode_for_test(Some(ItuMode::Verify));
    ctx.set_itu_trigger_for_test(Some(ItuTrigger::Call1));
    let before = ctx.itu_stats_for_test();

    let first = eval_value(ctx, "(itu-macro-body-probe (itu-macro-body-unevaluated 1))");
    assert_eq!(
        print_value(&first).into_lisp_text(),
        "(itu-macro-body-unevaluated 1)"
    );
    let compiled = ctx.itu_stats_for_test();
    assert_eq!(compiled.compiled, before.compiled + 1);

    let second = eval_value(ctx, "(itu-macro-body-probe (itu-macro-body-unevaluated 2))");
    assert_eq!(
        print_value(&second).into_lisp_text(),
        "(itu-macro-body-unevaluated 2)"
    );
    let reused = ctx.itu_stats_for_test();
    assert_eq!(reused.compiled, compiled.compiled);
    assert_eq!(reused.cache_hits, compiled.cache_hits + 1);

    let seen = eval_value(ctx, "itu-macro-body-seen");
    assert_eq!(
        print_value(&seen).into_lisp_text(),
        "((itu-macro-body-unevaluated 2) (itu-macro-body-unevaluated 1))"
    );
}

#[test]
fn cons_macro_expander_tiers_up_and_uses_replacement() {
    let (mut ctx, data) = fixture();
    // GNU byte-run.el's defmacro installs a (macro . expander) function cell.
    let expander = Value::cons(Value::symbol("macro"), Value::make_lambda(data));
    assert_expander_tiers_up(&mut ctx, expander);

    eval_value(
        &mut ctx,
        "(fset 'itu-macro-body-probe
               '(macro lambda (form)
                  (setq itu-macro-body-seen (cons form itu-macro-body-seen))
                  (list 'quote (cons 'redefined form))))",
    );
    let before = ctx.itu_stats_for_test().compiled;
    let result = eval_value(
        &mut ctx,
        "(itu-macro-body-probe (itu-macro-body-unevaluated 3))",
    );
    assert_eq!(
        print_value(&result).into_lisp_text(),
        "(redefined itu-macro-body-unevaluated 3)"
    );
    assert_eq!(ctx.itu_stats_for_test().compiled, before + 1);
    let seen = eval_value(&mut ctx, "itu-macro-body-seen");
    assert_eq!(
        print_value(&seen).into_lisp_text(),
        "((itu-macro-body-unevaluated 3) (itu-macro-body-unevaluated 2) (itu-macro-body-unevaluated 1))"
    );
}

#[test]
fn tagged_macro_expander_tiers_up() {
    let (mut ctx, data) = fixture();
    let expander = Value::make_macro(data);
    assert_expander_tiers_up(&mut ctx, expander);
}
