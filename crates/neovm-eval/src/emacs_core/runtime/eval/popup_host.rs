//! Popup, dialog, and tooltip host routing from any owner (S3b.1 class 5).
//!
//! GNU Emacs 31.1 (`a360712c9d`) runs `x-popup-menu`, `x-popup-dialog`,
//! `x-show-tip`, `x-hide-tip`, and `show_help_echo` on whichever thread calls
//! them (`src/menu.c`, `src/xfns.c`, `src/pgtkfns.c`, `src/keyboard.c`: no
//! thread test). In Neomacs only main holds the display host, while all popup
//! and tooltip host methods are non-blocking:
//!
//! - an owner holding the display host (main) calls it directly;
//! - a Green worker in a hosted session sends a typed [`PopupHostRequest`]
//!   over the C4b host-service hop, which main serves even while parked;
//! - an owner with no host and no hosted session keeps the unhosted behaviour.
//!
//! The host half is a plain function of `&mut dyn DisplayHost` and the
//! request (a signature guard below keeps a `Context`, Lisp, and `Value` out
//! of it). A host refusal crosses back as the direct body's exact error string.

use super::protocol::DisplayHost;
use super::{Context, MenuPresentation, PopupMenuRequest, ToolkitMenu};
pub use crate::host_effect::popup_host::{
    PopupHostReply, PopupHostRequest, PopupMenuRequestPayload, ShowTooltipRequestPayload,
};
use neomacs_display_protocol::PopupPlacement;
use neomacs_display_protocol::face::Face;
use neomacs_display_protocol::font::ResolvedFont;
use neomacs_display_protocol::menu::{
    MenuAvailability, MenuBarRequestId, MenuCheckState, MenuIndicator, MenuItemKind, MenuToken,
    PopupMenuItem, TerminalMenuPicture,
};
use neomacs_display_protocol::tooltip::{
    MenuTooltips, TooltipGeneration, TooltipLimits, TooltipRequest, TooltipTextRun,
};
use neovm_value::display_vocab::FrameId;
use neovm_value::error::{Flow, signal};
use neovm_value::value::Value;
use std::time::Duration;

/// The host half: exactly the non-blocking popup/tooltip host calls the direct
/// body makes.
pub(crate) fn perform_popup_host(
    host: &mut dyn DisplayHost,
    request: PopupHostRequest,
) -> PopupHostReply {
    match request {
        PopupHostRequest::PopupMenuVisibleRows {
            x_bits,
            y_bits,
            entry_count,
        } => PopupHostReply::VisibleRows(host.popup_menu_visible_rows(
            f32::from_bits(x_bits),
            f32::from_bits(y_bits),
            entry_count,
        )),
        PopupHostRequest::OwnsNativeMenuTooltips => {
            PopupHostReply::OwnsNativeMenuTooltips(host.owns_native_menu_tooltips())
        }
        PopupHostRequest::ShowPopupMenu(encoded) => {
            let menu = match crate::host_effect::encoded::decode(&encoded) {
                Ok(wire) => match wire.into_request() {
                    Some(menu) => menu,
                    None => return PopupHostReply::HostError("invalid popup menu request".into()),
                },
                Err(message) => return PopupHostReply::HostError(message),
            };
            match host.show_popup_menu(menu) {
                Ok(()) => PopupHostReply::Done,
                Err(message) => PopupHostReply::HostError(message),
            }
        }
        PopupHostRequest::HidePopupMenu { session, revision } => {
            match host.hide_popup_menu(MenuToken { session, revision }) {
                Ok(()) => PopupHostReply::Done,
                Err(message) => PopupHostReply::HostError(message),
            }
        }
        PopupHostRequest::ShowTooltip { frame, request } => {
            let request = match crate::host_effect::encoded::decode(&request) {
                Ok(wire) => match wire.into_request() {
                    Some(request) => request,
                    None => return PopupHostReply::HostError("invalid tooltip request".into()),
                },
                Err(message) => return PopupHostReply::HostError(message),
            };
            match host.show_tooltip(FrameId(frame), request) {
                Ok(()) => PopupHostReply::Done,
                Err(message) => PopupHostReply::HostError(message),
            }
        }
        PopupHostRequest::HideTooltip => match host.hide_tooltip() {
            Ok(hidden) => PopupHostReply::Hidden(hidden),
            Err(message) => PopupHostReply::HostError(message),
        },
        PopupHostRequest::TooltipGeneration => {
            PopupHostReply::TooltipGeneration(host.tooltip_generation().map(TooltipGeneration::raw))
        }
    }
}

