//! Re-homed frame-resize host tests (P1 B1): bodies are the display originals;
//! only the constructor line changed.
use super::*;

/// Deterministically advance past a finite `SentResizeDeadline::Until(_)`
/// deadline stamped by `x-wait-for-event-timeout` without racing wall-clock
/// sleeps against slow CI runners.
fn expire_sent_gui_resize_deadline(eval: &mut Context, fid: crate::window::FrameId) {
    use neovm_eval::emacs_core::eval::data::window_state::{GuiResizeDelivery, SentResizeDeadline};

    let pending = eval
        .frame_manager_mut()
        .get_mut(fid)
        .unwrap()
        .pending_gui_resize
        .as_mut()
        .expect("expected a Sent pending GUI resize before expiry");
    match &mut pending.delivery {
        GuiResizeDelivery::Sent { deadline, .. } => {
            assert!(
                matches!(deadline, SentResizeDeadline::Until(_)),
                "expected finite SentResizeDeadline::Until(_) from x-wait-for-event-timeout, got {deadline:?}"
            );
            *deadline = SentResizeDeadline::Until(
                std::time::Instant::now() - std::time::Duration::from_millis(1),
            );
        }
        other => panic!("expected GuiResizeDelivery::Sent before expiry, got {other:?}"),
    }
}

#[test]
fn overlapping_native_observations_commit_actual_grid_before_font_changes() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.edit.buffers.create_buffer("*overlapping-resize*");
    let fid = eval
        .frame_manager_mut()
        .create_frame("overlapping", 800, 600, buffer);
    let frame = eval.frame_manager_mut().get_mut(fid).unwrap();
    frame.set_window_system(Some(Value::symbol("neo")));
    frame.char_width = 8.0;
    frame.char_height = 16.0;
    for (key, value) in [
        ("vertical-scroll-bars", Value::NIL),
        ("left-fringe", Value::fixnum(0)),
        ("right-fringe", Value::fixnum(0)),
    ] {
        frame.set_parameter(Value::symbol(key), value);
    }
    frame.resize_pixelwise(800, 600);
    let host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
    let requests = host.resized.clone();
    eval.set_display_host(Box::new(host));
    let realize_req = GuiFrameHostRequest::for_frame(eval.frame_manager().get(fid).unwrap());
    eval.with_local_display_host(|_ctx, host| host.realize_gui_frame(realize_req))
        .unwrap()
        .unwrap();
    // Use a generous finite timeout so the unexpired assertion below cannot
    // race against slow CI runners, then deterministically pass the deadline.
    eval.eval_str("(setq x-wait-for-event-timeout 10.0)")
        .unwrap();
    eval.eval_str("(set-frame-width nil 91)").unwrap();
    let a = requests.borrow().last().unwrap().clone();
    eval.eval_str("(set-frame-width nil 101)").unwrap();
    let b = requests.borrow().last().unwrap().clone();
    let other = eval
        .frame_manager_mut()
        .create_frame("other", 300, 200, buffer);
    let tx = crate::host_input::HostInputPublisher::install(&mut eval);

    for event in [
        neovm_eval::emacs_core::eval::keyboard::InputEvent::Focus {
            focused: true,
            emacs_frame_id: fid.0,
        },
        neovm_eval::emacs_core::eval::keyboard::InputEvent::Resize {
            width: a.width,
            height: a.height,
            scale_factor: 2.0,
            emacs_frame_id: fid.0,
        },
        neovm_eval::emacs_core::eval::keyboard::InputEvent::Resize {
            width: 320,
            height: 240,
            scale_factor: 1.0,
            emacs_frame_id: other.0,
        },
        neovm_eval::emacs_core::eval::keyboard::InputEvent::key_press(
            neovm_eval::emacs_core::eval::keyboard::KeyEvent::char('r'),
        ),
    ] {
        tx.send(event).unwrap();
    }
    // GNU geometry readers are pure field readers (src/frame.c:4381-4395):
    // the queued ConfigureNotify observations are not adopted by a query.
    assert_eq!(
        eval.eval_str("(frame-native-width)").unwrap().as_int(),
        Some(800),
        "reader must report the committed width before the event point"
    );
    assert_eq!(
        (
            eval.frame_manager().get(other).unwrap().width,
            eval.frame_manager().get(other).unwrap().height
        ),
        (300, 200),
        "reader must not adopt the other frame's queued observation"
    );
    // The input-service boundary (GNU `gobble_input`, src/keyboard.c:8072)
    // adopts both queued native observations.
    eval.service_wait_request_special_input_events()
        .expect("service special input");
    assert_eq!(
        eval.eval_str("(frame-native-width)").unwrap().as_int(),
        Some(a.width as i64)
    );
    assert_eq!(
        (
            eval.frame_manager().get(other).unwrap().width,
            eval.frame_manager().get(other).unwrap().height
        ),
        (320, 240)
    );
    assert_eq!(eval.read_char().unwrap(), Value::fixnum('r' as i64));
    // Under Neomacs's retire-on-own-evidence rule (F2), the late untagged
    // Resize from `a` updates committed geometry (`frame-native-width` ==
    // a.width) without letting `a` prematurely retire newer unexpired request
    // `b`. On X11, no tagged completion is emitted for a mismatched configure;
    // once `b`'s `x-wait-for-event-timeout` deadline elapses, `active_pending_gui_resize`
    // treats `b` as expired and the subsequent font change rescales the actual
    // native 91 columns rather than rejected 101.
    assert_eq!(
        eval.frame_manager()
            .get(fid)
            .unwrap()
            .active_pending_gui_resize()
            .map(|pending| pending.request_id),
        b.resize_request_id
    );
    expire_sent_gui_resize_deadline(&mut eval, fid);
    assert!(
        eval.frame_manager()
            .get(fid)
            .unwrap()
            .active_pending_gui_resize()
            .is_none(),
        "expired Sent request must be treated as gone without a tagged completion"
    );
    eval.eval_str("(modify-frame-parameters nil '((left . 10)))")
        .unwrap();
    eval.eval_str(
        r#"(let ((x-wait-for-event-timeout 1.0))
             (internal-set-lisp-face-attribute 'default :font "Remapped Mono-24" nil))"#,
    )
    .unwrap();
    let c = requests.borrow().last().unwrap().clone();
    assert_eq!(
        c.width,
        91 * 16,
        "font resizing must use the latest actual native grid"
    );
    for observed in [&b, &b, &c] {
        eval.apply_resize_input_event(observed.width, observed.height, 1.0, fid.0, false)
            .expect("resize redisplay");
        assert_eq!(
            eval.eval_str("(frame-native-width)").unwrap().as_int(),
            Some(observed.width as i64)
        );
    }
    assert!(
        eval.frame_manager()
            .get(fid)
            .unwrap()
            .pending_gui_resize
            .is_none(),
        "matching native observation for c retires c"
    );
    eval.apply_resize_input_event(84 * 16, c.height, 1.0, fid.0, false)
        .expect("resize redisplay");
    assert_eq!(
        eval.eval_str("(frame-text-cols)").unwrap().as_int(),
        Some(84),
        "a later unsolicited allocation remains authoritative"
    );
}

#[test]
fn explicit_resize_is_delivered_before_an_inhibited_font_change() {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval.edit.buffers.create_buffer("*font-resize*");
    let fid = eval
        .frame_manager_mut()
        .create_frame("F1", 800, 600, buffer);
    let frame = eval.frame_manager_mut().get_mut(fid).unwrap();
    frame.set_window_system(Some(Value::symbol("neo")));
    frame.char_width = 8.0;
    frame.char_height = 16.0;
    let host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
    let requests = host.resized.clone();
    eval.set_display_host(Box::new(host));
    eval.eval_str("(internal-set-lisp-face-attribute 'default :font \"Remapped Mono-24\" nil)")
        .unwrap();
    assert_eq!(requests.borrow().len(), 1);
    // UNATTESTED as a GNU X-window measurement. This host fixture checks the
    // inhibit-1 delivery rule from src/frame.c:5307 and :885-900: the explicit
    // 80x25 is the second host request, sent before any geometry read.
    eval.eval_str("(modify-frame-parameters nil '((width . 80) (height . 25)))")
        .unwrap();
    assert_eq!(
        requests.borrow().len(),
        2,
        "explicit width/height is delivered without a geometry query"
    );
    assert_eq!(
        (requests.borrow()[1].width, requests.borrow()[1].height),
        (1312, 800),
        "80x25 at the opened 16x32 cell, plus 32px of horizontal chrome"
    );
    assert!(
        eval.frame_manager()
            .get(fid)
            .unwrap()
            .pending_gui_resize
            .is_some_and(|pending| !pending.is_queued()),
        "an explicit size must be sent immediately and not stay queued"
    );

    let mut host = RecordingDisplayHost::with_resolved_frame_font(resolved_frame_font(
        "Small Mono",
        "SmallMono-Regular",
        128,
        FontPxProbeResult {
            pixel_size: 17,
            height: 18,
            ascent: 14,
            descent: 4,
            max_width: 9,
            space_width: 9,
            average_width: 9,
        },
    ));
    host.resized = requests.clone();
    eval.set_display_host(Box::new(host));
    eval.eval_str("(setq frame-inhibit-implied-resize t)")
        .unwrap();
    eval.eval_str("(internal-set-lisp-face-attribute 'default :font \"Small Mono-13\" nil)")
        .unwrap();
    assert_eq!(
        requests.borrow().len(),
        2,
        "an inhibited font change keeps the delivered pixels and sends nothing more"
    );

    let tx = crate::host_input::HostInputPublisher::install(&mut eval);
    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::Resize {
        width: 752,
        height: 450,
        scale_factor: 1.0,
        emacs_frame_id: fid.0,
    })
    .unwrap();
    // GNU geometry readers are pure field readers (src/frame.c:4381-4395):
    // the queued ConfigureNotify is not adopted by a query.
    let before = eval.eval_str("(frame-native-width)").unwrap().as_int();
    assert_eq!(
        before,
        Some(800),
        "reader must report the committed width before the event point"
    );
    assert_eq!(
        requests.borrow().len(),
        2,
        "a geometry query must not rediscover an explicit size that was already sent"
    );
    // The input-service boundary (GNU `gobble_input`, src/keyboard.c:8072)
    // adopts the queued native observation.
    eval.service_wait_request_special_input_events()
        .expect("service special input");
    assert_eq!(eval.frame_manager().get(fid).unwrap().width, 752);
}

struct ChromeResizeFixture {
    eval: Context,
    frame_id: crate::window::FrameId,
    requests: std::rc::Rc<std::cell::RefCell<Vec<GuiFrameHostRequest>>>,
    initial_height: u32,
    menu_height: u32,
    tool_bar_height: u32,
}

#[test]
fn asynchronous_rejected_resize_commits_native_grid_before_later_font_change() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.mark_realized();
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);
    fixture
        .eval
        .eval_str(
            "(let ((x-wait-for-event-timeout 0.01))
               (set-frame-width nil 101)
               (set-frame-width nil 101))",
        )
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 2);
    // Attested linux-gtk3 evidence in tmp/guimac/N607-async-rejected-probe:
    // restored_before_font is 91 columns / 760px on GNU and 101 / 760px on
    // Neo; the subsequent font gives GNU 91 / 1488px and Neo 101 / 1648px.
    // On a realized frame, an asynchronously rejected resize expires after
    // `x-wait-for-event-timeout` and retires the timed-out Sent request so
    // the restored 91-column native allocation governs the later font change.
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .is_none(),
        "timed-out rejected resize must retire its Sent request"
    );
    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::Resize {
        width: 91 * 8,
        height: fixture.initial_height,
        scale_factor: 1.0,
        emacs_frame_id: fixture.frame_id.0,
    })
    .unwrap();
    // GNU geometry readers are pure field readers (src/frame.c:4381-4395):
    // the queued ConfigureNotify is not adopted by a query.
    fixture.eval.eval_str("(frame-native-width)").unwrap();
    fixture.assert_geometry(100, 35, 560);
    // The input-service boundary (GNU `gobble_input`, src/keyboard.c:8072)
    // adopts the queued native observation.
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    fixture.assert_geometry(91, 35, 560);
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .is_none()
    );

    let host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
    let requests = host.resized.clone();
    fixture.eval.set_display_host(Box::new(host));
    fixture
        .eval
        .eval_str(
            r#"(let ((x-wait-for-event-timeout nil))
                 (internal-set-lisp-face-attribute 'default :font "Remapped Mono-24" nil))"#,
        )
        .unwrap();
    assert_eq!(requests.borrow().last().unwrap().width, 91 * 16);
    assert_eq!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .unwrap()
            .total_lines,
        35
    );
}

