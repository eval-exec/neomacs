//! W-REG R1 stage 16: core manifest lines 1850-1924 (file-accessible-directory-p .. set-process-datagram-address).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin1, FixedMin2, FixedMin3, FixedMin4, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-accessible-directory-p", |ctx, a0| crate::emacs_core::fileio::builtin_file_accessible_directory_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("file-name-case-insensitive-p", |ctx, a0| crate::emacs_core::fileio::builtin_file_name_case_insensitive_p_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("file-newer-than-file-p", |ctx, a0, a1| crate::emacs_core::fileio::builtin_file_newer_than_file_p_slice(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("verify-visited-file-modtime", |ctx, a0| crate::emacs_core::fileio::builtin_verify_visited_file_modtime_slice(ctx, &[a0]), FixedMin1::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("internal-default-interrupt-process", |ctx, a0, a1| crate::emacs_core::process::builtin_internal_default_interrupt_process(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("internal-default-process-filter", |ctx, a0, a1| crate::emacs_core::process::builtin_internal_default_process_filter_slice(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("internal-default-process-sentinel", |ctx, a0, a1| crate::emacs_core::process::builtin_internal_default_process_sentinel_slice(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("internal-default-signal-process", |ctx, a0, a1, a2| crate::emacs_core::process::builtin_internal_default_signal_process(ctx, &[a0, a1, a2]), FixedMin3::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("network-lookup-address-info", |ctx, a0, a1, a2| crate::emacs_core::process::builtin_network_lookup_address_info(ctx, &[a0, a1, a2]), FixedMin3::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4("set-network-process-option", |ctx, a0, a1, a2, a3| crate::emacs_core::process::builtin_set_network_process_option(ctx, &[a0, a1, a2, a3]), FixedMin4::Three)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-query-on-exit-flag", |ctx, a0| crate::emacs_core::process::builtin_process_query_on_exit_flag(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-process-query-on-exit-flag", |ctx, a0, a1| crate::emacs_core::process::builtin_set_process_query_on_exit_flag(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-inherit-coding-system-flag", |ctx, a0| crate::emacs_core::process::builtin_process_inherit_coding_system_flag(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("set-process-coding-system", |ctx, a0, a1, a2| crate::emacs_core::process::builtin_set_process_coding_system(ctx, &[a0, a1, a2]), FixedMin3::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-process-datagram-address", |ctx, a0, a1| crate::emacs_core::process::builtin_set_process_datagram_address(ctx, &[a0, a1]), FixedMin2::Two)),
}
