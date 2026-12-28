//! Build-time application identity shared with the Linux desktop entry.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DesktopEntryRole {
    Primary,
    Client,
}

fn main() {
    let crate_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest directory"));
    emit_application_identity(&crate_dir);

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        let stubs = crate_dir.join(".mingw-stubs");
        if stubs.exists() {
            println!("cargo:rustc-link-search=native={}", stubs.display());
        }
    }
}

fn emit_application_identity(crate_dir: &Path) {
    let desktop_entry = crate_dir.join("assets/neomacs.desktop");
    let client_desktop_entry = crate_dir.join("assets/neomacsclient.desktop");
    println!("cargo:rerun-if-changed={}", desktop_entry.display());
    println!("cargo:rerun-if-changed={}", client_desktop_entry.display());

    let desktop_file_id = desktop_entry
        .file_name()
        .and_then(|name| name.to_str())
        .expect("desktop entry must have a UTF-8 filename");
    let app_id = desktop_entry
        .file_stem()
        .and_then(|name| name.to_str())
        .expect("desktop entry must have a UTF-8 stem");
    let primary_contents =
        fs::read_to_string(&desktop_entry).expect("read canonical desktop entry");
    let primary = parse_desktop_entry(&primary_contents, DesktopEntryRole::Primary);
    let icon_name = primary.entry_value("Icon");
    let startup_wm_class = primary.entry_value("StartupWMClass");
    validate_desktop_mime_types(primary.entry_value("MimeType"), DesktopEntryRole::Primary);
    validate_desktop_actions(&primary);
    assert_eq!(
        startup_wm_class, app_id,
        "StartupWMClass must match the desktop file stem/application ID"
    );

    let client_contents =
        fs::read_to_string(&client_desktop_entry).expect("read canonical client desktop entry");
    let client = parse_desktop_entry(&client_contents, DesktopEntryRole::Client);
    assert_eq!(
        client.entry_value("Icon"),
        icon_name,
        "neomacsclient.desktop Icon must match neomacs.desktop"
    );
    assert_eq!(
        client.entry_value("StartupWMClass"),
        app_id,
        "neomacsclient.desktop StartupWMClass must match application ID"
    );
    validate_desktop_mime_types(client.entry_value("MimeType"), DesktopEntryRole::Client);
    validate_desktop_actions(&client);

    for (name, value) in [
        ("NEOMACS_GENERATED_APP_ID", app_id),
        ("NEOMACS_GENERATED_DESKTOP_FILE_ID", desktop_file_id),
        ("NEOMACS_GENERATED_ICON_NAME", icon_name),
    ] {
        assert!(
            !value.contains(['\n', '\r']),
            "{name} cannot contain line breaks when delivered via cargo:rustc-env"
        );
        println!("cargo:rustc-env={name}={value}");
    }
}

struct ParsedDesktopEntry<'a> {
    role: DesktopEntryRole,
    groups: BTreeMap<&'a str, BTreeMap<&'a str, &'a str>>,
}

impl<'a> ParsedDesktopEntry<'a> {
    fn entry_value(&self, key: &str) -> &'a str {
        let group = self
            .groups
            .get("Desktop Entry")
            .unwrap_or_else(|| panic!("{:?} desktop entry missing [Desktop Entry]", self.role));
        let value = group
            .get(key)
            .copied()
            .unwrap_or_else(|| panic!("{:?} desktop entry must define {key}", self.role));
        assert!(
            !value.is_empty(),
            "{:?} desktop entry has empty {key}",
            self.role
        );
        value
    }
}

fn parse_desktop_entry<'a>(contents: &'a str, role: DesktopEntryRole) -> ParsedDesktopEntry<'a> {
    let mut groups: BTreeMap<&'a str, BTreeMap<&'a str, &'a str>> = BTreeMap::new();
    let mut current_group: Option<&'a str> = None;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            assert!(
                !header.is_empty(),
                "{role:?} desktop entry has empty group header"
            );
            assert!(
                !groups.contains_key(header),
                "{role:?} desktop entry defines duplicate group [{header}]"
            );
            groups.insert(header, BTreeMap::new());
            current_group = Some(header);
            continue;
        }
        let group_name = current_group.unwrap_or_else(|| {
            panic!(
                "{role:?} desktop entry key-value line appears before any group header: {line:?}"
            )
        });
        let (key, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("{role:?} desktop entry line is not key=value: {line:?}"));
        let prev = groups
            .get_mut(group_name)
            .expect("current group exists")
            .insert(key, value);
        assert!(
            prev.is_none(),
            "{role:?} desktop entry defines duplicate key {key:?} in [{group_name}]"
        );
    }

    ParsedDesktopEntry { role, groups }
}

