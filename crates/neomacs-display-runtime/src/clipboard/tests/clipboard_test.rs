use super::*;
use neomacs_display_protocol::SelectionOwner;
use std::collections::HashMap;

#[derive(Default)]
struct MemoryClipboard {
    selections: HashMap<ClipboardSelection, String>,
}

struct BlockingClipboard {
    started: Sender<()>,
    release: Receiver<()>,
}

struct BlockingDropClipboard {
    drop_started: Sender<()>,
    release_drop: Receiver<()>,
}

struct ExpiringClipboard {
    read_started: Sender<()>,
    release_read: Receiver<()>,
    writes: Sender<Option<String>>,
}

impl ClipboardBackend for MemoryClipboard {
    fn set_text(
        &mut self,
        selection: ClipboardSelection,
        text: Option<&str>,
    ) -> Result<(), String> {
        if let Some(text) = text {
            self.selections.insert(selection, text.to_owned());
        } else {
            self.selections.remove(&selection);
        }
        Ok(())
    }

    fn text(&mut self, selection: ClipboardSelection) -> Result<text_policy::TextRead, String> {
        Ok(match self.selections.get(&selection) {
            Some(text) => text_policy::TextRead::Text(SelectionValue::Decoded(text.clone())),
            None => text_policy::TextRead::NoSelection,
        })
    }

    fn owner(&mut self, selection: ClipboardSelection) -> Result<SelectionOwner, String> {
        Ok(if self.selections.contains_key(&selection) {
            SelectionOwner::ThisProcess
        } else {
            SelectionOwner::None
        })
    }
}

impl ClipboardBackend for BlockingClipboard {
    fn set_text(
        &mut self,
        _selection: ClipboardSelection,
        _text: Option<&str>,
    ) -> Result<(), String> {
        Ok(())
    }

    fn text(&mut self, _selection: ClipboardSelection) -> Result<text_policy::TextRead, String> {
        self.started.send(()).unwrap();
        self.release.recv().unwrap();
        Ok(text_policy::TextRead::Text(SelectionValue::decoded(
            "released",
        )))
    }

    fn owner(&mut self, _selection: ClipboardSelection) -> Result<SelectionOwner, String> {
        Ok(SelectionOwner::Unknown)
    }
}

impl ClipboardBackend for BlockingDropClipboard {
    fn set_text(
        &mut self,
        _selection: ClipboardSelection,
        _text: Option<&str>,
    ) -> Result<(), String> {
        Ok(())
    }

    fn text(&mut self, _selection: ClipboardSelection) -> Result<text_policy::TextRead, String> {
        Ok(text_policy::TextRead::NoSelection)
    }

    fn owner(&mut self, _selection: ClipboardSelection) -> Result<SelectionOwner, String> {
        Ok(SelectionOwner::Unknown)
    }
}

impl Drop for BlockingDropClipboard {
    fn drop(&mut self) {
        self.drop_started.send(()).unwrap();
        self.release_drop.recv().unwrap();
    }
}

impl ClipboardBackend for ExpiringClipboard {
    fn set_text(
        &mut self,
        _selection: ClipboardSelection,
        text: Option<&str>,
    ) -> Result<(), String> {
        self.writes.send(text.map(str::to_owned)).unwrap();
        Ok(())
    }

    fn text(&mut self, _selection: ClipboardSelection) -> Result<text_policy::TextRead, String> {
        self.read_started.send(()).unwrap();
        self.release_read.recv().unwrap();
        Ok(text_policy::TextRead::NoSelection)
    }

    fn owner(&mut self, _selection: ClipboardSelection) -> Result<SelectionOwner, String> {
        Ok(SelectionOwner::Unknown)
    }
}

fn set_text(
    service: &ClipboardService,
    selection: ClipboardSelection,
    text: Option<&str>,
) -> Result<(), String> {
    let (reply, result) = crossbeam_channel::bounded(1);
    service.submit(ClipboardCommand::SetText {
        selection,
        text: text.map(str::to_owned),
        expires_at: std::time::Instant::now() + Duration::from_secs(5),
        reply,
    });
    result.recv().unwrap()
}

