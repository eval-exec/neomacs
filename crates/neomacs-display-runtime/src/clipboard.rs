use crate::thread_comm::{ClipboardCommand, ClipboardSelection};
#[cfg(any(
    all(not(target_os = "windows"), not(target_os = "macos")),
    all(target_os = "macos", test)
))]
use arboard::Clipboard;
use crossbeam_channel::{Receiver, Sender};
#[cfg(any(not(target_os = "macos"), test))]
use neomacs_display_protocol::{
    KnownTarget, SelectionAbsence, SelectionData, SelectionTarget, SelectionValue, TargetList,
};
use neomacs_display_protocol::{
    SelectionError, SelectionExistence, SelectionOfferData, SelectionOperation, SelectionOwner,
    SelectionReply, SelectionRequest,
};
#[cfg(any(not(target_os = "macos"), test))]
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use winit::event_loop::OwnedDisplayHandle;

#[cfg(target_os = "linux")]
use arboard::{ClearExtLinux, GetExtLinux, LinuxClipboardKind, SetExtLinux};
#[cfg(target_os = "linux")]
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

mod text_policy;

#[cfg(target_os = "linux")]
mod wayland_clipboard;
#[cfg(target_os = "linux")]
pub(crate) use wayland_clipboard::WinitWaylandClient;
#[cfg(target_os = "macos")]
mod macos_pasteboard;
#[cfg(target_os = "linux")]
mod wayland_data_control;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod wayland_selection;
#[cfg(target_os = "linux")]
mod x11_clipboard;

const WORKER_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const REQUEST_QUEUE_CAPACITY: usize = 32;
/// How long an external selection request waits for the Lisp owner to
/// reconvert a dynamic marker/overlay value.
#[cfg(target_os = "linux")]
const SELECTION_REFRESH_TIMEOUT: Duration = Duration::from_millis(750);

/// Request the evaluator-side Lisp owner to reconvert a dynamic selection
/// offer, and report ownership loss events to the evaluator.
#[derive(Clone, Debug, Default)]
pub(crate) struct SelectionRefreshClient {
    input: Option<Sender<crate::thread_comm::InputEvent>>,
}

impl SelectionRefreshClient {
    pub(crate) fn new(input: Sender<crate::thread_comm::InputEvent>) -> Self {
        Self { input: Some(input) }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn refresh(
        &self,
        selection: &ClipboardSelection,
        generation: neomacs_display_protocol::SelectionGeneration,
    ) -> Option<Arc<SelectionOfferData>> {
        let input = self.input.as_ref()?;
        let deadline = std::time::Instant::now() + SELECTION_REFRESH_TIMEOUT;
        let (reply, reply_rx) = crossbeam_channel::bounded(1);
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        input
            .send_timeout(
                crate::thread_comm::InputEvent::SelectionRefreshRequest {
                    selection: selection.clone(),
                    generation,
                    reply,
                },
                remaining,
            )
            .ok()?;
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        reply_rx.recv_timeout(remaining).ok().flatten()
    }

    pub(crate) fn notify_lost(
        &self,
        selection: &ClipboardSelection,
        generation: neomacs_display_protocol::SelectionGeneration,
    ) {
        if let Some(input) = &self.input {
            let _ = input.send(crate::thread_comm::InputEvent::SelectionLost {
                selection: selection.clone(),
                generation,
            });
        }
    }
}

trait ClipboardBackend: Send {
    fn set(
        &mut self,
        selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError>;

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError>;

    fn get(
        &mut self,
        selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError>;

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError>;

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError>;

    /// How often the worker should call [`poll`](Self::poll) while idle, or
    /// `None` to block on the next command. Backends use this for native
    /// ownership-loss observation that must not wait for a selection query.
    fn poll_interval(&self) -> Option<Duration> {
        None
    }

    /// Service periodic backend observation. Runs on the clipboard worker.
    fn poll(&mut self) {}
}

#[cfg(any(
    all(not(target_os = "linux"), not(target_os = "macos")),
    all(target_os = "macos", test)
))]
fn text_offer(text: Option<&str>) -> Result<Option<Arc<SelectionOfferData>>, SelectionError> {
    text.map(SelectionOfferData::text)
        .transpose()
        .map(|offer| offer.map(Arc::new))
}

