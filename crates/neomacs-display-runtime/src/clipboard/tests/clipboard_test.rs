use super::*;
use neomacs_display_protocol::{
    KnownTarget, SelectionAbsence, SelectionData, SelectionError, SelectionExistence,
    SelectionOfferData, SelectionReply, SelectionRequest, SelectionTarget, SelectionValue,
    TargetList,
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

#[test]
fn windows_backend_keeps_primary_local_and_rejects_clipboard_for_w32select() {
    let mut backend = windows_backend::WindowsClipboard::new();

    backend
        .set(&ClipboardSelection::Primary, &text_offer("selected"))
        .expect("PRIMARY store must stay process-local on Windows");
    assert_eq!(
        backend.get(&ClipboardSelection::Primary, &get_text_request()),
        Ok(SelectionReply::Data(SelectionValue::decoded("selected")))
    );
    assert_eq!(
        backend.existence(&ClipboardSelection::Primary),
        Ok(SelectionExistence::Present)
    );
    assert_eq!(
        backend.owner(&ClipboardSelection::Primary),
        Ok(SelectionOwner::ThisProcess)
    );

    backend
        .clear(&ClipboardSelection::Primary)
        .expect("PRIMARY clear must succeed on Windows");
    assert_eq!(
        backend.get(&ClipboardSelection::Primary, &get_text_request()),
        Ok(SelectionReply::Absent(SelectionAbsence::NoSelection))
    );
    assert_eq!(
        backend.owner(&ClipboardSelection::Primary),
        Ok(SelectionOwner::None)
    );

    // CLIPBOARD is owned exclusively by w32select on Windows.
    for (op, err) in [
        (
            SelectionOperation::Set,
            backend
                .set(&ClipboardSelection::Clipboard, &text_offer("nope"))
                .unwrap_err(),
        ),
        (
            SelectionOperation::Clear,
            backend.clear(&ClipboardSelection::Clipboard).unwrap_err(),
        ),
        (
            SelectionOperation::Get,
            backend
                .get(&ClipboardSelection::Clipboard, &get_text_request())
                .unwrap_err(),
        ),
        (
            SelectionOperation::Get,
            backend
                .get(&ClipboardSelection::Clipboard, &SelectionRequest::Targets)
                .unwrap_err(),
        ),
        (
            SelectionOperation::Get,
            backend
                .get(&ClipboardSelection::Clipboard, &SelectionRequest::Timestamp)
                .unwrap_err(),
        ),
        (
            SelectionOperation::Get,
            backend
                .existence(&ClipboardSelection::Clipboard)
                .unwrap_err(),
        ),
    ] {
        assert_eq!(
            err,
            SelectionError::Transport {
                operation: op,
                detail: "Windows clipboard is owned by w32select".to_owned(),
            }
        );
    }
    assert_eq!(
        backend.owner(&ClipboardSelection::Clipboard),
        Ok(SelectionOwner::Unknown)
    );

    // SECONDARY and custom named selections stay process-local alongside PRIMARY.
    let secondary = ClipboardSelection::secondary();
    let custom = ClipboardSelection::from_symbol_name("CUSTOM_SELECTION").unwrap();
    backend
        .set(&secondary, &text_offer("sec"))
        .expect("SECONDARY store must stay process-local on Windows");
    backend
        .set(&custom, &text_offer("custom"))
        .expect("custom named selection store must stay process-local on Windows");
    assert_eq!(
        backend.get(&secondary, &get_text_request()),
        Ok(SelectionReply::Data(SelectionValue::decoded("sec")))
    );
    assert_eq!(
        backend.get(&custom, &get_text_request()),
        Ok(SelectionReply::Data(SelectionValue::decoded("custom")))
    );
    assert_eq!(
        backend.existence(&secondary),
        Ok(SelectionExistence::Present)
    );
    assert_eq!(backend.owner(&secondary), Ok(SelectionOwner::ThisProcess));
    assert_eq!(backend.existence(&custom), Ok(SelectionExistence::Present));
    assert_eq!(backend.owner(&custom), Ok(SelectionOwner::ThisProcess));

    backend
        .clear(&secondary)
        .expect("SECONDARY clear must succeed on Windows");
    assert_eq!(
        backend.get(&secondary, &get_text_request()),
        Ok(SelectionReply::Absent(SelectionAbsence::NoSelection))
    );
    assert_eq!(
        backend.existence(&secondary),
        Ok(SelectionExistence::Absent)
    );
    assert_eq!(backend.owner(&secondary), Ok(SelectionOwner::None));
    // Clearing SECONDARY must not affect other named selections.
    assert_eq!(
        backend.get(&custom, &get_text_request()),
        Ok(SelectionReply::Data(SelectionValue::decoded("custom")))
    );
}

#[test]
fn private_selection_store_isolates_secondary_primary_and_named_selections() {
    let mut store = PrivateSelectionStore::default();
    let primary = ClipboardSelection::primary();
    let secondary = ClipboardSelection::secondary();
    let custom = ClipboardSelection::from_symbol_name("MY_CUSTOM_SEL").unwrap();

    assert_eq!(store.owner(&secondary), SelectionOwner::None);
    assert_eq!(store.existence(&secondary), SelectionExistence::Absent);
    assert_eq!(
        store.reply(&secondary, &get_text_request()),
        SelectionReply::Absent(SelectionAbsence::NoSelection)
    );

    store.store(&primary, Some(text_offer("primary-val")));
    store.store(&secondary, Some(text_offer("secondary-val")));
    store.store(&custom, Some(text_offer("custom-val")));

    assert_eq!(
        store.reply(&primary, &get_text_request()),
        SelectionReply::Data(SelectionValue::decoded("primary-val"))
    );
    assert_eq!(
        store.reply(&secondary, &get_text_request()),
        SelectionReply::Data(SelectionValue::decoded("secondary-val"))
    );
    assert_eq!(
        store.reply(&custom, &get_text_request()),
        SelectionReply::Data(SelectionValue::decoded("custom-val"))
    );
    assert_eq!(store.owner(&secondary), SelectionOwner::ThisProcess);
    assert_eq!(store.existence(&secondary), SelectionExistence::Present);

    store.store(&secondary, None);
    assert_eq!(store.owner(&secondary), SelectionOwner::None);
    assert_eq!(store.existence(&secondary), SelectionExistence::Absent);
    assert_eq!(
        store.reply(&primary, &get_text_request()),
        SelectionReply::Data(SelectionValue::decoded("primary-val"))
    );
    assert_eq!(
        store.reply(&custom, &get_text_request()),
        SelectionReply::Data(SelectionValue::decoded("custom-val"))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn wayland_slot_classifies_native_and_private_selections() {
    use super::wayland_selection::WaylandSlot;

    assert_eq!(
        WaylandSlot::from_selection(&ClipboardSelection::clipboard()),
        Some(WaylandSlot::Clipboard)
    );
    assert_eq!(
        WaylandSlot::from_selection(&ClipboardSelection::primary()),
        Some(WaylandSlot::Primary)
    );
    assert_eq!(
        WaylandSlot::from_selection(&ClipboardSelection::secondary()),
        None
    );
    assert_eq!(
        WaylandSlot::from_selection(&ClipboardSelection::from_symbol_name("CUSTOM_SEL").unwrap()),
        None
    );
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

#[test]
fn worker_runs_periodic_poll_even_under_continuous_commands() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PollingBackend {
        polls: std::sync::Arc<AtomicUsize>,
    }

    impl ClipboardBackend for PollingBackend {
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

        fn owner(
            &mut self,
            _selection: &ClipboardSelection,
        ) -> Result<SelectionOwner, SelectionError> {
            Ok(SelectionOwner::None)
        }

        fn poll_interval(&self) -> Option<Duration> {
            Some(Duration::from_millis(15))
        }

        fn poll(&mut self) {
            self.polls.fetch_add(1, Ordering::Relaxed);
        }
    }

    let polls = std::sync::Arc::new(AtomicUsize::new(0));
    let service = ClipboardService::with_backend(PollingBackend {
        polls: polls.clone(),
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut commands_sent = 0usize;
    while polls.load(Ordering::Relaxed) < 2 && std::time::Instant::now() < deadline {
        let (tx, rx) = crossbeam_channel::bounded(1);
        service.submit(ClipboardCommand::GetExistence {
            selection: ClipboardSelection::clipboard(),
            expires_at: std::time::Instant::now() + Duration::from_secs(1),
            reply: tx,
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            Ok(SelectionExistence::Absent)
        );
        commands_sent += 1;
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(
        polls.load(Ordering::Relaxed) >= 2 && commands_sent >= 2,
        "periodic poll must keep running despite continuous commands (polls={}, commands={commands_sent})",
        polls.load(Ordering::Relaxed)
    );
}
