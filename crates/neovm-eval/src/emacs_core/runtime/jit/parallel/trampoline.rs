//! Cranelift `0.134.3`-compiled `CallConv::PreserveAll` safepoint trampoline
//! (`JIT-MODERN-r1` Q3).
//!
//! Zero hand-written assembly and zero nightly Rust ABI: Cranelift compiles a
//! single per-process trampoline with `CallConv::PreserveAll` that saves all
//! caller-saved GPRs and SIMD/FP registers (XMM on `x86_64`, 128-bit `q0..q31`
//! on `aarch64`), captures `(caller_fp, caller_ret_pc)`, invokes
//! [`nmjit_poll_slow_rust`] via the platform C ABI using an ordinary `call`
//! (never `try_call`, per `cranelift-codegen/src/isa/aarch64/abi.rs:1194-1199`),
//! restores every register, and returns the `i64` poll status.
//!
//! Because `preserve_frame_pointers = true`, Cranelift emits a standard
//! `%rbp`/`x29` frame link and exact `CompiledCode::create_unwind_info` CFI
//! metadata (`PushFrameRegs`, `DefineNewFrame`, `SaveReg`). Note (`T6`):
//! Slice 3.1 emits and validates Cranelift's CFI unwind metadata; runtime
//! `.eh_frame` registration (`__register_frame`) for live stack unwinding
//! through JIT frames lands in Slice 3.2.

use std::sync::OnceLock;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData, Signature, types};
use cranelift_codegen::isa::{CallConv, unwind::UnwindInfo};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module, default_libcall_names};

use super::ParallelCompileError;
use super::runtime_v2::{
    NativeAnchorScope, NativeFrameAnchor, NmjitPollContext, NmjitPollStatus, OwnerRuntimeV2,
    assert_not_in_nmjit_leaf_call,
};

/// Fail-closed RAII guard matching `live_admission::AbortOnUnwind` (`F4`):
/// guarantees any unexpected Rust panic inside `nmjit_poll_slow_rust` aborts
/// the process cleanly BEFORE unwinding across the `extern "C"` trampoline
/// boundary (never translating a broken Baton/safepoint invariant into a Lisp
/// error).
struct AbortOnUnwind(&'static str);

impl AbortOnUnwind {
    #[inline]
    fn arm(step: &'static str) -> Self {
        Self(step)
    }

    #[inline]
    fn disarm(self) {
        std::mem::forget(self);
    }
}

impl Drop for AbortOnUnwind {
    fn drop(&mut self) {
        tracing::error!(
            step = self.0,
            "nmjit safepoint poll panicked across extern \"C\" trampoline; aborting fail-closed"
        );
        std::process::abort();
    }
}

/// Rust slow-path entry invoked by the Cranelift-compiled `PreserveAll`
/// trampoline.
///
/// # Safety
///
/// `rt` must point to a live, properly aligned [`OwnerRuntimeV2`] for the
/// currently executing owner thread, and `(caller_sp, caller_fp, caller_ret_pc)`
/// must describe the suspended compiled frame immediately above the trampoline.
pub(crate) unsafe extern "C" fn nmjit_poll_slow_rust(
    rt: *mut OwnerRuntimeV2,
    caller_sp: usize,
    caller_fp: usize,
    caller_ret_pc: usize,
) {
    if rt.is_null() {
        return;
    }
    // Fail-closed no-unwind boundary (`F4`): a Rust panic mid `green_yield`
    // Baton handoff or mid `maybe_quit` leaves runtime invariants indeterminate
    // and MUST abort rather than unwinding across `extern "C"` or surfacing as
    // a catchable Lisp error. `AbortOnUnwind` + `catch_unwind` guarantees an
    // immediate fail-closed `abort()` even if a panic payload itself drops.
    let abort_guard = AbortOnUnwind::arm("nmjit_poll_slow_rust");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_not_in_nmjit_leaf_call("nmjit_poll_slow_rust");
        // SAFETY: caller (the Cranelift-compiled trampoline) forwarded the live
        // pinned `rt` pointer from the active compiled activation.
        let rt_ref = unsafe { &mut *rt };
        let anchor = NativeFrameAnchor {
            prev: rt_ref.last_anchor(),
            fp: caller_fp,
            ret_pc: caller_ret_pc,
            sp: caller_sp,
        };
        // SAFETY: `anchor` stays pinned on this stack frame for the entire duration
        // of `_scope`, and `anchor.prev` is the previous head of `last_native_frame`.
        let _scope = unsafe { NativeAnchorScope::push(rt_ref, &anchor) };

        let poll_ctx_ptr = rt_ref.poll_ctx.cast::<NmjitPollContext<'_>>();
        let status = if poll_ctx_ptr.is_null() {
            NmjitPollStatus::Continue
        } else {
            // SAFETY: `rt_ref.poll_ctx` borrows the active `NmjitPollContext` installed
            // by the Rust caller for the duration of this native invocation.
            let poll_ctx = unsafe { &mut *poll_ctx_ptr };
            (poll_ctx.on_poll)(rt_ref, caller_ret_pc)
        };
        rt_ref.last_poll_status = status as i64;
    }));
    match outcome {
        Ok(()) => abort_guard.disarm(),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                *s
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.as_str()
            } else {
                "panic inside nmjit safepoint poll"
            };
            tracing::error!(
                panic = msg,
                "nmjit_poll_slow_rust caught panic at extern \"C\" boundary; aborting fail-closed"
            );
            drop(abort_guard);
        }
    }
}

