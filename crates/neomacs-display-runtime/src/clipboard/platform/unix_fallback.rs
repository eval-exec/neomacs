//! Non-Linux, non-macOS Unix clipboard PAL (e.g. BSDs): uses `arboard` for
//! `CLIPBOARD` and process-local [`PrivateSelection`] for `PRIMARY`.

use super::private_selection::{PrivateSelection, is_text_target, selection_unsupported};
use super::text_policy::{self, TextRead};
use super::{BackendWorker, ClipboardBackend, SelectionRefreshClient, transport_error};
use crate::thread_comm::{ClipboardCommand, ClipboardSelection};
use arboard::Clipboard;
use neomacs_display_protocol::{
    SelectionAbsence, SelectionCapability, SelectionError, SelectionExistence, SelectionOfferData,
    SelectionOperation, SelectionOwner, SelectionReply, SelectionRequest, SelectionValue,
};
use std::sync::Arc;
use winit::event_loop::OwnedDisplayHandle;

pub(super) struct PlatformClipboard {
    worker: BackendWorker,
}

impl PlatformClipboard {
    pub(super) fn for_display(
        _display: OwnedDisplayHandle,
        _refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        tracing::info!("Clipboard service using the arboard Unix fallback backend");
        Ok(Self {
            worker: BackendWorker::start(ArboardFallbackClipboard::new()?)?,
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

struct ArboardFallbackClipboard {
    clipboard: Clipboard,
    primary: PrivateSelection,
}

impl ArboardFallbackClipboard {
    fn new() -> Result<Self, String> {
        Clipboard::new()
            .map(|clipboard| Self {
                clipboard,
                primary: PrivateSelection::default(),
            })
            .map_err(|err| format!("failed to initialize the system clipboard: {err}"))
    }

    fn text_result<T>(
        result: Result<T, arboard::Error>,
        wrap: impl FnOnce(T) -> SelectionValue,
    ) -> Result<TextRead, String> {
        match result {
            Ok(value) => Ok(TextRead::Text(wrap(value))),
            Err(err) => match text_policy::classify_arboard(&err) {
                Some(failure) => Ok(TextRead::from(failure)),
                None => Err(err.to_string()),
            },
        }
    }

    fn clipboard_text(&mut self) -> Result<TextRead, SelectionError> {
        Self::text_result(self.clipboard.get_text(), SelectionValue::Decoded)
            .map_err(|err| transport_error(SelectionOperation::Get, err))
    }
}

impl ClipboardBackend for ArboardFallbackClipboard {
    fn set(
        &mut self,
        selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        if selection.is_primary() {
            self.primary.store(Some(Arc::new(offer.clone())));
            return Ok(());
        }
        if !selection.is_clipboard() {
            return Err(selection_unsupported());
        }
        let Some(text) = offer.text_payload() else {
            return Err(SelectionError::Unsupported(
                SelectionCapability::BinaryTargets,
            ));
        };
        self.clipboard
            .set_text(text)
            .map_err(|err| transport_error(SelectionOperation::Set, err))
    }

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError> {
        if selection.is_primary() {
            self.primary.store(None);
            return Ok(());
        }
        if !selection.is_clipboard() {
            return Err(selection_unsupported());
        }
        self.clipboard
            .clear()
            .map_err(|err| transport_error(SelectionOperation::Clear, err))
    }

    fn get(
        &mut self,
        selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        if selection.is_primary() {
            return Ok(self.primary.reply(request));
        }
        if !selection.is_clipboard() {
            return Err(selection_unsupported());
        }
        match request {
            SelectionRequest::Targets | SelectionRequest::Timestamp => {
                Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable))
            }
            SelectionRequest::Target(target) => {
                if !is_text_target(target) {
                    return Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable));
                }
                self.clipboard_text().map(TextRead::into_reply)
            }
        }
    }

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        if selection.is_primary() {
            return Ok(self.primary.existence());
        }
        if !selection.is_clipboard() {
            return Err(selection_unsupported());
        }
        Ok(self.clipboard_text()?.existence())
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        Ok(match selection {
            s if s.is_clipboard() => SelectionOwner::Unknown,
            s if s.is_primary() => self.primary.owner(),
            _ => SelectionOwner::Unknown,
        })
    }
}

#[cfg(test)]
pub(super) fn live_backend_for_contract_test() -> Result<impl ClipboardBackend, String> {
    ArboardFallbackClipboard::new()
}
