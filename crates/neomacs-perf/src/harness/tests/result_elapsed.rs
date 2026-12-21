// Test-only artifact timing helper, kept out of the harness engine.
use super::ScenarioResult;

impl ScenarioResult {
    pub(super) const fn elapsed_us(&self) -> u64 {
        match self {
            Self::RustLspTyping(result) => result.elapsed_us,
            Self::MxTabCompletion(result) => result.elapsed_us,
            Self::MxTabCompletionSteady(result) => result.base.elapsed_us,
            Self::Scrolling(result) => result.elapsed_us,
            Self::BytecodeCallLoop(result) => result.elapsed_us,
            Self::GreenPingPong(result) => result.elapsed_us(),
            Self::VmLoop(result) => result.elapsed_us(),
            Self::BuiltinCall(result) => result.elapsed_us(),
            Self::SearchShape(result) => result.elapsed_us(),
            Self::FirstHotLoop(result) => result.elapsed_us(),
            Self::AuditHotPath(result) => result.elapsed_us(),
            Self::BoundedSearch(result) => result.elapsed_us(),
            Self::ElispBenchmarks(result) => result.elapsed_us,
            Self::EditorWorkload(result) => result.elapsed_us,
            Self::OrgJournalOpen(result) => result.elapsed_us,
            Self::ImagePreview(result) => result.elapsed_us,
            Self::SustainedNativeVideo(result) => result.elapsed_cpu_us,
        }
    }
}
