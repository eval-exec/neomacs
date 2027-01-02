/// A surface point in a presentation composed with nothing in motion.
///
/// The production path builds the same value by mapping through the projection
/// the frame was drawn with; a settled projection maps by identity, so these
/// tests state the point they mean while still going through the real witness.
fn settled_point(
    presentation: neomacs_display_protocol::PresentationId,
    x: f32,
    y: f32,
) -> neomacs_display_protocol::PresentationFramePoint {
    neomacs_display_protocol::InteractionProjection::settled(presentation)
        .map(
            neomacs_display_protocol::GeometryPoint::<
                neomacs_display_protocol::RootSurfaceSpace,
                neomacs_display_protocol::LogicalPixels,
            >::from_px(x, y)
            .expect("a finite surface point"),
        )
        .expect("a settled projection maps every finite point")
}

use crate::emacs_core::eval::data::command_loop::{
    KeyEchoState, KeyboardRuntime, PrefixArg, PresentedInteractions, PresentedMouseArea,
    PresentedMouseObservation, PresentedMouseTarget, ReadKeySequenceState,
};
use crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID;
use crate::emacs_core::eval::*;
use crate::emacs_core::keyboard::{self, CommandLoopHost, builtin_input_pending_p};
use crate::emacs_core::load_boot::create_bootstrap_evaluator_cached;
use crate::host_input::HostInputPublisher;
use crate::keyboard::*;
use crate::window::{DisplayFrameExt, DisplayFrameManagerExt};
use neomacs_display_protocol::WheelTravel;
use neomacs_display_protocol::frame_time::observe_platform_now;
use neovm_value::system_vocab::input::TtyInputDecoding;
use neovm_value::value::Value;

/// Prefix help preserves shift translation established by an earlier event.
#[test]
fn prefix_help_key_reader_finalizes_shifted_prefix() {
    let mut eval = crate::test_utils::runtime_startup_context();
    let result = eval
        .eval_str(
            r#"(let ((overriding-terminal-local-map (make-sparse-keymap))
                                      (translate-upper-case-key-bindings t)
                                      (unread-command-events '(S-f5 8)))
        (define-key overriding-terminal-local-map [f5] (make-sparse-keymap))
        (list (append (read-key-sequence nil) nil) this-command-keys-shift-translated))"#,
        )
        .unwrap();
    assert_eq!(crate::emacs_core::print_value(&result), "((f5 8) t)");
}

