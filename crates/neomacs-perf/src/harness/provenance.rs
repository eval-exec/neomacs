//! Editor, harness, and fixture provenance collection and verification.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::Command;

use neomacs_melpa_test_support::MelpaSandbox;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{EditorCapabilities, EditorKind, EditorProvenance};

use super::launcher::configure_benchmark_environment_from;
use super::passthrough::benchmark_passthrough_environment;

pub(crate) fn ensure_uninstrumented_editor_version(version: &str) -> Result<(), String> {
    if version
        .lines()
        .any(|line| line.starts_with("Build: ") && line.contains("[profile-generate]"))
    {
        return Err("PGO profile-generation instrumentation cannot be measured; select a non-instrumented executable".to_owned());
    }
    Ok(())
}

pub(crate) fn collect_editor_provenance(
    editor: &Path,
    sandbox: &MelpaSandbox,
) -> Result<EditorProvenance, String> {
    collect_editor_provenance_with_environment(
        editor,
        sandbox,
        benchmark_passthrough_environment().into_iter().collect(),
    )
}

pub(crate) fn collect_editor_provenance_with_environment(
    editor: &Path,
    sandbox: &MelpaSandbox,
    environment: BTreeMap<String, std::ffi::OsString>,
) -> Result<EditorProvenance, String> {
    let metadata = fs::metadata(editor)
        .map_err(|error| format!("failed to inspect editor {}: {error}", editor.display()))?;
    let canonical_path = fs::canonicalize(editor).map_err(|error| {
        format!(
            "failed to resolve editor executable {}: {error}",
            editor.display()
        )
    })?;
    let version = editor_identity_value(editor, "--version", sandbox, &environment)?;
    ensure_uninstrumented_editor_version(&version)?;
    let capabilities = editor_capabilities(editor, sandbox, &environment)?;
    let lowercase_version = version.to_ascii_lowercase();
    let kind = if lowercase_version.contains("neomacs") {
        EditorKind::Neomacs
    } else if lowercase_version.contains("gnu emacs") {
        EditorKind::GnuEmacs
    } else {
        EditorKind::Unknown
    };
    Ok(EditorProvenance {
        path: canonical_path.to_string_lossy().into_owned(),
        executable_sha256: sha256_file(editor)?,
        executable_size_bytes: metadata.len(),
        pdump_fingerprint: editor_identity_value(editor, "--fingerprint", sandbox, &environment)?,
        portable_dump: crate::portable_dump::probe_with_environment(
            editor,
            sandbox,
            environment.clone(),
        )?,
        version,
        kind,
        capabilities,
    })
}

