use super::*;
use crate::emacs_core::eval::Context;

fn roots_for(ctx: &Context) -> Vec<Value> {
    let mut roots = Vec::new();
    collect_hash_table_test_registry_gc_roots(&ctx.hash_table_test_registry, &mut roots);
    roots
}

fn register_alias(ctx: &mut Context) -> Value {
    let cmp = ctx
        .eval_str("(lambda (a b) (eq a b))")
        .expect("create comparison closure");
    ctx.push_eval_temp_root(cmp);
    let hash = ctx.eval_str("(lambda (a) 1)").expect("create hash closure");
    ctx.push_eval_temp_root(hash);
    builtin_define_hash_table_test(vec![Value::symbol("gc-tls-custom"), cmp, hash])
        .expect("register pure-dispatch hash table test alias");
    ctx.eval_str("(define-hash-table-test 'gc-tls-custom (lambda (a b) (eq a b)) (lambda (a) 1))")
        .expect("define Lisp plist hash table test");
    lookup_hash_table_test_alias("gc-tls-custom")
        .unwrap()
        .user_cmp_function
        .unwrap()
}

#[test]
fn gc_tls_ownership_hash_alias_reset_discards_a_dropped_heap() {
    let old = {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        let old = register_alias(&mut ctx);
        assert!(roots_for(&ctx).iter().any(|root| root.bits() == old.bits()));
        old
    };
    let mut next = Context::new(crate::test_utils::unit_runtime());
    assert!(
        !roots_for(&next)
            .iter()
            .any(|root| root.bits() == old.bits())
    );
    assert!(lookup_hash_table_test_alias("gc-tls-custom").is_none());
    next.gc_collect_exact();
}

#[test]
fn gc_tls_ownership_hash_alias_roots_exclude_another_live_heap() {
    let first = Context::new(crate::test_utils::unit_runtime());
    let parked_first = first.park_for_test();
    let mut second = Context::new(crate::test_utils::unit_runtime());
    let value = register_alias(&mut second);
    assert!(
        roots_for(&second)
            .iter()
            .any(|root| root.bits() == value.bits())
    );
    let parked_second = second.park_for_test();
    let mut first = parked_first.resume_for_test().expect("resume first");
    assert!(
        roots_for(&first)
            .iter()
            .all(|root| first.tagged_heap.owns_heap_value_for_test(*root)),
        "custom hash functions from the second Context are roots of the first heap"
    );
    first.gc_collect_exact();
    drop(first);
    let mut second = parked_second.resume_for_test().expect("resume second");
    second.gc_collect_exact();
    assert_eq!(second.eval_str("(let ((h (make-hash-table :test 'gc-tls-custom))) (puthash 'x 42 h) (gethash 'x h))").unwrap(), Value::fixnum(42));
}

#[test]
fn gc_tls_ownership_hash_aliases_follow_context_swaps() {
    let mut first = Context::new(crate::test_utils::unit_runtime());
    let a = register_alias(&mut first);
    let parked_first = first.park_for_test();
    let mut second = Context::new(crate::test_utils::unit_runtime());
    let b = register_alias(&mut second);
    let parked_second = second.park_for_test();
    let mut first = parked_first.resume_for_test().expect("resume first");
    assert_eq!(
        lookup_hash_table_test_alias("gc-tls-custom")
            .unwrap()
            .user_cmp_function
            .unwrap()
            .bits(),
        a.bits()
    );
    first.gc_collect_exact();
    drop(first);
    let mut second = parked_second.resume_for_test().expect("resume second");
    assert_eq!(
        lookup_hash_table_test_alias("gc-tls-custom")
            .unwrap()
            .user_cmp_function
            .unwrap()
            .bits(),
        b.bits()
    );
    second.gc_collect_exact();
}
