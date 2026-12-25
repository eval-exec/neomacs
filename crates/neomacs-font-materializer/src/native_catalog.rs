//! The process's native font catalog: one monitor, one change publication,
//! one discovered snapshot per publication.
//!
//! Discovering the catalog opens every font file the native configuration
//! approves and parses its faces. On a typical Linux desktop that is about
//! 1,700 files and 25-35 ms of startup per discovery. Layout measurement,
//! shaping, the glyph atlas and SVG each own a `fontdb::Database`. They share
//! one discovery per change publication through [`NativeCatalog`].
//!
//! [`native_catalog`] is the only way in, and its first call starts the
//! platform monitor. Every snapshot and every [`CatalogObserver`] therefore
//! exists under a running monitor, and only the monitor publishes changes:
//!
//! - Linux: a background thread owns Fontconfig's rescans. GNU Emacs reaches
//!   Fontconfig through `FcFontList (NULL, ...)`, whose `FcInitBringUptoDate`
//!   rebuilds the configuration at most once per `rescanInterval` (fonts.conf
//!   `<rescan>`, 30 s by default). The monitor takes over that duty. It
//!   disables the implicit rescan, runs the same check on the same schedule
//!   off the redisplay path, and publishes whenever the current configuration
//!   object is replaced, whoever replaced it.
//! - Windows: a background thread waits on the DirectWrite system font set's
//!   expiration event, which DirectWrite sets when fonts are installed,
//!   removed or updated.
//! - macOS: CoreText's registered-fonts notification, observed on the local
//!   center (process scope) and the distributed center (session and user
//!   scopes), publishes directly.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use cosmic_text::{WeightAxis, WeightAxisLookup};

#[cfg(any(target_os = "linux", windows, test))]
mod tracker;

#[cfg(target_os = "linux")]
#[path = "native_catalog/fontconfig_monitor.rs"]
mod platform;
#[cfg(target_os = "linux")]
pub(crate) use platform::ReferencedConfig;

#[cfg(windows)]
#[path = "native_catalog/directwrite_monitor.rs"]
mod platform;

#[cfg(target_os = "macos")]
#[path = "native_catalog/coretext_monitor.rs"]
mod platform;

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
#[path = "native_catalog/unmonitored.rs"]
mod platform;

#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontCatalogChange {
    Unchanged,
    Changed,
}

/// One value of the process's change counter: which publication a snapshot
/// or observer has seen. `0` is the counter's value before any native change
/// has been published.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Publication(u64);

impl Publication {
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Publication point for native catalog-change events. Only this module's
/// monitors publish.
///
/// The counter never carries cache-owning pointers across an OS callback or
/// thread. Each consumer keeps its own [`FontCatalogChangeCursor`], so one
/// consumer observing an event cannot consume it before another sees it. Any
/// number of notifications between two polls still becomes one typed change.
#[derive(Debug, Default)]
pub(crate) struct FontCatalogChangeCounter(AtomicU64);

impl FontCatalogChangeCounter {
    pub(crate) const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    pub(crate) fn mark_changed(&self) {
        self.0.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn current(&self) -> Publication {
        Publication(self.0.load(Ordering::Acquire))
    }

    pub(crate) fn cursor(&self) -> FontCatalogChangeCursor {
        FontCatalogChangeCursor {
            observed: self.current(),
        }
    }
}

/// One consumer's position in a change counter.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FontCatalogChangeCursor {
    observed: Publication,
}

impl FontCatalogChangeCursor {
    pub(crate) fn poll(&mut self, counter: &FontCatalogChangeCounter) -> FontCatalogChange {
        let current = counter.current();
        if current == self.observed {
            return FontCatalogChange::Unchanged;
        }
        self.observed = current;
        FontCatalogChange::Changed
    }
}

enum SnapshotSlot {
    Unbuilt,
    Built {
        publication: Publication,
        snapshot: CatalogSnapshot,
    },
}

/// One publication's catalog, with what is known about its faces.
///
/// The weight axes describe exactly this database's face ids, so the two
/// travel together: a font system copies the database and answers weight
/// axes from the same snapshot.
#[derive(Clone)]
pub(crate) struct CatalogSnapshot {
    pub(crate) database: Arc<fontdb::Database>,
    pub(crate) weight_axes: Arc<CatalogWeightAxes>,
}

/// The `wght` axis of every face of one snapshot, read once for the snapshot.
///
/// Weight matching ranks every face by weight distance, and a face's
/// distance depends on its axis. Unanswered, each font system reads each face
/// on its first ranking: one open, map and parse of every font file, per font
/// system. A snapshot's axes are instead read once, on a background thread
/// started when the snapshot is built. Until that sweep finishes this answers
/// nothing, and a font system reads the faces it needs as before.
#[derive(Debug, Default)]
pub(crate) struct CatalogWeightAxes(OnceLock<HashMap<fontdb::ID, WeightAxis>>);

impl CatalogWeightAxes {
    /// Read every face's axis, unless that has been done. A call made while
    /// another thread reads waits for that reading.
    pub(crate) fn sweep(&self, database: &fontdb::Database) {
        self.0.get_or_init(|| {
            let started = std::time::Instant::now();
            let axes: HashMap<_, _> = database
                .faces()
                .map(|face| {
                    let axis = database
                        .with_face_data(face.id, WeightAxis::of_face_data)
                        .unwrap_or(WeightAxis::Fixed);
                    (face.id, axis)
                })
                .collect();
            tracing::debug!(
                target: "font_catalog",
                faces = axes.len(),
                elapsed_us = started.elapsed().as_micros(),
                "font catalog weight axes read"
            );
            axes
        });
    }

