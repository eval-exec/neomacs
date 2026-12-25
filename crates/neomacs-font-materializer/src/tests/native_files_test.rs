use std::path::Path;

use super::*;

fn copy_fixture(source: &Path, directory: &Path, name: &str) -> PathBuf {
    std::fs::create_dir_all(directory).expect("create fixture directory");
    let path = directory.join(name);
    #[expect(clippy::disallowed_methods, reason = "test fixture under tempdir")]
    std::fs::copy(source, &path).expect("copy fixture font");
    path
}

fn families(database: &fontdb::Database) -> Vec<String> {
    database
        .faces()
        .map(|face| face.families[0].0.clone())
        .collect()
}

#[test]
fn unscanned_files_are_added_once_after_the_scanned_faces() {
    let root = tempfile::tempdir().expect("temporary directory");
    let scanned = root.path().join("scanned");
    let registered = root.path().join("registered");
    let mono = copy_fixture(
        neomacs_test_fonts::noto_sans_mono_variable(),
        &scanned,
        "Mono.ttf",
    );
    let serif = copy_fixture(
        neomacs_test_fonts::noto_serif_variable(),
        &registered,
        "Serif.ttf",
    );
    let not_a_font = registered.join("notes.ttf");
    #[expect(clippy::disallowed_methods, reason = "test fixture under tempdir")]
    std::fs::write(&not_a_font, b"not a font").expect("write non-font file");
    let mut database = fontdb::Database::new();
    database.load_fonts_dir(&scanned);
    let before = families(&database);
    assert!(!before.is_empty(), "the scan loads the mono fixture");

    // The scanned file again, spelled as the native system may spell it.
    let respelled = if cfg!(windows) {
        scanned.join("MONO.TTF")
    } else {
        mono
    };
    let addition = add_unscanned_font_files(
        &mut database,
        [
            respelled,
            serif.clone(),
            serif,
            registered.join("missing.ttf"),
            not_a_font.clone(),
        ],
    );

    assert_eq!(
        addition,
        FontFileAddition {
            added: 1,
            unreadable: 2
        }
    );
    let after = families(&database);
    assert_eq!(
        after[..before.len()],
        before[..],
        "scanned faces keep their order"
    );
    let mut serif_only = fontdb::Database::new();
    serif_only
        .load_font_file(registered.join("Serif.ttf"))
        .expect("load serif fixture");
    assert_eq!(after[before.len()..], families(&serif_only)[..]);
}

/// Every native file fontdb can read is in the system catalog.
#[cfg(any(target_os = "macos", windows))]
#[test]
fn the_system_catalog_holds_every_registered_font_file() {
    let files = platform::registered_font_files().expect("native font file list");
    assert!(!files.is_empty(), "the native font system lists files");
    let catalog = database_files(&crate::fontdb::shared_system_font_database());
    let missing = files
        .iter()
        .filter(|path| !catalog.contains(&FontFileKey::of_path(path)))
        .filter(|path| {
            let mut readable = fontdb::Database::new();
            readable.load_font_file(path).is_ok() && !readable.is_empty()
        })
        .map(|path| path.display().to_string())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(
        missing.is_empty(),
        "native font files missing from the system catalog: {missing:?}"
    );
}