/// Process-wide Cranelift-compiled `CallConv::PreserveAll` safepoint trampoline.
///
/// The underlying `JITModule` is leaked for `'static` process lifetime so the
/// trampoline address is immutable and valid across every era and thread.
pub(crate) struct PreserveAllTrampoline {
    addr: usize,
    code_len: usize,
    unwind_info: Option<UnwindInfo>,
    #[cfg(test)]
    disasm_ir: String,
}

static_assertions::assert_impl_all!(PreserveAllTrampoline: Send, Sync);

impl PreserveAllTrampoline {
    /// Finalized entry address of `nmjit_poll_trampoline` (callable from
    /// Cranelift code with `CallConv::PreserveAll` taking `(rt: I64, sp: I64) -> I64`).
    #[inline(always)]
    pub(crate) fn addr(&self) -> usize {
        self.addr
    }

    /// Compiled machine-code length in bytes.
    #[inline(always)]
    pub(crate) fn code_len(&self) -> usize {
        self.code_len
    }

    /// Unwind CFI metadata emitted by Cranelift `CompiledCode::create_unwind_info`.
    #[inline]
    pub(crate) fn unwind_info(&self) -> Option<&UnwindInfo> {
        self.unwind_info.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn ir_text(&self) -> &str {
        &self.disasm_ir
    }

    fn build() -> Result<Self, String> {
        let mut flag_builder = settings::builder();
        flag_builder
            .set("opt_level", "speed")
            .map_err(|e| e.to_string())?;
        flag_builder
            .set("preserve_frame_pointers", "true")
            .map_err(|e| e.to_string())?;
        let isa_builder = cranelift_native::builder().map_err(|e| e.to_string())?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| e.to_string())?;
        let c_conv = isa.default_call_conv();

        let mut jit_builder = JITBuilder::with_isa(isa.clone(), default_libcall_names());
        jit_builder.symbol("nmjit_poll_slow_rust", nmjit_poll_slow_rust as *const u8);
        let mut module = JITModule::new(jit_builder);

        let ptr_ty = module.target_config().pointer_type();
        if ptr_ty != types::I64 {
            return Err("nmjit PreserveAll trampoline requires 64-bit pointer width".into());
        }

        // Import Rust C-ABI slow path:
        //   extern "C" fn(rt: I64, caller_sp: I64, caller_fp: I64, caller_ret_pc: I64)
        let mut slow_sig = Signature::new(c_conv);
        slow_sig.params.push(AbiParam::new(types::I64));
        slow_sig.params.push(AbiParam::new(types::I64));
        slow_sig.params.push(AbiParam::new(types::I64));
        slow_sig.params.push(AbiParam::new(types::I64));
        let slow_id = module
            .declare_function("nmjit_poll_slow_rust", Linkage::Import, &slow_sig)
            .map_err(|e| e.to_string())?;

        // Export PreserveAll trampoline (void return per Cranelift PreserveAll ABI;
        // status is written to `OwnerRuntimeV2::last_poll_status`):
        //   PreserveAll fn(rt: I64, caller_sp: I64)
        let mut tramp_sig = Signature::new(CallConv::PreserveAll);
        tramp_sig.params.push(AbiParam::new(types::I64));
        tramp_sig.params.push(AbiParam::new(types::I64));
        let tramp_id = module
            .declare_function("nmjit_poll_trampoline", Linkage::Local, &tramp_sig)
            .map_err(|e| e.to_string())?;

        let mut context = module.make_context();
        context.func.signature = tramp_sig;
        let slow_ref = module.declare_func_in_func(slow_id, &mut context.func);

        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut b = FunctionBuilder::new(&mut context.func, &mut fb_ctx);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            b.seal_block(entry);

            let rt = b.block_params(entry)[0];
            let caller_sp = b.block_params(entry)[1];

            // Capture caller FP (`*(my_fp + 0)`) and caller return PC (`lr` /
            // `*(my_fp + 8)`). With `preserve_frame_pointers = true`, both
            // x86_64 and aarch64 maintain a standard frame-pointer chain.
            let my_fp = b.ins().get_frame_pointer(ptr_ty);
            let fp_zero = b.ins().icmp_imm(IntCC::Equal, my_fp, 0);
            let zero = b.ins().iconst(ptr_ty, 0);
            let load_block = b.create_block();
            let call_block = b.create_block();
            b.append_block_param(call_block, ptr_ty);
            b.ins()
                .brif(fp_zero, call_block, &[zero.into()], load_block, &[]);

            b.switch_to_block(load_block);
            b.seal_block(load_block);
            let caller_fp = b.ins().load(ptr_ty, MemFlagsData::trusted(), my_fp, 0);
            b.ins().jump(call_block, &[caller_fp.into()]);

            b.switch_to_block(call_block);
            b.seal_block(call_block);
            let caller_fp_val = b.block_params(call_block)[0];
            let caller_ret_pc = b.ins().get_return_address(ptr_ty);

            // Ordinary `call` (NEVER `try_call`, per aarch64/abi.rs:1194-1199).
            let _call = b
                .ins()
                .call(slow_ref, &[rt, caller_sp, caller_fp_val, caller_ret_pc]);
            b.ins().return_(&[]);
            b.finalize(module.target_config());
        }

