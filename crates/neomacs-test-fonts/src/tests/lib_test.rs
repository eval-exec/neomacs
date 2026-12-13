#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use crate::*;

#[test]
fn font_fixture_cache_root_prefers_the_explicit_directory() {
    let workspace = std::path::PathBuf::from("/work");
    let resolved = resolve_font_fixture_cache_root(
        Some("/shared/fonts".into()),
        Some("/xdg".into()),
        Some("/home/tester".into()),
        workspace,
    );
    assert_eq!(resolved, std::path::PathBuf::from("/shared/fonts"));
}

#[test]
fn font_fixture_cache_root_uses_xdg_then_home_then_the_workspace() {
    let workspace = std::path::PathBuf::from("/work");
    let xdg = resolve_font_fixture_cache_root(
        None,
        Some("/xdg".into()),
        Some("/home/tester".into()),
        workspace.clone(),
    );
    assert_eq!(xdg, std::path::PathBuf::from("/xdg/neomacs/font-fixtures"));
    let home =
        resolve_font_fixture_cache_root(None, None, Some("/home/tester".into()), workspace.clone());
    assert_eq!(
        home,
        std::path::PathBuf::from("/home/tester/.cache/neomacs/font-fixtures")
    );
    let fallback = resolve_font_fixture_cache_root(None, Some("".into()), None, workspace.clone());
    assert_eq!(
        fallback,
        std::path::PathBuf::from("/work/tmp/font-fixtures")
    );
}

#[test]
fn pins_that_share_a_stem_keep_distinct_partial_paths() {
    let cache = std::path::Path::new("/cache");
    let names = [
        "spleen-8x16.bdf",
        "spleen-8x16.pcf",
        "spleen-8x16.otb",
        "spleen-8x16.woff",
        "spleen-8x16.woff2",
    ];
    let partials: Vec<_> = names
        .iter()
        .map(|name| partial_download_path(&cache.join(name)))
        .collect();
    for (name, partial) in names.iter().zip(&partials) {
        assert_eq!(partial, &cache.join(format!("{name}.partial")), "{name}");
    }
    for index in 0..partials.len() {
        for other in (index + 1)..partials.len() {
            assert_ne!(partials[index], partials[other]);
        }
    }
}

#[test]
fn fixture_fetch_message_names_the_url_the_pin_and_the_io_error() {
    let message = fixture_fetch_message(
        "https://example.invalid/font.zip",
        "abc123",
        &"unexpected end of file",
    );
    assert_eq!(
        message,
        "FIXTURE-FETCH: url=https://example.invalid/font.zip sha256=abc123 error=unexpected end of file"
    );
}

#[test]
fn offline_policy_parses_env_values_and_fails_closed_without_network() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "offline_policy_parses_env_values_and_fails_closed_without_ne",
    )
    .expect("create owned test scratch");
    assert_eq!(
        resolve_font_fixture_fetch_policy(None),
        FontFixtureFetchPolicy::FetchOnMiss
    );
    for falsy in ["", "0", "false", "FALSE", "no", "No", "  "] {
        assert_eq!(
            resolve_font_fixture_fetch_policy(Some(falsy.into())),
            FontFixtureFetchPolicy::FetchOnMiss,
            "falsy={falsy:?}"
        );
    }
    for truthy in ["1", "true", "yes", "strict"] {
        assert_eq!(
            resolve_font_fixture_fetch_policy(Some(truthy.into())),
            FontFixtureFetchPolicy::CacheOnly,
            "truthy={truthy:?}"
        );
    }

    let empty = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!(
            "neomacs-test-fonts-offline-{}",
            std::process::id()
        ))
        .expect("relative test fixture path"),
    );
    let _ = fs::remove_dir_all(&empty);

    // Missing FreeSerif in CacheOnly mode must fail closed with MissingCached,
    // never attempting to download from ftp.gnu.org or creating directories.
    let err = prepare_free_serif_in(&empty, FontFixtureFetchPolicy::CacheOnly)
        .expect_err("empty cache in CacheOnly mode must fail closed");
    assert!(
        matches!(err, FixtureError::MissingCached { .. }),
        "expected MissingCached, got {err:?}"
    );
    assert!(
        err.to_string().contains(FREE_SERIF_NAME) && err.to_string().contains(FREE_SERIF_SHA256),
        "error message must name fixture and sha256: {err}"
    );
    assert!(
        !empty.exists(),
        "CacheOnly miss must not create cache directories or lock files"
    );

    // Corrupted bytes in CacheOnly mode must also fail closed, never overwrite
    // via network fetch.
    fs::create_dir_all(&empty).unwrap();
    let bad_path = empty.join(
        ::neomacs_test_env::RelativeTestPath::new(FREE_SERIF_NAME)
            .expect("relative test fixture path"),
    );
    fs::write(&bad_path, b"not-free-serif").unwrap();
    let bad_err = prepare_free_serif_in(&empty, FontFixtureFetchPolicy::CacheOnly)
        .expect_err("corrupted cache entry must fail closed");
    assert!(matches!(bad_err, FixtureError::MissingCached { .. }));

    // A matching verified single-file pin succeeds offline with zero network.
    let payload = b"verified-offline-font-bytes";
    let digest = sha256_bytes(payload);
    let expected: &'static str = Box::leak(digest.into_boxed_str());
    let good_path = empty.join("offline-hit.ttf");
    fs::write(&good_path, payload).unwrap();
    let hit = install_pinned_file_in(
        &empty,
        "offline-hit.ttf",
        "https://nonexistent.invalid/must-not-be-fetched.ttf",
        expected,
        FontFixtureFetchPolicy::CacheOnly,
    )
    .expect("verified cached file must succeed in CacheOnly mode");
    assert_eq!(hit, good_path);

    let _ = fs::remove_dir_all(&empty);
}

