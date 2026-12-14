//! Callgrind capture: deterministic instruction counts of the toggled
//! edit-loop region plus valgrind's per-function self-cost report.
//!
//! Kept out of the harness engine so the engine's line budget stays a
//! budget; the engine only chooses the backend and the artifact names.

use std::fs;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{capture::ProfileCaptureError, launcher::relative_artifact_path};
use crate::{ArtifactFile, ArtifactKind, ProfileRejection, ProfileVerdict};

/// The identity vgdb will use for the measured run: the client environment
/// pins USER/LOGNAME/HOSTNAME (the MELPA sandbox), and `callgrind_control`
/// must be told the same values or it cannot open the shared-memory file.
pub(crate) fn client_vgdb_identity(command: &Command) -> (std::ffi::OsString, std::ffi::OsString) {
    let mut user = None;
    let mut logname = None;
    let mut host = None;
    for (name, value) in command.get_envs() {
        let Some(value) = value else { continue };
        match name.to_str() {
            Some("USER") => user = Some(value.to_os_string()),
            Some("LOGNAME") => logname = Some(value.to_os_string()),
            Some("HOSTNAME") => host = Some(value.to_os_string()),
            _ => {}
        }
    }
    let mut fallback_user = std::ffi::OsString::from("neomacs");
    let mut fallback_host = std::ffi::OsString::from("localhost");
    for (name, value) in crate::profile_gate::vgdb_identity_environment() {
        match name {
            "USER" => fallback_user = value,
            "HOSTNAME" => fallback_host = value,
            _ => {}
        }
    }
    (
        user.or(logname).unwrap_or(fallback_user),
        host.unwrap_or(fallback_host),
    )
}

/// The vgdb pipe prefix for one capture. Valgrind and the gate's
/// `callgrind_control` must name the same prefix: the harness clears the
/// child environment, so the default TMPDIR-based handshake cannot match.
pub(crate) fn vgdb_prefix(directory: &Path) -> PathBuf {
    directory.join("vgdb-prefix")
}

/// Data and report file names for one callgrind capture.
pub(crate) fn data_and_report(directory: &Path) -> (PathBuf, PathBuf) {
    (
        directory.join("callgrind.out"),
        directory.join("callgrind-report.txt"),
    )
}

/// Wrap `command` in valgrind. For an edit-loop scope instrumentation starts
/// off and the profile gate toggles it with `callgrind_control`; a whole-process
/// scope instruments from the start, since no gate runs.
///
/// When the harness pins the editor with `taskset -c <cpu> <editor> ...`,
/// valgrind is inserted *after* the pin: a valgrind client that execs another
/// program (taskset) leaves callgrind's dump empty, so the pinned launcher must
/// stay outside valgrind and the editor must be the client.
pub(crate) fn wrap(command: Command, data: &Path, instrument_from_start: bool) -> Command {
    let mut profiled = match affinity_wrapper(&command) {
        Some(AffinityWrapper {
            program,
            cpu,
            editor,
            editor_arguments,
        }) => {
            let mut launcher = Command::new(program);
            launcher.arg("-c").arg(cpu).arg("valgrind");
            profiled_arguments(&mut launcher, data, instrument_from_start);
            launcher.arg(editor).args(editor_arguments);
            launcher
        }
        None => {
            let mut profiled = Command::new("valgrind");
            profiled_arguments(&mut profiled, data, instrument_from_start);
            profiled.arg(command.get_program());
            profiled.args(command.get_args());
            profiled
        }
    };
    if let Some(directory) = command.get_current_dir() {
        profiled.current_dir(directory);
    }
    profiled.env_clear();
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => {
                profiled.env(name, value);
            }
            None => {
                profiled.env_remove(name);
            }
        }
    }
    profiled
}

fn profiled_arguments(command: &mut Command, data: &Path, instrument_from_start: bool) {
    command.arg("--tool=callgrind");
    if !instrument_from_start {
        command.arg("--instr-atstart=no");
    }
    command.arg("--quiet");
    let directory = data
        .parent()
        .expect("callgrind data has a parent directory");
    command.arg(format!(
        "--vgdb-prefix={}",
        vgdb_prefix(directory).display()
    ));
    command.arg(format!("--callgrind-out-file={}", data.display()));
}

