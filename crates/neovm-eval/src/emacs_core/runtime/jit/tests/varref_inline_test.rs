//! `Op::VarRef` (GNU `Bvarref`) reads a plain symbol's value cell inline and
//! calls `neovm_jit_varref` for everything else. Each symbol shape must read
//! what the interpreter's opcode arm reads — value or signal — and the inline
//! read must be the one taken for a plain bound symbol.

use super::shims::VARREF_SHIM_CALLS;
use super::*;
use crate::emacs_core::bytecode::Vm;
use crate::emacs_core::bytecode::function_slots::FunctionParamsExt as _;
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::intern::intern;
use neovm_value::value::LambdaParams;

fn body(ops: Vec<Op>, constants: Vec<Value>) -> ByteCodeFunction {
    let mut f = ByteCodeFunction::new(LambdaParams {
        required: Vec::new(),
        optional: Vec::new(),
        rest: None,
    });
    f.set_lexical(true);
    f.set_ops(ops);
    f.set_constants(constants.into());
    f.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(8));
    f
}

/// `(lambda () SYM)`
fn reader(sym: Value) -> ByteCodeFunction {
    body(vec![Op::VarRef(0), Op::Return], vec![sym])
}

fn flow_text(flow: neovm_value::error::Flow) -> String {
    match flow.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => format!(
            "signal {} {:?}",
            sig.symbol_name(),
            sig.data
                .iter()
                .map(|value| print_value(value).into_lisp_text())
                .collect::<Vec<_>>()
        ),
        other => format!("{other:?}"),
    }
}

fn interpret(eval: &mut Context, f: &ByteCodeFunction) -> String {
    let mut vm = Vm::from_context(eval);
    match vm.execute(f, vec![]) {
        Ok(v) => print_value(&v).into_lisp_text(),
        Err(flow) => flow_text(flow),
    }
}

/// Run natively; `(answer, shim calls)`.
fn native(ctx_ptr: *mut u8, f: &ByteCodeFunction) -> (String, usize) {
    let leaf = compile_bytecode_function(f).expect("compiles");
    VARREF_SHIM_CALLS.with(|c| c.set(0));
    let answer = match unsafe { leaf.call(ctx_ptr, &[]) } {
        NativeRun::Ok(bits) => print_value(&unsafe {
            /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
            Value::from_bits(bits)
        })
        .into_lisp_text(),
        NativeRun::Signal => flow_text(take_pending_flow().expect("flow stashed")),
        other => panic!("must not leave native code: {other:?}"),
    };
    (answer, VARREF_SHIM_CALLS.with(|c| c.get()))
}

fn eval_ok(eval: &mut Context, src: &str) {
    eval.eval_str(src)
        .unwrap_or_else(|e| panic!("{src}: {e:?}"));
}

