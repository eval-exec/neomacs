use super::*;
use neomacs_display_protocol::image_diagnostic::ImageDiagnostic;
use neomacs_display_protocol::{ImageFrameIndex, ImageRealization};
use neomacs_display_runtime::render_thread::ImageRenderState;
use neomacs_display_runtime::render_thread::{ImageProbeSource, probe_image_layout};
use neovm_core::emacs_core::Value;
use neovm_core::emacs_core::image::image_load_identity;
use neovm_core::emacs_core::image_catalog::ImageSizeLimit;
use neovm_core::emacs_core::image_catalog::{
    AxisSize, ImageColorContext, ImageDefaultScale, ImageScaleEnvironment, ImageScalePolicy,
    ImageSizeSpec, ImageSpecIdentity,
};
use neovm_core::emacs_core::value::list_to_vec;
use std::sync::Arc;
use std::time::Instant;

use neomacs_display_protocol::ImageAnimationPolicy;

fn test_catalog(
    cmd_tx: neomacs_display_runtime::thread_comm::RenderCommandSender,
    render_waker: Option<GuiEventLoopWaker>,
    image_metadata: SharedImageRenderState,
    redisplay_waker: Option<RedisplayWaker>,
) -> AsyncImageCatalog {
    AsyncImageCatalog::new(
        cmd_tx,
        render_waker,
        image_metadata,
        redisplay_waker,
        neomacs_display_runtime::render_thread::ImageDecoder::new().client(),
    )
}

fn file_request_on_active_heap(path: &str) -> ImageResolveRequest {
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("png"),
        Value::keyword(":file"),
        Value::string(path),
    ]);
    let items = list_to_vec(&spec).expect("test image spec is a list");
    ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: ImageSpecIdentity::from_lisp_spec(&spec).expect("test image spec"),
        identity: image_load_identity(&spec, &items),
        source: ImageResolveSource::File(ImageFileName::from_utf8(path)),
        size: ImageSizeSpec::new(AxisSize::AtMost(24), AxisSize::AtMost(24)),
        rotation: Default::default(),
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        animation: ImageAnimationPolicy::disabled(),
        frame: Default::default(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    }
}

fn file_request(path: &str) -> ImageResolveRequest {
    let _ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    file_request_on_active_heap(path)
}

/// These tests exercise scheduling, not the size bound: every lookup here
/// states GNU's "no explicit limit" arm, and the bound itself is asserted by
/// `the_load_command_carries_the_looking_frames_max_image_size`.
fn lookup(catalog: &AsyncImageCatalog, request: ImageResolveRequest) -> ImageLookup {
    catalog.lookup(request, ImageSizeLimit::UNLIMITED)
}

fn classify(file: &str) -> (ImageResolveRequest, Option<EncodedImageFilePlan>) {
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);
    catalog.classify_request(file_request(file))
}

#[test]
fn relative_file_is_classified_for_off_thread_search() {
    // The #242 fix: a bare relative `:file` must be searched against
    // data-directory/images off-thread, not opened verbatim from the cwd.
    let (request, resolution) = classify("splash.svg");
    assert!(matches!(
        &request.source,
        ImageResolveSource::File(p) if p.as_utf8_str() == Some("splash.svg")
    ));
    let resolution = resolution.expect("file source is classified");
    assert!(matches!(
        resolution,
        EncodedImageFilePlan::SearchCandidates(_)
    ));
    assert!(resolution.needs_off_thread());
}

#[test]
fn absolute_file_is_resolved_inline_and_keys_on_itself() {
    let (request, resolution) = classify("/abs/icon.png");
    assert!(matches!(
        &request.source,
        ImageResolveSource::File(p) if p.as_utf8_str() == Some("/abs/icon.png")
    ));
    let resolution = resolution.expect("file source is classified");
    assert!(matches!(resolution, EncodedImageFilePlan::Direct(_)));
    assert!(!resolution.needs_off_thread());
}

#[test]
fn named_user_file_is_deferred_off_thread() {
    // `~user` may consult NSS/LDAP; keep resolution off the evaluator thread.
    let (request, resolution) = classify("~some-user/x.png");
    assert!(matches!(
        &request.source,
        ImageResolveSource::File(p) if p.as_utf8_str() == Some("~some-user/x.png")
    ));
    let resolution = resolution.expect("file source is classified");
    assert!(matches!(
        resolution,
        EncodedImageFilePlan::ExpandHome { .. }
    ));
    assert!(resolution.needs_off_thread());
}

#[test]
fn pending_slot_and_decode_command_share_one_resolved_realization() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);
    let mut request = file_request("/tmp/icon.svg");
    // Neither axis pinned: the placeholder falls back to the realization.
    request.size = ImageSizeSpec::new(AxisSize::Native, AxisSize::AtMost(24));
    request.realization = ImageScaleEnvironment::new(7.2, 1.75, ImageDefaultScale::Auto)
        .resolve(ImageScalePolicy::Default);

    let placement = lookup(&catalog, request).placement();

    assert_eq!(placement.width(), 24);
    assert_eq!(placement.height(), 24);
    assert!(matches!(
        cmd_rx.try_recv().expect("image load command"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile {
            realization,
            ..
        }) if (realization.layout_scale() - 1.0).abs() < 0.0001
            && (realization.device_scale() - 1.75).abs() < f32::EPSILON
    ));
}

#[test]
fn invalidate_all_requeues_every_entry_under_its_existing_id() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);

    let first = lookup(&catalog, file_request("/tmp/one.png"))
        .placement()
        .image_id();
    let second = lookup(&catalog, file_request("/tmp/two.png"))
        .placement()
        .image_id();
    // Drain the two initial load commands.
    assert!(cmd_rx.try_recv().is_ok());
    assert!(cmd_rx.try_recv().is_ok());

    catalog.invalidate_all();

    let mut requeued_ids = Vec::new();
    while let Ok(command) = cmd_rx.try_recv() {
        match command {
            RenderCommand::Asset(AssetCommand::ImageLoadFile { load, .. }) => {
                requeued_ids.push(load.image());
            }
            other => panic!("unexpected command re-queued: {other:?}"),
        }
    }
    requeued_ids.sort_unstable();
    let mut expected = vec![first, second];
    expected.sort_unstable();
    assert_eq!(requeued_ids, expected, "same ids, one command per entry");

    // The entries survive: a later lookup reuses the id, no new load.
    let again = lookup(&catalog, file_request("/tmp/one.png"))
        .placement()
        .image_id();
    assert_eq!(again, first);
    assert!(cmd_rx.try_recv().is_err());
}

