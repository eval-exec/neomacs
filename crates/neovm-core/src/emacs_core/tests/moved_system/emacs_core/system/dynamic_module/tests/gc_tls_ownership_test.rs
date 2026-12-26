use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::data::dynamic_module_registry::emacs_value;
use neovm_system::emacs_core::dynamic_module::*;
use neovm_value::value::Value;

struct Environment {
    env: Box<emacs_env>,
    private: Box<emacs_env_private>,
}

impl Environment {
    fn new() -> Self {
        let mut private = Box::new(emacs_env_private {
            pending_non_local_exit: emacs_funcall_exit::Return,
            non_local_exit_symbol: Value::NIL,
            non_local_exit_data: Value::NIL,
            storage: emacs_value_storage::new(),
            affinity: neovm_value::tagged::header::ModuleThreadAffinity::EvaluatorThread,
        });
        let mut env = Box::new(unsafe { std::mem::zeroed::<emacs_env>() });
        unsafe { initialize_environment(&mut *env, &mut *private) };
        Self { env, private }
    }

    fn global_ref(&mut self, value: Value) -> GlobalReference {
        let local = unsafe { lisp_to_value(&mut *self.env, value) };
        let reference = unsafe { module_make_global_ref(&mut *self.env, local) };
        assert!(!reference.is_null());
        GlobalReference(reference)
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        finalize_storage(&mut self.private.storage);
    }
}

struct GlobalReference(emacs_value);

impl Drop for GlobalReference {
    fn drop(&mut self) {
        unsafe { module_free_global_ref(std::ptr::null_mut(), self.0) };
    }
}

fn roots_for(ctx: &Context) -> Vec<Value> {
    let mut roots = Vec::new();
    neovm_eval::test_support::authority::dynamic_module_registry_gc_roots_for_test(ctx, &mut roots);
    collect_dynamic_module_gc_roots(&mut roots, ctx.tagged_heap().tagged_heap_identity());
    roots
}

#[test]
fn gc_tls_ownership_module_global_refs_exclude_a_dropped_heap() {
    let (old, reference) = {
        let ctx = crate::emacs_core::eval_hook_installers::new_context();
        let mut env = Environment::new();
        let value = Value::vector(vec![Value::fixnum(42)]);
        let reference = env.global_ref(value);
        assert!(
            roots_for(&ctx)
                .iter()
                .any(|root| root.bits() == value.bits())
        );
        (value, reference)
    };
    assert!(unsafe { value_to_lisp(reference.0) }.is_nil());
    let mut next = crate::emacs_core::eval_hook_installers::new_context();
    assert!(
        !roots_for(&next)
            .iter()
            .any(|root| root.bits() == old.bits()),
        "a module global reference outlived its Context heap"
    );
    next.gc_collect_exact();
    drop(reference);
}

#[test]
fn gc_tls_ownership_module_global_refs_preserve_each_live_heap() {
    let first = crate::emacs_core::eval_hook_installers::new_context();
    let mut env = Environment::new();
    let a = Value::vector(vec![Value::fixnum(1)]);
    let a_ref = env.global_ref(a);
    let parked_first = first.park_for_test();
    let mut second = crate::emacs_core::eval_hook_installers::new_context();
    let b = Value::vector(vec![Value::fixnum(2)]);
    let b_ref = env.global_ref(b);
    assert!(
        roots_for(&second)
            .iter()
            .all(|root| second.tagged_heap().owns_heap_value_for_test(*root)),
        "module global references from the first Context are roots of the second heap"
    );
    second.gc_collect_exact();
    let parked_second = second.park_for_test();
    let mut first = parked_first.resume_for_test().expect("resume first");
    first.setup_thread_locals();
    assert!(roots_for(&first).iter().any(|root| root.bits() == a.bits()));
    assert!(!roots_for(&first).iter().any(|root| root.bits() == b.bits()));
    first.gc_collect_exact();
    assert_eq!(a.as_vector_data().unwrap().at(0), Value::fixnum(1));
    assert_eq!(b.as_vector_data().unwrap().at(0), Value::fixnum(2));
    drop((a_ref, b_ref));
    assert!(roots_for(&first).is_empty());
    drop(first);
    let second = parked_second.resume_for_test().expect("resume second");
    assert!(roots_for(&second).is_empty());
}

