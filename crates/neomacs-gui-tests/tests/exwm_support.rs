//! EXWM/X11 integration tests.
//!
//! Each `#[test]` owns its own private Xvfb display, scratch directory and
//! Neomacs process through [`ExwmTestContext`]; `Drop` terminates the process
//! group and tears down the X server, so failures and panics cannot leak
//! fixtures or interfere with another run.
//!
//! The Elisp probes under `fixtures/exwm/` perform the in-editor EXWM/XELB
//! assertions.  These tests own the external lifecycle: display setup,
//! process deadlines, input injection and final verdict.
//!
//! EXWM and XELB are provisioned through the shared MELPA source lock
//! (`neomacs-infra`'s `melpa-package-lock.tsv`) using the same
//! `packages::provision` pipeline as the other GUI fixtures.  A test skips
//! with an explicit message when they (or the Neomacs binary) are missing;
//! set `NEOMACS_REQUIRE_EXWM=1` to turn a missing prerequisite into a test
//! failure.

#![expect(
    clippy::disallowed_methods,
    reason = "test-support harness: spawns the GUI editor, xdotool and xterm against an owned Xvfb session"
)]

use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use neomacs_infra::display::{DisplaySession, start_local_xvfb_with_size};
use neomacs_infra::packages::{self, ProvisionedPackage};
use neomacs_melpa_test_support::{EXWM_PIN, EmacsRuntime, XELB_PIN};
use neomacs_test_env::TestScratchDir;

const FIXTURE_DIR: &str = "crates/neomacs-gui-tests/fixtures/exwm";

/// One private EXWM test environment: Xvfb display, scratch tree and the
/// supervised child process (when a test starts one).
struct ExwmTestContext {
    scratch: TestScratchDir,
    display: DisplaySession,
    root: PathBuf,
    binary: PathBuf,
    fixture_dir: PathBuf,
    xelb_dir: PathBuf,
    exwm_dir: PathBuf,
    running: Option<RunningProcess>,
}

struct RunningProcess {
    child: Child,
    pid: i32,
    stdout_path: PathBuf,
}

impl ExwmTestContext {
    /// Build a context for `label`, or return `None` when EXWM/XELB (or the
    /// Neomacs binary) have not been provisioned.
    fn new(label: &str) -> Option<Self> {
        let root = neomacs_infra::workspace_root();
        let fixture_dir = root.join(FIXTURE_DIR);
        let binary = neomacs_binary(&root);
        let mut missing = Vec::new();
        let mut dependencies = None;
        if !binary.is_file() {
            missing.push(format!(
                "Neomacs binary at {} (run `cargo xtask fresh-build --profile release-fast` or set NEOMACS_GUI_TEST_BINARY)",
                binary.display()
            ));
        }
        for tool in ["Xvfb", "xauth", "xdpyinfo", "xdotool"] {
            if find_on_path(tool).is_none() {
                missing.push(format!("`{tool}` on PATH (run inside the nix dev shell)"));
            }
        }
        if missing.is_empty() {
            match provision_exwm_dependencies() {
                Ok(dirs) => dependencies = Some(dirs),
                Err(error) => missing.push(format!("pinned EXWM/XELB packages: {error}")),
            }
        }
        if !missing.is_empty() {
            let message = format!(
                "EXWM test {label}: skipping; missing {}",
                missing.join("; ")
            );
            if std::env::var_os("NEOMACS_REQUIRE_EXWM").is_some_and(|value| value == "1") {
                panic!("{message}");
            }
            eprintln!("{message}");
            return None;
        }
        let (xelb_dir, exwm_dir) = dependencies.expect("provisioned EXWM/XELB dependencies");
        let scratch = TestScratchDir::bounded("exwm").expect("create EXWM test scratch");
        let display = start_local_xvfb_with_size(scratch.path(), 1280, 800)
            .expect("start private Xvfb for EXWM test");
        Some(Self {
            scratch,
            display,
            root,
            binary,
            fixture_dir,
            xelb_dir,
            exwm_dir,
            running: None,
        })
    }

