//! Open-era projected variable fast-read tests (all 4 pillars + BLV cache
//! invalidation + parallel-owner TSan race check while Main swaps BLVs).

use crate::emacs_core::bytecode::opcode::Op;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::{ByteCodeFunction, Vm};
use crate::emacs_core::eval::{Context, SymbolValueLookup};
use crate::emacs_core::print::print_value;
use neovm_value::forward::{CanonicalArm, alloc_objfwd};
use neovm_value::intern::intern;
use neovm_value::value::{LambdaParams, Value};

fn eval_printed(ctx: &mut Context, form: &str) -> String {
    let val = ctx.eval_str(form).unwrap_or_else(|e| {
        panic!("eval failed for `{form}`: {e:?}");
    });
    print_value(&val)
}

fn vm_varref(ctx: &mut Context, name: &'static str) -> String {
    let mut f = ByteCodeFunction::new(LambdaParams {
        required: Vec::new(),
        optional: Vec::new(),
        rest: None,
    });
    f.set_lexical(true);
    f.set_ops(vec![Op::VarRef(0), Op::Return]);
    f.set_constants(vec![Value::from_sym_id(intern(name))].into());
    f.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    let mut vm = Vm::from_context(ctx);
    match vm.execute(&f, vec![]) {
        Ok(val) => print_value(&val),
        Err(flow) => match flow.into_kind() {
            neovm_value::error::FlowKind::Signal(sig) => sig.symbol_name().to_string(),
            other => format!("{other:?}"),
        },
    }
}

fn open_era_context() -> Context {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.start_green_threads()
        .expect("start_green_threads in unit_runtime");
    ctx.ensure_live_parallel_era()
        .expect("ensure_live_parallel_era");
    ctx
}

