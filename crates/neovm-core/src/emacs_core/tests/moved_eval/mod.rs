//! Tests re-homed from neovm-eval under the post-split option A ruling
//! (TEST-SUPPORT-DESIGN.md rev 2, lead 01:1xZ).
//!
//! File names, test names and assertions are byte-identical to the origin;
//! only `use` paths changed (public crate paths plus the documented
//! API-drift shims). Origin crate: neovm-eval.

// The load oracle was a child of eval's load module before the re-home, so
// its `super::` paths named load items. Keep those paths resolving here
// without rewriting the test bodies: this module is the re-home's `super`.
#[cfg(test)]
pub use crate::emacs_core::load::{
    LoadSuffixRequirement, default_load_suffixes, default_load_suffixes_for_os,
    exec_path_dirs_from_env, exec_path_dirs_from_os, find_file_in_load_path_with_requirement,
    load_file, skip_elc_header,
};

#[cfg(test)]
#[path = "emacs_core/lisp/advice/tests/advice_test.rs"]
mod emacs_core_lisp_advice_tests_advice_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/custom/tests/custom_test.rs"]
mod emacs_core_lisp_custom_tests_custom_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/doc/tests/doc_test.rs"]
mod emacs_core_lisp_doc_tests_doc_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/lread/tests/lread_test.rs"]
mod emacs_core_lisp_lread_tests_lread_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/provide_coupled_vars/tests/runtime_surface_test.rs"]
mod emacs_core_lisp_provide_coupled_vars_tests_runtime_surface_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/quit_regression_test.rs"]
mod emacs_core_runtime_eval_tests_quit_regression_test_rs;

// Option-A re-home of eval's main test file (P1 eval-scope ruling 16:5xZ:
// the file needs core/display/system items, so it re-homes byte-identically
// except imports). Eval loses these 836 tests; core gains them.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/eval_test.rs"]
mod emacs_core_runtime_eval_tests_eval_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/load/tests/stale_bytecode_test.rs"]
mod emacs_core_lisp_load_tests_stale_bytecode_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/load/tests/lazy_doc_test.rs"]
mod emacs_core_lisp_load_tests_lazy_doc_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/load/tests/load_test.rs"]
mod emacs_core_lisp_load_tests_load_test_rs;

#[path = "emacs_core/lisp/autoload/tests/autoload_test.rs"]
mod emacs_core_lisp_autoload_tests_autoload_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/reader/tests/reader_test.rs"]
mod emacs_core_lisp_reader_tests_reader_test_rs;
#[path = "emacs_core/runtime/eval/tests/redisplay_mini_preparer_context_test.rs"]
mod emacs_core_runtime_eval_tests_redisplay_mini_preparer_context_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/redisplay_mini_only_test.rs"]
mod emacs_core_runtime_eval_tests_redisplay_mini_only_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/redisplay_hooks/tests/mode_line_flow_test.rs"]
mod emacs_core_runtime_eval_redisplay_hooks_tests_mode_line_flow_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/builtin_vars_test.rs"]
mod emacs_core_runtime_eval_tests_builtin_vars_test_rs;

// Per-host platform tables (MACOS_PRODUCT_DIVERGENCES rows 87-99): the
// DEFVAR_BOOL surface is keyed by the GNU reference build; the signed fence
// installs a scoped surface override for both-host assertions.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/platform_surface_tests.rs"]
mod emacs_core_runtime_eval_tests_platform_surface_tests_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/attention_test.rs"]
mod emacs_core_runtime_eval_tests_attention_test_rs;

