//! Bounded precompiled entries, distinct from serial cached code.
//!
//! GEN1 construction witnesses confine compilation to the exclusive phase.
//! Backend absence is a typed compile refusal, not a serial fallback. The
//! native plans have no helper call or back edge. Cell plans return from
//! native code before their sealed, rooted semantic epilogue.
#[cfg(test)]
use neovm_value::tagged::gc::symbol_table::publication::PublicationView;
#[cfg(test)]
use neovm_value::tagged::gc::{
    CellRead, FunctionActivation, FunctionSelection, Gen1Admission, HofScratch, HofSingleton,
    ImmediateResult, ImmediateResultError, OwnerRootSlot, ParallelExecutionAdmission,
    PreparedHofBuiltin, PreparedUnaryFunction, RunAccess, SymbolHandle,
};
use neovm_value::tagged::gc::{CellReadError, FunctionError, HofError, RegistrationError};
#[cfg(test)]
use std::ffi::c_void;

#[cfg(test)]
pub(crate) use neovm_value::tagged::gc::symbol_table::SymbolSlotIndex as TableSlotIndex;

/// This closed plan cannot contain a pointer, allocation, call or loop.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarProgram {
    Constant(ImmediateResult),
    Argument,
    /// True means immutable chunk backing exists, including any unused gaps.
    /// This is not Lisp fboundp or intern membership.
    HasSlotBacking(TableSlotIndex),
}

// Payloads are formatted via Debug in compile error diagnostics.
#[derive(Debug)]
#[allow(dead_code)]
pub(crate) enum ParallelCompileError {
    BackendUnavailable,
    Module(String),
    Define(String),
    Finalize(String),
    UnsupportedPointerWidth,
    AbiLayout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum ParallelEntryError {
    Authority(RegistrationError),
    UnsupportedAbi,
    MalformedStatus,
    NonImmediateResult,
    CellRead(CellReadError),
    Function(FunctionError),
    Hof(HofError),
    NoSlotBacking,
    UnexpectedEntryKind,
}

#[cfg(test)]
#[repr(transparent)]
#[derive(Clone, Copy)]
struct NativeAbiVersion(u32);
#[cfg(test)]
impl NativeAbiVersion {
    #[doc(hidden)]
    pub const V1: Self = Self(1);
}

#[cfg(test)]
#[repr(C)]
struct ParallelRuntime<'activation> {
    version: NativeAbiVersion,
    publication: PublicationView<'activation>,
}
#[cfg(test)]
#[repr(C)]
struct ScalarInput {
    word: usize,
}
#[cfg(test)]
#[repr(C)]
struct CellInput {
    slot: TableSlotIndex,
}
#[cfg(test)]
#[repr(C)]
struct ScalarOutput {
    word: usize,
}
#[cfg(test)]
#[repr(u32)]
#[derive(Clone, Copy)]
enum NativeStatus {
    Returned = 0,
    UnsupportedAbi = 1,
    CellReadReady = 2,
    SlotAbsent = 3,
}
#[cfg(test)]
impl NativeStatus {
    #[doc(hidden)]
    pub fn checked(bits: u32) -> Result<Self, ParallelEntryError> {
        match bits {
            0 => Ok(Self::Returned),
            1 => Ok(Self::UnsupportedAbi),
            2 => Ok(Self::CellReadReady),
            3 => Ok(Self::SlotAbsent),
            _ => Err(ParallelEntryError::MalformedStatus),
        }
    }
}

// The opaque activation is a borrow of the value-layer activation, not a
// Context or serial frame. No function pointer or native address is exported.
#[cfg(test)]
type ParallelEntry = unsafe extern "C" fn(
    *const ParallelRuntime<'_>,
    *mut c_void,
    *const c_void,
    *mut ScalarOutput,
) -> u32;

#[cfg(test)]
mod cell;
#[cfg(test)]
mod hof;
#[cfg(test)]
mod identity;
#[cfg(feature = "jit")]
pub(crate) mod loop_compiler;
pub(crate) mod registry;
pub(crate) mod runtime_v2;
#[cfg(feature = "jit")]
pub(crate) mod ssa_compiler;
#[cfg(feature = "jit")]
pub(crate) mod trampoline;
#[cfg(test)]
use hof::HofInput;
#[cfg(test)]
pub(crate) use hof::ParallelCompiledHofCode;
#[cfg(all(test, feature = "jit"))]
pub(crate) use registry::NmjitBgMode;
#[cfg(test)]
pub(crate) use registry::NmjitGraceReclaim;
#[cfg(feature = "jit")]
pub(crate) use registry::{DirectCallResolve, NmjitBcallProbe, NmjitLoopDispatch, NmjitOsrProbe};
pub(crate) use registry::{NmjitCodeRegistry, NmjitLeafId, NmjitRegistryError};
pub(crate) use runtime_v2::{
    DeoptReason, DirectCallSpec, MAX_DIRECT_CALL_SLOTS, NativeFrameAnchor, NmjitCallStatus,
    NmjitDeoptOut, NmjitDirectCallEntry, NmjitExecutionWitness, NmjitPollContext, NmjitPollStatus,
    NmjitRunOutcome, OwnerRuntimeV2, WorldBases, assert_not_in_nmjit_leaf_call,
    itu_invalidation_seq, push_native_roots, resolve_deopt_frames_with_float_box,
};

