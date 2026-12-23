//! Heap writes (and allocation) inline in JIT code (`compile::heap_inline`):
//! every case must match the interpreter's opcode arm — result, signal, and
//! the object afterwards — and the stores the barrier must see (a concurrent
//! mark, owner tracking, an image owner) must still reach it.

use super::*;
use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::Vm;
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::value::LambdaParams;

fn lexical_fn(nargs: u32, ops: Vec<Op>, constants: Vec<Value>) -> ByteCodeFunction {
    let mut f = ByteCodeFunction::new(LambdaParams {
        required: (1..=nargs)
            .map(|id| {
                // SAFETY: fixture ids are packed into bytecode descriptors and compared,
                // never resolved against the interner vocabulary.
                unsafe { neovm_value::intern::SymId::from_raw(id) }
            })
            .collect(),
        optional: Vec::new(),
        rest: None,
    });
    f.set_lexical(true);
    f.set_ops(ops);
    f.set_constants(constants.into());
    f.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(8));
    f
}

/// `(lambda (c v) (setcar c v))` or `setcdr`.
fn store_fn(op: Op) -> ByteCodeFunction {
    lexical_fn(
        2,
        vec![Op::StackRef(1), Op::StackRef(1), op, Op::Return],
        vec![],
    )
}

fn flow_text(flow: neovm_value::error::Flow) -> String {
    match flow.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => format!(
            "signal {} {:?}",
            sig.symbol_name(),
            sig.data.iter().map(print_value).collect::<Vec<_>>()
        ),
        other => format!("{other:?}"),
    }
}

fn interpret(eval: &mut Context, f: &ByteCodeFunction, args: Vec<Value>) -> String {
    let mut vm = Vm::from_context(eval);
    match vm.execute(f, args) {
        Ok(v) => print_value(&v),
        Err(flow) => flow_text(flow),
    }
}

fn native(ctx_ptr: *mut u8, leaf: &CompiledLeaf, args: &[Value], what: &str) -> String {
    match unsafe { leaf.call(ctx_ptr, args) } {
        NativeRun::Ok(bits) => print_value(&unsafe {
            /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
            Value::from_bits(bits)
        }),
        NativeRun::Signal => flow_text(take_pending_flow().expect("flow stashed")),
        other => panic!("{what} must not leave native code: {other:?}"),
    }
}

/// Evaluate `srcs` into values kept live by a global (`inline-heap-keep`)
/// until the next call: under `NEOVM_GC_STRESS` every evaluation collects,
/// and a value held only in a Rust local would be swept.
fn keep(eval: &mut Context, srcs: &[&str]) -> Vec<Value> {
    let form = format!("(setq inline-heap-keep (list {}))", srcs.join(" "));
    let list = eval.eval_str(&form).expect("operands");
    neovm_value::value::list_to_vec(&list).expect("list")
}

fn legacy_context() -> Context {
    Context::new(crate::test_utils::unit_runtime())
}

/// A GEN1 evaluator whose collection pacing is out of the way until a test
/// asks for one minor.
fn generational_context() -> Context {
    let mut context = Context::new(crate::test_utils::unit_runtime());
    context.gc_stress = false;
    context.tagged_heap.set_gc_threshold(usize::MAX);
    context.gc_collect_exact();
    context
}

/// Run one real minor collection through the evaluator's safe point. GEN1's
/// eager promotion turns every young survivor of it into an ordinary-old
/// object; that is the production tenure path after the weak-key partition
/// change. The evaluator roots keep the test's owners alive across it.
fn minor_collection(context: &mut Context) {
    assert!(context.tagged_heap.should_run_minor(false, false));
    let before = context.gc_count;
    context.tagged_heap.set_gc_threshold(1);
    // Charge a disposable cell so this real safe point starts the next cycle.
    let _ = Value::cons(Value::T, Value::NIL);
    for _ in 0..10_000 {
        context.gc_safe_point();
        assert!(!context.tagged_heap.concurrent_mark_running());
        if context.gc_count != before {
            assert_eq!(context.gc_count, before + 1);
            assert!(!context.tagged_heap.sweep_in_progress());
            context.tagged_heap.set_gc_threshold(usize::MAX);
            return;
        }
    }
    panic!("safe-point minor did not finish");
}

fn shim_calls() -> usize {
    super::dispatch::LIST_STORE_SHIM_CALLS.with(|c| c.get())
}

const CELLS: &[&str] = &[
    "(cons 1 2)",
    "(list 1 2 3)",
    "(cons (cons 'a 'b) nil)",
    "nil",
    "'sym",
    "42",
    "(vector 1 2)",
    "\"str\"",
    "1.5",
];

const VALUES: &[&str] = &["0", "'x", "nil", "(cons 3 4)", "\"s\"", "2.5", "(vector)"];

/// Every cell shape × value through the compiled `setcar`/`setcdr` site and
/// the interpreter's opcode arm, each on a fresh cell: the same result or
/// signal and the same cell afterwards. A cons is stored inline — the shim
/// only sees the non-conses, whose signal it raises.
#[test]
fn cons_stores_match_the_interpreter_natively() {
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    for op in [Op::Setcar, Op::Setcdr] {
        let f = store_fn(op.clone());
        let leaf = compile_bytecode_function(&f).expect("store compiles");
        assert!(leaf.needs_vmctx, "{op:?}: an inline site reads the vmctx");
        for cell_src in CELLS {
            for value_src in VALUES {
                let what = format!("({op:?} {cell_src} {value_src})");
                let fresh = |eval: &mut Context| keep(eval, &[cell_src, value_src]);
                let args = fresh(&mut eval);
                let cell = args[0];
                let want = interpret(&mut eval, &f, args);
                let want_cell = print_value(&cell);
                let args = fresh(&mut eval);
                let cell = args[0];
                let before = shim_calls();
                let got = native(ctx_ptr, &leaf, &args, &what);
                assert_eq!(got, want, "{what}");
                assert_eq!(print_value(&cell), want_cell, "{what}: the cell afterwards");
                assert_eq!(
                    shim_calls() - before,
                    usize::from(!cell.is_cons()),
                    "{what}: only a non-cons reaches the shim"
                );
            }
        }
    }
}

/// Owner tracking makes the barrier window ALL: every compiled store goes to
/// the shim, whose barrier records the owner; switched off, the stores are
/// inline again.
#[test]
fn a_covering_window_sends_every_store_to_the_barrier() {
    use neovm_value::tagged::gc::WriteTrackingMode;
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let leaf = compile_bytecode_function(&store_fn(Op::Setcar)).expect("compiles");
    let args = keep(&mut eval, &["(cons 1 2)", "(list 'new)"]);
    let (cell, value) = (args[0], args[1]);

    eval.tagged_heap
        .set_write_tracking_mode(WriteTrackingMode::OwnersAndRecords);
    let before = shim_calls();
    assert_eq!(native(ctx_ptr, &leaf, &[cell, value], "tracked"), "(new)");
    assert_eq!(shim_calls() - before, 1, "the window covers every owner");
    assert!(
        eval.tagged_heap.is_dirty_owner(cell),
        "the shim's barrier recorded the owner"
    );
    eval.tagged_heap
        .set_write_tracking_mode(WriteTrackingMode::Disabled);

    let before = shim_calls();
    assert_eq!(native(ctx_ptr, &leaf, &[cell, Value::T], "untracked"), "t");
    assert_eq!(
        shim_calls() - before,
        0,
        "untracked cons store runs inline with card mark"
    );
    assert_eq!(print_value(&cell), "(t . 2)");
}