#[test]
fn every_symbol_shape_reads_as_the_interpreter_reads_it() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    eval_ok(
        &mut eval,
        "(progn
           (defvar vri-plain 42)
           (defvar vri-nil nil)
           (defvar vri-unbound)
           (defvar vri-string \"s\")
           (defvaralias 'vri-alias 'vri-plain)
           (defvar vri-local 1)
           (make-local-variable 'vri-local)
           (setq vri-local 2)
           (setq buffer-undo-list nil)
           (insert \"undoable\"))",
    );
    // (symbol, inline read expected)
    let cases: &[(&str, bool)] = &[
        ("vri-plain", true),
        ("vri-nil", true),
        ("vri-string", true),
        ("vri-unbound", false),
        ("vri-alias", false),
        ("vri-local", false),
        ("fill-column", false),
        ("case-fold-search", false),
        ("gc-cons-threshold", false),
        ("buffer-undo-list", false),
        ("t", true),
        ("nil", true),
        // Made by `Value::symbol`, never interned into this obarray: an empty
        // slot, so the shim answers (with the keyword itself).
        (":vri-keyword", false),
        ("vri-never-defined", false),
    ];
    for &(name, inline) in cases {
        let f = reader(Value::from_sym_id(intern(name)));
        let want = interpret(&mut eval, &f);
        let (got, shim_calls) = native(ctx_ptr, &f);
        assert_eq!(got, want, "{name}");
        assert_eq!(
            shim_calls == 0,
            inline,
            "{name}: inline read expected {inline}, shim called {shim_calls}x"
        );
    }
    // A let binding changes the cell the inline read sees, and the unbind
    // restores it.
    let f = reader(Value::symbol("vri-plain"));
    let depth = eval.specpdl.len();
    eval.try_specbind(neovm_value::intern::intern("vri-plain"), Value::fixnum(7))
        .expect("let");
    assert_eq!(native(ctx_ptr, &f), ("7".to_string(), 0));
    eval.unbind_to(depth);
    assert_eq!(native(ctx_ptr, &f), ("42".to_string(), 0));
    // `buffer-undo-list`'s cell is nil while the buffer holds the history:
    // the read must reach the buffer.
    assert_ne!(
        native(ctx_ptr, &reader(Value::symbol("buffer-undo-list"))).0,
        "nil"
    );
}

/// A symbol never interned into this context's obarray reads through the
/// shim, and signals as the interpreter does; a leaf compiled before the
/// obarray grew by several chunks still reads its symbol's cell.
#[test]
fn reads_survive_obarray_growth_and_absent_symbols() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let absent = Value::from_sym_id(neovm_value::intern::intern("vri-interned-globally-only"));
    let f = reader(absent);
    let want = interpret(&mut eval, &f);
    assert_eq!(native(ctx_ptr, &f).0, want);
    // An id past every chunk this obarray has: only the bounds check keeps
    // the read off the end of the spine.
    let mut far = absent;
    for i in 0..20_000 {
        far = Value::from_sym_id(neovm_value::intern::intern(&format!("vri-far-global-{i}")));
    }
    let len_slots = far.as_bare_symbol_id().expect("symbol").to_raw() as usize;
    assert!(
        len_slots >= eval.obarray.symbol_count_upper_bound_for_test(),
        "the far id is outside this obarray"
    );
    let f = reader(far);
    let want = interpret(&mut eval, &f);
    assert_eq!(native(ctx_ptr, &f), (want, 1));

    eval_ok(&mut eval, "(defvar vri-grow 'before)");
    let f = reader(Value::symbol("vri-grow"));
    let leaf = compile_bytecode_function(&f).expect("compiles");
    for i in 0..12_000 {
        eval.obarray
            .intern_member(&format!("vri-growth-filler-{i}"));
    }
    eval_ok(&mut eval, "(setq vri-grow 'after)");
    VARREF_SHIM_CALLS.with(|c| c.set(0));
    match unsafe { leaf.call(ctx_ptr, &[]) } {
        NativeRun::Ok(bits) => assert_eq!(
            print_value(&unsafe {
                /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                Value::from_bits(bits)
            })
            .into_lisp_text(),
            "after"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(VARREF_SHIM_CALLS.with(|c| c.get()), 0, "still inline");
}

/// `(lambda () (condition-case err vri-void (void-variable (list 'caught err))))`
#[test]
fn a_void_variable_reaches_a_leaf_local_handler() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    eval_ok(&mut eval, "(defvar vri-void)");
    let f = body(
        vec![
            Op::PushConditionCase(4), // 0
            Op::VarRef(0),            // 1
            Op::PopHandler,           // 2
            Op::Return,               // 3
            Op::Constant(1),          // 4: [err caught]
            Op::StackRef(1),          // 5
            Op::List(2),              // 6
            Op::Return,               // 7
        ],
        vec![Value::symbol("vri-void"), Value::symbol("caught")],
    );
    let leaf = compile_bytecode_function(&f).expect("compiles");
    match unsafe { leaf.call(ctx_ptr, &[]) } {
        NativeRun::Ok(bits) => assert_eq!(
            print_value(&unsafe {
                /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                Value::from_bits(bits)
            })
            .into_lisp_text(),
            "(caught (void-variable vri-void))"
        ),
        other => panic!("{other:?}"),
    }
    eval_ok(&mut eval, "(setq vri-void 5)");
    match unsafe { leaf.call(ctx_ptr, &[]) } {
        NativeRun::Ok(bits) => assert_eq!(
            print_value(&unsafe {
                /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                Value::from_bits(bits)
            })
            .into_lisp_text(),
            "5"
        ),
        other => panic!("{other:?}"),
    }
}

/// The shim path roots the residual stack; the inline read stores nothing.
/// A later call site must root `h` itself, so the continuation has to meet
/// the two store records: on the inline path, taken here, `h` is otherwise
/// unrooted across the collection.
///
///     (lambda () (let ((h (cons 1 2))) vri-meet (collect-and-allocate) h))
#[test]
fn a_later_call_site_roots_what_only_the_varref_shim_stored() {
    super::force_profit_gate_for_test(false);
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    eval_ok(
        &mut eval,
        "(progn (defvar vri-meet 3)
                (fset 'vri-collect (lambda () (garbage-collect) (make-list 4096 (cons 0 0)) nil)))",
    );
    let f = body(
        vec![
            Op::Constant(0), // [1]
            Op::Constant(1), // [1 2]
            Op::Cons,        // [h]
            Op::VarRef(2),   // [h v]   residual [h]
            Op::Pop,         // [h]
            Op::Constant(3), // [h f]
            Op::Call(0),     // [h r]   residual [h]
            Op::Pop,         // [h]
            Op::Return,
        ],
        vec![
            Value::fixnum(1),
            Value::fixnum(2),
            Value::symbol("vri-meet"),
            Value::symbol("vri-collect"),
        ],
    );
    let leaf = compile_bytecode_function(&f).expect("compiles");
    for _ in 0..3 {
        match unsafe { leaf.call(ctx_ptr, &[]) } {
            NativeRun::Ok(bits) => {
                let h = unsafe {
                    /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                    Value::from_bits(bits)
                };
                assert!(h.is_cons(), "h survived the collection (got {h:?})");
                assert_eq!(h.cons_car(), Value::fixnum(1));
                assert_eq!(h.cons_cdr(), Value::fixnum(2));
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn raw_varref_preserves_integer_values_across_inline_and_fallback_reads() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval_ok(
        &mut eval,
        "(progn (defvar raw-vri-plain 7)
                (defvaralias 'raw-vri-alias 'raw-vri-plain)
                (defvar raw-vri-local 8)
                (make-local-variable 'raw-vri-local)
                (setq raw-vri-local 9))",
    );
    for (name, inline) in [
        ("raw-vri-plain", true),
        ("raw-vri-alias", false),
        ("raw-vri-local", false),
    ] {
        let mut f = body(
            vec![Op::Add1, Op::VarRef(0), Op::List(2), Op::Return],
            vec![Value::from_sym_id(intern(name))],
        );
        let mut params = f
            .params()
            .named()
            .expect("named fixture parameters")
            .clone();
        params.required.push(neovm_value::intern::intern("x"));
        f.set_params(params.into());
        let leaf = compile_bytecode_function(&f).expect("raw reader compiles");
        for n in [
            Value::MOST_NEGATIVE_FIXNUM,
            -1,
            0,
            Value::MOST_POSITIVE_FIXNUM - 1,
        ] {
            let arg = Value::make_int(n);
            let want = Vm::from_context(&mut eval)
                .execute(&f, vec![arg])
                .expect("interpreter");
            let want = print_value(&want).into_lisp_text();
            VARREF_SHIM_CALLS.with(|c| c.set(0));
            let result = unsafe { leaf.call(&mut eval as *mut Context as *mut u8, &[arg]) };
            let NativeRun::Ok(bits) = result else {
                panic!("{name} {n}: {result:?}")
            };
            assert_eq!(
                print_value(&unsafe {
                    /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                    Value::from_bits(bits)
                })
                .into_lisp_text(),
                want,
                "{name} {n}"
            );
            assert_eq!(VARREF_SHIM_CALLS.with(|c| c.get()), usize::from(!inline));
            assert_eq!(eval.jit_root_stack_top, 0);
        }
    }
}

#[test]
fn raw_varref_signal_handler_receives_tagged_residual_values() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval_ok(&mut eval, "(defvar raw-vri-void)");
    let mut f = body(
        vec![
            Op::PushConditionCase(6), // handler keeps the live argument
            Op::Add1,                 // raw integer replaces that argument
            Op::VarRef(0),
            Op::PopHandler,
            Op::List(2),
            Op::Return,
            Op::List(2), // [updated integer, condition data]
            Op::Return,
        ],
        vec![Value::symbol("raw-vri-void")],
    );
    let mut params = f
        .params()
        .named()
        .expect("named fixture parameters")
        .clone();
    params.required.push(neovm_value::intern::intern("x"));
    f.set_params(params.into());
    let leaf = compile_bytecode_function(&f).expect("raw signal reader compiles");
    let result = unsafe { leaf.call(&mut eval as *mut Context as *mut u8, &[Value::make_int(-1)]) };
    let NativeRun::Ok(bits) = result else {
        panic!("{result:?}")
    };
    assert_eq!(
        print_value(&unsafe {
            /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
            Value::from_bits(bits)
        })
        .into_lisp_text(),
        "(0 (void-variable raw-vri-void))"
    );
    assert_eq!(eval.jit_root_stack_top, 0);
    eval_ok(&mut eval, "(setq raw-vri-void 5)");
    let result = unsafe { leaf.call(&mut eval as *mut Context as *mut u8, &[Value::make_int(-1)]) };
    let NativeRun::Ok(bits) = result else {
        panic!("{result:?}")
    };
    assert_eq!(
        print_value(&unsafe {
            /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
            Value::from_bits(bits)
        })
        .into_lisp_text(),
        "(0 5)"
    );
    assert_eq!(eval.jit_root_stack_top, 0);
}

#[test]
fn raw_varref_keeps_heap_roots_live_at_a_later_collecting_call() {
    super::force_profit_gate_for_test(false);
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval_ok(
        &mut eval,
        "(progn (defvar raw-vri-gc 3)
                (defvaralias 'raw-vri-gc-alias 'raw-vri-gc)
                (fset 'raw-vri-collect (lambda () (garbage-collect) (make-list 4096 (cons 0 0)) nil)))",
    );
    for name in ["raw-vri-gc", "raw-vri-gc-alias"] {
        let mut f = body(
            vec![
                Op::Constant(0),
                Op::Constant(1),
                Op::Cons, // [x heap]
                Op::StackRef(1),
                Op::Add1,
                Op::StackSet(2), // [raw heap]
                Op::VarRef(2),
                Op::Pop,
                Op::Constant(3),
                Op::Call(0),
                Op::Pop,
                Op::List(2),
                Op::Return,
            ],
            vec![
                Value::make_int(1),
                Value::make_int(2),
                Value::from_sym_id(intern(name)),
                Value::symbol("raw-vri-collect"),
            ],
        );
        let mut params = f
            .params()
            .named()
            .expect("named fixture parameters")
            .clone();
        params.required.push(neovm_value::intern::intern("x"));
        f.set_params(params.into());
        let leaf = compile_bytecode_function(&f).expect("raw collecting reader compiles");
        let before = eval.tagged_heap.gc_collections();
        for _ in 0..3 {
            let result =
                unsafe { leaf.call(&mut eval as *mut Context as *mut u8, &[Value::make_int(41)]) };
            let NativeRun::Ok(bits) = result else {
                panic!("{name}: {result:?}")
            };
            assert_eq!(
                print_value(&unsafe {
                    /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                    Value::from_bits(bits)
                })
                .into_lisp_text(),
                "(42 (1 . 2))"
            );
            assert_eq!(eval.jit_root_stack_top, 0);
        }
        assert!(eval.tagged_heap.gc_collections() >= before + 3);
    }
}

#[test]
fn reused_alias_reader_observes_retargeting_and_contextual_values() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval_ok(
        &mut eval,
        "(progn (defvar vri-alias-first 42)
                (defvar vri-alias-second 17)
                (defvaralias 'vri-alias-reused 'vri-alias-first))",
    );
    let f = reader(Value::symbol("vri-alias-reused"));
    let leaf = compile_bytecode_function(&f).expect("compiles");
    let check = |eval: &mut Context, expected: &str| {
        let want = interpret(eval, &f);
        assert_eq!(want, expected);
        VARREF_SHIM_CALLS.with(|c| c.set(0));
        let got = match unsafe { leaf.call(eval as *mut Context as *mut u8, &[]) } {
            NativeRun::Ok(bits) => print_value(&unsafe {
                /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                Value::from_bits(bits)
            })
            .into_lisp_text(),
            NativeRun::Signal => flow_text(take_pending_flow().expect("flow stashed")),
            other => panic!("alias read left native code: {other:?}"),
        };
        assert_eq!(got, want);
        assert_eq!(VARREF_SHIM_CALLS.with(|c| c.get()), 1);
    };
    check(&mut eval, "42");
    for (setup, expected) in [
        ("(defvaralias 'vri-alias-reused 'vri-alias-second)", "17"),
        ("(setq vri-alias-second nil)", "nil"),
        ("(setq vri-alias-second '(1 2))", "(1 2)"),
        ("(setq vri-alias-second 0.5)", "0.5"),
        (
            "(progn (setq vri-alias-second 23)
                  (defvaralias 'vri-alias-middle 'vri-alias-second)
                  (defvaralias 'vri-alias-reused 'vri-alias-middle))",
            "23",
        ),
        (
            "(progn (set-buffer (get-buffer-create \" *vri-alias-a*\"))
                  (defvar vri-alias-local 11)
                  (make-local-variable 'vri-alias-local)
                  (setq vri-alias-local 22)
                  (defvaralias 'vri-alias-reused 'vri-alias-local))",
            "22",
        ),
        ("(set-buffer (get-buffer-create \" *vri-alias-b*\"))", "11"),
        ("(set-buffer \" *vri-alias-a*\")", "22"),
        (
            "(progn (defvaralias 'vri-alias-reused 'gc-cons-threshold)
                  (setq gc-cons-threshold 1234567))",
            "1234567",
        ),
        (
            "(progn (defvaralias 'vri-alias-reused 'buffer-undo-list)
                  (setq buffer-undo-list '(42)))",
            "(42)",
        ),
        (
            "(progn (set-default 'buffer-undo-list t)
                  (setq buffer-undo-list '(43)))",
            "(43)",
        ),
        (
            "(progn (defvaralias 'vri-alias-reused 'vri-alias-second)
                  (makunbound 'vri-alias-second))",
            "signal void-variable [\"vri-alias-reused\"]",
        ),
    ] {
        eval_ok(&mut eval, setup);
        check(&mut eval, expected);
    }
    let alias = neovm_value::intern::intern("vri-alias-reused");
    let second = neovm_value::intern::intern("vri-alias-second");
    // Public defvaralias rejects cycles. Exercise the resolver's signal path
    // through a low-level cycle after this same native leaf already ran.
    eval.obarray.make_alias(second, alias).expect("alias edge");
    check(
        &mut eval,
        "signal cyclic-variable-indirection [\"vri-alias-reused\"]",
    );
}

#[test]
fn aliases_of_buffer_identities_keep_original_name_context() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval_ok(
        &mut eval,
        "(progn (defvar vri-identity-target 7)
                (make-local-variable 'fill-column)
                (setq fill-column 88)
                (setq buffer-undo-list '(3 4)))",
    );
    let target = neovm_value::intern::intern("vri-identity-target");
    // Public defvaralias rejects slot-backed builtins, and so does the cell:
    // a forwarded cell offers no alias transition (GNU `Fdefvaralias`,
    // `src/eval.c:665-668`), so `fill-column` keeps its slot. The dedicated
    // `buffer-undo-list` cell is plain and takes the low-level alias, which
    // still exercises the full reader's original-name buffer lookup; a
    // target-cell shortcut must not bypass that existing behavior.
    for (name, expected, alias) in [
        (
            "fill-column",
            "88",
            Err(neovm_value::symbol::MakeAliasError::Forwarded),
        ),
        ("buffer-undo-list", "(3 4)", Ok(())),
    ] {
        let f = reader(Value::from_sym_id(intern(name)));
        let leaf = compile_bytecode_function(&f).expect("compiles");
        assert_eq!(
            eval.obarray
                .make_alias(neovm_value::intern::intern(name), target),
            alias,
            "{name}"
        );
        assert_eq!(interpret(&mut eval, &f), expected);
        match unsafe { leaf.call(&mut eval as *mut Context as *mut u8, &[]) } {
            NativeRun::Ok(bits) => assert_eq!(
                print_value(&unsafe {
                    /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                    Value::from_bits(bits)
                })
                .into_lisp_text(),
                expected
            ),
            other => panic!("contextual alias read: {other:?}"),
        }
    }
}

#[test]
fn reused_local_reader_observes_cache_misses_writes_and_unbinding() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval_ok(
        &mut eval,
        "(progn (set-buffer (get-buffer-create \" *vri-cache-a*\"))
                (defvar vri-cache-local 1)
                (make-local-variable 'vri-cache-local)
                (setq vri-cache-local 2))",
    );
    let f = reader(Value::symbol("vri-cache-local"));
    let leaf = compile_bytecode_function(&f).expect("compiles");
    let check = |eval: &mut Context, expected: &str| {
        // Run native first: interpretation would otherwise warm the cache and
        // hide the native miss after a buffer/structural-epoch change.
        let got = match unsafe { leaf.call(eval as *mut Context as *mut u8, &[]) } {
            NativeRun::Ok(bits) => print_value(&unsafe {
                /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                Value::from_bits(bits)
            })
            .into_lisp_text(),
            NativeRun::Signal => flow_text(take_pending_flow().expect("flow stashed")),
            other => panic!("localized read left native code: {other:?}"),
        };
        assert_eq!(got, expected);
        assert_eq!(interpret(eval, &f), expected);
    };
    check(&mut eval, "2");
    for (setup, expected) in [
        ("(setq vri-cache-local nil)", "nil"),
        ("(setq vri-cache-local '(1 2))", "(1 2)"),
        ("(set-default 'vri-cache-local 7)", "(1 2)"),
        ("(set-buffer (get-buffer-create \" *vri-cache-b*\"))", "7"),
        (
            "(progn (make-local-variable 'vri-cache-local) (setq vri-cache-local 33))",
            "33",
        ),
        ("(set-buffer \" *vri-cache-a*\")", "(1 2)"),
        ("(kill-local-variable 'vri-cache-local)", "7"),
        (
            "(progn (make-local-variable 'vri-cache-local) (setq vri-cache-local 22))",
            "22",
        ),
        ("(garbage-collect)", "22"),
    ] {
        eval_ok(&mut eval, setup);
        check(&mut eval, expected);
    }
    // Exercise a real void local cell independently of public makunbound's
    // handling of local bindings. The cached cons must expose UNBOUND and
    // preserve it across a buffer switch, even with a bound default.
    let current = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .set_buffer_local_property_by_sym_id(
            current,
            neovm_value::intern::intern("vri-cache-local"),
            Value::UNBOUND,
        )
        .expect("local void cell");
    check(&mut eval, "signal void-variable [\"vri-cache-local\"]");
    for (setup, expected) in [
        ("(set-buffer \" *vri-cache-b*\")", "33"),
        (
            "(set-buffer \" *vri-cache-a*\")",
            "signal void-variable [\"vri-cache-local\"]",
        ),
        ("(setq vri-cache-local 55)", "55"),
        ("(kill-all-local-variables)", "7"),
        (
            "(progn (make-local-variable 'vri-cache-local) (setq vri-cache-local 22))",
            "22",
        ),
    ] {
        eval_ok(&mut eval, setup);
        check(&mut eval, expected);
    }
    let depth = eval.specpdl.len();
    eval.try_specbind(
        neovm_value::intern::intern("vri-cache-local"),
        Value::fixnum(44),
    )
    .expect("localized let");
    check(&mut eval, "44");
    eval.unbind_to(depth);
    check(&mut eval, "22");
}

#[test]
fn uninterned_symbol_varref_never_bakes_inline_var_cell_and_roots_in_reloc_data() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let canon = intern("vri-canonical-control");
    eval.obarray.set_symbol_value_id(canon, Value::fixnum(11));
    let gensym = neovm_value::intern::make_uninterned_symbol("vri-uninterned-var");
    eval.obarray.set_symbol_value_id(gensym, Value::fixnum(99));
    let gensym_blv = neovm_value::intern::make_uninterned_symbol("vri-uninterned-blv");
    eval.obarray
        .make_symbol_localized(gensym_blv, Value::fixnum(7));

    super::inline_vars::with_compile_env_for_test(&eval, || {
        assert!(
            super::inline_vars::read_site(canon.to_raw()).is_some(),
            "canonical plain symbol control should still classify for inline_vars"
        );
        for uninterned in [gensym, gensym_blv] {
            assert!(
                super::inline_vars::read_site(uninterned.to_raw()).is_none(),
                "inline_vars::read_site must not bake raw cell/BLV address for uninterned symbol"
            );
            assert!(
                super::inline_vars::set_site(uninterned.to_raw()).is_none(),
                "inline_vars::set_site must not bake raw cell/BLV address for uninterned symbol"
            );
            assert!(
                super::inline_vars::bind_site(uninterned.to_raw()).is_none(),
                "inline_vars::bind_site must not bake raw cell/BLV address for uninterned symbol"
            );
        }
    });

    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let gensym_val = Value::from_sym_id(gensym);
    let f = reader(gensym_val);
    let leaf = super::inline_vars::with_compile_env_for_test(&eval, || {
        compile_bytecode_function(&f).expect("compiles")
    });
    let got = match unsafe { leaf.call(ctx_ptr, &[]) } {
        NativeRun::Ok(bits) => print_value(&unsafe {
            /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
            Value::from_bits(bits)
        })
        .into_lisp_text(),
        other => panic!("unexpected native run: {other:?}"),
    };
    assert_eq!(got, "99");
    assert!(
        leaf.reloc_values().contains(&gensym_val),
        "compiled leaf referencing an uninterned symbol via VarRef must root it in reloc_data"
    );
}

#[test]
fn jit_gc_push_roots_uninterned_symbols_and_skips_canonical() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let saved = crate::emacs_core::eval::save_scratch_gc_roots();
    let gensym = Value::from_sym_id(
        neovm_value::intern::make_collectable_uninterned_symbol_with_name_value(Value::string(
            "jit-gc-push-gensym",
        )),
    );
    let gensym2 = Value::from_sym_id(
        neovm_value::intern::make_collectable_uninterned_symbol_with_name_value(Value::string(
            "jit-gc-push-gensym-2",
        )),
    );
    let canon = Value::symbol("jit-gc-push-canonical");
    let boot = Value::symbol("car");
    let fix = Value::fixnum(42);
    unsafe {
        super::shims::neovm_jit_gc_push(fix.bits() as i64);
        super::shims::neovm_jit_gc_push(Value::NIL.bits() as i64);
        super::shims::neovm_jit_gc_push(Value::T.bits() as i64);
        super::shims::neovm_jit_gc_push(boot.bits() as i64);
        super::shims::neovm_jit_gc_push(canon.bits() as i64);
        super::shims::neovm_jit_gc_push(gensym.bits() as i64);
        let batch = [
            fix.bits() as i64,
            Value::NIL.bits() as i64,
            Value::T.bits() as i64,
            boot.bits() as i64,
            canon.bits() as i64,
            gensym2.bits() as i64,
        ];
        super::shims::neovm_jit_gc_push_many(batch.as_ptr(), batch.len() as i64);
    }
    let mut roots = Vec::new();
    crate::emacs_core::eval::collect_thread_local_gc_roots(
        &mut roots,
        ctx.tagged_heap.tagged_heap_identity(),
        ctx.tagged_heap.gc_collections(),
        neovm_value::tagged::gc::CacheRootScan::snapshot(false),
        &mut Vec::new(),
    );
    let scratch: Vec<Value> = roots
        .into_iter()
        .filter_map(|(v, origin)| (origin == "scratch-thread-local").then_some(v))
        .collect();
    assert!(
        scratch.contains(&gensym) && scratch.contains(&gensym2),
        "neovm_jit_gc_push(_many) must root uninterned symbols; got {scratch:?}"
    );
    assert!(
        !scratch.contains(&canon) && !scratch.contains(&fix),
        "neovm_jit_gc_push(_many) should still skip canonical symbols and fixnums; got {scratch:?}"
    );
    crate::emacs_core::eval::restore_scratch_gc_roots(saved);
    let _ = &mut ctx;
}