#[test]
fn projected_var_fast_read_all_canonical_arms_through_all_four_pillars() {
    use crate::emacs_core::defvar_bool::ByteBooleanVars;

    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.obarray.intern_member("pvfr-obj");
    ctx.obarray
        .install_objfwd(intern("pvfr-obj"), alloc_objfwd(Value::fixnum(101)));
    ctx.obarray.define_int_variable("pvfr-int", 202);
    ctx.obarray
        .define_bool_variable("pvfr-bool", true, ByteBooleanVars::ErasedByLreadInit);
    ctx.eval_str(
        "(progn
           (defvar pvfr-plain 303)
           (defvar pvfr-local 404)
           (defvar pvfr-void)
           (makunbound 'pvfr-void)
           (defvaralias 'pvfr-alias-plain 'pvfr-plain)
           (defvaralias 'pvfr-alias-obj 'pvfr-obj)
           (defvaralias 'pvfr-alias-local 'pvfr-local))",
    )
    .expect("setup vars");

    // Admit threads + open live parallel era so all variables become thread-projected.
    ctx.start_green_threads().expect("start_green_threads");
    ctx.ensure_live_parallel_era()
        .expect("ensure_live_parallel_era");

    // Confirm real projection occurred and `read_var_cached` refusal contract is preserved.
    for name in [
        "pvfr-plain",
        "pvfr-obj",
        "pvfr-int",
        "pvfr-bool",
        "pvfr-local",
    ] {
        let id = intern(name);
        assert!(
            ctx.thread_projection_for_test(id).is_some(),
            "{name} must be thread-projected after era open"
        );
        assert_eq!(
            ctx.read_var_cached(id),
            None,
            "{name}: read_var_cached refusal contract must stay intact"
        );
    }

    // Pillar 1 (Vm::fast_path_var_ref), Pillar 2 (find_symbol_value_by_id),
    // Pillar 3 (VariableView::value / value_or_nil / value_in_buffer),
    // Pillar 4 (builtin_var_value / builtin_var_value_cached).
    for (name, expected) in [
        ("pvfr-plain", "303"),
        ("pvfr-obj", "101"),
        ("pvfr-int", "202"),
        ("pvfr-bool", "t"),
        ("pvfr-local", "404"),
        ("pvfr-alias-plain", "303"),
        ("pvfr-alias-obj", "101"),
        ("pvfr-alias-local", "404"),
    ] {
        let id = intern(name);
        assert_eq!(vm_varref(&mut ctx, name), expected, "{name}: Op::VarRef");
        assert_eq!(
            ctx.builtin_var_value(id)
                .map(|v| print_value(&v))
                .as_deref(),
            Some(expected),
            "{name}: builtin_var_value"
        );
        assert_eq!(
            match ctx.find_symbol_value_by_id(id).unwrap() {
                SymbolValueLookup::Bound(v) => Some(print_value(&v)),
                SymbolValueLookup::Unbound => None,
            }
            .as_deref(),
            Some(expected),
            "{name}: find_symbol_value_by_id"
        );
        assert_eq!(
            ctx.variables()
                .value_without_buffer(neovm_value::symbol::BufferlessAccess::Test, id)
                .map(|v| print_value(&v))
                .as_deref(),
            Some(expected),
            "{name}: VariableView::value_without_buffer"
        );
        assert_eq!(
            print_value(
                &ctx.variables()
                    .value_or_nil_without_buffer(neovm_value::symbol::BufferlessAccess::Test, id)
            ),
            expected,
            "{name}: VariableView::value_or_nil_without_buffer"
        );
        assert_eq!(
            ctx.variable_value_in_current_buffer(id)
                .map(|v| print_value(&v))
                .as_deref(),
            Some(expected),
            "{name}: variable_value_in_current_buffer"
        );
    }

    // Void projected variable must signal `void-variable` on Op::VarRef and
    // answer None/nil on the non-signaling views.
    let void_id = intern("pvfr-void");
    assert_eq!(vm_varref(&mut ctx, "pvfr-void"), "void-variable");
    assert_eq!(ctx.builtin_var_value(void_id), None);
    assert!(matches!(
        ctx.find_symbol_value_by_id(void_id).unwrap(),
        SymbolValueLookup::Unbound
    ));
    assert_eq!(
        ctx.variables()
            .value_without_buffer(neovm_value::symbol::BufferlessAccess::Test, void_id),
        None
    );
    assert_eq!(
        print_value(
            &ctx.variables()
                .value_or_nil_without_buffer(neovm_value::symbol::BufferlessAccess::Test, void_id)
        ),
        "nil"
    );

    // Derived live `*-consed` Int forwarder (`cons-cells-consed`) must stay live
    // when projected and still be shadowable by `let`.
    let cons_id = intern("cons-cells-consed");
    let before = vm_varref(&mut ctx, "cons-cells-consed")
        .parse::<i64>()
        .expect("cons-cells-consed fixnum");
    let _ = ctx.eval_str("(cons 1 (cons 2 (cons 3 nil)))").unwrap();
    let after_vm = vm_varref(&mut ctx, "cons-cells-consed")
        .parse::<i64>()
        .expect("cons-cells-consed fixnum");
    let after_builtin = print_value(&ctx.builtin_var_value(cons_id).unwrap())
        .parse::<i64>()
        .expect("builtin cons-cells-consed fixnum");
    assert!(
        after_vm >= before + 3,
        "cons-cells-consed must advance after conses: before={before} after={after_vm}"
    );
    assert_eq!(after_vm, after_builtin);

    // Owner `let` bindings must shadow all canonical arms (including `*-consed`
    // and aliases), and unwind cleanly back to canonical values.
    let shadowed = eval_printed(
        &mut ctx,
        "(let ((pvfr-plain 9001)
               (pvfr-obj 9002)
               (pvfr-int 9003)
               (pvfr-bool nil)
               (pvfr-local 9004)
               (cons-cells-consed 77777))
           (list pvfr-plain pvfr-alias-plain pvfr-obj pvfr-alias-obj
                 pvfr-int pvfr-bool pvfr-local pvfr-alias-local
                 cons-cells-consed))",
    );
    assert_eq!(shadowed, "(9001 9001 9002 9002 9003 nil 9004 9004 77777)");
    assert_eq!(vm_varref(&mut ctx, "pvfr-plain"), "303");
    assert_eq!(vm_varref(&mut ctx, "pvfr-bool"), "t");

    ctx.green_teardown();
}

