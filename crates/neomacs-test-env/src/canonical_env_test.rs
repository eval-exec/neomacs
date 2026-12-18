use std::path::{Component, Path, PathBuf};

use super::*;

/// Absolute root of this host: `/` on Unix, the drive prefix of `temp_dir`
/// (`C:\`, or a UNC share) on Windows. Fixture paths are built from this root
/// so `Path::is_absolute` holds on every host. A hardcoded `/tmp/...` is not
/// absolute on Windows.
fn platform_absolute_root() -> PathBuf {
    fn prefix_of(path: &Path) -> PathBuf {
        let mut root = PathBuf::new();
        for component in path.components() {
            match component {
                Component::Prefix(_) | Component::RootDir => root.push(component),
                _ => break,
            }
        }
        root
    }
    let from_temp = prefix_of(&std::env::temp_dir());
    if from_temp.is_absolute() {
        return from_temp;
    }
    if let Ok(cwd) = std::env::current_dir() {
        let from_cwd = prefix_of(&cwd);
        if from_cwd.is_absolute() {
            return from_cwd;
        }
    }
    panic!(
        "no platform-absolute root from temp_dir {} or the current directory",
        std::env::temp_dir().display()
    );
}

fn fixture(parts: &[&str]) -> PathBuf {
    let mut path = platform_absolute_root();
    for part in parts {
        path.push(part);
    }
    assert!(
        path.is_absolute(),
        "fixture {} is not absolute",
        path.display()
    );
    path
}

fn overlong_absolute_temp() -> PathBuf {
    let mut path = platform_absolute_root();
    path.push("x".repeat(80));
    assert!(path.is_absolute(), "overlong temp root must stay absolute");
    assert!(
        path.as_os_str().len() > CanonicalEnvironment::MAX_TEMP_ROOT_BYTES,
        "overlong temp root must exceed the socket budget"
    );
    path
}

fn oracle_env() -> CanonicalEnvironment {
    CanonicalEnvironment::new(
        CanonicalProfile::Oracle,
        fixture(&["nv-home"]),
        fixture(&["nv-tmp"]),
        fixture(&["workspace", "checkout"]),
    )
    .expect("oracle environment")
}

fn env_value(command: &PinnedCommand, name: &str) -> Option<OsString> {
    command
        .command
        .get_envs()
        .find_map(|(key, value)| (key == name).then(|| value.map(OsStr::to_os_string)))
        .flatten()
}

