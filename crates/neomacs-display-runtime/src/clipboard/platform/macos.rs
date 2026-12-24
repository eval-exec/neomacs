//! macOS clipboard PAL: native `NSPasteboard` backend on a serialized worker
//! plus the cloneable [`ClipboardSender`] handle for AppKit's `menuNeedsUpdate:`.

#[cfg(test)]
use super::ClipboardBackend;
use super::macos_pasteboard::MacosPasteboardClipboard;
use super::{BackendWorker, SelectionRefreshClient, ServiceCommand, submit_to_sender};
use crate::thread_comm::ClipboardCommand;
use crossbeam_channel::Sender;
use winit::event_loop::OwnedDisplayHandle;

/// Cloneable handle for forwarding [`ClipboardCommand`]s to the background
/// clipboard worker without borrowing `RenderApp`. AppKit's
/// `menuNeedsUpdate:` holds the render thread while the evaluator runs a menu
/// item's `:enable` form, which may block on `gui-backend-selection-exists-p`.
#[derive(Clone)]
pub(crate) struct ClipboardSender {
    commands: Sender<ServiceCommand>,
}

impl ClipboardSender {
    pub(crate) fn submit(&self, command: ClipboardCommand) {
        submit_to_sender(&self.commands, command);
    }
}

pub(super) struct PlatformClipboard {
    worker: BackendWorker,
}

impl PlatformClipboard {
    pub(super) fn for_display(
        _display: OwnedDisplayHandle,
        refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        tracing::info!("Clipboard service using the native NSPasteboard backend");
        Ok(Self {
            worker: BackendWorker::start(MacosPasteboardClipboard::new(refresh)?)?,
        })
    }

    pub(super) fn sender(&self) -> ClipboardSender {
        ClipboardSender {
            commands: self.worker.commands.clone(),
        }
    }

    pub(super) fn submit(&self, command: ClipboardCommand) {
        self.worker.submit(command);
    }

    #[cfg(test)]
    pub(super) fn with_backend(backend: impl ClipboardBackend + 'static) -> Self {
        Self {
            worker: BackendWorker::start(backend).expect("clipboard worker should start"),
        }
    }
}

#[cfg(test)]
pub(super) fn live_backend_for_contract_test() -> Result<impl ClipboardBackend, String> {
    MacosPasteboardClipboard::new(SelectionRefreshClient::default())
}
