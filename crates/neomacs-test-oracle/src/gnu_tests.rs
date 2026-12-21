#![expect(
    clippy::disallowed_methods,
    reason = "test-support harness stimulus: fixtures, logs, and scratch trees this test-only crate creates; not a published artifact."
)]
use super::*;
use std::process::{Command, Output};

struct TestDirectory(neomacs_test_env::TestScratchDir);

impl TestDirectory {
    fn new() -> Self {
        Self(neomacs_test_env::TestScratchDir::new("oracle-resolver").unwrap())
    }
}

#[test]
fn resolver_child() {
    let Some(request) = std::env::var_os("NEOMACS_ORACLE_RESOLVER_CHILD") else {
        return;
    };
    if request == "fixture" {
        let result = GnuOracle::try_resolve_with_checker(FIXTURE_CHECKER);
        print_resolution(result.as_ref().map(Some).map_err(String::as_str));
        return;
    }
    let result = if request == "mode" {
        try_gnu_oracle_for_mode(OracleMode::from_env().unwrap())
    } else {
        try_gnu_oracle().map(Some)
    };
    print_resolution(result);
}

fn print_resolution(result: Result<Option<&GnuOracle>, &str>) {
    match result {
        Ok(Some(oracle)) => println!("ORACLE-ACCEPTED {}", oracle.executable().display()),
        Ok(None) => println!("ORACLE-SNAPSHOT"),
        Err(message) => println!("ORACLE-REFUSED {message}"),
    }
}

const FIXTURE_CHECKER: &str = "printf '%s\\n' \"$@\" > \"$NEOMACS_ORACLE_CHECK_ARGS\"\nprintf '%s\\n' 'oracle profile: test-recipe' 'oracle features: TEST'\nexit \"${NEOMACS_ORACLE_CHECK_STATUS:-0}\"\n";

fn run_child(configure: impl FnOnce(&mut Command)) -> Output {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "gnu::tests::resolver_child", "--nocapture"])
        .env("NEOMACS_ORACLE_RESOLVER_CHILD", "strict")
        .env_remove(ENV_OVERRIDE)
        .env_remove("NEOMACS_PARITY_REFERENCE")
        .env_remove("NEOMACS_PARITY_REFERENCE_FILE");
    configure(&mut command);
    command.output().unwrap()
}

/// A version/dump-compatible editor on PATH used to be silently accepted.
/// Exercise the public resolver in a fresh process, including its cache,
/// inside an isolated workspace with no `tmp/gnu-emacs-oracle` build.
#[cfg(unix)]
#[test]
fn path_is_never_searched_even_when_path_has_a_pinned_editor() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TestDirectory::new();
    std::fs::write(
        directory.0.join("parity-reference.toml"),
        std::fs::read(manifest_path()).unwrap(),
    )
    .unwrap();
    let program = directory.0.join("emacs");
    std::fs::write(&program, "#!/bin/sh\nprintf 31.1\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut dump = b"DUMPEDGNUEMACS\0\0".to_vec();
    dump.extend_from_slice(&[0; 32]);
    std::fs::write(directory.0.join("emacs.pdmp"), dump).unwrap();
    for mode in ["verify", "live", "snapshot"] {
        let output = run_child(|command| {
            command
                .env(
                    "NEOMACS_PARITY_REFERENCE_FILE",
                    directory.0.join("parity-reference.toml"),
                )
                .env("PATH", &directory.0)
                .env("NEOVM_ORACLE_MODE", mode);
        });
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{output:?}");
        assert!(
            stdout.contains("ORACLE-REFUSED") && stdout.contains(ENV_OVERRIDE),
            "{mode}: PATH must never be searched when the workspace default oracle is absent: {stdout}"
        );
    }
}

#[test]
fn oracle_opt_out_cannot_construct_a_checked_oracle() {
    let output = run_child(|command| {
        command
            .env(ENV_OVERRIDE, "/missing/gnu-oracle/bin/emacs")
            .env("NEOMACS_PARITY_REFERENCE", "none");
    });
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout.contains("ORACLE-REFUSED") && stdout.contains("NEOMACS_PARITY_REFERENCE"),
        "an unattested opt-out must not construct a checked GNU oracle: {stdout}"
    );
}

#[test]
fn snapshot_mode_needs_no_executable_or_manifest() {
    let output = run_child(|command| {
        command
            .env("NEOMACS_ORACLE_RESOLVER_CHILD", "mode")
            .env("NEOVM_ORACLE_MODE", "snapshot")
            .env(ENV_OVERRIDE, "/missing/gnu-oracle/bin/emacs")
            .env(
                "NEOMACS_PARITY_REFERENCE_FILE",
                "/missing/parity-reference.toml",
            )
            .env("NEOMACS_PARITY_REFERENCE", "none")
            .env("PATH", "/missing");
    });
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout.contains("ORACLE-SNAPSHOT"), "{stdout}");
}

