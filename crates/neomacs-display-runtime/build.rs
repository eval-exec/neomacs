//! Build-time application identity shared with the Linux desktop entry.

#[path = "src/desktop_entry_contract.rs"]
mod desktop_entry_contract;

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
    let client_desktop_entry = crate_dir.join("assets/neomacsclient.desktop");
    println!("cargo:rerun-if-changed={}", desktop_entry.display());
    println!("cargo:rerun-if-changed={}", client_desktop_entry.display());
    println!(
        "cargo:rerun-if-changed={}",
        crate_dir.join("src/desktop_entry_contract.rs").display()
    );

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
    let client_contents =
        fs::read_to_string(&client_desktop_entry).expect("read canonical client desktop entry");
    let validated =
        desktop_entry_contract::validate_desktop_pair(app_id, &primary_contents, &client_contents)
            .unwrap_or_else(|error| panic!("{error}"));

    for (name, value) in [
        ("NEOMACS_GENERATED_APP_ID", app_id),
        ("NEOMACS_GENERATED_DESKTOP_FILE_ID", desktop_file_id),
        ("NEOMACS_GENERATED_ICON_NAME", validated.icon_name),
    ] {
        assert!(
            !value.contains(['\n', '\r']),
            "{name} cannot contain line breaks when delivered via cargo:rustc-env"
        );
        println!("cargo:rustc-env={name}={value}");
    }
}
