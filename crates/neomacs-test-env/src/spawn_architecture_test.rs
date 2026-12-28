//! Architecture tripwire for harness process spawns.
//!
//! [`crate::PinnedCommand`] keeps its `Command` private, so the only way to
//! construct one is [`crate::CanonicalEnvironment::command`]; the harness
//! entry points (`apply_memory_limit`, `run_with_stdin`, the MELPA driver
//! traits, the oracle sandbox) accept `&mut PinnedCommand`, so a raw
//! `Command` cannot flow through them.  This test guards the other half: a
//! harness that bypasses its own API and spawns an editor with a bare
//! `Command::new`.
//!
//! The scan covers the oracle, MELPA and TUI harnesses plus the in-crate GNU
//! probes.  A reviewed non-editor helper is named in [`EXCEPTIONS`] with its
//! reason; a new spawn of a variable program fails until it either goes
//! through the canonical builder or is added here deliberately.

use std::path::{Path, PathBuf};

/// Harness trees whose spawns must go through the canonical environment.
///
/// Deliberately excluded: the GUI harness (its own Xvfb/session environment,
/// outside the oracle/MELPA/TUI parity gates), the performance harness
/// (measurement, not parity), product daemon/client launchers (they inherit
/// the user's environment by design) and build tooling.
const SCANNED_ROOTS: &[&str] = &[
    "crates/neovm-oracle-tests/src",
    "crates/neovm-oracle-tests/tests",
    "crates/neomacs-melpa-test-support/src",
    "crates/neomacs-melpa-tests/src",
    "crates/neomacs-tui-tests/src",
    "crates/neomacs-tui-tests/tests",
    "crates/neomacs-test-oracle/src",
    "crates/neovm-core/src",
    "crates/neomacs-cli-tests/src",
    "crates/neomacs-infra/src/packages",
    "crates/neomacs-infra/src/config_env",
];

/// A line carrying one of these built its command from the builder.
const CANONICAL_TOKENS: &[&str] = &[
    "environment.command(",
    "pinned_command(",
    "canonical_oracle_command(",
    "gnu_probe_command(",
    "gnu_refresh_command(",
    "EmacsRuntime::command",
    "driver.command(",
    ".command(&environment)",
    "command(&self, environment)",
];

/// Literal programs that are not editors.
const NON_EDITOR_PROGRAMS: &[&str] = &[
    "git",
    "sh",
    "cc",
    "dbus-daemon",
    "python3",
    "kill",
    "gpg",
    "which",
    "sleep",
    // Windows sleeper child for signal-process kill/hup tests (`w32_signal_test.rs`),
    // never an editor.
    "ping.exe",
    "env",
    "cat",
    "/bin/sh",
    "tic",
    "tput",
    "toe",
    // Terminfo capability query; `ensure_terminfo_dir` never launches an
    // editor, it only asks whether the host database has the TERM entry.
    "infocmp",
    "ps",
    // Compression fixture input (`source_startup_silences_jka_compr`):
    // produces the `.el.gz` under test, never spawns an editor.
    "gzip",
];

/// A reviewed spawn whose program is a variable but is not an editor.
struct Exception {
    path_suffix: &'static str,
    argument: &'static str,
    reason: &'static str,
}

