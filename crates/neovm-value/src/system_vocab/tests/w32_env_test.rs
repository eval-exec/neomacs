use super::*;
use std::collections::HashMap;

#[derive(Default)]
struct FakeW32Env {
    env: HashMap<String, OsString>,
    registry: HashMap<(RegistryHive, String, String), RegistryValue>,
    c_dot_emacs: bool,
    appdata: Option<OsString>,
}

impl FakeW32Env {
    fn with_env(mut self, name: &str, value: &str) -> Self {
        self.env
            .insert(name.to_ascii_uppercase(), OsString::from(value));
        self
    }

    fn with_reg(mut self, hive: RegistryHive, name: &str, value: RegistryValue) -> Self {
        self.registry.insert(
            (hive, GNU_EMACS_REGISTRY_ROOT.to_string(), name.to_string()),
            value,
        );
        self
    }

    fn with_c_dot_emacs(mut self, exists: bool) -> Self {
        self.c_dot_emacs = exists;
        self
    }

    fn with_appdata(mut self, path: &str) -> Self {
        self.appdata = Some(OsString::from(path));
        self
    }
}

impl W32EnvBackend for FakeW32Env {
    fn env_var(&self, name: &str) -> Option<OsString> {
        self.env.get(&name.to_ascii_uppercase()).cloned()
    }

    fn registry_value(
        &self,
        hive: RegistryHive,
        subkey: &str,
        name: &str,
    ) -> Option<RegistryValue> {
        self.registry
            .get(&(hive, subkey.to_string(), name.to_string()))
            .cloned()
    }

    fn expand_env_strings(&self, raw: &OsStr) -> Option<OsString> {
        let mut out = raw.to_string_lossy().into_owned();
        for (key, value) in &self.env {
            let needle = format!("%{key}%");
            out = out.replace(&needle, &value.to_string_lossy());
        }
        Some(OsString::from(out))
    }

    fn c_root_dot_emacs_exists(&self) -> bool {
        self.c_dot_emacs
    }

    fn roaming_appdata_dir(&self) -> Option<OsString> {
        self.appdata.clone()
    }
}

#[test]
fn env_home_takes_precedence_over_registry_and_appdata() {
    let backend = FakeW32Env::default()
        .with_env("HOME", r"D:\env-home")
        .with_reg(
            RegistryHive::CurrentUser,
            "HOME",
            RegistryValue::Literal(OsString::from(r"D:\hkcu-home")),
        )
        .with_reg(
            RegistryHive::LocalMachine,
            "HOME",
            RegistryValue::Literal(OsString::from(r"D:\hklm-home")),
        )
        .with_c_dot_emacs(true)
        .with_appdata(r"C:\Users\alice\AppData\Roaming");

    let resolved = resolve_windows_home_with(&backend);
    assert_eq!(resolved.path, OsString::from(r"D:\env-home"));
    assert_eq!(resolved.source, WindowsHomeSource::Environment);
    assert!(!resolved.should_warn_legacy_c_dot_emacs());
}

#[test]
fn hkcu_registry_home_wins_over_hklm_and_appdata() {
    let backend = FakeW32Env::default()
        .with_reg(
            RegistryHive::CurrentUser,
            "HOME",
            RegistryValue::Literal(OsString::from(r"D:\hkcu-home")),
        )
        .with_reg(
            RegistryHive::LocalMachine,
            "HOME",
            RegistryValue::Literal(OsString::from(r"D:\hklm-home")),
        )
        .with_c_dot_emacs(true)
        .with_appdata(r"C:\Users\alice\AppData\Roaming");

    let resolved = resolve_windows_home_with(&backend);
    assert_eq!(resolved.path, OsString::from(r"D:\hkcu-home"));
    assert_eq!(resolved.source, WindowsHomeSource::RegistryCurrentUser);
    assert!(!resolved.should_warn_legacy_c_dot_emacs());
}

#[test]
fn hklm_registry_home_used_when_hkcu_absent() {
    let backend = FakeW32Env::default()
        .with_reg(
            RegistryHive::LocalMachine,
            "HOME",
            RegistryValue::Literal(OsString::from(r"D:\hklm-home")),
        )
        .with_appdata(r"C:\Users\alice\AppData\Roaming");

    let resolved = resolve_windows_home_with(&backend);
    assert_eq!(resolved.path, OsString::from(r"D:\hklm-home"));
    assert_eq!(resolved.source, WindowsHomeSource::RegistryLocalMachine);
}

