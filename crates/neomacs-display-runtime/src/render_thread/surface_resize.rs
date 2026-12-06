//! Native resize completion, whether returned synchronously or delivered later.

use super::RenderApp;
use super::state::emacs_pixels_from_window_size;
use crate::thread_comm::{InputEvent, RenderComms};
use neovm_core::window::GuiResizeRequestId;
use winit::{dpi::PhysicalSize, window::WindowId};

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
    AwaitingConfigure,
    PendingRealization,
}

impl RenderApp {
    /// Some backends deliver scale changes without a resize event. Once the
    /// callback has returned, sample the final native size before rendering or
    /// waiting. Never reinterpret our cached old size with the new scale.
    pub(super) fn complete_pending_scale_change(&mut self, window: WindowId) {
        let size = self.frame_windows.get_by_winit(window).and_then(|ws| {
            ws.pending_scale_factor?;
            ws.window().map(|window| window.surface_size())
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
        if let Some(gpu) = self.gpu.as_ref()
            && let Some(ws) = self.frame_windows.get_by_winit_mut(window)
        {
            ws.handle_resize(&gpu.device, &gpu.instance, size.width, size.height);
            if is_primary {
                if let Some(renderer) = &mut self.renderer {
                    renderer.set_scale_factor(ws.scale_factor() as f32);
                    renderer.resize(size.width, size.height);
                }
                if self.effects.resize_padding.enabled
                    && let Some(renderer) = self.renderer.as_ref()
                {
                    renderer.trigger_transient_resize_padding(
                        &mut ws.render.compositor.renderer_effects,
                        neomacs_display_protocol::frame_time::observe_platform_now().into_instant(),
                    );
                }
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
}
