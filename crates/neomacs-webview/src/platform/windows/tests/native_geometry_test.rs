//! Real WebView2 presentation, resize, and input at the physical-pixel boundary.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use neomacs_display_protocol::{DeviceScale, DisplayWindowId, RootSurfaceRect};
use neomacs_test_env::TestScratchDir;
use serde_json::{Value, json};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    platform::windows::EventLoopBuilderExtWindows,
    window::{Window, WindowId},
};

use super::*;
use crate::{ScriptRequest, ScriptRequestId, WebContentSize, WebProfileId, WebViewOccurrenceId};

// Expected raw bounds are literals, independent of the conversion helper.
const CASES: [(&str, f32, [f32; 4], [f32; 4], [i32; 2]); 6] = [
    (
        "single-1",
        1.,
        [10., 64., 630., 574.],
        [10., 64., 630., 574.],
        [630, 574],
    ),
    (
        "right-2",
        2.,
        [343., 64., 297., 574.],
        [343., 64., 297., 574.],
        [594, 1148],
    ),
    (
        "lower-right-2",
        2.,
        [343., 358., 297., 280.],
        [343., 358., 297., 280.],
        [594, 560],
    ),
    (
        "clipped-2",
        2.,
        [343., 358., 297., 280.],
        [353., 378., 200., 190.],
        [594, 560],
    ),
    (
        "resized-2",
        2.,
        [10., 64., 315., 287.],
        [10., 64., 315., 287.],
        [630, 574],
    ),
    (
        "returned-1",
        1.,
        [10., 64., 630., 574.],
        [10., 64., 630., 574.],
        [630, 574],
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SamplingState {
    Sampling { index: usize },
    Finished,
}

impl SamplingState {
    fn index(self) -> usize {
        match self {
            Self::Sampling { index } => index,
            Self::Finished => panic!("native WebView2 sampling has finished"),
        }
    }
}

struct Probe {
    // The native view and its COM resources must drop before the apartment/HWND.
    view: Option<WindowsWebView>,
    platform: Option<WindowsPlatform>,
    window: Option<Arc<dyn Window>>,
    profile: TestScratchDir,
    pending: Option<PendingWindowsView>,
    creation_started: bool,
    loaded: bool,
    sampling: SamplingState,
    began: Instant,
    placed: Instant,
    clicked: Option<Instant>,
    script_sent: bool,
    results: Rc<RefCell<Vec<Value>>>,
    completion: Rc<Cell<Option<usize>>>,
}

fn placement(index: usize) -> crate::ResolvedWebViewPlacement {
    let (_, scale, c, v, _) = CASES[index];
    crate::ResolvedWebViewPlacement::new(
        WebViewId::new(950),
        WebViewOccurrenceId::new(index as u64 + 1),
        DisplayWindowId::new(7),
        RootSurfaceRect::new(c[0], c[1], c[2], c[3]).unwrap(),
        RootSurfaceRect::new(v[0], v[1], v[2], v[3]).unwrap(),
        DeviceScale::new(scale).unwrap(),
    )
    .unwrap()
}

impl Probe {
    fn place(&mut self) {
        let index = self.sampling.index();
        let (_, _, c, _, _) = CASES[index];
        let platform = self.platform.as_mut().unwrap();
        let view = self.view.as_mut().unwrap();
        let p = placement(index);
        let size = WebContentSize::new(c[2] as u32, c[3] as u32).unwrap();
        platform
            .update(view, PlatformUpdate::ModelSize(size))
            .unwrap();
        platform
            .present(
                WebViewGeneration::new(1),
                view,
                PlatformPresentation::Visible {
                    host: HostWindowId::new(1),
                    placement: &p,
                },
            )
            .unwrap();
        // A later model resize must retain the presentation scale as well.
        platform
            .update(view, PlatformUpdate::ModelSize(size))
            .unwrap();
        self.placed = Instant::now();
        self.clicked = None;
        self.script_sent = false;
    }

    fn sample(&mut self, dom: Value) {
        let index = self.sampling.index();
        let (label, scale, c, _, raw) = CASES[index];
        let view = self.view.as_ref().unwrap();
        let mut bounds = RECT::default();
        let mut native_scale = 0.;
        // SAFETY: the controller is live on its creating STA and both outputs
        // are writable native values borrowed only for these synchronous calls.
        unsafe {
            view.controller.Bounds(&mut bounds).unwrap();
            view.controller3
                .RasterizationScale(&mut native_scale)
                .unwrap();
        }
        let click = 30. + index as f64;
        let passed = bounds.left == 0
            && bounds.top == 0
            && bounds.right == raw[0]
            && bounds.bottom == raw[1]
            && dom["width"].as_f64() == Some(f64::from(c[2]))
            && dom["height"].as_f64() == Some(f64::from(c[3]))
            && dom["dpr"].as_f64() == Some(f64::from(scale))
            && native_scale == f64::from(scale)
            && dom["click"][0].as_f64() == Some(click)
            && dom["click"][1].as_f64() == Some(click);
        let record = json!({"case":label,"raw_bounds":[bounds.left,bounds.top,bounds.right,bounds.bottom],"expected_raw_size":raw,"native_scale":native_scale,"dom":dom,"expected_css_size":[c[2],c[3]],"expected_click":[click,click],"pass":passed});
        println!("WEBVIEW950_WINDOWS {record}");
        self.results.borrow_mut().push(record);
    }
}

impl ApplicationHandler for Probe {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let window: Arc<dyn Window> = Arc::from(
            event_loop
                .create_window(
                    winit::window::WindowAttributes::default()
                        .with_title("Neomacs WebView2 physical geometry probe")
                        .with_surface_size(winit::dpi::LogicalSize::new(1000., 800.)),
                )
                .unwrap(),
        );
        let mut config = WebViewSystemConfig::default();
        config.profile_root = Some(self.profile.path().to_path_buf());
        let mut platform = WindowsPlatform::new(config, WebViewWake::noop());
        platform
            .try_register_host(HostWindowId::new(1), WebViewHost::new(window.clone()))
            .unwrap_or_else(|error| panic!("WebView2 host registration failed: {error}"));
        self.window = Some(window);
        self.platform = Some(platform);
    }

    fn window_event(&mut self, event_loop: &dyn ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) {
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        // winit-win32's HandlingMainEvents -> Destroyed transition delivers
        // another about_to_wait after exit. Do not service native objects or
        // read a case index once all samples have been collected.
        if self.sampling == SamplingState::Finished {
            event_loop.exit();
            return;
        }
        let index = self.sampling.index();
        assert!(
            self.began.elapsed() < Duration::from_secs(60),
            "WebView2 geometry probe timed out"
        );
        let Some(platform) = self.platform.as_mut() else {
            return;
        };
        if !self.creation_started {
            let request = PlatformCreateRequest::new(WebViewId::new(950),WebViewGeneration::new(1),StoragePartition::Ephemeral(WebProfileId::new(950)),BrowsingRelationship::Independent,WebContentSize::new(630,574).unwrap(),crate::WebViewPolicy::default(),Some(NavigationTarget::Html{contents:"<!doctype html><meta charset='utf-8'><style>html,body{margin:0;padding:0}</style><script>document.addEventListener('mousedown',e=>window.lastClick=[e.clientX,e.clientY])</script>WebView2 physical geometry probe".into(),base_uri:None}));
            let missing = platform.missing_prerequisites(&request);
            let runtime_ready = {
                let environment = platform.scoped.resources.environment.borrow();
                match &*environment {
                    WindowsEnvironmentState::Failed(error) => {
                        panic!("WebView2 prerequisites failed ({missing:?}): {error}");
                    }
                    WindowsEnvironmentState::Creating => {
                        assert!(
                            self.began.elapsed() < Duration::from_secs(20),
                            "WebView2 environment did not become ready; missing prerequisites: {missing:?}"
                        );
                        false
                    }
                    WindowsEnvironmentState::Ready(_) => true,
                }
            };
            if runtime_ready {
                assert!(
                    missing.is_empty(),
                    "missing WebView2 prerequisites: {missing:?}"
                );
                let CreateOutcome::Pending(mut pending) = platform.begin_create(request).unwrap()
                else {
                    panic!("WebView2 creation must be asynchronous")
                };
                let p = placement(0);
                platform
                    .activate_pending(
                        WebViewGeneration::new(1),
                        &mut pending,
                        PlatformPresentation::Visible {
                            host: HostWindowId::new(1),
                            placement: &p,
                        },
                    )
                    .unwrap();
                self.pending = Some(pending);
                self.creation_started = true;
            }
        }
        for event in platform.drain_events() {
            let BackendEvent::CreateFinished { result, .. } = event;
            self.view = Some(result.expect("native WebView2 controller"));
            self.pending = None;
        }
        if self.view.is_some() {
            if self.placed == self.began {
                self.place();
            }
            let view = self.view.as_mut().unwrap();
            let events = view.service_events();
            for event in &events {
                if matches!(event, WebViewEvent::LoadFinished { .. }) {
                    self.loaded = true;
                }
            }
            let platform = self.platform.as_mut().unwrap();
            // Reapply after returning to the event loop, not merely immediately
            // after resize: this is where #950 used to undo the logical size.
            let p = placement(index);
            platform
                .present(
                    WebViewGeneration::new(1),
                    view,
                    PlatformPresentation::Visible {
                        host: HostWindowId::new(1),
                        placement: &p,
                    },
                )
                .unwrap();
            if self.loaded
                && self.placed.elapsed() > Duration::from_millis(500)
                && self.clicked.is_none()
            {
                let point = WebContentPoint::new(30. + index as f32, 30. + index as f32);
                for input in [
                    WebViewInput::PointerMove {
                        position: point,
                        modifiers: WebViewModifiers::empty(),
                    },
                    WebViewInput::PointerButton {
                        position: point,
                        button: PointerButton::Primary,
                        state: ButtonState::Pressed,
                        modifiers: WebViewModifiers::empty(),
                    },
                    WebViewInput::PointerButton {
                        position: point,
                        button: PointerButton::Primary,
                        state: ButtonState::Released,
                        modifiers: WebViewModifiers::empty(),
                    },
                ] {
                    platform
                        .input(WebViewGeneration::new(1), view, input)
                        .unwrap();
                }
                self.clicked = Some(Instant::now());
            }
            if self
                .clicked
                .is_some_and(|clicked| clicked.elapsed() > Duration::from_millis(200))
                && !self.script_sent
            {
                view.evaluate_script(&ScriptRequest{request:ScriptRequestId::new(index as u64+1),view:WebViewId::new(950),source:"JSON.stringify({width:innerWidth,height:innerHeight,dpr:devicePixelRatio,click:window.lastClick})".into(),world:ScriptWorld::Page}).unwrap();
                self.script_sent = true;
            }
            for event in events {
                if let WebViewEvent::ScriptFinished {
                    request, result, ..
                } = event
                    && request.get() == index as u64 + 1
                {
                    let Ok(WebValue::String(json)) = result else {
                        panic!("WebView2 DOM script failed: {result:?}")
                    };
                    self.sample(serde_json::from_str(&json).unwrap());
                    if index + 1 == CASES.len() {
                        self.sampling = SamplingState::Finished;
                        event_loop.exit();
                        // Exercise the terminal callback deterministically,
                        // even if a future event loop omits its shutdown call.
                        self.about_to_wait(event_loop);
                        self.completion.set(Some(self.results.borrow().len()));
                        return;
                    }
                    self.sampling = SamplingState::Sampling { index: index + 1 };
                    self.place();
                }
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(16),
        ));
    }
}

#[test]
fn windows_webview2_presented_viewport_and_input_follow_logical_extent_at_scale_two() {
    let results = Rc::new(RefCell::new(Vec::new()));
    let completion = Rc::new(Cell::new(None));
    let began = Instant::now();
    let probe = Probe {
        view: None,
        platform: None,
        window: None,
        profile: TestScratchDir::new("webview950-windows").expect("owned WebView2 profile"),
        pending: None,
        creation_started: false,
        loaded: false,
        sampling: SamplingState::Sampling { index: 0 },
        began,
        placed: began,
        clicked: None,
        script_sent: false,
        results: results.clone(),
        completion: completion.clone(),
    };
    let mut builder = EventLoop::builder();
    builder.with_any_thread(true);
    builder.build().unwrap().run_app(Box::new(probe)).unwrap();
    // A callback panic can be caught by winit while run_app still returns Ok.
    // Assert completion outside its catch_unwind boundary, before accepting
    // the six observations as a passing native regression.
    let completion = completion.get();
    println!(
        "WEBVIEW950_WINDOWS_COMPLETION {}",
        json!({"records":completion})
    );
    assert_eq!(
        completion,
        Some(CASES.len()),
        "native WebView2 probe did not finish its terminal callback: {completion:?}"
    );
    let records = results.borrow();
    assert_eq!(
        records.len(),
        CASES.len(),
        "all native WebView2 cases must execute: {records:?}"
    );
    assert!(
        records.iter().all(|record| record["pass"] == true),
        "native WebView2 geometry/input mismatch: {records:?}"
    );
}

enum CyclePhase {
    NoViewWaitEnv,
    WaitEnv,
    WaitCreate,
    DrainingShutdown,
}

struct TeardownCycleProbe {
    window: Option<Arc<dyn Window>>,
    platform: Option<WindowsPlatform>,
    view: Option<WindowsWebView>,
    pending: Option<PendingWindowsView>,
    phase: CyclePhase,
    scratch: TestScratchDir,
    profile_dir: Option<std::path::PathBuf>,
    run: usize,
    total_view_runs: usize,
    run_started: Instant,
    no_view_done: Rc<Cell<bool>>,
    completed_view_runs: Rc<Cell<usize>>,
}

impl TeardownCycleProbe {
    fn start_cycle(&mut self, no_view: bool) {
        let window = self.window.as_ref().expect("host window").clone();
        let label = if no_view {
            "profile-no-view".to_owned()
        } else {
            format!("profile-{}", self.run)
        };
        let profile_dir = self.scratch.path().join(label);
        std::fs::create_dir_all(&profile_dir).expect("create profile dir");
        let mut config = WebViewSystemConfig::default();
        config.profile_root = Some(profile_dir.clone());
        let mut platform = WindowsPlatform::new(config, WebViewWake::noop());
        platform
            .try_register_host(HostWindowId::new(1), WebViewHost::new(window))
            .unwrap_or_else(|error| panic!("WebView2 host registration failed: {error}"));
        self.pending = None;
        self.view = None;
        self.platform = Some(platform);
        self.profile_dir = Some(profile_dir);
        self.phase = if no_view {
            CyclePhase::NoViewWaitEnv
        } else {
            CyclePhase::WaitEnv
        };
        self.run_started = Instant::now();
    }
}

impl ApplicationHandler for TeardownCycleProbe {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let window: Arc<dyn Window> = Arc::from(
            event_loop
                .create_window(
                    winit::window::WindowAttributes::default()
                        .with_title("Neomacs WebView2 teardown probe")
                        .with_surface_size(winit::dpi::LogicalSize::new(320., 240.)),
                )
                .unwrap(),
        );
        self.window = Some(window);
        self.start_cycle(true);
    }

    fn window_event(&mut self, event_loop: &dyn ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) {
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        assert!(
            self.run_started.elapsed() < Duration::from_secs(30),
            "run {}: timed out in WebView2 teardown cycle",
            self.run
        );
        let Some(platform) = self.platform.as_mut() else {
            return;
        };
        match self.phase {
            CyclePhase::NoViewWaitEnv => {
                let ready = match &*platform.scoped.resources.environment.borrow() {
                    WindowsEnvironmentState::Failed(error) => {
                        panic!("no-view cycle: WebView2 environment failed: {error}");
                    }
                    WindowsEnvironmentState::Creating => false,
                    WindowsEnvironmentState::Ready(_) => true,
                };
                if ready {
                    let t0 = Instant::now();
                    let status = platform.request_shutdown();
                    assert!(
                        matches!(
                            status,
                            super::ShutdownStatus::Completed { graceful: true, .. }
                        ),
                        "no-view shutdown must complete immediately, got {status:?}"
                    );
                    assert!(
                        t0.elapsed() < Duration::from_millis(500),
                        "no-view shutdown took too long: {:?}",
                        t0.elapsed()
                    );
                    drop(self.platform.take());
                    let profile_dir = self.profile_dir.take().expect("no-view profile dir");
                    std::fs::remove_dir_all(&profile_dir).unwrap_or_else(|err| {
                        panic!(
                            "no-view cycle: profile dir {} remained locked: {err}",
                            profile_dir.display()
                        )
                    });
                    self.no_view_done.set(true);
                    self.start_cycle(false);
                }
            }
            CyclePhase::WaitEnv => {
                let ready = match &*platform.scoped.resources.environment.borrow() {
                    WindowsEnvironmentState::Failed(error) => {
                        panic!("run {}: WebView2 environment failed: {error}", self.run);
                    }
                    WindowsEnvironmentState::Creating => false,
                    WindowsEnvironmentState::Ready(_) => true,
                };
                if ready {
                    let request = PlatformCreateRequest::new(
                        WebViewId::new(950),
                        WebViewGeneration::new(1),
                        StoragePartition::Ephemeral(WebProfileId::new(950)),
                        BrowsingRelationship::Independent,
                        WebContentSize::new(630, 574).unwrap(),
                        crate::WebViewPolicy::default(),
                        Some(NavigationTarget::Html {
                            contents: "<!doctype html>ok".into(),
                            base_uri: None,
                        }),
                    );
                    let CreateOutcome::Pending(mut pending) =
                        platform.begin_create(request).unwrap()
                    else {
                        panic!("run {}: WebView2 creation must be asynchronous", self.run);
                    };
                    let p = placement(0);
                    platform
                        .activate_pending(
                            WebViewGeneration::new(1),
                            &mut pending,
                            PlatformPresentation::Visible {
                                host: HostWindowId::new(1),
                                placement: &p,
                            },
                        )
                        .unwrap();
                    self.pending = Some(pending);
                    self.phase = CyclePhase::WaitCreate;
                }
            }
            CyclePhase::WaitCreate => {
                for event in platform.drain_events() {
                    if let BackendEvent::CreateFinished { result, .. } = event {
                        self.view = Some(result.unwrap_or_else(|error| {
                            panic!(
                                "run {}: WebView2 create completion failed: {error}",
                                self.run
                            )
                        }));
                    }
                }
                if self.view.is_some() {
                    assert!(
                        platform.tracked_handle_count() >= 1,
                        "run {}: expected at least one tracked WebView2 process handle",
                        self.run
                    );
                    // Drop the controller first, then begin event-loop-driven
                    // graceful shutdown keeping the environment alive until
                    // BrowserProcessExited fires.
                    drop(self.view.take());
                    let _ = platform.request_shutdown();
                    self.phase = CyclePhase::DrainingShutdown;
                }
            }
            CyclePhase::DrainingShutdown => {
                if let super::ShutdownStatus::Completed { graceful, elapsed } =
                    platform.poll_shutdown()
                {
                    assert!(
                        graceful,
                        "run {}: WebView2 BrowserProcessExited did not fire gracefully (elapsed={elapsed:?})",
                        self.run
                    );
                    assert!(
                        elapsed < Duration::from_secs(5),
                        "run {}: graceful BrowserProcessExited exceeded 5s bound: {elapsed:?}",
                        self.run
                    );
                    assert!(
                        platform.all_tracked_handles_signaled(),
                        "run {}: tracked WebView2 process handle still unsignaled after BrowserProcessExited",
                        self.run
                    );
                    drop(self.platform.take());
                    let profile_dir = self.profile_dir.take().expect("profile dir");
                    std::fs::remove_dir_all(&profile_dir).unwrap_or_else(|err| {
                        panic!(
                            "run {}: profile dir {} remained locked after graceful WebView2 teardown: {err}",
                            self.run,
                            profile_dir.display()
                        )
                    });
                    self.run += 1;
                    self.completed_view_runs.set(self.run);
                    if self.run >= self.total_view_runs {
                        event_loop.exit();
                        return;
                    }
                    self.start_cycle(false);
                }
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(10),
        ));
    }
}

#[test]
fn windows_webview2_teardown_releases_profile_dir_and_processes_across_five_runs() {
    let no_view_done = Rc::new(Cell::new(false));
    let completed_view_runs = Rc::new(Cell::new(0usize));
    let probe = TeardownCycleProbe {
        window: None,
        platform: None,
        view: None,
        pending: None,
        phase: CyclePhase::NoViewWaitEnv,
        scratch: TestScratchDir::new("webview2-teardown-5x").expect("scratch dir"),
        profile_dir: None,
        run: 0,
        total_view_runs: 5,
        run_started: Instant::now(),
        no_view_done: no_view_done.clone(),
        completed_view_runs: completed_view_runs.clone(),
    };
    let mut builder = EventLoop::builder();
    builder.with_any_thread(true);
    builder.build().unwrap().run_app(Box::new(probe)).unwrap();
    assert!(no_view_done.get(), "no-view teardown cycle must complete");
    assert_eq!(
        completed_view_runs.get(),
        5,
        "all 5 real WebView2 teardown cycles must complete"
    );
}
