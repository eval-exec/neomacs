#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use fontconfig_sys as fc;

use super::{FontconfigSource, Monitor, ReferencedConfig, RescanSchedule};
use crate::native_catalog::tracker::Tracker;
use crate::native_catalog::{FontCatalogChange, FontCatalogChangeCounter};

/// A private font directory installed as the process's current Fontconfig
/// configuration, with `<rescan>` set to the given number of seconds. Each
/// nextest test runs in its own process, so replacing the current
/// configuration affects only this test.
struct CurrentConfig {
    fonts: PathBuf,
    config: ReferencedConfig,
    _directory: tempfile::TempDir,
}

impl CurrentConfig {
    fn install(rescan_seconds: u32) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let fonts = directory.path().join("fonts");
        let cache = directory.path().join("cache");
        fs::create_dir(&fonts).unwrap();
        fs::create_dir(&cache).unwrap();
        let pinned = neomacs_test_fonts::dejavu_2_37();
        fs::copy(pinned.mono_regular(), fonts.join("mono.ttf")).unwrap();
        let text = CString::new(format!(
            "<fontconfig><dir>{}</dir><cachedir>{}</cachedir>\
             <rescan><int>{rescan_seconds}</int></rescan></fontconfig>",
            xml(&fonts),
            xml(&cache),
        ))
        .unwrap();
        unsafe extern "C" {
            fn FcConfigParseAndLoadFromMemory(
                config: *mut fc::FcConfig,
                buffer: *const fc::FcChar8,
                complain: fc::FcBool,
            ) -> fc::FcBool;
        }
        // SAFETY: the new configuration is owned here until `ReferencedConfig`
        // takes the creation reference; Fontconfig copies the XML.
        let config = NonNull::new(unsafe { fc::FcConfigCreate() }).unwrap();
        unsafe {
            assert_ne!(
                FcConfigParseAndLoadFromMemory(config.as_ptr(), text.as_ptr().cast(), 1),
                0
            );
            assert_ne!(fc::FcConfigBuildFonts(config.as_ptr()), 0);
            assert_ne!(fc::FcConfigSetCurrent(config.as_ptr()), 0);
        }
        Self {
            fonts,
            config: ReferencedConfig(config),
            _directory: directory,
        }
    }

    /// Add a font once the configuration's creation second has passed:
    /// Fontconfig compares directory times with one-second resolution.
    fn install_font(&self) {
        std::thread::sleep(Duration::from_millis(1100));
        let pinned = neomacs_test_fonts::dejavu_2_37();
        fs::copy(pinned.sans_regular(), self.fonts.join("sans.ttf")).unwrap();
    }

    fn is_current(&self) -> bool {
        ReferencedConfig::current().as_ref() == Some(&self.config)
    }
}

fn xml(path: &Path) -> String {
    path.to_str()
        .unwrap()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
}

/// The query GNU Emacs's ftfont.c makes: `FcFontList` on the null (current)
/// configuration.
fn list_current_configuration() {
    // SAFETY: each object is created, used once and destroyed here.
    unsafe {
        let pattern = fc::FcPatternCreate();
        let objects = fc::FcObjectSetCreate();
        let fonts = fc::FcFontList(std::ptr::null_mut(), pattern, objects);
        assert!(!fonts.is_null());
        fc::FcFontSetDestroy(fonts);
        fc::FcObjectSetDestroy(objects);
        fc::FcPatternDestroy(pattern);
    }
}

fn rescan_interval(config: &ReferencedConfig) -> i32 {
    // SAFETY: `config` holds a reference for the call.
    unsafe { fc::FcConfigGetRescanInterval(config.as_ptr()) }
}

#[test]
fn a_font_install_fontconfig_would_absorb_inside_a_query_is_still_published() {
    let fixture = CurrentConfig::install(1);
    let changes = FontCatalogChangeCounter::new();
    let mut tracker = Tracker::new(FontconfigSource::default());
    assert_eq!(
        tracker.source().schedule(),
        RescanSchedule::Every(Duration::from_secs(1))
    );
    assert_eq!(
        rescan_interval(&fixture.config),
        0,
        "the monitor owns the duty"
    );

    fixture.install_font();
    // The one-second interval has passed, so without the monitor this query
    // would rebuild the configuration itself and leave nothing to publish.
    std::thread::sleep(Duration::from_millis(1100));
    list_current_configuration();
    assert!(
        fixture.is_current(),
        "a query must not replace the configuration behind the monitor"
    );

    assert_eq!(tracker.rescan(&changes), FontCatalogChange::Changed);
    assert!(!fixture.is_current());
    assert_eq!(changes.current().get(), 1);
    let reloaded = ReferencedConfig::current().unwrap();
    assert_eq!(
        rescan_interval(&reloaded),
        0,
        "a reloaded configuration's duty is taken before it becomes current"
    );
    assert_eq!(tracker.rescan(&changes), FontCatalogChange::Unchanged);
}

#[test]
fn the_monitor_thread_publishes_a_font_install_on_the_configured_schedule() {
    let fixture = CurrentConfig::install(1);
    // Install before the first scheduled check. Fontconfig misses a change
    // made in the same second as a check it answered, for GNU Emacs as well.
    fixture.install_font();
    let changes: &'static FontCatalogChangeCounter =
        Box::leak(Box::new(FontCatalogChangeCounter::new()));
    let monitor = Monitor::start(changes);
    assert_eq!(
        monitor.schedule(),
        RescanSchedule::Every(Duration::from_secs(1))
    );
    assert_eq!(
        changes.current().get(),
        0,
        "nothing is published before the schedule"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while changes.current().get() == 0 {
        assert!(Instant::now() < deadline, "no publication within 10 s");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!fixture.is_current());

    let stopping = Instant::now();
    drop(monitor);
    assert!(
        stopping.elapsed() < Duration::from_secs(5),
        "dropping the monitor stops its thread without waiting for a rescan"
    );
}

#[test]
fn a_disabled_schedule_is_kept_and_an_explicit_refresh_still_publishes_once() {
    let fixture = CurrentConfig::install(0);
    let changes: &'static FontCatalogChangeCounter =
        Box::leak(Box::new(FontCatalogChangeCounter::new()));
    let monitor = Monitor::start(changes);
    assert_eq!(monitor.schedule(), RescanSchedule::Disabled);

    monitor.refresh();
    assert_eq!(changes.current().get(), 1);
    assert!(
        !fixture.is_current(),
        "the refresh rebuilt the configuration"
    );
}

#[test]
fn a_requested_rescan_runs_without_waiting_for_the_schedule() {
    let fixture = CurrentConfig::install(0);
    fixture.install_font();
    let changes: &'static FontCatalogChangeCounter =
        Box::leak(Box::new(FontCatalogChangeCounter::new()));
    let monitor = Monitor::start(changes);
    assert_eq!(monitor.schedule(), RescanSchedule::Disabled);

    monitor.request_rescan();
    let deadline = Instant::now() + Duration::from_secs(5);
    while changes.current().get() == 0 {
        assert!(
            Instant::now() < deadline,
            "the requested rescan published nothing"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!fixture.is_current());
}
