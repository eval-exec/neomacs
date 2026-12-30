//! The NS variables that decide how the native macOS window layer behaves.
//!
//! GNU's `nsterm.m` reads these C globals whenever AppKit asks a question or
//! Emacs redraws. AppKit runs on a different thread from Lisp here, so the
//! evaluator publishes their truth values with every frame, as it does for
//! [`crate::ScrollInputPolicy`].

/// Truth values of the NS window variables. The default is GNU's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
}

impl Default for NsSettings {
    fn default() -> Self {
        Self {
            native_fullscreen: true,
            auto_hide_menu_bar: false,
            click_through: true,
            antialias_text: true,
        }
    }
}