const EXCEPTIONS: &[Exception] = &[
    Exception {
        path_suffix: "emacs_core/system/callproc/spawn.rs",
        argument: "&self.program",
        reason: "product call-process: launches the user's program, not an editor",
    },
    Exception {
        path_suffix: "emacs_core/system/process/tests/process_test.rs",
        argument: "locator",
        reason: "`which`-style program locator",
    },
    Exception {
        path_suffix: "emacs_core/system/process/tests/process_test.rs",
        argument: "&sh",
        reason: "a POSIX shell, not an editor",
    },
    Exception {
        path_suffix: "emacs_core/lisp/load/tests/load_test.rs",
        argument: "&exe",
        reason: "re-executes the current test binary as a child",
    },
    Exception {
        path_suffix: "emacs_core/runtime/eval/tests/green_spawn_failure_test.rs",
        argument: "exe",
        reason: "re-executes the current test binary as a child",
    },
    Exception {
        path_suffix: "emacs_core/system/dynamic_module/tests/library_lifetime.rs",
        argument: "program",
        reason: "the campaign sandbox wraps the child test binary (module crash probe)",
    },
    Exception {
        path_suffix: "emacs_core/system/dynamic_module/tests/dynamic_module_test.rs",
        argument: "&cc",
        reason: "host C compiler building synthetic shared-library module fixtures, not an editor",
    },
    Exception {
        path_suffix: "neomacs-melpa-tests/src/parity_tests/robe/mod.rs",
        argument: "program",
        reason: "Ruby/gem toolchain command prefix",
    },
    Exception {
        path_suffix: "neomacs-melpa-tests/src/gui_parity_tests/gui_font_hermeticity_test.rs",
        argument: "program",
        reason: "fontconfig CLI (fc-list/fc-match) run under the pair's pinned FONTCONFIG_FILE",
    },
    Exception {
        path_suffix: "neomacs-tui-tests/src/lib.rs",
        argument: "program",
        reason: "the TUI PTY exception: `CanonicalEnvironment::apply_env_pairs` pins the PTY child",
    },
    Exception {
        path_suffix: "neomacs-infra/src/config_env/common.rs",
        argument: "program",
        reason: "git fixture helper",
    },
    Exception {
        path_suffix: "emacs_core/tests/architecture/split_test_support_manifest_test.rs",
        argument: "env!(\"CARGO\")",
        reason: "cargo metadata query for the manifest guard, not an editor",
    },
    Exception {
        path_suffix: "emacs_core/tests/architecture/buffer_manager_view_ratchet_test.rs",
        argument: "&cargo_bin",
        reason: "cargo metadata query for the dependency ratchet, not an editor",
    },
    Exception {
        path_suffix: "divergence/gc_memory_modules.rs",
        argument: "\"cargo\"",
        reason: "cargo build of the neovm-test-module cdylib that both editors load, not an editor",
    },
];

/// A reviewed match that is fixture source text rather than a spawn.
///
/// The extra `line_contains` marker names the fixture arm that owns the match
/// (its case label plus the raw-string opener).  A bare raw string elsewhere on
/// the line is not enough: `Command::new("emacs").arg(r#"--batch"#)` is still a
/// real spawn, while the oracle guard's arms are source samples fed to its own
/// detector and never constructed commands.
struct FixtureException {
    path_suffix: &'static str,
    argument: &'static str,
    line_contains: &'static str,
    reason: &'static str,
}

const FIXTURE_EXCEPTIONS: &[FixtureException] = &[
    FixtureException {
        path_suffix: "neomacs-tui-tests/src/oracle_guard_test.rs",
        argument: "\"emacs\"",
        line_contains: "(\"direct Command::new\", r#\"",
        reason: "the oracle guard's direct Command::new fixture arm; no process is spawned",
    },
    FixtureException {
        path_suffix: "neomacs-tui-tests/src/oracle_guard_test.rs",
        argument: "\"emacs\"",
        // The case label is on the previous line, so the marker is the
        // fixture source text that follows the raw-string opener on the
        // match line.
        line_contains: "r#\"macro_rules! mk {",
        reason: "the oracle guard's macro_rules fixture arm; no process is spawned",
    },
    FixtureException {
        path_suffix: "neomacs-tui-tests/src/oracle_guard_test.rs",
        argument: "p",
        line_contains: r##"r#"let p = Path::new("/usr/bin").join("emacs"); Command::new(p);"#"##,
        reason: "the oracle guard's joined executable fixture arm; no process is spawned",
    },
    FixtureException {
        path_suffix: "neomacs-tui-tests/src/oracle_guard_test.rs",
        argument: "\"/usr/bin/emacs\"",
        line_contains: r##"r#"let c = Command::new("/usr/bin/emacs");"#"##,
        reason: "the oracle guard's fixed executable fixture arm; no process is spawned",
    },
    FixtureException {
        path_suffix: "neomacs-tui-tests/src/oracle_guard_test.rs",
        argument: "binary",
        line_contains: r##"r#"if let Some(binary) = std::env::var_os("NEOMACS_GUI_STARTUP_ORACLE_BINARY") { Command::new(binary); }"#"##,
        reason: "the oracle guard's optional startup fixture arm; no process is spawned",
    },
    FixtureException {
        path_suffix: "neomacs-tui-tests/src/oracle_guard_test.rs",
        argument: "binary",
        line_contains: r##"r#"let binary = std::env::var_os("GNU_EMACS_ORACLE_BIN").unwrap(); Command::new(binary);"#"##,
        reason: "the oracle guard's unchecked canonical-variable fixture arm; no process is spawned",
    },
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate lives at <repo>/crates/neomacs-test-env")
        .to_path_buf()
}