// The public profiler.el workflow needs the canonical boot image, which eval
// cannot construct. The eval-internal profiler tests stayed in neovm-eval.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/profiler_memory_workflow_test.rs"]
mod emacs_core_runtime_eval_tests_profiler_memory_workflow_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/coherence_hooks_test.rs"]
mod emacs_core_runtime_eval_tests_coherence_hooks_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/gc_tls_migration_proofs_test.rs"]
mod emacs_core_runtime_eval_tests_gc_tls_migration_proofs_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/builtins_test.rs"]
mod emacs_core_lisp_native_builtins_tests_builtins_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/get_internal_run_time_test.rs"]
mod emacs_core_lisp_native_builtins_tests_get_internal_run_time_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/random_seed_test.rs"]
mod emacs_core_lisp_native_builtins_tests_random_seed_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/keyboard/tests/help_echo_substitution.rs"]
mod emacs_core_runtime_eval_keyboard_tests_help_echo_substitution_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/keyboard/tests/gnu_help_echo_direct_oracle.rs"]
mod emacs_core_runtime_eval_keyboard_tests_gnu_help_echo_direct_oracle_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/keyboard/tests/gnu_read_timer_redisplay_oracle.rs"]
mod emacs_core_runtime_eval_keyboard_tests_gnu_read_timer_redisplay_oracle_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/keyboard/tests/gnu_timed_read_redisplay_oracle.rs"]
mod emacs_core_runtime_eval_keyboard_tests_gnu_timed_read_redisplay_oracle_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/chrome_transitions_test.rs"]
mod emacs_core_runtime_eval_tests_chrome_transitions_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/keyboard/tests/extended_keysyms_test.rs"]
mod emacs_core_runtime_eval_keyboard_tests_extended_keysyms_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/keyboard/tests/frame_focus_input_test.rs"]
mod emacs_core_runtime_eval_keyboard_tests_frame_focus_input_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/jit_crash_repro_test.rs"]
mod emacs_core_runtime_eval_tests_jit_crash_repro_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/rows_observation_test.rs"]
mod emacs_core_runtime_eval_tests_rows_observation_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/sort_stack_boundary_test.rs"]
mod emacs_core_runtime_eval_tests_sort_stack_boundary_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/primitive_error_backtrace_test.rs"]
mod emacs_core_runtime_bytecode_tests_primitive_error_backtrace_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/keyboard/tests/keyboard_test.rs"]
mod emacs_core_runtime_eval_keyboard_tests_keyboard_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/idle_redisplay_test.rs"]
mod emacs_core_runtime_eval_tests_idle_redisplay_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/redisplay_retry_test.rs"]
mod emacs_core_runtime_eval_tests_redisplay_retry_test_rs;

// Tier-I Context suites re-homed byte-identically except API drift (the
// private tier_i state is reached through the signed eval test-support
// fences; the context-free parser tests stay in eval).
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/gd_e_sort.rs"]
mod emacs_core_lisp_native_builtins_tests_gd_e_sort_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tier_i/tests/analyzer_test.rs"]
mod emacs_core_runtime_eval_tier_i_tests_analyzer_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tier_i/tests/census_test.rs"]
mod emacs_core_runtime_eval_tier_i_tests_census_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tier_i/tests/differential_test.rs"]
mod emacs_core_runtime_eval_tier_i_tests_differential_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tier_i/tests/knob_fresh_context_test.rs"]
mod emacs_core_runtime_eval_tier_i_tests_knob_fresh_context_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tier_i/tests/soak_test.rs"]
mod emacs_core_runtime_eval_tier_i_tests_soak_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/gd_e_sort_stack_temporary.rs"]
mod emacs_core_lisp_native_builtins_tests_gd_e_sort_stack_temporary_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/gdh_format_width_scan_test.rs"]
mod emacs_core_lisp_native_builtins_tests_gdh_format_width_scan_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/gd_e_sort_native_storage.rs"]
mod emacs_core_lisp_native_builtins_tests_gd_e_sort_native_storage_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/format_float_gnu_test.rs"]
mod emacs_core_lisp_native_builtins_tests_format_float_gnu_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/keymaps_full_tests.rs"]
mod emacs_core_lisp_native_builtins_tests_keymaps_full_tests_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/car_cdr_split_full_test.rs"]
mod emacs_core_runtime_jit_tests_car_cdr_split_full_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/hof_credit_test.rs"]
mod emacs_core_runtime_jit_tests_hof_credit_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/switch_dispatch_test.rs"]
mod emacs_core_runtime_jit_tests_switch_dispatch_test_rs;

#[path = "emacs_core/runtime/eval/tests/cconv_memo_test.rs"]
mod emacs_core_runtime_eval_tests_cconv_memo_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/gc_forced_first_cycle_test.rs"]
mod emacs_core_runtime_eval_tests_gc_forced_first_cycle_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/killed_buffer_roots_test.rs"]
mod emacs_core_runtime_eval_tests_killed_buffer_roots_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/spec_frames_test.rs"]
mod emacs_core_runtime_jit_tests_spec_frames_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/spec_rest_calls_test.rs"]
mod emacs_core_runtime_jit_tests_spec_rest_calls_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/pdump/tests/bool_vectors_test.rs"]
mod emacs_core_runtime_pdump_tests_bool_vectors_test_rs;
#[path = "emacs_core/runtime/pdump/tests/bytecode_function_params_full_test.rs"]
mod emacs_core_runtime_pdump_tests_bytecode_function_params_full_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/pdump/tests/bytecode_slot_objects_test.rs"]
mod emacs_core_runtime_pdump_tests_bytecode_slot_objects_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/pdump/tests/pdump_first_cycle_full_test.rs"]
mod emacs_core_runtime_pdump_tests_pdump_first_cycle_full_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/fileio_owner_state.rs"]
mod fileio_owner_state;

