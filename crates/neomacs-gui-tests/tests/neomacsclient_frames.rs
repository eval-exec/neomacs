#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
//! #688: exercise real client/server GUI creation, including client lifetimes.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{DisplayHarness, DisplaySession, GuiBackend, run_input_tool};
use neomacs_test_env::{CanonicalEnvironment, CanonicalPin, CanonicalProfile, PinnedCommand};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd},
    os::unix::ffi::{OsStrExt, OsStringExt},
    os::unix::fs::{MetadataExt, PermissionsExt},
    os::unix::net::UnixStream,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

// Unique within this test process, including concurrent fixture evaluations.
static EVALUATE_ORDINAL: AtomicU64 = AtomicU64::new(1);

const DEADLINE: Duration = Duration::from_secs(45);
const FIND_VISIBLE_GUI: &str = r#"
(progn
  (setq neomacsclient-test-frame nil)
  (dolist (frame (frame-list))
    ;; X11 GUI frames report `x' (matching GNU for EXWM); Wayland GUI frames
    ;; report `neo'.
    (when (and (memq (window-system frame) '(neo x))
               (display-graphic-p frame)
               (eq (frame-visible-p frame) t))
      (setq neomacsclient-test-frame frame)))
  (and neomacsclient-test-frame t))
"#;

pub(crate) struct OwnedChild(pub(crate) Child);

impl OwnedChild {
    /// Bound child completion while retaining ownership for panic cleanup.
    pub(crate) fn wait(&mut self, description: &str, artifacts: &Path) -> ExitStatus {
        self.wait_until(
            description,
            artifacts,
            &neomacs_gui_tests::HangCap::new(DEADLINE),
        )
    }

    /// Same bound as [`Self::wait`], on a deadline the caller already owns.
    fn wait_until(
        &mut self,
        description: &str,
        artifacts: &Path,
        deadline: &neomacs_gui_tests::HangCap,
    ) -> ExitStatus {
        loop {
            if let Some(status) = self.0.try_wait().expect("observe owned child") {
                return status;
            }
            assert!(
                !deadline.is_expired(),
                "{description} timed out; artifacts: {}",
                artifacts.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for OwnedChild {
    /// Reap every owned child, including when an assertion unwinds the fixture.
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Keep a real terminal attached to both client modes, as in the reported
/// invocation. The child is reaped before either PTY end closes on panic.
struct Client {
    child: OwnedChild,
    _master: File,
    _slave: File,
}

impl Client {
    /// Attach both standard streams to a sized PTY so client mode selection
    /// follows the terminal invocation reported in issue #688.
    fn spawn(mut command: PinnedCommand, stderr: &Path) -> Self {
        let mut master = -1;
        let mut slave = -1;
        let size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: writable descriptors, no name buffer, and default PTY modes.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &size,
                )
            },
            0,
            "open client PTY: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: successful openpty transfers two distinct owned descriptors.
        let master = unsafe { File::from_raw_fd(master) };
        // SAFETY: this is the other descriptor returned by successful openpty.
        let slave = unsafe { File::from_raw_fd(slave) };
        for file in [&master, &slave] {
            // SAFETY: file owns a live descriptor throughout these calls.
            let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
            assert!(flags >= 0, "read PTY descriptor flags");
            // SAFETY: preserve flags and prevent unrelated children inheriting it.
            assert_eq!(
                unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) },
                0,
                "set client PTY close-on-exec"
            );
        }
        let child = OwnedChild(
            command
                .stdin(Stdio::from(slave.try_clone().unwrap()))
                .stdout(Stdio::from(slave.try_clone().unwrap()))
                .stderr(File::create(stderr).unwrap())
                .spawn()
                .expect("start real neomacsclient"),
        );
        Self {
            child,
            _master: master,
            _slave: slave,
        }
    }
}

// Copy only the display's graphics selection: canonical locale/identity pins
// still belong to CanonicalEnvironment, including for daemon/client commands.
fn apply_display_environment(command: &mut PinnedCommand, environment: &[(String, String)]) {
    command.envs(
        environment
            .iter()
            .filter(|(key, _)| {
                matches!(
                    key.as_str(),
                    "DISPLAY"
                        | "XAUTHORITY"
                        | "WAYLAND_DISPLAY"
                        | "WAYLAND_SOCKET"
                        | "VK_DRIVER_FILES"
                        | "VK_ICD_FILENAMES"
                )
            })
            .map(|(key, value)| (key, value)),
    );
}

// Independently validate the owned session's policy before comparing the
// daemon. Ambient inheritance alone must not conceal deleted session wiring.
fn expected_vulkan_environment(
    display_environment: &[(String, String)],
    caller: [Option<OsString>; 2],
    keep_caller_selection: bool,
) -> ([Option<OsString>; 2], serde_json::Value) {
    let keys = ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"];
    let architecture = match std::env::consts::ARCH {
        "x86" => "i686",
        architecture => architecture,
    };
    let host_manifest = format!("lvp_icd.{architecture}.json");
    let mut caller_lavapipe = Vec::new();
    for (index, value) in caller.iter().enumerate() {
        if let Some(value) = value {
            for path in std::env::split_paths(value) {
                let lavapipe = path.to_str().is_some()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name == "lvp_icd.json" || name == host_manifest);
                if lavapipe {
                    caller_lavapipe.push((index, path));
                }
            }
        }
    }
    let caller_receipt: Vec<_> = caller
        .iter()
        .map(|value| {
            value
                .as_ref()
                .map(|value| value.to_string_lossy().into_owned())
        })
        .collect();
    if !keep_caller_selection && !caller_lavapipe.is_empty() {
        let selected: Vec<_> = keys
            .iter()
            .map(|key| {
                let matches: Vec<_> = display_environment
                    .iter()
                    .filter(|(name, _)| name.as_str() == *key)
                    .collect();
                assert_eq!(
                    matches.len(),
                    1,
                    "owned Xvfb must publish exactly one {key}"
                );
                OsString::from(matches[0].1.as_str())
            })
            .collect();
        assert_eq!(
            selected[0], selected[1],
            "owned Xvfb loader variables must agree"
        );
        let paths: Vec<_> = std::env::split_paths(&selected[0]).collect();
        assert_eq!(
            paths.len(),
            1,
            "owned Xvfb must select a singleton software ICD"
        );
        let (source, _) = caller_lavapipe
            .iter()
            .find(|(_, path)| path == &paths[0])
            .expect("owned Xvfb selected an ICD absent from the caller's lavapipe entries");
        let original = caller[*source].as_ref().unwrap();
        let caller_was_mixed = std::env::split_paths(original).count() > 1;
        let caller_was_narrowed = caller_was_mixed && original != &selected[0];
        assert!(
            !caller_was_mixed || caller_was_narrowed,
            "mixed caller ICD list was not narrowed"
        );
        let receipt = serde_json::json!({
            "policy_default_active": true,
            "caller_loader_variables": caller_receipt,
            "selected_singleton": selected[0].to_string_lossy(),
            "selected_from_caller_variable": keys[*source],
            "caller_list_was_mixed": caller_was_mixed,
            "caller_list_was_narrowed": caller_was_narrowed,
        });
        return (
            [Some(selected[0].clone()), Some(selected[1].clone())],
            receipt,
        );
    }
    for (index, key) in keys.iter().enumerate() {
        for (_, value) in display_environment
            .iter()
            .filter(|(name, _)| name.as_str() == *key)
        {
            assert_eq!(
                Some(std::ffi::OsStr::new(value)),
                caller[index].as_deref(),
                "owned Xvfb changed caller {key} while selection was inactive"
            );
        }
    }
    let receipt = serde_json::json!({
        "policy_default_active": false,
        "opt_out": keep_caller_selection,
        "caller_loader_variables": caller_receipt,
        "caller_list_was_narrowed": false,
    });
    (caller, receipt)
}

#[derive(Clone, Copy)]
pub(crate) enum DisplaySelection {
    PinnedX11,
    FromEnvironment,
}

/// PinnedCommand deliberately exposes no pre-exec hook. Keep the one real
/// compositor connection inheritable only during the owned daemon's spawn.
struct InheritedWaylandDescriptor<'a> {
    descriptor: BorrowedFd<'a>,
    flags: libc::c_int,
}

impl<'a> InheritedWaylandDescriptor<'a> {
    fn new(descriptor: BorrowedFd<'a>) -> Self {
        // SAFETY: the borrowed descriptor remains owned throughout the spawn.
        let flags = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0, "read Wayland socket descriptor flags");
        // SAFETY: preserve every descriptor flag except close-on-exec.
        assert_eq!(
            unsafe {
                libc::fcntl(
                    descriptor.as_raw_fd(),
                    libc::F_SETFD,
                    flags & !libc::FD_CLOEXEC,
                )
            },
            0,
            "make the supplied Wayland descriptor inheritable"
        );
        Self { descriptor, flags }
    }
}

impl Drop for InheritedWaylandDescriptor<'_> {
    fn drop(&mut self) {
        // SAFETY: the borrowed descriptor is still owned; restore its exact flags.
        assert_eq!(
            unsafe { libc::fcntl(self.descriptor.as_raw_fd(), libc::F_SETFD, self.flags) },
            0,
            "restore supplied descriptor flags"
        );
    }
}

/// What the daemon alone gets, beyond the environment its clients share.
#[derive(Clone, Copy, Default)]
pub(crate) struct DaemonStartup<'s> {
    /// Set after the isolation pins.
    pub(crate) environment: &'s [(&'s str, String)],
    /// Arguments after `-Q --fg-daemon`.
    pub(crate) arguments: &'s [OsString],
}

pub(crate) struct Fixture<'a> {
    daemon: OwnedChild,
    display: &'a DisplaySession,
    display_environment: Vec<(String, String)>,
    display_selection: DisplaySelection,
    environment: CanonicalEnvironment,
    runtime: PathBuf,
    client_binary: PathBuf,
    pub(crate) artifacts: neomacs_test_env::TestScratchDir,
}

impl<'a> Fixture<'a> {
    /// Start a foreground daemon with an inherited private display and isolated
    /// server paths, retaining logs after the temporary home is removed.
    fn new(
        display: &'a DisplaySession,
        isolation: &Path,
        artifacts: neomacs_test_env::TestScratchDir,
    ) -> Self {
        Self::with_display_environment(
            display,
            isolation,
            artifacts,
            display.env().to_vec(),
            DisplaySelection::PinnedX11,
            None,
        )
    }

    pub(crate) fn with_display_environment(
        display: &'a DisplaySession,
        isolation: &Path,
        artifacts: neomacs_test_env::TestScratchDir,
        display_environment: Vec<(String, String)>,
        display_selection: DisplaySelection,
        inherited_descriptor: Option<BorrowedFd<'_>>,
    ) -> Self {
        Self::spawn(
            display,
            isolation,
            artifacts,
            display_environment,
            display_selection,
            inherited_descriptor,
            DaemonStartup::default(),
        )
    }

