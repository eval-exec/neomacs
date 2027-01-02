use super::*;
use crate::render_thread::frame_windows::{FrameLifecycle, GuiFrameRenderState};
use neomacs_display_protocol::{
    ChromeBandRequest, Color, ContentInsets, DeviceScale, FrameChrome, FrameChromeContent,
    FrameSize, MenuBarContent, MenuBarItem, SurfaceState,
};

#[test]
fn native_titlebar_is_not_a_menu_hit_and_popup_anchor_stays_frame_local() {
    let mut frame = crate::core::frame_glyphs::FrameGlyphBuffer::with_size(800.0, 572.0);
    frame.frame_chrome = FrameChrome::layout(
        FrameSize::new(800.0, 572.0).unwrap(),
        vec![ChromeBandRequest::new(
            FrameChromeKind::MenuBar,
            18.0,
            FrameChromeContent::MenuBar(MenuBarContent::new(
                vec![
                    neomacs_display_protocol::frame_chrome::PositionedMenuHeading::measure(
                        MenuBarItem {
                            index: 0,
                            label: "Help".into(),
                            key: "help".into(),
                        },
                        8.0,
                        18.0,
                        0.0,
                        |_| neomacs_display_protocol::frame_chrome::MenuHeadingText::Cells {
                            width: 48.0,
                        },
                    ),
                ],
                Color::WHITE,
                Color::BLACK,
            )),
        )],
    )
    .unwrap();
    let mut render = GuiFrameRenderState::new_without_device(
        42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(Some(frame), None, Default::default(), Default::default());
    let SurfaceState::Drawable(surface) =
        SurfaceState::from_device_size(1600, 1200, DeviceScale::new(2.0).unwrap()).unwrap()
    else {
        unreachable!()
    };
    render.set_surface_state(SurfaceState::Drawable(
        surface.with_content_insets(ContentInsets::new(0, 56, 0, 0)),
    ));
    let window = GuiFrameWindowState {
        visibility: crate::render_thread::frame_windows::NativeWindowVisibility::Visible,
        pending_scale_factor: None,
        input_focus: crate::render_thread::frame_windows::WindowInputFocus::RootFrame,
        os_focused: false,
        lifecycle: FrameLifecycle::Pending {
            width: 1600,
            height: 1200,
            scale_factor: 2.0,
            mouse_hidden_for_typing: false,
            ime: crate::render_thread::frame_windows::ImeSessionState::Disabled,
            chrome: Default::default(),
            geometry_hints: None,
            pending_position: None,
            absence: crate::render_thread::frame_windows::WindowAbsence::Startup,
        },
        render,
    };
    assert!(RenderApp::frame_window_menu_hit_test(&window, 20.0, 10.0).is_none());
    let hit = RenderApp::frame_window_menu_hit_test(&window, 20.0, 38.0)
        .expect("Help below native titlebar");
    assert_eq!(hit.key, "help");
    assert_eq!(hit.anchor.y, 0.0, "evaluator receives frame-local anchors");
    assert_eq!(
        window
            .render
            .surface_point_from_frame(hit.anchor.x, hit.anchor.y),
        Some((8.0, 28.0))
    );
    assert_eq!(
        RenderApp::frame_window_band_bounds(&window, FrameChromeKind::MenuBar)
            .unwrap()
            .y(),
        28.0
    );
}

#[test]
fn pointer_entered_updates_mouse_position_for_subsequent_scroll_without_motion() {
    use crate::thread_comm::{InputEvent, PointerAction, ThreadComms};
    use std::sync::{Arc, Mutex};
    use winit::{
        dpi::PhysicalPosition,
        event::{MouseScrollDelta, PointerKind, TouchPhase, WindowEvent},
        window::WindowId,
    };

    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let window_id = WindowId::from_raw(7);
    app.frame_windows.primary_winit_id = Some(window_id);

    // Primary PointerEntered with zero subsequent PointerMoved must update
    // mouse_pos so a scroll event targets the entered coordinates instead of
    // (0.0, 0.0).
    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PointerEntered {
            device_id: None,
            position: PhysicalPosition::new(200.0, 240.0),
            primary: true,
            kind: PointerKind::Mouse,
        },
    )
    .expect("PointerEntered is handled");
    assert_eq!(
        app.frame_windows.primary_window().unwrap().render.mouse_pos,
        (200.0, 240.0)
    );

    // Non-primary PointerEntered must not overwrite the primary pointer's position.
    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PointerEntered {
            device_id: None,
            position: PhysicalPosition::new(12.0, 16.0),
            primary: false,
            kind: PointerKind::Mouse,
        },
    )
    .expect("non-primary PointerEntered is accepted");
    assert_eq!(
        app.frame_windows.primary_window().unwrap().render.mouse_pos,
        (200.0, 240.0)
    );

    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::MouseWheel {
            device_id: None,
            delta: MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
            phase: TouchPhase::Moved,
            source: winit::event::ScrollSource::Unknown,
            timestamp: None,
        },
    )
    .expect("MouseWheel is handled");

    let mut scroll_pos = None;
    while let Ok(event) = emacs.input_rx.try_recv() {
        let inner = match event {
            InputEvent::Tracked { event, .. } => *event,
            other => other,
        };
        let inner = match inner {
            InputEvent::Observed { event, .. } => *event,
            other => other,
        };
        if let InputEvent::PositionedPointer(pointer) = inner
            && matches!(pointer.action, PointerAction::Scroll { .. })
        {
            scroll_pos = Some((pointer.position.x, pointer.position.y));
        }
    }
    assert_eq!(
        scroll_pos,
        Some((200.0, 240.0)),
        "MouseWheel after PointerEntered without PointerMoved must use entered coordinates"
    );
}

