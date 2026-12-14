use super::*;
use crate::emacs_core::eval::keyboard::NativeNonKeyKind;

// Behavior expectations, independent of the production scheduling enum.
#[derive(Debug, PartialEq, Eq)]
enum FrontendEventClass {
    Command,
    LispSpecial,
    Internal,
}

#[derive(Clone, Copy)]
enum PendingPolicy {
    Always,
    Never,
    TrackMouse,
    Focus { focused: bool },
    Filterable(&'static str),
}

#[test]
fn frame_shader_failure_is_visible_without_optional_lisp_library() {
    let mut eval = crate::emacs_core::Context::new(crate::test_utils::unit_runtime());
    assert!(
        eval.obarray
            .symbol_value_copied("neomacs-frame-shader-error-functions")
            .is_none(),
        "the -Q primitive path starts without neomacs-surface.el"
    );

    let effects = report_frame_shader_failure(&mut eval, "device rejected module")
        .expect("the fallback reporter must not hide the original failure");

    assert_eq!(
        eval.current_message_text().as_deref(),
        Some("neomacs frame shader failed to build: device rejected module")
    );
    assert!(effects.redisplay_needed);
}

#[test]
fn frame_shader_failure_uses_customizable_hook_when_loaded() {
    let mut eval = crate::emacs_core::Context::new(crate::test_utils::unit_runtime());
    eval.eval_str(
        r#"(setq neomacs-frame-shader-error-functions
                 (list (lambda (error)
                         (setq neomacs-frame-shader-test-error error))))"#,
    )
    .expect("install frame shader error hook");

    let effects = report_frame_shader_failure(&mut eval, "backend detail")
        .expect("frame shader hook should run");

    let captured = eval
        .obarray
        .symbol_value_copied("neomacs-frame-shader-test-error")
        .expect("hook captured the renderer error");
    assert_eq!(
        captured
            .as_lisp_string()
            .and_then(|string| string.as_utf8_str()),
        Some("backend detail")
    );
    assert!(effects.redisplay_needed);
}

fn assert_policy(
    event: InputEvent,
    class: FrontendEventClass,
    pending: PendingPolicy,
    expected_interrupts: bool,
    wait_special: bool,
) {
    let actual_class = match semantics(&event) {
        FrontendEventSemantics::Command => FrontendEventClass::Command,
        FrontendEventSemantics::Internal(_) => FrontendEventClass::Internal,
        FrontendEventSemantics::MouseMotion
        | FrontendEventSemantics::ServiceDuringWait
        | FrontendEventSemantics::SpecialInput { .. } => FrontendEventClass::LispSpecial,
    };
    assert_eq!(actual_class, class, "class for {event:?}");
    assert_eq!(
        interrupts(&event),
        expected_interrupts,
        "interrupt policy for {event:?}"
    );
    for track_mouse in [false, true] {
        let (expected_pending, ignored_symbol) = match pending {
            PendingPolicy::Always => (true, None),
            PendingPolicy::Never => (false, None),
            PendingPolicy::TrackMouse => (track_mouse, None),
            PendingPolicy::Focus { focused } => {
                (true, Some(if focused { "focus-in" } else { "focus-out" }))
            }
            PendingPolicy::Filterable(symbol) => (true, Some(symbol)),
        };
        assert_eq!(
            counts_as_input(
                &event,
                FrontendInputQuery::Pending(InputPendingFilter::ConfiguredIgnoreList),
                track_mouse,
                &|_| false
            ),
            expected_pending,
            "pending policy for {event:?}, track-mouse={track_mouse}"
        );
        assert_eq!(
            counts_as_input(
                &event,
                FrontendInputQuery::Pending(InputPendingFilter::ConfiguredIgnoreList),
                track_mouse,
                &|symbol| Some(symbol) == ignored_symbol
            ),
            expected_pending && ignored_symbol.is_none(),
            "filtered pending policy for {event:?}, track-mouse={track_mouse}"
        );
        assert_eq!(
            counts_as_input(&event, FrontendInputQuery::Readable, track_mouse, &|_| true),
            expected_pending,
            "a reader must not apply input-pending-p filters for {event:?}"
        );
        assert_eq!(
            is_wait_special(&event, track_mouse),
            wait_special && !(matches!(pending, PendingPolicy::TrackMouse) && track_mouse),
            "wait policy for {event:?}, track-mouse={track_mouse}"
        );
    }
}

