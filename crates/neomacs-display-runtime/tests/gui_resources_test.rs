//! Native database contracts run in nextest's isolated test processes.

#[cfg(windows)]
#[test]
fn windows_resources_preserve_gnu_precedence_types_and_empty_values() {
    use neomacs_display_runtime::gui_resources::GuiResources;
    use neovm_core::emacs_core::display_host::GuiResourceQuery;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RegOverridePredefKey,
    };
    use winreg::{
        HKCU, RegKey, RegValue,
        enums::{REG_EXPAND_SZ, REG_SZ},
        types::ToRegValue,
    };

    struct IsolatedHives {
        path: String,
        _user: RegKey,
        _machine: RegKey,
    }
    impl Drop for IsolatedHives {
        fn drop(&mut self) {
            // SAFETY: this isolated test process owns both overrides. Restore
            // the predefined roots before removing only its private fixture.
            unsafe {
                RegOverridePredefKey(HKEY_CURRENT_USER, std::ptr::null_mut());
                RegOverridePredefKey(HKEY_LOCAL_MACHINE, std::ptr::null_mut());
            }
            HKCU.delete_subkey_all(&self.path).unwrap();
        }
    }
    let path = format!(r"Software\Neomacs\ResourceContract-{}", std::process::id());
    assert!(HKCU.open_subkey(&path).is_err(), "fixture key must be new");
    let (root, _) = HKCU.create_subkey(&path).unwrap();
    let (user, _) = root.create_subkey("user").unwrap();
    let (machine, _) = root.create_subkey("machine").unwrap();
    let (user_values, _) = user.create_subkey(r"SOFTWARE\GNU\Emacs").unwrap();
    let (machine_values, _) = machine.create_subkey(r"SOFTWARE\GNU\Emacs").unwrap();
    let fixture = IsolatedHives {
        path,
        _user: user,
        _machine: machine,
    };
    // SAFETY: handles remain owned by fixture until after overrides are cleared.
    unsafe {
        assert_eq!(
            RegOverridePredefKey(HKEY_CURRENT_USER, fixture._user.raw_handle()),
            0
        );
        assert_eq!(
            RegOverridePredefKey(HKEY_LOCAL_MACHINE, fixture._machine.raw_handle()),
            0
        );
    }
    let mut resources = GuiResources::default();
    let mut query = GuiResourceQuery {
        name: "editor.font".into(),
        class: "Emacs.Font".into(),
        inhibit_native: false,
    };
    machine_values
        .set_value(&query.class, &"machine class")
        .unwrap();
    machine_values
        .set_value(&query.name, &"machine instance")
        .unwrap();
    assert_eq!(resources.query(&query).as_deref(), Some("machine instance"));
    user_values.set_value(&query.class, &"user class").unwrap();
    assert_eq!(resources.query(&query).as_deref(), Some("user class"));
    user_values
        .set_value(&query.name, &"user instance")
        .unwrap();
    assert_eq!(resources.query(&query).as_deref(), Some("user instance"));
    user_values.set_value(&query.name, &"").unwrap();
    assert_eq!(resources.query(&query).as_deref(), Some(""));
    let mut expanded = "%WINDIR%".to_reg_value();
    expanded.vtype = REG_EXPAND_SZ;
    user_values.set_raw_value(&query.name, &expanded).unwrap();
    assert_eq!(resources.query(&query).as_deref(), Some("user class"));
    let long = "字Mono".repeat(2048);
    user_values.set_value(&query.name, &long).unwrap();
    assert_eq!(resources.query(&query), Some(long));
    user_values
        .set_raw_value(
            &query.name,
            &RegValue {
                vtype: REG_SZ,
                bytes: vec![b'A', 0].into(),
            },
        )
        .unwrap();
    assert_eq!(resources.query(&query).as_deref(), Some("A"));
    query.inhibit_native = true;
    assert_eq!(resources.query(&query), None);
    resources.set_database(
        "Emacs.Font: explicit class\n Editor.Font : explicit instance  \nEditor.Font: duplicate",
    );
    assert_eq!(
        resources.query(&query).as_deref(),
        Some("explicit instance  ")
    );
    resources.set_database("Editor.Font:\nEmacs.Font: fallback");
    assert_eq!(resources.query(&query).as_deref(), Some(""));
}

