//! W-REG R1 stage 02: core manifest lines 322-327 (insert-file-contents .. write-region).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin5, FixedMin7, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed5("insert-file-contents", |ctx, a0, a1, a2, a3, a4| crate::emacs_core::fileio::builtin_insert_file_contents_slice(ctx, &[a0, a1, a2, a3, a4]), FixedMin5::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed7("write-region", |ctx, a0, a1, a2, a3, a4, a5, a6| crate::emacs_core::fileio::builtin_write_region_slice(ctx, &[a0, a1, a2, a3, a4, a5, a6]), FixedMin7::Three))
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
                    "r\nFWrite region to file: \ni\ni\ni\np",
                ),
            ),
}
