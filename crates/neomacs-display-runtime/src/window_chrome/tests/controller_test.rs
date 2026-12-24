use super::{
    WindowChromeController,
    controller::{BackdropBlurOutcome, BackdropBlurSync, NativeAppearance},
};
use neomacs_display_protocol::{
    Color, NativeTitlebarStyle, NativeWindowAppearance, OsBackdropBlur, OsBackdropMaterial,
    WindowChromePolicy,
};

#[test]
fn native_background_is_restored_after_an_external_style_reset() {
    let mut chrome = WindowChromeController::default();
    let desired = NativeAppearance {
        policy: WindowChromePolicy::Native(NativeTitlebarStyle::FrameBackground),
        appearance: NativeWindowAppearance::System,
        background: Some(Color::rgb(1.0, 0.0, 1.0)),
        backdrop_blur: OsBackdropBlur::Disabled,
    };
    let mut native_background = Some(Color::BLACK);
    chrome
        .apply(desired, |appearance| {
            native_background = appearance.background;
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(native_background, desired.background);
    // Simulate AppKit/winit replacing the native background during a style change.
    native_background = Some(Color::BLACK);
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
        background: Some(Color::rgb(1.0, 0.0, 1.0)),
        backdrop_blur: OsBackdropBlur::Disabled,
    };
    let mut primary = WindowChromeController::default();
    let mut secondary = WindowChromeController::default();
    assert_eq!(
        primary.apply(desired, |_| Err("native unavailable")),
        Err("native unavailable")
    );
    let mut primary_color = Some(Color::BLACK);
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
    let mut secondary_color = Some(Color::BLACK);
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
        background: Some(Color::WHITE),
        ..desired
    };
    primary
        .apply(changed, |appearance| {
            primary_color = appearance.background;
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(primary_color, Some(Color::WHITE));
    assert_eq!(secondary_color, desired.background);
}

#[test]
fn appearance_and_titlebar_policy_changes_reapply_native_state() {
    let mut chrome = WindowChromeController::default();
    let mut applied = Vec::new();
    let initial_policy = WindowChromeController::policy(true, None);
    let opaque_policy = WindowChromeController::policy(true, Some(false));
    let initial = NativeAppearance {
        policy: initial_policy,
        appearance: NativeWindowAppearance::System,
        background: None,
        backdrop_blur: OsBackdropBlur::Disabled,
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
        policy: opaque_policy,
        ..light
    };
    chrome
        .apply(opaque, |state| {
            applied.push((state.policy, state.appearance));
            Ok::<_, ()>(())
        })
        .unwrap();

    let mut expected = vec![
        (initial_policy, NativeWindowAppearance::System),
        (initial_policy, NativeWindowAppearance::Dark),
        (initial_policy, NativeWindowAppearance::Light),
    ];
    if opaque_policy != initial_policy {
        expected.push((opaque_policy, NativeWindowAppearance::Light));
    }
    assert_eq!(applied, expected);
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

#[test]
fn backdrop_blur_changes_trigger_native_reapplication_and_deduplicate_when_unchanged() {
    let mut chrome = WindowChromeController::default();
    let mut applied = Vec::new();
    let base = NativeAppearance {
        policy: WindowChromePolicy::Native(NativeTitlebarStyle::System),
        appearance: NativeWindowAppearance::System,
        background: None,
        backdrop_blur: OsBackdropBlur::Disabled,
    };
    chrome
        .apply(base, |state| {
            applied.push(state.backdrop_blur);
            Ok::<_, ()>(())
        })
        .unwrap();
    let acrylic = NativeAppearance {
        backdrop_blur: OsBackdropBlur::Material(OsBackdropMaterial::Acrylic),
        ..base
    };
    chrome
        .apply(acrylic, |state| {
            applied.push(state.backdrop_blur);
            Ok::<_, ()>(())
        })
        .unwrap();
    // Same state is skipped without re-invoking the native OS hook.
    chrome
        .apply(acrylic, |_| {
            panic!("unchanged backdrop blur must not re-invoke platform apply")
        })
        .unwrap_or_else(|_: ()| unreachable!());
    chrome
        .apply(base, |state| {
            applied.push(state.backdrop_blur);
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(
        applied,
        vec![
            OsBackdropBlur::Disabled,
            OsBackdropBlur::Material(OsBackdropMaterial::Acrylic),
            OsBackdropBlur::Disabled,
        ]
    );
}

#[test]
fn disabled_backdrop_blur_emits_zero_os_blur_apply_calls_across_theme_changes_and_invalidation() {
    let mut chrome = WindowChromeController::default();
    let mut sync_log = Vec::new();
    let base = NativeAppearance {
        policy: WindowChromePolicy::Native(NativeTitlebarStyle::System),
        appearance: NativeWindowAppearance::System,
        background: Some(Color::BLACK),
        backdrop_blur: OsBackdropBlur::Disabled,
    };

    chrome
        .apply_with_blur_sync(base, |_state, blur_sync| {
            sync_log.push(blur_sync);
            Ok::<_, ()>(BackdropBlurOutcome::Applied)
        })
        .unwrap();
    chrome
        .apply_with_blur_sync(
            NativeAppearance {
                background: Some(Color::WHITE),
                appearance: NativeWindowAppearance::Dark,
                ..base
            },
            |_state, blur_sync| {
                sync_log.push(blur_sync);
                Ok::<_, ()>(BackdropBlurOutcome::Applied)
            },
        )
        .unwrap();
    chrome.invalidate();
    chrome
        .apply_with_blur_sync(base, |_state, blur_sync| {
            sync_log.push(blur_sync);
            Ok::<_, ()>(BackdropBlurOutcome::Applied)
        })
        .unwrap();

    // Never asked the OS to touch behind-window blur while remaining Disabled.
    assert_eq!(
        sync_log,
        vec![
            BackdropBlurSync::Unchanged(OsBackdropBlur::Disabled),
            BackdropBlurSync::Unchanged(OsBackdropBlur::Disabled),
            BackdropBlurSync::Unchanged(OsBackdropBlur::Disabled),
        ]
    );

    // Enabling triggers Apply; theme change while enabled keeps Unchanged;
    // invalidate while enabled re-Applies; disabling triggers Apply(Disabled).
    sync_log.clear();
    let acrylic = NativeAppearance {
        backdrop_blur: OsBackdropBlur::Material(OsBackdropMaterial::Acrylic),
        ..base
    };
    chrome
        .apply_with_blur_sync(acrylic, |_state, blur_sync| {
            sync_log.push(blur_sync);
            Ok::<_, ()>(BackdropBlurOutcome::Applied)
        })
        .unwrap();
    chrome
        .apply_with_blur_sync(
            NativeAppearance {
                background: Some(Color::WHITE),
                ..acrylic
            },
            |_state, blur_sync| {
                sync_log.push(blur_sync);
                Ok::<_, ()>(BackdropBlurOutcome::Applied)
            },
        )
        .unwrap();
    chrome.invalidate();
    chrome
        .apply_with_blur_sync(acrylic, |_state, blur_sync| {
            sync_log.push(blur_sync);
            Ok::<_, ()>(BackdropBlurOutcome::Applied)
        })
        .unwrap();
    chrome
        .apply_with_blur_sync(base, |_state, blur_sync| {
            sync_log.push(blur_sync);
            Ok::<_, ()>(BackdropBlurOutcome::Applied)
        })
        .unwrap();

    assert_eq!(
        sync_log,
        vec![
            BackdropBlurSync::Apply(OsBackdropBlur::Material(OsBackdropMaterial::Acrylic)),
            BackdropBlurSync::Unchanged(OsBackdropBlur::Material(OsBackdropMaterial::Acrylic)),
            BackdropBlurSync::Apply(OsBackdropBlur::Material(OsBackdropMaterial::Acrylic)),
            BackdropBlurSync::Apply(OsBackdropBlur::Disabled),
        ]
    );
}

#[test]
fn retryable_backdrop_blur_failure_retries_until_applied() {
    let mut chrome = WindowChromeController::default();
    let acrylic = NativeAppearance {
        policy: WindowChromePolicy::Native(NativeTitlebarStyle::System),
        appearance: NativeWindowAppearance::System,
        background: Some(Color::BLACK),
        backdrop_blur: OsBackdropBlur::Material(OsBackdropMaterial::Acrylic),
    };

    let mut attempts = Vec::new();
    // Attempt 1: transient OS failure (e.g. window not mapped / X11 hiccup).
    chrome
        .apply_with_blur_sync(acrylic, |_state, blur_sync| {
            attempts.push(blur_sync);
            Ok::<_, ()>(BackdropBlurOutcome::Retryable)
        })
        .unwrap();
    // Attempt 2 with the IDENTICAL desired appearance must retry Apply!
    chrome
        .apply_with_blur_sync(acrylic, |_state, blur_sync| {
            attempts.push(blur_sync);
            Ok::<_, ()>(BackdropBlurOutcome::Applied)
        })
        .unwrap();
    // Attempt 3 after success must be skipped completely.
    chrome
        .apply_with_blur_sync(acrylic, |_, _| {
            panic!("applied blur must not re-invoke platform adapter when unchanged")
        })
        .unwrap_or_else(|_: ()| unreachable!());

    assert_eq!(
        attempts,
        vec![
            BackdropBlurSync::Apply(OsBackdropBlur::Material(OsBackdropMaterial::Acrylic)),
            BackdropBlurSync::Apply(OsBackdropBlur::Material(OsBackdropMaterial::Acrylic)),
        ]
    );
}

#[test]
fn macos_window_background_fills_opaque_color_for_every_chrome_policy() {
    use super::controller::{MacosWindowBackground, resolve_macos_window_background};

    let opaque = Color::new(0.15, 0.2, 0.25, 1.0);
    let translucent = Color::new(0.15, 0.2, 0.25, 0.8);
    let blur_off = BackdropBlurSync::Unchanged(OsBackdropBlur::Disabled);
    let blur_turning_off = BackdropBlurSync::Apply(OsBackdropBlur::Disabled);
    let blur_on = BackdropBlurSync::Apply(OsBackdropBlur::Auto);

    for policy in [
        WindowChromePolicy::Native(NativeTitlebarStyle::System),
        WindowChromePolicy::Native(NativeTitlebarStyle::FrameBackground),
        WindowChromePolicy::Native(NativeTitlebarStyle::Overlay),
        WindowChromePolicy::ClientDecorated,
    ] {
        // Opaque frames must always get an opaque sRGB background fill (never
        // clearColor + setOpaque(true), which flashes black before first present).
        assert_eq!(
            resolve_macos_window_background(policy, Some(opaque), blur_off),
            MacosWindowBackground::OpaqueColor(opaque),
            "opaque frame under {policy:?}"
        );
        // Active behind-window blur always requires a clear non-opaque window.
        assert_eq!(
            resolve_macos_window_background(policy, Some(opaque), blur_on),
            MacosWindowBackground::TransparentClear,
            "blurred frame under {policy:?}"
        );
        assert_eq!(
            resolve_macos_window_background(policy, None, blur_off),
            MacosWindowBackground::Unchanged {
                restore_opaque: false
            }
        );
        assert_eq!(
            resolve_macos_window_background(policy, None, blur_turning_off),
            MacosWindowBackground::Unchanged {
                restore_opaque: true
            }
        );
    }

    // Translucent frames avoid double-compositing under Overlay/System/Borderless,
    // while FrameBackground tints the titlebar with the translucent color.
    assert_eq!(
        resolve_macos_window_background(
            WindowChromePolicy::Native(NativeTitlebarStyle::FrameBackground),
            Some(translucent),
            blur_off,
        ),
        MacosWindowBackground::TranslucentColor(translucent)
    );
    for policy in [
        WindowChromePolicy::Native(NativeTitlebarStyle::System),
        WindowChromePolicy::Native(NativeTitlebarStyle::Overlay),
        WindowChromePolicy::ClientDecorated,
    ] {
        assert_eq!(
            resolve_macos_window_background(policy, Some(translucent), blur_off),
            MacosWindowBackground::TransparentClear,
            "translucent frame under {policy:?}"
        );
    }
}
