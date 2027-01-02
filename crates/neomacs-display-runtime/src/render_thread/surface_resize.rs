//! Native resize completion, whether returned synchronously or delivered later.

use super::RenderApp;
use super::state::{effective_window_scale_factor, emacs_pixels_from_window_size};
use crate::thread_comm::{InputEvent, RenderComms};
use neovm_core::window::GuiResizeRequestId;
use winit::{dpi::PhysicalSize, window::WindowId};

const SCALE_RECONCILIATION_EPSILON: f64 = 1e-6;
#[cfg(any(target_os = "windows", test))]
const WIN32_STANDARD_DPI: f64 = 96.0;

/// Event-loop or native trigger that asks the render thread to verify each
/// window's cached effective scale against the live platform DPI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScaleReconciliationTrigger {
    MonitorsChanged,
    WindowsDisplayChange,
    WindowFocused,
    WindowMoved,
    WindowSurfaceResized,
}

/// Outcome of comparing a window's cached effective scale against a newly
/// observed live raw platform scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ScaleReconciliation {
    Unchanged,
    ApplyScale {
        previous_effective: f64,
        raw_scale: f64,
        effective_scale: f64,
    },
}

/// Authoritative live raw scale factor observed for a native window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ObservedWindowScale {
    pub(crate) raw_scale: f64,
    /// True on Windows when the monitor's current effective DPI differs from
    /// `GetDpiForWindow(hwnd)` (typical after an RDP-to-local session switch
    /// where Windows omits `WM_DPICHANGED` for existing windows).
    pub(super) window_dpi_lags_monitor: bool,
}

pub(super) fn reconcile_observed_scale(
    current_effective: f64,
    observed_raw: f64,
) -> ScaleReconciliation {
    if !observed_raw.is_finite() || observed_raw <= 0.0 {
        return ScaleReconciliation::Unchanged;
    }
    let effective_scale = effective_window_scale_factor(observed_raw);
    if (effective_scale - current_effective).abs() > SCALE_RECONCILIATION_EPSILON {
        ScaleReconciliation::ApplyScale {
            previous_effective: current_effective,
            raw_scale: observed_raw,
            effective_scale,
        }
    } else {
        ScaleReconciliation::Unchanged
    }
}

/// Select the most authoritative Win32 scale factor from live monitor DPI,
/// window DPI, and winit's cached monitor/window scales.
///
/// After disconnecting an RDP session and returning to the local console
/// desktop, Windows can omit `WM_DPICHANGED` for existing frames, leaving both
/// `winit-win32`'s cached scale and `GetDpiForWindow` stuck at the RDP DPI
/// while `GetDpiForMonitor(MonitorFromWindow(...))` already reflects the local
/// monitor's true effective DPI.
#[cfg(any(target_os = "windows", test))]
fn select_windows_observed_scale(
    monitor_dpi: Option<u32>,
    window_dpi: Option<u32>,
    winit_monitor_scale: Option<f64>,
    winit_window_scale: f64,
) -> ObservedWindowScale {
    let monitor_dpi = monitor_dpi.filter(|&dpi| dpi > 0);
    let window_dpi = window_dpi.filter(|&dpi| dpi > 0);
    let winit_monitor_scale = winit_monitor_scale.filter(|&scale| scale.is_finite() && scale > 0.0);

    if let Some(mon_dpi) = monitor_dpi {
        ObservedWindowScale {
            raw_scale: f64::from(mon_dpi) / WIN32_STANDARD_DPI,
            window_dpi_lags_monitor: window_dpi.is_some_and(|win_dpi| win_dpi != mon_dpi),
        }
    } else if let Some(win_dpi) = window_dpi {
        ObservedWindowScale {
            raw_scale: f64::from(win_dpi) / WIN32_STANDARD_DPI,
            window_dpi_lags_monitor: false,
        }
    } else if let Some(mon_scale) = winit_monitor_scale {
        ObservedWindowScale {
            raw_scale: mon_scale,
            window_dpi_lags_monitor: false,
        }
    } else {
        ObservedWindowScale {
            raw_scale: winit_window_scale,
            window_dpi_lags_monitor: false,
        }
    }
}

