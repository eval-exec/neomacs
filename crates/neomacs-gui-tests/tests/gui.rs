//! Every GUI integration suite in one test binary.
//!
//! native_display stays a separate target: the native display contract
//! selects it with --test. Each former per-file binary linked the display
//! stack again; nextest runs every test in its own process.

#[path = "braille_blank.rs"]
mod braille_blank;

#[path = "buffer_local_completion.rs"]
mod buffer_local_completion;

#[path = "child_frame_animation.rs"]
mod child_frame_animation;

#[path = "child_frame_position.rs"]
mod child_frame_position;

#[path = "child_frame_sizing.rs"]
mod child_frame_sizing;

#[path = "clatter_notification.rs"]
mod clatter_notification;

#[path = "clear_face_cache_font_survival.rs"]
mod clear_face_cache_font_survival;

#[path = "position_query_fontification_extent.rs"]
mod position_query_fontification_extent;

#[path = "close_confirmation.rs"]
mod close_confirmation;

#[path = "coding_detection.rs"]
mod coding_detection;

#[path = "category_cursor_oracle.rs"]
mod category_cursor_oracle;

#[path = "coding_save.rs"]
mod coding_save;

#[path = "ctxmenu_popup_gui_oracle.rs"]
mod ctxmenu_popup_gui_oracle;
#[path = "popup_menu_grab_gui_oracle.rs"]
mod popup_menu_grab_gui_oracle;

#[path = "colrv1_emoji.rs"]
mod colrv1_emoji;

#[path = "commit_editing.rs"]
mod commit_editing;

#[path = "compact_frame_geometry.rs"]
mod compact_frame_geometry;

#[path = "bidi_gui_cursor_785_oracle.rs"]
mod bidi_gui_cursor_785_oracle;
#[path = "bidi_gui_zero_width_785_oracle.rs"]
mod bidi_gui_zero_width_785_oracle;
#[path = "bidi_paragraph_direction_785_r2_gui_oracle.rs"]
mod bidi_paragraph_direction_785_r2_gui_oracle;
#[path = "composite_shaping_785_gui_oracle.rs"]
mod composite_shaping_785_gui_oracle;
#[path = "composition_gstring_metrics_n_orphan.rs"]
mod composition_gstring_metrics_n_orphan;
#[path = "composition_narrow_visible_cache.rs"]
mod composition_narrow_visible_cache;
#[path = "composition_retry_folded_buffer.rs"]
mod composition_retry_folded_buffer;

#[path = "agent_shell_source.rs"]
mod agent_shell_source;

#[path = "chrome_source_acceptance.rs"]
mod chrome_source_acceptance;

#[path = "org_indent_convergence_927_gui_oracle.rs"]
mod org_indent_convergence_927_gui_oracle;

#[path = "config_env_boot.rs"]
mod config_env_boot;

#[path = "distant_foreground_gui_oracle.rs"]
mod distant_foreground_gui_oracle;

#[path = "tetris_xpm_color_symbols_gui_oracle.rs"]
mod tetris_xpm_color_symbols_gui_oracle;

#[path = "desktop_font_startup.rs"]
mod desktop_font_startup;

#[path = "desktop_font_updates.rs"]
mod desktop_font_updates;

#[path = "wayland_font_raster.rs"]
mod wayland_font_raster;

#[path = "cursor_geometry_telemetry.rs"]
mod cursor_geometry_telemetry;

#[path = "ctl_char_posn_gui_oracle.rs"]
mod ctl_char_posn_gui_oracle;
#[path = "cursor_row_walk_gui_oracle.rs"]
mod cursor_row_walk_gui_oracle;
#[cfg(target_os = "linux")]
#[path = "issue_1036_cyrillic_realized_fontset_gui_oracle.rs"]
mod issue_1036_cyrillic_realized_fontset_gui_oracle;

#[path = "fontset_charset_property_and_ascii_fallback_gui_oracle.rs"]
mod fontset_charset_property_and_ascii_fallback_gui_oracle;
#[path = "issue_913_invisible_ellipsis_cursor_gui_oracle.rs"]
mod issue_913_invisible_ellipsis_cursor_gui_oracle;
#[path = "issue_941_folded_display_string_cursor_gui_oracle.rs"]
mod issue_941_folded_display_string_cursor_gui_oracle;
#[path = "issue_941_n4_bidi_cursor_gui_oracle.rs"]
mod issue_941_n4_bidi_cursor_gui_oracle;
#[path = "issue_964_fontset_reorder_gui_oracle.rs"]
mod issue_964_fontset_reorder_gui_oracle;