#[test]
fn invalidating_dependency_retires_old_identity_and_next_lookup_reloads() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);
    let request = file_request("/tmp/watched.svg");

    let first = lookup(&catalog, request.clone()).placement().image_id();
    assert!(matches!(
        cmd_rx.try_recv().expect("initial image load"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { load, .. })
            if load.image() == first
    ));

    catalog.invalidate(ImageInvalidation::Dependency(request.source.clone()));
    // The flushed identity is freed immediately (GNU `uncache_image`), not
    // merely marked for presentation-safe retirement.
    assert!(matches!(
        cmd_rx.try_recv().expect("old image identity retired"),
        RenderCommand::Asset(AssetCommand::ImageFlush { image }) if image == first
    ));

    let second = lookup(&catalog, request).placement().image_id();
    assert_ne!(first, second);
    assert!(matches!(
        cmd_rx.try_recv().expect("replacement image load"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { load, .. })
            if load.image() == second
    ));
}

#[test]
fn invalidating_spec_preserves_other_spec_that_uses_same_dependency() {
    let _ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);
    let first = file_request_on_active_heap("/tmp/multi-page.png");
    let mut second = first.clone();
    let second_spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("png"),
        Value::keyword(":file"),
        Value::string("/tmp/multi-page.png"),
        Value::keyword(":index"),
        Value::fixnum(1),
    ]);
    second.spec = ImageSpecIdentity::from_lisp_spec(&second_spec).expect("second test image spec");

    let first_id = lookup(&catalog, first.clone()).placement().image_id();
    let second_id = lookup(&catalog, second.clone()).placement().image_id();
    assert_ne!(first_id, second_id);
    assert!(cmd_rx.try_recv().is_ok());
    assert!(cmd_rx.try_recv().is_ok());

    catalog.invalidate(ImageInvalidation::Spec {
        spec: first.spec.clone(),
    });
    // GNU `image-flush` -> `uncache_image` frees the matching images at once,
    // so the retired identity is materialized by the immediate-flush command
    // rather than a presentation-safe retirement; every identity assertion
    // below is unchanged.
    assert!(matches!(
        cmd_rx.try_recv().expect("only exact spec identity freed"),
        RenderCommand::Asset(AssetCommand::ImageFlush { image }) if image == first_id
    ));
    assert!(cmd_rx.try_recv().is_err());

    assert_eq!(
        lookup(&catalog, second).placement().image_id(),
        second_id,
        "the other spec keeps its renderer identity"
    );
    assert!(cmd_rx.try_recv().is_err());

    let replacement_id = lookup(&catalog, first).placement().image_id();
    assert_ne!(replacement_id, first_id);
    assert!(matches!(
        cmd_rx.try_recv().expect("exact spec is decoded again"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { load, .. })
            if load.image() == replacement_id
    ));
}

#[test]
fn renderer_reconciliation_upgrades_pending_to_ready_geometry() {
    use neomacs_display_runtime::render_thread::ImageDecodeTerminal;
    use neovm_core::emacs_core::image_catalog::{ImageLookup, ResolvedImageMetadata};

    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, Arc::clone(&metadata), None);
    let request = file_request("/tmp/promote.png");

    let ImageLookup::Pending(pending) = lookup(&catalog, request.clone()) else {
        panic!("expected pending");
    };
    let id = pending.placement().image_id();
    let load = pending.load();
    // Placeholder from AtMost(24) pins.
    assert_eq!(pending.placement().width(), 24);

    metadata.publish_terminal(
        load,
        ImageDecodeTerminal::Ready(ResolvedImageMetadata::layout_is_image_pixels(
            120,
            80,
            0,
            false,
            Default::default(),
        )),
    );

    catalog.reconcile_renderer_state(ImageStateEvent::DecodeCompleted(load));
    let ImageLookup::Ready(ready) = lookup(&catalog, request) else {
        panic!("promote must leave Ready geometry for rebuild");
    };
    assert_eq!(ready.metadata.layout.dimensions(), (120, 80));
    assert_eq!(ready.image_id(), id);
}

#[test]
fn renderer_eviction_requeues_ready_image_under_its_stable_id() {
    use neomacs_display_runtime::render_thread::ImageDecodeTerminal;
    use neovm_core::emacs_core::image_catalog::{ImageLookup, ResolvedImageMetadata};

    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, Arc::clone(&metadata), None);
    let request = file_request("/tmp/room-avatar.png");

    let ImageLookup::Pending(pending) = lookup(&catalog, request.clone()) else {
        panic!("new avatar should begin pending");
    };
    let id = pending.placement().image_id();
    let first_load = pending.load();
    assert!(matches!(
        cmd_rx.try_recv().expect("initial avatar load"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { load, .. })
            if load == first_load
    ));

    metadata.publish_terminal(
        first_load,
        ImageDecodeTerminal::Ready(ResolvedImageMetadata::layout_is_image_pixels(
            48,
            48,
            0,
            false,
            Default::default(),
        )),
    );
    catalog.reconcile_renderer_state(ImageStateEvent::DecodeCompleted(first_load));
    assert!(matches!(
        lookup(&catalog, request.clone()),
        ImageLookup::Ready(_)
    ));

    // The renderer's LRU dropped the texture. Its lifecycle notification
    // removes residency metadata before asking the catalog to reconcile.
    metadata.remove_terminal(first_load);
    catalog.reconcile_renderer_state(ImageStateEvent::Evicted(id));

    let ImageLookup::Pending(reloading) = lookup(&catalog, request) else {
        panic!("evicted avatar should remain pending until its reload completes");
    };
    assert!(matches!(
        cmd_rx.try_recv().expect("evicted avatar reload"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { load, .. })
            if load.image() == id && load != first_load
    ));
    assert_eq!(reloading.placement().image_id(), id);
    assert_eq!(reloading.placement().width(), 48);
    assert_eq!(reloading.placement().height(), 48);
}

