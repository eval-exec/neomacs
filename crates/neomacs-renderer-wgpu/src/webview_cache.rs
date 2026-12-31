//! WebView texture cache for wgpu rendering.
//!
//! A DMA-BUF frame is imported as a wgpu texture that aliases the browser's
//! buffer; the cache holds the buffer and its native lease with the texture,
//! so WPE cannot recycle memory the GPU may still read. Replacing or removing
//! an entry enqueues one empty submission and releases the old entry only
//! after that submission retires: an empty submission is ordered after every
//! earlier submission, so polling it proves the GPU stopped sampling.
//!
//! The pixel fallback owns its texture bytes and has no lease.

use std::collections::HashMap;
use std::time::Instant;

use neomacs_display_protocol::types::WebViewId;

use crate::external_buffer::DmaBufBuffer;
use crate::submission_retirement::{RetainedSubmission, SubmissionRetirementQueue};

/// Where a cached WebView texture gets its memory.
enum CachedTexture {
    /// Imported from a browser buffer. The lease is declared after the
    /// texture so the texture handle drops first, and both are released only
    /// after the retirement submission proves the GPU stopped sampling.
    Imported {
        _texture: wgpu::Texture,
        _lease: Box<dyn RetainedSubmission>,
    },
    /// Uploaded from pixels; the texture owns its memory.
    Owned { _texture: wgpu::Texture },
}

/// Cached WebView texture.
pub struct CachedWebView {
    pub view: wgpu::TextureView,
    pub bind_group: wgpu::BindGroup,
    pub width: u32,
    pub height: u32,
    /// When this texture was last refreshed.
    ///
    /// RESOURCE LIFETIME, NOT A VISUAL PHASE: this records when a webview
    /// actually handed us new pixels, so it stays on the wall clock. Nothing
    /// in a frame's visuals is dated to it, and the updates that stamp it
    /// arrive on the webview's own schedule, not on a frame boundary.
    pub last_updated: Instant,
    /// Backing texture and (for DMA-BUF imports) foreign buffer lease.
    /// Declared after `view` and `bind_group` so derived GPU views drop
    /// before the texture handle and its native lease.
    _backing: CachedTexture,
}

// The retirement queue moves entries across threads. Keep that requirement
// compiler-checked: a future non-Send field fails here instead of at the
// `retire_after` call site.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<CachedWebView>();
};

/// Cache of WebView textures for wgpu rendering.
///
/// Entries correspond 1:1 to live WebViews, so the cache is intentionally
/// uncapped: evicting a live view would blank its quad until the view's next
/// damage frame (DMA-BUF views may not push one for a long time). Lifetime is
/// instead bounded by guaranteed removal — display-runtime's
/// the WebView close handler calls `remove` for every destroyed view, and
/// dropping the renderer drops the cache wholesale.
pub struct WgpuWebViewCache {
    import_formats: neomacs_display_protocol::DmaBufImportFormats,
    /// Budget accounting events since the last drain (texture create/free).
    accounting: Vec<crate::media_budget::MediaAccounting>,
    views: HashMap<WebViewId, CachedWebView>,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Kept to order foreign-buffer release after the GPU work that may still
    /// sample the texture.
    queue: wgpu::Queue,
    retirement: SubmissionRetirementQueue<wgpu::SubmissionIndex>,
}

