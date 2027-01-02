//! Frame/display property builtins.
//!
//! Provides stub implementations for display and terminal query functions.
//! Since Neomacs is always a GUI application, most display queries return
//! sensible defaults for a modern graphical display.

use super::menu::{KeymapNames, MenuPane, MenuSurface};
use super::terminal::pure::{
    TERMINAL_ID, builtin_terminal_live_p, is_terminal_handle, make_alist, terminal_designator_p,
    terminal_handle_id, terminal_runtime_color_cells, terminal_runtime_supports_color,
};
use crate::window::DisplayFrameManagerExt;
use crate::window::geometry::{
    DisplayGeometryExt, FrameLogicalSpace, FramePoint, PixelPoint, PosnAnchor, PosnAnchorQuery,
    PosnCoordinate, TextAreaPx, WindowPx,
};
use crate::window::{FrameId, WindowId};
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::PopupMenuEntry;
use neovm_eval::emacs_core::eval::VariableView;
use neovm_eval::emacs_core::eval::{MenuPresentation, PopupMenuRequest, ToolkitMenu};
use neovm_value::display_vocab::WindowSystemKind;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
pub(crate) use neovm_value::error::{expect_args, expect_args_range, expect_max_args};
use neovm_value::intern::WellKnown;
use neovm_value::intern::intern;
use neovm_value::system_vocab::input::KeySequenceRecording;
use neovm_value::value::*;
use strum::{EnumString, IntoStaticStr};

pub(crate) mod desktop;
#[doc(hidden)]
pub use desktop::monitor_rect_in_display_pixels;
mod monitors;
#[doc(hidden)]
pub use monitors::builtin_neomacs_display_monitor_attributes_list;
pub(crate) use monitors::wayland_frame_monitor_scale;
mod mouse_position;
mod selection_step;
mod tooltip;
mod tty_menu;
mod x11_compat;
#[doc(hidden)]
pub use mouse_position::{MousePositionFunction, MousePositionUnits, mouse_position};
#[doc(hidden)]
pub use neovm_edit::emacs_core::edit_host::EditHost;
#[doc(hidden)]
pub use tooltip::{builtin_x_hide_tip_eval, builtin_x_show_tip_eval};

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

pub(crate) fn expect_symbol_key(value: &Value) -> Result<Value, Flow> {
    match value.kind() {
        ValueKind::Nil | ValueKind::T | ValueKind::Symbol(_) => Ok(*value),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *value],
        )),
    }
}

/// Route symbol-value reads through the full GNU lookup path so
/// LOCALIZED BLV / FORWARDED slot / specpdl let-binding state is
/// observed. See the extended comment on the identical helper in
/// `builtins/misc_eval.rs` (audit finding #3 in
/// `drafts/regex-search-audit.md`).
fn dynamic_or_global_symbol_value_fixed(
    eval: &neovm_eval::emacs_core::eval::Context,
    symbol: WellKnown,
) -> Option<Value> {
    eval.eval_symbol_by_id(symbol.id()).ok()
}

fn dynamic_or_global_symbol_value_in_state_fixed(
    vars: VariableView<'_>,
    symbol: WellKnown,
) -> Option<Value> {
    vars.value_without_buffer(
        neovm_value::symbol::BufferlessAccess::ProcessOrFrameGlobal,
        symbol.id(),
    )
}

fn display_string_text(value: &Value) -> Option<String> {
    // X display designators are ASCII protocol strings (e.g. ":0.0"); decode lossily.
    value
        .as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
}

fn global_window_system_symbol(eval: &neovm_eval::emacs_core::eval::Context) -> Option<Value> {
    dynamic_or_global_symbol_value_fixed(eval, WellKnown::InitialWindowSystem)
        .filter(|value| !value.is_nil())
        .or_else(|| dynamic_or_global_symbol_value_fixed(eval, WellKnown::WindowSystem))
}

fn global_window_system_symbol_in_state(
    vars: VariableView<'_>,
    _dynamic: &[neovm_value::value::OrderedRuntimeBindingMap],
) -> Option<Value> {
    dynamic_or_global_symbol_value_in_state_fixed(vars, WellKnown::InitialWindowSystem)
        .filter(|value| !value.is_nil())
        .or_else(|| dynamic_or_global_symbol_value_in_state_fixed(vars, WellKnown::WindowSystem))
}

fn selected_frame_window_system_symbol(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> Option<Value> {
    eval.frame_manager()
        .selected_frame()
        .and_then(|frame| frame.effective_window_system())
}

fn selected_frame_window_system_symbol_in_state(
    frames: &crate::window::FrameManager,
) -> Option<Value> {
    frames
        .selected_frame()
        .and_then(|frame| frame.effective_window_system())
}

pub(crate) fn live_frame_designator_p_in_state(
    frames: &crate::window::FrameManager,
    value: &Value,
) -> bool {
    match value.kind() {
        // No `Fixnum` arm -- an integer is not a frame; see `frame::builtin_framep`.
        ValueKind::Veclike(VecLikeType::Frame) => {
            frames.get(FrameId(value.as_frame_id().unwrap())).is_some()
        }
        _ => false,
    }
}

pub(crate) fn frame_window_system_symbol(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: Option<&Value>,
) -> Result<Option<Value>, Flow> {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    frame_window_system_symbol_in_state(frames, &mut buffers, frame)
}

fn frame_window_system_symbol_in_state(
    frames: &mut crate::window::FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    frame: Option<&Value>,
) -> Result<Option<Value>, Flow> {
    match super::window_cmds::resolve_any_frame_id_in_state(frames, buffers, frame)? {
        super::window_cmds::ResolvedFrame::Live(frame_id) => Ok(frames
            .get(frame_id)
            .and_then(|frame| frame.effective_window_system())),
        super::window_cmds::ResolvedFrame::Dead(tombstone) => Ok(tombstone.window_system_value()),
    }
}

fn invalid_get_device_terminal_error(value: &Value) -> Flow {
    signal(
        "error",
        vec![Value::string(format!(
            "Invalid argument {} in ‘get-device-terminal’",
            neovm_eval::emacs_core::print::print_value(value)
        ))],
    )
}

fn display_does_not_exist_error(display: &str) -> Flow {
    signal(
        "error",
        vec![Value::string(format!("Display {display} does not exist"))],
    )
}

fn format_get_device_terminal_arg_eval(
    eval: &neovm_eval::emacs_core::eval::Context,
    value: &Value,
) -> String {
    match value.as_window_id() {
        Some(window) => neovm_eval::emacs_core::print::format_window_handle_in_state(
            &eval.edit.buffers,
            &eval.frame_manager(),
            WindowId(window),
        ),
        None => neovm_eval::emacs_core::print::print_value(value),
    }
}

fn invalid_get_device_terminal_error_eval(
    eval: &neovm_eval::emacs_core::eval::Context,
    value: &Value,
) -> Flow {
    signal(
        "error",
        vec![Value::string(format!(
            "Invalid argument {} in ‘get-device-terminal’",
            format_get_device_terminal_arg_eval(eval, value)
        ))],
    )
}

fn terminal_not_x_display_error(value: &Value) -> Option<Flow> {
    terminal_handle_id(value).map(|tid| {
        signal(
            "error",
            vec![Value::string(format!("Terminal {tid} is not an X display"))],
        )
    })
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn expect_frame_designator(value: &Value) -> Result<(), Flow> {
    match value.kind() {
        ValueKind::Fixnum(id) if id >= 0 => Ok(()),
        ValueKind::Veclike(VecLikeType::Frame) => Ok(()),
        ValueKind::Nil => Ok(()),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *value],
        )),
    }
}

#[doc(hidden)]
pub fn expect_display_designator_in_state(
    frames: &crate::window::FrameManager,
    value: &Value,
) -> Result<(), Flow> {
    if value.is_nil()
        || terminal_designator_p(value)
        || live_frame_designator_p_in_state(frames, value)
    {
        return Ok(());
    }
    if value.is_string() {
        let display = display_string_text(value).expect("checked string");
        return Err(display_does_not_exist_error(&display));
    }
    Err(invalid_get_device_terminal_error(value))
}

#[doc(hidden)]
pub fn live_frame_designator_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    value: &Value,
) -> bool {
    live_frame_designator_p_in_state(&eval.frame_manager(), value)
}

fn expect_display_designator_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    value: &Value,
) -> Result<(), Flow> {
    if value.is_nil() || terminal_designator_p(value) || live_frame_designator_p(eval, value) {
        return Ok(());
    }
    if value.is_string() {
        let display = display_string_text(value).expect("checked string");
        return Err(display_does_not_exist_error(&display));
    }
    Err(invalid_get_device_terminal_error_eval(eval, value))
}

fn expect_optional_display_designator_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: &'static str,
    args: &[Value],
) -> Result<(), Flow> {
    expect_max_args(name, args, 1)?;
    if let Some(display) = args.first() {
        expect_display_designator_eval(eval, display)?;
    }
    Ok(())
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn frame_not_live_error_eval(_eval: &neovm_eval::emacs_core::eval::Context, value: &Value) -> Flow {
    let printable = match value.kind() {
        ValueKind::String => display_string_text(value).expect("checked string"),
        _ => format_get_device_terminal_arg_eval(_eval, value),
    };
    signal(
        "error",
        vec![Value::string(format!("{printable} is not a live frame"))],
    )
}

fn x_windows_not_initialized_error() -> Flow {
    signal(
        "error",
        vec![Value::string("X windows are not in use or not initialized")],
    )
}

fn x_window_system_frame_error() -> Flow {
    signal(
        "error",
        vec![Value::string("Window system frame should be used")],
    )
}

fn x_selection_unavailable_error() -> Flow {
    signal(
        "error",
        vec![Value::string("X selection unavailable for this frame")],
    )
}

fn x_display_open_error(display: &str) -> Flow {
    signal(
        "error",
        vec![Value::string(format!("Display {display} can’t be opened"))],
    )
}

fn x_display_query_first_arg_error(value: &Value) -> Flow {
    match value.kind() {
        ValueKind::Nil => x_windows_not_initialized_error(),
        ValueKind::String => {
            x_display_open_error(&display_string_text(value).expect("checked string"))
        }
        ValueKind::Veclike(VecLikeType::Frame) => x_window_system_frame_error(),
        _ => {
            if let Some(err) = terminal_not_x_display_error(value) {
                err
            } else {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("frame-live-p"), *value],
                )
            }
        }
    }
}

#[doc(hidden)]
pub fn window_system_not_initialized_error() -> Flow {
    signal(
        "error",
        vec![Value::string(
            "Window system is not in use or not initialized",
        )],
    )
}

pub fn gui_window_system_symbol() -> &'static str {
    WindowSystemKind::Neo.name()
}

/// The Lisp window-system symbol for a native graphical backend.
///
/// X11 presents GNU's `x` symbol; every other backend keeps Neomacs's own
/// `neo` symbol until its Lisp dispatch, selection, and GUI admission match
/// the GNU backend identity.
pub fn window_system_symbol_for_backend(
    backend: neomacs_display_protocol::GraphicalBackend,
) -> &'static str {
    backend
        .window_system_symbol()
        .unwrap_or_else(gui_window_system_symbol)
}

#[doc(hidden)]
pub fn gui_window_system_active_value(value: Value) -> bool {
    WindowSystemKind::from_symbol_value(&value)
        .is_some_and(WindowSystemKind::is_neomacs_gui_compatible)
}

fn active_window_system_symbol(eval: &neovm_eval::emacs_core::eval::Context) -> Option<Value> {
    selected_frame_window_system_symbol(eval).or_else(|| global_window_system_symbol(eval))
}

/// Whether the process started on a GUI window system (`initial-window-system`,
/// or `window-system` when that is unset) whose display terminal is not
/// registered yet.  GNU opens that display before Lisp runs; once Neomacs has
/// registered a window-system terminal, the terminal registry decides, so
/// deleting the last GUI terminal closes the startup connection too.
pub(crate) fn startup_display_awaits_its_terminal(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> bool {
    match super::terminal::pure::window_system_terminals() {
        super::terminal::pure::WindowSystemTerminals::NeverRegistered => {
            global_window_system_symbol(eval).is_some_and(gui_window_system_active_value)
        }
        super::terminal::pure::WindowSystemTerminals::Registered => false,
    }
}

/// Proof that the process holds a window-system display connection: GNU's
/// `check_window_system (NULL)` passed (`src/frame.c:134-142`).
///
/// GNU asks "is a window system usable" in two ways, and this type is only
/// the process-wide one, `window_system_available (NULL)` =
/// `display_available ()` (`src/frame.h:1495`, `src/frame.c:117`).  It does
/// not depend on the selected frame: a daemon serving a GUI frame and a
/// `-nw` client frame has a connection from either.  The per-frame question
/// (`check_window_system (f)`, `decode_window_system_frame`) is
/// `font::WindowSystemFrame`.
#[derive(Clone, Copy, Debug)]
pub struct DisplayConnection(());

impl DisplayConnection {
    /// GNU `check_window_system (NULL)`: the proof, or "Window system is not
    /// in use or not initialized".
    pub fn require(eval: &neovm_eval::emacs_core::eval::Context) -> Result<Self, Flow> {
        if Self::is_open(eval) {
            Ok(Self(()))
        } else {
            Err(window_system_not_initialized_error())
        }
    }

    /// GNU `window_system_available (NULL)`.
    ///
    /// Each of these implies an open connection, as it does in GNU: a live
    /// window-system terminal; a live window-system frame, whose display
    /// stays on `x_display_list` while the frame lives; and the startup window
    /// system, whose initial display GNU opens before Lisp runs, until a
    /// window-system terminal is registered.
    pub fn is_open(eval: &neovm_eval::emacs_core::eval::Context) -> bool {
        super::terminal::pure::has_graphical_display()
            || eval.frame_manager().frames().any(|frame| {
                frame
                    .effective_window_system()
                    .is_some_and(gui_window_system_active_value)
            })
            || startup_display_awaits_its_terminal(eval)
    }
}

#[doc(hidden)]
pub fn display_window_system_symbol_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    display: Option<&Value>,
) -> Result<Option<Value>, Flow> {
    match display {
        None => {
            Ok(selected_frame_window_system_symbol(eval)
                .or_else(|| global_window_system_symbol(eval)))
        }
        Some(d) if d.is_nil() => {
            Ok(selected_frame_window_system_symbol(eval)
                .or_else(|| global_window_system_symbol(eval)))
        }
        // GNU lisp/frame.el:1231-1239: framep-on-display's first conjunct is
        // terminal-live-p, which returns the terminal's TYPE symbol for a live
        // display terminal (src/terminal.c:443-480). A TTY terminal answers t
        // (not graphic); a GUI terminal answers its window-system symbol, so
        // the display-*-p predicates must see it.
        Some(d) if terminal_designator_p(d) => Ok(Some(builtin_terminal_live_p(
            eval,
            std::slice::from_ref(d),
        )?)),
        Some(d) if live_frame_designator_p(eval, d) => frame_window_system_symbol(eval, Some(d)),
        Some(d) if d.is_string() => {
            let display = display_string_text(d).expect("checked string");
            Err(display_does_not_exist_error(&display))
        }
        Some(other) => Err(invalid_get_device_terminal_error_eval(eval, other)),
    }
}

fn frame_window_system_symbol_read_only_in_state(
    frames: &crate::window::FrameManager,
    frame: Option<&Value>,
) -> Result<Option<Value>, Flow> {
    match frame {
        None => Ok(selected_frame_window_system_symbol_in_state(frames)),
        Some(v) if v.is_nil() => Ok(selected_frame_window_system_symbol_in_state(frames)),
        Some(v) => match v.kind() {
            // No `Fixnum` arm -- an integer is not a frame; see `frame::builtin_framep`.
            ValueKind::Veclike(VecLikeType::Frame) => Ok(frames
                .get(FrameId(v.as_frame_id().unwrap()))
                .and_then(|frame| frame.effective_window_system())),
            _ => Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("framep"), *v],
            )),
        },
    }
}

#[doc(hidden)]
pub fn display_window_system_symbol_in_state(
    frames: &crate::window::FrameManager,
    vars: VariableView<'_>,
    dynamic: &[neovm_value::value::OrderedRuntimeBindingMap],
    display: Option<&Value>,
) -> Result<Option<Value>, Flow> {
    match display {
        None => Ok(
            frame_window_system_symbol_read_only_in_state(frames, display)?
                .or_else(|| global_window_system_symbol_in_state(vars, dynamic)),
        ),
        Some(d) if d.is_nil() => Ok(frame_window_system_symbol_read_only_in_state(
            frames, display,
        )?
        .or_else(|| global_window_system_symbol_in_state(vars, dynamic))),
        Some(d) if terminal_designator_p(d) => Ok(None),
        Some(d) if live_frame_designator_p_in_state(frames, d) => {
            frame_window_system_symbol_read_only_in_state(frames, Some(d))
        }
        Some(d) if d.is_string() => {
            let display = display_string_text(d).expect("checked string");
            Err(display_does_not_exist_error(&display))
        }
        Some(other) => Err(invalid_get_device_terminal_error(other)),
    }
}

const GUI_X_DISPLAY_PLANES: i64 = 24;
#[cfg(not(windows))]
const GUI_X_DISPLAY_COLOR_CELLS: i64 = 16_777_216;
#[cfg(not(windows))]
const GUI_X_VISUAL_CLASS: &str = "true-color";

/// Validated graphical target for an X/NS display-query primitive
/// (`x-server-*`, `x-display-*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuiDisplayTarget {
    /// Selected frame / default graphical display (`nil` or omitted).
    Selected,
    /// Explicit live graphical frame.
    Frame(FrameId),
    /// Explicit live graphical terminal handle.
    Terminal(u64),
}

/// The X display name backing FRAME-ARG, when it is an X11-backed GUI frame
/// (strictly frame-only for frame-taking primitives like
/// `x-backspace-delete-keys-p` and `x-change-window-property`).
///
/// `None` for non-X frames (terminal frames, Wayland frames, macOS NS) and for
/// non-frame designators (including terminal handles), so callers fall through
/// to GNU-faithful argument checks.
fn gui_x_display_for_frame(eval: &Context, frame_arg: Option<&Value>) -> Option<String> {
    let target = match frame_arg {
        None => GuiDisplayTarget::Selected,
        Some(value) if value.is_nil() => GuiDisplayTarget::Selected,
        Some(value) if value.is_frame() => GuiDisplayTarget::Frame(FrameId(value.as_frame_id()?)),
        Some(_) => return None,
    };
    gui_x_display_for_target(eval, target)
}

fn gui_x_display_for_target(eval: &Context, target: GuiDisplayTarget) -> Option<String> {
    match target {
        GuiDisplayTarget::Selected => eval.frame_manager().selected_frame().and_then(|frame| {
            frame
                .display_identity()
                .x_display()
                .map(str::to_owned)
                .or_else(|| {
                    crate::emacs_core::terminal::pure::terminal_x_display(frame.terminal_id())
                })
        }),
        GuiDisplayTarget::Frame(id) => eval.frame_manager().get(id).and_then(|frame| {
            frame
                .display_identity()
                .x_display()
                .map(str::to_owned)
                .or_else(|| {
                    crate::emacs_core::terminal::pure::terminal_x_display(frame.terminal_id())
                })
        }),
        GuiDisplayTarget::Terminal(terminal_id) => {
            crate::emacs_core::terminal::pure::terminal_x_display(terminal_id).or_else(|| {
                eval.frame_manager()
                    .frame_list()
                    .into_iter()
                    .filter_map(|frame_id| eval.frame_manager().get(frame_id))
                    .filter(|frame| frame.terminal_id() == terminal_id)
                    .find_map(|frame| frame.display_identity().x_display())
                    .map(str::to_owned)
            })
        }
    }
}

/// Live root-relative origin of FRAME's native X11 window, in device pixels.
///
/// Neomacs never selects `StructureNotify` on its own frame window, so an
/// external `ConfigureWindow` (EXWM repositioning a workspace or floating
/// frame, or reparenting it into a floating container) is invisible to the
/// Lisp `left`/`top` parameters.  GNU reads the window-manager-updated native
/// edges instead; ask the server for the live position so `frame-edges`
/// answers what X actually has and `window-inside-absolute-pixel-edges` (which
/// EXWM uses to place managed clients) lands on the right monitor.
///
/// Returns `None` for child frames, non-X frames, or when the server query
/// fails, so callers fall back to the Lisp-derived origin.
pub(crate) fn gui_frame_native_root_position(
    eval: &mut Context,
    fid: FrameId,
) -> Result<Option<(f32, f32)>, Flow> {
    let Some(frame) = eval.frame_manager().get(fid) else {
        return Ok(None);
    };
    if frame.parent_frame.as_frame_id().is_some() {
        return Ok(None);
    }
    let Some(display) = frame.display_identity().x_display().map(str::to_owned) else {
        return Ok(None);
    };
    let Some((client_window_id, _outer_window_id)) =
        eval.native_x11_window_ids_where_hosted(fid)?
    else {
        return Ok(None);
    };
    // winit reports the client window id.  Its root position is the client
    // origin (including the WM reparent chain); `outer-edges` separately asks
    // for the container origin through `gui_frame_outer_root_position`.
    Ok(
        x11_compat::window_root_position(&display, client_window_id as u32)
            .ok()
            .map(|(x, y)| (x as f32, y as f32)),
    )
}

/// Live root-relative origin of the WM container for an X11 frame, used by
/// `outer-edges` so a decorated frame's outer box includes the reparenting
/// window manager's border/frame.  Returns `None` for child frames, non-X
/// frames, or a failed query.
pub(crate) fn gui_frame_outer_root_position(
    eval: &mut Context,
    fid: FrameId,
) -> Result<Option<(f32, f32)>, Flow> {
    let Some(frame) = eval.frame_manager().get(fid) else {
        return Ok(None);
    };
    if frame.parent_frame.as_frame_id().is_some() {
        return Ok(None);
    }
    let Some(display) = frame.display_identity().x_display().map(str::to_owned) else {
        return Ok(None);
    };
    let Some((client_window_id, outer_window_id)) = eval.native_x11_window_ids_where_hosted(fid)?
    else {
        return Ok(None);
    };
    let outer = x11_compat::outer_window_id(&display, outer_window_id as u32)
        .map(u64::from)
        .unwrap_or(client_window_id);
    Ok(x11_compat::window_root_position(&display, outer as u32)
        .ok()
        .map(|(x, y)| (x as f32, y as f32)))
}

/// Resolve the live outer-window-id for an X11 frame.  GNU's
/// `FRAME_OUTER_WINDOW` is the frame's own X window (or its parent frame's
/// window for a child frame), not the window-manager container; EXWM records
/// this id at creation and looks it up again at destruction.
pub(crate) fn gui_frame_outer_window_id(
    _eval: &Context,
    _fid: FrameId,
    outer_window_id: u64,
) -> u64 {
    outer_window_id
}

/// Signal a hard X connection/protocol failure in GNU's shape.
fn x11_signal(error: x11_compat::X11Error) -> Flow {
    signal("error", vec![Value::string(error.message())])
}

/// Resolve a display name string against already-open graphical terminals or
/// live GUI frames' immutable connection identity (`display_identity`),
/// matching the open-display scan in GNU `x_display_info_for_name`
/// (`src/xfns.c:7614`) and `w32_display_info_for_name` (`src/w32fns.c:7137`).
///
/// Deliberately ignores the user-writable `'display` frame parameter so
/// `(modify-frame-parameters nil '((display . ":404")))` cannot spoof an open
/// connection.
fn resolve_open_gui_display_name(
    eval: &neovm_eval::emacs_core::eval::Context,
    display_name: &str,
) -> Option<GuiDisplayTarget> {
    if let Some(terminal_id) =
        crate::emacs_core::terminal::pure::live_graphical_terminal_id_by_name(display_name)
    {
        return Some(GuiDisplayTarget::Terminal(terminal_id));
    }
    eval.frame_manager()
        .frames()
        .find(|frame| {
            frame
                .effective_window_system()
                .is_some_and(gui_window_system_active_value)
                && frame.display_identity().native_display() == Some(display_name)
        })
        .map(|frame| GuiDisplayTarget::Terminal(frame.terminal_id()))
}

fn resolve_gui_x_query_target_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: &'static str,
    args: &[Value],
) -> Result<Option<GuiDisplayTarget>, Flow> {
    expect_max_args(name, args, 1)?;
    // For X/NS display-query primitives, omitted/nil, live frames, live
    // graphical terminal handles, and already-open graphical display names
    // exercise the active-GUI path. Unknown display strings, fixnums, dead
    // handles, and TTY targets fall through to
    // `x_optional_display_query_error_eval` for GNU-faithful error shapes
    // (`Display X can't be opened`, `wrong-type-argument frame-live-p N`).
    let target = match args.first() {
        None => GuiDisplayTarget::Selected,
        Some(arg) if arg.is_nil() => GuiDisplayTarget::Selected,
        Some(arg) if live_frame_designator_p(eval, arg) => {
            GuiDisplayTarget::Frame(FrameId(arg.as_frame_id().expect("live frame")))
        }
        Some(arg) if terminal_designator_p(arg) => {
            let Some(terminal_id) =
                crate::emacs_core::terminal::pure::decode_terminal_id_eval(eval, arg)
            else {
                return Ok(None);
            };
            GuiDisplayTarget::Terminal(terminal_id)
        }
        Some(arg) if arg.is_string() => {
            let Some(display_name) = display_string_text(arg) else {
                return Ok(None);
            };
            return Ok(resolve_open_gui_display_name(eval, &display_name));
        }
        Some(_) => return Ok(None),
    };
    if !display_window_system_symbol_eval(eval, args.first())?
        .is_some_and(gui_window_system_active_value)
    {
        return Ok(None);
    }
    Ok(Some(target))
}

#[cfg(not(windows))]
fn gui_x_query_target_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: &'static str,
    args: &[Value],
) -> Result<bool, Flow> {
    Ok(resolve_gui_x_query_target_eval(eval, name, args)?.is_some())
}

fn expect_optional_window_system_frame_arg(value: &Value) -> Result<(), Flow> {
    if value.is_nil() || value.is_frame() {
        Ok(())
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *value],
        ))
    }
}

fn parse_geometry_unsigned(bytes: &[u8], index: &mut usize) -> Option<i64> {
    let start = *index;
    while *index < bytes.len() && bytes[*index].is_ascii_digit() {
        *index += 1;
    }
    if *index == start {
        return None;
    }
    std::str::from_utf8(&bytes[start..*index])
        .ok()?
        .parse::<i64>()
        .ok()
}

fn parse_geometry_signed_offset(bytes: &[u8], index: &mut usize) -> Option<i64> {
    if *index >= bytes.len() {
        return None;
    }
    let sign = match bytes[*index] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    *index += 1;
    Some(sign * parse_geometry_unsigned(bytes, index)?)
}

