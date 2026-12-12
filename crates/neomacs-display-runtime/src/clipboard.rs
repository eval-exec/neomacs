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
mod wayland_data_control;

const WORKER_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const REQUEST_QUEUE_CAPACITY: usize = 32;

/// Per-request snapshot. Only Winit's event-loop thread can obtain it, but
/// the native worker owns the transfer and its time and size limits.
#[derive(Default)]
struct ReadContext {
    #[cfg(target_os = "linux")]
    focused_offer: Option<winit::platform::wayland::ClipboardOffer>,
}

trait ClipboardBackend: Send {
    fn set_text(&mut self, selection: ClipboardSelection, text: Option<&str>)
    -> Result<(), String>;

    fn text(&mut self, selection: ClipboardSelection) -> Result<text_policy::TextRead, String>;

    fn text_with_context(
        &mut self,
        selection: ClipboardSelection,
        _context: ReadContext,
    ) -> Result<text_policy::TextRead, String> {
        self.text(selection)
    }

    fn owner(&mut self, selection: ClipboardSelection) -> Result<SelectionOwner, String>;
}

enum ServiceCommand {
    Request(ClipboardCommand, ReadContext),
    Shutdown { acknowledged: Sender<()> },
}

/// A non-blocking handle to the serialized, display-owned clipboard worker.
///
/// Blocking native calls never run on Winit's event-loop thread. In
/// particular, reading from a Wayland selection may wait on another client, so
/// the worker owns the pipe read; the render thread only issues Winit's
/// non-blocking clipboard store, disown and ownership calls.
pub(crate) struct ClipboardService {
    commands: Sender<ServiceCommand>,
    worker: Option<JoinHandle<()>>,
    /// True when CLIPBOARD reads, stores, disowns and ownership all go through
    /// Winit's single Wayland `wl_data_device`. The worker then owns only the
    /// pipe read, PRIMARY, and its poll loop.
    native_wayland: bool,
}

impl ClipboardService {
    pub(crate) fn for_display(display: OwnedDisplayHandle) -> Result<Self, String> {
        std::cfg_select! {
            target_os = "linux" => {
                let raw_display = display
                    .display_handle()
                    .map_err(|err| format!("failed to access the native display: {err}"))?
                    .as_raw();
                if let RawDisplayHandle::Wayland(raw_display) = raw_display {
                    tracing::info!(
                        "Clipboard service using the native Wayland data-device backend"
                    );
                    // SAFETY: WaylandClipboard owns `display`, which keeps this
                    // wl_display alive until after `clipboard` is dropped.
                    let clipboard = unsafe {
                        wayland_clipboard::WaylandClipboardClient::new(
                            raw_display.display.as_ptr(),
                        )?
                    };
                    return Self::start(WaylandClipboard::new(clipboard, display), true);
                }
            }
            _ => {
                let _ = display;
            }
        }

        tracing::info!("Clipboard service using the arboard platform backend");
        Self::start(ArboardClipboard::new()?, false)
    }

    fn start(
        backend: impl ClipboardBackend + 'static,
        native_wayland: bool,
    ) -> Result<Self, String> {
        let (commands, receiver) = crossbeam_channel::bounded(REQUEST_QUEUE_CAPACITY);
        let worker = std::thread::Builder::new()
            .name("neomacs-clipboard".to_owned())
            .spawn(move || run_worker(Box::new(backend), receiver))
            .map_err(|err| format!("failed to start clipboard worker: {err}"))?;
        Ok(Self {
            commands,
            worker: Some(worker),
            native_wayland,
        })
    }

    /// True when Winit owns the only Wayland data device for this display.
    pub(crate) fn uses_winit_wayland_device(&self) -> bool {
        self.native_wayland
    }

    #[cfg(test)]
    fn with_backend(backend: impl ClipboardBackend + 'static) -> Self {
        Self::start(backend, false).expect("clipboard worker should start")
    }

    #[cfg(test)]
    fn submit(&self, command: ClipboardCommand) {
        self.submit_from_event_loop(command, None);
    }

