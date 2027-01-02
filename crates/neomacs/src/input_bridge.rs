//! Bridge between display runtime InputEvent and neovm-core keyboard::InputEvent.
//!
//! GUI and non-Unix frontends send keysyms plus modifier bitmasks; Unix TTYs
//! send uninterpreted byte batches. This module preserves that distinction
//! while converting the display transport into the core input transport.

pub(crate) mod publication;

use neomacs_display_runtime::thread_comm::{
    InputEvent as DisplayEvent, MonitorInfo as DisplayMonitorInfo, PointerAction, PointerPosition,
    PointerTarget, PositionedPointerInput, ScrollDelta, WindowFullscreenMode,
};
use neovm_core::emacs_core::builtins::NeomacsMonitorInfo;
use neovm_core::keyboard::{
    self, FrontendLoadPhase, FrontendWebHistoryItem, FrontendWebHistorySnapshot,
    FrontendWebProcessFailure, FrontendWebValue, FrontendWebViewEvent, InputEvent as KbInputEvent,
    MouseButton,
};
use neovm_core::window::FrameFullscreen;

/// Whether the evaluator still accepts this producer. A native wake failure
/// happens after publication, and must never cause the event to be replayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostInputDelivery {
    Published,
    ReceiverClosed,
}

#[inline]
pub(super) fn finish_host_input_publication(
    result: Result<(), neovm_core::host_input::HostInputPublishError>,
) -> HostInputDelivery {
    match result {
        Ok(()) => HostInputDelivery::Published,
        Err(error) => host_input_publication_error(error),
    }
}

#[cold]
#[inline(never)]
fn host_input_publication_error(
    error: neovm_core::host_input::HostInputPublishError,
) -> HostInputDelivery {
    use neovm_core::host_input::HostInputPublishError;
    match error {
        HostInputPublishError::ReceiverClosed => HostInputDelivery::ReceiverClosed,
        HostInputPublishError::ReceiverClosedAfterPrefix { wake } => {
            match wake {
                neovm_core::host_input::HostInputWakeOutcome::Failed(error) => {
                    tracing::error!(%error, "host input prefix failed to wake evaluator before receiver closure");
                }
                neovm_core::host_input::HostInputWakeOutcome::Notified
                | neovm_core::host_input::HostInputWakeOutcome::ChannelFallback
                | neovm_core::host_input::HostInputWakeOutcome::Closed => {}
            }
            HostInputDelivery::ReceiverClosed
        }
        HostInputPublishError::WakeAfterCommit(error) => {
            tracing::error!(%error, "published host input failed to wake evaluator");
            HostInputDelivery::Published
        }
    }
}

fn convert_web_process_failure(
    failure: &neomacs_webview::WebProcessFailure,
) -> FrontendWebProcessFailure {
    match failure {
        neomacs_webview::WebProcessFailure::Crashed => FrontendWebProcessFailure::Crashed,
        neomacs_webview::WebProcessFailure::ExceededMemoryLimit => {
            FrontendWebProcessFailure::ExceededMemoryLimit
        }
        neomacs_webview::WebProcessFailure::Terminated => FrontendWebProcessFailure::Terminated,
        neomacs_webview::WebProcessFailure::Unresponsive => FrontendWebProcessFailure::Unresponsive,
        neomacs_webview::WebProcessFailure::LaunchFailed => FrontendWebProcessFailure::LaunchFailed,
        neomacs_webview::WebProcessFailure::Other(code) => FrontendWebProcessFailure::Other(*code),
    }
}

fn convert_web_value(value: &neomacs_webview::WebValue) -> FrontendWebValue {
    match value {
        neomacs_webview::WebValue::Null => FrontendWebValue::Null,
        neomacs_webview::WebValue::Bool(value) => FrontendWebValue::Bool(*value),
        neomacs_webview::WebValue::Number(value) => FrontendWebValue::Number(*value),
        neomacs_webview::WebValue::String(value) => FrontendWebValue::String(value.clone()),
        neomacs_webview::WebValue::Array(values) => {
            FrontendWebValue::Array(values.iter().map(convert_web_value).collect())
        }
        neomacs_webview::WebValue::Object(values) => FrontendWebValue::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), convert_web_value(value)))
                .collect(),
        ),
    }
}