#[test]
fn native_nonkey_keeps_its_frame_alive_without_requesting_control_g() {
    for frame in [0, 42, 0x1_0000_0000] {
        let event = InputEvent::NativeNonKey {
            kind: NativeNonKeyKind::PowerOff,
            emacs_frame_id: frame,
        };
        let mut retained = Vec::new();
        event.retained_frame_ids(&mut retained);
        assert_eq!(retained, if frame == 0 { vec![] } else { vec![frame] });
        assert!(!event.requests_default_quit());
    }
}

#[test]
fn font_rendering_notification_is_wait_service_not_command_or_quit_input() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    for backend in [GraphicalBackend::Wayland, GraphicalBackend::X11] {
        let event = InputEvent::SystemFontRenderingChanged {
            display: GraphicalDisplayIdentity::anonymous_connection(backend),
        };
        let mut retained = Vec::new();
        event.retained_frame_ids(&mut retained);
        assert!(retained.is_empty(), "a display notification owns no frame");
        assert!(!event.requests_default_quit());
        assert_policy(
            event,
            FrontendEventClass::LispSpecial,
            PendingPolicy::Never,
            false,
            true,
        );
    }
}

#[test]
fn unbound_wayland_font_rendering_notification_still_invalidates_redisplay() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    let mut eval = crate::emacs_core::Context::new(crate::test_utils::unit_runtime());
    eval.eval_str("(setq special-event-map nil)").unwrap();
    let signature = eval.redisplay_signature();
    *eval.last_redisplay_signature = Some(signature);
    let before = eval.redisplay_generation();
    assert!(
        eval.handle_system_font_rendering_input_event(
            GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-raster-test")
                .unwrap()
        )
        .unwrap()
    );
    assert_eq!(eval.redisplay_generation(), before.wrapping_add(1));
    assert!(eval.last_redisplay_signature.is_none());
}

#[test]
fn x11_font_rendering_notification_does_not_invalidate_redisplay() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    let mut eval = crate::emacs_core::Context::new(crate::test_utils::unit_runtime());
    eval.eval_str("(setq special-event-map nil)").unwrap();
    let signature = eval.redisplay_signature();
    *eval.last_redisplay_signature = Some(signature);
    let before = eval.redisplay_generation();
    assert!(
        !eval
            .handle_system_font_rendering_input_event(
                GraphicalDisplayIdentity::named(GraphicalBackend::X11, ":359").unwrap()
            )
            .unwrap()
    );
    assert_eq!(eval.redisplay_generation(), before);
    assert!(eval.last_redisplay_signature.is_some());
}

