//! Popup extents cross the logical window / physical texture boundary twice.

use std::num::NonZeroU32;
use winit::dpi::{LogicalSize, PhysicalSize, Size};

/// Smallest plausible display scale factor (1%). Any smaller positive, zero,
/// negative, or non-finite value is treated as `1.0` so logical ceilings
/// remain finite in both `f64` and `f32`.
const MIN_VALID_SCALE: f64 = 0.01;

/// Normalize a reported display scale factor to a positive finite `f64`.
#[must_use]
pub(super) fn sanitize_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale >= MIN_VALID_SCALE {
        scale
    } else {
        1.0
    }
}

/// Positive 2D texture dimension limit reported by a GPU device.
///
/// Storing a [`NonZeroU32`] makes a zero limit unrepresentable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PopupSurfaceLimit(NonZeroU32);

impl PopupSurfaceLimit {
    /// Read `wgpu::Limits::max_texture_dimension_2d`, lifting a degenerate zero
    /// to `1`.
    #[must_use]
    pub(super) fn from_device(device: &wgpu::Device) -> Self {
        Self::new(device.limits().max_texture_dimension_2d)
    }

    #[must_use]
    pub(super) const fn new(max_texture_dimension: u32) -> Self {
        match NonZeroU32::new(max_texture_dimension) {
            Some(limit) => Self(limit),
            None => Self(NonZeroU32::MIN),
        }
    }

    /// Largest integer logical extent whose round-trip back to physical pixels
    /// at `scale` stays within `self`.
    ///
    /// Wayland rounds logical popup sizes to integers before scaling back to
    /// pixels (`16384 / 1.5 = 10922.67` -> `10923` -> `16385 > 16384`).
    /// Flooring in `f64` keeps `floor(limit / scale) * scale <= limit` without
    /// `f32` upward-rounding drift, and lifts extreme scales (`scale > limit`)
    /// to `1.0`.
    #[must_use]
    pub(super) fn logical_ceiling(self, scale: f64) -> f32 {
        floored_logical_axis(self.0, scale) as f32
    }

    /// Clamp a native physical surface extent into `1..=self`, distinguishing
    /// ordinary extents from oversized extents that require shrinking the
    /// native window so drawing and hit-testing stay aligned with the backing
    /// surface.
    #[must_use]
    pub(super) fn clamp_physical(self, width: u32, height: u32) -> BoundedPopupSurface {
        let limit = self.0.get();
        let extent = PhysicalPopupExtent {
            width: NonZeroU32::new(width).map_or(NonZeroU32::MIN, |w| w.min(self.0)),
            height: NonZeroU32::new(height).map_or(NonZeroU32::MIN, |h| h.min(self.0)),
        };
        if width > limit || height > limit {
            BoundedPopupSurface::Clamped(extent)
        } else {
            BoundedPopupSurface::WithinLimit(extent)
        }
    }
}

/// Guaranteed nonzero physical backing-surface dimensions (`1..=limit`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PhysicalPopupExtent {
    width: NonZeroU32,
    height: NonZeroU32,
}

impl PhysicalPopupExtent {
    #[must_use]
    pub(super) const fn width(self) -> u32 {
        self.width.get()
    }

    #[must_use]
    pub(super) const fn height(self) -> u32 {
        self.height.get()
    }

    /// Floored logical size corresponding to `self` at `scale` (with each axis
    /// lifted to at least `1.0` logical pixel). For every axis where
    /// `scale <= limit`, rounding back to physical pixels stays within `limit`.
    #[must_use]
    pub(super) fn aligned_logical_size(self, scale: f64) -> LogicalSize<f64> {
        LogicalSize::new(
            floored_logical_axis(self.width, scale),
            floored_logical_axis(self.height, scale),
        )
    }

    #[must_use]
    pub(super) const fn physical_size(self) -> PhysicalSize<u32> {
        PhysicalSize::new(self.width.get(), self.height.get())
    }
}

/// Which coordinate space to use when asking a native popup window to shrink
/// back within GPU limits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum NativeShrinkSpace {
    /// Request a floored logical size (Wayland/X11/macOS).
    FlooredLogical,
    /// Request physical device pixels directly (Windows, where `winit-win32`
    /// converts `Size::Logical` through its cached `window.scale_factor()`,
    /// which can lag behind `observe_live_window_scale` after RDP switches).
    PhysicalPixels,
}

impl NativeShrinkSpace {
    #[must_use]
    pub(super) const fn platform_default() -> Self {
        if cfg!(target_os = "windows") {
            Self::PhysicalPixels
        } else {
            Self::FlooredLogical
        }
    }
}

/// Result of bounding a native popup's reported physical size against the GPU
/// 2D texture limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BoundedPopupSurface {
    /// Already within the GPU texture limit (zero axes lifted to `1` only).
    WithinLimit(PhysicalPopupExtent),
    /// At least one physical axis exceeded the GPU texture limit and was
    /// clamped; callers should shrink the native window so backing surface,
    /// viewport, and hit-testing stay aligned.
    Clamped(PhysicalPopupExtent),
}