#[test]
fn eviction_after_decode_but_before_evaluator_service_does_not_strand_pending_image() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);
    let request = file_request("/tmp/large-chat-photo.png");

    let ImageLookup::Pending(first_load) = lookup(&catalog, request.clone()) else {
        panic!("new image should begin pending");
    };
    let id = first_load.placement().image_id();
    let first_token = first_load.load();
    assert!(cmd_rx.try_recv().is_ok(), "initial load was queued");

    // The renderer can publish Ready and then evict the same image in one
    // batch. By the time the evaluator services both ordered events, the
    // shared metadata map is already empty; the typed eviction reason must
    // still move Pending -> Evicted instead of leaving it pending forever.
    catalog.reconcile_renderer_state(ImageStateEvent::DecodeCompleted(first_token));
    catalog.reconcile_renderer_state(ImageStateEvent::Evicted(id));

    let ImageLookup::Pending(reload) = lookup(&catalog, request) else {
        panic!("visible evicted image should schedule another load");
    };
    assert_eq!(reload.placement().image_id(), id);
    assert!(matches!(
        cmd_rx.try_recv().expect("replacement load"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { load, .. })
            if load.image() == id && load != first_token
    ));
}

#[test]
fn stale_decode_completion_cannot_promote_a_replacement_load() {
    use neomacs_display_runtime::render_thread::ImageDecodeTerminal;
    use neovm_core::emacs_core::image_catalog::ResolvedImageMetadata;

    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, Arc::clone(&metadata), None);
    let request = file_request("/tmp/replaced-avatar.png");

    let ImageLookup::Pending(first) = lookup(&catalog, request.clone()) else {
        panic!("initial image should be pending");
    };
    let first_load = first.load();
    cmd_rx.try_recv().expect("initial load command");

    catalog.reconcile_renderer_state(ImageStateEvent::Evicted(first_load.image()));
    let ImageLookup::Pending(replacement) = lookup(&catalog, request.clone()) else {
        panic!("eviction should schedule a replacement load");
    };
    let replacement_load = replacement.load();
    assert_eq!(replacement_load.image(), first_load.image());
    assert_ne!(replacement_load, first_load);
    cmd_rx.try_recv().expect("replacement load command");

    metadata.publish_terminal(
        first_load,
        ImageDecodeTerminal::Ready(ResolvedImageMetadata::layout_is_image_pixels(
            120,
            80,
            0,
            false,
            Default::default(),
        )),
    );
    catalog.reconcile_renderer_state(ImageStateEvent::DecodeCompleted(first_load));

    let ImageLookup::Pending(still_replacement) = lookup(&catalog, request) else {
        panic!("a stale completion must not promote the replacement attempt");
    };
    assert_eq!(still_replacement.load(), replacement_load);
}

/// The invariant this catalog's header probe exists for: geometry resolves
/// while the decode is still pending — no pixels, no terminal — and it is the
/// geometry the decode reports for the same image.
///
/// The renderer-side half of that equality
/// (`header_layout_equals_the_decoded_layout_for_every_probed_format` and the
/// fixture case beside it, in `neomacs-renderer-wgpu`) pins the decode's own
/// answer for this very file, so the slot asserted here is the slot the decode
/// will confirm rather than a slot that moves when the pixels land.
#[test]
fn pending_geometry_resolves_from_the_header_before_any_pixel_exists() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let mut evaluator = neovm_core::emacs_core::eval_hook_installers::new_context();
    let redisplay = neovm_core::host_input::HostInputPublisher::install(&mut evaluator);
    let catalog = test_catalog(
        cmd_tx,
        None,
        Arc::clone(&metadata),
        Some(RedisplayWaker::new(redisplay)),
    );
    let fixture = neomacs_infra::workspace_root().join("test/data/image/blank-100x200.png");
    let mut request = file_request_on_active_heap(fixture.to_str().expect("utf8 fixture path"));
    // 100x200 with only a width clamp: the decoded layout is 50x100, where the
    // pre-header placeholder reserves the clamp square 50x50 instead.
    request.size = ImageSizeSpec::new(AxisSize::AtMost(50), AxisSize::Native);

    let ImageLookup::Pending(placeholder) = lookup(&catalog, request.clone()) else {
        panic!("a new image lookup begins pending");
    };
    // The header probe runs off-thread, so it can publish 50x100 between the
    // catalog reserving this slot and this lookup returning it: lookup_inner
    // adopts header geometry that landed since the reservation.  Both
    // observations are the same reservation, so pin the request's placeholder
    // value directly and accept either slot here.  What this test exists for
    // is the refinement below, while no pixel exists.
    assert_eq!(
        placeholder_image_extent(&request).dimensions(),
        (50, 50),
        "the request pins the clamp-square placeholder"
    );
    let initial = (
        placeholder.placement().width(),
        placeholder.placement().height(),
    );
    assert!(
        matches!(initial, (50, 50) | (50, 100)),
        "a new slot holds the pinned placeholder or the header geometry the \
         off-thread probe already published, got {initial:?}"
    );
    let RenderCommand::Asset(AssetCommand::ImageLoadFile { load, .. }) =
        cmd_rx.try_recv().expect("image load command")
    else {
        panic!("a file source loads through ImageLoadFile");
    };
    assert!(
        metadata.terminal(load).is_none(),
        "no decode terminal exists yet"
    );

    // The probe runs off-thread; wait for it without ever consulting the
    // renderer, which is what makes the resolution independent of the decode.
    let deadline = Instant::now() + Duration::from_secs(10);
    let pending = loop {
        let lookup = lookup(&catalog, request.clone());
        if lookup.placement().height() == 100 {
            break lookup;
        }
        assert!(
            Instant::now() < deadline,
            "the header probe never resolved this image's geometry"
        );
        std::thread::sleep(Duration::from_millis(5));
    };

    assert!(
        matches!(pending, ImageLookup::Pending(_)),
        "geometry must resolve while the decode is still pending"
    );
    assert!(
        metadata.terminal(load).is_none(),
        "no pixel exists when the geometry does"
    );
    assert_eq!(
        (pending.placement().width(), pending.placement().height()),
        (50, 100),
        "the slot is the decoded geometry, not the placeholder"
    );
    assert_eq!(
        pending.placement().image_id(),
        load.image(),
        "the slot keeps its identity across the refinement"
    );
    assert!(
        matches!(
            evaluator.receive_host_input_for_test(Duration::from_secs(1)),
            Ok(neovm_core::keyboard::InputEvent::LayoutInvalidated)
        ),
        "resolved geometry must ask the evaluator to republish layout"
    );
}

