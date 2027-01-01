//! The NS variables that decide how the native macOS window layer behaves.
//!
//! GNU's `nsterm.m` reads these C globals whenever AppKit asks a question or
//! Emacs redraws. AppKit runs on a different thread from Lisp here, so the
//! evaluator publishes their truth values with every frame, as it does for
//! [`crate::ScrollInputPolicy`], stamped with a monotonic [`NsSettingsRevision`]
//! so deferred child frames or older in-flight frames can never overwrite newer
//! settings.

use std::sync::atomic::{AtomicU64, Ordering};

/// How a top-level macOS window should cover the screen when entering
/// fullscreen (`ns-use-native-fullscreen`, `src/nsterm.m:8948-9101`).
///
/// Carried directly on fullscreen and frame-realization requests so the
/// requested style can never race with an in-flight frame or a nested
/// minibuffer-frame creation callback.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum NsFullscreenStyle {
    /// The window system's own fullscreen state (macOS Space).
    #[default]
    Native,
    /// Cover the screen without leaving the current Space.
    InPlace,
}

impl NsFullscreenStyle {
    /// Map `ns-use-native-fullscreen` (`true` -> `Native`, `false` -> `InPlace`).
    #[must_use]
    pub const fn from_native_preference(native_fullscreen: bool) -> Self {
        if native_fullscreen {
            Self::Native
        } else {
            Self::InPlace
        }
    }

    /// Whether this style uses native Space fullscreen.
    #[must_use]
    pub const fn is_native(self) -> bool {
        matches!(self, Self::Native)
    }
}

/// Process-wide monotonic publication stamp for [`NsSettings`].
///
/// `UNORDERED` (`0`) represents a legacy or synthetic snapshot without a
/// publication order; all live captures allocate strictly increasing nonzero
/// revisions (`1, 2, ...`).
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
pub struct NsSettingsRevision(u64);

impl NsSettingsRevision {
    /// Legacy/synthetic snapshot without a publication order.
    pub const UNORDERED: Self = Self(0);

    /// Construct a revision from a raw counter value (for tests and replay).
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Allocate the next strictly increasing publication revision.
    #[must_use]
    pub fn next() -> Self {
        static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);
        let raw = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
        assert!(raw != 0, "NsSettingsRevision counter wrapped");
        Self(raw)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// True when `self` was published strictly before `current` and must not
    /// overwrite `current`.
    ///
    /// Ordered snapshots (`self.0 != 0`) are rejected whenever `self.0 < current.0`.
    /// Unordered synthetic snapshots (`0`) are rejected once any ordered snapshot
    /// has been adopted (`current.0 != 0`), while still working in unit tests
    /// that never allocate revisions (`current.0 == 0`).
    #[must_use]
    pub const fn is_older_than(self, current: Self) -> bool {
        self.0 < current.0
    }

    /// Return the newer of two revisions.
    #[must_use]
    pub const fn max(self, other: Self) -> Self {
        if self.0 >= other.0 { self } else { other }
    }
}

/// Truth values of the NS window variables. The default is GNU's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct NsSettings {
    /// `ns-use-native-fullscreen` (`src/nsterm.m:11662`).
    pub native_fullscreen: bool,
    /// `ns-auto-hide-menu-bar` (`src/nsterm.m:11657`).
    pub auto_hide_menu_bar: bool,
    /// `ns-click-through` (`src/nsterm.m:11720`).
    pub click_through: bool,
    /// `ns-antialias-text` (`src/nsterm.m:11645`).
    pub antialias_text: bool,
    /// `ns-use-thin-smoothing` (`src/nsterm.m:11649`).
    pub use_thin_smoothing: bool,
}

impl NsSettings {
    /// The fullscreen style selected by `ns-use-native-fullscreen`.
    #[must_use]
    pub const fn fullscreen_style(self) -> NsFullscreenStyle {
        NsFullscreenStyle::from_native_preference(self.native_fullscreen)
    }
}

impl Default for NsSettings {
    fn default() -> Self {
        Self {
            native_fullscreen: true,
            auto_hide_menu_bar: false,
            click_through: true,
            antialias_text: true,
            use_thin_smoothing: false,
        }
    }
}

/// A published [`NsSettings`] value paired with its monotonic
/// [`NsSettingsRevision`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct NsSettingsSnapshot {
    pub revision: NsSettingsRevision,
    pub settings: NsSettings,
}

impl NsSettingsSnapshot {
    /// Capture `settings` with a fresh monotonic publication revision.
    #[must_use]
    pub fn capture(settings: NsSettings) -> Self {
        Self {
            revision: NsSettingsRevision::next(),
            settings,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revisions_advance_monotonically_and_reject_older_snapshots() {
        let first = NsSettingsRevision::next();
        let second = NsSettingsRevision::next();
        assert!(first.get() >= 1);
        assert!(second > first);
        assert!(first.is_older_than(second));
        assert!(!second.is_older_than(first));
        assert!(!second.is_older_than(second));
        assert!(NsSettingsRevision::UNORDERED.is_older_than(first));
        assert!(!NsSettingsRevision::UNORDERED.is_older_than(NsSettingsRevision::UNORDERED));
    }

    #[test]
    fn fullscreen_style_maps_native_preference() {
        assert_eq!(
            NsSettings {
                native_fullscreen: true,
                ..NsSettings::default()
            }
            .fullscreen_style(),
            NsFullscreenStyle::Native
        );
        assert_eq!(
            NsSettings {
                native_fullscreen: false,
                ..NsSettings::default()
            }
            .fullscreen_style(),
            NsFullscreenStyle::InPlace
        );
    }
}
