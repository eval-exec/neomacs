use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use neomacs_atomic_publish::non_publishing::StageDir;

use super::{FontCacheSeed, SandboxFontCache, host_font_cache_dir, is_cache_file};

const CACHE: &str = "0302da824d3516a4901ea3cf1cb11f2e-le64.cache-12";
const ALIAS: &str = "0302da824d3516a4901ea3cf1cb11f2e-le64.cache-11";

fn os(value: &str) -> Option<OsString> {
    Some(OsString::from(value))
}

#[test]
fn host_cache_follows_the_xdg_rule() {
    assert_eq!(
        host_font_cache_dir(os("/x/cache"), os("/home/u")),
        Some(PathBuf::from("/x/cache/fontconfig"))
    );
    for ignored_xdg in [None, os(""), os("relative/cache")] {
        assert_eq!(
            host_font_cache_dir(ignored_xdg, os("/home/u")),
            Some(PathBuf::from("/home/u/.cache/fontconfig"))
        );
    }
    assert_eq!(host_font_cache_dir(None, os("")), None);
    assert_eq!(host_font_cache_dir(os("relative"), None), None);
}

#[test]
fn only_versioned_cache_files_count_as_caches() {
    for name in [
        CACHE,
        ALIAS,
        "f6b893a7224233d96cb72fd88691c0b4-le64.cache-9",
    ] {
        assert!(is_cache_file(OsStr::new(name)), "{name}");
    }
    for name in [
        "CACHEDIR.TAG",
        "0302da824d3516a4901ea3cf1cb11f2e-le64.cache-12.LCK",
        "0302da824d3516a4901ea3cf1cb11f2e-le64.cache-12.NEW",
        "x.cache-",
    ] {
        assert!(!is_cache_file(OsStr::new(name)), "{name}");
    }
}

/// A host cache with one cache file, its version alias and the tag file.
fn host_cache(root: &Path) -> PathBuf {
    let host = StageDir::create(root.join("host/fontconfig")).expect("host cache");
    host.write(CACHE, b"cache body").expect("cache file");
    host.write(
        "CACHEDIR.TAG",
        b"Signature: 8a477f597d28d172789f06886806bc55",
    )
    .expect("tag file");
    alias(host.path(), ALIAS, CACHE);
    host.path().to_path_buf()
}

#[cfg(unix)]
fn alias(directory: &Path, name: &str, target: &str) {
    #[expect(
        clippy::disallowed_methods,
        reason = "Test fixture: a fontconfig version alias inside this test's temp directory."
    )]
    std::os::unix::fs::symlink(target, directory.join(name)).expect("alias link");
}

#[cfg(not(unix))]
fn alias(directory: &Path, name: &str, target: &str) {
    StageDir::at(directory)
        .expect("host cache")
        .copy_in(&directory.join(target), name)
        .expect("alias copy");
}

#[test]
fn seed_copies_the_host_cache_and_keeps_aliases() {
    let root = tempfile::tempdir().expect("temp dir");
    let host = host_cache(root.path());
    let sandbox_cache = root.path().join("sandbox/cache");

    let cache = SandboxFontCache::seed_from(&sandbox_cache, Some(host.clone())).expect("seed");

    assert_eq!(
        cache.seed_record(),
        &FontCacheSeed::Copied {
            source: host,
            entries: 3
        }
    );
    let seeded = sandbox_cache.join("fontconfig");
    assert_eq!(
        std::fs::read(seeded.join(CACHE)).expect("copied cache"),
        b"cache body"
    );
    #[cfg(unix)]
    assert_eq!(
        std::fs::read_link(seeded.join(ALIAS)).expect("alias stays a link"),
        Path::new(CACHE)
    );
    cache
        .verify_no_rescan()
        .expect("an untouched seed is no rescan");
}

