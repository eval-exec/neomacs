use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{Frontend, HostProvenance, ScenarioId};

/// Why a completed workload cannot contribute a performance sample.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectnessMismatch {
    pub invariant: String,
    pub expected: String,
    pub actual: String,
}

/// Semantic outcome of a run, kept separate from process execution success.
///
/// Only `Valid` may be aggregated or compared. A completed process with the
/// wrong editor state is a correctness failure, not a fast benchmark result.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum RunVerdict {
    Valid {
        measurements: Vec<Measurement>,
    },
    CorrectnessMismatch {
        mismatches: Vec<CorrectnessMismatch>,
    },
    InfrastructureFailure {
        message: String,
    },
}

impl RunVerdict {
    pub const fn is_valid(&self) -> bool {
        matches!(self, Self::Valid { .. })
    }

    pub fn measurements(&self) -> Option<&[Measurement]> {
        match self {
            Self::Valid { measurements } => Some(measurements),
            Self::CorrectnessMismatch { .. } | Self::InfrastructureFailure { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MetricName {
    WorkloadCpuTime,
    WorkloadWallTime,
    ProcessWallTime,
    PerEditCpuTime,
    PerEditWallTime,
    PerCompletionCpuTime,
    PerBytecodeCallCpuTime,
    Iterations,
    /// Cumulative collection counters at the sampling gate boundaries.
    GcsDoneStart,
    GcsDoneEnd,
    GcsDoneDelta,
    /// Cumulative GC time at the sampling gate boundaries, in microseconds.
    GcElapsedStart,
    GcElapsedEnd,
    GcElapsedDelta,
    Edits,
    Redisplays,
    CompletionHelpCalls,
    CompletionCandidateCount,
    /// Untimed warm-up completions the steady row discarded before opening
    /// its timing window. A count, so an artifact proves the warm-up ran.
    WarmupCompletionHelpCalls,
    ScrollCommandCount,
    OverlayCount,
    LspDiagnosticCount,
    BytecodeCalls,
    CpuCycles,
    Instructions,
    PageFaults,
    BranchMisses,
    CacheMisses,
    L1DataCacheLoadMisses,
    /// Retired instructions that experienced a true L1 instruction-cache miss
    /// (`frontend_retired.l1i_miss`), rather than all instruction fetch requests.
    L1InstructionCacheMisses,
    DataTlbLoadMisses,
    PerOperationCpuTime,
    PerOperationWallTime,
    OperationCount,
    TypePhaseCpuTime,
    CommentPhaseCpuTime,
    KillYankPhaseCpuTime,
    IndentPhaseCpuTime,
    RegexPhaseCpuTime,
    ModePhaseCpuTime,
    FontifyPhaseCpuTime,
    ReplacePhaseCpuTime,
    UndoRedoPhaseCpuTime,
    IsearchPhaseCpuTime,
    BufferSwitchPhaseCpuTime,
    HowManyPhaseCpuTime,
    MotionPhaseCpuTime,
    /// Scrolling, first display of every line in the pass: pays JIT, layout,
    /// and face realisation warm-up. Reported beside `warm-scroll-phase` so
    /// the steady-state cost is never silently blended with warm-up.
    ColdScrollPhaseCpuTime,
    /// Scrolling over already-laid-out rows: the steady-state cost.
    WarmScrollPhaseCpuTime,
    /// Wall time the harness spent on ITSELF inside the timed window: the
    /// per-iteration whole-buffer snapshot, the comparison against it, and
    /// the restore when the workload changed the text.
    ///
    /// `workload-wall-time` wraps the whole iteration loop, so this is part
    /// of it and of `per-operation-wall-time`. It is reported rather than
    /// silently folded in because it is charged UNEQUALLY: whole-buffer
    /// `buffer-substring-no-properties` is a primitive the two engines do not
    /// run at the same speed, so a row can move on this alone.
    HarnessBookkeepingWallTime,
    P50InputToRedisplayLatency,
    P95InputToRedisplayLatency,
    P99InputToRedisplayLatency,
    /// Keystrokes whose input-to-redisplay latency exceeded the 1 ms budget,
    /// as a count over the run. A Poisson count of over-budget events has far
    /// lower variance than any single order statistic of the same samples,
    /// and it is the quantity pause-placement work actually moves; read it
    /// beside the percentiles, never instead of them.
    InputLatencyOverBudgetCount,
    VideoPresentationFramesPerSecond,
    VideoDecodeFramesPerSecond,
    P50VideoPresentationInterval,
    P95VideoPresentationInterval,
    P99VideoPresentationInterval,
    MaxVideoPresentationInterval,
    AverageVideoGpuPassTime,
    VideoDecodedFrames,
    VideoPresentedFrames,
    VideoReplacedFrames,
    VideoLateDroppedFrames,
    VideoBackpressuredFrames,
    VideoGpuPassSamples,
    VideoGpuMemoryBytes,
    VideoSurfacePoolAllocations,
    VideoSurfacePoolReuses,
    VideoSurfacePoolBackpressuredAcquires,
    VideoSurfacePoolInFlightHighWater,
    /// GUI startup, measured from the harness's launch instant (stamped just
    /// before `exec`) to the first frame handed to the platform for
    /// presentation. For an editor without a renderer timeline (GNU Emacs
    /// draws synchronously) this is the first forced redisplay.
    LaunchToFirstFrame,
    /// Launch to `before-init-time`: loader, runtime and dump.
    LaunchToBeforeInit,
    /// Launch to `after-init-time`: init files done (none under `-Q`).
    LaunchToAfterInit,
    /// Launch to `window-setup-hook`, the end of `command-line`.
    LaunchToWindowSetup,
    /// Launch to the return of the first command-loop `(redisplay t)`.
    LaunchToFirstRedisplay,
    /// Launch to Neomacs `main`.
    LaunchToProcessEntered,
    /// Launch to the GUI evaluator context existing.
    LaunchToEvaluatorReady,
    /// Launch to the primary native window existing.
    LaunchToNativeWindow,
    /// Launch to a GPU instance having enumerated its adapters.
    LaunchToGpuAdapters,
    /// Launch to the renderer's device and queue existing.
    LaunchToGpuDevice,
    /// Launch to a configured surface and a renderer that can draw.
    LaunchToRendererReady,
}

impl MetricName {
    /// The only unit in which this metric is valid in persisted artifacts.
    pub const fn canonical_unit(self) -> MetricUnit {
        match self {
            Self::GcElapsedStart
            | Self::GcElapsedEnd
            | Self::GcElapsedDelta
            | Self::WorkloadCpuTime
            | Self::WorkloadWallTime
            | Self::ProcessWallTime
            | Self::TypePhaseCpuTime
            | Self::CommentPhaseCpuTime
            | Self::KillYankPhaseCpuTime
            | Self::IndentPhaseCpuTime
            | Self::RegexPhaseCpuTime
            | Self::ModePhaseCpuTime
            | Self::FontifyPhaseCpuTime
            | Self::ReplacePhaseCpuTime
            | Self::UndoRedoPhaseCpuTime
            | Self::IsearchPhaseCpuTime
            | Self::BufferSwitchPhaseCpuTime
            | Self::HowManyPhaseCpuTime
            | Self::MotionPhaseCpuTime
            | Self::ColdScrollPhaseCpuTime
            | Self::WarmScrollPhaseCpuTime
            | Self::HarnessBookkeepingWallTime
            | Self::P50InputToRedisplayLatency
            | Self::P95InputToRedisplayLatency
            | Self::P99InputToRedisplayLatency
            | Self::P50VideoPresentationInterval
            | Self::P95VideoPresentationInterval
            | Self::P99VideoPresentationInterval
            | Self::MaxVideoPresentationInterval
            | Self::LaunchToFirstFrame
            | Self::LaunchToBeforeInit
            | Self::LaunchToAfterInit
            | Self::LaunchToWindowSetup
            | Self::LaunchToFirstRedisplay
            | Self::LaunchToProcessEntered
            | Self::LaunchToEvaluatorReady
            | Self::LaunchToNativeWindow
            | Self::LaunchToGpuAdapters
            | Self::LaunchToGpuDevice
            | Self::LaunchToRendererReady => MetricUnit::Microseconds,
            Self::PerEditCpuTime | Self::PerEditWallTime => MetricUnit::MicrosecondsPerEdit,
            Self::PerCompletionCpuTime => MetricUnit::MicrosecondsPerCompletion,
            Self::PerBytecodeCallCpuTime => MetricUnit::MicrosecondsPerBytecodeCall,
            Self::PerOperationCpuTime | Self::PerOperationWallTime => {
                MetricUnit::MicrosecondsPerOperation
            }
            Self::AverageVideoGpuPassTime => MetricUnit::MicrosecondsPerFrame,
            Self::VideoPresentationFramesPerSecond | Self::VideoDecodeFramesPerSecond => {
                MetricUnit::FramesPerSecond
            }
            Self::GcsDoneStart
            | Self::GcsDoneEnd
            | Self::GcsDoneDelta
            | Self::Iterations
            | Self::Edits
            | Self::Redisplays
            | Self::CompletionHelpCalls
            | Self::CompletionCandidateCount
            | Self::WarmupCompletionHelpCalls
            | Self::ScrollCommandCount
            | Self::OverlayCount
            | Self::LspDiagnosticCount
            | Self::BytecodeCalls
            | Self::CpuCycles
            | Self::Instructions
            | Self::PageFaults
            | Self::BranchMisses
            | Self::CacheMisses
            | Self::L1DataCacheLoadMisses
            | Self::L1InstructionCacheMisses
            | Self::DataTlbLoadMisses => MetricUnit::Count,
            Self::OperationCount
            | Self::InputLatencyOverBudgetCount
            | Self::VideoDecodedFrames
            | Self::VideoPresentedFrames
            | Self::VideoReplacedFrames
            | Self::VideoLateDroppedFrames
            | Self::VideoBackpressuredFrames
            | Self::VideoGpuPassSamples
            | Self::VideoSurfacePoolAllocations
            | Self::VideoSurfacePoolReuses
            | Self::VideoSurfacePoolBackpressuredAcquires
            | Self::VideoSurfacePoolInFlightHighWater => MetricUnit::Count,
            Self::VideoGpuMemoryBytes => MetricUnit::Bytes,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MetricUnit {
    Microseconds,
    MicrosecondsPerEdit,
    MicrosecondsPerCompletion,
    MicrosecondsPerBytecodeCall,
    MicrosecondsPerOperation,
    MicrosecondsPerFrame,
    FramesPerSecond,
    Bytes,
    Count,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Measurement {
    pub name: MetricName,
    pub value: f64,
    pub unit: MetricUnit,
}

/// Identity of the executable and portable dump observed for a run.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EditorProvenance {
    pub path: String,
    pub executable_sha256: String,
    pub executable_size_bytes: u64,
    /// Build compatibility identifier; this alone does not prove a dump loaded.
    pub pdump_fingerprint: String,
    #[serde(default)]
    pub portable_dump: PortableDumpProvenance,
    pub version: String,
    pub kind: EditorKind,
    pub capabilities: EditorCapabilities,
}

/// Actual `pdumper-stats` state, with loaded file bytes hashed before and after
/// the workload. Legacy artifacts deserialize as unknown, never as undumped.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PortableDumpProvenance {
    #[default]
    Unknown,
    Unavailable,
    NotLoaded,
    Loaded {
        path: String,
        sha256: String,
        size_bytes: u64,
    },
}

impl PortableDumpProvenance {
    pub(crate) fn same_load_state(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Loaded { .. }, Self::Loaded { .. })
                | (Self::NotLoaded, Self::NotLoaded)
                | (Self::Unavailable, Self::Unavailable)
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EditorKind {
    Neomacs,
    GnuEmacs,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EditorCapabilities {
    pub native_compilation: bool,
    pub tree_sitter: bool,
    pub dynamic_modules: bool,
    pub video_playback: bool,
    pub webview: bool,
    pub embedded_terminal: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArtifactKind {
    ScenarioResult,
    ScenarioFixture,
    SourceFixture,
    GeneratedImage,
    LspReplay,
    PackageStartup,
    TreeSitterGrammar,
    TerminalByteStream,
    Stdout,
    Stderr,
    FrontendLog,
    CompositorLog,
    InputProvenance,
    /// The fontconfig cache the run's sandbox started with
    /// (`harness::font_cache`).
    FontCacheSeed,
    PortableDumpStatus,
    NativeProfileData,
    NativeProfileReport,
    HardwareCounters,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactFile {
    pub kind: ArtifactKind,
    pub path: PathBuf,
}

/// Machine-readable record persisted for every attempted workload run.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunArtifact {
    pub schema_version: u32,
    pub run_id: String,
    pub scenario: ScenarioId,
    pub frontend: Frontend,
    pub editor: PathBuf,
    pub host: HostProvenance,
    pub iterations: u32,
    pub started_unix_ms: u128,
    pub total_elapsed_us: u128,
    /// Runtime pipeline identity for a native-video run. `None` for every
    /// other scenario and for failures before the pipeline reported itself.
    pub native_video_execution: Option<crate::NativeVideoExecutionIdentity>,
    pub verdict: RunVerdict,
    pub files: Vec<ArtifactFile>,
}

#[cfg(test)]
#[path = "artifact/tests/artifact_test.rs"]
mod tests;