fn parse_x_geometry(spec: &str) -> Option<Value> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }

    let bytes = spec.as_bytes();
    let mut index = 0usize;
    if bytes[index] == b'=' {
        index += 1;
        if index >= bytes.len() {
            return None;
        }
    }

    let mut width = None;
    let mut height = None;
    let mut left = None;
    let mut top = None;

    let geometry_start = index;
    if let Some(parsed_width) = parse_geometry_unsigned(bytes, &mut index) {
        if index < bytes.len() && bytes[index] == b'x' {
            index += 1;
            let parsed_height = parse_geometry_unsigned(bytes, &mut index)?;
            width = Some(parsed_width);
            height = Some(parsed_height);
        } else {
            index = geometry_start;
        }
    } else if index < bytes.len() && bytes[index] == b'x' {
        return None;
    }

    if index < bytes.len() {
        let parsed_left = parse_geometry_signed_offset(bytes, &mut index)?;
        left = Some(parsed_left);
        if index < bytes.len() {
            let parsed_top = parse_geometry_signed_offset(bytes, &mut index)?;
            top = Some(parsed_top);
        }
    }

    if index != bytes.len() {
        return None;
    }

    if width.is_none() && height.is_none() && left.is_none() && top.is_none() {
        return None;
    }

    let mut pairs = Vec::new();
    if let Some(h) = height {
        pairs.push(Value::cons(Value::symbol("height"), Value::fixnum(h)));
    }
    if let Some(w) = width {
        pairs.push(Value::cons(Value::symbol("width"), Value::fixnum(w)));
    }
    if let Some(y) = top {
        pairs.push(Value::cons(Value::symbol("top"), Value::fixnum(y)));
    }
    if let Some(x) = left {
        pairs.push(Value::cons(Value::symbol("left"), Value::fixnum(x)));
    }
    Some(Value::list(pairs))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn display_optional_capability_p_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: &'static str,
    args: &[Value],
) -> EvalResult {
    expect_max_args(name, args, 1)?;
    match args.first() {
        None => Ok(Value::NIL),
        Some(v) if v.is_nil() => Ok(Value::NIL),
        Some(display) if is_terminal_handle(display) => Ok(Value::NIL),
        Some(display) if live_frame_designator_p(eval, display) => Ok(Value::NIL),
        Some(v) if v.is_string() => {
            let display = display_string_text(v).expect("checked string");
            Err(signal(
                "error",
                vec![Value::string(format!("Display {display} does not exist"))],
            ))
        }
        Some(other) => Err(invalid_get_device_terminal_error_eval(eval, other)),
    }
}

fn x_optional_display_query_error(name: &'static str, args: &[Value]) -> EvalResult {
    expect_max_args(name, args, 1)?;
    match args.first() {
        None => Err(x_windows_not_initialized_error()),
        Some(v) if v.is_nil() => Err(x_windows_not_initialized_error()),
        Some(display) if is_terminal_handle(display) => {
            if let Some(err) = terminal_not_x_display_error(display) {
                Err(err)
            } else {
                Err(invalid_get_device_terminal_error(display))
            }
        }
        Some(v) if v.is_string() => {
            let display = display_string_text(v).expect("checked string");
            Err(signal(
                "error",
                vec![Value::string(format!("Display {display} can’t be opened"))],
            ))
        }
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *other],
        )),
    }
}

fn x_optional_display_query_error_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: &'static str,
    args: &[Value],
) -> EvalResult {
    expect_max_args(name, args, 1)?;
    if let Some(display) = args.first()
        && live_frame_designator_p(eval, display)
    {
        return Err(x_window_system_frame_error());
    }
    x_optional_display_query_error(name, args)
}

// ---------------------------------------------------------------------------
// Display query builtins
// ---------------------------------------------------------------------------

/// Context-aware variant of `display-graphic-p`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn builtin_display_graphic_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-graphic-p", &args)?;
    // GNU lisp/frame.el:2735-2743: display-graphic-p answers
    //   (not (null (memq (framep-on-display DISPLAY)
    //                    '(x w32 ns pgtk haiku android))))
    // and nil/omitted DISPLAY means the selected frame's terminal
    // (lisp/frame.el:1231-1239). The selected frame's OUTPUT METHOD decides;
    // the deprecated `window-system` variable and the Lisp `window-system`
    // frame parameter never do. `pc is deliberately absent from GNU's list;
    // `neo is this runtime's GUI identity and is graphic.
    let window_system = if args.first().is_none_or(|value| value.is_nil()) {
        let frames = eval.frame_manager();
        match frames.selected_frame() {
            Some(frame) => frame.effective_window_system(),
            // A cached GUI bootstrap has no frame yet (a state GNU cannot be
            // in), so report the window system the runtime was built for.
            None => dynamic_or_global_symbol_value_fixed(eval, WellKnown::InitialWindowSystem)
                .filter(|value| !value.is_nil())
                .or_else(|| dynamic_or_global_symbol_value_fixed(eval, WellKnown::WindowSystem))
                .filter(|value| !value.is_nil()),
        }
    } else {
        display_window_system_symbol_eval(eval, args.first())?
    };
    Ok(Value::bool_val(
        window_system
            .and_then(|value| WindowSystemKind::from_symbol_value(&value))
            .is_some_and(|kind| !matches!(kind, WindowSystemKind::Pc)),
    ))
}

/// Context-aware variant of `display-grayscale-p`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_grayscale_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    display_optional_capability_p_eval(eval, "display-grayscale-p", &args)
}

/// Context-aware variant of `display-mouse-p`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_mouse_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    display_optional_capability_p_eval(eval, "display-mouse-p", &args)
}

/// Context-aware variant of `display-popup-menus-p`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_popup_menus_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    display_optional_capability_p_eval(eval, "display-popup-menus-p", &args)
}

/// Context-aware variant of `display-symbol-keys-p`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_symbol_keys_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    display_optional_capability_p_eval(eval, "display-symbol-keys-p", &args)
}

/// Context-aware variant of `display-pixel-width`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_pixel_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-pixel-width", &args)?;
    Ok(Value::fixnum(80))
}

/// Context-aware variant of `display-pixel-height`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_pixel_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-pixel-height", &args)?;
    Ok(Value::fixnum(25))
}

/// Context-aware variant of `display-mm-width`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_mm_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-mm-width", &args)?;
    Ok(Value::NIL)
}

/// Context-aware variant of `display-mm-height`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_mm_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-mm-height", &args)?;
    Ok(Value::NIL)
}

/// Context-aware variant of `display-screens`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_screens(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-screens", &args)?;
    Ok(Value::fixnum(1))
}

// `display-color-cells' is GONE, with the seventeen of DIVERGENCES.md 154 it
// was held back from.  GNU has no `DEFUN ("display-color-cells"' anywhere in
// `src/': the name is `lisp/frame.el:2966', and its body dispatches on
// `framep-on-display' to `x-display-color-cells' (src/xfns.c:5714) or
// `tty-display-color-cells' (src/term.c:2226) -- both of which are real
// DEFUNs and both of which stay registered here.
//
// It was the eighteenth name and the one 154 could not delete, because our
// `(load "faces")' reached it while GNU's cannot: GNU's `loadup.el' loads
// `faces' at :160 and `frame' at :255, so the name is void for ninety-five
// files and GNU still bootstraps.  The caller was `show-paren-match's
// `((background dark) (min-colors 4))' clause (lisp/faces.el:3161), whose
// FIRST conjunct matched only because Rust seeded a `background-mode' frame
// parameter that GNU's `make_initial_frame' (src/frame.c:1423) does not set.
// That seeding is gone (DIVERGENCES.md 157), so the clause now fails on its
// first conjunct exactly as it does in GNU and the walk never reaches
// `min-colors'.

/// Context-aware variant of `display-planes`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn builtin_display_planes(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-planes", &args)?;
    if display_window_system_symbol_eval(eval, args.first())?
        .is_some_and(gui_window_system_active_value)
    {
        Ok(Value::fixnum(24))
    } else if terminal_runtime_supports_color() {
        Ok(Value::fixnum(
            if terminal_runtime_color_cells() >= 16777216 {
                24
            } else {
                8
            },
        ))
    } else {
        Ok(Value::fixnum(3))
    }
}

/// Context-aware variant of `display-visual-class`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn builtin_display_visual_class(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-visual-class", &args)?;
    if display_window_system_symbol_eval(eval, args.first())?
        .is_some_and(gui_window_system_active_value)
    {
        Ok(Value::symbol("true-color"))
    } else if terminal_runtime_supports_color() {
        Ok(Value::symbol("color"))
    } else {
        Ok(Value::symbol("static-gray"))
    }
}

/// Context-aware variant of `display-backing-store`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_backing_store(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-backing-store", &args)?;
    Ok(Value::symbol("not-useful"))
}

/// Context-aware variant of `display-save-under`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_save_under(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-save-under", &args)?;
    Ok(Value::symbol("not-useful"))
}

/// Context-aware variant of `display-selections-p`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_selections_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-selections-p", &args)?;
    let window_system = display_window_system_symbol_eval(eval, args.first())?;
    Ok(Value::bool_val(
        window_system
            .and_then(|value| WindowSystemKind::from_symbol_value(&value))
            .is_some_and(WindowSystemKind::supports_selections),
    ))
}

/// Context-aware variant of `window-system`.
#[doc(hidden)]
pub fn builtin_window_system(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-system", &args, 1)?;
    let window_system = if args.first().is_none_or(|v| v.is_nil()) {
        // GNU 31.1 src/frame.c:415-436 decides from the frame alone: the
        // selected frame's output method (Fframep) is the answer, a termcap
        // frame answers nil, and the deprecated window-system variable is
        // never consulted. Only a genuinely empty frame manager -- the
        // cached GUI bootstrap state, which GNU cannot be in -- reports the
        // window system the runtime was built for. Gating on the selected
        // frame, not on the frame's value, keeps a selected termcap frame
        // from picking up the variable.
        let has_selected_frame = eval.frame_manager().selected_frame().is_some();
        if has_selected_frame {
            selected_frame_window_system_symbol_in_state(&eval.frame_manager())
        } else {
            dynamic_or_global_symbol_value_in_state_fixed(eval.variables(), WellKnown::WindowSystem)
        }
    } else {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        frame_window_system_symbol_in_state(frames, &mut buffers, args.first())?
    };
    Ok(window_system.unwrap_or(Value::NIL))
}

/// Context-aware variant of `frame-edges`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_frame_edges(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("frame-edges", &args, 0, 2)?;
    if let Some(frame) = args.first()
        && !frame.is_nil()
        && !live_frame_designator_p(eval, frame)
    {
        return Err(frame_not_live_error_eval(eval, frame));
    }
    Ok(Value::list(vec![
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(80),
        Value::fixnum(25),
    ]))
}

/// GNU `tty_supports_face_attributes_p` (src/xfaces.c): can THIS terminal render
/// the requested attributes, as a visible difference from the default face?
///
/// GNU's structure, kept arm for arm:
///
/// * attributes a terminal has no notion of (`:family`, `:foundry`, `:stipple`,
///   `:height`, `:width`, `:overline`, `:box`) make the answer false outright;
/// * an attribute equal to the default face's is not a difference, so false;
/// * everything else turns into a capability to test, and the terminal's
///   terminfo record answers it (`tty_capable_p`).
///
/// GNU deliberately reports `:slant` unsupported when the terminal has no
/// `sitm` even though `turn_on_face` fakes it with `dim`, "because the faked
/// result is too different from what the face specifies" — so the renderer's
/// fallback does NOT make the attribute supported. Both read the same record.
fn tty_supports_face_attributes_p(
    default_face: &crate::face::Face,
    requested: &crate::face::Face,
) -> bool {
    use neomacs_display_protocol::tty_capabilities::TtyCapability;

    // Attributes a tty cannot express at all.
    if requested.family.is_some()
        || requested.foundry.is_some()
        || requested.stipple.is_some()
        || requested.height.is_some()
        || requested.width.is_some()
        || requested.overline.is_some()
        || !matches!(
            requested.box_border,
            crate::face::FaceDecoration::Unspecified
        )
    {
        return false;
    }

    let capabilities = super::terminal::pure::terminal_runtime_attribute_capabilities();
    let mut tested = Vec::new();

    // Weight: heavier than normal needs bold, lighter needs dim, and a weight
    // matching the default is no difference. GNU compares against 100 in its own
    // 0..210 scale, whose `normal' is `FontWeight::NORMAL`.
    if let Some(weight) = requested.weight {
        let normal = crate::face::FontWeight::NORMAL.gnu_numeric();
        let default_weight = default_face
            .weight
            .unwrap_or(crate::face::FontWeight::NORMAL)
            .gnu_numeric();
        let weight = weight.gnu_numeric();
        if weight > normal {
            if default_weight > normal {
                return false;
            }
            tested.push(TtyCapability::Bold);
        } else if weight < normal {
            if default_weight < normal {
                return false;
            }
            tested.push(TtyCapability::Dim);
        } else if default_weight == normal {
            return false;
        }
    }

    // Slant: anything other than roman, and different from the default.
    if let Some(slant) = requested.slant {
        let default_slant = default_face
            .slant
            .unwrap_or(crate::face::FontSlant::Normal)
            .gnu_numeric();
        if slant.gnu_numeric() == crate::face::FontSlant::Normal.gnu_numeric()
            || slant.gnu_numeric() == default_slant
        {
            return false;
        }
        tested.push(TtyCapability::Italic);
    }

    // Underline: a style other than a plain line needs the parameterized
    // `Smulx`; a plain underline needs `us`. Either way it must differ from the
    // default face.
    match &requested.underline {
        crate::face::FaceDecoration::Unspecified => {}
        crate::face::FaceDecoration::Disabled => {
            if matches!(
                default_face.underline,
                crate::face::FaceDecoration::Disabled | crate::face::FaceDecoration::Unspecified
            ) {
                return false;
            }
            tested.push(TtyCapability::Underline);
        }
        crate::face::FaceDecoration::Enabled(underline) => {
            if let Some(default_underline) = default_face.underline.enabled()
                && default_underline.style == underline.style
            {
                return false;
            }
            if underline.style == crate::face::UnderlineStyle::Line {
                tested.push(TtyCapability::Underline);
            } else {
                tested.push(TtyCapability::UnderlineStyled);
            }
        }
    }

    if let Some(inverse) = requested.inverse_video {
        if Some(inverse) == default_face.inverse_video {
            return false;
        }
        tested.push(TtyCapability::Inverse);
    }

    if let Some(strike_through) = requested.strike_through {
        if Some(strike_through) == default_face.strike_through {
            return false;
        }
        tested.push(TtyCapability::StrikeThrough);
    }

    // Colors: GNU checks that a requested color both differs from the default
    // face's and survives the terminal's palette closely enough
    // (`TTY_SAME_COLOR_THRESHOLD`). A color equal to the default is no
    // difference.
    if let Some(foreground) = requested.foreground
        && Some(foreground) == default_face.foreground
    {
        return false;
    }
    if let Some(background) = requested.background
        && Some(background) == default_face.background
    {
        return false;
    }
    let requests_color = requested.foreground.is_some() || requested.background.is_some();
    if requests_color && !capabilities.supports_color() {
        return false;
    }

    if tested.is_empty() {
        // Nothing testable was requested: a color-only request is supported when
        // the terminal has colors, and an empty request is not a difference.
        return requests_color;
    }
    tested
        .into_iter()
        .all(|capability| capabilities.supports(capability))
}

/// The renderer whose face capabilities a frame exposes to Lisp.
///
/// GNU dispatches `display-supports-face-attributes-p` from the frame type
/// (`is_tty_frame`), not from the presence of integration machinery.  The
/// live text frontend has a [`super::display_host::DisplayHost`] for popup
/// interaction, but that does not make its frame a window-system frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameFaceBackend {
    TextTerminal,
    WindowSystem,
}

impl FrameFaceBackend {
    fn for_frame(frame: &crate::window::Frame) -> Self {
        match frame.effective_window_system() {
            Some(_) => Self::WindowSystem,
            None => Self::TextTerminal,
        }
    }
}

/// The non-font portion of one GUI face-support query.
///
/// GNU rejects the whole query when any explicitly requested graphical
/// attribute equals the default face.  Otherwise every enabled feature must
/// be representable by the concrete display host.  The enum makes those three
/// states explicit instead of collapsing them into an early-return boolean.
enum GraphicalFaceRequest {
    None,
    SameAsDefault,
    Different {
        required: smallvec::SmallVec<[super::display_host::GraphicalFaceAttribute; 4]>,
    },
}

impl GraphicalFaceRequest {
    fn from_faces(default: &crate::face::Face, requested: &crate::face::Face) -> Self {
        use super::display_host::GraphicalFaceAttribute;
        use crate::face::FaceDecoration;

        let mut any = false;
        let mut same_as_default = false;
        let mut required = smallvec::SmallVec::new();

        macro_rules! requested_value {
            ($field:ident, $capability:expr) => {
                if let Some(value) = requested.$field.as_ref() {
                    any = true;
                    same_as_default |= default.$field.as_ref() == Some(value);
                    required.push($capability);
                }
            };
        }

        requested_value!(foreground, GraphicalFaceAttribute::Foreground);
        requested_value!(background, GraphicalFaceAttribute::Background);
        requested_value!(
            distant_foreground,
            GraphicalFaceAttribute::DistantForeground
        );
        requested_value!(stipple, GraphicalFaceAttribute::Stipple);

        match &requested.underline {
            FaceDecoration::Unspecified => {}
            FaceDecoration::Disabled => {
                any = true;
                same_as_default |= default.underline.enabled().is_none();
            }
            FaceDecoration::Enabled(underline) => {
                any = true;
                same_as_default |= default.underline.enabled() == Some(underline);
                let style = match underline.style {
                    crate::face::UnderlineStyle::Line => {
                        neomacs_display_protocol::UnderlineStyle::Line
                    }
                    crate::face::UnderlineStyle::DoubleLine => {
                        neomacs_display_protocol::UnderlineStyle::Double
                    }
                    crate::face::UnderlineStyle::Wave => {
                        neomacs_display_protocol::UnderlineStyle::Wave
                    }
                    crate::face::UnderlineStyle::Dots => {
                        neomacs_display_protocol::UnderlineStyle::Dotted
                    }
                    crate::face::UnderlineStyle::Dashes => {
                        neomacs_display_protocol::UnderlineStyle::Dashed
                    }
                };
                required.push(GraphicalFaceAttribute::Underline(style));
            }
        }

        if let Some(enabled) = requested.overline {
            any = true;
            same_as_default |= enabled == default.overline.unwrap_or(false)
                && (!enabled || requested.overline_color == default.overline_color);
            if enabled {
                required.push(GraphicalFaceAttribute::Overline);
            }
        }
        if let Some(enabled) = requested.strike_through {
            any = true;
            same_as_default |= enabled == default.strike_through.unwrap_or(false)
                && (!enabled || requested.strike_through_color == default.strike_through_color);
            if enabled {
                required.push(GraphicalFaceAttribute::StrikeThrough);
            }
        }

        match &requested.box_border {
            FaceDecoration::Unspecified => {}
            FaceDecoration::Disabled => {
                any = true;
                same_as_default |= default.box_border.enabled().is_none();
            }
            FaceDecoration::Enabled(border) => {
                any = true;
                same_as_default |= default.box_border.enabled() == Some(border);
                required.push(GraphicalFaceAttribute::Box);
            }
        }

        macro_rules! requested_boolean {
            ($field:ident, $capability:expr) => {
                if let Some(enabled) = requested.$field {
                    any = true;
                    same_as_default |= enabled == default.$field.unwrap_or(false);
                    if enabled {
                        required.push($capability);
                    }
                }
            };
        }

        requested_boolean!(inverse_video, GraphicalFaceAttribute::InverseVideo);
        requested_boolean!(extend, GraphicalFaceAttribute::Extend);

        if same_as_default {
            Self::SameAsDefault
        } else if any {
            Self::Different { required }
        } else {
            Self::None
        }
    }

    /// Whether the renderer supports the request, asked where the display
    /// host is (main directly, a hosted Green worker over the font hop,
    /// S3b.1 class 1b-vi). A quit during the hop is the `Err`.
    fn supported_where_hosted(
        &self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
    ) -> Result<bool, Flow> {
        use neovm_eval::emacs_core::eval::font_host::{
            FontHostReply, FontHostRequest, graphical_face_attribute_repr,
        };
        match self {
            Self::None => Ok(true),
            Self::SameAsDefault => Ok(false),
            Self::Different { required } => Ok(matches!(
                eval.font_host_reply(FontHostRequest::SupportsFaceAttributes(
                    required
                        .iter()
                        .copied()
                        .map(graphical_face_attribute_repr)
                        .collect(),
                ))?,
                Some(FontHostReply::Supported(true))
            )),
        }
    }

    fn was_requested(&self) -> bool {
        matches!(self, Self::Different { .. })
    }
}

/// Typed resolution of the optional `DISPLAY` argument to
/// `display-supports-face-attributes-p` (`src/xfaces.c:5748-5766`).
enum FaceSupportDisplayTarget {
    SelectedFrame,
    LiveFrame(FrameId),
    DeadFrame(Value),
    DisplayName(Value),
}

impl FaceSupportDisplayTarget {
    fn from_arg(eval: &neovm_eval::emacs_core::eval::Context, arg: Option<&Value>) -> Self {
        match arg {
            None => Self::SelectedFrame,
            Some(display) if display.is_nil() => Self::SelectedFrame,
            Some(display) if display.is_frame() => match display
                .as_frame_id()
                .map(FrameId)
                .filter(|id| eval.frame_manager().get(*id).is_some())
            {
                Some(id) => Self::LiveFrame(id),
                None => Self::DeadFrame(*display),
            },
            Some(display) => Self::DisplayName(*display),
        }
    }

    fn resolve(
        self,
        eval: &neovm_eval::emacs_core::eval::Context,
    ) -> Result<Option<FrameId>, Flow> {
        match self {
            Self::SelectedFrame => Ok(eval.frame_manager().selected_frame().map(|frame| frame.id)),
            Self::LiveFrame(id) => Ok(Some(id)),
            Self::DeadFrame(display) => Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), display],
            )),
            Self::DisplayName(display) => {
                use crate::window::DisplayFrameExt;
                Ok(eval.frame_manager().frame_list().into_iter().find(|id| {
                    eval.frame_manager()
                        .get(*id)
                        .and_then(|frame| frame.parameter("display"))
                        .is_some_and(|param| neovm_value::value::equal_value(&param, &display, 0))
                }))
            }
        }
    }
}

/// Context-aware variant of `display-supports-face-attributes-p`.
///
/// Emacs accepts broad argument shapes here in batch mode and still returns
/// nil as long as arity is valid.
#[doc(hidden)]
pub fn builtin_display_supports_face_attributes_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("display-supports-face-attributes-p", args, 1, 2)?;
    if eval
        .builtin_var_value_by_name("noninteractive")
        .is_some_and(|v| !v.is_nil())
    {
        // GNU `Fdisplay_supports_face_attributes_p` (`src/xfaces.c:5742-5746`):
        // return nil immediately in batch mode before resolving frames or
        // evaluating `merge_face_ref` (including `:height` callbacks).
        return Ok(Value::NIL);
    }

    let Some(frame_id) = FaceSupportDisplayTarget::from_arg(eval, args.get(1)).resolve(eval)?
    else {
        return Ok(Value::NIL);
    };
    let Some(backend) = eval
        .frame_manager()
        .get(frame_id)
        .map(FrameFaceBackend::for_frame)
    else {
        return Ok(Value::NIL);
    };

    // GNU merges `attributes` through `merge_face_ref` (src/xfaces.c:5770) so
    // any face-ref shape works — flat plists `'(:box t)`, nested lists of
    // face-refs `'((:box t))` (as `face-spec-set-match-display` passes for
    // `(supports (:box t))`), named face symbols `'bold`, `:inherit`, and
    // legacy `(foreground-color . "...")` conses.
    let requested_lface = crate::emacs_core::xfaces::face_ref::merge_face_ref_for_frame(
        eval,
        Some(frame_id),
        args[0],
    )?;
    let default_face = eval.face_table().resolve("default");
    let platform_colors = eval.live_platform_colors_arc();
    let requested_attributes = requested_lface.to_runtime_face(
        "anonymous",
        crate::emacs_core::xfaces::FaceColorResolver::Standard(&platform_colors),
    );
    let requested_face = default_face.merge(&requested_attributes);
    let graphical_request = GraphicalFaceRequest::from_faces(&default_face, &requested_attributes);
    match backend {
        FrameFaceBackend::TextTerminal => {
            return Ok(Value::bool_val(tty_supports_face_attributes_p(
                &default_face,
                &requested_attributes,
            )));
        }
        FrameFaceBackend::WindowSystem => {
            if !eval.has_frame_host_route() {
                return Ok(Value::NIL);
            }
        }
    }

    // The faces' Values (from the face table and FACE's plist) are read
    // after the capability query and the first font opening, which hop on
    // a worker (S3b.1 hop-roots).
    let mut face_roots = Vec::new();
    neovm_value::gc_trace::GcTrace::trace_roots(&default_face, &mut face_roots);
    neovm_value::gc_trace::GcTrace::trace_roots(&requested_face, &mut face_roots);
    let opened = eval.routed_host_hop(face_roots.as_slice(), |eval| {
        if !graphical_request.supported_where_hosted(eval)? {
            return Ok(None);
        }

        let font_attribute = requested_attributes.family.is_some()
            || requested_attributes.foundry.is_some()
            || requested_attributes.height.is_some()
            || requested_attributes.weight.is_some()
            || requested_attributes.slant.is_some()
            || requested_attributes.width.is_some();
        if !font_attribute {
            return Ok(Some(None));
        }

        // A host refusal is "no font", as the direct calls' `.ok()` were.
        let default_font = super::font::frame_font_for_request(
            eval,
            frame_id,
            super::display_host::FrameFontRequest::from_face(default_face),
        )?
        .ok()
        .flatten();
        let requested_font = super::font::frame_font_for_request(
            eval,
            frame_id,
            super::display_host::FrameFontRequest::from_face(requested_face),
        )?
        .ok()
        .flatten();
        Ok(Some(Some((default_font, requested_font))))
    })?;
    let (default_font, requested_font) = match opened {
        None => return Ok(Value::NIL),
        Some(None) => return Ok(Value::bool_val(graphical_request.was_requested())),
        Some(Some(fonts)) => fonts,
    };
    let supported = match (default_font, requested_font) {
        // Native materialization may allocate a fresh `ResolvedFontId` for each
        // request even when both requests opened the same exact font. GNU
        // compares the realized selection, not transient host handles.
        (Some(default), Some(requested)) if !default.same_face_selection_as(&requested) => {
            requested_attributes
                .slant
                .is_none_or(|slant| requested.font.slant.is_italic() == slant.is_italic())
                && requested_attributes
                    .weight
                    .is_none_or(|weight| requested.font.weight() == weight)
                && requested_attributes
                    .width
                    .is_none_or(|width| requested.font.width() == width)
        }
        _ => false,
    };
    Ok(Value::bool_val(supported))
}

// ---------------------------------------------------------------------------
// X display builtins (compatibility stubs)
// ---------------------------------------------------------------------------

/// Return the list of display names that Emacs has connections to.
///
/// GNU `Fx_display_list` (xfns.c:7692) walks the open-connection chain; the
/// live window-system terminals are Neo's connection registry, so the answer
/// is their names. Nil in batch and TTY sessions (no display connection), and
/// never derived from frames or the DISPLAY variable — a connection outlives
/// its last frame.
#[doc(hidden)]
pub fn builtin_x_display_list(args: &[Value]) -> EvalResult {
    expect_max_args("x-display-list", &args, 0)?;
    Ok(Value::list(
        super::terminal::pure::graphical_display_names()
            .into_iter()
            .map(Value::string)
            .collect(),
    ))
}

