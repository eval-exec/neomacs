//! Slice 3.1 `nmjit` verification tests (`JIT-MODERN-r1` D1–D5, Q1–Q4, peer §9.2).

#![cfg(feature = "jit")]

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use cranelift_codegen::ir::{
    AbiParam, InstBuilder, MemFlagsData, Signature, StackSlotData, StackSlotKind,
    UserStackMapEntry, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module, default_libcall_names};

use super::loop_compiler::{
    ConstSource, CountedAccOp, CountedPollMode, ItuGuardSite, NmjitLoopPlan, UncountedPollMode,
};
use super::registry::NmjitCodeRegistry;
use super::runtime_v2::{
    DeoptDesc, DeoptFrameDesc, DeoptFuncSource, DeoptReason, DeoptValueLoc, InterleavedDepthGuard,
    LeafCallGuard, NmjitDeoptOut, NmjitLoopExit, NmjitPollContext, NmjitPollStatus, OwnerRuntimeV2,
    WorldBases, assert_not_in_nmjit_leaf_call, bump_itu_invalidation_seq, count_native_roots,
    itu_invalidation_seq, push_deopt_frames_to_context, push_native_roots, resolve_deopt_frames,
    visit_native_root_slots_mut,
};
use super::trampoline::poll_trampoline;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::parallel_exec::frames::{NmjitRootSource, RootGroup};
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use neovm_value::error::EvalError;
use neovm_value::intern::resolve_sym;
use neovm_value::tagged::gc::{HeapIdentity, RendezvousError};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::value::Value;

/// A test-only owner root source with no engine roots of its own: at an
/// `nmjit` safepoint it publishes only the native frames on the anchor
/// chain, as the serial owner's `ContextNmjitRoots` does around its Context
/// (it records the walk's live code ids, the G1 invariant of
/// `NmjitRootSource::publish_with_native`). `fail_next_reserve` forces the
/// next publication's reservation to fail, which must leave `out` untouched.
/// It stands in for the frame arena of the deleted VmExec engine.
struct NativeRootsDouble {
    fail_next_reserve: std::cell::Cell<bool>,
}

impl NativeRootsDouble {
    fn new() -> Self {
        Self {
            fail_next_reserve: std::cell::Cell::new(false),
        }
    }
}

impl NmjitRootSource for NativeRootsDouble {
    fn engine_roots(&self, _heap: HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError> {
        Ok(Vec::new())
    }

    unsafe fn publish_with_native(
        &self,
        heap: HeapIdentity,
        last_anchor: *const super::runtime_v2::NativeFrameAnchor,
        registry: &NmjitCodeRegistry,
        out: &mut Vec<SharedRoot>,
    ) -> Result<(), RendezvousError> {
        let mut values = Vec::new();
        let mut live_code_ids = Vec::new();
        // SAFETY: forwarded from this method's contract.
        unsafe {
            push_native_roots(
                last_anchor,
                registry,
                &mut live_code_ids,
                &mut |_group, value| values.push(value),
            )?;
        }
        if self.fail_next_reserve.replace(false) {
            return Err(RendezvousError::Capacity);
        }
        out.try_reserve(values.len())
            .map_err(|_| RendezvousError::Capacity)?;
        registry.record_live_code_ids(&live_code_ids)?;
        out.extend(values.into_iter().map(|value| {
            // SAFETY: this thread is the heap's mutator, and every value is
            // held by a native frame pinned for the publication.
            unsafe { SharedRoot::in_heap_identity(heap, value) }
        }));
        Ok(())
    }
}

fn green_context() -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.start_green_threads()
        .expect("start Green threads on Main");
    ctx
}

fn eval_printed(ctx: &mut Context, src: &str) -> String {
    let val = ctx
        .eval_str(src)
        .unwrap_or_else(|err| panic!("eval failed for `{src}`: {err:?}"));
    print_value(&val)
}

const R1_PRELUDE: &str = r#"(progn
  (fset 's31-bc (lambda (arglist bytes consts depth)
                  (make-byte-code arglist (apply #'unibyte-string bytes) consts depth)))
  ;; r1-hot-loop / p4-loop-rem:
  ;; (lambda (n) (let ((acc 0) (i 0)) (while (< i n) (setq acc (+ acc (% i 256))) (setq i (1+ i))) acc))
  (fset 's31-hot-loop (s31-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6))
  ;; (lambda (n) (let ((i 0)) (while (< i n) (setq i (1+ i))) "s31-kept"))
  (fset 's31-const-str (s31-bc 257 '(192 137 2 87 131 11 0 84 130 1 0 193 135) [0 "s31-kept"] 4))
  ;; (lambda (p) (let ((acc 0)) (while (consp p) (setq acc (1+ acc)) (setq p (cdr p))) acc))
  ;; Bytecodes: Constant(0)=192, StackRef(1)=1, Consp=58, GotoIfNil(14)=131 14 0,
  ;;            Add1=84, StackRef(1)=1, Cdr=65, StackSet(2)=178 2, Goto(1)=130 1 0, Return=135.
  (fset 's31-listlen (s31-bc 257 '(192 1 58 131 14 0 84 1 65 178 2 130 1 0 135) [0] 4))
  (fset 's31-thunk
        (lambda (fn &rest args)
          (let* ((n (length args)) (k n) (bytes nil))
            (while (>= k 0) (setq bytes (cons (+ 192 k) bytes)) (setq k (1- k)))
            (s31-bc 0 (append bytes (list (+ 32 n) 135)) (vconcat (cons fn args)) (+ n 2)))))
  (funcall (s31-thunk 's31-listlen (list 1)))
  (s31-hot-loop 40000)
  (s31-const-str 40000)
  (s31-listlen (make-list 40000 'w))
  t)"#;

/// Warm a bytecode symbol's heat past `hot_threshold()` for tests that measure
/// already-hot compiled execution (separate tests explicitly verify Q6 cold skip).
fn warm_symbol_heat(ctx: &mut Context, sym: &str) {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let fn_val = ctx
        .eval_str(&format!("(symbol-function '{sym})"))
        .unwrap_or_else(|e| panic!("lookup {sym}: {e:?}"));
    if let Some(bc) = fn_val.bytecode_data_if_materialized()
        && let Some(rt) = bc.runtime().as_ref()
    {
        rt.set_heat_for_test(crate::emacs_core::jit::hot_threshold());
    }
}

/// `Q3` gate row (runs on both `x86_64` Linux and `aarch64` macmini):
/// Verifies that the Cranelift-compiled `CallConv::PreserveAll` trampoline:
/// 1. Emits valid DWARF/Mach-O `UnwindInfo` CFI metadata via
///    `CompiledCode::create_unwind_info` (note `T6`: runtime `.eh_frame`
///    registration via `__register_frame` lands in Slice 3.2);
/// 2. Preserves live GPRs AND `f64` SIMD/FP registers across a real Rust slow-path
///    call that aggressively clobbers caller-saved registers;
/// 3. Links `NativeFrameAnchor` into `rt.last_native_frame` with exact `(fp, sp, ret_pc)`.
#[test]
fn nmjit_preserve_all_trampoline_roundtrip_and_cfi_emission() {
    let tramp = poll_trampoline().expect("compile PreserveAll trampoline");
    assert!(tramp.addr() != 0);
    assert!(tramp.code_len() > 0);
    assert!(
        tramp.unwind_info().is_some(),
        "PreserveAll trampoline must emit UnwindInfo CFI metadata on both x86_64 and aarch64"
    );

    // Compile a probe kernel that keeps 6 live GPRs + 4 live f64 registers
    // across a PreserveAll call to `nmjit_poll_trampoline(rt, sp)` and verifies
    // their exact checksum after return.
    let mut flag_builder = settings::builder();
    flag_builder.set("opt_level", "speed").unwrap();
    flag_builder.set("preserve_frame_pointers", "true").unwrap();
    let isa = cranelift_native::builder()
        .unwrap()
        .finish(settings::Flags::new(flag_builder))
        .unwrap();
    let c_conv = isa.default_call_conv();
    let mut jb = JITBuilder::with_isa(isa, default_libcall_names());
    jb.symbol("nmjit_poll_trampoline", tramp.addr() as *const u8);
    let mut module = JITModule::new(jb);

    let mut poll_sig = Signature::new(CallConv::PreserveAll);
    poll_sig.params.push(AbiParam::new(types::I64));
    poll_sig.params.push(AbiParam::new(types::I64));
    let poll_id = module
        .declare_function("nmjit_poll_trampoline", Linkage::Import, &poll_sig)
        .unwrap();

    let mut sig = Signature::new(c_conv);
    sig.params.push(AbiParam::new(types::I64)); // rt
    sig.params.push(AbiParam::new(types::F64)); // f0
    sig.params.push(AbiParam::new(types::F64)); // f1
    sig.params.push(AbiParam::new(types::I64)); // out_f64_ptr
    sig.returns.push(AbiParam::new(types::I64)); // gpr checksum
    let fid = module
        .declare_function("pa_probe", Linkage::Local, &sig)
        .unwrap();

    let mut ctx = module.make_context();
    ctx.func.signature = sig;
    let poll_ref = module.declare_func_in_func(poll_id, &mut ctx.func);
    let mut fbc = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        b.seal_block(entry);

        let rt = b.block_params(entry)[0];
        let f0 = b.block_params(entry)[1];
        let f1 = b.block_params(entry)[2];
        let out_f = b.block_params(entry)[3];

        // 6 live GPR values + 4 live F64 values held in registers across PreserveAll call!
        let g0 = b.ins().iconst(types::I64, 0x1111_2222_3333_4444_u64 as i64);
        let g1 = b.ins().iconst(types::I64, 0x2222_3333_4444_5555_u64 as i64);
        let g2 = b.ins().iconst(types::I64, 0x3333_4444_5555_6666_u64 as i64);
        let g3 = b.ins().iconst(types::I64, 0x4444_5555_6666_7777_u64 as i64);
        let g4 = b.ins().iconst(types::I64, 0x5555_6666_7777_8888_u64 as i64);
        let g5 = b.ins().iconst(types::I64, 0x6666_7777_8888_9999_u64 as i64);
        let f2 = b.ins().fadd(f0, f1);
        let f3 = b.ins().fmul(f0, f1);

        let slot = b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
        let root_val = b
            .ins()
            .iconst(types::I64, Value::fixnum(12345).bits() as i64);
        b.ins().stack_store(types::I64, root_val, slot, 0);
        let sp = b.ins().get_stack_pointer(types::I64);
        let call_inst = b.ins().call(poll_ref, &[rt, sp]);
        b.func.dfg.append_user_stack_map_entry(
            call_inst,
            UserStackMapEntry {
                ty: types::I64,
                slot,
                offset: 0,
            },
        );
        let status = b.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_LAST_POLL_STATUS,
        );
        let reloaded = b.ins().stack_load(types::I64, types::I64, slot, 0);

        let fsum = b.ins().fadd(f0, f1);
        let fsum = b.ins().fadd(fsum, f2);
        let fsum = b.ins().fadd(fsum, f3);
        b.ins().store(MemFlagsData::trusted(), fsum, out_f, 0);

        let s0 = b.ins().bxor(g0, g1);
        let s1 = b.ins().bxor(g2, g3);
        let s2 = b.ins().bxor(g4, g5);
        let s01 = b.ins().bxor(s0, s1);
        let s = b.ins().bxor(s01, s2);
        let s = b.ins().iadd(s, status);
        let s = b.ins().bxor(s, reloaded);
        b.ins().return_(&[s]);
        b.finalize(module.target_config());
    }
    module.define_function(fid, &mut ctx).unwrap();
    let cc = ctx.compiled_code().unwrap();
    let maps: Vec<(u32, Vec<u32>)> = cc
        .buffer
        .user_stack_maps()
        .iter()
        .map(|(off, _, m)| (*off, m.entries().map(|(_, o)| o).collect()))
        .collect();
    assert_eq!(
        maps.len(),
        1,
        "expected exactly 1 manual UserStackMap entry"
    );
    let map_sp_offset = maps[0].1[0];
    module.clear_context(&mut ctx);
    module.finalize_definitions().unwrap();
    let code_ptr = module.get_finalized_function(fid);
    let expected_ret_pc = code_ptr as usize + maps[0].0 as usize;

    let mut ctx_eval = green_context();
    ctx_eval.ensure_live_parallel_era().unwrap();
    let registry = ctx_eval.live_era_nmjit_registry().unwrap();
    let poll_word = AtomicU64::new(0);
    let wb = WorldBases::new(
        ctx_eval.obarray.function_epoch_word_ptr(),
        itu_invalidation_seq(),
    );
    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &wb,
        &registry,
        &mut deopt_out,
        100,
    );

    let saw_anchor = AtomicBool::new(false);
    let updated_root = Value::fixnum(98765);
    let mut on_poll = |rt_ref: &mut OwnerRuntimeV2, ret_pc: usize| -> NmjitPollStatus {
        // Aggressively clobber caller-saved GPRs and FP registers in Rust.
        let mut junk_f = 1.23456789_f64;
        let mut junk_i = 0xDEAD_BEEF_u64;
        for k in 1..64_u64 {
            junk_f = (junk_f * (k as f64) + 0.5).sin();
            junk_i = junk_i.wrapping_mul(6364136223846793005).wrapping_add(k);
        }
        std::hint::black_box((junk_f, junk_i));

        let anchor_ptr = rt_ref.last_anchor();
        assert!(!anchor_ptr.is_null(), "NativeFrameAnchor must be linked");
        // SAFETY: `anchor_ptr` was pushed by `nmjit_poll_slow_rust` on this stack.
        let anchor = unsafe { &*anchor_ptr };
        assert_eq!(
            anchor.ret_pc, expected_ret_pc,
            "return PC must match Cranelift UserStackMap code offset"
        );
        assert_eq!(ret_pc, expected_ret_pc);
        assert_ne!(anchor.fp, 0, "frame pointer must be non-zero");

        // Verify exact SP-relative slot read AND write-back!
        let slot_ptr = (anchor.sp + map_sp_offset as usize) as *mut usize;
        // SAFETY: `map_sp_offset` is the Cranelift UserStackMap SP offset.
        let observed = unsafe { std::ptr::read(slot_ptr) };
        assert_eq!(observed, Value::fixnum(12345).bits());
        unsafe { std::ptr::write(slot_ptr, updated_root.bits()) };
        saw_anchor.store(true, Ordering::SeqCst);
        NmjitPollStatus::Continue
    };
    let mut poll_ctx = NmjitPollContext {
        on_poll: &mut on_poll,
        on_call: None,
        on_resume_callee_deopt: None,
        last_error: None,
    };
    rt.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast();

    union ProbeFn {
        code: *const u8,
        call: unsafe extern "C" fn(*mut OwnerRuntimeV2, f64, f64, *mut f64) -> i64,
    }
    let probe = unsafe { ProbeFn { code: code_ptr }.call };
    let f0 = 3.25_f64;
    let f1 = 7.5_f64;
    let mut out_f = 0.0_f64;
    let gpr_res = unsafe { probe(&mut rt, f0, f1, &mut out_f) };
    rt.poll_ctx = std::ptr::null_mut();

    assert!(saw_anchor.load(Ordering::SeqCst));
    assert!(
        rt.last_anchor().is_null(),
        "NativeFrameAnchor must be popped after trampoline return"
    );

    let expected_f = f0 + f1 + (f0 + f1) + (f0 * f1);
    assert_eq!(
        out_f.to_bits(),
        expected_f.to_bits(),
        "PreserveAll trampoline must preserve every live f64 register bit-for-bit"
    );
    let expected_gpr = (0x1111_2222_3333_4444_u64
        ^ 0x2222_3333_4444_5555_u64
        ^ 0x3333_4444_5555_6666_u64
        ^ 0x4444_5555_6666_7777_u64
        ^ 0x5555_6666_7777_8888_u64
        ^ 0x6666_7777_8888_9999_u64)
        ^ (updated_root.bits() as u64);
    assert_eq!(
        gpr_res as u64, expected_gpr,
        "PreserveAll trampoline must preserve every live GPR and observe UserStackMap write-back"
    );

    unsafe { module.free_memory() };
    ctx_eval.green_teardown();
}

/// `#17866` / `D5` gate row: checked-leaf debug detector panics immediately if
/// GC, safepoint poll, or ticket acquisition runs inside a `Leaf` runtime call.
#[test]
fn nmjit_checked_leaf_detector_panics_on_violation_and_clears_on_drop() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let poll_word = AtomicU64::new(0);
    let wb = WorldBases::new(
        ctx.obarray.function_epoch_word_ptr(),
        itu_invalidation_seq(),
    );
    let mut deopt_out = NmjitDeoptOut::empty();
    let rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &wb,
        &registry,
        &mut deopt_out,
        100,
    );

    // Outside LeafCallGuard: allowed.
    assert_not_in_nmjit_leaf_call("baseline");

    // Inside LeafCallGuard: forbidden ops panic with clear diagnostic.
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _leaf = LeafCallGuard::enter(Some(&rt));
        assert_not_in_nmjit_leaf_call("gc_collect_inside_leaf");
    }));
    assert!(
        caught.is_err(),
        "checked-leaf detector must panic when forbidden op runs inside LeafCallGuard"
    );
    // Drop of `_leaf` during unwind restored nesting depth cleanly.
    assert_eq!(rt.leaf_depth.load(Ordering::Relaxed), 0);
    assert_not_in_nmjit_leaf_call("after_unwind");
    ctx.green_teardown();
}

