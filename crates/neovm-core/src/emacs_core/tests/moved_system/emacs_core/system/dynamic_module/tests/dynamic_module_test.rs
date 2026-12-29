use malachite::integer::Integer;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::data::dynamic_module_registry::emacs_value;
use neovm_system::emacs_core::dynamic_module::*;
use neovm_value::error::Flow;
use neovm_value::error::{FlowKind, FlowResultExt};
use neovm_value::intern::intern;
use neovm_value::value::Value;
use neovm_value::value::list_to_vec;
use std::ffi::c_void;
use std::panic::AssertUnwindSafe;

unsafe extern "C" fn dummy_module_function(
    _env: *mut emacs_env,
    _nargs: isize,
    _args: *mut emacs_value,
    _data: *mut c_void,
) -> emacs_value {
    std::ptr::null_mut()
}

struct TestEnv {
    env: Box<emacs_env>,
    priv_: Box<emacs_env_private>,
}

impl TestEnv {
    fn new() -> Self {
        let mut priv_ = Box::new(emacs_env_private {
            pending_non_local_exit: emacs_funcall_exit::Return,
            non_local_exit_symbol: Value::NIL,
            non_local_exit_data: Value::NIL,
            storage: emacs_value_storage::new(),
            affinity: neovm_value::tagged::header::ModuleThreadAffinity::EvaluatorThread,
        });
        let mut env = Box::new(unsafe { std::mem::zeroed::<emacs_env>() });
        let env_ptr = &mut *env as *mut emacs_env;
        let priv_ptr = &mut *priv_ as *mut emacs_env_private;
        unsafe {
            initialize_environment(env_ptr, priv_ptr);
        }
        Self { env, priv_ }
    }

    fn env_ptr(&mut self) -> *mut emacs_env {
        &mut *self.env
    }

    fn priv_ptr(&mut self) -> *mut emacs_env_private {
        &mut *self.priv_
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        finalize_storage(&mut self.priv_.storage);
    }
}

/// `with_module_context` must restore the PREVIOUS context on return —
/// nested module→elisp→module calls depend on the outer pointer coming
/// back rather than being cleared to null — and must do the same when its
/// scope unwinds.
#[test]
fn module_context_guard_restores_previous_on_drop_and_panic() {
    let mut ctx = crate::test_utils::new_context();
    let ctx_ptr: *mut Context = std::ptr::from_mut(&mut ctx);
    let current = current_module_context_for_test;

    assert!(current().is_null());
    with_module_context(&mut ctx, || {
        assert_eq!(current(), ctx_ptr);
        // Simulate a nested module->elisp->module re-entry on the active
        // Context: returning must restore `ctx_ptr`, not null.
        // SAFETY: `ctx_ptr` is the live active `Context` installed by the outer
        // `with_module_context`; no other reference to it is active here.
        let inner_ctx = unsafe { &mut *current() };
        with_module_context(inner_ctx, || {
            assert_eq!(current(), ctx_ptr);
        });
        assert_eq!(
            current(),
            ctx_ptr,
            "inner return must restore the outer context rather than null"
        );
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: same active `Context` re-entry as above; unwind restores `ctx_ptr`.
            let inner_ctx = unsafe { &mut *current() };
            with_module_context(inner_ctx, || {
                assert_eq!(current(), ctx_ptr);
                panic!("boom under module context");
            });
        }));
        assert!(panicked.is_err());
        assert_eq!(
            current(),
            ctx_ptr,
            "unwinding must restore the previous context"
        );
    });
    assert!(current().is_null());

    // Top-level unwind must also restore null.
    let outer_panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_module_context(&mut ctx, || {
            assert_eq!(current(), ctx_ptr);
            panic!("outer boom under module context");
        });
    }));
    assert!(outer_panicked.is_err());
    assert!(current().is_null());

    // Also verify restoration of a *distinct* prior pointer address on both
    // normal return and panic unwind while keeping MODULE_CTX private.
    verify_with_module_context_restores_distinct_previous_for_test(&mut ctx);
}

#[test]
fn module_make_interactive_wraps_specs_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut fixture = TestEnv::new();
    let env = fixture.env_ptr();
    let func = unsafe {
        module_make_function(
            env,
            0,
            0,
            dummy_module_function,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };

    unsafe {
        module_make_interactive(env, func, lisp_to_value(env, Value::NIL));
    }
    let form = unsafe { value_to_lisp(func) }
        .as_module_function()
        .unwrap()
        .interactive_form;
    assert_eq!(
        list_to_vec(&form).unwrap(),
        vec![Value::symbol("interactive")]
    );

    let spec = unsafe { lisp_to_value(env, Value::string("p")) };
    unsafe {
        module_make_interactive(env, func, spec);
    }
    let form = unsafe { value_to_lisp(func) }
        .as_module_function()
        .unwrap()
        .interactive_form;
    assert_eq!(
        list_to_vec(&form).unwrap(),
        vec![Value::symbol("interactive"), Value::string("p")]
    );
}

#[test]
fn active_module_environment_values_are_gc_roots() {
    crate::test_utils::init_test_tracing();
    let mut fixture = TestEnv::new();
    let env = fixture.env_ptr();
    let priv_ptr = fixture.priv_ptr();
    let rooted = Value::string("module-local-root");
    let _value = unsafe { lisp_to_value(env, rooted) };
    unsafe {
        (*priv_ptr).pending_non_local_exit = emacs_funcall_exit::Signal;
        (*priv_ptr).non_local_exit_symbol = Value::symbol("error");
        (*priv_ptr).non_local_exit_data = Value::list(vec![rooted]);
    }

    let active = unsafe { ActiveModuleEnv::push(priv_ptr) };
    let mut roots = Vec::new();
    collect_dynamic_module_gc_roots(
        &mut roots,
        neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0),
    );
    drop(active);

    assert!(roots.contains(&rooted));
    assert!(roots.contains(&Value::symbol("error")));
}

