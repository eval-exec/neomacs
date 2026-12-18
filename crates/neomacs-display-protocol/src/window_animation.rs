//! How a window layout change animates.
//!
//! One spring moves every box. A split, a delete, and a resize are the same
//! kind of change: rectangles change size on one clock, and the pictures stay
//! opaque and are clipped by the moving edges. Fade, slide, and scale belong
//! to child frames and buffer switches, which are different events.
//!
//! # Why the spring lives on the master
//!
//! The effect registry reflects [`crate::visual_config::VisualConfig`] through
//! serde and can carry only scalar property values. Stiffness and damping are
//! scalars, so they sit beside `enabled` and `slowdown`. There is no per-slot
//! curve: a second clock on the other side of a shared edge tears the seam.

use crate::motion_spec::{AngularFrequency, DampingRatio, MotionSpec, SpringSpec};

/// Which family of curve a child-frame slot uses.
///
/// Window layout no longer offers this choice. Child frames still do, and the
/// registry publishes the names from here.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
#[derive(strum::VariantNames)]
// strum needs its own casing attribute: `serde(rename_all)` does not reach it,
// and without this `VariantNames` publishes `Easing`/`Spring` — names the
// registry then refuses, in a menu the user picked them from.
#[strum(serialize_all = "kebab-case")]
pub enum MotionKind {
    /// A fixed-duration curve. Reads `duration` and `easing`.
    #[default]
    Easing,
    /// A second-order spring. Reads `damping_ratio` and `stiffness`.
    ///
    /// A spring has no duration, so [`WindowAnimationsConfig::slowdown`] is the
    /// only way to stretch one out far enough to watch.
    Spring,
}

/// niri's documented range for a damping ratio.
pub(crate) const MIN_DAMPING_RATIO: f32 = 0.1;
pub(crate) const MAX_DAMPING_RATIO: f32 = 10.0;

/// The floor is not taste. `Motion::rate_at` is a central difference with a
/// fixed step, and its answer gates both the finish test and the hand-off when
/// a motion is interrupted, so it stays meaningful only while `omega * step`
/// is small. Speeding a spring up without bound makes that rate noise.
pub(crate) const MIN_SLOWDOWN: f32 = 0.05;
/// Generous on purpose: this is how a spring gets watched. It has no duration
/// to lengthen by hand, so before this existed the only way to see one was to
/// rebuild with a probe.
pub(crate) const MAX_SLOWDOWN: f32 = 20.0;

fn default_enabled() -> bool {
    true
}

fn default_slowdown() -> f32 {
    1.0
}

fn default_damping_ratio() -> f32 {
    1.0
}

fn default_stiffness() -> u32 {
    800
}

/// The layout animation: one switch, one spring, and a multiplier for watching it.
///
/// The master ships **enabled**, matching `neomacs-window-animations-enabled`.
/// `damping_ratio` 1.0 and `stiffness` 800 are niri's `window-resize` spring:
/// critically damped, settling in about a third of a second. Setting `enabled`
/// to false makes the layout instant and drops the offscreen texture ring.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WindowAnimationsConfig {
    /// Master switch. When false, [`Self::motion`] is `MotionSpec::Instant`.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Multiplies the spring's wall-clock length. `1.0` is normal speed.
    #[serde(default = "default_slowdown")]
    pub slowdown: f32,
    /// How the spring arrives. `1.0` settles without bouncing.
    ///
    /// Clamped to niri's own `0.1..=10.0` when the motion is built.
    #[serde(default = "default_damping_ratio")]
    pub damping_ratio: f32,
    /// How hard the spring pulls. Clamped to at least 1, as niri requires.
    ///
    /// With mass fixed at 1, `omega = sqrt(stiffness)`. 800 settles in about
    /// a third of a second.
    #[serde(default = "default_stiffness")]
    pub stiffness: u32,
}

impl Default for WindowAnimationsConfig {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            slowdown: default_slowdown(),
            damping_ratio: default_damping_ratio(),
            stiffness: default_stiffness(),
        }
    }
}

impl WindowAnimationsConfig {
    /// The spec the compositor samples, or `Instant` when layout animation is off.
    ///
    /// `Instant` is not merely a fast path: a caller holding it builds no
    /// motion, takes no offscreen composition, and draws exactly as it would
    /// with the feature absent.
    ///
    /// Out-of-range values are clamped rather than rejected. `apply_effects` is
    /// all-or-nothing and `neomacs-effects` is a defcustom whose `:set` calls
    /// it, so rejecting one taste parameter would silently revert the user's
    /// entire effect profile. Values that are genuinely unrepresentable --
    /// negative, NaN, fractional stiffness -- are refused earlier by the
    /// registry, with a good error.
    #[must_use]
    pub fn motion(self) -> MotionSpec {
        if !self.enabled {
            return MotionSpec::Instant;
        }
        let slowdown = if self.slowdown.is_finite() {
            self.slowdown.clamp(MIN_SLOWDOWN, MAX_SLOWDOWN)
        } else {
            1.0
        };
        // Slowdown divides omega and leaves damping alone. Also exact, not
        // an approximation: omega appears in `spring_progress` only ever
        // multiplied by t, in all three damping regimes, so
        // `x(t; omega/s, zeta) == x(t/s; omega, zeta)` identically.
        let omega = self.omega() / slowdown;
        let zeta = if self.damping_ratio.is_finite() {
            self.damping_ratio
                .clamp(MIN_DAMPING_RATIO, MAX_DAMPING_RATIO)
        } else {
            1.0
        };
        match (AngularFrequency::new(omega), DampingRatio::new(zeta)) {
            (Ok(omega), Ok(damping)) => MotionSpec::Spring(SpringSpec { omega, damping }),
            _ => MotionSpec::Instant,
        }
    }

    /// This spring's undamped angular frequency, in radians per second.
    ///
    /// niri parameterises a spring as `{damping_ratio, stiffness, epsilon}`
    /// with mass fixed at 1, and computes `omega0 = sqrt(stiffness / mass)`.
    /// With mass 1 that is `sqrt(stiffness)`, and niri's `damping_ratio` is our
    /// `damping` verbatim -- their `beta = damping / 2m` expands to
    /// `damping_ratio * sqrt(k/m)`, which is `zeta * omega`. So the two
    /// parameterisations describe the same spring and the conversion is a
    /// square root with no scaling anywhere else.
    #[must_use]
    pub fn omega(self) -> f32 {
        f64::from(self.stiffness.max(1)).sqrt() as f32
    }
}

#[cfg(test)]
#[path = "window_animation/tests/window_animation_test.rs"]
mod tests;

crate::effect_schema!(WindowAnimationsConfig {
    enabled: bool,
    slowdown: f32,
    damping_ratio: f32,
    stiffness: u32
});