#[test]
fn projected_var_fast_read_localized_blv_cache_hit_and_invalidation_across_buffers() {
    let mut ctx = open_era_context();
    ctx.eval_str(
        "(progn
           (defvar pvfr-blv 10)
           (setq pvfr-buf-a (get-buffer-create \"*pvfr-a*\"))
           (setq pvfr-buf-b (get-buffer-create \"*pvfr-b*\"))
           (save-current-buffer
             (set-buffer pvfr-buf-a)
             (make-local-variable 'pvfr-blv)
             (setq pvfr-blv 111)))",
    )
    .expect("setup buffers");

    let sym = intern("pvfr-blv");
    let proj = ctx
        .thread_projection_for_test(sym)
        .expect("pvfr-blv is projected");
    assert!(
        matches!(proj.arm(), CanonicalArm::Localized(_)),
        "pvfr-blv must have CanonicalArm::Localized"
    );

    // Buffer A: miss then repeat hits (BLV cache hit, slab.locals empty).
    ctx.eval_str("(set-buffer pvfr-buf-a)").unwrap();
    for _ in 0..4 {
        assert_eq!(vm_varref(&mut ctx, "pvfr-blv"), "111");
        assert_eq!(
            ctx.builtin_var_value(sym)
                .map(|v| print_value(&v))
                .as_deref(),
            Some("111")
        );
    }

    // In-place `setq` on Buffer A updates `valcell` cdr while BLV stays warm.
    ctx.eval_str("(setq pvfr-blv 112)").unwrap();
    assert_eq!(vm_varref(&mut ctx, "pvfr-blv"), "112");

    // Buffer B (no local yet): switches BLV cache to default (10), repeat hits.
    ctx.eval_str("(set-buffer pvfr-buf-b)").unwrap();
    for _ in 0..4 {
        assert_eq!(vm_varref(&mut ctx, "pvfr-blv"), "10");
        assert_eq!(
            ctx.builtin_var_value(sym)
                .map(|v| print_value(&v))
                .as_deref(),
            Some("10")
        );
    }

    // Cross-buffer read of Buffer A while Buffer B is current via VariableView::value_in_buffer.
    let buf_a_id = ctx
        .eval_str("pvfr-buf-a")
        .unwrap()
        .as_buffer_id()
        .expect("buf a id");
    let buf_a_val = {
        let buf_a = ctx.edit.buffers.get(buf_a_id);
        ctx.variables().value_in_buffer(buf_a, sym)
    };
    assert_eq!(buf_a_val.map(|v| print_value(&v)).as_deref(), Some("112"));

    // Make local in Buffer B (bumps `blv_alist_epoch`), verify miss -> `is_local == true`.
    ctx.eval_str("(progn (make-local-variable 'pvfr-blv) (setq pvfr-blv 222))")
        .unwrap();
    assert_eq!(vm_varref(&mut ctx, "pvfr-blv"), "222");

    // `let` on Buffer B populates `slab.locals` (non-empty) and shadows Buffer B's local,
    // without touching Buffer A's local; unwind empties `slab.locals`.
    let inside_let = eval_printed(
        &mut ctx,
        "(let ((pvfr-blv 555))
           (list pvfr-blv
                 (save-current-buffer (set-buffer pvfr-buf-a) pvfr-blv)
                 pvfr-blv))",
    );
    assert_eq!(inside_let, "(555 112 555)");
    assert_eq!(vm_varref(&mut ctx, "pvfr-blv"), "222");

    // `kill-local-variable` in Buffer B bumps `blv_alist_epoch` -> `is_local == false` -> default 10.
    ctx.eval_str("(kill-local-variable 'pvfr-blv)").unwrap();
    assert_eq!(vm_varref(&mut ctx, "pvfr-blv"), "10");
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(save-current-buffer (set-buffer pvfr-buf-a) pvfr-blv)"
        ),
        "112"
    );

    ctx.green_teardown();
}

#[test]
fn projected_var_fast_read_tsan_parallel_owners_read_localized_and_forwarded_while_main_swaps_blvs()
{
    crate::emacs_core::threads::with_parallel_admission_enabled_for_test(|| {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        // Bytecode reader hitting `Vm::fast_path_var_ref` on localized,
        // forwarded, and plain projected variables.
        let mut bc = ByteCodeFunction::new(LambdaParams {
            required: Vec::new(),
            optional: Vec::new(),
            rest: None,
        });
        bc.set_lexical(true);
        bc.set_ops(vec![
            Op::VarRef(0), // pvfr-tsan-loc (Localized)
            Op::VarRef(1), // case-fold-search (Localized/Forwarded)
            Op::VarRef(2), // inhibit-changing-match-data (Forwarded)
            Op::VarRef(3), // pvfr-tsan-plain (Plain)
            Op::List(4),
            Op::Return,
        ]);
        bc.set_constants(
            vec![
                Value::from_sym_id(intern("pvfr-tsan-loc")),
                Value::from_sym_id(intern("case-fold-search")),
                Value::from_sym_id(intern("inhibit-changing-match-data")),
                Value::from_sym_id(intern("pvfr-tsan-plain")),
            ]
            .into(),
        );
        bc.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(8));
        ctx.obarray
            .set_symbol_function("pvfr-tsan-bc-read", Value::make_bytecode(bc));

        ctx.eval_str(
            "(progn
               (defvar pvfr-tsan-plain 42)
               (defvar pvfr-tsan-loc 100)
               (setq pvfr-tsan-buf-a (get-buffer-create \"*pvfr-tsan-a*\"))
               (setq pvfr-tsan-buf-b (get-buffer-create \"*pvfr-tsan-b*\"))
               (save-current-buffer
                 (set-buffer pvfr-tsan-buf-a)
                 (make-local-variable 'pvfr-tsan-loc)
                 (setq pvfr-tsan-loc 101))
               (save-current-buffer
                 (set-buffer pvfr-tsan-buf-b)
                 (make-local-variable 'pvfr-tsan-loc)
                 (setq pvfr-tsan-loc 202))
               (setq pvfr-tsan-buf-c (get-buffer-create \"*pvfr-tsan-c*\"))
               (fset 'pvfr-tsan-owner-work
                 (lambda (tag)
                   (let ((acc 0) (i 0))
                     (while (< i 40)
                       (let ((snap (pvfr-tsan-bc-read))
                             (v-prop (get 'pvfr-tsan-plain 'pvfr-no-prop)))
                         (if (and (integerp (car snap))
                                  (null (nth 2 snap))
                                  (= (nth 3 snap) 42)
                                  (null v-prop))
                             (setq acc (+ acc 1)))
                         (let ((pvfr-tsan-loc (+ 1000 tag))
                               (inhibit-read-only t)
                               (case-fold-search nil))
                           (let ((snap2 (pvfr-tsan-bc-read)))
                             (if (and (= (car snap2) (+ 1000 tag))
                                      inhibit-read-only
                                      (null (nth 1 snap2)))
                                 (setq acc (+ acc 1))))))
                       (setq i (1+ i)))
                     acc))))",
        )
        .expect("setup tsan fixture");

        // Spawn 4 parallel owners while Main concurrently switches buffers,
        // swaps BLVs, and toggles buffer-local bindings on pvfr-tsan-buf-c.
        let out = eval_printed(
            &mut ctx,
            "(let ((threads (list
                             (neomacs-make-parallel-thread (lambda () (pvfr-tsan-owner-work 1)))
                             (neomacs-make-parallel-thread (lambda () (pvfr-tsan-owner-work 2)))
                             (neomacs-make-parallel-thread (lambda () (pvfr-tsan-owner-work 3)))
                             (neomacs-make-parallel-thread (lambda () (pvfr-tsan-owner-work 4)))))
                   (main-ok 0)
                   (j 0))
               (mapcar (lambda (th)
                         (if (null (neomacs-thread-parallel-p th))
                             (error \"expected parallel admission\")))
                       threads)
               (while (< j 40)
                 (set-buffer pvfr-tsan-buf-a)
                 (if (and (= (car (pvfr-tsan-bc-read)) 101)
                          (null (get 'pvfr-tsan-plain 'pvfr-no-prop)))
                     (setq main-ok (+ main-ok 1)))
                 (set-buffer pvfr-tsan-buf-b)
                 (if (= (car (pvfr-tsan-bc-read)) 202)
                     (setq main-ok (+ main-ok 1)))
                 (set-buffer pvfr-tsan-buf-c)
                 (make-local-variable 'pvfr-tsan-loc)
                 (setq pvfr-tsan-loc (+ 300 j))
                 (if (= (car (pvfr-tsan-bc-read)) (+ 300 j))
                     (setq main-ok (+ main-ok 1)))
                 (kill-local-variable 'pvfr-tsan-loc)
                 (if (= (car (pvfr-tsan-bc-read)) 100)
                     (setq main-ok (+ main-ok 1)))
                 (setq j (1+ j)))
               (list main-ok (mapcar #'thread-join threads)))",
        );
        assert_eq!(out, "(160 (80 80 80 80))");
        ctx.green_teardown();
    });
}

#[test]
fn projected_var_fast_read_projects_pending_cg_quit_flag_across_all_four_pillars() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.admit_threads().expect("admit thread projections");

    let qf_sym = intern("quit-flag");
    let iq_sym = intern("inhibit-quit");
    let qf_proj = ctx
        .obarray
        .thread_projection_of(qf_sym)
        .expect("quit-flag must be thread-projected after admit_threads");
    assert!(
        ctx.obarray.thread_projection_of(iq_sym).is_some(),
        "inhibit-quit must be thread-projected after admit_threads"
    );

    // Bytecode reader exercising Pillar 1 (Op::VarRef -> Vm::fast_path_var_ref
    // -> read_projected_value_fast) for both quit-flag and inhibit-quit.
    let mut bc = ByteCodeFunction::new(LambdaParams {
        required: Vec::new(),
        optional: Vec::new(),
        rest: None,
    });
    bc.set_lexical(true);
    bc.set_ops(vec![Op::VarRef(0), Op::VarRef(1), Op::List(2), Op::Return]);
    bc.set_constants(vec![Value::from_sym_id(qf_sym), Value::from_sym_id(iq_sym)].into());
    bc.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    ctx.obarray
        .set_symbol_function("pvfr-cg-bc-read", Value::make_bytecode(bc));

    // Configure an owned pending C-g press while inhibit-quit = t keeps it
    // from being drained by safe points.
    neovm_value::quit::install_quit_requested_tls(ctx.quit_requested.clone());
    ctx.set_inhibit_quit_value(Value::T);

    let assert_all_four_pillars = |ctx: &mut Context, expect_qf: Value, expect_iq: Value| {
        let slow_qf = match ctx.projected_value(qf_sym, qf_proj) {
            SymbolValueLookup::Bound(v) => v,
            SymbolValueLookup::Unbound => panic!("quit-flag unexpectedly unbound"),
        };
        assert_eq!(
            slow_qf.bits(),
            expect_qf.bits(),
            "slow projected_value(quit-flag)"
        );

        // Pillar 1: bytecode Op::VarRef (Vm::fast_path_var_ref)
        let bc_pair = ctx
            .eval_str("(pvfr-cg-bc-read)")
            .expect("bytecode Op::VarRef");
        assert!(bc_pair.is_cons());
        let bc_qf = bc_pair.cons_car();
        let bc_iq = bc_pair.cons_cdr().cons_car();
        assert_eq!(
            bc_qf.bits(),
            slow_qf.bits(),
            "Pillar 1 Op::VarRef quit-flag"
        );
        assert_eq!(
            bc_iq.bits(),
            expect_iq.bits(),
            "Pillar 1 Op::VarRef inhibit-quit"
        );

        // Pillar 2: Context::find_symbol_value_by_id
        let find_qf = match ctx.find_symbol_value_by_id(qf_sym).expect("find quit-flag") {
            SymbolValueLookup::Bound(v) => v,
            SymbolValueLookup::Unbound => panic!("find_symbol_value_by_id(quit-flag) unbound"),
        };
        let find_iq = match ctx
            .find_symbol_value_by_id(iq_sym)
            .expect("find inhibit-quit")
        {
            SymbolValueLookup::Bound(v) => v,
            SymbolValueLookup::Unbound => panic!("find_symbol_value_by_id(inhibit-quit) unbound"),
        };
        assert_eq!(
            find_qf.bits(),
            slow_qf.bits(),
            "Pillar 2 find_symbol_value_by_id quit-flag"
        );
        assert_eq!(
            find_iq.bits(),
            expect_iq.bits(),
            "Pillar 2 find_symbol_value_by_id inhibit-quit"
        );

        // Pillar 4: Context::builtin_var_value_cached
        let cached_qf = ctx
            .builtin_var_value_cached(qf_sym)
            .expect("builtin_var_value_cached(quit-flag)");
        let cached_iq = ctx
            .builtin_var_value_cached(iq_sym)
            .expect("builtin_var_value_cached(inhibit-quit)");
        assert_eq!(
            cached_qf.bits(),
            slow_qf.bits(),
            "Pillar 4 builtin_var_value_cached quit-flag"
        );
        assert_eq!(
            cached_iq.bits(),
            expect_iq.bits(),
            "Pillar 4 builtin_var_value_cached inhibit-quit"
        );

        // Pillar 3: VariableView::value / value_or_nil / value_in_buffer
        let cur_buf = ctx.edit.buffers.current_buffer();
        let view = ctx.variables();
        let view_iq = view
            .value_without_buffer(neovm_value::symbol::BufferlessAccess::Test, iq_sym)
            .expect("VariableView::value_without_buffer(inhibit-quit)");
        assert_eq!(
            view_iq.bits(),
            expect_iq.bits(),
            "Pillar 3 VariableView::value inhibit-quit"
        );
        let view_buf_iq = view
            .value_in_buffer(cur_buf, iq_sym)
            .expect("VariableView::value_in_buffer(inhibit-quit)");
        assert_eq!(
            view_buf_iq.bits(),
            expect_iq.bits(),
            "Pillar 3 VariableView::value_in_buffer inhibit-quit"
        );
        if matches!(
            qf_proj.arm(),
            neovm_value::forward::CanonicalArm::Forwarded(_)
        ) {
            let view_qf = view
                .value_without_buffer(neovm_value::symbol::BufferlessAccess::Test, qf_sym)
                .expect("VariableView::value_without_buffer(quit-flag)");
            let view_nil_qf = view
                .value_or_nil_without_buffer(neovm_value::symbol::BufferlessAccess::Test, qf_sym);
            let view_buf_qf = view
                .value_in_buffer(cur_buf, qf_sym)
                .expect("VariableView::value_in_buffer(quit-flag)");
            assert_eq!(
                view_qf.bits(),
                slow_qf.bits(),
                "Pillar 3 VariableView::value quit-flag"
            );
            assert_eq!(
                view_nil_qf.bits(),
                slow_qf.bits(),
                "Pillar 3 VariableView::value_or_nil quit-flag"
            );
            assert_eq!(
                view_buf_qf.bits(),
                slow_qf.bits(),
                "Pillar 3 VariableView::value_in_buffer quit-flag"
            );
        }
    };

    // Case 1: Canonical Forwarded(LispObjFwd) raw nil + owned pending C-g press.
    ctx.quit_requested.request();
    assert!(
        ctx.obarray
            .canonical_value_raw(neovm_value::symbol::CanonicalAccess::STORAGE, qf_sym)
            .unwrap_or(Value::NIL)
            .is_nil(),
        "canonical raw quit-flag stays nil"
    );
    assert_all_four_pillars(&mut ctx, Value::T, Value::T);

    // Case 2: Owner slab default binding (`specbind_projected` to nil) while a
    // new owned pending C-g press arrives inside the binding scope.
    let saved_count = ctx.specpdl.len();
    ctx.specbind_projected(qf_sym, Value::NIL)
        .expect("specbind quit-flag to nil");
    // specbind suspends the outer press, so inside the let quit-flag is nil
    // until a fresh C-g arrives.
    assert_all_four_pillars(&mut ctx, Value::NIL, Value::T);
    ctx.quit_requested.request();
    assert_all_four_pillars(&mut ctx, Value::T, Value::T);
    ctx.unbind_to(saved_count);
    // Outer pending press is restored on unwind.
    assert_all_four_pillars(&mut ctx, Value::T, Value::T);

    // Case 3: Buffer-localized quit-flag (`CanonicalArm::Localized`) with raw
    // buffer-local nil + owned pending C-g press, exercising BLV-cache-first
    // read_projected_localized_fast AND slab local_slot binding.
    // Clear the outer press before `make-local-variable` so the buffer-local
    // cell is genuinely raw `nil` (not initialized to projected `t`), then
    // raise a fresh owned pending C-g press.
    ctx.quit_requested.clear();
    ctx.eval_str(
        "(progn
           (set-buffer (get-buffer-create \"*pvfr-cg-loc*\"))
           (make-local-variable 'quit-flag))",
    )
    .expect("localize quit-flag");
    assert!(
        matches!(
            qf_proj.arm(),
            neovm_value::forward::CanonicalArm::Localized(_)
        ),
        "quit-flag should now wrap CanonicalArm::Localized"
    );
    assert_all_four_pillars(&mut ctx, Value::NIL, Value::T);
    ctx.quit_requested.request();
    assert_all_four_pillars(&mut ctx, Value::T, Value::T);

    // Case 4: Owner slab buffer-local binding on Localized quit-flag + fresh press.
    let saved_loc = ctx.specpdl.len();
    ctx.specbind_projected(qf_sym, Value::NIL)
        .expect("specbind local quit-flag to nil");
    assert_all_four_pillars(&mut ctx, Value::NIL, Value::T);
    ctx.quit_requested.request();
    assert_all_four_pillars(&mut ctx, Value::T, Value::T);
    // Also verify VariableView::value_in_buffer on the bound local slab slot.
    let cur_buf = ctx.edit.buffers.current_buffer();
    assert_eq!(
        ctx.variables()
            .value_in_buffer(cur_buf, qf_sym)
            .expect("value_in_buffer bound local quit-flag")
            .bits(),
        Value::T.bits(),
        "Pillar 3 VariableView::value_in_buffer on slab-bound local quit-flag"
    );
    ctx.unbind_to(saved_loc);

    // Clean up pending press so global ASYNC_ATTENTION returns to 0.
    ctx.quit_requested.clear();
    ctx.set_inhibit_quit_value(Value::NIL);
    assert_all_four_pillars(&mut ctx, Value::NIL, Value::NIL);
}

/// Deterministic #20387 regression test: a concurrent OS thread (input bridge /
/// signal handler / test producer) can call `quit_requested.request()` right
/// between `read_projected_value_fast_inner` and `debug_verify_projected_value_fast`.
/// Before the fix, `debug_verify_projected_value_fast` performed a second live
/// atomic read via `projected_value` and panicked with `left: Some(0)` (`nil`)
/// vs `right: Some(8)` (`t`) on `quit-flag`, aborting Green workers in debug
/// builds.
#[test]
fn projected_var_fast_read_handles_concurrent_cg_between_fast_read_and_debug_verify() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.admit_threads().expect("admit thread projections");

    let qf_sym = intern("quit-flag");
    let qf_proj = ctx
        .obarray
        .thread_projection_of(qf_sym)
        .expect("quit-flag must be thread-projected after admit_threads");
    neovm_value::quit::install_quit_requested_tls(ctx.quit_requested.clone());
    ctx.set_inhibit_quit_value(Value::T);

    let exercise_toctou = |ctx: &mut Context, label: &str| {
        ctx.quit_requested.clear();
        let quit = ctx.quit_requested.clone();
        let first = ctx.read_projected_value_fast_with_after_fast_hook_for_test(
            qf_sym,
            qf_proj,
            move || quit.request(),
        );
        assert_eq!(
            match first {
                SymbolValueLookup::Bound(v) => Some(v.bits()),
                SymbolValueLookup::Unbound => None,
            },
            Some(Value::NIL.bits()),
            "{label}: first read before concurrent C-g must return nil"
        );
        let second = ctx.read_projected_value_fast(qf_sym, qf_proj);
        assert_eq!(
            match second {
                SymbolValueLookup::Bound(v) => Some(v.bits()),
                SymbolValueLookup::Unbound => None,
            },
            Some(Value::T.bits()),
            "{label}: subsequent read after concurrent C-g must observe t"
        );
        ctx.quit_requested.clear();
    };

    // 1. Canonical Forwarded(QuitFlagObj) — exact CI crash arm.
    exercise_toctou(&mut ctx, "Forwarded(QuitFlagObj)");

    // 2. Forwarded(QuitFlagObj) with non-nil raw value ('inhibit) stays 'inhibit
    //    even when a concurrent C-g arrives before debug verification.
    let inhibit_sym = Value::symbol("inhibit");
    let saved_non_nil = ctx.specpdl.len();
    ctx.specbind_projected(qf_sym, inhibit_sym)
        .expect("specbind quit-flag to 'inhibit");
    {
        let quit = ctx.quit_requested.clone();
        let got = ctx.read_projected_value_fast_with_after_fast_hook_for_test(
            qf_sym,
            qf_proj,
            move || quit.request(),
        );
        assert_eq!(
            match got {
                SymbolValueLookup::Bound(v) => Some(v.bits()),
                SymbolValueLookup::Unbound => None,
            },
            Some(inhibit_sym.bits()),
            "non-nil raw quit-flag must not be replaced by t on concurrent C-g"
        );
        ctx.quit_requested.clear();
    }
    ctx.unbind_to(saved_non_nil);
    // GNU `unbind_to` (`eval.c:3907-3930`) saves and restores non-nil
    // `Vquit_flag` across unwind, which writes `'inhibit` back to canonical
    // `quit-flag` once the `let` binding is popped. Reset to `nil` for the
    // remaining cases.
    ctx.set_quit_flag_value(Value::NIL);

    // 3. Forwarded(QuitFlagObj) with owner-slab default binding to nil.
    let saved_slab = ctx.specpdl.len();
    ctx.specbind_projected(qf_sym, Value::NIL)
        .expect("specbind quit-flag to nil");
    exercise_toctou(&mut ctx, "Forwarded slab default binding");
    ctx.unbind_to(saved_slab);

    // 4. Localized(blv) canonical (no slab) and with owner-slab local binding.
    ctx.eval_str(
        "(progn
           (set-buffer (get-buffer-create \"*pvfr-toctou-loc*\"))
           (make-local-variable 'quit-flag))",
    )
    .expect("localize quit-flag");
    exercise_toctou(&mut ctx, "Localized(blv) canonical");

    let saved_loc = ctx.specpdl.len();
    ctx.specbind_projected(qf_sym, Value::NIL)
        .expect("specbind local quit-flag to nil");
    exercise_toctou(&mut ctx, "Localized(blv) slab local binding");
    ctx.unbind_to(saved_loc);

    ctx.quit_requested.clear();
    ctx.set_inhibit_quit_value(Value::NIL);
}

/// Negative control for #20387: bracketing `quit-flag` with
/// `(pending_before, pending_after)` over `slow_raw` MUST still panic on
/// genuine fast/slow disagreements (missing overlay when pending is steady,
/// spurious `t` when no pending press exists, or wrong value when raw storage
/// is non-nil even across a concurrent `C-g`).
#[cfg(debug_assertions)]
#[test]
fn debug_verify_still_catches_real_quit_flag_fast_slow_divergence() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.admit_threads().expect("admit thread projections");

    let qf_sym = intern("quit-flag");
    let qf_proj = ctx
        .obarray
        .thread_projection_of(qf_sym)
        .expect("quit-flag must be thread-projected after admit_threads");
    neovm_value::quit::install_quit_requested_tls(ctx.quit_requested.clone());
    ctx.set_inhibit_quit_value(Value::T);

    // 1. Steady pending C-g (`pending_before = true, pending_after = true`),
    //    raw nil: returning `nil` from fast path must panic.
    ctx.quit_requested.clear();
    ctx.quit_requested.request();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ctx.debug_verify_projected_value_fast(
            qf_sym,
            qf_proj,
            SymbolValueLookup::Bound(Value::NIL),
            None,
            Some(true),
        );
    }));
    assert!(
        res.is_err(),
        "steady pending C-g with fast=nil must still trip debug_verify_projected_value_fast"
    );

    // 2. Steady no pending C-g (`pending_before = false, pending_after = false`),
    //    raw nil: returning `t` from fast path must panic.
    ctx.quit_requested.clear();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ctx.debug_verify_projected_value_fast(
            qf_sym,
            qf_proj,
            SymbolValueLookup::Bound(Value::T),
            None,
            Some(false),
        );
    }));
    assert!(
        res.is_err(),
        "steady idle quit-flag with fast=t must still trip debug_verify_projected_value_fast"
    );

    // 3. Non-nil raw value (`'inhibit`) even across a concurrent `false -> true`
    //    transition: returning `t` instead of `'inhibit` must panic.
    let saved = ctx.specpdl.len();
    ctx.specbind_projected(qf_sym, Value::symbol("inhibit"))
        .expect("specbind quit-flag to 'inhibit");
    ctx.quit_requested.request();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ctx.debug_verify_projected_value_fast(
            qf_sym,
            qf_proj,
            SymbolValueLookup::Bound(Value::T),
            None,
            Some(false),
        );
    }));
    assert!(
        res.is_err(),
        "non-nil raw quit-flag ('inhibit) with fast=t must still trip debug_verify_projected_value_fast"
    );
    ctx.unbind_to(saved);
    ctx.set_quit_flag_value(Value::NIL);

    ctx.quit_requested.clear();
    ctx.set_inhibit_quit_value(Value::NIL);
}