/// Every host-keyed input the turn-8 audit named is pinned by the oracle
/// profile, with the values its expectations were recorded under.
#[test]
fn oracle_profile_pins_every_host_keyed_input() {
    let environment = oracle_env();
    let pairs: Vec<(String, String)> = environment
        .env_pairs()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string_lossy().into_owned()))
        .collect();
    let want = [
        ("LANG", "en_US.UTF-8".to_string()),
        ("LC_ALL", "en_US.UTF-8".to_string()),
        ("TZ", "America/New_York".to_string()),
        ("HOME", fixture(&["nv-home"]).to_string_lossy().into_owned()),
        (
            "TMPDIR",
            fixture(&["nv-tmp"]).to_string_lossy().into_owned(),
        ),
        ("TMP", fixture(&["nv-tmp"]).to_string_lossy().into_owned()),
        ("TEMP", fixture(&["nv-tmp"]).to_string_lossy().into_owned()),
        ("USER", "exec".to_string()),
        ("LOGNAME", "exec".to_string()),
        ("NAME", String::new()),
        ("HOSTNAME", "oracle-host".to_string()),
        ("EMAIL", "exec@oracle-host".to_string()),
        ("TERM", "dumb".to_string()),
        ("NEOVM_ORACLE_SYSTEM_NAME", "oracle-host".to_string()),
        (
            "GIT_CEILING_DIRECTORIES",
            fixture(&["workspace", "checkout"])
                .to_string_lossy()
                .into_owned(),
        ),
    ];
    for (name, value) in &want {
        assert!(
            pairs
                .iter()
                .any(|(pinned, pinned_value)| pinned == name && pinned_value == value),
            "missing canonical pin {name}={value:?}; got {pairs:?}"
        );
    }
    #[cfg(windows)]
    assert_eq!(
        environment.removed_vars(),
        ["LANGUAGE", "EMACSLOADPATH", "SHELL", "ESHELL"]
    );
    #[cfg(not(windows))]
    {
        assert_eq!(environment.removed_vars(), ["LANGUAGE", "EMACSLOADPATH"]);
        assert!(
            !pairs
                .iter()
                .any(|(name, _)| *name == "NEOMACS_W32_ISOLATED_CLIPBOARD"),
            "the desktop-clipboard pin is Windows-only"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_oracle_command_removes_ambient_shell_and_eshell() {
    let environment = CanonicalEnvironment::new(
        CanonicalProfile::Oracle,
        fixture(&["nv-home"]),
        fixture(&["nv-tmp"]),
        fixture(&["workspace", "checkout"]),
    )
    .expect("Windows oracle environment");
    assert_eq!(
        environment.removed_vars(),
        ["LANGUAGE", "EMACSLOADPATH", "SHELL", "ESHELL"]
    );
    let command = environment.command("neomacs.exe");
    for name in ["SHELL", "ESHELL"] {
        assert_eq!(
            command
                .command
                .get_envs()
                .find_map(|(key, value)| (key == name).then_some(value)),
            Some(None),
            "Windows canonical command must strip ambient {name}"
        );
    }
    let form = environment.lisp_environment_form();
    assert!(
        !form.contains("(setenv \"SHELL\" nil)"),
        "in-process lisp_environment_form must preserve startup-synthesized SHELL"
    );
    assert!(form.contains("(setenv \"ESHELL\" nil)"));
    let pairs = environment.env_pairs();
    assert!(
        pairs
            .iter()
            .any(|(name, value)| { *name == "NEOMACS_W32_ISOLATED_CLIPBOARD" && value == "1" }),
        "Windows canonical command must isolate the desktop clipboard"
    );
    assert!(form.contains("(setenv \"NEOMACS_W32_ISOLATED_CLIPBOARD\" \"1\")"));
}

#[test]
fn package_and_tui_profiles_keep_their_recorded_values() {
    let scratch = fixture(&["workspace", "case"]);
    let workspace = fixture(&["workspace"]);
    let runtime = fixture(&["workspace", "runtime"]);
    let melpa = fixture(&["workspace", "target", "melpa"]);
    let package = CanonicalEnvironment::package(
        fixture(&["mh"]),
        fixture(&["long", "package", "case", "tmp"]),
        PackagePaths {
            scratch_root: scratch.clone(),
            workspace_root: workspace.clone(),
            runtime_dir: runtime.clone(),
            melpa_cache_root: melpa.clone(),
        },
    )
    .expect("package environment");
    let pairs = package.env_pairs();
    for (name, value) in [
        ("LANG", "C.UTF-8"),
        ("LC_ALL", "C.UTF-8"),
        ("TZ", "UTC"),
        ("USER", "melpa-test"),
        ("NAME", "melpa-test"),
        ("HOSTNAME", "melpa-host"),
        ("EMAIL", "melpa-test@melpa-host"),
        ("PYTHONNODEBUGRANGES", "1"),
    ] {
        assert!(
            pairs
                .iter()
                .any(|(pinned, pinned_value)| *pinned == name
                    && pinned_value.to_string_lossy() == value),
            "package profile lost {name}={value:?}"
        );
    }
    let mime = workspace.join("crates/neomacs-melpa-test-support/fixtures/mime.types");
    for (name, value) in [
        ("XDG_RUNTIME_DIR", runtime.as_os_str()),
        ("NEOMACS_TEST_SANDBOX_ROOT", scratch.as_os_str()),
        ("NEOMACS_TEST_WORKSPACE_ROOT", workspace.as_os_str()),
        ("NEOMACS_TEST_SCRATCH_ROOT", melpa.as_os_str()),
        ("MIMETYPES", mime.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", workspace.as_os_str()),
    ] {
        assert!(
            pairs
                .iter()
                .any(|(pinned, pinned_value)| *pinned == name && pinned_value == value),
            "package profile lost {name}={}",
            Path::new(value).display()
        );
    }
    let tui = CanonicalEnvironment::new(
        CanonicalProfile::Tui,
        fixture(&["th"]),
        fixture(&["tt"]),
        fixture(&["workspace"]),
    )
    .expect("tui environment");
    assert_eq!(tui.profile().locale(), "C.UTF-8");
    assert_eq!(tui.profile().full_name(), "");
}

/// A socket-bearing profile refuses a temp root that would overflow
/// `sun_path`; the package profile does not bind sockets in TMPDIR and keeps
/// its recorded (possibly deep) case root.
#[test]
fn temp_root_length_is_validated_only_where_sockets_bind_in_it() {
    let long = overlong_absolute_temp();
    let error = CanonicalEnvironment::new(
        CanonicalProfile::Oracle,
        fixture(&["nv-home"]),
        &long,
        fixture(&["workspace"]),
    )
    .expect_err("oracle temp root must be bounded");
    assert!(matches!(error, CanonicalError::TempRootTooLong { .. }));
    CanonicalEnvironment::package(
        fixture(&["mh"]),
        &long,
        PackagePaths {
            scratch_root: fixture(&["workspace", "case"]),
            workspace_root: fixture(&["workspace"]),
            runtime_dir: fixture(&["workspace", "runtime"]),
            melpa_cache_root: fixture(&["workspace", "target", "melpa"]),
        },
    )
    .expect("package temp root is not socket-bearing");
    // Absolute roots are not optional: a relative TMPDIR would resolve against
    // whatever working directory the child inherited.
    assert!(matches!(
        CanonicalEnvironment::new(
            CanonicalProfile::Oracle,
            fixture(&["nv-home"]),
            "relative/tmp",
            fixture(&["workspace"])
        ),
        Err(CanonicalError::NotAbsolute {
            field: "TMPDIR",
            ..
        })
    ));
}

#[test]
fn pinned_command_carries_pins_and_per_case_overrides_but_no_constructor() {
    let environment = oracle_env();
    let mut command = environment.command("/bin/emacs");
    // Pins are present.
    assert_eq!(
        env_value(&command, "TZ"),
        Some(OsString::from("America/New_York"))
    );
    assert_eq!(env_value(&command, "NAME"), Some(OsString::from("")));
    // Removed variables are marked removed rather than inherited.
    assert_eq!(
        command
            .command
            .get_envs()
            .find_map(|(key, value)| (key == "LANGUAGE").then_some(value)),
        Some(None)
    );
    // A case that deliberately selects another locale says so with the typed
    // override; it is part of the expectation, not a hole in the layer.
    command.override_pin(CanonicalPin::Locale, "C");
    assert_eq!(env_value(&command, "LANG"), Some(OsString::from("C")));
    assert_eq!(env_value(&command, "LC_ALL"), Some(OsString::from("C")));
}

/// Rule 1: a raw `env` may not overwrite a pin; the panic names the variable
/// and the typed override to use instead.
#[test]
fn raw_env_refuses_a_pinned_name() {
    let environment = oracle_env();
    let mut command = environment.command("/bin/emacs");
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        command.env("TMPDIR", "/tmp/elsewhere");
    }))
    .expect_err("env must refuse a pinned name");
    let message = panic_message(&panic);
    assert!(
        message.contains("TMPDIR"),
        "panic did not name TMPDIR: {message}"
    );
    assert!(
        message.contains("override_pin(CanonicalPin::TmpDir"),
        "panic did not point at override_pin: {message}"
    );
    // The pinned value is untouched.
    assert_eq!(
        env_value(&command, "TMPDIR"),
        Some(fixture(&["nv-tmp"]).into_os_string())
    );
}