/// The slot reserved before the header lands must be the slot the header
/// reports. An animated source resolves a *fresh* request for every frame, so
/// a one-pixel disagreement between the two re-runs on every frame swap: the
/// tab bar this was found on moved everything after its leftmost icon left and
/// right at the animation rate.
///
/// Both axes are pinned here so the native aspect cannot account for a
/// difference — `24 * 0.8 = 19.2` is exactly the fractional product that the
/// placeholder's `round` (19) and the probe's `ceil` (20) used to split.
#[test]
fn placeholder_extent_matches_the_probed_layout_for_a_scaled_spec() {
    let fixture = neomacs_infra::workspace_root().join("test/data/image/blank-100x200.png");
    let path = fixture.to_str().expect("utf8 fixture path");
    let mut request = file_request(path);
    request.size = ImageSizeSpec::new(AxisSize::Exact(24), AxisSize::Exact(24));
    request.realization = ImageRealization::new(0.8, 1.0);

    let probed = probe_image_layout(
        ImageProbeSource::File(std::path::Path::new(path)),
        request.size,
        request.rotation,
        request.realization,
    )
    .expect("the fixture's header must be readable");

    assert_eq!(
        placeholder_image_extent(&request),
        probed,
        "the reserved slot must not move when the header lands"
    );
}

/// A frame that swaps in later must reserve the geometry an earlier frame
/// already resolved. The probe's answer cannot depend on the selected frame —
/// raster frames composite onto the canvas the header names — so re-deriving it
/// per frame is pure cost, and while the reservation was provisional rather
/// than shared, pure layout movement at animation rates.
#[test]
fn a_later_frame_reserves_the_geometry_an_earlier_frame_resolved() {
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, Arc::clone(&metadata), None);
    let fixture = neomacs_infra::workspace_root().join("test/data/image/blank-100x200.png");
    let mut request = file_request(fixture.to_str().expect("utf8 fixture path"));
    // Height pinned, width left to the native aspect ratio: the reservation is
    // a square of the pinned height and the resolved extent is not, which is
    // what makes the sharing observable at all.
    request.size = ImageSizeSpec::new(AxisSize::Native, AxisSize::Exact(24));

    let ImageLookup::Pending(first) = lookup(&catalog, request.clone()) else {
        panic!("a new image lookup begins pending");
    };
    let load = first.load();
    let deadline = Instant::now() + Duration::from_secs(10);
    while catalog.header_layout(&request, load).is_none() {
        assert!(
            Instant::now() < deadline,
            "the header probe never resolved this image's geometry"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let refined = lookup(&catalog, request.clone());
    assert_eq!(
        (refined.placement().width(), refined.placement().height()),
        (12, 24),
        "100x200 pinned to a height of 24 resolves to 12x24"
    );
    assert_eq!(
        catalog.slot_moves(),
        1,
        "the first reservation moved once, when the aspect ratio arrived"
    );

    let mut later = request.clone();
    later.frame = ImageFrameIndex::new(1);
    let shared = lookup(&catalog, later);
    assert_eq!(
        (shared.placement().width(), shared.placement().height()),
        (12, 24),
        "a later frame must reserve the resolved geometry, not a fresh square"
    );
    assert_eq!(
        catalog.slot_moves(),
        1,
        "sharing a resolved answer is not a move: the later frame was never provisional"
    );
}

/// A source with no readable header keeps the placeholder it always had.
#[test]
fn pending_geometry_without_a_header_keeps_the_request_placeholder() {
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);
    let request = file_request("/nonexistent/neomacs/not-an-image.png");

    let ImageLookup::Pending(pending) = lookup(&catalog, request.clone()) else {
        panic!("a new image lookup begins pending");
    };
    assert_eq!(
        (pending.placement().width(), pending.placement().height()),
        (24, 24)
    );

    // Let any probe for the unreadable path land before re-checking.
    std::thread::sleep(Duration::from_millis(200));
    let ImageLookup::Pending(unchanged) = lookup(&catalog, request) else {
        panic!("an unreadable image stays pending until it fails");
    };
    assert_eq!(
        (
            unchanged.placement().width(),
            unchanged.placement().height()
        ),
        (24, 24),
        "no header means no refinement"
    );
}

/// The bound a lookup is made under travels with the load command.
///
/// The catalog cannot apply `max-image-size` itself — it never sees the
/// encoded header — and the renderer refuses at the header read it already
/// performs, which is GNU's own point in the load (`check_image_size`,
/// `src/image.c:1811`). What the catalog owes is the value.
#[test]
fn the_load_command_carries_the_looking_frames_max_image_size() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);
    let limit = ImageSizeLimit::from_axis_pixels(64);

    catalog.lookup(file_request("/tmp/huge.png"), limit);

    assert!(matches!(
        cmd_rx.try_recv().expect("image load command"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { limit: carried, .. }) if carried == limit
    ));
}

/// A later lookup under a different bound must carry *that* bound, not the one
/// it was first scheduled with: the frame that is asking is the frame whose
/// `max-image-size` applies.
#[test]
fn each_lookup_carries_the_bound_it_was_made_under() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);
    let request = file_request("/tmp/reloaded.png");

    catalog.lookup(request.clone(), ImageSizeLimit::from_axis_pixels(64));
    catalog.invalidate(ImageInvalidation::Spec {
        spec: request.spec.clone(),
    });
    catalog.lookup(request, ImageSizeLimit::from_axis_pixels(4096));

    // The first load, the immediate flush of its identity, then the reload.
    assert!(matches!(
        cmd_rx.try_recv().expect("first load"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { limit, .. })
            if limit == ImageSizeLimit::from_axis_pixels(64)
    ));
    assert!(matches!(
        cmd_rx.try_recv().expect("retirement"),
        RenderCommand::Asset(AssetCommand::ImageFlush { .. })
    ));
    assert!(matches!(
        cmd_rx.try_recv().expect("reload"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { limit, .. })
            if limit == ImageSizeLimit::from_axis_pixels(4096)
    ));
}