#[test]
fn every_mode_that_executes_gnu_refuses_when_override_and_default_are_missing() {
    let directory = TestDirectory::new();
    std::fs::write(
        directory.0.join("parity-reference.toml"),
        std::fs::read(manifest_path()).unwrap(),
    )
    .unwrap();
    for mode in ["verify", "live", "refresh"] {
        let output = run_child(|command| {
            command
                .env("NEOMACS_ORACLE_RESOLVER_CHILD", "mode")
                .env(
                    "NEOMACS_PARITY_REFERENCE_FILE",
                    directory.0.join("parity-reference.toml"),
                )
                .env("NEOVM_ORACLE_MODE", mode);
        });
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{output:?}");
        assert!(stdout.contains("ORACLE-REFUSED"), "{mode}: {stdout}");
        assert!(stdout.contains(ENV_OVERRIDE), "{mode}: {stdout}");
    }
}

#[test]
fn empty_and_missing_filesystem_paths_are_refused() {
    let directory = TestDirectory::new();
    std::fs::write(
        directory.0.join("parity-reference.toml"),
        std::fs::read(manifest_path()).unwrap(),
    )
    .unwrap();
    for path in ["", "/missing/gnu-oracle/bin/emacs"] {
        let output = run_child(|command| {
            command
                .env(
                    "NEOMACS_PARITY_REFERENCE_FILE",
                    directory.0.join("parity-reference.toml"),
                )
                .env(ENV_OVERRIDE, path);
        });
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{output:?}");
        assert!(stdout.contains("ORACLE-REFUSED"), "{path:?}: {stdout}");
        assert!(stdout.contains(ENV_OVERRIDE), "{path:?}: {stdout}");
    }
}

#[test]
fn oracle_mode_aliases_preserve_existing_batch_modes() {
    for alias in ["snapshot", "snap", "expected", "SNAPSHOT"] {
        assert_eq!(OracleMode::parse(alias), Ok(OracleMode::Snapshot));
    }
    for alias in ["refresh", "bless", "update"] {
        assert_eq!(OracleMode::parse(alias), Ok(OracleMode::Refresh));
    }
    assert_eq!(OracleMode::parse("verify"), Ok(OracleMode::Verify));
    assert_eq!(OracleMode::parse("live"), Ok(OracleMode::Live));
    assert!(OracleMode::parse("verfiy").unwrap_err().contains("verfiy"));
}

#[test]
fn canonical_doc_slot_is_accepted_and_other_shapes_are_refused() {
    let program = Path::new("/opt/oracle/bin/emacs");
    assert_eq!(
        check_doc_identity(program, "31.1", "31.1 lazy-doc-ref"),
        Ok(())
    );
    for probe in [
        "31.1 inline-docstring",
        "30.2 lazy-doc-ref",
        "31.1 lazy-doc-ref-other",
        "31.1 non-bytecode",
        "31.1 short-bytecode",
        "31.1 unknown-doc-slot",
    ] {
        let error = check_doc_identity(program, "31.1", probe).unwrap_err();
        assert!(error.contains("/opt/oracle/bin/emacs"), "{error}");
        assert!(error.contains("files.elc"), "{error}");
        assert!(error.contains(BUILD_SCRIPT), "{error}");
    }
}

#[cfg(unix)]
struct ProbeFixture {
    directory: TestDirectory,
    program: PathBuf,
    check_args: PathBuf,
}