/// Rule 2: the bulk `envs` form cannot silently undo the pins either.
#[test]
fn raw_envs_refuses_a_pinned_name() {
    let environment = oracle_env();
    let mut command = environment.command("/bin/emacs");
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        command.envs([("A_CASE_VAR", "ok"), ("LC_ALL", "C")]);
    }))
    .expect_err("envs must refuse a pinned name");
    let message = panic_message(&panic);
    assert!(
        message.contains("LC_ALL"),
        "panic did not name LC_ALL: {message}"
    );
    assert!(
        message.contains("override_pin(CanonicalPin::Locale"),
        "panic did not point at override_pin: {message}"
    );
}

/// Rule 3: removing a pin is an override too, and is refused.
#[test]
fn raw_env_remove_refuses_a_pinned_name() {
    let environment = oracle_env();
    let mut command = environment.command("/bin/emacs");
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        command.env_remove("HOME");
    }))
    .expect_err("env_remove must refuse a pinned name");
    let message = panic_message(&panic);
    assert!(
        message.contains("HOME"),
        "panic did not name HOME: {message}"
    );
}

/// Rule 4: `override_pin` is the deliberate statement, and it sets every
/// environment variable the pin owns.
#[test]
fn override_pin_sets_every_name_of_the_pin() {
    let environment = oracle_env();
    let mut command = environment.command("/bin/emacs");
    command.override_pin(CanonicalPin::TmpDir, "/tmp/case-tmp");
    for name in ["TMPDIR", "TMP", "TEMP"] {
        assert_eq!(
            env_value(&command, name),
            Some(OsString::from("/tmp/case-tmp"))
        );
    }
    command.override_pin(CanonicalPin::LoginName, "case-user");
    for name in ["USER", "LOGNAME"] {
        assert_eq!(env_value(&command, name), Some(OsString::from("case-user")));
    }
    command.override_pin(CanonicalPin::TimeZone, "UTC");
    assert_eq!(env_value(&command, "TZ"), Some(OsString::from("UTC")));
}

