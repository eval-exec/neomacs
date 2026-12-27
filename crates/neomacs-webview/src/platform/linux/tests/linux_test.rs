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

#[test]
fn linux_wpe_history_zoom_find_stop_cookies_and_synthetic_keys_work_live() {
    use std::num::NonZeroI32;
    use std::time::{Duration, Instant};

    use crate::{
        FindAction, HistoryAction, SyntheticKeyPress, WebFindOptions, WebViewEvent,
        WebViewModifiers, ZoomDelta,
    };

    if !WebViewSystem::is_runtime_available() {
        return;
    }

    let scratch = neomacs_test_env::TestScratchDir::new("wpe-issue-1484").unwrap();
    let mut system = WebViewSystem::new(
        WebViewSystemConfig {
            profile_root: Some(scratch.join("profiles")),
            frame_transport: WebViewFrameTransport::SoftwarePixels,
            ..WebViewSystemConfig::default()
        },
        WebViewWake::noop(),
    )
    .expect("create WPE WebViewSystem");

    let id = WebViewId::new(77);
    system
        .command(WebViewCommand::Create(WebViewCreate {
            id,
            storage: StoragePartition::Persistent(WebProfileId::new(77)),
            relationship: BrowsingRelationship::Independent,
            initial_size: WebContentSize::new(320, 240).unwrap(),
            policy: WebViewPolicy::default(),
            initial_navigation: None,
        }))
        .expect("create webview");

    // Set cookie storage file BEFORE view reaches Ready (mirrors lisp/xwidget.el:848).
    let cookie_path = scratch.join("cookies.txt");
    system
        .command(WebViewCommand::SetCookieStorageFile {
            id,
            path: cookie_path,
        })
        .expect("queue cookie storage file while creating");

    let wait_ready_deadline = Instant::now() + Duration::from_secs(10);
    while system.state(id) != Some(WebViewState::Ready) {
        system.service();
        let _ = system.drain_events();
        assert!(
            Instant::now() < wait_ready_deadline,
            "timed out waiting for WPE webview Ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Load two distinct data URIs to populate a real back-forward list.
    let mut latest_history = crate::WebHistorySnapshot::default();
    for (page, title) in [
        (
            "data:text/html,<title>Page1</title><input id='box'><p>needle alpha needle</p>",
            "Page1",
        ),
        (
            "data:text/html,<title>Page2</title><p>second page</p>",
            "Page2",
        ),
    ] {
        system
            .command(WebViewCommand::Navigate {
                id,
                target: NavigationTarget::Uri(page.to_owned()),
            })
            .expect("navigate");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut saw_title = false;
        while !saw_title {
            system.service();
            for event in system.drain_events() {
                match event {
                    WebViewEvent::TitleChanged { title: got, .. } if got == title => {
                        saw_title = true;
                    }
                    WebViewEvent::HistoryChanged { history, .. } => {
                        latest_history = history;
                    }
                    _ => {}
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for {title}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // Confirm HistoryChanged reported Page1 in back and Page2 as current.
    let hist_deadline = Instant::now() + Duration::from_secs(5);
    while !(latest_history
        .current
        .as_ref()
        .is_some_and(|item| item.title == "Page2")
        && latest_history.back.iter().any(|item| item.title == "Page1"))
    {
        system.service();
        for event in system.drain_events() {
            if let WebViewEvent::HistoryChanged { history, .. } = event {
                latest_history = history;
            }
        }
        assert!(
            Instant::now() < hist_deadline,
            "timed out waiting for HistoryChanged with Page1 in back list; latest={latest_history:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Navigate back via GoToRelative(-1) and verify Page1 returns.
    system
        .command(WebViewCommand::History {
            id,
            action: HistoryAction::GoToRelative(NonZeroI32::new(-1).unwrap()),
        })
        .expect("go back via relative index");
    let back_deadline = Instant::now() + Duration::from_secs(10);
    let mut back_to_page1 = false;
    while !back_to_page1 {
        system.service();
        for event in system.drain_events() {
            if let WebViewEvent::TitleChanged { title, .. } = event
                && title == "Page1"
            {
                back_to_page1 = true;
            }
        }
        assert!(
            Instant::now() < back_deadline,
            "timed out waiting to return to Page1"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Exercise Reload, StopLoading, AdjustZoom, Find lifecycle, SyntheticKeyPress, and LoadHtml.
    system
        .command(WebViewCommand::History {
            id,
            action: HistoryAction::Reload,
        })
        .expect("reload");
    system
        .command(WebViewCommand::AdjustZoom {
            id,
            delta: ZoomDelta::new(0.25).unwrap(),
        })
        .expect("zoom in");
    system
        .command(WebViewCommand::Find {
            id,
            action: FindAction::Search {
                query: "needle".to_owned(),
                options: WebFindOptions::CASE_INSENSITIVE | WebFindOptions::WRAP_AROUND,
            },
        })
        .expect("find search");
    system
        .command(WebViewCommand::Find {
            id,
            action: FindAction::Next,
        })
        .expect("find next");
    system
        .command(WebViewCommand::Find {
            id,
            action: FindAction::Previous,
        })
        .expect("find previous");
    system
        .command(WebViewCommand::Find {
            id,
            action: FindAction::Finish,
        })
        .expect("find finish");
    system
        .command(WebViewCommand::SyntheticKeyPress {
            id,
            key: SyntheticKeyPress {
                key_value: b'x' as u32,
                modifiers: WebViewModifiers::empty(),
            },
        })
        .expect("synthetic key press");
    system
        .command(WebViewCommand::StopLoading { id })
        .expect("stop loading");
    system
        .command(WebViewCommand::Navigate {
            id,
            target: NavigationTarget::Html {
                contents: "<title>InlineHTML</title><p>ok</p>".to_owned(),
                base_uri: Some("about:blank".to_owned()),
            },
        })
        .expect("load html");

    let html_deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_html = false;
    while !saw_html {
        system.service();
        for event in system.drain_events() {
            match event {
                WebViewEvent::Failed { .. } => {
                    panic!("unexpected WPE command failure: {event:?}");
                }
                WebViewEvent::TitleChanged { title, .. } if title == "InlineHTML" => {
                    saw_html = true;
                }
                _ => {}
            }
        }
        if !saw_html {
            assert!(
                Instant::now() < html_deadline,
                "timed out waiting for InlineHTML title"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Dropping a `WebViewSystem` and creating a second one in the same process
/// must reuse WebKit's process-lifetime `RunLoop::mainSingleton()` thread
/// instead of exiting it (which invokes `RunLoop::threadWillExit()` and leaves
/// `s_mainRunLoop` dangling).
#[test]
fn sequential_webview_systems_in_same_process_render_and_drop_cleanly() {
    if super::sys::require_wpe_for_test().is_none() {
        return;
    }

    for cycle in 1..=2 {
        let (mut system, id) = create_pixel_view();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut saw_frame = false;
        let mut saw_failure = None;
        while Instant::now() < deadline {
            system.service();
            for event in system.drain_events() {
                if let crate::WebViewEvent::Failed { error, .. } = event {
                    saw_failure = Some(error);
                }
            }
            if system.take_frame(id).is_some() {
                saw_frame = true;
                break;
            }
            if saw_failure.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            saw_failure.is_none(),
            "cycle {cycle}: webview failed: {saw_failure:?}"
        );
        assert!(saw_frame, "cycle {cycle}: webview produced no frame");
        drop(system);
    }
}

/// Issue #1507: dropping `WebViewSystem` while the NetworkProcess `ReceiveQueue`
/// is actively delivering IPC messages must never deadlock in
/// `WpeReactorHandle::drop` / `WTF::RunLoop::threadWillExit()`.
#[test]
fn drop_during_active_network_ipc_completes_without_hanging() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    if super::sys::require_wpe_for_test().is_none() {
        return;
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind local test HTTP server");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let ticks = Arc::new(AtomicUsize::new(0));
    let server_stop = Arc::clone(&stop);
    let server_ticks = Arc::clone(&ticks);
    listener.set_nonblocking(true).unwrap();

    let server = std::thread::spawn(move || {
        let page = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n\
            <html><body><script>\
            for (let k = 0; k < 6; k++) {\
              (async function loop() {\
                for (;;) {\
                  try { await fetch('/tick?r=' + Math.random()); } catch (_) {}\
                }\
              })();\
            }\
            </script></body></html>";
        let tick = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\nContent-Length: 2\r\n\r\nok";
        while !server_stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let mut buf = [0_u8; 512];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("GET /tick") {
                        server_ticks.fetch_add(1, Ordering::Relaxed);
                        let _ = stream.write_all(tick.as_bytes());
                    } else {
                        let _ = stream.write_all(page.as_bytes());
                    }
                    let _ = stream.flush();
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => break,
            }
        }
    });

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
            initial_navigation: Some(NavigationTarget::Uri(format!("http://127.0.0.1:{port}/"))),
        }))
        .expect("submit webview create");

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && ticks.load(Ordering::Relaxed) < 10 {
        system.service();
        let _ = system.drain_events();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        ticks.load(Ordering::Relaxed) >= 10,
        "page never started active network fetches (ticks={})",
        ticks.load(Ordering::Relaxed)
    );

    let drop_start = Instant::now();
    drop(system);
    let elapsed = drop_start.elapsed();

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    assert!(
        elapsed < Duration::from_secs(5),
        "WebViewSystem::drop took {elapsed:?} during active network IPC"
    );
}

/// Dropping a `WebViewSystem` must synchronously release its exclusive
/// `ProfileSlot` before `drop` returns so a successor in the same process can
/// immediately acquire the same slot on the shared process-lifetime reactor.
#[test]
fn exclusive_profile_slot_is_released_synchronously_when_system_drops() {
    if super::sys::require_wpe_for_test().is_none() {
        return;
    }

    let scratch = neomacs_test_env::TestScratchDir::new("wpe-exclusive-slot-reacquire").unwrap();
    let profile_root = scratch.join("profiles");

    for cycle in 1..=2 {
        let mut system = WebViewSystem::new(
            WebViewSystemConfig {
                profile_root: Some(profile_root.clone()),
                profile_slot_policy: crate::ProfileSlotPolicy::Exclusive,
                frame_transport: WebViewFrameTransport::SoftwarePixels,
                dma_buf_import_formats: Default::default(),
            },
            WebViewWake::noop(),
        )
        .expect("WPE webview system");

        let id = WebViewId::new(cycle);
        system
            .command(WebViewCommand::Create(WebViewCreate {
                id,
                storage: StoragePartition::Persistent(WebProfileId::new(1)),
                relationship: BrowsingRelationship::Independent,
                initial_size: WebContentSize::new(64, 64).expect("nonzero size"),
                policy: WebViewPolicy::default(),
                initial_navigation: Some(NavigationTarget::Html {
                    contents: "<html><body style='background:#00ff00'>ok</body></html>".to_owned(),
                    base_uri: None,
                }),
            }))
            .expect("submit webview create");

        let deadline = Instant::now() + Duration::from_secs(15);
        let mut saw_frame = false;
        let mut saw_failure = None;
        while Instant::now() < deadline {
            system.service();
            for event in system.drain_events() {
                if let crate::WebViewEvent::Failed { error, .. } = event {
                    saw_failure = Some(error);
                }
            }
            if system.take_frame(id).is_some() {
                saw_frame = true;
                break;
            }
            if saw_failure.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            saw_failure.is_none(),
            "cycle {cycle}: exclusive profile webview failed: {saw_failure:?}"
        );
        assert!(
            saw_frame,
            "cycle {cycle}: exclusive profile webview produced no frame"
        );
        drop(system);
        assert!(
            !profile_root.join(".neomacs-profile.owner").exists(),
            "cycle {cycle}: owner record must be removed before WebViewSystem::drop returns"
        );
    }
}

/// Two concurrent `WebViewSystem` instances in the same process multiplex onto
/// the single process-lifetime WPE reactor thread cleanly; dropping one does
/// not disrupt the other.
#[test]
fn concurrent_webview_systems_in_same_process_share_reactor_cleanly() {
    if super::sys::require_wpe_for_test().is_none() {
        return;
    }

    let (mut system_a, id_a) = create_pixel_view();
    let (mut system_b, id_b) = create_pixel_view();

    let wait_for_frame = |system: &mut WebViewSystem, id: WebViewId, label: &str| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            system.service();
            for event in system.drain_events() {
                if let crate::WebViewEvent::Failed { error, .. } = event {
                    panic!("{label}: webview failed: {error}");
                }
            }
            if system.take_frame(id).is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("{label}: no frame produced within 15s");
    };

    wait_for_frame(&mut system_a, id_a, "system_a initial");
    wait_for_frame(&mut system_b, id_b, "system_b initial");

    // End session A while session B remains live and continues navigating.
    drop(system_a);

    system_b
        .command(WebViewCommand::Navigate {
            id: id_b,
            target: NavigationTarget::Html {
                contents: "<title>still-alive</title><html><body style='margin:0;background:#0000ff'></body></html>"
                    .to_owned(),
                base_uri: None,
            },
        })
        .expect("navigate system_b after system_a drop");

    // Wait specifically for both the new title and a blue pixel frame (BGRA:
    // [255, 0, 0, 255]) so any trailing magenta frame from the initial page
    // cannot satisfy this assertion.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_title = false;
    let mut saw_blue_frame = false;
    while Instant::now() < deadline && !(saw_title && saw_blue_frame) {
        system_b.service();
        for event in system_b.drain_events() {
            match event {
                crate::WebViewEvent::Failed { error, .. } => {
                    panic!("system_b failed after system_a drop: {error}");
                }
                crate::WebViewEvent::TitleChanged { title, .. } if title == "still-alive" => {
                    saw_title = true;
                }
                _ => {}
            }
        }
        if let Some(crate::WebViewFrame::Pixels(frame)) = system_b.take_frame(id_b)
            && frame
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|bgra| bgra[0] > 200 && bgra[1] < 50 && bgra[2] < 50 && bgra[3] == 255)
        {
            saw_blue_frame = true;
        }
        if !(saw_title && saw_blue_frame) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(
        saw_title && saw_blue_frame,
        "system_b did not complete blue navigation after system_a drop (saw_title={saw_title}, saw_blue_frame={saw_blue_frame})"
    );

    drop(system_b);
}
