//! Frontend process command assembly, headless GUI session startup, and output retention.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use neomacs_melpa_test_support::{CommandError, MelpaSandbox};

use crate::{ArtifactFile, ArtifactKind, Frontend};

use super::dispatch::PreparedScenario;
use super::{PerfError, RunRequest};

/// How many times a GUI scenario may retry a failed LAUNCH on a fresh
/// display session. Measurement failures -- the sentinel exists -- are never
/// retried.
pub(super) const GUI_LAUNCH_ATTEMPTS: u32 = 5;

static GUI_RUNTIME_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(super) fn prepare_gui_runtime_directory(workspace_root: &Path) -> Result<PathBuf, String> {
    let sequence = GUI_RUNTIME_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let directory = workspace_root
        .join("tmp/gui-runtime")
        .join(format!("{}-{sequence}", std::process::id()));
    fs::create_dir_all(&directory).map_err(|error| {
        format!(
            "failed to create short GUI runtime directory {}: {error}",
            directory.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).map_err(|error| {
            format!(
                "failed to secure GUI runtime directory {}: {error}",
                directory.display()
            )
        })?;
    }
    Ok(directory)
}

/// Start one isolated headless display session for a GUI scenario under the
/// run's private runtime directory. The session always exposes Xwayland so
/// X11-only GNU Emacs builds can run the same scenario beside Neomacs.
pub(super) fn start_bench_session(
    request: &RunRequest,
    prepared: &PreparedScenario,
) -> Result<neomacs_infra::display::WestonBenchSession, String> {
    let (width, height) = match request.frontend() {
        Frontend::Gui { width, height } => (width, height),
        _ => return Err("bench display sessions exist only for the GUI frontend".to_string()),
    };
    neomacs_infra::display::WestonBenchSession::start(
        &prepared.gui_runtime_directory,
        neomacs_infra::display::WestonBenchConfig {
            width,
            height,
            xwayland: true,
            desktop: neomacs_infra::display::WestonDesktop::Solid,
        },
    )
    .map_err(|error| format!("failed to start the bench display session: {error}"))
}

pub(super) fn frontend_command(
    request: &RunRequest,
    workspace_root: &Path,
    prepared: &PreparedScenario,
    display_environment: Option<&neomacs_infra::display::WestonBenchSession>,
) -> Command {
    let frontend = request.frontend();
    let taskset_program = request
        .resolved_taskset()
        .map(Path::as_os_str)
        .unwrap_or_else(|| std::ffi::OsStr::new("taskset"));
    let mut command = match frontend {
        Frontend::Batch => {
            let mut command = if let Some(cpu) = request.machine_policy().cpu {
                let mut command = Command::new(taskset_program);
                command.arg("-c").arg(cpu.to_string()).arg(request.editor());
                command
            } else {
                Command::new(request.editor())
            };
            command.arg("--batch").arg("-Q");
            command
        }
        Frontend::Tui { .. } => {
            let mut command = Command::new("python3");
            command
                .arg(workspace_root.join("tools/bench/pty-run.py"))
                .arg(request.editor())
                .arg("-nw")
                .arg("-Q");
            command
        }
        Frontend::Gui { .. } if prepared.uses_native_display() => {
            let mut command = if let Some(cpu) = request.machine_policy().cpu {
                let mut command = Command::new(taskset_program);
                command.arg("-c").arg(cpu.to_string()).arg(request.editor());
                command
            } else {
                Command::new(request.editor())
            };
            // Maximization is asynchronous on real window managers.  The
            // fixture waits for and validates the resulting body dimensions
            // before inserting the requested video presentation.
            command.arg("-Q").arg("--maximized");
            command
        }
        Frontend::Gui { .. } => {
            let mut command = if let Some(cpu) = request.machine_policy().cpu {
                let mut command = Command::new(taskset_program);
                command.arg("-c").arg(cpu.to_string()).arg(request.editor());
                command
            } else {
                Command::new(request.editor())
            };
            command.arg("-Q");
            command
        }
    };
    // Appended after editor/default frontend flags, before workload --load below.
    // TUI forwards these same tokens through pty-run.py to the real editor.
    command.args(request.editor_arguments());
    configure_benchmark_environment_from(
        &mut command,
        &prepared.sandbox,
        request.benchmark_environment(),
    );
    if matches!(frontend, Frontend::Gui { .. }) {
        // Keep adapter identity in stdout.log, including any software fallback,
        // without enabling per-frame diagnostic logging during measurement.
        command.env(
            "RUST_LOG",
            "warn,neomacs_display_runtime::render_thread::bootstrap=info",
        );
    }
    match frontend {
        Frontend::Batch => {}
        Frontend::Tui { rows, columns } => {
            command
                .env("PTY_ROWS", rows.to_string())
                .env("PTY_COLS", columns.to_string())
                .env("PTY_TIMEOUT", adapter_timeout(request.timeout()))
                .env("PTY_OUTPUT", &prepared.terminal_bytes)
                // The package sandbox deliberately defaults to TERM=dumb for
                // batch tests. A real PTY owns its display capabilities.
                .env("TERM", "screen-256color");
            if let Some(cpu) = request.machine_policy().cpu {
                command.env("PTY_CPU", cpu.to_string());
            }
        }
        Frontend::Gui { .. } if prepared.uses_native_display() => {}
        // The bench display session's environment (private XDG_RUNTIME_DIR,
        // Wayland socket, Xwayland display, locale pin) is owned by
        // neomacs-infra and injected per attempt by the run loop.
        Frontend::Gui {
            width: _,
            height: _,
        } => {
            if let Some(session) = display_environment {
                command.envs(
                    session
                        .env()
                        .iter()
                        .map(|(name, value)| (name.as_str(), value.as_str())),
                );
            }
        }
    }
    crate::portable_dump::configure_capture(&mut command, &prepared.provenance);
    prepared.add_workload_arguments(&mut command);
    command.current_dir(workspace_root);
    command
        .env_remove("EMACSLOADPATH")
        .env("SENTINEL", &prepared.sentinel)
        .env("NEOMACS_PERF_RESULT", &prepared.result)
        .env("NEOMACS_PERF_WORKLOAD", request.scenario.workload_str())
        // The fixture reports this name in its result JSON, so a
        // fixture shared by two rows (mx-tab) writes the identity the
        // validator demands rather than a hardcoded one.
        .env("NEOMACS_PERF_SCENARIO_ID", request.scenario.workload_str())
        .env(
            "NEOMACS_PERF_ITERATIONS",
            request.iterations().get().to_string(),
        );
    prepared.add_workload_environment(&mut command);
    command
}

fn adapter_timeout(outer_timeout: Duration) -> String {
    let grace = Duration::from_millis(500).min(outer_timeout / 10);
    format!("{:.3}", outer_timeout.saturating_sub(grace).as_secs_f64())
}

#[cfg(test)]
pub(crate) fn configure_benchmark_environment(command: &mut Command, sandbox: &MelpaSandbox) {
    configure_benchmark_environment_from(
        command,
        sandbox,
        super::passthrough::benchmark_passthrough_environment(),
    );
}

pub(crate) fn configure_benchmark_environment_from(
    command: &mut Command,
    sandbox: &MelpaSandbox,
    environment: impl IntoIterator<Item = (String, std::ffi::OsString)>,
) {
    command.env_clear();
    command.envs(environment);
    command.envs(sandbox.process_environment());
}

pub(super) fn command_error_details(
    error: CommandError,
    timeout: Duration,
) -> (String, Option<Output>) {
    match error {
        CommandError::Launch(error) => {
            (format!("failed to launch frontend adapter: {error}"), None)
        }
        CommandError::TimedOut(output) => (
            format!("frontend adapter timed out after {timeout:?}"),
            Some(output),
        ),
        CommandError::Capture(error) => (
            format!("failed to capture frontend adapter output: {error}"),
            None,
        ),
    }
}

pub(super) fn write_process_output(
    run_directory: &Path,
    output: &Output,
) -> Result<Vec<ArtifactFile>, PerfError> {
    let outputs = [
        (ArtifactKind::Stdout, "stdout.log", output.stdout.as_slice()),
        (ArtifactKind::Stderr, "stderr.log", output.stderr.as_slice()),
    ];
    let mut files = Vec::with_capacity(outputs.len());
    for (kind, name, bytes) in outputs {
        let path = run_directory.join(name);
        #[expect(
            clippy::disallowed_methods,
            reason = "editor stdout/stderr captured into this run's own artifact directory; read only by the harness, not a published product."
        )]
        fs::write(&path, bytes).map_err(|source| PerfError::WriteArtifact {
            path: path.clone(),
            source,
        })?;
        files.push(ArtifactFile {
            kind,
            path: PathBuf::from(name),
        });
    }
    Ok(files)
}