/// An open menu takes the motion on its owner window, so the position must be
/// recorded before the menu sees the event.
#[test]
fn pointer_position_is_recorded_before_a_popup_can_take_the_event() {
    use crate::thread_comm::ThreadComms;
    use std::sync::{Arc, Mutex};
    use winit::{
        dpi::PhysicalPosition,
        event::{PointerKind, PointerSource, WindowEvent},
        window::WindowId,
    };

    let (_emacs, render) = ThreadComms::new().split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let window_id = WindowId::from_raw(7);
    app.frame_windows.primary_winit_id = Some(window_id);
    let position = |app: &RenderApp| app.frame_windows.primary_window().unwrap().render.mouse_pos;

    let moved = WindowEvent::PointerMoved {
        device_id: None,
        position: PhysicalPosition::new(200.0, 240.0),
        primary: true,
        source: PointerSource::Mouse,
        timestamp: None,
    };
    app.handle_pre_lifecycle_window_event(window_id, &moved);
    assert_eq!(position(&app), (200.0, 240.0));

    let second_finger = WindowEvent::PointerEntered {
        device_id: None,
        position: PhysicalPosition::new(12.0, 16.0),
        primary: false,
        kind: PointerKind::Mouse,
    };
    app.handle_pre_lifecycle_window_event(window_id, &second_finger);
    assert_eq!(position(&app), (200.0, 240.0));
}

#[test]
fn pinch_gesture_dispatches_positioned_pinch_with_modifiers_and_cumulative_scale() {
    use crate::backend::wgpu::NEOMACS_CTRL_MASK;
    use crate::render_thread::pinch_input::CONTINUATION_DX;
    use crate::thread_comm::{InputEvent, PointerAction, ThreadComms};
    use std::sync::{Arc, Mutex};
    use winit::{
        dpi::PhysicalPosition,
        event::{PointerKind, TouchPhase, WindowEvent},
        window::WindowId,
    };

    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let window_id = WindowId::from_raw(9);
    app.frame_windows.primary_winit_id = Some(window_id);
    app.modifiers = NEOMACS_CTRL_MASK;

    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PointerEntered {
            device_id: None,
            position: PhysicalPosition::new(120.0, 180.0),
            primary: true,
            kind: PointerKind::Mouse,
        },
    )
    .expect("PointerEntered is handled");

    for (delta, phase) in [
        (0.10, TouchPhase::Started),
        (0.15, TouchPhase::Moved),
        (0.0, TouchPhase::Ended),
    ] {
        app.dispatch_pointer_window_event(
            window_id,
            WindowEvent::PinchGesture {
                device_id: None,
                delta,
                phase,
            },
        )
        .expect("PinchGesture is handled");
    }

    let mut pinches = Vec::new();
    while let Ok(event) = emacs.input_rx.try_recv() {
        let inner = match event {
            InputEvent::Tracked { event, .. } => *event,
            other => other,
        };
        let inner = match inner {
            InputEvent::Observed { event, .. } => *event,
            other => other,
        };
        if let InputEvent::PositionedPointer(pointer) = inner
            && let PointerAction::Pinch {
                dx,
                dy,
                scale,
                angle,
                modifiers,
            } = pointer.action
        {
            pinches.push((
                pointer.position.x,
                pointer.position.y,
                dx,
                dy,
                scale,
                angle,
                modifiers,
            ));
        }
    }

    assert_eq!(pinches.len(), 3);
    assert_eq!(pinches[0].0, 120.0);
    assert_eq!(pinches[0].1, 180.0);
    assert_eq!(pinches[0].2, 0.0);
    assert_eq!(pinches[0].3, 0.0);
    assert!((pinches[0].4 - 1.10).abs() < 1e-12);
    assert_eq!(pinches[0].5, 0.0);
    assert_eq!(pinches[0].6, NEOMACS_CTRL_MASK);

    assert_eq!(pinches[1].2, CONTINUATION_DX);
    assert!((pinches[1].4 - 1.25).abs() < 1e-12);
    assert_eq!(pinches[1].6, NEOMACS_CTRL_MASK);

    assert_eq!(pinches[2].2, CONTINUATION_DX);
    assert!((pinches[2].4 - 1.25).abs() < 1e-12);
}