#[test]
fn gc_tls_ownership_module_active_environment_excludes_another_live_heap() {
    let first = crate::emacs_core::eval_hook_installers::new_context();
    let mut env = Environment::new();
    let value = Value::vector(vec![Value::fixnum(42)]);
    unsafe {
        lisp_to_value(&mut *env.env, value);
    }
    env.private.non_local_exit_data = Value::list(vec![value]);
    let active = unsafe { ActiveModuleEnv::push(&mut *env.private) };
    assert!(
        roots_for(&first)
            .iter()
            .any(|root| root.bits() == value.bits())
    );
    let parked_first = first.park_for_test();
    let mut second = crate::emacs_core::eval_hook_installers::new_context();
    assert!(
        roots_for(&second)
            .iter()
            .all(|root| second.tagged_heap().owns_heap_value_for_test(*root)),
        "an active module arena belongs to the first heap"
    );
    second.gc_collect_exact();
    drop(second);
    let mut first = parked_first.resume_for_test().expect("resume first");
    first.setup_thread_locals();
    first.gc_collect_exact();
    assert_eq!(value.as_vector_data().unwrap().at(0), Value::fixnum(42));
    drop(active);
}

#[test]
fn gc_tls_ownership_module_overflow_arena_values_are_gc_roots() {
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
    let mut env = Environment::new();
    let mut last = Value::NIL;
    for index in 0..(VALUE_FRAME_SIZE + 1) {
        last = Value::vector(vec![Value::fixnum(index as i64)]);
        unsafe {
            lisp_to_value(&mut *env.env, last);
        }
    }
    let active = unsafe { ActiveModuleEnv::push(&mut *env.private) };
    assert!(
        roots_for(&ctx)
            .iter()
            .any(|root| root.bits() == last.bits()),
        "active module root traversal skipped an overflow value-arena frame"
    );
    ctx.gc_collect_exact();
    assert_eq!(
        last.as_vector_data().unwrap().at(0),
        Value::fixnum(VALUE_FRAME_SIZE as i64)
    );
    drop(active);
}

#[test]
fn gc_tls_ownership_module_global_refs_keep_equal_but_distinct_objects() {
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
    let mut env = Environment::new();
    let a = Value::vector(vec![Value::fixnum(42)]);
    let b = Value::vector(vec![Value::fixnum(42)]);
    assert_ne!(a.bits(), b.bits());
    let a_ref = env.global_ref(a);
    let b_ref = env.global_ref(b);
    assert_ne!(
        a_ref.0, b_ref.0,
        "module global references collapsed equal but distinct Lisp objects"
    );
    assert_eq!(unsafe { value_to_lisp(a_ref.0) }.bits(), a.bits());
    assert_eq!(unsafe { value_to_lisp(b_ref.0) }.bits(), b.bits());
    ctx.gc_collect_exact();
    assert_eq!(a.as_vector_data().unwrap().at(0), Value::fixnum(42));
    assert_eq!(b.as_vector_data().unwrap().at(0), Value::fixnum(42));
    drop((a_ref, b_ref));
}

#[test]
fn gc_tls_ownership_module_global_refs_follow_owner_context_reactivation() {
    let first = crate::emacs_core::eval_hook_installers::new_context();
    let mut env = Environment::new();
    let value = Value::vector(vec![Value::fixnum(42)]);
    let reference = env.global_ref(value);
    drop(env);
    let parked_first = first.park_for_test();
    let mut second = crate::emacs_core::eval_hook_installers::new_context();
    second.gc_collect_exact();
    let parked_second = second.park_for_test();
    let mut first = parked_first.resume_for_test().expect("resume first");
    first.setup_thread_locals();
    assert!(
        roots_for(&first)
            .iter()
            .any(|root| root.bits() == value.bits()),
        "module global references lost their owning Context after activation"
    );
    first.gc_collect_exact();
    assert_eq!(value.as_vector_data().unwrap().at(0), Value::fixnum(42));
    drop(first);
    assert!(unsafe { value_to_lisp(reference.0) }.is_nil());
    let mut second = parked_second.resume_for_test().expect("resume second");
    second.setup_thread_locals();
    second.gc_collect_exact();
    drop(reference);
}
