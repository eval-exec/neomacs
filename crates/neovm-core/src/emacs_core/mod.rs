//! Elisp interpreter module.
//!
//! Provides a full Elisp evaluator with:
//! - Value types: nil, t, int, float, string, symbol, keyword, char, cons, vector, hash-table
//! - Complete parser: strings, floats, chars, vectors, dotted pairs, quasiquote, reader macros
//! - Special forms: quote, function, let, let*, setq, if, and, or, cond, while, progn, prog1,
//!   lambda, defun, defvar, defconst, defmacro, funcall, catch, throw, unwind-protect,
//!   condition-case, when, unless
//! - 100+ built-in functions: arithmetic, comparisons, type predicates, list ops, string ops,
//!   vector ops, hash tables, higher-order functions, conversion, property lists

// This file is the stable module-path seam. Physical ownership is grouped by
// domain below while callers continue to use `crate::emacs_core::<module>`.

// Command input and invocation.
#[path = "commands/abbrev/mod.rs"]
pub mod abbrev;
#[path = "commands/buffer_ops/mod.rs"]
pub mod buffer_ops;
#[path = "commands/casefiddle_entries/mod.rs"]
pub mod casefiddle_entries;
#[path = "commands/casetab_entries/mod.rs"]
pub mod casetab_entries;
#[path = "commands/chartable_entries/mod.rs"]
pub mod chartable_entries;
#[path = "commands/command_observation/mod.rs"]
pub(crate) mod command_observation;
#[path = "commands/display_entries/mod.rs"]
pub mod display_entries;
#[path = "commands/format_time_entries/mod.rs"]
pub mod format_time_entries;
#[path = "commands/gnutls_entries/mod.rs"]
pub(crate) mod gnutls_entries;
#[path = "commands/identity_commands/mod.rs"]
pub mod identity_commands;
pub(crate) mod input_hooks;
#[path = "commands/interactive/mod.rs"]
pub mod interactive;
#[path = "commands/kbd/mod.rs"]
pub mod kbd;
#[path = "commands/keyboard/mod.rs"]
pub mod keyboard;
#[path = "commands/keymap/mod.rs"]
pub mod keymap;
#[path = "commands/kill_buffer/mod.rs"]
pub mod kill_buffer;
#[path = "commands/kmacro/mod.rs"]
pub mod kmacro;
pub(crate) mod lifecycle_hooks;
#[path = "commands/minibuffer/mod.rs"]
pub mod minibuffer;
pub(crate) mod process_hooks;
#[path = "commands/window_hooks/mod.rs"]
pub mod window_hooks;
pub(crate) use neovm_value::prefix;
#[path = "commands/register/mod.rs"]
pub mod register;
#[path = "commands/syntax_entries/mod.rs"]
pub mod syntax_entries;
#[path = "commands/system_entries/mod.rs"]
pub(crate) mod system_entries;
pub use crate::emacs_core::eval::data::textprop_entries;

// Display model, redisplay, and graphical/terminal surfaces.
pub use neovm_display::emacs_core::bidi_paragraph;
pub use neovm_display::emacs_core::chrome_dirty;
pub use neovm_display::emacs_core::display;
pub use neovm_display::emacs_core::display_host;
// The display-property decode moved into the eval manifest (stage-4 K2
// display_prop TD); the historical emacs_core path stays as a re-export for
// the display engine and window input code above eval.
pub use crate::emacs_core::eval::data::display_spec;
pub use neovm_display::emacs_core::display_subrs;
pub use neovm_display::emacs_core::display_when;
pub use neovm_display::emacs_core::dispnew;
pub use neovm_display::emacs_core::effect_profile;
pub use neovm_display::emacs_core::font;
pub use neovm_display::emacs_core::fontset;
pub use neovm_display::emacs_core::frame;
pub use neovm_display::emacs_core::frame_vars;
pub use neovm_display::emacs_core::hscroll;
pub use neovm_display::emacs_core::image;
pub use neovm_display::emacs_core::image_catalog;
pub use neovm_display::emacs_core::image_path;
pub use neovm_display::emacs_core::invisibility;
pub use neovm_display::emacs_core::menu;
pub use neovm_display::emacs_core::neo;
pub use neovm_display::emacs_core::shader_surface;
pub(crate) use neovm_display::emacs_core::sound;
pub use neovm_display::emacs_core::terminal;
pub use neovm_display::emacs_core::video;
pub use neovm_display::emacs_core::window_cmds;
pub use neovm_display::emacs_core::xdisp;
pub use neovm_display::emacs_core::xfaces;
pub use neovm_display::emacs_core::xwidget;
pub use neovm_edit::emacs_core::edit_host;

