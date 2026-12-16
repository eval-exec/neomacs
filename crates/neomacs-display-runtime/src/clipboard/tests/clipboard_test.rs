use super::*;
use neomacs_display_protocol::{
    KnownTarget, SelectionAbsence, SelectionError, SelectionExistence, SelectionOfferData,
    SelectionReply, SelectionRequest, SelectionTarget, SelectionValue, TargetList,
};
use std::collections::HashMap;
use std::time::Instant;

fn text_offer(text: &str) -> std::sync::Arc<SelectionOfferData> {
    std::sync::Arc::new(SelectionOfferData::text(text).expect("text offer"))
}

fn get_text_request() -> SelectionRequest {
    SelectionRequest::Target(SelectionTarget::from_known(KnownTarget::Utf8String))
}

fn entry_reply(offer: &SelectionOfferData, request: &SelectionRequest) -> SelectionReply {
    match request {
        SelectionRequest::Targets => SelectionReply::Targets(TargetList::new(
            offer
                .entries()
                .iter()
                .map(|entry| entry.advertised().clone()),
        )),
        SelectionRequest::Timestamp => SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
        SelectionRequest::Target(target) => match offer.entry_for(target) {
            Some(entry) => {
                SelectionReply::Data(local_value_from_entry(entry, offer.decoded_text()))
            }
            None => SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
        },
    }
}

#[derive(Default)]
struct MemoryClipboard {
    selections: HashMap<ClipboardSelection, std::sync::Arc<SelectionOfferData>>,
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
    fn set(
        &mut self,
        selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        self.selections
            .insert(selection.clone(), std::sync::Arc::new(offer.clone()));
        Ok(())
    }

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError> {
        self.selections.remove(selection);
        Ok(())
    }

    fn get(
        &mut self,
        selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        Ok(match self.selections.get(selection) {
            Some(offer) => entry_reply(offer, request),
            None => SelectionReply::Absent(SelectionAbsence::NoSelection),
        })
    }

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        Ok(if self.selections.contains_key(selection) {
            SelectionExistence::Present
        } else {
            SelectionExistence::Absent
        })
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        Ok(if self.selections.contains_key(selection) {
            SelectionOwner::ThisProcess
        } else {
            SelectionOwner::None
        })
    }
}

struct PollingClipboard {
    polls: Sender<()>,
}

impl ClipboardBackend for PollingClipboard {
    fn set(
        &mut self,
        _selection: &ClipboardSelection,
        _offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        Ok(())
    }

    fn clear(&mut self, _selection: &ClipboardSelection) -> Result<(), SelectionError> {
        Ok(())
    }

    fn get(
        &mut self,
        _selection: &ClipboardSelection,
        _request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        Ok(SelectionReply::Absent(SelectionAbsence::NoSelection))
    }

    fn existence(
        &mut self,
        _selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        Ok(SelectionExistence::Absent)
    }

    fn owner(&mut self, _selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        Ok(SelectionOwner::None)
    }

    fn poll_interval(&self) -> Option<Duration> {
        Some(Duration::from_millis(1))
    }

    fn poll(&mut self) {
        let _ = self.polls.try_send(());
    }
}

impl ClipboardBackend for BlockingClipboard {
    fn set(
        &mut self,
        _selection: &ClipboardSelection,
        _offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        Ok(())
    }

    fn clear(&mut self, _selection: &ClipboardSelection) -> Result<(), SelectionError> {
        Ok(())
    }

    fn get(
        &mut self,
        _selection: &ClipboardSelection,
        _request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        self.started.send(()).unwrap();
        self.release.recv().unwrap();
        Ok(SelectionReply::Data(SelectionValue::decoded("released")))
    }

    fn existence(
        &mut self,
        _selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        Ok(SelectionExistence::Unknown)
    }

    fn owner(&mut self, _selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        Ok(SelectionOwner::Unknown)
    }
}

impl ClipboardBackend for BlockingDropClipboard {
    fn set(
        &mut self,
        _selection: &ClipboardSelection,
        _offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        Ok(())
    }

    fn clear(&mut self, _selection: &ClipboardSelection) -> Result<(), SelectionError> {
        Ok(())
    }

    fn get(
        &mut self,
        _selection: &ClipboardSelection,
        _request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        Ok(SelectionReply::Absent(SelectionAbsence::NoSelection))
    }

