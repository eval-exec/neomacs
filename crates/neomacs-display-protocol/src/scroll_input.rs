//! Input-distance and momentum policy paired with the viewport that consumes it.
//!
//! GNU Emacs's backend scroll variables belong to distinct configure-time
//! surfaces: `x-scroll-event-delta-factor` (`src/xterm.c:22802`) applies only
//! to X11/XI2 continuous scroll increments, whereas
//! `ns-scroll-event-delta-factor` (`src/nsterm.m:7911-7915`) and
//! `ns-use-mwheel-momentum` (`src/nsterm.m:7803-7821`) apply only to the
//! macOS/AppKit NS backend.
//!
//! Modeling the active backend policy as a tagged enum ([`PlatformScrollPolicy`])
//! makes cross-platform leakage unrepresentable: an X11 or Generic viewport
//! cannot carry or apply NS scroll scaling or momentum suppression even if a
//! shared user init file sets `ns-*` variables.

const fn default_delta_factor() -> f64 {
    1.0
}

const fn default_use_mwheel_momentum() -> bool {
    true
}

const fn default_use_mwheel_acceleration() -> bool {
    true
}

/// Backend-specific scroll scaling and momentum rules for one published frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "platform", rename_all = "snake_case")]
pub enum PlatformScrollPolicy {
    /// Non-X11, non-NS graphical backend (Wayland / Windows / headless): native
    /// deltas pass through unscaled and unmodified.
    #[default]
    Generic,
    /// X11/XI2 backend (`src/xterm.c:22802`): `x-scroll-event-delta-factor`
    /// scales normalized XI2 continuous scroll increments.
    X11 {
        #[serde(default = "default_delta_factor")]
        delta_factor: f64,
    },
    /// macOS/NS backend (`src/nsterm.m:7803-7821, 7911-7915`):
    /// `ns-scroll-event-delta-factor` scales native pixel deltas, and
    /// `ns-use-mwheel-momentum` controls whether OS momentum-phase events are
    /// forwarded or replaced by a single `touch-end` event for Lisp momentum
    /// (`pixel-scroll-precision-mode`). `ns-use-mwheel-acceleration`
    /// (`src/nsterm.m:7895`) decides whether one click of a mouse wheel may
    /// scroll more than one line.
    Ns {
        #[serde(default = "default_delta_factor")]
        delta_factor: f64,
        #[serde(default = "default_use_mwheel_momentum")]
        use_mwheel_momentum: bool,
        #[serde(default = "default_use_mwheel_acceleration")]
        use_mwheel_acceleration: bool,
    },
}

/// How far one click turned the wheel, in columns and lines, before it was
/// rounded to whole lines. Only the NS backend reports it with a line count.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelTravel {
    pub columns: f64,
    pub lines: f64,
}

impl WheelTravel {
    /// The distance in pixels along x and y, for characters of the given size.
    ///
    /// GNU holds both in C `int`s (`src/nsterm.m:7905-7915`), so they lose
    /// their fraction before FACTOR (`ns-scroll-event-delta-factor`) applies
    /// and once more after it.
    #[must_use]
    pub fn pixels(self, char_width: f32, char_height: f32, factor: f64) -> (f64, f64) {
        let scale = |travel: f64, unit: f32| {
            let pixels = f64::from((travel * f64::from(unit)) as i32);
            f64::from((pixels * factor) as i32)
        };
        (
            scale(self.columns, char_width),
            scale(self.lines, char_height),
        )
    }
}

/// Scroll-input policy published with a frame snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct ScrollInputPolicy {
    /// Active platform-specific scroll policy.
    pub platform: PlatformScrollPolicy,
}

impl ScrollInputPolicy {
    /// Construct a policy for a generic (Wayland/Windows/headless) backend.
    #[must_use]
    pub const fn generic() -> Self {
        Self {
            platform: PlatformScrollPolicy::Generic,
        }
    }

    /// Construct an X11/XI2 scroll policy with `x-scroll-event-delta-factor`.
    #[must_use]
    pub const fn x11(delta_factor: f64) -> Self {
        Self {
            platform: PlatformScrollPolicy::X11 { delta_factor },
        }
    }

    /// Construct a macOS/NS scroll policy with `ns-scroll-event-delta-factor`
    /// and `ns-use-mwheel-momentum`.
    #[must_use]
    pub const fn ns(delta_factor: f64, use_mwheel_momentum: bool) -> Self {
        Self {
            platform: PlatformScrollPolicy::Ns {
                delta_factor,
                use_mwheel_momentum,
                use_mwheel_acceleration: true,
            },
        }
    }

