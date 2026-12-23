//! Closed nested scenario dispatch hierarchy.
//!
//! `ScenarioId` is the flat, stable wire/CLI/time-series key. Internally,
//! every `ScenarioId` maps bijectively (`ScenarioId::target` <->
//! `ScenarioTarget::scenario_id`) to a variant of [`ScenarioTarget`] carrying
//! the exact closed sub-enum owned by its harness module.
//!
//! Each harness module receives only its own sub-enum, making cross-family
//! `unreachable!()` branches, fallible `TryFrom<ScenarioId>` conversions, and
//! runtime `Option` probes unrepresentable at compile time.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use strum::{EnumCount, EnumDiscriminants, IntoStaticStr, VariantArray};

use super::ScenarioId;

/// Package file selection policy for MELPA-backed scenarios.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PackageLoadMode {
    /// Load `.el` source by default, honoring `NEOMACS_PERF_LOAD_COMPILED=1`
    /// as an explicit override so legacy source series stay comparable.
    SourceOrEnvOverride,
    /// Always load byte-compiled `.elc` files (`LoadSuffixes::EmacsDefault`).
    ByteCompiled,
}

/// Closed set of scenarios owned by `harness::scenarios::audit_hot_path`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum AuditHotPathScenario {
    GetFileBufferManyBuffers,
    FindCompositionLongAsciiLine,
    FindCompositionCombiningRepeat,
}

#[cfg(test)]
impl AuditHotPathScenario {
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::GetFileBufferManyBuffers => ScenarioId::GetFileBufferManyBuffers,
            Self::FindCompositionLongAsciiLine => ScenarioId::FindCompositionLongAsciiLine,
            Self::FindCompositionCombiningRepeat => ScenarioId::FindCompositionCombiningRepeat,
        }
    }
}

/// Revision-pinned MELPA package required by an editor workload scenario.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LockedPackageSpec {
    pub(crate) name: &'static str,
    pub(crate) entry_file: &'static str,
    pub(crate) load_mode: PackageLoadMode,
}

/// Closed set of scenarios owned by `harness::scenarios::bounded_search`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum BoundedSearchScenario {
    EditSmall,
    EditLarge,
    EditOnly,
    NoEdit,
}

#[cfg(test)]
impl BoundedSearchScenario {
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::EditSmall => ScenarioId::BoundedSearchEditSmall,
            Self::EditLarge => ScenarioId::BoundedSearchEditLarge,
            Self::EditOnly => ScenarioId::BoundedSearchEditOnly,
            Self::NoEdit => ScenarioId::BoundedSearchNoEdit,
        }
    }
}

/// Closed set of scenarios owned by `harness::scenarios::builtin_call`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum BuiltinCallScenario {
    Point,
    StringBytes,
    StringLessp,
    GetTextProperty,
    GetTextPropertyHit,
    MultibyteStringP,
    CharOrStringP,
    MaxChar,
    LookupKey,
    OverlayStart,
    CharTableRange,
    BoolVectorCountPopulation,
    BufferLiveP,
    FaceAttributeRelativeP,
}

#[cfg(test)]
impl BuiltinCallScenario {
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::Point => ScenarioId::BuiltinCallPoint,
            Self::StringBytes => ScenarioId::BuiltinCallStringBytes,
            Self::StringLessp => ScenarioId::BuiltinCallStringLessp,
            Self::GetTextProperty => ScenarioId::BuiltinCallGetTextProperty,
            Self::GetTextPropertyHit => ScenarioId::BuiltinCallGetTextPropertyHit,
            Self::MultibyteStringP => ScenarioId::BuiltinCallMultibyteStringP,
            Self::CharOrStringP => ScenarioId::BuiltinCallCharOrStringP,
            Self::MaxChar => ScenarioId::BuiltinCallMaxChar,
            Self::LookupKey => ScenarioId::BuiltinCallLookupKey,
            Self::OverlayStart => ScenarioId::BuiltinCallOverlayStart,
            Self::CharTableRange => ScenarioId::BuiltinCallCharTableRange,
            Self::BoolVectorCountPopulation => ScenarioId::BuiltinCallBoolVectorCountPopulation,
            Self::BufferLiveP => ScenarioId::BuiltinCallBufferLiveP,
            Self::FaceAttributeRelativeP => ScenarioId::BuiltinCallFaceAttributeRelativeP,
        }
    }
}

/// Magit workloads hosted inside `harness::scenarios::editor_workload`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum MagitScenario {
    StatusSource,
    StatusCompiled,
    StatusHeavy,
    LogDoubling,
}