#[test]
fn module_big_integer_zero_and_null_outputs_match_gnu() {
    let mut fixture = TestEnv::new();
    let env = fixture.env_ptr();

    let zero = unsafe { module_make_big_integer(env, 0, 0, std::ptr::null()) };
    assert_eq!(unsafe { value_to_lisp(zero) }, Value::fixnum(0));

    let zero_value = unsafe { lisp_to_value(env, Value::fixnum(0)) };
    let ok = unsafe {
        module_extract_big_integer(
            env,
            zero_value,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert!(ok);
    assert_eq!(
        unsafe { (*fixture.priv_ptr()).pending_non_local_exit },
        emacs_funcall_exit::Return
    );
}

#[test]
fn module_extract_big_integer_reports_too_small_buffer() {
    crate::test_utils::init_test_tracing();
    let mut fixture = TestEnv::new();
    let env = fixture.env_ptr();
    let large = Value::make_integer(Integer::from(1u64) << 80u32);
    let value = unsafe { lisp_to_value(env, large) };
    let mut sign = 0;
    let mut count = 1;
    let mut magnitude = [0_u64; 1];

    let ok = unsafe {
        module_extract_big_integer(env, value, &mut sign, &mut count, magnitude.as_mut_ptr())
    };

    assert!(!ok);
    assert_eq!(sign, 1);
    assert_eq!(count, 2);
    let priv_ = unsafe { &*fixture.priv_ptr() };
    assert_eq!(priv_.pending_non_local_exit, emacs_funcall_exit::Signal);
    assert_eq!(
        priv_.non_local_exit_symbol,
        Value::symbol("memory-buffer-too-small")
    );
}

// ------------------------------------------------------------------
// PS-T4: panic containment at the module ABI boundary
// ------------------------------------------------------------------

use neovm_eval::emacs_core::eval::{ConditionFrame, ResumeTarget, SpecBinding};

fn string_of(value: Value) -> String {
    String::from_utf8_lossy(value.as_lisp_string().expect("a string").as_bytes()).into_owned()
}

/// A host-defined module function whose panic must be caught by
/// `apply_module_function` — the same-std case containment exists for
/// (foreign Rust modules abort in their own runtime before reaching us).
unsafe extern "C-unwind" fn panicking_module_function(
    _env: *mut emacs_env,
    _nargs: isize,
    _args: *mut emacs_value,
    _data: *mut c_void,
) -> emacs_value {
    panic!("intentional panic from host module function");
}

/// A host-defined module function that runs elisp via `env->funcall`; the
/// elisp panics (host subr `neovm--internal-panic`), so the panic must be
/// contained by `module_funcall`'s `contain_lisp_panics`, surface as this
/// call's pending exit, and propagate out as an ordinary Lisp error.
unsafe extern "C" fn module_function_calling_panicking_elisp(
    env: *mut emacs_env,
    _nargs: isize,
    _args: *mut emacs_value,
    _data: *mut c_void,
) -> emacs_value {
    unsafe {
        let e = &*env;
        let sym = (e.intern.unwrap())(env, c"neovm--internal-panic".as_ptr());
        (e.funcall.unwrap())(env, sym, 0, std::ptr::null_mut())
    }
}

fn install_module_function(
    ev: &mut Context,
    name: &str,
    func: unsafe extern "C" fn(*mut emacs_env, isize, *mut emacs_value, *mut c_void) -> emacs_value,
) {
    let value = unsafe {
        neovm_value::tagged::gc::with_tagged_heap(|h| {
            h.alloc_module_function(
                0,
                0,
                func as *const c_void,
                std::ptr::null_mut(),
                Value::NIL,
                Value::NIL,
            )
        })
    };
    ev.obarray_view_mut().set_symbol_function(name, value);
}

/// `module_guard` must convert a panic into a pending `error` exit whose
/// message carries the marker + panic text, and return the sentinel.
#[test]
fn module_guard_converts_panic_to_pending_error() {
    crate::test_utils::init_test_tracing();
    let mut fixture = TestEnv::new();
    let env = fixture.env_ptr();

    let out = unsafe { module_guard(env, 17_i64, || panic!("guard-probe-text")) };
    assert_eq!(out, 17);

    let priv_ = unsafe { &*fixture.priv_ptr() };
    assert_eq!(priv_.pending_non_local_exit, emacs_funcall_exit::Signal);
    assert_eq!(priv_.non_local_exit_symbol, Value::symbol("error"));
    let data = list_to_vec(&priv_.non_local_exit_data).unwrap();
    let message = string_of(data[0]);
    assert!(
        message.contains("neomacs internal error") && message.contains("guard-probe-text"),
        "unexpected message: {message}"
    );
}

/// First exit wins (GNU convention): an exit recorded before the panic is
/// preserved by the guard's `set_pending_signal`.
#[test]
fn module_guard_preserves_earlier_pending_exit() {
    crate::test_utils::init_test_tracing();
    let mut fixture = TestEnv::new();
    let env = fixture.env_ptr();
    unsafe {
        set_pending_signal(env, "wrong-type-argument", Value::NIL);
    }

    unsafe {
        module_guard(env, (), || panic!("later panic"));
    }

    let priv_ = unsafe { &*fixture.priv_ptr() };
    assert_eq!(
        priv_.non_local_exit_symbol,
        Value::symbol("wrong-type-argument"),
        "the pre-panic exit must win"
    );
}

/// With no MODULE_CTX installed, the guard's probe must still see GC
/// lock poison through the thread heap (the JIT ctx-less arm's probe)
/// and refuse to contain: re-raise, no pending exit recorded. Poison is
/// permanent for this process — fine under nextest's process-per-test.
#[test]
fn module_guard_re_raises_on_poisoned_gc_locks_without_ctx() {
    crate::test_utils::init_test_tracing();
    unsafe { neovm_value::tagged::gc::with_tagged_heap(|h| h.poison_gc_locks_for_test()) };
    let mut fixture = TestEnv::new();
    let env = fixture.env_ptr();

    let caught = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe {
        module_guard(env, 17_i64, || panic!("guard-poison-flee"))
    }));
    let payload = caught.expect_err("poisoned GC locks must re-raise, not contain");
    assert_eq!(panic_message(&*payload), "guard-poison-flee");

    let priv_ = unsafe { &*fixture.priv_ptr() };
    assert_eq!(
        priv_.pending_non_local_exit,
        emacs_funcall_exit::Return,
        "no pending exit may be recorded on the re-raise path"
    );
}

