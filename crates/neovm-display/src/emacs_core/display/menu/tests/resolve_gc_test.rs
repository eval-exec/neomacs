use super::*;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::subr::{FixedMin4, SubrSpec};
use neovm_value::intern::intern;

#[test]
fn menu_property_roots_form_across_inhibit_redisplay_watcher_gc() {
    fn gc_watcher(ctx: &mut Context, args: &[Value]) -> EvalResult {
        if args.get(2) == Some(&Value::symbol("let")) {
            ctx.gc_collect_exact();
            for i in 0..128 {
                let _ = Value::string(format!("menu-watcher-churn-{i:04}"));
            }
            ctx.gc_collect_exact();
        }
        Ok(Value::NIL)
    }

    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    let inhibit = intern("inhibit-redisplay");
    ctx.register_subr(SubrSpec::fixed4(
        "menu-gc-watcher",
        |ctx, a0, a1, a2, a3| gc_watcher(ctx, &[a0, a1, a2, a3]),
        FixedMin4::Four,
    ));
    neovm_eval::emacs_core::advice::builtin_add_variable_watcher(
        &mut ctx,
        vec![
            Value::from_sym_id(inhibit),
            Value::symbol("menu-gc-watcher"),
        ],
    )
    .unwrap();

    // Fresh unrooted heap string form must survive GC inside `try_specbind(inhibit-redisplay, t)`.
    let form = Value::string("fresh-menu-label");
    let res = property(&mut ctx, form).unwrap();
    assert_eq!(
        res.as_lisp_string().unwrap().as_bytes(),
        b"fresh-menu-label"
    );
}
