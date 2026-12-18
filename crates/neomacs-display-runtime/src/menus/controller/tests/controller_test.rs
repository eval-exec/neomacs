use super::*;
#[test]
fn pending_heading_cancels_with_control_g_and_escape() {
    for key in [
        winit::keyboard::Key::Character("g".into()),
        winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape),
    ] {
        let mut menus = MenuPresentation::default();
        menus.select_heading(
            crate::menus::MenuHeading {
                frame: 1,
                parent: WindowId::from_raw(1),
                key: "help-menu".into(),
                index: 5,
                compact: false,
            },
            false,
        );
        menus.modifiers = winit::keyboard::ModifiersState::CONTROL;
        menus.navigate(&key);
        assert!(menus.heading().is_none());
    }
}

#[test]
fn heading_dismissal_retains_release_ownership() {
    let mut menus = MenuPresentation::default();
    let heading = crate::menus::MenuHeading {
        frame: 1,
        parent: WindowId::from_raw(1),
        key: "help-menu".into(),
        index: 5,
        compact: false,
    };
    menus.select_heading(heading.clone(), true);
    assert_eq!(
        menus.select_heading(heading.clone(), true),
        crate::menus::HeadingAction::Close
    );
    assert!(menus.heading().is_none());
    assert_eq!(
        menus.release_owner,
        Some((heading.parent, winit::event::MouseButton::Left))
    );
}

#[test]
fn popup_pointer_gesture_matches_gnu_release_contract() {
    use winit::event::MouseButton;

    // Quick click of opening button without movement -> ignored, stays open
    // even if pointer is inside a selectable item row (margin dy = -(tab+header)).
    let mut g = PopupPointerGesture::on_open(Some(MouseButton::Right));
    assert_eq!(
        g.on_release(MouseButton::Right, true),
        PopupReleaseDecision::IgnoreKeepOpen
    );
    assert_eq!(g, PopupPointerGesture::Idle);

    // Small movement while opening button is held -> release inside activates.
    let mut g = PopupPointerGesture::on_open(Some(MouseButton::Right));
    g.on_motion();
    assert_eq!(
        g.on_release(MouseButton::Right, true),
        PopupReleaseDecision::ActivateHovered
    );

    // Opening button dragged outside -> release outside dismisses.
    let mut g = PopupPointerGesture::on_open(Some(MouseButton::Right));
    g.on_motion();
    assert_eq!(
        g.on_release(MouseButton::Right, false),
        PopupReleaseDecision::Dismiss
    );

    // Menu open (Idle): press outside, drag inside, release -> activates (M7).
    let mut g = PopupPointerGesture::on_open(None);
    g.on_press();
    g.on_motion();
    assert_eq!(
        g.on_release(MouseButton::Left, true),
        PopupReleaseDecision::ActivateHovered
    );

    // Menu open (Idle): click outside -> release outside dismisses (V6/V7/V8).
    let mut g = PopupPointerGesture::on_open(None);
    g.on_press();
    assert_eq!(
        g.on_release(MouseButton::Left, false),
        PopupReleaseDecision::Dismiss
    );
}
