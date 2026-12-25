//! Native video frame pacing and servicing for [`RenderApp`] (`feature = "video"`).

use super::super::RenderApp;
use super::super::frame_sched::{NativeWindowId, PacingAction};

pub(super) fn video_service_request(
    now: std::time::Instant,
    presentations: impl IntoIterator<
        Item = (
            neomacs_display_protocol::types::VideoId,
            std::time::Duration,
        ),
    >,
) -> neomacs_video::VideoServiceRequest {
    let mut request = neomacs_video::VideoServiceRequest::new(now);
    for (id, lead) in presentations {
        request.set_presentation_target(id, now.checked_add(lead).unwrap_or(now));
    }
    request
}

impl RenderApp {
    /// Service native decoder events once. A due frame is mapped through the
    /// presentation-owned video index to exactly the native windows whose
    /// accepted root/child snapshots reference it. The scheduler consumes
    /// those one-shot targets; the decoder's next PTS becomes a coordinator-
    /// owned service wake rather than parallel lifecycle state.
    pub(in super::super) fn process_video_frames(
        &mut self,
        now: neomacs_display_protocol::frame_time::EventTime,
    ) {
        tracing::trace!("process_video_frames called");
        let presentations = self
            .frame_windows
            .windows
            .iter()
            .filter_map(|(key, window)| {
                let native_id = match key {
                    super::super::frame_windows::FrameKey::Pending => 0,
                    super::super::frame_windows::FrameKey::Adopted(id) => *id,
                };
                self.frame_coordinator
                    .is_eligible(NativeWindowId(native_id))
                    .then(|| {
                        let interval = std::time::Duration::from_secs_f64(
                            1.0 / f64::from(Self::window_max_rate(window).get()),
                        );
                        (window, interval)
                    })
            })
            .flat_map(|(window, interval)| {
                window
                    .render
                    .presented_video_ids()
                    .map(move |id| (id, interval))
            });
        // `neomacs-video` keeps its own `Instant` clock domain; bridge explicitly
        // rather than leaking EventTime into that crate's API.
        let request = video_service_request(now.into_instant(), presentations);
        let Some(renderer) = self.renderer.as_mut() else {
            self.frame_coordinator
                .reconcile_video_service_deadline(None);
            return;
        };
        let service = renderer.process_pending_videos(request).clone();
        self.flush_video_failures();
        self.frame_coordinator.reconcile_video_service_deadline(
            service
                .next_deadline
                .map(neomacs_display_protocol::frame_time::EventTime::from_observed_instant),
        );
        for ready in service.ready_frames {
            for (key, window_state) in &self.frame_windows.windows {
                let native_id = match key {
                    super::super::frame_windows::FrameKey::Pending => 0,
                    super::super::frame_windows::FrameKey::Adopted(id) => *id,
                };
                let native_window = NativeWindowId(native_id);
                if !self.frame_coordinator.is_eligible(native_window) {
                    continue;
                }
                if window_state.render.presents_video(ready.id) {
                    let action = self
                        .frame_coordinator
                        .submit_ready_video_frame(native_window, now);
                    if action == PacingAction::RequestRedraw {
                        window_state.request_redraw();
                    }
                }
            }
        }
    }

    /// Forward newly entered terminal video-session failures to the evaluator
    /// once per failure transition so errors reach Lisp instead of staying in
    /// render-thread logs.
    pub(in super::super) fn flush_video_failures(&mut self) {
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        for failure in renderer.drain_video_failures() {
            self.comms
                .send_input(crate::thread_comm::InputEvent::VideoFailed {
                    id: failure.id,
                    error: failure.error.to_string(),
                });
        }
    }
}
