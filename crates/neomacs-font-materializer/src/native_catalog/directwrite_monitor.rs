//! DirectWrite system font set monitor.
//!
//! GNU Emacs's w32font enumerates through GDI on every query and keeps no
//! catalog. DirectWrite caches its system collection, so a background thread
//! waits on the system font set's expiration event, which DirectWrite sets
//! when fonts are installed, removed or updated
//! (`IDWriteFontCollection3::GetExpirationEvent`, Windows 10 build 17134).
//! On an expiration it fetches the new system set and publishes when the
//! process's collection was replaced. Where the event is unavailable it
//! rechecks on Fontconfig's default interval instead.
//!
//! Every fetch passes `checkForUpdates = FALSE`. Without the check the
//! factory returns the font cache service's system set, which carries the
//! expiration event and follows installs on its own. With the check the
//! factory builds a collection of its own instead: it lists the same faces
//! in another order and has no expiration event, so one such fetch would
//! leave the monitor polling and reorder every family-less font search.
//!
//! Layout reads the collection through `dwrote`'s shared factory, which is
//! the factory this module uses (DirectWrite has one shared factory per
//! process), so both see one system set.

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection,
    IDWriteFontCollection3,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::{IUnknown, Interface, PCWSTR};

use super::FontCatalogChangeCounter;
use super::tracker::{CatalogSource, Tracker};

/// How often to recheck a system font set that has no usable expiration
/// event.
const RECHECK_INTERVAL: Duration = Duration::from_secs(30);

/// One system font collection object, held so that its identity cannot be
/// reused by a successor.
pub(crate) struct SystemCollection {
    collection: IDWriteFontCollection,
    identity: usize,
}

impl SystemCollection {
    fn new(collection: IDWriteFontCollection) -> Option<Self> {
        // COM identity is the `IUnknown` pointer.
        let identity = collection.cast::<IUnknown>().ok()?.as_raw() as usize;
        Some(Self {
            collection,
            identity,
        })
    }

    fn expiration(&self) -> Option<Expiration> {
        let collection = self.collection.cast::<IDWriteFontCollection3>().ok()?;
        // SAFETY: `collection` is a live system font set.
        let event = unsafe { collection.GetExpirationEvent() };
        (!event.is_invalid()).then_some(Expiration {
            identity: self.identity,
            event,
            _owner: collection,
        })
    }
}

impl PartialEq for SystemCollection {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

/// A system font set's expiration event. DirectWrite owns the handle and
/// keeps it valid while the set is referenced, so the handle lives exactly
/// as long as this value's reference to its owner.
struct Expiration {
    identity: usize,
    event: HANDLE,
    _owner: IDWriteFontCollection3,
}

/// The process's DirectWrite system font collection as a [`CatalogSource`].
pub(crate) struct DirectWriteSource {
    factory: IDWriteFactory,
}

impl DirectWriteSource {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: `DWriteCreateFactory` has no preconditions.
        let factory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        Ok(Self { factory })
    }

    /// The font cache service's system set; see the module documentation for
    /// why the update check stays off.
    fn system_collection(&self) -> Option<SystemCollection> {
        let mut collection = None;
        // SAFETY: `collection` receives one owned reference on success.
        match unsafe { self.factory.GetSystemFontCollection(&mut collection, false) } {
            Ok(()) => SystemCollection::new(collection?),
            Err(error) => {
                tracing::warn!(target: "font_catalog", %error, "DirectWrite system collection unavailable");
                None
            }
        }
    }
}

impl CatalogSource for DirectWriteSource {
    type Snapshot = SystemCollection;

    fn current(&self) -> Option<SystemCollection> {
        self.system_collection()
    }

    /// The font cache service keeps the system set current, so the factory's
    /// answer is already the up-to-date catalog.
    fn bring_up_to_date(&mut self) {}

    /// As above: an explicit refresh re-reads the system set and publishes,
    /// and there is no stale state of this module's own to rebuild.
    fn reload(&mut self) {}
}

/// A manual-reset event this module creates and closes.
struct OwnedEvent(HANDLE);

// SAFETY: a kernel event handle may be signalled, waited on and closed from
// any thread.
unsafe impl Send for OwnedEvent {}
// SAFETY: as above; `SetEvent` and waits are thread-safe.
unsafe impl Sync for OwnedEvent {}

impl OwnedEvent {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: an unnamed manual-reset event with default security.
        unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map(Self)
    }

    fn set(&self) {
        // SAFETY: `self.0` is a live event handle owned by `self`.
        if let Err(error) = unsafe { SetEvent(self.0) } {
            tracing::error!(target: "font_catalog", %error, "cannot stop the DirectWrite catalog monitor");
        }
    }
}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        // SAFETY: the one close of the handle `new` created.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Why the worker woke.
enum Wake {
    Stop,
    Expired,
    Recheck,
    Failed(windows::core::Error),
}