    /// As [`Self::with_display_environment`], with what STARTUP adds to the
    /// daemon only.
    pub(crate) fn spawn(
        display: &'a DisplaySession,
        isolation: &Path,
        artifacts: neomacs_test_env::TestScratchDir,
        display_environment: Vec<(String, String)>,
        display_selection: DisplaySelection,
        inherited_descriptor: Option<BorrowedFd<'_>>,
        startup: DaemonStartup<'_>,
    ) -> Self {
        let root = neomacs_infra::workspace_root();
        for name in ["home", "tmp", "runtime", "config", "data", "cache"] {
            let path = isolation.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let environment = CanonicalEnvironment::new(
            CanonicalProfile::Tui,
            isolation.join("home"),
            isolation.join("tmp"),
            &root,
        )
        .unwrap();
        let binary = neomacs_test_env::neomacs_binary_path(&root);
        let client_binary = std::env::var_os("NEOMACS_GUI_TEST_CLIENT_BINARY")
            .map(PathBuf::from)
            .unwrap_or_else(|| binary.with_file_name("neomacsclient"));
        assert!(binary.is_file(), "fresh-build the editor: {binary:?}");
        assert!(
            client_binary.is_file(),
            "build the client: {client_binary:?}"
        );
        let runtime = isolation.join("runtime");
        let mut command = environment.command(binary);
        Self::isolate(
            &mut command,
            &display_environment,
            display_selection,
            isolation,
            &runtime,
            &root,
        );
        command
            .envs(startup.environment.iter().map(|(key, value)| (*key, value)))
            .args(["-Q", "--fg-daemon=gui-client-test"])
            .args(startup.arguments)
            .env("NEOMACS_LOG_FILE", artifacts.join("daemon.log"))
            .stdin(Stdio::null())
            .stdout(File::create(artifacts.join("daemon.stdout")).unwrap())
            .stderr(File::create(artifacts.join("daemon.stderr")).unwrap());
        let daemon = {
            let _inheritance = inherited_descriptor.map(InheritedWaylandDescriptor::new);
            OwnedChild(command.spawn().expect("start display-capable daemon"))
        };
        Self {
            daemon,
            display,
            display_environment,
            display_selection,
            environment,
            runtime,
            client_binary,
            artifacts,
        }
    }

    /// Share one display/socket namespace among the daemon and its clients
    /// without leaking ambient user server selection or overriding locale pins.
    fn isolate(
        command: &mut PinnedCommand,
        display_environment: &[(String, String)],
        display_selection: DisplaySelection,
        isolation: &Path,
        runtime: &Path,
        root: &Path,
    ) {
        command.current_dir(root);
        for name in ["DISPLAY", "XAUTHORITY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET"] {
            command.env_remove(name);
        }
        apply_display_environment(command, display_environment);
        command
            .override_pin(CanonicalPin::XdgRuntimeDir, runtime)
            .override_pin(CanonicalPin::XdgConfigHome, isolation.join("config"))
            .override_pin(CanonicalPin::XdgDataHome, isolation.join("data"))
            .override_pin(CanonicalPin::XdgCacheHome, isolation.join("cache"))
            .override_pin(CanonicalPin::Term, "xterm-256color")
            .env("RUST_LOG", "info")
            .env_remove("EMACS_SERVER_FILE")
            .env_remove("EMACS_SOCKET_NAME")
            .env_remove("ALTERNATE_EDITOR");
        match display_selection {
            DisplaySelection::PinnedX11 => {
                command
                    .env("WINIT_UNIX_BACKEND", "x11")
                    .env("WGPU_BACKEND", "vulkan")
                    .env_remove("WAYLAND_DISPLAY")
                    .env_remove("WAYLAND_SOCKET");
            }
            DisplaySelection::FromEnvironment => {
                for name in [
                    "WINIT_UNIX_BACKEND",
                    "GDK_BACKEND",
                    "WGPU_BACKEND",
                    "WGPU_BACKENDS",
                    "NEOMACS_GUI_TEST_BACKEND",
                ] {
                    command.env_remove(name);
                }
            }
        }
    }

    /// Read the real daemon's environment, rather than assuming the spawn
    /// builder propagated the owned display's selected Vulkan driver.
    fn assert_daemon_vulkan_environment(&self) {
        let path = PathBuf::from(format!("/proc/{}/environ", self.daemon.0.id()));
        let environment = fs::read(&path).expect("read owned daemon environment");
        let keep = std::env::var_os("NEOMACS_XVFB_KEEP_VK_ICD").is_some_and(|value| value == "1");
        let (expected, policy_receipt) = expected_vulkan_environment(
            self.display.env(),
            [
                std::env::var_os("VK_DRIVER_FILES"),
                std::env::var_os("VK_ICD_FILENAMES"),
            ],
            keep,
        );
        let mut observed = serde_json::Map::new();
        for (index, key) in ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"].iter().enumerate() {
            let prefix = format!("{key}=");
            let actual = environment
                .split(|byte| *byte == 0)
                .find_map(|entry| entry.strip_prefix(prefix.as_bytes()))
                .map(|value| OsString::from_vec(value.to_vec()));
            observed.insert(
                (*key).to_owned(),
                actual
                    .as_ref()
                    .map(|value| serde_json::Value::String(value.to_string_lossy().into_owned()))
                    .unwrap_or(serde_json::Value::Null),
            );
            assert_eq!(
                actual, expected[index],
                "owned daemon did not inherit {key}"
            );
        }
        let receipt = serde_json::json!({
            "pid": self.daemon.0.id(),
            "source": path,
            "actual_daemon_environment": observed,
            "owned_session_policy": policy_receipt,
        });
        fs::write(
            self.artifacts.join("daemon-vulkan-environment.json"),
            serde_json::to_vec_pretty(&receipt).unwrap(),
        )
        .expect("preserve actual daemon Vulkan environment");
    }

    /// Target this fixture's named server with the matching client executable.
    fn client_command(&self) -> PinnedCommand {
        let mut command = self.environment.command(&self.client_binary);
        Self::isolate(
            &mut command,
            &self.display_environment,
            self.display_selection,
            self.runtime.parent().unwrap(),
            &self.runtime,
            &neomacs_infra::workspace_root(),
        );
        // The native daemon consumed this descriptor during startup. Protocol
        // clients use the server socket and must not inherit its old fd number.
        command.env_remove("WAYLAND_SOCKET");
        command.args(["-s", "gui-client-test"]);
        command
    }

    /// Evaluate through the real server protocol, preserving diagnostics on
    /// failure and bounding both the protocol reply and child lifetime.
    pub(crate) fn evaluate(&self, form: &str) -> String {
        self.evaluate_within(form, &neomacs_gui_tests::HangCap::new(DEADLINE))
    }

    /// [`Self::evaluate`] on a deadline the caller already owns, so a polling
    /// loop cannot outlast its hang cap inside this helper.
    pub(crate) fn evaluate_within(
        &self,
        form: &str,
        deadline: &neomacs_gui_tests::HangCap,
    ) -> String {
        let ordinal = EVALUATE_ORDINAL.fetch_add(1, Ordering::Relaxed);
        let wall_ns = || Some(neomacs_gui_tests::diagnostic_unix_ns_label());
        let started_unix_ns = wall_ns();
        let caller_pid = std::process::id();
        let history = self.artifacts.join(format!(
            "evaluate-{}-{caller_pid}-{ordinal}",
            started_unix_ns.as_deref().unwrap_or("unknown")
        ));
        // Exclusive creation refuses reuse, including if clock/PID/ordinal repeat.
        fs::create_dir(&history).expect("create client evaluation history");
        fs::write(history.join("form.el"), form.as_bytes()).expect("preserve full client form");
        // This is the exact source-constructed argv, not a /proc argv observation.
        // PinnedCommand has no argv getter; no environment values are collected.
        let mut metadata = serde_json::json!({
            "phase": "CALLER_ATTEMPT_BEFORE_SPAWN",
            "ordinal": ordinal,
            "caller_pid": caller_pid,
            "started_unix_ns": started_unix_ns,
            "client_path_display": self.client_binary.to_string_lossy(),
            "client_path_unix_bytes": self.client_binary.as_os_str().as_bytes(),
            "argv_source": "Fixture::client_command + Fixture::evaluate_within literals",
            "argv": [
                self.client_binary.to_string_lossy(),
                "-s", "gui-client-test", "-w", "10", "-e", form
            ],
            "child_pid": null,
            "child_start_ticks_observed": null,
            "completed_unix_ns": null,
            "raw_unix_exit_status": null,
        });
        fs::write(
            history.join("attempt.json"),
            serde_json::to_vec_pretty(&metadata).unwrap(),
        )
        .expect("preserve client evaluation attempt");
        let mut command = self.client_command();
        let stdout = self.artifacts.join("eval.stdout");
        let stderr = self.artifacts.join("eval.stderr");
        let mut child = OwnedChild(
            command
                .args(["-w", "10", "-e", form])
                .stdin(Stdio::null())
                .stdout(File::create(&stdout).unwrap())
                .stderr(File::create(&stderr).unwrap())
                .spawn()
                .expect("evaluate through real client/server socket"),
        );
        let child_pid = child.0.id();
        // This entire test module is Linux-only. A missing/racing /proc read is
        // diagnostic absence. Keep this observation in memory until wait returns.
        let child_start_ticks = fs::read_to_string(format!("/proc/{child_pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(')')
                    .and_then(|(_, fields)| fields.split_whitespace().nth(19)?.parse::<u64>().ok())
            });
        let status = child.wait_until("client eval", &self.artifacts, deadline);
        let completed_unix_ns = wall_ns();
        // Preserve complete bytes before the unchanged success assertion, even
        // when the client failed. Legacy output paths and readers stay intact.
        fs::copy(&stdout, history.join("stdout")).expect("preserve client stdout history");
        fs::copy(&stderr, history.join("stderr")).expect("preserve client stderr history");
        metadata["phase"] = "CALLER_COMPLETED".into();
        metadata["child_pid"] = child_pid.into();
        metadata["child_start_ticks_observed"] = serde_json::to_value(child_start_ticks).unwrap();
        metadata["child_observation"] = "Before wait; persisted only after wait returned".into();
        metadata["completed_unix_ns"] = serde_json::to_value(completed_unix_ns).unwrap();
        metadata["raw_unix_exit_status"] = status.into_raw().into();
        metadata["exit_status_display"] = status.to_string().into();
        metadata["exit_code"] = serde_json::to_value(status.code()).unwrap();
        fs::write(
            history.join("metadata.json"),
            serde_json::to_vec_pretty(&metadata).unwrap(),
        )
        .expect("preserve client evaluation completion");

        assert!(
            status.success(),
            "client eval failed ({status}): {}; artifacts: {}",
            fs::read_to_string(stderr).unwrap_or_default(),
            self.artifacts.display()
        );
        fs::read_to_string(stdout).unwrap().trim().to_owned()
    }

    /// Compare Elisp data without depending on the client pretty printer.
    fn assert_eval_data(&self, form: &str, expected_literal: &str, label: &str) -> String {
        self.evaluate(&format!(
            "(progn (setq neomacsclient-test-observation {form}) neomacsclient-test-observation)"
        ));
        // Preserve the actual protocol bytes before the equality query replaces
        // eval.stdout. These bytes are diagnostic evidence, not an assertion format.
        let raw = fs::read(self.artifacts.join("eval.stdout")).unwrap();
        fs::write(self.artifacts.join(format!("{label}.el")), &raw).unwrap();
        let observed = String::from_utf8(raw).unwrap();
        assert_eq!(
            self.evaluate(&format!(
                "(equal neomacsclient-test-observation '{expected_literal})"
            )),
            "t",
            "{label}: expected Elisp data {expected_literal}; actual protocol reply: {observed}; artifacts: {}",
            self.artifacts.display()
        );
        observed
    }

