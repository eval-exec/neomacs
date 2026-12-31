//! Process re-execution for `(kill-emacs _ RESTART)` / `restart-emacs`.
//!
//! Mirrors GNU Emacs 31.1's `Fkill_emacs` (`src/emacs.c:1403-1532, 2954-3089`)
//! and `w32_reexec_emacs` (`src/w32.c:10938-11005`):
//!
//! - Captures the initial executable path, original command-line arguments, and
//!   (on Windows) raw command line + launch working directory once at process
//!   startup before `--chdir` or Lisp evaluation mutates process state.
//! - Supplies [`ProcessRestartPreflight`] to the evaluator so Unix pre-shutdown
//!   validation runs *before* `kill-emacs-hook` and signals catchable GNU errors
//!   when the executable is gone.
//! - Executes the post-shutdown re-exec uniformly across GUI, interactive TTY,
//!   batch, and daemon sessions once the render loop / terminal / evaluator
//!   teardown is complete.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use neovm_core::emacs_core::eval::ProcessRestartPreflight;

use super::ProcessExitDisposition;
use super::platform_startup::LaunchDirectory;

/// Session topology governing platform-specific re-exec behavior.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RestartSessionKind {
    /// Interactive graphical session.
    Gui,
    /// Interactive terminal (`-nw`) session.
    InteractiveTty,
    /// Noninteractive `--batch` session.
    Batch,
    /// Daemon session (`--daemon` / `--bg-daemon` / `--fg-daemon`).
    Daemon,
}

/// Mask applied to `STARTUPINFOW::dwFlags` before relaunching on Windows,
/// matching GNU `src/w32.c:10948` (`si.dwFlags &= 0xbbff`) to clear
/// undocumented flags (`0x4000` and `0x0400`) that break re-exec'd Emacs.
const WINDOWS_STARTUPINFO_FLAG_MASK: u32 = 0xbbff;

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
const fn sanitize_windows_startup_flags(flags: u32) -> u32 {
    flags & WINDOWS_STARTUPINFO_FLAG_MASK
}

#[cfg(windows)]
#[derive(Clone, Debug)]
struct WindowsRestartContext {
    /// NUL-terminated UTF-16 copy of `GetCommandLineW()` captured at startup
    /// (GNU `src/emacs.c:1403`).
    cmdline: Vec<u16>,
    /// Launch working directory captured before `--chdir` (GNU `src/emacs.c:1529`).
    initial_wd: Option<PathBuf>,
}

#[cfg(windows)]
impl WindowsRestartContext {
    fn capture(initial_wd: Option<PathBuf>) -> Self {
        Self {
            cmdline: capture_windows_command_line(),
            initial_wd,
        }
    }
}

/// Immutable startup snapshot needed to validate and perform a restart.
#[derive(Clone, Debug)]
pub(super) struct ProcessRestartPlan {
    executable: Option<PathBuf>,
    argv: Vec<OsString>,
    #[cfg(windows)]
    windows: WindowsRestartContext,
}

impl ProcessRestartPlan {
    /// Capture the current process's executable, argv, and platform relaunch
    /// metadata once at startup before `--chdir` runs.
    pub(super) fn capture(process_args: &[OsString], launch_dir: &LaunchDirectory) -> Self {
        Self::capture_for_args(process_args, launch_dir.as_path().map(Path::to_path_buf))
    }

    /// Capture a restart plan for an explicit argv slice (used by normal
    /// startup and by forked zygote batch workers whose argv comes over IPC).
    pub(super) fn capture_for_args(process_args: &[OsString], initial_wd: Option<PathBuf>) -> Self {
        // GNU Emacs only records and restores `initial_wd` on Windows
        // (`src/emacs.c:1529-1532, 3073-3078`); Unix `execvp` intentionally
        // inherits the current working directory and still succeeds if the
        // launch directory was later removed.
        #[cfg(not(windows))]
        let _ = initial_wd;
        Self {
            executable: std::env::current_exe().ok(),
            argv: process_args.to_vec(),
            #[cfg(windows)]
            windows: WindowsRestartContext::capture(initial_wd),
        }
    }

    #[cfg(test)]
    fn from_parts_for_test(executable: Option<PathBuf>, argv: Vec<OsString>) -> Self {
        Self {
            executable,
            argv,
            #[cfg(windows)]
            windows: WindowsRestartContext {
                cmdline: Vec::new(),
                initial_wd: None,
            },
        }
    }