    fn display_env(&self) -> Vec<(String, String)> {
        self.display
            .env()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// Apply the isolated display, private XAUTHORITY and pinned dependency
    /// paths to a child command.
    fn configure_command(&self, command: &mut Command) {
        command
            .current_dir(&self.root)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env("WINIT_UNIX_BACKEND", "x11")
            .env("GDK_BACKEND", "x11")
            .env("EXWM_HARNESS_XELB_DIR", &self.xelb_dir)
            .env("EXWM_HARNESS_EXWM_DIR", &self.exwm_dir)
            .env("NEOMACS_KEEP_TEST_SCRATCH", "0")
            .env_remove("NESTED_X_STATE_DIR");
        for (key, value) in self.display_env() {
            command.env(key, value);
        }
    }

    fn fixture(&self, name: &str) -> PathBuf {
        self.fixture_dir.join(name)
    }

    /// Run a Neomacs batch acceptance script against the private display.
    fn run_batch(&self, label: &str, script: &str, extra_env: &[(&str, &str)]) -> Vec<String> {
        let script_path = self.fixture(script);
        let mut command = Command::new(&self.binary);
        self.configure_command(&mut command);
        command.arg("--batch").arg("-Q").arg("-l").arg(&script_path);
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let output = run_with_timeout(command, Duration::from_secs(90)).unwrap_or_else(|err| {
            panic!("{label}: failed to run {}: {err}", script_path.display())
        });
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let lines: Vec<String> = stdout.lines().map(ToOwned::to_owned).collect();
        if output.timed_out {
            panic!(
                "{label}: timed out after 90s\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
            );
        }
        if !output.status_success {
            panic!(
                "{label}: exited {:?}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
                output.exit_code
            );
        }
        lines
    }

    /// Spawn a graphical Neomacs probe and wait (bounded) for it to exit.
    fn run_gui_probe(
        &mut self,
        label: &str,
        args: &[OsString],
        extra_env: &[(&str, &str)],
        timeout: Duration,
    ) -> ProbeOutcome {
        self.start_gui_process(label, args, extra_env);
        let status = self.wait_for_exit(timeout);
        match status {
            WaitOutcome::Exited { exit_code } => ProbeOutcome {
                exit_code,
                timed_out: false,
                stdout: self.read_stdout(),
            },
            WaitOutcome::TimedOut => {
                let stdout = self.read_gui_stdout(label);
                let killed = self.terminate_running();
                ProbeOutcome {
                    exit_code: killed,
                    timed_out: true,
                    stdout,
                }
            }
        }
    }

    fn start_gui_process(&mut self, label: &str, args: &[OsString], extra_env: &[(&str, &str)]) {
        self.stop_running();
        let logs = self.scratch.join("logs");
        fs::create_dir_all(&logs).expect("create EXWM log directory");
        let stdout_path = logs.join(format!("{label}.stdout.log"));
        let stderr_path = logs.join(format!("{label}.stderr.log"));
        let stdout_file = fs::File::create(&stdout_path).expect("create GUI stdout log");
        let stderr_file = fs::File::create(&stderr_path).expect("create GUI stderr log");
        let mut command = Command::new(&self.binary);
        self.configure_command(&mut command);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));
        for (key, value) in extra_env {
            command.env(key, value);
        }
        // Own a new process group so teardown reaches xterm and any other
        // descendants of the GUI process as well as Neomacs itself.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("spawn Neomacs GUI probe");
        let pid = child.id() as i32;
        self.running = Some(RunningProcess {
            child,
            pid,
            stdout_path,
        });
    }

    fn is_running(&mut self) -> bool {
        let Some(running) = self.running.as_mut() else {
            return false;
        };
        matches!(running.child.try_wait(), Ok(None))
    }

    fn wait_for_exit(&mut self, timeout: Duration) -> WaitOutcome {
        let deadline = Instant::now() + timeout;
        loop {
            let Some(running) = self.running.as_mut() else {
                return WaitOutcome::Exited { exit_code: None };
            };
            match running.child.try_wait() {
                Ok(Some(status)) => {
                    let exit_code = status
                        .code()
                        .or_else(|| status.signal().map(|signal| 128 + signal));
                    return WaitOutcome::Exited { exit_code };
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                Ok(None) => return WaitOutcome::TimedOut,
                Err(error) => panic!("wait for Neomacs GUI probe: {error}"),
            }
        }
    }

    /// Terminate the supervised process group and reap it.
    fn terminate_running(&mut self) -> Option<i32> {
        let Some(mut running) = self.running.take() else {
            return None;
        };
        kill_process_group(running.pid, libc::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut status = None;
        loop {
            match running.child.try_wait() {
                Ok(Some(finished)) => {
                    status = Some(finished);
                    break;
                }
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(50));
                }
                Ok(None) => {
                    kill_process_group(running.pid, libc::SIGKILL);
                    status = running.child.wait().ok();
                    break;
                }
                Err(_) => break,
            }
        }
        // Clean any descendant that outlived its parent (e.g. xterm).
        kill_process_group(running.pid, libc::SIGKILL);
        status.and_then(|status| status.code().or_else(|| status.signal().map(|s| 128 + s)))
    }

    fn stop_running(&mut self) {
        let _ = self.terminate_running();
    }

    fn read_log(&self, path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    fn read_stdout(&self) -> String {
        self.running
            .as_ref()
            .map(|running| self.read_log(&running.stdout_path))
            .unwrap_or_default()
    }

    fn read_gui_stdout(&self, label: &str) -> String {
        self.read_log(
            &self
                .scratch
                .join("logs")
                .join(format!("{label}.stdout.log")),
        )
    }

    /// Log paths survive `terminate_running`, so capture stderr by label.
    fn read_named_stderr(&self, label: &str) -> String {
        self.read_log(
            &self
                .scratch
                .join("logs")
                .join(format!("{label}.stderr.log")),
        )
    }

    fn artifact_path(&self, name: &str) -> PathBuf {
        self.scratch.path().join(name)
    }

    /// Run an X11 tool (`xdotool`, etc.) against the private display.
    fn run_x_tool(&self, program: &str, args: &[&str]) -> ToolOutput {
        let mut command = Command::new(program);
        self.configure_command(&mut command);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        run_tool_with_timeout(command, Duration::from_secs(30))
    }

    fn run_x_tool_to_file(&self, program: &str, args: &[&str], out_path: &Path) -> ToolOutput {
        self.run_x_tool_to_file_with_timeout(program, args, out_path, Duration::from_secs(30))
    }

    fn run_x_tool_to_file_with_timeout(
        &self,
        program: &str,
        args: &[&str],
        out_path: &Path,
        timeout: Duration,
    ) -> ToolOutput {
        let file = fs::File::create(out_path).expect("create tool output file");
        let mut command = Command::new(program);
        self.configure_command(&mut command);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(file))
            .stderr(Stdio::piped());
        let output = run_with_timeout(command, timeout).expect("spawn X11 tool");
        ToolOutput {
            status_success: output.status_success,
            timed_out: output.timed_out,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Poll until `predicate` returns true or `timeout` elapses.
    fn wait_until(
        &mut self,
        timeout: Duration,
        mut predicate: impl FnMut(&mut Self) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if predicate(self) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn wait_for_file_line(&mut self, path: &Path, line: &str, timeout: Duration) -> bool {
        self.wait_until(timeout, |_ctx| {
            fs::read_to_string(path)
                .map(|text| text.lines().any(|candidate| candidate == line))
                .unwrap_or(false)
        })
    }

    fn require_have_running(&mut self, label: &str) {
        if !self.is_running() {
            let stderr = self.read_named_stderr(label);
            panic!("{label}: Neomacs exited before the test finished\n--- stderr ---\n{stderr}");
        }
    }
}

impl Drop for ExwmTestContext {
    fn drop(&mut self) {
        self.terminate_running();
        // `display` and `scratch` are dropped after this body: Xvfb stops and
        // `TestScratchDir` either removes the scratch tree or, for a failed
        // run with `NEOMACS_KEEP_TEST_SCRATCH=1`, reports the path it retained.
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitOutcome {
    Exited { exit_code: Option<i32> },
    TimedOut,
}

struct ProbeOutcome {
    exit_code: Option<i32>,
    timed_out: bool,
    stdout: String,
}

#[derive(Debug)]
struct ToolOutput {
    status_success: bool,
    timed_out: bool,
    stderr: String,
}

struct TimedOutput {
    status_success: bool,
    exit_code: Option<i32>,
    timed_out: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn kill_process_group(pid: i32, signal: i32) {
    if pid <= 0 {
        return;
    }
    // Negative pid targets every process in the group created by `setsid`.
    unsafe {
        libc::kill(-pid, signal);
    }
}

fn run_with_timeout(mut command: Command, timeout: Duration) -> std::io::Result<TimedOutput> {
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let pid = child.id() as i32;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let (stdout_tx, stdout_rx) = std::sync::mpsc::channel();
    let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
    let stdout_thread = thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = stdout_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = stdout_tx.send(bytes);
    });
    let stderr_thread = thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = stderr_tx.send(bytes);
    });
    let deadline = Instant::now() + timeout;
    let (exit_code, timed_out) = loop {
        match child.try_wait()? {
            Some(status) => {
                break (
                    status.code().or_else(|| status.signal().map(|s| 128 + s)),
                    false,
                );
            }
            None if Instant::now() >= deadline => {
                kill_process_group(pid, libc::SIGKILL);
                let status = child.wait()?;
                break (
                    status.code().or_else(|| status.signal().map(|s| 128 + s)),
                    true,
                );
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    let stdout_result = stdout_rx.recv_timeout(remaining);
    let remaining = deadline.saturating_duration_since(Instant::now());
    let stderr_result = stderr_rx.recv_timeout(remaining);
    if stdout_result.is_err() || stderr_result.is_err() {
        // A descendant inherited a pipe and held it open past the deadline.
        kill_process_group(pid, libc::SIGKILL);
    }
    let mut stdout = stdout_result.unwrap_or_default();
    let mut stderr = stderr_result.unwrap_or_default();
    if timed_out {
        // The child was already reaped at the deadline, so a reader may not
        // have delivered its buffer yet.  Give both readers a short bounded
        // grace period so the diagnostics are not discarded.
        let grace = Duration::from_millis(250);
        if stdout.is_empty() {
            stdout = stdout_rx.recv_timeout(grace).unwrap_or_default();
        }
        if stderr.is_empty() {
            stderr = stderr_rx.recv_timeout(grace).unwrap_or_default();
        }
    }
    // Join only once the pipe holders are gone; killing the process group
    // closes inherited pipe descriptors so these joins cannot outlive the
    // deadline.
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    Ok(TimedOutput {
        status_success: exit_code == Some(0),
        exit_code,
        timed_out,
        stdout,
        stderr,
    })
}

fn run_tool_with_timeout(command: Command, timeout: Duration) -> ToolOutput {
    let output = run_with_timeout(command, timeout).expect("spawn X11 tool");
    let _stdout = String::from_utf8_lossy(&output.stdout);
    ToolOutput {
        status_success: output.status_success,
        timed_out: output.timed_out,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn resolve_absolute_path(value: Option<OsString>, cwd: Option<&Path>) -> Option<PathBuf> {
    let value = value?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    if path.is_absolute() {
        return Some(path);
    }
    Some(match cwd {
        Some(cwd) => cwd.join(&path),
        None => path,
    })
}

fn configured_absolute_path(env_key: &str) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok();
    resolve_absolute_path(std::env::var_os(env_key), cwd.as_deref())
}

/// Resolve the pinned XELB and EXWM installs for the harness.
///
/// Explicit `EXWM_HARNESS_XELB_DIR`/`EXWM_HARNESS_EXWM_DIR` overrides win so a
/// locally provisioned checkout can be exercised directly.  Otherwise both
/// packages are installed from the shared MELPA source lock through
/// `neomacs_infra::packages::provision`, the same pipeline every other GUI
/// fixture uses.
fn provision_exwm_dependencies() -> Result<(PathBuf, PathBuf), String> {
    let xelb_override = configured_absolute_path("EXWM_HARNESS_XELB_DIR");
    let exwm_override = configured_absolute_path("EXWM_HARNESS_EXWM_DIR");
    if let (Some(xelb), Some(exwm)) = (&xelb_override, &exwm_override)
        && xelb.is_dir()
        && exwm.is_dir()
    {
        return Ok((xelb.clone(), exwm.clone()));
    }
    let driver = EmacsRuntime::try_gnu_emacs()
        .map_err(|error| format!("no attested GNU Emacs for package provisioning: {error}"))?;
    let xelb_dir = match xelb_override.filter(|path| path.is_dir()) {
        Some(path) => path,
        None => provision_locked(&driver, XELB_PIN)?
            .package_dir()
            .to_path_buf(),
    };
    let exwm_dir = match exwm_override.filter(|path| path.is_dir()) {
        Some(path) => path,
        None => provision_locked(&driver, EXWM_PIN)?
            .package_dir()
            .to_path_buf(),
    };
    Ok((xelb_dir, exwm_dir))
}

fn provision_locked(
    driver: &EmacsRuntime,
    package: (&str, &str),
) -> Result<ProvisionedPackage, String> {
    packages::provision(&packages::pin(package.0, package.1), driver).map_err(|error| {
        format!(
            "failed to provision {} {} from the MELPA source lock: {error}",
            package.0, package.1
        )
    })
}

fn neomacs_binary(root: &Path) -> PathBuf {
    configured_absolute_path("NEOMACS_GUI_TEST_BINARY")
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

mod tests {
    use super::*;

    #[test]
    fn xdotool_shell_geometry_parses_position_and_size() {
        assert_eq!(
            parse_xdotool_shell_geometry(
                "WINDOW=0x1\nX=10\nY=20\nWIDTH=400\nHEIGHT=300\nSCREEN=0\n"
            ),
            Some((400, 300))
        );
        assert_eq!(parse_xdotool_shell_geometry("WIDTH=0\nHEIGHT=2\n"), None);
    }

    #[test]
    fn xterm_tree_parser_ignores_unrelated_windows() {
        let tree = "0x1 \"root\": (\"Xvfb\" \"Xvfb\")\n 0x2 \"foo\": (\"foo\" \"Foo\")\n 0x3 \"exwm-interactive-xterm\": (\"xterm\" \"XTerm\")\n";
        assert_eq!(parse_xterm_id_from_tree(tree).as_deref(), Some("0x3"));
        assert_eq!(
            parse_xterm_id_from_tree("0x2 \"foo\": (\"foo\" \"Foo\")"),
            None
        );
    }

    #[test]
    fn path_resolver_ignores_empty_overrides_and_absolutizes_relative_ones() {
        let cwd = Path::new("/workspace/neomacs");
        assert_eq!(resolve_absolute_path(None, Some(cwd)), None);
        assert_eq!(
            resolve_absolute_path(Some(OsString::new()), Some(cwd)),
            None
        );
        let relative = Path::new("relative-exwm-checkout");
        assert_eq!(
            resolve_absolute_path(Some(relative.as_os_str().to_owned()), Some(cwd)),
            Some(cwd.join(relative))
        );
        let absolute = Path::new("/opt/exwm-checkout");
        assert_eq!(
            resolve_absolute_path(Some(absolute.as_os_str().to_owned()), Some(cwd)),
            Some(absolute.to_path_buf())
        );
        assert_eq!(
            resolve_absolute_path(Some(relative.as_os_str().to_owned()), None),
            Some(relative.to_path_buf())
        );
    }
}

fn os_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

fn exwm_args(probe: &str) -> Vec<OsString> {
    os_args(&["-Q", "-l", probe])
}

fn assert_batch_passed(label: &str, lines: &[String], expected_summary: &str) {
    let text = lines.join("\n");
    assert!(
        text.contains(expected_summary),
        "{label}: missing `{expected_summary}`\n{text}"
    );
}

// ---------------------------------------------------------------------------
// Milestone 0: XELB/EXWM substrate acceptance
// ---------------------------------------------------------------------------

#[test]
fn exwm_require_exwm_and_xelb_load() {
    let Some(ctx) = ExwmTestContext::new("require-exwm") else {
        return;
    };
    let lines = ctx.run_batch("require-exwm", "require-exwm.el", &[]);
    assert_batch_passed(
        "require-exwm",
        &lines,
        "HARNESS-RESULT: require-exwm PASS (7 checks)",
    );
}

#[test]
fn exwm_xelb_protocol_roundtrip() {
    let Some(ctx) = ExwmTestContext::new("xelb-protocol") else {
        return;
    };
    let lines = ctx.run_batch("xelb-protocol", "xelb-protocol.el", &[]);
    assert_batch_passed(
        "xelb-protocol",
        &lines,
        "HARNESS-RESULT: xelb-protocol PASS (10 checks)",
    );
}

#[test]
fn exwm_substructure_redirect_ownership_and_reclaim() {
    let Some(ctx) = ExwmTestContext::new("substructure-redirect") else {
        return;
    };
    let lines = ctx.run_batch("substructure-redirect", "substructure-redirect.el", &[]);
    assert_batch_passed(
        "substructure-redirect",
        &lines,
        "HARNESS-RESULT: substructure-redirect PASS (4 checks)",
    );
}

#[test]
fn exwm_xelb_lifecycle_cycles_leave_no_leaks() {
    let Some(ctx) = ExwmTestContext::new("xelb-cycles") else {
        return;
    };
    let lines = ctx.run_batch("xelb-cycles", "xelb-cycles.el", &[]);
    assert_batch_passed(
        "xelb-cycles",
        &lines,
        "HARNESS-RESULT: xelb-cycles PASS (26 checks)",
    );
}

// ---------------------------------------------------------------------------
// Milestone 1: graphical EXWM initialization
// ---------------------------------------------------------------------------

#[test]
fn exwm_initializes_focuses_initial_frame_and_owns_wm_redirect() {
    let Some(mut ctx) = ExwmTestContext::new("gui-init") else {
        return;
    };
    let init_out = ctx.artifact_path("exwm-init.out");
    let init_out_arg = init_out.display().to_string();
    let probe = ctx.fixture("exwm-init-probe.el");
    let args = exwm_args(&probe.display().to_string());
    let outcome = ctx.run_gui_probe(
        "gui-init",
        &args,
        &[("EXWM_INIT_OUT", &init_out_arg), ("RUST_LOG", "error")],
        Duration::from_secs(75),
    );
    let stderr = ctx.read_named_stderr("gui-init");
    let log = fs::read_to_string(&init_out).unwrap_or_default();
    let combined = format!("{log}\n{}\n{stderr}", outcome.stdout);
    assert!(
        !outcome.timed_out,
        "gui-init: probe timed out\n--- probe ---\n{log}\n--- stdout ---\n{}\n--- stderr ---\n{stderr}",
        outcome.stdout
    );
    assert_eq!(
        outcome.exit_code,
        Some(0),
        "gui-init: probe exited {:?}\n--- probe ---\n{log}\n--- stdout ---\n{}\n--- stderr ---\n{stderr}",
        outcome.exit_code,
        outcome.stdout
    );
    assert!(
        combined.contains("EXWM-INIT-RESULT: PASS"),
        "gui-init: EXWM init did not pass\n--- probe ---\n{log}\n--- stderr ---\n{stderr}"
    );
    assert!(
        combined.contains("match=t"),
        "gui-init: focus check did not match\n{combined}"
    );
    assert!(
        combined.contains("exact-BadAccess=t"),
        "gui-init: second WM claim was not rejected with BadAccess\n{combined}"
    );
}

// ---------------------------------------------------------------------------
// Milestone 2: external client lifecycle
// ---------------------------------------------------------------------------

#[test]
fn exwm_manages_external_client_lifecycle() {
    let Some(mut ctx) = ExwmTestContext::new("exwm-client") else {
        return;
    };
    let out_path = ctx.artifact_path("exwm-client.out");
    let out_arg = out_path.display().to_string();
    let probe = ctx.fixture("exwm-client-probe.el");
    let args = exwm_args(&probe.display().to_string());
    let outcome = ctx.run_gui_probe(
        "exwm-client",
        &args,
        &[("EXWM_CLIENT_OUT", &out_arg), ("RUST_LOG", "error")],
        Duration::from_secs(120),
    );
    let stderr = ctx.read_named_stderr("exwm-client");
    let log = fs::read_to_string(&out_path).unwrap_or_default();
    let diagnostics = format!(
        "--- probe ---\n{log}\n--- stdout ---\n{}\n--- stderr ---\n{stderr}",
        outcome.stdout
    );
    assert!(
        !outcome.timed_out && outcome.exit_code == Some(0),
        "exwm-client: probe did not exit 0 (timed_out={}, exit={:?})\n{diagnostics}",
        outcome.timed_out,
        outcome.exit_code
    );
    assert!(
        log.contains("HARNESS-RESULT: exwm-client PASS"),
        "exwm-client: probe trace did not report PASS\n{diagnostics}"
    );
}

// ---------------------------------------------------------------------------
// Milestone 3: focus and input routing
// ---------------------------------------------------------------------------

#[test]
fn exwm_routes_focus_grabs_and_keyboard_input() {
    let Some(mut ctx) = ExwmTestContext::new("exwm-input") else {
        return;
    };
    let out_path = ctx.artifact_path("exwm-input.out");
    let out_arg = out_path.display().to_string();
    let probe = ctx.fixture("exwm-input-probe.el");
    let args = exwm_args(&probe.display().to_string());
    let outcome = ctx.run_gui_probe(
        "exwm-input",
        &args,
        &[("EXWM_INPUT_OUT", &out_arg), ("RUST_LOG", "error")],
        Duration::from_secs(120),
    );
    let stderr = ctx.read_named_stderr("exwm-input");
    let log = fs::read_to_string(&out_path).unwrap_or_default();
    let diagnostics = format!(
        "--- probe ---\n{log}\n--- stdout ---\n{}\n--- stderr ---\n{stderr}",
        outcome.stdout
    );
    assert!(
        !outcome.timed_out && outcome.exit_code == Some(0),
        "exwm-input: probe did not exit 0 (timed_out={}, exit={:?})\n{diagnostics}",
        outcome.timed_out,
        outcome.exit_code
    );
    assert!(
        log.contains("HARNESS-RESULT: exwm-input PASS"),
        "exwm-input: probe trace did not report PASS\n{diagnostics}"
    );
}

// ---------------------------------------------------------------------------
// Milestone 4: workspaces, window types and RandR
// ---------------------------------------------------------------------------

#[test]
fn exwm_manages_workspaces_window_types_and_randr() {
    let Some(mut ctx) = ExwmTestContext::new("exwm-workspace") else {
        return;
    };
    let out_path = ctx.artifact_path("exwm-workspace.out");
    let out_arg = out_path.display().to_string();
    let probe = ctx.fixture("exwm-workspace-probe.el");
    let args = exwm_args(&probe.display().to_string());
    let outcome = ctx.run_gui_probe(
        "exwm-workspace",
        &args,
        &[("EXWM_WORKSPACE_OUT", &out_arg), ("RUST_LOG", "error")],
        Duration::from_secs(180),
    );
    let stderr = ctx.read_named_stderr("exwm-workspace");
    let log = fs::read_to_string(&out_path).unwrap_or_default();
    let diagnostics = format!(
        "--- probe ---\n{log}\n--- stdout ---\n{}\n--- stderr ---\n{stderr}",
        outcome.stdout
    );
    assert!(
        !outcome.timed_out && outcome.exit_code == Some(0),
        "exwm-workspace: probe did not exit 0 (timed_out={}, exit={:?})\n{diagnostics}",
        outcome.timed_out,
        outcome.exit_code
    );
    assert!(
        log.contains("HARNESS-RESULT: exwm-workspace PASS"),
        "exwm-workspace: probe trace did not report PASS\n{diagnostics}"
    );
}

// ---------------------------------------------------------------------------
// Startup regressions: immediate vs delayed EXWM start
// ---------------------------------------------------------------------------

enum StartupShape {
    Immediate,
    Delayed,
}

impl StartupShape {
    fn slug(&self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::Delayed => "delayed",
        }
    }
}

fn run_exwm_startup_keyboard_test(shape: StartupShape) {
    let slug = shape.slug();
    let label = format!("exwm-start-{slug}");
    let Some(mut ctx) = ExwmTestContext::new(&label) else {
        return;
    };
    let out_path = ctx.artifact_path(&format!("{label}.out"));
    let out_arg = out_path.display().to_string();
    let probe = ctx.fixture("exwm-start-probe.el");
    let args = exwm_args(&probe.display().to_string());
    let settle = 3;
    let total = 6;
    let total_arg = total.to_string();
    let settle_arg = settle.to_string();
    ctx.start_gui_process(
        &label,
        &args,
        &[
            ("EXWM_START_MODE", slug),
            ("EXWM_START_OUT", &out_arg),
            ("EXWM_START_SETTLE", &settle_arg),
            ("EXWM_START_TOTAL", &total_arg),
            ("RUST_LOG", "error"),
        ],
    );
    let ready = ctx.wait_for_file_line(&out_path, "READY", Duration::from_secs(total as u64 + 10));
    ctx.require_have_running(&label);
    if ready {
        let focus = ctx.run_x_tool("xdotool", &["getwindowfocus"]);
        if !focus.status_success {
            eprintln!("{label}: getwindowfocus failed: {}", focus.stderr.trim());
        }
        let key = ctx.run_x_tool("xdotool", &["key", "--clearmodifiers", "F9"]);
        assert!(
            key.status_success && !key.timed_out,
            "{label}: xdotool F9 failed: {}",
            key.stderr
        );
        thread::sleep(Duration::from_millis(400));
        let typed = ctx.run_x_tool("xdotool", &["type", "--delay", "30", "a"]);
        assert!(
            typed.status_success && !typed.timed_out,
            "{label}: xdotool type failed: {}",
            typed.stderr
        );
    }
    let outcome = ctx.wait_for_exit(Duration::from_secs(total + 8));
    let probe_log = fs::read_to_string(&out_path).unwrap_or_default();
    let (exit_code, timed_out) = match outcome {
        WaitOutcome::Exited { exit_code } => (exit_code, false),
        WaitOutcome::TimedOut => {
            let code = ctx.terminate_running();
            (code, true)
        }
    };
    let stderr = ctx.read_named_stderr(&label);
    assert!(
        ready,
        "{label}: probe never reported READY within timeout\n--- probe ---\n{probe_log}\n--- stderr ---\n{stderr}"
    );
    assert!(
        !timed_out,
        "{label}: probe timed out after {total}s (neomacs process group terminated)\n--- probe ---\n{probe_log}\n--- stderr ---\n{stderr}"
    );
    assert_eq!(
        exit_code,
        Some(0),
        "{label}: probe exited {exit_code:?}\n--- probe ---\n{probe_log}\n--- stderr ---\n{stderr}"
    );
    assert!(
        probe_log.contains("PASS: EXWM initialized"),
        "{label}: EXWM did not initialize\n{probe_log}"
    );
    assert!(
        probe_log.contains("PASS: <f9>"),
        "{label}: injected <f9> never reached Emacs\n{probe_log}"
    );
}

#[test]
fn exwm_immediate_start_receives_keyboard_input() {
    run_exwm_startup_keyboard_test(StartupShape::Immediate);
}

#[test]
fn exwm_delayed_start_receives_keyboard_input() {
    run_exwm_startup_keyboard_test(StartupShape::Delayed);
}

fn run_exwm_xterm_placement_test(shape: StartupShape) {
    let slug = shape.slug();
    let label = format!("exwm-xterm-{slug}");
    let Some(mut ctx) = ExwmTestContext::new(&label) else {
        return;
    };
    if find_on_path("xterm").is_none() {
        let message = format!("{label}: skipping; missing `xterm` on PATH");
        if std::env::var_os("NEOMACS_REQUIRE_EXWM").is_some_and(|value| value == "1") {
            panic!("{message}");
        }
        eprintln!("{message}");
        return;
    }
    let out_path = ctx.artifact_path(&format!("{label}.out"));
    let out_arg = out_path.display().to_string();
    let preload = ctx.fixture("exwm-preload.el");
    let probe = ctx.fixture("exwm-xterm-probe.el");
    let mut args = vec![
        OsString::from("-Q"),
        OsString::from("-l"),
        preload.into_os_string(),
    ];
    if matches!(shape, StartupShape::Immediate) {
        args.push(OsString::from("-f"));
        args.push(OsString::from("exwm-wm-mode"));
    }
    args.push(OsString::from("-l"));
    args.push(probe.into_os_string());
    let total = 6;
    let total_arg = total.to_string();
    ctx.start_gui_process(
        &label,
        &args,
        &[
            ("EXWM_XTERM_MODE", slug),
            ("EXWM_XTERM_OUT", &out_arg),
            ("EXWM_XTERM_TOTAL", &total_arg),
            ("RUST_LOG", "error"),
        ],
    );
    let outcome = ctx.wait_for_exit(Duration::from_secs(total + 12));
    let probe_log = fs::read_to_string(&out_path).unwrap_or_default();
    let (exit_code, timed_out) = match outcome {
        WaitOutcome::Exited { exit_code } => (exit_code, false),
        WaitOutcome::TimedOut => {
            let code = ctx.terminate_running();
            (code, true)
        }
    };
    let stderr = ctx.read_named_stderr(&label);
    assert!(
        !timed_out,
        "{label}: probe timed out; terminated process tree\n--- probe ---\n{probe_log}\n--- stderr ---\n{stderr}"
    );
    assert_eq!(
        exit_code,
        Some(0),
        "{label}: probe exited {exit_code:?}\n--- probe ---\n{probe_log}\n--- stderr ---\n{stderr}"
    );
    assert!(
        probe_log.contains("PASS: frame split"),
        "{label}: the probe failed to split the frame\n{probe_log}"
    );
    assert!(
        probe_log.contains("PASS: xterm managed in split window"),
        "{label}: launched xterm was not managed in the split window\n{probe_log}"
    );
    assert!(
        probe_log.contains("PASS: xterm placed in its window"),
        "{label}: xterm was not placed in its split window\n{probe_log}"
    );
}

#[test]
fn exwm_immediate_start_places_launched_xterm() {
    run_exwm_xterm_placement_test(StartupShape::Immediate);
}

#[test]
fn exwm_delayed_start_places_launched_xterm() {
    run_exwm_xterm_placement_test(StartupShape::Delayed);
}

// ---------------------------------------------------------------------------
// Interactive grabbed-key regression
// ---------------------------------------------------------------------------

fn parse_xdotool_shell_geometry(output: &str) -> Option<(u32, u32)> {
    let mut width = None;
    let mut height = None;
    for line in output.lines() {
        if let Some(value) = line.strip_prefix("WIDTH=") {
            width = value.parse::<u32>().ok();
        } else if let Some(value) = line.strip_prefix("HEIGHT=") {
            height = value.parse::<u32>().ok();
        }
    }
    match (width, height) {
        (Some(width), Some(height)) if width > 0 && height > 0 => Some((width, height)),
        _ => None,
    }
}

fn xdotool_geometry_with_timeout(
    ctx: &ExwmTestContext,
    window: &str,
    timeout: Duration,
) -> Option<(u32, u32)> {
    let path = ctx.artifact_path("xdotool-geometry.txt");
    let output = ctx.run_x_tool_to_file_with_timeout(
        "xdotool",
        &["getwindowgeometry", "--shell", window],
        &path,
        timeout,
    );
    if !output.status_success || output.timed_out {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    parse_xdotool_shell_geometry(&text)
}

fn xdotool_geometry(ctx: &ExwmTestContext, window: &str) -> Option<(u32, u32)> {
    xdotool_geometry_with_timeout(ctx, window, Duration::from_secs(30))
}

fn xdotool_focused_window_class(ctx: &ExwmTestContext) -> Option<String> {
    let path = ctx.artifact_path("xdotool-focus-class.txt");
    let output =
        ctx.run_x_tool_to_file("xdotool", &["getwindowfocus", "getwindowclassname"], &path);
    if !output.status_success || output.timed_out {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    Some(text.trim().to_owned())
}

fn parse_xterm_id_from_tree(tree: &str) -> Option<String> {
    for line in tree.lines() {
        if line.contains("\"xterm\"") || line.contains("\"exwm-interactive-xterm\"") {
            let mut fields = line.split_whitespace();
            if let Some(id) = fields.next() {
                if id.starts_with("0x") {
                    return Some(id.to_owned());
                }
            }
        }
    }
    None
}

#[test]
fn exwm_grabbed_key_requeue_runs_without_pointer_event() {
    let Some(mut ctx) = ExwmTestContext::new("exwm-interactive-input") else {
        return;
    };
    for tool in ["xterm", "xwininfo"] {
        if find_on_path(tool).is_none() {
            let message = format!("exwm-interactive-input: skipping; missing `{tool}` on PATH");
            if std::env::var_os("NEOMACS_REQUIRE_EXWM").is_some_and(|value| value == "1") {
                panic!("{message}");
            }
            eprintln!("{message}");
            return;
        }
    }
    // Start EXWM in-process with `exwm-wm-mode', after the initial frame is
    // live.  This avoids the one-shot timer's race with frame setup while
    // exercising the same X11 WM and input path as `exwm-session.el'.
    let out_path = ctx.artifact_path("exwm-interactive-input.out");
    let out_arg = out_path.display().to_string();
    let probe = ctx.fixture("exwm-interactive-probe.el");
    let args = exwm_args(&probe.display().to_string());
    ctx.start_gui_process(
        "exwm-interactive-input",
        &args,
        &[("EXWM_INTERACTIVE_OUT", &out_arg), ("RUST_LOG", "warn")],
    );
    let ready = ctx.wait_for_file_line(&out_path, "READY", Duration::from_secs(20));
    let probe_log = fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = ctx.read_named_stderr("exwm-interactive-input");
    assert!(
        ready,
        "exwm-interactive-input: probe never reported READY\n--- probe ---\n{probe_log}\n--- stderr ---\n{stderr}"
    );
    ctx.require_have_running("exwm-interactive-input");
    thread::sleep(Duration::from_secs(2));

    // The probe launches xterm through `start-process-shell-command' in its
    // own environment, exactly as the EXWM `s-&' binding does.  Read tool
    // output through files: xdotool/xwininfo output over a pipe can arrive
    // after a successful exit in this environment.
    let mut window = None;
    let discover_deadline = Instant::now() + Duration::from_secs(12);
    let found = ctx.wait_until(Duration::from_secs(12), |ctx| {
        let remaining = discover_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let tree_path = ctx.artifact_path("xwininfo-tree.txt");
        let tree = ctx.run_x_tool_to_file_with_timeout(
            "xwininfo",
            &["-root", "-tree"],
            &tree_path,
            remaining,
        );
        if Instant::now() > discover_deadline {
            return false;
        }
        if tree.status_success && !tree.timed_out {
            let tree_text = fs::read_to_string(&tree_path).unwrap_or_default();
            if let Some(id) = parse_xterm_id_from_tree(&tree_text) {
                window = Some(id);
                return true;
            }
        }
        false
    });
    let window = match (found, window) {
        (true, Some(window)) => window,
        _ => {
            let stderr = ctx.read_named_stderr("exwm-interactive-input");
            let stdout = ctx.read_log(
                &ctx.scratch
                    .join("logs")
                    .join("exwm-interactive-input.stdout.log"),
            );
            let tree_path = ctx.artifact_path("xwininfo-tree.txt");
            let tree = ctx.run_x_tool_to_file("xwininfo", &["-root", "-tree"], &tree_path);
            let tree_text = fs::read_to_string(&tree_path).unwrap_or_default();
            panic!(
                "exwm-interactive-input: no managed xterm window appeared (xwininfo ok={} timed_out={} stderr={:?})\n--- tree ---\n{tree_text}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
                tree.status_success, tree.timed_out, tree.stderr
            );
        }
    };
    thread::sleep(Duration::from_secs(2));
    let before = xdotool_geometry(&ctx, &window).expect("read xterm geometry before split");
    assert!(
        before.1 > 0,
        "exwm-interactive-input: invalid baseline geometry {before:?}"
    );

    // The grabbed-key requeue can only exercise EXWM's grab path when the
    // xterm client holds X input focus; otherwise C-x 2 runs directly in Emacs.
    let focused_class = xdotool_focused_window_class(&ctx);
    assert_eq!(
        focused_class.as_deref(),
        Some("XTerm"),
        "exwm-interactive-input: xterm must hold X input focus before sending C-x 2 (focused class: {focused_class:?}, window: {window})"
    );

    // Grab-then-requeue sequence.  No pointer event is sent until afterwards.
    let ctrl_x = ctx.run_x_tool("xdotool", &["key", "--clearmodifiers", "ctrl+x"]);
    assert!(
        ctrl_x.status_success && !ctrl_x.timed_out,
        "exwm-interactive-input: xdotool ctrl+x failed"
    );
    thread::sleep(Duration::from_millis(300));
    let two = ctx.run_x_tool("xdotool", &["key", "2"]);
    assert!(
        two.status_success && !two.timed_out,
        "exwm-interactive-input: xdotool 2 failed"
    );

    let mut after_split = None;
    let split_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < split_deadline {
        let remaining = split_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Some(geometry) = xdotool_geometry_with_timeout(&ctx, &window, remaining) else {
            if Instant::now() >= split_deadline {
                break;
            }
            panic!("exwm-interactive-input: managed client disappeared while waiting for C-x 2");
        };
        if Instant::now() > split_deadline {
            break;
        }
        if geometry.1 < before.1 {
            after_split = Some(geometry);
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    let probe_log = fs::read_to_string(&out_path).unwrap_or_default();
    let split_command_ran = probe_log.lines().any(|line| line == "SPLIT-COMMAND");
    assert!(
        split_command_ran,
        "exwm-interactive-input: C-x 2 never reached Emacs's split-window command\n--- probe ---\n{probe_log}"
    );
    let after_split = after_split.unwrap_or_else(|| {
        let current = xdotool_geometry(&ctx, &window);
        let stderr = ctx.read_named_stderr("exwm-interactive-input");
        panic!(
            "exwm-interactive-input: C-x 2 did not shrink the managed client before any click \
             (before={before:?}, current={current:?})\n--- probe ---\n{probe_log}\n--- stderr ---\n{stderr}"
        )
    });

    // Secondary check: a minibuffer click must not be what triggers the split
    // and must not resize the client again.
    let move_pointer = ctx.run_x_tool("xdotool", &["mousemove", "--sync", "640", "785"]);
    assert!(
        move_pointer.status_success && !move_pointer.timed_out,
        "exwm-interactive-input: xdotool mousemove failed: {}",
        move_pointer.stderr
    );
    let click = ctx.run_x_tool("xdotool", &["click", "1"]);
    assert!(
        click.status_success && !click.timed_out,
        "exwm-interactive-input: xdotool click failed: {}",
        click.stderr
    );
    thread::sleep(Duration::from_secs(1));
    let after_click = xdotool_geometry(&ctx, &window);
    assert_eq!(
        after_click,
        Some(after_split),
        "exwm-interactive-input: client geometry changed after a minibuffer click (expected {}x{})",
        after_split.0,
        after_split.1
    );
    ctx.require_have_running("exwm-interactive-input");
    ctx.stop_running();
}
