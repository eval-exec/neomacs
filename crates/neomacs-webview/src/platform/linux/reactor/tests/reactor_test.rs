use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::super::engine::{ThreadMainContext, WpeBackend};
use super::super::view::NativeWpeBufferLease;
use super::{
    FrameLeaseId, PendingFrames, ReactorMailbox, ReactorMessage, ReactorSender, ReactorSignal,
    RecoveryFrame, RecoveryFrames, RenderedWpeBuffer, SessionId, ShutdownAck, WpeRuntime,
    configure_before_threads_with, pick_render_node, select_wpe_device_with, wait_for_shutdown_ack,
};
use crate::{PixelFrame, WebViewFrame, WebViewFrameTransport, WebViewSystemConfig, WebViewWake};

#[test]
fn render_node_policy_prefers_non_nvidia_driver_when_a_choice_exists() {
    // Raptor Lake (i915 iGPU) + RTX 4070 Max-Q (nvidia dGPU): WebKit's
    // inference picked the NVIDIA node and crashed; the policy must pick
    // the iGPU node.
    assert_eq!(
        pick_render_node(vec![
            ("renderD128".into(), "nvidia".into()),
            ("renderD129".into(), "i915".into()),
        ]),
        Some("renderD129".into())
    );
}

#[test]
fn render_node_policy_keeps_single_gpu_selection() {
    assert_eq!(
        pick_render_node(vec![("renderD128".into(), "nvidia".into())]),
        Some("renderD128".into())
    );
    assert_eq!(
        pick_render_node(vec![("renderD128".into(), "i915".into())]),
        Some("renderD128".into())
    );
}

#[test]
fn render_node_policy_ignores_unknown_drivers_only_when_alternatives_exist() {
    assert_eq!(
        pick_render_node(vec![
            ("renderD128".into(), String::new()),
            ("renderD129".into(), "i915".into()),
        ]),
        Some("renderD129".into())
    );
}

#[test]
fn frame_mailbox_keeps_only_the_latest_negotiated_frame() {
    let mut frames = PendingFrames::default();
    frames.publish(WebViewFrame::Pixels(PixelFrame::new(vec![1; 4], 1, 1)));
    frames.publish(WebViewFrame::Pixels(PixelFrame::new(vec![2; 4], 1, 1)));

    let Some(WebViewFrame::Pixels(frame)) = frames.take() else {
        panic!("latest pixel frame");
    };
    assert_eq!(frame.pixels(), &[2; 4]);
    assert!(frames.take().is_none());
}

#[test]
fn superseding_mailbox_dmabuf_frame_immediately_queues_lease_release() {
    use super::{RemoteWpeBufferLease, WpeCommand};
    use crate::DmaBufFrame;
    use crate::model::DmaBufFrameLease;

    let (commands, receiver) = mpsc::channel();
    let sender = ReactorSender {
        session_id: SessionId(1),
        commands,
        signal: Arc::new(ReactorSignal::default()),
    };
    let make_dmabuf = |id| {
        WebViewFrame::DmaBuf(DmaBufFrame::new(
            Vec::new(),
            None,
            u32::from_le_bytes(*b"XR24"),
            0,
            1,
            1,
            DmaBufFrameLease::new(RemoteWpeBufferLease {
                id: FrameLeaseId(id),
                reactor: sender.clone(),
            }),
        ))
    };

    let mut frames = PendingFrames::default();
    frames.publish(make_dmabuf(1));
    assert!(receiver.try_recv().is_err());

    frames.publish(make_dmabuf(2));
    assert!(matches!(
        receiver.try_recv(),
        Ok(ReactorMessage::Command {
            id: SessionId(1),
            command: WpeCommand::ReleaseFrame(FrameLeaseId(1)),
        })
    ));

    drop(frames);
    assert!(matches!(
        receiver.try_recv(),
        Ok(ReactorMessage::Command {
            id: SessionId(1),
            command: WpeCommand::ReleaseFrame(FrameLeaseId(2)),
        })
    ));
}

