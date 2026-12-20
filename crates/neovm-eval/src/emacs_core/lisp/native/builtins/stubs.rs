use super::*;
use crate::host_effect::contracts::{
    SelectionDataReply, SelectionHostReply, SelectionNameReply, SelectionOfferEntryReply,
    SelectionOfferReply, SelectionQueryHostReply, SelectionQueryReply,
    SelectionRequest as HostSelectionRequest,
};
use neomacs_display_protocol::{
    AtomName, ForeignSelectionEncoding, SelectionData, SelectionExistence, SelectionName,
    SelectionOfferData, SelectionOfferEntry, SelectionOwner, SelectionReply,
    SelectionRequest as ProtocolSelectionRequest, SelectionTarget, SelectionValue, TargetList,
};
use neovm_edit::buffer::{
    BufferManager, CharPos0, CharRange, LispCharPos1, text_props::TextPropertyTable,
};
use neovm_value::display_vocab::{FrameDomain, FrameId};
#[doc(hidden)]
pub use neovm_value::error::{expect_args, expect_args_range, expect_fixnum};
use neovm_value::heap_types::LispString;
use neovm_value::tagged::SymbolMode;
use neovm_value::value::{ValueKind, VecLikeType};

#[path = "selection_step.rs"]
mod selection_step;

// =========================================================================
// fontset.c gap-fill stubs
// =========================================================================

// =========================================================================
// term.c gap-fill stubs
// =========================================================================

#[doc(hidden)]
#[inline]
pub fn builtin_tty_frame_restack(args: Vec<Value>) -> EvalResult {
    builtin_tty_frame_restack_slice(&args)
}

#[doc(hidden)]
pub fn builtin_tty_frame_restack_slice(args: &[Value]) -> EvalResult {
    expect_args_range("tty-frame-restack", &args, 2, 3)?;
    Err(signal(
        "error",
        vec![Value::string("tty-frame-restack is not implemented")],
    ))
}

// =========================================================================
// neomacsfns.c gap-fill stubs
// =========================================================================

#[derive(Clone, Debug, PartialEq)]
pub struct NeomacsMonitorInfo {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// Optional usable workarea `[x, y, width, height]` in the same coordinate
    /// convention as `(x, y, width, height)` (for example macOS `visibleFrame`
    /// excluding menu bar and Dock). Falls back to full monitor geometry when `None`.
    pub workarea: Option<[i32; 4]>,
    pub scale: f64,
    pub width_mm: i32,
    pub height_mm: i32,
    pub name: Option<String>,
}

pub fn set_neomacs_monitor_info(monitors: Vec<NeomacsMonitorInfo>) {
    NEOMACS_MONITORS.with(|slot| *slot.borrow_mut() = monitors);
}

pub fn neomacs_monitor_info_snapshot() -> Vec<NeomacsMonitorInfo> {
    NEOMACS_MONITORS.with(|slot| slot.borrow().clone())
}

fn set_cached_selection_offer(
    selection: &SelectionName,
    offer: Option<std::sync::Arc<SelectionOfferData>>,
) {
    let name = selection.symbol_name().to_owned();
    NEOMACS_SELECTION_OFFERS.with(|slot| {
        let mut offers = slot.borrow_mut();
        if let Some(entry) = offers
            .iter_mut()
            .find(|(cached_name, _)| *cached_name == name)
        {
            entry.1 = offer;
        } else {
            // Keep an explicit cleared tombstone so a later owned read does
            // not resurrect an older Lisp selection entry.
            offers.push((name, offer));
        }
    });
}

/// `None` when this selection has never been stored in the evaluator cache,
/// `Some(None)` after an explicit clear, `Some(Some(offer))` for a live
/// cached offer.
fn cached_selection_offer_state(
    selection: &SelectionName,
) -> Option<Option<std::sync::Arc<SelectionOfferData>>> {
    let name = selection.symbol_name();
    NEOMACS_SELECTION_OFFERS.with(|slot| {
        slot.borrow()
            .iter()
            .find(|(cached_name, _)| cached_name == name)
            .map(|(_, offer)| offer.as_ref().map(std::sync::Arc::clone))
    })
}

fn cached_selection_offer(selection: &SelectionName) -> Option<std::sync::Arc<SelectionOfferData>> {
    cached_selection_offer_state(selection).flatten()
}

fn set_cached_clipboard_text(text: Option<String>) -> Result<(), Flow> {
    let offer = match text {
        Some(text) => Some(std::sync::Arc::new(
            SelectionOfferData::text(&text).map_err(selection_lisp_error)?,
        )),
        None => None,
    };
    set_cached_selection_offer(&SelectionName::Clipboard, offer);
    Ok(())
}

fn cached_clipboard_text() -> Option<String> {
    cached_selection_offer(&SelectionName::Clipboard).and_then(|offer| offer.text_payload())
}

fn set_cached_primary_selection_text(text: Option<String>) -> Result<(), Flow> {
    let offer = match text {
        Some(text) => Some(std::sync::Arc::new(
            SelectionOfferData::text(&text).map_err(selection_lisp_error)?,
        )),
        None => None,
    };
    set_cached_selection_offer(&SelectionName::Primary, offer);
    Ok(())
}

fn cached_primary_selection_text() -> Option<String> {
    cached_selection_offer(&SelectionName::Primary).and_then(|offer| offer.text_payload())
}

/// GNU NS reports monitor geometry in points, the unit frame sizes use;
/// the frontend snapshot holds device pixels.

/// One GUI frame's pixel geometry in GNU `frame_geometry` terms.
///
/// GNU's X backend reads the window-manager decorations from X and treats the
/// Gtk+ menu and tool bars as external widgets: `outer` includes them,
/// `native` excludes them, and `inner` additionally excludes the internal
/// border and the tab bar (src/xfns.c:6778-6958).  Neomacs has no separate
/// toolkit window, so the same quantities come from the frame's stored
/// physical size and realized bar heights.
struct NeomacsGuiFrameGeometry {
    width: i64,
    height: i64,
    left: i64,
    top: i64,
    native_insets: neovm_value::display_vocab::NativeFrameInsets,
    menu_bar_global: bool,
    menu_bar_height: i64,
    tool_bar_native_macos: bool,
    tool_bar_external: bool,
    tool_bar_height: i64,
    tab_bar_height: i64,
    internal_border_width: i64,
    tool_bar_position: Value,
}

/// Resolve FRAME and read its GUI geometry, or nil for a frame that GNU's X
/// backend would not describe (no window system, or no selected frame).
fn neomacs_gui_frame_geometry(
    ctx: &mut crate::emacs_core::eval::Context,
    frame: Option<&Value>,
) -> Result<Option<NeomacsGuiFrameGeometry>, Flow> {
    let frame_id = match frame {
        None => ctx.frame_manager().selected_frame().map(|frame| frame.id),
        Some(value) if value.is_nil() => ctx.frame_manager().selected_frame().map(|frame| frame.id),
        Some(value) if value.is_frame() => {
            let frame_id = FrameId(value.as_frame_id().expect("frame value"));
            if ctx.frame_manager().get(frame_id).is_none() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("frame-live-p"), *value],
                ));
            }
            Some(frame_id)
        }
        Some(value) => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), *value],
            ));
        }
    };
    let Some(frame_id) = frame_id else {
        return Ok(None);
    };
    if ctx
        .frame_manager()
        .get(frame_id)
        .is_none_or(|frame| frame.effective_window_system().is_none())
    {
        return Ok(None);
    }
    let native_origin = match FRAME_GEOMETRY_ORIGIN.get() {
        Some(origin) => origin(ctx, frame_id)?,
        None => None,
    };
    let Some(frame) = ctx.frame_manager().get(frame_id) else {
        return Ok(None);
    };
    let tool_bar_position = frame
        .parameters
        .get(&Value::symbol("tool-bar-position"))
        .copied()
        .filter(|value| !value.is_nil())
        .unwrap_or_else(|| Value::symbol("top"));
    let tool_bar_native_macos = frame.uses_native_macos_tool_bar();
    // GNU `src/nsfns.m:3606-3607`: on macOS NS, `tool-bar-external` reflects
    // `FRAME_EXTERNAL_TOOL_BAR(f)` for every GUI frame (including child frames,
    // which have `tool-bar-lines = 0` -> `nil`).
    let tool_bar_external = if cfg!(target_os = "macos") {
        frame.has_external_macos_tool_bar()
    } else {
        true
    };
    let tool_bar_height = if tool_bar_native_macos {
        i64::from(frame.native_frame_insets.tool_bar_height())
    } else {
        i64::from(frame.reserved_tool_bar_height())
    };
    let (left, top) = native_origin
        .or_else(|| ctx.frame_manager().frame_display_origin(frame_id))
        .unwrap_or((frame.left_pos, frame.top_pos));
    Ok(Some(NeomacsGuiFrameGeometry {
        width: i64::from(frame.width),
        height: i64::from(frame.height),
        left,
        top,
        native_insets: frame.native_frame_insets,
        menu_bar_global: frame.uses_global_macos_menu_bar(),
        menu_bar_height: i64::from(frame.menu_bar_height),
        tool_bar_native_macos,
        tool_bar_external,
        tool_bar_height,
        tab_bar_height: i64::from(frame.tab_bar_height),
        internal_border_width: frame.internal_border_width().max(0),
        tool_bar_position,
    }))
}

/// `(neomacs-frame-geometry &optional FRAME)` -> GNU `frame-geometry` alist.
///
/// Mirrors `Fx_frame_geometry`'s attributes (src/xfns.c:6959) for a Neomacs
/// window: the outer size is the physical window including the client-drawn
/// menu/tool band, while the native edges exclude that band.  The bar sizes
/// are the frame's realized heights, so they stay visible to packages that
/// position child frames.
#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_frame_geometry(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_frame_geometry_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_frame_geometry_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("neomacs-frame-geometry", &args, 0, 1)?;
    neomacs_frame_geometry_value(ctx, args.first())
}