impl MagitScenario {
    #[cfg(test)]
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::StatusSource => ScenarioId::MagitStatus,
            Self::StatusCompiled => ScenarioId::MagitStatusCompiled,
            Self::StatusHeavy => ScenarioId::MagitStatusHeavy,
            Self::LogDoubling => ScenarioId::MagitLogDoubling,
        }
    }

    pub(crate) const fn load_mode(self) -> PackageLoadMode {
        match self {
            Self::StatusSource => PackageLoadMode::SourceOrEnvOverride,
            Self::StatusCompiled | Self::StatusHeavy | Self::LogDoubling => {
                PackageLoadMode::ByteCompiled
            }
        }
    }
}

/// Closed set of scenarios owned by `harness::scenarios::editor_workload`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EditorWorkloadScenario {
    EditingSimulation,
    Startup,
    SustainedEditing,
    GuiInputLatency,
    OrgEditing,
    OrgEditingHeavy,
    Magit(MagitScenario),
    FileOpen,
    ProcessOutput,
    ProcessOutputCarryover,
    LargeFileEditing,
    Indentation,
    LspJsonRpc,
    RegexSearch,
    CjkFontLockPulse,
    CopyModePositionQueries,
    PixelScrollVscroll,
}

impl EditorWorkloadScenario {
    /// Revision-pinned MELPA package loaded for this editor workload, if any.
    pub(crate) const fn locked_package(self) -> Option<LockedPackageSpec> {
        match self {
            Self::Magit(magit) => Some(LockedPackageSpec {
                name: "magit",
                entry_file: "magit.el",
                load_mode: magit.load_mode(),
            }),
            Self::CopyModePositionQueries => Some(LockedPackageSpec {
                name: "ghostel",
                entry_file: "ghostel.el",
                load_mode: PackageLoadMode::ByteCompiled,
            }),
            Self::EditingSimulation
            | Self::Startup
            | Self::SustainedEditing
            | Self::GuiInputLatency
            | Self::OrgEditing
            | Self::OrgEditingHeavy
            | Self::FileOpen
            | Self::ProcessOutput
            | Self::ProcessOutputCarryover
            | Self::LargeFileEditing
            | Self::Indentation
            | Self::LspJsonRpc
            | Self::RegexSearch
            | Self::CjkFontLockPulse
            | Self::PixelScrollVscroll => None,
        }
    }
}

#[cfg(test)]
impl EditorWorkloadScenario {
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::EditingSimulation => ScenarioId::EditingSimulation,
            Self::Startup => ScenarioId::Startup,
            Self::SustainedEditing => ScenarioId::SustainedEditing,
            Self::GuiInputLatency => ScenarioId::GuiInputLatency,
            Self::OrgEditing => ScenarioId::OrgEditing,
            Self::OrgEditingHeavy => ScenarioId::OrgEditingHeavy,
            Self::Magit(magit) => magit.scenario_id(),
            Self::FileOpen => ScenarioId::FileOpen,
            Self::ProcessOutput => ScenarioId::ProcessOutput,
            Self::ProcessOutputCarryover => ScenarioId::ProcessOutputCarryover,
            Self::LargeFileEditing => ScenarioId::LargeFileEditing,
            Self::Indentation => ScenarioId::Indentation,
            Self::LspJsonRpc => ScenarioId::LspJsonRpc,
            Self::RegexSearch => ScenarioId::RegexSearch,
            Self::CjkFontLockPulse => ScenarioId::CjkFontLockPulse,
            Self::CopyModePositionQueries => ScenarioId::CopyModePositionQueries,
            Self::PixelScrollVscroll => ScenarioId::PixelScrollVscroll,
        }
    }
}

/// Closed set of scenarios owned by `harness::scenarios::green_thread`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(test, derive(VariantArray))]
#[serde(rename_all = "kebab-case")]
pub(crate) enum GreenThreadScenario {
    Yield,
    MutexHandoff,
}

impl GreenThreadScenario {
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::Yield => ScenarioId::GreenThreadYieldPingPong,
            Self::MutexHandoff => ScenarioId::GreenThreadMutexHandoffPingPong,
        }
    }

    pub(crate) const fn mode(self) -> &'static str {
        match self {
            Self::Yield => "yield",
            Self::MutexHandoff => "mutex-handoff",
        }
    }
}

/// Cold vs steady-state mode for `harness::scenarios::mx_tab`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum MxTabMode {
    Cold,
    Steady,
}

#[cfg(test)]
impl MxTabMode {
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::Cold => ScenarioId::MxTabCompletion,
            Self::Steady => ScenarioId::MxTabCompletionSteady,
        }
    }
}

/// Closed set of scenarios owned by `harness::scenarios::org_journal`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum OrgJournalScenario {
    OpenSource,
    OpenCompiled,
    Typing,
}

