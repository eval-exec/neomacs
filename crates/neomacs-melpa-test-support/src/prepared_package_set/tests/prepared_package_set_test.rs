use super::*;

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().expect("create package fixture");
    let package_dir = root.path().join("elpa/example-1.2.3");
    fs::create_dir_all(&package_dir).expect("create prepared package directory");
    fs::write(package_dir.join("example.el"), "(provide 'example)\n")
        .expect("write prepared package source");
    (root, package_dir)
}

#[test]
fn prepared_package_set_exports_one_reusable_startup_contract() {
    let (root, package_dir) = fixture();
    let dependency_dir = root.path().join("dependencies/compat-30.1.0.0");
    fs::create_dir_all(&dependency_dir).expect("create dependency directory");
    let prepared =
        PreparedPackageSet::from_package_dir(("example", "1.2.3"), "example.el", package_dir)
            .expect("describe prepared package")
            .with_prepared_dependency(("compat", "30.1.0.0"), dependency_dir)
            .expect("add exact dependency")
            .with_prelude("(setq example-test-ready t)");

    let environment = prepared.process_environment();
    assert_eq!(environment.len(), 2);
    assert_eq!(environment[0].0, "NEOMACS_PACKAGE_USER_DIR");
    assert_eq!(environment[1].0, "NEOMACS_PACKAGE_SOURCE");

    let startup = prepared.startup_elisp();
    assert!(startup.starts_with(";;; -*- lexical-binding: t; -*-"));
    assert!(startup.contains("(package-initialize)"));
    assert!(startup.contains("example-test-ready"));
    assert!(startup.contains("compat"));
    assert!(startup.contains("30.1.0.0"));
    assert!(startup.contains("NEOMACS_PACKAGE_SOURCE"));
    let defun = startup
        .find("(defun neomacs-melpa-path-inside-p ")
        .expect("startup defines the shared truename containment helper");
    let prelude = startup
        .find("(setq example-test-ready t)")
        .expect("prelude is present");
    assert!(
        defun < prelude,
        "the helper must be defined before a fixture prelude calls it"
    );
}

#[test]
fn prepared_package_set_writes_the_same_startup_contract_for_pty_launches() {
    let (root, package_dir) = fixture();
    let prepared =
        PreparedPackageSet::from_package_dir(("example", "1.2.3"), "example.el", package_dir)
            .expect("describe prepared package");

    let startup_file = prepared
        .write_startup_file(&root.path().join("launch"))
        .expect("write startup file");
    assert_eq!(
        fs::read_to_string(startup_file).expect("read startup file"),
        prepared.startup_elisp()
    );
}

/// An installed GNU ships its Lisp compressed (`pcase.el.gz`): `make install`
/// runs the sources through `GZIP_PROG`, while a build tree keeps them plain.
/// Restricting `load-suffixes` to `.el` before compression support is loaded
/// makes the first `require` of an editor library load `jka-compr.el.gz` so it
/// can decompress itself, and GNU signals `Recursive load` -- every batch in
/// the suite dies during `RestartProbe`.  The handler has to be in place first;
/// it loads through the default suffixes, from `jka-compr.elc` when installed.
#[test]
fn source_load_suffixes_preload_jka_compr_before_restricting() {
    let (root, package_dir) = fixture();
    let prepared =
        PreparedPackageSet::from_package_dir(("example", "1.2.3"), "example.el", package_dir)
            .expect("describe prepared package")
            .with_load_suffixes(LoadSuffixes::Source);
    let _keep_tempdir_alive = root;

    let startup = prepared.startup_elisp();
    let preload = startup
        .find("(require 'jka-compr)")
        .unwrap_or_else(|| panic!("the source policy must preload jka-compr:\n{startup}"));
    let restrict = startup
        .find("load-suffixes '(\".el\")")
        .unwrap_or_else(|| panic!("the source policy must restrict suffixes:\n{startup}"));
    assert!(
        preload < restrict,
        "jka-compr must be loaded before the suffixes are restricted:\n{startup}"
    );
}

#[test]
fn emacs_default_suffixes_leave_jka_compr_alone() {
    let (root, package_dir) = fixture();
    let prepared =
        PreparedPackageSet::from_package_dir(("example", "1.2.3"), "example.el", package_dir)
            .expect("describe prepared package")
            .with_load_suffixes(LoadSuffixes::EmacsDefault);
    let _keep_tempdir_alive = root;

    let startup = prepared.startup_elisp();
    assert!(!startup.contains("jka-compr"), "{startup}");
    assert!(!startup.contains("bytecomp"), "{startup}");
    assert!(!startup.contains("byte-opt"), "{startup}");
    assert!(!startup.contains("cconv"), "{startup}");
    assert!(!startup.contains("load-suffixes"), "{startup}");
}

