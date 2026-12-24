//! Strongly-typed GPU and OS Gaussian / Dual Kawase backdrop blur protocol.
//!
//! Two complementary layers share this module:
//! 1. **In-renderer GPU Dual Kawase backdrop blur** ([`BackdropBlurConfig`],
//!    [`BackdropMaterial`], [`SurfaceBackdropBlur`], [`KawaseBlurPlan`]) for
//!    child frames, frosted-glass mode-lines, and optional inactive-window
//!    depth-of-field blur across all platforms.
//! 2. **OS behind-window blur** ([`OsBackdropBlur`], [`OsBackdropMode`],
//!    [`OsBackdropMaterial`], [`WindowBackdropBlurConfig`]) for translucent
//!    top-level native frames (macOS AppKit / Windows 11 DWM / Linux KWin & X11).

use std::num::{NonZeroU8, NonZeroU32};
use std::str::FromStr;

use strum::{Display, EnumIter, EnumString, VariantNames};

use crate::effect_command::{ApplyValueError, EffectValue};
use crate::effect_config::{EffectProperty, FrostedGlassConfig, PropertyKind};
use crate::types::Color;

/// Maximum logical blur radius supported by the Dual Kawase pyramid.
pub const MAX_BLUR_RADIUS_PX: f32 = 128.0;
/// Maximum perceptual saturation multiplier for frosted-glass compositing.
pub const MAX_BLUR_SATURATION: f32 = 3.0;
/// Maximum subtle dither/grain noise opacity to suppress 8-bit color banding.
pub const MAX_BLUR_NOISE_OPACITY: f32 = 0.25;
/// Maximum behind-window OS blur radius in points (e.g. macOS window blur).
pub const MAX_OS_BLUR_RADIUS: u8 = 100;
/// Maximum Dual Kawase downsample/upsample pyramid depth (1/32 resolution at level 5).
pub const MAX_KAWASE_LEVELS: usize = 5;

/// Validation error for blur protocol newtypes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BlurConfigError {
    NonFiniteRadius,
    NegativeRadius(f32),
    ZeroRadius,
    RadiusExceedsMax(f32),
    InvalidSaturation(f32),
    InvalidNoiseOpacity(f32),
    InvalidOsBlurRadius(u8),
}

impl std::fmt::Display for BlurConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::NonFiniteRadius => write!(f, "blur radius must be a finite number"),
            Self::NegativeRadius(v) => write!(f, "blur radius must be non-negative, got {v}"),
            Self::ZeroRadius => write!(f, "active blur radius must be strictly positive"),
            Self::RadiusExceedsMax(v) => {
                write!(f, "blur radius {v} exceeds maximum {MAX_BLUR_RADIUS_PX}")
            }
            Self::InvalidSaturation(v) => write!(
                f,
                "blur saturation must be finite and within 0.0..={MAX_BLUR_SATURATION}, got {v}"
            ),
            Self::InvalidNoiseOpacity(v) => write!(
                f,
                "blur noise opacity must be finite and within 0.0..={MAX_BLUR_NOISE_OPACITY}, got {v}"
            ),
            Self::InvalidOsBlurRadius(v) => {
                write!(
                    f,
                    "OS blur radius must be within 1..={MAX_OS_BLUR_RADIUS}, got {v}"
                )
            }
        }
    }
}

impl std::error::Error for BlurConfigError {}

/// Non-negative logical-pixel blur radius (`0.0..=128.0`, finite).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct BlurRadius(f32);

impl TryFrom<f32> for BlurRadius {
    type Error = BlurConfigError;

    fn try_from(px: f32) -> Result<Self, Self::Error> {
        Self::try_new(px)
    }
}

impl From<BlurRadius> for f32 {
    fn from(radius: BlurRadius) -> Self {
        radius.0
    }
}

impl BlurRadius {
    pub const ZERO: Self = Self(0.0);
    pub const DEFAULT_FROSTED: Self = Self(16.0);
    pub const DEFAULT_INACTIVE: Self = Self(4.0);

    pub fn try_new(px: f32) -> Result<Self, BlurConfigError> {
        if !px.is_finite() {
            return Err(BlurConfigError::NonFiniteRadius);
        }
        if px < 0.0 {
            return Err(BlurConfigError::NegativeRadius(px));
        }
        if px > MAX_BLUR_RADIUS_PX {
            return Err(BlurConfigError::RadiusExceedsMax(px));
        }
        Ok(Self(px))
    }

