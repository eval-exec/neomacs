//! Native WKWebView regressions: the presentation geometry of #950, and what
//! the view does when a page asks the application for something.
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

    #[derive(Debug)]
    enum ScriptState {
        WaitingToIssue,
        Pending,
        Ready(Value),
    }

    const PRESENTATION_IDLE: Duration = Duration::from_secs(2);
    const READINESS_TIMEOUT: Duration = Duration::from_secs(15);

    struct App {
        window: Option<Arc<dyn Window>>,
        host: Option<Retained<NSView>>,
        system: Option<WebViewSystem>,
        state: ProbeState,
        changed: Instant,
        script: ScriptState,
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
            self.script = ScriptState::WaitingToIssue;
        }
        fn sample(&mut self, index: usize, dom: Value) {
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
            let dom_matches = dom["width"].as_f64() == Some(f64::from(c[2]))
                && dom["height"].as_f64() == Some(f64::from(c[3]))
                && dom["dpr"].as_f64() == Some(self.window.as_ref().unwrap().scale_factor())
                && dom["visualScale"].as_f64() == Some(1.0);
            let pass = native_geometry_matches && dom_matches;
            let record = json!({"case":label,"placement_scale":scale,"window_backing_scale":self.window.as_ref().unwrap().scale_factor(),"host_flipped":host.isFlipped(),"host_height":host.bounds().size.height,"actual_clip_and_web":actual,"expected_point_rects":expected,"dom":dom,"pass":pass});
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
                if self.changed.elapsed() >= READINESS_TIMEOUT {
                    eprintln!(
                        "RETINA950_SCRIPT_TIMEOUT case={index} elapsed_ms={} state={:?}",
                        self.changed.elapsed().as_millis(),
                        self.script,
                    );
                    self.state = ProbeState::Finished;
                    e.exit();
                    return;
                }
                // Deliberately issue the first request after the old sampling
                // deadline, so elapsed time alone cannot stand in for readiness.
                let issue_delay = Duration::from_secs(if index == 0 { 3 } else { 1 });
                if self.changed.elapsed() >= issue_delay
                    && matches!(self.script, ScriptState::WaitingToIssue)
                {
                    system.command(WebViewCommand::EvaluateScript(ScriptRequest{request:ScriptRequestId::new(index as u64+1),view:WebViewId::new(1),source:"JSON.stringify({width:innerWidth,height:innerHeight,dpr:devicePixelRatio,visualScale:visualViewport.scale})".into(),world:ScriptWorld::Page})).unwrap();
                    self.script = ScriptState::Pending;
                    println!(
                        "RETINA950_SCRIPT_ISSUED case={index} elapsed_ms={}",
                        self.changed.elapsed().as_millis()
                    );
                }
                for ev in system.drain_events() {
                    if let WebViewEvent::ScriptFinished {
                        view,
                        request,
                        result,
                        ..
                    } = ev
                    {
                        if view == WebViewId::new(1)
                            && request.get() == index as u64 + 1
                            && matches!(self.script, ScriptState::Pending)
                        {
                            self.script = ScriptState::Ready(match result {
                                Ok(WebValue::String(s)) => {
                                    serde_json::from_str(&s).unwrap_or(json!(s))
                                }
                                other => json!(format!("{other:?}")),
                            });
                            println!(
                                "RETINA950_SCRIPT_FINISHED case={index} elapsed_ms={}",
                                self.changed.elapsed().as_millis()
                            );
                        }
                    }
                }
                if self.changed.elapsed() >= PRESENTATION_IDLE
                    && matches!(self.script, ScriptState::Ready(_))
                {
                    let ScriptState::Ready(dom) =
                        std::mem::replace(&mut self.script, ScriptState::WaitingToIssue)
                    else {
                        unreachable!("sampling requires a completed script");
                    };
                    self.sample(index, dom);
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
            script: ScriptState::WaitingToIssue,
            results: results.clone(),
        };
        EventLoop::new().unwrap().run_app(Box::new(app)).unwrap();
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
/// Load a page, run a script in it and wait for the event it should cause.
///
/// A WKWebView loads and runs scripts without a window, so none is opened.
#[cfg(target_os = "macos")]
mod page {
    use neomacs_atomic_publish::non_publishing::StageDir;
    use neomacs_test_env::{RelativeTestPath, TestScratchDir};
    use neomacs_webview::*;
    use objc2::{
        ClassType,
        rc::Retained,
        runtime::{Imp, Sel},
        sel,
    };
    use objc2_app_kit::{NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString, NSURL};
    use std::time::{Duration, Instant};
    use winit::{
        application::ApplicationHandler,
        event::WindowEvent,
        event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
        window::WindowId,
    };

    const TIMEOUT: Duration = Duration::from_secs(20);
    const VIEW: WebViewId = WebViewId::new(1);

    struct Case {
        script: &'static str,
        expected: fn(&WebViewEvent) -> bool,
        expected_script_result: Option<fn(&Result<WebValue, ScriptError>) -> bool>,
    }

    enum Stage {
        Loading,
        Waiting {
            event_matched: bool,
            script_matched: bool,
        },
        Done,
    }

    struct App {
        case: Case,
        system: WebViewSystem,
        stage: Stage,
        started: Instant,
    }

    impl ApplicationHandler for App {
        fn can_create_surfaces(&mut self, _: &dyn ActiveEventLoop) {}

        fn window_event(&mut self, _: &dyn ActiveEventLoop, _: WindowId, _: WindowEvent) {}

        fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
            self.system.service();
            for event in self.system.drain_events() {
                println!("{event:?}");
                match self.stage {
                    Stage::Loading if matches!(event, WebViewEvent::LoadFinished { .. }) => {
                        self.system
                            .command(WebViewCommand::EvaluateScript(ScriptRequest {
                                request: ScriptRequestId::new(1),
                                view: VIEW,
                                source: self.case.script.into(),
                                world: ScriptWorld::Page,
                            }))
                            .unwrap();
                        self.stage = Stage::Waiting {
                            event_matched: false,
                            script_matched: self.case.expected_script_result.is_none(),
                        };
                    }
                    Stage::Waiting {
                        ref mut event_matched,
                        ref mut script_matched,
                    } => {
                        if let (
                            Some(check_result),
                            WebViewEvent::ScriptFinished {
                                request, result, ..
                            },
                        ) = (self.case.expected_script_result, &event)
                            && *request == ScriptRequestId::new(1)
                        {
                            if !check_result(result) {
                                eprintln!("unexpected script result: {result:?}");
                                std::process::exit(1);
                            }
                            *script_matched = true;
                        }
                        if (self.case.expected)(&event) {
                            *event_matched = true;
                        }
                        if *event_matched && *script_matched {
                            self.stage = Stage::Done;
                            event_loop.exit();
                        }
                    }
                    Stage::Loading | Stage::Done => {}
                }
            }
            if !matches!(self.stage, Stage::Done) && self.started.elapsed() > TIMEOUT {
                // A panic cannot unwind through AppKit's callback.
                eprintln!("the expected event did not arrive in {TIMEOUT:?}");
                std::process::exit(1);
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(16),
            ));
        }
    }

    fn run(files: &[(&str, &str)], case: Case) {
        let site = TestScratchDir::new("neomacs-webview-page").unwrap();
        let stage = StageDir::at(site.path()).unwrap();
        for (name, contents) in files {
            let name = RelativeTestPath::new(name).unwrap();
            stage.write(&name, contents.as_bytes()).unwrap();
        }
        let event_loop = EventLoop::new().unwrap();
        let mut system =
            WebViewSystem::new(WebViewSystemConfig::default(), WebViewWake::noop()).unwrap();
        system
            .command(WebViewCommand::Create(WebViewCreate {
                id: VIEW,
                storage: StoragePartition::Ephemeral(WebProfileId::new(1)),
                relationship: BrowsingRelationship::Independent,
                initial_size: WebContentSize::new(200, 100).unwrap(),
                policy: WebViewPolicy::default(),
                initial_navigation: Some(NavigationTarget::File(site.path().join(files[0].0))),
            }))
            .unwrap();
        event_loop
            .run_app(Box::new(App {
                case,
                system,
                stage: Stage::Loading,
                started: Instant::now(),
            }))
            .unwrap();
    }

    /// Answer the file panel as a user would, without showing it: choose one
    /// file, or two if the panel allows that, or cancel.
    fn answer_file_panel(run_modal: extern "C-unwind" fn(&NSOpenPanel, Sel) -> NSModalResponse) {
        extern "C-unwind" fn urls(panel: &NSOpenPanel, _: Sel) -> *mut NSArray<NSURL> {
            let count = if panel.allowsMultipleSelection() {
                2
            } else {
                1
            };
            let urls: Vec<_> = ["/neomacs-test/one.txt", "/neomacs-test/two.txt"][..count]
                .iter()
                .map(|path| NSURL::fileURLWithPath(&NSString::from_str(path)))
                .collect();
            Retained::autorelease_return(NSArray::from_retained_slice(&urls))
        }
        let replace = |selector, imp| {
            let method = NSOpenPanel::class().instance_method(selector).unwrap();
            // SAFETY: each replacement has the method's own signature, and
            // this process runs one test and then exits.
            unsafe { method.set_implementation(imp) };
        };
        // SAFETY: the runtime stores an untyped pointer and calls it with the
        // arguments of the method it replaces.
        unsafe {
            replace(
                sel!(runModal),
                std::mem::transmute::<
                    extern "C-unwind" fn(&NSOpenPanel, Sel) -> NSModalResponse,
                    Imp,
                >(run_modal),
            );
            replace(
                sel!(URLs),
                std::mem::transmute::<
                    extern "C-unwind" fn(&NSOpenPanel, Sel) -> *mut NSArray<NSURL>,
                    Imp,
                >(urls),
            );
        }
    }

    extern "C-unwind" fn choose(panel: &NSOpenPanel, _: Sel) -> NSModalResponse {
        if panel.canChooseFiles() && !panel.canChooseDirectories() {
            NSModalResponseOK
        } else {
            NSModalResponseCancel
        }
    }

    /// GNU and WebKit both answer a cancelled panel with nil, so count the
    /// panels: without one the page sees the same cancellation.
    extern "C-unwind" fn cancel(_: &NSOpenPanel, _: Sel) -> NSModalResponse {
        println!("file panel cancelled");
        CANCELLED.store(true, std::sync::atomic::Ordering::Relaxed);
        NSModalResponseCancel
    }
    static CANCELLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// A page whose title becomes the names of the files it was given.
    const UPLOAD: (&str, &str) = (
        "start.html",
        "<!doctype html><meta charset=utf-8><title>start</title>
         <input id=one type=file><input id=many type=file multiple>
         <script>
         for (const input of document.querySelectorAll('input')) {
             input.onchange = () =>
                 document.title = [...input.files].map(file => file.name).join(' ');
             input.oncancel = () => document.title = 'cancelled';
         }
         </script>",
    );

    pub fn file_input_gets_the_file_chosen_in_the_panel() {
        answer_file_panel(choose);
        run(
            &[UPLOAD],
            Case {
                script: "one.click()",
                expected: |event| matches!(event, WebViewEvent::TitleChanged { title, .. } if title == "one.txt"),
                expected_script_result: None,
            },
        );
    }

    pub fn multiple_file_input_gets_every_chosen_file() {
        answer_file_panel(choose);
        run(
            &[UPLOAD],
            Case {
                script: "many.click()",
                expected: |event| {
                    matches!(event, WebViewEvent::TitleChanged { title, .. }
                        if title == "one.txt two.txt")
                },
                expected_script_result: None,
            },
        );
    }

    pub fn cancelling_the_file_panel_cancels_the_file_input() {
        answer_file_panel(cancel);
        run(
            &[UPLOAD],
            Case {
                script: "one.click()",
                expected: |event| {
                    matches!(event, WebViewEvent::TitleChanged { title, .. } if title == "cancelled")
                        && CANCELLED.load(std::sync::atomic::Ordering::Relaxed)
                },
                expected_script_result: None,
            },
        );
    }

    pub fn response_that_cannot_be_shown_is_reported_as_a_download() {
        run(
            &[
                (
                    "start.html",
                    "<!doctype html><title>start</title><a href=data.neoprobe>data</a>",
                ),
                ("data.neoprobe", "data"),
            ],
            Case {
                script: "document.querySelector('a').click()",
                expected: |event| {
                    matches!(
                        event,
                        WebViewEvent::DownloadRequested { uri, mime_type, file_name, .. }
                            if uri.ends_with("/data.neoprobe")
                                && mime_type == "application/octet-stream"
                                && file_name == "data.neoprobe"
                    )
                },
                expected_script_result: None,
            },
        );
    }

    fn titled_next(event: &WebViewEvent) -> bool {
        matches!(event, WebViewEvent::TitleChanged { title, .. } if title == "next")
    }

    const NEXT: (&str, &str) = ("next.html", "<!doctype html><title>next</title>");

    pub fn new_window_link_loads_in_the_same_view() {
        run(
            &[
                (
                    "start.html",
                    "<!doctype html><title>start</title><a target=_blank href=next.html>next</a>",
                ),
                NEXT,
            ],
            Case {
                script: "document.querySelector('a').click()",
                expected: titled_next,
                expected_script_result: None,
            },
        );
    }

    pub fn window_open_loads_in_the_same_view_and_returns_null() {
        run(
            &[("start.html", "<!doctype html><title>start</title>"), NEXT],
            Case {
                // Assert both that `window.open` returns `null` directly via
                // `ScriptFinished` and that the requested page loads in this view.
                script: "window.open('next.html') === null",
                expected: titled_next,
                expected_script_result: Some(|result| matches!(result, Ok(WebValue::Bool(true)))),
            },
        );
    }
}