/// The device-loss re-queue has no frame in hand, so it re-checks against the
/// bound the redisplay that built the entries resolved — never against "no
/// limit", which is the one bound a re-queue must not load under.
#[test]
fn a_device_loss_requeue_carries_the_limit_it_last_saw() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);
    let limit = ImageSizeLimit::from_axis_pixels(7);

    catalog.lookup(file_request("/tmp/before-loss.png"), limit);
    cmd_rx.try_recv().expect("initial load");
    catalog.invalidate_all();

    assert!(matches!(
        cmd_rx.try_recv().expect("re-queued load"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { limit: carried, .. }) if carried == limit
    ));
}

/// What the evaluator sees when the renderer refuses a load: the same failed
/// state a decoder failure produces, carrying GNU's diagnostic.
///
/// The refusal travels as `ImageCacheEvent::Failed` (asserted where the command
/// is dispatched, in `neomacs-display-runtime`), which publishes this terminal.
/// Redisplay keeps the placeholder slot; a synchronous query surfaces the
/// message.
#[test]
fn a_refused_load_is_a_failed_lookup_carrying_gnus_diagnostic() {
    use neovm_core::emacs_core::image_catalog::OversizedImage;

    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, Arc::clone(&metadata), None);
    let request = file_request("/tmp/too-large.png");

    let ImageLookup::Pending(pending) = catalog.lookup(request.clone(), ImageSizeLimit::UNLIMITED)
    else {
        panic!("a new image lookup begins pending");
    };
    let load = pending.load();
    let slot = pending.placement();

    metadata.publish_terminal(
        load,
        ImageDecodeTerminal::Failed(
            neomacs_display_protocol::image_diagnostic::ImageDecodeFailure::new(
                ImageDiagnostic::InvalidSize,
            ),
        ),
    );

    let ImageLookup::Failed(failed) = catalog.lookup(request, ImageSizeLimit::UNLIMITED) else {
        panic!("a refused load must not stay pending");
    };
    assert_eq!(failed.load(), load);
    assert_eq!(failed.error, ImageDiagnostic::InvalidSize);
    assert_eq!(failed.error.message(), OversizedImage::MESSAGE);
    assert_eq!(failed.placement().image_id(), slot.image_id());
    assert_eq!(
        failed.placement().dimensions(),
        (30, 30),
        "a failed image adopts GNU's 30x30 placeholder geometry"
    );
}

#[test]
fn public_catalog_invalidation_retires_cpu_metadata_before_gpu_admission() {
    // Keep the CPU owner alive; no renderer or GPU admission is involved.
    let decoder = neomacs_display_runtime::render_thread::ImageDecoder::new();
    let client = decoder.client();
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let catalog = AsyncImageCatalog::new(
        cmd_tx,
        None,
        Arc::new(ImageRenderState::default()),
        None,
        client.clone(),
    );
    let path = neomacs_infra::workspace_root().join("test/data/image/blank-100x200.png");
    let mut request = file_request(path.to_str().expect("UTF-8 image fixture"));
    request.size = ImageSizeSpec::default();

    let ImageSyncResolution::Ready(queried) =
        catalog.resolve_sync(request.clone(), ImageSizeLimit::UNLIMITED)
    else {
        panic!("valid PNG must resolve as Ready");
    };
    assert_eq!(
        queried.metadata.layout,
        neomacs_display_protocol::ImageLayoutExtent::new(100, 200)
    );

    // Production callers use the ImageCatalog trait object. CPU completion
    // must not pretend that its decoded pixels are already GPU-resident, but
    // it must publish the resolved layout geometry into the Pending slot so
    // subsequent lookups observe 100x200 instead of the 1x1 placeholder.
    let public: &dyn ImageCatalog = &catalog;
    let ImageLookup::Pending(old) = public.lookup(request.clone(), ImageSizeLimit::UNLIMITED)
    else {
        panic!("ordinary lookup must remain pending before GPU admission");
    };
    assert_eq!(old.load(), queried.load);
    assert_eq!(
        old.placement().dimensions(),
        (100, 200),
        "resolve_sync must publish decoded layout geometry to the pending lookup"
    );
    assert_eq!(
        public.invalidate(ImageInvalidation::Dependency(request.source.clone())),
        ImageInvalidationResult::Changed,
        "public invalidation must dispatch to the live catalog, not the no-op default"
    );
    assert!(
        client
            .wait_for_terminal(old.load(), Duration::ZERO)
            .is_none(),
        "invalidation must retire the completed CPU generation immediately"
    );
    let ImageLookup::Pending(replacement) = public.lookup(request, ImageSizeLimit::UNLIMITED)
    else {
        panic!("the invalidated source must be scheduled again");
    };
    assert_ne!(
        replacement.load().image(),
        old.load().image(),
        "a retired source identity cannot be reused by the next lookup"
    );
}

#[test]
fn tiff_pages_keep_independent_known_geometry() {
    use neomacs_display_protocol::image_diagnostic::{ImageFormatName, ImageLoadIdentity};
    let (tx, _rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(tx, None, metadata, None);
    let mut first = file_request("pages.tiff");
    first.identity =
        ImageLoadIdentity::new(ImageFormatName::Tiff, first.identity.subject().clone());
    let mut second = first.clone();
    second.frame = ImageFrameIndex::new(1);
    catalog.remember_geometry(&first, ImageLayoutExtent::new(2, 1));
    assert_eq!(catalog.known_geometry(&second), None);
    catalog.remember_geometry(&second, ImageLayoutExtent::new(3, 2));
    assert_eq!(
        catalog.known_geometry(&first),
        Some(ImageLayoutExtent::new(2, 1))
    );
    assert_eq!(
        catalog.known_geometry(&second),
        Some(ImageLayoutExtent::new(3, 2))
    );
}

#[test]
fn animation_bookkeeping_mutations_hit_existing_catalog_entry_for_file_and_data() {
    use neovm_core::emacs_core::image_catalog::{EncodedBytes, ImageDataSource};

    // One active Context for the whole test; the specs below allocate on its heap.
    let _ctx = neovm_core::emacs_core::eval_hook_installers::new_context();

    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);

    let make_data_request = |tardiness: f64| {
        let spec = Value::list(vec![
            Value::symbol("image"),
            Value::keyword(":type"),
            Value::symbol("gif"),
            Value::keyword(":data"),
            Value::string("GIF89a"),
            Value::keyword(":index"),
            Value::fixnum(0),
            Value::keyword(":animate-tardiness"),
            Value::make_float(tardiness),
        ]);
        let items = list_to_vec(&spec).expect("test data spec is a list");
        ImageResolveRequest {
            font: neomacs_display_protocol::ImageFontContext::Standalone,
            spec: ImageSpecIdentity::from_lisp_spec(&spec).expect("data spec identity"),
            identity: image_load_identity(&spec, &items),
            source: ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::copy_of(
                b"GIF89a",
            ))),
            size: ImageSizeSpec::default(),
            rotation: Default::default(),
            colors: ImageColorContext::default(),
            color_symbols: Default::default(),
            platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            mask: Default::default(),
            animation: ImageAnimationPolicy::disabled(),
            frame: ImageFrameIndex::new(0),
            realization: Default::default(),
            failed_extent: Default::default(),
            file_plan: None,
            encoded_base_uri: None,
        }
    };

    let first = match lookup(&catalog, make_data_request(0.0)) {
        ImageLookup::Pending(pending) => pending.load(),
        other => panic!("expected initial pending load, got {other:?}"),
    };
    let second = match lookup(&catalog, make_data_request(0.45)) {
        ImageLookup::Pending(pending) => pending.load(),
        other => panic!("expected cache hit on mutated :animate-tardiness, got {other:?}"),
    };
    assert_eq!(
        first, second,
        "mutating :animate-tardiness on a :data image must hit the same catalog entry"
    );
    let mut queued_loads = 0;
    while cmd_rx.try_recv().is_ok() {
        queued_loads += 1;
    }
    assert_eq!(
        queued_loads, 1,
        "mutating :animate-tardiness must not schedule a second load command"
    );
}