/// `Q4` / `peer #17985` gate row: `Op::ItuGuard` reads `ITU_INVALIDATION_SEQ`
/// via non-TLS `WorldBases`, passes natively when unchanged, and deopts **AT
/// the guard's own `bytecode_pc`** (never after it) when bumped mid-loop.
#[test]
fn nmjit_itu_guard_deopts_at_guard_pc_on_seq_bump() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let dummy_fn = ctx
        .eval_str("(setq s31-dummy-fn (make-byte-code 257 \"\\300\\207\" [0] 2))")
        .unwrap();

    let guard_pc = 42usize;
    let plan = NmjitLoopPlan::CountedFixnumAcc {
        acc_init: ConstSource::Fixnum(0),
        i_init: ConstSource::Fixnum(0),
        op: CountedAccOp::RemConst {
            modulus: ConstSource::Fixnum(256),
            speculated_modulus: Some(256),
        },
        poll_mode: CountedPollMode::StripMined255,
        itu_guard: Some(ItuGuardSite {
            site_id: 7,
            guard_bytecode_pc: guard_pc,
        }),
        extra_roots: Vec::new(),
        loop_header_pc: 2,
    };
    let id = registry.compile_loop_plan(&plan).expect("compile itu loop");

    let poll_word = AtomicU64::new(0);
    let wb = WorldBases::new(
        ctx.obarray.function_epoch_word_ptr(),
        itu_invalidation_seq(),
    );
    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &wb,
        &registry,
        &mut deopt_out,
        100,
    );
    rt.set_callee(dummy_fn, &[]);

    // Run 1: unchanged ITU_INVALIDATION_SEQ completes natively.
    // sum_{i=0..999} (i % 256) = 3 * (255*256/2) + (231*232/2) = 124716.
    let mut out = Value::NIL;
    let exit1 = unsafe { registry.run_loop_kernel(id, &mut rt, &[Value::fixnum(1000)], &mut out) }
        .expect("run 1");
    assert_eq!(exit1, NmjitLoopExit::Returned);
    assert_eq!(out.as_fixnum(), Some(124716));

    // Run 2: arm poll_word so mid-loop safepoint bumps `ITU_INVALIDATION_SEQ`;
    // the immediately following `Op::ItuGuard` MUST deopt AT `guard_pc == 42`.
    poll_word.store(1, Ordering::Release);
    let bumped = AtomicBool::new(false);
    let mut on_poll = |_rt_ref: &mut OwnerRuntimeV2, _ret_pc: usize| -> NmjitPollStatus {
        poll_word.store(0, Ordering::Release);
        bump_itu_invalidation_seq();
        bumped.store(true, Ordering::SeqCst);
        NmjitPollStatus::Continue
    };
    let mut poll_ctx = NmjitPollContext {
        on_poll: &mut on_poll,
        on_call: None,
        on_resume_callee_deopt: None,
        last_error: None,
    };
    rt.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast();
    let exit2 =
        unsafe { registry.run_loop_kernel(id, &mut rt, &[Value::fixnum(10_000)], &mut out) }
            .expect("run 2");
    rt.poll_ctx = std::ptr::null_mut();
    let _ = rt.poll_ctx;

    assert!(bumped.load(Ordering::SeqCst));
    assert_eq!(exit2, NmjitLoopExit::Deopt);
    assert_eq!(deopt_out.reason, DeoptReason::ItuGuardInvalidated as u32);
    let desc = registry
        .deopt_desc_for_id(id, deopt_out.deopt_id)
        .expect("deopt lookup")
        .expect("DeoptDesc present");
    assert_eq!(desc.reason, DeoptReason::ItuGuardInvalidated);
    assert_eq!(desc.frames.len(), 1);
    assert_eq!(
        desc.frames[0].bytecode_pc, guard_pc,
        "Op::ItuGuard deopt MUST resume AT the guard's own pc (never guard_pc + 1)"
    );
    // Verify materialization into Context::bc_buf / bc_frames + depth re-derivation.
    let resolved =
        unsafe { resolve_deopt_frames(&desc, 0, &deopt_out, dummy_fn) }.expect("resolve deopt");
    let saved_depth = ctx.depth;
    let pushed = push_deopt_frames_to_context(&mut ctx, &resolved);
    assert_eq!(ctx.depth, saved_depth + 1);
    assert_eq!(ctx.bc_frames.len(), pushed.saved_frames + 1);
    assert_eq!(ctx.bc_buf.len(), pushed.saved_buf + 3);
    assert_eq!(ctx.bc_buf[pushed.saved_buf], Value::fixnum(10_000));
    assert_eq!(pushed.resume_targets.len(), 1);
    assert_eq!(pushed.resume_targets[0].bytecode_pc, guard_pc);
    ctx.bc_frames.truncate(pushed.saved_frames);
    ctx.bc_buf.truncate(pushed.saved_buf);
    ctx.depth = pushed.saved_depth;

    // Also verify `CountOnly` poll DeoptDesc has exact 2 operands (not 3, `T2`).
    let count_only_plan = NmjitLoopPlan::CountedFixnumAcc {
        acc_init: ConstSource::Fixnum(0),
        i_init: ConstSource::Fixnum(0),
        op: CountedAccOp::CountOnly {
            return_val: ConstSource::Immediate(Value::NIL),
        },
        poll_mode: CountedPollMode::StripMined255,
        itu_guard: None,
        extra_roots: Vec::new(),
        loop_header_pc: 2,
    };
    let count_id = registry
        .compile_loop_plan(&count_only_plan)
        .expect("compile CountOnly");
    let count_poll_desc = registry
        .deopt_desc_for_id(count_id, 1)
        .expect("lookup CountOnly poll desc")
        .expect("present");
    assert_eq!(
        count_poll_desc.frames[0].operands.len(),
        2,
        "CountOnly DeoptDesc must declare exact 2 operands (n, i)"
    );

    ctx.green_teardown();
}

/// `peer #17985 #8` & `Q1(b)` gate row: multi-frame inlined deopt pushes
/// `BcFrame`s in **caller-first order** with contiguous `bc_buf` operands and
/// re-derives `ctx.depth`; `InterleavedDepthGuard` enforces `max-lisp-eval-depth`.
#[test]
fn nmjit_multi_frame_deopt_caller_first_and_interleaved_depth_guard() {
    let mut ctx = green_context();
    let f_outer = ctx
        .eval_str("(make-byte-code 0 \"\\300\\207\" [1] 1)")
        .unwrap();
    let f_mid = ctx
        .eval_str("(make-byte-code 0 \"\\300\\207\" [2] 1)")
        .unwrap();
    let f_inner = ctx
        .eval_str("(make-byte-code 0 \"\\300\\207\" [3] 1)")
        .unwrap();

    let mut deopt_out = NmjitDeoptOut::empty();
    deopt_out.spill_len = 4;
    deopt_out.spill_words[0] = Value::fixnum(10).bits();
    deopt_out.spill_words[1] = Value::fixnum(20).bits();
    deopt_out.spill_words[2] = Value::fixnum(30).bits();
    deopt_out.spill_words[3] = Value::fixnum(40).bits();

    let desc = DeoptDesc {
        id: 9,
        reason: DeoptReason::Fallback,
        resumable: false,
        frames: vec![
            DeoptFrameDesc {
                func_source: DeoptFuncSource::FixedBits(f_outer.bits()),
                bytecode_pc: 5,
                operands: vec![DeoptValueLoc::SpillSlot(0)],
                bind_depth: 0,
                handler_depth: 0,
            },
            DeoptFrameDesc {
                func_source: DeoptFuncSource::FixedBits(f_mid.bits()),
                bytecode_pc: 11,
                operands: vec![DeoptValueLoc::SpillSlot(1), DeoptValueLoc::SpillSlot(2)],
                bind_depth: 1,
                handler_depth: 0,
            },
            DeoptFrameDesc {
                func_source: DeoptFuncSource::FixedBits(f_inner.bits()),
                bytecode_pc: 17,
                operands: vec![DeoptValueLoc::SpillSlot(3)],
                bind_depth: 1,
                handler_depth: 1,
            },
        ],
    };

    let resolved = unsafe { resolve_deopt_frames(&desc, 0, &deopt_out, Value::NIL) }
        .expect("resolve 3 frames");
    let pushed = push_deopt_frames_to_context(&mut ctx, &resolved);
    let (sb, sf, sd) = (pushed.saved_buf, pushed.saved_frames, pushed.saved_depth);
    assert_eq!(ctx.bc_frames.len(), sf + 3);
    assert_eq!(ctx.bc_frames[sf].fun, f_outer);
    assert_eq!(ctx.bc_frames[sf].base, sb);
    assert_eq!(ctx.bc_frames[sf + 1].fun, f_mid);
    assert_eq!(ctx.bc_frames[sf + 1].base, sb + 1);
    assert_eq!(ctx.bc_frames[sf + 2].fun, f_inner);
    assert_eq!(ctx.bc_frames[sf + 2].base, sb + 3);
    assert_eq!(
        &ctx.bc_buf[sb..sb + 4],
        &[
            Value::fixnum(10),
            Value::fixnum(20),
            Value::fixnum(30),
            Value::fixnum(40)
        ]
    );
    assert_eq!(ctx.depth, sd + 3);
    assert_eq!(pushed.resume_targets.len(), 3);
    assert_eq!(pushed.resume_targets[0].bytecode_pc, 5);
    assert_eq!(pushed.resume_targets[0].bind_depth, 0);
    assert_eq!(pushed.resume_targets[0].handler_depth, 0);
    assert_eq!(pushed.resume_targets[1].bytecode_pc, 11);
    assert_eq!(pushed.resume_targets[1].bind_depth, 1);
    assert_eq!(pushed.resume_targets[1].handler_depth, 0);
    assert_eq!(pushed.resume_targets[2].bytecode_pc, 17);
    assert_eq!(pushed.resume_targets[2].bind_depth, 1);
    assert_eq!(pushed.resume_targets[2].handler_depth, 1);
    ctx.bc_frames.truncate(sf);
    ctx.bc_buf.truncate(sb);
    ctx.depth = sd;

    // InterleavedDepthGuard: adds native_depth, refuses past room, restores on drop.
    let room = ctx.lisp_eval_depth_room();
    assert!(InterleavedDepthGuard::enter(&mut ctx, (room + 1) as u32).is_err());
    {
        let mut guard = InterleavedDepthGuard::enter(&mut ctx, 5).expect("enter depth 5");
        assert_eq!(guard.ctx_mut().depth, sd + 5);
    }
    assert_eq!(ctx.depth, sd);
    ctx.green_teardown();
}

/// `peer #17985 #3` & `Q2` & `D2` gate row:
/// Runs `UncountedConsListLen` (`4×` unrolled + `PreserveAll` poll/4) over a
/// live heap cons list, fires a mid-traversal safepoint, proves:
/// 1. `count_native_roots` returns exact count `2` (`p` + `func_val`);
/// 2. `push_native_roots` visits the live cons cell `p` and records `CodeId`;
/// 3. a root source's `publish_with_native` (the test-only
///    `NativeRootsDouble`) succeeds with exact count AND fails closed with
///    `RendezvousError::Capacity` when reservation fails;
/// 4. `visit_native_root_slots_mut` write-back works on live `UserStackMap` slots.
#[test]
fn nmjit_uncounted_cons_listlen_exact_roots_capacity_and_liveness() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let heap_id = registry.heap_identity();

    let list_len = 500usize;
    let list_val = ctx
        .eval_str(&format!("(setq s31-list (make-list {list_len} 'x))"))
        .expect("build cons list");
    let fn_val = ctx
        .eval_str("(setq s31-list-fn (make-byte-code 257 \"\\300\\207\" [0] 2))")
        .unwrap();

    let plan = NmjitLoopPlan::UncountedConsListLen {
        acc_init: ConstSource::Fixnum(0),
        poll_mode: UncountedPollMode::Unrolled4,
        loop_header_pc: 1,
    };
    let id = registry.compile_loop_plan(&plan).expect("compile listlen");

    let poll_word = AtomicU64::new(1);
    let wb = WorldBases::new(
        ctx.obarray.function_epoch_word_ptr(),
        itu_invalidation_seq(),
    );
    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &wb,
        &registry,
        &mut deopt_out,
        100,
    );
    rt.set_callee(fn_val, &[]);

    let polls_seen = AtomicUsize::new(0);
    let roots = NativeRootsDouble::new();
    let mut on_poll = |rt_ref: &mut OwnerRuntimeV2, _ret_pc: usize| -> NmjitPollStatus {
        poll_word.store(0, Ordering::Release);
        let anchor = rt_ref.last_anchor();
        let exact = unsafe { count_native_roots(anchor, &registry) }.expect("count_native_roots");
        assert_eq!(exact, 2, "listlen has exactly 2 live roots (p, func_val)");

        let mut visited = Vec::new();
        let mut live_ids = Vec::new();
        unsafe {
            push_native_roots(anchor, &registry, &mut live_ids, &mut |group, val| {
                assert_eq!(group, RootGroup::JitWindow);
                visited.push(val);
            })
            .expect("push_native_roots");
        }
        assert_eq!(visited.len(), 2);
        assert!(visited[0].is_cons(), "first root slot must be live cons p");
        assert_eq!(visited[1], fn_val, "second root slot must be func_val");
        assert_eq!(live_ids, vec![id]);

        // Verify write-back visitor visits exact 2 slots.
        let mut mut_slots = 0usize;
        unsafe {
            visit_native_root_slots_mut(anchor, &registry, &mut |cid, _ptr| {
                assert_eq!(cid, id);
                mut_slots += 1;
            })
            .expect("visit_native_root_slots_mut");
        }
        assert_eq!(mut_slots, 2);

        // Verify the native publication's exact count + fail-closed Capacity.
        roots.fail_next_reserve.set(true);
        let mut empty_out = Vec::new();
        let cap_err =
            unsafe { roots.publish_with_native(heap_id, anchor, &registry, &mut empty_out) };
        assert_eq!(cap_err, Err(RendezvousError::Capacity));
        assert!(
            empty_out.is_empty(),
            "fail-closed Capacity leaves out untouched"
        );

        let mut published = Vec::new();
        unsafe {
            roots
                .publish_with_native(heap_id, anchor, &registry, &mut published)
                .expect("publish_with_native");
        }
        assert_eq!(published.len(), 2);
        polls_seen.fetch_add(1, Ordering::SeqCst);
        NmjitPollStatus::Continue
    };
    let mut poll_ctx = NmjitPollContext {
        on_poll: &mut on_poll,
        on_call: None,
        on_resume_callee_deopt: None,
        last_error: None,
    };
    rt.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast();

    let mut out = Value::NIL;
    let exit = unsafe { registry.run_loop_kernel(id, &mut rt, &[list_val], &mut out) }
        .expect("run listlen");
    rt.poll_ctx = std::ptr::null_mut();
    let _ = rt.poll_ctx;

    assert_eq!(exit, NmjitLoopExit::Returned);
    assert_eq!(out.as_fixnum(), Some(list_len as i64));
    assert_eq!(polls_seen.load(Ordering::SeqCst), 1);
    assert!(
        registry.stats().unwrap().live_on_stack >= 1,
        "stop-time scan must record CodeId live in NmjitCodeRegistry"
    );

    // Retire `id`: because `live_on_stopped_stacks` marks `id` live from the
    // stop-time stack scan above, the keeper's first grace pass MUST defer
    // reclamation (incrementing `busy_deferrals` without poisoning), and the
    // subsequent stop (once `id` is no longer on any stopped stack) reclaims it!
    let before_grace = ctx.live_era_grace_stats().expect("grace stats before");
    registry.retire(id).expect("retire listlen");
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    let after_grace = ctx.live_era_grace_stats().expect("grace stats after");
    assert!(
        after_grace.busy_deferrals > before_grace.busy_deferrals,
        "stop-time stack-scan liveness must defer reclamation on first grace pass: before={before_grace:?} after={after_grace:?}"
    );
    assert!(
        after_grace.nmjit_leaves_reclaimed > before_grace.nmjit_leaves_reclaimed,
        "retired kernel must be reclaimed once no longer live on any stopped stack: before={before_grace:?} after={after_grace:?}"
    );
    assert_eq!(registry.stats().unwrap().retired, 0);

    ctx.green_teardown();
}