#[test]
fn every_transport_variant_has_locked_down_semantics() {
    use crate::emacs_core::eval::keyboard::{KeyEvent, Modifiers, MouseButton};

    let command_events = [
        InputEvent::raw_tty_bytes(vec![0x1b], 0),
        InputEvent::TtyByte {
            byte: b'k',
            target: crate::emacs_core::eval::keyboard::TtyInputTarget::SelectedFrame,
        },
        InputEvent::TtyCharacter {
            character: neovm_value::emacs_char::EmacsChar::from_char('k'),
            target: crate::emacs_core::eval::keyboard::TtyInputTarget::SelectedFrame,
        },
        InputEvent::key_press(KeyEvent::char('k')),
        InputEvent::NativeNonKey {
            kind: NativeNonKeyKind::PowerOff,
            emacs_frame_id: 0,
        },
        InputEvent::MousePress {
            button: MouseButton::Left,
            x: 0.0,
            y: 0.0,
            modifiers: Modifiers::none(),
            target_frame_id: 0,
        },
        InputEvent::MouseRelease {
            button: MouseButton::Left,
            x: 0.0,
            y: 0.0,
            target_frame_id: 0,
        },
        InputEvent::MouseScroll {
            delta_x: 0.0,
            delta_y: 1.0,
            x: 0.0,
            y: 0.0,
            modifiers: Modifiers::none(),
            target_frame_id: 0,
        },
        InputEvent::MenuSelection {
            index: 0,
            token: None,
        },
        InputEvent::ToolBarClick {
            index: 0,
            emacs_frame_id: 0,
        },
        InputEvent::PresentedPointer {
            presentation: 1,
            interaction: 0,
            pressed: true,
            button: 1,
            x: 0.0,
            y: 0.0,
            emacs_frame_id: 0,
        },
        InputEvent::MenuBarClick {
            request_id: None,
            index: 0,
            key: "file".to_string(),
            menu_x: 0.0,
            menu_y: 0.0,
            anchor_x: 0.0,
            anchor_y: 0.0,
            anchor_width: 0.0,
            anchor_height: 0.0,
            emacs_frame_id: 0,
        },
        InputEvent::NativeMenuBarSelection {
            generation: neomacs_display_protocol::menu::MenuBarGeneration::ZERO,
            frame_id: neovm_value::display_vocab::FrameId(0),
            pane_key: "file".to_string(),
            item_id: 1,
        },
        InputEvent::NativeMenuBarEvent {
            key: crate::emacs_core::eval::keyboard::NativeMenuBarEventKey::Fixnum(1),
            emacs_frame_id: 0,
        },
        InputEvent::NativeToolBarSelection {
            generation: 1,
            frame_id: 0,
            item_id: 1,
            modifiers: 0,
        },
        InputEvent::NativeNonKey {
            kind: NativeNonKeyKind::ToggleToolbar,
            emacs_frame_id: 0,
        },
    ];
    for event in command_events {
        assert_policy(
            event,
            FrontendEventClass::Command,
            PendingPolicy::Always,
            true,
            false,
        );
    }

    assert_policy(
        InputEvent::MouseMove {
            x: 0.0,
            y: 0.0,
            modifiers: Modifiers::none(),
            target_frame_id: 0,
        },
        FrontendEventClass::LispSpecial,
        PendingPolicy::TrackMouse,
        false,
        true,
    );
    assert_policy(
        InputEvent::PixelScroll {
            delta_x: 0.0,
            delta_y: 1.0,
            x: 0.0,
            y: 0.0,
            modifiers: Modifiers::none(),
            target_frame_id: 0,
        },
        FrontendEventClass::Command,
        PendingPolicy::Always,
        true,
        false,
    );
    assert_policy(
        InputEvent::Resize {
            width: 1,
            height: 1,
            scale_factor: 1.0,
            emacs_frame_id: 0,
        },
        FrontendEventClass::LispSpecial,
        PendingPolicy::Never,
        false,
        true,
    );
    assert_policy(
        InputEvent::DisplayReset,
        FrontendEventClass::LispSpecial,
        PendingPolicy::Never,
        false,
        true,
    );
    assert_policy(
        InputEvent::NativeMenuBarRefreshRequest {
            generation: neomacs_display_protocol::menu::MenuBarGeneration::ZERO,
            frame_id: neovm_value::display_vocab::FrameId(0),
            pane_key: Some("file".to_string()),
            reply_tx: crossbeam_channel::bounded(1).0,
        },
        FrontendEventClass::LispSpecial,
        PendingPolicy::Never,
        false,
        true,
    );
    assert_policy(
        InputEvent::Focus {
            focused: true,
            emacs_frame_id: 0,
        },
        FrontendEventClass::LispSpecial,
        PendingPolicy::Focus { focused: true },
        false,
        false,
    );
    assert_policy(
        InputEvent::MonitorsChanged { monitors: vec![] },
        FrontendEventClass::LispSpecial,
        PendingPolicy::Filterable("monitors-changed"),
        false,
        true,
    );
    assert_policy(
        InputEvent::SelectWindow {
            window_id: neovm_edit::emacs_core::display_metrics::WindowId(1),
        },
        FrontendEventClass::LispSpecial,
        PendingPolicy::Filterable("select-window"),
        true,
        false,
    );
    assert_policy(
        InputEvent::WindowClose { emacs_frame_id: 0 },
        FrontendEventClass::LispSpecial,
        PendingPolicy::Always,
        true,
        true,
    );
    assert_policy(
        InputEvent::PresentedRegion {
            presentation: 1,
            hit: None,
            x: 22.0,
            y: 12.0,
            target_frame_id: 0,
        },
        FrontendEventClass::Internal,
        PendingPolicy::Never,
        false,
        false,
    );
    assert_policy(
        InputEvent::LayoutInvalidated,
        FrontendEventClass::Internal,
        PendingPolicy::Never,
        false,
        false,
    );
    assert_policy(
        InputEvent::ImageStateChanged {
            event: neomacs_display_protocol::ImageStateEvent::Evicted(
                neomacs_display_protocol::ImageId::new(7),
            ),
        },
        FrontendEventClass::Internal,
        PendingPolicy::Never,
        false,
        false,
    );
    assert_policy(
        InputEvent::PresentationRetired { presentation: 1 },
        FrontendEventClass::Internal,
        PendingPolicy::Never,
        false,
        false,
    );
}

