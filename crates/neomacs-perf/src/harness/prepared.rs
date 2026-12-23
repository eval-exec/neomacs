//! Prepared scenario inputs, launch argument/environment wiring, and
//! post-run input-integrity verification.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use neomacs_melpa_test_support::{MelpaSandbox, PreparedPackageSet};

use crate::catalog::MxTabMode;
use crate::native_video::NativeVideoPresentationTarget;
use crate::{ArtifactFile, ArtifactKind};

use super::launcher::relative_artifact_path;
use super::provenance::sha256_file;
use super::scenarios;
use super::scenarios::org_journal::{ExternalJournalInput, journal_file_in_directory};

pub(crate) struct PreparedScenario {
    pub(super) fixture: PathBuf,
    pub(super) provenance: PathBuf,
    pub(super) result: PathBuf,
    pub(super) sentinel: PathBuf,
    pub(super) terminal_bytes: PathBuf,
    pub(super) gui_app_log: PathBuf,
    pub(super) gui_weston_log: PathBuf,
    pub(super) gui_runtime_directory: PathBuf,
    pub(super) sandbox: MelpaSandbox,
    pub(super) workload: PreparedWorkload,
}

pub(super) enum PreparedWorkload {
    RustLspTyping {
        startup: PathBuf,
        source: PathBuf,
        replay: PathBuf,
        grammar_directory: PathBuf,
        grammar_libraries: Vec<PathBuf>,
        packages: Box<PreparedPackageSet>,
    },
    MxTab(MxTabMode),
    Scrolling,
    /// The fixture is the whole input: no extra artifact, argument or variable.
    FixtureOnly,
    BoundedSearch(scenarios::bounded_search::Settings),
    ElispBenchmarks {
        package_dir: PathBuf,
        report: PathBuf,
    },
    ScaleStress {
        org_news: PathBuf,
    },
    EditorWorkload {
        source: PathBuf,
        repository: Option<PathBuf>,
        startup: Option<PathBuf>,
        packages: Option<Box<PreparedPackageSet>>,
    },
    OrgJournal {
        startup: PathBuf,
        journal_directory: PathBuf,
        journal_date: String,
        external_journal: Option<ExternalJournalInput>,
        packages: Box<PreparedPackageSet>,
    },
    GuiStartup(scenarios::gui_startup::StartupProbe),
    ImagePreview {
        image_directory: PathBuf,
        manifest: PathBuf,
        images: Vec<PathBuf>,
    },
    NativeVideo {
        video_file: PathBuf,
        video_file_sha256: String,
        video_file_size_bytes: u64,
        display_environment: BTreeMap<String, String>,
        presentation_target: NativeVideoPresentationTarget,
    },
}

impl PreparedScenario {
    pub(super) fn verify_inputs_unchanged(&self) -> Result<(), String> {
        let PreparedWorkload::NativeVideo {
            video_file,
            video_file_sha256,
            video_file_size_bytes,
            ..
        } = &self.workload
        else {
            return Ok(());
        };
        let metadata = fs::metadata(video_file).map_err(|error| {
            format!(
                "failed to re-inspect native-video input {}: {error}",
                video_file.display()
            )
        })?;
        let observed_hash = sha256_file(video_file)?;
        if metadata.len() != *video_file_size_bytes || observed_hash != *video_file_sha256 {
            return Err(format!(
                "native-video input changed while the benchmark was running: {}",
                video_file.display()
            ));
        }
        Ok(())
    }

    /// Re-hash an external journal source after the run.  The scenario
    /// works on a copy inside the run directory; this proves the source
    /// file the user pointed at was never written.
    pub(super) fn verify_external_journal_unchanged(&self) -> Result<(), String> {
        let PreparedWorkload::OrgJournal {
            external_journal: Some(journal),
            ..
        } = &self.workload
        else {
            return Ok(());
        };
        let metadata = fs::metadata(&journal.path).map_err(|error| {
            format!(
                "failed to re-inspect journal input {}: {error}",
                journal.path.display()
            )
        })?;
        let observed_hash = sha256_file(&journal.path)?;
        if metadata.len() != journal.size_bytes || observed_hash != journal.sha256 {
            return Err(format!(
                "journal input changed while the benchmark was running: {}",
                journal.path.display()
            ));
        }
        Ok(())
    }

