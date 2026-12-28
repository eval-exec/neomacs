#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Tests for image `:file` path resolution.
//!
//! These lock in GNU's `image_find_image_fd` -> `openp` contract (the
//! resolution backing every image `:file`, relative or absolute) and the
//! single-decode [`ImageFileRequest`] classification that the evaluator
//! thread and the off-thread submission worker share.

use super::*;
use neovm_eval::emacs_core::eval::data::file_name_expand::expand_file_name;
use std::fs;
use tempfile::tempdir;

// ---------------------------------------------------------------------------
// image_find_image_file -- GNU image_find_image_fd / openp fidelity
// ---------------------------------------------------------------------------

/// Helper: build the search-path candidate the way `expand_file_name` does, so
/// expected paths match the resolver byte-for-byte regardless of platform.
fn expected(dir: &str, file: &str) -> String {
    expand_file_name(file, Some(dir))
}

#[test]
fn relative_file_found_in_first_search_dir() {
    // The #242 repro: a bare relative `:file` must be searched against
    // `data-directory/images` (here, a stand-in temp dir).
    let images = tempdir().unwrap();
    let splash = images.path().join("splash.svg");
    fs::write(&splash, b"<svg/>").unwrap();
    let dir = images.path().to_string_lossy().into_owned();

    let got = image_find_image_file("splash.svg", std::slice::from_ref(&dir));
    assert_eq!(got.as_deref(), Some(expected(&dir, "splash.svg").as_str()));
}

#[test]
fn relative_file_found_in_later_search_dir() {
    // openp tries each search-path element in order; the match may be in a
    // later directory (mirrors x-bitmap-file-path fallback).
    let a = tempdir().unwrap();
    let b = tempdir().unwrap();
    fs::write(b.path().join("icon.png"), b"\x89PNG").unwrap();
    let search_path = [
        a.path().to_string_lossy().into_owned(),
        b.path().to_string_lossy().into_owned(),
    ];

    let got = image_find_image_file("icon.png", &search_path);
    assert_eq!(
        got.as_deref(),
        Some(expected(&search_path[1], "icon.png").as_str())
    );
}

#[test]
fn absolute_file_returned_cleaned() {
    // An absolute `:file` overrides the search path; openp still cleans it.
    let images = tempdir().unwrap();
    let abs = images.path().join("abs.png");
    fs::write(&abs, b"\x89PNG").unwrap();
    let abs = abs.to_string_lossy().into_owned();
    let stray = tempdir().unwrap();
    let search_path = [stray.path().to_string_lossy().into_owned()];

    let got = image_find_image_file(&abs, &search_path);
    assert_eq!(got.as_deref(), Some(expand_file_name(&abs, None).as_str()));
}

#[test]
fn not_found_returns_none() {
    let images = tempdir().unwrap();
    let dir = images.path().to_string_lossy().into_owned();
    assert_eq!(image_find_image_file("nope.svg", &[dir]), None);
}

#[test]
fn directory_match_is_skipped() {
    // openp treats a matching directory as EISDIR and keeps searching; a bare
    // directory name must not be reported as a found image.
    let images = tempdir().unwrap();
    fs::create_dir(images.path().join("sub")).unwrap();
    let dir = images.path().to_string_lossy().into_owned();
    assert_eq!(image_find_image_file("sub", &[dir]), None);
}

#[test]
fn quoted_name_prefix_is_stripped() {
    // openp strips a leading "/:" (the quoted-file-name prefix) from the
    // expanded candidate before probing.
    let images = tempdir().unwrap();
    let real = images.path().join("splash.svg");
    fs::write(&real, b"<svg/>").unwrap();
    let quoted = format!("/:{}", real.to_string_lossy());

    let got = image_find_image_file(&quoted, &[]);
    assert_eq!(
        got.as_deref(),
        Some(expand_file_name(&quoted[2..], None).as_str())
    );
}

// ---------------------------------------------------------------------------
// ImageFileRequest -- single-decode classification
// ---------------------------------------------------------------------------