fn text(
    service: &ClipboardService,
    selection: ClipboardSelection,
) -> Result<Option<SelectionValue>, String> {
    let (reply, result) = crossbeam_channel::bounded(1);
    service.submit(ClipboardCommand::GetText {
        selection,
        expires_at: std::time::Instant::now() + Duration::from_secs(5),
        reply,
    });
    result.recv().unwrap()
}

fn owner(
    service: &ClipboardService,
    selection: ClipboardSelection,
) -> Result<SelectionOwner, String> {
    let (reply, result) = crossbeam_channel::bounded(1);
    service.submit(ClipboardCommand::GetOwnership {
        selection,
        expires_at: std::time::Instant::now() + Duration::from_secs(5),
        reply,
    });
    result.recv().unwrap()
}

#[test]
fn service_keeps_clipboard_and_primary_distinct_and_can_clear_them() {
    let service = ClipboardService::with_backend(MemoryClipboard::default());

    set_text(&service, ClipboardSelection::Clipboard, Some("copied")).unwrap();
    set_text(&service, ClipboardSelection::Primary, Some("selected")).unwrap();
    assert_eq!(
        text(&service, ClipboardSelection::Clipboard).unwrap(),
        Some(SelectionValue::decoded("copied"))
    );
    assert_eq!(
        text(&service, ClipboardSelection::Primary).unwrap(),
        Some(SelectionValue::decoded("selected"))
    );

    set_text(&service, ClipboardSelection::Clipboard, None).unwrap();
    assert_eq!(text(&service, ClipboardSelection::Clipboard).unwrap(), None);
    assert_eq!(
        text(&service, ClipboardSelection::Primary).unwrap(),
        Some(SelectionValue::decoded("selected"))
    );
}

#[test]
fn service_reports_empty_primary_as_owned_until_it_is_disowned() {
    let service = ClipboardService::with_backend(MemoryClipboard::default());

    assert_eq!(
        owner(&service, ClipboardSelection::Primary).unwrap(),
        SelectionOwner::None
    );

    set_text(&service, ClipboardSelection::Primary, Some("")).unwrap();
    assert_eq!(
        text(&service, ClipboardSelection::Primary).unwrap(),
        Some(SelectionValue::decoded(""))
    );
    assert_eq!(
        owner(&service, ClipboardSelection::Primary).unwrap(),
        SelectionOwner::ThisProcess
    );

    set_text(&service, ClipboardSelection::Primary, None).unwrap();
    assert_eq!(
        owner(&service, ClipboardSelection::Primary).unwrap(),
        SelectionOwner::None
    );
}

#[test]
fn submitting_a_slow_native_read_never_blocks_the_caller() {
    let (started, has_started) = crossbeam_channel::bounded(1);
    let (release, may_finish) = crossbeam_channel::bounded(1);
    let service = ClipboardService::with_backend(BlockingClipboard {
        started,
        release: may_finish,
    });
    let (reply, result) = crossbeam_channel::bounded(1);

    service.submit(ClipboardCommand::GetText {
        selection: ClipboardSelection::Clipboard,
        expires_at: std::time::Instant::now() + Duration::from_secs(5),
        reply,
    });

    has_started.recv().unwrap();
    assert_eq!(
        result.try_recv(),
        Err(crossbeam_channel::TryRecvError::Empty)
    );
    release.send(()).unwrap();
    assert_eq!(
        result.recv().unwrap(),
        Ok(Some(SelectionValue::decoded("released")))
    );
}

#[test]
fn service_shutdown_is_bounded_even_when_native_backend_drop_stalls() {
    let (drop_started, has_started) = crossbeam_channel::bounded(1);
    let (release_drop, may_finish) = crossbeam_channel::bounded(1);
    let service = ClipboardService::with_backend(BlockingDropClipboard {
        drop_started,
        release_drop: may_finish,
    });

    let started = std::time::Instant::now();
    drop(service);

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "clipboard shutdown must not hang the display event loop"
    );
    has_started.recv().unwrap();
    release_drop.send(()).unwrap();
}

