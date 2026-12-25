//! macOS native window chrome and behind-window blur integration.
//!
//! Window chrome uses public AppKit APIs on the OS event-loop main thread;
//! optional behind-window blur uses weak `dlsym` resolution of WindowServer's
//! `CGSSetWindowBackgroundBlurRadius` (cached once per process, degrading
//! cleanly to a no-op if unavailable). No native handle escapes this module or
//! becomes shared renderer state.
use std::sync::OnceLock;

use super::super::controller::{
    BackdropBlurOutcome, BackdropBlurSync, MacosWindowBackground, resolve_macos_window_background,
};
use super::ChromeError;
use neomacs_display_protocol::{
    Color, NativeTitlebarStyle, NativeWindowAppearance, OsBackdropBlur, OsBackdropMaterial,
    WindowChromePolicy,
};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSColor, NSView, NSWindowStyleMask,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::platform::macos::WindowAttributesMacOS;
use winit::window::{Window, WindowAttributes};

type CgsMainConnectionId = unsafe extern "C" fn() -> u32;
type CgsSetWindowBackgroundBlurRadius =
    unsafe extern "C" fn(connection: u32, window_number: isize, radius: i32) -> i32;

struct CgsBlurSymbols {
    _process_image: libloading::os::unix::Library,
    main_connection_id: CgsMainConnectionId,
    set_blur_radius: CgsSetWindowBackgroundBlurRadius,
}

fn cgs_blur_symbols() -> Option<&'static CgsBlurSymbols> {
    static SYMBOLS: OnceLock<Option<CgsBlurSymbols>> = OnceLock::new();
    SYMBOLS
        .get_or_init(|| {
            // Weak dynamic lookup (same pattern used by Ghostty/WezTerm/Alacritty/Kitty):
            // avoids private-framework link-time coupling and degrades cleanly if absent.
            // SAFETY: `Library::this()` resolves symbols from the current process image
            // (equivalent to `RTLD_DEFAULT`) without raw pointer transmutes; the
            // resolved signatures match Apple's CGS ABI and `_process_image` stays alive
            // in the process-wide `OnceLock`.
            unsafe {
                let library = libloading::os::unix::Library::this();
                let Ok(conn_sym) = library.get::<CgsMainConnectionId>(b"CGSMainConnectionID\0")
                else {
                    tracing::debug!("macOS CGS window background blur symbols unavailable");
                    return None;
                };
                let Ok(blur_sym) = library
                    .get::<CgsSetWindowBackgroundBlurRadius>(b"CGSSetWindowBackgroundBlurRadius\0")
                else {
                    tracing::debug!("macOS CGS window background blur symbols unavailable");
                    return None;
                };
                let main_connection_id = *conn_sym;
                let set_blur_radius = *blur_sym;
                Some(CgsBlurSymbols {
                    _process_image: library,
                    main_connection_id,
                    set_blur_radius,
                })
            }
        })
        .as_ref()
}

pub(super) fn resolve_ns_appearance(
    appearance: NativeWindowAppearance,
) -> Option<Retained<NSAppearance>> {
    let name = match appearance {
        NativeWindowAppearance::System => return None,
        // SAFETY: AppKit exports these immutable global NSAppearanceName constants.
        NativeWindowAppearance::Light => unsafe { NSAppearanceNameAqua },
        NativeWindowAppearance::Dark => unsafe { NSAppearanceNameDarkAqua },
    };
    NSAppearance::appearanceNamed(name)
}

pub(super) fn prepare(attrs: WindowAttributes, policy: WindowChromePolicy) -> WindowAttributes {
    let transparent = matches!(
        policy,
        WindowChromePolicy::Native(
            NativeTitlebarStyle::FrameBackground | NativeTitlebarStyle::Overlay
        )
    );
    attrs.with_platform_attributes(Box::new(
        WindowAttributesMacOS::default()
            .with_titlebar_transparent(transparent)
            .with_fullsize_content_view(matches!(
                policy,
                WindowChromePolicy::Native(NativeTitlebarStyle::Overlay)
            ))
            .with_titlebar_buttons_hidden(false),
    ))
}

/// Map an [`OsBackdropBlur`] request to macOS WindowServer blur points (`0` disables).
pub(super) const fn resolve_macos_blur_radius(blur: OsBackdropBlur) -> i32 {
    match blur {
        OsBackdropBlur::Disabled => 0,
        OsBackdropBlur::Auto => 20,
        OsBackdropBlur::Radius(r) => r.get() as i32,
        OsBackdropBlur::Material(material) => match material {
            OsBackdropMaterial::Acrylic => 24,
            OsBackdropMaterial::Mica => 40,
            OsBackdropMaterial::Tabbed => 32,
            OsBackdropMaterial::Hud => 28,
            OsBackdropMaterial::Popover => 24,
            OsBackdropMaterial::Sidebar => 20,
            OsBackdropMaterial::UnderWindow => 36,
        },
    }
}

