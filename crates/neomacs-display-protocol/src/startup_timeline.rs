//! Opt-in GUI startup timeline: one timestamped record per milestone.
//!
//! `NEOMACS_STARTUP_TIMELINE=<path>` enables it. Each [`StartupMilestone`] is
//! recorded at most once per process, appended to the file as one JSON line
//! the moment it happens, so a timeline survives a process that is killed
//! right after its first frame. Disabled, [`record`] is one `OnceLock` read.
//!
//! The clock is wall-clock microseconds since the Unix epoch. That is the only
//! clock Lisp exposes (`before-init-time`, `float-time`) and the one a
//! launching harness can stamp before `exec`, so Rust milestones, Lisp
//! milestones and the launch instant land on one axis. A startup is about a
//! second long; a wall-clock step inside it would show up as a negative
//! interval, which the parser's consumers reject rather than report.

use serde::{Deserialize, Serialize};
use std::{
    fmt,
    io::Write,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};
use strum::{EnumCount, IntoStaticStr, VariantArray};

/// Names the file the timeline is appended to.
pub const STARTUP_TIMELINE_ENV: &str = "NEOMACS_STARTUP_TIMELINE";

/// A point on the path from `exec` to the first presented frame, in the
/// order a healthy GUI startup reaches them.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    EnumCount,
    IntoStaticStr,
    VariantArray,
    Serialize,
    Deserialize,
)]
#[strum(serialize_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
pub enum StartupMilestone {
    /// `main` is running; everything before is loader and runtime start.
    ProcessEntered,
    /// The GUI evaluator context exists (dump loaded, Lisp not yet started).
    EvaluatorReady,
    /// The primary native window exists.
    NativeWindowCreated,
    /// The first GPU instance has enumerated its adapters (hardware or not).
    GpuAdaptersEnumerated,
    /// The render thread holds the renderer's device and queue. A device
    /// requested before the window counts once the window's adapter
    /// selection adopts it, not when its worker finished.
    GpuDeviceReady,
    /// The surface is configured and the renderer can draw.
    RendererReady,
    /// The first evaluator frame was handed to the platform for presentation.
    FirstFramePresented,
}

impl StartupMilestone {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    const fn index(self) -> usize {
        self as usize
    }

    /// Milestones that must already have happened when this one happens.
    ///
    /// This is causality, not the healthy order the variants are listed in:
    /// a device needs an adapter and a renderer needs a device and a window,
    /// but GPU bring-up is free to start before the window or the evaluator.
    pub const fn requires(self) -> &'static [Self] {
        match self {
            Self::ProcessEntered => &[],
            Self::EvaluatorReady | Self::NativeWindowCreated | Self::GpuAdaptersEnumerated => {
                &[Self::ProcessEntered]
            }
            Self::GpuDeviceReady => &[Self::GpuAdaptersEnumerated],
            Self::RendererReady => &[Self::NativeWindowCreated, Self::GpuDeviceReady],
            Self::FirstFramePresented => &[Self::RendererReady, Self::EvaluatorReady],
        }
    }
}

impl fmt::Display for StartupMilestone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wall-clock microseconds since the Unix epoch (see the module docs for why
/// this clock).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UnixMicros(u64);

impl UnixMicros {
    pub const fn new(micros: u64) -> Self {
        Self(micros)
    }

    /// The current wall-clock time. A clock before 1970 reads as the epoch.
    pub fn now() -> Self {
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self(u64::try_from(since_epoch.as_micros()).unwrap_or(u64::MAX))
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    /// Microseconds from `earlier` to `self`, or `None` when `self` is earlier.
    pub const fn micros_since(self, earlier: Self) -> Option<u64> {
        self.0.checked_sub(earlier.0)
    }
}

/// One line of the timeline file.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupTimelineRecord {
    pub milestone: StartupMilestone,
    pub unix_us: UnixMicros,
}

/// A parsed timeline: at most one timestamp per milestone.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StartupTimeline {
    at: [Option<UnixMicros>; StartupMilestone::COUNT],
}

impl StartupTimeline {
    pub fn get(&self, milestone: StartupMilestone) -> Option<UnixMicros> {
        self.at[milestone.index()]
    }