#[test]
fn classify_absolute_is_direct() {
    assert!(matches!(
        ImageFileRequest::classify("/a/b.png", None, Vec::new()),
        ImageFileRequest::Direct(s) if s == "/a/b.png"
    ));
}

#[test]
fn classify_tilde_slash_expands_inline_with_cached_home() {
    // `~/...` is resolvable without I/O once $HOME is cached: inline Direct.
    let req = ImageFileRequest::classify("~/Pictures/icon.png", Some("/home/u"), Vec::new());
    assert!(matches!(
        req,
        ImageFileRequest::Direct(ref s) if s == "/home/u/Pictures/icon.png"
    ));
    assert!(!req.needs_off_thread());
}

#[test]
fn classify_bare_tilde_expands_inline_with_cached_home() {
    let req = ImageFileRequest::classify("~", Some("/home/u"), Vec::new());
    assert!(matches!(req, ImageFileRequest::Direct(s) if s == "/home/u"));
}

#[test]
fn classify_named_user_deferred_off_thread() {
    // `~user/...` may consult NSS/LDAP; defer to the submission worker.
    let req = ImageFileRequest::classify("~some-user/x.png", Some("/home/u"), Vec::new());
    assert!(matches!(
        req,
        ImageFileRequest::ExpandHome(ref s) if s == "~some-user/x.png"
    ));
    assert!(req.needs_off_thread());
}

#[test]
fn classify_tilde_without_cached_home_is_deferred() {
    // No cached home: cannot expand inline, so defer (the worker uses $HOME).
    let req = ImageFileRequest::classify("~/x.png", None, Vec::new());
    assert!(matches!(
        req,
        ImageFileRequest::ExpandHome(ref s) if s == "~/x.png"
    ));
    assert!(req.needs_off_thread());
}

#[test]
fn classify_relative_searches_data_images_path() {
    // The bug: a bare relative name must be searched, not opened verbatim.
    let req = ImageFileRequest::classify(
        "splash.svg",
        Some("/home/u"),
        vec!["<data>/images".to_owned()],
    );
    match req {
        ImageFileRequest::Search {
            ref name,
            ref search_path,
        } => {
            assert_eq!(name, "splash.svg");
            assert_eq!(search_path, &vec!["<data>/images".to_owned()]);
        }
        other => panic!("expected Search, got {other:?}"),
    }
    assert!(req.needs_off_thread());
}

#[test]
fn cache_key_is_stable_per_variant() {
    // The catalog dedups entries on cache_key; it must be the expanded path for
    // inline-resolved Direct, and the raw name for deferred resolutions.
    let direct = ImageFileRequest::classify("~/p.png", Some("/h"), Vec::new());
    assert_eq!(direct.cache_key(), "/h/p.png");

    let abs = ImageFileRequest::classify("/a/b.png", None, Vec::new());
    assert_eq!(abs.cache_key(), "/a/b.png");

    let home = ImageFileRequest::classify("~u/p.png", Some("/h"), Vec::new());
    assert_eq!(home.cache_key(), "~u/p.png");

    let search = ImageFileRequest::classify("splash.svg", Some("/h"), vec!["/s".to_owned()]);
    assert_eq!(search.cache_key(), "splash.svg");
}

#[test]
fn resolve_direct_is_identity() {
    let req = ImageFileRequest::Direct("/abs.png".to_owned());
    assert_eq!(req.resolve().as_deref(), Some("/abs.png"));
}

#[test]
fn resolve_search_finds_relative_file() {
    let images = tempdir().unwrap();
    fs::write(images.path().join("splash.svg"), b"<svg/>").unwrap();
    let dir = images.path().to_string_lossy().into_owned();
    let req = ImageFileRequest::Search {
        name: "splash.svg".to_owned(),
        search_path: vec![dir.clone()],
    };
    assert_eq!(
        req.resolve().as_deref(),
        Some(expected(&dir, "splash.svg").as_str())
    );
}

