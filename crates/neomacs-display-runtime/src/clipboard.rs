use crate::thread_comm::{ClipboardCommand, ClipboardSelection};
#[cfg(not(target_os = "windows"))]
use arboard::Clipboard;
use crossbeam_channel::{Receiver, Sender};
use neomacs_display_protocol::{SelectionOwner, SelectionValue};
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
#[cfg(target_os = "linux")]
mod wayland_data_control;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod wayland_selection;

const WORKER_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const REQUEST_QUEUE_CAPACITY: usize = 32;

trait ClipboardBackend: Send {
    fn set_text(&mut self, selection: ClipboardSelection, text: Option<&str>)
    -> Result<(), String>;

    fn text(&mut self, selection: ClipboardSelection) -> Result<text_policy::TextRead, String>;

    fn owner(&mut self, selection: ClipboardSelection) -> Result<SelectionOwner, String>;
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
    match commands.try_send(ServiceCommand::Request(command)) {
        Ok(()) => {}
        Err(crossbeam_channel::TrySendError::Full(ServiceCommand::Request(command))) => {
            reject_command(command, "clipboard worker queue is full".to_owned());
        }
        Err(crossbeam_channel::TrySendError::Disconnected(ServiceCommand::Request(command))) => {
            reject_command(command, "clipboard worker is unavailable".to_owned());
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
}

impl ClipboardService {
    pub(crate) fn for_display(display: OwnedDisplayHandle) -> Result<Self, String> {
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
                    });
                }
            }
            _ => {
                let _ = display;
            }
        }

        tracing::info!("Clipboard service using the arboard platform backend");
        Ok(Self {
            route: ClipboardRoute::Backend(BackendWorker::start(ArboardClipboard::new()?)?),
        })
    }

    /// A handle the AppKit menu-bar delegate keeps so `menuNeedsUpdate:` can
    /// forward clipboard requests while it waits for the evaluator. macOS has
    /// no single-owner selection device, so the route is always the worker.
    #[cfg(target_os = "macos")]
    pub(crate) fn sender(&self) -> ClipboardSender {
        let ClipboardRoute::Backend(worker) = &self.route;
        ClipboardSender {
            commands: worker.commands.clone(),
        }
    }

    /// The foreign-selection reader when Winit owns the devices.
    ///
    /// The reader is shared so the render thread can hold it across a command
    /// without borrowing the service itself.
    #[cfg(target_os = "linux")]
    pub(crate) fn wayland_reader(
        &self,
    ) -> Option<std::sync::Arc<wayland_clipboard::WinitWaylandClient>> {
        match &self.route {
            ClipboardRoute::WinitWayland(reader) => Some(std::sync::Arc::clone(reader)),
            ClipboardRoute::Backend(_) => None,
        }
    }

    /// Submit a request to the serialized worker.
    ///
    /// The Wayland route has no worker: its commands run on the event loop
    /// (`render_thread::command_processing`), so reaching this method with it
    /// is a caller bug and is rejected rather than routed to a second device.
    pub(crate) fn submit(&self, command: ClipboardCommand) {
        match &self.route {
            ClipboardRoute::Backend(worker) => worker.submit(command),
            #[cfg(target_os = "linux")]
            ClipboardRoute::WinitWayland(_) => reject_command(
                command,
                "Wayland selection commands belong to the event loop".to_owned(),
            ),
        }
    }

    #[cfg(test)]
    fn with_backend(backend: impl ClipboardBackend + 'static) -> Self {
        Self {
            route: ClipboardRoute::Backend(
                BackendWorker::start(backend).expect("clipboard worker should start"),
            ),
        }
    }
}