/// (x-frame-edges &optional FRAME TYPE) -> GNU's edge list for a live frame.
///
/// GNU's `Fx_frame_edges` is `frame_geometry (frame, TYPE)` with the edges
/// attribute (src/xfns.c:7008-7027), the same builder `x-frame-geometry`
/// uses; `frame_geometry` starts with `decode_live_frame (frame)`
/// (src/xfns.c:6783), so a dead frame signals `wrong-type-argument
/// frame-live-p` instead of answering nil.  Neomacs answers from the shared
/// GUI edges builder it also exposes as `neomacs-frame-edges`, and a frame
/// without a window system (or an initial frame) has no rectangle to report
/// and keeps GNU's nil answer.
#[doc(hidden)]
pub fn builtin_x_frame_edges(ctx: &mut Context, args: &[Value]) -> EvalResult {
    expect_max_args("x-frame-edges", &args, 2)?;
    crate::emacs_core::window_cmds::gui_frame_edges_value(ctx, args.first(), args.get(1))
}

/// (x-frame-geometry &optional FRAME) -> GNU's `frame-geometry` alist.
///
/// GNU's `frame-geometry` dispatches to this function on an X frame
/// (lisp/frame.el:2164-2214) and `Fx_frame_geometry` returns the same
/// `frame_geometry` value (src/xfns.c:7006-7008).  Neomacs reports the
/// geometry for a window-system frame and nil when the frame has none, the
/// same answer `neomacs-frame-geometry` gives through `frame-geometry`.
/// GNU's `frame_geometry` starts with `decode_live_frame (frame)`
/// (src/xfns.c:6783), so a frame value that is not live signals
/// `wrong-type-argument frame-live-p` through the shared validation.
#[doc(hidden)]
pub fn builtin_x_frame_geometry(ctx: &mut Context, args: &[Value]) -> EvalResult {
    expect_max_args("x-frame-geometry", &args, 1)?;
    neovm_eval::emacs_core::builtins::neomacs_frame_geometry_value(ctx, args.first())
}

/// (x-frame-list-z-order &optional DISPLAY) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_frame_list_z_order(args: &[Value]) -> EvalResult {
    expect_max_args("x-frame-list-z-order", &args, 1)?;
    match args.first() {
        None => Err(x_windows_not_initialized_error()),
        Some(display) => Err(x_display_query_first_arg_error(display)),
    }
}

/// Context-aware `(x-frame-list-z-order &optional TERMINAL)` (GNU
/// `Fx_frame_list_z_order`, `src/xfns.c:7120-7143`).
#[doc(hidden)]
pub fn builtin_x_frame_list_z_order_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if let Some(target) = resolve_gui_x_query_target_eval(eval, "x-frame-list-z-order", args)? {
        let ancestor = match target {
            GuiDisplayTarget::Frame(frame_id) => Some(frame_id),
            GuiDisplayTarget::Selected | GuiDisplayTarget::Terminal(_) => None,
        };
        return crate::emacs_core::window_cmds::gui_frame_list_z_order(
            eval,
            ancestor,
            crate::emacs_core::window_cmds::FrameZOrderScope::DirectChildrenOnly,
        );
    }
    x_optional_display_query_error_eval(eval, "x-frame-list-z-order", args)
}

/// (x-frame-restack FRAME1 FRAME2 &optional ABOVE) -> error in batch/no-X context.
///
/// Oracle batch behavior crashes on valid-arity runtime calls in this
/// environment, so we only expose arity/fboundp compatibility surface and a
/// conservative batch/no-X error result.
#[doc(hidden)]
pub fn builtin_x_frame_restack(args: &[Value]) -> EvalResult {
    expect_args_range("x-frame-restack", &args, 2, 3)?;
    Err(x_window_system_frame_error())
}

/// Context-aware `(x-frame-restack FRAME1 FRAME2 &optional ABOVE)` (GNU
/// `Fx_frame_restack`, `src/xfns.c:7177-7202`).
#[doc(hidden)]
pub fn builtin_x_frame_restack_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("x-frame-restack", args, 2, 3)?;
    let domain = crate::emacs_core::window_cmds::FrameDomain::Live;
    let frame = crate::emacs_core::window_cmds::resolve_frame_id(eval, args.first(), domain)?;
    let sibling = crate::emacs_core::window_cmds::resolve_frame_id(eval, args.get(1), domain)?;
    let above = args.get(2).is_some_and(|above| above.is_truthy());

    let frames = eval.frame_manager();
    let has_window = |id| {
        frames
            .get(id)
            .is_some_and(|frame| frame.effective_window_system().is_some())
    };
    if !has_window(frame) || !has_window(sibling) {
        return Err(x_window_system_frame_error());
    }
    crate::emacs_core::window_cmds::gui_frame_restack_live(
        eval,
        frame,
        sibling,
        above,
        crate::emacs_core::window_cmds::MismatchedParentRestackOutcome::ReturnT,
    )
}

/// `(w32-frame-list-z-order &optional DISPLAY)`, GNU `src/w32fns.c:9597-9621`.
#[cfg(windows)]
#[doc(hidden)]
pub(crate) fn builtin_w32_frame_list_z_order(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    match w32_server::check_display_info(eval, "w32-frame-list-z-order", args)? {
        w32_server::W32DisplayInfo::UninitializedStatic => Ok(Value::NIL),
        w32_server::W32DisplayInfo::ActiveGui(_) => {
            let ancestor = args
                .first()
                .and_then(|display| display.as_frame_id())
                .map(crate::window::FrameId)
                .filter(|frame| eval.frame_manager().get(*frame).is_some());
            crate::emacs_core::window_cmds::gui_frame_list_z_order(
                eval,
                ancestor,
                crate::emacs_core::window_cmds::FrameZOrderScope::DirectChildrenOnly,
            )
        }
    }
}

/// `(w32-frame-restack FRAME1 FRAME2 &optional ABOVE)`, GNU `src/w32fns.c:9664-9695`.
#[cfg(windows)]
#[doc(hidden)]
pub(crate) fn builtin_w32_frame_restack(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    crate::emacs_core::window_cmds::gui_frame_restack(
        eval,
        "w32-frame-restack",
        args,
        crate::emacs_core::window_cmds::MismatchedParentRestackOutcome::ReturnT,
    )
}

fn selected_live_x_frame_id(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> Option<crate::window::FrameId> {
    let frame = eval.frame_manager().selected_frame()?;
    if frame.initial {
        return None;
    }
    let is_x = frame
        .effective_window_system()
        .is_some_and(|ws| neovm_value::value::eq_value(&ws, &Value::symbol("x")));
    is_x.then_some(frame.id)
}

fn check_x_pointer_coordinate_i32(value: Value) -> Result<i32, Flow> {
    let n = crate::emacs_core::window_cmds::expect_int(&value)?;
    i32::try_from(n).map_err(|_| {
        signal(
            LispCondition::ArgsOutOfRange,
            vec![
                value,
                Value::fixnum(i64::from(i32::MIN)),
                Value::fixnum(i64::from(i32::MAX)),
            ],
        )
    })
}

/// `(x-mouse-absolute-pixel-position)` -> `(X . Y)` on live X11 frames, `nil`
/// on initial/non-X frames (GNU `Fx_mouse_absolute_pixel_position`,
/// `src/xfns.c:7205-7228`).
#[doc(hidden)]
pub fn builtin_x_mouse_absolute_pixel_position(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("x-mouse-absolute-pixel-position", &args, 0)?;
    let Some(frame_id) = selected_live_x_frame_id(eval) else {
        return Ok(Value::NIL);
    };
    crate::emacs_core::window_cmds::query_mouse_absolute_pixel_position_for_gui_frame(
        eval,
        Some(frame_id),
    )
}

/// `(x-set-mouse-absolute-pixel-position X Y)` -> `nil`.
///
/// Mirrors GNU `Fx_set_mouse_absolute_pixel_position` (`src/xfns.c:7230-7268`):
/// returns `nil` immediately on initial/non-X frames before type-checking `X`/`Y`;
/// on live X11 frames validates `X` and `Y` in `i32::MIN..=i32::MAX`, updates
/// the frame-local snapshot, and warps the live X11 root pointer.
#[doc(hidden)]
pub fn builtin_x_set_mouse_absolute_pixel_position(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("x-set-mouse-absolute-pixel-position", &args, 2)?;
    let Some(frame_id) = selected_live_x_frame_id(eval) else {
        return Ok(Value::NIL);
    };
    let x = check_x_pointer_coordinate_i32(args[0])?;
    let y = check_x_pointer_coordinate_i32(args[1])?;
    crate::emacs_core::window_cmds::set_mouse_absolute_pixel_position_for_frame(
        eval,
        frame_id,
        true,
        i64::from(x),
        i64::from(y),
    )
}

/// (x-send-client-message DISPLAY PROP VALUE-0 VALUE-1 VALUE-2 VALUE-3) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_send_client_message(args: &[Value]) -> EvalResult {
    expect_args("x-send-client-message", &args, 6)?;
    Err(x_display_query_first_arg_error(&args[0]))
}

fn validate_x_popup_dialog_contents(contents: Value) -> Result<(), Flow> {
    if contents.is_nil() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), Value::NIL],
        ));
    }

    let (title, rest) = if contents.is_cons() {
        (contents.cons_car(), contents.cons_cdr())
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), contents],
        ));
    };

    if !title.is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), title],
        ));
    }

    if !rest.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), rest],
        ));
    }

    Ok(())
}

fn popup_menu_string(value: Value) -> Option<String> {
    // Menu labels are display text; decode lossily (exact for ASCII/Unicode labels).
    value
        .as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
}

#[derive(Clone, Copy, Debug)]
struct PopupMenuPosition {
    request_id: Option<neomacs_display_protocol::menu::MenuBarRequestId>,
    placement: neomacs_display_protocol::PopupPlacement,
    /// The frame the popup belongs to, GNU's `Vmenu_updating_frame`
    /// (src/menu.c:1269): the posn's frame, which need not be selected.
    frame: FrameId,
    /// POSITION came from a menu-bar posn: the dropdown hangs from its
    /// heading, so the heading already names the menu and a synthesized
    /// keymap-pane title row would not match the toolkit dropdown.
    menu_bar_anchor: bool,
}

impl PopupMenuPosition {
    /// A popup whose top left corner is `point`. The point is a preferred
    /// origin, not permission to extend offscreen.
    fn at(point: FramePoint) -> Self {
        Self {
            request_id: None,
            menu_bar_anchor: false,
            frame: point.frame(),
            placement: neomacs_display_protocol::PopupPlacement::new(
                neomacs_display_protocol::Rect::new(point.x().get(), point.y().get(), 0.0, 0.0),
                neomacs_display_protocol::PopupPreferredSide::AtAnchor,
                neomacs_display_protocol::Point::ZERO,
                neomacs_display_protocol::PopupConstraintPolicy::Shift { padding: 0.0 },
            ),
        }
    }

    fn estimated_origin(self) -> neomacs_display_protocol::Point {
        self.placement
            .preferred_origin(neomacs_display_protocol::Size::ZERO)
    }
}

/// POSITION as GNU's `x_popup_menu_1` decodes it (src/menu.c:1129-1268).
#[derive(Clone, Copy, Debug, PartialEq)]
enum PopupPosition {
    /// `t`, a `menu-bar`, `tab-bar` or `tool-bar` head, or nil x and y: the
    /// mouse's current position on the selected frame (src/menu.c:1186-1235).
    CurrentMouse,
    /// A frame, or `((X Y) FRAME)`: frame pixels, to which nothing is added.
    Frame(FramePoint),
    /// An event's posn or `((X Y) WINDOW)`: a live window and its payload.
    Window(PosnAnchor),
}

/// `FRAMEP` or `WINDOWP` after `CHECK_LIVE_WINDOW` (src/menu.c:1239-1243).
#[derive(Clone, Copy, Debug, PartialEq)]
enum PopupWindow {
    Frame(FrameId),
    Live(WindowId),
}

/// `Fcar` (src/data.c): nil for nil, the car of a cons, and
/// `(wrong-type-argument listp X)` for anything else.
fn popup_car(value: Value) -> Result<Value, Flow> {
    if value.is_nil() {
        return Ok(Value::NIL);
    }
    if value.is_cons() {
        return Ok(value.cons_car());
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("listp"), value],
    ))
}

/// `Fcdr`, on the terms of [`popup_car`].
fn popup_cdr(value: Value) -> Result<Value, Flow> {
    if value.is_nil() {
        return Ok(Value::NIL);
    }
    if value.is_cons() {
        return Ok(value.cons_cdr());
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("listp"), value],
    ))
}

/// `CAR_SAFE` (src/lisp.h:1543): the car of a cons, nil for anything else.
fn popup_car_safe(value: Value) -> Value {
    if value.is_cons() {
        value.cons_car()
    } else {
        Value::NIL
    }
}

/// `CDR_SAFE` (src/lisp.h:1548): the cdr of a cons, nil for anything else.
fn popup_cdr_safe(value: Value) -> Value {
    if value.is_cons() {
        value.cons_cdr()
    } else {
        Value::NIL
    }
}

/// `check_integer_range` (src/menu.c:1261-1268): x and y must be integers.
fn popup_integer(value: Value) -> Result<i64, Flow> {
    value.as_fixnum().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), value],
        )
    })
}

/// Integer frame pixels as the typed point a popup is placed at.
fn popup_frame_point(x: i64, y: i64) -> Result<PixelPoint<FrameLogicalSpace>, Flow> {
    PixelPoint::new(x as f32, y as f32).map_err(|_| not_a_point())
}

fn not_a_point() -> Flow {
    signal(
        LispCondition::Error,
        vec![Value::string("Popup position is not a finite coordinate")],
    )
}

fn popup_position_window(ctx: &Context, window: Value) -> Result<PopupWindow, Flow> {
    if let Some(frame) = window.as_frame_id() {
        return Ok(PopupWindow::Frame(FrameId(frame)));
    }
    let Some(id) = window.as_window_id() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("windowp"), window],
        ));
    };
    // CHECK_LIVE_WINDOW (src/menu.c:1243).
    if !ctx.frame_manager().is_live_window_id(WindowId(id)) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), window],
        ));
    }
    Ok(PopupWindow::Live(WindowId(id)))
}

fn decode_popup_position(ctx: &Context, position: Value) -> Result<PopupPosition, Flow> {
    let symbol_mode = ctx.symbol_mode();
    if position == Value::T {
        return Ok(PopupPosition::CurrentMouse);
    }
    // GNU's cadr test accepts only `tab-bar` (src/menu.c:1136-1137); the car
    // test accepts `menu-bar`, `tab-bar` and `tool-bar` (src/menu.c:1134-1138).
    let bar = |value: Value, names: &[&str]| {
        matches!(
            value.as_symbol_name(symbol_mode),
            Some(name) if names.contains(&name)
        )
    };
    let head = popup_car(position)?;
    let rest = popup_cdr(position)?;
    if bar(head, &["menu-bar", "tab-bar", "tool-bar"])
        || (rest.is_cons() && bar(rest.cons_car(), &["tab-bar"]))
    {
        return Ok(PopupPosition::CurrentMouse);
    }
    // GNU's tem2: the POSN_POSN of an event, nil for every other shape.
    let (window, posn_or_area, x, y) = if head.is_cons() {
        // ((X Y) WINDOW): offsets from WINDOW's corner.
        (
            popup_car(rest)?,
            Value::NIL,
            popup_car(head)?,
            popup_car(popup_cdr(head)?)?,
        )
    } else {
        // `EVENT_START` (src/keyboard.h:417-421) is safe (`CAR_SAFE`/`CDR_SAFE`);
        // the `POSN_*` reads after it are signalling `Fcar`/`Fcdr`
        // (src/menu.c:1154-1174). So `(foo . 5)` yields `start = nil` ->
        // `x = y = nil` (current mouse), while `(foo menu-bar)` yields
        // `start = menu-bar` and signals `(wrong-type-argument listp menu-bar)`.
        let start = if matches!(
            head.as_symbol_name(symbol_mode),
            Some("touchscreen-begin" | "touchscreen-end")
        ) {
            popup_cdr_safe(popup_car_safe(popup_cdr_safe(position)))
        } else {
            popup_car_safe(rest)
        };
        let start_rest = popup_cdr(start)?;
        let posn_or_area = popup_car(start_rest)?;
        let window_posn = popup_car(popup_cdr(start_rest)?)?;
        (
            popup_car(start)?,
            posn_or_area,
            popup_car(window_posn)?,
            popup_cdr(window_posn)?,
        )
    };
    // A click on an external tool bar carries no coordinates: the mouse's
    // current position stands in (src/menu.c:1175-1184).
    if x.is_nil() && y.is_nil() {
        return Ok(PopupPosition::CurrentMouse);
    }
    let (x, y) = (popup_integer(x)?, popup_integer(y)?);
    Ok(match popup_position_window(ctx, window)? {
        PopupWindow::Frame(frame) => {
            PopupPosition::Frame(FramePoint::new(frame, popup_frame_point(x, y)?))
        }
        PopupWindow::Live(window) => {
            // A buffer position in POSN_POSN means a click in the text area,
            // whose payload counts from the text area; every other part of
            // the window counts from the window (src/menu.c:1246-1254).
            let coordinate = if posn_or_area.is_fixnum() {
                PosnCoordinate::TextBody {
                    x: TextAreaPx::from_lisp_payload(x),
                    y: TextAreaPx::from_lisp_payload(y),
                }
            } else if matches!(
                posn_or_area.as_symbol_name(ctx.symbol_mode()),
                Some("left-margin" | "right-margin" | "left-fringe" | "right-fringe")
            ) {
                // make_lispy_position reports these from the window's left
                // edge and the text body's top (src/keyboard.c:5918-5959).
                PosnCoordinate::MarginOrFringe {
                    x: WindowPx::from_lisp_payload(x),
                    y: TextAreaPx::from_lisp_payload(y),
                }
            } else {
                PosnCoordinate::Window {
                    x: WindowPx::from_lisp_payload(x),
                    y: WindowPx::from_lisp_payload(y),
                }
            };
            PopupPosition::Window(PosnAnchor::new(window, coordinate))
        }
    })
}

impl PopupPosition {
    /// GNU `x_popup_menu_1` once POSITION is decoded (src/menu.c:1186-1268):
    /// the frame the popup belongs to, and its anchor in frame pixels.
    fn frame_point(self, ctx: &Context) -> Result<FramePoint, Flow> {
        let frames = ctx.frame_manager();
        match self {
            Self::CurrentMouse => {
                // The keyboard records the pointer in frame pixels. With no
                // recorded position GNU starts at (0, 0) on the selected frame.
                let frame = frames.selected_frame().map_or(FrameId(0), |frame| frame.id);
                let (x, y) = ctx
                    .command_loop()
                    .keyboard
                    .mouse_pixel_position()
                    .map(|state| (state.x, state.y))
                    .unwrap_or((0, 0));
                Ok(FramePoint::new(frame, popup_frame_point(x, y)?))
            }
            Self::Frame(point) => Ok(point),
            Self::Window(anchor) => {
                let window = anchor.window();
                // The window was live when POSITION was decoded and no Lisp
                // has run since.
                let not_live = || {
                    signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("window-live-p"), Value::make_window(window.0)],
                    )
                };
                let frame_id = frames.find_window_frame_id(window).ok_or_else(not_live)?;
                let frame = frames.get(frame_id).ok_or_else(not_live)?;
                // The publication carries the geometry the posn was written
                // against. A window it has not published yet still has the
                // geometry `coordinates_in_window` reads, which is what GNU's
                // struct window fields hold.
                let published = frame
                    .active_presentation_geometry()
                    .zip(frame.active_presentation())
                    .and_then(|(geometry, presentation)| {
                        geometry
                            .resolve(PosnAnchorQuery::new(presentation, anchor))
                            .ok()
                    });
                match published {
                    Some(point) => Ok(point),
                    None => {
                        let origins = frame
                            .window_part_geometry_from(window, frame.redisplay_snapshot(window))
                            .ok_or_else(not_live)?
                            .posn_origins();
                        let (x, y) = anchor.coordinate().in_frame(origins);
                        Ok(FramePoint::new(
                            frame_id,
                            popup_frame_point(x.get(), y.get())?,
                        ))
                    }
                }
            }
        }
    }
}

/// The `(X . Y)` pair a posn carries, as pixels.
fn popup_menu_xy(value: Value) -> Option<(f32, f32)> {
    if let Some(xy) = list_to_vec(&value)
        && xy.len() >= 2
    {
        return Some((
            xy[0].as_fixnum().unwrap_or(0) as f32,
            xy[1].as_fixnum().unwrap_or(0) as f32,
        ));
    }
    if value.is_cons() {
        return Some((
            value.cons_car().as_fixnum().unwrap_or(0) as f32,
            value.cons_cdr().as_fixnum().unwrap_or(0) as f32,
        ));
    }
    None
}

/// A menu-bar posn: the dropdown hangs from the heading that was clicked. The
/// native menu bar publishes that heading's rectangle with the click, which is
/// a closer anchor than the pointer sitting on the heading.
fn menu_bar_popup_position(ctx: &mut Context, position: Value) -> Option<PopupMenuPosition> {
    let symbol_mode = ctx.symbol_mode();
    let items = list_to_vec(&position)?;
    let posn = list_to_vec(items.get(1)?)?;
    if posn.len() < 3 {
        return None;
    }
    let area = posn.get(1).and_then(|area| {
        list_to_vec(area)
            .and_then(|items| items.first().copied())
            .and_then(|value| value.as_symbol_name(symbol_mode))
    });
    if area != Some("menu-bar") {
        return None;
    }
    let (x, y) = popup_menu_xy(posn[2])?;
    let anchor_xy = posn.get(8).and_then(|anchor| popup_menu_xy(*anchor));
    let width_height = posn
        .get(9)
        .and_then(|width_height| popup_menu_xy(*width_height));
    let posn_frame_id = posn
        .first()
        .and_then(|value| value.as_frame_id().map(FrameId));
    let frame_id =
        posn_frame_id.or_else(|| ctx.frame_manager().selected_frame().map(|frame| frame.id));
    let frame_menu_bar_height = frame_id
        .and_then(|frame_id| ctx.frame_manager().get(frame_id))
        .map(|frame| frame.menu_bar_height);
    let mut request_id = None;
    let native_anchor = ctx
        .pending_menu_bar_popup_anchor
        .as_ref()
        .and_then(|anchor| {
            posn_frame_id
                .is_none_or(|id| id == anchor.frame_id)
                .then(|| {
                    request_id = anchor.request_id;
                    neomacs_display_protocol::Rect::new(
                        anchor.x as f32,
                        anchor.y as f32,
                        anchor.width.max(0) as f32,
                        anchor.height.max(0) as f32,
                    )
                })
        });
    if native_anchor.is_some() {
        ctx.pending_menu_bar_popup_anchor = None;
    }
    // Every coordinate below is a frame pixel on `frame_id` (the posn's own
    // frame, or the selected frame when the posn names none), so they enter
    // the typed space once, here.
    let anchor = match native_anchor {
        Some(rect) => rect,
        None => {
            let (anchor_x, _anchor_y) = anchor_xy.unwrap_or((x, y));
            let (width, reported_height) = width_height.unwrap_or((0.0, 0.0));
            let height = frame_menu_bar_height
                .filter(|height| *height > 0)
                .map_or(reported_height, |height| height as f32);
            let frame = frame_id.unwrap_or(FrameId(0));
            frame_anchor_rect(frame, anchor_x, width, height)?
        }
    };
    Some(PopupMenuPosition {
        request_id,
        menu_bar_anchor: true,
        frame: frame_id.unwrap_or(FrameId(0)),
        placement: neomacs_display_protocol::PopupPlacement::new(
            anchor,
            neomacs_display_protocol::PopupPreferredSide::Below,
            neomacs_display_protocol::Point::ZERO,
            neomacs_display_protocol::PopupConstraintPolicy::FlipAndShift { padding: 4.0 },
        ),
    })
}

/// The menu-bar heading rectangle a dropdown hangs from, on `frame`: its top
/// left corner is a typed frame point, so a non-finite posn cannot reach the
/// host as a raw rectangle.
fn frame_anchor_rect(
    frame: FrameId,
    x: f32,
    width: f32,
    height: f32,
) -> Option<neomacs_display_protocol::Rect> {
    let origin = FramePoint::new(frame, PixelPoint::new(x, 0.0).ok()?);
    Some(neomacs_display_protocol::Rect::new(
        origin.x().get(),
        origin.y().get(),
        width.max(0.0),
        height.max(0.0),
    ))
}

/// Where POSITION puts a popup: its anchor in frame pixels, on the frame the
/// position names (GH #986: a window posn used to be read as frame pixels).
fn popup_menu_position(ctx: &mut Context, position: Value) -> Result<PopupMenuPosition, Flow> {
    if let Some(menu_bar) = menu_bar_popup_position(ctx, position) {
        tracing::debug!(
            x = menu_bar.estimated_origin().x,
            y = menu_bar.estimated_origin().y,
            "x-popup-menu position: menu-bar anchor"
        );
        return Ok(menu_bar);
    }
    let decoded = decode_popup_position(ctx, position)?;
    let point = decoded.frame_point(ctx)?;
    tracing::debug!(
        ?decoded,
        frame = ?point.frame(),
        x = point.x().get(),
        y = point.y().get(),
        "x-popup-menu position: resolved to frame pixels"
    );
    Ok(PopupMenuPosition::at(point))
}

fn menu_bar_navigation_position(
    ctx: &Context,
    position: Value,
    direction: MenuBarNavigationDirection,
) -> Option<Value> {
    let items = list_to_vec(&position)?;
    let current_key = *items.first()?;
    let menu_bar_items = neovm_eval::emacs_core::eval::lifecycle::menu_bar_top_level_items(ctx);
    let current_index = menu_bar_items
        .iter()
        .position(|(key, _)| key.bits() == current_key.bits())?;

    let next_index = match direction {
        MenuBarNavigationDirection::Left => current_index
            .checked_sub(1)
            .unwrap_or(menu_bar_items.len() - 1),
        MenuBarNavigationDirection::Right => (current_index + 1) % menu_bar_items.len(),
    };

    let x = menu_bar_items
        .iter()
        .take(next_index)
        .map(|(_, label)| label.chars().count() as i64 + 1)
        .sum::<i64>();
    Some(Value::cons(Value::fixnum(x), Value::fixnum(0)))
}

enum MenuBarNavigationDirection {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum TtyMenuNavigationCommand {
    TtyMenuNextItem,
    TtyMenuPrevItem,
    TtyMenuNextMenu,
    TtyMenuPrevMenu,
    TtyMenuSelect,
    TtyMenuExit,
    TtyMenuIgnore,
    TtyMenuMouseMovement,
    KeyboardQuit,
    KeyboardEscapeQuit,
}

impl TtyMenuNavigationCommand {
    fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }
}