#[test]
fn resolve_search_missing_returns_none() {
    let req = ImageFileRequest::Search {
        name: "nope.svg".to_owned(),
        search_path: vec!["/nonexistent-dir".to_owned()],
    };
    assert_eq!(req.resolve(), None);
}

#[test]
fn resolve_expand_home_uses_expand_file_name() {
    // The worker resolves deferred `~`-expansion lexically via expand-file-name.
    let req = ImageFileRequest::ExpandHome("~/x.png".to_owned());
    // Without $HOME override at the enum layer this mirrors the existing
    // worker: expand_file_name(name, None) against the process $HOME. Assert
    // the shape, not a specific $HOME value.
    let got = req
        .resolve()
        .expect("expand_file_name always yields a path");
    assert!(
        got.ends_with("/x.png"),
        "expected expanded home path ending in /x.png, got {got}"
    );
}

// ---------------------------------------------------------------------------
// GNU ENCODE_FILE + dynamic search path (EncodedImageFilePlan)
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn encode_image_file_plan_respects_file_name_coding_system_and_unibyte_bytes() {
    use neovm_value::value::Value;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp = neomacs_test_env::TestScratchDir::bounded("image-path-coding").unwrap();
    let dir_str = tmp.path().to_str().expect("UTF-8 scratch dir");
    let latin1_file_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"caf\xe9.png")).unwrap();
    let latin1_file = tmp.path().join(latin1_file_rel);
    fs::write(&latin1_file, b"\x89PNG").unwrap();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let multibyte_name = LispString::from_utf8(&format!("{dir_str}/caf\u{00e9}.png"));

    // Under iso-8859-1, ENCODE_FILE encodes U+00E9 as raw byte 0xE9 and matches the file on disk.
    eval.set_variable("file-name-coding-system", Value::symbol("iso-8859-1"));
    let iso_plan = encode_image_file_plan_in_context(&mut eval, &multibyte_name)
        .expect("iso-8859-1 ENCODE_FILE succeeds");
    assert!(!iso_plan.needs_off_thread());
    let iso_resolved = iso_plan.resolve().expect("Direct plan resolves");
    assert_eq!(iso_resolved, latin1_file);
    assert!(iso_resolved.is_file());

    // Pure snapshot path used by read-only layout walks agrees byte-for-byte.
    let env = capture_image_path_environment(&eval);
    let snapshot_plan = encode_image_file_plan_with_env(&multibyte_name, &env)
        .expect("snapshot ENCODE_FILE succeeds");
    assert_eq!(snapshot_plan, iso_plan);

    // Under utf-8, the same multibyte string encodes U+00E9 as 0xC3 0xA9 (not the Latin-1 file).
    eval.set_variable("file-name-coding-system", Value::symbol("utf-8"));
    let utf8_plan = encode_image_file_plan_in_context(&mut eval, &multibyte_name)
        .expect("utf-8 ENCODE_FILE succeeds");
    let utf8_resolved = utf8_plan.resolve().expect("Direct plan resolves");
    assert_ne!(utf8_resolved, latin1_file);
    assert!(!utf8_resolved.is_file());

    // A unibyte raw-byte path passes through ENCODE_FILE unchanged even under utf-8.
    let mut raw_bytes = dir_str.as_bytes().to_vec();
    raw_bytes.extend_from_slice(b"/caf\xe9.png");
    let unibyte_name = LispString::from_unibyte(raw_bytes);
    let unibyte_plan = encode_image_file_plan_in_context(&mut eval, &unibyte_name)
        .expect("unibyte ENCODE_FILE succeeds");
    assert_eq!(unibyte_plan.resolve(), Some(latin1_file));
}

