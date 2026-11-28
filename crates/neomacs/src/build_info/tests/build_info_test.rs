use super::{BuildProfile, BuildProvenance, SourceRevision, WorktreeState, usable_embedded_value};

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
        rustc: "1.96.1",
    };
    let mut output = String::new();

    provenance.write_to(&mut output);

    assert_eq!(
        output,
        "Git commit: 0123456789abcdef0123456789abcdef01234567\n\
         Source date: 2026-08-28T14:31:05.000000000Z\n\
         Build: release-pgo for aarch64-apple-darwin with rustc 1.96.1\n"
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
        rustc: "unknown",
    };
    let mut output = String::new();

    provenance.write_to(&mut output);

    assert!(output.contains("Git commit: unknown\n"));
    assert!(output.contains("Source date: unknown\n"));
    assert!(output.contains("Build: profiling for x86_64-unknown-linux-gnu with rustc unknown\n"));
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
        usable_embedded_value(Some("release-pgo-gen")),
        Some("release-pgo-gen")
    );
}

#[test]
fn cargo_profile_name_preserves_custom_profiles_and_names_shared_builtin_classes() {
    use std::path::Path;

    let cases = [
        ("target/debug/build/neomacs-hash/out", "dev/test"),
        ("target/release/build/neomacs-hash/out", "release/bench"),
        ("target/release-pgo/build/neomacs-hash/out", "release-pgo"),
        (
            "target/release-pgo-profiling/build/neomacs-hash/out",
            "release-pgo-profiling",
        ),
        (
            "target/release-pgo-gen/build/neomacs-hash/out",
            "release-pgo-gen",
        ),
        ("target/profiling/build/neomacs-hash/out", "profiling"),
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

    assert_eq!(test.as_str(), "test");
    assert_eq!(bench.as_str(), "bench");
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
    fs::create_dir_all(git_dir.join("refs/heads")).expect("refs/heads");
    let head = git_dir.join("HEAD");
    let loose_ref = git_dir.join("refs/heads/main");
    let packed_refs = git_dir.join("packed-refs");
    let index = git_dir.join("index");
    let on_branch = Some("refs/heads/main");

    // Detached HEAD holds the commit id itself: a new commit rewrites HEAD.
    assert_eq!(
        build_support::HeadTarget::resolve(None, loose_ref.clone(), Some(packed_refs.clone())),
        build_support::HeadTarget::Detached
    );
    assert_eq!(
        build_support::git_provenance_watches(
            head.clone(),
            build_support::HeadTarget::Detached,
            Some(index.clone())
        ),
        [head.clone(), index.clone()]
    );

    // On a branch HEAD is only a pointer; the commit rewrites the ref file.
    fs::write(&loose_ref, b"0123456789abcdef0123456789abcdef01234567\n").expect("loose ref");
    let target =
        build_support::HeadTarget::resolve(on_branch, loose_ref.clone(), Some(packed_refs.clone()));
    assert_eq!(
        target,
        build_support::HeadTarget::LooseRef(loose_ref.clone())
    );
    assert_eq!(
        build_support::git_provenance_watches(head.clone(), target, None),
        [head.clone(), loose_ref.clone()]
    );

    // A packed branch ref has no loose file; `packed-refs` carries the commit.
    fs::remove_file(&loose_ref).expect("unpacked");
    fs::write(
        &packed_refs,
        b"# pack-refs with: peeled fully-peeled sorted \n",
    )
    .expect("packed-refs");
    let target =
        build_support::HeadTarget::resolve(on_branch, loose_ref.clone(), Some(packed_refs.clone()));
    assert_eq!(
        target,
        build_support::HeadTarget::PackedRef(packed_refs.clone())
    );
    assert_eq!(
        build_support::git_provenance_watches(head.clone(), target, None),
        [head.clone(), packed_refs.clone()]
    );

    // A ref stored nowhere yet: watch where the next commit will create it,
    // since Cargo treats a watched path appearing as a change.
    fs::remove_file(&packed_refs).expect("no packed-refs");
    assert_eq!(
        build_support::HeadTarget::resolve(on_branch, loose_ref.clone(), Some(packed_refs.clone())),
        build_support::HeadTarget::LooseRef(loose_ref)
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