/// Builds CLIF only: no unchecked proof is ever executed. Compiler state and
/// the temporary module belong to this invocation and contain no Lisp state.
fn cons_store_clif(
    is_cdr: bool,
    proof: impl FnOnce(ClifValue, ClifValue) -> heap_inline::StoreProof,
) -> Function {
    let mut module = JITModule::new(
        cranelift_jit::JITBuilder::new(cranelift_module::default_libcall_names()).unwrap(),
    );
    let config = module.target_config();
    let groups = ShimGroups {
        throw_flow: crate::emacs_core::jit::compile::shim_refs::ThrowShimSelection::Unavailable,
        subr_spec: false,
        cbsym_spec: false,
        tier2_profile: false,
        direct_shapes: false,
        call_census: false,
        direct_framed: false,
        collection_journal: false,
        collection_observation_gate: false,
        hof: false,
    };
    let ids = ShimIds::declare(&mut module, config.default_call_conv, types::I64, groups).unwrap();
    let mut signature = Signature::new(config.default_call_conv);
    signature.params = vec![AbiParam::new(types::I64); 3];
    signature.returns.push(AbiParam::new(types::I64));
    let mut function = Function::with_name_signature(UserFuncName::user(0, 0), signature);
    let refs = RtRefs::new(
        ids,
        groups,
        &mut function,
        config.default_call_conv,
        types::I64,
    );
    let mut context = cranelift_frontend::FunctionBuilderContext::new();
    lowering::imm_pool_reset();
    {
        let mut fb = FunctionBuilder::new(&mut function, &mut context);
        let entry = fb.create_block();
        fb.append_block_params_for_function_params(entry);
        fb.switch_to_block(entry);
        fb.seal_block(entry);
        let params = fb.block_params(entry).to_vec();
        let vmctx_var = fb.declare_var(types::I64);
        fb.def_var(vmctx_var, params[0]);
        let args_slot =
            fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
        let result_slot =
            fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
        let rt = lowering::RtCtx {
            refs,
            vmctx_var,
            ptr_ty: types::I64,
            forward_atomics: crate::emacs_core::jit::compile::ForwardAtomics::for_isa(module.isa()),
            call_args_slot: args_slot,
            call_result_slot: result_slot,
            rootwin: None,
            heap: Some(params[0]),
            inline_alloc: false,
            direct_sites: std::cell::Cell::new(0),
            self_direct_source: None,
            poll: t2_profile::PollEmit::default(),
            release_epoch: None,
            inline_entry_cache: None,
        };
        let slow = fb.create_block();
        let merge = fb.create_block();
        let result = fb.declare_var(types::I64);
        heap_inline::emit_inline_cons_store_with_proof(
            &mut fb,
            &rt,
            params[1],
            params[2],
            is_cdr,
            slow,
            result,
            merge,
            proof(params[1], params[2]),
        );
        fb.switch_to_block(slow);
        fb.seal_block(slow);
        let failed = fb.ins().iconst(types::I64, 0);
        fb.ins().return_(&[failed]);
        fb.switch_to_block(merge);
        fb.seal_block(merge);
        let value = fb.use_var(result);
        fb.ins().return_(&[value]);
        fb.finalize(config);
    }
    function
}

/// The opt tier's explicit cons guard replaces only the shared store's second
/// tag test. Its exact deopt state, forced deopt and every barrier slow path
/// remain observable. Threading: the context and leaf belong to this test;
/// scoped overrides hold compiler configuration only.
#[test]
fn opt_cons_store_proofs_keep_deopt_and_barrier_paths() {
    use super::compile_pipeline_tests::captured_clif;
    use crate::emacs_core::jit::opt::ir::ParamShape;
    use neovm_value::tagged::gc::WriteTrackingMode;

    struct Settings;
    impl Drop for Settings {
        fn drop(&mut self) {
            force_opt_for_test(None, None);
            force_opt_passes_for_test(None);
            force_deopt_for_test(false);
        }
    }
    let _settings = Settings;
    force_opt_passes_for_test(Some(OptPasses::default()));
    force_deopt_for_test(false);
    let lower = |f: &ByteCodeFunction| {
        lower_leaf_full_osr_with_opt(
            f.executable_ops(),
            f.constants(),
            2,
            f.executable_gnu_byte_offset_map(),
            None,
            None,
            0,
            Some(ParamShape {
                required: 2,
                ..ParamShape::default()
            }),
        )
        .expect("store lowers")
    };
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    for op in [Op::Setcar, Op::Setcdr] {
        let is_cdr = matches!(op, Op::Setcdr);
        let owner = |owner| heap_inline::StoreProof {
            owner,
            ..Default::default()
        };
        let dynamic = cons_store_clif(is_cdr, |_, _| Default::default());
        let wrong = cons_store_clif(is_cdr, |_, other| {
            owner(heap_inline::ConsStoreProof::GuardedCons(other))
        });
        let matching = cons_store_clif(is_cdr, |cell, _| {
            owner(heap_inline::ConsStoreProof::GuardedCons(cell))
        });
        assert_eq!(
            dynamic.display().to_string(),
            wrong.display().to_string(),
            "{op:?}: mismatched proof retains identical CLIF"
        );
        let instruction_count = |clif: &Function, opcode| {
            clif.layout
                .blocks()
                .flat_map(|block| clif.layout.block_insts(block))
                .filter(|inst| clif.dfg.insts[*inst].opcode() == opcode)
                .count()
        };
        use cranelift_codegen::ir::Opcode;
        assert_eq!(
            instruction_count(&matching, Opcode::Band),
            instruction_count(&dynamic, Opcode::Band) - 1
        );
        assert_eq!(
            instruction_count(&matching, Opcode::Brif),
            instruction_count(&dynamic, Opcode::Brif) - 1
        );
        for retained in [Opcode::Load, Opcode::Store] {
            assert_eq!(
                instruction_count(&dynamic, retained),
                instruction_count(&matching, retained)
            );
        }
        let mut f = store_fn(op.clone());
        f.seal_hand_assembled_ops();
        force_opt_for_test(Some(OptMode::Off), Some(OptAdmit::ALL));
        let baseline = captured_clif(|| {
            lower(&f);
        });
        force_opt_for_test(Some(OptMode::Opt), Some(OptAdmit::ALL));
        let mut leaf = None;
        let optimized = captured_clif(|| leaf = Some(lower(&f)));
        let leaf = leaf.unwrap();
        assert_eq!(
            leaf.selected_tier(),
            crate::emacs_core::jit::compile::opt_census::SelectedTier::Opt
        );
        assert_eq!(baseline.len(), 1);
        assert_eq!(optimized.len(), 1);
        let tag_tests = |clif: &str| clif.lines().filter(|line| line.contains("band ")).count();
        assert_eq!(
            tag_tests(&optimized[0]),
            tag_tests(&baseline[0]),
            "{op:?}: explicit guard must replace the shared tag test"
        );

        for bad in [Value::NIL, Value::fixnum(3)] {
            let args = [bad, Value::T];
            let NativeRun::DeoptAt(frame) = (unsafe { leaf.call(ctx_ptr, &args) }) else {
                panic!("{op:?}: non-cons must leave through the explicit guard")
            };
            assert_eq!(frame.pc, 2);
            assert_eq!(frame.stack.as_slice(), &[bad, Value::T, bad, Value::T]);
        }

        let args = keep(&mut eval, &["(cons 'old 'old)", "(list 'new)"]);
        let (cell, value) = (args[0], args[1]);
        eval.tagged_heap
            .set_write_tracking_mode(WriteTrackingMode::OwnersAndRecords);
        let before = shim_calls();
        assert_eq!(native(ctx_ptr, &leaf, &args, "opt tracked"), "(new)");
        assert_eq!(
            shim_calls() - before,
            1,
            "{op:?}: window sends store to shim"
        );
        assert!(eval.tagged_heap.is_dirty_owner(cell));
        eval.tagged_heap
            .set_write_tracking_mode(WriteTrackingMode::Disabled);

        // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
        unsafe {
            neovm_value::test_support::authority::set_concurrent_active_for_test(
                &mut *eval.tagged_heap,
                true,
            );
        };
        let before = shim_calls();
        assert_eq!(
            native(ctx_ptr, &leaf, &[cell, Value::T], "opt marking"),
            "t"
        );
        let logged = unsafe {
            // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
            neovm_value::test_support::authority::take_satb_shared_for_test(&mut *eval.tagged_heap)
        };
        // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
        unsafe {
            neovm_value::test_support::authority::set_concurrent_active_for_test(
                &mut *eval.tagged_heap,
                false,
            );
        };
        assert_eq!(shim_calls() - before, 1, "{op:?}: mark sends store to shim");
        assert!(logged.iter().any(|old| old.bits() == value.bits()));

        force_deopt_for_test(true);
        let forced = lower(&f);
        force_deopt_for_test(false);
        let args = keep(&mut eval, &["(cons 'old 'old)", "(list 'new)"]);
        let old_cell = print_value(&args[0]);
        let before = shim_calls();
        let NativeRun::DeoptAt(frame) = (unsafe { forced.call(ctx_ptr, &args) }) else {
            panic!("{op:?}: forced guard must deopt before the store")
        };
        assert_eq!(frame.pc, 2);
        assert_eq!(
            frame.stack.as_slice(),
            &[args[0], args[1], args[0], args[1]]
        );
        assert_eq!(print_value(&args[0]), old_cell);
        assert_eq!(shim_calls(), before);
    }
}

