//! Pointer, wheel, and hover handling for winit window events.

use super::RenderApp;
use super::frame_windows::{ChromePress, GuiFrameWindowState};
use super::input::{MenuBarHit, frame_chrome_hit, frame_chrome_owns_pointer};
use super::scroll_bar_grab::{PressedTrack, ScrollBarGrab, WindowScrollBarGrab};
use super::state::PointerCursorIntent;
use super::state::PresentedInteractionKey;
#[cfg(feature = "webview")]
use super::state::WebViewPointerCapture;
#[cfg(feature = "webview")]
use crate::backend::wgpu::NEOMACS_META_MASK;
use crate::backend::wgpu::{NEOMACS_CTRL_MASK, NEOMACS_SHIFT_MASK, NEOMACS_SUPER_MASK};
use crate::core::frame_glyphs::FrameGlyph;
use crate::thread_comm::{
    InputEvent, PointerAction, PointerPosition, PointerTarget, PositionedPointerInput, ScrollDelta,
};
use neomacs_display_protocol::PresentationFramePoint;
use neomacs_display_protocol::ScrollBarToolkit;
use neomacs_display_protocol::frame_chrome::{ChromeAction, FrameChromeKind};
use neomacs_display_protocol::frame_time::{EventTime, observe_platform_now};
#[cfg(any(test, feature = "webview"))]
use neomacs_webview::WebViewScrollDelta;
#[cfg(feature = "webview")]
use neomacs_webview::{
    ButtonState, PointerButton, WebContentPoint, WebViewInput, WebViewInputTarget, WebViewModifiers,
};

use winit::dpi::PhysicalPosition;
use winit::event::{DeviceId, ElementState, MouseButton, MouseScrollDelta, TouchPhase};
use winit::window::WindowId;

/// Why a window event brought a pointer position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PointerReport {
    /// The pointer moved or entered the window: the editor hears of it.
    Motion,
    /// A button event says where it happened.  The position travels in the
    /// button's own event; GNU's ButtonPress and ButtonRelease handlers never
    /// call `note_mouse_movement` (xterm.c, w32term.c, nsterm.m), so it is not
    /// a movement for the editor to read.
    Location,
}

