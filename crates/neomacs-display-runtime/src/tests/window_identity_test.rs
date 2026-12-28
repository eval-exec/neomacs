use super::*;

#[path = "../desktop_entry_contract.rs"]
mod desktop_entry_contract;

#[test]
fn packaged_desktop_entry_matches_typed_runtime_identity() {
    let desktop_entry = include_str!("../../assets/neomacs.desktop");
    let client_entry = include_str!("../../assets/neomacsclient.desktop");

    let validated = desktop_entry_contract::validate_desktop_pair(
        NEOMACS_APPLICATION.app_id().as_str(),
        desktop_entry,
        client_entry,
    )
    .expect("canonical desktop entries must satisfy build-time contract");
    assert_eq!(
        validated.icon_name,
        NEOMACS_APPLICATION.icon_name().as_str()
    );

    assert_eq!(NEOMACS_APPLICATION.app_id().as_str(), "neomacs");
    assert_eq!(
        NEOMACS_APPLICATION.desktop_file_id().as_str(),
        "neomacs.desktop"
    );
    assert_eq!(NEOMACS_APPLICATION.icon_name().as_str(), "neomacs");
    assert!(desktop_entry.contains("\nGenericName=Text Editor\n"));
    assert!(desktop_entry.contains("\nMimeType="));
    assert!(desktop_entry.contains("text/plain;"));
    assert!(desktop_entry.contains("\nIcon=neomacs\n"));
    assert!(desktop_entry.contains("\nStartupWMClass=neomacs\n"));

    assert!(client_entry.contains("\nGenericName=Text Editor\n"));
    assert!(client_entry.contains("\nIcon=neomacs\n"));
    assert!(client_entry.contains("\nStartupWMClass=neomacs\n"));
    assert!(client_entry.contains("x-scheme-handler/org-protocol;"));
    assert!(client_entry.contains("\nActions=new-window;new-instance;\n"));
    assert!(client_entry.contains("\n[Desktop Action new-window]\n"));
    assert!(client_entry.contains("\n[Desktop Action new-instance]\n"));
}

#[test]
fn desktop_entry_contract_rejects_unlisted_and_missing_desktop_actions() {
    let primary = include_str!("../../assets/neomacs.desktop");
    let client = include_str!("../../assets/neomacsclient.desktop");

    let client_with_unlisted =
        format!("{client}\n[Desktop Action unlisted]\nName=Unlisted\nExec=neomacs %F\n");
    let err =
        desktop_entry_contract::validate_desktop_pair("neomacs", primary, &client_with_unlisted)
            .expect_err("unlisted [Desktop Action ...] section in client entry must be rejected");
    assert!(
        err.contains("unlisted"),
        "expected unlisted action diagnostic, got: {err}"
    );

    let primary_with_unlisted =
        format!("{primary}\n[Desktop Action stray]\nName=Stray\nExec=neomacs %F\n");
    let err =
        desktop_entry_contract::validate_desktop_pair("neomacs", &primary_with_unlisted, client)
            .expect_err("unlisted [Desktop Action ...] section in primary entry must be rejected");
    assert!(
        err.contains("stray"),
        "expected stray action diagnostic, got: {err}"
    );

    let client_with_nameless = format!("{client}\n[Desktop Action]\nName=Bad\nExec=neomacs %F\n");
    let err =
        desktop_entry_contract::validate_desktop_pair("neomacs", primary, &client_with_nameless)
            .expect_err("nameless [Desktop Action] section must be rejected");
    assert!(
        err.contains("nameless [Desktop Action]"),
        "expected nameless action diagnostic, got: {err}"
    );

    let client_missing_section = client.replace(
        "Actions=new-window;new-instance;",
        "Actions=new-window;new-instance;missing;",
    );
    let err =
        desktop_entry_contract::validate_desktop_pair("neomacs", primary, &client_missing_section)
            .expect_err("listed action without matching section must be rejected");
    assert!(
        err.contains("missing"),
        "expected missing section diagnostic, got: {err}"
    );
}

#[test]
fn linux_window_attributes_use_packaged_desktop_id() {
    let default_identity = WindowIdentity::default();
    assert_eq!(
        default_identity.instance,
        NEOMACS_APPLICATION.app_id().as_str()
    );
    assert_eq!(default_identity.class, "Emacs");

    let wayland_attrs =
        linux_window_identity(WindowAttributes::default(), true, &default_identity, false);
    let wayland_debug = format!("{wayland_attrs:?}");
    assert!(
        wayland_debug.contains(r#"general: "neomacs""#),
        "Wayland default app_id should be neomacs: {wayland_debug}"
    );

    let x11_attrs =
        linux_window_identity(WindowAttributes::default(), false, &default_identity, false);
    let x11_debug = format!("{x11_attrs:?}");
    assert!(
        x11_debug.contains(r#"general: "Emacs""#) && x11_debug.contains(r#"instance: "neomacs""#),
        "X11 default WM_CLASS should be (instance=neomacs, class=Emacs): {x11_debug}"
    );
}

#[test]
fn linux_window_attributes_follow_custom_resource_name_and_class() {
    let custom = WindowIdentity::new("scratch-emacs", "Emacs");
    let wayland_attrs = linux_window_identity(WindowAttributes::default(), true, &custom, false);
    let wayland_debug = format!("{wayland_attrs:?}");
    assert!(
        wayland_debug.contains(r#"general: "scratch-emacs""#),
        "Wayland app_id should follow --name / x-resource-name: {wayland_debug}"
    );

    let x11_attrs = linux_window_identity(WindowAttributes::default(), false, &custom, false);
    let x11_debug = format!("{x11_attrs:?}");
    assert!(
        x11_debug.contains(r#"general: "Emacs""#)
            && x11_debug.contains(r#"instance: "scratch-emacs""#),
        "X11 WM_CLASS should put resource name in instance and class in general: {x11_debug}"
    );

    // Reverse-DNS Wayland app_ids (dots preserved, GNU pgtkfns.c:2145).
    let dotted = WindowIdentity::new("org.example.scratch", "CustomClass");
    let dotted_wayland = format!(
        "{:?}",
        linux_window_identity(WindowAttributes::default(), true, &dotted, false)
    );
    assert!(
        dotted_wayland.contains(r#"general: "org.example.scratch""#),
        "Wayland app_id should preserve reverse-DNS dots: {dotted_wayland}"
    );
    let dotted_x11 = format!(
        "{:?}",
        linux_window_identity(WindowAttributes::default(), false, &dotted, false)
    );
    assert!(
        dotted_x11.contains(r#"general: "CustomClass""#)
            && dotted_x11.contains(r#"instance: "org.example.scratch""#),
        "X11 WM_CLASS should preserve custom class and instance: {dotted_x11}"
    );
}

#[test]
fn linux_window_attributes_forward_override_redirect() {
    let attrs = linux_window_identity(
        WindowAttributes::default(),
        false,
        &WindowIdentity::default(),
        true,
    );
    let debug = format!("{attrs:?}");
    assert!(
        debug.contains("override_redirect: true"),
        "X11 window attributes should carry override_redirect: {debug}"
    );
}
