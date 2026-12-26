//! Non-Linux, non-macOS Unix clipboard PAL (e.g. BSDs): uses `arboard` for
//! `CLIPBOARD` and process-local [`PrivateSelectionStore`] for `PRIMARY`,
//! `SECONDARY`, and custom named selections.

use super::private_selection::{PrivateSelectionStore, is_text_target};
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

enum UnixFallbackRoute {
    NativeClipboard,
    Private,
}

struct ArboardFallbackClipboard {
    clipboard: Clipboard,
    private: PrivateSelectionStore,
}

impl ArboardFallbackClipboard {
    fn new() -> Result<Self, String> {
        Clipboard::new()
            .map(|clipboard| Self {
                clipboard,
                private: PrivateSelectionStore::default(),
            })
            .map_err(|err| format!("failed to initialize the system clipboard: {err}"))
    }

    fn route(selection: &ClipboardSelection) -> UnixFallbackRoute {
        if selection.is_clipboard() {
            UnixFallbackRoute::NativeClipboard
        } else {
            UnixFallbackRoute::Private
        }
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
        match Self::route(selection) {
            UnixFallbackRoute::NativeClipboard => {
                let Some(text) = offer.text_payload() else {
                    return Err(SelectionError::Unsupported(
                        SelectionCapability::BinaryTargets,
                    ));
                };
                self.clipboard
                    .set_text(text)
                    .map_err(|err| transport_error(SelectionOperation::Set, err))
            }
            UnixFallbackRoute::Private => {
                self.private.store(selection, Some(Arc::new(offer.clone())));
                Ok(())
            }
        }
    }

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError> {
        match Self::route(selection) {
            UnixFallbackRoute::NativeClipboard => self
                .clipboard
                .clear()
                .map_err(|err| transport_error(SelectionOperation::Clear, err)),
            UnixFallbackRoute::Private => {
                self.private.store(selection, None);
                Ok(())
            }
        }
    }

    fn get(
        &mut self,
        selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        match Self::route(selection) {
            UnixFallbackRoute::NativeClipboard => match request {
                SelectionRequest::Targets | SelectionRequest::Timestamp => {
                    Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable))
                }
                SelectionRequest::Target(target) => {
                    if !is_text_target(target) {
                        return Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable));
                    }
                    self.clipboard_text().map(TextRead::into_reply)
                }
            },
            UnixFallbackRoute::Private => Ok(self.private.reply(selection, request)),
        }
    }

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        match Self::route(selection) {
            UnixFallbackRoute::NativeClipboard => Ok(self.clipboard_text()?.existence()),
            UnixFallbackRoute::Private => Ok(self.private.existence(selection)),
        }
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        match Self::route(selection) {
            UnixFallbackRoute::NativeClipboard => Ok(SelectionOwner::Unknown),
            UnixFallbackRoute::Private => Ok(self.private.owner(selection)),
        }
    }
}

#[cfg(test)]
pub(super) fn live_backend_for_contract_test() -> Result<impl ClipboardBackend, String> {
    ArboardFallbackClipboard::new()
}