/// Reading prefix help returns its full sequence and defers command execution.
#[test]
fn prefix_help_key_reader_preserves_events_without_running_the_command() {
    let mut eval = crate::test_utils::runtime_startup_context();
    let result = eval
        .eval_str(
            r#"(progn
      (defvar issue576-help-ran nil)
      (defun issue576-help () (interactive) (setq issue576-help-ran t))
      (let ((overriding-terminal-local-map (make-sparse-keymap))
            (prefix-help-command 'issue576-help)
            (help-char 8)
            (unread-command-events '(3 8)))
        (define-key overriding-terminal-local-map [3] (make-sparse-keymap))
        (list (append (read-key-sequence nil) nil) issue576-help-ran)))"#,
        )
        .unwrap();
    assert_eq!(crate::emacs_core::print_value(&result), "((3 8) nil)");
}

#[test]
fn gc_preserves_parked_keyboard_prompt_interval_plists() {
    let mut ctx = crate::test_utils::new_context();
    let prompt = ctx
        .eval_str("(propertize \"Key: \" 'face '(prompt-face))")
        .unwrap()
        .as_lisp_string()
        .unwrap()
        .clone();
    let mut plists = Vec::new();
    prompt.intervals().for_each_root(|root| plists.push(root));
    assert!(!plists.is_empty());
    let original_terminal = ctx.command_loop().keyboard.active_terminal_id();
    neovm_eval::test_support::authority::set_key_echo_state_for_test(
        &mut ctx,
        KeyEchoState::immediate(Some(prompt.clone()), prompt),
    );
    ctx.command_loop_mut()
        .keyboard
        .select_terminal(original_terminal + 1);
    for _ in 0..3 {
        ctx.gc_collect_exact();
        for &plist in &plists {
            assert!(
                ctx.tagged_heap().owns_heap_value_for_test(plist),
                "parked keyboard retained a reclaimed prompt interval plist"
            );
        }
    }
    ctx.command_loop_mut()
        .keyboard
        .select_terminal(original_terminal);
    let key_echo = ctx.command_loop().keyboard.kboard.key_echo_state_copied();
    let KeyEchoState::Immediate(echo) = key_echo else {
        panic!("restoring the keyboard lost its prompt");
    };
    let Some(prompt) = echo.prompt else {
        panic!("restoring the keyboard lost its prompt");
    };
    let face = prompt
        .intervals()
        .get_property_at_char_pos(neovm_edit::buffer::CharPos0::ZERO, Value::symbol("face"))
        .unwrap();
    assert_eq!(
        crate::emacs_core::print::print_value(&face),
        "(prompt-face)"
    );
}

#[test]
fn discrete_scroll_preserves_horizontal_direction_and_multiple_steps() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("wheel-steps");
    let frame = eval
        .frame_manager_mut()
        .create_frame("wheel-steps", 800, 600, buffer);
    let event = eval
        .handle_read_char_input_event(
            InputEvent::MouseScroll {
                delta_x: -3.0,
                delta_y: 0.0,
                travel: None,
                x: 30.0,
                y: 40.0,
                modifiers: Modifiers::default(),
                target_frame_id: frame.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .unwrap();
    let parts = neovm_value::value::list_to_vec(&event).unwrap();
    assert_eq!(parts[0].as_bare_symbol_name(), Some("wheel-right"));
    assert_eq!(parts[3].as_fixnum(), Some(3));
    assert_eq!(
        parts.len(),
        4,
        "discrete wheel event must not pretend to carry pixels"
    );
}

/// Each row was read from GNU Emacs 31.1 on macOS with 7x14 characters.
#[test]
fn ns_wheel_click_reports_its_distance_in_pixels() {
    neovm_eval::test_support::authority::with_platform_surface_for_test("ns", &mut || {
        let mut eval = crate::test_utils::new_context();
        let buffer = eval.buffer_manager_mut().create_buffer("wheel-pixels");
        let id = eval
            .frame_manager_mut()
            .create_frame("wheel-pixels", 800, 600, buffer);
        let frame = eval.frame_manager_mut().get_mut(id).unwrap();
        (frame.char_width, frame.char_height) = (7.0, 14.0);
        let mut click = |setup: &str, (columns, lines): (f64, f64)| {
            eval.eval_str(setup).unwrap();
            let event = eval
                .handle_read_char_input_event(
                    InputEvent::MouseScroll {
                        delta_x: columns as f32,
                        delta_y: lines as f32,
                        travel: Some(WheelTravel { columns, lines }),
                        x: 30.0,
                        y: 40.0,
                        modifiers: Modifiers::default(),
                        target_frame_id: id.0,
                        time: observe_platform_now(),
                    },
                    TtyInputDecoding::KeyboardCodingSystem,
                )
                .unwrap()
                .expect("a wheel click is an event");
            neovm_value::value::list_to_vec(&event)
                .unwrap()
                .get(4)
                .map(crate::emacs_core::print_value)
        };
        for (travel, whole, half) in [
            ((0.0, 0.1), "(0.0 . 1.0)", "(0.0 . 0.0)"),
            ((0.0, -0.1), "(0.0 . -1.0)", "(0.0 . 0.0)"),
            ((0.0, 3.4), "(0.0 . 47.0)", "(0.0 . 23.0)"),
            ((0.0, -7.0), "(0.0 . -98.0)", "(0.0 . -49.0)"),
            ((0.1, 0.0), "(0.0 . 0.0)", "(0.0 . 0.0)"),
            ((-2.5, 0.0), "(-17.0 . 0.0)", "(-8.0 . 0.0)"),
            ((5.0, 1.0), "(35.0 . 14.0)", "(17.0 . 7.0)"),
        ] {
            assert_eq!(
                click("(setq ns-scroll-event-delta-factor 1.0)", travel).as_deref(),
                Some(whole),
                "{travel:?}"
            );
            assert_eq!(
                click("(setq ns-scroll-event-delta-factor 0.5)", travel).as_deref(),
                Some(half),
                "{travel:?}, halved"
            );
        }
        // `pixel-scroll-precision-mode', which is on by default, scrolls by
        // these pixels. Without them one slow click still scrolls one line.
        assert_eq!(
            click("(setq mwheel-coalesce-scroll-events nil)", (0.0, 0.1)),
            None
        );
    });
}

#[test]
fn invalid_or_empty_wheel_motion_does_not_dispatch_a_command() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("wheel-invalid");
    let frame = eval
        .frame_manager_mut()
        .create_frame("wheel-invalid", 800, 600, buffer);
    for (x, y) in [(0.0, 0.0), (f32::NAN, 1.0), (0.0, f32::INFINITY)] {
        let event = eval
            .handle_read_char_input_event(
                InputEvent::MouseScroll {
                    delta_x: x,
                    delta_y: y,
                    travel: None,
                    x: 30.0,
                    y: 40.0,
                    modifiers: Modifiers::default(),
                    target_frame_id: frame.0,
                    time: observe_platform_now(),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap();
        assert!(event.is_none());
    }
}

#[test]
fn precise_scroll_is_a_lisp_wheel_command_with_pixel_payload() {
    // GNU's macOS port counts the lines here; see
    // `ns_touchpad_events_count_their_lines_without_coalescing`.
    neovm_eval::test_support::authority::with_platform_surface_for_test("x11", &mut || {
        let mut eval = crate::test_utils::new_context();
        let buffer = eval.buffer_manager_mut().create_buffer("precise-wheel");
        let frame = eval
            .frame_manager_mut()
            .create_frame("precise-wheel", 800, 600, buffer);
        // With `mwheel-coalesce-scroll-events' nil (as under
        // `pixel-scroll-precision-mode'), sub-line deltas emit immediately with
        // `line-count' nil and the raw pixel delta payload.
        eval.eval_str("(setq mwheel-coalesce-scroll-events nil)")
            .unwrap();
        let event = eval
            .handle_read_char_input_event(
                InputEvent::PixelScroll {
                    delta_x: 1.5,
                    delta_y: -4.25,
                    x: 30.0,
                    y: 40.0,
                    modifiers: Modifiers::default(),
                    target_frame_id: frame.0,
                    time: observe_platform_now(),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
            .expect("precise scrolling must reach key binding dispatch");
        let parts = neovm_value::value::list_to_vec(&event).unwrap();
        assert_eq!(parts.len(), 5, "GNU wheel event with pixel delta payload");
        assert_eq!(parts[0].as_bare_symbol_name(), Some("wheel-down"));
        assert_eq!(parts[2].as_fixnum(), Some(1));
        assert!(
            parts[3].is_nil(),
            "uncoalesced pixel scroll sets line-count nil"
        );
        assert_eq!(parts[4].cons_car().as_float(), Some(1.5));
        assert_eq!(parts[4].cons_cdr().as_float(), Some(-4.25));
    });
}

#[test]
fn pinch_event_builds_gnu_list_with_event_kind_and_basic_type() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("pinch-test");
    let frame = eval
        .frame_manager_mut()
        .create_frame("pinch-test", 800, 600, buffer);
    let event = eval
        .handle_read_char_input_event(
            InputEvent::Pinch {
                dx: 0.0,
                dy: 0.0,
                scale: 1.25,
                angle: 0.0,
                x: 30.0,
                y: 40.0,
                modifiers: Modifiers::default(),
                target_frame_id: frame.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .expect("pinch event must reach key binding dispatch");
    let parts = neovm_value::value::list_to_vec(&event).unwrap();
    assert_eq!(
        parts.len(),
        6,
        "GNU pinch event: (pinch POSITION DX DY SCALE ANGLE)"
    );
    assert_eq!(parts[0].as_bare_symbol_name(), Some("pinch"));
    assert_eq!(parts[2].as_float(), Some(0.0));
    assert_eq!(parts[3].as_float(), Some(0.0));
    assert_eq!(parts[4].as_float(), Some(1.25));
    assert_eq!(parts[5].as_float(), Some(0.0));

    // Position must be a valid posn list whose first element is the window,
    // matching `(posn-window (nth 1 event))` in `text-scale-pinch`.
    let posn = neovm_value::value::list_to_vec(&parts[1]).unwrap();
    assert!(posn.len() >= 4);
    assert!(posn[0].as_window_id().is_some());

    // GNU `modify_event_symbol` sets `event-kind` = `pinch` and
    // `event-symbol-elements` = `(pinch)` so `(event-basic-type event)` is `pinch`.
    assert_eq!(
        eval.eval_str("(get 'pinch 'event-kind)").unwrap(),
        Value::symbol("pinch")
    );
    assert_eq!(
        eval.eval_str("(car (get 'pinch 'event-symbol-elements))")
            .unwrap(),
        Value::symbol("pinch")
    );

    // Modified pinch event: `C-S-pinch` keeps `event-kind` = `pinch` and
    // `event-symbol-elements` starting with `pinch`.
    let modified = eval
        .handle_read_char_input_event(
            InputEvent::Pinch {
                dx: 0.01,
                dy: 0.0,
                scale: 1.5,
                angle: 0.0,
                x: 30.0,
                y: 40.0,
                modifiers: Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Modifiers::default()
                },
                target_frame_id: frame.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .expect("modified pinch event must reach key binding dispatch");
    let mod_parts = neovm_value::value::list_to_vec(&modified).unwrap();
    let mod_head = mod_parts[0].as_bare_symbol_name().unwrap();
    assert_eq!(mod_head, "C-S-pinch");
    assert_eq!(
        eval.eval_str("(get 'C-S-pinch 'event-kind)").unwrap(),
        Value::symbol("pinch")
    );
    assert_eq!(
        eval.eval_str("(car (get 'C-S-pinch 'event-symbol-elements))")
            .unwrap(),
        Value::symbol("pinch")
    );

    // Non-positive or non-finite scale is ignored.
    for bad_scale in [0.0, -0.5, f64::NAN, f64::INFINITY] {
        let dropped = eval
            .handle_read_char_input_event(
                InputEvent::Pinch {
                    dx: 0.0,
                    dy: 0.0,
                    scale: bad_scale,
                    angle: 0.0,
                    x: 30.0,
                    y: 40.0,
                    modifiers: Modifiers::default(),
                    target_frame_id: frame.0,
                    time: observe_platform_now(),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap();
        assert!(dropped.is_none(), "bad scale {bad_scale:?} must be dropped");
    }
}

#[test]
fn touch_end_event_builds_gnu_list_matching_keyboard_c() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("touch-end-test");
    let frame = eval
        .frame_manager_mut()
        .create_frame("touch-end-test", 800, 600, buffer);
    let event = eval
        .handle_read_char_input_event(
            InputEvent::TouchEnd {
                x: 24.0,
                y: 36.0,
                target_frame_id: frame.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .expect("touch-end event must reach key binding dispatch");
    let parts = neovm_value::value::list_to_vec(&event).unwrap();
    assert_eq!(parts.len(), 2, "GNU TOUCH_END_EVENT: (touch-end POSITION)");
    assert_eq!(parts[0].as_bare_symbol_name(), Some("touch-end"));

    let posn = neovm_value::value::list_to_vec(&parts[1]).unwrap();
    assert!(posn.len() >= 4);
    assert!(posn[0].as_window_id().is_some());

    // GNU keyboard.c:6878 returns `(touch-end POSITION)` with `event-kind` nil.
    assert_eq!(
        eval.eval_str("(get 'touch-end 'event-kind)").unwrap(),
        Value::NIL
    );

    // GNU keyboard.c:6872-6873: touch-end queued for a deleted frame is dropped.
    assert!(
        eval.handle_read_char_input_event(
            InputEvent::TouchEnd {
                x: 24.0,
                y: 36.0,
                target_frame_id: frame.0 + 9999,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .is_none(),
        "touch-end for a deleted frame must be consumed without emitting a Lisp event"
    );
}

#[test]
fn pinch_event_uses_canonical_modifier_prefixes() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("pinch-mods-test");
    let frame = eval
        .frame_manager_mut()
        .create_frame("pinch-mods-test", 800, 600, buffer);

    let cases = [
        (
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            "A-pinch",
            "(pinch alt)",
        ),
        (
            Modifiers {
                shift: true,
                hyper: true,
                ..Modifiers::default()
            },
            "H-S-pinch",
            "(pinch shift hyper)",
        ),
        (
            Modifiers {
                ctrl: true,
                meta: true,
                shift: true,
                super_: true,
                hyper: true,
                alt: true,
            },
            "A-C-H-M-S-s-pinch",
            "(pinch meta control shift hyper super alt)",
        ),
    ];

    for (modifiers, expected_head, expected_elements) in cases {
        let event = eval
            .handle_read_char_input_event(
                InputEvent::Pinch {
                    dx: 0.01,
                    dy: -0.02,
                    scale: 1.5,
                    angle: 0.25,
                    x: 30.0,
                    y: 40.0,
                    modifiers,
                    target_frame_id: frame.0,
                    time: observe_platform_now(),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
            .expect("modified pinch event must reach key binding dispatch");
        let parts = neovm_value::value::list_to_vec(&event).unwrap();
        let head = parts[0].as_bare_symbol_name().unwrap();
        assert_eq!(head, expected_head);
        assert_eq!(
            eval.eval_str(&format!("(get '{expected_head} 'event-kind)"))
                .unwrap(),
            Value::symbol("pinch")
        );
        assert_eq!(
            eval.eval_str(&format!(
                "(equal (get '{expected_head} 'event-symbol-elements) '{expected_elements})"
            ))
            .unwrap(),
            Value::T
        );
    }
}

#[test]
fn mouse_wheel_and_pixel_scroll_events_use_canonical_modifier_prefixes() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("mouse-mods-test");
    let frame = eval
        .frame_manager_mut()
        .create_frame("mouse-mods-test", 800, 600, buffer);

    let all_mods = Modifiers {
        ctrl: true,
        meta: true,
        shift: true,
        super_: true,
        hyper: true,
        alt: true,
    };
    let hyper_meta = Modifiers {
        hyper: true,
        meta: true,
        ..Modifiers::default()
    };
    let alt_only = Modifiers {
        alt: true,
        ..Modifiers::default()
    };

    let cases = [
        (alt_only, "A-"),
        (hyper_meta, "H-M-"),
        (all_mods, "A-C-H-M-S-s-"),
    ];

    for (idx, (modifiers, expected_prefix)) in cases.into_iter().enumerate() {
        let x = 20.0 + (idx as f32) * 50.0;
        let mut formatted = String::new();
        Context::append_modifier_prefix(&modifiers, &mut formatted);
        assert_eq!(formatted, expected_prefix);

        let press = eval
            .handle_read_char_input_event(
                InputEvent::MousePress {
                    button: MouseButton::Left,
                    x,
                    y: 30.0,
                    modifiers,
                    target_frame_id: frame.0,
                    time: observe_platform_now(),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
            .expect("modified mouse press must reach key binding dispatch");
        let press_parts = neovm_value::value::list_to_vec(&press).unwrap();
        let expected_press = format!("{expected_prefix}down-mouse-1");
        assert_eq!(
            press_parts[0].as_bare_symbol_name(),
            Some(expected_press.as_str())
        );
        assert_eq!(
            eval.eval_str(&format!("(get '{expected_press} 'event-kind)"))
                .unwrap(),
            Value::symbol("mouse-click")
        );

        let wheel = eval
            .handle_read_char_input_event(
                InputEvent::MouseScroll {
                    delta_x: 0.0,
                    delta_y: 1.0,
                    travel: None,
                    x: 20.0,
                    y: 30.0,
                    modifiers,
                    target_frame_id: frame.0,
                    time: observe_platform_now(),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
            .expect("modified mouse wheel must reach key binding dispatch");
        let wheel_parts = neovm_value::value::list_to_vec(&wheel).unwrap();
        let expected_wheel = format!("{expected_prefix}wheel-up");
        assert_eq!(
            wheel_parts[0].as_bare_symbol_name(),
            Some(expected_wheel.as_str())
        );
        assert_eq!(
            eval.eval_str(&format!("(get '{expected_wheel} 'event-kind)"))
                .unwrap(),
            Value::symbol("mouse-click")
        );

        let pixel = eval
            .handle_read_char_input_event(
                InputEvent::PixelScroll {
                    delta_x: 0.0,
                    delta_y: -20.0,
                    x: 20.0,
                    y: 30.0,
                    modifiers,
                    target_frame_id: frame.0,
                    time: observe_platform_now(),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
            .expect("modified pixel scroll must reach key binding dispatch");
        let pixel_parts = neovm_value::value::list_to_vec(&pixel).unwrap();
        let expected_pixel = format!("{expected_prefix}wheel-down");
        assert_eq!(
            pixel_parts[0].as_bare_symbol_name(),
            Some(expected_pixel.as_str())
        );
        assert_eq!(
            eval.eval_str(&format!("(get '{expected_pixel} 'event-kind)"))
                .unwrap(),
            Value::symbol("mouse-click")
        );
    }
}

#[test]
fn help_prefix_echo_faces_semantic_key_bindings() {
    let mut eval = crate::test_utils::new_context();
    eval.assign("help-char", Value::fixnum(8));
    eval.assign("help-event-list", Value::list(vec![Value::symbol("help")]));

    eval.set_read_command_keys(vec![Value::fixnum(8)]);
    eval.start_key_echo(None).expect("help prefix echo");
    let echo = eval.current_message().clone().expect("an echo");
    let text = echo.as_utf8_str().expect("UTF-8 help prefix echo");
    assert_eq!(text, "C-h (Type ? for further options, C-q for quick help)");

    let face = Value::symbol("face");
    let help_key_binding = Value::symbol("help-key-binding");
    let question_mark = text.find('?').expect("further-options binding");
    let quick_help = text.find("C-q").expect("quick-help binding");
    for pos in [question_mark, quick_help, quick_help + 1, quick_help + 2] {
        assert_eq!(
            echo.intervals()
                .get_property_at_char_pos(neovm_edit::buffer::CharPos0::new(pos), face),
            Some(help_key_binding),
            "semantic key binding at {pos} must use GNU's help-key-binding face"
        );
    }
    for pos in [
        question_mark - 1,
        question_mark + 1,
        quick_help - 1,
        quick_help + 3,
    ] {
        assert_eq!(
            echo.intervals()
                .get_property_at_char_pos(neovm_edit::buffer::CharPos0::new(pos), face),
            None,
            "plain help prose at {pos} must remain unstyled"
        );
    }
}

/// GNU `echo_dash` ends the echo with a dash and the help hint, and the next
/// key's `echo_update` drops both. `C-q 1 0 1 RET` therefore does not keep
/// `- (<f1> for help)`.
#[test]
fn pending_key_echo_drops_the_dash_when_the_next_key_arrives() {
    let mut eval = crate::test_utils::new_context();
    eval.assign("echo-keystrokes-help", Value::T);
    eval.eval_str(
        "(fset 'help--append-keystrokes-help (lambda (str) (concat str \" (C-h for help)\")))",
    )
    .expect("a hint");
    let shown = |eval: &crate::emacs_core::eval::Context| {
        let text = eval.current_message().as_ref().expect("an echo");
        text.as_utf8_str().expect("UTF-8 echo").to_owned()
    };
    let (control_q, one, two) = (Value::fixnum(17), Value::fixnum(49), Value::fixnum(50));

    eval.set_read_command_keys(vec![control_q, one]);
    eval.start_key_echo(None).expect("echo_now");
    assert_eq!(shown(&eval), "C-q 1- (C-h for help)");
    eval.dash_key_echo().expect("echo_dash");
    assert_eq!(shown(&eval), "C-q 1- (C-h for help)", "one dash is enough");

    eval.set_read_command_keys(vec![control_q, one, two]);
    eval.update_key_echo().expect("echo_update");
    assert_eq!(shown(&eval), "C-q 1 2");
}

/// GNU `echo_update` starts with `internal-echo-keystrokes-prefix`, and
/// `command_loop_1` keeps the echo while that returns a string.
#[test]
fn a_prefix_argument_stays_in_the_echo_after_its_command() {
    let mut eval = crate::test_utils::new_context();
    eval.assign("echo-keystrokes-help", Value::NIL);
    eval.eval_str(
        "(progn (setq echo-prefix \"C-u\") (fset 'internal-echo-keystrokes-prefix (lambda () echo-prefix)))",
    )
    .expect("a prefix command");
    let shown = |eval: &crate::emacs_core::eval::Context| {
        eval.current_message()
            .as_ref()
            .map(|text| text.as_utf8_str().expect("UTF-8 echo").to_owned())
    };

    eval.start_key_echo(None).expect("echo_now");
    assert_eq!(shown(&eval).as_deref(), Some("C-u-"));
    eval.set_read_command_keys(vec![Value::fixnum(24), Value::symbol("f1")]);
    eval.update_key_echo().expect("echo_update");
    assert_eq!(shown(&eval).as_deref(), Some("C-u C-x f1"));

    eval.restart_command_keys();
    eval.finish_command_key_echo().expect("end of a command");
    assert_eq!(shown(&eval).as_deref(), Some("C-u-"));

    // Without a prefix the text stays, and the next key does not extend it.
    eval.eval_str("(setq echo-prefix nil)").expect("no prefix");
    eval.finish_command_key_echo().expect("end of a command");
    eval.set_read_command_keys(vec![Value::fixnum(97)]);
    eval.update_key_echo().expect("echo_update");
    assert_eq!(shown(&eval).as_deref(), Some("C-u-"));
}

/// GNU `message3` cancels echoing, also without text and when
/// `inhibit-message` hides it: the next key does not extend the old echo.
#[test]
fn every_message_ends_the_key_echo() {
    for message in [
        "(message nil)",
        "(message \"\")",
        "(message \"text\")",
        "(let ((inhibit-message t)) (message \"hidden\"))",
        "(let ((inhibit-message t)) (message nil))",
    ] {
        let mut eval = crate::test_utils::new_context();
        eval.assign("echo-keystrokes-help", Value::NIL);
        eval.set_read_command_keys(vec![Value::fixnum(24)]);
        eval.start_key_echo(None).expect("echo_now");
        eval.update_key_echo().expect("echo_update");
        let echo = |eval: &crate::emacs_core::eval::Context| eval.current_message().clone();
        assert_eq!(echo(&eval).expect("an echo").as_utf8_str(), Some("C-x"));

        eval.eval_str(message).expect("a message");
        let after_message = echo(&eval);
        eval.set_read_command_keys(vec![Value::fixnum(24), Value::fixnum(56)]);
        eval.update_key_echo().expect("echo_update");
        assert_eq!(echo(&eval), after_message, "{message}");
    }
}

#[test]
fn presented_interactions_retain_exact_posn_string_until_retirement() {
    crate::test_utils::init_test_tracing();
    let mut interactions = PresentedInteractions::default();
    let presentation = interactions.begin();
    let caption = Value::string("tab");
    let posn_string = Value::cons(caption, Value::fixnum(0));
    let interaction = interactions.register_mouse_target(
        presentation,
        PresentedMouseTarget {
            area: PresentedMouseArea::TabBar,
            posn_string,
        },
    );

    assert_eq!(
        interactions.resolve(presentation, interaction),
        Some(PresentedMouseTarget {
            area: PresentedMouseArea::TabBar,
            posn_string,
        })
    );

    let mut roots = Vec::new();
    neovm_value::gc_trace::GcTrace::trace_roots(&interactions, &mut roots);
    assert!(roots.contains(&posn_string));

    interactions.retire(presentation);
    assert_eq!(interactions.resolve(presentation, interaction), None);
}

#[test]
fn presented_pointer_preserves_phase_and_installs_snapshot_posn_string() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("presented-pointer");
    let frame = eval
        .frame_manager_mut()
        .create_frame("presented-pointer", 200, 100, buffer);
    let presentation = eval.begin_interaction_presentation();
    let posn_string = Value::cons(Value::string("tab"), Value::fixnum(0));
    let interaction = eval.register_presented_mouse_target(
        presentation,
        PresentedMouseTarget {
            area: PresentedMouseArea::TabBar,
            posn_string,
        },
    );

    let press = eval
        .handle_read_char_input_event(
            InputEvent::PresentedPointer {
                presentation,
                interaction,
                pressed: true,
                button: 1,
                x: 24.0,
                y: 8.0,
                emacs_frame_id: frame.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("press conversion")
        .expect("press event");
    let release = eval
        .handle_read_char_input_event(
            InputEvent::PresentedPointer {
                presentation,
                interaction,
                pressed: false,
                button: 1,
                x: 24.0,
                y: 8.0,
                emacs_frame_id: frame.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("release conversion")
        .expect("release event");

    let press_parts = neovm_value::value::list_to_vec(&press).expect("press list");
    let release_parts = neovm_value::value::list_to_vec(&release).expect("release list");
    assert_eq!(press_parts[0].as_bare_symbol_name(), Some("down-mouse-1"));
    assert_eq!(release_parts[0].as_bare_symbol_name(), Some("mouse-1"));
    for event in [press, release] {
        let parts = neovm_value::value::list_to_vec(&event).expect("mouse event");
        let position = neovm_value::value::list_to_vec(&parts[1]).expect("position");
        assert_eq!(position[1].as_bare_symbol_name(), Some("tab-bar"));
        assert_eq!(position[4], posn_string);
    }
}

#[test]
fn presented_tab_line_hit_joins_renderer_string_index_with_rooted_lisp_value() {
    use crate::window::{
        PresentedWindowChromeArea, PresentedWindowChromeString, PresentedWindowRegions,
        WindowDisplaySnapshot,
    };
    use neomacs_display_protocol::{
        DisplayWindowId, FrameRect, GlyphStringId, PresentationId, PresentedHitIndex,
        PresentedHitQuery, PresentedHitRegion, PresentedRegionKind, PresentedStringPosition, Rect,
    };

    let mut eval = crate::test_utils::new_context();
    let buffer = eval
        .buffer_manager_mut()
        .create_buffer("presented-tab-line-hit");
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("presented-tab-line-hit", 200, 100, buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let presentation = crate::window::geometry::PresentationId::new(7);
    let protocol_presentation = PresentationId::new(7);
    let string_id = GlyphStringId::new(1);
    let text = Value::string("first second");
    // SAFETY: `text` was just allocated through this evaluator's installed
    // heap, with no intervening collection. The evaluator stays alive while
    // the snapshot is used and its collector traces shared roots.
    let shared_text = unsafe { eval.share_value(text) };
    let tab_bounds = FrameRect::new(0.0, 0.0, 200.0, 16.0).unwrap();
    let char_bounds = FrameRect::new(40.0, 0.0, 8.0, 16.0).unwrap();
    let hit_index = PresentedHitIndex::from_parts_with_strings(
        protocol_presentation,
        vec![PresentedHitRegion::new(
            Some(DisplayWindowId::new(window_id.0 as i64)),
            PresentedRegionKind::TabLine,
            tab_bounds,
            20,
        )],
        Vec::new(),
        vec![PresentedStringPosition::new(
            DisplayWindowId::new(window_id.0 as i64),
            PresentedWindowChromeArea::TabLine,
            char_bounds,
            string_id,
            6,
        )],
    )
    .unwrap();
    let hit = hit_index
        .resolve(PresentedHitQuery::new(settled_point(
            protocol_presentation,
            44.0,
            8.0,
        )))
        .unwrap()
        .unwrap();
    let regions = PresentedWindowRegions {
        outer: Rect::new(0.0, 0.0, 200.0, 100.0),
        text_body: Rect::new(0.0, 16.0, 200.0, 84.0),
        tab_line: Some(Rect::new(0.0, 0.0, 200.0, 16.0)),
        ..Default::default()
    };
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        neovm_display::test_support::authority::prepare_and_activate_display_presentation_for_test(
            frame,
            presentation,
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                regions,
                regions_materialized: true,
                tab_line_height: 16,
                chrome_strings: vec![PresentedWindowChromeString::new(
                    PresentedWindowChromeArea::TabLine,
                    string_id,
                    shared_text.clone(),
                )]
                .into(),
                ..Default::default()
            }],
        )
        .unwrap();
    }
    eval.command_loop_mut()
        .keyboard
        .kboard
        .presented_mouse_observation = Some(PresentedMouseObservation {
        presentation: 7,
        hit: Some(hit),
        x: 44.0,
        y: 8.0,
        frame_id: frame_id.0,
    });

    let position = crate::emacs_core::Context::make_mouse_position(
        44.0,
        8.0,
        frame_id.0,
        observe_platform_now(),
        &eval,
    );
    let parts = neovm_value::value::list_to_vec(&position).expect("position");
    assert_eq!(parts[0], Value::make_window(window_id.0));
    assert_eq!(parts[1].as_bare_symbol_name(), Some("tab-line"));
    assert_eq!(parts[4], Value::cons(text, Value::fixnum(6)));
}

#[test]
fn presented_fringe_and_margin_mouse_position_reports_window_x_and_text_area_y() {
    use crate::window::WindowDisplaySnapshot;
    use neomacs_display_protocol::frame_glyphs::PresentedWindowRegions;
    use neomacs_display_protocol::{
        DisplayWindowId, FrameRect, PresentationId, PresentedHitIndex, PresentedHitQuery,
        PresentedHitRegion, PresentedRegionKind, Rect,
    };

    let mut eval = crate::test_utils::new_context();
    let buffer = eval
        .buffer_manager_mut()
        .create_buffer("presented-fringe-margin-posn");
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("presented-fringe-margin-posn", 400, 300, buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let presentation = crate::window::geometry::PresentationId::new(19);
    let protocol_presentation = PresentationId::new(19);
    // Window outer at (100, 50, 300, 200), top chrome 34px (tab 16 + header 18),
    // left margin 10px, left fringe 10px -> text_body origin (120, 84).
    let regions = PresentedWindowRegions {
        outer: Rect::new(100.0, 50.0, 300.0, 200.0),
        text_body: Rect::new(120.0, 84.0, 280.0, 146.0),
        tab_line: Some(Rect::new(100.0, 50.0, 300.0, 16.0)),
        header_line: Some(Rect::new(100.0, 66.0, 300.0, 18.0)),
        left_margin: Some(Rect::new(100.0, 84.0, 10.0, 146.0)),
        left_fringe: Some(Rect::new(110.0, 84.0, 10.0, 146.0)),
        mode_line: Some(Rect::new(100.0, 230.0, 300.0, 20.0)),
        ..Default::default()
    };
    let wid = Some(DisplayWindowId::new(window_id.0 as i64));
    let hit_index = PresentedHitIndex::from_parts(
        protocol_presentation,
        vec![
            PresentedHitRegion::new(
                wid,
                PresentedRegionKind::LeftMargin,
                FrameRect::new(100.0, 84.0, 10.0, 146.0).unwrap(),
                10,
            ),
            PresentedHitRegion::new(
                wid,
                PresentedRegionKind::LeftFringe,
                FrameRect::new(110.0, 84.0, 10.0, 146.0).unwrap(),
                10,
            ),
            PresentedHitRegion::new(
                wid,
                PresentedRegionKind::TextBody,
                FrameRect::new(120.0, 84.0, 280.0, 146.0).unwrap(),
                10,
            ),
            PresentedHitRegion::new(
                wid,
                PresentedRegionKind::ModeLine,
                FrameRect::new(100.0, 230.0, 300.0, 20.0).unwrap(),
                10,
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        neovm_display::test_support::authority::prepare_and_activate_display_presentation_for_test(
            frame,
            presentation,
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                regions,
                regions_materialized: true,
                text_area_left_offset: 20,
                tab_line_height: 16,
                header_line_height: 18,
                mode_line_height: 20,
                ..Default::default()
            }],
        )
        .unwrap();
    }

    let query = |eval: &mut crate::emacs_core::Context, x: f32, y: f32| {
        let hit = hit_index
            .resolve(PresentedHitQuery::new(settled_point(
                protocol_presentation,
                x,
                y,
            )))
            .unwrap()
            .unwrap();
        eval.command_loop_mut()
            .keyboard
            .kboard
            .presented_mouse_observation = Some(PresentedMouseObservation {
            presentation: 19,
            hit: Some(hit),
            x,
            y,
            frame_id: frame_id.0,
        });
        let posn = crate::emacs_core::Context::make_mouse_position(
            x,
            y,
            frame_id.0,
            observe_platform_now(),
            eval,
        );
        let parts = neovm_value::value::list_to_vec(&posn).expect("posn");
        let xy = (
            parts[2].cons_car().as_fixnum().unwrap(),
            parts[2].cons_cdr().as_fixnum().unwrap(),
        );
        (parts[1].as_bare_symbol_name(), xy)
    };

    // GNU make_lispy_position (src/keyboard.c:5918-5959): margins and fringes
    // report X from outer left (100) and Y from text body top (84).
    assert_eq!(
        query(&mut eval, 105.0, 120.0),
        (Some("left-margin"), (5, 36))
    );
    assert_eq!(
        query(&mut eval, 112.0, 120.0),
        (Some("left-fringe"), (12, 36))
    );
    // Text body reports both from text body origin (120, 84).
    assert_eq!(query(&mut eval, 150.0, 120.0), (None, (30, 36)));
    // Mode line reports both from window outer origin (100, 50).
    assert_eq!(
        query(&mut eval, 150.0, 240.0),
        (Some("mode-line"), (50, 190))
    );
}

#[test]
fn presented_region_drives_exact_gnu_mouse_position_and_rejects_stale_observation() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("presented-region");
    eval.buffer_manager_mut().set_current(buffer);
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert("abcdefg");
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(7),
        Value::fixnum(8),
        Value::symbol("help-echo"),
        Value::string("semantic tip"),
        Value::NIL,
    )
    .unwrap();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("presented-region", 200, 100, buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        neovm_display::test_support::authority::prepare_and_activate_display_presentation_for_test(
            frame,
            crate::window::geometry::PresentationId::new(1),
            vec![crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                regions: crate::window::PresentedWindowRegions {
                    outer: neomacs_display_protocol::types::Rect::new(10.0, 5.0, 180.0, 90.0),
                    text_body: neomacs_display_protocol::types::Rect::new(20.0, 10.0, 160.0, 70.0),
                    mode_line: Some(neomacs_display_protocol::types::Rect::new(
                        10.0, 80.0, 180.0, 15.0,
                    )),
                    ..Default::default()
                },
                regions_materialized: true,
                points: vec![crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    // Poison the legacy coordinate lookup; the transported
                    // renderer hit below owns position 7.
                    buffer_pos: neovm_edit::buffer::LispCharPos1::new(1),
                    x: 0,
                    y: 5,
                    width: 8,
                    height: 16,
                    row: 3,
                    col: 4,
                }],
                body_rows: vec![crate::window::PresentedBodyRowSnapshot {
                    output_row: 3,
                    body_row: 0,
                    body_y: 0,
                }],
                ..Default::default()
            }],
        )
        .unwrap();
    }
    let protocol_window = neomacs_display_protocol::DisplayWindowId::new(window_id.0 as i64);
    let hit = neomacs_display_protocol::PresentedHitIndex::from_parts(
        neomacs_display_protocol::PresentationId::new(1),
        vec![neomacs_display_protocol::PresentedHitRegion::new(
            Some(protocol_window),
            neomacs_display_protocol::PresentedRegionKind::TextBody,
            neomacs_display_protocol::FrameRect::new(20.0, 10.0, 160.0, 70.0).unwrap(),
            0,
        )],
        vec![neomacs_display_protocol::PresentedTextPosition::new(
            protocol_window,
            neomacs_display_protocol::FrameRect::new(20.0, 10.0, 8.0, 16.0).unwrap(),
            7,
            3,
            4,
        )],
    )
    .unwrap()
    .resolve(neomacs_display_protocol::PresentedHitQuery::new(
        settled_point(neomacs_display_protocol::PresentationId::new(1), 22.0, 12.0),
    ))
    .unwrap();

    feed(
        &mut eval,
        InputEvent::PresentedRegion {
            presentation: 1,
            hit,
            x: 22.0,
            y: 12.0,
            target_frame_id: frame_id.0,
        },
        frame_id,
    );
    feed(
        &mut eval,
        InputEvent::PresentedRegion {
            presentation: 0,
            hit: None,
            x: 22.0,
            y: 12.0,
            target_frame_id: frame_id.0,
        },
        frame_id,
    );
    assert_eq!(
        eval.command_loop()
            .keyboard
            .kboard
            .presented_mouse_observation
            .unwrap()
            .presentation,
        1,
        "stale observation must not replace the accepted presentation"
    );

    let event = eval
        .handle_read_char_input_event(
            InputEvent::MousePress {
                button: MouseButton::Left,
                x: 22.0,
                y: 12.0,
                modifiers: Modifiers::none(),
                target_frame_id: frame_id.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .unwrap();
    let event = neovm_value::value::list_to_vec(&event).unwrap();
    let position = neovm_value::value::list_to_vec(&event[1]).unwrap();
    assert_eq!(position[0], Value::make_window(window_id.0));
    assert_eq!(position[1], Value::fixnum(7));
    assert_eq!(position[2].cons_car(), Value::fixnum(2));
    assert_eq!(position[2].cons_cdr(), Value::fixnum(2));
    assert_eq!(position[5], Value::fixnum(7));
    assert_eq!(position[6].cons_car(), Value::fixnum(4));
    assert_eq!(position[6].cons_cdr(), Value::fixnum(3));
    assert_eq!(position[9].cons_car(), Value::fixnum(8));
    assert_eq!(position[9].cons_cdr(), Value::fixnum(16));

    eval.queue_mouse_help_echo_update(Some(frame_id), 22, 12);
    let help = eval
        .command_loop()
        .keyboard
        .kboard
        .last_help_echo_event
        .expect("semantic help echo");
    let help = neovm_value::value::list_to_vec(&help).unwrap();
    assert_eq!(
        help[2].as_lisp_string().unwrap().as_utf8_str(),
        Some("semantic tip")
    );
    assert_eq!(help[5], Value::fixnum(7));

    let divider_hit = neomacs_display_protocol::PresentedHitIndex::from_parts(
        neomacs_display_protocol::PresentationId::new(1),
        vec![neomacs_display_protocol::PresentedHitRegion::new(
            Some(protocol_window),
            neomacs_display_protocol::PresentedRegionKind::RightDivider,
            neomacs_display_protocol::FrameRect::new(182.0, 5.0, 8.0, 75.0).unwrap(),
            30,
        )],
        vec![],
    )
    .unwrap()
    .resolve(neomacs_display_protocol::PresentedHitQuery::new(
        settled_point(
            neomacs_display_protocol::PresentationId::new(1),
            185.0,
            40.0,
        ),
    ))
    .unwrap();
    feed(
        &mut eval,
        InputEvent::PresentedRegion {
            presentation: 1,
            hit: divider_hit,
            x: 185.0,
            y: 40.0,
            target_frame_id: frame_id.0,
        },
        frame_id,
    );
    let divider_event = eval
        .handle_read_char_input_event(
            InputEvent::MousePress {
                button: MouseButton::Left,
                x: 185.0,
                y: 40.0,
                modifiers: Modifiers::none(),
                target_frame_id: frame_id.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .unwrap();
    // GNU distinguishes the two, and so must this: `ON_VERTICAL_BORDER` yields
    // `vertical-line` and `ON_RIGHT_DIVIDER` yields `right-divider`
    // (src/keyboard.c:5952-5979). They are different window parts, not two
    // names for one.
    //
    // This asserted `vertical-line` because reaching `mouse-drag-vertical-line`
    // was taken to require it. It does not: GNU binds that one command under
    // both keys —
    //
    //     (global-set-key [vertical-line down-mouse-1] #'mouse-drag-vertical-line)
    //     (global-set-key [right-divider down-mouse-1] #'mouse-drag-vertical-line)
    //
    // (lisp/mouse.el:3819, 3822) — so reporting the divider honestly still
    // drags it, and reporting it as a vertical line loses the distinction GNU
    // keeps.
    let divider_event = neovm_value::value::list_to_vec(&divider_event).unwrap();
    let divider_position = neovm_value::value::list_to_vec(&divider_event[1]).unwrap();
    assert_eq!(
        divider_position[1].as_bare_symbol_name(),
        Some("right-divider"),
        "a right divider reports `right-divider`, not `vertical-line`"
    );

    eval.command_loop_mut()
        .keyboard
        .kboard
        .presented_mouse_observation = None;
    let event = eval
        .handle_read_char_input_event(
            InputEvent::MousePress {
                button: MouseButton::Left,
                x: 22.0,
                y: 12.0,
                modifiers: Modifiers::none(),
                target_frame_id: frame_id.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .unwrap();
    let event = neovm_value::value::list_to_vec(&event).unwrap();
    let position = neovm_value::value::list_to_vec(&event[1]).unwrap();
    assert_eq!(position[0], Value::make_frame(frame_id.0));
    assert!(position[1].is_nil());
    assert!(
        eval.resolve_text_area_help_echo_event(frame_id, 22, 12)
            .is_none(),
        "GUI help must not fall back to poisoned live coordinate arithmetic"
    );
}

/// A GUI frame whose active presentation has a text body and a right divider.
fn frame_with_a_divider() -> (crate::emacs_core::Context, crate::window::FrameId, u64) {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("window-edge-drag");
    eval.buffer_manager_mut().set_current(buffer);
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("window-edge-drag", 200, 100, buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        neovm_display::test_support::authority::prepare_and_activate_display_presentation_for_test(
            frame,
            crate::window::geometry::PresentationId::new(1),
            vec![crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                regions: crate::window::PresentedWindowRegions {
                    outer: neomacs_display_protocol::types::Rect::new(10.0, 5.0, 180.0, 90.0),
                    text_body: neomacs_display_protocol::types::Rect::new(20.0, 10.0, 160.0, 70.0),
                    ..Default::default()
                },
                regions_materialized: true,
                ..Default::default()
            }],
        )
        .unwrap();
    }
    (eval, frame_id, window_id.0)
}

/// The observation the render thread delivers ahead of a press at (`x`, `y`).
fn region_observed_at(
    window: u64,
    kind: neomacs_display_protocol::PresentedRegionKind,
    bounds: neomacs_display_protocol::FrameRect,
    x: f32,
    y: f32,
) -> InputEvent {
    let hit = neomacs_display_protocol::PresentedHitIndex::from_parts(
        neomacs_display_protocol::PresentationId::new(1),
        vec![neomacs_display_protocol::PresentedHitRegion::new(
            Some(neomacs_display_protocol::DisplayWindowId::new(
                window as i64,
            )),
            kind,
            bounds,
            0,
        )],
        vec![],
    )
    .unwrap()
    .resolve(neomacs_display_protocol::PresentedHitQuery::new(
        settled_point(neomacs_display_protocol::PresentationId::new(1), x, y),
    ))
    .unwrap();
    InputEvent::PresentedRegion {
        presentation: 1,
        hit,
        x,
        y,
        target_frame_id: 0,
    }
}

#[test]
fn tracked_mouse_motion_ignores_keyboard_modifiers_but_keeps_position() {
    let mut plain_position = None;
    for modifiers in [
        Modifiers::none(),
        Modifiers::ctrl(),
        Modifiers {
            ctrl: true,
            meta: true,
            shift: true,
            super_: true,
            hyper: true,
            alt: true,
        },
    ] {
        // A fresh frame per variant: GNU reports a movement only when the
        // pointer leaves the glyph it was last over (`x_note_mouse_movement`,
        // xterm.c:14740-14773), so a repeated motion at the same position in
        // one session is no event at all. Each variant here is a first motion.
        let (mut eval, frame_id, _) = frame_with_a_divider();
        eval.eval_str("(setq track-mouse t)").unwrap();
        let event = eval
            .handle_read_char_input_event(
                InputEvent::MouseMove {
                    x: 45.0,
                    y: 30.0,
                    modifiers,
                    target_frame_id: frame_id.0,
                    time: observe_platform_now(),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
            .expect("tracked motion is a Lisp event");
        assert_eq!(event.cons_car(), Value::symbol("mouse-movement"));
        let position = event.cons_cdr().cons_car();
        let xy = position.cons_cdr().cons_cdr().cons_car();
        // Each variant has its own frame, so only the pixel position is
        // comparable across them.
        let position = (xy.cons_car().as_fixnum(), xy.cons_cdr().as_fixnum());
        if let Some(expected) = plain_position {
            assert_eq!(
                position, expected,
                "modifiers cannot change the position payload"
            );
        } else {
            plain_position = Some(position);
        }
    }
}

fn feed(
    eval: &mut crate::emacs_core::Context,
    event: InputEvent,
    frame_id: crate::window::FrameId,
) {
    let event = match event {
        InputEvent::PresentedRegion {
            presentation,
            hit,
            x,
            y,
            ..
        } => InputEvent::PresentedRegion {
            presentation,
            hit,
            x,
            y,
            target_frame_id: frame_id.0,
        },
        other => other,
    };
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(event);
    eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
        .unwrap();
}

#[test]
fn a_press_on_a_divider_opens_a_drag_that_only_its_release_closes() {
    // The extent has to be delimited by the events the command loop consumes,
    // not by the render thread's view of the button: redisplay runs between two
    // of these reads, so every presentation the drag causes is composed while
    // the session is open. If the session opened or closed anywhere else, the
    // drag's last commits would animate toward a position `window.el` had
    // already clamped, which is the snap-back this suppression exists to remove.
    let (mut eval, frame_id, window) = frame_with_a_divider();
    assert_eq!(
        eval.presentation_origin(),
        neomacs_display_protocol::presentation_origin::PresentationOrigin::Ordinary,
        "nothing is being dragged yet"
    );

    let divider = neomacs_display_protocol::FrameRect::new(182.0, 5.0, 8.0, 75.0).unwrap();
    feed(
        &mut eval,
        region_observed_at(
            window,
            neomacs_display_protocol::PresentedRegionKind::RightDivider,
            divider,
            185.0,
            40.0,
        ),
        frame_id,
    );
    feed(
        &mut eval,
        InputEvent::MousePress {
            button: MouseButton::Left,
            x: 185.0,
            y: 40.0,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: observe_platform_now(),
        },
        frame_id,
    );
    assert!(
        eval.presentation_origin().suppresses_layout_motion(),
        "the pointer is holding the divider"
    );

    // Every pointer movement is its own command-loop iteration, and each one
    // commits new geometry. None of them ends the drag.
    feed(
        &mut eval,
        InputEvent::MouseMove {
            x: 185.0,
            y: 55.0,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: observe_platform_now(),
        },
        frame_id,
    );
    assert!(eval.presentation_origin().suppresses_layout_motion());

    feed(
        &mut eval,
        InputEvent::MouseRelease {
            button: MouseButton::Left,
            x: 185.0,
            y: 60.0,
            target_frame_id: frame_id.0,
            modifiers: Modifiers::none(),
            time: observe_platform_now(),
        },
        frame_id,
    );
    assert_eq!(
        eval.presentation_origin(),
        neomacs_display_protocol::presentation_origin::PresentationOrigin::Ordinary,
        "the hand let go, so the next layout change animates again"
    );
}

#[test]
fn a_press_in_the_text_body_opens_no_drag() {
    // The grab is the only thing that suppresses motion. If an ordinary click
    // opened one, the compositor would stop animating for the whole of a
    // click-drag selection — and, because a press with no matching release
    // observation is common, potentially long after it.
    let (mut eval, frame_id, window) = frame_with_a_divider();
    let body = neomacs_display_protocol::FrameRect::new(20.0, 10.0, 160.0, 70.0).unwrap();
    feed(
        &mut eval,
        region_observed_at(
            window,
            neomacs_display_protocol::PresentedRegionKind::TextBody,
            body,
            22.0,
            12.0,
        ),
        frame_id,
    );
    feed(
        &mut eval,
        InputEvent::MousePress {
            button: MouseButton::Left,
            x: 22.0,
            y: 12.0,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: observe_platform_now(),
        },
        frame_id,
    );
    assert_eq!(
        eval.presentation_origin(),
        neomacs_display_protocol::presentation_origin::PresentationOrigin::Ordinary
    );
}

#[test]
fn a_press_whose_observation_describes_another_point_opens_no_drag() {
    // The observation and the press are two events carrying one pointer
    // position. Accepting a mismatched pair would let a stale divider
    // observation open a drag on a press that landed in the text.
    let (mut eval, frame_id, window) = frame_with_a_divider();
    let divider = neomacs_display_protocol::FrameRect::new(182.0, 5.0, 8.0, 75.0).unwrap();
    feed(
        &mut eval,
        region_observed_at(
            window,
            neomacs_display_protocol::PresentedRegionKind::RightDivider,
            divider,
            185.0,
            40.0,
        ),
        frame_id,
    );
    feed(
        &mut eval,
        InputEvent::MousePress {
            button: MouseButton::Left,
            x: 22.0,
            y: 12.0,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: observe_platform_now(),
        },
        frame_id,
    );
    assert_eq!(
        eval.presentation_origin(),
        neomacs_display_protocol::presentation_origin::PresentationOrigin::Ordinary
    );
}

fn presented_pointer_fixture() -> (crate::emacs_core::Context, crate::window::FrameId, u64, u32) {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("presented-pointer");
    let frame = eval
        .frame_manager_mut()
        .create_frame("presented-pointer", 200, 100, buffer);
    let presentation = eval.begin_interaction_presentation();
    let interaction = eval.register_presented_mouse_target(
        presentation,
        PresentedMouseTarget {
            area: PresentedMouseArea::TabBar,
            posn_string: Value::cons(Value::string("tab"), Value::fixnum(0)),
        },
    );
    (eval, frame, presentation, interaction)
}

#[test]
fn pointer_before_retirement_resolves_before_snapshot_is_released() {
    let (mut eval, frame, presentation, interaction) = presented_pointer_fixture();
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::PresentedPointer {
            presentation,
            interaction,
            pressed: true,
            button: 1,
            x: 24.0,
            y: 8.0,
            emacs_frame_id: frame.0,
            time: observe_platform_now(),
        });
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::PresentationRetired { presentation });

    let pointer = eval
        .read_char_with_timeout(Some(std::time::Duration::ZERO))
        .expect("read should succeed")
        .expect("pointer preceding retirement must remain readable");
    assert_eq!(
        neovm_value::value::list_to_vec(&pointer)
            .expect("mouse event")
            .first()
            .and_then(|value| value.as_bare_symbol_name()),
        Some("down-mouse-1")
    );
    assert!(
        eval.resolve_presented_mouse_target(presentation, interaction)
            .is_some(),
        "the later retirement must not overtake the pointer"
    );

    assert_eq!(
        builtin_input_pending_p(&mut eval, &[]).expect("retirement service"),
        Value::NIL
    );
    assert_eq!(
        eval.resolve_presented_mouse_target(presentation, interaction),
        None
    );
}

#[test]
fn retirement_before_pointer_rejects_stale_hit_without_reordering_key() {
    let (mut eval, frame, presentation, interaction) = presented_pointer_fixture();
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::PresentationRetired { presentation });
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::PresentedPointer {
            presentation,
            interaction,
            pressed: true,
            button: 1,
            x: 24.0,
            y: 8.0,
            emacs_frame_id: frame.0,
            time: observe_platform_now(),
        });
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::key_press(KeyEvent::char('k')));

    let event = eval
        .read_char_with_timeout(Some(std::time::Duration::ZERO))
        .expect("read should succeed");

    assert_eq!(event, Some(Value::fixnum('k' as i64)));
    assert_eq!(
        eval.resolve_presented_mouse_target(presentation, interaction),
        None
    );
}

#[test]
fn layout_invalidation_forces_redisplay_when_evaluator_signature_is_unchanged() {
    let redisplays = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = std::rc::Rc::clone(&redisplays);
    let mut eval = crate::test_utils::new_context();
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        observed.set(observed.get() + 1);
        eval.accept_all_frames_for_test();
    }));

    eval.redisplay().expect("redisplay");
    eval.redisplay().expect("redisplay");
    assert_eq!(redisplays.get(), 1, "unchanged redisplay should be skipped");

    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::LayoutInvalidated);
    let effects = eval.service_leading_internal_frontend_events();
    assert!(effects.redisplay_needed_copied());
    eval.redisplay().expect("redisplay");
    assert_eq!(redisplays.get(), 2);
}

#[test]
fn presentation_activation_event_atomically_exposes_prepared_geometry() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("activation-event");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("activation-event", 200, 100, buffer);
    let presentation = crate::window::geometry::PresentationId::new(41);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .prepare_live_window_presentation(presentation, Vec::new())
        .expect("prepare presentation");

    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::PresentationActivated {
            presentation: presentation.get(),
            emacs_frame_id: frame_id.0,
        });
    eval.service_leading_internal_frontend_events();

    let frame = eval.frame_manager().get(frame_id).expect("frame");
    assert_eq!(frame.active_presentation(), Some(presentation));
    assert!(!frame.is_display_presentation_prepared(presentation));

    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::PresentationRetired {
            presentation: presentation.get(),
        });
    eval.service_leading_internal_frontend_events();
    assert_eq!(
        eval.frame_manager()
            .get(frame_id)
            .expect("frame")
            .active_presentation(),
        None
    );
}

#[test]
fn presentation_discard_event_removes_only_prepared_geometry() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("discard-event");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("discard-event", 200, 100, buffer);
    let active = crate::window::geometry::PresentationId::new(41);
    let discarded = crate::window::geometry::PresentationId::new(42);
    let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
    frame
        .prepare_live_window_presentation(active, Vec::new())
        .expect("prepare active presentation");
    frame
        .activate_display_presentation(active)
        .expect("activate presentation");
    frame
        .prepare_live_window_presentation(discarded, Vec::new())
        .expect("prepare discarded presentation");
    let interaction = eval.register_presented_mouse_target(
        discarded.get(),
        PresentedMouseTarget {
            area: PresentedMouseArea::TabBar,
            posn_string: Value::string("discarded"),
        },
    );

    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::PresentationDiscarded {
            presentation: discarded.get(),
            emacs_frame_id: frame_id.0,
        });
    eval.service_leading_internal_frontend_events();

    let frame = eval.frame_manager().get(frame_id).expect("frame");
    assert_eq!(frame.active_presentation(), Some(active));
    assert!(!frame.is_display_presentation_prepared(discarded));
    assert!(
        eval.resolve_presented_mouse_target(discarded.get(), interaction)
            .is_none()
    );
}

fn reset_keyboard_test_terminals() {
    crate::emacs_core::terminal::pure::reset_terminal_thread_locals();
}

fn ensure_keyboard_test_terminal(id: u64) {
    crate::emacs_core::terminal::pure::ensure_terminal_runtime_owner(
        id,
        format!("tty-{id}"),
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::interactive(
            Some("xterm-256color".to_string()),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256),
        ),
    );
}

#[test]
fn key_event_description() {
    crate::test_utils::init_test_tracing();
    let e = KeyEvent::char('x');
    assert_eq!(e.to_description(), "x");

    let e = KeyEvent::char_with_mods('x', Modifiers::ctrl());
    assert_eq!(e.to_description(), "C-x");

    let e = KeyEvent::char_with_mods('f', Modifiers::meta());
    assert_eq!(e.to_description(), "M-f");

    let e = KeyEvent::char_with_mods('g', Modifiers::ctrl_meta());
    assert_eq!(e.to_description(), "C-M-g");

    // GNU distinguishes the <return> FUNCTION KEY from the RET character.
    // `(single-key-description 'return)` => "<return>" and
    // `(single-key-description ?\r)` => "RET" in real GNU Emacs. Since
    // 220938220 ("preserve named GUI key events"), `NamedKey::Return` models the
    // GUI `<return>` key (emacs symbol `return`), so it describes as "<return>";
    // the RET character is `Key::Char('\r')` and describes as "RET". (When an
    // unbound `<return>` is read, `read_key_sequence` falls back to ASCII 13 via
    // function-key-map -- see the read_key_sequence_* tests in eval_test.rs.)
    let e = KeyEvent::named(NamedKey::Return);
    assert_eq!(e.to_description(), "<return>");

    let e = KeyEvent::char('\r');
    assert_eq!(e.to_description(), "RET");
}

#[test]
fn key_event_parse() {
    crate::test_utils::init_test_tracing();
    let e = KeyEvent::from_description("C-x").unwrap();
    assert_eq!(e.key, Key::Char('x'));
    assert!(e.modifiers.ctrl);
    assert!(!e.modifiers.meta);

    let e = KeyEvent::from_description("M-f").unwrap();
    assert_eq!(e.key, Key::Char('f'));
    assert!(e.modifiers.meta);

    let e = KeyEvent::from_description("RET").unwrap();
    assert_eq!(e.key, Key::Named(NamedKey::Return));

    let e = KeyEvent::from_description("C-M-g").unwrap();
    assert!(e.modifiers.ctrl);
    assert!(e.modifiers.meta);
}

#[test]
fn key_sequence_description() {
    crate::test_utils::init_test_tracing();
    let seq = KeySequence::from_description("C-x C-f").unwrap();
    assert_eq!(seq.len(), 2);
    assert_eq!(seq.to_description(), "C-x C-f");
}

#[test]
fn prefix_arg_values() {
    crate::test_utils::init_test_tracing();
    assert_eq!(PrefixArg::None.numeric_value(), 1);
    assert_eq!(PrefixArg::Numeric(5).numeric_value(), 5);
    assert_eq!(PrefixArg::Raw(1).numeric_value(), 4);
    assert_eq!(PrefixArg::Raw(2).numeric_value(), 16);
}

#[test]
fn native_nonkey_quit_preserves_last_nonmenu_event_but_physical_input_updates_it() {
    let named_quit = KeyEvent {
        key: Key::Function("ns-power-off".into()),
        modifiers: Modifiers::none(),
    };
    let chord = KeyEvent::char_with_mods(
        'q',
        Modifiers {
            super_: true,
            ..Modifiers::none()
        },
    );
    for (name, input, expected_last, expected_command) in [
        (
            "native Quit",
            InputEvent::NativeNonKey {
                kind: NativeNonKeyKind::PowerOff,
                emacs_frame_id: 0,
            },
            KeyEvent::named(NamedKey::F(6)),
            named_quit.clone(),
        ),
        (
            "same symbol from keyboard",
            InputEvent::KeyPress {
                key: named_quit.clone(),
                emacs_frame_id: 0,
            },
            named_quit.clone(),
            named_quit,
        ),
        (
            "physical Super-Q",
            InputEvent::KeyPress {
                key: chord.clone(),
                emacs_frame_id: 0,
            },
            chord.clone(),
            chord,
        ),
    ] {
        let mut eval = crate::test_utils::runtime_startup_context();
        let buffer = eval
            .buffer_manager_mut()
            .create_buffer("native-quit-provenance");
        let frame =
            eval.frame_manager_mut()
                .create_frame("native-quit-provenance", 800, 600, buffer);
        assert!(eval.frame_manager_mut().select_frame(frame));
        eval.set_variable("noninteractive", Value::NIL);
        eval.command_loop_mut().recursive_depth = 1;
        eval.command_loop_mut().running = true;
        eval.eval_str(
            r#"(progn
              (make-non-key-event 'ns-power-off)
              (defvar native-quit-observed nil)
              (defun native-quit-probe ()
                (interactive)
                (setq native-quit-observed
                      (list last-nonmenu-event last-command-event last-input-event))
                (exit-recursive-edit))
              (let ((map (make-sparse-keymap)))
                (define-key map [ns-power-off] #'native-quit-probe)
                (define-key map [?\s-q] #'native-quit-probe)
                (global-set-key [f6] map)))"#,
        )
        .expect("install native/physical Quit probe");
        let tx = HostInputPublisher::install(&mut eval);
        tx.send(InputEvent::KeyPress {
            key: KeyEvent::named(NamedKey::F(6)),
            emacs_frame_id: 0,
        })
        .expect("queue live prefix sequence");
        tx.send(input).expect("queue Quit event");
        drop(tx);
        eval.recursive_edit_inner().expect(name);
        let observed = eval.eval_symbol("native-quit-observed").expect(name);
        let values = neovm_value::value::list_to_vec(&observed).expect("command observation");
        // F6 supplies a preexisting last-nonmenu-event during the SAME live
        // read. GNU resets it at the start of a new sequence. Only actual
        // NS_NONKEY_EVENT provenance suppresses the subsequent assignment
        // (keyboard.c:4501-4505,11668-11673), not a symbol property or name.
        assert_eq!(values[0], expected_last.to_emacs_event_value(), "{name}");
        assert_eq!(values[1], expected_command.to_emacs_event_value(), "{name}");
        assert_eq!(values[2], expected_command.to_emacs_event_value(), "{name}");
    }
}

#[test]
fn native_nonkey_read_event_returns_the_plain_symbol() {
    let mut eval = crate::test_utils::runtime_startup_context();
    let tx = HostInputPublisher::install(&mut eval);
    tx.send(InputEvent::NativeNonKey {
        kind: NativeNonKeyKind::PowerOff,
        emacs_frame_id: 0,
    })
    .expect("queue native non-key event");
    let event = eval
        .eval_str("(read-event)")
        .expect("read native non-key event");
    assert_eq!(event.as_bare_symbol_name(), Some("ns-power-off"));
}

#[test]
fn native_show_prefs_read_event_returns_the_plain_symbol() {
    // GNU -[EmacsApp showPreferencesWindow:] posts NS_NONKEY_EVENT with
    // KEY_NS_SHOW_PREFS (nsterm.m:6375-6385), which ns-win.el:189 names.
    let mut eval = crate::test_utils::runtime_startup_context();
    let tx = HostInputPublisher::install(&mut eval);
    tx.send(InputEvent::NativeNonKey {
        kind: NativeNonKeyKind::ShowPrefs,
        emacs_frame_id: 0,
    })
    .expect("queue native Preferences event");
    let event = eval
        .eval_str("(read-event)")
        .expect("read native Preferences event");
    assert_eq!(event.as_bare_symbol_name(), Some("ns-show-prefs"));
}

#[test]
fn native_show_prefs_runs_the_ns_show_prefs_binding_not_super_comma() {
    // The menu item and Command-comma are separate bindings in GNU
    // (ns-win.el:101,202): rebinding the key must not redirect the item.
    let mut eval = crate::test_utils::runtime_startup_context();
    let buffer = eval.buffer_manager_mut().create_buffer("native-show-prefs");
    let frame = eval
        .frame_manager_mut()
        .create_frame("native-show-prefs", 800, 600, buffer);
    assert!(eval.frame_manager_mut().select_frame(frame));
    eval.set_variable("noninteractive", Value::NIL);
    eval.command_loop_mut().recursive_depth = 1;
    eval.command_loop_mut().running = true;
    eval.eval_str(
        r#"(progn
          (make-non-key-event 'ns-show-prefs)
          (defvar native-prefs-observed nil)
          (defun native-prefs-probe ()
            (interactive)
            (setq native-prefs-observed (list 'item last-command-event))
            (exit-recursive-edit))
          (defun native-prefs-key-probe ()
            (interactive)
            (setq native-prefs-observed (list 'key last-command-event))
            (exit-recursive-edit))
          (global-set-key [ns-show-prefs] #'native-prefs-probe)
          (global-set-key [?\s-,] #'native-prefs-key-probe))"#,
    )
    .expect("install native Preferences probe");
    let tx = HostInputPublisher::install(&mut eval);
    tx.send(InputEvent::NativeNonKey {
        kind: NativeNonKeyKind::ShowPrefs,
        emacs_frame_id: 0,
    })
    .expect("queue native Preferences event");
    drop(tx);
    eval.recursive_edit_inner()
        .expect("run the Preferences binding");
    let observed = eval
        .eval_str("(format \"%S\" native-prefs-observed)")
        .expect("read the observation");
    assert_eq!(observed.as_utf8_str(), Some("(item ns-show-prefs)"));
}

#[test]
fn application_open_file_read_event_queues_paths_in_lisp_order() {
    let mut eval = crate::test_utils::runtime_startup_context();
    eval.set_variable("ns-input-file", Value::NIL);
    let tx = HostInputPublisher::install(&mut eval);
    let paths = ["/tmp/first file.txt", "/tmp/文 #%.txt"];
    for path in paths {
        tx.send(InputEvent::NativeNonKey {
            kind: NativeNonKeyKind::OpenFile(path.into()),
            emacs_frame_id: 0,
        })
        .expect("queue document open event");
    }
    for _ in paths {
        let event = eval
            .eval_str("(read-event)")
            .expect("read document open event");
        assert_eq!(event.as_bare_symbol_name(), Some("ns-open-file"));
    }
    let pending = eval
        .eval_symbol("ns-input-file")
        .expect("pending document paths");
    let pending = neovm_value::value::list_to_vec(&pending).expect("document path list");
    let pending: Vec<_> = pending
        .into_iter()
        .map(|path| {
            path.as_runtime_string_owned()
                .expect("document path string")
        })
        .collect();
    assert_eq!(pending, paths);
}

#[test]
fn command_loop_enqueue_read() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut cl = CommandLoop::new();
    cl.enqueue_event(InputEvent::key_press(KeyEvent::char('a')));
    cl.enqueue_event(InputEvent::key_press(KeyEvent::char('b')));

    let e = cl.read_key_event().unwrap();
    assert_eq!(e, Value::fixnum('a' as i64));
    let e = cl.read_key_event().unwrap();
    assert_eq!(e, Value::fixnum('b' as i64));
    assert!(cl.read_key_event().is_none());
}

#[test]
fn unread_events_have_priority() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut cl = CommandLoop::new();
    cl.enqueue_event(InputEvent::key_press(KeyEvent::char('a')));
    cl.unread_key(KeyEvent::char('z'));

    let e = cl.read_key_event().unwrap();
    assert_eq!(e, Value::fixnum('z' as i64)); // unread first
    let e = cl.read_key_event().unwrap();
    assert_eq!(e, Value::fixnum('a' as i64)); // then queue
}

#[test]
fn keyboard_runtime_preserves_kboard_state_per_terminal() {
    crate::test_utils::init_test_tracing();
    reset_keyboard_test_terminals();
    ensure_keyboard_test_terminal(7);
    let mut runtime = KeyboardRuntime::new();
    runtime.set_input_decode_map(Value::symbol("primary-map"));
    runtime.unread_event(Value::fixnum(1));

    runtime.select_terminal(7);
    assert_eq!(runtime.active_terminal_id(), 7);
    assert_eq!(runtime.input_decode_map(), Value::NIL);
    assert!(runtime.kboard.unread_events.is_empty());

    runtime.set_input_decode_map(Value::symbol("secondary-map"));
    runtime.unread_event(Value::fixnum(2));

    runtime.select_terminal(TERMINAL_ID);
    assert_eq!(
        runtime.input_decode_map(),
        Value::symbol("primary-map"),
        "switching back should restore the original terminal kboard state"
    );
    assert_eq!(
        runtime.kboard.unread_events.pop_front(),
        Some(Value::fixnum(1)),
        "unread events should be terminal-local"
    );

    runtime.select_terminal(7);
    assert_eq!(runtime.input_decode_map(), Value::symbol("secondary-map"));
    assert_eq!(
        runtime.kboard.unread_events.pop_front(),
        Some(Value::fixnum(2))
    );
}

#[test]
fn deleting_the_current_kboard_makes_the_successor_current_without_parking_it() {
    crate::test_utils::init_test_tracing();
    reset_keyboard_test_terminals();
    ensure_keyboard_test_terminal(7);
    let mut runtime = KeyboardRuntime::new();
    runtime.unread_event(Value::fixnum(1));
    runtime.select_terminal(7);
    runtime.unread_event(Value::fixnum(7));

    // GNU `delete_kboard`: the deleted current keyboard hands over to the
    // selected frame's, here the initial terminal's parked board.
    runtime.delete_terminal_kboard(7, TERMINAL_ID);
    assert_eq!(runtime.active_terminal_id(), TERMINAL_ID);
    assert_eq!(
        runtime.kboard.unread_events.pop_front(),
        Some(Value::fixnum(1)),
        "the successor's own board becomes current"
    );
    assert!(
        runtime.parked_terminal_ids().is_empty(),
        "no board of the deleted terminal is parked"
    );

    // Deleting a parked board leaves the current one alone.
    runtime.select_terminal(7);
    runtime.select_terminal(TERMINAL_ID);
    runtime.delete_terminal_kboard(7, TERMINAL_ID);
    assert_eq!(runtime.active_terminal_id(), TERMINAL_ID);
    assert!(runtime.parked_terminal_ids().is_empty());
}

#[test]
fn keyboard_runtime_polls_parked_kboards_after_active_one() {
    crate::test_utils::init_test_tracing();
    reset_keyboard_test_terminals();
    ensure_keyboard_test_terminal(7);
    ensure_keyboard_test_terminal(9);
    let mut runtime = KeyboardRuntime::new();
    runtime.unread_event(Value::fixnum(1));
    runtime.select_terminal(7);
    runtime.unread_event(Value::fixnum(2));
    runtime.select_terminal(9);
    runtime.unread_event(Value::fixnum(3));
    runtime.select_terminal(TERMINAL_ID);

    assert_eq!(runtime.read_key_event(), Some(Value::fixnum(1)));
    assert_eq!(
        runtime.read_key_event(),
        Some(Value::fixnum(3)),
        "after the active kboard drains, parked terminal input should be read in GNU terminal-list order"
    );
    assert_eq!(
        runtime.read_key_event(),
        Some(Value::fixnum(2)),
        "older parked terminal input should be read after newer terminals"
    );
    assert_eq!(runtime.active_terminal_id(), 7);
}

#[test]
fn keyboard_runtime_reports_pending_input_across_parked_kboards() {
    crate::test_utils::init_test_tracing();
    reset_keyboard_test_terminals();
    ensure_keyboard_test_terminal(9);
    let mut runtime = KeyboardRuntime::new();
    runtime.select_terminal(9);
    runtime.unread_event(Value::fixnum(99));
    runtime.select_terminal(TERMINAL_ID);

    assert!(
        runtime.has_pending_kboard_input(),
        "parked terminal unread input should still count as pending"
    );
}

/// GNU `store_kbd_macro_char` (`src/macros.c:180-199`) records only while
/// the current keyboard's `defining-kbd-macro` slot is non-nil, so a Lisp
/// binding of the slot suspends recording; `end_kbd_macro` makes the
/// finalized events the slot `last-kbd-macro`.
#[test]
fn keyboard_macro_recording() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.start_kbd_macro_runtime(&[]).expect("start recording");
    assert!(ev.defining_kbd_macro());

    ev.store_kbd_macro_runtime_event(Value::fixnum('h' as i64));
    let kb = ev.current_kboard();
    ev.kset(
        kb,
        crate::emacs_core::forward::KeyboardVariable::DefiningKbdMacro,
        Value::NIL,
    );
    ev.store_kbd_macro_runtime_event(Value::fixnum('x' as i64));
    ev.kset(
        kb,
        crate::emacs_core::forward::KeyboardVariable::DefiningKbdMacro,
        Value::T,
    );
    ev.store_kbd_macro_runtime_event(Value::fixnum('i' as i64));

    ev.finalize_kbd_macro_runtime_chars();
    let recorded = ev.end_kbd_macro_runtime().expect("end recording");
    assert_eq!(
        recorded,
        vec![Value::fixnum('h' as i64), Value::fixnum('i' as i64)]
    );
    assert!(!ev.defining_kbd_macro());
    assert_eq!(
        ev.last_kbd_macro()
            .as_vector_data()
            .map(|events| events.to_vec()),
        Some(recorded.clone())
    );

    // Replay.
    let cl = ev.command_loop_mut();
    cl.begin_executing_kbd_macro(recorded);
    let e1 = cl.read_key_event().unwrap();
    assert_eq!(e1, Value::fixnum('h' as i64));
    let e2 = cl.read_key_event().unwrap();
    assert_eq!(e2, Value::fixnum('i' as i64));
}

#[test]
fn quit_flag() {
    crate::test_utils::init_test_tracing();
    let mut cl = CommandLoop::new();
    assert!(!cl.check_quit());

    cl.signal_quit();
    assert!(cl.check_quit());
    assert!(!cl.check_quit()); // cleared
}

#[test]
fn interactive_spec_parsing() {
    crate::test_utils::init_test_tracing();
    let codes = parse_interactive_spec("sSearch for: \nnCount: ");
    assert_eq!(codes.len(), 2);
    assert!(
        matches!(&codes[0], InteractiveCode::StringArg(p) if p.as_utf8_str() == Some("Search for: "))
    );
    assert!(
        matches!(&codes[1], InteractiveCode::NumberArg(p) if p.as_utf8_str() == Some("Count: "))
    );
}

#[test]
fn modifier_bits_round_trip() {
    crate::test_utils::init_test_tracing();
    let m = Modifiers {
        ctrl: true,
        meta: true,
        shift: false,
        super_: false,
        hyper: false,
        alt: false,
    };
    let bits = m.to_bits();
    let m2 = Modifiers::from_bits(bits);
    assert_eq!(m, m2);
}

#[test]
fn modifier_bits_round_trip_all_combinations() {
    crate::test_utils::init_test_tracing();
    // Test each individual modifier
    for (field, expected_bit) in [
        ("ctrl", 1u32 << 26),
        ("meta", 1u32 << 27),
        ("shift", 1u32 << 25),
        ("super", 1u32 << 23),
        ("hyper", 1u32 << 24),
        ("alt", 1u32 << 22),
    ] {
        let m = match field {
            "ctrl" => Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
            "meta" => Modifiers {
                meta: true,
                ..Modifiers::none()
            },
            "shift" => Modifiers {
                shift: true,
                ..Modifiers::none()
            },
            "super" => Modifiers {
                super_: true,
                ..Modifiers::none()
            },
            "hyper" => Modifiers {
                hyper: true,
                ..Modifiers::none()
            },
            "alt" => Modifiers {
                alt: true,
                ..Modifiers::none()
            },
            _ => unreachable!(),
        };
        assert_eq!(m.to_bits(), expected_bit, "bit mismatch for {}", field);
        assert_eq!(
            Modifiers::from_bits(m.to_bits()),
            m,
            "round-trip failed for {}",
            field
        );
    }

    // All modifiers set
    let all = Modifiers {
        ctrl: true,
        meta: true,
        shift: true,
        super_: true,
        hyper: true,
        alt: true,
    };
    assert_eq!(Modifiers::from_bits(all.to_bits()), all);

    // No modifiers
    assert_eq!(Modifiers::none().to_bits(), 0);
    assert_eq!(Modifiers::from_bits(0), Modifiers::none());
}

#[test]
fn prefix_string_various() {
    crate::test_utils::init_test_tracing();
    assert_eq!(Modifiers::none().prefix_string(), "");
    assert_eq!(Modifiers::ctrl().prefix_string(), "C-");
    assert_eq!(Modifiers::meta().prefix_string(), "M-");
    assert_eq!(Modifiers::ctrl_meta().prefix_string(), "C-M-");

    let all = Modifiers {
        ctrl: true,
        meta: true,
        shift: true,
        super_: true,
        hyper: true,
        alt: true,
    };
    // GNU's canonical order (keymap.c:1478): A- C- H- M- S- s-.
    assert_eq!(all.prefix_string(), "A-C-H-M-S-s-");
}

#[test]
fn modifiers_is_empty() {
    crate::test_utils::init_test_tracing();
    assert!(Modifiers::none().is_empty());
    assert!(!Modifiers::ctrl().is_empty());
    assert!(!Modifiers::meta().is_empty());
}

#[test]
fn key_event_from_description_all_named_keys() {
    crate::test_utils::init_test_tracing();
    let cases = [
        ("RET", Key::Named(NamedKey::Return)),
        ("TAB", Key::Named(NamedKey::Tab)),
        ("ESC", Key::Named(NamedKey::Escape)),
        ("DEL", Key::Named(NamedKey::Backspace)),
        ("SPC", Key::Char(' ')),
        ("<delete>", Key::Named(NamedKey::Delete)),
        ("<insert>", Key::Named(NamedKey::Insert)),
        ("<home>", Key::Named(NamedKey::Home)),
        ("<end>", Key::Named(NamedKey::End)),
        ("<prior>", Key::Named(NamedKey::PageUp)),
        ("<next>", Key::Named(NamedKey::PageDown)),
        ("<left>", Key::Named(NamedKey::Left)),
        ("<right>", Key::Named(NamedKey::Right)),
        ("<up>", Key::Named(NamedKey::Up)),
        ("<down>", Key::Named(NamedKey::Down)),
        ("<f1>", Key::Named(NamedKey::F(1))),
        ("<f12>", Key::Named(NamedKey::F(12))),
    ];
    for (desc, expected_key) in cases {
        let e =
            KeyEvent::from_description(desc).unwrap_or_else(|| panic!("failed to parse: {}", desc));
        assert_eq!(e.key, expected_key, "mismatch for {}", desc);
        assert!(e.modifiers.is_empty(), "unexpected modifiers for {}", desc);
    }
}

#[test]
fn key_event_description_round_trip() {
    crate::test_utils::init_test_tracing();
    let descriptions = [
        "C-x", "M-f", "C-M-g", "S-<f1>", "H-s-a", "RET", "TAB", "SPC", "<left>",
    ];
    for desc in descriptions {
        let event = KeyEvent::from_description(desc).unwrap();
        let back = event.to_description();
        let reparsed = KeyEvent::from_description(&back).unwrap();
        assert_eq!(event, reparsed, "round-trip failed for {}", desc);
    }
}

#[test]
fn prefix_arg_to_value() {
    crate::test_utils::init_test_tracing();
    assert_eq!(PrefixArg::None.to_value(), Value::NIL);
    assert_eq!(PrefixArg::Numeric(3).to_value(), Value::fixnum(3));
    // Raw(1) = C-u once = (4)
    let raw1 = PrefixArg::Raw(1).to_value();
    assert!(raw1.is_cons());
}

#[test]
fn key_sequence_from_description_multi() {
    crate::test_utils::init_test_tracing();
    let seq = KeySequence::from_description("C-x C-s").unwrap();
    assert_eq!(seq.len(), 2);
    assert_eq!(seq.events[0], KeyEvent::from_description("C-x").unwrap());
    assert_eq!(seq.events[1], KeyEvent::from_description("C-s").unwrap());
}

#[test]
fn key_sequence_empty() {
    crate::test_utils::init_test_tracing();
    let seq = KeySequence::new();
    assert!(seq.is_empty());
    assert_eq!(seq.to_description(), "");
}

#[test]
fn read_key_sequence_state_tracks_raw_and_translated_events() {
    crate::test_utils::init_test_tracing();
    let mut state = ReadKeySequenceState::new();
    state.push_input_event(Value::fixnum('A' as i64));
    state.push_input_event(Value::fixnum('B' as i64));
    state.replace_translated_keys(vec![
        neovm_eval::emacs_core::eval::data::command_loop::ProvenancedKey::new(
            Value::fixnum('a' as i64),
            neovm_eval::emacs_core::eval::data::command_loop::KeyEventOrigin::Translation,
        ),
    ]);

    let (translated, raw) = state.snapshot();
    assert_eq!(translated, vec![Value::fixnum('a' as i64)]);
    assert_eq!(
        raw,
        vec![Value::fixnum('A' as i64), Value::fixnum('B' as i64)]
    );
}

#[test]
fn key_sequence_translation_events_normalizes_vector_string_and_scalar() {
    crate::test_utils::init_test_tracing();
    let vector = Value::vector(vec![Value::fixnum('x' as i64), Value::fixnum('y' as i64)]);
    assert_eq!(
        key_sequence_translation_events(vector, neovm_value::tagged::value::SymbolMode::Bare),
        Some(vec![Value::fixnum('x' as i64), Value::fixnum('y' as i64)])
    );
    assert_eq!(
        key_sequence_translation_events(
            Value::string("ab"),
            neovm_value::tagged::value::SymbolMode::Bare
        ),
        Some(vec![Value::fixnum('a' as i64), Value::fixnum('b' as i64)])
    );
    assert_eq!(
        key_sequence_translation_events(
            Value::symbol("f1"),
            neovm_value::tagged::value::SymbolMode::Bare
        ),
        Some(vec![Value::symbol("f1")])
    );
    assert_eq!(
        key_sequence_translation_events(Value::NIL, neovm_value::tagged::value::SymbolMode::Bare),
        None
    );
}

#[test]
fn parse_interactive_spec_all_codes() {
    crate::test_utils::init_test_tracing();
    let codes = parse_interactive_spec("d");
    assert!(matches!(&codes[0], InteractiveCode::Point));

    let codes = parse_interactive_spec("m");
    assert!(matches!(&codes[0], InteractiveCode::Mark));

    let codes = parse_interactive_spec("r");
    assert!(matches!(&codes[0], InteractiveCode::Region));

    let codes = parse_interactive_spec("p");
    assert!(matches!(&codes[0], InteractiveCode::PrefixNumeric));

    let codes = parse_interactive_spec("P");
    assert!(matches!(&codes[0], InteractiveCode::PrefixRaw));

    let codes = parse_interactive_spec("fFile: ");
    assert!(matches!(&codes[0], InteractiveCode::FileName(p) if p.as_utf8_str() == Some("File: ")));

    let codes = parse_interactive_spec("DDirectory: ");
    assert!(
        matches!(&codes[0], InteractiveCode::DirectoryName(p) if p.as_utf8_str() == Some("Directory: "))
    );
}

#[test]
fn parse_interactive_spec_empty() {
    crate::test_utils::init_test_tracing();
    let codes = parse_interactive_spec("");
    assert_eq!(codes.len(), 1);
    assert!(matches!(&codes[0], InteractiveCode::None));
}

#[test]
fn inhibit_quit_blocks_signal() {
    crate::test_utils::init_test_tracing();
    let mut cl = CommandLoop::new();
    cl.inhibit_quit = true;
    cl.signal_quit();
    assert!(!cl.quit_flag); // should not be set when inhibited
}

// ===================================================================
// keysym_to_key_event — control characters
// ===================================================================

#[test]
fn keysym_ctrl_x_from_control_char() {
    crate::test_utils::init_test_tracing();
    // Ctrl+x → winit gives keysym 0x18 (control character)
    let event = keysym_to_key_event(0x18, RENDER_CTRL_MASK).unwrap();
    assert_eq!(event.key, Key::Char('x'));
    assert!(event.modifiers.ctrl);
}

#[test]
fn keysym_ctrl_a_from_control_char() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event(0x01, RENDER_CTRL_MASK).unwrap();
    assert_eq!(event.key, Key::Char('a'));
    assert!(event.modifiers.ctrl);
}

#[test]
fn keysym_ctrl_z_from_control_char() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event(0x1A, RENDER_CTRL_MASK).unwrap();
    assert_eq!(event.key, Key::Char('z'));
    assert!(event.modifiers.ctrl);
}

#[test]
fn keysym_ctrl_g_from_control_char_no_modifier() {
    crate::test_utils::init_test_tracing();
    // Even without explicit ctrl modifier bit, control char implies ctrl
    let event = keysym_to_key_event(0x07, 0).unwrap();
    assert_eq!(event.key, Key::Char('g'));
    assert!(event.modifiers.ctrl);
}

#[test]
fn keysym_raw_tty_escape_is_meta_prefix_char() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event(0x1B, 0).unwrap();
    assert_eq!(event.key, Key::Char('\u{1b}'));
    assert!(event.modifiers.is_empty());
    assert_eq!(event.to_emacs_event_value(), Value::fixnum(27));
}

#[test]
fn keysym_raw_tty_delete_is_del_char() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event(0x7F, RENDER_META_MASK).unwrap();
    assert_eq!(event.key, Key::Char('\u{7f}'));
    assert!(event.modifiers.meta);
    assert_eq!(
        event.to_emacs_event_value(),
        Value::fixnum(0x7F | (1 << 27))
    );
}

#[test]
fn keysym_gui_backspace_is_function_key_not_c_h() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event(XK_BACKSPACE, 0).unwrap();
    assert_eq!(event.key, Key::Named(NamedKey::Backspace));
    assert_eq!(event.to_emacs_event_value(), Value::symbol("backspace"));
}

#[test]
fn keysym_raw_control_h_stays_help_char() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event(0x08, 0).unwrap();
    assert_eq!(event.key, Key::Char('h'));
    assert!(event.modifiers.ctrl);
    assert_eq!(event.to_emacs_event_value(), Value::fixnum(8));
}

#[test]
fn keysym_ctrl_x_from_printable_with_modifier() {
    crate::test_utils::init_test_tracing();
    // Ctrl+x when winit gives keysym 0x78 ('x') with ctrl modifier
    let event = keysym_to_key_event(0x78, RENDER_CTRL_MASK).unwrap();
    assert_eq!(event.key, Key::Char('x'));
    assert!(event.modifiers.ctrl);
}

#[test]
fn keysym_shifted_uppercase_char_drops_shift_modifier() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event('A' as u32, RENDER_SHIFT_MASK).unwrap();
    assert_eq!(event.key, Key::Char('A'));
    assert!(!event.modifiers.shift);
}

#[test]
fn keysym_unicode_scalar_maps_to_character_event() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event('中' as u32, 0).unwrap();
    assert_eq!(event.key, Key::Char('中'));
    assert!(event.modifiers.is_empty());
}

#[test]
fn keysym_ctrl_shift_letter_preserves_shift_for_command_chord() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event('f' as u32, RENDER_CTRL_MASK | RENDER_SHIFT_MASK).unwrap();
    assert_eq!(event.key, Key::Char('f'));
    assert!(event.modifiers.ctrl);
    assert!(event.modifiers.shift);
    assert_eq!(event.to_description(), "C-S-f");
    assert_eq!(event.to_emacs_event_value(), Value::fixnum((1 << 25) | 6));
}

#[test]
fn keysym_ctrl_shift_control_text_preserves_shift_for_command_chord() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event(0x06, RENDER_CTRL_MASK | RENDER_SHIFT_MASK).unwrap();
    assert_eq!(event.key, Key::Char('f'));
    assert!(event.modifiers.ctrl);
    assert!(event.modifiers.shift);
    assert_eq!(event.to_description(), "C-S-f");
}

#[test]
fn keysym_meta_shift_letter_consumes_shift_into_uppercase() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event('f' as u32, RENDER_META_MASK | RENDER_SHIFT_MASK).unwrap();
    assert_eq!(event.key, Key::Char('F'));
    assert!(event.modifiers.meta);
    assert!(!event.modifiers.shift);
    assert_eq!(event.to_description(), "M-F");
}

#[test]
fn keysym_meta_shift_punctuation_consumes_shift_into_the_shifted_character() {
    crate::test_utils::init_test_tracing();
    // The frontend reports the shifted character together with the Shift bit
    // that produced it. GNU folds that Shift into the character for every
    // ordinary chord, so `beginning-of-buffer` is reached by `M-<`, never by
    // an `M-S-<` that no keymap binds.
    let event = keysym_to_key_event('<' as u32, RENDER_META_MASK | RENDER_SHIFT_MASK).unwrap();
    assert_eq!(event.key, Key::Char('<'));
    assert!(event.modifiers.meta);
    assert!(!event.modifiers.shift);
    assert_eq!(event.to_description(), "M-<");

    let event = keysym_to_key_event('>' as u32, RENDER_META_MASK | RENDER_SHIFT_MASK).unwrap();
    assert_eq!(event.to_description(), "M->");
}

#[test]
fn keysym_ctrl_uppercase_without_shift_treats_caps_lock_as_unshifted() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event('F' as u32, RENDER_CTRL_MASK).unwrap();
    assert_eq!(event.key, Key::Char('f'));
    assert!(event.modifiers.ctrl);
    assert!(!event.modifiers.shift);
    assert_eq!(event.to_description(), "C-f");
}

#[test]
fn keysym_shift_space_preserves_gnu_distinction() {
    crate::test_utils::init_test_tracing();
    let event = keysym_to_key_event(' ' as u32, RENDER_SHIFT_MASK).unwrap();
    assert_eq!(event.key, Key::Char(' '));
    assert!(event.modifiers.shift);
    assert_eq!(event.to_description(), "S-SPC");
}

#[test]
fn render_modifiers_helper_matches_transport_bit_layout() {
    crate::test_utils::init_test_tracing();
    let mods =
        render_modifiers_to_modifiers(RENDER_SHIFT_MASK | RENDER_CTRL_MASK | RENDER_META_MASK);
    assert!(mods.shift);
    assert!(mods.ctrl);
    assert!(mods.meta);
    assert!(!mods.super_);
    assert!(!mods.hyper);
}

#[test]
fn render_key_transport_drops_key_releases() {
    crate::test_utils::init_test_tracing();
    assert!(
        render_key_transport_to_input_event(FrontendKey::Keysym(XK_RETURN), 0, false, 0).is_none()
    );
}

#[test]
fn read_key_sequence_with_timeout_returns_nil_like_gnu() {
    // GNU parity (oracle divergence cx429): in batch, with no input
    // arriving, a with-timeout timer must fire during read-key-sequence's
    // wait and throw out of it, so the form returns nil - not an empty key
    // sequence string. The evaluator here has no input receiver, which is
    // exactly the batch shape.
    crate::test_utils::init_test_tracing();
    // with-timeout is timer.el lisp, so this needs the bootstrapped runtime.
    let mut eval = create_bootstrap_evaluator_cached().expect("bootstrap evaluator");
    let result = eval
        .eval_str_each(
            "(condition-case e
                 (with-timeout (0.01) (read-key-sequence \"test: \"))
               (error (car e)))",
        )
        .pop()
        .expect("one form")
        .expect("evaluation succeeds");
    assert!(
        result.is_nil(),
        "expected nil from timed-out read-key-sequence, got {}",
        crate::emacs_core::print::print_value(&result)
    );
}

#[test]
fn fresh_character_events_go_through_keyboard_translate_table_like_gnu() {
    // GNU `read_char' translates a freshly read character through
    // `keyboard-translate-table' (src/keyboard.c:3149-3163) before the key
    // sequence layer sees it. That is the mechanism
    // `normal-erase-is-backspace-mode' uses on a ^H-erase terminal: it
    // key-translates C-h to DEL (lisp/simple.el:11178), so the 0x08 the
    // Backspace key sends must arrive as 127 (DIVERGENCES.md entry 67).
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();

    // No table: the event passes through unchanged.
    assert_eq!(
        eval.translate_fresh_character_event(Value::fixnum(8)),
        Value::fixnum(8)
    );

    eval.eval_str_each(
        "(progn (setq keyboard-translate-table
                      (make-char-table 'keyboard-translate-table nil))
                (aset keyboard-translate-table 8 127)
                (aset keyboard-translate-table 127 4))",
    )
    .pop()
    .expect("one form")
    .expect("table setup succeeds");

    assert_eq!(
        eval.translate_fresh_character_event(Value::fixnum(8)),
        Value::fixnum(127),
        "C-h must translate to DEL"
    );
    assert_eq!(
        eval.translate_fresh_character_event(Value::fixnum(127)),
        Value::fixnum(4),
        "DEL must translate to C-d"
    );
    // nil entries mean no translation, and non-character events are left
    // alone entirely.
    assert_eq!(
        eval.translate_fresh_character_event(Value::fixnum(i64::from(b'a'))),
        Value::fixnum(i64::from(b'a'))
    );
    assert_eq!(
        eval.translate_fresh_character_event(Value::symbol("f1")),
        Value::symbol("f1")
    );
}

/// GNU's `buffer_posn_from_coords` opens with `Fset_buffer (w->contents)` and
/// walks from `w->start` (src/dispnew.c), so a mouse posn's buffer position is
/// always a position in the window's *own* buffer.
///
/// An inactive mini-window is the one place where those can come apart here:
/// GNU displays the echo area by temporarily swapping `w->contents` for
/// ` *Echo Area 0*` inside `with_echo_area_buffer` (src/xdisp.c) and restoring
/// it on unwind, while this port renders the echo buffer through the live
/// mini-window and publishes the resulting rows as geometry only -- "its
/// geometry must remain available to rendering and hit testing, but it must
/// never become evidence about the live minibuffer"
/// ([`crate::window::WindowPresentationSnapshot`]).  The renderer's hit index
/// is built from that geometry, so the text position it reports for a hover
/// over a displayed message is a position in the echo buffer, and the window
/// it names is still bound to the empty ` *Minibuf-0*`.
#[test]
fn presented_mouse_position_over_the_inactive_echo_area_reports_the_mini_windows_own_point() {
    use crate::window::{
        PresentedWindowRegions, WindowDisplaySnapshot, WindowPresentationSnapshot,
    };
    use neomacs_display_protocol::{
        DisplayWindowId, FrameRect, PresentationId, PresentedHitIndex, PresentedHitQuery,
        PresentedHitRegion, PresentedRegionKind, PresentedTextPosition, Rect,
    };

    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("echo-area-posn");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("echo-area-posn", 2560, 600, buffer);
    let minibuffer_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .minibuffer_window
        .expect("frame minibuffer window");
    // The inactive mini-window stays bound to the empty ` *Minibuf-0*`.
    let minibuffer_buffer = eval.buffer_manager_mut().create_buffer(" *Minibuf-0*");
    let minibuffer_point_max = eval
        .buffer_manager()
        .get(minibuffer_buffer)
        .expect("minibuffer buffer")
        .point_max_lisp_char_pos()
        .as_i64();
    assert_eq!(
        minibuffer_point_max, 1,
        "an inactive minibuffer holds no text"
    );

    let presentation = PresentationId::new(3);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame
            .find_window_mut(minibuffer_window)
            .expect("minibuffer window")
            .set_buffer(minibuffer_buffer);
        frame.set_window_system(Some(Value::symbol("neo")));
        // The echo-area walk publishes its rows as geometry only, exactly as
        // `mark_inactive_echo_snapshot_geometry_only` does in redisplay.
        frame
            .prepare_display_presentation(
                crate::window::geometry::PresentationId::new(3),
                vec![WindowPresentationSnapshot::geometry_only(
                    WindowDisplaySnapshot {
                        point_rows: None,
                        window_id: minibuffer_window,
                        regions: PresentedWindowRegions {
                            outer: Rect::new(0.0, 584.0, 2560.0, 16.0),
                            text_body: Rect::new(0.0, 584.0, 2560.0, 16.0),
                            ..Default::default()
                        },
                        regions_materialized: true,
                        ..Default::default()
                    },
                )],
            )
            .expect("prepare echo-area geometry");
        frame
            .activate_display_presentation(crate::window::geometry::PresentationId::new(3))
            .expect("activate echo-area geometry");
    }

    // The renderer's hit for the end of a 120-column echo-area message.
    let protocol_window = DisplayWindowId::new(minibuffer_window.0 as i64);
    let hit = PresentedHitIndex::from_parts(
        presentation,
        vec![PresentedHitRegion::new(
            Some(protocol_window),
            PresentedRegionKind::TextBody,
            FrameRect::new(0.0, 584.0, 2560.0, 16.0).unwrap(),
            0,
        )],
        vec![PresentedTextPosition::new(
            protocol_window,
            FrameRect::new(1230.0, 586.0, 2524.0, 22.0).unwrap(),
            121,
            0,
            120,
        )],
    )
    .unwrap()
    .resolve(PresentedHitQuery::new(settled_point(
        presentation,
        1230.0,
        586.0,
    )))
    .unwrap();
    eval.command_loop_mut()
        .keyboard
        .kboard
        .presented_mouse_observation = Some(PresentedMouseObservation {
        presentation: 3,
        hit,
        x: 1230.0,
        y: 586.0,
        frame_id: frame_id.0,
    });

    let position = crate::emacs_core::Context::make_mouse_position(
        1230.0,
        586.0,
        frame_id.0,
        observe_platform_now(),
        &eval,
    );
    let parts = neovm_value::value::list_to_vec(&position).expect("position");

    assert_eq!(parts[0], Value::make_window(minibuffer_window.0));
    assert_eq!(
        parts[5],
        Value::fixnum(1),
        "the posn must name a position in the mini-window's own buffer"
    );
}

/// Geometry-only echo-area rows describe a transient echo buffer, not the
/// live buffer owned by the minibuffer window.  A renderer text hit therefore
/// cannot be used to look up semantic help in that live buffer, even when the
/// numeric position happens to be valid there.
#[test]
fn geometry_only_echo_area_hit_cannot_publish_live_minibuffer_help_echo() {
    use crate::window::{
        PresentedWindowRegions, WindowDisplaySnapshot, WindowPresentationSnapshot,
    };
    use neomacs_display_protocol::{
        DisplayWindowId, FrameRect, PresentationId, PresentedHitIndex, PresentedHitQuery,
        PresentedHitRegion, PresentedRegionKind, PresentedTextPosition, Rect,
    };

    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("echo-help-frame");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("echo-help-frame", 400, 120, buffer);
    let minibuffer_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .minibuffer_window
        .expect("frame minibuffer window");
    let minibuffer_buffer = eval
        .buffer_manager_mut()
        .create_buffer(" *Minibuf-help-evidence*");
    eval.buffer_manager_mut().set_current(minibuffer_buffer);
    eval.buffer_manager_mut()
        .get_mut(minibuffer_buffer)
        .expect("minibuffer buffer")
        .insert("abcdefghij");
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(7),
        Value::fixnum(8),
        Value::symbol("help-echo"),
        Value::string("unrelated live minibuffer help"),
        Value::NIL,
    )
    .expect("seed unrelated live-buffer help");

    let presentation = PresentationId::new(4);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame
            .find_window_mut(minibuffer_window)
            .expect("minibuffer window")
            .set_buffer(minibuffer_buffer);
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_display_presentation(
                crate::window::geometry::PresentationId::new(4),
                vec![WindowPresentationSnapshot::geometry_only(
                    WindowDisplaySnapshot {
                        point_rows: None,
                        window_id: minibuffer_window,
                        regions: PresentedWindowRegions {
                            outer: Rect::new(0.0, 104.0, 400.0, 16.0),
                            text_body: Rect::new(0.0, 104.0, 400.0, 16.0),
                            ..Default::default()
                        },
                        regions_materialized: true,
                        ..Default::default()
                    },
                )],
            )
            .expect("prepare echo-area geometry");
        frame
            .activate_display_presentation(crate::window::geometry::PresentationId::new(4))
            .expect("activate echo-area geometry");
    }

    let protocol_window = DisplayWindowId::new(minibuffer_window.0 as i64);
    let hit = PresentedHitIndex::from_parts(
        presentation,
        vec![PresentedHitRegion::new(
            Some(protocol_window),
            PresentedRegionKind::TextBody,
            FrameRect::new(0.0, 104.0, 400.0, 16.0).unwrap(),
            0,
        )],
        vec![PresentedTextPosition::new(
            protocol_window,
            FrameRect::new(48.0, 104.0, 8.0, 16.0).unwrap(),
            7,
            0,
            6,
        )],
    )
    .unwrap()
    .resolve(PresentedHitQuery::new(settled_point(
        presentation,
        52.0,
        112.0,
    )))
    .unwrap();
    eval.command_loop_mut()
        .keyboard
        .kboard
        .presented_mouse_observation = Some(PresentedMouseObservation {
        presentation: 4,
        hit,
        x: 52.0,
        y: 112.0,
        frame_id: frame_id.0,
    });

    assert!(
        eval.resolve_text_area_help_echo_event(frame_id, 52, 112)
            .is_none(),
        "geometry-only positions must never become live-buffer help evidence"
    );
}

// ---------------------------------------------------------------------------
// keysym_to_key_event — the keysym bands
//
// A keysym is not a character: XK_F13 is 0xffca and U+FFCA is a halfwidth
// hangul letter, the same number in two different domains.  GNU classifies by
// range first (IsFunctionKey, IsMiscFunctionKey, …) and names what is left
// (keyboard.c modify_event_symbol), and at no point is a key dropped for being
// unlisted.
// ---------------------------------------------------------------------------

/// The F block is contiguous — XK_F1 is 0xffbe, XK_F35 is 0xffe0 — so F13 and
/// above are ordinary function keys, not an allow-list edge.
#[test]
fn keysym_to_key_event_covers_the_f_key_block() {
    crate::test_utils::init_test_tracing();
    for (keysym, name) in [
        (0xffbe_u32, "f1"),
        (0xffc9, "f12"),
        (0xffca, "f13"),
        (0xffd5, "f24"),
        (0xffd6, "f25"),
        (0xffe0, "f35"),
    ] {
        let event = keysym_to_key_event(keysym, 0).unwrap_or_else(|| panic!("{keysym:#x}"));
        match event.key {
            Key::Named(NamedKey::F(n)) => assert_eq!(format!("f{n}"), name),
            other => panic!("{keysym:#x} became {other:?}"),
        }
    }
}

/// The misc-function block is a named-key block, not text: 0xff65-0xff69 are
/// Undo, Redo, Menu, Find and Cancel, spelled the way GNU spells them.
#[test]
fn keysym_to_key_event_names_the_misc_function_block() {
    crate::test_utils::init_test_tracing();
    for (keysym, name) in [
        (0xff65_u32, "undo"),
        (0xff66, "redo"),
        (0xff67, "menu"),
        (0xff68, "find"),
        (0xff69, "cancel"),
    ] {
        let event = keysym_to_key_event(keysym, 0).unwrap_or_else(|| panic!("{keysym:#x}"));
        assert_eq!(
            event.key,
            Key::Function(name.to_string()),
            "{keysym:#x} must not become the character U+{:04X}",
            keysym
        );
    }
}

/// The XF86 block keeps its keysym spelling, which is what `(kbd "<XF86Back>")`
/// matches in GNU, and routes through GNU's `system-key-alist` tier.
#[test]
fn keysym_to_key_event_names_the_xf86_block() {
    crate::test_utils::init_test_tracing();
    for (keysym, name) in [
        (0x1008ff26_u32, "XF86Back"),
        (0x1008ff27, "XF86Forward"),
        (0x1008ff57, "XF86Copy"),
        (0x1008ff58, "XF86Cut"),
        (0x1008ff6d, "XF86Paste"),
        (0x1008ff14, "XF86AudioPlay"),
    ] {
        let event = keysym_to_key_event(keysym, 0).unwrap_or_else(|| panic!("{keysym:#x}"));
        assert_eq!(
            event.key,
            Key::SystemKeysym {
                keysym,
                fallback_name: std::borrow::Cow::Borrowed(name),
            }
        );
        assert_eq!(event.to_emacs_event_value(), Value::symbol(name));
    }
}

/// The standard block is named from GNU's own tables, not by lowercasing the
/// X11 name — `XK_Henkan_Mode` is `henkan`, `XK_Kana_Lock` is `kana-lock` —
/// which is what `(kbd "<henkan>")` binds.  The 3270 block and holes in the
/// `0xff00` table route through GNU's `system-key-alist` tier (`0xfd0e` is
/// `3270_Attn`, `0xff14` is `Scroll_Lock`), and the character arm must not see
/// them at all.
#[test]
fn keysym_to_key_event_names_the_ime_and_3270_blocks() {
    crate::test_utils::init_test_tracing();
    for (keysym, name) in [
        (0xff23_u32, "henkan"),
        (0xff22, "muhenkan"),
        (0xff2d, "kana-lock"),
        (0xff2f, "eisu-shift"),
        (0xff27, "hiragana-katakana"),
    ] {
        let event = keysym_to_key_event(keysym, 0).unwrap_or_else(|| panic!("{keysym:#x}"));
        assert_eq!(event.key, Key::Function(name.to_string()), "{keysym:#x}");
    }
    for (keysym, name) in [
        (0xff14_u32, "Scroll_Lock"),
        (0xfd0e, "3270_Attn"),
        (0xfd06, "3270_EraseEOF"),
    ] {
        let event = keysym_to_key_event(keysym, 0).unwrap_or_else(|| panic!("{keysym:#x}"));
        assert_eq!(
            event.key,
            Key::SystemKeysym {
                keysym,
                fallback_name: std::borrow::Cow::Borrowed(name),
            },
            "{keysym:#x}"
        );
        assert_eq!(event.to_emacs_event_value(), Value::symbol(name));
    }
    // Read as a code point the same number is a printable Arabic scalar, which
    // is exactly the confusion this test exists to keep out of the pipeline.
    assert!(char::from_u32(0xfd0e).is_some_and(|ch| !ch.is_control()));
}

/// Modifier keysyms are state, not keystrokes: the frontend reports them
/// through `ModifiersChanged`.
#[test]
fn keysym_to_key_event_suppresses_modifier_keysyms() {
    crate::test_utils::init_test_tracing();
    for keysym in [0xffe1_u32, 0xffe3, 0xffe4, 0xffe7, 0xffee] {
        assert!(
            keysym_to_key_event(keysym, 0).is_none(),
            "{keysym:#x} is a modifier"
        );
    }
}

/// A native key winit could not name keeps a platform-scoped identity rather
/// than becoming nothing at all.
#[test]
fn keysym_to_key_event_names_reserved_native_bands() {
    crate::test_utils::init_test_tracing();
    for (keysym, name) in [
        (native_key_macos(0x24), "mac-36"),
        (native_key_windows(0x5d), "win-93"),
        (native_key_android(4), "android-4"),
    ] {
        let event = keysym_to_key_event(keysym, 0).unwrap_or_else(|| panic!("{keysym:#x}"));
        assert_eq!(event.key, Key::Function(name.to_string()));
    }
}

/// A keysym libX11 never named is still named after its number, the way
/// GNU's last resort spells `key-N`, while remaining overridable through
/// `system-key-alist`.
#[test]
fn keysym_to_key_event_synthesizes_a_name_for_an_unnamed_keysym() {
    crate::test_utils::init_test_tracing();
    // 0x10081000 sits in X11's vendor space (bit 28) but names nothing in
    // libX11, so the last resort names it after its number.
    let event = keysym_to_key_event(0x10081000, 0).expect("vendor keysym");
    assert_eq!(
        event.key,
        Key::SystemKeysym {
            keysym: 0x10081000,
            fallback_name: std::borrow::Cow::Owned("key-268963840".to_string()),
        }
    );
    assert_eq!(event.to_emacs_event_value(), Value::symbol("key-268963840"));
}

/// GNU `modify_event_symbol` (`src/keyboard.c:7749-7807`) masks the vendor bit
/// (`keysym & 0xffffff`) and checks `system-key-alist` before falling back to
/// `XKeysymToString` / `key-N`. Fixed-table keys (`lispy_function_keys` and
/// `iso_lispy_function_keys`) never consult `system-key-alist`.
#[test]
fn system_key_alist_overrides_system_keysyms_and_skips_fixed_tables() {
    crate::test_utils::init_test_tracing();

    // X.Org default from `vendor-specific-keysyms`: `((65280 . remove))`
    // maps DEC `DRemove` (0x1000ff00, masked 0x00ff00 = 65280) to `remove`
    // and preserves modifiers (`C-remove`).
    let xorg_alist = Value::list(vec![Value::cons(
        Value::fixnum(0x00ff00),
        Value::symbol("remove"),
    )]);
    let dremove = keysym_to_key_event(0x1000ff00, 0).expect("DRemove");
    assert_eq!(
        dremove.to_emacs_event_value_with_system_key_alist(xorg_alist),
        Value::symbol("remove")
    );
    assert_eq!(
        dremove.to_emacs_event_value_with_system_key_alist(Value::NIL),
        Value::symbol("DRemove")
    );
    let ctrl_dremove = keysym_to_key_event(
        0x1000ff00,
        crate::emacs_core::eval::keyboard::RENDER_CTRL_MASK,
    )
    .expect("C-DRemove");
    assert_eq!(
        ctrl_dremove.to_emacs_event_value_with_system_key_alist(xorg_alist),
        Value::symbol("C-remove")
    );

    // An entry whose cdr is `nil` falls through to the libX11 fallback name
    // (GNU `Fcdr_safe(Fassq(...))` returning `Qnil`).
    let nil_cdr_alist = Value::list(vec![Value::cons(Value::fixnum(0x00ff00), Value::NIL)]);
    assert_eq!(
        dremove.to_emacs_event_value_with_system_key_alist(nil_cdr_alist),
        Value::symbol("DRemove")
    );

    // Full finite alists beyond 4096 entries are searched completely, and
    // circular alists terminate cleanly with the fallback name.
    let mut long_entries: Vec<Value> = (0..5000)
        .map(|i| Value::cons(Value::fixnum(1000 + i), Value::symbol("other")))
        .collect();
    long_entries.push(Value::cons(
        Value::fixnum(0x00ff00),
        Value::symbol("remove"),
    ));
    let long_alist = Value::list(long_entries);
    assert_eq!(
        dremove.to_emacs_event_value_with_system_key_alist(long_alist),
        Value::symbol("remove")
    );
    // Repeated equal entries in a finite alist must NOT trip cycle detection
    // (cycle detection compares cons cell identity, not structural equality).
    let repeated_alist = Value::list(vec![
        Value::cons(Value::fixnum(1), Value::symbol("other")),
        Value::cons(Value::fixnum(1), Value::symbol("other")),
        Value::cons(Value::fixnum(1), Value::symbol("other")),
        Value::cons(Value::fixnum(0x00ff00), Value::symbol("remove")),
    ]);
    assert_eq!(
        dremove.to_emacs_event_value_with_system_key_alist(repeated_alist),
        Value::symbol("remove")
    );
    let cyclic_alist = Value::cons(
        Value::cons(Value::fixnum(1), Value::symbol("other")),
        Value::NIL,
    );
    cyclic_alist.set_cdr(cyclic_alist);
    assert_eq!(
        dremove.to_emacs_event_value_with_system_key_alist(cyclic_alist),
        Value::symbol("DRemove")
    );

    // HP (`0x1000ff6c` & 0xffffff = 65388 -> `reset`) and Sun (`0x1005ff70` &
    // 0xffffff = 393072 -> `props`) vendor overrides.
    let hp_sun_alist = Value::list(vec![
        Value::cons(Value::fixnum(65388), Value::symbol("reset")),
        Value::cons(Value::fixnum(393072), Value::symbol("props")),
        Value::cons(Value::fixnum(0x081000), Value::symbol("custom-vendor")),
        // Must be ignored for fixed-table keys `undo` (0xff65) and `iso-lefttab` (0xfe20).
        Value::cons(Value::fixnum(0xff65), Value::symbol("hijacked-undo")),
        Value::cons(Value::fixnum(0xfe20), Value::symbol("hijacked-lefttab")),
    ]);
    assert_eq!(
        keysym_to_key_event(0x1000ff6c, 0)
            .unwrap()
            .to_emacs_event_value_with_system_key_alist(hp_sun_alist),
        Value::symbol("reset")
    );
    assert_eq!(
        keysym_to_key_event(0x1000ff6c, 0)
            .unwrap()
            .to_emacs_event_value_with_system_key_alist(Value::NIL),
        Value::symbol("hpReset")
    );
    assert_eq!(
        keysym_to_key_event(0x1005ff70, 0)
            .unwrap()
            .to_emacs_event_value_with_system_key_alist(hp_sun_alist),
        Value::symbol("props")
    );
    assert_eq!(
        keysym_to_key_event(0x1005ff70, 0)
            .unwrap()
            .to_emacs_event_value_with_system_key_alist(Value::NIL),
        Value::symbol("SunProps")
    );
    assert_eq!(
        keysym_to_key_event(0x10081000, 0)
            .unwrap()
            .to_emacs_event_value_with_system_key_alist(hp_sun_alist),
        Value::symbol("custom-vendor")
    );
    assert_eq!(
        keysym_to_key_event(0xff65, 0)
            .unwrap()
            .to_emacs_event_value_with_system_key_alist(hp_sun_alist),
        Value::symbol("undo")
    );
    assert_eq!(
        keysym_to_key_event(0xfe20, 0)
            .unwrap()
            .to_emacs_event_value_with_system_key_alist(hp_sun_alist),
        Value::symbol("iso-lefttab")
    );

    // End-to-end through `read_char` with `system-key-alist` set on the evaluator.
    let mut eval = crate::test_utils::new_context();
    eval.set_variable("system-key-alist", xorg_alist);
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::key_press(dremove.clone()));
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        Some(Value::symbol("remove"))
    );
    eval.set_variable("system-key-alist", Value::NIL);
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::key_press(dremove));
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        Some(Value::symbol("DRemove"))
    );
}