/// Whether this modal popup has published help yet.
///
/// `Unpublished` is observably different from `Published(None)`: GNU does not
/// clear an unrelated echo-area message merely because the initially selected
/// item lacks help, but it does clear help when selection moves from an item
/// with help to one without it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum TtyMenuHelpPublication {
    #[default]
    Unpublished,
    Published(Option<String>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TtyMenuHelpUpdate {
    Unchanged,
    Show(String),
    Clear,
}

#[derive(Default)]
struct TtyMenuHelpTracker {
    publication: TtyMenuHelpPublication,
}

impl TtyMenuHelpTracker {
    fn select(&mut self, help: Option<&str>) -> TtyMenuHelpUpdate {
        let next = help.map(str::to_owned);
        let update = match (&self.publication, next.as_ref()) {
            (TtyMenuHelpPublication::Unpublished, None) => TtyMenuHelpUpdate::Unchanged,
            (TtyMenuHelpPublication::Unpublished, Some(help)) => {
                TtyMenuHelpUpdate::Show(help.clone())
            }
            (TtyMenuHelpPublication::Published(previous), _) if previous == &next => {
                TtyMenuHelpUpdate::Unchanged
            }
            (TtyMenuHelpPublication::Published(_), Some(help)) => {
                TtyMenuHelpUpdate::Show(help.clone())
            }
            (TtyMenuHelpPublication::Published(_), None) => TtyMenuHelpUpdate::Clear,
        };
        if !matches!(update, TtyMenuHelpUpdate::Unchanged) {
            self.publication = TtyMenuHelpPublication::Published(next);
        }
        update
    }
}

impl TtyMenuHelpUpdate {
    fn publish(self, ctx: &mut Context, selected: usize) -> Result<(), Flow> {
        if ctx.owns_native_menu_tooltips_host()?
            && ctx
                .visible_variable_value_or_nil("tooltip-mode")
                .is_truthy()
        {
            return Ok(());
        }
        let help = match self {
            Self::Unchanged => return Ok(()),
            Self::Show(help) => Value::string(help),
            Self::Clear => Value::NIL,
        };
        ctx.show_help_echo(help, Value::NIL, Value::NIL, Value::fixnum(selected as i64))
    }
}

fn popup_dialog_from_contents(
    contents: Value,
) -> Option<(String, Vec<PopupMenuEntry>, Vec<Value>)> {
    let title = popup_menu_string(contents.cons_car())?;
    let mut rest = contents.cons_cdr();
    let mut entries = Vec::new();
    let mut values = Vec::new();
    let mut depth = 0;

    while rest.is_cons() && depth < 256 {
        let item = rest.cons_car();
        if item.is_nil() {
            entries.push(PopupMenuEntry {
                kind: neomacs_display_protocol::menu::MenuItemKind::Separator {
                    availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
                },
                label: String::new(),
                shortcut: String::new(),
                help: None,
                depth: 0,
            });
            values.push(Value::NIL);
        } else if item.is_string() {
            entries.push(PopupMenuEntry {
                kind: neomacs_display_protocol::menu::MenuItemKind::Label {
                    availability: neomacs_display_protocol::menu::MenuAvailability::Disabled,
                },
                label: popup_menu_string(item)?,
                shortcut: String::new(),
                help: None,
                depth: 0,
            });
            values.push(Value::NIL);
        } else if item.is_cons()
            && let Some(label) = popup_menu_string(item.cons_car())
        {
            entries.push(PopupMenuEntry {
                kind: neomacs_display_protocol::menu::MenuItemKind::Command {
                    availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
                    indicator: neomacs_display_protocol::menu::MenuIndicator::None,
                },
                label,
                shortcut: String::new(),
                help: None,
                depth: 0,
            });
            values.push(item.cons_cdr());
        }

        rest = rest.cons_cdr();
        depth += 1;
    }

    Some((title, entries, values))
}

/// GNU `Fx_popup_dialog` reads only a frame out of POSITION (src/menu.c:1543-1567):
/// `t` and the frame bars take the selected window, `((X Y) WINDOW)` and an
/// event name their window, and a window or frame is taken as itself. The
/// dialog appears in the middle of that frame.
fn popup_dialog_frame(ctx: &Context, position: Value) -> Result<(FrameId, f32, f32), Flow> {
    let symbol_mode = ctx.symbol_mode();
    let frames = ctx.frame_manager();
    let frame_bar = |value: Value| {
        matches!(
            value.as_symbol_name(symbol_mode),
            Some("menu-bar" | "tab-bar" | "tool-bar")
        )
    };
    let window = if position == Value::T || (position.is_cons() && frame_bar(position.cons_car())) {
        let Some(frame) = frames.selected_frame() else {
            return Ok((FrameId(0), 0.0, 0.0));
        };
        Value::make_window(frame.selected_window.0)
    } else if position.is_cons() {
        if position.cons_car().is_cons() {
            popup_car(position.cons_cdr())?
        } else {
            popup_car(popup_car(position.cons_cdr())?)?
        }
    } else if position.is_window() || position.is_frame() {
        position
    } else {
        Value::NIL
    };
    let frame = match popup_position_window(ctx, window)? {
        PopupWindow::Frame(frame) => frame,
        PopupWindow::Live(window) => frames.find_window_frame_id(window).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), Value::make_window(window.0)],
            )
        })?,
    };
    let (x, y) = frames
        .get(frame)
        .map(|frame| (frame.width as f32 / 2.0, frame.height as f32 / 2.0))
        .unwrap_or((0.0, 0.0));
    Ok((frame, x, y))
}

/// One complete native popup transaction.
///
/// Borrowing the menu data keeps its owner alive for the entire transaction.
/// Dialog and menu call sites share the modal invariants: event values remain GC-rooted,
/// ordinary redisplay stays inhibited while the host owns the glass, and all
/// dynamic bindings are restored before the editor redraws the exposed frame.
struct PopupSession<'menu> {
    request_id: Option<neomacs_display_protocol::menu::MenuBarRequestId>,
    position: Value,
    menu: SessionMenu<'menu>,
    frame_id: FrameId,
    quit_on_cancel: bool,
}

/// Who finds the chosen item.
enum SessionMenu<'menu> {
    /// The window system's popup runs the mouse itself and reports a choice.
    /// Keys move a selection over the rows it shows.
    Toolkit {
        presentation: ToolkitMenu,
        events: &'menu [Value],
        visible_rows: usize,
    },
    /// The menu is drawn on a terminal, and `tty-menu-navigation-map` says
    /// what every key and mouse event does to its pointer.
    Terminal {
        menu: Box<tty_menu::TtyMenu>,
        panes: &'menu [MenuPane],
    },
}

/// Whether an input changed what a menu shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuChange {
    Same,
    Redraw,
}

impl SessionMenu<'_> {
    /// GNU reads the keys that move through a terminal menu with
    /// `read_menu_command`, in the middle of whatever opened the menu.  A
    /// window system runs its menu without any key of the editor.
    fn key_recording(&self) -> KeySequenceRecording {
        match self {
            Self::Toolkit { .. } => KeySequenceRecording::Unrecorded,
            Self::Terminal { .. } => KeySequenceRecording::WithinSequence,
        }
    }

    fn presentation(&self) -> MenuPresentation {
        match self {
            Self::Toolkit { presentation, .. } => MenuPresentation::Toolkit(presentation.clone()),
            Self::Terminal { menu, .. } => MenuPresentation::Terminal(menu.picture()),
        }
    }

    /// The values the menu can return.
    fn events(&self) -> impl Iterator<Item = Value> + '_ {
        let (flat, panes): (&[Value], &[MenuPane]) = match self {
            Self::Toolkit { events, .. } => (events, &[]),
            Self::Terminal { panes, .. } => (&[], panes),
        };
        flat.iter()
            .chain(panes.iter().flat_map(|pane| pane.events()))
            .copied()
    }

    /// The highlighted item's help, and its number.
    fn help(&self) -> (Option<&str>, usize) {
        match self {
            Self::Toolkit { presentation, .. } => {
                let selected = presentation.selected;
                let entry = presentation.entries.get(selected);
                (entry.and_then(|entry| entry.help.as_deref()), selected)
            }
            Self::Terminal { menu, .. } => (menu.help(), menu.item().map_or(0, |item| item.item)),
        }
    }

    /// What `tty-menu-select` returns, or nil if the menu stays open.
    fn select(&self) -> Option<Value> {
        match self {
            Self::Toolkit {
                presentation,
                events,
                ..
            } => {
                let selected = presentation.selected;
                popup_menu_entry_selectable(&presentation.entries, selected)
                    .then(|| events.get(selected).copied().unwrap_or(Value::NIL))
            }
            // GNU ends the menu whatever is under the pointer. An item that
            // cannot be chosen has a nil event.
            Self::Terminal { menu, panes } => Some(
                menu.item()
                    .and_then(|at| panes.get(at.pane)?.events().get(at.item).copied())
                    .unwrap_or(Value::NIL),
            ),
        }
    }

    fn next_item(&mut self) -> MenuChange {
        match self {
            Self::Toolkit {
                presentation,
                visible_rows,
                ..
            } => {
                presentation.selected =
                    (presentation.selected + 1).min(visible_rows.saturating_sub(1));
                MenuChange::Redraw
            }
            Self::Terminal { menu, .. } => menu.step(tty_menu::TtyMenu::next_item),
        }
    }

    fn previous_item(&mut self) -> MenuChange {
        match self {
            Self::Toolkit { presentation, .. } => {
                presentation.selected = presentation.selected.saturating_sub(1);
                MenuChange::Redraw
            }
            Self::Terminal { menu, .. } => menu.step(tty_menu::TtyMenu::previous_item),
        }
    }
}

/// The window system's popup for ENTRIES. Nil when the display has no room
/// for a single row.
fn toolkit_session_menu<'menu>(
    ctx: &mut Context,
    presentation: ToolkitMenu,
    events: &'menu [Value],
    roots: &[Value],
) -> Result<Option<SessionMenu<'menu>>, Flow> {
    let origin = presentation
        .placement
        .preferred_origin(neomacs_display_protocol::Size::ZERO);
    let rows = presentation.entries.len();
    let visible_rows = ctx
        .routed_host_hop(roots, |ctx| {
            ctx.popup_menu_visible_rows_host(origin.x, origin.y, rows)
        })?
        .unwrap_or(rows)
        .min(rows);
    Ok((visible_rows > 0).then_some(SessionMenu::Toolkit {
        presentation,
        events,
        visible_rows,
    }))
}

/// GNU `tty_menu_show` (src/term.c): PANES as a menu on the terminal of
/// `frame_id`. Nil for a menu without panes.
fn terminal_session_menu<'menu>(
    ctx: &mut Context,
    frame_id: FrameId,
    placement: neomacs_display_protocol::PopupPlacement,
    panes: &'menu [MenuPane],
    roots: &[Value],
) -> Result<Option<SessionMenu<'menu>>, Flow> {
    if let [pane] = panes
        && pane.entries().is_empty()
    {
        return Err(signal(
            LispCondition::Error,
            vec![Value::string("Empty menu")],
        ));
    }
    let widths = neovm_text::encoding::char_width_table_value(ctx);
    let char_columns = |ch: char| neovm_text::encoding::char_width_in_table(widths, u32::from(ch));
    let Some(contents) = tty_menu::TtyMenuContents::new(panes, &char_columns) else {
        return Ok(None);
    };
    let frames = ctx.frame_manager();
    let Some(frame) = frames.get(frame_id) else {
        return Ok(None);
    };
    let (cell_width, cell_height) = (frame.char_width.max(1.0), frame.char_height.max(1.0));
    let origin = placement.preferred_origin(neomacs_display_protocol::Size::ZERO);
    let (root_column, root_row) = super::window_cmds::frame_root_position(frames, frame_id);
    let requested = tty_menu::TtyCell {
        column: (origin.x / cell_width).floor() as i64 + root_column,
        row: (origin.y / cell_height).floor() as i64 + root_row,
    };
    let screen = tty_menu::TtyMenuFrame {
        text_columns: i64::from(frame.columns()),
        text_lines: super::frame::frame_text_lines(frame),
        total_lines: super::window_cmds::frame_total_lines(frame),
        echo: match frame.minibuffer_leaf.as_ref() {
            None => tty_menu::TtyMenuEchoArea::Absent,
            Some(_) if ctx.current_message().is_none() => tty_menu::TtyMenuEchoArea::Empty,
            Some(mini) => tty_menu::TtyMenuEchoArea::Message {
                lines: mini.total_lines(cell_height),
            },
        },
    };
    // The menu's faces look up colors in Lisp.
    let root_scope = ctx.save_vm_roots();
    for root in roots {
        ctx.push_vm_frame_root(*root);
    }
    let faces = super::xfaces::terminal_menu_faces(ctx, frame_id);
    ctx.restore_vm_roots(root_scope);
    Ok(Some(SessionMenu::Terminal {
        menu: Box::new(tty_menu::TtyMenu::new(contents, faces, requested, screen)),
        panes,
    }))
}

/// What menus of `frame_id` are shown on: GNU `is_tty_frame`
/// (src/menu.c:407). That is the frame the popup is placed on, which need not
/// be the selected one.
fn menu_surface(ctx: &Context, frame_id: FrameId) -> MenuSurface {
    let window_system = ctx
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.effective_window_system());
    match window_system {
        None => MenuSurface::Terminal,
        Some(_) => MenuSurface::Toolkit,
    }
}

/// The mouse's cell, as GNU `mouse_get_xy` (src/term.c) reads it for a menu on
/// the selected frame. Nil when the mouse is on another frame.
fn tty_menu_mouse_cell(ctx: &mut Context) -> Result<Option<tty_menu::TtyCell>, Flow> {
    let call = if ctx
        .visible_variable_value_or_nil("tty-menu-calls-mouse-position-function")
        .is_truthy()
    {
        MousePositionFunction::Call
    } else {
        MousePositionFunction::Skip
    };
    let position = mouse_position(ctx, MousePositionUnits::Cells, call)?;
    if !position.is_cons() || !position.cons_cdr().is_cons() {
        return Ok(None);
    }
    let coordinates = position.cons_cdr();
    let (Some(frame), Some(column), Some(row)) = (
        position.cons_car().as_frame_id().map(FrameId),
        coordinates.cons_car().as_fixnum(),
        coordinates.cons_cdr().as_fixnum(),
    ) else {
        return Ok(None);
    };
    let frames = ctx.frame_manager();
    let mut ancestor = frames.selected_frame().map(|frame| frame.id);
    while let Some(id) = ancestor {
        if id == frame {
            let (root_column, root_row) = super::window_cmds::frame_root_position(frames, frame);
            return Ok(Some(tty_menu::TtyCell {
                column: root_column + column,
                row: root_row + row,
            }));
        }
        ancestor = frames.frame_parent_id(id);
    }
    Ok(None)
}

impl PopupSession<'_> {
    fn run(mut self, ctx: &mut Context) -> EvalResult {
        let specpdl_count = ctx.specpdl().len();
        ctx.push_specpdl_root(self.position);
        for event in self.menu.events() {
            ctx.push_specpdl_root(event);
        }
        let is_tty = matches!(self.menu, SessionMenu::Terminal { .. });
        // Redisplay stays inhibited while the menu is up, so a text frame has
        // to show its present state first (GNU `tty_menu_activate`,
        // src/term.c:3583-3590).
        if is_tty && let Err(flow) = ctx.redisplay() {
            return ctx.unbind_to_with_result(specpdl_count, Err(flow));
        }
        // A window system's popup runs the mouse itself. On a terminal every
        // key and mouse event goes through `tty-menu-navigation-map`, and the
        // mouse is tracked (GNU `tty_menu_show` and `read_menu_input`,
        // src/term.c).
        let (map, track_mouse) = match self.menu {
            SessionMenu::Toolkit { .. } => (Value::NIL, Value::NIL),
            SessionMenu::Terminal { .. } => (
                ctx.visible_variable_value_or_nil("tty-menu-navigation-map"),
                Value::T,
            ),
        };
        ctx.try_specbind_or_unwind_to(specpdl_count, intern("overriding-terminal-local-map"), map)?;
        ctx.try_specbind_or_unwind_to(specpdl_count, intern("track-mouse"), track_mouse)?;
        // `tty_menu_activate` owns the glass while active: delayed menu-help
        // callbacks may update echo-area state, but ordinary redisplay must
        // not paint through the popup before teardown.
        ctx.try_specbind_or_unwind_to(specpdl_count, intern("inhibit-redisplay"), Value::T)?;
        // GNU `tty_menu_show` (src/term.c:3964): a tty menu reads only from
        // its frame's keyboard, so another client's input cannot interleave.
        if is_tty
            && let Err(flow) = ctx.lock_input_to_single_kboard(
                neovm_eval::emacs_core::eval::SingleKboardScope::TtyMenu(self.frame_id),
            )
        {
            return ctx.unbind_to_with_result(specpdl_count, Err(flow));
        }

        let mut token = neomacs_display_protocol::menu::MenuToken::fresh();
        let result = self.run_loop(ctx, &mut token);

        let result_root_scope = ctx.save_vm_roots();
        ctx.push_eval_result_roots(&result);
        let _ = ctx.hide_popup_menu_host(token);
        let result = ctx.unbind_to_with_result(specpdl_count, result);
        // TTY popups paint outside the redisplay screen model. GNU's
        // tty_menu_activate restores screen_behind on exit; invalidate here
        // so unchanged visible state cannot skip the host's deferred redraw.
        ctx.invalidate_redisplay();
        let redisplay_result = ctx.redisplay_with_force(true);
        ctx.restore_vm_roots(result_root_scope);
        redisplay_result?;
        result
    }

    /// Read and run commands until one of them ends the menu.
    fn run_loop(
        &mut self,
        ctx: &mut Context,
        token: &mut neomacs_display_protocol::menu::MenuToken,
    ) -> EvalResult {
        let symbol_mode = ctx.symbol_mode();
        let mut help = TtyMenuHelpTracker::default();
        self.show(ctx, &mut help, token)?;
        let menu_frame = ctx.frame_manager().selected_frame().map(|frame| frame.id);

        loop {
            // GNU `read_menu_command` calls the ordinary `read_key_sequence`:
            // input clears the previous logical echo message even though the TTY
            // menu keeps ordinary redisplay inhibited while it owns the screen.
            let (keys, binding) = read_popup_menu_key_sequence(ctx, self.menu.key_recording())?;
            if matches!(self.menu, SessionMenu::Terminal { .. })
                && ctx.frame_manager().selected_frame().map(|frame| frame.id) != menu_frame
            {
                // Some input selected another frame. GNU leaves the menu and
                // everything that opened it (src/term.c:3478-3483, 4185-4190).
                return Err(Flow::throw_with_symbols(
                    Value::symbol("top-level"),
                    Value::NIL,
                    symbol_mode,
                ));
            }
            let command = binding
                .as_symbol_name(symbol_mode)
                .and_then(TtyMenuNavigationCommand::from_symbol_name)
                .or_else(|| match self.menu {
                    SessionMenu::Toolkit { .. } => native_popup_navigation_command(&keys),
                    SessionMenu::Terminal { .. } => None,
                });
            if command.is_none()
                && keys
                    .first()
                    .is_some_and(|key| key.as_symbol_name(symbol_mode) == Some("menu-bar"))
            {
                // A newer native heading request can arrive before cancellation
                // of this modal transaction. Hand it back to ordinary dispatch;
                // swallowing it would leave the runtime waiting for contents that
                // will never be requested. Keep its pending native anchor intact.
                let mut unread = ctx
                    .builtin_var_value_by_name("unread-command-events")
                    .unwrap_or(Value::NIL);
                for key in keys.iter().rev() {
                    unread = Value::cons(*key, unread);
                }
                ctx.assign("unread-command-events", unread);
                return Ok(Value::NIL);
            }
            if let Some(selection) = popup_menu_selection(&keys, *token) {
                match selection {
                    NativePopupSelection::Stale => continue,
                    NativePopupSelection::Cancelled => {
                        return if self.quit_on_cancel {
                            Err(signal(LispCondition::Quit, vec![]))
                        } else {
                            Ok(Value::NIL)
                        };
                    }
                    NativePopupSelection::Entry(index) => {
                        // Only a window system's popup reports a choice.
                        let SessionMenu::Toolkit {
                            presentation,
                            events,
                            ..
                        } = &self.menu
                        else {
                            continue;
                        };
                        let Some(entry) = presentation
                            .entries
                            .get(index)
                            .filter(|entry| entry.actionable())
                        else {
                            continue;
                        };
                        let Some(event) = events.get(index).copied() else {
                            continue;
                        };
                        // The host has already dismissed its popup with this
                        // selection; only the selected item's help is still owed
                        // (GNU shows a popup once). Re-showing it here made every
                        // native dialog appear twice.
                        help.select(entry.help.as_deref()).publish(ctx, index)?;
                        return Ok(event);
                    }
                }
            }

            match command {
                Some(TtyMenuNavigationCommand::TtyMenuNextItem) => {
                    if self.menu.next_item() == MenuChange::Redraw {
                        self.show(ctx, &mut help, token)?;
                    }
                }
                Some(TtyMenuNavigationCommand::TtyMenuPrevItem) => {
                    if self.menu.previous_item() == MenuChange::Redraw {
                        self.show(ctx, &mut help, token)?;
                    }
                }
                Some(TtyMenuNavigationCommand::TtyMenuNextMenu) => {
                    if let Some(new_position) = menu_bar_navigation_position(
                        ctx,
                        self.position,
                        MenuBarNavigationDirection::Right,
                    ) {
                        return Ok(new_position);
                    }
                }
                Some(TtyMenuNavigationCommand::TtyMenuPrevMenu) => {
                    if let Some(new_position) = menu_bar_navigation_position(
                        ctx,
                        self.position,
                        MenuBarNavigationDirection::Left,
                    ) {
                        return Ok(new_position);
                    }
                }
                Some(TtyMenuNavigationCommand::TtyMenuSelect) => {
                    if let Some(event) = self.menu.select() {
                        return Ok(event);
                    }
                }
                Some(TtyMenuNavigationCommand::TtyMenuMouseMovement) => {
                    if let SessionMenu::Terminal { menu, .. } = &mut self.menu
                        && let Some(cell) = tty_menu_mouse_cell(ctx)?
                        && menu.step(|menu| menu.move_to(cell)) == MenuChange::Redraw
                    {
                        self.show(ctx, &mut help, token)?;
                    }
                }
                Some(
                    TtyMenuNavigationCommand::TtyMenuExit
                    | TtyMenuNavigationCommand::KeyboardQuit
                    | TtyMenuNavigationCommand::KeyboardEscapeQuit,
                ) => {
                    // GNU `read_menu_input` maps all three to MI_QUIT_MENU, and
                    // `tty_menu_activate` removes the last help-echo before
                    // returning TTYM_NO_SELECT (`src/term.c:3639-3643`). Then
                    // `tty_menu_show` (`src/term.c:4193-4194`) and `x_menu_show`
                    // (`src/xmenu.c:2154-2159`, `2866-2870`) signal `quit` unless
                    // `MENU_FOR_CLICK` is set.
                    help.select(None).publish(ctx, self.menu.help().1)?;
                    return if self.quit_on_cancel {
                        Err(signal(LispCondition::Quit, vec![]))
                    } else {
                        Ok(Value::NIL)
                    };
                }
                Some(TtyMenuNavigationCommand::TtyMenuIgnore) | None => {}
            }
        }
    }

    /// Show the menu as it is now, and the help of the highlighted item.
    fn show(
        &self,
        ctx: &mut Context,
        help: &mut TtyMenuHelpTracker,
        token: &mut neomacs_display_protocol::menu::MenuToken,
    ) -> Result<(), Flow> {
        token.next_revision();
        let tooltips = tooltip::menu_tooltips(ctx, self.frame_id)?;
        let Some(result) = ctx.show_popup_menu_host(PopupMenuRequest {
            tooltips,
            request_id: self.request_id,
            token: *token,
            frame_id: self.frame_id,
            presentation: self.menu.presentation(),
        })?
        else {
            return Ok(());
        };
        result.map_err(|err| signal("error", vec![Value::string(err)]))?;
        let (text, item) = self.menu.help();
        help.select(text).publish(ctx, item)
    }
}

/// GNU `MENU_FOR_CLICK` (`src/menu.c:1132-1153`): true when POSITION is a mouse
/// button or touch-screen event rather than `t`, `((X Y) WINDOW)`, or a
/// menu-bar / tab-bar / tool-bar position. Cancelling a non-click popup signals
/// `quit` (`src/xmenu.c:2154-2159`, `2866-2870`, `src/term.c:4193-4194`).
fn popup_menu_position_is_for_click(
    position: Value,
    symbol_mode: neovm_value::tagged::SymbolMode,
) -> bool {
    if !position.is_cons() {
        return false;
    }
    let car = position.cons_car();
    let cdr = position.cons_cdr();
    if matches!(
        car.as_symbol_name(symbol_mode),
        Some("menu-bar" | "tab-bar" | "tool-bar")
    ) {
        return false;
    }
    if cdr.is_cons() && cdr.cons_car().as_symbol_name(symbol_mode) == Some("tab-bar") {
        return false;
    }
    !car.is_cons()
}

#[doc(hidden)]
pub fn builtin_x_popup_dialog(ctx: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("x-popup-dialog", &args, 2, 3)?;
    let (frame_id, x, y) = popup_dialog_frame(ctx, args[0])?;
    validate_x_popup_dialog_contents(args[1])?;

    if !ctx.has_host_input() {
        tracing::info!("x-popup-dialog interactive: no input receiver");
        return Ok(Value::NIL);
    }
    if !ctx.has_popup_host_route() {
        tracing::info!("x-popup-dialog interactive: no display host");
        return Ok(Value::NIL);
    }

    let placement =
        neomacs_display_protocol::PopupPlacement::at(neomacs_display_protocol::Point::new(x, y));
    // Root extracted dialog result values (and position) across the hop before
    // `PopupSession::run` installs them on `specpdl`: another thread may
    // mutate `contents` and trigger GC while the worker is parked.
    match menu_surface(ctx, frame_id) {
        MenuSurface::Terminal => {
            // GNU `Fx_popup_dialog` (src/menu.c) shows the contents as the only
            // pane of an ordinary menu.
            let pane = args[1];
            let menu = Value::list(vec![pane.cons_car(), pane]);
            let resolved = super::menu::resolve_popup(ctx, menu, MenuSurface::Terminal)?;
            let menu =
                terminal_session_menu(ctx, frame_id, placement, resolved.panes(), &[args[0]])?;
            run_popup_dialog(ctx, args[0], frame_id, menu)
        }
        MenuSurface::Toolkit => {
            let Some((title, entries, values)) = popup_dialog_from_contents(args[1]) else {
                tracing::info!("x-popup-dialog interactive: malformed dialog contents");
                return Ok(Value::NIL);
            };
            let mut hop_roots = Vec::with_capacity(values.len() + 1);
            hop_roots.push(args[0]);
            hop_roots.extend_from_slice(&values);
            let selected = entries
                .iter()
                .position(|entry| entry.enabled() && !entry.separator())
                .unwrap_or(0);
            let presentation = ToolkitMenu {
                placement,
                title: Some(title),
                entries,
                selected,
            };
            let menu = toolkit_session_menu(ctx, presentation, &values, &hop_roots)?;
            run_popup_dialog(ctx, args[0], frame_id, menu)
        }
    }
}

fn run_popup_dialog(
    ctx: &mut Context,
    position: Value,
    frame_id: FrameId,
    menu: Option<SessionMenu>,
) -> EvalResult {
    let Some(menu) = menu else {
        tracing::info!("x-popup-dialog interactive: nothing to show");
        return Ok(Value::NIL);
    };
    PopupSession {
        position,
        request_id: None,
        menu,
        frame_id,
        // GNU `xw_popup_dialog` (`src/xmenu.c:2426-2429`) always signals quit
        // when the dialog is dismissed without a button choice.
        quit_on_cancel: true,
    }
    .run(ctx)
}

