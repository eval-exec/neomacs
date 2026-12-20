//! W-REG R1 stage 05: core manifest lines 1088-1168 (file-exists-p .. set-process-inherit-coding-system-flag).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin1, FixedMin2, FixedMin3, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-exists-p", |ctx, a0| crate::emacs_core::fileio::builtin_file_exists_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-readable-p", |ctx, a0| crate::emacs_core::fileio::builtin_file_readable_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-writable-p", |ctx, a0| crate::emacs_core::fileio::builtin_file_writable_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-acl", |ctx, a0| crate::emacs_core::fileio::builtin_file_acl(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-executable-p", |ctx, a0| crate::emacs_core::fileio::builtin_file_executable_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-locked-p", |ctx, a0| crate::emacs_core::filelock::builtin_file_locked_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-selinux-context", |ctx, a0| crate::emacs_core::fileio::builtin_file_selinux_context(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-system-info", |ctx, a0| crate::emacs_core::fileio::builtin_file_system_info_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-directory-p", |ctx, a0| crate::emacs_core::fileio::builtin_file_directory_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-regular-p", |ctx, a0| crate::emacs_core::fileio::builtin_file_regular_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-symlink-p", |ctx, a0| crate::emacs_core::fileio::builtin_file_symlink_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("file-modes", |ctx, a0, a1| crate::emacs_core::fileio::builtin_file_modes_slice(ctx, &[a0, a1]), FixedMin2::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("set-file-modes", |ctx, a0, a1, a2| crate::emacs_core::fileio::builtin_set_file_modes_slice(ctx, &[a0, a1, a2]), FixedMin3::Two))
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
                    neovm_eval::emacs_core::builtins::set_file_modes_interactive_spec,
                ),
            ),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("set-file-times", |ctx, a0, a1, a2| crate::emacs_core::fileio::builtin_set_file_times_slice(ctx, &[a0, a1, a2]), FixedMin3::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-process-inherit-coding-system-flag", |ctx, a0, a1| crate::emacs_core::process::builtin_set_process_inherit_coding_system_flag(ctx, &[a0, a1]), FixedMin2::Two)),
}