/// Issue #442: the NS modifier policy can cook Option to `alt', and the
/// transport carries it as RENDER_ALT_MASK; the cooked lisp event must be
/// `A-x' (KEY_CHAR_ALT | ?x), never plain text.
#[test]
fn alt_transport_cooks_the_alt_bit_like_gnu() {
    let event = crate::emacs_core::eval::keyboard::keysym_to_key_event(
        'x' as u32,
        crate::emacs_core::eval::keyboard::RENDER_ALT_MASK,
    )
    .expect("A-x transport event");
    let value = event.to_emacs_event_value();
    let expected = keyboard::pure::KEY_CHAR_ALT | ('x' as i64);
    assert_eq!(
        value,
        Value::fixnum(expected),
        "Option cooked to alt must arrive as A-x"
    );
    assert_eq!(
        crate::emacs_core::eval::keyboard::KeyEvent::to_description(
            &crate::emacs_core::eval::keyboard::KeyEvent::char_with_mods(
                'x',
                crate::emacs_core::eval::keyboard::Modifiers {
                    alt: true,
                    ..Default::default()
                },
            )
        ),
        "A-x"
    );
}

#[test]
fn display_idle_maintenance_yields_to_input_and_avoids_nested_or_timed_reads() {
    let mut eval = crate::test_utils::new_context();
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = calls.clone();
    eval.display_idle_maintenance_fn = Some(Box::new(move |_| {
        observed.set(observed.get() + 1);
        DisplayMaintenanceOutcome {
            next_wake: Some(std::time::Duration::from_millis(1)),
            publication: DisplayMaintenancePublication::Idle,
        }
    }));
    assert!(
        eval.display_idle_maintenance_deadline(false, false)
            .expect("untimed nested read")
            .is_none()
    );
    assert!(
        eval.display_idle_maintenance_deadline(true, true)
            .expect("timed command read")
            .is_none()
    );
    assert_eq!(calls.get(), 0);
    assert!(
        eval.display_idle_maintenance_deadline(true, false)
            .expect("idle command read")
            .is_some()
    );
    assert_eq!(calls.get(), 1);
    let sender = HostInputPublisher::install(&mut eval);

    sender
        .send(InputEvent::Focus {
            focused: true,
            emacs_frame_id: 0,
        })
        .unwrap();
    assert!(
        eval.display_idle_maintenance_deadline(true, false)
            .expect("command read with pending input")
            .is_none()
    );
    assert_eq!(calls.get(), 1);
    assert!(eval.display_idle_maintenance_fn.is_some());
}

