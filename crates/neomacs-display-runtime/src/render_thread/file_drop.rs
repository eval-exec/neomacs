//! Drag-and-drop file transfer state machine for the render thread.
//!
//! Coordinates `DragEntered`, `DragPosition`, `DragLeft`, `DragDropped`, and
//! `DataTransferReceived` across drop-time fetches (X11, macOS, Windows)
//! and Wayland prefetches that can complete before or after the drop.

use std::collections::HashMap;
use winit::data_transfer::{DataTransferId, TypedData};
use winit::dpi::PhysicalPosition;
use winit::event_loop::AsyncRequestSerial;
use winit::window::WindowId;

use crate::thread_comm::{InputEvent, PointerPosition, PointerTarget};

/// Presentation-qualified drop location captured at `DragDropped` time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ResolvedDropTarget {
    pub position: PointerPosition,
    pub target: PointerTarget,
}

#[derive(Debug, Clone)]
struct ActiveDrag {
    window_id: WindowId,
    position: Option<PhysicalPosition<f64>>,
    prefetch_serial: Option<AsyncRequestSerial>,
    cached_paths: Option<Vec<String>>,
}

/// Action the render thread must perform after updating [`FileDropState`] on
/// `WindowEvent::DragDropped`.
#[derive(Debug)]
pub(super) enum DropResolution {
    /// Wayland pre-fetch already completed; emit the returned `FileDrop` event
    /// immediately (or nothing if the payload held no paths/URIs).
    Ready(Option<InputEvent>),
    /// Wayland pre-fetch is still in flight; the resolved drop target has been
    /// attached to its serial so `DataTransferReceived` will emit the event.
    WaitingOnPrefetch,
    /// No pre-fetch is active (X11, macOS, Windows, or pre-fetch unavailable);
    /// fetch `TypeHint::UriList` now and register the returned serial.
    FetchNow,
}

/// Tracks active drags and in-flight URI-list fetches on the render thread.
#[derive(Debug, Default)]
pub(super) struct FileDropState {
    active_drags: HashMap<DataTransferId, ActiveDrag>,
    prefetch_owners: HashMap<AsyncRequestSerial, DataTransferId>,
    pending_drop_fetches: HashMap<AsyncRequestSerial, ResolvedDropTarget>,
}

impl FileDropState {
    pub(super) fn on_drag_entered(
        &mut self,
        id: DataTransferId,
        window_id: WindowId,
        position: Option<PhysicalPosition<f64>>,
        prefetch_serial: Option<AsyncRequestSerial>,
    ) {
        if let Some(previous) = self.active_drags.remove(&id)
            && let Some(serial) = previous.prefetch_serial
        {
            self.prefetch_owners.remove(&serial);
        }
        if let Some(serial) = prefetch_serial {
            self.prefetch_owners.insert(serial, id);
        }
        self.active_drags.insert(
            id,
            ActiveDrag {
                window_id,
                position,
                prefetch_serial,
                cached_paths: None,
            },
        );
    }

    pub(super) fn on_drag_position(
        &mut self,
        id: DataTransferId,
        window_id: WindowId,
        position: PhysicalPosition<f64>,
    ) {
        if let Some(drag) = self.active_drags.get_mut(&id) {
            drag.window_id = window_id;
            drag.position = Some(position);
        } else {
            self.active_drags.insert(
                id,
                ActiveDrag {
                    window_id,
                    position: Some(position),
                    prefetch_serial: None,
                    cached_paths: None,
                },
            );
        }
    }

    pub(super) fn on_drag_left(&mut self, id: DataTransferId) {
        if let Some(drag) = self.active_drags.remove(&id)
            && let Some(serial) = drag.prefetch_serial
        {
            self.prefetch_owners.remove(&serial);
        }
    }

    /// Last physical drag position reported for `id` on `window_id`, if any.
    pub(super) fn drag_position(
        &self,
        id: DataTransferId,
        window_id: WindowId,
    ) -> Option<PhysicalPosition<f64>> {
        self.active_drags
            .get(&id)
            .filter(|drag| drag.window_id == window_id)
            .and_then(|drag| drag.position)
    }