/// Signature guard (S3b.1 note b): the host half names only the host and the
/// plain request; a `Context`, Lisp callback, or `Value` fails to compile.
const _: fn(&mut dyn DisplayHost, PopupHostRequest) -> PopupHostReply = perform_popup_host;

static_assertions::assert_impl_all!(PopupHostRequest: Send, Clone);
static_assertions::assert_impl_all!(PopupHostReply: Send, Clone);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct DurationWire {
    secs: u64,
    nanos: u32,
}

impl DurationWire {
    fn from_duration(d: Duration) -> Self {
        Self {
            secs: d.as_secs(),
            nanos: d.subsec_nanos(),
        }
    }

    fn into_duration(self) -> Option<Duration> {
        (self.nanos < 1_000_000_000).then(|| Duration::new(self.secs, self.nanos))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum MenuAvailabilityWire {
    Enabled,
    Disabled,
}

impl MenuAvailabilityWire {
    fn from_value(v: MenuAvailability) -> Self {
        match v {
            MenuAvailability::Enabled => Self::Enabled,
            MenuAvailability::Disabled => Self::Disabled,
        }
    }

    fn into_value(self) -> MenuAvailability {
        match self {
            Self::Enabled => MenuAvailability::Enabled,
            Self::Disabled => MenuAvailability::Disabled,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum MenuCheckStateWire {
    Off,
    On,
}

impl MenuCheckStateWire {
    fn from_value(v: MenuCheckState) -> Self {
        match v {
            MenuCheckState::Off => Self::Off,
            MenuCheckState::On => Self::On,
        }
    }

    fn into_value(self) -> MenuCheckState {
        match self {
            Self::Off => MenuCheckState::Off,
            Self::On => MenuCheckState::On,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum MenuIndicatorWire {
    None,
    Toggle(MenuCheckStateWire),
    Radio(MenuCheckStateWire),
}

impl MenuIndicatorWire {
    fn from_value(v: MenuIndicator) -> Self {
        match v {
            MenuIndicator::None => Self::None,
            MenuIndicator::Toggle(state) => Self::Toggle(MenuCheckStateWire::from_value(state)),
            MenuIndicator::Radio(state) => Self::Radio(MenuCheckStateWire::from_value(state)),
        }
    }

    fn into_value(self) -> MenuIndicator {
        match self {
            Self::None => MenuIndicator::None,
            Self::Toggle(state) => MenuIndicator::Toggle(state.into_value()),
            Self::Radio(state) => MenuIndicator::Radio(state.into_value()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum MenuItemKindWire {
    Command {
        availability: MenuAvailabilityWire,
        indicator: MenuIndicatorWire,
    },
    Submenu {
        availability: MenuAvailabilityWire,
    },
    Label {
        availability: MenuAvailabilityWire,
    },
    Separator {
        availability: MenuAvailabilityWire,
    },
}

impl MenuItemKindWire {
    fn from_value(v: MenuItemKind) -> Self {
        match v {
            MenuItemKind::Command {
                availability,
                indicator,
            } => Self::Command {
                availability: MenuAvailabilityWire::from_value(availability),
                indicator: MenuIndicatorWire::from_value(indicator),
            },
            MenuItemKind::Submenu { availability } => Self::Submenu {
                availability: MenuAvailabilityWire::from_value(availability),
            },
            MenuItemKind::Label { availability } => Self::Label {
                availability: MenuAvailabilityWire::from_value(availability),
            },
            MenuItemKind::Separator { availability } => Self::Separator {
                availability: MenuAvailabilityWire::from_value(availability),
            },
        }
    }

    fn into_value(self) -> MenuItemKind {
        match self {
            Self::Command {
                availability,
                indicator,
            } => MenuItemKind::Command {
                availability: availability.into_value(),
                indicator: indicator.into_value(),
            },
            Self::Submenu { availability } => MenuItemKind::Submenu {
                availability: availability.into_value(),
            },
            Self::Label { availability } => MenuItemKind::Label {
                availability: availability.into_value(),
            },
            Self::Separator { availability } => MenuItemKind::Separator {
                availability: availability.into_value(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct PopupMenuItemWire {
    kind: MenuItemKindWire,
    help: Option<String>,
    label: String,
    shortcut: String,
    depth: u32,
}

impl PopupMenuItemWire {
    fn from_item(item: PopupMenuItem) -> Self {
        Self {
            kind: MenuItemKindWire::from_value(item.kind),
            help: item.help,
            label: item.label,
            shortcut: item.shortcut,
            depth: item.depth,
        }
    }

    fn into_item(self) -> PopupMenuItem {
        PopupMenuItem {
            kind: self.kind.into_value(),
            help: self.help,
            label: self.label,
            shortcut: self.shortcut,
            depth: self.depth,
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct TooltipTextRunWire {
    start: usize,
    end: usize,
    face: Face,
    font: Option<ResolvedFont>,
}

impl TooltipTextRunWire {
    fn from_run(run: TooltipTextRun) -> Self {
        Self {
            start: run.range.start,
            end: run.range.end,
            face: run.face,
            font: run.font,
        }
    }

    fn into_run(self) -> TooltipTextRun {
        TooltipTextRun {
            range: self.start..self.end,
            face: self.face,
            font: self.font,
        }
    }
}

/// `TooltipRequest` on the encoded wire (S3b.1 class 5).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ShowTooltipRequestWire {
    generation: Option<u64>,
    text: String,
    runs: Vec<TooltipTextRunWire>,
    offset: (i32, i32),
    timeout: DurationWire,
    foreground: Option<u32>,
    background: Option<u32>,
    border: Option<u32>,
    border_width: u32,
    padding: u32,
    max_size: Option<(u32, u32)>,
}

impl ShowTooltipRequestWire {
    pub fn from_request(request: TooltipRequest) -> Self {
        Self {
            generation: request.generation.map(TooltipGeneration::raw),
            text: request.text,
            runs: request
                .runs
                .into_iter()
                .map(TooltipTextRunWire::from_run)
                .collect(),
            offset: request.offset,
            timeout: DurationWire::from_duration(request.timeout),
            foreground: request.foreground,
            background: request.background,
            border: request.border,
            border_width: request.border_width,
            padding: request.padding,
            max_size: request
                .max_size
                .map(|limits| (limits.columns.get(), limits.rows.get())),
        }
    }

    fn into_request(self) -> Option<TooltipRequest> {
        let max_size = match self.max_size {
            Some((cols, rows)) => Some(TooltipLimits::new(cols, rows)?),
            None => None,
        };
        Some(TooltipRequest {
            generation: self.generation.map(TooltipGeneration::from_raw),
            text: self.text,
            runs: self
                .runs
                .into_iter()
                .map(TooltipTextRunWire::into_run)
                .collect(),
            offset: self.offset,
            timeout: self.timeout.into_duration()?,
            foreground: self.foreground,
            background: self.background,
            border: self.border,
            border_width: self.border_width,
            padding: self.padding,
            max_size,
        })
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct MenuTooltipsWire {
    appearance: ShowTooltipRequestWire,
    delay: DurationWire,
    short_delay: DurationWire,
    recent: DurationWire,
}

impl MenuTooltipsWire {
    fn from_tooltips(tooltips: MenuTooltips) -> Self {
        Self {
            appearance: ShowTooltipRequestWire::from_request(tooltips.appearance),
            delay: DurationWire::from_duration(tooltips.delay),
            short_delay: DurationWire::from_duration(tooltips.short_delay),
            recent: DurationWire::from_duration(tooltips.recent),
        }
    }

    fn into_tooltips(self) -> Option<MenuTooltips> {
        Some(MenuTooltips {
            appearance: self.appearance.into_request()?,
            delay: self.delay.into_duration()?,
            short_delay: self.short_delay.into_duration()?,
            recent: self.recent.into_duration()?,
        })
    }
}

/// `MenuPresentation` on the encoded wire.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
enum MenuPresentationWire {
    Toolkit {
        placement: PopupPlacement,
        title: Option<String>,
        entries: Vec<PopupMenuItemWire>,
        selected: usize,
    },
    Terminal(TerminalMenuPicture),
}

impl MenuPresentationWire {
    fn from_presentation(presentation: MenuPresentation) -> Self {
        match presentation {
            MenuPresentation::Toolkit(menu) => Self::Toolkit {
                placement: menu.placement,
                title: menu.title,
                entries: menu
                    .entries
                    .into_iter()
                    .map(PopupMenuItemWire::from_item)
                    .collect(),
                selected: menu.selected,
            },
            MenuPresentation::Terminal(picture) => Self::Terminal(picture),
        }
    }

    fn into_presentation(self) -> MenuPresentation {
        match self {
            Self::Toolkit {
                placement,
                title,
                entries,
                selected,
            } => MenuPresentation::Toolkit(ToolkitMenu {
                placement,
                title,
                entries: entries
                    .into_iter()
                    .map(PopupMenuItemWire::into_item)
                    .collect(),
                selected,
            }),
            Self::Terminal(picture) => MenuPresentation::Terminal(picture),
        }
    }
}

/// `PopupMenuRequest` on the encoded wire (S3b.1 class 5).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PopupMenuRequestWire {
    tooltips: Option<MenuTooltipsWire>,
    request_id: Option<u64>,
    token_session: u64,
    token_revision: u64,
    frame_id: u64,
    presentation: MenuPresentationWire,
}

impl PopupMenuRequestWire {
    pub fn from_request(menu: PopupMenuRequest) -> Self {
        Self {
            tooltips: menu.tooltips.map(MenuTooltipsWire::from_tooltips),
            request_id: menu.request_id.map(|id| id.0),
            token_session: menu.token.session,
            token_revision: menu.token.revision,
            frame_id: menu.frame_id.0,
            presentation: MenuPresentationWire::from_presentation(menu.presentation),
        }
    }

    fn into_request(self) -> Option<PopupMenuRequest> {
        let tooltips = match self.tooltips {
            Some(tooltips) => Some(tooltips.into_tooltips()?),
            None => None,
        };
        Some(PopupMenuRequest {
            tooltips,
            request_id: self.request_id.map(MenuBarRequestId),
            token: MenuToken {
                session: self.token_session,
                revision: self.token_revision,
            },
            frame_id: FrameId(self.frame_id),
            presentation: self.presentation.into_presentation(),
        })
    }
}

impl Context {
    /// Whether this owner can reach a popup/tooltip display host: either main
    /// holds the host directly or a Green worker is inside a hosted session.
    pub fn has_popup_host_route(&self) -> bool {
        self.has_hosted_display_session()
    }

    /// Query `popup_menu_visible_rows` wherever the display host lives.
    pub fn popup_menu_visible_rows_host(
        &mut self,
        x: f32,
        y: f32,
        entry_count: usize,
    ) -> Result<Option<usize>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                return Ok(self
                    .local_display_host_ref()
                    .expect("LocalMain has host")
                    .popup_menu_visible_rows(x, y, entry_count));
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_popup(PopupHostRequest::PopupMenuVisibleRows {
            x_bits: x.to_bits(),
            y_bits: y.to_bits(),
            entry_count,
        })? {
            PopupHostReply::VisibleRows(rows) => Ok(rows),
            PopupHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            _ => Err(signal(
                "error",
                vec![Value::string("unexpected popup host reply")],
            )),
        }
    }

    /// Query `owns_native_menu_tooltips` wherever the display host lives.
    pub fn owns_native_menu_tooltips_host(&mut self) -> Result<bool, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                return Ok(self
                    .local_display_host_ref()
                    .expect("LocalMain has host")
                    .owns_native_menu_tooltips());
            }
            super::HostRouteTier::NoHost => return Ok(false),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_popup(PopupHostRequest::OwnsNativeMenuTooltips)? {
            PopupHostReply::OwnsNativeMenuTooltips(owns) => Ok(owns),
            PopupHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            _ => Err(signal(
                "error",
                vec![Value::string("unexpected popup host reply")],
            )),
        }
    }

    /// Present a popup menu on whichever owner holds the display host.
    /// Returns `Ok(None)` when unhosted; `Ok(Some(res))` with the host's exact
    /// result when hosted; `Err(Flow)` when interrupted (e.g. `quit`).
    pub fn show_popup_menu_host(
        &mut self,
        menu: PopupMenuRequest,
    ) -> Result<Option<Result<(), String>>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                return Ok(self.with_local_display_host(|_ctx, host| host.show_popup_menu(menu)));
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        let encoded =
            crate::host_effect::encoded::encode(&PopupMenuRequestWire::from_request(menu))
                .map_err(|err| signal("error", vec![Value::string(err)]))?;
        match self.green_host_popup(PopupHostRequest::ShowPopupMenu(encoded))? {
            PopupHostReply::Done => Ok(Some(Ok(()))),
            PopupHostReply::HostError(message) => Ok(Some(Err(message))),
            _ => Ok(Some(Err("unexpected popup host reply".to_owned()))),
        }
    }

    /// Dismiss a popup menu revision on whichever owner holds the display host.
    pub fn hide_popup_menu_host(
        &mut self,
        token: MenuToken,
    ) -> Result<Option<Result<(), String>>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                return Ok(self.with_local_display_host(|_ctx, host| host.hide_popup_menu(token)));
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_popup(PopupHostRequest::HidePopupMenu {
            session: token.session,
            revision: token.revision,
        })? {
            PopupHostReply::Done => Ok(Some(Ok(()))),
            PopupHostReply::HostError(message) => Ok(Some(Err(message))),
            _ => Ok(Some(Err("unexpected popup host reply".to_owned()))),
        }
    }

    /// Present a tooltip on whichever owner holds the display host.
    /// Returns `Ok(None)` when unhosted; `Ok(Some(res))` when hosted.
    pub fn show_tooltip_host(
        &mut self,
        frame_id: FrameId,
        request: TooltipRequest,
    ) -> Result<Option<Result<(), String>>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                return Ok(
                    self.with_local_display_host(|_ctx, host| host.show_tooltip(frame_id, request))
                );
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        let encoded =
            crate::host_effect::encoded::encode(&ShowTooltipRequestWire::from_request(request))
                .map_err(|err| signal("error", vec![Value::string(err)]))?;
        match self.green_host_popup(PopupHostRequest::ShowTooltip {
            frame: frame_id.0,
            request: encoded,
        })? {
            PopupHostReply::Done => Ok(Some(Ok(()))),
            PopupHostReply::HostError(message) => Ok(Some(Err(message))),
            _ => Ok(Some(Err("unexpected popup host reply".to_owned()))),
        }
    }

    /// Dismiss any active tooltip on whichever owner holds the display host.
    /// Returns `Ok(None)` when unhosted; `Ok(Some(res))` when hosted.
    pub fn hide_tooltip_host(&mut self) -> Result<Option<Result<bool, String>>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                return Ok(self.with_local_display_host(|_ctx, host| host.hide_tooltip()));
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_popup(PopupHostRequest::HideTooltip)? {
            PopupHostReply::Hidden(hidden) => Ok(Some(Ok(hidden))),
            PopupHostReply::HostError(message) => Ok(Some(Err(message))),
            _ => Ok(Some(Err("unexpected popup host reply".to_owned()))),
        }
    }

    /// Query `tooltip_generation` wherever the display host lives.
    pub fn tooltip_generation_host(&mut self) -> Result<Option<TooltipGeneration>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                return Ok(self
                    .local_display_host_ref()
                    .expect("LocalMain has host")
                    .tooltip_generation());
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_popup(PopupHostRequest::TooltipGeneration)? {
            PopupHostReply::TooltipGeneration(generation) => {
                Ok(generation.map(TooltipGeneration::from_raw))
            }
            PopupHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            _ => Err(signal(
                "error",
                vec![Value::string("unexpected popup host reply")],
            )),
        }
    }
}
