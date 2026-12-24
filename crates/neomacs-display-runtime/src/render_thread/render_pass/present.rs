//! Handing one drawn frame to the platform, and publishing what it says about
//! the screen.
//!
//! Owns: the entry point the frame coordinator calls, the pre-present pacing
//! notification, the `queue().present` itself, the debug surface readbacks,
//! the child-frame lifecycle tracing around the present, and the one place the
//! interaction projection becomes visible.
//!
//! Must not: draw. Everything here runs after the draw order has either
//! produced a [`RenderedFrameSurface`] or given up with a typed failure, and
//! the split is load-bearing: the projection is published *after submission*,
//! never for a render attempt abandoned by an early return. Queue submission
//! is not proof of display. Input deliberately uses the latest submitted
//! projection without waiting for optional compositor confirmation.

use super::surface::FrameRenderFailure;
use super::{RenderApp, RenderedFrameSurface};
use crate::render_thread::frame_sched::SubmissionResult;
use crate::render_thread::{frame_stats, surface_readback};

/// A hidden X11 window's swapchain can report `Outdated` after a configure:
/// the window manager has sized it but not mapped it yet. Treat that like
/// occlusion so exposure, not a tight redraw loop, drives the recovery.
#[cfg(target_os = "linux")]
fn surface_lost_while_hidden(failure: &FrameRenderFailure, window_visible: Option<bool>) -> bool {
    matches!(failure, FrameRenderFailure::SurfaceLost) && window_visible == Some(false)
}

impl RenderApp {
    /// Render and present one top-level frame window, preserving the precise
    /// outcome for the frame coordinator.
    ///
    /// `compositor_only_hint` is set when the frame coordinator's plan is
    /// compositor-only; it enables the retained-static fast path (blit the
    /// retained scene, sample dynamic cursor/post state) when the scene is
    /// eligible, skipping the glyph pipeline.
    pub(in crate::render_thread) fn render_frame_window_hinted(
        &mut self,
        emacs_frame_id: u64,
        compositor_only_hint: bool,
    ) -> SubmissionResult {
        self.render_frame_window_impl(emacs_frame_id, compositor_only_hint)
    }

    fn render_frame_window_impl(
        &mut self,
        emacs_frame_id: u64,
        compositor_only_hint: bool,
    ) -> SubmissionResult {
        if self.lifecycle_flags.is_shutting_down() {
            return SubmissionResult::Skipped;
        }
        self.prepare_frame_state_for_render();
        self.refresh_frame_opacity();

        let bg_gradient = if self.effects.bg_gradient.enabled {
            Some((
                self.effects.bg_gradient.top,
                self.effects.bg_gradient.bottom,
            ))
        } else {
            None
        };

        let is_primary_frame = self.frame_windows.is_primary_frame_id(emacs_frame_id);
        let Some(gpu) = self.gpu.as_ref() else {
            return SubmissionResult::Timeout;
        };
        let Some(renderer) = self.renderer.as_mut() else {
            return SubmissionResult::Timeout;
        };
        let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id) else {
            return SubmissionResult::Timeout;
        };
        if window_state.render.native_resize_withheld() {
            // The surface is already at the new size, but the retained scene
            // was laid out for a different extent. Nothing drawn from it can
            // be a correct presentation; the evaluator's relaid presentation
            // is the producer of the next presentable demand, so consume any
            // competing demand (effects, expose) without presenting.
            //
            // GNU queues the native size in the GTK ConfigureNotify handler
            // (gtkutil.c:1159, delay=true; SET_FRAME_GARBAGED follows) and
            // applies it at the next redisplay (dispnew.c:6694-6742), so it
            // never draws the old layout on the resized surface.
            return SubmissionResult::AwaitingContent;
        }
        if let crate::render_thread::frame_windows::FrameLifecycle::Active { native, .. } =
            &mut window_state.lifecycle
        {
            native.ensure_surface_configured(&gpu.device, &gpu.instance);
            if is_primary_frame {
                renderer.set_scale_factor(native.scale_factor as f32);
                renderer.resize(native.surface_config.width, native.surface_config.height);
            }
        }
        window_state.synchronize_window_chrome_and_publish(&self.comms, emacs_frame_id);
        #[cfg(feature = "video")]
        renderer.begin_video_surface_render();
        window_state
            .render
            .compositor
            .transitions
            .apply_policy(self.transition_policy);