fn convert_webview_event(event: &neomacs_webview::WebViewEvent) -> FrontendWebViewEvent {
    use neomacs_webview::WebViewEvent;
    match event {
        WebViewEvent::Ready { id, generation } => FrontendWebViewEvent::Ready {
            id: *id,
            generation: generation.get(),
        },
        WebViewEvent::Failed {
            id,
            generation,
            error,
        } => FrontendWebViewEvent::Failed {
            id: *id,
            generation: generation.get(),
            error: error.clone(),
        },
        WebViewEvent::FrameDropped {
            id,
            generation,
            error,
        } => FrontendWebViewEvent::FrameDropped {
            id: *id,
            generation: generation.get(),
            error: error.clone(),
        },
        WebViewEvent::Closed { id, generation } => FrontendWebViewEvent::Closed {
            id: *id,
            generation: generation.get(),
        },
        WebViewEvent::TitleChanged {
            id,
            generation,
            title,
        } => FrontendWebViewEvent::TitleChanged {
            id: *id,
            generation: generation.get(),
            title: title.clone(),
        },
        WebViewEvent::UriChanged {
            id,
            generation,
            uri,
        } => FrontendWebViewEvent::UriChanged {
            id: *id,
            generation: generation.get(),
            uri: uri.clone(),
        },
        WebViewEvent::LoadProgressChanged {
            id,
            generation,
            progress,
        } => FrontendWebViewEvent::LoadProgressChanged {
            id: *id,
            generation: generation.get(),
            progress: *progress,
        },
        WebViewEvent::LoadChanged {
            id,
            generation,
            phase,
        } => FrontendWebViewEvent::LoadChanged {
            id: *id,
            generation: generation.get(),
            phase: match phase {
                neomacs_webview::LoadPhase::Started => FrontendLoadPhase::Started,
                neomacs_webview::LoadPhase::Redirected => FrontendLoadPhase::Redirected,
                neomacs_webview::LoadPhase::Committed => FrontendLoadPhase::Committed,
                neomacs_webview::LoadPhase::Finished => FrontendLoadPhase::Finished,
            },
        },
        WebViewEvent::LoadFinished {
            id,
            generation,
            navigation,
        } => FrontendWebViewEvent::LoadFinished {
            id: *id,
            generation: generation.get(),
            navigation: navigation.map(neomacs_webview::NavigationId::get),
        },
        WebViewEvent::DownloadRequested {
            id,
            generation,
            uri,
            mime_type,
            file_name,
        } => FrontendWebViewEvent::DownloadRequested {
            id: *id,
            generation: generation.get(),
            uri: uri.clone(),
            mime_type: mime_type.clone(),
            file_name: file_name.clone(),
        },
        WebViewEvent::ScriptFinished {
            view,
            generation,
            request,
            result,
        } => FrontendWebViewEvent::ScriptFinished {
            view: *view,
            generation: generation.get(),
            request: request.get(),
            result: result
                .as_ref()
                .map(convert_web_value)
                .map_err(ToString::to_string),
        },
        WebViewEvent::ProcessFailed {
            id,
            generation,
            failure,
        } => FrontendWebViewEvent::ProcessFailed {
            id: *id,
            generation: generation.get(),
            failure: convert_web_process_failure(failure),
        },
        WebViewEvent::FocusChanged {
            id,
            generation,
            focused,
        } => FrontendWebViewEvent::FocusChanged {
            id: *id,
            generation: generation.get(),
            focused: *focused,
        },
        WebViewEvent::HistoryChanged {
            id,
            generation,
            history,
        } => FrontendWebViewEvent::HistoryChanged {
            id: *id,
            generation: generation.get(),
            history: FrontendWebHistorySnapshot {
                back: history
                    .back
                    .iter()
                    .map(|item| FrontendWebHistoryItem {
                        title: item.title.clone(),
                        uri: item.uri.clone(),
                    })
                    .collect(),
                current: history.current.as_ref().map(|item| FrontendWebHistoryItem {
                    title: item.title.clone(),
                    uri: item.uri.clone(),
                }),
                forward: history
                    .forward
                    .iter()
                    .map(|item| FrontendWebHistoryItem {
                        title: item.title.clone(),
                        uri: item.uri.clone(),
                    })
                    .collect(),
            },
        },
    }
}

pub(crate) fn should_log_display_event(event: &DisplayEvent) -> bool {
    !matches!(
        event,
        DisplayEvent::PositionedPointer(PositionedPointerInput {
            action: PointerAction::Move { .. },
            ..
        })
    )
}