    pub(super) fn input_artifacts(&self) -> Vec<ArtifactFile> {
        let mut artifacts = vec![
            ArtifactFile {
                kind: ArtifactKind::ScenarioFixture,
                path: relative_artifact_path(&self.fixture),
            },
            ArtifactFile {
                kind: ArtifactKind::InputProvenance,
                path: relative_artifact_path(&self.provenance),
            },
        ];
        match &self.workload {
            PreparedWorkload::ImagePreview { images, .. } => {
                artifacts.extend(images.iter().map(|path| ArtifactFile {
                    kind: ArtifactKind::GeneratedImage,
                    path: relative_artifact_path(path),
                }));
            }
            PreparedWorkload::EditorWorkload {
                source, startup, ..
            } => {
                artifacts.push(ArtifactFile {
                    kind: ArtifactKind::SourceFixture,
                    path: relative_artifact_path(source),
                });
                if let Some(startup) = startup {
                    artifacts.push(ArtifactFile {
                        kind: ArtifactKind::PackageStartup,
                        path: relative_artifact_path(startup),
                    });
                }
            }
            PreparedWorkload::OrgJournal {
                startup,
                journal_directory,
                ..
            } => {
                artifacts.push(ArtifactFile {
                    kind: ArtifactKind::PackageStartup,
                    path: relative_artifact_path(startup),
                });
                if let Some(journal) = journal_file_in_directory(journal_directory) {
                    artifacts.push(ArtifactFile {
                        kind: ArtifactKind::SourceFixture,
                        path: relative_artifact_path(&journal),
                    });
                }
            }
            PreparedWorkload::RustLspTyping {
                startup,
                source,
                replay,
                grammar_libraries,
                ..
            } => {
                for (kind, path) in [
                    (ArtifactKind::PackageStartup, startup),
                    (ArtifactKind::SourceFixture, source),
                    (ArtifactKind::LspReplay, replay),
                ] {
                    artifacts.push(ArtifactFile {
                        kind,
                        path: relative_artifact_path(path),
                    });
                }
                artifacts.extend(grammar_libraries.iter().map(|path| {
                    ArtifactFile {
                        kind: ArtifactKind::TreeSitterGrammar,
                        path: PathBuf::from("tree-sitter").join(
                            path.file_name()
                                .expect("copied grammar library has a file name"),
                        ),
                    }
                }));
            }
            PreparedWorkload::ScaleStress { org_news } => {
                artifacts.push(ArtifactFile {
                    kind: ArtifactKind::SourceFixture,
                    path: relative_artifact_path(org_news),
                });
            }
            PreparedWorkload::MxTab(_)
            | PreparedWorkload::Scrolling
            | PreparedWorkload::FixtureOnly
            | PreparedWorkload::BoundedSearch(_)
            | PreparedWorkload::ElispBenchmarks { .. }
            | PreparedWorkload::GuiStartup(_)
            | PreparedWorkload::NativeVideo { .. } => {}
        }
        artifacts
    }

    pub(super) fn add_workload_arguments(&self, command: &mut Command) {
        match &self.workload {
            PreparedWorkload::RustLspTyping { startup, .. }
            | PreparedWorkload::EditorWorkload {
                startup: Some(startup),
                ..
            }
            | PreparedWorkload::OrgJournal { startup, .. } => {
                command.arg("--load").arg(startup);
            }
            PreparedWorkload::EditorWorkload { startup: None, .. }
            | PreparedWorkload::MxTab(_)
            | PreparedWorkload::Scrolling
            | PreparedWorkload::FixtureOnly
            | PreparedWorkload::BoundedSearch(_)
            | PreparedWorkload::ElispBenchmarks { .. }
            | PreparedWorkload::ScaleStress { .. }
            | PreparedWorkload::GuiStartup(_)
            | PreparedWorkload::ImagePreview { .. }
            | PreparedWorkload::NativeVideo { .. } => {}
        }
        command.arg("--load").arg(&self.fixture);
    }