    pub(crate) fn submit_from_event_loop(
        &self,
        command: ClipboardCommand,
        event_loop: Option<&dyn winit::event_loop::ActiveEventLoop>,
    ) {
        #[cfg(target_os = "linux")]
        let context = {
            use winit::platform::wayland::ActiveEventLoopExtWayland;
            let focused_offer = match &command {
                ClipboardCommand::GetText {
                    selection: ClipboardSelection::Clipboard,
                    ..
                } if !command.is_expired() => event_loop.and_then(|el| el.clipboard_offer()),
                _ => None,
            };
            ReadContext { focused_offer }
        };
        #[cfg(not(target_os = "linux"))]
        let context = {
            let _ = event_loop;
            ReadContext::default()
        };
        match self
            .commands
            .try_send(ServiceCommand::Request(command, context))
        {
            Ok(()) => {}
            Err(crossbeam_channel::TrySendError::Full(ServiceCommand::Request(command, _))) => {
                reject_command(command, "clipboard worker queue is full".to_owned());
            }
            Err(crossbeam_channel::TrySendError::Disconnected(ServiceCommand::Request(
                command,
                _,
            ))) => {
                reject_command(command, "clipboard worker is unavailable".to_owned());
            }
            Err(_) => unreachable!("submit only sends clipboard requests"),
        }
    }
}

impl Drop for ClipboardService {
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
                // requests finish.  It owns the display lifetime until then.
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
            // A foreign Wayland selection owner can stall a transfer forever.
            // Detaching is safe: the worker owns its OwnedDisplayHandle, so the
            // native display outlives every clipboard object it may still use.
            tracing::warn!("clipboard worker did not stop promptly; detaching it");
            return;
        }
        if worker.join().is_err() {
            tracing::warn!("clipboard worker panicked");
        }
    }
}

fn run_worker(mut backend: Box<dyn ClipboardBackend>, commands: Receiver<ServiceCommand>) {
    while let Ok(command) = commands.recv() {
        match command {
            ServiceCommand::Request(command, _) if command.is_expired() => {
                reject_command(
                    command,
                    "clipboard request expired before execution".to_owned(),
                );
            }
            ServiceCommand::Request(command, context) => {
                execute_command(backend.as_mut(), command, context)
            }
            ServiceCommand::Shutdown { acknowledged } => {
                // Acknowledgement means the native backend (including the
                // Wayland clipboard worker) has fully stopped.
                // If that drop stalls, ClipboardService's bounded wait will
                // detach this thread while its OwnedDisplayHandle stays live.
                drop(backend);
                let _ = acknowledged.send(());
                return;
            }
        }
    }
}

