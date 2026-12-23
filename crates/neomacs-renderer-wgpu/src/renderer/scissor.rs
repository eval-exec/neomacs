use std::num::NonZeroU32;

/// A non-empty physical-pixel scissor contained by its render target.
///
/// WGPU validates scissors when command buffers are submitted, so raw scene
/// geometry must cross this boundary before reaching `set_scissor_rect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SurfaceScissor {
    x: u32,
    y: u32,
    width: NonZeroU32,
    height: NonZeroU32,
}

impl SurfaceScissor {
    pub(super) fn intersect(
        (x, y, width, height): (u32, u32, u32, u32),
        surface_width: u32,
        surface_height: u32,
    ) -> Option<Self> {
        let right = x.saturating_add(width).min(surface_width);
        let bottom = y.saturating_add(height).min(surface_height);

        Some(Self {
            x,
            y,
            width: NonZeroU32::new(right.saturating_sub(x))?,
            height: NonZeroU32::new(bottom.saturating_sub(y))?,
        })
    }

    pub(super) fn from_logical_rect(
        rect: neomacs_display_protocol::FrameRect,
        scale: f32,
        surface_width: u32,
        surface_height: u32,
    ) -> Option<Self> {
        let raw = rect.raw();
        let x0 = (raw.x * scale).floor().max(0.0) as u32;
        let y0 = (raw.y * scale).floor().max(0.0) as u32;
        let x1 = ((raw.x + raw.width) * scale).ceil().max(0.0) as u32;
        let y1 = ((raw.y + raw.height) * scale).ceil().max(0.0) as u32;
        Self::intersect(
            (x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)),
            surface_width,
            surface_height,
        )
    }

    pub(super) fn apply(self, pass: &mut super::frame_pass::FrameRenderPass<'_>) {
        pass.set_scissor_rect(self.x, self.y, self.width.get(), self.height.get());
    }

    pub(super) fn apply_raw(self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_scissor_rect(self.x, self.y, self.width.get(), self.height.get());
    }
}

#[cfg(test)]
#[path = "scissor/tests/scissor_test.rs"]
mod tests;
