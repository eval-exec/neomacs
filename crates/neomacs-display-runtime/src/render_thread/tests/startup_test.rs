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
            .send(RenderCommand::Window(WindowCommand::SetFrameWindowTitle {
                frame: crate::thread_comm::FrameRef::Primary,
                title: title.into(),
            }))
            .unwrap();
    }
    assert!(commands.drain(&receiver).is_continue());
    for expected in ["first", "second"] {
        let Some(RenderCommand::Window(WindowCommand::SetFrameWindowTitle { title, .. })) =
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
fn cancelled_gpu_worker_propagates_finalizer_bypass_across_ok_and_error_outcomes() {
    let exit = Outcome::EvaluatorExited
        .finish(Ok::<(), String>(()), true)
        .expect("cancelled prelude exits cleanly");
    assert_eq!(exit, RenderLoopExit::GpuStartupCancelled);
    assert!(exit.requires_finalizer_bypass());
    assert!(!RenderLoopExit::Finished.requires_finalizer_bypass());

    let prep_cancelled = Outcome::Failed("init error".into())
        .finish(Ok::<(), String>(()), true)
        .expect_err("preparation error");
    assert!(prep_cancelled.requires_finalizer_bypass());

    let prep_clean = Outcome::Failed("init error".into())
        .finish(Ok::<(), String>(()), false)
        .expect_err("preparation error");
    assert!(!prep_clean.requires_finalizer_bypass());

    let interrupted = Outcome::Preparing
        .finish(Ok::<(), String>(()), false)
        .expect_err("interrupted startup");
    assert!(interrupted.requires_finalizer_bypass());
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

#[test]
fn the_renderer_wait_ends_at_the_map_timeout_while_the_window_is_unmapped() {
    let state = crate::render_thread::ImageRenderState::default();
    let start = std::time::Instant::now();
    let phase = state.wait_until_renderer_ready_once_mapped(
        std::time::Duration::from_millis(50),
        std::time::Duration::from_secs(5),
    );
    assert_eq!(phase, crate::render_thread::RendererPhase::NotStarted);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "an unmapped window must not hold the caller for the GPU timeout"
    );
}

#[test]
fn a_mapped_window_waits_for_the_renderer_past_the_map_timeout() {
    let state = std::sync::Arc::new(crate::render_thread::ImageRenderState::default());
    state.mark_primary_window_mapped();
    let ready = std::sync::Arc::clone(&state);
    let marker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        ready.mark_renderer_ready();
    });
    let phase = state.wait_until_renderer_ready_once_mapped(
        std::time::Duration::from_millis(50),
        std::time::Duration::from_secs(5),
    );
    marker.join().unwrap();
    assert_eq!(phase, crate::render_thread::RendererPhase::Ready);
}

#[test]
fn renderer_phase_transitions_are_monotonic() {
    use crate::render_thread::{ImageRenderState, RendererPhase};

    let state = ImageRenderState::default();
    assert_eq!(state.renderer_phase(), RendererPhase::NotStarted);
    assert!(!state.renderer_phase().is_mapped_or_past());
    assert!(!state.renderer_phase().is_ready_or_exited());

    state.mark_primary_window_mapped();
    assert_eq!(state.renderer_phase(), RendererPhase::PrimaryWindowMapped);
    assert!(state.renderer_phase().is_mapped_or_past());
    assert!(!state.renderer_phase().is_ready_or_exited());

    state.mark_renderer_ready();
    assert_eq!(state.renderer_phase(), RendererPhase::Ready);
    // Repeated mapped signal cannot regress Ready.
    state.mark_primary_window_mapped();
    assert_eq!(state.renderer_phase(), RendererPhase::Ready);

    state.mark_renderer_exited();
    assert_eq!(state.renderer_phase(), RendererPhase::Exited);
    // Neither mapped nor ready can regress Exited.
    state.mark_primary_window_mapped();
    state.mark_renderer_ready();
    assert_eq!(state.renderer_phase(), RendererPhase::Exited);
}

#[test]
fn out_of_band_shutdown_and_bounded_exit_wait_behave_deterministically() {
    use crate::render_thread::ImageRenderState;

    let state = std::sync::Arc::new(ImageRenderState::default());
    assert!(!state.shutdown_requested());
    state.request_shutdown();
    assert!(state.shutdown_requested());

    // Bounded wait returns false promptly if renderer never exits.
    assert!(!state.wait_until_renderer_exited(std::time::Duration::from_millis(20)));

    // Bounded wait wakes and returns true once mark_renderer_exited runs.
    let writer = std::sync::Arc::clone(&state);
    let handle = std::thread::spawn(move || {
        writer.mark_renderer_exited();
    });
    assert!(state.wait_until_renderer_exited(std::time::Duration::from_secs(2)));
    handle.join().unwrap();
}
