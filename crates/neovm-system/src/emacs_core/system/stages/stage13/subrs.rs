//! W-REG R1 stage 13: core manifest lines 1762-1769 (default-file-modes .. set-default-file-modes).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin1, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("default-file-modes", |_ctx| { let args = &[][..]; crate::emacs_core::fileio::builtin_default_file_modes_slice(args) })),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("set-default-file-modes", |_ctx, a0| { let args = &[a0][..]; crate::emacs_core::fileio::builtin_set_default_file_modes_slice(args) }, FixedMin1::One)),
}
