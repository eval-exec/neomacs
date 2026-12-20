//! W-REG R1 stage 12: core manifest lines 1718-1733 (lock-buffer .. unlock-file).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin1, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("lock-buffer", |ctx, a0| crate::emacs_core::filelock::builtin_lock_buffer_slice(ctx, &[a0]), FixedMin1::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("lock-file", |ctx, a0| crate::emacs_core::filelock::builtin_lock_file_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("unlock-buffer", |ctx| crate::emacs_core::filelock::builtin_unlock_buffer_slice(ctx, &[]))),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("unlock-file", |ctx, a0| crate::emacs_core::filelock::builtin_unlock_file_slice(ctx, &[a0]), FixedMin1::One)),
}
