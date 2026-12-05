//! Typed build provenance embedded by `build.rs`.
//!
//! Keep this deliberately smaller than a general telemetry fingerprint. The
//! source revision/date identify the code, while target/profile/rustc identify
//! the build domain. Wall-clock build time is omitted so rebuilding identical
//! source does not change the binary merely because time passed.

use std::{fmt::Write, num::NonZeroU32};

#[path = "../pgo_instrumentation.rs"]
mod pgo_instrumentation;
use pgo_instrumentation::PgoInstrumentation;

impl PgoInstrumentation {
    fn from_embedded(value: Option<&'static str>) -> Self {
        match usable_embedded_value(value) {
            Some("profile-generate") => Self::ProfileGenerate,
            // Only the source-owned build script produces this transport.
            // Older builds without it retain their original ordinary line.
            Some(_) | None => Self::None,
        }
    }

    const fn version_marker(self) -> &'static str {
        match self {
            Self::None => "",
            Self::ProfileGenerate => " [profile-generate]",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceRevision {
    Git {
        sha: &'static str,
        commit_timestamp: Option<&'static str>,
        worktree: WorktreeState,
    },
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorktreeState {
    Clean,
    Dirty,
    Unknown,
}

impl WorktreeState {
    fn embedded() -> Self {
        match usable_embedded_value(option_env!("VERGEN_GIT_DIRTY")) {
            Some("false") => Self::Clean,
            Some("true") => Self::Dirty,
            Some(_) | None => Self::Unknown,
        }
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Clean => "",
            Self::Dirty => " (dirty)",
            Self::Unknown => " (worktree state unknown)",
        }
    }
}

impl SourceRevision {
    fn embedded() -> Self {
        match usable_embedded_value(option_env!("VERGEN_GIT_SHA")) {
            None => Self::Unknown,
            Some(sha) => Self::Git {
                sha,
                commit_timestamp: usable_embedded_value(option_env!("VERGEN_GIT_COMMIT_TIMESTAMP")),
                worktree: WorktreeState::embedded(),
            },
        }
    }

    const fn sha(self) -> &'static str {
        match self {
            Self::Git { sha, .. } => sha,
            Self::Unknown => "unknown",
        }
    }

    const fn worktree_suffix(self) -> &'static str {
        match self {
            Self::Git { worktree, .. } => worktree.suffix(),
            Self::Unknown => "",
        }
    }

    const fn commit_timestamp(self) -> &'static str {
        match self {
            Self::Git {
                commit_timestamp: Some(timestamp),
                ..
            } => timestamp,
            Self::Git {
                commit_timestamp: None,
                ..
            }
            | Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BuildProfile(&'static str);

impl BuildProfile {
    fn embedded() -> Self {
        Self(
            match usable_embedded_value(option_env!("NEOMACS_BUILD_PROFILE")) {
                Some(profile) => profile,
                None => "unknown-profile",
            },
        )
    }

    const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Version of the profile-name contract, supplied only by the build script.
/// Missing or idempotent metadata cannot attest a profile's current meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuildProfileEpoch {
    Known(NonZeroU32),
    Unknown,
}

impl BuildProfileEpoch {
    fn from_embedded(value: Option<&'static str>) -> Self {
        match usable_embedded_value(value).and_then(|value| value.parse::<NonZeroU32>().ok()) {
            Some(epoch) => Self::Known(epoch),
            None => Self::Unknown,
        }
    }
}

impl std::fmt::Display for BuildProfileEpoch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Known(epoch) => std::fmt::Display::fmt(epoch, formatter),
            Self::Unknown => formatter.write_str("unknown"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BuildProvenance {
    source: SourceRevision,
    target: &'static str,
    profile: BuildProfile,
    profile_epoch: BuildProfileEpoch,
    pgo_instrumentation: PgoInstrumentation,
    rustc: &'static str,
}

impl BuildProvenance {
    fn embedded() -> Self {
        Self {
            source: SourceRevision::embedded(),
            target: match usable_embedded_value(option_env!("VERGEN_CARGO_TARGET_TRIPLE")) {
                Some(target) => target,
                None => "unknown-target",
            },
            profile: BuildProfile::embedded(),
            profile_epoch: BuildProfileEpoch::from_embedded(option_env!(
                "NEOMACS_BUILD_PROFILE_EPOCH"
            )),
            pgo_instrumentation: PgoInstrumentation::from_embedded(option_env!(
                "NEOMACS_BUILD_PGO_INSTRUMENTATION"
            )),
            rustc: match usable_embedded_value(option_env!("VERGEN_RUSTC_SEMVER")) {
                Some(rustc) => rustc,
                None => "unknown",
            },
        }
    }

    fn write_to(self, output: &mut String) {
        let _ = writeln!(
            output,
            "Git commit: {}{}",
            self.source.sha(),
            self.source.worktree_suffix()
        );
        let _ = writeln!(output, "Source date: {}", self.source.commit_timestamp());
        let _ = writeln!(
            output,
            "Build: {} (profile-epoch {}){} for {} with rustc {}",
            self.profile.as_str(),
            self.profile_epoch,
            self.pgo_instrumentation.version_marker(),
            self.target,
            self.rustc
        );
    }
}

fn usable_embedded_value(value: Option<&'static str>) -> Option<&'static str> {
    match value {
        Some("") | Some("VERGEN_IDEMPOTENT_OUTPUT") | None => None,
        Some(value) => Some(value),
    }
}

pub(crate) fn write_build_provenance(output: &mut String) {
    BuildProvenance::embedded().write_to(output);
}

pub(crate) fn git_commit_summary() -> String {
    let source = SourceRevision::embedded();
    format!("{}{}", source.sha(), source.worktree_suffix())
}

#[cfg(test)]
#[path = "build_info/tests/build_info_test.rs"]
mod tests;
