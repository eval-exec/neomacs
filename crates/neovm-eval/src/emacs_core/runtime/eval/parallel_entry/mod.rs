//! Dormant production-entry types. E1 installs no execution path or authority.
pub(crate) mod between_commands;
pub(crate) mod capability;
pub(crate) mod driver_core;
pub(crate) mod escape_class;
pub(crate) mod keeper_custody;
pub(crate) mod keeper_driver;
pub(crate) mod live_admission;
pub(crate) mod owned_source;
pub(crate) mod owner_book;
pub(crate) mod owner_local;
pub(crate) mod owner_reserve_hub;
mod quit_requester;
pub(crate) mod serial_detach;
pub(crate) mod serial_park;
pub(crate) mod serial_ticket;
pub(crate) mod serial_turn;
pub(crate) mod source_entry;
pub(crate) mod source_jit_backend;
pub(crate) mod source_jit_cache;
pub(crate) mod source_jit_compiler;
mod sync;
mod text_caches;
pub(crate) mod thread_control;
pub(crate) mod world_seat;
pub(crate) mod world_turn;

#[cfg(test)]
#[path = "tests/b14a2_weak_test_guard_test.rs"]
mod b14a2_weak_test_guard_tests;
#[cfg(test)]
#[path = "tests/b14a_weak_hashtab_era_test.rs"]
mod b14a_weak_hashtab_era_tests;
#[cfg(test)]
#[path = "tests/b18_grace_reclaim_test.rs"]
mod b18_grace_reclaim_tests;
#[cfg(test)]
#[path = "../tests/e53a_thread_control_test.rs"]
mod e53a_thread_control_tests;
#[cfg(test)]
#[path = "../tests/e53b_thread_join_retire_test.rs"]
mod e53b_thread_join_retire_tests;
#[cfg(test)]
#[path = "../tests/e54a_mutex_condvar_test.rs"]
mod e54a_mutex_condvar_tests;
#[cfg(test)]
#[path = "../tests/green_era_switch_test.rs"]
mod green_era_switch_tests;
#[cfg(test)]
#[path = "tests/legacy_jit_withdrawal_test.rs"]
mod legacy_jit_withdrawal_tests;
#[cfg(test)]
#[path = "tests/owner_fixed_width_route_test.rs"]
mod owner_fixed_width_route_tests;
#[cfg(test)]
#[path = "tests/owner_local_test.rs"]
mod owner_local_tests;
#[cfg(test)]
#[path = "../tests/owner_slab_lease_test.rs"]
mod owner_slab_lease_tests;
#[cfg(test)]
#[path = "tests/p1_atomicity_test.rs"]
mod p1_atomicity_tests;
#[cfg(test)]
#[path = "tests/parallel_select_wait_test.rs"]
mod parallel_select_wait_tests;
#[cfg(test)]
#[path = "tests/parallel_world_roots_test.rs"]
mod parallel_world_roots_tests;
#[cfg(test)]
#[path = "tests/plain_binds_test.rs"]
mod plain_binds_tests;
#[cfg(test)]
#[path = "tests/plain_reads_test.rs"]
mod plain_reads_tests;
#[cfg(test)]
#[path = "tests/qsbr_reclaim_integration_test.rs"]
mod qsbr_reclaim_integration_tests;