    pub(super) fn on_drag_dropped(
        &mut self,
        id: DataTransferId,
        target: ResolvedDropTarget,
    ) -> DropResolution {
        let Some(drag) = self.active_drags.remove(&id) else {
            return DropResolution::FetchNow;
        };
        if let Some(serial) = drag.prefetch_serial {
            self.prefetch_owners.remove(&serial);
            if let Some(paths) = drag.cached_paths {
                return DropResolution::Ready(Self::build_event(paths, target));
            }
            self.pending_drop_fetches.insert(serial, target);
            return DropResolution::WaitingOnPrefetch;
        }
        if let Some(paths) = drag.cached_paths {
            return DropResolution::Ready(Self::build_event(paths, target));
        }
        DropResolution::FetchNow
    }

    pub(super) fn register_drop_fetch(
        &mut self,
        serial: AsyncRequestSerial,
        target: ResolvedDropTarget,
    ) {
        self.pending_drop_fetches.insert(serial, target);
    }

    pub(super) fn on_data_transfer_received(
        &mut self,
        serial: AsyncRequestSerial,
        paths: Vec<String>,
    ) -> Option<InputEvent> {
        if let Some(target) = self.pending_drop_fetches.remove(&serial) {
            return Self::build_event(paths, target);
        }
        if let Some(id) = self.prefetch_owners.remove(&serial)
            && let Some(drag) = self.active_drags.get_mut(&id)
        {
            drag.cached_paths = Some(paths);
        }
        None
    }

    fn build_event(paths: Vec<String>, target: ResolvedDropTarget) -> Option<InputEvent> {
        if paths.is_empty() {
            return None;
        }
        Some(InputEvent::FileDrop {
            paths,
            position: target.position,
            target: target.target,
        })
    }
}

/// Extract dropped filesystem paths (or fallback non-comment URIs) from winit's
/// `TypedData` payload for `TypeHint::UriList`.
pub(super) fn extract_dropped_paths(value: &dyn TypedData) -> Vec<String> {
    value
        .try_as_uris()
        .map(dropped_paths_from_uris)
        .unwrap_or_default()
}