/// GEN1's old-owner card mark reads a stored-value proof only for the exact
/// word it binds: a fixnum proof removes the age test and the mark; with the
/// tag filter off (the default) a non-fixnum proof changes nothing. GEN0 never reads either.
/// Threading: CLIF only, built and dropped by this test; no Lisp object or
/// heap state is involved.
#[test]
fn stored_value_proofs_shape_only_the_gen1_card_mark() {
    use cranelift_codegen::ir::Opcode;
    use heap_inline::{StoreProof, StoredValueClass, StoredValueProof};
    let count = |clif: &Function, opcode| {
        clif.layout
            .blocks()
            .flat_map(|block| clif.layout.block_insts(block))
            .filter(|inst| clif.dfg.insts[*inst].opcode() == opcode)
            .count()
    };
    // A card mark is the byte-wide stores of a cons store: card and summary.
    let card_marks = |clif: &Function| {
        clif.layout
            .blocks()
            .flat_map(|block| clif.layout.block_insts(block))
            .filter(|inst| {
                clif.dfg.insts[*inst].opcode() == Opcode::Store
                    && clif.dfg.value_type(clif.dfg.inst_args(*inst)[0]) == types::I8
            })
            .count()
    };
    fn proven(word: ClifValue, class: StoredValueClass) -> StoreProof {
        StoreProof {
            value: StoredValueProof::Proven(word, class),
            ..Default::default()
        }
    }
    for is_cdr in [false, true] {
        let clif = |proof: fn(ClifValue, ClifValue) -> StoreProof| cons_store_clif(is_cdr, proof);
        let dynamic = clif(|_, _| StoreProof::default());
        let fixnum = clif(|_, value| proven(value, StoredValueClass::Fixnum));
        let non_fixnum = clif(|_, value| proven(value, StoredValueClass::NonFixnum));
        let other_word = clif(|cell, _| proven(cell, StoredValueClass::Fixnum));
        let text = |clif: &Function| clif.display().to_string();
        assert_eq!(
            text(&other_word),
            text(&dynamic),
            "a proof for another word is ignored"
        );
        assert_eq!(count(&dynamic, Opcode::AtomicLoad), 0, "no bitmap test");
        assert_eq!(card_marks(&dynamic), 2, "the card and its chunk summary");
        assert_eq!(
            card_marks(&fixnum),
            0,
            "a fixnum creates no old-to-young edge"
        );
        assert_eq!(
            count(&fixnum, Opcode::Brif),
            count(&dynamic, Opcode::Brif) - 1,
            "the owner-age test goes with the mark"
        );
        assert_eq!(
            text(&non_fixnum),
            text(&dynamic),
            "with the tag filter off, a non-fixnum proof changes nothing"
        );
        assert_eq!(
            count(&fixnum, Opcode::Load),
            count(&dynamic, Opcode::Load) - 2,
            "the old-bitmap word and the table base"
        );
    }
}

/// While a concurrent mark runs the window is ALL, so a compiled store logs
/// the overwritten car in the SATB buffer (the pre-image the mark must keep)
/// exactly as the interpreter's store does; after the mark, stores are
/// inline and log nothing.
#[test]
fn a_store_during_a_concurrent_mark_logs_its_pre_image() {
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let leaf = compile_bytecode_function(&store_fn(Op::Setcar)).expect("compiles");
    let args = keep(&mut eval, &["(list 'old)", "(cons nil 2)"]);
    let (old, cell) = (args[0], args[1]);
    neovm_value::tagged::mutate::set_cons_car(cell, old);

    // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
    unsafe {
        neovm_value::test_support::authority::set_concurrent_active_for_test(
            &mut *eval.tagged_heap,
            true,
        );
    };
    let before = shim_calls();
    assert_eq!(native(ctx_ptr, &leaf, &[cell, Value::T], "marking"), "t");
    assert_eq!(
        shim_calls() - before,
        1,
        "a mark sends the store to the barrier"
    );
    let logged = unsafe {
        // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
        neovm_value::test_support::authority::take_satb_shared_for_test(&mut *eval.tagged_heap)
    };
    // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
    unsafe {
        neovm_value::test_support::authority::set_concurrent_active_for_test(
            &mut *eval.tagged_heap,
            false,
        );
    };
    assert!(
        logged.iter().any(|v| v.bits() == old.bits()),
        "the overwritten car is logged: {logged:?}"
    );

    let before = shim_calls();
    assert_eq!(native(ctx_ptr, &leaf, &[cell, Value::NIL], "quiet"), "nil");
    assert_eq!(shim_calls(), before);
    assert!(
        unsafe {
            // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
            neovm_value::test_support::authority::take_satb_shared_for_test(&mut *eval.tagged_heap)
        }
        .is_empty()
    );
}

/// An image cons (inside the dump span, the steady-state window) goes to the
/// barrier, which remembers it; a heap cons beside it is stored inline.
#[test]
fn an_image_owner_is_remembered_and_a_heap_owner_is_not() {
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let leaf = compile_bytecode_function(&store_fn(Op::Setcdr)).expect("compiles");
    let image = neovm_value::tagged::gc::fake_image::FakeImage::leak(false)
        .register_cons(&mut eval.tagged_heap);
    let args = keep(&mut eval, &["(cons 1 nil)", "(list 'young)"]);
    let (heap_cell, child) = (args[0], args[1]);

    let before = shim_calls();
    assert_eq!(native(ctx_ptr, &leaf, &[image, child], "image"), "(young)");
    assert_eq!(shim_calls() - before, 1, "the image span is in the window");
    assert!(eval.tagged_heap.is_remembered_for_test(image));

    let before = shim_calls();
    assert_eq!(
        native(ctx_ptr, &leaf, &[heap_cell, child], "heap"),
        "(young)"
    );
    assert_eq!(shim_calls(), before, "a heap cons is stored inline");
    assert!(!eval.tagged_heap.is_remembered_for_test(heap_cell));
}

/// `(lambda (cell n) (while (> n 0) (setcar cell (cons n (car cell)))
/// (inline-heap-probe (car cell)) (setq n (1- n))) cell)`: a store loop
/// whose call is a GC safe point. Under exact-GC stress on a dump-less
/// heap every safe point collects — the first cycle stop-the-world, the
/// rest concurrent (marks and sweep slices land between the stores) — and
/// the list the stores build must come out whole.
fn store_loop_fn() -> ByteCodeFunction {
    lexical_fn(
        2,
        vec![
            Op::StackRef(0),   // 0: n              [cell n n]
            Op::Constant(0),   // 1: 0              [cell n n 0]
            Op::Gtr,           // 2                 [cell n b]
            Op::GotoIfNil(19), // 3                 [cell n]
            Op::StackRef(1),   // 4: cell           [cell n cell]
            Op::StackRef(1),   // 5: n              [cell n cell n]
            Op::StackRef(3),   // 6: cell           [cell n cell n cell]
            Op::Car,           // 7                 [cell n cell n c]
            Op::Cons,          // 8                 [cell n cell (n . c)]
            Op::Setcar,        // 9                 [cell n x]
            Op::Constant(1),   // 10: probe         [cell n x f]
            Op::StackRef(1),   // 11: x             [cell n x f x]
            Op::Call(1),       // 12                [cell n x r]
            Op::Pop,           // 13                [cell n x]
            Op::Pop,           // 14                [cell n]
            Op::StackRef(0),   // 15: n             [cell n n]
            Op::Sub1,          // 16                [cell n n-1]
            Op::StackSet(1),   // 17                [cell n-1]
            Op::Goto(0),       // 18
            Op::StackRef(1),   // 19: cell          [cell n cell]
            Op::Return,        // 20
        ],
        vec![Value::make_int(0), Value::symbol("inline-heap-probe")],
    )
}

