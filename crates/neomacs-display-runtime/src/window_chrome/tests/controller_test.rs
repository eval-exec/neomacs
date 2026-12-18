use super::{WindowChromeController, controller::NativeAppearance};
use neomacs_display_protocol::{
    Color, NativeTitlebarStyle, NativeWindowAppearance, WindowChromePolicy,
};

#[test]
fn native_background_is_restored_after_an_external_style_reset() {
    let mut chrome = WindowChromeController::default();
    let desired = NativeAppearance {
        policy: WindowChromePolicy::Native(NativeTitlebarStyle::FrameBackground),
        appearance: NativeWindowAppearance::System,
        background: Color::rgb(1.0, 0.0, 1.0),
    };
    let mut native_background = Color::BLACK;
    chrome
        .apply(desired, |appearance| {
            native_background = appearance.background;
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(native_background, desired.background);
    // Simulate AppKit/winit replacing the native background during a style change.
    native_background = Color::BLACK;
    chrome.invalidate();
    chrome
        .apply(desired, |appearance| {
            native_background = appearance.background;
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(native_background, desired.background);
}

#[test]
fn failed_native_application_remains_retryable_and_frames_are_independent() {
    let desired = NativeAppearance {
        policy: WindowChromePolicy::Native(NativeTitlebarStyle::Overlay),
        appearance: NativeWindowAppearance::System,
        background: Color::rgb(1.0, 0.0, 1.0),
    };
    let mut primary = WindowChromeController::default();
    let mut secondary = WindowChromeController::default();
    assert_eq!(
        primary.apply(desired, |_| Err("native unavailable")),
        Err("native unavailable")
    );
    let mut primary_color = Color::BLACK;
    primary
        .apply(desired, |appearance| {
            primary_color = appearance.background;
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(primary_color, desired.background);
    primary
        .apply(desired, |_| {
            panic!("unchanged native state must not be reapplied")
        })
        .unwrap_or_else(|_: ()| unreachable!());
    let mut secondary_color = Color::BLACK;
    secondary
        .apply(desired, |appearance| {
            secondary_color = appearance.background;
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(
        secondary_color, desired.background,
        "another window must receive its own initial appearance"
    );
    let changed = NativeAppearance {
        background: Color::WHITE,
        ..desired
    };
    primary
        .apply(changed, |appearance| {
            primary_color = appearance.background;
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(primary_color, Color::WHITE);
    assert_eq!(secondary_color, desired.background);
}

#[test]
fn appearance_and_titlebar_policy_changes_reapply_native_state() {
    let mut chrome = WindowChromeController::default();
    let mut applied = Vec::new();
    let initial = NativeAppearance {
        policy: WindowChromeController::policy(true, None),
        appearance: NativeWindowAppearance::System,
        background: Color::BLACK,
    };
    chrome
        .apply(initial, |state| {
            applied.push((state.policy, state.appearance));
            Ok::<_, ()>(())
        })
        .unwrap();

    let dark = NativeAppearance {
        appearance: NativeWindowAppearance::Dark,
        ..initial
    };
    chrome
        .apply(dark, |state| {
            applied.push((state.policy, state.appearance));
            Ok::<_, ()>(())
        })
        .unwrap();

    let light = NativeAppearance {
        appearance: NativeWindowAppearance::Light,
        ..dark
    };
    chrome
        .apply(light, |state| {
            applied.push((state.policy, state.appearance));
            Ok::<_, ()>(())
        })
        .unwrap();

    let opaque = NativeAppearance {
        policy: WindowChromeController::policy(true, Some(false)),
        ..light
    };
    chrome
        .apply(opaque, |state| {
            applied.push((state.policy, state.appearance));
            Ok::<_, ()>(())
        })
        .unwrap();

    #[cfg(target_os = "macos")]
    assert_eq!(
        applied,
        vec![
            (
                WindowChromePolicy::Native(NativeTitlebarStyle::Overlay),
                NativeWindowAppearance::System,
            ),
            (
                WindowChromePolicy::Native(NativeTitlebarStyle::Overlay),
                NativeWindowAppearance::Dark,
            ),
            (
                WindowChromePolicy::Native(NativeTitlebarStyle::Overlay),
                NativeWindowAppearance::Light,
            ),
            (
                WindowChromePolicy::Native(NativeTitlebarStyle::System),
                NativeWindowAppearance::Light,
            ),
        ]
    );
}

#[test]
fn policy_respects_decorations_and_transparent_titlebar_override() {
    assert_eq!(
        WindowChromeController::policy(false, None),
        WindowChromePolicy::ClientDecorated
    );
    assert_eq!(
        WindowChromeController::policy(false, Some(true)),
        WindowChromePolicy::ClientDecorated
    );
    assert_eq!(
        WindowChromeController::policy(false, Some(false)),
        WindowChromePolicy::ClientDecorated
    );

    #[cfg(target_os = "macos")]
    {
        assert_eq!(
            WindowChromeController::policy(true, None),
            WindowChromePolicy::Native(NativeTitlebarStyle::Overlay)
        );
        assert_eq!(
            WindowChromeController::policy(true, Some(true)),
            WindowChromePolicy::Native(NativeTitlebarStyle::Overlay)
        );
        assert_eq!(
            WindowChromeController::policy(true, Some(false)),
            WindowChromePolicy::Native(NativeTitlebarStyle::System)
        );
    }
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(
            WindowChromeController::policy(true, None),
            WindowChromePolicy::Native(NativeTitlebarStyle::System)
        );
        assert_eq!(
            WindowChromeController::policy(true, Some(true)),
            WindowChromePolicy::Native(NativeTitlebarStyle::System)
        );
        assert_eq!(
            WindowChromeController::policy(true, Some(false)),
            WindowChromePolicy::Native(NativeTitlebarStyle::System)
        );
    }
}