/// The `frame_geometry` alist for a live Neomacs window.
///
/// GNU's `frame-geometry` dispatches to `x-frame-geometry` on an X frame
/// (lisp/frame.el:2164-2214), so the two names answer one value; Neomacs
/// shares this builder between `neomacs-frame-geometry` (its `frame-geometry`
/// arm, lisp/frame.el `'neo`) and `x-frame-geometry`.  A frame with no
/// window system has no rectangle to report and answers nil.
#[doc(hidden)]
pub fn neomacs_frame_geometry_value(
    ctx: &mut crate::emacs_core::eval::Context,
    frame: Option<&Value>,
) -> Result<Value, Flow> {
    let Some(geometry) = neomacs_gui_frame_geometry(ctx, frame)? else {
        return Ok(Value::NIL);
    };
    let outer_width = geometry
        .width
        .saturating_add(i64::from(geometry.native_insets.horizontal()));
    let outer_height = geometry
        .height
        .saturating_add(i64::from(geometry.native_insets.vertical()));
    let menu_width = if geometry.menu_bar_height > 0 {
        geometry.width
    } else {
        0
    };
    // GNU `src/nsfns.m:3573-3575`: on macOS NS, `tool_bar_width` is
    // `outer_width - 2 * internal_border_width` when `tool_bar_height > 0`,
    // and `0` otherwise.
    let tool_width = if geometry.tool_bar_height > 0 {
        if geometry.tool_bar_native_macos {
            (outer_width - 2 * geometry.internal_border_width).max(0)
        } else {
            geometry.width
        }
    } else {
        0
    };
    let tab_width = if geometry.tab_bar_height > 0 {
        (geometry.width - 2 * geometry.internal_border_width).max(0)
    } else {
        0
    };
    let pair = |car: i64, cdr: i64| Value::cons(Value::fixnum(car), Value::fixnum(cdr));
    let entry = |name: &'static str, value: Value| Value::cons(Value::symbol(name), value);
    let (ext_border_w, ext_border_h) = geometry.native_insets.external_border_size();
    let title_bar_h = geometry.native_insets.title_bar_height();
    Ok(Value::list(vec![
        entry("outer-position", pair(geometry.left, geometry.top)),
        entry("outer-size", pair(outer_width, outer_height)),
        entry(
            "external-border-size",
            pair(i64::from(ext_border_w), i64::from(ext_border_h)),
        ),
        entry("outer-border-width", Value::fixnum(0)),
        entry("title-bar-size", pair(0, i64::from(title_bar_h))),
        // On macOS NS (`src/nsfns.m:3604-3605`), the menu bar lives in the
        // system global screen bar outside every window, so GNU reports
        // `(menu-bar-external . nil)` and `(menu-bar-size 0 . 0)`.
        entry(
            "menu-bar-external",
            if geometry.menu_bar_global {
                Value::NIL
            } else {
                Value::T
            },
        ),
        entry("menu-bar-size", pair(menu_width, geometry.menu_bar_height)),
        entry("tab-bar-size", pair(tab_width, geometry.tab_bar_height)),
        entry(
            "tool-bar-external",
            if geometry.tool_bar_external {
                Value::T
            } else {
                Value::NIL
            },
        ),
        entry("tool-bar-position", geometry.tool_bar_position),
        entry("tool-bar-size", pair(tool_width, geometry.tool_bar_height)),
        entry(
            "internal-border-width",
            Value::fixnum(geometry.internal_border_width),
        ),
    ]))
}

/// Live reader and writer for the `neo` arm of `mouse-absolute-pixel-position`.
///
/// The Lisp names stay in the eval subr table so the effect inventory keeps
/// one source. Display installs these pointers from the frame-edges step,
/// which is the first place that can add the frame's native origin. Until
/// that install, a context with no GUI frame answers the constant `(0 . 0)`
/// and a setter that returns nil.
type MouseAbsolutePositionFn = fn(&mut crate::emacs_core::eval::Context, &[Value]) -> EvalResult;

/// Display-owned live native root origin of a GUI frame, in device pixels.
///
/// Installed by the display layer so `frame-geometry` can report the X
/// server's current position after an external window manager moves a frame.
type FrameGeometryOriginFn =
    fn(&mut crate::emacs_core::eval::Context, FrameId) -> Result<Option<(i64, i64)>, Flow>;

static FRAME_GEOMETRY_ORIGIN: std::sync::OnceLock<FrameGeometryOriginFn> =
    std::sync::OnceLock::new();

/// Publish the display-owned native frame-origin query.
#[doc(hidden)]
pub fn install_frame_geometry_origin(origin: FrameGeometryOriginFn) {
    let _ = FRAME_GEOMETRY_ORIGIN.set(origin);
}

struct MouseAbsolutePositionFns {
    read: MouseAbsolutePositionFn,
    write: MouseAbsolutePositionFn,
}

static MOUSE_ABSOLUTE_POSITION: std::sync::OnceLock<MouseAbsolutePositionFns> =
    std::sync::OnceLock::new();

/// Publish the display-owned absolute-pointer pair.
///
/// The first publication wins. Later calls from a second context init see
/// the same function pointers and are ignored.
#[doc(hidden)]
pub fn install_mouse_absolute_pixel_position(
    read: MouseAbsolutePositionFn,
    write: MouseAbsolutePositionFn,
) {
    let _ = MOUSE_ABSOLUTE_POSITION.set(MouseAbsolutePositionFns { read, write });
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_mouse_absolute_pixel_position(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_mouse_absolute_pixel_position_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_mouse_absolute_pixel_position_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if let Some(hooks) = MOUSE_ABSOLUTE_POSITION.get() {
        return (hooks.read)(ctx, args);
    }
    expect_args("neomacs-mouse-absolute-pixel-position", &args, 0)?;
    Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)))
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_set_mouse_absolute_pixel_position(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_set_mouse_absolute_pixel_position_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_set_mouse_absolute_pixel_position_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if let Some(hooks) = MOUSE_ABSOLUTE_POSITION.get() {
        return (hooks.write)(ctx, args);
    }
    expect_args("neomacs-set-mouse-absolute-pixel-position", &args, 2)?;
    Ok(Value::NIL)
}

fn symbol_value(name: &str) -> Value {
    match name {
        "nil" => Value::NIL,
        "t" => Value::T,
        other if other.starts_with(':') => Value::from_kw_id(neovm_value::intern::intern(other)),
        other => Value::from_sym_id(neovm_value::intern::intern(other)),
    }
}

fn selection_lisp_error(err: impl std::fmt::Display) -> Flow {
    signal("error", vec![Value::string(err.to_string())])
}

fn foreign_unibyte_value(bytes: Vec<u8>, tag: Option<ForeignSelectionEncoding>) -> Value {
    let len = bytes.len();
    let raw = Value::heap_string(LispString::from_unibyte(bytes));
    if let Some(encoding) = tag
        && len > 0
    {
        let mut properties = TextPropertyTable::new();
        properties.put_property_in_char_range(
            CharRange::new(CharPos0::new(0), CharPos0::new(len)),
            Value::symbol("foreign-selection"),
            Value::symbol(encoding.lisp_symbol_name()),
        );
        neovm_value::value::set_string_text_properties_table_for_value(raw, properties);
    }
    raw
}

pub(super) fn selection_data_to_lisp(
    data: SelectionData,
    tag: Option<ForeignSelectionEncoding>,
) -> Value {
    match data {
        SelectionData::Bytes(bytes) => foreign_unibyte_value(bytes.as_slice().to_vec(), tag),
        SelectionData::Atom(atom) => symbol_value(atom.as_str()),
        SelectionData::Atoms(atoms) => Value::vector(
            atoms
                .iter()
                .map(|atom| symbol_value(atom.as_str()))
                .collect(),
        ),
        SelectionData::Int16(value) => Value::fixnum(i64::from(value)),
        SelectionData::UInt16(value) => Value::fixnum(i64::from(value)),
        SelectionData::Int16List(values) => Value::vector(
            values
                .iter()
                .map(|v| Value::fixnum(i64::from(*v)))
                .collect(),
        ),
        SelectionData::UInt16List(values) => Value::vector(
            values
                .iter()
                .map(|v| Value::fixnum(i64::from(*v)))
                .collect(),
        ),
        SelectionData::Int32(value) => Value::fixnum(i64::from(value)),
        SelectionData::UInt32(value) => Value::fixnum(i64::from(value)),
        SelectionData::Int32List(values) => Value::vector(
            values
                .iter()
                .map(|v| Value::fixnum(i64::from(*v)))
                .collect(),
        ),
        SelectionData::UInt32List(values) => Value::vector(
            values
                .iter()
                .map(|v| Value::fixnum(i64::from(*v)))
                .collect(),
        ),
        SelectionData::Null => Value::symbol("NULL"),
    }
}

fn local_selection_value_for_entry(
    entry: &SelectionOfferEntry,
    decoded_text: Option<&str>,
) -> SelectionValue {
    if let Some(text) = decoded_text
        && matches!(entry.data(), SelectionData::Bytes(_))
        && matches!(
            entry.advertised().known(),
            Some(
                neomacs_display_protocol::KnownTarget::String
                    | neomacs_display_protocol::KnownTarget::Utf8String
                    | neomacs_display_protocol::KnownTarget::Text
                    | neomacs_display_protocol::KnownTarget::CompoundText
                    | neomacs_display_protocol::KnownTarget::TextPlain
                    | neomacs_display_protocol::KnownTarget::TextPlainUtf8
                    | neomacs_display_protocol::KnownTarget::CString
            )
        )
    {
        return SelectionValue::Decoded(text.to_owned());
    }
    SelectionValue::Data(entry.data().clone())
}

pub(super) fn selection_value_to_lisp(value: SelectionValue) -> Value {
    match value {
        SelectionValue::Decoded(text) => Value::string(text),
        SelectionValue::Data(data) => selection_data_to_lisp(data, None),
        SelectionValue::Foreign { data, encoding } => selection_data_to_lisp(data, Some(encoding)),
    }
}

fn lisp_symbol_name(ctx: &crate::emacs_core::eval::Context, value: &Value) -> Option<&'static str> {
    if value.is_nil() {
        Some("nil")
    } else if value.is_t() {
        Some("t")
    } else {
        value.as_symbol_name(ctx.symbol_mode())
    }
}

fn expect_symbol_name(
    ctx: &crate::emacs_core::eval::Context,
    value: &Value,
    function: &'static str,
) -> Result<&'static str, Flow> {
    lisp_symbol_name(ctx, value)
        .ok_or_else(|| {
            signal(
                "wrong-type-argument",
                vec![Value::symbol("symbolp"), *value],
            )
        })
        .map_err(|flow| {
            let _ = function;
            flow
        })
}

fn selection_name_from_lisp(
    ctx: &crate::emacs_core::eval::Context,
    value: &Value,
) -> Result<SelectionName, Flow> {
    let name = expect_symbol_name(ctx, value, "selection")?;
    SelectionName::from_symbol_name(name).map_err(selection_lisp_error)
}

fn selection_query_from_lisp(
    ctx: &crate::emacs_core::eval::Context,
    value: &Value,
) -> Result<ProtocolSelectionRequest, Flow> {
    let name = expect_symbol_name(ctx, value, "neomacs-selection-get")?;
    let target = SelectionTarget::new(name).map_err(selection_lisp_error)?;
    match target.known() {
        Some(neomacs_display_protocol::KnownTarget::Targets) => {
            Ok(ProtocolSelectionRequest::Targets)
        }
        Some(neomacs_display_protocol::KnownTarget::Timestamp) => {
            Ok(ProtocolSelectionRequest::Timestamp)
        }
        _ => Ok(ProtocolSelectionRequest::from_target(target)),
    }
}

/// GNU `cons_to_signed`/`cons_to_unsigned`: a fixnum or a 16-bit
/// high/low cons pair `(ash n -16) . (logand n 65535)`.
fn selection_integer_from_lisp(value: &Value) -> Option<i64> {
    if let Some(number) = value.as_fixnum() {
        return Some(number);
    }
    if value.is_cons() {
        let high = value.cons_car().as_fixnum()?;
        let low = value.cons_cdr().as_fixnum()?;
        if !(0..=0xffff).contains(&low) {
            return None;
        }
        let combined = (high << 16) | low;
        if (-32768..=65535).contains(&high) {
            return Some(combined);
        }
    }
    None
}

