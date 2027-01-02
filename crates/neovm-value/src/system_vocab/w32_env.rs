//! Windows GNU Emacs environment and registry resolution (`src/w32.c:2860-3153`,
//! `src/w32fns.c:10893-10937`, `lib-src/emacsclient.c:309-394`).
//!
//! Pure policy types and resolution logic compile on every platform so the full
//! precedence matrix is unit-tested on Linux, macOS, and Windows without
//! mutating the live Windows Registry. On `cfg(windows)`, [`Win32EnvBackend`]
//! binds the policy to wide Win32 Registry, Environment, and Shell APIs through
//! an RAII [`RegKey`] handle.

use std::ffi::{OsStr, OsString};
use strum::IntoEnumIterator;

/// GNU Emacs Windows Registry root key (`src/w32.c:2860`, `lib-src/emacsclient.c:301`).
pub const GNU_EMACS_REGISTRY_ROOT: &str = r"SOFTWARE\GNU\Emacs";

/// GNU Emacs legacy `C:\.emacs` deprecation warning (`src/w32.c:3127-3129`).
pub const LEGACY_C_DOT_EMACS_WARNING: &str = "Use of `C:\\.emacs' without defining `HOME'\n\
in the environment is deprecated, see `Windows HOME' in the Emacs manual.";

/// Windows Registry hives searched by GNU `w32_get_resource`
/// (`src/w32fns.c:10902-10935`), in exact precedence order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, strum::EnumIter, strum::Display)]
pub enum RegistryHive {
    /// `HKEY_CURRENT_USER` — searched first.
    CurrentUser,
    /// `HKEY_LOCAL_MACHINE` — searched only if `CurrentUser` lacks the value.
    LocalMachine,
}

/// Typed value returned from querying a Windows Registry value under
/// [`GNU_EMACS_REGISTRY_ROOT`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryValue {
    /// `REG_SZ`: literal string (`%VAR%` references are NOT expanded).
    Literal(OsString),
    /// `REG_EXPAND_SZ`: string whose `%VAR%` references are expanded via
    /// `ExpandEnvironmentStringsW`.
    Expandable(OsString),
    /// Value exists under the queried hive with a non-string type (such as
    /// `REG_DWORD` or `REG_BINARY`). Matches GNU `w32_get_resource` stopping
    /// at the first hive where the named value exists while `init_environment`
    /// ignores non-string types (`src/w32.c:3141`).
    NonString,
}

/// Optional GNU `dflt_envvars[]` entries populated from
/// `SOFTWARE\GNU\Emacs` when absent from the outside environment
/// (`src/w32.c:2923-2944`).
///
/// `HOME` and `SHELL` are handled explicitly because they also have runtime
/// fallback logic (`C:\.emacs` / `CSIDL_APPDATA` / `"C:/"` and `cmdproxy.exe`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, strum::EnumIter, strum::IntoStaticStr)]
pub enum RegistryOverrideVar {
    #[strum(serialize = "PRELOAD_WINSOCK")]
    PreloadWinsock,
    #[strum(serialize = "EMACSLOADPATH")]
    EmacsLoadPath,
    #[strum(serialize = "EMACSDATA")]
    EmacsData,
    #[strum(serialize = "EMACSPATH")]
    EmacsPath,
    #[strum(serialize = "INFOPATH")]
    InfoPath,
    #[strum(serialize = "EMACSDOC")]
    EmacsDoc,
    #[strum(serialize = "TERM")]
    Term,
    #[strum(serialize = "LANG")]
    Lang,
}

impl RegistryOverrideVar {
    #[inline]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    pub fn iter_all() -> impl Iterator<Item = Self> {
        Self::iter()
    }
}

/// Authoritative provenance of the resolved Windows `HOME` directory, matching
/// GNU Emacs 31.1 `src/w32.c:2923-3152` and `(info "(efaq-w32)Location of init file")`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowsHomeSource {
    /// Inherited `HOME` environment variable.
    Environment,
    /// `HKCU\SOFTWARE\GNU\Emacs\HOME`.
    RegistryCurrentUser,
    /// `HKLM\SOFTWARE\GNU\Emacs\HOME`.
    RegistryLocalMachine,
    /// Backward-compatibility `C:\.emacs` exists (`"C:/"`).
    LegacyCRootDotEmacs,
    /// User's roaming AppData folder (`SHGetFolderPathW(CSIDL_APPDATA)`,
    /// falling back to `%APPDATA%` / `%USERPROFILE%`).
    AppData,
    /// Last-resort `"C:/"` when neither `C:\.emacs` nor AppData is available.
    FallbackCRoot,
}

