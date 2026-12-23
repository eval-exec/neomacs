//! Regression tests for `neovm_jit_call` (uncontained `RawMemory` bytecode-value
//! fast path + `neovm_jit_call_bytecode_leaf_contained` / `neovm_jit_call_bytecode_slow`)
//! and `neovm_jit_call_general` (cached bare-symbol native-to-native bytecode
//! dispatch + direct fixed-arity builtin dispatch from `args_ptr`).

use super::*;
use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::Context;
use neovm_value::error::FlowKind;
use neovm_value::intern::intern;
use neovm_value::value::LambdaParams;

fn make_bc_fn(required: usize, optional: usize, ops: Vec<Op>, constants: Vec<Value>) -> Value {
    let mut f = ByteCodeFunction::new(LambdaParams {
        // SAFETY: placeholder SymIds for lexical bytecode params, never resolved dynamically.
        required: (1..=required)
            .map(|i| unsafe { SymId::from_raw(i as u32) })
            .collect(),
        optional: (required + 1..=required + optional)
            .map(|i| unsafe { SymId::from_raw(i as u32) })
            .collect(),
        rest: None,
    });
    f.set_lexical(true);
    f.set_ops(ops);
    f.set_constants(constants.into());
    f.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(16));
    f.seal_hand_assembled_ops();
    Value::make_bytecode(f)
}

fn arm_leaf(ev: &mut Context, func: Value, probe_nargs: usize) {
    force_profit_gate_for_test(false);
    let bc = func.get_bytecode_data().expect("bytecode fixture");
    unsafe { crate::emacs_core::jit::cache::prepare_entry_for_test(ev, &bc) };
    unsafe { crate::emacs_core::jit::cache::arm_leaf_slot(ev as *mut Context, &bc) };
    assert!(
        crate::emacs_core::jit::cache::armed_leaf_for_native_call(&bc, probe_nargs).is_some(),
        "fixture leaf must be armed"
    );
}