fn selection_offer_is_proper_list(value: Value) -> bool {
    let mut slow = value;
    let mut fast = value;
    loop {
        if fast.is_nil() {
            return true;
        }
        if !fast.is_cons() {
            return true;
        }
        let first_step = fast.cons_cdr();
        if first_step.is_nil() {
            return true;
        }
        if !first_step.is_cons() {
            return true;
        }
        let second_step = first_step.cons_cdr();
        slow = slow.cons_cdr();
        if slow.bits() == second_step.bits() {
            return false;
        }
        fast = second_step;
    }
}

fn lisp_data_to_selection_data(
    ctx: &crate::emacs_core::eval::Context,
    value: &Value,
) -> Result<(Option<AtomName>, SelectionData), Flow> {
    let mode = ctx.symbol_mode();
    let mut obj = *value;
    let mut wire_type: Option<AtomName> = None;
    if obj.is_cons() {
        let car = obj.cons_car();
        if let Some(type_name) = lisp_symbol_name(ctx, &car) {
            wire_type = Some(AtomName::new(type_name.to_owned()).map_err(selection_lisp_error)?);
            obj = obj.cons_cdr();
            if obj.is_cons() && obj.cons_cdr().is_nil() {
                obj = obj.cons_car();
            }
        }
    }
    if wire_type
        .as_ref()
        .is_some_and(|name| name.as_str() == "NULL")
    {
        return Ok((wire_type, SelectionData::Null));
    }
    let data = match obj.kind() {
        ValueKind::String => {
            let string = obj.as_lisp_string().expect("string kind");
            if string.schars() < string.sbytes() {
                return Err(selection_lisp_error(
                    "Non-ASCII string must be encoded in advance",
                ));
            }
            SelectionData::Bytes(neomacs_display_protocol::SelectionBytes::new(
                string.as_bytes().to_vec(),
            ))
        }
        ValueKind::Nil => SelectionData::Atom(AtomName::new("nil").map_err(selection_lisp_error)?),
        ValueKind::T => SelectionData::Atom(AtomName::new("t").map_err(selection_lisp_error)?),
        ValueKind::Symbol(_) => {
            let name = obj.as_symbol_name(mode).expect("symbol name");
            if name == "NULL" {
                SelectionData::Null
            } else {
                SelectionData::Atom(AtomName::new(name.to_owned()).map_err(selection_lisp_error)?)
            }
        }
        ValueKind::Fixnum(number) => match i16::try_from(number) {
            Ok(value) => SelectionData::Int16(value),
            Err(_) => match i32::try_from(number) {
                Ok(value) => SelectionData::Int32(value),
                Err(_) => return Err(selection_lisp_error("Unrecognized selection data")),
            },
        },
        ValueKind::Cons => {
            let Some(combined) = selection_integer_from_lisp(&obj) else {
                return Err(selection_lisp_error("Unrecognized selection data"));
            };
            if let Ok(value) = i32::try_from(combined) {
                SelectionData::Int32(value)
            } else if let Ok(value) = u32::try_from(combined) {
                SelectionData::UInt32(value)
            } else {
                return Err(selection_lisp_error("Unrecognized selection data"));
            }
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            let items = obj.as_vector_data().expect("vector").to_vec();
            if items
                .iter()
                .all(|item| lisp_symbol_name(ctx, item).is_some())
            {
                let mut atoms = Vec::with_capacity(items.len());
                for item in items {
                    let name = lisp_symbol_name(ctx, &item).expect("checked symbol");
                    atoms.push(AtomName::new(name.to_owned()).map_err(selection_lisp_error)?);
                }
                SelectionData::Atoms(atoms)
            } else if items.iter().all(|item| {
                item.as_fixnum()
                    .is_some_and(|number| i16::try_from(number).is_ok())
            }) {
                SelectionData::Int16List(
                    items
                        .iter()
                        .map(|item| {
                            i16::try_from(item.as_fixnum().expect("fixnum")).expect("checked")
                        })
                        .collect(),
                )
            } else {
                let Some(numbers) = items
                    .iter()
                    .map(selection_integer_from_lisp)
                    .collect::<Option<Vec<i64>>>()
                else {
                    return Err(selection_lisp_error(
                        "All elements of selection vector must have same type",
                    ));
                };
                if numbers.iter().all(|n| i32::try_from(*n).is_ok()) {
                    SelectionData::Int32List(
                        numbers
                            .iter()
                            .map(|n| i32::try_from(*n).expect("checked"))
                            .collect(),
                    )
                } else if numbers.iter().all(|n| u32::try_from(*n).is_ok()) {
                    SelectionData::UInt32List(
                        numbers
                            .iter()
                            .map(|n| u32::try_from(*n).expect("checked"))
                            .collect(),
                    )
                } else {
                    return Err(selection_lisp_error("Unrecognized selection data"));
                }
            }
        }
        _ => return Err(selection_lisp_error("Unrecognized selection data")),
    };
    Ok((wire_type, data))
}

const SELECTION_DECODED_TEXT_TARGET: &str = "_NEOMACS_DECODED_TEXT";

pub(crate) fn selection_offer_from_lisp(
    ctx: &crate::emacs_core::eval::Context,
    value: &Value,
) -> Result<Option<std::sync::Arc<SelectionOfferData>>, Flow> {
    if value.is_nil() {
        return Ok(None);
    }
    if !selection_offer_is_proper_list(*value) {
        return Err(signal("circular-list", vec![*value]));
    }
    let mut cursor = *value;
    let mut entries = Vec::new();
    let mut decoded_text: Option<String> = None;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        if !entry.is_cons() {
            return Err(signal(
                "wrong-type-argument",
                vec![Value::symbol("consp"), entry],
            ));
        }
        let target_value = entry.cons_car();
        let data_value = entry.cons_cdr();
        let target_name = expect_symbol_name(ctx, &target_value, "neomacs-selection-set")?;
        if target_name == SELECTION_DECODED_TEXT_TARGET {
            if decoded_text.is_some() {
                return Err(selection_lisp_error(
                    neomacs_display_protocol::NameError::DuplicateTarget,
                ));
            }
            let (wire_type, data) = lisp_data_to_selection_data(ctx, &data_value)?;
            if wire_type.is_some() {
                return Err(selection_lisp_error(
                    "Decoded selection text must be a plain string",
                ));
            }
            let SelectionData::Bytes(bytes) = data else {
                return Err(selection_lisp_error(
                    "Decoded selection text must be a string",
                ));
            };
            decoded_text =
                Some(String::from_utf8(bytes.as_slice().to_vec()).map_err(selection_lisp_error)?);
            cursor = cursor.cons_cdr();
            continue;
        }
        let target = SelectionTarget::new(target_name).map_err(selection_lisp_error)?;
        let (wire_type, data) = lisp_data_to_selection_data(ctx, &data_value)?;
        entries.push(SelectionOfferEntry::new(target, wire_type, data));
        cursor = cursor.cons_cdr();
    }
    if !cursor.is_nil() {
        return Err(signal(
            "wrong-type-argument",
            vec![Value::symbol("listp"), *value],
        ));
    }
    let offer = SelectionOfferData::new_with_decoded_text(entries, decoded_text)
        .map_err(selection_lisp_error)?;
    Ok(Some(std::sync::Arc::new(offer)))
}

fn selection_name_reply(name: SelectionName) -> SelectionNameReply {
    if name.is_primary() {
        SelectionNameReply::Primary
    } else if name.is_clipboard() {
        SelectionNameReply::Clipboard
    } else if name.is_secondary() {
        SelectionNameReply::Secondary
    } else {
        SelectionNameReply::Named(name.symbol_name().to_owned())
    }
}

fn selection_query_reply(request: ProtocolSelectionRequest) -> SelectionQueryReply {
    match request {
        ProtocolSelectionRequest::Targets => SelectionQueryReply::Targets,
        ProtocolSelectionRequest::Timestamp => SelectionQueryReply::Timestamp,
        ProtocolSelectionRequest::Target(target) => {
            SelectionQueryReply::Target(target.as_str().to_owned())
        }
    }
}

fn selection_data_to_reply(data: &SelectionData) -> SelectionDataReply {
    match data {
        SelectionData::Bytes(bytes) => SelectionDataReply::Bytes(bytes.as_slice().to_vec()),
        SelectionData::Atom(atom) => SelectionDataReply::Atom(atom.as_str().to_owned()),
        SelectionData::Atoms(atoms) => {
            SelectionDataReply::Atoms(atoms.iter().map(|atom| atom.as_str().to_owned()).collect())
        }
        SelectionData::Int16(value) => SelectionDataReply::Int16(*value),
        SelectionData::UInt16(value) => SelectionDataReply::UInt16(*value),
        SelectionData::Int16List(values) => SelectionDataReply::Int16List(values.clone()),
        SelectionData::UInt16List(values) => SelectionDataReply::UInt16List(values.clone()),
        SelectionData::Int32(value) => SelectionDataReply::Int32(*value),
        SelectionData::UInt32(value) => SelectionDataReply::UInt32(*value),
        SelectionData::Int32List(values) => SelectionDataReply::Int32List(values.clone()),
        SelectionData::UInt32List(values) => SelectionDataReply::UInt32List(values.clone()),
        SelectionData::Null => SelectionDataReply::Null,
    }
}

fn selection_offer_to_reply(
    offer: &SelectionOfferData,
    generation: neomacs_display_protocol::SelectionGeneration,
) -> SelectionOfferReply {
    SelectionOfferReply {
        entries: offer
            .entries()
            .iter()
            .map(|entry| SelectionOfferEntryReply {
                advertised: entry.advertised().as_str().to_owned(),
                wire_type: entry.wire_type().map(|name| name.as_str().to_owned()),
                data: selection_data_to_reply(entry.data()),
            })
            .collect(),
        decoded_text: offer.decoded_text().map(str::to_owned),
        request_time: offer.request_time(),
        generation: generation.value(),
    }
}

pub(super) fn host_selection_get_request(
    ctx: &crate::emacs_core::eval::Context,
    args: &[Value],
) -> Result<HostSelectionRequest, Flow> {
    expect_args("neomacs-selection-get", args, 2)?;
    let selection = selection_name_from_lisp(ctx, &args[0])?;
    let query = selection_query_from_lisp(ctx, &args[1])?;
    Ok(HostSelectionRequest::SelectionGet {
        selection: selection_name_reply(selection),
        query: selection_query_reply(query),
    })
}

fn selection_offer_request_time(args: &[Value]) -> bool {
    args.get(2).is_some_and(|value| !value.is_nil())
}

fn selection_offer_generation(
    args: &[Value],
) -> Result<neomacs_display_protocol::SelectionGeneration, Flow> {
    let Some(value) = args.get(3) else {
        return Ok(neomacs_display_protocol::SelectionGeneration::UNSPECIFIED);
    };
    if value.is_nil() {
        return Ok(neomacs_display_protocol::SelectionGeneration::UNSPECIFIED);
    }
    let Some(raw) = value
        .as_fixnum()
        .and_then(|value| u64::try_from(value).ok())
    else {
        return Err(selection_lisp_error(
            "Selection ownership generation must be a non-negative integer",
        ));
    };
    Ok(neomacs_display_protocol::SelectionGeneration::new(raw))
}