#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/resumed_chain_test.rs"]
mod emacs_core_runtime_bytecode_tests_resumed_chain_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/pdump/tests/pdump_bytecode_image_full_test.rs"]
mod emacs_core_runtime_pdump_tests_pdump_bytecode_image_full_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/pdump/tests/pdump_mmap_image_readers_full_test.rs"]
mod emacs_core_runtime_pdump_tests_pdump_mmap_image_readers_full_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/pdump/tests/pdump_section_inventory_full_test.rs"]
mod emacs_core_runtime_pdump_tests_pdump_section_inventory_full_test_rs;

// Builtins/printer boot-oracle re-homes of the P1 EVAL wave F1 batch 3.
// File names, test names and assertions byte-identical; imports and the
// UPDATE_EXPECT fixture paths moved.
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/gdl_format_test.rs"]
mod emacs_core_lisp_native_builtins_tests_gdl_format_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/lisp_only_misc_names_test.rs"]
mod emacs_core_lisp_native_builtins_tests_lisp_only_misc_names_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/lisp_only_predicates_and_aliases_test.rs"]
mod emacs_core_lisp_native_builtins_tests_lisp_only_predicates_and_aliases_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/lisp_only_undo_commands_test.rs"]
mod emacs_core_lisp_native_builtins_tests_lisp_only_undo_commands_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/lisp_only_window_frame_names_test.rs"]
mod emacs_core_lisp_native_builtins_tests_lisp_only_window_frame_names_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/process_launchers_are_lisp_only_test.rs"]
mod emacs_core_lisp_native_builtins_tests_process_launchers_are_lisp_only_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/rust_subrs_shadowed_by_lisp_test.rs"]
mod emacs_core_lisp_native_builtins_tests_rust_subrs_shadowed_by_lisp_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/search_frontend_test.rs"]
mod emacs_core_lisp_native_builtins_tests_search_frontend_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/width_policy.rs"]
mod emacs_core_lisp_native_builtins_tests_width_policy_rs;
// P1 EVAL wave F1 (peer class ruling 12:57Z (a)/(b)): the sort root-domain
// oracle and the captured-predicate resolver oracle re-homed from eval.
// Pre-split gates at c957557a40: sort.rs:12-14 `#[cfg(test)]` and
// builtins/mod.rs:710-712 `#[cfg(test)]`, so both are plain cfg(test) here
// (both ran in every pre-split test build, no-default included).
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/gd_e_sort_root_domains_test.rs"]
mod emacs_core_lisp_native_builtins_tests_gd_e_sort_root_domains_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/sort_capture_test.rs"]
mod emacs_core_lisp_native_builtins_tests_sort_capture_test_rs;
// P1 EVAL wave F1: debug-on-call arming oracle re-homed from eval
// (booted Context through core test_utils; body byte-identical apart from
// imports and the unit-runtime constructor).
#[cfg(test)]
#[path = "emacs_core/runtime/debug_on_call/tests/debug_on_call_test.rs"]
mod emacs_core_runtime_debug_on_call_tests_debug_on_call_test_rs;

// Printer tests re-homed from neovm-eval (P1 EVAL wave F1): they construct a
// booted Context through this crate's runtime_startup_context / probe
// helpers.  File names, test names and assertions are byte-identical to the
// origin; only the use paths and the two UPDATE_EXPECT fixture paths moved.
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/graph_closure_units.rs"]
mod emacs_core_lisp_print_tests_graph_closure_units_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/graph_gnu.rs"]
mod emacs_core_lisp_print_tests_graph_gnu_rs;
// Issue #590: bounded-traversal pins (depth guard, print-circle labels on both
// bookkeeping paths). New tests, not a re-home.
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/graph_guard_units.rs"]
mod emacs_core_lisp_print_tests_graph_guard_units_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/graph_level_units.rs"]
mod emacs_core_lisp_print_tests_graph_level_units_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/graph_recursive_closure_units.rs"]
mod emacs_core_lisp_print_tests_graph_recursive_closure_units_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/graph_tail_units.rs"]
mod emacs_core_lisp_print_tests_graph_tail_units_rs;
// Issue #590: quit requested during print traversal reaches the surrounding
// handler. New test, not a re-home.
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/printer_quit_units.rs"]
mod emacs_core_lisp_print_tests_printer_quit_units_rs;
// Re-homed print-circle candidate test: the fixture round-trips through
// `read`, a core-owned reader command.
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/print_circle_candidate_runtime_test.rs"]
mod emacs_core_lisp_print_tests_print_circle_candidate_runtime_test_rs;

