//! Per-window Windows Shell taskbar pinning and relaunch property guard.
//!
//! Microsoft's `SHGetPropertyStoreForWindow` contract requires two invariants:
//! 1. Each top-level window carries explicit `PKEY_AppUserModel_ID`,
//!    `PKEY_AppUserModel_RelaunchCommand`,
//!    `PKEY_AppUserModel_RelaunchDisplayNameResource`, and
//!    `PKEY_AppUserModel_RelaunchIconResource` so pinning a running Neomacs
//!    window pins the GUI launcher (`runneomacs.exe`) and groups all windows
//!    under one taskbar button (for both installed and portable builds).
//! 2. Before `DestroyWindow`, the application must clear every property it
//!    wrote (`VT_EMPTY` + `Commit`) so the Shell does not leak per-window
//!    property store state.
//!
//! [`WindowsTaskbarIdentityGuard`] enforces invariant (2) via Rust RAII `Drop`
//! and is stored before `window: Arc<dyn Window>` in
//! `GuiFrameNativeWindowState` so its `Drop` runs before the native `HWND`
//! is destroyed.

use std::mem::ManuallyDrop;
use std::num::NonZeroIsize;

use enumset::{EnumSet, EnumSetType};
use neomacs_display_protocol::WindowsTaskbarRelaunchSpec;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HWND, PROPERTYKEY};
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_AppUserModel_RelaunchCommand,
    PKEY_AppUserModel_RelaunchDisplayNameResource, PKEY_AppUserModel_RelaunchIconResource,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::PWSTR;
use winit::window::Window;

/// Closed set of per-window `AppUserModel` properties written to an `HWND`.
#[derive(Debug, EnumSetType)]
enum TaskbarPropertyKey {
    AppUserModelId,
    RelaunchCommand,
    RelaunchDisplayName,
    RelaunchIcon,
}

impl TaskbarPropertyKey {
    const fn property_key(self) -> PROPERTYKEY {
        match self {
            Self::AppUserModelId => PKEY_AppUserModel_ID,
            Self::RelaunchCommand => PKEY_AppUserModel_RelaunchCommand,
            Self::RelaunchDisplayName => PKEY_AppUserModel_RelaunchDisplayNameResource,
            Self::RelaunchIcon => PKEY_AppUserModel_RelaunchIconResource,
        }
    }
}

/// Scoped COM apartment guard that balances `CoInitializeEx` with
/// `CoUninitialize` only when this guard actually succeeded in initializing
/// (or incrementing the reference count of) the thread's COM apartment.
struct ComApartmentGuard {
    should_uninitialize: bool,
}

impl ComApartmentGuard {
    fn ensure_initialized() -> Self {
        // SAFETY: `CoInitializeEx(None, COINIT_APARTMENTTHREADED)` is safe to
        // call on any thread; `S_OK`/`S_FALSE` require a paired `CoUninitialize`,
        // while `RPC_E_CHANGED_MODE` means COM is already initialized in MTA
        // mode and must not be uninitialized by us.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            should_uninitialize: hr.is_ok(),
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.should_uninitialize {
            // SAFETY: Paired 1-to-1 with a successful `CoInitializeEx` on the
            // same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Write a UTF-16 string property into `store` using a borrowed `VT_LPWSTR`
/// `PROPVARIANT` (COM `[in]` semantics: `IPropertyStore::SetValue` copies the
/// string synchronously, so no `CoTaskMemAlloc`/`PropVariantClear` is needed).
fn set_wide_string_property(
    store: &IPropertyStore,
    key: TaskbarPropertyKey,
    value: &str,
) -> windows::core::Result<()> {
    let mut wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let propvar = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_LPWSTR,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    pwszVal: PWSTR(wide.as_mut_ptr()),
                },
            }),
        },
    };
    let pkey = key.property_key();
    // SAFETY: `pkey` and `propvar` (and its backing `wide` buffer) remain live
    // and valid for the entire synchronous `IPropertyStore::SetValue` call.
    unsafe { store.SetValue(&pkey, &propvar) }
}