fn selection_offer_with_request_time(
    offer: Option<std::sync::Arc<SelectionOfferData>>,
    request_time: bool,
    generation: neomacs_display_protocol::SelectionGeneration,
) -> Option<std::sync::Arc<SelectionOfferData>> {
    offer.map(|offer| {
        if offer.request_time() == request_time && offer.generation() == generation {
            offer
        } else {
            std::sync::Arc::new(
                offer
                    .as_ref()
                    .clone()
                    .with_request_time(request_time)
                    .with_generation(generation),
            )
        }
    })
}

pub(super) fn host_selection_set_request(
    ctx: &crate::emacs_core::eval::Context,
    args: &[Value],
) -> Result<HostSelectionRequest, Flow> {
    expect_args_range("neomacs-selection-set", args, 2, 4)?;
    let selection = selection_name_from_lisp(ctx, &args[0])?;
    let offer = selection_offer_from_lisp(ctx, &args[1])?;
    let generation = selection_offer_generation(args)?;
    let offer =
        selection_offer_with_request_time(offer, selection_offer_request_time(args), generation);
    Ok(HostSelectionRequest::SelectionSet {
        selection: selection_name_reply(selection),
        offer: offer
            .as_deref()
            .map(|offer| selection_offer_to_reply(offer, generation)),
    })
}

pub(super) fn host_selection_exists_request(
    ctx: &crate::emacs_core::eval::Context,
    args: &[Value],
) -> Result<HostSelectionRequest, Flow> {
    expect_args("neomacs-selection-exists-p", args, 1)?;
    let selection = selection_name_from_lisp(ctx, &args[0])?;
    Ok(HostSelectionRequest::SelectionExists {
        selection: selection_name_reply(selection),
    })
}

pub(super) fn host_selection_owner_request(
    ctx: &crate::emacs_core::eval::Context,
    args: &[Value],
) -> Result<HostSelectionRequest, Flow> {
    expect_args("neomacs-selection-owner", args, 1)?;
    let selection = selection_name_from_lisp(ctx, &args[0])?;
    Ok(HostSelectionRequest::SelectionOwner {
        selection: selection_name_reply(selection),
    })
}

fn owner_symbol(owner: SelectionOwner) -> Value {
    Value::symbol(match owner {
        SelectionOwner::ThisProcess => "this-process",
        SelectionOwner::OtherProcess => "other-process",
        SelectionOwner::None => "none",
        SelectionOwner::Unknown => "unknown",
    })
}

pub(super) fn host_selection_reply_to_lisp(reply: &SelectionHostReply) -> Result<Value, Flow> {
    match reply {
        SelectionHostReply::Selection(SelectionQueryHostReply::Targets(targets)) => {
            Ok(Value::vector(
                targets
                    .iter()
                    .map(|target| symbol_value(target.as_str()))
                    .collect(),
            ))
        }
        SelectionHostReply::Selection(SelectionQueryHostReply::Data(value)) => {
            let protocol = crate::host_effect::selection::value_reply_to_protocol(value.clone())
                .map_err(selection_lisp_error)?;
            Ok(selection_value_to_lisp(protocol))
        }
        SelectionHostReply::Selection(SelectionQueryHostReply::Absent) => Ok(Value::NIL),
        SelectionHostReply::Exists(exists) => Ok(Value::bool_val(*exists)),
        SelectionHostReply::Owner(owner) => Ok(Value::symbol(match owner {
            crate::host_effect::contracts::SelectionOwnerReply::ThisProcess => "this-process",
            crate::host_effect::contracts::SelectionOwnerReply::OtherProcess => "other-process",
            crate::host_effect::contracts::SelectionOwnerReply::None => "none",
            crate::host_effect::contracts::SelectionOwnerReply::Unknown => "unknown",
        })),
        SelectionHostReply::HostError(message) => {
            Err(signal("error", vec![Value::string(message.clone())]))
        }
        _ => Err(signal(
            "error",
            vec![Value::string(
                "neovm internal error: selection reply does not match its request",
            )],
        )),
    }
}

pub(crate) fn selection_protocol_reply_to_lisp(reply: SelectionReply) -> Value {
    match reply {
        SelectionReply::Targets(targets) => Value::vector(
            targets
                .into_vec()
                .into_iter()
                .map(|target| symbol_value(target.as_str()))
                .collect(),
        ),
        SelectionReply::Data(value) => selection_value_to_lisp(value),
        SelectionReply::Absent(_) => Value::NIL,
    }
}

/// Query the display host for SELECTION's ownership on the evaluator side.
///
/// Main holds the host locally; routed workers reach it through the host
/// service hop. `None` means this session has no display host to ask.
fn selection_owner_for_local_read(
    ctx: &mut crate::emacs_core::eval::Context,
    selection: &SelectionName,
) -> Result<Option<crate::host_effect::contracts::SelectionOwnerReply>, Flow> {
    use crate::host_effect::contracts::SelectionOwnerReply;
    if ctx.local_display_host_ref().is_some() {
        let owner = ctx
            .with_reclaim_suspended_for_display_host("stubs::local_selection_owner", |host| {
                host.selection_owner(selection.clone())
            })
            .and_then(Result::ok)
            .unwrap_or(SelectionOwner::Unknown);
        return Ok(Some(match owner {
            SelectionOwner::ThisProcess => SelectionOwnerReply::ThisProcess,
            SelectionOwner::OtherProcess => SelectionOwnerReply::OtherProcess,
            SelectionOwner::None => SelectionOwnerReply::None,
            SelectionOwner::Unknown => SelectionOwnerReply::Unknown,
        }));
    }
    if ctx.host_route_tier().is_routed() {
        let request = HostSelectionRequest::SelectionOwner {
            selection: selection_name_reply(selection.clone()),
        };
        return match ctx.green_host_selection(request)? {
            SelectionHostReply::Owner(owner) => Ok(Some(owner)),
            _ => Ok(None),
        };
    }
    Ok(None)
}

fn selection_request_is_text_target(request: &ProtocolSelectionRequest) -> bool {
    use neomacs_display_protocol::KnownTarget;
    let ProtocolSelectionRequest::Target(target) = request else {
        return false;
    };
    matches!(
        target.known(),
        Some(
            KnownTarget::String
                | KnownTarget::Utf8String
                | KnownTarget::Text
                | KnownTarget::CompoundText
                | KnownTarget::CString
                | KnownTarget::TextPlainUtf8
                | KnownTarget::TextPlain
        )
    )
}

/// Apply the same local-read ownership rule as `gui-backend-get-selection`:
/// a local reply is authoritative when this process owns the selection, or
/// when the owner is unobservable and the request is for metadata or a
/// non-text target. Text reads with an unknown owner must reach the host so
/// a foreign owner is not masked by a stale local cache.
fn local_read_allowed_by_owner(
    owner: Option<crate::host_effect::contracts::SelectionOwnerReply>,
    request: &ProtocolSelectionRequest,
) -> bool {
    use crate::host_effect::contracts::SelectionOwnerReply;
    match owner {
        None => true,
        Some(SelectionOwnerReply::ThisProcess) => true,
        Some(SelectionOwnerReply::Unknown) => {
            matches!(request, ProtocolSelectionRequest::Targets)
                || !selection_request_is_text_target(request)
        }
        Some(SelectionOwnerReply::OtherProcess | SelectionOwnerReply::None) => false,
    }
}

