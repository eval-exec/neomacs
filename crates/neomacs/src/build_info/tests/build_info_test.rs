#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use super::{
    BuildProfile, BuildProfileEpoch, BuildProvenance, PgoInstrumentation, SourceRevision,
    WorktreeState, usable_embedded_value,
};

#[path = "../../../build_support.rs"]
mod build_support;

#[test]
fn provenance_format_keeps_source_and_build_domains_explicit() {
    let provenance = BuildProvenance {
        source: SourceRevision::Git {
            sha: "0123456789abcdef0123456789abcdef01234567",
            commit_timestamp: Some("2026-08-28T14:31:05.000000000Z"),
            worktree: WorktreeState::Clean,
        },
        target: "aarch64-apple-darwin",
        profile: BuildProfile("release-pgo"),
        profile_epoch: BuildProfileEpoch::from_embedded(Some("2")),
        pgo_instrumentation: PgoInstrumentation::None,
        rustc: "1.96.1",
    };
    let mut output = String::new();

    provenance.write_to(&mut output);

    assert_eq!(
        output,
        "Git commit: 0123456789abcdef0123456789abcdef01234567\n\
         Source date: 2026-08-28T14:31:05.000000000Z\n\
         Build: release-pgo (profile-epoch 2) for aarch64-apple-darwin with rustc 1.96.1\n"
    );
}

#[test]
fn provenance_marks_a_revision_built_from_modified_tracked_sources() {
    let provenance = BuildProvenance {
        source: SourceRevision::Git {
            sha: "0123456789abcdef0123456789abcdef01234567",
            commit_timestamp: Some("2026-08-28T14:31:05.000000000Z"),
            worktree: WorktreeState::Dirty,
        },
        target: "x86_64-unknown-linux-gnu",
        profile: BuildProfile("dev"),
        profile_epoch: BuildProfileEpoch::from_embedded(Some("2")),
        pgo_instrumentation: PgoInstrumentation::None,
        rustc: "1.96.1",
    };
    let mut output = String::new();

    provenance.write_to(&mut output);

    assert!(output.contains("Git commit: 0123456789abcdef0123456789abcdef01234567 (dirty)\n"));
}

#[test]
fn provenance_format_names_missing_source_metadata() {
    let provenance = BuildProvenance {
        source: SourceRevision::Unknown,
        target: "x86_64-unknown-linux-gnu",
        profile: BuildProfile("profiling"),
        profile_epoch: BuildProfileEpoch::Unknown,
        pgo_instrumentation: PgoInstrumentation::None,
        rustc: "unknown",
    };
    let mut output = String::new();

    provenance.write_to(&mut output);

    assert!(output.contains("Git commit: unknown\n"));
    assert!(output.contains("Source date: unknown\n"));
    assert!(output.contains(
        "Build: profiling (profile-epoch unknown) for x86_64-unknown-linux-gnu with rustc unknown\n"
    ));
}

#[test]
fn idempotent_build_metadata_is_presented_as_unknown() {
    assert_eq!(
        usable_embedded_value(Some("VERGEN_IDEMPOTENT_OUTPUT")),
        None
    );
    assert_eq!(usable_embedded_value(Some("")), None);
    assert_eq!(usable_embedded_value(None), None);
    assert_eq!(
        usable_embedded_value(Some("release-fast")),
        Some("release-fast")
    );
}

#[test]
fn profile_epoch_preserves_explicit_contract_versions() {
    for value in ["1", "2", "3", "4294967295"] {
        let epoch = BuildProfileEpoch::from_embedded(Some(value));
        assert!(matches!(epoch, BuildProfileEpoch::Known(_)));
        assert_eq!(epoch.to_string(), value);
    }
}