#[cfg(unix)]
impl ProbeFixture {
    fn new(doc_slot: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let directory = TestDirectory::new();
        let program = directory.0.join("oracle/bin/emacs");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nif [ \"$4\" = '(princ emacs-version)' ]; then printf 31.1; else printf '%s' '31.1 {doc_slot}'; fi\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut dump = b"DUMPEDGNUEMACS\0\0".to_vec();
        dump.extend_from_slice(&[1; 32]);
        std::fs::write(program.with_extension("pdmp"), dump).unwrap();
        let scripts = directory.0.join("scripts/ci");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(
            scripts.join("check-gnu-oracle.sh"),
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$NEOMACS_ORACLE_CHECK_ARGS\"\nprintf '%s\\n' 'oracle profile: test-recipe' 'oracle features: TEST'\nexit \"${NEOMACS_ORACLE_CHECK_STATUS:-0}\"\n",
        )
        .unwrap();
        std::fs::write(
            directory.0.join("parity-reference.toml"),
            std::fs::read(manifest_path()).unwrap(),
        )
        .unwrap();
        let check_args = directory.0.join("check-args.txt");
        Self {
            directory,
            program,
            check_args,
        }
    }

    fn run_with_injected_checker(&self, configure: impl FnOnce(&mut Command)) -> Output {
        self.run_production(|command| {
            command.env("NEOMACS_ORACLE_RESOLVER_CHILD", "fixture");
            configure(command);
        })
    }

    fn run_production(&self, configure: impl FnOnce(&mut Command)) -> Output {
        run_child(|command| {
            command
                .env(ENV_OVERRIDE, &self.program)
                .env(
                    "NEOMACS_PARITY_REFERENCE_FILE",
                    self.directory.0.join("parity-reference.toml"),
                )
                .env("NEOMACS_ORACLE_CHECK_ARGS", &self.check_args)
                .env("NEOMACS_ORACLE_CHECK_STATUS", "0");
            configure(command);
        })
    }
}

#[cfg(unix)]
#[test]
fn resolver_defaults_to_workspace_tmp_gnu_emacs_oracle_when_env_unset() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TestDirectory::new();
    let program = directory.0.join("tmp/gnu-emacs-oracle/bin/emacs");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::write(
        &program,
        "#!/bin/sh\nif [ \"$4\" = '(princ emacs-version)' ]; then printf 31.1; else printf '%s' '31.1 lazy-doc-ref'; fi\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut dump = b"DUMPEDGNUEMACS\0\0".to_vec();
    dump.extend_from_slice(&[1; 32]);
    std::fs::write(program.with_extension("pdmp"), dump).unwrap();
    std::fs::write(
        directory.0.join("parity-reference.toml"),
        std::fs::read(manifest_path()).unwrap(),
    )
    .unwrap();
    let check_args = directory.0.join("check-args.txt");
    let output = run_child(|command| {
        command
            .env("NEOMACS_ORACLE_RESOLVER_CHILD", "fixture")
            .env(
                "NEOMACS_PARITY_REFERENCE_FILE",
                directory.0.join("parity-reference.toml"),
            )
            .env("NEOMACS_ORACLE_CHECK_ARGS", &check_args)
            .env("NEOMACS_ORACLE_CHECK_STATUS", "0");
    });
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout.contains("ORACLE-ACCEPTED"), "{stdout}");
    let args = std::fs::read_to_string(&check_args).unwrap();
    assert_eq!(args.lines().next(), program.to_str());
}

#[cfg(unix)]
#[test]
fn resolver_checks_recipe_manifest_commit_and_doc_tree_without_historical_hashes() {
    let fixture = ProbeFixture::new("lazy-doc-ref");
    let output = fixture.run_with_injected_checker(|_| {});
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout.contains("ORACLE-ACCEPTED"), "{stdout}");
    let pin = load_manifest().unwrap();
    let args = std::fs::read_to_string(&fixture.check_args).unwrap();
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        vec![
            fixture.program.to_str().unwrap(),
            pin.emacs_version.as_str(),
            fixture
                .directory
                .0
                .join("oracle/share/gnu-emacs-oracle/build-manifest")
                .to_str()
                .unwrap(),
            pin.mirror_commit.as_str(),
        ]
    );
}

#[cfg(unix)]
#[test]
fn recipe_or_doc_tree_refusal_cannot_become_a_successful_oracle() {
    let fixture = ProbeFixture::new("inline-docstring");
    let output = fixture.run_with_injected_checker(|_| {});
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout.contains("ORACLE-REFUSED") && stdout.contains("inline-docstring"),
        "{stdout}"
    );

    let fixture = ProbeFixture::new("lazy-doc-ref");
    let output = fixture.run_with_injected_checker(|command| {
        command.env("NEOMACS_ORACLE_CHECK_STATUS", "1");
    });
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout.contains("ORACLE-REFUSED") && stdout.contains(CHECK_SCRIPT),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn manifest_override_cannot_replace_the_recipe_checker() {
    let fixture = ProbeFixture::new("lazy-doc-ref");
    let output = fixture.run_production(|_| {});
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout.contains("ORACLE-REFUSED"),
        "an overridden data manifest must not select adjacent executable checker code: {stdout}"
    );
    assert!(
        !fixture.check_args.exists(),
        "the planted checker beside the overridden manifest must never run"
    );
}

#[test]
fn checker_path_arguments_use_the_spelling_msys_bash_reads() {
    // `canonicalize` on Windows returns verbatim paths, and an MSYS `bash`
    // strips backslashes from its native command line.
    assert_eq!(
        msys_path_spelling(r"\\?\C:\Users\x\tmp\gnu-emacs-oracle\bin\emacs.exe"),
        "C:/Users/x/tmp/gnu-emacs-oracle/bin/emacs.exe"
    );
    assert_eq!(
        msys_path_spelling(r"\\?\UNC\server\share\oracle\bin\emacs.exe"),
        "//server/share/oracle/bin/emacs.exe"
    );
    assert_eq!(
        msys_path_spelling(r"C:\oracle\emacs.exe"),
        "C:/oracle/emacs.exe"
    );
    assert_eq!(
        msys_path_spelling("/opt/oracle/bin/emacs"),
        "/opt/oracle/bin/emacs"
    );
}
