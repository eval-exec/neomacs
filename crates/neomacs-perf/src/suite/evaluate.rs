//! Pure suite verdict, regression-budget, and drift-ratchet evaluation.

use std::path::Path;

use crate::CounterScope;

use super::model::{
    SuiteArtifact, SuiteDrift, SuiteDriftSkip, SuiteDriftSkipReason, SuiteId, SuiteRegression,
    SuiteScenarioResult, SuiteVerdict,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct SuiteEvaluationContext<'a> {
    pub(crate) suite: SuiteId,
    pub(crate) baseline_editor: &'a Path,
    pub(crate) counters: Option<CounterScope>,
}

impl SuiteScenarioResult {
    /// Percentage change evaluated by the suite gate: prefers `gate_summary`
    /// when present (verifying its metric matches `gate_metric.metric_for`),
    /// falling back to `percent_change` for legacy or minimal fixtures.
    /// Rejects non-finite values so `NaN` / `Infinity` never silently passes.
    pub(crate) fn effective_percent_change(&self) -> Option<f64> {
        let value = match &self.gate_summary {
            Some(summary) => {
                if summary.metric != self.gate_metric.metric_for(self.scenario) {
                    return None;
                }
                summary.percent_change
            }
            None => self.percent_change?,
        };
        value.is_finite().then_some(value)
    }

    fn has_valid_gate_budgets(&self) -> bool {
        if !self.gate_metric.is_gating() {
            return true;
        }
        if !self.maximum_regression_percent.is_finite() || self.maximum_regression_percent <= 0.0 {
            return false;
        }
        if let Some(drift) = self.maximum_drift_percent
            && (!drift.is_finite() || drift <= 0.0)
        {
            return false;
        }
        true
    }
}

#[cfg(test)]
pub(crate) fn evaluate_suite(
    scenarios: &[SuiteScenarioResult],
    previous: Option<&SuiteArtifact>,
) -> SuiteVerdict {
    evaluate_suite_with_context(scenarios, previous, None).0
}

pub(crate) fn evaluate_suite_with_context(
    scenarios: &[SuiteScenarioResult],
    previous: Option<&SuiteArtifact>,
    context: Option<SuiteEvaluationContext<'_>>,
) -> (SuiteVerdict, Vec<SuiteDriftSkip>) {
    // Fail closed on any rejected/missing/non-finite observation OR any
    // non-finite/non-positive gating budget (including NaN/Infinity).
    // NonGatingReport rows still fail here on correctness/infra rejection.
    let rejected = scenarios
        .iter()
        .filter(|scenario| {
            scenario.effective_percent_change().is_none() || !scenario.has_valid_gate_budgets()
        })
        .map(|scenario| scenario.scenario)
        .collect::<Vec<_>>();
    if !rejected.is_empty() {
        return (
            SuiteVerdict::Rejected {
                scenarios: rejected,
            },
            Vec::new(),
        );
    }
    let regressions = scenarios
        .iter()
        .filter(|scenario| scenario.gate_metric.is_gating())
        .filter_map(|scenario| {
            let percent_change = scenario.effective_percent_change()?;
            (percent_change > scenario.maximum_regression_percent).then_some(SuiteRegression {
                scenario: scenario.scenario,
                maximum_regression_percent: scenario.maximum_regression_percent,
                actual_regression_percent: percent_change,
            })
        })
        .collect::<Vec<_>>();
    if !regressions.is_empty() {
        return (SuiteVerdict::Regressed { regressions }, Vec::new());
    }
    // Only now consider drift: a row already over its own budget is reported as
    // a regression rather than as history. Verify full lineage compatibility
    // (suite, baseline_editor, counters, gate_metric, iterations, valid value)
    // and record every skipped drift check explicitly so stale/mismatched
    // history can never silently disarm the ratchet.
    let mut drifts = Vec::new();
    let mut skipped = Vec::new();
    if let Some(previous) = previous {
        for scenario in scenarios {
            if !scenario.gate_metric.is_gating() {
                continue;
            }
            let Some(maximum_drift_percent) = scenario.maximum_drift_percent else {
                continue;
            };
            let Some(current) = scenario.effective_percent_change() else {
                continue;
            };
            if let Some(ctx) = context {
                if previous.suite != ctx.suite {
                    skipped.push(SuiteDriftSkip {
                        scenario: scenario.scenario,
                        reason: SuiteDriftSkipReason::SuiteChanged,
                    });
                    continue;
                }
                if previous.baseline_editor != ctx.baseline_editor {
                    skipped.push(SuiteDriftSkip {
                        scenario: scenario.scenario,
                        reason: SuiteDriftSkipReason::BaselineEditorChanged,
                    });
                    continue;
                }
                if previous.counters != ctx.counters {
                    skipped.push(SuiteDriftSkip {
                        scenario: scenario.scenario,
                        reason: SuiteDriftSkipReason::CounterScopeChanged,
                    });
                    continue;
                }
            }
            let Some(earlier) = previous
                .scenarios
                .iter()
                .find(|earlier| earlier.scenario == scenario.scenario)
            else {
                skipped.push(SuiteDriftSkip {
                    scenario: scenario.scenario,
                    reason: SuiteDriftSkipReason::PreviousRowMissing,
                });
                continue;
            };
            if earlier.gate_metric != scenario.gate_metric {
                skipped.push(SuiteDriftSkip {
                    scenario: scenario.scenario,
                    reason: SuiteDriftSkipReason::GateMetricChanged,
                });
                continue;
            }
            if earlier.iterations != scenario.iterations {
                skipped.push(SuiteDriftSkip {
                    scenario: scenario.scenario,
                    reason: SuiteDriftSkipReason::IterationsChanged,
                });
                continue;
            }
            let Some(before) = earlier.effective_percent_change() else {
                skipped.push(SuiteDriftSkip {
                    scenario: scenario.scenario,
                    reason: SuiteDriftSkipReason::PreviousValueInvalid,
                });
                continue;
            };
            let drift_percent = current - before;
            if drift_percent > maximum_drift_percent {
                drifts.push(SuiteDrift {
                    scenario: scenario.scenario,
                    previous_percent_change: before,
                    current_percent_change: current,
                    drift_percent,
                    maximum_drift_percent,
                });
            }
        }
    }
    let verdict = if drifts.is_empty() {
        SuiteVerdict::Passed
    } else {
        SuiteVerdict::Drifted { drifts }
    };
    (verdict, skipped)
}
