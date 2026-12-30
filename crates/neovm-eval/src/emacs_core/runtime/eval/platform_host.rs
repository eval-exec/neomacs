//! Platform resource and macOS AppKit host calls from any owner (S3b.1 class 6).
//!
//! GNU runs `x-get-resource` (`src/frame.c:6248, 6321`) and the macOS `ns-*`
//! resource, hide, file-panel and modeless-panel primitives (`src/nsfns.m`)
//! on whichever thread calls them (neither file has a thread test). Only main
//! holds the display host:
//!
//! - an owner holding the display host (main) calls it directly;
//! - a Green worker in a hosted session sends a typed [`PlatformHostRequest`]
//!   over the C4b host-service hop, which main serves even while parked;
//! - an owner with no host and no hosted session keeps today's behaviour.
//!
//! The host half is a plain function of `&mut dyn DisplayHost` and the
//! request (a signature guard below keeps a `Context`, Lisp and `Value`
//! out of it). A host refusal maps to the direct body's `(error MESSAGE)`.

use super::Context;
use super::protocol::{DisplayHost, GuiResourceQuery};
use crate::host_effect::contracts::NsColorListEntry;
#[cfg(target_os = "macos")]
pub use crate::host_effect::platform_host::{
    NsAppleScriptValueRepr, NsAttentionUrgencyRepr, NsDockRequestRepr, NsFilePanelKindRepr,
    NsFilePanelRequestRepr, NsFontChoiceRepr, NsFontRequestRepr, NsHideActionRepr, NsPanelKindRepr,
    NsServiceResultRepr,
};
pub use crate::host_effect::platform_host::{PlatformHostReply, PlatformHostRequest};
use neovm_value::error::{Flow, signal};
use neovm_value::value::Value;

