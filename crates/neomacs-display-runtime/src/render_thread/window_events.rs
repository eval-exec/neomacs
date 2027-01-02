use super::RenderApp;
use super::modifier_sides::{TrackedModifier, TrackedSide};
use super::pointer_events::PointerReport;
use super::state::effective_window_scale_factor;
use crate::thread_comm::InputEvent;
use neomacs_display_protocol::{ModifierEventKind, TransportModifierBits};
use neovm_core::keyboard::FrontendKey;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::PhysicalKey;
use winit::window::WindowId;

impl RenderApp {
    /// Whether to drop EVENT as the press or release of the click that
    /// activated its window. AppKit sends GNU's view neither one when
    /// `acceptsFirstMouse:` answers nil `ns-click-through`
    /// (`src/nsterm.m:7183`). Tracks `(window_id, button)` so a chorded press
    /// of another button while the activating button is held cannot leak the
    /// activating button's release.
    #[cfg(target_os = "macos")]
    fn ignores_activation_click_event(&mut self, window_id: WindowId, event: &WindowEvent) -> bool {
        let WindowEvent::PointerButton {
            state,
            button,
            is_macos_activation_click,
            ..
        } = event
        else {
            return false;
        };
        match state {
            ElementState::Pressed => {
                if *is_macos_activation_click && !self.ns_settings.click_through {
                    self.ignored_activation_click = Some((window_id, button.clone()));
                    true
                } else {
                    false
                }
            }
            ElementState::Released => {
                if self.ignored_activation_click.as_ref().is_some_and(
                    |(ignored_win, ignored_btn)| *ignored_win == window_id && ignored_btn == button,
                ) {
                    self.ignored_activation_click = None;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Record the physical modifier keys' own press and release.
    ///
    /// winit's `ModifiersState` aggregates the sides away, and GNU's
    /// `ev_modifiers_helper` cooks left/right keys differently
    /// (`src/nsterm.m:371-395`).  The modifier keys themselves always emit
    /// key events with a distinguishable `physical_key`, so those events
    /// are the side facts; everything else keeps the aggregate answer.
    ///
    /// Note the physical codes are winit/xkb codes: `MetaLeft`/`MetaRight`
    /// is the Command key on macOS and the Super key elsewhere, which is
    /// exactly how this transport already overloads `meta` (`super`)
    /// today.
    /// Dispatch pointer window events, including `PointerEntered` whose
    /// authoritative surface-local coordinates initialize `mouse_pos` even
    /// when a Wayland compositor delivers `wl_pointer.enter` without a
    /// subsequent `wl_pointer.motion`.
    pub(super) fn dispatch_pointer_window_event(
        &mut self,
        window_id: WindowId,
        event: WindowEvent,
    ) -> Result<(), WindowEvent> {
        match event {
            WindowEvent::PointerButton {
                state,
                button,
                position,
                primary,
                is_macos_activation_click,
                ..
            } => {
                let _ = is_macos_activation_click;
                if primary {
                    self.handle_pointer_position(window_id, position, PointerReport::Location);
                    if let Some(button) = button.mouse_button() {
                        self.handle_mouse_input(window_id, state, button);
                    }
                }
                Ok(())
            }
            WindowEvent::PointerEntered {
                position, primary, ..
            } => {
                if primary {
                    self.handle_pointer_position(window_id, position, PointerReport::Motion);
                }
                Ok(())
            }
            WindowEvent::PointerMoved { position, .. } => {
                self.handle_pointer_position(window_id, position, PointerReport::Motion);
                Ok(())
            }
            WindowEvent::PointerLeft { .. } => {
                self.handle_cursor_left(window_id);
                Ok(())
            }
            WindowEvent::MouseWheel {
                device_id,
                delta,
                phase,
                source,
                ..
            } => {
                self.handle_mouse_wheel(window_id, device_id, delta, phase, source);
                Ok(())
            }
            WindowEvent::PinchGesture {
                device_id,
                delta,
                phase,
                ..
            } => {
                self.handle_pinch_gesture(window_id, device_id, delta, phase);
                Ok(())
            }
            other => Err(other),
        }
    }

    pub(super) fn track_modifier_key(&mut self, physical_key: PhysicalKey, pressed: bool) {
        use winit::keyboard::KeyCode;
        let (modifier, side) = match physical_key {
            PhysicalKey::Code(KeyCode::MetaLeft) => (TrackedModifier::Command, TrackedSide::Left),
            PhysicalKey::Code(KeyCode::MetaRight) => (TrackedModifier::Command, TrackedSide::Right),
            PhysicalKey::Code(KeyCode::AltLeft) => (TrackedModifier::Option, TrackedSide::Left),
            PhysicalKey::Code(KeyCode::AltRight) => (TrackedModifier::Option, TrackedSide::Right),
            PhysicalKey::Code(KeyCode::ControlLeft) => {
                (TrackedModifier::Control, TrackedSide::Left)
            }
            PhysicalKey::Code(KeyCode::ControlRight) => {
                (TrackedModifier::Control, TrackedSide::Right)
            }
            _ => return,
        };
        self.modifier_sides.observe_key(modifier, side, pressed);
    }

    /// Cook the current raw modifier facts for one GNU event kind
    /// (`EV_MODIFIERS2`, `src/nsterm.m:397-425`).
    pub(super) fn cook_modifiers(&self, kind: ModifierEventKind) -> TransportModifierBits {
        let raw = self.modifier_sides.to_raw(
            self.modifier_state.shift_key(),
            self.modifier_state.control_key(),
            self.modifier_state.meta_key(),
            self.modifier_state.alt_key(),
        );
        self.modifier_policy.cook(raw, kind)
    }

    /// The modifiers an Emacs key event travels with, cooked with the
    /// event's GNU kind: function keys (arrows, F-keys, TAB, RET, the
    /// keypad — GNU's `ns_convert_key` coverage) consult the :function
    /// slots, every other key the :ordinary slots (`src/nsterm.m:7322`).
    pub(super) fn cooked_key_modifiers(&self, keysym: u32) -> u32 {
        let kind = if Self::keysym_is_function_key(keysym) {
            ModifierEventKind::Function
        } else {
            ModifierEventKind::Ordinary
        };
        self.cook_modifiers(kind).bits()
    }

    /// Whether a keysym lands in GNU's `ns_convert_key` coverage
    /// (`src/nsterm.m:217-292`): the navigation band, the undo/redo/menu
    /// band, the F1-F24 block, the keypad, TAB, RET, BS, ESC and the
    /// delete keys.  GNU's `keyDown:` picks the :function slot exactly for
    /// these (`fnKeysym != 0`, `:7322`).
    pub(super) fn keysym_is_function_key(keysym: u32) -> bool {
        matches!(
            keysym,
            0xff08
                | 0xff09
                | 0xff0b
                | 0xff0d
                | 0xff1b
                | 0xff50..=0xff58
                | 0xff60..=0xff6b
                | 0xff8d
                | 0xff9f
                | 0xffaa..=0xffb9
                | 0xffbd
                | 0xffbe..=0xffd5
                | 0xffff
        )
    }
    fn emacs_frame_for_window_event(&self, window_id: WindowId) -> u64 {
        self.frame_windows
            .event_frame_for_winit(window_id)
            .unwrap_or(0)
    }

    fn keyboard_frame_for_window_event(&self, window_id: WindowId) -> u64 {
        self.frame_windows
            .keyboard_frame_for_winit(window_id)
            .unwrap_or(0)
    }

    pub(super) fn apply_native_visibility_effects(
        &mut self,
        emacs_frame_id: u64,
        sched_id: u64,
        effects: super::frame_windows::NativeVisibilityEffects,
        fullscreen_context: super::frame_windows::FullscreenObservationContext,
    ) {
        if effects.is_empty() {
            return;
        }
        if effects.restore_refresh.needs_surface_refresh()
            && let Some(ws) = self.frame_windows.get_mut(emacs_frame_id)
        {
            ws.refresh_surface_and_geometry_after_restore(
                &self.comms,
                emacs_frame_id,
                fullscreen_context,
                effects.restore_refresh,
            );
        }
        let mut request_redraw = effects.restore_refresh.needs_surface_refresh();
        if let Some(visible) = effects.scheduler_visible {
            let action = self
                .frame_coordinator
                .set_visible(super::frame_sched::NativeWindowId(sched_id), visible);
            if action == super::frame_sched::PacingAction::RequestRedraw {
                request_redraw = true;
            }
        }
        if let Some(transition) = effects.iconify_transition {
            tracing::info!(
                emacs_frame_id = format_args!("0x{:x}", emacs_frame_id),
                ?transition,
                "Observed native OS iconification state change"
            );
            self.comms.send_input(InputEvent::WindowIconifyChanged {
                transition,
                emacs_frame_id,
            });
        }
        if request_redraw && let Some(ws) = self.frame_windows.get(emacs_frame_id) {
            ws.request_redraw();
        }
    }

    fn reconcile_native_iconify_state(
        &mut self,
        window_id: WindowId,
        observation: super::frame_windows::NativeVisibilityObservation,
    ) {
        let emacs_fid = self.emacs_frame_for_window_event(window_id);
        let Some(effects) = self
            .frame_windows
            .get_by_winit_mut(window_id)
            .map(|ws| ws.reconcile_native_visibility(observation))
        else {
            return;
        };
        if effects.is_empty() {
            return;
        }
        let sched_id = self
            .frame_windows
            .event_frame_for_winit(window_id)
            .unwrap_or(emacs_fid);
        self.apply_native_visibility_effects(
            emacs_fid,
            sched_id,
            effects,
            super::frame_windows::FullscreenObservationContext::AfterNativeResize,
        );
    }

    fn live_window_is_minimized(&self, window_id: WindowId) -> Option<bool> {
        self.frame_windows
            .get_by_winit(window_id)
            .and_then(|ws| ws.window())
            .and_then(|window| window.is_minimized())
    }

    pub(super) fn apply_intra_window_focus_transition(
        &mut self,
        transition: super::frame_windows::IntraWindowFocusTransition,
    ) {
        {
            let mut opacity = self
                .comms
                .frame_opacity
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            opacity.focus(transition.previous_frame_id, false);
            opacity.focus(transition.next_frame_id, true);
        }
        self.refresh_frame_opacity();
        self.comms.send_input(InputEvent::WindowFocus {
            focused: false,
            emacs_frame_id: transition.previous_frame_id,
        });
        self.comms.send_input(InputEvent::WindowFocus {
            focused: true,
            emacs_frame_id: transition.next_frame_id,
        });
    }

    fn record_typing_speed_keypress(&mut self, window_id: WindowId) {
        if !self.effects.typing_speed.enabled {
            return;
        }
        let now = neomacs_display_protocol::frame_time::observe_platform_now();
        if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
            window_state.render.record_typing_keypress(now);
        }
    }

    pub(super) fn record_idle_dim_activity(&mut self, window_id: WindowId) {
        if !self.effects.idle_dim.enabled {
            return;
        }
        let now = neomacs_display_protocol::frame_time::observe_platform_now();
        if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
            window_state.render.record_idle_activity(now);
        }
    }

    /// Remember where the pointer is before a menu or a tooltip can take
    /// EVENT. What is highlighted when a menu closes depends on where the
    /// pointer went while the menu was open.
    fn record_pointer_position(&mut self, window_id: WindowId, event: &WindowEvent) {
        let position = match event {
            WindowEvent::PointerMoved { position, .. }
            | WindowEvent::PointerEntered {
                position,
                primary: true,
                ..
            }
            | WindowEvent::PointerButton {
                position,
                primary: true,
                ..
            } => *position,
            _ => return,
        };
        if let Some(window) = self.frame_windows.get_by_winit_mut(window_id) {
            let scale = window.scale_factor();
            window
                .render
                .set_mouse_pos(((position.x / scale) as f32, (position.y / scale) as f32));
        }
    }

    pub(super) fn handle_pre_lifecycle_window_event(
        &mut self,
        window_id: WindowId,
        event: &WindowEvent,
    ) -> bool {
        self.record_pointer_position(window_id, event);
        if let (Some(gpu), Some(renderer)) = (&self.gpu, &mut self.renderer)
            && self
                .tooltips
                .event(window_id, event, &gpu.device, &gpu.queue, renderer)
        {
            return true;
        }
        let live_owner = self.frame_windows.get_by_winit(window_id).is_some();
        #[cfg(target_os = "macos")]
        if (live_owner || self.frame_windows.is_primary_winit(window_id))
            && self.ignores_activation_click_event(window_id, event)
        {
            return true;
        }
        let dismiss = match event {
            WindowEvent::PointerButton {
                state: ElementState::Pressed,
                ..
            }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::PinchGesture { .. } => live_owner,
            WindowEvent::KeyboardInput { event, .. } => {
                live_owner && event.state == ElementState::Pressed
            }
            WindowEvent::PointerLeft { .. } => {
                self.tooltips.owns_parent(window_id)
                    || (live_owner && self.tooltips.owner().is_none())
            }
            WindowEvent::CloseRequested | WindowEvent::Destroyed => {
                self.tooltips.owns_parent(window_id)
            }
            _ => false,
        };
        if dismiss {
            self.comms.tooltip_context.invalidate();
            self.tooltips.hide();
        }
        if self.handle_native_menu_bar_event(window_id, event)
            || self.handle_native_menu_bar_key(window_id, event)
        {
            return true;
        }
        if let (Some(gpu), Some(renderer)) = (&self.gpu, &mut self.renderer)
            && self
                .menus
                .event(window_id, event, &gpu.device, &gpu.queue, renderer)
        {
            // Reconcile native hierarchy changes after this event batch,
            // never while winit is dispatching a borrowed update batch.
            while let Some(index) = self.menus.take_result() {
                self.comms.send_input(InputEvent::MenuSelection {
                    index: index.index(),
                    token: Some(index.token),
                });
            }
            self.sync_menu_heading();
            return true;
        }
        false
    }

    pub(super) fn handle_window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // On X11 and Windows, winit replays keys already held when a window
        // gains focus. That is state synchronization, not another editor or
        // menu command (GNU xterm.c handles focus separately from KeyPress).
        // Keep synthetic releases flowing to consumers such as webviews so
        // they can clear held-key state on focus loss. ModifiersChanged also
        // remains independent of this text/command admission boundary.
        if matches!(
            &event,
            WindowEvent::KeyboardInput {
                is_synthetic: true,
                event: KeyEvent {
                    state: ElementState::Pressed,
                    ..
                },
                ..
            }
        ) {
            return;
        }
        if matches!(
            &event,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::PointerButton { .. }
                | WindowEvent::PointerMoved { .. }
                | WindowEvent::MouseWheel { .. }
        ) && let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id)
        {
            window_state.render.note_input_for_bell();
        }
        if self.handle_pre_lifecycle_window_event(window_id, &event) {
            // A popup that takes the pointer also takes the release.
            if matches!(
                &event,
                WindowEvent::PointerButton { .. } | WindowEvent::PointerMoved { .. }
            ) {
                self.end_scroll_bar_grab();
            }
            return;
        }
        // Ignore late events from destroyed native popups or frame windows.
        if self.frame_windows.get_by_winit(window_id).is_none() {
            return;
        }
        if self.lifecycle_flags.is_shutting_down() {
            tracing::debug!(
                "Dropping window event after shutdown requested: {:?}",
                event
            );
            return;
        }

        match event {
            WindowEvent::CloseRequested => {
                tracing::info!("Window close requested");
                let emacs_fid = self.emacs_frame_for_window_event(window_id);
                // Like GNU's DELETE_WINDOW_EVENT, this asks Lisp to decide.
                // Saving, confirmation dialogs, and delete-frame hooks still
                // need this window and the live render command receiver.
                self.comms.send_input(InputEvent::WindowClose {
                    emacs_frame_id: emacs_fid,
                });
            }

            WindowEvent::Destroyed => {
                let is_primary = self.frame_windows.is_primary_winit(window_id);
                let emacs_fid = self.emacs_frame_for_window_event(window_id);
                tracing::info!(
                    "Window destroyed: winit={:?} emacs_frame_id=0x{:x} primary={}",
                    window_id,
                    emacs_fid,
                    is_primary
                );
                if is_primary {
                    self.lifecycle_flags.request_shutdown(
                        super::state::RenderShutdownReason::NativeWindowDestroyed,
                    );
                    self.exit_after_webview_shutdown(event_loop);
                } else {
                    self.frame_windows.request_destroy(emacs_fid);
                }
            }

            WindowEvent::SurfaceResized(size) => {
                tracing::info!(
                    "WindowEvent::SurfaceResized: {}x{}",
                    size.width,
                    size.height
                );
                let is_minimized = self.live_window_is_minimized(window_id);
                self.reconcile_native_iconify_state(
                    window_id,
                    super::frame_windows::NativeVisibilityObservation::SurfaceResized {
                        non_empty: size.width > 0 && size.height > 0,
                        is_minimized,
                    },
                );
                self.monitor_refresh_gate.mark_dirty();
                self.reconcile_window_scale(
                    window_id,
                    super::surface_resize::ScaleReconciliationTrigger::WindowSurfaceResized,
                );

                self.apply_native_surface_resize(window_id, size);
            }

            WindowEvent::Moved(position) => {
                let is_minimized = self.live_window_is_minimized(window_id);
                self.reconcile_native_iconify_state(
                    window_id,
                    super::frame_windows::NativeVisibilityObservation::PositionChanged {
                        is_minimized,
                    },
                );
                self.monitor_refresh_gate.mark_dirty();
                self.reconcile_window_scale(
                    window_id,
                    super::surface_resize::ScaleReconciliationTrigger::WindowMoved,
                );
                let emacs_fid = self.emacs_frame_for_window_event(window_id);
                if let Some(ws) = self.frame_windows.get_by_winit_mut(window_id)
                    && ws.visibility.allows_position_publication(is_minimized)
                {
                    ws.publish_moved_position(&self.comms, emacs_fid, position);
                }
            }

            WindowEvent::Focused(focused) => {
                let is_minimized = self.live_window_is_minimized(window_id);
                self.reconcile_native_iconify_state(
                    window_id,
                    super::frame_windows::NativeVisibilityObservation::FocusChanged {
                        focused,
                        is_minimized,
                    },
                );
                if !focused {
                    self.drop_scroll_bar_grab(window_id);
                }
                if focused {
                    self.reconcile_window_scale(
                        window_id,
                        super::surface_resize::ScaleReconciliationTrigger::WindowFocused,
                    );
                }
                #[cfg(target_os = "macos")]
                if focused {
                    if let Some(window) = self
                        .frame_windows
                        .get_by_winit_mut(window_id)
                        .and_then(|state| state.window())
                    {
                        self.macos_services.attach(window.as_ref());
                    }
                    self.update_menu_bar_visibility();
                }
                if focused {
                    self.retry_pending_platform_selections(event_loop);
                }
                if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
                    window_state.set_os_focused(focused);
                }
                let emacs_fid = self.keyboard_frame_for_window_event(window_id);
                if let Some(sched_id) = self.frame_windows.event_frame_for_winit(window_id) {
                    self.frame_coordinator
                        .set_focused(super::frame_sched::NativeWindowId(sched_id), focused);
                }
                if !focused {
                    // Focus left: any held modifier or modifier-side
                    // observation is stale (if a key like Ctrl in C-z is
                    // released while minimized or unfocused, this window will
                    // not receive its key-up), so clear both aggregate and
                    // per-side modifier state before focus returns.
                    self.modifier_sides.reset();
                    self.modifier_state = winit::keyboard::ModifiersState::empty();
                    self.modifiers = 0;
                }
                let (retirements, cleared_preedit) = if focused {
                    (Vec::new(), false)
                } else {
                    let menu_owns_focus = self.menus.owns_parent(window_id);
                    self.frame_windows
                        .get_by_winit_mut(window_id)
                        .map(|window| {
                            let active = window.render.chrome.interaction.menu_bar_active;
                            let compact = window.render.chrome.interaction.compact_bar_menu_active;
                            let retirements = window.render.cancel_pointer_interaction().1;
                            let cleared_preedit = if menu_owns_focus {
                                // A native menu's keyboard grab must not erase
                                // the heading used for hover/click switching.
                                window.render.chrome.interaction.menu_bar_active = active;
                                window.render.chrome.interaction.compact_bar_menu_active = compact;
                                false
                            } else {
                                // Focus left the window for another surface or
                                // app; clear any active IME preedit so stale
                                // composition state cannot suppress keyboard
                                // input or strand an inline preedit overlay.
                                // Keep the cached IME cursor area intact so we
                                // do not emit IMK Mach IPC during focus-loss
                                // teardown or strand candidate boxes at (0, 0)
                                // on focus return.
                                let _ = window.render.clear_ime_preedit();
                                window.render.clear_ime_preedit_for_evaluator()
                            };
                            (retirements, cleared_preedit)
                        })
                        .unwrap_or_default()
                };
                if cleared_preedit {
                    self.comms.send_input(InputEvent::ImePreedit {
                        text: None,
                        cursor_range: None,
                        emacs_frame_id: emacs_fid,
                    });
                }
                // GNU whole-frame active/inactive alpha follows native focus,
                // including a loss with no evaluator content change.
                self.comms
                    .frame_opacity
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .focus(emacs_fid, focused);
                self.refresh_frame_opacity();
                self.comms.send_input(InputEvent::WindowFocus {
                    focused,
                    emacs_frame_id: emacs_fid,
                });
                for presentation in retirements {
                    self.comms
                        .send_input(InputEvent::PresentationRetired { presentation });
                }
            }

            WindowEvent::Occluded(occluded) => {
                tracing::info!("WindowEvent::Occluded: {occluded}");
                let is_minimized = self.live_window_is_minimized(window_id);
                self.reconcile_native_iconify_state(
                    window_id,
                    super::frame_windows::NativeVisibilityObservation::OccludedChanged {
                        occluded,
                        is_minimized,
                    },
                );
                // Occlusion is scheduling input: an occluded window presents
                // nothing; exposure issues exactly one recovery frame. On
                // Wayland this event also stands in for hidden/minimized,
                // where frame callbacks would otherwise stop delivering.
                // On X11 a window manager can configure a not-yet-mapped
                // client (EXWM resizes before MapWindow); its swapchain can
                // become outdated while hidden, so exposure must refresh the
                // surface before presenting again.
                let mut reconfigured = false;
                if !occluded
                    && let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id)
                    && let super::frame_windows::FrameLifecycle::Active { native, .. } =
                        &mut window_state.lifecycle
                {
                    native.mark_surface_needs_configure();
                    window_state.render.mark_dirty();
                    reconfigured = true;
                }
                if let Some(sched_id) = self.frame_windows.event_frame_for_winit(window_id) {
                    let id = super::frame_sched::NativeWindowId(sched_id);
                    let action = self.frame_coordinator.set_occluded(id, occluded);
                    if (action == super::frame_sched::PacingAction::RequestRedraw || reconfigured)
                        && let Some(window_state) = self.frame_windows.get(sched_id)
                    {
                        window_state.request_redraw();
                    }
                }
            }

            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed {
                    let is_minimized = self.live_window_is_minimized(window_id);
                    self.reconcile_native_iconify_state(
                        window_id,
                        super::frame_windows::NativeVisibilityObservation::UserInput {
                            is_minimized,
                        },
                    );
                }
                let native_key =
                    super::input::native_editor_keysym(&event).map(FrontendKey::Keysym);
                let KeyEvent {
                    logical_key,
                    state,
                    text,
                    physical_key,
                    ..
                } = event;
                let logical_key = Self::name_by_text(logical_key, text.as_deref());
                // Side facts first: the modifier keys' own events are the
                // only place winit distinguishes left from right, and they
                // must be recorded before anything consumes the aggregate.
                self.track_modifier_key(physical_key, state == ElementState::Pressed);
                #[cfg(feature = "webview")]
                if let Some(target) = self.focused_webview {
                    use winit::platform::scancode::PhysicalKeyExtScancode;

                    // WebView input uses the toolkit's logical key mapping
                    // and its own numeric key-value contract. The NS keysym
                    // table applies to Emacs editor events below.
                    let key_value = match Self::translate_key_input(&logical_key) {
                        Some(FrontendKey::Character(character)) => character as u32,
                        Some(FrontendKey::Keysym(keysym)) => keysym,
                        None => 0,
                    };
                    if key_value != 0
                        && let Some(system) = self.webview_system.as_mut()
                    {
                        let input = neomacs_webview::WebViewInput::Keyboard {
                            key_value,
                            hardware_key_code: physical_key.to_scancode().unwrap_or(0),
                            state: match state {
                                ElementState::Pressed => neomacs_webview::ButtonState::Pressed,
                                ElementState::Released => neomacs_webview::ButtonState::Released,
                            },
                            modifiers: Self::webview_modifiers(self.modifiers),
                        };
                        if let Err(error) = system.input(target, input) {
                            tracing::warn!(view = %target.view(), %error, "dropping WebView keyboard input");
                        }
                    }
                }
                if state == ElementState::Pressed {
                    tracing::debug!(
                        "KeyboardInput: logical_key={:?} physical_key={:?} text={:?} mods={} ime={}",
                        logical_key,
                        physical_key,
                        text,
                        self.modifiers,
                        self.frame_windows
                            .primary_window()
                            .is_some_and(|ws| ws.render.has_ime_preedit())
                    );
                }
                let is_primary = self.frame_windows.is_primary_winit(window_id);
                let ime_preedit_active = self.frame_windows.get_by_winit(window_id).map_or_else(
                    || {
                        is_primary
                            && self
                                .frame_windows
                                .primary_window()
                                .is_some_and(|ws| ws.render.has_ime_preedit())
                    },
                    |ws| ws.render.has_ime_preedit(),
                );
                if ime_preedit_active {
                    tracing::debug!(
                        "IME preedit active, suppressing KeyboardInput: {:?}",
                        logical_key
                    );
                } else {
                    let mut handled_via_text = false;
                    if state == ElementState::Pressed
                        && native_key.is_none()
                        && Self::should_use_committed_text(&logical_key)
                        && let Some(ref txt) = text
                    {
                        let s = txt.as_str();
                        // The committed-text vs chord decision is GNU's
                        // shift-like vs control-like split, so it cooks the
                        // :ordinary slots for a printable key
                        // (`src/nsterm.m:7318-7339`).
                        let ordinary_modifiers =
                            self.cook_modifiers(ModifierEventKind::Ordinary).bits();
                        if let Some(control_keysym) = Self::translate_control_text(s) {
                            tracing::debug!(
                                "KeyboardInput control text path: text={:?} keysym=0x{:04x} mods=0x{:x}",
                                s,
                                control_keysym,
                                ordinary_modifiers
                            );
                            self.comms.send_input(InputEvent::Key {
                                key: FrontendKey::Keysym(control_keysym),
                                modifiers: ordinary_modifiers,
                                pressed: true,
                                emacs_frame_id: self.keyboard_frame_for_window_event(window_id),
                            });
                            self.record_idle_dim_activity(window_id);
                            self.record_typing_speed_keypress(window_id);
                            handled_via_text = true;
                        } else if let Some(keys) =
                            Self::translate_committed_text(s, ordinary_modifiers)
                        {
                            tracing::debug!(
                                "KeyboardInput committed text path: text={:?} keys={:?} mods=0x{:x}",
                                s,
                                keys,
                                ordinary_modifiers
                            );
                            for key in keys {
                                tracing::debug!(
                                    "Queueing text key event: key={:?} mods=0x{:x}",
                                    key,
                                    ordinary_modifiers
                                );
                                self.comms.send_input(InputEvent::Key {
                                    key,
                                    modifiers: ordinary_modifiers,
                                    pressed: true,
                                    emacs_frame_id: self.keyboard_frame_for_window_event(window_id),
                                });
                                self.record_idle_dim_activity(window_id);
                                self.record_typing_speed_keypress(window_id);
                            }
                            handled_via_text = true;
                        }
                    }
                    if !handled_via_text {
                        // `logical_key` is the layout's key with Shift applied
                        // and no command modifier folded in, which is what GNU
                        // reads for a command chord. macOS is the one window
                        // system that would compose an Option chord into
                        // another character first, and the frame window asks
                        // it not to (`apply_option_key_policy`). For AppKit
                        // function keys use the native keysym when available.
                        let key = native_key.or_else(|| Self::translate_key_input(&logical_key));
                        if let Some(key) = key {
                            let key_modifiers = match key {
                                FrontendKey::Character(_) => {
                                    self.cook_modifiers(ModifierEventKind::Ordinary).bits()
                                }
                                FrontendKey::Keysym(keysym) => self.cooked_key_modifiers(keysym),
                            };
                            tracing::debug!(
                                "KeyboardInput translated path: logical_key={:?} physical_key={:?} key={:?} mods=0x{:x} pressed={}",
                                logical_key,
                                physical_key,
                                key,
                                key_modifiers,
                                state == ElementState::Pressed
                            );
                            if state == ElementState::Pressed {
                                self.record_typing_speed_keypress(window_id);
                            }
                            if self.effects.idle_dim.enabled {
                                self.record_idle_dim_activity(window_id);
                            }
                            let (receipt, token) =
                                self.comms.send_input_with_receipt(InputEvent::Key {
                                    key,
                                    modifiers: key_modifiers,
                                    pressed: state == ElementState::Pressed,
                                    emacs_frame_id: self.keyboard_frame_for_window_event(window_id),
                                });
                            if let Some(receipt) = receipt
                                && let Some(window) = self.frame_windows.get_by_winit_mut(window_id)
                            {
                                window
                                    .render
                                    .compositor
                                    .input_scroll
                                    .observe_input(receipt, token);
                            }
                        } else if state == ElementState::Pressed {
                            tracing::debug!(
                                "KeyboardInput dropped after translation: logical_key={:?} physical_key={:?} text={:?} mods=0x{:x}",
                                logical_key,
                                physical_key,
                                text,
                                self.modifiers
                            );
                        }
                    }
                }
            }

            event @ (WindowEvent::PointerButton { .. }
            | WindowEvent::PointerEntered { .. }
            | WindowEvent::PointerMoved { .. }
            | WindowEvent::PointerLeft { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::PinchGesture { .. }) => {
                if matches!(
                    &event,
                    WindowEvent::PointerButton {
                        state: ElementState::Pressed,
                        ..
                    }
                ) {
                    let is_minimized = self.live_window_is_minimized(window_id);
                    self.reconcile_native_iconify_state(
                        window_id,
                        super::frame_windows::NativeVisibilityObservation::UserInput {
                            is_minimized,
                        },
                    );
                }
                let _ = self.dispatch_pointer_window_event(window_id, event);
            }

            WindowEvent::RedrawRequested => {
                let is_minimized = self.live_window_is_minimized(window_id);
                self.reconcile_native_iconify_state(
                    window_id,
                    super::frame_windows::NativeVisibilityObservation::RedrawRequested {
                        is_minimized,
                    },
                );
                self.complete_pending_scale_change(window_id);
                super::frame_stats::count(&super::frame_stats::REDRAW_EVENTS);
                if let Some(emacs_fid) = self.frame_windows.event_frame_for_winit(window_id) {
                    // A paint inside the modal size/move loop is the one
                    // place that still runs while `about_to_wait` cannot.
                    // Drain before the coordinator draws. The coordinator
                    // remains the only present.
                    let in_size_move = self.frame_windows.get(emacs_fid).is_some_and(|window| {
                        window.render.native_size_move()
                            == super::native_size_move::NativeSizeMove::InLoop
                    });
                    if in_size_move {
                        self.poll_frame();
                    }
                }
                if let Some(emacs_fid) = self.frame_windows.event_frame_for_winit(window_id) {
                    use super::frame_sched::{
                        ClockSource, FrameTick, NativeWindowId, PacingAction,
                    };
                    let sched_id = NativeWindowId(emacs_fid);
                    let now = neomacs_display_protocol::frame_time::observe_platform_now();
                    let estimated_interval = self
                        .frame_windows
                        .get(emacs_fid)
                        .map(|window_state| {
                            std::time::Duration::from_secs_f64(
                                1.0 / f64::from(Self::window_max_rate(window_state).get()),
                            )
                        })
                        .unwrap_or(std::time::Duration::from_millis(16));
                    let tick = FrameTick {
                        frame_time: now,
                        target_presentation_time: now.plus(estimated_interval),
                        estimated_interval,
                        source: ClockSource::Synthetic,
                    };
                    let mut plan = self.frame_coordinator.begin_frame(sched_id, tick);
                    // Occluded/hidden windows present nothing. begin_frame
                    // already returns no work while ineligible; skipping the
                    // render here makes that concrete and avoids servicing an
                    // OS-delivered RedrawRequested for a surface the
                    // compositor is not showing.
                    if !self.frame_coordinator.is_eligible(sched_id) {
                        super::frame_stats::count_plan(sched_id, &plan);
                        return;
                    }
                    if !plan.should_present {
                        // Nothing we scheduled explains this tick, and this is
                        // the one place that knows why: the event came from the
                        // window system (expose, resize, first map) or from a
                        // recovery path that requests a redraw on the window
                        // directly. Both need the surface repainted, so the
                        // frame is granted under a reason of its own rather
                        // than rendered unattributed.
                        plan = self.frame_coordinator.platform_redraw_plan(sched_id, tick);
                    }
                    super::frame_stats::count_plan(sched_id, &plan);
                    if plan.reasons.is_empty() {
                        super::frame_stats::count(
                            &super::frame_stats::UNATTRIBUTED_SUBMISSION_ATTEMPTS,
                        );
                        debug_assert!(
                            false,
                            "every presented frame must name a demand reason (invariant 12)"
                        );
                    }
                    if let Some(renderer) = self.renderer.as_mut() {
                        renderer.set_frame_sample(plan.tick.sample());
                    }
                    // Stage 4: any compositor-only plan can use the retained
                    // static scene and sample just its dynamic layers (cursor,
                    // frame post, and later compositor effects). Any stronger
                    // work class renders fully.
                    let compositor_only = matches!(
                        plan.work,
                        super::frame_sched::RenderWork::CompositeOnly { .. }
                    );
                    let result = self.render_frame_window_hinted(emacs_fid, compositor_only);
                    let action = self.frame_coordinator.finish_frame(
                        sched_id,
                        &plan,
                        result,
                        neomacs_display_protocol::frame_time::observe_platform_now(),
                    );
                    if action == PacingAction::RequestRedraw
                        && let Some(window_state) = self.frame_windows.get(emacs_fid)
                    {
                        window_state.request_redraw();
                    }
                    // A paint after the withhold deadline stops the timer. The
                    // timer itself is what invalidates while the size is unmet.
                    if let Some(window_state) = self.frame_windows.get_mut(emacs_fid) {
                        let withheld = window_state.render.native_resize_withheld();
                        window_state
                            .render
                            .native_size_move
                            .sync_withheld_timer(withheld);
                    }
                }
            }

            WindowEvent::ModifiersChanged(mods) => {
                let old_modifiers = self.modifiers;
                let state = mods.state();
                self.modifier_state = state;
                // Cook through the NS modifier policy: the raw per-side
                // facts (which side of command/option/control was tracked
                // down) go through `EV_MODIFIERS2` with the mouse kind,
                // which is the kind pointer and WebView consumers
                // correspond to (`src/nsterm.m:425`).
                self.modifiers = self.cook_modifiers(ModifierEventKind::Mouse).bits();
                tracing::debug!(
                    "ModifiersChanged: old=0x{:x} new=0x{:x} shift={} ctrl={} alt={} super={}",
                    old_modifiers,
                    self.modifiers,
                    state.shift_key(),
                    state.control_key(),
                    state.alt_key(),
                    state.meta_key()
                );
                if self.modifiers != old_modifiers {
                    self.record_idle_dim_activity(window_id);
                }
            }

            WindowEvent::Ime(ime_event) => match ime_event {
                // Surrounding-text support is not advertised by our IME policy.
                winit::event::Ime::DeleteSurrounding { .. } => {}
                winit::event::Ime::Enabled => {
                    if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
                        window_state.enable_ime();
                        if let Some(target) = window_state.render.cursor.target_cloned() {
                            Self::update_frame_window_ime_cursor_area_if_needed(
                                window_state,
                                &target,
                            );
                        }
                    }
                    tracing::info!("IME enabled");
                }
                winit::event::Ime::Disabled => {
                    let emacs_frame_id = self.keyboard_frame_for_window_event(window_id);
                    let cleared_evaluator_preedit = if let Some(window_state) =
                        self.frame_windows.get_by_winit_mut(window_id)
                    {
                        window_state.disable_ime();
                        window_state.render.clear_ime_preedit_for_evaluator()
                    } else {
                        false
                    };
                    if cleared_evaluator_preedit {
                        self.comms.send_input(InputEvent::ImePreedit {
                            text: None,
                            cursor_range: None,
                            emacs_frame_id,
                        });
                    }
                    tracing::info!("IME disabled");
                }
                winit::event::Ime::Commit(text) => {
                    tracing::debug!("IME Commit: '{}'", text);
                    let emacs_frame_id = self.keyboard_frame_for_window_event(window_id);
                    let cleared_evaluator_preedit = if let Some(window_state) =
                        self.frame_windows.get_by_winit_mut(window_id)
                    {
                        let _ = window_state.render.clear_ime_preedit();
                        window_state.render.clear_ime_preedit_for_evaluator()
                    } else {
                        false
                    };
                    if cleared_evaluator_preedit {
                        self.comms.send_input(InputEvent::ImePreedit {
                            text: None,
                            cursor_range: None,
                            emacs_frame_id,
                        });
                    }
                    for ch in text.chars() {
                        if ch != '\0' {
                            self.comms.send_input(InputEvent::Key {
                                key: FrontendKey::Character(ch),
                                modifiers: 0,
                                pressed: true,
                                emacs_frame_id,
                            });
                            self.record_idle_dim_activity(window_id);
                            self.record_typing_speed_keypress(window_id);
                        }
                    }
                }
                winit::event::Ime::Preedit(text, cursor_range) => {
                    tracing::debug!("IME Preedit: '{}' cursor: {:?}", text, cursor_range);
                    let emacs_frame_id = self.keyboard_frame_for_window_event(window_id);
                    let notify_evaluator = if let Some(window_state) =
                        self.frame_windows.get_by_winit_mut(window_id)
                    {
                        let _ = window_state
                            .render
                            .set_ime_preedit(text.clone(), cursor_range);
                        let notify = window_state.render.update_ime_preedit_for_evaluator(
                            emacs_frame_id,
                            text.clone(),
                            cursor_range,
                        );
                        if let Some(target) = window_state.render.cursor.target_cloned() {
                            Self::update_frame_window_ime_cursor_area_if_needed(
                                window_state,
                                &target,
                            );
                        }
                        notify
                    } else {
                        false
                    };
                    if notify_evaluator {
                        self.comms.send_input(InputEvent::ImePreedit {
                            text: (!text.is_empty()).then_some(text),
                            cursor_range,
                            emacs_frame_id,
                        });
                    }
                }
            },

            WindowEvent::DragEntered { id, position } => {
                use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
                use winit::event_loop::DndAction;

                let kind = event_loop.data_transfer(id).ok().and_then(|data| {
                    super::file_drop::DropKind::offered(|hint| data.has_type(hint))
                });
                let mut prefetch_serial = None;
                if let Some(kind) = kind {
                    let _ = event_loop.set_valid_dnd_actions(id, &[DndAction::Copy]);
                    // Preserve Wayland prefetch while the offer is live.
                    // The transfer can complete on either side of DragDropped.
                    let is_wayland = event_loop.display_handle().is_ok_and(|handle| {
                        matches!(handle.as_raw(), RawDisplayHandle::Wayland(_))
                    });
                    if is_wayland {
                        prefetch_serial =
                            event_loop.fetch_data_transfer(id, &kind.type_hint()).ok();
                    }
                }
                self.file_drops
                    .on_drag_entered(id, window_id, position, kind, prefetch_serial);
            }
            WindowEvent::DragPosition { id, position, .. } => {
                self.file_drops.on_drag_position(id, window_id, position);
            }
            WindowEvent::DragLeft { id } => {
                self.file_drops.on_drag_left(id);
            }
            WindowEvent::DragDropped { id, .. } => {
                let physical_pos = self.file_drops.drag_position(id, window_id);
                let Some(drop_target) = self.resolve_file_drop_target(window_id, physical_pos)
                else {
                    self.file_drops.on_drag_left(id);
                    return;
                };
                match self.file_drops.on_drag_dropped(id, drop_target) {
                    super::file_drop::DropResolution::Ready(Some(event)) => {
                        self.comms.send_input(event);
                    }
                    super::file_drop::DropResolution::Ready(None)
                    | super::file_drop::DropResolution::WaitingOnPrefetch => {}
                    super::file_drop::DropResolution::FetchNow(kind) => {
                        if let Ok(serial) = event_loop.fetch_data_transfer(id, &kind.type_hint()) {
                            self.file_drops.register_drop_fetch(serial, drop_target);
                        }
                    }
                }
            }
            WindowEvent::DataTransferReceived { serial, value, .. } => {
                let payload = super::file_drop::extract_drop_payload(value.as_ref());
                if let Some(event) = self.file_drops.on_data_transfer_received(serial, payload) {
                    self.comms.send_input(event);
                }
            }

            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.monitor_refresh_gate.mark_dirty();
                let effective_scale = effective_window_scale_factor(scale_factor);
                if let Some(ws) = self.frame_windows.get_by_winit_mut(window_id) {
                    tracing::info!(
                        "Scale factor changed for frame 0x{:x}: previous_effective={} raw={} effective={}",
                        ws.render.emacs_frame_id,
                        ws.scale_factor(),
                        scale_factor,
                        effective_scale
                    );
                    ws.pending_scale_factor = Some(scale_factor);
                }
            }

            _ => {}
        }
    }

    fn resolve_file_drop_target(
        &self,
        window_id: WindowId,
        physical_pos: Option<winit::dpi::PhysicalPosition<f64>>,
    ) -> Option<super::file_drop::ResolvedDropTarget> {
        let window_state = self.frame_windows.get_by_winit(window_id)?;
        let scale = window_state.scale_factor();
        let (lx, ly) = match physical_pos {
            Some(pos) => ((pos.x / scale) as f32, (pos.y / scale) as f32),
            None => window_state.render.mouse_pos,
        };
        let owner = Self::pointer_owner(window_state, lx, ly);
        let (x, y, target_frame_id) =
            owner
                .target()
                .unwrap_or((lx, ly, window_state.render.emacs_frame_id));
        let position = crate::thread_comm::PointerPosition {
            x,
            y,
            target_frame_id,
            time: neomacs_display_protocol::frame_time::observe_platform_now(),
        };
        let target = match Self::positioned_pointer_target(&window_state.render, owner, position) {
            Ok(target) => target,
            Err(error) => {
                tracing::error!(
                    ?error,
                    target_frame_id,
                    x,
                    y,
                    "rejecting incoherent presented file-drop hit"
                );
                crate::thread_comm::PointerTarget::Unpresented
            }
        };
        Some(super::file_drop::ResolvedDropTarget { position, target })
    }
}
