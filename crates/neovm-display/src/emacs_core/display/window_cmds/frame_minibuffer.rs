//! Where a frame's minibuffer window is: GNU's `make_frame`,
//! `make_minibuffer_frame` and `make_frame_without_minibuffer`
//! (`src/frame.c:1224-1390`), the `minibuffer` creation parameter of
//! `x-create-frame` (`src/xfns.c:4980-4992`), `default-minibuffer-frame`, and
//! the `minibuffer` branch of `store_frame_param` (`src/frame.c:3872-3920`).

use crate::window::{DisplayFrameManagerExt, FrameId, FrameManager, FreshWindowDisplay, WindowId};
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::intern::intern;
use neovm_value::value::Value;

/// Where a new frame's minibuffer window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameMinibuffer {
    /// GNU `make_frame (true)`: the frame has its own minibuffer window.
    Own,
    /// GNU `make_minibuffer_frame`: the root window is the minibuffer window.
    Only,
    /// GNU `make_frame_without_minibuffer`: the minibuffer window of another
    /// frame, its surrogate minibuffer frame.
    Surrogate(WindowId),
}

impl FrameMinibuffer {
    /// The `minibuffer` parameter GNU stores for the new frame: `t`
    /// (`src/frame.c:1239`), the window (`:1348`) or `only` (`:1386`),
    /// whatever value was requested.
    pub(crate) fn parameter_value(self) -> Value {
        match self {
            Self::Own => Value::T,
            Self::Only => Value::symbol("only"),
            Self::Surrogate(window) => Value::make_window(window.0),
        }
    }
}

/// The `minibuffer` creation parameter as `x-create-frame` reads it
/// (`src/xfns.c:4980-4992`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MinibufferRequest {
    /// Absent, or any value that is not one of the others.
    Own,
    /// `only`.
    Only,
    /// nil or `none`: the default minibuffer frame's window.
    Default,
    /// A window object.
    Window(Value),
}

impl MinibufferRequest {
    fn parse(param: Option<Value>) -> Self {
        let Some(param) = param else {
            return Self::Own;
        };
        if param.is_nil() {
            return Self::Default;
        }
        match param.as_bare_symbol_name() {
            Some("none") => Self::Default,
            Some("only") => Self::Only,
            _ if param.as_window_id().is_some() => Self::Window(param),
            _ => Self::Own,
        }
    }
}

/// GNU's `MINI_WINDOW_P` over a live window: WINDOW is its frame's minibuffer
/// window.
fn is_live_minibuffer_window(frames: &FrameManager, window: WindowId) -> bool {
    frames
        .find_valid_window_frame_id(window)
        .and_then(|owner| frames.get(owner))
        .is_some_and(|owner| owner.minibuffer_window == Some(window))
}

/// GNU's checks of a `minibuffer` WINDOW for a new frame on TERMINAL_ID, in
/// GNU's order: `make_frame_without_minibuffer`'s `CHECK_LIVE_WINDOW` and
/// same-terminal check (`src/frame.c:1319-1324`), then `store_frame_param`'s
/// `MINI_WINDOW_P` (`src/frame.c:3878-3879`).
fn validate_minibuffer_window(
    frames: &FrameManager,
    value: Value,
    terminal_id: u64,
) -> Result<WindowId, Flow> {
    let window = value.as_window_id().map(WindowId);
    let Some(window) = window.filter(|&window| frames.is_live_window_id(window)) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), value],
        ));
    };
    let owner_terminal = frames
        .find_valid_window_frame_id(window)
        .and_then(|owner| frames.get(owner))
        .map(|owner| owner.terminal_id);
    if owner_terminal.is_some_and(|owner_terminal| owner_terminal != terminal_id) {
        return Err(signal(
            "error",
            vec![Value::string(
                "Frame and minibuffer must be on the same terminal",
            )],
        ));
    }
    if !is_live_minibuffer_window(frames, window) {
        return Err(invalid_minibuffer_window());
    }
    Ok(window)
}

fn invalid_minibuffer_window() -> Flow {
    signal(
        "error",
        vec![Value::string(
            "The `minibuffer' parameter does not specify a valid minibuffer window",
        )],
    )
}