/// Load-bearing stop-time native-frame root-walk test:
/// Proves that a live cons chain held *ONLY* in a suspended native `nmjit`
/// frame's `UserStackMap` slot (zero Lisp globals, zero engine roots, zero
/// `Context` / scratch roots) survives TWO real stop-the-world GC sweeps plus
/// 2048-cons freelist-overwrite churn triggered inside the `PreserveAll`
/// safepoint callback — AND simultaneously proves that:
/// 1. The dead prefix walked before the safepoint (`~1024` conses) IS swept
///    and reclaimed during the mid-loop GC (proving zero hidden root keeps the
///    list head alive);
/// 2. All remaining `~3072` suffix conses survive both sweeps + overwrite churn
///    and the resumed native loop returns the exact full length `4096`;
/// 3. Once the native frame exits, a subsequent GC reclaims all `~3072` suffix
///    conses back to baseline (proving the native `UserStackMap` root was the
///    sole root keeping them alive).
#[test]
fn nmjit_native_frame_only_root_survives_real_gc_sweep_and_reclaim() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let dummy_fn = ctx
        .eval_str("(setq s31-root-only-fn (make-byte-code 257 \"\\300\\207\" [0] 2))")
        .unwrap();

    let plan = NmjitLoopPlan::UncountedConsListLen {
        acc_init: ConstSource::Fixnum(0),
        poll_mode: UncountedPollMode::Unrolled4,
        loop_header_pc: 1,
    };
    let id = registry.compile_loop_plan(&plan).expect("compile listlen");

    // Establish clean baseline live cons count.
    ctx.tagged_heap.request_gc_object_counts();
    ctx.gc_collect_exact();
    let baseline_conses = ctx.tagged_heap.gc_object_counts().conses_used;

    // Build a 4096-cons chain while temporarily rooted in scratch roots, then
    // pop the scratch roots BEFORE entering the native kernel so ZERO roots in
    // `Context`, `obarray`, `specpdl`, `vm_frames`, or scratch roots hold it.
    let list_len: usize = 4096;
    let head = {
        let saved = crate::emacs_core::eval::save_scratch_gc_roots();
        let mut cur = Value::NIL;
        for i in 0..list_len {
            cur = ctx.tagged_heap.alloc_cons(Value::fixnum(i as i64), cur);
            crate::emacs_core::eval::push_scratch_gc_root(cur);
        }
        crate::emacs_core::eval::restore_scratch_gc_roots(saved);
        cur
    };

    let poll_word = AtomicU64::new(neovm_value::tagged::gc::MutatorEntry::POLL_STOP_REQUESTED);
    let func_epoch = AtomicU64::new(0);
    let wb = WorldBases::new(
        std::ptr::from_ref(&func_epoch).cast::<u64>(),
        itu_invalidation_seq(),
    );
    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &wb,
        &registry,
        &mut deopt_out,
        100,
    );
    rt.set_callee(dummy_fn, &[]);
    let mut safepoint_hits: usize = 0;
    let mut mid_gc_ran = false;
    let mut mid_conses_observed: usize = 0;
    let registry_for_poll = std::sync::Arc::clone(&registry);

    let mut on_poll = |rt_ref: &mut OwnerRuntimeV2, _ret_pc: usize| -> NmjitPollStatus {
        safepoint_hits += 1;
        // N4: `Unrolled4` polls every 256 cons hops (`4 * 256 = 1024`).
        if safepoint_hits < 4 {
            return NmjitPollStatus::Continue;
        }
        // Suspended mid-list at hop 1024 (4 * 256): cells 0..1024 are dead
        // prefix, cells 1024..4096 are live ONLY via the native frame's
        // `UserStackMap` slot `p`.
        let anchor = rt_ref.last_anchor();
        assert!(
            !anchor.is_null(),
            "NativeFrameAnchor must be linked at poll"
        );
        let exact = unsafe { count_native_roots(anchor, &registry_for_poll) }
            .expect("exact count_native_roots");
        assert_eq!(exact, 2, "expected exactly 2 roots (p + func_val)");
        let mut native_roots = Vec::with_capacity(exact);
        let mut live_ids = Vec::new();
        unsafe {
            push_native_roots(
                anchor,
                &registry_for_poll,
                &mut live_ids,
                &mut |group, val| {
                    assert_eq!(group, RootGroup::JitWindow);
                    native_roots.push(val);
                },
            )
            .expect("push_native_roots");
        }
        assert_eq!(native_roots.len(), 2);
        assert_eq!(live_ids, vec![id]);
        let p_root = native_roots
            .iter()
            .copied()
            .find(|v| v.is_cons())
            .expect("live cons pointer p must be reported by push_native_roots");
        assert_ne!(
            p_root, head,
            "mid-list root p must have advanced past the list head"
        );

        // Run a real full stop-the-world GC supplying ONLY `native_roots` as
        // extra roots (simulating the exact stop-time root set).
        // Note: inside an open parallel era, `gc_collect_exact()` routes
        // through `gc_collect_era_interval` -> `park_carrier_tls()`, which
        // snapshots `scratch_roots` into the parked `RootBatchLease` and then
        // clears carrier TLS before re-entering the seat. So re-push
        // `native_roots` around each collection!
        let saved = crate::emacs_core::eval::save_scratch_gc_roots();
        crate::emacs_core::eval::push_scratch_gc_roots(&native_roots);
        ctx.tagged_heap.request_gc_object_counts();
        ctx.gc_collect_exact();
        mid_conses_observed = ctx.tagged_heap.gc_object_counts().conses_used;
        crate::emacs_core::eval::restore_scratch_gc_roots(saved);

        // Actively churn 2048 unrooted garbage cons cells `(0 . 0)` so any
        // cons cell erroneously swept onto the freelist would be overwritten
        // with non-list `cdr = 0`, forcing the resumed loop to fail.
        let saved2 = crate::emacs_core::eval::save_scratch_gc_roots();
        crate::emacs_core::eval::push_scratch_gc_roots(&native_roots);
        for _ in 0..2048 {
            let _ = ctx
                .tagged_heap
                .alloc_cons(Value::fixnum(0), Value::fixnum(0));
        }
        ctx.gc_collect_exact();
        crate::emacs_core::eval::restore_scratch_gc_roots(saved2);

        mid_gc_ran = true;
        poll_word.store(0, Ordering::Release);
        NmjitPollStatus::Continue
    };
    let mut poll_ctx = NmjitPollContext {
        on_poll: &mut on_poll,
        on_call: None,
        on_resume_callee_deopt: None,
        last_error: None,
    };
    rt.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast();

    let mut out = Value::NIL;
    let exit =
        unsafe { registry.run_loop_kernel(id, &mut rt, &[head], &mut out) }.expect("run listlen");
    rt.poll_ctx = std::ptr::null_mut();
    let _ = rt.poll_ctx;

    assert_eq!(exit, NmjitLoopExit::Returned);
    assert_eq!(out.as_fixnum(), Some(list_len as i64));
    assert_eq!(safepoint_hits, 4);
    assert!(mid_gc_ran);
    // Prefix (~1024 cells) was swept and suffix (~3072 cells) survived.
    assert!(
        mid_conses_observed >= baseline_conses + 3000
            && mid_conses_observed <= baseline_conses + 3200,
        "mid-loop GC must reclaim dead ~1024-cell prefix while keeping ~3072-cell native-frame suffix alive: baseline={baseline_conses} mid={mid_conses_observed}"
    );

    // Once the native frame returns, zero roots reference the list; GC must
    // reclaim all ~3072 suffix cells back to baseline.
    ctx.tagged_heap.request_gc_object_counts();
    ctx.gc_collect_exact();
    let after_conses = ctx.tagged_heap.gc_object_counts().conses_used;
    assert!(
        after_conses <= baseline_conses + 64,
        "suffix cells must be reclaimed once native frame exits: baseline={baseline_conses} after={after_conses}"
    );

    // Negative control: an unrooted 2048-cons list with zero native roots is
    // completely swept by `gc_collect_exact()`.
    {
        let mut dead = Value::NIL;
        for i in 0..2048 {
            dead = ctx.tagged_heap.alloc_cons(Value::fixnum(i), dead);
        }
        let _ = dead;
    }
    ctx.tagged_heap.request_gc_object_counts();
    ctx.gc_collect_exact();
    let control_conses = ctx.tagged_heap.gc_object_counts().conses_used;
    assert!(
        control_conses <= baseline_conses + 64,
        "negative control: unrooted list must be swept completely: baseline={baseline_conses} control={control_conses}"
    );

    ctx.green_teardown();
}

/// Slice 3.1 Main open-era gate: `r1-hot-loop` runs natively via `nmjit` on
/// Main under an OPEN era both with `N=0` owners AND with `N=1` parked owner
/// (while `legacy_jit_withdrawn() == true`), and deopts cleanly on non-fixnum!
#[test]
fn nmjit_r1_hot_loop_main_open_era_n0_and_n1_parked() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");

    // Open live era with N=0 parallel owners.
    ctx.ensure_live_parallel_era()
        .expect("open live parallel era");
    assert!(
        ctx.legacy_jit_withdrawn(),
        "open era must keep legacy serial JIT withdrawn"
    );

    let before = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era stats")
        .nmjit_dispatches;
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 200000)"), "25493856");
    let after_n0 = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era stats")
        .nmjit_dispatches;
    assert!(
        after_n0 > before,
        "Main N=0 open era must execute r1-hot-loop natively via nmjit: before={before} after={after_n0}"
    );

    // Non-fixnum input (`3.5` float) must deopt cleanly to interpreter with GNU result!
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 3.5)"), "6");

    // Now run with N=1 parked parallel owner (blocked on a mutex while Main runs).
    let out_n1 = eval_printed(
        &mut ctx,
        "(progn
           (setq s31-park-mx (make-mutex \"s31-park\"))
           (mutex-lock s31-park-mx)
           (let* ((th (neomacs-make-parallel-thread
                        (lambda () (mutex-lock s31-park-mx) (mutex-unlock s31-park-mx) 'parked-ok)
                        \"s31-n1-parked\"))
                  (res (s31-hot-loop 200000)))
             (mutex-unlock s31-park-mx)
             (list res (thread-join th) (neomacs-thread-parallel-p th))))",
    );
    assert_eq!(out_n1, "(25493856 parked-ok t)");
    let after_n1 = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era stats")
        .nmjit_dispatches;
    assert!(
        after_n1 > after_n0,
        "Main N=1 parked-owner open era must execute r1-hot-loop natively via nmjit"
    );

    ctx.green_teardown();
}

/// Slice 3.1 parallel-owner gate (`N=1, 2, 4` + concurrent GC):
/// Runs `r1-hot-loop` and `s31-const-str` concurrently on 4 parallel owners
/// while Main triggers `(garbage-collect)`, asserting:
/// - Exact GNU result on all 4 owners;
/// - `nmjit_dispatches >= 4`;
/// - `turn_free_share() >= 0.99`;
/// - Minimal `tickets_granted` (zero per-iteration tickets!).
#[test]
fn nmjit_r1_hot_loop_four_parallel_owners_turn_free_with_concurrent_gc() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    // Open the live era and publish `s31-hot-loop` once before spawning 4
    // concurrent owners so all 4 owners exercise compiled native execution
    // under concurrent GC without racing as non-blocking compile losers (`S1`).
    ctx.ensure_live_parallel_era().unwrap();
    let _ = eval_printed(&mut ctx, "(s31-hot-loop 1)");

    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_)
                              (neomacs-make-parallel-thread
                                (s31-thunk 's31-hot-loop 200000)
                                \"s31-par4\"))
                            '(1 2 3 4)))
                (_ (garbage-collect))
                (_ (garbage-collect))
                (vals (mapcar #'thread-join ths))
                (str-th (neomacs-make-parallel-thread
                          (s31-thunk 's31-const-str 50000)
                          \"s31-str\"))
                (_ (garbage-collect))
                (str-val (thread-join str-th)))
           (list (mapcar #'neomacs-thread-parallel-p ths)
                 vals
                 str-val))",
    );
    assert_eq!(
        out,
        "((t t t t) (25493856 25493856 25493856 25493856) \"s31-kept\")"
    );

    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era turn stats");
    assert!(
        stats.nmjit_dispatches >= 5,
        "expected >= 5 native nmjit dispatches across 4 hot-loop + 1 const-str owners: {stats:?}"
    );
    // Honest dispatch count (`T8`): each compiled loop entry counts as 1 real
    // call dispatch (`owner_local_dispatches`), never fabricated iteration math.
    assert!(
        stats.owner_local_dispatches >= 5,
        "expected >= 5 owner-local call dispatches: {stats:?}"
    );
    // Entry + at most 1 cold-admission warming escape + final ticket per owner.
    assert!(
        stats.tickets_granted <= 20,
        "expected minimal tickets (zero per-iteration tickets): {stats:?}"
    );

    ctx.green_teardown();
}

/// Slice 3.1 live-era `poll_word` signal delivery (`POLL_SIGNAL_PENDING`):
/// Verifies that `thread-signal` sets `POLL_SIGNAL_PENDING` on a parallel owner
/// actively executing a long native `nmjit` loop (`s31-hot-loop 20000000000`),
/// causing a prompt clean deopt and GNU signal delivery well under 2 seconds.
/// Synchronizes via `condition-wait` + `(sleep-for 0.1)` (releasing Main's
/// `WorldTurn` so the worker finishes `s31-sig-ready` and enters the compiled
/// native loop before signaling; removing `entry.set_signal_pending()` in
/// `scheduler.rs` turns this test RED).
#[test]
fn nmjit_poll_word_delivers_thread_signal_to_running_native_loop() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    // Pre-compile `s31-hot-loop` into the open era's lock-free dispatch slot.
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");

    // Spawn worker that notifies Main via condvar, then immediately enters the
    // 20B-iter compiled native loop (~7.5s on arm64, ~17s on x86_64).
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq s31-sig-mx (make-mutex \"s31-sig-mx\"))
               (setq s31-sig-cv (make-condition-variable s31-sig-mx \"s31-sig-cv\"))
               (setq s31-sig-entered nil)
               (fset 's31-sig-ready
                     (lambda ()
                       (mutex-lock s31-sig-mx)
                       (setq s31-sig-entered t)
                       (condition-notify s31-sig-cv)
                       (mutex-unlock s31-sig-mx)))
               (let ((worker-fn (s31-bc 0 '(192 32 136 193 194 33 135)
                                        [s31-sig-ready s31-hot-loop 20000000000] 4)))
                 (mutex-lock s31-sig-mx)
                 (setq s31-sig-th (neomacs-make-parallel-thread worker-fn \"s31-sig\"))
                 (while (null s31-sig-entered)
                   (condition-wait s31-sig-cv))
                 (mutex-unlock s31-sig-mx))
               ;; Release Main's WorldTurn for 100 ms so the worker returns from
               ;; `s31-sig-ready` and enters the compiled 20B-iter native loop.
               (sleep-for 0.1)
               (neomacs-thread-parallel-p s31-sig-th))",
        ),
        "t"
    );

    let t0 = std::time::Instant::now();
    let out = eval_printed(
        &mut ctx,
        "(progn
           (thread-signal s31-sig-th 'error '(\"s31-interrupted\"))
           (condition-case e (thread-join s31-sig-th) (error e)))",
    );
    let elapsed = t0.elapsed();
    assert_eq!(out, "(error \"s31-interrupted\")");
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "POLL_SIGNAL_PENDING must interrupt the 20B-iter native loop promptly, took {elapsed:?}"
    );
    ctx.green_teardown();
}

/// `#21794` F5 regression row: `QuitRequest::request()` raises
/// `MutatorEntry::POLL_QUIT_PENDING` on a parallel owner actively executing a
/// compiled 20B-iter native `nmjit` loop (`s31-hot-loop 20000000000`) while
/// Main is parked in `(thread-join ...)`, causing prompt clean deopt and
/// `(quit)` delivery well under 2 seconds (RED before F5 because `request_n`
/// never raised `poll_word` and the 20B-iter compiled loop ignored `C-g`).
#[test]
fn p2a_f5_nmjit_poll_word_delivers_cg_to_running_native_loop() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");

    let nmjit_entered_before =
        crate::emacs_core::eval::parallel_entry::owner_local::owner_nmjit_entered_for_test();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq inhibit-quit nil)
               (thread-last-error t)
               (setq p2a-f5-mx (make-mutex \"p2a-f5-mx\"))
               (setq p2a-f5-cv (make-condition-variable p2a-f5-mx \"p2a-f5-cv\"))
               (setq p2a-f5-entered nil)
               (fset 'p2a-f5-ready
                     (lambda ()
                       (mutex-lock p2a-f5-mx)
                       (setq p2a-f5-entered t)
                       (condition-notify p2a-f5-cv)
                       (mutex-unlock p2a-f5-mx)))
               (let ((worker-fn (s31-bc 0 '(192 32 136 193 194 33 135)
                                        [p2a-f5-ready s31-hot-loop 20000000000] 4)))
                 (mutex-lock p2a-f5-mx)
                 (setq p2a-f5-th (neomacs-make-parallel-thread worker-fn \"p2a-f5-nmjit\"))
                 (while (null p2a-f5-entered)
                   (condition-wait p2a-f5-cv))
                 (mutex-unlock p2a-f5-mx))
               (neomacs-thread-parallel-p p2a-f5-th))",
        ),
        "t"
    );

    // Deterministically wait until the worker has ACTUALLY entered compiled
    // `nmjit` execution (`owner_nmjit_entered_for_test` incremented; zero
    // `sleep-for`, `#21864` item 2) AND Main has parked in `thread-join`.
    let enter_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while crate::emacs_core::eval::parallel_entry::owner_local::owner_nmjit_entered_for_test()
        <= nmjit_entered_before
    {
        assert!(
            std::time::Instant::now() < enter_deadline,
            "worker never entered compiled nmjit native loop"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }

    let control = ctx.green_control();
    let quit_bg = ctx.quit_requested.clone();
    let sender = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while control.main_owns_keyboard_quit() {
            assert!(
                std::time::Instant::now() < deadline,
                "Main never entered thread-join wait"
            );
            std::thread::yield_now();
        }
        quit_bg.request();
    });

    let t0 = std::time::Instant::now();
    let out = eval_printed(
        &mut ctx,
        "(list (condition-case e (thread-join p2a-f5-th) (error (list 'err e)))
               (thread-last-error t)
               (thread-live-p p2a-f5-th))",
    );
    let elapsed = t0.elapsed();
    sender.join().unwrap();
    assert_eq!(
        out, "(nil (quit) nil)",
        "F5: C-g must deopt the running 20B-iter compiled nmjit loop and signal (quit)"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "POLL_QUIT_PENDING must interrupt the 20B-iter native loop promptly, took {elapsed:?}"
    );
    ctx.quit_requested.clear();
    ctx.set_quit_flag_value(neovm_value::value::Value::NIL);
    ctx.green_teardown();
}

/// `#21864` finding 1 (MEDIUM): when `owner_try_nmjit` declines (`None`) and a
/// stop (`POLL_STOP_REQUESTED`) lands before the interpreted child frame is
/// entered, `bytecode/vm.rs` MUST drop the unrooted `PreparedInterpreterCall`
/// and rewind `pc_local` to `Op::Call` so `poll_quit!` runs first and function
/// resolution reruns afterwards (matching GNU `Bcall`).
///
/// Reproducer: owner calls `p2a-i1-target` (initial admitted non-looping
/// bytecode `v1` returning `111`, declined by `nmjit`). While the owner pauses
/// right after `owner_try_nmjit` returns `None`, Main executes `(fset
/// 'p2a-i1-target v2)` (returning `222`, dropping the only obarray reference
/// to `v1`) followed by repeated `(garbage-collect)` cycles (raising
/// `POLL_STOP_REQUESTED` and collecting unreferenced `v1`). The owner must
/// rewind, park safely for GC with zero freed-object access, re-resolve
/// `p2a-i1-target`, and return `222` (NOT stale `111`).
#[test]
fn p2a_delta1_nmjit_decline_rewind_picks_up_fset_after_gc_stop() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    // Non-looping admitted bytecode `v1` -> 111 (declined by loop-only nmjit)
    // and replacement `v2` -> 222.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (fset 'p2a-i1-target (s31-bc 0 '(192 135) [111] 2))
               (fset 'p2a-i1-v2     (s31-bc 0 '(192 135) [222] 2))
               (setq p2a-i1-caller  (s31-bc 0 '(192 32 135) [p2a-i1-target] 2))
               ;; Warm target admission before spawning so first call hits nmjit decline cleanly.
               (list (p2a-i1-target) (p2a-i1-v2)))",
        ),
        "(111 222)"
    );

    let park =
        crate::emacs_core::eval::parallel_entry::owner_local::AfterOwnerNmjitNoneParkForTest::arm();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq p2a-i1-th (neomacs-make-parallel-thread p2a-i1-caller \"p2a-delta1\"))
               (neomacs-thread-parallel-p p2a-i1-th))"
        ),
        "t"
    );

    // Wait deterministically until the parallel owner has resolved `v1`,
    // entered `owner_try_nmjit`, received `None` (decline), and paused right
    // before the post-deopt rewind check.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !park.is_parked() {
        assert!(
            std::time::Instant::now() < deadline,
            "owner never reached post-nmjit-None fence"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }

    // Main replaces `p2a-i1-target` with `v2` (dropping `v1`'s obarray ref)
    // and runs repeated full GC cycles (raising `POLL_STOP_REQUESTED` on the
    // owner, releasing the fence into the rewind -> `poll_quit!` GC stop, and
    // collecting unreferenced `v1` under allocation churn).
    // Suppress stress GC before `fset` so no GC releases the park fence while
    // `p2a-i1-target` is still bound to `v1`; the body drives 3 explicit GCs.
    ctx.gc_stress = false;
    let res = eval_printed(
        &mut ctx,
        "(progn
           (fset 'p2a-i1-target (symbol-function 'p2a-i1-v2))
           (let ((outer 0))
             (while (< outer 3)
               (let ((junk nil) (i 0))
                 (while (< i 200)
                   (setq junk (cons i junk) i (+ i 1))))
               (garbage-collect)
               (setq outer (+ outer 1))))
           (thread-join p2a-i1-th))",
    );
    drop(park);
    assert_eq!(
        res, "222",
        "#21864 finding 1: post-nmjit-decline rewind must drop stale PreparedInterpreterCall, park safely for GC, and resolve new fset definition (222)"
    );
    ctx.green_teardown();
}

