//! Native regression for #950, run through the public presentation API.
//!
//! AppKit requires its event loop and WKWebView on the process main thread.
//! This executable implements the small libtest list/run protocol nextest uses
//! rather than moving AppKit work onto libtest's worker threads.
#[cfg(target_os = "macos")]
mod probe {
    use neomacs_display_protocol::{DeviceScale, DisplayWindowId, RootSurfaceRect};
    use neomacs_webview::*;
    use objc2::{ClassType, rc::Retained};
    use objc2_app_kit::NSView;
    use objc2_foundation::NSObjectProtocol;
    use objc2_web_kit::WKWebView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use serde_json::{Value, json};
    use std::{
        cell::RefCell,
        rc::Rc,
        sync::Arc,
        time::{Duration, Instant},
    };
    use winit::{
        application::ApplicationHandler,
        event::WindowEvent,
        event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
        window::{Window, WindowId},
    };

    const CASES: [(&str, f32, [f32; 4], [f32; 4]); 11] = [
        (
            "single-1",
            1.,
            [10., 64., 630., 574.],
            [10., 64., 630., 574.],
        ),
        (
            "right-1",
            1.,
            [343., 64., 297., 574.],
            [343., 64., 297., 574.],
        ),
        (
            "lower-right-1",
            1.,
            [343., 358., 297., 280.],
            [343., 358., 297., 280.],
        ),
        (
            "clipped-1",
            1.,
            [343., 358., 297., 280.],
            [353., 378., 200., 190.],
        ),
        (
            "single-2",
            2.,
            [10., 64., 630., 574.],
            [10., 64., 630., 574.],
        ),
        (
            "right-2",
            2.,
            [343., 64., 297., 574.],
            [343., 64., 297., 574.],
        ),
        (
            "lower-right-2",
            2.,
            [343., 358., 297., 280.],
            [343., 358., 297., 280.],
        ),
        (
            "clipped-2",
            2.,
            [343., 358., 297., 280.],
            [353., 378., 200., 190.],
        ),
        (
            "single-2-repeat",
            2.,
            [10., 64., 630., 574.],
            [10., 64., 630., 574.],
        ),
        (
            "single-2-repeat-again",
            2.,
            [10., 64., 630., 574.],
            [10., 64., 630., 574.],
        ),
        (
            "single-1-after-2",
            1.,
            [10., 64., 630., 574.],
            [10., 64., 630., 574.],
        ),
    ];
    #[derive(Clone, Copy)]
    enum ProbeState {
        Sampling { index: usize },
        Finished,
    }

