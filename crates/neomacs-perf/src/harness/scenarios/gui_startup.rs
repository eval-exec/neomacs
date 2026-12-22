//! GUI startup: from `exec` to the first presented frame, every phase on one
//! clock.
//!
//! The harness stamps the launch instant (wall-clock microseconds, the only
//! clock Lisp and the editor's own timeline share) immediately before it
//! spawns the editor. The fixture records `before-init-time`,
//! `after-init-time`, `window-setup-hook` and the return of the first
//! command-loop `(redisplay t)`. Neomacs also appends its renderer milestones
//! to `NEOMACS_STARTUP_TIMELINE` (see `neomacs_display_protocol::
//! startup_timeline`); the fixture waits until that file records the first
//! presentation and returns its text in the result.
//!
//! GNU Emacs has no renderer timeline: it draws synchronously inside
//! redisplay, so its first frame is its first forced redisplay. Neomacs
//! redisplay hands a frame to a render thread, so its first frame is the
//! presentation that thread records. Both are "handed to the platform"; the
//! compositor's own latency is outside both.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use neomacs_display_protocol::startup_timeline::{
    STARTUP_TIMELINE_ENV, StartupMilestone, StartupTimeline, UnixMicros,
};
use neomacs_melpa_test_support::MelpaSandbox;
use serde::{Deserialize, Serialize};

use crate::harness::{
    CorrectnessMismatch, EditorProvenance, HostProvenance, Measurement, MetricName,
    PreparedScenario, PreparedWorkload, RunRequest, SCENARIO_RESULT_SCHEMA_VERSION, ScenarioId,
    ScenarioOutcome, ScenarioStatus, collect_editor_provenance_with_environment,
    collect_host_provenance, deserialize_optional_error, mismatch, prepare_gui_runtime_directory,
    scenario_outcome, sha256_file,
};
use crate::{EditorKind, Frontend};

/// The launch instant the harness stamps just before `exec`.
pub(crate) const LAUNCH_ENV: &str = "NEOMACS_PERF_LAUNCH_UNIX_US";
const FIXTURE: &str = "gui-startup.el";
const TIMELINE_FILE: &str = "startup-timeline.jsonl";

/// Where the first frame's timestamp comes from, decided by the editor kind
/// before launch.
#[derive(Debug)]
pub(crate) enum StartupProbe {
    /// Neomacs: the render thread appends its milestones to this file.
    RendererTimeline(PathBuf),
    /// GNU Emacs: redisplay draws synchronously; the first forced redisplay
    /// is the first frame.
    SynchronousRedisplay,
}

impl StartupProbe {
    fn for_editor(kind: EditorKind, run_directory: &Path) -> Result<Self, String> {
        match kind {
            EditorKind::Neomacs => Ok(Self::RendererTimeline(run_directory.join(TIMELINE_FILE))),
            EditorKind::GnuEmacs => Ok(Self::SynchronousRedisplay),
            EditorKind::Unknown => Err(
                "gui-startup needs to know whether the editor is Neomacs or GNU Emacs to \
                 decide where its first frame is recorded"
                    .to_owned(),
            ),
        }
    }

    pub(in crate::harness) fn add_environment(&self, command: &mut Command) {
        match self {
            Self::RendererTimeline(path) => {
                command.env(STARTUP_TIMELINE_ENV, path);
            }
            Self::SynchronousRedisplay => {}
        }
    }

    /// Run immediately before each spawn: a retried launch must not append
    /// to the previous attempt's timeline, and the launch stamp is taken as
    /// late as the harness can take it.
    pub(in crate::harness) fn prepare_launch(&self, command: &mut Command) -> Result<(), String> {
        match self {
            Self::RendererTimeline(path) => match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "failed to clear startup timeline {}: {error}",
                        path.display()
                    ));
                }
            },
            Self::SynchronousRedisplay => {}
        }
        command.env(LAUNCH_ENV, UnixMicros::now().get().to_string());
        Ok(())
    }
}