#[cfg(unix)]
#[test]
fn encode_image_file_plan_searches_dynamic_data_dir_x_bitmap_home_and_quoted_prefix() {
    use neovm_value::value::Value;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp = neomacs_test_env::TestScratchDir::bounded("image-path-search").unwrap();
    let dir_str = tmp.path().to_str().expect("UTF-8 scratch dir");

    // 1. Dynamic x-bitmap-file-path directory with Latin-1 byte.
    let x_dir_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"xdir\xe9")).unwrap();
    let x_dir = tmp.path().join(x_dir_rel);
    fs::create_dir(&x_dir).unwrap();
    let x_file_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"rel\xe9.png")).unwrap();
    let x_file = x_dir.join(x_file_rel);
    fs::write(&x_file, b"\x89PNG").unwrap();

    // 2. Dynamic data-directory/images with Latin-1 byte.
    let data_dir_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"data\xe9")).unwrap();
    let data_dir = tmp.path().join(data_dir_rel);
    let data_images = data_dir.join("images");
    fs::create_dir_all(&data_images).unwrap();
    let data_file_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"splash\xe9.png")).unwrap();
    let data_file = data_images.join(data_file_rel);
    fs::write(&data_file, b"\x89PNG").unwrap();

    // 3. Dynamic HOME in process-environment with Latin-1 byte.
    let home_dir_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"home\xe9")).unwrap();
    let home_dir = tmp.path().join(home_dir_rel);
    fs::create_dir(&home_dir).unwrap();
    let home_file_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"pic\xe9.png")).unwrap();
    let home_file = home_dir.join(home_file_rel);
    fs::write(&home_file, b"\x89PNG").unwrap();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("file-name-coding-system", Value::symbol("iso-8859-1"));
    eval.set_variable(
        "data-directory",
        Value::string(format!("{dir_str}/data\u{00e9}/")),
    );
    eval.set_variable(
        "x-bitmap-file-path",
        Value::list(vec![Value::string(format!("{dir_str}/xdir\u{00e9}"))]),
    );
    eval.set_variable(
        "process-environment",
        Value::list(vec![Value::string(format!("HOME={dir_str}/home\u{00e9}"))]),
    );

    // Relative lookup finds x-bitmap-file-path match.
    let rel_plan =
        encode_image_file_plan_in_context(&mut eval, &LispString::from_utf8("rel\u{00e9}.png"))
            .expect("x-bitmap relative plan");
    assert!(matches!(
        rel_plan,
        EncodedImageFilePlan::SearchCandidates(_)
    ));
    assert!(rel_plan.needs_off_thread());
    assert_eq!(rel_plan.resolve(), Some(x_file));

    // Relative lookup finds data-directory/images match.
    let data_plan =
        encode_image_file_plan_in_context(&mut eval, &LispString::from_utf8("splash\u{00e9}.png"))
            .expect("data-directory relative plan");
    assert_eq!(data_plan.resolve(), Some(data_file));

    // ~/... expands against Lisp's process-environment HOME and encodes via iso-8859-1.
    let home_plan =
        encode_image_file_plan_in_context(&mut eval, &LispString::from_utf8("~/pic\u{00e9}.png"))
            .expect("HOME tilde plan");
    assert!(!home_plan.needs_off_thread());
    assert_eq!(home_plan.resolve(), Some(home_file.clone()));

    // Leading /: quoted prefix is stripped before ENCODE_FILE.
    let quoted_plan = encode_image_file_plan_in_context(
        &mut eval,
        &LispString::from_utf8(&format!("/:{dir_str}/home\u{00e9}/pic\u{00e9}.png")),
    )
    .expect("quoted prefix plan");
    assert_eq!(quoted_plan.resolve(), Some(home_file));

    // SVG :base-uri crosses ENCODE_FILE as well.
    let encoded_uri = encode_image_base_uri_in_context(
        &mut eval,
        &LispString::from_utf8(&format!("{dir_str}/home\u{00e9}/")),
    )
    .expect("base-uri ENCODE_FILE");
    assert_eq!(
        encoded_uri.to_path_buf(),
        tmp.path().join(OsStr::from_bytes(b"home\xe9/"))
    );
}

