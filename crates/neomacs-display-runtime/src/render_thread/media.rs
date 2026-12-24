//! Media orchestration for [`RenderApp`]: portable image residency & shader
//! surface servicing, plus feature-boundary modules (`video`, `webview`,
//! `neo-term`) selected via [`std::cfg_select!`].

use super::RenderApp;

std::cfg_select! {
    feature = "video" => {
        #[path = "media/video.rs"]
        mod video;
        #[cfg(test)]
        use video::video_service_request;
    }
    _ => {
        impl RenderApp {
            pub(super) fn process_video_frames(
                &mut self,
                _now: neomacs_display_protocol::frame_time::EventTime,
            ) {
            }
        }
    }
}

std::cfg_select! {
    feature = "webview" => {
        #[path = "media/webview.rs"]
        mod webview;
    }
    _ => {
        impl RenderApp {
            pub(super) fn pump_glib(&mut self) {}
            pub(super) fn process_webkit_frames(&mut self) {}
            pub(super) fn has_webkit_needing_redraw(&self) -> bool {
                false
            }
        }
    }
}

std::cfg_select! {
    feature = "neo-term" => {
        #[path = "media/neo_term.rs"]
        mod neo_term;
    }
    _ => {
        impl RenderApp {
            pub(super) fn has_terminal_activity(&self) -> bool {
                false
            }
        }
    }
}

/// Publish one renderer image event, and say whether the evaluator needs to
/// hear about it.
///
/// A band is published to the shared state and goes no further: nothing the
/// evaluator holds — layout, readiness, cache size — changed when a decode
/// advanced, so waking it per band would buy a redisplay per band and nothing
/// else. The terminal events are the ones it reconciles against. What a band
/// does owe the screen is a *repaint* — the rows it carried are in the texture
/// now, and the frame already on screen was drawn without them — which is the
/// render thread's own business and does not go through the evaluator either.
fn publish_image_cache_event(
    shared: &super::SharedImageRenderState,
    event: neomacs_renderer_wgpu::ImageCacheEvent,
) -> Option<crate::thread_comm::ImageStateEvent> {
    let (event, terminal) = match event {
        neomacs_renderer_wgpu::ImageCacheEvent::Band { load, rows } => {
            shared.publish_band(load, rows);
            return None;
        }
        neomacs_renderer_wgpu::ImageCacheEvent::Ready { load, metadata } => {
            let metadata = neovm_core::emacs_core::image_catalog::ResolvedImageMetadata {
                layout: metadata.layout,
                background: metadata.background,
                background_transparent: metadata.background_transparent,
                mask: metadata.mask,
                embedded: metadata.embedded,
            };
            (
                crate::thread_comm::ImageStateEvent::DecodeCompleted(load),
                Some(super::ImageDecodeTerminal::Ready(metadata)),
            )
        }
        neomacs_renderer_wgpu::ImageCacheEvent::Failed { load, failure } => (
            crate::thread_comm::ImageStateEvent::DecodeCompleted(load),
            Some(super::ImageDecodeTerminal::Failed(failure)),
        ),
        neomacs_renderer_wgpu::ImageCacheEvent::Evicted { image } => {
            (crate::thread_comm::ImageStateEvent::Evicted(image), None)
        }
    };

    if let Some(terminal) = terminal {
        let crate::thread_comm::ImageStateEvent::DecodeCompleted(load) = event else {
            unreachable!("only decode completion publishes terminal metadata")
        };
        shared.publish_terminal(load, terminal);
    } else {
        shared.clear_image_terminals(event.image());
    }
    Some(event)
}

impl RenderApp {
    pub(super) fn publish_image_cache_usage(&mut self) {
        if let Some(renderer) = self.renderer.as_mut() {
            let (usage, reconciliation) = renderer.take_emacs_image_cache_usage_update();
            self.image_metadata
                .publish_cache_usage_reconciled(usage, &reconciliation);
        } else {
            self.image_metadata.clear_renderer_cache_usage();
        }
    }

    /// Render pending shader-surface passes (call each frame before the main
    /// pass samples the surface textures).
    pub(super) fn process_shader_surfaces(&mut self) {
        if let Some(ref mut renderer) = self.renderer {
            renderer.process_shader_surfaces();
        }
    }

    /// Check if any animated shader surface was composited recently (needs
    /// continuous rendering while visible).
    pub(super) fn has_active_shader_surfaces(&self) -> bool {
        self.renderer
            .as_ref()
            .is_some_and(|r| r.has_active_shader_surfaces())
    }

    /// The cadence the shader-surface demand should run at (max of active
    /// `:fps` caps, else the display rate); see
    /// `WgpuRenderer::shader_surface_demand_rate`.
    pub(super) fn shader_surface_demand_rate(&self, display_rate: u32) -> u32 {
        self.renderer
            .as_ref()
            .map_or(display_rate, |r| r.shader_surface_demand_rate(display_rate))
    }

    /// Process pending image uploads (decode → GPU texture).
    pub(super) fn process_pending_images(&mut self) {
        let events = self
            .renderer
            .as_mut()
            .map(neomacs_renderer_wgpu::WgpuRenderer::process_pending_images)
            .unwrap_or_default();
        // Publish residency before wakeups: an evaluator reacting to the
        // completion event must already observe the corresponding exact cache
        // size, never the previous presentation's snapshot.
        self.publish_image_cache_usage();
        for event in events {
            self.handle_image_event(event);
        }
    }

    pub(super) fn handle_image_event(&mut self, event: neomacs_renderer_wgpu::ImageCacheEvent) {
        if matches!(event, neomacs_renderer_wgpu::ImageCacheEvent::Band { .. }) {
            // The band's rows are in the image's texture now and nothing else
            // about the frame moved: step 1 already placed the glyph and the
            // quad, so what the screen is owed is a repaint of the frame it is
            // showing, not a redisplay. Marking the content dirty asks for
            // exactly that, and `handle_about_to_wait` drains these events
            // before it reconciles frame demands, so the repaint is requested in
            // the same pass the band is drained in. Without it a band is a
            // texture write nobody draws: the loop idles between decodes, and
            // the pixels would wait for the next unrelated frame.
            self.frame_windows.mark_top_level_dirty();
        }
        let Some(event) = publish_image_cache_event(&self.image_metadata, event) else {
            return;
        };
        if self
            .toolbar
            .textures()
            .values()
            .any(|image| *image == event.image())
        {
            self.frame_windows.mark_top_level_dirty();
        }
        self.comms
            .send_input(crate::thread_comm::InputEvent::ImageStateChanged { event });
    }

    /// Publish the complete set of image identities which can still be drawn.
    /// Accepted presentations, deferred child presentations, and renderer-owned
    /// toolbar chrome all participate in the same lifetime fence.
    pub(super) fn synchronize_image_residency(&mut self) {
        let mut retained = self.frame_windows.retained_images();
        for pending in self.pending_child_frames.values() {
            retained.extend(pending.media.images().iter());
        }
        retained.extend(self.toolbar.textures().values().copied());
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.synchronize_retained_images(retained);
        }
        self.publish_image_cache_usage();
    }

    pub(super) fn has_pending_images(&self) -> bool {
        self.renderer
            .as_ref()
            .is_some_and(|renderer| renderer.has_pending_images())
    }
}

#[cfg(test)]
#[path = "media/tests/image_cache_event_test.rs"]
mod image_cache_event_tests;

#[cfg(all(test, feature = "neo-term"))]
#[path = "media/tests/media_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/media_test.rs"]
mod followup_tests;