pub(crate) fn prepare(
    workspace_root: &Path,
    request: &RunRequest,
    run_directory: &Path,
) -> Result<PreparedScenario, String> {
    let sandbox = MelpaSandbox::new(&format!("perf-{}", request.scenario))?;
    let editor = collect_editor_provenance_with_environment(
        request.editor(),
        &sandbox,
        request.benchmark_environment(),
    )?;
    let probe = StartupProbe::for_editor(editor.kind, run_directory)?;
    let fixture_source = workspace_root
        .join("crates/neomacs-perf/fixtures")
        .join(FIXTURE);
    if !fixture_source.is_file() {
        return Err(format!(
            "missing committed performance fixture {}",
            fixture_source.display()
        ));
    }
    let fixture = run_directory.join(FIXTURE);
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
    )]
    fs::copy(&fixture_source, &fixture).map_err(|error| {
        format!(
            "failed to copy performance fixture {} to {}: {error}",
            fixture_source.display(),
            fixture.display()
        )
    })?;

    let provenance = run_directory.join("input-provenance.json");
    let manifest = GuiStartupInputProvenance {
        editor,
        host: collect_host_provenance(request.machine_policy()),
        scenario: request.scenario,
        workload_fixture_sha256: sha256_file(&fixture_source)?,
        environment_policy: "closed-v1",
        passthrough_environment: request
            .benchmark_environment()
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.to_string_lossy().into_owned()))
            .collect(),
    };
    let manifest_json = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| format!("failed to serialize input provenance: {error}"))?;
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: writes the run's provenance sidecar; not a published artifact."
    )]
    fs::write(&provenance, manifest_json).map_err(|error| {
        format!(
            "failed to write input provenance {}: {error}",
            provenance.display()
        )
    })?;

    Ok(PreparedScenario {
        fixture,
        provenance,
        result: run_directory.join("scenario-result.json"),
        sentinel: run_directory.join("completed"),
        terminal_bytes: run_directory.join("terminal.ansi"),
        gui_app_log: run_directory.join("gui-app.log"),
        gui_weston_log: run_directory.join("weston.log"),
        gui_runtime_directory: prepare_gui_runtime_directory(workspace_root)?,
        sandbox,
        workload: PreparedWorkload::GuiStartup(probe),
    })
}

#[derive(Serialize)]
struct GuiStartupInputProvenance<'a> {
    editor: EditorProvenance,
    host: HostProvenance,
    scenario: ScenarioId,
    workload_fixture_sha256: String,
    environment_policy: &'a str,
    passthrough_environment: BTreeMap<String, String>,
}

/// A startup point the fixture stamps from Lisp, for either editor, in the
/// order startup.el reaches them.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumCount, strum::VariantArray)]
pub(crate) enum LispMilestone {
    BeforeInit,
    AfterInit,
    WindowSetup,
    FirstRedisplay,
}

impl LispMilestone {
    const fn metric(self) -> MetricName {
        match self {
            Self::BeforeInit => MetricName::LaunchToBeforeInit,
            Self::AfterInit => MetricName::LaunchToAfterInit,
            Self::WindowSetup => MetricName::LaunchToWindowSetup,
            Self::FirstRedisplay => MetricName::LaunchToFirstRedisplay,
        }
    }

    /// The invariant this milestone breaks when it precedes the one before it.
    const fn invariant(self) -> &'static str {
        match self {
            Self::BeforeInit => "before-init-after-launch",
            Self::AfterInit => "after-init-after-before-init",
            Self::WindowSetup => "window-setup-after-after-init",
            Self::FirstRedisplay => "first-redisplay-after-window-setup",
        }
    }

    const fn wire_field(self) -> &'static str {
        match self {
            Self::BeforeInit => "before_init_unix_us",
            Self::AfterInit => "after_init_unix_us",
            Self::WindowSetup => "window_setup_unix_us",
            Self::FirstRedisplay => "first_redisplay_unix_us",
        }
    }
}

/// One stamp per [`LispMilestone`], indexed by the enum: a stamp cannot be
/// missing or belong to two milestones.
#[derive(Debug)]
struct LispStamps([UnixMicros; <LispMilestone as strum::EnumCount>::COUNT]);

impl LispStamps {
    const fn get(&self, milestone: LispMilestone) -> UnixMicros {
        self.0[milestone as usize]
    }
}

/// The metric a renderer milestone reports, measured from launch.
const fn renderer_metric(milestone: StartupMilestone) -> MetricName {
    match milestone {
        StartupMilestone::ProcessEntered => MetricName::LaunchToProcessEntered,
        StartupMilestone::EvaluatorReady => MetricName::LaunchToEvaluatorReady,
        StartupMilestone::NativeWindowCreated => MetricName::LaunchToNativeWindow,
        StartupMilestone::GpuAdaptersEnumerated => MetricName::LaunchToGpuAdapters,
        StartupMilestone::GpuDeviceReady => MetricName::LaunchToGpuDevice,
        StartupMilestone::RendererReady => MetricName::LaunchToRendererReady,
        StartupMilestone::FirstFramePresented => MetricName::LaunchToFirstFrame,
    }
}

