#![cfg(unix)]
#![expect(
    clippy::disallowed_methods,
    reason = "test-support harness stimulus: fixtures, logs, and scratch trees this test-only crate creates; not a published artifact."
)]
//! TUI comparison test harness for Neomacs vs GNU Emacs.
//!
//! Spawns both editors in isolated pseudo-terminals, feeds identical
//! keystrokes, and compares the rendered screen cell by cell using the
//! `vt100` virtual terminal emulator.
//!
//! # Architecture
//!
//! - [`TuiSession`] wraps a child process in a PTY with a `vt100::Parser`.
//!   Call [`TuiSession::send`] to type keys and [`TuiSession::read`] to
//!   advance the parser. [`TuiSession::screen`] returns the current
//!   virtual screen. With `NEOMACS_TUI_RECORD=on`, each session also writes an
//!   asciicast v3 recording under `target/tui-recordings`. The PTY transport
//!   assigns one FIFO order to output, committed input prefixes, resize and
//!   marker events. Parser and recorder consume that same order. Known editor
//!   startup remains explicitly NotCertified, with the legacy readiness policy;
//!   an ordered transport fence does not certify native startup completion.
//!
//!   `NEOMACS_TUI_RECORD_DELAY_MS` remains a human playback aid applied only
//!   after recorded writes (default2000ms,0disables). It is never a readiness
//!   witness. CI records with0so tests retain their unpaced schedule; paced
//!   diagnostics can trigger idle timers and are not graded evidence.
//!
//! - [`emacs_key`] translates Emacs key descriptions (`"C-x"`, `"M-x"`,
//!   `"RET"`) into the raw bytes a terminal would send.
//!
//! - [`compare_displays`] compares the complete visible display through one
//!   exact contract: geometry, exact text, resolved RGB colors, full style
//!   classes, wrapping, and cursor state.
//!
//! - [`diff_screens`] remains available for tests that intentionally inspect
//!   raw terminal cells or exact palette values.

use neomacs_test_env::{CanonicalEnvironment, CanonicalProfile};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, Instant};

#[cfg(test)]
mod cell_assertion_guard_test;
pub mod launch;
mod observation;
pub mod oracle;
#[cfg(test)]
mod oracle_guard_test;
mod pty_output;
mod recording;
pub mod startup;
pub mod timing;
#[cfg(test)]
mod wall_clock_guard_test;

pub use launch::TuiLaunch;
pub use observation::{FencedTerminal, TuiObservationError};
pub use oracle::{assert_neomacs_dumped_runtime, gnu_oracle_program, gnu_oracle_stamp};
pub use pty_output::{NonblockingWriteError, write_all_nonblocking_pty_within};
use pty_output::{ObservationCursor, PtyOutputEvent, PtyOutputKind, PtyOutputPump};
pub use recording::TuiRecordingScope;
use recording::{
    RecordingConfig, RecordingExitStatus, RecordingIdentity, SessionRecording, TerminalSize,
};
use startup::{SessionName, StartupObservation};
pub use timing::{
    HangCap, MAX_POLL_SLICE, MIN_HANG_CAP, MIN_NEGATIVE_SOAK, NegativeSoak, NegativeSoakReceipt,
    unique_nonce,
};

// ── Session ──────────────────────────────────────────────────────────

/// Default terminal size for tests.
pub const COLS: u16 = 160;
pub const ROWS: u16 = 50;

/// One `--eval` argv element that silences GNU's async native-comp chatter
/// (jit compilation, warning reports, and any compiler subprocess) so the
/// oracle screen stays focused on the behavior under test.
///
/// Every form here must evaluate cleanly on ANY GNU build. An error in the
/// startup `--eval` aborts GNU's startup sequence before the *scratch*
/// message is inserted, painting an empty buffer whose echo area holds the
/// error -- every pair comparison against that session then fails (CI's
/// `emacs-nox` 29.3, where `warning-suppress-types` is void because
/// warnings.el is not preloaded and comp-run.el -- which `(defvar
/// warning-suppress-types)` -- only loads in native-comp builds). Hence the
/// `boundp` guard; `set` on an unbound symbol is safe.
pub const QUIET_NATIVE_COMP_EVAL: &str = "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent)(when(boundp'warning-suppress-types)(push'(native-compiler)warning-suppress-types))(mapc'kill-process(process-list)))";

/// One `--eval` argv element that turns off `execute-extended-command`'s
/// asynchronous binding/shortening suggestion.
///
/// The suggestion is an echo-area transient: two seconds after a command that
/// has no key binding (or a shorter M-x name), EEC shows it with `sit-for` for
/// another two seconds, then restores whatever the command itself wrote. A
/// full-grid comparison samples the echo area once, and the two editors run
/// their own command loops, so under a loaded CI shard their four-second
/// windows can be seconds apart: the same sampled row is then GNU's restored
/// message against Neomacs's suggestion (or the reverse) even though both
/// execute the identical Lisp. Tests whose subject is not that transient get it
/// off in both editors; `mx_suggestion` and source_navigation's suggestion case
/// re-enable it explicitly.
pub const QUIET_MX_SUGGESTION_EVAL: &str = "--eval=(setq suggest-key-bindings nil)";

/// One `--eval` argv element that keeps a timer pending while GNU reads a
/// bracketed paste.
///
/// `xterm--pasted-text` (lisp/term/xterm.el) reads each character with a
/// timeout of `most-positive-fixnum` seconds. When the rest of the paste has
/// not arrived yet, `wait_reading_process_output` (src/process.c) hands that
/// timeout to `select` unless a timer is due earlier. macOS refuses it as too
/// large, `read-event` signals `(file-error "Failed select" "Invalid
/// argument")`, and GNU takes what is left of the paste for typed keys.
/// Most of the time `undo-auto--boundary-timer` hides this: it is pending for
/// ten seconds after an edit.
const BOUND_PASTE_WAIT_EVAL: &str = "--eval=(advice-add 'xterm--pasted-text :around (lambda (read) (let ((bound (run-with-timer 86400 nil #'ignore))) (unwind-protect (funcall read) (cancel-timer bound)))))";

/// The arguments with which this host's GNU Emacs reads every bracketed paste
/// whole, however the terminal splits it.
pub(crate) fn gnu_whole_paste_args() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &[BOUND_PASTE_WAIT_EVAL]
    } else {
        &[]
    }
}

/// Initial terminal identity and geometry for a TUI process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TuiTerminalConfig {
    terminal_type: String,
    rows: u16,
    columns: u16,
}

impl TuiTerminalConfig {
    pub fn new(terminal_type: impl Into<String>, rows: u16, columns: u16) -> Self {
        assert!(rows != 0, "TUI terminal rows must be non-zero");
        assert!(columns != 0, "TUI terminal columns must be non-zero");
        Self {
            terminal_type: terminal_type.into(),
            rows,
            columns,
        }
    }
}

impl Default for TuiTerminalConfig {
    fn default() -> Self {
        Self::new("screen-256color", ROWS, COLS)
    }
}

/// Result of driving a TUI process until it exits or exhausts its budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TuiProcessOutcome {
    Exited,
    TimedOut,
}

/// The ERASE character a test PTY reports to the editor it hosts.
///
/// This is the byte `stty -a` shows as `erase` and the one GNU publishes as
/// `tty-erase-char` (`init_sys_modes`, src/sysdep.c:1130). It is not cosmetic:
/// `normal-erase-is-backspace-setup-frame` (lisp/simple.el:11093) turns the
/// mode on only when the terminal erases with `^H`, and the mode then
/// `key-translate`s `C-h` to `DEL`. A suite that only ever runs on the pty
/// default is blind to every behaviour that decision gates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PtyEraseChar {
    /// Leave the pty's own default, which on Linux is DEL (`^?`, 0x7f). Most
    /// real terminals are configured this way, and it leaves
    /// `normal-erase-is-backspace-mode` off.
    TerminalDefault,
    /// Erase with Backspace (`^H`, 0x08), the configuration under which GNU
    /// enables `normal-erase-is-backspace-mode` so Backspace deletes a
    /// character instead of opening the help prefix.
    Backspace,
}

/// Apply [`PtyEraseChar`] to the pty slave before the child is spawned, so the
/// editor's first `tcgetattr` already sees it.
fn set_pty_erase_char(pts: &pty_process::blocking::Pts, erase: PtyEraseChar) {
    let byte = match erase {
        // Leaving the default untouched keeps every existing test's terminal
        // byte-for-byte what it was before this option existed.
        PtyEraseChar::TerminalDefault => return,
        PtyEraseChar::Backspace => 0x08,
    };
    let fd = std::os::fd::AsRawFd::as_raw_fd(pts);
    // SAFETY: `fd` is the pts we are about to hand to the child; tcgetattr
    // only fills the termios out-parameter and tcsetattr only reads it.
    unsafe {
        let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
        assert_eq!(
            libc::tcgetattr(fd, termios.as_mut_ptr()),
            0,
            "tcgetattr on the test pty"
        );
        let mut termios = termios.assume_init();
        termios.c_cc[libc::VERASE] = byte;
        assert_eq!(
            libc::tcsetattr(fd, libc::TCSANOW, &termios),
            0,
            "tcsetattr on the test pty"
        );
    }
}

/// A test-owned temporary directory that removes its whole tree on drop.
///
/// Keep this value alive for as long as any editor may access a path beneath
/// it. Returning a bare [`PathBuf`] from a fixture constructor loses that
/// ownership fact and leaves the directory behind after the test exits.
pub struct TuiTempDirectory {
    _owner: tempfile::TempDir,
    path: PathBuf,
}

impl TuiTempDirectory {
    /// Create an isolated fixture root with a recognizable name prefix.
    pub fn new(prefix: &str) -> Self {
        let owner = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .expect("create TUI fixture temp directory");
        let path = owner.path().to_path_buf();
        Self {
            _owner: owner,
            path,
        }
    }