impl OrgJournalScenario {
    #[cfg(test)]
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::OpenSource => ScenarioId::OrgJournalOpen,
            Self::OpenCompiled => ScenarioId::OrgJournalOpenCompiled,
            Self::Typing => ScenarioId::OrgJournalTyping,
        }
    }

    pub(crate) const fn load_mode(self) -> PackageLoadMode {
        match self {
            Self::OpenSource => PackageLoadMode::SourceOrEnvOverride,
            Self::OpenCompiled | Self::Typing => PackageLoadMode::ByteCompiled,
        }
    }
}

/// Diagnostic payload scale for `harness::scenarios::rust_lsp`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum RustLspScale {
    Standard,
    Heavy,
}

#[cfg(test)]
impl RustLspScale {
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::Standard => ScenarioId::RustLspTyping,
            Self::Heavy => ScenarioId::RustLspTypingHeavy,
        }
    }
}

/// Closed set of scenarios owned by `harness::scenarios::scale_stress`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum ScaleStressScenario {
    FoldMotion,
    FoldMotionPlain,
    FoldMotionBackward,
    OverlayButtons,
    OverlayButtonsCategory,
    OverlayPropertyChange,
    OverlayPropertyChangeFace,
    EglotRangeRegion,
    EglotImenu,
    OrgElementNotes,
    OrgNewsUpHeading,
    OrgNewsNavigation,
    JsonLines,
    Dired,
}

impl ScaleStressScenario {
    #[cfg(test)]
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::FoldMotion => ScenarioId::ScaleFoldMotion,
            Self::FoldMotionPlain => ScenarioId::ScaleFoldMotionPlain,
            Self::FoldMotionBackward => ScenarioId::ScaleFoldMotionBackward,
            Self::OverlayButtons => ScenarioId::ScaleOverlayButtons,
            Self::OverlayButtonsCategory => ScenarioId::ScaleOverlayButtonsCategory,
            Self::OverlayPropertyChange => ScenarioId::ScaleOverlayPropertyChange,
            Self::OverlayPropertyChangeFace => ScenarioId::ScaleOverlayPropertyChangeFace,
            Self::EglotRangeRegion => ScenarioId::ScaleEglotRangeRegion,
            Self::EglotImenu => ScenarioId::ScaleEglotImenu,
            Self::OrgElementNotes => ScenarioId::ScaleOrgElementNotes,
            Self::OrgNewsUpHeading => ScenarioId::ScaleOrgNewsUpHeading,
            Self::OrgNewsNavigation => ScenarioId::ScaleOrgNewsNavigation,
            Self::JsonLines => ScenarioId::ScaleJsonLines,
            Self::Dired => ScenarioId::ScaleDired,
        }
    }

    /// How many answers one iteration of this row must return. An Imenu
    /// index counts every symbol, nested or not.
    pub(crate) const fn answer_count(self) -> u64 {
        match self {
            Self::FoldMotion | Self::FoldMotionPlain | Self::FoldMotionBackward => 48,
            Self::OverlayButtons | Self::OverlayButtonsCategory | Self::JsonLines => 64,
            Self::OverlayPropertyChange => 256,
            Self::OverlayPropertyChangeFace => 16,
            Self::EglotRangeRegion | Self::EglotImenu => 10,
            Self::OrgElementNotes | Self::OrgNewsUpHeading => 3,
            Self::OrgNewsNavigation => 400,
            Self::Dired => 1,
        }
    }
}

/// Closed set of scenarios owned by `harness::scenarios::scrolling`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum ScrollingScenario {
    Standard,
    LongLines,
    LongLinesJitlock,
}

#[cfg(test)]
impl ScrollingScenario {
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::Standard => ScenarioId::Scrolling,
            Self::LongLines => ScenarioId::ScrollingLongLines,
            Self::LongLinesJitlock => ScenarioId::ScrollingLongLinesJitlock,
        }
    }
}

/// Pattern family axis for `harness::scenarios::search_shape`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum SearchKind {
    Literal,
    Regexp,
    Posix,
}

/// Direction axis for `harness::scenarios::search_shape`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum SearchDirection {
    Forward,
    Backward,
}

/// Orthogonal `(kind, direction)` search scenario owned by
/// `harness::scenarios::search_shape`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SearchShapeScenario {
    pub(crate) kind: SearchKind,
    pub(crate) direction: SearchDirection,
}

impl SearchShapeScenario {
    pub(crate) const fn new(kind: SearchKind, direction: SearchDirection) -> Self {
        Self { kind, direction }
    }

    #[cfg(test)]
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match (self.kind, self.direction) {
            (SearchKind::Literal, SearchDirection::Forward) => ScenarioId::SearchLiteralForward,
            (SearchKind::Literal, SearchDirection::Backward) => ScenarioId::SearchLiteralBackward,
            (SearchKind::Regexp, SearchDirection::Forward) => ScenarioId::SearchRegexpForward,
            (SearchKind::Regexp, SearchDirection::Backward) => ScenarioId::SearchRegexpBackward,
            (SearchKind::Posix, SearchDirection::Forward) => ScenarioId::SearchPosixForward,
            (SearchKind::Posix, SearchDirection::Backward) => ScenarioId::SearchPosixBackward,
        }
    }
}

