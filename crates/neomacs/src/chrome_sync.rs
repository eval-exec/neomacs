//! Platform-specific GUI chrome synchronization hooks (Linux GTK3 tool-bar
//! and scroll-bar tracking, macOS AppKit global menu bar and `NSToolbar`).

use neovm_core::emacs_core::eval::Context;
use neovm_core::window::FrameId;

std::cfg_select! {
    target_os = "macos" => {
        /// Publish the selected GUI frame (which may be a child frame) and its
        /// native top-level root frame to AppKit even when the visible-frame
        /// forest is empty (e.g., after iconifying every frame).
        pub(super) fn sync_selected_gui_frame(eval: &Context) {
            let frames = eval.frame_manager();
            let selected_gui_frame = frames
                .selected_frame()
                .filter(|frame| frame.effective_window_system().is_some());
            let selected_frame = selected_gui_frame.map(|frame| frame.id.0);
            let selected_root = selected_gui_frame
                .and_then(|frame| frames.root_frame_id(frame.id))
                .map(|frame| frame.0);
            neomacs_display_runtime::render_thread::set_selected_gui_frame(
                selected_frame,
                selected_root,
            );
        }

        /// Update the global macOS menu bar snapshot for `frame_id` when the
        /// frame uses the native screen menu bar.
        pub(super) fn sync_native_menu_bar_if_applicable(
            eval: &mut Context,
            selected_gui_frame_id: Option<FrameId>,
            menu_enabled: bool,
            compact_bar_enabled: bool,
        ) {
            let Some(frame_id) = selected_gui_frame_id else {
                return;
            };
            let uses_global = eval
                .frame_manager()
                .get(frame_id)
                .is_some_and(|frame| frame.uses_global_macos_menu_bar());
            if !uses_global {
                return;
            }
            let enabled = menu_enabled && !compact_bar_enabled;
            // GNU `update_menu_bar` (`src/xdisp.c:14398-14467`). A throw out of
            // `activate-menubar-hook` or `menu-bar-update-hook` leaves the
            // recompute boundary crossed and publishes nothing; it is handed
            // to the deferred display-flow seam, which raises it once redisplay
            // state is restored, like a mode-line throw.
            match neovm_core::emacs_core::menu::native_menu_bar::update_shallow_snapshot_if_changed(
                eval, frame_id, enabled,
            ) {
                Ok(Some(snapshot)) => {
                    eval.with_local_display_host(|_ctx, host| {
                        let _ = host.update_native_menu_bar(snapshot);
                    });
                }
                Ok(None) => {}
                Err(flow) => eval.defer_mode_line_display_flow(flow),
            }
        }

        /// Synchronize one top-level macOS GUI frame's native AppKit `NSToolbar`.
        ///
        /// Mirrors GNU Emacs 31.1 `update_frame_tool_bar` (`src/nsmenu.m:1119-1256`):
        /// - Runs per top-level frame during redisplay, using the World `BarItemCaches`
        ///   so steady-state keystrokes avoid re-evaluating `tool-bar-map` Lisp forms.
        /// - Skips separators (`ToolBarItemType::Separator`) and `:wrap` items, matching
        ///   `src/nsmenu.m:1160-1166` and `src/keyboard.c:9926-9930`.
        /// - Falls back to item caption for tooltip text when `:help` is empty
        ///   (`src/nsmenu.m:1183-1185`).
        /// - Diffs against World `GlobalState::native_tool_bar_dispatch` so unchanged
        ///   frames send zero AppKit traffic.
        pub(super) fn note_redisplayed_macos_tool_bar(eval: &mut Context, frame_id: FrameId) {
            if super::throw_on_input_active(eval) {
                return;
            }
            let Some((uses_native_window, visible)) =
                eval.frame_manager().get(frame_id).map(|frame| {
                    (
                        frame.uses_native_macos_tool_bar() && frame.parent_frame.is_nil(),
                        frame.has_external_macos_tool_bar(),
                    )
                })
            else {
                return;
            };
            if !uses_native_window {
                return;
            }
            let inhibit_implied_resize =
                neovm_core::emacs_core::frame::tool_bar_lines_implied_resize_inhibited(
                    eval, frame_id,
                );
            let signatures: Vec<neovm_core::keyboard::NativeToolBarItemSignature> = if visible {
                let items =
                    super::frame_layout::collect_with_bar_item_caches(eval, |eval, caches| {
                        caches.gui_tool_bar_items_for_frame(eval, frame_id)
                    });
                items
                    .into_iter()
                    .filter(|item| {
                        item.item_type
                            != neomacs_display_protocol::ui_types::ToolBarItemType::Separator
                            && !item.wrap
                    })
                    .map(|item| {
                        // GNU `src/nsmenu.m:1183-1185`: fall back to caption ONLY
                        // when `TOOL_BAR_ITEM_HELP` is `nil` (`!item.has_help`),
                        // never when `:help ""` was supplied explicitly.
                        let help = if !item.has_help {
                            item.caption
                        } else {
                            item.help
                        };
                        let event_key = match item.key_kind {
                            neomacs_display_protocol::ui_types::ToolBarKeyKind::Symbol => {
                                neovm_core::keyboard::NativeMenuBarEventKey::Symbol(
                                    neovm_core::emacs_core::intern::intern(&item.key),
                                )
                            }
                            neomacs_display_protocol::ui_types::ToolBarKeyKind::Fixnum(n) => {
                                neovm_core::keyboard::NativeMenuBarEventKey::Fixnum(n)
                            }
                        };
                        neovm_core::keyboard::NativeToolBarItemSignature {
                            key: item.key,
                            event_key,
                            label: item.label,
                            help,
                            image: item.image,
                            enabled: item.enabled,
                            selected: item.selected,
                            item_type: item.item_type,
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            if let Some(snapshot) = eval.publish_native_tool_bar_if_changed(
                frame_id.0,
                visible,
                inhibit_implied_resize,
                &signatures,
            ) {
                eval.with_local_display_host(|_ctx, host| {
                    let _ = host.update_native_tool_bar(snapshot);
                });
            }
        }
    }
    _ => {
        pub(super) fn sync_selected_gui_frame(_eval: &Context) {}

        pub(super) fn sync_native_menu_bar_if_applicable(
            _eval: &mut Context,
            _selected_gui_frame_id: Option<FrameId>,
            _menu_enabled: bool,
            _compact_bar_enabled: bool,
        ) {
        }

        pub(super) fn note_redisplayed_macos_tool_bar(_eval: &mut Context, _frame_id: FrameId) {}
    }
}

std::cfg_select! {
    target_os = "linux" => {
        /// Allocate this frame's toolkit tool bar on the redisplay that has items.
        ///
        /// GNU's `update_frame_tool_bar` runs per frame (`gtkutil.c:6149`), and
        /// `update_tool_bar` runs once (`xdisp.c`). Layout collects the items for
        /// drawing. This earlier pass exists only so a Linux frame whose bar is
        /// still unallocated, and whose pixel height is already non-zero, can see
        /// whether that redisplay has items.
        pub(super) fn note_redisplayed_linux_tool_bar(eval: &mut Context, frame_id: FrameId) {
            if super::throw_on_input_active(eval) {
                return;
            }
            let collect = eval.frame_manager().get(frame_id).is_some_and(|frame| {
                frame.effective_window_system().is_some()
                    && matches!(
                        frame.toolkit_tool_bar,
                        neovm_core::window::ToolkitToolBar::Unallocated { .. }
                    )
                    && frame.tool_bar_height > 0
            });
            if !collect {
                return;
            }
            let items = super::frame_layout::collect_with_bar_item_caches(eval, |eval, caches| {
                caches.gui_tool_bar_items_for_frame(eval, frame_id)
            });
            neovm_core::emacs_core::frame::note_linux_toolkit_tool_bar_allocation(
                eval,
                frame_id,
                !items.is_empty(),
            );
        }

        /// Mirror GNU's GTK3 scroll-bar widget realization/repositioning/removal
        /// (`src/xterm.c:17004-17050`, `src/gtkutil.c:4766, 4871`): when any live
        /// non-minibuffer window on a Linux GUI frame creates, moves, resizes, or
        /// removes a toolkit scroll bar during a redisplay pass, mark the frame
        /// garbaged (`SET_FRAME_GARBAGED`) so `redisplay_internal` (`xdisp.c:17971`)
        /// retries before presenting the frame.
        pub(super) fn note_redisplayed_linux_scroll_bars(eval: &mut Context, frame_id: FrameId) {
            let next = eval.frame_manager().get(frame_id).and_then(|frame| {
                if frame.effective_window_system().is_none() {
                    return None;
                }
                let frames = eval.frame_manager();
                let buffers = eval.buffer_manager();
                let mut rects = Vec::new();
                for window_id in frame.window_list() {
                    if frame.minibuffer_window == Some(window_id) {
                        continue;
                    }
                    let Some(window) = frame.find_window(window_id) else {
                        continue;
                    };
                    let Some(display) = window.display() else {
                        continue;
                    };
                    let bounds = window.bounds();
                    let w = bounds.width.round() as i32;
                    let h = bounds.height.round() as i32;
                    if w <= 0 || h <= 0 {
                        continue;
                    }
                    let x = bounds.x.round() as i32;
                    let y = bounds.y.round() as i32;
                    let sb = neovm_core::window::resolve_window_scroll_bar_geometry(
                        frame, display, false,
                    );
                    // GNU `XTset_vertical_scroll_bar` (`src/xterm.c:16998`) uses
                    // `window_box (w, ANY_AREA, ...)` (excluding tab-line,
                    // header-line, mode-line, and horizontal scroll bar) so
                    // toggling `header-line-format` or `tab-line-format` moves
                    // the vertical scroll bar and marks the frame garbaged.
                    let (box_y, box_h) =
                        neovm_core::emacs_core::window_cmds::window_scroll_bar_box_y_and_height(
                            frames, buffers, frame_id, window_id,
                        )
                        .unwrap_or((y, h));
                    let vrect = if sb.left_area_width > 0 {
                        Some((x, box_y, sb.left_area_width as i32, box_h))
                    } else if sb.right_area_width > 0 {
                        let sbw = sb.right_area_width as i32;
                        Some((x + w - sbw, box_y, sbw, box_h))
                    } else {
                        None
                    };
                    let hrect = if sb.horizontal_area_height > 0 {
                        let sbh = sb.horizontal_area_height as i32;
                        Some((x, y + h - sbh, w, sbh))
                    } else {
                        None
                    };
                    if vrect.is_some() || hrect.is_some() {
                        rects.push((window_id, vrect, hrect));
                    }
                }
                (rects != frame.toolkit_scroll_bars).then_some(rects)
            });
            if let Some(rects) = next {
                if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
                    frame.toolkit_scroll_bars = rects;
                }
                eval.set_frame_garbaged(frame_id);
            }
        }
    }
    _ => {
        pub(super) fn note_redisplayed_linux_tool_bar(_eval: &mut Context, _frame_id: FrameId) {}

        pub(super) fn note_redisplayed_linux_scroll_bars(_eval: &mut Context, _frame_id: FrameId) {}
    }
}