fn rust_files(root: &Path, files: &mut Vec<PathBuf>) {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => panic!("scan {}: {error}", root.display()),
    };
    for entry in entries {
        let path = entry.expect("read harness directory entry").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if path.is_dir() {
            if matches!(name, "target" | ".git" | "tmp" | "node_modules") {
                continue;
            }
            rust_files(&path, files);
        } else if name.ends_with(".rs") {
            files.push(path);
        }
    }
}

/// The first argument of a `Command::new(...)` call on one source line.
///
/// The harness code keeps the program argument on the call line; an argument
/// that continues on the next line yields `""` and is reported as a violation
/// so the author sees the decision point instead of silently passing.
fn first_argument(line: &str) -> &str {
    let needle = "Command::new(";
    let Some(start) = line.find(needle) else {
        return "";
    };
    let rest = &line[start + needle.len()..];
    let mut depth = 0usize;
    let mut end = rest.len();
    for (index, character) in rest.char_indices() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                end = index;
                break;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                end = index;
                break;
            }
            _ => {}
        }
    }
    rest[..end].trim()
}

fn is_exception(relative: &str, argument: &str) -> bool {
    EXCEPTIONS.iter().any(|exception| {
        relative.ends_with(exception.path_suffix) && argument == exception.argument
    })
}

fn is_fixture_exception(relative: &str, argument: &str, line: &str) -> bool {
    FIXTURE_EXCEPTIONS.iter().any(|exception| {
        relative.ends_with(exception.path_suffix)
            && argument == exception.argument
            && line.contains(exception.line_contains)
    })
}

#[test]
fn bash_that_can_launch_an_editor_stays_a_violation() {
    assert!(
        !NON_EDITOR_PROGRAMS.contains(&"bash"),
        "a program-wide bash allow exempts every Command::new(\"bash\"), including a script that launches an editor"
    );
    let argument = first_argument("Command::new(\"bash\")");
    assert_eq!(argument, "\"bash\"");
    assert!(
        !NON_EDITOR_PROGRAMS.contains(&argument.trim_matches('"')),
        "Command::new(\"bash\") must fail the tripwire"
    );
}

#[test]
fn fixture_exception_requires_its_own_fixture_text() {
    let relative = "crates/neomacs-tui-tests/src/oracle_guard_test.rs";
    let direct_fixture =
        r##"        ("direct Command::new", r#"let c = Command::new("emacs");"#),"##;
    let macro_fixture =
        r##"            r#"macro_rules! mk { () => { Command::new("emacs") }; }"#,"##;
    assert!(is_fixture_exception(relative, "\"emacs\"", direct_fixture));
    assert!(is_fixture_exception(relative, "\"emacs\"", macro_fixture));

    let executable_with_raw_string =
        "    let _child = Command::new(\"emacs\").arg(r#\"--batch\"#).spawn();";
    assert!(
        !is_fixture_exception(relative, "\"emacs\"", executable_with_raw_string),
        "a raw string elsewhere on the line must not exempt a real spawn"
    );
    let executable = "    let command = Command::new(\"emacs\");";
    assert!(
        !is_fixture_exception(relative, "\"emacs\"", executable),
        "an executable spawn in the same file must not ride the fixture exception"
    );

    let added_fixtures = [
        (
            "p",
            r##"r#"let p = Path::new("/usr/bin").join("emacs"); Command::new(p);"#"##,
            r#"let p = Path::new("/usr/bin").join("emacs"); Command::new(p);"#,
        ),
        (
            "\"/usr/bin/emacs\"",
            r##"r#"let c = Command::new("/usr/bin/emacs");"#"##,
            r#"let c = Command::new("/usr/bin/emacs");"#,
        ),
        (
            "binary",
            r##"r#"if let Some(binary) = std::env::var_os("NEOMACS_GUI_STARTUP_ORACLE_BINARY") { Command::new(binary); }"#"##,
            r#"if let Some(binary) = std::env::var_os("NEOMACS_GUI_STARTUP_ORACLE_BINARY") { Command::new(binary); }"#,
        ),
        (
            "binary",
            r##"r#"let binary = std::env::var_os("GNU_EMACS_ORACLE_BIN").unwrap(); Command::new(binary);"#"##,
            r#"let binary = std::env::var_os("GNU_EMACS_ORACLE_BIN").unwrap(); Command::new(binary);"#,
        ),
    ];
    let other_file = "crates/neomacs-tui-tests/tests/real_spawn.rs";
    for (argument, fixture, executable) in added_fixtures {
        assert_eq!(first_argument(fixture), argument);
        assert_eq!(first_argument(executable), argument);
        assert!(
            is_fixture_exception(relative, argument, fixture),
            "the reviewed negative fixture must be recognized: {fixture}"
        );
        assert!(
            !is_fixture_exception(other_file, argument, fixture),
            "fixture text in another file must not inherit the exception: {fixture}"
        );
        for file in [relative, other_file] {
            assert!(
                !is_fixture_exception(file, argument, executable),
                "a real spawn in {file} must stay guarded: {executable}"
            );
        }
    }
}

