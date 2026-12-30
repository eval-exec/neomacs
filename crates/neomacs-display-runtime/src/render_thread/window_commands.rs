//! Window and chrome render commands.

use super::RenderApp;
use crate::thread_comm::{InputEvent, WindowCommand};
use winit::cursor::CursorIcon;
use winit::dpi::PhysicalPosition;
use winit::window::UserAttentionType;

impl RenderApp {
    pub(super) fn refresh_frame_opacity(&mut self) {
        // Never hold this CPU lock across GPU work or callback-capable code.
        let controls = self
            .comms
            .frame_opacity
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for window in self.frame_windows.windows.values_mut() {
            if window.render.apply_frame_opacity(&controls) {
                window.request_redraw();
            }
        }
    }

    fn remove_pending_child_subtree(&mut self, frame_id: u64) -> std::collections::HashSet<u64> {
        let mut subtree = std::collections::HashSet::from([frame_id]);
        loop {
            let before = subtree.len();
            for (&id, state) in &self.pending_child_frames {
                if state
                    .state
                    .frame_placement
                    .parent()
                    .is_some_and(|parent| subtree.contains(&parent.get()))
                {
                    subtree.insert(id);
                }
            }
            if subtree.len() == before {
                break;
            }
        }
        self.pending_child_frames
            .retain(|id, _| !subtree.contains(id));
        subtree
    }