/// Issue #458: text retains its domain even where its number names a key.
#[test]
fn character_transport_preserves_fullwidth_and_halfwidth_text() {
    for character in "，（）；－ｦￊ\u{fd0e}中あ한😀".chars() {
        let event =
            render_key_transport_to_input_event(FrontendKey::Character(character), 0, true, 42)
                .unwrap();
        assert!(
            matches!(event, InputEvent::KeyPress { key, emacs_frame_id: 42 }
            if key == KeyEvent::char(character)),
            "{character:?}"
        );
    }
    assert!(
        render_key_transport_to_input_event(FrontendKey::Character('，'), 0, false, 42,).is_none()
    );
}

#[test]
fn character_and_keysym_transport_keep_colliding_values_distinct() {
    for (character, keysym, expected) in [
        ('（', XK_BACKSPACE, Key::Named(NamedKey::Backspace)),
        ('）', XK_TAB, Key::Named(NamedKey::Tab)),
        ('－', XK_RETURN, Key::Named(NamedKey::Return)),
        ('；', XK_ESCAPE, Key::Named(NamedKey::Escape)),
        ('ￊ', 0xffca, Key::Named(NamedKey::F(13))),
        ('ｦ', 0xff66, Key::Function("redo".into())),
        (
            '\u{fd0e}',
            0xfd0e,
            Key::SystemKeysym {
                keysym: 0xfd0e,
                fallback_name: std::borrow::Cow::Borrowed("3270_Attn"),
            },
        ),
    ] {
        assert!(matches!(render_key_transport_to_input_event(
            FrontendKey::Keysym(keysym), 0, true, 7,
        ), Some(InputEvent::KeyPress { key, emacs_frame_id: 7 }) if key.key == expected));
        assert!(matches!(render_key_transport_to_input_event(
            FrontendKey::Character(character), RENDER_META_MASK, true, 7,
        ), Some(InputEvent::KeyPress { key, emacs_frame_id: 7 })
            if key == KeyEvent::char_with_mods(character, Modifiers::meta())));
    }
}