fn dropped_paths_from_uris(uris: Vec<String>) -> Vec<String> {
    #[cfg(any(
        unix,
        windows,
        target_os = "redox",
        target_os = "wasi",
        target_os = "hermit"
    ))]
    {
        // Match the previous TypedData conversion: use local paths only if
        // the entire list converts. Mixed lists go through the URI fallback.
        let paths: Option<Vec<_>> = uris
            .iter()
            .map(|uri| url::Url::parse(uri).ok()?.to_file_path().ok())
            .collect();
        if let Some(paths) = paths {
            let strings: Vec<_> = paths
                .into_iter()
                .filter_map(|path| path.into_os_string().into_string().ok())
                .collect();
            if !strings.is_empty() {
                return strings;
            }
        }
    }
    uris.into_iter()
        .map(|uri| uri.trim().to_owned())
        .filter(|uri| !uri.is_empty() && !uri.starts_with('#'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(unix, windows))]
    #[test]
    fn dropped_file_uris_decode_to_paths() {
        let path = if cfg!(windows) {
            r"C:\Users\me\café #1.txt"
        } else {
            "/home/me/café #1.txt"
        };
        let uri = url::Url::from_file_path(path).unwrap().to_string();
        assert_eq!(dropped_paths_from_uris(vec![uri]), [path]);
    }

    #[test]
    fn mixed_file_and_remote_drops_keep_the_uri_list() {
        let file = "file:///C:/my%20file";
        let remote = "https://example.com/resource";
        assert_eq!(
            dropped_paths_from_uris(vec![
                file.to_owned(),
                format!(" {remote} "),
                " # comment ".to_owned(),
                " ".to_owned(),
            ]),
            [file, remote]
        );
    }

    fn target(x: f32, y: f32, frame_id: u64) -> ResolvedDropTarget {
        ResolvedDropTarget {
            position: PointerPosition {
                x,
                y,
                target_frame_id: frame_id,
                time: neomacs_display_protocol::frame_time::observe_platform_now(),
            },
            target: PointerTarget::Presented {
                presentation: 7,
                hit: None,
            },
        }
    }

    #[test]
    fn wayland_prefetch_completing_before_drop_emits_immediately_on_drop() {
        let mut state = FileDropState::default();
        let id = DataTransferId::from_raw(1);
        let win = WindowId::from_raw(10);
        let serial = AsyncRequestSerial::get();

        state.on_drag_entered(
            id,
            win,
            Some(PhysicalPosition::new(12.0, 24.0)),
            Some(serial),
        );
        state.on_drag_position(id, win, PhysicalPosition::new(80.0, 120.0));
        assert_eq!(
            state.drag_position(id, win),
            Some(PhysicalPosition::new(80.0, 120.0))
        );

        assert!(
            state
                .on_data_transfer_received(serial, vec!["/tmp/a.txt".to_string()])
                .is_none()
        );

        let resolution = state.on_drag_dropped(id, target(40.0, 60.0, 3));
        match resolution {
            DropResolution::Ready(Some(InputEvent::FileDrop {
                paths,
                position,
                target: pointer_target,
            })) => {
                assert_eq!(paths, vec!["/tmp/a.txt"]);
                assert_eq!(
                    position,
                    PointerPosition {
                        x: 40.0,
                        y: 60.0,
                        target_frame_id: 3,
                        time: position.time,
                    }
                );
                assert_eq!(
                    pointer_target,
                    PointerTarget::Presented {
                        presentation: 7,
                        hit: None,
                    }
                );
            }
            other => panic!("expected Ready(Some(FileDrop)), got {other:?}"),
        }
    }

    #[test]
    fn wayland_drop_arriving_before_prefetch_reply_emits_when_reply_arrives() {
        let mut state = FileDropState::default();
        let id = DataTransferId::from_raw(2);
        let win = WindowId::from_raw(11);
        let serial = AsyncRequestSerial::get();

        state.on_drag_entered(id, win, None, Some(serial));
        assert!(matches!(
            state.on_drag_dropped(id, target(15.0, 25.0, 4)),
            DropResolution::WaitingOnPrefetch
        ));

        let emitted = state.on_data_transfer_received(serial, vec!["/tmp/dir".to_string()]);
        match emitted {
            Some(InputEvent::FileDrop {
                paths, position, ..
            }) => {
                assert_eq!(paths, vec!["/tmp/dir"]);
                assert_eq!(position.x, 15.0);
                assert_eq!(position.y, 25.0);
                assert_eq!(position.target_frame_id, 4);
            }
            other => panic!("expected FileDrop on prefetch completion, got {other:?}"),
        }
    }

    #[test]
    fn x11_fetch_on_drop_emits_when_selection_notify_arrives() {
        let mut state = FileDropState::default();
        let id = DataTransferId::from_raw(3);
        let win = WindowId::from_raw(12);
        let serial = AsyncRequestSerial::get();

        state.on_drag_entered(id, win, None, None);
        state.on_drag_position(id, win, PhysicalPosition::new(30.0, 45.0));
        let drop_target = target(30.0, 45.0, 5);
        assert!(matches!(
            state.on_drag_dropped(id, drop_target),
            DropResolution::FetchNow
        ));
        state.register_drop_fetch(serial, drop_target);

        let emitted = state.on_data_transfer_received(
            serial,
            vec!["/tmp/one.txt".to_string(), "/tmp/two.txt".to_string()],
        );
        match emitted {
            Some(InputEvent::FileDrop {
                paths, position, ..
            }) => {
                assert_eq!(paths, vec!["/tmp/one.txt", "/tmp/two.txt"]);
                assert_eq!(position.target_frame_id, 5);
            }
            other => panic!("expected FileDrop after register_drop_fetch, got {other:?}"),
        }
    }

    #[test]
    fn drag_left_cancels_in_flight_wayland_prefetch() {
        let mut state = FileDropState::default();
        let id = DataTransferId::from_raw(4);
        let win = WindowId::from_raw(13);
        let serial = AsyncRequestSerial::get();

        state.on_drag_entered(id, win, Some(PhysicalPosition::new(5.0, 5.0)), Some(serial));
        state.on_drag_left(id);
        assert_eq!(state.drag_position(id, win), None);
        assert!(
            state
                .on_data_transfer_received(serial, vec!["/tmp/ghost.txt".to_string()])
                .is_none()
        );
    }

    #[test]
    fn empty_drop_payload_emits_no_event() {
        let mut state = FileDropState::default();
        let id = DataTransferId::from_raw(5);
        let win = WindowId::from_raw(14);
        let serial = AsyncRequestSerial::get();

        state.on_drag_entered(id, win, None, Some(serial));
        assert!(
            state
                .on_data_transfer_received(serial, Vec::new())
                .is_none()
        );
        assert!(matches!(
            state.on_drag_dropped(id, target(1.0, 2.0, 6)),
            DropResolution::Ready(None)
        ));
    }
}