fn execute_command(
    backend: &mut dyn ClipboardBackend,
    command: ClipboardCommand,
    context: ReadContext,
) {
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
                .text_with_context(selection, context)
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
enum PrivateSelection {
    /// Nobody owns the selection: `ns-get-selection` returns nil.
    #[default]
    Vacant,
    /// This process owns the selection with the given text.
    Owned(String),
}

impl PrivateSelection {
    /// Own the selection with `text`, or disown it with `None`.
    fn store(&mut self, text: Option<&str>) {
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

    fn owner(&self) -> SelectionOwner {
        match self {
            Self::Owned(_) => SelectionOwner::ThisProcess,
            Self::Vacant => SelectionOwner::None,
        }
    }
}

struct ArboardClipboard {
    /// Absent on Windows: the desktop clipboard has one owner, `w32select`.
    #[cfg(not(target_os = "windows"))]
    clipboard: Clipboard,
    /// PRIMARY on platforms whose clipboard API has no such selection.
    #[cfg(not(target_os = "linux"))]
    primary: PrivateSelection,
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

#[cfg(target_os = "linux")]
enum WaylandPrimarySelection {
    /// The compositor advertises `zwp_primary_selection_device_manager_v1`;
    /// delegate PRIMARY to the native Wayland primary-selection protocol.
    Protocol,
    /// The compositor does not advertise a Wayland primary-selection protocol
    /// (for example Weston); keep PRIMARY in process-local state, matching
    /// GTK3 / GNU `pgtkselect.c` on the same compositor.
    ProcessLocal(PrivateSelection),
}

#[cfg(target_os = "linux")]
impl WaylandPrimarySelection {
    fn from_protocol_support(supported: bool) -> Self {
        if supported {
            Self::Protocol
        } else {
            Self::ProcessLocal(PrivateSelection::default())
        }
    }
}

#[cfg(target_os = "linux")]
struct WaylandClipboard {
    // Field order is significant: drop the protocol objects before their display.
    clipboard: wayland_clipboard::WaylandClipboardClient,
    primary: WaylandPrimarySelection,
    data_control: DataControl,
    _display_owner: OwnedDisplayHandle,
}

/// Lazily bound fallback for CLIPBOARD reads; see `wayland_data_control`.
#[cfg(target_os = "linux")]
enum DataControl {
    Unbound,
    Unavailable,
    Bound(wayland_data_control::DataControlReader),
}

#[cfg(target_os = "linux")]
impl WaylandClipboard {
    fn new(
        clipboard: wayland_clipboard::WaylandClipboardClient,
        display: OwnedDisplayHandle,
    ) -> Self {
        let primary = match Self::probe_primary_selection_support(&display) {
            Ok(true) => WaylandPrimarySelection::from_protocol_support(true),
            Ok(false) => {
                tracing::info!(
                    "Wayland compositor does not advertise zwp_primary_selection_device_manager_v1; \
                     using process-local PRIMARY selection"
                );
                WaylandPrimarySelection::from_protocol_support(false)
            }
            Err(err) => {
                tracing::warn!(
                    "failed to probe Wayland primary-selection support ({err}); \
                     defaulting to protocol PRIMARY selection"
                );
                WaylandPrimarySelection::from_protocol_support(true)
            }
        };
        Self {
            clipboard,
            primary,
            data_control: DataControl::Unbound,
            _display_owner: display,
        }
    }

    fn probe_primary_selection_support(display: &OwnedDisplayHandle) -> Result<bool, String> {
        let RawDisplayHandle::Wayland(raw_display) = display
            .display_handle()
            .map_err(|err| format!("failed to access the native display: {err}"))?
            .as_raw()
        else {
            return Ok(true);
        };
        // SAFETY: `display` is alive for the duration of this call.
        unsafe { wayland_data_control::compositor_supports_primary_selection(raw_display.display) }
    }

    /// The fallback's answer, or `None` when this compositor has no
    /// data-control (or the reader could not be bound); the caller keeps
    /// smithay's classification in that case.
    fn data_control_text(&mut self) -> Result<Option<text_policy::TextRead>, String> {
        if let DataControl::Unbound = self.data_control {
            self.data_control = match self.bind_data_control() {
                Ok(Some(reader)) => DataControl::Bound(reader),
                Ok(None) => DataControl::Unavailable,
                Err(err) => {
                    tracing::warn!("clipboard data-control fallback unavailable: {err}");
                    DataControl::Unavailable
                }
            };
        }
        match &mut self.data_control {
            DataControl::Bound(reader) => Ok(Some(reader.read_text()?)),
            DataControl::Unbound | DataControl::Unavailable => Ok(None),
        }
    }

    fn bind_data_control(&self) -> Result<Option<wayland_data_control::DataControlReader>, String> {
        let RawDisplayHandle::Wayland(raw_display) = self
            ._display_owner
            .display_handle()
            .map_err(|err| format!("failed to access the native display: {err}"))?
            .as_raw()
        else {
            return Ok(None);
        };
        // SAFETY: `_display_owner` keeps the display alive and is dropped
        // after `data_control` (field order above).
        unsafe { wayland_data_control::DataControlReader::connect(raw_display.display) }
    }
}

#[cfg(target_os = "linux")]
impl ClipboardBackend for WaylandClipboard {
    fn set_text(
        &mut self,
        selection: ClipboardSelection,
        text: Option<&str>,
    ) -> Result<(), String> {
        if selection == ClipboardSelection::Primary
            && let WaylandPrimarySelection::ProcessLocal(primary) = &mut self.primary
        {
            primary.store(text);
            return Ok(());
        }
        self.clipboard.set_text(selection, text)
    }

    fn text(&mut self, selection: ClipboardSelection) -> Result<text_policy::TextRead, String> {
        self.text_with_context(selection, ReadContext::default())
    }

    fn text_with_context(
        &mut self,
        selection: ClipboardSelection,
        context: ReadContext,
    ) -> Result<text_policy::TextRead, String> {
        if selection == ClipboardSelection::Primary
            && let WaylandPrimarySelection::ProcessLocal(primary) = &self.primary
        {
            return Ok(primary.load());
        }
        // Winit's data device sees the focused seat's selection. When it
        // cannot observe one at all (no seat input yet, or an offer that
        // retired before the snapshot), a compositor that advertises
        // data-control may still answer without focus; which absences consult
        // that fallback is `text_policy::wayland_read`'s business.
        let native = self.clipboard.text(selection, context.focused_offer);
        text_policy::wayland_read(selection, native, || self.data_control_text())
    }

    fn owner(&mut self, selection: ClipboardSelection) -> Result<SelectionOwner, String> {
        if selection == ClipboardSelection::Primary
            && let WaylandPrimarySelection::ProcessLocal(primary) = &self.primary
        {
            return Ok(primary.owner());
        }
        self.clipboard.owner(selection)
    }
}

#[cfg(test)]
#[path = "clipboard/tests/clipboard_test.rs"]
mod tests;

#[cfg(test)]
#[path = "clipboard/tests/contract_test.rs"]
mod contract_tests;