/// Resolved Windows `HOME` path paired with its provenance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWindowsHome {
    pub path: OsString,
    pub source: WindowsHomeSource,
}

impl ResolvedWindowsHome {
    /// Whether GNU `w32.c:3123-3130` appends [`LEGACY_C_DOT_EMACS_WARNING`] to
    /// `delayed-warnings-list`.
    #[inline]
    pub fn should_warn_legacy_c_dot_emacs(&self) -> bool {
        matches!(self.source, WindowsHomeSource::LegacyCRootDotEmacs)
    }
}

/// Abstract OS seam backing Windows GNU Emacs environment and registry lookups.
pub trait W32EnvBackend {
    fn env_var(&self, name: &str) -> Option<OsString>;
    fn registry_value(&self, hive: RegistryHive, subkey: &str, name: &str)
    -> Option<RegistryValue>;
    fn expand_env_strings(&self, raw: &OsStr) -> Option<OsString>;
    fn c_root_dot_emacs_exists(&self) -> bool;
    fn roaming_appdata_dir(&self) -> Option<OsString>;
}

/// Resolve a string resource under [`GNU_EMACS_REGISTRY_ROOT`] following GNU
/// `w32_get_resource` (`src/w32fns.c:10893-10937`) and `init_environment`
/// (`src/w32.c:3072-3146`).
///
/// Searches `HKCU` first, then `HKLM`. If `HKCU` defines the named value (even
/// as empty or a non-string type), `HKLM` is not consulted. `REG_SZ` is
/// returned verbatim; `REG_EXPAND_SZ` is expanded via `expand_env_strings`.
/// Empty strings and non-string types yield `None`.
pub fn resolve_registry_resource_with(
    backend: &impl W32EnvBackend,
    name: &str,
) -> Option<(RegistryHive, OsString)> {
    for hive in RegistryHive::iter() {
        let Some(value) = backend.registry_value(hive, GNU_EMACS_REGISTRY_ROOT, name) else {
            continue;
        };
        return match value {
            RegistryValue::Literal(raw) if !raw.is_empty() => Some((hive, raw)),
            RegistryValue::Expandable(raw) if !raw.is_empty() => backend
                .expand_env_strings(&raw)
                .filter(|expanded| !expanded.is_empty())
                .map(|expanded| (hive, expanded)),
            RegistryValue::Literal(_) | RegistryValue::Expandable(_) | RegistryValue::NonString => {
                None
            }
        };
    }
    None
}

/// Resolve Windows `HOME` following GNU Emacs 31.1 `src/w32.c:2923-3152`:
/// 1. Inherited `HOME` environment variable (when non-empty).
/// 2. `HKCU\SOFTWARE\GNU\Emacs\HOME` (`REG_SZ` or expanded `REG_EXPAND_SZ`).
/// 3. `HKLM\SOFTWARE\GNU\Emacs\HOME` (when `HKCU` has no `HOME` value).
/// 4. `"C:/"` if `C:\.emacs` exists (sets [`WindowsHomeSource::LegacyCRootDotEmacs`]).
/// 5. Roaming AppData (`SHGetFolderPathW(CSIDL_APPDATA)` / `%APPDATA%` / `%USERPROFILE%`).
/// 6. `"C:/"` fallback.
pub fn resolve_windows_home_with(backend: &impl W32EnvBackend) -> ResolvedWindowsHome {
    if let Some(home) = backend.env_var("HOME").filter(|value| !value.is_empty()) {
        return ResolvedWindowsHome {
            path: home,
            source: WindowsHomeSource::Environment,
        };
    }
    if let Some((hive, home)) = resolve_registry_resource_with(backend, "HOME") {
        let source = match hive {
            RegistryHive::CurrentUser => WindowsHomeSource::RegistryCurrentUser,
            RegistryHive::LocalMachine => WindowsHomeSource::RegistryLocalMachine,
        };
        return ResolvedWindowsHome { path: home, source };
    }
    if backend.c_root_dot_emacs_exists() {
        return ResolvedWindowsHome {
            path: OsString::from("C:/"),
            source: WindowsHomeSource::LegacyCRootDotEmacs,
        };
    }
    if let Some(appdata) = backend
        .roaming_appdata_dir()
        .filter(|value| !value.is_empty())
    {
        return ResolvedWindowsHome {
            path: appdata,
            source: WindowsHomeSource::AppData,
        };
    }
    ResolvedWindowsHome {
        path: OsString::from("C:/"),
        source: WindowsHomeSource::FallbackCRoot,
    }
}

