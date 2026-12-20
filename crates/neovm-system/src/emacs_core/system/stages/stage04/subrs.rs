//! W-REG R1 stage 04: core manifest lines 1013-1078 (access-file .. directory-files).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{
    FixedMin1, FixedMin2, FixedMin3, FixedMin5, FixedMin6, SubrSpec,
};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("access-file", |ctx, a0, a1| crate::emacs_core::fileio::builtin_access_file_slice(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("expand-file-name", |ctx, a0, a1| crate::emacs_core::fileio::builtin_expand_file_name_slice(ctx, &[a0, a1]), FixedMin2::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("delete-file-internal", |ctx, a0| crate::emacs_core::fileio::builtin_delete_file_internal_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("rename-file", |ctx, a0, a1, a2| crate::emacs_core::fileio::builtin_rename_file_slice(ctx, &[a0, a1, a2]), FixedMin3::Two))
            .requires_eval_state()
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
                    "fRename file: \nGRename %s to file: \np",
                ),
            ),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed6("copy-file", |ctx, a0, a1, a2, a3, a4, a5| crate::emacs_core::fileio::builtin_copy_file_slice(ctx, &[a0, a1, a2, a3, a4, a5]), FixedMin6::Two))
            .requires_eval_state()
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
                    "fCopy file: \nGCopy %s to file: \np\nP",
                ),
            ),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("add-name-to-file", |ctx, a0, a1, a2| crate::emacs_core::fileio::builtin_add_name_to_file_slice(ctx, &[a0, a1, a2]), FixedMin3::Two))
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
                    "fAdd name to file: \nGName to add to %s: \np",
                ),
            ),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("make-symbolic-link", |ctx, a0, a1, a2| crate::emacs_core::fileio::builtin_make_symbolic_link_slice(ctx, &[a0, a1, a2]), FixedMin3::Two))
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
                    "FMake symbolic link to file: \nGMake symbolic link to file %s: \np",
                ),
            ),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed5("directory-files", |ctx, a0, a1, a2, a3, a4| crate::emacs_core::fileio::builtin_directory_files_slice(ctx, &[a0, a1, a2, a3, a4]), FixedMin5::One)),
}
