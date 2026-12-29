//! Drawing parameters are immutable resources, never renderer-global GPU state.

mod parameters;
pub use parameters::DeviceLost;
pub(super) use parameters::{DrawParameterCache, DrawParameters, create_initialized_buffer};

use super::{WgpuRenderer, target::RenderTarget};

/// Scoped drawing destination. Dropping it requires no global-state restoration.
pub struct DrawContext<'r, 't> {
    pub(super) renderer: &'r mut WgpuRenderer,
    pub(super) target: RenderTarget<'t>,
    pub(super) parameters: DrawParameters,
}

impl WgpuRenderer {
    /// Copy an already-validated composition into the native content viewport.
    /// No scaling, alpha blending, or native-window calls occur here.
    pub fn place_native_content(
        &mut self,
        placement: super::NativeContentPlacement<'_>,
        background: neomacs_display_protocol::Color,
    ) {
        self.place_native_content_with_opacity(placement, background, 1.0);
    }

    /// Whole-frame opacity is applied once, after composition and postprocessing.
    pub fn place_native_content_with_opacity(
        &mut self,
        placement: super::NativeContentPlacement<'_>,
        mut background: neomacs_display_protocol::Color,
        opacity: f32,
    ) {
        background.a *= opacity;
        let Ok(mut draw) = self.begin_draw(placement.target) else {
            return;
        };
        let size = draw.target.surface.logical_size();
        let Ok(parameters) = draw.renderer.parameters_for(
            [size.width(), size.height()],
            0.0,
            opacity,
            1.0,
            [0.0; 2],
        ) else {
            return;
        };
        draw.parameters = parameters;
        draw.renderer.paint_blit(
            draw.target,
            &draw.parameters,
            placement.source.bind_group(),
            super::paint::BlitPlacement::NativeContent(background),
        );
    }

    /// Draw REGIONS of the native content again with their stored colors
    /// inverted, over content that was placed with the same OPACITY. REGIONS
    /// are in logical content pixels and are widened to whole device pixels.
    pub fn invert_native_content(
        &mut self,
        placement: super::NativeContentPlacement<'_>,
        regions: impl IntoIterator<Item = neomacs_display_protocol::Rect>,
        opacity: f32,
    ) {
        let Ok(mut draw) = self.begin_draw(placement.target) else {
            return;
        };
        let surface = draw.target.surface;
        let size = surface.logical_size();
        let Ok(parameters) = draw.renderer.parameters_for(
            [size.width(), size.height()],
            0.0,
            opacity,
            1.0,
            [0.0; 2],
        ) else {
            return;
        };
        draw.parameters = parameters;
        let scale = surface.device_scale().get();
        let insets = surface.content_insets();
        let (width, height) = (
            placement.source.size().width() as f32,
            placement.source.size().height() as f32,
        );
        for region in regions {
            let left = (region.x * scale).floor().clamp(0.0, width);
            let top = (region.y * scale).floor().clamp(0.0, height);
            let right = (region.right() * scale).ceil().clamp(left, width);
            let bottom = (region.bottom() * scale).ceil().clamp(top, height);
            if left == right || top == bottom {
                continue;
            }
            draw.renderer.paint_blit(
                draw.target,
                &draw.parameters,
                placement.source.bind_group(),
                super::paint::BlitPlacement::InvertedNativeRegion {
                    uv: neomacs_display_protocol::Rect::new(
                        left / width,
                        top / height,
                        (right - left) / width,
                        (bottom - top) / height,
                    ),
                    destination: neomacs_display_protocol::Rect::new(
                        (insets.left as f32 + left) / scale,
                        (insets.top as f32 + top) / scale,
                        (right - left) / scale,
                        (bottom - top) / scale,
                    ),
                },
            );
        }
    }

    pub fn begin_draw<'r, 't>(
        &'r mut self,
        target: RenderTarget<'t>,
    ) -> Result<DrawContext<'r, 't>, DeviceLost> {
        assert_eq!(
            target.view.texture().format(),
            self.surface_format,
            "draw target must match the renderer's pipeline format"
        );
        let size = target.surface.logical_size();
        let parameters = self.parameters([size.width(), size.height()], 0.0)?;
        Ok(DrawContext {
            renderer: self,
            target,
            parameters,
        })
    }
}

impl DrawContext<'_, '_> {
    pub fn paint_menu(
        &mut self,
        menu: &neomacs_display_protocol::menu::MenuPanelPaint<'_>,
        atlas: &mut crate::WgpuGlyphAtlas,
    ) {
        self.renderer
            .paint_menu(self.target, &self.parameters, menu, atlas);
    }

    /// Place one certified crop without clearing any neighboring pixels.
    pub fn blit_snapshot_region(&mut self, region: super::SnapshotRegion<'_>) {
        assert_eq!(
            region.source.view().texture().format(),
            self.target.view.texture().format()
        );
        self.renderer.paint_blit(
            self.target,
            &self.parameters,
            region.source.bind_group(),
            super::paint::BlitPlacement::Region {
                uv: region.uv,
                destination: region.destination.raw(),
            },
        );
    }

    pub fn blit_retained(&mut self, source: &wgpu::BindGroup) {
        self.renderer.paint_blit(
            self.target,
            &self.parameters,
            source,
            super::paint::BlitPlacement::Retained,
        );
    }
}
