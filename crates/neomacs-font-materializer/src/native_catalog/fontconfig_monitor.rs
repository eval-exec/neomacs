//! Fontconfig catalog monitor.
//!
//! Fontconfig has no change callback. GNU Emacs relies on the rescan built
//! into `FcFontList (NULL, ...)`: `FcInitBringUptoDate` checks the
//! configuration's files and font directories at most once per
//! `rescanInterval` seconds (fonts.conf `<rescan>`, 30 by default) and
//! replaces the configuration when they changed.
//!
//! That rescan runs inside whichever query happens to be first after the
//! interval, and the replaced configuration is up to date, so a caller that
//! only asks `FcConfigUptoDate` never learns about the change. This monitor
//! therefore takes over the duty. Each configuration it adopts gets an
//! interval of zero, which disables the implicit rescan. A background thread
//! runs the same check on the configured schedule, and the [`Tracker`]
//! publishes whenever the current configuration object is replaced.

use std::ffi::c_int;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use fontconfig_sys as fc;

use super::FontCatalogChangeCounter;
use super::tracker::{CatalogSource, Tracker};

/// How often Fontconfig's inputs are checked, from fonts.conf `<rescan>`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RescanSchedule {
    /// `<rescan>0</rescan>`: Fontconfig never rescans on its own.
    Disabled,
    Every(Duration),
}

impl RescanSchedule {
    /// Fontconfig's default when no configuration has been adopted yet.
    const FONTCONFIG_DEFAULT: Self = Self::Every(Duration::from_secs(30));

    fn from_interval(seconds: c_int) -> Self {
        match u64::try_from(seconds) {
            Ok(0) | Err(_) => Self::Disabled,
            Ok(seconds) => Self::Every(Duration::from_secs(seconds)),
        }
    }
}

/// An owned reference to one Fontconfig configuration.
#[derive(Debug)]
pub(crate) struct ReferencedConfig(NonNull<fc::FcConfig>);

// SAFETY: Fontconfig reference-counts configurations atomically, and this
// owner only passes the pointer to Fontconfig's thread-safe configuration
// entry points. The reference may be released on any thread.
unsafe impl Send for ReferencedConfig {}

impl ReferencedConfig {
    /// The process's current configuration, initializing Fontconfig if this
    /// is its first use.
    pub(crate) fn current() -> Option<Self> {
        // SAFETY: a null argument means "reference the current configuration".
        unsafe { Self::of(std::ptr::null_mut()) }
    }

    /// Reference CONFIG, or the current configuration when it is null.
    ///
    /// # Safety
    /// A non-null CONFIG must be a live configuration.
    pub(crate) unsafe fn of(config: *mut fc::FcConfig) -> Option<Self> {
        // SAFETY: CONFIG is null or live (caller). The returned reference
        // stays valid until the matching `FcConfigDestroy` in `Drop`.
        NonNull::new(unsafe { fc::FcConfigReference(config) }).map(Self)
    }

    pub(crate) fn as_ptr(&self) -> *mut fc::FcConfig {
        self.0.as_ptr()
    }

    /// Take over this configuration's rescan duty: return its schedule and
    /// disable Fontconfig's implicit rescan for it.
    fn take_rescan_duty(&self) -> RescanSchedule {
        // SAFETY: `self` holds a reference for both calls.
        let interval = unsafe { fc::FcConfigGetRescanInterval(self.as_ptr()) };
        unsafe { fc::FcConfigSetRescanInterval(self.as_ptr(), 0) };
        RescanSchedule::from_interval(interval)
    }
}

impl PartialEq for ReferencedConfig {
    fn eq(&self, other: &Self) -> bool {
        // Both references keep their configuration alive, so equal addresses
        // name the same configuration object.
        self.0 == other.0
    }
}

impl Drop for ReferencedConfig {
    fn drop(&mut self) {
        // SAFETY: the one release matching the reference this owner holds.
        unsafe { fc::FcConfigDestroy(self.as_ptr()) };
    }
}

/// The process's current Fontconfig configuration as a [`CatalogSource`].
#[derive(Debug)]
pub(crate) struct FontconfigSource {
    schedule: RescanSchedule,
    /// The configuration the last [`CatalogSource::reload`] made current,
    /// until it is adopted. Its duty is already taken and its schedule
    /// already recorded, so adoption must not read its zeroed interval.
    reloaded: Option<ReferencedConfig>,
}

impl Default for FontconfigSource {
    fn default() -> Self {
        Self {
            schedule: RescanSchedule::FONTCONFIG_DEFAULT,
            reloaded: None,
        }
    }
}

impl FontconfigSource {
    pub(crate) fn schedule(&self) -> RescanSchedule {
        self.schedule
    }
}

impl CatalogSource for FontconfigSource {
    type Snapshot = ReferencedConfig;

    fn current(&self) -> Option<ReferencedConfig> {
        ReferencedConfig::current()
    }

    fn bring_up_to_date(&mut self) {
        let Some(current) = ReferencedConfig::current() else {
            return;
        };
        // SAFETY: `current` holds a reference for the call.
        let up_to_date = unsafe { fc::FcConfigUptoDate(current.as_ptr()) } != 0;
        drop(current);
        if !up_to_date {
            self.reload();
        }
    }