// Embedded browsers own their distance policy and fractional viewport. Do not
// impose the editor's integral Lisp boundary on their input.
#[cfg(any(test, feature = "webview"))]
fn webview_scroll_delta(delta: MouseScrollDelta, scale: f64) -> Option<WebViewScrollDelta> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    match delta {
        MouseScrollDelta::LineDelta(x, y) | MouseScrollDelta::ContinuousLineDelta(x, y)
            if x.is_finite() && y.is_finite() =>
        {
            Some(WebViewScrollDelta::Lines { x, y })
        }
        MouseScrollDelta::PixelDelta(p) if p.x.is_finite() && p.y.is_finite() => {
            Some(WebViewScrollDelta::Pixels {
                x: (p.x / scale) as f32,
                y: (p.y / scale) as f32,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "pointer_events/tests/webview_scroll_test.rs"]
mod webview_scroll_test;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PointerOwner {
    Child {
        frame_id: u64,
        x: f32,
        y: f32,
    },
    Root {
        frame_id: u64,
        x: f32,
        y: f32,
    },
    /// Live surface area not covered by the immutable root presentation.
    Expose {
        frame_id: u64,
        x: f32,
        y: f32,
    },
}

#[cfg(all(test, feature = "webview"))]
#[path = "tests/pointer_events_webview_test.rs"]
mod webview_tests;

#[cfg(test)]
#[path = "pointer_events/tests/shader_surface_test.rs"]
mod shader_surface_tests;

#[cfg(test)]
#[path = "tests/pointer_events_test.rs"]
mod native_chrome_tests;

impl PointerOwner {
    pub(super) fn target(self) -> Option<(f32, f32, u64)> {
        match self {
            Self::Expose { .. } => None,
            Self::Child { frame_id, x, y } | Self::Root { frame_id, x, y } => {
                Some((x, y, frame_id))
            }
        }
    }

    /// Raw evaluator input still names the live frame in expose area, while
    /// presentation-qualified hit testing must not.
    pub(super) fn raw_target(self) -> Option<(f32, f32, u64)> {
        match self {
            Self::Child { frame_id, x, y }
            | Self::Root { frame_id, x, y }
            | Self::Expose { frame_id, x, y } => Some((x, y, frame_id)),
        }
    }

    /// Popup handling deliberately delegates menu/chrome clicks back to the
    /// existing popup branch, but never exposes an underlying presented target.
    pub(super) fn permits_root_chrome(self) -> bool {
        !matches!(self, Self::Child { .. })
    }

    pub(super) fn owns_root_hover(self) -> bool {
        matches!(self, Self::Root { .. })
    }
}

#[cfg(feature = "webview")]
#[derive(Clone, Copy, Debug, PartialEq)]
struct WebViewPointerHit {
    view: neomacs_display_protocol::WebViewId,
    position: WebContentPoint,
}

#[cfg(feature = "webview")]
#[derive(Clone, Copy, Debug, PartialEq)]
struct ResolvedWebViewPointer {
    target: WebViewDeliveryTarget,
    position: WebContentPoint,
}

#[cfg(feature = "webview")]
#[derive(Clone, Copy, Debug, PartialEq)]
enum WebViewWheelAction {
    /// Forward a representable scroll delta to the owning WebView.
    Forward {
        target: WebViewDeliveryTarget,
        position: WebContentPoint,
        delta: WebViewScrollDelta,
        modifiers: WebViewModifiers,
    },
    /// The wheel gesture landed on a WebView, so Emacs must not scroll,
    /// but the raw platform delta was non-finite or unrepresentable.
    DropInvalidDelta,
}

/// Exclusive routing decision for one native mouse-wheel / trackpad-scroll event.
///
/// Matches GNU Emacs (`src/xterm.c:21734-21755, 22676-22836`,
/// `src/xwidget.c:204-227`, and native AppKit `WKWebView` subview hit-testing):
/// a wheel gesture landing on an embedded WebView belongs exclusively to that
/// WebView and must not also emit an Emacs wheel event or compositor scroll
/// prediction.
enum WheelRoute {
    #[cfg(feature = "webview")]
    WebView(WebViewWheelAction),
    Emacs {
        position: PointerPosition,
        target: PointerTarget,
        outcome: super::scroll_input::ScrollOutcome,
    },
}

#[cfg(feature = "webview")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WebViewDeliveryTarget {
    Current(neomacs_display_protocol::WebViewId),
    Captured(WebViewInputTarget),
}

#[cfg(feature = "webview")]
impl WebViewDeliveryTarget {
    fn resolve(self, system: &neomacs_webview::WebViewSystem) -> Option<WebViewInputTarget> {
        match self {
            Self::Current(view) => system.presented_target(view),
            Self::Captured(target) => Some(target),
        }
    }

    const fn view(self) -> neomacs_display_protocol::WebViewId {
        match self {
            Self::Current(view) => view,
            Self::Captured(target) => target.view(),
        }
    }
}

/// Search a glyph buffer for an inline WebView under `point`.
///
/// Takes the witnessed point rather than coordinates for the reason
/// [`PresentedHitQuery`](neomacs_display_protocol::PresentedHitQuery) does:
/// the widget rects belong to the destination presentation, so a pointer
/// position that has not been through the projection names a different pixel
/// for as long as the widget's pane is moving.
#[cfg(feature = "webview")]
fn webview_glyph_hit_test(
    glyphs: &[FrameGlyph],
    point: PresentationFramePoint,
) -> Option<WebViewPointerHit> {
    let point = point.in_frame_space();
    for glyph in glyphs.iter().rev() {
        // The pointer target is the widget itself, GNU `xww->width` by
        // `xww->height` at the glyph origin, minus what the text-area clip
        // hides: the same content-and-clip pair `collect_frame_webviews`
        // places the native view with, so hits and placement cannot differ.
        if let FrameGlyph::Xwidget {
            webview_id,
            presentation,
            ..
        } = glyph
        {
            let Ok(Some(visible)) = presentation.resolve_visible(None) else {
                continue;
            };
            if let Some(content_point) = visible.content_point_at(point) {
                return Some(WebViewPointerHit {
                    view: *webview_id,
                    position: WebContentPoint::new(content_point.x(), content_point.y()),
                });
            }
        }
    }
    None
}

/// Search a glyph buffer for an inline shader surface under `point` (the
/// `webview_glyph_hit_test` mirror, for `iMouse`). Returns `(surface_id, u, v)`
/// — the pointer's normalized position inside the glyph rect (top-left origin)
/// — if found.
///
/// Takes the witnessed point for the same reason: a shader is handed `u`/`v` as
/// the place a user is pointing at, and a raw surface position stops naming
/// that place the moment the surface's pane starts moving.
pub(in crate::render_thread) fn surface_glyph_hit_test(
    glyphs: &[FrameGlyph],
    point: PresentationFramePoint,
) -> Option<(u32, f32, f32)> {
    let point = point.in_frame_space();
    let (x, y) = (point.x(), point.y());
    for glyph in glyphs.iter().rev() {
        if let FrameGlyph::Surface {
            surface_id,
            x: sx,
            y: sy,
            width,
            height,
            ..
        } = glyph
            && x >= *sx
            && x < *sx + *width
            && y >= *sy
            && y < *sy + *height
        {
            return Some((surface_id.get(), (x - *sx) / *width, (y - *sy) / *height));
        }
    }
    None
}

impl RenderApp {
    fn positioned_pointer_input_event(
        render: &super::frame_windows::GuiFrameRenderState,
        owner: PointerOwner,
        position: PointerPosition,
        action: PointerAction,
    ) -> Result<InputEvent, neomacs_display_protocol::PresentedHitError> {
        let target = Self::positioned_pointer_target(render, owner, position)?;
        Ok(InputEvent::PositionedPointer(PositionedPointerInput {
            position,
            target,
            action,
        }))
    }

    pub(super) fn positioned_pointer_target(
        render: &super::frame_windows::GuiFrameRenderState,
        owner: PointerOwner,
        position: PointerPosition,
    ) -> Result<PointerTarget, neomacs_display_protocol::PresentedHitError> {
        let target = if owner.target().is_some() {
            match render.presented_region_observation(
                position.target_frame_id,
                position.x,
                position.y,
            )? {
                Some((presentation, hit)) => PointerTarget::Presented {
                    presentation: presentation.get(),
                    hit,
                },
                None => PointerTarget::Unpresented,
            }
        } else {
            PointerTarget::Unpresented
        };
        Ok(target)
    }

    #[cfg(feature = "webview")]
    pub(super) fn webview_modifiers(modifiers: u32) -> WebViewModifiers {
        let mut result = WebViewModifiers::empty();
        if modifiers & NEOMACS_SHIFT_MASK != 0 {
            result |= WebViewModifiers::SHIFT;
        }
        if modifiers & NEOMACS_CTRL_MASK != 0 {
            result |= WebViewModifiers::CONTROL;
        }
        if modifiers & NEOMACS_META_MASK != 0 {
            result |= WebViewModifiers::META;
        }
        if modifiers & NEOMACS_SUPER_MASK != 0 {
            result |= WebViewModifiers::SUPER;
        }
        result
    }

    #[cfg(feature = "webview")]
    fn webview_button(button: MouseButton) -> PointerButton {
        match button {
            MouseButton::Left => PointerButton::Primary,
            MouseButton::Middle => PointerButton::Middle,
            MouseButton::Right => PointerButton::Secondary,
            MouseButton::Back => PointerButton::Back,
            MouseButton::Forward => PointerButton::Forward,
            other => PointerButton::Other(other as u16 + 1),
        }
    }

    pub(super) fn suppress_root_chrome_hover(
        render: &mut super::frame_windows::GuiFrameRenderState,
    ) -> bool {
        let interaction = &mut render.chrome.interaction;
        let changed = interaction.menu_bar_hovered.is_some()
            || interaction.compact_bar_menu_hovered.is_some()
            || interaction.compact_bar_tool_hovered.is_some()
            || interaction.toolbar_hovered.is_some();
        interaction.menu_bar_hovered = None;
        interaction.compact_bar_menu_hovered = None;
        interaction.compact_bar_tool_hovered = None;
        interaction.toolbar_hovered = None;
        changed
    }

    pub(super) fn pointer_owner(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> PointerOwner {
        let Some((frame_x, frame_y)) = window_state.render.root_frame_point_from_surface(x, y)
        else {
            return PointerOwner::Expose {
                frame_id: window_state.render.emacs_frame_id,
                x,
                y,
            };
        };
        if let Some(hit) = window_state
            .render
            .compositor
            .child_frames
            .hit_test(frame_x, frame_y)
        {
            PointerOwner::Child {
                frame_id: hit.frame_id().get(),
                x: hit.local_x(),
                y: hit.local_y(),
            }
        } else {
            PointerOwner::Root {
                frame_id: window_state.render.emacs_frame_id,
                x: frame_x,
                y: frame_y,
            }
        }
    }
    fn pointer_target_for_frame_window(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> (f32, f32, u64) {
        if let Some(hit) = window_state.render.compositor.child_frames.hit_test(x, y) {
            (hit.local_x(), hit.local_y(), hit.frame_id().get())
        } else {
            (x, y, window_state.render.emacs_frame_id)
        }
    }

    #[cfg(feature = "webview")]
    fn webview_target_for_frame_window(
        render: &super::frame_windows::GuiFrameRenderState,
        target_fid: u64,
        ev_x: f32,
        ev_y: f32,
    ) -> Option<WebViewPointerHit> {
        let (glyphs, point) = render.glyph_hit_target(target_fid, ev_x, ev_y)?;
        webview_glyph_hit_test(glyphs, point)
    }

    #[cfg(feature = "webview")]
    fn validate_webview_pointer_capture<T: Copy + PartialEq>(
        capture_slot: &mut Option<WebViewPointerCapture<T>>,
        window_id: WindowId,
        current_target: impl FnOnce(T) -> Option<T>,
    ) -> Option<WebViewPointerCapture<T>> {
        let capture = (*capture_slot)?;
        if capture.window_id != window_id {
            return None;
        }
        let still_current =
            current_target(capture.target).is_some_and(|current| current == capture.target);
        if !still_current {
            *capture_slot = None;
            return None;
        }
        Some(capture)
    }

    /// Return the active WebView button capture for `window_id` only if its
    /// target still matches the current presented scene revision.
    ///
    /// If the scene has moved on (e.g. layout changed, buffer switched, or the
    /// WebView closed) since the press was captured, release the stale capture
    /// so pointer-move and mouse-wheel events fall back to fresh hit-testing
    /// instead of being swallowed by a `StaleSceneRevision` rejection.
    #[cfg(feature = "webview")]
    fn live_webview_pointer_capture(
        &mut self,
        window_id: WindowId,
    ) -> Option<WebViewPointerCapture> {
        let system = self.webview_system.as_ref();
        Self::validate_webview_pointer_capture(
            &mut self.webview_pointer_capture,
            window_id,
            |target| system.and_then(|s| s.presented_target(target.view())),
        )
    }

    #[cfg(feature = "webview")]
    fn resolve_webview_pointer(
        render: &super::frame_windows::GuiFrameRenderState,
        pointer_capture: Option<WebViewPointerCapture>,
        surface_x: f32,
        surface_y: f32,
        target_fid: u64,
        ev_x: f32,
        ev_y: f32,
    ) -> Option<ResolvedWebViewPointer> {
        if let Some(capture) = pointer_capture {
            return Some(ResolvedWebViewPointer {
                target: WebViewDeliveryTarget::Captured(capture.target),
                position: WebContentPoint::new(
                    surface_x - capture.surface_origin_x,
                    surface_y - capture.surface_origin_y,
                ),
            });
        }
        Self::webview_target_for_frame_window(render, target_fid, ev_x, ev_y).map(|hit| {
            ResolvedWebViewPointer {
                target: WebViewDeliveryTarget::Current(hit.view),
                position: hit.position,
            }
        })
    }

    /// The shader surface under a pointer at frame-local `(x, y)`, and where
    /// inside it the pointer is.
    ///
    /// The one route from a pointer position to a surface's `iMouse`: press and
    /// hover both come through here, so the two cannot answer differently about
    /// the same pixel.
    fn surface_target_for_frame_window(
        render: &super::frame_windows::GuiFrameRenderState,
        target_fid: u64,
        x: f32,
        y: f32,
    ) -> Option<(u32, f32, f32)> {
        let (glyphs, point) = render.glyph_hit_target(target_fid, x, y)?;
        surface_glyph_hit_test(glyphs, point)
    }

    fn frame_window_menu_bar_hit_test(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> Option<MenuBarHit> {
        Self::frame_window_menu_hit_test(window_state, x, y)
    }

    fn frame_window_compact_bar_menu_hit_test(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> Option<MenuBarHit> {
        Self::frame_window_menu_hit_test(window_state, x, y)
    }

    fn menu_bar_click_event(hit: MenuBarHit, emacs_frame_id: u64) -> InputEvent {
        InputEvent::MenuBarClick {
            request_id: None,
            index: hit.index as i32,
            key: hit.key,
            menu_x: hit.menu_x,
            anchor: hit.anchor,
            emacs_frame_id,
            time: observe_platform_now(),
        }
    }

    /// Frame chrome may switch a native menu; all other menu input belongs
    /// to the menu module, not to the editor's presented-content hit tester.
    pub(super) fn handle_native_menu_bar_event(
        &mut self,
        id: winit::window::WindowId,
        event: &winit::event::WindowEvent,
    ) -> bool {
        use winit::event::WindowEvent;
        let (position, pressed) = match event {
            WindowEvent::PointerMoved { position, .. }
            | WindowEvent::PointerEntered { position, .. } => (position, false),
            WindowEvent::PointerButton {
                position,
                state: ElementState::Pressed,
                button,
                primary: true,
                ..
            } if button.clone().mouse_button() == Some(MouseButton::Left) => (position, true),
            _ => return false,
        };
        if !pressed && !self.menus.owns_parent(id) {
            return false;
        }
        let Some(window) = self.frame_windows.get_by_winit_mut(id) else {
            return false;
        };
        let scale = window.scale_factor() as f32;
        let Some(hit) = Self::frame_window_menu_hit_test(
            window,
            position.x as f32 / scale,
            position.y as f32 / scale,
        ) else {
            return false;
        };
        let frame = window.render.emacs_frame_id;
        let compact = Self::frame_window_point_in_band(
            window,
            FrameChromeKind::CompactBar,
            position.x as f32 / scale,
            position.y as f32 / scale,
        );
        self.activate_native_heading(hit, frame, id, compact, pressed);
        true
    }

    fn activate_native_heading(
        &mut self,
        hit: MenuBarHit,
        frame: u64,
        id: WindowId,
        compact: bool,
        pressed: bool,
    ) {
        let action = self.menus.select_heading(
            crate::menus::MenuHeading {
                frame,
                parent: id,
                key: hit.key.clone(),
                index: hit.index,
                compact,
            },
            pressed,
        );
        while let Some(result) = self.menus.take_result() {
            self.comms.send_input(InputEvent::MenuSelection {
                index: result.index(),
                token: Some(result.token),
            });
        }
        if let crate::menus::HeadingAction::Request(request_id) = action {
            let mut event = Self::menu_bar_click_event(hit, frame);
            if let InputEvent::MenuBarClick {
                request_id: origin, ..
            } = &mut event
            {
                *origin = Some(request_id);
            }
            self.comms.send_input(event);
        }
        self.sync_menu_heading();
    }

    pub(super) fn handle_native_menu_bar_key(
        &mut self,
        id: WindowId,
        event: &winit::event::WindowEvent,
    ) -> bool {
        let winit::event::WindowEvent::KeyboardInput { event, .. } = event else {
            return false;
        };
        if event.state != ElementState::Pressed {
            return false;
        }
        let Some(step) = self.menus.heading_step(id, &event.logical_key) else {
            return false;
        };
        self.switch_native_menu_heading(step)
    }

    pub(super) fn switch_native_menu_heading(&mut self, step: i32) -> bool {
        if self.menus.heading().is_none() {
            return false;
        }
        let heading = self.menus.heading().unwrap().clone();
        let Some(frame) = self
            .frame_windows
            .get(heading.frame)
            .and_then(|w| w.render.compositor.current_frame.as_ref())
        else {
            return false;
        };
        let kind = if heading.compact {
            FrameChromeKind::CompactBar
        } else {
            FrameChromeKind::MenuBar
        };
        let Some(band) = frame.frame_chrome.band(kind) else {
            return false;
        };
        let Ok(regions) = band.materialized_hit_regions() else {
            return false;
        };
        let hits: Vec<_> = regions
            .iter()
            .filter_map(|region| {
                let ChromeAction::OpenMenu { index, key } = region.action() else {
                    return None;
                };
                let bounds = region.bounds();
                Some(MenuBarHit {
                    index: *index,
                    key: key.clone(),
                    menu_x: bounds.x(),
                    anchor: crate::thread_comm::PopupAnchorRect::new(
                        bounds.x(),
                        bounds.y(),
                        bounds.width(),
                        bounds.height(),
                    ),
                })
            })
            .collect();
        let Some(current) = hits.iter().position(|hit| hit.key == heading.key) else {
            return false;
        };
        let next = (current as i32 + step).rem_euclid(hits.len() as i32) as usize;
        self.activate_native_heading(
            hits[next].clone(),
            heading.frame,
            heading.parent,
            heading.compact,
            false,
        );
        true
    }

    /// Chrome is a projection of controller state, never the switch authority.
    fn dispatch_pointer_input(&mut self, event: InputEvent, parent: WindowId) {
        if let InputEvent::MenuBarClick {
            index,
            key,
            menu_x,
            anchor,
            emacs_frame_id,
            ..
        } = event
        {
            let compact = self
                .frame_windows
                .get_by_winit(parent)
                .is_some_and(|window| {
                    let Some((x, y)) = window.render.surface_point_from_frame(anchor.x, anchor.y)
                    else {
                        return false;
                    };
                    Self::frame_window_point_in_band(window, FrameChromeKind::CompactBar, x, y)
                });
            self.activate_native_heading(
                MenuBarHit {
                    index: index as u32,
                    key,
                    menu_x,
                    anchor,
                },
                emacs_frame_id,
                parent,
                compact,
                true,
            );
        } else {
            self.comms.send_input(event);
        }
    }

    /// Chrome is a projection of controller state, never the switch authority.
    pub(super) fn sync_menu_heading(&mut self) {
        let heading = self.menus.heading();
        self.frame_windows.for_each_top_level_window_mut(|window| {
            let selected = heading.filter(|h| h.frame == window.render.emacs_frame_id);
            let normal = selected.filter(|h| !h.compact).map(|h| h.index);
            let compact = selected.filter(|h| h.compact).map(|h| h.index);
            let chrome = &mut window.render.chrome.interaction;
            if chrome.menu_bar_active != normal || chrome.compact_bar_menu_active != compact {
                chrome.menu_bar_active = normal;
                chrome.compact_bar_menu_active = compact;
                window.render.mark_dirty();
            }
        });
    }

    fn frame_window_compact_bar_tool_hit_test(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> Option<u32> {
        Self::frame_window_tool_hit_test(window_state, x, y)
    }

    fn frame_window_band_bounds(
        window_state: &GuiFrameWindowState,
        kind: FrameChromeKind,
    ) -> Option<
        neomacs_display_protocol::GeometryRect<
            neomacs_display_protocol::RootSurfaceSpace,
            neomacs_display_protocol::LogicalPixels,
        >,
    > {
        let bounds = window_state
            .render
            .compositor
            .current_frame
            .as_ref()?
            .frame_chrome
            .band(kind)
            .map(|band| band.bounds())?;
        let (x, y) = window_state
            .render
            .surface_point_from_frame(bounds.x(), bounds.y())?;
        neomacs_display_protocol::GeometryRect::new(x, y, bounds.width(), bounds.height()).ok()
    }

    fn frame_window_point_in_band(
        window_state: &GuiFrameWindowState,
        kind: FrameChromeKind,
        x: f32,
        y: f32,
    ) -> bool {
        Self::frame_window_band_bounds(window_state, kind).is_some_and(|bounds| {
            x >= bounds.x()
                && x < bounds.x() + bounds.width()
                && y >= bounds.y()
                && y < bounds.y() + bounds.height()
        })
    }

    fn frame_window_toolbar_hit_test(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> Option<u32> {
        Self::frame_window_tool_hit_test(window_state, x, y)
    }

    pub(super) fn frame_window_tab_bar_hit_test(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> Option<PresentedInteractionKey> {
        if let Ok(Some(hit)) =
            window_state
                .render
                .presented_pointer_hit(window_state.render.emacs_frame_id, x, y)
            && let Some(interaction) = hit.interaction()
        {
            return Some(PresentedInteractionKey::new(
                hit.presentation(),
                interaction,
            ));
        }
        None
    }

    fn presented_pointer_input_event(
        render: &super::frame_windows::GuiFrameRenderState,
        target: PresentedInteractionKey,
        pressed: bool,
        x: f32,
        y: f32,
    ) -> InputEvent {
        InputEvent::PresentedPointer {
            presentation: target.presentation().get(),
            interaction: target.interaction().get(),
            pressed,
            button: 1,
            x,
            y,
            emacs_frame_id: if target.frame_id() == 0 {
                render.emacs_frame_id
            } else {
                target.frame_id()
            },
            time: observe_platform_now(),
        }
    }

    fn presented_interaction_for_owner(
        window_state: &GuiFrameWindowState,
        owner: PointerOwner,
    ) -> Result<Option<PresentedInteractionKey>, neomacs_display_protocol::PresentedHitError> {
        let Some((x, y, frame_id)) = owner.target() else {
            return Ok(None);
        };
        let Some((presentation, semantic)) = window_state
            .render
            .presented_region_observation(frame_id, x, y)?
        else {
            return Ok(None);
        };
        if semantic.is_none() {
            return Ok(None);
        }
        let Some(hit) = window_state.render.presented_pointer_hit(frame_id, x, y)? else {
            return Ok(None);
        };
        if hit.presentation() != presentation {
            return Err(
                neomacs_display_protocol::PresentedHitError::StalePresentation {
                    expected: presentation,
                    requested: hit.presentation(),
                },
            );
        }
        let Some(interaction) = hit.interaction() else {
            return Ok(None);
        };
        Ok(Some(PresentedInteractionKey::for_frame(
            frame_id,
            hit.presentation(),
            interaction,
        )))
    }

    pub(super) fn capture_presented_pointer_press(
        window_state: &mut GuiFrameWindowState,
        owner: PointerOwner,
        x: f32,
        y: f32,
    ) -> Result<Option<InputEvent>, neomacs_display_protocol::PresentedHitError> {
        let Some((local_x, local_y, _)) = owner.target() else {
            return Ok(None);
        };
        let Some(target) = Self::presented_interaction_for_owner(window_state, owner)? else {
            return Ok(None);
        };
        window_state
            .render
            .capture_presented_at(target, (x - local_x, y - local_y));
        Ok(Some(Self::presented_pointer_input_event(
            &window_state.render,
            target,
            true,
            local_x,
            local_y,
        )))
    }

    pub(super) fn capture_tab_band_press(
        window_state: &mut GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> Option<InputEvent> {
        let (frame_x, frame_y) = window_state.render.root_frame_point_from_surface(x, y)?;
        let target = Self::frame_window_tab_bar_hit_test(window_state, frame_x, frame_y);
        if let Some(target) = target {
            window_state
                .render
                .capture_presented_at(target, (x - frame_x, y - frame_y));
        }
        target.map(|target| {
            Self::presented_pointer_input_event(
                &window_state.render,
                target,
                true,
                frame_x,
                frame_y,
            )
        })
    }

    pub(super) fn take_presented_release_events(
        render: &mut super::frame_windows::GuiFrameRenderState,
        x: f32,
        y: f32,
    ) -> Vec<InputEvent> {
        let release = render.take_presented_capture().and_then(|capture| {
            let target = capture.target()?;
            let (local_x, local_y) = capture.local_coordinates(x, y);
            Some(Self::presented_pointer_input_event(
                render, target, false, local_x, local_y,
            ))
        });
        release
            .into_iter()
            .chain(
                render
                    .take_deferred_pointer_retirements()
                    .into_iter()
                    .map(|presentation| InputEvent::PresentationRetired { presentation }),
            )
            .collect()
    }

    fn frame_window_tool_hit_test(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> Option<u32> {
        let (x, y) = window_state.render.root_frame_point_from_surface(x, y)?;
        let frame = window_state.render.compositor.current_frame.as_ref()?;
        match frame_chrome_hit(frame, x, y)?.0 {
            ChromeAction::InvokeToolBarItem { index } => Some(*index),
            _ => None,
        }
    }

    fn frame_window_menu_hit_test(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> Option<MenuBarHit> {
        let (x, y) = window_state.render.root_frame_point_from_surface(x, y)?;
        let frame = window_state.render.compositor.current_frame.as_ref()?;
        let (ChromeAction::OpenMenu { index, key }, bounds) = frame_chrome_hit(frame, x, y)? else {
            return None;
        };
        Some(MenuBarHit {
            index: *index,
            key: key.clone(),
            menu_x: bounds.x(),
            anchor: crate::thread_comm::PopupAnchorRect::new(
                bounds.x(),
                bounds.y(),
                bounds.width(),
                bounds.height(),
            ),
        })
    }

    #[cfg(test)]
    pub(super) fn pointer_target_at(&self, x: f32, y: f32) -> (f32, f32, u64) {
        if let Some(primary_state) = self.frame_windows.primary_window() {
            return Self::pointer_target_for_frame_window(primary_state, x, y);
        }
        let primary_frame_id = self.frame_windows.primary_event_frame_id();
        if let Some(hit) = self
            .frame_windows
            .primary_window()
            .expect("primary child frames")
            .render
            .compositor
            .child_frames
            .hit_test(x, y)
        {
            (hit.local_x(), hit.local_y(), hit.frame_id().get())
        } else {
            (x, y, primary_frame_id)
        }
    }

    fn scroll_bar_input(
        event: neomacs_display_protocol::ScrollBarEvent,
        emacs_frame_id: u64,
        modifiers: u32,
    ) -> InputEvent {
        InputEvent::ScrollBar {
            event,
            modifiers: if event.toolkit.reports_modifiers() {
                modifiers
            } else {
                0
            },
            emacs_frame_id,
            time: observe_platform_now(),
        }
    }

    /// Give a button event to the scroll bar under it, or to the one that is
    /// held. Returns whether a bar took it.
    fn scroll_bar_takes_button(
        &mut self,
        window_id: WindowId,
        state: ElementState,
        button: MouseButton,
    ) -> bool {
        let modifiers = self.modifiers;
        if let Some(held) = self.scroll_bar_grab {
            match (
                held.window_id == window_id,
                held.grab.button() == button,
                state,
            ) {
                // Another button during the drag belongs to the bar as well.
                (true, false, _) => return true,
                // The release belongs to the bar also when another window
                // gets it.
                (_, true, ElementState::Released) => {
                    self.end_scroll_bar_grab();
                    return true;
                }
                // The release of the held button was lost.
                (true, true, ElementState::Pressed)
                | (false, _, ElementState::Pressed)
                | (false, false, ElementState::Released) => self.end_scroll_bar_grab(),
            }
        }
        if state == ElementState::Released {
            return false;
        }
        let toolkit = ScrollBarToolkit::NATIVE;
        // GNU keeps `C-mouse-2' on a toolkit scroll bar an ordinary click, so
        // that it can split the window (src/xterm.c:22108).
        if toolkit == ScrollBarToolkit::Gtk && modifiers & NEOMACS_CTRL_MASK != 0 {
            return false;
        }
        let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) else {
            return false;
        };
        // The frame's own edges come before what is drawn under them.
        if button == MouseButton::Left
            && (window_state.chrome().resize_edge.is_some()
                || (!window_state.chrome().decorations_enabled
                    && modifiers & NEOMACS_SUPER_MASK != 0))
        {
            return false;
        }
        let (surface_x, surface_y) = window_state.render.mouse_pos;
        let Some((x, y, frame_id)) =
            Self::pointer_owner(window_state, surface_x, surface_y).target()
        else {
            return false;
        };
        let PressedTrack { track, point } =
            match window_state.render.scroll_bar_pressed_at(frame_id, x, y) {
                Ok(Some(pressed)) => pressed,
                Ok(None) => return false,
                Err(error) => {
                    tracing::error!(?error, "rejecting incoherent scroll-bar press");
                    return false;
                }
            };
        let (grab, event) = ScrollBarGrab::press(
            toolkit,
            button,
            modifiers & NEOMACS_SHIFT_MASK != 0,
            track,
            track.along(point.0, point.1),
            observe_platform_now(),
        );
        self.scroll_bar_grab = Some(WindowScrollBarGrab {
            window_id,
            frame_id,
            origin: (surface_x - point.0, surface_y - point.1),
            grab,
        });
        if let Some(transition) = window_state.focus_from_pointer_press(frame_id) {
            self.apply_intra_window_focus_transition(transition);
        }
        if let Some(event) = event {
            self.comms
                .send_input(Self::scroll_bar_input(event, frame_id, modifiers));
        }
        true
    }

    /// Scroll another page for a button held on a trough. Returns when to
    /// look again.
    pub(super) fn repeat_held_scroll_bar(&mut self, now: EventTime) -> Option<EventTime> {
        let modifiers = self.modifiers;
        let held = self.scroll_bar_grab.as_mut()?;
        held.grab.repeat_due()?;
        let Some(glyphs) = self
            .frame_windows
            .get_by_winit(held.window_id)
            .and_then(|window| window.render.glyphs_for_target(held.frame_id))
        else {
            self.end_scroll_bar_grab();
            return None;
        };
        let event = held.grab.repeat(now, glyphs);
        let due = held.grab.repeat_due();
        if let Some(event) = event {
            self.comms
                .send_input(Self::scroll_bar_input(event, held.frame_id, modifiers));
        }
        due
    }

    /// Let go of the bar when its window can no longer see the release.
    pub(super) fn drop_scroll_bar_grab(&mut self, window_id: WindowId) {
        if self
            .scroll_bar_grab
            .is_some_and(|held| held.window_id == window_id)
        {
            self.end_scroll_bar_grab();
        }
    }

    /// Let go of the held bar, and tell Lisp where the toolkit's bar does.
    pub(super) fn end_scroll_bar_grab(&mut self) {
        let Some(held) = self.scroll_bar_grab.take() else {
            return;
        };
        if let Some(event) = held.grab.release() {
            self.comms
                .send_input(Self::scroll_bar_input(event, held.frame_id, self.modifiers));
        }
    }

    pub(super) fn handle_mouse_input(
        &mut self,
        window_id: WindowId,
        state: ElementState,
        button: MouseButton,
    ) {
        self.record_idle_dim_activity(window_id);
        if self.scroll_bar_takes_button(window_id, state, button) {
            return;
        }
        #[cfg(feature = "webview")]
        let captured_release = if state == ElementState::Released {
            self.webview_pointer_capture.take()
        } else {
            None
        };
        if state == ElementState::Released
            && let Some(renderer) = self.renderer.as_mut()
        {
            // iMouse click state: any button release ends the pressed-surface
            // click (negates its iMouse.zw). Render-thread internal, like
            // hover — no-op when no surface is pressed, so it runs before any
            // chrome capture can swallow the release.
            renderer.surface_mouse_release();
            self.shader_press_window = None;
        }
        if self.frame_windows.get_by_winit(window_id).is_some() {
            let mut event = None;
            let mut captured_events = Vec::new();
            let mut handled_chrome = false;
            let mut delivered_mouse_button = false;
            let mut focus_transition = None;
            #[cfg(feature = "webview")]
            let mut webview_delivery = None;
            #[cfg(feature = "webview")]
            let mut captured_press = None;
            #[cfg(feature = "webview")]
            let mut focus_webview = None;
            if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
                let x = window_state.render.mouse_pos.0;
                let y = window_state.render.mouse_pos.1;
                let pointer_owner = Self::pointer_owner(window_state, x, y);
                #[cfg(feature = "webview")]
                if let Some(capture) = captured_release {
                    webview_delivery = Some((
                        WebViewDeliveryTarget::Captured(capture.target),
                        WebViewInput::PointerButton {
                            position: WebContentPoint::new(
                                x - capture.surface_origin_x,
                                y - capture.surface_origin_y,
                            ),
                            button: Self::webview_button(button),
                            state: ButtonState::Released,
                            modifiers: Self::webview_modifiers(self.modifiers),
                        },
                    ));
                }
                if button == MouseButton::Left {
                    let target = if window_state.render.pointer_inside {
                        pointer_owner
                            .target()
                            .map(|(x, y, frame_id)| (frame_id, x, y))
                    } else {
                        None
                    };
                    window_state
                        .render
                        .update_presented_pointer_button(target, state == ElementState::Pressed);
                }
                if state == ElementState::Pressed && button == MouseButton::Left {
                    if window_state.drag_resize_for_current_edge() {
                        handled_chrome = true;
                    }

                    if !handled_chrome
                        && !window_state.chrome().decorations_enabled
                        && (self.modifiers & NEOMACS_SUPER_MASK) != 0
                    {
                        window_state.drag_window();
                        handled_chrome = true;
                    }
                }

                if state == ElementState::Pressed && button == MouseButton::Left {
                    let x = window_state.render.mouse_pos.0;
                    let y = window_state.render.mouse_pos.1;
                    if !handled_chrome {
                        match Self::capture_presented_pointer_press(
                            window_state,
                            pointer_owner,
                            x,
                            y,
                        ) {
                            Ok(Some(presented)) => {
                                event = Some(presented);
                                handled_chrome = true;
                            }
                            Ok(None) => {}
                            Err(error) => {
                                tracing::error!(?error, "rejecting incoherent pointer press");
                                handled_chrome = true;
                            }
                        }
                    }
                    if !handled_chrome
                        && pointer_owner.permits_root_chrome()
                        && Self::frame_window_point_in_band(
                            window_state,
                            FrameChromeKind::CompactBar,
                            x,
                            y,
                        )
                    {
                        if let Some(hit) =
                            Self::frame_window_compact_bar_menu_hit_test(window_state, x, y)
                        {
                            event = Some(Self::menu_bar_click_event(
                                hit,
                                window_state.render.emacs_frame_id,
                            ));
                            window_state.render.mark_dirty();
                            handled_chrome = true;
                        }
                        if !handled_chrome
                            && let Some(idx) =
                                Self::frame_window_compact_bar_tool_hit_test(window_state, x, y)
                        {
                            window_state
                                .render
                                .chrome
                                .interaction
                                .compact_bar_tool_pressed = Some(idx);
                            event = Some(InputEvent::ToolBarClick {
                                index: idx as i32,
                                emacs_frame_id: window_state.render.emacs_frame_id,
                            });
                            window_state.render.mark_dirty();
                            handled_chrome = true;
                        }
                    } else if !handled_chrome
                        && pointer_owner.permits_root_chrome()
                        && Self::frame_window_point_in_band(
                            window_state,
                            FrameChromeKind::MenuBar,
                            x,
                            y,
                        )
                    {
                        if let Some(hit) = Self::frame_window_menu_bar_hit_test(window_state, x, y)
                        {
                            event = Some(Self::menu_bar_click_event(
                                hit,
                                window_state.render.emacs_frame_id,
                            ));
                            window_state.render.mark_dirty();
                            handled_chrome = true;
                        }
                    } else if !handled_chrome
                        && pointer_owner.permits_root_chrome()
                        && Self::frame_window_point_in_band(
                            window_state,
                            FrameChromeKind::TabBar,
                            x,
                            y,
                        )
                    {
                        event = Self::capture_tab_band_press(window_state, x, y);
                        if event.is_some() {
                            window_state.render.mark_dirty();
                        }
                        handled_chrome = true;
                    } else if !handled_chrome
                        && pointer_owner.permits_root_chrome()
                        && Self::frame_window_point_in_band(
                            window_state,
                            FrameChromeKind::ToolBar,
                            x,
                            y,
                        )
                    {
                        window_state
                            .render
                            .chrome
                            .interaction
                            .toolbar_press_captured = true;
                        if let Some(idx) = Self::frame_window_toolbar_hit_test(window_state, x, y) {
                            window_state
                                .render
                                .chrome
                                .press_with_popup(&ChromePress::ToolBar(idx));
                            event = Some(InputEvent::ToolBarClick {
                                index: idx as i32,
                                emacs_frame_id: window_state.render.emacs_frame_id,
                            });
                            window_state.render.mark_dirty();
                        }
                        handled_chrome = true;
                    }
                } else if state == ElementState::Released
                    && button == MouseButton::Left
                    && (window_state.render.presented_capture().is_some()
                        || window_state
                            .render
                            .chrome
                            .interaction
                            .toolbar_press_captured
                        || window_state
                            .render
                            .chrome
                            .interaction
                            .compact_bar_tool_pressed
                            .is_some()
                        || window_state
                            .render
                            .chrome
                            .interaction
                            .toolbar_pressed
                            .is_some())
                {
                    if window_state.render.presented_capture().is_some() {
                        captured_events =
                            Self::take_presented_release_events(&mut window_state.render, x, y);
                    }
                    window_state.render.clear_all_chrome_pressed();
                    handled_chrome = true;
                }

                if !handled_chrome
                    && pointer_owner.permits_root_chrome()
                    && window_state
                        .render
                        .compositor
                        .current_frame
                        .as_ref()
                        .is_some_and(|frame| frame_chrome_owns_pointer(frame, x, y))
                {
                    handled_chrome = true;
                }

                if handled_chrome {
                    // Chrome consumed the click/release; do not also deliver it
                    // as a buffer mouse event.
                } else {
                    let btn = match button {
                        MouseButton::Left => 1,
                        MouseButton::Middle => 2,
                        MouseButton::Right => 3,
                        MouseButton::Back => 4,
                        MouseButton::Forward => 5,
                        other => other as u32 + 1,
                    };
                    let (ev_x, ev_y, target_fid) =
                        pointer_owner.raw_target().unwrap_or_else(|| {
                            Self::pointer_target_for_frame_window(
                                window_state,
                                window_state.render.mouse_pos.0,
                                window_state.render.mouse_pos.1,
                            )
                        });
                    if state == ElementState::Pressed {
                        focus_transition = window_state.focus_from_pointer_press(target_fid);
                    }
                    #[cfg(feature = "webview")]
                    if state == ElementState::Pressed {
                        let hit = Self::webview_target_for_frame_window(
                            &window_state.render,
                            target_fid,
                            ev_x,
                            ev_y,
                        );
                        if let Some(hit) = hit {
                            webview_delivery = Some((
                                WebViewDeliveryTarget::Current(hit.view),
                                WebViewInput::PointerButton {
                                    position: hit.position,
                                    button: Self::webview_button(button),
                                    state: ButtonState::Pressed,
                                    modifiers: Self::webview_modifiers(self.modifiers),
                                },
                            ));
                            captured_press =
                                Some((hit.view, x - hit.position.x(), y - hit.position.y()));
                            focus_webview = Some(hit.view);
                        }
                    }
                    // iMouse click state (docs/display-engine/SHADER_SURFACES.md):
                    // a press over a shader-surface glyph routes the press
                    // position into that surface's iMouse.zw — the Surface
                    // mirror of the Xwidget search above. Render-thread
                    // internal, like hover; the Lisp event below is unchanged.
                    if state == ElementState::Pressed
                        && let Some((surface_id, u, v)) = Self::surface_target_for_frame_window(
                            &window_state.render,
                            target_fid,
                            ev_x,
                            ev_y,
                        )
                        && let Some(renderer) = self.renderer.as_mut()
                    {
                        renderer.surface_mouse_press(surface_id, u, v);
                        self.shader_press_window = Some(window_id);
                    }
                    let position = PointerPosition {
                        x: ev_x,
                        y: ev_y,
                        target_frame_id: target_fid,
                        time: observe_platform_now(),
                    };
                    let action = PointerAction::Button {
                        button: btn,
                        pressed: state == ElementState::Pressed,
                        modifiers: self.modifiers,
                    };
                    match Self::positioned_pointer_input_event(
                        &window_state.render,
                        pointer_owner,
                        position,
                        action,
                    ) {
                        Ok(input) => {
                            event = Some(input);
                            if state == ElementState::Pressed {
                                window_state.render.clear_presented_capture();
                                window_state
                                    .render
                                    .chrome
                                    .interaction
                                    .toolbar_press_captured = false;
                            }
                            delivered_mouse_button = true;
                        }
                        Err(error) => {
                            tracing::error!(
                                ?error,
                                target_fid,
                                ev_x,
                                ev_y,
                                "dropping incoherent mouse-button input"
                            );
                        }
                    }
                }
            }
            #[cfg(feature = "webview")]
            {
                if state == ElementState::Pressed {
                    let focused_target = focus_webview.and_then(|view| {
                        self.webview_system
                            .as_ref()
                            .and_then(|system| system.presented_target(view))
                    });
                    if self.focused_webview != focused_target {
                        if let (Some(previous), Some(system)) =
                            (self.focused_webview, self.webview_system.as_mut())
                        {
                            let _ = system.command(neomacs_webview::WebViewCommand::Focus {
                                id: previous.view(),
                                intent: neomacs_webview::FocusIntent::Blur,
                            });
                        }
                        if let (Some(target), Some(system)) =
                            (focused_target, self.webview_system.as_mut())
                        {
                            let _ = system.command(neomacs_webview::WebViewCommand::Focus {
                                id: target.view(),
                                intent: neomacs_webview::FocusIntent::Focus,
                            });
                        }
                    }
                    self.focused_webview = focused_target;
                    self.webview_pointer_capture =
                        captured_press.and_then(|(view, surface_origin_x, surface_origin_y)| {
                            self.webview_system
                                .as_ref()
                                .and_then(|system| system.presented_target(view))
                                .map(|target| WebViewPointerCapture {
                                    window_id,
                                    target,
                                    surface_origin_x,
                                    surface_origin_y,
                                })
                        });
                }
                if let Some((delivery, input)) = webview_delivery
                    && let Some(system) = self.webview_system.as_mut()
                {
                    let view = delivery.view();
                    if let Some(target) = delivery.resolve(system)
                        && let Err(error) = system.input(target, input)
                    {
                        tracing::warn!(%view, %error, "dropping WebView pointer input");
                    }
                }
            }
            if let Some(transition) = focus_transition {
                self.apply_intra_window_focus_transition(transition);
            }
            for event in captured_events {
                self.comms.send_input(event);
            }
            if let Some(event) = event {
                self.dispatch_pointer_input(event, window_id);
            }
            if state == ElementState::Pressed
                && self.effects.click_halo.enabled
                && delivered_mouse_button
                && let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id)
                && let Some((x, y)) = window_state.render.root_frame_point_from_surface(
                    window_state.render.mouse_pos.0,
                    window_state.render.mouse_pos.1,
                )
            {
                window_state.render.trigger_click_halo(
                    x,
                    y,
                    observe_platform_now(),
                    self.effects.click_halo.duration_ms,
                );
            }
        }
    }

    /// Bring the window's pointer state (hover, cursor shape, web view) up to
    /// date with `position`, and send the editor a motion event when `report`
    /// says the pointer moved.
    pub(super) fn handle_pointer_position(
        &mut self,
        window_id: WindowId,
        position: PhysicalPosition<f64>,
        report: PointerReport,
    ) {
        self.record_idle_dim_activity(window_id);
        let modifiers = self.modifiers;
        #[cfg(feature = "webview")]
        let pointer_capture = self.live_webview_pointer_capture(window_id);
        #[cfg(feature = "webview")]
        let mut webview_delivery = None;
        if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
            let mut event = None;
            let scale = window_state.scale_factor();
            let (_, native_h) = window_state.native_size();
            let lx = (position.x / scale) as f32;
            let ly = (position.y / scale) as f32;
            window_state.render.set_mouse_pos((lx, ly));
            let mut dirty = false;
            let pointer_owner = Self::pointer_owner(window_state, lx, ly);
            if !pointer_owner.owns_root_hover() {
                dirty |= Self::suppress_root_chrome_hover(&mut window_state.render);
            }

            let edge = Self::detect_resize_edge_for_chrome(
                window_state.chrome(),
                native_h as f32 / scale as f32,
                ly,
            );
            if edge != window_state.chrome().resize_edge {
                window_state.chrome_mut().resize_edge = edge;
            }

            let presented_resize = pointer_owner.target().and_then(|(x, y, frame_id)| {
                match window_state
                    .render
                    .presented_region_observation(frame_id, x, y)
                {
                    Ok(Some((_, Some(hit)))) => hit.region().kind().resize_axis(),
                    Ok(Some((_, None)) | None) => None,
                    Err(error) => {
                        tracing::error!(
                            ?error,
                            frame_id,
                            x,
                            y,
                            "rejecting incoherent presented resize-cursor hit"
                        );
                        None
                    }
                }
            });
            let cursor_intent = PointerCursorIntent::resolve(edge, presented_resize);
            if cursor_intent != window_state.chrome().cursor_intent {
                window_state.chrome_mut().cursor_intent = cursor_intent;
                if let Some(window) = window_state.window() {
                    window.set_cursor(cursor_intent.icon().into());
                }
            }

            if let Some(menu_bounds) =
                Self::frame_window_band_bounds(window_state, FrameChromeKind::MenuBar)
            {
                let old_hover = window_state.render.chrome.interaction.menu_bar_hovered;
                if pointer_owner.owns_root_hover()
                    && ly >= menu_bounds.y()
                    && ly < menu_bounds.y() + menu_bounds.height()
                {
                    let new_hover = Self::frame_window_menu_bar_hit_test(window_state, lx, ly);
                    window_state.render.chrome.interaction.menu_bar_hovered =
                        new_hover.as_ref().map(|hit| hit.index);
                } else {
                    window_state.render.chrome.interaction.menu_bar_hovered = None;
                }
                dirty |= window_state.render.chrome.interaction.menu_bar_hovered != old_hover;
            }

            if let Some(compact_bounds) =
                Self::frame_window_band_bounds(window_state, FrameChromeKind::CompactBar)
            {
                let old_menu_hover = window_state
                    .render
                    .chrome
                    .interaction
                    .compact_bar_menu_hovered;
                let old_tool_hover = window_state
                    .render
                    .chrome
                    .interaction
                    .compact_bar_tool_hovered;
                if pointer_owner.owns_root_hover()
                    && ly >= compact_bounds.y()
                    && ly < compact_bounds.y() + compact_bounds.height()
                {
                    let new_menu_hover =
                        Self::frame_window_compact_bar_menu_hit_test(window_state, lx, ly);
                    window_state
                        .render
                        .chrome
                        .interaction
                        .compact_bar_menu_hovered = new_menu_hover.as_ref().map(|hit| hit.index);
                    window_state
                        .render
                        .chrome
                        .interaction
                        .compact_bar_tool_hovered = if new_menu_hover.is_none() {
                        Self::frame_window_compact_bar_tool_hit_test(window_state, lx, ly)
                    } else {
                        None
                    };
                } else {
                    window_state
                        .render
                        .chrome
                        .interaction
                        .compact_bar_menu_hovered = None;
                    window_state
                        .render
                        .chrome
                        .interaction
                        .compact_bar_tool_hovered = None;
                }
                dirty |= window_state
                    .render
                    .chrome
                    .interaction
                    .compact_bar_menu_hovered
                    != old_menu_hover
                    || window_state
                        .render
                        .chrome
                        .interaction
                        .compact_bar_tool_hovered
                        != old_tool_hover;
            }

            let old_toolbar_hover = window_state.render.chrome.interaction.toolbar_hovered;
            window_state.render.chrome.interaction.toolbar_hovered =
                if pointer_owner.owns_root_hover() {
                    Self::frame_window_toolbar_hit_test(window_state, lx, ly)
                } else {
                    None
                };
            dirty |= window_state.render.chrome.interaction.toolbar_hovered != old_toolbar_hover;

            window_state.set_mouse_hidden_for_typing(false);

            let (ev_x, ev_y, target_fid) = pointer_owner
                .raw_target()
                .unwrap_or_else(|| Self::pointer_target_for_frame_window(window_state, lx, ly));
            // iMouse hover state (docs/display-engine/SHADER_SURFACES.md):
            // resolved here rather than while drawing, because which surface
            // the pointer is over is a question about the composition, and the
            // renderer is handed the answer. Deciding it at draw time from the
            // raw pointer position compared it against glyph rects belonging to
            // the destination presentation, which is a different pixel for as
            // long as the surface's pane is moving. Outside every surface
            // nothing is written, so iMouse persists at the last hover position.
            //
            // The surface search reads every glyph in the frame, and unlike the
            // press it now runs on each pointer motion, so it is asked only
            // when a shader surface exists to route to.
            if let Some(renderer) = self.renderer.as_mut()
                && renderer.has_shader_surfaces()
                && let Some((surface_id, u, v)) = Self::surface_target_for_frame_window(
                    &window_state.render,
                    target_fid,
                    ev_x,
                    ev_y,
                )
            {
                renderer.surface_mouse_hover(surface_id, u, v);
            }
            #[cfg(feature = "webview")]
            if let Some(resolved) = Self::resolve_webview_pointer(
                &window_state.render,
                pointer_capture,
                lx,
                ly,
                target_fid,
                ev_x,
                ev_y,
            ) {
                webview_delivery = Some((
                    resolved.target,
                    WebViewInput::PointerMove {
                        position: resolved.position,
                        modifiers: Self::webview_modifiers(modifiers),
                    },
                ));
            }
            let appearance_target = pointer_owner
                .target()
                .map(|(x, y, frame_id)| (frame_id, x, y));
            dirty |= window_state
                .render
                .update_presented_pointer_motion(appearance_target);
            if dirty {
                window_state.render.mark_dirty();
            }
            if let Some(held) = self
                .scroll_bar_grab
                .as_mut()
                .filter(|held| held.window_id == window_id)
            {
                // The toolkit's bar holds the pointer: Lisp hears of the
                // thumb, not of the mouse.
                if report == PointerReport::Motion {
                    event = held
                        .motion((lx, ly))
                        .map(|event| Self::scroll_bar_input(event, held.frame_id, modifiers));
                }
            } else if report == PointerReport::Motion {
                let position = PointerPosition {
                    x: ev_x,
                    y: ev_y,
                    target_frame_id: target_fid,
                    time: observe_platform_now(),
                };
                match Self::positioned_pointer_input_event(
                    &window_state.render,
                    pointer_owner,
                    position,
                    PointerAction::Move { modifiers },
                ) {
                    Ok(input) => {
                        event = Some(input);
                    }
                    Err(error) => {
                        tracing::error!(
                            ?error,
                            target_fid,
                            ev_x,
                            ev_y,
                            "dropping incoherent mouse-move input"
                        );
                    }
                }
            }
            if let Some(event) = event {
                self.comms.send_input(event);
            }
        }
        #[cfg(feature = "webview")]
        if let Some((delivery, input)) = webview_delivery
            && let Some(system) = self.webview_system.as_mut()
        {
            let view = delivery.view();
            if let Some(target) = delivery.resolve(system)
                && let Err(error) = system.input(target, input)
            {
                tracing::warn!(%view, %error, "dropping WebView pointer-move input");
            }
        }
    }

    pub(super) fn handle_cursor_left(&mut self, window_id: WindowId) {
        if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
            window_state.render.clear_pointer_hover();
            window_state.render.scroll_input.reset();
        }
    }

    pub(super) fn handle_mouse_wheel(
        &mut self,
        window_id: WindowId,
        device: Option<DeviceId>,
        delta: MouseScrollDelta,
        phase: TouchPhase,
        source: winit::event::ScrollSource,
    ) {
        #[cfg(feature = "webview")]
        let pointer_capture = self.live_webview_pointer_capture(window_id);
        let modifiers = self.modifiers;
        let Some(route) = self
            .frame_windows
            .get_by_winit_mut(window_id)
            .and_then(|window_state| {
                let scale = window_state.scale_factor();
                let pointer_owner = Self::pointer_owner(
                    window_state,
                    window_state.render.mouse_pos.0,
                    window_state.render.mouse_pos.1,
                );
                let (ev_x, ev_y, target_fid) = pointer_owner.raw_target().unwrap_or_else(|| {
                    Self::pointer_target_for_frame_window(
                        window_state,
                        window_state.render.mouse_pos.0,
                        window_state.render.mouse_pos.1,
                    )
                });
                #[cfg(feature = "webview")]
                if let Some(resolved) = Self::resolve_webview_pointer(
                    &window_state.render,
                    pointer_capture,
                    window_state.render.mouse_pos.0,
                    window_state.render.mouse_pos.1,
                    target_fid,
                    ev_x,
                    ev_y,
                ) {
                    window_state.render.scroll_input.reset();
                    let action = match webview_scroll_delta(delta, scale) {
                        Some(delta) => WebViewWheelAction::Forward {
                            target: resolved.target,
                            position: resolved.position,
                            delta,
                            modifiers: Self::webview_modifiers(modifiers),
                        },
                        None => WebViewWheelAction::DropInvalidDelta,
                    };
                    return Some(WheelRoute::WebView(action));
                }
                let position = PointerPosition {
                    x: ev_x,
                    y: ev_y,
                    target_frame_id: target_fid,
                    time: observe_platform_now(),
                };
                let target = match Self::positioned_pointer_target(
                    &window_state.render,
                    pointer_owner,
                    position,
                ) {
                    Ok(target) => target,
                    Err(error) => {
                        window_state.render.scroll_input.reset();
                        tracing::error!(
                            ?error,
                            target_fid,
                            ev_x,
                            ev_y,
                            "dropping incoherent mouse-wheel input"
                        );
                        return None;
                    }
                };
                let target_window = match target {
                    PointerTarget::Presented { hit: Some(hit), .. } => hit.region().window(),
                    _ => None,
                };
                let frame = window_state.render.frame_for_target(target_fid);
                let policy = frame
                    .map(|frame| frame.scroll_input_policy)
                    .unwrap_or_default();
                let info = frame.and_then(|frame| {
                    frame
                        .window_infos
                        .iter()
                        .find(|info| Some(info.window_id) == target_window)
                });
                let scroll_target = super::scroll_input::ScrollTarget {
                    frame: target_fid,
                    window: target_window,
                    buffer: info.map(|info| info.buffer_id),
                    height: info
                        .map(|info| info.bounds.height)
                        .or_else(|| frame.map(|frame| frame.height))
                        .unwrap_or(1.0),
                    scale,
                    policy,
                    modifiers,
                    device,
                };
                let outcome =
                    window_state
                        .render
                        .scroll_input
                        .convert(delta, scroll_target, phase, source);
                Some(WheelRoute::Emacs {
                    position,
                    target,
                    outcome,
                })
            })
        else {
            return;
        };

        match route {
            #[cfg(feature = "webview")]
            WheelRoute::WebView(action) => match action {
                WebViewWheelAction::Forward {
                    target: delivery,
                    position,
                    delta,
                    modifiers,
                } => {
                    if let Some(system) = self.webview_system.as_mut() {
                        let view = delivery.view();
                        if let Some(target) = delivery.resolve(system)
                            && let Err(error) = system.input(
                                target,
                                WebViewInput::Scroll {
                                    position,
                                    delta,
                                    modifiers,
                                },
                            )
                        {
                            tracing::warn!(%view, %error, "dropping WebView scroll input");
                        }
                    }
                }
                WebViewWheelAction::DropInvalidDelta => {}
            },
            WheelRoute::Emacs {
                position,
                target,
                outcome,
            } => match outcome {
                super::scroll_input::ScrollOutcome::Emit(delta) => {
                    let action = PointerAction::Scroll { delta, modifiers };
                    let input = InputEvent::PositionedPointer(PositionedPointerInput {
                        position,
                        target,
                        action,
                    });
                    let (receipt, token) = self.comms.send_input_with_receipt(input);
                    if let Some(receipt) = &receipt
                        && let Some(state) = self.frame_windows.get_by_winit_mut(window_id)
                    {
                        state
                            .render
                            .compositor
                            .input_scroll
                            .observe_input(receipt.clone(), token);
                    }
                    if let (
                        ScrollDelta::Pixels {
                            x: horizontal,
                            y: vertical,
                        },
                        Some(receipt),
                    ) = (delta, receipt)
                        && modifiers == 0
                        && horizontal.abs() <= vertical.abs()
                        && let Some(state) = self.frame_windows.get_by_winit_mut(window_id)
                        && state.render.emacs_frame_id == position.target_frame_id
                        && matches!(
                            state.render.compositor.layout,
                            super::frame_compositor::layout_driver::LayoutDriver::Settled
                        )
                        && !state.render.compositor.transitions.has_active()
                        && !state
                            .render
                            .compositor
                            .renderer_effects
                            .scroll_effects_active()
                        && let Some(frame) = state.render.compositor.current_frame.as_ref()
                        && state.render.compositor.input_scroll.push(
                            &state.render.compositor.coverage_retention,
                            frame,
                            position.x,
                            position.y,
                            -vertical.round(),
                            receipt,
                            token,
                        )
                    {
                        state.render.compositor.current_scene_generation =
                            super::frame_state::next_scene_generation();
                        state.render.compositor.current_row_damage = None;
                        state.render.mark_dirty();
                    }
                }
                super::scroll_input::ScrollOutcome::TouchEnd => {
                    let input = InputEvent::PositionedPointer(PositionedPointerInput {
                        position,
                        target,
                        action: PointerAction::TouchEnd,
                    });
                    self.comms.send_input(input);
                }
                super::scroll_input::ScrollOutcome::Buffered
                | super::scroll_input::ScrollOutcome::Suppress => {}
            },
        }
        self.record_idle_dim_activity(window_id);
    }

    pub(super) fn handle_pinch_gesture(
        &mut self,
        window_id: WindowId,
        device: Option<DeviceId>,
        delta: f64,
        phase: TouchPhase,
    ) {
        if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
            let pointer_owner = Self::pointer_owner(
                window_state,
                window_state.render.mouse_pos.0,
                window_state.render.mouse_pos.1,
            );
            let (ev_x, ev_y, target_fid) = pointer_owner.raw_target().unwrap_or_else(|| {
                Self::pointer_target_for_frame_window(
                    window_state,
                    window_state.render.mouse_pos.0,
                    window_state.render.mouse_pos.1,
                )
            });
            let position = PointerPosition {
                x: ev_x,
                y: ev_y,
                target_frame_id: target_fid,
                time: observe_platform_now(),
            };
            // Update per-device pinch accumulation before target lookup so a
            // transient target failure never drops a finite delta or leaves
            // terminal/started gesture state out of sync.
            let pinch = match window_state
                .render
                .pinch_input
                .convert(device, delta, phase)
            {
                super::pinch_input::PinchConversion::Emit(pinch) => pinch,
                super::pinch_input::PinchConversion::IgnoredNonFinite
                | super::pinch_input::PinchConversion::NoActiveGesture => return,
            };
            let target = match Self::positioned_pointer_target(
                &window_state.render,
                pointer_owner,
                position,
            ) {
                Ok(target) => target,
                Err(error) => {
                    if pinch.dx == 0.0 {
                        window_state
                            .render
                            .pinch_input
                            .mark_start_undelivered(device);
                    }
                    tracing::error!(
                        ?error,
                        target_fid,
                        ev_x,
                        ev_y,
                        "dropping incoherent pinch-gesture input"
                    );
                    return;
                }
            };
            let action = PointerAction::Pinch {
                dx: pinch.dx,
                dy: pinch.dy,
                scale: pinch.scale,
                angle: pinch.angle,
                modifiers: self.modifiers,
            };
            self.comms
                .send_input(InputEvent::PositionedPointer(PositionedPointerInput {
                    position,
                    target,
                    action,
                }));
            self.record_idle_dim_activity(window_id);
        }
    }
}