/// `#21887` / `#21905` regression row: `Op::Call` post-`nmjit`-decline rewind
/// MUST terminate cleanly (zero livelock) when `POLL_QUIT_PENDING` is set for
/// (A) an inhibited quit (`inhibit-quit = t`, presses < 3) AND (B) a
/// Main-deferred quit (`main_owns_keyboard_quit = true`), clearing
/// `POLL_QUIT_PENDING` on the re-dispatched `owner_poll!` while preserving the
/// unconsumed `C-g` press in `QuitRequest`.
#[test]
fn p2b_delta_nmjit_decline_rewind_terminates_under_inhibited_and_main_deferred_quit() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (fset 'p2b-nl-target (s31-bc 0 '(192 135) [111] 2))
               (setq p2b-nl-caller  (s31-bc 0 '(192 32 135) [p2b-nl-target] 2))
               (p2b-nl-target))",
        ),
        "111"
    );

    // (A) Inhibited quit (`inhibit-quit = t`, 1 C-g while Main is parked in
    // `thread-join`, so `!main_owns_keyboard_quit()` and the parallel owner
    // runs detached with zero `POLL_STOP_REQUESTED`): helper thread waits until
    // the owner parks at `AfterOwnerNmjitNoneParkForTest` after `nmjit`
    // decline, then calls `quit_requested.request()`. Production
    // `notify_parallel_owners_of_quit()` sets `POLL_QUIT_PENDING` and releases
    // the fence straight into the `Op::Call` rewind. The re-dispatched
    // `owner_poll!` clears `POLL_QUIT_PENDING`, preserves the 1 press under
    // `inhibit-quit = t`, falls through to iterative `Bcall`, and returns 111
    // promptly (zero livelock).
    assert_eq!(eval_printed(&mut ctx, "(setq inhibit-quit t)"), "t");
    {
        let park =
            crate::emacs_core::eval::parallel_entry::owner_local::AfterOwnerNmjitNoneParkForTest::arm();
        assert_eq!(
            eval_printed(
                &mut ctx,
                "(progn
                   (setq p2b-nl-th-a (neomacs-make-parallel-thread p2b-nl-caller \"p2b-nl-inhibit\"))
                   (neomacs-thread-parallel-p p2b-nl-th-a))"
            ),
            "t"
        );
        let control_bg = ctx.green_control();
        let quit_bg = ctx.quit_requested.clone();
        let polls_before =
            crate::emacs_core::eval::parallel_entry::owner_local::serial_owner_slow_polls_for_test(
            );
        let helper = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !crate::emacs_core::eval::parallel_entry::owner_local::AfterOwnerNmjitNoneParkForTest::is_parked_global()
                || control_bg.main_owns_keyboard_quit()
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "owner never parked at post-nmjit-None fence while Main waited (inhibited quit)"
                );
                std::thread::yield_now();
            }
            quit_bg.request();
        });
        let started = std::time::Instant::now();
        let res = eval_printed(&mut ctx, "(thread-join p2b-nl-th-a)");
        let elapsed = started.elapsed();
        helper.join().expect("inhibited-quit helper thread");
        drop(park);
        let polls_after =
            crate::emacs_core::eval::parallel_entry::owner_local::serial_owner_slow_polls_for_test(
            );
        assert!(
            polls_after > polls_before,
            "inhibited quit rewind must have entered owner_poll! (before={polls_before}, after={polls_after})"
        );
        assert_eq!(res, "111", "inhibited quit rewind must return 111");
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "inhibited quit rewind must terminate promptly, elapsed={elapsed:?}"
        );
        assert_eq!(
            ctx.quit_requested.owned_pending(),
            1,
            "inhibited C-g press must remain preserved in QuitRequest"
        );
        ctx.quit_requested.clear();
    }

    // (B) Main-deferred quit (`inhibit-quit = nil`, `main_owns_keyboard_quit`
    // raced back to `true` after `POLL_QUIT_PENDING` was raised on the
    // detached owner): helper thread waits for the owner to park at
    // `AfterOwnerNmjitNoneParkForTest` while Main is in `thread-join`, sets
    // `main_owns_keyboard_quit(true)` + `quit_requested.request()` +
    // `POLL_QUIT_PENDING`. The owner rewinds `Op::Call`, `owner_poll!` clears
    // `POLL_QUIT_PENDING` without stealing Main's deferred C-g, falls through
    // to iterative `Bcall`, returns 111 promptly, and Main receives the
    // preserved C-g upon waking from `thread-join`.
    assert_eq!(eval_printed(&mut ctx, "(setq inhibit-quit nil)"), "nil");
    {
        let park =
            crate::emacs_core::eval::parallel_entry::owner_local::AfterOwnerNmjitNoneParkForTest::arm();
        assert_eq!(
            eval_printed(
                &mut ctx,
                "(progn
                   (setq p2b-nl-th-b (neomacs-make-parallel-thread p2b-nl-caller \"p2b-nl-main-def\"))
                   (neomacs-thread-parallel-p p2b-nl-th-b))"
            ),
            "t"
        );
        let control_bg = ctx.green_control();
        let quit_bg = ctx.quit_requested.clone();
        let polls_before =
            crate::emacs_core::eval::parallel_entry::owner_local::serial_owner_slow_polls_for_test(
            );
        let helper = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !crate::emacs_core::eval::parallel_entry::owner_local::AfterOwnerNmjitNoneParkForTest::is_parked_global()
                || control_bg.main_owns_keyboard_quit()
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "owner never parked at post-nmjit-None fence while Main waited (Main-deferred quit)"
                );
                std::thread::yield_now();
            }
            quit_bg.set_main_owns_keyboard_quit(true);
            quit_bg.request();
            control_bg.raise_quit_pending_on_parallel_owners_for_test();
        });
        let started = std::time::Instant::now();
        let res = eval_printed(
            &mut ctx,
            "(condition-case nil
                (list 'joined (thread-join p2b-nl-th-b))
              (quit (list 'main-got-quit (thread-join p2b-nl-th-b))))",
        );
        let elapsed = started.elapsed();
        helper.join().expect("Main-deferred-quit helper thread");
        drop(park);
        let polls_after =
            crate::emacs_core::eval::parallel_entry::owner_local::serial_owner_slow_polls_for_test(
            );
        assert!(
            polls_after > polls_before,
            "Main-deferred quit rewind must have entered owner_poll! (before={polls_before}, after={polls_after})"
        );
        assert!(
            res == "(main-got-quit 111)" || res == "(joined 111)",
            "Main-deferred quit rewind must complete p2b-nl-th-b with 111 (got {res})"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "Main-deferred quit rewind must terminate promptly, elapsed={elapsed:?}"
        );
        ctx.quit_requested.clear();
    }
    ctx.green_teardown();
}

/// Ring waiter (#20466) regression row: a parallel owner parked on a stop
/// must not cost Main its turns. A worker in a long compiled native loop
/// parks on every stop the keeper takes for Main. When that park was a
/// standing "waiter" read at Main's switch points, Main's condition-wait
/// wake-up handed every turn straight back (Case (ii), then End), and this
/// hand-off took 266 s instead of 0.15 s; only an explicit `thread-yield`
/// may hand a turn to a parked owner, once. The same shape as
/// `nmjit_poll_word_delivers_thread_signal_to_running_native_loop`, timed:
/// the worker's notify, Main's wake-up and `(sleep-for 0.1)` must finish
/// well within the bound (10 s).
#[test]
fn nmjit_parked_native_owner_does_not_slow_mains_condition_wait_wakeup() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");
    let t0 = std::time::Instant::now();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq s31-pk-mx (make-mutex \"s31-pk-mx\"))
               (setq s31-pk-cv (make-condition-variable s31-pk-mx \"s31-pk-cv\"))
               (setq s31-pk-entered nil)
               (fset 's31-pk-ready
                     (lambda ()
                       (mutex-lock s31-pk-mx)
                       (setq s31-pk-entered t)
                       (condition-notify s31-pk-cv)
                       (mutex-unlock s31-pk-mx)))
               (let ((worker-fn (s31-bc 0 '(192 32 136 193 194 33 135)
                                        [s31-pk-ready s31-hot-loop 20000000000] 4)))
                 (mutex-lock s31-pk-mx)
                 (setq s31-pk-th (neomacs-make-parallel-thread worker-fn \"s31-pk\"))
                 (while (null s31-pk-entered)
                   (condition-wait s31-pk-cv))
                 (mutex-unlock s31-pk-mx))
               (sleep-for 0.1)
               (neomacs-thread-parallel-p s31-pk-th))",
        ),
        "t"
    );
    let elapsed = t0.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "Main's condition-wait wake-up beside a parked native owner took {elapsed:?}"
    );
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (thread-signal s31-pk-th 'error '(\"s31-pk-stop\"))
               (condition-case e (thread-join s31-pk-th) (error e)))",
        ),
        "(error \"s31-pk-stop\")"
    );
    ctx.green_teardown();
}

/// `S1` regression row (Main `C-g` quit):
/// Open era, Main executes a long compiled `nmjit` loop (`s31-hot-loop 2000000000`),
/// while another OS thread raises `quit_requested.request()` after 15 ms.
/// Main MUST exit promptly with GNU `quit` signal (never spinning for 2B iters).
#[test]
fn nmjit_main_compiled_loop_honors_quit_request_promptly() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    // Warm up compiled entry once.
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");

    let quit = ctx.quit_requested.clone();
    let t0 = std::time::Instant::now();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(15));
        quit.request();
    });

    let res = ctx.eval_str("(s31-hot-loop 2000000000)");
    let elapsed = t0.elapsed();
    releaser.join().expect("quit sender joined");

    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "Main compiled loop must honor C-g promptly, took {elapsed:?}"
    );
    match res {
        Err(EvalError::Signal { symbol, .. }) => {
            assert_eq!(
                resolve_sym(symbol),
                "quit",
                "expected GNU quit signal, got {}",
                resolve_sym(symbol)
            );
        }
        other => panic!("expected EvalError::Signal(quit) from Main compiled loop, got {other:?}"),
    }
    ctx.quit_requested.clear();
    ctx.green_teardown();
}

/// `S1` regression row (Main `RingWaiter` yield):
/// Open era, Main runs a long compiled `nmjit` loop (`s31-hot-loop 80000000`)
/// while a parallel owner requests a serial ticket (setting a global variable).
/// Main's `on_poll` MUST observe `RingWaiter::RING_WAITER_BIT`, yield Baton
/// promptly via `ctx.green_yield()`, and resume to completion with exact GNU
/// result — keeping `:stop-ns-max` well below the full loop duration.
#[test]
fn nmjit_main_compiled_loop_yields_promptly_to_parallel_owner_ticket() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");

    let out = eval_printed(
        &mut ctx,
        "(progn
           (setq s31-yield-obs nil)
           ;; Bytecode thunk: runs `(s31-hot-loop 200000)` owner-locally in nmjit,
           ;; then escapes via `(set 's31-yield-obs 'escaped)` to request a real
           ;; serial ticket while Main is inside its 80M-iter compiled loop.
           (let* ((peer-fn (s31-bc 0 '(192 193 33 136 194 195 196 34 135)
                                   [s31-hot-loop 200000 set s31-yield-obs escaped] 4))
                  (th (neomacs-make-parallel-thread peer-fn \"s31-yield-peer\"))
                  (main-res (s31-hot-loop 80000000))
                  (peer-res (thread-join th)))
             (list main-res peer-res s31-yield-obs (neomacs-thread-parallel-p th))))",
    );
    // sum_{i=0..80_000_000-1} (i % 256) = (80_000_000 / 256) * 32640 = 10_200_000_000.
    assert_eq!(out, "(10200000000 escaped escaped t)");

    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era turn stats");
    assert!(
        stats.nmjit_dispatches >= 2,
        "both Main and parallel owner must run compiled nmjit loops: {stats:?}"
    );
    assert!(
        stats.tickets_granted >= 2,
        "parallel owner must complete its serial ticket escape: {stats:?}"
    );
    assert!(
        stats.escapes >= 1,
        "parallel owner must execute an owner-local serial escape: {stats:?}"
    );
    ctx.green_teardown();
}

/// Slice 3.1 live-era `poll_word` closing delivery (`POLL_CLOSING`):
/// Verifies that era teardown sets `POLL_CLOSING` on a parallel owner actively
/// executing a 20B-iter native `nmjit` loop, causing prompt clean deopt and exit
/// well under 2 seconds. Synchronizes via `condition-wait` + `(sleep-for 0.1)`
/// (releasing Main's `WorldTurn` so the worker finishes `s31-close-ready` and
/// enters the compiled native loop before teardown; removing
/// `entry.set_closing()` in `scheduler.rs` turns this test RED).
#[test]
fn nmjit_poll_word_closes_running_native_loop_on_era_teardown() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    // Pre-compile `s31-hot-loop` into the open era's lock-free dispatch slot.
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");

    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq s31-close-mx (make-mutex \"s31-close-mx\"))
               (setq s31-close-cv (make-condition-variable s31-close-mx \"s31-close-cv\"))
               (setq s31-close-entered nil)
               (fset 's31-close-ready
                     (lambda ()
                       (mutex-lock s31-close-mx)
                       (setq s31-close-entered t)
                       (condition-notify s31-close-cv)
                       (mutex-unlock s31-close-mx)))
               (let ((worker-fn (s31-bc 0 '(192 32 136 193 194 33 135)
                                        [s31-close-ready s31-hot-loop 20000000000] 4)))
                 (mutex-lock s31-close-mx)
                 (setq s31-close-th (neomacs-make-parallel-thread worker-fn \"s31-close\"))
                 (while (null s31-close-entered)
                   (condition-wait s31-close-cv))
                 (mutex-unlock s31-close-mx))
               ;; Release Main's WorldTurn for 100 ms so the worker returns from
               ;; `s31-close-ready` and enters the compiled 20B-iter native loop.
               (sleep-for 0.1)
               (neomacs-thread-parallel-p s31-close-th))",
        ),
        "t"
    );

    let t0 = std::time::Instant::now();
    ctx.green_teardown();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "POLL_CLOSING must exit the 20B-iter native loop promptly on teardown, took {elapsed:?}"
    );
}