// GNU keyboard.c starts/stops idle only for an unbounded read (no end_time).
#[test]
fn timed_read_preserves_existing_idle_epoch_at_immediate_timeout() {
    let mut eval = crate::test_utils::new_context();
    eval.timer_start_idle();
    let epoch = eval.command_loop().idle_start_time_for_test();
    assert!(epoch.is_some());
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        None
    );
    assert_eq!(eval.command_loop().idle_start_time_for_test(), epoch);
}

#[test]
fn timed_read_preserves_existing_idle_epoch_after_wait_timeout() {
    let mut eval = crate::test_utils::new_context();
    let _sender = HostInputPublisher::install(&mut eval);

    eval.timer_start_idle();
    let epoch = eval.command_loop().idle_start_time_for_test();
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::from_millis(5)))
            .unwrap(),
        None
    );
    assert_eq!(eval.command_loop().idle_start_time_for_test(), epoch);
}

#[test]
fn timed_read_preserves_existing_idle_epoch_when_input_arrives() {
    let mut eval = crate::test_utils::new_context();
    eval.timer_start_idle();
    let epoch = eval.command_loop().idle_start_time_for_test();
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::key_press(KeyEvent::char('x')));
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        Some(Value::fixnum('x' as i64))
    );
    assert_eq!(eval.command_loop().idle_start_time_for_test(), epoch);
}

#[test]
fn timed_read_does_not_start_idle_epoch() {
    let mut eval = crate::test_utils::new_context();
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        None
    );
    assert!(eval.command_loop().idle_start_time_for_test().is_none());
}

#[test]
fn unbounded_read_stops_idle_epoch_when_input_arrives() {
    let mut eval = crate::test_utils::new_context();
    eval.timer_start_idle();
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::key_press(KeyEvent::char('x')));
    assert_eq!(
        eval.read_char_with_timeout(None).unwrap(),
        Some(Value::fixnum('x' as i64))
    );
    assert!(eval.command_loop().idle_start_time_for_test().is_none());
}

#[test]
fn timed_read_does_not_resume_previous_idle_epoch_for_ignored_mouse_motion() {
    let mut eval = crate::test_utils::new_context();
    eval.timer_start_idle();
    eval.timer_stop_idle();
    assert!(
        eval.command_loop()
            .last_idle_start_time_for_test()
            .is_some()
    );
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::MouseMove {
            x: 0.0,
            y: 0.0,
            modifiers: Modifiers::default(),
            target_frame_id: 0,
            time: observe_platform_now(),
        });
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        None
    );
    assert!(eval.command_loop().idle_start_time_for_test().is_none());
}

#[test]
fn timed_read_preserves_idle_epoch_while_servicing_async_special_input() {
    let mut eval = crate::test_utils::new_context();
    eval.eval_str(
        r#"(setq vm-test-surface-error nil
                neomacs-surface-error-functions
                (list (lambda (id error)
                        (setq vm-test-surface-error (list id error)))))"#,
    )
    .expect("install observable surface-error hook");
    let sender = HostInputPublisher::install(&mut eval);
    let _sender_keepalive = sender.clone();

    let (release, released) = crossbeam_channel::bounded(0);
    let (delivered, delivery) = crossbeam_channel::bounded(0);
    let worker = std::thread::spawn(move || {
        released
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("first redisplay releases delivery after the initial input drain");
        sender
            .send(InputEvent::SurfaceCreateFailed {
                id: 7,
                error: "async failure".into(),
            })
            .expect("deliver special input");
        sender
            .send(InputEvent::key_press(KeyEvent::char('x')))
            .expect("deliver the key that completes the read");
        delivered.send(()).expect("acknowledge queued delivery");
    });
    let mut release = Some(release);
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |_| {
        if let Some(release) = release.take() {
            // Synchronize with actual delivery rather than racing a sleep
            // against the read timeout. This guarantees delivery after the
            // initial input drain, without claiming an OS blocking boundary.
            release.send(()).expect("release async input worker");
            delivery
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("worker queued input before the read continues");
        }
    }));
    eval.timer_start_idle();
    let epoch = eval.command_loop().idle_start_time_for_test();
    let result = eval.read_char_with_timeout(Some(std::time::Duration::from_secs(1)));
    worker.join().expect("async input worker finishes");
    assert_eq!(result.unwrap(), Some(Value::fixnum('x' as i64)));
    assert_eq!(
        eval.eval_str(r#"(equal vm-test-surface-error '(7 "async failure"))"#)
            .expect("inspect the handler's recorded arguments"),
        Value::T,
        "the special event must invoke its Lisp handler with the delivered arguments",
    );
    assert_eq!(eval.command_loop().idle_start_time_for_test(), epoch);
}

#[test]
fn timed_read_expired_deadline_still_runs_preliminary_redisplay() {
    let mut eval = crate::test_utils::new_context();
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = std::rc::Rc::clone(&calls);
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |_| {
        observed.set(observed.get() + 1)
    }));

    // A zero timeout expires before the initial drain, without relying on
    // scheduling or adding a test hook to the production wait path.
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        None
    );
    assert_eq!(calls.get(), 1, "preliminary redisplay precedes timeout");
}

#[test]
fn timed_read_expired_deadline_services_preliminary_redisplay_input() {
    let mut eval = crate::test_utils::new_context();
    eval.eval_str(
        r#"(setq vm-test-surface-error nil
                neomacs-surface-error-functions
                (list (lambda (id error)
                        (setq vm-test-surface-error (list id error)))))"#,
    )
    .unwrap();
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        eval.command_loop_mut()
            .keyboard
            .pending_input_events
            .push_back(InputEvent::SurfaceCreateFailed {
                id: 7,
                error: "expired read".into(),
            });
    }));
    eval.timer_start_idle();
    let epoch = eval.command_loop().idle_start_time_for_test();
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        None
    );
    assert_eq!(
        eval.eval_str(r#"(equal vm-test-surface-error '(7 "expired read"))"#)
            .unwrap(),
        Value::T,
        "input-wait service must handle the redisplay event before timeout"
    );
    assert_eq!(eval.command_loop().idle_start_time_for_test(), epoch);
}

#[test]
fn timed_read_expired_deadline_pending_input_skips_preliminary_redisplay() {
    // GNU `read_char` (`src/keyboard.c:2705-2711`, `:3424`):
    // `while (!(input_pending && input_was_pending))` performs one feedback
    // redisplay on the first read while `input_was_pending` is false, then
    // skips preliminary redisplay on subsequent reads while input stays
    // pending (`input_pending && input_was_pending`).
    let mut eval = crate::test_utils::new_context();
    let calls = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let observed = std::rc::Rc::clone(&calls);
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |_| {
        observed.set(observed.get() + 1);
    }));
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::key_press(KeyEvent::char('x')));
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::key_press(KeyEvent::char('y')));
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        Some(Value::fixnum('x' as i64))
    );
    assert_eq!(
        calls.get(),
        1,
        "first pending-input read performs GNU's one feedback redisplay"
    );
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        Some(Value::fixnum('y' as i64))
    );
    assert_eq!(
        calls.get(),
        1,
        "sustained pending input (`input_was_pending`) must skip preliminary redisplay"
    );
}

#[test]
fn timed_read_expired_deadline_respects_inhibit_redisplay() {
    let mut eval = crate::test_utils::new_context();
    eval.eval_str("(setq inhibit-redisplay t)").unwrap();
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|_| {
        panic!("redisplay must remain inhibited")
    }));
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
            .unwrap(),
        None
    );
}

#[test]
fn timed_read_preserves_idle_epoch_during_preliminary_redisplay_service() {
    let mut eval = crate::test_utils::new_context();
    let queued = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = std::rc::Rc::clone(&queued);
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        if !observed.replace(true) {
            eval.command_loop_mut()
                .keyboard
                .pending_input_events
                .push_back(InputEvent::SurfaceCreateFailed {
                    id: 0,
                    error: "redisplay test failure".into(),
                });
        }
    }));
    eval.timer_start_idle();
    let epoch = eval.command_loop().idle_start_time_for_test();
    assert_eq!(
        eval.read_char_with_timeout(Some(std::time::Duration::from_millis(5)))
            .unwrap(),
        None
    );
    assert!(
        queued.get(),
        "redisplay must enqueue the special event after the initial input drain"
    );
    assert_eq!(eval.command_loop().idle_start_time_for_test(), epoch);
}
fn mouse_left_press(
    eval: &mut crate::emacs_core::eval::Context,
    frame_id: crate::window::FrameId,
    x: f32,
    y: f32,
) -> Value {
    eval.handle_read_char_input_event(
        InputEvent::MousePress {
            button: MouseButton::Left,
            x,
            y,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: observe_platform_now(),
        },
        TtyInputDecoding::KeyboardCodingSystem,
    )
    .unwrap()
    .expect("a mouse press produces a Lisp event")
}

fn mouse_left_release(
    eval: &mut crate::emacs_core::eval::Context,
    frame_id: crate::window::FrameId,
    x: f32,
    y: f32,
) -> Option<Value> {
    eval.handle_read_char_input_event(
        InputEvent::MouseRelease {
            button: MouseButton::Left,
            x,
            y,
            target_frame_id: frame_id.0,
            modifiers: Modifiers::none(),
            time: observe_platform_now(),
        },
        TtyInputDecoding::KeyboardCodingSystem,
    )
    .unwrap()
}

/// GNU `make_lispy_event` returns `list3 (head, start_pos, position)` for a
/// drag (`src/keyboard.c:6739-6741`); START is the copied down position, so
/// `mouse-set-region` receives the dragged range rather than an empty one.
#[test]
fn a_drag_release_carries_the_press_and_release_positions_like_gnu() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    let press = mouse_left_press(&mut eval, frame_id, 22.0, 12.0);
    let press_position =
        neovm_value::value::list_to_vec(&press).expect("a press event is a proper list")[1];
    let release =
        mouse_left_release(&mut eval, frame_id, 100.0, 12.0).expect("the drag release is an event");
    assert_eq!(release.cons_car(), Value::symbol("drag-mouse-1"));
    let slots = neovm_value::value::list_to_vec(&release).expect("a drag event is a proper list");
    assert_eq!(
        slots.len(),
        3,
        "GNU drag events are (HEAD START END), not (HEAD END)"
    );
    assert_eq!(
        slots[1], press_position,
        "START is the position of the matching down event"
    );
    assert_ne!(
        slots[2], press_position,
        "END is the release position, not the press position"
    );
}

/// GNU returns `list3 (head, position, count)` for a double/triple click
/// (`src/keyboard.c:6742-6745`), for both the down and the up event.
#[test]
fn a_double_click_event_carries_the_click_count_like_gnu() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    mouse_left_press(&mut eval, frame_id, 22.0, 12.0);
    mouse_left_release(&mut eval, frame_id, 22.0, 12.0);

    let second_press = mouse_left_press(&mut eval, frame_id, 22.0, 12.0);
    assert_eq!(
        second_press.cons_car(),
        Value::symbol("double-down-mouse-1")
    );
    let press_slots =
        neovm_value::value::list_to_vec(&second_press).expect("a double press is a proper list");
    assert_eq!(press_slots.len(), 3, "GNU double presses carry the count");
    assert_eq!(press_slots[2], Value::fixnum(2));

    let release = mouse_left_release(&mut eval, frame_id, 22.0, 12.0)
        .expect("the double release is an event");
    assert_eq!(release.cons_car(), Value::symbol("double-mouse-1"));
    let slots = neovm_value::value::list_to_vec(&release).expect("a double click is a proper list");
    assert_eq!(slots.len(), 3, "GNU double clicks carry the count");
    assert_eq!(slots[2], Value::fixnum(2));
}

/// What the mouse does in the tests below, MILLISECONDS after the first event.
#[derive(Clone, Copy)]
enum MouseAct {
    Press(f32),
    Release(f32),
    WheelUp,
    TouchpadUp,
}