fn check_counted_list(list: Value, n: i64, what: &str) {
    let items = neovm_value::value::list_to_vec(&list).expect("a proper list");
    assert_eq!(items.len() as i64, n, "{what}: length");
    for (i, item) in items.iter().enumerate() {
        assert_eq!(*item, Value::make_int(i as i64 + 1), "{what}: element {i}");
    }
}

#[test]
fn a_store_loop_survives_collections_at_every_safe_point() {
    let mut eval = legacy_context();
    eval.eval_str("(fset (quote inline-heap-probe) (lambda (x) (list x (cons x x))))")
        .expect("probe");
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let f = store_loop_fn();
    let leaf = compile_bytecode_function_with(&f, Some(&eval.obarray)).expect("compiles");
    assert!(leaf.needs_vmctx);
    const N: i64 = 400;
    let collections_before = eval.tagged_heap.gc_collections();
    eval.gc_stress = true;
    for round in 0..4 {
        let cell = eval.eval_str("(cons nil nil)").expect("cell");
        match unsafe { leaf.call(ctx_ptr, &[cell, Value::make_int(N)]) } {
            NativeRun::Ok(bits) => {
                let cell = unsafe {
                    /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                    Value::from_bits(bits)
                };
                check_counted_list(cell.cons_car(), N, &format!("round {round}"));
            }
            other => panic!("the loop must run natively: {other:?}"),
        }
    }
    eval.gc_stress = false;
    assert!(
        eval.tagged_heap.gc_collections() > collections_before + 10,
        "the stress collected ({} cycles)",
        eval.tagged_heap.gc_collections() - collections_before
    );
    assert_eq!(eval.jit_root_stack_top, 0);
}

/// `NEOVM_JIT_INLINE_HEAP_WRITE=off`: no inline store is emitted and every
/// store reaches the shim (the single-build A/B). Nextest runs each test in
/// its own process, so the knob is read fresh here.
#[test]
fn the_inline_heap_write_knob_turns_the_inline_stores_off() {
    unsafe { std::env::set_var("NEOVM_JIT_INLINE_HEAP_WRITE", "off") };
    assert!(!super::jit_inline_heap_write_on());
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    #[cfg(debug_assertions)]
    let emitted =
        super::heap_inline::INLINE_HEAP_STORES_EMITTED.load(std::sync::atomic::Ordering::Relaxed);
    let leaf = compile_bytecode_function(&store_fn(Op::Setcar)).expect("compiles");
    #[cfg(debug_assertions)]
    assert_eq!(
        super::heap_inline::INLINE_HEAP_STORES_EMITTED.load(std::sync::atomic::Ordering::Relaxed),
        emitted,
        "no inline store under the knob"
    );
    assert!(!leaf.needs_vmctx);
    let cell = keep(&mut eval, &["(cons 1 2)"])[0];
    let before = shim_calls();
    assert_eq!(native(ctx_ptr, &leaf, &[cell, Value::T], "knob off"), "t");
    assert_eq!(shim_calls() - before, 1);
}

// ---- `aset` of a plain vector or record ----

/// `(lambda (a i v) (aset a i v))`
fn aset_fn() -> ByteCodeFunction {
    lexical_fn(
        3,
        vec![
            Op::StackRef(2),
            Op::StackRef(2),
            Op::StackRef(2),
            Op::Aset,
            Op::Return,
        ],
        vec![],
    )
}

fn aset_shim_calls() -> usize {
    super::dispatch::ASET_SHIM_CALLS.with(|c| c.get())
}

/// The storage probe finds the owned/mapped discriminant on this toolchain:
/// if a compiler change moves it, inline `aset` silently stays off, and this
/// is what notices.
#[test]
fn the_owned_storage_probe_answers_on_this_toolchain() {
    use neovm_value::tagged::header::LispValueVec;
    assert!(LispValueVec::jit_slice_offsets().is_some());
    let (offset, word) = LispValueVec::jit_owned_probe().expect("the niche is found");
    assert_eq!(offset % std::mem::size_of::<usize>(), 0);
    let backing = [const { neovm_value::tagged::header::AtomicTaggedValue::new(Value::T) }; 3];
    let mapped = unsafe { LispValueVec::mapped(backing.as_ptr(), 3) };
    let owned = LispValueVec::owned(vec![Value::NIL; 4]);
    let read = |v: &LispValueVec| unsafe {
        (v as *const LispValueVec as *const u8)
            .add(offset)
            .cast::<usize>()
            .read_unaligned()
    };
    assert_eq!(read(&mapped), word);
    assert_ne!(read(&owned), word);
}

/// The shapes `aset` stores inline never reach the shim; everything the
/// shim must decide — strings, bool-vectors, char-tables, out-of-range or
/// non-fixnum indices, non-arrays — still does, with the interpreter's
/// answer (the full shape matrix is `array_shims`'
/// `array_sites_match_the_interpreter_natively`, run with this inline path).
#[test]
fn plain_vector_and_record_stores_stay_inline() {
    let mut eval = legacy_context();
    // Prevent `keep()`'s `eval_str` from running a stress GC that promotes
    // freshly allocated young vectors/records to old before the inline store.
    eval.gc_stress = false;
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let f = aset_fn();
    // Without the string intrinsic (`NEOVM_JIT_LEAF=string`), whatever the
    // environment says: a string store here must reach the shim.
    force_leaf_knob_for_test(Some(LeafKnob::OFF));
    // And without the retired slot-0 test (`NEOVM_JIT_AREF_SLOT0`).
    super::force_aref_slot0_for_test(Some(false));
    let leaf = compile_bytecode_function(&f).expect("aset compiles");
    super::force_aref_slot0_for_test(None);
    force_leaf_knob_for_test(None);
    assert!(leaf.needs_vmctx);
    let cases: &[(&str, &str, &str, bool)] = &[
        ("(vector 1 2 3)", "2", "'z", true),
        ("(vector 1 2 3)", "0", "(cons 1 2)", true),
        ("(record 'foo 1 2)", "1", "\"s\"", true),
        ("(record 'foo 1 2)", "0", "'bar", true),
        ("(make-vector 1 nil)", "0", "1.5", true),
        ("(vector 1 2 3)", "3", "'z", false),
        ("(vector 1 2 3)", "-1", "'z", false),
        ("(vector 1 2 3)", "'x", "'z", false),
        ("(vector)", "0", "'z", false),
        ("(make-bool-vector 5 nil)", "1", "t", false),
        ("(make-char-table 'foo 7)", "1", "'z", false),
        (
            "(let ((v (make-vector 80 nil))) (aset v 0 '--char-table--) v)",
            "3",
            "'d",
            true,
        ),
        ("(make-string 3 ?a)", "1", "98", false),
        ("(cons 1 2)", "0", "'z", false),
        ("nil", "0", "'z", false),
    ];
    // Perform one primitive store before measuring each shape.
    let warm = keep(&mut eval, &["(vector 0)"])[0];
    native(
        ctx_ptr,
        &leaf,
        &[warm, Value::make_int(0), Value::T],
        "warm",
    );
    for (array_src, index_src, value_src, inline) in cases {
        let what = format!("(aset {array_src} {index_src} {value_src})");
        let fresh = |eval: &mut Context| keep(eval, &[array_src, index_src, value_src]);
        let args = fresh(&mut eval);
        let array = args[0];
        let want = interpret(&mut eval, &f, args);
        let want_array = print_value(&array);
        let args = fresh(&mut eval);
        let array = args[0];
        let before = aset_shim_calls();
        let got = native(ctx_ptr, &leaf, &args, &what);
        assert_eq!(got, want, "{what}");
        assert_eq!(
            print_value(&array),
            want_array,
            "{what}: the array afterwards"
        );
        assert_eq!(
            aset_shim_calls() - before,
            usize::from(!inline),
            "{what}: inline={inline}"
        );
    }
}

