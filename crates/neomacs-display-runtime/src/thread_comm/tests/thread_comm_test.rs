use super::*;
use crate::core::frame_glyphs::FrameGlyphBuffer;
use neomacs_display_protocol::glyph_matrix::FrameDisplayState;
use neomacs_display_protocol::{
    ImageId, ImageLoadAttempt, ImageLoadToken, ImageStateEvent, SealedFramePresentation, VideoId,
};
use neomacs_video_model::{
    InitialPlayback, LoopMode, PlaybackAction, VideoOpenRequest, VideoSource,
};
use std::path::PathBuf;

fn test_image_load(image: u32, attempt: u64) -> ImageLoadToken {
    ImageLoadToken::new(
        ImageId::new(image),
        ImageLoadAttempt::new(attempt).expect("non-zero test load attempt"),
    )
}

#[test]
fn accepted_opacity_is_independent_of_superseded_visual_mailbox() {
    let (emacs, render) = ThreadComms::new().split();
    emacs.frame_opacity.lock().unwrap().accept(1, [0.5; 2], 0.2);
    let mut numeric = FrameDisplayState::new(12, 4, 8.0, 16.0);
    numeric.frame_alpha = [0.5; 2];
    assert!(
        emacs
            .frame_tx
            .submit(sealed_test_state(numeric))
            .unwrap()
            .is_none()
    );
    emacs
        .frame_opacity
        .lock()
        .unwrap()
        .accept(1, [-1.0; 2], 0.2);
    let mut nil = FrameDisplayState::new(12, 4, 8.0, 16.0);
    nil.frame_alpha = [-1.0; 2];
    assert!(
        emacs
            .frame_tx
            .submit(sealed_test_state(nil))
            .unwrap()
            .is_some()
    );
    let latest = render.frame_rx.try_recv().unwrap();
    assert_eq!(latest.frame_alpha, [-1.0; 2]);
    assert_eq!(render.frame_opacity.lock().unwrap().applied(1), Some(0.5));
}

#[test]
fn render_capabilities_are_one_shared_evaluator_visible_snapshot() {
    let (emacs, render) = ThreadComms::new().split();
    assert_eq!(
        emacs.capabilities.frame_shader_availability(),
        FrameShaderAvailability::Pending
    );

    render
        .capabilities
        .publish_frame_shader_availability(FrameShaderAvailability::SuppressedByQualityPolicy);

    assert_eq!(
        emacs.capabilities.frame_shader_availability(),
        FrameShaderAvailability::SuppressedByQualityPolicy
    );
}

#[test]
fn frame_shader_acknowledgements_are_generation_qualified_and_transactional() {
    let capabilities = SharedRenderCapabilities::new(FrameShaderAvailability::Available);
    let first = capabilities.prepare_frame_shader_request(true);
    let first_id = first.id();
    first.commit();
    assert_eq!(
        capabilities.frame_shader_execution(first_id),
        FrameShaderExecution::Pending
    );
    assert!(capabilities.acknowledge_frame_shader(first_id, FrameShaderExecution::Rejected));

    let abandoned = capabilities.prepare_frame_shader_request(true);
    let abandoned_id = abandoned.id();
    assert_eq!(
        capabilities.frame_shader_execution(abandoned_id),
        FrameShaderExecution::Pending
    );
    drop(abandoned);
    assert_eq!(
        capabilities.frame_shader_execution(first_id),
        FrameShaderExecution::Rejected,
        "an unqueued request must restore the previous acknowledged state"
    );

    let current = capabilities.prepare_frame_shader_request(true);
    let current_id = current.id();
    current.commit();
    assert!(
        !capabilities.acknowledge_frame_shader(first_id, FrameShaderExecution::Installed),
        "the renderer must suppress failures and acknowledgements for replaced requests"
    );
    assert_eq!(
        capabilities.frame_shader_execution(current_id),
        FrameShaderExecution::Pending,
        "a late acknowledgement cannot install an older request"
    );
}

#[test]
fn renderer_reset_invalidates_effective_shader_without_losing_the_request() {
    let capabilities = SharedRenderCapabilities::new(FrameShaderAvailability::Available);
    let prepared = capabilities.prepare_frame_shader_request(true);
    let request = prepared.id();
    prepared.commit();
    assert!(capabilities.acknowledge_frame_shader(request, FrameShaderExecution::Installed));

    capabilities.begin_renderer_reset();

    assert_eq!(
        capabilities.frame_shader_execution(request),
        FrameShaderExecution::Pending,
        "device teardown must stop advertising renderer-owned installation"
    );
    capabilities.publish_frame_shader_availability(FrameShaderAvailability::Available);
    assert_eq!(
        capabilities.frame_shader_execution(request),
        FrameShaderExecution::Pending,
        "hardware recovery remains pending until replay is acknowledged"
    );
}

fn sealed_test_state(mut state: FrameDisplayState) -> SealedFramePresentation {
    if state.presentation_id == neomacs_display_protocol::PresentationId::default() {
        state.presentation_id = neomacs_display_protocol::PresentationId::new(1);
    }
    state.frame_placement = neomacs_display_protocol::PresentedFramePlacement::new(
        neomacs_display_protocol::DisplayFrameId::new(1),
        state.presentation_id,
        None,
        neomacs_display_protocol::ParentFrameRect::new(0.0, 0.0, 1.0, 1.0).unwrap(),
        0,
    );
    state.presented_hit_index = neomacs_display_protocol::PresentedHitIndex::from_parts(
        state.presentation_id,
        vec![],
        vec![],
    )
    .unwrap();
    SealedFramePresentation::seal(state).unwrap()
}

fn unpresented_pointer(x: f32, y: f32, target_frame_id: u64, action: PointerAction) -> InputEvent {
    InputEvent::PositionedPointer(PositionedPointerInput {
        position: PointerPosition {
            x,
            y,
            target_frame_id,
            time: neomacs_display_protocol::frame_time::observe_platform_now(),
        },
        target: PointerTarget::Unpresented,
        action,
    })
}

// ===================================================================
// Constants
// ===================================================================

#[test]
fn channel_capacity_constants() {
    assert_eq!(INPUT_CHANNEL_CAPACITY, 4096);
    assert_eq!(COMMAND_CHANNEL_CAPACITY, 64);
}

// ===================================================================
// ThreadComms
// ===================================================================

#[test]
fn thread_comms_new_constructs_all_channels() {
    let (_emacs, _render) = ThreadComms::new().split();
}

#[test]
fn thread_comms_input_channel_roundtrip() {
    let comms = ThreadComms::new();

    let event = InputEvent::Key {
        key: neovm_core::keyboard::FrontendKey::Keysym(65), // 'A'
        modifiers: 0,
        pressed: true,
        emacs_frame_id: 0,
    };

    comms.input_tx.send(event.clone()).unwrap();

    let received = comms.input_rx.try_recv().unwrap();
    match received {
        InputEvent::Key {
            key,
            modifiers,
            pressed,
            emacs_frame_id,
        } => {
            assert_eq!(key, neovm_core::keyboard::FrontendKey::Keysym(65));
            assert_eq!(modifiers, 0);
            assert!(pressed);
            assert_eq!(emacs_frame_id, 0);
        }
        other => panic!("Expected Key event, got {:?}", other),
    }
}

#[test]
fn thread_comms_cmd_channel_roundtrip() {
    let comms = ThreadComms::new();

    comms
        .cmd_tx
        .send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown))
        .unwrap();

    let received = comms.cmd_rx.try_recv().unwrap();
    match received {
        RenderCommand::Lifecycle(LifecycleCommand::Shutdown) => {} // ok
        other => panic!("Expected Shutdown, got {:?}", other),
    }
}

