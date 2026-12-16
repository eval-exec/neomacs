use std::num::NonZeroU32;

use crate::{Frontend, RunRequest, ScenarioId};

use super::*;

fn request(iterations: u32) -> RunRequest {
    RunRequest::new(
        ScenarioId::ImagePreview,
        "fake-neomacs",
        NonZeroU32::new(iterations).expect("non-zero iterations"),
    )
    .with_frontend(Frontend::Gui {
        width: 1200,
        height: 800,
    })
}

fn valid_result_json(iterations: u32) -> String {
    let latency = (0..iterations)
        .map(|index| (1000 + index * 10).to_string())
        .collect::<Vec<_>>()
        .join(",");
    let cpu = (0..iterations)
        .map(|index| (800 + index * 10).to_string())
        .collect::<Vec<_>>()
        .join(",");
    let widths = vec!["640"; iterations as usize].join(",");
    let heights = vec!["360"; iterations as usize].join(",");
    format!(
        r#"{{
          "schema_version": 1,
          "scenario": "image-preview",
          "status": "ok",
          "iterations": {iterations},
          "elapsed_us": 1800,
          "elapsed_wall_us": 2100,
          "operation_count": {iterations},
          "warmup_us": 500,
          "window_width": 1200,
          "window_height": 800,
          "preview_latency_samples_us": [{latency}],
          "preview_cpu_samples_us": [{cpu}],
          "decoded_widths": [{widths}],
          "decoded_heights": [{heights}],
          "cache_accounting_verified": true,
          "error": null
        }}"#
    )
}

#[test]
fn a_valid_image_preview_result_passes_every_invariant() {
    let request = request(2);
    let result: ImagePreviewResult =
        serde_json::from_str(&valid_result_json(2)).expect("valid result parses");
    assert!(validate_image_preview_result(&request, &result).is_empty());
}

#[test]
fn validation_rejects_wrong_counts_and_oversized_decode_extents() {
    let request = request(2);
    let result: ImagePreviewResult =
        serde_json::from_str(&valid_result_json(1)).expect("result parses");
    let mismatches = validate_image_preview_result(&request, &result);
    assert!(
        mismatches
            .iter()
            .any(|mismatch| mismatch.invariant == "iterations")
    );
    assert!(
        mismatches
            .iter()
            .any(|mismatch| mismatch.invariant == "latency-sample-count")
    );

    let oversized = valid_result_json(2).replace(
        "\"decoded_widths\": [640,640]",
        "\"decoded_widths\": [640,2000]",
    );
    let result: ImagePreviewResult = serde_json::from_str(&oversized).expect("result parses");
    let mismatches = validate_image_preview_result(&request, &result);
    assert!(
        mismatches
            .iter()
            .any(|mismatch| mismatch.invariant == "decoded-extent")
    );
}

#[test]
fn validation_rejects_unverified_cache_accounting() {
    let request = request(2);
    let result: ImagePreviewResult = serde_json::from_str(&valid_result_json(2).replace(
        "\"cache_accounting_verified\": true",
        "\"cache_accounting_verified\": false",
    ))
    .expect("result parses");
    let mismatches = validate_image_preview_result(&request, &result);
    assert!(
        mismatches
            .iter()
            .any(|mismatch| mismatch.invariant == "cache-accounting-verified")
    );
}
