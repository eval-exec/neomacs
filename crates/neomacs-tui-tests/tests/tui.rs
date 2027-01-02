//! Every TUI pair test in one binary.
//!
//! Each former per-file integration binary became a module here: 37 separate
//! static links of neovm-core + Cranelift bought nothing that nextest needs -
//! it runs every test in its own process regardless. Keep new tests as modules
//! under tests/ and list them below.
#![cfg(unix)]

mod support;

mod after_string_motion_parity;

#[path = "vertical_motion_float_goal_985_oracle.rs"]
mod vertical_motion_float_goal_985_oracle;

#[path = "bidi_paragraph_direction_tui_oracle.rs"]
mod bidi_paragraph_direction_tui_oracle;
mod buffer_local_completion;
#[path = "cg_single_representation_oracle.rs"]
mod cg_single_representation_oracle;
mod coding_detection;
mod coding_save;
mod dual_width_fixed_pitch;
mod eob_overlay_motion;
#[path = "explicit_composition_extent_parity.rs"]
mod explicit_composition_extent_parity;
mod extended_keysyms;
#[path = "fontset_family_only_test.rs"]
mod fontset_family_only;
mod frame_bar_parameters;
mod frame_focus;
mod hosted_parallel_opt_in;
mod hscroll_left_mark_oracle;
mod idle_timer_output;
mod kill_emacs_shutdown;
#[path = "minibuffer_quit_cleanup.rs"]
mod minibuffer_quit_cleanup;
mod pixel_measurement;
#[path = "posn_grid_tui_oracle.rs"]
mod posn_grid_tui_oracle;
mod process_plist_isolation;
mod process_send_encoding;
mod remapped_default_blanks_oracle;
mod stalled_tls;
mod tty_deferred_bar_resize_oracle;
mod tty_emergency_escape;
mod tty_window_resize_remainder_oracle;

#[cfg(test)]
#[path = "mode_line_buffer_default_oracle.rs"]
mod mode_line_buffer_default_oracle;

#[cfg(test)]
#[path = "mode_line_min_width_boundary_oracle.rs"]
mod mode_line_min_width_boundary_oracle;

#[cfg(test)]
#[path = "redisplay_transitions.rs"]
mod redisplay_transitions;

#[path = "overlay_face_render.rs"]
mod overlay_face_render;
#[path = "overlay_window_view_oracle.rs"]
mod overlay_window_view_oracle;
#[path = "package_tui/mod.rs"]
mod package_tui;

#[path = "basic.rs"]
mod basic;
#[path = "buffers.rs"]
mod buffers;
#[path = "child_frames.rs"]
mod child_frames;
#[path = "command_loop_subreads.rs"]
mod command_loop_subreads;
#[path = "display_line_numbers.rs"]
mod display_line_numbers;
#[path = "editing.rs"]
mod editing;
#[path = "editing_motion.rs"]
mod editing_motion;
#[path = "eval_elisp.rs"]
mod eval_elisp;
#[path = "event_loop.rs"]
mod event_loop;
#[path = "face_color_test.rs"]
mod face_color_test;
#[path = "face_parity.rs"]
mod face_parity;
#[path = "files_dired.rs"]
mod files_dired;
#[path = "force_start_point_clamp_oracle.rs"]
mod force_start_point_clamp_oracle;
#[path = "force_window_update.rs"]
mod force_window_update;
#[path = "frame_visibility.rs"]
mod frame_visibility;
#[path = "help_describe.rs"]
mod help_describe;
#[path = "ibuffer.rs"]
mod ibuffer;
#[path = "image_svg_animation.rs"]
mod image_svg_animation;
#[path = "input_methods.rs"]
mod input_methods;
#[path = "issue_140_hscroll.rs"]
mod issue_140_hscroll;
#[path = "issue_170_centered_buffer.rs"]
mod issue_170_centered_buffer;
#[path = "issue_249_special_key_bindings.rs"]
mod issue_249_special_key_bindings;
#[path = "issue_254.rs"]
mod issue_254;
#[path = "issue_383_dashboard_banner.rs"]
mod issue_383_dashboard_banner;
#[path = "issue_445.rs"]
mod issue_445;
#[path = "issue_445_ibuffer_filter_groups.rs"]
mod issue_445_ibuffer_filter_groups;
#[path = "issue_446_align_to_hscroll.rs"]
mod issue_446_align_to_hscroll;
#[path = "issue_470.rs"]
mod issue_470;
#[path = "issue_621_mouse_drag_selection.rs"]
mod issue_621_mouse_drag_selection;
mod issue_640_long_lines;

