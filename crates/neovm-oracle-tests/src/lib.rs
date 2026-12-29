//! Oracle-backed Elisp parity tests.
#![allow(non_snake_case)]

// Keep the largest source trees as integration-test targets under `tests/` so
// release archives compile them in separate, memory-bounded rustc processes.

mod abbrev_comprehensive_patterns;
mod abs;
mod accessible_keymaps_semantics;
mod add;
mod advice;
mod after_command;
mod alist;
mod and;
mod aot_battery;
mod append_nconc_semantics;
mod apply;
mod aref_aset;
mod arithmetic;
mod arity_kinds;
mod ash_logand_logior_patterns;
mod assoc;
mod assq;
mod atimer_debug_availability_semantics;
mod auto_save_message_semantics;
mod autoload_semantics;
mod backquote;
mod backtrace_frame_semantics;
mod backup_file_name_strict_edge_semantics;
mod base64_semantics;
mod beginning_of_line;
mod bidi_string_semantics;
mod binding_forms_via_binary_semantics;
mod binding_scoping_deep_edge_semantics;
mod bitmap_spec_semantics;
mod bitwise;
mod bool;
mod boolean_helper_semantics;
mod bootstrap_library_require;
mod bootstrap_runtime_surface;
mod buffer;
mod buffer_calls_into_lisp;
mod bufferp_semantics;
mod button_semantics;
mod byte_operations_comprehensive;
mod bytecode_buffer_opcodes;
mod bytecode_obsolete_opcodes;
mod call_interactively;
mod call_shell_region_semantics;
#[cfg(test)]
#[path = "tests/callback_redefinition.rs"]
mod callback_redefinition;
mod called_interactively_semantics;
mod car_cdr_combinations;
mod car_safe;
mod case_convert_string_char_strict_edge_semantics;
mod catch;
mod change_group_semantics;
mod char;
mod charset;
mod charset_advanced;
mod cl;
#[cfg(test)]
#[path = "tests/cl2_overlay_move.rs"]
mod cl2_overlay_move;
#[cfg(test)]
#[path = "tests/cl2_overlay_move_collapse.rs"]
mod cl2_overlay_move_collapse;
mod clear_string_semantics;
mod closure;
mod coding;
mod combine_and_quote_strings_semantics;
mod command_loop_keyboard_semantics;
mod command_modes;
mod commandp_functionp_advanced;
mod common;
mod compare;
mod comparison;
mod comparison_advanced;
mod completion_basic_semantics;
mod completion_header_format_parity;
mod composition_font_shape;
mod compute_motion_composition_parity;
mod compute_motion_invisible_parity;
mod compute_motion_prevhpos_parity;
mod concat;
mod cond;
mod condition;
mod conditional_binding_macros_semantics;
mod cons_list_dotted_comprehensive;
mod cons_mutation_edge_semantics;
mod conversion_format_semantics;
mod copy;
mod count_lines_advanced;
mod count_lines_patterns;
mod coverage;
mod coverage_manifest;
mod current;
mod cus_start_platform_declarations;
mod cxxr_semantics;
mod data_construction_strict_edge_semantics;
mod dbus_inhibitor_lock_semantics;
mod debug_on_next_call;
mod decode_char_encode_char_advanced;
mod defalias_advanced;
mod defalias_fset_patterns;
mod default;
mod define;
mod defmacro;
mod defsym_obarray_census;
mod defun_comprehensive_patterns;
mod defvar;
mod defvar_bool_byte_boolean_vars;
mod defvar_doc_skip_markers;
mod defvar_int_declarations;
mod delayed_warning_semantics;
mod delete;
mod delq;
mod derived_mode_semantics;
mod directory;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round2_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round3_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round4_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round5_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round6_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round7_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round8_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round9_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round10_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round11_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round12_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round13_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round14_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round15_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round16_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round17_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round18_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round19_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round20_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round21_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round22_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round23_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round24_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round25_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round26_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round27_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round28_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round29_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round30_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round31_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round32_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round33_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round34_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round35_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round36_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round37_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round38_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round39_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round40_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round41_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round42_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round43_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round44_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round45_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round46_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round47_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round48_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round49_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round50_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round51_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round52_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round53_parity;
#[cfg(feature = "divergence-hunt-5")]
mod divergence_hunt_5_round54_parity;
mod divergence_hunt_parity;
mod dlet_semantics;
mod docstring_format_semantics;
mod documentation_dynamic_reload;
mod dolist;
mod dotimes;
mod dynamic;
mod eager_expansion_failure_semantics;
mod eieio_comprehensive;
mod eieio_spec_shim;
mod elt_aref_aset_patterns;
mod emacsorphanage_ov;
mod encode_decode_coding_advanced;
mod encoding_base64_via_binary_semantics;
mod end_of_line;
mod eq_eql_equal_edge_semantics;
mod equality;
mod erase_buffer_advanced;
mod erase_buffer_patterns;
mod error;
mod eval;
mod event;
mod executable_find_strict_edge_semantics;
mod expand_file_name_strict_edge_semantics;
mod expt_sqrt_log_patterns;
mod face_ref_semantics;
mod field_at_pos_semantics;
mod file;
mod file_name_encoding;
mod fillarray_advanced;
mod fillarray_operations;
mod final_gaps_strict_edge_semantics;
mod find_backup_file_name_strict_edge_semantics;
mod find_buffer_per_buffer;
mod find_buffer_semantics;
mod flatten_tree_semantics;
mod float_nan_misc_edge_semantics;
mod float_operations_comprehensive;
mod following_char_operations;
mod font_frame_driver_semantics;
mod font_get_glyphs_semantics;
mod font_otf_availability_semantics;
#[cfg(test)]
#[path = "fontset_repertory_test.rs"]
mod fontset_repertory;
mod form_source_sweep;
mod format;
mod forward;
mod frame;
mod fset_marker_alias_edge_semantics;
mod fset_symbol_function;
mod func_arity_semantics;
mod funcall;
mod funcall_apply_comprehensive;
mod function;
mod gap_size_parity;
mod garbage_collect_heapsize_parity;
#[cfg(test)]
mod gc_generational;
mod gc_scan_strict_edge_semantics;
#[cfg(test)]
#[path = "tests/gd_b_backtrace.rs"]
mod gd_b_backtrace;
#[cfg(test)]
#[path = "tests/gd_b_backtrace_raw.rs"]
mod gd_b_backtrace_raw;
#[cfg(test)]
#[path = "tests/gd_b_condition_var.rs"]
mod gd_b_condition_var;
#[cfg(test)]
#[path = "tests/gd_b_safe_call.rs"]
mod gd_b_safe_call;
#[cfg(test)]
#[path = "tests/gd_b_signal_room.rs"]
mod gd_b_signal_room;
#[cfg(test)]
#[path = "tests/gd_b_signals.rs"]
mod gd_b_signals;
mod gdh_coding_encode_semantics;
mod gdh_strconv_semantics;
mod generator_semantics;
mod generic_function_comprehensive;
mod get;
mod get_display_property_semantics;
mod global_local_keymap_semantics;
mod gnutls_available_parity;
mod gnutls_ciphers_parity;
mod goto_char;
mod goto_char_advanced;
mod hash;
mod hash_table_shared_dag;
mod help_c_file_parity;
mod help_doc_semantics;
mod history_semantics;
mod hook_mutation_semantics;
mod icon_type_semantics;
mod identity_operations;
mod r#if;
mod ignore_error_semantics;
mod image_feature_availability_semantics;
mod increment_compare_pred_strict_edge_semantics;
mod indent_to;
mod indirect_function;
#[cfg(test)]
mod inlined_call_semantics;
mod inotify_debug_availability_semantics;
mod inotify_public_semantics;
mod insert;
mod interaction_patterns_strict_edge_semantics;
mod interactive;
mod intern_concat_strict_edge_semantics;
mod intern_soft_advanced;
mod internal_event_symbol_advanced;
mod invisibility_spec_semantics;
#[cfg(unix)]
mod invocation_directory_chdir;
mod iso8601_semantics;
mod jit_builtin_leaves;
mod jit_call_frames;
#[cfg(test)]
#[path = "tests/jit_direct_observables.rs"]
mod jit_direct_observables;
mod jit_flonum_semantics;
#[cfg(test)]
#[path = "tests/jit_opt_semantics.rs"]
mod jit_opt_semantics;
mod jit_source_slots;
mod json_availability_semantics;
mod json_semantics;
mod kbd_event_advanced;
mod kbd_key_parse_edge_semantics;
mod key_description;
mod key_subr_meta_strict_edge_semantics;
mod keyboard_translate_semantics;
mod keymap;
mod labeled_restriction;
mod lambda_anonymous;
mod lambda_anonymous_advanced;
mod last;
mod lcms_feature_availability_semantics;
mod length_operations;
mod length_semantics;
mod r#let;
mod letrec_semantics;
mod lexical_binding_comprehensive;
mod lexical_bindings_in_native_code;
mod lexical_vs_dynamic_comprehensive;
mod line;
mod lisp_adv_constructs_via_binary_semantics;
mod lisp_constructs_via_binary_semantics;
mod list;
mod listify_key_sequence_semantics;
mod load_history_semantics;
mod load_suffixes_semantics;
mod locale_paper_parity;
mod locate_dominating_file_strict_edge_semantics;
mod locate_file_strict_edge_semantics;
mod log10_semantics;
mod looking_at_advanced;
mod looking_at_pos_strict_edge_semantics;
mod lookup_key_advanced;
mod lsh_semantics;
#[cfg(all(test, target_os = "macos"))]
mod macos_applescript;
#[cfg(all(test, target_os = "macos"))]
mod macos_background_daemon;
#[cfg(all(test, target_os = "macos"))]
mod macos_daemon_windows;
#[cfg(all(test, target_os = "macos"))]
mod macos_dock;
#[cfg(all(test, target_os = "macos"))]
mod macos_file_name_encoding;
#[cfg(all(test, target_os = "macos"))]
mod macos_frame_stacking;
#[cfg(target_os = "macos")]
mod macos_locale_environment;
#[cfg(all(test, target_os = "macos"))]
mod macos_process_attributes;
#[cfg(target_os = "macos")]
mod macos_startup_surface;
#[cfg(all(test, target_os = "macos"))]
mod macos_system_sleep;
mod macro_comprehensive_patterns;
mod macroexpand_advanced;
mod macrop_obarrayp_daemonp_semantics;
mod macrop_via_binary_semantics;
mod make;
mod map;
mod mapatoms_obarray_comprehensive;
mod mapc_operations;
mod mapcar;
mod mapcar_mapc_comprehensive;
mod mapconcat_advanced;
mod mapconcat_patterns;
mod maphash_patterns;
mod marker;
mod r#match;
mod matching_paren_advanced;
mod math;
mod max;
mod max_char_operations;
mod md5_list_error_parity;
mod md5_semantics;
mod measure_fontification;
mod member;
mod member_alist_semantics;
mod memory_info_parity;
mod memory_use_counts_exact;
mod memq;
mod merge_ordered_lists_semantics;
mod message_format_advanced;
mod min;
mod minibuffer_calls_into_lisp;
mod minibuffer_pool_identity;
mod minor_mode_mode_line_semantics;
mod misc_core_strict_edge_semantics;
mod misc_fill_strict_edge_semantics;
mod missing_subrs_batch_semantics;
mod modify_syntax_entry;
mod move_to_column_advanced;
mod move_to_column_patterns;
mod multibyte_string_comprehensive;
mod muted_errors_log;
mod mutex_lockfile_strict_edge_semantics;
mod narrow;
mod native_comp_available_semantics;
mod nbutlast_butlast_advanced;
mod nbutlast_butlast_semantics;
mod nconc;
mod next;
mod not;
mod nreverse;
mod nreverse_reverse_semantics;
mod nthcdr;
mod number;
mod obarray;
mod obarray_runtime_surface;
mod object_intervals_semantics;
mod oclosure;
mod oclosure_advanced;
mod or;
mod oracle_harness_semantics;
mod overlay_comprehensive_patterns;
mod overlay_helper_semantics;
mod package_eol_async_semantics;
mod parse_colon_path_strict_edge_semantics;
mod parse_time_semantics;
mod pcase_comprehensive_patterns;
mod pcase_switch_jump_table_semantics;
#[cfg(test)]
mod per_symbol_redefinition_semantics;
mod platform_host_semantics;
mod plist;
mod point;
mod pos_bol_eol_semantics;
mod pos_read_byte_strict_edge_semantics;
mod posix_ntake_keymap_final_strict_edge_semantics;
mod posn_object_semantics;
mod pp_semantics;
mod predicate_logic_comprehensive;
mod predicates;
mod primitive_function_p_semantics;
mod primitive_predicate_edge_semantics;
mod prin1_comprehensive_patterns;
mod prin1_to_string_advanced;
mod print_buffer_nested;
mod print_eval_strict_edge_semantics;
mod print_unreadable_binding;
mod process;
mod profiler_memory_semantics;
mod prog1;
mod prog1_prog2_advanced;
mod progn;
mod progress_reporter_semantics;
mod proper_list_predicates;
mod propertize_advanced;
mod propertize_func_narrow_edge_semantics;
mod property_list_advanced;
mod property_list_comprehensive;
mod property_list_predicate_walks;
mod provide_require_comprehensive;
mod purecopy_strict_edge_semantics;
mod put;
mod put_text_property_patterns;
mod random;
mod re;
mod read;
mod read_char_help_form;
mod readable_function_alias_semantics;
mod rectangle_semantics;
mod recursion;
mod redirect_debugging_output_semantics;
mod redisplay_error_trace;
mod regex_macroexpand_via_binary_semantics;
mod regex_parity_proptest;
mod regexp;
mod region_mark_semantics;
mod register_semantics;
mod remember_mouse_glyph_semantics;
mod remove_text_properties_patterns;
mod rename_buffer_patterns;
mod rename_file_strict_edge_semantics;
mod replace;
mod reverse;
mod ring_buffer_comprehensive;
mod ring_semantics;
mod run;
mod rx_semantics;
mod safe_length_operations;
mod safe_length_patterns;
mod save;
mod search;
mod secure_hash_semantics;
mod self_insert_command;
mod seq;
mod sequence;
mod sequencep;
mod set_buffer;
mod set_match_data_patterns;
mod setcar;
mod setcar_setcdr_advanced;
mod setcdr;
mod setq;
mod shell;
mod side_window_semantics;
mod signal;
mod signaling_function;
mod single_key_description_advanced;
mod skip;
mod sleep_for_semantics;
mod snarf_documentation_boundp_clause;
mod snarf_documentation_last_writer;
mod sort;
mod special;
mod split_string_advanced;
mod split_string_patterns;
mod string;
mod subr;
mod subr_doc_snarf_rules;
mod subr_surface_build_differences;
mod subst_char_in_string_comprehensive;
mod subst_char_in_string_semantics;
mod substitute_in_file_name_strict_edge_semantics;
mod substitute_key_definition_semantics;
mod substring;
mod suppress_keymap_semantics;
mod surface_diverges;
#[cfg(test)]
#[path = "swb_order_test.rs"]
mod swb_order;
mod symbol;
mod syntax;
mod sys_compat_semantics;
mod take;
mod temporary_file_directory_strict_edge_semantics;
mod text;
mod textprop_control_vars;
mod thing_at_point_api_semantics;
mod thing_at_point_comprehensive;
mod throw;
mod throw_unwind_strict_edge_semantics;
mod time_date_semantics;
mod timer_list_comprehensive;
mod tool_bar_system_style_parity;
mod transpose_command_semantics;
mod treesit_line_column_parity;
mod treesit_load_error_parity;
mod treesit_symbol_error_parity;
mod trigonometry;
mod trigonometry_advanced;
mod truncate_string_to_width_semantics;
mod tty_display_dimensions_semantics;
mod tty_frame_at_semantics;
mod r#type;
mod undo_core_semantics;
mod unless;
mod unwind;
mod upcase;
mod url;
mod use_map_buffer_swap_strict_edge_semantics;
mod value_order_semantics;
mod values_store_semantics;
mod variable_alias_semantics;
mod variable_cache_tier_semantics;
mod variable_watcher_semantics;
mod vconcat_advanced;
mod vconcat_operations;
mod vector;
mod version_semantics;
mod w32_x_server_parity;
mod warning_macro_semantics;
mod when;
mod when_unless_comprehensive;
mod where_is_nil_parity;
mod r#while;
mod window_calls_into_lisp;
mod window_live_geometry;
mod window_operations_comprehensive;
mod window_recenter_scroll_margin;
mod window_system_common_preload;
mod window_text_pixel_size_space_height;
mod window_tree_generative;
mod window_tree_primitive_semantics;
mod window_tree_shape_semantics;
mod window_unshow_buffer;
mod windowp_framep_semantics;
mod with;
mod word_motion;
mod wrapper_hook_semantics;
mod x_popup_position_forms;
mod xml_semantics;
mod yank_properties_semantics;
mod zlib_decompress_region_semantics;

#[cfg(test)]
#[path = "tests/gd_e_overlay_seams.rs"]
mod gd_e_overlay_seams;

#[cfg(test)]
#[path = "tests/gd_e_sort.rs"]
mod gd_e_sort;