pub(super) fn frontend_artifacts_if_present(prepared: &PreparedScenario) -> Vec<ArtifactFile> {
    // The compositor log lives inside the bench session's artifact root
    // (neomacs-infra writes it there); the legacy run-directory path remains
    // for artifacts produced before the display session moved into
    // neomacs-infra. Whichever exists is retained.
    let compositor_log = if prepared.gui_weston_log.is_file() {
        prepared.gui_weston_log.clone()
    } else {
        prepared
            .gui_runtime_directory
            .join(neomacs_infra::display::WESTON_BENCH_LOG_FILE)
    };
    [
        (ArtifactKind::TerminalByteStream, &prepared.terminal_bytes),
        (ArtifactKind::FrontendLog, &prepared.gui_app_log),
        (ArtifactKind::CompositorLog, &compositor_log),
    ]
    .into_iter()
    .filter(|(_, path)| path.is_file())
    .map(|(kind, path)| ArtifactFile {
        kind,
        path: relative_artifact_path(path),
    })
    .collect()
}

pub(super) fn relative_artifact_path(path: &Path) -> PathBuf {
    path.file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| path.to_path_buf())
}

pub(super) fn frontend_name(frontend: Frontend) -> &'static str {
    match frontend {
        Frontend::Batch => "batch",
        Frontend::Tui { .. } => "TUI",
        Frontend::Gui { .. } => "GUI",
    }
}