fn wait(stop: &OwnedEvent, expiration: Option<&Expiration>) -> Wake {
    let (handles, timeout) = match expiration {
        Some(expiration) => (vec![stop.0, expiration.event], INFINITE),
        None => (
            vec![stop.0],
            u32::try_from(RECHECK_INTERVAL.as_millis()).unwrap_or(INFINITE - 1),
        ),
    };
    // SAFETY: every handle is live for the wait: `stop` by its owner and the
    // expiration event by the font set reference `Expiration` holds.
    let woke = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
    match woke {
        index if index == WAIT_OBJECT_0 => Wake::Stop,
        index if index.0 == WAIT_OBJECT_0.0 + 1 => Wake::Expired,
        WAIT_TIMEOUT => Wake::Recheck,
        _ => Wake::Failed(windows::core::Error::from_thread()),
    }
}

struct Shared {
    tracker: Mutex<Tracker<DirectWriteSource>>,
    stop: OwnedEvent,
}

impl Shared {
    fn tracker(&self) -> MutexGuard<'_, Tracker<DirectWriteSource>> {
        // A panic inside a native call leaves the last observation in place,
        // and that observation is still a valid baseline.
        self.tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn run(&self, changes: &FontCatalogChangeCounter) {
        // The set whose expiration was already handled. If DirectWrite keeps
        // returning it, its event stays set, so wait on the timer instead.
        let mut handled: Option<usize> = None;
        loop {
            let expiration = self
                .tracker()
                .observed()
                .and_then(SystemCollection::expiration)
                .filter(|expiration| Some(expiration.identity) != handled);
            match wait(&self.stop, expiration.as_ref()) {
                Wake::Stop => return,
                Wake::Expired => {
                    handled = expiration.map(|expiration| expiration.identity);
                    // DirectWrite: handle the event by getting a new system
                    // set. The publication follows the replacement, so a set
                    // that has not been replaced yet is rechecked on the
                    // timer instead of being published twice.
                    let _ = self.tracker().rescan(changes);
                }
                Wake::Recheck => {
                    let _ = self.tracker().rescan(changes);
                }
                Wake::Failed(error) => {
                    tracing::error!(target: "font_catalog", %error, "DirectWrite catalog monitor stopped");
                    return;
                }
            }
        }
    }
}

enum Watch {
    Running {
        shared: Arc<Shared>,
        worker: Option<JoinHandle<()>>,
    },
    Unavailable,
}

/// Owns the monitor thread. Dropping the monitor stops and joins it.
pub(crate) struct Monitor {
    changes: &'static FontCatalogChangeCounter,
    watch: Watch,
}

impl Monitor {
    pub(crate) fn start(changes: &'static FontCatalogChangeCounter) -> Self {
        let watch = match (DirectWriteSource::new(), OwnedEvent::new()) {
            (Ok(source), Ok(stop)) => {
                let shared = Arc::new(Shared {
                    tracker: Mutex::new(Tracker::new(source)),
                    stop,
                });
                let worker = std::thread::Builder::new()
                    .name("font-catalog-monitor".into())
                    .spawn({
                        let shared = Arc::clone(&shared);
                        move || shared.run(changes)
                    })
                    .inspect_err(|error| {
                        tracing::warn!(target: "font_catalog", %error, "DirectWrite catalog monitor thread unavailable");
                    })
                    .ok();
                Watch::Running { shared, worker }
            }
            (Err(error), _) | (_, Err(error)) => {
                tracing::warn!(target: "font_catalog", %error, "DirectWrite catalog monitor unavailable; only explicit refreshes publish");
                Watch::Unavailable
            }
        };
        Self { changes, watch }
    }

    /// Re-read the system set and publish one change.
    pub(crate) fn refresh(&self) {
        match &self.watch {
            Watch::Running { shared, .. } => shared.tracker().refresh(self.changes),
            Watch::Unavailable => self.changes.mark_changed(),
        }
    }

    #[cfg(test)]
    fn observed_identity(&self) -> Option<usize> {
        match &self.watch {
            Watch::Running { shared, .. } => shared
                .tracker()
                .observed()
                .map(|collection| collection.identity),
            Watch::Unavailable => None,
        }
    }

    #[cfg(test)]
    fn has_expiration_event(&self) -> bool {
        match &self.watch {
            Watch::Running { shared, .. } => shared
                .tracker()
                .observed()
                .and_then(SystemCollection::expiration)
                .is_some(),
            Watch::Unavailable => false,
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let Watch::Running { shared, worker } = &mut self.watch else {
            return;
        };
        shared.stop.set();
        if let Some(worker) = worker.take()
            && worker.join().is_err()
        {
            tracing::error!(target: "font_catalog", "DirectWrite catalog monitor panicked");
        }
    }
}

/// The address of the process's shared DirectWrite factory, for the test
/// that pins the one-factory assumption above.
#[cfg(test)]
fn shared_factory_identity() -> usize {
    // SAFETY: `DWriteCreateFactory` has no preconditions.
    let factory: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
        .expect("shared DirectWrite factory");
    let unknown: IUnknown = factory.cast().expect("IUnknown");
    unknown.as_raw() as usize
}

#[cfg(test)]
#[path = "tests/directwrite_monitor_test.rs"]
mod tests;