#[cfg(all(test, feature = "jit"))]
enum EntryPlan {
    Scalar(ScalarProgram),
    Cell,
    Hof,
}
#[cfg(all(test, feature = "jit"))]
mod native;

#[cfg(test)]
#[must_use = "keep compiled code alive until its borrowed entry returns"]
pub(crate) struct ParallelCompiledCode {
    #[cfg(feature = "jit")]
    native: native::NativeCompiledCode,
    #[cfg(not(feature = "jit"))]
    unavailable: std::convert::Infallible,
}
#[cfg(test)]
impl ParallelCompiledCode {
    /// Copy the finalized entry pointer for registry-pinned execution.
    ///
    /// # Safety
    ///
    /// Caller must keep `self` alive until every call through the returned
    /// `ParallelEntry` has returned (see `NativeCompiledCode::raw_entry`).
    #[cfg(feature = "jit")]
    #[inline]
    unsafe fn raw_entry(&self) -> ParallelEntry {
        // SAFETY: caller upholds `NativeCompiledCode::raw_entry`'s pin contract.
        unsafe { self.native.raw_entry() }
    }

    #[doc(hidden)]
    pub fn compile(
        _quiescent: &Gen1Admission<'_>,
        program: ScalarProgram,
    ) -> Result<Self, ParallelCompileError> {
        #[cfg(feature = "jit")]
        {
            native::NativeCompiledCode::compile(EntryPlan::Scalar(program))
                .map(|native| Self { native })
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = program;
            Err(ParallelCompileError::BackendUnavailable)
        }
    }

    #[doc(hidden)]
    pub fn run<'era>(
        &self,
        admission: &ParallelExecutionAdmission<'era>,
        run: &mut RunAccess<'_, 'era>,
        destination: &OwnerRootSlot<'era>,
        input: ImmediateResult,
    ) -> Result<(), ParallelEntryError> {
        #[cfg(feature = "jit")]
        {
            self.native.run(admission, run, destination, input)
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = (admission, run, destination, input);
            match self.unavailable {}
        }
    }
}

/// A cell kernel cannot be entered as an immediate-return kernel. Its closed
/// read operation is fixed while the real exclusive GEN1 witness is borrowed.
#[cfg(test)]
#[must_use = "retain the compiled cell kernel until its entry returns"]
pub(crate) struct ParallelCompiledCellCode {
    #[cfg(feature = "jit")]
    native: native::NativeCompiledCode,
    read: CellRead,
    #[cfg(not(feature = "jit"))]
    unavailable: std::convert::Infallible,
}
#[cfg(test)]
impl ParallelCompiledCellCode {
    /// Copy the finalized entry pointer for registry-pinned execution.
    ///
    /// # Safety
    ///
    /// Caller must keep `self` alive until every call through the returned
    /// `ParallelEntry` has returned (see `NativeCompiledCode::raw_entry`).
    #[cfg(feature = "jit")]
    #[inline]
    unsafe fn raw_entry(&self) -> ParallelEntry {
        // SAFETY: caller upholds `NativeCompiledCode::raw_entry`'s pin contract.
        unsafe { self.native.raw_entry() }
    }

    #[cfg(feature = "jit")]
    #[inline]
    pub(super) fn read_kind(&self) -> CellRead {
        self.read
    }

    #[doc(hidden)]
    pub fn compile(
        _quiescent: &Gen1Admission<'_>,
        read: CellRead,
    ) -> Result<Self, ParallelCompileError> {
        #[cfg(feature = "jit")]
        {
            native::NativeCompiledCode::compile(EntryPlan::Cell).map(|native| Self { native, read })
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = read;
            Err(ParallelCompileError::BackendUnavailable)
        }
    }

