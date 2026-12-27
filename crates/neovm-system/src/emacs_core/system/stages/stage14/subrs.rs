//! W-REG R1 stage 14: core manifest lines 1825-1830 (delete-directory-internal .. make-directory-internal).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin1, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("delete-directory-internal", |ctx, a0| crate::emacs_core::fileio::builtin_delete_directory_internal(ctx, &[a0]), FixedMin1::One)),
    #[cfg(target_os = "macos")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("system-move-file-to-trash", |ctx, a0| crate::emacs_core::fileio::builtin_system_move_file_to_trash(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("make-directory-internal", |ctx, a0| crate::emacs_core::fileio::builtin_make_directory_internal(ctx, &[a0]), FixedMin1::One)),
}