#[test]
fn encode_image_file_plan_rejects_nul_byte_with_filenamep_signal() {
    use neovm_value::error::{FlowRef, FlowResultExt as _};

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let with_nul = LispString::from_utf8("/tmp/a\0b.png");
    let result = encode_image_file_plan_in_context(&mut eval, &with_nul);
    match result.kinded_ref() {
        Err(FlowRef::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data.first().and_then(|v| v.as_bare_symbol_name()),
                Some("filenamep")
            );
        }
        other => panic!("expected FlowRef::Signal(wrong-type-argument filenamep), got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn encode_image_file_plan_snapshot_matches_live_encode_file_across_registered_codecs() {
    use neovm_value::value::Value;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let path = LispString::from_utf8("/tmp/caf\u{00e9}.png");

    for coding in ["utf-8", "iso-8859-1", "raw-text", "raw-text-dos"] {
        eval.set_variable("file-name-coding-system", Value::symbol(coding));
        for sample in [
            LispString::from_utf8("/tmp/caf\u{00e9}.png"),
            LispString::from_utf8("/tmp/line1\nline2.png"),
        ] {
            let live_plan = encode_image_file_plan_in_context(&mut eval, &sample)
                .unwrap_or_else(|err| panic!("live ENCODE_FILE failed for {coding}: {err:?}"));
            let env = capture_image_path_environment(&eval);
            let snapshot_plan = encode_image_file_plan_with_env(&sample, &env)
                .unwrap_or_else(|| panic!("snapshot ENCODE_FILE failed for {coding}"));
            assert_eq!(
                snapshot_plan, live_plan,
                "snapshot and live ENCODE_FILE must emit identical bytes for {coding}"
            );
        }
    }

    // Encodings that produce NUL bytes (like utf-16le on ASCII) fail both live
    // ENCODE_FILE (wrong-type-argument filenamep) and the snapshot codec (None).
    eval.set_variable("file-name-coding-system", Value::symbol("utf-16le"));
    assert!(encode_image_file_plan_in_context(&mut eval, &path).is_err());
    let env = capture_image_path_environment(&eval);
    assert!(encode_image_file_plan_with_env(&path, &env).is_none());
}

#[cfg(unix)]
#[test]
fn capture_image_path_environment_for_buffer_reads_each_buffers_default_directory_and_coding() {
    use neovm_value::value::Value;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir_a = neomacs_test_env::TestScratchDir::bounded("image-path-buf-a").unwrap();
    let dir_b = neomacs_test_env::TestScratchDir::bounded("image-path-buf-b").unwrap();
    let file_a_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"icon\xe9.png")).unwrap();
    let file_a = dir_a.path().join(file_a_rel);
    let file_b = dir_b.path().join("icon\u{00e9}.png");
    fs::write(&file_a, b"\x89PNG").unwrap();
    fs::write(&file_b, b"\x89PNG").unwrap();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("x-bitmap-file-path", Value::list(vec![Value::string(".")]));
    let buf_a = eval.edit.buffers.create_buffer("*img-buf-a*");
    let buf_b = eval.edit.buffers.create_buffer("*img-buf-b*");
    eval.set_buffer_local_binding_by_id(
        buf_a,
        intern("default-directory"),
        Value::string(format!("{}/", dir_a.path().display())),
    )
    .expect("set buf_a default-directory");
    eval.set_buffer_local_binding_by_id(
        buf_a,
        intern("file-name-coding-system"),
        Value::symbol("iso-8859-1"),
    )
    .expect("set buf_a file-name-coding-system");
    eval.set_buffer_local_binding_by_id(
        buf_b,
        intern("default-directory"),
        Value::string(format!("{}/", dir_b.path().display())),
    )
    .expect("set buf_b default-directory");
    eval.set_buffer_local_binding_by_id(
        buf_b,
        intern("file-name-coding-system"),
        Value::symbol("utf-8"),
    )
    .expect("set buf_b file-name-coding-system");

    // Even while `buf_a` is current, capturing for `buf_b` sees `buf_b`'s
    // `default-directory` and buffer-local `file-name-coding-system`.
    eval.edit.buffers.set_current(buf_a);
    let env_a = capture_image_path_environment_for_buffer(&eval, Some(buf_a));
    let env_b = capture_image_path_environment_for_buffer(&eval, Some(buf_b));

    let rel = LispString::from_utf8("icon\u{00e9}.png");
    let plan_a = encode_image_file_plan_with_env(&rel, &env_a).expect("plan_a");
    let plan_b = encode_image_file_plan_with_env(&rel, &env_b).expect("plan_b");
    assert_eq!(plan_a.resolve(), Some(file_a));
    assert_eq!(plan_b.resolve(), Some(file_b));
}