    /// Create an isolated fixture directory beneath a private owned parent.
    ///
    /// Use this when a program displays metadata for `..`: activity in the
    /// system temporary directory cannot then perturb the observable parent.
    pub fn new_with_private_parent(prefix: &str, directory_name: impl AsRef<Path>) -> Self {
        let owner = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .expect("create TUI fixture parent directory");
        let path = owner.path().join(
            ::neomacs_test_env::RelativeTestPath::new(directory_name)
                .expect("relative test fixture path"),
        );
        std::fs::create_dir(&path).expect("create nested TUI fixture directory");
        Self {
            _owner: owner,
            path,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Deref for TuiTempDirectory {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.path()
    }
}

impl AsRef<Path> for TuiTempDirectory {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

/// A test-owned file whose private parent directory is removed on drop.
///
/// The wrapper dereferences to the file path, while retaining the directory
/// guard that makes cleanup unconditional during ordinary test unwinding.
pub struct TuiTempFile {
    _directory: TuiTempDirectory,
    path: PathBuf,
}

impl TuiTempFile {
    pub fn new(prefix: &str, file_name: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> Self {
        let directory = TuiTempDirectory::new(prefix);
        let path = directory.join(file_name);
        std::fs::write(&path, contents).expect("write TUI temporary fixture file");
        Self {
            _directory: directory,
            path,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Deref for TuiTempFile {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.path()
    }
}

impl AsRef<Path> for TuiTempFile {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

/// Whether a session directory belongs to the harness or its caller.
///
/// The enum couples the path with its cleanup policy. An owned directory
/// cannot be represented without its RAII guard, while a borrowed directory
/// can never accidentally enter the cleanup path.
enum SessionDirectory {
    Owned(TuiTempDirectory),
    Borrowed(PathBuf),
}

impl SessionDirectory {
    fn for_launch(path: Option<PathBuf>, kind: &str, name: &str) -> Self {
        match path {
            Some(path) => Self::Borrowed(path),
            None => {
                let safe_name = name
                    .chars()
                    .map(|ch| {
                        if ch.is_ascii_alphanumeric() {
                            ch.to_ascii_lowercase()
                        } else {
                            '-'
                        }
                    })
                    .collect::<String>();
                Self::Owned(TuiTempDirectory::new(&format!(
                    "neomacs-tui-test-{kind}-{safe_name}-"
                )))
            }
        }
    }

    fn path(&self) -> &Path {
        match self {
            Self::Owned(directory) => directory.path(),
            Self::Borrowed(path) => path,
        }
    }
}

/// A TUI editor session running inside an isolated PTY.
pub struct TuiSession {
    output_pump: PtyOutputPump,
    _child: std::process::Child,
    terminal: SessionTerminal,
    startup: StartupObservation,
    // Pacing around every recorded key send: zero unless this session
    // records, so `send` sleeps nowhere on a graded run. Only
    // `RecordingConfig` can produce a non-zero value.
    recording_delay: Duration,
    #[cfg(test)]
    committed_inputs: usize,
    #[cfg(test)]
    pacing_observer: Option<std::sync::Arc<std::sync::Mutex<Vec<(Duration, usize)>>>>,
    home: SessionDirectory,
    // Keep TMPDIR isolated per session: interactive Org chooses one of only
    // 1,000 babel-stable names there and cleans it from kill-emacs-hook. A
    // shared pool makes parallel/repeated tests contend on that finite space.
    _tmp: SessionDirectory,
    /// The child's transport closed (exit or EOF on the PTY). A waiting
    /// observer must fail loudly instead of spinning out its whole budget on
    /// a screen that can no longer change.
    finished: bool,
    pub name: SessionName,
}

impl TuiSession {
    /// Spawn `cmd` (e.g. `"emacs -nw -Q"`) in a new PTY.
    pub fn spawn(cmd: &str, name: &str) -> Self {
        Self::spawn_launch(TuiLaunch::from(cmd), name)
    }

    /// Spawn a structured process description in a new PTY.
    pub fn spawn_launch(launch: TuiLaunch, name: &str) -> Self {
        Self::spawn_launch_with_erase_char(launch, name, PtyEraseChar::TerminalDefault)
    }

    /// Spawn a structured process under a caller-provided recording scope.
    ///
    /// Package suites use this to group both editor recordings under the
    /// package scenario rather than under harness implementation details.
    pub fn spawn_launch_in_scope(launch: TuiLaunch, name: &str, scope: TuiRecordingScope) -> Self {
        Self::spawn_launch_with_scope_terminal_and_erase_char(
            launch,
            name,
            scope,
            TuiTerminalConfig::default(),
            PtyEraseChar::TerminalDefault,
        )
    }

    /// Spawn a structured process with an explicit terminal type and initial
    /// geometry.
    ///
    /// Direct terminal probes use this path so they retain the same process,
    /// lifecycle, and recording behavior as ordinary parity sessions.
    pub fn spawn_launch_on_terminal(
        launch: TuiLaunch,
        name: &str,
        terminal: TuiTerminalConfig,
    ) -> Self {
        Self::spawn_launch_with_scope_terminal_and_erase_char(
            launch,
            name,
            TuiRecordingScope::current(),
            terminal,
            PtyEraseChar::TerminalDefault,
        )
    }

    /// Spawn a structured process description in a new PTY whose ERASE
    /// character is ERASE.
    ///
    /// The ERASE byte is what `stty -a` reports and what GNU reads into
    /// `tty-erase-char` (`init_sys_modes`, src/sysdep.c:1130). It decides
    /// whether `normal-erase-is-backspace-mode` turns on, so a terminal that
    /// erases with `^H` exercises an entirely different key-translation path
    /// from the pty default of `^?`.
    pub fn spawn_launch_with_erase_char(
        launch: TuiLaunch,
        name: &str,
        erase: PtyEraseChar,
    ) -> Self {
        Self::spawn_launch_with_scope_terminal_and_erase_char(
            launch,
            name,
            TuiRecordingScope::current(),
            TuiTerminalConfig::default(),
            erase,
        )
    }

    fn spawn_launch_with_scope_terminal_and_erase_char(
        launch: TuiLaunch,
        name: &str,
        scope: TuiRecordingScope,
        terminal: TuiTerminalConfig,
        erase: PtyEraseChar,
    ) -> Self {
        let config = RecordingConfig::parse(
            std::env::var_os(NEOMACS_TUI_RECORD).as_deref(),
            std::env::var_os(NEOMACS_TUI_RECORD_DELAY_MS).as_deref(),
        )
        .unwrap_or_else(|message| panic!("{message}"));
        let root = tui_recording_root();
        Self::spawn_launch_with_recording(
            launch,
            name,
            terminal,
            erase,
            config,
            &root,
            scope.session(name),
        )
    }

    fn spawn_launch_with_recording(
        launch: TuiLaunch,
        name: &str,
        terminal: TuiTerminalConfig,
        erase: PtyEraseChar,
        recording: RecordingConfig,
        recording_root: &Path,
        recording_identity: RecordingIdentity,
    ) -> Self {
        let startup = launch.startup;
        let (pty, pts) = pty_process::blocking::open().expect("open pty");
        pty.resize(pty_process::Size::new(terminal.rows, terminal.columns))
            .expect("resize pty");
        set_pty_erase_char(&pts, erase);
        let damage_report_tag = recording_identity.damage_report_tag();
        let session_recording = SessionRecording::start(
            recording.policy(),
            recording_root,
            recording_identity,
            &terminal.terminal_type,
            TerminalSize::new(terminal.rows, terminal.columns),
        )
        .expect("create TUI recording");

        let supplied_home = launch.environment_value("HOME").map(PathBuf::from);
        let supplied_tmp = launch.environment_value("TMPDIR").map(PathBuf::from);
        let home = SessionDirectory::for_launch(supplied_home, "home", name);
        let tmp = SessionDirectory::for_launch(supplied_tmp, "tmp", name);
        if matches!(&home, SessionDirectory::Owned(_)) {
            std::fs::create_dir_all(home.path().join(".emacs.d"))
                .expect("create isolated tui test HOME");
        }
        // The canonical pins (locale, TZ, login/full name, host, mail, HOME,
        // TMPDIR) come from the one builder every harness shares; per-launch
        // overrides below are applied after them, and the per-terminal TERM
        // and geometry after those.
        let canonical = CanonicalEnvironment::new(
            CanonicalProfile::Tui,
            home.path(),
            tmp.path(),
            neomacs_infra::workspace_root(),
        )
        .expect("canonical TUI environment");

        let TuiLaunch {
            program,
            args,
            env: environment,
            env_remove: removed_environment,
            current_dir,
            startup: _,
        } = launch;
        let mut command = pty_process::blocking::Command::new(program);
        for arg in args {
            command = command.arg(arg);
        }
        let (canonical_pairs, canonical_removals) = canonical.apply_env_pairs();
        for (name, value) in canonical_pairs {
            command = command.env(name, value);
        }
        for name in canonical_removals {
            command = command.env_remove(name);
        }
        command = command
            .env("TERM", &terminal.terminal_type)
            .env("COLUMNS", terminal.columns.to_string())
            .env("LINES", terminal.rows.to_string());
        // The mode line's mule-info segment exposes every coding default, and
        // those follow the ambient locale: under the C locale GNU and Neomacs
        // still diverge (GNU "--" vs Neomacs "U=="), so a runner that comes up
        // without LANG fails every paired comparison at the mode line.  The
        // Tui profile pins C.UTF-8 for both sessions (and is also what keeps
        // a nil `text-quoting-style' equal on both sides,
        // src/emacs.c:1653-1656, src/doc.c:638-650).
        for var in [
            "RUST_LOG",
            "NEOMACS_LOG_FILE",
            "NEOMACS_LOG_TO_FILE",
            "NEOMACS_DUMP_TTY_GLYPHS",
        ] {
            if let Some(value) = std::env::var_os(var) {
                command = command.env(var, value);
            }
        }
        // NEOMACS_TTY_DAMAGE=verify appends the frames of every editor the
        // suite starts to one report: name the test and session of each line.
        if std::env::var_os("NEOMACS_TTY_DAMAGE_REPORT_FILE").is_some() {
            command = command.env("NEOMACS_TTY_DAMAGE_REPORT_TAG", damage_report_tag);
        }
        for name in removed_environment {
            command = command.env_remove(name);
        }
        for (name, value) in environment {
            command = command.env(name, value);
        }
        if let Some(current_dir) = current_dir {
            command = command.current_dir(current_dir);
        }

        // Start draining before the child can emit its first byte. GNU makes
        // the shared slave description nonblocking while checking input, so
        // even startup output can otherwise overrun the PTY queue.
        let mut output_pump = PtyOutputPump::start(pty, name).expect("start PTY output pump");
        let child = match command.spawn(pts) {
            Ok(child) => child,
            Err(error) => {
                let joined = output_pump.finish();
                panic!("spawn TUI editor failed: {error}; transport cleanup: {joined:?}");
            }
        };

        let parser = vt100::Parser::new(terminal.rows, terminal.columns, 0);

        TuiSession {
            output_pump,
            _child: child,
            terminal: SessionTerminal {
                parser,
                recent_output: Vec::new(),
                recording: session_recording,
                observations: ObservationCursor::default(),
                transport_state: ObservedTransportState::Open,
            },
            startup,
            recording_delay: recording.delay(),
            #[cfg(test)]
            committed_inputs: 0,
            #[cfg(test)]
            pacing_observer: None,
            home,
            _tmp: tmp,
            finished: false,
            name: SessionName::new(name, startup),
        }
    }

    #[cfg(test)]
    fn spawn_launch_for_recording_test(
        launch: TuiLaunch,
        name: &str,
        terminal: TuiTerminalConfig,
        recording: RecordingConfig,
        root: &Path,
        identity: RecordingIdentity,
    ) -> Self {
        Self::spawn_launch_with_recording(
            launch,
            name,
            terminal,
            PtyEraseChar::TerminalDefault,
            recording,
            root,
            identity,
        )
    }

    /// Spawn GNU Emacs in TUI mode.
    pub fn gnu_emacs(extra_args: &str) -> Self {
        Self::gnu_emacs_with_erase_char(extra_args, PtyEraseChar::TerminalDefault)
    }

    fn gnu_emacs_launch(extra_args: &str) -> TuiLaunch {
        // Keep the GNU oracle focused on TUI behavior.  On NixOS the async
        // native compiler can fail after startup and pop *Warnings*, which
        // pollutes the rendered screen unrelated to the command under test.
        // The suite's hardcoded face colours are truecolor RGB values; without
        // COLORTERM GNU reports 256 palette cells (display-color-cells 256) and
        // downsamples every #RRGGBB face to an index (measured: Idx(211) for
        // Rgb(238,121,159)). GitHub runners export no COLORTERM, so pin the
        // terminal both editors see, the same way package_scenario does.
        TuiLaunch::new(crate::gnu_oracle_program().as_os_str())
            .with_uncertified_startup()
            .args([
                "-nw",
                "-Q",
                "-no-comp-spawn",
                QUIET_NATIVE_COMP_EVAL,
                QUIET_MX_SUGGESTION_EVAL,
            ])
            .args(gnu_whole_paste_args())
            .env("COLORTERM", "truecolor")
            .args(extra_args.split_whitespace())
    }

    /// Spawn GNU Emacs in TUI mode on a PTY whose ERASE character is ERASE.
    pub fn gnu_emacs_with_erase_char(extra_args: &str, erase: PtyEraseChar) -> Self {
        Self::spawn_launch_with_erase_char(Self::gnu_emacs_launch(extra_args), "GNU", erase)
    }

    /// Spawn GNU Emacs in TUI mode with additional environment values.
    ///
    /// The per-launch values are applied after the canonical TUI environment,
    /// so `TMPDIR` here replaces the ambient/session one.  A test that owns a
    /// short temporary root uses this instead of inheriting a deep ambient
    /// `TMPDIR`.
    pub fn gnu_emacs_with_env(extra_args: &str, env: &[(&str, &std::ffi::OsStr)]) -> Self {
        Self::spawn_launch_with_erase_char(
            Self::gnu_emacs_launch(extra_args)
                .envs(env.iter().map(|(name, value)| (*name, *value))),
            "GNU",
            PtyEraseChar::TerminalDefault,
        )
    }

    /// Spawn GNU Emacs on a terminal with explicit TERM and geometry.
    pub fn gnu_emacs_on_terminal(extra_args: &str, terminal: TuiTerminalConfig) -> Self {
        Self::spawn_launch_on_terminal(Self::gnu_emacs_launch(extra_args), "GNU", terminal)
    }

    /// Spawn Neomacs in TUI mode.
    ///
    /// `NEOMACS_BIN` can override the binary path. Otherwise, the
    /// harness uses `target/release/neomacs`.
    pub fn neomacs(extra_args: &str) -> Self {
        Self::neomacs_with_erase_char(extra_args, PtyEraseChar::TerminalDefault)
    }

    fn neomacs_launch(extra_args: &str) -> TuiLaunch {
        let workspace = workspace_root();
        let bin = neomacs_binary_path(&workspace);
        assert!(
            bin.exists(),
            "neomacs binary not found at {}\nRun `cargo xtask fresh-build --release` \
             or set NEOMACS_BIN.",
            bin.display()
        );
        TuiLaunch::new(bin.as_os_str())
            .with_uncertified_startup()
            .args(["-nw", "-Q", QUIET_MX_SUGGESTION_EVAL])
            .env("COLORTERM", "truecolor")
            .args(extra_args.split_whitespace())
    }

    /// Spawn Neomacs in TUI mode on a PTY whose ERASE character is ERASE.
    pub fn neomacs_with_erase_char(extra_args: &str, erase: PtyEraseChar) -> Self {
        Self::spawn_launch_with_erase_char(Self::neomacs_launch(extra_args), "NEO", erase)
    }

    /// Spawn Neomacs in TUI mode with additional environment values.
    ///
    /// See [`Self::gnu_emacs_with_env`] for the ordering guarantee.
    pub fn neomacs_with_env(extra_args: &str, env: &[(&str, &std::ffi::OsStr)]) -> Self {
        Self::spawn_launch_with_erase_char(
            Self::neomacs_launch(extra_args).envs(env.iter().map(|(name, value)| (*name, *value))),
            "NEO",
            PtyEraseChar::TerminalDefault,
        )
    }

    /// Spawn Neomacs on a terminal with explicit TERM and geometry.
    pub fn neomacs_on_terminal(extra_args: &str, terminal: TuiTerminalConfig) -> Self {
        Self::spawn_launch_on_terminal(Self::neomacs_launch(extra_args), "NEO", terminal)
    }

    /// Read PTY output until the editor has been quiet for
    /// `IDLE_CUTOFF` *after at least one byte has arrived*, or
    /// `max_timeout` elapses — whichever comes first. Feeds whatever
    /// it reads into the vt100 parser.
    ///
    /// The `max_timeout` argument is a safety cap, not the expected
    /// runtime: a TUI editor that starts emitting within 100 ms and
    /// finishes within another 200 ms will return after ~300 ms, not
    /// after the full timeout. The "saw at least one byte" gate
    /// guards against returning immediately after a `send_keys()`
    /// that the editor hasn't yet begun to process.
    pub fn read(&mut self, max_timeout: Duration) {
        /// How long a PTY must be quiet *after* the first byte to
        /// count as settled. Tune up if editors start pausing
        /// mid-render longer than this.
        const IDLE_CUTOFF: Duration = Duration::from_millis(300);
        /// Each channel wait lasts at most this long before we re-check idle /
        /// max-deadline conditions.
        const RECEIVE_SLICE: Duration = Duration::from_millis(50);
        let max_deadline = Instant::now() + max_timeout;
        let mut last_activity: Option<Instant> = None;
        loop {
            self.terminal
                .recording
                .flush_if_due()
                .expect("flush TUI recording");

            // Drain everything the independent reader has already observed
            // before deciding that the child is idle.
            loop {
                match self.output_pump.try_recv() {
                    Ok(event) => match self.apply_output_event(event) {
                        PtyReadProgress::Activity(observed_at) => {
                            last_activity = Some(
                                last_activity.map_or(observed_at, |last| last.max(observed_at)),
                            );
                        }
                        PtyReadProgress::Finished => {
                            self.finished = true;
                            return;
                        }
                    },
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.terminal
                            .require_owner_closed()
                            .expect("PTY owner disconnected without closure");
                        self.finished = true;
                        return;
                    }
                }
            }

            let now = Instant::now();
            if now >= max_deadline {
                break;
            }
            if let Some(last) = last_activity
                && now.duration_since(last) >= IDLE_CUTOFF
            {
                break;
            }
            let wait = max_deadline
                .saturating_duration_since(now)
                .min(RECEIVE_SLICE);
            match self.output_pump.recv_timeout(wait) {
                Ok(event) => match self.apply_output_event(event) {
                    PtyReadProgress::Activity(observed_at) => {
                        last_activity =
                            Some(last_activity.map_or(observed_at, |last| last.max(observed_at)));
                    }
                    PtyReadProgress::Finished => {
                        self.finished = true;
                        return;
                    }
                },
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.terminal
                        .require_owner_closed()
                        .expect("PTY owner disconnected without closure");
                    self.finished = true;
                    return;
                }
            }
        }
    }

    fn apply_output_event(&mut self, event: PtyOutputEvent) -> PtyReadProgress {
        self.terminal
            .apply_observation(&event)
            .unwrap_or_else(|error| panic!("{} ordered PTY observation failed: {error}", self.name))
    }

    /// Startup remains uncertified independently of an ordered PTY fence.
    pub fn startup_observation(&self) -> StartupObservation {
        self.startup
    }

    #[cfg(test)]
    fn set_pacing_observer(
        &mut self,
        observer: std::sync::Arc<std::sync::Mutex<Vec<(Duration, usize)>>>,
    ) {
        self.pacing_observer = Some(observer);
    }

    /// Send raw bytes through the sole PTY owner.
    ///
    /// Earlier output is applied to the parser and recording before each
    /// committed write prefix. Recording pacing is diagnostic presentation
    /// only, after the write; it is never a readiness certificate.
    pub fn send(&mut self, data: &[u8]) {
        let terminal = &mut self.terminal;
        let result = self.output_pump.input(data).and_then(|ticket| {
            ticket.finish(|event| terminal.apply_observation(event).map(|_| ()))
        });
        let receipt =
            result.unwrap_or_else(|error| panic!("{} PTY input failed: {error}", self.name));
        assert_eq!(
            receipt.committed().as_usize(),
            data.len(),
            "PTY success must cover the exact requested input"
        );
        #[cfg(test)]
        {
            self.committed_inputs += 1;
        }
        self.pace_recording();
    }

    /// Wait out the recording delay, if this session has one.
    fn pace_recording(&self) {
        if !self.recording_delay.is_zero() {
            #[cfg(test)]
            if let Some(observer) = &self.pacing_observer {
                observer
                    .lock()
                    .unwrap()
                    .push((self.recording_delay, self.committed_inputs));
                return;
            }
            std::thread::sleep(self.recording_delay);
        }
    }

    /// Paste text through the terminal's bracketed-paste protocol.
    ///
    /// This is intentionally distinct from [`Self::send`]: control bytes in
    /// pasted text are input data, while the same bytes sent as keystrokes can
    /// invoke commands.  Both editors enable bracketed paste during terminal
    /// startup, so requiring that mode here catches callers that paste before
    /// the terminal handshake has completed.
    pub fn paste(&mut self, text: &str) {
        assert!(
            self.screen().bracketed_paste(),
            "{} has not enabled terminal bracketed-paste mode",
            self.name
        );
        self.send(b"\x1b[200~");
        self.send(text.as_bytes());
        self.send(b"\x1b[201~");
    }

    /// Like [`TuiSession::read`] but keep reading past idle gaps until
    /// `predicate` returns true on some row of the rendered grid, or
    /// `max_timeout` elapses. Useful when a command's legitimate
    /// render pipeline has mid-burst pauses longer than
    /// `IDLE_CUTOFF` (e.g. `view-hello-file` running format-decode →
    /// enriched-decode → view-mode setup) so plain idle-detection
    /// returns too eagerly.
    ///
    /// The predicate is re-checked at least every [`PREDICATE_POLL`] and
    /// again after every idle settle, so a state that is already on screen
    /// is observed even when the editor emits nothing further.  (Checking
    /// only once after a whole-length `read` makes a silent editor burn the
    /// entire deadline — the editor that reached the state first and then
    /// went quiet pays the bound, while its noisier peer sails through on
    /// the idle cut-off.)
    #[track_caller]
    pub fn read_until<F>(&mut self, max_timeout: Duration, predicate: F)
    where
        F: Fn(&[String]) -> bool,
    {
        let cap = HangCap::new(max_timeout);
        self.read_until_screen_within(&cap, |grid, _screen| predicate(grid));
    }

    /// [`Self::read_until`] with the parsed screen as well as the text grid.
    ///
    /// Readiness that depends on cell ATTRIBUTES -- a selection highlight is a
    /// background colour, not text -- must look at the same screen the later
    /// assertion will read.  A frame caught between two paints can satisfy a
    /// text-only predicate while still showing the previous highlight.
    #[track_caller]
    pub fn read_until_screen<F>(&mut self, max_timeout: Duration, predicate: F)
    where
        F: Fn(&[String], &vt100::Screen) -> bool,
    {
        let cap = HangCap::new(max_timeout);
        self.read_until_screen_within(&cap, predicate);
    }

    /// [`Self::read_until_screen`] bounded by a caller-owned [`HangCap`], so
    /// several consecutive waits can share one budget.
    pub fn read_until_screen_within<F>(&mut self, cap: &HangCap, predicate: F)
    where
        F: Fn(&[String], &vt100::Screen) -> bool,
    {
        /// How often the predicate is re-checked while the editor is
        /// silent; small enough that a satisfied predicate is observed
        /// promptly, large enough not to spin on grid snapshots.
        const PREDICATE_POLL: Duration = Duration::from_millis(50);

        while let Some(slice) = cap.poll_slice(PREDICATE_POLL) {
            self.read(slice);
            if predicate(&self.text_grid(), self.screen()) {
                break;
            }
            assert!(
                !self.finished,
                "{} exited while waiting for a screen state:\n{}",
                self.name,
                self.text_grid().join("\n")
            );
        }
    }

    /// Drain the PTY while the child runs, stopping when it exits or when the
    /// supplied budget is exhausted.
    ///
    /// A timed-out child is terminated and reaped before this returns. Keeping
    /// reads and lifecycle management in the harness prevents a verbose child
    /// from deadlocking on a full PTY and ensures direct probes are recorded.
    #[track_caller]
    pub fn run_to_completion(&mut self, max_timeout: Duration) -> TuiProcessOutcome {
        const READ_SLICE: Duration = Duration::from_millis(100);

        let cap = HangCap::new(max_timeout);
        loop {
            if self
                ._child
                .try_wait()
                .expect("wait on TUI process")
                .is_some()
            {
                self.finish()
                    .expect("finish exited TUI process and transport");
                return TuiProcessOutcome::Exited;
            }

            let Some(slice) = cap.poll_slice(READ_SLICE) else {
                self.finish()
                    .expect("terminate, reap and finish timed-out TUI process");
                return TuiProcessOutcome::TimedOut;
            };

            self.read(slice);
        }
    }

    /// Terminate/reap the child, join its sole transport owner and close its
    /// cast. Call explicitly when completion itself is part of the proof.
    pub fn finish(&mut self) -> io::Result<()> {
        let child = finish_child(&mut self._child);
        let joined = self.output_pump.finish().map_err(io::Error::other);
        let drained = self.drain_output_for_finish();
        let status_code = match (&child, &joined, &drained) {
            (Ok(status), Ok(()), Ok(())) => exit_status_code(*status),
            (Ok(_), Ok(()), Err(_)) | (Ok(_), Err(_), _) | (Err(_), _, _) => {
                RecordingExitStatus::FAILURE
            }
        };
        let recorded = self.terminal.recording.finish(status_code);
        child?;
        joined?;
        drained?;
        recorded
    }

    fn drain_output_for_finish(&mut self) -> io::Result<()> {
        loop {
            match self.output_pump.try_recv() {
                Ok(event) => {
                    self.terminal.apply_observation(&event)?;
                }
                Err(std::sync::mpsc::TryRecvError::Empty)
                | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return self.terminal.require_owner_closed();
                }
            }
        }
    }

    /// Resize the underlying PTY and the virtual terminal parser.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let terminal = &mut self.terminal;
        self.output_pump
            .resize(TerminalSize::new(rows, cols))
            .and_then(|ticket| ticket.finish(|event| terminal.apply_observation(event).map(|_| ())))
            .unwrap_or_else(|error| panic!("{} PTY resize failed: {error}", self.name));
    }

    /// Add a named navigation point in the transport's FIFO order.
    pub fn mark_recording(&mut self, label: &str) {
        let terminal = &mut self.terminal;
        self.output_pump
            .mark(label)
            .and_then(|ticket| ticket.finish(|event| terminal.apply_observation(event).map(|_| ())))
            .unwrap_or_else(|error| panic!("{} PTY marker failed: {error}", self.name));
    }

    /// Send an Emacs key description (e.g. `"C-x"`, `"M-x"`, `"RET"`).
    pub fn send_key(&mut self, key: &str) {
        self.send(&emacs_key(key));
    }

    /// Send a sequence of keys separated by spaces (e.g. `"C-x 2"`).
    pub fn send_keys(&mut self, keys: &str) {
        for part in keys.split_whitespace() {
            self.send_key(part);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Get the current virtual terminal screen.
    pub fn screen(&self) -> &vt100::Screen {
        self.terminal.parser.screen()
    }

    /// Get the current virtual terminal dimensions as `(rows, cols)`.
    pub fn screen_size(&self) -> (u16, u16) {
        self.screen().size()
    }

    /// Get the text content of a single row (0-indexed).
    pub fn row_text(&self, row: u16) -> String {
        let (_, cols) = self.screen_size();
        self.screen().contents_between(row, 0, row, cols)
    }

    /// Get all rows as a Vec of strings.
    pub fn text_grid(&self) -> Vec<String> {
        let (rows, _) = self.screen_size();
        (0..rows).map(|r| self.row_text(r)).collect()
    }

    /// Clear the accumulated raw PTY output captured by [`Self::read`].
    pub fn clear_recent_output(&mut self) {
        self.terminal.recent_output.clear();
    }

    /// Borrow the recent raw PTY output captured by [`Self::read`].
    pub fn recent_output(&self) -> &[u8] {
        &self.terminal.recent_output
    }

    /// Drain raw PTY output until `needle` appears in [`Self::recent_output`]
    /// or `timeout` (at least [`MIN_HANG_CAP`]) elapses.
    #[track_caller]
    pub fn wait_for_raw_output(&mut self, needle: &[u8], timeout: Duration) -> bool {
        const SLICE: Duration = Duration::from_millis(20);
        let cap = HangCap::new(timeout);
        if needle.is_empty() {
            return true;
        }
        loop {
            if self
                .terminal
                .recent_output
                .windows(needle.len())
                .any(|window| window == needle)
            {
                return true;
            }
            let Some(slice) = cap.poll_slice(SLICE) else {
                return false;
            };
            self.read(slice);
        }
    }

    /// Return the asciicast artifact path when recording is enabled.
    pub fn recording_path(&self) -> Option<&Path> {
        self.terminal.recording.path()
    }

    /// Return the isolated HOME directory used for this session.
    pub fn home_dir(&self) -> &std::path::Path {
        self.home.path()
    }

    /// Return the isolated temporary directory used for this session.
    pub fn temp_dir(&self) -> &std::path::Path {
        self._tmp.path()
    }
}

const NEOMACS_TUI_RECORD: &str = "NEOMACS_TUI_RECORD";
const NEOMACS_TUI_RECORD_DIR: &str = "NEOMACS_TUI_RECORD_DIR";
const NEOMACS_TUI_RECORD_DELAY_MS: &str = "NEOMACS_TUI_RECORD_DELAY_MS";

fn tui_recording_root() -> PathBuf {
    let workspace = workspace_root();
    match std::env::var_os(NEOMACS_TUI_RECORD_DIR).map(PathBuf::from) {
        Some(path) if path.is_absolute() => path,
        Some(path) => workspace.join(path),
        None => workspace.join("target/tui-recordings"),
    }
}

fn neomacs_binary_path(workspace: &Path) -> PathBuf {
    neomacs_test_env::neomacs_binary_path(workspace)
}

/// The neomacs binary this test run drives, for suites that spawn the editor
/// themselves instead of through [`TuiSession`] -- e.g. one that runs it to
/// completion on a pty of a chosen TERM and reads a file it wrote.
pub fn neomacs_binary() -> PathBuf {
    neomacs_binary_path(&workspace_root())
}

fn workspace_root() -> PathBuf {
    std::env::var_os("NEXTEST_WORKSPACE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_WORKSPACE_DIR")))
}

#[cfg(test)]
fn neomacs_binary_path_from_override(
    workspace: &Path,
    override_path: Option<std::ffi::OsString>,
) -> PathBuf {
    neomacs_test_env::resolve_neomacs_binary_from_override(override_path.as_deref(), workspace)
        .into_path_buf()
}

fn exit_status_code(status: ExitStatus) -> RecordingExitStatus {
    status.into()
}

fn finish_child(child: &mut std::process::Child) -> io::Result<ExitStatus> {
    match child.try_wait() {
        Ok(Some(status)) => Ok(status),
        observed => {
            // Attempt both operations even when observation or kill failed.
            // A racing exit can make kill fail while wait still reaps it.
            let killed = child.kill();
            let waited = child.wait();
            if let Err(error) = observed {
                return Err(error);
            }
            match waited {
                Ok(status) => Ok(status),
                Err(error) => {
                    killed?;
                    Err(error)
                }
            }
        }
    }
}

impl Drop for TuiSession {
    fn drop(&mut self) {
        // Legacy session owners still rely on child cleanup here. Positive
        // proof owners call finish explicitly; Drop never panics on a second
        // failure while unwinding. The transport's own Drop only signals.
        if let Err(error) = self.finish() {
            tracing::error!(%error, session = %self.name, "TUI session cleanup failed");
        }
    }
}

/// Parser and recorder consume exactly the transport owner's observation
/// sequence. Kept separate so a consumed ticket can borrow its pump while the
/// same thread applies events here; this state never writes to the PTY.
struct SessionTerminal {
    parser: vt100::Parser,
    recent_output: Vec<u8>,
    recording: SessionRecording,
    observations: ObservationCursor,
    transport_state: ObservedTransportState,
}

impl std::fmt::Debug for SessionTerminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionTerminal")
            .field("size", &self.parser.screen().size())
            .field("recent_output_bytes", &self.recent_output.len())
            .field("observations", &self.observations)
            .field("transport_state", &self.transport_state)
            .field("recording_path", &self.recording.path())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ObservedTransportState {
    Open,
    OutputClosed,
    OwnerClosed,
}

impl SessionTerminal {
    fn require_owner_closed(&self) -> io::Result<()> {
        match self.transport_state {
            ObservedTransportState::OwnerClosed => Ok(()),
            ObservedTransportState::Open | ObservedTransportState::OutputClosed => {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "PTY owner vanished before its final observation",
                ))
            }
        }
    }

    fn apply_observation(&mut self, event: &PtyOutputEvent) -> io::Result<PtyReadProgress> {
        self.observations
            .accept(event.sequence())
            .map_err(io::Error::other)?;
        let observed_at = event.observed_at();
        match event.kind() {
            PtyOutputKind::Data(bytes) => {
                self.recording.output_at(observed_at, bytes)?;
                self.recent_output.extend_from_slice(bytes);
                if self.recent_output.len() > 262_144 {
                    let drain = self.recent_output.len() - 262_144;
                    self.recent_output.drain(..drain);
                }
                self.parser.process(bytes);
            }
            PtyOutputKind::InputCommitted { request: _, bytes } => {
                self.recording.input_at(observed_at, bytes)?;
            }
            PtyOutputKind::Resized(size) => {
                self.parser
                    .screen_mut()
                    .set_size(size.rows(), size.columns());
                self.recording.resize_at(observed_at, *size)?;
            }
            PtyOutputKind::Marked(label) => self.recording.marker_at(observed_at, label)?,
            PtyOutputKind::Completed {
                request: _,
                result: _,
            } => {}
            PtyOutputKind::OutputClosed => {
                self.transport_state = ObservedTransportState::OutputClosed;
                return Ok(PtyReadProgress::Finished);
            }
            PtyOutputKind::Closed => {
                self.transport_state = ObservedTransportState::OwnerClosed;
                return Ok(PtyReadProgress::Finished);
            }
            PtyOutputKind::Failed(error) => return Err(io::Error::other(error.to_string())),
        }
        Ok(PtyReadProgress::Activity(observed_at))
    }
}

enum PtyReadProgress {
    Activity(Instant),
    Finished,
}

// ── Key translation ──────────────────────────────────────────────────

/// A named key whose terminal representation is independent of modifiers.
///
/// Keeping these names closed prevents a description such as `M-SPC` from
/// silently degrading to the first character of `SPC` (`ESC s`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TerminalNamedKey {
    Return,
    Tab,
    Escape,
    Space,
    Delete,
    Backspace,
}

