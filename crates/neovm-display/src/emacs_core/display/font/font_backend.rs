//! The `font-backend` frame parameter: GNU `gui_set_font_backend`
//! (`src/frame.c:5742-5795`) over the frame's driver list
//! (`neovm_value::font_driver::FrameFontDrivers`).

use crate::window::{DisplayFrameExt, FrameId, FrameParam};
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::font_driver::{
    FontDriverKind, FontDriverPort, FontDriverRequest, FrameFontDrivers,
};
use neovm_value::value::{Value, list_to_vec};

/// The GNU port whose drivers a graphical frame on BACKEND registers.
pub fn font_driver_port(
    backend: neomacs_display_protocol::GraphicalBackend,
) -> Option<FontDriverPort> {
    use neomacs_display_protocol::GraphicalBackend;
    match backend {
        GraphicalBackend::X11 => Some(FontDriverPort::X11),
        GraphicalBackend::Wayland => Some(FontDriverPort::Pgtk),
        GraphicalBackend::Cocoa => Some(FontDriverPort::Ns),
        GraphicalBackend::Windows => Some(FontDriverPort::W32),
        GraphicalBackend::Android | GraphicalBackend::Web => None,
    }
}

/// Register PORT's drivers on a new window-system frame and apply its
/// `font-backend` parameter, as GNU's frame creation does with
/// `register_font_driver` and `gui_default_parameter (..., Qfont_backend,
/// Qnil, ...)` (`src/xfns.c:5130-5150`).  REQUESTED is the creation
/// parameter, or nil.
pub fn install_frame_font_drivers(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    port: FontDriverPort,
    requested: Value,
) -> Result<(), Flow> {
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame.font_drivers = FrameFontDrivers::registered(port);
    }
    apply_font_backend(eval, frame_id, requested, Value::NIL)
}

/// `(modify-frame-parameters F '((font-backend . VALUE)))`.  A frame with no
/// drivers (a terminal frame) only stores the value, as GNU's tty frames do.
pub(crate) fn set_frame_font_backend(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    value: Value,
) -> Result<(), Flow> {
    let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) else {
        return Ok(());
    };
    if frame.font_drivers.is_empty() {
        frame.set_known_parameter(FrameParam::FontBackend, value);
        return Ok(());
    }
    let old = frame
        .known_parameter(FrameParam::FontBackend)
        .unwrap_or(Value::NIL);
    apply_font_backend(eval, frame_id, value, old)
}

/// GNU `gui_set_font_backend (f, new_value, old_value)`.
fn apply_font_backend(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    new_value: Value,
    old_value: Value,
) -> Result<(), Flow> {
    let new_value = parse_font_backend_value(eval, new_value)?;
    if !old_value.is_nil() && neovm_value::value::equal_value(&old_value, &new_value, 0) {
        return Ok(());
    }
    let request = font_driver_request(new_value);
    let superseded_by = |kind: FontDriverKind| superseded_by_property(eval, kind);
    let mut drivers = eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| frame.font_drivers.clone())
        .unwrap_or_default();
    let mut active = drivers.update(&request, &superseded_by);
    let mut failure = None;
    if active.is_empty() {
        failure = Some(if old_value.is_nil() {
            "No font backend available"
        } else {
            // Restore the previous drivers before signalling.
            active = drivers.update(&font_driver_request(old_value), &superseded_by);
            "None of specified font backends are available"
        });
    }
    let stored = Value::list(
        active
            .iter()
            .map(|kind| Value::symbol(kind.symbol_name()))
            .collect(),
    );
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame.font_drivers = drivers;
        if failure.is_none() {
            frame.set_known_parameter(FrameParam::FontBackend, stored);
        }
    }
    match failure {
        Some(message) => Err(signal("error", vec![Value::string(message)])),
        None => Ok(()),
    }
}

/// A string names drivers separated by spaces or commas, like
/// `"ftcr, x"`; a list or nil passes through; anything else must be a
/// string (`src/frame.c:5744-5767`).
fn parse_font_backend_value(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    value: Value,
) -> Result<Value, Flow> {
    if value.is_nil() || value.is_cons() {
        return Ok(value);
    }
    let Some(text) = value.as_lisp_string() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), value],
        ));
    };
    // GNU scans the string's bytes as a C string (`SSDATA`, up to the first
    // NUL), splits on `c_isspace` and commas, and interns
    // `make_string (p0, p1 - p0)` for each name.
    let bytes = text.as_bytes();
    let bytes = &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())];
    let pieces: Vec<Vec<u8>> = bytes
        .split(|&b| c_isspace(b) || b == b',')
        .filter(|name| !name.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    let mut names = Vec::with_capacity(pieces.len());
    for name in pieces {
        names.push(
            neovm_eval::emacs_core::builtins::symbols::builtin_intern_fn(
                eval,
                vec![Value::heap_string(
                    neovm_value::heap_types::LispString::from_auto_emacs_bytes(name),
                )],
            )?,
        );
    }
    Ok(Value::list(names))
}

/// Gnulib `c_isspace`: space, \t, \n, \v, \f and \r.
const fn c_isspace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// nil asks for the defaults (GNU passes `t`); a list names drivers, of
/// which `font_update_drivers` only matches registered driver symbols.
fn font_driver_request(value: Value) -> FontDriverRequest {
    if value.is_nil() {
        return FontDriverRequest::Defaults;
    }
    let names = list_to_vec(&value).unwrap_or_default();
    FontDriverRequest::Listed(
        names
            .iter()
            .filter_map(|name| name.as_bare_symbol_name())
            .filter_map(FontDriverKind::from_symbol_name)
            .collect(),
    )
}

/// The driver's live `font-driver-superseded-by` property
/// (`src/font.c:3634-3635`), when it names a driver.
fn superseded_by_property(
    eval: &neovm_eval::emacs_core::eval::Context,
    kind: FontDriverKind,
) -> Option<FontDriverKind> {
    eval.obarray()
        .get_property(kind.symbol_name(), "font-driver-superseded-by")
        .and_then(|value| value.as_bare_symbol_name().map(str::to_owned))
        .and_then(|name| FontDriverKind::from_symbol_name(&name))
}

#[cfg(test)]
#[path = "tests/font_backend_test.rs"]
mod tests;