/// Whole-buffer regexp passes owned by `harness::scenarios::regex_buffer`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum RegexBufferScenario {
    Forward,
    ForwardCasefold,
    Numbers,
    Backward,
    LookingAt,
}

impl RegexBufferScenario {
    #[cfg(test)]
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::Forward => ScenarioId::RegexBufferForward,
            Self::ForwardCasefold => ScenarioId::RegexBufferForwardCasefold,
            Self::Numbers => ScenarioId::RegexBufferNumbers,
            Self::Backward => ScenarioId::RegexBufferBackward,
            Self::LookingAt => ScenarioId::RegexBufferLookingAt,
        }
    }
}

/// Steady-state long-running VM loops under `harness::scenarios::vm_loop`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum SteadyVmLoop {
    Lexical,
    DynamicBinding,
    DynamicVariableRead,
    DynamicRebinding,
    DynamicAliasRead,
    BufferLocalRead,
}

impl SteadyVmLoop {
    #[cfg(test)]
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::Lexical => ScenarioId::LexicalLoop,
            Self::DynamicBinding => ScenarioId::DynamicBindingLoop,
            Self::DynamicVariableRead => ScenarioId::DynamicVariableReadLoop,
            Self::DynamicRebinding => ScenarioId::DynamicRebindingLoop,
            Self::DynamicAliasRead => ScenarioId::DynamicAliasReadLoop,
            Self::BufferLocalRead => ScenarioId::BufferLocalReadLoop,
        }
    }

    pub(crate) const fn reads_variable(self) -> bool {
        matches!(
            self,
            Self::DynamicVariableRead | Self::DynamicAliasRead | Self::BufferLocalRead
        )
    }

    pub(crate) const fn uses_dynamic_binding(self) -> bool {
        !matches!(self, Self::Lexical)
    }

    pub(crate) const fn requires_context_fields(self) -> bool {
        matches!(self, Self::DynamicAliasRead | Self::BufferLocalRead)
    }

    pub(crate) const fn is_buffer_local(self) -> bool {
        matches!(self, Self::BufferLocalRead)
    }
}

/// Inner iteration counts for simple first-entry hot loops.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum FirstCallInnerIterations {
    N8K,
    N16K,
    N32K,
    N64K,
}

impl FirstCallInnerIterations {
    pub(crate) const fn count(self) -> u32 {
        match self {
            Self::N8K => 8_192,
            Self::N16K => 16_384,
            Self::N32K => 32_768,
            Self::N64K => 65_536,
        }
    }
}

/// Conditional update counts per inner iteration for branch-heavy first-entry loops.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(VariantArray))]
pub(crate) enum FirstCallBranchCount {
    B64,
    B256,
}

impl FirstCallBranchCount {
    pub(crate) const fn count(self) -> u32 {
        match self {
            Self::B64 => 64,
            Self::B256 => 256,
        }
    }
}

/// First-call fresh-function loops under `harness::scenarios::vm_loop::first_entry`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FirstEntryLoop {
    Simple {
        inner_iterations: FirstCallInnerIterations,
    },
    BranchHeavy {
        branches: FirstCallBranchCount,
    },
}

impl FirstEntryLoop {
    #[cfg(test)]
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::Simple {
                inner_iterations: FirstCallInnerIterations::N8K,
            } => ScenarioId::FirstHotLoop8K,
            Self::Simple {
                inner_iterations: FirstCallInnerIterations::N16K,
            } => ScenarioId::FirstHotLoop16K,
            Self::Simple {
                inner_iterations: FirstCallInnerIterations::N32K,
            } => ScenarioId::FirstHotLoop32K,
            Self::Simple {
                inner_iterations: FirstCallInnerIterations::N64K,
            } => ScenarioId::FirstHotLoop,
            Self::BranchHeavy {
                branches: FirstCallBranchCount::B64,
            } => ScenarioId::FirstBranchLoop64,
            Self::BranchHeavy {
                branches: FirstCallBranchCount::B256,
            } => ScenarioId::FirstBranchLoop256,
        }
    }

    pub(crate) const fn inner_iterations(self) -> u32 {
        match self {
            Self::Simple { inner_iterations } => inner_iterations.count(),
            Self::BranchHeavy { .. } => 4_096,
        }
    }

    pub(crate) const fn branches(self) -> Option<u32> {
        match self {
            Self::Simple { .. } => None,
            Self::BranchHeavy { branches } => Some(branches.count()),
        }
    }
}

/// Closed set of scenarios owned by `harness::scenarios::vm_loop`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VmLoopScenario {
    Steady(SteadyVmLoop),
    FirstEntry(FirstEntryLoop),
}