#[test]
fn profile_epoch_missing_idempotent_or_invalid_metadata_is_unknown() {
    for value in [
        None,
        Some(""),
        Some("VERGEN_IDEMPOTENT_OUTPUT"),
        Some("0"),
        Some("-1"),
        Some("not-an-epoch"),
        Some("4294967296"),
    ] {
        let epoch = BuildProfileEpoch::from_embedded(value);
        assert_eq!(epoch, BuildProfileEpoch::Unknown, "{value:?}");
        assert_eq!(epoch.to_string(), "unknown");
    }
}

#[test]
fn provenance_formats_epoch_without_relabeling_the_selected_profile() {
    for profile in [
        "release",
        "release-fast",
        "release-pgo",
        "release-pgo-profiling",
        "profiling",
        "dev/test",
    ] {
        let provenance = BuildProvenance {
            source: SourceRevision::Unknown,
            target: "x86_64-unknown-linux-gnu",
            profile: BuildProfile(profile),
            profile_epoch: BuildProfileEpoch::from_embedded(Some("2")),
            pgo_instrumentation: PgoInstrumentation::None,
            rustc: "1.96.1",
        };
        let mut output = String::new();
        provenance.write_to(&mut output);
        assert!(output.contains(&format!(
            "Build: {profile} (profile-epoch 2) for x86_64-unknown-linux-gnu with rustc 1.96.1\n"
        )));
    }
}

#[test]
fn provenance_does_not_promote_missing_profile_epoch_to_current() {
    let provenance = BuildProvenance {
        source: SourceRevision::Unknown,
        target: "x86_64-unknown-linux-gnu",
        profile: BuildProfile("release"),
        profile_epoch: BuildProfileEpoch::from_embedded(None),
        pgo_instrumentation: PgoInstrumentation::None,
        rustc: "unknown",
    };
    let mut output = String::new();
    provenance.write_to(&mut output);
    assert!(output.contains(
        "Build: release (profile-epoch unknown) for x86_64-unknown-linux-gnu with rustc unknown\n"
    ));
    assert!(!output.contains("profile-epoch 2"));
}

#[test]
fn cargo_profile_name_preserves_custom_profiles_and_names_shared_builtin_classes() {
    use std::path::Path;

    let cases = [
        ("target/debug/build/neomacs-hash/out", "dev/test"),
        ("target/release/build/neomacs-hash/out", "release/bench"),
        ("target/release-pgo/build/neomacs-hash/out", "release-pgo"),
        (
            "target/pgo/run-owned/generation-target/x86_64-unknown-linux-gnu/release-pgo/build/neomacs-hash/out",
            "release-pgo",
        ),
        (
            "target/release-pgo-profiling/build/neomacs-hash/out",
            "release-pgo-profiling",
        ),
        ("target/release-fast/build/neomacs-hash/out", "release-fast"),
        ("target/profiling/build/neomacs-hash/out", "profiling"),
        // Cargo 1.100 uses <package>/<hash> beneath build/.
        (
            "target/release-fast/build/neomacs/25b308b8560e1a02/out",
            "release-fast",
        ),
        (
            "target/debug/build/neomacs/25b308b8560e1a02/out",
            "dev/test",
        ),
    ];

    for (out_dir, expected) in cases {
        let profile = build_support::CargoProfileName::from_build_inputs(Path::new(out_dir), None)
            .expect("valid Cargo OUT_DIR");
        assert_eq!(profile.as_str(), expected);
    }
    assert!(
        build_support::CargoProfileName::from_build_inputs(Path::new("target/debug/out"), None)
            .is_none()
    );
}