/// With the string intrinsic on (`NEOVM_JIT_LEAF=string`, I2) an `aset`
/// site tries the inline vector store first, the inline string store on
/// its miss path, then the shim: a vector or record store stays inline, a
/// same-width string store is still answered inline by the string store,
/// and everything else reaches the shim, all as the interpreter answers.
#[test]
fn a_string_store_still_reaches_the_string_inline_behind_the_vector_store() {
    #[cfg(debug_assertions)]
    use std::sync::atomic::Ordering;
    let mut eval = legacy_context();
    // Prevent `keep()`'s `eval_str` from running a stress GC that promotes
    // freshly allocated young vectors/records to old before the inline store.
    eval.gc_stress = false;
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let f = aset_fn();
    #[cfg(debug_assertions)]
    let (heap0, string0) = (
        super::heap_inline::INLINE_HEAP_STORES_EMITTED.load(Ordering::Relaxed),
        super::lowering::STRING_ASET_INLINE_EMITTED.load(Ordering::Relaxed),
    );
    force_leaf_knob_for_test(Some(LeafKnob {
        string: true,
        ..LeafKnob::OFF
    }));
    let leaf = compile_bytecode_function(&f).expect("aset compiles");
    force_leaf_knob_for_test(None);
    #[cfg(debug_assertions)]
    {
        assert!(
            super::heap_inline::INLINE_HEAP_STORES_EMITTED.load(Ordering::Relaxed) > heap0,
            "the vector store was emitted"
        );
        assert!(
            super::lowering::STRING_ASET_INLINE_EMITTED.load(Ordering::Relaxed) > string0,
            "the string store was emitted"
        );
    }
    let cases: &[(&str, &str, &str, bool)] = &[
        ("(vector 1 2 3)", "2", "'z", true),
        ("(record 'foo 1 2)", "1", "\"s\"", true),
        ("(make-string 3 ?a)", "1", "98", true),
        ("(string-to-multibyte (make-string 3 ?a))", "2", "127", true),
        // A width change, a non-array, a bad index: the shim.
        (
            "(string-to-multibyte (make-string 3 ?a))",
            "1",
            "200",
            false,
        ),
        ("(cons 1 2)", "0", "'z", false),
        ("(vector 1 2 3)", "3", "'z", false),
    ];
    // Perform one primitive store before measuring each shape.
    let warm = keep(&mut eval, &["(vector 0)"])[0];
    native(
        ctx_ptr,
        &leaf,
        &[warm, Value::make_int(0), Value::T],
        "warm",
    );
    for (array_src, index_src, value_src, inline) in cases {
        let what = format!("(aset {array_src} {index_src} {value_src})");
        let fresh = |eval: &mut Context| keep(eval, &[array_src, index_src, value_src]);
        let args = fresh(&mut eval);
        let array = args[0];
        let want = interpret(&mut eval, &f, args);
        let want_array = print_value(&array);
        let args = fresh(&mut eval);
        let array = args[0];
        let before = aset_shim_calls();
        let got = native(ctx_ptr, &leaf, &args, &what);
        assert_eq!(got, want, "{what}");
        assert_eq!(
            print_value(&array),
            want_array,
            "{what}: the array afterwards"
        );
        assert_eq!(
            aset_shim_calls() - before,
            usize::from(!inline),
            "{what}: inline={inline}"
        );
    }
}

/// Baset stores inline without a function-epoch gate. Unrelated function-cell
/// writes and replacing aset itself leave the primitive opcode unchanged.
#[test]
fn function_cell_writes_do_not_regate_inline_aset() {
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let leaf = compile_bytecode_function(&aset_fn()).expect("aset compiles");
    let v = eval
        .eval_str("(setq aset-epoch-vector (vector 0 0))")
        .expect("v");
    let store = |eval: &mut Context, n: i64| {
        let _ = eval;
        native(
            ctx_ptr,
            &leaf,
            &[v, Value::make_int(1), Value::make_int(n)],
            "aset",
        )
    };
    store(&mut eval, 1);
    let before = aset_shim_calls();
    store(&mut eval, 2);
    assert_eq!(aset_shim_calls(), before, "an armed cell stores inline");

    eval.eval_str("(fset 'aset-epoch-mover (lambda () nil))")
        .expect("fset");
    let before = aset_shim_calls();
    store(&mut eval, 3);
    assert_eq!(
        aset_shim_calls(),
        before,
        "a moved function epoch leaves Baset inline"
    );
    let before = aset_shim_calls();
    store(&mut eval, 4);
    assert_eq!(aset_shim_calls(), before, "still inline");
    assert_eq!(print_value(&v), "[0 4]");

    eval.eval_str(
        "(progn (defvar aset-orig (symbol-function 'aset))
                (fset 'aset (lambda (a i v) (funcall aset-orig a i (list v)))))",
    )
    .expect("redefine");
    for n in 5..8 {
        let before = aset_shim_calls();
        store(&mut eval, n);
        assert_eq!(
            aset_shim_calls(),
            before,
            "Baset remains inline when aset is redefined"
        );
    }
    assert_eq!(print_value(&v), "[0 7]");
    eval.eval_str("(fset 'aset aset-orig)").expect("restore");
}

/// Tenured owners: a tenured non-image owner the remembered set lacks goes to
/// the shim once, whose barrier remembers it; from then on its stores are
/// inline. An image vector (in the window, and mapped storage a store must
/// copy) always goes to the shim.
///
/// Both tenured kinds are covered. A (a vector) is a loader-stamped image
/// resident: the fake image's first partition cycle makes it permanent. B (a
/// record) is a runtime allocation tenured through GEN1's real ageing path: a
/// minor collection promotes every young survivor eagerly. The remembered
/// routes differ and are asserted: the permanent owner enters the persistent
/// set, the ordinary-old owner only the claimed remembered log.
#[test]
fn tenured_owners_store_inline_once_remembered() {
    let mut eval = generational_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let leaf = compile_bytecode_function(&aset_fn()).expect("aset compiles");
    // (b) Runtime old: create the owner, then let one real minor promote it.
    eval.eval_str("(setq aset-old-b (record 'r 1 2))")
        .expect("runtime owner");
    minor_collection(&mut eval);
    let b = eval.eval_str("aset-old-b").expect("runtime owner");
    assert!(eval.tagged_heap.value_is_old_for_test(b));
    // (a) Image resident: stamp the row the way the pdump loader stamps a
    // reconstructed row, then let the first partition cycle make it permanent.
    eval.eval_str("(setq aset-old-a (vector 1 2 3))")
        .expect("image owner");
    let a = eval.eval_str("aset-old-a").expect("image owner");
    assert_eq!(
        eval.tagged_heap.note_image_object(a),
        neovm_value::tagged::gc::ImageStamp::Stamped
    );
    let image = neovm_value::tagged::gc::fake_image::FakeImage::leak(true);
    image.register_cons(&mut eval.tagged_heap);
    let image_vector = image.register_vector(&mut eval.tagged_heap);
    eval.eval_str("(garbage-collect)")
        .expect("first partition cycle");
    let a = eval.eval_str("aset-old-a").expect("image owner");
    let b = eval.eval_str("aset-old-b").expect("runtime owner");
    assert!(eval.tagged_heap.value_is_old_for_test(a));
    assert!(eval.tagged_heap.value_is_old_for_test(b));
    // Perform an initial primitive store before measuring the barriers.
    let young = keep(&mut eval, &["(vector 0)"])[0];
    native(
        ctx_ptr,
        &leaf,
        &[young, Value::make_int(0), Value::T],
        "arm",
    );

    // (owner, permanent): the permanent image resident's remembered fact goes
    // to the persistent set; the ordinary-old owner's only to the claimed log.
    for (owner, permanent) in [(a, true), (b, false)] {
        assert!(!eval.tagged_heap.is_remembered_for_test(owner));
        let child = keep(&mut eval, &["(list 'young-child)"])[0];
        let before = aset_shim_calls();
        native(ctx_ptr, &leaf, &[owner, Value::make_int(1), child], "first");
        assert_eq!(
            aset_shim_calls() - before,
            1,
            "{owner:?}: the barrier remembers it"
        );
        assert!(eval.tagged_heap.is_remembered_for_test(owner));
        assert_eq!(
            eval.tagged_heap.is_persistently_remembered_for_test(owner),
            permanent,
            "{owner:?}: permanent owners are the only persistent route"
        );
        assert!(
            eval.tagged_heap.is_claimed_remembered_for_test(owner),
            "{owner:?}: the claim remembers it in the mutator log"
        );
        let before = aset_shim_calls();
        for n in 0..4 {
            let child = keep(&mut eval, &["(list 'another)"])[0];
            native(ctx_ptr, &leaf, &[owner, Value::make_int(2), child], "again");
            let _ = n;
        }
        assert_eq!(
            aset_shim_calls(),
            before,
            "{owner:?}: remembered owners store inline"
        );
    }
    // The young children stored into the old owners survive a collection
    // (the remembered set re-seeds them).
    eval.eval_str("(garbage-collect)").expect("second cycle");
    assert_eq!(print_value(&a), "[1 (young-child) (another)]");
    assert_eq!(print_value(&b), "#s(r (young-child) (another))");

    let before = aset_shim_calls();
    assert_eq!(
        native(
            ctx_ptr,
            &leaf,
            &[image_vector, Value::make_int(0), Value::T],
            "image"
        ),
        "t"
    );
    assert_eq!(
        aset_shim_calls() - before,
        1,
        "an image vector takes the shim"
    );
    assert_eq!(print_value(&image_vector), "[t 9 9]");
}

/// GEN0 has no old generation for runtime allocations, so the only tenured
/// owners there are loader-stamped image residents. Stamp both owners the way
/// the pdump loader stamps a reconstructed row; the fake image's first
/// partition cycle makes them permanent (`ImageResident::from_image_row` ->
/// `make_permanent`, mark_sweep.rs), and the first inline store into each is
/// remembered once on the persistent route. A runtime object stays young in
/// GEN0 (mark_sweep.rs's `None` arm) and never enters the remembered set.
#[test]
fn gen0_image_residents_are_tenured_and_store_inline_once_remembered() {
    let mut eval = legacy_context();
    // Prevent `keep()`'s `eval_str` from running stress GCs between the
    // remembered-owner inline store assertions (matches `generational_context`).
    eval.gc_stress = false;
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let leaf = compile_bytecode_function(&aset_fn()).expect("aset compiles");
    eval.eval_str("(setq aset-old-a (vector 1 2 3) aset-old-b (record 'r 1 2))")
        .expect("owners");
    let a = eval.eval_str("aset-old-a").expect("a");
    let b = eval.eval_str("aset-old-b").expect("b");
    assert_eq!(
        eval.tagged_heap.note_image_object(a),
        neovm_value::tagged::gc::ImageStamp::Stamped
    );
    assert_eq!(
        eval.tagged_heap.note_image_object(b),
        neovm_value::tagged::gc::ImageStamp::Stamped
    );
    let image = neovm_value::tagged::gc::fake_image::FakeImage::leak(true);
    image.register_cons(&mut eval.tagged_heap);
    let image_vector = image.register_vector(&mut eval.tagged_heap);
    eval.eval_str("(garbage-collect)")
        .expect("first partition cycle");
    let a = eval.eval_str("aset-old-a").expect("a");
    let b = eval.eval_str("aset-old-b").expect("b");
    // Permanent implies tenured; both are loader-stamped image rows.
    assert!(eval.tagged_heap.value_is_old_for_test(a));
    assert!(eval.tagged_heap.value_is_old_for_test(b));
    // Perform an initial primitive store before measuring the barriers.
    let young = keep(&mut eval, &["(vector 0)"])[0];
    native(
        ctx_ptr,
        &leaf,
        &[young, Value::make_int(0), Value::T],
        "arm",
    );
    for owner in [a, b] {
        assert!(!eval.tagged_heap.is_remembered_for_test(owner));
        let child = keep(&mut eval, &["(list 'young-child)"])[0];
        let before = aset_shim_calls();
        native(ctx_ptr, &leaf, &[owner, Value::make_int(1), child], "first");
        assert_eq!(
            aset_shim_calls() - before,
            1,
            "{owner:?}: the barrier remembers it"
        );
        assert!(eval.tagged_heap.is_remembered_for_test(owner));
        assert!(
            eval.tagged_heap.is_persistently_remembered_for_test(owner),
            "{owner:?}: a permanent owner is remembered persistently"
        );
        let before = aset_shim_calls();
        for n in 0..4 {
            let child = keep(&mut eval, &["(list 'another)"])[0];
            native(ctx_ptr, &leaf, &[owner, Value::make_int(2), child], "again");
            let _ = n;
        }
        assert_eq!(
            aset_shim_calls(),
            before,
            "{owner:?}: remembered owners store inline"
        );
    }
    // The young children stored into the permanent owners survive a collection
    // (the persistent remembered set re-seeds them).
    eval.eval_str("(garbage-collect)").expect("second cycle");
    assert_eq!(print_value(&a), "[1 (young-child) (another)]");
    assert_eq!(print_value(&b), "#s(r (young-child) (another))");

    let before = aset_shim_calls();
    assert_eq!(
        native(
            ctx_ptr,
            &leaf,
            &[image_vector, Value::make_int(0), Value::T],
            "image"
        ),
        "t"
    );
    assert_eq!(
        aset_shim_calls() - before,
        1,
        "mapped image storage takes the shim"
    );
    assert_eq!(print_value(&image_vector), "[t 9 9]");
}

// ---- inline allocation: conses and float boxes ----

fn allocs_emitted() -> usize {
    #[cfg(debug_assertions)]
    {
        super::heap_inline::INLINE_ALLOCS_EMITTED.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(debug_assertions))]
    {
        0
    }
}