        let rendered = super::render_frame_window_contents_to_surface(
            renderer,
            window_state,
            bg_gradient,
            &self.child_frame_style,
            self.scroll_indicators_enabled,
            &self.toolbar,
            self.extra_line_spacing,
            self.extra_letter_spacing,
            compositor_only_hint,
            &self.render_policy,
            &mut self.device_lost,
        );
        // A lost device abandons this frame. The same event-loop turn's
        // about_to_wait observes the latch and rebuilds the GPU stack.
        if renderer.take_frame_device_lost() {
            self.device_lost.mark_lost_now();
            #[cfg(feature = "video")]
            renderer.cancel_video_surface_render();
            return SubmissionResult::SurfaceLost;
        }
        let RenderedFrameSurface {
            output,
            frame,
            projection,
            last_presented_frame,
        } = match rendered {
            Ok(rendered) => rendered,
            Err(failure) => {
                #[cfg(feature = "video")]
                renderer.cancel_video_surface_render();
                if matches!(failure, FrameRenderFailure::SurfaceLost)
                    && let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id)
                    && let crate::render_thread::frame_windows::FrameLifecycle::Active {
                        native,
                        ..
                    } = &mut window_state.lifecycle
                {
                    native.mark_surface_needs_configure();
                }
                // X11 (and only X11 among the platforms whose `is_visible`
                // reports `Some`) can deliver a configure while a window
                // manager has not mapped the window yet: EXWM resizes a
                // managed client before MapWindow. Its Vulkan swapchain then
                // reports `Outdated` on every acquire until the window is
                // exposed again. Sleep as occluded so the exposure event can
                // reconfigure the surface instead of spinning on it.
                #[cfg(target_os = "linux")]
                {
                    let visible = self
                        .frame_windows
                        .get(emacs_frame_id)
                        .and_then(|ws| ws.window())
                        .and_then(|window| window.is_visible());
                    if surface_lost_while_hidden(&failure, visible) {
                        return SubmissionResult::Occluded;
                    }
                }
                return failure.submission_result();
            }
        };
        if is_primary_frame {
            let (w, h) = self
                .frame_windows
                .get(emacs_frame_id)
                .map(|ws| ws.native_size())
                .unwrap_or((0, 0));
            surface_readback::maybe_log_first_frame_surface_readback(
                &mut self.debug_first_frame_readback_pending,
                &output.texture,
                renderer,
                &frame,
                w,
                h,
            );
            surface_readback::maybe_log_debug_surface_readback(
                &mut self.debug_surface_readback_frames_remaining,
                &output.texture,
                renderer,
                &frame,
                w,
                h,
            );
        }
        let (child_frame_ids, removed_child_frame_ids) = self
            .frame_windows
            .get_mut(emacs_frame_id)
            .map(|window_state| {
                let child_frame_ids = window_state
                    .render
                    .compositor
                    .child_frames
                    .sorted_for_rendering()
                    .to_vec();
                let removed_child_frame_ids = std::mem::take(
                    &mut window_state
                        .render
                        .compositor
                        .pending_child_frame_removals_to_present,
                );
                (child_frame_ids, removed_child_frame_ids)
            })
            .unwrap_or_default();
        if !child_frame_ids.is_empty() || !removed_child_frame_ids.is_empty() {
            tracing::debug!(
                parent_frame_id = emacs_frame_id,
                child_frame_ids = ?child_frame_ids,
                removed_child_frame_ids = ?removed_child_frame_ids,
                "child_frame_lifecycle: present_begin"
            );
        }
        // Let winit arm platform pacing (the Wayland surface frame
        // callback) for the upcoming present; a no-op elsewhere.
        if let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id) {
            let (width, height) = window_state.content_size();
            let scale_factor = window_state.scale_factor();
            let logical_size = crate::render_thread::state::emacs_pixels_from_window_size(
                width,
                height,
                scale_factor,
            );
            let staged_tokens = window_state.render.compositor.input_scroll.staged_tokens();
            if let Some(native) = window_state.lifecycle.native_mut() {
                native.sync_swapchain_background(frame.background);
                self.presentation_observer.before_present(
                    native.window.as_ref(),
                    renderer.device(),
                    &native.surface,
                    native.surface_generation,
                    emacs_frame_id,
                    frame.presentation_id,
                    logical_size,
                    scale_factor,
                    staged_tokens,
                );
                native.window.pre_present_notify();
            }
        }
        renderer.queue().present(output);
        neomacs_display_protocol::startup_timeline::record(
            neomacs_display_protocol::startup_timeline::StartupMilestone::FirstFramePresented,
        );
        // Startup is over: the system classifies the process by its window.
        self.startup_execution_speed = None;
        // This projection describes the frame just handed to the compositor.
        // Keep input publication at submission; native confirmation is separate.
        if let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id) {
            window_state.render.presented_frame_seq = last_presented_frame.frame_seq;
            window_state.render.last_presented_frame = Some(last_presented_frame);
            window_state.render.publish_submitted_projection(projection);
        }
        #[cfg(feature = "video")]
        renderer.finish_submitted_video_surface();
        frame_stats::note_submission(neomacs_display_protocol::frame_time::observe_platform_now());

        if !child_frame_ids.is_empty() || !removed_child_frame_ids.is_empty() {
            tracing::debug!(
                parent_frame_id = emacs_frame_id,
                child_frame_ids = ?child_frame_ids,
                removed_child_frame_ids = ?removed_child_frame_ids,
                "child_frame_lifecycle: present_done"
            );
        }
        SubmissionResult::Submitted
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::render_thread::render_pass::surface::FrameRenderFailure;

    #[test]
    fn hidden_surface_lost_is_treated_as_occlusion_only_on_x11_hidden_windows() {
        assert!(surface_lost_while_hidden(
            &FrameRenderFailure::SurfaceLost,
            Some(false)
        ));
        assert!(!surface_lost_while_hidden(
            &FrameRenderFailure::SurfaceLost,
            Some(true)
        ));
        assert!(!surface_lost_while_hidden(
            &FrameRenderFailure::SurfaceLost,
            None
        ));
        assert!(!surface_lost_while_hidden(
            &FrameRenderFailure::SurfaceTimeout,
            Some(false)
        ));
        assert!(!surface_lost_while_hidden(
            &FrameRenderFailure::SurfaceOccluded,
            Some(false)
        ));
    }
}