    #[must_use]
    pub fn clamped(px: f32) -> Self {
        if !px.is_finite() || px <= 0.0 {
            Self::ZERO
        } else {
            Self(px.min(MAX_BLUR_RADIUS_PX))
        }
    }

    #[must_use]
    pub const fn as_px(self) -> f32 {
        self.0
    }

    #[must_use]
    pub fn into_non_zero(self) -> Option<NonZeroBlurRadius> {
        NonZeroBlurRadius::try_new(self.0).ok()
    }
}

impl Default for BlurRadius {
    fn default() -> Self {
        Self::DEFAULT_FROSTED
    }
}

impl EffectProperty for BlurRadius {
    const KIND: PropertyKind = PropertyKind::Number;

    fn to_effect_value(&self) -> EffectValue {
        EffectValue::Number(f64::from(self.0))
    }

    fn apply_effect_value(
        &mut self,
        _property_key: &str,
        value: &EffectValue,
    ) -> Result<(), ApplyValueError> {
        let raw = match value {
            EffectValue::Integer(n) => *n as f32,
            EffectValue::Number(n) => *n as f32,
            _ => return Err(ApplyValueError::Expected("a number")),
        };
        *self =
            Self::try_new(raw).map_err(|err| ApplyValueError::InvalidConfig(err.to_string()))?;
        Ok(())
    }
}

/// Strictly positive blur radius (`(0.0, 128.0]`, finite).
///
/// Carrying this type inside [`BackdropMaterial`] makes an "enabled blur with
/// zero radius" state unrepresentable.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct NonZeroBlurRadius(f32);

impl TryFrom<f32> for NonZeroBlurRadius {
    type Error = BlurConfigError;

    fn try_from(px: f32) -> Result<Self, Self::Error> {
        Self::try_new(px)
    }
}

impl From<NonZeroBlurRadius> for f32 {
    fn from(radius: NonZeroBlurRadius) -> Self {
        radius.0
    }
}

impl NonZeroBlurRadius {
    pub const DEFAULT_FROSTED: Self = Self(16.0);
    pub const DEFAULT_INACTIVE: Self = Self(4.0);

    pub fn try_new(px: f32) -> Result<Self, BlurConfigError> {
        let radius = BlurRadius::try_new(px)?;
        if radius.as_px() == 0.0 {
            return Err(BlurConfigError::ZeroRadius);
        }
        Ok(Self(radius.as_px()))
    }

    #[must_use]
    pub const fn as_px(self) -> f32 {
        self.0
    }

    /// Convert logical radius to physical pixels for a given display scale,
    /// clamping to `[0.5, MAX_BLUR_RADIUS_PX * 4.0]` so HiDPI displays preserve
    /// physical visual spread.
    #[must_use]
    pub fn scaled_physical_px(self, scale_factor: f32) -> f32 {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        (self.0 * scale).clamp(0.5, MAX_BLUR_RADIUS_PX * 4.0)
    }
}

/// Perceptual saturation boost applied to blurred backdrops (`0.0..=3.0`).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct BlurSaturation(f32);

impl TryFrom<f32> for BlurSaturation {
    type Error = BlurConfigError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<BlurSaturation> for f32 {
    fn from(saturation: BlurSaturation) -> Self {
        saturation.0
    }
}

impl BlurSaturation {
    pub const NEUTRAL: Self = Self(1.0);
    pub const DEFAULT_VIBRANT: Self = Self(1.15);