    /// Set `ns-use-mwheel-acceleration` (no effect off the NS backend).
    #[must_use]
    pub const fn with_ns_acceleration(mut self, enabled: bool) -> Self {
        if let PlatformScrollPolicy::Ns {
            use_mwheel_acceleration,
            ..
        } = &mut self.platform
        {
            *use_mwheel_acceleration = enabled;
        }
        self
    }

    /// The signed line count GNU NS gives one click of a mouse wheel
    /// (`src/nsterm.m:7879-7897`), or `None` off the NS backend. The click
    /// always scrolls, however small the fraction of a line macOS reports.
    #[must_use]
    pub fn ns_wheel_lines(self, delta: f64) -> Option<f64> {
        let PlatformScrollPolicy::Ns {
            use_mwheel_acceleration,
            ..
        } = self.platform
        else {
            return None;
        };
        Some(if delta == 0.0 {
            0.0
        } else if use_mwheel_acceleration {
            delta.abs().ceil().copysign(delta)
        } else {
            1.0_f64.copysign(delta)
        })
    }

    /// Scale factor for X11/XI2 continuous scroll deltas (`1.0` on non-X11).
    #[must_use]
    pub const fn x11_delta_factor(self) -> f64 {
        match self.platform {
            PlatformScrollPolicy::X11 { delta_factor } => delta_factor,
            PlatformScrollPolicy::Generic | PlatformScrollPolicy::Ns { .. } => 1.0,
        }
    }

    /// Scale factor for NS pixel scroll deltas (`1.0` on non-NS).
    #[must_use]
    pub const fn ns_pixel_delta_factor(self) -> f64 {
        match self.platform {
            PlatformScrollPolicy::Ns { delta_factor, .. } => delta_factor,
            PlatformScrollPolicy::Generic | PlatformScrollPolicy::X11 { .. } => 1.0,
        }
    }

    /// Whether OS momentum-phase wheel events should be suppressed and replaced
    /// by a single `touch-end` event (GNU `nsterm.m:7803-7821`, NS-only).
    #[must_use]
    pub const fn suppresses_momentum_as_touch_end(self) -> bool {
        matches!(
            self.platform,
            PlatformScrollPolicy::Ns {
                use_mwheel_momentum: false,
                ..
            }
        )
    }
}

/// Wire compatibility helper allowing both the tagged `platform` form and
/// pre-enum flat JSON snapshots (`{ x11_delta_factor, ... }`) to deserialize.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum ScrollInputPolicyWire {
    Tagged {
        platform: PlatformScrollPolicy,
    },
    Legacy {
        #[serde(default = "default_delta_factor")]
        x11_delta_factor: f64,
        #[serde(default)]
        ns_delta_factor: Option<f64>,
        #[serde(default)]
        ns_use_mwheel_momentum: Option<bool>,
    },
}

impl<'de> serde::Deserialize<'de> for ScrollInputPolicy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match ScrollInputPolicyWire::deserialize(deserializer)? {
            ScrollInputPolicyWire::Tagged { platform } => Ok(Self { platform }),
            ScrollInputPolicyWire::Legacy {
                x11_delta_factor,
                ns_delta_factor,
                ns_use_mwheel_momentum,
            } => {
                let x11_active = x11_delta_factor != 1.0;
                let ns_active = ns_delta_factor.is_some_and(|v| v != 1.0)
                    || ns_use_mwheel_momentum.is_some_and(|v| !v);
                // Legacy flat JSON carries no platform tag, while X11 and NS
                // are mutually exclusive on any single host. Keep the core
                // `PlatformScrollPolicy` enum free of mixed cross-platform
                // variants: if a legacy snapshot contains both non-default X11
                // and non-default NS fields, disambiguate by target host.
                match (x11_active, ns_active) {
                    (true, true) => {
                        if cfg!(target_os = "macos") {
                            Ok(Self::ns(
                                ns_delta_factor.unwrap_or(1.0),
                                ns_use_mwheel_momentum.unwrap_or(true),
                            ))
                        } else if cfg!(target_os = "windows") {
                            Ok(Self::generic())
                        } else {
                            Ok(Self::x11(x11_delta_factor))
                        }
                    }
                    (false, true) => Ok(Self::ns(
                        ns_delta_factor.unwrap_or(1.0),
                        ns_use_mwheel_momentum.unwrap_or(true),
                    )),
                    (true, false) => Ok(Self::x11(x11_delta_factor)),
                    (false, false) => Ok(Self::generic()),
                }
            }
        }
    }
}