    pub(super) fn handle_window(&mut self, cmd: WindowCommand) {
        match cmd {
            WindowCommand::RefreshFrameOpacity => self.refresh_frame_opacity(),
            WindowCommand::PublishScrollCoverage { frame } => {
                // Taking releases the native slot lock before admission or any
                // redraw operation. A racing producer queues its own next wake.
                if let Some(update) = self.comms.take_scroll_coverage(frame)
                    && let Some(state) = self.frame_windows.get_mut(frame.get())
                {
                    let compositor = &mut state.render.compositor;
                    let current = compositor.current_frame.as_ref();
                    let changes = compositor
                        .coverage_retention
                        .apply_auxiliary(update, current);
                    super::frame_stats::AUXILIARY_COVERAGE_CONSERVATIVE_REVOCATIONS.fetch_add(
                        changes.conservative_revocations as u64,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    if changes.changed()
                        && compositor
                            .input_scroll
                            .reconcile_auxiliary(&compositor.coverage_retention, current)
                    {
                        compositor.current_scene_generation =
                            super::frame_state::next_scene_generation();
                        compositor.current_row_damage = None;
                        state.render.mark_dirty();
                    }
                }
            }
            WindowCommand::ScrollPreview(intent) => {
                if let Some(state) = self.frame_windows.get_mut(intent.frame)
                    && matches!(
                        state.render.compositor.layout,
                        super::frame_compositor::layout_driver::LayoutDriver::Settled
                    )
                    && !state.render.compositor.transitions.has_active()
                    && !state
                        .render
                        .compositor
                        .renderer_effects
                        .scroll_effects_active()
                    && let Some(frame) = state.render.compositor.current_frame.as_ref()
                    && state.render.compositor.input_scroll.resolve(
                        &state.render.compositor.coverage_retention,
                        frame,
                        intent,
                    )
                {
                    state.render.compositor.current_scene_generation =
                        super::frame_state::next_scene_generation();
                    state.render.compositor.current_row_damage = None;
                    state.render.mark_dirty();
                }
            }
            WindowCommand::SetWindowDecorations { frame, decorated } => {
                let emacs_frame_id = frame.raw_id();
                if !self
                    .frame_windows
                    .set_decorations(emacs_frame_id, decorated, &self.comms)
                {
                    tracing::warn!(
                        "SetWindowDecorations requested for unknown frame_id=0x{:x}",
                        emacs_frame_id
                    );
                }
            }
            WindowCommand::SetFramePointerVisible { frame, visible } => {
                let emacs_frame_id = frame.raw_id();
                if let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id) {
                    window_state.set_mouse_hidden_for_typing(!visible);
                } else if self.frame_windows.is_primary_frame_id(emacs_frame_id)
                    && let Some(primary) = self.frame_windows.primary_window_mut()
                {
                    primary.set_mouse_hidden_for_typing(!visible);
                }
            }
            WindowCommand::SetMouseCursor { cursor_type } => {
                if let Some(window) = self
                    .frame_windows
                    .primary_window()
                    .and_then(|ws| ws.window())
                {
                    if cursor_type == 0 {
                        window.set_cursor_visible(false);
                    } else {
                        window.set_cursor_visible(true);
                        let icon = match cursor_type {
                            2 => CursorIcon::Text,
                            3 => CursorIcon::Pointer,
                            4 => CursorIcon::Crosshair,
                            5 => CursorIcon::EwResize,
                            6 => CursorIcon::NsResize,
                            7 => CursorIcon::Wait,
                            8 => CursorIcon::NwseResize,
                            9 => CursorIcon::NeswResize,
                            10 => CursorIcon::NeswResize,
                            11 => CursorIcon::NwseResize,
                            _ => CursorIcon::Default,
                        };
                        window.set_cursor(icon.into());
                    }
                }
            }
            WindowCommand::WarpMouse { x, y } => {
                if let Some(window) = self
                    .frame_windows
                    .primary_window()
                    .and_then(|ws| ws.window())
                {
                    let pos = PhysicalPosition::new(x as f64, y as f64);
                    let _ = window.set_cursor_position(pos.into());
                }
            }
            WindowCommand::SetWindowTitle { title } => {
                self.frame_windows
                    .primary_window_mut()
                    .expect("primary window state")
                    .chrome_mut()
                    .title = title.clone();
                if let Some(primary_state) = self.frame_windows.primary_window_mut() {
                    primary_state.set_title(title);
                    if !primary_state.chrome().decorations_enabled {
                        primary_state.render.mark_dirty();
                    }
                }
            }
            WindowCommand::SetFrameWindowTitle { frame, title } => {
                let emacs_frame_id = frame.raw_id();
                if !self.frame_windows.set_title(emacs_frame_id, title) {
                    tracing::warn!(
                        "SetFrameWindowTitle requested for unknown frame_id=0x{:x}",
                        emacs_frame_id
                    );
                }
            }
            WindowCommand::SetFrameWindowIcon { frame, icon } => {
                let emacs_frame_id = frame.raw_id();
                let update = match icon {
                    crate::thread_comm::WindowIconCommand::Default => {
                        crate::window_icon::FrameIconUpdate::Default
                    }
                    crate::thread_comm::WindowIconCommand::File(path) => {
                        crate::window_icon::FrameIconUpdate::File(path)
                    }
                    crate::thread_comm::WindowIconCommand::WindowsStandard(standard) => {
                        crate::window_icon::FrameIconUpdate::WindowsStandard(standard)
                    }
                };
                self.window_icon.set_frame_icon(emacs_frame_id, update);
                if let Some(window) = self
                    .frame_windows
                    .get(emacs_frame_id)
                    .and_then(|state| state.window())
                    .cloned()
                {
                    self.window_icon
                        .apply(emacs_frame_id, window.as_ref(), None);
                }
            }
            WindowCommand::SetWindowFullscreen { frame, mode } => {
                let emacs_frame_id = frame.raw_id();
                if let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id) {
                    window_state.set_fullscreen_mode(mode);
                    let target_fid = window_state.render.emacs_frame_id;
                    window_state.observe_and_publish_fullscreen(
                        &self.comms,
                        target_fid,
                        super::frame_windows::FullscreenObservationContext::AfterCommand,
                    );
                    window_state.synchronize_window_chrome_and_publish(&self.comms, target_fid);
                } else {
                    tracing::warn!(
                        "SetWindowFullscreen requested for unknown frame_id=0x{:x}",
                        emacs_frame_id
                    );
                }
            }
            WindowCommand::SetWindowVisibility { frame, visibility } => {
                let emacs_frame_id = frame.raw_id();
                match self
                    .frame_windows
                    .set_visibility(emacs_frame_id, visibility)
                {
                    super::frame_windows::SetVisibilityOutcome::Applied {
                        target_fid,
                        sched_id,
                        effects,
                    } => {
                        self.apply_native_visibility_effects(
                            target_fid,
                            sched_id,
                            effects,
                            super::frame_windows::FullscreenObservationContext::AfterCommand,
                        );
                    }
                    super::frame_windows::SetVisibilityOutcome::PendingCreateUpdated => {}
                    super::frame_windows::SetVisibilityOutcome::Unknown => {
                        tracing::warn!(
                            "SetWindowVisibility requested for unknown frame_id=0x{:x}",
                            emacs_frame_id
                        );
                    }
                }
            }
            WindowCommand::NsHideApplication { action } => {
                apply_ns_hide_application(action);
            }
            WindowCommand::NsRunFilePanel { request, reply } => {
                let selected = apply_ns_file_panel(&request);
                let _ = reply.send(selected);
            }
            WindowCommand::NsShowPanel { panel } => {
                apply_ns_show_panel(panel);
            }
            #[cfg(target_os = "macos")]
            WindowCommand::NsDock(request) => self.macos_dock.apply(request),
            #[cfg(target_os = "macos")]
            WindowCommand::NsRunAppleScript { source, reply } => {
                crate::platform::macos::applescript::serve(&source, &reply);
            }
            WindowCommand::FrameStacking(request) => self.frame_stacking.push(request),
            WindowCommand::QueryMouseAbsolutePixelPosition { frame, reply } => {
                let window = self
                    .frame_windows
                    .get(frame.raw_id())
                    .or_else(|| self.frame_windows.primary_window())
                    .and_then(|ws| ws.window())
                    .map(|w| w.as_ref());
                let pos = crate::platform::pointer::query_mouse_absolute_pixel_position(
                    window,
                    &mut self.monitor_tracker,
                )
                .map(|pt| (pt.x, pt.y));
                let _ = reply.send(pos);
            }
            WindowCommand::SetMouseAbsolutePixelPosition { frame, x, y, reply } => {
                let window = self
                    .frame_windows
                    .get(frame.raw_id())
                    .or_else(|| self.frame_windows.primary_window())
                    .and_then(|ws| ws.window())
                    .map(|w| w.as_ref());
                let outcome = crate::platform::pointer::set_mouse_absolute_pixel_position(
                    window,
                    crate::platform::pointer::AbsolutePointerPoint { x, y },
                    &mut self.monitor_tracker,
                );
                let _ = reply.send(outcome.succeeded());
            }
            WindowCommand::UpdateNativeMenuBar { snapshot } => {
                #[cfg(target_os = "macos")]
                self.macos_menu_bar.apply_snapshot(snapshot);
                #[cfg(not(target_os = "macos"))]
                let _ = snapshot;
            }
            WindowCommand::UpdateNativeToolBar { snapshot } => {
                #[cfg(target_os = "macos")]
                self.frame_windows
                    .apply_macos_tool_bar_snapshot_and_publish(&self.comms, snapshot);
                #[cfg(not(target_os = "macos"))]
                let _ = snapshot;
            }
            WindowCommand::SetWindowPosition { frame, placement } => {
                let emacs_frame_id = frame.raw_id();
                if self
                    .frame_windows
                    .set_outer_position(emacs_frame_id, placement)
                {
                    if let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id) {
                        let target_fid = window_state.render.emacs_frame_id;
                        window_state.sync_programmatic_outer_position(&self.comms, target_fid);
                    }
                } else {
                    tracing::warn!(
                        "SetWindowPosition requested for unknown frame_id=0x{:x}",
                        emacs_frame_id
                    );
                }
            }
            WindowCommand::SetWindowSize { width, height } => {
                tracing::debug!("WindowCommand::SetWindowSize {}x{}", width, height);
                if let Some(primary_state) = self.frame_windows.primary_window_mut() {
                    let outcome = primary_state.request_inner_size(width, height, None);
                    let target_fid = primary_state.render.emacs_frame_id;
                    primary_state.sync_programmatic_outer_position(&self.comms, target_fid);
                    self.complete_resize_request(outcome);
                }
            }
            WindowCommand::ResizeWindow {
                frame,
                width,
                height,
                geometry_hints,
                resize_request_id,
            } => {
                let emacs_frame_id = frame.raw_id();
                tracing::debug!(
                    "WindowCommand::ResizeWindow frame_id=0x{:x} {}x{}",
                    emacs_frame_id,
                    width,
                    height
                );
                if let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id) {
                    window_state.apply_geometry_hints(geometry_hints);
                    let outcome = window_state.request_inner_size(width, height, resize_request_id);
                    let target_fid = window_state.render.emacs_frame_id;
                    window_state.sync_programmatic_outer_position(&self.comms, target_fid);
                    self.complete_resize_request(outcome);
                } else {
                    tracing::warn!(
                        "ResizeWindow requested for unknown frame_id=0x{:x}",
                        emacs_frame_id
                    );
                }
            }
            WindowCommand::SetFrameGeometryHints {
                frame,
                geometry_hints,
            } => {
                let emacs_frame_id = frame.raw_id();
                tracing::debug!(
                    "WindowCommand::SetFrameGeometryHints frame_id=0x{:x} base={}x{} inc={}x{}",
                    emacs_frame_id,
                    geometry_hints.base_width,
                    geometry_hints.base_height,
                    geometry_hints.width_inc,
                    geometry_hints.height_inc
                );
                if let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id) {
                    window_state.apply_geometry_hints(geometry_hints);
                } else {
                    tracing::warn!(
                        "SetFrameGeometryHints requested for unknown frame_id=0x{:x}",
                        emacs_frame_id
                    );
                }
            }
            WindowCommand::SetWindowDecorated { decorated } => {
                self.frame_windows
                    .primary_window_mut()
                    .expect("primary window state")
                    .chrome_mut()
                    .decorations_enabled = decorated;
                self.frame_windows.set_top_level_decorations(decorated);
                #[cfg(target_os = "macos")]
                self.frame_windows
                    .sync_all_macos_tool_bar_decorations_and_publish(&self.comms, decorated);
                #[cfg(not(target_os = "macos"))]
                {
                    let comms = &self.comms;
                    self.frame_windows.for_each_top_level_window_mut(|window| {
                        let target_fid = window.render.emacs_frame_id;
                        window.synchronize_window_chrome_and_publish(comms, target_fid);
                    });
                }
            }
            WindowCommand::SetFrameAppearance { frame, appearance } => {
                let emacs_frame_id = frame.raw_id();
                if !self
                    .frame_windows
                    .set_appearance(emacs_frame_id, appearance, &self.comms)
                {
                    tracing::warn!(
                        "SetFrameAppearance requested for unknown frame_id=0x{:x}",
                        emacs_frame_id
                    );
                }
            }
            WindowCommand::SetFrameTransparentTitlebar { frame, transparent } => {
                let emacs_frame_id = frame.raw_id();
                if !self.frame_windows.set_transparent_titlebar(
                    emacs_frame_id,
                    transparent,
                    &self.comms,
                ) {
                    tracing::warn!(
                        "SetFrameTransparentTitlebar requested for unknown frame_id=0x{:x}",
                        emacs_frame_id
                    );
                }
            }
            WindowCommand::RequestAttention { urgent } => {
                if let Some(window) = self
                    .frame_windows
                    .primary_window()
                    .and_then(|ws| ws.window())
                {
                    let attention = if urgent {
                        Some(UserAttentionType::Critical)
                    } else {
                        Some(UserAttentionType::Informational)
                    };
                    window.request_user_attention(attention);
                }
            }
            WindowCommand::RingBell { frame, style } => {
                let window = self
                    .frame_windows
                    .get(frame.raw_id())
                    .or_else(|| self.frame_windows.primary_window())
                    .and_then(|state| state.window())
                    .map(|window| window.as_ref());
                let flash = self.bell.ring(style, window, &mut self.monitor_tracker);
                let window_state = if self.frame_windows.get(frame.raw_id()).is_some() {
                    self.frame_windows.get_mut(frame.raw_id())
                } else {
                    self.frame_windows.primary_window_mut()
                };
                if let Some(window_state) = window_state {
                    window_state.render.show_bell(
                        flash,
                        &self.effects,
                        neomacs_display_protocol::frame_time::observe_platform_now(),
                    );
                }
            }
            WindowCommand::FocusWindow { target, activation } => {
                if !self.frame_stacking.defer_focus(target, activation)
                    && let Some(transition) = self.frame_windows.focus_or_warn(target, activation)
                {
                    self.apply_intra_window_focus_transition(transition);
                }
            }
            WindowCommand::CreateWindow {
                frame,
                width,
                height,
                title,
                geometry_hints,
                override_redirect,
                visibility,
                decorated,
                background,
            } => {
                let emacs_frame_id = frame.raw_id();
                tracing::info!(
                    "CreateWindow request: frame_id=0x{:x} {}x{} \"{}\" override_redirect={}",
                    emacs_frame_id,
                    width,
                    height,
                    title,
                    override_redirect
                );
                let retired_existing = self.frame_windows.request_create_with_background(
                    emacs_frame_id,
                    width,
                    height,
                    title,
                    geometry_hints,
                    override_redirect,
                    visibility,
                    decorated,
                    background,
                );
                if retired_existing {
                    if self.tooltips.owner() == Some(emacs_frame_id) {
                        self.tooltips.hide();
                    }
                    if self.menus.owner() == Some(emacs_frame_id) {
                        self.menus.cancel();
                    }
                    self.frame_coordinator
                        .remove_window(super::frame_sched::NativeWindowId(emacs_frame_id));
                    if let Some(renderer) = self.renderer.as_mut() {
                        renderer.forget_gpu_budget_frame_window(emacs_frame_id);
                    }
                }
            }
            WindowCommand::DestroyWindow { frame } => {
                let emacs_frame_id = frame.raw_id();
                tracing::info!("DestroyWindow request: frame_id=0x{:x}", emacs_frame_id);
                self.window_icon.forget_frame(emacs_frame_id);
                #[cfg(target_os = "macos")]
                self.frame_windows.remove_macos_tool_bar(emacs_frame_id);
                crate::thread_comm::remove_native_window_ids(
                    &self.comms.native_window_ids,
                    emacs_frame_id,
                );
                let mut retirements = Vec::new();
                if let Some(window) = self.frame_windows.get_mut(emacs_frame_id) {
                    // Destruction cancels capture first, flushing any older
                    // pinned generation before retiring buffers still shown.
                    retirements.extend(window.render.cancel_pointer_interaction().1);
                    let mut presentations: Vec<_> = window
                        .render
                        .displayed_presentations()
                        .into_iter()
                        .collect();
                    presentations.sort_unstable();
                    for presentation in presentations {
                        if let Some(presentation) =
                            window.render.route_presentation_retirement(presentation)
                        {
                            retirements.push(presentation);
                        }
                    }
                }
                for presentation in retirements {
                    self.comms
                        .send_input(InputEvent::PresentationRetired { presentation });
                }
                if self.frame_windows.is_primary_frame_id(emacs_frame_id) {
                    if self.frame_stacking.references_frame(emacs_frame_id) {
                        // A queued restack names this primary frame (possibly
                        // against a secondary window whose creation is still
                        // pending). Defer removal to `process_destroys`, which
                        // runs after `process_creates` and `frame_stacking.drain`.
                        self.frame_windows.request_destroy(emacs_frame_id);
                    } else {
                        self.frame_windows.take_primary_window();
                        self.frame_windows.clear_primary_mapping();
                        #[cfg(target_os = "macos")]
                        self.frame_windows.hide_application_without_windows();
                    }
                } else if self.frame_stacking.references_frame(emacs_frame_id) {
                    // An earlier restack in the same batch references this
                    // frame; keep its pending creation so `process_creates`
                    // materializes it before `frame_stacking.drain` runs and
                    // `process_destroys` tears it down.
                    self.frame_windows
                        .request_destroy_preserving_create(emacs_frame_id);
                } else {
                    self.frame_windows.request_destroy(emacs_frame_id);
                }
            }
            WindowCommand::AdoptPrimaryFrame { frame } => {
                let emacs_frame_id = frame.raw_id();
                tracing::info!("AdoptPrimaryFrame request: frame_id=0x{:x}", emacs_frame_id);
                self.frame_windows.adopt_primary_frame_id(emacs_frame_id);
                crate::thread_comm::rekey_native_window_ids(
                    &self.comms.native_window_ids,
                    0,
                    emacs_frame_id,
                );
                let adoption_effects = self.frame_windows.get_mut(emacs_frame_id).map(|state| {
                    state.publish_initial_position_and_fullscreen(&self.comms, emacs_frame_id)
                });
                let has_focus = self
                    .frame_windows
                    .get(emacs_frame_id)
                    .and_then(|state| state.window())
                    .is_some_and(|window| window.has_focus());
                let mut adopted_os_focused = has_focus;
                if let Some(state) = self.frame_windows.get_mut(emacs_frame_id) {
                    if has_focus {
                        state.set_os_focused(true);
                    }
                    adopted_os_focused = state.os_focused;
                    if state.os_focused {
                        let focused_fid = state.input_focus_frame_id();
                        self.comms
                            .frame_opacity
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .focus(focused_fid, true);
                        self.refresh_frame_opacity();
                    }
                }
                // The window's scheduling identity moves from the pending id
                // (0) to the adopted Emacs frame id; retire the old entry so
                // its deadlines and request token cannot go stale, then seed
                // visibility and focus eligibility on the adopted id.
                self.frame_coordinator
                    .remove_window(super::frame_sched::NativeWindowId(0));
                if let Some(effects) = adoption_effects {
                    self.apply_native_visibility_effects(
                        emacs_frame_id,
                        emacs_frame_id,
                        effects,
                        super::frame_windows::FullscreenObservationContext::AfterCommand,
                    );
                }
                let _ = self.frame_coordinator.set_focused(
                    super::frame_sched::NativeWindowId(emacs_frame_id),
                    adopted_os_focused,
                );
            }
            WindowCommand::ShowChildFrame { frame_id } => {
                tracing::info!(
                    frame_id,
                    "child_frame_lifecycle: render_thread_show_command"
                );
                self.frame_windows
                    .show_child_frame_in_top_level_windows(frame_id);
            }
            WindowCommand::RemoveChildFrame { frame_id } => {
                tracing::info!(
                    frame_id,
                    "child_frame_lifecycle: render_thread_remove_command"
                );
                let mut retirements = Vec::new();
                self.frame_windows.for_each_top_level_window_mut(|window| {
                    for presentation in window.render.child_subtree_presentations(frame_id) {
                        if let Some(presentation) =
                            window.render.route_presentation_retirement(presentation)
                        {
                            retirements.push(presentation);
                        }
                    }
                });
                let removed = self
                    .frame_windows
                    .remove_child_frame_from_top_level_windows(frame_id);
                let mut removed_ids = removed.removed_frame_ids;
                removed_ids.extend(self.remove_pending_child_subtree(frame_id));
                self.frame_windows
                    .clear_pending_create_child_focus(&removed_ids);
                self.frame_stacking.cancel_focus_for_frames(&removed_ids);
                for transition in removed.focus_transitions {
                    self.apply_intra_window_focus_transition(transition);
                }
                for presentation in retirements {
                    self.comms
                        .send_input(InputEvent::PresentationRetired { presentation });
                }
            }
            WindowCommand::ScrollBlit { .. } => {
                // handled above in dispatch, here as exhaustive match
            }
        }
    }
}
/// Apply GNU Emacs's `ns-hide-emacs` / `ns-hide-others` (`src/nsfns.m:2161-2201`)
/// on the macOS AppKit main thread.
#[cfg(target_os = "macos")]
fn apply_ns_hide_application(action: neomacs_display_protocol::NsApplicationHideAction) {
    use neomacs_display_protocol::NsApplicationHideAction;
    use objc2::MainThreadMarker;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSApplication, NSApplicationActivationOptions, NSRunningApplication};

    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!(
            ?action,
            "NsHideApplication skipped: render command was not on AppKit main thread"
        );
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let sender: &AnyObject = &app;
    let hidden_before = app.isHidden();
    let active_before = app.isActive();
    match action {
        NsApplicationHideAction::Hide => {
            app.hide(Some(sender));
        }
        NsApplicationHideAction::Unhide => {
            app.unhide(Some(sender));
        }
        NsApplicationHideAction::Activate => {
            app.unhide(Some(sender));
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
        NsApplicationHideAction::ActivateFront => {
            app.unhide(Some(sender));
            #[allow(deprecated)]
            let _ = NSRunningApplication::currentApplication()
                .activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
        }
        NsApplicationHideAction::HideOthers => {
            app.hideOtherApplications(Some(sender));
        }
    }
    tracing::debug!(
        ?action,
        hidden_before,
        active_before,
        hidden_after = app.isHidden(),
        active_after = app.isActive(),
        "WindowCommand::NsHideApplication applied"
    );
}