#[test]
fn reg_sz_keeps_percent_references_literal_while_reg_expand_sz_expands() {
    let literal_backend = FakeW32Env::default().with_env("TEMP", r"C:\Temp").with_reg(
        RegistryHive::CurrentUser,
        "HOME",
        RegistryValue::Literal(OsString::from(r"%TEMP%\literal")),
    );
    let literal = resolve_windows_home_with(&literal_backend);
    assert_eq!(literal.path, OsString::from(r"%TEMP%\literal"));
    assert_eq!(literal.source, WindowsHomeSource::RegistryCurrentUser);

    let expandable_backend = FakeW32Env::default().with_env("TEMP", r"C:\Temp").with_reg(
        RegistryHive::CurrentUser,
        "HOME",
        RegistryValue::Expandable(OsString::from(r"%TEMP%\expanded")),
    );
    let expanded = resolve_windows_home_with(&expandable_backend);
    assert_eq!(expanded.path, OsString::from(r"C:\Temp\expanded"));
    assert_eq!(expanded.source, WindowsHomeSource::RegistryCurrentUser);
}

#[test]
fn empty_or_non_string_hkcu_value_shadows_hklm_and_falls_back_to_appdata() {
    let empty_backend = FakeW32Env::default()
        .with_reg(
            RegistryHive::CurrentUser,
            "HOME",
            RegistryValue::Literal(OsString::new()),
        )
        .with_reg(
            RegistryHive::LocalMachine,
            "HOME",
            RegistryValue::Literal(OsString::from(r"D:\hklm-home")),
        )
        .with_appdata(r"C:\Users\alice\AppData\Roaming");

    let resolved = resolve_windows_home_with(&empty_backend);
    assert_eq!(
        resolved.path,
        OsString::from(r"C:\Users\alice\AppData\Roaming")
    );
    assert_eq!(resolved.source, WindowsHomeSource::AppData);

    let dword_backend = FakeW32Env::default()
        .with_reg(RegistryHive::CurrentUser, "HOME", RegistryValue::NonString)
        .with_reg(
            RegistryHive::LocalMachine,
            "HOME",
            RegistryValue::Literal(OsString::from(r"D:\hklm-home")),
        )
        .with_appdata(r"C:\Users\alice\AppData\Roaming");

    let resolved_dword = resolve_windows_home_with(&dword_backend);
    assert_eq!(
        resolved_dword.path,
        OsString::from(r"C:\Users\alice\AppData\Roaming")
    );
    assert_eq!(resolved_dword.source, WindowsHomeSource::AppData);
}

#[test]
fn legacy_c_root_dot_emacs_precedes_appdata_and_requests_deprecation_warning() {
    let backend = FakeW32Env::default()
        .with_c_dot_emacs(true)
        .with_appdata(r"C:\Users\alice\AppData\Roaming");

    let resolved = resolve_windows_home_with(&backend);
    assert_eq!(resolved.path, OsString::from("C:/"));
    assert_eq!(resolved.source, WindowsHomeSource::LegacyCRootDotEmacs);
    assert!(resolved.should_warn_legacy_c_dot_emacs());
}

#[test]
fn fallback_c_root_used_when_no_env_registry_c_dot_emacs_or_appdata() {
    let backend = FakeW32Env::default();

    let resolved = resolve_windows_home_with(&backend);
    assert_eq!(resolved.path, OsString::from("C:/"));
    assert_eq!(resolved.source, WindowsHomeSource::FallbackCRoot);
    assert!(!resolved.should_warn_legacy_c_dot_emacs());
}

#[test]
fn w32_getenv_checks_env_then_registry_and_ignores_non_strings() {
    let backend = FakeW32Env::default()
        .with_env("EMACSDATA", r"D:\env-data")
        .with_reg(
            RegistryHive::CurrentUser,
            "EMACSDATA",
            RegistryValue::Literal(OsString::from(r"D:\reg-data")),
        )
        .with_reg(
            RegistryHive::CurrentUser,
            "INFOPATH",
            RegistryValue::Literal(OsString::from(r"D:\reg-info")),
        )
        .with_reg(
            RegistryHive::CurrentUser,
            "EMACSDOC",
            RegistryValue::NonString,
        );

    assert_eq!(
        w32_getenv_with(&backend, "EMACSDATA"),
        Some(OsString::from(r"D:\env-data"))
    );
    assert_eq!(
        w32_getenv_with(&backend, "INFOPATH"),
        Some(OsString::from(r"D:\reg-info"))
    );
    assert_eq!(w32_getenv_with(&backend, "EMACSDOC"), None);
    assert_eq!(w32_getenv_with(&backend, "EMACSPATH"), None);
}