/// Resolve an environment variable via outside environment then
/// `HKCU`/`HKLM\SOFTWARE\GNU\Emacs`, matching GNU `w32_getenv`
/// (`lib-src/emacsclient.c:348-394`).
pub fn w32_getenv_with(backend: &impl W32EnvBackend, name: &str) -> Option<OsString> {
    if let Some(value) = backend.env_var(name) {
        return Some(value);
    }
    resolve_registry_resource_with(backend, name).map(|(_, value)| value)
}

#[cfg(windows)]
mod platform {
    use super::{RegistryHive, RegistryValue, W32EnvBackend};
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;
    use std::ptr;
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, MAX_PATH, S_OK};
    use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ,
        REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows_sys::Win32::UI::Shell::{CSIDL_APPDATA, SHGetFolderPathW};

    fn encode_wide_nul(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn decode_wide_trimmed(units: &[u16]) -> OsString {
        let end = units
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(units.len());
        OsString::from_wide(&units[..end])
    }

    /// RAII handle for an opened Win32 Registry key (`RegOpenKeyExW` / `RegCloseKey`).
    struct RegKey(HKEY);

    impl RegKey {
        fn open_read(hive: RegistryHive, subkey: &str) -> Option<Self> {
            let root = match hive {
                RegistryHive::CurrentUser => HKEY_CURRENT_USER,
                RegistryHive::LocalMachine => HKEY_LOCAL_MACHINE,
            };
            let wide_subkey = encode_wide_nul(OsStr::new(subkey));
            let mut handle: HKEY = ptr::null_mut();
            // SAFETY: `wide_subkey` is NUL-terminated UTF-16; `handle` is a valid out-pointer.
            let status =
                unsafe { RegOpenKeyExW(root, wide_subkey.as_ptr(), 0, KEY_READ, &mut handle) };
            if status == ERROR_SUCCESS && !handle.is_null() {
                Some(Self(handle))
            } else {
                None
            }
        }

        fn query_value(&self, name: &str) -> Option<RegistryValue> {
            let wide_name = encode_wide_nul(OsStr::new(name));
            let mut value_type: REG_VALUE_TYPE = 0;
            let mut byte_len: u32 = 0;
            // SAFETY: `self.0` is an open HKEY; `wide_name` is NUL-terminated UTF-16.
            let status = unsafe {
                RegQueryValueExW(
                    self.0,
                    wide_name.as_ptr(),
                    ptr::null(),
                    &mut value_type,
                    ptr::null_mut(),
                    &mut byte_len,
                )
            };
            if status != ERROR_SUCCESS {
                return None;
            }
            if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
                return Some(RegistryValue::NonString);
            }
            if byte_len == 0 {
                return Some(match value_type {
                    REG_SZ => RegistryValue::Literal(OsString::new()),
                    _ => RegistryValue::Expandable(OsString::new()),
                });
            }

            // Retry if a concurrent registry writer grows the value between
            // the size probe and data read (`ERROR_MORE_DATA`).
            for _ in 0..4 {
                let mut words = vec![0u16; (byte_len as usize).div_ceil(2)];
                let mut read_bytes = u32::try_from(words.len() * 2).ok()?;
                // SAFETY: `words` owns `read_bytes` writable bytes; `self.0` is live.
                let read_status = unsafe {
                    RegQueryValueExW(
                        self.0,
                        wide_name.as_ptr(),
                        ptr::null(),
                        &mut value_type,
                        words.as_mut_ptr().cast::<u8>(),
                        &mut read_bytes,
                    )
                };
                if read_status == ERROR_MORE_DATA {
                    byte_len = read_bytes;
                    continue;
                }
                if read_status != ERROR_SUCCESS {
                    return None;
                }
                if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
                    return Some(RegistryValue::NonString);
                }
                let word_count = (read_bytes as usize) / 2;
                let value = decode_wide_trimmed(&words[..word_count.min(words.len())]);
                return Some(if value_type == REG_SZ {
                    RegistryValue::Literal(value)
                } else {
                    RegistryValue::Expandable(value)
                });
            }
            None
        }
    }

    impl Drop for RegKey {
        fn drop(&mut self) {
            // SAFETY: `self.0` was opened by `RegOpenKeyExW` and is closed exactly once.
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }

    pub(super) struct Win32EnvBackend;

    impl W32EnvBackend for Win32EnvBackend {
        fn env_var(&self, name: &str) -> Option<OsString> {
            std::env::var_os(name)
        }

        fn registry_value(
            &self,
            hive: RegistryHive,
            subkey: &str,
            name: &str,
        ) -> Option<RegistryValue> {
            let key = RegKey::open_read(hive, subkey)?;
            key.query_value(name)
        }

        fn expand_env_strings(&self, raw: &OsStr) -> Option<OsString> {
            let wide_src = encode_wide_nul(raw);
            // SAFETY: `wide_src` is NUL-terminated UTF-16; null output queries required length.
            let needed =
                unsafe { ExpandEnvironmentStringsW(wide_src.as_ptr(), ptr::null_mut(), 0) };
            if needed == 0 {
                return None;
            }
            let mut buf = vec![0u16; needed as usize];
            // SAFETY: `buf` holds `needed` writable UTF-16 code units.
            let written =
                unsafe { ExpandEnvironmentStringsW(wide_src.as_ptr(), buf.as_mut_ptr(), needed) };
            if written == 0 || written > needed {
                return None;
            }
            Some(decode_wide_trimmed(&buf[..written as usize]))
        }

        fn c_root_dot_emacs_exists(&self) -> bool {
            Path::new(r"C:\.emacs").exists()
        }

        fn roaming_appdata_dir(&self) -> Option<OsString> {
            let mut buf = [0u16; MAX_PATH as usize];
            // SAFETY: `buf` holds `MAX_PATH` writable UTF-16 code units as required by `SHGetFolderPathW`.
            let hr = unsafe {
                SHGetFolderPathW(
                    ptr::null_mut(),
                    CSIDL_APPDATA as i32,
                    ptr::null_mut(),
                    0,
                    buf.as_mut_ptr(),
                )
            };
            if hr == S_OK {
                let path = decode_wide_trimmed(&buf);
                if !path.is_empty() {
                    return Some(path);
                }
            }
            std::env::var_os("APPDATA").or_else(|| std::env::var_os("USERPROFILE"))
        }
    }
}