fn apply_macos_backdrop_blur(window_number: isize, blur: OsBackdropBlur) -> BackdropBlurOutcome {
    if window_number <= 0 {
        return BackdropBlurOutcome::Retryable;
    }
    let Some(symbols) = cgs_blur_symbols() else {
        return BackdropBlurOutcome::Applied;
    };
    let radius = resolve_macos_blur_radius(blur);
    // SAFETY: `window_number > 0` identifies a live ordered NSWindow and the
    // cached CGS symbols were verified non-null by `cgs_blur_symbols`.
    unsafe {
        let connection = (symbols.main_connection_id)();
        let status = (symbols.set_blur_radius)(connection, window_number, radius);
        if status != 0 {
            tracing::debug!(
                status,
                radius,
                "CGSSetWindowBackgroundBlurRadius returned non-zero status"
            );
            return BackdropBlurOutcome::Retryable;
        }
    }
    BackdropBlurOutcome::Applied
}

pub(super) fn apply(
    window: &dyn Window,
    policy: WindowChromePolicy,
    appearance: NativeWindowAppearance,
    color: Option<Color>,
    backdrop_blur: BackdropBlurSync,
) -> Result<BackdropBlurOutcome, ChromeError> {
    let _main_thread = MainThreadMarker::new().ok_or(ChromeError::Unavailable)?;
    let handle = window
        .window_handle()
        .map_err(|_| ChromeError::Unavailable)?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return Err(ChromeError::Unavailable);
    };
    // SAFETY: the borrowed winit handle guarantees a live NSView for this
    // borrow; MainThreadMarker above checks AppKit's thread requirement.
    let view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
    let native = view.window().ok_or(ChromeError::Unavailable)?;
    let ns_appearance = resolve_ns_appearance(appearance);
    native.setAppearance(ns_appearance.as_deref());
    let overlay = matches!(
        policy,
        WindowChromePolicy::Native(NativeTitlebarStyle::Overlay)
    );
    let mut mask = native.styleMask();
    mask.set(NSWindowStyleMask::FullSizeContentView, overlay);
    if native.styleMask() != mask {
        // AppKit may clear the keyboard responder when changing style masks.
        // Preserve the existing native responder instead of stealing focus.
        let responder = native.firstResponder();
        native.setStyleMask(mask);
        if let Some(responder) = responder.as_deref() {
            let _ = native.makeFirstResponder(Some(responder));
        }
    }
    native.setTitlebarAppearsTransparent(matches!(
        policy,
        WindowChromePolicy::Native(
            NativeTitlebarStyle::FrameBackground | NativeTitlebarStyle::Overlay
        )
    ));
    match resolve_macos_window_background(policy, color, backdrop_blur) {
        MacosWindowBackground::TransparentClear => {
            native.setOpaque(false);
            native.setBackgroundColor(Some(&NSColor::clearColor()));
        }
        MacosWindowBackground::OpaqueColor(color) => {
            let srgb = color.linear_to_srgb();
            let native_color = NSColor::colorWithSRGBRed_green_blue_alpha(
                srgb.r as _,
                srgb.g as _,
                srgb.b as _,
                1.0,
            );
            native.setOpaque(true);
            native.setBackgroundColor(Some(&native_color));
        }
        MacosWindowBackground::TranslucentColor(color) => {
            let srgb = color.linear_to_srgb();
            let native_color = NSColor::colorWithSRGBRed_green_blue_alpha(
                srgb.r as _,
                srgb.g as _,
                srgb.b as _,
                srgb.a as _,
            );
            native.setOpaque(false);
            native.setBackgroundColor(Some(&native_color));
        }
        MacosWindowBackground::Unchanged { restore_opaque } => {
            if restore_opaque {
                native.setOpaque(true);
            }
        }
    }
    let outcome = match backdrop_blur {
        BackdropBlurSync::Apply(blur) => apply_macos_backdrop_blur(native.windowNumber(), blur),
        BackdropBlurSync::Unchanged(_) => BackdropBlurOutcome::Applied,
    };
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::{resolve_macos_blur_radius, resolve_ns_appearance};
    use neomacs_display_protocol::{
        NativeWindowAppearance, OsBackdropBlur, OsBackdropMaterial, OsBlurRadius,
    };
    use objc2_app_kit::{NSAppearanceNameAqua, NSAppearanceNameDarkAqua};

    #[test]
    fn resolves_system_light_and_dark_appkit_appearances() {
        assert!(resolve_ns_appearance(NativeWindowAppearance::System).is_none());

        let light = resolve_ns_appearance(NativeWindowAppearance::Light)
            .expect("NSAppearanceNameAqua should resolve on macOS");
        assert_eq!(&*light.name(), unsafe { NSAppearanceNameAqua });

        let dark = resolve_ns_appearance(NativeWindowAppearance::Dark)
            .expect("NSAppearanceNameDarkAqua should resolve on macOS");
        assert_eq!(&*dark.name(), unsafe { NSAppearanceNameDarkAqua });
    }

    #[test]
    fn maps_os_backdrop_blur_variants_to_macos_blur_radius() {
        assert_eq!(resolve_macos_blur_radius(OsBackdropBlur::Disabled), 0);
        assert_eq!(resolve_macos_blur_radius(OsBackdropBlur::Auto), 20);
        assert_eq!(
            resolve_macos_blur_radius(OsBackdropBlur::Radius(OsBlurRadius::try_new(42).unwrap())),
            42
        );
        assert!(
            resolve_macos_blur_radius(OsBackdropBlur::Material(OsBackdropMaterial::Mica))
                > resolve_macos_blur_radius(OsBackdropBlur::Material(OsBackdropMaterial::Sidebar))
        );
    }
}