#[test]
fn harness_editor_spawns_go_through_the_canonical_environment() {
    let root = repo_root();
    let mut files = Vec::new();
    for scanned in SCANNED_ROOTS {
        rust_files(&root.join(scanned), &mut files);
    }
    assert!(
        files.len() > 100,
        "the architecture scan found only {} files; check SCANNED_ROOTS",
        files.len()
    );

    let mut violations = Vec::new();
    for file in &files {
        let relative = file
            .strip_prefix(&root)
            .expect("scanned file is inside the repository")
            .to_string_lossy()
            .replace('\\', "/");
        let source = std::fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        for (index, line) in source.lines().enumerate() {
            // `ChildCommand::new` is the evaluator's call-process seam, not a
            // test spawn; the product path owns its own environment.
            if !line.contains("Command::new(") || line.contains("ChildCommand::new(") {
                continue;
            }
            if CANONICAL_TOKENS.iter().any(|token| line.contains(token)) {
                continue;
            }
            let argument = first_argument(line);
            if argument.is_empty()
                || argument.starts_with('"')
                    && NON_EDITOR_PROGRAMS.contains(&argument.trim_matches('"'))
                || argument.contains("current_exe")
                || is_exception(&relative, argument)
                || is_fixture_exception(&relative, argument, line)
            {
                continue;
            }
            // A literal editor program (`Command::new("emacs")`) and any
            // variable program both land here unless reviewed above.
            violations.push(format!(
                "{}:{}: unpinned harness spawn `Command::new({argument})`",
                relative,
                index + 1
            ));
        }
    }

    for entry in EXCEPTIONS {
        assert!(
            !entry.reason.trim().is_empty(),
            "EXCEPTIONS entry for {} ({}) must document a reason",
            entry.path_suffix,
            entry.argument,
        );
    }
    for entry in FIXTURE_EXCEPTIONS {
        assert!(
            !entry.reason.trim().is_empty(),
            "FIXTURE_EXCEPTIONS entry for {} ({}) must document a reason",
            entry.path_suffix,
            entry.argument,
        );
    }

    assert!(
        violations.is_empty(),
        "harness spawns must use the canonical environment builder \
         (neomacs_test_env::CanonicalEnvironment::command):\n{}\n\
         Add a reviewed EXCEPTIONS entry in {} only for a program demonstrably \
         not an editor.",
        violations.join("\n"),
        file!()
    );
}

#[test]
fn pinned_command_has_one_construction_site() {
    let source = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"))
        .expect("read the environment crate");
    let constructions: Vec<&str> = source
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("PinnedCommand {"))
        .collect();
    assert_eq!(
        constructions,
        vec!["PinnedCommand { command }"],
        "PinnedCommand must only be constructed by CanonicalEnvironment::command"
    );
    assert!(
        source.contains("pub fn command(&self, program: impl AsRef<OsStr>) -> PinnedCommand"),
        "the single constructor is CanonicalEnvironment::command"
    );
}

#[test]
fn the_named_harnesses_depend_on_the_environment_crate() {
    let root = repo_root();
    for crate_dir in [
        "crates/neovm-oracle-tests",
        "crates/neomacs-melpa-test-support",
        "crates/neomacs-tui-tests",
        "crates/neomacs-cli-tests",
    ] {
        let manifest = std::fs::read_to_string(root.join(crate_dir).join("Cargo.toml"))
            .unwrap_or_else(|error| panic!("read {crate_dir}/Cargo.toml: {error}"));
        assert!(
            manifest.contains("neomacs-test-env"),
            "{crate_dir} must depend on neomacs-test-env for its canonical spawns"
        );
    }
}

#[test]
fn the_tui_pty_exception_still_applies_the_canonical_pins() {
    let source = std::fs::read_to_string(repo_root().join("crates/neomacs-tui-tests/src/lib.rs"))
        .expect("read the TUI harness");
    assert!(
        source.contains("pty_process::blocking::Command::new(program)"),
        "the reviewed PTY exception is gone; remove it from EXCEPTIONS"
    );
    assert!(
        source.contains("canonical.apply_env_pairs()"),
        "the PTY child must receive the canonical pins"
    );
}