    /// Milestones absent from this timeline, in startup order.
    pub fn missing(&self) -> impl Iterator<Item = StartupMilestone> + '_ {
        StartupMilestone::VARIANTS
            .iter()
            .copied()
            .filter(|milestone| self.get(*milestone).is_none())
    }

    /// Pairs `(required, milestone)` where both were recorded but `milestone`
    /// is stamped before a milestone it [requires](StartupMilestone::requires).
    /// Either the clock stepped or the recording site is not where the
    /// milestone happens; the timeline cannot be trusted in both cases.
    pub fn causality_violations(
        &self,
    ) -> impl Iterator<Item = (StartupMilestone, StartupMilestone)> + '_ {
        StartupMilestone::VARIANTS
            .iter()
            .flat_map(move |&milestone| {
                milestone
                    .requires()
                    .iter()
                    .filter(move |&&required| {
                        matches!(
                            (self.get(required), self.get(milestone)),
                            (Some(before), Some(after)) if after < before
                        )
                    })
                    .map(move |&required| (required, milestone))
            })
    }

    /// Parse the JSON-lines file a process wrote. Blank lines are ignored; a
    /// malformed line or a milestone recorded twice is an error, because
    /// either means the file is not one process's timeline.
    pub fn parse(jsonl: &str) -> Result<Self, StartupTimelineError> {
        let mut timeline = Self::default();
        for (index, line) in jsonl.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let record: StartupTimelineRecord =
                serde_json::from_str(line).map_err(|error| StartupTimelineError::Malformed {
                    line: index + 1,
                    message: error.to_string(),
                })?;
            let slot = &mut timeline.at[record.milestone.index()];
            if slot.is_some() {
                return Err(StartupTimelineError::Duplicate(record.milestone));
            }
            *slot = Some(record.unix_us);
        }
        Ok(timeline)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StartupTimelineError {
    Malformed { line: usize, message: String },
    Duplicate(StartupMilestone),
}

impl fmt::Display for StartupTimelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { line, message } => {
                write!(f, "startup timeline line {line} is malformed: {message}")
            }
            Self::Duplicate(milestone) => {
                write!(f, "startup timeline records `{milestone}` twice")
            }
        }
    }
}

impl std::error::Error for StartupTimelineError {}

/// Appends each milestone once to one file.
struct Recorder {
    path: PathBuf,
    recorded: [OnceLock<UnixMicros>; StartupMilestone::COUNT],
    /// Serializes appends so two threads' lines never interleave.
    append: Mutex<()>,
}

impl Recorder {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            recorded: std::array::from_fn(|_| OnceLock::new()),
            append: Mutex::new(()),
        }
    }

    fn record(&self, milestone: StartupMilestone, at: UnixMicros) {
        if self.recorded[milestone.index()].set(at).is_err() {
            return;
        }
        let line = match serde_json::to_string(&StartupTimelineRecord {
            milestone,
            unix_us: at,
        }) {
            Ok(line) => line,
            Err(error) => {
                tracing::warn!(%error, %milestone, "cannot encode startup timeline record");
                return;
            }
        };
        let _serialized = self
            .append
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[expect(
            clippy::disallowed_methods,
            reason = "Diagnostic startup timeline the measuring harness owns; not published content."
        )]
        let opened = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path);
        match opened {
            Ok(mut file) => {
                if let Err(error) = writeln!(file, "{line}") {
                    tracing::warn!(%error, %milestone, "cannot append startup timeline record");
                }
            }
            Err(error) => tracing::warn!(%error, %milestone, "cannot open startup timeline"),
        }
    }
}

static RECORDER: OnceLock<Option<Recorder>> = OnceLock::new();

fn recorder() -> Option<&'static Recorder> {
    RECORDER
        .get_or_init(|| {
            std::env::var_os(STARTUP_TIMELINE_ENV)
                .filter(|path| !path.is_empty())
                .map(|path| Recorder::new(path.into()))
        })
        .as_ref()
}

/// Record `milestone` now, if the timeline is enabled and this is the first
/// time this process reaches it.
pub fn record(milestone: StartupMilestone) {
    if let Some(recorder) = recorder() {
        recorder.record(milestone, UnixMicros::now());
    }
}

#[cfg(test)]
#[path = "tests/startup_timeline_test.rs"]
mod tests;
