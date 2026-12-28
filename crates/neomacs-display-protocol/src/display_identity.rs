//! Graphical connection identity shared by platform startup, terminals, and frames.
//!
//! A display label is not a unique ID. In particular an inherited Wayland
//! connection has a stable backend label, not a fabricated socket pathname.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumIter, strum::IntoStaticStr)]
pub enum GraphicalBackend {
    #[strum(serialize = "wayland")]
    Wayland,
    #[strum(serialize = "x11")]
    X11,
    #[strum(serialize = "ns")]
    Cocoa,
    #[strum(serialize = "w32")]
    Windows,
    #[strum(serialize = "android")]
    Android,
    #[strum(serialize = "web")]
    Web,
}

/// Whether a graphical backend publishes its connection name as `DISPLAY`
/// when `process-environment` has no explicit entry (`src/callproc.c`:
/// `getenv_internal` and `make_environment_block`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnvironmentDisplayPolicy {
    /// Publish the connection's named display to `DISPLAY` (GNU X11 and NS).
    PublishConnectionName,
    /// Withhold the backend display from `DISPLAY` (GNU PGTK on Wayland, and
    /// backends whose GNU counterparts have not yet been compared).
    Withhold,
}

impl GraphicalBackend {
    /// The GNU window-system symbol this backend presents to clients, when
    /// Neomacs can impersonate a GNU toolkit. Only X11 currently installs the
    /// matching Lisp dispatch and GUI admission; every other backend keeps
    /// Neomacs's own `neo` symbol.
    pub const fn window_system_symbol(self) -> Option<&'static str> {
        match self {
            Self::X11 => Some("x"),
            Self::Wayland | Self::Cocoa | Self::Windows | Self::Android | Self::Web => None,
        }
    }

    /// Whether frames on this backend contribute their named display to
    /// `DISPLAY` when `process-environment` does not specify one.
    pub const fn environment_display_policy(self) -> EnvironmentDisplayPolicy {
        match self {
            Self::X11 | Self::Cocoa => EnvironmentDisplayPolicy::PublishConnectionName,
            Self::Wayland | Self::Windows | Self::Android | Self::Web => {
                EnvironmentDisplayPolicy::Withhold
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvalidDisplayName {
    Empty,
    ContainsNul,
    BootstrapName,
}

/// Cannot represent an unnamed graphical terminal or the bootstrap terminal.
/// Fields are private and there is deliberately no `Default` implementation.
#[derive(Clone, Debug)]
pub struct GraphicalDisplayIdentity {
    connection: Arc<GraphicalConnection>,
}

/// Opened-font observations belong to a native connection, shared by its
/// frames and font services. Standalone font services have no connection.
/// Keeping this state behind the existing identity handle adds no evaluator
/// field or static TLS storage.
#[derive(Debug)]
struct GraphicalConnection {
    backend: GraphicalBackend,
    name: DisplayName,
    /// Zero means no font has opened yet; the public pre-open minimum is one.
    /// A live graphical connection retains its opened font caches and frame
    /// fonts. Ordinary cache invalidation must not raise this minimum: GNU
    /// font_close_object decrements n_fonts without recomputing it.
    smallest_opened_font_height: AtomicU32,
    default_scroll_bar_width_px: AtomicU32,
    font_render_options: RwLock<crate::DesktopFontRenderOptions>,
}

impl PartialEq for GraphicalDisplayIdentity {
    fn eq(&self, other: &Self) -> bool {
        // Preserve label equality. Equal labels need not be the same native
        // connection and must never be used to share mutable font state.
        self.connection.backend == other.connection.backend
            && self.connection.name == other.connection.name
    }
}

impl Eq for GraphicalDisplayIdentity {}

#[derive(Clone, Debug, Eq, PartialEq)]
enum DisplayName {
    Connection(String),
    BackendLabel,
}

impl GraphicalDisplayIdentity {
    pub fn named(
        backend: GraphicalBackend,
        name: impl Into<String>,
    ) -> Result<Self, InvalidDisplayName> {
        let name = name.into();
        if name.is_empty() {
            return Err(InvalidDisplayName::Empty);
        }
        if name.contains('\0') {
            return Err(InvalidDisplayName::ContainsNul);
        }
        if name == "initial_terminal" {
            return Err(InvalidDisplayName::BootstrapName);
        }
        Ok(Self {
            connection: Arc::new(GraphicalConnection {
                backend,
                name: DisplayName::Connection(name),
                smallest_opened_font_height: AtomicU32::new(0),
                default_scroll_bar_width_px: AtomicU32::new(0),
                font_render_options: RwLock::new(Default::default()),
            }),
        })
    }

    pub fn anonymous_connection(backend: GraphicalBackend) -> Self {
        Self {
            connection: Arc::new(GraphicalConnection {
                backend,
                name: DisplayName::BackendLabel,
                smallest_opened_font_height: AtomicU32::new(0),
                default_scroll_bar_width_px: AtomicU32::new(0),
                font_render_options: RwLock::new(Default::default()),
            }),
        }
    }

    /// Record the native toolkit's default scroll-bar thickness in pixels for
    /// frames on this graphical connection (e.g. macOS AppKit
    /// `[NSScroller scrollerWidthForControlSize:scrollerStyle:]`, GNU
    /// `src/nsterm.m:10586-10608` and `src/nsfns.m:2526-2542`).
    pub fn observe_default_scroll_bar_width_px(&self, width: u32) {
        // Relaxed is sound because this store runs once in `finish_gui_connection`,
        // before any frame exists and before startup publishes this identity.
        self.connection
            .default_scroll_bar_width_px
            .store(width, Ordering::Relaxed);
    }

    /// Native toolkit default scroll-bar thickness recorded for this graphical
    /// connection, if any.
    pub fn default_scroll_bar_width_px(&self) -> Option<u32> {
        // Paired with the pre-publication store in `finish_gui_connection`.
        let width = self
            .connection
            .default_scroll_bar_width_px
            .load(Ordering::Relaxed);
        (width > 0).then_some(width)
    }

    /// GNU PGTK consumes these preferences while opening fonts as well as
    /// drawing. The connection owns one snapshot shared by layout services;
    /// X11 and other backends retain their own metric policy.
    pub fn font_render_options(&self) -> Option<crate::DesktopFontRenderOptions> {
        (self.backend() == GraphicalBackend::Wayland).then(|| {
            *self
                .connection
                .font_render_options
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        })
    }

    /// Publish an effective settings edge. Equal labels on independent
    /// connections never share this state, and duplicate observations do not
    /// require font-cache invalidation.
    pub fn observe_font_render_options(&self, options: crate::DesktopFontRenderOptions) -> bool {
        if self.backend() != GraphicalBackend::Wayland {
            return false;
        }
        let mut current = self
            .connection
            .font_render_options
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *current == options {
            return false;
        }
        *current = options;
        true
    }

    /// GNU's display-wide smallest opened font ascent plus descent.
    ///
    /// The fallback before the first successful open is one, as initialized
    /// by the graphical backends. Layout must capture this numeric value in
    /// its input/freshness keys rather than compare mutable identities.
    pub fn smallest_opened_font_height(&self) -> u32 {
        self.connection
            .smallest_opened_font_height
            .load(Ordering::Relaxed)
            .max(1)
    }

    /// Record metrics of an actual successfully opened font, after the
    /// backend's ascent/descent normalization. Projected frame line heights
    /// and failed/degraded metric guesses are not opened-font observations.
    ///
    /// GNU font_open_entity (font.c:2994-3012) installs the first height
    /// outright, then only lowers it. The return value reports that input
    /// change; existing frame retry/freshness checks consume the numeric
    /// minimum without introducing a Lisp observer.
    pub fn observe_opened_font_metrics(&self, ascent: i32, descent: i32) -> bool {
        let height = (i64::from(ascent) + i64::from(descent)).clamp(1, i64::from(i32::MAX)) as u32;
        self.connection
            .smallest_opened_font_height
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |previous| {
                if previous == 0 || height < previous {
                    Some(height)
                } else {
                    None
                }
            })
            .is_ok()
    }

    pub fn backend(&self) -> GraphicalBackend {
        self.connection.backend
    }
    pub fn terminal_name(&self) -> &str {
        match &self.connection.name {
            DisplayName::Connection(name) => name,
            DisplayName::BackendLabel => self.connection.backend.into(),
        }
    }
    fn connection_name(&self) -> Option<&str> {
        match &self.connection.name {
            DisplayName::Connection(name) => Some(name),
            DisplayName::BackendLabel => None,
        }
    }

    pub fn x_display(&self) -> Option<&str> {
        match self.connection.backend {
            GraphicalBackend::X11 => self.connection_name(),
            GraphicalBackend::Wayland
            | GraphicalBackend::Cocoa
            | GraphicalBackend::Windows
            | GraphicalBackend::Android
            | GraphicalBackend::Web => None,
        }
    }

    /// The value `DISPLAY` takes for a frame on this connection when
    /// `process-environment` has no entry for it.
    ///
    /// GNU's `getenv_internal` and `make_environment_block` (`src/callproc.c`)
    /// use the frame's `display` parameter whatever the window system, so the
    /// Nextstep port reports the host name. Only the PGTK port withholds a
    /// display that is not an X11 one. The remaining backends keep reporting
    /// nothing: their GNU counterparts have not been compared.
    pub fn environment_display(&self) -> Option<&str> {
        match self.connection.backend.environment_display_policy() {
            EnvironmentDisplayPolicy::PublishConnectionName => self.connection_name(),
            EnvironmentDisplayPolicy::Withhold => None,
        }
    }
}

#[cfg(test)]
#[path = "display_identity/tests/display_identity_test.rs"]
mod tests;