    pub(crate) fn wait_for_socket(&mut self) {
        self.wait_for("daemon socket", |fixture| {
            fixture.runtime.join("emacs/gui-client-test").exists()
        });
    }

    fn assert_boot_identity(&self) {
        let observed = self.evaluate(
            "(list x-display-name initial-window-system (window-system) (terminal-name))",
        );
        fs::write(self.artifacts.join("boot-display-identity.el"), &observed).unwrap();
        assert_eq!(
            observed, "(nil nil nil \"initial_terminal\")",
            "daemon startup must not seed a GUI display identity"
        );
    }

    fn assert_graphical_identity(&self, display: &str, x_display_name: Option<&str>, label: &str) {
        let name = x_display_name
            .map(|name| serde_json::to_string(name).unwrap())
            .unwrap_or_else(|| "nil".to_owned());
        let display = serde_json::to_string(display).unwrap();
        self.assert_eval_data(
            "(list x-display-name \
                   (terminal-name (frame-terminal neomacsclient-test-frame)) \
                   (frame-parameter neomacsclient-test-frame 'display) \
                   (and (display-graphic-p neomacsclient-test-frame) t) \
                   initial-window-system)",
            &format!("({name} {display} {display} t nil)"),
            &format!("{label}-display-identity"),
        );
    }