#[path = "bidi_lines_gui_oracle.rs"]
mod bidi_lines_gui_oracle;
#[path = "frame_font_parameter_gui_oracle.rs"]
mod frame_font_parameter_gui_oracle;
#[path = "posn_at_point_gui_oracle.rs"]
mod posn_at_point_gui_oracle;
#[path = "posn_grid_gui_oracle.rs"]
mod posn_grid_gui_oracle;

#[path = "header_line_recenter_gui_oracle.rs"]
mod header_line_recenter_gui_oracle;

#[path = "header_line_svg_height_gui_oracle.rs"]
mod header_line_svg_height_gui_oracle;

#[path = "tall_point_row_scroll_gui_oracle.rs"]
mod tall_point_row_scroll_gui_oracle;

#[path = "dead_frame_primitives_gui_oracle.rs"]
mod dead_frame_primitives_gui_oracle;
#[path = "delete_surrogate_minibuffer_frame_gui_oracle.rs"]
mod delete_surrogate_minibuffer_frame_gui_oracle;
#[path = "font_backend_parameter_gui_oracle.rs"]
mod font_backend_parameter_gui_oracle;
#[path = "font_family_list_composition_gui_oracle.rs"]
mod font_family_list_composition_gui_oracle;
#[path = "font_parameter_origin_gui_oracle.rs"]
mod font_parameter_origin_gui_oracle;
#[path = "frame_minibuffer_parameter_gui_oracle.rs"]
mod frame_minibuffer_parameter_gui_oracle;
#[path = "gui_synchronous_bar_resize_oracle.rs"]
mod gui_synchronous_bar_resize_oracle;
#[path = "gui_window_resize_remainder_oracle.rs"]
mod gui_window_resize_remainder_oracle;
#[path = "macos_applescript_oracle.rs"]
mod macos_applescript_oracle;
#[path = "macos_daemon_gui_oracle.rs"]
mod macos_daemon_gui_oracle;
#[path = "macos_delete_keys_oracle.rs"]
mod macos_delete_keys_oracle;
#[path = "macos_dock_oracle.rs"]
mod macos_dock_oracle;
#[path = "macos_frame_geometry_oracle.rs"]
mod macos_frame_geometry_oracle;
#[path = "macos_frame_stacking_oracle.rs"]
mod macos_frame_stacking_oracle;
#[path = "macos_make_frame_geometry_oracle.rs"]
mod macos_make_frame_geometry_oracle;
#[path = "macos_move_frame_functions_oracle.rs"]
mod macos_move_frame_functions_oracle;
#[path = "macos_negative_position_oracle.rs"]
mod macos_negative_position_oracle;
#[path = "macos_ns_appearance_titlebar.rs"]
mod macos_ns_appearance_titlebar;
#[path = "macos_parent_frame_oracle.rs"]
mod macos_parent_frame_oracle;
#[path = "macos_raise_frame_oracle.rs"]
mod macos_raise_frame_oracle;
#[path = "macos_services_oracle.rs"]
mod macos_services_oracle;
#[path = "macos_undecorated_oracle.rs"]
mod macos_undecorated_oracle;
#[path = "monitor_workarea_x11_gui_oracle.rs"]
mod monitor_workarea_x11_gui_oracle;
#[path = "scroll_paging_914_gui_oracle.rs"]
mod scroll_paging_914_gui_oracle;
#[path = "windows_frame_stacking_gui_oracle.rs"]
mod windows_frame_stacking_gui_oracle;
#[path = "x11_frame_stacking_gui_oracle.rs"]
mod x11_frame_stacking_gui_oracle;

#[path = "vertical_motion_pixel_goal_985.rs"]
mod vertical_motion_pixel_goal_985;

#[path = "set_window_buffer_order_swb.rs"]
mod set_window_buffer_order_swb;

#[path = "icon_type_gui_oracle.rs"]
mod icon_type_gui_oracle;

// Only the Linux desktop-font suites (which pin a Linux font package) use
// this helper; compiling it on other hosts is dead code.
#[cfg(target_os = "linux")]
#[path = "desktop_font_pins.rs"]
mod desktop_font_pins;

#[path = "display_line_numbers.rs"]
mod display_line_numbers;

