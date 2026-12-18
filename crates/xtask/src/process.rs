//! Subprocess execution, PATH lookup, environment scrubbing, and shell-quoted
//! command logging for xtask.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Instant;

use crate::Result;
use crate::fresh_build::options::FreshBuildOptions;
use crate::fresh_build::{AOT_PRELOAD_DRY_RUN_ENV, AOT_PRELOAD_ENV};

/// The cargo invocation that runs one of the workspace's own CLI crates.
///
/// xtask is a command launcher, so the commands it does not implement are
/// spawned rather than linked. Linking them put their dependency trees --
/// twenty-three crates, and `neomacs-perf`'s default features pull GStreamer --
/// into every `cargo xtask fresh-build`, including the five release jobs, for
/// commands a release never runs.
pub(crate) fn workspace_cli_command(
    package: &str,
    cargo_flags: &[&str],
    args: impl IntoIterator<Item = OsString>,
) -> Command {
    let mut command = Command::new(cargo_program());
    command.arg("run").arg("--quiet").arg("-p").arg(package);
    command.args(cargo_flags);
    command.arg("--");
    command.args(args);
    command
}

/// Run [`workspace_cli_command`] and adopt its outcome as this command's own.
///
/// A failing child has already said why on this terminal, so its exit code is
/// forwarded rather than wrapped: an extra `error: … failed: exit status: 1`
/// above the real message only buries it.
pub(crate) fn run_workspace_cli(
    package: &str,
    cargo_flags: &[&str],
    args: impl IntoIterator<Item = OsString>,
) -> Result<()> {
    let status = workspace_cli_command(package, cargo_flags, args)
        .status()
        .map_err(|error| format!("failed to launch {package}: {error}"))?;
    if status.success() {
        return Ok(());
    }
    std::process::exit(status.code().unwrap_or(1));
}

pub(crate) fn resolve_cli_path(repo_root: &Path, raw: OsString) -> PathBuf {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        repo_root.join(path)
    }
}
pub(crate) fn cargo_program() -> PathBuf {
    tool_program("cargo")
}

pub(crate) fn tool_program(name: &str) -> PathBuf {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_program_on_path(name, env::var_os("PATH").as_deref(), &cwd)
        .unwrap_or_else(|| PathBuf::from(name))
}