fn x_popup_menu_interactive(ctx: &mut Context, position: Value, menu: Value) -> EvalResult {
    let popup_position = popup_menu_position(ctx, position)?;
    let frame_id = popup_position.frame;
    let surface = menu_surface(ctx, frame_id);
    let quit_on_cancel = !popup_menu_position_is_for_click(position, ctx.symbol_mode());
    // Root POSITION across `resolve_popup`, which evaluates Lisp `:visible`,
    // `:enable`, and `:button` callbacks that may trigger GC.
    let position_root_scope = ctx.save_vm_roots();
    ctx.push_vm_frame_root(position);
    // GNU `x_popup_menu_1` decodes all three MENU shapes -- a keymap, a
    // list of keymaps, or an old-fashioned `(TITLE PANE...)` list -- for
    // both window-system and TTY frames (src/menu.c:1294-1364).
    let resolved = super::menu::resolve_popup(ctx, menu, surface);
    // `resolved` keeps its own events rooted while the hook runs.
    let prepared = resolved.and_then(|resolved| {
        run_pre_popup_menu_hook(ctx)?;
        Ok(resolved)
    });
    ctx.restore_vm_roots(position_root_scope);
    let resolved = prepared?;
    if !ctx.has_host_input() {
        tracing::info!("x-popup-menu interactive: no input receiver");
        return Ok(Value::NIL);
    }
    if !ctx.has_popup_host_route() {
        tracing::info!("x-popup-menu interactive: no display host");
        return Ok(Value::NIL);
    }

    let session = |menu| PopupSession {
        request_id: popup_position.request_id,
        position,
        menu,
        frame_id,
        quit_on_cancel,
    };
    // The resolved menu keeps the events rooted; root `position` until
    // `PopupSession::run` pushes it onto `specpdl`.
    let placement = popup_position.placement;
    match surface {
        MenuSurface::Terminal => {
            let menu =
                terminal_session_menu(ctx, frame_id, placement, resolved.panes(), &[position])?;
            match menu {
                Some(menu) => session(menu).run(ctx),
                None => Ok(Value::NIL),
            }
        }
        MenuSurface::Toolkit => {
            let rows = resolved.into_toolkit_rows(if popup_position.menu_bar_anchor {
                KeymapNames::Hidden
            } else {
                KeymapNames::Shown
            });
            let presentation = ToolkitMenu {
                placement,
                title: None,
                entries: rows.entries().to_vec(),
                selected: 0,
            };
            match toolkit_session_menu(ctx, presentation, rows.events(), &[position])? {
                Some(menu) => session(menu).run(ctx),
                None => {
                    tracing::info!("x-popup-menu interactive: no row can be shown");
                    Ok(Value::NIL)
                }
            }
        }
    }
}

/// Read one key sequence for the modal popup the way GNU's
/// `read_menu_command` does (src/keyboard.c:1690-1711): through the ordinary
/// `read_key_sequence`, seeing C-g as the ordinary quit-character KEY event.
///
/// GNU's `read_char` turns a pending C-g into that key and
/// `read_key_sequence` clears `Vquit_flag` once it consumes it
/// (src/keyboard.c:2810-2812, 11349), so the menu sees the `keyboard-quit`
/// binding -- remapped to `tty-menu-exit` by `tty-menu-navigation-map`
/// (lisp/menu-bar.el) -- and no quit signal is thrown.  The command loop gets
/// the same shape by binding `inhibit-quit` around its own read
/// (runtime/eval/command_loop.rs).  Neomacs's frontend raises `quit_requested`
/// eagerly in another thread, so without that binding the safe-point poll
/// throws out of the modal read BEFORE the C-g key is dequeued; the popup then
/// exits with the key still queued, the command loop reads it next as
/// `keyboard-quit`, and its `cmd_error` echoes "Quit".
/// Read navigation in the selected buffer and root its values across unwinding.
fn read_popup_menu_key_sequence(
    ctx: &mut Context,
    recording: KeySequenceRecording,
) -> Result<(Vec<Value>, Value), Flow> {
    let count = ctx.specpdl().len();
    ctx.try_specbind_or_unwind_to(count, neovm_value::intern::intern("inhibit-quit"), Value::T)?;
    // The keys that move through a menu are not echoed.
    ctx.try_specbind_or_unwind_to(count, intern("echo-keystrokes"), Value::fixnum(0))?;
    // GNU read_menu_command, like the command loop, follows a buffer
    // displayed by an asynchronous callback before resolving its first key.
    // Keep the other popup-reader options (including switch-frame handling).
    let read = ctx
        .read_key_sequence_with_options(neovm_value::system_vocab::input::ReadKeySequenceOptions {
            buffer_selection:
                neovm_value::system_vocab::input::KeySequenceBufferSelection::SelectedWindow,
            recording,
            ..Default::default()
        })
        .map(|(keys, binding)| (keys, binding.executed()));
    // The read result carries Lisp values; keep them in the VM root window
    // while `unbind_to` can run an unlet/debug-on-exit watcher, exactly as the
    // command loop's own read does (runtime/eval/command_loop.rs:774-790).
    let root_scope = ctx.save_vm_roots();
    if let Ok((keys, binding)) = &read {
        for key in keys.iter().copied() {
            ctx.push_vm_frame_root(key);
        }
        ctx.push_vm_frame_root(*binding);
    }
    let unwind = match read.as_ref() {
        Ok(_) => ctx.unbind_to_with_result(count, Ok(Value::NIL)),
        Err(flow) => ctx.unbind_to_with_result(count, Err(flow.clone())),
    };
    ctx.restore_vm_roots(root_scope);
    unwind?;
    read
}

/// TEST-SUPPORT-VIS (P3 port): drive the modal popup reader from the
/// re-homed regression test in neovm-core's lib tests. The production
/// `read_popup_menu_key_sequence` stays private; this facade only forwards the
/// already-public Context read surface and returns the read key sequence plus
/// its executed binding.
#[cfg(feature = "test-support")]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn read_popup_menu_key_sequence_for_test(
    ctx: &mut Context,
) -> Result<(Vec<Value>, Value), Flow> {
    read_popup_menu_key_sequence(ctx, KeySequenceRecording::WithinSequence)
}

fn popup_menu_entry_selectable(entries: &[PopupMenuEntry], index: usize) -> bool {
    entries
        .get(index)
        .is_some_and(|entry| entry.enabled() && !entry.separator())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NativePopupSelection {
    Stale,
    Cancelled,
    Entry(usize),
}

fn popup_menu_selection(
    keys: &[Value],
    expected: neomacs_display_protocol::menu::MenuToken,
) -> Option<NativePopupSelection> {
    let event = keys.first()?;
    let parts = list_to_vec(event)?;
    if !matches!(parts.len(), 2 | 4) || parts[0].as_bare_symbol_name() != Some("menu-selection") {
        return None;
    }
    if parts.len() == 4
        && (parts[2].as_fixnum()? != expected.session as i64
            || parts[3].as_fixnum()? != expected.revision as i64)
    {
        return Some(NativePopupSelection::Stale);
    }
    let index = parts[1].as_fixnum()?;
    Some(if index < 0 {
        NativePopupSelection::Cancelled
    } else {
        NativePopupSelection::Entry(usize::try_from(index).ok()?)
    })
}

fn native_popup_navigation_command(keys: &[Value]) -> Option<TtyMenuNavigationCommand> {
    let event = *keys.first()?;
    if let Some(name) = event.as_bare_symbol_name() {
        return match name {
            "down" => Some(TtyMenuNavigationCommand::TtyMenuNextItem),
            "up" => Some(TtyMenuNavigationCommand::TtyMenuPrevItem),
            "right" => Some(TtyMenuNavigationCommand::TtyMenuNextMenu),
            "left" => Some(TtyMenuNavigationCommand::TtyMenuPrevMenu),
            // Named forms of the RET/ESC characters. Since 220938220 ("preserve
            // named GUI key events") a GUI `<return>`/`<escape>` is delivered as
            // the symbol, not char 13/27, and `function-key-map` may not have
            // translated it (e.g. a raw menu read), so treat the symbol the same
            // as its control character below.
            "return" | "kp-enter" => Some(TtyMenuNavigationCommand::TtyMenuSelect),
            "escape" => Some(TtyMenuNavigationCommand::KeyboardEscapeQuit),
            _ => None,
        };
    }

    match event.as_fixnum()? {
        13 => Some(TtyMenuNavigationCommand::TtyMenuSelect),
        27 => Some(TtyMenuNavigationCommand::KeyboardEscapeQuit),
        _ => None,
    }
}

/// Take GNU's two keymap branches for an `x-popup-menu` MENU argument, and
/// report whether one of them applied.
///
/// GNU `x_popup_menu_1` (`src/menu.c:1294-1364`):
///
/// ```c
///   keymap = get_keymap (menu, 0, 0);
///   if (CONSP (keymap)) { keymap_panes (&menu, 1); ... }
///   else if (CONSP (menu) && KEYMAPP (XCAR (menu)))
///     { ... maps[i++] = keymap = get_keymap (XCAR (tem), 1, 0); ... }
///   else { title = Fcar (menu); CHECK_STRING (title); list_of_panes (Fcdr (menu)); }
/// ```
///
/// The list-of-keymaps branch resolves EVERY element with `error = 1`, so a
/// list that starts with a keymap and continues with anything else signals
/// `keymapp` on that element -- not `stringp` on the list.
fn decode_popup_menu_keymap_argument(ctx: &mut Context, menu: Value) -> Result<bool, Flow> {
    if neovm_eval::emacs_core::eval::keymap_lookup::get_keymap_in_runtime(ctx, &menu, false, false)?
        .is_truthy()
    {
        return Ok(true);
    }
    if menu.is_cons()
        && neovm_eval::emacs_core::eval::keymap_lookup::get_keymap_in_runtime(
            ctx,
            &menu.cons_car(),
            false,
            false,
        )?
        .is_truthy()
    {
        let mut rest = menu;
        while rest.is_cons() {
            neovm_eval::emacs_core::eval::keymap_lookup::get_keymap_in_runtime(
                ctx,
                &rest.cons_car(),
                true,
                false,
            )?;
            rest = rest.cons_cdr();
        }
        return Ok(true);
    }
    Ok(false)
}

/// Run `x-pre-popup-menu-hook`, as GNU `x_popup_menu_1` does once the menu is
/// decoded (`src/menu.c:1393`): also for an empty menu, and for a frame that
/// cannot show one. An error in the hook ends the call. On a text terminal
/// `tooltip-hide` clears the echo area here, which the menu then may cover.
fn run_pre_popup_menu_hook(ctx: &mut Context) -> Result<(), Flow> {
    ctx.run_hook_if_bound("x-pre-popup-menu-hook").map(drop)
}

/// Signal what GNU signals while it decodes POSITION and MENU, for a session
/// that cannot show the menu.
fn validate_popup_menu(ctx: &mut Context, position: &Value, menu: &Value) -> Result<(), Flow> {
    // GNU `x_popup_menu_1` handles t before decoding list/event positions:
    // it means "use the current mouse position".  The initial batch frame
    // cannot display a menu, but GNU still validates the menu descriptor and
    // then returns nil rather than rejecting the documented sentinel.
    if *position != Value::T {
        decode_popup_position(ctx, *position)?;
    }

    // GNU decodes MENU in three branches (`src/menu.c:1294-1364`), and only the
    // last one requires a string title.  A keymap, or a list of keymaps, is
    // turned into panes by `keymap_panes` and carries its title in the keymap
    // prompt, so `CHECK_STRING (title)` never runs for it.  `imenu` reaches
    // exactly that branch: `imenu--mouse-menu` builds a keymap and
    // `popup-menu` hands it over as `(indirect-function map)`.
    if decode_popup_menu_keymap_argument(ctx, *menu)? {
        return Ok(());
    }

    // The remaining branch is GNU's "old-fashioned menu":
    // MENU = (TITLE . REST), REST either nil or (PANE . _)
    // PANE = (PANE-TITLE . PANE-ITEMS)
    if menu.is_nil() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), Value::NIL],
        ));
    }

    let (title, rest) = if menu.is_cons() {
        (menu.cons_car(), menu.cons_cdr())
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), *menu],
        ));
    };

    if !title.is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), title],
        ));
    }

    if rest.is_nil() {
        return Ok(());
    }

    let pane = if rest.is_cons() {
        rest.cons_car()
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), rest],
        ));
    };

    let (pane_title, pane_items) = if pane.is_cons() {
        (pane.cons_car(), pane.cons_cdr())
    } else if pane.is_nil() {
        (Value::NIL, Value::NIL)
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), pane],
        ));
    };

    if !pane_title.is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), pane_title],
        ));
    }

    if !pane_items.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), pane_items],
        ));
    }

    Ok(())
}

/// (x-popup-menu POSITION MENU) -> selected event, nil, or GNU-compatible error.
#[doc(hidden)]
pub fn builtin_x_popup_menu(ctx: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("x-popup-menu", &args, 2)?;
    // `init_raw_keybuf_count ()` (src/menu.c:1479).
    ctx.restart_raw_keys();
    popup_menu(ctx, args[0], args[1])
}

/// GNU `x_popup_menu_1` (src/menu.c:1129): the menu of `x-popup-menu` and of
/// a key sequence that a mouse event started.  The second keeps the raw keys
/// that it has read.
#[doc(hidden)]
pub fn popup_menu(ctx: &mut Context, position: Value, menu: Value) -> EvalResult {
    if ctx.has_popup_host_route() && ctx.has_host_input() && !position.is_nil() {
        // Every MENU shape GNU accepts is decoded (and validated) by the
        // interactive path now; the batch entry below remains the
        // no-display/no-input validator, where GNU still builds the menu
        // data but has no frame to show it on.
        return x_popup_menu_interactive(ctx, position, menu);
    }

    if position.is_nil() {
        return Ok(Value::NIL);
    }
    validate_popup_menu(ctx, &position, &menu)?;
    run_pre_popup_menu_hook(ctx)?;
    Ok(Value::NIL)
}

/// Validate an optional `TERMINAL` argument the way GNU `check_x_display_info`
/// (`src/xfns.c:172-205`, emacs-31.1) does:
/// - omitted / `nil`: succeeds when the selected frame is a live X/Neo GUI
///   frame or an open X/Neo display connection exists; otherwise signals
///   `"X windows are not in use or not initialized"`.
/// - live terminal handle: succeeds when the terminal's window system is
///   X/Neo GUI; signals `"Terminal N is not an X display"` for live non-X
///   terminals and `(wrong-type-argument terminal-live-p OBJECT)` for dead ones.
/// - string: succeeds when it names an open X/Neo display connection in the
///   terminal registry; otherwise signals `"Display NAME can’t be opened"`.
/// - live frame: succeeds when that frame's window system is X/Neo GUI;
///   otherwise signals `"Window system frame should be used"`.
/// - anything else: signals `(wrong-type-argument frame-live-p OBJECT)`.
#[cfg_attr(windows, allow(dead_code))]
fn check_x_display_info_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    terminal: Option<&Value>,
) -> Result<(), Flow> {
    match terminal {
        None => {
            // GNU `check_x_display_info (Qnil)`: the selected X frame's
            // display, else any open one (`src/xfns.c:176-186`).
            if DisplayConnection::is_open(eval) {
                Ok(())
            } else {
                Err(x_windows_not_initialized_error())
            }
        }
        Some(v) if v.is_nil() => {
            // GNU `check_x_display_info (Qnil)`: the selected X frame's
            // display, else any open one (`src/xfns.c:176-186`).
            if DisplayConnection::is_open(eval) {
                Ok(())
            } else {
                Err(x_windows_not_initialized_error())
            }
        }
        Some(display) if is_terminal_handle(display) => {
            let live = builtin_terminal_live_p(eval, std::slice::from_ref(display))?;
            if gui_window_system_active_value(live) {
                Ok(())
            } else if live.is_nil() {
                Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("terminal-live-p"), *display],
                ))
            } else if let Some(err) = terminal_not_x_display_error(display) {
                Err(err)
            } else {
                Err(invalid_get_device_terminal_error(display))
            }
        }
        Some(display) if display.is_string() => {
            let name = display_string_text(display).expect("checked string");
            if crate::emacs_core::terminal::pure::graphical_display_names()
                .iter()
                .any(|live| live == &name)
            {
                Ok(())
            } else {
                Err(signal(
                    "error",
                    vec![Value::string(format!("Display {name} can’t be opened"))],
                ))
            }
        }
        Some(display) if live_frame_designator_p(eval, display) => {
            if frame_window_system_symbol(eval, Some(display))?
                .is_some_and(gui_window_system_active_value)
            {
                Ok(())
            } else {
                Err(x_window_system_frame_error())
            }
        }
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *other],
        )),
    }
}

/// (x-synchronize ON &optional TERMINAL) -> nil on live X11/W32 displays.
///
/// Matches GNU `Fx_synchronize`:
/// - `src/xfns.c:7705-7724` (emacs-31.1): validates `TERMINAL` via
///   `check_x_display_info` and returns `nil`. Neomacs renders via winit/wgpu
///   rather than Xlib, so there is no Xlib request buffer to toggle.
/// - `src/w32fns.c:7266-7271` (emacs-31.1): defined as a no-op returning `nil`.
/// - Unbound on macOS (`nsfns.m`), enforced by `#[cfg(not(target_os = "macos"))]`
///   registration and `mac_x11_subrs_ratchet_test`.
#[doc(hidden)]
pub fn builtin_x_synchronize(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("x-synchronize", &args, 1, 2)?;
    #[cfg(windows)]
    {
        let _ = eval;
        Ok(Value::NIL)
    }
    #[cfg(not(windows))]
    {
        check_x_display_info_eval(eval, args.get(1))?;
        Ok(Value::NIL)
    }
}

/// (x-translate-coordinates DISPLAY X Y &optional FRAME SOURCE-FRAME) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_translate_coordinates(args: &[Value]) -> EvalResult {
    expect_args_range("x-translate-coordinates", &args, 1, 6)?;
    Err(x_display_query_first_arg_error(&args[0]))
}

/// (x-register-dnd-atom ATOM &optional OLD-ATOM) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_register_dnd_atom(args: &[Value]) -> EvalResult {
    expect_args_range("x-register-dnd-atom", &args, 1, 2)?;
    Err(x_window_system_frame_error())
}

/// (x-export-frames &optional FRAME TYPE) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_export_frames(args: &[Value]) -> EvalResult {
    expect_max_args("x-export-frames", &args, 2)?;
    match args.first() {
        None => Err(x_window_system_frame_error()),
        Some(frame) if frame.is_nil() || frame.is_frame() => Err(x_window_system_frame_error()),
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *other],
        )),
    }
}

/// (x-focus-frame FRAME &optional NO-ACTIVATE) -> nil for live GUI frames.
#[doc(hidden)]
pub fn builtin_x_focus_frame(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("x-focus-frame", &args, 1, 2)?;
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let fid = super::window_cmds::resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    if eval
        .frame_manager()
        .get(fid)
        .and_then(|frame| frame.effective_window_system())
        .is_some_and(gui_window_system_active_value)
    {
        // GNU calls the terminal's `focus_frame_hook` here
        // (`src/frame.c:3767`); the win32 hook activates the frame window
        // (`src/w32term.c:7386`). Selection alone leaves the OS focus where it
        // was, which is what broke `other-frame`.
        let no_activate = args.get(1).is_some_and(|value| value.is_truthy());
        let root_fid = eval.frame_manager().root_frame_id(fid).unwrap_or(fid);
        let has_child_frames = eval.frame_manager().has_child_frames(fid);
        let target = if root_fid == fid {
            neovm_eval::emacs_core::eval::frame_host::FrameFocusTarget::TopLevel { frame: fid.0 }
        } else {
            neovm_eval::emacs_core::eval::frame_host::FrameFocusTarget::Child {
                root_frame: root_fid.0,
                child_frame: fid.0,
            }
        };
        // GNU `x-focus-frame' also moves the X input focus to the frame's X
        // window. A window manager (EXWM) reparents that window and then
        // relies on this call to route keyboard input to the frame, so a
        // no-op here leaves the frame without key events.
        let x_display = eval
            .frame_manager()
            .get(root_fid)
            .and_then(|frame| frame.display_identity().x_display())
            .map(str::to_owned);
        // On X11 the host activation sends `_NET_ACTIVE_WINDOW`. NOACTIVATE
        // must not: GNU's `x-focus-frame' with NOACTIVATE only sets input
        // focus. EXWM handles `_NET_ACTIVE_WINDOW' for a workspace frame by
        // calling `(x-focus-frame frame t)', so sending it here would feed
        // straight back into EXWM and loop forever.
        //
        // When focusing a child frame (or a parent frame that owns child
        // frames) with NOACTIVATE on X11, still update logical input focus in
        // the render thread via `LogicalOnly`, which never calls
        // `Window::focus_window()` / `_NET_ACTIVE_WINDOW`.
        let activation = if x_display.is_some() && no_activate {
            neovm_eval::emacs_core::eval::frame_host::FrameFocusActivation::LogicalOnly
        } else if no_activate {
            neovm_eval::emacs_core::eval::frame_host::FrameFocusActivation::ActivateNoRaise
        } else {
            neovm_eval::emacs_core::eval::frame_host::FrameFocusActivation::Activate
        };
        let skip_x11_top_level_no_activate =
            x_display.is_some() && no_activate && root_fid == fid && !has_child_frames;
        if !skip_x11_top_level_no_activate {
            // Where the display host is: main directly, a hosted worker over
            // the host-service hop (S3b.1 class 2).
            eval.frame_host(
                neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::Focus {
                    target,
                    activation,
                },
            )?;
        }
        if let Some(display) = x_display
            && let Some((window, _)) = eval.native_x11_window_ids_where_hosted(root_fid)?
            && let Err(error) = x11_compat::focus_window(&display, window as u32)
        {
            return Err(x11_signal(error));
        }
        Ok(Value::NIL)
    } else {
        Err(x_window_system_frame_error())
    }
}

/// (x-get-clipboard) -> nil in batch/no-X context.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_x_get_clipboard(args: &[Value]) -> EvalResult {
    expect_args("x-get-clipboard", &args, 0)?;
    Ok(Value::NIL)
}

/// (x-get-modifier-masks &optional DISPLAY) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_get_modifier_masks(args: &[Value]) -> EvalResult {
    expect_max_args("x-get-modifier-masks", &args, 1)?;
    match args.first() {
        None => Err(x_windows_not_initialized_error()),
        Some(display) if display.is_nil() => Err(x_windows_not_initialized_error()),
        Some(v) if v.is_frame() => Err(x_window_system_frame_error()),
        Some(display) => Err(x_display_query_first_arg_error(display)),
    }
}

/// (x-hide-tip) -> nil in batch/no-X context.
///
/// The live subr is `builtin_x_hide_tip_eval`; this stub only pins the
/// batch-context contract in the tests.
#[cfg(test)]
pub(crate) fn builtin_x_hide_tip(args: &[Value]) -> EvalResult {
    expect_args("x-hide-tip", &args, 0)?;
    Ok(Value::NIL)
}

/// (x-show-tip STRING &optional FRAME PARMS TIMEOUT DX DY) -> error in batch/no-X context.
///
/// The live subr is `builtin_x_show_tip_eval`; this stub only pins the
/// batch-context contract in the tests.
#[cfg(test)]
pub(crate) fn builtin_x_show_tip(args: &[Value]) -> EvalResult {
    expect_args_range("x-show-tip", &args, 1, 6)?;
    if !args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    }
    Err(x_window_system_frame_error())
}

/// (x-internal-focus-input-context FRAME) -> nil in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_internal_focus_input_context(args: &[Value]) -> EvalResult {
    expect_args("x-internal-focus-input-context", &args, 1)?;
    Ok(Value::NIL)
}

/// (x-wm-set-size-hint &optional FRAME) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_wm_set_size_hint(args: &[Value]) -> EvalResult {
    expect_max_args("x-wm-set-size-hint", &args, 1)?;
    match args.first() {
        None => Err(x_window_system_frame_error()),
        Some(frame) if frame.is_nil() => Err(x_window_system_frame_error()),
        Some(v) if v.is_frame() => Err(x_window_system_frame_error()),
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *other],
        )),
    }
}

/// (x-backspace-delete-keys-p &optional FRAME) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_backspace_delete_keys_p(args: &[Value]) -> EvalResult {
    expect_max_args("x-backspace-delete-keys-p", args, 1)?;
    if let Some(frame) = args.first() {
        expect_optional_window_system_frame_arg(frame)?;
    }
    Err(x_window_system_frame_error())
}

/// `(x-backspace-delete-keys-p &optional FRAME)` with an evaluator context.
///
/// Live X11 frames ask the X server's keyboard map, matching GNU's query.
/// Non-X and batch contexts keep the "Window system frame should be used"
/// error shape. `normal-erase-is-backspace-setup-frame` reaches this during
/// startup as soon as `window-system` reports `x`, so it must not error.
#[doc(hidden)]
pub fn builtin_x_backspace_delete_keys_p_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("x-backspace-delete-keys-p", &args, 1)?;
    if let Some(display) = gui_x_display_for_frame(eval, args.first()) {
        // A live X11 frame already exists; if the auxiliary query connection
        // cannot answer, assume the standard modern X keyboard (both keys).
        let present = x11_compat::has_backspace_and_delete_keys(&display).unwrap_or(true);
        return Ok(Value::bool_val(present));
    }
    builtin_x_backspace_delete_keys_p(args)
}

/// (x-family-fonts &optional FAMILY FRAME) -> nil in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_family_fonts(args: &[Value]) -> EvalResult {
    expect_max_args("x-family-fonts", &args, 2)?;
    if let Some(frame) = args.get(1) {
        expect_optional_window_system_frame_arg(frame)?;
    }
    if let Some(family) = args.first()
        && !family.is_nil()
        && !family.is_string()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *family],
        ));
    }
    Ok(Value::NIL)
}

/// (x-get-atom-name ATOM &optional FRAME) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_get_atom_name(args: &[Value]) -> EvalResult {
    expect_args_range("x-get-atom-name", &args, 1, 2)?;
    if let Some(frame) = args.get(1) {
        expect_optional_window_system_frame_arg(frame)?;
    }
    Err(x_window_system_frame_error())
}

/// (x-get-atom-name ATOM &optional FRAME) with an evaluator context.
///
/// A live X11 frame transparently queries the server; all other contexts keep
/// GNU's "Window system frame should be used" shape.
#[doc(hidden)]
pub fn builtin_x_get_atom_name_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("x-get-atom-name", &args, 1, 2)?;
    if let Some(frame) = args.get(1) {
        expect_optional_window_system_frame_arg(frame)?;
    }
    if let Some(display) = gui_x_display_for_frame(eval, args.get(1)) {
        let Some(atom) = args[0].as_int() else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("integerp"), args[0]],
            ));
        };
        let atom = u32::try_from(atom).unwrap_or(0);
        return match x11_compat::atom_name(&display, atom) {
            Ok(Some(name)) => Ok(name.into_value_by_content()),
            Ok(None) => Ok(Value::NIL),
            Err(error) => Err(x11_signal(error)),
        };
    }
    Err(x_window_system_frame_error())
}