#[cfg(windows)]
#[test]
fn windows_system_logical_colors_and_default_resources_match_gnu_registry_contract() {
    use neomacs_display_runtime::gui_resources::GuiResources;
    use neovm_core::emacs_core::display_host::GuiResourceQuery;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RegOverridePredefKey,
    };
    use winreg::{
        HKCU, RegKey,
        enums::{REG_DWORD, REG_EXPAND_SZ},
        types::ToRegValue,
    };

    struct IsolatedHives {
        path: String,
        _user: RegKey,
        _machine: RegKey,
    }
    impl Drop for IsolatedHives {
        fn drop(&mut self) {
            // SAFETY: this isolated nextest process owns both hive overrides.
            unsafe {
                RegOverridePredefKey(HKEY_CURRENT_USER, std::ptr::null_mut());
                RegOverridePredefKey(HKEY_LOCAL_MACHINE, std::ptr::null_mut());
            }
            HKCU.delete_subkey_all(&self.path).unwrap();
        }
    }

    let path = format!(
        r"Software\Neomacs\SystemColorsContract-{}",
        std::process::id()
    );
    assert!(HKCU.open_subkey(&path).is_err(), "fixture key must be new");
    let (root, _) = HKCU.create_subkey(&path).unwrap();
    let (user, _) = root.create_subkey("user").unwrap();
    let (machine, _) = root.create_subkey("machine").unwrap();
    let (machine_colors, _) = machine.create_subkey(r"Control Panel\Colors").unwrap();
    machine_colors.set_value("WindowText", &"10 20 30").unwrap();
    machine_colors.set_value("Window", &"250 245 240").unwrap();
    let mut expanded_color = "40 50 60".to_reg_value();
    expanded_color.vtype = REG_EXPAND_SZ;
    machine_colors
        .set_raw_value("ExpandedColor", &expanded_color)
        .unwrap();
    machine_colors.set_value("Invalid", &"not-rgb").unwrap();
    let mut dword = 42u32.to_reg_value();
    dword.vtype = REG_DWORD;
    machine_colors.set_raw_value("NonString", &dword).unwrap();

    let fixture = IsolatedHives {
        path,
        _user: user,
        _machine: machine,
    };
    // SAFETY: fixture owns both hive handles until Drop clears the overrides.
    unsafe {
        assert_eq!(
            RegOverridePredefKey(HKEY_CURRENT_USER, fixture._user.raw_handle()),
            0
        );
        assert_eq!(
            RegOverridePredefKey(HKEY_LOCAL_MACHINE, fixture._machine.raw_handle()),
            0
        );
    }

    let resources = GuiResources::default();

    // When `HKCU\Control Panel\Colors` is absent, GNU falls back to HKLM.
    let hklm_colors = resources.platform_logical_colors();
    assert!(
        hklm_colors.contains(&("SystemWindowText".into(), (10, 20, 30))),
        "hklm_colors={hklm_colors:?}"
    );
    assert!(
        hklm_colors.contains(&("SystemWindow".into(), (250, 245, 240))),
        "hklm_colors={hklm_colors:?}"
    );
    assert!(
        hklm_colors.contains(&("SystemExpandedColor".into(), (40, 50, 60))),
        "GNU reads REG_EXPAND_SZ in Control Panel\\Colors: {hklm_colors:?}"
    );
    assert!(
        !hklm_colors
            .iter()
            .any(|(name, _)| name == "SystemInvalid" || name == "SystemNonString"),
        "malformed/non-REG_SZ values must be skipped: {hklm_colors:?}"
    );

    // Once `HKCU\Control Panel\Colors` exists, GNU reads HKCU alone (no HKLM merge).
    let (user_colors, _) = fixture
        ._user
        .create_subkey(r"Control Panel\Colors")
        .unwrap();
    user_colors.set_value("WindowText", &"1 2 3").unwrap();
    let hkcu_colors = resources.platform_logical_colors();
    assert_eq!(hkcu_colors, vec![("SystemWindowText".into(), (1, 2, 3))]);

    // `SYSTEM_DEFAULT_RESOURCES` matches both `emacs.*` and `neomacs.*`, never custom `-name`.
    for (name, expected) in [
        ("emacs.foreground", Some("SystemWindowText")),
        ("neomacs.foreground", Some("SystemWindowText")),
        ("NEOMACS.BACKGROUND", Some("SystemWindow")),
        ("custom.foreground", None),
    ] {
        let query = GuiResourceQuery {
            name: name.into(),
            class: "Emacs.Foreground".into(),
            inhibit_native: false,
        };
        assert_eq!(resources.query(&query).as_deref(), expected, "{name}");
    }
    let inhibited = GuiResourceQuery {
        name: "neomacs.foreground".into(),
        class: "Emacs.Foreground".into(),
        inhibit_native: true,
    };
    assert_eq!(resources.query(&inhibited), None);
}

