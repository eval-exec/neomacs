//! Typed lifecycle for the native system-font catalog.
//!
//! The process's native catalog monitor (`neomacs_font_materializer::
//! native_catalog`) publishes changes off the redisplay path. Each font
//! service holds a [`CatalogObserver`] and consumes those publications at a
//! redisplay safe point, advances its generation, and owns every resulting
//! cache invalidation.

use neomacs_display_protocol::font::FontCatalogGeneration;

pub use neomacs_font_materializer::native_catalog::{CatalogObserver, FontCatalogChange};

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