/// Where a completed run's first frame was observed (see the module docs).
#[derive(Debug)]
enum FirstFrameSource {
    /// GNU Emacs: the first forced redisplay drew it.
    SynchronousRedisplay,
    /// Neomacs: the render thread's own timeline.
    Renderer(StartupTimeline),
}

/// Every stamp of a run whose fixture completed.
#[derive(Debug)]
struct StartupPhases {
    launch: UnixMicros,
    lisp: LispStamps,
    first_frame: FirstFrameSource,
}

impl StartupPhases {
    /// Microseconds from launch to `at`; `None` for a stamp before launch,
    /// which validation reports and measurement never turns into a sample.
    const fn since_launch(&self, at: UnixMicros) -> Option<u64> {
        at.micros_since(self.launch)
    }
}

#[derive(Debug)]
enum StartupRun {
    Completed(StartupPhases),
    Failed(String),
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "GuiStartupResultWire")]
pub(crate) struct GuiStartupResult {
    schema_version: u32,
    scenario: ScenarioId,
    iterations: u32,
    run: StartupRun,
}

/// The fixture writes `null` for a stamp it never reached; a completed run
/// must carry every one, a failed run may carry none.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuiStartupResultWire {
    schema_version: u32,
    scenario: ScenarioId,
    status: ScenarioStatus,
    iterations: u32,
    launch_unix_us: Option<UnixMicros>,
    before_init_unix_us: Option<UnixMicros>,
    after_init_unix_us: Option<UnixMicros>,
    window_setup_unix_us: Option<UnixMicros>,
    first_redisplay_unix_us: Option<UnixMicros>,
    renderer_timeline: Option<String>,
    #[serde(deserialize_with = "deserialize_optional_error", rename = "error")]
    error: Option<String>,
}

impl GuiStartupResultWire {
    const fn lisp_stamp(&self, milestone: LispMilestone) -> Option<UnixMicros> {
        match milestone {
            LispMilestone::BeforeInit => self.before_init_unix_us,
            LispMilestone::AfterInit => self.after_init_unix_us,
            LispMilestone::WindowSetup => self.window_setup_unix_us,
            LispMilestone::FirstRedisplay => self.first_redisplay_unix_us,
        }
    }

    fn phases(&self) -> Result<StartupPhases, String> {
        let required = |field: &str, stamp: Option<UnixMicros>| {
            stamp.ok_or_else(|| format!("a completed gui-startup run must report {field}"))
        };
        let launch = required("launch_unix_us", self.launch_unix_us)?;
        let mut lisp = [launch; <LispMilestone as strum::EnumCount>::COUNT];
        for &milestone in <LispMilestone as strum::VariantArray>::VARIANTS {
            lisp[milestone as usize] =
                required(milestone.wire_field(), self.lisp_stamp(milestone))?;
        }
        let first_frame = match self.renderer_timeline.as_deref() {
            None => FirstFrameSource::SynchronousRedisplay,
            Some(text) => FirstFrameSource::Renderer(
                StartupTimeline::parse(text).map_err(|error| error.to_string())?,
            ),
        };
        Ok(StartupPhases {
            launch,
            lisp: LispStamps(lisp),
            first_frame,
        })
    }
}

impl TryFrom<GuiStartupResultWire> for GuiStartupResult {
    type Error = String;

    fn try_from(mut wire: GuiStartupResultWire) -> Result<Self, Self::Error> {
        let run = match scenario_outcome(wire.status, wire.error.take())? {
            ScenarioOutcome::Ok => StartupRun::Completed(wire.phases()?),
            ScenarioOutcome::Error(message) => StartupRun::Failed(message),
        };
        Ok(Self {
            schema_version: wire.schema_version,
            scenario: wire.scenario,
            iterations: wire.iterations,
            run,
        })
    }
}

impl GuiStartupResult {
    /// Launch to the first forced redisplay, for the harness's test-only
    /// elapsed-time helper.
    #[cfg(test)]
    pub(crate) const fn elapsed_us(&self) -> u64 {
        let StartupRun::Completed(phases) = &self.run else {
            return 0;
        };
        match phases.since_launch(phases.lisp.get(LispMilestone::FirstRedisplay)) {
            Some(micros) => micros,
            None => 0,
        }
    }
}