// Remaining printer re-homes of the same P1 EVAL wave F1 batch (boot/oracle
// helpers live in this crate).  Bodies byte-identical; only use paths and
// fixture paths changed.
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/compiled_settings_gnu.rs"]
mod emacs_core_lisp_print_tests_compiled_settings_gnu_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/diagnostic_symbols.rs"]
mod emacs_core_lisp_print_tests_diagnostic_symbols_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/error_string_leaf_gnu.rs"]
mod emacs_core_lisp_print_tests_error_string_leaf_gnu_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/float_format_units.rs"]
mod emacs_core_lisp_print_tests_float_format_units_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/float_output_gnu.rs"]
mod emacs_core_lisp_print_tests_float_output_gnu_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/princ_octal_spans_gnu.rs"]
mod emacs_core_lisp_print_tests_princ_octal_spans_gnu_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/raw_hash_test_names.rs"]
mod emacs_core_lisp_print_tests_raw_hash_test_names_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/settings_gnu.rs"]
mod emacs_core_lisp_print_tests_settings_gnu_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/symbol_noescape_gnu.rs"]
mod emacs_core_lisp_print_tests_symbol_noescape_gnu_rs;
// Core-authored regression test (memq oracle-divergence fix): the evaluator
// frame handle prints the frame's NAME, not an ordinal derived from FrameId.
// It lives here because this crate's test tree reaches both the live frame
// registry and the Lisp `format` builtin.
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/frame_name_print_units.rs"]
mod emacs_core_lisp_print_tests_frame_name_print_units_rs;
// Core-authored regression pin (print_buffer F1): a stale `Copy` prepare
// token reused after its recorded unwind must panic loudly, not drop output
// silently in release. Calls the signed eval test-support authority fence.
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/print_accumulator_units.rs"]
mod emacs_core_lisp_print_tests_print_accumulator_units_rs;
// P1 EVAL wave F1: file_notify Linux driver oracle re-homed from eval
// (booted Context through core test_utils; driver calls re-pointed to the
// inotify-* Lisp subrs, TLS reset to the eval authority fence).  The
// pre-split module gate was cfg(all(test, target_os = "linux")); preserved.
#[cfg(all(test, target_os = "linux"))]
#[path = "emacs_core/lisp/native/builtins/file_notify/tests/linux_test.rs"]
mod emacs_core_lisp_native_builtins_file_notify_tests_linux_test_rs;
// P1 EVAL wave F1: file_notify fixture/event-queue oracle re-homed from
// eval (booted Context through core test_utils; drivers through the Lisp
// subrs, event injection and the thread-local registry through the eval
// authority fences).  The pre-split module gate was cfg(test); preserved.
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/file_notify/tests/file_notify_test.rs"]
mod emacs_core_lisp_native_builtins_file_notify_tests_file_notify_test_rs;
// P1 EVAL wave F1: the two inotify evaluator-encoding oracles re-homed from
// eval's platform/linux tests (the event fixtures are forged through the
// eval authority fence; the remaining pure backend tests stay in eval).
// The pre-split gate was cfg(test) inside the linux-only platform module,
// so this mirror is Linux-only.
#[cfg(all(test, target_os = "linux"))]
#[path = "emacs_core/lisp/native/builtins/file_notify/platform/linux/tests/event_lisp_test.rs"]
mod emacs_core_lisp_native_builtins_file_notify_platform_linux_tests_event_lisp_test_rs;
// Reader shorthand character-domain oracle. The five tests only call the
// booted startup helper in core `test_utils`. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/lisp/reader/tests/shorthand_character_domain.rs"]
mod emacs_core_lisp_reader_tests_shorthand_character_domain_rs;
// Split out of eval's jit_test.rs. The test only boots a startup context and
// reads the value-crate observer. The rest of jit_test.rs stays in eval
// because it uses the JIT parent's private items. Assertion unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/jit/tests/jit_function_cell_observer_test.rs"]
mod emacs_core_runtime_jit_tests_jit_function_cell_observer_test_rs;
// Process-builtin VM tests. They name the system process surface, which eval
// cannot depend on. Seventeen tests, assertions unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/vm_process_builtin_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_process_builtin_test_rs;
// Pdump tests whose subject is the core load facade (`load_from_dump` and
// the bootstrap constructors). Assertions are unchanged. The auto-save
// failure-time round trip keeps its dump-image assert. The interner-failure
// test stays in eval: its subject is the loader's error arm.
#[cfg(test)]
#[path = "emacs_core/runtime/pdump/tests/pdump_load_facade_test.rs"]
mod emacs_core_runtime_pdump_tests_pdump_load_facade_test_rs;
// Redisplay-hook tests whose fixture is the display window surface
// (`window_cmds` and `crate::window`). Eval cannot name that crate. The
// hook-ownership tests that only use eval state stay in eval. Assertions
// are unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/redisplay_hook_ownership_facade_test.rs"]
mod emacs_core_runtime_eval_tests_redisplay_hook_ownership_facade_test_rs;
// VM tests whose fixture is the display window surface, the terminal frame
// surface, or the minibuffer command surface. Eval cannot name those crates.
// The rest of vm_test.rs stays in eval. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/vm_window_surface_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_window_surface_test_rs;
// VM tests whose fixture is the system host-input publisher or a display
// window rect. Eval cannot name those crates. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/vm_display_host_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_display_host_test_rs;
// VM tests for vertical-motion over display-resolved rows: eval's unit
// runtime has no window geometry, so the rows cannot fold there. Assertions
// are unchanged; the plain-text tail of vm_motion_builtins stays in eval.
#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/vm_display_motion_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_display_motion_test_rs;

