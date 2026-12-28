//! Build-time application identity shared with the Linux desktop entry.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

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
    println!("cargo:rerun-if-changed={}", desktop_entry.display());

    let desktop_file_id = desktop_entry
        .file_name()
        .and_then(|name| name.to_str())
        .expect("desktop entry must have a UTF-8 filename");
    let app_id = desktop_entry
        .file_stem()
        .and_then(|name| name.to_str())
        .expect("desktop entry must have a UTF-8 stem");
    let contents = fs::read_to_string(&desktop_entry).expect("read canonical desktop entry");
    let icon_name = desktop_entry_value(&contents, "Icon");
    let startup_wm_class = desktop_entry_value(&contents, "StartupWMClass");
    let mime_types = desktop_entry_value(&contents, "MimeType");
    validate_desktop_mime_types(mime_types);
    assert_eq!(
        startup_wm_class, app_id,
        "StartupWMClass must match the desktop file stem/application ID"
    );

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

fn desktop_entry_value<'a>(contents: &'a str, key: &str) -> &'a str {
    let prefix = format!("{key}=");
    let mut matches = contents
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix));
    let value = matches
        .next()
        .unwrap_or_else(|| panic!("canonical desktop entry must define {key}"));
    assert!(
        matches.next().is_none(),
        "canonical desktop entry must define {key} exactly once"
    );
    assert!(!value.is_empty(), "canonical desktop entry has empty {key}");
    value
}

fn validate_desktop_mime_types(value: &str) {
    assert!(
        value.ends_with(';'),
        "canonical desktop entry MimeType list must terminate with ';': {value:?}"
    );
    let mut seen = std::collections::BTreeSet::new();
    for entry in value.strip_suffix(';').unwrap().split(';') {
        assert!(
            !entry.is_empty(),
            "canonical desktop entry MimeType list contains an empty item: {value:?}"
        );
        let (kind, subtype) = entry.split_once('/').unwrap_or_else(|| {
            panic!("canonical desktop entry MimeType entry must be type/subtype: {entry:?}")
        });
        assert!(
            !kind.is_empty() && !subtype.is_empty() && !entry.chars().any(char::is_whitespace),
            "canonical desktop entry MimeType entry is malformed: {entry:?}"
        );
        assert!(
            seen.insert(entry),
            "canonical desktop entry MimeType list contains duplicate entry: {entry:?}"
        );
    }
    assert!(
        seen.contains("text/plain"),
        "canonical desktop entry MimeType list must register text/plain"
    );
}