#[test]
fn idle_page_replays_after_each_device_replacement_without_new_damage() {
    let owner = (crate::WebViewId::new(1), crate::WebViewGeneration::new(1));
    let mailbox = ReactorMailbox::default();
    let mut recovery = RecoveryFrames::default();
    recovery.remember(
        owner,
        FrameLeaseId(1),
        RecoveryFrame::Pixels(PixelFrame::new(vec![255, 0, 255, 255], 1, 1)),
    );
    for _ in 0..2 {
        recovery.replay(&mailbox);
        let Some(WebViewFrame::Pixels(frame)) = mailbox.take_frame(owner.0, owner.1) else {
            panic!("static page must be available after cache loss");
        };
        assert_eq!(frame.pixels(), [255, 0, 255, 255]);
    }
    recovery.0.remove(&owner);
    recovery.replay(&mailbox);
    assert!(
        mailbox.take_frame(owner.0, owner.1).is_none(),
        "closed views do not retain recovery frames"
    );
}

#[test]
fn recovery_never_replaces_newer_completed_or_queued_browser_content() {
    let owner = (crate::WebViewId::new(1), crate::WebViewGeneration::new(1));
    let mailbox = ReactorMailbox::default();
    let mut recovery = RecoveryFrames::default();
    for sequence in [2, 1] {
        let accepted = recovery.remember(
            owner,
            FrameLeaseId(sequence),
            RecoveryFrame::Pixels(PixelFrame::new(vec![sequence as u8; 4], 1, 1)),
        );
        assert_eq!(accepted, sequence == 2);
    }
    recovery.replay(&mailbox);
    let Some(WebViewFrame::Pixels(frame)) = mailbox.take_frame(owner.0, owner.1) else {
        panic!("recovery frame");
    };
    assert_eq!(
        frame.pixels(),
        [2; 4],
        "late retirement of frame 1 cannot replace frame 2"
    );
    mailbox.publish_frame(
        owner.0,
        owner.1,
        WebViewFrame::Pixels(PixelFrame::new(vec![3; 4], 1, 1)),
    );
    recovery.replay(&mailbox);
    let Some(WebViewFrame::Pixels(frame)) = mailbox.take_frame(owner.0, owner.1) else {
        panic!("queued frame");
    };
    assert_eq!(frame.pixels(), [3; 4]);
}

#[test]
fn native_wpe_acknowledgement_cannot_cross_threads() {
    static_assertions::assert_not_impl_any!(NativeWpeBufferLease: Send, Sync);
    static_assertions::assert_not_impl_any!(RenderedWpeBuffer: Send, Sync);
    static_assertions::assert_not_impl_any!(ThreadMainContext: Send, Sync);
    static_assertions::assert_not_impl_any!(WpeBackend: Send, Sync);
}

#[test]
fn shutdown_ack_distinguishes_completed_timeout_and_disconnected() {
    let (tx, rx) = mpsc::sync_channel(1);
    tx.send(()).unwrap();
    assert_eq!(
        wait_for_shutdown_ack(rx, Duration::from_millis(50)),
        ShutdownAck::Completed
    );

    let (_tx_held, rx_timeout) = mpsc::sync_channel(1);
    assert_eq!(
        wait_for_shutdown_ack(rx_timeout, Duration::from_millis(5)),
        ShutdownAck::TimedOut
    );

    let (tx_dropped, rx_disconnected) = mpsc::sync_channel(1);
    drop(tx_dropped);
    assert_eq!(
        wait_for_shutdown_ack(rx_disconnected, Duration::from_millis(50)),
        ShutdownAck::ReactorDisconnected
    );
}

