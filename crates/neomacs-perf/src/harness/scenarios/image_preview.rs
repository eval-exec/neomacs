//! GUI scaled-image preview: display generated multi-megapixel images at a
//! window-constrained size, one cold decode per operation.
//!
//! Models `dired-preview-mode` / `image-mode`: each operation clears the image
//! cache, loads one image with `:max-width`/`:max-height` from the selected
//! window, waits until the decoder has resolved the scaled extent, and checks
//! that the texture entered the image cache.  The fixture images are
//! synthesized by `neomacs-infra::generated_images` during preparation — no
//! encoded image files live in the repository — and cover both the streamed
//! banded path (`>= BANDING_MIN_PIXELS` 8K/4K PNG/JPEG) and the sub-threshold
//! whole-image resize path.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use neomacs_infra::generated_images::{
    GeneratedImageFormat, GeneratedImageSpec, write_generated_image,
};
use neomacs_melpa_test_support::MelpaSandbox;
use serde::{Deserialize, Serialize};

use crate::harness::{
    CorrectnessMismatch, EditorProvenance, HostProvenance, Measurement, MetricName, MetricUnit,
    PreparedScenario, PreparedWorkload, RunRequest, SCENARIO_RESULT_SCHEMA_VERSION, ScenarioId,
    ScenarioOutcome, ScenarioStatus, collect_editor_provenance_with_environment,
    collect_host_provenance, deserialize_optional_error, mismatch, prepare_gui_runtime_directory,
    require_positive_phase, scenario_outcome, sha256_file,
};

/// Images prepared for every run, in preview order.
///
/// Three size classes cross the renderer's banding threshold: 8K and 4K files
/// take the streamed row-wise decode + fixed-point `RasterTarget` scale, while
/// 1080p files take the whole-image decode path (which now resamples through
/// the same fixed-point target).  Both PNG and baseline JPEG are represented in
/// each class.
pub(crate) const PREVIEW_IMAGES: &[PreviewImageSpec] = &[
    PreviewImageSpec {
        name: "photo-8k.png",
        width: 7680,
        height: 4320,
        format: GeneratedImageFormat::Png,
        seed: 0x4B00_0005,
    },
    PreviewImageSpec {
        name: "photo-8k.jpg",
        width: 7680,
        height: 4320,
        format: GeneratedImageFormat::JpegBaseline,
        seed: 0x4B00_0006,
    },
    PreviewImageSpec {
        name: "photo-4k.png",
        width: 3840,
        height: 2160,
        format: GeneratedImageFormat::Png,
        seed: 0x4B00_0001,
    },
    PreviewImageSpec {
        name: "photo-4k.jpg",
        width: 3840,
        height: 2160,
        format: GeneratedImageFormat::JpegBaseline,
        seed: 0x4B00_0002,
    },
    PreviewImageSpec {
        name: "photo-1080p.png",
        width: 1920,
        height: 1080,
        format: GeneratedImageFormat::Png,
        seed: 0x4B00_0003,
    },
    PreviewImageSpec {
        name: "photo-1080p.jpg",
        width: 1920,
        height: 1080,
        format: GeneratedImageFormat::JpegBaseline,
        seed: 0x4B00_0004,
    },
];

#[derive(Clone, Copy, Debug)]
pub(crate) struct PreviewImageSpec {
    pub(crate) name: &'static str,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: GeneratedImageFormat,
    pub(crate) seed: u32,
}

impl PreviewImageSpec {
    fn generated_spec(self) -> GeneratedImageSpec {
        GeneratedImageSpec::new(self.width, self.height, self.format).with_seed(self.seed)
    }
}