#[test]
fn capture_and_plan_defer_unset_home_and_tilde_user_search_paths_off_thread() {
    use neovm_value::value::Value;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // Explicit process-environment without HOME + ~user entries in both
    // data-directory and x-bitmap-file-path must stay purely lexical on the
    // evaluator thread and defer home lookup to ExpandHome candidates.
    eval.set_variable(
        "process-environment",
        Value::list(vec![Value::string("PATH=/usr/bin")]),
    );
    eval.set_variable(
        "data-directory",
        Value::string("~nonexistent-neomacs-user/share/"),
    );
    eval.set_variable(
        "x-bitmap-file-path",
        Value::list(vec![
            Value::string("~nonexistent-neomacs-user/bitmaps"),
            Value::string("~/local-bitmaps"),
        ]),
    );

    let env = capture_image_path_environment(&eval);
    #[cfg(not(windows))]
    assert!(
        env.home_directory.is_none(),
        "omitting HOME from process-environment must not call getpwuid on the evaluator thread"
    );

    #[cfg(not(windows))]
    {
        let tilde_plan =
            encode_image_file_plan_in_context(&mut eval, &LispString::from_utf8("~/icon.png"))
                .expect("tilde plan without HOME");
        assert!(matches!(
            tilde_plan,
            EncodedImageFilePlan::ExpandHome {
                lookup: DeferredHomeLookup::CurrentAccount,
                ..
            }
        ));
        assert!(tilde_plan.needs_off_thread());
    }

    let rel_plan = encode_image_file_plan_in_context(&mut eval, &LispString::from_utf8("icon.png"))
        .expect("relative plan with ~user search path");
    match rel_plan {
        EncodedImageFilePlan::SearchCandidates(candidates) => {
            assert!(
                candidates.len() >= 3,
                "expected data-directory and x-bitmap-file-path candidates, got {candidates:?}"
            );
            assert!(
                matches!(
                    &candidates[0],
                    EncodedImageCandidate::ExpandHome {
                        lookup: DeferredHomeLookup::NamedUser(prefix),
                        encoded_tail,
                    } if prefix == b"~nonexistent-neomacs-user"
                        && encoded_tail.as_ref().map(EncodedImagePath::as_bytes)
                            == Some(b"share/images/icon.png".as_slice())
                ),
                "unexpected data-directory candidate: {:?}",
                candidates[0]
            );
            assert!(
                matches!(
                    &candidates[1],
                    EncodedImageCandidate::ExpandHome {
                        lookup: DeferredHomeLookup::NamedUser(prefix),
                        encoded_tail,
                    } if prefix == b"~nonexistent-neomacs-user"
                        && encoded_tail.as_ref().map(EncodedImagePath::as_bytes)
                            == Some(b"bitmaps/icon.png".as_slice())
                ),
                "unexpected x-bitmap-file-path candidate: {:?}",
                candidates[1]
            );
            #[cfg(not(windows))]
            assert!(
                matches!(
                    &candidates[2],
                    EncodedImageCandidate::ExpandHome {
                        lookup: DeferredHomeLookup::CurrentAccount,
                        encoded_tail,
                    } if encoded_tail.as_ref().map(EncodedImagePath::as_bytes)
                        == Some(b"local-bitmaps/icon.png".as_slice())
                ),
                "omitted HOME ~/ candidate must use CurrentAccount fallback: {:?}",
                candidates[2]
            );
        }
        other => panic!("expected SearchCandidates, got {other:?}"),
    }

    // Raw unibyte filename joined with a multibyte ~user search directory under
    // iso-8859-1 must preserve raw bytes instead of promoting to multibyte.
    eval.set_variable("file-name-coding-system", Value::symbol("iso-8859-1"));
    let raw_rel = LispString::from_unibyte(b"caf\xc3\xa9.png".to_vec());
    let raw_plan = encode_image_file_plan_in_context(&mut eval, &raw_rel)
        .expect("relative raw unibyte plan under ~user search path");
    match raw_plan {
        EncodedImageFilePlan::SearchCandidates(candidates) => {
            assert!(
                matches!(
                    &candidates[1],
                    EncodedImageCandidate::ExpandHome {
                        lookup: DeferredHomeLookup::NamedUser(prefix),
                        encoded_tail,
                    } if prefix == b"~nonexistent-neomacs-user"
                        && encoded_tail.as_ref().map(EncodedImagePath::as_bytes)
                            == Some(b"bitmaps/caf\xc3\xa9.png".as_slice())
                ),
                "raw unibyte filename bytes must survive multibyte ~user search dir: {:?}",
                candidates[1]
            );
        }
        other => panic!("expected SearchCandidates, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn encode_image_file_plan_resolves_relative_data_directory_against_default_directory() {
    use neovm_value::value::Value;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("default-directory", Value::string("/tmp/custom-default/"));
    eval.set_variable("data-directory", Value::string("rel-data/"));
    eval.set_variable("x-bitmap-file-path", Value::NIL);

    let plan = encode_image_file_plan_in_context(&mut eval, &LispString::from_utf8("icon.png"))
        .expect("relative data-directory plan");
    match plan {
        EncodedImageFilePlan::SearchCandidates(candidates) => {
            assert_eq!(
                candidates,
                vec![EncodedImageCandidate::Direct(
                    EncodedImagePath::from_encoded_bytes(
                        b"/tmp/custom-default/rel-data/images/icon.png".to_vec()
                    )
                )]
            );
        }
        other => panic!("expected SearchCandidates, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn encode_image_file_plan_unibyte_home_matches_gnu_utf8_and_raw_byte_semantics() {
    use neovm_value::value::Value;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("file-name-coding-system", Value::symbol("iso-8859-1"));

    // Unibyte valid-UTF-8 HOME (`caf\xc3\xa9`): GNU `Fexpand_file_name` yields
    // multibyte `café`, which `ENCODE_FILE` encodes under `iso-8859-1` to `caf\xe9`.
    let utf8_home = LispString::from_unibyte(b"HOME=/tmp/caf\xc3\xa9".to_vec());
    eval.set_variable(
        "process-environment",
        Value::list(vec![Value::heap_string(utf8_home)]),
    );
    let plan = encode_image_file_plan_in_context(&mut eval, &LispString::from_utf8("~/icon.png"))
        .expect("unibyte UTF-8 HOME plan");
    assert_eq!(
        plan,
        EncodedImageFilePlan::Direct(EncodedImagePath::from_encoded_bytes(
            b"/tmp/caf\xe9/icon.png".to_vec()
        ))
    );

    // Unibyte raw non-UTF-8 HOME (`caf\xe9`): GNU keeps the expanded path
    // unibyte so raw bytes pass through `ENCODE_FILE` intact without malformed UTF-8.
    let raw_home = LispString::from_unibyte(b"HOME=/tmp/caf\xe9".to_vec());
    eval.set_variable(
        "process-environment",
        Value::list(vec![Value::heap_string(raw_home)]),
    );
    let plan = encode_image_file_plan_in_context(&mut eval, &LispString::from_utf8("~/icon.png"))
        .expect("unibyte raw HOME plan");
    assert_eq!(
        plan,
        EncodedImageFilePlan::Direct(EncodedImagePath::from_encoded_bytes(
            b"/tmp/caf\xe9/icon.png".to_vec()
        ))
    );
}
