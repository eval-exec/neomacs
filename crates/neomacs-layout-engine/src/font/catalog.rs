//! Typed lifecycle for the native system-font catalog.
//!
//! Platform callbacks and pollers only report a change. The evaluator/layout
//! thread consumes that report at a redisplay safe point, advances the
//! generation, and owns every resulting cache invalidation.

use neomacs_display_protocol::font::FontCatalogGeneration;
use std::time::{Duration, Instant};

pub use neomacs_font_materializer::native_catalog::{
    FontCatalogChange, FontCatalogChangeCounter, FontCatalogChangeCursor,
};

/// Result of the cheap first half of a rate-limited native catalog poll.
#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FontCatalogPollAction {
    /// Another service already detected and published a native change.
    PublishedChange,
    /// This service owns the next rate-limited native freshness probe.
    ProbeNativeCatalog,
    /// Neither a published event nor a due native probe exists.
    Wait,
}

/// Shared, correctness-sensitive scheduling around an OS freshness probe.
///
/// Platform adapters retain ownership of the actual native snapshot/query.
/// This type makes fan-out, burst coalescing, and rate limiting identical for
/// every polling backend.
#[derive(Debug)]
pub(crate) struct RateLimitedFontCatalogPoller {
    changes: FontCatalogChangeCursor,
    next_poll: Instant,
    interval: Duration,
}

impl RateLimitedFontCatalogPoller {
    pub(crate) fn new(counter: &FontCatalogChangeCounter, interval: Duration) -> Self {
        Self {
            changes: counter.cursor(),
            next_poll: Instant::now(),
            interval,
        }
    }

    pub(crate) fn begin(&mut self, counter: &FontCatalogChangeCounter) -> FontCatalogPollAction {
        let now = Instant::now();
        if let FontCatalogChange::Changed = self.changes.poll(counter) {
            self.next_poll = now + self.interval;
            return FontCatalogPollAction::PublishedChange;
        }
        if now < self.next_poll {
            return FontCatalogPollAction::Wait;
        }
        self.next_poll = now + self.interval;
        FontCatalogPollAction::ProbeNativeCatalog
    }

    pub(crate) fn publish_detected(
        &mut self,
        counter: &FontCatalogChangeCounter,
    ) -> FontCatalogChange {
        counter.mark_changed();
        self.changes.poll(counter)
    }
}

#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontCatalogUpdate {
    Unchanged(FontCatalogGeneration),
    Advanced {
        previous: FontCatalogGeneration,
        current: FontCatalogGeneration,
    },
}

impl FontCatalogUpdate {
    #[must_use]
    pub const fn generation(self) -> FontCatalogGeneration {
        match self {
            Self::Unchanged(generation) => generation,
            Self::Advanced { current, .. } => current,
        }
    }

    #[must_use]
    pub const fn changed(self) -> bool {
        matches!(self, Self::Advanced { .. })
    }
}

#[derive(Debug, Default)]
pub struct FontCatalog {
    generation: FontCatalogGeneration,
}

impl FontCatalog {
    #[must_use]
    pub const fn generation(&self) -> FontCatalogGeneration {
        self.generation
    }

    pub fn observe(&mut self, change: FontCatalogChange) -> FontCatalogUpdate {
        match change {
            FontCatalogChange::Unchanged => FontCatalogUpdate::Unchanged(self.generation),
            FontCatalogChange::Changed => {
                let previous = self.generation;
                self.generation = previous.next();
                FontCatalogUpdate::Advanced {
                    previous,
                    current: self.generation,
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "catalog/tests/catalog_test.rs"]
mod tests;