/// The live `default-minibuffer-frame` on TERMINAL_ID, if it names one.  GNU
/// keeps one default per keyboard (`DEFVAR_KBOARD`, `src/frame.c:7556`), so
/// a frame on another terminal is never this terminal's default.
fn live_default_minibuffer_frame_on(
    eval: &neovm_eval::emacs_core::eval::Context,
    terminal_id: u64,
) -> Option<FrameId> {
    live_default_minibuffer_frame(eval).filter(|&frame| {
        eval.frame_manager()
            .get(frame)
            .is_some_and(|frame| frame.terminal_id == terminal_id)
    })
}

/// The live `default-minibuffer-frame`, if it names one.
fn live_default_minibuffer_frame(eval: &neovm_eval::emacs_core::eval::Context) -> Option<FrameId> {
    eval.visible_runtime_variable_value_by_id(intern("default-minibuffer-frame"))
        .ok()
        .flatten()
        .and_then(|value| value.as_frame_id())
        .map(FrameId)
        .filter(|&frame| eval.frame_manager().get(frame).is_some())
}

/// GNU `make_frame_without_minibuffer (Qnil, kb, display)`'s minibuffer frame
/// (`src/frame.c:1329-1345`): `default-minibuffer-frame` when it is live,
/// otherwise a new one from `make-initial-minibuffer-frame`.
fn default_minibuffer_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    display: Value,
    terminal_id: u64,
) -> Result<FrameId, Flow> {
    if let Some(frame) = live_default_minibuffer_frame_on(eval, terminal_id) {
        return Ok(frame);
    }
    let created = eval.funcall_general(
        Value::symbol("make-initial-minibuffer-frame"),
        vec![display],
    )?;
    let frame = created
        .as_frame_id()
        .map(FrameId)
        .filter(|&frame| eval.frame_manager().get(frame).is_some())
        .ok_or_else(invalid_minibuffer_window)?;
    eval.set_variable("default-minibuffer-frame", created);
    Ok(frame)
}

/// A buffer of GNU's minibuffer pool, ` *Minibuf-N*`.
fn is_minibuffer_pool_name(name: &str) -> bool {
    name.strip_prefix(" *Minibuf-")
        .and_then(|rest| rest.strip_suffix('*'))
        .is_some_and(|depth| !depth.is_empty() && depth.bytes().all(|b| b.is_ascii_digit()))
}

/// GNU `make_frame_without_minibuffer`'s last step (`src/frame.c:1350-1358`):
/// the chosen minibuffer window shows a minibuffer unless it already does.
fn ensure_window_shows_a_minibuffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    window: WindowId,
) {
    let Some(owner) = eval.frame_manager().find_valid_window_frame_id(window) else {
        return;
    };
    let shown = eval
        .frame_manager()
        .get(owner)
        .and_then(|frame| frame.find_window(window))
        .and_then(|leaf| leaf.buffer_id());
    let shows_minibuffer = shown
        .and_then(|buffer| eval.edit.buffers.get(buffer))
        .is_some_and(|buffer| is_minibuffer_pool_name(&buffer.name_runtime_string_owned()));
    if shows_minibuffer {
        return;
    }
    let minibuffer = eval
        .edit
        .buffers
        .find_buffer_by_name(" *Minibuf-0*")
        .unwrap_or_else(|| eval.edit.buffers.create_buffer(" *Minibuf-0*"));
    let display = eval
        .edit
        .buffers
        .get(minibuffer)
        .map(FreshWindowDisplay::of_buffer)
        .unwrap_or(FreshWindowDisplay::at_buffer_start(minibuffer));
    if let Some(leaf) = eval
        .frame_manager_mut()
        .get_mut(owner)
        .and_then(|frame| frame.find_window_mut(window))
    {
        leaf.show_fresh(display);
    }
}

