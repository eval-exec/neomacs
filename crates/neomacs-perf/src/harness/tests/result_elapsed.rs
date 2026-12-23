// Test-only artifact timing helper, kept out of the harness engine.
use super::ScenarioResult;

impl ScenarioResult {
    pub(super) const fn elapsed_us(&self) -> u64 {
        match self {
            Self::RustLspTyping(_, result) => result.elapsed_us,
            Self::MxTabCompletion(result) => result.elapsed_us,
            Self::MxTabCompletionSteady(result) => result.base.elapsed_us,
            Self::Scrolling(_, result) => result.elapsed_us,
            Self::BytecodeCallLoop(result) => result.elapsed_us,
            Self::GreenThread(_, result) => result.elapsed_us(),
            Self::VmLoop(_, result) => result.elapsed_us(),
            Self::BuiltinCall(_, result) => result.elapsed_us(),
            Self::SearchShape(_, result) => result.elapsed_us(),
            Self::RegexBuffer(_, result) => result.elapsed_us(),
            Self::FirstHotLoop(_, result) => result.elapsed_us(),
            Self::AuditHotPath(_, result) => result.elapsed_us(),
            Self::BoundedSearch(_, result) => result.elapsed_us(),
            Self::ElispBenchmarks(result) => result.elapsed_us,
            Self::ScaleStress(_, result) => result.elapsed_us,
            Self::EditorWorkload(_, result) => result.elapsed_us,
            Self::OrgJournal(_, result) => result.elapsed_us,
            Self::GuiStartup(result) => result.elapsed_us(),
            Self::ImagePreview(result) => result.elapsed_us,
            Self::SustainedNativeVideo(result) => result.elapsed_cpu_us,
        }
    }
}
