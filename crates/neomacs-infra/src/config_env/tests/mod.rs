//! Synthetic-fixture tests for the seal/inventory contract: the
//! materialization tail exercised on a hand-built root, no bootstrap
//! needed.
//!
//! The point these tests pin: a sealed fixture must carry its own content
//! inventory, and verification must compare the tree *against that stored
//! record* — not against an inventory rebuilt from the tree itself, which
//! is clean by construction and detects nothing.

use super::common;
use std::fs;
use std::path::Path;

/// Give one file its write bits back, the way a misbehaving tool would
/// before mutating a sealed fixture.
#[cfg(unix)]
fn unseal_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::symlink_metadata(path).expect("stat tamper target");
    let mut permissions = meta.permissions();
    permissions.set_mode(meta.permissions().mode() | 0o600);
    fs::set_permissions(path, permissions).expect("unseal tamper target");
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn sealed_inventory_detects_post_seal_mutation() {
    let owner = tempfile::tempdir().expect("fixture root");
    let root = owner.path();
    fs::create_dir(root.join("home")).expect("home dir");
    fs::write(root.join("home/init.el"), ";; synthetic fixture\n").expect("write fixture file");
    fs::write(root.join("tree.txt"), "alpha\n").expect("write fixture file");

    common::manifest_and_seal(root, "synthetic", "test source").expect("seal synthetic fixture");

    // The seal must have recorded the content inventory the fixture is
    // verified against; a fixture without one is a fixture nobody can
    // prove byte-identity for.
    let clean = common::verify_sealed_fixture(root).expect("verify freshly sealed fixture");
    assert!(clean.is_clean(), "fresh seal must verify clean: {clean:?}");

    // The inventory itself is recorded and parseable.
    let inventory = common::load_sealed_inventory(root).expect("load stored INVENTORY");
    assert!(
        inventory
            .entries
            .iter()
            .any(|entry| entry.path == "home/init.el"),
        "the inventory must cover the fixture's files"
    );

    // The class of accident the inventory exists to catch.
    let target = root.join("tree.txt");
    unseal_file(&target);
    fs::write(&target, "tampered\n").expect("tamper with a sealed file");

    let drift = common::verify_sealed_fixture(root).expect("verify mutated fixture");
    assert_eq!(
        drift.modified,
        vec!["tree.txt".to_owned()],
        "post-seal mutation must be reported, {drift:?}"
    );
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn package_identity_records_the_elpa_layout() {
    let owner = tempfile::tempdir().expect("fixture root");
    let root = owner.path();
    let elpa = root.join("package-state/elpa/31.1/develop");
    fs::create_dir_all(&elpa).expect("elpa dir");
    for (name, file) in [
        ("ace-link-20241101.1344", "ace-link.el"),
        ("dash-20260728.103800", "dash.el"),
        ("compat-30.0.0.1", "compat.el"),
    ] {
        let dir = elpa.join(
            ::neomacs_test_env::RelativeTestPath::new(name).expect("relative test fixture path"),
        );
        fs::create_dir(&dir).expect("package dir");
        fs::write(
            dir.join(
                ::neomacs_test_env::RelativeTestPath::new(file)
                    .expect("relative test fixture path"),
            ),
            format!(";; {name}\n"),
        )
        .expect("package file");
    }

    let identity = super::package_state::PackageStateIdentity::from_fixture(root)
        .expect("read package identity");
    let super::package_state::PackageStateIdentity::Elpa {
        emacs_version,
        packages,
    } = &identity
    else {
        panic!("elpa layout must read as the Elpa variant");
    };
    assert_eq!(emacs_version, "31.1");
    assert_eq!(
        packages
            .iter()
            .map(|p| (p.name.as_str(), p.version.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("ace-link", "20241101.1344"),
            ("compat", "30.0.0.1"),
            ("dash", "20260728.103800"),
        ],
        "packages must be sorted by name"
    );

    // The record round-trips, and adding one package changes its digest --
    // that is the whole identity property the pin ceremony relies on.
    let record = identity.to_record();
    let parsed =
        super::package_state::PackageStateIdentity::parse_record(&record).expect("parse record");
    assert_eq!(parsed.to_record(), record);
    let original_digest = super::package_state::digest(&record);

    fs::create_dir(elpa.join("newly-installed-20260924.1000")).expect("add package");
    let changed = super::package_state::PackageStateIdentity::from_fixture(root)
        .expect("read changed identity");
    assert_ne!(
        original_digest,
        super::package_state::digest(&changed.to_record()),
        "an added package must change the identity digest"
    );
}

/// Initialize a synthetic straight repo checkout with one commit, the way
/// the bootstrap leaves recipe repos: a real git tree at a pinned commit.
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn git_repo(path: &Path, file: &'static str) {
    use std::process::Command;
    fs::create_dir_all(path).expect("repo dir");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .env("GIT_AUTHOR_NAME", "infra test")
            .env("GIT_AUTHOR_EMAIL", "test@neomacs.invalid")
            .env("GIT_COMMITTER_NAME", "infra test")
            .env("GIT_COMMITTER_EMAIL", "test@neomacs.invalid")
            .env("GIT_AUTHOR_DATE", "2005-04-02T22:17:00Z")
            .env("GIT_COMMITTER_DATE", "2005-04-02T22:17:00Z")
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {args:?} in {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&["init", "--quiet"]);
    let file_path = path
        .join(::neomacs_test_env::RelativeTestPath::new(file).expect("relative test fixture path"));
    if let Some(parent) = file_path.parent() {
        fs::create_dir_all(parent).expect("repo file parent dir");
    }
    fs::write(&file_path, ";; synthetic package\n").expect("write repo file");
    git(&["add", file]);
    git(&["commit", "--quiet", "-m", "synthetic package"]);
}

#[cfg(unix)]
fn link_built_straight_package(straight: &Path, pkg: &str, repo: &str, file: &str) {
    let build_pkg = straight
        .join("build-31.1")
        .join(::neomacs_test_env::RelativeTestPath::new(pkg).expect("relative test fixture path"));
    fs::create_dir_all(&build_pkg).expect("build package dir");
    common::symlink(
        Path::new(&format!("../../repos/{repo}/{file}")),
        &build_pkg.join(file),
    )
    .expect("symlink built package file");
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn package_identity_records_the_straight_layout() {
    let owner = tempfile::tempdir().expect("fixture root");
    let root = owner.path();
    let straight = root.join("tree/.local/straight");
    let repos_dir = straight.join("repos");
    git_repo(&repos_dir.join("compat"), "compat.el");
    git_repo(&repos_dir.join("dash.el"), "dash.el");
    link_built_straight_package(&straight, "compat", "compat", "compat.el");
    link_built_straight_package(&straight, "dash", "dash.el", "dash.el");
    // The build cache exists in real fixtures but is host-local output:
    // it must not anchor the identity.
    fs::write(
        straight.join("build-31.1-cache.el"),
        ";; straight build cache\n",
    )
    .expect("build cache");

    let identity = super::package_state::PackageStateIdentity::from_fixture(root)
        .expect("read package identity");
    let super::package_state::PackageStateIdentity::Straight { repos } = &identity else {
        panic!("straight layout must read as the Straight variant");
    };
    assert_eq!(
        repos
            .iter()
            .map(|repo| repo.name.as_str())
            .collect::<Vec<_>>(),
        vec!["compat", "dash.el"],
        "repos must be sorted by name"
    );
    for repo in repos {
        let head = std::process::Command::new("git")
            .arg("-C")
            .arg(repos_dir.join(&repo.name))
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("spawn git");
        assert_eq!(
            repo.commit,
            String::from_utf8_lossy(&head.stdout).trim(),
            "the identity must record the repo's checked-out commit"
        );
    }

    // The record round-trips.
    let record = identity.to_record();
    let parsed =
        super::package_state::PackageStateIdentity::parse_record(&record).expect("parse record");
    assert_eq!(parsed.to_record(), record);

    // Host-local output keeps the identity: a rewritten build cache (new
    // bytes, new mtime) and rewritten repo worktree files change nothing.
    fs::write(
        straight.join("build-31.1-cache.el"),
        ";; a different cache the next materialization wrote\n",
    )
    .expect("rewrite build cache");
    fs::write(repos_dir.join("compat/compat.el"), ";; rewritten\n").expect("rewrite repo file");
    let unchanged = super::package_state::PackageStateIdentity::from_fixture(root)
        .expect("read unchanged identity");
    assert_eq!(
        identity.to_record(),
        unchanged.to_record(),
        "build-cache and worktree bytes must not enter the identity"
    );

    // A second fixture at a different path with the same repos has the
    // same identity: nothing host- or path-specific is hashed.
    let other = tempfile::tempdir().expect("second fixture root");
    let other_straight = other.path().join("tree/.local/straight");
    let other_repos = other_straight.join("repos");
    git_repo(&other_repos.join("compat"), "compat.el");
    git_repo(&other_repos.join("dash.el"), "dash.el");
    link_built_straight_package(&other_straight, "compat", "compat", "compat.el");
    link_built_straight_package(&other_straight, "dash", "dash.el", "dash.el");
    let twin = super::package_state::PackageStateIdentity::from_fixture(other.path())
        .expect("read twin identity");
    assert_eq!(
        identity.to_record(),
        twin.to_record(),
        "two materializations of the same repos must agree"
    );

    // A different HEAD in one repo changes the identity.
    let moved = std::process::Command::new("git")
        .arg("-C")
        .arg(repos_dir.join("dash.el"))
        .args(["commit", "--quiet", "--allow-empty", "-m", "upstream moved"])
        .env("GIT_AUTHOR_NAME", "infra test")
        .env("GIT_AUTHOR_EMAIL", "test@neomacs.invalid")
        .env("GIT_COMMITTER_NAME", "infra test")
        .env("GIT_COMMITTER_EMAIL", "test@neomacs.invalid")
        .env("GIT_AUTHOR_DATE", "2005-04-02T22:18:00Z")
        .env("GIT_COMMITTER_DATE", "2005-04-02T22:18:00Z")
        .output()
        .expect("spawn git");
    assert!(
        moved.status.success(),
        "advance dash.el HEAD: {}",
        String::from_utf8_lossy(&moved.stderr)
    );
    let changed = super::package_state::PackageStateIdentity::from_fixture(root)
        .expect("read changed identity");
    assert_ne!(
        identity.to_record(),
        changed.to_record(),
        "a moved upstream commit must change the identity record"
    );
}

#[cfg(unix)]
#[test]
fn straight_recipe_repo_head_movement_does_not_change_package_identity() {
    let owner = tempfile::tempdir().expect("fixture root");
    let root = owner.path();
    let straight = root.join("tree/.local/straight");
    let repos_dir = straight.join("repos");
    git_repo(&repos_dir.join("compat"), "compat.el");
    git_repo(&repos_dir.join("dash.el"), "dash.el");
    // Recipe-catalog repo (`:build nil` in Doom): present in `straight/repos/`,
    // never built into `straight/build-<ver>/`.
    git_repo(&repos_dir.join("melpa"), "recipes/compat");

    let build_dir = straight.join("build-31.1");
    fs::create_dir_all(build_dir.join("compat")).expect("compat build dir");
    fs::create_dir_all(build_dir.join("dash")).expect("dash build dir");
    common::symlink(
        Path::new("../../repos/compat/compat.el"),
        &build_dir.join("compat/compat.el"),
    )
    .expect("symlink compat");
    common::symlink(
        Path::new("../../repos/dash.el/dash.el"),
        &build_dir.join("dash/dash.el"),
    )
    .expect("symlink dash");

    let before = super::package_state::PackageStateIdentity::from_fixture(root)
        .expect("read built straight package identity");
    let super::package_state::PackageStateIdentity::Straight { repos } = &before else {
        panic!("straight layout must read as Straight");
    };
    assert_eq!(
        repos.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        vec!["compat", "dash.el"],
        "recipe-catalog repo `melpa` must be excluded from built package identity"
    );

    // Advance `melpa` HEAD (simulating upstream MELPA recipe commits):
    // must NOT change the sealed package identity.
    let moved = std::process::Command::new("git")
        .arg("-C")
        .arg(repos_dir.join("melpa"))
        .args([
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "new MELPA recipe",
        ])
        .env("GIT_AUTHOR_NAME", "infra test")
        .env("GIT_AUTHOR_EMAIL", "test@neomacs.invalid")
        .env("GIT_COMMITTER_NAME", "infra test")
        .env("GIT_COMMITTER_EMAIL", "test@neomacs.invalid")
        .env("GIT_AUTHOR_DATE", "2026-12-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-12-01T00:00:00Z")
        .output()
        .expect("spawn git");
    assert!(moved.status.success());

    let after = super::package_state::PackageStateIdentity::from_fixture(root)
        .expect("re-read built straight package identity");
    assert_eq!(
        before.to_record(),
        after.to_record(),
        "recipe-catalog repo HEAD movement must not drift the package identity"
    );
}

#[test]
fn straight_records_from_retired_schemas_fail_closed() {
    // Both schema = 1 (host-local build-cache digest) and schema = 2 (all
    // straight/repos/* including :build nil recipe catalogs) are retired;
    // parsing must refuse both and name schema = 3 and re-materialization.
    let schema1 = "schema = 1\nlayout = straight\nbuild_cache = 684009cd\nrepos = 1\ncompat\n";
    let err1 = super::package_state::PackageStateIdentity::parse_record(schema1)
        .expect_err("schema-1 straight record must fail closed");
    assert!(
        err1.contains("schema = 3") && err1.contains("re-materialize"),
        "schema-1 error must name schema = 3 and re-materialize: {err1}"
    );

    let schema2 = "schema = 2\nlayout = straight\nrepos = 1\ncompat 0123456789abcdef0123456789abcdef01234567\n";
    let err2 = super::package_state::PackageStateIdentity::parse_record(schema2)
        .expect_err("schema-2 straight record must fail closed");
    assert!(
        err2.contains("schema = 3") && err2.contains("re-materialize"),
        "schema-2 error must name schema = 3 and re-materialize: {err2}"
    );
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn straight_missing_build_dir_or_unlinked_package_fails_closed() {
    // Missing build-<ver> dir fails closed.
    let owner = tempfile::tempdir().expect("fixture root");
    let straight = owner.path().join("tree/.local/straight");
    git_repo(&straight.join("repos/compat"), "compat.el");
    let err = super::package_state::PackageStateIdentity::from_fixture(owner.path())
        .expect_err("missing build-* dir must fail closed");
    assert!(
        err.contains("expected exactly one straight build-<version> directory"),
        "unexpected error: {err}"
    );

    // Built package dir with no symlinks into repos/ fails closed.
    let empty_pkg = straight.join("build-31.1/compat");
    fs::create_dir_all(&empty_pkg).expect("empty build pkg dir");
    fs::write(empty_pkg.join("compat.elc"), ";; compiled only\n").expect("write elc");
    let err = super::package_state::PackageStateIdentity::from_fixture(owner.path())
        .expect_err("built package dir without repo symlinks must fail closed");
    assert!(
        err.contains("contains no symlinks into"),
        "unexpected error: {err}"
    );
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn spec_straight_pins_round_trip_and_lockfile_format() {
    let owner = tempfile::tempdir().expect("spec dir");
    let spec_dir = owner.path();
    let dash_sha = "d746dd9edcb67a108818beb0cdc78dc1cb466832";
    let compat_sha = "b5b48183689b536f72b1214106afeabc465da9d4";
    fs::write(
        spec_dir.join("synthetic-spec.toml"),
        format!(
            "repo = \"https://example.invalid/fixture\"\n\
             revision = \"a1b2c3d4e5f6\"\n\
             packages = \"linux-digest\"\n\
             \n\
             [straight_pins]\n\
             \"compat\" = \"{compat_sha}\"\n\
             \"dash.el\" = \"{dash_sha}\"\n"
        ),
    )
    .expect("write spec");

    let spec = super::common::Spec::load_from(spec_dir, "synthetic").expect("load spec");
    assert_eq!(spec.packages_for("linux"), Some("linux-digest"));
    assert_eq!(
        spec.straight_pins.get("compat").map(String::as_str),
        Some(compat_sha)
    );
    assert_eq!(
        spec.straight_pins.get("dash.el").map(String::as_str),
        Some(dash_sha)
    );

    // Adding a macOS pin keeps [straight_pins] intact and puts packages_macos
    // in the top-level section before [straight_pins].
    super::common::Spec::pin_packages_for_host(
        spec_dir,
        "synthetic",
        "macos-digest",
        "2026-12-03 macOS pin",
        "macos",
    )
    .expect("pin macOS");
    let reloaded = super::common::Spec::load_from(spec_dir, "synthetic").expect("reload spec");
    assert_eq!(reloaded.packages_for("linux"), Some("linux-digest"));
    assert_eq!(reloaded.packages_for("macos"), Some("macos-digest"));
    assert_eq!(reloaded.straight_pins, spec.straight_pins);

    // Updating [straight_pins] preserves the host pins and log comments.
    super::common::Spec::pin_straight_repos(
        spec_dir,
        "synthetic",
        &[super::package_state::RepoRevision {
            name: "dash.el".to_owned(),
            commit: dash_sha.to_owned(),
        }],
    )
    .expect("pin straight repos");
    let updated = super::common::Spec::load_from(spec_dir, "synthetic").expect("reload updated");
    assert_eq!(updated.packages_for("macos"), Some("macos-digest"));
    assert_eq!(updated.straight_pins.len(), 1);
    assert_eq!(
        updated.straight_pins.get("dash.el").map(String::as_str),
        Some(dash_sha)
    );
    let raw = fs::read_to_string(spec_dir.join("synthetic-spec.toml")).expect("read raw");
    assert!(
        raw.contains("2026-12-03 macOS pin"),
        "log note preserved: {raw}"
    );

    let lockfile = super::package_state::format_straight_lockfile(&spec.straight_pins);
    assert!(lockfile.contains(&format!("(\"compat\" . \"{compat_sha}\")")));
    assert!(lockfile.contains(&format!("(\"dash.el\" . \"{dash_sha}\")")));
    assert!(lockfile.ends_with(")\n:beta\n"));
}

#[test]
fn check_package_pin_reports_exact_repo_diff_and_observed_record() {
    let mut expected = std::collections::BTreeMap::new();
    expected.insert(
        "compat".to_owned(),
        "b5b48183689b536f72b1214106afeabc465da9d4".to_owned(),
    );
    expected.insert(
        "dash.el".to_owned(),
        "d746dd9edcb67a108818beb0cdc78dc1cb466832".to_owned(),
    );
    expected.insert(
        "removed-pkg".to_owned(),
        "1111111111111111111111111111111111111111".to_owned(),
    );
    let observed = super::package_state::PackageStateIdentity::Straight {
        repos: vec![
            super::package_state::RepoRevision {
                name: "added-pkg".to_owned(),
                commit: "2222222222222222222222222222222222222222".to_owned(),
            },
            super::package_state::RepoRevision {
                name: "compat".to_owned(),
                commit: "b5b48183689b536f72b1214106afeabc465da9d4".to_owned(),
            },
            super::package_state::RepoRevision {
                name: "dash.el".to_owned(),
                commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            },
        ],
    };
    let error = super::common::check_package_pin_with_expected(
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
        "doom",
        &observed,
        Some(&expected),
    )
    .expect_err("mismatch must fail");
    assert!(
        error.contains("changed: dash.el pinned=d746dd9edcb67a108818beb0cdc78dc1cb466832 observed=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        "must report changed repo: {error}"
    );
    assert!(
        error.contains("removed: removed-pkg pinned=1111111111111111111111111111111111111111"),
        "must report removed repo: {error}"
    );
    assert!(
        error.contains("added:   added-pkg observed=2222222222222222222222222222222222222222"),
        "must report added repo: {error}"
    );
    assert!(
        error.contains("observed PACKAGES:\nschema = 3\nlayout = straight\nrepos = 3\n"),
        "must include full observed PACKAGES record: {error}"
    );
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn spec_platform_pins_are_independent() {
    let owner = tempfile::tempdir().expect("spec dir");
    let spec_dir = owner.path();
    fs::write(
        spec_dir.join("synthetic-spec.toml"),
        "repo = \"https://example.invalid/fixture\"\n\
         revision = \"a1b2c3d4e5f6\"\n\
         packages = \"linux-digest\"\n\
         packages_macos = \"macos-digest\"\n",
    )
    .expect("write spec");
    let spec = super::common::Spec::load_from(spec_dir, "synthetic").expect("load spec");
    assert_eq!(spec.packages_for("linux"), Some("linux-digest"));
    assert_eq!(spec.packages_for("macos"), Some("macos-digest"));
    assert_eq!(
        spec.packages_for("windows"),
        None,
        "a host without a pin is unpinned, not bound to another host's set"
    );
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn repinning_linux_updates_the_key_packages_for_selects() {
    let owner = tempfile::tempdir().expect("spec dir");
    let spec_dir = owner.path();
    fs::write(
        spec_dir.join("synthetic-spec.toml"),
        "repo = \"https://example.invalid/fixture\"\n\
         revision = \"a1b2c3d4e5f6\"\n\
         packages = \"legacy-digest\"\n\
         packages_linux = \"linux-digest\"\n",
    )
    .expect("write spec");
    let spec = super::common::Spec::load_from(spec_dir, "synthetic").expect("load spec");
    assert_eq!(
        spec.packages_for("linux"),
        Some("linux-digest"),
        "an explicit packages_linux line wins over the legacy packages line"
    );

    super::common::Spec::pin_packages_for_host(
        spec_dir,
        "synthetic",
        "new-digest",
        "re-pin",
        "linux",
    )
    .expect("re-pin");
    let text = fs::read_to_string(spec_dir.join("synthetic-spec.toml")).expect("read spec");
    assert!(
        text.contains("packages_linux = \"new-digest\""),
        "a Linux re-pin must rewrite the line lookup selects: {text}"
    );
    assert!(
        text.contains("packages = \"legacy-digest\""),
        "the legacy line is not the selected Linux pin here: {text}"
    );
    let repinned = super::common::Spec::load_from(spec_dir, "synthetic").expect("reload spec");
    assert_eq!(repinned.packages_for("linux"), Some("new-digest"));
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn spec_pin_binds_the_recorded_package_identity() {
    let owner = tempfile::tempdir().expect("spec dir");
    let spec_dir = owner.path();
    fs::write(
        spec_dir.join("synthetic-spec.toml"),
        "repo = \"https://example.invalid/fixture\"\n\
         revision = \"a1b2c3d4e5f6\"\n",
    )
    .expect("write spec");

    // Unpinned: reading the pin answers None, not an error.
    let spec = super::common::Spec::load_from(spec_dir, "synthetic").expect("load unpinned spec");
    assert!(
        spec.host_packages().is_none(),
        "no pin recorded for this host yet: {spec:?}"
    );

    // The identity under test: whatever a fixture's PACKAGES record says.
    let identity = super::package_state::PackageStateIdentity::parse_record(
        "schema = 3\nlayout = straight\nrepos = 0\n",
    )
    .expect("synthetic record");
    let fixture_digest = super::package_state::digest(&identity.to_record());

    // Unpinned: the check passes for any identity -- nothing has committed
    // to a package set yet; `infra status` surfaces the unpinned state.
    assert!(
        super::common::check_package_pin(spec.host_packages(), "synthetic", &identity).is_ok(),
        "an unpinned spec does not refuse any identity"
    );

    // The pin ceremony records the digest and logs the re-baseline.
    super::common::Spec::pin_packages(
        spec_dir,
        "synthetic",
        &fixture_digest,
        "2026-09-24 synthetic fixture materialized; package identity recorded",
    )
    .expect("pin packages");
    let pinned = super::common::Spec::load_from(spec_dir, "synthetic").expect("load pinned");
    assert_eq!(
        pinned.host_packages(),
        Some(fixture_digest.as_str()),
        "{pinned:?}"
    );
    assert!(
        super::common::check_package_pin(pinned.host_packages(), "synthetic", &identity).is_ok()
    );

    // A changed fixture identity must fail the check with the fix named.
    let changed = super::package_state::PackageStateIdentity::parse_record(
        "schema = 3\nlayout = straight\nrepos = 1\ncompat 0123456789abcdef0123456789abcdef01234567\n",
    )
    .expect("changed synthetic record");
    let error = super::common::check_package_pin(pinned.host_packages(), "synthetic", &changed)
        .expect_err("diverging identity must fail");
    assert!(
        error.contains("pin-packages synthetic"),
        "the failure must name the re-pin ceremony: {error}"
    );

    // Re-pinning updates the value and appends to the log, never silently.
    super::common::Spec::pin_packages(
        spec_dir,
        "synthetic",
        &super::package_state::digest(&changed.to_record()),
        "2026-09-24 re-pin after deliberate re-materialization",
    )
    .expect("re-pin");
    let repinned = super::common::Spec::load_from(spec_dir, "synthetic").expect("re-pinned");
    assert!(
        super::common::check_package_pin(repinned.host_packages(), "synthetic", &changed).is_ok(),
        "the re-pinned spec must accept the new identity"
    );
    assert!(
        super::common::check_package_pin(repinned.host_packages(), "synthetic", &identity).is_err(),
        "the re-pinned spec must refuse the old identity"
    );
    let spec_text =
        fs::read_to_string(spec_dir.join("synthetic-spec.toml")).expect("read spec after re-pin");
    assert!(
        spec_text.contains("2026-09-24 re-pin after deliberate re-materialization"),
        "the re-baseline must be logged in the spec: {spec_text}"
    );
}