        #[cfg(test)]
        let disasm_ir = context.func.display().to_string();

        if let Err(verr) = cranelift_codegen::verify_function(&context.func, isa.as_ref()) {
            return Err(format!("trampoline verifier error: {verr}"));
        }
        module
            .define_function(tramp_id, &mut context)
            .map_err(|e| format!("{e:?}"))?;
        let compiled = context
            .compiled_code()
            .ok_or_else(|| "missing compiled code for nmjit_poll_trampoline".to_string())?;
        let code_len = compiled.code_buffer().len();
        let unwind_info = compiled
            .create_unwind_info(isa.as_ref())
            .map_err(|e| e.to_string())?;
        module.clear_context(&mut context);
        module.finalize_definitions().map_err(|e| e.to_string())?;
        let addr = module.get_finalized_function(tramp_id) as usize;

        // Keep executable memory mapped for the lifetime of the process.
        std::mem::forget(module);

        if std::env::var_os("NEOVM_JIT_PERF_MAP").is_some() {
            append_perf_map_entry(addr, code_len, "nmjit_poll_trampoline");
        }

        Ok(Self {
            addr,
            code_len,
            unwind_info,
            #[cfg(test)]
            disasm_ir,
        })
    }
}

/// Append one symbol range to `/tmp/perf-<pid>.map` for `perf record -g`
/// (`JIT-MODERN-r1` Q3). Best-effort diagnostic; ignores I/O failures.
pub(crate) fn append_perf_map_entry(addr: usize, len: usize, name: &str) {
    use std::io::Write;
    let path = format!("/tmp/perf-{}.map", std::process::id());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{addr:x} {len:x} {name}");
    }
}

static POLL_TRAMPOLINE: OnceLock<Result<PreserveAllTrampoline, String>> = OnceLock::new();

/// Access the process-wide Cranelift-compiled `CallConv::PreserveAll`
/// safepoint trampoline (`JIT-MODERN-r1` Q3).
pub(crate) fn poll_trampoline() -> Result<&'static PreserveAllTrampoline, ParallelCompileError> {
    POLL_TRAMPOLINE
        .get_or_init(PreserveAllTrampoline::build)
        .as_ref()
        .map_err(|msg| ParallelCompileError::Module(msg.clone()))
}