    /// `FcInitReinitialize`, with the rescan duty taken over before the new
    /// configuration becomes visible to any other thread.
    fn reload(&mut self) {
        // SAFETY: returns a new configuration that this function owns, or null.
        let Some(fresh) = NonNull::new(unsafe { fc::FcInitLoadConfigAndFonts() }) else {
            tracing::warn!(target: "font_catalog", "Fontconfig catalog reload failed");
            return;
        };
        let fresh = ReferencedConfig(fresh);
        let schedule = fresh.take_rescan_duty();
        // SAFETY: `fresh` is a complete configuration. `FcConfigSetCurrent`
        // takes its own reference, and `fresh` keeps ours until adoption.
        if unsafe { fc::FcConfigSetCurrent(fresh.as_ptr()) } == 0 {
            tracing::warn!(target: "font_catalog", "Fontconfig rejected the reloaded catalog");
            return;
        }
        self.schedule = schedule;
        self.reloaded = Some(fresh);
    }

    /// A configuration built elsewhere is already visible to other threads.
    /// Fontconfig reads `rescanInterval` without synchronization, so this
    /// store has the same ordering as any `FcConfigSetRescanInterval` call
    /// made on a live configuration. It happens once per foreign
    /// configuration, normally only for the one `FcInit` built at startup.
    fn adopt(&mut self, config: &ReferencedConfig) {
        match self.reloaded.take() {
            Some(reloaded) if reloaded == *config => {}
            Some(_) | None => self.schedule = config.take_rescan_duty(),
        }
    }
}

/// What the worker should do when it next wakes. Later variants take
/// precedence over earlier ones when several arrive before it wakes.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Signal {
    /// Nothing: a timed-out wait means a scheduled rescan is due.
    Idle,
    /// The schedule may have changed. Wait again without rescanning.
    Reschedule,
    /// A desktop component reported a font change: rescan now.
    Rescan,
    Stop,
}

struct Shared {
    tracker: Mutex<Tracker<FontconfigSource>>,
    signal: Mutex<Signal>,
    wake: Condvar,
}

impl Shared {
    fn tracker(&self) -> MutexGuard<'_, Tracker<FontconfigSource>> {
        // A panic inside a native call leaves the last observation in place,
        // and that observation is still a valid baseline.
        self.tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn signal(&self) -> MutexGuard<'_, Signal> {
        self.signal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn send(&self, signal: Signal) {
        let mut pending = self.signal();
        *pending = (*pending).max(signal);
        self.wake.notify_all();
    }

    fn run(&self, changes: &FontCatalogChangeCounter) {
        loop {
            let schedule = self.tracker().source().schedule();
            let pending = self.signal();
            let idle = |signal: &mut Signal| *signal == Signal::Idle;
            let mut pending = match schedule {
                RescanSchedule::Disabled => self
                    .wake
                    .wait_while(pending, idle)
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
                RescanSchedule::Every(period) => {
                    self.wake
                        .wait_timeout_while(pending, period, idle)
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .0
                }
            };
            match std::mem::replace(&mut *pending, Signal::Idle) {
                Signal::Stop => return,
                Signal::Reschedule => continue,
                Signal::Rescan | Signal::Idle => {}
            }
            drop(pending);
            let _ = self.tracker().rescan(changes);
        }
    }
}

/// Owns the monitor thread. Dropping the monitor stops and joins it.
pub(crate) struct Monitor {
    shared: Arc<Shared>,
    changes: &'static FontCatalogChangeCounter,
    worker: Option<JoinHandle<()>>,
}

impl Monitor {
    pub(crate) fn start(changes: &'static FontCatalogChangeCounter) -> Self {
        let shared = Arc::new(Shared {
            tracker: Mutex::new(Tracker::new(FontconfigSource::default())),
            signal: Mutex::new(Signal::Idle),
            wake: Condvar::new(),
        });
        let worker = std::thread::Builder::new()
            .name("font-catalog-monitor".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || shared.run(changes)
            })
            .inspect_err(|error| {
                tracing::warn!(
                    target: "font_catalog",
                    %error,
                    "Fontconfig catalog monitor unavailable; only explicit refreshes publish"
                );
            })
            .ok();
        Self {
            shared,
            changes,
            worker,
        }
    }

    /// Rebuild the configuration now and publish one change.
    pub(crate) fn refresh(&self) {
        self.shared.tracker().refresh(self.changes);
        // The rebuilt configuration may carry a different `<rescan>`.
        self.shared.send(Signal::Reschedule);
    }

    /// Rescan now instead of at the next scheduled check, for desktop
    /// notices such as GNOME's portal `org.gnome.fontconfig` serial.
    pub(crate) fn request_rescan(&self) {
        self.shared.send(Signal::Rescan);
    }

    #[cfg(test)]
    pub(crate) fn schedule(&self) -> RescanSchedule {
        self.shared.tracker().source().schedule()
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.shared.send(Signal::Stop);
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!(target: "font_catalog", "Fontconfig catalog monitor panicked");
        }
    }
}

#[cfg(test)]
#[path = "tests/fontconfig_monitor_test.rs"]
mod tests;