    /// Build the evaluator-facing pre-shutdown validation policy
    /// (GNU `src/emacs.c:2979-3003`).
    pub(super) fn preflight(&self) -> ProcessRestartPreflight {
        #[cfg(windows)]
        {
            ProcessRestartPreflight::DeferredToOs
        }
        #[cfg(not(windows))]
        {
            ProcessRestartPreflight::UnixExecutable {
                argv0: self
                    .argv
                    .first()
                    .map(|arg| arg.to_string_lossy().into_owned()),
                executable: self.executable.clone(),
            }
        }
    }

    /// Re-execute the editor after teardown.
    ///
    /// On success this function does not return: Unix replaces the current
    /// process image via `execvp`, and Windows spawns the new process via
    /// `CreateProcessW` and exits `0` (matching GNU `src/w32.c:11001`).
    /// On failure it prints `Unable to re-execute Emacs` to stderr and returns
    /// so the caller can fall through to normal process exit with the requested
    /// exit code (GNU `src/emacs.c:3079-3088`).
    pub(super) fn execute_or_log_failure(
        &self,
        session: RestartSessionKind,
        exit_disposition: ProcessExitDisposition,
    ) {
        flush_standard_streams();
        let error = self.execute_platform(session, exit_disposition);
        eprintln!("neomacs: Unable to re-execute Emacs: {error}");
        let _ = std::io::stderr().flush();
    }

    #[cfg(unix)]
    fn execute_platform(
        &self,
        session: RestartSessionKind,
        _exit_disposition: ProcessExitDisposition,
    ) -> std::io::Error {
        use std::os::unix::process::CommandExt;

        let mut command = match build_unix_command(self.executable.as_deref(), &self.argv, session)
        {
            Ok(command) => command,
            Err(error) => return error,
        };
        command.exec()
    }

    #[cfg(windows)]
    fn execute_platform(
        &self,
        session: RestartSessionKind,
        exit_disposition: ProcessExitDisposition,
    ) -> std::io::Error {
        match reexec_windows(&self.windows, session) {
            Ok(()) => {
                // GNU `w32_reexec_emacs` exits 0 once CreateProcess succeeds.
                super::finish_process_exit(0, exit_disposition);
                std::process::exit(0);
            }
            Err(error) => error,
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn execute_platform(
        &self,
        _session: RestartSessionKind,
        _exit_disposition: ProcessExitDisposition,
    ) -> std::io::Error {
        let _ = self;
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "process restart is not supported on this platform",
        )
    }
}

/// Build the Unix `execvp` command for a restart.
///
/// Mirrors GNU `src/emacs.c:3076-3077`: sets `argv[0]` to the resolved
/// executable path and replays the original arguments. For daemon sessions,
/// rewrites `--daemon` / `--bg-daemon` to `--fg-daemon[=name]` so an already
/// detached daemon restarts in place without forking a second time, and clears
/// macOS's one-shot background readiness FD environment variable.
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
fn build_unix_command(
    executable: Option<&Path>,
    argv: &[OsString],
    session: RestartSessionKind,
) -> Result<std::process::Command, std::io::Error> {
    if argv.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "no command line arguments recorded",
        ));
    }
    let Some(executable) = executable else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "unknown Emacs executable",
        ));
    };

    let mut command = std::process::Command::new(executable);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.arg0(executable);
    }

    match session {
        RestartSessionKind::Gui
        | RestartSessionKind::InteractiveTty
        | RestartSessionKind::Batch => {
            command.args(&argv[1..]);
        }
        RestartSessionKind::Daemon => {
            #[cfg(target_os = "macos")]
            command.env_remove(super::daemon::BACKGROUND_REEXEC_ENV_VAR);
            for arg in rewrite_daemon_restart_args(&argv[1..]) {
                command.arg(arg);
            }
        }
    }
    Ok(command)
}