#[test]
fn nil_timeout_rejected_resize_expires_immediately_before_font_and_chrome_changes() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.mark_realized();
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);
    fixture
        .eval
        .eval_str(
            "(let ((x-wait-for-event-timeout nil))
               (set-frame-width nil 101)
               (set-frame-width nil 101))",
        )
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 2);
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .active_pending_gui_resize()
            .is_none(),
        "x-wait-for-event-timeout nil must expire the Sent request immediately"
    );
    // Untagged Resize 91*8 with no tagged completion.
    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::Resize {
        width: 91 * 8,
        height: fixture.initial_height,
        scale_factor: 1.0,
        emacs_frame_id: fixture.frame_id.0,
    })
    .unwrap();
    // GNU geometry readers are pure field readers (src/frame.c:4381-4395):
    // the queued ConfigureNotify is not adopted by a query.
    fixture.eval.eval_str("(frame-native-width)").unwrap();
    fixture.assert_geometry(100, 35, 560);
    // The input-service boundary (GNU `gobble_input`, src/keyboard.c:8072)
    // adopts the queued native observation.
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    fixture.assert_geometry(91, 35, 560);

    // Chrome resize (`chrome_resize.rs` / `frame_text_pixels_after_sent_resize`)
    // must also treat the expired Sent(101) as gone and preserve committed 91 cols.
    // Use `tab-bar-lines` with implied resize uninhibited: it participates in
    // core implied chrome resizing on every GUI platform (unlike `tool-bar-lines`,
    // which is Linux/GTK-only) and adjusts only vertical chrome.
    fixture
        .eval
        .eval_str(
            "(let ((x-wait-for-event-timeout nil)
                   (frame-inhibit-implied-resize nil))
               (modify-frame-parameters nil '((tab-bar-lines . 1))))",
        )
        .unwrap();
    assert_eq!(
        fixture.requests.borrow().len(),
        3,
        "tab-bar-lines change must emit an implied chrome resize request on every GUI platform"
    );
    assert_eq!(
        fixture.requests.borrow().last().unwrap().width,
        91 * 8,
        "chrome resize after nil-timeout rejected resize must use committed 91 cols"
    );

    let host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
    let requests = host.resized.clone();
    fixture.eval.set_display_host(Box::new(host));
    fixture
        .eval
        .eval_str(
            r#"(let ((x-wait-for-event-timeout nil))
                 (internal-set-lisp-face-attribute 'default :font "Remapped Mono-24" nil))"#,
        )
        .unwrap();
    assert_eq!(
        requests.borrow().last().unwrap().width,
        91 * 16,
        "font change after nil-timeout rejected resize must use committed 91 cols"
    );
}

#[test]
fn non_waitable_rejected_resize_expires_after_timeout_before_font_change() {
    // Realized frame with no HostInputPublisher installed ->
    // `!can_wait_for_live_gui_configure`, so
    // `wait_for_live_gui_resize_after_request` returns early without a wait loop.
    // The Sent deadline must still expire on every reader (font, chrome, pixels).
    let mut fixture = ChromeResizeFixture::new();
    fixture.mark_realized();
    fixture
        .eval
        .eval_str(
            "(let ((x-wait-for-event-timeout 0.01))
               (set-frame-width nil 101)
               (set-frame-width nil 101))",
        )
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 2);
    std::thread::sleep(std::time::Duration::from_millis(15));
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .active_pending_gui_resize()
            .is_none(),
        "non-waitable Sent request must still expire once x-wait-for-event-timeout elapses"
    );
    fixture
        .eval
        .apply_resize_input_event(
            91 * 8,
            fixture.initial_height,
            1.0,
            fixture.frame_id.0,
            false,
        )
        .unwrap();
    fixture.assert_geometry(91, 35, 560);

    let host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
    let requests = host.resized.clone();
    fixture.eval.set_display_host(Box::new(host));
    fixture
        .eval
        .eval_str(r#"(internal-set-lisp-face-attribute 'default :font "Remapped Mono-24" nil)"#)
        .unwrap();
    assert_eq!(
        requests.borrow().last().unwrap().width,
        91 * 16,
        "font change after non-waitable expired resize must use committed 91 cols"
    );
}

#[test]
fn explicit_resize_is_delivered_and_retires_on_expiry_before_later_font_change() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.mark_realized();
    // UNATTESTED as a GNU X-window measurement. The host fixture's contract is
    // the inhibit-1 rule: 90x40 is delivered immediately; a mismatched untagged
    // X11 native Resize updates committed geometry while Sent is active, and
    // once Sent's `x-wait-for-event-timeout` deadline expires, no unsent 90x40
    // survives into the later font change.
    fixture
        .eval
        .eval_str(r#"(internal-set-lisp-face-attribute 'default :font "Chrome Mono-14" nil)"#)
        .unwrap();
    fixture
        .eval
        .eval_str(
            "(let ((x-wait-for-event-timeout 10.0))
               (modify-frame-parameters nil '((width . 90) (height . 40))))",
        )
        .unwrap();
    assert_eq!(
        fixture.requests.borrow().len(),
        1,
        "explicit width/height is delivered without a geometry query"
    );
    let request_id = fixture
        .requests
        .borrow()
        .last()
        .unwrap()
        .resize_request_id
        .expect("explicit resize serial");
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .active_pending_gui_resize()
            .is_some_and(|pending| !pending.is_queued()),
        "an explicit size must be sent immediately and not stay queued"
    );
    fixture
        .eval
        .apply_resize_input_event(760, fixture.initial_height, 1.0, fixture.frame_id.0, false)
        .unwrap();
    assert_eq!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .width,
        760
    );
    assert_eq!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .active_pending_gui_resize()
            .map(|pending| (pending.request_id, pending.committed_cols)),
        Some((request_id, 95)),
        "mismatched untagged native Resize updates committed cols while Sent is unexpired"
    );
    expire_sent_gui_resize_deadline(&mut fixture.eval, fixture.frame_id);
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .active_pending_gui_resize()
            .is_none(),
        "expired Sent request leaves no active explicit grid"
    );

    let host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
    let requests = host.resized.clone();
    fixture.eval.set_display_host(Box::new(host));
    fixture
        .eval
        .eval_str(r#"(internal-set-lisp-face-attribute 'default :font "Remapped Mono-24" nil)"#)
        .unwrap();
    let font_request = requests.borrow().last().unwrap().clone();
    assert_eq!(
        font_request.width, 1520,
        "95 adopted columns at the new 16px cell, not an unsent 90"
    );
    let pending = fixture
        .eval
        .frame_manager()
        .get(fixture.frame_id)
        .unwrap()
        .active_pending_gui_resize()
        .map(|pending| (pending.total_lines, pending.is_queued()));
    assert_eq!(pending, Some((35, false)), "pending after the font change");
}

#[test]
fn native_resize_keeps_input_order_after_delivered_explicit_size() {
    use neovm_eval::emacs_core::eval::keyboard::{InputEvent, KeyEvent};

    for staged in [false, true] {
        let mut fixture = ChromeResizeFixture::new();
        fixture
            .eval
            .eval_str(r#"(internal-set-lisp-face-attribute 'default :font "Chrome Mono-14" nil)"#)
            .unwrap();
        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((width . 90) (height . 40)))")
            .unwrap();
        assert_eq!(
            fixture.requests.borrow().len(),
            1,
            "explicit width/height is delivered before input is drained"
        );
        assert!(
            fixture
                .eval
                .frame_manager()
                .get(fixture.frame_id)
                .unwrap()
                .pending_gui_resize
                .is_some_and(|pending| !pending.is_queued())
        );
        let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);
        for event in [
            InputEvent::Focus {
                focused: true,
                emacs_frame_id: fixture.frame_id.0,
            },
            InputEvent::Resize {
                width: 760,
                height: fixture.initial_height,
                scale_factor: 1.0,
                emacs_frame_id: fixture.frame_id.0,
            },
            InputEvent::key_press(KeyEvent::char('r')),
        ] {
            tx.send(event).unwrap();
        }
        if staged {
            // Exercise the keyboard deque in addition to direct receiver drain.
            assert!(
                fixture
                    .eval
                    .stage_next_host_input_event_if_available()
                    .unwrap()
            );
            assert!(
                fixture
                    .eval
                    .stage_next_host_input_event_if_available()
                    .unwrap()
            );
        }

        let outcome = fixture
            .eval
            .service_wait_request_special_input_events()
            .expect("service special input");
        assert!(
            outcome.has_resize_activity(),
            "native observation must adopt at the input-service event point after an explicit size was delivered; staged={staged}"
        );
        let frame = fixture.eval.frame_manager().get(fixture.frame_id).unwrap();
        assert_eq!(frame.width, 760);
        assert!(
            frame
                .pending_gui_resize
                .is_some_and(|pending| !pending.is_queued() && pending.committed_cols == 95),
            "mismatched untagged native Resize updates committed cols while keeping Sent pending; staged={staged}"
        );
        assert_eq!(
            fixture.requests.borrow().len(),
            1,
            "sync must not send the explicit size again"
        );
        assert!(matches!(
            fixture
                .eval
                .command_loop()
                .keyboard
                .pending_input_events
                .front(),
            Some(InputEvent::Focus { focused: true, .. })
        ));
        assert_eq!(
            fixture
                .eval
                .command_loop()
                .keyboard
                .pending_input_events
                .len(),
            2
        );

        fixture.eval.eval_str("(frame-native-width)").unwrap();
        assert_eq!(
            fixture.requests.borrow().len(),
            1,
            "a geometry query must not send an explicit size that was already delivered"
        );
        assert_eq!(fixture.eval.read_char().unwrap(), Value::fixnum('r' as i64));
    }
}

#[test]
fn rejected_resize_completion_retires_intent_before_later_font_change() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.eval.eval_str("(set-frame-width nil 101)").unwrap();
    let request = fixture.requests.borrow().last().unwrap().clone();
    let request_id = request.resize_request_id.expect("pending request serial");
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);
    for _ in 0..2 {
        tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::Resize {
            width: 800,
            height: fixture.initial_height,
            scale_factor: 2.0,
            emacs_frame_id: fixture.frame_id.0,
        })
        .unwrap();
        tx.send(
            neovm_eval::emacs_core::eval::keyboard::InputEvent::ResizeRequestCompleted {
                request_id,
                emacs_frame_id: fixture.frame_id.0,
            },
        )
        .unwrap();
    }
    // GNU geometry readers are pure field readers (src/frame.c:4381-4395):
    // neither the queued resize nor its tagged completion is applied by a
    // query, so the dispatched request is still pending after the reader.
    fixture.eval.eval_str("(frame-native-width)").unwrap();
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .is_some(),
        "a geometry query must not retire the dispatched request"
    );
    fixture.assert_geometry(100, 35, 560);
    // The input-service boundary (GNU `gobble_input`, src/keyboard.c:8072)
    // adopts the native observation and retires the tagged request.
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    fixture.assert_geometry(100, 35, 560);
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .is_none()
    );

    // Rejected intent must not reappear when a later font change rescales
    // the settled grid, even though the native allocation never hit 101.
    let host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
    let font_requests = host.resized.clone();
    fixture.eval.set_display_host(Box::new(host));
    fixture
        .eval
        .eval_str(r#"(internal-set-lisp-face-attribute 'default :font "Remapped Mono-24" nil)"#)
        .unwrap();
    assert_eq!(font_requests.borrow().last().unwrap().width, 100 * 16);
}

#[test]
fn failed_resize_dispatch_restores_intent_without_reusing_the_serial() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.eval.eval_str("(set-frame-width nil 101)").unwrap();
    let previous = fixture
        .eval
        .frame_manager()
        .get(fixture.frame_id)
        .unwrap()
        .pending_gui_resize
        .unwrap();
    let host = RecordingDisplayHost::new();
    let fail_resize = host.fail_resize().clone();
    fail_resize.set(true);
    fixture.eval.set_display_host(Box::new(host));
    assert!(fixture.eval.eval_str("(set-frame-width nil 102)").is_err());
    assert_eq!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize,
        Some(previous)
    );
    fail_resize.set(false);
    fixture.eval.eval_str("(set-frame-width nil 103)").unwrap();
    let latest = fixture
        .eval
        .frame_manager()
        .get(fixture.frame_id)
        .unwrap()
        .pending_gui_resize
        .unwrap();
    assert!(latest.request_id.get() > previous.request_id.get() + 1);
}