/// Resolve an owned selection read on the evaluator before routing to the
/// display host: the native worker may need this same evaluator to service a
/// request-time conversion, which would deadlock the synchronous host wait.
pub(crate) fn local_selection_read_reply(
    ctx: &mut crate::emacs_core::eval::Context,
    selection: &SelectionName,
    request: &ProtocolSelectionRequest,
) -> Result<Option<SelectionReply>, Flow> {
    if matches!(request, ProtocolSelectionRequest::Timestamp) {
        return Ok(None);
    }
    let owner = selection_owner_for_local_read(ctx, selection)?;
    if !local_read_allowed_by_owner(owner, request) {
        return Ok(None);
    }
    // The cache is authoritative once it has been touched: an explicit clear
    // returns no local reply, and a cached offer pins the only Lisp entry
    // generation allowed to answer. An untouched cache (hosted renders or
    // tests that bypass the Rust setter) lets the current Lisp entry answer.
    let generation = match cached_selection_offer_state(selection) {
        Some(None) => return Ok(None),
        Some(Some(offer)) => match i64::try_from(offer.generation().value()) {
            Ok(raw) => Value::fixnum(raw),
            Err(_) => return Ok(None),
        },
        None => Value::NIL,
    };
    let selection_symbol = Value::from_sym_id(intern(selection.symbol_name()));
    match request {
        ProtocolSelectionRequest::Targets => {
            let function = intern("neo--selection-refresh-offer");
            if !ctx.obarray.fboundp_id(function) {
                return Ok(None);
            }
            let value = ctx.funcall_general(
                Value::from_sym_id(function),
                vec![selection_symbol, generation],
            )?;
            let Some(offer) = selection_offer_from_lisp(ctx, &value)? else {
                return Ok(None);
            };
            Ok(Some(SelectionReply::Targets(TargetList::new(
                offer
                    .entries()
                    .iter()
                    .map(|entry| entry.advertised().clone())
                    .collect::<Vec<_>>(),
            ))))
        }
        ProtocolSelectionRequest::Target(target) => {
            let function = intern("neo--selection-refresh-target");
            if !ctx.obarray.fboundp_id(function) {
                return Ok(None);
            }
            let value = ctx.funcall_general(
                Value::from_sym_id(function),
                vec![
                    selection_symbol,
                    Value::from_sym_id(intern(target.as_str())),
                    generation,
                ],
            )?;
            if value.is_nil() {
                return Ok(Some(SelectionReply::Absent(
                    neomacs_display_protocol::SelectionAbsence::TargetUnavailable,
                )));
            }
            if let Some(name) = lisp_symbol_name(ctx, &value) {
                match name {
                    "neo--selection-no-entry" | "neo--selection-refresh-failed" => {
                        return Ok(None);
                    }
                    _ => {
                        return Err(signal(
                            "error",
                            vec![Value::string(
                                "neovm internal error: selection target refresh",
                            )],
                        ));
                    }
                }
            }
            let Some(offer) = selection_offer_from_lisp(ctx, &value)? else {
                return Ok(None);
            };
            let reply = match offer.entry_for(target) {
                Some(entry) => SelectionReply::Data(local_selection_value_for_entry(
                    entry,
                    offer.decoded_text(),
                )),
                None => SelectionReply::Absent(
                    neomacs_display_protocol::SelectionAbsence::TargetUnavailable,
                ),
            };
            Ok(Some(reply))
        }
        ProtocolSelectionRequest::Timestamp => Ok(None),
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_selection_get(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_selection_get_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_selection_get_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    selection_step::selection_get(selection_step::installed(ctx), ctx, args).into_direct()
}

fn direct_neomacs_selection_get(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-selection-get", &args, 2)?;
    let request = host_selection_get_request(ctx, &args)?;
    let HostSelectionRequest::SelectionGet { selection, query } = request else {
        unreachable!("host_selection_get_request returns SelectionGet");
    };
    let selection = crate::host_effect::selection::selection_name_to_protocol(selection)
        .map_err(selection_lisp_error)?;
    let query = crate::host_effect::selection::selection_query_to_protocol(query)
        .map_err(selection_lisp_error)?;
    if let Some(reply) = local_selection_read_reply(ctx, &selection, &query)? {
        return Ok(selection_protocol_reply_to_lisp(reply));
    }
    let reply = if let Some(res) = ctx
        .with_reclaim_suspended_for_display_host("stubs::selection_get", |host| {
            host.selection_get(selection.clone(), query.clone())
        }) {
        res.map_err(selection_lisp_error)?
    } else {
        let cached = cached_selection_offer(&selection);
        match (cached, query) {
            (Some(offer), ProtocolSelectionRequest::Targets) => {
                SelectionReply::Targets(TargetList::new(
                    offer
                        .entries()
                        .iter()
                        .map(|entry| entry.advertised().clone()),
                ))
            }
            (Some(offer), ProtocolSelectionRequest::Target(target)) => {
                match offer.entry_for(&target) {
                    Some(entry) => SelectionReply::Data(local_selection_value_for_entry(
                        entry,
                        offer.decoded_text(),
                    )),
                    None => SelectionReply::Absent(
                        neomacs_display_protocol::SelectionAbsence::TargetUnavailable,
                    ),
                }
            }
            (Some(_), ProtocolSelectionRequest::Timestamp) => SelectionReply::Absent(
                neomacs_display_protocol::SelectionAbsence::TargetUnavailable,
            ),
            (None, _) => {
                SelectionReply::Absent(neomacs_display_protocol::SelectionAbsence::NoSelection)
            }
        }
    };
    Ok(selection_protocol_reply_to_lisp(reply))
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_selection_set(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_selection_set_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_selection_set_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    selection_step::selection_set(selection_step::installed(ctx), ctx, args).into_direct()
}

fn direct_neomacs_selection_set(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("neomacs-selection-set", &args, 2, 4)?;
    let selection = selection_name_from_lisp(ctx, &args[0])?;
    let offer = selection_offer_from_lisp(ctx, &args[1])?;
    let generation = selection_offer_generation(&args)?;
    let offer =
        selection_offer_with_request_time(offer, selection_offer_request_time(&args), generation);
    if let Some(res) = ctx.with_reclaim_suspended_for_display_host("stubs::selection_set", |host| {
        host.selection_set(selection.clone(), offer.clone())
    }) {
        res.map_err(selection_lisp_error)?;
    }
    set_cached_selection_offer(&selection, offer);
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_selection_exists_p(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_selection_exists_p_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_selection_exists_p_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    selection_step::selection_exists(selection_step::installed(ctx), ctx, args).into_direct()
}

fn direct_neomacs_selection_exists_p(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-selection-exists-p", &args, 1)?;
    let selection = selection_name_from_lisp(ctx, &args[0])?;
    let exists = if let Some(res) = ctx
        .with_reclaim_suspended_for_display_host("stubs::selection_exists", |host| {
            host.selection_exists(selection.clone())
        }) {
        res.map_err(selection_lisp_error)? == SelectionExistence::Present
    } else {
        cached_selection_offer(&selection).is_some()
    };
    Ok(Value::bool_val(exists))
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_selection_owner(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_selection_owner_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_selection_owner_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    selection_step::selection_owner(selection_step::installed(ctx), ctx, args).into_direct()
}

fn direct_neomacs_selection_owner(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-selection-owner", &args, 1)?;
    let selection = selection_name_from_lisp(ctx, &args[0])?;
    let owner = if let Some(res) = ctx
        .with_reclaim_suspended_for_display_host("stubs::selection_owner", |host| {
            host.selection_owner(selection.clone())
        }) {
        res.map_err(selection_lisp_error)?
    } else {
        if cached_selection_offer(&selection).is_some() {
            SelectionOwner::ThisProcess
        } else if selection.is_primary() {
            SelectionOwner::None
        } else {
            SelectionOwner::Unknown
        }
    };
    Ok(owner_symbol(owner))
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_clipboard_set(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_clipboard_set_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_clipboard_set_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    selection_step::clipboard_set(selection_step::installed(ctx), ctx, args).into_direct()
}

fn direct_neomacs_clipboard_set(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-clipboard-set", &args, 1)?;
    let text = match args[0].kind() {
        ValueKind::Nil => None,
        ValueKind::String => args[0]
            .as_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes())),
        _ => Some(format!("{}", args[0])),
    };
    if let Some(res) = ctx
        .with_reclaim_suspended_for_display_host("stubs::set_clipboard_text", |host| {
            host.set_clipboard_text(text.as_deref())
        })
    {
        res.map_err(|err| signal("error", vec![Value::string(err)]))?;
    } else {
        set_cached_clipboard_text(text)?;
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_clipboard_get(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_clipboard_get_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_clipboard_get_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    selection_step::clipboard_get(selection_step::installed(ctx), ctx, args).into_direct()
}

fn direct_neomacs_clipboard_get(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-clipboard-get", &args, 0)?;
    let value = if let Some(res) = ctx
        .with_reclaim_suspended_for_display_host("stubs::clipboard_text", |host| {
            host.clipboard_text()
        }) {
        res.map_err(|err| signal("error", vec![Value::string(err)]))?
    } else {
        cached_clipboard_text().map(SelectionValue::Decoded)
    };
    Ok(value.map(selection_value_to_lisp).unwrap_or(Value::NIL))
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_primary_selection_set(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_primary_selection_set_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_primary_selection_set_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    selection_step::primary_selection_set(selection_step::installed(ctx), ctx, args).into_direct()
}

fn direct_neomacs_primary_selection_set(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-primary-selection-set", &args, 1)?;
    let text = match args[0].kind() {
        ValueKind::Nil => None,
        ValueKind::String => args[0]
            .as_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes())),
        _ => Some(format!("{}", args[0])),
    };
    if let Some(res) = ctx
        .with_reclaim_suspended_for_display_host("stubs::set_primary_selection_text", |host| {
            host.set_primary_selection_text(text.as_deref())
        })
    {
        res.map_err(|err| signal("error", vec![Value::string(err)]))?;
    } else {
        set_cached_primary_selection_text(text)?;
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_primary_selection_get(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_primary_selection_get_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_primary_selection_get_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    selection_step::primary_selection_get(selection_step::installed(ctx), ctx, args).into_direct()
}

fn direct_neomacs_primary_selection_get(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-primary-selection-get", &args, 0)?;
    let value = if let Some(res) = ctx
        .with_reclaim_suspended_for_display_host("stubs::primary_selection_text", |host| {
            host.primary_selection_text()
        }) {
        res.map_err(|err| signal("error", vec![Value::string(err)]))?
    } else {
        cached_primary_selection_text().map(SelectionValue::Decoded)
    };
    Ok(value.map(selection_value_to_lisp).unwrap_or(Value::NIL))
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_primary_selection_owner(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_neomacs_primary_selection_owner_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_neomacs_primary_selection_owner_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    selection_step::primary_selection_owner(selection_step::installed(ctx), ctx, args).into_direct()
}

fn direct_neomacs_primary_selection_owner(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-primary-selection-owner", &args, 0)?;
    let owner = if let Some(res) = ctx
        .with_reclaim_suspended_for_display_host("stubs::primary_selection_owner", |host| {
            host.primary_selection_owner()
        }) {
        res.map_err(|err| signal("error", vec![Value::string(err)]))?
    } else if cached_primary_selection_text().is_some() {
        SelectionOwner::ThisProcess
    } else {
        SelectionOwner::None
    };
    let symbol = match owner {
        SelectionOwner::ThisProcess => "this-process",
        SelectionOwner::OtherProcess => "other-process",
        SelectionOwner::None => "none",
        SelectionOwner::Unknown => "unknown",
    };
    Ok(Value::symbol(symbol))
}

#[doc(hidden)]
#[inline]
pub fn builtin_neomacs_core_backend(args: Vec<Value>) -> EvalResult {
    builtin_neomacs_core_backend_slice(&args)
}

#[doc(hidden)]
pub fn builtin_neomacs_core_backend_slice(args: &[Value]) -> EvalResult {
    expect_args("neomacs-core-backend", &args, 0)?;
    Ok(Value::string("rust"))
}

pub(super) fn reset_stubs_thread_locals() {
    crate::emacs_core::eval::lifecycle::reset_sqlite_thread_locals();
    NEOMACS_SELECTION_OFFERS.with(|slot| slot.borrow_mut().clear());
    NEOMACS_MONITORS.with(|slot| slot.borrow_mut().clear());
    super::file_notify::reset_file_notify_thread_locals();
    crate::emacs_core::eval::lifecycle::reset_dbusbind_thread_locals();
}

thread_local! {
    static NEOMACS_SELECTION_OFFERS: RefCell<Vec<(String, Option<std::sync::Arc<SelectionOfferData>>)>> =
        const { RefCell::new(Vec::new()) };
    static NEOMACS_MONITORS: RefCell<Vec<NeomacsMonitorInfo>> = const { RefCell::new(Vec::new()) };
}

fn fillarray_character_code_from_value(value: &Value) -> Result<u32, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) if (0..=neovm_value::emacs_char::MAX_CHAR as i64).contains(&n) => {
            Ok(n as u32)
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), *value],
        )),
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_fillarray(args: Vec<Value>) -> EvalResult {
    builtin_fillarray_slice(&args)
}

#[doc(hidden)]
pub fn builtin_fillarray_slice(args: &[Value]) -> EvalResult {
    expect_args("fillarray", &args, 2)?;
    match args[0].kind() {
        ValueKind::Veclike(VecLikeType::CharTable) => {
            super::chartable::fill_char_table_from_fillarray(&args[0], args[1])?;
            Ok(args[0])
        }
        // GNU `bool_vector_fill`: every bit to (not (null ITEM)).
        ValueKind::Veclike(VecLikeType::BoolVector) => {
            super::boolvec::bool_vector_fill(&args[0], args[1].is_truthy());
            Ok(args[0])
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            let fill_len = args[0].as_vector_data().map_or(0, |vec| vec.len());
            let _ = args[0].replace_vector_data(vec![args[1]; fill_len]);
            Ok(args[0])
        }
        ValueKind::String => {
            let fill = fillarray_character_code_from_value(&args[1])?;
            let string = args[0].as_lisp_string().expect("string");
            let len = string.schars();
            let size_byte = string.sbytes();
            if len == 0 {
                return Ok(args[0]);
            }

            let mut fill_bytes = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
            let fill_len = if string.is_multibyte() {
                let mut buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
                let written = neovm_value::emacs_char::char_string(fill, &mut buf);
                fill_bytes[..written].copy_from_slice(&buf[..written]);
                written
            } else {
                fill_bytes[0] = fill as u8;
                1
            };

            let new_size_byte = len.checked_mul(fill_len).ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Attempt to change byte length of a string")],
                )
            })?;
            if new_size_byte != size_byte {
                return Err(signal(
                    "error",
                    vec![Value::string("Attempt to change byte length of a string")],
                ));
            }

            let _ = args[0].with_string_bytes_mut(|bytes| {
                if fill_len == 1 && len == size_byte {
                    bytes.fill(fill_bytes[0]);
                } else {
                    for (idx, byte) in bytes.iter_mut().enumerate() {
                        *byte = fill_bytes[idx % fill_len];
                    }
                }
            });
            Ok(args[0])
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("arrayp"), args[0]],
        )),
    }
}