#[doc(hidden)]
pub fn builtin_x_get_resource(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("x-get-resource", &args, 2, 4)?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    for (index, value) in args.iter().enumerate() {
        if !value.is_string() && (index < 2 || !value.is_nil()) {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), *value],
            ));
        }
    }
    let component = args.get(2).filter(|value| !value.is_nil());
    let subclass = args.get(3).filter(|value| !value.is_nil());
    if component.is_some() != subclass.is_some() {
        return Err(signal(
            "error",
            vec![Value::string(
                "x-get-resource: must specify both COMPONENT and SUBCLASS or neither",
            )],
        ));
    }
    let mut name = dynamic_or_global_symbol_value_fixed(eval, WellKnown::XResourceName)
        .and_then(|value| display_string_text(&value))
        .unwrap_or_else(|| "emacs".into());
    name = super::display_host::GuiResourceQuery::normalize_instance_name(&name);
    let mut class = dynamic_or_global_symbol_value_fixed(eval, WellKnown::XResourceClass)
        .and_then(|value| display_string_text(&value))
        .unwrap_or_else(|| "Emacs".into());
    eval.assign("x-resource-name", Value::string(&name));
    eval.assign("x-resource-class", Value::string(&class));
    class.push('.');
    class.push_str(&display_string_text(&args[1]).expect("validated string"));
    if let (Some(component), Some(subclass)) = (component, subclass) {
        name.push('.');
        name.push_str(&display_string_text(component).expect("validated string"));
        class.push('.');
        class.push_str(&display_string_text(subclass).expect("validated string"));
    }
    name.push('.');
    name.push_str(&display_string_text(&args[0]).expect("validated string"));
    let query = super::display_host::GuiResourceQuery {
        name,
        class,
        inhibit_native: dynamic_or_global_symbol_value_fixed(eval, WellKnown::InhibitXResources)
            .is_some_and(|value| value.is_truthy()),
    };
    Ok(eval
        .platform_gui_resource(query)?
        .filter(|value| !value.is_empty())
        .map_or(Value::NIL, Value::string))
}

#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_get_resource(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("ns-get-resource", &args, 2)?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    let name = display_string_text(&args[1]).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[1]],
        )
    })?;
    // GNU ignores OWNER and preserves empty strings in this direct getter.
    Ok(eval
        .platform_ns_resource(name)?
        .map_or(Value::NIL, Value::string))
}

#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_set_resource(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("ns-set-resource", &args, 3)?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    let name = display_string_text(&args[1]).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[1]],
        )
    })?;
    let value = if args[2].is_nil() {
        None
    } else {
        Some(display_string_text(&args[2]).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), args[2]],
            )
        })?)
    };
    eval.platform_set_ns_resource(name, value)?;
    Ok(Value::NIL)
}

/// Map the Lisp `ON` argument of `ns-hide-emacs` (`src/nsfns.m:2171-2201`)
/// to its typed application visibility action.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn classify_ns_hide_emacs_arg(
    on: Value,
) -> neomacs_display_protocol::NsApplicationHideAction {
    use neomacs_display_protocol::NsApplicationHideAction;
    if on.is_nil() {
        NsApplicationHideAction::Unhide
    } else if on == Value::symbol("activate") {
        NsApplicationHideAction::Activate
    } else if on == Value::symbol("activate-front") {
        NsApplicationHideAction::ActivateFront
    } else {
        NsApplicationHideAction::Hide
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_hide_others(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("ns-hide-others", &args, 0)?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    eval.platform_ns_hide_application(
        neomacs_display_protocol::NsApplicationHideAction::HideOthers,
    )?;
    Ok(Value::NIL)
}

#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_hide_emacs(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("ns-hide-emacs", &args, 1)?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    let action = classify_ns_hide_emacs_arg(args[0]);
    eval.platform_ns_hide_application(action)?;
    Ok(Value::NIL)
}

#[cfg(any(target_os = "macos", test))]
fn expand_leading_tilde(path: &str) -> String {
    if path == "~" {
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
        {
            return home;
        }
    } else if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return format!("{}/{}", home.trim_end_matches('/'), rest);
    }
    path.to_owned()
}

/// Build the typed [`neomacs_display_protocol::NsFilePanelRequest`] from
/// `ns-read-file-name` Lisp arguments, matching GNU `src/nsfns.m:1758-1840`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn build_ns_file_panel_request(
    prompt: Value,
    dir: Option<Value>,
    mustmatch: Option<Value>,
    init: Option<Value>,
    dir_only_p: Option<Value>,
    default_directory: Option<&str>,
) -> neomacs_display_protocol::NsFilePanelRequest {
    use neomacs_display_protocol::{NsFilePanelKind, NsFilePanelRequest};

    let dir_only = dir_only_p.is_some_and(|v| !v.is_nil());
    let must_match = mustmatch.is_some_and(|v| !v.is_nil());
    let kind = if dir_only {
        NsFilePanelKind::OpenDirectory
    } else if must_match {
        NsFilePanelKind::OpenFile
    } else {
        NsFilePanelKind::Save
    };

    let prompt_str = prompt
        .is_string()
        .then(|| display_string_text(&prompt))
        .flatten();

    let raw_dir = dir
        .filter(|v| v.is_string())
        .and_then(|v| display_string_text(&v))
        .or_else(|| default_directory.map(str::to_owned));
    let directory = raw_dir.map(|d| expand_leading_tilde(&d));

    let initial_name = init
        .filter(|v| v.is_string())
        .and_then(|v| display_string_text(&v))
        .and_then(|raw_init| {
            let expanded = expand_leading_tilde(&raw_init);
            let check_path = if std::path::Path::new(&expanded).is_absolute() {
                std::path::PathBuf::from(&expanded)
            } else if let Some(ref base) = directory {
                std::path::Path::new(base).join(&expanded)
            } else {
                std::path::PathBuf::from(&expanded)
            };
            if check_path.is_dir() {
                None
            } else {
                std::path::Path::new(&raw_init)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            }
        });

    NsFilePanelRequest {
        kind,
        prompt: prompt_str,
        directory,
        initial_name,
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_read_file_name(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("ns-read-file-name", &args, 1, 5)?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    let default_dir = eval
        .eval_symbol_by_id(neovm_value::intern::intern("default-directory"))
        .ok()
        .and_then(|v| display_string_text(&v));
    let request = build_ns_file_panel_request(
        args[0],
        args.get(1).copied(),
        args.get(2).copied(),
        args.get(3).copied(),
        args.get(4).copied(),
        default_dir.as_deref(),
    );
    let result = eval.platform_ns_read_file_name(request)?;
    Ok(result.map_or(Value::NIL, Value::string))
}

#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_popup_color_panel(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_max_args("ns-popup-color-panel", &args, 1)?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    eval.platform_ns_show_panel(neomacs_display_protocol::NsPanelKind::ColorPanel)?;
    Ok(Value::NIL)
}

#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_show_character_palette(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("ns-show-character-palette", &args, 0)?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    eval.platform_ns_show_panel(neomacs_display_protocol::NsPanelKind::CharacterPalette)?;
    Ok(Value::NIL)
}

#[cfg(target_os = "macos")]
fn checked_ns_string(value: Value) -> Result<String, Flow> {
    display_string_text(&value).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), value],
        )
    })
}

/// `(x-select-font &optional FRAME IGNORED)`, GNU `src/nsfns.m:1688`.
#[cfg(target_os = "macos")]
pub(crate) fn builtin_x_select_font(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_max_args("x-select-font", args, 2)?;
    let frame = crate::emacs_core::font::WindowSystemFrame::decode(eval, args.first())?.id();
    let size = eval
        .frame_manager()
        .get(frame)
        .map_or(0.0, |frame| f64::from(frame.font_pixel_size));
    let mode = eval.symbol_mode();
    let mut attribute = |name| {
        crate::emacs_core::xfaces::builtin_internal_get_lisp_face_attribute(
            eval,
            &[
                Value::symbol("default"),
                Value::keyword(name),
                Value::make_frame(frame.0),
            ],
        )
    };
    let weight = attribute(":weight")?
        .as_symbol_name(mode)
        .and_then(neovm_value::display_vocab::FontWeight::from_symbol)
        .map_or(
            neomacs_display_protocol::NsFontWeight::Normal,
            ns_font_weight_from_vocab,
        );
    let slant = attribute(":slant")?
        .as_symbol_name(mode)
        .and_then(neovm_value::display_vocab::FontSlant::from_symbol)
        .map_or(
            neomacs_display_protocol::NsFontSlant::Normal,
            ns_font_slant_from_vocab,
        );
    let width = attribute(":width")?
        .as_symbol_name(mode)
        .and_then(neovm_value::display_vocab::FontWidth::from_symbol)
        .map_or(
            neomacs_display_protocol::NsFontWidth::Normal,
            ns_font_width_from_vocab,
        );
    let request = neomacs_display_protocol::NsFontRequest {
        family: display_string_text(&attribute(":family")?).unwrap_or_default(),
        size,
        weight,
        slant,
        width,
    };
    match eval.platform_ns_select_font(request)? {
        Some(font) => crate::emacs_core::font::font_spec(&ns_font_spec_arguments(font)),
        // GNU `quit ()`.
        None => Err(signal("quit", vec![])),
    }
}

#[cfg(target_os = "macos")]
fn ns_font_weight_from_vocab(
    weight: neovm_value::display_vocab::FontWeight,
) -> neomacs_display_protocol::NsFontWeight {
    use neomacs_display_protocol::NsFontWeight;
    use neovm_value::display_vocab::FontWeight;
    match weight {
        FontWeight::Thin => NsFontWeight::Thin,
        FontWeight::UltraLight
        | FontWeight::Ultralight
        | FontWeight::ExtraLight
        | FontWeight::Extralight => NsFontWeight::UltraLight,
        FontWeight::Light => NsFontWeight::Light,
        FontWeight::SemiLight | FontWeight::Semilight | FontWeight::Demilight => {
            NsFontWeight::SemiLight
        }
        FontWeight::Regular | FontWeight::Normal | FontWeight::Unspecified | FontWeight::Book => {
            NsFontWeight::Normal
        }
        FontWeight::Medium => NsFontWeight::Medium,
        FontWeight::SemiBold
        | FontWeight::Semibold
        | FontWeight::Demibold
        | FontWeight::DemiBold
        | FontWeight::Demi => NsFontWeight::SemiBold,
        FontWeight::Bold => NsFontWeight::Bold,
        FontWeight::ExtraBold
        | FontWeight::Extrabold
        | FontWeight::UltraBold
        | FontWeight::Ultrabold => NsFontWeight::ExtraBold,
        FontWeight::Black | FontWeight::Heavy => NsFontWeight::Black,
        FontWeight::UltraHeavy | FontWeight::Ultraheavy => NsFontWeight::UltraHeavy,
    }
}

#[cfg(target_os = "macos")]
fn ns_font_slant_from_vocab(
    slant: neovm_value::display_vocab::FontSlant,
) -> neomacs_display_protocol::NsFontSlant {
    use neomacs_display_protocol::NsFontSlant;
    use neovm_value::display_vocab::FontSlant;
    match slant {
        FontSlant::Normal => NsFontSlant::Normal,
        FontSlant::Italic => NsFontSlant::Italic,
        FontSlant::Oblique => NsFontSlant::Oblique,
        FontSlant::ReverseItalic => NsFontSlant::ReverseItalic,
        FontSlant::ReverseOblique => NsFontSlant::ReverseOblique,
    }
}

#[cfg(target_os = "macos")]
fn ns_font_width_from_vocab(
    width: neovm_value::display_vocab::FontWidth,
) -> neomacs_display_protocol::NsFontWidth {
    use neomacs_display_protocol::NsFontWidth;
    use neovm_value::display_vocab::FontWidth;
    match width {
        FontWidth::UltraCondensed => NsFontWidth::UltraCondensed,
        FontWidth::ExtraCondensed => NsFontWidth::ExtraCondensed,
        FontWidth::Condensed => NsFontWidth::Condensed,
        FontWidth::SemiCondensed => NsFontWidth::SemiCondensed,
        FontWidth::Normal => NsFontWidth::Normal,
        FontWidth::SemiExpanded => NsFontWidth::SemiExpanded,
        FontWidth::Expanded => NsFontWidth::Expanded,
        FontWidth::ExtraExpanded => NsFontWidth::ExtraExpanded,
        FontWidth::UltraExpanded => NsFontWidth::UltraExpanded,
    }
}

/// The `font-spec' arguments for FONT: GNU `ns_font_desc_to_font_spec`
/// (`src/nsterm.m:6888`). A trait with a number wins over the symbolic one.
#[cfg(target_os = "macos")]
fn ns_font_spec_arguments(font: neomacs_display_protocol::NsFontChoice) -> [Value; 10] {
    let width = match font.width {
        Some(width) if width > 0.0 => Some("expanded"),
        Some(width) if width < 0.0 => Some("condensed"),
        Some(_) => Some("normal"),
        None if font.condensed => Some("condensed"),
        None if font.expanded => Some("expanded"),
        None => None,
    };
    let slant = match font.slant {
        Some(slant) if slant > 0.0 => Some("italic"),
        Some(slant) if slant < 0.0 => Some("reverse-italic"),
        Some(_) => Some("normal"),
        None => font.italic.then_some("italic"),
    };
    let weight = match font.weight {
        Some(weight) if weight >= 0.4 => Some("bold"),
        Some(weight) if weight >= 0.24 => Some("medium"),
        Some(weight) if weight >= 0.0 => Some("normal"),
        Some(weight) if weight >= -0.24 => Some("semi-light"),
        Some(_) => Some("light"),
        None => font.bold.then_some("bold"),
    };
    let symbol = |name: Option<&'static str>| name.map_or(Value::NIL, Value::symbol);
    [
        Value::keyword(":width"),
        symbol(width),
        Value::keyword(":slant"),
        symbol(slant),
        Value::keyword(":weight"),
        symbol(weight),
        Value::keyword(":size"),
        Value::make_float(font.size),
        Value::keyword(":family"),
        font.family.map_or(Value::NIL, Value::string),
    ]
}

/// `(ns-badge BADGE)`, GNU `src/nsfns.m:3779`. Without a window GNU sends the
/// request to a nil `NSApp`, so it has no effect and no error.
#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_badge(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("ns-badge", args, 1)?;
    let label = if args[0].is_nil() {
        None
    } else {
        Some(checked_ns_string(args[0])?)
    };
    eval.platform_ns_dock(neomacs_display_protocol::NsDockRequest::Badge(label))?;
    Ok(Value::NIL)
}

/// `(ns-request-user-attention URGENCY)`, GNU `src/nsfns.m:3802`. Anything
/// but the two known symbols cancels the outstanding request, as nil does.
#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_request_user_attention(eval: &mut Context, args: &[Value]) -> EvalResult {
    use neomacs_display_protocol::{NsAttentionUrgency, NsDockRequest};
    expect_args("ns-request-user-attention", args, 1)?;
    let urgency = if args[0] == Value::symbol("informational") {
        Some(NsAttentionUrgency::Informational)
    } else if args[0] == Value::symbol("critical") {
        Some(NsAttentionUrgency::Critical)
    } else {
        None
    };
    eval.platform_ns_dock(NsDockRequest::Attention(urgency))?;
    Ok(Value::NIL)
}

/// `(ns-progress-indicator PROGRESS)`, GNU `src/nsfns.m:3832`. Anything but a
/// float from 0 to 1 hides the indicator, as nil does.
#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_progress_indicator(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("ns-progress-indicator", args, 1)?;
    let fraction = args[0]
        .as_float()
        .filter(|fraction| (0.0..=1.0).contains(fraction));
    eval.platform_ns_dock(neomacs_display_protocol::NsDockRequest::Progress(fraction))?;
    Ok(Value::NIL)
}

/// `(ns-list-services)`, GNU `src/nsfns.m:2331`: macOS stopped listing them in
/// 10.6, and the Cocoa build returns nil.
#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_list_services(args: &[Value]) -> EvalResult {
    expect_args("ns-list-services", args, 0)?;
    Ok(Value::NIL)
}

/// `(ns-perform-service SERVICE SEND)`, GNU `src/nsfns.m:2356`.
#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_perform_service(eval: &mut Context, args: &[Value]) -> EvalResult {
    use neomacs_display_protocol::NsServiceResult;
    expect_args("ns-perform-service", args, 2)?;
    let service = checked_ns_string(args[0])?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    let send = if args[1].is_nil() {
        None
    } else {
        Some(checked_ns_string(args[1])?)
    };
    match eval.platform_ns_perform_service(service, send)? {
        NsServiceResult::Text(text) => Ok(Value::string(text)),
        NsServiceResult::NoText => Ok(Value::NIL),
        NsServiceResult::Unavailable => {
            Err(signal("quit", vec![Value::string("service not available")]))
        }
    }
}

/// `(ns-do-applescript SCRIPT)`, GNU `src/nsfns.m:2454`.
#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_do_applescript(eval: &mut Context, args: &[Value]) -> EvalResult {
    use neomacs_display_protocol::NsAppleScriptValue;
    expect_args("ns-do-applescript", args, 1)?;
    let source = checked_ns_string(args[0])?;
    // GNU `check_window_system (NULL)`.
    DisplayConnection::require(eval)?;
    Ok(match eval.platform_ns_run_applescript(source)? {
        NsAppleScriptValue::Nothing => Value::NIL,
        NsAppleScriptValue::Text(text) => Value::string(text),
        NsAppleScriptValue::Number(number) => Value::fixnum(i64::from(number)),
        NsAppleScriptValue::Other => Value::T,
    })
}
#[doc(hidden)]
pub fn builtin_x_list_fonts(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("x-list-fonts", &args, 1, 5)?;
    // GNU `check_window_system (NULL)`: any open display, not the selected
    // frame's kind (xfaces.c:Fx_list_fonts).
    DisplayConnection::require(eval)?;
    super::font::x_list_fonts(eval, args)
}

/// (x-parse-geometry STRING) -> alist or nil.
#[doc(hidden)]
pub fn builtin_x_parse_geometry(args: &[Value]) -> EvalResult {
    expect_args("x-parse-geometry", &args, 1)?;
    match args[0].kind() {
        ValueKind::String => {
            let spec = display_string_text(&args[0]).expect("checked string");
            Ok(parse_x_geometry(&spec).unwrap_or(Value::NIL))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )),
    }
}

/// (x-change-window-property PROPERTY VALUE &optional FRAME TYPE FORMAT OUTER-P DELETE-P)
/// -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_change_window_property(args: &[Value]) -> EvalResult {
    expect_args_range("x-change-window-property", &args, 2, 7)?;
    if let Some(frame) = args.get(2) {
        expect_optional_window_system_frame_arg(frame)?;
    }
    Err(x_window_system_frame_error())
}

/// (x-delete-window-property PROPERTY &optional FRAME TYPE) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_delete_window_property(args: &[Value]) -> EvalResult {
    expect_args_range("x-delete-window-property", &args, 1, 3)?;
    if let Some(frame) = args.get(1) {
        expect_optional_window_system_frame_arg(frame)?;
    }
    Err(x_window_system_frame_error())
}

/// (x-disown-selection-internal SELECTION &optional TYPE FRAME) -> nil.
#[doc(hidden)]
pub fn builtin_x_disown_selection_internal(args: &[Value]) -> EvalResult {
    expect_args_range("x-disown-selection-internal", &args, 1, 3)?;
    Ok(Value::NIL)
}

/// (x-get-local-selection &optional SELECTION TYPE) -> nil/error.
#[doc(hidden)]
pub fn builtin_x_get_local_selection(args: &[Value]) -> EvalResult {
    expect_max_args("x-get-local-selection", &args, 2)?;
    let selection = args.first().cloned().unwrap_or(Value::NIL);
    if !selection.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), selection],
        ));
    }
    Ok(Value::NIL)
}

/// (x-get-selection-internal SELECTION TYPE &optional DATA-TYPE FRAME)
/// -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_get_selection_internal(args: &[Value]) -> EvalResult {
    expect_args_range("x-get-selection-internal", &args, 2, 4)?;
    Err(x_selection_unavailable_error())
}

/// (x-own-selection-internal SELECTION VALUE &optional FRAME)
/// -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_own_selection_internal(args: &[Value]) -> EvalResult {
    expect_args_range("x-own-selection-internal", &args, 2, 3)?;
    Err(x_selection_unavailable_error())
}

/// (gui-get-selection &optional TYPE DATA-TYPE) -> nil.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_gui_get_selection(args: &[Value]) -> EvalResult {
    expect_max_args("gui-get-selection", &args, 2)?;
    Ok(Value::NIL)
}

/// (gui-get-primary-selection) -> error in batch/no-X context.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_gui_get_primary_selection(args: &[Value]) -> EvalResult {
    expect_args("gui-get-primary-selection", &args, 0)?;
    Err(signal(
        "error",
        vec![Value::string("No selection is available")],
    ))
}

/// (gui-select-text TEXT) -> nil.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_gui_select_text(args: &[Value]) -> EvalResult {
    expect_args("gui-select-text", &args, 1)?;
    Ok(Value::NIL)
}

/// (gui-selection-value) -> nil.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_gui_selection_value(args: &[Value]) -> EvalResult {
    expect_args("gui-selection-value", &args, 0)?;
    Ok(Value::NIL)
}

/// (gui-set-selection TYPE VALUE) -> nil.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_gui_set_selection(args: &[Value]) -> EvalResult {
    expect_args("gui-set-selection", &args, 2)?;
    Ok(Value::NIL)
}

/// (x-selection-exists-p &optional SELECTION TYPE) -> nil in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_selection_exists_p(args: &[Value]) -> EvalResult {
    expect_max_args("x-selection-exists-p", &args, 2)?;
    if let Some(selection) = args.first()
        && !selection.is_nil()
    {
        expect_symbol_key(selection)?;
    }
    Ok(Value::NIL)
}

/// (x-selection-owner-p &optional SELECTION TYPE) -> nil in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_selection_owner_p(args: &[Value]) -> EvalResult {
    expect_max_args("x-selection-owner-p", &args, 2)?;
    if let Some(selection) = args.first()
        && !selection.is_nil()
    {
        expect_symbol_key(selection)?;
    }
    Ok(Value::NIL)
}

/// (x-uses-old-gtk-dialog) -> nil
#[doc(hidden)]
pub fn builtin_x_uses_old_gtk_dialog(args: &[Value]) -> EvalResult {
    expect_args("x-uses-old-gtk-dialog", &args, 0)?;
    Ok(Value::NIL)
}

/// (x-window-property PROPERTY &optional FRAME TYPE DELETE-P VECTOR-RET-P) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_window_property(args: &[Value]) -> EvalResult {
    expect_args_range("x-window-property", &args, 1, 6)?;
    if let Some(frame) = args.get(1) {
        expect_optional_window_system_frame_arg(frame)?;
    }
    Err(x_window_system_frame_error())
}

/// (x-window-property-attributes PROPERTY &optional FRAME TYPE) -> error in batch/no-X context.
#[doc(hidden)]
pub fn builtin_x_window_property_attributes(args: &[Value]) -> EvalResult {
    expect_args_range("x-window-property-attributes", &args, 1, 3)?;
    if let Some(frame) = args.get(1) {
        expect_optional_window_system_frame_arg(frame)?;
    }
    Err(x_window_system_frame_error())
}

/// What GNU's NS build reports about the window server (`src/nsfns.m:1957-1982`).
#[cfg(target_os = "macos")]
mod ns_server {
    pub(super) const VENDOR: &str = "Apple";

    /// GNU always reports protocol 10.3; the release is the AppKit version
    /// supplied by the native Cocoa `DisplayHost`.
    pub(super) const fn version(release: i64) -> [i64; 3] {
        [10, 3, release]
    }
}

/// What GNU's W32 build reports about the window server and display
/// (`src/w32fns.c:384-417, 6746-6903`, `src/w32term.c:620-641`).
///
/// GNU's `w32fns.c` splits its `x-*` display queries into two groups:
/// 1. Unconditional queries (`x-server-version`, `x-server-vendor`,
///    `x-server-max-request-size`, `x-display-screens`,
///    `x-display-backing-store`, `x-display-save-under`) that return directly
///    without calling `check_x_display_info`.
/// 2. `check_x_display_info` queries (`x-display-grayscale-p`,
///    `x-display-pixel-width`, `x-display-pixel-height`, `x-display-planes`,
///    `x-display-color-cells`, `x-display-visual-class`, `x-display-mm-width`,
///    `x-display-mm-height`) that resolve `nil` to the active W32 GUI display
///    or, when no W32 display is initialized (batch / `-nw`), to the static
///    zero-initialized `one_w32_display_info` struct, while rejecting non-W32
///    frames (`"Non-W32 frame used"`) and non-W32 terminals
///    (`"Terminal %d is not a W32 display"`).
#[cfg(any(windows, test))]
mod w32_server {
    #[cfg(windows)]
    use super::*;

    pub(super) const VENDOR: &str = "Microsoft Corp.";
    pub(super) const MAX_REQUEST_SIZE: i64 = 1;
    pub(super) const SCREENS: i64 = 1;
    pub(super) const BACKING_STORE: &str = "not-useful";