    /// Read the axes on a new thread. If the thread cannot start, font
    /// systems read the faces they need themselves.
    fn sweep_in_background(self: &Arc<Self>, database: &Arc<fontdb::Database>) {
        let axes = Arc::clone(self);
        let database = Arc::clone(database);
        if let Err(error) = std::thread::Builder::new()
            .name("font-catalog-axes".into())
            .spawn(move || axes.sweep(&database))
        {
            tracing::debug!(target: "font_catalog", %error, "font catalog weight axes thread unavailable");
        }
    }
}

impl WeightAxisLookup for CatalogWeightAxes {
    fn weight_axis(&self, id: fontdb::ID) -> Option<WeightAxis> {
        self.0.get()?.get(&id).copied()
    }
}

/// One discovered catalog per change publication.
///
/// Discovery runs under the slot lock, so concurrent first users wait for one
/// discovery instead of repeating it. The publication is read before
/// discovery starts: a change published while discovery runs labels the
/// result with the older publication, and the next user discovers again.
/// A failed discovery is not stored, so the next user retries.
pub(crate) struct CatalogSnapshots<'a> {
    changes: &'a FontCatalogChangeCounter,
    slot: Mutex<SnapshotSlot>,
}

impl<'a> CatalogSnapshots<'a> {
    pub(crate) const fn new(changes: &'a FontCatalogChangeCounter) -> Self {
        Self {
            changes,
            slot: Mutex::new(SnapshotSlot::Unbuilt),
        }
    }

    /// The snapshot of the current publication, discovering it at most once.
    /// Building a snapshot starts reading its faces' weight axes.
    pub(crate) fn snapshot<E>(
        &self,
        discover: impl FnOnce() -> Result<fontdb::Database, E>,
    ) -> Result<CatalogSnapshot, E> {
        let mut slot = self.lock();
        let publication = self.changes.current();
        match &*slot {
            SnapshotSlot::Built {
                publication: built,
                snapshot,
            } if *built == publication => return Ok(snapshot.clone()),
            SnapshotSlot::Built { .. } | SnapshotSlot::Unbuilt => {}
        }
        let snapshot = CatalogSnapshot {
            database: Arc::new(discover()?),
            weight_axes: Arc::default(),
        };
        snapshot.weight_axes.sweep_in_background(&snapshot.database);
        *slot = SnapshotSlot::Built {
            publication,
            snapshot: snapshot.clone(),
        };
        Ok(snapshot)
    }

    /// The catalog of the current publication, discovering it at most once.
    pub(crate) fn database<E>(
        &self,
        discover: impl FnOnce() -> Result<fontdb::Database, E>,
    ) -> Result<Arc<fontdb::Database>, E> {
        self.snapshot(discover).map(|snapshot| snapshot.database)
    }