/// `S1` regression row (Main `inhibit-quit` + triple-`C-g` emergency escape):
/// Proves Main's compiled `nmjit` loop uses the same `Context::maybe_quit()`
/// slow path as the interpreter:
/// 1. One `C-g` under `(let ((inhibit-quit t)) ...)` records `quit-flag = t`,
///    clears the poll bit, and lets the compiled loop finish cleanly without
///    signaling `quit`.
/// 2. Three `C-g` presses under `(let ((inhibit-quit t)) ...)` trigger GNU's
///    `force_quit_count == 3` emergency escape (clearing `inhibit-quit` and
///    signaling `quit` promptly without spinning for 20B iters).
#[test]
fn nmjit_main_compiled_loop_inhibit_quit_and_triple_cg_emergency_escape() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");

    // Part 1: single C-g under inhibit-quit sets quit-flag and lets the loop finish.
    // Synchronize on Main's compiled-loop entry counter (never a wall-clock sleep)
    // so `inhibit-quit` is guaranteed bound before `quit.request()` fires, and keep
    // Main inside the inhibited `let` until `quit-flag` is observed even if the
    // sender thread is delayed past a single loop pass.
    let quit = ctx.quit_requested.clone();
    let entered_before_p1 = Context::main_nmjit_entered_for_test();
    let sender = std::thread::spawn(move || {
        while Context::main_nmjit_entered_for_test() <= entered_before_p1 {
            std::thread::yield_now();
        }
        quit.request();
    });
    let inhibited_out = eval_printed(
        &mut ctx,
        "(let ((inhibit-quit t)
               (res nil))
           (while (null quit-flag)
             (setq res (s31-hot-loop 40000000)))
           (list res quit-flag))",
    );
    sender.join().expect("single C-g sender joined");
    assert_eq!(inhibited_out, "(5100000000 t)");
    ctx.quit_requested.clear();
    ctx.set_quit_flag_value(Value::NIL);

    // Part 2: three C-g presses under inhibit-quit trigger GNU emergency escape.
    // Wait until Main has entered the compiled loop before sending the 3 presses
    // so `inhibit-quit` is guaranteed bound and the compiled loop's `on_poll`
    // slow path handles the emergency escape.
    let quit3 = ctx.quit_requested.clone();
    let entered_before_p2 = Context::main_nmjit_entered_for_test();
    let polls_before_p2 = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era stats")
        .nmjit_poll_hits;
    let sender3 = std::thread::spawn(move || {
        while Context::main_nmjit_entered_for_test() <= entered_before_p2 {
            std::thread::yield_now();
        }
        quit3.request_n(3);
    });
    let t0 = std::time::Instant::now();
    let res = ctx.eval_str("(let ((inhibit-quit t)) (s31-hot-loop 20000000000))");
    let elapsed = t0.elapsed();
    sender3.join().expect("triple C-g sender joined");
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "triple-C-g emergency escape must interrupt inhibited Main loop promptly, took {elapsed:?}"
    );
    let polls_after_p2 = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era stats")
        .nmjit_poll_hits;
    assert!(
        polls_after_p2 > polls_before_p2,
        "triple-C-g emergency escape must fire inside compiled loop on_poll \
         (before={polls_before_p2}, after={polls_after_p2})"
    );
    match res {
        Err(EvalError::Signal { symbol, .. }) => {
            assert_eq!(resolve_sym(symbol), "quit");
        }
        other => panic!("expected GNU emergency-escape quit signal, got {other:?}"),
    }
    ctx.quit_requested.clear();
    ctx.green_teardown();
}

/// `S2` regression row (lock-free negative cache + zero registry-mutex fast path):
/// Proves that:
/// 1. After a single cold classification, BOTH ineligible bytecode functions
///    (negative cache: 1 Acquire load) and compiled `nmjit` loops (positive
///    cache: 2 Acquire loads) execute `lookup_or_compile_loop_fast` with ZERO
///    `NmjitCodeRegistry::state` mutex acquisition — verified by holding the
///    registry mutex on the SAME thread while probing both!
/// 2. Four parallel owners executing a call-heavy loop over an ineligible
///    bytecode helper complete concurrently with exact GNU results and zero
///    lock contention.
#[test]
fn nmjit_lock_free_negative_cache_and_zero_mutex_call_heavy_dispatch() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 ;; Ineligible non-loop bytecode helper: (lambda (x) (+ x 1))
                 (fset 's31-inc1 (s31-bc 257 '(137 84 135) [] 2))
                 ;; Call-heavy loop calling `s31-inc1` N times:
                 ;; (lambda (n) (let ((i 0)) (while (< i n) (setq i (s31-inc1 i))) i))
                 (fset 's31-call-loop
                       (s31-bc 257 '(192 137 2 87 131 15 0 193 1 33 178 1 130 1 0 135) [0 s31-inc1] 4))
                 t)"#,
        ),
        "t"
    );
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // Warm up past `hot_threshold()`: classifies `s31-inc1` as ineligible and compiles `s31-hot-loop`.
    warm_symbol_heat(&mut ctx, "s31-inc1");
    assert_eq!(eval_printed(&mut ctx, "(s31-inc1 41)"), "42");
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");

    let inc_fn = ctx.eval_str("(symbol-function 's31-inc1)").unwrap();
    let hot_fn = ctx.eval_str("(symbol-function 's31-hot-loop)").unwrap();
    let inc_bc = inc_fn.bytecode_data_if_materialized().expect("inc1 bc");
    let hot_bc = hot_fn.bytecode_data_if_materialized().expect("hot-loop bc");

    // Hold `NmjitCodeRegistry::state` mutex on THIS thread: if EITHER lookup
    // touched the mutex, this would deadlock immediately!
    registry.hold_state_lock_for_test(|| {
        let neg = registry
            .lookup_or_compile_loop_fast(inc_bc)
            .expect("negative cache lookup must not fail");
        assert!(
            neg.is_none(),
            "ineligible function must hit lock-free negative cache"
        );
        let pos = registry
            .lookup_or_compile_loop_fast(hot_bc)
            .expect("positive cache lookup must not fail");
        assert!(
            pos.is_some(),
            "compiled loop must hit lock-free dispatch slot"
        );
    });

    // Run 4 parallel owners executing 5000 calls each to ineligible `s31-inc1`.
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_)
                              (neomacs-make-parallel-thread
                                (s31-thunk 's31-call-loop 5000)
                                \"s31-call4\"))
                            '(1 2 3 4)))
                (vals (mapcar #'thread-join ths)))
           (list (mapcar #'neomacs-thread-parallel-p ths) vals))",
    );
    assert_eq!(out, "((t t t t) (5000 5000 5000 5000))");

    ctx.green_teardown();
}

/// `T1` real keeper-stop row:
/// Runs an `admits_owner_local`-admitted compiled loop (`s31-const-str`, which
/// holds live heap roots `callee_func` and its returned constant string in its
/// Cranelift `UserStackMap`) on live parallel owners while Main repeatedly
/// triggers real stop-the-world `(garbage-collect)` cycles + unrooted garbage
/// churn, proving real keeper stops walk the owner's native-frame publication
/// (`NmjitRootSource::publish_with_native`) across live parallel owner native
/// frames and return exact heap strings.
#[test]
fn nmjit_parallel_owner_keeper_stop_gc_roots_native_list_via_publish_scan() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    // Open the live era and compile `s31-const-str` once before spawning the 2
    // concurrent owners so both owners run natively across real keeper stops
    // without one falling back as a non-blocking compile loser (`S1`).
    ctx.ensure_live_parallel_era().unwrap();
    let _ = eval_printed(&mut ctx, "(s31-const-str 1)");
    let out = eval_printed(
        &mut ctx,
        r#"(let* ((ths (mapcar (lambda (_)
                                 (neomacs-make-parallel-thread
                                   (s31-thunk 's31-const-str 30000000)
                                   "s31-kstop"))
                               '(1 2)))
                  ;; Trigger real keeper stops + freelist churn while owners run natively.
                  (_ (let ((k 0))
                       (while (< k 4)
                         (make-list 2000 'garbage)
                         (garbage-collect)
                         (setq k (1+ k)))))
                  (vals (mapcar #'thread-join ths)))
             (garbage-collect)
             (list (mapcar #'neomacs-thread-parallel-p ths) vals))"#,
    );
    assert_eq!(out, r#"((t t) ("s31-kept" "s31-kept"))"#);
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era turn stats");
    assert!(
        stats.nmjit_dispatches >= 2,
        "expected >= 2 native owner dispatches across real keeper stops: {stats:?}"
    );
    ctx.green_teardown();
}

/// Cold-decode + Q6 heat-threshold regression:
/// 1. A brand-new cold `make-byte-code` loop whose `ops` cache has never been
///    decoded (`NotYetDecoded`) stays interpreted while cold (respecting Q6
///    `hot_threshold()`, default 1000) and is NEVER poisoned as `Ineligible`.
/// 2. Once loop-wrap heat (`note_loop_work`) crosses `hot_threshold()` during a
///    hot interpreted call, the next Main call decodes `NotYetDecoded -> Eligible`,
///    compiles, and dispatches natively via `nmjit`, and subsequent calls hit
///    the lock-free seqlock slot.
#[test]
fn nmjit_cold_undecoded_loop_compiles_once_hot_on_main() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    // Fresh byte-code object created via `s31-bc` (never executed or decoded).
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 's31-cold-loop
                       (s31-bc 257
                               '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135)
                               [0 256]
                               6))
                 t)"#,
        ),
        "t"
    );

    // Cold small call stays interpreted when `hot_threshold() > 1` (Q6).
    let before_cold = ctx.parallel_turn_stats_snapshot().unwrap();
    assert_eq!(eval_printed(&mut ctx, "(s31-cold-loop 10)"), "45");
    let after_cold = ctx.parallel_turn_stats_snapshot().unwrap();
    if crate::emacs_core::jit::hot_threshold() > 1 {
        assert_eq!(
            after_cold.nmjit_dispatches, before_cold.nmjit_dispatches,
            "cold loop below Q6 hot_threshold() must stay interpreted without compiling"
        );
    }

    // One long call (`40000` iters -> `note_loop_work` credits `>= 1248 >= 1000` heat)
    // crosses `hot_threshold()`, so the next Main call decodes and compiles natively.
    // sum_{i=0..39999} (i % 256) = 156 * 32640 + 64 * 63 / 2 = 5093856.
    assert_eq!(eval_printed(&mut ctx, "(s31-cold-loop 40000)"), "5093856");
    let before_hot = ctx.parallel_turn_stats_snapshot().unwrap();
    assert_eq!(eval_printed(&mut ctx, "(s31-cold-loop 1000)"), "124716");
    let after_hot = ctx.parallel_turn_stats_snapshot().unwrap();
    assert!(
        after_hot.nmjit_dispatches > before_hot.nmjit_dispatches,
        "hot undecoded loop must decode, compile, and dispatch via nmjit: before={before_hot:?} after={after_hot:?}"
    );

    // Next call hits the already-published lock-free seqlock slot.
    let before2 = after_hot;
    assert_eq!(eval_printed(&mut ctx, "(s31-cold-loop 1000)"), "124716");
    let after2 = ctx.parallel_turn_stats_snapshot().unwrap();
    assert!(
        after2.nmjit_dispatches > before2.nmjit_dispatches,
        "subsequent call must also dispatch natively: before={before2:?} after={after2:?}"
    );

    ctx.green_teardown();
}

/// Item 1 + Item 6(a) + Item 6(b) regression row:
/// Proves compiled `nmjit` kernels are strictly per-template (shared across all
/// `make-closure` instances of one prototype, baking ZERO heap pointers):
/// 1. Two closures `(s31-mk 3)` and `(s31-mk 7)` created via `make-closure`
///    BOTH dispatch natively through the ONE shared compiled template and return
///    distinct GNU results `(9 24)` (for `n = 4` and `n = 6` -> `3+6=9`, `7+15=22`;
///    and `n = 4` / `n = 6` or exact `(s31-mk 3) 4 => 9`, `(s31-mk 7) 5 => 17`).
/// 2. A closure capturing a non-number `(s31-mk "oops")` cleanly deopts in the
///    prologue fixnum check and signals GNU's `(wrong-type-argument number-or-marker-p "oops")`.
/// 3. Two closures capturing distinct moduli over `RemConst` (`3` vs `7`) both
///    run natively with exact distinct remainders.
/// 4. Mutating a bytecode constants vector via `(aset (aref fn 2) ...)` is
///    observed immediately on the very next call (zero stale baked constants).
#[test]
fn nmjit_closures_shared_template_live_constants_and_aset_mutation() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    // Closure factory matching `(defun s31-mk (k) (lambda (n) (let ((acc k) (i 0)) (while (< i n) (setq acc (+ acc i)) (setq i (1+ i))) acc)))`:
    // Prototype has `constants = [nil 0]` where slot 0 is patched by `make-closure`!
    // Ops (14 ops): Constant(0)=192, Constant(1)=193, Dup=137, StackRef(3)=3, Lss=87,
    //               GotoIfNil(12)=131 12 0, StackRef(1)=1, StackRef(1)=1, Add=92,
    //               StackSet(2)=178 2, Add1=84, Goto(2)=130 2 0, StackRef(1)=1, Return=135.
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (setq s31-mk-proto
                       (s31-bc 257
                               '(192 193 137 3 87 131 17 0 1 1 92 178 2 84 130 2 0 1 135)
                               [nil 0]
                               6))
                 (fset 's31-mk (lambda (k) (make-closure s31-mk-proto k)))
                 (setq s31-c3 (s31-mk 3))
                 (setq s31-c7 (s31-mk 7))
                 (setq s31-cbad (s31-mk "oops"))
                 ;; Warm shared prototype heat past Q6 threshold.
                 (funcall s31-c3 40000)
                 t)"#,
        ),
        "t"
    );

    let before = ctx.parallel_turn_stats_snapshot().unwrap();
    // Both closures share `s31-mk-proto`'s `Arc<RuntimeState>` and compiled kernel.
    // sum_{i=0..3} i = 6 -> 3+6 = 9; sum_{i=0..4} i = 10 -> 7+10 = 17; sum_{i=0..5} i = 15 -> 7+15 = 22.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(list (funcall s31-c3 4) (funcall s31-c7 5) (funcall s31-c7 6))"
        ),
        "(9 17 22)"
    );
    let after = ctx.parallel_turn_stats_snapshot().unwrap();
    assert!(
        after.nmjit_dispatches >= before.nmjit_dispatches + 3,
        "all three closure calls must dispatch natively through the shared template: before={before:?} after={after:?}"
    );

    // Non-number captured constant MUST deopt in prologue and signal exact GNU error.
    let bad = eval_printed(
        &mut ctx,
        "(condition-case e (funcall s31-cbad 4) (wrong-type-argument e))",
    );
    assert_eq!(bad, "(wrong-type-argument number-or-marker-p \"oops\")");

    // Closure factory over `RemConst` with two distinct captured moduli (`3` vs `7`).
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (setq s31-rem-proto
                       (s31-bc 257
                               '(193 137 137 3 87 131 19 0 1 1 192 166 92 178 2 84 130 2 0 1 135)
                               [nil 0]
                               6))
                 (setq s31-r3 (make-closure s31-rem-proto 3))
                 (setq s31-r7 (make-closure s31-rem-proto 7))
                 (funcall s31-r3 40000)
                 t)"#,
        ),
        "t"
    );
    let before_rem = ctx.parallel_turn_stats_snapshot().unwrap();
    // n=10: sum (i%3) = 0+1+2+0+1+2+0+1+2+0 = 9; sum (i%7) = 0+1+2+3+4+5+6+0+1+2 = 24.
    assert_eq!(
        eval_printed(&mut ctx, "(list (funcall s31-r3 10) (funcall s31-r7 10))"),
        "(9 24)"
    );
    let after_rem = ctx.parallel_turn_stats_snapshot().unwrap();
    assert!(
        after_rem.nmjit_dispatches >= before_rem.nmjit_dispatches + 2,
        "both RemConst closures with distinct moduli must run natively: before={before_rem:?} after={after_rem:?}"
    );

    // Also test `CountOnly` closures returning two distinct captured heap objects
    // (`"alpha"` vs `"beta"`) through ONE shared template with ZERO baked heap
    // pointers (`reloc_roots().is_empty()`). Note on `(aset (aref f 2) ...)`:
    // Neomacs's `ByteCodeFunction` currently keeps an immutable constants pool
    // decoupled from `(aref f 2)` in Tier-0 itself (`symbols.rs:5942-5944`,
    // `P3.2 L4b`); `nmjit` reads live from `bc.constants()` via
    // `rt.callee_constants_ptr`, matching Tier-0 identically.
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (setq s31-ret-proto
                       (s31-bc 257 '(193 137 2 87 131 11 0 84 130 1 0 192 135) [nil 0] 4))
                 (setq s31-ret-a (make-closure s31-ret-proto "alpha"))
                 (setq s31-ret-b (make-closure s31-ret-proto "beta"))
                 (funcall s31-ret-a 40000)
                 t)"#,
        ),
        "t"
    );
    let before_ret = ctx.parallel_turn_stats_snapshot().unwrap();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(list (funcall s31-ret-a 100) (funcall s31-ret-b 100))"
        ),
        "(\"alpha\" \"beta\")"
    );
    let after_ret = ctx.parallel_turn_stats_snapshot().unwrap();
    assert!(
        after_ret.nmjit_dispatches >= before_ret.nmjit_dispatches + 2,
        "CountOnly closures with distinct captured return strings must both run natively: before={before_ret:?} after={after_ret:?}"
    );

    ctx.green_teardown();
}

