//! Platform-specific display host state and OS queries for
//! `PrimaryWindowDisplayHost`.
//!
//! Groups platform-gated host state (such as Linux X11 monitor tracking) and
//! OS-specific font/icon/NS-quit queries behind `std::cfg_select!` so
//! `PrimaryWindowDisplayHost` carries one unconditional `platform: PlatformHostState`
//! field with no inline `#[cfg(target_os = ...)]` / `#[cfg(windows)]` field gates.

use neomacs_display_protocol::GraphicalDisplayIdentity;
use neomacs_display_runtime::thread_comm::WindowIconCommand;
use neomacs_layout_engine::font_backend::family_list::FamilyEnumeration;
use neovm_core::emacs_core::FrameIconRequest;
use neovm_core::emacs_core::display_host::AvailableFontFamilyName;

std::cfg_select! {
    target_os = "linux" => {
        #[derive(Default)]
        pub(super) struct PlatformHostState {
            x11_monitor_tracker: Option<neomacs_display_runtime::render_thread::X11MonitorTracker>,
        }

        impl PlatformHostState {
            pub(super) fn connect(identity: &GraphicalDisplayIdentity) -> Self {
                let x11_monitor_tracker =
                    if identity.backend() == neomacs_display_protocol::GraphicalBackend::X11 {
                        neomacs_display_runtime::render_thread::X11MonitorTracker::connect(
                            identity.x_display(),
                        )
                    } else {
                        None
                    };
                Self {
                    x11_monitor_tracker,
                }
            }

            pub(super) fn refresh_monitor_workareas(
                &mut self,
                monitors: &mut [neovm_core::emacs_core::builtins::NeomacsMonitorInfo],
            ) {
                if let Some(tracker) = self.x11_monitor_tracker.as_mut() {
                    tracker.refresh_monitor_workareas(monitors);
                }
            }
        }
    }
    _ => {
        #[derive(Default)]
        pub(super) struct PlatformHostState;

        impl PlatformHostState {
            pub(super) fn connect(_identity: &GraphicalDisplayIdentity) -> Self {
                Self
            }
        }
    }
}

impl PlatformHostState {
    pub(super) fn set_ns_confirm_quit(&self, enabled: bool) {
        std::cfg_select! {
            target_os = "macos" => {
                neomacs_display_runtime::render_thread::set_ns_confirm_quit(enabled);
            }
            _ => {
                let _ = enabled;
            }
        }
    }

    pub(super) fn x11_core_font_families(
        display_identity: Option<&GraphicalDisplayIdentity>,
    ) -> Vec<AvailableFontFamilyName> {
        std::cfg_select! {
            target_os = "linux" => {
                display_identity
                    .and_then(|identity| identity.x_display())
                    .map(neomacs_display_runtime::x11_core_fonts::x11_core_font_families)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|family| {
                        AvailableFontFamilyName::new(
                            neovm_core::heap_types::LispString::from_auto_emacs_bytes(family.0),
                        )
                    })
                    .collect()
            }
            _ => {
                let _ = display_identity;
                Vec::new()
            }
        }
    }

    pub(super) fn w32_gdi_font_families(
        enumeration: FamilyEnumeration,
    ) -> Vec<AvailableFontFamilyName> {
        std::cfg_select! {
            windows => {
                use neovm_core::font_driver::FontDriverKind;

                // The w32 GDI enumerations compose as one block per driver; ask
                // for this driver's block alone.
                let driver = match enumeration {
                    FamilyEnumeration::GdiAllFaces => FontDriverKind::Gdi,
                    _ => FontDriverKind::Harfbuzz,
                };
                neomacs_layout_engine::font_backend::w32_frame_family_list(std::iter::once(driver))
                    .into_iter()
                    .filter_map(|family| AvailableFontFamilyName::from_utf8(family.as_str()))
                    .collect()
            }
            _ => {
                let _ = enumeration;
                Vec::new()
            }
        }
    }
}

std::cfg_select! {
    windows => {
        impl PlatformHostState {
            /// Resolve a `FrameIconRequest` on Windows using `LoadImageW` validation.
            pub(super) fn resolve_windows_icon_command(
                icon: FrameIconRequest,
            ) -> Result<Option<WindowIconCommand>, String> {
                if let FrameIconRequest::File(path) = &icon
                    && !neomacs_display_runtime::windows_icon_file_loads(path)
                {
                    return Err("No icon window available".to_owned());
                }
                let command = match icon {
                    FrameIconRequest::Default => WindowIconCommand::Default,
                    // GNU w32 passes `SDATA(icon)` unresolved to LoadImageW.
                    FrameIconRequest::File(path) => WindowIconCommand::File(path),
                    FrameIconRequest::WindowsStandard(standard) => {
                        WindowIconCommand::WindowsStandard(standard)
                    }
                };
                Ok(Some(command))
            }
        }
    }
    _ => {
        impl PlatformHostState {
            /// Resolve a `FrameIconRequest` on non-Windows platforms, or return
            /// `None` to keep the previous icon unchanged.
            pub(super) fn resolve_non_windows_icon_command(
                icon: FrameIconRequest,
                resolve_file: impl FnOnce(&str) -> Option<String>,
            ) -> Option<WindowIconCommand> {
                match icon {
                    FrameIconRequest::Default => Some(WindowIconCommand::Default),
                    FrameIconRequest::File(path) => {
                        // GNU `x_bitmap_icon` -> `xg_set_icon` -> `image_find_image_file`
                        // expands `~/` and searches `(data-directory/images . x-bitmap-file-path)`
                        // (F2). If no file matches, keep the previous icon.
                        resolve_file(&path).map(WindowIconCommand::File)
                    }
                    FrameIconRequest::WindowsStandard(standard) => {
                        Some(WindowIconCommand::WindowsStandard(standard))
                    }
                }
            }
        }
    }
}