fn validate_desktop_mime_types(value: &str, role: DesktopEntryRole) {
    assert!(
        value.ends_with(';'),
        "{role:?} desktop entry MimeType list must terminate with ';': {value:?}"
    );
    let mut seen = BTreeSet::new();
    for entry in value.strip_suffix(';').unwrap().split(';') {
        assert!(
            !entry.is_empty(),
            "{role:?} desktop entry MimeType list contains an empty item: {value:?}"
        );
        let (kind, subtype) = entry.split_once('/').unwrap_or_else(|| {
            panic!("{role:?} desktop entry MimeType entry must be type/subtype: {entry:?}")
        });
        assert!(
            !kind.is_empty() && !subtype.is_empty() && !entry.chars().any(char::is_whitespace),
            "{role:?} desktop entry MimeType entry is malformed: {entry:?}"
        );
        assert!(
            seen.insert(entry),
            "{role:?} desktop entry MimeType list contains duplicate entry: {entry:?}"
        );
    }
    assert!(
        seen.contains("text/plain"),
        "{role:?} desktop entry MimeType list must register text/plain"
    );
    if role == DesktopEntryRole::Client {
        assert!(
            seen.contains("x-scheme-handler/org-protocol"),
            "neomacsclient.desktop MimeType list must register x-scheme-handler/org-protocol"
        );
    }
}

fn validate_desktop_actions(parsed: &ParsedDesktopEntry<'_>) {
    let role = parsed.role;
    assert!(
        !parsed.groups.contains_key("Desktop Action"),
        "{role:?} desktop entry contains nameless [Desktop Action] section"
    );
    let action_sections: BTreeSet<&str> = parsed
        .groups
        .keys()
        .filter_map(|group| group.strip_prefix("Desktop Action "))
        .collect();
    for section_id in &action_sections {
        assert!(
            !section_id.is_empty(),
            "{role:?} desktop entry contains empty [Desktop Action ] section"
        );
    }

    let listed_actions = parsed
        .groups
        .get("Desktop Entry")
        .and_then(|group| group.get("Actions"))
        .copied();
    let mut declared = BTreeSet::new();
    match (role, listed_actions) {
        (DesktopEntryRole::Client, None) => {
            panic!("{role:?} desktop entry must define Actions");
        }
        (DesktopEntryRole::Primary, None) => {}
        (_, Some(actions)) => {
            assert!(
                !actions.is_empty() && actions.ends_with(';'),
                "{role:?} desktop entry Actions list must be non-empty and terminate with ';': {actions:?}"
            );
            for action in actions.strip_suffix(';').unwrap().split(';') {
                assert!(
                    !action.is_empty(),
                    "{role:?} desktop entry Actions list contains an empty entry: {actions:?}"
                );
                assert!(
                    declared.insert(action),
                    "{role:?} desktop entry Actions list contains duplicate action {action:?}"
                );
            }
        }
    }

    assert_eq!(
        declared, action_sections,
        "{role:?} desktop entry Actions= entries must exactly match [Desktop Action <id>] sections"
    );

    for action in declared {
        let group_name = format!("Desktop Action {action}");
        let group = parsed
            .groups
            .get(group_name.as_str())
            .expect("bijection verified above");
        assert!(
            group.get("Name").is_some_and(|v| !v.is_empty()),
            "{role:?} desktop entry [{group_name}] must define non-empty Name"
        );
        assert!(
            group.get("Exec").is_some_and(|v| !v.is_empty()),
            "{role:?} desktop entry [{group_name}] must define non-empty Exec"
        );
    }
}