/// Read the BITS argument (vector of integers or string of rows) into raw row
/// values, mirroring GNU `Faref`: a vector element is its integer value; a
/// string element is its character code (one byte for unibyte rows).
fn fringe_bits_rows(bits: &Value) -> Result<Vec<u32>, Flow> {
    if let Some(data) = bits.as_vector_data() {
        return Ok(data
            .iter()
            .map(|elt| elt.as_fixnum().map(|n| n as u32).unwrap_or(0))
            .collect());
    }
    if let Some(s) = bits.as_lisp_string() {
        if let Some(text) = s.as_utf8_str() {
            return Ok(text.chars().map(|c| c as u32).collect());
        }
        // Unibyte / raw-byte string: each byte is one row value.
        return Ok(s.as_bytes().iter().map(|b| u32::from(*b)).collect());
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("arrayp"), *bits],
    ))
}

/// Parse the ALIGN argument per GNU `Fdefine_fringe_bitmap`. Returns
/// `(align, periodic)` where `periodic` selects the repeat behaviour. ALIGN may
/// be a symbol (`top`/`bottom`/`center`/nil) or a list `(ALIGN PERIODIC)`.
fn parse_fringe_align(
    align: Option<&Value>,
    symbol_mode: SymbolMode,
) -> Result<(super::fringe_bitmap::FringeBitmapAlign, bool), Flow> {
    use super::fringe_bitmap::FringeBitmapAlign;
    let Some(align) = align else {
        return Ok((FringeBitmapAlign::Center, false));
    };
    if align.is_nil() {
        return Ok((FringeBitmapAlign::Center, false));
    }
    let (align_sym, periodic) = if align.is_cons() {
        let periodic = {
            let cdr = align.cons_cdr();
            cdr.is_cons() && !cdr.cons_car().is_nil()
        };
        (align.cons_car(), periodic)
    } else {
        (*align, false)
    };
    let align_kind = match align_sym.as_symbol_id(symbol_mode) {
        Some(id) if id == intern("top") => FringeBitmapAlign::Top,
        Some(id) if id == intern("bottom") => FringeBitmapAlign::Bottom,
        Some(id) if id == intern("center") => FringeBitmapAlign::Center,
        _ if align_sym.is_nil() => FringeBitmapAlign::Center,
        _ => {
            return Err(signal("error", vec![Value::string("Bad align argument")]));
        }
    };
    Ok((align_kind, periodic))
}

#[doc(hidden)]
#[inline]
pub fn builtin_define_fringe_bitmap(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_define_fringe_bitmap_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_define_fringe_bitmap_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    use super::fringe_bitmap::{FringeBitmap, fit_rows_to_height, parse_bits_rows};
    expect_args_range("define-fringe-bitmap", &args, 2, 5)?;
    let symbols_with_pos_enabled = ctx.symbols_with_pos_enabled;
    let Some(sym) = super::symbols::symbol_id_checked(&args[0], symbols_with_pos_enabled) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        ));
    };
    if !matches!(
        args[1].kind(),
        ValueKind::Veclike(VecLikeType::Vector) | ValueKind::String
    ) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("arrayp"), args[1]],
        ));
    }
    let raw_rows = fringe_bits_rows(&args[1])?;
    let natural_height = raw_rows.len().min(255) as u8;

    // WIDTH: integer 1..=16, default 8. GNU errors if outside the range.
    let width: u8 = match args.get(3) {
        Some(width) if !width.is_nil() => {
            let requested = expect_fixnum(width)?;
            let clamped = requested.clamp(1, 16);
            if clamped != requested {
                return Err(signal(
                    LispCondition::ArgsOutOfRange,
                    vec![*width, Value::string("Width must be from 1 to 16")],
                ));
            }
            clamped as u8
        }
        _ => 8,
    };

    // HEIGHT: integer clamped to 0..=255, default = number of BITS rows.
    let mut height: Option<u8> = match args.get(2) {
        Some(h) if !h.is_nil() => Some(expect_fixnum(h)?.clamp(0, 255) as u8),
        _ => None,
    };

    // ALIGN: symbol or `(ALIGN PERIODIC)`. A periodic bitmap repeats its rows;
    // GNU then forces height to 255 and records the natural length as period.
    let (align, periodic) = parse_fringe_align(args.get(4), ctx.symbol_mode())?;
    let mut period: u8 = 0;
    if periodic {
        period = natural_height;
        height = Some(255);
    }

    let mut rows = parse_bits_rows(&raw_rows, width);
    let final_height;
    if periodic {
        // Repeat the natural rows to fill 255 rows (single-tile downstream still
        // renders correctly; this keeps the stored data faithful to GNU).
        let target = 255usize;
        if !rows.is_empty() {
            let tile = rows.clone();
            rows.clear();
            while rows.len() < target {
                rows.extend_from_slice(&tile);
            }
            rows.truncate(target);
        }
        final_height = 255u8;
    } else {
        let (fitted, h) = fit_rows_to_height(rows, height);
        rows = fitted;
        final_height = h;
    }

    let existing_index =
        super::symbols::symbol_property_get(ctx, args[0], Value::symbol("fringe"))?
            .1
            .and_then(|v| v.as_fixnum())
            .filter(|n| *n >= 0)
            .map(|n| n as u32);

    let bitmap = FringeBitmap {
        bits: rows,
        height: final_height,
        width,
        period,
        align,
        face: None,
    };
    let already_defined = existing_index.or_else(|| ctx.fringe_bitmaps.index_of(sym));
    let index = ctx.fringe_bitmaps.define(sym, existing_index, bitmap);

    // GNU registers a *newly* named bitmap in `fringe-bitmaps' alongside its
    // `fringe' property (fringe.c:1655), both guarded by the same "not already
    // known" test, so redefining an existing bitmap does not list it twice.
    if already_defined.is_none() {
        let listed = ctx.eval_symbol("fringe-bitmaps").unwrap_or(Value::NIL);
        ctx.assign("fringe-bitmaps", Value::cons(args[0], listed));
    }

    ctx.note_macro_expansion_mutation();
    // SAFETY: the fringe registry/variable updates have completed; this phase
    // only writes its symbol property and cannot invoke Lisp or dispatch writers.
    unsafe {
        ctx.obarray.with_legacy_value_write(|obarray| {
            super::symbols::put_in_obarray_values(
                obarray,
                args[0],
                Value::symbol("fringe"),
                Value::fixnum(index as i64),
                symbols_with_pos_enabled,
            )
        })
    }?;

    Ok(args[0])
}

/// `fringe-bitmaps` with SYMBOL removed, as GNU's `Fdelq` leaves it.
fn fringe_bitmaps_without(ctx: &mut crate::emacs_core::eval::Context, symbol: Value) -> Value {
    let mut kept = Vec::new();
    let mut tail = ctx.eval_symbol("fringe-bitmaps").unwrap_or(Value::NIL);
    while tail.is_cons() {
        let entry = tail.cons_car();
        if entry != symbol {
            kept.push(entry);
        }
        tail = tail.cons_cdr();
    }
    Value::list(kept)
}