/// Rewrite daemon launch flags (`--daemon`, `--bg-daemon`, etc.) to their
/// `--fg-daemon[=name]` equivalents while preserving `--` terminators and
/// standard-option operands (e.g. `--eval "--daemon"`).
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
fn rewrite_daemon_restart_args(tail_args: &[OsString]) -> Vec<OsString> {
    let mut rewritten = Vec::with_capacity(tail_args.len());
    let mut index = 0;
    while index < tail_args.len() {
        let arg = &tail_args[index];
        if arg == "--" {
            rewritten.extend_from_slice(&tail_args[index..]);
            break;
        }
        if let Some(options) = super::daemon::parse_option(arg) {
            let fg_flag = options.name.map_or_else(
                || "--fg-daemon".into(),
                |name| {
                    let mut flag = OsString::from("--fg-daemon=");
                    flag.push(name);
                    flag
                },
            );
            rewritten.push(fg_flag);
            index += 1;
        } else {
            let operands =
                super::args::classify_standard_arg(arg).map_or(0, |matched| matched.operands);
            let end = (index + 1 + operands).min(tail_args.len());
            rewritten.extend_from_slice(&tail_args[index..end]);
            index = end;
        }
    }
    rewritten
}

fn flush_standard_streams() {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    #[cfg(unix)]
    {
        // SAFETY: `fflush(NULL)` flushes all open C stdio output streams before
        // `execvp` replaces the process image.
        unsafe {
            libc::fflush(std::ptr::null_mut());
        }
    }
}

#[cfg(windows)]
fn capture_windows_command_line() -> Vec<u16> {
    use windows_sys::Win32::System::Environment::GetCommandLineW;

    // SAFETY: `GetCommandLineW` returns a process-lifetime NUL-terminated UTF-16 string.
    let ptr = unsafe { GetCommandLineW() };
    if ptr.is_null() {
        return Vec::new();
    }
    let mut len = 0usize;
    // SAFETY: `ptr` points to a valid NUL-terminated wide string owned by the OS.
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `ptr` has `len + 1` initialized `u16` elements including the trailing NUL.
    unsafe { std::slice::from_raw_parts(ptr, len + 1) }.to_vec()
}

#[cfg(windows)]
struct OwnedWinHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};

        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: handle ownership was transferred from `CreateProcessW`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Relaunch Emacs on Windows via `CreateProcessW`, matching GNU