#[test]
fn explicit_profile_disambiguates_test_and_bench_and_must_match_the_artifact_directory() {
    use std::path::Path;

    let test = build_support::CargoProfileName::from_build_inputs(
        Path::new("target/debug/build/neomacs-hash/out"),
        Some("test"),
    )
    .expect("test uses Cargo's debug artifact directory");
    let bench = build_support::CargoProfileName::from_build_inputs(
        Path::new("target/release/build/neomacs-hash/out"),
        Some("bench"),
    )
    .expect("bench uses Cargo's release artifact directory");
    let new_layout = build_support::CargoProfileName::from_build_inputs(
        Path::new("target/release-fast/build/neomacs/25b308b8560e1a02/out"),
        Some("release-fast"),
    )
    .expect("Cargo 1.100 nested package/hash layout keeps the profile directory");
    assert_eq!(new_layout.as_str(), "release-fast");

    assert_eq!(test.as_str(), "test");
    assert_eq!(bench.as_str(), "bench");
    for name in [
        "release-pgo",
        "release-fast",
        "release-pgo-profiling",
        "profiling",
    ] {
        let directory = format!("target/{name}/build/neomacs-hash/out");
        let profile =
            build_support::CargoProfileName::from_build_inputs(Path::new(&directory), Some(name))
                .expect("custom profile identity must match its own artifact directory");
        assert_eq!(profile.as_str(), name);
    }
    assert!(
        build_support::CargoProfileName::from_build_inputs(
            Path::new("target/profiling/build/neomacs-hash/out"),
            Some("release"),
        )
        .is_none()
    );
    assert!(
        build_support::CargoProfileName::from_build_inputs(
            Path::new("target/debug/build/neomacs-hash/out"),
            Some("release"),
        )
        .is_none()
    );
}

#[test]
fn tracked_rerun_inputs_name_files_and_never_directories() {
    use std::path::PathBuf;

    let root = PathBuf::from("/checkout/neomacs");
    let paths = build_support::tracked_file_paths(
        b"Cargo.toml\0crates/neomacs/src/main.rs\0lisp/term/neo-win.el\0",
        &root,
    )
    .expect("UTF-8 Git paths");

    assert_eq!(
        paths,
        [
            root.join("Cargo.toml"),
            root.join("crates/neomacs/src/main.rs"),
            root.join("lisp/term/neo-win.el"),
        ]
    );
    // A `rerun-if-changed` on a directory hands Cargo the mtime of every entry
    // beneath it, so watching `lisp` would also watch the `.elc` files and the
    // bytecode-wave directory that fresh-build writes there after Cargo has
    // finished. Only the tracked files are inputs to `VERGEN_GIT_DIRTY`.
    assert!(!paths.contains(&root.join("lisp")));
    assert!(!paths.contains(&root.join("crates")));
    assert!(
        build_support::tracked_file_paths(b"", &root)
            .expect("empty tree")
            .is_empty()
    );
    assert!(
        build_support::tracked_file_paths(b"lisp/\xff\xfe.el\0", &root).is_err(),
        "non-UTF-8 paths are reported, not silently dropped"
    );
}