#[test]
fn pinch_gesture_preserves_state_across_pointer_leave_and_resets_on_focus_loss() {
    use crate::render_thread::pinch_input::CONTINUATION_DX;
    use crate::thread_comm::{InputEvent, PointerAction, ThreadComms};
    use std::sync::{Arc, Mutex};
    use winit::{
        dpi::PhysicalPosition,
        event::{PointerKind, TouchPhase, WindowEvent},
        window::WindowId,
    };

    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let window_id = WindowId::from_raw(11);
    app.frame_windows.primary_winit_id = Some(window_id);

    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PointerEntered {
            device_id: None,
            position: PhysicalPosition::new(80.0, 90.0),
            primary: true,
            kind: PointerKind::Mouse,
        },
    )
    .expect("PointerEntered is handled");

    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PinchGesture {
            device_id: None,
            delta: 0.10,
            phase: TouchPhase::Started,
        },
    )
    .expect("PinchGesture Started is handled");

    // Pointer leaving the window mid-gesture must not reset active pinch state.
    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PointerLeft {
            device_id: None,
            position: None,
            primary: true,
            kind: PointerKind::Mouse,
        },
    )
    .expect("PointerLeft is handled");

    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PinchGesture {
            device_id: None,
            delta: 0.15,
            phase: TouchPhase::Moved,
        },
    )
    .expect("PinchGesture Moved after PointerLeft is handled");

    // Focus loss cancels pointer interaction and resets active pinch state.
    app.frame_windows
        .get_by_winit_mut(window_id)
        .unwrap()
        .render
        .cancel_pointer_interaction();

    // Ended after focus-loss reset is ignored.
    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PinchGesture {
            device_id: None,
            delta: 0.0,
            phase: TouchPhase::Ended,
        },
    )
    .expect("PinchGesture Ended after focus loss is handled");

    // A subsequent Moved starts a brand new gesture from 1.0 + delta with dx = 0.0.
    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PinchGesture {
            device_id: None,
            delta: 0.20,
            phase: TouchPhase::Moved,
        },
    )
    .expect("PinchGesture Moved after focus loss starts fresh");

    let mut pinches = Vec::new();
    while let Ok(event) = emacs.input_rx.try_recv() {
        let inner = match event {
            InputEvent::Tracked { event, .. } => *event,
            other => other,
        };
        let inner = match inner {
            InputEvent::Observed { event, .. } => *event,
            other => other,
        };
        if let InputEvent::PositionedPointer(pointer) = inner
            && let PointerAction::Pinch { dx, scale, .. } = pointer.action
        {
            pinches.push((dx, scale));
        }
    }

    assert_eq!(pinches.len(), 3);
    assert_eq!(pinches[0].0, 0.0);
    assert!((pinches[0].1 - 1.10).abs() < 1e-12);
    assert_eq!(pinches[1].0, CONTINUATION_DX);
    assert!((pinches[1].1 - 1.25).abs() < 1e-12);
    assert_eq!(pinches[2].0, 0.0);
    assert!((pinches[2].1 - 1.20).abs() < 1e-12);
}