// Editor state and editing operations.
pub use neovm_edit::emacs_core::bookmark;
pub use neovm_edit::emacs_core::buffer;
pub use neovm_edit::emacs_core::buffer_vars;
pub use neovm_edit::emacs_core::case_encoding;
#[path = "editing/dired/mod.rs"]
pub mod dired;
pub use neovm_edit::emacs_core::display_metrics;
pub use neovm_edit::emacs_core::editfns;
pub use neovm_edit::emacs_core::indent;
pub use neovm_edit::emacs_core::marker;
pub use neovm_edit::emacs_core::mode;
pub use neovm_edit::emacs_core::navigation;
pub use neovm_edit::emacs_core::rect;
pub use neovm_edit::emacs_core::undo;
pub use neovm_edit::emacs_core::word_wrap;

// Lisp loading, documentation, and language-level facilities.
pub use neovm_eval::emacs_core::advice;
pub use neovm_eval::emacs_core::autoload;
pub use neovm_eval::emacs_core::cl_lib;
pub use neovm_eval::emacs_core::custom;
pub use neovm_eval::emacs_core::doc;
pub(crate) use neovm_eval::emacs_core::hook_runtime;
pub use neovm_eval::emacs_core::load;
pub use neovm_eval::emacs_core::lread;
pub use neovm_eval::emacs_core::print;
pub use neovm_eval::emacs_core::provide_coupled_vars;
pub use neovm_eval::emacs_core::reader;

// Native Lisp subroutines and their metadata.
pub mod builtins {
    pub use neovm_eval::emacs_core::builtins::*;
    // Split-era path restoration: the C14 compatibility manifest and the
    // core-owned tests reach these builtins through the historical
    // `emacs_core::builtins::<name>` path. Their implementations moved to
    // the owning lower crate; re-export them crate-internally (no public
    // surface change).
    #[cfg(test)]
    pub(crate) use neovm_display::emacs_core::frame::builtin_frame_bottom_divider_width;
    #[cfg(test)]
    pub(crate) use neovm_display::emacs_core::window_cmds::builtin_window_bottom_divider_width;
    #[cfg(test)]
    pub(crate) use neovm_display::emacs_core::xfaces::builtin_face_attributes_as_vector;
    #[cfg(test)]
    pub(crate) use neovm_system::emacs_core::filelock::{builtin_lock_file, builtin_unlock_file};
    #[cfg(test)]
    pub(crate) use neovm_value::strings_core::{
        lisp_string_char_at, lisp_string_char_codes, plain_str_to_lisp_string,
    };
    #[path = "subrs.rs"]
    mod subrs;
    // The localized builtins batch no longer exists in this compatibility
    // manifest (its declarations register through world_subr!); only the
    // catalog remains for the startup-order test.
    #[cfg(test)]
    pub(crate) use subrs::localized_subr_catalog;
    pub(crate) use subrs::register_subrs as init_builtins;
    pub use subrs::register_subrs;
}
pub use neovm_eval::emacs_core::builtins_extra;
pub use neovm_eval::emacs_core::floatfns;
pub use neovm_eval::emacs_core::fns;
pub use neovm_eval::emacs_core::misc;
pub(crate) use neovm_eval::emacs_core::subr;
pub use neovm_eval::emacs_core::subr_info;

// Generated Lisp-facing documentation tables.
pub use neovm_eval::emacs_core::doc_file;
pub use neovm_eval::emacs_core::subr_docs;
pub use neovm_eval::emacs_core::var_docs;

