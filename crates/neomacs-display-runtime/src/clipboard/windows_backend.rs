//! Windows clipboard backend.
//!
//! On Windows, `w32select` is the sole owner of the Win32 desktop `CLIPBOARD`.
//! The display runtime never opens or mutates the OS clipboard (and does not
//! depend on `arboard` on Windows); it stores `PRIMARY` in process-local
//! [`PrivateSelection`] state and rejects `CLIPBOARD` operations explicitly.

use super::private_selection::{PrivateSelection, selection_unsupported};
use super::{ClipboardBackend, transport_error};
use crate::thread_comm::ClipboardSelection;
use neomacs_display_protocol::{
    SelectionError, SelectionExistence, SelectionOfferData, SelectionOperation, SelectionOwner,
    SelectionReply, SelectionRequest,
};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct WindowsClipboard {
    primary: PrivateSelection,
}

impl WindowsClipboard {
    pub(super) fn new() -> Self {
        Self::default()
    }
}

fn windows_clipboard_owned_by_w32select(operation: SelectionOperation) -> SelectionError {
    transport_error(operation, "Windows clipboard is owned by w32select")
}

impl ClipboardBackend for WindowsClipboard {
    fn set(
        &mut self,
        selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        match selection {
            s if s.is_clipboard() => Err(windows_clipboard_owned_by_w32select(
                SelectionOperation::Set,
            )),
            s if s.is_primary() => {
                self.primary.store(Some(Arc::new(offer.clone())));
                Ok(())
            }
            _ => Err(selection_unsupported()),
        }
    }

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError> {
        match selection {
            s if s.is_clipboard() => Err(windows_clipboard_owned_by_w32select(
                SelectionOperation::Clear,
            )),
            s if s.is_primary() => {
                self.primary.store(None);
                Ok(())
            }
            _ => Err(selection_unsupported()),
        }
    }

    fn get(
        &mut self,
        selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        match selection {
            s if s.is_clipboard() => Err(windows_clipboard_owned_by_w32select(
                SelectionOperation::Get,
            )),
            s if s.is_primary() => Ok(self.primary.reply(request)),
            _ => Err(selection_unsupported()),
        }
    }

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        match selection {
            s if s.is_clipboard() => Err(windows_clipboard_owned_by_w32select(
                SelectionOperation::Get,
            )),
            s if s.is_primary() => Ok(self.primary.existence()),
            _ => Err(selection_unsupported()),
        }
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        Ok(match selection {
            s if s.is_clipboard() => SelectionOwner::Unknown,
            s if s.is_primary() => self.primary.owner(),
            _ => SelectionOwner::Unknown,
        })
    }
}