#[test]
fn mutation_that_expires_behind_a_slow_read_is_never_executed() {
    let (read_started, has_started) = crossbeam_channel::bounded(1);
    let (release_read, may_finish) = crossbeam_channel::bounded(1);
    let (writes, recorded_writes) = crossbeam_channel::unbounded();
    let service = ClipboardService::with_backend(ExpiringClipboard {
        read_started,
        release_read: may_finish,
        writes,
    });
    let (read_reply, read_result) = crossbeam_channel::bounded(1);
    service.submit(ClipboardCommand::GetText {
        selection: ClipboardSelection::Clipboard,
        expires_at: std::time::Instant::now() + Duration::from_secs(5),
        reply: read_reply,
    });
    has_started.recv().unwrap();

    let (set_reply, set_result) = crossbeam_channel::bounded(1);
    service.submit(ClipboardCommand::SetText {
        selection: ClipboardSelection::Clipboard,
        text: Some("must not be published".to_owned()),
        expires_at: std::time::Instant::now(),
        reply: set_reply,
    });
    release_read.send(()).unwrap();

    assert_eq!(read_result.recv().unwrap(), Ok(None));
    assert_eq!(
        set_result.recv().unwrap(),
        Err("clipboard request expired before execution".to_owned())
    );
    assert_eq!(
        recorded_writes.try_recv(),
        Err(crossbeam_channel::TryRecvError::Empty)
    );
}

#[test]
fn private_selection_round_trips_owned_and_vacant_states() {
    let mut selection = PrivateSelection::default();
    assert_eq!(selection.load(), text_policy::TextRead::NoSelection);
    assert_eq!(selection.owner(), SelectionOwner::None);

    selection.store(Some("selected"));
    assert_eq!(
        selection.load(),
        text_policy::TextRead::Text(SelectionValue::decoded("selected"))
    );
    assert_eq!(selection.owner(), SelectionOwner::ThisProcess);

    selection.store(Some(""));
    assert_eq!(
        selection.load(),
        text_policy::TextRead::Text(SelectionValue::decoded(""))
    );
    assert_eq!(selection.owner(), SelectionOwner::ThisProcess);

    selection.store(Some("reselected"));
    assert_eq!(
        selection.load(),
        text_policy::TextRead::Text(SelectionValue::decoded("reselected"))
    );
    assert_eq!(selection.owner(), SelectionOwner::ThisProcess);

    selection.store(None);
    assert_eq!(selection.load(), text_policy::TextRead::NoSelection);
    assert_eq!(selection.owner(), SelectionOwner::None);
}

/// The render thread routes PRIMARY to [`PrivateSelection`] exactly when the
/// compositor advertises no primary-selection protocol, as Weston does. The
/// live Weston row exercises that routing; this row pins the registry
/// predicate and the process-local contract.
#[cfg(target_os = "linux")]
#[test]
fn process_local_primary_contract_when_the_protocol_is_absent() {
    let weston_globals = [
        "wl_compositor",
        "wl_data_device_manager",
        "wl_seat",
        "xdg_wm_base",
    ];
    let sway_globals = [
        "wl_compositor",
        "wl_data_device_manager",
        "wl_seat",
        "zwp_primary_selection_device_manager_v1",
        "ext_data_control_manager_v1",
    ];
    assert!(!wayland_data_control::globals_advertise_primary_selection(
        weston_globals
    ));
    assert!(wayland_data_control::globals_advertise_primary_selection(
        sway_globals
    ));

    let mut selection = PrivateSelection::default();
    assert_eq!(selection.owner(), SelectionOwner::None);
    assert_eq!(selection.load(), text_policy::TextRead::NoSelection);
    selection.store(Some("old"));
    assert_eq!(
        selection.load(),
        text_policy::TextRead::Text(SelectionValue::decoded("old"))
    );
    assert_eq!(selection.owner(), SelectionOwner::ThisProcess);
    selection.store(None);
    assert_eq!(selection.load(), text_policy::TextRead::NoSelection);
    assert_eq!(selection.owner(), SelectionOwner::None);
}

