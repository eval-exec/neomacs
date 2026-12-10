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
    NativeAnchorScope, NativeFrameAnchor, NmjitCallStatus, NmjitDeoptOut, NmjitPollContext,
    NmjitPollStatus, OwnerRuntimeV2, assert_not_in_nmjit_leaf_call,
};
use neovm_value::value::Value;

use crate::emacs_core::eval::AbortOnUnwind;

const NMJIT_TRAMPOLINE_ABORT_REASON: &str =
    "nmjit safepoint poll panicked across extern \"C\" trampoline; aborting fail-closed";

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
    let abort_guard = AbortOnUnwind::arm("nmjit_poll_slow_rust", NMJIT_TRAMPOLINE_ABORT_REASON);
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

        let status = if rt_ref.poll_ctx_is_main_fast != 0 {
            // SAFETY: `rt_ref` is Main's persistent `MainNmjitRuntimeBox` with
            // exclusive `*mut Context` and `MainNmjitFastState`.
            unsafe {
                crate::emacs_core::eval::Context::nmjit_main_fast_on_poll(rt_ref, caller_ret_pc)
            }
        } else {
            let poll_ctx_ptr = rt_ref.poll_ctx.cast::<NmjitPollContext<'_>>();
            if poll_ctx_ptr.is_null() {
                NmjitPollStatus::Continue
            } else {
                // SAFETY: `rt_ref.poll_ctx` borrows the active `NmjitPollContext` installed
                // by the Rust caller for the duration of this native invocation.
                let poll_ctx = unsafe { &mut *poll_ctx_ptr };
                (poll_ctx.on_poll)(rt_ref, caller_ret_pc)
            }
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

/// Rust transition entry invoked by [`call_general_trampoline`] for general
/// `Op::Call(n)` inside `nmjit` SSA frames (`Slice 3.2c`).
///
/// # Safety
/// `rt`, `args_ptr` (`nargs` words), and `out_result` must be live and aligned
/// for the active compiled frame; `(caller_sp, caller_fp, caller_ret_pc)` must
/// describe the suspended compiled frame whose `UserStackMap` covers all live
/// heap roots.
pub(crate) unsafe extern "C" fn nmjit_call_general_rust(
    rt: *mut OwnerRuntimeV2,
    caller_sp: usize,
    caller_fp: usize,
    caller_ret_pc: usize,
    callee_bits: usize,
    args_ptr: *const usize,
    nargs: usize,
    out_result: *mut usize,
) -> i64 {
    if rt.is_null() || out_result.is_null() {
        return NmjitCallStatus::Error as i64;
    }
    let abort_guard = AbortOnUnwind::arm("nmjit_call_general_rust", NMJIT_TRAMPOLINE_ABORT_REASON);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_not_in_nmjit_leaf_call("nmjit_call_general_rust");
        // SAFETY: caller forwarded the live pinned `rt` pointer.
        let rt_ref = unsafe { &mut *rt };
        let anchor = NativeFrameAnchor {
            prev: rt_ref.last_anchor(),
            fp: caller_fp,
            ret_pc: caller_ret_pc,
            sp: caller_sp,
        };
        // SAFETY: `anchor` stays pinned on this stack frame for `_scope`.
        let _scope = unsafe { NativeAnchorScope::push(rt_ref, &anchor) };

        // SAFETY: `callee_bits` is a live tagged `Value` word from native code.
        let callee = unsafe { Value::from_bits(callee_bits) };
        if nargs > super::runtime_v2::MAX_NMJIT_CALL_ARGS {
            return NmjitCallStatus::Error as i64;
        }
        // Zero-copy view over caller's staged `call_args_slot` (8-byte aligned
        // `i64` words rooted in the caller's `UserStackMap`), eliminating a
        // 128-byte stack zero-init + `memcpy@PLT` on every general call.
        const _: () = assert!(
            std::mem::size_of::<Value>() == std::mem::size_of::<usize>()
                && std::mem::align_of::<Value>() == std::mem::align_of::<usize>()
        );
        let args: &[Value] = if nargs == 0 {
            &[]
        } else {
            if args_ptr.is_null() {
                return NmjitCallStatus::Error as i64;
            }
            // SAFETY: caller staged `nargs` valid `Value`-sized words at
            // 8-byte-aligned `args_ptr`, pinned on the caller's native frame
            // across this synchronous call.
            unsafe { std::slice::from_raw_parts(args_ptr.cast::<Value>(), nargs) }
        };
        let mut result_val = Value::NIL;
        let status = if rt_ref.poll_ctx_is_main_fast != 0 {
            // SAFETY: `rt_ref` is Main's persistent `MainNmjitRuntimeBox` with
            // exclusive `*mut Context` and `MainNmjitFastState`.
            unsafe {
                crate::emacs_core::eval::Context::nmjit_main_fast_on_call(
                    rt_ref,
                    caller_ret_pc,
                    callee,
                    args,
                    &mut result_val,
                )
            }
        } else {
            let poll_ctx_ptr = rt_ref.poll_ctx.cast::<NmjitPollContext<'_>>();
            if poll_ctx_ptr.is_null() {
                return NmjitCallStatus::Error as i64;
            }
            // SAFETY: `poll_ctx` borrows the active `NmjitPollContext`.
            let poll_ctx = unsafe { &mut *poll_ctx_ptr };
            let Some(on_call) = poll_ctx.on_call.as_deref_mut() else {
                return NmjitCallStatus::Error as i64;
            };
            on_call(rt_ref, caller_ret_pc, callee, args, &mut result_val)
        };
        // SAFETY: `out_result` points to a writable 8-byte slot in the caller frame.
        unsafe { *out_result = result_val.bits() };
        status as i64
    }));
    match outcome {
        Ok(status) => {
            abort_guard.disarm();
            status
        }
        Err(_) => {
            drop(abort_guard);
            NmjitCallStatus::Error as i64
        }
    }
}