/// `contain_lisp_panics` must restore every boundary-snapshot dimension
/// the panicked extent dirtied and surface the panic as an `error` Flow.
#[test]
fn contain_lisp_panics_restores_boundary_state() {
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let spec0 = ev.specpdl().len();
    let cond0 = ev.condition_stack_for_test().len();
    let bc0 = ev.bc_buf_for_test().len();
    let depth0 = ev.depth_for_test();
    let roots0 = neovm_eval::emacs_core::eval::save_scratch_gc_roots();

    let result: Result<Value, Flow> = contain_lisp_panics(&mut ev, |ctx| {
        // SAFETY: test-only owner-thread binding-stack writes; each push is matched by a recorded-depth discard/truncate on the same path (including the panic-recovery path under test), and the Vec is never replaced or moved.
        unsafe { ctx.specpdl_mut() }.push(SpecBinding::Nop);
        ctx.push_condition_frame(ConditionFrame::Catch {
            tag: Value::symbol("neovm-test-tag"),
            resume: ResumeTarget::InterpreterCatch,
        });
        neovm_eval::test_support::authority::with_bc_buf_mut_for_test(ctx, |buf| {
            buf.push(Value::NIL)
        });
        // Skipped scratch-root pops of the panicked extent: the
        // boundary restore must truncate them (they would pin their
        // objects forever otherwise).
        neovm_eval::emacs_core::eval::push_scratch_gc_root(Value::NIL);
        neovm_eval::emacs_core::eval::push_scratch_gc_root(Value::T);
        let dirtied_depth = ctx.depth_for_test() + 3;
        neovm_eval::test_support::authority::set_depth_for_test(ctx, dirtied_depth);
        panic!("boundary-dirt-probe");
    });

    let Err(FlowKind::Signal(sig)) = result.kinded() else {
        panic!("expected a Signal flow");
    };
    assert_eq!(sig.symbol, intern("error"));
    let message = string_of(sig.data[0]);
    assert!(
        message.contains("neomacs internal error") && message.contains("boundary-dirt-probe"),
        "unexpected message: {message}"
    );
    assert_eq!(ev.specpdl().len(), spec0);
    assert_eq!(ev.condition_stack_for_test().len(), cond0);
    assert_eq!(ev.bc_buf_for_test().len(), bc0);
    assert_eq!(ev.depth_for_test(), depth0);
    assert_eq!(
        neovm_eval::emacs_core::eval::save_scratch_gc_roots(),
        roots0,
        "scratch-root residue truncated by the boundary restore"
    );
}

/// A panic that escaped the GC collection driver must NOT be contained:
/// the original payload is re-raised (and would abort at the extern "C"
/// shim in production).
#[test]
fn contain_lisp_panics_re_raises_when_gc_driver_was_active() {
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    neovm_eval::test_support::authority::set_gc_driver_active_for_test(&mut ev, true);

    let caught = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let _: Result<Value, Flow> = contain_lisp_panics(&mut ev, |_ctx| panic!("must-flee"));
    }));

    let payload = caught.expect_err("the panic must be re-raised, not contained");
    assert_eq!(panic_message(&*payload), "must-flee");
    neovm_eval::test_support::authority::set_gc_driver_active_for_test(&mut ev, false);
    assert_eq!(ev.specpdl().len(), 0);
}

/// End-to-end over the real dispatch: a panicking module function becomes
/// a `condition-case`-able `error` carrying the panic text, and afterwards
/// the evaluator still evaluates and a full GC still runs (Task-1 guard
/// regression: `gc_inhibit_depth` must be balanced).
#[test]
fn module_function_panic_is_condition_case_error_and_evaluator_survives() {
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    install_module_function(&mut ev, "neovm-test--panicking-module-fn", {
        // Coerce the C-unwind fn to the vtable's "C" shape for storage;
        // apply_module_function calls through the C-unwind view.
        unsafe {
            std::mem::transmute::<
                unsafe extern "C-unwind" fn(
                    *mut emacs_env,
                    isize,
                    *mut emacs_value,
                    *mut c_void,
                ) -> emacs_value,
                unsafe extern "C" fn(
                    *mut emacs_env,
                    isize,
                    *mut emacs_value,
                    *mut c_void,
                ) -> emacs_value,
            >(panicking_module_function)
        }
    });

    let spec0 = ev.specpdl().len();
    let caught = ev
        .eval_str("(condition-case err (neovm-test--panicking-module-fn) (error (car (cdr err))))")
        .expect("condition-case must catch the contained panic");
    let message = string_of(caught);
    assert!(
        message.contains("neomacs internal error")
            && message.contains("intentional panic from host module function"),
        "unexpected message: {message}"
    );

    assert_eq!(ev.specpdl().len(), spec0, "specpdl must be balanced");
    assert_eq!(
        ev.gc_inhibit_depth_for_test(),
        0,
        "GC inhibition must be balanced"
    );
    let sum = ev.eval_str("(+ 1 2)").expect("evaluator must still work");
    assert_eq!(sum, Value::fixnum(3));
    ev.eval_str("(garbage-collect)")
        .expect("a full GC must still run after a contained panic");
}