/// GNU's ButtonPress and ButtonRelease handlers never call
/// `note_mouse_movement`: a click sends a press and a release, and only the
/// pointer's own motion sends a movement.  A movement made up between the two
/// is read by whatever tracks the mouse from the press on, and evil takes any
/// such movement for a drag (issue 1625).
#[test]
fn a_click_sends_its_press_and_release_and_no_pointer_motion() {
    use crate::thread_comm::{InputEvent, PointerAction, ThreadComms};
    use std::sync::{Arc, Mutex};
    use winit::{
        dpi::PhysicalPosition,
        event::{ElementState, MouseButton, PointerSource, WindowEvent},
        window::WindowId,
    };

    #[derive(Debug, PartialEq)]
    enum Sent {
        Motion(f32, f32),
        Button { pressed: bool, x: f32, y: f32 },
    }

    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let window_id = WindowId::from_raw(11);
    app.frame_windows.primary_winit_id = Some(window_id);

    app.dispatch_pointer_window_event(
        window_id,
        WindowEvent::PointerMoved {
            device_id: None,
            position: PhysicalPosition::new(200.0, 240.0),
            primary: true,
            source: PointerSource::Mouse,
            timestamp: None,
        },
    )
    .expect("PointerMoved is handled");
    // The press lands two pixels from the last motion, as when the window
    // system merged the motion into the button event.
    for state in [ElementState::Pressed, ElementState::Released] {
        app.dispatch_pointer_window_event(
            window_id,
            WindowEvent::PointerButton {
                device_id: None,
                state,
                position: PhysicalPosition::new(202.0, 240.0),
                primary: true,
                button: MouseButton::Left.into(),
                is_macos_activation_click: false,
                timestamp: None,
            },
        )
        .expect("PointerButton is handled");
    }

    let mut sent = Vec::new();
    while let Ok(event) = emacs.input_rx.try_recv() {
        let inner = match event {
            InputEvent::Tracked { event, .. } => *event,
            other => other,
        };
        let inner = match inner {
            InputEvent::Observed { event, .. } => *event,
            other => other,
        };
        if let InputEvent::PositionedPointer(pointer) = inner {
            let (x, y) = (pointer.position.x, pointer.position.y);
            match pointer.action {
                PointerAction::Move { .. } => sent.push(Sent::Motion(x, y)),
                PointerAction::Button { pressed, .. } => sent.push(Sent::Button { pressed, x, y }),
                _ => {}
            }
        }
    }
    assert_eq!(
        sent,
        [
            Sent::Motion(200.0, 240.0),
            Sent::Button {
                pressed: true,
                x: 202.0,
                y: 240.0
            },
            Sent::Button {
                pressed: false,
                x: 202.0,
                y: 240.0
            },
        ]
    );
}

/// GNU's view answers `acceptsFirstMouse:` with `ns-click-through`
/// (`src/nsterm.m:7183`): with nil, the click that brings a window forward
/// reaches the frame neither as a press nor as a release, and the next click
/// reaches it as usual.
#[cfg(target_os = "macos")]
#[test]
fn an_activating_click_reaches_the_frame_only_with_ns_click_through() {
    use crate::thread_comm::{InputEvent, PointerAction, ThreadComms};
    use std::sync::{Arc, Mutex};
    use winit::{
        dpi::PhysicalPosition,
        event::{ElementState, MouseButton, WindowEvent},
        window::WindowId,
    };

    for (click_through, expected) in [
        (true, vec![true, false, true, false]),
        (false, vec![true, false]),
    ] {
        let comms = ThreadComms::new();
        let (emacs, render) = comms.split();
        let mut app = RenderApp::new(
            render,
            800,
            600,
            "test".to_string(),
            Arc::new(crate::render_thread::ImageRenderState::default()),
            Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
            true,
            #[cfg(feature = "neo-term")]
            crate::terminal::new_shared_terminals(),
        );
        let window_id = WindowId::from_raw(11);
        app.frame_windows.primary_winit_id = Some(window_id);
        app.ns_settings.click_through = click_through;

        for activating in [true, false] {
            for state in [ElementState::Pressed, ElementState::Released] {
                let event = WindowEvent::PointerButton {
                    device_id: None,
                    state,
                    position: PhysicalPosition::new(202.0, 240.0),
                    primary: true,
                    button: MouseButton::Left.into(),
                    is_macos_activation_click: activating,
                    timestamp: None,
                };
                if !app.handle_pre_lifecycle_window_event(window_id, &event) {
                    app.dispatch_pointer_window_event(window_id, event)
                        .expect("PointerButton is handled");
                }
            }
        }

        let mut presses = Vec::new();
        while let Ok(event) = emacs.input_rx.try_recv() {
            let inner = match event {
                InputEvent::Tracked { event, .. } => *event,
                other => other,
            };
            let inner = match inner {
                InputEvent::Observed { event, .. } => *event,
                other => other,
            };
            if let InputEvent::PositionedPointer(pointer) = inner
                && let PointerAction::Button { pressed, .. } = pointer.action
            {
                presses.push(pressed);
            }
        }
        assert_eq!(presses, expected, "ns-click-through {click_through}");
    }

    // Chorded click regression: holding an ignored activating left click,
    // pressing and releasing the right button, then releasing the left button
    // must deliver only the right click and still swallow the left release.
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let window_id = WindowId::from_raw(12);
    app.frame_windows.primary_winit_id = Some(window_id);
    app.ns_settings.click_through = false;

    for (button, state, activating) in [
        (MouseButton::Left, ElementState::Pressed, true),
        (MouseButton::Right, ElementState::Pressed, false),
        (MouseButton::Right, ElementState::Released, false),
        (MouseButton::Left, ElementState::Released, false),
    ] {
        let event = WindowEvent::PointerButton {
            device_id: None,
            state,
            position: PhysicalPosition::new(202.0, 240.0),
            primary: true,
            button: button.into(),
            is_macos_activation_click: activating,
            timestamp: None,
        };
        if !app.handle_pre_lifecycle_window_event(window_id, &event) {
            app.dispatch_pointer_window_event(window_id, event)
                .expect("PointerButton is handled");
        }
    }

    let mut observed = Vec::new();
    while let Ok(event) = emacs.input_rx.try_recv() {
        let inner = match event {
            InputEvent::Tracked { event, .. } => *event,
            other => other,
        };
        let inner = match inner {
            InputEvent::Observed { event, .. } => *event,
            other => other,
        };
        if let InputEvent::PositionedPointer(pointer) = inner
            && let PointerAction::Button {
                button, pressed, ..
            } = pointer.action
        {
            observed.push((button, pressed));
        }
    }
    assert_eq!(observed, vec![(3, true), (3, false)]);
}