#[cfg(test)]
impl VmLoopScenario {
    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::Steady(steady) => steady.scenario_id(),
            Self::FirstEntry(first_entry) => first_entry.scenario_id(),
        }
    }
}

/// Nested scenario target: pairs each harness module with its closed sub-enum.
///
/// In test builds, the discriminant enum [`ScenarioHarness`] is generated
/// automatically by `strum::EnumDiscriminants` and pinned 1-to-1 against
/// `harness/scenarios/mod.rs` in `architecture_test`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(EnumDiscriminants))]
#[cfg_attr(
    test,
    strum_discriminants(
        name(ScenarioHarness),
        vis(pub(crate)),
        derive(EnumCount, Hash, IntoStaticStr, VariantArray),
        strum(serialize_all = "snake_case")
    )
)]
pub(crate) enum ScenarioTarget {
    AuditHotPath(AuditHotPathScenario),
    BoundedSearch(BoundedSearchScenario),
    BuiltinCall(BuiltinCallScenario),
    Bytecode,
    EditorWorkload(EditorWorkloadScenario),
    ElispBenchmarks,
    GreenThread(GreenThreadScenario),
    GuiStartup,
    ImagePreview,
    MxTab(MxTabMode),
    OrgJournal(OrgJournalScenario),
    RegexBuffer(RegexBufferScenario),
    RustLsp(RustLspScale),
    ScaleStress(ScaleStressScenario),
    Scrolling(ScrollingScenario),
    SearchShape(SearchShapeScenario),
    SustainedNativeVideo,
    VmLoop(VmLoopScenario),
}

#[cfg(test)]
impl ScenarioHarness {
    pub(crate) fn module_name(self) -> &'static str {
        self.into()
    }
}

#[cfg(test)]
impl ScenarioTarget {
    pub(crate) fn all() -> Vec<Self> {
        let mut all = Vec::new();
        all.extend(
            AuditHotPathScenario::VARIANTS
                .iter()
                .copied()
                .map(Self::AuditHotPath),
        );
        all.extend(
            BoundedSearchScenario::VARIANTS
                .iter()
                .copied()
                .map(Self::BoundedSearch),
        );
        all.extend(
            BuiltinCallScenario::VARIANTS
                .iter()
                .copied()
                .map(Self::BuiltinCall),
        );
        all.push(Self::Bytecode);
        all.extend(
            [
                EditorWorkloadScenario::EditingSimulation,
                EditorWorkloadScenario::Startup,
                EditorWorkloadScenario::SustainedEditing,
                EditorWorkloadScenario::GuiInputLatency,
                EditorWorkloadScenario::OrgEditing,
                EditorWorkloadScenario::OrgEditingHeavy,
                EditorWorkloadScenario::FileOpen,
                EditorWorkloadScenario::ProcessOutput,
                EditorWorkloadScenario::ProcessOutputCarryover,
                EditorWorkloadScenario::LargeFileEditing,
                EditorWorkloadScenario::Indentation,
                EditorWorkloadScenario::LspJsonRpc,
                EditorWorkloadScenario::RegexSearch,
                EditorWorkloadScenario::CjkFontLockPulse,
                EditorWorkloadScenario::CopyModePositionQueries,
                EditorWorkloadScenario::PixelScrollVscroll,
            ]
            .into_iter()
            .map(Self::EditorWorkload),
        );
        all.extend(
            MagitScenario::VARIANTS
                .iter()
                .copied()
                .map(|magit| Self::EditorWorkload(EditorWorkloadScenario::Magit(magit))),
        );
        all.push(Self::ElispBenchmarks);
        all.extend(
            GreenThreadScenario::VARIANTS
                .iter()
                .copied()
                .map(Self::GreenThread),
        );
        all.push(Self::GuiStartup);
        all.push(Self::ImagePreview);
        all.extend(MxTabMode::VARIANTS.iter().copied().map(Self::MxTab));
        all.extend(
            OrgJournalScenario::VARIANTS
                .iter()
                .copied()
                .map(Self::OrgJournal),
        );
        all.extend(
            RegexBufferScenario::VARIANTS
                .iter()
                .copied()
                .map(Self::RegexBuffer),
        );
        all.extend(RustLspScale::VARIANTS.iter().copied().map(Self::RustLsp));
        all.extend(
            ScaleStressScenario::VARIANTS
                .iter()
                .copied()
                .map(Self::ScaleStress),
        );
        all.extend(
            ScrollingScenario::VARIANTS
                .iter()
                .copied()
                .map(Self::Scrolling),
        );
        for &kind in SearchKind::VARIANTS {
            for &direction in SearchDirection::VARIANTS {
                all.push(Self::SearchShape(SearchShapeScenario::new(kind, direction)));
            }
        }
        all.push(Self::SustainedNativeVideo);
        all.extend(
            SteadyVmLoop::VARIANTS
                .iter()
                .copied()
                .map(|steady| Self::VmLoop(VmLoopScenario::Steady(steady))),
        );
        all.extend(
            FirstCallInnerIterations::VARIANTS
                .iter()
                .copied()
                .map(|inner_iterations| {
                    Self::VmLoop(VmLoopScenario::FirstEntry(FirstEntryLoop::Simple {
                        inner_iterations,
                    }))
                }),
        );
        all.extend(
            FirstCallBranchCount::VARIANTS
                .iter()
                .copied()
                .map(|branches| {
                    Self::VmLoop(VmLoopScenario::FirstEntry(FirstEntryLoop::BranchHeavy {
                        branches,
                    }))
                }),
        );
        all
    }

