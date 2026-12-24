use std::path::Path;
use std::time::{Duration, Instant};

use super::file_navigation_uri;
use crate::{
    BrowsingRelationship, NavigationTarget, StoragePartition, WebContentSize, WebProfileId,
    WebViewCommand, WebViewCreate, WebViewFrameTransport, WebViewId, WebViewPolicy, WebViewState,
    WebViewSystem, WebViewSystemConfig, WebViewWake,
};

#[test]
fn local_file_navigation_uses_a_percent_encoded_file_uri() {
    assert_eq!(
        file_navigation_uri(Path::new("/tmp/web view#1.html")).as_deref(),
        Ok("file:///tmp/web%20view%231.html")
    );
}

/// Create a WPE web view, load a page, then destroy it.
///
/// `G_DEBUG=fatal-criticals` is installed before the reactor thread starts, so
/// a shutdown `g_object_unref` of a non-object aborts this process instead of
/// only logging. Nextest runs this test in its own process.
#[test]
fn webview_create_destroy_cycle_exits_clean_under_fatal_criticals() {
    if super::sys::require_wpe_for_test().is_none() {
        return;
    }
    // SAFETY: this is the only thread so far. GLib reads `G_DEBUG` from the
    // process environment on its first log, which happens on the reactor
    // thread spawned below.
    unsafe {
        std::env::set_var("G_DEBUG", "fatal-criticals");
    }

    let (mut system, id) = create_pixel_view();

    let deadline = Instant::now() + Duration::from_secs(25);
    let mut saw_frame = false;
    let mut saw_failure = None;
    let mut events = Vec::new();
    while Instant::now() < deadline {
        system.service();
        for event in system.drain_events() {
            if let crate::WebViewEvent::Failed { error, .. } = &event {
                saw_failure = Some(error.clone());
            }
            events.push(event);
        }
        if system.take_frame(id).is_some() {
            saw_frame = true;
            break;
        }
        if matches!(
            system.state(id),
            Some(WebViewState::Failed | WebViewState::Ready)
        ) && saw_failure.is_some()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let state = system.state(id);
    drop(system);

    assert!(
        saw_failure.is_none(),
        "webview create failed before destroy: {saw_failure:?} state={state:?} events={events:?}"
    );
    assert!(
        saw_frame,
        "webview produced no frame within 25s (state={state:?} events={events:?}); destroy did not cover a loaded page"
    );
}

#[test]
fn reactor_startup_does_not_mutate_process_environment() {
    // SAFETY: nextest runs each test in its own process, and before spawning
    // the reactor the only other thread is libtest's parked main thread.
    unsafe {
        std::env::remove_var("WPE_DRM_DEVICE");
        std::env::remove_var("WPE_DRM_RENDER_NODE");
    }

    // Spawn the reactor directly so the lazy LinuxPlatform wrapper does not
    // skip `WpeRuntime::new` before drop joins the thread.
    let reactor = super::reactor::WpeReactorHandle::spawn(
        WebViewSystemConfig {
            profile_root: None,
            profile_slot_policy: Default::default(),
            frame_transport: WebViewFrameTransport::SoftwarePixels,
            dma_buf_import_formats: Default::default(),
        },
        WebViewWake::noop(),
    );

    // Joining the reactor thread on drop ensures `WpeRuntime::new` has run to
    // completion on the background reactor thread.
    drop(reactor);

    assert_eq!(
        std::env::var_os("WPE_DRM_DEVICE"),
        None,
        "WpeRuntime::new must not call std::env::set_var on the reactor thread"
    );
    assert_eq!(
        std::env::var_os("WPE_DRM_RENDER_NODE"),
        None,
        "WpeRuntime::new must not call std::env::set_var on the reactor thread"
    );
}

#[test]
fn disabled_wpe_runtime_degrades_gracefully_without_crashing() {
    // SAFETY: nextest runs each test in its own isolated process.
    unsafe {
        std::env::set_var(super::sys::DISABLE_WPE_ENV, "1");
    }

    assert!(!WebViewSystem::is_runtime_available());
    assert!(matches!(
        WebViewSystem::runtime_availability(),
        crate::WebViewRuntimeAvailability::Unavailable { .. }
    ));

    let (mut system, id) = create_pixel_view();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut failed_error = None;
    while Instant::now() < deadline && failed_error.is_none() {
        system.service();
        for event in system.drain_events() {
            if let crate::WebViewEvent::Failed {
                id: failed_id,
                error,
                ..
            } = event
                && failed_id == id
            {
                failed_error = Some(error);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let error = failed_error.expect("create must fail cleanly when WPE runtime is unavailable");
    assert!(
        error.contains(super::sys::DISABLE_WPE_ENV),
        "unexpected error message: {error}"
    );
    assert_eq!(system.state(id), Some(WebViewState::Failed));
}

#[test]
fn configure_before_threads_exports_drm_override_while_single_threaded() {
    // SAFETY: nextest runs each test in its own process, and the only other
    // thread is libtest's parked main thread.
    unsafe {
        std::env::remove_var("WPE_DRM_DEVICE");
        std::env::set_var("WPE_DRM_RENDER_NODE", "/dev/dri/renderD-test-override");
        crate::configure_before_threads();
    }

    assert_eq!(
        std::env::var_os("WPE_DRM_DEVICE").as_deref(),
        Some(std::ffi::OsStr::new("/dev/dri/renderD-test-override"))
    );
    assert_eq!(
        std::env::var_os("WPE_DRM_RENDER_NODE").as_deref(),
        Some(std::ffi::OsStr::new("/dev/dri/renderD-test-override"))
    );
}

fn create_pixel_view() -> (WebViewSystem, WebViewId) {
    let mut system = WebViewSystem::new(
        WebViewSystemConfig {
            profile_root: None,
            profile_slot_policy: Default::default(),
            frame_transport: WebViewFrameTransport::SoftwarePixels,
            dma_buf_import_formats: Default::default(),
        },
        WebViewWake::noop(),
    )
    .expect("WPE webview system");

    let id = WebViewId::new(1);
    system
        .command(WebViewCommand::Create(WebViewCreate {
            id,
            storage: StoragePartition::Ephemeral(WebProfileId::new(1)),
            relationship: BrowsingRelationship::Independent,
            initial_size: WebContentSize::new(64, 64).expect("nonzero size"),
            policy: WebViewPolicy::default(),
            initial_navigation: Some(NavigationTarget::Html {
                contents: "<html><body style='background:#ff00ff'>x</body></html>".to_owned(),
                base_uri: None,
            }),
        }))
        .expect("submit webview create");

    (system, id)
}

#[test]
fn backing_scale_clamps_oversize_hidpi_views_to_buffer_dimension_ceiling() {
    use neomacs_display_protocol::DeviceScale;

    let normal = super::view::WpeBackingScale::resolve(64, 64, DeviceScale::new(1.5).unwrap());
    assert_eq!(normal.get(), 1.5);

    let oversize =
        super::view::WpeBackingScale::resolve(5_000, 3_000, DeviceScale::new(2.0).unwrap());
    assert!(oversize.get() < 2.0);
    assert!((5_000.0 * oversize.get()).ceil() as u32 <= 8_192);
    assert!((5_000.0 * f64::from(oversize.as_f32())).ceil() as u32 <= 8_192);
    assert!((5_000.0 * oversize.get()).ceil() as u32 >= 8_191);

    // f32 narrowing boundary: `8192.0 / 4097.0` rounds up when cast to f32.
    let f32_boundary =
        super::view::WpeBackingScale::resolve(4_097, 100, DeviceScale::new(2.0).unwrap());
    assert!((4_097.0 * f64::from(f32_boundary.as_f32())).ceil() <= 8_192.0);
    assert!((4_097.0 * f32_boundary.get()).ceil() <= 8_192.0);

    // Logical dimension exceeding 8_192 clamps below 1.0 (both landscape and portrait).
    let wide = super::view::WpeBackingScale::resolve(10_000, 1_000, DeviceScale::ONE);
    assert!(wide.get() < 1.0);
    assert!((10_000.0 * wide.get()).ceil() <= 8_192.0);
    let tall = super::view::WpeBackingScale::resolve(1_000, 10_000, DeviceScale::ONE);
    assert_eq!(tall, wide);

    // Shrinking back restores the full requested scale.
    let recovered =
        super::view::WpeBackingScale::resolve(2_000, 1_500, DeviceScale::new(2.0).unwrap());
    assert_eq!(recovered.get(), 2.0);

    // Extreme dimensions and tiny positive scales stay finite, positive, and bounded.
    let huge = super::view::WpeBackingScale::resolve(u32::MAX, 100, DeviceScale::ONE);
    assert!(huge.get() > 0.0);
    assert!((f64::from(u32::MAX) * huge.get()).ceil() <= 8_192.0);
    let tiny =
        super::view::WpeBackingScale::resolve(64, 64, DeviceScale::new(f32::MIN_POSITIVE).unwrap());
    assert_eq!(tiny.as_f32(), f32::MIN_POSITIVE);

    let zero = super::view::WpeBackingScale::resolve(0, 0, DeviceScale::new(2.0).unwrap());
    assert_eq!(zero.get(), 2.0);
}

#[test]
fn presentation_scale_changes_pixel_buffer_without_a_model_resize() {
    if super::sys::require_wpe_for_test().is_none() {
        return;
    }
    use crate::{
        HostWindowId, ResolvedWebViewPlacement, ResolvedWebViewScene, ScriptRequest,
        ScriptRequestId, ScriptWorld, WebValue, WebViewCommand, WebViewEvent, WebViewFrame,
        WebViewOccurrenceId, WebViewSceneRevision,
    };
    use neomacs_display_protocol::{DeviceScale, DisplayWindowId, RootSurfaceRect};
    let (mut system, id) = create_pixel_view();
    let rect = RootSurfaceRect::new(0., 0., 64., 64.).unwrap();
    let shifted_rect = RootSurfaceRect::new(4., 0., 64., 64.).unwrap();
    let mut revision = 0_u64;
    for (req_id, scale, expected) in [(1_u64, 1.5_f32, 96_u32), (2_u64, 1.0_f32, 64_u32)] {
        revision += 1;
        let placement = ResolvedWebViewPlacement::new(
            id,
            WebViewOccurrenceId::new(1),
            DisplayWindowId::new(1),
            rect,
            rect,
            DeviceScale::new(scale).unwrap(),
        )
        .unwrap();
        let scene = ResolvedWebViewScene::try_new(
            HostWindowId::new(1),
            WebViewSceneRevision::new(revision),
            vec![placement],
        )
        .unwrap();
        system.synchronize_presentation(scene).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut last = None;
        loop {
            system.service();
            for event in system.drain_events() {
                assert!(
                    !matches!(event, WebViewEvent::Failed { .. }),
                    "unexpected webview failure at scale {scale}: {event:?}"
                );
            }
            if let Some(WebViewFrame::Pixels(frame)) = system.take_frame(id) {
                last = Some((frame.width(), frame.height()));
                if last == Some((expected, expected)) {
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "scale {scale}: expected {expected}px square, got {last:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        // Now that the view is Ready, shift the placement origin at the same
        // DeviceScale so WebViewSystem dispatches `LinuxPlatform::present()`
        // and exercises `LinuxView::last_scale` deduplication.
        revision += 1;
        let shifted_placement = ResolvedWebViewPlacement::new(
            id,
            WebViewOccurrenceId::new(1),
            DisplayWindowId::new(1),
            shifted_rect,
            shifted_rect,
            DeviceScale::new(scale).unwrap(),
        )
        .unwrap();
        let shifted_scene = ResolvedWebViewScene::try_new(
            HostWindowId::new(1),
            WebViewSceneRevision::new(revision),
            vec![shifted_placement],
        )
        .unwrap();
        system.synchronize_presentation(shifted_scene).unwrap();

        // Confirm CSS viewport stayed 64x64 while devicePixelRatio tracked the scale.
        system
            .command(WebViewCommand::EvaluateScript(ScriptRequest {
                request: ScriptRequestId::new(req_id),
                view: id,
                source: "[window.devicePixelRatio, window.innerWidth, window.innerHeight]"
                    .to_owned(),
                world: ScriptWorld::Page,
            }))
            .expect("submit viewport probe script");
        let script_deadline = Instant::now() + Duration::from_secs(10);
        let mut metrics = None;
        while metrics.is_none() {
            system.service();
            for event in system.drain_events() {
                match event {
                    WebViewEvent::Failed { .. } => {
                        panic!("unexpected webview failure during script probe: {event:?}");
                    }
                    WebViewEvent::ScriptFinished {
                        request, result, ..
                    } if request.get() == req_id => {
                        let Ok(WebValue::Array(values)) = result else {
                            panic!("script probe failed at scale {scale}: {result:?}");
                        };
                        metrics = Some(values);
                    }
                    _ => {}
                }
            }
            if metrics.is_none() {
                assert!(
                    Instant::now() < script_deadline,
                    "timed out waiting for viewport script probe at scale {scale}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        assert_eq!(
            metrics,
            Some(vec![
                WebValue::Number(f64::from(scale)),
                WebValue::Number(64.0),
                WebValue::Number(64.0),
            ]),
            "scale {scale}: CSS viewport or devicePixelRatio drifted"
        );
    }
}