    pub fn try_new(value: f32) -> Result<Self, BlurConfigError> {
        if !value.is_finite() || !(0.0..=MAX_BLUR_SATURATION).contains(&value) {
            return Err(BlurConfigError::InvalidSaturation(value));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub const fn get(self) -> f32 {
        self.0
    }
}

impl Default for BlurSaturation {
    fn default() -> Self {
        Self::DEFAULT_VIBRANT
    }
}

impl EffectProperty for BlurSaturation {
    const KIND: PropertyKind = PropertyKind::Number;

    fn to_effect_value(&self) -> EffectValue {
        EffectValue::Number(f64::from(self.0))
    }

    fn apply_effect_value(
        &mut self,
        _property_key: &str,
        value: &EffectValue,
    ) -> Result<(), ApplyValueError> {
        let raw = match value {
            EffectValue::Integer(n) => *n as f32,
            EffectValue::Number(n) => *n as f32,
            _ => return Err(ApplyValueError::Expected("a number")),
        };
        *self =
            Self::try_new(raw).map_err(|err| ApplyValueError::InvalidConfig(err.to_string()))?;
        Ok(())
    }
}

/// Subtle dither/frosted-glass grain amplitude (`0.0..=0.25`) to prevent 8-bit
/// gradient banding in smooth Gaussian blurs.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct BlurNoiseOpacity(f32);

impl TryFrom<f32> for BlurNoiseOpacity {
    type Error = BlurConfigError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<BlurNoiseOpacity> for f32 {
    fn from(opacity: BlurNoiseOpacity) -> Self {
        opacity.0
    }
}

impl BlurNoiseOpacity {
    pub const NONE: Self = Self(0.0);
    pub const DEFAULT_FROSTED: Self = Self(0.03);

    pub fn try_new(value: f32) -> Result<Self, BlurConfigError> {
        if !value.is_finite() || !(0.0..=MAX_BLUR_NOISE_OPACITY).contains(&value) {
            return Err(BlurConfigError::InvalidNoiseOpacity(value));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub const fn get(self) -> f32 {
        self.0
    }
}

impl Default for BlurNoiseOpacity {
    fn default() -> Self {
        Self::DEFAULT_FROSTED
    }
}

impl EffectProperty for BlurNoiseOpacity {
    const KIND: PropertyKind = PropertyKind::Number;

    fn to_effect_value(&self) -> EffectValue {
        EffectValue::Number(f64::from(self.0))
    }

    fn apply_effect_value(
        &mut self,
        _property_key: &str,
        value: &EffectValue,
    ) -> Result<(), ApplyValueError> {
        let raw = match value {
            EffectValue::Integer(n) => *n as f32,
            EffectValue::Number(n) => *n as f32,
            _ => return Err(ApplyValueError::Expected("a number")),
        };
        *self =
            Self::try_new(raw).map_err(|err| ApplyValueError::InvalidConfig(err.to_string()))?;
        Ok(())
    }
}

/// Complete material parameters for an active in-renderer backdrop blur surface.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BackdropMaterial {
    pub radius: NonZeroBlurRadius,
    pub saturation: BlurSaturation,
    pub tint: Color,
    pub noise_opacity: BlurNoiseOpacity,
}

impl BackdropMaterial {
    #[must_use]
    pub const fn new(
        radius: NonZeroBlurRadius,
        saturation: BlurSaturation,
        tint: Color,
        noise_opacity: BlurNoiseOpacity,
    ) -> Self {
        Self {
            radius,
            saturation,
            tint,
            noise_opacity,
        }
    }

    /// Clean frosted glass preset with saturation boost, subtle tint, and
    /// anti-banding dither noise.
    #[must_use]
    pub const fn frosted(radius: NonZeroBlurRadius, tint: Color) -> Self {
        Self {
            radius,
            saturation: BlurSaturation::DEFAULT_VIBRANT,
            tint,
            noise_opacity: BlurNoiseOpacity::DEFAULT_FROSTED,
        }
    }

    /// Neutral soft-focus Gaussian blur (no tint, neutral saturation, minimal dither)
    /// suitable for depth-of-field dimming on unfocused split windows.
    #[must_use]
    pub const fn soft_focus(radius: NonZeroBlurRadius) -> Self {
        Self {
            radius,
            saturation: BlurSaturation::NEUTRAL,
            tint: Color::TRANSPARENT,
            noise_opacity: BlurNoiseOpacity::NONE,
        }
    }
}

/// Resolved in-renderer backdrop blur state for one UI surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SurfaceBackdropBlur {
    #[default]
    Disabled,
    Enabled(BackdropMaterial),
}

impl SurfaceBackdropBlur {
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled(_))
    }

    #[must_use]
    pub const fn material(self) -> Option<BackdropMaterial> {
        match self {
            Self::Disabled => None,
            Self::Enabled(material) => Some(material),
        }
    }
}

/// User-facing in-renderer GPU backdrop blur configuration stored in `EffectsConfig`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct BackdropBlurConfig {
    pub enabled: bool,
    pub radius: BlurRadius,
    pub child_frames: bool,
    pub mode_line: bool,
    pub inactive_windows: bool,
    pub inactive_radius: BlurRadius,
    pub saturation: BlurSaturation,
    pub tint_color: (f32, f32, f32),
    pub tint_opacity: f32,
    pub noise_opacity: BlurNoiseOpacity,
}

impl Default for BackdropBlurConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            radius: BlurRadius::DEFAULT_FROSTED,
            child_frames: true,
            mode_line: true,
            inactive_windows: false,
            inactive_radius: BlurRadius::DEFAULT_INACTIVE,
            saturation: BlurSaturation::DEFAULT_VIBRANT,
            tint_color: (1.0, 1.0, 1.0),
            tint_opacity: 0.10,
            noise_opacity: BlurNoiseOpacity::DEFAULT_FROSTED,
        }
    }
}