/// Panic inside module-INVOKED elisp (the `module_funcall` trampoline):
/// module code runs `env->funcall` on a host subr that panics; the panic
/// is contained at `module_funcall`, becomes this call's pending exit, and
/// propagates to `condition-case` like any Lisp error. Also repeats the
/// call to prove no poisoned-lock cascade is left behind.
#[test]
fn panic_in_module_invoked_elisp_is_contained_at_module_funcall() {
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    install_module_function(
        &mut ev,
        "neovm-test--module-calls-panicking-elisp",
        module_function_calling_panicking_elisp,
    );

    for _ in 0..2 {
        let caught = ev
            .eval_str(
                "(condition-case err (neovm-test--module-calls-panicking-elisp) \
                   (error (car (cdr err))))",
            )
            .expect("condition-case must catch the contained panic");
        let message = string_of(caught);
        assert!(
            message.contains("neomacs internal error") && message.contains("neovm--internal-panic"),
            "unexpected message: {message}"
        );
        let sum = ev.eval_str("(+ 20 22)").expect("evaluator must still work");
        assert_eq!(sum, Value::fixnum(42));
    }
    assert_eq!(ev.gc_inhibit_depth_for_test(), 0);
    ev.eval_str("(garbage-collect)")
        .expect("a full GC must still run after a contained panic");
}