// VM tests whose harness is the runtime-startup image. The canonical hook
// proof is minted in core. The lexical-binding macroexpand test writes
// Context::lexenv through the signed test-support surface and lives in the
// bootstrap file. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/vm_bootstrap_runtime_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_bootstrap_runtime_test_rs;
// String, equal-including-properties, and eager-expansion tests whose only
// missing piece is the runtime-startup image. The rest of each origin file
// stays in eval. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/lisp/load/tests/eager_failure_runtime_test.rs"]
mod emacs_core_lisp_load_tests_eager_failure_runtime_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/strings_runtime_startup_test.rs"]
mod emacs_core_lisp_native_builtins_tests_strings_runtime_startup_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/fns/tests/fns_runtime_startup_test.rs"]
mod emacs_core_lisp_native_fns_tests_fns_runtime_startup_test_rs;
// save-current-buffer needs the runtime-startup image. Buffer identity goes
// through the public edit buffer manager. Direct builtin rows stay in
// misc_test.rs.
#[cfg(test)]
#[path = "emacs_core/lisp/native/misc/tests/save_current_buffer_test.rs"]
mod emacs_core_lisp_native_misc_tests_save_current_buffer_test_rs;
// assoc-default, with-syntax-table, and the ledger-183 backtrace row need
// the minimal GNU runtime minted in core. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/lisp/native/misc/tests/misc_minimal_runtime_test.rs"]
mod emacs_core_lisp_native_misc_tests_misc_minimal_runtime_test_rs;

// Tests whose harness is minted in core: runtime_startup_eval_all,
// runtime_startup_eval_one, or the GNU refresh command. Direct builtin
// tests stay in eval. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/lisp/cl_lib/tests/cl_lib_runtime_startup_test.rs"]
mod emacs_core_lisp_cl_lib_tests_cl_lib_runtime_startup_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins_extra/tests/builtins_extra_runtime_startup_test.rs"]
mod emacs_core_lisp_native_builtins_extra_tests_builtins_extra_runtime_startup_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/replace_region_contents_runtime_startup_test.rs"]
mod emacs_core_lisp_native_builtins_tests_replace_region_contents_runtime_startup_test_rs;
// Minimal GNU subr.el rows of replace-region-contents. The Myers-diff unit
// tests stay in eval. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/replace_region_contents_minimal_runtime_test.rs"]
mod emacs_core_lisp_native_builtins_tests_replace_region_contents_minimal_runtime_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/value_reader/tests/mod.rs"]
mod emacs_core_runtime_value_reader_tests_runtime_startup_escapes_rs;

// The terminal-handle printer row. terminal::pure lives in neovm-display.
#[cfg(test)]
#[path = "emacs_core/lisp/print/tests/print_terminal_test.rs"]
mod emacs_core_lisp_print_tests_print_terminal_test_rs;