// Evaluator runtime, object model, VM, and persistence.
#[cfg(not(test))]
pub use neovm_value::alloc;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/alloc.rs"]
pub mod alloc;
pub use neovm_eval::emacs_core::bytecode;
pub mod data {
    // The data batch declarations live beside their implementations in
    // neovm-eval; the glob carries SUBRS/register_subrs to the catalog and
    // to the compatibility sequence.
    pub use neovm_eval::emacs_core::data::*;
}
pub use neovm_eval::emacs_core::debug_on_call;
pub use neovm_eval::emacs_core::defvar_bool;
pub use neovm_eval::emacs_core::defvar_object;
#[cfg(not(test))]
pub use neovm_value::error;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/error.rs"]
pub mod error;
pub use neovm_eval::emacs_core::eval;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/eval.rs"]
mod eval_tests;
#[cfg(not(test))]
pub use neovm_value::errors;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/errors.rs"]
pub mod errors;
#[cfg(not(test))]
pub use neovm_value::forward;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/forward.rs"]
pub mod forward;
pub use neovm_eval::emacs_core::gc_stats;
#[cfg(not(test))]
pub use neovm_value::hashtab;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/hashtab.rs"]
pub mod hashtab;
#[cfg(not(test))]
pub use neovm_value::intern;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/intern.rs"]
pub mod intern;
pub(crate) use neovm_edit::emacs_core::position;
pub use neovm_eval::emacs_core::jit;
pub use neovm_eval::emacs_core::owned_roots;
pub use neovm_eval::emacs_core::pdump;
pub(crate) use neovm_eval::emacs_core::runtime_identity;
pub use neovm_value::plist;
#[cfg(not(test))]
pub use neovm_value::symbol;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/symbol.rs"]
pub mod symbol;
pub use neovm_eval::emacs_core::threads;
#[cfg(not(test))]
pub use neovm_value::value;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/value.rs"]
pub mod value;
pub use neovm_eval::emacs_core::value_reader;

// Host integration, files, processes, networking, and platform support.
pub use neovm_system::emacs_core::c_features;
pub use neovm_system::emacs_core::callproc;
pub use neovm_system::emacs_core::cus_start_platform_vars;
pub(crate) use neovm_system::emacs_core::dbusbind;
pub use neovm_system::emacs_core::dynamic_module;
pub(crate) use neovm_system::emacs_core::environment;
/// GNU's errno-to-text boundary ([`errno::emacs_strerror`]).  Not a mirror
/// module -- there is no GNU `src/errno.c`; the function it ports lives in
/// `src/emacs.c`.  See the module docs for why the text cannot be Rust's
/// `io::Error` Display.
pub use neovm_system::emacs_core::errno;
#[path = "eval_hook_installers.rs"]
pub mod eval_hook_installers;
pub use neovm_system::emacs_core::fileio;
pub use neovm_system::emacs_core::filelock;
pub use neovm_system::emacs_core::host_input;
#[path = "load_boot.rs"]
pub mod load_boot;
pub(crate) use neovm_system::emacs_core::os_signal;
// The frontend's one seam into os_signal: GNU's xwidget re-claim of SIGCHLD
// after WebKit/WPE init. The rest of the module stays crate-private.
pub use neovm_system::emacs_core::os_signal::reclaim_child_signal;
pub use neovm_system::emacs_core::path_exec;
pub use neovm_system::emacs_core::perf_trace;
pub(crate) use neovm_system::emacs_core::platform_facts;
pub(crate) use neovm_system::emacs_core::post_image_init;
pub use neovm_system::emacs_core::process;
pub(crate) use neovm_system::emacs_core::shell_file_name;
pub(crate) use neovm_system::emacs_core::sqlite;
pub use neovm_system::emacs_core::timefns;
pub use neovm_system::emacs_core::timer;
pub(crate) use neovm_system::emacs_core::tls;
#[cfg(windows)]
pub(crate) use neovm_system::emacs_core::w32;
pub(crate) use neovm_system::emacs_core::wait;