/// The host half: exactly the host call the direct body makes.
pub(crate) fn perform_platform_host(
    host: &mut dyn DisplayHost,
    request: PlatformHostRequest,
) -> PlatformHostReply {
    match request {
        PlatformHostRequest::GuiResource {
            name,
            class,
            inhibit_native,
        } => {
            let query = GuiResourceQuery {
                name,
                class,
                inhibit_native,
            };
            PlatformHostReply::Resource(host.gui_resource(&query))
        }
        PlatformHostRequest::PlatformLogicalColors => {
            PlatformHostReply::LogicalColors(host.platform_logical_colors())
        }
        PlatformHostRequest::NsColorListEntries => PlatformHostReply::NsColorListEntries(
            host.ns_color_list_entries()
                .into_iter()
                .map(ns_color_list_entry_from_display)
                .collect(),
        ),
        PlatformHostRequest::MouseAbsolutePixelPosition { frame_id } => {
            PlatformHostReply::AbsolutePointerPosition(
                host.mouse_absolute_pixel_position(neovm_value::display_vocab::FrameId(frame_id)),
            )
        }
        PlatformHostRequest::SetMouseAbsolutePixelPosition { frame_id, x, y } => {
            PlatformHostReply::AbsolutePointerWarped(host.set_mouse_absolute_pixel_position(
                neovm_value::display_vocab::FrameId(frame_id),
                x,
                y,
            ))
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsGetResource { name } => {
            PlatformHostReply::Resource(host.ns_resource(&name))
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsSetResource { name, value } => {
            host.set_ns_resource(&name, value.as_deref());
            PlatformHostReply::Done
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsHideApplication(action) => {
            host.ns_hide_application(ns_hide_action_from_repr(action));
            PlatformHostReply::Done
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsReadFileName(request) => {
            let native = ns_file_panel_request_from_repr(request);
            match host.ns_read_file_name(&native) {
                Ok(path) => PlatformHostReply::FileName(path),
                Err(message) => PlatformHostReply::HostError(message),
            }
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsShowPanel(panel) => {
            host.ns_show_panel(ns_panel_kind_from_repr(panel));
            PlatformHostReply::Done
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsAppKitVersion => {
            PlatformHostReply::AppKitVersion(host.ns_app_kit_version())
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsSelectFont(font) => {
            match host.ns_select_font(neomacs_display_protocol::NsFontRequest {
                family: font.family,
                size: f64::from_bits(font.size_bits),
                weight: font.weight,
                slant: font.slant,
                width: font.width,
            }) {
                Ok(font) => PlatformHostReply::SelectedFont(font.map(ns_font_choice_repr)),
                Err(message) => PlatformHostReply::HostError(message),
            }
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsDock(request) => {
            host.ns_dock(ns_dock_request_from_repr(request));
            PlatformHostReply::Done
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsRunAppleScript { source } => {
            match host.ns_run_applescript(&source) {
                Ok(value) => PlatformHostReply::AppleScript(ns_applescript_value_repr(value)),
                Err(message) => PlatformHostReply::HostError(message),
            }
        }
        #[cfg(target_os = "macos")]
        PlatformHostRequest::NsPerformService { service, text } => {
            use neomacs_display_protocol::NsServiceResult;
            match host.ns_perform_service(&service, text.as_deref()) {
                Ok(result) => PlatformHostReply::Service(match result {
                    NsServiceResult::Unavailable => NsServiceResultRepr::Unavailable,
                    NsServiceResult::Text(text) => NsServiceResultRepr::Text(text),
                    NsServiceResult::NoText => NsServiceResultRepr::NoText,
                }),
                Err(message) => PlatformHostReply::HostError(message),
            }
        }
        PlatformHostRequest::FrameStackingOrder => match host.frame_stacking_order() {
            Ok(frames) => PlatformHostReply::FrameStackingOrder(
                frames.map(|ids| ids.into_iter().map(|frame| frame.0).collect()),
            ),
            Err(message) => PlatformHostReply::HostError(message),
        },
        PlatformHostRequest::RestackFrame {
            frame,
            sibling,
            above,
        } => {
            use neovm_value::display_vocab::FrameId;
            match host.restack_frame(FrameId(frame), FrameId(sibling), above) {
                Ok(()) => PlatformHostReply::Done,
                Err(message) => PlatformHostReply::HostError(message),
            }
        }
        PlatformHostRequest::RaiseFrame { frame, focus } => {
            match host.raise_frame(neovm_value::display_vocab::FrameId(frame), focus) {
                Ok(()) => PlatformHostReply::Done,
                Err(message) => PlatformHostReply::HostError(message),
            }
        }
        PlatformHostRequest::LowerFrame { frame } => {
            match host.lower_frame(neovm_value::display_vocab::FrameId(frame)) {
                Ok(()) => PlatformHostReply::Done,
                Err(message) => PlatformHostReply::HostError(message),
            }
        }
    }
}

fn ns_color_list_entry_from_display(
    entry: neomacs_display_protocol::NsColorEntry,
) -> NsColorListEntry {
    NsColorListEntry {
        name: entry.name,
        xw_rgb16: entry.xw_rgb16,
        defined_rgb16: entry.defined_rgb16,
    }
}

fn ns_color_entry_from_hop(entry: NsColorListEntry) -> neomacs_display_protocol::NsColorEntry {
    neomacs_display_protocol::NsColorEntry {
        name: entry.name,
        xw_rgb16: entry.xw_rgb16,
        defined_rgb16: entry.defined_rgb16,
    }
}

/// Signature guard (S3b.1 note b): the host half names only the host and the
/// plain request; a `Context`, Lisp callback or `Value` fails to compile.
const _: fn(&mut dyn DisplayHost, PlatformHostRequest) -> PlatformHostReply = perform_platform_host;

static_assertions::assert_impl_all!(PlatformHostRequest: Send, Clone);
static_assertions::assert_impl_all!(PlatformHostReply: Send, Clone);

#[cfg(target_os = "macos")]
fn ns_hide_action_repr(
    action: neomacs_display_protocol::NsApplicationHideAction,
) -> NsHideActionRepr {
    use neomacs_display_protocol::NsApplicationHideAction;
    match action {
        NsApplicationHideAction::Hide => NsHideActionRepr::Hide,
        NsApplicationHideAction::Unhide => NsHideActionRepr::Unhide,
        NsApplicationHideAction::Activate => NsHideActionRepr::Activate,
        NsApplicationHideAction::ActivateFront => NsHideActionRepr::ActivateFront,
        NsApplicationHideAction::HideOthers => NsHideActionRepr::HideOthers,
    }
}

#[cfg(target_os = "macos")]
fn ns_hide_action_from_repr(
    action: NsHideActionRepr,
) -> neomacs_display_protocol::NsApplicationHideAction {
    use neomacs_display_protocol::NsApplicationHideAction;
    match action {
        NsHideActionRepr::Hide => NsApplicationHideAction::Hide,
        NsHideActionRepr::Unhide => NsApplicationHideAction::Unhide,
        NsHideActionRepr::Activate => NsApplicationHideAction::Activate,
        NsHideActionRepr::ActivateFront => NsApplicationHideAction::ActivateFront,
        NsHideActionRepr::HideOthers => NsApplicationHideAction::HideOthers,
    }
}

#[cfg(target_os = "macos")]
fn ns_file_panel_request_repr(
    request: neomacs_display_protocol::NsFilePanelRequest,
) -> NsFilePanelRequestRepr {
    use neomacs_display_protocol::NsFilePanelKind;
    let kind = match request.kind {
        NsFilePanelKind::Save => NsFilePanelKindRepr::Save,
        NsFilePanelKind::OpenFile => NsFilePanelKindRepr::OpenFile,
        NsFilePanelKind::OpenDirectory => NsFilePanelKindRepr::OpenDirectory,
    };
    NsFilePanelRequestRepr {
        kind,
        prompt: request.prompt,
        directory: request.directory,
        initial_name: request.initial_name,
    }
}

#[cfg(target_os = "macos")]
fn ns_file_panel_request_from_repr(
    request: NsFilePanelRequestRepr,
) -> neomacs_display_protocol::NsFilePanelRequest {
    use neomacs_display_protocol::{NsFilePanelKind, NsFilePanelRequest};
    let kind = match request.kind {
        NsFilePanelKindRepr::Save => NsFilePanelKind::Save,
        NsFilePanelKindRepr::OpenFile => NsFilePanelKind::OpenFile,
        NsFilePanelKindRepr::OpenDirectory => NsFilePanelKind::OpenDirectory,
    };
    NsFilePanelRequest {
        kind,
        prompt: request.prompt,
        directory: request.directory,
        initial_name: request.initial_name,
    }
}

#[cfg(target_os = "macos")]
fn ns_panel_kind_repr(panel: neomacs_display_protocol::NsPanelKind) -> NsPanelKindRepr {
    use neomacs_display_protocol::NsPanelKind;
    match panel {
        NsPanelKind::ColorPanel => NsPanelKindRepr::ColorPanel,
        NsPanelKind::CharacterPalette => NsPanelKindRepr::CharacterPalette,
    }
}

#[cfg(target_os = "macos")]
fn ns_panel_kind_from_repr(panel: NsPanelKindRepr) -> neomacs_display_protocol::NsPanelKind {
    use neomacs_display_protocol::NsPanelKind;
    match panel {
        NsPanelKindRepr::ColorPanel => NsPanelKind::ColorPanel,
        NsPanelKindRepr::CharacterPalette => NsPanelKind::CharacterPalette,
    }
}

#[cfg(target_os = "macos")]
fn ns_font_choice_repr(font: neomacs_display_protocol::NsFontChoice) -> NsFontChoiceRepr {
    NsFontChoiceRepr {
        family: font.family,
        size_bits: font.size.to_bits(),
        bold: font.bold,
        italic: font.italic,
        condensed: font.condensed,
        expanded: font.expanded,
        weight_bits: font.weight.map(f32::to_bits),
        slant_bits: font.slant.map(f32::to_bits),
        width_bits: font.width.map(f32::to_bits),
    }
}

#[cfg(target_os = "macos")]
fn ns_font_choice_from_repr(font: NsFontChoiceRepr) -> neomacs_display_protocol::NsFontChoice {
    neomacs_display_protocol::NsFontChoice {
        family: font.family,
        size: f64::from_bits(font.size_bits),
        bold: font.bold,
        italic: font.italic,
        condensed: font.condensed,
        expanded: font.expanded,
        weight: font.weight_bits.map(f32::from_bits),
        slant: font.slant_bits.map(f32::from_bits),
        width: font.width_bits.map(f32::from_bits),
    }
}

#[cfg(target_os = "macos")]
fn ns_dock_request_repr(request: neomacs_display_protocol::NsDockRequest) -> NsDockRequestRepr {
    use neomacs_display_protocol::{NsAttentionUrgency, NsDockRequest};
    match request {
        NsDockRequest::Badge(label) => NsDockRequestRepr::Badge(label),
        NsDockRequest::Attention(urgency) => {
            NsDockRequestRepr::Attention(urgency.map(|urgency| match urgency {
                NsAttentionUrgency::Informational => NsAttentionUrgencyRepr::Informational,
                NsAttentionUrgency::Critical => NsAttentionUrgencyRepr::Critical,
            }))
        }
        NsDockRequest::Progress(fraction) => {
            NsDockRequestRepr::Progress(fraction.map(f64::to_bits))
        }
    }
}

#[cfg(target_os = "macos")]
fn ns_dock_request_from_repr(
    request: NsDockRequestRepr,
) -> neomacs_display_protocol::NsDockRequest {
    use neomacs_display_protocol::{NsAttentionUrgency, NsDockRequest};
    match request {
        NsDockRequestRepr::Badge(label) => NsDockRequest::Badge(label),
        NsDockRequestRepr::Attention(urgency) => {
            NsDockRequest::Attention(urgency.map(|urgency| match urgency {
                NsAttentionUrgencyRepr::Informational => NsAttentionUrgency::Informational,
                NsAttentionUrgencyRepr::Critical => NsAttentionUrgency::Critical,
            }))
        }
        NsDockRequestRepr::Progress(bits) => NsDockRequest::Progress(bits.map(f64::from_bits)),
    }
}

#[cfg(target_os = "macos")]
fn ns_applescript_value_repr(
    value: neomacs_display_protocol::NsAppleScriptValue,
) -> NsAppleScriptValueRepr {
    use neomacs_display_protocol::NsAppleScriptValue;
    match value {
        NsAppleScriptValue::Nothing => NsAppleScriptValueRepr::Nothing,
        NsAppleScriptValue::Text(text) => NsAppleScriptValueRepr::Text(text),
        NsAppleScriptValue::Number(number) => NsAppleScriptValueRepr::Number(number),
        NsAppleScriptValue::Other => NsAppleScriptValueRepr::Other,
    }
}

#[cfg(target_os = "macos")]
fn ns_applescript_value_from_repr(
    value: NsAppleScriptValueRepr,
) -> neomacs_display_protocol::NsAppleScriptValue {
    use neomacs_display_protocol::NsAppleScriptValue;
    match value {
        NsAppleScriptValueRepr::Nothing => NsAppleScriptValue::Nothing,
        NsAppleScriptValueRepr::Text(text) => NsAppleScriptValue::Text(text),
        NsAppleScriptValueRepr::Number(number) => NsAppleScriptValue::Number(number),
        NsAppleScriptValueRepr::Other => NsAppleScriptValue::Other,
    }
}

/// Where a platform host call ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlatformHostOutcome {
    /// The host method ran (directly or over the hop).
    Ran(PlatformHostReply),
    /// No display host and no hosted session.
    NoHost,
}

impl Context {
    /// Run one platform host call where the display host is. A host refusal is
    /// `(error MESSAGE)`, as the direct body signals it.
    pub fn platform_host(
        &mut self,
        request: PlatformHostRequest,
    ) -> Result<PlatformHostOutcome, Flow> {
        let reply = match self.host_route_tier() {
            super::HostRouteTier::LocalMain => self
                .with_reclaim_suspended_for_display_host(
                    "platform_host::perform_platform_host",
                    |host| perform_platform_host(host, request),
                )
                .expect("LocalMain has host"),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {
                self.green_host_platform(request)?
            }
            super::HostRouteTier::NoHost => return Ok(PlatformHostOutcome::NoHost),
        };
        match reply {
            PlatformHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            reply => Ok(PlatformHostOutcome::Ran(reply)),
        }
    }

    /// Query a GUI resource (`x-get-resource`) directly on main or over the hop
    /// from a hosted worker.
    pub fn platform_gui_resource(
        &mut self,
        query: GuiResourceQuery,
    ) -> Result<Option<String>, Flow> {
        let request = PlatformHostRequest::GuiResource {
            name: query.name,
            class: query.class,
            inhibit_native: query.inhibit_native,
        };
        match self.platform_host(request)? {
            PlatformHostOutcome::Ran(PlatformHostReply::Resource(value)) => Ok(value),
            PlatformHostOutcome::NoHost => Ok(None),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match gui_resource request",
                )],
            )),
        }
    }

    /// Query platform logical system colors once per connection open, directly
    /// on main or over the hop from a hosted worker.
    pub fn platform_logical_colors(&mut self) -> Result<Vec<(String, (u8, u8, u8))>, Flow> {
        match self.platform_host(PlatformHostRequest::PlatformLogicalColors)? {
            PlatformHostOutcome::Ran(PlatformHostReply::LogicalColors(entries)) => Ok(entries),
            PlatformHostOutcome::NoHost => Ok(Vec::new()),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match platform_logical_colors request",
                )],
            )),
        }
    }

    /// Query macOS `NSColorList` entries once per Cocoa connection open,
    /// directly on main or over the hop from a hosted worker.
    pub fn platform_ns_color_list_entries(
        &mut self,
    ) -> Result<Vec<neomacs_display_protocol::NsColorEntry>, Flow> {
        match self.platform_host(PlatformHostRequest::NsColorListEntries)? {
            PlatformHostOutcome::Ran(PlatformHostReply::NsColorListEntries(entries)) => {
                Ok(entries.into_iter().map(ns_color_entry_from_hop).collect())
            }
            PlatformHostOutcome::NoHost => Ok(Vec::new()),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_color_list_entries request",
                )],
            )),
        }
    }

    /// Query the live OS pointer position in Emacs display coordinates relative
    /// to `frame_id`'s display/screen, directly on main or over the hop from a
    /// hosted worker.
    pub fn platform_mouse_absolute_pixel_position(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
    ) -> Result<Option<(i64, i64)>, Flow> {
        match self.platform_host(PlatformHostRequest::MouseAbsolutePixelPosition {
            frame_id: frame_id.0,
        })? {
            PlatformHostOutcome::Ran(PlatformHostReply::AbsolutePointerPosition(pos)) => Ok(pos),
            PlatformHostOutcome::NoHost => Ok(None),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match mouse_absolute_pixel_position request",
                )],
            )),
        }
    }

    /// Warp the live OS pointer to Emacs display coordinates `(x, y)` relative
    /// to `frame_id`'s display/screen, directly on main or over the hop from a
    /// hosted worker.
    pub fn platform_set_mouse_absolute_pixel_position(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        x: i64,
        y: i64,
    ) -> Result<bool, Flow> {
        match self.platform_host(PlatformHostRequest::SetMouseAbsolutePixelPosition {
            frame_id: frame_id.0,
            x,
            y,
        })? {
            PlatformHostOutcome::Ran(PlatformHostReply::AbsolutePointerWarped(warped)) => {
                Ok(warped)
            }
            PlatformHostOutcome::NoHost => Ok(false),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match set_mouse_absolute_pixel_position request",
                )],
            )),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn platform_ns_resource(&mut self, name: String) -> Result<Option<String>, Flow> {
        match self.platform_host(PlatformHostRequest::NsGetResource { name })? {
            PlatformHostOutcome::Ran(PlatformHostReply::Resource(value)) => Ok(value),
            PlatformHostOutcome::NoHost => Ok(None),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_resource request",
                )],
            )),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn platform_set_ns_resource(
        &mut self,
        name: String,
        value: Option<String>,
    ) -> Result<(), Flow> {
        match self.platform_host(PlatformHostRequest::NsSetResource { name, value })? {
            PlatformHostOutcome::Ran(PlatformHostReply::Done) | PlatformHostOutcome::NoHost => {
                Ok(())
            }
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match set_ns_resource request",
                )],
            )),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn platform_ns_hide_application(
        &mut self,
        action: neomacs_display_protocol::NsApplicationHideAction,
    ) -> Result<(), Flow> {
        match self.platform_host(PlatformHostRequest::NsHideApplication(ns_hide_action_repr(
            action,
        )))? {
            PlatformHostOutcome::Ran(PlatformHostReply::Done) | PlatformHostOutcome::NoHost => {
                Ok(())
            }
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_hide_application request",
                )],
            )),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn platform_ns_read_file_name(
        &mut self,
        request: neomacs_display_protocol::NsFilePanelRequest,
    ) -> Result<Option<String>, Flow> {
        match self.platform_host(PlatformHostRequest::NsReadFileName(
            ns_file_panel_request_repr(request),
        ))? {
            PlatformHostOutcome::Ran(PlatformHostReply::FileName(path)) => Ok(path),
            PlatformHostOutcome::NoHost => Ok(None),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_read_file_name request",
                )],
            )),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn platform_ns_show_panel(
        &mut self,
        panel: neomacs_display_protocol::NsPanelKind,
    ) -> Result<(), Flow> {
        match self.platform_host(PlatformHostRequest::NsShowPanel(ns_panel_kind_repr(panel)))? {
            PlatformHostOutcome::Ran(PlatformHostReply::Done) | PlatformHostOutcome::NoHost => {
                Ok(())
            }
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_show_panel request",
                )],
            )),
        }
    }

    /// Let the user select a font; `None` when they cancel.
    #[cfg(target_os = "macos")]
    pub fn platform_ns_select_font(
        &mut self,
        font: neomacs_display_protocol::NsFontRequest,
    ) -> Result<Option<neomacs_display_protocol::NsFontChoice>, Flow> {
        let request = PlatformHostRequest::NsSelectFont(NsFontRequestRepr {
            family: font.family,
            size_bits: font.size.to_bits(),
            weight: font.weight,
            slant: font.slant,
            width: font.width,
        });
        match self.platform_host(request)? {
            PlatformHostOutcome::Ran(PlatformHostReply::SelectedFont(font)) => {
                Ok(font.map(ns_font_choice_from_repr))
            }
            PlatformHostOutcome::NoHost => Ok(None),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_select_font request",
                )],
            )),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn platform_ns_app_kit_version(&mut self) -> Result<Option<i64>, Flow> {
        match self.platform_host(PlatformHostRequest::NsAppKitVersion)? {
            PlatformHostOutcome::Ran(PlatformHostReply::AppKitVersion(version)) => Ok(version),
            PlatformHostOutcome::NoHost => Ok(None),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_app_kit_version request",
                )],
            )),
        }
    }
    /// Change the application's Dock icon. Does nothing without a display host.
    #[cfg(target_os = "macos")]
    pub fn platform_ns_dock(
        &mut self,
        request: neomacs_display_protocol::NsDockRequest,
    ) -> Result<(), Flow> {
        match self.platform_host(PlatformHostRequest::NsDock(ns_dock_request_repr(request)))? {
            PlatformHostOutcome::Ran(PlatformHostReply::Done) | PlatformHostOutcome::NoHost => {
                Ok(())
            }
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_dock request",
                )],
            )),
        }
    }

    /// Perform a service on the AppKit thread and wait for its result.
    #[cfg(target_os = "macos")]
    pub fn platform_ns_perform_service(
        &mut self,
        service: String,
        text: Option<String>,
    ) -> Result<neomacs_display_protocol::NsServiceResult, Flow> {
        use neomacs_display_protocol::NsServiceResult;
        match self.platform_host(PlatformHostRequest::NsPerformService { service, text })? {
            PlatformHostOutcome::Ran(PlatformHostReply::Service(result)) => Ok(match result {
                NsServiceResultRepr::Unavailable => NsServiceResult::Unavailable,
                NsServiceResultRepr::Text(text) => NsServiceResult::Text(text),
                NsServiceResultRepr::NoText => NsServiceResult::NoText,
            }),
            PlatformHostOutcome::NoHost => Ok(NsServiceResult::Unavailable),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_perform_service request",
                )],
            )),
        }
    }

    /// Run an AppleScript on the AppKit thread and wait for its result.
    #[cfg(target_os = "macos")]
    pub fn platform_ns_run_applescript(
        &mut self,
        source: String,
    ) -> Result<neomacs_display_protocol::NsAppleScriptValue, Flow> {
        match self.platform_host(PlatformHostRequest::NsRunAppleScript { source })? {
            PlatformHostOutcome::Ran(PlatformHostReply::AppleScript(value)) => {
                Ok(ns_applescript_value_from_repr(value))
            }
            PlatformHostOutcome::NoHost => Err(signal(
                "error",
                vec![Value::string(
                    neomacs_display_protocol::NS_APPLESCRIPT_ERROR,
                )],
            )),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match ns_run_applescript request",
                )],
            )),
        }
    }

    /// Top-level frames in stacking order, topmost first, or `None` when the
    /// active platform backend does not expose global top-level Z-order
    /// (e.g. Wayland). Returns `Some(Vec::new())` without a display host.
    pub fn platform_frame_stacking_order(
        &mut self,
    ) -> Result<Option<Vec<neovm_value::display_vocab::FrameId>>, Flow> {
        match self.platform_host(PlatformHostRequest::FrameStackingOrder)? {
            PlatformHostOutcome::Ran(PlatformHostReply::FrameStackingOrder(frames)) => Ok(frames
                .map(|ids| {
                    ids.into_iter()
                        .map(neovm_value::display_vocab::FrameId)
                        .collect()
                })),
            PlatformHostOutcome::NoHost => Ok(Some(Vec::new())),
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match frame_stacking_order request",
                )],
            )),
        }
    }

    /// Put FRAME's window directly above or below SIBLING's.
    pub fn platform_restack_frame(
        &mut self,
        frame: neovm_value::display_vocab::FrameId,
        sibling: neovm_value::display_vocab::FrameId,
        above: bool,
    ) -> Result<(), Flow> {
        match self.platform_host(PlatformHostRequest::RestackFrame {
            frame: frame.0,
            sibling: sibling.0,
            above,
        })? {
            PlatformHostOutcome::Ran(PlatformHostReply::Done) | PlatformHostOutcome::NoHost => {
                Ok(())
            }
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match restack_frame request",
                )],
            )),
        }
    }

    /// Move FRAME's window in front of the others.
    pub fn platform_raise_frame(
        &mut self,
        frame: neovm_value::display_vocab::FrameId,
        focus: bool,
    ) -> Result<(), Flow> {
        match self.platform_host(PlatformHostRequest::RaiseFrame {
            frame: frame.0,
            focus,
        })? {
            PlatformHostOutcome::Ran(PlatformHostReply::Done) | PlatformHostOutcome::NoHost => {
                Ok(())
            }
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match raise_frame request",
                )],
            )),
        }
    }

    /// Move FRAME's window behind the others.
    pub fn platform_lower_frame(
        &mut self,
        frame: neovm_value::display_vocab::FrameId,
    ) -> Result<(), Flow> {
        match self.platform_host(PlatformHostRequest::LowerFrame { frame: frame.0 })? {
            PlatformHostOutcome::Ran(PlatformHostReply::Done) | PlatformHostOutcome::NoHost => {
                Ok(())
            }
            PlatformHostOutcome::Ran(_) => Err(signal(
                "error",
                vec![Value::string(
                    "platform host reply did not match lower_frame request",
                )],
            )),
        }
    }
}