#[test]
fn presentation_retirement_is_internal_scheduler_noise() {
    assert_policy(
        InputEvent::PresentationRetired { presentation: 1 },
        FrontendEventClass::Internal,
        PendingPolicy::Never,
        false,
        false,
    );
}

#[test]
fn presentation_activation_and_discard_are_internal_service_actions() {
    let mut queue = FrontendEventQueue::default();
    queue.push_back(InputEvent::PresentationActivated {
        presentation: 41,
        emacs_frame_id: 0x1_0000_0000,
    });
    queue.push_back(InputEvent::PresentationDiscarded {
        presentation: 42,
        emacs_frame_id: 0x1_0000_0000,
    });

    for event in [
        InputEvent::PresentationActivated {
            presentation: 41,
            emacs_frame_id: 0x1_0000_0000,
        },
        InputEvent::PresentationDiscarded {
            presentation: 42,
            emacs_frame_id: 0x1_0000_0000,
        },
    ] {
        assert_policy(
            event,
            FrontendEventClass::Internal,
            PendingPolicy::Never,
            false,
            false,
        );
    }

    assert_eq!(
        queue.take_leading_internal(),
        Some(InternalFrontendEvent::PresentationActivated {
            presentation: 41,
            emacs_frame_id: 0x1_0000_0000,
        })
    );
    assert_eq!(
        queue.take_leading_internal(),
        Some(InternalFrontendEvent::PresentationDiscarded {
            presentation: 42,
            emacs_frame_id: 0x1_0000_0000,
        })
    );
    assert!(queue.is_empty());
}

#[test]
fn layout_invalidation_is_internal_with_an_explicit_service_action() {
    let mut queue = FrontendEventQueue::default();
    queue.push_back(InputEvent::LayoutInvalidated);

    assert_policy(
        InputEvent::LayoutInvalidated,
        FrontendEventClass::Internal,
        PendingPolicy::Never,
        false,
        false,
    );
    assert_eq!(
        queue.take_leading_internal(),
        Some(InternalFrontendEvent::LayoutInvalidated)
    );
}

#[test]
fn image_state_change_preserves_identity_and_reason_as_internal_input() {
    let mut queue = FrontendEventQueue::default();
    let event = neomacs_display_protocol::ImageStateEvent::Evicted(
        neomacs_display_protocol::ImageId::new(41),
    );
    queue.push_back(InputEvent::ImageStateChanged { event });

    assert_eq!(
        queue.take_leading_internal(),
        Some(InternalFrontendEvent::ImageStateChanged { event })
    );
}