// Character representation, coding, syntax, search, and structured text.
#[cfg(not(test))]
pub use neovm_value::boolvec;
#[cfg(test)]
#[path = "../../core_test_facades/emacs_core/boolvec.rs"]
pub mod boolvec;
pub use neovm_text::emacs_core::casefiddle;
pub use neovm_text::emacs_core::casetab;
pub use neovm_text::emacs_core::category;
pub use neovm_text::emacs_core::ccl;
pub use neovm_text::emacs_core::character;
pub use neovm_text::emacs_core::charset;
pub use neovm_text::emacs_core::chartable;
pub use neovm_text::emacs_core::coding;
pub use neovm_text::emacs_core::composite;
pub use neovm_text::emacs_core::format;
pub use neovm_text::emacs_core::json;
pub use neovm_text::emacs_core::regex;
pub use neovm_text::emacs_core::regex_emacs;
pub use neovm_text::emacs_core::search;
pub use neovm_value::emacs_char;
#[cfg(test)]
pub(crate) use neovm_value::heap_registry;
// The character<->byte position cache (GNU fns.c string_char_to_byte)
// moved into neovm-value with the stage-3 split (C12); the historical
// `emacs_core::string_pos_cache` paths keep resolving through this facade.
pub use neovm_edit::emacs_core::textprop;
pub use neovm_text::emacs_core::syntax;
pub use neovm_text::emacs_core::text_host;
pub use neovm_text::emacs_core::treesit;
pub use neovm_text::emacs_core::xml;

// Cross-subsystem and externally-shaped regression suites retain the
// `emacs_core` lexical parent while living beside the subsystem they cover.
#[path = "tests/compat_regressions/mod.rs"]
pub mod compat_regressions;
#[cfg(test)]
#[path = "tests/build_support/compile_main_rule_test.rs"]
mod compile_main_rule_test;
#[cfg(test)]
#[path = "tests/build_support/generated_lisp_test.rs"]
mod generated_lisp_test;
#[cfg(test)]
#[path = "tests/gnu_surface/defsym_symbols_test.rs"]
mod gnu_defsym_symbols_test;
#[cfg(test)]
#[path = "tests/gnu_surface/defvar_special_test.rs"]
mod gnu_defvar_special_test;
#[cfg(test)]
#[path = "tests/gnu_surface/reader_entry_point_intern_test.rs"]
mod gnu_reader_entry_point_intern_test;
#[cfg(test)]
#[path = "tests/gnu_surface/subr_test.rs"]
mod gnu_subr_surface_test;
#[cfg(test)]
#[path = "tests/gnu_thread_live_p_test.rs"]
mod gnu_thread_live_p_test;
#[cfg(test)]
#[path = "tests/gnu_thread_release_point_test.rs"]
mod gnu_thread_release_point_test;
#[cfg(test)]
#[cfg(test)]
#[path = "tests/moved_system/mod.rs"]
mod moved_system;

#[cfg(test)]
#[path = "tests/architecture/split_test_support_manifest_test.rs"]
mod split_test_support_manifest_test;
#[cfg(test)]
#[path = "../../core_tests/emacs_core/runtime/symbol/tests/function_regression_test.rs"]
mod symbol_function_regression_test;
#[cfg(test)]
#[cfg(test)]
#[path = "tests/architecture/symbol_id_guard_test.rs"]
mod symbol_id_guard_test;
#[cfg(test)]
#[path = "../../core_tests/emacs_core/runtime/symbol/tests/plist_regression_test.rs"]
mod symbol_plist_regression_test;
#[cfg(test)]
#[path = "../../core_tests/emacs_core/runtime/symbol/tests/redirect_regression_test.rs"]
mod symbol_redirect_regression_test;

#[cfg(test)]
#[path = "../../core_tests/emacs_core/runtime/symbol/tests/membership_census_test.rs"]
mod symbol_membership_census_test;

#[cfg(test)]
#[path = "tests/moved_eval/mod.rs"]
mod moved_eval_tests;

#[cfg(test)]
#[path = "tests/moved_display/mod.rs"]
mod moved_display_tests;

// Moved down with the evaluator (stage-4 W5/E13); the historical
// `crate::emacs_core::MenuBarPopupAnchor` path stays as a re-export.
#[cfg(test)]
pub(crate) use neovm_eval::emacs_core::MenuBarPopupAnchor;