fn editor_capabilities(
    editor: &Path,
    sandbox: &MelpaSandbox,
    environment: &BTreeMap<String, std::ffi::OsString>,
) -> Result<EditorCapabilities, String> {
    let mut command = Command::new(editor);
    configure_benchmark_environment_from(&mut command, sandbox, environment.clone());
    command.args([
        "--batch",
        "-Q",
        "--eval",
        r#"(princ (format "%d,%d,%d,%d,%d,%d" (if (and (fboundp 'native-comp-available-p) (native-comp-available-p)) 1 0) (if (and (fboundp 'treesit-available-p) (treesit-available-p)) 1 0) (if (fboundp 'module-load) 1 0) (if (fboundp 'neomacs-video-load) 1 0) (if (fboundp 'neomacs-webkit-create) 1 0) (if (fboundp 'neomacs-terminal-create) 1 0)))"#,
    ]);
    let output = command
        .output()
        .map_err(|error| format!("failed to query editor capabilities: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "editor capability query exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let value = String::from_utf8(output.stdout)
        .map_err(|error| format!("editor capability output was not UTF-8: {error}"))?;
    let flags = value.trim().split(',').collect::<Vec<_>>();
    let [
        native_compilation,
        tree_sitter,
        dynamic_modules,
        video_playback,
        webview,
        embedded_terminal,
    ] = flags.as_slice()
    else {
        return Err(format!(
            "unexpected editor capability output {:?}",
            value.trim()
        ));
    };
    Ok(EditorCapabilities {
        native_compilation: *native_compilation == "1",
        tree_sitter: *tree_sitter == "1",
        dynamic_modules: *dynamic_modules == "1",
        video_playback: *video_playback == "1",
        webview: *webview == "1",
        embedded_terminal: *embedded_terminal == "1",
    })
}

fn editor_identity_value(
    editor: &Path,
    argument: &str,
    sandbox: &MelpaSandbox,
    environment: &BTreeMap<String, std::ffi::OsString>,
) -> Result<String, String> {
    let mut command = Command::new(editor);
    configure_benchmark_environment_from(&mut command, sandbox, environment.clone());
    command.arg(argument);
    if argument == "--version" {
        // Even an admission query flushes LLVM counters in a generation binary.
        // Keep that probe output inside the existing owned sandbox, never an
        // inherited training location or the checkout's working directory.
        command.env(
            "LLVM_PROFILE_FILE",
            sandbox.tmp_dir().join("version-%p.profraw"),
        );
    }
    let output = command.output().map_err(|error| {
        format!(
            "failed to query editor {} with {argument}: {error}",
            editor.display()
        )
    })?;
    if !output.status.success() {
        return Err(format!(
            "editor {} {argument} exited with {}: {}",
            editor.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let value = String::from_utf8(output.stdout)
        .map_err(|error| format!("editor {argument} output was not UTF-8: {error}"))?;
    let value = value.trim();
    if value.is_empty() {
        return Err(format!(
            "editor {} {argument} returned an empty identity",
            editor.display()
        ));
    }
    Ok(value.to_string())
}

pub(crate) fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|error| format!("failed to hash {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("failed to hash {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut hex, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(hex)
}

#[derive(Serialize)]
pub(super) struct HarnessProvenance {
    /// Revision embedded when this harness executable was compiled.
    revision: String,
    checkout_revision: String,
    pub(super) source_tree_dirty: bool,
    harness_inputs_dirty_when_built: bool,
    executable_sha256: String,
    executable_size_bytes: u64,
    invocation: Vec<String>,
}

pub(super) fn collect_harness_provenance(
    workspace_root: &Path,
) -> Result<HarnessProvenance, String> {
    fn git_stdout(workspace_root: &Path, arguments: &[&str]) -> Result<String, String> {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(workspace_root)
            .output()
            .map_err(|error| format!("failed to run git for benchmark provenance: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "git {:?} failed while collecting benchmark provenance: {}",
                arguments,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        String::from_utf8(output.stdout)
            .map(|value| value.trim().to_owned())
            .map_err(|error| format!("git benchmark provenance was not UTF-8: {error}"))
    }

    let executable = std::env::current_exe()
        .map_err(|error| format!("failed to identify benchmark harness executable: {error}"))?;
    let executable_metadata = fs::metadata(&executable).map_err(|error| {
        format!(
            "failed to inspect benchmark harness executable {}: {error}",
            executable.display()
        )
    })?;

    let checkout_revision = git_stdout(workspace_root, &["rev-parse", "HEAD"])?;
    let embedded_revision = option_env!("NEOMACS_PERF_GIT_SHA")
        .filter(|revision| !revision.is_empty() && *revision != "unknown")
        .ok_or_else(|| {
            "sustained native-video acceptance requires a harness with embedded Git provenance"
                .to_owned()
        })?;
    let harness_inputs_dirty_when_built = match option_env!("NEOMACS_PERF_INPUTS_DIRTY") {
        Some("true") => true,
        Some("false") => false,
        Some(value) => {
            return Err(format!(
                "benchmark harness contains invalid build-time dirty marker {value:?}"
            ));
        }
        None => {
            return Err(
                "sustained native-video acceptance requires build-time source provenance"
                    .to_owned(),
            );
        }
    };
    validate_harness_build(
        embedded_revision,
        &checkout_revision,
        harness_inputs_dirty_when_built,
    )?;

    Ok(HarnessProvenance {
        revision: embedded_revision.to_owned(),
        checkout_revision,
        source_tree_dirty: !git_stdout(
            workspace_root,
            &["status", "--porcelain", "--untracked-files=no"],
        )?
        .is_empty(),
        harness_inputs_dirty_when_built,
        executable_sha256: sha256_file(&executable)?,
        executable_size_bytes: executable_metadata.len(),
        invocation: std::env::args_os()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect(),
    })
}

pub(crate) fn validate_harness_revision(embedded: &str, checkout: &str) -> Result<(), String> {
    if embedded == checkout {
        return Ok(());
    }
    Err(format!(
        "benchmark harness was built from {embedded}, but the checkout is {checkout}; rebuild the harness before collecting acceptance evidence"
    ))
}

pub(crate) fn validate_harness_build(
    embedded: &str,
    checkout: &str,
    harness_inputs_dirty_when_built: bool,
) -> Result<(), String> {
    validate_harness_revision(embedded, checkout)?;
    if harness_inputs_dirty_when_built {
        return Err(
            "benchmark harness was built from dirty tracked harness inputs; restore clean inputs and rebuild the harness before collecting acceptance evidence"
                .to_owned(),
        );
    }
    Ok(())
}

#[derive(Serialize)]
pub(super) struct PackageProvenance<'a> {
    pub(super) name: &'a str,
    pub(super) version: &'a str,
    pub(super) repository: &'a str,
    pub(super) revision: &'a str,
    pub(super) upstream_repository: &'a str,
    pub(super) upstream_revision: &'a str,
}

#[derive(Serialize)]
pub(super) struct GrammarProvenance<'a> {
    pub(super) language: &'a str,
    pub(super) repository: &'a str,
    pub(super) revision: &'a str,
}