    // /proc/environ records the original exec environment block, including
    // descriptors later consumed/unset. The separate Lisp hygiene assertion
    // checks the logical environment after startup has consumed a live socket.
    fn assert_unforced_daemon_environment(&self) {
        let path = PathBuf::from(format!("/proc/{}/environ", self.daemon.0.id()));
        let bytes = fs::read(&path).expect("read actual owned daemon display environment");
        let mut receipt = serde_json::Map::new();
        for name in [
            "DISPLAY",
            "XAUTHORITY",
            "WAYLAND_DISPLAY",
            "WAYLAND_SOCKET",
            "WINIT_UNIX_BACKEND",
            "GDK_BACKEND",
            "WGPU_BACKEND",
            "WGPU_BACKENDS",
            "NEOMACS_GUI_TEST_BACKEND",
        ] {
            let prefix = format!("{name}=");
            let actual = bytes
                .split(|byte| *byte == 0)
                .find_map(|entry| entry.strip_prefix(prefix.as_bytes()))
                .map(|value| String::from_utf8(value.to_vec()).unwrap());
            let expected = if matches!(
                name,
                "DISPLAY" | "XAUTHORITY" | "WAYLAND_DISPLAY" | "WAYLAND_SOCKET"
            ) {
                self.display_environment
                    .iter()
                    .rev()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
            } else {
                None
            };
            assert_eq!(actual, expected, "owned daemon environment {name}");
            receipt.insert(
                name.to_owned(),
                actual
                    .map(serde_json::Value::String)
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        fs::write(
            self.artifacts.join("daemon-display-environment.json"),
            serde_json::to_vec_pretty(&receipt).unwrap(),
        )
        .unwrap();
    }

    fn create_direct_first_frame(&mut self) {
        self.assert_boot_identity();
        assert_eq!(
            self.evaluate(
                "(progn (setq neomacsclient-test-frame \
              (make-frame '((window-system . neo)))) t)"
            ),
            "t"
        );
        self.wait_for("visible direct GUI frame", |fixture| {
            fixture.evaluate(FIND_VISIBLE_GUI) == "t"
        });
    }

    /// Ask the daemon to exit and wait for it. The client's own status says
    /// nothing, the server hangs up on it.
    pub(crate) fn kill_emacs(&mut self) -> ExitStatus {
        let mut client = OwnedChild(
            self.client_command()
                .args(["-w", "5", "-e", "(kill-emacs)"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("ask the daemon to exit"),
        );
        client.wait("client of kill-emacs", &self.artifacts);
        self.daemon.wait("daemon exit", &self.artifacts)
    }

    /// Await an observable condition while treating an exited daemon as an
    /// immediate failure rather than consuming the whole timeout.
    pub(crate) fn wait_for(&mut self, description: &str, mut condition: impl FnMut(&Self) -> bool) {
        let deadline = neomacs_gui_tests::HangCap::new(DEADLINE);
        loop {
            assert!(
                self.daemon.0.try_wait().unwrap().is_none(),
                "daemon exited while waiting for {description}; artifacts: {}",
                self.artifacts.display()
            );
            if condition(self) {
                return;
            }
            assert!(
                !deadline.is_expired(),
                "{description} timed out; artifacts: {}",
                self.artifacts.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Find mapped X11 windows by the owned daemon's PID, independent of Lisp's
    /// frame registry, to detect missing or retained native windows.
    fn native_window_ids(&self) -> Vec<String> {
        let mut command = Command::new("xdotool");
        command
            .args(["search", "--onlyvisible", "--pid"])
            .arg(self.daemon.0.id().to_string())
            .envs(self.display.env().iter().map(|(key, value)| (key, value)));
        let output = run_input_tool(command, Duration::from_secs(5));
        assert!(
            output.status.success() || output.status.code() == Some(1),
            "xdotool: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Count this daemon's mapped native windows on the private display.
    fn native_windows(&self) -> usize {
        self.native_window_ids().len()
    }

    /// Reject a reopened native window sized from the initial terminal's
    /// synthetic one-pixel character metrics.
    fn has_normal_native_geometry(&self) -> bool {
        let windows = self.native_window_ids();
        let [window] = windows.as_slice() else {
            return false;
        };
        let mut command = Command::new("xdotool");
        command
            .args(["getwindowgeometry", "--shell", window])
            .envs(self.display.env().iter().map(|(key, value)| (key, value)));
        let output = run_input_tool(command, Duration::from_secs(5));
        assert!(output.status.success(), "native geometry query: {output:?}");
        let geometry = String::from_utf8_lossy(&output.stdout);
        let dimension = |name| {
            geometry
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .and_then(|value| value.parse::<u32>().ok())
                .expect("xdotool shell geometry dimension")
        };
        // TTY metrics inherited after deleting the last GUI frame would
        // create an approximately 80x25-pixel native window on reopening.
        dimension("WIDTH=") >= 300 && dimension("HEIGHT=") >= 100
    }

    /// Submit a real graphical client request with either server lifetime mode.
    fn open_frame(&self, nowait: bool, name: &str) -> Client {
        let mut command = self.client_command();
        command.args(["-a", "", "--create-frame"]);
        if nowait {
            command.arg("--no-wait");
        }
        Client::spawn(command, &self.artifacts.join(format!("{name}.stderr")))
    }

    fn open_frame_on_display(&self, display: &str) -> Client {
        let mut command = self.client_command();
        command.args([
            "-a",
            "",
            "--create-frame",
            "--no-wait",
            "--display",
            display,
        ]);
        Client::spawn(command, &self.artifacts.join("explicit-display.stderr"))
    }

    /// Require agreement between Lisp visibility/font metrics and native size
    /// before testing client lifetime or frame deletion.
    fn wait_for_gui(&mut self) {
        self.wait_for(
            "visible client GUI frame with graphical font metrics",
            |fixture| {
                fixture.evaluate(FIND_VISIBLE_GUI) == "t"
                    && fixture.evaluate(
                        "(and (> (frame-char-width neomacsclient-test-frame) 1) \
                          (> (frame-char-height neomacsclient-test-frame) 1))",
                    ) == "t"
                    && fixture.has_normal_native_geometry()
            },
        );
    }

    /// Delete the client frame and require native retirement, a responsive
    /// server, and preservation of the initial frame and graphical connection.
    fn delete_gui(&mut self) {
        self.evaluate("(delete-frame neomacsclient-test-frame t)");
        self.wait_for("native client window deletion", |fixture| {
            fixture.native_windows() == 0
        });
        assert_eq!(self.evaluate("(+ 20 22)"), "42");
        assert_eq!(self.evaluate("(length (frame-list))"), "1");
        assert_eq!(
            self.evaluate(
                "(list window-system initial-window-system (length (terminal-list)) baud-rate \
                       (eq (selected-frame) neomacsclient-test-initial-frame) \
                       (and (frame-live-p neomacsclient-test-initial-frame) t))",
            ),
            "(nil nil 2 19200 t t)",
            "deleting the last GUI frame must preserve the daemon's initial frame"
        );
    }

    /// Ensure an unsupported display fails before either frame registry gains
    /// a phantom window, including after graphical initialization.
    fn assert_invalid_display_refused(&self) {
        let before_frames = self.evaluate("(length (frame-list))");
        let before_windows = self.native_windows();
        assert_eq!(
            self.evaluate(
                "(condition-case nil (make-frame-on-display \":987\") (error 'refused))",
            ),
            "refused",
            "GUI host admission must validate the requested display"
        );
        assert_eq!(self.evaluate("(length (frame-list))"), before_frames);
        assert_eq!(self.native_windows(), before_windows);
        assert_eq!(self.evaluate("(+ 20 22)"), "42");
    }
}

/// Exercise both client lifetimes and repeated native close/reopen cycles on
/// one daemon while its initial terminal frame remains usable.
#[test]
// Prerequisites: fresh-built editor/client, Xvfb, xauth, xdotool and Vulkan.
fn neomacsclient_creates_gui_frames_from_a_daemon_with_display() {
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-neomacsclient-frames")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-client-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("start private X11 display");
    let mut fixture = Fixture::new(&display, isolation.path(), artifacts.clone());
    fixture.wait_for("daemon socket", |fixture| {
        fixture.runtime.join("emacs/gui-client-test").exists()
    });
    fixture.assert_daemon_vulkan_environment();
    fixture.assert_boot_identity();
    assert_eq!(fixture.evaluate("(+ 20 22)"), "42");
    assert_eq!(
        fixture.native_windows(),
        0,
        "daemon created an initial window"
    );
    assert_eq!(fixture.evaluate("(length (frame-list))"), "1");
    assert_eq!(
        fixture.evaluate(
            "(list window-system initial-window-system (length (terminal-list)) baud-rate)",
        ),
        "(nil nil 1 0)",
    );
    assert_eq!(
        fixture.evaluate("(list (window-system) initial-window-system frame-initial-frame)"),
        "(nil nil nil)",
        "daemon startup must retain its initial terminal frame"
    );
    fixture.evaluate("(setq neomacsclient-test-initial-frame (selected-frame))");
    fixture.assert_invalid_display_refused();

    let mut nowait = fixture.open_frame(true, "nowait");
    let status = nowait.child.wait("no-wait client", &fixture.artifacts);
    assert!(
        status.success(),
        "no-wait GUI request failed ({status}): {}; artifacts: {}",
        fs::read_to_string(fixture.artifacts.join("nowait.stderr")).unwrap_or_default(),
        fixture.artifacts.display(),
    );
    fixture.wait_for_gui();
    let display_name = display
        .env()
        .iter()
        .find(|(name, _)| name == "DISPLAY")
        .expect("owned X11 display")
        .1
        .as_str();
    fixture.assert_graphical_identity(display_name, Some(display_name), "normal-client");
    // An initialized GUI host must still validate later display requests.
    fixture.assert_invalid_display_refused();
    // The client has exited; its native frame must stay usable independently.
    assert_eq!(
        fixture.evaluate("(and (frame-live-p neomacsclient-test-frame) t)"),
        "t"
    );
    assert_eq!(fixture.evaluate("(+ 20 22)"), "42");
    fixture.delete_gui();

    let mut waiting = fixture.open_frame(false, "waiting");
    fixture.wait_for_gui();
    assert!(
        waiting.child.0.try_wait().unwrap().is_none(),
        "waiting client detached before its GUI frame was deleted"
    );
    fixture.delete_gui();
    let status = waiting
        .child
        .wait("waiting client after deletion", &fixture.artifacts);
    assert!(status.success(), "waiting client failed: {status}");

    // A daemon remains a GUI host after its last client window disappears.
    let mut reopened = fixture.open_frame(true, "reopened");
    let status = reopened
        .child
        .wait("reopened GUI client", &fixture.artifacts);
    assert!(status.success(), "reopened GUI request failed: {status}");
    fixture.wait_for_gui();
    fixture.delete_gui();
}

#[test]
fn daemon_display_environment_forwards_paired_icds_without_replacing_canonical_locale() {
    let architecture = match std::env::consts::ARCH {
        "x86" => "i686",
        architecture => architecture,
    };
    let host = format!("/mesa/lvp_icd.{architecture}.json");
    let environment = CanonicalEnvironment::new(
        CanonicalProfile::Tui,
        "/owned-test/home",
        "/owned-test/tmp",
        "/owned-test/workspace",
    )
    .unwrap();
    let mut command = environment.command("not-executed");
    let display = vec![
        ("DISPLAY".to_owned(), "127.0.0.1:123".to_owned()),
        ("XAUTHORITY".to_owned(), "/owned-test/Xauthority".to_owned()),
        ("VK_DRIVER_FILES".to_owned(), host.clone()),
        ("VK_ICD_FILENAMES".to_owned(), host.clone()),
        ("LC_ALL".to_owned(), "incorrect-display-locale".to_owned()),
    ];
    let locale = command
        .get_env("LC_ALL")
        .map(|value| value.map(OsString::from));
    apply_display_environment(&mut command, &display);
    for key in [
        "DISPLAY",
        "XAUTHORITY",
        "VK_DRIVER_FILES",
        "VK_ICD_FILENAMES",
    ] {
        let expected = display.iter().find(|(name, _)| name == key).unwrap();
        assert_eq!(
            command.get_env(key),
            Some(Some(std::ffi::OsStr::new(&expected.1)))
        );
    }
    assert_eq!(
        command
            .get_env("LC_ALL")
            .map(|value| value.map(OsString::from)),
        locale
    );

    let caller = [
        Some(OsString::from(format!("/mesa/intel_icd.json:{host}"))),
        None,
    ];
    let (selected, receipt) = expected_vulkan_environment(&display, caller.clone(), false);
    assert_eq!(selected[0], Some(OsString::from(&host)));
    assert_eq!(selected[0], selected[1]);
    assert_eq!(receipt["caller_list_was_mixed"], true);
    assert_eq!(receipt["caller_list_was_narrowed"], true);
    assert!(
        std::panic::catch_unwind(|| expected_vulkan_environment(&[], caller.clone(), false))
            .is_err(),
        "deleted session wiring must fail even though the daemon could inherit caller ICDs"
    );
    assert_eq!(
        expected_vulkan_environment(&[], caller.clone(), true).0,
        caller
    );
    let no_lavapipe = [
        Some(OsString::from("/mesa/intel_icd.json")),
        Some(OsString::new()),
    ];
    assert_eq!(
        expected_vulkan_environment(&[], no_lavapipe.clone(), false).0,
        no_lavapipe
    );
}

fn identity_artifacts(label: &str) -> neomacs_test_env::TestScratchDir {
    let artifacts = neomacs_test_env::TestScratchDir::new(&format!("gui-neomacsclient-{label}"))
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    artifacts
}

fn owned_display_value(session: &DisplaySession, key: &str) -> String {
    session
        .env()
        .iter()
        .find(|(name, value)| name == key && !value.is_empty())
        .unwrap_or_else(|| panic!("owned session has no {key}"))
        .1
        .clone()
}

pub(crate) fn named_wayland_environment(
    session: &DisplaySession,
) -> (Vec<(String, String)>, String) {
    let name = PathBuf::from(owned_display_value(session, "WAYLAND_DISPLAY"));
    let socket = if name.is_absolute() {
        name
    } else {
        PathBuf::from(owned_display_value(session, "XDG_RUNTIME_DIR")).join(name)
    };
    // The daemon's canonical XDG_RUNTIME_DIR belongs to its server socket, not
    // the compositor. An absolute address preserves both owned namespaces.
    let name = socket
        .to_str()
        .expect("owned Wayland socket path")
        .to_owned();
    let mut environment = session.env().to_vec();
    environment.retain(|(key, _)| {
        !matches!(
            key.as_str(),
            "DISPLAY" | "XAUTHORITY" | "WAYLAND_DISPLAY" | "WAYLAND_SOCKET"
        )
    });
    environment.push(("WAYLAND_DISPLAY".to_owned(), name.clone()));
    (environment, name)
}

#[test]
// Prerequisites: fresh-built editor/client, Xvfb, xauth, xdotool and Vulkan.
fn first_explicit_client_display_matches_the_daemon_frame_and_terminal() {
    let artifacts = identity_artifacts("explicit-client");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-explicit-client-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("start owned X11 display");
    let name = owned_display_value(&display, "DISPLAY");
    let mut fixture = Fixture::new(&display, isolation.path(), artifacts.clone());
    fixture.wait_for_socket();
    fixture.assert_boot_identity();
    let mut client = fixture.open_frame_on_display(&name);
    let status = client
        .child
        .wait("explicit-display GUI client", &fixture.artifacts);
    assert!(status.success(), "explicit-display client failed: {status}");
    fixture.wait_for_gui();
    fixture.assert_graphical_identity(&name, Some(&name), "explicit-client");
    fixture.assert_invalid_display_refused();
}

#[test]
// Prerequisites: fresh-built editor/client, Xvfb, xauth and Vulkan.
fn daemon_direct_nil_display_first_frame_keeps_x_display_name_nil() {
    let artifacts = identity_artifacts("direct-x11");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-direct-x11-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("start owned X11 display");
    let name = owned_display_value(&display, "DISPLAY");
    let mut fixture = Fixture::new(&display, isolation.path(), artifacts.clone());
    fixture.wait_for_socket();
    fixture.create_direct_first_frame();
    // GNU frame.el sets x-display-name back to the nil DISPLAY argument after
    // first-frame initialization; the new frame still names its connection.
    fixture.assert_graphical_identity(&name, None, "direct-x11");
}

/// `(FAMILY HEIGHT CHAR-WIDTH CHAR-HEIGHT FONT)` of FRAME after a redisplay,
/// which is when the default face is realized from the frame's font again.
fn default_font_observation(fixture: &Fixture<'_>, frame: &str) -> String {
    fixture.evaluate(&format!(
        "(let ((frame {frame})) \
           (redisplay t) \
           (list (face-attribute 'default :family frame) \
                 (face-attribute 'default :height frame) \
                 (frame-char-width frame) \
                 (frame-char-height frame) \
                 (frame-parameter frame 'font)))"
    ))
}

#[test]
// Prerequisites: fresh-built editor/client, Xvfb, xauth and Vulkan.
//
// GNU `Finternal_merge_in_global_face` (`src/xfaces.c`) realizes the merged
// `default` face on the new frame and, when the global face specifies a font
// attribute, sets the frame's `font` parameter to that face's font. An init
// file that sets the `default` face before any graphical frame exists must
// therefore decide the font of the daemon's first frame, the one made while
// the initial terminal frame is selected, exactly as it decides every later
// frame's.
fn first_daemon_frame_takes_its_font_from_the_global_default_face() {
    // A family the other GUI tests already require, distinct from the
    // platform default the first frame opens with.
    const FAMILY: &str = "DejaVu Serif";
    let artifacts = identity_artifacts("first-frame-default-font");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-first-font-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("start owned X11 display");
    let mut fixture = Fixture::new(&display, isolation.path(), artifacts.clone());
    fixture.wait_for_socket();
    assert_eq!(
        fixture.evaluate(&format!(
            "(progn (set-face-attribute 'default nil :family \"{FAMILY}\" :height 110) \
                    (set-face-attribute 'default nil :height 200) \
                    t)"
        )),
        "t"
    );
    fixture.create_direct_first_frame();
    assert_eq!(
        fixture.evaluate("(progn (setq first-font-frame neomacsclient-test-frame) t)"),
        "t"
    );
    let first = default_font_observation(&fixture, "first-font-frame");
    fs::write(artifacts.join("first-frame-font.el"), &first).unwrap();
    assert_eq!(
        fixture
            .evaluate("(progn (setq second-font-frame (make-frame '((window-system . neo)))) t)"),
        "t"
    );
    let second = default_font_observation(&fixture, "second-font-frame");
    fs::write(artifacts.join("second-frame-font.el"), &second).unwrap();
    assert_eq!(
        fixture.evaluate(&format!(
            "(let ((family (face-attribute 'default :family first-font-frame)) \
                   (height (face-attribute 'default :height first-font-frame)) \
                   (font (frame-parameter first-font-frame 'font))) \
               (and (equal family \"{FAMILY}\") \
                    (<= 195 height 205) \
                    (stringp font) \
                    (string-search \"{FAMILY}\" font) \
                    t))"
        )),
        "t",
        "the first frame must use the global default face's family and height; \
         first frame: {first}; second frame: {second}; artifacts: {}",
        fixture.artifacts.display()
    );
    assert_eq!(
        first,
        second,
        "the first frame and a later frame must agree; artifacts: {}",
        fixture.artifacts.display()
    );

    // A `font` frame parameter still wins: `face-set-after-frame-default`
    // applies frame parameters after the global merge.
    assert_eq!(
        fixture.evaluate(
            "(progn (setq explicit-font-frame \
                      (make-frame '((window-system . neo) (font . \"DejaVu Sans-15\")))) \
                    t)"
        ),
        "t"
    );
    let explicit = default_font_observation(&fixture, "explicit-font-frame");
    assert_eq!(
        fixture.evaluate(
            "(list (face-attribute 'default :family explicit-font-frame) \
                   (frame-parameter explicit-font-frame 'font-parameter))"
        ),
        "(\"DejaVu Sans\" \"DejaVu Sans-15\")",
        "an explicit font parameter must override the global default face; \
         observed: {explicit}; artifacts: {}",
        fixture.artifacts.display()
    );
}

/// A daemon on DISPLAY whose global `default` face SETUP changed before any
/// graphical frame existed, with its first graphical frame in
/// `first-font-frame` and a later one in `second-font-frame`.
fn daemon_frames_after_default_face_setup<'a>(
    display: &'a DisplaySession,
    isolation: &Path,
    artifacts: neomacs_test_env::TestScratchDir,
    setup: &str,
) -> Fixture<'a> {
    let mut fixture = Fixture::new(display, isolation, artifacts);
    fixture.wait_for_socket();
    assert_eq!(fixture.evaluate(&format!("(progn {setup} t)")), "t");
    fixture.create_direct_first_frame();
    assert_eq!(
        fixture.evaluate(
            "(progn (setq first-font-frame neomacsclient-test-frame) \
                    (redisplay t) \
                    (setq second-font-frame (make-frame '((window-system . neo)))) \
                    t)"
        ),
        "t"
    );
    fixture
}

#[test]
// Prerequisites: fresh-built editor/client, Xvfb, xauth and Vulkan.
//
// A global `default` face that specifies only a height is a font attribute
// too (`src/xfaces.c:4371-4377`): the first frame reopens the family it was
// created with at that height. GNU Emacs 31.1 on Xvfb at 96 dpi gives
// `("DejaVu Sans Mono" 204 16 33 ...)` for both frames.
fn first_daemon_frame_takes_a_height_only_global_default_face() {
    let artifacts = identity_artifacts("first-frame-default-height");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-first-height-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("start owned X11 display");
    let fixture = daemon_frames_after_default_face_setup(
        &display,
        isolation.path(),
        artifacts.clone(),
        "(set-face-attribute 'default nil :height 200)",
    );
    let first = default_font_observation(&fixture, "first-font-frame");
    let second = default_font_observation(&fixture, "second-font-frame");
    assert_eq!(
        fixture.evaluate(
            "(let ((family (face-attribute 'default :family first-font-frame)) \
                   (font (frame-parameter first-font-frame 'font))) \
               (and (<= 195 (face-attribute 'default :height first-font-frame) 205) \
                    (stringp font) \
                    (string-search family font) \
                    t))"
        ),
        "t",
        "the first frame must open its family at the global height; \
         first frame: {first}; second frame: {second}; artifacts: {}",
        fixture.artifacts.display()
    );
    assert_eq!(
        first,
        second,
        "the first frame and a later frame must agree; artifacts: {}",
        fixture.artifacts.display()
    );
}

#[test]
// Prerequisites: fresh-built editor/client, Xvfb, xauth and Vulkan.
//
// A global `default` face naming a family that is not installed signals
// nothing: the font backend opens its substitute at the requested height, on
// the first frame as on later ones, and the face then reports the family
// that was opened. GNU Emacs 31.1 with the same fonts gives the substitute's
// family and height 204 for both frames.
fn first_daemon_frame_substitutes_for_an_absent_global_default_family() {
    const ABSENT: &str = "No Such Family Xyzzy";
    let artifacts = identity_artifacts("first-frame-absent-family");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-first-absent-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("start owned X11 display");
    let fixture = daemon_frames_after_default_face_setup(
        &display,
        isolation.path(),
        artifacts.clone(),
        &format!("(set-face-attribute 'default nil :family \"{ABSENT}\" :height 200)"),
    );
    let first = default_font_observation(&fixture, "first-font-frame");
    let second = default_font_observation(&fixture, "second-font-frame");
    assert_eq!(
        fixture.evaluate(&format!(
            "(let ((family (face-attribute 'default :family first-font-frame)) \
                   (font (frame-parameter first-font-frame 'font))) \
               (and (stringp family) \
                    (not (equal family \"{ABSENT}\")) \
                    (<= 195 (face-attribute 'default :height first-font-frame) 205) \
                    (stringp font) \
                    (string-search family font) \
                    t))"
        )),
        "t",
        "the first frame must open a substitute at the global height; \
         first frame: {first}; second frame: {second}; artifacts: {}",
        fixture.artifacts.display()
    );
    assert_eq!(
        first,
        second,
        "the first frame and a later frame must agree; artifacts: {}",
        fixture.artifacts.display()
    );
    assert_eq!(
        default_font_observation(&fixture, "first-font-frame"),
        first,
        "another redisplay must not change the first frame's font; artifacts: {}",
        fixture.artifacts.display()
    );
    assert_eq!(fixture.evaluate("(+ 20 22)"), "42");
}

#[test]
// Prerequisites: fresh-built editor/client, Xvfb, xauth and Vulkan.
//
// `x-create-frame-with-faces` runs the same merge for a child frame. GNU
// Emacs 31.1 gives the child the font of its parent, here the daemon's first
// frame, and the size the parameters asked for.
fn child_of_the_first_daemon_frame_takes_the_global_default_face_font() {
    let artifacts = identity_artifacts("first-frame-child-font");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-first-child-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("start owned X11 display");
    let fixture = daemon_frames_after_default_face_setup(
        &display,
        isolation.path(),
        artifacts.clone(),
        "(set-face-attribute 'default nil :family \"DejaVu Serif\" :height 200)",
    );
    let parent = default_font_observation(&fixture, "first-font-frame");
    assert_eq!(
        fixture.evaluate(
            "(progn (setq child-font-frame \
                      (make-frame (list '(window-system . neo) \
                                        (cons 'parent-frame first-font-frame) \
                                        '(width . 20) '(height . 5)))) \
                    (list (frame-width child-font-frame) \
                          (frame-height child-font-frame) \
                          (eq (frame-parent child-font-frame) first-font-frame)))"
        ),
        "(20 5 t)"
    );
    let child = default_font_observation(&fixture, "child-font-frame");
    assert_eq!(
        fixture.evaluate("(face-attribute 'default :family child-font-frame)"),
        "\"DejaVu Serif\"",
        "the child must use the global default face's family; \
         parent: {parent}; child: {child}; artifacts: {}",
        fixture.artifacts.display()
    );
    assert_eq!(
        child,
        parent,
        "a child frame and its parent must agree; artifacts: {}",
        fixture.artifacts.display()
    );
    assert_eq!(
        default_font_observation(&fixture, "first-font-frame"),
        parent,
        "making the child must not change the parent's font; artifacts: {}",
        fixture.artifacts.display()
    );
}

#[test]
// Prerequisites: fresh-built editor/client, owned Xvfb and Weston, and Vulkan.
fn daemon_direct_nil_display_prefers_wayland_when_both_owned_displays_exist() {
    let artifacts = identity_artifacts("direct-both");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-direct-both-").unwrap();
    let x11 = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(artifacts.join("x11"))
        .expect("start owned X11 display");
    let wayland = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(artifacts.join("wayland"))
        .expect("start owned Wayland display");
    let (mut environment, name) = named_wayland_environment(&wayland);
    for key in ["DISPLAY", "XAUTHORITY"] {
        environment.push((key.to_owned(), owned_display_value(&x11, key)));
    }
    let mut fixture = Fixture::with_display_environment(
        &wayland,
        isolation.path(),
        artifacts.clone(),
        environment,
        DisplaySelection::FromEnvironment,
        None,
    );
    fixture.wait_for_socket();
    fixture.assert_unforced_daemon_environment();
    fixture.create_direct_first_frame();
    fixture.assert_graphical_identity(&name, None, "direct-both");
    assert_ne!(name, owned_display_value(&x11, "DISPLAY"));
}

#[test]
// Prerequisites: fresh-built editor/client, an owned Weston and Vulkan.
fn daemon_direct_nil_display_recomputes_the_environment_after_a_refused_name() {
    let artifacts = identity_artifacts("direct-retry");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-direct-retry-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(&artifacts)
        .expect("start owned Wayland display");
    let (environment, name) = named_wayland_environment(&display);
    let mut fixture = Fixture::with_display_environment(
        &display,
        isolation.path(),
        artifacts.clone(),
        environment,
        DisplaySelection::FromEnvironment,
        None,
    );
    fixture.wait_for_socket();
    fixture.assert_boot_identity();
    fixture.assert_eval_data(
        r#"(let ((process-environment (copy-sequence process-environment)))
              (setenv "WAYLAND_DISPLAY" "neomacs-rejected-retry-display")
              (setenv "DISPLAY" nil)
              (condition-case err
                  (progn (make-frame '((window-system . neo))) 'unexpected-frame)
                (error (list err neomacs-initialized
                             (get 'neo 'window-system-initialized)))))"#,
        "((error \"Display neomacs-rejected-retry-display can’t be opened\") nil nil)",
        "direct-retry-refused-name-error-and-initialization",
    );
    assert_eq!(
        fixture.evaluate("(list x-display-name neomacs-initialized)"),
        "(\"neomacs-rejected-retry-display\" nil)",
        "the refused attempt leaves a name that must not shadow the restored environment"
    );
    assert_eq!(
        fixture.evaluate(
            "(progn (setq neomacsclient-test-frame \
              (make-frame '((window-system . neo)))) t)"
        ),
        "t"
    );
    fixture.wait_for("visible direct GUI frame after refusal", |fixture| {
        fixture.evaluate(FIND_VISIBLE_GUI) == "t"
    });
    fixture.assert_graphical_identity(&name, None, "direct-retry");
    fixture.assert_eval_data(
        "(list neomacs-initialized (get 'neo 'window-system-initialized))",
        "(t t)",
        "direct-retry-successful-initialization",
    );
}

#[test]
// Prerequisites: fresh-built editor/client, Xvfb, xauth and Vulkan.
fn daemon_direct_nil_display_ignores_an_empty_wayland_name_before_owned_x11() {
    let artifacts = identity_artifacts("direct-empty-wayland");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-direct-empty-wayland-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("start owned X11 display");
    let name = owned_display_value(&display, "DISPLAY");
    let mut environment = display.env().to_vec();
    // Empty WAYLAND_DISPLAY is intentional; no inherited WAYLAND_SOCKET may
    // turn this into an anonymous native connection instead of X11 fallback.
    environment.retain(|(key, _)| key != "WAYLAND_DISPLAY" && key != "WAYLAND_SOCKET");
    environment.push(("WAYLAND_DISPLAY".to_owned(), String::new()));
    let mut fixture = Fixture::with_display_environment(
        &display,
        isolation.path(),
        artifacts.clone(),
        environment,
        DisplaySelection::FromEnvironment,
        None,
    );
    fixture.wait_for_socket();
    fixture.assert_unforced_daemon_environment();
    fixture.create_direct_first_frame();
    fixture.assert_graphical_identity(&name, None, "direct-empty-wayland");
}

#[test]
// Prerequisites: fresh-built editor/client, an owned Weston and Vulkan.
fn anonymous_daemon_direct_frame_refuses_a_missing_name_with_a_live_wayland_socket() {
    let artifacts = identity_artifacts("direct-anonymous");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-direct-anonymous-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(&artifacts)
        .expect("start owned Wayland display");
    let (mut environment, address) = named_wayland_environment(&display);
    let socket = UnixStream::connect(&address).expect("connect a real owned Wayland socket");
    let fd = socket.as_raw_fd();
    let endpoint = fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
    assert!(endpoint.to_string_lossy().starts_with("socket:["));
    environment.retain(|(key, _)| key != "WAYLAND_DISPLAY");
    environment.push(("WAYLAND_DISPLAY".to_owned(), String::new()));
    environment.push(("WAYLAND_SOCKET".to_owned(), fd.to_string()));
    let mut fixture = Fixture::with_display_environment(
        &display,
        isolation.path(),
        artifacts.clone(),
        environment,
        DisplaySelection::FromEnvironment,
        Some(socket.as_fd()),
    );
    fixture.wait_for_socket();
    fixture.assert_unforced_daemon_environment();
    fixture.assert_boot_identity();
    let inherited_endpoint = fs::read_dir(format!("/proc/{}/fd", fixture.daemon.0.id()))
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| fs::read_link(entry.path()).ok())
        .any(|link| link == endpoint);
    assert!(
        inherited_endpoint,
        "daemon did not retain the real inherited socket"
    );
    let socket_hygiene = fixture.evaluate(
        r#"(let ((socket-entry-present nil))
          (dolist (entry process-environment)
            (when (or (equal entry "WAYLAND_SOCKET")
                      (string-prefix-p "WAYLAND_SOCKET=" entry))
              (setq socket-entry-present t)))
          (list (getenv "WAYLAND_SOCKET") socket-entry-present x-display-name))"#,
    );
    fs::write(
        fixture.artifacts.join("anonymous-socket-hygiene.el"),
        &socket_hygiene,
    )
    .unwrap();
    assert_eq!(
        socket_hygiene, "(nil nil nil)",
        "a consumed transport descriptor must not leak into Lisp environment or display names"
    );
    assert_eq!(
        fixture.evaluate("(list (getenv \"DISPLAY\") (getenv \"WAYLAND_DISPLAY\"))"),
        "(nil \"\")"
    );
    let before = fixture.evaluate("(length (frame-list))");
    let observed = fixture.evaluate(
        r#"(condition-case err
        (progn (make-frame '((window-system . neo))) 'unexpected-frame)
      (error (error-message-string err)))"#,
    );
    fs::write(
        fixture.artifacts.join("anonymous-direct-refusal.el"),
        &observed,
    )
    .unwrap();
    assert_eq!(
        observed, "\"Please specify display\"",
        "an unnamed inherited connection must not manufacture a display alias"
    );
    assert_eq!(fixture.evaluate("(length (frame-list))"), before);
    fixture.assert_boot_identity();
    // Only an explicit caller argument may name the anonymous connection. A
    // successful real frame proves that the earlier refusal was about a name,
    // rather than a daemon that never registered its supplied native host.
    assert_eq!(
        fixture.evaluate(
            r#"(progn
          (setq neomacsclient-test-frame
                (make-frame-on-display "wayland" '((window-system . neo))))
          t)"#,
        ),
        "t"
    );
    fixture.wait_for(
        "anonymous host explicit-display positive control",
        |fixture| fixture.evaluate(FIND_VISIBLE_GUI) == "t",
    );
    fixture.assert_graphical_identity("wayland", Some("wayland"), "anonymous-explicit-control");
    fs::write(
        fixture.artifacts.join("inherited-wayland-socket.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "parent_endpoint": endpoint.to_string_lossy(),
            "same_socket_present_in_daemon": inherited_endpoint,
            "Lisp_environment_hygiene": socket_hygiene,
            "native_host_registration_proven": true,
            "proof": "Explicit literal wayland created a visible real GUI frame with matching terminal and frame identity",
        })).unwrap(),
    ).unwrap();
}

fn assert_invalid_wayland_descriptor_is_not_a_native_host(
    display: Option<&DisplaySession>,
    artifacts: neomacs_test_env::TestScratchDir,
    wayland_name: Option<String>,
) {
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-invalid-wayland-fd-").unwrap();
    let no_display = DisplaySession::current_desktop();
    let session = display.unwrap_or(&no_display);
    let path = artifacts.join("regular-file-not-wayland");
    fs::write(&path, b"a regular file is not a Wayland transport\n").unwrap();
    let descriptor = File::open(&path).unwrap();
    let fd = descriptor.as_raw_fd();
    let original = descriptor.metadata().unwrap();
    assert!(original.is_file());
    // Only an explicitly owned display may contribute graphics variables.
    // The no-display case does not consult the placeholder session environment.
    let mut environment = display
        .map(|owned| owned.env().to_vec())
        .unwrap_or_default();
    environment.retain(|(key, _)| key != "WAYLAND_DISPLAY" && key != "WAYLAND_SOCKET");
    environment.push((
        "WAYLAND_DISPLAY".to_owned(),
        wayland_name.clone().unwrap_or_default(),
    ));
    environment.push(("WAYLAND_SOCKET".to_owned(), fd.to_string()));
    let mut fixture = Fixture::with_display_environment(
        session,
        isolation.path(),
        artifacts.clone(),
        environment,
        DisplaySelection::FromEnvironment,
        Some(descriptor.as_fd()),
    );
    fixture.wait_for_socket();
    fixture.assert_unforced_daemon_environment();
    fixture.assert_boot_identity();
    let child_fd = PathBuf::from(format!("/proc/{}/fd/{fd}", fixture.daemon.0.id()));
    let inherited = fs::metadata(&child_fd).expect("invalid descriptor must remain open in daemon");
    assert!(inherited.is_file());
    assert_eq!(
        (inherited.dev(), inherited.ino()),
        (original.dev(), original.ino()),
        "producer precheck must not consume or replace an invalid descriptor"
    );
    let observed = fixture.evaluate(
        r#"(let (socket-entries)
        (dolist (entry process-environment)
          (when (or (equal entry "WAYLAND_SOCKET")
                    (string-prefix-p "WAYLAND_SOCKET=" entry))
            (push entry socket-entries)))
        (list (getenv "WAYLAND_SOCKET") socket-entries x-display-name))"#,
    );
    let value = serde_json::to_string(&fd.to_string()).unwrap();
    let entry = serde_json::to_string(&format!("WAYLAND_SOCKET={fd}")).unwrap();
    assert_eq!(
        observed,
        format!("({value} ({entry}) nil)"),
        "an invalid descriptor must remain in the Lisp environment for diagnosis"
    );
    fs::write(
        fixture.artifacts.join("invalid-socket-environment.el"),
        &observed,
    )
    .unwrap();
    assert_eq!(
        fixture.evaluate(
            "(list (length (frame-list)) \
               (mapcar #'terminal-live-p (terminal-list)) \
               (mapcar (lambda (frame) (and (display-graphic-p frame) t)) (frame-list)))"
        ),
        "(1 (t) (nil))",
        "invalid transport must not admit a graphical terminal or frame"
    );
    fixture.wait_for("invalid WAYLAND_SOCKET warning", |fixture| {
        ["daemon.stderr", "daemon.log"].iter().any(|name| {
            let text = fs::read_to_string(fixture.artifacts.join(name)).unwrap_or_default();
            text.contains("daemon continuing without graphical hosting")
                && text.contains("WAYLAND_SOCKET")
        })
    });
    let before = fixture.evaluate("(length (frame-list))");
    let requested = wayland_name
        .or_else(|| display.map(|session| owned_display_value(session, "DISPLAY")))
        .unwrap_or_else(|| "wayland".to_owned());
    let form = format!(
        "(condition-case err \
           (progn (make-frame-on-display {} '((window-system . neo))) 'unexpected-frame) \
           (error (setq neomacsclient-test-refusal-error err) (car err)))",
        serde_json::to_string(&requested).unwrap(),
    );
    fixture.assert_eval_data(
        &form,
        "cl-no-applicable-method",
        "invalid-explicit-display-refusal-class",
    );
    fixture.evaluate("neomacsclient-test-refusal-error");
    let refusal_error = fs::read(fixture.artifacts.join("eval.stdout")).unwrap();
    fs::write(
        fixture
            .artifacts
            .join("invalid-explicit-display-refusal-error.el"),
        &refusal_error,
    )
    .unwrap();
    assert_eq!(fixture.evaluate("(length (frame-list))"), before);
    fixture.assert_eval_data(
        "(list x-display-name (get 'neo 'window-system-initialized) \
           initial-window-system (window-system) (terminal-name) \
           (mapcar #'terminal-live-p (terminal-list)) \
           (mapcar (lambda (frame) (and (display-graphic-p frame) t)) (frame-list)))",
        &format!(
            "({} t nil nil \"initial_terminal\" (t) (nil))",
            serde_json::to_string(&requested).unwrap(),
        ),
        "invalid-post-refusal-terminal-and-frame-identity",
    );
    fixture.evaluate("x-display-name");
    let post_x_display_name = fs::read_to_string(fixture.artifacts.join("eval.stdout")).unwrap();
    fs::write(
        fixture
            .artifacts
            .join("invalid-post-refusal-x-display-name.el"),
        &post_x_display_name,
    )
    .unwrap();
    let post_environment = fixture.assert_eval_data(
        r#"(let (socket-entries)
        (dolist (entry process-environment)
          (when (or (equal entry "WAYLAND_SOCKET")
                    (string-prefix-p "WAYLAND_SOCKET=" entry))
            (push entry socket-entries)))
        (list (getenv "WAYLAND_SOCKET") socket-entries))"#,
        &format!("({value} ({entry}))"),
        "invalid-post-refusal-socket-environment",
    );
    let after = fs::metadata(&child_fd).expect("invalid descriptor must still be owned by daemon");
    assert_eq!((after.dev(), after.ino()), (original.dev(), original.ino()));
    fs::write(
        fixture.artifacts.join("invalid-wayland-descriptor.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "numeric_fd": fd,
            "regular_file": path,
            "same_regular_file_inode_retained": true,
            "device": after.dev(),
            "inode": after.ino(),
            "Lisp_environment": observed,
            "post_refusal_Lisp_environment": post_environment,
            "post_refusal_x_display_name_raw": post_x_display_name,
            "explicit_display_refused": requested,
            "refusal_error_class": "cl-no-applicable-method",
            "full_refusal_error_raw_artifact": "invalid-explicit-display-refusal-error.el",
            "graphical_fallback_admitted": false,
            "required_warning_fragments_in_one_file": [
                "daemon continuing without graphical hosting", "WAYLAND_SOCKET"
            ],
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
// A real daemon inherits a real regular-file descriptor, with no display name.
fn daemon_preserves_an_invalid_wayland_descriptor_without_admitting_a_native_host() {
    assert_invalid_wayland_descriptor_is_not_a_native_host(
        None,
        identity_artifacts("invalid-wayland-fd-no-display"),
        None,
    );
}

#[test]
// Prerequisites: fresh-built editor/client, Xvfb and xauth. The usable X server
// must not conceal an invalid supplied Wayland transport through fallback.
fn daemon_invalid_wayland_descriptor_does_not_fall_back_to_owned_x11() {
    let artifacts = identity_artifacts("invalid-wayland-fd-with-x11");
    let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(artifacts.join("x11"))
        .expect("start owned X11 display");
    assert_invalid_wayland_descriptor_is_not_a_native_host(Some(&display), artifacts.clone(), None);
}

#[test]
// A Wayland name must not bypass validation of the transport the connection
// consumer reads first, or it can consume an unrelated inherited descriptor.
fn daemon_invalid_wayland_descriptor_does_not_use_an_owned_wayland_name() {
    let artifacts = identity_artifacts("invalid-wayland-fd-with-wayland");
    let display = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(artifacts.join("wayland"))
        .expect("start owned Wayland display");
    let (_, name) = named_wayland_environment(&display);
    assert_invalid_wayland_descriptor_is_not_a_native_host(
        Some(&display),
        artifacts.clone(),
        Some(name),
    );
}

#[test]
// Prerequisites: fresh-built editor/client, Weston and Vulkan.
//
// GNU `xg_frame_resized` (`src/gtkutil.c` 1144-1171) publishes a configured
// size that differs from the size Emacs assumes. PGTK `size_allocate`
// (`src/pgtkterm.c` 5118-5131) uses the same rule. Weston's kiosk shell
// configures the first toplevel at the 1280x800 output. The resize below is
// queued because this is the first GPU startup: `make-frame` and
// `set-frame-size` run before the renderer is ready, and the compositor keeps
// the output size when that resize arrives.
fn daemon_frame_publishes_a_configured_size_emacs_does_not_assume() {
    let artifacts = identity_artifacts("configured-size-emacs-does-not-assume");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-configured-size-").unwrap();
    let display = neomacs_infra::display::start_weston_with_desktop(
        &artifacts.join("wayland"),
        neomacs_infra::display::WaylandOutput::Standard,
        neomacs_infra::display::WestonDesktop::Kiosk,
    )
    .expect("start owned kiosk Wayland display");
    let (environment, _) = named_wayland_environment(&display);
    let mut fixture = Fixture::with_display_environment(
        &display,
        isolation.path(),
        artifacts.clone(),
        environment,
        DisplaySelection::FromEnvironment,
        None,
    );
    fixture.wait_for_socket();
    // The resize is queued before the renderer is ready.
    assert_eq!(
        fixture.evaluate(
            "(progn (setq chosen-size-frame (make-frame '((visibility . t) \
                                                          (window-system . neo)))) \
                    (set-frame-size chosen-size-frame 80 24) t)"
        ),
        "t"
    );
    // WaylandOutput::Standard is a 1280x800 output, which kiosk-shell fills.
    // The poll shares this cap with each client eval, so a hung eval cannot
    // run out the 45s helper after the cap has expired.
    let mut observed = String::new();
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
    while !deadline.is_expired() {
        observed = fixture.evaluate_within(
            "(list (frame-outer-width chosen-size-frame) \
                   (frame-outer-height chosen-size-frame))",
            &deadline,
        );
        if observed == "(1280 800)" {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "the frame must take the 1280x800 its window was created at; \
         Emacs reports {observed}; artifacts: {}",
        fixture.artifacts.display()
    );
}

/// Read the render thread's `scene_commits` counter from the daemon's
/// diagnostics server.
fn scene_commits(port: u16) -> Option<u64> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream
        .write_all(b"GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    let (_, body) = response.split_once("\r\n\r\n")?;
    serde_json::from_str::<serde_json::Value>(body).ok()?["frame"]["scene_commits"].as_u64()
}

#[test]
// Prerequisites: fresh-built editor/client, Weston and Vulkan.
//
// #434: a compositor hosted in the Emacs process (EWM) starts after the
// daemon, so the daemon's WAYLAND_DISPLAY names a socket that does not exist
// yet. The daemon must keep its one winit event loop through startup, open
// the connection when the first graphical frame is asked for, send frames to
// the render thread, and reuse that connection for every later frame.
//
// This follows EWM's calls: a relative `wayland-N` name under
// XDG_RUNTIME_DIR, `setenv` of that name once the compositor is up, the first
// frame made from a process filter (EWM makes frames from the filter of the
// pipe its compositor writes events to; a subprocess's filter stands in for
// it), then a plain frame and one naming the display explicitly.
fn daemon_opens_a_wayland_display_that_starts_after_it() {
    const NAME: &str = "wayland-late";
    let artifacts = identity_artifacts("late-wayland");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-late-wayland-").unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("reserve a diagnostics port")
        .port();
    // No display exists while the daemon starts, so it has no session to own.
    let no_display = DisplaySession::current_desktop();
    // EWM sets WAYLAND_DISPLAY in the process environment from inside Emacs
    // once its compositor is up. The harness cannot change a running
    // daemon's environment, so the name is set from the start, naming a
    // socket that does not exist yet; that is the state the daemon sees.
    let mut fixture = Fixture::spawn(
        &no_display,
        isolation.path(),
        artifacts.clone(),
        vec![("WAYLAND_DISPLAY".to_owned(), NAME.to_owned())],
        DisplaySelection::FromEnvironment,
        None,
        DaemonStartup {
            environment: &[("NEOMACS_DIAGNOSTICS_PORT", port.to_string())],
            ..DaemonStartup::default()
        },
    );
    fixture.wait_for_socket();
    fixture.assert_boot_identity();

    // The compositor starts after the daemon and appears at that name.
    let weston = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(artifacts.join("wayland"))
        .expect("start owned Wayland display");
    let (_, weston_socket) = named_wayland_environment(&weston);
    std::os::unix::fs::symlink(&weston_socket, fixture.runtime.join(NAME))
        .expect("publish the compositor at the daemon's WAYLAND_DISPLAY");

    // EWM's environment event, then its first frame from the event filter.
    assert_eq!(
        fixture.evaluate(&format!(
            "(progn (setenv \"WAYLAND_DISPLAY\" \"{NAME}\") \
               (setq late-frames nil) \
               (make-process :name \"late-events\" :noquery t \
                             :command '(\"printf\" \"output-detected\") \
                             :filter (lambda (_process _output) \
                                       (push (make-frame '((visibility . t) \
                                                           (window-system . neo))) \
                                             late-frames))) \
               t)"
        )),
        "t"
    );
    fixture.wait_for("the frame made from the process filter", |fixture| {
        fixture.evaluate("(length late-frames)") == "1"
    });
    for frame in [
        "(make-frame '((visibility . t) (window-system . neo)))".to_owned(),
        format!("(make-frame '((window-system . neo) (display . \"{NAME}\")))"),
    ] {
        assert_eq!(
            fixture.evaluate(&format!("(progn (push {frame} late-frames) t)")),
            "t"
        );
    }
    assert_eq!(
        fixture.evaluate(
            "(seq-count (lambda (frame) (and (frame-live-p frame) \
                                             (eq (window-system frame) 'neo))) \
                        late-frames)"
        ),
        "3"
    );
    fixture.wait_for("visible late GUI frame", |fixture| {
        fixture.evaluate(FIND_VISIBLE_GUI) == "t"
    });
    // A visible frame alone is not enough: the window is created whether or
    // not redisplay publishes to it. Frames must reach the render thread.
    //
    // `scene_commits` answers `None` for a refused connection as well as for a
    // render thread that has committed nothing, so name both causes rather
    // than report a diagnostics-port failure as a redisplay failure.
    fixture.wait_for(
        "a scene committed on the late connection, or its diagnostics server \
         unreachable",
        |_| scene_commits(port).is_some_and(|commits| commits > 0),
    );
    let log = fs::read_to_string(fixture.artifacts.join("daemon.log")).unwrap();
    assert_eq!(
        log.matches("opening a late graphical connection").count(),
        1,
        "every frame after the first reuses the late connection; artifacts: {}",
        fixture.artifacts.display()
    );
}

#[test]
// Prerequisites: fresh-built editor/client, Weston and Vulkan.
//
// A compositor that picks a frame's size at its first configure, as EWM and
// weston's kiosk shell do, creates the native window at that size rather than
// the one Lisp asked for. A resize Lisp queued before the renderer was ready
// is then never acknowledged, because the compositor keeps the size it chose.
// Lisp must still learn the size the window was created at, or the frame
// stays at its requested size and draws into part of the window.
fn late_wayland_frame_takes_the_size_the_compositor_dictates() {
    const NAME: &str = "wayland-kiosk";
    let artifacts = identity_artifacts("late-wayland-kiosk");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-late-kiosk-").unwrap();
    let no_display = DisplaySession::current_desktop();
    let mut fixture = Fixture::spawn(
        &no_display,
        isolation.path(),
        artifacts.clone(),
        vec![("WAYLAND_DISPLAY".to_owned(), NAME.to_owned())],
        DisplaySelection::FromEnvironment,
        None,
        DaemonStartup::default(),
    );
    fixture.wait_for_socket();
    let weston = neomacs_infra::display::start_weston_with_desktop(
        &artifacts.join("wayland"),
        neomacs_infra::display::WaylandOutput::Standard,
        neomacs_infra::display::WestonDesktop::Kiosk,
    )
    .expect("start owned kiosk Wayland display");
    let (_, weston_socket) = named_wayland_environment(&weston);
    std::os::unix::fs::symlink(&weston_socket, fixture.runtime.join(NAME))
        .expect("publish the compositor at the daemon's WAYLAND_DISPLAY");

    // The resize is queued before the renderer is ready, as EWM's frame
    // setup is while the compositor has not configured the window yet.
    assert_eq!(
        fixture.evaluate(&format!(
            "(progn (setenv \"WAYLAND_DISPLAY\" \"{NAME}\") \
               (setq kiosk-frame (make-frame '((visibility . t) \
                                               (window-system . neo)))) \
               (set-frame-size kiosk-frame 80 24) t)"
        )),
        "t"
    );
    // WaylandOutput::Standard is a 1280x800 output, which kiosk-shell fills.
    let mut observed = String::new();
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
    while !deadline.is_expired() {
        observed = fixture
            .evaluate("(list (frame-outer-width kiosk-frame) (frame-outer-height kiosk-frame))");
        if observed == "(1280 800)" {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "the frame must take the 1280x800 the compositor created its window at; \
         Lisp reports {observed}; artifacts: {}",
        fixture.artifacts.display()
    );
}

#[test]
// Prerequisites: fresh-built editor/client, Weston and Vulkan.
//
// EWM sends a new frame's first configure only after Lisp has placed the
// frame, and Lisp places it from the filter of EWM's event pipe. A frame-size
// request made right after make-frame used to wait up to 5s for the renderer,
// which cannot start until the compositor configures the window, so the two
// waited on each other until the timeout. Here weston is stopped once the
// connection is open and a process filter resumes it, which is the same
// dependency: the window can be configured only after Lisp runs a filter.
fn late_wayland_frame_does_not_wait_for_a_compositor_that_waits_for_lisp() {
    const NAME: &str = "wayland-placed";
    let artifacts = identity_artifacts("late-wayland-placed");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-late-placed-").unwrap();
    let no_display = DisplaySession::current_desktop();
    let mut fixture = Fixture::spawn(
        &no_display,
        isolation.path(),
        artifacts.clone(),
        vec![("WAYLAND_DISPLAY".to_owned(), NAME.to_owned())],
        DisplaySelection::FromEnvironment,
        None,
        DaemonStartup::default(),
    );
    fixture.wait_for_socket();
    let weston = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(artifacts.join("wayland"))
        .expect("start owned Wayland display");
    let weston_pid = weston.pid().expect("owned weston process");
    let (_, weston_socket) = named_wayland_environment(&weston);
    std::os::unix::fs::symlink(&weston_socket, fixture.runtime.join(NAME))
        .expect("publish the compositor at the daemon's WAYLAND_DISPLAY");
    assert_eq!(
        fixture.evaluate(&format!(
            "(progn (setenv \"WAYLAND_DISPLAY\" \"{NAME}\") \
               (and (x-open-connection \"{NAME}\") t) t)"
        )),
        "t"
    );

    // From here the compositor configures nothing until the Lisp filter
    // resumes it. Ensure SIGCONT is always sent on teardown/panic without
    // hiding a broken Lisp filter on the passing path.
    struct ResumeWestonOnDrop(libc::pid_t);
    impl Drop for ResumeWestonOnDrop {
        fn drop(&mut self) {
            // SAFETY: kill(2) on the owned weston child's pid has no memory effects.
            let _ = unsafe { libc::kill(self.0, libc::SIGCONT) };
        }
    }
    let _resume_guard = ResumeWestonOnDrop(weston_pid as libc::pid_t);
    // SAFETY: kill(2) on the owned weston child's pid has no memory effects.
    assert_eq!(
        unsafe { libc::kill(weston_pid as libc::pid_t, libc::SIGSTOP) },
        0,
        "stop weston"
    );
    let placed = fixture.evaluate(&format!(
        "(progn (setq placed-resumed nil) \
                (make-process :name \"placement\" :noquery t \
                              :command '(\"printf\" \"placed\") \
                              :filter (lambda (_process _output) \
                                        (setq placed-resumed t) \
                                        (signal-process {weston_pid} 'SIGCONT))) \
           (let ((start (float-time))) \
             (setq placed-frame (make-frame '((visibility . t) \
                                              (window-system . neo)))) \
             (set-frame-size placed-frame 80 24) \
             (- (float-time) start)))"
    ));
    let seconds: f64 = placed.parse().expect("elapsed seconds");
    // 3.5s, not 2s: the regression is 5.15s and a pass is about 1s, so this
    // still separates them with room for the parallel CI job's load. A tighter
    // bound would make the row latency-sensitive, which that job's own design
    // comment says it has none of.
    assert!(
        seconds < 3.5,
        "make-frame and set-frame-size took {seconds}s while the compositor waited \
         for Lisp; artifacts: {}",
        fixture.artifacts.display()
    );
    // Require the Lisp filter itself (not our drop guard) to resume weston and
    // make the placed frame visible.
    fixture.wait_for("the Lisp filter to resume weston and show the placed frame", |fixture| {
        fixture.evaluate("(and placed-resumed (if (cl-some (lambda (f) (and (eq (framep f) 'neo) (frame-visible-p f))) (frame-list)) t nil))")
            == "t"
    });
}

#[test]
// Prerequisites: fresh-built editor/client, Weston and Vulkan.
//
// Covers four lifecycle invariants of late Wayland daemon hosting:
// 1. A stale Unix socket file left on disk at WAYLAND_DISPLAY during daemon
//    startup must not burn winit's one-shot event loop (`UnixStream::connect`
//    rejects it).
// 2. Once Weston is live, `(x-open-connection "wayland-wrong")` must be
//    refused before building winit's event loop so the daemon can still open
//    its real display afterwards.
// 3. Opening the late connection primes initial monitor metadata so
//    `(display-monitor-attributes-list)` is immediately non-nil.
// 4. `(kill-emacs)` on a daemon that opened a late GUI connection without ever
//    creating a GUI frame exits cleanly without hanging on the first-window
//    handshake or render thread.
fn late_wayland_daemon_rejects_stale_socket_and_mismatched_display_and_exits_cleanly() {
    let artifacts = identity_artifacts("late-wayland-lifecycle");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-late-life-").unwrap();
    let stale_socket = isolation.path().join("wayland-stale");
    // Leave an unlistening Unix socket file on disk before daemon startup.
    let dead_listener =
        std::os::unix::net::UnixListener::bind(&stale_socket).expect("bind stale socket");
    drop(dead_listener);
    assert!(stale_socket.exists(), "stale socket remains on disk");
    let display_name = stale_socket.to_str().expect("UTF-8 socket path").to_owned();

    let no_display = DisplaySession::current_desktop();
    let mut fixture = Fixture::spawn(
        &no_display,
        isolation.path(),
        artifacts.clone(),
        vec![("WAYLAND_DISPLAY".to_owned(), display_name.clone())],
        DisplaySelection::FromEnvironment,
        None,
        DaemonStartup::default(),
    );
    fixture.wait_for_socket();
    fixture.assert_boot_identity();

    // Start real Weston and replace the stale socket file with its live socket.
    let weston = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(artifacts.join("wayland"))
        .expect("start owned Wayland display");
    let (_, weston_socket) = named_wayland_environment(&weston);
    fs::remove_file(&stale_socket).expect("remove stale socket file");
    std::os::unix::fs::symlink(&weston_socket, &stale_socket)
        .expect("publish live compositor socket at WAYLAND_DISPLAY");

    // 1. Mismatched explicit display name is refused without opening winit.
    assert_eq!(
        fixture.evaluate(
            "(condition-case _ (progn (x-open-connection \"wayland-wrong\") 'opened) (error 'refused))"
        ),
        "refused"
    );
    let log_before = fs::read_to_string(fixture.artifacts.join("daemon.log")).unwrap();
    assert_eq!(
        log_before
            .matches("opening a late graphical connection")
            .count(),
        0,
        "mismatched display must be refused before opening winit; artifacts: {}",
        fixture.artifacts.display()
    );

    // 2. Real display still opens (winit was not burned) and primes monitors.
    assert_eq!(
        fixture.evaluate(&format!(
            "(progn (x-open-connection \"{display_name}\") \
                    (if (consp (display-monitor-attributes-list)) t nil))"
        )),
        "t"
    );

    // 3. Shutting down via (kill-emacs) with no GUI frame ever created exits
    //    cleanly instead of hanging on InitialWindowOwner or render thread.
    let mut kill_cmd = fixture.client_command();
    let _ = kill_cmd
        .args(["-w", "5", "-e", "(kill-emacs)"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let exit_cap = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
    let status = fixture.daemon.wait_until(
        "daemon clean exit after late x-open-connection",
        &fixture.artifacts,
        &exit_cap,
    );
    assert!(
        status.success(),
        "daemon must exit cleanly after late x-open-connection, got {status}; artifacts: {}",
        fixture.artifacts.display()
    );
}

#[test]
// Prerequisites: fresh-built editor/client, Weston and Vulkan.
//
// A GNU daemon's initial frame stays on `initial_terminal`: `x_term_init`
// creates a separate terminal for the display, so deleting the last graphical
// frame leaves the initial frame with no window system and both terminals
// live. A connection opened after startup must not take over the initial
// frame's terminal.
fn late_connection_leaves_the_initial_frame_on_its_own_terminal() {
    const NAME: &str = "wayland-initial";
    let artifacts = identity_artifacts("late-wayland-initial-terminal");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-late-initial-").unwrap();
    let no_display = DisplaySession::current_desktop();
    let mut fixture = Fixture::spawn(
        &no_display,
        isolation.path(),
        artifacts.clone(),
        vec![("WAYLAND_DISPLAY".to_owned(), NAME.to_owned())],
        DisplaySelection::FromEnvironment,
        None,
        DaemonStartup::default(),
    );
    fixture.wait_for_socket();
    fixture.assert_boot_identity();
    assert_eq!(
        fixture.evaluate(
            "(progn (setq neomacsclient-test-initial-frame (selected-frame)) \
                    (list (length (terminal-list)) \
                          (terminal-name (frame-terminal neomacsclient-test-initial-frame))))"
        ),
        "(1 \"initial_terminal\")"
    );
    let weston = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(artifacts.join("wayland"))
        .expect("start owned Wayland display");
    let (_, weston_socket) = named_wayland_environment(&weston);
    std::os::unix::fs::symlink(&weston_socket, fixture.runtime.join(NAME))
        .expect("publish the compositor at the daemon's WAYLAND_DISPLAY");

    assert_eq!(
        fixture.evaluate(
            "(progn (setq neomacsclient-test-frame \
                      (make-frame '((visibility . t) (window-system . neo)))) t)"
        ),
        "t"
    );
    fixture.wait_for("visible late GUI frame", |fixture| {
        fixture.evaluate(FIND_VISIBLE_GUI) == "t"
    });
    assert_eq!(
        fixture.evaluate(
            "(list (length (terminal-list)) \
                   (terminal-name (frame-terminal neomacsclient-test-initial-frame)) \
                   (eq (frame-terminal neomacsclient-test-initial-frame) \
                       (frame-terminal neomacsclient-test-frame)))"
        ),
        "(2 \"initial_terminal\" nil)",
        "the late connection must open a terminal of its own; artifacts: {}",
        fixture.artifacts.display()
    );

    fixture.evaluate("(delete-frame neomacsclient-test-frame t)");
    fixture.wait_for("late GUI frame deletion", |fixture| {
        fixture.evaluate("(length (frame-list))") == "1"
    });
    assert_eq!(
        fixture.evaluate(
            "(list (window-system neomacsclient-test-initial-frame) \
                   (length (terminal-list)) \
                   (eq (selected-frame) neomacsclient-test-initial-frame) \
                   (terminal-name (frame-terminal neomacsclient-test-initial-frame)))"
        ),
        "(nil 2 t \"initial_terminal\")",
        "deleting the last late GUI frame must leave the initial frame on its own \
         terminal; artifacts: {}",
        fixture.artifacts.display()
    );
}

/// Count the clients connected to a Wayland socket by its path. The kernel
/// lists every connection the compositor accepted under the path its listening
/// socket is bound to, in state 03 (connected); the listener itself is 01.
fn wayland_path_clients(socket: &str) -> usize {
    fs::read_to_string("/proc/net/unix")
        .expect("read the kernel's Unix socket table")
        .lines()
        .skip(1)
        .filter(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            fields.len() == 8 && fields[5] == "03" && fields[7] == socket
        })
        .count()
}

/// Start a daemon whose WAYLAND_DISPLAY names a compositor that is already
/// running, as under WSLg or with EWM nested in a host compositor.
fn daemon_on_a_live_wayland_display<'a>(
    display: &'a DisplaySession,
    isolation: &Path,
    artifacts: neomacs_test_env::TestScratchDir,
) -> (Fixture<'a>, String) {
    let (environment, name) = named_wayland_environment(display);
    let mut fixture = Fixture::with_display_environment(
        display,
        isolation,
        artifacts,
        environment,
        DisplaySelection::FromEnvironment,
        None,
    );
    fixture.wait_for_socket();
    (fixture, name)
}

#[test]
// Prerequisites: fresh-built editor/client, Weston and Vulkan.
//
// GNU Emacs daemons open no display until a frame asks for one
// (`init_display_interactive` in `src/dispnew.c` returns under `IS_DAEMON`
// before it reads `DISPLAY`). A daemon that connected at startup would hold
// the process's one winit event loop on the inherited display and refuse
// every other name, including the display of a compositor hosted in the same
// process (EWM nested in the session's compositor).
fn daemon_with_a_live_wayland_display_connects_only_when_a_frame_is_requested() {
    let artifacts = identity_artifacts("live-wayland-deferred");
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-live-deferred-").unwrap();
    let display = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(artifacts.join("wayland"))
        .expect("start owned Wayland display");
    let (mut fixture, name) =
        daemon_on_a_live_wayland_display(&display, isolation.path(), artifacts.clone());
    fixture.assert_boot_identity();
    assert_eq!(fixture.evaluate("(+ 20 22)"), "42");
    assert_eq!(
        wayland_path_clients(&name),
        0,
        "the daemon connected to {name} before any frame asked for it; artifacts: {}",
        fixture.artifacts.display()
    );

    fixture.create_direct_first_frame();
    fixture.assert_graphical_identity(&name, None, "live-wayland-deferred");
    assert!(
        wayland_path_clients(&name) > 0,
        "the first frame must connect to {name}; artifacts: {}",
        fixture.artifacts.display()
    );
    let log = fs::read_to_string(fixture.artifacts.join("daemon.log")).unwrap();
    assert_eq!(
        log.matches("opening a late graphical connection").count(),
        1,
        "the first frame opens the connection; artifacts: {}",
        fixture.artifacts.display()
    );
}