#[test]
fn runtime_init_with_discovered_device_does_not_mutate_process_environment() {
    // SAFETY: nextest runs each test in its own process, and the only other
    // thread is libtest's parked main thread (which does not read env vars).
    unsafe {
        std::env::remove_var("WPE_DRM_DEVICE");
        std::env::remove_var("WPE_DRM_RENDER_NODE");
    }

    let (commands, _receiver) = mpsc::channel();
    let sender = ReactorSender {
        session_id: SessionId(1),
        commands,
        signal: Arc::new(ReactorSignal::default()),
    };
    let mailbox = Arc::new(ReactorMailbox::default());
    let local_context = super::super::sys::api()
        .ok()
        .and_then(|api| unsafe { ThreadMainContext::new(api) }.ok());

    // Inject a deterministic render-node list so this test exercises the
    // discovered-device path even on GPU-less CI runners where udev finds no
    // DRM render nodes.
    let _result = unsafe {
        WpeRuntime::new_with_device_selector(
            local_context.as_ref(),
            WebViewSystemConfig {
                profile_root: None,
                profile_slot_policy: Default::default(),
                frame_transport: WebViewFrameTransport::SoftwarePixels,
                dma_buf_import_formats: Default::default(),
            },
            sender,
            mailbox,
            WebViewWake::noop(),
            || {
                select_wpe_device_with(|| {
                    Some(vec![
                        ("renderD128".to_owned(), "nvidia".to_owned()),
                        ("renderD-injected-test".to_owned(), "i915".to_owned()),
                    ])
                })
            },
        )
    };

    assert_eq!(
        std::env::var_os("WPE_DRM_DEVICE"),
        None,
        "WpeRuntime::new must not mutate WPE_DRM_DEVICE even when a render node is selected"
    );
    assert_eq!(
        std::env::var_os("WPE_DRM_RENDER_NODE"),
        None,
        "WpeRuntime::new must not mutate WPE_DRM_RENDER_NODE even when a render node is selected"
    );
}

#[test]
fn configure_before_threads_with_discovered_nodes_exports_selected_device() {
    // SAFETY: nextest runs each test in its own process, and the only other
    // thread is libtest's parked main thread (which does not read env vars).
    unsafe {
        std::env::remove_var("WPE_DRM_DEVICE");
        std::env::remove_var("WPE_DRM_RENDER_NODE");
        configure_before_threads_with(|| {
            Some(vec![
                ("renderD128".to_owned(), "nvidia".to_owned()),
                ("renderD129".to_owned(), "i915".to_owned()),
            ])
        });
    }

    assert_eq!(
        std::env::var_os("WPE_DRM_DEVICE").as_deref(),
        Some(std::ffi::OsStr::new("/dev/dri/renderD129"))
    );
    assert_eq!(
        std::env::var_os("WPE_DRM_RENDER_NODE").as_deref(),
        Some(std::ffi::OsStr::new("/dev/dri/renderD129"))
    );
}

fn fixture_symlink(target: &std::path::Path, link: &std::path::Path) {
    #[expect(
        clippy::disallowed_methods,
        reason = "fixture inside a temporary directory this test owns; nothing is published"
    )]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn sysfs_drm_scan_reads_driver_symlink_basenames_without_udev() {
    let scratch = neomacs_test_env::TestScratchDir::new("wpe-sysfs-drm").expect("scratch");
    let drm_dir = scratch.path().join("drm");
    let drivers_dir = scratch.path().join("drivers");
    std::fs::create_dir_all(drivers_dir.join("nvidia")).unwrap();
    std::fs::create_dir_all(drivers_dir.join("amdgpu")).unwrap();
    std::fs::create_dir_all(drm_dir.join("renderD128/device")).unwrap();
    std::fs::create_dir_all(drm_dir.join("renderD129/device")).unwrap();
    std::fs::create_dir_all(drm_dir.join("card0/device")).unwrap();
    fixture_symlink(
        &drivers_dir.join("nvidia"),
        &drm_dir.join("renderD128/device/driver"),
    );
    fixture_symlink(
        &drivers_dir.join("amdgpu"),
        &drm_dir.join("renderD129/device/driver"),
    );

    let mut nodes = super::scan_drm_render_nodes_in(&drm_dir).expect("drm scan");
    nodes.sort();
    assert_eq!(
        nodes,
        vec![
            ("renderD128".to_owned(), "nvidia".to_owned()),
            ("renderD129".to_owned(), "amdgpu".to_owned()),
        ]
    );
    assert_eq!(pick_render_node(nodes), Some("renderD129".to_owned()));
}