impl TerminalNamedKey {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "RET" | "Enter" => Some(Self::Return),
            "TAB" => Some(Self::Tab),
            "ESC" => Some(Self::Escape),
            "SPC" => Some(Self::Space),
            "DEL" => Some(Self::Delete),
            "BS" => Some(Self::Backspace),
            _ => None,
        }
    }

    const fn terminal_byte(self) -> u8 {
        match self {
            Self::Return => b'\r',
            Self::Tab => b'\t',
            Self::Escape => 0x1b,
            Self::Space => b' ',
            Self::Delete => 0x7f,
            Self::Backspace => 0x08,
        }
    }
}

/// The two encodings a terminal can use for a Control-modified character.
///
/// ASCII only assigns C0 bytes to a small, closed set of keys. Printable
/// punctuation outside that set must use xterm's `modifyOtherKeys` protocol;
/// applying the alphabetic control-byte formula to it silently wraps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TerminalControlEncoding {
    C0(u8),
    ModifyOtherKeys(u8),
}

impl TerminalControlEncoding {
    fn for_ascii(character: char) -> Option<Self> {
        let character = character.to_ascii_lowercase();
        let byte = u8::try_from(character).ok()?;
        let encoding = match character {
            '@' => Self::C0(0),
            'a'..='z' => Self::C0(byte - b'a' + 1),
            '[' => Self::C0(0x1b),
            '\\' => Self::C0(0x1c),
            ']' => Self::C0(0x1d),
            '^' => Self::C0(0x1e),
            '_' => Self::C0(0x1f),
            ' '..='~' => Self::ModifyOtherKeys(byte),
            _ => return None,
        };
        Some(encoding)
    }