struct AffinityWrapper {
    program: std::ffi::OsString,
    cpu: std::ffi::OsString,
    editor: std::ffi::OsString,
    editor_arguments: Vec<std::ffi::OsString>,
}

/// Recognize the harness's `taskset -c <cpu> <editor> <arguments...>` shape.
fn affinity_wrapper(command: &Command) -> Option<AffinityWrapper> {
    let program = command.get_program();
    if Path::new(program).file_name() != Some(std::ffi::OsStr::new("taskset")) {
        return None;
    }
    let mut arguments = command.get_args();
    if arguments.next()? != std::ffi::OsStr::new("-c") {
        return None;
    }
    let cpu = arguments.next()?.to_os_string();
    let editor = arguments.next()?.to_os_string();
    Some(AffinityWrapper {
        program: program.to_os_string(),
        cpu,
        editor,
        editor_arguments: arguments.map(std::ffi::OsString::from).collect(),
    })
}

/// Verify the capture, render `callgrind_annotate --inclusive=no`, and return
/// the artifact list the run record retains.
#[expect(
    clippy::disallowed_methods,
    reason = "callgrind hotspot report written into this profile run's own artifact directory; the publication seam does not apply to run-local diagnostics."
)]
pub(crate) fn collect(
    data: &Path,
    report_path: &Path,
) -> Result<Vec<ArtifactFile>, ProfileCaptureError> {
    if !data.is_file() {
        return Err(ProfileCaptureError {
            message: format!("callgrind did not produce profile data {}", data.display()),
            files: Vec::new(),
        });
    }
    let mut files = vec![ArtifactFile {
        kind: ArtifactKind::NativeProfileData,
        path: relative_artifact_path(data),
    }];
    let output = Command::new("callgrind_annotate")
        .arg("--inclusive=no")
        .arg(data)
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| ProfileCaptureError {
            message: format!("failed to launch callgrind_annotate: {error}"),
            files: files.clone(),
        })?;
    let mut report = output.stdout;
    if !output.stderr.is_empty() {
        report.extend_from_slice(b"\n# callgrind_annotate stderr\n");
        report.extend_from_slice(&output.stderr);
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "callgrind hotspot report: a run-local diagnostic written into the run's own artifact directory beside the profile data; not a published artifact."
    )]
    fs::write(report_path, &report).map_err(|error| ProfileCaptureError {
        message: format!(
            "failed to write callgrind hotspot report {}: {error}",
            report_path.display()
        ),
        files: files.clone(),
    })?;
    files.push(ArtifactFile {
        kind: ArtifactKind::NativeProfileReport,
        path: relative_artifact_path(report_path),
    });
    if !output.status.success() {
        return Err(ProfileCaptureError {
            message: format!("callgrind_annotate exited with status {}", output.status),
            files,
        });
    }
    instruction_count(data).map_err(|message| ProfileCaptureError {
        message,
        files: files.clone(),
    })?;
    Ok(files)
}

/// Total instructions callgrind recorded in the toggled edit-loop region.
///
/// A capture toggled through vgdb writes `summary: 0` in its header (the
/// running summary at the start of the part) while the part's final cost is
/// the `totals:` line, so the totals are the count; the header summary is
/// only a fallback for a capture that has no totals line.
pub(crate) fn instruction_count(path: &Path) -> Result<NonZeroU64, String> {
    use std::io::BufRead;

    let file = fs::File::open(path)
        .map_err(|error| format!("failed to read callgrind data {}: {error}", path.display()))?;
    let mut header_summary = None;
    let mut totals = 0u64;
    let mut saw_totals = false;
    for line in std::io::BufReader::new(file).lines() {
        let line = line.map_err(|error| {
            format!("failed to read callgrind data {}: {error}", path.display())
        })?;
        let (value, is_total) = if let Some(rest) = line.strip_prefix("summary: ") {
            (rest, false)
        } else if let Some(rest) = line.strip_prefix("totals: ") {
            (rest, true)
        } else {
            continue;
        };
        let first = value
            .split_whitespace()
            .next()
            .ok_or_else(|| format!("callgrind data {} has an empty count", path.display()))?;
        let count: u64 = first.parse().map_err(|_| {
            format!(
                "callgrind data {} has an invalid count {first}",
                path.display()
            )
        })?;
        if is_total {
            totals += count;
            saw_totals = true;
        } else {
            header_summary = Some(count);
        }
    }
    let count = if saw_totals {
        totals
    } else {
        header_summary.unwrap_or(0)
    };
    NonZeroU64::new(count)
        .ok_or_else(|| format!("callgrind data {} recorded no instructions", path.display()))
}