// N4 (peer 6163): paired TTY drop-down menu grid.
#[path = "issue_1057_nested_redisplay_prompt_oracle.rs"]
mod issue_1057_nested_redisplay_prompt_oracle;
#[path = "issue_1530_backward_scroll_invisible_oracle.rs"]
mod issue_1530_backward_scroll_invisible_oracle;
#[path = "issue_654_centered_cursor.rs"]
mod issue_654_centered_cursor;
#[path = "issue_656_kill_minibuffer.rs"]
mod issue_656_kill_minibuffer;
#[path = "issue_658_eval_buffer_shorthands.rs"]
mod issue_658_eval_buffer_shorthands;
#[path = "issue_660_mouse_position_in_root_frame.rs"]
mod issue_660_mouse_position_in_root_frame;
#[path = "issue_898_scroll_margin_eob.rs"]
mod issue_898_scroll_margin_eob;
#[path = "issue_909_scroll_line_parity.rs"]
mod issue_909_scroll_line_parity;
#[path = "issue_913_invisible_ellipsis_cursor_parity.rs"]
mod issue_913_invisible_ellipsis_cursor_parity;
#[path = "issue_914_scroll_paging_oracle.rs"]
mod issue_914_scroll_paging_oracle;
#[path = "issue_941_folded_display_string_cursor_parity.rs"]
mod issue_941_folded_display_string_cursor_parity;
#[path = "mark_region_fill.rs"]
mod mark_region_fill;
#[path = "menu_bar.rs"]
mod menu_bar;
#[path = "minibuffer_barrier.rs"]
mod minibuffer_barrier;
#[path = "minibuffer_line.rs"]
mod minibuffer_line;
#[path = "minor_mode_order_repro.rs"]
mod minor_mode_order_repro;
#[path = "mode_line_eval_count_oracle.rs"]
mod mode_line_eval_count_oracle;
#[cfg(test)]
#[path = "mode_line_gc_lifetime_oracle.rs"]
mod mode_line_gc_lifetime_oracle;
#[cfg(test)]
#[path = "mode_line_numeric_padding_oracle.rs"]
mod mode_line_numeric_padding_oracle;
mod mode_line_percent_input_oracle;
mod mode_line_point_oracle;
#[path = "mode_line_string_oracle.rs"]
mod mode_line_string_oracle;
#[path = "modes.rs"]
mod modes;
#[path = "mx_suggestion.rs"]
mod mx_suggestion;
#[path = "org.rs"]
mod org;
#[cfg(test)]
#[path = "posn_current_matrix_clear_oracle.rs"]
mod posn_current_matrix_clear_oracle;
#[cfg(test)]
#[path = "posn_object_extent_oracle.rs"]
mod posn_object_extent_oracle;
#[path = "pre_redisplay_function_oracle.rs"]
mod pre_redisplay_function_oracle;
#[path = "programming.rs"]
mod programming;
#[path = "project.rs"]
mod project;
#[path = "raw_terminal_snapshot_test.rs"]
mod raw_terminal_snapshot_test;
#[path = "redisplay_display_vars.rs"]
mod redisplay_display_vars;
#[cfg(test)]
#[path = "redisplay_hook_order_oracle.rs"]
mod redisplay_hook_order_oracle;
#[cfg(test)]
#[path = "redisplay_hook_transfer_oracle.rs"]
mod redisplay_hook_transfer_oracle;
#[cfg(test)]
#[path = "redisplay_retry_tty_oracle.rs"]
mod redisplay_retry_tty_oracle;
#[path = "registers_bookmarks.rs"]
mod registers_bookmarks;
#[path = "replace_sort.rs"]
mod replace_sort;
#[path = "saving_insert.rs"]
mod saving_insert;
#[path = "scroll_bar_tty.rs"]
mod scroll_bar_tty;
#[path = "search.rs"]
mod search;
#[path = "send_string_to_terminal.rs"]
mod send_string_to_terminal;
#[path = "shell_compile.rs"]
mod shell_compile;
#[path = "source_navigation.rs"]
mod source_navigation;
mod spacemacs_boot;
mod split_window_fill_oracle;
#[path = "startup_terminal_initialization.rs"]
mod startup_terminal_initialization;
#[path = "strict_cluster_invisible.rs"]
mod strict_cluster_invisible;
#[path = "strict_grid.rs"]
mod strict_grid;
#[path = "tty_color_index.rs"]
mod tty_color_index;
#[path = "tty_input.rs"]
mod tty_input;
#[path = "tty_menu_grid_oracle.rs"]
mod tty_menu_grid_oracle;
mod tty_menu_look_oracle;
mod tty_menu_mouse_oracle;
#[path = "tty_menu_panes_oracle.rs"]
mod tty_menu_panes_oracle;
#[path = "tty_mode_strings.rs"]
mod tty_mode_strings;