#[test]
fn jit_generic_call_bare_symbol_bytecode_runs_native_records_symbol_and_survives_redefinition() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let sym = Value::symbol("jit-gcall-dyn-sym");

    // Helper called dynamically via `(funcall fn arg)` in a JIT caller:
    // pushes its argument, calls `jit-gcall-redef-hook` (which checks the
    // backtrace records the SYMBOL, redefines `jit-gcall-dyn-sym`, and runs GC),
    // and returns `(+ arg 10)`.
    let hook_sym = Value::symbol("jit-gcall-redef-hook");
    let v2 = make_bc_fn(
        1,
        0,
        vec![Op::StackRef(0), Op::Constant(0), Op::Add, Op::Return],
        vec![Value::make_int(200)],
    );
    ev.obarray.set_symbol_function("jit-gcall-v2", v2);
    ev.eval_str(
        r#"
(progn
  (defvar jit-gcall-seen-sym nil)
  (fset 'jit-gcall-redef-hook
        (lambda ()
          (mapbacktrace
           (lambda (_evald f _args _flags)
             (if (eq f 'jit-gcall-dyn-sym)
                 (setq jit-gcall-seen-sym t))))
          (fset 'jit-gcall-dyn-sym (symbol-function 'jit-gcall-v2))
          (garbage-collect)
          nil)))
"#,
    )
    .expect("setup redef hook");

    let v1 = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),
            Op::Call(0),
            Op::Pop,
            Op::StackRef(0),
            Op::Constant(1),
            Op::Add,
            Op::Return,
        ],
        vec![hook_sym, Value::make_int(10)],
    );
    let pure_v1 = make_bc_fn(
        1,
        0,
        vec![Op::StackRef(0), Op::Constant(0), Op::Add, Op::Return],
        vec![Value::make_int(10)],
    );
    arm_leaf(&mut ev, pure_v1, 1);
    arm_leaf(&mut ev, v1, 1);
    arm_leaf(&mut ev, v2, 1);

    // Caller takes `(fn arg)` and executes `(funcall fn arg)` via `Op::Call(1)`
    // on a dynamic slot (guaranteed to emit `neovm_jit_call`, never `spec`).
    let caller = make_bc_fn(
        2,
        0,
        vec![Op::StackRef(1), Op::StackRef(1), Op::Call(1), Op::Return],
        vec![],
    );
    arm_leaf(&mut ev, caller, 2);

    // 1. Pure armed symbol-to-bytecode call stays native-to-native directly in
    //    `neovm_jit_call` without falling through to `dispatch_bytecode_call_from_stack`.
    ev.obarray.set_symbol_function("jit-gcall-dyn-sym", pure_v1);
    let ok_before =
        crate::emacs_core::jit::cache::NATIVE_OK_COUNT.load(std::sync::atomic::Ordering::Relaxed);
    let res = ev
        .funcall_general_untraced(caller, vec![sym, Value::make_int(5)])
        .expect("dynamic symbol call succeeds");
    assert_eq!(res.as_fixnum(), Some(15));
    let ok_after =
        crate::emacs_core::jit::cache::NATIVE_OK_COUNT.load(std::sync::atomic::Ordering::Relaxed);
    // Both `caller` and the dynamically-dispatched bare-symbol callee `pure_v1`
    // executed natively (`>= 2`).
    assert!(
        ok_after - ok_before >= 2,
        "expected both caller and dynamic symbol callee to run natively (delta={})",
        ok_after - ok_before
    );

    // 1b. An unarmed bare-symbol bytecode callee falls through `neovm_jit_call`
    //     into `neovm_jit_call_general`, which populates `symbol_bytecode_call_cache`.
    let unarmed_sym = Value::symbol("jit-gcall-unarmed-sym");
    let unarmed_bc = make_bc_fn(
        1,
        0,
        vec![Op::StackRef(0), Op::Constant(0), Op::Add, Op::Return],
        vec![Value::make_int(30)],
    );
    ev.obarray
        .set_symbol_function("jit-gcall-unarmed-sym", unarmed_bc);
    let r_unarmed = ev
        .funcall_general_untraced(caller, vec![unarmed_sym, Value::make_int(5)])
        .expect("unarmed dynamic symbol call succeeds");
    assert_eq!(r_unarmed.as_fixnum(), Some(35));
    let epoch = ev.obarray.function_epoch();
    assert!(
        ev.symbol_bytecode_call_cache
            .contains(intern("jit-gcall-unarmed-sym"), epoch),
        "neovm_jit_call_general must populate symbol_bytecode_call_cache"
    );

    // 2. Redefining the symbol + running GC mid-call pins the running bytecode
    //    via the symbol backtrace frame, and the next call sees `v2`.
    ev.obarray.set_symbol_function("jit-gcall-dyn-sym", v1);
    let r1 = ev
        .funcall_general_untraced(caller, vec![sym, Value::make_int(7)])
        .expect("v1 succeeds across mid-call fset + GC");
    assert_eq!(r1.as_fixnum(), Some(17));
    assert_eq!(
        ev.eval_str("jit-gcall-seen-sym").expect("read seen flag"),
        Value::T,
        "backtrace frame must record the called symbol"
    );

    let r2 = ev
        .funcall_general_untraced(caller, vec![sym, Value::make_int(7)])
        .expect("v2 runs after function_epoch invalidation");
    assert_eq!(r2.as_fixnum(), Some(207));
}

#[test]
fn jit_generic_call_bare_symbol_builtins_handle_fixed_variadic_and_wrong_arity() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let caller1 = make_bc_fn(
        2,
        0,
        vec![Op::StackRef(1), Op::StackRef(1), Op::Call(1), Op::Return],
        vec![],
    );
    let caller2 = make_bc_fn(
        3,
        0,
        vec![
            Op::StackRef(2),
            Op::StackRef(2),
            Op::StackRef(2),
            Op::Call(2),
            Op::Return,
        ],
        vec![],
    );
    arm_leaf(&mut ev, caller1, 2);
    arm_leaf(&mut ev, caller2, 3);

    // Fixed-arity A1/A2 builtins via dynamic symbol (`screen_fixed_builtin`).
    let pair = ev
        .funcall_general_untraced(
            caller2,
            vec![
                Value::symbol("cons"),
                Value::make_int(3),
                Value::make_int(4),
            ],
        )
        .expect("dynamic cons succeeds");
    let head = ev
        .funcall_general_untraced(caller1, vec![Value::symbol("car"), pair])
        .expect("dynamic car succeeds");
    assert_eq!(head.as_fixnum(), Some(3));

    // Variadic (`Many`/`ManySlice`) builtins via dynamic symbol (`bc_buf` fallback).
    let sum = ev
        .funcall_general_untraced(
            caller2,
            vec![Value::symbol("+"), Value::make_int(11), Value::make_int(31)],
        )
        .expect("dynamic + succeeds");
    assert_eq!(sum.as_fixnum(), Some(42));

    // Wrong arity on a fixed-arity builtin signals `wrong-number-of-arguments`.
    let err = ev
        .funcall_general_untraced(
            caller2,
            vec![Value::symbol("car"), pair, Value::make_int(99)],
        )
        .expect_err("wrong arity car must signal");
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-number-of-arguments");
            assert_eq!(sig.data.len(), 2, "WNA signal carries (fn nargs)");
            assert_eq!(sig.data[1].as_fixnum(), Some(2));
        }
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