// Command-loop methods are core's CommandLoopHost. Frame creation is
// display's DisplayFrameManagerExt. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/command_symbols_test.rs"]
mod emacs_core_runtime_eval_tests_command_symbols_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/positioned_control_test.rs"]
mod emacs_core_runtime_eval_tests_positioned_control_test_rs;
// create_frame is display's DisplayFrameManagerExt. Specpdl length, the
// display-variable counter, and the redisplay-signature predicate are the
// existing copied observers. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/redisplay_mode_line_flow_test.rs"]
mod emacs_core_runtime_eval_tests_redisplay_mode_line_flow_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/specpdl_chrome_binding_test.rs"]
mod emacs_core_runtime_eval_tests_specpdl_chrome_binding_test_rs;
// F4 redisplay ownership. Offset equality is a production const assert.
// Runtime assertions use the existing copied getters. Echo geometry is an
// authority copy because that field has no getter. Frame creation is
// display's DisplayFrameManagerExt.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/redisplay_hooks/tests/echo_message_test.rs"]
mod emacs_core_runtime_eval_redisplay_hooks_tests_echo_message_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/redisplay_mini_source_eligibility_test.rs"]
mod emacs_core_runtime_eval_tests_redisplay_mini_source_eligibility_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/redisplay_transaction_owner_test.rs"]
mod emacs_core_runtime_eval_tests_redisplay_transaction_owner_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/worker_face_state_test.rs"]
mod emacs_core_runtime_eval_tests_worker_face_state_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/worker_input_test.rs"]
mod emacs_core_runtime_eval_tests_worker_input_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/worker_redisplay_retry_test.rs"]
mod emacs_core_runtime_eval_tests_worker_redisplay_retry_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/worker_redisplay_test.rs"]
mod emacs_core_runtime_eval_tests_worker_redisplay_test_rs;
// Admission names no raw specpdl entry. Binding kinds, owner records, and
// admission refusals are plain copies. ThreadingMode stays crate-private.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/admission_test.rs"]
mod emacs_core_runtime_eval_tests_admission_test_rs;
// TTY row receipts need display's terminal, face, and frame traits.
// replace_face_definitions_for_test, record_definitions_only_face_change_for_test,
// and build_font_object_for_test are the new display authority routes for the
// three seams that stay pub(crate). Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/tty_rows_observation_test.rs"]
mod emacs_core_runtime_eval_tests_tty_rows_observation_test_rs;

// F1 runtime-startup compiler tests. Nested children stay registered from
// their parent files. Assertions are unchanged. The signed knob tokens and
// the leaf/slot/shim observers are eval authority routes.
#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/decode_test.rs"]
mod emacs_core_runtime_bytecode_tests_decode_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/green_p15_condition_wait_test.rs"]
mod emacs_core_runtime_eval_tests_green_p15_condition_wait_test_rs;
// A green thread's face and display changes must reach the main thread:
// internal-make-lisp-face and internal-set-lisp-face-attribute are
// display-owned subrs, so the row runs against core's canonical face
// install. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/green_face_display_test.rs"]
mod emacs_core_runtime_eval_tests_green_face_display_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/tier_i/tests/list_bindings_test.rs"]
mod emacs_core_runtime_eval_tier_i_tests_list_bindings_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/compile/call_census/tests/call_census_test.rs"]
mod emacs_core_runtime_jit_compile_call_census_tests_call_census_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/direct_call_test.rs"]
mod emacs_core_runtime_jit_tests_direct_call_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/direct_self_test.rs"]
mod emacs_core_runtime_jit_tests_direct_self_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/hof_default_semantics_test.rs"]
mod emacs_core_runtime_jit_tests_hof_default_semantics_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/inline_closure_test.rs"]
mod emacs_core_runtime_jit_tests_inline_closure_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/inline_vars_test.rs"]
mod emacs_core_runtime_jit_tests_inline_vars_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/mir_reach_dead_test.rs"]
mod emacs_core_runtime_jit_tests_mir_reach_dead_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/stack_guard_test.rs"]
mod emacs_core_runtime_jit_tests_stack_guard_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/tail_calls_test.rs"]
mod emacs_core_runtime_jit_tests_tail_calls_test_rs;
// F5 host input. HostInputPublisher is system's public install/send path.
// The green park, fixture completion, and main-native wait log stay behind
// authority copies. Assertions are unchanged.
#[path = "emacs_core/runtime/eval/green/host_service/tests/hosted_lift_test.rs"]
mod emacs_core_runtime_eval_green_host_service_tests_hosted_lift_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/eval/green/host_service/tests/late_host_input_test.rs"]
mod emacs_core_runtime_eval_green_host_service_tests_late_host_input_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/green_inline_throw_on_input_test.rs"]
mod emacs_core_runtime_jit_tests_green_inline_throw_on_input_test_rs;

