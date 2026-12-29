//! macOS daemon GUI frame, LaunchServices Dock presence, and window-server
//! query parity against the pinned GNU Emacs 31.1 (`macos-ns`) oracle.
//!
//! Verifies at the real macOS OS/AppKit layer (not just Elisp `frame-list`):
//! - Before any GUI frame opens, a daemon (`--fg-daemon` or `--daemon`) is not
//!   registered as a foreground LaunchServices app (`lsappinfo` reports no app
//!   registration).
//! - Opening GUI frames via `neomacsclient -c -n` (default `"ns"` display and
//!   an explicit `-d` display name) promotes the process to
//!   `ApplicationType="Foreground"` (Dock icon + Cmd-Tab) and reports exact
//!   GNU parity for `x-server-vendor`, `x-server-version` (AppKit release),
//!   `x-server-max-request-size`, frame geometry (`frame-width`,
//!   `frame-height`, `frame-native-width/height`, `frame-outer-width/height`),
//!   `display` frame parameter, and `terminal-name`.
//! - Deleting one of two GUI frames keeps the daemon in `Foreground` (does not
//!   prematurely hide the Dock while another GUI frame remains open).
//! - Deleting the last GUI frame demotes the daemon back to `BackgroundOnly`
//!   (`NSApplicationActivationPolicyProhibited`, matching GNU `src/nsterm.m:5871`).
//! - Reopening a GUI frame via `neomacsclient -c -n` promotes the daemon back
//!   to `Foreground` with matching window-server and frame-geometry telemetry.
//! - `(kill-emacs 0)` exits cleanly with status 0.
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{HangCap, MIN_NEGATIVE_SOAK, NegativeSoak};
use neomacs_test_env::CompanionBinary;
use std::{
    fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const CLIENT_TIMEOUT: Duration = Duration::from_secs(20);
const STATE_TIMEOUT: Duration = Duration::from_secs(20);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

static SOCKET_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorKind {
    GnuOracle,
    Neomacs,
}

impl EditorKind {
    const fn label(self) -> &'static str {
        match self {
            Self::GnuOracle => "GNU Emacs 31.1 (macos-ns)",
            Self::Neomacs => "Neomacs",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DaemonLaunchMode {
    Foreground,
    Background,
}

impl DaemonLaunchMode {
    fn flag(self, socket: &Path) -> String {
        match self {
            Self::Foreground => format!("--fg-daemon={}", socket.display()),
            Self::Background => format!("--daemon={}", socket.display()),
        }
    }
}

/// LaunchServices `ApplicationType` reported by `lsappinfo info -only ApplicationType -app <pid>`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LaunchServicesPresence {
    /// Process has not registered with LaunchServices yet (headless daemon before
    /// its first GUI frame).
    Unregistered,
    /// Regular foreground app with Dock icon and Cmd-Tab entry
    /// (`NSApplicationActivationPolicyRegular`).
    Foreground,
    /// Background-only / prohibited activation policy after closing the last
    /// GUI window (`NSApplicationActivationPolicyProhibited`).
    BackgroundOnly,
    /// Accessory / UIElement app (`NSApplicationActivationPolicyAccessory`).
    UiElement,
    Other(String),
}

/// Parse both output forms of `lsappinfo`.
///
/// macOS 27.0.1 prints nothing for an unregistered process and a summary with
/// `type="Foreground"` for a registered one.  The macOS 26 CI image prints
/// `"ApplicationType"=[ NULL ]` for an unregistered process, so the same
/// key/value form is accepted with a value too.
fn parse_lsappinfo_presence(stdout: &str) -> LaunchServicesPresence {
    let trimmed = stdout.trim();
    if trimmed.is_empty() || trimmed == "\"ApplicationType\"=[ NULL ]" {
        return LaunchServicesPresence::Unregistered;
    }
    for token in trimmed.split_whitespace() {
        if let Some(rest) = token
            .strip_prefix("type=\"")
            .or_else(|| token.strip_prefix("\"ApplicationType\"=\""))
            && let Some(kind) = rest.strip_suffix('"')
        {
            return match kind {
                "Foreground" => LaunchServicesPresence::Foreground,
                "BackgroundOnly" => LaunchServicesPresence::BackgroundOnly,
                "UIElement" => LaunchServicesPresence::UiElement,
                other => LaunchServicesPresence::Other(other.to_owned()),
            };
        }
    }
    LaunchServicesPresence::Other(trimmed.to_owned())
}

fn query_lsappinfo_presence(pid: i32) -> LaunchServicesPresence {
    let output = Command::new("lsappinfo")
        .args(["info", "-only", "ApplicationType", "-app", &pid.to_string()])
        .output()
        .expect("run lsappinfo");
    parse_lsappinfo_presence(&String::from_utf8_lossy(&output.stdout))
}

fn wait_for_presence(editor: EditorKind, pid: i32, expected: LaunchServicesPresence, stage: &str) {
    let cap = HangCap::new(STATE_TIMEOUT);
    let mut last = query_lsappinfo_presence(pid);
    while last != expected {
        assert!(
            !cap.is_expired(),
            "{}: timed out waiting for LaunchServices presence {expected:?} at {stage}; last observed: {last:?}",
            editor.label(),
        );
        std::thread::sleep(POLL_INTERVAL);
        last = query_lsappinfo_presence(pid);
    }
}

/// Owned short `/tmp/nmd-<pid>-<seq>` directory for macOS Unix domain sockets.
///
/// GNU Emacs `--daemon=<socket>` rejects long `$TMPDIR` paths (such as macOS's
/// `/var/folders/...`) with `daemon: child name too long`.
struct ShortSocketDir {
    dir: PathBuf,
}

impl ShortSocketDir {
    fn create() -> Self {
        let pid = std::process::id();
        let seq = SOCKET_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/nmd-{pid}-{seq}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).expect("create short /tmp socket directory");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 socket directory");
        Self { dir }
    }

    fn socket_path(&self) -> PathBuf {
        self.dir.join("s")
    }
}

impl Drop for ShortSocketDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// RAII guard that unconditionally kills and reaps an owned child unless
/// [`Self::finish_with_status`] confirms it has already exited.
struct OwnedChildGuard {
    child: Option<Child>,
}

impl OwnedChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => {
                let status = child.try_wait()?;
                if status.is_some() {
                    self.child = None;
                }
                Ok(status)
            }
            None => Ok(None),
        }
    }
}