#[cfg(not(target_os = "macos"))]
fn apply_ns_hide_application(_action: neomacs_display_protocol::NsApplicationHideAction) {}

/// Run macOS `NSOpenPanel` / `NSSavePanel` (`ns-read-file-name`, GNU `src/nsfns.m:1758-1883`)
/// on the AppKit main thread and return the selected absolute path, or `None` on cancel.
#[cfg(target_os = "macos")]
fn apply_ns_file_panel(request: &neomacs_display_protocol::NsFilePanelRequest) -> Option<String> {
    use neomacs_display_protocol::NsFilePanelKind;
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel, NSSavePanel};
    use objc2_foundation::{NSString, NSURL};

    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!(
            ?request,
            "NsRunFilePanel skipped: render command was not on AppKit main thread"
        );
        return None;
    };

    let panel: Retained<NSSavePanel> = match request.kind {
        NsFilePanelKind::Save => NSSavePanel::savePanel(mtm),
        NsFilePanelKind::OpenFile => {
            let open = NSOpenPanel::openPanel(mtm);
            open.setCanChooseDirectories(false);
            open.setCanChooseFiles(true);
            open.setAllowsMultipleSelection(false);
            Retained::into_super(open)
        }
        NsFilePanelKind::OpenDirectory => {
            let open = NSOpenPanel::openPanel(mtm);
            open.setCanChooseDirectories(true);
            open.setCanChooseFiles(false);
            open.setAllowsMultipleSelection(false);
            Retained::into_super(open)
        }
    };

    if let Some(prompt) = request.prompt.as_deref() {
        panel.setTitle(Some(&NSString::from_str(prompt)));
    }
    panel.setAllowsOtherFileTypes(true);
    panel.setTreatsFilePackagesAsDirectories(true);
    if let Some(dir) = request.directory.as_deref() {
        let url = NSURL::fileURLWithPath(&NSString::from_str(dir));
        panel.setDirectoryURL(Some(&url));
    }
    panel.setNameFieldStringValue(&NSString::from_str(
        request.initial_name.as_deref().unwrap_or(""),
    ));

    let response = panel.runModal();
    let selected = if response == NSModalResponseOK {
        panel
            .URL()
            .and_then(|url| url.path())
            .map(|path| path.to_string())
    } else {
        None
    };
    tracing::debug!(
        kind = ?request.kind,
        accepted = selected.is_some(),
        "WindowCommand::NsRunFilePanel finished"
    );
    selected
}