#[doc(hidden)]
#[inline]
pub fn builtin_destroy_fringe_bitmap(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_destroy_fringe_bitmap_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_destroy_fringe_bitmap_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("destroy-fringe-bitmap", &args, 1)?;
    let symbols_with_pos_enabled = ctx.symbols_with_pos_enabled;
    let Some(sym) = super::symbols::symbol_id_checked(&args[0], symbols_with_pos_enabled) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        ));
    };
    // A standard bitmap keeps its listing and its `fringe' property: GNU only
    // unregisters indices at or above the standard range (fringe.c:1409-1414).
    let user_defined = ctx
        .fringe_bitmaps
        .index_of(sym)
        .is_some_and(|index| index >= super::fringe_bitmap::FIRST_USER_FRINGE_BITMAP_INDEX);
    ctx.fringe_bitmaps.destroy(sym);
    ctx.note_macro_expansion_mutation();
    if user_defined {
        let remaining = fringe_bitmaps_without(ctx, args[0]);
        ctx.assign("fringe-bitmaps", remaining);
        // SAFETY: callbacks/variable updates finished before this property-only
        // removal. No Lisp or canonical metadata writer runs under this loan.
        unsafe {
            ctx.obarray.with_legacy_value_write(|obarray| {
                super::symbols::put_in_obarray_values(
                    obarray,
                    args[0],
                    Value::symbol("fringe"),
                    Value::NIL,
                    symbols_with_pos_enabled,
                )
            })
        }?;
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_display_line_is_continued_p(args: Vec<Value>) -> EvalResult {
    builtin_display_line_is_continued_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_display_line_is_continued_p_slice(args: &[Value]) -> EvalResult {
    expect_args("display--line-is-continued-p", &args, 0)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_external_debugging_output(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_external_debugging_output_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_external_debugging_output_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args("external-debugging-output", &args, 1)?;
    let ch = expect_fixnum(&args[0])?;
    if ch < 0 {
        return Err(signal(
            "error",
            vec![Value::string("Invalid character: f03fffff")],
        ));
    }
    let character = u32::try_from(ch)
        .ok()
        .and_then(neovm_value::emacs_char::EmacsChar::from_code)
        .ok_or_else(|| {
            signal(
                "error",
                vec![Value::string(format!("Invalid character: {ch:x}"))],
            )
        })?;
    // GNU `printchar_to_stream` first serializes the full Emacs character
    // (`CHAR_STRING`, including byte8/non-Unicode codes), then encodes it with
    // `coding-system-for-write` or `locale-coding-system`.  Keeping this at the
    // stream boundary lets every callable printer target pass real Emacs
    // character codes without collapsing them through Rust Unicode.
    let internal =
        neovm_value::heap_types::LispString::from_emacs_bytes(character.to_emacs_bytes());
    let coding = {
        let explicit = eval.visible_variable_value_or_nil("coding-system-for-write");
        if explicit.is_nil() {
            eval.visible_variable_value_or_nil("locale-coding-system")
        } else {
            explicit
        }
    };
    let eol_conversion = eval.eol_conversion();
    let bytes = match coding.as_symbol_name(symbol_mode) {
        Some(name) => neovm_text::encoding::encode_lisp_string(&internal, name, eol_conversion),
        None => internal.as_bytes().to_vec(),
    };
    if let Some(file) = eval.debugging_output_file_mut().as_mut() {
        use std::io::Write;
        file.write_all(&bytes)
            .and_then(|_| file.flush())
            .map_err(|err| {
                signal(
                    LispCondition::FileError,
                    vec![Value::string(err.to_string())],
                )
            })?;
    } else {
        use std::io::Write;
        std::io::stderr()
            .write_all(&bytes)
            .and_then(|_| std::io::stderr().flush())
            .map_err(|err| {
                signal(
                    LispCondition::FileError,
                    vec![Value::string(err.to_string())],
                )
            })?;
    }
    Ok(args[0])
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_labeled_narrow_to_region(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_labeled_narrow_to_region_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_internal_labeled_narrow_to_region_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_internal_labeled_narrow_to_region_in_buffers(&mut eval.edit.buffers, args)
}

pub(crate) fn builtin_internal_labeled_narrow_to_region_in_buffers(
    buffers: &mut BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_args("internal--labeled-narrow-to-region", &args, 3)?;
    let start =
        neovm_edit::emacs_core::buffer::expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end =
        neovm_edit::emacs_core::buffer::expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    let label = args[2];
    let current_id = buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let byte_range = neovm_edit::emacs_core::buffer::normalize_narrow_region_in_buffers(
        buffers,
        current_id,
        LispCharPos1::new(start),
        LispCharPos1::new(end),
        args[0],
        args[1],
    )?;
    let _ = buffers.internal_labeled_narrow_to_emacs_byte_range(current_id, byte_range, label);
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_labeled_widen(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_labeled_widen_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_internal_labeled_widen_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_internal_labeled_widen_in_buffers(&mut eval.edit.buffers, args)
}

pub(crate) fn builtin_internal_labeled_widen_in_buffers(
    buffers: &mut BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_args("internal--labeled-widen", &args, 1)?;
    let current_id = buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let _ = buffers.internal_labeled_widen(current_id, &args[0]);
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_obarray_buckets(args: Vec<Value>) -> EvalResult {
    builtin_internal_obarray_buckets_slice(&args)
}

#[doc(hidden)]
pub fn builtin_internal_obarray_buckets_slice(args: &[Value]) -> EvalResult {
    expect_args("internal--obarray-buckets", &args, 1)?;
    let obarray_val = expect_obarray_vector_id(&args[0])?;
    let buckets = super::symbols::obarray_buckets(obarray_val).unwrap_or_default();
    Ok(Value::list(buckets))
}

#[doc(hidden)]
#[inline]
pub fn builtin_handle_save_session(args: Vec<Value>) -> EvalResult {
    builtin_handle_save_session_slice(&args)
}

#[doc(hidden)]
pub fn builtin_handle_save_session_slice(args: &[Value]) -> EvalResult {
    expect_args("handle-save-session", &args, 1)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_describe_vector(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_describe_vector_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_describe_vector_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("describe-vector", &args, 1, 2)?;
    let is_char_table = super::chartable::is_char_table(&args[0]);
    if !is_char_table && !matches!(args[0].kind(), ValueKind::Veclike(VecLikeType::Vector)) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("vector-or-char-table-p"), args[0]],
        ));
    }
    let formatter = args
        .get(1)
        .copied()
        .filter(|value| !value.is_nil())
        .unwrap_or_else(|| Value::symbol("princ"));

    if is_char_table {
        // The collected (key . value) pairs hold fresh range conses and the
        // char-table's values in a Rust Vec while the FORMATTER runs
        // arbitrary Lisp per entry; thread them onto one rooted holder so a
        // formatter that mutates the char-table (or just triggers GC) cannot
        // free later entries mid-loop.
        let entries = describe_vector_char_table_entries(&args[0])?;
        let mut holder = Value::NIL;
        for (key, value) in entries.iter().rev() {
            holder = Value::cons(*key, Value::cons(*value, holder));
        }
        let root_scope = eval.save_specpdl_roots();
        eval.push_specpdl_root(holder);
        let result = (|| -> Result<(), Flow> {
            let mut first = true;
            for (key, value) in entries {
                describe_vector_insert_entry(eval, formatter, key, value, &mut first)?;
            }
            Ok(())
        })();
        eval.restore_specpdl_roots(root_scope);
        result?;
    } else if let Some(items) = args[0].as_vector_data() {
        let mut first = true;
        for (index, value) in items.iter().enumerate() {
            if value.is_nil() {
                continue;
            }
            let key = Value::fixnum(index as i64);
            describe_vector_insert_entry(eval, formatter, key, value, &mut first)?;
        }
    }

    Ok(Value::NIL)
}

fn describe_vector_insert_entry(
    eval: &mut crate::emacs_core::eval::Context,
    formatter: Value,
    key: Value,
    value: Value,
    first: &mut bool,
) -> EvalResult {
    if *first {
        neovm_edit::emacs_core::buffer::builtin_insert(eval, vec![Value::string("\n")])?;
        *first = false;
    }

    let key_text = describe_vector_key_name(key);
    neovm_edit::emacs_core::buffer::builtin_insert(eval, vec![Value::string(&key_text)])?;

    // GNU keymap.c:describe_vector_princ indents to column 16 with minimum
    // one separating column before calling the element describer.
    let key_width = key_text.chars().count();
    let spaces = if key_width < 16 { 16 - key_width } else { 1 };
    neovm_edit::emacs_core::buffer::builtin_insert(eval, vec![Value::string(" ".repeat(spaces))])?;
    eval.apply(formatter, vec![value])?;
    neovm_edit::emacs_core::buffer::builtin_insert(eval, vec![Value::string("\n")])?;
    Ok(Value::NIL)
}

fn describe_vector_char_table_entries(table: &Value) -> Result<Vec<(Value, Value)>, Flow> {
    let entries = super::chartable::char_table_local_entries(table)?;
    let mut slots = vec![Value::NIL; 256];
    for (key, value) in entries {
        match key.kind() {
            ValueKind::Fixnum(ch) if (0..=255).contains(&ch) => {
                slots[ch as usize] = value;
            }
            ValueKind::Cons => {
                let start = key.cons_car().as_fixnum().unwrap_or(0).clamp(0, 255);
                let end = key
                    .cons_cdr()
                    .as_fixnum()
                    .unwrap_or(start)
                    .clamp(start, 255);
                for ch in start..=end {
                    slots[ch as usize] = value;
                }
            }
            _ => {}
        }
    }

    let mut runs = Vec::new();
    let mut start = 0usize;
    while start < slots.len() {
        if slots[start].is_nil() {
            start += 1;
            continue;
        }
        let value = slots[start];
        let mut end = start;
        while end + 1 < slots.len() && slots[end + 1] == value {
            end += 1;
        }
        let key = if start == end {
            Value::fixnum(start as i64)
        } else {
            Value::cons(Value::fixnum(start as i64), Value::fixnum(end as i64))
        };
        runs.push((key, value));
        start = end + 1;
    }
    Ok(runs)
}

fn describe_vector_key_name(key: Value) -> String {
    if key.is_cons() {
        let start = key.cons_car().as_fixnum().unwrap_or(0);
        let end = key.cons_cdr().as_fixnum().unwrap_or(start);
        format!(
            "{} .. {}",
            describe_vector_char_name(start),
            describe_vector_char_name(end)
        )
    } else {
        describe_vector_char_name(key.as_fixnum().unwrap_or(0))
    }
}

fn describe_vector_char_name(code: i64) -> String {
    match code {
        0 => "C-@".to_string(),
        1..=8 => format!(
            "C-{}",
            char::from_u32((code as u32) + b'a' as u32 - 1).unwrap()
        ),
        9 => "TAB".to_string(),
        10 => "C-j".to_string(),
        11 => "C-k".to_string(),
        12 => "C-l".to_string(),
        13 => "RET".to_string(),
        14..=26 => format!(
            "C-{}",
            char::from_u32((code as u32) + b'a' as u32 - 1).unwrap()
        ),
        27 => "ESC".to_string(),
        28 => "C-\\".to_string(),
        29 => "C-]".to_string(),
        30 => "C-^".to_string(),
        31 => "C-_".to_string(),
        32 => "SPC".to_string(),
        127 => "DEL".to_string(),
        _ => char::from_u32(code as u32)
            .map(|ch| ch.to_string())
            .unwrap_or_else(|| code.to_string()),
    }
}

/// GNU `Ffringe_width` (`src/frame.c:4503-4508`):
/// `FRAME_TOTAL_FRINGE_WIDTH (decode_any_frame (frame))`.
#[doc(hidden)]
#[inline]
pub fn builtin_frame_fringe_width(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_frame_fringe_width_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_frame_fringe_width_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("frame-fringe-width", &args, 0, 1)?;
    match args.first() {
        None => Ok(Value::fixnum(
            ctx.frames
                .selected_frame()
                .map_or(0, |f| f.total_fringe_width()),
        )),
        Some(v) if v.is_nil() => Ok(Value::fixnum(
            ctx.frames
                .selected_frame()
                .map_or(0, |f| f.total_fringe_width()),
        )),
        Some(v) => {
            if let Some(raw_id) = v.as_frame_id() {
                let fid = neovm_value::display_vocab::FrameId(raw_id);
                if let Some(frame) = ctx.frames.get(fid) {
                    return Ok(Value::fixnum(frame.total_fringe_width()));
                }
                if let Some(tombstone) = ctx.frames.deleted_frame(fid) {
                    return Ok(Value::fixnum(tombstone.geometry().fringe_width));
                }
            }
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol(FrameDomain::Any.predicate()), *v],
            ))
        }
    }
}

/// GNU `Fframe_pointer_visible_p` (`src/frame.c:7000-7008`):
/// `decode_any_frame (frame)->pointer_invisible ? Qnil : Qt`.
///
/// On GUI frame destruction, GNU's backends (`xterm.c:29612`, `w32term.c:7761`,
/// `pgtkterm.c:5761`) restore a visible pointer before tearing down the window,
/// so dead frames report `t`.
#[doc(hidden)]
#[inline]
pub fn builtin_frame_pointer_visible_p(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_frame_pointer_visible_p_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_frame_pointer_visible_p_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("frame-pointer-visible-p", &args, 0, 1)?;
    use crate::emacs_core::eval::data::window_state::FramePointerVisibility;
    match args.first() {
        None => Ok(Value::bool_val(ctx.frames.selected_frame().is_none_or(
            |f| f.pointer_visibility == FramePointerVisibility::Visible,
        ))),
        Some(v) if v.is_nil() => {
            Ok(Value::bool_val(ctx.frames.selected_frame().is_none_or(
                |f| f.pointer_visibility == FramePointerVisibility::Visible,
            )))
        }
        Some(v) => {
            if let Some(raw_id) = v.as_frame_id() {
                let fid = neovm_value::display_vocab::FrameId(raw_id);
                if let Some(frame) = ctx.frames.get(fid) {
                    return Ok(Value::bool_val(
                        frame.pointer_visibility == FramePointerVisibility::Visible,
                    ));
                }
                if ctx.frames.deleted_frame(fid).is_some() {
                    return Ok(Value::T);
                }
            }
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol(FrameDomain::Any.predicate()), *v],
            ))
        }
    }
}

// --- frame.c missing builtins ---

/// Eval-dependent variant: defaults to selected frame.

#[doc(hidden)]
#[inline]
pub fn builtin_gap_position(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_gap_position_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_gap_position_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gap-position", &args, 0)?;
    let buffer = ctx
        .edit
        .buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    Ok(Value::fixnum(buffer.gap_position_lisp()))
}

#[doc(hidden)]
#[inline]
pub fn builtin_gap_size(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_gap_size_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_gap_size_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gap-size", &args, 0)?;
    Ok(Value::fixnum(
        ctx.edit
            .buffers
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?
            .gap_size_lisp(),
    ))
}