#[test]
fn older_completion_does_not_retire_a_newer_identical_resize_target() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.eval.eval_str("(set-frame-width nil 101)").unwrap();
    let first = fixture.requests.borrow().last().unwrap().clone();
    fixture.eval.eval_str("(set-frame-width nil 101)").unwrap();
    let second = fixture.requests.borrow().last().unwrap().clone();
    assert_eq!((first.width, first.height), (second.width, second.height));
    assert_ne!(first.resize_request_id, second.resize_request_id);
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);
    // Isolate serial-only terminal replies here. An authoritative Resize
    // separately retires all dispatched intent (GNU dispnew.c:6714-6728).
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::ResizeRequestCompleted {
            request_id: first.resize_request_id.unwrap(),
            emacs_frame_id: fixture.frame_id.0,
        },
    )
    .unwrap();
    fixture.eval.eval_str("(frame-native-width)").unwrap();
    assert_eq!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .unwrap()
            .request_id,
        second.resize_request_id.unwrap()
    );
    // GNU `adjust_frame_size` clears `f->new_size_p = false` (src/frame.c:984),
    // so `frame-parameter 'width` reports committed `FRAME_COLS` (100) while the
    // second resize request is still unacknowledged.
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-parameter nil 'width)")
            .unwrap()
            .as_int(),
        Some(100)
    );
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::ResizeRequestCompleted {
            request_id: second.resize_request_id.unwrap(),
            emacs_frame_id: fixture.frame_id.0,
        },
    )
    .unwrap();
    fixture.eval.eval_str("(frame-native-width)").unwrap();
    fixture.assert_geometry(100, 35, 560);
}

#[test]
fn window_moved_event_updates_frame_position_and_left_top_parameters() {
    let mut fixture = ChromeResizeFixture::new();
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);

    assert_eq!(
        fixture
            .eval
            .eval_str(
                "(list (frame-position) (frame-parameter nil 'left) (frame-parameter nil 'top))"
            )
            .unwrap(),
        Value::list(vec![
            Value::cons(Value::fixnum(0), Value::fixnum(0)),
            Value::NIL,
            Value::NIL,
        ])
    );

    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowMoved {
            x: 250,
            y: 190,
            emacs_frame_id: fixture.frame_id.0,
            notify: neovm_core::window::WindowMoveNotify::DispatchMoveFrame,
        },
    )
    .unwrap();
    fixture
        .eval
        .service_wait_request_special_input_events()
        .unwrap();

    assert_eq!(
        fixture
            .eval
            .eval_str(
                "(list (frame-position) (frame-parameter nil 'left) (frame-parameter nil 'top))"
            )
            .unwrap(),
        Value::list(vec![
            Value::cons(Value::fixnum(250), Value::fixnum(190)),
            Value::fixnum(250),
            Value::fixnum(190),
        ])
    );

    // Secondary monitor positioned to the left of the primary display produces
    // negative outer coordinates; those must round-trip intact.
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowMoved {
            x: -1440,
            y: 120,
            emacs_frame_id: fixture.frame_id.0,
            notify: neovm_core::window::WindowMoveNotify::DispatchMoveFrame,
        },
    )
    .unwrap();
    fixture
        .eval
        .service_wait_request_special_input_events()
        .unwrap();

    assert_eq!(
        fixture
            .eval
            .eval_str(
                "(list (frame-position) (frame-parameter nil 'left) (frame-parameter nil 'top))"
            )
            .unwrap(),
        Value::list(vec![
            Value::cons(Value::fixnum(-1440), Value::fixnum(120)),
            Value::fixnum(-1440),
            Value::fixnum(120),
        ])
    );
}

#[test]
fn window_fullscreen_changed_clears_maximized_after_external_resize_and_preserves_partial_modes() {
    use neovm_value::display_vocab::FrameFullscreen;

    let mut fixture = ChromeResizeFixture::new();
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);

    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((fullscreen . maximized)))")
        .unwrap();
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-parameter nil 'fullscreen)")
            .unwrap(),
        Value::symbol("maximized")
    );

    // External WM resize/unmaximize reports the new geometry and windowed state.
    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::Resize {
        width: 700,
        height: 400,
        scale_factor: 1.0,
        emacs_frame_id: fixture.frame_id.0,
    })
    .unwrap();
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowFullscreenChanged {
            fullscreen: FrameFullscreen::Windowed,
            emacs_frame_id: fixture.frame_id.0,
        },
    )
    .unwrap();
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-parameter nil 'fullscreen)")
            .unwrap(),
        Value::NIL
    );

    // WM-driven maximize and fullboth updates reflect on the frame parameter.
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowFullscreenChanged {
            fullscreen: FrameFullscreen::Maximized,
            emacs_frame_id: fixture.frame_id.0,
        },
    )
    .unwrap();
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-parameter nil 'fullscreen)")
            .unwrap(),
        Value::symbol("maximized")
    );

    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowFullscreenChanged {
            fullscreen: FrameFullscreen::Fullboth,
            emacs_frame_id: fixture.frame_id.0,
        },
    )
    .unwrap();
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-parameter nil 'fullscreen)")
            .unwrap(),
        Value::symbol("fullboth")
    );

    // Preserve explicit `fullscreen` symbol when WM reports fullboth, and clear
    // it when WM restores windowed mode.
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((fullscreen . fullscreen)))")
        .unwrap();
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowFullscreenChanged {
            fullscreen: FrameFullscreen::Fullboth,
            emacs_frame_id: fixture.frame_id.0,
        },
    )
    .unwrap();
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-parameter nil 'fullscreen)")
            .unwrap(),
        Value::symbol("fullscreen")
    );
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowFullscreenChanged {
            fullscreen: FrameFullscreen::Windowed,
            emacs_frame_id: fixture.frame_id.0,
        },
    )
    .unwrap();
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-parameter nil 'fullscreen)")
            .unwrap(),
        Value::NIL
    );

    // Partial modes not tracked by winit (`fullwidth` / `fullheight`) are not
    // clobbered by a windowed notification.
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((fullscreen . fullwidth)))")
        .unwrap();
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowFullscreenChanged {
            fullscreen: FrameFullscreen::Windowed,
            emacs_frame_id: fixture.frame_id.0,
        },
    )
    .unwrap();
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-parameter nil 'fullscreen)")
            .unwrap(),
        Value::symbol("fullwidth")
    );
}

impl ChromeResizeFixture {
    fn new() -> Self {
        crate::test_utils::init_test_tracing();
        let mut eval = crate::test_utils::new_context();
        let buffer = eval.edit.buffers.create_buffer("*chrome-resize*");
        let frame_id = eval
            .frame_manager_mut()
            .create_frame("chrome-resize", 800, 610, buffer);
        eval.frame_manager_mut().select_frame(frame_id);
        let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.displays_chrome = true;
        frame.char_width = 8.0;
        frame.char_height = 16.0;
        frame.font_pixel_size = 14.0;
        for (key, value) in [
            ("vertical-scroll-bars", Value::NIL),
            ("horizontal-scroll-bars", Value::NIL),
            ("left-fringe", Value::fixnum(0)),
            ("right-fringe", Value::fixnum(0)),
            ("internal-border-width", Value::fixnum(0)),
            // GNU NS projects its application menu globally, with no frame
            // menu rows (nsfns.m:610). This host-only fixture models that
            // allocation without loading frame.el or creating an AppKit menu.
            (
                "menu-bar-lines",
                Value::fixnum(if cfg!(target_os = "macos") { 0 } else { 1 }),
            ),
            ("tool-bar-lines", Value::fixnum(1)),
            ("tab-bar-lines", Value::fixnum(0)),
            ("min-width", Value::fixnum(10)),
            ("min-height", Value::fixnum(5)),
        ] {
            frame.set_parameter(Value::symbol(key), value);
        }
        frame.sync_bar_heights_from_parameters();
        // This fixture is a live frame after the first tool-bar allocation.
        // `FRAME_TOOLBAR_HEIGHT` is already stored (gtkutil.c:5804). Rows that
        // start before that allocation set `ToolkitToolBar::Unallocated`.
        frame.toolkit_tool_bar = crate::window::ToolkitToolBar::Allocated;
        // Keep the text allocation fixed across frontend chrome models. GNU
        // NS has a global screen menu bar (`nsfns.m:610`) and an external
        // `NSToolbar` (`nsfns.m:723-771, 3606-3607`), reserving 0 in-window
        // pixels for both; GTK/Win32 reserve in-window bands.
        let menu_height = frame.menu_bar_height;
        let tool_bar_height = frame.tool_bar_height;
        let initial_height = 560 + frame.external_bar_height();
        frame.resize_pixelwise(800, initial_height);
        let host = RecordingDisplayHost::with_resolved_frame_font(resolved_frame_font(
            "Chrome Mono",
            "ChromeMono-Regular",
            140,
            FontPxProbeResult {
                pixel_size: 14,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 8,
                space_width: 8,
                average_width: 8,
            },
        ));
        let requests = host.resized.clone();
        eval.set_display_host(Box::new(host));
        eval.eval_str("(setq frame-inhibit-implied-resize '(tab-bar-lines))")
            .unwrap();
        Self {
            eval,
            frame_id,
            requests,
            initial_height,
            menu_height,
            tool_bar_height,
        }
    }

    fn mark_realized(&mut self) {
        let (width, height, title, geometry_hints, visibility) = {
            let frame = self.eval.frame_manager().get(self.frame_id).unwrap();
            (
                frame.width,
                frame.height,
                frame.host_title_lisp_string(),
                frame.gui_geometry_hints(),
                frame.visibility,
            )
        };
        self.eval
            .with_local_display_host(|_ctx, host| {
                host.realize_gui_frame(GuiFrameHostRequest {
                    resize_request_id: None,
                    frame_id: self.frame_id,
                    width,
                    height,
                    title,
                    geometry_hints,
                    visibility,
                    decorated: true,
                    fullscreen: None,
                })
            })
            .unwrap()
            .unwrap();
    }

    fn acknowledge(&mut self, request: &GuiFrameHostRequest) {
        assert_eq!(request.frame_id, self.frame_id);
        self.eval
            .apply_resize_input_event(request.width, request.height, 1.0, self.frame_id.0, false)
            .unwrap();
    }