/// Rust transition entry invoked by [`resume_callee_deopt_trampoline`] when a
/// direct-called `nmjit` leaf deopts mid-body (`deopt_id != 0`) after side
/// effects (`Slice 3.2c`).
///
/// # Safety
/// Same as [`nmjit_call_general_rust`], plus `deopt_out` must point to the
/// callee's populated [`NmjitDeoptOut`] buffer.
pub(crate) unsafe extern "C" fn nmjit_resume_callee_deopt_rust(
    rt: *mut OwnerRuntimeV2,
    caller_sp: usize,
    caller_fp: usize,
    caller_ret_pc: usize,
    slot_idx: usize,
    args_ptr: *const usize,
    nargs: usize,
    deopt_out: *const NmjitDeoptOut,
    out_result: *mut usize,
) -> i64 {
    if rt.is_null() || deopt_out.is_null() || out_result.is_null() {
        return NmjitCallStatus::Error as i64;
    }
    let abort_guard = AbortOnUnwind::arm(
        "nmjit_resume_callee_deopt_rust",
        NMJIT_TRAMPOLINE_ABORT_REASON,
    );
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_not_in_nmjit_leaf_call("nmjit_resume_callee_deopt_rust");
        // SAFETY: caller forwarded the live pinned `rt` pointer.
        let rt_ref = unsafe { &mut *rt };
        let anchor = NativeFrameAnchor {
            prev: rt_ref.last_anchor(),
            fp: caller_fp,
            ret_pc: caller_ret_pc,
            sp: caller_sp,
        };
        // SAFETY: `anchor` stays pinned on this stack frame for `_scope`.
        let _scope = unsafe { NativeAnchorScope::push(rt_ref, &anchor) };

        let mut staged = [Value::NIL; super::runtime_v2::MAX_NMJIT_CALL_ARGS];
        if nargs > staged.len() {
            return NmjitCallStatus::Error as i64;
        }
        if nargs > 0 {
            if args_ptr.is_null() {
                return NmjitCallStatus::Error as i64;
            }
            for (i, slot) in staged[..nargs].iter_mut().enumerate() {
                // SAFETY: caller staged `nargs` valid `Value` words at `args_ptr`.
                *slot = unsafe { Value::from_bits(*args_ptr.add(i)) };
            }
        }
        // SAFETY: `deopt_out` points to the caller-stack callee deopt buffer.
        let deopt_ref = unsafe { &*deopt_out };
        let mut result_val = Value::NIL;
        let status = if rt_ref.poll_ctx_is_main_fast != 0 {
            // SAFETY: `rt_ref` is Main's persistent `MainNmjitRuntimeBox` with
            // exclusive `*mut Context` and `MainNmjitFastState`.
            unsafe {
                crate::emacs_core::eval::Context::nmjit_main_fast_on_resume_callee_deopt(
                    rt_ref,
                    caller_ret_pc,
                    slot_idx,
                    &staged[..nargs],
                    deopt_ref,
                    &mut result_val,
                )
            }
        } else {
            let poll_ctx_ptr = rt_ref.poll_ctx.cast::<NmjitPollContext<'_>>();
            if poll_ctx_ptr.is_null() {
                return NmjitCallStatus::Error as i64;
            }
            // SAFETY: `poll_ctx` borrows the active `NmjitPollContext`.
            let poll_ctx = unsafe { &mut *poll_ctx_ptr };
            let Some(on_resume) = poll_ctx.on_resume_callee_deopt.as_deref_mut() else {
                return NmjitCallStatus::Error as i64;
            };
            on_resume(
                rt_ref,
                caller_ret_pc,
                slot_idx,
                &staged[..nargs],
                deopt_ref,
                &mut result_val,
            )
        };
        // SAFETY: `out_result` points to a writable 8-byte slot in the caller frame.
        unsafe { *out_result = result_val.bits() };
        status as i64
    }));
    match outcome {
        Ok(status) => {
            abort_guard.disarm();
            status
        }
        Err(_) => {
            drop(abort_guard);
            NmjitCallStatus::Error as i64
        }
    }
}