#[test]
fn jit_generic_call_uncontained_raw_memory_and_framed_bytecode_values() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let caller1 = make_bc_fn(
        2,
        0,
        vec![Op::StackRef(1), Op::StackRef(1), Op::Call(1), Op::Return],
        vec![],
    );
    arm_leaf(&mut ev, caller1, 2);

    // 1. Frameless `RawMemory` exact-arity bytecode value -> uncontained fast path.
    let raw_add = make_bc_fn(
        1,
        0,
        vec![Op::StackRef(0), Op::Constant(0), Op::Add, Op::Return],
        vec![Value::make_int(100)],
    );
    arm_leaf(&mut ev, raw_add, 1);
    let ok = ev
        .funcall_general_untraced(caller1, vec![raw_add, Value::make_int(23)])
        .expect("uncontained RawMemory call succeeds");
    assert_eq!(ok.as_fixnum(), Some(123));

    // 2. Frameless `RawMemory` bytecode value signalling -> `dispatch::call_spec_finish`.
    let raw_sig = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),
            Op::Constant(1),
            Op::StackRef(2),
            Op::Call(2),
            Op::Return,
        ],
        vec![Value::symbol("signal"), Value::symbol("arith-error")],
    );
    arm_leaf(&mut ev, raw_sig, 1);
    let depth_before = ev.depth;
    let specpdl_before = ev.specpdl.len();
    let sig_err = ev
        .funcall_general_untraced(caller1, vec![raw_sig, Value::NIL])
        .expect_err("signalling RawMemory callee must propagate signal");
    match sig_err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "arith-error"),
        other => panic!("expected arith-error signal, got {other:?}"),
    }
    assert_eq!(ev.depth, depth_before);
    assert_eq!(ev.specpdl.len(), specpdl_before);

    // 3. Frameless `RawMemory` bytecode value hitting a contained shim panic
    //    under a framed caller leaf -> surfaces as an Elisp error and the
    //    caller's `cold_frame_exit` heals depth/specpdl/bc_buf cleanly.
    let raw_panic = make_bc_fn(
        1,
        0,
        vec![Op::Constant(0), Op::StackRef(1), Op::Call(1), Op::Return],
        vec![Value::symbol("neovm--internal-panic")],
    );
    arm_leaf(&mut ev, raw_panic, 1);
    let framed_caller = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(1),
            Op::VarBind(0),
            Op::StackRef(1),
            Op::StackRef(1),
            Op::Call(1),
            Op::Unbind(1),
            Op::Return,
        ],
        vec![
            Value::from_sym_id(intern("jit-gcall-panic-heal-dyn")),
            Value::make_int(1),
        ],
    );
    arm_leaf(&mut ev, framed_caller, 2);
    let panic_err = ev
        .funcall_general_untraced(
            framed_caller,
            vec![raw_panic, Value::string("uncontained-boom")],
        )
        .expect_err("contained panic inside RawMemory callee must surface as error");
    match panic_err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            let msg = sig.data[0].as_str_owned().unwrap_or_default();
            assert!(
                msg.contains("uncontained-boom"),
                "expected panic payload in error message, got {msg:?}"
            );
        }
        other => panic!("expected error signal from contained panic, got {other:?}"),
    }
    assert_eq!(ev.depth, depth_before);
    assert_eq!(ev.specpdl.len(), specpdl_before);

    // 4. Framed bytecode value (`Op::VarBind`) -> `neovm_jit_call_bytecode_leaf_contained`.
    let dyn_sym = intern("jit-gcall-framed-dyn");
    let framed = make_bc_fn(
        1,
        0,
        vec![
            Op::StackRef(0),
            Op::VarBind(0),
            Op::VarRef(0),
            Op::Constant(1),
            Op::Add,
            Op::Unbind(1),
            Op::Return,
        ],
        vec![Value::from_sym_id(dyn_sym), Value::make_int(50)],
    );
    arm_leaf(&mut ev, framed, 1);
    let framed_res = ev
        .funcall_general_untraced(caller1, vec![framed, Value::make_int(8)])
        .expect("framed bytecode value call succeeds");
    assert_eq!(framed_res.as_fixnum(), Some(58));

    // 5. Short `&optional` call -> `neovm_jit_call_bytecode_leaf_contained`.
    let opt_fn = make_bc_fn(
        1,
        1,
        vec![Op::StackRef(1), Op::StackRef(1), Op::Cons, Op::Return],
        vec![],
    );
    arm_leaf(&mut ev, opt_fn, 1);
    let opt_res = ev
        .funcall_general_untraced(caller1, vec![opt_fn, Value::make_int(9)])
        .expect("short optional bytecode value call succeeds");
    assert!(opt_res.is_cons());
    assert_eq!(opt_res.cons_car().as_fixnum(), Some(9));
    assert_eq!(opt_res.cons_cdr(), Value::NIL);

    // 6. Wrong arity on armed `RawMemory` bytecode value -> signals WNA.
    let arity2 = make_bc_fn(
        2,
        0,
        vec![Op::StackRef(1), Op::StackRef(1), Op::Add, Op::Return],
        vec![],
    );
    arm_leaf(&mut ev, arity2, 2);
    let wna = ev
        .funcall_general_untraced(caller1, vec![arity2, Value::make_int(1)])
        .expect_err("wrong arity on armed bytecode value must signal");
    match wna.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-number-of-arguments");
            assert_eq!(sig.data.len(), 2, "WNA signal carries ((min . max) nargs)");
            assert!(sig.data[0].is_cons(), "bytecode WNA payload is (min . max)");
            assert_eq!(sig.data[0].cons_car().as_fixnum(), Some(2));
            assert_eq!(sig.data[0].cons_cdr().as_fixnum(), Some(2));
            assert_eq!(sig.data[1].as_fixnum(), Some(1));
        }
        other => panic!("expected wrong-number-of-arguments, got {other:?}"),
    }
}