    fn assert_geometry(&mut self, columns: i64, rows: i64, native_height: i64) {
        let actual = self
            .eval
            .eval_str(
                "(list (frame-parameter nil 'width) (frame-parameter nil 'height)
                       (frame-native-height) (frame-char-height)
                       (cdr (assq 'width (frame-parameters)))
                       (cdr (assq 'height (frame-parameters))))",
            )
            .unwrap();
        assert_eq!(
            list_to_vec(&actual).unwrap(),
            vec![
                Value::fixnum(columns),
                Value::fixnum(rows),
                Value::fixnum(native_height),
                Value::fixnum(16),
                Value::fixnum(columns),
                Value::fixnum(rows),
            ]
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn toolbar_implied_resize_preserves_text_geometry_with_canonical_policy() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.assert_geometry(100, 35, 560);
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
        .unwrap();
    let off = fixture.requests.borrow().last().unwrap().clone();
    assert_eq!((off.width, off.height), (800, 576));
    fixture.acknowledge(&off);
    fixture.assert_geometry(100, 35, 560);

    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 1)))")
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 2);
    let on = fixture.requests.borrow().last().unwrap().clone();
    assert_eq!((on.width, on.height), (800, 610));
    fixture.acknowledge(&on);
    fixture.assert_geometry(100, 35, 560);
}

#[test]
fn toolbar_implied_resize_honors_true_parameter_list_and_force_inhibition() {
    for policy in ["t", "'(tool-bar-lines)", "'force"] {
        let mut fixture = ChromeResizeFixture::new();
        fixture
            .eval
            .eval_str(&format!("(setq frame-inhibit-implied-resize {policy})"))
            .unwrap();
        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
            .unwrap();
        assert!(fixture.requests.borrow().is_empty(), "policy {policy}");
        assert_eq!(
            fixture
                .eval
                .frame_manager()
                .get(fixture.frame_id)
                .unwrap()
                .height,
            fixture.initial_height
        );
        // Dropping an in-window tool bar under implied-resize inhibition frees
        // `fixture.tool_bar_height` px for the text area (34 px -> 594 px / 37
        // rows on GTK/Win32). On macOS (`uses_native_macos_tool_bar`), the tool
        // bar is an external `NSToolbar` (`nsfns.m:723-771, 3606-3607`) with
        // 0 in-window height, so native height stays 560 px (35 rows).
        let expected_native = 560 + i64::from(fixture.tool_bar_height);
        fixture.assert_geometry(100, expected_native / 16, expected_native);
    }
}

#[test]
fn allocated_explicit_size_includes_the_tool_bar_under_inhibition() {
    for form in [
        "(modify-frame-parameters nil '((width . 90) (height . 40)))",
        "(set-frame-size nil 90 40)",
    ] {
        let mut fixture = ChromeResizeFixture::new();
        fixture
            .eval
            .eval_str("(setq frame-inhibit-implied-resize t)")
            .unwrap();
        fixture.requests.borrow_mut().clear();
        fixture.eval.eval_str(form).unwrap();
        assert_eq!(fixture.requests.borrow().len(), 1, "{form}");
        let request = fixture.requests.borrow()[0].clone();
        let (toolbar, native_macos_toolbar) = {
            let frame = fixture.eval.frame_manager().get(fixture.frame_id).unwrap();
            (frame.tool_bar_height, frame.uses_native_macos_tool_bar())
        };
        if native_macos_toolbar {
            assert_eq!(
                toolbar, 0,
                "{form}: macOS external NSToolbar reserves 0 in-window pixels"
            );
        } else {
            assert!(toolbar > 0, "{form}");
        }
        // gtkutil.c:1181-1182 adds FRAME_TOOLBAR_HEIGHT once the bar exists.
        // frame-inhibit-implied-resize is not consulted for inhibit 1.
        // On macOS NS (`nsfns.m:723-771, 3606-3607`), the external NSToolbar
        // adds 0 client-view pixels.
        assert_eq!(
            (request.width, request.height),
            (720, 640 + toolbar + fixture.menu_height),
            "{form}: an allocated tool bar stays in the explicit outer height"
        );
        fixture.acknowledge(&request);
        fixture.assert_geometry(90, 40, 640);
    }
}

#[cfg(target_os = "linux")]
fn clear_tool_bar_allocation(fixture: &mut ChromeResizeFixture) {
    fixture
        .eval
        .frame_manager_mut()
        .get_mut(fixture.frame_id)
        .unwrap()
        .toolkit_tool_bar = crate::window::ToolkitToolBar::Unallocated {
        explicit_size_omitted: false,
    };
}

#[cfg(target_os = "linux")]
fn tool_bar_state(fixture: &ChromeResizeFixture) -> crate::window::ToolkitToolBar {
    fixture
        .eval
        .frame_manager()
        .get(fixture.frame_id)
        .unwrap()
        .toolkit_tool_bar
}

#[cfg(target_os = "linux")]
#[test]
fn explicit_size_before_tool_bar_allocation_omits_the_bar() {
    let mut fixture = ChromeResizeFixture::new();
    clear_tool_bar_allocation(&mut fixture);
    fixture
        .eval
        .eval_str("(setq frame-inhibit-implied-resize t)")
        .unwrap();
    fixture.requests.borrow_mut().clear();
    fixture.eval.eval_str("(set-frame-size nil 90 40)").unwrap();
    let request = fixture.requests.borrow()[0].clone();
    let toolbar = fixture
        .eval
        .frame_manager()
        .get(fixture.frame_id)
        .unwrap()
        .tool_bar_height;
    assert!(toolbar > 0);
    assert_eq!(
        (request.width, request.height),
        (720, 640 + fixture.menu_height)
    );
    fixture.acknowledge(&request);
    // Layout withholds the band until allocation, so the requested 40 rows
    // survive the size that left the bar out (gtkutil.c:1181-1182).
    fixture.assert_geometry(90, 40, 640);
    assert!(matches!(
        tool_bar_state(&fixture),
        crate::window::ToolkitToolBar::Unallocated {
            explicit_size_omitted: true
        }
    ));
    let outer = fixture
        .eval
        .eval_str("(neomacs-frame-edges nil 'outer-edges)")
        .unwrap();
    let native = fixture.eval.eval_str("(neomacs-frame-edges)").unwrap();
    let outer_top = list_to_vec(&outer).unwrap()[1].as_int().unwrap();
    let native_top = list_to_vec(&native).unwrap()[1].as_int().unwrap();
    assert_eq!(
        native_top,
        outer_top + i64::from(fixture.menu_height),
        "an omitted tool bar is outside the native top"
    );
    let gap_y = fixture.menu_height as f32 + 1.0;
    let position = Context::make_mouse_position(4.0, gap_y, fixture.frame_id.0, &fixture.eval);
    let area = list_to_vec(&position).unwrap()[1].as_bare_symbol_name();
    assert_ne!(
        area,
        Some("tool-bar"),
        "the omitted gap is text, so that click is not the tool bar"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn first_tool_bar_allocation_grows_only_when_the_explicit_size_omitted_the_bar() {
    let mut grow = ChromeResizeFixture::new();
    clear_tool_bar_allocation(&mut grow);
    grow.requests.borrow_mut().clear();
    grow.eval.eval_str("(set-frame-size nil 90 40)").unwrap();
    let request = grow.requests.borrow()[0].clone();
    let toolbar = grow
        .eval
        .frame_manager()
        .get(grow.frame_id)
        .unwrap()
        .tool_bar_height;
    assert_eq!(
        (request.width, request.height),
        (720, 640 + grow.menu_height)
    );
    grow.acknowledge(&request);
    grow.assert_geometry(90, 40, 640);
    grow.requests.borrow_mut().clear();
    // Fixture inhibit is `(tab-bar-lines)`, so tool-bar-lines preserves the grid.
    crate::emacs_core::frame::note_linux_toolkit_tool_bar_allocation(
        &mut grow.eval,
        grow.frame_id,
        true,
    );
    assert_eq!(grow.requests.borrow().len(), 1);
    let grown = grow.requests.borrow()[0].clone();
    assert_eq!(
        (grown.width, grown.height),
        (720, 640 + toolbar + grow.menu_height)
    );
    grow.acknowledge(&grown);
    grow.assert_geometry(90, 40, 640);
    assert_eq!(
        tool_bar_state(&grow),
        crate::window::ToolkitToolBar::Allocated
    );
    drop(grow);

    for policy in ["t", "'(tool-bar-lines)"] {
        let mut fixture = ChromeResizeFixture::new();
        clear_tool_bar_allocation(&mut fixture);
        fixture
            .eval
            .eval_str(&format!("(setq frame-inhibit-implied-resize {policy})"))
            .unwrap();
        fixture.requests.borrow_mut().clear();
        fixture.eval.eval_str("(set-frame-size nil 90 40)").unwrap();
        let request = fixture.requests.borrow()[0].clone();
        assert_eq!(
            (request.width, request.height),
            (720, 640 + fixture.menu_height),
            "{policy}"
        );
        fixture.acknowledge(&request);
        fixture.assert_geometry(90, 40, 640);
        fixture.requests.borrow_mut().clear();
        crate::emacs_core::frame::note_linux_toolkit_tool_bar_allocation(
            &mut fixture.eval,
            fixture.frame_id,
            true,
        );
        assert!(
            fixture.requests.borrow().is_empty(),
            "{policy}: preserving the allocation sends no request"
        );
        let toolbar = fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .tool_bar_height;
        let text_px = 640u32.saturating_sub(toolbar);
        fixture.assert_geometry(90, (text_px / 16) as i64, text_px as i64);
        assert_eq!(
            tool_bar_state(&fixture),
            crate::window::ToolkitToolBar::Allocated,
            "{policy}"
        );
    }

    let mut marked = ChromeResizeFixture::new();
    clear_tool_bar_allocation(&mut marked);
    marked.requests.borrow_mut().clear();
    crate::emacs_core::frame::note_linux_toolkit_tool_bar_allocation(
        &mut marked.eval,
        marked.frame_id,
        true,
    );
    assert!(marked.requests.borrow().is_empty());
    marked.assert_geometry(100, 35, 560);
    assert_eq!(
        tool_bar_state(&marked),
        crate::window::ToolkitToolBar::Allocated
    );
}

/// #864: an init file's `set-frame-size` is still in flight when the first
/// redisplay allocates the tool bar. GNU's grow keeps `FRAME_TEXT_HEIGHT`,
/// which already holds the request because `xg_frame_set_char_size` waited
/// for it. The grow must keep the requested text size, not the size the frame
/// had before the request.
#[cfg(target_os = "linux")]
#[test]
fn tool_bar_allocation_during_an_explicit_resize_keeps_the_requested_text_size() {
    let mut fixture = ChromeResizeFixture::new();
    clear_tool_bar_allocation(&mut fixture);
    fixture.requests.borrow_mut().clear();
    fixture.eval.eval_str("(set-frame-size nil 90 40)").unwrap();
    let request = fixture.requests.borrow()[0].clone();
    assert_eq!(
        (request.width, request.height),
        (720, 640 + fixture.menu_height)
    );
    let toolbar = fixture
        .eval
        .frame_manager()
        .get(fixture.frame_id)
        .unwrap()
        .tool_bar_height;
    assert!(toolbar > 0);
    fixture.requests.borrow_mut().clear();
    // No native answer yet: the frame still has its pre-request pixels.
    crate::emacs_core::frame::note_linux_toolkit_tool_bar_allocation(
        &mut fixture.eval,
        fixture.frame_id,
        true,
    );
    assert_eq!(fixture.requests.borrow().len(), 1);
    let grown = fixture.requests.borrow()[0].clone();
    assert_eq!(
        (grown.width, grown.height),
        (720, 640 + toolbar + fixture.menu_height),
        "the grow keeps the 90x40 text area the in-flight request asked for"
    );
    // The stale answer to the first request, then the grow's own answer.
    fixture.acknowledge(&request);
    fixture.acknowledge(&grown);
    fixture.assert_geometry(90, 40, 640);
}

#[cfg(target_os = "linux")]
#[test]
fn erroring_window_setup_hook_still_allocates_the_tool_bar() {
    let mut fixture = ChromeResizeFixture::new();
    clear_tool_bar_allocation(&mut fixture);
    let signaled = fixture
        .eval
        .eval_str(
            "(condition-case err
                 (progn
                   (setq window-setup-hook (list (lambda () (signal 'error (list \"n827\")))))
                   (run-hooks 'window-setup-hook)
                   'ran)
               (error 'signaled))",
        )
        .unwrap();
    assert_eq!(signaled, Value::symbol("signaled"));
    fixture.requests.borrow_mut().clear();
    crate::emacs_core::frame::note_linux_toolkit_tool_bar_allocation(
        &mut fixture.eval,
        fixture.frame_id,
        true,
    );
    assert!(fixture.requests.borrow().is_empty());
    fixture.assert_geometry(100, 35, 560);
    assert_eq!(
        tool_bar_state(&fixture),
        crate::window::ToolkitToolBar::Allocated
    );
}

/// Packed bar, lines to 0, lines back to 1, then an explicit size before the
/// next item-bearing redisplay. GNU `x_change_tool_bar_height` calls
/// `update_frame_tool_bar` as soon as the height is positive again
/// (`xfns.c:1902-1908`). `n_tool_bar_items` survives `free_frame_tool_bar`
/// (`gtkutil.c:6168-6206`), so that update packs (`gtkutil.c:6149-6155`) and
/// the following inhibit-1 size includes `FRAME_TOOLBAR_HEIGHT`
/// (`gtkutil.c:1181-1182`).
#[cfg(target_os = "linux")]
#[test]
fn explicit_size_after_tool_bar_reenable_includes_the_bar_before_redisplay() {
    let mut fixture = ChromeResizeFixture::new();
    fixture
        .eval
        .eval_str("(setq frame-inhibit-implied-resize t)")
        .unwrap();
    fixture.requests.borrow_mut().clear();
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
        .unwrap();
    assert!(
        fixture.requests.borrow().is_empty(),
        "inhibit t sends no request when the bar is removed"
    );
    assert_eq!(
        tool_bar_state(&fixture),
        crate::window::ToolkitToolBar::Unallocated {
            explicit_size_omitted: false
        }
    );
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 1)))")
        .unwrap();
    assert!(
        fixture.requests.borrow().is_empty(),
        "inhibit t sends no request when the bar is restored"
    );
    fixture.requests.borrow_mut().clear();
    fixture.eval.eval_str("(set-frame-size nil 90 40)").unwrap();
    let request = fixture.requests.borrow()[0].clone();
    let toolbar = fixture
        .eval
        .frame_manager()
        .get(fixture.frame_id)
        .unwrap()
        .tool_bar_height;
    assert!(toolbar > 0);
    assert_eq!(
        (request.width, request.height),
        (720, 640 + toolbar + fixture.menu_height),
        "a re-enabled bar is in the explicit outer height before redisplay"
    );
    assert_eq!(
        tool_bar_state(&fixture),
        crate::window::ToolkitToolBar::Allocated
    );
    fixture.acknowledge(&request);
    fixture.assert_geometry(90, 40, 640);
}

#[cfg(target_os = "linux")]
#[test]
fn tool_bar_lines_zero_clears_toolkit_allocation() {
    let mut fixture = ChromeResizeFixture::new();
    assert_eq!(
        tool_bar_state(&fixture),
        crate::window::ToolkitToolBar::Allocated
    );
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
        .unwrap();
    assert_eq!(
        tool_bar_state(&fixture),
        crate::window::ToolkitToolBar::Unallocated {
            explicit_size_omitted: false
        }
    );
}

#[cfg(target_os = "linux")]
#[test]
fn toolbar_creation_geometry_ignores_ordinary_inhibition_but_honors_force() {
    for (policy, expected_request) in [("t", true), ("'(tool-bar-lines)", true), ("'force", false)]
    {
        let mut fixture = ChromeResizeFixture::new();
        fixture
            .eval
            .eval_str("(frame-after-make-frame nil nil)")
            .unwrap();
        fixture
            .eval
            .eval_str(&format!("(setq frame-inhibit-implied-resize {policy})"))
            .unwrap();
        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
            .unwrap();
        if expected_request {
            assert_eq!(fixture.requests.borrow().len(), 1);
            let request = fixture.requests.borrow()[0].clone();
            assert_eq!((request.width, request.height), (800, 576));
            fixture.acknowledge(&request);
            fixture.assert_geometry(100, 35, 560);
        } else {
            assert!(fixture.requests.borrow().is_empty());
            fixture.assert_geometry(100, 37, 594);
        }
    }
}

/// `make-frame` under `frame-inhibit-implied-resize` t.
///
/// GNU's creation-time `update_frame_tool_bar` runs with no items, so
/// `FRAME_TOOLBAR_HEIGHT` is still 0 when the window is sized
/// (`gtkutil.c:1680-1681`, `:6149-6160`, `:1181-1182`). The outer height is
/// the text plus the menu bar. After `after-make-frame`, the first
/// item-bearing update is inhibited (`frame.c:204-209`) and the text shrinks
/// by the packed bar. Attested on the pinned linux-gtk3 oracle: a 120x40
/// frame returns `toolh=0`, `menuh=28`, `textpx=680`, `outer` height 708;
/// after redisplay under t, `toolh=41`, `textpx=639`, outer height stays 708.
#[cfg(target_os = "linux")]
#[test]
fn make_frame_under_t_omits_the_tool_bar_until_its_redisplay() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.requests.borrow_mut().clear();
    let created = fixture
        .eval
        .eval_str(
            r#"(progn
                (setq frame-inhibit-implied-resize t)
                (setq n827-made (x-create-frame
                  '((width . 90) (height . 40)
                    (menu-bar-lines . 1) (tool-bar-lines . 1)
                    (vertical-scroll-bars . nil)
                    (horizontal-scroll-bars . nil)
                    (left-fringe . 0) (right-fringe . 0)
                    (internal-border-width . 0)
                    (tab-bar-lines . 0))))
                n827-made)"#,
        )
        .expect("make a frame under inhibit t");
    let fid = crate::window::FrameId(created.as_frame_id().expect("new frame"));
    let (menu, tool, outer) = {
        let frame = fixture.eval.frame_manager().get(fid).unwrap();
        assert!(frame.tool_bar_height > 0, "the frame still knows its bar");
        assert_eq!(
            frame.reserved_tool_bar_height(),
            0,
            "the creation window does not reserve the unpacked bar"
        );
        assert_eq!(
            frame.toolkit_tool_bar,
            crate::window::ToolkitToolBar::Unallocated {
                explicit_size_omitted: true
            }
        );
        (frame.menu_bar_height, frame.tool_bar_height, frame.height)
    };
    assert_eq!(menu, 16, "one menu row at the fixture's 16px line");
    assert_eq!(
        outer,
        640 + menu,
        "outer is 40 lines plus the menu, not the tool bar"
    );
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-text-height n827-made)")
            .unwrap()
            .as_int(),
        Some(640)
    );
    assert!(
        fixture.requests.borrow().is_empty(),
        "creation sizes the window once; it does not send a later resize"
    );

    fixture
        .eval
        .eval_str("(frame-after-make-frame n827-made t)")
        .unwrap();
    crate::emacs_core::frame::note_linux_toolkit_tool_bar_allocation(&mut fixture.eval, fid, true);
    assert!(
        fixture.requests.borrow().is_empty(),
        "inhibit t keeps the outer window when the bar packs"
    );
    assert_eq!(fixture.eval.frame_manager().get(fid).unwrap().height, outer);
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-text-height n827-made)")
            .unwrap()
            .as_int(),
        Some(640 - i64::from(tool))
    );
    assert_eq!(
        fixture
            .eval
            .frame_manager()
            .get(fid)
            .unwrap()
            .toolkit_tool_bar,
        crate::window::ToolkitToolBar::Allocated
    );
}

/// The same creation window under nil grows on the first packed bar.
///
/// Attested beside the t row: after redisplay, outer height goes 708 → 749
/// and `textpx` stays 680.
#[cfg(target_os = "linux")]
#[test]
fn make_frame_under_nil_grows_when_the_tool_bar_packs() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.requests.borrow_mut().clear();
    let created = fixture
        .eval
        .eval_str(
            r#"(progn
                (setq frame-inhibit-implied-resize nil)
                (setq n827-made (x-create-frame
                  '((width . 90) (height . 40)
                    (menu-bar-lines . 1) (tool-bar-lines . 1)
                    (vertical-scroll-bars . nil)
                    (horizontal-scroll-bars . nil)
                    (left-fringe . 0) (right-fringe . 0)
                    (internal-border-width . 0)
                    (tab-bar-lines . 0))))
                n827-made)"#,
        )
        .expect("make a frame under inhibit nil");
    let fid = crate::window::FrameId(created.as_frame_id().expect("new frame"));
    let (menu, tool, outer) = {
        let frame = fixture.eval.frame_manager().get(fid).unwrap();
        (frame.menu_bar_height, frame.tool_bar_height, frame.height)
    };
    assert_eq!(outer, 640 + menu);
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-text-height n827-made)")
            .unwrap()
            .as_int(),
        Some(640)
    );
    fixture
        .eval
        .eval_str("(frame-after-make-frame n827-made t)")
        .unwrap();
    fixture.requests.borrow_mut().clear();
    crate::emacs_core::frame::note_linux_toolkit_tool_bar_allocation(&mut fixture.eval, fid, true);
    assert_eq!(fixture.requests.borrow().len(), 1);
    let grown = fixture.requests.borrow()[0].clone();
    assert_eq!((grown.width, grown.height), (720, outer + tool));
    assert_eq!(
        fixture
            .eval
            .eval_str("(frame-text-height n827-made)")
            .unwrap()
            .as_int(),
        Some(640),
        "the grow keeps the requested text"
    );
}