crate::effect_schema!(BackdropBlurConfig {
    enabled: bool,
    radius: BlurRadius,
    child_frames: bool,
    mode_line: bool,
    inactive_windows: bool,
    inactive_radius: BlurRadius,
    saturation: BlurSaturation,
    tint_color: (f32, f32, f32),
    tint_opacity: f32,
    noise_opacity: BlurNoiseOpacity,
});

impl BackdropBlurConfig {
    #[must_use]
    pub fn enabled_flag(&self) -> bool {
        self.enabled
    }

    pub fn disable_effect(&mut self) {
        self.enabled = false;
    }

    fn frosted_tint(&self) -> Color {
        Color::new(
            self.tint_color.0.clamp(0.0, 1.0),
            self.tint_color.1.clamp(0.0, 1.0),
            self.tint_color.2.clamp(0.0, 1.0),
            self.tint_opacity.clamp(0.0, 1.0),
        )
    }

    /// Resolve backdrop blur material for floating child frames (posframe, corfu, etc.).
    #[must_use]
    pub fn child_frame_material(&self) -> SurfaceBackdropBlur {
        if !self.enabled || !self.child_frames {
            return SurfaceBackdropBlur::Disabled;
        }
        match self.radius.into_non_zero() {
            Some(radius) => SurfaceBackdropBlur::Enabled(BackdropMaterial::new(
                radius,
                self.saturation,
                self.frosted_tint(),
                self.noise_opacity,
            )),
            None => SurfaceBackdropBlur::Disabled,
        }
    }

    /// Resolve backdrop blur material for frosted-glass mode-lines, unifying
    /// `backdrop_blur` with the legacy `frosted_glass` config so both use the
    /// genuine GPU Dual Kawase blur pass.
    #[must_use]
    pub fn mode_line_material(&self, frosted_glass: &FrostedGlassConfig) -> SurfaceBackdropBlur {
        if self.enabled
            && self.mode_line
            && let Some(radius) = self.radius.into_non_zero()
        {
            return SurfaceBackdropBlur::Enabled(BackdropMaterial::new(
                radius,
                self.saturation,
                self.frosted_tint(),
                self.noise_opacity,
            ));
        }
        if frosted_glass.enabled
            && let Some(radius) = BlurRadius::clamped(frosted_glass.blur).into_non_zero()
        {
            let tint = Color::new(1.0, 1.0, 1.0, frosted_glass.opacity.clamp(0.0, 1.0) * 0.25);
            return SurfaceBackdropBlur::Enabled(BackdropMaterial::frosted(radius, tint));
        }
        SurfaceBackdropBlur::Disabled
    }

    /// Resolve optional depth-of-field blur material for unfocused split windows.
    #[must_use]
    pub fn inactive_window_material(&self) -> SurfaceBackdropBlur {
        if !self.enabled || !self.inactive_windows {
            return SurfaceBackdropBlur::Disabled;
        }
        match self.inactive_radius.into_non_zero() {
            Some(radius) => SurfaceBackdropBlur::Enabled(BackdropMaterial::soft_focus(radius)),
            None => SurfaceBackdropBlur::Disabled,
        }
    }

    /// Whether any in-renderer backdrop blur consumer is currently active.
    #[must_use]
    pub fn any_active(&self, frosted_glass: &FrostedGlassConfig) -> bool {
        self.child_frame_material().is_enabled()
            || self.mode_line_material(frosted_glass).is_enabled()
            || self.inactive_window_material().is_enabled()
    }
}

/// One mip level in a Dual Kawase blur pyramid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KawasePyramidLevel {
    pub width: NonZeroU32,
    pub height: NonZeroU32,
}