#[test]
fn thread_comms_frame_channel_roundtrip() {
    let comms = ThreadComms::new();

    let buf = FrameGlyphBuffer::new();
    let state = FrameDisplayState::from_frame_glyph_buffer(&buf);
    comms.frame_tx.submit(sealed_test_state(state)).unwrap();

    let received = comms.frame_rx.try_recv().unwrap();
    assert_eq!(received.frame_pixel_width, 0.0);
    assert_eq!(received.frame_pixel_height, 0.0);
}

#[test]
fn pending_frames_keep_only_the_latest_revision() {
    let comms = ThreadComms::new();
    for i in 0..100 {
        let buf = FrameGlyphBuffer::with_size(i as f32, i as f32);
        let state = FrameDisplayState::from_frame_glyph_buffer(&buf);
        let old = comms.frame_tx.submit(sealed_test_state(state)).unwrap();
        assert_eq!(
            old.map(|state| state.frame_pixel_width),
            (i > 0).then_some((i - 1) as f32)
        );
    }
    let received = comms.frame_rx.try_recv().unwrap();
    assert_eq!(received.frame_pixel_width, 99.0);
    assert!(received.skipped_predecessor);
    assert!(comms.frame_rx.try_recv().is_err());
}

#[test]
fn frame_mailbox_drains_after_producer_disconnect_and_returns_rejected_submission() {
    let (emacs, render) = ThreadComms::new().split();
    emacs
        .frame_tx
        .submit(sealed_test_state(FrameDisplayState::new(80, 24, 8.0, 16.0)))
        .unwrap();
    drop(emacs);
    assert!(render.frame_rx.recv().is_ok());
    assert!(render.frame_rx.recv().is_err());

    let (emacs, render) = ThreadComms::new().split();
    drop(render);
    let rejected = emacs
        .frame_tx
        .submit(sealed_test_state(FrameDisplayState::new(80, 24, 8.0, 16.0)))
        .unwrap_err();
    assert_eq!(rejected.0.presentation().get(), 1);
}

#[test]
fn concurrent_take_and_replace_assign_every_revision_exactly_once() {
    let (emacs, render) = ThreadComms::new().split();
    let reader = std::thread::spawn(move || {
        let mut taken = Vec::new();
        while let Ok(state) = render.frame_rx.recv() {
            taken.push(state.presentation().get());
        }
        taken
    });
    let mut retired = Vec::new();
    for revision in 1..=1000 {
        let mut state = FrameDisplayState::new(80, 24, 8.0, 16.0);
        state.presentation_id = neomacs_display_protocol::PresentationId::new(revision);
        if let Some(old) = emacs.frame_tx.submit(sealed_test_state(state)).unwrap() {
            retired.push(old.presentation().get());
        }
    }
    drop(emacs);
    let taken = reader.join().unwrap();
    assert_eq!(taken.last(), Some(&1000));
    assert!(taken.windows(2).all(|pair| pair[0] < pair[1]));
    retired.extend(taken);
    retired.sort_unstable();
    assert_eq!(retired, (1..=1000).collect::<Vec<_>>());
}

#[test]
fn thread_comms_cmd_channel_bounded_capacity() {
    let comms = ThreadComms::new();

    // Fill up the command channel to capacity
    for _ in 0..COMMAND_CHANNEL_CAPACITY {
        comms
            .cmd_tx
            .try_send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown))
            .unwrap();
    }

    // Next try_send should fail (channel full)
    let result = comms
        .cmd_tx
        .try_send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown));
    assert!(
        result.is_err(),
        "cmd channel should be full after {} sends",
        COMMAND_CHANNEL_CAPACITY
    );
}

#[test]
fn thread_comms_input_channel_bounded_capacity() {
    let comms = ThreadComms::new();

    // Fill up the input channel to capacity
    for _ in 0..INPUT_CHANNEL_CAPACITY {
        let event = InputEvent::Key {
            key: neovm_core::keyboard::FrontendKey::Keysym(0),
            modifiers: 0,
            pressed: false,
            emacs_frame_id: 0,
        };
        comms.input_tx.try_send(event).unwrap();
    }

    // Next try_send should fail (channel full)
    let result = comms.input_tx.try_send(InputEvent::Key {
        key: neovm_core::keyboard::FrontendKey::Keysym(0),
        modifiers: 0,
        pressed: false,
        emacs_frame_id: 0,
    });
    assert!(
        result.is_err(),
        "input channel should be full after {} sends",
        INPUT_CHANNEL_CAPACITY
    );
}

#[test]
fn presentation_lifecycle_events_roundtrip_without_losing_frame_identity() {
    let comms = ThreadComms::new();

    comms
        .input_tx
        .send(InputEvent::PresentationActivated {
            presentation: 41,
            emacs_frame_id: 0x1_0000_0000,
        })
        .unwrap();
    comms
        .input_tx
        .send(InputEvent::PresentationDiscarded {
            presentation: 42,
            emacs_frame_id: 0x1_0000_0000,
        })
        .unwrap();

    assert!(matches!(
        comms.input_rx.try_recv().unwrap(),
        InputEvent::PresentationActivated {
            presentation: 41,
            emacs_frame_id: 0x1_0000_0000,
        }
    ));
    assert!(matches!(
        comms.input_rx.try_recv().unwrap(),
        InputEvent::PresentationDiscarded {
            presentation: 42,
            emacs_frame_id: 0x1_0000_0000,
        }
    ));
}

// ===================================================================
// ThreadComms::split()
// ===================================================================

#[test]
fn thread_comms_split_channels_work() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();

    // Emacs sends command, render receives
    emacs
        .cmd_tx
        .send(RenderCommand::Window(WindowCommand::RingBell {
            frame: FrameRef::Frame(7),
            style: neomacs_display_protocol::bell::BellStyle::Visible,
        }))
        .unwrap();
    let cmd = render.cmd_rx.try_recv().unwrap();
    match cmd {
        RenderCommand::Window(WindowCommand::RingBell { frame, .. }) => {
            assert_eq!(frame.raw_id(), 7)
        }
        other => panic!("Expected RingBell, got {:?}", other),
    }

    // Render sends input, Emacs receives
    render
        .input_tx
        .send(InputEvent::WindowClose { emacs_frame_id: 42 })
        .unwrap();
    let evt = emacs.input_rx.try_recv().unwrap();
    match evt {
        InputEvent::WindowClose { emacs_frame_id } => assert_eq!(emacs_frame_id, 42),
        other => panic!("Expected WindowClose, got {:?}", other),
    }

    // Emacs sends frame, render receives
    let buf = FrameGlyphBuffer::with_size(800.0, 600.0);
    let state = FrameDisplayState::from_frame_glyph_buffer(&buf);
    emacs.frame_tx.submit(sealed_test_state(state)).unwrap();
    let frame = render.frame_rx.try_recv().unwrap();
    assert_eq!(frame.frame_pixel_width, 800.0);
    assert_eq!(frame.frame_pixel_height, 600.0);
}

// ===================================================================
// RenderComms::send_input()
// ===================================================================