// F2 minibuffer-state and effect-catalog checks. The two reader files moved
// whole. The catalog file stayed in eval; only the startup-image alias walk
// and the localized-subr loop live here. Assertions are unchanged.
#[cfg(test)]
#[path = "emacs_core/lisp/native/subr/tests/effect_catalog_rehome_test.rs"]
mod emacs_core_lisp_native_subr_tests_effect_catalog_rehome_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/reader/tests/minibuffer_teardown_test.rs"]
mod emacs_core_lisp_reader_tests_minibuffer_teardown_test_rs;
#[cfg(test)]
#[path = "emacs_core/lisp/reader/tests/minibuffer_unwind_order_test.rs"]
mod emacs_core_lisp_reader_tests_minibuffer_unwind_order_test_rs;

// Group-1 runtime-startup re-home. `runtime_startup_context` is minted here.
// Private observations stay behind `test_support::authority`. The inline HOF
// file is mounted twice so both nextest ids survive the move.
#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/map_resume_redefine_test.rs"]
mod emacs_core_lisp_native_builtins_tests_map_resume_redefine_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/lisp/native/builtins/tests/mapcar_debug_entry_test.rs"]
mod emacs_core_lisp_native_builtins_tests_mapcar_debug_entry_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/primitive_opcode_cells_test.rs"]
mod emacs_core_runtime_bytecode_tests_primitive_opcode_cells_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/compile/opt_profit/tests/lists48_osr_aset_test.rs"]
mod emacs_core_runtime_jit_compile_opt_profit_tests_lists48_osr_aset_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/compile/reg_abi/tests/reg_abi_startup_test.rs"]
mod emacs_core_runtime_jit_compile_reg_abi_tests_reg_abi_startup_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/compile/tests/opt_switch_hoist_call_mutation_test.rs"]
mod emacs_core_runtime_jit_compile_tests_opt_switch_hoist_call_mutation_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/inline_hof_runtime_backtrace_test.rs"]
mod emacs_core_runtime_jit_tests_inline_hof_runtime_backtrace_default_profile_test_rs;
#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/inline_hof_runtime_backtrace_test.rs"]
mod emacs_core_runtime_jit_tests_inline_hof_runtime_backtrace_test_rs;

// Startup-context re-home. runtime_startup_context is minted here. The w32
// event fields, job counters, cache kind, tier-up, dispatch, drain, leaf
// resolve, and stress-skip bound stay behind authority. Assertions are
// unchanged. The codec half of the w32 test stays in eval.
#[cfg(all(test, any(target_os = "windows", target_os = "linux")))]
#[path = "emacs_core/lisp/native/builtins/file_notify/platform/windows/tests/event_lisp_test.rs"]
mod emacs_core_lisp_native_builtins_file_notify_platform_windows_tests_event_lisp_test_rs;
#[cfg(all(test, feature = "jit", target_os = "linux", target_arch = "x86_64"))]
#[path = "emacs_core/runtime/jit/bg/tests/first_sight_frames_test.rs"]
mod emacs_core_runtime_jit_bg_tests_first_sight_frames_test_rs;
#[cfg(all(test, feature = "jit", target_os = "linux", target_arch = "x86_64"))]
#[path = "emacs_core/runtime/jit/bg/tests/hof_credit_test.rs"]
mod emacs_core_runtime_jit_bg_tests_hof_credit_test_rs;
#[cfg(all(test, feature = "jit", target_os = "linux", target_arch = "x86_64"))]
#[path = "emacs_core/runtime/jit/bg/tests/osr_install_frames_test.rs"]
mod emacs_core_runtime_jit_bg_tests_osr_install_frames_test_rs;
#[cfg(all(test, feature = "jit", target_os = "linux", target_arch = "x86_64"))]
#[path = "emacs_core/runtime/jit/bg/tests/soak_stress_test.rs"]
mod emacs_core_runtime_jit_bg_tests_soak_stress_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/hub_read_surface_test.rs"]
mod emacs_core_runtime_eval_tests_hub_read_surface_test_rs;

#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/eval/tests/hub_retained_leaf_test.rs"]
mod emacs_core_runtime_eval_tests_hub_retained_leaf_test_rs;

