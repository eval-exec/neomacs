//! Linux clipboard PAL: Winit Wayland selection reader, native X11 worker,
//! or `arboard` fallback when no native display handle matches.

use super::private_selection::{PrivateSelectionStore, is_text_target};
use super::text_policy::{self, TextRead};
use super::wayland_clipboard::WinitWaylandClient;
use super::x11_clipboard::X11ClipboardWorker;
use super::{
    BackendWorker, ClipboardBackend, SelectionRefreshClient, reject_command, transport_error,
};
use crate::thread_comm::{ClipboardCommand, ClipboardSelection};
use arboard::{ClearExtLinux, Clipboard, GetExtLinux, LinuxClipboardKind, SetExtLinux};
use neomacs_display_protocol::{
    SelectionAbsence, SelectionCapability, SelectionError, SelectionExistence, SelectionOfferData,
    SelectionOperation, SelectionOwner, SelectionReply, SelectionRequest, SelectionValue,
};
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use std::sync::Arc;
use winit::event_loop::OwnedDisplayHandle;

/// Which component owns the Linux selection devices.
///
/// On Wayland exactly one component may bind a seat's `wl_data_device` and
/// `zwp_primary_selection_device_v1`; a second owner never receives the
/// compositor's selection events. Winit owns both devices for the whole
/// process, so the clipboard service keeps only a foreign-pipe reader and the
/// render thread performs every store, disown, and ownership query on the
/// event loop. X11 and the arboard fallback run on dedicated worker threads.
enum ClipboardRoute {
    WinitWayland(Arc<WinitWaylandClient>),
    X11(X11ClipboardWorker),
    Backend(BackendWorker),
}

pub(super) struct PlatformClipboard {
    route: ClipboardRoute,
    refresh: SelectionRefreshClient,
}

impl PlatformClipboard {
    pub(super) fn for_display(
        display: OwnedDisplayHandle,
        refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        let raw_display = display
            .display_handle()
            .map_err(|err| format!("failed to access the native display: {err}"))?
            .as_raw();
        if matches!(raw_display, RawDisplayHandle::Wayland(_)) {
            tracing::info!("Clipboard service delegating Wayland selections to Winit");
            let reader = WinitWaylandClient::new(display)?;
            return Ok(Self {
                route: ClipboardRoute::WinitWayland(Arc::new(reader)),
                refresh,
            });
        }
        if matches!(
            raw_display,
            RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)
        ) {
            tracing::info!("Clipboard service using the native X11 backend");
            return Ok(Self {
                route: ClipboardRoute::X11(X11ClipboardWorker::start(None, refresh.clone())?),
                refresh,
            });
        }

        tracing::info!("Clipboard service using the arboard platform backend");
        Ok(Self {
            route: ClipboardRoute::Backend(BackendWorker::start(ArboardLinuxClipboard::new()?)?),
            refresh,
        })
    }

    pub(super) fn selection_refresh(&self) -> SelectionRefreshClient {
        self.refresh.clone()
    }

    pub(super) fn wayland_reader(&self) -> Option<Arc<WinitWaylandClient>> {
        match &self.route {
            ClipboardRoute::WinitWayland(reader) => Some(Arc::clone(reader)),
            ClipboardRoute::X11(_) | ClipboardRoute::Backend(_) => None,
        }
    }

    pub(super) fn submit(&self, command: ClipboardCommand) {
        match &self.route {
            ClipboardRoute::Backend(worker) => worker.submit(command),
            ClipboardRoute::X11(worker) => worker.submit(command),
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
    pub(super) fn with_backend(backend: impl ClipboardBackend + 'static) -> Self {
        Self {
            route: ClipboardRoute::Backend(
                BackendWorker::start(backend).expect("clipboard worker should start"),
            ),
            refresh: SelectionRefreshClient::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn for_x11_display(
        display_name: Option<&str>,
        refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        Ok(Self {
            route: ClipboardRoute::X11(X11ClipboardWorker::start(display_name, refresh.clone())?),
            refresh,
        })
    }
}

enum ArboardLinuxRoute {
    Native(LinuxClipboardKind),
    Private,
}

struct ArboardLinuxClipboard {
    clipboard: Clipboard,
    private: PrivateSelectionStore,
}

impl ArboardLinuxClipboard {
    fn new() -> Result<Self, String> {
        Clipboard::new()
            .map(|clipboard| Self {
                clipboard,
                private: PrivateSelectionStore::default(),
            })
            .map_err(|err| format!("failed to initialize the system clipboard: {err}"))
    }

    fn route(selection: &ClipboardSelection) -> ArboardLinuxRoute {
        if selection.is_clipboard() {
            ArboardLinuxRoute::Native(LinuxClipboardKind::Clipboard)
        } else if selection.is_primary() {
            ArboardLinuxRoute::Native(LinuxClipboardKind::Primary)
        } else {
            ArboardLinuxRoute::Private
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

    fn set_native_text(
        &mut self,
        kind: LinuxClipboardKind,
        text: Option<&str>,
        operation: SelectionOperation,
    ) -> Result<(), SelectionError> {
        match text {
            Some(text) => self.clipboard.set().clipboard(kind).text(text.to_owned()),
            None => self.clipboard.clear_with().clipboard(kind),
        }
        .map_err(|err| transport_error(operation, err))
    }

    fn native_text(&mut self, kind: LinuxClipboardKind) -> Result<TextRead, SelectionError> {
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
}

impl ClipboardBackend for ArboardLinuxClipboard {
    fn set(
        &mut self,
        selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        match Self::route(selection) {
            ArboardLinuxRoute::Native(kind) => {
                let Some(text) = offer.text_payload() else {
                    return Err(SelectionError::Unsupported(
                        SelectionCapability::BinaryTargets,
                    ));
                };
                self.set_native_text(kind, Some(&text), SelectionOperation::Set)
            }
            ArboardLinuxRoute::Private => {
                self.private.store(selection, Some(Arc::new(offer.clone())));
                Ok(())
            }
        }
    }

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError> {
        match Self::route(selection) {
            ArboardLinuxRoute::Native(kind) => {
                self.set_native_text(kind, None, SelectionOperation::Clear)
            }
            ArboardLinuxRoute::Private => {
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
            ArboardLinuxRoute::Native(kind) => match request {
                SelectionRequest::Targets | SelectionRequest::Timestamp => {
                    Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable))
                }
                SelectionRequest::Target(target) => {
                    if !is_text_target(target) {
                        return Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable));
                    }
                    self.native_text(kind).map(TextRead::into_reply)
                }
            },
            ArboardLinuxRoute::Private => Ok(self.private.reply(selection, request)),
        }
    }

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        match Self::route(selection) {
            ArboardLinuxRoute::Native(kind) => Ok(self.native_text(kind)?.existence()),
            ArboardLinuxRoute::Private => Ok(self.private.existence(selection)),
        }
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        match Self::route(selection) {
            ArboardLinuxRoute::Native(_) => Ok(SelectionOwner::Unknown),
            ArboardLinuxRoute::Private => Ok(self.private.owner(selection)),
        }
    }
}

#[cfg(test)]
pub(super) fn live_backend_for_contract_test() -> Result<impl ClipboardBackend, String> {
    ArboardLinuxClipboard::new()
}