/// Pure, deterministic Dual Kawase pass schedule for a given physical blur
/// radius and source extent.
///
/// Uses Marius Bjørge's SIGGRAPH 2015 Dual Kawase scheme: progressive 2×
/// bilinear downsampling followed by symmetric 8-tap diamond upsampling, with a
/// continuous fractional sample `offset` so sweeping blur radius produces smooth
/// transitions with zero discrete level-boundary popping.
#[derive(Clone, Debug, PartialEq)]
pub struct KawaseBlurPlan {
    levels: Vec<KawasePyramidLevel>,
    downsample_offset: f32,
    upsample_offset: f32,
}

impl KawaseBlurPlan {
    /// Plan a Dual Kawase mip chain for a source texture of `(source_width, source_height)`
    /// and a positive physical blur radius in pixels.
    #[must_use]
    pub fn plan(
        source_width: NonZeroU32,
        source_height: NonZeroU32,
        physical_radius_px: f32,
    ) -> Self {
        let r = if physical_radius_px.is_finite() {
            physical_radius_px.clamp(0.5, MAX_BLUR_RADIUS_PX * 4.0)
        } else {
            1.0
        };
        // Each downsample+upsample level doubles effective spatial reach:
        //   level 1 covers ~0.5..=4px
        //   level 2 covers ~4..=12px
        //   level 3 covers ~12..=28px
        //   level 4 covers ~28..=64px
        //   level 5 covers ~64px+
        let log2_span = (r / 2.0).max(1.0).log2();
        let desired_levels = (log2_span.floor() as usize + 1).clamp(1, MAX_KAWASE_LEVELS);

        let mut levels = Vec::with_capacity(desired_levels);
        let mut w = source_width.get();
        let mut h = source_height.get();
        for _ in 0..desired_levels {
            let next_w = w.div_ceil(2).max(1);
            let next_h = h.div_ceil(2).max(1);
            levels.push(KawasePyramidLevel {
                width: NonZeroU32::new(next_w).unwrap_or(NonZeroU32::MIN),
                height: NonZeroU32::new(next_h).unwrap_or(NonZeroU32::MIN),
            });
            w = next_w;
            h = next_h;
            if w == 1 && h == 1 {
                break;
            }
        }

        // Smooth fractional spread keeps effective PSF continuous across every
        // level boundary (r = 2, 4, 8, 16, 32) and strictly increasing after
        // reaching the 5-level pyramid cap (or a 1x1 tiny-surface clamp):
        //   r = 1.99 -> 1 level,  offset ~0.498
        //   r = 2.00 -> 1 level,  offset  0.500
        //   r = 3.99 -> 1 level,  offset ~1.496
        //   r = 4.00 -> 2 levels, offset  0.500
        //   r = 32.0 -> 5 levels, offset  0.500
        //   r = 63.9 -> 5 levels, offset ~1.498
        //   r = 64.0 -> 5 levels, offset  1.500
        //   r = 128  -> 5 levels, offset  2.500
        let actual_level_idx = levels.len().saturating_sub(1) as f32;
        let base_offset = if r < 2.0 {
            (r * 0.25).clamp(0.125, 0.5)
        } else {
            0.5 + (log2_span - actual_level_idx).max(0.0)
        };

        Self {
            levels,
            downsample_offset: base_offset,
            upsample_offset: base_offset,
        }
    }

    #[must_use]
    pub fn levels(&self) -> &[KawasePyramidLevel] {
        &self.levels
    }

    #[must_use]
    pub const fn downsample_offset(&self) -> f32 {
        self.downsample_offset
    }

    #[must_use]
    pub const fn upsample_offset(&self) -> f32 {
        self.upsample_offset
    }
}

/// Validated behind-window OS blur radius in points (`1..=100`).
#[repr(transparent)]
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "u8", into = "u8")]
pub struct OsBlurRadius(NonZeroU8);

impl TryFrom<u8> for OsBlurRadius {
    type Error = BlurConfigError;

    fn try_from(points: u8) -> Result<Self, Self::Error> {
        Self::try_new(points)
    }
}

impl From<OsBlurRadius> for u8 {
    fn from(radius: OsBlurRadius) -> Self {
        radius.get()
    }
}

impl OsBlurRadius {
    pub const DEFAULT: Self = Self(NonZeroU8::new(20).unwrap());