pub(crate) fn resolve_program_on_path(
    program: &str,
    path: Option<&OsStr>,
    cwd: &Path,
) -> Option<PathBuf> {
    let path = path?;
    let candidate_names = path_lookup_candidate_names(program);
    for dir in env::split_paths(path) {
        let dir = if dir.is_absolute() {
            dir
        } else {
            cwd.join(dir)
        };
        for candidate_name in &candidate_names {
            let candidate = dir.join(candidate_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub(crate) fn path_lookup_candidate_names(program: &str) -> Vec<OsString> {
    path_lookup_candidate_names_with(program, env::var_os("PATHEXT").as_deref())
}

pub(crate) fn path_lookup_candidate_names_with(
    program: &str,
    pathext: Option<&OsStr>,
) -> Vec<OsString> {
    let program_path = Path::new(program);
    if program_path.extension().is_some() {
        return vec![OsString::from(program)];
    }

    #[cfg(windows)]
    {
        let pathext = pathext.unwrap_or_else(|| OsStr::new(".COM;.EXE;.BAT;.CMD"));
        let mut candidates = Vec::new();
        for ext in env::split_paths(pathext) {
            let ext = ext.as_os_str().to_string_lossy();
            let ext = ext.trim_matches(';').trim();
            if ext.is_empty() {
                continue;
            }
            let ext = if ext.starts_with('.') {
                ext.to_string()
            } else {
                format!(".{ext}")
            };
            let candidate = OsString::from(format!("{program}{ext}"));
            if !candidates.iter().any(|existing: &OsString| {
                existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&candidate.to_string_lossy())
            }) {
                candidates.push(candidate);
            }
        }
        candidates
    }

    #[cfg(not(windows))]
    {
        let _ = pathext;
        vec![OsString::from(program)]
    }
}

pub(crate) const CAPTURED_OUTPUT_TAIL_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandExecutionMode {
    /// Stream child stdio directly to the parent (Cargo builds, interactive steps).
    Inherit,
    /// Detach stdin and sink combined stdout/stderr into an unlinked temporary
    /// file (`tempfile::tempfile()`), logging concise start/completion lines.
    /// Regular files never block on an undrained pty (`file_tty_write`) or a
    /// fixed-capacity pipe; on failure the bounded output tail is attached.
    CapturedStep,
    /// Same unlinked-file stdio isolation as `CapturedStep`, but silent per
    /// job on success so parallel wave coordinators emit one summary line per
    /// wave instead of flooding stdout from N concurrent workers.
    CapturedWaveJob,
}

pub(crate) fn run_command(
    options: &FreshBuildOptions,
    cwd: &Path,
    program: &Path,
    args: &[OsString],
    envs: &[(OsString, OsString)],
) -> Result<()> {
    run_command_with_mode(
        options,
        cwd,
        program,
        args,
        envs,
        CommandExecutionMode::Inherit,
    )
}

pub(crate) fn run_captured_step(
    options: &FreshBuildOptions,
    cwd: &Path,
    program: &Path,
    args: &[OsString],
    envs: &[(OsString, OsString)],
) -> Result<()> {
    run_command_with_mode(
        options,
        cwd,
        program,
        args,
        envs,
        CommandExecutionMode::CapturedStep,
    )
}

pub(crate) fn run_captured_wave_job(
    options: &FreshBuildOptions,
    cwd: &Path,
    program: &Path,
    args: &[OsString],
    envs: &[(OsString, OsString)],
) -> Result<()> {
    run_command_with_mode(
        options,
        cwd,
        program,
        args,
        envs,
        CommandExecutionMode::CapturedWaveJob,
    )
}

pub(crate) fn run_command_with_mode(
    options: &FreshBuildOptions,
    cwd: &Path,
    program: &Path,
    args: &[OsString],
    envs: &[(OsString, OsString)],
    mode: CommandExecutionMode,
) -> Result<()> {
    if options.dry_run || mode != CommandExecutionMode::CapturedWaveJob {
        print_command(program.as_os_str(), args);
    }
    if options.dry_run {
        return Ok(());
    }

    let started = Instant::now();
    let program_name = program.file_name().unwrap_or(program.as_os_str());

    let mut command = Command::new(program);
    command.current_dir(cwd);
    command.args(args.iter().map(OsString::as_os_str));
    configure_fresh_build_environment(&mut command, envs);
    if program.file_name() == Some(OsStr::new("cargo")) {
        remove_outer_cargo_env(&mut command);
    }

    let mut capture = match mode {
        CommandExecutionMode::Inherit => None,
        CommandExecutionMode::CapturedStep | CommandExecutionMode::CapturedWaveJob => {
            let file = tempfile::tempfile()?;
            let stdout_file = file.try_clone()?;
            let stderr_file = file.try_clone()?;
            command
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout_file))
                .stderr(Stdio::from(stderr_file));
            Some(file)
        }
    };

    let status = command.status()?;
    let elapsed_ms = started.elapsed().as_millis();
    if mode != CommandExecutionMode::CapturedWaveJob {
        let args_str = args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "  INFO  [{program_name:?} {args_str}] exited with {} in {elapsed_ms}ms",
            status
                .code()
                .map_or_else(|| "signal".to_string(), |c| c.to_string()),
        );
    }
    if !status.success() {
        if let Some(file) = capture.as_mut() {
            let tail = read_captured_tail(file, CAPTURED_OUTPUT_TAIL_BYTES)
                .unwrap_or_else(|err| format!("<failed to read captured output: {err}>"));
            return Err(command_failure_with_output(program, args, status, &tail).into());
        }
        return Err(command_failure(program, args, status).into());
    }
    Ok(())
}

pub(crate) fn read_captured_tail(file: &mut fs::File, max_bytes: usize) -> std::io::Result<String> {
    let len = file.seek(SeekFrom::End(0))?;
    if len == 0 {
        return Ok(String::new());
    }
    let start = len.saturating_sub(max_bytes as u64);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    if start > 0 {
        Ok(format!(
            "[captured output truncated: showing last {} of {} bytes]\n{}",
            bytes.len(),
            len,
            text
        ))
    } else {
        Ok(text.into_owned())
    }
}

pub(crate) fn command_failure_with_output(
    program: &Path,
    args: &[OsString],
    status: ExitStatus,
    captured: &str,
) -> String {
    let mut rendered = command_failure(program, args, status);
    let trimmed = captured.trim_end();
    if !trimmed.is_empty() {
        rendered.push_str("\n--- captured output ---\n");
        rendered.push_str(trimmed);
        rendered.push_str("\n--- end captured output ---");
    }
    rendered
}

pub(crate) const BUILD_TIME_EMACS_ENV_VARS: [&str; 2] = ["EMACSLOADPATH", "EMACSNATIVELOADPATH"];

