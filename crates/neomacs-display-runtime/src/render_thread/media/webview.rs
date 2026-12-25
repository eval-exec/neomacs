//! WebView event servicing and frame upload for [`RenderApp`] (`feature = "webview"`).

use super::super::RenderApp;
use crate::thread_comm::InputEvent;

impl RenderApp {
    pub(in super::super) fn pump_glib(&mut self) {
        let Some(system) = self.webview_system.as_mut() else {
            return;
        };
        system.service();
        for event in system.drain_events() {
            if matches!(event, neomacs_webview::WebViewEvent::Ready { .. }) {
                // On Linux the WPE reactor starts lazily on first view creation
                // so GUI startup never dlopens WPE or spawns helper processes
                // until a webview is actually opened. Re-claim SIGCHLD once a
                // view becomes ready (GNU src/xwidget.c:382, :4281).
                neovm_core::emacs_core::reclaim_child_signal();
            }
            self.comms.send_input(InputEvent::WebView(event));
        }
    }

    /// Check if any WebKit view needs redraw.
    pub(in super::super) fn has_webkit_needing_redraw(&self) -> bool {
        self.webview_system
            .as_ref()
            .is_some_and(neomacs_webview::WebViewSystem::has_pending_frame)
    }

    /// Process WebKit frames and import them into wgpu textures.
    pub(in super::super) fn process_webkit_frames(&mut self) {
        std::cfg_select! {
            target_os = "linux" => {
                self.process_linux_webkit_frames();
            }
            _ => {}
        }
    }
}

#[cfg(target_os = "linux")]
impl RenderApp {
    fn process_linux_webkit_frames(&mut self) {
        use neomacs_renderer_wgpu::{DmaBufBuffer, WgpuRenderer};
        use std::os::fd::OwnedFd;

        let (Some(renderer), Some(system)) = (self.renderer.as_mut(), self.webview_system.as_mut())
        else {
            return;
        };
        let view_ids = system.view_ids();

        let try_upload_dmabuf = |renderer: &mut WgpuRenderer,
                                 view_id: neomacs_webview::WebViewId,
                                 dmabuf: neomacs_webview::DmaBufFrame|
         -> bool {
            // Never turn producer synchronization into a render-thread stall.
            // A future Vulkan semaphore-import path can consume the fence on
            // the GPU; until then an unready experimental DMA-BUF frame is
            // skipped and WPE remains free to produce its replacement.
            match dmabuf.wait_until_ready(std::time::Duration::ZERO) {
                Ok(neomacs_webview::DmaBufReadiness::Ready) => {}
                Ok(neomacs_webview::DmaBufReadiness::TimedOut) => {
                    tracing::warn!(
                        "WPE rendering fence is not ready for webview {}; skipping frame",
                        view_id.get()
                    );
                    return false;
                }
                Err(error) => {
                    tracing::warn!(
                        "WPE rendering fence failed for webview {}: {}; skipping frame",
                        view_id.get(),
                        error
                    );
                    return false;
                }
            }
            let width = dmabuf.width();
            let height = dmabuf.height();
            let fourcc = dmabuf.fourcc();
            let modifier = dmabuf.modifier();
            let planes = dmabuf.planes();
            let num_planes = planes.len().min(4) as u32;
            let mut fds: [Option<OwnedFd>; 4] = [None, None, None, None];
            let mut strides = [0u32; 4];
            let mut offsets = [0u32; 4];

            for (index, plane) in planes.iter().take(4).enumerate() {
                strides[index] = plane.stride();
                offsets[index] = plane.offset();
                let Ok(file) = plane.file().try_clone() else {
                    tracing::warn!(
                        "failed to duplicate DMA-BUF plane for webview {}; skipping frame",
                        view_id.get()
                    );
                    return false;
                };
                fds[index] = Some(file.into());
            }

            // SAFETY: `fds`, `strides`, `offsets`, dimensions, `fourcc`, and
            // `modifier` come directly from the ready WPE `DmaBufFrame`, whose
            // rendering fence already signalled above and whose native lease
            // stays alive until the cache retires the imported texture.
            let buffer = unsafe {
                DmaBufBuffer::new(
                    fds, strides, offsets, num_planes, width, height, fourcc, modifier,
                )
            };

            // Ownership of the complete frame crosses into the renderer. Its
            // opaque WPE lease stays with the imported texture and cannot be
            // released until the cache entry is replaced or removed and the
            // retirement submission proves the GPU stopped sampling it.
            match renderer.update_webview_dmabuf(view_id, buffer, dmabuf) {
                Ok(()) => true,
                Err(frame) => {
                    // Return the still-owned native frame, not a future repaint
                    // request: static pages must recover even if WPE is idle.
                    frame.request_pixel_fallback();
                    false
                }
            }
        };

        for view_id in view_ids {
            let Some(frame) = system.take_frame(view_id) else {
                continue;
            };
            match frame {
                neomacs_webview::WebViewFrame::DmaBuf(frame) => {
                    if try_upload_dmabuf(renderer, view_id, frame) {
                        tracing::debug!("imported DMA-BUF for webview {}", view_id.get());
                    }
                }
                neomacs_webview::WebViewFrame::Pixels(frame) => {
                    if renderer.update_webview_pixels(
                        view_id,
                        frame.width(),
                        frame.height(),
                        frame.pixels(),
                    ) {
                        tracing::debug!("uploaded pixels for webview {}", view_id.get());
                    }
                }
            }
        }
    }
}
