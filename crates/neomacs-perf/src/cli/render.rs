//! Human-readable formatting for comparison and suite CLI reports.

fn format_metric_value(value: f64, small_scale: bool) -> String {
    if small_scale {
        format!("{value:.6}")
    } else {
        format!("{value:.3}")
    }
}

fn format_metric_delta(
    summary: &crate::ComparisonMetricSummary,
    iterations: Option<u32>,
) -> String {
    let small_scale = summary.baseline_median.abs() < 1.0 || summary.candidate_median.abs() < 1.0;
    let per_op = match (summary.metric, iterations) {
        (crate::MetricName::Instructions, Some(iters)) if iters > 0 => format!(
            " ({:.1}/op -> {:.1}/op)",
            summary.baseline_median / f64::from(iters),
            summary.candidate_median / f64::from(iters)
        ),
        _ => String::new(),
    };
    format!(
        "{:?} baseline={} ± {} MAD candidate={} ± {} MAD {:?}{} ({:+.2}%)",
        summary.metric,
        format_metric_value(summary.baseline_median, small_scale),
        format_metric_value(summary.baseline_median_absolute_deviation, small_scale),
        format_metric_value(summary.candidate_median, small_scale),
        format_metric_value(summary.candidate_median_absolute_deviation, small_scale),
        summary.unit,
        per_op,
        summary.percent_change,
    )
}

pub(crate) fn format_comparison_summary_lines(
    summary: &crate::ComparisonMetricSummary,
    context_metrics: &[crate::ComparisonMetricSummary],
    iterations: u32,
) -> Vec<String> {
    let mut lines = vec![
        "verdict    = valid".to_string(),
        format!(
            "gate       = {}",
            format_metric_delta(summary, Some(iterations))
        ),
        format!(
            "baseline   = {:.3} ± {:.3} MAD {:?}",
            summary.baseline_median, summary.baseline_median_absolute_deviation, summary.unit
        ),
        format!(
            "candidate  = {:.3} ± {:.3} MAD {:?}",
            summary.candidate_median, summary.candidate_median_absolute_deviation, summary.unit
        ),
        format!("change     = {:+.2}%", summary.percent_change),
        format!(
            "pairs      = {}",
            summary
                .paired_samples
                .iter()
                .map(|pair| format!("{}:{:+.2}%", pair.sample_index, pair.percent_change))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    ];
    for context in context_metrics {
        lines.push(format!(
            "context    = [non-gating] {}",
            format_metric_delta(context, Some(iterations))
        ));
    }
    lines
}

fn sample_span_percent(summary: &crate::ComparisonMetricSummary) -> Option<f64> {
    let mut min_val = f64::INFINITY;
    let mut max_val = f64::NEG_INFINITY;
    for &v in summary
        .baseline_samples
        .iter()
        .chain(summary.candidate_samples.iter())
    {
        if !v.is_finite() || v <= 0.0 {
            return None;
        }
        if v < min_val {
            min_val = v;
        }
        if v > max_val {
            max_val = v;
        }
    }
    if min_val.is_finite() && max_val.is_finite() && min_val > 0.0 {
        Some((max_val - min_val) / min_val * 100.0)
    } else {
        None
    }
}

pub(crate) fn format_suite_row_summary(row: &crate::SuiteScenarioResult) -> String {
    let non_convertible = row
        .non_convertible_reason
        .map(|reason| format!(" [non-convertible: {reason}]"))
        .unwrap_or_default();
    let gate_part = if row.gate_metric == crate::SuiteGateMetric::NonGatingReport {
        let label = row
            .non_convertible_reason
            .map(|reason| format!("non-gating: {reason}"))
            .unwrap_or_else(|| "non-gating".to_string());
        match (&row.gate_summary, row.percent_change) {
            (Some(summary), _) => {
                let span = sample_span_percent(summary)
                    .map(|s| format!(" span={s:.1}%"))
                    .unwrap_or_default();
                format!(
                    "REPORT [{label}] [{}{span}]",
                    format_metric_delta(summary, row.iterations)
                )
            }
            (None, Some(change)) => format!(
                "REPORT [{label}] [{:?} {:+.2}%]",
                row.gate_metric.metric_for(row.scenario),
                change
            ),
            (None, None) => format!(
                "REPORT [{label}] [{:?} REJECTED]",
                row.gate_metric.metric_for(row.scenario)
            ),
        }
    } else {
        match (&row.gate_summary, row.percent_change) {
            (Some(summary), _) => format!(
                "GATE [{}] (budget {:+.2}%){}",
                format_metric_delta(summary, row.iterations),
                row.maximum_regression_percent,
                non_convertible
            ),
            (None, Some(change)) => format!(
                "GATE [{:?} {:+.2}%] (budget {:+.2}%){}",
                row.gate_metric.metric_for(row.scenario),
                change,
                row.maximum_regression_percent,
                non_convertible
            ),
            (None, None) => format!(
                "GATE [{:?} REJECTED] (budget {:+.2}%){}",
                row.gate_metric.metric_for(row.scenario),
                row.maximum_regression_percent,
                non_convertible
            ),
        }
    };
    if row.context_metrics.is_empty() {
        return format!("row {}: {}", row.scenario, gate_part);
    }
    let contexts = row
        .context_metrics
        .iter()
        .map(|summary| format_metric_delta(summary, row.iterations))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "row {}: {} | CONTEXT [non-gating]: {}",
        row.scenario, gate_part, contexts
    )
}
