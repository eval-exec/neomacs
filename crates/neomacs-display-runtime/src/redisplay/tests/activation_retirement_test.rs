//! A terminal frame activates its presentation in the evaluator. No renderer
//! reports the replaced one, so activation has to release its mouse targets.

use super::*;
use neovm_core::keyboard::{PresentedMouseArea, PresentedMouseTarget};
use neovm_core::window::DisplayFrameManagerExt;

struct Prepared {
    display: PreparedFrameDisplay,
    presentation: PresentationId,
    target: u32,
}

/// A context with one frame, and a weak table that holds the target strings
/// without keeping them alive.
fn context_with_frame() -> (Context, FrameId) {
    let mut evaluator = neovm_core::emacs_core::eval_hook_installers::new_context();
    evaluator
        .eval_str("(setq target-strings (make-hash-table :weakness 'value))")
        .expect("create the weak table");
    let buffer = evaluator.buffer_manager_mut().create_buffer("*activation*");
    let frame_id = evaluator
        .frame_manager_mut()
        .create_frame("activation", 640, 320, buffer);
    (evaluator, frame_id)
}

/// Prepare a presentation with one tab-bar target, whose string is entered in
/// the weak table under KEY.
fn prepare_with_target(
    runtime: &RedisplayRuntime,
    evaluator: &mut Context,
    frame_id: FrameId,
    key: &str,
) -> Prepared {
    let display = runtime
        .prepare_frame(evaluator, frame_id, FrameLayoutPurpose::Redisplay)
        .expect("prepare a presentation");
    let presentation = display.ticket.presentation;
    let posn_string = evaluator
        .eval_str(&format!(
            "(puthash '{key} (concat \"tab \" \"{key}\") target-strings)"
        ))
        .expect("create the target string");
    let target = evaluator.register_presented_mouse_target(
        presentation.get(),
        PresentedMouseTarget {
            area: PresentedMouseArea::TabBar,
            posn_string,
        },
    );
    Prepared {
        display,
        presentation,
        target,
    }
}

/// Whether the target string entered under KEY survives a collection.
fn string_survives_gc(evaluator: &mut Context, key: &str) -> bool {
    evaluator.gc_collect_exact();
    evaluator
        .eval_str(&format!("(gethash '{key} target-strings)"))
        .expect("read the weak table")
        .is_truthy()
}

fn target_resolves(evaluator: &Context, presentation: PresentationId, target: u32) -> bool {
    evaluator
        .resolve_presented_mouse_target(presentation.get(), target)
        .is_some()
}

#[test]
fn activation_releases_the_mouse_targets_of_the_replaced_presentation() {
    let (mut evaluator, frame_id) = context_with_frame();
    let runtime = RedisplayRuntime::new_without_font_metrics();

    let first = prepare_with_target(&runtime, &mut evaluator, frame_id, "first");
    first
        .display
        .activate(&mut evaluator)
        .expect("activate the first");
    assert!(
        target_resolves(&evaluator, first.presentation, first.target),
        "the displayed presentation keeps its targets"
    );
    assert!(
        string_survives_gc(&mut evaluator, "first"),
        "the displayed presentation keeps its strings alive"
    );

    let second = prepare_with_target(&runtime, &mut evaluator, frame_id, "second");
    second
        .display
        .activate(&mut evaluator)
        .expect("activate the second");
    assert!(
        !target_resolves(&evaluator, first.presentation, first.target),
        "the replaced presentation releases its targets"
    );
    assert!(
        !string_survives_gc(&mut evaluator, "first"),
        "the replaced presentation must not keep Lisp strings alive"
    );
    assert!(
        target_resolves(&evaluator, second.presentation, second.target),
        "the displayed presentation keeps its targets"
    );
    assert!(
        string_survives_gc(&mut evaluator, "second"),
        "the displayed presentation keeps its strings alive"
    );
}

#[test]
fn failed_activation_releases_only_its_own_mouse_targets() {
    let (mut evaluator, frame_id) = context_with_frame();
    let runtime = RedisplayRuntime::new_without_font_metrics();

    let shown = prepare_with_target(&runtime, &mut evaluator, frame_id, "shown");
    shown
        .display
        .activate(&mut evaluator)
        .expect("activate the shown presentation");

    let stale = prepare_with_target(&runtime, &mut evaluator, frame_id, "stale");
    assert!(
        evaluator
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("the frame is live")
            .discard_display_presentation(stale.presentation),
        "the frame forgets the prepared presentation"
    );
    assert!(
        stale.display.activate(&mut evaluator).is_err(),
        "a forgotten presentation cannot be activated"
    );

    assert!(
        !target_resolves(&evaluator, stale.presentation, stale.target),
        "the failed presentation releases its targets"
    );
    assert!(
        !string_survives_gc(&mut evaluator, "stale"),
        "the failed presentation must not keep Lisp strings alive"
    );
    assert!(
        target_resolves(&evaluator, shown.presentation, shown.target),
        "the displayed presentation keeps its targets"
    );
    assert!(
        string_survives_gc(&mut evaluator, "shown"),
        "the displayed presentation keeps its strings alive"
    );
}