#[test]
fn toolbar_noop_is_silent_and_same_alist_explicit_size_wins_once() {
    for parameters in [
        "'((tool-bar-lines . 0) (width . 90) (height . 40))",
        "'((height . 40) (width . 90) (tool-bar-lines . 0))",
    ] {
        let mut fixture = ChromeResizeFixture::new();
        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 1)))")
            .unwrap();
        assert!(fixture.requests.borrow().is_empty());
        fixture
            .eval
            .eval_str(&format!("(modify-frame-parameters nil {parameters})"))
            .unwrap();
        assert_eq!(fixture.requests.borrow().len(), 1);
        let request = fixture.requests.borrow()[0].clone();
        assert_eq!(
            (request.width, request.height),
            (720, 640 + fixture.menu_height)
        );
        fixture.acknowledge(&request);
        fixture.assert_geometry(90, 40, 640);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn toolbar_change_commits_each_native_observation_after_coalesced_requests() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.eval.eval_str("(set-frame-size nil 90 40)").unwrap();
    let old = fixture.requests.borrow()[0].clone();
    assert_eq!((old.width, old.height), (720, 690));
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 2);
    let latest = fixture.requests.borrow()[1].clone();
    assert_eq!((latest.width, latest.height), (720, 656));
    fixture.acknowledge(&old);
    // The earlier native allocation updates the committed geometry (with the
    // toolbar now off, its old 690px allocation contains 42 text rows, not
    // requested 40), while keeping newer Sent request `latest` pending until
    // `latest`'s own allocation arrives (F2).
    assert_eq!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .map(|pending| pending.request_id),
        latest.resize_request_id
    );
    fixture.assert_geometry(90, 42, 674);
    fixture.acknowledge(&latest);
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .is_none()
    );
    fixture.assert_geometry(90, 40, 640);
}

#[cfg(target_os = "linux")]
#[test]
fn toolbar_change_follows_a_delivered_explicit_size_after_same_metric_font_change() {
    let mut fixture = ChromeResizeFixture::new();
    // A same-metric font change does not itself resize. The following explicit
    // size is delivered immediately, and the toolbar change is a later request.
    fixture
        .eval
        .eval_str(r#"(internal-set-lisp-face-attribute 'default :font "Chrome Mono-14" nil)"#)
        .unwrap();
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((width . 90) (height . 40)))")
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 1);
    let explicit = fixture.requests.borrow()[0].clone();
    assert_eq!((explicit.width, explicit.height), (720, 690));
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .is_some_and(|pending| !pending.is_queued())
    );
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 2);
    let toolbar = fixture.requests.borrow()[1].clone();
    assert_eq!((toolbar.width, toolbar.height), (720, 656));
    fixture.acknowledge(&toolbar);
    fixture.assert_geometry(90, 40, 640);
}

#[cfg(target_os = "linux")]
#[test]
fn menu_and_internal_border_changes_share_implied_resize_and_settled_geometry() {
    let mut fixture = ChromeResizeFixture::new();
    fixture
        .eval
        .eval_str(
            "(modify-frame-parameters nil '((menu-bar-lines . 0) (internal-border-width . 3)))",
        )
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 1);
    let request = fixture.requests.borrow()[0].clone();
    // The native API includes the six border pixels, excludes the toolbar.
    assert_eq!((request.width, request.height), (806, 600));
    fixture.acknowledge(&request);
    fixture.assert_geometry(100, 35, 566);
}

#[cfg(target_os = "linux")]
#[test]
fn menu_and_border_parameter_lists_inhibit_only_the_changed_reason() {
    for (policy, parameters, expected_request, geometry) in [
        (
            "'(menu-bar-lines)",
            "'((menu-bar-lines . 0))",
            None,
            (100, 36, 576),
        ),
        (
            "'(internal-border-width)",
            "'((internal-border-width . 3))",
            None,
            (99, 34, 560),
        ),
        (
            "'(tool-bar-lines)",
            "'((menu-bar-lines . 0))",
            Some((800, 594)),
            (100, 35, 560),
        ),
        (
            "'(tool-bar-lines)",
            "'((internal-border-width . 3))",
            Some((806, 616)),
            (100, 35, 566),
        ),
    ] {
        let mut fixture = ChromeResizeFixture::new();
        fixture
            .eval
            .eval_str(&format!("(setq frame-inhibit-implied-resize {policy})"))
            .unwrap();
        fixture
            .eval
            .eval_str(&format!("(modify-frame-parameters nil {parameters})"))
            .unwrap();
        if let Some((width, height)) = expected_request {
            assert_eq!(fixture.requests.borrow().len(), 1);
            let request = fixture.requests.borrow()[0].clone();
            assert_eq!((request.width, request.height), (width, height));
            fixture.acknowledge(&request);
        } else {
            assert!(fixture.requests.borrow().is_empty());
        }
        fixture.assert_geometry(geometry.0, geometry.1, geometry.2);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn chrome_resize_minima_override_inhibition_only_on_the_required_axis() {
    for policy in ["t", "'force"] {
        let mut fixture = ChromeResizeFixture::new();
        fixture
            .eval
            .eval_str(&format!("(setq frame-inhibit-implied-resize {policy})"))
            .unwrap();
        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((min-height . 40)))")
            .unwrap();
        assert!(fixture.requests.borrow().is_empty());
        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
            .unwrap();
        assert_eq!(fixture.requests.borrow().len(), 1);
        let request = fixture.requests.borrow()[0].clone();
        assert_eq!((request.width, request.height), (800, 656));
        fixture.acknowledge(&request);
        fixture.assert_geometry(100, 40, 640);
    }

    let mut fixture = ChromeResizeFixture::new();
    fixture
        .eval
        .eval_str("(setq frame-inhibit-implied-resize 'force)")
        .unwrap();
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((min-width . 110)))")
        .unwrap();
    assert!(fixture.requests.borrow().is_empty());
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((internal-border-width . 3)))")
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 1);
    let request = fixture.requests.borrow()[0].clone();
    assert_eq!((request.width, request.height), (886, 610));
    fixture.acknowledge(&request);
    fixture.assert_geometry(110, 34, 560);
}

