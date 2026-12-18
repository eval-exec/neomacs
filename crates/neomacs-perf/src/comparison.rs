//! Two-editor interleaved comparison model, guard validation, evaluation, and runner.

mod evaluate;
mod guard;
mod model;
mod runner;

#[cfg(test)]
pub(crate) use evaluate::evaluate_comparison;
#[cfg(test)]
pub(crate) use model::{COMPARISON_ARTIFACT_SCHEMA_VERSION, ComparisonObservation};
pub use model::{
    ComparisonArtifact, ComparisonInput, ComparisonMetricSummary, ComparisonPairedSample,
    ComparisonRejection, ComparisonReport, ComparisonRequest, ComparisonRun, ComparisonRunOutcome,
    ComparisonRunRole, ComparisonSampleCount, ComparisonVerdict, comparison_schedule,
};
#[cfg(test)]
pub(crate) use runner::comparison_run_from_child;

#[cfg(test)]
#[path = "comparison/tests/comparison_test.rs"]
mod tests;