/// Rule 5: non-pinned per-case variables are still ordinary `env` entries.
#[test]
fn raw_env_allows_unpinned_names() {
    let environment = oracle_env();
    let mut command = environment.command("/bin/emacs");
    command
        .env("NEOVM_ORACLE_FORM_FILE", "/tmp/form.el")
        .env_remove("LD_PRELOAD")
        .envs([("FAKETIME", "@2026-06-15 12:00:00")]);
    assert_eq!(
        env_value(&command, "NEOVM_ORACLE_FORM_FILE"),
        Some(OsString::from("/tmp/form.el"))
    );
    assert_eq!(
        env_value(&command, "FAKETIME"),
        Some(OsString::from("@2026-06-15 12:00:00"))
    );
}

/// The typed pin set is closed over what the profiles actually pin: every
/// environment pair a profile emits is a `CanonicalPin` name, every removed
/// variable is not one, and no two pins own the same name.
#[test]
fn every_profile_pair_is_a_typed_pin() {
    let package = CanonicalEnvironment::package(
        fixture(&["mh"]),
        fixture(&["mt"]),
        PackagePaths {
            scratch_root: fixture(&["workspace", "case"]),
            workspace_root: fixture(&["workspace"]),
            runtime_dir: fixture(&["workspace", "runtime"]),
            melpa_cache_root: fixture(&["workspace", "target", "melpa"]),
        },
    )
    .expect("package environment");
    let tui = CanonicalEnvironment::new(
        CanonicalProfile::Tui,
        fixture(&["th"]),
        fixture(&["tt"]),
        fixture(&["workspace"]),
    )
    .expect("tui environment");
    for environment in [oracle_env(), package, tui] {
        for (name, _) in environment.env_pairs() {
            CanonicalPin::from_env_name(name)
                .unwrap_or_else(|| panic!("{name} is pinned but has no CanonicalPin"));
        }
        for removed in environment.removed_vars() {
            assert!(
                CanonicalPin::from_env_name(removed).is_none(),
                "removed variable {removed} must not be a pin"
            );
        }
    }
    // Every declared name is claimed by exactly one pin group.
    let mut names = std::collections::HashSet::new();
    for pin in [
        CanonicalPin::Locale,
        CanonicalPin::TimeZone,
        CanonicalPin::TmpDir,
        CanonicalPin::Home,
        CanonicalPin::LoginName,
        CanonicalPin::FullName,
        CanonicalPin::HostName,
        CanonicalPin::Email,
        CanonicalPin::Term,
        CanonicalPin::OracleSystemName,
        CanonicalPin::GitCeilingDirectories,
        CanonicalPin::RustBacktrace,
        CanonicalPin::PythonNoDebugRanges,
        CanonicalPin::XdgConfigHome,
        CanonicalPin::XdgCacheHome,
        CanonicalPin::XdgDataHome,
        CanonicalPin::XdgStateHome,
        CanonicalPin::XdgRuntimeDir,
        CanonicalPin::TestSandboxRoot,
        CanonicalPin::TestWorkspaceRoot,
        CanonicalPin::TestScratchRoot,
        CanonicalPin::MimeTypes,
        CanonicalPin::W32IsolatedClipboard,
    ] {
        for name in pin.names() {
            assert!(names.insert(*name), "{name} is owned by two pins");
            assert_eq!(CanonicalPin::from_env_name(name), Some(pin));
        }
    }
}