impl BoundedPopupSurface {
    #[must_use]
    pub(super) const fn extent(self) -> PhysicalPopupExtent {
        match self {
            Self::WithinLimit(extent) | Self::Clamped(extent) => extent,
        }
    }

    /// When the native window exceeded the GPU limit, return the size to pass
    /// to `Window::request_surface_size`. Returns `None` when no axis exceeded
    /// the limit, preventing redundant resize loops.
    #[must_use]
    pub(super) fn native_resize_request(
        self,
        scale: f64,
        space: NativeShrinkSpace,
    ) -> Option<Size> {
        match self {
            Self::WithinLimit(_) => None,
            Self::Clamped(extent) => Some(match space {
                NativeShrinkSpace::FlooredLogical => {
                    Size::Logical(extent.aligned_logical_size(scale))
                }
                NativeShrinkSpace::PhysicalPixels => Size::Physical(extent.physical_size()),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OversizedSurfaceKey {
    width: u32,
    height: u32,
    scale_bits: u64,
}

impl OversizedSurfaceKey {
    fn new(width: u32, height: u32, scale: f64) -> Self {
        Self {
            width,
            height,
            scale_bits: sanitize_scale(scale).to_bits(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ShrinkTarget {
    FlooredLogical { width_bits: u64, height_bits: u64 },
    PhysicalPixels { width: u32, height: u32 },
}

impl ShrinkTarget {
    fn from_size(size: Size) -> Self {
        match size {
            Size::Logical(logical) => Self::FlooredLogical {
                width_bits: logical.width.to_bits(),
                height_bits: logical.height.to_bits(),
            },
            Size::Physical(physical) => Self::PhysicalPixels {
                width: physical.width,
                height: physical.height,
            },
        }
    }
}

/// Deduplicates repeated shrink requests for the same oversized native extent
/// (or the same shrink target while still oversized) so a compositor that
/// refuses or partially applies a shrink cannot trigger a resize loop, while a
/// scale change or a fresh within-limit-then-oversized cycle still aligns.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ClampedResizeGuard {
    last_oversized: Option<OversizedSurfaceKey>,
    last_target: Option<ShrinkTarget>,
}

impl ClampedResizeGuard {
    fn clear(&mut self) {
        self.last_oversized = None;
        self.last_target = None;
    }

    fn record_if_new(&mut self, width: u32, height: u32, scale: f64, target: Size) -> bool {
        let key = OversizedSurfaceKey::new(width, height, scale);
        let target = ShrinkTarget::from_size(target);
        if self.last_oversized == Some(key) || self.last_target == Some(target) {
            return false;
        }
        self.last_oversized = Some(key);
        self.last_target = Some(target);
        true
    }

    fn update_still_oversized(&mut self, width: u32, height: u32, scale: f64) {
        self.last_oversized = Some(OversizedSurfaceKey::new(width, height, scale));
    }
}

/// Resolve a native popup's backing-surface extent and, if clamping occurred on
/// a new oversized native size/scale, ask the native window to shrink back into
/// alignment.
pub(super) fn align_native_popup_surface(
    limit: PopupSurfaceLimit,
    native_width: u32,
    native_height: u32,
    scale: f64,
    guard: &mut ClampedResizeGuard,
    request_resize: impl FnOnce(Size) -> Option<PhysicalSize<u32>>,
) -> PhysicalPopupExtent {
    align_native_popup_surface_in_space(
        limit,
        native_width,
        native_height,
        scale,
        NativeShrinkSpace::platform_default(),
        guard,
        request_resize,
    )
}

pub(super) fn align_native_popup_surface_in_space(
    limit: PopupSurfaceLimit,
    native_width: u32,
    native_height: u32,
    scale: f64,
    space: NativeShrinkSpace,
    guard: &mut ClampedResizeGuard,
    request_resize: impl FnOnce(Size) -> Option<PhysicalSize<u32>>,
) -> PhysicalPopupExtent {
    let bounded = limit.clamp_physical(native_width, native_height);
    let Some(request) = bounded.native_resize_request(scale, space) else {
        guard.clear();
        return bounded.extent();
    };
    if !guard.record_if_new(native_width, native_height, scale, request) {
        return bounded.extent();
    }
    match request_resize(request) {
        Some(applied) => {
            let applied_bounded = limit.clamp_physical(applied.width, applied.height);
            match applied_bounded {
                BoundedPopupSurface::WithinLimit(extent) => {
                    guard.clear();
                    extent
                }
                BoundedPopupSurface::Clamped(extent) => {
                    guard.update_still_oversized(applied.width, applied.height, scale);
                    extent
                }
            }
        }
        None => bounded.extent(),
    }
}

fn floored_logical_axis(pixels: NonZeroU32, scale: f64) -> f64 {
    let scale = sanitize_scale(scale);
    (f64::from(pixels.get()) / scale).floor().max(1.0)
}

#[cfg(test)]
#[path = "tests/limits_test.rs"]
mod tests;