#[test]
fn frame_lease_table_enforces_per_view_cap_and_resumes_in_fifo_order() {
    use std::cell::RefCell;

    use super::{FrameLeaseTable, MAX_OUTSTANDING_LEASES_PER_VIEW};

    let view_a = (crate::WebViewId::new(1), crate::WebViewGeneration::new(1));
    let view_b = (crate::WebViewId::new(2), crate::WebViewGeneration::new(1));
    let mut table = FrameLeaseTable::<u64, u64>::new(MAX_OUTSTANDING_LEASES_PER_VIEW);
    let acknowledged = RefCell::new(Vec::new());
    let ack = |seq: u64| {
        acknowledged.borrow_mut().push(seq);
        seq
    };

    // First MAX_OUTSTANDING_LEASES_PER_VIEW leases for view_a acknowledge immediately.
    for seq in 1..=(MAX_OUTSTANDING_LEASES_PER_VIEW as u64) {
        assert!(
            table.insert(FrameLeaseId(seq), view_a, seq, ack),
            "lease {seq} within cap must acknowledge immediately"
        );
    }
    assert_eq!(
        table.rendered_count_for(view_a),
        MAX_OUTSTANDING_LEASES_PER_VIEW
    );
    assert_eq!(table.backpressured_count_for(view_a), 0);
    assert_eq!(acknowledged.borrow().len(), MAX_OUTSTANDING_LEASES_PER_VIEW);

    // Leases past the cap enter Backpressured without acknowledging yet.
    let overflow_1 = MAX_OUTSTANDING_LEASES_PER_VIEW as u64 + 1;
    let overflow_2 = MAX_OUTSTANDING_LEASES_PER_VIEW as u64 + 2;
    assert!(!table.insert(FrameLeaseId(overflow_1), view_a, overflow_1, ack));
    assert!(!table.insert(FrameLeaseId(overflow_2), view_a, overflow_2, ack));
    assert_eq!(
        table.rendered_count_for(view_a),
        MAX_OUTSTANDING_LEASES_PER_VIEW
    );
    assert_eq!(table.backpressured_count_for(view_a), 2);
    assert_eq!(
        acknowledged.borrow().len(),
        MAX_OUTSTANDING_LEASES_PER_VIEW,
        "backpressured leases must not call wpe_view_buffer_rendered yet"
    );

    // A separate view has an independent budget and is not stalled by view_a.
    assert!(table.insert(FrameLeaseId(100), view_b, 100, ack));
    assert_eq!(table.rendered_count_for(view_b), 1);

    // Retiring lease 1 of view_a promotes overflow_1 (oldest backpressured) to Rendered.
    let removed = table.remove(&FrameLeaseId(1), ack);
    assert_eq!(removed, Some((view_a, 1)));
    table.acknowledge_backpressured(view_a, ack);
    assert_eq!(
        table.rendered_count_for(view_a),
        MAX_OUTSTANDING_LEASES_PER_VIEW
    );
    assert_eq!(table.backpressured_count_for(view_a), 1);
    assert_eq!(acknowledged.borrow().last().copied(), Some(overflow_1));

    // Retiring lease 2 of view_a promotes overflow_2 and clears all backpressure.
    let removed = table.remove(&FrameLeaseId(2), ack);
    assert_eq!(removed, Some((view_a, 2)));
    table.acknowledge_backpressured(view_a, ack);
    assert_eq!(
        table.rendered_count_for(view_a),
        MAX_OUTSTANDING_LEASES_PER_VIEW
    );
    assert_eq!(table.backpressured_count_for(view_a), 0);
    assert_eq!(acknowledged.borrow().last().copied(), Some(overflow_2));
}