#[test]
fn render_comms_send_input_delivers_event() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();

    render.send_input(unpresented_pointer(
        100.0,
        200.0,
        0,
        PointerAction::Move { modifiers: 0 },
    ));

    // Event should be receivable
    let evt = emacs.input_rx.try_recv().unwrap();
    match evt {
        InputEvent::PositionedPointer(PositionedPointerInput { position, .. }) => {
            assert_eq!(position.x, 100.0);
            assert_eq!(position.y, 200.0);
        }
        other => panic!("Expected PositionedPointer, got {:?}", other),
    }
}

// ===================================================================
// InputEvent enum variant construction
// ===================================================================

#[test]
fn input_event_key_construction() {
    let event = InputEvent::Key {
        key: neovm_core::keyboard::FrontendKey::Keysym(0xFF0D), // Return
        modifiers: 4,                                           // Ctrl
        pressed: true,
        emacs_frame_id: 0,
    };
    match event {
        InputEvent::Key {
            key,
            modifiers,
            pressed,
            emacs_frame_id,
        } => {
            assert_eq!(key, neovm_core::keyboard::FrontendKey::Keysym(0xFF0D));
            assert_eq!(modifiers, 4);
            assert!(pressed);
            assert_eq!(emacs_frame_id, 0);
        }
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn input_event_mouse_button_construction() {
    let event = unpresented_pointer(
        50.5,
        100.3,
        0,
        PointerAction::Button {
            button: 1,
            pressed: true,
            modifiers: 0,
        },
    );
    match event {
        InputEvent::PositionedPointer(PositionedPointerInput {
            position,
            target: PointerTarget::Unpresented,
            action:
                PointerAction::Button {
                    button,
                    pressed,
                    modifiers,
                },
        }) => {
            assert_eq!(
                position,
                PointerPosition {
                    x: 50.5,
                    y: 100.3,
                    target_frame_id: 0,
                    time: position.time,
                }
            );
            assert_eq!(button, 1);
            assert!(pressed);
            assert_eq!(modifiers, 0);
        }
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn input_event_mouse_move_construction() {
    let event = unpresented_pointer(200.0, 300.0, 42, PointerAction::Move { modifiers: 1 });
    match event {
        InputEvent::PositionedPointer(PositionedPointerInput {
            position,
            target: PointerTarget::Unpresented,
            action: PointerAction::Move { modifiers },
        }) => {
            assert_eq!(position.x, 200.0);
            assert_eq!(position.y, 300.0);
            assert_eq!(modifiers, 1);
            assert_eq!(position.target_frame_id, 42);
        }
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn input_event_mouse_scroll_construction() {
    let event = unpresented_pointer(
        400.0,
        500.0,
        0,
        PointerAction::Scroll {
            delta: ScrollDelta::Lines {
                x: 0.0,
                y: -3.0,
                travel: None,
            },
            modifiers: 0,
        },
    );
    match event {
        InputEvent::PositionedPointer(PositionedPointerInput {
            action: PointerAction::Scroll { delta, .. },
            ..
        }) => {
            assert_eq!(
                delta,
                ScrollDelta::Lines {
                    x: 0.0,
                    y: -3.0,
                    travel: None
                }
            );
        }
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn input_event_pixel_scroll_uses_a_distinct_delta_variant() {
    let event = unpresented_pointer(
        0.0,
        0.0,
        0,
        PointerAction::Scroll {
            delta: ScrollDelta::Pixels { x: 10.5, y: -25.3 },
            modifiers: 0,
        },
    );
    match event {
        InputEvent::PositionedPointer(PositionedPointerInput {
            action: PointerAction::Scroll { delta, .. },
            ..
        }) => assert_eq!(delta, ScrollDelta::Pixels { x: 10.5, y: -25.3 }),
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn input_event_window_resize_construction() {
    let event = InputEvent::WindowResize {
        width: 1920,
        height: 1080,
        scale_factor: 1.0,
        emacs_frame_id: 0,
    };
    match event {
        InputEvent::WindowResize {
            width,
            height,
            scale_factor,
            emacs_frame_id,
        } => {
            assert_eq!(width, 1920);
            assert_eq!(height, 1080);
            assert_eq!(scale_factor, 1.0);
            assert_eq!(emacs_frame_id, 0);
        }
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn resize_request_completion_is_a_non_lossy_terminal_event() {
    let (emacs, render) = ThreadComms::new().split();
    let event = InputEvent::WindowResizeRequestCompleted {
        request_id: GuiResizeRequestId::FIRST,
        emacs_frame_id: 99,
    };
    assert!(!RenderComms::is_lossy_input_event(&event));
    assert!(RenderComms::should_log_delivery(&event));
    assert_eq!(
        RenderComms::event_name(&event),
        "window-resize-request-completed"
    );
    render.send_input(event);
    assert!(matches!(
        emacs.input_rx.try_recv().unwrap(),
        InputEvent::WindowResizeRequestCompleted {
            request_id,
            emacs_frame_id: 99,
        } if request_id == GuiResizeRequestId::FIRST
    ));
}

#[test]
fn application_quit_transport_preserves_frame_and_non_lossy_identity() {
    let (emacs, render) = ThreadComms::new().split();
    for frame in [0, 42, 0x1_0000_0000] {
        let event = InputEvent::ApplicationQuit {
            emacs_frame_id: frame,
        };
        assert!(!RenderComms::is_lossy_input_event(&event));
        assert!(RenderComms::should_log_delivery(&event));
        assert_eq!(RenderComms::event_name(&event), "application-quit");
        render.send_input(event);
        match emacs
            .input_rx
            .try_recv()
            .expect("application Quit delivery")
        {
            InputEvent::ApplicationQuit { emacs_frame_id } => assert_eq!(emacs_frame_id, frame),
            other => panic!("application Quit changed transport identity: {other:?}"),
        }
    }
}

#[test]
fn application_show_preferences_transport_preserves_frame_and_non_lossy_identity() {
    let (emacs, render) = ThreadComms::new().split();
    for frame in [0, 42, 0x1_0000_0000] {
        let event = InputEvent::ApplicationShowPreferences {
            emacs_frame_id: frame,
        };
        assert!(!RenderComms::is_lossy_input_event(&event));
        assert!(RenderComms::should_log_delivery(&event));
        assert_eq!(
            RenderComms::event_name(&event),
            "application-show-preferences"
        );
        render.send_input(event);
        match emacs
            .input_rx
            .try_recv()
            .expect("application Preferences delivery")
        {
            InputEvent::ApplicationShowPreferences { emacs_frame_id } => {
                assert_eq!(emacs_frame_id, frame)
            }
            other => panic!("application Preferences changed transport identity: {other:?}"),
        }
    }
}

#[test]
fn input_event_window_close_construction() {
    let event = InputEvent::WindowClose {
        emacs_frame_id: 123,
    };
    match event {
        InputEvent::WindowClose { emacs_frame_id } => assert_eq!(emacs_frame_id, 123),
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn input_event_window_focus_construction() {
    let focused = InputEvent::WindowFocus {
        focused: true,
        emacs_frame_id: 0,
    };
    match focused {
        InputEvent::WindowFocus {
            focused,
            emacs_frame_id,
        } => {
            assert!(focused);
            assert_eq!(emacs_frame_id, 0);
        }
        _ => panic!("Wrong variant"),
    }

    let unfocused = InputEvent::WindowFocus {
        focused: false,
        emacs_frame_id: 5,
    };
    match unfocused {
        InputEvent::WindowFocus {
            focused,
            emacs_frame_id,
        } => {
            assert!(!focused);
            assert_eq!(emacs_frame_id, 5);
        }
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn input_event_image_terminal_state_changed_construction() {
    let state = ImageStateEvent::Evicted(ImageId::new(7));
    let event = InputEvent::ImageStateChanged { event: state };
    match event {
        InputEvent::ImageStateChanged { event } => {
            assert_eq!(event, state);
        }
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn input_event_menu_selection_construction() {
    let selected = InputEvent::MenuSelection {
        index: 3,
        token: None,
    };
    match selected {
        InputEvent::MenuSelection { index, .. } => assert_eq!(index, 3),
        _ => panic!("Wrong variant"),
    }

    let cancelled = InputEvent::MenuSelection {
        index: -1,
        token: None,
    };
    assert!(!RenderComms::is_lossy_input_event(&cancelled));
    match cancelled {
        InputEvent::MenuSelection { index, .. } => assert_eq!(index, -1),
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn a_file_drop_carries_dropped_paths_and_presentation_qualified_position() {
    // A drop's position is GNU's `make_lispy_position` posn, resolved against
    // the presentation the same way `PositionedPointer` resolves a click.
    let event = InputEvent::FileDrop {
        paths: vec![
            "/home/user/file.txt".to_string(),
            "/tmp/image.png".to_string(),
        ],
        position: PointerPosition {
            x: 120.0,
            y: 45.0,
            target_frame_id: 7,
            time: neomacs_display_protocol::frame_time::observe_platform_now(),
        },
        target: PointerTarget::Presented {
            presentation: 11,
            hit: None,
        },
    };
    match event {
        InputEvent::FileDrop {
            paths,
            position,
            target,
        } => {
            assert_eq!(paths.len(), 2);
            assert_eq!(paths[0], "/home/user/file.txt");
            assert_eq!(paths[1], "/tmp/image.png");
            assert_eq!(
                position,
                PointerPosition {
                    x: 120.0,
                    y: 45.0,
                    target_frame_id: 7,
                    time: position.time,
                }
            );
            assert_eq!(
                target,
                PointerTarget::Presented {
                    presentation: 11,
                    hit: None,
                }
            );
        }
        _ => panic!("Wrong variant"),
    }
}

#[test]
fn input_event_clone() {
    let original = InputEvent::Key {
        key: neovm_core::keyboard::FrontendKey::Keysym(42),
        modifiers: 8,
        pressed: false,
        emacs_frame_id: 0,
    };
    let cloned = original.clone();
    match cloned {
        InputEvent::Key {
            key,
            modifiers,
            pressed,
            emacs_frame_id,
        } => {
            assert_eq!(key, neovm_core::keyboard::FrontendKey::Keysym(42));
            assert_eq!(modifiers, 8);
            assert!(!pressed);
            assert_eq!(emacs_frame_id, 0);
        }
        _ => panic!("Clone changed variant"),
    }
}

#[test]
fn input_event_debug() {
    let event = InputEvent::Key {
        key: neovm_core::keyboard::FrontendKey::Keysym(65),
        modifiers: 0,
        pressed: true,
        emacs_frame_id: 0,
    };
    let debug = format!("{:?}", event);
    assert!(
        debug.contains("Key"),
        "Debug output should contain variant name: {}",
        debug
    );
}

// ===================================================================
// RenderCommand enum variant construction
// ===================================================================

#[test]
fn render_command_shutdown() {
    let cmd = RenderCommand::Lifecycle(LifecycleCommand::Shutdown);
    match cmd {
        RenderCommand::Lifecycle(LifecycleCommand::Shutdown) => {}
        other => panic!("Expected Shutdown, got {:?}", other),
    }
}

#[test]
fn render_command_scroll_blit() {
    let cmd = RenderCommand::Window(WindowCommand::ScrollBlit {
        x: 0,
        y: 100,
        width: 800,
        height: 500,
        from_y: 100,
        to_y: 116,
        bg_r: 0.1,
        bg_g: 0.1,
        bg_b: 0.1,
    });
    match cmd {
        RenderCommand::Window(WindowCommand::ScrollBlit {
            x,
            y,
            width,
            height,
            from_y,
            to_y,
            bg_r,
            bg_g,
            bg_b,
        }) => {
            assert_eq!(x, 0);
            assert_eq!(y, 100);
            assert_eq!(width, 800);
            assert_eq!(height, 500);
            assert_eq!(from_y, 100);
            assert_eq!(to_y, 116);
            assert_eq!(bg_r, 0.1);
            assert_eq!(bg_g, 0.1);
            assert_eq!(bg_b, 0.1);
        }
        other => panic!("Expected ScrollBlit, got {:?}", other),
    }
}

#[test]
fn render_command_image_load_file() {
    let load = test_image_load(1, 1);
    let cmd = RenderCommand::Asset(AssetCommand::ImageLoadFile {
        load,
        path: std::path::PathBuf::from("/home/user/photo.png"),
        size: neomacs_display_protocol::ImageSizeSpec::new(
            neomacs_display_protocol::AxisSize::AtMost(1024),
            neomacs_display_protocol::AxisSize::AtMost(768),
        ),
        rotation: neomacs_display_protocol::ImageRotation::None,
        realization: neomacs_display_protocol::ImageRealization::default(),
        colors: neomacs_display_protocol::ImageColorContext::default(),
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        color_symbols: neomacs_display_protocol::ImageColorSymbols::empty(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: neomacs_display_protocol::ImageMaskPolicy::default(),
        animation: neomacs_display_protocol::ImageAnimationPolicy::disabled(),
        frame: neomacs_display_protocol::ImageFrameIndex::new(3),
        sequence: neomacs_display_protocol::ImageSequenceId::new(11)
            .expect("non-zero test sequence"),
        limit: neomacs_display_protocol::ImageSizeLimit::from_axis_pixels(4096),
        identity: neomacs_display_protocol::image_diagnostic::ImageLoadIdentity::unspecified(),
    });
    match cmd {
        RenderCommand::Asset(AssetCommand::ImageLoadFile {
            load: actual_load,
            path,
            size,
            rotation: _,
            realization,
            colors,
            font: neomacs_display_protocol::ImageFontContext::Standalone,
            color_symbols,
            platform_colors: _,
            mask,
            animation,
            frame,
            sequence,
            limit,
            identity: _,
        }) => {
            assert_eq!(actual_load, load);
            assert_eq!(
                animation,
                neomacs_display_protocol::ImageAnimationPolicy::disabled()
            );
            assert_eq!(path, std::path::Path::new("/home/user/photo.png"));
            assert_eq!(
                size,
                neomacs_display_protocol::ImageSizeSpec::new(
                    neomacs_display_protocol::AxisSize::AtMost(1024),
                    neomacs_display_protocol::AxisSize::AtMost(768),
                )
            );
            assert_eq!(
                realization,
                neomacs_display_protocol::ImageRealization::default()
            );
            assert_eq!(
                colors,
                neomacs_display_protocol::ImageColorContext::default()
            );
            assert!(color_symbols.is_empty());
            assert_eq!(mask, neomacs_display_protocol::ImageMaskPolicy::Preserve);
            assert_eq!(frame, neomacs_display_protocol::ImageFrameIndex::new(3));
            assert_eq!(
                sequence,
                neomacs_display_protocol::ImageSequenceId::new(11).expect("non-zero test sequence")
            );
            assert_eq!(
                limit,
                neomacs_display_protocol::ImageSizeLimit::from_axis_pixels(4096)
            );
        }
        other => panic!("Expected ImageLoadFile, got {:?}", other),
    }
}

#[test]
fn render_command_image_retire() {
    let image = ImageId::new(42);
    let cmd = RenderCommand::Asset(AssetCommand::ImageRetire { image });
    match cmd {
        RenderCommand::Asset(AssetCommand::ImageRetire { image: actual }) => {
            assert_eq!(actual, image)
        }
        other => panic!("Expected ImageRetire, got {:?}", other),
    }
}

#[test]
fn render_command_image_sequence_retirement_preserves_generation_fence() {
    let retirement = neomacs_display_protocol::ImageSequenceRetirement::AllocatedThrough(
        neomacs_display_protocol::ImageSequenceId::new(37).expect("non-zero test sequence"),
    );
    let command = RenderCommand::Asset(AssetCommand::ImageSequenceRetire { retirement });

    assert!(matches!(
        command,
        RenderCommand::Asset(AssetCommand::ImageSequenceRetire { retirement: actual })
            if actual == retirement
    ));
}

#[test]
fn webview_commands_and_events_cross_the_common_runtime_protocol() {
    use neomacs_display_protocol::WebViewId;
    use neomacs_webview::{
        BrowsingRelationship, FocusIntent, HistoryAction, NavigationTarget, ScriptRequest,
        ScriptRequestId, ScriptWorld, StoragePartition, WebContentSize, WebProfileId,
        WebViewCommand, WebViewCreate, WebViewEvent, WebViewGeneration, WebViewPolicy,
    };

    let id = WebViewId::new(17);
    let commands = [
        WebViewCommand::Create(WebViewCreate {
            id,
            storage: StoragePartition::Persistent(WebProfileId::new(1)),
            relationship: BrowsingRelationship::Independent,
            initial_size: WebContentSize::new(800, 600).unwrap(),
            policy: WebViewPolicy::default(),
            initial_navigation: Some(NavigationTarget::Uri("https://example.test".to_owned())),
        }),
        WebViewCommand::SetModelSize {
            id,
            size: WebContentSize::new(1024, 768).unwrap(),
        },
        WebViewCommand::Navigate {
            id,
            target: NavigationTarget::Uri("https://example.test/next".to_owned()),
        },
        WebViewCommand::History {
            id,
            action: HistoryAction::Reload,
        },
        WebViewCommand::EvaluateScript(ScriptRequest {
            request: ScriptRequestId::new(9),
            view: id,
            source: "document.title".to_owned(),
            world: ScriptWorld::Page,
        }),
        WebViewCommand::Focus {
            id,
            intent: FocusIntent::Focus,
        },
        WebViewCommand::Close { id },
    ];
    for command in commands {
        let command = RenderCommand::Asset(AssetCommand::WebView(command));
        let RenderCommand::Asset(AssetCommand::WebView(command)) = command else {
            panic!("expected nested webview command");
        };
        assert_eq!(command.id(), id);
    }

    let event = InputEvent::WebView(WebViewEvent::Ready {
        id,
        generation: WebViewGeneration::new(3),
    });
    assert!(!RenderComms::is_lossy_input_event(&event));
    assert_eq!(RenderComms::event_name(&event), "webview-ready");
}

#[test]
fn render_command_set_mouse_cursor() {
    let cmd = RenderCommand::Window(WindowCommand::SetMouseCursor {
        frame: FrameRef::Primary,
        cursor_type: 2,
    });
    match cmd {
        RenderCommand::Window(WindowCommand::SetMouseCursor { frame, cursor_type }) => {
            assert_eq!(frame, FrameRef::Primary);
            assert_eq!(cursor_type, 2);
        }
        other => panic!("Expected SetMouseCursor, got {:?}", other),
    }
}

#[test]
fn render_command_warp_mouse() {
    let cmd = RenderCommand::Window(WindowCommand::WarpMouse {
        frame: FrameRef::Frame(7),
        x: 500,
        y: 300,
    });
    match cmd {
        RenderCommand::Window(WindowCommand::WarpMouse { frame, x, y }) => {
            assert_eq!(frame, FrameRef::Frame(7));
            assert_eq!(x, 500);
            assert_eq!(y, 300);
        }
        other => panic!("Expected WarpMouse, got {:?}", other),
    }
}

#[test]
fn render_command_set_frame_window_title() {
    let cmd = RenderCommand::Window(WindowCommand::SetFrameWindowTitle {
        frame: FrameRef::Primary,
        title: "Neomacs - main.rs".to_string(),
    });
    match cmd {
        RenderCommand::Window(WindowCommand::SetFrameWindowTitle { frame, title }) => {
            assert_eq!(frame, FrameRef::Primary);
            assert_eq!(title, "Neomacs - main.rs");
        }
        other => panic!("Expected SetFrameWindowTitle, got {:?}", other),
    }
}

#[test]
fn render_command_set_window_fullscreen() {
    for mode in [
        WindowFullscreenMode::None,
        WindowFullscreenMode::Fullboth,
        WindowFullscreenMode::Fullscreen,
        WindowFullscreenMode::Fullwidth,
        WindowFullscreenMode::Fullheight,
        WindowFullscreenMode::Maximized,
    ] {
        let cmd = RenderCommand::Window(WindowCommand::SetWindowFullscreen {
            frame: FrameRef::Frame(99),
            mode,
            style: neomacs_display_protocol::NsFullscreenStyle::Native,
        });
        match cmd {
            RenderCommand::Window(WindowCommand::SetWindowFullscreen {
                frame,
                mode: m,
                style,
            }) => {
                assert_eq!(frame, FrameRef::Frame(99));
                assert_eq!(m, mode);
                assert_eq!(style, neomacs_display_protocol::NsFullscreenStyle::Native);
            }
            other => panic!("Expected SetWindowFullscreen, got {:?}", other),
        }
    }
}

#[test]
fn render_command_set_window_visibility() {
    let cmd = RenderCommand::Window(WindowCommand::SetWindowVisibility {
        frame: FrameRef::Frame(42),
        visibility: WindowVisibility::Iconified,
    });
    match cmd {
        RenderCommand::Window(WindowCommand::SetWindowVisibility { frame, visibility }) => {
            assert_eq!(frame, FrameRef::Frame(42));
            assert_eq!(visibility, WindowVisibility::Iconified);
        }
        other => panic!("Expected SetWindowVisibility, got {:?}", other),
    }
}

#[test]
fn render_command_set_window_position() {
    let cmd = RenderCommand::Window(WindowCommand::SetWindowPosition {
        frame: FrameRef::Frame(7),
        placement: neomacs_display_protocol::WindowPlacement::at(100, 200),
    });
    match cmd {
        RenderCommand::Window(WindowCommand::SetWindowPosition { frame, placement }) => {
            assert_eq!(frame, FrameRef::Frame(7));
            assert_eq!(placement.fixed(), Some((100, 200)));
        }
        other => panic!("Expected SetWindowPosition, got {:?}", other),
    }
}

#[test]
fn render_command_resize_window() {
    let geometry_hints = GuiFrameGeometryHints {
        base_width: 42,
        base_height: 58,
        min_width: 42,
        min_height: 58,
        width_inc: 26,
        height_inc: 58,
    };
    let cmd = RenderCommand::Window(WindowCommand::ResizeWindow {
        frame: FrameRef::Frame(99),
        width: 1024,
        height: 768,
        geometry_hints,
        resize_request_id: GuiResizeRequestId::new(7),
    });
    match cmd {
        RenderCommand::Window(WindowCommand::ResizeWindow {
            frame,
            width,
            height,
            geometry_hints: actual_hints,
            resize_request_id,
        }) => {
            assert_eq!(frame.raw_id(), 99);
            assert_eq!(width, 1024);
            assert_eq!(height, 768);
            assert_eq!(actual_hints, geometry_hints);
            assert_eq!(resize_request_id, GuiResizeRequestId::new(7));
        }
        other => panic!("Expected ResizeWindow, got {:?}", other),
    }
}

#[test]
fn render_command_set_frame_geometry_hints() {
    let geometry_hints = GuiFrameGeometryHints {
        base_width: 42,
        base_height: 58,
        min_width: 42,
        min_height: 58,
        width_inc: 26,
        height_inc: 58,
    };
    let cmd = RenderCommand::Window(WindowCommand::SetFrameGeometryHints {
        frame: FrameRef::Primary,
        geometry_hints,
    });
    match cmd {
        RenderCommand::Window(WindowCommand::SetFrameGeometryHints {
            frame,
            geometry_hints: actual_hints,
        }) => {
            assert_eq!(frame.raw_id(), 0);
            assert_eq!(actual_hints, geometry_hints);
        }
        other => panic!("Expected SetFrameGeometryHints, got {:?}", other),
    }
}

#[test]
fn render_command_set_window_decorations() {
    let cmd = RenderCommand::Window(WindowCommand::SetWindowDecorations {
        frame: FrameRef::Primary,
        decorated: false,
    });
    match cmd {
        RenderCommand::Window(WindowCommand::SetWindowDecorations { frame, decorated }) => {
            assert_eq!(frame, FrameRef::Primary);
            assert!(!decorated);
        }
        other => panic!("Expected SetWindowDecorations, got {:?}", other),
    }
}

#[test]
fn render_command_show_popup_menu() {
    let items = vec![
        PopupMenuItem {
            kind: neomacs_display_protocol::menu::MenuItemKind::Command {
                availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
                indicator: neomacs_display_protocol::menu::MenuIndicator::None,
            },
            help: None,
            label: "Open".to_string(),
            shortcut: "C-x C-f".to_string(),
            depth: 0,
        },
        PopupMenuItem {
            kind: neomacs_display_protocol::menu::MenuItemKind::Separator {
                availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
            },
            help: None,
            label: String::new(),
            shortcut: String::new(),
            depth: 0,
        },
        PopupMenuItem {
            kind: neomacs_display_protocol::menu::MenuItemKind::Command {
                availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
                indicator: neomacs_display_protocol::menu::MenuIndicator::None,
            },
            help: None,
            label: "Quit".to_string(),
            shortcut: "C-x C-c".to_string(),
            depth: 0,
        },
    ];

    let cmd = RenderCommand::Ui(UiCommand::ShowPopupMenu {
        tooltips: None,
        request_id: None,
        token: neomacs_display_protocol::menu::MenuToken::fresh(),
        frame: FrameRef::Frame(0x1000),
        placement: neomacs_display_protocol::PopupPlacement::at(
            neomacs_display_protocol::Point::new(100.0, 200.0),
        ),
        items: items.clone(),
        title: Some("File".to_string()),
        fg: Some((1.0, 1.0, 1.0)),
        bg: Some((0.1, 0.1, 0.1)),
    });
    match cmd {
        RenderCommand::Ui(UiCommand::ShowPopupMenu {
            tooltips: None,
            request_id: None,
            token: _,
            frame,
            placement,
            items: menu_items,
            title,
            fg,
            bg,
        }) => {
            assert_eq!(frame.raw_id(), 0x1000);
            assert_eq!(
                placement,
                neomacs_display_protocol::PopupPlacement::at(neomacs_display_protocol::Point::new(
                    100.0, 200.0
                ),)
            );
            assert_eq!(menu_items.len(), 3);
            assert_eq!(menu_items[0].label, "Open");
            assert_eq!(menu_items[0].shortcut, "C-x C-f");
            assert!(menu_items[0].enabled());
            assert!(menu_items[1].separator());
            assert!(!menu_items[1].enabled());
            assert_eq!(title, Some("File".to_string()));
            assert_eq!(fg, Some((1.0, 1.0, 1.0)));
            assert_eq!(bg, Some((0.1, 0.1, 0.1)));
        }
        other => panic!("Expected ShowPopupMenu, got {:?}", other),
    }
}

#[test]
fn render_command_hide_popup_menu() {
    let cmd = RenderCommand::Ui(UiCommand::HidePopupMenu {
        token: neomacs_display_protocol::menu::MenuToken::fresh(),
    });
    match cmd {
        RenderCommand::Ui(UiCommand::HidePopupMenu { .. }) => {}
        other => panic!("Expected HidePopupMenu, got {:?}", other),
    }
}

#[test]
fn render_command_ring_bell() {
    let cmd = RenderCommand::Window(WindowCommand::RingBell {
        frame: FrameRef::Frame(99),
        style: neomacs_display_protocol::bell::BellStyle::Visible,
    });
    match cmd {
        RenderCommand::Window(WindowCommand::RingBell { frame, .. }) => {
            assert_eq!(frame.raw_id(), 99)
        }
        other => panic!("Expected RingBell, got {:?}", other),
    }
}

#[test]
fn render_command_request_attention() {
    let cmd = RenderCommand::Window(WindowCommand::RequestAttention {
        frame: FrameRef::Primary,
        urgent: true,
    });
    match cmd {
        RenderCommand::Window(WindowCommand::RequestAttention { frame, urgent }) => {
            assert_eq!(frame, FrameRef::Primary);
            assert!(urgent);
        }
        other => panic!("Expected RequestAttention, got {:?}", other),
    }
}

#[test]
fn render_command_focus_window() {
    let cmd = RenderCommand::Window(WindowCommand::FocusWindow {
        target: WindowFocusTarget::TopLevel {
            frame: FrameRef::Frame(17),
        },
        activation: WindowFocusActivation::ActivateNative,
    });
    match cmd {
        RenderCommand::Window(WindowCommand::FocusWindow { target, activation }) => {
            assert_eq!(target.frame_id(), 17);
            assert_eq!(activation, WindowFocusActivation::ActivateNative);
        }
        other => panic!("Expected FocusWindow, got {:?}", other),
    }
}

#[test]
fn render_command_update_visual_config() {
    let cmd = RenderCommand::Config(ConfigCommand::SetVisualConfig(VisualConfig::default()));
    match cmd {
        RenderCommand::Config(ConfigCommand::SetVisualConfig(_)) => {}
        other => panic!("Expected SetVisualConfig, got {:?}", other),
    }
}

#[test]
fn render_command_set_scroll_indicators() {
    let cmd = RenderCommand::Config(ConfigCommand::SetScrollIndicators { enabled: true });
    match cmd {
        RenderCommand::Config(ConfigCommand::SetScrollIndicators { enabled }) => assert!(enabled),
        other => panic!("Expected SetScrollIndicators, got {:?}", other),
    }
}

#[test]
fn render_command_set_show_fps() {
    let cmd = RenderCommand::Config(ConfigCommand::SetShowFps { enabled: true });
    match cmd {
        RenderCommand::Config(ConfigCommand::SetShowFps { enabled }) => assert!(enabled),
        other => panic!("Expected SetShowFps, got {:?}", other),
    }
}

#[test]
fn render_command_set_corner_radius() {
    let cmd = RenderCommand::Config(ConfigCommand::SetCornerRadius { radius: 8.0 });
    match cmd {
        RenderCommand::Config(ConfigCommand::SetCornerRadius { radius }) => assert_eq!(radius, 8.0),
        other => panic!("Expected SetCornerRadius, got {:?}", other),
    }
}

#[test]
fn render_command_set_extra_spacing() {
    let cmd = RenderCommand::Config(ConfigCommand::SetExtraSpacing {
        line_spacing: 2.0,
        letter_spacing: 0.5,
    });
    match cmd {
        RenderCommand::Config(ConfigCommand::SetExtraSpacing {
            line_spacing,
            letter_spacing,
        }) => {
            assert_eq!(line_spacing, 2.0);
            assert_eq!(letter_spacing, 0.5);
        }
        other => panic!("Expected SetExtraSpacing, got {:?}", other),
    }
}

#[test]
fn render_command_remove_child_frame() {
    let cmd = RenderCommand::Window(WindowCommand::RemoveChildFrame {
        frame: FrameRef::Frame(0xDEAD),
    });
    match cmd {
        RenderCommand::Window(WindowCommand::RemoveChildFrame { frame }) => {
            assert_eq!(frame, FrameRef::Frame(0xDEAD));
        }
        other => panic!("Expected RemoveChildFrame, got {:?}", other),
    }
}

#[test]
fn render_command_show_child_frame() {
    let cmd = RenderCommand::Window(WindowCommand::ShowChildFrame {
        frame: FrameRef::Frame(0xBEEF),
    });
    match cmd {
        RenderCommand::Window(WindowCommand::ShowChildFrame { frame }) => {
            assert_eq!(frame, FrameRef::Frame(0xBEEF));
        }
        other => panic!("Expected ShowChildFrame, got {:?}", other),
    }
}

#[test]
fn render_command_create_window() {
    let geometry_hints = GuiFrameGeometryHints {
        base_width: 42,
        base_height: 58,
        min_width: 42,
        min_height: 58,
        width_inc: 26,
        height_inc: 58,
    };
    let bg = neomacs_display_protocol::Color::rgb(0.2, 0.3, 0.4);
    let cmd = RenderCommand::Window(WindowCommand::CreateWindow {
        frame: FrameRef::Frame(99),
        width: 1024,
        height: 768,
        title: "New Frame".to_string(),
        geometry_hints,
        override_redirect: false,
        visibility: WindowVisibility::Invisible,
        decorated: false,
        background: Some(bg),
    });
    match cmd {
        RenderCommand::Window(WindowCommand::CreateWindow {
            frame,
            width,
            height,
            title,
            geometry_hints: actual_hints,
            override_redirect,
            visibility,
            decorated,
            background,
        }) => {
            assert_eq!(frame.raw_id(), 99);
            assert_eq!(width, 1024);
            assert_eq!(height, 768);
            assert_eq!(title, "New Frame");
            assert_eq!(actual_hints, geometry_hints);
            assert!(!override_redirect);
            assert_eq!(visibility, WindowVisibility::Invisible);
            assert!(!decorated);
            assert_eq!(background, Some(bg));
        }
        other => panic!("Expected CreateWindow, got {:?}", other),
    }
}

#[test]
fn render_command_destroy_window() {
    let cmd = RenderCommand::Window(WindowCommand::DestroyWindow {
        frame: FrameRef::Frame(99),
    });
    match cmd {
        RenderCommand::Window(WindowCommand::DestroyWindow { frame }) => {
            assert_eq!(frame.raw_id(), 99)
        }
        other => panic!("Expected DestroyWindow, got {:?}", other),
    }
}

#[test]
fn render_command_set_child_frame_style() {
    let cmd = RenderCommand::Config(ConfigCommand::SetChildFrameStyle {
        corner_radius: 12.0,
        shadow_enabled: true,
        shadow_layers: 3,
        shadow_offset: 4.0,
        shadow_opacity: 0.5,
    });
    match cmd {
        RenderCommand::Config(ConfigCommand::SetChildFrameStyle {
            corner_radius,
            shadow_enabled,
            shadow_layers,
            shadow_offset,
            shadow_opacity,
        }) => {
            assert_eq!(corner_radius, 12.0);
            assert!(shadow_enabled);
            assert_eq!(shadow_layers, 3);
            assert_eq!(shadow_offset, 4.0);
            assert_eq!(shadow_opacity, 0.5);
        }
        other => panic!("Expected SetChildFrameStyle, got {:?}", other),
    }
}

#[test]
fn render_command_video_lifecycle() {
    let id = VideoId::new(1);
    let create = RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Open {
        id,
        request: VideoOpenRequest {
            source: VideoSource::File(PathBuf::from("/home/user/video.mp4")),
            loop_mode: LoopMode::Infinite,
            initial_playback: InitialPlayback::Playing,
        },
    }));
    match create {
        RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Open { id, request })) => {
            assert_eq!(id, VideoId::new(1));
            assert!(matches!(
                request.source,
                VideoSource::File(path) if path == *"/home/user/video.mp4"
            ));
            assert_eq!(request.loop_mode, LoopMode::Infinite);
            assert_eq!(request.initial_playback, InitialPlayback::Playing);
        }
        other => panic!("expected typed video open, got {other:?}"),
    }

    let play = RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Control {
        id,
        action: PlaybackAction::Play,
    }));
    match play {
        RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Control {
            id,
            action: PlaybackAction::Play,
        })) => assert_eq!(id, VideoId::new(1)),
        other => panic!("expected typed video control, got {other:?}"),
    }

    let destroy = RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Close { id }));
    match destroy {
        RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Close { id })) => {
            assert_eq!(id, VideoId::new(1));
        }
        other => panic!("expected typed video close, got {other:?}"),
    }

    let (reply, received) = crossbeam_channel::bounded(1);
    let snapshot = RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Diagnostics {
        reply,
    }));
    match snapshot {
        RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Diagnostics { reply })) => {
            reply
                .send(Err("diagnostic fixture".to_owned()))
                .expect("diagnostic receiver remains alive");
        }
        other => panic!("expected typed video diagnostics request, got {other:?}"),
    }
    assert_eq!(
        received.recv().expect("diagnostic reply is delivered"),
        Err("diagnostic fixture".to_owned())
    );
}

#[test]
fn render_command_debug() {
    let cmd = RenderCommand::Lifecycle(LifecycleCommand::Shutdown);
    let debug = format!("{:?}", cmd);
    assert!(debug.contains("Shutdown"), "Debug output: {}", debug);
}

// ===================================================================
// PopupMenuItem
// ===================================================================

#[test]
fn popup_menu_item_construction() {
    let item = PopupMenuItem {
        kind: neomacs_display_protocol::menu::MenuItemKind::Command {
            availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
            indicator: neomacs_display_protocol::menu::MenuIndicator::None,
        },
        help: None,
        label: "Save".to_string(),
        shortcut: "C-x C-s".to_string(),
        depth: 0,
    };
    assert_eq!(item.label, "Save");
    assert_eq!(item.shortcut, "C-x C-s");
    assert!(item.enabled());
    assert!(!item.separator());
    assert!(!item.submenu());
    assert_eq!(item.depth, 0);
}

#[test]
fn popup_menu_item_separator() {
    let sep = PopupMenuItem {
        kind: neomacs_display_protocol::menu::MenuItemKind::Separator {
            availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
        },
        help: None,
        label: String::new(),
        shortcut: String::new(),
        depth: 0,
    };
    assert!(sep.separator());
    assert!(!sep.enabled());
}

#[test]
fn popup_menu_item_submenu() {
    let sub = PopupMenuItem {
        kind: neomacs_display_protocol::menu::MenuItemKind::Submenu {
            availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
        },
        help: None,
        label: "Recent Files".to_string(),
        shortcut: String::new(),
        depth: 1,
    };
    assert!(sub.submenu());
    assert_eq!(sub.depth, 1);
}

#[test]
fn popup_menu_item_clone() {
    let item = PopupMenuItem {
        kind: neomacs_display_protocol::menu::MenuItemKind::Command {
            availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
            indicator: neomacs_display_protocol::menu::MenuIndicator::None,
        },
        help: None,
        label: "Test".to_string(),
        shortcut: "M-x".to_string(),
        depth: 2,
    };
    let cloned = item.clone();
    assert_eq!(cloned.label, "Test");
    assert_eq!(cloned.depth, 2);
}

#[test]
fn popup_menu_item_debug() {
    let item = PopupMenuItem {
        kind: neomacs_display_protocol::menu::MenuItemKind::Command {
            availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
            indicator: neomacs_display_protocol::menu::MenuIndicator::None,
        },
        help: None,
        label: "Debug".to_string(),
        shortcut: String::new(),
        depth: 0,
    };
    let debug = format!("{:?}", item);
    assert!(debug.contains("PopupMenuItem"), "Debug output: {}", debug);
}

// ===================================================================
// Channel operations: send through crossbeam, receive correctly
// ===================================================================

#[test]
fn channel_sends_multiple_input_events_in_order() {
    let comms = ThreadComms::new();

    let events = vec![
        InputEvent::Key {
            key: neovm_core::keyboard::FrontendKey::Keysym(1),
            modifiers: 0,
            pressed: true,
            emacs_frame_id: 0,
        },
        InputEvent::Key {
            key: neovm_core::keyboard::FrontendKey::Keysym(2),
            modifiers: 0,
            pressed: true,
            emacs_frame_id: 0,
        },
        InputEvent::Key {
            key: neovm_core::keyboard::FrontendKey::Keysym(3),
            modifiers: 0,
            pressed: true,
            emacs_frame_id: 0,
        },
        unpresented_pointer(10.0, 20.0, 0, PointerAction::Move { modifiers: 0 }),
        InputEvent::WindowResize {
            width: 800,
            height: 600,
            scale_factor: 1.0,
            emacs_frame_id: 0,
        },
    ];

    for e in &events {
        comms.input_tx.send(e.clone()).unwrap();
    }

    // Receive and verify order
    for (i, expected) in events.iter().enumerate() {
        let received = comms.input_rx.try_recv().unwrap();
        let expected_debug = format!("{:?}", expected);
        let received_debug = format!("{:?}", received);
        assert_eq!(
            expected_debug, received_debug,
            "Event {} mismatch: expected {:?}, got {:?}",
            i, expected_debug, received_debug
        );
    }

    // No more events
    assert!(comms.input_rx.try_recv().is_err());
}

#[test]
fn channel_sends_multiple_commands_in_order() {
    let comms = ThreadComms::new();

    comms
        .cmd_tx
        .send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown))
        .unwrap();
    comms
        .cmd_tx
        .send(RenderCommand::Window(WindowCommand::RingBell {
            frame: FrameRef::Primary,
            style: neomacs_display_protocol::bell::BellStyle::Visible,
        }))
        .unwrap();
    comms
        .cmd_tx
        .send(RenderCommand::Ui(UiCommand::DismissTooltip {
            ticket: neomacs_display_protocol::tooltip::TooltipClient::default().present(None),
        }))
        .unwrap();

    match comms.cmd_rx.try_recv().unwrap() {
        RenderCommand::Lifecycle(LifecycleCommand::Shutdown) => {}
        other => panic!("Expected Shutdown, got {:?}", other),
    }
    match comms.cmd_rx.try_recv().unwrap() {
        RenderCommand::Window(WindowCommand::RingBell { frame, .. }) => {
            assert_eq!(frame.raw_id(), 0)
        }
        other => panic!("Expected RingBell, got {:?}", other),
    }
    match comms.cmd_rx.try_recv().unwrap() {
        RenderCommand::Ui(UiCommand::DismissTooltip { .. }) => {}
        other => panic!("Expected HideTooltip, got {:?}", other),
    }

    assert!(comms.cmd_rx.try_recv().is_err());
}

#[test]
fn channel_empty_recv_returns_error() {
    let comms = ThreadComms::new();
    assert!(comms.input_rx.try_recv().is_err());
    assert!(comms.cmd_rx.try_recv().is_err());
    assert!(comms.frame_rx.try_recv().is_err());
}

// ===================================================================
// Cross-thread usage simulation
// ===================================================================

#[test]
fn cross_thread_input_event_delivery() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();

    let handle = std::thread::spawn(move || {
        render.send_input(InputEvent::Key {
            key: neovm_core::keyboard::FrontendKey::Keysym(0x61), // 'a'
            modifiers: 0,
            pressed: true,
            emacs_frame_id: 0,
        });
        render.send_input(InputEvent::WindowResize {
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            emacs_frame_id: 0,
        });
    });

    handle.join().unwrap();

    // Both events should be receivable on the Emacs side
    let evt1 = emacs.input_rx.try_recv().unwrap();
    match evt1 {
        InputEvent::Key { key, .. } => {
            assert_eq!(key, neovm_core::keyboard::FrontendKey::Keysym(0x61))
        }
        other => panic!("Expected Key, got {:?}", other),
    }

    let evt2 = emacs.input_rx.try_recv().unwrap();
    match evt2 {
        InputEvent::WindowResize { width, height, .. } => {
            assert_eq!(width, 1920);
            assert_eq!(height, 1080);
        }
        other => panic!("Expected WindowResize, got {:?}", other),
    }
}

#[test]
fn cross_thread_command_delivery() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();

    let handle = std::thread::spawn(move || {
        let cmd = render.cmd_rx.recv().unwrap();
        match cmd {
            RenderCommand::Window(WindowCommand::SetFrameWindowTitle { frame, title }) => {
                assert_eq!(frame, FrameRef::Primary);
                assert_eq!(title, "test-title");
            }
            other => panic!("Expected SetFrameWindowTitle, got {:?}", other),
        }
    });

    emacs
        .cmd_tx
        .send(RenderCommand::Window(WindowCommand::SetFrameWindowTitle {
            frame: FrameRef::Primary,
            title: "test-title".to_string(),
        }))
        .unwrap();

    handle.join().unwrap();
}

#[test]
fn cross_thread_frame_delivery() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();

    let handle = std::thread::spawn(move || {
        let frame = render.frame_rx.recv().unwrap();
        assert_eq!(frame.frame_pixel_width, 1920.0);
        assert_eq!(frame.frame_pixel_height, 1080.0);
    });

    let buf = FrameGlyphBuffer::with_size(1920.0, 1080.0);
    let state = FrameDisplayState::from_frame_glyph_buffer(&buf);
    emacs.frame_tx.submit(sealed_test_state(state)).unwrap();

    handle.join().unwrap();
}

#[test]
fn native_window_ids_retire_without_affecting_other_frames() {
    let ids = SharedNativeWindowIds::default();
    {
        let mut map = ids.lock().unwrap();
        map.insert(
            7,
            NativeWindowIds {
                window_id: 0x100,
                outer_window_id: 0x100,
            },
        );
        map.insert(
            8,
            NativeWindowIds {
                window_id: 0x200,
                outer_window_id: 0x200,
            },
        );
    }
    remove_native_window_ids(&ids, 7);
    assert_eq!(ids.lock().unwrap().get(&7), None);
    assert!(ids.lock().unwrap().get(&8).is_some());
}