fn run_worker(mut backend: Box<dyn ClipboardBackend>, commands: Receiver<ServiceCommand>) {
    while let Ok(command) = commands.recv() {
        match command {
            ServiceCommand::Request(command) if command.is_expired() => {
                reject_command(
                    command,
                    "clipboard request expired before execution".to_owned(),
                );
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
        ClipboardCommand::SetText {
            selection,
            text,
            reply,
            ..
        } => {
            let result = backend.set_text(selection, text.as_deref());
            if let Err(err) = &result {
                tracing::warn!(?selection, "clipboard set failed: {err}");
            }
            if reply.send(result).is_err() {
                tracing::debug!("clipboard set reply receiver was dropped");
            }
        }
        ClipboardCommand::GetText {
            selection, reply, ..
        } => {
            // The evaluator-facing wire carries text or absence; the two
            // absence reasons stay inside the runtime (see `text_policy`).
            let result = backend
                .text(selection)
                .map(text_policy::TextRead::into_option);
            if let Err(err) = &result {
                tracing::warn!(?selection, "clipboard read failed: {err}");
            }
            if reply.send(result).is_err() {
                tracing::debug!("clipboard get reply receiver was dropped");
            }
        }
        ClipboardCommand::GetOwnership {
            selection, reply, ..
        } => {
            let result = backend.owner(selection);
            if let Err(err) = &result {
                tracing::warn!(?selection, "clipboard ownership query failed: {err}");
            }
            if reply.send(result).is_err() {
                tracing::debug!("clipboard ownership reply receiver was dropped");
            }
        }
    }
}

pub(crate) fn reject_command(command: ClipboardCommand, error: String) {
    match command {
        ClipboardCommand::SetText { reply, .. } => {
            let _ = reply.send(Err(error));
        }
        ClipboardCommand::GetText { reply, .. } => {
            let _ = reply.send(Err(error));
        }
        ClipboardCommand::GetOwnership { reply, .. } => {
            let _ = reply.send(Err(error));
        }
    }
}

/// Process-local stand-in for a selection the platform clipboard does not
/// expose.
///
/// GNU Emacs never rejects PRIMARY on a non-X platform.  Its w32 port keeps
/// PRIMARY as a Lisp property (lisp/term/w32-win.el:364-367, :417-451), so
/// another process cannot take it.  This typed state reproduces that contract
/// for Neomacs on every platform whose native clipboard API lacks PRIMARY.
///
/// Ledgered macOS divergence: GNU NS maps PRIMARY to a named NSPasteboard
/// (`src/nsselect.m:56,397-466,494-547`) and observes foreign takeover through
/// pasteboard change counts.  Arboard exposes only the conventional system
/// pasteboard, so Neomacs deliberately uses the process-local w32 model rather
/// than aliasing PRIMARY to CLIPBOARD.  Consequently `OtherProcess` cannot
/// arise for this state.  `ns-sent-selection-hooks` is also not run.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum PrivateSelection {
    /// Nobody owns the selection: `ns-get-selection` returns nil.
    #[default]
    Vacant,
    /// This process owns the selection with the given text.
    Owned(String),
}

impl PrivateSelection {
    /// Own the selection with `text`, or disown it with `None`.
    pub(crate) fn store(&mut self, text: Option<&str>) {
        *self = match text {
            Some(text) => Self::Owned(text.to_owned()),
            None => Self::Vacant,
        };
    }

    /// The stored text, or the absence a vacant selection reports; going
    /// through the policy keeps every "no owner" answer one vocabulary.
    fn load(&self) -> text_policy::TextRead {
        match self {
            Self::Owned(text) => text_policy::TextRead::Text(SelectionValue::Decoded(text.clone())),
            Self::Vacant => text_policy::TextRead::NoSelection,
        }
    }

    pub(crate) fn owner(&self) -> SelectionOwner {
        match self {
            Self::Owned(_) => SelectionOwner::ThisProcess,
            Self::Vacant => SelectionOwner::None,
        }
    }

    /// The evaluator-facing answer: the stored text, or `None` for absence.
    pub(crate) fn load_option(&self) -> Option<SelectionValue> {
        self.load().into_option()
    }
}

/// Lossless write-deduplication cache keyed by an OS clipboard sequence
/// number (`NSPasteboard::changeCount` on macOS).
///
/// A repeat write is skipped only when the live OS sequence number still
/// matches our last write (proving no external process modified the clipboard)
/// AND the text is identical.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Default)]
struct SequenceWriteCache<Seq, Val> {
    last: Option<(Seq, Val)>,
}

#[cfg(any(target_os = "macos", test))]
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

#[cfg(target_os = "macos")]
fn macos_pasteboard_change_count() -> Option<isize> {
    use objc2::rc::Retained;
    use objc2::{ClassType, msg_send};
    use objc2_app_kit::NSPasteboard;

    // SAFETY: `generalPasteboard` is a class method on `NSPasteboard` that
    // may return NULL under launchd/daemon sessions (same check as arboard).
    let pasteboard: Option<Retained<NSPasteboard>> =
        unsafe { msg_send![NSPasteboard::class(), generalPasteboard] };
    pasteboard.map(|pb| pb.changeCount())
}

struct ArboardClipboard {
    /// Absent on Windows: the desktop clipboard has one owner, `w32select`.
    #[cfg(not(target_os = "windows"))]
    clipboard: Clipboard,
    /// PRIMARY on platforms whose clipboard API has no such selection.
    #[cfg(not(target_os = "linux"))]
    primary: PrivateSelection,
    /// Lossless `changeCount`-keyed dedup cache for macOS `NSPasteboard`.
    #[cfg(target_os = "macos")]
    macos_write_cache: SequenceWriteCache<isize, String>,
}

#[cfg(target_os = "windows")]
fn windows_clipboard_owned_by_w32select() -> String {
    "Windows clipboard is owned by w32select".to_string()
}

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

    /// Classify an arboard read into the clipboard's text vocabulary; this is
    /// the adapter between arboard's error type and `text_policy`.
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
}