impl WgpuWebViewCache {
    /// Create a new WebView cache.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("WebView Bind Group Layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("WebView Sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Self {
            import_formats: crate::vulkan_dmabuf::webview_import_formats(device),
            accounting: Vec::new(),
            views: HashMap::new(),
            bind_group_layout,
            sampler,
            queue: queue.clone(),
            retirement: SubmissionRetirementQueue::for_device(device.clone()),
        }
    }

    /// Release one cache entry after the GPU has finished sampling it.
    ///
    /// An empty submission is ordered after every earlier submission, so
    /// polling it proves that work which could still read this texture has
    /// retired. The entry (texture, imported foreign buffer, and the browser's
    /// native lease) is then dropped on the retirement worker.
    fn retire(&self, entry: CachedWebView) {
        self.retire_all([entry]);
    }

    /// Release several entries behind one ordering submission.
    fn retire_all(&self, entries: impl IntoIterator<Item = CachedWebView>) {
        let entries: Vec<_> = entries.into_iter().collect();
        if entries.is_empty() {
            return;
        }
        match self.queue.submit(std::iter::empty::<wgpu::CommandBuffer>()) {
            Some(submission) => {
                for entry in entries {
                    self.retirement.retire_after(submission.clone(), entry);
                }
            }
            None => {
                // `Queue::submit` with an empty iterator returns `None` when
                // no new command buffer or staging write is pending; still
                // defer dropping entries until all prior GPU work finishes.
                self.queue.on_submitted_work_done(move || drop(entries));
            }
        }
    }

    /// Immutable import support belonging to this cache's receiving device.
    pub fn import_formats(&self) -> neomacs_display_protocol::DmaBufImportFormats {
        self.import_formats.clone()
    }

    /// Get the bind group layout for texture rendering.
    pub fn bind_group_layout(&self) -> &wgpu::BindGroupLayout {
        &self.bind_group_layout
    }

    /// Update or create a cached view from DmaBufBuffer.
    pub fn update_view<R: Send + 'static>(
        &mut self,
        view_id: WebViewId,
        buffer: DmaBufBuffer,
        retained_frame: R,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<(), R> {
        // A frame can have been queued before the receiving device changed.
        // Validate against this cache's device, not just the producer's copy.
        if !self
            .import_formats
            .contains(neomacs_display_protocol::DmaBufFormat {
                fourcc: buffer.fourcc(),
                modifier: buffer.modifier(),
            })
        {
            return Err(retained_frame);
        }
        let texture = match buffer.to_external_wgpu_texture(device, queue) {
            Some(texture) => texture,
            None => {
                tracing::warn!("Failed to import DMA-BUF for view {}", view_id);
                return Err(retained_frame);
            }
        };

        // The imported texture aliases WPE-owned memory. Keep the buffer and
        // its native lease with the cache entry, and release them only after a
        // submission that proves the GPU has stopped sampling this texture.
        let (width, height) = buffer.dimensions();
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("WebView Bind Group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        self.accounting
            .push(crate::media_budget::MediaAccounting::Registered {
                media_type: crate::media_budget::MediaType::WebKit,
                id: view_id.get(),
                size_bytes: (width as usize) * (height as usize) * 4,
            });
        let replaced = self.views.insert(
            view_id,
            CachedWebView {
                view,
                bind_group,
                width,
                height,
                // Wall clock on purpose: see the field's doc comment.
                last_updated: Instant::now(),
                _backing: CachedTexture::Imported {
                    _texture: texture,
                    _lease: Box::new((buffer, retained_frame)),
                },
            },
        );
        if let Some(replaced) = replaced {
            self.retire(replaced);
        }
        tracing::debug!(
            view = view_id.get(),
            width,
            height,
            zero_copy = true,
            "imported WebView DMA-BUF frame"
        );

        Ok(())
    }

    /// Update or create a cached view from raw pixel data (fallback path).
    /// Used when DMA-BUF import fails (e.g., incompatible modifier).
    pub fn update_view_from_pixels(
        &mut self,
        view_id: WebViewId,
        width: u32,
        height: u32,
        pixels: &[u8],
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> bool {
        use wgpu::util::DeviceExt;

        // Validate pixel data size (BGRA = 4 bytes per pixel)
        let expected_size = (width * height * 4) as usize;
        if pixels.len() < expected_size {
            tracing::warn!(
                "update_view_from_pixels: pixel data too small ({} < {})",
                pixels.len(),
                expected_size
            );
            return false;
        }

        // Create texture
        let texture = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("WebView Pixel Texture"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &pixels[..expected_size],
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("WebView Pixel Bind Group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        self.accounting
            .push(crate::media_budget::MediaAccounting::Registered {
                media_type: crate::media_budget::MediaType::WebKit,
                id: view_id.get(),
                size_bytes: (width as usize) * (height as usize) * 4,
            });
        let replaced = self.views.insert(
            view_id,
            CachedWebView {
                view,
                bind_group,
                width,
                height,
                // Wall clock on purpose: see the field's doc comment.
                last_updated: Instant::now(),
                _backing: CachedTexture::Owned { _texture: texture },
            },
        );
        if let Some(replaced) = replaced {
            self.retire(replaced);
        }

        tracing::info!(
            view = view_id.get(),
            width,
            height,
            zero_copy = false,
            "uploaded WebView pixel frame"
        );
        true
    }

    /// Get a cached view.
    pub fn get(&self, view_id: WebViewId) -> Option<&CachedWebView> {
        self.views.get(&view_id)
    }

    /// Get bind group for a view.
    pub fn get_bind_group(&self, view_id: WebViewId) -> Option<&wgpu::BindGroup> {
        self.views.get(&view_id).map(|v| &v.bind_group)
    }

    /// Remove a view.
    pub fn remove(&mut self, view_id: WebViewId) {
        if let Some(entry) = self.views.remove(&view_id) {
            self.accounting
                .push(crate::media_budget::MediaAccounting::Freed {
                    media_type: crate::media_budget::MediaType::WebKit,
                    id: view_id.get(),
                });
            self.retire(entry);
        }
    }

    /// Drain budget accounting events accumulated since the last call.
    pub fn drain_accounting(&mut self) -> Vec<crate::media_budget::MediaAccounting> {
        std::mem::take(&mut self.accounting)
    }

    /// Clear all cached views.
    pub fn clear(&mut self) {
        let entries: Vec<_> = self.views.drain().map(|(_, entry)| entry).collect();
        self.retire_all(entries);
    }
}

impl Drop for WgpuWebViewCache {
    fn drop(&mut self) {
        // Best effort: order every remaining foreign buffer's release after
        // any in-flight sampling. If the device is already lost, no GPU work
        // can still read it, so the retirement poll is harmless either way.
        let entries: Vec<_> = self.views.drain().map(|(_, entry)| entry).collect();
        self.retire_all(entries);
    }
}