/// Clear a property back to `VT_EMPTY` before the owning `HWND` is destroyed.
fn clear_property(store: &IPropertyStore, key: TaskbarPropertyKey) -> windows::core::Result<()> {
    let empty = PROPVARIANT::default();
    let pkey = key.property_key();
    // SAFETY: `PROPVARIANT::default()` is zeroed (`VT_EMPTY`), valid for `[in]`.
    unsafe { store.SetValue(&pkey, &empty) }
}

/// RAII owner of per-window Windows Shell taskbar identity properties.
///
/// Must be dropped BEFORE the associated `winit::window::Window` is destroyed
/// so [`Drop`] can clear the Shell property store on the live `HWND`.
pub(crate) struct WindowsTaskbarIdentityGuard {
    hwnd: NonZeroIsize,
    written_keys: EnumSet<TaskbarPropertyKey>,
}

impl WindowsTaskbarIdentityGuard {
    /// Apply Neomacs's taskbar `AppUserModelID` and relaunch properties to a
    /// live Win32 window and return an RAII guard that clears them on drop.
    pub(crate) fn apply_to_window(window: &dyn Window) -> Option<Self> {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return None;
        };
        let spec = WindowsTaskbarRelaunchSpec::for_current_exe()?;
        Self::apply_to_hwnd(win32.hwnd, &spec)
    }

    /// Apply `spec` to a raw Win32 `HWND` and return an RAII cleanup guard.
    pub(crate) fn apply_to_hwnd(
        hwnd: NonZeroIsize,
        spec: &WindowsTaskbarRelaunchSpec,
    ) -> Option<Self> {
        let _com = ComApartmentGuard::ensure_initialized();
        let raw_hwnd = HWND(hwnd.get() as *mut core::ffi::c_void);
        // SAFETY: `raw_hwnd` is a live top-level Win32 window handle; COM is
        // initialized for the duration of this call via `_com`.
        let store: IPropertyStore = match unsafe { SHGetPropertyStoreForWindow(raw_hwnd) } {
            Ok(store) => store,
            Err(err) => {
                tracing::debug!(
                    %err,
                    "SHGetPropertyStoreForWindow failed; skipping per-window taskbar properties"
                );
                return None;
            }
        };

        let mut written_keys = EnumSet::new();
        let entries = [
            (TaskbarPropertyKey::AppUserModelId, spec.app_id().as_str()),
            (TaskbarPropertyKey::RelaunchCommand, spec.relaunch_command()),
            (
                TaskbarPropertyKey::RelaunchDisplayName,
                spec.display_name().as_str(),
            ),
            (TaskbarPropertyKey::RelaunchIcon, spec.icon_resource()),
        ];

        for (key, value) in entries {
            match set_wide_string_property(&store, key, value) {
                Ok(()) => {
                    written_keys.insert(key);
                }
                Err(err) => {
                    tracing::debug!(
                        ?key,
                        %err,
                        "IPropertyStore::SetValue failed for Windows taskbar property"
                    );
                }
            }
        }

        if written_keys.is_empty() {
            return None;
        }

        // SAFETY: `store` is a valid COM `IPropertyStore` interface.
        if let Err(err) = unsafe { store.Commit() } {
            tracing::debug!(
                %err,
                "IPropertyStore::Commit failed for Windows taskbar properties"
            );
        }

        Some(Self { hwnd, written_keys })
    }
}

impl Drop for WindowsTaskbarIdentityGuard {
    fn drop(&mut self) {
        if self.written_keys.is_empty() {
            return;
        }
        let raw_hwnd = HWND(self.hwnd.get() as *mut core::ffi::c_void);
        // SAFETY: `IsWindow` safely validates any HWND value without undefined
        // behavior even if the window was already destroyed externally.
        if !unsafe { IsWindow(Some(raw_hwnd)).as_bool() } {
            return;
        }
        let _com = ComApartmentGuard::ensure_initialized();
        // SAFETY: `raw_hwnd` was just verified live via `IsWindow`.
        let Ok(store) = (unsafe { SHGetPropertyStoreForWindow::<IPropertyStore>(raw_hwnd) }) else {
            return;
        };
        for key in self.written_keys {
            let _ = clear_property(&store, key);
        }
        // SAFETY: `store` is a valid COM `IPropertyStore` interface.
        let _ = unsafe { store.Commit() };
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Variant::VT_EMPTY;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
    };
    use windows::core::w;