    fn terminal_bytes(self, meta: bool) -> Vec<u8> {
        match self {
            Self::C0(byte) => {
                if meta {
                    vec![0x1b, byte]
                } else {
                    vec![byte]
                }
            }
            Self::ModifyOtherKeys(byte) => {
                // GNU lisp/term/xterm.el installs this legacy form and CSI-u.
                // The modifier parameter is 5 for Control, 7 for Control+Meta.
                format!("\x1b[27;{};{byte}~", if meta { 7 } else { 5 }).into_bytes()
            }
        }
    }
}

fn single_character(name: &str) -> Option<char> {
    let mut characters = name.chars();
    let character = characters.next()?;
    characters.next().is_none().then_some(character)
}

/// Translate an Emacs-style key name to the bytes a terminal sends.
///
/// Supports: `C-x`, `M-x`, `C-M-x`, `RET`, `TAB`, `ESC`, `SPC`,
/// `DEL`, xterm function keys `F5`-`F8`/`F10`, and plain characters.
pub fn emacs_key(key: &str) -> Vec<u8> {
    if let Some(named) = TerminalNamedKey::parse(key) {
        return vec![named.terminal_byte()];
    }

    match key {
        "C-SPC" | "C-@" => return vec![0x00],
        "C-M-SPC" | "C-M-@" => return vec![0x1b, 0x00],
        "C-/" | "C-_" => return vec![0x1f],
        "C-M-/" | "C-M-_" => return vec![0x1b, 0x1f],
        "F5" | "f5" => return vec![0x1b, b'[', b'1', b'5', b'~'],
        "F6" | "f6" => return vec![0x1b, b'[', b'1', b'7', b'~'],
        "F7" | "f7" => return vec![0x1b, b'[', b'1', b'8', b'~'],
        "F8" | "f8" => return vec![0x1b, b'[', b'1', b'9', b'~'],
        "F10" | "f10" => return vec![0x1b, b'[', b'2', b'1', b'~'],
        "UP" | "<up>" => return vec![0x1b, b'[', b'A'],
        "DOWN" | "<down>" => return vec![0x1b, b'[', b'B'],
        "RIGHT" | "<right>" => return vec![0x1b, b'[', b'C'],
        "LEFT" | "<left>" => return vec![0x1b, b'[', b'D'],
        _ => {}
    }

    // C-M-x  →  ESC + Ctrl(x)
    if let Some(encoding) = key
        .strip_prefix("C-M-")
        .and_then(single_character)
        .and_then(TerminalControlEncoding::for_ascii)
    {
        return encoding.terminal_bytes(true);
    }
    // C-x  →  Ctrl(x)
    if let Some(encoding) = key
        .strip_prefix("C-")
        .and_then(single_character)
        .and_then(TerminalControlEncoding::for_ascii)
    {
        return encoding.terminal_bytes(false);
    }
    // M-x  →  ESC x. Named keys must be decoded as a complete token;
    // taking only the first character made M-SPC indistinguishable from M-s.
    if let Some(base) = key.strip_prefix("M-") {
        if let Some(named) = TerminalNamedKey::parse(base) {
            return vec![0x1b, named.terminal_byte()];
        }
        if base.chars().count() == 1 {
            let mut encoded = vec![0x1b];
            encoded.extend_from_slice(base.as_bytes());
            return encoded;
        }
    }

    // Plain character or multi-byte
    key.as_bytes().to_vec()
}