#[path = "display_var_fingerprint_gui_oracle.rs"]
mod display_var_fingerprint_gui_oracle;

#[path = "display_var_let_cache_gui_oracle.rs"]
mod display_var_let_cache_gui_oracle;

#[path = "display_window_geometry.rs"]
mod display_window_geometry;

#[path = "eof_scrolling.rs"]
mod eof_scrolling;

#[path = "dual_width_fixed_pitch.rs"]
mod dual_width_fixed_pitch;

#[path = "eob_overlay_motion.rs"]
mod eob_overlay_motion;

#[path = "eval_buffer_shorthands_gui_oracle.rs"]
mod eval_buffer_shorthands_gui_oracle;

#[path = "extended_keysyms.rs"]
mod extended_keysyms;

#[path = "face_background_mode_gui_oracle.rs"]
mod face_background_mode_gui_oracle;

#[path = "merged_face_attributes_gui_oracle.rs"]
mod merged_face_attributes_gui_oracle;

#[path = "failed_image_display_oracle.rs"]
mod failed_image_display_oracle;

#[path = "fill_column_stipple.rs"]
mod fill_column_stipple;

#[path = "indent_bars_stipple.rs"]
mod indent_bars_stipple;

#[path = "font_coverage.rs"]
mod font_coverage;

#[path = "cjk_scroll_font_has_char_gui_oracle.rs"]
mod cjk_scroll_font_has_char_gui_oracle;

#[path = "font_fallback_composite_ink.rs"]
mod font_fallback_composite_ink;

#[path = "font_family_fallback.rs"]
mod font_family_fallback;

#[path = "font_name_pattern_resize.rs"]
mod font_name_pattern_resize;

#[path = "font_open_gui_oracle.rs"]
mod font_open_gui_oracle;

#[path = "fontset_spec_size_gui_oracle.rs"]
mod fontset_spec_size_gui_oracle;

#[path = "fontset_rescale_owner_gui_oracle.rs"]
mod fontset_rescale_owner_gui_oracle;

#[path = "color_resolution_gui_oracle.rs"]
mod color_resolution_gui_oracle;

#[path = "font_listing_gui_oracle.rs"]
mod font_listing_gui_oracle;

#[path = "font_otf_spec_selection.rs"]
mod font_otf_spec_selection;

#[path = "fontset_han_repertory.rs"]
mod fontset_han_repertory;

#[path = "frame_bar_parameters.rs"]
mod frame_bar_parameters;

#[path = "frame_resize_oracle.rs"]
mod frame_resize_oracle;

#[path = "cursor_focus_gui_oracle.rs"]
mod cursor_focus_gui_oracle;

#[path = "coding_mnemonic_gui_oracle.rs"]
mod coding_mnemonic_gui_oracle;
#[path = "frame_cursor_color_gui_oracle.rs"]
mod frame_cursor_color_gui_oracle;
#[path = "frame_cursor_type_gui_oracle.rs"]
mod frame_cursor_type_gui_oracle;
#[path = "frame_native_title_gui_oracle.rs"]
mod frame_native_title_gui_oracle;
#[path = "window_identity_gui_oracle.rs"]
mod window_identity_gui_oracle;

#[path = "drag_selection_motion_gui_oracle.rs"]
mod drag_selection_motion_gui_oracle;

#[path = "frame_text_height_gui_oracle.rs"]
mod frame_text_height_gui_oracle;

#[path = "face_geometry_x11_oracle.rs"]
mod face_geometry_x11_oracle;

#[path = "startup_clipboard_quiet.rs"]
mod startup_clipboard_quiet;

#[path = "tab_bar_hide_gui_oracle.rs"]
mod tab_bar_hide_gui_oracle;

#[path = "tab_bar_height_gui_oracle.rs"]
mod tab_bar_height_gui_oracle;

#[path = "tab_stop_list_display_gui_oracle.rs"]
mod tab_stop_list_display_gui_oracle;

#[path = "gif_disposal_oracle.rs"]
mod gif_disposal_oracle;

#[path = "glyph_coverage.rs"]
mod glyph_coverage;

#[path = "golden_emoji_sheet.rs"]
mod golden_emoji_sheet;

#[path = "harness_contract.rs"]
mod harness_contract;

#[path = "idle_timer_output.rs"]
mod idle_timer_output;

#[path = "integer_width.rs"]
mod integer_width;