fn conses_counted() -> i64 {
    Value::memory_use_counts_snapshot()[0]
}

fn floats_counted() -> i64 {
    Value::memory_use_counts_snapshot()[1]
}

/// `(lambda (n) (let ((acc nil)) (while (> n 0) (setq acc (cons n acc))
/// (when (= n HALF) (inline-alloc-probe)) (setq n (1- n))) acc))`: a cons
/// loop whose call (only when `n` is `half`) is a safe point.
fn cons_loop_fn(half: i64) -> ByteCodeFunction {
    lexical_fn(
        1,
        vec![
            Op::Nil,           // 0: acc              [n acc]
            Op::StackRef(1),   // 1: n                [n acc n]
            Op::Constant(0),   // 2: 0                [n acc n 0]
            Op::Gtr,           // 3                   [n acc b]
            Op::GotoIfNil(20), // 4                   [n acc]
            Op::StackRef(1),   // 5: n                [n acc n]
            Op::StackRef(1),   // 6: acc              [n acc n acc]
            Op::Cons,          // 7                   [n acc c]
            Op::StackSet(1),   // 8: acc = c          [n c]
            Op::StackRef(1),   // 9: n                [n acc n]
            Op::Constant(1),   // 10: half            [n acc n half]
            Op::Eqlsign,       // 11                  [n acc b]
            Op::GotoIfNil(16), // 12                  [n acc]
            Op::Constant(2),   // 13: probe           [n acc f]
            Op::Call(0),       // 14                  [n acc r]
            Op::Pop,           // 15                  [n acc]
            Op::StackRef(1),   // 16: n               [n acc n]
            Op::Sub1,          // 17                  [n acc n-1]
            Op::StackSet(2),   // 18: n = n-1         [n-1 acc]
            Op::Goto(1),       // 19
            Op::Return,        // 20: acc
        ],
        vec![
            Value::make_int(0),
            Value::make_int(half),
            Value::symbol("inline-alloc-probe"),
        ],
    )
}

/// A compiled cons loop allocates inline and counts exactly: 10 000 conses
/// are 10 000 in `memory-use-counts`, as in the interpreter; with a forced
/// collection in the middle (through a call — the safe point closes and
/// reopens the region) the list comes out whole, and the delta is the
/// interpreter's.
#[test]
fn a_cons_loop_allocates_inline_and_counts_exactly() {
    let mut eval = legacy_context();
    eval.eval_str("(fset 'inline-alloc-probe (lambda () (garbage-collect) nil))")
        .expect("probe");
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    const N: i64 = 10_000;
    for (half, what) in [(-1, "no collection"), (N / 2, "a collection mid-loop")] {
        let f = cons_loop_fn(half);
        let emitted = allocs_emitted();
        let leaf = compile_bytecode_function_with(&f, Some(&eval.obarray)).expect("compiles");
        #[cfg(debug_assertions)]
        assert!(allocs_emitted() > emitted, "{what}: the cons is inline");
        assert!(leaf.needs_vmctx);

        let before = conses_counted();
        let want = interpret(&mut eval, &f, vec![Value::make_int(N)]);
        let interpreted = conses_counted() - before;

        let before = conses_counted();
        let got = match unsafe { leaf.call(ctx_ptr, &[Value::make_int(N)]) } {
            NativeRun::Ok(bits) => unsafe {
                /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                Value::from_bits(bits)
            },
            other => panic!("{what}: the loop must run natively: {other:?}"),
        };
        let native_delta = conses_counted() - before;
        check_counted_list(got, N, what);
        assert_eq!(print_value(&got), want, "{what}");
        assert_eq!(
            native_delta, interpreted,
            "{what}: native and interpreted count alike"
        );
        if half < 0 {
            assert_eq!(native_delta, N, "{what}: exactly one count per cons");
        }
    }
    assert_eq!(eval.jit_root_stack_top, 0);
}