#[cfg(target_os = "macos")]
const TESTS: &[(&str, fn())] = &[
    ("retina_presented_geometry", probe::run),
    (
        "new_window_link_loads_in_the_same_view",
        page::new_window_link_loads_in_the_same_view,
    ),
    (
        "window_open_loads_in_the_same_view_and_returns_null",
        page::window_open_loads_in_the_same_view_and_returns_null,
    ),
    (
        "file_input_gets_the_file_chosen_in_the_panel",
        page::file_input_gets_the_file_chosen_in_the_panel,
    ),
    (
        "multiple_file_input_gets_every_chosen_file",
        page::multiple_file_input_gets_every_chosen_file,
    ),
    (
        "cancelling_the_file_panel_cancels_the_file_input",
        page::cancelling_the_file_panel_cancels_the_file_input,
    ),
    (
        "response_that_cannot_be_shown_is_reported_as_a_download",
        page::response_that_cannot_be_shown_is_reported_as_a_download,
    ),
];
#[cfg(not(target_os = "macos"))]
const TESTS: &[(&str, fn())] = &[];

fn main() {
    #[expect(
        clippy::disallowed_methods,
        reason = "test tool: its own arguments are text"
    )]
    let mut args = std::env::args().skip(1);
    let mut list = false;
    let mut ignored = false;
    let mut chosen = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--list" => list = true,
            "--ignored" => ignored = true,
            "--exact" | "--nocapture" | "--include-ignored" => {}
            "--format" => assert_eq!(
                args.next().as_deref(),
                Some("terse"),
                "unsupported test output format"
            ),
            other => match TESTS.iter().find(|(name, _)| *name == other) {
                Some((_, test)) => chosen = Some(test),
                None => panic!("unsupported native test argument: {other}"),
            },
        }
    }
    if list {
        if !ignored {
            for (name, _) in TESTS {
                println!("{name}: test");
            }
        }
        return;
    }
    assert!(!ignored, "no native test is ignored");
    // The process main thread can run one AppKit event loop.
    chosen.expect("name one native macOS test")();
}