// Re-export the main public API
pub use bytecode::{ByteCodeFunction, Vm as ByteVm};
pub use display_host::{
    DisplayHost, FrameIconRequest, GraphicalFaceAttribute, SelectionOwner, WindowsStandardIcon,
};
pub use edit_host::EditHost;
pub use error::EvalError;
pub use eval::{
    Context, GuiFrameFocusActivation, GuiFrameFocusTarget, GuiFrameHostRequest,
    InitialFrameBackground, MenuBarRebuildGeneration, MenuPresentation, PopupMenuEntry,
    PopupMenuRequest, ToolkitMenu,
};
pub use intern::SymId;
pub use print::{
    format_eval_result, format_eval_result_bytes_with_eval, format_eval_result_with_eval,
    print_value, print_value_bytes, print_value_bytes_with_eval, print_value_with_buffers,
    print_value_with_eval,
};
pub use symbol::Obarray;
pub use text_host::TextHost;
pub use value::{LambdaData, LambdaParams, Value, ValueKind, VecLikeType};

/// Convenience: parse and evaluate source code, returning the last form's value.
pub fn eval_source(input: &str) -> Result<Value, EvalError> {
    let mut evaluator = eval_hook_installers::new_context();
    evaluator.eval_str(input)
}

#[cfg(test)]
#[path = "tests/architecture/hidden_include_scan.rs"]
mod architecture_hidden_include_scan;

#[cfg(test)]
#[path = "tests/architecture/transmute_guard_test.rs"]
mod architecture_transmute_guard_test;

#[cfg(test)]
#[path = "tests/architecture/production_source_roots.rs"]
mod architecture_production_source_roots;

#[cfg(test)]
#[path = "tests/architecture/gnu_defsyms_generated_test.rs"]
mod architecture_gnu_defsyms_generated_test;

#[cfg(test)]
#[path = "tests/architecture/upper_subrs_generated_test.rs"]
mod architecture_upper_subrs_generated_test;

#[cfg(test)]
#[path = "tests/architecture/workspace_dependency_features_guard_test.rs"]
mod architecture_workspace_dependency_features_guard_test;

#[cfg(test)]
#[path = "tests/architecture/host_cfg_agreement_guard_test.rs"]
mod architecture_host_cfg_agreement_guard_test;

#[cfg(test)]
#[path = "tests/architecture/foreign_text_guard_test.rs"]
mod architecture_foreign_text_guard_test;

#[cfg(test)]
#[path = "tests/architecture/canonicalize_host_path_guard_test.rs"]
mod architecture_canonicalize_host_path_guard_test;

#[cfg(test)]
#[path = "tests/architecture/canonicalize_bypass_test.rs"]
mod architecture_canonicalize_bypass_test;

#[cfg(test)]
#[path = "tests/architecture/canonical_registration_trace_test.rs"]
mod architecture_canonical_registration_trace_test;

#[cfg(test)]
#[path = "tests/architecture/wreg_stage_trace_test.rs"]
mod architecture_wreg_stage_trace_test;

#[cfg(test)]
#[path = "tests/architecture/host_cfg_elisp_regression_test.rs"]
mod architecture_host_cfg_elisp_regression_test;

#[cfg(test)]
#[path = "tests/architecture/oracle_form_empty_binding_guard_test.rs"]
mod architecture_oracle_form_empty_binding_guard_test;

#[cfg(test)]
#[path = "tests/architecture/value_ref_guard_test.rs"]
mod architecture_value_ref_guard_test;

#[cfg(test)]
#[path = "tests/architecture/heap_capability_guard_test.rs"]
mod architecture_heap_capability_guard_test;

#[cfg(test)]
#[path = "tests/architecture/inline_boundary_test.rs"]
mod architecture_inline_boundary_test;

#[cfg(test)]
#[path = "tests/architecture/carrier_tls_class_test.rs"]
mod architecture_carrier_tls_class_test;

#[cfg(test)]
#[path = "tests/architecture/carrier_reset_funnel_guard_test.rs"]
mod architecture_carrier_reset_funnel_guard_test;

#[cfg(all(test, feature = "jit"))]
#[path = "tests/architecture/native_depth_reset_guard_test.rs"]
mod architecture_native_depth_reset_guard_test;