pub(crate) fn prepare(
    workspace_root: &Path,
    request: &RunRequest,
    run_directory: &Path,
) -> Result<PreparedScenario, String> {
    let sandbox = MelpaSandbox::new(&format!("perf-{}", request.scenario))?;
    let editor = collect_editor_provenance_with_environment(
        request.editor(),
        &sandbox,
        request.benchmark_environment(),
    )?;
    let fixture_source = workspace_root.join("crates/neomacs-perf/fixtures/image-preview.el");
    if !fixture_source.is_file() {
        return Err(format!(
            "missing committed performance fixture {}",
            fixture_source.display()
        ));
    }
    let fixture = run_directory.join("image-preview.el");
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
    )]
    fs::copy(&fixture_source, &fixture).map_err(|error| {
        format!(
            "failed to copy performance fixture {} to {}: {error}",
            fixture_source.display(),
            fixture.display()
        )
    })?;

    let image_directory = run_directory.to_path_buf();
    let mut images = Vec::with_capacity(PREVIEW_IMAGES.len());
    let mut manifest_images = Vec::with_capacity(PREVIEW_IMAGES.len());
    let mut provenance_images = Vec::with_capacity(PREVIEW_IMAGES.len());
    for spec in PREVIEW_IMAGES {
        let path = image_directory.join(spec.name);
        let summary = write_generated_image(&path, spec.generated_spec()).map_err(|error| {
            format!(
                "failed to generate performance image {}: {error}",
                path.display()
            )
        })?;
        manifest_images.push(ManifestImage {
            file: spec.name.to_owned(),
            image_type: spec.format.emacs_type().to_owned(),
            width: summary.width,
            height: summary.height,
        });
        provenance_images.push(GeneratedImageProvenance {
            name: spec.name.to_owned(),
            format: spec.format.name().to_owned(),
            width: summary.width,
            height: summary.height,
            size_bytes: summary.size_bytes,
            sha256: summary.sha256,
        });
        images.push(path);
    }
    let manifest = run_directory.join("images.json");
    let manifest_body = serde_json::to_vec_pretty(&Manifest {
        images: manifest_images,
    })
    .map_err(|error| format!("failed to serialize generated-image manifest: {error}"))?;
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: writes generated image manifest for a perf scenario; not a published artifact."
    )]
    fs::write(&manifest, manifest_body).map_err(|error| {
        format!(
            "failed to write generated-image manifest {}: {error}",
            manifest.display()
        )
    })?;

    let provenance = run_directory.join("input-provenance.json");
    let provenance_manifest = ImagePreviewInputProvenanceManifest {
        editor,
        host: collect_host_provenance(request.machine_policy()),
        scenario: request.scenario,
        workload_fixture_sha256: sha256_file(&fixture_source)?,
        images: provenance_images,
        environment_policy: "closed-v1",
        passthrough_environment: request
            .benchmark_environment()
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.to_string_lossy().into_owned()))
            .collect(),
    };
    let provenance_json = serde_json::to_vec_pretty(&provenance_manifest)
        .map_err(|error| format!("failed to serialize input provenance: {error}"))?;
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: writes the run's provenance sidecar; not a published artifact."
    )]
    fs::write(&provenance, provenance_json).map_err(|error| {
        format!(
            "failed to write input provenance {}: {error}",
            provenance.display()
        )
    })?;

    Ok(PreparedScenario {
        fixture,
        provenance,
        result: run_directory.join("scenario-result.json"),
        sentinel: run_directory.join("completed"),
        terminal_bytes: run_directory.join("terminal.ansi"),
        gui_app_log: run_directory.join("gui-app.log"),
        gui_weston_log: run_directory.join("weston.log"),
        gui_runtime_directory: prepare_gui_runtime_directory(workspace_root)?,
        sandbox,
        workload: PreparedWorkload::ImagePreview {
            image_directory,
            manifest,
            images,
        },
    })
}

#[derive(Serialize)]
struct Manifest {
    images: Vec<ManifestImage>,
}

#[derive(Serialize)]
struct ManifestImage {
    file: String,
    #[serde(rename = "type")]
    image_type: String,
    width: u32,
    height: u32,
}

#[derive(Serialize)]
struct GeneratedImageProvenance {
    name: String,
    format: String,
    width: u32,
    height: u32,
    size_bytes: u64,
    sha256: String,
}

#[derive(Serialize)]
struct ImagePreviewInputProvenanceManifest<'a> {
    editor: EditorProvenance,
    host: HostProvenance,
    scenario: ScenarioId,
    workload_fixture_sha256: String,
    images: Vec<GeneratedImageProvenance>,
    environment_policy: &'a str,
    passthrough_environment: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "ImagePreviewResultWire")]
pub(crate) struct ImagePreviewResult {
    schema_version: u32,
    scenario: ScenarioId,
    outcome: ScenarioOutcome,
    iterations: u32,
    /// Read by the harness's `#[cfg(test)]` elapsed-time helper.
    pub(crate) elapsed_us: u64,
    elapsed_wall_us: u64,
    operation_count: u64,
    warmup_us: u64,
    window_width: u32,
    window_height: u32,
    preview_latency_samples_us: Vec<u64>,
    preview_cpu_samples_us: Vec<u64>,
    decoded_widths: Vec<u32>,
    decoded_heights: Vec<u32>,
    cache_accounting_verified: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImagePreviewResultWire {
    schema_version: u32,
    scenario: ScenarioId,
    status: ScenarioStatus,
    iterations: u32,
    elapsed_us: u64,
    elapsed_wall_us: u64,
    operation_count: u64,
    warmup_us: u64,
    window_width: u32,
    window_height: u32,
    preview_latency_samples_us: Vec<u64>,
    preview_cpu_samples_us: Vec<u64>,
    decoded_widths: Vec<u32>,
    decoded_heights: Vec<u32>,
    cache_accounting_verified: bool,
    #[serde(deserialize_with = "deserialize_optional_error", rename = "error")]
    error: Option<String>,
}

impl TryFrom<ImagePreviewResultWire> for ImagePreviewResult {
    type Error = String;