#[cfg(test)]
#[path = "tests/lib_test.rs"]
mod tests;

// ── Screen diffing ───────────────────────────────────────────────────

/// Exact attributes currently active for newly drawn terminal cells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RawTerminalAttributes {
    pub foreground: vt100::Color,
    pub background: vt100::Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

impl RawTerminalAttributes {
    fn from_screen(screen: &vt100::Screen) -> Self {
        Self {
            foreground: screen.fgcolor(),
            background: screen.bgcolor(),
            bold: screen.bold(),
            dim: screen.dim(),
            italic: screen.italic(),
            underline: screen.underline(),
            inverse: screen.inverse(),
        }
    }

    fn from_cell(cell: &vt100::Cell) -> Self {
        Self {
            foreground: cell.fgcolor(),
            background: cell.bgcolor(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
        }
    }

    fn default_cell() -> Self {
        Self {
            foreground: vt100::Color::Default,
            background: vt100::Color::Default,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            inverse: false,
        }
    }

    fn write_canonical_sgr(self, output: &mut String) {
        let mut codes = vec!["0".to_string()];
        if self.bold {
            codes.push("1".to_string());
        }
        if self.dim {
            codes.push("2".to_string());
        }
        if self.italic {
            codes.push("3".to_string());
        }
        if self.underline {
            codes.push("4".to_string());
        }
        if self.inverse {
            codes.push("7".to_string());
        }
        append_color_codes(&mut codes, self.foreground, 38);
        append_color_codes(&mut codes, self.background, 48);
        output.push_str("\x1b[");
        output.push_str(&codes.join(";"));
        output.push('m');
    }
}

fn append_color_codes(codes: &mut Vec<String>, color: vt100::Color, prefix: u8) {
    match color {
        vt100::Color::Default => {}
        vt100::Color::Idx(index) => {
            codes.push(prefix.to_string());
            codes.push("5".to_string());
            codes.push(index.to_string());
        }
        vt100::Color::Rgb(red, green, blue) => {
            codes.push(prefix.to_string());
            codes.push("2".to_string());
            codes.push(red.to_string());
            codes.push(green.to_string());
            codes.push(blue.to_string());
        }
    }
}

/// One absolute terminal row in an exact raw-state capture.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawTerminalRow {
    pub row: u16,
    pub wrapped: bool,
    pub cells: Vec<vt100::Cell>,
}

/// Exact observable terminal state for a selected range of absolute rows.
///
/// Equality is deliberately stricter than the older grid comparators: it
/// preserves empty versus written-space cells, exact colors and attributes,
/// wide-cell flags, row wrapping, cursor state, dimensions, and all terminal
/// modes exposed by `vt100`. The ANSI and plain grids are review projections;
/// equality of this raw structure remains the parity authority.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawTerminalSnapshot {
    pub terminal_size: (u16, u16),
    pub captured_rows: std::ops::Range<u16>,
    pub scrollback: usize,
    pub cursor_position: (u16, u16),
    pub alternate_screen: bool,
    pub application_keypad: bool,
    pub application_cursor: bool,
    pub cursor_hidden: bool,
    pub bracketed_paste: bool,
    pub mouse_protocol_mode: vt100::MouseProtocolMode,
    pub mouse_protocol_encoding: vt100::MouseProtocolEncoding,
    pub active_attributes: RawTerminalAttributes,
    pub rows: Vec<RawTerminalRow>,
}

impl RawTerminalSnapshot {
    /// Capture every physical cell in the terminal, without normalization.
    #[must_use]
    pub fn capture_full_screen(screen: &vt100::Screen) -> Self {
        Self::capture_rows(screen, 0..screen.size().0)
    }

    /// Capture every physical cell in `rows`, without normalization.
    #[must_use]
    pub fn capture_rows(screen: &vt100::Screen, rows: std::ops::Range<u16>) -> Self {
        let terminal_size = screen.size();
        assert!(
            rows.start <= rows.end && rows.end <= terminal_size.0,
            "captured row range {rows:?} is outside terminal height {}",
            terminal_size.0,
        );

        let captured = rows
            .clone()
            .map(|row| RawTerminalRow {
                row,
                wrapped: screen.row_wrapped(row),
                cells: (0..terminal_size.1)
                    .map(|col| {
                        screen
                            .cell(row, col)
                            .unwrap_or_else(|| panic!("terminal cell ({row}, {col}) is absent"))
                            .clone()
                    })
                    .collect(),
            })
            .collect();

        Self {
            terminal_size,
            captured_rows: rows,
            scrollback: screen.scrollback(),
            cursor_position: screen.cursor_position(),
            alternate_screen: screen.alternate_screen(),
            application_keypad: screen.application_keypad(),
            application_cursor: screen.application_cursor(),
            cursor_hidden: screen.hide_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            mouse_protocol_mode: screen.mouse_protocol_mode(),
            mouse_protocol_encoding: screen.mouse_protocol_encoding(),
            active_attributes: RawTerminalAttributes::from_screen(screen),
            rows: captured,
        }
    }

    /// Canonically re-encode the captured cells with ANSI SGR styling.
    ///
    /// This is intentionally derived from terminal state, not copied from the
    /// editor's original byte stream, because different command sequences can
    /// create the same exact terminal cells.
    #[must_use]
    pub fn ansi_grid(&self) -> String {
        let mut output = String::new();
        let default = RawTerminalAttributes::default_cell();

        for row in &self.rows {
            let mut active = default;
            for cell in &row.cells {
                if cell.is_wide_continuation() {
                    continue;
                }
                let attributes = RawTerminalAttributes::from_cell(cell);
                if attributes != active {
                    attributes.write_canonical_sgr(&mut output);
                    active = attributes;
                }
                if cell.has_contents() {
                    output.push_str(cell.contents());
                } else {
                    output.push(' ');
                }
            }
            output.push_str("\x1b[0m\n");
        }

        output
    }

    /// Render a control-free, fixed-cell view of the captured rows.
    ///
    /// `∅` is an unwritten cell, `␠` is a written space, and `›` is a
    /// wide-character continuation cell. These visible markers keep the view
    /// readable without normalizing terminal cells that compare differently.
    #[must_use]
    pub fn plain_grid(&self) -> String {
        let label_width = usize::max(2, self.terminal_size.0.saturating_sub(1).to_string().len());
        let mut output = String::new();

        for row in &self.rows {
            write_plain_row(&mut output, row, label_width);
        }

        output
    }

    fn differing_plain_rows(&self, neomacs: &Self) -> String {
        let label_width = usize::max(2, self.terminal_size.0.saturating_sub(1).to_string().len());
        let mut output = String::new();

        for (gnu_row, neo_row) in self.rows.iter().zip(&neomacs.rows) {
            if gnu_row == neo_row {
                continue;
            }

            output.push_str("GNU     ");
            write_plain_row(&mut output, gnu_row, label_width);
            output.push_str("Neomacs ");
            write_plain_row(&mut output, neo_row, label_width);
        }

        output
    }

    /// List every exact-state difference from the GNU snapshot to Neomacs.
    ///
    /// Consecutive cells with the same pair of states are reported as a
    /// coordinate range. This only compacts the diagnostic; no mismatch is
    /// ignored or treated as equal.
    #[must_use]
    pub fn exact_differences(&self, neomacs: &Self) -> Vec<String> {
        let mut differences = Vec::new();

        macro_rules! compare_field {
            ($field:ident) => {
                if self.$field != neomacs.$field {
                    differences.push(format!(
                        "{}: GNU {:?} | Neomacs {:?}",
                        stringify!($field),
                        self.$field,
                        neomacs.$field,
                    ));
                }
            };
        }

        compare_field!(terminal_size);
        compare_field!(captured_rows);
        compare_field!(scrollback);
        compare_field!(cursor_position);
        compare_field!(alternate_screen);
        compare_field!(application_keypad);
        compare_field!(application_cursor);
        compare_field!(cursor_hidden);
        compare_field!(bracketed_paste);
        compare_field!(mouse_protocol_mode);
        compare_field!(mouse_protocol_encoding);
        compare_field!(active_attributes);

        if self.rows.len() != neomacs.rows.len() {
            differences.push(format!(
                "row count: GNU {} | Neomacs {}",
                self.rows.len(),
                neomacs.rows.len(),
            ));
        }

        for (gnu_row, neo_row) in self.rows.iter().zip(&neomacs.rows) {
            if gnu_row.row != neo_row.row {
                differences.push(format!(
                    "row index: GNU {} | Neomacs {}",
                    gnu_row.row, neo_row.row,
                ));
            }
            if gnu_row.wrapped != neo_row.wrapped {
                differences.push(format!(
                    "row {} wrapped: GNU {} | Neomacs {}",
                    gnu_row.row, gnu_row.wrapped, neo_row.wrapped,
                ));
            }
            if gnu_row.cells.len() != neo_row.cells.len() {
                differences.push(format!(
                    "row {} cell count: GNU {} | Neomacs {}",
                    gnu_row.row,
                    gnu_row.cells.len(),
                    neo_row.cells.len(),
                ));
            }

            let mut col = 0;
            let common_cells = usize::min(gnu_row.cells.len(), neo_row.cells.len());
            while col < common_cells {
                if gnu_row.cells[col] == neo_row.cells[col] {
                    col += 1;
                    continue;
                }

                let start = col;
                let gnu_description = raw_cell_description(&gnu_row.cells[col]);
                let neo_description = raw_cell_description(&neo_row.cells[col]);
                col += 1;
                while col < common_cells
                    && gnu_row.cells[col] != neo_row.cells[col]
                    && raw_cell_description(&gnu_row.cells[col]) == gnu_description
                    && raw_cell_description(&neo_row.cells[col]) == neo_description
                {
                    col += 1;
                }

                let coordinate = if col == start + 1 {
                    format!("col {start}")
                } else {
                    format!("cols {start}..={}", col - 1)
                };
                differences.push(format!(
                    "row {} {coordinate}: GNU {gnu_description} | Neomacs {neo_description}",
                    gnu_row.row,
                ));
            }
        }

        differences
    }
}