#[test]
fn resolve_sync_records_diagnostics_and_returns_load_failed_on_repeated_queries() {
    let decoder = neomacs_display_runtime::render_thread::ImageDecoder::new();
    let client = decoder.client();
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let catalog = AsyncImageCatalog::new(
        cmd_tx,
        None,
        Arc::new(ImageRenderState::default()),
        None,
        client,
    );
    let request = file_request("/nonexistent/neomacs-resolve-sync-837.png");
    let expected = ImageDiagnostic::FileNotFound {
        file: "/nonexistent/neomacs-resolve-sync-837.png".to_owned(),
    };

    for attempt in 1..=2 {
        let ImageSyncResolution::LoadFailed(failed) =
            catalog.resolve_sync(request.clone(), ImageSizeLimit::UNLIMITED)
        else {
            panic!("attempt {attempt} must return LoadFailed without signalling an error");
        };
        assert_eq!(failed.error, expected);
        assert_eq!(
            failed.failed_extent(),
            neomacs_display_protocol::FailedImageExtent::default()
        );
        assert_eq!(
            catalog.take_pending_diagnostics(),
            vec![expected.message()],
            "attempt {attempt} must record the GNU diagnostic for *Messages*"
        );
    }
}

fn minimal_xbm_header(width: u32, height: u32) -> Vec<u8> {
    format!(
        "#define test_width {width}\n#define test_height {height}\nstatic unsigned char test_bits[] = {{ 0 }};\n"
    )
    .into_bytes()
}

#[test]
fn unchanged_header_probe_marks_pending_extent_resolved() {
    // A header probe whose real dimensions equal the pinned placeholder
    // finalizes as `SlotChange::Unchanged`. It must still transition the
    // pending slot to `PendingExtent::Resolved` so display walks do not owe
    // another synchronous resolve pass.
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, Arc::clone(&metadata), None);
    let xbm = minimal_xbm_header(10, 20);
    let _ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("xbm"),
        Value::keyword(":data"),
        Value::string("unchanged-probe-10x20"),
    ]);
    let items = list_to_vec(&spec).expect("test image spec is a list");
    let request = ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: ImageSpecIdentity::from_lisp_spec(&spec).expect("test image spec"),
        identity: image_load_identity(&spec, &items),
        source: ImageResolveSource::Data(
            neovm_core::emacs_core::image_catalog::ImageDataSource::Isolated(
                neovm_core::emacs_core::image_catalog::EncodedBytes::copy_of(&xbm),
            ),
        ),
        // Both axes pinned to match the 10x20 XBM header: placeholder == probed.
        size: ImageSizeSpec::new(AxisSize::Exact(10), AxisSize::Exact(20)),
        rotation: Default::default(),
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        animation: ImageAnimationPolicy::disabled(),
        frame: Default::default(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    };

    let load = match catalog.lookup_for_display(request.clone(), ImageSizeLimit::UNLIMITED) {
        neovm_core::emacs_core::image_catalog::DisplayImageLookup::Retry { pending, .. } => {
            pending.load()
        }
        neovm_core::emacs_core::image_catalog::DisplayImageLookup::Terminal(
            ImageLookup::Pending(pending),
        ) => pending.load(),
        other => panic!("initial lookup must be pending, got {other:?}"),
    };

    // Run the real header probe synchronously (no sleeps, deterministic).
    run_header_probe(HeaderProbeRequest {
        request: request.clone(),
        resolution: None,
        load,
        layouts: Arc::clone(&catalog.header_layouts),
        redisplay_waker: None,
    });
    assert_eq!(
        catalog.header_layout(&request, load),
        Some(ImageLayoutExtent::new(10, 20)),
        "header probe must parse the generated 10x20 PNG header"
    );

    let after_probe = catalog.lookup_for_display(request, ImageSizeLimit::UNLIMITED);
    match after_probe {
        neovm_core::emacs_core::image_catalog::DisplayImageLookup::Terminal(
            ImageLookup::Pending(pending),
        ) => {
            assert_eq!(
                pending.extent(),
                neovm_core::emacs_core::image_catalog::PendingExtent::Resolved,
                "an unchanged header probe still resolves the pending extent"
            );
            assert_eq!(pending.placement().layout(), ImageLayoutExtent::new(10, 20));
        }
        other => panic!(
            "expected Terminal(Pending(Resolved)) after unchanged header probe, got {other:?}"
        ),
    }
    assert_eq!(
        catalog.slot_moves(),
        0,
        "an unchanged header probe must not count as a slot move"
    );
}

