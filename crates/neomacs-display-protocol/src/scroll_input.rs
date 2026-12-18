//! Input-distance policy paired with the viewport that will consume it.

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ScrollInputPolicy {
    /// GNU's `x-scroll-event-delta-factor`, applied only to normalized XI2
    /// units. Native pixel input from other platforms is already a distance.
    pub x11_delta_factor: f64,
    /// GNU's `ns-scroll-event-delta-factor` (`src/nsterm.m:7911-7915`),
    /// applied to native pixel scroll deltas.
    pub ns_delta_factor: f64,
    /// GNU's `ns-use-mwheel-momentum` (`src/nsterm.m:7803-7821`). When false,
    /// momentum-phase scroll events (`ScrollSource::Momentum`) are suppressed.
    pub ns_use_mwheel_momentum: bool,
}

impl Default for ScrollInputPolicy {
    fn default() -> Self {
        Self {
            x11_delta_factor: 1.0,
            ns_delta_factor: 1.0,
            ns_use_mwheel_momentum: true,
        }
    }
}