    /// Windows OS `(major, minor, build)` version reported by `x-server-version`
    /// and `w32-version` (`src/w32fns.c:6822-6827, 10046-10066`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct WindowsOsVersion {
        pub(super) major: u32,
        pub(super) minor: u32,
        pub(super) build: u32,
    }

    impl WindowsOsVersion {
        pub(super) const fn as_list_elements(self) -> [i64; 3] {
            [self.major as i64, self.minor as i64, self.build as i64]
        }
    }

    /// Color-depth and palette capabilities of a `w32_display_info` struct
    /// (`src/w32fns.c:6746-6804, 6877-6895`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct W32ColorCaps {
        pub(super) planes: i32,
        pub(super) bits_per_pixel: i32,
        pub(super) has_palette: bool,
    }

    impl W32ColorCaps {
        pub(super) const ZERO: Self = Self {
            planes: 0,
            bits_per_pixel: 0,
            has_palette: false,
        };

        pub(super) const ACTIVE_GUI_DEFAULT: Self = Self {
            planes: 1,
            bits_per_pixel: super::GUI_X_DISPLAY_PLANES as i32,
            has_palette: false,
        };

        /// Construct color capabilities from Win32 `GetDeviceCaps` readings
        /// (`PLANES`, `BITSPIXEL`, `RASTERCAPS`), falling back to
        /// [`Self::ACTIVE_GUI_DEFAULT`] if the DC returned non-positive values.
        pub(super) const fn from_device_caps(
            planes: i32,
            bits_per_pixel: i32,
            raster_caps: i32,
        ) -> Self {
            if planes <= 0 || bits_per_pixel <= 0 {
                return Self::ACTIVE_GUI_DEFAULT;
            }
            Self {
                planes,
                bits_per_pixel,
                has_palette: (raster_caps & RC_PALETTE) != 0,
            }
        }

        /// `dpyinfo->n_planes * dpyinfo->n_cbits` (`src/w32fns.c:6786`).
        pub(super) const fn total_planes(self) -> i64 {
            (self.planes as i64).saturating_mul(self.bits_per_pixel as i64)
        }

        /// `1 << min (dpyinfo->n_planes * dpyinfo->n_cbits, 24)` (`src/w32fns.c:6802`).
        pub(super) const fn color_cells(self) -> i64 {
            let depth = self.total_planes();
            let capped = if depth <= 0 {
                0
            } else if depth > 24 {
                24
            } else {
                depth as u32
            };
            1i64 << capped
        }

        /// `(dpyinfo->n_planes * dpyinfo->n_cbits) > 1` (`src/w32fns.c:6753-6756`).
        pub(super) const fn is_grayscale(self) -> bool {
            self.total_planes() > 1
        }

        /// GNU `Fx_display_visual_class` (`src/w32fns.c:6885-6894`).
        pub(super) const fn visual_class(self) -> Option<&'static str> {
            if self.has_palette {
                Some("pseudo-color")
            } else {
                match self.total_planes() {
                    1 => Some("static-gray"),
                    4 => Some("static-color"),
                    depth if depth > 8 => Some("true-color"),
                    _ => None,
                }
            }
        }
    }

    /// Resolved W32 display target from GNU `check_x_display_info`
    /// (`src/w32fns.c:384-417`).
    #[cfg_attr(not(windows), allow(dead_code))]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum W32DisplayInfo {
        /// Active W32 GUI display carrying the screen DC's measured color
        /// capabilities (`src/w32term.c:8056-8064`).
        ActiveGui(W32ColorCaps),
        /// Uninitialized static `one_w32_display_info` (`src/w32fns.c:394`)
        /// returned when `DISPLAY` is nil/omitted and no W32 GUI display is
        /// active.
        UninitializedStatic,
    }

    impl W32DisplayInfo {
        #[cfg_attr(not(windows), allow(dead_code))]
        pub(super) const fn color_caps(self) -> W32ColorCaps {
            match self {
                Self::ActiveGui(caps) => caps,
                Self::UninitializedStatic => W32ColorCaps::ZERO,
            }
        }
    }

    /// Compute physical millimeter extent using GNU's `w32fns.c:6846-6866`
    /// formula: `pixels * ((double) size_mm / res_px) + 0.5`.
    pub(super) fn mm_from_device_caps(pixels: i64, size_mm: i32, res_px: i32) -> i64 {
        if pixels <= 0 || size_mm <= 0 || res_px <= 0 {
            return 0;
        }
        let mm_per_pixel = f64::from(size_mm) / f64::from(res_px);
        ((pixels as f64) * mm_per_pixel + 0.5) as i64
    }

    #[cfg(windows)]
    #[repr(C)]
    struct RtlOsVersionInfoW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    #[cfg(windows)]
    const _: () = assert!(std::mem::size_of::<RtlOsVersionInfoW>() == 276);

    const RC_PALETTE: i32 = 0x0100;

    #[cfg(windows)]
    const SM_CXSCREEN: i32 = 0;
    #[cfg(windows)]
    const SM_CYSCREEN: i32 = 1;
    #[cfg(windows)]
    const SM_CXVIRTUALSCREEN: i32 = 78;
    #[cfg(windows)]
    const SM_CYVIRTUALSCREEN: i32 = 79;
    #[cfg(windows)]
    const HORZSIZE: i32 = 4;
    #[cfg(windows)]
    const VERTSIZE: i32 = 6;
    #[cfg(windows)]
    const HORZRES: i32 = 8;
    #[cfg(windows)]
    const VERTRES: i32 = 10;
    #[cfg(windows)]
    const BITSPIXEL: i32 = 12;
    #[cfg(windows)]
    const PLANES: i32 = 14;
    #[cfg(windows)]
    const RASTERCAPS: i32 = 38;

    #[cfg(windows)]
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(lp_version_information: *mut RtlOsVersionInfoW) -> i32;
    }

    #[cfg(windows)]
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn GetDC(hwnd: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn ReleaseDC(hwnd: *mut std::ffi::c_void, hdc: *mut std::ffi::c_void) -> i32;
    }

    #[cfg(windows)]
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetDeviceCaps(hdc: *mut std::ffi::c_void, index: i32) -> i32;
    }

    /// RAII guard for the desktop screen DC (`GetDC(NULL)` / `ReleaseDC(NULL, hdc)`).
    #[cfg(windows)]
    struct ScreenDcGuard(*mut std::ffi::c_void);

    #[cfg(windows)]
    impl ScreenDcGuard {
        fn acquire() -> Option<Self> {
            // SAFETY: `GetDC(NULL)` acquires a shared DC for the entire screen.
            let hdc = unsafe { GetDC(std::ptr::null_mut()) };
            (!hdc.is_null()).then_some(Self(hdc))
        }

        fn device_caps(&self, index: i32) -> i32 {
            // SAFETY: `self.0` is a valid non-null screen DC owned by this guard.
            unsafe { GetDeviceCaps(self.0, index) }
        }
    }

    #[cfg(windows)]
    impl Drop for ScreenDcGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was returned by `GetDC(NULL)` and has not been released.
            unsafe {
                ReleaseDC(std::ptr::null_mut(), self.0);
            }
        }
    }

    /// GNU `w32_display_pixel_width` (`src/w32term.c:632-641`).
    #[cfg(windows)]
    pub(super) fn virtual_screen_pixel_width() -> i64 {
        // SAFETY: `GetSystemMetrics` is a pure Win32 screen metric query.
        let mut pixels = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
        if pixels == 0 {
            pixels = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        }
        i64::from(pixels)
    }

    /// GNU `w32_display_pixel_height` (`src/w32term.c:620-629`).
    #[cfg(windows)]
    pub(super) fn virtual_screen_pixel_height() -> i64 {
        // SAFETY: `GetSystemMetrics` is a pure Win32 screen metric query.
        let mut pixels = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
        if pixels == 0 {
            pixels = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        }
        i64::from(pixels)
    }

    /// GNU `Fx_display_mm_width` (`src/w32fns.c:6853-6867`).
    #[cfg(windows)]
    pub(super) fn display_mm_width() -> i64 {
        let pixels = virtual_screen_pixel_width();
        let Some(dc) = ScreenDcGuard::acquire() else {
            return 0;
        };
        mm_from_device_caps(pixels, dc.device_caps(HORZSIZE), dc.device_caps(HORZRES))
    }

    /// GNU `Fx_display_mm_height` (`src/w32fns.c:6836-6851`).
    #[cfg(windows)]
    pub(super) fn display_mm_height() -> i64 {
        let pixels = virtual_screen_pixel_height();
        let Some(dc) = ScreenDcGuard::acquire() else {
            return 0;
        };
        mm_from_device_caps(pixels, dc.device_caps(VERTSIZE), dc.device_caps(VERTRES))
    }

    /// Query the desktop screen DC's live color capabilities
    /// (`src/w32term.c:8056-8064`), falling back to `ACTIVE_GUI_DEFAULT` if
    /// `GetDC(NULL)` fails.
    #[cfg(windows)]
    pub(super) fn query_active_color_caps() -> W32ColorCaps {
        let Some(dc) = ScreenDcGuard::acquire() else {
            return W32ColorCaps::ACTIVE_GUI_DEFAULT;
        };
        W32ColorCaps::from_device_caps(
            dc.device_caps(PLANES),
            dc.device_caps(BITSPIXEL),
            dc.device_caps(RASTERCAPS),
        )
    }

    /// True if any live W32 GUI display exists in this session (including a
    /// daemon whose selected frame is currently a TTY client, or a live
    /// graphical terminal opened before any frame is attached).
    #[cfg(windows)]
    fn has_any_live_gui_display(
        eval: &mut neovm_eval::emacs_core::eval::Context,
    ) -> Result<bool, Flow> {
        if display_window_system_symbol_eval(eval, None)?
            .is_some_and(gui_window_system_active_value)
        {
            return Ok(true);
        }
        if crate::emacs_core::terminal::pure::has_live_graphical_terminal() {
            return Ok(true);
        }
        Ok(eval.frame_manager().frames().any(|frame| {
            frame
                .effective_window_system()
                .is_some_and(gui_window_system_active_value)
        }))
    }

    /// GNU `check_x_display_info` (`src/w32fns.c:384-417`).
    #[cfg(windows)]
    pub(super) fn check_display_info(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        name: &'static str,
        args: &[Value],
    ) -> Result<W32DisplayInfo, Flow> {
        expect_max_args(name, args, 1)?;
        match args.first() {
            None => {
                if has_any_live_gui_display(eval)? {
                    Ok(W32DisplayInfo::ActiveGui(query_active_color_caps()))
                } else {
                    Ok(W32DisplayInfo::UninitializedStatic)
                }
            }
            Some(arg) if arg.is_nil() => {
                if has_any_live_gui_display(eval)? {
                    Ok(W32DisplayInfo::ActiveGui(query_active_color_caps()))
                } else {
                    Ok(W32DisplayInfo::UninitializedStatic)
                }
            }
            Some(arg) if terminal_designator_p(arg) => {
                let Some(terminal_id) =
                    crate::emacs_core::terminal::pure::decode_terminal_id_eval(eval, arg)
                else {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("terminal-live-p"), *arg],
                    ));
                };
                if display_window_system_symbol_eval(eval, Some(arg))?
                    .is_some_and(gui_window_system_active_value)
                {
                    Ok(W32DisplayInfo::ActiveGui(query_active_color_caps()))
                } else {
                    Err(signal(
                        "error",
                        vec![Value::string(format!(
                            "Terminal {terminal_id} is not a W32 display"
                        ))],
                    ))
                }
            }
            Some(arg) if arg.is_string() => {
                if display_string_text(arg)
                    .and_then(|display_name| resolve_open_gui_display_name(eval, &display_name))
                    .is_some()
                {
                    Ok(W32DisplayInfo::ActiveGui(query_active_color_caps()))
                } else {
                    Err(x_display_query_first_arg_error(arg))
                }
            }
            Some(arg) => {
                if !live_frame_designator_p(eval, arg) {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("frame-live-p"), *arg],
                    ));
                }
                if display_window_system_symbol_eval(eval, Some(arg))?
                    .is_some_and(gui_window_system_active_value)
                {
                    Ok(W32DisplayInfo::ActiveGui(query_active_color_caps()))
                } else {
                    Err(signal("error", vec![Value::string("Non-W32 frame used")]))
                }
            }
        }
    }

    /// Query the true host Windows OS version via `ntdll!RtlGetVersion` and
    /// cache it for the lifetime of the process (mirroring GNU's one-time
    /// initialization in `globals_of_w32fns`).
    ///
    /// `RtlGetVersion` reports the real OS version regardless of whether the
    /// running executable embeds a `<supportedOS>` compatibility manifest,
    /// avoiding `GetVersionExW`'s Windows 8 (`6.2.9200`) compatibility lie in
    /// manifest-less test binaries.
    #[cfg(windows)]
    pub(super) fn os_version() -> WindowsOsVersion {
        use std::sync::OnceLock;
        static CACHED: OnceLock<WindowsOsVersion> = OnceLock::new();
        *CACHED.get_or_init(|| {
            let mut info = RtlOsVersionInfoW {
                dw_os_version_info_size: std::mem::size_of::<RtlOsVersionInfoW>() as u32,
                dw_major_version: 0,
                dw_minor_version: 0,
                dw_build_number: 0,
                dw_platform_id: 0,
                sz_csd_version: [0; 128],
            };
            // SAFETY: `info` is a properly aligned, initialized `RTL_OSVERSIONINFOW`
            // with `dw_os_version_info_size` set to its exact byte size per
            // Microsoft's `RtlGetVersion` contract.
            let status = unsafe { RtlGetVersion(&mut info) };
            if status >= 0 {
                WindowsOsVersion {
                    major: info.dw_major_version,
                    minor: info.dw_minor_version,
                    build: info.dw_build_number,
                }
            } else {
                WindowsOsVersion {
                    major: 0,
                    minor: 0,
                    build: 0,
                }
            }
        })
    }
}

/// Active window-server backend answering `x-server-*` queries.
enum WindowServerBackend {
    #[cfg(target_os = "macos")]
    MacOsNs,
    #[cfg(windows)]
    WindowsW32,
    #[cfg(not(any(target_os = "macos", windows)))]
    X11 { display: String },
}

fn resolve_window_server_backend(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: &'static str,
    args: &[Value],
) -> Result<Option<WindowServerBackend>, Flow> {
    #[cfg(windows)]
    {
        let _ = eval;
        expect_max_args(name, args, 1)?;
        Ok(Some(WindowServerBackend::WindowsW32))
    }
    #[cfg(not(windows))]
    {
        let Some(target) = resolve_gui_x_query_target_eval(eval, name, args)? else {
            return Ok(None);
        };
        #[cfg(target_os = "macos")]
        {
            let _ = target;
            Ok(Some(WindowServerBackend::MacOsNs))
        }
        #[cfg(not(target_os = "macos"))]
        Ok(gui_x_display_for_target(eval, target)
            .map(|display| WindowServerBackend::X11 { display }))
    }
}

/// Context-aware variant of `x-server-version`.
#[doc(hidden)]
pub fn builtin_x_server_version(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    match resolve_window_server_backend(eval, "x-server-version", args)? {
        #[cfg(target_os = "macos")]
        Some(WindowServerBackend::MacOsNs) => {
            let Some(release) = eval.platform_ns_app_kit_version()? else {
                return x_optional_display_query_error_eval(eval, "x-server-version", args);
            };
            Ok(Value::list(
                ns_server::version(release).map(Value::fixnum).to_vec(),
            ))
        }
        #[cfg(windows)]
        Some(WindowServerBackend::WindowsW32) => Ok(Value::list(
            w32_server::os_version()
                .as_list_elements()
                .map(Value::fixnum)
                .to_vec(),
        )),
        #[cfg(not(any(target_os = "macos", windows)))]
        Some(WindowServerBackend::X11 { display }) => match x11_compat::server_info(&display) {
            Ok(info) => {
                let (major, minor, release) = info.version;
                Ok(Value::list(vec![
                    Value::fixnum(i64::from(major)),
                    Value::fixnum(i64::from(minor)),
                    Value::fixnum(i64::from(release)),
                ]))
            }
            Err(error) => Err(x11_signal(error)),
        },
        None => x_optional_display_query_error_eval(eval, "x-server-version", args),
    }
}

/// Context-aware variant of `x-server-max-request-size`.
#[doc(hidden)]
pub fn builtin_x_server_max_request_size(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    match resolve_window_server_backend(eval, "x-server-max-request-size", args)? {
        // GNU NS has no equivalent and returns nil (`src/nsfns.m:1944-1954`).
        #[cfg(target_os = "macos")]
        Some(WindowServerBackend::MacOsNs) => Ok(Value::NIL),
        // GNU W32 unconditionally returns 1 (`src/w32fns.c:6806-6813`).
        #[cfg(windows)]
        Some(WindowServerBackend::WindowsW32) => Ok(Value::fixnum(w32_server::MAX_REQUEST_SIZE)),
        #[cfg(not(any(target_os = "macos", windows)))]
        Some(WindowServerBackend::X11 { .. }) => {
            x_optional_display_query_error_eval(eval, "x-server-max-request-size", args)
        }
        None => x_optional_display_query_error_eval(eval, "x-server-max-request-size", args),
    }
}

/// Context-aware variant of `x-display-grayscale-p`.
#[doc(hidden)]
pub fn builtin_xw_display_color_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    #[cfg(windows)]
    {
        let info = w32_server::check_display_info(eval, "xw-display-color-p", args)?;
        return Ok(Value::bool_val(info.color_caps().total_planes() > 2));
    }
    #[cfg(not(windows))]
    {
        if gui_x_query_target_eval(eval, "xw-display-color-p", args)? {
            return Ok(Value::T);
        }
        x_optional_display_query_error_eval(eval, "xw-display-color-p", args)
    }
}

#[doc(hidden)]
pub fn builtin_x_display_grayscale_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    #[cfg(windows)]
    {
        let info = w32_server::check_display_info(eval, "x-display-grayscale-p", args)?;
        return Ok(Value::bool_val(info.color_caps().is_grayscale()));
    }
    #[cfg(not(windows))]
    {
        if gui_x_query_target_eval(eval, "x-display-grayscale-p", &args)? {
            return Ok(Value::T);
        }
        x_optional_display_query_error_eval(eval, "x-display-grayscale-p", args)
    }
}

/// Context-aware variant of `x-display-backing-store`.
#[doc(hidden)]
pub fn builtin_x_display_backing_store(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    // GNU `src/w32fns.c:6869-6875` returns `not-useful` unconditionally.
    #[cfg(windows)]
    {
        let _ = eval;
        expect_max_args("x-display-backing-store", args, 1)?;
        return Ok(Value::symbol(w32_server::BACKING_STORE));
    }
    #[cfg(not(windows))]
    {
        if gui_x_query_target_eval(eval, "x-display-backing-store", &args)? {
            // GNU `nsfns.m:2045` reports `buffered' on macOS; the pinned
            // `linux-gtk3` oracle (`xfns.c:5907`) reports `when-mapped'.
            return Ok(if cfg!(target_os = "macos") {
                Value::symbol("buffered")
            } else if cfg!(target_os = "linux") {
                Value::symbol("when-mapped")
            } else {
                Value::NIL
            });
        }
        x_optional_display_query_error_eval(eval, "x-display-backing-store", args)
    }
}

/// Context-aware variant of `x-display-color-cells`.
#[doc(hidden)]
pub fn builtin_x_display_color_cells(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    #[cfg(windows)]
    {
        let info = w32_server::check_display_info(eval, "x-display-color-cells", args)?;
        return Ok(Value::fixnum(info.color_caps().color_cells()));
    }
    #[cfg(not(windows))]
    {
        if gui_x_query_target_eval(eval, "x-display-color-cells", &args)? {
            return Ok(Value::fixnum(GUI_X_DISPLAY_COLOR_CELLS));
        }
        x_optional_display_query_error_eval(eval, "x-display-color-cells", args)
    }
}

/// Context-aware variant of `x-display-mm-height`.
#[doc(hidden)]
pub fn builtin_x_display_mm_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    #[cfg(windows)]
    {
        match w32_server::check_display_info(eval, "x-display-mm-height", args)? {
            w32_server::W32DisplayInfo::ActiveGui(_) => {
                let mm = desktop::DesktopMmExtent::current(
                    &neovm_eval::emacs_core::builtins::neomacs_monitor_info_snapshot(),
                )
                .and_then(|extent| extent.height)
                .unwrap_or_else(w32_server::display_mm_height);
                return Ok(Value::fixnum(mm));
            }
            w32_server::W32DisplayInfo::UninitializedStatic => {
                return Ok(Value::fixnum(w32_server::display_mm_height()));
            }
        }
    }
    #[cfg(not(windows))]
    {
        if gui_x_query_target_eval(eval, "x-display-mm-height", &args)? {
            return Ok(desktop::DesktopMmExtent::current(
                &neovm_eval::emacs_core::builtins::neomacs_monitor_info_snapshot(),
            )
            .and_then(|extent| extent.height)
            .map_or(Value::NIL, Value::fixnum));
        }
        x_optional_display_query_error_eval(eval, "x-display-mm-height", args)
    }
}

/// Context-aware variant of `x-display-mm-width`.
#[doc(hidden)]
pub fn builtin_x_display_mm_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    #[cfg(windows)]
    {
        match w32_server::check_display_info(eval, "x-display-mm-width", args)? {
            w32_server::W32DisplayInfo::ActiveGui(_) => {
                let mm = desktop::DesktopMmExtent::current(
                    &neovm_eval::emacs_core::builtins::neomacs_monitor_info_snapshot(),
                )
                .and_then(|extent| extent.width)
                .unwrap_or_else(w32_server::display_mm_width);
                return Ok(Value::fixnum(mm));
            }
            w32_server::W32DisplayInfo::UninitializedStatic => {
                return Ok(Value::fixnum(w32_server::display_mm_width()));
            }
        }
    }
    #[cfg(not(windows))]
    {
        if gui_x_query_target_eval(eval, "x-display-mm-width", &args)? {
            return Ok(desktop::DesktopMmExtent::current(
                &neovm_eval::emacs_core::builtins::neomacs_monitor_info_snapshot(),
            )
            .and_then(|extent| extent.width)
            .map_or(Value::NIL, Value::fixnum));
        }
        x_optional_display_query_error_eval(eval, "x-display-mm-width", args)
    }
}

/// Context-aware variant of `x-display-monitor-attributes-list`.
///
/// X11-dispatched monitor attributes: when the target is an active graphical
/// X11 display (omitted/nil on a GUI frame, a live GUI frame, or a live GUI
/// terminal), return the live Neomacs physical monitor snapshot instead of the
/// batch/no-X error. All non-X targets and invalid designators fall through to
/// `x_optional_display_query_error_eval` for GNU-faithful error shapes.
#[doc(hidden)]
pub fn builtin_x_display_monitor_attributes_list(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if resolve_gui_x_query_target_eval(eval, "x-display-monitor-attributes-list", args)?.is_some() {
        return builtin_neomacs_display_monitor_attributes_list(eval, args);
    }
    x_optional_display_query_error_eval(eval, "x-display-monitor-attributes-list", args)
}

/// Context-aware variant of `x-display-planes`.
#[doc(hidden)]
pub fn builtin_x_display_planes(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    #[cfg(windows)]
    {
        let info = w32_server::check_display_info(eval, "x-display-planes", args)?;
        return Ok(Value::fixnum(info.color_caps().total_planes()));
    }
    #[cfg(not(windows))]
    {
        if gui_x_query_target_eval(eval, "x-display-planes", &args)? {
            return Ok(Value::fixnum(GUI_X_DISPLAY_PLANES));
        }
        x_optional_display_query_error_eval(eval, "x-display-planes", args)
    }
}

/// Context-aware variant of `x-display-save-under`.
#[doc(hidden)]
pub fn builtin_x_display_save_under(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    // GNU `src/w32fns.c:6897-6903` returns nil unconditionally.
    #[cfg(windows)]
    {
        let _ = eval;
        expect_max_args("x-display-save-under", args, 1)?;
        return Ok(Value::NIL);
    }
    #[cfg(not(windows))]
    {
        if gui_x_query_target_eval(eval, "x-display-save-under", &args)? {
            // Matches GNU `pgtkfns.c:2120` and `nsfns.m:2063`.
            return Ok(Value::NIL);
        }
        x_optional_display_query_error_eval(eval, "x-display-save-under", args)
    }
}

/// Context-aware variant of `x-display-screens`.
#[doc(hidden)]
pub fn builtin_x_display_screens(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    // GNU `src/w32fns.c:6829-6834` returns 1 unconditionally.
    #[cfg(windows)]
    {
        let _ = eval;
        expect_max_args("x-display-screens", args, 1)?;
        return Ok(Value::fixnum(w32_server::SCREENS));
    }
    #[cfg(not(windows))]
    {
        if let Some(target) = resolve_gui_x_query_target_eval(eval, "x-display-screens", args)? {
            // On X11 report the server's real screen count; the pgtk and NS
            // backends expose a single screen (GNU `pgtkfns.c:2036`,
            // `nsfns.m:1990`), as does GNU's `xfns.c:5846` default.
            if let Some(display) = gui_x_display_for_target(eval, target)
                && let Ok(info) = x11_compat::server_info(&display)
            {
                return Ok(Value::fixnum(info.screens as i64));
            }
            return Ok(Value::fixnum(1));
        }
        x_optional_display_query_error_eval(eval, "x-display-screens", args)
    }
}

/// Context-aware variant of `x-display-visual-class`.
#[doc(hidden)]
pub fn builtin_x_display_visual_class(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    #[cfg(windows)]
    {
        let info = w32_server::check_display_info(eval, "x-display-visual-class", args)?;
        return Ok(info
            .color_caps()
            .visual_class()
            .map_or(Value::NIL, |sym| Value::from_sym_id(intern(sym))));
    }
    #[cfg(not(windows))]
    {
        if gui_x_query_target_eval(eval, "x-display-visual-class", &args)? {
            return Ok(Value::from_sym_id(intern(GUI_X_VISUAL_CLASS)));
        }
        x_optional_display_query_error_eval(eval, "x-display-visual-class", args)
    }
}

/// Context-aware variant of `x-server-input-extension-version`.
#[doc(hidden)]
pub fn builtin_x_server_input_extension_version(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    x_optional_display_query_error_eval(eval, "x-server-input-extension-version", args)
}

/// Context-aware variant of `x-server-vendor`.
#[doc(hidden)]
pub fn builtin_x_server_vendor(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    match resolve_window_server_backend(eval, "x-server-vendor", args)? {
        #[cfg(target_os = "macos")]
        Some(WindowServerBackend::MacOsNs) => Ok(Value::string(ns_server::VENDOR)),
        #[cfg(windows)]
        Some(WindowServerBackend::WindowsW32) => Ok(Value::string(w32_server::VENDOR)),
        #[cfg(not(any(target_os = "macos", windows)))]
        Some(WindowServerBackend::X11 { display }) => match x11_compat::server_info(&display) {
            Ok(info) => Ok(info.vendor.into_value_by_content()),
            Err(error) => Err(x11_signal(error)),
        },
        None => x_optional_display_query_error_eval(eval, "x-server-vendor", args),
    }
}

/// Context-aware variant of `x-display-set-last-user-time`.
///
/// In batch/no-X context, payload class follows USER-TIME argument designator
/// semantics, including live-frame and terminal handle message mapping.
#[doc(hidden)]
pub fn builtin_x_display_set_last_user_time(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("x-display-set-last-user-time", args, 1, 2)?;
    let query_args = args.get(1).map_or(&[][..], std::slice::from_ref);
    x_optional_display_query_error_eval(eval, "x-display-set-last-user-time", query_args)
}

fn display_cannot_be_opened_error(
    eval: &neovm_eval::emacs_core::eval::Context,
    display: &str,
) -> Flow {
    eval.signal_c_error(neovm_value::errors::CErrorMessage::with_string_arg(
        "Display %s can't be opened",
        display,
    ))
}