/// GNU's NS port keeps PRIMARY in a private pasteboard instead of
/// rejecting it (emacs-31.0.90 src/nsselect.m:56, :547), so every
/// region deactivation under `select-active-regions` must succeed here.
/// Only PRIMARY is touched: the system CLIPBOARD is left alone.
#[cfg(not(target_os = "linux"))]
#[test]
fn arboard_backend_keeps_primary_in_process_local_state() {
    let mut backend = ArboardClipboard::new().expect("system clipboard should open");

    backend
        .set_text(ClipboardSelection::Primary, Some("selected"))
        .expect("PRIMARY store must not fail on this platform");
    assert_eq!(
        backend.text(ClipboardSelection::Primary),
        Ok(text_policy::TextRead::Text(SelectionValue::decoded(
            "selected"
        )))
    );

    backend
        .set_text(ClipboardSelection::Primary, None)
        .expect("PRIMARY disown must not fail on this platform");
    assert_eq!(
        backend.text(ClipboardSelection::Primary),
        Ok(text_policy::TextRead::NoSelection)
    );
}

/// The Windows `cfg_select` arm must not call arboard. A second owner
/// breaks `w32select`'s sequence-number tracking.
#[test]
fn windows_clipboard_arm_does_not_call_arboard() {
    let source = include_str!("../../clipboard.rs");
    assert!(
        windows_cfg_arm_os_calls(source).is_empty(),
        "windows clipboard arm calls the OS clipboard: {:?}",
        windows_cfg_arm_os_calls(source)
    );
    let leak = "target_os = \"windows\" => { self.clipboard.set_text(text.to_owned()) }\n_ => {}";
    assert_eq!(windows_cfg_arm_os_calls(leak), vec!["set_text".to_string()]);
}

fn windows_cfg_arm_os_calls(source: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let mut in_windows = false;
    for line in source.lines() {
        let trimmed = line.trim_start();
        if in_windows
            && (trimmed.starts_with("target_os =") || trimmed.starts_with("_ =>"))
            && !trimmed.contains("windows")
        {
            in_windows = false;
        }
        if trimmed.contains("target_os = \"windows\" =>") {
            in_windows = true;
        }
        if !in_windows {
            continue;
        }
        for needle in ["set_text(", "get_text(", ".clear(", "Clipboard::new"] {
            if line.contains(needle) {
                let name = needle.trim_end_matches('(').trim_start_matches('.');
                hits.push(name.to_string());
            }
        }
    }
    hits
}

#[test]
fn sequence_write_cache_skips_only_identical_unmodified_writes() {
    let mut cache = SequenceWriteCache::<isize, String>::default();
    assert!(!cache.is_unchanged(Some(10), "hello"));
    assert!(!cache.is_unchanged(None, "hello"));

    cache.record(Some(10), "hello".to_owned());
    assert!(cache.is_unchanged(Some(10), "hello"));
    // Different text must write even with matching sequence.
    assert!(!cache.is_unchanged(Some(10), "world"));
    // Foreign pasteboard update (incremented changeCount) invalidates dedup.
    assert!(!cache.is_unchanged(Some(11), "hello"));
    // Unavailable sequence (e.g. daemon/launchd NULL pasteboard) never dedups.
    assert!(!cache.is_unchanged(None, "hello"));

    cache.record(None, "hello".to_owned());
    assert!(!cache.is_unchanged(Some(10), "hello"));

    cache.record(Some(12), "hello".to_owned());
    assert!(cache.is_unchanged(Some(12), "hello"));
    cache.clear();
    assert!(!cache.is_unchanged(Some(12), "hello"));
}