    #[doc(hidden)]
    pub fn run<'era>(
        &self,
        admission: &ParallelExecutionAdmission<'era>,
        run: &mut RunAccess<'_, 'era>,
        destination: &OwnerRootSlot<'era>,
        symbol: &SymbolHandle,
    ) -> Result<(), ParallelEntryError> {
        #[cfg(feature = "jit")]
        {
            self.native
                .run_cell(self.read, admission, run, destination, symbol)
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = (admission, run, destination, symbol);
            match self.unavailable {}
        }
    }
}
/// A named guard selects only the existing bounded constant-lambda activation.
/// Its rooted operand is never authority to enter an unrelated compiled body.
#[cfg(test)]
#[must_use = "retain the compiled guard until selection returns"]
pub(crate) struct ParallelCompiledNamedCode {
    #[cfg(feature = "jit")]
    native: native::NativeCompiledCode,
    #[cfg(not(feature = "jit"))]
    unavailable: std::convert::Infallible,
}
#[cfg(test)]
impl ParallelCompiledNamedCode {
    #[doc(hidden)]
    pub fn compile(_quiescent: &Gen1Admission<'_>) -> Result<Self, ParallelCompileError> {
        #[cfg(feature = "jit")]
        {
            native::NativeCompiledCode::compile(EntryPlan::Cell).map(|native| Self { native })
        }
        #[cfg(not(feature = "jit"))]
        {
            Err(ParallelCompileError::BackendUnavailable)
        }
    }

    #[doc(hidden)]
    pub fn select<'era>(
        &self,
        admission: &ParallelExecutionAdmission<'era>,
        run: &mut RunAccess<'_, 'era>,
        destination: &OwnerRootSlot<'era>,
        target: &SymbolHandle,
        designator: &SymbolHandle,
        expected: &OwnerRootSlot<'era>,
        selected: &mut FunctionActivation<'era>,
    ) -> Result<FunctionSelection, ParallelEntryError> {
        #[cfg(feature = "jit")]
        {
            self.native.run_named(
                admission,
                run,
                destination,
                target,
                designator,
                expected,
                selected,
            )
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = (
                admission,
                run,
                destination,
                target,
                designator,
                expected,
                selected,
            );
            match self.unavailable {}
        }
    }
}
#[cfg(test)]
static_assertions::assert_impl_all!(ParallelCompiledNamedCode: Send);
#[cfg(test)]
static_assertions::assert_not_impl_any!(ParallelCompiledNamedCode: Clone, Copy);
#[cfg(all(test, feature = "jit"))]
static_assertions::assert_not_impl_any!(ParallelCompiledNamedCode: Sync);

#[cfg(test)]
static_assertions::assert_impl_all!(ParallelCompiledCellCode: Send);
#[cfg(test)]
static_assertions::assert_not_impl_any!(ParallelCompiledCellCode: Clone, Copy);
#[cfg(all(test, feature = "jit"))]
static_assertions::assert_not_impl_any!(ParallelCompiledCellCode: Sync);

#[cfg(test)]
static_assertions::assert_impl_all!(ParallelCompiledCode: Send);
#[cfg(test)]
static_assertions::assert_not_impl_any!(ParallelCompiledCode: Clone, Copy);
#[cfg(all(test, feature = "jit"))]
static_assertions::assert_not_impl_any!(ParallelCompiledCode: Sync);
#[cfg(test)]
static_assertions::assert_impl_all!(ScalarProgram: Send, Sync, Copy);

/// Execution fixtures re-homed out of neovm-value: the cohort/hof builders
/// and their inputs keep every assertion body; this module supplies the
/// evaluator capabilities they need in-crate.
#[cfg(test)]
#[path = "tests/parallel_execution_fixtures/mod.rs"]
mod execution_fixtures;

#[cfg(test)]
#[path = "parallel/tests/scalar_test.rs"]
mod tests;

#[cfg(test)]
#[path = "parallel/tests/cell_test.rs"]
mod cell_tests;

#[cfg(test)]
#[path = "parallel/tests/fboundp_test.rs"]
mod fboundp_tests;

#[cfg(test)]
#[path = "parallel/tests/identity_test.rs"]
mod identity_tests;

#[cfg(test)]
#[path = "parallel/tests/owner_handoff_test.rs"]
mod owner_handoff_tests;

#[cfg(test)]
#[path = "parallel/tests/publication_test.rs"]
mod publication_tests;

#[cfg(test)]
#[path = "parallel/tests/registry_test.rs"]
mod registry_tests;

#[cfg(test)]
#[path = "parallel/tests/slice_3_1_test.rs"]
mod slice_3_1_tests;

#[cfg(test)]
#[path = "parallel/tests/ssa_compiler_test.rs"]
mod ssa_compiler_tests;