#[path = "recenter_box_drawing.rs"]
mod recenter_box_drawing;

#[path = "interaction_geometry.rs"]
mod interaction_geometry;

#[path = "issue_417_startup.rs"]
mod issue_417_startup;

#[path = "issue_582_fullscreen.rs"]
mod issue_582_fullscreen;

#[path = "issue_621_mouse_drag_selection_gui_oracle.rs"]
mod issue_621_mouse_drag_selection_gui_oracle;

#[path = "kill_minibuffer_window_gui_oracle.rs"]
mod kill_minibuffer_window_gui_oracle;

#[path = "ligature_compose.rs"]
mod ligature_compose;

#[path = "macos_fontset_info_oracle.rs"]
mod macos_fontset_info_oracle;
#[cfg(all(target_os = "macos", feature = "local-host-tests"))]
#[path = "macos_native_menus.rs"]
mod macos_native_menus;
#[path = "macos_startup_geometry_oracle.rs"]
mod macos_startup_geometry_oracle;
#[path = "macos_string_newline_edit_oracle.rs"]
mod macos_string_newline_edit_oracle;

#[path = "macos_menu_bar_oracle.rs"]
mod macos_menu_bar_oracle;
#[path = "macos_tool_bar_oracle.rs"]
mod macos_tool_bar_oracle;

#[path = "minibuffer_line_gui.rs"]
mod minibuffer_line_gui;

#[path = "minibuffer_selected_window.rs"]
mod minibuffer_selected_window;

#[path = "mini_query_geometry_gui_oracle.rs"]
mod mini_query_geometry_gui_oracle;

#[path = "mouse_absolute_divider_drag_gui_oracle.rs"]
mod mouse_absolute_divider_drag_gui_oracle;

#[path = "mouse_face_redraw.rs"]
mod mouse_face_redraw;

#[path = "mouse_position_in_root_frame_gui_oracle.rs"]
mod mouse_position_in_root_frame_gui_oracle;

#[path = "native_frame_focus.rs"]
mod native_frame_focus;

#[path = "word_wrap_cursor.rs"]
mod word_wrap_cursor;

#[path = "native_menus.rs"]
mod native_menus;

#[path = "native_scrolling.rs"]
mod native_scrolling;

#[cfg(all(target_os = "linux", feature = "native-video-validation"))]
#[path = "native_video_validation.rs"]
mod native_video_validation;

#[path = "compositor_chosen_size_oracle.rs"]
mod compositor_chosen_size_oracle;

#[path = "neomacsclient_frames.rs"]
mod neomacsclient_frames;

#[path = "org_line_spacing.rs"]
mod org_line_spacing;

#[path = "org_silent_selection.rs"]
mod org_silent_selection;

#[path = "line_pixel_height_hscroll_gui_oracle.rs"]
mod line_pixel_height_hscroll_gui_oracle;
#[path = "pixel_measurement.rs"]
mod pixel_measurement;

#[path = "prefix_help.rs"]
mod prefix_help;

#[path = "present_contract.rs"]
mod present_contract;

#[path = "process_plist_isolation.rs"]
mod process_plist_isolation;

#[path = "process_send_encoding.rs"]
mod process_send_encoding;

#[path = "real_gui_smoke.rs"]
mod real_gui_smoke;

#[path = "resize_presentation.rs"]
mod resize_presentation;

#[cfg(windows)]
#[path = "windows_border_drag.rs"]
mod windows_border_drag;

#[path = "right_clipped_replacement_gui_oracle.rs"]
mod right_clipped_replacement_gui_oracle;

#[path = "scroll_bar_gui_oracle.rs"]
mod scroll_bar_gui_oracle;

#[path = "shift_selection.rs"]
mod shift_selection;

#[path = "stalled_tls.rs"]
mod stalled_tls;

#[path = "startup_failure.rs"]
mod startup_failure;

#[path = "startup_image_cache.rs"]
mod startup_image_cache;

#[path = "startup_user_settings.rs"]
mod startup_user_settings;

#[path = "svg_animation.rs"]
mod svg_animation;

#[path = "svg_tag_font_remapping.rs"]
mod svg_tag_font_remapping;

#[path = "telega_fixture_gui.rs"]
mod telega_fixture_gui;

#[path = "terminal_identity.rs"]
mod terminal_identity;

#[path = "thin_only_font.rs"]
mod thin_only_font;