/// The typed memory operation really sets RLIMIT_AS in the child; the crate
/// offers no general pre-exec closure that could do something else.
#[cfg(target_os = "linux")]
#[test]
fn limit_address_space_sets_the_child_rlimit() {
    let environment = oracle_env();
    let limit = 512 * 1024 * 1024u64;
    let mut command = environment.command("/bin/sh");
    let output = command
        .args(["-c", "ulimit -v"])
        .limit_address_space(limit)
        .output()
        .expect("spawn sh under the address-space limit");
    assert!(output.status.success(), "sh failed: {output:?}");
    let reported_kb: u64 = String::from_utf8(output.stdout)
        .expect("ulimit output is ASCII")
        .trim()
        .parse()
        .expect("ulimit -v prints a number");
    assert_eq!(reported_kb * 1024, limit);
}

/// The typed affinity operation really restricts the child to the requested
/// CPU, and it builds the CPU set in the parent.
#[cfg(target_os = "linux")]
#[test]
fn limit_to_cpus_restricts_the_child() {
    let mut allowed: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // Safety: sched_getaffinity writes only into the stack-local set.
    assert_eq!(
        unsafe {
            libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &raw mut allowed)
        },
        0
    );
    let cpu = (0..libc::CPU_SETSIZE as usize)
        .find(|cpu| unsafe { libc::CPU_ISSET(*cpu, &allowed) })
        .expect("the test process has an allowed CPU");
    let environment = oracle_env();
    let mut command = environment.command("/bin/sh");
    let output = command
        .args(["-c", "grep Cpus_allowed_list /proc/self/status"])
        .limit_to_cpus(&[cpu])
        .output()
        .expect("spawn sh pinned to one CPU");
    assert!(output.status.success(), "grep failed: {output:?}");
    let text = String::from_utf8(output.stdout).expect("proc status is ASCII");
    let list = text
        .split_once(':')
        .expect("Cpus_allowed_list has a colon")
        .1
        .trim();
    assert_eq!(list, cpu.to_string(), "child allowed {list}, wanted {cpu}");
}

fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = panic.downcast_ref::<String>() {
        return message.clone();
    }
    if let Some(message) = panic.downcast_ref::<&str>() {
        return (*message).to_string();
    }
    "<non-string panic>".to_string()
}