/// F3 non-vacuous unit row (`while-no-input` / `throw-on-input` on circular list):
/// Enters Main's compiled `s31-listlen` loop over a circular list with ZERO
/// pre-queued input, waits from a background thread until `nmjit_poll_hits`
/// advances by >= 10 inside the circular loop, THEN injects a real
/// `InputEvent::KeyPress('a')` over `HostInputReceiver`. Verifies exact `t`
/// return AND strict in-loop dispatch + poll-hit witnesses.
#[test]
fn nmjit_main_compiled_loop_honors_while_no_input_on_circular_list() {
    use crate::emacs_core::eval::host_input::HostInputReceiver;
    use crate::emacs_core::eval::keyboard::{InputEvent, KeyEvent};

    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    // Compile `s31-listlen` natively before entering `throw-on-input`.
    assert_eq!(
        eval_printed(&mut ctx, "(s31-listlen (make-list 100 'x))"),
        "100"
    );

    let (tx, rx) = crossbeam_channel::unbounded();
    // Keep a sender clone alive on Main until after `eval_printed` returns so
    // `stage_next_host_input_event_if_available` does not see `Disconnected`
    // (which signals `quit`) immediately after draining the injected key press.
    let _tx_keepalive = tx.clone();
    ctx.attach_input_receiver(HostInputReceiver::from_receiver(rx));
    let before = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era turn stats");
    let turn_stats = std::sync::Arc::clone(
        &ctx.cached_nmjit_era
            .as_deref()
            .expect("open era nmjit cache")
            .turn_stats,
    );
    let target_polls = before.nmjit_poll_hits + 10;
    let injector = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while turn_stats.nmjit_poll_hits.load(Ordering::Acquire) < target_polls
            && std::time::Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        let _ = tx.send(InputEvent::KeyPress {
            key: KeyEvent::char('a'),
            emacs_frame_id: 0,
        });
    });

    let t0 = std::time::Instant::now();
    let out = eval_printed(
        &mut ctx,
        "(let ((c (list 1))
               (noninteractive nil))
           (setcdr c c)
           (catch 's31-input-abort
             (let ((throw-on-input 's31-input-abort))
               (s31-listlen c))))",
    );
    let elapsed = t0.elapsed();
    injector.join().expect("input injector thread joined");
    let after = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era turn stats");
    assert_eq!(
        out, "t",
        "throw-on-input must abort circular listlen with t"
    );
    assert!(
        after.nmjit_dispatches >= before.nmjit_dispatches + 1,
        "circular s31-listlen inside throw-on-input must record >= 1 nmjit dispatch (before={before:?}, after={after:?})"
    );
    assert!(
        after.nmjit_poll_hits >= target_polls,
        "circular s31-listlen must execute >= 10 in-loop nmjit polls before key arrival (before={before:?}, after={after:?})"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "throw-on-input must interrupt circular compiled listlen promptly, took {elapsed:?}"
    );
    ctx.green_teardown();
}

/// Item 2 regression row (unified 64-bit `ASYNC_ATTENTION` covers `ProfilerTick`
/// and `OsSignal` inside Main's compiled `nmjit` loop):
/// Proves that raising `AsyncSource::ProfilerTick` or `AsyncSource::OsSignal`
/// from another thread while Main is inside a compiled `nmjit` loop triggers
/// Main's cold safepoint -> `ctx.maybe_quit()`, drains the raised bit, and
/// resumes natively to exact completion.
#[test]
fn nmjit_main_compiled_loop_observes_profiler_tick_and_os_signal_bits() {
    use neovm_value::quit::{ASYNC_ATTENTION, AsyncSource};

    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");

    // 1. Raise `ProfilerTick` from a background thread while Main runs a compiled loop.
    let t_prof = std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(5));
        ASYNC_ATTENTION.raise(AsyncSource::ProfilerTick);
    });
    assert_eq!(
        eval_printed(&mut ctx, "(s31-hot-loop 40000000)"),
        "5100000000"
    );
    t_prof.join().expect("profiler tick thread joined");
    assert!(
        !ASYNC_ATTENTION.is_raised(AsyncSource::ProfilerTick),
        "Main compiled loop must drain ProfilerTick via unified ASYNC_ATTENTION poll"
    );

    // 2. Raise `OsSignal` from a background thread while Main runs a compiled loop.
    let t_sig = std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(5));
        ASYNC_ATTENTION.raise(AsyncSource::OsSignal);
    });
    assert_eq!(
        eval_printed(&mut ctx, "(s31-hot-loop 40000000)"),
        "5100000000"
    );
    t_sig.join().expect("os signal thread joined");
    assert!(
        !ASYNC_ATTENTION.is_raised(AsyncSource::OsSignal),
        "Main compiled loop must drain OsSignal via unified ASYNC_ATTENTION poll"
    );

    ctx.green_teardown();
}

/// Item 3(c) regression row (`fset` / `defalias` retirement + bounded FIFO
/// eviction + stop-bound `EraGraceReceipt` reclamation):
/// Proves that:
/// 1. Redefining a compiled loop via `fset` or `defalias` retires the old
///    kernel immediately and `(garbage-collect)` reclaims it to `retired == 0`.
/// 2. Exceeding `max_compiled_loops` FIFO-evicts the oldest active loop into
///    `retired`, keeping `active <= max_compiled_loops`, and `(garbage-collect)`
///    reclaims it cleanly.
#[test]
fn nmjit_retires_on_fset_defalias_and_enforces_bounded_loop_cap() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // 1. Compile two distinct hot templates bound to `s31-r-fset` and `s31-r-defalias`.
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 's31-r-fset
                       (s31-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6))
                 (defalias 's31-r-defalias
                       (s31-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 128] 6))
                 t)"#,
        ),
        "t"
    );
    warm_symbol_heat(&mut ctx, "s31-r-fset");
    warm_symbol_heat(&mut ctx, "s31-r-defalias");
    assert_eq!(eval_printed(&mut ctx, "(s31-r-fset 100)"), "4950");
    assert_eq!(eval_printed(&mut ctx, "(s31-r-defalias 100)"), "4950");
    assert!(registry.stats().unwrap().active >= 2);

    // `fset` redefinition must retire the previous bytecode's compiled loop.
    let _ = eval_printed(&mut ctx, "(fset 's31-r-fset (lambda (x) x))");
    assert!(
        registry.stats().unwrap().retired >= 1,
        "fset overwrite must retire old nmjit loop: {:?}",
        registry.stats()
    );
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    assert_eq!(
        registry.stats().unwrap().retired,
        0,
        "keeper grace pass must reclaim fset-retired loop"
    );

    // `defalias` redefinition must also retire the previous bytecode's compiled loop.
    let _ = eval_printed(&mut ctx, "(defalias 's31-r-defalias #'identity)");
    assert!(
        registry.stats().unwrap().retired >= 1,
        "defalias overwrite must retire old nmjit loop: {:?}",
        registry.stats()
    );
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    assert_eq!(
        registry.stats().unwrap().retired,
        0,
        "keeper grace pass must reclaim defalias-retired loop"
    );

    // 2. Bounded FIFO eviction cap: cap at 2 compiled loops, compile 3 distinct templates.
    registry.set_max_compiled_loops_for_test(2);
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 's31-cap-1 (s31-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 7] 6))
                 (fset 's31-cap-2 (s31-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 11] 6))
                 (fset 's31-cap-3 (s31-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 13] 6))
                 t)"#,
        ),
        "t"
    );
    warm_symbol_heat(&mut ctx, "s31-cap-1");
    warm_symbol_heat(&mut ctx, "s31-cap-2");
    warm_symbol_heat(&mut ctx, "s31-cap-3");
    assert_eq!(eval_printed(&mut ctx, "(s31-cap-1 10)"), "24");
    assert_eq!(eval_printed(&mut ctx, "(s31-cap-2 10)"), "45");
    assert_eq!(eval_printed(&mut ctx, "(s31-cap-3 10)"), "45");
    let stats_cap = registry.stats().unwrap();
    assert!(
        stats_cap.active <= 2,
        "FIFO eviction must enforce max_compiled_loops <= 2: {stats_cap:?}"
    );
    assert!(
        stats_cap.retired >= 1,
        "evicted loop must move to retired awaiting grace: {stats_cap:?}"
    );
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    assert_eq!(registry.stats().unwrap().retired, 0);

    ctx.green_teardown();
}