fn mouse_act(
    eval: &mut crate::emacs_core::eval::Context,
    frame_id: crate::window::FrameId,
    act: MouseAct,
    modifiers: Modifiers,
    time: neomacs_display_protocol::frame_time::EventTime,
) -> Vec<Value> {
    let (button, y, target_frame_id) = (MouseButton::Left, 12.0, frame_id.0);
    let event = match act {
        MouseAct::Press(x) => InputEvent::MousePress {
            button,
            x,
            y,
            modifiers,
            target_frame_id,
            time,
        },
        MouseAct::Release(x) => InputEvent::MouseRelease {
            button,
            x,
            y,
            modifiers,
            target_frame_id,
            time,
        },
        MouseAct::WheelUp => InputEvent::MouseScroll {
            delta_x: 0.0,
            delta_y: 1.0,
            travel: None,
            x: 22.0,
            y,
            modifiers,
            target_frame_id,
            time,
        },
        MouseAct::TouchpadUp => InputEvent::PixelScroll {
            delta_x: 0.0,
            delta_y: 20.0,
            x: 22.0,
            y,
            modifiers,
            target_frame_id,
            time,
        },
    };
    let event = eval
        .handle_read_char_input_event(event, TtyInputDecoding::KeyboardCodingSystem)
        .unwrap()
        .expect("a Lisp event");
    neovm_value::value::list_to_vec(&event).expect("a mouse event is a list")
}

/// The heads of the events that ACTS make, each at its own time.
fn mouse_heads(setup: &str, acts: &[(u64, MouseAct)]) -> Vec<String> {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    eval.eval_str(setup).unwrap();
    let start = observe_platform_now();
    acts.iter()
        .map(|&(ms, act)| {
            let time = start.plus(std::time::Duration::from_millis(ms));
            let event = mouse_act(&mut eval, frame_id, act, Modifiers::none(), time);
            crate::emacs_core::print_value(&event[0])
        })
        .collect()
}

/// Events can wait in the queue while Lisp runs. GNU compares the times at
/// which the clicks were made (`button_down_time`, src/keyboard.c:6590-6598).
#[test]
fn slow_clicks_that_are_read_together_are_single_clicks() {
    use MouseAct::{Press, Release};
    let acts = [
        (0, Press(22.0)),
        (50, Release(22.0)),
        (900, Press(22.0)),
        (950, Release(22.0)),
    ];
    assert_eq!(
        mouse_heads("nil", &acts),
        ["down-mouse-1", "mouse-1", "down-mouse-1", "mouse-1"]
    );
    assert_eq!(
        mouse_heads("(setq double-click-time t)", &acts)[2..],
        ["double-down-mouse-1", "double-mouse-1"]
    );
    let fast = [(0, Press(22.0)), (5, Release(22.0)), (10, Press(22.0))];
    assert_eq!(
        mouse_heads("(setq double-click-time nil)", &fast)[2],
        "down-mouse-1"
    );
}

#[test]
fn the_fourth_click_in_a_row_is_triple_with_its_own_count() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    let start = observe_platform_now();
    let counts: Vec<_> = (0..4)
        .map(|n| {
            let time = start.plus(std::time::Duration::from_millis(100 * n));
            let press = MouseAct::Press(22.0);
            let event = mouse_act(&mut eval, frame_id, press, Modifiers::none(), time);
            let head = crate::emacs_core::print_value(&event[0]);
            (head, event.get(2).and_then(|count| count.as_fixnum()))
        })
        .collect();
    let expected = [
        ("down-mouse-1", None),
        ("double-down-mouse-1", Some(2)),
        ("triple-down-mouse-1", Some(3)),
        ("triple-down-mouse-1", Some(4)),
    ];
    assert_eq!(
        counts,
        expected.map(|(head, count)| (head.to_owned(), count))
    );
}

#[test]
fn a_press_after_a_drag_is_a_single_click() {
    use MouseAct::{Press, Release};
    assert_eq!(
        mouse_heads(
            "nil",
            &[(0, Press(22.0)), (50, Release(100.0)), (60, Press(100.0))]
        ),
        ["down-mouse-1", "drag-mouse-1", "down-mouse-1"]
    );
}

#[test]
fn a_release_keeps_its_modifiers() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    let control = Modifiers {
        ctrl: true,
        ..Modifiers::none()
    };
    let time = observe_platform_now();
    for (act, head) in [
        (MouseAct::Press(22.0), "C-down-mouse-1"),
        (MouseAct::Release(22.0), "C-mouse-1"),
    ] {
        let event = mouse_act(&mut eval, frame_id, act, control, time);
        assert_eq!(crate::emacs_core::print_value(&event[0]), head);
    }
}

/// `mouse-wheel-progressive-speed` scrolls by the count of the event.
#[test]
fn a_wheel_that_turns_fast_counts_up() {
    use MouseAct::{Press, TouchpadUp, WheelUp};
    assert_eq!(
        mouse_heads(
            "nil",
            &[(0, WheelUp), (50, WheelUp), (90, WheelUp), (900, WheelUp)]
        ),
        ["wheel-up", "double-wheel-up", "triple-wheel-up", "wheel-up"]
    );
    assert_eq!(
        mouse_heads(
            "nil",
            &[
                (0, Press(22.0)),
                (10, TouchpadUp),
                (20, TouchpadUp),
                (30, Press(22.0))
            ]
        ),
        [
            "down-mouse-1",
            "wheel-up",
            "double-wheel-up",
            "down-mouse-1"
        ]
    );
}