fn write_plain_row(output: &mut String, row: &RawTerminalRow, label_width: usize) {
    output.push_str(&format!("{:>label_width$} |", row.row));
    for cell in &row.cells {
        if cell.is_wide_continuation() {
            output.push('›');
        } else if !cell.has_contents() {
            output.push('∅');
        } else if cell.contents() == " " {
            output.push('␠');
        } else {
            output.push_str(cell.contents());
        }
    }
    output.push('|');
    if row.wrapped {
        output.push_str(" ↩");
    }
    output.push('\n');
}

fn raw_cell_description(cell: &vt100::Cell) -> String {
    let mut attributes = Vec::new();
    if cell.bold() {
        attributes.push("bold");
    }
    if cell.dim() {
        attributes.push("dim");
    }
    if cell.italic() {
        attributes.push("italic");
    }
    if cell.underline() {
        attributes.push("underline");
    }
    if cell.inverse() {
        attributes.push("inverse");
    }

    format!(
        "contents={:?} fg={:?} bg={:?} attrs=[{}] wide={} continuation={}",
        cell.contents(),
        cell.fgcolor(),
        cell.bgcolor(),
        attributes.join(","),
        cell.is_wide(),
        cell.is_wide_continuation(),
    )
}

/// Assert exact raw terminal-state parity and report every mismatched range.
pub fn assert_raw_terminal_snapshots_eq(
    label: &str,
    gnu: &RawTerminalSnapshot,
    neomacs: &RawTerminalSnapshot,
) {
    let differences = gnu.exact_differences(neomacs);
    assert!(
        differences.is_empty(),
        "{label}: {} exact terminal-state difference(s):\n\
         Differing plain rows (comparison remains full-screen and exact):\n{}\
         Exact differences:\n{}",
        differences.len(),
        gnu.differing_plain_rows(neomacs),
        differences.join("\n"),
    );
}

/// A single cell difference between two screens.
#[derive(Debug)]
pub struct CellDiff {
    pub row: u16,
    pub col: u16,
    pub gnu_char: String,
    pub neo_char: String,
    pub gnu_fg: vt100::Color,
    pub neo_fg: vt100::Color,
    pub gnu_bg: vt100::Color,
    pub neo_bg: vt100::Color,
    pub kind: DiffKind,
}

#[derive(Debug, PartialEq)]
pub enum DiffKind {
    Char,
    Color,
    Both,
}

/// Face-parity comparison: return diffs for cells whose CHARACTERS already
/// match but whose colors differ, restricted to a row/column window.
///
/// Char-differing cells are skipped on purpose -- text parity is asserted by
/// the text-grid comparisons, and the mode line legitimately differs in
/// product name, which would otherwise drown the color signal. What remains
/// is pure face divergence: same glyph, different paint.
pub fn color_diffs_in(
    gnu: &vt100::Screen,
    neo: &vt100::Screen,
    rows: std::ops::Range<u16>,
    cols: std::ops::Range<u16>,
) -> Vec<CellDiff> {
    diff_screens(gnu, neo)
        .into_iter()
        .filter(|d| d.kind == DiffKind::Color && rows.contains(&d.row) && cols.contains(&d.col))
        .collect()
}

/// Render a compact human-readable report of color diffs for a panic message.
pub fn format_color_diffs(diffs: &[CellDiff], limit: usize) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for d in diffs.iter().take(limit) {
        let _ = writeln!(
            &mut out,
            "  ({:>2},{:>3}) {:?}: gnu fg={:?} bg={:?} | neo fg={:?} bg={:?}",
            d.row, d.col, d.gnu_char, d.gnu_fg, d.gnu_bg, d.neo_fg, d.neo_bg
        );
    }
    if diffs.len() > limit {
        let _ = writeln!(&mut out, "  ... and {} more", diffs.len() - limit);
    }
    out
}

/// Compare two screens cell by cell, returning all differences.
pub fn diff_screens(gnu: &vt100::Screen, neo: &vt100::Screen) -> Vec<CellDiff> {
    let mut diffs = Vec::new();
    for row in 0..ROWS {
        for col in 0..COLS {
            let gc = gnu.cell(row, col);
            let nc = neo.cell(row, col);
            let (gc, nc) = match (gc, nc) {
                (Some(g), Some(n)) => (g, n),
                _ => continue,
            };

            let char_diff = gc.contents() != nc.contents();
            let color_diff = gc.fgcolor() != nc.fgcolor() || gc.bgcolor() != nc.bgcolor();

            if char_diff || color_diff {
                diffs.push(CellDiff {
                    row,
                    col,
                    gnu_char: gc.contents().to_string(),
                    neo_char: nc.contents().to_string(),
                    gnu_fg: gc.fgcolor(),
                    neo_fg: nc.fgcolor(),
                    gnu_bg: gc.bgcolor(),
                    neo_bg: nc.bgcolor(),
                    kind: match (char_diff, color_diff) {
                        (true, true) => DiffKind::Both,
                        (true, false) => DiffKind::Char,
                        (false, true) => DiffKind::Color,
                        _ => unreachable!(),
                    },
                });
            }
        }
    }
    diffs
}

/// One exact terminal row in a display comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TuiRow(usize);

impl TuiRow {
    pub const fn absolute(row: usize) -> Self {
        Self(row)
    }
}

/// Values that differ only because the two editors run in isolated fixtures.
///
/// An environment says which concrete path spellings denote the same
/// test-owned resource.  The comparison assigns each of them a canonical
/// token, which occupies exactly as many columns as the widest of the two
/// spellings: a row whose spelling is shorter than its counterpart's is
/// padded into the token, so every cell that follows the spelling still sits
/// at the column the other editor put it in and the rest of the row compares
/// cell for cell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PairedDisplayEnvironment {
    paths: Vec<PairedPath>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PairedPath {
    gnu: PathBuf,
    neomacs: PathBuf,
    scope: PathScope,
}

/// How far one declared spelling reaches into a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathScope {
    /// The spelling names exactly one resource.
    Exact,
    /// The spelling names a directory the harness minted for one session
    /// alone.  Every name minted inside it -- an editor's `make-temp-file`
    /// scratch copy, for instance -- belongs to that same private resource,
    /// so the one path segment that follows the root is part of the spelling.
    SessionScratchRoot,
}

#[derive(Debug, Clone, Copy)]
enum DisplayPeer {
    Gnu,
    Neomacs,
}

/// One position of a peer's terminal row after the environment's declared
/// spellings have been replaced by their canonical tokens.
///
/// A declared spelling is the single place where the two editors are expected
/// to print different characters for the same resource.  Its token keeps every
/// later cell of the row at the same column in both editors, so only the span
/// itself is exempt from the character comparison.
#[derive(Clone, Copy)]
enum AlignedCell<'screen> {
    /// The peer's own cell; compared in every dimension.
    Own(&'screen vt100::Cell),
    /// A cell inside a declared spelling that both peers spell with the same
    /// number of columns.  The position denotes the same cell in each editor,
    /// so its layout, style and colors still compare -- only the characters,
    /// which are the declared pair rather than anything an editor spelled, do
    /// not.
    Declared {
        pair: usize,
        cell: &'screen vt100::Cell,
    },
    /// A cell inside a declared spelling whose width the two peers do not
    /// share.  Nothing inside such a span corresponds cell for cell, so it
    /// compares only as a token of the same declared pair.
    Token { pair: usize },
}

impl<'screen> AlignedCell<'screen> {
    /// The cell to compare styles and colors with, for positions that have
    /// one.  A token cell stands for a span that has no counterpart.
    fn styled_cell(self) -> Option<&'screen vt100::Cell> {
        match self {
            Self::Own(cell) | Self::Declared { cell, .. } => Some(cell),
            Self::Token { .. } => None,
        }
    }

    /// Whether two peers display the same thing at this position.
    fn displays_same_as(self, other: Self) -> bool {
        match (self, other) {
            (Self::Own(ours), Self::Own(theirs)) => {
                displayed_contents(ours) == displayed_contents(theirs)
            }
            (Self::Declared { pair: ours, .. }, Self::Declared { pair: theirs, .. })
            | (Self::Token { pair: ours }, Self::Token { pair: theirs }) => ours == theirs,
            _ => false,
        }
    }
}

/// A declared spelling as one peer's screen can show it.
struct Spelling<'a> {
    pair: usize,
    text: Cow<'a, str>,
    absorbs_one_segment: bool,
}

/// One occurrence of a declared spelling on one row of one peer's screen.
#[derive(Debug, Clone, Copy)]
struct SpellingSpan {
    pair: usize,
    /// The raw column the spelling starts at.
    start: u16,
    /// The raw cells the spelling occupies.
    cells: u16,
}

/// One occurrence as it is finally rendered, once both peers' spellings of
/// that occurrence have been taken into account.
#[derive(Debug, Clone, Copy)]
struct Placement {
    span: SpellingSpan,
    /// The aligned cells this occurrence's token occupies.
    token_cells: u16,
    /// Whether both peers spell the occurrence with the same number of
    /// columns, so the cells inside the span still correspond one to one.
    corresponding: bool,
}

impl PairedDisplayEnvironment {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Declare two concrete paths as the GNU and Neomacs spellings of one
    /// logical test resource.
    #[must_use]
    pub fn with_path_pair(mut self, gnu: impl Into<PathBuf>, neomacs: impl Into<PathBuf>) -> Self {
        self.paths.push(PairedPath {
            gnu: gnu.into(),
            neomacs: neomacs.into(),
            scope: PathScope::Exact,
        });
        self
    }

    /// Capture the path values which the harness necessarily isolates for a
    /// paired editor session.
    ///
    /// The session home is declared as one exact resource.  The session's
    /// temporary directory is declared as its own scratch root: the harness
    /// minted that directory for this session alone, so the `make-temp-file`
    /// names an editor mints inside it are per-session scratch copies of one
    /// and the same thing, never a spelling either editor chose.
    #[must_use]
    pub fn from_sessions(gnu: &TuiSession, neomacs: &TuiSession) -> Self {
        Self::new()
            .with_path_pair(gnu.home_dir(), neomacs.home_dir())
            .with_scratch_root_pair(gnu.temp_dir(), neomacs.temp_dir())
    }

    /// Declare two directories as the GNU and Neomacs scratch roots the
    /// harness minted for one session each.
    #[must_use]
    fn with_scratch_root_pair(
        mut self,
        gnu: impl Into<PathBuf>,
        neomacs: impl Into<PathBuf>,
    ) -> Self {
        self.paths.push(PairedPath {
            gnu: gnu.into(),
            neomacs: neomacs.into(),
            scope: PathScope::SessionScratchRoot,
        });
        self
    }