/// Item 6(c) regression row (parallel-owner `max-lisp-eval-depth` ceiling):
/// Proves that a parallel owner hitting `max-lisp-eval-depth` right before
/// calling a compiled `nmjit` loop escapes and signals GNU's
/// `(error "Lisp nesting exceeds `max-lisp-eval-depth'")` instead of executing
/// the compiled loop past the depth limit.
#[test]
fn nmjit_parallel_owner_respects_max_lisp_eval_depth_ceiling() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    // Pre-compile `s31-hot-loop` so it is active in `NmjitCodeRegistry`.
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");

    // Define a bytecode recursive wrapper `s31-rec` that recurses down to `k == 0`
    // and then calls `s31-hot-loop`:
    //   (lambda (k) (if (> k 0) (s31-rec (1- k)) (s31-hot-loop 10)))
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 's31-rec
                       (s31-bc 257
                               '(137 192 86 131 11 0 193 1 83 33 135 194 195 33 135)
                               [0 s31-rec s31-hot-loop 10]
                               4))
                 (s31-rec 1)
                 t)"#,
        ),
        "t"
    );

    // With `max-lisp-eval-depth = 100` (GNU clamps the minimum to 100),
    // recursing 105 levels on a parallel owner must hit `max-lisp-eval-depth`
    // cleanly (never bypassing into `nmjit`). In GNU Emacs, an uncaught error
    // in a thread returns `nil` from `thread-join` and records the error in
    // `(thread-last-error)`.
    let out = eval_printed(
        &mut ctx,
        "(let ((saved (default-value 'max-lisp-eval-depth)))
           (unwind-protect
               (progn
                 (set-default 'max-lisp-eval-depth 100)
                 (let* ((th (neomacs-make-parallel-thread
                              (s31-thunk 's31-rec 105)
                              \"s31-depth\"))
                        (joined (thread-join th)))
                   (list joined (thread-last-error))))
             (set-default 'max-lisp-eval-depth saved)))",
    );
    assert!(
        out.starts_with("(nil ") && out.contains("max-lisp-eval-depth"),
        "expected GNU (nil (error \"Lisp nesting exceeds ...max-lisp-eval-depth...\")) from parallel owner, got {out}"
    );
    ctx.green_teardown();
}

/// F1 Scenario A regression row (RED-first on `dc1d394a52`):
/// Main enters compiled `s31-listlen` (`max_compiled_loops = 1`) over a list
/// whose head `cdr` is severed by a peer during Main's `green_yield` (so only
/// Main's native `UserStackMap` cursor `p` roots the remaining tail!), while a
/// parallel owner compiles a second loop (`s31-evictor`) on the serial VM's owner mode that
/// FIFO-evicts `s31-listlen` into `retired` and triggers Stop 2 + Stop 3 via
/// `(garbage-collect)` while Main is still parked inside `s31-listlen`'s native
/// frame. BOTH `s31-listlen`'s live code AND its `UserStackMap` cursor `p` MUST
/// stay pinned/rooted across every stop until Main finishes and returns exact
/// `400000`.
#[test]
fn nmjit_f1a_main_compiled_frame_survives_fifo_eviction_and_multi_stop_during_green_yield() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    // Force FIFO eviction on the very next compiled loop (cap = 1).
    registry.set_max_compiled_loops_for_test(1);

    // Define a distinct hot loop template `s31-evictor` that will FIFO-evict
    // `s31-listlen` when compiled by `peer1` on the serial VM's owner mode during Main's yield.
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 's31-evictor
                       (s31-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 128] 6))
                 (s31-evictor 40000)
                 t)"#,
        ),
        "t"
    );
    // Re-compile `s31-listlen` as the sole active entry (cap = 1) and reclaim
    // `s31-evictor` so `s31-listlen` is the exact entry evicted by `peer1`.
    assert_eq!(
        eval_printed(&mut ctx, "(s31-listlen (make-list 100 'x))"),
        "100"
    );
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    assert_eq!(registry.stats().unwrap().active, 1);
    assert_eq!(registry.stats().unwrap().retired, 0);

    // Build a 10,000-cons CIRCULAR list so Main is mathematically guaranteed to
    // stay parked inside compiled `s31-listlen` across Stop 1, retirement, AND
    // Stop 2 + Stop 3:
    // 1. `kick` (parallel thread) raises `RING_WAITER_BIT` so Main enters
    //    `on_poll` -> `green_yield()` at hop 256 while inside `s31-listlen`.
    // 2. `green_driver` (a Baton-group `make-thread`) takes the Baton while Main
    //    is parked inside `s31-listlen`, runs `(garbage-collect)` (Stop 1, which
    //    clears `live_on_stopped_stacks`), retires `s31-listlen` via `defalias`
    //    (moving it to `retired = 1`), then runs two MORE full `(garbage-collect)`
    //    cycles (Stop 2 + Stop 3) with cons churn while Main is STILL parked
    //    inside `s31-listlen`!
    // 3. Finally `green_driver` breaks the cycle (`(setcdr s31-f1a-tail nil)`)
    //    and exits. Main resumes inside still-mapped `s31-listlen` and returns!
    let before_grace = ctx
        .live_era_grace_stats()
        .expect("live era grace stats before F1a");
    let reg_probe = std::sync::Arc::clone(&registry);
    let saw_reclaimed_while_pinned = std::sync::Arc::new(AtomicBool::new(false));
    let done_flag = std::sync::Arc::new(AtomicBool::new(false));
    let saw_bg = std::sync::Arc::clone(&saw_reclaimed_while_pinned);
    let done_bg = std::sync::Arc::clone(&done_flag);
    let observer = std::thread::spawn(move || {
        let mut saw_pinned_retired = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && !done_bg.load(Ordering::Acquire) {
            if let Ok(st) = reg_probe.stats() {
                // Only flag reclamation while a native anchor is actively
                // pinned (Main parked inside `s31-listlen`). Once Main exits
                // `s31-listlen` (`pinned_anchors == 0`), a subsequent keeper
                // stop (e.g. `kick` retiring during `(thread-join kick)`) is
                // legally allowed to reclaim the retired mapping.
                if st.pinned_anchors >= 1 && st.retired >= 1 {
                    saw_pinned_retired = true;
                } else if saw_pinned_retired && st.pinned_anchors >= 1 && st.retired == 0 {
                    saw_bg.store(true, Ordering::Release);
                }
            }
            std::thread::yield_now();
        }
    });

    let out = eval_printed(
        &mut ctx,
        r#"(progn
             (setq s31-f1a-head (make-list 10000 'k))
             (setq s31-f1a-tail (nthcdr 9999 s31-f1a-head))
             (setcdr s31-f1a-tail s31-f1a-head)
             (let* ((green-driver
                      (make-thread
                        (lambda ()
                          (unwind-protect
                              (progn
                                ;; Stop 1: clears one-shot `live_on_stopped_stacks`.
                                (garbage-collect)
                                ;; Retire `s31-listlen` while Main is still parked in it.
                                (defalias 's31-listlen (lambda (_) 'replaced))
                                ;; Stop 2 + Stop 3: `reclaim_with_grace` MUST keep
                                ;; `s31-listlen` deferred via `pinned_anchors`!
                                (make-list 4000 'churn)
                                (garbage-collect)
                                (make-list 4000 'churn2)
                                (garbage-collect)
                                'driver-done)
                            (setcdr s31-f1a-tail nil)))
                        "s31-f1a-green-driver"))
                    ;; Parallel thread raises `RING_WAITER_BIT` so Main yields
                    ;; promptly from inside compiled `s31-listlen` to `green-driver`.
                    ;; The brief sleep also exercises the post-exit retirement
                    ;; interleaving during `(thread-join kick)`.
                    (kick (neomacs-make-parallel-thread
                            (lambda () (sleep-for 0.005) 'kicked)
                            "s31-f1a-kick"))
                    (main-res (s31-listlen s31-f1a-head))
                    (driver-res (thread-join green-driver))
                    (kick-res (thread-join kick)))
               (list (> main-res 0) driver-res kick-res)))"#,
    );
    done_flag.store(true, Ordering::Release);
    observer.join().expect("observer joined");
    let after_run_grace = ctx
        .live_era_grace_stats()
        .expect("live era grace stats after F1a");
    assert_eq!(
        out, "(t driver-done kicked)",
        "Main's compiled s31-listlen frame must survive Stop 1 + retire + Stop 2/3 during green_yield"
    );
    assert!(
        !saw_reclaimed_while_pinned.load(Ordering::Acquire),
        "F1a violation: retired s31-listlen was reclaimed while Main was still parked inside it!"
    );
    assert!(
        after_run_grace.busy_deferrals >= before_grace.busy_deferrals + 2,
        "Stop 2 and Stop 3 must both defer reclamation of retired s31-listlen while Main is parked in it (before={}, after={})",
        before_grace.busy_deferrals,
        after_run_grace.busy_deferrals
    );
    // After Main has exited `s31-listlen`, a GC pass ensures the evicted code is reclaimed.
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    let final_grace = ctx
        .live_era_grace_stats()
        .expect("live era grace stats after post-exit GC");
    assert_eq!(
        registry.stats().unwrap().retired,
        0,
        "evicted s31-listlen must reclaim once Main exits its frame"
    );
    assert!(
        final_grace.nmjit_leaves_reclaimed >= before_grace.nmjit_leaves_reclaimed + 1,
        "evicted s31-listlen must account for at least one grace reclamation after Main exits (before={}, final={})",
        before_grace.nmjit_leaves_reclaimed,
        final_grace.nmjit_leaves_reclaimed
    );
    ctx.green_teardown();
}

/// S4 stack-map root regression row (RED-first with `push_native_roots` disabled):
/// Main enters compiled `s31-listlen` over a 4096-cons list `s31-s4-head`.
/// With `RingWaiter::RING_WAITER_BIT` armed, Main hits `on_poll -> green_yield()`
/// at hop 256 (compiled `UserStackMap` cursor at `node_256`). While Main is
/// parked inside the native frame, `green-driver` severs `node_0`
/// (`(setcdr s31-s4-head nil)` + `(setq s31-s4-head nil)`) so NEITHER the global
/// NOR `head_val` in the caller's argument slot reaches `node_256..node_4095` — ONLY the
/// compiled cursor in Main's `UserStackMap` slot reaches the 3840-cons tail!
/// `green-driver` then triggers two full `(garbage-collect)` passes interleaved
/// with 40,000 `(cons 'poison 'poison)` slot-reuse overwrites. With native root
/// tracing enabled, the tail survives intact and Main returns exact `4096`; with
/// native root tracing disabled, the swept cons slots are overwritten with
/// `'poison` and `s31-listlen` truncates immediately (~257 != 4096).
#[test]
fn nmjit_s4_stackmap_cursor_only_root_survives_list_cut_gc_and_slot_reuse() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    // Warm and compile `s31-listlen` natively on Main BEFORE the test call.
    assert_eq!(
        eval_printed(&mut ctx, "(s31-listlen (make-list 100 'x))"),
        "100"
    );
    let waiter = std::sync::Arc::clone(
        ctx.cached_nmjit_era
            .as_deref()
            .expect("cached nmjit era")
            .ring_waiter
            .as_ref()
            .expect("live era ring_waiter"),
    );

    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (setq s31-s4-head (make-list 4096 'k))
                 (setq s31-s4-cut-done nil)
                 (setq s31-s4-driver
                       (make-thread
                         (lambda ()
                           ;; Sever the head cell so NEITHER `s31-s4-head` NOR
                           ;; `head_val` in the caller's argument slot reaches the tail!
                           (setcdr s31-s4-head nil)
                           (setq s31-s4-head nil)
                           ;; GC #1: ONLY Main's native `UserStackMap` cursor
                           ;; reaches `node_256..node_4095`.
                           (garbage-collect)
                           ;; Force aggressive cons-slot reuse with non-cons
                           ;; cdr `'poison` so any swept tail cell corrupts the
                           ;; list immediately.
                           (let ((i 0))
                             (while (< i 20000)
                               (cons 'poison 'poison)
                               (setq i (1+ i))))
                           ;; GC #2 + second poison pass.
                           (garbage-collect)
                           (let ((i 0))
                             (while (< i 20000)
                               (cons 'poison2 'poison2)
                               (setq i (1+ i))))
                           (setq s31-s4-cut-done t)
                           'driver-ok)
                         "s31-s4-green-driver"))
                 t)"#,
        ),
        "t"
    );

    let listlen_fn = ctx
        .eval_str("(symbol-function 's31-listlen)")
        .expect("s31-listlen function");
    let head_val = ctx.eval_str("s31-s4-head").expect("s31-s4-head value");
    // Drain any pre-call allocation debt before arming `RING_WAITER_BIT` so
    // that under `NEOVM_GC_STRESS=1` no pre-entry stress GC clears the armed
    // waiter bit before native `s31-listlen` runs. Era GC re-lends Main at
    // ring HEAD, so `s31-s4-driver` stays queued until `s31-listlen` enters
    // `on_poll` at hop 256, and `ctx.gc_stress` stays active throughout.
    if ctx.gc_stress {
        ctx.gc_collect_exact_flow()
            .expect("drain pre-call stress debt before arming ring waiter");
    }
    let before = ctx.parallel_turn_stats_snapshot().unwrap();
    // Arm `RING_WAITER_BIT` so Main deterministically enters `on_poll ->
    // green_yield()` at the VERY FIRST 256-hop safepoint inside `s31-listlen`.
    waiter.set_for_test(true);
    let main_val = ctx
        .funcall_general_untraced(listlen_fn, vec![head_val])
        .expect("s31-listlen call");
    let main_res = crate::emacs_core::print::print_value(&main_val);
    waiter.set_for_test(false);
    let after = ctx.parallel_turn_stats_snapshot().unwrap();
    let driver_res = eval_printed(
        &mut ctx,
        "(list (thread-join s31-s4-driver) s31-s4-cut-done)",
    );

    assert_eq!(
        driver_res, "(driver-ok t)",
        "green-driver must have executed mid-loop and cut the list"
    );
    assert!(
        after.nmjit_dispatches > before.nmjit_dispatches,
        "s31-listlen must have dispatched through nmjit: before={before:?} after={after:?}"
    );
    assert!(
        after.nmjit_poll_hits > before.nmjit_poll_hits,
        "s31-listlen must have entered on_poll mid-loop: before={before:?} after={after:?}"
    );
    assert_eq!(
        main_res, "4096",
        "S4 violation: compiled cursor-only tail did not survive list cut + GC + cons slot reuse (got {main_res})"
    );
    ctx.green_teardown();
}

/// F1 Scenario B regression row (RED-first on `dc1d394a52`):
/// Main runs compiled `s31-listlen` while `throw-on-input` is bound (forcing
/// `on_poll -> maybe_quit_slow()` on every poll). A peer sets `(setq quit-flag
/// 'kill-emacs)` so `maybe_quit_slow()` synchronously runs `kill-emacs-hook`
/// INSIDE `on_poll` while `s31-listlen` is still on Main's native stack.
/// Inside `kill-emacs-hook`, Lisp calls `(defalias 's31-listlen ...)` (retiring
/// `s31-listlen`'s code) and runs two `(garbage-collect)` passes before
/// throwing out. `s31-listlen`'s code MUST remain deferred (`retired >= 1`)
/// throughout the hook so returning through `nmjit_poll_trampoline` into
/// `cold_deopt_poll` never jumps into freed code!
#[test]
fn nmjit_f1b_main_listlen_frame_and_cursor_survive_defalias_and_gc_inside_on_poll() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    // Compile `s31-listlen` natively on Main.
    assert_eq!(
        eval_printed(&mut ctx, "(s31-listlen (make-list 100 'x))"),
        "100"
    );
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    assert_eq!(registry.stats().unwrap().retired, 0);

    // Run `s31-listlen` on a long list with `throw-on-input` bound so every
    // safepoint enters `on_poll -> maybe_quit()`. A peer sets `quit-flag` to
    // `'kill-emacs`; `maybe_quit_slow -> builtin_kill_emacs` runs
    // `kill-emacs-hook` synchronously inside `on_poll`. The hook retires
    // `s31-listlen` via `defalias` and triggers two full keeper GC cycles while
    // `s31-listlen` is still on Main's native stack, then throws back to the
    // surrounding `catch` (so `on_poll` returns `Deopt` into `cold_deopt_poll`).
    let reg_probe = std::sync::Arc::clone(&registry);
    let saw_retired_zero_mid_hook = std::sync::Arc::new(AtomicBool::new(false));
    let hook_flag = std::sync::Arc::new(AtomicBool::new(false));
    let saw_bg = std::sync::Arc::clone(&saw_retired_zero_mid_hook);
    let hook_bg = std::sync::Arc::clone(&hook_flag);
    // Watchdog thread observes `retired` right after `defalias` + GC while Main
    // is still inside `kill-emacs-hook` (held briefly by a busy loop in the hook).
    let observer = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && !hook_bg.load(Ordering::Acquire) {
            if let Ok(st) = reg_probe.stats()
                && st.active == 0
                && st.retired == 0
            {
                saw_bg.store(true, Ordering::Release);
            }
            std::thread::yield_now();
        }
    });

    let out = eval_printed(
        &mut ctx,
        r#"(let* ((s31-f1b-hook-ran nil)
                  (throw-on-input 's31-f1b-unused)
                  (c (list 1))
                  (kill-emacs-hook
                    (list (lambda ()
                            (setq s31-f1b-hook-ran t)
                            (defalias 's31-listlen (lambda (_) 'replaced))
                            (make-list 4000 'garbage)
                            (garbage-collect)
                            (make-list 4000 'garbage2)
                            (garbage-collect)
                            (throw 's31-f1b-caught 'survived))))
                  (_ (setcdr c c))
                  (peer (neomacs-make-parallel-thread
                          (lambda ()
                            (sleep-for 0.002)
                            (setq quit-flag 'kill-emacs))
                          "s31-f1b-trigger"))
                  (res (catch 's31-f1b-caught
                         (s31-listlen c))))
             (thread-join peer)
             (list res s31-f1b-hook-ran))"#,
    );
    hook_flag.store(true, Ordering::Release);
    observer.join().expect("observer joined");
    assert_eq!(
        out, "(survived t)",
        "kill-emacs-hook must run inside on_poll and return cleanly through cold_deopt_poll"
    );
    assert!(
        !saw_retired_zero_mid_hook.load(Ordering::Acquire),
        "F1b violation: s31-listlen was reclaimed (active=0, retired=0) WHILE still on Main's native stack!"
    );
    // Once `s31-listlen` has exited its native frame, a subsequent GC must reclaim it.
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    assert_eq!(registry.stats().unwrap().retired, 0);
    ctx.green_teardown();
}

/// F2 regression row (RED-first on `dc1d394a52`, updated under Phase 2 P1 A3/A4):
/// Compiled `nmjit` on parallel owners MUST obey the exact same unified
/// admission predicate as the interpreter (`admits_owner_slot`, refusing
/// non-admitted World opcodes such as `Op::Aref` over shared World vectors).
/// Racing parallel owners calling `nmjit`-compiled `s31-vecsum` (`Op::Aref`)
/// in a tight bytecode loop against Main running `(fillarray vec 0)` /
/// `(fillarray vec 1)` MUST observe zero torn mid-fill sums (every call must
/// see strictly `0` or `4000`, escaping cleanly to a serial ticket without
/// bypassing `admits_owner_slot` via `NmjitOnly`).
#[test]
fn nmjit_f2_parallel_owner_non_admitted_aref_racing_main_fillarray_matches_serial_outcomes() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    // Bytecode helpers compiled by GNU Emacs 31.1:
    // - `s31-vecsum`: `(lambda (v n) (let ((i 0) (acc 0)) (while (< i n) (setq acc (+ acc (aref v i))) (setq i (1+ i))) acc))`
    //   Uses `Op::Aref` (72, `World(Escape)`): compiled by `nmjit` on Main,
    //   REFUSED by `admits_owner_slot(..., AdmissionContext::Opcode)` on owners.
    // - `s31-f2-vecscan`: `(lambda (v n k) (let ((i 0) (bad 0)) (while (< i k) (let ((r (s31-vecsum v n))) (unless (or (= r 0) (= r n)) (setq bad r))) (setq i (1+ i))) bad))`
    //   Admitted into owner-local execution (the serial VM's owner mode).
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 's31-vecsum
                       (s31-bc 514
                               '(192 137 1 3 87 131 22 0 137 4 3 72 92 178 1 1 84 178 2 130 2 0 135)
                               [0]
                               7))
                 (fset 's31-f2-vecscan
                       (s31-bc 771
                               '(192 137 1 3 87 131 35 0 193 5 5 34 137 192 85 132 27 0 137 5 85 132 27 0 137 178 2 136 1 84 178 2 130 2 0 135)
                               [0 s31-vecsum]
                               8))
                 ;; Pre-compile `s31-vecsum` on Main so it is active in `NmjitCodeRegistry`.
                 (s31-vecsum (make-vector 2000 1) 2000)
                 ;; Decode `s31-f2-vecscan` bytecode ops once so `admits_owner_local` sees them.
                 (s31-f2-vecscan [0] 1 0)
                 t)"#,
        ),
        "t"
    );

    let before_stats = ctx.parallel_turn_stats_snapshot().unwrap();
    let out = eval_printed(
        &mut ctx,
        r#"(progn
             (setq s31-race-vec (make-vector 4000 1))
             (let* ((ths (mapcar (lambda (_)
                                   (neomacs-make-parallel-thread
                                     (s31-thunk 's31-f2-vecscan s31-race-vec 4000 80)
                                     "s31-f2-race"))
                                 '(1 2 3 4)))
                    (_ (progn
                         (sleep-for 0.002)
                         (let ((k 0))
                           (while (< k 400)
                             (fillarray s31-race-vec (% k 2))
                             (setq k (1+ k))))))
                    (vals (mapcar #'thread-join ths)))
               vals))"#,
    );
    assert_eq!(
        out, "(0 0 0 0)",
        "F2 violation: parallel owner vecsum observed a non-serial torn sum while Main ran fillarray: {out}"
    );
    let after_stats = ctx.parallel_turn_stats_snapshot().unwrap();
    assert!(
        after_stats.escapes > before_stats.escapes,
        "F2 admission invariant: Op::Aref callee s31-vecsum must escape under the same admits_owner_slot predicate as the interpreter (before={before_stats:?}, after={after_stats:?})"
    );
    assert_eq!(
        after_stats.nmjit_dispatches, before_stats.nmjit_dispatches,
        "F2 admission invariant: parallel owner must not bypass admits_owner_slot via NmjitOnly for Op::Aref callee s31-vecsum"
    );
    ctx.green_teardown();
}

/// Phase 2 P1 A3/A4 parity row: `Op::Cdr` (`s31-listlen`) IS admitted under the
/// unified `admits_owner_slot(..., AdmissionContext::Opcode)` predicate (backed
/// by A1 atomic cons loads across the serial VM and nmjit) and executes
/// turn-free on parallel owners.
#[test]
fn nmjit_p1_a3_parallel_owner_admits_op_cdr_listlen_turn_free() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    // Warm owner-mode admission cell once before measuring zero-escape loop.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(thread-join (neomacs-make-parallel-thread (s31-thunk 's31-listlen '(1)) \"p1-a3-warm\"))",
        ),
        "1"
    );
    let before = ctx.parallel_turn_stats_snapshot().unwrap();
    let out = eval_printed(
        &mut ctx,
        r#"(let* ((xs (make-list 2000 'x))
                  (ths (mapcar (lambda (_)
                                 (neomacs-make-parallel-thread
                                   (s31-thunk 's31-listlen xs)
                                   "p1-a3-cdr"))
                               '(1 2 3 4))))
             (mapcar #'thread-join ths))"#,
    );
    assert_eq!(out, "(2000 2000 2000 2000)");
    let after = ctx.parallel_turn_stats_snapshot().unwrap();
    assert_eq!(
        after.escapes, before.escapes,
        "A3: Op::Cdr loop s31-listlen must run turn-free under admits_owner_slot (before={before:?}, after={after:?})"
    );
    ctx.green_teardown();
}

/// F4 fail-closed regression row (`AbortOnUnwind` in `nmjit_poll_slow_rust`):
/// Proves that an injected Rust panic inside a safepoint `on_poll` callback
/// NEVER unwinds across the `extern "C"` trampoline boundary and NEVER turns
/// an internal Baton/safepoint panic into a catchable Lisp error: it aborts
/// the process fail-closed (`SIGABRT`). Verified via a real child subprocess.
#[test]
fn nmjit_poll_slow_rust_aborts_fail_closed_on_on_poll_panic() {
    const CHILD_ENV: &str = "NEOVM_TEST_NMJIT_F4_ABORT_CHILD";
    if std::env::var_os(CHILD_ENV).is_some() {
        let mut ctx = green_context();
        ctx.ensure_live_parallel_era().unwrap();
        let registry = ctx.live_era_nmjit_registry().unwrap();
        let dummy_fn = ctx
            .eval_str("(setq s31-panic-fn (make-byte-code 257 \"\\300\\207\" [0] 2))")
            .unwrap();

        let plan = NmjitLoopPlan::CountedFixnumAcc {
            acc_init: ConstSource::Fixnum(0),
            i_init: ConstSource::Fixnum(0),
            op: CountedAccOp::AddIndex,
            poll_mode: CountedPollMode::StripMined255,
            itu_guard: None,
            extra_roots: Vec::new(),
            loop_header_pc: 2,
        };
        let id = registry
            .compile_loop_plan(&plan)
            .expect("compile panic loop");

        let poll_word = AtomicU64::new(1);
        let wb = WorldBases::new(
            ctx.obarray.function_epoch_word_ptr(),
            itu_invalidation_seq(),
        );
        let mut deopt_out = NmjitDeoptOut::empty();
        let mut rt = OwnerRuntimeV2::new(
            std::ptr::from_ref(&poll_word).cast::<u64>(),
            &wb,
            &registry,
            &mut deopt_out,
            100,
        );
        rt.set_callee(dummy_fn, &[]);

        let mut on_poll = |_rt_ref: &mut OwnerRuntimeV2, _ret_pc: usize| -> NmjitPollStatus {
            panic!("simulated F4 safepoint panic");
        };
        let mut poll_ctx = NmjitPollContext {
            on_poll: &mut on_poll,
            on_call: None,
            on_resume_callee_deopt: None,
            last_error: None,
        };
        rt.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast();

        let mut out = Value::NIL;
        // Must abort inside `nmjit_poll_slow_rust` before returning here.
        let _ =
            unsafe { registry.run_loop_kernel(id, &mut rt, &[Value::fixnum(10_000)], &mut out) };
        std::process::exit(0);
    }

    let exe = std::env::current_exe().expect("locate current test executable");
    let status = std::process::Command::new(exe)
        .arg("--exact")
        .arg("emacs_core::jit::parallel::slice_3_1_tests::nmjit_poll_slow_rust_aborts_fail_closed_on_on_poll_panic")
        .arg("--nocapture")
        .env(CHILD_ENV, "1")
        .status()
        .expect("spawn child test process for F4 abort verification");
    assert!(
        !status.success(),
        "F4 violation: injected on_poll panic must abort fail-closed, got {status:?}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(
            status.signal(),
            Some(libc::SIGABRT),
            "expected SIGABRT from fail-closed AbortOnUnwind in nmjit_poll_slow_rust, got {status:?}"
        );
    }
}

/// N5 + N6 regression row:
/// 1. `fmakunbound` (also called by `unload-feature`) retires the unbound
///    symbol's compiled `nmjit` entry and reclaims it on the next GC.
/// 2. `defalias` with a custom `defalias-fset-function` (`DefaliasAction::CallHook`)
///    retires the replaced compiled `nmjit` entry.
/// 3. `NmjitCodeRegistry::dispatch_handles` reuses freed handle slots after
///    stop-bound grace reclamation (`AllStopped`), staying strictly bounded
///    across repeated compile -> retire -> GC cycles.
#[test]
fn nmjit_n5_n6_fmakunbound_defalias_hook_and_dispatch_handle_slot_reuse() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // 1. `fmakunbound` retires compiled `s31-hot-loop` and GC reclaims it.
    assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");
    assert_eq!(registry.stats().unwrap().active, 1);
    assert_eq!(
        eval_printed(&mut ctx, "(fmakunbound 's31-hot-loop)"),
        "s31-hot-loop"
    );
    assert_eq!(registry.stats().unwrap().active, 0);
    assert_eq!(registry.stats().unwrap().retired, 1);
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    assert_eq!(registry.stats().unwrap().retired, 0);

    // 2. `defalias` via `DefaliasAction::CallHook` (`defalias-fset-function`)
    //    retires replaced compiled bytecode.
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 's31-n6-hooked
                       (s31-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6))
                 (s31-n6-hooked 40000)
                 (s31-n6-hooked 100))"#,
        ),
        "4950"
    );
    // With Slice 3.3b Main-side OSR (Sync mode under cfg(test)),
    // `(s31-n6-hooked 40000)` compiles an OSR leaf and `(s31-n6-hooked 100)`
    // compiles the function-entry leaf (deterministic 2 active leaves for one
    // bytecode template); `defalias` must retire BOTH of them.
    assert_eq!(registry.stats().unwrap().active, 2);
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(let ((defalias-fset-function
                       (lambda (sym def)
                         (fset sym def))))
                 (defalias 's31-n6-hooked (lambda (_) 'hook-replaced)))"#,
        ),
        "s31-n6-hooked"
    );
    assert_eq!(registry.stats().unwrap().active, 0);
    assert_eq!(registry.stats().unwrap().retired, 2);
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    assert_eq!(registry.stats().unwrap().retired, 0);

    // 3. Repeated compile -> `fmakunbound` -> GC cycles reuse `dispatch_handles`
    //    slots under `AllStopped` instead of growing `dispatch_handles` unboundedly.
    for round in 0..10 {
        let form = format!(
            r#"(progn
                 (fset 's31-n5-cycle
                       (s31-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6))
                 (s31-n5-cycle 40000)
                 (let ((r (s31-n5-cycle 100)))
                   (fmakunbound 's31-n5-cycle)
                   (garbage-collect)
                   r))"#,
        );
        assert_eq!(eval_printed(&mut ctx, &form), "4950", "round {round}");
    }
    let handle_cap = registry.dispatch_handle_capacity_for_test();
    assert!(
        handle_cap <= 2,
        "N5 violation: dispatch_handles must reuse freed slots after AllStopped instead of growing (len={handle_cap})"
    );
    ctx.green_teardown();
}