    struct App {
        window: Option<Arc<dyn Window>>,
        host: Option<Retained<NSView>>,
        system: Option<WebViewSystem>,
        state: ProbeState,
        changed: Instant,
        script_sent: bool,
        dom: Value,
        results: Rc<RefCell<Vec<Value>>>,
    }
    impl App {
        fn place(&mut self, index: usize) {
            let (_, scale, c, v) = CASES[index];
            let system = self.system.as_mut().unwrap();
            system
                .command(WebViewCommand::SetModelSize {
                    id: WebViewId::new(1),
                    size: WebContentSize::new(c[2] as u32, c[3] as u32).unwrap(),
                })
                .unwrap();
            let content = RootSurfaceRect::new(c[0], c[1], c[2], c[3]).unwrap();
            let visible = RootSurfaceRect::new(v[0], v[1], v[2], v[3]).unwrap();
            let p = ResolvedWebViewPlacement::new(
                WebViewId::new(1),
                WebViewOccurrenceId::new(index as u64 + 1),
                DisplayWindowId::new(7),
                content,
                visible,
                DeviceScale::new(scale).unwrap(),
            )
            .unwrap();
            system
                .synchronize_presentation(
                    ResolvedWebViewScene::try_new(
                        HostWindowId::new(1),
                        WebViewSceneRevision::new(index as u64 + 1),
                        vec![p],
                    )
                    .unwrap(),
                )
                .unwrap();
            self.changed = Instant::now();
            self.script_sent = false;
            self.dom = Value::Null;
        }
        fn sample(&mut self, index: usize) {
            let (label, scale, c, v) = CASES[index];
            let host = self.host.as_ref().unwrap();
            let clip = host
                .subviews()
                .iter()
                .find(|view| {
                    view.subviews()
                        .iter()
                        .any(|child| child.isKindOfClass(WKWebView::class()))
                })
                .expect("presented browser clip view");
            let web = clip
                .subviews()
                .iter()
                .find(|child| child.isKindOfClass(WKWebView::class()))
                .expect("presented WKWebView");
            let cf = clip.frame();
            let wf = web.frame();
            let expected_y = if host.isFlipped() {
                f64::from(v[1])
            } else {
                host.bounds().size.height - f64::from(v[1] + v[3])
            };
            let actual = [
                cf.origin.x,
                cf.origin.y,
                cf.size.width,
                cf.size.height,
                wf.origin.x,
                wf.origin.y,
                wf.size.width,
                wf.size.height,
            ];
            let expected = [
                f64::from(v[0]),
                expected_y,
                f64::from(v[2]),
                f64::from(v[3]),
                -f64::from(v[0] - c[0]),
                -f64::from(v[1] - c[1]),
                f64::from(c[2]),
                f64::from(c[3]),
            ];
            let native_geometry_matches = actual
                .iter()
                .zip(expected)
                .all(|(a, e)| (a - e).abs() < 0.01);
            let dom_matches = self.dom["width"].as_f64() == Some(f64::from(c[2]))
                && self.dom["height"].as_f64() == Some(f64::from(c[3]))
                && self.dom["dpr"].as_f64() == Some(self.window.as_ref().unwrap().scale_factor())
                && self.dom["visualScale"].as_f64() == Some(1.0);
            let pass = native_geometry_matches && dom_matches;
            let record = json!({"case":label,"placement_scale":scale,"window_backing_scale":self.window.as_ref().unwrap().scale_factor(),"host_flipped":host.isFlipped(),"host_height":host.bounds().size.height,"actual_clip_and_web":actual,"expected_point_rects":expected,"dom":self.dom,"pass":pass});
            println!("RETINA950 {}", record);
            self.results.borrow_mut().push(record);
        }
    }
    impl ApplicationHandler for App {
        fn can_create_surfaces(&mut self, e: &dyn ActiveEventLoop) {
            if self.window.is_some() {
                return;
            }
            let ProbeState::Sampling { index } = self.state else {
                return;
            };
            let win: Arc<dyn Window> = Arc::from(
                e.create_window(
                    winit::window::WindowAttributes::default()
                        .with_title("Neomacs Retina950 geometry probe")
                        .with_surface_size(winit::dpi::LogicalSize::new(1000., 800.)),
                )
                .unwrap(),
            );
            let RawWindowHandle::AppKit(h) = win.window_handle().unwrap().as_raw() else {
                panic!("AppKit window required")
            };
            // SAFETY: winit owns a live NSView, retained for this main-thread probe.
            let host = unsafe { Retained::retain(h.ns_view.as_ptr().cast::<NSView>()).unwrap() };
            let mut system =
                WebViewSystem::new(WebViewSystemConfig::default(), WebViewWake::noop()).unwrap();
            system.register_host(HostWindowId::new(1), WebViewHost::new(win.clone()));
            system.command(WebViewCommand::Create(WebViewCreate{id:WebViewId::new(1),storage:StoragePartition::Ephemeral(WebProfileId::new(950)),relationship:BrowsingRelationship::Independent,initial_size:WebContentSize::new(630,574).unwrap(),policy:WebViewPolicy::default(),initial_navigation:Some(NavigationTarget::Html{contents:"<!doctype html><meta charset='utf-8'><style>html,body{margin:0;padding:0}</style><p>Retina probe</p>".into(),base_uri:None})})).unwrap();
            self.window = Some(win);
            self.host = Some(host);
            self.system = Some(system);
            self.place(index);
        }
        fn window_event(&mut self, e: &dyn ActiveEventLoop, _: WindowId, event: WindowEvent) {
            if matches!(event, WindowEvent::CloseRequested) {
                self.state = ProbeState::Finished;
                e.exit();
            }
        }
        fn about_to_wait(&mut self, e: &dyn ActiveEventLoop) {
            // exit() requests shutdown; AppKit can still deliver a final callback.
            // Finished callbacks must not service or index another geometry case.
            let ProbeState::Sampling { index } = self.state else {
                return;
            };
            if let Some(system) = self.system.as_mut() {
                system.service();
                if self.changed.elapsed() > Duration::from_secs(1) && !self.script_sent {
                    system.command(WebViewCommand::EvaluateScript(ScriptRequest{request:ScriptRequestId::new(index as u64+1),view:WebViewId::new(1),source:"JSON.stringify({width:innerWidth,height:innerHeight,dpr:devicePixelRatio,visualScale:visualViewport.scale})".into(),world:ScriptWorld::Page})).unwrap();
                    self.script_sent = true;
                }
                for ev in system.drain_events() {
                    if let WebViewEvent::ScriptFinished {
                        request, result, ..
                    } = ev
                    {
                        if request.get() == index as u64 + 1 {
                            self.dom = match result {
                                Ok(WebValue::String(s)) => {
                                    serde_json::from_str(&s).unwrap_or(json!(s))
                                }
                                other => json!(format!("{other:?}")),
                            };
                        }
                    }
                }
                if self.changed.elapsed() > Duration::from_secs(2) {
                    self.sample(index);
                    let next = index + 1;
                    if next == CASES.len() {
                        self.state = ProbeState::Finished;
                        e.exit();
                        // Requesting exit may leave a final native callback queued.
                        // Exercise that callback before run_app has returned.
                        let completed = self.results.borrow().len();
                        assert_eq!(completed, CASES.len());
                        self.about_to_wait(e);
                        assert_eq!(self.results.borrow().len(), completed);
                        println!("RETINA950_TERMINAL_CALLBACK records={completed}");
                        return;
                    }
                    self.state = ProbeState::Sampling { index: next };
                    self.place(next);
                }
            }
            e.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(16),
            ));
        }
    }
    pub fn run() {
        let results = Rc::new(RefCell::new(Vec::new()));
        let app = App {
            window: None,
            host: None,
            system: None,
            state: ProbeState::Sampling { index: 0 },
            changed: Instant::now(),
            script_sent: false,
            dom: Value::Null,
            results: results.clone(),
        };
        EventLoop::new().unwrap().run_app(app).unwrap();
        let records = results.borrow();
        let passed = records.len() == CASES.len() && records.iter().all(|v| v["pass"] == true);
        println!(
            "RETINA950_SUMMARY cases={} passed={}",
            records.len(),
            passed
        );
        if !passed {
            std::process::exit(1);
        }
    }
}
fn main() {
    const TEST: &str = "retina_presented_geometry";
    let mut args = std::env::args().skip(1);
    let mut list = false;
    let mut ignored = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--list" => list = true,
            "--ignored" => ignored = true,
            "--exact" | "--nocapture" | "--include-ignored" | TEST => {}
            "--format" => assert_eq!(
                args.next().as_deref(),
                Some("terse"),
                "unsupported test output format"
            ),
            other => panic!("unsupported native test argument: {other}"),
        }
    }
    if list {
        #[cfg(target_os = "macos")]
        if !ignored {
            println!("{TEST}: test");
        }
        return;
    }
    assert!(!ignored, "the native geometry test is not ignored");
    #[cfg(target_os = "macos")]
    probe::run();
    #[cfg(not(target_os = "macos"))]
    panic!("the native AppKit geometry runner requires macOS");
}
