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

    let tmp = tempdir().unwrap();
    let dir_str = tmp.path().to_str().expect("UTF-8 tempdir");
    let latin1_file = tmp.path().join(OsStr::from_bytes(b"caf\xe9.png"));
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

    let tmp = tempdir().unwrap();
    let dir_str = tmp.path().to_str().expect("UTF-8 tempdir");

    // 1. Dynamic x-bitmap-file-path directory with Latin-1 byte.
    let x_dir = tmp.path().join(OsStr::from_bytes(b"xdir\xe9"));
    fs::create_dir(&x_dir).unwrap();
    let x_file = x_dir.join(OsStr::from_bytes(b"rel\xe9.png"));
    fs::write(&x_file, b"\x89PNG").unwrap();

    // 2. Dynamic data-directory/images with Latin-1 byte.
    let data_dir = tmp.path().join(OsStr::from_bytes(b"data\xe9"));
    let data_images = data_dir.join("images");
    fs::create_dir_all(&data_images).unwrap();
    let data_file = data_images.join(OsStr::from_bytes(b"splash\xe9.png"));
    fs::write(&data_file, b"\x89PNG").unwrap();

    // 3. Dynamic HOME in process-environment with Latin-1 byte.
    let home_dir = tmp.path().join(OsStr::from_bytes(b"home\xe9"));
    fs::create_dir(&home_dir).unwrap();
    let home_file = home_dir.join(OsStr::from_bytes(b"pic\xe9.png"));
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