/// Observe the live raw DPI scale factor for a native window.
///
/// On Windows, queries `GetDpiForMonitor(MonitorFromWindow(hwnd,
/// MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI)` and `GetDpiForWindow(hwnd)`
/// directly so stale `winit-win32` cached scales after RDP/local transitions
/// cannot pin existing frames at the previous session's DPI.
pub(crate) fn observe_live_window_scale(window: &dyn winit::window::Window) -> ObservedWindowScale {
    #[cfg(target_os = "windows")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::Foundation::{HWND, S_OK};
        use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};

        let mut monitor_dpi = None;
        let mut window_dpi = None;
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            let hwnd = win32.hwnd.get() as HWND;
            // SAFETY: `hwnd` comes from `window.window_handle()` for this live
            // Win32 window. `MonitorFromWindow`, `GetDpiForMonitor`, and
            // `GetDpiForWindow` are read-only queries with valid stack out-ptrs.
            unsafe {
                let hmonitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                if !hmonitor.is_null() {
                    let mut dpi_x: u32 = 0;
                    let mut dpi_y: u32 = 0;
                    if GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y)
                        == S_OK
                        && dpi_x > 0
                    {
                        monitor_dpi = Some(dpi_x);
                    }
                }
                let raw_win_dpi = GetDpiForWindow(hwnd);
                if raw_win_dpi > 0 {
                    window_dpi = Some(raw_win_dpi);
                }
            }
        }
        let winit_monitor_scale = window.current_monitor().map(|m| m.scale_factor());
        select_windows_observed_scale(
            monitor_dpi,
            window_dpi,
            winit_monitor_scale,
            window.scale_factor(),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        ObservedWindowScale {
            raw_scale: window.scale_factor(),
            window_dpi_lags_monitor: false,
        }
    }
}

