use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::*;
use crate::thread_comm::{
    ClipboardCommand, ClipboardSelection, LifecycleCommand, RenderCommand, WindowCommand,
};

fn existence_query() -> (
    RenderCommand,
    crossbeam_channel::Receiver<
        Result<
            neomacs_display_protocol::SelectionExistence,
            neomacs_display_protocol::SelectionError,
        >,
    >,
) {
    let (reply, replies) = crossbeam_channel::bounded(1);
    let command = RenderCommand::Clipboard(ClipboardCommand::GetExistence {
        selection: ClipboardSelection::Primary,
        expires_at: Instant::now() + Duration::from_secs(5),
        reply,
    });
    (command, replies)
}

fn served_selection(command: &ClipboardCommand) -> &ClipboardSelection {
    match command {
        ClipboardCommand::GetExistence { selection, .. } => selection,
        other => panic!("unexpected clipboard command {other:?}"),
    }
}

/// A selection query sent while the GPU starts is answered during the hold.
/// Lisp's first redisplay waits on that reply, so deferring it until the
/// renderer exists stalls startup for the whole GPU bring-up. Every other
/// command keeps its arrival order for replay.
#[test]
fn clipboard_is_served_while_gpu_commands_wait_in_order() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let (query, _replies) = existence_query();
    tx.send(RenderCommand::Window(WindowCommand::RefreshFrameOpacity))
        .unwrap();
    tx.send(query).unwrap();
    tx.send(RenderCommand::Lifecycle(LifecycleCommand::SuspendTty))
        .unwrap();

    let mut deferred = VecDeque::new();
    let mut served = Vec::new();
    let hold = hold_commands_during_gpu_startup(&rx, &mut deferred, &mut |clipboard| {
        served.push(served_selection(&clipboard).clone())
    });

    assert_eq!(hold, StartupHold::Drained);
    assert_eq!(served, [ClipboardSelection::Primary]);
    assert!(
        matches!(
            deferred.make_contiguous(),
            [
                RenderCommand::Window(WindowCommand::RefreshFrameOpacity),
                RenderCommand::Lifecycle(LifecycleCommand::SuspendTty),
            ]
        ),
        "deferred {} commands, not [RefreshFrameOpacity, SuspendTty]",
        deferred.len()
    );
    assert!(rx.is_empty());
}

/// Shutdown ends the hold at once; later commands stay on the channel.
#[test]
fn shutdown_ends_the_hold_before_later_commands() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let (query, _replies) = existence_query();
    tx.send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown))
        .unwrap();
    tx.send(query).unwrap();

    let mut deferred = VecDeque::new();
    let mut served = 0;
    let hold = hold_commands_during_gpu_startup(&rx, &mut deferred, &mut |_| served += 1);

    assert_eq!(hold, StartupHold::ShutdownRequested);
    assert_eq!(served, 0);
    assert!(deferred.is_empty());
    assert_eq!(rx.len(), 1);
}
