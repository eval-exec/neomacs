//! Portable clipboard service orchestration and platform abstraction layer.
//!
//! Platform selection happens ONCE at the module boundary below (`mod platform`):
//! - Linux (`clipboard/platform/linux.rs`): Winit Wayland reader, native X11
//!   worker, or `arboard` fallback.
//! - macOS (`clipboard/platform/macos.rs`): native `NSPasteboard` backend and
//!   cloneable `ClipboardSender` for AppKit's `menuNeedsUpdate:`.
//! - Windows (`clipboard/platform/windows.rs`): `WindowsClipboard`
//!   (`PRIMARY`, `SECONDARY`, and named selections in process-local state;
//!   `CLIPBOARD` owned exclusively by `w32select`, with no `arboard`
//!   dependency).
//! - Other Unix (`clipboard/platform/unix_fallback.rs`): `arboard` for
//!   `CLIPBOARD` and process-local `PrivateSelectionStore` for `PRIMARY`,
//!   `SECONDARY`, and named selections.

use crate::thread_comm::{ClipboardCommand, ClipboardSelection};
use crossbeam_channel::{Receiver, Sender};
use neomacs_display_protocol::{
    SelectionError, SelectionExistence, SelectionOfferData, SelectionOperation, SelectionOwner,
    SelectionReply, SelectionRequest,
};
use std::thread::JoinHandle;
use std::time::Duration;
use winit::event_loop::OwnedDisplayHandle;

#[cfg(any(not(target_os = "macos"), test))]
#[path = "clipboard/private_selection.rs"]
mod private_selection;
#[cfg(test)]
pub(crate) use private_selection::PrivateSelection;
#[cfg(any(target_os = "linux", test))]
pub(crate) use private_selection::{PrivateSelectionStore, local_value_from_entry};

#[cfg(all(unix, not(target_os = "macos")))]
#[path = "clipboard/text_policy.rs"]
mod text_policy;

#[cfg(any(target_os = "windows", test))]
#[path = "clipboard/windows_backend.rs"]
mod windows_backend;

std::cfg_select! {
    target_os = "linux" => {
        #[path = "clipboard/wayland_clipboard.rs"]
        mod wayland_clipboard;
        #[path = "clipboard/wayland_data_control.rs"]
        mod wayland_data_control;
        #[path = "clipboard/x11_clipboard.rs"]
        mod x11_clipboard;
        #[path = "clipboard/platform/linux.rs"]
        mod platform;

        pub(crate) use wayland_clipboard::WinitWaylandClient;
    }
    target_os = "macos" => {
        #[path = "clipboard/macos_pasteboard.rs"]
        mod macos_pasteboard;
        #[path = "clipboard/platform/macos.rs"]
        mod platform;

        pub(crate) use platform::ClipboardSender;
    }
    target_os = "windows" => {
        #[path = "clipboard/platform/windows.rs"]
        mod platform;
    }
    _ => {
        #[path = "clipboard/platform/unix_fallback.rs"]
        mod platform;
    }
}

#[cfg(any(target_os = "linux", test))]
#[path = "clipboard/wayland_selection.rs"]
pub(crate) mod wayland_selection;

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
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    input: Option<Sender<crate::thread_comm::InputEvent>>,
}

impl SelectionRefreshClient {
    pub(crate) fn new(input: Sender<crate::thread_comm::InputEvent>) -> Self {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            Self { input: Some(input) }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = input;
            Self {}
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn refresh(
        &self,
        selection: &ClipboardSelection,
        generation: neomacs_display_protocol::SelectionGeneration,
    ) -> Option<std::sync::Arc<SelectionOfferData>> {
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

    #[cfg(any(target_os = "linux", target_os = "macos"))]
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

fn transport_error(
    operation: SelectionOperation,
    detail: impl std::fmt::Display,
) -> SelectionError {
    SelectionError::Transport {
        operation,
        detail: detail.to_string(),
    }
}

enum ServiceCommand {
    Request(ClipboardCommand),
    Shutdown { acknowledged: Sender<()> },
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
    inner: platform::PlatformClipboard,
}

impl ClipboardService {
    pub(crate) fn for_display(
        display: OwnedDisplayHandle,
        refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        Ok(Self {
            inner: platform::PlatformClipboard::for_display(display, refresh)?,
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn selection_refresh(&self) -> SelectionRefreshClient {
        self.inner.selection_refresh()
    }

    /// A handle the AppKit menu-bar delegate keeps so `menuNeedsUpdate:` can
    /// forward clipboard requests while it waits for the evaluator.
    #[cfg(target_os = "macos")]
    pub(crate) fn sender(&self) -> ClipboardSender {
        self.inner.sender()
    }

    /// The text of PRIMARY, for the Services menu.
    #[cfg(target_os = "macos")]
    pub(crate) fn primary_text(&self) -> crate::render_thread::macos_services::PrimaryText {
        self.inner.primary_text()
    }

    /// The foreign-selection reader when Winit owns the devices.
    #[cfg(target_os = "linux")]
    pub(crate) fn wayland_reader(&self) -> Option<std::sync::Arc<WinitWaylandClient>> {
        self.inner.wayland_reader()
    }

    /// Submit a request to the serialized worker.
    pub(crate) fn submit(&self, command: ClipboardCommand) {
        self.inner.submit(command);
    }

    #[cfg(test)]
    fn with_backend(backend: impl ClipboardBackend + 'static) -> Self {
        Self {
            inner: platform::PlatformClipboard::with_backend(backend),
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn for_x11_display(
        display_name: Option<&str>,
        refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        Ok(Self {
            inner: platform::PlatformClipboard::for_x11_display(display_name, refresh)?,
        })
    }
}

fn run_worker(mut backend: Box<dyn ClipboardBackend>, commands: Receiver<ServiceCommand>) {
    let mut last_poll = std::time::Instant::now();
    loop {
        let command = match backend.poll_interval() {
            Some(interval) => {
                let remaining = interval.saturating_sub(last_poll.elapsed());
                if remaining.is_zero() {
                    backend.poll();
                    last_poll = std::time::Instant::now();
                    match commands.try_recv() {
                        Ok(command) => Some(command),
                        Err(crossbeam_channel::TryRecvError::Empty) => continue,
                        Err(crossbeam_channel::TryRecvError::Disconnected) => None,
                    }
                } else {
                    match commands.recv_timeout(remaining) {
                        Ok(command) => Some(command),
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                            backend.poll();
                            last_poll = std::time::Instant::now();
                            continue;
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => None,
                    }
                }
            }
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
        if let Some(interval) = backend.poll_interval()
            && last_poll.elapsed() >= interval
        {
            backend.poll();
            last_poll = std::time::Instant::now();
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

#[cfg(test)]
#[path = "clipboard/tests/clipboard_test.rs"]
mod tests;

#[cfg(test)]
#[path = "clipboard/tests/contract_test.rs"]
mod contract_tests;