#[cfg(target_os = "macos")]
#[test]
fn older_ns_settings_revision_cannot_overwrite_newer_settings() {
    use crate::thread_comm::ThreadComms;
    use neomacs_display_protocol::{NsSettings, NsSettingsRevision, NsSettingsSnapshot};
    use std::sync::{Arc, Mutex};

    let comms = ThreadComms::new();
    let (_emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );

    let older = NsSettingsSnapshot::capture(NsSettings {
        click_through: true,
        antialias_text: true,
        use_thin_smoothing: false,
        auto_hide_menu_bar: false,
        native_fullscreen: true,
    });
    let newer = NsSettingsSnapshot::capture(NsSettings {
        click_through: false,
        antialias_text: false,
        use_thin_smoothing: true,
        auto_hide_menu_bar: true,
        native_fullscreen: false,
    });
    assert!(older.revision.is_older_than(newer.revision));

    // Newer parent frame arrives first, then deferred child frame retries with
    // its older snapshot: the newer settings must stay in force.
    app.adopt_ns_settings(newer);
    app.adopt_ns_settings(older);
    assert_eq!(app.ns_settings, newer.settings);
    assert_eq!(app.ns_settings_revision, newer.revision);

    // An unordered synthetic snapshot also cannot clobber an ordered one.
    app.adopt_ns_settings(NsSettingsSnapshot {
        revision: NsSettingsRevision::UNORDERED,
        settings: older.settings,
    });
    assert_eq!(app.ns_settings, newer.settings);
}

#[cfg(all(target_os = "macos", feature = "webview"))]
#[test]
fn adopt_webview_key_policy_ignores_older_and_unordered_revisions() {
    use neomacs_display_protocol::{
        NsSettings, NsSettingsRevision, NsSettingsSnapshot, WebViewKeyPolicy,
    };

    let mut app = crate::render_thread::tests::make_test_app();
    let older = NsSettingsSnapshot::capture(NsSettings::default()).revision;
    let newer = NsSettingsSnapshot::capture(NsSettings::default()).revision;
    assert!(older.is_older_than(newer));

    assert!(app.adopt_webview_key_policy(newer, WebViewKeyPolicy::EmacsKeepsKeys));
    assert_eq!(app.webview_key_policy_revision, newer);
    assert_eq!(app.webview_key_policy, WebViewKeyPolicy::EmacsKeepsKeys);

    // Older and unordered revisions must be rejected without replacing the adopted policy.
    assert!(!app.adopt_webview_key_policy(older, WebViewKeyPolicy::AskPage));
    assert_eq!(app.webview_key_policy_revision, newer);
    assert_eq!(app.webview_key_policy, WebViewKeyPolicy::EmacsKeepsKeys);

    assert!(
        !app.adopt_webview_key_policy(NsSettingsRevision::UNORDERED, WebViewKeyPolicy::AskPage,)
    );
    assert_eq!(app.webview_key_policy_revision, newer);
    assert_eq!(app.webview_key_policy, WebViewKeyPolicy::EmacsKeepsKeys);
}