#[test]
fn commit_identity_watch_follows_the_branch_ref_or_packed_refs() {
    use std::fs;

    let dir = tempfile::tempdir().expect("temporary git directory");
    let git_dir = dir.path().join(".git");
    let heads_dir = git_dir.join("refs/heads");
    fs::create_dir_all(&heads_dir).expect("refs/heads");
    let head = git_dir.join("HEAD");
    let loose_ref = heads_dir.join("main");
    let packed_refs = git_dir.join("packed-refs");
    let reftable = git_dir.join("reftable");
    let index = git_dir.join("index");
    let on_branch = Some("refs/heads/main");
    use build_support::HeadTarget;

    // Detached HEAD holds the commit id itself: a new commit rewrites HEAD.
    assert_eq!(
        HeadTarget::resolve(
            None,
            Some(loose_ref.clone()),
            Some(packed_refs.clone()),
            Some(reftable.clone())
        ),
        HeadTarget::Detached
    );
    assert_eq!(
        build_support::git_provenance_watches(
            head.clone(),
            HeadTarget::Detached,
            Some(index.clone())
        ),
        [head.clone(), index.clone()]
    );

    // On a branch HEAD is only a pointer; the commit rewrites the loose ref.
    fs::write(&loose_ref, b"0123456789abcdef0123456789abcdef01234567\n").expect("loose ref");
    assert_eq!(
        HeadTarget::resolve(
            on_branch,
            Some(loose_ref.clone()),
            Some(packed_refs.clone()),
            Some(reftable.clone())
        ),
        HeadTarget::Loose(loose_ref.clone())
    );
    assert_eq!(
        build_support::git_provenance_watches(
            head.clone(),
            HeadTarget::Loose(loose_ref.clone()),
            None
        ),
        [head.clone(), loose_ref.clone()]
    );

    // A packed branch ref has no loose file, and the next commit creates one
    // without touching `packed-refs`: watch the directory that will hold it
    // and the packed value. The missing loose path itself must never be named,
    // because Cargo reports a missing path as changed on every invocation.
    fs::remove_file(&loose_ref).expect("unpacked");
    fs::write(
        &packed_refs,
        b"# pack-refs with: peeled fully-peeled sorted \n",
    )
    .expect("packed-refs");
    let packed = HeadTarget::Packed {
        loose_dir: Some(heads_dir.clone()),
        packed_refs: Some(packed_refs.clone()),
    };
    assert_eq!(
        HeadTarget::resolve(
            on_branch,
            Some(loose_ref.clone()),
            Some(packed_refs.clone()),
            Some(reftable.clone())
        ),
        packed
    );
    assert_eq!(
        build_support::git_provenance_watches(head.clone(), packed, None),
        [head.clone(), heads_dir.clone(), packed_refs.clone()]
    );

    // A ref stored nowhere yet (a branch born after `pack-refs`): the directory
    // is still where the next commit lands.
    fs::remove_file(&packed_refs).expect("no packed-refs");
    assert_eq!(
        HeadTarget::resolve(
            on_branch,
            Some(loose_ref.clone()),
            Some(packed_refs.clone()),
            Some(reftable.clone())
        ),
        HeadTarget::Packed {
            loose_dir: Some(heads_dir.clone()),
            packed_refs: None,
        }
    );

    // The reftable backend has no loose or packed file at all; git cannot even
    // report a path for the ref. Every ref update rewrites the tables instead.
    fs::create_dir_all(&reftable).expect("reftable directory");
    assert_eq!(
        HeadTarget::resolve(on_branch, None, None, Some(reftable.clone())),
        HeadTarget::Reftable(reftable.clone())
    );
    assert_eq!(
        build_support::git_provenance_watches(
            head.clone(),
            HeadTarget::Reftable(reftable.clone()),
            None
        ),
        [head.clone(), reftable.clone()]
    );

    // No location reported and no reftable: only what exists is watched.
    assert_eq!(
        HeadTarget::resolve(on_branch, None, Some(packed_refs.clone()), None),
        HeadTarget::Packed {
            loose_dir: None,
            packed_refs: None,
        }
    );
}

#[test]
fn packed_nested_branch_watches_the_nearest_existing_ref_directory() {
    use build_support::HeadTarget;
    use std::fs;

    let dir = tempfile::tempdir().expect("temporary git directory");
    let git_dir = dir.path().join(".git");
    let heads_dir = git_dir.join("refs/heads");
    fs::create_dir_all(&heads_dir).expect("refs/heads");
    fs::write(
        git_dir.join("packed-refs"),
        b"# pack-refs with: peeled fully-peeled sorted \n",
    )
    .expect("packed-refs");

    // git prunes the empty `refs/heads/feature` directory once its only ref is
    // packed. That directory is missing, and a missing path must never be
    // watched, so the watch moves up to the nearest ancestor that exists.
    let nested = heads_dir.join("feature/foo");
    assert_eq!(
        HeadTarget::resolve(
            Some("refs/heads/feature/foo"),
            Some(nested),
            Some(git_dir.join("packed-refs")),
            None
        ),
        HeadTarget::Packed {
            loose_dir: Some(heads_dir.clone()),
            packed_refs: Some(git_dir.join("packed-refs")),
        }
    );
}

