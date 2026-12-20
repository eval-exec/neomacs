//! W-REG R1 stage 06: core manifest lines 1223-1313 (current-time .. set-binary-mode).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "current-time",
            NativeFn::ContextSlice(crate::emacs_core::timefns::builtin_current_time_in_context_slice),
            SubrArity::new(0, Some(0)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "float-time",
            NativeFn::ContextSlice(|_ctx, args| crate::emacs_core::timefns::builtin_float_time_slice(args)),
            SubrArity::new(0, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "file-name-directory",
            NativeFn::ContextSlice(crate::emacs_core::fileio::builtin_file_name_directory_slice),
            SubrArity::new(1, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "file-name-nondirectory",
            NativeFn::ContextSlice(crate::emacs_core::fileio::builtin_file_name_nondirectory_slice),
            SubrArity::new(1, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "file-name-as-directory",
            NativeFn::ContextSlice(crate::emacs_core::fileio::builtin_file_name_as_directory_slice),
            SubrArity::new(1, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "directory-file-name",
            NativeFn::ContextSlice(crate::emacs_core::fileio::builtin_directory_file_name_slice),
            SubrArity::new(1, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "file-name-concat",
            NativeFn::ContextSlice(|_ctx, args| {
                crate::emacs_core::fileio::builtin_file_name_concat_slice(args)
            }),
            SubrArity::new(1, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "file-name-absolute-p",
            NativeFn::ContextSlice(|_ctx, args| {
                crate::emacs_core::fileio::builtin_file_name_absolute_p_slice(args)
            }),
            SubrArity::new(1, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "directory-name-p",
            NativeFn::ContextSlice(|_ctx, args| {
                crate::emacs_core::fileio::builtin_directory_name_p_slice(args)
            }),
            SubrArity::new(1, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "substitute-in-file-name",
            NativeFn::ContextSlice(crate::emacs_core::fileio::builtin_substitute_in_file_name_slice),
            SubrArity::new(1, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "set-file-acl",
            NativeFn::ContextSlice(crate::emacs_core::fileio::builtin_set_file_acl),
            SubrArity::new(2, Some(2)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "set-file-selinux-context",
            NativeFn::ContextSlice(crate::emacs_core::fileio::builtin_set_file_selinux_context),
            SubrArity::new(2, Some(2)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "visited-file-modtime",
            NativeFn::ContextSlice(crate::emacs_core::fileio::builtin_visited_file_modtime_slice),
            SubrArity::new(0, Some(0)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "make-temp-name",
            NativeFn::ContextSlice(|ctx, args| {
                crate::emacs_core::fileio::builtin_make_temp_name_slice(ctx, args)
            }),
            SubrArity::new(1, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "next-read-file-uses-dialog-p",
            NativeFn::ContextSlice(|ctx, args| {
                crate::emacs_core::fileio::builtin_next_read_file_uses_dialog_p(ctx, args)
            }),
            SubrArity::new(0, Some(0)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "unhandled-file-name-directory",
            NativeFn::ContextSlice(crate::emacs_core::fileio::builtin_unhandled_file_name_directory_eval_slice),
            SubrArity::new(1, Some(1)),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "set-binary-mode",
            NativeFn::ContextSlice(|_ctx, args| {
                crate::emacs_core::process::builtin_set_binary_mode(args)
            }),
            SubrArity::new(2, Some(2)),
        )),
}