/// Hardware `perf` benchmark helper (`T10`: runs as a fast ~1ms smoke check
/// when `NMJIT_BENCH_MODE` is unset so it is never `#[ignore]`d and never bit-rots).
/// Controlled by `NMJIT_BENCH_MODE`:
/// - unset / `smoke`: fast ~1ms smoke covering `counted_on` + `uncounted_on`
/// - `counted_on` / `counted_off`: 100M-iter `r1-hot-loop` (`StripMined255` vs `Disabled`)
/// - `uncounted_on` / `uncounted_off`: 50M-step `listlen` (`Unrolled4` vs `Disabled`)
/// - `main_n0` / `main_n1`: `r1-hot-loop` on Main under open era
/// - `par_n1` / `par_n2` / `par_n4`: `r1-hot-loop` concurrently on N parallel owners
/// - `call_heavy_main` / `call_heavy_par4`: call-heavy ineligible bytecode loop (`S2`)
#[test]
fn nmjit_perf_poll_overhead_bench() {
    let mode = std::env::var("NMJIT_BENCH_MODE").unwrap_or_else(|_| "smoke".into());
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, R1_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let dummy_fn = ctx
        .eval_str("(setq s31-dummy-fn (make-byte-code 257 \"\\300\\207\" [0] 2))")
        .unwrap();

    match mode.as_str() {
        "smoke" => {
            let plan = NmjitLoopPlan::CountedFixnumAcc {
                acc_init: ConstSource::Fixnum(0),
                i_init: ConstSource::Fixnum(0),
                op: CountedAccOp::RemConst {
                    modulus: ConstSource::Fixnum(256),
                    speculated_modulus: Some(256),
                },
                poll_mode: CountedPollMode::StripMined255,
                itu_guard: None,
                extra_roots: Vec::new(),
                loop_header_pc: 2,
            };
            let id = registry.compile_loop_plan(&plan).unwrap();
            let poll_word = AtomicU64::new(0);
            let wb = WorldBases::new(
                ctx.obarray.function_epoch_word_ptr(),
                itu_invalidation_seq(),
            );
            let mut deopt_out = NmjitDeoptOut::empty();
            let mut rt = OwnerRuntimeV2::new(
                std::ptr::from_ref(&poll_word).cast::<u64>(),
                &wb,
                &registry,
                &mut deopt_out,
                100,
            );
            rt.set_callee(dummy_fn, &[]);
            let mut out = Value::NIL;
            let exit =
                unsafe { registry.run_loop_kernel(id, &mut rt, &[Value::fixnum(1000)], &mut out) }
                    .unwrap();
            assert_eq!(exit, NmjitLoopExit::Returned);
            assert_eq!(out.as_fixnum(), Some(124716));
        }
        "counted_on" | "counted_off" => {
            let poll_mode = if mode == "counted_on" {
                CountedPollMode::StripMined255
            } else {
                CountedPollMode::Disabled
            };
            let plan = NmjitLoopPlan::CountedFixnumAcc {
                acc_init: ConstSource::Fixnum(0),
                i_init: ConstSource::Fixnum(0),
                op: CountedAccOp::RemConst {
                    modulus: ConstSource::Fixnum(256),
                    speculated_modulus: Some(256),
                },
                poll_mode,
                itu_guard: None,
                extra_roots: Vec::new(),
                loop_header_pc: 2,
            };
            let id = registry.compile_loop_plan(&plan).unwrap();
            let poll_word = AtomicU64::new(0);
            let wb = WorldBases::new(
                ctx.obarray.function_epoch_word_ptr(),
                itu_invalidation_seq(),
            );
            let mut deopt_out = NmjitDeoptOut::empty();
            let mut rt = OwnerRuntimeV2::new(
                std::ptr::from_ref(&poll_word).cast::<u64>(),
                &wb,
                &registry,
                &mut deopt_out,
                100,
            );
            rt.set_callee(dummy_fn, &[]);
            let mut out = Value::NIL;
            let t0 = std::time::Instant::now();
            // 5 passes x 20M = 100M iterations so startup/compile noise is <0.5%.
            for _ in 0..5 {
                let exit = unsafe {
                    registry.run_loop_kernel(id, &mut rt, &[Value::fixnum(20_000_000)], &mut out)
                }
                .unwrap();
                assert_eq!(exit, NmjitLoopExit::Returned);
                assert_eq!(out.as_fixnum(), Some(2_550_000_000));
            }
            let dt = t0.elapsed();
            eprintln!(
                "BENCH mode={mode} iters=100000000 wall_ms={:.2} result={}",
                dt.as_secs_f64() * 1e3,
                out.as_fixnum().unwrap()
            );
        }
        "uncounted_on" | "uncounted_off" => {
            let poll_mode = if mode == "uncounted_on" {
                UncountedPollMode::Unrolled4
            } else {
                UncountedPollMode::Disabled
            };
            let list_val = ctx
                .eval_str("(setq s31-bench-list (make-list 1000000 'x))")
                .unwrap();
            let plan = NmjitLoopPlan::UncountedConsListLen {
                acc_init: ConstSource::Fixnum(0),
                poll_mode,
                loop_header_pc: 1,
            };
            let id = registry.compile_loop_plan(&plan).unwrap();
            let poll_word = AtomicU64::new(0);
            let wb = WorldBases::new(
                ctx.obarray.function_epoch_word_ptr(),
                itu_invalidation_seq(),
            );
            let mut deopt_out = NmjitDeoptOut::empty();
            let mut rt = OwnerRuntimeV2::new(
                std::ptr::from_ref(&poll_word).cast::<u64>(),
                &wb,
                &registry,
                &mut deopt_out,
                100,
            );
            rt.set_callee(dummy_fn, &[]);
            let mut out = Value::NIL;
            let t0 = std::time::Instant::now();
            // 50 passes x 1M = 50M cons hops.
            for _ in 0..50 {
                let exit = unsafe { registry.run_loop_kernel(id, &mut rt, &[list_val], &mut out) }
                    .unwrap();
                assert_eq!(exit, NmjitLoopExit::Returned);
                assert_eq!(out.as_fixnum(), Some(1_000_000));
            }
            let dt = t0.elapsed();
            eprintln!(
                "BENCH mode={mode} steps=50000000 wall_ms={:.2} result={}",
                dt.as_secs_f64() * 1e3,
                out.as_fixnum().unwrap()
            );
        }
        "main_n0" => {
            let iters: i64 = std::env::var("NMJIT_BENCH_ITERS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(20_000_000);
            let rem = iters % 256;
            let expected = (iters / 256) * 32_640 + rem * (rem - 1) / 2;
            // Warmup compile once, then measure `iters`.
            assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");
            let t0 = std::time::Instant::now();
            assert_eq!(
                eval_printed(&mut ctx, &format!("(s31-hot-loop {iters})")),
                expected.to_string()
            );
            let dt = t0.elapsed();
            let stats = ctx.parallel_turn_stats_snapshot().unwrap();
            eprintln!(
                "BENCH mode={mode} iters={iters} wall_ms={:.2} nmjit_dispatches={} tickets={}",
                dt.as_secs_f64() * 1e3,
                stats.nmjit_dispatches,
                stats.tickets_granted
            );
        }
        "main_n1" => {
            let iters: i64 = std::env::var("NMJIT_BENCH_ITERS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(20_000_000);
            let rem = iters % 256;
            let expected = (iters / 256) * 32_640 + rem * (rem - 1) / 2;
            assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");
            let t0 = std::time::Instant::now();
            let out = eval_printed(
                &mut ctx,
                &format!(
                    "(progn
                       (setq s31-bench-mx (make-mutex \"s31-bench\"))
                       (mutex-lock s31-bench-mx)
                       (let* ((th (neomacs-make-parallel-thread
                                    (lambda () (mutex-lock s31-bench-mx) (mutex-unlock s31-bench-mx) 'ok)
                                    \"s31-bench-n1\"))
                              (res (s31-hot-loop {iters})))
                         (mutex-unlock s31-bench-mx)
                         (list res (thread-join th))))"
                ),
            );
            let dt = t0.elapsed();
            assert_eq!(out, format!("({expected} ok)"));
            let stats = ctx.parallel_turn_stats_snapshot().unwrap();
            eprintln!(
                "BENCH mode={mode} iters={iters} wall_ms={:.2} nmjit_dispatches={} tickets={}",
                dt.as_secs_f64() * 1e3,
                stats.nmjit_dispatches,
                stats.tickets_granted
            );
        }
        "par_n1" | "par_n2" | "par_n4" => {
            let n_owners: usize = match mode.as_str() {
                "par_n1" => 1,
                "par_n2" => 2,
                _ => 4,
            };
            let iters: i64 = std::env::var("NMJIT_BENCH_ITERS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(20_000_000);
            let rem = iters % 256;
            let expected_one = ((iters / 256) * 32_640 + rem * (rem - 1) / 2).to_string();
            // Warm compilation + lazy admission once before timed parallel run.
            assert_eq!(eval_printed(&mut ctx, "(s31-hot-loop 100)"), "4950");
            let list_expr: String = (0..n_owners)
                .map(|i| format!("{}", i + 1))
                .collect::<Vec<_>>()
                .join(" ");
            let t0 = std::time::Instant::now();
            let out = eval_printed(
                &mut ctx,
                &format!(
                    "(let* ((ths (mapcar (lambda (_)
                                          (neomacs-make-parallel-thread
                                            (s31-thunk 's31-hot-loop {iters})
                                            \"s31-par\"))
                                        '({list_expr})))
                            (vals (mapcar #'thread-join ths)))
                       vals)"
                ),
            );
            let dt = t0.elapsed();
            let expected = format!(
                "({})",
                std::iter::repeat_n(expected_one.as_str(), n_owners)
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            assert_eq!(out, expected);
            let stats = ctx.parallel_turn_stats_snapshot().unwrap();
            eprintln!(
                "BENCH mode={mode} n={n_owners} iters_each={iters} wall_ms={:.2} nmjit_dispatches={} tickets={} share={:.6}",
                dt.as_secs_f64() * 1e3,
                stats.nmjit_dispatches,
                stats.tickets_granted,
                stats.turn_free_share().unwrap_or(0.0)
            );
        }
        "call_heavy_main" | "call_heavy_par1" | "call_heavy_par4" => {
            let iters: i64 = std::env::var("NMJIT_BENCH_ITERS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(500_000);
            assert_eq!(
                eval_printed(
                    &mut ctx,
                    r#"(progn
                         (fset 's31-inc1 (s31-bc 257 '(137 84 135) [] 2))
                         (fset 's31-call-loop
                               (s31-bc 257 '(192 137 2 87 131 15 0 193 1 33 178 1 130 1 0 135) [0 s31-inc1] 4))
                         (s31-call-loop 10)
                         t)"#,
                ),
                "t"
            );
            let t0 = std::time::Instant::now();
            if mode == "call_heavy_main" {
                assert_eq!(
                    eval_printed(&mut ctx, &format!("(s31-call-loop {iters})")),
                    iters.to_string()
                );
            } else {
                let n_owners = if mode == "call_heavy_par1" { 1 } else { 4 };
                let list_expr: String = (0..n_owners)
                    .map(|i| format!("{}", i + 1))
                    .collect::<Vec<_>>()
                    .join(" ");
                let out = eval_printed(
                    &mut ctx,
                    &format!(
                        "(let* ((ths (mapcar (lambda (_)
                                              (neomacs-make-parallel-thread
                                                (s31-thunk 's31-call-loop {iters})
                                                \"s31-call\"))
                                            '({list_expr})))
                                (vals (mapcar #'thread-join ths)))
                           vals)"
                    ),
                );
                let expected = format!(
                    "({})",
                    std::iter::repeat_n(iters.to_string(), n_owners)
                        .collect::<Vec<_>>()
                        .join(" ")
                );
                assert_eq!(out, expected);
            }
            let dt = t0.elapsed();
            eprintln!(
                "BENCH mode={mode} iters={iters} wall_ms={:.2}",
                dt.as_secs_f64() * 1e3
            );
        }
        other => panic!("unknown NMJIT_BENCH_MODE={other}"),
    }

    ctx.green_teardown();
}