#[test]
fn mwheel_coalesce_scroll_events_accumulates_sub_line_touchpad_steps() {
    neovm_eval::test_support::authority::with_platform_surface_for_test("x11", &mut || {
        let (mut eval, frame_id, _window) = frame_with_a_divider();
        let start = observe_platform_now();
        // Default `mwheel-coalesce-scroll-events' is t; frame line height is 16px.
        let step = |eval: &mut Context, ms: u64, dy: f32| {
            eval.handle_read_char_input_event(
                InputEvent::PixelScroll {
                    delta_x: 0.0,
                    delta_y: dy,
                    x: 22.0,
                    y: 22.0,
                    modifiers: Modifiers::none(),
                    target_frame_id: frame_id.0,
                    time: start.plus(std::time::Duration::from_millis(ms)),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
        };
        assert!(step(&mut eval, 0, -6.0).is_none());
        assert!(step(&mut eval, 10, -6.0).is_none());
        let first = step(&mut eval, 20, -6.0).expect("crossing 16px emits wheel-down");
        let first_parts = neovm_value::value::list_to_vec(&first).unwrap();
        assert_eq!(first_parts[0].as_bare_symbol_name(), Some("wheel-down"));
        assert_eq!(first_parts[2].as_fixnum(), Some(1));
        assert_eq!(first_parts[3].as_fixnum(), Some(1));
        // Residual -2px + -14px = -16px crosses the next line within double-click-time.
        let second = step(&mut eval, 30, -14.0).expect("second line emits double-wheel-down");
        let second_parts = neovm_value::value::list_to_vec(&second).unwrap();
        assert_eq!(
            second_parts[0].as_bare_symbol_name(),
            Some("double-wheel-down")
        );
        assert_eq!(second_parts[2].as_fixnum(), Some(2));
        assert_eq!(second_parts[3].as_fixnum(), Some(1));
    });
}

/// `pixel-scroll-precision-mode` turns coalescing off, and hands a swipe taller
/// than the window to `mwheel-scroll`, which scrolls by this line count.
#[test]
fn ns_touchpad_events_count_their_lines_without_coalescing() {
    neovm_eval::test_support::authority::with_platform_surface_for_test("ns", &mut || {
        let (mut eval, frame_id, _window) = frame_with_a_divider();
        eval.eval_str("(setq mwheel-coalesce-scroll-events nil)")
            .unwrap();
        let start = observe_platform_now();
        // The frame's line height is 16 pixels.
        for (at, (dx, dy), name, lines, pixels) in [
            (0, (0.0, 5.0), "wheel-up", 0, (0.0, 5.0)),
            (1000, (3.0, -800.0), "wheel-down", 50, (0.0, -800.0)),
            (2000, (40.0, 2.0), "wheel-left", 2, (40.0, 0.0)),
        ] {
            let event = eval
                .handle_read_char_input_event(
                    InputEvent::PixelScroll {
                        delta_x: dx,
                        delta_y: dy,
                        x: 22.0,
                        y: 22.0,
                        modifiers: Modifiers::none(),
                        target_frame_id: frame_id.0,
                        time: start.plus(std::time::Duration::from_millis(at)),
                    },
                    TtyInputDecoding::KeyboardCodingSystem,
                )
                .unwrap()
                .expect("without coalescing every delta is an event");
            let parts = neovm_value::value::list_to_vec(&event).unwrap();
            assert_eq!(parts[0].as_bare_symbol_name(), Some(name));
            assert_eq!(parts[3].as_fixnum(), Some(lines), "{name}");
            assert_eq!(parts[4].cons_car().as_float(), Some(pixels.0), "{name}");
            assert_eq!(parts[4].cons_cdr().as_float(), Some(pixels.1), "{name}");
        }

        // `ns-scroll-event-delta-factor` scales only the reported `(x . y)`
        // pixel payload, never the line count (GNU `src/nsterm.m:7856-7915`).
        eval.eval_str("(setq ns-scroll-event-delta-factor 2.0)")
            .unwrap();
        let scaled = eval
            .handle_read_char_input_event(
                InputEvent::PixelScroll {
                    delta_x: 0.0,
                    delta_y: -15.0,
                    x: 22.0,
                    y: 22.0,
                    modifiers: Modifiers::none(),
                    target_frame_id: frame_id.0,
                    time: start.plus(std::time::Duration::from_millis(3000)),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
            .expect("uncoalesced -15px delta emits one event");
        let scaled_parts = neovm_value::value::list_to_vec(&scaled).unwrap();
        assert_eq!(scaled_parts[0].as_bare_symbol_name(), Some("wheel-down"));
        assert_eq!(scaled_parts[3].as_fixnum(), Some(0));
        assert_eq!(scaled_parts[4].cons_cdr().as_float(), Some(-30.0));
    });
}

#[test]
fn ns_mwheel_line_height_overrides_touchpad_coalescing_on_ns_surface() {
    neovm_eval::test_support::authority::with_platform_surface_for_test("ns", &mut || {
        let (mut eval, frame_id, _window) = frame_with_a_divider();
        let start = observe_platform_now();
        let step = |eval: &mut Context, ms: u64, dx: f32, dy: f32| {
            eval.handle_read_char_input_event(
                InputEvent::PixelScroll {
                    delta_x: dx,
                    delta_y: dy,
                    x: 22.0,
                    y: 22.0,
                    modifiers: Modifiers::none(),
                    target_frame_id: frame_id.0,
                    time: start.plus(std::time::Duration::from_millis(ms)),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
        };

        // Positive fixnum overrides the 16px frame line height (GNU nsterm.m:7828-7877).
        eval.eval_str("(setq ns-mwheel-line-height 30)").unwrap();
        assert!(step(&mut eval, 0, 0.0, -16.0).is_none());
        assert!(step(&mut eval, 10, 0.0, -10.0).is_none());
        // -32px strictly exceeds 30px: emits full accumulated delta (-32.0) and retains -2.0.
        let emitted = step(&mut eval, 20, 0.0, -6.0).expect("exceeding 30px emits wheel-down");
        let parts = neovm_value::value::list_to_vec(&emitted).unwrap();
        assert_eq!(parts[0].as_bare_symbol_name(), Some("wheel-down"));
        assert_eq!(parts[3].as_fixnum(), Some(1));
        assert_eq!(parts[4].cons_cdr().as_float(), Some(-32.0));
        // Residual -2px + -28px = -30px equals threshold -> stays absorbed (`>` in nsterm.m:7866).
        assert!(step(&mut eval, 25, 0.0, -28.0).is_none());
        let second = step(&mut eval, 26, 0.0, -1.0).expect("-31px strictly exceeds 30px");
        let second_parts = neovm_value::value::list_to_vec(&second).unwrap();
        assert_eq!(
            second_parts[0].as_bare_symbol_name(),
            Some("double-wheel-down")
        );
        assert_eq!(second_parts[3].as_fixnum(), Some(1));
        assert_eq!(second_parts[4].cons_cdr().as_float(), Some(-31.0));

        // Horizontal touchpad coalescing uses the same strict `>` threshold (`nsterm.m:7851`).
        assert!(step(&mut eval, 30, 16.0, 0.0).is_none());
        assert!(step(&mut eval, 40, 14.0, 0.0).is_none());
        let horiz = step(&mut eval, 41, 1.0, 0.0).expect("31px strictly exceeds 30px");
        let horiz_parts = neovm_value::value::list_to_vec(&horiz).unwrap();
        assert_eq!(horiz_parts[0].as_bare_symbol_name(), Some("wheel-left"));
        assert_eq!(horiz_parts[3].as_fixnum(), Some(1));
        assert_eq!(horiz_parts[4].cons_car().as_float(), Some(31.0));

        // `ns-use-mwheel-acceleration` nil clamps multi-line touchpad bursts to 1 line
        // (`nsterm.m:7880-7881`) while keeping the full accumulated pixel payload.
        eval.eval_str("(setq ns-use-mwheel-acceleration nil)")
            .unwrap();
        let clamped = step(&mut eval, 100, 0.0, -65.0).expect("65px emits clamped wheel-down");
        let clamped_parts = neovm_value::value::list_to_vec(&clamped).unwrap();
        assert_eq!(clamped_parts[3].as_fixnum(), Some(1));
        assert_eq!(clamped_parts[4].cons_cdr().as_float(), Some(-65.0));
        eval.eval_str("(setq ns-use-mwheel-acceleration t)")
            .unwrap();
        let accel = step(&mut eval, 200, 0.0, -65.0).expect("65px emits accelerated wheel-down");
        let accel_parts = neovm_value::value::list_to_vec(&accel).unwrap();
        assert_eq!(accel_parts[3].as_fixnum(), Some(2));
        assert_eq!(accel_parts[4].cons_cdr().as_float(), Some(-70.0));

        // Non-fixnum or non-positive values fall back to default frame line height (16px)
        // for BOTH vertical and horizontal axes (never `char_width` 8px horizontally).
        for expr in [
            "(setq ns-mwheel-line-height nil)",
            "(setq ns-mwheel-line-height 30.0)",
            "(setq ns-mwheel-line-height \"30\")",
            "(setq ns-mwheel-line-height 0)",
            "(setq ns-mwheel-line-height -10)",
        ] {
            eval.eval_str(expr).unwrap();
            // Clear any fractional remainder before probing each fallback cleanly.
            let _ = step(&mut eval, 900, 0.0, -100.0);
            // Reset remainder to 0 by toggling uncoalesced once via `mwheel-coalesce-scroll-events`.
            eval.eval_str("(setq mwheel-coalesce-scroll-events nil)")
                .unwrap();
            let _ = step(&mut eval, 901, 0.0, -1.0);
            eval.eval_str("(setq mwheel-coalesce-scroll-events t)")
                .unwrap();

            // Vertical: 16px stays absorbed, +1px (17px) emits with full payload -17.0.
            assert!(
                step(&mut eval, 1000, 0.0, -16.0).is_none(),
                "{expr}: exact 16px vertical must remain absorbed"
            );
            let ev = step(&mut eval, 1001, 0.0, -1.0)
                .unwrap_or_else(|| panic!("{expr}: 17px vertical fallback must emit"));
            let ev_parts = neovm_value::value::list_to_vec(&ev).unwrap();
            assert_eq!(ev_parts[3].as_fixnum(), Some(1), "{expr}");
            assert_eq!(ev_parts[4].cons_cdr().as_float(), Some(-17.0), "{expr}");

            // Horizontal: 10px (> char_width 8px) and 16px both stay absorbed; 17px emits.
            assert!(
                step(&mut eval, 1010, 10.0, 0.0).is_none(),
                "{expr}: 10px horizontal must use 16px lineHeight, not 8px char_width"
            );
            assert!(
                step(&mut eval, 1011, 6.0, 0.0).is_none(),
                "{expr}: exact 16px horizontal must remain absorbed"
            );
            let hev = step(&mut eval, 1012, 1.0, 0.0)
                .unwrap_or_else(|| panic!("{expr}: 17px horizontal fallback must emit"));
            let hev_parts = neovm_value::value::list_to_vec(&hev).unwrap();
            assert_eq!(
                hev_parts[0].as_bare_symbol_name(),
                Some("wheel-left"),
                "{expr}"
            );
            assert_eq!(hev_parts[3].as_fixnum(), Some(1), "{expr}");
            assert_eq!(hev_parts[4].cons_car().as_float(), Some(17.0), "{expr}");
        }
    });
}

#[test]
fn ns_mwheel_line_height_is_ignored_off_ns_surface() {
    neovm_eval::test_support::authority::with_platform_surface_for_test("x11", &mut || {
        let (mut eval, frame_id, _window) = frame_with_a_divider();
        let start = observe_platform_now();
        eval.eval_str("(setq ns-mwheel-line-height 100)").unwrap();
        let emitted = eval
            .handle_read_char_input_event(
                InputEvent::PixelScroll {
                    delta_x: 0.0,
                    delta_y: -16.0,
                    x: 22.0,
                    y: 22.0,
                    modifiers: Modifiers::none(),
                    target_frame_id: frame_id.0,
                    time: start,
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .unwrap()
            .expect("x11 must ignore ns-mwheel-line-height and emit at 16px");
        let parts = neovm_value::value::list_to_vec(&emitted).unwrap();
        assert_eq!(parts[0].as_bare_symbol_name(), Some("wheel-down"));
        assert_eq!(parts[3].as_fixnum(), Some(1));
        assert_eq!(parts[4].cons_cdr().as_float(), Some(-16.0));
    });
}

#[test]
fn chrome_height_change_suppresses_mouse_drag_and_movement() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    eval.eval_str("(setq track-mouse t)").unwrap();
    let start = observe_platform_now();

    // Press at y=22, then a GUI chrome bar resizes (GNU `ignore_mouse_drag_p`).
    let down = mouse_act(
        &mut eval,
        frame_id,
        MouseAct::Press(22.0),
        Modifiers::none(),
        start,
    );
    assert_eq!(crate::emacs_core::print_value(&down[0]), "down-mouse-1");
    eval.note_gui_chrome_height_changed();

    // Movement while suppressed is ignored even with `track-mouse` non-nil.
    let moved = eval
        .handle_read_char_input_event(
            InputEvent::MouseMove {
                x: 22.0,
                y: 80.0,
                modifiers: Modifiers::none(),
                target_frame_id: frame_id.0,
                time: start.plus(std::time::Duration::from_millis(10)),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap();
    assert!(
        moved.is_none(),
        "mouse motion must be suppressed after chrome resize"
    );

    // Release far away produces `mouse-1` (click), NOT `drag-mouse-1`.
    let up = mouse_act(
        &mut eval,
        frame_id,
        MouseAct::Release(100.0),
        Modifiers::none(),
        start.plus(std::time::Duration::from_millis(20)),
    );
    assert_eq!(crate::emacs_core::print_value(&up[0]), "mouse-1");

    // Next press+move+release behaves normally again and produces `drag-mouse-1`.
    let _ = mouse_act(
        &mut eval,
        frame_id,
        MouseAct::Press(22.0),
        Modifiers::none(),
        start.plus(std::time::Duration::from_millis(600)),
    );
    let drag = mouse_act(
        &mut eval,
        frame_id,
        MouseAct::Release(100.0),
        Modifiers::none(),
        start.plus(std::time::Duration::from_millis(620)),
    );
    assert_eq!(crate::emacs_core::print_value(&drag[0]), "drag-mouse-1");
}

#[test]
fn chrome_drag_suppression_persists_across_start_over_and_hides_pending_mouse_move() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    eval.eval_str("(setq track-mouse t)").unwrap();
    let start = observe_platform_now();

    eval.note_gui_chrome_height_changed();
    // A Lisp `read-key-sequence` with nil `continue-echo` (`StartOver`) must
    // NOT clear `ignore_mouse_drag_p` mid-command.
    eval.begin_key_sequence_read(neovm_value::system_vocab::input::KeySequenceRecording::StartOver);
    assert!(
        !eval.effective_track_mouse_enabled(),
        "StartOver must preserve drag suppression"
    );

    // A queued MouseMove while drag-suppressed must NOT count as pending input.
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(InputEvent::MouseMove {
            x: 22.0,
            y: 80.0,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: start,
        });
    assert!(
        !eval.has_pending_command_input_for_query(),
        "suppressed MouseMove must not report pending command input"
    );

    // The top-level `command_loop_1` iteration boundary clears suppression,
    // making tracked MouseMove visible again.
    eval.reset_gui_chrome_drag_suppression();
    assert!(eval.effective_track_mouse_enabled());
    assert!(eval.has_pending_command_input_for_query());
}

#[test]
fn positions_have_the_time_of_their_event() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    let start = observe_platform_now();
    let mut timestamp = |ms, act| {
        let time = start.plus(std::time::Duration::from_millis(ms));
        let event = mouse_act(&mut eval, frame_id, act, Modifiers::none(), time);
        let position = neovm_value::value::list_to_vec(&event[1]).expect("a position");
        position[3].as_fixnum().expect("a timestamp")
    };
    let press = timestamp(0, MouseAct::Press(22.0));
    let release = timestamp(1234, MouseAct::Release(22.0));
    // Both are rounded down to milliseconds.
    assert!((1233..=1235).contains(&(release - press)));
}

/// "If the window (etc.) at the mouse position has changed between the down
/// event and the up event, we assume there's been a redisplay between the two
/// events, and we pretend the mouse is still in the old window"
/// (src/keyboard.c:6690-6696).
#[test]
fn a_window_that_moves_under_a_held_button_still_gets_the_click() {
    let mut eval = crate::test_utils::runtime_startup_context();
    let frame_id = eval.frame_manager().selected_frame().expect("a frame").id;
    let row = eval
        .eval_str(
            "(progn (setq r6-below (split-window nil 8 'below))
                    (nth 1 (window-edges r6-below)))",
        )
        .unwrap()
        .as_fixnum()
        .expect("the first row of the window below");
    let time = observe_platform_now();
    let (button, x, y) = (MouseButton::Left, 2.0, row as f32);
    let (modifiers, target_frame_id) = (Modifiers::none(), frame_id.0);
    let read = |eval: &mut crate::emacs_core::eval::Context, event| {
        let event = eval
            .handle_read_char_input_event(event, TtyInputDecoding::KeyboardCodingSystem)
            .unwrap()
            .expect("a Lisp event");
        neovm_value::value::list_to_vec(&event).expect("a list")
    };
    let press = read(
        &mut eval,
        InputEvent::MousePress {
            button,
            x,
            y,
            modifiers,
            target_frame_id,
            time,
        },
    );
    let below = eval.eval_str("r6-below").unwrap();
    assert_eq!(press[1].cons_car(), below);
    eval.eval_str("(adjust-window-trailing-edge (selected-window) 3)")
        .unwrap();
    let release = read(
        &mut eval,
        InputEvent::MouseRelease {
            button,
            x,
            y,
            modifiers,
            target_frame_id,
            time,
        },
    );
    assert_eq!(crate::emacs_core::print_value(&release[0]), "mouse-1");
    assert_eq!(release[1].cons_car(), below);
}

/// GNU drops an up event that has no matching down: the release branch
/// returns Qnil when `start_pos` is not a cons (`src/keyboard.c:6628-6632`),
/// and the down position is cleared on every release.
#[test]
fn a_release_without_a_press_is_ignored_like_gnu() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    assert_eq!(
        mouse_left_release(&mut eval, frame_id, 22.0, 12.0),
        None,
        "a release with no recorded press is dropped"
    );
    mouse_left_press(&mut eval, frame_id, 22.0, 12.0);
    mouse_left_release(&mut eval, frame_id, 22.0, 12.0);
    assert_eq!(
        mouse_left_release(&mut eval, frame_id, 22.0, 12.0),
        None,
        "the down position is cleared after the first release"
    );
}

/// GNU `keyboard.c:6610-6710`: a button release whose frame-relative pointer
/// position moved outside `double-click-fuzz` is a drag (`drag-mouse-1`), not a
/// click. `[drag-mouse-1]` is bound to `mouse-set-region`; delivering the drag
/// as `mouse-1` instead runs `mouse-set-point` and lets the transient map pop
/// the mark (issue 621).
#[test]
fn a_release_after_pointer_movement_is_a_drag_event_like_gnu() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    let press = eval
        .handle_read_char_input_event(
            InputEvent::MousePress {
                button: MouseButton::Left,
                x: 22.0,
                y: 12.0,
                modifiers: Modifiers::none(),
                target_frame_id: frame_id.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .expect("press is a Lisp event");
    assert_eq!(press.cons_car(), Value::symbol("down-mouse-1"));
    let release = eval
        .handle_read_char_input_event(
            InputEvent::MouseRelease {
                button: MouseButton::Left,
                x: 100.0,
                y: 12.0,
                target_frame_id: frame_id.0,
                modifiers: Modifiers::none(),
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .expect("release is a Lisp event");
    assert_eq!(
        release.cons_car(),
        Value::symbol("drag-mouse-1"),
        "a moved release must be a drag, not a click"
    );
}

/// GNU only turns a posn area into a leading key element when the event
/// head's `event-kind` is `mouse-click` or `touchscreen`
/// (`src/keyboard.c:11403-11406`).  A `mouse-movement` head has kind
/// `mouse-movement` (`src/keyboard.c:13299-13300`), so its area stays inside
/// the posn; prefixed movement events made `[left-fringe mouse-movement]`
/// undefined (issue 621).
#[test]
fn a_mouse_movement_event_is_not_area_prefixed_like_gnu() {
    let mut eval = crate::test_utils::runtime_startup_context();
    let result = eval
        .eval_str(
            r#"(let* ((win (selected-window))
                      (xy (cons 10 5))
                      (fringe (list win 'left-fringe xy 0 nil 1 xy 8 5))
                      (shape (lambda (event)
                               (if (symbolp event) event
                                 (list (car event) 'posn)))))
                 (put 'mouse-movement 'event-kind 'mouse-movement)
                 (mapcar shape
                         (let ((unread-command-events
                                (list (list 'mouse-movement fringe))))
                           (append (read-key-sequence nil) nil))))"#,
        )
        .unwrap();
    assert_eq!(
        crate::emacs_core::print_value(&result),
        "((mouse-movement posn))",
        "a movement event over a fringe keeps its area inside the posn"
    );
}

/// GNU's second area-prefix branch (`src/keyboard.c:11445-11482`, and the
/// equivalent `read_char` split at `:3171-3184`) does not consult
/// `event-kind`: menu-bar, tool-bar and tab-bar events from the keyboard
/// buffer are prefixed by their area symbol.  Neomacs builds those chrome
/// events outside `make_mouse_event`, so the kind gate must not swallow
/// them.
#[test]
fn chrome_area_events_are_prefixed_without_event_kind_like_gnu() {
    let mut eval = crate::test_utils::runtime_startup_context();
    let result = eval
        .eval_str(
            r#"(let* ((win (selected-window))
                      (xy (cons 10 5))
                      (menu-bar (list nil 'menu-bar xy 0 nil 1 xy 8 5))
                      (tool-bar (list (selected-frame) 'tool-bar
                                      xy 0 nil 1 xy 8 5))
                      (shape (lambda (events)
                               (mapcar (lambda (event)
                                         (if (symbolp event) event
                                           (list (car event) 'posn)))
                                       (let ((unread-command-events events))
                                         (append (read-key-sequence nil) nil))))))
                 (list
                  (funcall shape (list (list 'mouse-1 menu-bar) ?x))
                  (funcall shape (list (list 'tool-bar-item tool-bar) ?x))))"#,
        )
        .unwrap();
    assert_eq!(
        crate::emacs_core::print_value(&result),
        "((menu-bar (mouse-1 posn)) (tool-bar (tool-bar-item posn)))",
        "chrome events keep the area prefix even when their head has no event-kind"
    );
}

/// GNU `modify_event_symbol` puts `event-kind` = `mouse-click` on the base
/// mouse stem, and `apply_modifiers` copies it to the derived down/drag/wheel
/// heads (`src/keyboard.c:7806-7823`, `7653-7670`).  Real lookups need that
/// property for the area prefix (`src/keyboard.c:11403-11406`).
#[test]
fn real_mouse_events_mark_their_heads_as_mouse_click_like_gnu() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    mouse_left_press(&mut eval, frame_id, 22.0, 12.0);
    let mouse = eval.eval_str("(get 'mouse-1 'event-kind)").unwrap();
    assert_eq!(crate::emacs_core::print_value(&mouse), "mouse-click");
    let down = eval.eval_str("(get 'down-mouse-1 'event-kind)").unwrap();
    assert_eq!(crate::emacs_core::print_value(&down), "mouse-click");
    mouse_left_release(&mut eval, frame_id, 100.0, 12.0);
    let drag = eval.eval_str("(get 'drag-mouse-1 'event-kind)").unwrap();
    assert_eq!(crate::emacs_core::print_value(&drag), "mouse-click");

    eval.handle_read_char_input_event(
        InputEvent::MouseScroll {
            delta_x: 0.0,
            delta_y: 1.0,
            travel: None,
            x: 22.0,
            y: 12.0,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: observe_platform_now(),
        },
        TtyInputDecoding::KeyboardCodingSystem,
    )
    .unwrap()
    .expect("a wheel event");
    let wheel = eval.eval_str("(get 'wheel-up 'event-kind)").unwrap();
    assert_eq!(crate::emacs_core::print_value(&wheel), "mouse-click");
}

#[test]
fn a_release_at_the_press_point_is_a_click_event_like_gnu() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    eval.handle_read_char_input_event(
        InputEvent::MousePress {
            button: MouseButton::Left,
            x: 22.0,
            y: 12.0,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: observe_platform_now(),
        },
        TtyInputDecoding::KeyboardCodingSystem,
    )
    .unwrap()
    .expect("press is a Lisp event");
    let release = eval
        .handle_read_char_input_event(
            InputEvent::MouseRelease {
                button: MouseButton::Left,
                x: 23.0,
                y: 13.0,
                target_frame_id: frame_id.0,
                modifiers: Modifiers::none(),
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .expect("release is a Lisp event");
    assert_eq!(
        release.cons_car(),
        Value::symbol("mouse-1"),
        "a release inside double-click-fuzz stays a click"
    );
}

#[test]
fn a_moved_double_click_release_keeps_gnu_modifier_order() {
    let (mut eval, frame_id, _window) = frame_with_a_divider();
    eval.handle_read_char_input_event(
        InputEvent::MousePress {
            button: MouseButton::Left,
            x: 22.0,
            y: 12.0,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: observe_platform_now(),
        },
        TtyInputDecoding::KeyboardCodingSystem,
    )
    .unwrap()
    .expect("first press is a Lisp event");
    eval.handle_read_char_input_event(
        InputEvent::MouseRelease {
            button: MouseButton::Left,
            x: 22.0,
            y: 12.0,
            target_frame_id: frame_id.0,
            modifiers: Modifiers::none(),
            time: observe_platform_now(),
        },
        TtyInputDecoding::KeyboardCodingSystem,
    )
    .unwrap()
    .expect("first click release is a Lisp event");
    eval.handle_read_char_input_event(
        InputEvent::MousePress {
            button: MouseButton::Left,
            x: 22.0,
            y: 12.0,
            modifiers: Modifiers::none(),
            target_frame_id: frame_id.0,
            time: observe_platform_now(),
        },
        TtyInputDecoding::KeyboardCodingSystem,
    )
    .unwrap()
    .expect("second press is a Lisp event");
    let release = eval
        .handle_read_char_input_event(
            InputEvent::MouseRelease {
                button: MouseButton::Left,
                x: 100.0,
                y: 12.0,
                target_frame_id: frame_id.0,
                modifiers: Modifiers::none(),
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .unwrap()
        .expect("moved release is a Lisp event");
    // GNU `event-convert-list` canonicalizes `(drag double mouse-1)` to
    // `double-drag-mouse-1`.
    assert_eq!(
        release.cons_car(),
        Value::symbol("double-drag-mouse-1"),
        "the double-click modifier precedes the drag modifier"
    );
}

#[test]
fn double_down_mouse_fallback_preserves_unstripped_command_keys_for_interactive_e() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    let result = eval
        .eval_str(
            r#"(let ((map (make-sparse-keymap))
                     (posn (list (selected-window) 1 '(0 . 0) 0))
                     (got nil))
                 (define-key map [down-mouse-1]
                   (lambda (ev)
                     (interactive "e")
                     (setq got
                           (list (car ev)
                                 (event-modifiers ev)
                                 (mapcar #'car-safe (append (this-command-keys-vector) nil))
                                 (mapcar #'car-safe (append (this-single-command-keys) nil))
                                 (mapcar #'car-safe (append (this-single-command-raw-keys) nil))
                                 (car-safe last-command-event)
                                 (car-safe last-input-event)
                                 (car-safe last-nonmenu-event)))))
                 (let ((overriding-local-map map))
                   (execute-kbd-macro (vector (list 'double-down-mouse-1 posn 2))))
                 got)"#,
        )
        .expect("double-down-mouse-1 fallback eval");
    assert_eq!(
        crate::emacs_core::print::print_value(&result),
        "(double-down-mouse-1 (double down) (double-down-mouse-1) (double-down-mouse-1) (double-down-mouse-1) down-mouse-1 double-down-mouse-1 down-mouse-1)"
    );
}

#[test]
fn read_event_inside_execute_kbd_macro_updates_last_input_event() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    let result = eval
        .eval_str(
            r#"(let* ((map (make-sparse-keymap))
                      (posn (list (selected-window) 1 '(0 . 0) 0))
                      (in-cmd nil)
                      (in-post nil)
                      (post-command-hook
                       (list (lambda ()
                               (setq in-post (list (car-safe last-command-event)
                                                   (car-safe last-input-event)))))))
                 (define-key map [down-mouse-1]
                   (lambda (_ev)
                     (interactive "e")
                     (let* ((before num-nonmacro-input-events)
                            (nxt (read-event)))
                       (setq in-cmd (list (car-safe nxt)
                                          (car-safe last-command-event)
                                          (car-safe last-input-event)
                                          (- num-nonmacro-input-events before))))))
                 (let ((overriding-local-map map))
                   (execute-kbd-macro (vector (list 'down-mouse-1 posn)
                                              (list 'mouse-1 posn))))
                 (list in-cmd in-post))"#,
        )
        .expect("read-event inside execute-kbd-macro eval");
    assert_eq!(
        crate::emacs_core::print::print_value(&result),
        "((mouse-1 down-mouse-1 mouse-1 0) (down-mouse-1 mouse-1))"
    );
}

#[test]
fn mouse_movement_on_child_frame_internal_border_returns_gnu_frame_posn() {
    use crate::window::{
        FrameParam, PresentedWindowRegions, WindowDisplaySnapshot, geometry::PresentationId,
    };
    use neomacs_display_protocol::types::Rect;

    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let src_buf = eval.buffer_manager_mut().create_buffer("border-src");
    let child_buf = eval.buffer_manager_mut().create_buffer("border-child");
    eval.buffer_manager_mut()
        .get_mut(child_buf)
        .unwrap()
        .insert("child text\n");
    let parent_id = eval
        .frame_manager_mut()
        .create_frame("parent-frame", 600, 400, src_buf);
    let child_id = eval
        .frame_manager_mut()
        .create_frame("child-frame", 240, 108, child_buf);
    let child_win = eval
        .frame_manager()
        .get(child_id)
        .expect("child")
        .selected_window;
    {
        let parent = eval.frame_manager_mut().get_mut(parent_id).unwrap();
        parent.set_window_system(Some(Value::symbol("neo")));
    }
    {
        let child = eval.frame_manager_mut().get_mut(child_id).unwrap();
        child.set_window_system(Some(Value::symbol("neo")));
        child.char_width = 8.0;
        child.char_height = 17.0;
        child.parent_frame = Value::make_frame(parent_id.0);
        child.set_known_parameter(FrameParam::InternalBorderWidth, Value::fixnum(4));
        child.set_parameter(Value::symbol("child-frame-border-width"), Value::fixnum(4));
        child.set_parameter(Value::symbol("drag-internal-border"), Value::NIL);
        child.sync_window_area_bounds();
        neovm_display::test_support::authority::prepare_and_activate_display_presentation_for_test(
            child,
            PresentationId::new(1),
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id: child_win,
                regions: PresentedWindowRegions {
                    outer: Rect::new(4.0, 4.0, 232.0, 100.0),
                    text_body: Rect::new(4.0, 4.0, 232.0, 100.0),
                    ..PresentedWindowRegions::default()
                },
                ..WindowDisplaySnapshot::default()
            }],
        )
        .expect("child presentation");
    }

    // drag-internal-border nil: GNU src/keyboard.c:6059-6093 returns a 4-element
    // frame posn (CHILD-FRAME nil (X . Y) 0) with no window and no area symbol.
    let mv_nodrag = eval.make_lispy_movement(120.0, 0.0, child_id.0, observe_platform_now());
    let mv_parts = neovm_value::value::list_to_vec(&mv_nodrag).expect("movement event");
    assert_eq!(mv_parts[0].as_bare_symbol_name(), Some("mouse-movement"));
    let posn = neovm_value::value::list_to_vec(&mv_parts[1]).expect("frame posn");
    assert_eq!(
        posn.len(),
        4,
        "GNU make_lispy_position frame branch returns 4-element posn: {}",
        crate::emacs_core::print::print_value(&mv_parts[1])
    );
    assert_eq!(posn[0], Value::make_frame(child_id.0));
    assert!(posn[1].is_nil());
    assert_eq!(posn[2], Value::cons(Value::fixnum(120), Value::fixnum(0)));

    // drag-internal-border t: GNU src/keyboard.c:6066-6075 + src/frame.c:3192-3266
    // fills slot 1 with the exact internal-border part symbol on every edge/corner.
    eval.frame_manager_mut()
        .get_mut(child_id)
        .unwrap()
        .set_parameter(Value::symbol("drag-internal-border"), Value::T);

    for (x, y, expected_area) in [
        (0.0, 0.0, "top-left-corner"),
        (120.0, 0.0, "top-edge"),
        (120.0, 3.0, "top-edge"),
        (239.0, 0.0, "top-right-corner"),
        (0.0, 54.0, "left-edge"),
        (239.0, 54.0, "right-edge"),
        (0.0, 107.0, "bottom-left-corner"),
        (120.0, 107.0, "bottom-edge"),
        (239.0, 107.0, "bottom-right-corner"),
    ] {
        let mv = eval.make_lispy_movement(x, y, child_id.0, observe_platform_now());
        let parts = neovm_value::value::list_to_vec(&mv).expect("movement event");
        let posn = neovm_value::value::list_to_vec(&parts[1]).expect("frame posn");
        assert_eq!(posn.len(), 4, "({x}, {y}) expected 4-element frame posn");
        assert_eq!(posn[0], Value::make_frame(child_id.0), "({x}, {y}) frame");
        assert_eq!(
            posn[1].as_bare_symbol_name(),
            Some(expected_area),
            "({x}, {y}) border part"
        );
        assert_eq!(
            posn[2],
            Value::cons(Value::fixnum(x as i64), Value::fixnum(y as i64)),
            "({x}, {y}) coords"
        );
    }

    // End-to-end InputEvent::MouseMove with track-mouse = t delivers the same
    // 4-element frame posn with internal-border part symbol.
    eval.set_variable("track-mouse", Value::T);
    let dispatched = eval
        .handle_read_char_input_event(
            InputEvent::MouseMove {
                x: 120.0,
                y: 0.0,
                modifiers: Modifiers::none(),
                target_frame_id: child_id.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("mouse-move conversion")
        .expect("mouse-move event");
    let dispatched_parts = neovm_value::value::list_to_vec(&dispatched).expect("event list");
    assert_eq!(
        dispatched_parts[0].as_bare_symbol_name(),
        Some("mouse-movement")
    );
    let dispatched_posn = neovm_value::value::list_to_vec(&dispatched_parts[1]).expect("posn");
    assert_eq!(dispatched_posn.len(), 4);
    assert_eq!(dispatched_posn[0], Value::make_frame(child_id.0));
    assert_eq!(dispatched_posn[1].as_bare_symbol_name(), Some("top-edge"));

    // child-frame-border-width takes precedence over internal-border-width
    // (GNU FRAME_INTERNAL_BORDER_WIDTH, src/frame.h:1621-1628).
    eval.frame_manager_mut()
        .get_mut(child_id)
        .unwrap()
        .set_parameter(Value::symbol("child-frame-border-width"), Value::fixnum(0));
    let mv_zero_cfbw = eval.make_lispy_movement(120.0, 0.0, child_id.0, observe_platform_now());
    let posn_zero_cfbw = neovm_value::value::list_to_vec(
        &neovm_value::value::list_to_vec(&mv_zero_cfbw).unwrap()[1],
    )
    .unwrap();
    assert_eq!(posn_zero_cfbw.len(), 4);
    assert_eq!(posn_zero_cfbw[0], Value::make_frame(child_id.0));
    assert!(
        posn_zero_cfbw[1].is_nil(),
        "child-frame-border-width 0 suppresses internal border part"
    );

    // Small child frame (width/height < 2 * offset): GNU src/frame.c:3226-3263
    // prefers corner parts split at half_width / half_height.
    let small_child = eval
        .frame_manager_mut()
        .create_frame("small-child", 24, 24, child_buf);
    {
        let child = eval.frame_manager_mut().get_mut(small_child).unwrap();
        child.set_window_system(Some(Value::symbol("neo")));
        child.char_width = 8.0;
        child.char_height = 17.0;
        child.parent_frame = Value::make_frame(parent_id.0);
        child.set_known_parameter(FrameParam::InternalBorderWidth, Value::fixnum(4));
        child.set_parameter(Value::symbol("drag-internal-border"), Value::T);
        child.sync_window_area_bounds();
    }
    for (x, y, expected) in [
        (10.0, 0.0, "top-left-corner"),
        (14.0, 0.0, "top-right-corner"),
        (10.0, 23.0, "bottom-left-corner"),
        (14.0, 23.0, "bottom-right-corner"),
    ] {
        let mv = eval.make_lispy_movement(x, y, small_child.0, observe_platform_now());
        let posn =
            neovm_value::value::list_to_vec(&neovm_value::value::list_to_vec(&mv).unwrap()[1])
                .unwrap();
        assert_eq!(posn.len(), 4);
        assert_eq!(posn[0], Value::make_frame(small_child.0));
        assert_eq!(
            posn[1].as_bare_symbol_name(),
            Some(expected),
            "small frame ({x}, {y})"
        );
    }

    // TTY child-frame external border (GNU src/keyboard.c:5713-5775):
    // when a coordinate on a TTY root frame sits on the 1-cell border immediately
    // outside a decorated TTY child frame with drag-internal-border non-nil,
    // posn-window is the child frame and posn-area is the border part symbol.
    let tty_parent = eval
        .frame_manager_mut()
        .create_frame("tty-parent", 80, 24, src_buf);
    let tty_child = eval
        .frame_manager_mut()
        .create_frame("tty-child", 20, 10, child_buf);
    {
        let parent = eval.frame_manager_mut().get_mut(tty_parent).unwrap();
        parent.set_window_system(None);
        parent.char_width = 1.0;
        parent.char_height = 1.0;
        parent.sync_window_area_bounds();
    }
    {
        let child = eval.frame_manager_mut().get_mut(tty_child).unwrap();
        child.set_window_system(None);
        child.char_width = 1.0;
        child.char_height = 1.0;
        child.parent_frame = Value::make_frame(tty_parent.0);
        child.left_pos = 10;
        child.top_pos = 5;
        child.set_parameter(Value::symbol("drag-internal-border"), Value::T);
        child.sync_window_area_bounds();
    }
    // Bottom edge (bottom == my == 15 -> iy = height = 10 -> bottom-edge)
    let tty_mv_bot = eval.make_lispy_movement(15.0, 15.0, tty_parent.0, observe_platform_now());
    let tty_bot_parts = neovm_value::value::list_to_vec(&tty_mv_bot).expect("tty bottom event");
    let tty_bot_posn = neovm_value::value::list_to_vec(&tty_bot_parts[1]).expect("tty bottom posn");
    assert_eq!(tty_bot_posn.len(), 4);
    assert_eq!(tty_bot_posn[0], Value::make_frame(tty_child.0));
    assert_eq!(tty_bot_posn[1].as_bare_symbol_name(), Some("bottom-edge"));

    // Right edge (right == mx == 30 -> ix = width = 20 -> right-edge)
    let tty_mv_right = eval.make_lispy_movement(30.0, 10.0, tty_parent.0, observe_platform_now());
    let tty_right_parts = neovm_value::value::list_to_vec(&tty_mv_right).expect("tty right event");
    let tty_right_posn =
        neovm_value::value::list_to_vec(&tty_right_parts[1]).expect("tty right posn");
    assert_eq!(tty_right_posn.len(), 4);
    assert_eq!(tty_right_posn[0], Value::make_frame(tty_child.0));
    assert_eq!(tty_right_posn[1].as_bare_symbol_name(), Some("right-edge"));

    // Top edge (top == my + 1 -> GNU passes iy = -1 -> child frame, area nil)
    let tty_mv_top = eval.make_lispy_movement(15.0, 4.0, tty_parent.0, observe_platform_now());
    let tty_top_parts = neovm_value::value::list_to_vec(&tty_mv_top).expect("tty top event");
    let tty_top_posn = neovm_value::value::list_to_vec(&tty_top_parts[1]).expect("tty top posn");
    assert_eq!(tty_top_posn.len(), 4);
    assert_eq!(tty_top_posn[0], Value::make_frame(tty_child.0));
    assert!(tty_top_posn[1].is_nil());
}

#[test]
fn stale_native_menu_bar_selection_does_not_route_or_emit_switch_frame() {
    use crate::keyboard::NativeMenuBarEventKey;
    use std::collections::BTreeMap;

    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let buf = eval.buffer_manager_mut().create_buffer("*scratch*");
    eval.buffer_manager_mut().set_current(buf);
    let f1 = eval.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let f2 = eval.frame_manager_mut().create_frame("F2", 800, 600, buf);
    eval.frame_manager_mut().select_frame(f1);

    let sym = crate::emacs_core::intern::intern("file");
    let mut entries = BTreeMap::new();
    entries.insert(1u32, vec![NativeMenuBarEventKey::Symbol(sym)]);
    // Generations come from the evaluator's one producer. Seven mints yield
    // the current generation (7) and the one before it (6), the stale one.
    let mut stale_generation = neomacs_display_protocol::menu::MenuBarGeneration::ZERO;
    let mut generation = stale_generation;
    for _ in 0..7 {
        stale_generation = generation;
        generation = eval.next_native_menu_bar_generation();
    }
    assert_eq!(generation.get(), 7);
    assert_eq!(stale_generation.get(), 6);
    eval.update_native_menu_bar_dispatch(generation, f1, Some("file".to_string()), entries);

    // Stale generation (6 != 7) targeting non-selected frame f2 must be dropped
    // BEFORE frame routing so it cannot synthesize `switch-frame` or change selection.
    let outcome = eval
        .handle_read_char_input_event(
            InputEvent::NativeMenuBarSelection {
                generation: stale_generation,
                frame_id: f2,
                pane_key: "file".to_string(),
                item_id: 1,
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("stale native menu selection must not error");
    assert!(
        outcome.is_none(),
        "stale native menu selection must be dropped"
    );
    assert!(
        !eval.command_loop().keyboard.has_unread_selection_event(),
        "stale native menu selection must not synthesize switch-frame"
    );
    assert_eq!(
        eval.frame_manager().selected_frame().map(|f| f.id),
        Some(f1)
    );
    assert!(
        eval.command_loop().keyboard.pending_input_events.is_empty(),
        "stale native menu selection must not defer a frame switch"
    );
}

/// GH #983 N2: the table of a deep snapshot stays displayed while a recompute
/// becomes the newest one, so a click on an item the user still sees resolves
/// to that item's own command. GNU resolves a click against the frame's
/// saved menu vector (`src/nsterm.m:9201-9214`), which cannot change while
/// a menu is open.
#[test]
fn a_deep_table_stays_displayed_through_a_recompute_and_resolves_its_items() {
    use crate::keyboard::NativeMenuBarEventKey;
    use std::collections::BTreeMap;

    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let buf = eval.buffer_manager_mut().create_buffer("*scratch*");
    eval.buffer_manager_mut().set_current(buf);
    let f1 = eval.frame_manager_mut().create_frame("F1", 800, 600, buf);
    eval.frame_manager_mut().select_frame(f1);

    let mut entries = BTreeMap::new();
    entries.insert(
        1u32,
        vec![NativeMenuBarEventKey::Symbol(
            crate::emacs_core::intern::intern("file"),
        )],
    );
    let deep = eval.next_native_menu_bar_generation();
    eval.publish_native_menu_bar_deep_dispatch(deep, f1, entries);
    assert_eq!(eval.native_menu_bar_displayed_generation(), Some(deep));

    // A recompute is published: the newest table, with no entries.
    let recompute = eval.next_native_menu_bar_generation();
    eval.update_native_menu_bar_dispatch(recompute, f1, None, BTreeMap::new());
    assert_eq!(eval.native_menu_bar_displayed_generation(), Some(deep));

    // The recompute's own generation has nothing to click.
    let nothing = eval
        .handle_read_char_input_event(
            InputEvent::NativeMenuBarSelection {
                generation: recompute,
                frame_id: f1,
                pane_key: "file".to_string(),
                item_id: 1,
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("a selection is never an error");
    assert!(nothing.is_none(), "a recompute has no items to run");

    // The item built from the deep snapshot is still on display and runs.
    let click = eval
        .handle_read_char_input_event(
            InputEvent::NativeMenuBarSelection {
                generation: deep,
                frame_id: f1,
                pane_key: "file".to_string(),
                item_id: 1,
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("a selection is never an error");
    assert!(
        click.is_some(),
        "a click on the displayed item must resolve while its table is displayed"
    );
}

/// GH #983 N2: exactly one table is displayed. A newer deep snapshot replaces
/// it, so an item of the older one no longer resolves.
#[test]
fn a_newer_deep_table_replaces_the_displayed_one() {
    use crate::keyboard::NativeMenuBarEventKey;
    use std::collections::BTreeMap;

    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let buf = eval.buffer_manager_mut().create_buffer("*scratch*");
    eval.buffer_manager_mut().set_current(buf);
    let f1 = eval.frame_manager_mut().create_frame("F1", 800, 600, buf);
    eval.frame_manager_mut().select_frame(f1);

    let item = |name: &str| {
        let mut entries = BTreeMap::new();
        entries.insert(
            1u32,
            vec![NativeMenuBarEventKey::Symbol(
                crate::emacs_core::intern::intern(name),
            )],
        );
        entries
    };
    let older = eval.next_native_menu_bar_generation();
    eval.publish_native_menu_bar_deep_dispatch(older, f1, item("file"));
    let newer = eval.next_native_menu_bar_generation();
    eval.publish_native_menu_bar_deep_dispatch(newer, f1, item("edit"));
    assert_eq!(eval.native_menu_bar_displayed_generation(), Some(newer));

    let resolves = |eval: &mut crate::emacs_core::eval::Context, generation| {
        eval.handle_read_char_input_event(
            InputEvent::NativeMenuBarSelection {
                generation,
                frame_id: f1,
                pane_key: "edit".to_string(),
                item_id: 1,
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("a selection is never an error")
        .is_some()
    };
    assert!(!resolves(&mut eval, older), "the older table is gone");
    assert!(resolves(&mut eval, newer), "the newer table resolves");
}

/// GH #983 N2: a discard notice names the generation whose items were
/// removed. One that arrives after a newer deep snapshot refers to a table
/// that is no longer the displayed one, and changes nothing.
#[test]
fn a_discard_notice_releases_only_its_own_generation() {
    use crate::keyboard::NativeMenuBarEventKey;
    use std::collections::BTreeMap;

    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let buf = eval.buffer_manager_mut().create_buffer("*scratch*");
    eval.buffer_manager_mut().set_current(buf);
    let f1 = eval.frame_manager_mut().create_frame("F1", 800, 600, buf);
    eval.frame_manager_mut().select_frame(f1);

    let mut entries = BTreeMap::new();
    entries.insert(
        1u32,
        vec![NativeMenuBarEventKey::Symbol(
            crate::emacs_core::intern::intern("edit"),
        )],
    );
    let older = eval.next_native_menu_bar_generation();
    eval.publish_native_menu_bar_deep_dispatch(older, f1, entries.clone());
    let newer = eval.next_native_menu_bar_generation();
    eval.publish_native_menu_bar_deep_dispatch(newer, f1, entries);
    // A recompute becomes the newest table before any discard: the AppKit
    // side publishes it first and applies it afterwards.
    let recompute = eval.next_native_menu_bar_generation();
    eval.update_native_menu_bar_dispatch(recompute, f1, None, BTreeMap::new());

    let discard = |eval: &mut crate::emacs_core::eval::Context, generation| {
        eval.handle_read_char_input_event(
            InputEvent::NativeMenuBarItemsDiscarded { generation },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("a discard notice is never an error");
    };
    discard(&mut eval, older);
    assert_eq!(
        eval.native_menu_bar_displayed_generation(),
        Some(newer),
        "a stale discard must not release a newer table"
    );
    let still_displayed = eval
        .handle_read_char_input_event(
            InputEvent::NativeMenuBarSelection {
                generation: newer,
                frame_id: f1,
                pane_key: "edit".to_string(),
                item_id: 1,
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("a selection is never an error");
    assert!(
        still_displayed.is_some(),
        "the item is still on display after a stale discard"
    );

    discard(&mut eval, newer);
    assert_eq!(
        eval.native_menu_bar_displayed_generation(),
        None,
        "the matching discard releases the table"
    );
    let click = eval
        .handle_read_char_input_event(
            InputEvent::NativeMenuBarSelection {
                generation: newer,
                frame_id: f1,
                pane_key: "edit".to_string(),
                item_id: 1,
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("a selection is never an error");
    assert!(
        click.is_none(),
        "nothing built from a discarded table is on display"
    );
}

/// GH #983 N2: the AppKit side may never report a discard for a window that
/// is gone, so deleting a frame drops the table displayed for it, and the GC's
/// root tracing stops visiting its symbols.
#[test]
fn deleting_a_frame_drops_the_table_displayed_for_it() {
    use crate::keyboard::NativeMenuBarEventKey;
    use std::collections::BTreeMap;

    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let buf = eval.buffer_manager_mut().create_buffer("*scratch*");
    eval.buffer_manager_mut().set_current(buf);
    let f1 = eval.frame_manager_mut().create_frame("F1", 800, 600, buf);
    let f2 = eval.frame_manager_mut().create_frame("F2", 800, 600, buf);
    eval.frame_manager_mut().select_frame(f1);

    let sym = crate::emacs_core::intern::intern("file");
    let mut entries = BTreeMap::new();
    entries.insert(1u32, vec![NativeMenuBarEventKey::Symbol(sym)]);
    let deep = eval.next_native_menu_bar_generation();
    eval.publish_native_menu_bar_deep_dispatch(deep, f2, entries);

    let visited = |eval: &crate::emacs_core::eval::Context| {
        let mut symbols = Vec::new();
        eval.trace_native_menu_bar_dispatch_roots(&mut |value| {
            if let Some(sym_id) = value.as_symbol_id(eval.symbol_mode()) {
                symbols.push(sym_id);
            }
        });
        symbols
    };
    assert!(
        visited(&eval).contains(&sym),
        "the displayed table's symbols are GC roots"
    );

    eval.safe_funcall(Value::symbol("delete-frame"), vec![Value::make_frame(f2.0)])
        .expect("delete-frame runs");
    assert!(eval.frame_manager().get(f2).is_none(), "the frame is gone");
    assert_eq!(
        eval.native_menu_bar_displayed_generation(),
        None,
        "a deleted frame has nothing on display"
    );
    assert!(
        !visited(&eval).contains(&sym),
        "nothing of a deleted frame's table is traced"
    );
}

#[test]
fn deleted_window_in_active_presentation_never_leaks_to_mouse_edge_help_or_glyph() {
    use crate::window::WindowDisplaySnapshot;
    use neomacs_display_protocol::frame_glyphs::PresentedWindowRegions;
    use neomacs_display_protocol::{
        DisplayWindowId, FrameRect, PresentationId, PresentedHitIndex, PresentedHitQuery,
        PresentedHitRegion, PresentedRegionKind, PresentedTextPosition, Rect,
    };

    let mut eval = crate::test_utils::new_context();
    let buffer = eval
        .buffer_manager_mut()
        .create_buffer("deleted-presented-window");
    eval.buffer_manager_mut().set_current(buffer);
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buf")
        .insert("hello world");
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(1),
        Value::fixnum(6),
        Value::symbol("help-echo"),
        Value::string("stale tip"),
        Value::NIL,
    )
    .expect("put help-echo");

    let frame_id =
        eval.frame_manager_mut()
            .create_frame("deleted-presented-window", 400, 200, buffer);
    let surviving_wid = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    eval.eval_str("(set-window-new-pixel nil 200)")
        .expect("stage old window new-pixel");
    let split_val = crate::emacs_core::window_cmds::builtin_split_window_internal(
        &mut eval,
        &[
            Value::NIL,
            Value::fixnum(200),
            Value::symbol("right"),
            Value::NIL,
        ],
    )
    .expect("split right");
    let deleted_wid = crate::window::WindowId(split_val.as_window_id().expect("window id"));
    assert_ne!(surviving_wid, deleted_wid);

    let presentation = crate::window::geometry::PresentationId::new(11);
    let proto_pres = PresentationId::new(11);
    let left_regions = PresentedWindowRegions {
        outer: Rect::new(0.0, 0.0, 200.0, 180.0),
        text_body: Rect::new(0.0, 0.0, 192.0, 160.0),
        ..Default::default()
    };
    let right_regions = PresentedWindowRegions {
        outer: Rect::new(200.0, 0.0, 200.0, 180.0),
        text_body: Rect::new(200.0, 0.0, 192.0, 160.0),
        right_divider: Some(Rect::new(392.0, 0.0, 8.0, 180.0)),
        ..Default::default()
    };
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        neovm_display::test_support::authority::prepare_and_activate_display_presentation_for_test(
            frame,
            presentation,
            vec![
                WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: surviving_wid,
                    regions: left_regions,
                    regions_materialized: true,
                    ..Default::default()
                },
                WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: deleted_wid,
                    regions: right_regions,
                    regions_materialized: true,
                    ..Default::default()
                },
            ],
        )
        .expect("activate presentation");
    }

    let deleted_proto = DisplayWindowId::new(deleted_wid.0 as i64);
    let hit_index = PresentedHitIndex::from_parts(
        proto_pres,
        vec![
            PresentedHitRegion::new(
                Some(deleted_proto),
                PresentedRegionKind::TextBody,
                FrameRect::new(200.0, 0.0, 192.0, 160.0).unwrap(),
                10,
            ),
            PresentedHitRegion::new(
                Some(deleted_proto),
                PresentedRegionKind::RightDivider,
                FrameRect::new(392.0, 0.0, 8.0, 180.0).unwrap(),
                20,
            ),
        ],
        vec![PresentedTextPosition::new(
            deleted_proto,
            FrameRect::new(250.0, 40.0, 13.0, 21.0).unwrap(),
            2,
            0,
            1,
        )],
    )
    .expect("hit index");
    let body_hit = hit_index
        .resolve(PresentedHitQuery::new(settled_point(
            proto_pres, 255.0, 50.0,
        )))
        .expect("resolve body")
        .expect("body hit");
    let divider_hit = hit_index
        .resolve(PresentedHitQuery::new(settled_point(
            proto_pres, 395.0, 50.0,
        )))
        .expect("resolve divider")
        .expect("divider hit");

    // Delete the right window WITHOUT activating a new presentation (inhibit-redisplay).
    neovm_display::test_support::window_deletion::delete_window_with_staged_sizes(
        &mut eval,
        deleted_wid,
    )
    .expect("delete right window");
    assert!(
        eval.frame_manager()
            .get(frame_id)
            .expect("frame")
            .find_window(deleted_wid)
            .is_none(),
        "deleted window must no longer exist in frame's live window tree"
    );

    // 1. Mouse click on the deleted window's old text body must resolve to the
    //    surviving live window, NEVER the deleted window.
    eval.command_loop_mut()
        .keyboard
        .kboard
        .presented_mouse_observation = Some(PresentedMouseObservation {
        presentation: 11,
        hit: Some(body_hit),
        x: 255.0,
        y: 50.0,
        frame_id: frame_id.0,
    });
    let frame_ref = eval.frame_manager().get(frame_id).expect("frame");
    assert!(
        crate::emacs_core::Context::make_presented_mouse_position(
            frame_ref,
            frame_id.0,
            255.0,
            50.0,
            observe_platform_now(),
            &eval
        )
        .is_none(),
        "make_presented_mouse_position must reject hits on deleted windows"
    );
    let posn = crate::emacs_core::Context::make_mouse_position(
        255.0,
        50.0,
        frame_id.0,
        observe_platform_now(),
        &eval,
    );
    let parts = neovm_value::value::list_to_vec(&posn).expect("posn list");
    assert_eq!(
        parts[0],
        Value::make_window(surviving_wid.0),
        "fallback mouse posn must resolve to the surviving live window"
    );
    assert_ne!(parts[0], split_val);

    // 2. Help-echo on the deleted window's text body must return None.
    assert!(
        eval.resolve_text_area_help_echo_event(frame_id, 255, 50)
            .is_none(),
        "help-echo must not resolve against a deleted presented window"
    );

    // 3. Tracked MouseMove on the deleted window's text body must ignore the
    //    deleted window's 13x21 glyph rect (falling back to the frame cell
    //    grid) and emit a mouse-movement posn naming the surviving live window.
    eval.eval_str("(setq track-mouse t)")
        .expect("enable track-mouse");
    let move_event = eval
        .handle_read_char_input_event(
            InputEvent::MouseMove {
                x: 255.0,
                y: 50.0,
                modifiers: Modifiers::none(),
                target_frame_id: frame_id.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("mouse move result")
        .expect("mouse-movement event");
    let move_posn =
        neovm_value::value::list_to_vec(&move_event.cons_cdr().cons_car()).expect("move posn list");
    assert_eq!(move_posn[0], Value::make_window(surviving_wid.0));
    let glyph = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .mouse_motion
        .glyph
        .expect("recorded cell-grid glyph");
    assert_ne!(
        (glyph.x, glyph.y, glyph.width, glyph.height),
        (250, 40, 13, 21),
        "the remembered glyph must not adopt a deleted window's presented glyph bounds"
    );

    // 4. MousePress on the deleted window's divider must neither start a
    //    window-edge drag nor emit the deleted window in down-mouse-1.
    eval.command_loop_mut()
        .keyboard
        .kboard
        .presented_mouse_observation = Some(PresentedMouseObservation {
        presentation: 11,
        hit: Some(divider_hit),
        x: 395.0,
        y: 50.0,
        frame_id: frame_id.0,
    });
    let press_event = eval
        .handle_read_char_input_event(
            InputEvent::MousePress {
                button: MouseButton::Left,
                x: 395.0,
                y: 50.0,
                modifiers: Modifiers::none(),
                target_frame_id: frame_id.0,
                time: observe_platform_now(),
            },
            TtyInputDecoding::KeyboardCodingSystem,
        )
        .expect("mouse press result")
        .expect("down-mouse-1 event");
    let press_parts = neovm_value::value::list_to_vec(&press_event).expect("press event");
    let press_posn = neovm_value::value::list_to_vec(&press_parts[1]).expect("press posn");
    assert_eq!(
        press_posn[0],
        Value::make_window(surviving_wid.0),
        "down-mouse-1 on a deleted window's old divider must resolve to the surviving live window"
    );
    assert!(
        !eval.presentation_origin().suppresses_layout_motion(),
        "grabbed_window_edge must not start an edge drag on a deleted window"
    );
}

#[test]
fn top_level_command_loop_resets_inhibit_quit_after_user_error_and_keyboard_quit() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    eval.set_variable("noninteractive", Value::NIL);
    eval.eval_str(
        r#"(progn
             (defvar test-1271-results nil)
             (defun test-1271-user-error ()
               (interactive)
               (user-error "synthetic command error"))
             (defun test-1271-check-after-error ()
               (interactive)
               (push (list 'after-error inhibit-quit (default-value 'inhibit-quit) quit-flag)
                     test-1271-results))
             (defun test-1271-quit ()
               (interactive)
               (keyboard-quit))
             (defun test-1271-check-after-quit ()
               (interactive)
               (push (list 'after-quit inhibit-quit (default-value 'inhibit-quit) quit-flag)
                     test-1271-results)
               (throw 'exit nil))
             (global-set-key [f6] #'test-1271-user-error)
             (global-set-key [f7] #'test-1271-check-after-error)
             (global-set-key [f8] #'test-1271-quit)
             (global-set-key [f9] #'test-1271-check-after-quit)
             (setq test-1271-next-keys '((f7 f8) (f9))
                   ring-bell-function
                   (lambda ()
                     (setq unread-command-events (pop test-1271-next-keys)))))"#,
    )
    .expect("setup 1271 commands");

    // A failing command discards what was typed ahead (GNU
    // `Fcommand_error_default_function`), so the keys after it arrive with
    // the bell, which rings after that.
    let tx = HostInputPublisher::install(&mut eval);
    tx.send(InputEvent::KeyPress {
        key: KeyEvent::named(NamedKey::F(6)),
        emacs_frame_id: 0,
    })
    .expect("queue test key");
    drop(tx);
    // Run one recursive-edit command loop (calls `command_loop_2` directly).
    eval.recursive_edit_inner()
        .expect("recursive-edit exits cleanly");
    let results = eval
        .eval_str("(nreverse test-1271-results)")
        .expect("read results");
    assert_eq!(
        crate::emacs_core::print_value(&results),
        "((after-error nil nil nil) (after-quit nil nil nil))"
    );
}

#[test]
fn pointer_hide_retries_after_host_refusal_and_syncs_child_frame_mouse_moves() {
    use crate::emacs_core::display_host::DisplayHost;
    use crate::emacs_core::eval::GuiFrameHostRequest;
    use crate::window::FrameId;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct PointerVisibilityHost {
        calls: Rc<RefCell<Vec<(FrameId, bool)>>>,
        fail_next_hide: Rc<RefCell<bool>>,
        fail_next_restore: Rc<RefCell<bool>>,
    }

    impl DisplayHost for PointerVisibilityHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn set_gui_frame_pointer_visible(
            &mut self,
            frame_id: FrameId,
            visible: bool,
        ) -> Result<(), String> {
            self.calls.borrow_mut().push((frame_id, visible));
            if !visible && *self.fail_next_hide.borrow() {
                *self.fail_next_hide.borrow_mut() = false;
                return Err("transient host hide refusal".to_string());
            }
            if visible && *self.fail_next_restore.borrow() {
                *self.fail_next_restore.borrow_mut() = false;
                return Err("transient host restore refusal".to_string());
            }
            Ok(())
        }
    }

    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let fail_next_hide = Rc::new(RefCell::new(true));
    let fail_next_restore = Rc::new(RefCell::new(true));
    eval.set_display_host(Box::new(PointerVisibilityHost {
        calls: Rc::clone(&calls),
        fail_next_hide: Rc::clone(&fail_next_hide),
        fail_next_restore: Rc::clone(&fail_next_restore),
    }));

    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let root_id = eval.frame_manager_mut().create_frame("root", 800, 600, buf);
    eval.frame_manager_mut().select_frame(root_id);
    let child_id = eval
        .frame_manager_mut()
        .create_frame("child", 200, 100, buf);
    eval.frame_manager_mut()
        .get_mut(root_id)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    {
        let child = eval.frame_manager_mut().get_mut(child_id).unwrap();
        child.set_window_system(Some(Value::symbol("neo")));
        child.parent_frame = Value::make_frame(root_id.0);
    }

    eval.set_variable("test-root-frame", Value::make_frame(root_id.0));
    eval.set_variable("test-child-frame", Value::make_frame(child_id.0));

    // 1. Default `make-pointer-invisible` is `t`. When the host refuses the
    //    first hide request, Lisp state stays visible so the next keypress retries.
    eval.make_selected_frame_pointer_invisible();
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p)").unwrap(),
        Value::T
    );
    assert_eq!(*calls.borrow(), vec![(root_id, false)]);

    // 2. Retry succeeds and marks both root and child as sharing the hidden pointer.
    eval.make_selected_frame_pointer_invisible();
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p)").unwrap(),
        Value::NIL
    );
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p test-child-frame)")
            .unwrap(),
        Value::NIL
    );
    assert_eq!(*calls.borrow(), vec![(root_id, false), (root_id, false)]);

    // 3. When the host refuses a child-frame mouse-move restore, root stays
    //    hidden so the next mouse move retries and restores both root & child.
    eval.note_mouse_move_for_frame(Some(child_id), 10, 10);
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p)").unwrap(),
        Value::NIL
    );
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p test-child-frame)")
            .unwrap(),
        Value::NIL
    );

    eval.note_mouse_move_for_frame(Some(root_id), 20, 20);
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p)").unwrap(),
        Value::T
    );
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p test-child-frame)")
            .unwrap(),
        Value::T
    );

    // 4. Typing while the child frame is selected resolves to `root_id`,
    //    hiding the shared native pointer and reporting `nil` for both frames.
    eval.frame_manager_mut().select_frame(child_id);
    eval.make_selected_frame_pointer_invisible();
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p)").unwrap(),
        Value::NIL
    );
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p test-root-frame)")
            .unwrap(),
        Value::NIL
    );

    // 5. Accepted mouse move over the child frame restores the shared root state.
    eval.note_mouse_move_for_frame(Some(child_id), 15, 15);
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p)").unwrap(),
        Value::T
    );
    assert_eq!(
        eval.eval_str("(frame-pointer-visible-p test-root-frame)")
            .unwrap(),
        Value::T
    );
    assert_eq!(
        *calls.borrow(),
        vec![
            (root_id, false),
            (root_id, false),
            (root_id, true),
            (root_id, true),
            (root_id, false),
            (root_id, true),
        ]
    );
}

/// Fixture for the pointer-motion rows: a live frame with an 8x16 cell grid
/// and a reader of host events.
struct PointerMotion {
    eval: crate::emacs_core::Context,
    frame: u64,
}

impl PointerMotion {
    fn new() -> Self {
        let mut eval = crate::test_utils::new_context();
        let buffer = eval.buffer_manager_mut().create_buffer("pointer-motion");
        let frame_id = eval
            .frame_manager_mut()
            .create_frame("pointer-motion", 800, 600, buffer);
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 8.0;
        frame.char_height = 16.0;
        Self {
            eval,
            frame: frame_id.0,
        }
    }

    fn track_mouse(&mut self, on: bool) {
        self.eval
            .obarray_mut()
            .set_symbol_value("track-mouse", if on { Value::T } else { Value::NIL });
    }

    /// The head of the Lisp event `event` produces, if it produces one.
    fn read(&mut self, event: InputEvent) -> Option<String> {
        self.eval
            .handle_read_char_input_event(event, TtyInputDecoding::KeyboardCodingSystem)
            .expect("read the event")
            .map(|event| crate::emacs_core::print_value(&event.cons_car()))
    }

    fn motion(&mut self, x: f32, y: f32) -> Option<String> {
        let target_frame_id = self.frame;
        self.read(InputEvent::MouseMove {
            x,
            y,
            modifiers: Modifiers::none(),
            target_frame_id,
            time: observe_platform_now(),
        })
    }

    fn press(&mut self, x: f32, y: f32) -> Option<String> {
        let target_frame_id = self.frame;
        self.read(InputEvent::MousePress {
            button: MouseButton::Left,
            x,
            y,
            modifiers: Modifiers::none(),
            target_frame_id,
            time: observe_platform_now(),
        })
    }
}

/// `mouse-drag-region` turns `track-mouse` on after the press.  On Windows and
/// macOS GNU keeps the glyph the pointer was over, so a hand that trembles
/// inside one character reads as a plain click; on X11 and PGTK the press
/// forgets it and the first motion is reported.
#[test]
fn trembling_inside_a_glyph_during_a_click_follows_the_host_window_system() {
    let mut pointer = PointerMotion::new();
    assert_eq!(pointer.motion(10.0, 20.0), None, "nobody tracks the mouse");
    assert_eq!(pointer.press(10.0, 20.0).as_deref(), Some("down-mouse-1"));
    pointer.track_mouse(true);
    let expected = if cfg!(any(windows, target_os = "macos")) {
        None
    } else {
        Some("mouse-movement")
    };
    assert_eq!(pointer.motion(12.0, 22.0).as_deref(), expected);
    assert_eq!(
        pointer.motion(13.0, 21.0),
        None,
        "either way the glyph is remembered now"
    );
    assert_eq!(
        pointer.motion(30.0, 20.0).as_deref(),
        Some("mouse-movement"),
        "another glyph is a movement everywhere"
    );
}

/// GNU sets `f->mouse_moved` whether or not Lisp tracks the mouse, and a
/// button press clears it: motion Lisp has not read stays readable until then.
#[test]
fn motion_nobody_read_is_reported_once_tracking_starts() {
    let mut pointer = PointerMotion::new();
    assert_eq!(pointer.motion(10.0, 20.0), None);
    pointer.track_mouse(true);
    assert_eq!(
        pointer.motion(11.0, 20.0).as_deref(),
        Some("mouse-movement"),
        "the first motion was never read"
    );
    assert_eq!(pointer.motion(12.0, 20.0), None, "now it was");
}

/// GNU `make_scroll_bar_position` (src/keyboard.c:6114): `(WINDOW AREA
/// (PORTION . WHOLE) TIMESTAMP PART)`.  GTK sends a click without modifiers;
/// Cocoa sends a press, and lisp/term/ns-win.el binds that.
#[test]
fn a_scroll_bar_event_names_its_window_ratio_and_part() {
    use neomacs_display_protocol::{
        DisplayWindowId, ScrollBarAction, ScrollBarAxis, ScrollBarDirection, ScrollBarEvent,
        ScrollBarRatio, ScrollBarToolkit,
    };
    let mut pointer = PointerMotion::new();
    let target_frame_id = pointer.frame;
    let window = pointer
        .eval
        .frame_manager()
        .get(crate::window::FrameId(target_frame_id))
        .expect("frame")
        .selected_window;
    let mut read = |toolkit, axis, action| {
        let event = pointer
            .eval
            .handle_read_char_input_event(
                InputEvent::ScrollBar {
                    event: ScrollBarEvent {
                        window: DisplayWindowId::new(window.0 as i64),
                        axis,
                        toolkit,
                        action,
                        ratio: ScrollBarRatio {
                            portion: 7,
                            whole: 20,
                        },
                    },
                    modifiers: Modifiers::none(),
                    target_frame_id,
                    time: observe_platform_now(),
                },
                TtyInputDecoding::KeyboardCodingSystem,
            )
            .expect("read the event")
            .expect("a scroll bar event is a command event");
        let elements = crate::emacs_core::value::list_to_vec(&event).expect("event list");
        let position = crate::emacs_core::value::list_to_vec(&elements[1]).expect("position");
        assert_eq!(elements.len(), 2);
        assert_eq!(position.len(), 5);
        assert_eq!(position[0], Value::make_window(window.0));
        assert!(position[3].is_fixnum(), "timestamp");
        [elements[0], position[1], position[2], position[4]]
            .map(|value| crate::emacs_core::print_value(&value))
            .join(" ")
    };
    assert_eq!(
        read(
            ScrollBarToolkit::Gtk,
            ScrollBarAxis::Vertical,
            ScrollBarAction::MoveThumb
        ),
        "mouse-1 vertical-scroll-bar (7 . 20) handle"
    );
    assert_eq!(
        read(
            ScrollBarToolkit::Gtk,
            ScrollBarAxis::Vertical,
            ScrollBarAction::End
        ),
        "mouse-1 vertical-scroll-bar (7 . 20) end-scroll"
    );
    assert_eq!(
        read(
            ScrollBarToolkit::Cocoa,
            ScrollBarAxis::Horizontal,
            ScrollBarAction::Page(ScrollBarDirection::Forward)
        ),
        "down-mouse-1 horizontal-scroll-bar (7 . 20) after-handle"
    );
}

/// A button event carries the pointer's position without being a movement.
#[test]
fn a_press_without_motion_updates_mouse_pixel_position() {
    let mut pointer = PointerMotion::new();
    pointer.press(34.0, 50.0);
    let position =
        crate::emacs_core::display_entries::builtin_mouse_pixel_position(&mut pointer.eval, &[])
            .expect("mouse-pixel-position");
    assert_eq!(
        crate::emacs_core::print_value(&position.cons_cdr()),
        "(34 . 50)"
    );
}

/// GNU `buffer_posn_from_coords` walks to the end of the buffer for a click
/// below its last line.  The position must not be the window's point, which
/// says where the cursor is and not what was clicked.
#[test]
fn a_click_below_the_text_is_at_the_end_of_the_buffer() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.buffer_manager_mut().create_buffer("below-text");
    eval.buffer_manager_mut().set_current(buffer);
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert("abcdefg");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("below-text", 200, 100, buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    // The cursor is on the first character: the click is somewhere else.
    eval.eval_str("(progn (goto-char 1) (set-window-point nil 1))")
        .expect("move point");
    let presentation = neomacs_display_protocol::PresentationId::new(1);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.char_width = 8.0;
        neovm_display::test_support::authority::prepare_and_activate_display_presentation_for_test(
            frame,
            crate::window::geometry::PresentationId::new(1),
            vec![crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                regions: crate::window::PresentedWindowRegions {
                    outer: neomacs_display_protocol::types::Rect::new(10.0, 0.0, 180.0, 90.0),
                    text_body: neomacs_display_protocol::types::Rect::new(20.0, 0.0, 160.0, 80.0),
                    ..Default::default()
                },
                regions_materialized: true,
                rows: vec![crate::window::DisplayRowSnapshot {
                    row: 0,
                    y: 0,
                    height: 16,
                    extra_line_spacing: 0,
                    start_x: 0,
                    start_col: 0,
                    end_x: 56,
                    end_col: 7,
                    start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                    end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(8)),
                    truncated_end_buffer_pos: None,
                    end_source: Default::default(),
                    leading_skip: Default::default(),
                    scrolled_start: None,
                    fringe: Default::default(),
                }],
                body_rows: vec![crate::window::PresentedBodyRowSnapshot {
                    output_row: 0,
                    body_row: 0,
                    body_y: 0,
                }],
                ..Default::default()
            }],
        )
        .unwrap();
    }
    let hit = neomacs_display_protocol::PresentedHitIndex::from_parts(
        presentation,
        vec![neomacs_display_protocol::PresentedHitRegion::new(
            Some(neomacs_display_protocol::DisplayWindowId::new(
                window_id.0 as i64,
            )),
            neomacs_display_protocol::PresentedRegionKind::TextBody,
            neomacs_display_protocol::FrameRect::new(20.0, 0.0, 160.0, 80.0).unwrap(),
            0,
        )],
        vec![],
    )
    .unwrap()
    .resolve(neomacs_display_protocol::PresentedHitQuery::new(
        settled_point(presentation, 100.0, 60.0),
    ))
    .unwrap();
    assert!(hit.is_some(), "the click is in the text area");
    feed(
        &mut eval,
        InputEvent::PresentedRegion {
            presentation: 1,
            hit,
            x: 100.0,
            y: 60.0,
            target_frame_id: frame_id.0,
        },
        frame_id,
    );
    let position = crate::emacs_core::Context::make_mouse_position(
        100.0,
        60.0,
        frame_id.0,
        observe_platform_now(),
        &eval,
    );
    // POS (X . Y) TIMESTAMP OBJECT TEXTPOS (COL . ROW) IMAGE (DX . DY) (W . H)
    assert_eq!(
        crate::emacs_core::print_value(&position.cons_cdr()),
        "(8 (80 . 60) 0 nil 8 (10 . 0) nil (24 . 60) (8 . 16))"
    );
}