pub(crate) fn validate(
    request: &RunRequest,
    result: &GuiStartupResult,
) -> Vec<CorrectnessMismatch> {
    let mut mismatches = Vec::new();
    mismatch(
        &mut mismatches,
        "scenario-result-schema",
        SCENARIO_RESULT_SCHEMA_VERSION,
        result.schema_version,
    );
    mismatch(
        &mut mismatches,
        "scenario-id",
        request.scenario.workload_str(),
        result.scenario.as_str(),
    );
    if !matches!(request.frontend(), Frontend::Gui { .. }) {
        mismatches.push(CorrectnessMismatch {
            invariant: "frontend".to_string(),
            expected: "gui".to_string(),
            actual: request.frontend().as_str().to_string(),
        });
    }
    // One process starts once: repeated samples come from `--samples`.
    mismatch(&mut mismatches, "iterations", 1, request.iterations.get());
    mismatch(&mut mismatches, "iterations", 1, result.iterations);
    match &result.run {
        StartupRun::Failed(message) => mismatches.push(CorrectnessMismatch {
            invariant: "scenario-outcome".to_string(),
            expected: ScenarioOutcome::Ok.to_string(),
            actual: ScenarioOutcome::Error(message.clone()).to_string(),
        }),
        StartupRun::Completed(phases) => validate_phases(phases, &mut mismatches),
    }
    mismatches
}

fn validate_phases(phases: &StartupPhases, mismatches: &mut Vec<CorrectnessMismatch>) {
    let mut previous = phases.launch;
    for &milestone in <LispMilestone as strum::VariantArray>::VARIANTS {
        let at = phases.lisp.get(milestone);
        if at < previous {
            mismatches.push(CorrectnessMismatch {
                invariant: milestone.invariant().to_string(),
                expected: format!(">= {}", previous.get()),
                actual: at.get().to_string(),
            });
        }
        previous = at;
    }
    let timeline = match &phases.first_frame {
        FirstFrameSource::SynchronousRedisplay => return,
        FirstFrameSource::Renderer(timeline) => timeline,
    };
    let missing: Vec<_> = timeline.missing().map(StartupMilestone::as_str).collect();
    if !missing.is_empty() {
        mismatches.push(CorrectnessMismatch {
            invariant: "renderer-timeline-complete".to_string(),
            expected: "every startup milestone".to_string(),
            actual: format!("missing {}", missing.join(", ")),
        });
    }
    for (required, milestone) in timeline.causality_violations() {
        mismatches.push(CorrectnessMismatch {
            invariant: "renderer-timeline-causal".to_string(),
            expected: format!("{required} before {milestone}"),
            actual: format!("{milestone} first"),
        });
    }
    // Every renderer milestone is causally after ProcessEntered, so this one
    // check places the whole renderer timeline after launch.
    if let Some(entered) = timeline.get(StartupMilestone::ProcessEntered)
        && entered < phases.launch
    {
        mismatches.push(CorrectnessMismatch {
            invariant: "process-entered-after-launch".to_string(),
            expected: format!(">= {}", phases.launch.get()),
            actual: entered.get().to_string(),
        });
    }
}

pub(crate) fn measurements(result: &GuiStartupResult, wall_elapsed_us: u128) -> Vec<Measurement> {
    let mut measurements = vec![Measurement {
        name: MetricName::ProcessWallTime,
        value: wall_elapsed_us as f64,
        unit: MetricName::ProcessWallTime.canonical_unit(),
    }];
    let phases = match &result.run {
        StartupRun::Completed(phases) => phases,
        StartupRun::Failed(_) => return measurements,
    };
    let mut push = |name: MetricName, at: UnixMicros| {
        if let Some(micros) = phases.since_launch(at) {
            measurements.push(Measurement {
                name,
                value: micros as f64,
                unit: name.canonical_unit(),
            });
        }
    };
    for &milestone in <LispMilestone as strum::VariantArray>::VARIANTS {
        push(milestone.metric(), phases.lisp.get(milestone));
    }
    match &phases.first_frame {
        FirstFrameSource::SynchronousRedisplay => push(
            MetricName::LaunchToFirstFrame,
            phases.lisp.get(LispMilestone::FirstRedisplay),
        ),
        FirstFrameSource::Renderer(timeline) => {
            for &milestone in <StartupMilestone as strum::VariantArray>::VARIANTS {
                if let Some(at) = timeline.get(milestone) {
                    push(renderer_metric(milestone), at);
                }
            }
        }
    }
    measurements
}

#[cfg(test)]
#[path = "gui_startup/tests/gui_startup_test.rs"]
mod tests;