/// Process-wide Cranelift-compiled C-ABI transition trampolines capturing
/// `(caller_fp, caller_ret_pc)` so `CallGeneral` and `ResumeCalleeDeopt` bind
/// 1-to-1 to Cranelift `UserStackMap` safepoints (`Slice 3.2c`).
pub(crate) struct CallTransitionTrampolines {
    call_general_addr: usize,
    resume_callee_deopt_addr: usize,
}

static_assertions::assert_impl_all!(CallTransitionTrampolines: Send, Sync);

impl CallTransitionTrampolines {
    #[inline(always)]
    pub(crate) fn call_general_addr(&self) -> usize {
        self.call_general_addr
    }

    #[inline(always)]
    pub(crate) fn resume_callee_deopt_addr(&self) -> usize {
        self.resume_callee_deopt_addr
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
        jit_builder.symbol(
            "nmjit_call_general_rust",
            nmjit_call_general_rust as *const u8,
        );
        jit_builder.symbol(
            "nmjit_resume_callee_deopt_rust",
            nmjit_resume_callee_deopt_rust as *const u8,
        );
        let mut module = JITModule::new(jit_builder);
        let ptr_ty = module.target_config().pointer_type();
        if ptr_ty != types::I64 {
            return Err("nmjit call transition trampolines require 64-bit pointers".into());
        }

        // Helper to emit a trampoline forwarding `(rt, caller_sp, extra[0..K])`
        // plus captured `(caller_fp, caller_ret_pc)` into `rust_sym` -> `I64`.
        let emit_one = |module: &mut JITModule,
                        rust_name: &str,
                        tramp_name: &str,
                        extra_params: usize|
         -> Result<cranelift_module::FuncId, String> {
            let mut rust_sig = Signature::new(c_conv);
            for _ in 0..(4 + extra_params) {
                rust_sig.params.push(AbiParam::new(types::I64));
            }
            rust_sig.returns.push(AbiParam::new(types::I64));
            let rust_id = module
                .declare_function(rust_name, Linkage::Import, &rust_sig)
                .map_err(|e| e.to_string())?;

            let mut tramp_sig = Signature::new(c_conv);
            for _ in 0..(2 + extra_params) {
                tramp_sig.params.push(AbiParam::new(types::I64));
            }
            tramp_sig.returns.push(AbiParam::new(types::I64));
            let tramp_id = module
                .declare_function(tramp_name, Linkage::Local, &tramp_sig)
                .map_err(|e| e.to_string())?;

            let mut ctx = module.make_context();
            ctx.func.signature = tramp_sig;
            let rust_ref = module.declare_func_in_func(rust_id, &mut ctx.func);
            let mut fb_ctx = FunctionBuilderContext::new();
            {
                let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
                let entry = b.create_block();
                b.append_block_params_for_function_params(entry);
                b.switch_to_block(entry);
                b.seal_block(entry);

                let params: Vec<_> = b.block_params(entry).to_vec();
                let rt = params[0];
                let caller_sp = params[1];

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

                let mut call_args = Vec::with_capacity(4 + extra_params);
                call_args.push(rt);
                call_args.push(caller_sp);
                call_args.push(caller_fp_val);
                call_args.push(caller_ret_pc);
                call_args.extend_from_slice(&params[2..]);

                let call_inst = b.ins().call(rust_ref, &call_args);
                let ret = b.inst_results(call_inst)[0];
                b.ins().return_(&[ret]);
                b.finalize(module.target_config());
            }
            if let Err(verr) = cranelift_codegen::verify_function(&ctx.func, isa.as_ref()) {
                return Err(format!("call trampoline verifier error: {verr}"));
            }
            module
                .define_function(tramp_id, &mut ctx)
                .map_err(|e| format!("{e:?}"))?;
            module.clear_context(&mut ctx);
            Ok(tramp_id)
        };

        let call_general_id = emit_one(
            &mut module,
            "nmjit_call_general_rust",
            "nmjit_call_general_trampoline",
            4,
        )?;
        let resume_callee_id = emit_one(
            &mut module,
            "nmjit_resume_callee_deopt_rust",
            "nmjit_resume_callee_deopt_trampoline",
            5,
        )?;
        module.finalize_definitions().map_err(|e| e.to_string())?;
        let call_general_addr = module.get_finalized_function(call_general_id) as usize;
        let resume_callee_deopt_addr = module.get_finalized_function(resume_callee_id) as usize;
        std::mem::forget(module);
        Ok(Self {
            call_general_addr,
            resume_callee_deopt_addr,
        })
    }
}

static CALL_TRAMPOLINES: OnceLock<Result<CallTransitionTrampolines, String>> = OnceLock::new();

/// Access the process-wide Cranelift-compiled `CallGeneral` and
/// `ResumeCalleeDeopt` transition trampolines (`Slice 3.2c`).
pub(crate) fn call_transition_trampolines()
-> Result<&'static CallTransitionTrampolines, ParallelCompileError> {
    CALL_TRAMPOLINES
        .get_or_init(CallTransitionTrampolines::build)
        .as_ref()
        .map_err(|msg| ParallelCompileError::Module(msg.clone()))
}