/// By default, `LoadSuffixes::Source` leaves `bytecomp` unloaded so MELPA batch
/// cases that test unloaded `bytecomp` (`apiwrap`), `describe-function` help
/// output (`esh-help`), or source-load side effects (`helm-git-grep`) keep
/// their exact environment.  Opting in via `with_preloaded_compiled_bytecomp`
/// preloads `bytecomp`, `byte-opt`, and `cconv` before restricting
/// `load-suffixes` to `.el` so interactive TUI scenarios (such as Magit) avoid
/// load-time self-compilation in `bytecomp.el:6073-6090` and
/// `byte-opt.el:2986-3001`.
#[test]
fn source_load_suffixes_preload_byte_compiler_only_when_opted_in() {
    let (root, package_dir) = fixture();
    let default_source =
        PreparedPackageSet::from_package_dir(("example", "1.2.3"), "example.el", &package_dir)
            .expect("describe prepared package")
            .with_load_suffixes(LoadSuffixes::Source);
    let default_startup = default_source.startup_elisp();
    for feature in ["bytecomp", "byte-opt", "cconv"] {
        assert!(
            !default_startup.contains(feature),
            "default LoadSuffixes::Source must leave {feature} unloaded:\n{default_startup}"
        );
    }

    let opted_in =
        PreparedPackageSet::from_package_dir(("example", "1.2.3"), "example.el", package_dir)
            .expect("describe prepared package")
            .with_load_suffixes(LoadSuffixes::Source)
            .with_preloaded_compiled_bytecomp();
    let _keep_tempdir_alive = root;

    let startup = opted_in.startup_elisp();
    let restrict = startup
        .find("load-suffixes '(\".el\")")
        .unwrap_or_else(|| panic!("the source policy must restrict suffixes:\n{startup}"));
    for feature in ["bytecomp", "byte-opt", "cconv"] {
        let needle = format!("(require '{feature})");
        let preload = startup
            .find(&needle)
            .unwrap_or_else(|| panic!("opted-in source policy must preload {feature}:\n{startup}"));
        assert!(
            preload < restrict,
            "{feature} must be preloaded before suffixes are restricted:\n{startup}"
        );
    }
}

/// Verify against the attested GNU 31.1 oracle that `LoadSuffixes::Source`
/// with `with_preloaded_compiled_bytecomp` loads the editor's own `bytecomp` /
/// `byte-opt` / `cconv` from `.elc` (not `.el`), avoiding load-time
/// self-compilation in `bytecomp.el:6073-6090` and `byte-opt.el:2986-3001`,
/// while still loading the prepared MELPA package itself from `.el` source.
#[cfg(unix)]
#[test]
fn source_startup_uses_compiled_byte_compiler_without_self_compilation() {
    let (root, package_dir) = fixture();
    let prepared =
        PreparedPackageSet::from_package_dir(("example", "1.2.3"), "example.el", package_dir)
            .expect("describe prepared package")
            .with_load_suffixes(LoadSuffixes::Source)
            .with_preloaded_compiled_bytecomp();
    let startup = prepared
        .write_startup_file(&root.path().join("launch"))
        .expect("write startup file");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle().executable_path();
    let home = root.path().join("home");
    let tmp = root.path().join("tmp");
    let runtime = root.path().join("runtime");
    for directory in [&home, &tmp, &runtime] {
        fs::create_dir_all(directory).expect("create canonical oracle roots");
    }

    let environment = neomacs_test_env::CanonicalEnvironment::package(
        &home,
        &tmp,
        neomacs_test_env::PackagePaths {
            scratch_root: root.path().to_path_buf(),
            workspace_root: neomacs_infra::workspace_root(),
            runtime_dir: runtime,
            melpa_cache_root: root.path().to_path_buf(),
        },
    )
    .expect("canonical package environment for the oracle probe");
    let mut command = environment.command(&oracle);
    command
        .arg("--batch")
        .arg("--quick")
        .arg("--load")
        .arg(&startup)
        .arg("--eval")
        .arg(
            r#"(progn
                 (byte-compile (lambda (x) (+ x 1)))
                 (princ (format "bc=%s\nbo=%s\ncc=%s\nsuffixes=%S\n"
                                (symbol-file 'byte-compile-form)
                                (symbol-file 'byte-optimize-lapcode)
                                (symbol-file 'cconv-closure-convert)
                                load-suffixes)))"#,
        );
    for (name, value) in prepared.process_environment() {
        command.env(name, value);
    }
    let output = command.output().expect("run the GNU oracle");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "GNU failed: {output:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    for prefix in ["bc=", "bo=", "cc="] {
        let line = stdout
            .lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} line in stdout:\n{stdout}"));
        assert!(
            line.ends_with(".elc"),
            "expected precompiled .elc for {prefix}, got `{line}` (uncompiled .el triggers \
             load-time self-compilation in bytecomp.el/byte-opt.el)"
        );
    }
    assert!(
        stdout.contains("suffixes=(\".el\")"),
        "MELPA package loads must remain restricted to .el source:\n{stdout}"
    );
}