/// Configure one fresh-build child without inheriting dump producer controls.
///
/// This command is owned by the invoking build process. Producer flags are
/// enabled by their presence, so neither an inherited `=0` nor a dry-run flag may
/// override the command-line plan. Only the final dump gets explicit flags.
pub(crate) fn configure_fresh_build_environment(
    command: &mut Command,
    envs: &[(OsString, OsString)],
) {
    command.env_remove(AOT_PRELOAD_ENV);
    command.env_remove(AOT_PRELOAD_DRY_RUN_ENV);
    command.envs(envs.iter().map(|(key, value)| (key, value)));
    remove_build_time_emacs_env(command);
}

/// Keep xtask's bootstrap, generation, compilation, and dump subprocesses
/// isolated from the invoking user's installed Emacs packages.  GNU Emacs's
/// build makefiles likewise unexport these variables before invoking Emacs.
pub(crate) fn remove_build_time_emacs_env(command: &mut Command) {
    for key in BUILD_TIME_EMACS_ENV_VARS {
        command.env_remove(key);
    }
}

pub(crate) fn remove_outer_cargo_env(command: &mut Command) {
    for (key, _) in env::vars_os() {
        if should_remove_outer_cargo_env(&key) {
            command.env_remove(key);
        }
    }
}

pub(crate) fn should_remove_outer_cargo_env(key: &OsStr) -> bool {
    let Some(key) = key.to_str() else {
        return false;
    };

    matches!(
        key,
        "CARGO"
            | "CARGO_CRATE_NAME"
            | "CARGO_MANIFEST_DIR"
            | "CARGO_MANIFEST_LINKS"
            | "CARGO_MANIFEST_PATH"
            | "CARGO_PRIMARY_PACKAGE"
            | "OUT_DIR"
    ) || key.starts_with("CARGO_BIN_EXE_")
        || key.starts_with("CARGO_CFG_")
        || key.starts_with("CARGO_FEATURE_")
        || key.starts_with("CARGO_PKG_")
}

pub(crate) fn command_failure(program: &Path, args: &[OsString], status: ExitStatus) -> String {
    let mut rendered = String::new();
    write!(
        &mut rendered,
        "command failed with status {status}: {}",
        shell_quote(program.as_os_str())
    )
    .expect("write to string");
    for arg in args {
        rendered.push(' ');
        rendered.push_str(&shell_quote(arg.as_os_str()));
    }
    rendered
}

pub(crate) fn redirected_command_failure(
    program: &Path,
    args: &[OsString],
    input: Option<&Path>,
    output: &Path,
    status: ExitStatus,
) -> String {
    let mut rendered = String::new();
    write!(
        &mut rendered,
        "command failed with status {status}: {}",
        redirected_command_string(program.as_os_str(), args, input, output)
    )
    .expect("write to string");
    rendered
}

pub(crate) fn print_command(program: &OsStr, args: &[OsString]) {
    let mut rendered = String::from("+ ");
    rendered.push_str(&shell_quote(program));
    for arg in args {
        rendered.push(' ');
        rendered.push_str(&shell_quote(arg.as_os_str()));
    }
    println!("{rendered}");
}

pub(crate) fn print_redirected_command(
    program: &OsStr,
    args: &[OsString],
    input: Option<&Path>,
    output: &Path,
) {
    println!(
        "+ {}",
        redirected_command_string(program, args, input, output)
    );
}

pub(crate) fn redirected_command_string(
    program: &OsStr,
    args: &[OsString],
    input: Option<&Path>,
    output: &Path,
) -> String {
    let mut rendered = String::new();
    rendered.push_str(&shell_quote(program));
    for arg in args {
        rendered.push(' ');
        rendered.push_str(&shell_quote(arg.as_os_str()));
    }
    if let Some(input) = input {
        rendered.push_str(" < ");
        rendered.push_str(&shell_quote(input.as_os_str()));
    }
    rendered.push_str(" > ");
    rendered.push_str(&shell_quote(output.as_os_str()));
    rendered
}

pub(crate) fn print_synthetic_step(message: &str) {
    println!("+ {message}");
}

pub(crate) fn shell_quote(value: &OsStr) -> String {
    let text = value.to_string_lossy();
    if text.is_empty()
        || text
            .chars()
            .any(|ch| ch.is_whitespace() || "'\"\\$`()[]{}*?&;<>|!".contains(ch))
    {
        format!("'{}'", text.replace('\'', "'\"'\"'"))
    } else {
        text.into_owned()
    }
}