#[test]
fn module_open_failed_reports_os_loader_diagnostic() {
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let missing = "/nonexistent/neomacs-issue-1441-missing-module.so";
    let err = load_module(&mut ev, std::path::PathBuf::from(missing))
        .expect_err("nonexistent module path must fail");
    let neovm_value::error::FlowRef::Signal(sig) = err.kind() else {
        panic!("expected module-open-failed signal, got {err:?}");
    };
    assert_eq!(sig.symbol_name(), "module-open-failed");
    assert_eq!(sig.data.len(), 2);
    assert_eq!(string_of(sig.data[0]), missing);
    let detail = string_of(sig.data[1]);
    assert_ne!(
        detail, "dlopen failed",
        "module-open-failed must report the underlying OS loader diagnostic, not bare 'dlopen failed'"
    );
    assert!(
        detail.contains("No such file")
            || detail.contains("cannot open")
            || detail.contains("not found")
            || detail.contains(missing),
        "unexpected loader diagnostic: {detail:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn module_load_exposes_symbols_globally_to_subsequent_modules() {
    // Issue #1441 / GNU src/dynlib.c:279 (`dlopen (path, RTLD_LAZY | RTLD_GLOBAL)`):
    // preloading a shared library (like `libswipl.so`, which is not itself a
    // GPL Emacs module) via `module-load` must keep its symbols globally
    // visible so a subsequent dynamic module (`sweep-module.so`) resolves them.
    let scratch = neomacs_test_env::TestScratchDir::new("module-rtld-global").expect("scratch");
    let provider_c = scratch.path().join("provider.c");
    let provider_so = scratch.path().join("libneomacs_issue_1441_provider.so");
    let consumer_c = scratch.path().join("consumer.c");
    let consumer_so = scratch.path().join("neomacs_issue_1441_consumer.so");

    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::write(
        &provider_c,
        "int neomacs_issue_1441_provider_value(void) { return 1441; }\n",
    )
    .expect("write provider.c");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::write(
        &consumer_c,
        r#"
#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

extern int neomacs_issue_1441_provider_value(void);
int plugin_is_GPL_compatible;

typedef struct emacs_value_tag *emacs_value;
typedef struct emacs_env_25 emacs_env;
typedef emacs_value (*emacs_function)(emacs_env *env, ptrdiff_t nargs, emacs_value *args, void *data);

struct emacs_env_25 {
    ptrdiff_t size;
    void *private_members;
    emacs_value (*make_global_ref)(emacs_env *, emacs_value);
    void (*free_global_ref)(emacs_env *, emacs_value);
    int (*non_local_exit_check)(emacs_env *);
    void (*non_local_exit_clear)(emacs_env *);
    int (*non_local_exit_get)(emacs_env *, emacs_value *, emacs_value *);
    void (*non_local_exit_signal)(emacs_env *, emacs_value, emacs_value);
    void (*non_local_exit_throw)(emacs_env *, emacs_value, emacs_value);
    emacs_value (*make_function)(emacs_env *, ptrdiff_t, ptrdiff_t, emacs_function, const char *, void *);
    emacs_value (*funcall)(emacs_env *, emacs_value, ptrdiff_t, emacs_value *);
    emacs_value (*intern)(emacs_env *, const char *);
    emacs_value (*type_of)(emacs_env *, emacs_value);
    bool (*is_not_nil)(emacs_env *, emacs_value);
    bool (*eq)(emacs_env *, emacs_value, emacs_value);
    intmax_t (*extract_integer)(emacs_env *, emacs_value);
    emacs_value (*make_integer)(emacs_env *, intmax_t);
};

struct emacs_runtime {
    ptrdiff_t size;
    void *private_members;
    emacs_env *(*get_environment)(struct emacs_runtime *);
};

static emacs_value f_check(emacs_env *env, ptrdiff_t nargs, emacs_value *args, void *data) {
    (void)nargs;
    (void)args;
    (void)data;
    return env->make_integer(env, neomacs_issue_1441_provider_value());
}

int emacs_module_init(struct emacs_runtime *ert) {
    emacs_env *env = ert->get_environment(ert);
    emacs_value fn = env->make_function(env, 0, 0, f_check, "Return provider value.", NULL);
    emacs_value sym = env->intern(env, "neomacs-issue-1441-check");
    emacs_value fset = env->intern(env, "fset");
    emacs_value fargs[2] = { sym, fn };
    env->funcall(env, fset, 2, fargs);
    return 0;
}
"#,
    )
    .expect("write consumer.c");

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let build_provider = std::process::Command::new(&cc)
        .args(["-shared", "-fPIC", "-o"])
        .arg(&provider_so)
        .arg(&provider_c)
        .status()
        .expect("invoke C compiler for provider");
    assert!(build_provider.success(), "provider compilation failed");

    let build_consumer = std::process::Command::new(&cc)
        .args(["-shared", "-fPIC", "-o"])
        .arg(&consumer_so)
        .arg(&consumer_c)
        .status()
        .expect("invoke C compiler for consumer");
    assert!(build_consumer.success(), "consumer compilation failed");

    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    // Like `libswipl.so`, provider is a plain C shared library without
    // `plugin_is_GPL_compatible`: `module-load` signals `module-not-gpl-compatible`
    // while leaving the library mapped globally.
    let provider_err = load_module(&mut ev, provider_so.clone())
        .expect_err("plain C provider has no plugin_is_GPL_compatible");
    assert!(
        matches!(provider_err.kind(), neovm_value::error::FlowRef::Signal(sig) if sig.symbol_name() == "module-not-gpl-compatible"),
        "expected module-not-gpl-compatible, got {provider_err:?}"
    );

    // Subsequent module must resolve `neomacs_issue_1441_provider_value` from
    // the globally mapped provider library.
    load_module(&mut ev, consumer_so.clone())
        .expect("consumer module must resolve symbol from previously loaded library");
    let value = ev
        .eval_str("(neomacs-issue-1441-check)")
        .expect("call consumer module function");
    assert_eq!(value, Value::fixnum(1441));
}

// ============================================================================
// Issue #1446: Cooperative main-thread dynamic module trampoline tests
// ============================================================================

mod main_thread_trampoline_tests {
    use super::*;
    use neomacs_display_protocol::SelectionValue;
    use neovm_eval::emacs_core::eval::GuiFrameHostRequest;
    use neovm_eval::emacs_core::eval::protocol::{
        DisplayHost, MainThreadExecutor, MainThreadPump, MainThreadTask,
    };
    use neovm_value::tagged::header::ModuleThreadAffinity;
    use std::ffi::CString;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread::ThreadId;

    enum MockMainCmd {
        RunTask(MainThreadTask),
        Wake,
        SyncClipboardRead(crossbeam_channel::Sender<String>),
        Shutdown,
    }

    struct MockMainThreadRuntime {
        cmd_tx: crossbeam_channel::Sender<MockMainCmd>,
        main_thread_id: ThreadId,
        clipboard_reads_on_main: Arc<AtomicUsize>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    struct MockMainPump<'a> {
        cmd_rx: &'a crossbeam_channel::Receiver<MockMainCmd>,
        clipboard_reads: &'a AtomicUsize,
        shutdown: &'a mut bool,
    }

    impl MockMainPump<'_> {
        fn handle_one(&mut self, cmd: MockMainCmd) {
            match cmd {
                MockMainCmd::RunTask(task) => {
                    let mut nested = MockMainPump {
                        cmd_rx: self.cmd_rx,
                        clipboard_reads: self.clipboard_reads,
                        shutdown: self.shutdown,
                    };
                    task.run(&mut nested);
                }
                MockMainCmd::Wake => {}
                MockMainCmd::SyncClipboardRead(reply) => {
                    let count = self.clipboard_reads.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = reply.send(format!("main-clipboard-{count}"));
                }
                MockMainCmd::Shutdown => *self.shutdown = true,
            }
        }
    }

    impl MainThreadPump for MockMainPump<'_> {
        fn pump_until_ready(&mut self, is_ready: &dyn Fn() -> bool) {
            while !is_ready() {
                if let Ok(cmd) = self.cmd_rx.try_recv() {
                    self.handle_one(cmd);
                    continue;
                }
                if is_ready() {
                    break;
                }
                match self.cmd_rx.recv() {
                    Ok(cmd) => self.handle_one(cmd),
                    Err(_) => break,
                }
            }
        }
    }

    impl MockMainThreadRuntime {
        fn spawn() -> Self {
            let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<MockMainCmd>();
            let (id_tx, id_rx) = crossbeam_channel::bounded::<ThreadId>(1);
            let clipboard_reads = Arc::new(AtomicUsize::new(0));
            let reads_for_thread = Arc::clone(&clipboard_reads);
            let handle = std::thread::spawn(move || {
                let _ = id_tx.send(std::thread::current().id());
                let mut shutdown = false;
                let mut pump = MockMainPump {
                    cmd_rx: &cmd_rx,
                    clipboard_reads: &reads_for_thread,
                    shutdown: &mut shutdown,
                };
                while !*pump.shutdown {
                    match pump.cmd_rx.recv() {
                        Ok(cmd) => pump.handle_one(cmd),
                        Err(_) => break,
                    }
                }
            });
            let main_thread_id = id_rx.recv().expect("mock main thread id");
            Self {
                cmd_tx,
                main_thread_id,
                clipboard_reads_on_main: clipboard_reads,
                handle: Some(handle),
            }
        }

        fn display_host(&self) -> Box<dyn DisplayHost> {
            Box::new(MockMainDisplayHost {
                cmd_tx: self.cmd_tx.clone(),
            })
        }
    }

    impl Drop for MockMainThreadRuntime {
        fn drop(&mut self) {
            let _ = self.cmd_tx.send(MockMainCmd::Shutdown);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    struct MockMainExecutor {
        cmd_tx: crossbeam_channel::Sender<MockMainCmd>,
    }

    impl MainThreadExecutor for MockMainExecutor {
        fn dispatch(&self, task: MainThreadTask) -> Result<(), String> {
            self.cmd_tx
                .send(MockMainCmd::RunTask(task))
                .map_err(|_| "mock main thread stopped".to_owned())
        }

        fn wake_pump(&self) {
            let _ = self.cmd_tx.send(MockMainCmd::Wake);
        }
    }

    struct MockMainDisplayHost {
        cmd_tx: crossbeam_channel::Sender<MockMainCmd>,
    }

    impl DisplayHost for MockMainDisplayHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn main_thread_executor(&self) -> Option<Arc<dyn MainThreadExecutor>> {
            Some(Arc::new(MockMainExecutor {
                cmd_tx: self.cmd_tx.clone(),
            }))
        }

        fn clipboard_text(&mut self) -> Result<Option<SelectionValue>, String> {
            let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
            self.cmd_tx
                .send(MockMainCmd::SyncClipboardRead(reply_tx))
                .map_err(|_| "mock main thread stopped".to_owned())?;
            let text = reply_rx
                .recv()
                .map_err(|_| "mock main thread dropped clipboard reply".to_owned())?;
            Ok(Some(SelectionValue::Decoded(text)))
        }
    }

    fn alloc_test_module_fn(
        subr: unsafe extern "C-unwind" fn(
            *mut emacs_env,
            isize,
            *mut emacs_value,
            *mut c_void,
        ) -> emacs_value,
        data: *mut c_void,
        affinity: ModuleThreadAffinity,
    ) -> Value {
        unsafe {
            neovm_value::tagged::gc::with_tagged_heap(|h| {
                h.alloc_module_function_with_affinity(
                    0,
                    4,
                    subr as *const c_void,
                    data,
                    Value::NIL,
                    Value::NIL,
                    affinity,
                )
            })
        }
    }

    #[test]
    fn main_thread_trampoline_runs_module_on_main_and_proxies_env_callbacks_to_evaluator() {
        let runtime = MockMainThreadRuntime::spawn();
        let eval_thread_id = std::thread::current().id();
        assert_ne!(eval_thread_id, runtime.main_thread_id);

        let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
        ctx.set_display_host(runtime.display_host());

        struct Probe {
            expected_main: ThreadId,
            observed_module_thread: std::sync::Mutex<Option<ThreadId>>,
        }
        let probe = Box::new(Probe {
            expected_main: runtime.main_thread_id,
            observed_module_thread: std::sync::Mutex::new(None),
        });
        let probe_ptr = Box::into_raw(probe);

        unsafe extern "C-unwind" fn subr_on_main(
            env: *mut emacs_env,
            _nargs: isize,
            _args: *mut emacs_value,
            data: *mut c_void,
        ) -> emacs_value {
            let probe = unsafe { &*(data as *const Probe) };
            let current = std::thread::current().id();
            *probe.observed_module_thread.lock().unwrap() = Some(current);
            assert_eq!(current, probe.expected_main);
            assert!(in_main_thread_proxy_session_for_test());

            // Call multiple emacs_env vtable primitives from Thread 0 — all
            // must proxy safely to the evaluator thread.
            let plus = CString::new("+").unwrap();
            let plus_sym = unsafe { ((*env).intern.unwrap())(env, plus.as_ptr()) };
            let a = unsafe { ((*env).make_integer.unwrap())(env, 19) };
            let b = unsafe { ((*env).make_integer.unwrap())(env, 23) };
            let mut call_args = [a, b];
            unsafe { ((*env).funcall.unwrap())(env, plus_sym, 2, call_args.as_mut_ptr()) }
        }

        let func = alloc_test_module_fn(
            subr_on_main,
            probe_ptr as *mut c_void,
            ModuleThreadAffinity::MainThreadCooperative,
        );
        let result = apply_module_function(&mut ctx, func, vec![]).expect("module call succeeds");
        assert_eq!(result, Value::fixnum(42));
        let probe = unsafe { Box::from_raw(probe_ptr) };
        assert_eq!(
            *probe.observed_module_thread.lock().unwrap(),
            Some(runtime.main_thread_id)
        );
        assert!(!in_main_thread_proxy_session_for_test());
    }

    /// A macOS daemon runs Lisp on a worker before it has a display host.
    #[test]
    fn main_thread_modules_reach_the_main_thread_without_a_display_host() {
        let runtime = MockMainThreadRuntime::spawn();
        let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
        crate::emacs_core::dynamic_module::install_hostless_main_thread_executor(Arc::new(
            MockMainExecutor {
                cmd_tx: runtime.cmd_tx.clone(),
            },
        ));

        unsafe extern "C-unwind" fn record_thread(
            env: *mut emacs_env,
            _nargs: isize,
            _args: *mut emacs_value,
            data: *mut c_void,
        ) -> emacs_value {
            let observed = unsafe { &*(data as *const std::sync::Mutex<Option<ThreadId>>) };
            *observed.lock().unwrap() = Some(std::thread::current().id());
            unsafe { ((*env).make_integer.unwrap())(env, 1) }
        }

        let observed = std::sync::Mutex::new(None);
        let func = alloc_test_module_fn(
            record_thread,
            std::ptr::from_ref(&observed) as *mut c_void,
            ModuleThreadAffinity::MainThreadCooperative,
        );
        let result = apply_module_function(&mut ctx, func, vec![]).expect("module call succeeds");
        assert_eq!(result, Value::fixnum(1));
        assert_eq!(*observed.lock().unwrap(), Some(runtime.main_thread_id));
    }

    #[test]
    fn main_thread_trampoline_reentrant_display_host_and_nested_module_calls_do_not_deadlock() {
        let runtime = MockMainThreadRuntime::spawn();
        let eval_thread_id = std::thread::current().id();
        let main_thread_id = runtime.main_thread_id;

        let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
        ctx.set_display_host(runtime.display_host());

        struct NestedProbe {
            main_id: ThreadId,
            eval_id: ThreadId,
            inner_main_ran: AtomicBool,
            inner_eval_ran: AtomicBool,
            display_host_reply: std::sync::Mutex<Option<String>>,
        }
        let probe = Box::new(NestedProbe {
            main_id: main_thread_id,
            eval_id: eval_thread_id,
            inner_main_ran: AtomicBool::new(false),
            inner_eval_ran: AtomicBool::new(false),
            display_host_reply: std::sync::Mutex::new(None),
        });
        let probe_ptr = Box::into_raw(probe);

        // Module C (EvaluatorThread): runs directly on evaluator thread, then
        // makes a synchronous DisplayHost call back to the main thread while
        // outer main-thread modules A and B are waiting in their pumps.
        unsafe extern "C-unwind" fn subr_eval_leaf(
            env: *mut emacs_env,
            _nargs: isize,
            _args: *mut emacs_value,
            data: *mut c_void,
        ) -> emacs_value {
            let probe = unsafe { &*(data as *const NestedProbe) };
            assert_eq!(std::thread::current().id(), probe.eval_id);
            assert!(!in_main_thread_proxy_session_for_test());
            probe.inner_eval_ran.store(true, Ordering::SeqCst);

            let ctx_ptr = current_module_context_for_test();
            assert!(!ctx_ptr.is_null());
            let clip_reply = unsafe { &mut *ctx_ptr }
                .with_local_display_host(|_ctx, host| host.clipboard_text())
                .expect("local display host")
                .expect("clipboard_text succeeds");
            if let Some(SelectionValue::Decoded(s)) = clip_reply {
                *probe.display_host_reply.lock().unwrap() = Some(s.clone());
                let bytes = s.as_bytes();
                unsafe {
                    ((*env).make_string.unwrap())(
                        env,
                        bytes.as_ptr() as *const std::ffi::c_char,
                        bytes.len() as isize,
                    )
                }
            } else {
                std::ptr::null_mut()
            }
        }

        // Module B (MainThreadCooperative): runs on main thread, calls Module C via Lisp.
        unsafe extern "C-unwind" fn subr_inner_main(
            env: *mut emacs_env,
            _nargs: isize,
            _args: *mut emacs_value,
            data: *mut c_void,
        ) -> emacs_value {
            let probe = unsafe { &*(data as *const NestedProbe) };
            assert_eq!(std::thread::current().id(), probe.main_id);
            assert!(in_main_thread_proxy_session_for_test());
            probe.inner_main_ran.store(true, Ordering::SeqCst);

            let sym_name = CString::new("neomacs-test-eval-leaf").unwrap();
            let sym = unsafe { ((*env).intern.unwrap())(env, sym_name.as_ptr()) };
            unsafe { ((*env).funcall.unwrap())(env, sym, 0, std::ptr::null_mut()) }
        }

        // Module A (MainThreadCooperative): runs on main thread, calls Module B via Lisp.
        unsafe extern "C-unwind" fn subr_outer_main(
            env: *mut emacs_env,
            _nargs: isize,
            _args: *mut emacs_value,
            data: *mut c_void,
        ) -> emacs_value {
            let probe = unsafe { &*(data as *const NestedProbe) };
            assert_eq!(std::thread::current().id(), probe.main_id);
            assert!(in_main_thread_proxy_session_for_test());

            let sym_name = CString::new("neomacs-test-inner-main").unwrap();
            let sym = unsafe { ((*env).intern.unwrap())(env, sym_name.as_ptr()) };
            unsafe { ((*env).funcall.unwrap())(env, sym, 0, std::ptr::null_mut()) }
        }

        let eval_leaf = alloc_test_module_fn(
            subr_eval_leaf,
            probe_ptr as *mut c_void,
            ModuleThreadAffinity::EvaluatorThread,
        );
        let inner_main = alloc_test_module_fn(
            subr_inner_main,
            probe_ptr as *mut c_void,
            ModuleThreadAffinity::MainThreadCooperative,
        );
        let outer_main = alloc_test_module_fn(
            subr_outer_main,
            probe_ptr as *mut c_void,
            ModuleThreadAffinity::MainThreadCooperative,
        );
        ctx.obarray_mut()
            .set_symbol_function("neomacs-test-eval-leaf", eval_leaf);
        ctx.obarray_mut()
            .set_symbol_function("neomacs-test-inner-main", inner_main);

        let result =
            apply_module_function(&mut ctx, outer_main, vec![]).expect("nested calls succeed");
        assert_eq!(result.as_utf8_str(), Some("main-clipboard-1"));

        let probe = unsafe { Box::from_raw(probe_ptr) };
        assert!(probe.inner_main_ran.load(Ordering::SeqCst));
        assert!(probe.inner_eval_ran.load(Ordering::SeqCst));
        assert_eq!(
            probe.display_host_reply.lock().unwrap().as_deref(),
            Some("main-clipboard-1")
        );
        assert_eq!(runtime.clipboard_reads_on_main.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn main_thread_trampoline_contains_panics_and_propagates_nonlocal_signals() {
        let runtime = MockMainThreadRuntime::spawn();
        let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
        ctx.set_display_host(runtime.display_host());

        unsafe extern "C-unwind" fn subr_signals(
            env: *mut emacs_env,
            _nargs: isize,
            _args: *mut emacs_value,
            _data: *mut c_void,
        ) -> emacs_value {
            let err_sym_name = CString::new("error").unwrap();
            let err_sym = unsafe { ((*env).intern.unwrap())(env, err_sym_name.as_ptr()) };
            let msg = b"main-thread signal";
            let msg_val = unsafe {
                ((*env).make_string.unwrap())(
                    env,
                    msg.as_ptr() as *const std::ffi::c_char,
                    msg.len() as isize,
                )
            };
            let list_name = CString::new("list").unwrap();
            let list_sym = unsafe { ((*env).intern.unwrap())(env, list_name.as_ptr()) };
            let mut list_args = [msg_val];
            let data =
                unsafe { ((*env).funcall.unwrap())(env, list_sym, 1, list_args.as_mut_ptr()) };
            if let Some(sig_fn) = unsafe { (*env).non_local_exit_signal } {
                unsafe { sig_fn(env, err_sym, data) };
            }
            std::ptr::null_mut()
        }

        let sig_func = alloc_test_module_fn(
            subr_signals,
            std::ptr::null_mut(),
            ModuleThreadAffinity::MainThreadCooperative,
        );
        let err = apply_module_function(&mut ctx, sig_func, vec![])
            .expect_err("signal must propagate from main thread");
        let sig = err.as_signal().expect("Flow::Signal");
        assert_eq!(sig.symbol_name(), "error");
        assert_eq!(sig.data, vec![Value::string("main-thread signal")]);

        unsafe extern "C-unwind" fn subr_panics(
            _env: *mut emacs_env,
            _nargs: isize,
            _args: *mut emacs_value,
            _data: *mut c_void,
        ) -> emacs_value {
            panic!("boom on main thread");
        }

        let panic_func = alloc_test_module_fn(
            subr_panics,
            std::ptr::null_mut(),
            ModuleThreadAffinity::MainThreadCooperative,
        );
        let err = apply_module_function(&mut ctx, panic_func, vec![])
            .expect_err("panic must be contained as Lisp error");
        let sig = err.as_signal().expect("Flow::Signal");
        assert_eq!(sig.symbol_name(), "error");
        assert!(
            sig.data[0]
                .as_utf8_str()
                .is_some_and(|msg| msg.contains("boom on main thread")),
            "unexpected panic signal: {:?}",
            sig.data
        );
    }

    #[test]
    fn neomacs_main_thread_modules_is_special_under_lexical_binding() {
        let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
        assert_eq!(
            ctx.eval_str("(special-variable-p 'neomacs-main-thread-modules)")
                .unwrap(),
            Value::T
        );
        assert_eq!(
            ctx.eval_str("neomacs-main-thread-modules").unwrap(),
            Value::NIL
        );
        // Under lexical-binding: t, `let` must still dynamically bind the
        // special variable so `symbol-value` and `classify_module_affinity`
        // observe the scoped override.
        let scoped = ctx
            .eval_str(
                "(eval '(let ((neomacs-main-thread-modules '(\"webkit\"))) (symbol-value 'neomacs-main-thread-modules)) t)",
            )
            .unwrap();
        assert_eq!(scoped, Value::list(vec![Value::string("webkit")]));
        // Restored after the dynamic `let` exits.
        assert_eq!(
            ctx.eval_str("neomacs-main-thread-modules").unwrap(),
            Value::NIL
        );
    }

    #[test]
    fn main_thread_module_finalizers_dispatch_onto_main_thread_on_gc() {
        use neovm_value::tagged::header::ModuleFunctionObj;
        use std::sync::atomic::AtomicUsize;
        use std::sync::mpsc;

        struct RecordingDispatcher {
            main_tx: mpsc::Sender<Box<dyn FnOnce() + Send>>,
            dispatched: Arc<AtomicUsize>,
        }

        impl neovm_value::MainThreadFinalizerDispatcher for RecordingDispatcher {
            unsafe fn dispatch_finalizer(
                &self,
                finalizer: unsafe extern "C" fn(*mut c_void),
                data: *mut c_void,
            ) -> bool {
                self.dispatched.fetch_add(1, Ordering::SeqCst);
                let data_addr = data as usize;
                let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
                let _ = self.main_tx.send(Box::new(move || {
                    unsafe { finalizer(data_addr as *mut c_void) };
                    let _ = done_tx.send(());
                }));
                let _ = done_rx.recv();
                true
            }
        }

        let (main_tx, main_rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let (id_tx, id_rx) = mpsc::sync_channel::<ThreadId>(1);
        let worker = std::thread::spawn(move || {
            let _ = id_tx.send(std::thread::current().id());
            while let Ok(job) = main_rx.recv() {
                job();
            }
        });
        let main_id = id_rx.recv().unwrap();
        let eval_id = std::thread::current().id();
        assert_ne!(main_id, eval_id);

        let dispatched = Arc::new(AtomicUsize::new(0));
        let _guard =
            neovm_value::install_main_thread_finalizer_dispatcher(Arc::new(RecordingDispatcher {
                main_tx: main_tx.clone(),
                dispatched: Arc::clone(&dispatched),
            }));

        struct FinalizerProbe {
            expected_thread: ThreadId,
            ran_on_expected: AtomicBool,
        }

        unsafe extern "C" fn record_thread_finalizer(data: *mut c_void) {
            let probe = unsafe { &*(data as *const FinalizerProbe) };
            probe.ran_on_expected.store(
                std::thread::current().id() == probe.expected_thread,
                Ordering::SeqCst,
            );
        }

        unsafe extern "C-unwind" fn dummy_subr(
            _env: *mut emacs_env,
            _nargs: isize,
            _args: *mut emacs_value,
            _data: *mut c_void,
        ) -> emacs_value {
            std::ptr::null_mut()
        }

        let main_uptr_probe = Box::into_raw(Box::new(FinalizerProbe {
            expected_thread: main_id,
            ran_on_expected: AtomicBool::new(false),
        }));
        let eval_uptr_probe = Box::into_raw(Box::new(FinalizerProbe {
            expected_thread: eval_id,
            ran_on_expected: AtomicBool::new(false),
        }));
        let main_fn_probe = Box::into_raw(Box::new(FinalizerProbe {
            expected_thread: main_id,
            ran_on_expected: AtomicBool::new(false),
        }));

        let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
        unsafe {
            neovm_value::tagged::gc::with_tagged_heap(|h| {
                let _ = h.alloc_user_ptr_with_affinity(
                    main_uptr_probe as *mut c_void,
                    Some(record_thread_finalizer),
                    ModuleThreadAffinity::MainThreadCooperative,
                );
                let _ = h.alloc_user_ptr_with_affinity(
                    eval_uptr_probe as *mut c_void,
                    Some(record_thread_finalizer),
                    ModuleThreadAffinity::EvaluatorThread,
                );
                let mf = h.alloc_module_function_with_affinity(
                    0,
                    0,
                    dummy_subr as *const c_void,
                    main_fn_probe as *mut c_void,
                    Value::NIL,
                    Value::NIL,
                    ModuleThreadAffinity::MainThreadCooperative,
                );
                let mf_ptr = mf.as_veclike_ptr().unwrap() as *mut ModuleFunctionObj;
                (*mf_ptr).finalizer = Some(record_thread_finalizer);
            });
        }

        ctx.eval_str("(garbage-collect)").expect("gc succeeds");

        let main_uptr_probe = unsafe { Box::from_raw(main_uptr_probe) };
        let eval_uptr_probe = unsafe { Box::from_raw(eval_uptr_probe) };
        let main_fn_probe = unsafe { Box::from_raw(main_fn_probe) };

        assert!(
            main_uptr_probe.ran_on_expected.load(Ordering::SeqCst),
            "MainThreadCooperative UserPtr finalizer must run on main thread"
        );
        assert!(
            eval_uptr_probe.ran_on_expected.load(Ordering::SeqCst),
            "EvaluatorThread UserPtr finalizer must run on evaluator thread"
        );
        assert!(
            main_fn_probe.ran_on_expected.load(Ordering::SeqCst),
            "MainThreadCooperative ModuleFunction finalizer must run on main thread"
        );
        assert_eq!(dispatched.load(Ordering::SeqCst), 2);

        drop(_guard);
        drop(main_tx);
        worker.join().unwrap();
    }
}