    /// Lay out one row of both peers, with every declared spelling replaced by
    /// its token.
    fn aligned_rows<'screen>(
        &self,
        gnu: &'screen vt100::Screen,
        neomacs: &'screen vt100::Screen,
        row: u16,
        gnu_columns: u16,
        neomacs_columns: u16,
    ) -> (Vec<AlignedCell<'screen>>, Vec<AlignedCell<'screen>>) {
        if self.paths.is_empty() {
            return (
                own_cells(gnu, row, gnu_columns),
                own_cells(neomacs, row, neomacs_columns),
            );
        }
        let gnu_spans = self.row_spellings(gnu, row, gnu_columns, DisplayPeer::Gnu);
        let neomacs_spans = self.row_spellings(neomacs, row, neomacs_columns, DisplayPeer::Neomacs);
        (
            lay_out_row(
                gnu,
                row,
                gnu_columns,
                &reconciled(&gnu_spans, &neomacs_spans),
            ),
            lay_out_row(
                neomacs,
                row,
                neomacs_columns,
                &reconciled(&neomacs_spans, &gnu_spans),
            ),
        )
    }

    /// The declared spellings one peer's screen can show, earliest declared
    /// first.  Only a peer's own spelling is ever matched against its screen.
    fn spellings(&self, peer: DisplayPeer) -> Vec<Spelling<'_>> {
        self.paths
            .iter()
            .enumerate()
            .filter_map(|(pair, path)| {
                let (path, scope) = match peer {
                    DisplayPeer::Gnu => (&path.gnu, path.scope),
                    DisplayPeer::Neomacs => (&path.neomacs, path.scope),
                };
                let text = path.to_string_lossy();
                (!text.is_empty()).then_some(Spelling {
                    pair,
                    text,
                    absorbs_one_segment: scope == PathScope::SessionScratchRoot,
                })
            })
            .collect()
    }

    /// Every occurrence of those spellings on one row, in column order.
    fn row_spellings(
        &self,
        screen: &vt100::Screen,
        row: u16,
        columns: u16,
        peer: DisplayPeer,
    ) -> Vec<SpellingSpan> {
        let spellings = self.spellings(peer);
        let mut spans = Vec::new();
        let mut column = 0u16;
        while column < columns {
            // The longest match wins, so a resource is never shadowed by a
            // shorter declared spelling that contains it; a tie keeps the
            // spelling declared first.
            let mut best: Option<SpellingSpan> = None;
            for spelling in &spellings {
                let Some(cells) = matching_cells(screen, row, columns, column, spelling) else {
                    continue;
                };
                if best.is_none_or(|best| cells > best.cells) {
                    best = Some(SpellingSpan {
                        pair: spelling.pair,
                        start: column,
                        cells,
                    });
                }
            }
            match best {
                Some(span) => {
                    spans.push(span);
                    column += span.cells;
                }
                None => column += 1,
            }
        }
        spans
    }
}

/// The text a cell displays.
///
/// `vt100` distinguishes a cell with no contents -- one an editor erased or
/// never painted -- from a cell holding a blank.  Both show a blank cell, and
/// the comparison is about the display, so both spell the same thing here.
/// [`visible_row_text`] canonicalizes the same states for whole rows.
fn displayed_contents(cell: &vt100::Cell) -> &str {
    if cell.has_contents() {
        cell.contents()
    } else {
        " "
    }
}

/// Every cell of a row, with nothing replaced.
fn own_cells<'screen>(
    screen: &'screen vt100::Screen,
    row: u16,
    columns: u16,
) -> Vec<AlignedCell<'screen>> {
    (0..columns)
        .map(|column| {
            AlignedCell::Own(
                screen
                    .cell(row, column)
                    .expect("cell inside terminal geometry"),
            )
        })
        .collect()
}

/// The cell's character, when it holds exactly one.
fn cell_character(screen: &vt100::Screen, row: u16, columns: u16, column: u16) -> Option<char> {
    if column >= columns {
        return None;
    }
    let contents = screen.cell(row, column)?.contents();
    let mut characters = contents.chars();
    match (characters.next(), characters.next()) {
        (Some(character), None) => Some(character),
        _ => None,
    }
}

/// How many cells `spelling` occupies at `column`, or `None` when the screen
/// does not show it there.
fn matching_cells(
    screen: &vt100::Screen,
    row: u16,
    columns: u16,
    column: u16,
    spelling: &Spelling<'_>,
) -> Option<u16> {
    let mut cells = 0u16;
    for expected in spelling.text.chars() {
        if cell_character(screen, row, columns, column + cells)? != expected {
            return None;
        }
        cells += 1;
    }
    if spelling.absorbs_one_segment {
        cells = scratch_cells(screen, row, columns, column, cells);
    }
    Some(cells)
}

/// Extend a scratch root's match by the one path segment minted inside it.
fn scratch_cells(
    screen: &vt100::Screen,
    row: u16,
    columns: u16,
    column: u16,
    root_cells: u16,
) -> u16 {
    let after_root = column + root_cells;
    if cell_character(screen, row, columns, after_root) != Some('/') {
        return root_cells;
    }
    let mut end = after_root + 1;
    while let Some(character) = cell_character(screen, row, columns, end) {
        if character == '/' || character.is_whitespace() {
            break;
        }
        end += 1;
    }
    end - column
}

/// Pair each of one peer's occurrences with the other peer's occurrence of the
/// same declared resource, so both peers render it as the same token.
fn reconciled(own: &[SpellingSpan], other: &[SpellingSpan]) -> Vec<Placement> {
    let mut occurrences: HashMap<usize, usize> = HashMap::new();
    own.iter()
        .map(|span| {
            let occurrence = occurrences.entry(span.pair).or_default();
            let counterpart = other
                .iter()
                .filter(|candidate| candidate.pair == span.pair)
                .nth(*occurrence);
            *occurrence += 1;
            Placement {
                span: *span,
                token_cells: counterpart.map_or(span.cells, |it| span.cells.max(it.cells)),
                corresponding: counterpart.is_some_and(|it| it.cells == span.cells),
            }
        })
        .collect()
}

/// Lay out one row as its own cells, with each declared spelling replaced by
/// a token as wide as the widest spelling of that occurrence.
fn lay_out_row<'screen>(
    screen: &'screen vt100::Screen,
    row: u16,
    columns: u16,
    placements: &[Placement],
) -> Vec<AlignedCell<'screen>> {
    let mut aligned = Vec::with_capacity(columns as usize);
    let mut column = 0u16;
    let mut placements = placements.iter().peekable();
    while aligned.len() < columns as usize {
        if placements
            .peek()
            .is_some_and(|placement| placement.span.start == column)
        {
            let placement = placements.next().expect("row placement");
            let pair = placement.span.pair;
            let filled = (placement.token_cells as usize).min(columns as usize - aligned.len());
            for offset in 0..filled {
                if placement.corresponding {
                    let cell = screen
                        .cell(row, column + offset as u16)
                        .expect("cell inside terminal geometry");
                    aligned.push(AlignedCell::Declared { pair, cell });
                } else {
                    aligned.push(AlignedCell::Token { pair });
                }
            }
            column += placement.span.cells;
            continue;
        }
        let Some(cell) = screen.cell(row, column) else {
            break;
        };
        aligned.push(AlignedCell::Own(cell));
        column += 1;
    }
    aligned
}

/// A terminal's visible geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplaySize {
    pub rows: u16,
    pub columns: u16,
}

impl From<(u16, u16)> for DisplaySize {
    fn from((rows, columns): (u16, u16)) -> Self {
        Self { rows, columns }
    }
}

/// One terminal cell in row/column coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DisplayCell {
    pub row: u16,
    pub column: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorVisibility {
    Visible,
    Hidden,
}