    pub fn try_new(points: u8) -> Result<Self, BlurConfigError> {
        if points > MAX_OS_BLUR_RADIUS {
            return Err(BlurConfigError::InvalidOsBlurRadius(points));
        }
        let nz = NonZeroU8::new(points).ok_or(BlurConfigError::InvalidOsBlurRadius(points))?;
        Ok(Self(nz))
    }

    #[must_use]
    pub const fn get(self) -> u8 {
        self.0.get()
    }
}

/// Optional OS behind-window blur radius (`0` = platform default, `1..=100` = explicit points).
#[repr(transparent)]
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(try_from = "u8", into = "u8")]
pub struct WindowBlurRadius(u8);

impl TryFrom<u8> for WindowBlurRadius {
    type Error = BlurConfigError;

    fn try_from(points: u8) -> Result<Self, Self::Error> {
        Self::try_new(points)
    }
}

impl From<WindowBlurRadius> for u8 {
    fn from(radius: WindowBlurRadius) -> Self {
        radius.0
    }
}

impl WindowBlurRadius {
    pub const DEFAULT: Self = Self(0);

    pub fn try_new(points: u8) -> Result<Self, BlurConfigError> {
        if points > MAX_OS_BLUR_RADIUS {
            return Err(BlurConfigError::InvalidOsBlurRadius(points));
        }
        Ok(Self(points))
    }

    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    #[must_use]
    pub fn into_explicit(self) -> Option<OsBlurRadius> {
        OsBlurRadius::try_new(self.0).ok()
    }
}

impl EffectProperty for WindowBlurRadius {
    const KIND: PropertyKind = PropertyKind::Integer;

    fn to_effect_value(&self) -> EffectValue {
        EffectValue::Integer(i64::from(self.0))
    }

    fn apply_effect_value(
        &mut self,
        _property_key: &str,
        value: &EffectValue,
    ) -> Result<(), ApplyValueError> {
        let raw = match value {
            EffectValue::Integer(n) => *n,
            _ => return Err(ApplyValueError::Expected("an integer")),
        };
        let points = u8::try_from(raw).map_err(|_| {
            ApplyValueError::InvalidConfig(format!(
                "OS blur radius must be within 0..={MAX_OS_BLUR_RADIUS}, got {raw}"
            ))
        })?;
        *self =
            Self::try_new(points).map_err(|err| ApplyValueError::InvalidConfig(err.to_string()))?;
        Ok(())
    }
}

/// Native OS behind-window material presets.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    Display,
    EnumString,
    VariantNames,
    EnumIter,
)]
#[strum(serialize_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
pub enum OsBackdropMaterial {
    /// Windows 11 DWM Acrylic / macOS translucent backdrop / KWin blur.
    Acrylic,
    /// Windows 11 DWM Mica / macOS under-window desktop-tinted vibrancy.
    Mica,
    /// Windows 11 DWM Mica Alt (Tabbed) / macOS titlebar/sidebar vibrancy.
    Tabbed,
    /// macOS HUD window vibrancy (`NSVisualEffectMaterialHUDWindow`).
    Hud,
    /// macOS popover vibrancy (`NSVisualEffectMaterialPopover`).
    Popover,
    /// macOS sidebar vibrancy (`NSVisualEffectMaterialSidebar`).
    Sidebar,
    /// macOS under-window background vibrancy (`NSVisualEffectMaterialUnderWindowBackground`).
    UnderWindow,
}

/// User-facing selector for OS behind-window blur in `VisualConfig`.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    Display,
    EnumString,
    VariantNames,
    EnumIter,
)]
#[strum(serialize_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
pub enum OsBackdropMode {
    Disabled,
    #[default]
    Auto,
    Acrylic,
    Mica,
    Tabbed,
    Hud,
    Popover,
    Sidebar,
    UnderWindow,
}

impl EffectProperty for OsBackdropMode {
    const KIND: PropertyKind = PropertyKind::Symbol(Self::VARIANTS);

    fn to_effect_value(&self) -> EffectValue {
        EffectValue::Symbol(self.to_string())
    }