#[cfg(target_os = "linux")]
#[test]
fn chrome_minima_skip_invalid_policy_when_both_axes_require_enlargement() {
    let mut fixture = ChromeResizeFixture::new();
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((min-width . 110) (min-height . 40)))")
        .unwrap();
    fixture
        .eval
        .eval_str("(setq frame-inhibit-implied-resize '(unrelated . 7))")
        .unwrap();
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((internal-border-width . 3)))")
        .expect("both undersized axes bypass malformed inhibition membership");
    assert_eq!(fixture.requests.borrow().len(), 1);
    let request = fixture.requests.borrow()[0].clone();
    assert_eq!((request.width, request.height), (886, 696));
    fixture.acknowledge(&request);
    fixture.assert_geometry(110, 40, 646);
}

#[cfg(target_os = "linux")]
#[test]
fn chrome_minima_still_check_invalid_policy_on_each_axis_that_can_preserve_allocation() {
    for minima in [
        "'((min-width . 110) (min-height . 5))",
        "'((min-width . 10) (min-height . 40))",
    ] {
        let mut fixture = ChromeResizeFixture::new();
        fixture
            .eval
            .eval_str(&format!("(modify-frame-parameters nil {minima})"))
            .unwrap();
        fixture
            .eval
            .eval_str("(setq frame-inhibit-implied-resize '(unrelated . 7))")
            .unwrap();
        let error = fixture
            .eval
            .eval_str(
                "(condition-case e
                     (modify-frame-parameters nil '((internal-border-width . 3)))
                   (error e))",
            )
            .unwrap();
        assert_eq!(
            error,
            Value::list(vec![
                Value::symbol("wrong-type-argument"),
                Value::symbol("listp"),
                Value::cons(Value::symbol("unrelated"), Value::fixnum(7)),
            ])
        );
        assert!(fixture.requests.borrow().is_empty());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn chrome_minimum_short_circuit_uses_current_allocation_before_pending_target() {
    let mut fixture = ChromeResizeFixture::new();
    fixture
        .eval
        .eval_str("(set-frame-size nil 120 50)")
        .unwrap();
    assert_eq!(fixture.requests.borrow().len(), 1);
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((min-width . 110) (min-height . 40)))")
        .unwrap();
    fixture
        .eval
        .eval_str("(setq frame-inhibit-implied-resize '(unrelated . 7))")
        .unwrap();
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((internal-border-width . 3)))")
        .expect("a larger unacknowledged target does not make the old allocation eligible");
    assert_eq!(fixture.requests.borrow().len(), 2);
    let request = fixture.requests.borrow()[1].clone();
    assert_eq!((request.width, request.height), (966, 856));
    fixture.acknowledge(&request);
    fixture.assert_geometry(120, 50, 806);
}

#[cfg(target_os = "linux")]
#[test]
fn chrome_minimum_callbacks_run_before_the_inhibition_value_is_read() {
    let mut fixture = ChromeResizeFixture::new();
    fixture
        .eval
        .eval_str(
            "(modify-frame-parameters nil '((min-width . nil) (min-height . nil)))
             (fset 'frame-windows-min-size
                   (lambda (&rest ignored)
                     (setq frame-inhibit-implied-resize nil)
                     1))
             (setq frame-inhibit-implied-resize '(unrelated . 7))",
        )
        .unwrap();
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
        .expect("minimum callbacks replace the invalid policy before it is read");
    assert_eq!(fixture.requests.borrow().len(), 1);
    let request = fixture.requests.borrow()[0].clone();
    assert_eq!((request.width, request.height), (800, 576));
    fixture.acknowledge(&request);
    fixture.assert_geometry(100, 35, 560);
}

#[test]
fn font_minima_skip_invalid_policy_only_when_both_axes_require_enlargement() {
    for (minimum_rows, both_axes_undersized) in [(50, true), (5, false)] {
        let mut fixture = ChromeResizeFixture::new();
        let mut host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
        host.resized = fixture.requests.clone();
        fixture.eval.set_display_host(Box::new(host));
        fixture
            .eval
            .eval_str(&format!(
                "(modify-frame-parameters nil '((min-width . 120) (min-height . {minimum_rows})))"
            ))
            .unwrap();
        fixture
            .eval
            .eval_str("(setq frame-inhibit-implied-resize '(unrelated . 7))")
            .unwrap();
        let result = fixture
            .eval
            .eval_str(
                r#"(condition-case e
                       (progn
                         (internal-set-lisp-face-attribute
                          'default :font "Remapped Mono-24" nil)
                         'ok)
                     (error e))"#,
            )
            .unwrap();
        if both_axes_undersized {
            assert_eq!(result, Value::symbol("ok"));
            assert_eq!(fixture.requests.borrow().len(), 1);
            let request = fixture.requests.borrow()[0].clone();
            // Minima are measured in the new opened font's 16x32 cells.
            assert!(request.width >= 120 * 16);
            assert!(request.height >= 50 * 32);
            fixture.acknowledge(&request);
            let geometry = fixture
                .eval
                .eval_str(
                    "(list (frame-parameter nil 'width) (frame-parameter nil 'height)
                           (frame-char-height))",
                )
                .unwrap();
            let geometry = list_to_vec(&geometry).unwrap();
            assert!(geometry[0].as_int().unwrap() >= 120);
            assert!(geometry[1].as_int().unwrap() >= 50);
            assert_eq!(geometry[2], Value::fixnum(32));
        } else {
            assert_eq!(
                result,
                Value::list(vec![
                    Value::symbol("wrong-type-argument"),
                    Value::symbol("listp"),
                    Value::cons(Value::symbol("unrelated"), Value::fixnum(7)),
                ])
            );
            assert!(fixture.requests.borrow().is_empty());
        }
    }
}

#[test]
fn font_minimum_gc_keeps_error_restore_name_alive_and_releases_scratch_roots() {
    use neovm_eval::emacs_core::eval::save_scratch_gc_roots;

    const OLD_NAME: &str = "old font name only reachable before the minimum hook";
    for invalid_policy in [true, false] {
        let mut fixture = ChromeResizeFixture::new();
        let mut host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
        host.resized = fixture.requests.clone();
        fixture.eval.set_display_host(Box::new(host));
        let policy = if invalid_policy {
            "'(unrelated . 7)"
        } else {
            "nil"
        };
        fixture
            .eval
            .eval_str(&format!(
                "(modify-frame-parameters nil '((min-width . nil) (min-height . nil)))
                 (setq neomacs--minimum-gc-count 0)
                 (fset 'frame-windows-min-size
                       (lambda (&rest ignored)
                         (garbage-collect)
                         (setq neomacs--minimum-gc-count (1+ neomacs--minimum-gc-count))
                         (setq frame-inhibit-implied-resize {policy})
                         1))"
            ))
            .unwrap();
        // Allocate directly into the frame slot. No Lisp binding, parsed
        // string constant, or retained Rust Value keeps this old name alive
        // once the new font replaces it before the minimum callbacks.
        fixture
            .eval
            .frame_manager_mut()
            .get_mut(fixture.frame_id)
            .unwrap()
            .set_known_parameter(FrameParam::Font, Value::string(OLD_NAME));
        let roots_before = save_scratch_gc_roots();
        let result = fixture
            .eval
            .eval_str(
                r#"(condition-case e
                       (progn
                         (internal-set-lisp-face-attribute
                          'default :font "Remapped Mono-24" nil)
                         'ok)
                     (error (car e)))"#,
            )
            .unwrap();
        assert_eq!(save_scratch_gc_roots(), roots_before);
        assert_eq!(
            result,
            Value::symbol(if invalid_policy {
                "wrong-type-argument"
            } else {
                "ok"
            })
        );
        assert!(
            fixture
                .eval
                .eval_str("neomacs--minimum-gc-count")
                .unwrap()
                .as_int()
                .unwrap()
                >= 2,
            "both effectful minimum callbacks must collect before policy is checked"
        );
        let public_font = fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .known_parameter(FrameParam::Font)
            .unwrap();
        // Check allocated ownership before reading a possibly freed payload,
        // so the counterfactual fails safely rather than dereferencing it.
        assert!(
            fixture
                .eval
                .tagged_heap()
                .owns_heap_value_for_test(public_font)
        );
        let public_name = public_font.as_lisp_string().unwrap().as_utf8_str().unwrap();
        if invalid_policy {
            assert_eq!(public_name, OLD_NAME);
            assert!(fixture.requests.borrow().is_empty());
        } else {
            assert_ne!(public_name, OLD_NAME);
            assert_eq!(fixture.requests.borrow().len(), 1);
        }
        assert_eq!(save_scratch_gc_roots(), roots_before);
    }
}

#[test]
fn set_frame_size_text_cells_add_chrome_once() {
    for (tab_lines, border) in [(0, 0), (2, 3)] {
        let mut fixture = ChromeResizeFixture::new();
        {
            let frame = fixture
                .eval
                .frame_manager_mut()
                .get_mut(fixture.frame_id)
                .unwrap();
            frame.set_known_parameter(FrameParam::TabBarLines, Value::fixnum(tab_lines));
            frame.set_known_parameter(FrameParam::InternalBorderWidth, Value::fixnum(border));
            frame.sync_tab_bar_height_from_parameters();
            frame.resize_pixelwise(
                800 + 2 * border as u32,
                fixture.initial_height + tab_lines as u32 * 16 + 2 * border as u32,
            );
        }
        fixture.eval.eval_str("(set-frame-size nil 90 40)").unwrap();
        assert_eq!(fixture.requests.borrow().len(), 1);
        let request = fixture.requests.borrow()[0].clone();
        // 90x40 text cells are 720x640px. The frontend tool bar (34px in-window
        // on GTK/Win32, 0px external NSToolbar on macOS), frontend menu band,
        // two tab rows and borders are additional allocation; the minibuffer
        // already belongs to the 40 text rows.
        let tab_height = tab_lines as u32 * 16;
        let border_height = 2 * border as u32;
        assert_eq!(request.width, 720 + border_height);
        assert_eq!(
            request.height,
            640 + fixture.tool_bar_height + fixture.menu_height + tab_height + border_height
        );
        assert_eq!(
            fixture
                .eval
                .frame_manager()
                .get(fixture.frame_id)
                .unwrap()
                .pending_gui_resize
                .unwrap()
                .total_lines,
            40,
            "pending GUI intent must retain text rows rather than allocation rows"
        );
        fixture.acknowledge(&request);
        let geometry = fixture
            .eval
            .eval_str(
                "(list (frame-parameter nil 'height) (frame-native-height)
                       (frame-text-lines) (frame-char-height))",
            )
            .unwrap();
        assert_eq!(
            list_to_vec(&geometry).unwrap(),
            vec![
                Value::fixnum(40),
                Value::fixnum(i64::from(640 + tab_height + border_height)),
                Value::fixnum(40),
                Value::fixnum(16),
            ]
        );
    }
}

/// GNU `adjust_frame_size` calls the window-size hook for an explicit resize
/// (INHIBIT=1, the value `Fset_frame_size` and the width/height parameter
/// path pass, `src/frame.c:796-798`, `:4621-4639`) only when the native frame
/// size changes (`src/frame.c:929-940`). A same-size `set-frame-size`
/// therefore never reaches the host: assert on the absent request, not on
/// wall time.
#[test]
fn same_size_set_frame_size_returns_without_a_host_resize_request() {
    let mut fixture = ChromeResizeFixture::new();
    fixture.eval.eval_str("(set-frame-size nil 90 40)").unwrap();
    let request = {
        let requests = fixture.requests.borrow();
        assert_eq!(requests.len(), 1, "the first resize reaches the host");
        requests[0].clone()
    };
    fixture.acknowledge(&request);
    fixture.requests.borrow_mut().clear();
    let before = fixture
        .eval
        .eval_str("(list (frame-native-width) (frame-native-height) (frame-text-cols) (frame-text-lines))")
        .unwrap();
    fixture.eval.eval_str("(set-frame-size nil 90 40)").unwrap();
    assert!(
        fixture.requests.borrow().is_empty(),
        "a same-size set-frame-size must not queue a host resize request"
    );
    let after = fixture
        .eval
        .eval_str("(list (frame-native-width) (frame-native-height) (frame-text-cols) (frame-text-lines))")
        .unwrap();
    assert_eq!(
        after, before,
        "the no-op resize leaves the committed geometry unchanged"
    );
}

/// GNU `adjust_frame_size` INHIBIT 2 (`src/gtkutil.c:4186,4231,4253` for the
/// menu bar and `:5518,6155,6206,6237` for the tool bar): the external bars
/// keep the native frame size unaltered but still call the window-size hook
/// on every axis `frame_inhibit_resize` leaves uninhibited. Toggling a bar
/// back to the committed native size must therefore reach the host; skipping
/// it would leave the queued target waiting for an acknowledgement nobody
/// sends.
#[cfg(target_os = "linux")]
#[test]
fn same_size_chrome_toggle_still_reaches_the_host_on_an_inhibit_2_path() {
    let mut fixture = ChromeResizeFixture::new();
    // A nonzero timeout with no host input publisher attached means the
    // resize wait is skipped, so the first target stays pending and the
    // second chrome capture sees it as the current allocation.
    fixture
        .eval
        .eval_str("(setq x-wait-for-event-timeout 10.0)")
        .unwrap();
    let committed = fixture
        .eval
        .eval_str("(list (frame-native-width) (frame-native-height))")
        .unwrap();
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 0)))")
        .unwrap();
    assert_eq!(
        fixture.requests.borrow().len(),
        1,
        "the first tool-bar toggle resizes"
    );
    fixture
        .eval
        .eval_str("(modify-frame-parameters nil '((tool-bar-lines . 1)))")
        .unwrap();
    assert_eq!(
        fixture.requests.borrow().len(),
        2,
        "a same-size tool-bar toggle on GNU's INHIBIT 2 path must reach the host"
    );
    let restored = fixture.requests.borrow()[1].clone();
    assert_eq!(
        (restored.width, restored.height),
        (800, fixture.initial_height),
        "the second target restores the committed native size"
    );
    let after = fixture
        .eval
        .eval_str("(list (frame-native-width) (frame-native-height))")
        .unwrap();
    assert_eq!(after, committed, "no acknowledgement committed a resize");
}

