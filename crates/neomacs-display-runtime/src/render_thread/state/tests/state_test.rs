use super::*;
use neomacs_display_protocol::ImageCacheUsage;

#[test]
fn shared_image_state_publishes_exact_renderer_cache_usage() {
    let state = ImageRenderState::default();

    state.publish_cache_usage(ImageCacheUsage::new(17, 23));

    assert_eq!(state.cached_size_bytes(), 40);
}

#[test]
fn pending_cpu_decode_hands_off_atomically_to_gpu_usage_without_double_count() {
    let state = ImageRenderState::default();
    let image = ImageId::new(101);
    let load1 = ImageLoadToken::new(image, ImageLoadAttempt::new(1).expect("non-zero attempt"));

    // Evaluator observes synchronous CPU decode before GPU upload.
    state.record_decoded_pending_upload(load1, ImageAdmissionTicket::new(1), 2_880);
    assert_eq!(state.cached_size_bytes(), 2_880);

    // Duplicate synchronous query for the same attempt is idempotent.
    state.record_decoded_pending_upload(load1, ImageAdmissionTicket::new(1), 2_880);
    assert_eq!(state.cached_size_bytes(), 2_880);

    // Renderer uploads the same load and publishes usage + reconciliation.
    let mut reconciliation = ImageUsageReconciliation::default();
    reconciliation.record_settled(load1);
    state.publish_cache_usage_reconciled(ImageCacheUsage::new(2_880, 0), &reconciliation);
    assert_eq!(state.cached_size_bytes(), 2_880);

    // Renderer-first race: if renderer settles image 102 before the evaluator
    // records the same attempt, the late evaluator record must not double-count.
    let image2 = ImageId::new(102);
    let load2_a1 = ImageLoadToken::new(image2, ImageLoadAttempt::new(1).expect("non-zero attempt"));
    let mut reconciliation2 = ImageUsageReconciliation::default();
    reconciliation2.record_settled(load2_a1);
    state.publish_cache_usage_reconciled(ImageCacheUsage::new(2_880 + 1_600, 0), &reconciliation2);
    assert_eq!(state.cached_size_bytes(), 4_480);

    state.record_decoded_pending_upload(load2_a1, ImageAdmissionTicket::new(2), 1_600);
    assert_eq!(state.cached_size_bytes(), 4_480);

    // Reloading image 102 under a strictly newer attempt (e.g. after eviction)
    // is accepted cleanly.
    let load2_a2 = ImageLoadToken::new(image2, ImageLoadAttempt::new(2).expect("non-zero attempt"));
    state.publish_cache_usage(ImageCacheUsage::new(2_880, 0));
    state.record_decoded_pending_upload(load2_a2, ImageAdmissionTicket::new(3), 1_600);
    assert_eq!(state.cached_size_bytes(), 4_480);
}

#[test]
fn pending_cpu_decode_respects_retire_and_clear_admission_cutoffs() {
    let state = ImageRenderState::default();
    let img_a = ImageId::new(201);
    let img_b = ImageId::new(202);
    let img_c = ImageId::new(203);
    let load_a = ImageLoadToken::new(img_a, ImageLoadAttempt::new(1).expect("non-zero"));
    let load_b = ImageLoadToken::new(img_b, ImageLoadAttempt::new(2).expect("non-zero"));
    let load_c = ImageLoadToken::new(img_c, ImageLoadAttempt::new(3).expect("non-zero"));

    state.record_decoded_pending_upload(load_a, ImageAdmissionTicket::new(10), 1_000);
    state.record_decoded_pending_upload(load_b, ImageAdmissionTicket::new(11), 2_000);
    assert_eq!(state.cached_size_bytes(), 3_000);

    // Individual flush/retire removes only that image.
    state.retire_pending_upload(img_a);
    assert_eq!(state.cached_size_bytes(), 2_000);

    // Whole-cache clear through admission 11 drops img_b and rejects stale
    // pre-clear late recordings, while preserving post-clear admission 12.
    state.record_decoded_pending_upload(load_c, ImageAdmissionTicket::new(12), 500);
    assert_eq!(state.cached_size_bytes(), 2_500);

    state.clear_pending_uploads_through(ImageAdmissionTicket::new(11));
    assert_eq!(state.cached_size_bytes(), 500);

    state.record_decoded_pending_upload(load_b, ImageAdmissionTicket::new(11), 2_000);
    assert_eq!(state.cached_size_bytes(), 500);

    // Renderer-side clear reconciliation with the same cutoff also preserves
    // post-clear pending entry img_c.
    let mut reconciliation = ImageUsageReconciliation::default();
    reconciliation.record_clear(ImageAdmissionTicket::new(11), [load_b]);
    state.publish_cache_usage_reconciled(ImageCacheUsage::default(), &reconciliation);
    assert_eq!(state.cached_size_bytes(), 500);
}