/// Allocation-free result of adapting one display event to the evaluator
/// queue. A positioned pointer input may expand to an observation followed by
/// its action; all other inputs produce at most one event.
#[derive(Debug)]
#[must_use]
pub(crate) struct EvaluatorInputBatch {
    events: [Option<KbInputEvent>; 2],
}

impl EvaluatorInputBatch {
    fn none() -> Self {
        Self {
            events: [None, None],
        }
    }

    fn one(event: KbInputEvent) -> Self {
        Self {
            events: [Some(event), None],
        }
    }

    fn optional(event: Option<KbInputEvent>) -> Self {
        event.map_or_else(Self::none, Self::one)
    }

    fn positioned(observation: Option<KbInputEvent>, action: KbInputEvent) -> Self {
        match observation {
            Some(observation) => Self {
                events: [Some(observation), Some(action)],
            },
            None => Self::one(action),
        }
    }
}

impl IntoIterator for EvaluatorInputBatch {
    type Item = KbInputEvent;
    type IntoIter = std::iter::Flatten<std::array::IntoIter<Option<KbInputEvent>, 2>>;

    fn into_iter(self) -> Self::IntoIter {
        self.events.into_iter().flatten()
    }
}

pub(crate) fn convert_monitor_infos(monitors: &[DisplayMonitorInfo]) -> Vec<NeomacsMonitorInfo> {
    monitors
        .iter()
        .map(|monitor| NeomacsMonitorInfo {
            id: monitor.id,
            x: monitor.x,
            y: monitor.y,
            width: monitor.width,
            height: monitor.height,
            workarea: monitor.workarea,
            scale: monitor.scale,
            width_mm: monitor.width_mm,
            height_mm: monitor.height_mm,
            name: monitor.name.clone(),
        })
        .collect()
}

/// Convert a display runtime input event to a neovm-core keyboard input event.
///
/// The batch is empty for input that should be silently dropped (for example,
/// key releases and modifier-only keys). Presented pointer input expands to an
/// observation immediately followed by its raw evaluator action.
pub(crate) fn convert_display_event(event: &DisplayEvent) -> EvaluatorInputBatch {
    if let DisplayEvent::Tracked { receipt, event } = event {
        let mut batch = convert_display_event(event);
        if let Some(action) = batch.events.iter_mut().rev().find(|event| event.is_some()) {
            *action = Some(KbInputEvent::Tracked {
                receipt: receipt.clone(),
                event: Box::new(action.take().unwrap()),
            });
        }
        return batch;
    }
    if let DisplayEvent::Observed { token, event } = event {
        let mut batch = convert_display_event(event);
        if let Some(action) = batch.events.iter_mut().rev().find(|event| event.is_some()) {
            *action = Some(KbInputEvent::Observed {
                token: *token,
                event: Box::new(action.take().unwrap()),
            });
        }
        return batch;
    }
    if let DisplayEvent::PositionedPointer(input) = event {
        return convert_positioned_pointer_input(*input);
    }
    if let DisplayEvent::FileDrop {
        paths,
        position,
        target,
    } = event
    {
        return convert_drop_input(
            KbInputEvent::FileDrop {
                paths: paths.clone(),
                x: position.x,
                y: position.y,
                target_frame_id: position.target_frame_id,
                time: position.time,
            },
            *position,
            *target,
        );
    }
    if let DisplayEvent::TextDrop {
        text,
        position,
        target,
    } = event
    {
        return convert_drop_input(
            KbInputEvent::TextDrop {
                text: text.clone(),
                x: position.x,
                y: position.y,
                target_frame_id: position.target_frame_id,
                time: position.time,
            },
            *position,
            *target,
        );
    }
    EvaluatorInputBatch::optional(convert_single_display_event(event))
}

fn convert_drop_input(
    drop: KbInputEvent,
    position: PointerPosition,
    target: PointerTarget,
) -> EvaluatorInputBatch {
    let observation = match target {
        PointerTarget::Presented { presentation, hit } => Some(KbInputEvent::PresentedRegion {
            presentation,
            hit,
            x: position.x,
            y: position.y,
            target_frame_id: position.target_frame_id,
        }),
        PointerTarget::Unpresented => None,
    };
    EvaluatorInputBatch::positioned(observation, drop)
}