/// Regression for #17883: `set-frame-size` on a live GUI frame must
/// synchronously receive and apply its resize acknowledgement even when
/// `Focus`, `PresentationActivated`, or `ImageStateChanged` events sit ahead of
/// `Resize` in the frontend queue, matching GNU `xg_frame_set_char_size` ->
/// `x_wait_for_event (f, ConfigureNotify)` + `do_pending_window_change (false)`.
#[test]
fn set_frame_size_waits_for_resize_ack_past_queued_focus_and_internal_events() {
    use neovm_eval::emacs_core::eval::keyboard::{InputEvent, KeyEvent};
    use std::time::{Duration, Instant};

    let mut fixture = ChromeResizeFixture::new();
    fixture.mark_realized();
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);

    // Queue non-special + internal events ahead of the resize ack (exact
    // startup shape on X11: Focus + PresentationActivated + ImageStateChanged).
    tx.send(InputEvent::Focus {
        focused: false,
        emacs_frame_id: fixture.frame_id.0,
    })
    .unwrap();
    tx.send(InputEvent::PresentationActivated {
        presentation: 6,
        emacs_frame_id: fixture.frame_id.0,
    })
    .unwrap();
    // Stage the leading Focus into `pending_input_events` so both the deque and
    // the channel hold non-resize events ahead of the resize ack.
    assert!(
        fixture
            .eval
            .stage_next_host_input_event_if_available()
            .unwrap()
    );

    let frame_id_raw = fixture.frame_id.0;
    let target_height = 24 * 16 + fixture.tool_bar_height + fixture.menu_height;
    let sender_tx = tx.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        sender_tx
            .send(InputEvent::Resize {
                width: 90 * 8,
                height: target_height,
                scale_factor: 1.0,
                emacs_frame_id: frame_id_raw,
            })
            .unwrap();
        sender_tx
            .send(InputEvent::key_press(KeyEvent::char('z')))
            .unwrap();
    });

    let started = Instant::now();
    fixture.eval.eval_str("(set-frame-size nil 90 24)").unwrap();
    let elapsed = started.elapsed();

    // Immediately after `set-frame-size` returns (BEFORE joining the sender
    // thread and with NO `frame-native-width` call first), both window and
    // frame geometry must already reflect 90x24, and the wait must not burn
    // the timeout.
    assert!(
        elapsed < Duration::from_millis(500),
        "set-frame-size must wake immediately on Resize ack rather than timing out ({elapsed:?})"
    );
    let immediate = fixture
        .eval
        .eval_str("(list (window-total-width) (frame-native-width) (frame-text-lines))")
        .unwrap();
    assert_eq!(
        list_to_vec(&immediate).unwrap(),
        vec![Value::fixnum(90), Value::fixnum(90 * 8), Value::fixnum(24),]
    );
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .is_none(),
        "pending_gui_resize must be cleared before set-frame-size returns"
    );
    handle.join().unwrap();

    // Non-resize events (Focus, PresentationActivated, KeyPress('z')) must
    // remain preserved in FIFO order after the resize ack is extracted.
    assert!(matches!(
        fixture
            .eval
            .command_loop()
            .keyboard
            .pending_input_events
            .front(),
        Some(InputEvent::Focus { focused: false, .. })
    ));
    assert_eq!(fixture.eval.read_char().unwrap(), Value::fixnum('z' as i64));
}

#[test]
fn set_frame_size_honors_x_wait_for_event_timeout_nil_and_reports_committed_geometry() {
    use neovm_eval::emacs_core::eval::keyboard::InputEvent;
    use std::time::{Duration, Instant};

    let mut fixture = ChromeResizeFixture::new();
    fixture.mark_realized();
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);

    let frame_id_raw = fixture.frame_id.0;
    let target_height = 24 * 16 + fixture.tool_bar_height + fixture.menu_height;
    let sender_tx = tx.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(45));
        sender_tx
            .send(InputEvent::Resize {
                width: 70 * 8,
                height: target_height,
                scale_factor: 1.0,
                emacs_frame_id: frame_id_raw,
            })
            .unwrap();
    });

    // GNU `x_wait_for_event` (`src/xterm.c:28434-28435`) returns immediately
    // when `x-wait-for-event-timeout` is not a float (e.g. nil). All geometry
    // queries then report the OLD committed geometry until ConfigureNotify.
    let started = Instant::now();
    let immediate = fixture
        .eval
        .eval_str(
            "(let ((x-wait-for-event-timeout nil))
               (set-frame-size nil 70 24)
               (list (frame-text-cols) (frame-text-lines)
                     (frame-parameter nil 'width) (frame-parameter nil 'height)
                     (frame-native-width) (window-total-width)))",
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(35),
        "x-wait-for-event-timeout nil must not wait for the 45ms ack ({elapsed:?})"
    );
    assert_eq!(
        list_to_vec(&immediate).unwrap(),
        vec![
            Value::fixnum(100),
            Value::fixnum(35),
            Value::fixnum(100),
            Value::fixnum(35),
            Value::fixnum(800),
            Value::fixnum(100),
        ]
    );
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .is_some(),
        "resize must stay pending when x-wait-for-event-timeout is nil"
    );

    handle.join().unwrap();
    // GNU geometry readers are pure field readers (src/frame.c:4381-4395):
    // the queued ConfigureNotify is not adopted by a query.
    let before = fixture
        .eval
        .eval_str(
            "(list (frame-native-width) (frame-text-cols) (frame-text-lines) (window-total-width))",
        )
        .unwrap();
    assert_eq!(
        list_to_vec(&before).unwrap(),
        vec![
            Value::fixnum(800),
            Value::fixnum(100),
            Value::fixnum(35),
            Value::fixnum(100),
        ],
        "geometry readers must report the committed size until an event point adopts the ConfigureNotify"
    );
    // The input-service boundary (GNU `gobble_input`, src/keyboard.c:8072)
    // adopts the queued observation.
    fixture
        .eval
        .service_wait_request_special_input_events()
        .expect("service special input");
    let settled = fixture
        .eval
        .eval_str(
            "(list (frame-native-width) (frame-text-cols) (frame-text-lines) (window-total-width))",
        )
        .unwrap();
    assert_eq!(
        list_to_vec(&settled).unwrap(),
        vec![
            Value::fixnum(70 * 8),
            Value::fixnum(70),
            Value::fixnum(24),
            Value::fixnum(70),
        ]
    );
}

#[test]
fn modify_frame_parameters_explicit_size_waits_synchronously_for_ack() {
    use neovm_eval::emacs_core::eval::keyboard::InputEvent;
    use std::time::{Duration, Instant};

    let mut fixture = ChromeResizeFixture::new();
    fixture.mark_realized();
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);

    tx.send(InputEvent::Focus {
        focused: true,
        emacs_frame_id: fixture.frame_id.0,
    })
    .unwrap();
    let frame_id_raw = fixture.frame_id.0;
    let target_height = 24 * 16 + fixture.tool_bar_height + fixture.menu_height;
    let sender_tx = tx.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        sender_tx
            .send(InputEvent::Resize {
                width: 85 * 8,
                height: target_height,
                scale_factor: 1.0,
                emacs_frame_id: frame_id_raw,
            })
            .unwrap();
    });

    let started = Instant::now();
    let immediate = fixture
        .eval
        .eval_str(
            "(progn
               (modify-frame-parameters nil '((width . 85) (height . 24)))
               (list (window-total-width) (frame-text-cols) (frame-text-lines)))",
        )
        .unwrap();
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(
        list_to_vec(&immediate).unwrap(),
        vec![Value::fixnum(85), Value::fixnum(85), Value::fixnum(24)]
    );
    handle.join().unwrap();
}

#[test]
fn scroll_bar_fringe_and_tab_bar_implied_resize_preserve_text_grid_and_respect_inhibit() {
    // 1. Vertical scroll bar removal shrinks outer width by 16px when
    //    uninhibited, keeping 100 text cols instead of expanding to 102.
    {
        let mut fixture = ChromeResizeFixture::new();
        // Start with right vertical scroll bar (16px) + 100 text cols (800px) = 816px.
        {
            let frame = fixture
                .eval
                .frame_manager_mut()
                .get_mut(fixture.frame_id)
                .unwrap();
            frame.set_parameter(
                Value::symbol("vertical-scroll-bars"),
                Value::symbol("right"),
            );
            frame.set_parameter(Value::symbol("scroll-bar-width"), Value::fixnum(16));
            frame.resize_pixelwise(816, fixture.initial_height);
        }
        fixture.requests.borrow_mut().clear();

        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((vertical-scroll-bars . nil)))")
            .unwrap();
        assert_eq!(fixture.requests.borrow().len(), 1);
        let req = fixture.requests.borrow()[0].clone();
        assert_eq!(
            (req.width, req.height),
            (800, fixture.initial_height),
            "removing 16px scroll bar must shrink outer width from 816 to 800"
        );
        // Before ConfigureNotify arrives, committed text width stays 100 cols.
        assert_eq!(
            fixture.eval.eval_str("(frame-text-cols)").unwrap().as_int(),
            Some(100)
        );
        assert_eq!(
            fixture
                .eval
                .eval_str("(frame-parameter nil 'width)")
                .unwrap()
                .as_int(),
            Some(100)
        );
        fixture.acknowledge(&req);
        assert_eq!(
            fixture
                .eval
                .eval_str("(list (frame-text-cols) (frame-native-width) (window-body-width))")
                .unwrap(),
            Value::list(vec![
                Value::fixnum(100),
                Value::fixnum(800),
                Value::fixnum(100),
            ])
        );

        // With `frame-inhibit-implied-resize` = t, turning scroll bar back on
        // keeps outer 800px and shrinks text width to 98 cols without host request.
        fixture.requests.borrow_mut().clear();
        fixture
            .eval
            .eval_str(
                "(let ((frame-inhibit-implied-resize t))
                   (modify-frame-parameters nil '((vertical-scroll-bars . right))))",
            )
            .unwrap();
        assert!(fixture.requests.borrow().is_empty());
        assert_eq!(
            fixture
                .eval
                .eval_str("(list (frame-text-cols) (frame-native-width))")
                .unwrap(),
            Value::list(vec![Value::fixnum(98), Value::fixnum(800)])
        );
    }

    // 2. Fringes grow/shrink outer width to preserve text cols when uninhibited.
    {
        let mut fixture = ChromeResizeFixture::new();
        fixture.requests.borrow_mut().clear();
        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((left-fringe . 8) (right-fringe . 8)))")
            .unwrap();
        assert_eq!(fixture.requests.borrow().len(), 1);
        let req = fixture.requests.borrow()[0].clone();
        assert_eq!(
            (req.width, req.height),
            (816, fixture.initial_height),
            "adding 8+8px fringes must grow outer width from 800 to 816"
        );
        fixture.acknowledge(&req);
        assert_eq!(
            fixture
                .eval
                .eval_str("(list (frame-text-cols) (frame-native-width))")
                .unwrap(),
            Value::list(vec![Value::fixnum(100), Value::fixnum(816)])
        );
    }

    // 3. `tab-bar-lines` is inhibited by GNU default `'(tab-bar-lines)`, so
    //    enabling it preserves outer pixels and shrinks text height by 1 line;
    //    with `frame-inhibit-implied-resize` = nil it requests an outer grow.
    {
        let mut fixture = ChromeResizeFixture::new();
        fixture.requests.borrow_mut().clear();
        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((tab-bar-lines . 1)))")
            .unwrap();
        assert!(
            fixture.requests.borrow().is_empty(),
            "default frame-inhibit-implied-resize inhibits tab-bar-lines resize"
        );
        assert_eq!(
            fixture
                .eval
                .eval_str("(frame-text-lines)")
                .unwrap()
                .as_int(),
            Some(34)
        );
        fixture
            .eval
            .eval_str("(modify-frame-parameters nil '((tab-bar-lines . 0)))")
            .unwrap();
        assert!(fixture.requests.borrow().is_empty());
        assert_eq!(
            fixture
                .eval
                .eval_str("(frame-text-lines)")
                .unwrap()
                .as_int(),
            Some(35)
        );

        fixture
            .eval
            .eval_str(
                "(let ((frame-inhibit-implied-resize nil))
                   (modify-frame-parameters nil '((tab-bar-lines . 1))))",
            )
            .unwrap();
        assert_eq!(fixture.requests.borrow().len(), 1);
        let req = fixture.requests.borrow()[0].clone();
        assert_eq!(
            (req.width, req.height),
            (800, fixture.initial_height + 16),
            "uninhibited tab-bar-lines grows outer height by 1 row (16px)"
        );
        fixture.acknowledge(&req);
        assert_eq!(
            fixture
                .eval
                .eval_str("(frame-text-lines)")
                .unwrap()
                .as_int(),
            Some(35)
        );
    }
}