/// A compressed GNU install turns the source policy into a decompression
/// exercise: `make install` gzips Lisp, `load-suffixes` is narrowed to
/// `.el`, and jka-compr's verbose messages paint the echo area.  The
/// helm-gitignore TUI capture saw exactly `[uncompressing
/// rfc6068.el.gz...done]` spliced into Helm's `pattern:` line (P2
/// baseline), so the source-parity startup must silence that install-only
/// chatter.  The shadow `.el.gz` makes the condition observable
/// regardless of how the attested oracle was installed.
#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn source_startup_silences_jka_compr_messages_for_compressed_libraries() {
    use std::process::Command;

    let (root, package_dir) = fixture();
    let shadow = root.path().join("shadow");
    fs::create_dir_all(&shadow).expect("create shadow load-path");
    let plain = shadow.join("rfc6068.el");
    fs::write(&plain, "(provide 'rfc6068)\n").expect("write shadow source");
    let gzip = Command::new("gzip")
        .arg("-c")
        .arg(&plain)
        .output()
        .expect("run gzip");
    assert!(gzip.status.success(), "gzip failed: {gzip:?}");
    fs::write(shadow.join("rfc6068.el.gz"), &gzip.stdout).expect("write compressed shadow");
    fs::remove_file(&plain).expect("remove the plain shadow so load picks the compressed one");

    let prepared =
        PreparedPackageSet::from_package_dir(("example", "1.2.3"), "example.el", package_dir)
            .expect("describe prepared package")
            .with_load_suffixes(LoadSuffixes::Source)
            .with_prelude(&format!(
                "(add-to-list 'load-path {})",
                elisp_string(&shadow.to_string_lossy())
            ));
    let startup = prepared
        .write_startup_file(&root.path().join("launch"))
        .expect("write startup file");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle().executable_path();
    let home = root.path().join("home");
    let tmp = root.path().join("tmp");
    let runtime = root.path().join("runtime");
    for directory in [&home, &tmp, &runtime] {
        fs::create_dir_all(directory).expect("create canonical oracle roots");
    }

    // The oracle is an editor: spawn it through the one canonical package
    // environment instead of hand-applying HOME/TMPDIR/TZ to a raw Command
    // (the spawn-architecture tripwire requires this builder).
    let environment = neomacs_test_env::CanonicalEnvironment::package(
        &home,
        &tmp,
        neomacs_test_env::PackagePaths {
            scratch_root: root.path().to_path_buf(),
            workspace_root: neomacs_infra::workspace_root(),
            runtime_dir: runtime,
            melpa_cache_root: root.path().to_path_buf(),
        },
    )
    .expect("canonical package environment for the oracle probe");
    let mut command = environment.command(&oracle);
    command
        .arg("--batch")
        .arg("--quick")
        .arg("--load")
        .arg(&startup)
        .arg("--eval")
        .arg(r#"(progn (require 'rfc6068) (princ "NEOMACS-JKA-OK"))"#);
    for (name, value) in prepared.process_environment() {
        command.env(name, value);
    }
    let output = command.output().expect("run the GNU oracle");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "GNU failed: {output:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("NEOMACS-JKA-OK"),
        "the shadow library did not load:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let combined = format!("{stdout}{stderr}");
    assert!(
        !combined.contains("uncompressing"),
        "the source-parity startup must silence jka-compr's verbose decompression \
         messages, which otherwise paint the echo area:\n{combined}"
    );
}