fn convert_positioned_pointer_input(input: PositionedPointerInput) -> EvaluatorInputBatch {
    let position = input.position;
    let observation = match input.target {
        PointerTarget::Presented { presentation, hit } => Some(KbInputEvent::PresentedRegion {
            presentation,
            hit,
            x: position.x,
            y: position.y,
            target_frame_id: position.target_frame_id,
        }),
        PointerTarget::Unpresented => None,
    };
    let action = match input.action {
        PointerAction::Button {
            button,
            pressed,
            modifiers,
            ..
        } => {
            let button = match button {
                1 => MouseButton::Left,
                2 => MouseButton::Middle,
                3 => MouseButton::Right,
                4 => MouseButton::Button4,
                5 => MouseButton::Button5,
                _ => return EvaluatorInputBatch::none(),
            };
            if pressed {
                KbInputEvent::MousePress {
                    button,
                    x: position.x,
                    y: position.y,
                    modifiers: keyboard::render_modifiers_to_modifiers(modifiers),
                    target_frame_id: position.target_frame_id,
                    time: position.time,
                }
            } else {
                KbInputEvent::MouseRelease {
                    button,
                    x: position.x,
                    y: position.y,
                    modifiers: keyboard::render_modifiers_to_modifiers(modifiers),
                    target_frame_id: position.target_frame_id,
                    time: position.time,
                }
            }
        }
        PointerAction::Move { modifiers } => KbInputEvent::MouseMove {
            x: position.x,
            y: position.y,
            modifiers: keyboard::render_modifiers_to_modifiers(modifiers),
            target_frame_id: position.target_frame_id,
            time: position.time,
        },
        PointerAction::Scroll {
            delta, modifiers, ..
        } => {
            let modifiers = keyboard::render_modifiers_to_modifiers(modifiers);
            match delta {
                ScrollDelta::Lines { x, y, travel } => KbInputEvent::MouseScroll {
                    delta_x: x,
                    delta_y: y,
                    travel,
                    x: position.x,
                    y: position.y,
                    modifiers,
                    target_frame_id: position.target_frame_id,
                    time: position.time,
                },
                ScrollDelta::Pixels { x, y } => KbInputEvent::PixelScroll {
                    delta_x: x,
                    delta_y: y,
                    x: position.x,
                    y: position.y,
                    modifiers,
                    target_frame_id: position.target_frame_id,
                    time: position.time,
                },
            }
        }
        PointerAction::Pinch {
            dx,
            dy,
            scale,
            angle,
            modifiers,
        } => KbInputEvent::Pinch {
            dx,
            dy,
            scale,
            angle,
            x: position.x,
            y: position.y,
            modifiers: keyboard::render_modifiers_to_modifiers(modifiers),
            target_frame_id: position.target_frame_id,
            time: position.time,
        },
        PointerAction::TouchEnd => KbInputEvent::TouchEnd {
            x: position.x,
            y: position.y,
            target_frame_id: position.target_frame_id,
            time: position.time,
        },
    };
    EvaluatorInputBatch::positioned(observation, action)
}