/// An on-stack replacement into a cons loop enters through the function
/// entry, which hoists the heap pointer the loop's inline cons reads.
#[test]
fn osr_into_a_cons_loop_allocates_inline() {
    let mut ctx = legacy_context();
    let mut f = cons_loop_fn(-1);
    f.seal_hand_assembled_ops();
    let snapshot = [Value::make_int(500), Value::NIL];
    ctx.bc_buf.extend_from_slice(&snapshot);
    let before = conses_counted();
    let run = crate::emacs_core::jit::test_support::run_osr(&mut ctx, &f, 1, &snapshot, &[]);
    let Some(NativeRun::Ok(bits)) = run else {
        panic!("the OSR transfer must run the loop natively: {run:?}");
    };
    check_counted_list(
        unsafe {
            /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
            Value::from_bits(bits)
        },
        500,
        "osr",
    );
    assert_eq!(conses_counted() - before, 500);
    assert_eq!(ctx.jit_root_stack_top, 0);
}

/// The MIR tier's escaping cons allocates inline; a scalar-replaced one
/// allocates nothing at all.
#[test]
fn mir_conses_allocate_inline_or_not_at_all() {
    let _backend = crate::emacs_core::jit::compile::opt_mode_scope_for_test(
        crate::emacs_core::jit::compile::OptMode::Legacy,
    );
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    // (lambda (a b) (cons a (cons b nil))): both escape.
    let escaping = lexical_fn(
        2,
        vec![
            Op::StackRef(1),
            Op::StackRef(1),
            Op::Nil,
            Op::Cons,
            Op::Cons,
            Op::Return,
        ],
        vec![],
    );
    let emitted = allocs_emitted();
    let leaf = compile_bytecode_function(&escaping).expect("compiles");
    assert_eq!(leaf.tier(), leaf::LeafTier::Mir);
    #[cfg(debug_assertions)]
    assert_eq!(allocs_emitted() - emitted, 2, "two inline conses");
    let before = conses_counted();
    assert_eq!(
        native(ctx_ptr, &leaf, &[Value::make_int(1), Value::T], "escaping"),
        "(1 t)"
    );
    assert_eq!(conses_counted() - before, 2);

    // (lambda (a b) (car (cons a b))): the cons never escapes.
    let virtual_cons = lexical_fn(
        2,
        vec![
            Op::StackRef(1),
            Op::StackRef(1),
            Op::Cons,
            Op::Car,
            Op::Return,
        ],
        vec![],
    );
    let leaf = compile_bytecode_function(&virtual_cons).expect("compiles");
    assert_eq!(leaf.tier(), leaf::LeafTier::Mir);
    let before = conses_counted();
    assert_eq!(
        native(ctx_ptr, &leaf, &[Value::make_int(4), Value::T], "virtual"),
        "4"
    );
    assert_eq!(
        conses_counted() - before,
        0,
        "a scalar-replaced cons is never made"
    );
}

/// `(lambda (a b) (* a b))` with `Float` feedback: the product is boxed
/// inline — at the site (`NEOVM_JIT_FLONUM=off`) or where it escapes, at the
/// return (`resident`) — and counted once.
#[test]
fn float_boxes_are_inline_and_counted_once() {
    use crate::emacs_core::jit::NumericFeedback as NF;
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    for mode in [FlonumMode::Off, FlonumMode::Resident] {
        let mut f = lexical_fn(
            2,
            vec![Op::StackRef(1), Op::StackRef(1), Op::Mul, Op::Return],
            vec![],
        );
        f.seal_hand_assembled_ops();
        f.jit_runtime().record_numeric(2, f.ops().len(), NF::Float);
        force_flonum_mode_for_test(Some(mode));
        let emitted = allocs_emitted();
        let leaf = compile_bytecode_function(&f).expect("compiles");
        force_flonum_mode_for_test(None);
        #[cfg(debug_assertions)]
        assert!(allocs_emitted() > emitted, "{mode:?}: the box is inline");
        assert!(leaf.needs_vmctx);
        let a = Value::make_float(1.5);
        let b = Value::make_float(2.0);
        let before = floats_counted();
        let product = match unsafe { leaf.call(ctx_ptr, &[a, b]) } {
            NativeRun::Ok(bits) => unsafe {
                /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
                Value::from_bits(bits)
            },
            other => panic!("{mode:?}: must run natively: {other:?}"),
        };
        assert_eq!(product.xfloat(), 3.0, "{mode:?}");
        assert_eq!(
            floats_counted() - before,
            1,
            "{mode:?}: one float, counted once"
        );
    }
}

/// `NEOVM_JIT_INLINE_ALLOC=off`: no inline allocation is emitted; conses
/// and floats come from the shims, counted exactly the same.
#[test]
fn the_inline_alloc_knob_turns_inline_allocation_off() {
    unsafe { std::env::set_var("NEOVM_JIT_INLINE_ALLOC", "off") };
    assert!(!super::jit_inline_alloc_on());
    let mut eval = legacy_context();
    eval.eval_str("(fset 'inline-alloc-probe (lambda () nil))")
        .expect("probe");
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let f = cons_loop_fn(-1);
    let emitted = allocs_emitted();
    let leaf = compile_bytecode_function_with(&f, Some(&eval.obarray)).expect("compiles");
    assert_eq!(
        allocs_emitted(),
        emitted,
        "no inline allocation under the knob"
    );
    let before = conses_counted();
    let Some(bits) = (match unsafe { leaf.call(ctx_ptr, &[Value::make_int(300)]) } {
        NativeRun::Ok(bits) => Some(bits),
        _ => None,
    }) else {
        panic!("the loop must run natively");
    };
    check_counted_list(
        unsafe {
            /* SAFETY: NativeRun::Ok is a real Value's tagged bits */
            Value::from_bits(bits)
        },
        300,
        "knob off",
    );
    assert_eq!(conses_counted() - before, 300);
}

// ---- P3.2 L0.9 / U2.10: no slot-0 test; `NEOVM_JIT_AREF_SLOT0` ----

/// `(lambda (a i) (aref a i))`
fn aref_fn() -> ByteCodeFunction {
    lexical_fn(
        2,
        vec![Op::StackRef(1), Op::StackRef(1), Op::Aref, Op::Return],
        vec![],
    )
}

fn aref_shim_calls() -> usize {
    super::dispatch::AREF_SHIM_CALLS.with(|c| c.get())
}