/// Resolve Windows `HOME` from the live host environment, Windows Registry
/// (`HKCU`/`HKLM\SOFTWARE\GNU\Emacs\HOME`), legacy `C:\.emacs`, and
/// `SHGetFolderPathW(CSIDL_APPDATA)`.
#[cfg(windows)]
pub fn resolve_windows_home() -> ResolvedWindowsHome {
    resolve_windows_home_with(&platform::Win32EnvBackend)
}

/// Resolve a named value under `HKCU`/`HKLM\SOFTWARE\GNU\Emacs` from the live
/// Windows Registry (`REG_SZ` verbatim, `REG_EXPAND_SZ` expanded).
#[cfg(windows)]
pub fn resolve_registry_env_var(name: &str) -> Option<OsString> {
    resolve_registry_resource_with(&platform::Win32EnvBackend, name).map(|(_, value)| value)
}

/// Resolve a variable from the host environment first, falling back to
/// `HKCU`/`HKLM\SOFTWARE\GNU\Emacs`, matching GNU `w32_getenv`.
#[cfg(windows)]
pub fn w32_getenv(name: &str) -> Option<OsString> {
    w32_getenv_with(&platform::Win32EnvBackend, name)
}

#[cfg(test)]
#[path = "tests/w32_env_test.rs"]
mod tests;