#[cfg(test)]
#[path = "tests/architecture/carrier_tls_reset_probe_test.rs"]
mod architecture_carrier_tls_reset_probe_test;

#[cfg(test)]
#[path = "tests/architecture/thread_local_owner_guard_test.rs"]
mod architecture_thread_local_owner_guard_test;

#[cfg(test)]
#[path = "tests/architecture/host_effect_guard_test.rs"]
mod architecture_host_effect_guard_test;

#[cfg(test)]
#[path = "tests/architecture/unsafe_shim_guard_test.rs"]
mod architecture_unsafe_shim_guard_test;

#[cfg(test)]
#[path = "tests/architecture/dead_string_tag_guard_test.rs"]
mod architecture_dead_string_tag_guard_test;

#[cfg(test)]
#[path = "tests/architecture/debug_assert_side_effect_guard_test.rs"]
mod architecture_debug_assert_side_effect_guard_test;

#[cfg(test)]
#[path = "tests/architecture/tracing_unbounded_print_guard_test.rs"]
mod architecture_tracing_unbounded_print_guard_test;

#[cfg(test)]
#[path = "tests/architecture/test_support_evidence_cfg_test.rs"]
mod architecture_test_support_evidence_cfg_test;

#[cfg(test)]
#[path = "tests/architecture/test_support_authority_fence_test.rs"]
mod architecture_test_support_authority_fence_test;

#[cfg(test)]
#[path = "tests/architecture/leaf_slot_writer_guard_test.rs"]
mod architecture_leaf_slot_writer_guard_test;

#[cfg(test)]
#[path = "tests/architecture/obarray_writer_raw_symbol_guard_test.rs"]
mod architecture_obarray_writer_raw_symbol_guard_test;

#[cfg(test)]
#[path = "tests/architecture/buffer_manager_view_ratchet_test.rs"]
mod architecture_buffer_manager_view_ratchet_test;

#[cfg(test)]
#[path = "tests/architecture/value_display_hook_guard_test.rs"]
mod architecture_value_display_hook_guard_test;

#[cfg(test)]
#[path = "tests/architecture/hook_walker_guard_test.rs"]
mod architecture_hook_walker_guard_test;

#[cfg(test)]
#[path = "tests/architecture/interval_syntax_mutation_guard_test.rs"]
mod architecture_interval_syntax_mutation_guard_test;

#[cfg(test)]
#[path = "tests/architecture/interval_plist_access_guard_test.rs"]
mod architecture_interval_plist_access_guard_test;

#[cfg(test)]
#[path = "tests/architecture/modification_lease_guard_test.rs"]
mod architecture_modification_lease_guard_test;

#[cfg(test)]
#[path = "tests/architecture/in_flight_registry_guard_test.rs"]
mod architecture_in_flight_registry_guard_test;

#[cfg(test)]
#[path = "tests/architecture/mac_x11_subrs_ratchet_test.rs"]
mod architecture_mac_x11_subrs_ratchet_test;

#[cfg(test)]
#[path = "tests/architecture/plist_head_seam_guard_test.rs"]
mod architecture_plist_head_seam_guard_test;

#[cfg(test)]
#[path = "tests/architecture/stopped_mark_adapter_guard_test.rs"]
mod architecture_stopped_mark_adapter_guard_test;

#[cfg(test)]
#[path = "tests/architecture/condition_snapshot_admission_guard_test.rs"]
mod architecture_condition_snapshot_admission_guard_test;

#[cfg(test)]
#[path = "tests/architecture/drop_unbind_guard_test.rs"]
mod architecture_drop_unbind_guard_test;

#[cfg(test)]
#[path = "tests/architecture/pdump_exhaustive_match_guard_test.rs"]
mod architecture_pdump_exhaustive_match_guard_test;

#[cfg(test)]
#[path = "tests/heap_registry_cross_heap_test.rs"]
mod heap_registry_cross_heap_test;
#[cfg(test)]
#[path = "tests/overlay_view_memo_gc_test.rs"]
mod overlay_view_memo_gc_test;
#[cfg(test)]
#[path = "tests/plist_collection_capture_test.rs"]
mod plist_collection_capture_test;