#[test]
fn consecutive_mouse_moves_with_presented_regions_coalesce_to_latest_before_release() {
    use crate::emacs_core::eval::keyboard::Modifiers;
    let mut queue = FrontendEventQueue::default();
    for i in 0..200_u32 {
        let x = 10.0 + i as f32;
        let y = 20.0 + i as f32;
        queue.push_back(InputEvent::PresentedRegion {
            presentation: 7,
            hit: None,
            x,
            y,
            target_frame_id: 42,
        });
        queue.push_back(InputEvent::MouseMove {
            x,
            y,
            modifiers: Modifiers::none(),
            target_frame_id: 42,
        });
    }
    queue.push_back(InputEvent::PresentedRegion {
        presentation: 7,
        hit: None,
        x: 209.0,
        y: 219.0,
        target_frame_id: 42,
    });
    queue.push_back(InputEvent::MouseRelease {
        button: crate::emacs_core::eval::keyboard::MouseButton::Left,
        x: 209.0,
        y: 219.0,
        target_frame_id: 42,
    });

    assert_eq!(
        queue.len(),
        4,
        "200 move pairs + 1 release pair must collapse to [PR(last), Move(last), PR(rel), Rel]"
    );
    assert_eq!(
        queue.take_leading_internal(),
        Some(InternalFrontendEvent::PresentedRegion {
            presentation: 7,
            hit: None,
            x: 209.0,
            y: 219.0,
            target_frame_id: 42,
        })
    );
    assert!(matches!(
        queue.pop_visible_front(),
        Some(InputEvent::MouseMove {
            x,
            y,
            target_frame_id: 42,
            ..
        }) if x == 209.0 && y == 219.0
    ));
    assert_eq!(
        queue.take_leading_internal(),
        Some(InternalFrontendEvent::PresentedRegion {
            presentation: 7,
            hit: None,
            x: 209.0,
            y: 219.0,
            target_frame_id: 42,
        })
    );
    assert!(matches!(
        queue.pop_visible_front(),
        Some(InputEvent::MouseRelease {
            x,
            y,
            target_frame_id: 42,
            ..
        }) if x == 209.0 && y == 219.0
    ));
    assert!(queue.is_empty());
}

#[test]
fn mouse_move_coalescing_respects_non_motion_barriers_and_frame_boundaries() {
    use crate::emacs_core::eval::keyboard::Modifiers;
    let mut queue = FrontendEventQueue::default();
    queue.push_back(InputEvent::MouseMove {
        x: 1.0,
        y: 2.0,
        modifiers: Modifiers::none(),
        target_frame_id: 1,
    });
    queue.push_back(InputEvent::MouseMove {
        x: 3.0,
        y: 4.0,
        modifiers: Modifiers::none(),
        target_frame_id: 1,
    });
    queue.push_back(InputEvent::key_press(
        crate::emacs_core::eval::keyboard::KeyEvent::char('a'),
    ));
    queue.push_back(InputEvent::MouseMove {
        x: 5.0,
        y: 6.0,
        modifiers: Modifiers::none(),
        target_frame_id: 1,
    });
    queue.push_back(InputEvent::MouseMove {
        x: 7.0,
        y: 8.0,
        modifiers: Modifiers::none(),
        target_frame_id: 2,
    });

    assert_eq!(queue.len(), 4);
    assert!(matches!(
        queue.pop_visible_front(),
        Some(InputEvent::MouseMove { x, y, target_frame_id: 1, .. }) if x == 3.0 && y == 4.0
    ));
    assert!(matches!(
        queue.pop_visible_front(),
        Some(InputEvent::KeyPress { .. })
    ));
    assert!(matches!(
        queue.pop_visible_front(),
        Some(InputEvent::MouseMove { x, y, target_frame_id: 1, .. }) if x == 5.0 && y == 6.0
    ));
    assert!(matches!(
        queue.pop_visible_front(),
        Some(InputEvent::MouseMove { x, y, target_frame_id: 2, .. }) if x == 7.0 && y == 8.0
    ));
}

