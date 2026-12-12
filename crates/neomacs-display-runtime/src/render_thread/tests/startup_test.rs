use super::*;
use crate::render_thread::state::RenderShutdownReason;

#[test]
fn preparation_drains_saturated_channels_and_coalesces_opacity_refreshes() {
    let (sender, receiver) = crossbeam_channel::bounded(COMMAND_CHANNEL_CAPACITY);
    let mut commands = PreparingCommands::default();
    for _ in 0..4 {
        for _ in 0..COMMAND_CHANNEL_CAPACITY {
            sender
                .try_send(RenderCommand::Window(WindowCommand::RefreshFrameOpacity))
                .unwrap();
        }
        assert!(commands.drain(&receiver).is_continue());
    }
    assert!(matches!(
        commands.0.pop_front(),
        Some(RenderCommand::Window(WindowCommand::RefreshFrameOpacity))
    ));
    assert!(commands.0.is_empty());
}

#[test]
fn preparation_preserves_ordered_commands_and_observes_shutdown() {
    let (sender, receiver) = crossbeam_channel::unbounded();
    let mut commands = PreparingCommands::default();
    for title in ["first", "second"] {
        sender
            .send(RenderCommand::Window(WindowCommand::SetWindowTitle {
                title: title.into(),
            }))
            .unwrap();
    }
    assert!(commands.drain(&receiver).is_continue());
    for expected in ["first", "second"] {
        let Some(RenderCommand::Window(WindowCommand::SetWindowTitle { title })) =
            commands.0.pop_front()
        else {
            panic!("ordered title update")
        };
        assert_eq!(title, expected);
    }
    sender
        .send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown))
        .unwrap();
    assert!(commands.drain(&receiver).is_break());
}

#[test]
fn live_gpu_shutdown_preserves_native_event_loop_failure() {
    let mut outcome = Outcome::Running;
    outcome.observe_evaluator_shutdown(true, Some(RenderShutdownReason::EvaluatorShutdown));

    let result = outcome.finish(Err("native dispatch failed"), false);
    assert!(
        matches!(result, Err(RenderLoopError::EventLoop(error)) if error == "native dispatch failed")
    );
}

#[test]
fn gpu_recovery_shutdown_preserves_native_event_loop_failure() {
    // A previously running GPU may be absent after failed device-loss
    // recovery. Shutdown in that state is no longer initial preparation.
    let mut outcome = Outcome::Running;
    outcome.observe_evaluator_shutdown(false, Some(RenderShutdownReason::EvaluatorShutdown));

    let result = outcome.finish(Err("native dispatch failed during device recovery"), false);
    assert!(matches!(result, Err(RenderLoopError::EventLoop(error))
            if error == "native dispatch failed during device recovery"));
}

#[test]
fn pending_gpu_evaluator_shutdown_finishes_gracefully() {
    let mut outcome = Outcome::Preparing;
    outcome.observe_evaluator_shutdown(false, Some(RenderShutdownReason::EvaluatorShutdown));

    assert!(matches!(
        outcome.finish(Err("native loop ended during evaluator exit"), false),
        Ok(RenderLoopExit::Finished)
    ));
}

#[test]
fn ready_publication_follows_xg_frame_resized() {
    let requested = RequestedContentSize::new(672, 663);
    let publish = ReadySizePublication::Publish;
    let superseded = ReadySizePublication::SupersededByQueuedResize;
    let queued = QueuedPrimaryResize::Queued;
    let absent = QueuedPrimaryResize::Absent;

    // Nothing queued: the configured size is published, including one Emacs asked for.
    assert_eq!(requested.ready_publication(absent, (672, 663)), publish);
    // A queued resize supersedes a size Emacs already assumes.
    assert_eq!(requested.ready_publication(queued, (672, 663)), superseded);
    // A configured size that differs from what Emacs assumes is published.
    assert_eq!(requested.ready_publication(queued, (1280, 800)), publish);
    // A zero dimension is not a usable configure, so a queued resize does not publish it.
    assert_eq!(requested.ready_publication(queued, (0, 0)), superseded);
    assert_eq!(requested.ready_publication(queued, (0, 800)), superseded);
    assert_eq!(requested.ready_publication(queued, (1280, 0)), superseded);
    // With no queued resize the older path still publishes 0x0.
    assert_eq!(requested.ready_publication(absent, (0, 0)), publish);

    // Device-loss rebuild: the request was consumed at the first ready.
    // A queued resize keeps the pre-publish suppression; no queue still publishes.
    assert_eq!(
        ready_size_publication(None, queued, (1280, 800)),
        superseded
    );
    assert_eq!(ready_size_publication(None, queued, (0, 0)), superseded);
    assert_eq!(ready_size_publication(None, absent, (1280, 800)), publish);
    assert_eq!(
        ready_size_publication(Some(requested), queued, (1280, 800)),
        publish
    );
}