/// The inline `aref` and `aset` sites have no slot-0 tagged-vector test
/// (P3.2 L0.9): plain vectors and records are read and stored inline and
/// right, including a vector whose slot 0 is `--bool-vector--`, which is a
/// plain vector since P3.2 L0.8. The measurement knob re-emits the retired
/// test, which routes that vector to the shim; the shim answers the same raw
/// slot 0, as GNU does.
#[test]
fn inline_aref_and_aset_have_no_slot0_test() {
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let f = aref_fn();
    let g = aset_fn();

    // The default, whatever the environment says.
    super::force_aref_slot0_for_test(Some(false));
    let aref = compile_bytecode_function(&f).expect("aref compiles");
    let aset = compile_bytecode_function(&g).expect("aset compiles");
    let args = keep(
        &mut eval,
        &[
            "(vector 1 2 3)",
            "(record 'r 7 8)",
            "(vector '--bool-vector-- 5 1 1)",
        ],
    );
    let (vector, record, tag_vector) = (args[0], args[1], args[2]);
    // Perform an initial primitive store before measuring the inline sites.
    native(
        ctx_ptr,
        &aset,
        &[vector, Value::make_int(0), Value::make_int(1)],
        "warm",
    );
    let reads = aref_shim_calls();
    let stores = aset_shim_calls();
    assert_eq!(
        native(ctx_ptr, &aref, &[vector, Value::make_int(2)], "vector"),
        "3"
    );
    assert_eq!(
        native(ctx_ptr, &aref, &[record, Value::make_int(2)], "record"),
        "8"
    );
    assert_eq!(
        native(
            ctx_ptr,
            &aref,
            &[tag_vector, Value::make_int(0)],
            "tag vector"
        ),
        "--bool-vector--",
        "no slot-0 test: a plain vector's slot 0"
    );
    assert_eq!(
        native(
            ctx_ptr,
            &aset,
            &[record, Value::make_int(1), Value::make_int(9)],
            "record store"
        ),
        "9"
    );
    assert_eq!(aref_shim_calls(), reads, "every read stayed inline");
    assert_eq!(aset_shim_calls(), stores, "the store stayed inline");
    assert_eq!(print_value(&record), "#s(r 9 8)");

    super::force_aref_slot0_for_test(Some(true));
    let checked = compile_bytecode_function(&f).expect("aref compiles");
    assert_eq!(
        native(
            ctx_ptr,
            &checked,
            &[tag_vector, Value::make_int(0)],
            "tag vector"
        ),
        "--bool-vector--",
        "with the retired slot-0 test the shim answers the same slot"
    );
    assert_eq!(aref_shim_calls(), reads + 1);
    super::force_aref_slot0_for_test(None);
}

/// Inline JIT `setcar` / `setcdr` bypass `store_cons_slot` when GC/observation
/// barriers are inactive, so they must still bump the syntax cons-write tick
/// (`TaggedHeap::jit_cons_write_tick`) to invalidate cached flat ASCII syntax
/// tables and regex DFA class contexts on in-place mutations of
/// `(CODE+FLAGS . MATCHING-CHAR)` entries.
#[test]
fn inline_jit_setcar_and_setcdr_invalidate_flat_ascii_syntax_caches() {
    use neovm_value::value::syntax_cons_write_tick;

    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let setcar = compile_bytecode_function(&store_fn(Op::Setcar)).expect("setcar compiles");
    let setcdr = compile_bytecode_function(&store_fn(Op::Setcdr)).expect("setcdr compiles");

    let _ = keep(
        &mut eval,
        &[
            "(let ((st (make-char-table 'syntax-table))) (aset st ?a (cons 2 nil)) (aset st ?\\( (cons 4 ?\\))) (set-syntax-table st) st)",
        ],
    );
    // Keep the syntax table and both mutable entry cons cells rooted together.
    let entries = keep(
        &mut eval,
        &[
            "(car inline-heap-keep)",
            "(aref (car inline-heap-keep) ?a)",
            "(aref (car inline-heap-keep) ?\\()",
        ],
    );
    let st = entries[0];
    let entry_a = entries[1];
    let entry_paren = entries[2];
    assert!(st.is_char_table());
    assert!(entry_a.is_cons());
    assert!(entry_paren.is_cons());

    // Warm flat ASCII syntax caches and regex DFA class cache before mutation.
    assert_eq!(
        print_value(&eval.eval_str(r#"(string-match "\\w" "a")"#).expect("match")),
        "0"
    );
    assert_eq!(
        print_value(
            &eval
                .eval_str(r#"(string-match "\\s." "a")"#)
                .expect("match")
        ),
        "nil"
    );
    assert_eq!(
        print_value(&eval.eval_str("(char-syntax ?a)").expect("char-syntax")),
        format!("{}", 'w' as i64)
    );
    assert_eq!(
        print_value(
            &eval
                .eval_str("(matching-paren ?\\()")
                .expect("matching-paren")
        ),
        format!("{}", ')' as i64)
    );

    let shims_before = shim_calls();
    let tick_before_setcar = syntax_cons_write_tick();
    assert_eq!(
        native(
            ctx_ptr,
            &setcar,
            &[entry_a, Value::fixnum(1)],
            "inline setcar on syntax entry"
        ),
        "1"
    );
    assert_eq!(
        shim_calls(),
        shims_before,
        "setcar must take the inline JIT path, not the Rust shim"
    );
    let tick_after_setcar = syntax_cons_write_tick();
    assert_ne!(
        tick_after_setcar, tick_before_setcar,
        "inline JIT setcar must advance syntax_cons_write_tick()"
    );
    assert_eq!(
        print_value(&eval.eval_str(r#"(string-match "\\w" "a")"#).expect("match")),
        "nil",
        "regex flat ASCII syntax cache must observe inline JIT setcar"
    );
    assert_eq!(
        print_value(
            &eval
                .eval_str(r#"(string-match "\\s." "a")"#)
                .expect("match")
        ),
        "0",
        "regex syntax class lookup must observe inline JIT setcar"
    );
    assert_eq!(
        print_value(&eval.eval_str("(char-syntax ?a)").expect("char-syntax")),
        format!("{}", '.' as i64)
    );

    assert_eq!(
        native(
            ctx_ptr,
            &setcdr,
            &[entry_paren, Value::fixnum(']' as i64)],
            "inline setcdr on syntax entry"
        ),
        format!("{}", ']' as i64)
    );
    assert_eq!(
        shim_calls(),
        shims_before,
        "setcdr must take the inline JIT path, not the Rust shim"
    );
    assert_ne!(
        syntax_cons_write_tick(),
        tick_after_setcar,
        "inline JIT setcdr must advance syntax_cons_write_tick()"
    );
    assert_eq!(
        print_value(
            &eval
                .eval_str("(matching-paren ?\\()")
                .expect("matching-paren")
        ),
        format!("{}", ']' as i64),
        "flat ASCII syntax cache must observe inline JIT setcdr"
    );
}

/// Exposed text-property interval plists (`text-properties-at`) must keep
/// `text_props_plist_facts_are_current()` true until an external cons write
/// actually mutates an exposed plist cell, and JIT-compiled `setcar`/`setcdr`
/// on an exposed plist cell must NEVER bypass the exposed-plist barrier.
#[test]
fn inline_jit_setcar_on_exposed_text_property_plist_invalidates_plist_facts() {
    let mut eval = legacy_context();
    let ctx_ptr = &mut eval as *mut Context as *mut u8;
    let setcar = compile_bytecode_function(&store_fn(Op::Setcar)).expect("setcar compiles");

    eval.eval_str(
        "(progn
           (erase-buffer)
           (insert \"hello world\")
           (put-text-property 1 6 'face 'bold))",
    )
    .expect("setup buffer");
    let cells = keep(
        &mut eval,
        &[
            "(cons 'unrelated 'before)",
            "(text-properties-at 1)",
            "(cdr (text-properties-at 1))",
        ],
    );
    let unrelated = cells[0];
    let live_head = cells[1];
    let live_val = cells[2];
    assert!(live_head.is_cons());
    assert!(live_val.is_cons());

    // Read-only exposure keeps buffer plist facts current (#1130).
    assert!(
        eval.edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .text_props_plist_facts_are_current()
    );

    // JIT setcar on an unrelated cons cell must NOT invalidate buffer plist facts.
    assert_eq!(
        native(
            ctx_ptr,
            &setcar,
            &[unrelated, Value::symbol("still-unrelated")],
            "jit setcar on unrelated cons"
        ),
        "still-unrelated"
    );
    assert!(
        eval.edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .text_props_plist_facts_are_current()
    );

    // JIT setcar on the exposed plist's value cell MUST invalidate plist facts
    // and be immediately visible via `get-text-property`.
    assert_eq!(
        native(
            ctx_ptr,
            &setcar,
            &[live_val, Value::symbol("italic")],
            "jit setcar on exposed plist value cell"
        ),
        "italic"
    );
    assert!(
        !eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .text_props_plist_facts_are_current()
    );
    assert_eq!(
        print_value(
            &eval
                .eval_str("(get-text-property 1 'face)")
                .expect("get-text-property")
        ),
        "italic"
    );
}

#[path = "inline_heap_store_state_consistency_test.rs"]
mod store_state_consistency_tests;
