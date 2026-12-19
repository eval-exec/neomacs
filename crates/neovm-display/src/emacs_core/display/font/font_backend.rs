//! The `font-backend` frame parameter: GNU `gui_set_font_backend`
//! (`src/frame.c:5742-5795`) over the frame's driver list
//! (`neovm_value::font_driver::FrameFontDrivers`).

use crate::window::{DisplayFrameExt, FrameId, FrameParam};
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::font_driver::{
    FontDriverKind, FontDriverPort, FontDriverRequest, FrameFontDrivers, ImproperDriverList,
};
use neovm_value::value::Value;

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

/// A new window-system frame's driver list and `font-backend` value,
/// resolved before the frame exists.
///
/// GNU's frame creation registers the port's drivers and applies the
/// `font-backend` parameter (`src/xfns.c:5130-5150`); an error there unwinds
/// the half-made frame (`do_unwind_create_frame`).  Neomacs resolves the
/// parameter first, so every error it can signal fires before a frame is
/// registered, and [`FontBackendPlan::commit`] cannot fail.
#[derive(Debug)]
pub struct FontBackendPlan {
    drivers: FrameFontDrivers,
    stored: Value,
}

impl FontBackendPlan {
    /// PORT's registered drivers with REQUESTED (the creation parameter, or
    /// nil) applied.
    pub fn prepare(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        port: FontDriverPort,
        requested: Value,
    ) -> Result<Self, Flow> {
        let mut drivers = FrameFontDrivers::registered(port);
        let stored = resolve_font_backend(eval, &mut drivers, requested, Value::NIL)?;
        Ok(Self { drivers, stored })
    }

    /// Install the drivers and the parameter on the new frame.
    pub fn commit(self, frame: &mut crate::window::Frame) {
        frame.font_drivers = self.drivers;
        frame.set_known_parameter(FrameParam::FontBackend, self.stored);
    }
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
    let mut drivers = frame.font_drivers.clone();
    let result = resolve_font_backend(eval, &mut drivers, value, old);
    // GNU edits `f->font_driver_list` in place, so the drivers an erring
    // update already switched stay switched; only the parameter waits for
    // success.
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame.font_drivers = drivers;
        if let Ok(stored) = result {
            frame.set_known_parameter(FrameParam::FontBackend, stored);
        }
    }
    result.map(drop)
}

/// GNU `gui_set_font_backend (f, new_value, old_value)` over DRIVERS,
/// returning the value to store.  An equal non-nil old value is stored again
/// unchanged.
fn resolve_font_backend(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    drivers: &mut FrameFontDrivers,
    new_value: Value,
    old_value: Value,
) -> Result<Value, Flow> {
    let new_value = parse_font_backend_value(eval, new_value)?;
    if !old_value.is_nil() && neovm_value::value::equal_value(&old_value, &new_value, 0) {
        return Ok(old_value);
    }
    let superseded_by = |kind: FontDriverKind| superseded_by_property(eval, kind);
    let active = match driver_list(new_value)? {
        DriverList::Proper(request) => drivers.update(&request, &superseded_by),
        DriverList::Dotted(prefix) => {
            let ImproperDriverList = drivers.update_dotted(&prefix);
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), new_value],
            ));
        }
    };
    if !active.is_empty() {
        return Ok(Value::list(
            active.iter().map(|&kind| driver_symbol(kind)).collect(),
        ));
    }
    if old_value.is_nil() {
        return Err(signal(
            "error",
            vec![Value::string("No font backend available")],
        ));
    }
    // Restore the previous drivers before signalling.  OLD_VALUE is a list
    // this handler stored, so it is proper.
    if let Ok(DriverList::Proper(request)) = driver_list(old_value) {
        drivers.update(&request, &superseded_by);
    }
    Err(signal(
        "error",
        vec![Value::string(
            "None of specified font backends are available",
        )],
    ))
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

/// The driver's `type` symbol, `Qftcr` and friends: interned in the initial
/// obarray.
fn driver_symbol(kind: FontDriverKind) -> Value {
    Value::symbol(kind.symbol_name())
}

/// The driver VALUE is, compared as GNU does with `EQ` against each driver's
/// `type` symbol: an uninterned `x` or one from another obarray is no driver.
fn driver_of(value: Value) -> Option<FontDriverKind> {
    let kind = value
        .as_bare_symbol_name()
        .and_then(FontDriverKind::from_symbol_name)?;
    neovm_value::value::eq_value(&driver_symbol(kind), &value).then_some(kind)
}

/// A `font-backend` value as `font_update_drivers` walks it.
enum DriverList {
    /// nil (the defaults, GNU's `t`) or a proper list.
    Proper(FontDriverRequest),
    /// A dotted list, with the drivers among its elements before the tail.
    Dotted(Vec<FontDriverKind>),
}

/// nil asks for the defaults (GNU passes `t`); a list names drivers, of
/// which `font_update_drivers` only matches registered driver symbols.  A
/// dotted list keeps its elements before the tail for GNU's `Fmemq` walk; a
/// circular one is `Fmemq`'s `circular-list` error.
fn driver_list(value: Value) -> Result<DriverList, Flow> {
    if value.is_nil() {
        return Ok(DriverList::Proper(FontDriverRequest::Defaults));
    }
    let mut kinds = Vec::new();
    let mut tail = value;
    // Brent's cycle detection over the spine.
    let mut checkpoint = value;
    let mut steps_since_checkpoint = 0_usize;
    let mut power = 1_usize;
    while tail.is_cons() {
        kinds.extend(driver_of(tail.cons_car()));
        tail = tail.cons_cdr();
        if tail == checkpoint {
            return Err(signal(LispCondition::CircularList, vec![value]));
        }
        steps_since_checkpoint += 1;
        if steps_since_checkpoint == power {
            checkpoint = tail;
            steps_since_checkpoint = 0;
            power = power.saturating_mul(2);
        }
    }
    Ok(if tail.is_nil() {
        DriverList::Proper(FontDriverRequest::Listed(kinds))
    } else {
        DriverList::Dotted(kinds)
    })
}

/// The driver's live `font-driver-superseded-by` property
/// (`src/font.c:3634-3635`), when it is a driver's `type` symbol.
fn superseded_by_property(
    eval: &neovm_eval::emacs_core::eval::Context,
    kind: FontDriverKind,
) -> Option<FontDriverKind> {
    eval.obarray()
        .get_property(kind.symbol_name(), "font-driver-superseded-by")
        .and_then(driver_of)
}

#[cfg(test)]
#[path = "tests/font_backend_test.rs"]
mod tests;