#[test]
fn rerun_directive_refuses_paths_cargo_would_misread() {
    use std::path::Path;

    assert_eq!(
        build_support::rerun_if_changed_directive(Path::new("/repo/lisp/subr.el")).unwrap(),
        "cargo:rerun-if-changed=/repo/lisp/subr.el"
    );
    // Cargo splits directives at line breaks, so the remainder of such a path
    // would be read as another instruction. Such a path cannot be watched at
    // all, which is reported rather than silently left out of the dirty state.
    assert!(
        build_support::rerun_if_changed_directive(Path::new("/repo/a\ncargo:rustc-env=X=1"))
            .is_err()
    );
    assert!(build_support::rerun_if_changed_directive(Path::new("/repo/a\rb")).is_err());
    // Cargo trims the end of the directive (verified on 1.96.1: a watched
    // "end.txt " is watched as "end.txt", which reran the script on every
    // build while that name did not exist), so a path ending in whitespace
    // would be watched under another name.
    assert!(build_support::rerun_if_changed_directive(Path::new("/repo/lisp/end.el ")).is_err());
    // Leading and interior whitespace are not trimmed (touching " lead.txt"
    // reruns, creating "lead.txt" does not), so they name the file they spell
    // and are emitted verbatim.
    assert_eq!(
        build_support::rerun_if_changed_directive(Path::new("/repo/lisp/ lead.el")).unwrap(),
        "cargo:rerun-if-changed=/repo/lisp/ lead.el"
    );
    assert_eq!(
        build_support::rerun_if_changed_directive(Path::new("/repo/lisp/a b.el")).unwrap(),
        "cargo:rerun-if-changed=/repo/lisp/a b.el"
    );
}

#[test]
fn git_output_line_strips_only_the_terminal_line_ending() {
    use build_support::git_output_line;

    // A newline left on a `.git/HEAD` path would make the directive refuse it.
    assert_eq!(git_output_line(b"/repo/.git/HEAD\n"), Ok("/repo/.git/HEAD"));
    assert_eq!(
        git_output_line(b"/repo/.git/index\r\n"),
        Ok("/repo/.git/index")
    );
    assert_eq!(git_output_line(b"/repo/.git/HEAD"), Ok("/repo/.git/HEAD"));
    // Ref names and paths may contain other whitespace; only git's own line
    // ending is removed.
    assert_eq!(
        git_output_line(b"refs/heads/ main \n"),
        Ok("refs/heads/ main ")
    );
    assert!(
        git_output_line(b"/repo/\xff\n").is_err(),
        "non-UTF-8 is reported"
    );
}

#[test]
fn git_provenance_requires_the_worktree_to_own_neomacs() {
    use std::path::PathBuf;

    let workspace = PathBuf::from("/checkout/neomacs");
    let packaging_repository = PathBuf::from("/checkout");

    assert!(
        build_support::OwnedGitWorktree::from_canonical_roots(
            workspace.clone(),
            &packaging_repository,
            true,
        )
        .is_none()
    );
    assert!(
        build_support::OwnedGitWorktree::from_canonical_roots(
            workspace.clone(),
            &workspace,
            false,
        )
        .is_none()
    );
    let owned =
        build_support::OwnedGitWorktree::from_canonical_roots(workspace.clone(), &workspace, true)
            .expect("Neomacs-owned worktree");
    assert_eq!(owned.as_path(), workspace.as_path());
    assert_eq!(owned.into_path_buf(), workspace);
}