#[path = "treesit_debug_mode_line.rs"]
mod treesit_debug_mode_line;

#[path = "window_chrome.rs"]
mod window_chrome;

#[path = "x11_presentation.rs"]
mod x11_presentation;

#[path = "xpm_named_colors.rs"]
mod xpm_named_colors;

#[cfg(target_os = "linux")]
#[path = "wayland_readiness.rs"]
mod wayland_readiness;

#[cfg(target_os = "linux")]
#[path = "wayland_shm_pool_growth.rs"]
mod wayland_shm_pool_growth;

#[path = "category_word_wrap.rs"]
mod category_word_wrap;

#[path = "printer_quit.rs"]
mod printer_quit;

#[path = "line_number_scaled_cursor.rs"]
mod line_number_scaled_cursor;

#[path = "desktop_text_scaling.rs"]
mod desktop_text_scaling;

#[path = "font_hinting_weight.rs"]
mod font_hinting_weight;

#[path = "image_api_parity.rs"]
mod image_api_parity;

#[path = "font_hinting_advances.rs"]
mod font_hinting_advances;

#[cfg(target_os = "linux")]
#[path = "presentation_pacing_receipts.rs"]
mod presentation_pacing_receipts;

#[cfg(target_os = "linux")]
#[path = "display_debug_dump.rs"]
mod display_debug_dump;

#[cfg(all(target_os = "linux", feature = "local-host-tests"))]
#[path = "disabled_effects_idle.rs"]
mod disabled_effects_idle;

#[path = "timing_assertion_ratchet.rs"]
mod timing_assertion_ratchet;

#[cfg(target_os = "linux")]
#[path = "wayland_drag_selection.rs"]
mod wayland_drag_selection;

#[cfg(target_os = "linux")]
#[path = "file_drop_gui_oracle.rs"]
mod file_drop_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "redisplay_retry_gui_oracle.rs"]
mod redisplay_retry_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "cg_single_representation_gui_oracle.rs"]
mod cg_single_representation_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "s3b_lift_gate_gui.rs"]
mod s3b_lift_gate_gui;

#[cfg(target_os = "linux")]
#[path = "s3b_lift_gate_7b_cg_busy_worker.rs"]
mod s3b_lift_gate_7b_cg_busy_worker;

#[cfg(target_os = "linux")]
#[path = "set_frame_size_sync_gui_oracle.rs"]
mod set_frame_size_sync_gui_oracle;

#[path = "optional_scroll_bar_defaults_gui_oracle.rs"]
mod optional_scroll_bar_defaults_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "font_get_glyphs_gui_oracle.rs"]
mod font_get_glyphs_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "font_get_glyphs_hidpi_gui_oracle.rs"]
mod font_get_glyphs_hidpi_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "image_first_property_gui_oracle.rs"]
mod image_first_property_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "image_face_metrics_gui_oracle.rs"]
mod image_face_metrics_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "image_face_context_gui_oracle.rs"]
mod image_face_context_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "window_skip_needs_no_redisplay_gui_oracle.rs"]
mod window_skip_needs_no_redisplay_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "motion_display_when_point_dependency.rs"]
mod motion_display_when_point_dependency;
#[cfg(target_os = "linux")]
#[path = "overline_margin_gui_oracle.rs"]
mod overline_margin_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "clipboard_crlf_gui_oracle.rs"]
mod clipboard_crlf_gui_oracle;
#[cfg(target_os = "linux")]
#[path = "motion_snapshot_admission_gui_oracle.rs"]
mod motion_snapshot_admission_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "hosted_parallel_opt_in_gui.rs"]
mod hosted_parallel_opt_in_gui;

#[cfg(target_os = "linux")]
#[path = "issue_963_overlay_string_click_gui_oracle.rs"]
mod issue_963_overlay_string_click_gui_oracle;

#[cfg(target_os = "linux")]
#[path = "exwm_support.rs"]
mod exwm_support;

#[cfg(target_os = "linux")]
#[path = "ewm_headless.rs"]
mod ewm_headless;

#[cfg(target_os = "linux")]
#[path = "backdrop_blur_gui.rs"]
mod backdrop_blur_gui;

#[path = "macos_heic_images_oracle.rs"]
mod macos_heic_images_oracle;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "hello_complex_scripts_gui_oracle.rs"]
mod hello_complex_scripts_gui_oracle;
