//! A terminal frame activates its presentation in the evaluator. No renderer
//! reports the replaced one, so activation has to release its mouse targets.

use super::*;
use neovm_core::keyboard::{PresentedMouseArea, PresentedMouseTarget};
use neovm_core::window::DisplayFrameManagerExt;

fn prepare_with_target(
    runtime: &RedisplayRuntime,
    evaluator: &mut Context,
    frame_id: FrameId,
) -> (PreparedFrameDisplay, u64, u32) {
    let prepared = runtime
        .prepare_frame(evaluator, frame_id, FrameLayoutPurpose::Redisplay)
        .expect("prepare a presentation");
    let presentation = prepared.presentation_id.get();
    let interaction = evaluator.register_presented_mouse_target(
        presentation,
        PresentedMouseTarget {
            area: PresentedMouseArea::TabBar,
            posn_string: Value::NIL,
        },
    );
    (prepared, presentation, interaction)
}

#[test]
fn activation_releases_the_mouse_targets_of_the_replaced_presentation() {
    let mut evaluator = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = evaluator.buffer_manager_mut().create_buffer("*activation*");
    let frame_id = evaluator
        .frame_manager_mut()
        .create_frame("activation", 640, 320, buffer);
    let runtime = RedisplayRuntime::new_without_font_metrics();

    let (first, first_id, first_target) = prepare_with_target(&runtime, &mut evaluator, frame_id);
    first.activate(&mut evaluator).expect("activate the first");
    assert!(
        evaluator
            .resolve_presented_mouse_target(first_id, first_target)
            .is_some(),
        "the displayed presentation keeps its targets"
    );

    let (second, second_id, second_target) =
        prepare_with_target(&runtime, &mut evaluator, frame_id);
    second
        .activate(&mut evaluator)
        .expect("activate the second");
    assert!(
        evaluator
            .resolve_presented_mouse_target(first_id, first_target)
            .is_none(),
        "the replaced presentation must not keep Lisp strings alive"
    );
    assert!(
        evaluator
            .resolve_presented_mouse_target(second_id, second_target)
            .is_some(),
        "the displayed presentation keeps its targets"
    );
}