#[test]
fn pgo_instrumentation_is_derived_from_compiler_tokens_only() {
    use build_support::PgoInstrumentation as BuildInstrumentation;
    for flags in [
        "-Cprofile-generate=/owned/raw",
        "-C\u{1f}profile-generate=/owned/raw",
        "-Copt-level=3\u{1f}-Cprofile-generate=/owned/raw\u{1f}-Clto=fat",
        "-Cprofile-generate",
    ] {
        let value = BuildInstrumentation::from_encoded_rustflags(Some(flags));
        assert_eq!(value, BuildInstrumentation::ProfileGenerate, "{flags:?}");
        assert_eq!(value.transport_value(), "profile-generate");
    }
    for flags in [
        None,
        Some(""),
        Some("-Cprofile-use=/owned/merged.profdata"),
        Some("-Clink-arg=/owned/-Cprofile-generate/cache"),
        Some("--cfg=profile_generate"),
        Some("/owned/-Cprofile-generate"),
    ] {
        let value = BuildInstrumentation::from_encoded_rustflags(flags);
        assert_eq!(value, BuildInstrumentation::None, "{flags:?}");
        assert_eq!(value.transport_value(), "none");
    }
}

#[test]
fn pgo_instrumentation_transport_preserves_typed_variants() {
    assert_eq!(
        PgoInstrumentation::from_embedded(Some("none")),
        PgoInstrumentation::None
    );
    assert_eq!(
        PgoInstrumentation::from_embedded(Some("profile-generate")),
        PgoInstrumentation::ProfileGenerate
    );
}

#[test]
fn provenance_marks_generation_without_relabeling_profile_or_epoch() {
    for (instrumentation, marker) in [
        (PgoInstrumentation::None, ""),
        (PgoInstrumentation::ProfileGenerate, " [profile-generate]"),
    ] {
        let provenance = BuildProvenance {
            source: SourceRevision::Unknown,
            target: "x86_64-unknown-linux-gnu",
            profile: BuildProfile("release-pgo"),
            profile_epoch: BuildProfileEpoch::from_embedded(Some("2")),
            pgo_instrumentation: instrumentation,
            rustc: "1.96.1",
        };
        let mut output = String::new();
        provenance.write_to(&mut output);
        assert_eq!(
            output,
            format!(
                "Git commit: unknown\nSource date: unknown\nBuild: release-pgo (profile-epoch 2){marker} for x86_64-unknown-linux-gnu with rustc 1.96.1\n"
            )
        );
    }
}