#[test]
fn jit_generic_call_uncontained_raw_memory_recursion_fires_sampled_stack_probe() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    // Frameless `RawMemory` recursive bytecode value `(lambda (self n) (if (= n 0) 0 (+ 1 (funcall self self (1- n)))))`.
    // Each recursive call invokes `self` as a dynamic bytecode value through `neovm_jit_call`.
    let rec = make_bc_fn(
        2,
        0,
        vec![
            Op::StackRef(0), // [self n n]
            Op::Constant(0), // [self n n 0]
            Op::Eqlsign,     // [self n (= n 0)]
            Op::GotoIfNil(6),
            Op::Constant(0), // [self n 0]
            Op::Return,
            Op::StackRef(1), // [self n self]
            Op::StackRef(2), // [self n self self]
            Op::StackRef(2), // [self n self self n]
            Op::Sub1,        // [self n self self (1- n)]
            Op::Call(2),     // [self n (funcall self self (1- n))]
            Op::Add1,        // [self n (+ 1 ...)]
            Op::Return,
        ],
        vec![Value::make_int(0)],
    );
    arm_leaf(&mut ev, rec, 2);

    // Reset the probe state so we only observe probes fired during the recursion.
    *ev.native_stack_probe_mut() = Default::default();
    let probe_before = *ev.native_stack_probe_mut();
    assert_eq!(probe_before, Default::default());

    let res = ev
        .funcall_general_untraced(rec, vec![rec, Value::make_int(35)])
        .expect("deep recursion via neovm_jit_call succeeds");
    assert_eq!(res.as_fixnum(), Some(35));

    // Recursing past depth 16 and 32 must hit `run_with_bytecode_stack_probe_sampled`
    // (at entry depth 15 -> callee depth 16, and entry depth 31 -> callee depth 32),
    // updating `NativeStackProbe` rather than skipping all probe depths due to an
    // off-by-one pre-increment cadence check.
    let probe_after = *ev.native_stack_probe_mut();
    assert_ne!(
        probe_after, probe_before,
        "sampled native-stack probe must fire when recursing past depth 16 through neovm_jit_call"
    );
}