/// `(garbage-collect-maybe FACTOR)` -> t if it collected, else nil.
///
/// GNU `Fgarbage_collect_maybe` (alloc.c): "Call `garbage-collect' if enough
/// allocation happened. If FACTOR is a positive number N, it means to run GC
/// if more than 1/Nth of the allocations needed to trigger automatic
/// allocation took place." GNU computes
/// `since_gc = gc_threshold - consing_until_gc` (bytes consed since the last
/// GC) and, when `FACTOR >= 1 && since_gc > gc_threshold / FACTOR`, runs
/// `garbage_collect ()` and returns `t`; otherwise it returns `nil`. FACTOR
/// must be a non-negative fixnum (`CHECK_FIXNAT`).
///
/// Our heap exposes the same quantities: `bytes_since_gc_exact()` is GNU's
/// `since_gc` (the consing counter less the open allocation regions'
/// unused cells) and `should_collect()` is the FACTOR-of-1 special case
/// (`since_gc >= gc_threshold`). We implement GNU's exact FACTOR-scaled
/// condition and drive the real collector via `gc_collect_exact()`.
#[doc(hidden)]
#[inline]
pub fn builtin_garbage_collect_maybe(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_garbage_collect_maybe_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_garbage_collect_maybe_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("garbage-collect-maybe", &args, 1)?;
    let Some(factor) = args[0].as_fixnum() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), args[0]],
        ));
    };
    if factor < 0 {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), Value::fixnum(factor)],
        ));
    }

    let since_gc = eval.tagged_heap.bytes_since_gc_exact();
    let inhibited = eval.is_explicit_gc_inhibited();
    if inhibited {
        // A callback can dynamically bind a new divisor threshold. The saved
        // allocation countdown still uses the threshold at guard entry.
        eval.sync_gc_threshold_from_runtime_settings();
    }
    let threshold = eval.tagged_heap.gc_threshold();
    let since_gc = if inhibited {
        // SAFETY: this exclusive Context selects the active pinned accounting
        // entry. The synchronous threshold callback cannot end, replace or
        // unpublish its activation; the guard retains its UnsafeCell for the
        // entire call and this mutator has exclusive access.
        unsafe {
            neovm_value::hashtab::inhibited_user_test_since_gc(
                eval.user_test_gc_accounting_pointer(),
                since_gc,
                |accounting| eval.user_test_gc_entry_threshold(accounting),
            )
        }
        .unwrap_or(since_gc as i128)
    } else {
        since_gc as i128
    };
    if factor >= 1 && since_gc > (threshold / (factor as usize)) as i128 {
        // GNU returns t when the threshold is reached even if the requested
        // collection is inhibited by a user test.
        if !inhibited {
            eval.gc_collect_exact_flow()?;
        }
        Ok(Value::T)
    } else {
        Ok(Value::NIL)
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_garbage_collect_heapsize(args: Vec<Value>) -> EvalResult {
    builtin_garbage_collect_heapsize_slice(&args)
}

#[doc(hidden)]
pub fn builtin_garbage_collect_heapsize_slice(args: &[Value]) -> EvalResult {
    expect_args("garbage-collect-heapsize", &args, 0)?;
    Ok(Value::fixnum(0))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_get_unicode_property_internal(args: Vec<Value>) -> EvalResult {
    expect_args("get-unicode-property-internal", &args, 2)?;
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("char-table-p"), args[0]],
    ))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const FACE_ATTRIBUTES_VECTOR_LEN: usize = 20;

#[doc(hidden)]
#[inline]
pub fn builtin_fontset_info(args: Vec<Value>) -> EvalResult {
    builtin_fontset_info_slice(&args)
}

#[doc(hidden)]
pub fn builtin_fontset_info_slice(args: &[Value]) -> EvalResult {
    expect_args_range("fontset-info", &args, 1, 2)?;
    Err(signal(
        "error",
        vec![Value::string(
            "Window system is not in use or not initialized",
        )],
    ))
}

#[doc(hidden)]
#[inline]
pub fn builtin_fontset_list(args: Vec<Value>) -> EvalResult {
    builtin_fontset_list_slice(&args)
}

#[doc(hidden)]
pub fn builtin_fontset_list_slice(args: &[Value]) -> EvalResult {
    expect_args("fontset-list", &args, 0)?;
    Ok(crate::emacs_core::eval::lifecycle::fontset_list_value())
}

// =========================================================================
// eval.c gap-fill stubs
// =========================================================================

/// GNU eval.c:838 — return SYMBOL's toplevel buffer-local value in BUFFER.
///
/// "Toplevel" means outside any let binding.  This pure stub returns nil;
/// a full implementation needs eval access (buffer manager + dynamic stack)
/// and is dispatched via the eval-backed path in builtins/mod.rs.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[inline]
pub(crate) fn builtin_buffer_local_toplevel_value(args: Vec<Value>) -> EvalResult {
    builtin_buffer_local_toplevel_value_slice(&args)
}

pub(crate) fn builtin_buffer_local_toplevel_value_slice(args: &[Value]) -> EvalResult {
    expect_args_range("buffer-local-toplevel-value", &args, 1, 2)?;
    Ok(Value::NIL)
}

/// GNU eval.c:857 — set SYMBOL's toplevel buffer-local value in BUFFER.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[inline]
pub(crate) fn builtin_set_buffer_local_toplevel_value(args: Vec<Value>) -> EvalResult {
    builtin_set_buffer_local_toplevel_value_slice(&args)
}

pub(crate) fn builtin_set_buffer_local_toplevel_value_slice(args: &[Value]) -> EvalResult {
    expect_args_range("set-buffer-local-toplevel-value", &args, 2, 3)?;
    Ok(args[1])
}

#[doc(hidden)]
#[inline]
pub fn builtin_debugger_trap(args: Vec<Value>) -> EvalResult {
    builtin_debugger_trap_slice(&args)
}

#[doc(hidden)]
pub fn builtin_debugger_trap_slice(args: &[Value]) -> EvalResult {
    expect_args("debugger-trap", &args, 0)?;
    Ok(Value::NIL)
}

// =========================================================================
// coding.c gap-fill stubs
// =========================================================================

// =========================================================================
// buffer.c gap-fill stubs
// =========================================================================

// =========================================================================
// =========================================================================
// thread.c gap-fill stubs
// =========================================================================

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[inline]
pub(crate) fn builtin_thread_buffer_disposition(args: Vec<Value>) -> EvalResult {
    builtin_thread_buffer_disposition_slice(&args)
}

pub(crate) fn builtin_thread_buffer_disposition_slice(args: &[Value]) -> EvalResult {
    expect_args("thread-buffer-disposition", &args, 1)?;
    Ok(Value::NIL)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[inline]
pub(crate) fn builtin_thread_set_buffer_disposition(args: Vec<Value>) -> EvalResult {
    builtin_thread_set_buffer_disposition_slice(&args)
}

pub(crate) fn builtin_thread_set_buffer_disposition_slice(args: &[Value]) -> EvalResult {
    expect_args("thread-set-buffer-disposition", &args, 2)?;
    // Stub: ignore the set
    Ok(Value::NIL)
}

// =========================================================================
// window.c gap-fill stubs
// =========================================================================

// `window-cursor-info` is implemented in
// `crates/neovm-display/src/emacs_core/display/window_cmds/mod.rs`.
// The placeholder that lived here used to return `nil` unconditionally.

// =========================================================================
// frame.c gap-fill stubs
// =========================================================================

#[doc(hidden)]
#[inline]
pub fn builtin_frame_windows_min_size(args: Vec<Value>) -> EvalResult {
    builtin_frame_windows_min_size_slice(&args)
}

#[doc(hidden)]
pub fn builtin_frame_windows_min_size_slice(args: &[Value]) -> EvalResult {
    expect_args("frame-windows-min-size", &args, 4)?;
    Ok(Value::fixnum(0))
}

// =========================================================================
// xdisp.c gap-fill stubs
// =========================================================================

// =========================================================================
// image.c gap-fill stubs
// =========================================================================

// =========================================================================
// font.c gap-fill stubs
// =========================================================================

// =========================================================================
// emacs.c / version.c gap-fill stubs for loadup.el
// =========================================================================

// `emacs-repository-get-version' (lisp/version.el:183) and
// `emacs-repository-get-branch' (:231) used to be stubbed here "for
// loadup.el".  They are not needed: loadup.el loads version.el at :128 and
// first calls them at :429 (DIVERGENCES.md 152).

/// Round 3w (plan-3w.md section 7, C1): this World state lives in a
/// thread-local while its World's Baton holder runs, and in the World while
/// it is parked; the Green runtime moves it at each park and resume, so
/// every Lisp thread sees one value, as in GNU. (N-mutator mode needs shared
/// storage instead: a recorded obligation.)
#[cold]
pub(crate) fn world_state_placeholder() -> Box<dyn std::any::Any> {
    Box::new((
        Vec::<(String, Option<std::sync::Arc<SelectionOfferData>>)>::new(),
        Vec::<NeomacsMonitorInfo>::new(),
    ))
}

#[cold]
pub(crate) fn swap_world_state(slot: &mut dyn std::any::Any) {
    let slot = slot
        .downcast_mut::<(
            Vec<(String, Option<std::sync::Arc<SelectionOfferData>>)>,
            Vec<NeomacsMonitorInfo>,
        )>()
        .expect("carried World state");
    NEOMACS_SELECTION_OFFERS.with(|o| std::mem::swap(&mut *o.borrow_mut(), &mut slot.0));
    NEOMACS_MONITORS.with(|m| std::mem::swap(&mut *m.borrow_mut(), &mut slot.1));
}

#[cfg(test)]
mod selection_local_read_tests {
    use super::*;
    use crate::host_effect::contracts::SelectionOwnerReply;

    fn target(name: &str) -> ProtocolSelectionRequest {
        ProtocolSelectionRequest::Target(SelectionTarget::new(name).expect("valid target"))
    }

    #[test]
    fn unknown_owner_only_allows_metadata_or_non_text_local_reads() {
        let owner = Some(SelectionOwnerReply::Unknown);
        assert!(local_read_allowed_by_owner(
            owner,
            &ProtocolSelectionRequest::Targets
        ));
        assert!(!local_read_allowed_by_owner(owner, &target("UTF8_STRING")));
        assert!(!local_read_allowed_by_owner(owner, &target("text/plain")));
        assert!(!local_read_allowed_by_owner(owner, &target("STRING")));
        assert!(local_read_allowed_by_owner(owner, &target("image/png")));
        assert!(local_read_allowed_by_owner(owner, &target("text/uri-list")));
    }

    #[test]
    fn known_owner_states_decide_local_reads() {
        assert!(local_read_allowed_by_owner(
            Some(SelectionOwnerReply::ThisProcess),
            &target("UTF8_STRING")
        ));
        for owner in [SelectionOwnerReply::OtherProcess, SelectionOwnerReply::None] {
            assert!(!local_read_allowed_by_owner(
                Some(owner),
                &ProtocolSelectionRequest::Targets
            ));
            assert!(!local_read_allowed_by_owner(
                Some(owner),
                &target("UTF8_STRING")
            ));
        }
        assert!(local_read_allowed_by_owner(None, &target("UTF8_STRING")));
    }
}