fn convert_single_display_event(event: &DisplayEvent) -> Option<KbInputEvent> {
    match event {
        DisplayEvent::Observed { .. }
        | DisplayEvent::Tracked { .. }
        | DisplayEvent::PositionedPointer(_)
        | DisplayEvent::FileDrop { .. }
        | DisplayEvent::TextDrop { .. } => {
            unreachable!("handled by convert_display_event")
        }
        DisplayEvent::RawTtyBytes {
            bytes,
            emacs_frame_id,
        } => Some(if *emacs_frame_id == 0 {
            // The startup TTY is terminal 0.  Its input must continue to use
            // that terminal's remembered top frame even while a frame on an
            // auxiliary TTY is globally selected.
            KbInputEvent::raw_tty_bytes_for_terminal(bytes.clone(), 0)
        } else {
            KbInputEvent::raw_tty_bytes(bytes.clone(), *emacs_frame_id)
        }),
        DisplayEvent::ScrollBar {
            event,
            modifiers,
            emacs_frame_id,
            time,
        } => Some(KbInputEvent::ScrollBar {
            event: *event,
            modifiers: keyboard::render_modifiers_to_modifiers(*modifiers),
            target_frame_id: *emacs_frame_id,
            time: *time,
        }),
        DisplayEvent::ApplicationOpenFile { path } => Some(KbInputEvent::NativeNonKey {
            kind: keyboard::NativeNonKeyKind::OpenFile(path.clone()),
            emacs_frame_id: 0,
        }),
        DisplayEvent::ApplicationQuit { emacs_frame_id } => Some(KbInputEvent::NativeNonKey {
            kind: keyboard::NativeNonKeyKind::PowerOff,
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::ApplicationShowPreferences { emacs_frame_id } => {
            Some(KbInputEvent::NativeNonKey {
                kind: keyboard::NativeNonKeyKind::ShowPrefs,
                emacs_frame_id: *emacs_frame_id,
            })
        }
        DisplayEvent::Key {
            key,
            modifiers,
            pressed,
            emacs_frame_id,
        } => {
            tracing::debug!(
                "input_bridge: key={:?} mods=0x{:x} pressed={}",
                *key,
                *modifiers,
                *pressed
            );
            let event = keyboard::render_key_transport_to_input_event(
                *key,
                *modifiers,
                *pressed,
                *emacs_frame_id,
            )?;
            tracing::debug!("input_bridge: converted to {:?}", event);
            Some(event)
        }
        DisplayEvent::MenuSelection { index, token } => Some(KbInputEvent::MenuSelection {
            index: *index,
            token: *token,
        }),
        DisplayEvent::ImageStateChanged { event } => {
            Some(KbInputEvent::ImageStateChanged { event: *event })
        }
        DisplayEvent::ToolBarClick {
            index,
            emacs_frame_id,
        } => Some(KbInputEvent::ToolBarClick {
            index: *index,
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::PresentedPointer {
            presentation,
            interaction,
            pressed,
            button,
            x,
            y,
            emacs_frame_id,
            time,
        } => Some(KbInputEvent::PresentedPointer {
            presentation: *presentation,
            interaction: *interaction,
            pressed: *pressed,
            button: *button,
            x: *x,
            y: *y,
            emacs_frame_id: *emacs_frame_id,
            time: *time,
        }),
        DisplayEvent::PresentationActivated {
            presentation,
            emacs_frame_id,
        } => Some(KbInputEvent::PresentationActivated {
            presentation: *presentation,
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::PresentationDiscarded {
            presentation,
            emacs_frame_id,
        } => Some(KbInputEvent::PresentationDiscarded {
            presentation: *presentation,
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::PresentationRetired { presentation } => {
            Some(KbInputEvent::PresentationRetired {
                presentation: *presentation,
            })
        }
        DisplayEvent::MenuBarClick {
            request_id,
            index,
            key,
            menu_x,
            anchor,
            emacs_frame_id,
            time,
        } => Some(KbInputEvent::MenuBarClick {
            request_id: *request_id,
            index: *index,
            key: key.clone(),
            menu_x: *menu_x,
            menu_y: 0.0,
            anchor_x: anchor.x,
            anchor_y: anchor.y,
            anchor_width: anchor.width,
            anchor_height: anchor.height,
            emacs_frame_id: *emacs_frame_id,
            time: *time,
        }),
        DisplayEvent::NativeMenuBarSelection {
            generation,
            frame_id,
            pane_key,
            item_id,
        } => Some(KbInputEvent::NativeMenuBarSelection {
            generation: *generation,
            frame_id: *frame_id,
            pane_key: pane_key.clone(),
            item_id: *item_id,
        }),
        DisplayEvent::NativeMenuBarRefreshRequest {
            generation,
            frame_id,
            pane_key,
            reply_tx,
        } => Some(KbInputEvent::NativeMenuBarRefreshRequest {
            generation: *generation,
            frame_id: *frame_id,
            pane_key: pane_key.clone(),
            reply_tx: reply_tx.clone(),
        }),
        DisplayEvent::SelectionLost {
            selection,
            generation,
        } => Some(KbInputEvent::SelectionLost {
            selection: selection.clone(),
            generation: *generation,
        }),
        DisplayEvent::SelectionRefreshRequest {
            selection,
            generation,
            reply,
        } => Some(KbInputEvent::SelectionRefreshRequest {
            selection: selection.clone(),
            generation: *generation,
            reply: reply.clone(),
        }),
        DisplayEvent::NativeMenuBarItemsDiscarded { generation } => {
            Some(KbInputEvent::NativeMenuBarItemsDiscarded {
                generation: *generation,
            })
        }
        DisplayEvent::NativeToolBarSelection {
            generation,
            frame_id,
            item_id,
            modifiers,
        } => Some(KbInputEvent::NativeToolBarSelection {
            generation: *generation,
            frame_id: *frame_id,
            item_id: *item_id,
            modifiers: *modifiers,
        }),
        DisplayEvent::NativeToolBarToggle { emacs_frame_id } => Some(KbInputEvent::NativeNonKey {
            kind: keyboard::NativeNonKeyKind::ToggleToolbar,
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::WindowResize {
            width,
            height,
            scale_factor,
            emacs_frame_id,
        } => {
            tracing::debug!(
                "input_bridge: resize {}x{} emacs_frame_id=0x{:x}",
                width,
                height,
                emacs_frame_id
            );
            Some(KbInputEvent::Resize {
                width: *width,
                height: *height,
                scale_factor: *scale_factor,
                emacs_frame_id: *emacs_frame_id,
            })
        }
        DisplayEvent::WindowResizeRequestCompleted {
            request_id,
            emacs_frame_id,
        } => Some(KbInputEvent::ResizeRequestCompleted {
            request_id: *request_id,
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::WindowMoved {
            x,
            y,
            emacs_frame_id,
            notify,
        } => Some(KbInputEvent::WindowMoved {
            x: *x,
            y: *y,
            emacs_frame_id: *emacs_frame_id,
            notify: *notify,
        }),
        DisplayEvent::WindowFullscreenChanged {
            mode,
            emacs_frame_id,
        } => Some(KbInputEvent::WindowFullscreenChanged {
            fullscreen: match mode {
                WindowFullscreenMode::None => FrameFullscreen::Windowed,
                WindowFullscreenMode::Fullwidth => FrameFullscreen::Fullwidth,
                WindowFullscreenMode::Fullheight => FrameFullscreen::Fullheight,
                WindowFullscreenMode::Fullboth => FrameFullscreen::Fullboth,
                WindowFullscreenMode::Maximized => FrameFullscreen::Maximized,
                WindowFullscreenMode::Fullscreen => FrameFullscreen::Fullscreen,
            },
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::WindowIconifyChanged {
            transition,
            emacs_frame_id,
        } => Some(KbInputEvent::WindowIconifyChanged {
            transition: *transition,
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::WindowFrameInsetsChanged {
            left,
            top,
            right,
            bottom,
            tool_bar_height,
            emacs_frame_id,
        } => Some(KbInputEvent::WindowFrameInsetsChanged {
            insets: neovm_core::window::NativeFrameInsets::new(*left, *top, *right, *bottom)
                .with_tool_bar_height(*tool_bar_height),
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::WindowClose { emacs_frame_id } => Some(KbInputEvent::WindowClose {
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::ImePreedit {
            text,
            cursor_range,
            emacs_frame_id,
        } => Some(KbInputEvent::ImePreedit {
            text: text.clone(),
            cursor_range: *cursor_range,
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::DisplayDisconnected => Some(KbInputEvent::DisplayDisconnected),
        DisplayEvent::WindowFocus {
            focused,
            emacs_frame_id,
        } => Some(KbInputEvent::Focus {
            focused: *focused,
            emacs_frame_id: *emacs_frame_id,
        }),
        DisplayEvent::MonitorsChanged { monitors } => Some(KbInputEvent::MonitorsChanged {
            monitors: convert_monitor_infos(monitors),
        }),
        // GPU device lost and rebuilt: the evaluator re-resolves media and
        // forces a full redisplay.
        DisplayEvent::DisplayReset => Some(KbInputEvent::DisplayReset),
        DisplayEvent::WebView(event) => Some(KbInputEvent::WebView(convert_webview_event(event))),
        // A shader surface failed to build on the render thread past naga
        // pre-validation: hand it to the evaluator to surface to Lisp.
        DisplayEvent::SurfaceCreateFailed { id, error } => {
            Some(KbInputEvent::SurfaceCreateFailed {
                id: *id,
                error: error.clone(),
            })
        }
        DisplayEvent::FrameShaderFailed { error } => Some(KbInputEvent::FrameShaderFailed {
            error: error.clone(),
        }),
        DisplayEvent::VideoFailed { id, error } => Some(KbInputEvent::VideoFailed {
            id: *id,
            error: error.clone(),
        }),
        #[cfg(feature = "neo-term")]
        DisplayEvent::TerminalCreateFailed { id, error } => {
            Some(KbInputEvent::TerminalCreateFailed {
                id: *id,
                error: error.clone(),
            })
        }
        #[cfg(feature = "neo-term")]
        DisplayEvent::TerminalExited { id } => Some(KbInputEvent::TerminalExited { id: *id }),
        #[cfg(feature = "neo-term")]
        DisplayEvent::TerminalTitleChanged { id, title } => {
            Some(KbInputEvent::TerminalTitleChanged {
                id: *id,
                title: title.clone(),
            })
        }
    }
}

#[cfg(test)]
#[path = "input_bridge/tests/input_bridge_test.rs"]
mod tests;
