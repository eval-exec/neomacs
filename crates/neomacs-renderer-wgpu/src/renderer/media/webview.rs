//! WebView compositing methods for [`WgpuRenderer`] (`feature = "webview"`).

use super::super::WgpuRenderer;

std::cfg_select! {
    target_os = "linux" => {
        impl WgpuRenderer {
            /// Update a WebView in the cache from a DMA-BUF buffer.
            /// Returns the native frame on failure so its owner can capture pixels.
            pub fn update_webview_dmabuf<R: Send + 'static>(
                &mut self,
                view_id: neomacs_display_protocol::WebViewId,
                buffer: crate::external_buffer::DmaBufBuffer,
                retained_frame: R,
            ) -> Result<(), R> {
                self.caches
                    .webview
                    .update_view(view_id, buffer, retained_frame, &self.device, &self.queue)
            }

            pub fn webview_import_formats(
                &self,
            ) -> neomacs_display_protocol::DmaBufImportFormats {
                self.caches.webview.import_formats()
            }

            /// Update a WebView in the cache from pixel data.
            /// Returns true if successful.
            pub fn update_webview_pixels(
                &mut self,
                view_id: neomacs_display_protocol::WebViewId,
                width: u32,
                height: u32,
                pixels: &[u8],
            ) -> bool {
                self.caches.webview.update_view_from_pixels(
                    view_id,
                    width,
                    height,
                    pixels,
                    &self.device,
                    &self.queue,
                )
            }

            /// Release whatever the renderer holds for a closed WebView.
            pub fn remove_webview(&mut self, view_id: neomacs_display_protocol::WebViewId) {
                self.caches.webview.remove(view_id);
            }
        }
    }
    _ => {
        impl WgpuRenderer {
            /// Release whatever the renderer holds for a closed WebView.
            ///
            /// Native-overlay backends on macOS and Windows own their views
            /// outside the renderer, so there is nothing to release here.
            pub fn remove_webview(&mut self, _view_id: neomacs_display_protocol::WebViewId) {}
        }
    }
}
