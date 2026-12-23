use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use strum::{Display, EnumCount, EnumIter, IntoEnumIterator, IntoStaticStr, VariantArray};

use crate::MetricName;

mod target;
pub(crate) use target::*;

/// A semantic count that must agree exactly between editors before their
/// timings may be compared.
///
/// This is deliberately a closed enum rather than an arbitrary `MetricName`:
/// duration metrics cannot accidentally be declared correctness invariants.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum CrossEditorParityMetric {
    CompletionCandidateCount,
}

impl CrossEditorParityMetric {
    pub const fn metric_name(self) -> MetricName {
        match self {
            Self::CompletionCandidateCount => MetricName::CompletionCandidateCount,
        }
    }
}

/// Stable identity of a committed performance workload.
///
/// A closed enum prevents a typo from selecting a different fixture or
/// silently creating a new time series.
///
/// The name is stated **once**, by `strum`'s `serialize_all` plus the explicit
/// `serialize` on the rows whose spelling kebab-case cannot derive (the `8K`
/// family and the `64`/`256` pair, which carry a digit boundary).  Display,
/// `IntoStaticStr`, `EnumIter` and `EnumCount` are all generated from that same
/// attribute set, so a name cannot drift between the enum, the CLI parser and
/// the time-series key — and `catalog_test` asserts the serde spelling agrees
/// with it, since serde's `rename` is the one list that is still separate.
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Display,
    EnumCount,
    EnumIter,
    Eq,
    IntoStaticStr,
    Ord,
    PartialEq,
    PartialOrd,
    Serialize,
    VariantArray,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum ScenarioId {
    RustLspTyping,
    RustLspTypingHeavy,
    MxTabCompletion,
    /// The same `M-x TAB` lifecycle as `mx-tab-completion`, but the fixture
    /// first runs an UNTIMED warm-up pass and only then opens the timing
    /// window. `mx-tab-completion` measures cold start + warm-up (a real
    /// first-completion user experience); this row measures the STEADY-STATE
    /// per-completion cost that warm-up otherwise buries: at the cold row's
    /// default 5 calls, run-to-run medians on one machine moved 12.7k-16.9k
    /// microseconds per completion while the steady row reproduced within a
    /// few percent. The two rows are complementary, never substitutes.
    MxTabCompletionSteady,
    BytecodeCallLoop,
    /// Rare-call tier-entry diagnostics, excluded from the whole-editor suite.
    LexicalLoop,
    DynamicBindingLoop,
    DynamicVariableReadLoop,
    DynamicRebindingLoop,
    DynamicAliasReadLoop,
    BufferLocalReadLoop,
    /// First call of fresh functions, including heat-up and OSR compilation.
    FirstHotLoop,
    /// Short first-call controls for native compilation cost.
    #[serde(rename = "first-hot-loop-8k")]
    #[strum(serialize = "first-hot-loop-8k")]
    FirstHotLoop8K,
    #[serde(rename = "first-hot-loop-16k")]
    #[strum(serialize = "first-hot-loop-16k")]
    FirstHotLoop16K,
    #[serde(rename = "first-hot-loop-32k")]
    #[strum(serialize = "first-hot-loop-32k")]
    FirstHotLoop32K,
    /// First calls with many conditional blocks, to expose compilation scaling.
    #[serde(rename = "first-branch-loop-64")]
    #[strum(serialize = "first-branch-loop-64")]
    FirstBranchLoop64,
    #[serde(rename = "first-branch-loop-256")]
    #[strum(serialize = "first-branch-loop-256")]
    FirstBranchLoop256,
    /// Warmed builtin calls from bytecode; excluded from the whole-editor score.
    BuiltinCallPoint,
    BuiltinCallStringBytes,
    BuiltinCallStringLessp,
    BuiltinCallGetTextProperty,
    BuiltinCallGetTextPropertyHit,
    BuiltinCallMultibyteStringP,
    BuiltinCallCharOrStringP,
    BuiltinCallMaxChar,
    BuiltinCallLookupKey,
    BuiltinCallOverlayStart,
    BuiltinCallCharTableRange,
    BuiltinCallBoolVectorCountPopulation,
    BuiltinCallBufferLiveP,
    BuiltinCallFaceAttributeRelativeP,
    /// Individual warmed searches, excluded from the whole-editor score.
    SearchLiteralForward,
    SearchLiteralBackward,
    SearchRegexpForward,
    SearchRegexpBackward,
    SearchPosixForward,
    SearchPosixBackward,
    /// Regexp work over a whole buffer: many patterns, long scans and a gap in
    /// the text, where the rows above time one search of a seven-character
    /// buffer. Excluded from the whole-editor score; gated via
    /// `SuiteId::RegexBufferGuard`.
    RegexBufferForward,
    RegexBufferForwardCasefold,
    RegexBufferNumbers,
    RegexBufferBackward,
    RegexBufferLookingAt,

    EditingSimulation,
    Startup,
    SustainedEditing,
    GuiInputLatency,
    OrgEditing,
    /// `org-editing` over a document carrying what a real Org file carries.
    ///
    /// The plain row builds headings, property drawers and tables and nothing
    /// else, so the `font-lock-ensure` it runs over the whole buffer every
    /// iteration never reaches Org's expensive matchers. Against the Org
    /// manual it has 0 links, 0 emphasis markers, 0 `#+` lines and 0 list
    /// items per 100 lines where the manual has 2.3, 19.3, 15.5 and 6.1.
    /// Same operation, same heading count, realistic surroundings.
    OrgEditingHeavy,
    MagitStatus,
    OrgJournalOpen,
    LargeFileEditing,
    Indentation,
    RegexSearch,
    /// Focused search-view diagnostics; excluded from the whole-editor suite.
    BoundedSearchEditSmall,
    BoundedSearchEditLarge,
    BoundedSearchEditOnly,
    BoundedSearchNoEdit,

    SustainedNativeVideo,
    /// `magit-status` with the package loaded as byte-code, which is what a
    /// user's session does.  The plain row forces `load-suffixes '(".el")`,
    /// inherited from the MELPA parity tests, and so measures loading and
    /// tree-walking source instead.
    MagitStatusCompiled,
    /// `org-journal-open` with the package loaded as byte-code, for the same
    /// reason.
    OrgJournalOpenCompiled,
    /// GUI held-key typing in a revision-pinned org-journal buffer with
    /// per-line git-gutter overlays (unchanged signs enabled) and the Org
    /// fontification, indentation, line-number and visual-line modes active.
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS`: it is an opt-in
    /// diagnostic row for overlay/property-query typing latency, not part of
    /// the calibrated board.
    OrgJournalTyping,
    /// GUI scaled-image preview over generated multi-megapixel PNG/JPEG files.
    ///
    /// Models `dired-preview-mode` / `image-mode`: each operation clears the
    /// image cache, loads one image constrained by the selected window's
    /// `:max-width`/`:max-height`, waits for the decoder to resolve the scaled
    /// extent, and records wall and process CPU time (decoder and renderer
    /// threads included). The 8K and 4K files take the streamed row-wise
    /// decode and fixed-point `RasterTarget` scale; the 1080p files take the
    /// whole-image resize path. Images are synthesized by `neomacs-infra`
    /// during preparation — no binary image fixtures are checked into git.
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS` until it has a measured
    /// baseline; an unmeasured row would move the board's geometric mean.
    ImagePreview,
    /// GUI startup from `exec` to the first presented frame, with every
    /// phase on one clock.
    ///
    /// `startup` runs `--batch`, so it never opens a window and never touches
    /// the renderer; this row is the path a user waits on. The harness stamps
    /// the launch instant, the fixture records `before-init-time`,
    /// `after-init-time`, `window-setup-hook` and the first command-loop
    /// `(redisplay t)`, and Neomacs adds its renderer milestones (native
    /// window, GPU adapters, device, renderer, first presentation) through
    /// `NEOMACS_STARTUP_TIMELINE`. GNU Emacs draws synchronously, so its
    /// first frame is its first forced redisplay.
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS` until it has a measured
    /// baseline; an unmeasured row would move the board's geometric mean.
    GuiStartup,
    /// GNU ELPA's own Elisp benchmark suite, pinned.
    ///
    /// Every other fixture here was written in this repository, and auditing
    /// them found that each either flattered this engine or hid a defect. A
    /// third-party suite cannot be shaped to our strengths.
    ///
    /// NOT an editor benchmark -- twelve of its eighteen members are
    /// arithmetic and list compute -- and deliberately absent from
    /// `STANDARD_SCENARIOS` so it can never enter the board's geometric mean.
    ElispBenchmarks,
    /// Reading a subprocess's output: spawn, read, decode, insert.
    ///
    /// Every compilation, grep and language-server session pays this path and
    /// no other row touches it. It uses `call-process` so the row is
    /// deterministic; that reaches the same decoder as the async filters
    /// (`decode_process_run_in_context`) but does NOT cover filter dispatch or
    /// partial-run carryover (covered by `ProcessOutputCarryover`).
    ProcessOutput,
    /// Opening a file: decode plus buffer insert, then fontification, timed
    /// apart.
    ///
    /// `insert-file-contents` is on the path of every file a session opens and
    /// NO other row times it -- `large-file-editing` loads its buffer before
    /// the sampling window opens. A 2.0-2.3x deficit against GNU lived there
    /// unseen until it was found by profiling outside the board (`0249de3cd`).
    /// Fontification is the other half of a real open and is large enough to
    /// bury the first, so the row reports both phases.
    FileOpen,
    /// `magit-status` over a repository with real history and a populated
    /// working tree.
    ///
    /// The other Magit rows run a repository of one file, one commit and one
    /// modified line -- the smallest status Magit can render, with no staged
    /// changes, no untracked files, no stashes and no second commit in the
    /// log. Magit's cost is parsing `git diff` output into sections and
    /// propertizing them, and that repository hands it one line to parse.
    ///
    /// This row loads byte-code, like `magit-status-compiled` and unlike
    /// `magit-status`, so comparing it against `magit-status-compiled`
    /// isolates the REPOSITORY as the only variable between them.
    MagitStatusHeavy,
    /// The log-wash path, which `magit-status` does not cover: start
    /// `magit-log-all` at `-n1024` and perform five
    /// `magit-log-double-commit-limit` refreshes to `-n32768` over a
    /// deterministic 32,768-commit history.
    ///
    /// The batch frontend isolates Magit's per-commit wash
    /// (`magit-wash-sequence`); the GUI frontend adds the redisplay of the
    /// growing log, which is the user-visible path. It is deliberately heavy
    /// and opt-in, not part of the standard suite.
    MagitLogDoubling,
    /// One `jsonrpc` round trip per operation at the size a language server
    /// actually sends: serialize a request, then parse a
    /// `textDocument/publishDiagnostics` reply.
    ///
    /// This is eglot's per-keystroke path. It is a separate row from
    /// `rust-lsp-typing`, which edits a buffer with diagnostics already
    /// applied and whose JSON fixture is 1.2 KB -- small enough that both
    /// engines measure identically, which is exactly why a 3.3x-8.3x
    /// serializer gap (issue #173) survived unseen in the suite. Payload
    /// size is the variable this row exists to hold at a realistic value.
    LspJsonRpc,
    /// Page up/down (`scroll-up`/`scroll-down`) over a deterministic
    /// face-rich buffer, with two separately timed phases: a COLD pass that
    /// displays every line for the first time (paying JIT, layout, and face
    /// realisation warm-up) and WARM passes over already-laid-out rows.
    /// Scrolling is the one editing gesture where the window start moves,
    /// and no other row times it; the phase split keeps the warm-up cost
    /// this row necessarily pays from contaminating the steady-state
    /// number. One operation is one scroll command.
    Scrolling,
    /// Page up/down (`scroll-up-command`/`scroll-down-command`) over a
    /// deterministic 2,400-line truncated buffer with 30-column right-margin
    /// `before-string` overlays, `hl-line-mode`, and dense alternating-face
    /// graph-lane prefixes pinning the Issue #702 long-line band (mean 179.3
    /// chars, 55.0% > 200 columns, max 319) on a 200x50 TUI.
    ///
    /// Baseline on `8471a2c0d1` (pre-77e, dedicated idle treeroot, GNU 31.1
    /// oracle `a360712c9d`): Magit `C-v 65536` measured 15.563 ms/key vs GNU
    /// 5.152 ms/key (3.02x; `overlay_live_records` = 961,030 over 200 frames),
    /// while `C-n 65536` in the same 71,459-overlay buffer stayed flat at
    /// 1.38x GNU. See `docs/performance/2026-11-26-issue-702-long-line-scroll-attribution.md`.
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS` so it does not shift the
    /// standard board's geometric mean; gated via `SuiteId::ScrollingLongLinesGuard`
    /// on retired user-space instructions (+2.0% budget, `CounterScope::EditLoop`).
    ScrollingLongLines,
    /// Issue #702 long-line truncated scrolling with live byte-compiled
    /// `jit-lock` fontification over 10,000 lines and 10,000 right-margin
    /// `before-string` overlays on a 200x50 TUI.
    ///
    /// Complements `ScrollingLongLines` (pre-propertized `fundamental-mode`)
    /// by exercising `put-text-property` bursts under dense overlays
    /// (`signal_after_change_with_reported_chars`, `IntervalTree`,
    /// `RowsFontificationDemand`, and `LineOverlayWindow` boundary scans).
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS` so it does not shift the
    /// standard board's geometric mean; gated via
    /// `SuiteId::ScrollingLongLinesJitlockGuard` on retired user-space
    /// instructions (+2.0% budget, `CounterScope::EditLoop`).
    ScrollingLongLinesJitlock,
    /// Font-locked CJK buffer on a GUI frame, then one pulse of face writes.
    ///
    /// Each step writes `pulse-highlight-face`'s background and calls
    /// `redisplay`, so layout sees the face change. `lisp/pulse.el` does
    /// those writes from a timer (`pulse-iterations`, default 10). The
    /// fixture shows sixty distinct CJK characters and rejects a run whose
    /// window does not display that line. This row has not been timed.
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS`. It has no measured
    /// baseline, and an unmeasured row would move the board's geometric mean.
    CjkFontLockPulse,
    /// GUI position/viewport queries (`pos-visible-in-window-p` / `posn-at-point`)
    /// during copy-mode point motion over a 1,500-line face-propertized buffer
    /// with a dynamic `:eval` mode-line, preserved non-zero `vscroll`, and an
    /// `after-string` overlay at EOB (e.g. `ghostel-copy-mode`).
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS` until it has a measured
    /// baseline so it does not move the board's geometric mean.
    CopyModePositionQueries,
    /// GUI pixel-scroll (`set-window-vscroll` + `set-window-start` + `redisplay`)
    /// over a 1,500-line face-propertized buffer with a dynamic `:eval`
    /// mode-line and EOB `after-string` overlay.
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS` until it has a measured
    /// baseline so it does not move the board's geometric mean.
    PixelScrollVscroll,
    /// Asynchronous subprocess output through a Lisp filter with deterministic
    /// partial-run carryover across every chunk boundary.
    ///
    /// `ProcessOutput` uses `call-process` (single `SourceBlock::Last` read)
    /// and therefore never exercises async `:filter` dispatch, sticky EOL
    /// resolution across reads, or `coding->carryover`. This row streams 64
    /// `<= PIPE_BUF` (4096 B) chunks in lockstep through an async pipe `cat`
    /// process, splitting 2-/3-/4-byte UTF-8 sequences and trailing-CR DOS
    /// newlines across all 63 chunk boundaries, and rejects any run whose
    /// filter-call count, carryover-boundary count, `last-coding-system-used`,
    /// or decoded checksum drifts.
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS` until it has a measured
    /// baseline so it does not move the board's geometric mean.
    ProcessOutputCarryover,
    /// Ordinary Green threads, report-only and absent from STANDARD_SCENARIOS.
    GreenThreadYieldPingPong,
    /// The same per-worker turn count, using one mutex and condition variable.
    GreenThreadMutexHandoffPingPong,
    /// Repeated `get-file-buffer` over 800 visiting buffers.
    ///
    /// Each lookup currently walks every live buffer and canonicalizes that
    /// buffer's file name. Deliberately absent from `STANDARD_SCENARIOS`.
    GetFileBufferManyBuffers,
    /// Repeated buffer `find-composition` on a displayed 3,200-byte ASCII line
    /// with `auto-composition-mode` enabled.
    ///
    /// Deliberately absent from `STANDARD_SCENARIOS`.
    FindCompositionLongAsciiLine,
    /// Repeated string `find-composition` of one combining sequence.
    ///
    /// The row records GC deltas and how often the returned gstring is `eq` to
    /// the previous result. Deliberately absent from `STANDARD_SCENARIOS`.
    FindCompositionCombiningRepeat,

    /// The `scale-*` rows: ordinary editing primitives at extreme input sizes,
    /// ported from the batch workloads Romacs published in its
    /// `doc/benchmarks.md` (December 2026).  Like `ElispBenchmarks`, this
    /// repository did not design them, and they sit exactly where that
    /// comparison found Neomacs slowest while no row here could see it.
    ///
    /// All are deliberately absent from `STANDARD_SCENARIOS`: they have no
    /// calibrated baseline, and their pathological inputs predict nothing
    /// about a typical session's geometric mean.  Every answer is checked in
    /// the fixture and its SHA-256 reported, so two editors' runs can be
    /// compared for agreement as well as speed.
    ///
    /// `next-line` 48 times over two 250,000-line `invisible` folds whose
    /// lines alternate bold and italic faces.
    ScaleFoldMotion,
    /// The same fold without faces: separates fold motion from face churn.
    ScaleFoldMotionPlain,
    /// The styled fold with `previous-line`.  Not on the Romacs page; added
    /// because its on-screen fold measured a 33x down/up asymmetry here.
    ScaleFoldMotionBackward,
    /// 64 `forward-button`/`backward-button` jumps across a 100,000-line log
    /// whose every line carries its own direct-`face` overlay.
    ScaleOverlayButtons,
    /// The same jumps over 10,000 overlays that set `category` instead.
    ScaleOverlayButtonsCategory,
    /// 256 `next-single-char-property-change` queries for `invisible` under
    /// 10,000 overlapping bold overlays.
    ScaleOverlayPropertyChange,
    /// 16 `next-single-char-property-change` queries for `face` over the same
    /// buffer. Every overlay carries `face`, so the scan cannot be skipped.
    ScaleOverlayPropertyChangeFace,
    /// `eglot-range-region` on ten UTF-16 ranges near the end of a
    /// 10,007,192-character line in a 19,108,949-character ASCII buffer.
    ScaleEglotRangeRegion,
    /// `eglot--imenu-DocumentSymbol` over the same ten symbols.
    ScaleEglotImenu,
    /// Three summary edits, each followed by `org-element-at-point` deep in
    /// 180,000 heading-less paragraphs.
    ScaleOrgElementNotes,
    /// Three comment insertions in `etc/ORG-NEWS`, each followed by
    /// `org-up-heading-safe` to an Agenda section, with undo enabled.
    ScaleOrgNewsUpHeading,
    /// `org-up-heading-safe` and `org-end-of-subtree` from 200 starts in
    /// `etc/ORG-NEWS`, without edits.
    ScaleOrgNewsNavigation,
    /// `goto-char` and `current-column` at 64 bookmarks in four ASCII JSON
    /// Lines records of just under 16 MiB each.
    ScaleJsonLines,
    /// `dired-noselect` and a line count over 5,000 files.
    ScaleDired,
}

impl ScenarioId {
    /// The workload this scenario runs, which is not always its own name.
    ///
    /// The `-compiled` rows differ from the rows they mirror only in which of
    /// the package's files `load` prefers; they execute the same fixture
    /// branch. Fixtures dispatch on this name and end in an
    /// `(error "unknown editor workload")`, so a variant that reported its own
    /// id would fail the run rather than measure it.
    pub fn workload_str(self) -> &'static str {
        match self {
            Self::MagitStatusCompiled | Self::MagitStatusHeavy => Self::MagitStatus.as_str(),
            Self::OrgJournalOpenCompiled => Self::OrgJournalOpen.as_str(),
            other => other.as_str(),
        }
    }

    /// The scenario's stable name — the same string `Display`, `FromStr`, the
    /// CLI and serde all carry, generated from the enum's `strum`/`serde`
    /// attributes rather than restated here.
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownScenarioId(String);

impl fmt::Display for UnknownScenarioId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "unknown performance scenario `{}`", self.0)
    }
}

impl std::error::Error for UnknownScenarioId {}

impl FromStr for ScenarioId {
    type Err = UnknownScenarioId;

    /// A search over the generated iteration rather than a second table of
    /// strings: the spelling lives on the enum's `strum` attributes, and this
    /// cannot disagree with it.  A few dozen string comparisons, on a path
    /// taken a handful of times per process.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::iter()
            .find(|id| id.as_str() == value)
            .ok_or_else(|| UnknownScenarioId(value.to_string()))
    }
}

/// Display adapter selected for a workload run.
#[derive(Clone, Copy, Debug, Deserialize, Eq, IntoStaticStr, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum Frontend {
    Batch,
    Tui { rows: u16, columns: u16 },
    Gui { width: u32, height: u32 },
}

impl Frontend {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

/// Immutable definition of one committed performance workload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScenarioSpec {
    pub id: ScenarioId,
    pub description: &'static str,
    pub default_frontend: Frontend,
    pub default_iterations: NonZeroU32,
    pub primary_metric: MetricName,
    pub cross_editor_parity_metrics: &'static [CrossEditorParityMetric],
}

impl ScenarioId {
    /// Whether this scenario enforces the calibrated-cohort high-load local
    /// refusal gate (`loadavg_1m >= LOCAL_HIGH_LOAD_THRESHOLD` refuses unless
    /// `--allow-local` is passed, stamping `provenance = local-UNTRUSTED`).
    pub const fn enforces_cohort_load_gate(self) -> bool {
        matches!(
            self,
            Self::ScrollingLongLines | Self::ScrollingLongLinesJitlock
        )
    }
}

const TUI_DEFAULT: Frontend = Frontend::Tui {
    rows: 40,
    columns: 120,
};
const GUI_DEFAULT: Frontend = Frontend::Gui {
    width: 1200,
    height: 800,
};

const fn nz(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).expect("non-zero scenario default")
}

const fn spec(
    id: ScenarioId,
    description: &'static str,
    default_frontend: Frontend,
    default_iterations: u32,
    primary_metric: MetricName,
) -> ScenarioSpec {
    ScenarioSpec {
        id,
        description,
        default_frontend,
        default_iterations: nz(default_iterations),
        primary_metric,
        cross_editor_parity_metrics: &[],
    }
}

/// Return the definition for a typed scenario identity.
///
/// `ScenarioId` is closed, so absence is not a representable state. Keeping
/// this match exhaustive makes adding an enum variant fail to compile until
/// its workload definition is also registered — with no separate index table
/// that can drift or collide on rebase.
pub const fn scenario(id: ScenarioId) -> &'static ScenarioSpec {
    match id {
        ScenarioId::RustLspTyping => {
            &const {
                spec(
                    ScenarioId::RustLspTyping,
                    "Rust Tree-sitter typing with revision-pinned LSP Mode and deterministic diagnostic replay",
                    TUI_DEFAULT,
                    100,
                    MetricName::PerEditCpuTime,
                )
            }
        }
        ScenarioId::RustLspTypingHeavy => {
            &const {
                spec(
                    ScenarioId::RustLspTypingHeavy,
                    "Rust Tree-sitter typing with a whole-file diagnostic set, the overlay load a real language-server session carries",
                    TUI_DEFAULT,
                    100,
                    MetricName::PerEditCpuTime,
                )
            }
        }
        ScenarioId::MxTabCompletion => {
            &const {
                ScenarioSpec {
                    id: ScenarioId::MxTabCompletion,
                    description: "M-x TAB over 1,024 controlled commands through a real minibuffer and completion window",
                    default_frontend: TUI_DEFAULT,
                    default_iterations: nz(5),
                    primary_metric: MetricName::PerCompletionCpuTime,
                    cross_editor_parity_metrics: &[
                        CrossEditorParityMetric::CompletionCandidateCount,
                    ],
                }
            }
        }
        ScenarioId::MxTabCompletionSteady => {
            &const {
                ScenarioSpec {
                    id: ScenarioId::MxTabCompletionSteady,
                    description: "Steady-state M-x TAB over 1,024 controlled commands: the cold row's lifecycle after an untimed warm-up pass, so per-process warm-up no longer buries the per-completion cost",
                    default_frontend: TUI_DEFAULT,
                    default_iterations: nz(50),
                    primary_metric: MetricName::PerCompletionCpuTime,
                    cross_editor_parity_metrics: &[
                        CrossEditorParityMetric::CompletionCandidateCount,
                    ],
                }
            }
        }
        ScenarioId::BytecodeCallLoop => {
            &const {
                spec(
                    ScenarioId::BytecodeCallLoop,
                    "Tier-0 bytecode-to-bytecode call and return loop with the Neomacs JIT disabled",
                    Frontend::Batch,
                    20_000_000,
                    MetricName::PerBytecodeCallCpuTime,
                )
            }
        }
        ScenarioId::LexicalLoop => {
            &const {
                spec(
                    ScenarioId::LexicalLoop,
                    "One long lexical sum loop under the editor default tier policy",
                    Frontend::Batch,
                    1_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::DynamicBindingLoop => {
            &const {
                spec(
                    ScenarioId::DynamicBindingLoop,
                    "One long sum loop with a live dynamic binding under the editor default tier policy",
                    Frontend::Batch,
                    1_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::DynamicVariableReadLoop => {
            &const {
                spec(
                    ScenarioId::DynamicVariableReadLoop,
                    "Read a dynamically bound special variable on every loop iteration under the editor default tier policy",
                    Frontend::Batch,
                    1_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::DynamicRebindingLoop => {
            &const {
                spec(
                    ScenarioId::DynamicRebindingLoop,
                    "Bind, read and unwind a special variable on every loop iteration under the editor default tier policy",
                    Frontend::Batch,
                    1_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::DynamicAliasReadLoop => {
            &const {
                spec(
                    ScenarioId::DynamicAliasReadLoop,
                    "Read a variable alias on every loop iteration while its target is dynamically bound",
                    Frontend::Batch,
                    1_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BufferLocalReadLoop => {
            &const {
                spec(
                    ScenarioId::BufferLocalReadLoop,
                    "Read a dynamically bound buffer-local variable on every loop iteration",
                    Frontend::Batch,
                    1_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::FirstHotLoop => {
            &const {
                spec(
                    ScenarioId::FirstHotLoop,
                    "First call of fresh bytecode functions, each looping 65,536 times under the editor default tier policy",
                    Frontend::Batch,
                    100,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::FirstHotLoop8K => {
            &const {
                spec(
                    ScenarioId::FirstHotLoop8K,
                    "First call of fresh bytecode functions, each looping 8,192 times, including heat-up and native compilation",
                    Frontend::Batch,
                    100,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::FirstHotLoop16K => {
            &const {
                spec(
                    ScenarioId::FirstHotLoop16K,
                    "First call of fresh bytecode functions, each looping 16,384 times, including heat-up and native compilation",
                    Frontend::Batch,
                    100,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::FirstHotLoop32K => {
            &const {
                spec(
                    ScenarioId::FirstHotLoop32K,
                    "First call of fresh bytecode functions, each looping 32,768 times, including heat-up and native compilation",
                    Frontend::Batch,
                    100,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::FirstBranchLoop64 => {
            &const {
                spec(
                    ScenarioId::FirstBranchLoop64,
                    "First call of fresh bytecode functions with 64 conditional updates per iteration and 4,096 iterations; includes any compilation selected by the recorded execution policy",
                    Frontend::Batch,
                    100,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::FirstBranchLoop256 => {
            &const {
                spec(
                    ScenarioId::FirstBranchLoop256,
                    "First call of fresh bytecode functions with 256 conditional updates per iteration and 4,096 iterations; includes any compilation selected by the recorded execution policy",
                    Frontend::Batch,
                    100,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallPoint => {
            &const {
                spec(
                    ScenarioId::BuiltinCallPoint,
                    "Warmed point calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallStringBytes => {
            &const {
                spec(
                    ScenarioId::BuiltinCallStringBytes,
                    "Warmed string-bytes calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallStringLessp => {
            &const {
                spec(
                    ScenarioId::BuiltinCallStringLessp,
                    "Warmed string-lessp calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallGetTextProperty => {
            &const {
                spec(
                    ScenarioId::BuiltinCallGetTextProperty,
                    "Warmed get-text-property calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallGetTextPropertyHit => {
            &const {
                spec(
                    ScenarioId::BuiltinCallGetTextPropertyHit,
                    "Warmed get-text-property hit calls on a propertized string through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallMultibyteStringP => {
            &const {
                spec(
                    ScenarioId::BuiltinCallMultibyteStringP,
                    "Warmed multibyte-string-p calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallCharOrStringP => {
            &const {
                spec(
                    ScenarioId::BuiltinCallCharOrStringP,
                    "Warmed char-or-string-p calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallMaxChar => {
            &const {
                spec(
                    ScenarioId::BuiltinCallMaxChar,
                    "Warmed max-char calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallLookupKey => {
            &const {
                spec(
                    ScenarioId::BuiltinCallLookupKey,
                    "Warmed lookup-key calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallOverlayStart => {
            &const {
                spec(
                    ScenarioId::BuiltinCallOverlayStart,
                    "Warmed overlay-start calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallCharTableRange => {
            &const {
                spec(
                    ScenarioId::BuiltinCallCharTableRange,
                    "Warmed char-table-range calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallBoolVectorCountPopulation => {
            &const {
                spec(
                    ScenarioId::BuiltinCallBoolVectorCountPopulation,
                    "Warmed bool-vector-count-population calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallBufferLiveP => {
            &const {
                spec(
                    ScenarioId::BuiltinCallBufferLiveP,
                    "Warmed buffer-live-p calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BuiltinCallFaceAttributeRelativeP => {
            &const {
                spec(
                    ScenarioId::BuiltinCallFaceAttributeRelativeP,
                    "Warmed face-attribute-relative-p calls through a bytecode alias under the editor default tier policy, including loop overhead",
                    Frontend::Batch,
                    500_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::SearchLiteralForward => {
            &const {
                spec(
                    ScenarioId::SearchLiteralForward,
                    "Warmed forward literal searches over multibyte text, including point repositioning and bytecode loop overhead",
                    Frontend::Batch,
                    2_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::SearchLiteralBackward => {
            &const {
                spec(
                    ScenarioId::SearchLiteralBackward,
                    "Warmed backward literal searches over multibyte text, including point repositioning and bytecode loop overhead",
                    Frontend::Batch,
                    2_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::SearchRegexpForward => {
            &const {
                spec(
                    ScenarioId::SearchRegexpForward,
                    "Warmed forward regexp searches over multibyte text, including point repositioning and bytecode loop overhead",
                    Frontend::Batch,
                    2_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::SearchRegexpBackward => {
            &const {
                spec(
                    ScenarioId::SearchRegexpBackward,
                    "Warmed backward regexp searches over multibyte text, including point repositioning and bytecode loop overhead",
                    Frontend::Batch,
                    2_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::SearchPosixForward => {
            &const {
                spec(
                    ScenarioId::SearchPosixForward,
                    "Warmed forward POSIX regexp searches over multibyte text, including point repositioning and bytecode loop overhead",
                    Frontend::Batch,
                    2_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::SearchPosixBackward => {
            &const {
                spec(
                    ScenarioId::SearchPosixBackward,
                    "Warmed backward POSIX regexp searches over multibyte text, including point repositioning and bytecode loop overhead",
                    Frontend::Batch,
                    2_000_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::RegexBufferForward => {
            &const {
                spec(
                    ScenarioId::RegexBufferForward,
                    "Every match of eleven common Emacs Lisp regexps over a 100 KB buffer with the gap in the middle",
                    Frontend::Batch,
                    50,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::RegexBufferForwardCasefold => {
            &const {
                spec(
                    ScenarioId::RegexBufferForwardCasefold,
                    "The regex-buffer-forward walk under case-fold-search",
                    Frontend::Batch,
                    50,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::RegexBufferNumbers => {
            &const {
                spec(
                    ScenarioId::RegexBufferNumbers,
                    "Every match of four number regexps over a 100 KB buffer with as few digits as real source",
                    Frontend::Batch,
                    1000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::RegexBufferBackward => {
            &const {
                spec(
                    ScenarioId::RegexBufferBackward,
                    "The regex-buffer-forward regexps searched backward from the end of the buffer",
                    Frontend::Batch,
                    50,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::RegexBufferLookingAt => {
            &const {
                spec(
                    ScenarioId::RegexBufferLookingAt,
                    "Five looking-at calls, mostly misses, at every line start of the regex-buffer-forward text",
                    Frontend::Batch,
                    200,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::EditingSimulation => {
            &const {
                spec(
                    ScenarioId::EditingSimulation,
                    "Composite editing simulation with typed phase timings",
                    Frontend::Batch,
                    10,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::Startup => {
            &const {
                spec(
                    ScenarioId::Startup,
                    "Clean editor startup through the complete process lifecycle",
                    Frontend::Batch,
                    1,
                    MetricName::ProcessWallTime,
                )
            }
        }
        ScenarioId::SustainedEditing => {
            &const {
                spec(
                    ScenarioId::SustainedEditing,
                    "Long-running insert, fontification, redisplay, and deletion cycle",
                    TUI_DEFAULT,
                    100,
                    MetricName::PerEditWallTime,
                )
            }
        }
        ScenarioId::GuiInputLatency => {
            &const {
                // The ranked metric is a p99: over 100 samples that is the 2nd-largest
                // value, an extreme-value statistic decided by whether a handful of
                // scheduling or GC events land inside the timed window. Over 1000 it
                // is the 10th-largest. The workload costs ~2-5 ms per keystroke, so
                // this adds a few seconds per run, not the minutes a percentile of
                // 100 would need to become trustworthy by repetition.
                spec(
                    ScenarioId::GuiInputLatency,
                    "GUI self-insert-command-to-forced-redisplay latency distribution",
                    GUI_DEFAULT,
                    1000,
                    MetricName::P99InputToRedisplayLatency,
                )
            }
        }
        ScenarioId::OrgEditing => {
            &const {
                spec(
                    ScenarioId::OrgEditing,
                    "Org headings, TODO state, tables, fontification, and edits",
                    Frontend::Batch,
                    20,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::OrgEditingHeavy => {
            &const {
                spec(
                    ScenarioId::OrgEditingHeavy,
                    "Org editing over links, emphasis, source blocks and lists -- the markup a real Org file carries",
                    Frontend::Batch,
                    20,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::MagitStatus => {
            &const {
                spec(
                    ScenarioId::MagitStatus,
                    "Revision-pinned Magit status refresh in a deterministic Git repository",
                    Frontend::Batch,
                    10,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        // The two byte-code rows below exist because the plain `magit-status` and
        // `org-journal-open` rows force `load-suffixes '(".el")` -- deliberate for
        // the MELPA parity tests, where reading source keeps a package comparable
        // between engines without either byte-compiler in the picture, but wrong
        // for performance, because no user's session runs that way. They are added
        // as new ids rather than by flipping the existing rows so the published
        // instruction series stays comparable and the parity rationale survives.
        ScenarioId::MagitStatusCompiled => {
            &const {
                spec(
                    ScenarioId::MagitStatusCompiled,
                    "Revision-pinned Magit status refresh with the package loaded as byte-code, as a user's session loads it",
                    Frontend::Batch,
                    10,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::MagitStatusHeavy => {
            &const {
                spec(
                    ScenarioId::MagitStatusHeavy,
                    "Magit status over a repository with real history, staged and unstaged diffs, untracked files and a stash",
                    Frontend::Batch,
                    10,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::MagitLogDoubling => {
            &const {
                // GUI is the user-visible path: it pays the redisplay of the growing
                // log after every doubling. `--frontend batch` isolates the wash.
                // One operation is the complete five-doubling sequence. The row is
                // heavy and opt-in, so it stays out of the standard suite; a caller
                // that needs multiple samples asks for them explicitly.
                spec(
                    ScenarioId::MagitLogDoubling,
                    "Five Magit log refreshes doubling -n1024 to -n32768 over a deterministic 32,768-commit history",
                    GUI_DEFAULT,
                    1,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::OrgJournalOpen => {
            &const {
                // One operation is a full journal-open cycle (kill the buffer, let
                // org-journal find-file, fontify, and lay out the yearly file). At the
                // real workload's scale that is seconds, not milliseconds, so five
                // iterations keep the run bounded while still giving the median
                // something to work with.
                spec(
                    ScenarioId::OrgJournalOpen,
                    "Revision-pinned org-journal yearly file open with org-superstar and git-gutter overlays",
                    Frontend::Batch,
                    5,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::OrgJournalOpenCompiled => {
            &const {
                spec(
                    ScenarioId::OrgJournalOpenCompiled,
                    "Revision-pinned org-journal yearly file open with the packages loaded as byte-code, as a user's session loads them",
                    Frontend::Batch,
                    5,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::OrgJournalTyping => {
            &const {
                spec(
                    ScenarioId::OrgJournalTyping,
                    "GUI self-insert typing latency in a revision-pinned org-journal buffer with per-line git-gutter overlays and Org/display modes",
                    GUI_DEFAULT,
                    100,
                    MetricName::P99InputToRedisplayLatency,
                )
            }
        }
        ScenarioId::ImagePreview => {
            &const {
                spec(
                    ScenarioId::ImagePreview,
                    "GUI cold preview of generated 8K, 4K and 1080p PNG/JPEG images scaled to fit the window, covering banded and whole-image scaling",
                    GUI_DEFAULT,
                    6,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::GuiStartup => {
            &const {
                spec(
                    ScenarioId::GuiStartup,
                    "GUI startup from exec to the first presented frame, with init, window-setup, first-redisplay and renderer phases on one clock",
                    GUI_DEFAULT,
                    1,
                    MetricName::LaunchToFirstFrame,
                )
            }
        }
        ScenarioId::LargeFileEditing => {
            &const {
                spec(
                    ScenarioId::LargeFileEditing,
                    "Editing, fontification, and navigation in a deterministic large file",
                    Frontend::Batch,
                    20,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::Indentation => {
            &const {
                spec(
                    ScenarioId::Indentation,
                    "Repeated Emacs Lisp region indentation with state restoration",
                    Frontend::Batch,
                    50,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::RegexSearch => {
            &const {
                spec(
                    ScenarioId::RegexSearch,
                    "Repeated regular-expression searches over realistic Emacs Lisp",
                    Frontend::Batch,
                    50,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BoundedSearchEditSmall => {
            &const {
                spec(
                    ScenarioId::BoundedSearchEditSmall,
                    "Bounded search after distant edits in a 1 KiB multibyte buffer",
                    Frontend::Batch,
                    10_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BoundedSearchEditLarge => {
            &const {
                spec(
                    ScenarioId::BoundedSearchEditLarge,
                    "Bounded search after distant edits in an 8 MiB multibyte buffer",
                    Frontend::Batch,
                    10_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BoundedSearchEditOnly => {
            &const {
                spec(
                    ScenarioId::BoundedSearchEditOnly,
                    "Distant edit control in an 8 MiB multibyte buffer",
                    Frontend::Batch,
                    10_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::BoundedSearchNoEdit => {
            &const {
                spec(
                    ScenarioId::BoundedSearchNoEdit,
                    "Bounded search without edits in an 8 MiB multibyte buffer",
                    Frontend::Batch,
                    10_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::SustainedNativeVideo => {
            &const {
                // One operation is a 100 ms observation tick: 300 gives a 30 second
                // measurement window after decoder and renderer warmup.
                spec(
                    ScenarioId::SustainedNativeVideo,
                    "Sustained native video decode, zero-copy import, GPU composition, pacing, and pool reuse on the caller's physical Linux display",
                    Frontend::Gui {
                        width: 1920,
                        height: 1080,
                    },
                    300,
                    MetricName::P99VideoPresentationInterval,
                )
            }
        }
        ScenarioId::ElispBenchmarks => {
            &const {
                spec(
                    ScenarioId::ElispBenchmarks,
                    "GNU ELPA elisp-benchmarks: the upstream Elisp suite, pinned -- a workload this repository did not write",
                    Frontend::Batch,
                    1,
                    MetricName::PerOperationCpuTime,
                )
            }
        }
        ScenarioId::ScaleFoldMotion => {
            &const {
                spec(
                    ScenarioId::ScaleFoldMotion,
                    "next-line 48 times over two 250,000-line invisible folds with alternating bold/italic lines",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleFoldMotionPlain => {
            &const {
                spec(
                    ScenarioId::ScaleFoldMotionPlain,
                    "next-line 48 times over two 250,000-line invisible folds without faces",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleFoldMotionBackward => {
            &const {
                spec(
                    ScenarioId::ScaleFoldMotionBackward,
                    "previous-line 48 times over two 250,000-line invisible folds with alternating bold/italic lines",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleOverlayButtons => {
            &const {
                spec(
                    ScenarioId::ScaleOverlayButtons,
                    "64 forward-button/backward-button jumps across 100,000 per-line direct-face overlays",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleOverlayButtonsCategory => {
            &const {
                spec(
                    ScenarioId::ScaleOverlayButtonsCategory,
                    "64 forward-button/backward-button jumps across 10,000 per-line category overlays",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleOverlayPropertyChange => {
            &const {
                spec(
                    ScenarioId::ScaleOverlayPropertyChange,
                    "256 next-single-char-property-change queries under 10,000 overlapping overlays",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleOverlayPropertyChangeFace => {
            &const {
                spec(
                    ScenarioId::ScaleOverlayPropertyChangeFace,
                    "16 next-single-char-property-change queries for a property every overlay carries",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleEglotRangeRegion => {
            &const {
                spec(
                    ScenarioId::ScaleEglotRangeRegion,
                    "eglot-range-region on ten UTF-16 ranges near the end of a 10,007,192-character line",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleEglotImenu => {
            &const {
                spec(
                    ScenarioId::ScaleEglotImenu,
                    "eglot--imenu-DocumentSymbol over ten symbols near the end of a 10,007,192-character line",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleOrgElementNotes => {
            &const {
                spec(
                    ScenarioId::ScaleOrgElementNotes,
                    "Three summary edits, each followed by org-element-at-point deep in 180,000 paragraphs",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleOrgNewsUpHeading => {
            &const {
                spec(
                    ScenarioId::ScaleOrgNewsUpHeading,
                    "Three comment edits in etc/ORG-NEWS, each followed by org-up-heading-safe, undo enabled",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleOrgNewsNavigation => {
            &const {
                spec(
                    ScenarioId::ScaleOrgNewsNavigation,
                    "org-up-heading-safe and org-end-of-subtree from 200 starts in etc/ORG-NEWS",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleJsonLines => {
            &const {
                spec(
                    ScenarioId::ScaleJsonLines,
                    "goto-char and current-column at 64 bookmarks in four 16 MiB ASCII JSON Lines records",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScaleDired => {
            &const {
                spec(
                    ScenarioId::ScaleDired,
                    "dired-noselect and a line count over 5,000 files",
                    Frontend::Batch,
                    3,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ProcessOutput => {
            &const {
                spec(
                    ScenarioId::ProcessOutput,
                    "Read a subprocess's output into a buffer: spawn, read, decode, insert",
                    Frontend::Batch,
                    20,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ProcessOutputCarryover => {
            &const {
                spec(
                    ScenarioId::ProcessOutputCarryover,
                    "Async pipe subprocess output through a Lisp filter with 63 UTF-8 and CRLF partial-run carryover boundaries per iteration",
                    Frontend::Batch,
                    20,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::FileOpen => {
            &const {
                spec(
                    ScenarioId::FileOpen,
                    "Open a source file: decode and buffer insert, then fontification, timed as separate phases",
                    Frontend::Batch,
                    20,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::LspJsonRpc => {
            &const {
                spec(
                    ScenarioId::LspJsonRpc,
                    "jsonrpc round trip at language-server message size: serialize a request, parse a diagnostics reply",
                    Frontend::Batch,
                    200,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::Scrolling => {
            &const {
                // One iteration is one full warm pass down and back up the buffer
                // (the cold pass runs once and is timed separately). Ten passes give
                // the median a few hundred scroll operations to stand on.
                spec(
                    ScenarioId::Scrolling,
                    "Page scrolling over a deterministic face-rich buffer with separately timed cold (first display) and warm (re-display) phases",
                    TUI_DEFAULT,
                    10,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScrollingLongLines => {
            &const {
                spec(
                    ScenarioId::ScrollingLongLines,
                    "Truncated page scrolling over a deterministic pre-propertized long-line band (mean 179.3 chars, 55% > 200 cols, max 319) with 30-col right-margin overlays and hl-line-mode (Issue #702 layout/truncation/horizon/right-edge slice; fundamental-mode, excludes jit-lock RowsFontificationDemand)",
                    Frontend::Tui {
                        rows: 50,
                        columns: 200,
                    },
                    2,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::ScrollingLongLinesJitlock => {
            &const {
                spec(
                    ScenarioId::ScrollingLongLinesJitlock,
                    "Truncated page scrolling with live byte-compiled jit-lock fontification over a 10,000-line deterministic Issue #702 long-line band (mean 179.3 chars, 55% > 200 cols, max 319) with 10,000 30-col right-margin overlays and hl-line-mode",
                    Frontend::Tui {
                        rows: 50,
                        columns: 200,
                    },
                    1,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::CjkFontLockPulse => {
            &const {
                spec(
                    ScenarioId::CjkFontLockPulse,
                    "GUI redisplay of a font-locked CJK buffer after each pulse face-background write",
                    GUI_DEFAULT,
                    5,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::CopyModePositionQueries => {
            &const {
                spec(
                    ScenarioId::CopyModePositionQueries,
                    "GUI pos-visible-in-window-p and posn-at-point queries across visible lines in revision-pinned ghostel-copy-mode with preserved vscroll and fake-cursor overlay",
                    GUI_DEFAULT,
                    20,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::PixelScrollVscroll => {
            &const {
                spec(
                    ScenarioId::PixelScrollVscroll,
                    "GUI pixel-scroll redisplay across changing vscroll and window-start with :eval mode-line and EOB after-string overlay",
                    GUI_DEFAULT,
                    5,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::GreenThreadYieldPingPong => {
            &const {
                spec(
                    ScenarioId::GreenThreadYieldPingPong,
                    "Two ordinary Green threads alternate N turns per worker with predicate-checked thread-yield; report-only",
                    Frontend::Batch,
                    200_000,
                    MetricName::ProcessWallTime,
                )
            }
        }
        ScenarioId::GreenThreadMutexHandoffPingPong => {
            &const {
                spec(
                    ScenarioId::GreenThreadMutexHandoffPingPong,
                    "Two ordinary Green threads alternate N turns per worker with a mutex and condition variable; report-only",
                    Frontend::Batch,
                    200_000,
                    MetricName::ProcessWallTime,
                )
            }
        }
        ScenarioId::GetFileBufferManyBuffers => {
            &const {
                spec(
                    ScenarioId::GetFileBufferManyBuffers,
                    "Repeated get-file-buffer lookups across 800 visiting buffers",
                    Frontend::Batch,
                    200,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::FindCompositionLongAsciiLine => {
            &const {
                spec(
                    ScenarioId::FindCompositionLongAsciiLine,
                    "Repeated buffer find-composition on a displayed 3200-byte ASCII line",
                    Frontend::Batch,
                    2_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
        ScenarioId::FindCompositionCombiningRepeat => {
            &const {
                spec(
                    ScenarioId::FindCompositionCombiningRepeat,
                    "Repeated find-composition of one combining-character string",
                    Frontend::Batch,
                    5_000,
                    MetricName::PerOperationWallTime,
                )
            }
        }
    }
}

/// Complete catalog synthesized at compile time from `ScenarioId::VARIANTS`
/// (derived by `strum::VariantArray`), guaranteeing 1-to-1 coverage with the
/// enum without manual indices.
const SCENARIOS: [ScenarioSpec; ScenarioId::COUNT] = {
    let mut specs = [*scenario(ScenarioId::VARIANTS[0]); ScenarioId::COUNT];
    let mut index = 0;
    while index < ScenarioId::COUNT {
        specs[index] = *scenario(ScenarioId::VARIANTS[index]);
        index += 1;
    }
    specs
};

pub fn scenarios() -> &'static [ScenarioSpec] {
    &SCENARIOS
}

#[cfg(test)]
#[path = "catalog/tests/catalog_test.rs"]
mod tests;