fn transport_error(
    operation: SelectionOperation,
    detail: impl std::fmt::Display,
) -> SelectionError {
    SelectionError::Transport {
        operation,
        detail: detail.to_string(),
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn selection_unsupported() -> SelectionError {
    SelectionError::Unsupported(neomacs_display_protocol::SelectionCapability::NamedSelections)
}

#[cfg(any(not(target_os = "macos"), test))]
fn is_text_target(target: &SelectionTarget) -> bool {
    matches!(
        target.known(),
        Some(
            KnownTarget::String
                | KnownTarget::Utf8String
                | KnownTarget::Text
                | KnownTarget::CompoundText
                | KnownTarget::TextPlain
                | KnownTarget::TextPlainUtf8
                | KnownTarget::CString
        )
    )
}

#[cfg(any(not(target_os = "macos"), test))]
fn text_read_reply(read: text_policy::TextRead) -> SelectionReply {
    match read {
        text_policy::TextRead::Text(value) => SelectionReply::Data(value),
        text_policy::TextRead::NoSelection => SelectionReply::Absent(SelectionAbsence::NoSelection),
        #[cfg(target_os = "linux")]
        text_policy::TextRead::TargetUnavailable => {
            SelectionReply::Absent(SelectionAbsence::TargetUnavailable)
        }
        #[cfg(target_os = "linux")]
        text_policy::TextRead::NotObservable => {
            SelectionReply::Absent(SelectionAbsence::NotObservable)
        }
        text_policy::TextRead::Indeterminate => {
            SelectionReply::Absent(SelectionAbsence::Indeterminate)
        }
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn text_read_existence(read: &text_policy::TextRead) -> SelectionExistence {
    match read {
        text_policy::TextRead::Text(_) => SelectionExistence::Present,
        text_policy::TextRead::NoSelection => SelectionExistence::Absent,
        #[cfg(target_os = "linux")]
        text_policy::TextRead::TargetUnavailable => SelectionExistence::Unknown,
        text_policy::TextRead::Indeterminate => SelectionExistence::Unknown,
        #[cfg(target_os = "linux")]
        text_policy::TextRead::NotObservable => SelectionExistence::Unknown,
    }
}

#[cfg(any(not(target_os = "macos"), test))]
pub(crate) fn local_value_from_entry(
    entry: &neomacs_display_protocol::SelectionOfferEntry,
    decoded_text: Option<&str>,
) -> SelectionValue {
    if let Some(text) = decoded_text
        && matches!(entry.data(), SelectionData::Bytes(_))
        && is_text_target(entry.advertised())
    {
        return SelectionValue::Decoded(text.to_owned());
    }
    SelectionValue::Data(entry.data().clone())
}

enum ServiceCommand {
    Request(ClipboardCommand),
    Shutdown { acknowledged: Sender<()> },
}

/// Cloneable handle for forwarding [`ClipboardCommand`]s to the background
/// clipboard worker without borrowing `RenderApp`. AppKit's
/// `menuNeedsUpdate:` holds the render thread while the evaluator runs a menu
/// item's `:enable` form, which may block on `gui-backend-selection-exists-p`.
#[cfg(target_os = "macos")]
#[derive(Clone)]
pub(crate) struct ClipboardSender {
    commands: Sender<ServiceCommand>,
}

#[cfg(target_os = "macos")]
impl ClipboardSender {
    pub(crate) fn submit(&self, command: ClipboardCommand) {
        submit_to_sender(&self.commands, command);
    }
}

fn submit_to_sender(commands: &Sender<ServiceCommand>, command: ClipboardCommand) {
    let operation = command.operation();
    match commands.try_send(ServiceCommand::Request(command)) {
        Ok(()) => {}
        Err(crossbeam_channel::TrySendError::Full(ServiceCommand::Request(command))) => {
            reject_command(
                command,
                &transport_error(operation, "clipboard worker queue is full"),
            );
        }
        Err(crossbeam_channel::TrySendError::Disconnected(ServiceCommand::Request(command))) => {
            reject_command(
                command,
                &transport_error(operation, "clipboard worker is unavailable"),
            );
        }
        Err(_) => unreachable!("submit only sends clipboard requests"),
    }
}

/// Which component owns the platform selection devices.
///
/// On Wayland exactly one component may bind a seat's `wl_data_device` and
/// `zwp_primary_selection_device_v1`; a second owner never receives the
/// compositor's selection events. Winit owns both devices for the whole
/// process, so the clipboard service must not run a second one. It keeps only
/// a foreign-pipe reader, and the render thread performs every store, disown
/// and ownership query on the event loop. The other platforms have no
/// single-owner rule, so their serialized worker stays.
enum ClipboardRoute {
    #[cfg(target_os = "linux")]
    WinitWayland(std::sync::Arc<wayland_clipboard::WinitWaylandClient>),
    #[cfg(target_os = "linux")]
    X11(x11_clipboard::X11ClipboardWorker),
    Backend(BackendWorker),
}

/// The serialized native worker used on platforms without a single-owner
/// selection device.
struct BackendWorker {
    commands: Sender<ServiceCommand>,
    worker: Option<JoinHandle<()>>,
}

impl BackendWorker {
    fn start(backend: impl ClipboardBackend + 'static) -> Result<Self, String> {
        let (commands, receiver) = crossbeam_channel::bounded(REQUEST_QUEUE_CAPACITY);
        let worker = std::thread::Builder::new()
            .name("neomacs-clipboard".to_owned())
            .spawn(move || run_worker(Box::new(backend), receiver))
            .map_err(|err| format!("failed to start clipboard worker: {err}"))?;
        Ok(Self {
            commands,
            worker: Some(worker),
        })
    }

    fn submit(&self, command: ClipboardCommand) {
        submit_to_sender(&self.commands, command);
    }
}

impl Drop for BackendWorker {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let (acknowledged, acknowledgement) = crossbeam_channel::bounded(1);
        match self
            .commands
            .try_send(ServiceCommand::Shutdown { acknowledged })
        {
            Ok(()) => {}
            Err(crossbeam_channel::TrySendError::Full(_)) => {
                // Dropping `commands` disconnects the worker after queued
                // requests finish.
                tracing::warn!("clipboard worker queue is full during shutdown; detaching it");
                return;
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                if worker.join().is_err() {
                    tracing::warn!("clipboard worker panicked");
                }
                return;
            }
        }

        if acknowledgement
            .recv_timeout(WORKER_SHUTDOWN_TIMEOUT)
            .is_err()
        {
            // A native clipboard call can stall on another process. Detaching
            // is safe: the worker owns its platform handles.
            tracing::warn!("clipboard worker did not stop promptly; detaching it");
            return;
        }
        if worker.join().is_err() {
            tracing::warn!("clipboard worker panicked");
        }
    }
}

/// The display's clipboard service.
pub(crate) struct ClipboardService {
    route: ClipboardRoute,
    #[cfg(target_os = "linux")]
    refresh: SelectionRefreshClient,
}

impl ClipboardService {
    pub(crate) fn for_display(
        display: OwnedDisplayHandle,
        refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        {
            let _ = display;
            tracing::info!("Clipboard service using the native NSPasteboard backend");
            return Ok(Self {
                route: ClipboardRoute::Backend(BackendWorker::start(
                    macos_pasteboard::MacosPasteboardClipboard::new(refresh)?,
                )?),
            });
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::cfg_select! {
                target_os = "linux" => {
                    let raw_display = display
                        .display_handle()
                        .map_err(|err| format!("failed to access the native display: {err}"))?
                        .as_raw();
                    if matches!(raw_display, RawDisplayHandle::Wayland(_)) {
                        tracing::info!(
                            "Clipboard service delegating Wayland selections to Winit"
                        );
                        let reader = wayland_clipboard::WinitWaylandClient::new(display)?;
                        return Ok(Self {
                            route: ClipboardRoute::WinitWayland(std::sync::Arc::new(reader)),
                            refresh,
                        });
                    }
                    if matches!(
                        raw_display,
                        RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)
                    ) {
                        tracing::info!("Clipboard service using the native X11 backend");
                        return Ok(Self {
                            route: ClipboardRoute::X11(
                                x11_clipboard::X11ClipboardWorker::start(None, refresh.clone())?,
                            ),
                            refresh,
                        });
                    }
                }
                _ => {
                    let _ = display;
                }
            }

            tracing::info!("Clipboard service using the arboard platform backend");
            #[cfg(not(target_os = "linux"))]
            let _ = refresh;
            Ok(Self {
                route: ClipboardRoute::Backend(BackendWorker::start(ArboardClipboard::new()?)?),
                #[cfg(target_os = "linux")]
                refresh,
            })
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn selection_refresh(&self) -> SelectionRefreshClient {
        self.refresh.clone()
    }

    /// A handle the AppKit menu-bar delegate keeps so `menuNeedsUpdate:` can
    /// forward clipboard requests while it waits for the evaluator.
    #[cfg(target_os = "macos")]
    pub(crate) fn sender(&self) -> ClipboardSender {
        let ClipboardRoute::Backend(worker) = &self.route;
        ClipboardSender {
            commands: worker.commands.clone(),
        }
    }

    /// The foreign-selection reader when Winit owns the devices.
    #[cfg(target_os = "linux")]
    pub(crate) fn wayland_reader(
        &self,
    ) -> Option<std::sync::Arc<wayland_clipboard::WinitWaylandClient>> {
        match &self.route {
            ClipboardRoute::WinitWayland(reader) => Some(std::sync::Arc::clone(reader)),
            ClipboardRoute::X11(_) | ClipboardRoute::Backend(_) => None,
        }
    }

    /// Submit a request to the serialized worker.
    pub(crate) fn submit(&self, command: ClipboardCommand) {
        match &self.route {
            ClipboardRoute::Backend(worker) => worker.submit(command),
            #[cfg(target_os = "linux")]
            ClipboardRoute::X11(worker) => worker.submit(command),
            #[cfg(target_os = "linux")]
            ClipboardRoute::WinitWayland(_) => {
                let operation = command.operation();
                reject_command(
                    command,
                    &transport_error(
                        operation,
                        "Wayland selection commands belong to the event loop",
                    ),
                );
            }
        }
    }

    #[cfg(test)]
    fn with_backend(backend: impl ClipboardBackend + 'static) -> Self {
        Self {
            route: ClipboardRoute::Backend(
                BackendWorker::start(backend).expect("clipboard worker should start"),
            ),
            #[cfg(target_os = "linux")]
            refresh: SelectionRefreshClient::default(),
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn for_x11_display(
        display_name: Option<&str>,
        refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        Ok(Self {
            route: ClipboardRoute::X11(x11_clipboard::X11ClipboardWorker::start(
                display_name,
                refresh.clone(),
            )?),
            refresh,
        })
    }
}

fn run_worker(mut backend: Box<dyn ClipboardBackend>, commands: Receiver<ServiceCommand>) {
    loop {
        let command = match backend.poll_interval() {
            Some(interval) => match commands.recv_timeout(interval) {
                Ok(command) => Some(command),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    backend.poll();
                    continue;
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => None,
            },
            None => commands.recv().ok(),
        };
        let Some(command) = command else {
            return;
        };
        match command {
            ServiceCommand::Request(command) if command.is_expired() => {
                reject_command(command, &SelectionError::TimedOut { timeout_ms: 0 });
            }
            ServiceCommand::Request(command) => execute_command(backend.as_mut(), command),
            ServiceCommand::Shutdown { acknowledged } => {
                // Acknowledgement means the native backend has fully stopped.
                // If that drop stalls, BackendWorker's bounded wait will
                // detach this thread.
                drop(backend);
                let _ = acknowledged.send(());
                return;
            }
        }
    }
}

fn execute_command(backend: &mut dyn ClipboardBackend, command: ClipboardCommand) {
    match command {
        ClipboardCommand::SetSelection {
            selection,
            offer,
            reply,
            ..
        } => {
            let result = backend.set(&selection, offer.as_ref());
            if let Err(err) = &result {
                tracing::warn!(?selection, "selection set failed: {err}");
            }
            if reply.send(result).is_err() {
                tracing::debug!("selection set reply receiver was dropped");
            }
        }
        ClipboardCommand::ClearSelection {
            selection, reply, ..
        } => {
            let result = backend.clear(&selection);
            if let Err(err) = &result {
                tracing::warn!(?selection, "selection clear failed: {err}");
            }
            if reply.send(result).is_err() {
                tracing::debug!("selection clear reply receiver was dropped");
            }
        }
        ClipboardCommand::GetSelection {
            selection,
            request,
            reply,
            ..
        } => {
            let result = backend.get(&selection, &request);
            if let Err(err) = &result {
                tracing::warn!(?selection, ?request, "selection read failed: {err}");
            }
            if reply.send(result).is_err() {
                tracing::debug!("selection get reply receiver was dropped");
            }
        }
        ClipboardCommand::GetExistence {
            selection, reply, ..
        } => {
            let result = backend.existence(&selection);
            if let Err(err) = &result {
                tracing::warn!(?selection, "selection existence query failed: {err}");
            }
            if reply.send(result).is_err() {
                tracing::debug!("selection existence reply receiver was dropped");
            }
        }
        ClipboardCommand::GetOwnership {
            selection, reply, ..
        } => {
            let result = backend.owner(&selection);
            if let Err(err) = &result {
                tracing::warn!(?selection, "selection ownership query failed: {err}");
            }
            if reply.send(result).is_err() {
                tracing::debug!("selection ownership reply receiver was dropped");
            }
        }
    }
}

pub(crate) fn reject_command(command: ClipboardCommand, error: &SelectionError) {
    match command {
        ClipboardCommand::SetSelection { reply, .. }
        | ClipboardCommand::ClearSelection { reply, .. } => {
            let _ = reply.send(Err(error.clone()));
        }
        ClipboardCommand::GetSelection { reply, .. } => {
            let _ = reply.send(Err(error.clone()));
        }
        ClipboardCommand::GetExistence { reply, .. } => {
            let _ = reply.send(Err(error.clone()));
        }
        ClipboardCommand::GetOwnership { reply, .. } => {
            let _ = reply.send(Err(error.clone()));
        }
    }
}

/// Process-local stand-in for a selection the platform clipboard does not
/// expose. Keeps the full offered target set, not just text.
#[cfg(any(not(target_os = "macos"), test))]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum PrivateSelection {
    /// Nobody owns the selection.
    #[default]
    Vacant,
    /// This process owns the selection with `offer`.
    Owned(Arc<SelectionOfferData>),
}

#[cfg(any(not(target_os = "macos"), test))]
impl PrivateSelection {
    pub(crate) fn store(&mut self, offer: Option<Arc<SelectionOfferData>>) {
        *self = match offer {
            Some(offer) => Self::Owned(offer),
            None => Self::Vacant,
        };
    }

    pub(crate) fn reply(&self, request: &SelectionRequest) -> SelectionReply {
        let Self::Owned(offer) = self else {
            return SelectionReply::Absent(SelectionAbsence::NoSelection);
        };
        match request {
            SelectionRequest::Targets => SelectionReply::Targets(TargetList::new(
                offer
                    .entries()
                    .iter()
                    .map(|entry| entry.advertised().clone()),
            )),
            SelectionRequest::Timestamp => {
                SelectionReply::Absent(SelectionAbsence::TargetUnavailable)
            }
            SelectionRequest::Target(target) => match offer.entry_for(target) {
                Some(entry) => {
                    SelectionReply::Data(local_value_from_entry(entry, offer.decoded_text()))
                }
                None => SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
            },
        }
    }

    pub(crate) fn existence(&self) -> SelectionExistence {
        match self {
            Self::Owned(_) => SelectionExistence::Present,
            Self::Vacant => SelectionExistence::Absent,
        }
    }

    pub(crate) fn owner(&self) -> SelectionOwner {
        match self {
            Self::Owned(_) => SelectionOwner::ThisProcess,
            Self::Vacant => SelectionOwner::None,
        }
    }
}

/// Lossless write-deduplication cache keyed by an OS clipboard sequence
/// number (`NSPasteboard::changeCount` on macOS).
///
/// A repeat write is skipped only when the live OS sequence number still
/// matches our last write (proving no external process modified the clipboard)
/// AND the text is identical.
#[cfg(test)]
#[derive(Debug, Default)]
struct SequenceWriteCache<Seq, Val> {
    last: Option<(Seq, Val)>,
}

#[cfg(test)]
impl<Seq: Copy + Eq, Val: Eq> SequenceWriteCache<Seq, Val> {
    fn is_unchanged<Q: ?Sized>(&self, current_seq: Option<Seq>, value: &Q) -> bool
    where
        Val: std::borrow::Borrow<Q>,
        Q: Eq,
    {
        matches!(
            (&self.last, current_seq),
            (Some((seq, cached)), Some(live)) if *seq == live && cached.borrow() == value
        )
    }

    fn record(&mut self, seq: Option<Seq>, value: Val) {
        self.last = seq.map(|seq| (seq, value));
    }

    fn clear(&mut self) {
        self.last = None;
    }
}

#[cfg(all(target_os = "macos", test))]
fn macos_pasteboard_change_count() -> Option<isize> {
    crate::render_thread::macos_pasteboard::pasteboard_change_count()
}

#[cfg(any(not(target_os = "macos"), test))]
struct ArboardClipboard {
    /// Absent on Windows: the desktop clipboard has one owner, `w32select`.
    #[cfg(not(target_os = "windows"))]
    clipboard: Clipboard,
    /// PRIMARY on platforms whose clipboard API has no such selection.
    #[cfg(not(target_os = "linux"))]
    primary: PrivateSelection,
    /// Lossless `changeCount`-keyed dedup cache for macOS `NSPasteboard`.
    #[cfg(all(target_os = "macos", test))]
    macos_write_cache: SequenceWriteCache<isize, String>,
}

#[cfg(target_os = "windows")]
fn windows_clipboard_owned_by_w32select(operation: SelectionOperation) -> SelectionError {
    transport_error(operation, "Windows clipboard is owned by w32select")
}

#[cfg(any(not(target_os = "macos"), test))]
impl ArboardClipboard {
    fn new() -> Result<Self, String> {
        #[cfg(target_os = "windows")]
        {
            Ok(Self {
                primary: PrivateSelection::default(),
            })
        }
        #[cfg(not(target_os = "windows"))]
        {
            Clipboard::new()
                .map(|clipboard| Self {
                    clipboard,
                    #[cfg(not(target_os = "linux"))]
                    primary: PrivateSelection::default(),
                    #[cfg(target_os = "macos")]
                    macos_write_cache: SequenceWriteCache::default(),
                })
                .map_err(|err| format!("failed to initialize the system clipboard: {err}"))
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn text_result<T>(
        result: Result<T, arboard::Error>,
        wrap: impl FnOnce(T) -> SelectionValue,
    ) -> Result<text_policy::TextRead, String> {
        match result {
            Ok(value) => Ok(text_policy::TextRead::Text(wrap(value))),
            Err(err) => match text_policy::classify_arboard(&err) {
                Some(failure) => Ok(text_policy::TextRead::from(failure)),
                None => Err(err.to_string()),
            },
        }
    }

    fn set_text(
        &mut self,
        selection: &ClipboardSelection,
        text: Option<&str>,
        operation: SelectionOperation,
    ) -> Result<(), SelectionError> {
        std::cfg_select! {
            target_os = "linux" => {
                let kind = match selection {
                    s if s.is_clipboard() => LinuxClipboardKind::Clipboard,
                    s if s.is_primary() => LinuxClipboardKind::Primary,
                    _ => return Err(selection_unsupported()),
                };
                match text {
                    Some(text) => self
                        .clipboard
                        .set()
                        .clipboard(kind)
                        .text(text.to_owned()),
                    None => self.clipboard.clear_with().clipboard(kind),
                }
                .map_err(|err| transport_error(operation, err))
            }
            target_os = "windows" => {
                match selection {
                    s if s.is_clipboard() => {
                        Err(windows_clipboard_owned_by_w32select(operation))
                    }
                    s if s.is_primary() => {
                        self.primary.store(text_offer(text)?);
                        Ok(())
                    }
                    _ => Err(selection_unsupported()),
                }
            }
            target_os = "macos" => {
                match selection {
                    s if s.is_clipboard() => match text {
                        Some(text) => {
                            if self
                                .macos_write_cache
                                .is_unchanged(macos_pasteboard_change_count(), text)
                            {
                                return Ok(());
                            }
                            match self.clipboard.set_text(text.to_owned()) {
                                Ok(()) => {
                                    self.macos_write_cache.record(
                                        macos_pasteboard_change_count(),
                                        text.to_owned(),
                                    );
                                    Ok(())
                                }
                                Err(err) => {
                                    self.macos_write_cache.clear();
                                    Err(transport_error(operation, err))
                                }
                            }
                        }
                        None => {
                            self.macos_write_cache.clear();
                            self.clipboard
                                .clear()
                                .map_err(|err| transport_error(operation, err))
                        }
                    },
                    s if s.is_primary() => {
                        self.primary.store(text_offer(text)?);
                        Ok(())
                    }
                    _ => Err(selection_unsupported()),
                }
            }
            _ => {
                match selection {
                    s if s.is_clipboard() => match text {
                        Some(text) => self.clipboard.set_text(text.to_owned()),
                        None => self.clipboard.clear(),
                    }
                    .map_err(|err| transport_error(operation, err)),
                    s if s.is_primary() => {
                        self.primary.store(text_offer(text)?);
                        Ok(())
                    }
                    _ => Err(selection_unsupported()),
                }
            }
        }
    }

    fn text(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<text_policy::TextRead, SelectionError> {
        std::cfg_select! {
            target_os = "linux" => {
                let kind = match selection {
                    s if s.is_clipboard() => LinuxClipboardKind::Clipboard,
                    s if s.is_primary() => LinuxClipboardKind::Primary,
                    _ => return Err(selection_unsupported()),
                };
                Self::text_result(
                    self.clipboard.get().clipboard(kind).text_with_ownership(),
                    |(text, served_locally)| {
                        if served_locally {
                            SelectionValue::Decoded(text)
                        } else {
                            SelectionValue::foreign_utf8(text.into_bytes())
                        }
                    },
                )
                .map_err(|err| transport_error(SelectionOperation::Get, err))
            }
            target_os = "windows" => {
                match selection {
                    s if s.is_clipboard() => Err(windows_clipboard_owned_by_w32select(SelectionOperation::Get)),
                    s if s.is_primary() => Ok(self
                        .primary
                        .reply(&SelectionRequest::Target(SelectionTarget::from_known(
                            KnownTarget::Utf8String,
                        )))
                        .into_text_read(selection.clone())),
                    _ => Err(selection_unsupported()),
                }
            }
            _ => {
                match selection {
                    s if s.is_clipboard() => Self::text_result(
                        self.clipboard.get_text(),
                        SelectionValue::Decoded,
                    )
                    .map_err(|err| transport_error(SelectionOperation::Get, err)),
                    s if s.is_primary() => Ok(self
                        .primary
                        .reply(&SelectionRequest::Target(SelectionTarget::from_known(
                            KnownTarget::Utf8String,
                        )))
                        .into_text_read(selection.clone())),
                    _ => Err(selection_unsupported()),
                }
            }
        }
    }
}

// Helper to convert a local reply into the word `text`'s return vocabulary.
#[cfg(any(
    all(not(target_os = "linux"), not(target_os = "macos")),
    all(target_os = "macos", test)
))]
trait ReplyIntoTextRead {
    fn into_text_read(self, selection: ClipboardSelection) -> text_policy::TextRead;
}

#[cfg(any(
    all(not(target_os = "linux"), not(target_os = "macos")),
    all(target_os = "macos", test)
))]
impl ReplyIntoTextRead for SelectionReply {
    fn into_text_read(self, _selection: ClipboardSelection) -> text_policy::TextRead {
        match self {
            SelectionReply::Data(SelectionValue::Decoded(text)) => {
                text_policy::TextRead::Text(SelectionValue::Decoded(text))
            }
            SelectionReply::Data(SelectionValue::Data(data)) => {
                text_policy::TextRead::Text(SelectionValue::Data(data))
            }
            SelectionReply::Data(SelectionValue::Foreign { data, encoding }) => {
                text_policy::TextRead::Text(SelectionValue::Foreign { data, encoding })
            }
            SelectionReply::Absent(SelectionAbsence::NoSelection) => {
                text_policy::TextRead::NoSelection
            }
            SelectionReply::Absent(SelectionAbsence::TargetUnavailable)
            | SelectionReply::Absent(SelectionAbsence::Indeterminate)
            | SelectionReply::Targets(_) => text_policy::TextRead::Indeterminate,
            SelectionReply::Absent(SelectionAbsence::NotObservable) => {
                text_policy::TextRead::Indeterminate
            }
        }
    }
}

#[cfg(any(not(target_os = "macos"), test))]
impl ClipboardBackend for ArboardClipboard {
    fn set(
        &mut self,
        selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        #[cfg(not(target_os = "linux"))]
        if selection.is_primary() {
            self.primary.store(Some(Arc::new(offer.clone())));
            return Ok(());
        }
        let Some(text) = offer.text_payload() else {
            return Err(SelectionError::Unsupported(
                neomacs_display_protocol::SelectionCapability::BinaryTargets,
            ));
        };
        self.set_text(selection, Some(&text), SelectionOperation::Set)
    }

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError> {
        self.set_text(selection, None, SelectionOperation::Clear)
    }

    fn get(
        &mut self,
        selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        #[cfg(not(target_os = "linux"))]
        if selection.is_primary() {
            return Ok(self.primary.reply(request));
        }
        match request {
            SelectionRequest::Targets | SelectionRequest::Timestamp => {
                Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable))
            }
            SelectionRequest::Target(target) => {
                if !is_text_target(target) {
                    return Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable));
                }
                self.text(selection).map(text_read_reply)
            }
        }
    }

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        #[cfg(not(target_os = "linux"))]
        if selection.is_primary() {
            return Ok(self.primary.existence());
        }
        let read = self.text(selection)?;
        Ok(text_read_existence(&read))
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        std::cfg_select! {
            target_os = "linux" => {
                let _ = selection;
                Ok(SelectionOwner::Unknown)
            }
            _ => {
                Ok(match selection {
                    s if s.is_clipboard() => SelectionOwner::Unknown,
                    s if s.is_primary() => self.primary.owner(),
                    _ => SelectionOwner::Unknown,
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "clipboard/tests/clipboard_test.rs"]
mod tests;

#[cfg(test)]
#[path = "clipboard/tests/contract_test.rs"]
mod contract_tests;