    fn try_from(wire: ImagePreviewResultWire) -> Result<Self, Self::Error> {
        Ok(Self {
            schema_version: wire.schema_version,
            scenario: wire.scenario,
            outcome: scenario_outcome(wire.status, wire.error)?,
            iterations: wire.iterations,
            elapsed_us: wire.elapsed_us,
            elapsed_wall_us: wire.elapsed_wall_us,
            operation_count: wire.operation_count,
            warmup_us: wire.warmup_us,
            window_width: wire.window_width,
            window_height: wire.window_height,
            preview_latency_samples_us: wire.preview_latency_samples_us,
            preview_cpu_samples_us: wire.preview_cpu_samples_us,
            decoded_widths: wire.decoded_widths,
            decoded_heights: wire.decoded_heights,
            cache_accounting_verified: wire.cache_accounting_verified,
        })
    }
}

pub(crate) fn validate_image_preview_result(
    request: &RunRequest,
    result: &ImagePreviewResult,
) -> Vec<CorrectnessMismatch> {
    let mut mismatches = Vec::new();
    mismatch(
        &mut mismatches,
        "scenario-result-schema",
        SCENARIO_RESULT_SCHEMA_VERSION,
        result.schema_version,
    );
    mismatch(
        &mut mismatches,
        "scenario-id",
        request.scenario.workload_str(),
        result.scenario.as_str(),
    );
    mismatch(
        &mut mismatches,
        "scenario-outcome",
        &ScenarioOutcome::Ok,
        &result.outcome,
    );
    if !matches!(request.frontend(), crate::Frontend::Gui { .. }) {
        mismatches.push(CorrectnessMismatch {
            invariant: "frontend".to_string(),
            expected: "gui".to_string(),
            actual: request.frontend().as_str().to_string(),
        });
    }
    mismatch(
        &mut mismatches,
        "iterations",
        request.iterations.get(),
        result.iterations,
    );
    mismatch(
        &mut mismatches,
        "operation-count",
        u64::from(request.iterations.get()),
        result.operation_count,
    );
    require_positive_phase(&mut mismatches, "elapsed-time", result.elapsed_us);
    require_positive_phase(&mut mismatches, "elapsed-wall-time", result.elapsed_wall_us);
    require_positive_phase(&mut mismatches, "warmup-time", result.warmup_us);
    if result.window_width == 0 || result.window_height == 0 {
        mismatches.push(CorrectnessMismatch {
            invariant: "window-extent".to_string(),
            expected: "positive".to_string(),
            actual: format!("{}x{}", result.window_width, result.window_height),
        });
    }
    let expected_samples = request.iterations.get() as usize;
    for (invariant, len) in [
        (
            "latency-sample-count",
            result.preview_latency_samples_us.len(),
        ),
        ("cpu-sample-count", result.preview_cpu_samples_us.len()),
        ("decoded-width-count", result.decoded_widths.len()),
        ("decoded-height-count", result.decoded_heights.len()),
    ] {
        if len != expected_samples {
            mismatches.push(CorrectnessMismatch {
                invariant: invariant.to_string(),
                expected: expected_samples.to_string(),
                actual: len.to_string(),
            });
        }
    }
    if result.preview_latency_samples_us.contains(&0) {
        mismatches.push(CorrectnessMismatch {
            invariant: "latency-samples".to_string(),
            expected: "all positive".to_string(),
            actual: "contains zero".to_string(),
        });
    }
    if result.preview_cpu_samples_us.contains(&0) {
        mismatches.push(CorrectnessMismatch {
            invariant: "cpu-samples".to_string(),
            expected: "all positive".to_string(),
            actual: "contains zero".to_string(),
        });
    }
    for (index, (&width, &height)) in result
        .decoded_widths
        .iter()
        .zip(&result.decoded_heights)
        .enumerate()
    {
        if width == 0 || height == 0 || width > result.window_width || height > result.window_height
        {
            mismatches.push(CorrectnessMismatch {
                invariant: "decoded-extent".to_string(),
                expected: format!(
                    "positive and within the {}x{} window",
                    result.window_width, result.window_height
                ),
                actual: format!("iteration {index}: {width}x{height}"),
            });
        }
    }
    mismatch(
        &mut mismatches,
        "cache-accounting-verified",
        true,
        result.cache_accounting_verified,
    );
    mismatches
}

pub(crate) fn valid_image_preview_measurements(
    result: &ImagePreviewResult,
    wall_elapsed_us: u128,
) -> Vec<Measurement> {
    vec![
        Measurement {
            name: MetricName::ProcessWallTime,
            value: wall_elapsed_us as f64,
            unit: MetricUnit::Microseconds,
        },
        Measurement {
            name: MetricName::WorkloadCpuTime,
            value: result.elapsed_us as f64,
            unit: MetricUnit::Microseconds,
        },
        Measurement {
            name: MetricName::WorkloadWallTime,
            value: result.elapsed_wall_us as f64,
            unit: MetricUnit::Microseconds,
        },
        Measurement {
            name: MetricName::PerOperationCpuTime,
            value: result.elapsed_us as f64 / result.operation_count.max(1) as f64,
            unit: MetricUnit::MicrosecondsPerOperation,
        },
        Measurement {
            name: MetricName::PerOperationWallTime,
            value: result.elapsed_wall_us as f64 / result.operation_count.max(1) as f64,
            unit: MetricUnit::MicrosecondsPerOperation,
        },
        Measurement {
            name: MetricName::OperationCount,
            value: result.operation_count as f64,
            unit: MetricUnit::Count,
        },
    ]
}

#[cfg(test)]
#[path = "image_preview/tests/image_preview_test.rs"]
mod tests;