/// Ask Windows to recompute non-client frame metrics/titlebar DPI once when an
/// existing window's cached DPI lags its monitor after an RDP/local switch.
#[cfg(target_os = "windows")]
fn refresh_windows_frame_dpi(window: &dyn winit::window::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };

    if let Ok(handle) = window.window_handle()
        && let RawWindowHandle::Win32(win32) = handle.as_raw()
    {
        let hwnd = win32.hwnd.get() as HWND;
        // SAFETY: `hwnd` is a live top-level Win32 window owned by this thread.
        // Passing `SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE |
        // SWP_FRAMECHANGED` only notifies Win32 to refresh non-client frame
        // geometry without changing position, size, z-order, or activation.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

/// A request is not a completion. In particular, winit's immediate result may
/// be the old size if the platform rejected the request, and need not produce
/// a later event. Never substitute the requested dimensions for this result.
#[must_use]
pub(super) enum ResizeRequestOutcome {
    Applied {
        window: WindowId,
        size: PhysicalSize<u32>,
        resize_request_id: Option<GuiResizeRequestId>,
    },
    Unchanged {
        window: WindowId,
        resize_request_id: Option<GuiResizeRequestId>,
    },
    /// A hidden frame without a window took the size at once.
    AppliedWithoutWindow {
        emacs_frame_id: u64,
        emacs_size: (u32, u32),
        scale_factor: f64,
        resize_request_id: Option<GuiResizeRequestId>,
    },
    AwaitingConfigure,
    PendingRealization,
}

impl RenderApp {
    /// Reconcile a single window's cached effective scale against the live
    /// platform scale. Queues `pending_scale_factor` when the live scale
    /// drifted without a `WindowEvent::ScaleFactorChanged` (for example on
    /// Windows when switching from an RDP session back to the local desktop).
    pub(super) fn reconcile_window_scale(
        &mut self,
        window: WindowId,
        trigger: ScaleReconciliationTrigger,
    ) -> bool {
        #[cfg(target_os = "windows")]
        let mut frame_dpi_refresh_target: Option<
            std::sync::Arc<dyn winit::window::Window>,
        > = None;
        let changed = {
            let Some(ws) = self.frame_windows.get_by_winit_mut(window) else {
                return false;
            };
            let Some(observed) = ws
                .window()
                .map(|win| observe_live_window_scale(win.as_ref()))
            else {
                return false;
            };
            let baseline_effective = ws
                .pending_scale_factor
                .map(effective_window_scale_factor)
                .unwrap_or_else(|| ws.scale_factor());
            match reconcile_observed_scale(baseline_effective, observed.raw_scale) {
                ScaleReconciliation::Unchanged => false,
                ScaleReconciliation::ApplyScale {
                    previous_effective,
                    raw_scale,
                    effective_scale,
                } => {
                    tracing::info!(
                        ?trigger,
                        emacs_frame_id = format_args!("0x{:x}", ws.render.emacs_frame_id),
                        previous_effective,
                        raw_scale,
                        effective_scale,
                        window_dpi_lags_monitor = observed.window_dpi_lags_monitor,
                        "Reconciling stale window scale factor against live platform DPI"
                    );
                    ws.pending_scale_factor = Some(raw_scale);
                    #[cfg(target_os = "windows")]
                    if observed.window_dpi_lags_monitor {
                        frame_dpi_refresh_target = ws.window().cloned();
                    }
                    true
                }
            }
        };
        #[cfg(target_os = "windows")]
        if let Some(native_window) = frame_dpi_refresh_target {
            refresh_windows_frame_dpi(native_window.as_ref());
        }
        changed
    }

    pub(super) fn reconcile_all_window_scales(&mut self, trigger: ScaleReconciliationTrigger) {
        let windows: Vec<_> = self
            .frame_windows
            .windows
            .values()
            .filter_map(|ws| ws.window().map(|window| window.id()))
            .collect();
        for window in windows {
            self.reconcile_window_scale(window, trigger);
        }
    }

    /// Some backends deliver scale changes without a resize event. Once the
    /// callback has returned, sample the final native size before rendering or
    /// waiting. Never reinterpret our cached old size with the new scale.
    pub(super) fn complete_pending_scale_change(&mut self, window: WindowId) {
        let size = self.frame_windows.get_by_winit(window).and_then(|ws| {
            ws.pending_scale_factor?;
            ws.window()
                .map(|window| window.surface_size())
                .filter(|size| size.width > 0 && size.height > 0)
        });
        if let Some(size) = size {
            self.apply_native_surface_resize(window, size);
        }
    }

    pub(super) fn complete_pending_scale_changes(&mut self) {
        let windows: Vec<_> = self
            .frame_windows
            .windows
            .values()
            .filter_map(|ws| {
                ws.pending_scale_factor?;
                ws.window().map(|window| window.id())
            })
            .collect();
        for window in windows {
            self.complete_pending_scale_change(window);
        }
    }

    pub(super) fn complete_resize_request(&mut self, outcome: ResizeRequestOutcome) {
        match outcome {
            ResizeRequestOutcome::Applied {
                window,
                size,
                resize_request_id,
            } => {
                self.apply_native_surface_resize_with_completion(window, size, resize_request_id);
            }
            ResizeRequestOutcome::Unchanged {
                window,
                resize_request_id,
            } => {
                let emacs_fid = self
                    .frame_windows
                    .event_frame_for_winit(window)
                    .unwrap_or(0);
                publish_resize_request_completion(&self.comms, emacs_fid, resize_request_id);
            }
            ResizeRequestOutcome::AppliedWithoutWindow {
                emacs_frame_id,
                emacs_size: (width, height),
                scale_factor,
                resize_request_id,
            } => publish_native_resize(
                &self.comms,
                width,
                height,
                scale_factor,
                emacs_frame_id,
                resize_request_id,
            ),
            ResizeRequestOutcome::AwaitingConfigure | ResizeRequestOutcome::PendingRealization => {}
        }
    }

    pub(super) fn apply_native_surface_resize(
        &mut self,
        window: WindowId,
        size: PhysicalSize<u32>,
    ) {
        let matched_request_id = self
            .frame_windows
            .get_by_winit_mut(window)
            .and_then(|ws| ws.take_matching_pending_configure_request(size));
        self.apply_native_surface_resize_with_completion(window, size, matched_request_id);
    }

    fn apply_native_surface_resize_with_completion(
        &mut self,
        window: WindowId,
        size: PhysicalSize<u32>,
        resize_request_id: Option<GuiResizeRequestId>,
    ) {
        let emacs_fid = self
            .frame_windows
            .event_frame_for_winit(window)
            .unwrap_or(0);
        let is_primary = self.frame_windows.is_primary_winit(window);
        if let Some(ws) = self.frame_windows.get_by_winit_mut(window) {
            ws.handle_resize(size.width, size.height);
            if is_primary
                && self.effects.resize_padding.enabled
                && let Some(renderer) = self.renderer.as_ref()
            {
                renderer.trigger_transient_resize_padding(
                    &mut ws.render.compositor.renderer_effects,
                    neomacs_display_protocol::frame_time::observe_platform_now().into_instant(),
                );
            }
            let scale_factor = ws.scale_factor();
            let (content_width, content_height) = ws.content_size();
            let (width, height) =
                emacs_pixels_from_window_size(content_width, content_height, scale_factor);
            // The surface already has the new size, but the retained scene
            // was laid out for the old one. GNU queues the native size in the
            // resize handler (gtkutil.c:1159, delay=true) and the next
            // redisplay applies it before drawing (dispnew.c:6694-6742), so
            // it never draws the pre-resize layout on the resized surface.
            // The evaluator's relaid presentation arrives asynchronously
            // here; withhold the superseded extent until it does.
            ws.render.note_native_resize(width, height);
            ws.note_published_content_size(emacs_fid, width, height, scale_factor);
            publish_native_resize(
                &self.comms,
                width,
                height,
                scale_factor,
                emacs_fid,
                resize_request_id,
            );
            ws.observe_and_publish_outer_position_for_resize(
                &self.comms,
                emacs_fid,
                resize_request_id.is_some(),
            );
            ws.observe_and_publish_fullscreen(
                &self.comms,
                emacs_fid,
                super::frame_windows::FullscreenObservationContext::AfterNativeResize,
            );
            ws.observe_and_publish_frame_insets(&self.comms, emacs_fid);
        }
    }
}

/// Complete a resize request whose native allocation is already at the
/// published size and scale.
///
/// Emits only `WindowResizeRequestCompleted` (no spurious untagged
/// `WindowResize`), so a late reply to an already-timed-out no-op request
/// cannot prematurely retire a newer pending resize request via
/// `PendingGuiResize::after_native_size_applied`.
fn publish_resize_request_completion(
    comms: &RenderComms,
    emacs_frame_id: u64,
    resize_request_id: Option<GuiResizeRequestId>,
) {
    if let Some(request_id) = resize_request_id {
        comms.send_input(InputEvent::WindowResizeRequestCompleted {
            request_id,
            emacs_frame_id,
        });
    }
}

/// Native allocation observations remain authoritative independently of the
/// requested grid. A terminal reply retires only its own pending request,
/// after the evaluator has received the actual allocation, even on rejection.
fn publish_native_resize(
    comms: &RenderComms,
    width: u32,
    height: u32,
    scale_factor: f64,
    emacs_frame_id: u64,
    resize_request_id: Option<GuiResizeRequestId>,
) {
    comms.send_input(InputEvent::WindowResize {
        width,
        height,
        scale_factor,
        emacs_frame_id,
    });
    publish_resize_request_completion(comms, emacs_frame_id, resize_request_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread_comm::ThreadComms;

    #[test]
    fn terminal_resize_reply_follows_actual_allocation_and_preserves_each_serial() {
        let (emacs, render) = ThreadComms::new().split();
        // Identical rejected allocations, distinct requests, then a duplicate
        // completion. Neither actual pixels nor equality can identify intent.
        for serial in [41, 42, 42] {
            let expected_id = GuiResizeRequestId::new(serial).unwrap();
            publish_native_resize(&render, 1920, 1080, 2.0, 99, Some(expected_id));
            assert!(matches!(
                emacs.input_rx.try_recv().unwrap(),
                InputEvent::WindowResize {
                    width: 1920,
                    height: 1080,
                    scale_factor,
                    emacs_frame_id: 99,
                } if scale_factor == 2.0
            ));
            match emacs.input_rx.try_recv().unwrap() {
                InputEvent::WindowResizeRequestCompleted {
                    request_id,
                    emacs_frame_id,
                } => {
                    assert_eq!(request_id, expected_id);
                    assert_eq!(emacs_frame_id, 99);
                }
                other => panic!("expected terminal resize reply, got {other:?}"),
            }
            assert!(emacs.input_rx.try_recv().is_err());
        }
    }

    #[test]
    fn unsolicited_native_resize_publishes_no_terminal_request_reply() {
        let (emacs, render) = ThreadComms::new().split();
        publish_native_resize(&render, 942, 780, 2.0, 99, None);
        assert!(matches!(
            emacs.input_rx.try_recv().unwrap(),
            InputEvent::WindowResize {
                width: 942,
                height: 780,
                emacs_frame_id: 99,
                ..
            }
        ));
        assert!(emacs.input_rx.try_recv().is_err());
    }

    #[test]
    fn unchanged_resize_completion_publishes_only_tagged_request_completion() {
        let (emacs, render) = ThreadComms::new().split();
        let expected_id = GuiResizeRequestId::new(7).unwrap();
        publish_resize_request_completion(&render, 99, Some(expected_id));
        match emacs.input_rx.try_recv().unwrap() {
            InputEvent::WindowResizeRequestCompleted {
                request_id,
                emacs_frame_id,
            } => {
                assert_eq!(request_id, expected_id);
                assert_eq!(emacs_frame_id, 99);
            }
            other => panic!("expected serial-only resize completion, got {other:?}"),
        }
        assert!(
            emacs.input_rx.try_recv().is_err(),
            "unchanged resize must not emit a spurious untagged WindowResize"
        );

        publish_resize_request_completion(&render, 99, None);
        assert!(emacs.input_rx.try_recv().is_err());
    }

    #[test]
    fn published_surface_unchanged_requires_matching_published_allocation_and_no_pending_scale() {
        use super::super::frame_windows::surface_size_matches_published;

        let size = PhysicalSize::new(656, 459);
        let published = Some((656, 459, 1.0_f64.to_bits()));

        assert!(surface_size_matches_published(
            size,
            size,
            size,
            size,
            false,
            false,
            (656, 459),
            1.0,
            1.0,
            published,
        ));
        assert!(
            !surface_size_matches_published(
                size,
                size,
                size,
                size,
                false,
                false,
                (656, 459),
                1.0,
                1.0,
                None,
            ),
            "never-published surface must still emit initial WindowResize"
        );
        assert!(
            !surface_size_matches_published(
                size,
                size,
                size,
                size,
                true,
                false,
                (656, 459),
                1.0,
                1.0,
                published,
            ),
            "pending scale factor must run full resize"
        );
        assert!(
            !surface_size_matches_published(
                size,
                size,
                size,
                size,
                false,
                true,
                (656, 459),
                1.0,
                1.0,
                published,
            ),
            "in-flight configure request must not short-circuit as unchanged"
        );
        assert!(
            !surface_size_matches_published(
                size,
                PhysicalSize::new(0, 0),
                size,
                size,
                false,
                false,
                (656, 459),
                1.0,
                1.0,
                published,
            ),
            "suspended cached surface size must not short-circuit as unchanged"
        );
        assert!(
            !surface_size_matches_published(
                size,
                size,
                size,
                size,
                false,
                false,
                (656, 459),
                1.0,
                2.0,
                published,
            ),
            "live scale factor mismatch must not short-circuit as unchanged"
        );
        assert!(
            !surface_size_matches_published(
                PhysicalSize::new(496, 391),
                size,
                size,
                size,
                false,
                false,
                (656, 459),
                1.0,
                1.0,
                published,
            ),
            "changed native surface size must run full resize"
        );
        assert!(
            !surface_size_matches_published(
                size,
                size,
                size,
                PhysicalSize::new(496, 391),
                false,
                false,
                (656, 459),
                1.0,
                1.0,
                published,
            ),
            "unconfigured swapchain size must run full resize"
        );
        assert!(
            !surface_size_matches_published(
                size,
                size,
                size,
                size,
                false,
                false,
                (656, 459),
                2.0,
                2.0,
                published,
            ),
            "changed scale factor must run full resize"
        );
    }

    #[test]
    fn adopted_window_same_size_resize_publishes_only_tagged_completion() {
        use super::super::frame_windows::{NativeResizeDecision, NativeResizeTracker};
        use neomacs_display_protocol::ContentInsets;

        let (emacs, render) = ThreadComms::new().split();
        let initial = PhysicalSize::new(656, 459);
        let mut tracker = NativeResizeTracker::default();
        tracker.seed_at_adoption(0x1000, initial, initial, ContentInsets::default(), 1.0);

        let id1 = GuiResizeRequestId::new(1).unwrap();
        let decision = tracker.request_inner_size(
            (656, 459),
            Some(id1),
            initial,
            initial,
            initial,
            ContentInsets::default(),
            1.0,
            1.0,
            false,
            |_| panic!("same-size adopted request must not invoke platform request_surface_size"),
        );
        assert_eq!(
            decision,
            NativeResizeDecision::Unchanged {
                resize_request_id: Some(id1),
            }
        );
        if let NativeResizeDecision::Unchanged { resize_request_id } = decision {
            publish_resize_request_completion(&render, 0x1000, resize_request_id);
        }

        match emacs.input_rx.try_recv().unwrap() {
            InputEvent::WindowResizeRequestCompleted {
                request_id,
                emacs_frame_id,
            } => {
                assert_eq!(request_id, id1);
                assert_eq!(emacs_frame_id, 0x1000);
            }
            other => panic!("expected serial-only completion after adoption, got {other:?}"),
        }
        assert!(
            emacs.input_rx.try_recv().is_err(),
            "first same-size ResizeWindow after adoption must emit zero WindowResize events"
        );
    }

    #[test]
    fn async_configure_retires_only_matching_serial_and_blocks_noop_shortcut_while_in_flight() {
        use super::super::frame_windows::{NativeResizeDecision, NativeResizeTracker};
        use neomacs_display_protocol::ContentInsets;

        let initial = PhysicalSize::new(656, 459);
        let target_a = PhysicalSize::new(496, 391);
        let mut tracker = NativeResizeTracker::default();
        tracker.seed_at_adoption(0x1000, initial, initial, ContentInsets::default(), 1.0);

        let id1 = GuiResizeRequestId::new(1).unwrap();
        let mut platform_calls = 0usize;
        let decision_1 = tracker.request_inner_size(
            (496, 391),
            Some(id1),
            initial,
            initial,
            initial,
            ContentInsets::default(),
            1.0,
            1.0,
            false,
            |_| {
                platform_calls += 1;
                None
            },
        );
        assert_eq!(decision_1, NativeResizeDecision::AwaitingConfigure);
        assert_eq!(platform_calls, 1);

        // Request N+1 asks back for the old size (656x459) while N (496x391) is
        // still awaiting X11 ConfigureNotify. Must NOT short-circuit as Unchanged:
        // must send a new platform resize request so the window does not end at N.
        let id2 = GuiResizeRequestId::new(2).unwrap();
        let decision_2 = tracker.request_inner_size(
            (656, 459),
            Some(id2),
            initial,
            initial,
            initial,
            ContentInsets::default(),
            1.0,
            1.0,
            false,
            |_| {
                platform_calls += 1;
                None
            },
        );
        assert_eq!(decision_2, NativeResizeDecision::AwaitingConfigure);
        assert_eq!(platform_calls, 2);

        // Late SurfaceResized from N (496x391) must NOT consume N+1's serial.
        assert_eq!(
            tracker.take_matching_pending_configure_request(target_a),
            None
        );

        // SurfaceResized for N+1 (656x459) retires N+1.
        assert_eq!(
            tracker.take_matching_pending_configure_request(initial),
            Some(id2)
        );
        assert_eq!(
            tracker.take_matching_pending_configure_request(initial),
            None
        );
    }

    #[test]
    fn suspended_or_pending_scale_window_never_short_circuits_as_unchanged() {
        use super::super::frame_windows::{NativeResizeDecision, NativeResizeTracker};
        use neomacs_display_protocol::ContentInsets;

        let initial = PhysicalSize::new(656, 459);
        let mut tracker = NativeResizeTracker::default();
        tracker.seed_at_adoption(0x1000, initial, initial, ContentInsets::default(), 1.0);

        let id1 = GuiResizeRequestId::new(1).unwrap();
        // Suspended cached size (0x0) while platform restored current size to 656x459
        // before SurfaceResized ran.
        let suspended_decision = tracker.request_inner_size(
            (656, 459),
            Some(id1),
            PhysicalSize::new(0, 0),
            initial,
            initial,
            ContentInsets::default(),
            1.0,
            1.0,
            false,
            |_| unreachable!(),
        );
        assert_eq!(
            suspended_decision,
            NativeResizeDecision::Applied {
                size: initial,
                resize_request_id: Some(id1),
            }
        );

        // Pending scale change must also force Applied.
        let id2 = GuiResizeRequestId::new(2).unwrap();
        let scale_decision = tracker.request_inner_size(
            (656, 459),
            Some(id2),
            initial,
            initial,
            initial,
            ContentInsets::default(),
            1.0,
            1.0,
            true,
            |_| unreachable!(),
        );
        assert_eq!(
            scale_decision,
            NativeResizeDecision::Applied {
                size: initial,
                resize_request_id: Some(id2),
            }
        );
    }

    #[test]
    fn reconcile_observed_scale_detects_rdp_to_local_drift_and_rejects_invalid_inputs() {
        assert_eq!(
            reconcile_observed_scale(2.0, 1.0),
            ScaleReconciliation::ApplyScale {
                previous_effective: 2.0,
                raw_scale: 1.0,
                effective_scale: 1.0,
            }
        );
        assert_eq!(
            reconcile_observed_scale(1.5, 1.0),
            ScaleReconciliation::ApplyScale {
                previous_effective: 1.5,
                raw_scale: 1.0,
                effective_scale: 1.0,
            }
        );
        assert_eq!(
            reconcile_observed_scale(1.0, 1.0 + 1e-9),
            ScaleReconciliation::Unchanged
        );
        assert_eq!(
            reconcile_observed_scale(2.0, 0.0),
            ScaleReconciliation::Unchanged
        );
        assert_eq!(
            reconcile_observed_scale(2.0, -1.0),
            ScaleReconciliation::Unchanged
        );
        assert_eq!(
            reconcile_observed_scale(2.0, f64::NAN),
            ScaleReconciliation::Unchanged
        );
        assert_eq!(
            reconcile_observed_scale(2.0, f64::INFINITY),
            ScaleReconciliation::Unchanged
        );
    }

    #[test]
    fn select_windows_observed_scale_prefers_live_monitor_dpi_over_stale_window_dpi() {
        // RDP -> local console transition: monitor is now 96 DPI (1.0x), while
        // GetDpiForWindow and winit's cached scale remain stuck at 192 DPI (2.0x).
        assert_eq!(
            select_windows_observed_scale(Some(96), Some(192), Some(2.0), 2.0),
            ObservedWindowScale {
                raw_scale: 1.0,
                window_dpi_lags_monitor: true,
            }
        );

        // Steady state: monitor DPI and window DPI agree; no non-client refresh needed.
        assert_eq!(
            select_windows_observed_scale(Some(144), Some(144), Some(1.5), 1.5),
            ObservedWindowScale {
                raw_scale: 1.5,
                window_dpi_lags_monitor: false,
            }
        );

        // Fallback order when monitor DPI is unavailable or zero:
        // GetDpiForWindow -> winit current_monitor -> winit window.scale_factor.
        assert_eq!(
            select_windows_observed_scale(Some(0), Some(120), Some(2.0), 2.0),
            ObservedWindowScale {
                raw_scale: 1.25,
                window_dpi_lags_monitor: false,
            }
        );
        assert_eq!(
            select_windows_observed_scale(None, Some(0), Some(1.25), 2.0),
            ObservedWindowScale {
                raw_scale: 1.25,
                window_dpi_lags_monitor: false,
            }
        );
        assert_eq!(
            select_windows_observed_scale(None, None, Some(f64::NAN), 1.5),
            ObservedWindowScale {
                raw_scale: 1.5,
                window_dpi_lags_monitor: false,
            }
        );
    }
}
