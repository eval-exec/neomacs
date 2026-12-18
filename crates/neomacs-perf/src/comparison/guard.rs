//! Guard environment and baseline-manifest provenance validation for comparisons.

use std::collections::BTreeMap;
use std::path::Path;

use crate::{EditorProvenance, MetricName, PortableDumpProvenance};

use super::model::{ComparisonInput, ComparisonRequest, ComparisonRun, ComparisonRunRole};

pub(super) fn validate_guard_run_environment(
    expected: &crate::VerifiedBaselineManifest,
    input: &ComparisonInput,
    run: &ComparisonRun,
) -> Result<(), String> {
    let overrides = match run.role {
        ComparisonRunRole::Baseline => &input.baseline_execution_overrides,
        ComparisonRunRole::Candidate => &input.candidate_execution_overrides,
    };
    if *overrides != crate::ExecutionOverrides::default() {
        return Err(format!(
            "manifest-pinned guard {:?} run forbids execution overrides (manifest={}): {:?}",
            run.role,
            expected.manifest_path.display(),
            overrides
        ));
    }
    if input.primary_metric == MetricName::Instructions
        && input.counters != Some(crate::CounterScope::EditLoop)
    {
        return Err(format!(
            "manifest-pinned instruction guard requires counter scope EditLoop (manifest={}), got {:?}",
            expected.manifest_path.display(),
            input.counters
        ));
    }
    if !input.candidate_editor.is_absolute() {
        return Err(format!(
            "manifest-pinned guard requires canonical absolute candidate executable path (manifest={}), got {}",
            expected.manifest_path.display(),
            input.candidate_editor.display()
        ));
    }
    match &input.guard_tools {
        None => {
            return Err(format!(
                "manifest-pinned guard requires resolved canonical host tools (`perf`, and `taskset` when --cpu is set) (manifest={})",
                expected.manifest_path.display()
            ));
        }
        Some(tools) => {
            if !tools.perf_path.is_absolute() {
                return Err(format!(
                    "manifest-pinned guard requires canonical absolute `perf` path, got {} (manifest={})",
                    tools.perf_path.display(),
                    expected.manifest_path.display()
                ));
            }
            if input.machine.cpu.is_some() {
                match &tools.taskset_path {
                    Some(path) if path.is_absolute() => {}
                    Some(path) => {
                        return Err(format!(
                            "manifest-pinned guard requires canonical absolute `taskset` path when --cpu is set, got {} (manifest={})",
                            path.display(),
                            expected.manifest_path.display()
                        ));
                    }
                    None => {
                        return Err(format!(
                            "manifest-pinned guard requires resolved `taskset` path when --cpu is set (manifest={})",
                            expected.manifest_path.display()
                        ));
                    }
                }
            }
        }
    }
    let Some(actual_env) = &run.passthrough_environment else {
        return Err(format!(
            "manifest-pinned guard {:?} run is missing full passthrough_environment provenance (manifest={})",
            run.role,
            expected.manifest_path.display()
        ));
    };
    let expected_env: BTreeMap<String, String> = ComparisonRequest::guard_constructed_environment()
        .into_iter()
        .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
        .collect();
    if *actual_env != expected_env {
        let unexpected = actual_env
            .iter()
            .filter(|(k, v)| expected_env.get(*k) != Some(*v))
            .map(|(k, v)| format!("{k}={v:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "manifest-pinned guard {:?} run environment differs from closed guard contract (manifest={}): unexpected [{}]",
            run.role,
            expected.manifest_path.display(),
            unexpected
        ));
    }
    Ok(())
}

pub(super) fn validate_candidate_guard_provenance(
    expected: &crate::VerifiedBaselineManifest,
    configured_candidate_editor: &Path,
    actual: &EditorProvenance,
) -> Result<(), String> {
    if !configured_candidate_editor.is_absolute() {
        return Err(format!(
            "manifest-pinned guard candidate executable must use a canonical absolute path (manifest={}, configured={})",
            expected.manifest_path.display(),
            configured_candidate_editor.display(),
        ));
    }
    let expected_candidate_path = configured_candidate_editor.to_string_lossy();
    if actual.path != expected_candidate_path {
        return Err(format!(
            "candidate observed canonical executable path mismatch (manifest={}): expected {}, observed {}",
            expected.manifest_path.display(),
            expected_candidate_path,
            actual.path,
        ));
    }
    Ok(())
}

pub(super) fn validate_baseline_manifest_provenance(
    expected: &crate::VerifiedBaselineManifest,
    configured_baseline_editor: &Path,
    actual: &EditorProvenance,
) -> Result<(), String> {
    if !expected.binary_path.is_absolute() || !configured_baseline_editor.is_absolute() {
        return Err(format!(
            "manifest-pinned baseline executable must use a canonical absolute path (manifest={}, configured={}, verified={})",
            expected.manifest_path.display(),
            configured_baseline_editor.display(),
            expected.binary_path.display(),
        ));
    }
    if configured_baseline_editor != expected.binary_path {
        return Err(format!(
            "baseline editor path mismatch against manifest {}: expected {}, configured {}",
            expected.manifest_path.display(),
            expected.binary_path.display(),
            configured_baseline_editor.display(),
        ));
    }
    let expected_binary_path = expected.binary_path.to_string_lossy();
    if actual.path != expected_binary_path {
        return Err(format!(
            "baseline observed canonical executable path mismatch against manifest {}: expected {}, observed {}",
            expected.manifest_path.display(),
            expected_binary_path,
            actual.path,
        ));
    }
    if actual.executable_sha256 != expected.binary_sha256
        || actual.executable_size_bytes != expected.binary_size_bytes
    {
        return Err(format!(
            "baseline executable provenance mismatch against manifest {}: expected sha256={} ({} B), observed sha256={} ({} B)",
            expected.manifest_path.display(),
            expected.binary_sha256,
            expected.binary_size_bytes,
            actual.executable_sha256,
            actual.executable_size_bytes,
        ));
    }
    match &actual.portable_dump {
        PortableDumpProvenance::Loaded {
            path,
            sha256,
            size_bytes,
        } => {
            if *sha256 != expected.pdump_sha256 || *size_bytes != expected.pdump_size_bytes {
                return Err(format!(
                    "baseline loaded portable dump `{path}` does not match manifest {}: expected sha256={} ({} B), observed sha256={} ({} B)",
                    expected.manifest_path.display(),
                    expected.pdump_sha256,
                    expected.pdump_size_bytes,
                    sha256,
                    size_bytes,
                ));
            }
            Ok(())
        }
        other => Err(format!(
            "baseline run did not load verified portable dump from manifest {}: observed portable_dump={other:?}",
            expected.manifest_path.display(),
        )),
    }
}

pub(super) fn extract_execution_environment(
    passthrough: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    passthrough
        .iter()
        .filter(|(name, _)| {
            matches!(
                name.as_str(),
                "NEOVM_JIT" | "NEOVM_JIT_OSR" | "NEOVM_JIT_THRESHOLD" | "NEOVM_JIT_LOOP_HEAT"
            )
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}
