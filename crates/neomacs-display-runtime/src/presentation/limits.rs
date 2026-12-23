//! Popup extents cross the logical window / physical texture boundary twice.

pub(super) fn logical_limit(max_texture_dimension: u32, scale: f32) -> f32 {
    // Wayland rounds the logical size to an integer before scaling back to pixels.
    // At 150%, rounding 16384 / 1.5 up would request a 16385-pixel texture.
    (max_texture_dimension as f32 / scale).floor()
}

pub(super) fn surface_size(width: u32, height: u32, limit: u32) -> (u32, u32) {
    (width.clamp(1, limit), height.clamp(1, limit))
}

#[cfg(test)]
#[path = "tests/limits_test.rs"]
mod tests;