#[cfg(test)]
#[path = "tests/architecture/aot_abi_tag_history_guard_test.rs"]
mod architecture_aot_abi_tag_history_guard_test;

#[cfg(test)]
#[path = "tests/architecture/trybuild_os_lock_guard_test.rs"]
mod architecture_trybuild_os_lock_guard_test;

#[cfg(test)]
#[path = "tests/architecture/collection_reads_holders_guard_test.rs"]
mod architecture_collection_reads_holders_guard_test;

// Booted-Context tests re-homed from neovm-value (TEST-SUPPORT-DESIGN 1a,
// lead ruling 01:1xZ option A). Bodies/test names/assertions unchanged.
#[cfg(test)]
#[path = "tests/moved_value/mod.rs"]
mod moved_value;

// The string-position cache's regression children stayed in core with the
// stage-3 C12 move: they drive the evaluator's heap and activation machinery
// (Context, TaggedHeap, tls_scope), which the value layer cannot name.

#[cfg(test)]
#[path = "tests/architecture/parallel_exec_substrate_test.rs"]
mod architecture_parallel_exec_substrate_test;

#[cfg(test)]
#[path = "tests/architecture/era_turn_publish_guard_test.rs"]
mod architecture_era_turn_publish_guard_test;

#[cfg(test)]
#[path = "tests/architecture/deleted_owner_engine_guard_test.rs"]
mod architecture_deleted_owner_engine_guard_test;

#[cfg(test)]
#[path = "tests/moved_text/mod.rs"]
mod moved_text;

#[cfg(test)]
#[path = "tests/moved_edit/mod.rs"]
mod moved_edit;

#[cfg(all(test, feature = "jit"))]
#[path = "tests/architecture/bg_startup_defaults_test.rs"]
mod architecture_bg_startup_defaults_test;

#[cfg(test)]
#[path = "tests/architecture/orphan_test_guard_test.rs"]
mod architecture_orphan_test_guard_test;

#[cfg(test)]
#[path = "tests/architecture/legacy_jit_withdrawal_guard_test.rs"]
mod architecture_legacy_jit_withdrawal_guard_test;

#[cfg(test)]
#[path = "tests/architecture/parallel_poll_seam_guard_test.rs"]
mod architecture_parallel_poll_seam_guard_test;

#[cfg(test)]
#[path = "tests/architecture/parallel_cons_read_guard_test.rs"]
mod architecture_parallel_cons_read_guard_test;

#[cfg(test)]
#[path = "tests/architecture/itu_source_call_guard_test.rs"]
mod architecture_itu_source_call_guard_test;

#[cfg(test)]
#[path = "tests/architecture/source_frame_guard_test.rs"]
mod architecture_source_frame_guard_test;

#[cfg(test)]
#[path = "tests/architecture/cons_write_seal_guard_test.rs"]
mod architecture_cons_write_seal_guard_test;

#[cfg(test)]
#[path = "tests/architecture/detached_snapshot_funnel_guard_test.rs"]
mod architecture_detached_snapshot_funnel_guard_test;
#[cfg(test)]
#[path = "tests/architecture/rootless_turn_witness_guard_test.rs"]
mod architecture_rootless_turn_witness_guard_test;
#[cfg(test)]
#[path = "tests/architecture/test_scratch_guard_test.rs"]
mod architecture_test_scratch_guard_test;

#[cfg(test)]
#[path = "tests/architecture/test_scratch_repository_test.rs"]
mod architecture_test_scratch_repository_test;

#[cfg(test)]
#[path = "tests/architecture/qsbr_blocking_wait_guard_test.rs"]
mod architecture_qsbr_blocking_wait_guard_test;

#[cfg(test)]
#[path = "tests/architecture/wait_minimum_drain_guard_test.rs"]
mod architecture_wait_minimum_drain_guard_test;

#[cfg(test)]
#[path = "tests/architecture/sym_id_map_guard_test.rs"]
mod architecture_sym_id_map_guard_test;

#[cfg(test)]
#[path = "tests/architecture/chrome_metrics_seal_guard_test.rs"]
mod architecture_chrome_metrics_seal_guard_test;
