//! W-REG R1 stage 06: core manifest lines 1223-1313 (current-time .. set-binary-mode).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin1, FixedMin2, NativeFn, SubrArity, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-time", |ctx| crate::emacs_core::timefns::builtin_current_time_in_context_slice(ctx, &[]))),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("float-time", |_ctx, a0| { let args = &[a0][..]; crate::emacs_core::timefns::builtin_float_time_slice(args) }, FixedMin1::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-name-directory", |ctx, a0| crate::emacs_core::fileio::builtin_file_name_directory_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-name-nondirectory", |ctx, a0| crate::emacs_core::fileio::builtin_file_name_nondirectory_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-name-as-directory", |ctx, a0| crate::emacs_core::fileio::builtin_file_name_as_directory_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("directory-file-name", |ctx, a0| crate::emacs_core::fileio::builtin_directory_file_name_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "file-name-concat",
            NativeFn::ContextSlice(|_ctx, args| {
                crate::emacs_core::fileio::builtin_file_name_concat_slice(args)
            }),
            SubrArity::new(1, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-name-absolute-p", |_ctx, a0| { let args = &[a0][..]; crate::emacs_core::fileio::builtin_file_name_absolute_p_slice(args) }, FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("directory-name-p", |_ctx, a0| { let args = &[a0][..]; crate::emacs_core::fileio::builtin_directory_name_p_slice(args) }, FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("substitute-in-file-name", |ctx, a0| crate::emacs_core::fileio::builtin_substitute_in_file_name_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-file-acl", |ctx, a0, a1| crate::emacs_core::fileio::builtin_set_file_acl(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-file-selinux-context", |ctx, a0, a1| crate::emacs_core::fileio::builtin_set_file_selinux_context(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("visited-file-modtime", |ctx| crate::emacs_core::fileio::builtin_visited_file_modtime_slice(ctx, &[]))),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("make-temp-name", |ctx, a0| { let args = &[a0][..]; crate::emacs_core::fileio::builtin_make_temp_name_slice(ctx, args) }, FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("next-read-file-uses-dialog-p", |ctx| { let args = &[][..]; crate::emacs_core::fileio::builtin_next_read_file_uses_dialog_p(ctx, args) })),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("unhandled-file-name-directory", |ctx, a0| crate::emacs_core::fileio::builtin_unhandled_file_name_directory_eval_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-binary-mode", |_ctx, a0, a1| { let args = &[a0, a1][..]; crate::emacs_core::process::builtin_set_binary_mode(args) }, FixedMin2::Two)),
}