    pub(super) fn add_workload_environment(&self, command: &mut Command) {
        match &self.workload {
            PreparedWorkload::MxTab(MxTabMode::Steady) => {
                // Five warm-up completions: enough to cross the JIT and cache
                // warm-up the cold row's 5 timed calls otherwise absorb. The
                // fixture owns the semantics; this owns the decision.
                command.env("NEOMACS_PERF_WARMUP_COMPLETIONS", "5");
            }
            PreparedWorkload::BoundedSearch(settings) => {
                command
                    .env("NEOMACS_PERF_BUFFER_SIZE", settings.buffer_size.to_string())
                    .env("NEOMACS_PERF_EDIT", if settings.edit { "1" } else { "0" })
                    .env(
                        "NEOMACS_PERF_SEARCH",
                        if settings.search { "1" } else { "0" },
                    );
            }
            PreparedWorkload::ElispBenchmarks {
                package_dir,
                report,
            } => {
                command
                    .env("NEOMACS_PERF_ELB_DIR", package_dir)
                    .env("NEOMACS_PERF_ELB_REPORT", report);
            }
            PreparedWorkload::ScaleStress { org_news } => {
                command.env("NEOMACS_PERF_SCALE_ORG_NEWS", org_news);
            }
            PreparedWorkload::RustLspTyping {
                source,
                replay,
                grammar_directory,
                packages,
                ..
            } => {
                command
                    .envs(packages.process_environment())
                    .env("NEOMACS_PERF_SOURCE", source)
                    .env("NEOMACS_PERF_LSP_REPLAY", replay)
                    .env("NEOMACS_PERF_TREE_SITTER_DIR", grammar_directory);
            }
            PreparedWorkload::EditorWorkload {
                source,
                repository,
                packages,
                ..
            } => {
                command.env("NEOMACS_PERF_SOURCE", source);
                if let Some(repository) = repository {
                    command.env("NEOMACS_PERF_REPOSITORY", repository);
                }
                if let Some(packages) = packages {
                    command.envs(packages.process_environment());
                }
            }
            PreparedWorkload::OrgJournal {
                journal_directory,
                journal_date,
                packages,
                ..
            } => {
                command
                    .envs(packages.process_environment())
                    .env("NEOMACS_PERF_JOURNAL_DIR", journal_directory)
                    .env("NEOMACS_PERF_JOURNAL_DATE", journal_date);
            }
            PreparedWorkload::GuiStartup(probe) => probe.add_environment(command),
            PreparedWorkload::ImagePreview {
                image_directory,
                manifest,
                ..
            } => {
                command
                    .env("NEOMACS_PERF_IMAGE_DIR", image_directory)
                    .env("NEOMACS_PERF_IMAGE_MANIFEST", manifest);
            }
            PreparedWorkload::NativeVideo {
                video_file,
                display_environment,
                presentation_target,
                ..
            } => {
                command
                    .envs(display_environment)
                    .env("NEOMACS_PERF_VIDEO_FILE", video_file)
                    .env(
                        "NEOMACS_PERF_VIDEO_WIDTH",
                        presentation_target.width().to_string(),
                    )
                    .env(
                        "NEOMACS_PERF_VIDEO_HEIGHT",
                        presentation_target.height().to_string(),
                    )
                    .env("NEOMACS_GPU_FRAME_TIMING", "1");
            }
            PreparedWorkload::MxTab(MxTabMode::Cold)
            | PreparedWorkload::Scrolling
            | PreparedWorkload::FixtureOnly => {}
        }
    }

    /// Per-attempt launch preparation, run immediately before each spawn.
    pub(super) fn prepare_launch(&self, command: &mut Command) -> Result<(), String> {
        let PreparedWorkload::GuiStartup(probe) = &self.workload else {
            return Ok(());
        };
        probe.prepare_launch(command)
    }

    pub(super) const fn uses_native_display(&self) -> bool {
        matches!(&self.workload, PreparedWorkload::NativeVideo { .. })
    }
}