#[test]
fn set_frame_size_uses_safety_bound_when_x_wait_for_event_timeout_is_unbound() {
    use neovm_eval::emacs_core::eval::keyboard::InputEvent;
    use std::time::{Duration, Instant};

    let mut fixture = None;
    neovm_eval::test_support::authority::with_platform_surface_for_test("ns", &mut || {
        fixture = Some(ChromeResizeFixture::new());
    });
    let mut fixture = fixture.expect("NS-surface fixture");
    fixture.mark_realized();
    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);
    assert!(
        fixture
            .eval
            .builtin_var_value_by_name("x-wait-for-event-timeout")
            .is_none(),
        "x-wait-for-event-timeout must be unbound on the NS platform surface"
    );

    // Deliver the resize ack after 150ms — strictly past X11's 0.1s default
    // timeout, well within the 1.0s safety bound used where the variable is
    // unbound (macOS NS, where GNU `ns_set_window_size` at nsterm.m:1877-1958
    // is synchronous with no timeout).
    let frame_id_raw = fixture.frame_id.0;
    let target_height = 24 * 16 + fixture.tool_bar_height + fixture.menu_height;
    let sender_tx = tx.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        sender_tx
            .send(InputEvent::Resize {
                width: 88 * 8,
                height: target_height,
                scale_factor: 1.0,
                emacs_frame_id: frame_id_raw,
            })
            .unwrap();
    });

    let started = Instant::now();
    let immediate = fixture
        .eval
        .eval_str(
            "(progn
               (set-frame-size nil 88 24)
               (list (window-total-width) (frame-text-cols) (frame-text-lines)))",
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(120) && elapsed < Duration::from_millis(800),
        "unbound x-wait-for-event-timeout must wait past X11's 0.1s bound and wake on ack ({elapsed:?})"
    );
    assert_eq!(
        list_to_vec(&immediate).unwrap(),
        vec![Value::fixnum(88), Value::fixnum(88), Value::fixnum(24)]
    );
    assert!(
        fixture
            .eval
            .frame_manager()
            .get(fixture.frame_id)
            .unwrap()
            .pending_gui_resize
            .is_none()
    );
    handle.join().unwrap();
}

#[test]
fn same_pixel_size_font_change_on_single_window_frame_without_minibuffer_invalidates_display_state()
{
    let mut fixture = ChromeResizeFixture::new();
    let root_id = {
        let frame = fixture
            .eval
            .frame_manager_mut()
            .get_mut(fixture.frame_id)
            .unwrap();
        frame.minibuffer_leaf = None;
        frame.minibuffer_window = None;
        let root_id = frame.tree.root_id();
        let snapshot = std::sync::Arc::new(neovm_core::window::WindowDisplaySnapshot {
            window_id: root_id,
            ..Default::default()
        });
        frame.insert_redisplay_cache_entry(root_id, snapshot.clone());
        frame.set_scroll_carried_snapshot(root_id, Some(snapshot));
        if let Some(root) = frame.find_window_mut(root_id) {
            root.set_window_end_from_positions(
                neovm_edit::buffer::LispCharPos1::ONE,
                neovm_core::buffer::EmacsBytePos::new(1),
                neovm_edit::buffer::LispCharPos1::ONE,
                neovm_core::buffer::EmacsBytePos::new(1),
                0,
            );
            if let neovm_core::window::Window::Leaf { display, .. } = root {
                display.apply_physical_cursor_snapshot(Some(
                    neovm_core::window::WindowCursorSnapshot {
                        kind: neovm_core::window::WindowCursorKind::FilledBox,
                        x: 0,
                        y: 0,
                        width: 8,
                        height: 16,
                        ascent: 12,
                        col: 0,
                        row: 0,
                    },
                ));
            }
        }
        root_id
    };
    let old_size = {
        let frame = fixture.eval.frame_manager().get(fixture.frame_id).unwrap();
        (frame.width, frame.height)
    };

    let host = RecordingDisplayHost::with_resolved_frame_font(remapped_mono_font_metrics());
    fixture.eval.set_display_host(Box::new(host));
    fixture
        .eval
        .eval_str(
            r#"(let ((frame-inhibit-implied-resize t))
                 (internal-set-lisp-face-attribute 'default :font "Remapped Mono-24" nil))"#,
        )
        .unwrap();

    let frame = fixture.eval.frame_manager().get(fixture.frame_id).unwrap();
    assert_eq!(
        (frame.width, frame.height),
        old_size,
        "inhibited font change must preserve frame pixel allocation"
    );
    assert!(
        frame.redisplay_snapshot(root_id).is_none(),
        "font change at unchanged pixel size must clear redisplay_cache"
    );
    assert!(
        frame.shared_scroll_carried_snapshot(root_id).is_none(),
        "font change at unchanged pixel size must clear scroll_carried_cache"
    );
    let root = frame.find_window(root_id).expect("root window");
    assert_eq!(
        root.window_end_valid(),
        Some(false),
        "font change at unchanged pixel size must invalidate window_end"
    );
    assert!(
        root.display()
            .and_then(|d| d.phys_cursor.as_ref())
            .is_none(),
        "font change at unchanged pixel size must clear phys_cursor"
    );
}

#[test]
fn late_untagged_resize_from_earlier_request_keeps_newer_sent_request_pending() {
    use neovm_eval::emacs_core::eval::keyboard::InputEvent;

    let mut fixture = ChromeResizeFixture::new();
    fixture.eval.eval_str("(set-frame-size nil 90 35)").unwrap();
    let req_n = fixture.requests.borrow().last().unwrap().clone();
    fixture.eval.eval_str("(set-frame-size nil 60 20)").unwrap();
    let req_n_plus_1 = fixture.requests.borrow().last().unwrap().clone();
    let id_n_plus_1 = req_n_plus_1.resize_request_id.expect("request N+1 serial");
    assert_ne!(
        (req_n.width, req_n.height),
        (req_n_plus_1.width, req_n_plus_1.height)
    );

    let tx = crate::host_input::HostInputPublisher::install(&mut fixture.eval);
    // Late untagged native Resize belonging to request N arrives while N+1 is Sent.
    tx.send(InputEvent::Resize {
        width: req_n.width,
        height: req_n.height,
        scale_factor: 1.0,
        emacs_frame_id: fixture.frame_id.0,
    })
    .unwrap();
    assert!(
        fixture
            .eval
            .service_wait_request_special_input_events()
            .expect("service special input")
            .has_resize_activity()
    );

    let frame = fixture.eval.frame_manager().get(fixture.frame_id).unwrap();
    assert_eq!(
        (frame.width, frame.height),
        (req_n.width, req_n.height),
        "late untagged Resize from N still updates committed native geometry"
    );
    let pending = frame
        .pending_gui_resize
        .expect("late untagged Resize from N must NOT retire Sent request N+1");
    assert_eq!(pending.request_id, id_n_plus_1);
    assert_eq!(pending.committed_cols, 90);
    assert_eq!(pending.committed_lines, 35);

    // Matching Resize for N+1 retires N+1.
    tx.send(InputEvent::Resize {
        width: req_n_plus_1.width,
        height: req_n_plus_1.height,
        scale_factor: 1.0,
        emacs_frame_id: fixture.frame_id.0,
    })
    .unwrap();
    assert!(
        fixture
            .eval
            .service_wait_request_special_input_events()
            .expect("service special input")
            .has_resize_activity()
    );
    let frame = fixture.eval.frame_manager().get(fixture.frame_id).unwrap();
    assert_eq!(
        (frame.width, frame.height),
        (req_n_plus_1.width, req_n_plus_1.height)
    );
    assert!(
        frame.pending_gui_resize.is_none(),
        "matching native Resize for N+1 must retire N+1"
    );
}

/// Phase 2 P1 Row 1 (`PARALLEL-IN-HOSTED-r6.md` §5 P1):
/// `frame-after-make-frame` (`display_entries/mod.rs:418`) routes
/// `FinishGuiFrameCreation` from a parallel owner onto Main's `DisplayHost`,
/// and Lisp `(display-images-p)` (`lisp/frame.el:2761`, GNU `:2745`) +
/// `(display-graphic-p)` return identical answers on Main and on a parallel owner.
#[test]
fn p1_row1_frame_after_make_frame_and_display_images_p_on_parallel_owner() {
    let mut eval = crate::test_utils::runtime_startup_context();
    let buffer = eval.edit.buffers.create_buffer("*p1-fmf*");
    eval.edit.buffers.set_current(buffer);
    let fid = eval
        .frame_manager_mut()
        .create_frame("P1Root", 800, 600, buffer);
    eval.frame_manager_mut().select_frame(fid);
    eval.frame_manager_mut()
        .get_mut(fid)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut eval)
        .expect("green runtime starts");
    let host = RecordingDisplayHost::new();
    let finished = host.finished.clone();
    eval.set_display_host(Box::new(host));

    // A Rust `Value` is not a GC root. The parallel eval reaches a safe
    // point that can sweep, so both results have to stay in symbol values,
    // which the collector scans. Holding them only in locals is a
    // use-after-sweep once a cycle finishes inside this test.
    eval.eval_str("(setq p1-main-preds (list (display-graphic-p) (display-images-p)))")
        .expect("main display predicates from real lisp/frame.el");
    eval.eval_str(
        "(setq p1-par-out
           (let* ((th (neomacs-make-parallel-thread
                        (lambda ()
                          (let ((after (frame-after-make-frame (selected-frame) t)))
                            (list after (display-graphic-p) (display-images-p))))
                        \"p1-fmf-par\"))
                  (is-par (neomacs-thread-parallel-p th)))
             (list is-par (thread-join th))))",
    )
    .expect("parallel frame-after-make-frame + display-images-p");
    let par_out = eval.eval_str("p1-par-out").expect("rooted parallel result");
    let main_preds = eval
        .eval_str("p1-main-preds")
        .expect("rooted main predicates");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&par_out),
        format!(
            "(t (t {}))",
            neovm_eval::emacs_core::print::print_value(&main_preds)
                .trim_start_matches('(')
                .trim_end_matches(')')
        ),
        "parallel owner must run frame-after-make-frame and match Main's display-graphic-p/display-images-p"
    );
    assert_eq!(
        finished.borrow().len(),
        1,
        "frame-after-make-frame from parallel owner must route FinishGuiFrameCreation to Main's DisplayHost"
    );
    assert_eq!(finished.borrow()[0].frame_id, fid);
}