    fn apply_effect_value(
        &mut self,
        _property_key: &str,
        value: &EffectValue,
    ) -> Result<(), ApplyValueError> {
        let text = match value {
            EffectValue::Symbol(s) | EffectValue::String(s) => s.as_str(),
            _ => return Err(ApplyValueError::Expected("a symbol")),
        };
        *self = Self::from_str(text).map_err(|_| {
            ApplyValueError::InvalidConfig(format!(
                "unknown OS backdrop mode `{text}`; expected one of: {}",
                Self::VARIANTS.join(", ")
            ))
        })?;
        Ok(())
    }
}

/// Resolved OS behind-window blur request applied by the platform chrome layer.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum OsBackdropBlur {
    #[default]
    Disabled,
    /// Platform-native default blur behind transparent frames.
    Auto,
    /// Explicit platform material preset.
    Material(OsBackdropMaterial),
    /// Explicit behind-window blur radius in points (`1..=100`).
    Radius(OsBlurRadius),
}

impl OsBackdropBlur {
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Disabled)
    }
}

/// User-facing OS behind-window blur configuration stored on `VisualConfig`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WindowBackdropBlurConfig {
    pub enabled: bool,
    pub material: OsBackdropMode,
    pub radius: WindowBlurRadius,
}

impl Default for WindowBackdropBlurConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            material: OsBackdropMode::Auto,
            radius: WindowBlurRadius::DEFAULT,
        }
    }
}

crate::effect_schema!(WindowBackdropBlurConfig {
    enabled: bool,
    material: OsBackdropMode,
    radius: WindowBlurRadius,
});

impl WindowBackdropBlurConfig {
    /// Resolve this user-facing configuration into an invariant-enforced
    /// [`OsBackdropBlur`] command for the native window controller.
    #[must_use]
    pub fn resolve(self) -> OsBackdropBlur {
        if !self.enabled {
            return OsBackdropBlur::Disabled;
        }
        match self.material {
            OsBackdropMode::Disabled => OsBackdropBlur::Disabled,
            OsBackdropMode::Auto => match self.radius.into_explicit() {
                Some(radius) => OsBackdropBlur::Radius(radius),
                None => OsBackdropBlur::Auto,
            },
            OsBackdropMode::Acrylic => OsBackdropBlur::Material(OsBackdropMaterial::Acrylic),
            OsBackdropMode::Mica => OsBackdropBlur::Material(OsBackdropMaterial::Mica),
            OsBackdropMode::Tabbed => OsBackdropBlur::Material(OsBackdropMaterial::Tabbed),
            OsBackdropMode::Hud => OsBackdropBlur::Material(OsBackdropMaterial::Hud),
            OsBackdropMode::Popover => OsBackdropBlur::Material(OsBackdropMaterial::Popover),
            OsBackdropMode::Sidebar => OsBackdropBlur::Material(OsBackdropMaterial::Sidebar),
            OsBackdropMode::UnderWindow => {
                OsBackdropBlur::Material(OsBackdropMaterial::UnderWindow)
            }
        }
    }
}

/// Decoded value of a frame's `backdrop-blur` parameter independent of any
/// separate `backdrop-blur-radius` parameter.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum BackdropBlurParamValue {
    /// `nil`: inherit global blur configuration.
    #[default]
    Inherit,
    /// `disabled`, `none`, or `0`: explicitly disable blur for this frame.
    Disabled,
    /// `t`, `auto`, a positive blur radius, or a native OS material symbol.
    Enabled {
        radius: Option<NonZeroBlurRadius>,
        os_material: Option<OsBackdropMaterial>,
    },
}

/// Per-frame backdrop blur override propagated from Emacs frame parameters
/// (`backdrop-blur`, `backdrop-blur-radius`) through layout to both:
/// - **Child frames** (GPU Dual Kawase blur via [`Self::resolve_child_frame_material`])
/// - **Top-level frames** (OS behind-window blur via [`Self::resolve_os_backdrop_blur`])
///
/// Carrying [`NonZeroBlurRadius`] makes "enabled with zero radius" unrepresentable.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FrameBackdropBlurOverride {
    /// Inherit the global `BackdropBlurConfig` / `WindowBackdropBlurConfig`.
    #[default]
    Inherit,
    /// Inherit global enable/disable state, overriding only the active blur radius.
    InheritWithRadius(NonZeroBlurRadius),
    /// Explicitly disable backdrop blur for this frame regardless of global config.
    Disabled,
    /// Explicitly enable backdrop blur for this frame regardless of global config.
    Enabled {
        radius: Option<NonZeroBlurRadius>,
        os_material: Option<OsBackdropMaterial>,
    },
}