    fn existence(
        &mut self,
        _selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        Ok(SelectionExistence::Unknown)
    }

    fn owner(&mut self, _selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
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
    fn set(
        &mut self,
        _selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        self.writes.send(offer.text_payload()).unwrap();
        Ok(())
    }

    fn clear(&mut self, _selection: &ClipboardSelection) -> Result<(), SelectionError> {
        self.writes.send(None).unwrap();
        Ok(())
    }

    fn get(
        &mut self,
        _selection: &ClipboardSelection,
        _request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        self.read_started.send(()).unwrap();
        self.release_read.recv().unwrap();
        Ok(SelectionReply::Absent(SelectionAbsence::NoSelection))
    }

    fn existence(
        &mut self,
        _selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        Ok(SelectionExistence::Unknown)
    }

    fn owner(&mut self, _selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        Ok(SelectionOwner::Unknown)
    }
}

fn set_text(
    service: &ClipboardService,
    selection: ClipboardSelection,
    text: Option<&str>,
) -> Result<(), SelectionError> {
    let (reply, result) = crossbeam_channel::bounded(1);
    let command = match text {
        Some(text) => ClipboardCommand::SetSelection {
            selection,
            offer: text_offer(text),
            expires_at: std::time::Instant::now() + Duration::from_secs(5),
            reply,
        },
        None => ClipboardCommand::ClearSelection {
            selection,
            expires_at: std::time::Instant::now() + Duration::from_secs(5),
            reply,
        },
    };
    service.submit(command);
    result.recv().unwrap()
}

fn get_reply(
    service: &ClipboardService,
    selection: ClipboardSelection,
    request: SelectionRequest,
) -> Result<SelectionReply, SelectionError> {
    let (reply, result) = crossbeam_channel::bounded(1);
    service.submit(ClipboardCommand::GetSelection {
        selection,
        request,
        expires_at: std::time::Instant::now() + Duration::from_secs(5),
        reply,
    });
    result.recv().unwrap()
}

fn text(
    service: &ClipboardService,
    selection: ClipboardSelection,
) -> Result<Option<SelectionValue>, SelectionError> {
    get_reply(service, selection, get_text_request()).map(|reply| match reply {
        SelectionReply::Data(value) => Some(value),
        SelectionReply::Absent(_) | SelectionReply::Targets(_) => None,
    })
}

fn owner(
    service: &ClipboardService,
    selection: ClipboardSelection,
) -> Result<SelectionOwner, SelectionError> {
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

    service.submit(ClipboardCommand::GetSelection {
        selection: ClipboardSelection::Clipboard,
        request: get_text_request(),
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
        Ok(SelectionReply::Data(SelectionValue::decoded("released")))
    );
}

#[test]
fn idle_worker_polls_backend_for_native_observation() {
    let (polls, poll_events) = crossbeam_channel::bounded(4);
    let service = ClipboardService::with_backend(PollingClipboard { polls });

    poll_events
        .recv_timeout(Duration::from_secs(2))
        .expect("an idle worker must poll backends that request polling");
    drop(service);
}

#[test]
fn service_shutdown_is_bounded_even_when_native_backend_drop_stalls() {
    let (drop_started, has_started) = crossbeam_channel::bounded(1);
    let (release_drop, may_finish) = crossbeam_channel::bounded(1);
    let service = ClipboardService::with_backend(BlockingDropClipboard {
        drop_started,
        release_drop: may_finish,
    });

    let started = Instant::now();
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
    service.submit(ClipboardCommand::GetSelection {
        selection: ClipboardSelection::Clipboard,
        request: get_text_request(),
        expires_at: std::time::Instant::now() + Duration::from_secs(5),
        reply: read_reply,
    });
    has_started.recv().unwrap();

    let (set_reply, set_result) = crossbeam_channel::bounded(1);
    service.submit(ClipboardCommand::SetSelection {
        selection: ClipboardSelection::Clipboard,
        offer: text_offer("must not be published"),
        expires_at: std::time::Instant::now(),
        reply: set_reply,
    });
    release_read.send(()).unwrap();

    assert_eq!(
        read_result.recv().unwrap(),
        Ok(SelectionReply::Absent(SelectionAbsence::NoSelection))
    );
    assert_eq!(
        set_result.recv().unwrap(),
        Err(SelectionError::TimedOut { timeout_ms: 0 })
    );
    assert_eq!(
        recorded_writes.try_recv(),
        Err(crossbeam_channel::TryRecvError::Empty)
    );
}

fn private_text(selection: &PrivateSelection) -> Option<SelectionValue> {
    match selection.reply(&get_text_request()) {
        SelectionReply::Data(value) => Some(value),
        _ => None,
    }
}

#[test]
fn private_selection_round_trips_owned_and_vacant_states() {
    let mut selection = PrivateSelection::default();
    assert_eq!(private_text(&selection), None);
    assert_eq!(selection.existence(), SelectionExistence::Absent);
    assert_eq!(selection.owner(), SelectionOwner::None);

    selection.store(Some(text_offer("selected")));
    assert_eq!(
        private_text(&selection),
        Some(SelectionValue::decoded("selected"))
    );
    assert_eq!(selection.owner(), SelectionOwner::ThisProcess);

    selection.store(Some(text_offer("")));
    assert_eq!(private_text(&selection), Some(SelectionValue::decoded("")));
    assert_eq!(selection.owner(), SelectionOwner::ThisProcess);

    selection.store(Some(text_offer("reselected")));
    assert_eq!(
        private_text(&selection),
        Some(SelectionValue::decoded("reselected"))
    );
    assert_eq!(selection.owner(), SelectionOwner::ThisProcess);

    selection.store(None);
    assert_eq!(private_text(&selection), None);
    assert_eq!(selection.owner(), SelectionOwner::None);
}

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
    assert_eq!(private_text(&selection), None);
    selection.store(Some(text_offer("old")));
    assert_eq!(
        private_text(&selection),
        Some(SelectionValue::decoded("old"))
    );
    assert_eq!(selection.owner(), SelectionOwner::ThisProcess);
    selection.store(None);
    assert_eq!(private_text(&selection), None);
    assert_eq!(selection.owner(), SelectionOwner::None);
}

#[cfg(not(target_os = "linux"))]
#[test]
fn arboard_backend_keeps_primary_in_process_local_state() {
    let mut backend = ArboardClipboard::new().expect("system clipboard should open");

    backend
        .set(&ClipboardSelection::Primary, &text_offer("selected"))
        .expect("PRIMARY store must not fail on this platform");
    assert_eq!(
        backend.get(&ClipboardSelection::Primary, &get_text_request()),
        Ok(SelectionReply::Data(SelectionValue::decoded("selected")))
    );

    backend
        .clear(&ClipboardSelection::Primary)
        .expect("PRIMARY disown must not fail on this platform");
    assert_eq!(
        backend.get(&ClipboardSelection::Primary, &get_text_request()),
        Ok(SelectionReply::Absent(SelectionAbsence::NoSelection))
    );
}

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
    assert!(!cache.is_unchanged(Some(10), "world"));
    assert!(!cache.is_unchanged(Some(11), "hello"));
    assert!(!cache.is_unchanged(None, "hello"));

    cache.record(None, "hello".to_owned());
    assert!(!cache.is_unchanged(Some(10), "hello"));

    cache.record(Some(12), "hello".to_owned());
    assert!(cache.is_unchanged(Some(12), "hello"));
    cache.clear();
    assert!(!cache.is_unchanged(Some(12), "hello"));
}

#[test]
fn local_value_from_entry_keeps_non_byte_values_when_decoded_text_is_present() {
    let entry = neomacs_display_protocol::SelectionOfferEntry::new(
        SelectionTarget::from_known(KnownTarget::Utf8String),
        None,
        SelectionData::Int16(42),
    );
    assert_eq!(
        local_value_from_entry(&entry, Some("producer text")),
        SelectionValue::Data(SelectionData::Int16(42))
    );
    let bytes = neomacs_display_protocol::SelectionOfferEntry::new(
        SelectionTarget::from_known(KnownTarget::Utf8String),
        None,
        SelectionData::Bytes(neomacs_display_protocol::SelectionBytes::new(&b"wire"[..])),
    );
    assert_eq!(
        local_value_from_entry(&bytes, Some("producer text")),
        SelectionValue::Decoded("producer text".to_owned())
    );
}