#[test]
fn sync_resolve_accounts_emacs_cache_bytes_synchronously_before_gpu_ready() {
    use neomacs_display_protocol::ImageCacheUsage;
    use neomacs_display_runtime::render_thread::ImageUsageReconciliation;

    // 4x4 XPM with one transparent pixel ("None") -> RGBA (4*4*4 = 64) +
    // Cairo A8 clipping mask (stride align4(4)=4, 4*4 = 16) = 80 bytes.
    let xpm_with_mask = concat!(
        "/* XPM */\n",
        "static char *icon[] = {\n",
        "\"4 4 2 1\",\n",
        "\"  c None\",\n",
        "\"# c #ff0000\",\n",
        "\" ## \",\n",
        "\"####\",\n",
        "\"####\",\n",
        "\" ## \",\n",
        "};\n",
    );
    let xpm_opaque = concat!(
        "/* XPM */\n",
        "static char *opaque[] = {\n",
        "\"4 4 1 1\",\n",
        "\"# c #00ff00\",\n",
        "\"####\",\n",
        "\"####\",\n",
        "\"####\",\n",
        "\"####\",\n",
        "};\n",
    );

    let make_xpm_request = |tag: &str, data: &str| {
        let spec = Value::list(vec![
            Value::symbol("image"),
            Value::keyword(":type"),
            Value::symbol("xpm"),
            Value::keyword(":data"),
            Value::string(tag),
        ]);
        let items = list_to_vec(&spec).expect("test image spec is a list");
        ImageResolveRequest {
            font: neomacs_display_protocol::ImageFontContext::Standalone,
            spec: ImageSpecIdentity::from_lisp_spec(&spec).expect("test image spec"),
            identity: image_load_identity(&spec, &items),
            source: ImageResolveSource::Data(
                neovm_core::emacs_core::image_catalog::ImageDataSource::Isolated(
                    neovm_core::emacs_core::image_catalog::EncodedBytes::copy_of(data.as_bytes()),
                ),
            ),
            size: ImageSizeSpec::default(),
            rotation: Default::default(),
            colors: ImageColorContext::default(),
            color_symbols: Default::default(),
            platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            mask: Default::default(),
            animation: ImageAnimationPolicy::disabled(),
            frame: Default::default(),
            realization: Default::default(),
            failed_extent: Default::default(),
            file_plan: None,
            encoded_base_uri: None,
        }
    };

    let _ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    // Renderer stays in RendererPhase::NotStarted throughout the first half,
    // matching early startup while GPU discovery / pipeline compilation runs.
    let catalog = test_catalog(cmd_tx, None, Arc::clone(&metadata), None);
    let req_masked = make_xpm_request("sync-cache-masked", xpm_with_mask);
    let req_opaque = make_xpm_request("sync-cache-opaque", xpm_opaque);

    assert_eq!(catalog.cached_size_bytes(), 0);

    // First synchronous query immediately reports exact GNU Cairo bytes (RGBA + A8 mask).
    let load_masked = match catalog.resolve_sync(req_masked.clone(), ImageSizeLimit::UNLIMITED) {
        ImageSyncResolution::Ready(ready) => ready.load,
        other => panic!("expected Ready resolution for masked XPM, got {other:?}"),
    };
    assert_eq!(catalog.cached_size_bytes(), 80);

    // Repeating synchronous query before GPU upload must not double-count.
    assert!(matches!(
        catalog.resolve_sync(req_masked.clone(), ImageSizeLimit::UNLIMITED),
        ImageSyncResolution::Ready(_)
    ));
    assert_eq!(catalog.cached_size_bytes(), 80);

    // Second image adds its exact RGBA-only footprint (4*4*4 = 64).
    let load_opaque = match catalog.resolve_sync(req_opaque.clone(), ImageSizeLimit::UNLIMITED) {
        ImageSyncResolution::Ready(ready) => ready.load,
        other => panic!("expected Ready resolution for opaque XPM, got {other:?}"),
    };
    assert_eq!(catalog.cached_size_bytes(), 144);

    // Per-spec invalidation before GPU ready immediately subtracts its pending bytes.
    assert_eq!(
        catalog.invalidate(ImageInvalidation::Spec {
            spec: req_masked.spec.clone(),
        }),
        ImageInvalidationResult::Changed
    );
    assert_eq!(catalog.cached_size_bytes(), 64);

    // Whole-cache clear before GPU ready immediately drops remaining pending bytes to 0.
    let _ = catalog.invalidate(ImageInvalidation::All {
        cleared_after_presentation: 0,
    });
    assert_eq!(catalog.cached_size_bytes(), 0);

    // A post-clear synchronous decode before GPU ready must clear the post-clear
    // zero latch and immediately report the newly decoded image's bytes.
    let reloaded_masked = match catalog.resolve_sync(req_masked.clone(), ImageSizeLimit::UNLIMITED)
    {
        ImageSyncResolution::Ready(ready) => ready.load,
        other => panic!("expected Ready resolution after clear, got {other:?}"),
    };
    assert_ne!(reloaded_masked.image(), load_masked.image());
    assert_eq!(catalog.cached_size_bytes(), 80);

    // Simulated renderer GPU upload handoff keeps the exact total without dip or double-count.
    let mut reconciliation = ImageUsageReconciliation::default();
    reconciliation.record_settled(reloaded_masked);
    metadata.publish_cache_usage_reconciled(ImageCacheUsage::new(80, 0), &reconciliation);
    assert_eq!(catalog.cached_size_bytes(), 80);

    // Sequence retirement before GPU upload clears pending bytes for matching
    // pending entries so animation invalidation cannot leak pending bytes.
    let reloaded_opaque = match catalog.resolve_sync(req_opaque.clone(), ImageSizeLimit::UNLIMITED)
    {
        ImageSyncResolution::Ready(ready) => ready.load,
        other => panic!("expected Ready resolution for reloaded opaque XPM, got {other:?}"),
    };
    assert_ne!(reloaded_opaque.image(), load_opaque.image());
    assert_eq!(catalog.cached_size_bytes(), 144);
    assert_eq!(
        catalog.invalidate_animation(ImageAnimationInvalidation::Source(
            req_opaque.source.clone()
        )),
        ImageInvalidationResult::Changed
    );
    assert_eq!(catalog.cached_size_bytes(), 80);
}

