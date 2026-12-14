//! Performance suite definitions, policy evaluation, and runner.

mod definitions;
mod evaluate;
mod model;
mod runner;

#[cfg(test)]
pub(crate) use evaluate::{SuiteEvaluationContext, evaluate_suite, evaluate_suite_with_context};
#[cfg(test)]
pub(crate) use model::SUITE_ARTIFACT_SCHEMA_VERSION;
pub use model::{
    InstructionCalibration, NonConvertibleTimingReason, SuiteArtifact, SuiteDrift, SuiteDriftSkip,
    SuiteDriftSkipReason, SuiteGateMetric, SuiteHistoryLink, SuiteId, SuiteRegression, SuiteReport,
    SuiteRequest, SuiteScenario, SuiteScenarioResult, SuiteVerdict,
};
#[cfg(test)]
pub(crate) use runner::read_history_link;

#[cfg(test)]
#[path = "suite/tests/suite_test.rs"]
mod tests;