// N1 (peer 6385): the probe row after an overlay tick makes a window
// outdated for GNU's matrix-reuse predicate.
#[path = "p640n1_probe_row_oracle.rs"]
mod p640n1_probe_row_oracle;
#[cfg(test)]
#[path = "tty_relay.rs"]
mod tty_relay;
#[path = "tty_tab_bar_face.rs"]
mod tty_tab_bar_face;
#[path = "window_divider_overlay_arrow.rs"]
mod window_divider_overlay_arrow;
#[path = "window_end_oracle.rs"]
mod window_end_oracle;
#[path = "windows_tabs.rs"]
mod windows_tabs;
#[path = "wrapped_line_recenter_oracle.rs"]
mod wrapped_line_recenter_oracle;

#[path = "gnu_redisplay_mutation_oracle.rs"]
mod gnu_redisplay_mutation_oracle;

#[cfg(test)]
#[path = "redisplay_mini_source_start_oracle.rs"]
mod redisplay_mini_source_start_oracle;

mod font_coverage;

#[path = "minibuffer_selected_window.rs"]
mod minibuffer_selected_window;
mod treesit_debug_mode_line;

mod encoded_file;
mod mode_line_element_attribution_oracle;

#[path = "r2_real_cn_intervals_oracle.rs"]
mod r2_real_cn_intervals_oracle;

#[path = "issue_702_collapsed_newline_parity.rs"]
mod issue_702_collapsed_newline_parity;
#[path = "issue_702_truncated_margin_parity.rs"]
mod issue_702_truncated_margin_parity;

#[path = "issue_860_display_table_newline_parity.rs"]
mod issue_860_display_table_newline_parity;
#[path = "issue_937_dead_frame_oracle.rs"]
mod issue_937_dead_frame_oracle;
#[path = "issue_952_empty_display_vector_motion_oracle.rs"]
mod issue_952_empty_display_vector_motion_oracle;

#[path = "tab_stop_list_display_tui_oracle.rs"]
mod tab_stop_list_display_tui_oracle;

#[path = "continuation_window_start_oracle.rs"]
mod continuation_window_start_oracle;

#[path = "redisplay_swallow_events_oracle.rs"]
mod redisplay_swallow_events_oracle;

#[path = "issue_963_overlay_string_posn_tui_oracle.rs"]
mod issue_963_overlay_string_posn_tui_oracle;

#[path = "command_error_log_oracle.rs"]
mod command_error_log_oracle;
#[path = "prefix_echo_oracle.rs"]
mod prefix_echo_oracle;
#[path = "terminal_bell_oracle.rs"]
mod terminal_bell_oracle;
#[path = "tty_face_attrs_oracle.rs"]
mod tty_face_attrs_oracle;
mod wrapped_tab_oracle;