    pub(crate) const fn scenario_id(self) -> ScenarioId {
        match self {
            Self::AuditHotPath(scenario) => scenario.scenario_id(),
            Self::BoundedSearch(scenario) => scenario.scenario_id(),
            Self::BuiltinCall(scenario) => scenario.scenario_id(),
            Self::Bytecode => ScenarioId::BytecodeCallLoop,
            Self::EditorWorkload(scenario) => scenario.scenario_id(),
            Self::ElispBenchmarks => ScenarioId::ElispBenchmarks,
            Self::GreenThread(scenario) => scenario.scenario_id(),
            Self::GuiStartup => ScenarioId::GuiStartup,
            Self::ImagePreview => ScenarioId::ImagePreview,
            Self::MxTab(mode) => mode.scenario_id(),
            Self::OrgJournal(scenario) => scenario.scenario_id(),
            Self::RegexBuffer(scenario) => scenario.scenario_id(),
            Self::RustLsp(scale) => scale.scenario_id(),
            Self::ScaleStress(scenario) => scenario.scenario_id(),
            Self::Scrolling(scenario) => scenario.scenario_id(),
            Self::SearchShape(scenario) => scenario.scenario_id(),
            Self::SustainedNativeVideo => ScenarioId::SustainedNativeVideo,
            Self::VmLoop(scenario) => scenario.scenario_id(),
        }
    }
}

