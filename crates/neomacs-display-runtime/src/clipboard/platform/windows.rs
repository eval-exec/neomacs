//! Windows clipboard PAL: delegates `PRIMARY` to [`WindowsClipboard`] without
//! touching the Win32 `CLIPBOARD` (owned exclusively by `w32select`).

#[cfg(test)]
use super::ClipboardBackend;
use super::windows_backend::WindowsClipboard;
use super::{BackendWorker, SelectionRefreshClient};
use crate::thread_comm::ClipboardCommand;
use winit::event_loop::OwnedDisplayHandle;

pub(super) struct PlatformClipboard {
    worker: BackendWorker,
}

impl PlatformClipboard {
    pub(super) fn for_display(
        _display: OwnedDisplayHandle,
        _refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        tracing::info!("Clipboard service using the Windows PRIMARY-only backend");
        Ok(Self {
            worker: BackendWorker::start(WindowsClipboard::new())?,
        })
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
    Ok(WindowsClipboard::new())
}