    fn lock(&self) -> MutexGuard<'_, SnapshotSlot> {
        // A panicking discovery stores nothing, so the slot stays coherent.
        self.slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Discover the current publication into the snapshots acquired on the worker
/// thread.
///
/// Acquiring the snapshots inside the worker guarantees the caller's thread
/// never blocks on native font-monitor initialization (such as Fontconfig's
/// `FcConfigReference` or DirectWrite's system font collection), while still
/// requiring the caller to prove the monitor started before reading the
/// publication counter. The worker takes the slot like any owner, so an owner
/// that arrives while it runs waits for this discovery instead of starting its
/// own, and every later owner of the same publication shares the result. The
/// handle yields what [`CatalogSnapshots::database`] returned; dropping it
/// detaches the thread.
pub(crate) fn spawn_discovery_ahead<E: Send + 'static>(
    acquire_snapshots: impl FnOnce() -> &'static CatalogSnapshots<'static> + Send + 'static,
    discover: impl FnOnce() -> Result<fontdb::Database, E> + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<Result<Arc<fontdb::Database>, E>>> {
    std::thread::Builder::new()
        .name("font-catalog-ahead".into())
        .spawn(move || {
            let started = std::time::Instant::now();
            let snapshots = acquire_snapshots();
            let database = snapshots.database(discover);
            tracing::debug!(
                target: "font_catalog",
                faces = database.as_ref().map(|database| database.len()).ok(),
                elapsed_us = started.elapsed().as_micros(),
                "font catalog discovered ahead of its first owner"
            );
            database
        })
}

/// The process's change counter. Its only publisher is the monitor inside
/// [`NativeCatalog`].
static CHANGES: FontCatalogChangeCounter = FontCatalogChangeCounter::new();
static CATALOG: OnceLock<NativeCatalog> = OnceLock::new();

/// The process's native font catalog under its running monitor.
///
/// The only value lives in a process static and is reachable only through
/// [`native_catalog`], and it owns the process's [`CatalogSnapshots`], so
/// reading or discovering a snapshot without first starting the monitor is
/// unrepresentable.
pub struct NativeCatalog {
    monitor: platform::Monitor,
    snapshots: CatalogSnapshots<'static>,
}

/// The process's native catalog, starting its monitor on first use.
///
/// The monitor records its baseline before this returns, so a change made
/// after any caller's first publication read is always published.
pub fn native_catalog() -> &'static NativeCatalog {
    CATALOG.get_or_init(|| NativeCatalog {
        monitor: platform::Monitor::start(&CHANGES),
        snapshots: CatalogSnapshots::new(&CHANGES),
    })
}

impl NativeCatalog {
    /// A new observer positioned at the current publication.
    #[must_use]
    pub fn observer(&'static self) -> CatalogObserver {
        CatalogObserver {
            catalog: self,
            cursor: CHANGES.cursor(),
        }
    }

    #[must_use]
    pub fn publication(&self) -> Publication {
        CHANGES.current()
    }

    /// Snapshot storage owned by `NativeCatalog`, proving the monitor started
    /// before any publication is read.
    fn snapshots(&'static self) -> &'static CatalogSnapshots<'static> {
        &self.snapshots
    }

    /// The current publication's snapshot, discovered at most once per
    /// publication for the whole process.
    pub(crate) fn snapshot<E>(
        &self,
        discover: impl FnOnce() -> Result<fontdb::Database, E>,
    ) -> Result<CatalogSnapshot, E> {
        self.snapshots.snapshot(discover)
    }

    /// Start discovering the current publication's catalog on a background
    /// thread without initializing the native monitor on the caller's thread;
    /// see [`spawn_discovery_ahead`].
    pub(crate) fn discover_ahead<E: Send + 'static>(
        discover: impl FnOnce() -> Result<fontdb::Database, E> + Send + 'static,
    ) -> std::io::Result<std::thread::JoinHandle<Result<Arc<fontdb::Database>, E>>> {
        spawn_discovery_ahead(|| native_catalog().snapshots(), discover)
    }

    /// Check the native catalog now instead of at the monitor's next
    /// scheduled rescan. Desktop components that watch font directories
    /// call this: GNOME's portal bumps `org.gnome.fontconfig` `serial`, and
    /// GTK answers it with the same check. A change it finds is published.
    #[cfg(target_os = "linux")]
    pub fn request_rescan(&self) {
        self.monitor.request_rescan();
    }

    fn refresh(&self) {
        self.monitor.refresh();
    }
}

/// One consumer's view of the native catalog's change publications.
///
/// Polling is one atomic load. All native freshness work happens in the
/// monitor, off the caller's thread.
#[derive(Debug)]
pub struct CatalogObserver {
    catalog: &'static NativeCatalog,
    cursor: FontCatalogChangeCursor,
}

impl Default for CatalogObserver {
    fn default() -> Self {
        native_catalog().observer()
    }
}

impl CatalogObserver {
    /// Whether a change was published since this observer last looked.
    pub fn poll(&mut self) -> FontCatalogChange {
        self.cursor.poll(&CHANGES)
    }

    /// Rebuild the native catalog now and publish one change, for explicit
    /// cache clears such as Lisp `(clear-font-cache)`. The change is consumed
    /// here and is still seen by every other observer.
    pub fn refresh(&mut self) -> FontCatalogChange {
        self.catalog.refresh();
        self.poll()
    }

    #[must_use]
    pub fn publication(&self) -> Publication {
        self.catalog.publication()
    }
}

impl std::fmt::Debug for NativeCatalog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeCatalog")
            .field("publication", &CHANGES.current())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "tests/native_catalog_test.rs"]
mod tests;