impl CursorVisibility {
    fn from_hidden(hidden: bool) -> Self {
        if hidden { Self::Hidden } else { Self::Visible }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayColor {
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// How a paired display comparison treats terminal colors.
///
/// `StyleTopology` compares only which cells share a face-like style.
/// `ExactTerminalValues` compares the literal terminal color representation.
/// `ResolvedRgb` additionally compares the colors those styles visibly paint;
/// indexed colors are resolved through the fixed test-terminal palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayColorContract {
    StyleTopology,
    ExactTerminalValues,
    ResolvedRgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplayColorRepresentation {
    TerminalEncoding,
    ResolvedRgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplayColorCoverage {
    StyleTopology,
    VisiblePaint,
    TerminalState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DisplayColorPolicy {
    representation: DisplayColorRepresentation,
    coverage: DisplayColorCoverage,
}

impl DisplayColorContract {
    const fn policy(self) -> DisplayColorPolicy {
        match self {
            Self::StyleTopology => DisplayColorPolicy {
                representation: DisplayColorRepresentation::ResolvedRgb,
                coverage: DisplayColorCoverage::StyleTopology,
            },
            Self::ExactTerminalValues => DisplayColorPolicy {
                representation: DisplayColorRepresentation::TerminalEncoding,
                coverage: DisplayColorCoverage::TerminalState,
            },
            Self::ResolvedRgb => DisplayColorPolicy {
                representation: DisplayColorRepresentation::ResolvedRgb,
                coverage: DisplayColorCoverage::VisiblePaint,
            },
        }
    }
}

/// The terminal color state selected for comparison at one cell.
///
/// Under the visible-paint policy, `foreground` is absent for an ordinary blank
/// cell because its retained terminal foreground is write history. The exact
/// terminal-state policy retains that value as `Some`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DisplayCellColors {
    pub foreground: Option<DisplayColor>,
    pub background: DisplayColor,
}

impl DisplayColorPolicy {
    fn normalize(self, color: DisplayColor) -> DisplayColor {
        match self.representation {
            DisplayColorRepresentation::TerminalEncoding => color,
            DisplayColorRepresentation::ResolvedRgb => color.resolve_xterm_256(),
        }
    }

    fn cell_colors(self, cell: &vt100::Cell) -> Option<DisplayCellColors> {
        match self.coverage {
            DisplayColorCoverage::StyleTopology => None,
            DisplayColorCoverage::TerminalState => Some(DisplayCellColors {
                foreground: Some(self.normalize(cell.fgcolor().into())),
                background: self.normalize(cell.bgcolor().into()),
            }),
            DisplayColorCoverage::VisiblePaint => Some(DisplayCellColors {
                foreground: (!is_visually_blank(cell) || cell.underline() || cell.inverse())
                    .then(|| self.normalize(cell.fgcolor().into())),
                background: self.normalize(cell.bgcolor().into()),
            }),
        }
    }
}

impl From<vt100::Color> for DisplayColor {
    fn from(color: vt100::Color) -> Self {
        match color {
            vt100::Color::Default => Self::Default,
            vt100::Color::Idx(index) => Self::Indexed(index),
            vt100::Color::Rgb(red, green, blue) => Self::Rgb(red, green, blue),
        }
    }
}

impl DisplayColor {
    /// Resolve `screen-256color` indices through xterm's standard palette.
    ///
    /// Default foreground/background remain typed as `Default`: a PTY does not
    /// advertise the embedding terminal's configurable default colors, so
    /// inventing RGB values for them would create false visual equivalences.
    fn resolve_xterm_256(self) -> Self {
        let Self::Indexed(index) = self else {
            return self;
        };
        let (red, green, blue) = neomacs_display_protocol::xterm_256_rgb(index);
        Self::Rgb(red, green, blue)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DisplayAttributes {
    foreground: DisplayColor,
    background: DisplayColor,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
}

impl From<&vt100::Cell> for DisplayAttributes {
    fn from(cell: &vt100::Cell) -> Self {
        Self {
            foreground: cell.fgcolor().into(),
            background: cell.bgcolor().into(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
        }
    }
}

impl DisplayAttributes {
    fn for_color_policy(mut self, policy: DisplayColorPolicy) -> Self {
        self.foreground = policy.normalize(self.foreground);
        self.background = policy.normalize(self.background);
        self
    }
}

fn is_visually_blank(cell: &vt100::Cell) -> bool {
    !cell.is_wide_continuation() && cell.contents().chars().all(|character| character == ' ')
}

/// The attributes which can actually paint one terminal cell.
///
/// GNU clears to end of line after selecting only the background component of
/// the active face (`tty_clear_end_of_line` calls `tty_background_highlight`).
/// Terminal emulators nevertheless retain irrelevant foreground/weight state
/// on those blank cells.  Keeping blank and glyph paint as distinct enum
/// variants prevents terminal write history from masquerading as a rendered
/// face difference while making every visibly meaningful blank style explicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum VisibleCellStyle {
    Glyph(DisplayAttributes),
    Blank(VisibleBlankStyle),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum VisibleBlankStyle {
    Background(DisplayColor),
    Underlined {
        foreground: DisplayColor,
        background: DisplayColor,
        bold: bool,
        dim: bool,
    },
    Inverted(DisplayAttributes),
}

impl From<&vt100::Cell> for VisibleCellStyle {
    fn from(cell: &vt100::Cell) -> Self {
        let attributes = DisplayAttributes::from(cell);
        if !is_visually_blank(cell) {
            return Self::Glyph(attributes);
        }

        let visible = if attributes.inverse {
            // Inverse video makes the nominal foreground the painted
            // background, so none of its attributes are safely discardable.
            VisibleBlankStyle::Inverted(attributes)
        } else if attributes.underline {
            // Underline paints ink even beneath a space.  Italic cannot affect
            // an empty cell, but foreground intensity can affect the line.
            VisibleBlankStyle::Underlined {
                foreground: attributes.foreground,
                background: attributes.background,
                bold: attributes.bold,
                dim: attributes.dim,
            }
        } else {
            VisibleBlankStyle::Background(attributes.background)
        };
        Self::Blank(visible)
    }
}

impl VisibleCellStyle {
    fn for_color_policy(cell: &vt100::Cell, policy: DisplayColorPolicy) -> Self {
        match Self::from(cell) {
            Self::Glyph(attributes) => Self::Glyph(attributes.for_color_policy(policy)),
            Self::Blank(VisibleBlankStyle::Background(background)) => {
                Self::Blank(VisibleBlankStyle::Background(policy.normalize(background)))
            }
            Self::Blank(VisibleBlankStyle::Underlined {
                foreground,
                background,
                bold,
                dim,
            }) => Self::Blank(VisibleBlankStyle::Underlined {
                foreground: policy.normalize(foreground),
                background: policy.normalize(background),
                bold,
                dim,
            }),
            Self::Blank(VisibleBlankStyle::Inverted(attributes)) => Self::Blank(
                VisibleBlankStyle::Inverted(attributes.for_color_policy(policy)),
            ),
        }
    }
}

/// One semantic difference between the GNU Emacs and Neomacs displays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayDifference {
    Geometry {
        gnu: DisplaySize,
        neomacs: DisplaySize,
    },
    TextRow {
        row: TuiRow,
        gnu: String,
        neomacs: String,
    },
    StyleClass {
        cell: DisplayCell,
        gnu_class: DisplayCell,
        neomacs_class: DisplayCell,
    },
    Colors {
        cell: DisplayCell,
        contract: DisplayColorContract,
        gnu: DisplayCellColors,
        neomacs: DisplayCellColors,
    },
    RowWrap {
        row: TuiRow,
        gnu: bool,
        neomacs: bool,
    },
    CursorPosition {
        gnu: DisplayCell,
        neomacs: DisplayCell,
    },
    CursorVisibility {
        gnu: CursorVisibility,
        neomacs: CursorVisibility,
    },
}

/// The complete result of comparing two terminal displays.
#[derive(Debug, PartialEq, Eq)]
pub struct DisplayReport {
    unexpected: Vec<DisplayDifference>,
}

impl DisplayReport {
    pub fn is_satisfied(&self) -> bool {
        self.unexpected.is_empty()
    }

    pub fn unexpected(&self) -> &[DisplayDifference] {
        &self.unexpected
    }
}

/// Compare the complete visible state of two virtual terminal screens.
pub fn compare_displays(gnu: &vt100::Screen, neomacs: &vt100::Screen) -> DisplayReport {
    compare_displays_with_environment(gnu, neomacs, None, DisplayColorContract::ResolvedRgb)
}

/// Compare complete visible state under an explicit terminal-color contract.
pub fn compare_displays_with_color_contract(
    gnu: &vt100::Screen,
    neomacs: &vt100::Screen,
    color_contract: DisplayColorContract,
) -> DisplayReport {
    compare_displays_with_environment(gnu, neomacs, None, color_contract)
}

/// Compare two displays after canonicalizing only values declared by a
/// paired fixture environment.
pub fn compare_displays_in_environment(
    gnu: &vt100::Screen,
    neomacs: &vt100::Screen,
    environment: &PairedDisplayEnvironment,
) -> DisplayReport {
    compare_displays_with_environment(
        gnu,
        neomacs,
        Some(environment),
        DisplayColorContract::ResolvedRgb,
    )
}

/// Compare the displays of a paired editor session under their automatically
/// captured isolated HOME and TMPDIR mappings.
pub fn compare_session_displays(gnu: &TuiSession, neomacs: &TuiSession) -> DisplayReport {
    let environment = PairedDisplayEnvironment::from_sessions(gnu, neomacs);
    compare_displays_in_environment(gnu.screen(), neomacs.screen(), &environment)
}

fn compare_displays_with_environment(
    gnu: &vt100::Screen,
    neomacs: &vt100::Screen,
    environment: Option<&PairedDisplayEnvironment>,
    color_contract: DisplayColorContract,
) -> DisplayReport {
    let color_policy = color_contract.policy();
    let empty_environment = PairedDisplayEnvironment::new();
    let environment = environment.unwrap_or(&empty_environment);
    let gnu_size = DisplaySize::from(gnu.size());
    let neomacs_size = DisplaySize::from(neomacs.size());
    let mut unexpected = Vec::new();
    if gnu_size != neomacs_size {
        unexpected.push(DisplayDifference::Geometry {
            gnu: gnu_size,
            neomacs: neomacs_size,
        });
    }
    let rows = gnu_size.rows.min(neomacs_size.rows);
    // Both peers' rows with the declared spellings replaced by their tokens.
    // Every comparison runs over these, so a spelling that is spelled with
    // different widths cannot shift the cells that follow it.
    let aligned: Vec<_> = (0..rows)
        .map(|row| {
            environment.aligned_rows(gnu, neomacs, row, gnu_size.columns, neomacs_size.columns)
        })
        .collect();
    for row in 0..rows {
        let gnu_text = visible_row_text(gnu, row, gnu_size.columns);
        let neomacs_text = visible_row_text(neomacs, row, neomacs_size.columns);
        let (gnu_row, neomacs_row) = &aligned[row as usize];
        // Equal raw text is equal display: the declared pairs can only exempt
        // characters, never add or remove any.
        let text_matches = gnu_text == neomacs_text
            || gnu_row
                .iter()
                .zip(neomacs_row)
                .all(|(ours, theirs)| ours.displays_same_as(*theirs));
        if !text_matches {
            unexpected.push(DisplayDifference::TextRow {
                row: TuiRow::absolute(row.into()),
                gnu: gnu_text,
                neomacs: neomacs_text,
            });
        }
        let gnu_wrapped = gnu.row_wrapped(row);
        let neomacs_wrapped = neomacs.row_wrapped(row);
        if gnu_wrapped != neomacs_wrapped {
            unexpected.push(DisplayDifference::RowWrap {
                row: TuiRow::absolute(row.into()),
                gnu: gnu_wrapped,
                neomacs: neomacs_wrapped,
            });
        }
    }
    let mut gnu_style_origins = std::collections::HashMap::new();
    let mut neomacs_style_origins = std::collections::HashMap::new();
    for row in 0..rows {
        let (gnu_row, neomacs_row) = &aligned[row as usize];
        for (column, (gnu_aligned, neomacs_aligned)) in gnu_row.iter().zip(neomacs_row).enumerate()
        {
            let at = DisplayCell {
                row,
                column: column as u16,
            };
            // A token stands for a span with no cell-for-cell counterpart, so
            // it takes part in no style or color comparison.
            let (Some(gnu_cell), Some(neomacs_cell)) =
                (gnu_aligned.styled_cell(), neomacs_aligned.styled_cell())
            else {
                continue;
            };
            let gnu_class = *gnu_style_origins
                .entry(VisibleCellStyle::for_color_policy(gnu_cell, color_policy))
                .or_insert(at);
            let neomacs_class = *neomacs_style_origins
                .entry(VisibleCellStyle::for_color_policy(
                    neomacs_cell,
                    color_policy,
                ))
                .or_insert(at);
            if gnu_class != neomacs_class {
                unexpected.push(DisplayDifference::StyleClass {
                    cell: at,
                    gnu_class,
                    neomacs_class,
                });
            }
            if let (Some(gnu_colors), Some(neomacs_colors)) = (
                color_policy.cell_colors(gnu_cell),
                color_policy.cell_colors(neomacs_cell),
            ) && gnu_colors != neomacs_colors
            {
                unexpected.push(DisplayDifference::Colors {
                    cell: at,
                    contract: color_contract,
                    gnu: gnu_colors,
                    neomacs: neomacs_colors,
                });
            }
        }
    }
    let (gnu_cursor_row, gnu_cursor_column) = gnu.cursor_position();
    let (neomacs_cursor_row, neomacs_cursor_column) = neomacs.cursor_position();
    let gnu_cursor = DisplayCell {
        row: gnu_cursor_row,
        column: gnu_cursor_column,
    };
    let neomacs_cursor = DisplayCell {
        row: neomacs_cursor_row,
        column: neomacs_cursor_column,
    };
    if gnu_cursor != neomacs_cursor {
        unexpected.push(DisplayDifference::CursorPosition {
            gnu: gnu_cursor,
            neomacs: neomacs_cursor,
        });
    }
    let gnu_cursor_visibility = CursorVisibility::from_hidden(gnu.hide_cursor());
    let neomacs_cursor_visibility = CursorVisibility::from_hidden(neomacs.hide_cursor());
    if gnu_cursor_visibility != neomacs_cursor_visibility {
        unexpected.push(DisplayDifference::CursorVisibility {
            gnu: gnu_cursor_visibility,
            neomacs: neomacs_cursor_visibility,
        });
    }
    DisplayReport { unexpected }
}

/// Return the visible text of one row, independent of terminal write history.
///
/// `vt100::Screen::contents_between` preserves written trailing spaces while
/// omitting never-written trailing cells.  Those states are observably
/// different on the wire but display the same blank cells.  `ExactDisplay`
/// compares the rendered display (and separately compares every cell's visible
/// colors and style class), so it canonicalizes only trailing ASCII blanks.
/// Tests that need exact write-state parity use [`RawTerminalSnapshot`] instead.
fn visible_row_text(screen: &vt100::Screen, row: u16, columns: u16) -> String {
    screen
        .contents_between(row, 0, row, columns)
        .trim_end_matches(' ')
        .to_string()
}

#[cfg(test)]
#[path = "tests/exact_display_test.rs"]
mod exact_display_tests;

#[cfg(test)]
#[path = "tests/git_fixture_test.rs"]
mod git_fixture_tests;

#[cfg(test)]
#[path = "tests/snapshot_test.rs"]
mod snapshot_tests;

#[cfg(test)]
#[path = "tests/package_harness_test.rs"]
mod package_harness_tests;

pub mod git_fixture;
pub mod package_harness;
pub mod package_scenario;
#[allow(dead_code)]
pub mod pair;

pub use snapshot::Snapshot;
pub mod snapshot;