/// GH #840 Wave 2 (W2-2b): `sync_pending_resize_events_in_keyboard_runtime`
/// calls `extract_matching` on every event-point adopt (redisplay pass
/// boundary, input-service boundary, resize wait, frame realization).
/// When no queued event matches (the 99.9% steady state), `extract_matching`
/// must not reallocate or memmove the backing `VecDeque`; when events do match,
/// both extracted and remaining events must preserve exact FIFO order.
#[test]
fn extract_matching_skips_reallocation_when_no_events_match_and_preserves_fifo() {
    use crate::emacs_core::eval::keyboard::KeyEvent;

    let mut queue = FrontendEventQueue::default();
    for ch in ['a', 'b', 'c', 'd', 'e', 'f'] {
        queue.push_back(InputEvent::key_press(KeyEvent::char(ch)));
    }
    let ptr_before = queue.events.as_slices().0.as_ptr();
    let cap_before = queue.events.capacity();

    let extracted = queue.extract_matching(|ev| matches!(ev, InputEvent::Resize { .. }));
    assert!(extracted.is_empty());
    assert_eq!(queue.len(), 6);
    assert_eq!(
        queue.events.as_slices().0.as_ptr(),
        ptr_before,
        "non-matching extract_matching must not reallocate or memmove queued events"
    );
    assert_eq!(queue.events.capacity(), cap_before);

    // Interleave resize events and verify exact FIFO extraction + remaining FIFO order.
    queue.push_back(InputEvent::Resize {
        width: 800,
        height: 600,
        scale_factor: 1.0,
        emacs_frame_id: 1,
    });
    queue.push_back(InputEvent::key_press(KeyEvent::char('g')));
    queue.push_back(InputEvent::Resize {
        width: 1024,
        height: 768,
        scale_factor: 1.0,
        emacs_frame_id: 2,
    });
    let extracted = queue.extract_matching(|ev| matches!(ev, InputEvent::Resize { .. }));
    assert_eq!(extracted.len(), 2);
    assert!(matches!(
        extracted[0],
        InputEvent::Resize {
            width: 800,
            emacs_frame_id: 1,
            ..
        }
    ));
    assert!(matches!(
        extracted[1],
        InputEvent::Resize {
            width: 1024,
            emacs_frame_id: 2,
            ..
        }
    ));
    assert_eq!(queue.len(), 7);
    let remaining_chars: Vec<i64> = std::iter::from_fn(|| queue.pop_visible_front())
        .map(|ev| match ev {
            InputEvent::KeyPress { key, .. } => key.to_emacs_event_value().as_fixnum().unwrap(),
            _ => panic!("unexpected remaining event"),
        })
        .collect();
    assert_eq!(
        remaining_chars,
        ['a', 'b', 'c', 'd', 'e', 'f', 'g']
            .into_iter()
            .map(|c| c as i64)
            .collect::<Vec<_>>()
    );
}

#[test]
fn native_menu_bar_dispatch_table_roots_uninterned_sym_ids_for_gc() {
    use crate::emacs_core::eval::keyboard::NativeMenuBarEventKey;
    use std::collections::BTreeMap;

    let mut eval = crate::emacs_core::Context::new(crate::test_utils::unit_runtime());
    let uninterned = neovm_value::intern::make_uninterned_symbol("menu-bar-gc-ephemeral-key");
    let expected = neovm_value::value::Value::from_sym_id(uninterned);

    let mut entries = BTreeMap::new();
    entries.insert(
        42u32,
        vec![
            NativeMenuBarEventKey::Symbol(uninterned),
            NativeMenuBarEventKey::Fixnum(9),
        ],
    );
    {
        // Entries enter through the producer, as a published deep snapshot's do.
        let table = &mut eval.global_state_mut().native_menu_bar_dispatch;
        let generation = table.next_generation();
        table.publish_deep(generation, neovm_value::display_vocab::FrameId(1), entries);
        // A newer recompute becomes the current table and leaves the deep one
        // displayed (GH #983 N2): the displayed table must still be traced.
        let recompute = table.next_generation();
        table.update(
            recompute,
            neovm_value::display_vocab::FrameId(1),
            None,
            BTreeMap::new(),
        );
        assert_eq!(table.displayed_generation(), Some(generation));
    }

    let mut found = false;
    eval.trace_roots(0, |_| {}, &mut |_| {}, &mut |v| {
        if v.bits() == expected.bits() {
            found = true;
        }
    });
    assert!(
        found,
        "NativeMenuBarDispatchTable SymIds must be rooted by Context::trace_roots"
    );
}