impl ScenarioId {
    /// Typed nested dispatch target owning this workload's preparation,
    /// schema, validation, and measurements.
    pub(crate) const fn target(self) -> ScenarioTarget {
        match self {
            Self::GetFileBufferManyBuffers => {
                ScenarioTarget::AuditHotPath(AuditHotPathScenario::GetFileBufferManyBuffers)
            }
            Self::FindCompositionLongAsciiLine => {
                ScenarioTarget::AuditHotPath(AuditHotPathScenario::FindCompositionLongAsciiLine)
            }
            Self::FindCompositionCombiningRepeat => {
                ScenarioTarget::AuditHotPath(AuditHotPathScenario::FindCompositionCombiningRepeat)
            }
            Self::BoundedSearchEditSmall => {
                ScenarioTarget::BoundedSearch(BoundedSearchScenario::EditSmall)
            }
            Self::BoundedSearchEditLarge => {
                ScenarioTarget::BoundedSearch(BoundedSearchScenario::EditLarge)
            }
            Self::BoundedSearchEditOnly => {
                ScenarioTarget::BoundedSearch(BoundedSearchScenario::EditOnly)
            }
            Self::BoundedSearchNoEdit => {
                ScenarioTarget::BoundedSearch(BoundedSearchScenario::NoEdit)
            }
            Self::BuiltinCallPoint => ScenarioTarget::BuiltinCall(BuiltinCallScenario::Point),
            Self::BuiltinCallStringBytes => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::StringBytes)
            }
            Self::BuiltinCallStringLessp => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::StringLessp)
            }
            Self::BuiltinCallGetTextProperty => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::GetTextProperty)
            }
            Self::BuiltinCallGetTextPropertyHit => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::GetTextPropertyHit)
            }
            Self::BuiltinCallMultibyteStringP => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::MultibyteStringP)
            }
            Self::BuiltinCallCharOrStringP => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::CharOrStringP)
            }
            Self::BuiltinCallMaxChar => ScenarioTarget::BuiltinCall(BuiltinCallScenario::MaxChar),
            Self::BuiltinCallLookupKey => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::LookupKey)
            }
            Self::BuiltinCallOverlayStart => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::OverlayStart)
            }
            Self::BuiltinCallCharTableRange => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::CharTableRange)
            }
            Self::BuiltinCallBoolVectorCountPopulation => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::BoolVectorCountPopulation)
            }
            Self::BuiltinCallBufferLiveP => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::BufferLiveP)
            }
            Self::BuiltinCallFaceAttributeRelativeP => {
                ScenarioTarget::BuiltinCall(BuiltinCallScenario::FaceAttributeRelativeP)
            }
            Self::BytecodeCallLoop => ScenarioTarget::Bytecode,
            Self::EditingSimulation => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::EditingSimulation)
            }
            Self::Startup => ScenarioTarget::EditorWorkload(EditorWorkloadScenario::Startup),
            Self::SustainedEditing => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::SustainedEditing)
            }
            Self::GuiInputLatency => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::GuiInputLatency)
            }
            Self::OrgEditing => ScenarioTarget::EditorWorkload(EditorWorkloadScenario::OrgEditing),
            Self::OrgEditingHeavy => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::OrgEditingHeavy)
            }
            Self::MagitStatus => ScenarioTarget::EditorWorkload(EditorWorkloadScenario::Magit(
                MagitScenario::StatusSource,
            )),
            Self::MagitStatusCompiled => ScenarioTarget::EditorWorkload(
                EditorWorkloadScenario::Magit(MagitScenario::StatusCompiled),
            ),
            Self::MagitStatusHeavy => ScenarioTarget::EditorWorkload(
                EditorWorkloadScenario::Magit(MagitScenario::StatusHeavy),
            ),
            Self::MagitLogDoubling => ScenarioTarget::EditorWorkload(
                EditorWorkloadScenario::Magit(MagitScenario::LogDoubling),
            ),
            Self::FileOpen => ScenarioTarget::EditorWorkload(EditorWorkloadScenario::FileOpen),
            Self::ProcessOutput => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::ProcessOutput)
            }
            Self::ProcessOutputCarryover => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::ProcessOutputCarryover)
            }
            Self::LargeFileEditing => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::LargeFileEditing)
            }
            Self::Indentation => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::Indentation)
            }
            Self::LspJsonRpc => ScenarioTarget::EditorWorkload(EditorWorkloadScenario::LspJsonRpc),
            Self::RegexSearch => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::RegexSearch)
            }
            Self::CjkFontLockPulse => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::CjkFontLockPulse)
            }
            Self::CopyModePositionQueries => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::CopyModePositionQueries)
            }
            Self::PixelScrollVscroll => {
                ScenarioTarget::EditorWorkload(EditorWorkloadScenario::PixelScrollVscroll)
            }
            Self::ElispBenchmarks => ScenarioTarget::ElispBenchmarks,
            Self::GreenThreadYieldPingPong => {
                ScenarioTarget::GreenThread(GreenThreadScenario::Yield)
            }
            Self::GreenThreadMutexHandoffPingPong => {
                ScenarioTarget::GreenThread(GreenThreadScenario::MutexHandoff)
            }
            Self::GuiStartup => ScenarioTarget::GuiStartup,
            Self::ImagePreview => ScenarioTarget::ImagePreview,
            Self::MxTabCompletion => ScenarioTarget::MxTab(MxTabMode::Cold),
            Self::MxTabCompletionSteady => ScenarioTarget::MxTab(MxTabMode::Steady),
            Self::OrgJournalOpen => ScenarioTarget::OrgJournal(OrgJournalScenario::OpenSource),
            Self::OrgJournalOpenCompiled => {
                ScenarioTarget::OrgJournal(OrgJournalScenario::OpenCompiled)
            }
            Self::OrgJournalTyping => ScenarioTarget::OrgJournal(OrgJournalScenario::Typing),
            Self::RustLspTyping => ScenarioTarget::RustLsp(RustLspScale::Standard),
            Self::RustLspTypingHeavy => ScenarioTarget::RustLsp(RustLspScale::Heavy),
            Self::ScaleFoldMotion => ScenarioTarget::ScaleStress(ScaleStressScenario::FoldMotion),
            Self::ScaleFoldMotionPlain => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::FoldMotionPlain)
            }
            Self::ScaleFoldMotionBackward => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::FoldMotionBackward)
            }
            Self::ScaleOverlayButtons => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::OverlayButtons)
            }
            Self::ScaleOverlayButtonsCategory => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::OverlayButtonsCategory)
            }
            Self::ScaleOverlayPropertyChange => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::OverlayPropertyChange)
            }
            Self::ScaleOverlayPropertyChangeFace => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::OverlayPropertyChangeFace)
            }
            Self::ScaleEglotRangeRegion => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::EglotRangeRegion)
            }
            Self::ScaleEglotImenu => ScenarioTarget::ScaleStress(ScaleStressScenario::EglotImenu),
            Self::ScaleOrgElementNotes => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::OrgElementNotes)
            }
            Self::ScaleOrgNewsUpHeading => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::OrgNewsUpHeading)
            }
            Self::ScaleOrgNewsNavigation => {
                ScenarioTarget::ScaleStress(ScaleStressScenario::OrgNewsNavigation)
            }
            Self::ScaleJsonLines => ScenarioTarget::ScaleStress(ScaleStressScenario::JsonLines),
            Self::ScaleDired => ScenarioTarget::ScaleStress(ScaleStressScenario::Dired),
            Self::Scrolling => ScenarioTarget::Scrolling(ScrollingScenario::Standard),
            Self::ScrollingLongLines => ScenarioTarget::Scrolling(ScrollingScenario::LongLines),
            Self::ScrollingLongLinesJitlock => {
                ScenarioTarget::Scrolling(ScrollingScenario::LongLinesJitlock)
            }
            Self::SearchLiteralForward => ScenarioTarget::SearchShape(SearchShapeScenario::new(
                SearchKind::Literal,
                SearchDirection::Forward,
            )),
            Self::SearchLiteralBackward => ScenarioTarget::SearchShape(SearchShapeScenario::new(
                SearchKind::Literal,
                SearchDirection::Backward,
            )),
            Self::SearchRegexpForward => ScenarioTarget::SearchShape(SearchShapeScenario::new(
                SearchKind::Regexp,
                SearchDirection::Forward,
            )),
            Self::SearchRegexpBackward => ScenarioTarget::SearchShape(SearchShapeScenario::new(
                SearchKind::Regexp,
                SearchDirection::Backward,
            )),
            Self::SearchPosixForward => ScenarioTarget::SearchShape(SearchShapeScenario::new(
                SearchKind::Posix,
                SearchDirection::Forward,
            )),
            Self::SearchPosixBackward => ScenarioTarget::SearchShape(SearchShapeScenario::new(
                SearchKind::Posix,
                SearchDirection::Backward,
            )),
            Self::RegexBufferForward => ScenarioTarget::RegexBuffer(RegexBufferScenario::Forward),
            Self::RegexBufferForwardCasefold => {
                ScenarioTarget::RegexBuffer(RegexBufferScenario::ForwardCasefold)
            }
            Self::RegexBufferNumbers => ScenarioTarget::RegexBuffer(RegexBufferScenario::Numbers),
            Self::RegexBufferBackward => ScenarioTarget::RegexBuffer(RegexBufferScenario::Backward),
            Self::RegexBufferLookingAt => {
                ScenarioTarget::RegexBuffer(RegexBufferScenario::LookingAt)
            }
            Self::SustainedNativeVideo => ScenarioTarget::SustainedNativeVideo,
            Self::LexicalLoop => {
                ScenarioTarget::VmLoop(VmLoopScenario::Steady(SteadyVmLoop::Lexical))
            }
            Self::DynamicBindingLoop => {
                ScenarioTarget::VmLoop(VmLoopScenario::Steady(SteadyVmLoop::DynamicBinding))
            }
            Self::DynamicVariableReadLoop => {
                ScenarioTarget::VmLoop(VmLoopScenario::Steady(SteadyVmLoop::DynamicVariableRead))
            }
            Self::DynamicRebindingLoop => {
                ScenarioTarget::VmLoop(VmLoopScenario::Steady(SteadyVmLoop::DynamicRebinding))
            }
            Self::DynamicAliasReadLoop => {
                ScenarioTarget::VmLoop(VmLoopScenario::Steady(SteadyVmLoop::DynamicAliasRead))
            }
            Self::BufferLocalReadLoop => {
                ScenarioTarget::VmLoop(VmLoopScenario::Steady(SteadyVmLoop::BufferLocalRead))
            }
            Self::FirstHotLoop => {
                ScenarioTarget::VmLoop(VmLoopScenario::FirstEntry(FirstEntryLoop::Simple {
                    inner_iterations: FirstCallInnerIterations::N64K,
                }))
            }
            Self::FirstHotLoop8K => {
                ScenarioTarget::VmLoop(VmLoopScenario::FirstEntry(FirstEntryLoop::Simple {
                    inner_iterations: FirstCallInnerIterations::N8K,
                }))
            }
            Self::FirstHotLoop16K => {
                ScenarioTarget::VmLoop(VmLoopScenario::FirstEntry(FirstEntryLoop::Simple {
                    inner_iterations: FirstCallInnerIterations::N16K,
                }))
            }
            Self::FirstHotLoop32K => {
                ScenarioTarget::VmLoop(VmLoopScenario::FirstEntry(FirstEntryLoop::Simple {
                    inner_iterations: FirstCallInnerIterations::N32K,
                }))
            }
            Self::FirstBranchLoop64 => {
                ScenarioTarget::VmLoop(VmLoopScenario::FirstEntry(FirstEntryLoop::BranchHeavy {
                    branches: FirstCallBranchCount::B64,
                }))
            }
            Self::FirstBranchLoop256 => {
                ScenarioTarget::VmLoop(VmLoopScenario::FirstEntry(FirstEntryLoop::BranchHeavy {
                    branches: FirstCallBranchCount::B256,
                }))
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn harness(self) -> ScenarioHarness {
        self.target().into()
    }
}