/// Verdict for a successful callgrind run. The paths stored in the artifact
/// stay relative to the run directory; only `data_on_disk` is resolved.
pub(crate) fn verdict(data_on_disk: &Path, data: &Path, report: &Path) -> ProfileVerdict {
    match instruction_count(data_on_disk) {
        Ok(instruction_count) => ProfileVerdict::CallgrindCaptured {
            callgrind_data_path: data.to_path_buf(),
            hotspot_report_path: report.to_path_buf(),
            instruction_count,
        },
        Err(message) => ProfileVerdict::Rejected {
            reason: ProfileRejection::InfrastructureFailure { message },
        },
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "test module: scratch data under a tempdir"
)]
mod tests {
    use super::*;

    fn arguments(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_affinity_launcher_stays_outside_valgrind() {
        let mut command = Command::new("taskset");
        command.args(["-c", "6", "/arms/a/neomacs", "--batch", "-Q"]);
        let wrapped = wrap(command, Path::new("/run/callgrind.out"), false);
        assert_eq!(wrapped.get_program(), std::ffi::OsStr::new("taskset"));
        let arguments = arguments(&wrapped);
        assert_eq!(&arguments[..3], ["-c", "6", "valgrind"]);
        assert!(arguments.contains(&"--tool=callgrind".to_string()));
        assert!(arguments.contains(&"--callgrind-out-file=/run/callgrind.out".to_string()));
        assert!(arguments.contains(&"--vgdb-prefix=/run/vgdb-prefix".to_string()));
        assert_eq!(
            &arguments[arguments.len() - 3..],
            ["/arms/a/neomacs", "--batch", "-Q"]
        );
    }

    #[test]
    fn instruction_count_uses_the_part_totals() {
        let directory = neomacs_test_env::TestScratchDir::new("callgrind-count").expect("scratch");
        let path = directory.path().join("callgrind.out");
        std::fs::write(
            &path,
            "# callgrind format\nversion: 1\npart: 1\nsummary: 0\n\ntotals: 2607189\n",
        )
        .expect("data");
        assert_eq!(
            instruction_count(&path).expect("count"),
            NonZeroU64::new(2_607_189).expect("non-zero")
        );
    }

    #[test]
    fn whole_process_instruments_from_the_start() {
        let mut command = Command::new("/arms/a/neomacs");
        command.args(["--batch"]);
        let wrapped = wrap(command, Path::new("/run/callgrind.out"), true);
        let arguments = arguments(&wrapped);
        assert!(arguments.contains(&"--tool=callgrind".to_string()));
        assert!(!arguments.contains(&"--instr-atstart=no".to_string()));
    }

    #[test]
    fn a_plain_editor_is_wrapped_directly() {
        let mut command = Command::new("/arms/a/neomacs");
        command.args(["--batch", "-Q"]);
        let wrapped = wrap(command, Path::new("/run/callgrind.out"), false);
        assert_eq!(wrapped.get_program(), std::ffi::OsStr::new("valgrind"));
        let arguments = arguments(&wrapped);
        assert!(arguments.contains(&"--tool=callgrind".to_string()));
        assert_eq!(
            &arguments[arguments.len() - 3..],
            ["/arms/a/neomacs", "--batch", "-Q"]
        );
    }
}