#[test]
fn banded_decode_with_clipping_mask_preserves_mask_delta_without_dip_or_double_count() {
    // 24x24 image: RGBA = 2304, A8 clipping mask = 576, total GNU bytes = 2880.
    let state = ImageRenderState::default();
    let img_a = ImageId::new(301);
    let load_a = ImageLoadToken::new(img_a, ImageLoadAttempt::new(1).expect("non-zero"));

    // Ordering 1: Band allocates RGBA first -> evaluator finishes decode with mask -> full upload settles.
    let mut band_rec = ImageUsageReconciliation::default();
    band_rec.record_band_allocated(load_a, 2_304);
    state.publish_cache_usage_reconciled(ImageCacheUsage::new(2_304, 0), &band_rec);
    assert_eq!(state.cached_size_bytes(), 2_304);

    state.record_decoded_pending_upload(load_a, ImageAdmissionTicket::new(1), 2_880);
    assert_eq!(
        state.cached_size_bytes(),
        2_880,
        "mask delta (576 bytes) must be included without double-counting band RGBA"
    );

    let mut terminal_rec = ImageUsageReconciliation::default();
    terminal_rec.record_settled(load_a);
    state.publish_cache_usage_reconciled(ImageCacheUsage::new(2_880, 0), &terminal_rec);
    assert_eq!(state.cached_size_bytes(), 2_880);

    // Ordering 2: Evaluator finishes decode first -> Band allocates RGBA -> full upload settles.
    let img_b = ImageId::new(302);
    let load_b = ImageLoadToken::new(img_b, ImageLoadAttempt::new(1).expect("non-zero"));
    state.record_decoded_pending_upload(load_b, ImageAdmissionTicket::new(2), 2_880);
    assert_eq!(state.cached_size_bytes(), 2_880 + 2_880);

    let mut band_rec_b = ImageUsageReconciliation::default();
    band_rec_b.record_band_allocated(load_b, 2_304);
    state.publish_cache_usage_reconciled(ImageCacheUsage::new(2_880 + 2_304, 0), &band_rec_b);
    assert_eq!(
        state.cached_size_bytes(),
        2_880 + 2_880,
        "band allocation must not dip masked image below 2880 or double-count RGBA"
    );

    let mut terminal_rec_b = ImageUsageReconciliation::default();
    terminal_rec_b.record_settled(load_b);
    state.publish_cache_usage_reconciled(ImageCacheUsage::new(2_880 + 2_880, 0), &terminal_rec_b);
    assert_eq!(state.cached_size_bytes(), 2_880 + 2_880);
}

#[test]
fn retiring_older_attempt_does_not_clobber_newer_pending_reload() {
    let state = ImageRenderState::default();
    let image = ImageId::new(401);
    let old_load = ImageLoadToken::new(image, ImageLoadAttempt::new(1).expect("non-zero"));
    let new_load = ImageLoadToken::new(image, ImageLoadAttempt::new(2).expect("non-zero"));

    state.record_decoded_pending_upload(new_load, ImageAdmissionTicket::new(5), 1_200);
    assert_eq!(state.cached_size_bytes(), 1_200);

    let mut rec = ImageUsageReconciliation::default();
    rec.record_retired(image, Some(old_load));
    state.publish_cache_usage_reconciled(ImageCacheUsage::default(), &rec);
    assert_eq!(
        state.cached_size_bytes(),
        1_200,
        "retiring attempt 1 must not remove attempt 2's pending accounting"
    );
}

#[test]
fn window_position_conversion_matches_logical_and_physical_backends() {
    // AppKit (logical pixel mode) divides physical winit coordinates by scale_factor,
    // including negative coordinates on a secondary display left of primary.
    assert_eq!(
        EmacsPosition::from_physical_for_logical_mode(PhysicalPosition::new(500, 380), 2.0, true),
        EmacsPosition::new(250, 190)
    );
    assert_eq!(
        EmacsPosition::from_physical_for_logical_mode(PhysicalPosition::new(-2880, 240), 2.0, true),
        EmacsPosition::new(-1440, 120)
    );
    // Cross-scale screen change on macOS: same Emacs point at 1.0x vs 2.0x physical pixels.
    assert_eq!(
        EmacsPosition::from_physical_for_logical_mode(PhysicalPosition::new(-1440, 120), 1.0, true),
        EmacsPosition::from_physical_for_logical_mode(PhysicalPosition::new(-2880, 240), 2.0, true),
    );
    // X11 (physical pixel mode) preserves coordinates unchanged regardless of scale.
    assert_eq!(
        EmacsPosition::from_physical_for_logical_mode(PhysicalPosition::new(500, 380), 2.0, false),
        EmacsPosition::new(500, 380)
    );
    assert_eq!(
        EmacsPosition::from_physical_for_logical_mode(
            PhysicalPosition::new(-1920, 120),
            2.0,
            false
        ),
        EmacsPosition::new(-1920, 120)
    );
}