/// GNU `x-create-frame`'s choice of minibuffer for a new window-system frame,
/// top-level or child, on TERMINAL_ID (`src/xfns.c:4980-4992`).  DISPLAY is
/// the creation `display` parameter, passed to `make-initial-minibuffer-frame`.
pub(crate) fn resolve_gui_frame_minibuffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    param: Option<Value>,
    display: Value,
    terminal_id: u64,
) -> Result<FrameMinibuffer, Flow> {
    match MinibufferRequest::parse(param) {
        MinibufferRequest::Own => Ok(FrameMinibuffer::Own),
        MinibufferRequest::Only => Ok(FrameMinibuffer::Only),
        MinibufferRequest::Window(value) => {
            let window = validate_minibuffer_window(eval.frame_manager(), value, terminal_id)?;
            ensure_window_shows_a_minibuffer(eval, window);
            Ok(FrameMinibuffer::Surrogate(window))
        }
        MinibufferRequest::Default => {
            let frame = default_minibuffer_frame(eval, display, terminal_id)?;
            let window = eval
                .frame_manager()
                .get(frame)
                .and_then(|frame| frame.minibuffer_window)
                .ok_or_else(invalid_minibuffer_window)?;
            ensure_window_shows_a_minibuffer(eval, window);
            Ok(FrameMinibuffer::Surrogate(window))
        }
    }
}

/// The same choice where no evaluator can run `make-initial-minibuffer-frame`
/// (the direct test entry point): nil or `none` uses the selected frame's
/// minibuffer window when it has one.
#[cfg(test)]
pub(crate) fn resolve_gui_frame_minibuffer_in_state(
    frames: &FrameManager,
    param: Option<Value>,
    terminal_id: u64,
) -> Result<FrameMinibuffer, Flow> {
    match MinibufferRequest::parse(param) {
        MinibufferRequest::Own => Ok(FrameMinibuffer::Own),
        MinibufferRequest::Only => Ok(FrameMinibuffer::Only),
        MinibufferRequest::Window(value) => {
            validate_minibuffer_window(frames, value, terminal_id).map(FrameMinibuffer::Surrogate)
        }
        MinibufferRequest::Default => Ok(frames
            .selected_frame()
            .filter(|frame| frame.terminal_id == terminal_id)
            .and_then(|frame| frame.minibuffer_window)
            .map_or(FrameMinibuffer::Own, FrameMinibuffer::Surrogate)),
    }
}

/// GNU `x-create-frame`'s last step (`src/xfns.c:5557-5564`): a frame with its
/// own minibuffer becomes `default-minibuffer-frame` when that names no live
/// frame on the frame's terminal (its keyboard's default).
pub(crate) fn register_default_minibuffer_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
) {
    let Some(terminal_id) = eval.frame_manager().get(frame).map(|f| f.terminal_id) else {
        return;
    };
    if eval.frame_manager().has_own_minibuffer(frame)
        && live_default_minibuffer_frame_on(eval, terminal_id).is_none()
    {
        eval.set_variable("default-minibuffer-frame", Value::make_frame(frame.0));
    }
}

/// GNU `delete_frame` (`src/frame.c:3036-3091`): when the deleted frame was
/// `default-minibuffer-frame`, the role passes to a frame with a minibuffer on
/// the same terminal, preferring a minibuffer-only frame, or to nil when no
/// frame is left there.
pub(crate) fn hand_over_default_minibuffer_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    deleted: FrameId,
    terminal_id: u64,
) {
    let was_default = eval
        .visible_runtime_variable_value_by_id(intern("default-minibuffer-frame"))
        .ok()
        .flatten()
        .and_then(|value| value.as_frame_id())
        == Some(deleted.0);
    if !was_default {
        return;
    }
    let frames = eval.frame_manager();
    let mut frame_on_same_terminal = None;
    let mut frame_with_minibuffer = None;
    for frame in frames.frame_list() {
        if frames
            .get(frame)
            .is_none_or(|f| f.terminal_id != terminal_id)
        {
            continue;
        }
        frame_on_same_terminal = Some(frame);
        if frames.has_own_minibuffer(frame) {
            frame_with_minibuffer = Some(frame);
            if frames.get(frame).is_some_and(|f| f.is_minibuffer_only()) {
                break;
            }
        }
    }
    // A frame on this terminal implies one with a minibuffer: surrogate
    // minibuffer frames cannot be deleted while a frame uses them.
    let value = frame_on_same_terminal
        .and(frame_with_minibuffer)
        .map_or(Value::NIL, |frame| Value::make_frame(frame.0));
    eval.set_variable("default-minibuffer-frame", value);
}