/// Check DISPLAY and a non-nil XRM-STRING before admitting a connection.
///
/// GNU `Fx_open_connection` runs both `CHECK_STRING`s before `x_term_init`
/// (`src/xfns.c:7645-7647`). Ordinary GUI contexts admit only a connection
/// identified by their native host; a foreign name cannot reuse that terminal.
///
/// The `neo` frontend is Neomacs's pgtk analogue, and pgtk's own
/// `Fx_open_connection` replaces a nil DISPLAY with the empty string before
/// `CHECK_STRING` (`src/pgtkfns.c:2140-2143`). A native Wayland launch has no
/// `DISPLAY`, and `window-system-initialization` passes nil; that must start.
#[doc(hidden)]
pub fn builtin_x_open_connection(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("x-open-connection", &args, 1, 3)?;
    // `android-win`, `ns-win` and `w32-win` pass their own non-nil names;
    // only the pgtk-like `neo` arm inherits pgtk's nil-is-empty rule.
    let neo_frontend = eval.daemon().is_none()
        && active_window_system_symbol(eval)
            .and_then(|value| WindowSystemKind::from_symbol_value(&value))
            == Some(WindowSystemKind::Neo);
    let neo_nil_display = neo_frontend && args[0].is_nil();
    if !args[0].is_string() && !neo_nil_display {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    }
    let resources = match args.get(1) {
        Some(value) if !value.is_nil() => {
            if !value.is_string() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), *value],
                ));
            }
            Some(display_string_text(value).expect("checked string"))
        }
        _ => None,
    };
    if eval.daemon().is_some() {
        ensure_daemon_graphical_connection(eval, Some(args[0])).map_err(|reason| {
            if reason
                .as_signal()
                .is_some_and(|sig| sig.symbol_name() == "error")
            {
                let requested_display = display_string_text(&args[0]).expect("checked string");
                tracing::debug!(%requested_display, ?reason, "x-open-connection daemon refused admission");
                display_cannot_be_opened_error(eval, &requested_display)
            } else {
                reason
            }
        })?;
        if let Some(resources) = resources {
            eval.frame_host(
                neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::SetResourceDatabase(
                    resources,
                ),
            )?;
        }
        return Ok(Value::NIL);
    }
    let requested_display = display_string_text(&args[0]).unwrap_or_default();
    // GNU `x-open-connection` has no window-system precondition: it asks
    // `x_term_init` to connect (`src/xfns.c`).  The host's admission answers
    // every case, including a process without a display host.
    {
        // GNU pgtk opens its empty name as the default display
        // (src/gtkutil.c:246-250). The host's None selector names its owned
        // default; an explicit empty X11/daemon name stays a strict request.
        let host_display = if neo_frontend && requested_display.is_empty() {
            None
        } else {
            Some(requested_display.as_str())
        };
        // Main asks its host; a hosted Green worker asks over the frame hop
        // (S3b.1 class 3a).
        use neovm_eval::emacs_core::eval::frame_host::{ConnectionAdmission, FrameHostRequest};
        let admitted = match eval.graphical_connection_admission(host_display)? {
            ConnectionAdmission::Admitted(identity) => Some(identity),
            ConnectionAdmission::Refused(reason) => {
                tracing::debug!(%requested_display, %reason, "x-open-connection host refused admission");
                None
            }
            ConnectionAdmission::NoConnection => {
                tracing::debug!(%requested_display, "x-open-connection host has no graphical connection");
                None
            }
            ConnectionAdmission::NoHost => {
                tracing::debug!(%requested_display, "x-open-connection has no native display host");
                None
            }
        };
        if let Some(identity) = admitted {
            let backend = identity.backend();
            let display_name = identity.terminal_name().to_owned();
            publish_gui_window_identity(eval, backend)?;
            load_platform_logical_colors(eval, backend)?;
            initialize_x11_system_key_alist(eval, backend, Some(&display_name))?;
            if let Some(resources) = resources {
                eval.frame_host(FrameHostRequest::SetResourceDatabase(resources))?;
            }
            return Ok(Value::NIL);
        }
    }
    Err(display_cannot_be_opened_error(eval, &requested_display))
}

/// Validate a daemon's requested native display before changing terminal state
/// or allocating a frame. Ordinary GUI and batch contexts retain their existing
/// connection behavior, including backend-specific display aliases.
pub(crate) fn ensure_daemon_graphical_connection(
    eval: &mut Context,
    display: Option<Value>,
) -> Result<(), Flow> {
    if eval.daemon().is_none() {
        return Ok(());
    }
    let display = display
        .filter(|value| !value.is_nil())
        .map(|value| {
            display_string_text(&value).ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), value],
                )
            })
        })
        .transpose()?;
    let refusal = || {
        signal(
            "error",
            vec![Value::string(
                "Graphical frames require a display-connected Neomacs daemon; use a TTY client",
            )],
        )
    };
    // Main asks its local DisplayHost; Green workers and parallel owners
    // (S3b.3 class 3a) route the same read-only identity query over C4b
    // FrameHostRequest + SharedHandle<GraphicalDisplayIdentityPayload>,
    // preserving the exact Arc<GraphicalConnection> while keeping caller
    // dynamic bindings (`x-resource-name`, `x-resource-class`, `baud-rate`)
    // on the calling thread.
    use neovm_eval::emacs_core::eval::frame_host::ConnectionAdmission;
    let identity = match eval.graphical_connection_admission(display.as_deref())? {
        ConnectionAdmission::Admitted(identity) => identity,
        ConnectionAdmission::Refused(message) => {
            return Err(signal("error", vec![Value::string(message)]));
        }
        // A daemon started without a display can acquire one later: a
        // compositor hosted in this process boots after Emacs starts, so the
        // connection exists only once the first graphical frame is asked for.
        // The frontend's establisher opens it and hands back the installation
        // that completes it. Without an establisher this keeps the refusal.
        ConnectionAdmission::NoConnection | ConnectionAdmission::NoHost => {
            match eval.open_graphical_connection(display.as_deref()) {
                Ok(Some(identity)) => identity,
                Ok(None) => return Err(refusal()),
                Err(message) => return Err(signal("error", vec![Value::string(message)])),
            }
        }
    };
    // Reopening frames must not reset a live graphical keyboard's forwarded
    // variables. The initial terminal remains selected while its daemon opens
    // the first real display connection, as it does in GNU x_term_init.
    if super::terminal::pure::live_terminal_output_method_for_id(TERMINAL_ID)
        != Some(super::terminal::pure::TerminalOutputMethod::WindowSystem)
    {
        let backend = identity.backend();
        let display_name = identity.terminal_name().to_owned();
        // Flip TERMINAL_ID to WindowSystem synchronously BEFORE hopping to
        // `SetWindowIdentity`: nothing parks between the check and this flip,
        // so a concurrent opener immediately observes WindowSystem and never
        // sends a second `SetWindowIdentity` with its own dynamic
        // `x-resource-name`/`x-resource-class`.
        eval.initialize_graphical_terminal(identity);
        eval.set_variable("baud-rate", Value::fixnum(19200));
        eval.sync_keyboard_terminal_owner();
        publish_gui_window_identity(eval, backend)?;
        load_platform_logical_colors(eval, backend)?;
        initialize_x11_system_key_alist(eval, backend, Some(&display_name))?;
    }
    Ok(())
}

/// Synchronize `x-resource-name` and `x-resource-class` with the display host
/// when opening a graphical connection.
///
/// Matches GNU Emacs 31.1:
/// - X11 (`src/xfns.c:7651-7656`, `src/frame.c:6179-6242`): calls
///   `validate_x_resource_name()`, updates `x-resource-name` and
///   `x-resource-class`, and passes the validated instance name to
///   `x_term_init` / `gtk_init("--name", ...)`.
/// - Windows (`src/w32fns.c:7205-7216`): strips from the last `.` onward from
///   `invocation-name` (removing `.exe`), derives default `x-resource-name`
///   from the stripped name instead of keeping `"-exe"`, and validates
///   `x-resource-name` / `x-resource-class` via `validate_x_resource_name()`.
/// - Wayland / PGTK (`src/pgtkfns.c:2145`, `src/pgtkterm.c:7115-7141`): passes
///   `x-resource-name` directly to `pgtk_term_init` / `gtk_init("--name", ...)`
///   without replacing dots, preserving reverse-DNS Wayland `app_id`s.
fn publish_gui_window_identity(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    backend: neomacs_display_protocol::GraphicalBackend,
) -> Result<(), Flow> {
    // The toolkit identity goes where the display host is (S3b.1 class 3a).
    use neovm_eval::emacs_core::eval::frame_host::FrameHostRequest;
    let class = dynamic_or_global_symbol_value_fixed(eval, WellKnown::XResourceClass)
        .and_then(|value| display_string_text(&value))
        .unwrap_or_else(|| "Emacs".into());
    if backend == neomacs_display_protocol::GraphicalBackend::X11 {
        let raw_name = dynamic_or_global_symbol_value_fixed(eval, WellKnown::XResourceName)
            .and_then(|value| display_string_text(&value));
        let validated = match raw_name {
            Some(name) => super::display_host::GuiResourceQuery::normalize_instance_name(&name),
            None => "emacs".into(),
        };
        eval.assign("x-resource-name", Value::string(&validated));
        eval.assign("x-resource-class", Value::string(&class));
        eval.frame_host(FrameHostRequest::SetWindowIdentity {
            name: validated,
            class,
        })?;
    } else if backend == neomacs_display_protocol::GraphicalBackend::Windows {
        let raw_invocation = eval
            .eval_symbol_by_id(neovm_value::intern::intern("invocation-name"))
            .ok()
            .and_then(|value| display_string_text(&value));
        let stripped_invocation = raw_invocation.as_deref().map(|inv| {
            let stripped =
                super::display_host::GuiResourceQuery::strip_windows_invocation_extension(inv)
                    .to_owned();
            if stripped != inv {
                eval.assign("invocation-name", Value::string(&stripped));
            }
            stripped
        });
        let raw_name = dynamic_or_global_symbol_value_fixed(eval, WellKnown::XResourceName)
            .and_then(|value| display_string_text(&value));
        // `lisp/term/neo-win.el` seeds `x-resource-name` from `invocation-name`
        // with `[.*]` -> `-` before calling `x-open-connection`. Replace that
        // pre-strip default (or nil) with the stripped `invocation-name`, while
        // preserving an explicit `-name` override and validating it.
        let pre_strip_default = raw_invocation
            .as_deref()
            .map(|inv| inv.replace(['.', '*'], "-"));
        let effective_name = match raw_name {
            Some(name)
                if raw_invocation.as_deref() != Some(name.as_str())
                    && pre_strip_default.as_deref() != Some(name.as_str()) =>
            {
                Some(name)
            }
            _ => stripped_invocation.or(raw_name),
        };
        let validated = match effective_name {
            Some(name) => super::display_host::GuiResourceQuery::normalize_instance_name(&name),
            None => "emacs".into(),
        };
        eval.assign("x-resource-name", Value::string(&validated));
        eval.assign("x-resource-class", Value::string(&class));
        eval.frame_host(FrameHostRequest::SetWindowIdentity {
            name: validated,
            class,
        })?;
    } else if let Some(name) = dynamic_or_global_symbol_value_fixed(eval, WellKnown::XResourceName)
        .and_then(|value| display_string_text(&value))
    {
        eval.frame_host(FrameHostRequest::SetWindowIdentity { name, class })?;
    }
    Ok(())
}

/// Populate `system-key-alist` on X11 connections via `vendor-specific-keysyms`.
///
/// Mirrors GNU `x_term_init` (`src/xterm.c:30888-30907`): if
/// `vendor-specific-keysyms` is fbound, invoke it via `safe_calln` with
/// `ServerVendor(dpy)` (or `""` if unavailable) and store the result in the
/// active keyboard's `system-key-alist`. Wayland (PGTK), macOS (NS), and
/// Windows (W32) do not run this hook and leave `system-key-alist` untouched.
fn initialize_x11_system_key_alist(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    backend: neomacs_display_protocol::GraphicalBackend,
    display: Option<&str>,
) -> Result<(), Flow> {
    if backend != neomacs_display_protocol::GraphicalBackend::X11 {
        return Ok(());
    }
    let kb = eval.terminal_kboard(TERMINAL_ID);
    // GNU `x_term_init` (`src/xterm.c:30882-30907`): only initialize a fresh
    // keyboard's `system-key-alist`; reopening/sharing an existing X11 display
    // reuses `share->terminal->kboard` and preserves user overrides.
    if !eval.claim_kboard_system_key_alist_init(kb) {
        return Ok(());
    }
    let vendor_fn = neovm_value::intern::intern("vendor-specific-keysyms");
    if eval.obarray().symbol_function_id(vendor_fn).is_none() {
        return Ok(());
    }
    let vendor = display
        .and_then(|name| x11_compat::server_info(name).ok())
        .map(|info| info.vendor)
        .unwrap_or_default();
    let alist = eval.safe_funcall(
        Value::symbol(vendor_fn),
        vec![vendor.into_value_by_content()],
    )?;
    // GNU `x_term_init` (`src/xterm.c:30905`): store in `terminal->kboard`'s
    // `system-key-alist` (`TERMINAL_ID`), NOT the currently-selected frame's
    // kboard (which during GUI startup is still `INITIAL_TERMINAL`).
    if eval
        .keyboard_forwarder(neovm_value::forward::KeyboardVariable::SystemKeyAlist)
        .is_some()
    {
        eval.kset(
            kb,
            neovm_value::forward::KeyboardVariable::SystemKeyAlist,
            alist,
        );
    } else {
        eval.set_variable("system-key-alist", alist);
    }
    Ok(())
}

/// Scan one C `sscanf("%d")` signed decimal integer from `bytes`, returning
/// `(value, remaining_bytes)` or `None` if no valid decimal integer starts at
/// `bytes`.
///
/// Mirrors glibc/MSVCRT `sscanf("%d")` used by GNU `Fx_load_color_file`
/// (`src/xfaces.c:7277`, **UNATTESTED** on Windows): skips leading ASCII
/// whitespace (`isspace`), reads optional `'+'` or `'-'` followed by one or
/// more ASCII digits, stopping at the first non-digit without requiring
/// trailing whitespace.
fn scan_c_int(mut bytes: &[u8]) -> Option<(i32, &[u8])> {
    while let Some(&b) = bytes.first() {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    let mut i = 0;
    let negative = match bytes.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let digits_start = i;
    let mut acc: u64 = 0;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_digit() {
            acc = acc.wrapping_mul(10).wrapping_add(u64::from(b - b'0'));
            i += 1;
        } else {
            break;
        }
    }
    if i == digits_start {
        return None;
    }
    let signed = if negative {
        (acc as i64).wrapping_neg()
    } else {
        acc as i64
    };
    Some((signed as i32, &bytes[i..]))
}

/// Parse an `rgb.txt`-format file from raw bytes matching GNU
/// `Fx_load_color_file` (`src/xfaces.c:7268-7292`, **UNATTESTED** on Windows):
///
/// - reads 511-byte `fgets(buf, 512, fp)` chunks with text-mode `\r\n` -> `\n`
///   normalization and C-string NUL termination;
/// - parses `sscanf(buf, "%d %d %d %n", &red, &green, &blue, &num) == 3`,
///   where the trailing `" "` skips zero or more ASCII whitespace bytes
///   (including `\n`) before `%n`;
/// - strips at most one trailing `\n` from `buf + num` and **keeps**
///   empty-name entries (`""`), preserving raw non-UTF-8 bytes so the caller
///   can construct a Lisp string via GNU `make_string` semantics
///   (`src/alloc.c:2209-2223`);
/// - reduces each channel to 8 bits via `RGB(red, green, blue)` (`& 0xff`).
fn parse_w32_rgb_txt_bytes(bytes: &[u8]) -> Vec<(Vec<u8>, (u8, u8, u8))> {
    let mut out = Vec::new();
    let mut pos = 0;
    let mut chunk = Vec::with_capacity(512);
    while pos < bytes.len() {
        chunk.clear();
        while pos < bytes.len() && chunk.len() < 511 {
            let b = bytes[pos];
            pos += 1;
            if b == b'\r' && bytes.get(pos) == Some(&b'\n') {
                pos += 1;
                chunk.push(b'\n');
                break;
            }
            chunk.push(b);
            if b == b'\n' {
                break;
            }
        }
        // C `sscanf` and `strlen` stop at the first NUL byte in `buf`.
        let c_len = chunk.iter().position(|&b| b == 0).unwrap_or(chunk.len());
        let line = &chunk[..c_len];
        let Some((red, rest)) = scan_c_int(line) else {
            continue;
        };
        let Some((green, rest)) = scan_c_int(rest) else {
            continue;
        };
        let Some((blue, mut rest)) = scan_c_int(rest) else {
            continue;
        };
        // Trailing `" "` in `"%d %d %d %n"` skips zero or more ASCII
        // whitespace characters (including `\n`) before `%n`.
        while let Some(&b) = rest.first() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
                rest = &rest[1..];
            } else {
                break;
            }
        }
        let name = rest.strip_suffix(b"\n").unwrap_or(rest);
        out.push((
            name.to_vec(),
            (
                (red & 0xff) as u8,
                (green & 0xff) as u8,
                (blue & 0xff) as u8,
            ),
        ));
    }
    out
}

/// Convert raw color-name bytes into a Lisp string matching GNU `make_string`
/// (`src/alloc.c:2209-2223`): valid UTF-8 becomes a normal string, while
/// invalid UTF-8 bytes become a unibyte string preserving every byte.
fn make_color_name_lisp_string(bytes: Vec<u8>) -> Value {
    match String::from_utf8(bytes) {
        Ok(valid) => Value::string(valid),
        Err(err) => Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(
            err.into_bytes(),
        )),
    }
}

/// Configure the backend color-resolution policy and query platform color
/// tables once per graphical connection open.
///
/// - `Cocoa` (macOS): queries `[NSColorList availableColorLists]` once per
///   session and installs [`PlatformColorMap::ns_with_entries`] (GNU
///   `ns_get_color`, `src/nsterm.m:2191-2297`).
/// - `Windows` (**UNATTESTED** against a Windows GNU Emacs 31.1 binary; source
///   contract `src/w32fns.c:7173, 7184-7197` at `a360712c9d`): returns early
///   if already initialized; otherwise tries `~/rgb.txt` if readable (and if
///   readable-but-empty falls back to `w32_default_color_map()`, NOT
///   `etc/rgb.txt`), else `data-directory/rgb.txt` / built-in `etc/rgb.txt`,
///   and prepends `add_system_logical_colors_to_map` onto `w32-color-map`.
/// - All other backends (`X11`, `Wayland`, etc.): no-op (keeps the default
///   [`ColorResolutionPolicy::X11`] empty map without host round-trip or
///   face-table invalidation).
fn load_platform_logical_colors(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    backend: neomacs_display_protocol::GraphicalBackend,
) -> Result<(), Flow> {
    match backend {
        neomacs_display_protocol::GraphicalBackend::Cocoa => {
            if eval.platform_colors().is_ns() {
                return Ok(());
            }
            let ns_entries = eval.platform_ns_color_list_entries()?;
            eval.set_platform_colors(neomacs_display_protocol::PlatformColorMap::ns_with_entries(
                ns_entries,
            ));
            return Ok(());
        }
        neomacs_display_protocol::GraphicalBackend::Windows => {}
        _ => return Ok(()),
    }
    // GNU `src/w32fns.c:7173` (`if (window_system_available (NULL)) return Qnil;`,
    // **UNATTESTED** on Windows): a second `x-open-connection` on Windows must
    // not re-read the registry or overwrite user edits to `w32-color-map`.
    if eval.platform_colors().is_win32() {
        return Ok(());
    }
    let entries = eval.platform_logical_colors()?;
    // GNU `src/w32fns.c:7184-7197` (**UNATTESTED** on Windows):
    //   color_file = "~/rgb.txt";
    //   if (NILP (Ffile_readable_p (color_file)))
    //     color_file = Fexpand_file_name ("rgb.txt", Vdata_directory);
    //   Vw32_color_map = Fx_load_color_file (color_file);
    //   if (NILP (Vw32_color_map))
    //     Vw32_color_map = w32_default_color_map ();
    //   add_system_logical_colors_to_map (&Vw32_color_map);
    let colorref = |(r, g, b): (u8, u8, u8)| -> Value {
        Value::fixnum((i64::from(b) << 16) | (i64::from(g) << 8) | i64::from(r))
    };
    let palettergb = |(r, g, b): (u8, u8, u8)| -> Value {
        Value::fixnum(0x0200_0000 | (i64::from(b) << 16) | (i64::from(g) << 8) | i64::from(r))
    };
    let user_rgb_path =
        neovm_eval::emacs_core::eval::data::file_name_expand::expand_file_name("~/rgb.txt", None);
    let mut alist = Value::NIL;
    if let Ok(raw_bytes) = std::fs::read(&user_rgb_path) {
        let parsed = parse_w32_rgb_txt_bytes(&raw_bytes);
        if parsed.is_empty() {
            // Readable but empty `~/rgb.txt`: GNU falls back to
            // `w32_default_color_map()` (`src/w32fns.c:586-849, 7193-7194`),
            // NOT `etc/rgb.txt`.
            for &(name, rgb) in &neomacs_display_protocol::W32_DEFAULT_COLOR_ENTRIES {
                alist = Value::cons(Value::cons(Value::string(name), palettergb(rgb)), alist);
            }
        } else {
            for (name_bytes, rgb) in parsed {
                alist = Value::cons(
                    Value::cons(make_color_name_lisp_string(name_bytes), colorref(rgb)),
                    alist,
                );
            }
        }
    } else {
        let etc_rgb_bytes = eval
            .visible_variable_value_or_nil("data-directory")
            .as_utf8_str()
            .map(str::to_owned)
            .and_then(|dir| {
                let path = neovm_eval::emacs_core::eval::data::file_name_expand::expand_file_name(
                    "rgb.txt",
                    Some(&dir),
                );
                std::fs::read(&path).ok()
            });
        if let Some(raw_bytes) = etc_rgb_bytes {
            let parsed = parse_w32_rgb_txt_bytes(&raw_bytes);
            if parsed.is_empty() {
                for &(name, rgb) in &neomacs_display_protocol::W32_DEFAULT_COLOR_ENTRIES {
                    alist = Value::cons(Value::cons(Value::string(name), palettergb(rgb)), alist);
                }
            } else {
                for (name_bytes, rgb) in parsed {
                    alist = Value::cons(
                        Value::cons(make_color_name_lisp_string(name_bytes), colorref(rgb)),
                        alist,
                    );
                }
            }
        } else {
            for &(name, rgb) in neomacs_display_protocol::X11_COLOR_ENTRIES {
                alist = Value::cons(Value::cons(Value::string(name), colorref(rgb)), alist);
            }
        }
    }
    for (name, rgb) in &entries {
        alist = Value::cons(Value::cons(Value::string(name), colorref(*rgb)), alist);
    }
    eval.assign("w32-color-map", alist);
    eval.set_platform_colors(neomacs_display_protocol::PlatformColorMap::win32(entries));
    Ok(())
}

/// Context-aware variant of `x-close-connection`.
///
/// Live frame designators map to batch-compatible frame-class errors.
#[doc(hidden)]
pub fn builtin_x_close_connection(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("x-close-connection", &args, 1)?;
    if let Some(display) = args.first()
        && live_frame_designator_p(eval, display)
    {
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    }
    match args[0].kind() {
        ValueKind::Nil => Err(signal(
            "error",
            vec![Value::string("X windows are not in use or not initialized")],
        )),
        ValueKind::String => {
            let display = display_string_text(&args[0]).expect("checked string");
            Err(signal(
                "error",
                vec![Value::string(format!("Display {display} can’t be opened"))],
            ))
        }
        _ => {
            if let Some(err) = terminal_not_x_display_error(&args[0]) {
                Err(err)
            } else {
                Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("frame-live-p"), args[0]],
                ))
            }
        }
    }
}

fn graphical_desktop_extent() -> Result<desktop::DesktopExtent, Flow> {
    desktop::DesktopExtent::from_monitors(
        &neovm_eval::emacs_core::builtins::neomacs_monitor_info_snapshot(),
    )
    .map_err(|_| {
        signal(
            "error",
            vec![Value::string("Graphical display geometry is unavailable")],
        )
    })
}

/// Context-aware variant of `x-display-pixel-width`.
///
/// Accepts live frame designators and maps them to the same batch/no-X error
/// class as nil/current-display queries.
#[doc(hidden)]
pub fn builtin_x_display_pixel_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    #[cfg(windows)]
    {
        match w32_server::check_display_info(eval, "x-display-pixel-width", args)? {
            w32_server::W32DisplayInfo::ActiveGui(_) => {
                return Ok(Value::fixnum(graphical_desktop_extent()?.width));
            }
            w32_server::W32DisplayInfo::UninitializedStatic => {
                return Ok(Value::fixnum(w32_server::virtual_screen_pixel_width()));
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(target) = resolve_gui_x_query_target_eval(eval, "x-display-pixel-width", args)?
        {
            // The winit monitor snapshot can be empty (for example a nested Xephyr
            // server before any monitor event); fall back to the X server's own
            // root geometry, which is what GNU reports.
            if let Some(display) = gui_x_display_for_target(eval, target)
                && let Ok((width, _)) = x11_compat::screen_size(&display)
            {
                return Ok(Value::fixnum(width));
            }
            return Ok(Value::fixnum(graphical_desktop_extent()?.width));
        }
        x_optional_display_query_error_eval(eval, "x-display-pixel-width", args)
    }
}

/// Context-aware variant of `x-display-pixel-height`.
///
/// Accepts live frame and terminal designators and maps them to the same
/// batch/no-X error class as nil/current-display queries.
#[doc(hidden)]
pub fn builtin_x_display_pixel_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    #[cfg(windows)]
    {
        match w32_server::check_display_info(eval, "x-display-pixel-height", args)? {
            w32_server::W32DisplayInfo::ActiveGui(_) => {
                return Ok(Value::fixnum(graphical_desktop_extent()?.height));
            }
            w32_server::W32DisplayInfo::UninitializedStatic => {
                return Ok(Value::fixnum(w32_server::virtual_screen_pixel_height()));
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(target) = resolve_gui_x_query_target_eval(eval, "x-display-pixel-height", args)?
        {
            // Match x-display-pixel-width: ask the X server for the root geometry
            // rather than reporting a monitor-derived extent, which can differ
            // from the screen size EXWM lays workspaces out against.
            if let Some(display) = gui_x_display_for_target(eval, target)
                && let Ok((_, height)) = x11_compat::screen_size(&display)
            {
                return Ok(Value::fixnum(height));
            }
            return Ok(Value::fixnum(graphical_desktop_extent()?.height));
        }
        x_optional_display_query_error_eval(eval, "x-display-pixel-height", args)
    }
}

// ---------------------------------------------------------------------------
// Monitor attribute builtins
// ---------------------------------------------------------------------------

/// Context-aware variant of `display-monitor-attributes-list`.
///
/// This populates the `frames` slot from the live frame list.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_display_monitor_attributes_list(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "display-monitor-attributes-list", &args)?;

    let _ = super::window_cmds::ensure_selected_frame_id(eval);
    let frames = eval
        .frame_manager()
        .frame_list()
        .into_iter()
        .map(|fid| Value::make_frame(fid.0))
        .collect::<Vec<_>>();
    Ok(Value::list(vec![make_monitor_alist(Value::list(frames))]))
}

/// Context-aware variant of `frame-monitor-attributes`.
///
/// This populates the `frames` slot from the live frame list.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_frame_monitor_attributes(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_optional_display_designator_eval(eval, "frame-monitor-attributes", &args)?;

    let _ = super::window_cmds::ensure_selected_frame_id(eval);
    let frames = eval
        .frame_manager()
        .frame_list()
        .into_iter()
        .map(|fid| Value::make_frame(fid.0))
        .collect::<Vec<_>>();
    Ok(make_monitor_alist(Value::list(frames)))
}

/// Build a single monitor alist with reasonable default values.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn make_monitor_alist(frames: Value) -> Value {
    // geometry: (x y width height)
    let geometry = Value::list(vec![
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(80),
        Value::fixnum(25),
    ]);

    // workarea: (x y width height)
    let workarea = Value::list(vec![
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(80),
        Value::fixnum(25),
    ]);

    // mm-size: (width-mm height-mm)
    let mm_size = Value::list(vec![Value::NIL, Value::NIL]);

    make_alist(vec![
        (Value::symbol("geometry"), geometry),
        (Value::symbol("workarea"), workarea),
        (Value::symbol("mm-size"), mm_size),
        (Value::symbol("frames"), frames),
    ])
}
#[cfg(test)]
#[path = "tests/display_test.rs"]
mod tests;