/// The in-process form installs exactly the spawned environment's answers:
/// `getenv` values (through `process-environment`) and the identity variables
/// GNU derives from them.
#[test]
fn in_process_form_matches_the_spawned_environment() {
    let environment = oracle_env();
    let form = environment.lisp_environment_form();
    assert!(form.starts_with("(progn"));
    assert!(form.contains("(setenv \"NAME\" \"\")"));
    assert!(form.contains("(setenv \"TZ\" \"America/New_York\")"));
    assert!(form.contains("(setenv \"LANGUAGE\" nil)"));
    assert!(form.contains("(setenv \"EMACSLOADPATH\" nil)"));
    assert!(form.contains("(setq user-full-name \"\""));
    assert!(form.contains("user-login-name \"exec\""));
    assert!(form.contains("system-name \"oracle-host\""));
    assert!(form.contains("user-mail-address \"exec@oracle-host\""));
    assert!(form.contains("system-time-locale \"C\""));
    assert!(form.contains("(set-language-environment \"UTF-8\")"));
}

/// A symlinked base is resolved before any case directory is created, so a
/// truename and the case root share one spelling (Darwin `/tmp` ->
/// `/private/tmp`).  Linux's `/tmp` is canonical and is unchanged.
#[cfg(unix)]
#[test]
fn bounded_temp_base_resolves_a_symlinked_root() {
    let target = tempfile::tempdir_in("/tmp").expect("short canonical target");
    let link_parent = tempfile::tempdir_in("/tmp").expect("short link parent");
    let link = link_parent.path().join("link");
    #[expect(
        clippy::disallowed_methods,
        reason = "test stimulus: the symlinked base is the condition under test; it is created inside a fresh tempdir, not published."
    )]
    let created = std::os::unix::fs::symlink(target.path(), &link);
    created.expect("create base symlink");
    let base = bounded_temp_base_for(&link);
    let canonical = std::fs::canonicalize(target.path()).expect("canonical target");
    assert_eq!(base, canonical);
}

/// The bounded temp root never relies on a deep ambient TMPDIR.
#[test]
fn bounded_temp_root_is_short() {
    let directory = bounded_temp_dir("nv-test-").expect("bounded temp dir");
    let bytes = directory.path().as_os_str().len();
    assert!(
        bytes <= CanonicalEnvironment::MAX_TEMP_ROOT_BYTES,
        "bounded temp root is {bytes} bytes: {}",
        directory.path().display()
    );
}

/// GNU's startup treats an environment login that differs from the real
/// uid's passwd name as `su` and then resolves init files through
/// `~USER/.emacs.d` instead of `$HOME/.emacs.d`
/// (`lisp/startup.el:1357-1361,1477-1501`).  The TUI suite loads init files
/// from an isolated `$HOME`, so its pins must name the process's real login;
/// the recorded `exec` sends every other uid (the CI runner) down the `su`
/// path and skips the fixture's init file.
#[cfg(unix)]
#[test]
fn tui_profile_pins_the_real_uid_login_so_gnu_keeps_home_init_discovery() {
    let environment = CanonicalEnvironment::new(
        CanonicalProfile::Tui,
        fixture(&["th"]),
        fixture(&["tt"]),
        fixture(&["workspace"]),
    )
    .expect("tui environment");
    let pairs: Vec<(String, String)> = environment
        .env_pairs()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string_lossy().into_owned()))
        .collect();
    let value = |name: &str| {
        pairs
            .iter()
            .find(|(pinned, _)| pinned == name)
            .map(|(_, pinned_value)| pinned_value.as_str())
            .unwrap_or_else(|| panic!("missing pin {name}; got {pairs:?}"))
    };
    // SAFETY: `getpwuid` returns a pointer into process-global storage; the
    // name is copied immediately, before any other libc call can reuse it.
    let real = unsafe {
        let passwd = libc::getpwuid(libc::getuid());
        assert!(!passwd.is_null(), "the test uid must have a passwd entry");
        let name = (*passwd).pw_name;
        assert!(!name.is_null(), "the test uid must have a login name");
        std::ffi::CStr::from_ptr(name)
            .to_string_lossy()
            .into_owned()
    };
    assert_eq!(
        value("USER"),
        real,
        "USER must equal GNU's (user-real-login-name)"
    );
    assert_eq!(
        value("LOGNAME"),
        real,
        "LOGNAME must equal GNU's (user-real-login-name)"
    );
    assert_eq!(value("EMAIL"), format!("{real}@oracle-host"));
}
