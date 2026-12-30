//! Where the mouse is: GNU `mouse_position` (src/frame.c).

use neovm_eval::emacs_core::eval::Context;
use neovm_value::display_vocab::FrameId;
use neovm_value::error::EvalResult;
use neovm_value::value::Value;

/// What the coordinates count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MousePositionUnits {
    Pixels,
    Cells,
}

/// Whether `mouse-position-function` may change the answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MousePositionFunction {
    Call,
    Skip,
}

/// `(FRAME X . Y)`, with nil coordinates when the mouse was never seen.
pub fn mouse_position(
    eval: &mut Context,
    units: MousePositionUnits,
    function: MousePositionFunction,
) -> EvalResult {
    let selected_frame = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let id =
            crate::emacs_core::window_cmds::ensure_selected_frame_id_in_state(frames, &mut buffers);
        Value::make_frame(id.0)
    };
    let (frame, x, y) = match eval.command_loop().keyboard.mouse_pixel_position() {
        Some(state) => {
            // The position stores a bare id. The keyboard pins that object
            // for as long as the id is held, so a deleted frame still
            // answers here. A reclaimed id does not call `make_frame`.
            let frame = state
                .frame_id
                .and_then(|id| Value::registered_frame(id.0))
                .unwrap_or(Value::NIL);
            let (x, y) = match units {
                MousePositionUnits::Pixels => (Value::fixnum(state.x), Value::fixnum(state.y)),
                MousePositionUnits::Cells => cells(eval, state.frame_id, state.x, state.y),
            };
            (frame, x, y)
        }
        None => (selected_frame, Value::NIL, Value::NIL),
    };
    let position = Value::cons(frame, Value::cons(x, y));
    let transform = match function {
        MousePositionFunction::Call => {
            eval.visible_variable_value_or_nil("mouse-position-function")
        }
        MousePositionFunction::Skip => Value::NIL,
    };
    if transform.is_truthy() {
        eval.apply(transform, vec![position])
    } else {
        Ok(position)
    }
}

fn cells(eval: &Context, frame: Option<FrameId>, x: i64, y: i64) -> (Value, Value) {
    let Some(frame) = frame.and_then(|id| eval.frame_manager().get(id)) else {
        return (Value::NIL, Value::NIL);
    };
    (
        Value::fixnum((x as f32 / frame.char_width.max(1.0)).floor() as i64),
        Value::fixnum((y as f32 / frame.char_height.max(1.0)).floor() as i64),
    )
}