/// `w32_reexec_emacs` (`src/w32.c:10938-11005`).
#[cfg(windows)]
fn reexec_windows(
    context: &WindowsRestartContext,
    session: RestartSessionKind,
) -> Result<(), std::io::Error> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        CONSOLE_FONT_INFO, CONSOLE_SCREEN_BUFFER_INFO, GetConsoleFontSize,
        GetConsoleScreenBufferInfo, GetCurrentConsoleFont, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_CONSOLE, CreateProcessW, GetStartupInfoW, NORMAL_PRIORITY_CLASS,
        PROCESS_INFORMATION, STARTF_USECOUNTCHARS, STARTF_USESIZE, STARTUPINFOW,
    };

    if context.cmdline.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty Windows command line",
        ));
    }

    // SAFETY: `STARTUPINFOW` is a plain C struct; `GetStartupInfoW` populates it.
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    unsafe {
        GetStartupInfoW(&mut si);
    }
    si.dwFlags = sanitize_windows_startup_flags(si.dwFlags);

    let creation_flags = match session {
        RestartSessionKind::InteractiveTty => {
            // Inherit console dimensions as in GNU `src/w32.c:10949-10980`.
            // SAFETY: Win32 console queries take valid output struct pointers.
            unsafe {
                let screen_handle = GetStdHandle(STD_OUTPUT_HANDLE);
                if !screen_handle.is_null() && screen_handle != INVALID_HANDLE_VALUE {
                    let mut screen_info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
                    if GetConsoleScreenBufferInfo(screen_handle, &mut screen_info) != 0 {
                        si.dwXCountChars = u32::try_from(screen_info.dwSize.X).unwrap_or(0);
                        si.dwYCountChars = u32::try_from(screen_info.dwSize.Y).unwrap_or(0);
                        let mut font_info: CONSOLE_FONT_INFO = std::mem::zeroed();
                        if GetCurrentConsoleFont(screen_handle, 0, &mut font_info) != 0 {
                            let font_size = GetConsoleFontSize(screen_handle, font_info.nFont);
                            let cols = i32::from(screen_info.srWindow.Right)
                                - i32::from(screen_info.srWindow.Left)
                                + 1;
                            let rows = i32::from(screen_info.srWindow.Bottom)
                                - i32::from(screen_info.srWindow.Top)
                                + 1;
                            if cols > 0 && rows > 0 && font_size.X > 0 && font_size.Y > 0 {
                                si.dwXSize = (cols * i32::from(font_size.X)) as u32;
                                si.dwYSize = (rows * i32::from(font_size.Y)) as u32;
                                si.dwFlags |= STARTF_USESIZE;
                            }
                        }
                        si.dwFlags |= STARTF_USECOUNTCHARS;
                    }
                }
            }
            CREATE_NEW_CONSOLE
        }
        RestartSessionKind::Gui | RestartSessionKind::Batch | RestartSessionKind::Daemon => {
            NORMAL_PRIORITY_CLASS
        }
    };

    // Match GNU `src/w32.c:10985`: restore initial working directory before
    // `CreateProcessW` in case the command line names a relative executable.
    let wdir_wide: Option<Vec<u16>> = context.initial_wd.as_ref().map(|wdir| {
        let _ = std::env::set_current_dir(wdir);
        wdir.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    });
    let wdir_ptr = wdir_wide
        .as_ref()
        .map_or(std::ptr::null(), |buf| buf.as_ptr());

    // `CreateProcessW` requires a mutable NUL-terminated command-line buffer.
    let mut cmdline_mut = context.cmdline.clone();
    if cmdline_mut.last().copied() != Some(0) {
        cmdline_mut.push(0);
    }

    // SAFETY: `PROCESS_INFORMATION` is a plain C struct initialized by `CreateProcessW`.
    let mut proc_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let status = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmdline_mut.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0, // FALSE: do not inherit handles (GNU src/w32.c:10991)
            creation_flags,
            std::ptr::null(),
            wdir_ptr,
            &si,
            &mut proc_info,
        )
    };
    if status == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _thread = OwnedWinHandle(proc_info.hThread);
    let _process = OwnedWinHandle(proc_info.hProcess);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn sanitize_windows_startup_flags_clears_undocumented_bits() {
        assert_eq!(sanitize_windows_startup_flags(0xffff), 0xbbff);
        assert_eq!(sanitize_windows_startup_flags(0x4400), 0x0000);
        assert_eq!(sanitize_windows_startup_flags(0x0001), 0x0001);
    }

    #[test]
    fn rewrite_daemon_args_converts_bg_daemon_and_preserves_operands_and_terminator() {
        let rewritten = rewrite_daemon_restart_args(&os_args(&[
            "--eval",
            "--daemon=literal-operand",
            "--bg-daemon=work",
            "--daemon",
            "--",
            "--daemon=after-terminator",
        ]));
        assert_eq!(
            rewritten,
            os_args(&[
                "--eval",
                "--daemon=literal-operand",
                "--fg-daemon=work",
                "--fg-daemon",
                "--",
                "--daemon=after-terminator",
            ])
        );
    }

    #[test]
    fn build_unix_command_preserves_non_daemon_args_and_sets_executable() {
        let exe = PathBuf::from("/opt/neomacs/bin/neomacs");
        let argv = os_args(&["./neomacs", "-Q", "--batch", "--eval", "(+ 1 2)"]);
        let cmd = build_unix_command(Some(&exe), &argv, RestartSessionKind::Batch).unwrap();
        assert_eq!(cmd.get_program(), exe.as_os_str());
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert_eq!(
            args,
            vec!["-Q", "--batch", "--eval", "(+ 1 2)"]
                .into_iter()
                .map(std::ffi::OsStr::new)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn build_unix_command_rejects_empty_argv_or_unknown_executable() {
        let exe = PathBuf::from("/opt/neomacs/bin/neomacs");
        assert!(build_unix_command(Some(&exe), &[], RestartSessionKind::Gui).is_err());
        assert!(build_unix_command(None, &os_args(&["neomacs"]), RestartSessionKind::Gui).is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn preflight_reflects_recorded_argv0_and_executable() {
        let plan = ProcessRestartPlan::from_parts_for_test(
            Some(PathBuf::from("/no/such/neomacs")),
            os_args(&["./custom-argv0", "-Q"]),
        );
        assert_eq!(
            plan.preflight(),
            ProcessRestartPreflight::UnixExecutable {
                argv0: Some("./custom-argv0".to_owned()),
                executable: Some(PathBuf::from("/no/such/neomacs")),
            }
        );
    }
}
