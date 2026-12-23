//! Native drawable ownership, independent of menu content.
use std::sync::Arc;
use winit::window::Window;

pub(super) struct PopupSurface {
    // Drop the GPU surface before the window, and the child before its parent.
    pub(super) surface: wgpu::Surface<'static>,
    pub(super) window: Arc<dyn Window>,
    pub(in crate::presentation) _parent: Arc<dyn Window>,
    pub(super) config: wgpu::SurfaceConfiguration,
    pub(super) submitted: bool,
    /// Deduplicates shrink requests if a compositor refuses to shrink an
    /// oversized popup surface.
    pub(super) clamp_guard: super::limits::ClampedResizeGuard,
}

impl PopupSurface {
    pub(super) fn geometry(&self) -> neomacs_display_protocol::DrawableSurface {
        use neomacs_display_protocol::{DeviceScale, SurfaceState};
        let live_scale =
            crate::render_thread::surface_resize::observe_live_window_scale(self.window.as_ref())
                .raw_scale as f32;
        let scale = DeviceScale::new(live_scale).expect("native popup scale");
        let SurfaceState::Drawable(surface) =
            SurfaceState::from_device_size(self.config.width, self.config.height, scale)
                .expect("native popup geometry")
        else {
            unreachable!("configured popup extent is nonzero")
        };
        surface
    }

    pub fn resize(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        let scale =
            crate::render_thread::surface_resize::observe_live_window_scale(self.window.as_ref())
                .raw_scale;
        let extent = super::limits::align_native_popup_surface(
            super::limits::PopupSurfaceLimit::from_device(device),
            width,
            height,
            scale,
            &mut self.clamp_guard,
            |size| self.window.request_surface_size(size),
        );
        self.config.width = extent.width();
        self.config.height = extent.height();
        // SAFETY: this popup surface and device share the renderer instance; configure follows immediately.
        unsafe {
            neomacs_renderer_wgpu::native_presentation::prepare_surface(device, &self.surface);
        }
        self.surface.configure(device, &self.config);
        self.window.request_redraw();
    }
}