#[cfg(not(target_os = "macos"))]
fn apply_ns_file_panel(_request: &neomacs_display_protocol::NsFilePanelRequest) -> Option<String> {
    None
}

/// Show a modeless macOS AppKit panel (`ns-popup-color-panel`, `ns-show-character-palette`,
/// GNU `src/nsfns.m:1705-1713, 3745-3756`) on the AppKit main thread.
#[cfg(target_os = "macos")]
fn apply_ns_show_panel(panel: neomacs_display_protocol::NsPanelKind) {
    use neomacs_display_protocol::NsPanelKind;
    use objc2::MainThreadMarker;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::NSApplication;

    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!(
            ?panel,
            "NsShowPanel skipped: render command was not on AppKit main thread"
        );
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let sender: &AnyObject = &app;
    match panel {
        NsPanelKind::ColorPanel => {
            // SAFETY: Executing on AppKit's main thread (proven by `MainThreadMarker`)
            // with a live shared `NSApplication` receiver and sender
            // (`[NSApp orderFrontColorPanel: NSApp]`).
            unsafe {
                app.orderFrontColorPanel(Some(sender));
            }
        }
        NsPanelKind::CharacterPalette => {
            app.orderFrontCharacterPalette(Some(sender));
        }
    }
    tracing::debug!(?panel, "WindowCommand::NsShowPanel applied");
}

#[cfg(not(target_os = "macos"))]
fn apply_ns_show_panel(_panel: neomacs_display_protocol::NsPanelKind) {}