#[test]
fn windows_manifest_declares_per_monitor_v2_dpi_awareness() {
    let manifest = include_str!("../../../neomacs.manifest");
    assert!(manifest.contains(r#"processorArchitecture="*""#));
    assert!(manifest.contains(r#"level="asInvoker""#));
    assert!(manifest.contains("{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"));
    assert!(manifest.contains(">true/pm</dpiAware>"));
    assert!(manifest.contains(">PerMonitorV2, PerMonitor</dpiAwareness>"));
}

#[test]
fn windows_manifest_link_args_embed_only_for_windows_msvc() {
    use std::path::Path;
    let path = Path::new(r"C:\repo\crates\neomacs\neomacs.manifest");
    assert_eq!(
        build_support::windows_manifest_link_args("windows", "msvc", path).unwrap(),
        vec![
            "cargo:rustc-link-arg-bin=neomacs=/MANIFEST:EMBED",
            r"cargo:rustc-link-arg-bin=neomacs=/MANIFESTINPUT:C:\repo\crates\neomacs\neomacs.manifest",
        ]
    );
    assert!(
        build_support::windows_manifest_link_args("windows", "gnu", path)
            .unwrap()
            .is_empty()
    );
    assert!(
        build_support::windows_manifest_link_args("linux", "gnu", path)
            .unwrap()
            .is_empty()
    );
    assert!(
        build_support::windows_manifest_link_args("macos", "", path)
            .unwrap()
            .is_empty()
    );
    assert!(
        build_support::windows_manifest_link_args(
            "windows",
            "msvc",
            Path::new(r"\\?\C:\repo\crates\neomacs\neomacs.manifest")
        )
        .is_err()
    );
    assert!(
        build_support::windows_manifest_link_args(
            "windows",
            "msvc",
            Path::new("C:\\repo\\a\nb.manifest")
        )
        .is_err()
    );
}

#[test]
fn windows_icon_res_encodes_canonical_ico_and_targets_both_exes() {
    use std::path::Path;

    let ico = include_bytes!("../../../../../assets/neomacs.ico");
    let res = build_support::ico_to_win32_res(ico).expect("encode canonical neomacs.ico to .res");

    // Verify 32-byte Win32 .res sentinel header at offset 0.
    assert!(res.len() > 32);
    assert_eq!(res.len() % 4, 0);
    assert_eq!(u32::from_le_bytes(res[0..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(res[4..8].try_into().unwrap()), 32);
    assert_eq!(u16::from_le_bytes(res[8..10].try_into().unwrap()), 0xFFFF);
    assert_eq!(u16::from_le_bytes(res[10..12].try_into().unwrap()), 0);

    // Walk every resource record and verify RT_ICON ordinals 1..=6 + RT_GROUP_ICON 1.
    let mut offset = 32usize;
    let mut rt_icon_ids = Vec::new();
    let mut group_icon_payloads = Vec::new();
    while offset < res.len() {
        let data_size = u32::from_le_bytes(res[offset..offset + 4].try_into().unwrap()) as usize;
        let header_size =
            u32::from_le_bytes(res[offset + 4..offset + 8].try_into().unwrap()) as usize;
        assert_eq!(header_size, 32);
        assert_eq!(
            u16::from_le_bytes(res[offset + 8..offset + 10].try_into().unwrap()),
            0xFFFF
        );
        let type_id = u16::from_le_bytes(res[offset + 10..offset + 12].try_into().unwrap());
        assert_eq!(
            u16::from_le_bytes(res[offset + 12..offset + 14].try_into().unwrap()),
            0xFFFF
        );
        let name_id = u16::from_le_bytes(res[offset + 14..offset + 16].try_into().unwrap());
        let data = &res[offset + header_size..offset + header_size + data_size];
        match type_id {
            3 => rt_icon_ids.push(name_id),
            14 => {
                assert_eq!(name_id, 1);
                group_icon_payloads.push(data.to_vec());
            }
            other => panic!("unexpected Win32 resource type {other}"),
        }
        offset += header_size + data_size;
        while offset % 4 != 0 {
            offset += 1;
        }
    }
    assert_eq!(rt_icon_ids, vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(group_icon_payloads.len(), 1);
    assert_eq!(group_icon_payloads[0].len(), 6 + 6 * 14);
    assert_eq!(
        u16::from_le_bytes(group_icon_payloads[0][4..6].try_into().unwrap()),
        6
    );

    // Reject truncated or invalid ICO bytes cleanly without panicking.
    assert!(build_support::ico_to_win32_res(&[]).is_err());
    assert!(build_support::ico_to_win32_res(&[0, 0, 2, 0, 1, 0]).is_err());

    // Link directives attach only on Windows MSVC, and include runneomacs only
    // when windows-tools is enabled.
    let res_path = Path::new(r"C:\repo\target\release\build\neomacs\out\neomacs-icon.res");
    assert_eq!(
        build_support::windows_icon_link_args("windows", "msvc", false, res_path).unwrap(),
        vec![format!(
            "cargo:rustc-link-arg-bin=neomacs={}",
            res_path.display()
        )]
    );
    assert_eq!(
        build_support::windows_icon_link_args("windows", "msvc", true, res_path).unwrap(),
        vec![
            format!("cargo:rustc-link-arg-bin=neomacs={}", res_path.display()),
            format!("cargo:rustc-link-arg-bin=runneomacs={}", res_path.display()),
        ]
    );
    assert!(
        build_support::windows_icon_link_args("windows", "gnu", true, res_path)
            .unwrap()
            .is_empty()
    );
    assert!(
        build_support::windows_icon_link_args("linux", "gnu", true, res_path)
            .unwrap()
            .is_empty()
    );
}