#[cfg(target_os = "macos")]
#[test]
fn cocoa_resources_use_standard_defaults_class_and_gnu_boolean_prefixes() {
    use neomacs_display_runtime::gui_resources::GuiResources;
    use neovm_core::emacs_core::display_host::GuiResourceQuery;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSArgumentDomain, NSDictionary, NSNumber, NSString, NSUserDefaults};

    autoreleasepool(|_| {
        let defaults = NSUserDefaults::standardUserDefaults();
        // SAFETY: Foundation's immutable constant is valid for the process lifetime.
        let domain = unsafe { NSArgumentDomain };
        let key = NSString::from_str("ResourceContract");
        // NSArgumentDomain is volatile and is always in the defaults search
        // list. A custom volatile domain is not searched by addSuiteNamed.
        struct ArgumentDomain<'a> {
            defaults: &'a NSUserDefaults,
            name: &'a NSString,
            previous: Retained<NSDictionary<NSString, AnyObject>>,
        }
        impl Drop for ArgumentDomain<'_> {
            fn drop(&mut self) {
                // SAFETY: this is the unchanged property-list dictionary read
                // from this domain before installing the test fixture.
                unsafe {
                    self.defaults
                        .setVolatileDomain_forName(&self.previous, self.name);
                }
            }
        }
        let _domain = ArgumentDomain {
            defaults: &defaults,
            name: domain,
            previous: defaults.volatileDomainForName(domain),
        };
        let resources = GuiResources::default();
        let mut query = GuiResourceQuery {
            name: "ignored.font".into(),
            class: "Emacs.ResourceContract".into(),
            inhibit_native: false,
        };
        for (value, expected) in [
            ("Mono-13", "Mono-13"),
            ("YESplease", "true"),
            ("Nothing", "false"),
            ("", ""),
        ] {
            let value = NSString::from_str(value);
            let dictionary = NSDictionary::<NSString, objc2::runtime::AnyObject>::from_slices(
                &[&*key],
                &[&*value],
            );
            // SAFETY: the dictionary contains only NSString keys and values.
            unsafe {
                defaults.setVolatileDomain_forName(&dictionary, domain);
            }
            assert_eq!(defaults.stringForKey(&key).as_deref(), Some(&*value));
            assert_eq!(resources.query(&query).as_deref(), Some(expected));
        }
        let number = NSNumber::new_i32(42);
        let custom_key = NSString::from_str("Custom.ResourceContract");
        let dictionary = NSDictionary::<NSString, AnyObject>::from_slices(
            &[&*key, &*custom_key],
            &[&*number, &*number],
        );
        // SAFETY: NSNumber is a supported property-list value.
        unsafe {
            defaults.setVolatileDomain_forName(&dictionary, domain);
        }
        assert_eq!(resources.query(&query).as_deref(), Some("42"));
        query.class = "Custom.ResourceContract".into();
        assert_eq!(resources.query(&query).as_deref(), Some("42"));
        query.inhibit_native = true;
        assert_eq!(resources.query(&query), None);
    });
}