impl ClipboardBackend for ArboardClipboard {
    fn set_text(
        &mut self,
        selection: ClipboardSelection,
        text: Option<&str>,
    ) -> Result<(), String> {
        std::cfg_select! {
            target_os = "linux" => {
                let kind = match selection {
                    ClipboardSelection::Clipboard => LinuxClipboardKind::Clipboard,
                    ClipboardSelection::Primary => LinuxClipboardKind::Primary,
                };
                match text {
                    Some(text) => self
                        .clipboard
                        .set()
                        .clipboard(kind)
                        .text(text.to_owned()),
                    None => self.clipboard.clear_with().clipboard(kind),
                }
                .map_err(|err| err.to_string())
            }
            target_os = "windows" => {
                match selection {
                    // `neo-win.el` writes CLIPBOARD through `w32select`.
                    // This path must not open a second owner.
                    ClipboardSelection::Clipboard => {
                        Err(windows_clipboard_owned_by_w32select())
                    }
                    ClipboardSelection::Primary => {
                        self.primary.store(text);
                        Ok(())
                    }
                }
            }
            target_os = "macos" => {
                match selection {
                    ClipboardSelection::Clipboard => match text {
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
                                    Err(err.to_string())
                                }
                            }
                        }
                        None => {
                            self.macos_write_cache.clear();
                            self.clipboard.clear().map_err(|err| err.to_string())
                        }
                    },
                    ClipboardSelection::Primary => {
                        self.primary.store(text);
                        Ok(())
                    }
                }
            }
            _ => {
                match selection {
                    ClipboardSelection::Clipboard => match text {
                        Some(text) => self.clipboard.set_text(text.to_owned()),
                        None => self.clipboard.clear(),
                    }
                    .map_err(|err| err.to_string()),
                    ClipboardSelection::Primary => {
                        self.primary.store(text);
                        Ok(())
                    }
                }
            }
        }
    }

    fn text(&mut self, selection: ClipboardSelection) -> Result<text_policy::TextRead, String> {
        std::cfg_select! {
            target_os = "linux" => {
                let kind = match selection {
                    ClipboardSelection::Clipboard => LinuxClipboardKind::Clipboard,
                    ClipboardSelection::Primary => LinuxClipboardKind::Primary,
                };
                // `text_with_ownership` checks `GetSelectionOwner == server.win_id`
                // on the same X11 connection that issued `SetSelectionOwner` (zero
                // cross-socket race, zero extra round trips).  Own selections stay
                // `SelectionValue::Decoded` verbatim; foreign selections carry
                // `SelectionValue::ForeignBytes` for Lisp coding/EOL decoding.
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
            }
            target_os = "windows" => {
                match selection {
                    ClipboardSelection::Clipboard => {
                        Err(windows_clipboard_owned_by_w32select())
                    }
                    ClipboardSelection::Primary => Ok(self.primary.load()),
                }
            }
            _ => {
                match selection {
                    ClipboardSelection::Clipboard => Self::text_result(
                        self.clipboard.get_text(),
                        SelectionValue::Decoded,
                    ),
                    ClipboardSelection::Primary => Ok(self.primary.load()),
                }
            }
        }
    }

    fn owner(&mut self, selection: ClipboardSelection) -> Result<SelectionOwner, String> {
        std::cfg_select! {
            target_os = "linux" => {
                let _ = selection;
                Ok(SelectionOwner::Unknown)
            }
            _ => {
                Ok(match selection {
                    ClipboardSelection::Clipboard => SelectionOwner::Unknown,
                    ClipboardSelection::Primary => self.primary.owner(),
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