impl Drop for OwnedChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Run a child command with piped stdout/stderr under a bounded [`HangCap`].
///
/// Unlike [`Command::output`], a wedged daemon or client cannot block the test
/// or panic cleanup indefinitely: on timeout the child is killed and reaped.
fn run_command_bounded(
    mut cmd: Command,
    timeout: Duration,
    description: &str,
) -> Result<Output, String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("spawn {description}: {err}"))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let mut guard = OwnedChildGuard::new(child);
    let cap = HangCap::new(timeout);
    let status = loop {
        if let Some(status) = guard
            .try_wait()
            .map_err(|err| format!("poll {description}: {err}"))?
        {
            break status;
        }
        if cap.is_expired() {
            drop(guard);
            let stdout = stdout_thread.join().unwrap_or_default();
            let stderr = stderr_thread.join().unwrap_or_default();
            return Err(format!(
                "{description} timed out after {timeout:?}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr),
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    };

    let stdout = stdout_thread.join().unwrap_or_default();
    let stderr = stderr_thread.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DaemonShutdownOutcome {
    /// Observed exit status from a directly owned foreground daemon child.
    ExitedWithCode(i32),
    /// Double-forked background daemon is reparented to PID 1, so only process
    /// termination (not its exit code) is observable from the test process.
    BackgroundProcessTerminated,
}

enum OwnedDaemonBacking {
    Foreground(Child),
    Background { pid: i32 },
    Stopped,
}

struct DaemonSession {
    editor: EditorKind,
    client_bin: PathBuf,
    _socket_dir: ShortSocketDir,
    socket: PathBuf,
    backing: OwnedDaemonBacking,
    pid: i32,
}

impl DaemonSession {
    fn spawn(
        editor: EditorKind,
        mode: DaemonLaunchMode,
        emacs_bin: &Path,
        client_bin: PathBuf,
    ) -> Self {
        let socket_dir = ShortSocketDir::create();
        let socket = socket_dir.socket_path();

        let mut cmd = Command::new(emacs_bin);
        configure_clean_daemon_env(&mut cmd);
        cmd.args(["-Q", &mode.flag(&socket)]);

        match mode {
            DaemonLaunchMode::Foreground => {
                let child = cmd
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap_or_else(|err| panic!("spawn {} --fg-daemon: {err}", editor.label()));
                let pid = i32::try_from(child.id()).expect("daemon pid fits in i32");
                let mut session = Self {
                    editor,
                    client_bin,
                    _socket_dir: socket_dir,
                    socket,
                    backing: OwnedDaemonBacking::Foreground(child),
                    pid,
                };
                session.wait_until_socket_ready();
                session
            }
            DaemonLaunchMode::Background => {
                let output = run_command_bounded(
                    cmd,
                    STARTUP_TIMEOUT,
                    &format!("{} --daemon", editor.label()),
                )
                .unwrap_or_else(|err| panic!("{err}"));
                assert!(
                    output.status.success(),
                    "{} --daemon failed ({}):\nstdout: {}\nstderr: {}",
                    editor.label(),
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                );
                let mut session = Self {
                    editor,
                    client_bin,
                    _socket_dir: socket_dir,
                    socket,
                    backing: OwnedDaemonBacking::Stopped,
                    pid: 0,
                };
                session.wait_until_socket_ready();
                let pid_text = session.eval_string("(emacs-pid)");
                let pid = pid_text
                    .trim()
                    .parse::<i32>()
                    .unwrap_or_else(|err| panic!("parse (emacs-pid) {pid_text:?}: {err}"));
                session.pid = pid;
                session.backing = OwnedDaemonBacking::Background { pid };
                session
            }
        }
    }

    fn pid(&self) -> i32 {
        self.pid
    }

    fn wait_until_socket_ready(&mut self) {
        let cap = HangCap::new(STARTUP_TIMEOUT);
        while !self.socket.exists() {
            if let OwnedDaemonBacking::Foreground(child) = &mut self.backing
                && let Some(status) = child.try_wait().expect("poll foreground daemon")
            {
                panic!(
                    "{}: foreground daemon exited before creating socket {}: {status}",
                    self.editor.label(),
                    self.socket.display()
                );
            }
            assert!(
                !cap.is_expired(),
                "{}: timed out waiting for daemon socket {}",
                self.editor.label(),
                self.socket.display()
            );
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    fn run_client(&self, args: &[&str]) -> Result<Output, String> {
        let mut cmd = Command::new(&self.client_bin);
        configure_clean_daemon_env(&mut cmd);
        cmd.arg("-s").arg(&self.socket).args(args);
        run_command_bounded(
            cmd,
            CLIENT_TIMEOUT,
            &format!("{} client {args:?}", self.editor.label()),
        )
    }

    fn run_client_ok(&self, args: &[&str]) -> String {
        let output = self.run_client(args).unwrap_or_else(|err| panic!("{err}"));
        assert!(
            output.status.success(),
            "{}: client {args:?} failed ({}):\nstdout: {}\nstderr: {}",
            self.editor.label(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn eval_string(&self, expr: &str) -> String {
        self.run_client_ok(&["-e", expr])
    }

    fn open_gui_frame(&self, extra_args: &[&str]) {
        let mut args = vec!["-c", "-n"];
        args.extend_from_slice(extra_args);
        let _ = self.run_client_ok(&args);
    }

    fn gui_frame_count(&self) -> usize {
        let out = self.eval_string("(length (seq-filter (function window-system) (frame-list)))");
        out.trim()
            .parse::<usize>()
            .unwrap_or_else(|err| panic!("parse gui frame count {out:?}: {err}"))
    }

    fn wait_for_gui_frame_count(&self, expected: usize) {
        let cap = HangCap::new(STATE_TIMEOUT);
        let mut count = self.gui_frame_count();
        while count != expected {
            assert!(
                !cap.is_expired(),
                "{}: timed out waiting for {expected} GUI frames (last observed {count})",
                self.editor.label()
            );
            std::thread::sleep(POLL_INTERVAL);
            count = self.gui_frame_count();
        }
    }

    fn query_gui_frame_snapshot(&self) -> DaemonGuiFrameSnapshot {
        let expr = concat!(
            "(let ((f (car (seq-filter (function window-system) (frame-list))))) ",
            "  (let* ((v (x-server-version f)) ",
            "         (g (frame-geometry f)) ",
            "         (tb (or (cdr (assq (quote tool-bar-size) g)) (cons 0 0)))) ",
            "    (format \"%s|%d|%d|%d|%s|%d|%d|%d|%d|%d|%d|%d|%s|%s\" ",
            "            (x-server-vendor f) ",
            "            (nth 0 v) (nth 1 v) (nth 2 v) ",
            "            (if (null (x-server-max-request-size f)) \"nil\" \"non-nil\") ",
            "            (frame-width f) (frame-height f) ",
            "            (frame-native-width f) (frame-native-height f) ",
            "            (frame-outer-width f) (frame-outer-height f) ",
            "            (cdr tb) ",
            "            (if (equal (frame-parameter f (quote display)) (system-name)) \"t\" \"nil\") ",
            "            (if (equal (terminal-name f) (system-name)) \"t\" \"nil\"))))",
        );
        let raw = self.eval_string(expr);
        DaemonGuiFrameSnapshot::parse_elisp_printed_string(&raw)
    }

    /// Wait until the native macOS window and default NSToolbar have finished
    /// realizing and reporting their outer/toolbar geometry back to Lisp.
    fn wait_for_realized_gui_frame_snapshot(&self, stage: &str) -> DaemonGuiFrameSnapshot {
        let cap = HangCap::new(STATE_TIMEOUT);
        let mut snapshot = self.query_gui_frame_snapshot();
        while snapshot.tool_bar_height <= 0 {
            assert!(
                !cap.is_expired(),
                "{}: timed out waiting for native toolbar geometry at {stage}; last snapshot: {snapshot:?}",
                self.editor.label(),
            );
            std::thread::sleep(POLL_INTERVAL);
            snapshot = self.query_gui_frame_snapshot();
        }
        snapshot
    }

    fn shutdown_cleanly(mut self) -> DaemonShutdownOutcome {
        // Keep `self.backing` intact while waiting so a timeout panic still
        // triggers `Drop` to kill and reap the daemon instead of leaking it.
        let _ = self.run_client(&["-e", "(kill-emacs 0)"]);
        let outcome = match &mut self.backing {
            OwnedDaemonBacking::Foreground(child) => {
                let cap = HangCap::new(STATE_TIMEOUT);
                loop {
                    if let Some(status) = child.try_wait().expect("wait for foreground daemon") {
                        break DaemonShutdownOutcome::ExitedWithCode(status.code().unwrap_or(-1));
                    }
                    assert!(
                        !cap.is_expired(),
                        "{}: foreground daemon did not exit after (kill-emacs 0)",
                        self.editor.label()
                    );
                    std::thread::sleep(POLL_INTERVAL);
                }
            }
            OwnedDaemonBacking::Background { pid } => {
                let pid = *pid;
                let cap = HangCap::new(STATE_TIMEOUT);
                while process_is_alive(pid) {
                    assert!(
                        !cap.is_expired(),
                        "{}: background daemon pid {pid} did not exit after (kill-emacs 0)",
                        self.editor.label()
                    );
                    std::thread::sleep(POLL_INTERVAL);
                }
                DaemonShutdownOutcome::BackgroundProcessTerminated
            }
            OwnedDaemonBacking::Stopped => DaemonShutdownOutcome::ExitedWithCode(0),
        };
        self.backing = OwnedDaemonBacking::Stopped;
        outcome
    }
}

impl Drop for DaemonSession {
    fn drop(&mut self) {
        match std::mem::replace(&mut self.backing, OwnedDaemonBacking::Stopped) {
            OwnedDaemonBacking::Foreground(mut child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            OwnedDaemonBacking::Background { pid } => {
                if process_is_alive(pid) {
                    // Never invoke the client socket during unwind cleanup;
                    // signal the background daemon directly and escalate to SIGKILL.
                    // SAFETY: `pid` is the background daemon spawned by this test.
                    unsafe {
                        libc::kill(pid, libc::SIGTERM);
                    }
                    let cap = HangCap::new(CLEANUP_TIMEOUT);
                    while process_is_alive(pid) && !cap.is_expired() {
                        std::thread::sleep(POLL_INTERVAL);
                    }
                    if process_is_alive(pid) {
                        // SAFETY: `pid` is the background daemon spawned by this test.
                        unsafe {
                            libc::kill(pid, libc::SIGKILL);
                        }
                    }
                }
            }
            OwnedDaemonBacking::Stopped => {}
        }
    }
}

fn process_is_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: `kill(pid, 0)` performs only an existence check.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

fn configure_clean_daemon_env(cmd: &mut Command) {
    cmd.env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("TERM", "xterm");
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DaemonGuiFrameSnapshot {
    vendor: String,
    version: [i64; 3],
    max_request_size_nil: bool,
    cols: i64,
    lines: i64,
    native_width: i64,
    native_height: i64,
    outer_width: i64,
    outer_height: i64,
    tool_bar_height: i64,
    display_matches_system_name: bool,
    terminal_matches_system_name: bool,
}

impl DaemonGuiFrameSnapshot {
    fn parse_elisp_printed_string(raw: &str) -> Self {
        let trimmed = raw.trim();
        let inner = trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or_else(|| panic!("expected quoted Elisp string, got: {raw:?}"));
        let parts: Vec<&str> = inner.split('|').collect();
        assert_eq!(
            parts.len(),
            14,
            "malformed daemon GUI snapshot ({raw:?}): {parts:?}"
        );
        let int = |idx: usize| {
            parts[idx]
                .parse::<i64>()
                .unwrap_or_else(|err| panic!("field {idx} ({:?}) in {raw:?}: {err}", parts[idx]))
        };
        Self {
            vendor: parts[0].to_owned(),
            version: [int(1), int(2), int(3)],
            max_request_size_nil: parts[4] == "nil",
            cols: int(5),
            lines: int(6),
            native_width: int(7),
            native_height: int(8),
            outer_width: int(9),
            outer_height: int(10),
            tool_bar_height: int(11),
            display_matches_system_name: parts[12] == "t",
            terminal_matches_system_name: parts[13] == "t",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DaemonLifecycleObservation {
    initial_snapshot: DaemonGuiFrameSnapshot,
    reopened_snapshot: DaemonGuiFrameSnapshot,
}

fn observe_daemon_gui_lifecycle(
    editor: EditorKind,
    mode: DaemonLaunchMode,
    emacs_bin: &Path,
    client_bin: PathBuf,
) -> DaemonLifecycleObservation {
    let session = DaemonSession::spawn(editor, mode, emacs_bin, client_bin);
    let pid = session.pid();

    // 1. Before any GUI frame opens, the daemon must not appear in the Dock.
    assert_eq!(
        query_lsappinfo_presence(pid),
        LaunchServicesPresence::Unregistered,
        "{}: daemon should not register as a LaunchServices app before opening a GUI frame",
        editor.label(),
    );

    // 2. Opening two GUI frames (default macOS "ns" display + explicit "-d other")
    //    must promote the process to Foreground.
    session.open_gui_frame(&[]);
    session.open_gui_frame(&["-d", "other"]);
    session.wait_for_gui_frame_count(2);
    wait_for_presence(
        editor,
        pid,
        LaunchServicesPresence::Foreground,
        "after opening two GUI frames",
    );
    let initial_snapshot = session.wait_for_realized_gui_frame_snapshot("initial open");
    assert_eq!(initial_snapshot.vendor, "Apple");
    assert_eq!(initial_snapshot.version[0], 10);
    assert_eq!(initial_snapshot.version[1], 3);
    assert!(
        initial_snapshot.version[2] > 1138,
        "AppKit release version must exceed macOS 10.7 baseline: {initial_snapshot:?}"
    );
    assert!(initial_snapshot.max_request_size_nil);
    assert!(initial_snapshot.display_matches_system_name);
    assert!(initial_snapshot.terminal_matches_system_name);

    // 3. Closing one of two GUI frames must keep the daemon in Foreground.
    let _ = session
        .eval_string("(delete-frame (car (seq-filter (function window-system) (frame-list))))");
    session.wait_for_gui_frame_count(1);
    let soak = NegativeSoak::observe(MIN_NEGATIVE_SOAK, POLL_INTERVAL, || {
        let presence = query_lsappinfo_presence(pid);
        assert_eq!(
            presence,
            LaunchServicesPresence::Foreground,
            "{}: daemon must remain Foreground while one GUI frame is still open",
            editor.label(),
        );
        presence
    });
    assert_eq!(*soak.last_receipt(), LaunchServicesPresence::Foreground);

    // 4. Closing the last GUI frame must demote the daemon out of the Dock.
    let _ =
        session.eval_string("(dolist (f (frame-list)) (when (window-system f) (delete-frame f)))");
    session.wait_for_gui_frame_count(0);
    wait_for_presence(
        editor,
        pid,
        LaunchServicesPresence::BackgroundOnly,
        "after closing the last GUI frame",
    );

    // 5. Reopening a GUI frame must promote back to Foreground with matching geometry.
    session.open_gui_frame(&[]);
    session.wait_for_gui_frame_count(1);
    wait_for_presence(
        editor,
        pid,
        LaunchServicesPresence::Foreground,
        "after reopening a GUI frame",
    );
    let reopened_snapshot = session.wait_for_realized_gui_frame_snapshot("reopen");

    // 6. Clean daemon shutdown.
    let expected_shutdown = match mode {
        DaemonLaunchMode::Foreground => DaemonShutdownOutcome::ExitedWithCode(0),
        DaemonLaunchMode::Background => DaemonShutdownOutcome::BackgroundProcessTerminated,
    };
    assert_eq!(
        session.shutdown_cleanly(),
        expected_shutdown,
        "{}: unexpected daemon shutdown outcome",
        editor.label()
    );

    DaemonLifecycleObservation {
        initial_snapshot,
        reopened_snapshot,
    }
}

fn attested_gnu_binaries() -> (PathBuf, PathBuf) {
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let emacs_bin = oracle.executable_path();
    let client_bin = emacs_bin
        .parent()
        .expect("oracle binary has parent directory")
        .join("emacsclient");
    assert!(
        client_bin.is_file(),
        "expected emacsclient sibling next to attested oracle at {}",
        client_bin.display()
    );
    (emacs_bin, client_bin)
}

fn neomacs_binaries() -> (PathBuf, PathBuf) {
    let root = neomacs_infra::workspace_root();
    let resolved = neomacs_test_env::resolve_neomacs_binary(&root);
    let client_bin = resolved.companion_path(CompanionBinary::NeomacsClient);
    let emacs_bin = resolved.into_path_buf();
    assert!(
        emacs_bin.is_file(),
        "expected neomacs binary at {}",
        emacs_bin.display()
    );
    assert!(
        client_bin.is_file(),
        "expected neomacsclient sibling at {}",
        client_bin.display()
    );
    (emacs_bin, client_bin)
}

#[test]
fn macos_fg_daemon_dock_presence_and_window_server_match_gnu() {
    let (gnu_bin, gnu_client) = attested_gnu_binaries();
    let (neo_bin, neo_client) = neomacs_binaries();

    let gnu = observe_daemon_gui_lifecycle(
        EditorKind::GnuOracle,
        DaemonLaunchMode::Foreground,
        &gnu_bin,
        gnu_client,
    );
    let neo = observe_daemon_gui_lifecycle(
        EditorKind::Neomacs,
        DaemonLaunchMode::Foreground,
        &neo_bin,
        neo_client,
    );

    assert_eq!(
        neo.initial_snapshot, gnu.initial_snapshot,
        "foreground daemon initial GUI frame snapshot diverged from GNU Emacs 31.1"
    );
    assert_eq!(
        neo.reopened_snapshot, gnu.reopened_snapshot,
        "foreground daemon reopened GUI frame snapshot diverged from GNU Emacs 31.1"
    );
}

#[test]
fn macos_background_daemon_dock_presence_and_reopen_match_gnu() {
    let (gnu_bin, gnu_client) = attested_gnu_binaries();
    let (neo_bin, neo_client) = neomacs_binaries();

    let gnu = observe_daemon_gui_lifecycle(
        EditorKind::GnuOracle,
        DaemonLaunchMode::Background,
        &gnu_bin,
        gnu_client,
    );
    let neo = observe_daemon_gui_lifecycle(
        EditorKind::Neomacs,
        DaemonLaunchMode::Background,
        &neo_bin,
        neo_client,
    );

    assert_eq!(
        neo.initial_snapshot, gnu.initial_snapshot,
        "background daemon initial GUI frame snapshot diverged from GNU Emacs 31.1"
    );
    assert_eq!(
        neo.reopened_snapshot, gnu.reopened_snapshot,
        "background daemon reopened GUI frame snapshot diverged from GNU Emacs 31.1"
    );
}

#[test]
fn lsappinfo_presence_parser_handles_all_macos_states() {
    assert_eq!(
        parse_lsappinfo_presence(""),
        LaunchServicesPresence::Unregistered
    );
    assert_eq!(
        parse_lsappinfo_presence("\"ApplicationType\"=[ NULL ]\n"),
        LaunchServicesPresence::Unregistered
    );
    assert_eq!(
        parse_lsappinfo_presence("\"ApplicationType\"=\"Foreground\"\n"),
        LaunchServicesPresence::Foreground
    );
    assert_eq!(
        parse_lsappinfo_presence(
            "[ NULL ]  ASN:0x0-0x24b24b:\n !cgsConnection type=\"Foreground\" Version=[ NULL ]"
        ),
        LaunchServicesPresence::Foreground
    );
    assert_eq!(
        parse_lsappinfo_presence("ASN:0x0-0x1 type=\"BackgroundOnly\""),
        LaunchServicesPresence::BackgroundOnly
    );
    assert_eq!(
        parse_lsappinfo_presence("ASN:0x0-0x2 type=\"UIElement\""),
        LaunchServicesPresence::UiElement
    );
}