#[test]
fn registry_override_vars_match_gnu_dflt_envvars_names() {
    let names: Vec<&str> = RegistryOverrideVar::iter_all()
        .map(RegistryOverrideVar::as_str)
        .collect();
    assert_eq!(
        names,
        vec![
            "PRELOAD_WINSOCK",
            "EMACSLOADPATH",
            "EMACSDATA",
            "EMACSPATH",
            "INFOPATH",
            "EMACSDOC",
            "TERM",
            "LANG",
        ]
    );
}

#[cfg(windows)]
mod win32_live_tests {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_DWORD, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
        REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegSetValueExW,
    };

    fn wide_nul(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    struct TestRegistryKeyGuard {
        subkey: String,
        handle: HKEY,
    }

    impl TestRegistryKeyGuard {
        fn create(subkey: String) -> Self {
            let wide = wide_nul(&subkey);
            let mut handle: HKEY = ptr::null_mut();
            let status = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    wide.as_ptr(),
                    0,
                    ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_ALL_ACCESS,
                    ptr::null(),
                    &mut handle,
                    ptr::null_mut(),
                )
            };
            assert_eq!(status, ERROR_SUCCESS, "create test registry key {subkey}");
            Self { subkey, handle }
        }

        fn set_string(&self, name: &str, kind: u32, value: &str) {
            let wide_name = wide_nul(name);
            let wide_val = wide_nul(value);
            let byte_len = u32::try_from(wide_val.len() * 2).expect("registry value fits in u32");
            let status = unsafe {
                RegSetValueExW(
                    self.handle,
                    wide_name.as_ptr(),
                    0,
                    kind,
                    wide_val.as_ptr().cast::<u8>(),
                    byte_len,
                )
            };
            assert_eq!(status, ERROR_SUCCESS, "set string registry value {name}");
        }

        fn set_dword(&self, name: &str, value: u32) {
            let wide_name = wide_nul(name);
            let bytes = value.to_ne_bytes();
            let status = unsafe {
                RegSetValueExW(
                    self.handle,
                    wide_name.as_ptr(),
                    0,
                    REG_DWORD,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                )
            };
            assert_eq!(status, ERROR_SUCCESS, "set dword registry value {name}");
        }
    }

    impl Drop for TestRegistryKeyGuard {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.handle);
                let wide = wide_nul(&self.subkey);
                RegDeleteKeyW(HKEY_CURRENT_USER, wide.as_ptr());
            }
        }
    }

    #[test]
    fn win32_backend_reads_unicode_reg_sz_expand_sz_dword_and_appdata() {
        let subkey = format!(r"Software\NeomacsW32EnvTest_{}", std::process::id());
        let guard = TestRegistryKeyGuard::create(subkey.clone());
        guard.set_string("HOME_UNICODE", REG_SZ, r"C:\Users\用户\.emacs.d");
        guard.set_string("HOME_EXPAND", REG_EXPAND_SZ, r"%SystemRoot%\neomacs-test");
        guard.set_string("HOME_EMPTY", REG_SZ, "");
        guard.set_dword("HOME_DWORD", 42);

        let backend = platform::Win32EnvBackend;
        assert_eq!(
            backend.registry_value(RegistryHive::CurrentUser, &subkey, "HOME_UNICODE"),
            Some(RegistryValue::Literal(OsString::from(
                r"C:\Users\用户\.emacs.d"
            )))
        );
        assert_eq!(
            backend.registry_value(RegistryHive::CurrentUser, &subkey, "HOME_EXPAND"),
            Some(RegistryValue::Expandable(OsString::from(
                r"%SystemRoot%\neomacs-test"
            )))
        );
        assert_eq!(
            backend.registry_value(RegistryHive::CurrentUser, &subkey, "HOME_EMPTY"),
            Some(RegistryValue::Literal(OsString::new()))
        );
        assert_eq!(
            backend.registry_value(RegistryHive::CurrentUser, &subkey, "HOME_DWORD"),
            Some(RegistryValue::NonString)
        );
        assert_eq!(
            backend.registry_value(RegistryHive::CurrentUser, &subkey, "MISSING_VALUE"),
            None
        );

        let expanded = backend
            .expand_env_strings(OsStr::new(r"%SystemRoot%\neomacs-test"))
            .expect("ExpandEnvironmentStringsW must succeed");
        let expanded_str = expanded.to_string_lossy();
        assert!(
            !expanded_str.contains("%SystemRoot%") && expanded_str.ends_with(r"\neomacs-test"),
            "expected %SystemRoot% to expand, got {expanded_str:?}"
        );

        let appdata = backend
            .roaming_appdata_dir()
            .expect("SHGetFolderPathW(CSIDL_APPDATA) must return roaming AppData");
        assert!(!appdata.is_empty());
    }
}
