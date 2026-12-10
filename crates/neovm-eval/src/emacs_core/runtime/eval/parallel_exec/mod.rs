//! The parallel owner's shared execution pieces. The owner engine itself is
//! the serial byte-code VM's owner mode (`bytecode::owner_mode`, driven by
//! `parallel_entry::owner_local`); PVM step 4 deleted the second engine
//! (VmExec), its tree-walk stepper and their frame arena.
//!
//! - [`dispatch`]: accessors over the generated cold dispatch rows (the
//!   Scalar/Sealed/World arm plus the folded green-guard re-entry axis) and
//!   the canonical owner-local admission predicate;
//! - [`fixnum_kernel`]: the owner-local arms of the admitted subrs;
//! - [`frames`]: the root vocabulary and the `nmjit` root sources;
//! - [`owner_ports`]: the owner-local admission memo, the subr arm cache and
//!   the `nmjit` runner's poll over the owner's `Mutator`;
//! - [`plain_reads`]: the owner-local reads of plain special variables (PVM
//!   step 5a): the published shape table and the one read accessor.

pub(crate) mod dispatch;
pub(crate) mod fixnum_kernel;
#[doc(hidden)]
pub mod frames;
pub(crate) mod owner_ports;
pub(crate) mod plain_reads;

#[cfg(test)]
#[path = "tests/dispatch_test.rs"]
mod dispatch_tests;
#[cfg(test)]
#[path = "tests/frames_test.rs"]
mod frames_tests;
#[cfg(test)]
#[path = "tests/poll_test.rs"]
mod poll_tests;
#[cfg(test)]
#[path = "tests/region_test.rs"]
mod region_tests;