/// What `(modify-frame-parameters F '((minibuffer . VALUE)))` does, per GNU
/// `store_frame_param` (`src/frame.c:3876-3920`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MinibufferParameterChange {
    /// Store VALUE as the parameter only.
    Store(Value),
    /// Make WINDOW the frame's minibuffer window and store it.
    Reassign(WindowId),
}

fn minibuffer_parameter_change(
    frames: &FrameManager,
    frame: FrameId,
    value: Value,
) -> Result<MinibufferParameterChange, Flow> {
    let Some(target) = frames.get(frame) else {
        return Ok(MinibufferParameterChange::Store(value));
    };
    if value.as_window_id().is_some() {
        let window = value
            .as_window_id()
            .map(WindowId)
            .filter(|&window| is_live_minibuffer_window(frames, window))
            .ok_or_else(invalid_minibuffer_window)?;
        let owner = frames
            .find_valid_window_frame_id(window)
            .and_then(|owner| frames.get(owner));
        if owner.is_some_and(|owner| owner.terminal_id != target.terminal_id) {
            return Err(signal(
                "error",
                vec![Value::string(
                    "Minibuffer window must be on same terminal as frame that uses it",
                )],
            ));
        }
        let own = target.minibuffer_window == Some(window);
        if target.is_minibuffer_only() {
            return if own {
                Ok(MinibufferParameterChange::Store(Value::symbol("only")))
            } else {
                Err(signal(
                    "error",
                    vec![Value::string(
                        "Can't change the minibuffer window of a minibuffer-only frame",
                    )],
                ))
            };
        }
        if frames.has_own_minibuffer(frame) {
            return if own {
                Ok(MinibufferParameterChange::Store(Value::T))
            } else {
                Err(signal(
                    "error",
                    vec![Value::string(
                        "Can't change the minibuffer window of a frame with its own minibuffer",
                    )],
                ))
            };
        }
        let tty = target.effective_window_system().is_none();
        let owner_frame = frames.find_valid_window_frame_id(window);
        if tty
            && owner_frame.and_then(|owner| frames.root_frame_id(owner))
                != frames.root_frame_id(frame)
        {
            return Err(signal(
                "error",
                vec![Value::string(
                    "A frame and its surrogate minibuffer frame must have the same roots",
                )],
            ));
        }
        return Ok(MinibufferParameterChange::Reassign(window));
    }
    let old = target
        .parameters
        .get(&Value::symbol("minibuffer"))
        .copied()
        .unwrap_or(Value::NIL);
    if old.is_nil() {
        return Ok(MinibufferParameterChange::Store(value));
    }
    if old.as_window_id().is_some() && value.is_nil() {
        // A minibuffer-less frame keeps its window when only nil is given.
        return Ok(MinibufferParameterChange::Store(old));
    }
    if !neovm_value::value::eq_value(&old, &value) {
        return Err(signal(
            "error",
            vec![Value::string(
                "Can't change the `minibuffer' parameter of this frame",
            )],
        ));
    }
    Ok(MinibufferParameterChange::Store(value))
}

/// `modify-frame-parameters`'s `minibuffer` entry.
pub(crate) fn store_minibuffer_parameter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    value: Value,
) -> Result<(), Flow> {
    let change = minibuffer_parameter_change(eval.frame_manager(), frame, value)?;
    let Some(target) = eval.frame_manager_mut().get_mut(frame) else {
        return Ok(());
    };
    let stored = match change {
        MinibufferParameterChange::Store(value) => value,
        MinibufferParameterChange::Reassign(window) => {
            target.minibuffer_window = Some(window);
            Value::make_window(window.0)
        }
    };
    target.set_parameter(Value::symbol("minibuffer"), stored);
    Ok(())
}

#[cfg(test)]
#[path = "tests/frame_minibuffer_test.rs"]
mod tests;