#[test]
fn a_cache_file_written_after_the_seed_rejects_the_run() {
    let root = tempfile::tempdir().expect("temp dir");
    let host = host_cache(root.path());
    let sandbox_cache = root.path().join("sandbox/cache");
    let cache = SandboxFontCache::seed_from(&sandbox_cache, Some(host.clone())).expect("seed");
    let seeded = StageDir::at(sandbox_cache.join("fontconfig")).expect("seeded cache");

    seeded
        .write("f6b893a7224233d96cb72fd88691c0b4-le64.cache-12", b"rescan")
        .expect("new cache file");

    let message = cache.verify_no_rescan().expect_err("a rescan was hidden");
    assert!(
        message.contains("f6b893a7224233d96cb72fd88691c0b4-le64.cache-12"),
        "{message}"
    );
    assert!(message.contains(&host.display().to_string()), "{message}");
    assert!(message.contains("fc-cache"), "{message}");
}

#[test]
fn a_rewritten_seeded_cache_file_rejects_the_run() {
    let root = tempfile::tempdir().expect("temp dir");
    let host = host_cache(root.path());
    let sandbox_cache = root.path().join("sandbox/cache");
    let cache = SandboxFontCache::seed_from(&sandbox_cache, Some(host)).expect("seed");

    StageDir::at(sandbox_cache.join("fontconfig"))
        .expect("seeded cache")
        .write(CACHE, b"a longer, rescanned cache body")
        .expect("rewrite");

    let message = cache.verify_no_rescan().expect_err("a rewrite was hidden");
    assert!(message.contains(CACHE), "{message}");
}

#[test]
fn a_tag_file_alone_is_no_rescan() {
    let root = tempfile::tempdir().expect("temp dir");
    let sandbox_cache = root.path().join("sandbox/cache");
    let missing = root.path().join("no-such-host/fontconfig");
    let cache = SandboxFontCache::seed_from(&sandbox_cache, Some(missing.clone())).expect("seed");
    assert_eq!(
        cache.seed_record(),
        &FontCacheSeed::HostHasNone {
            searched: Some(missing)
        }
    );

    StageDir::create(sandbox_cache.join("fontconfig"))
        .expect("cache dir")
        .write("CACHEDIR.TAG", b"Signature")
        .expect("tag");

    cache
        .verify_no_rescan()
        .expect("the tag file is not a cache");
}

#[test]
fn a_rescan_without_any_host_cache_names_the_missing_cache() {
    let root = tempfile::tempdir().expect("temp dir");
    let sandbox_cache = root.path().join("sandbox/cache");
    let cache = SandboxFontCache::seed_from(&sandbox_cache, None).expect("seed");
    assert_eq!(
        cache.seed_record(),
        &FontCacheSeed::HostHasNone { searched: None }
    );

    StageDir::create(sandbox_cache.join("fontconfig"))
        .expect("cache dir")
        .write(CACHE, b"rescan")
        .expect("cache file");

    let message = cache.verify_no_rescan().expect_err("a rescan was hidden");
    assert!(
        message.contains("Neither XDG_CACHE_HOME nor HOME"),
        "{message}"
    );
}

#[test]
fn the_seed_record_serializes_with_its_state() {
    let record = serde_json::to_value(FontCacheSeed::Copied {
        source: PathBuf::from("/home/u/.cache/fontconfig"),
        entries: 3,
    })
    .expect("serialize");
    assert_eq!(
        record,
        serde_json::json!({
            "state": "copied",
            "source": "/home/u/.cache/fontconfig",
            "entries": 3
        })
    );
}

#[test]
fn seed_keeps_entries_an_earlier_launch_wrote() {
    let root = tempfile::tempdir().expect("temp dir");
    let host = host_cache(root.path());
    let sandbox_cache = root.path().join("sandbox/cache");
    let earlier = StageDir::create(sandbox_cache.join("fontconfig")).expect("sandbox cache");
    earlier
        .write(CACHE, b"written by a provenance launch")
        .expect("cache file");
    alias(earlier.path(), ALIAS, CACHE);

    let cache = SandboxFontCache::seed_from(&sandbox_cache, Some(host.clone())).expect("seed");

    assert_eq!(
        cache.seed_record(),
        &FontCacheSeed::Copied {
            source: host,
            entries: 1
        }
    );
    assert_eq!(
        std::fs::read(earlier.path().join(CACHE)).expect("kept cache"),
        b"written by a provenance launch"
    );
    cache
        .verify_no_rescan()
        .expect("kept entries are the baseline");
}