    use super::*;

    struct OwnedPropVariant(PROPVARIANT);

    impl Drop for OwnedPropVariant {
        fn drop(&mut self) {
            // SAFETY: `self.0` was returned by `IPropertyStore::GetValue`.
            let _ = unsafe { PropVariantClear(&mut self.0) };
        }
    }

    fn read_wide_property(store: &IPropertyStore, key: TaskbarPropertyKey) -> Option<String> {
        let pkey = key.property_key();
        // SAFETY: `store` is a valid `IPropertyStore` and `pkey` is initialized.
        let owned = OwnedPropVariant(unsafe { store.GetValue(&pkey) }.ok()?);
        // SAFETY: inspect `vt` discriminant before reading `pwszVal`.
        unsafe {
            let inner = &owned.0.Anonymous.Anonymous;
            if inner.vt == VT_EMPTY {
                return None;
            }
            assert_eq!(inner.vt, VT_LPWSTR);
            inner.Anonymous.pwszVal.to_string().ok()
        }
    }

    #[test]
    fn taskbar_property_guard_sets_and_clears_relaunch_properties_on_drop() {
        let _com = ComApartmentGuard::ensure_initialized();
        // SAFETY: creates a temporary message-only window owned by this test
        // and destroys it before returning.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("neomacs-taskbar-guard-test"),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .expect("create temporary Win32 window")
        };
        struct DestroyGuard(HWND);
        impl Drop for DestroyGuard {
            fn drop(&mut self) {
                // SAFETY: `self.0` was created above and outlives `guard`.
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        let _destroy = DestroyGuard(hwnd);
        let raw = NonZeroIsize::new(hwnd.0 as isize).expect("non-null HWND");

        let editor = Path::new(r"C:\Users\alice\AppData\Local\Programs\NEO Emacs\bin\neomacs.exe");
        let launcher =
            Path::new(r"C:\Users\alice\AppData\Local\Programs\NEO Emacs\bin\runneomacs.exe");
        let spec = WindowsTaskbarRelaunchSpec::for_executable(editor, |p| p == launcher);

        let guard = WindowsTaskbarIdentityGuard::apply_to_hwnd(raw, &spec)
            .expect("apply taskbar identity properties");

        // SAFETY: `hwnd` is live while `_destroy` is in scope.
        let store: IPropertyStore =
            unsafe { SHGetPropertyStoreForWindow(hwnd) }.expect("open window property store");
        assert_eq!(
            read_wide_property(&store, TaskbarPropertyKey::AppUserModelId).as_deref(),
            Some("com.neomacs.Neomacs")
        );
        assert_eq!(
            read_wide_property(&store, TaskbarPropertyKey::RelaunchCommand).as_deref(),
            Some(spec.relaunch_command())
        );
        assert_eq!(
            read_wide_property(&store, TaskbarPropertyKey::RelaunchDisplayName).as_deref(),
            Some("NEO Emacs")
        );
        assert_eq!(
            read_wide_property(&store, TaskbarPropertyKey::RelaunchIcon).as_deref(),
            Some(spec.icon_resource())
        );

        drop(guard);

        for key in [
            TaskbarPropertyKey::AppUserModelId,
            TaskbarPropertyKey::RelaunchCommand,
            TaskbarPropertyKey::RelaunchDisplayName,
            TaskbarPropertyKey::RelaunchIcon,
        ] {
            assert_eq!(
                read_wide_property(&store, key),
                None,
                "property {key:?} must be cleared to VT_EMPTY on Drop"
            );
        }
    }
}
