//! Windows clipboard backend.
//!
//! On Windows, `w32select` is the sole owner of the Win32 desktop `CLIPBOARD`.
//! The display runtime never opens or mutates the OS clipboard (and does not
//! depend on `arboard` on Windows); it stores `PRIMARY`, `SECONDARY`, and
//! custom named selections in process-local [`PrivateSelectionStore`] state
//! and rejects `CLIPBOARD` operations explicitly.

use super::private_selection::PrivateSelectionStore;
use super::{ClipboardBackend, transport_error};
use crate::thread_comm::ClipboardSelection;
use neomacs_display_protocol::{
    SelectionError, SelectionExistence, SelectionOfferData, SelectionOperation, SelectionOwner,
    SelectionReply, SelectionRequest,
};
use std::sync::Arc;

enum WindowsSelectionRoute {
    DesktopClipboard,
    Private,
}

#[derive(Default)]
pub(super) struct WindowsClipboard {
    private: PrivateSelectionStore,
}

impl WindowsClipboard {
    pub(super) fn new() -> Self {
        Self::default()
    }

    fn route(selection: &ClipboardSelection) -> WindowsSelectionRoute {
        if selection.is_clipboard() {
            WindowsSelectionRoute::DesktopClipboard
        } else {
            WindowsSelectionRoute::Private
        }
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
        match Self::route(selection) {
            WindowsSelectionRoute::DesktopClipboard => Err(windows_clipboard_owned_by_w32select(
                SelectionOperation::Set,
            )),
            WindowsSelectionRoute::Private => {
                self.private.store(selection, Some(Arc::new(offer.clone())));
                Ok(())
            }
        }
    }

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError> {
        match Self::route(selection) {
            WindowsSelectionRoute::DesktopClipboard => Err(windows_clipboard_owned_by_w32select(
                SelectionOperation::Clear,
            )),
            WindowsSelectionRoute::Private => {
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
            WindowsSelectionRoute::DesktopClipboard => Err(windows_clipboard_owned_by_w32select(
                SelectionOperation::Get,
            )),
            WindowsSelectionRoute::Private => Ok(self.private.reply(selection, request)),
        }
    }

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        match Self::route(selection) {
            WindowsSelectionRoute::DesktopClipboard => Err(windows_clipboard_owned_by_w32select(
                SelectionOperation::Get,
            )),
            WindowsSelectionRoute::Private => Ok(self.private.existence(selection)),
        }
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        match Self::route(selection) {
            WindowsSelectionRoute::DesktopClipboard => Ok(SelectionOwner::Unknown),
            WindowsSelectionRoute::Private => Ok(self.private.owner(selection)),
        }
    }
}