// Class-(b) fixtures require core's canonical upper-layer registrars.
#[cfg(all(
    test,
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
#[path = "emacs_core/lisp/native/builtins/file_notify/tests/native_runtime_class_b_test.rs"]
mod emacs_core_lisp_native_builtins_file_notify_tests_native_runtime_class_b_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/gc_tls_window_configuration_class_b_test.rs"]
mod emacs_core_lisp_native_builtins_tests_gc_tls_window_configuration_class_b_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/positioned_final_boundaries_class_b_test.rs"]
mod emacs_core_lisp_native_builtins_tests_positioned_final_boundaries_class_b_test_rs;

#[cfg(all(test, feature = "perf-probes"))]
#[path = "emacs_core/runtime/eval/tests/baton_pipe_cost_test.rs"]
mod emacs_core_runtime_eval_tests_baton_pipe_cost_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/green_switch_class_b_test.rs"]
mod emacs_core_runtime_eval_tests_green_switch_class_b_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/opt_in_creator_test.rs"]
mod emacs_core_runtime_eval_tests_opt_in_creator_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/green_thread_buffer_test.rs"]
mod emacs_core_runtime_eval_tests_green_thread_buffer_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/keyboard/tests/display_service_class_b_test.rs"]
mod emacs_core_runtime_eval_keyboard_tests_display_service_class_b_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/keyboard/tests/font_rendering_event_test.rs"]
mod emacs_core_runtime_eval_keyboard_tests_font_rendering_event_test_rs;

#[cfg(test)]
#[cfg(feature = "jit")]
#[path = "emacs_core/runtime/jit/compile/tests/load_containment_class_b_test.rs"]
mod emacs_core_runtime_jit_compile_tests_load_containment_class_b_test_rs;

#[cfg(test)]
#[cfg(feature = "jit")]
#[path = "emacs_core/runtime/jit/tests/green_release_class_b_test.rs"]
mod emacs_core_runtime_jit_tests_green_release_class_b_test_rs;

#[path = "emacs_core/runtime/bytecode/tests/vm_reader_message_runtime_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_reader_message_runtime_test_rs;
#[path = "emacs_core/runtime/bytecode/tests/vm_replace_region_runtime_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_replace_region_runtime_test_rs;
#[path = "emacs_core/runtime/bytecode/tests/vm_shared_runtime_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_shared_runtime_test_rs;
#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/vm_syntax_motion_runtime_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_syntax_motion_runtime_test_rs;
#[path = "emacs_core/runtime/bytecode/tests/vm_time_builtins_runtime_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_time_builtins_runtime_test_rs;
// The misc-cluster rows of eval's vm_base64_json_ccl test (init-image-library,
// clear-image-cache, dump-emacs-portable) re-homed to the canonical install.
#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/vm_image_and_dump_runtime_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_image_and_dump_runtime_test_rs;

#[cfg(all(test, feature = "sqlite"))]
#[path = "emacs_core/runtime/eval/tests/sqlite_runtime_feature_test.rs"]
mod emacs_core_runtime_eval_tests_sqlite_runtime_feature_test_rs;

#[cfg(all(test, feature = "jit"))]
#[path = "emacs_core/runtime/jit/tests/debug_backtrace_runtime_test.rs"]
mod emacs_core_runtime_jit_tests_debug_backtrace_runtime_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/tests/fixed_arity_inline_subr_class_b_test.rs"]
mod emacs_core_lisp_native_builtins_tests_fixed_arity_inline_subr_class_b_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/bytecode/tests/vm_round2_runtime_test.rs"]
mod emacs_core_runtime_bytecode_tests_vm_round2_runtime_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/watcher_redispatch_round2_runtime_test.rs"]
mod emacs_core_runtime_eval_tests_watcher_redispatch_round2_runtime_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/misc/tests/misc_round2_runtime_test.rs"]
mod emacs_core_lisp_native_misc_tests_misc_round2_runtime_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/subr/tests/info_round2_runtime_test.rs"]
mod emacs_core_lisp_native_subr_tests_info_round2_runtime_test_rs;

#[cfg(test)]
#[path = "emacs_core/runtime/eval/tests/owner_bindings_round2_runtime_test.rs"]
mod emacs_core_runtime_eval_tests_owner_bindings_round2_runtime_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/builtins/leaves/tests/equivalence_round2_runtime_test.rs"]
mod emacs_core_lisp_native_builtins_leaves_tests_equivalence_round2_runtime_test_rs;

#[cfg(test)]
#[path = "emacs_core/lisp/native/subr/tests/leaf_contract_round2_runtime_test.rs"]
mod emacs_core_lisp_native_subr_tests_leaf_contract_round2_runtime_test_rs;

#[cfg(test)]
mod shutdown_hook_walk;