#[test]
fn downloads_and_verifies_every_public_fixture() {
    let fixtures = spleen_2_2_0();
    for path in [
        fixtures.bdf(),
        fixtures.pcf(),
        fixtures.pcf_gz(),
        fixtures.otb(),
        fixtures.woff(),
        fixtures.woff2(),
    ] {
        assert!(path.is_file(), "{}", path.display());
    }
    assert!(gzip_expands_to(&fixtures.pcf_gz(), &fixtures.pcf()).unwrap());
}

#[test]
fn downloads_the_nonzero_face_woff2_collection_fixture() {
    let bytes = std::fs::read(crate::woff2_collection()).expect("downloaded WOFF2 collection");
    assert_eq!(&bytes[..8], b"wOF2ttcf");
}

#[test]
fn downloads_and_verifies_pinned_arabic_hebrew_and_serif_faces() {
    for (path, expected) in [
        (
            noto_sans_arabic_variable(),
            NOTO_SANS_ARABIC_VARIABLE_SHA256,
        ),
        (
            noto_sans_hebrew_variable(),
            NOTO_SANS_HEBREW_VARIABLE_SHA256,
        ),
        (noto_serif_variable(), NOTO_SERIF_VARIABLE_SHA256),
    ] {
        verify_sha256(path, expected).expect("pinned shaping face checksum");
    }
}

#[test]
fn downloads_and_verifies_the_desktop_font_set() {
    let directory = desktop_fonts().directory();
    for name in [
        "UbuntuMono[wght].ttf",
        "UbuntuMono-Italic[wght].ttf",
        "Ubuntu[wdth,wght].ttf",
        "Ubuntu-Italic[wdth,wght].ttf",
        "DejaVuSansMono.ttf",
        "DejaVuSansMono-Bold.ttf",
        "DejaVuSans.ttf",
        "DejaVuSans-Bold.ttf",
    ] {
        let path = directory.join(name);
        assert!(path.is_file(), "{}", path.display());
        assert!(std::fs::metadata(&path).unwrap().len() > 0, "{name}");
    }
    // The suite's fontconfig points at this directory alone; a stray face
    // would change family selection behind the fixtures' backs.  Ignore
    // non-font leftovers (a crash can leave a `.partial`), which fontconfig
    // does not scan.
    let mut faces: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("ttf" | "otf")
            )
        })
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    faces.sort();
    assert_eq!(
        faces,
        [
            "DejaVuSans-Bold.ttf",
            "DejaVuSans.ttf",
            "DejaVuSansMono-Bold.ttf",
            "DejaVuSansMono.ttf",
            "Ubuntu-Italic[wdth,wght].ttf",
            "UbuntuMono-Italic[wght].ttf",
            "UbuntuMono[wght].ttf",
            "Ubuntu[wdth,wght].ttf",
        ]
    );
}
