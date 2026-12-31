//! Video playback and GPU timing methods for [`WgpuRenderer`] (`feature = "video"`).

use super::super::WgpuRenderer;
use neomacs_display_protocol::VideoId;
use neomacs_video::{PlaybackAction, VideoOpenRequest};

impl WgpuRenderer {
    /// Retire completed timestamp queries and reserve one bounded slot for a
    /// frame-content pass that can actually draw video.
    ///
    /// Root and child frames use different renderers, so this shared seam is
    /// the only place allowed to begin the opt-in GPU timing transaction.
    pub(in super::super) fn begin_video_frame_content_pass(
        &mut self,
        has_video_glyph: bool,
    ) -> Option<crate::gpu_frame_timing::PendingGpuFrameTiming> {
        for sample in self.gpu_frame_timer.drain() {
            self.caches
                .video
                .record_gpu_frame_time(sample.video_ids, sample.duration_us);
        }
        has_video_glyph
            .then(|| self.gpu_frame_timer.begin())
            .flatten()
    }

    /// Resolve and submit one timed video-bearing frame-content pass.
    ///
    /// Keeping queue submission and presentation accounting together prevents
    /// a render path from reporting submitted frames while silently omitting
    /// the timestamp query that describes the same GPU work.
    pub(in super::super) fn submit_video_frame_content_pass(
        &mut self,
        mut encoder: crate::video_cache::FrameCommandEncoder,
        timing: Option<crate::gpu_frame_timing::PendingGpuFrameTiming>,
        video_ids: Vec<VideoId>,
    ) {
        if let Some(timing) = &timing {
            timing.resolve_frame_encoder(&mut encoder);
        }
        self.queue_submits
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let submission = self
            .caches
            .video
            .submit_command_encoder(encoder, &self.queue);
        if let (Some(timing), Some(submission)) = (timing, submission) {
            self.gpu_frame_timer
                .submit(timing, submission, video_ids.clone());
        }
        self.caches.video.record_submitted_frames(video_ids);
    }

    /// Load video from file path (async - returns immediately).
    /// Returns video ID, frames decode in background.
    pub fn load_video_file(&mut self, path: &str) -> u32 {
        self.caches.video.load_file(path)
    }

    /// Load video from file path with a pre-allocated ID.
    pub fn load_video_file_with_id(
        &mut self,
        id: u32,
        path: &str,
        loop_count: i32,
        autoplay: bool,
    ) {
        self.caches
            .video
            .load_file_with_id(id, path, loop_count, autoplay);
    }

    /// Load video from URI with a pre-allocated ID.
    pub fn load_video_uri_with_id(&mut self, id: u32, uri: &str, loop_count: i32, autoplay: bool) {
        self.caches
            .video
            .load_uri_with_id(id, uri, loop_count, autoplay);
    }

    /// Open one stable editor video session from a fully typed request.
    pub fn open_video(&mut self, id: VideoId, request: VideoOpenRequest) {
        self.caches.video.open(id, request);
    }

    /// Apply one typed playback transition to an existing video session.
    pub fn control_video(&mut self, id: VideoId, action: PlaybackAction) {
        self.caches.video.control(id, action);
    }

    /// Close one stable editor video session.
    pub fn close_video(&mut self, id: VideoId) {
        self.caches.video.close(id);
    }

    /// Snapshot the native video pipeline without exposing renderer handles.
    pub fn video_diagnostics(&self) -> Result<neomacs_video::VideoDiagnostics, String> {
        self.caches.video.diagnostics()
    }

    /// Acknowledge a new native-video diagnostics measurement epoch.
    pub fn begin_video_measurement_epoch(&mut self) -> Result<(), String> {
        self.caches.video.begin_measurement_epoch()?;
        self.gpu_frame_timer.begin_measurement_epoch();
        Ok(())
    }

    /// Begin evidence collection for one swapchain-bound render transaction.
    pub fn begin_video_surface_render(&mut self) {
        self.caches.video.begin_surface_render();
    }

    /// Discard pending submission evidence when the swapchain render did not finish.
    pub fn cancel_video_surface_render(&mut self) {
        self.caches.video.cancel_surface_render();
    }

    /// Record surface handoff after queue.present returns for these video draws.
    pub fn finish_submitted_video_surface(&mut self) {
        self.caches.video.finish_submitted_surface();
    }

    /// Get video dimensions.
    pub fn get_video_size(&self, id: u32) -> Option<(u32, u32)> {
        self.caches.video.get_dimensions(id)
    }

    /// Get video state.
    pub fn get_video_state(&self, id: u32) -> Option<crate::video_cache::VideoState> {
        self.caches.video.get_state(id)
    }

    /// Play video.
    pub fn video_play(&mut self, id: u32) {
        self.caches.video.play(id)
    }

    /// Pause video.
    pub fn video_pause(&mut self, id: u32) {
        self.caches.video.pause(id)
    }

    /// Stop video.
    pub fn video_stop(&mut self, id: u32) {
        self.caches.video.stop(id)
    }

    /// Set video loop count (-1 for infinite).
    pub fn video_set_loop(&mut self, id: u32, count: i32) {
        self.caches.video.set_loop(id, count)
    }

    /// Free a video from cache.
    pub fn free_video(&mut self, id: u32) {
        self.caches.video.remove(id)
    }

    pub fn process_pending_videos(
        &mut self,
        request: neomacs_video::VideoServiceRequest,
    ) -> &neomacs_video::VideoServiceResult {
        self.caches.video.process_pending(request)
    }

    /// Drain newly entered terminal video failures so the render thread can
    /// report them to the evaluator once per failure transition.
    pub fn drain_video_failures(&mut self) -> Vec<crate::video_cache::VideoFailureNotification> {
        self.caches.video.drain_failure_notifications()
    }

    pub fn video_recovery_manifests(&self) -> Vec<crate::video_cache::VideoRecoveryManifest> {
        self.caches.video.recovery_manifests()
    }

    pub fn restore_videos_after_device_loss(
        &mut self,
        manifests: Vec<crate::video_cache::VideoRecoveryManifest>,
    ) {
        self.caches.video.restore_after_device_loss(manifests);
    }

    /// Get cached video for rendering.
    pub fn get_video(&self, id: u32) -> Option<&crate::video_cache::CachedVideo> {
        self.caches.video.get(id)
    }
}