impl FrameBackdropBlurOverride {
    /// Combine independent `backdrop-blur` and `backdrop-blur-radius` parameter
    /// values into a single canonical override.
    ///
    /// - Explicit `Disabled` or `backdrop-blur-radius = 0` always resolves to [`Self::Disabled`].
    /// - An explicit positive `backdrop-blur-radius` overrides any shorthand
    ///   radius encoded in `backdrop-blur`.
    #[must_use]
    pub fn compose(mode: BackdropBlurParamValue, radius_param: Option<BlurRadius>) -> Self {
        if matches!(mode, BackdropBlurParamValue::Disabled) {
            return Self::Disabled;
        }
        let explicit_radius = match radius_param {
            Some(r) => match r.into_non_zero() {
                Some(nz) => Some(nz),
                None => return Self::Disabled,
            },
            None => None,
        };
        match mode {
            BackdropBlurParamValue::Inherit => match explicit_radius {
                Some(radius) => Self::InheritWithRadius(radius),
                None => Self::Inherit,
            },
            BackdropBlurParamValue::Disabled => Self::Disabled,
            BackdropBlurParamValue::Enabled {
                radius,
                os_material,
            } => Self::Enabled {
                radius: explicit_radius.or(radius),
                os_material,
            },
        }
    }

    /// Resolve the effective GPU Dual Kawase material for a child frame given
    /// the global [`BackdropBlurConfig`].
    #[must_use]
    pub fn resolve_child_frame_material(self, config: &BackdropBlurConfig) -> SurfaceBackdropBlur {
        match self {
            Self::Inherit => config.child_frame_material(),
            Self::InheritWithRadius(radius) => match config.child_frame_material() {
                SurfaceBackdropBlur::Enabled(material) => {
                    SurfaceBackdropBlur::Enabled(BackdropMaterial { radius, ..material })
                }
                SurfaceBackdropBlur::Disabled => SurfaceBackdropBlur::Disabled,
            },
            Self::Disabled => SurfaceBackdropBlur::Disabled,
            Self::Enabled { radius, .. } => {
                let effective_radius = radius
                    .or_else(|| config.radius.into_non_zero())
                    .unwrap_or(NonZeroBlurRadius::DEFAULT_FROSTED);
                SurfaceBackdropBlur::Enabled(BackdropMaterial::new(
                    effective_radius,
                    config.saturation,
                    config.frosted_tint(),
                    config.noise_opacity,
                ))
            }
        }
    }

    /// Resolve the effective OS behind-window blur request for a top-level
    /// native frame given the global [`WindowBackdropBlurConfig`].
    #[must_use]
    pub fn resolve_os_backdrop_blur(self, config: WindowBackdropBlurConfig) -> OsBackdropBlur {
        match self {
            Self::Inherit => config.resolve(),
            Self::InheritWithRadius(radius) => match config.resolve() {
                OsBackdropBlur::Disabled => OsBackdropBlur::Disabled,
                OsBackdropBlur::Auto | OsBackdropBlur::Radius(_) => {
                    OsBackdropBlur::Radius(os_blur_radius_from_logical(radius))
                }
                OsBackdropBlur::Material(material) => OsBackdropBlur::Material(material),
            },
            Self::Disabled => OsBackdropBlur::Disabled,
            Self::Enabled {
                radius,
                os_material,
            } => {
                if let Some(material) = os_material {
                    return OsBackdropBlur::Material(material);
                }
                if let Some(radius) = radius {
                    return OsBackdropBlur::Radius(os_blur_radius_from_logical(radius));
                }
                let global_enabled = WindowBackdropBlurConfig {
                    enabled: true,
                    ..config
                }
                .resolve();
                match global_enabled {
                    OsBackdropBlur::Disabled => OsBackdropBlur::Auto,
                    other => other,
                }
            }
        }
    }
}

fn os_blur_radius_from_logical(radius: NonZeroBlurRadius) -> OsBlurRadius {
    let clamped = radius
        .as_px()
        .round()
        .clamp(1.0, f32::from(MAX_OS_BLUR_RADIUS)) as u8;
    OsBlurRadius::try_new(clamped).unwrap_or(OsBlurRadius::DEFAULT)
}

#[cfg(test)]
#[path = "backdrop_blur/tests/backdrop_blur_test.rs"]
mod tests;