// Apple file systems store only UTF-8 names, so the file cannot exist there.
#[cfg(all(unix, not(target_vendor = "apple")))]
#[test]
fn async_image_catalog_decodes_non_utf8_latin1_file_via_synced_env_and_file_plan() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp =
        neomacs_test_env::TestScratchDir::bounded("image-catalog-latin1").expect("scratch dir");
    let dir_str = tmp.path().to_str().expect("UTF-8 scratch dir");
    let latin1_dir_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"dir\xe9")).expect("rel dir");
    let latin1_dir = tmp.path().join(latin1_dir_rel);
    std::fs::create_dir(&latin1_dir).expect("create Latin-1 dir");
    let fixture = neomacs_infra::workspace_root().join("test/data/image/blank-100x200.png");
    let latin1_png_rel =
        ::neomacs_test_env::RelativeTestPath::new(OsStr::from_bytes(b"caf\xe9.png"))
            .expect("rel png");
    let latin1_png = latin1_dir.join(latin1_png_rel);
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::copy(&fixture, &latin1_png).expect("copy fixture PNG");

    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);

    // 1. Read-only layout lookup via synced ImagePathEnvironment (iso-8859-1 + relative search).
    let mut ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    ctx.set_variable("file-name-coding-system", Value::symbol("iso-8859-1"));
    ctx.set_variable(
        "x-bitmap-file-path",
        Value::list(vec![Value::string(format!("{dir_str}/dir\u{00e9}"))]),
    );
    catalog.sync_file_path_environment(
        neovm_core::emacs_core::image_path::capture_image_path_environment(&ctx),
    );
    let mut rel_req = file_request_on_active_heap("caf\u{00e9}.png");
    rel_req.size = ImageSizeSpec::default();
    let resolved = catalog.resolve_sync(rel_req, ImageSizeLimit::UNLIMITED);
    match resolved {
        ImageSyncResolution::Ready(ready) => {
            assert_eq!(ready.metadata.layout.dimensions(), (100, 200));
        }
        other => panic!("expected Ready resolution for iso-8859-1 relative image, got {other:?}"),
    }

    // 2. Evaluator-encoded Direct file_plan (non-UTF-8 bytes survive end-to-end).
    let mut abs_req =
        file_request_on_active_heap(&format!("{dir_str}/dir\u{00e9}/caf\u{00e9}.png"));
    abs_req.size = ImageSizeSpec::default();
    abs_req.file_plan = Some(EncodedImageFilePlan::Direct(
        EncodedImagePath::from_encoded_bytes(latin1_png.as_os_str().as_bytes().to_vec()),
    ));
    let resolved = catalog.resolve_sync(abs_req, ImageSizeLimit::UNLIMITED);
    match resolved {
        ImageSyncResolution::Ready(ready) => {
            assert_eq!(ready.metadata.layout.dimensions(), (100, 200));
        }
        other => {
            panic!("expected Ready resolution for EncodedImageFilePlan::Direct, got {other:?}")
        }
    }
}

#[test]
fn invalidate_dependency_matches_ascii_unibyte_and_multibyte_file_names() {
    let _ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let fixture = neomacs_infra::workspace_root().join("test/data/image/blank-100x200.png");
    let fixture_bytes = {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            fixture.as_os_str().as_bytes().to_vec()
        }
        #[cfg(not(unix))]
        {
            fixture.to_string_lossy().as_bytes().to_vec()
        }
    };
    let ascii_spelling = "/neomacs-test/ascii-invalidation.png";

    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let metadata = Arc::new(ImageRenderState::default());
    let catalog = test_catalog(cmd_tx, None, metadata, None);

    let unibyte_name = ImageFileName::from(&neovm_core::heap_types::LispString::from_unibyte(
        ascii_spelling.as_bytes().to_vec(),
    ));
    let multibyte_name = ImageFileName::from_utf8(ascii_spelling);

    let mut unibyte_req = file_request_on_active_heap(ascii_spelling);
    unibyte_req.source = ImageResolveSource::File(unibyte_name);
    unibyte_req.size = ImageSizeSpec::default();
    unibyte_req.file_plan = Some(EncodedImageFilePlan::Direct(
        EncodedImagePath::from_encoded_bytes(fixture_bytes),
    ));

    let mut multibyte_req = unibyte_req.clone();
    multibyte_req.source = ImageResolveSource::File(multibyte_name.clone());

    assert!(!catalog.has_cached_entry(&unibyte_req));
    let resolved = catalog.resolve_sync(unibyte_req.clone(), ImageSizeLimit::UNLIMITED);
    assert!(
        matches!(resolved, ImageSyncResolution::Ready(_)),
        "expected Ready resolution for unibyte ASCII path, got {resolved:?}"
    );
    assert!(catalog.has_cached_entry(&unibyte_req));
    assert!(catalog.has_cached_entry(&multibyte_req));

    assert_eq!(
        catalog.invalidate(ImageInvalidation::Dependency(ImageResolveSource::File(
            multibyte_name
        ))),
        ImageInvalidationResult::Changed,
        "multibyte ASCII clear-image-cache dependency must evict unibyte ASCII entry"
    );
    assert!(!catalog.has_cached_entry(&unibyte_req));
    assert!(!catalog.has_cached_entry(&multibyte_req));
}

#[cfg(unix)]
#[test]
fn image_path_snapshot_matches_live_encode_file_for_japanese_codecs() {
    let mut ctx = neovm_core::emacs_core::load_boot::create_bootstrap_evaluator_cached()
        .expect("bootstrap evaluator");
    let path = neovm_core::heap_types::LispString::from_utf8("/tmp/画像.png");

    for coding in ["japanese-shift-jis", "euc-jp"] {
        ctx.set_variable("file-name-coding-system", Value::symbol(coding));
        let live_plan =
            neovm_core::emacs_core::image_path::encode_image_file_plan_in_context(&mut ctx, &path)
                .unwrap_or_else(|err| panic!("live ENCODE_FILE failed for {coding}: {err:?}"));
        let env = neovm_core::emacs_core::image_path::capture_image_path_environment(&ctx);
        let snapshot_plan =
            neovm_core::emacs_core::image_path::encode_image_file_plan_with_env(&path, &env)
                .unwrap_or_else(|| panic!("snapshot ENCODE_FILE failed for {coding}"));
        assert_eq!(
            snapshot_plan, live_plan,
            "snapshot and live ENCODE_FILE must emit identical bytes for {coding}"
        );
        let EncodedImageFilePlan::Direct(encoded) = live_plan else {
            panic!("expected Direct plan for {coding}");
        };
        assert!(
            !encoded.as_bytes().contains(&b'?'),
            "{coding} must encode Japanese characters instead of '?' fallback: {:?}",
            encoded.as_bytes()
        );
    }
}
