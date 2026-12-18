#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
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
use std::path::PathBuf;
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
        let _ = platform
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
            let runtime_ready = match platform.environment_readiness() {
                EnvironmentReadiness::Failed(error) => {
                    panic!("WebView2 prerequisites failed ({missing:?}): {error}");
                }
                EnvironmentReadiness::Creating => {
                    assert!(
                        self.began.elapsed() < Duration::from_secs(20),
                        "WebView2 environment did not become ready; missing prerequisites: {missing:?}"
                    );
                    false
                }
                EnvironmentReadiness::Ready => true,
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

/// Graceful `BrowserProcessExited` is a few hundred milliseconds. The fallback
/// deadline is 5s plus up to 2s of handle wait. 8s fails a 10s double-wait
/// without failing a healthy graceful cycle. The outer bound catches a hang
/// in environment or controller creation.
const SHUTDOWN_BOUND: Duration = Duration::from_secs(10);
/// Injected backstop for the forced-fallback cycle; production uses a 30s
/// hang backstop, which the suite must not wait out.
const FALLBACK_DEADLINE: Duration = Duration::from_secs(2);
const CYCLE_BOUND: Duration = Duration::from_secs(25);
const NO_VIEW_BOUND: Duration = Duration::from_millis(500);

#[derive(PartialEq, Eq)]
enum CyclePhase {
    NoViewWaitEnv,
    WaitEnv,
    WaitCreate,
    /// No-pump hold finished; the Drop backstop handles this cycle without
    /// `request_shutdown`.
    DropBackstop,
    DrainingShutdown,
    PreAttachDrain,
    FallbackDrain,
}

/// What the cycle is probing. The fallback cycle keeps the controller alive so
/// `BrowserProcessExited` cannot fire and the kill-and-wait path must run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CycleKind {
    NoView,
    Attach,
    /// Request shutdown while the first controller creation is still in
    /// flight, after the browser process exists but before `CreateFinished`.
    PreAttach,
    /// Drop the platform while the first controller creation is still in
    /// flight, with no `request_shutdown`: the Drop backstop must identify
    /// and kill the tree.
    DropPreAttach,
    Fallback,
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
    kind: CycleKind,
    run_started: Instant,
    shutdown_started: Option<Instant>,
    held: Vec<HeldProcess>,
    no_view_done: Rc<Cell<bool>>,
    completed_view_runs: Rc<Cell<usize>>,
    pre_attach_done: Rc<Cell<bool>>,
    drop_pre_attach_done: Rc<Cell<bool>>,
    fallback_done: Rc<Cell<bool>>,
}

impl TeardownCycleProbe {
    fn start_cycle(&mut self, kind: CycleKind) {
        self.held.clear();
        self.shutdown_started = None;
        self.kind = kind;
        let window = self.window.as_ref().expect("host window").clone();
        let label = match kind {
            CycleKind::NoView => "profile-no-view".to_owned(),
            CycleKind::Attach => format!("profile-{}", self.run),
            CycleKind::PreAttach => "profile-pre-attach".to_owned(),
            CycleKind::DropPreAttach => "profile-pre-attach-drop".to_owned(),
            CycleKind::Fallback => "profile-fallback".to_owned(),
        };
        let profile_dir = self.scratch.path().join(label);
        std::fs::create_dir_all(&profile_dir).expect("create profile dir");
        let mut config = WebViewSystemConfig::default();
        config.profile_root = Some(profile_dir.clone());
        let mut platform = WindowsPlatform::new(config, WebViewWake::noop());
        let _ = platform
            .try_register_host(HostWindowId::new(1), WebViewHost::new(window))
            .unwrap_or_else(|error| panic!("WebView2 host registration failed: {error}"));
        self.pending = None;
        self.view = None;
        self.platform = Some(platform);
        self.profile_dir = Some(profile_dir);
        self.phase = match kind {
            CycleKind::NoView => CyclePhase::NoViewWaitEnv,
            CycleKind::Attach
            | CycleKind::PreAttach
            | CycleKind::DropPreAttach
            | CycleKind::Fallback => CyclePhase::WaitEnv,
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
                        .with_visible(false)
                        .with_surface_size(winit::dpi::LogicalSize::new(320., 240.)),
                )
                .unwrap(),
        );
        self.window = Some(window);
        self.start_cycle(CycleKind::NoView);
    }

    fn window_event(&mut self, event_loop: &dyn ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) {
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        assert!(
            self.run_started.elapsed() < CYCLE_BOUND,
            "run {} {:?}: timed out in WebView2 teardown cycle after {:?}",
            self.run,
            self.kind,
            self.run_started.elapsed()
        );
        let Some(platform) = self.platform.as_mut() else {
            return;
        };
        match self.phase {
            CyclePhase::NoViewWaitEnv => {
                let ready = match platform.environment_readiness() {
                    EnvironmentReadiness::Failed(error) => {
                        panic!("no-view cycle: WebView2 environment failed: {error}");
                    }
                    EnvironmentReadiness::Creating => false,
                    EnvironmentReadiness::Ready => true,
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
                        t0.elapsed() < NO_VIEW_BOUND,
                        "no-view shutdown took too long: {:?}",
                        t0.elapsed()
                    );
                    let profile_dir = self.profile_dir.clone().expect("no-view profile dir");
                    assert!(
                        profile_process_ids(&profile_dir).is_empty(),
                        "no-view cycle started a browser for {}",
                        profile_dir.display()
                    );
                    // `Drop` must return. A nested pump that redispatches
                    // WM_PAINT never reaches the send, and the watchdog aborts.
                    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
                    let watchdog = std::thread::spawn(move || {
                        if finished_rx.recv_timeout(Duration::from_secs(5)).is_err() {
                            eprintln!(
                                "no-view WebView2 drop did not return within 5s; aborting the hung pump"
                            );
                            std::process::abort();
                        }
                    });
                    drop(self.platform.take());
                    let _ = finished_tx.send(());
                    watchdog.join().expect("no-view drop watchdog");
                    std::fs::remove_dir_all(&profile_dir).unwrap_or_else(|err| {
                        panic!(
                            "no-view cycle: profile dir {} remained locked: {err}",
                            profile_dir.display()
                        )
                    });
                    self.profile_dir = None;
                    self.no_view_done.set(true);
                    self.start_cycle(CycleKind::Attach);
                }
            }
            CyclePhase::WaitEnv => {
                let ready = match platform.environment_readiness() {
                    EnvironmentReadiness::Failed(error) => {
                        panic!("run {}: WebView2 environment failed: {error}", self.run);
                    }
                    EnvironmentReadiness::Creating => false,
                    EnvironmentReadiness::Ready => true,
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
                    if matches!(self.kind, CycleKind::PreAttach | CycleKind::DropPreAttach) {
                        // Hold the STA without pumping. The controller
                        // completion is delivered through the message queue,
                        // so it cannot land during this sleep; the state at
                        // the request is exactly one pending creation and no
                        // browser PID.
                        std::thread::sleep(Duration::from_millis(700));
                        let profile_dir = self.profile_dir.clone().expect("profile dir");
                        self.held = hold_profile_processes(&profile_dir);
                        assert_eq!(
                            platform.pending_creations(),
                            1,
                            "pre-attach cycle: expected exactly one pending creation, got {}",
                            platform.pending_creations()
                        );
                        assert!(
                            platform.browser_pid().is_none(),
                            "pre-attach cycle: browser PID was already recorded before shutdown"
                        );
                        if self.kind == CycleKind::DropPreAttach {
                            // Handled after the `platform` borrow ends.
                            self.phase = CyclePhase::DropBackstop;
                        } else {
                            self.shutdown_started = Some(Instant::now());
                            let _ = platform.request_shutdown();
                            self.phase = CyclePhase::PreAttachDrain;
                        }
                    } else {
                        self.phase = CyclePhase::WaitCreate;
                    }
                }
            }
            CyclePhase::WaitCreate => {
                for event in platform.drain_events() {
                    let BackendEvent::CreateFinished { result, .. } = event;
                    self.view = Some(result.unwrap_or_else(|error| {
                        panic!(
                            "run {}: WebView2 create completion failed: {error}",
                            self.run
                        )
                    }));
                }
                if self.view.is_some() {
                    let profile_dir = self.profile_dir.clone().expect("profile dir");
                    self.held = hold_profile_processes(&profile_dir);
                    let browser = platform.browser_pid();
                    assert!(
                        browser.is_some(),
                        "run {} {:?}: WebView2 browser PID was not attached",
                        self.run,
                        self.kind
                    );
                    assert!(
                        self.held.iter().any(|proc| Some(proc.pid) == browser),
                        "run {} {:?}: browser {browser:?} was missing from the profile process list {:?}",
                        self.run,
                        self.kind,
                        self.held.iter().map(|proc| proc.pid).collect::<Vec<_>>()
                    );
                    self.shutdown_started = Some(Instant::now());
                    if self.kind == CycleKind::Fallback {
                        // Keep the controller. Releasing it is what lets the
                        // browser exit on its own; holding it forces the
                        // hang-backstop path, with a short injected deadline.
                        platform.set_shutdown_deadline_override(Some(FALLBACK_DEADLINE));
                        let _ = platform.request_shutdown();
                        self.phase = CyclePhase::FallbackDrain;
                    } else {
                        drop(self.view.take());
                        let _ = platform.request_shutdown();
                        self.phase = CyclePhase::DrainingShutdown;
                    }
                }
            }
            CyclePhase::PreAttachDrain => {
                if let super::ShutdownStatus::Completed { graceful, elapsed } =
                    platform.poll_shutdown()
                {
                    let wall = self.shutdown_started.expect("shutdown start").elapsed();
                    assert!(
                        wall < SHUTDOWN_BOUND,
                        "pre-attach cycle: teardown wall clock {wall:?} exceeded {SHUTDOWN_BOUND:?} (graceful={graceful}, elapsed={elapsed:?})"
                    );
                    // The creation completion must resolve without publishing a
                    // controller. `BrowserProcessExited` means the browser is
                    // gone; its children may take a moment to follow. Poll the
                    // held handles without pumping messages, then prove no
                    // profile process is left and the directory removes.
                    let settle = Instant::now() + Duration::from_secs(5);
                    while !platform.all_tracked_handles_signaled() && Instant::now() < settle {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let profile_dir = self.profile_dir.clone().expect("profile dir");
                    let mut leftovers = profile_process_ids(&profile_dir);
                    let settle = Instant::now() + Duration::from_secs(5);
                    while !leftovers.is_empty() && Instant::now() < settle {
                        std::thread::sleep(Duration::from_millis(50));
                        leftovers = profile_process_ids(&profile_dir);
                    }
                    assert!(
                        leftovers.is_empty(),
                        "pre-attach cycle: processes still alive after shutdown: {leftovers:?}"
                    );
                    self.finish_cycle(event_loop, "pre-attach");
                }
            }
            // Handled after the `platform` borrow ends.
            CyclePhase::DropBackstop => {}
            CyclePhase::DrainingShutdown => {
                if let super::ShutdownStatus::Completed { graceful, elapsed } =
                    platform.poll_shutdown()
                {
                    let wall = self.shutdown_started.expect("shutdown start").elapsed();
                    let diagnostics = platform.shutdown_diagnostics();
                    eprintln!(
                        "run {}: graceful={graceful} elapsed={elapsed:?} wall={wall:?} {diagnostics}",
                        self.run
                    );
                    assert!(
                        graceful,
                        "run {}: WebView2 BrowserProcessExited did not fire gracefully (elapsed={elapsed:?}, wall={wall:?}, {diagnostics})",
                        self.run
                    );
                    assert!(
                        wall < SHUTDOWN_BOUND,
                        "run {}: graceful teardown wall clock {wall:?} exceeded {SHUTDOWN_BOUND:?}",
                        self.run
                    );
                    self.finish_cycle(event_loop, "graceful");
                }
            }
            CyclePhase::FallbackDrain => {
                if let super::ShutdownStatus::Completed { graceful, elapsed } =
                    platform.poll_shutdown()
                {
                    let wall = self.shutdown_started.expect("shutdown start").elapsed();
                    assert!(
                        !graceful,
                        "fallback cycle: BrowserProcessExited fired while the controller was still held (elapsed={elapsed:?})"
                    );
                    assert!(
                        elapsed >= FALLBACK_DEADLINE,
                        "fallback cycle: kill ran before the injected {FALLBACK_DEADLINE:?} deadline (elapsed={elapsed:?})"
                    );
                    assert!(
                        wall < SHUTDOWN_BOUND,
                        "fallback cycle: wall clock {wall:?} exceeded {SHUTDOWN_BOUND:?}"
                    );
                    drop(self.view.take());
                    self.finish_cycle(event_loop, "fallback");
                }
            }
        }
        if self.phase == CyclePhase::DropBackstop {
            self.run_drop_backstop_cycle(event_loop);
            return;
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(10),
        ));
    }
}

impl TeardownCycleProbe {
    fn finish_cycle(&mut self, event_loop: &dyn ActiveEventLoop, label: &str) {
        let platform = self.platform.as_ref().expect("platform");
        let failures = platform.process_open_failures();
        assert!(
            failures.is_empty(),
            "{label}: OpenProcess failed for a live WebView2 PID; not treating it as dead: {failures:?}"
        );
        let info_error = platform.process_info_error();
        assert!(
            info_error.is_none(),
            "{label}: GetProcessInfos failed: {info_error:?}"
        );
        assert!(
            platform.tracked_handle_count() >= 1,
            "{label}: expected at least the browser handle"
        );
        assert!(
            platform.all_tracked_handles_signaled(),
            "{label}: a handle opened before teardown is still unsignaled"
        );
        assert_held_signaled(&self.held, label, &platform.shutdown_diagnostics());
        drop(self.platform.take());
        let profile_dir = self.profile_dir.take().expect("profile dir");
        std::fs::remove_dir_all(&profile_dir).unwrap_or_else(|err| {
            panic!(
                "{label}: profile dir {} remained locked: {err}",
                profile_dir.display()
            )
        });
        self.held.clear();
        match self.kind {
            CycleKind::Fallback => {
                self.fallback_done.set(true);
                event_loop.exit();
                return;
            }
            CycleKind::PreAttach => {
                self.pre_attach_done.set(true);
                self.start_cycle(CycleKind::DropPreAttach);
                return;
            }
            CycleKind::NoView | CycleKind::Attach | CycleKind::DropPreAttach => {}
        }
        self.run += 1;
        self.completed_view_runs.set(self.run);
        if self.run >= self.total_view_runs {
            self.start_cycle(CycleKind::PreAttach);
            return;
        }
        self.start_cycle(CycleKind::Attach);
    }

    /// No `request_shutdown`: the platform's Drop backstop must identify and
    /// kill the pre-attach tree on its own, inside its bounded wait.
    fn run_drop_backstop_cycle(&mut self, _event_loop: &dyn ActiveEventLoop) {
        let label = "pre-attach-drop";
        let t0 = Instant::now();
        drop(self.platform.take());
        eprintln!("pre-attach drop backstop returned in {:?}", t0.elapsed());
        assert!(
            t0.elapsed() < DROP_HANDLE_BUDGET + Duration::from_secs(1),
            "pre-attach drop backstop exceeded its {DROP_HANDLE_BUDGET:?} handle wait budget: {:?}",
            t0.elapsed()
        );
        let settle = Instant::now() + Duration::from_secs(5);
        while !all_held_signaled(&self.held) && Instant::now() < settle {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_held_signaled(&self.held, label, "state=dropped");
        let profile_dir = self.profile_dir.take().expect("profile dir");
        let mut leftovers = profile_process_ids(&profile_dir);
        let settle = Instant::now() + Duration::from_secs(5);
        while !leftovers.is_empty() && Instant::now() < settle {
            std::thread::sleep(Duration::from_millis(50));
            leftovers = profile_process_ids(&profile_dir);
        }
        assert!(
            leftovers.is_empty(),
            "{label}: processes still alive after the Drop backstop: {leftovers:?}"
        );
        std::fs::remove_dir_all(&profile_dir).unwrap_or_else(|err| {
            panic!(
                "{label}: profile dir {} remained locked: {err}",
                profile_dir.display()
            )
        });
        self.held.clear();
        self.drop_pre_attach_done.set(true);
        self.start_cycle(CycleKind::Fallback);
    }
}

#[test]
fn windows_webview2_teardown_releases_profile_dir_and_processes_across_five_runs() {
    let no_view_done = Rc::new(Cell::new(false));
    let completed_view_runs = Rc::new(Cell::new(0usize));
    let pre_attach_done = Rc::new(Cell::new(false));
    let drop_pre_attach_done = Rc::new(Cell::new(false));
    let fallback_done = Rc::new(Cell::new(false));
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
        kind: CycleKind::NoView,
        run_started: Instant::now(),
        shutdown_started: None,
        held: Vec::new(),
        no_view_done: no_view_done.clone(),
        completed_view_runs: completed_view_runs.clone(),
        pre_attach_done: pre_attach_done.clone(),
        drop_pre_attach_done: drop_pre_attach_done.clone(),
        fallback_done: fallback_done.clone(),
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
    assert!(
        pre_attach_done.get(),
        "pre-attach cycle must shut down before CreateFinished and remove the profile"
    );
    assert!(
        drop_pre_attach_done.get(),
        "Drop backstop must identify and kill the pre-attach tree with no request_shutdown"
    );
    assert!(
        fallback_done.get(),
        "forced-fallback cycle must complete inside the shutdown bound"
    );
}

struct HeldProcess {
    pid: u32,
    handle: windows::Win32::Foundation::HANDLE,
}

impl Drop for HeldProcess {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;

        // SAFETY: `handle` is owned by this value and is closed once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

fn process_rows() -> Vec<(u32, u32)> {
    use std::mem::size_of;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut out = Vec::new();
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return out;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok() {
        loop {
            if entry.th32ProcessID != 0 {
                out.push((entry.th32ProcessID, entry.th32ParentProcessID));
            }
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { CloseHandle(snapshot) };
    out
}

/// PIDs whose command line names `profile`, plus their descendants.
///
/// Descendants cover crashpad, which is a browser child and is absent from
/// `GetProcessInfos`. A process we cannot query is skipped here; once a PID is
/// in this list, opening it later must succeed.
fn profile_process_ids(profile: &std::path::Path) -> Vec<u32> {
    // The observable ownership rule: a process that does not name this
    // test's user-data folder is not part of this WebView2 tree. An Edge
    // updater, MSVC telemetry, or a compiler child must never be waited on
    // or killed, even when its parent PID happens to be a browser PID.
    let needle = profile.to_string_lossy().to_lowercase();
    process_rows()
        .into_iter()
        .map(|(pid, _)| pid)
        .filter(|pid| {
            super::process_command_line(*pid)
                .is_some_and(|cmd| cmd.to_lowercase().contains(&needle))
        })
        .collect()
}

fn hold_profile_processes(profile: &std::path::Path) -> Vec<HeldProcess> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    let pids = profile_process_ids(profile);
    assert!(
        !pids.is_empty(),
        "no process command line named the WebView2 profile {}",
        profile.display()
    );
    pids.into_iter()
        .map(|pid| {
            match unsafe {
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                    false,
                    pid,
                )
            } {
                Ok(handle) => HeldProcess { pid, handle },
                Err(error) => panic!(
                    "OpenProcess failed for live pid {pid} that names the WebView2 profile; refusing to treat it as dead: {error}"
                ),
            }
        })
        .collect()
}

fn all_held_signaled(held: &[HeldProcess]) -> bool {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::WaitForSingleObject;

    held.iter()
        .all(|proc| unsafe { WaitForSingleObject(proc.handle, 0) == WAIT_OBJECT_0 })
}

fn assert_held_signaled(held: &[HeldProcess], label: &str, diagnostics: &str) {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::WaitForSingleObject;

    assert!(
        !held.is_empty(),
        "{label}: held no profile-process handles from before teardown"
    );
    let alive: Vec<u32> = held
        .iter()
        .filter(|proc| unsafe { WaitForSingleObject(proc.handle, 0) } != WAIT_OBJECT_0)
        .map(|proc| proc.pid)
        .collect();
    if !alive.is_empty() {
        let details: Vec<String> = alive
            .iter()
            .map(|pid| {
                format!(
                    "pid {pid}: {:?}",
                    super::process_command_line(*pid).unwrap_or_else(|| "<unreadable>".to_owned())
                )
            })
            .collect();
        panic!(
            "{label}: pids still running after Done: {alive:?}; an unsignaled handle is not a dead process. {details:?} {diagnostics}"
        );
    }
}

// ---------------------------------------------------------------------------
// Two real instances on one user-data directory. WebView2 runs one browser per
// user-data folder and lets multiple application processes attach to it. Dropping
// the instance that did NOT launch the browser must release only that instance's
// controllers: the shared browser serves the other instance and must stay alive.
// ---------------------------------------------------------------------------

const SHARED_CHILD_ENV: &str = "NEOMACS_TEST_SHARED_WEBVIEW_CHILD";
const SHARED_CHILD_TOKEN: &str = "shared-webview-instance-v1";
const SHARED_DIRECTORY_ENV: &str = "NEOMACS_TEST_SHARED_WEBVIEW_DIRECTORY";
const SHARED_PROFILE_ENV: &str = "NEOMACS_TEST_SHARED_WEBVIEW_ROOT";
const SHARED_ROLE_ENV: &str = "NEOMACS_TEST_SHARED_WEBVIEW_ROLE";
const SLOT_FIXTURE: &str =
    "platform::windows::native_geometry_test::windows_webview2_profile_slots_isolate_two_instances";

#[test]
fn windows_webview2_profile_slots_isolate_two_instances() {
    if std::env::var_os(SHARED_CHILD_ENV).as_deref()
        == Some(std::ffi::OsStr::new(SHARED_CHILD_TOKEN))
    {
        run_shared_profile_instance();
        return;
    }
    let scratch = TestScratchDir::new("webview2-profile-slots").expect("scratch dir");
    let root = scratch.path().join("profile");
    std::fs::create_dir_all(&root).expect("profile root");

    let owner_stderr = std::fs::File::create(scratch.path().join("owner-stderr.log"))
        .expect("instance stderr log");
    let mut owner = spawn_shared_instance(&scratch, &root, "owner", owner_stderr);
    let owner_ready = wait_for_child_json(&scratch, "ready-owner.json", &mut owner);
    assert_eq!(owner_ready["slot"], root.to_string_lossy().as_ref());
    let owner_browser = owner_ready["browser_pid"]
        .as_u64()
        .expect("the owner launched its slot's browser") as u32;

    let observer_stderr = std::fs::File::create(scratch.path().join("observer-stderr.log"))
        .expect("instance stderr log");
    let mut observer = spawn_shared_instance(&scratch, &root, "observer", observer_stderr);
    let observer_ready = wait_for_child_json(&scratch, "ready-observer.json", &mut observer);
    assert_eq!(observer_ready["ready"], true);
    let observer_slot = observer_ready["slot"]
        .as_str()
        .expect("the observer reports its slot")
        .to_owned();
    let slot_two = crate::profile_slot::slot_directory(&root, 2);
    assert_eq!(observer_slot, slot_two.to_string_lossy());
    let observer_browser = observer_ready["browser_pid"]
        .as_u64()
        .expect("the observer launched its own slot's browser") as u32;
    assert_ne!(
        owner_browser, observer_browser,
        "two slots must be two browsers"
    );

    wait_for_heartbeat(&scratch, "observer", 0);
    let owner_before = latest_heartbeat(&scratch, "owner");
    // Drop the observer. Its slot lease and its own browser tree are torn
    // down; the owner's slot, browser, and process tree are untouched.
    std::fs::write(scratch.path().join("stop-observer"), b"stop").expect("stop observer");
    wait_for_child_json(&scratch, "done-observer.json", &mut observer);
    wait_for_child_exit(&mut observer);
    let observer_done = read_json(&scratch.path().join("done-observer.json"));
    assert_eq!(observer_done["mode"], "drop");
    wait_for_process_exit(observer_browser);

    let deadline = Instant::now() + Duration::from_secs(20);
    while latest_heartbeat(&scratch, "owner") <= owner_before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        latest_heartbeat(&scratch, "owner") > owner_before,
        "owner instance stopped producing heartbeats after the observer dropped"
    );
    assert_process_alive(owner_browser, "owner browser after the observer dropped");

    std::fs::write(scratch.path().join("stop-owner"), b"stop").expect("stop owner");
    let owner_done = wait_for_child_json(&scratch, "done-owner.json", &mut owner);
    assert_eq!(owner_done["graceful"], true);
    wait_for_child_exit(&mut owner);
    wait_for_process_exit(owner_browser);
    std::fs::remove_dir_all(&slot_two).expect("slot 2 must be releasable");
    std::fs::remove_dir_all(&root).expect("slot 1 must be releasable");
}

#[test]
fn windows_webview2_profile_slot_is_released_when_the_owner_crashes() {
    if std::env::var_os(SHARED_CHILD_ENV).as_deref()
        == Some(std::ffi::OsStr::new(SHARED_CHILD_TOKEN))
    {
        run_shared_profile_instance();
        return;
    }
    let scratch = TestScratchDir::new("webview2-slot-crash").expect("scratch dir");
    let root = scratch.path().join("profile");
    std::fs::create_dir_all(&root).expect("profile root");

    let holder_stderr = std::fs::File::create(scratch.path().join("holder-stderr.log"))
        .expect("instance stderr log");
    let mut crashed = spawn_shared_instance(&scratch, &root, "holder", holder_stderr);
    let crashed_ready = wait_for_child_json(&scratch, "ready-holder.json", &mut crashed);
    assert_eq!(crashed_ready["slot"], root.to_string_lossy().as_ref());
    // Hard-kill the lease holder: the OS releases the lock with the process.
    crashed.0.kill().expect("crash the slot holder");
    let _ = crashed.0.wait();

    let successor_stderr = std::fs::File::create(scratch.path().join("successor-stderr.log"))
        .expect("instance stderr log");
    // A distinct role and ready file: the successor's own post-acquisition
    // report, never the crashed holder's leftover ready-holder.json.
    let mut successor = spawn_shared_instance(&scratch, &root, "successor", successor_stderr);
    let successor_ready = wait_for_child_json(&scratch, "ready-successor.json", &mut successor);
    assert_eq!(
        successor_ready["slot"],
        root.to_string_lossy().as_ref(),
        "the successor itself must lease slot 1 after the lock holder crashed"
    );
    assert_eq!(successor_ready["ready"], true);
    std::fs::write(scratch.path().join("stop-successor"), b"stop").expect("stop successor");
    wait_for_child_json(&scratch, "done-successor.json", &mut successor);
    wait_for_child_exit(&mut successor);
    std::fs::remove_dir_all(&root).expect("slot 1 must be releasable");
}

#[test]
fn windows_webview2_explicit_root_held_reports_the_owner() {
    if std::env::var_os(SHARED_CHILD_ENV).as_deref()
        == Some(std::ffi::OsStr::new(SHARED_CHILD_TOKEN))
    {
        run_shared_profile_instance();
        return;
    }
    let scratch = TestScratchDir::new("webview2-slot-explicit").expect("scratch dir");
    let root = scratch.path().join("profile");
    std::fs::create_dir_all(&root).expect("profile root");

    let holder_stderr = std::fs::File::create(scratch.path().join("explicit-holder-stderr.log"))
        .expect("instance stderr log");
    let mut holder = spawn_shared_instance(&scratch, &root, "explicit-holder", holder_stderr);
    let ready = wait_for_child_json(&scratch, "ready-explicit-holder.json", &mut holder);
    assert_eq!(ready["slot"], root.to_string_lossy().as_ref());

    let second_stderr = std::fs::File::create(scratch.path().join("explicit-stderr.log"))
        .expect("instance stderr log");
    let mut second = spawn_shared_instance(&scratch, &root, "explicit", second_stderr);
    let error = wait_for_child_json(&scratch, "error-explicit.json", &mut second);
    let message = error["ready_error"]
        .as_str()
        .expect("ready_error")
        .to_owned();
    assert!(
        message.contains(root.to_string_lossy().as_ref()),
        "{message}"
    );
    assert!(message.contains("in use by pid"), "{message}");
    wait_for_child_exit(&mut second);

    std::fs::write(scratch.path().join("stop-explicit-holder"), b"stop").expect("stop holder");
    wait_for_child_json(&scratch, "done-explicit-holder.json", &mut holder);
    wait_for_child_exit(&mut holder);
    std::fs::remove_dir_all(&root).expect("slot 1 must be releasable");
}

/// A failed WebView2 init must complete shutdown on the first drive. Here the
/// init fails because a second Exclusive instance names a held root; no
/// environment exists and no creation is in flight, so the 30 s backstop must
/// not run.
#[test]
fn windows_webview2_failed_init_shutdown_completes_on_the_first_drive() {
    let scratch = TestScratchDir::new("webview2-failed-init").expect("scratch dir");
    let root = scratch.path().join("profile");
    std::fs::create_dir_all(&root).expect("profile root");
    let held =
        crate::profile_slot::ProfileSlot::acquire(&root, crate::ProfileSlotPolicy::Exclusive)
            .expect("hold slot 1");

    let mut config = WebViewSystemConfig::default();
    config.profile_root = Some(root.clone());
    config.profile_slot_policy = crate::ProfileSlotPolicy::Exclusive;
    let mut platform = WindowsPlatform::new(config, WebViewWake::noop());

    let started = std::time::Instant::now();
    assert!(
        platform.drive_shutdown(),
        "a failed init must complete on the first drive_shutdown"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "the shutdown backstop must not run after a failed init"
    );

    drop(platform);
    drop(held);
    std::fs::remove_dir_all(&root).expect("the held slot is releasable");
}

/// An instance process that is killed and reaped if the parent test panics,
/// so a failed assertion cannot leave a WebView2 tree behind.
struct InstanceProcess(std::process::Child);

impl Drop for InstanceProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_shared_instance(
    scratch: &TestScratchDir,
    profile: &std::path::Path,
    role: &str,
    stderr_log: std::fs::File,
) -> InstanceProcess {
    use std::process::{Command, Stdio};

    let child = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", SLOT_FIXTURE, "--nocapture", "--test-threads=1"])
        .env(SHARED_CHILD_ENV, SHARED_CHILD_TOKEN)
        .env(SHARED_DIRECTORY_ENV, scratch.path())
        .env(SHARED_PROFILE_ENV, profile)
        .env(SHARED_ROLE_ENV, role)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_log))
        .spawn()
        .expect("spawn shared-profile instance");
    InstanceProcess(child)
}

fn read_json(path: &std::path::Path) -> Value {
    let data =
        std::fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_slice(&data)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn wait_for_child_json(scratch: &TestScratchDir, name: &str, child: &mut InstanceProcess) -> Value {
    let path = scratch.path().join(name);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(data) = std::fs::read(&path)
            && let Ok(value) = serde_json::from_slice(&data)
        {
            return value;
        }
        if let Some(status) = child.0.try_wait().expect("wait for child") {
            panic!("instance exited with {status} before writing {name}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {name} in {}",
            scratch.path().display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_child_exit(child: &mut InstanceProcess) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if child.0.try_wait().expect("wait for child").is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "instance did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn heartbeat_count(scratch: &TestScratchDir, role: &str) -> u64 {
    let prefix = format!("heartbeat-{role}-");
    std::fs::read_dir(scratch.path())
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .strip_prefix(&prefix)
                        .and_then(|suffix| suffix.parse::<u64>().ok())
                })
                .count() as u64
        })
        .unwrap_or(0)
}

fn latest_heartbeat(scratch: &TestScratchDir, role: &str) -> u64 {
    let prefix = format!("heartbeat-{role}-");
    std::fs::read_dir(scratch.path())
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .strip_prefix(&prefix)
                        .and_then(|suffix| suffix.parse::<u64>().ok())
                })
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

fn wait_for_heartbeat(scratch: &TestScratchDir, role: &str, after: u64) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while heartbeat_count(scratch, role) <= after && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        heartbeat_count(scratch, role) > after,
        "{role} instance produced no heartbeat"
    );
}

fn assert_process_alive(pid: u32, what: &str) {
    use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: `pid` names a live process; the handle is closed exactly once.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }
        .unwrap_or_else(|error| panic!("{what}: OpenProcess({pid}) failed: {error}"));
    // SAFETY: `handle` was opened with PROCESS_SYNCHRONIZE and is valid.
    let waited = unsafe { WaitForSingleObject(handle, 0) };
    let _ = unsafe { CloseHandle(handle) };
    assert_eq!(
        waited, WAIT_TIMEOUT,
        "{what}: pid {pid} exited (wait {waited:?})"
    );
}

fn wait_for_process_exit(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: `pid` names a process; the handle is closed exactly once.
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
        return;
    };
    // SAFETY: `handle` was opened with PROCESS_SYNCHRONIZE and is valid.
    let waited = unsafe { WaitForSingleObject(handle, 20_000) };
    let _ = unsafe { CloseHandle(handle) };
    assert!(
        waited == windows::Win32::Foundation::WAIT_OBJECT_0,
        "shared browser pid {pid} did not exit after the last client (wait {waited:?})"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SharedPhase {
    WaitEnv,
    Creating,
    Active,
    Stopping,
}

struct SharedProfileInstance {
    directory: std::path::PathBuf,
    profile_root: std::path::PathBuf,
    role: String,
    window: Option<Arc<dyn Window>>,
    platform: Option<WindowsPlatform>,
    view: Option<WindowsWebView>,
    pending: Option<PendingWindowsView>,
    phase: SharedPhase,
    started: Instant,
    ticks: u64,
    finished: bool,
}

fn run_shared_profile_instance() {
    let directory = std::path::PathBuf::from(
        std::env::var_os(SHARED_DIRECTORY_ENV).expect("shared fixture directory"),
    );
    let profile_root = std::path::PathBuf::from(
        std::env::var_os(SHARED_PROFILE_ENV).expect("shared profile root"),
    );
    let role = std::env::var(SHARED_ROLE_ENV).expect("shared instance role");
    let instance = SharedProfileInstance {
        directory,
        profile_root,
        role,
        window: None,
        platform: None,
        view: None,
        pending: None,
        phase: SharedPhase::WaitEnv,
        started: Instant::now(),
        ticks: 0,
        finished: false,
    };
    let mut builder = EventLoop::builder();
    builder.with_any_thread(true);
    builder
        .build()
        .expect("shared instance event loop")
        .run_app(Box::new(instance))
        .expect("shared instance run");
}

impl SharedProfileInstance {
    fn write(&self, name: &str, value: Value) {
        std::fs::write(
            self.directory.join(format!("{name}-{}.json", self.role)),
            serde_json::to_vec(&value).expect("serialize instance state"),
        )
        .expect("write instance state");
    }

    fn stop_requested(&self) -> bool {
        self.directory.join(format!("stop-{}", self.role)).exists()
    }
}

impl ApplicationHandler for SharedProfileInstance {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let window: Arc<dyn Window> = Arc::from(
            event_loop
                .create_window(
                    winit::window::WindowAttributes::default()
                        .with_title("Neomacs shared-profile instance")
                        .with_visible(false)
                        .with_surface_size(winit::dpi::LogicalSize::new(320., 240.)),
                )
                .expect("shared instance window"),
        );
        let mut config = WebViewSystemConfig::default();
        config.profile_root = Some(self.profile_root.clone());
        if self.role.starts_with("explicit") {
            config.profile_slot_policy = crate::ProfileSlotPolicy::Exclusive;
        }
        let mut platform = WindowsPlatform::new(config, WebViewWake::noop());
        let _ = platform
            .try_register_host(HostWindowId::new(1), WebViewHost::new(Arc::clone(&window)))
            .expect("shared instance host");
        self.window = Some(window);
        self.platform = Some(platform);
    }

    fn window_event(
        &mut self,
        _event_loop: &dyn ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if matches!(event, WindowEvent::CloseRequested) {
            self.finished = true;
        }
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.finished {
            event_loop.exit();
            return;
        }
        if self.started.elapsed() > Duration::from_secs(180) {
            self.write("timeout", json!({"role": self.role}));
            event_loop.exit();
            return;
        }
        match self.phase {
            SharedPhase::WaitEnv => {
                let ready = match self
                    .platform
                    .as_ref()
                    .expect("platform")
                    .environment_readiness()
                {
                    EnvironmentReadiness::Failed(error) => {
                        self.write("error", json!({"ready_error": error.to_string()}));
                        event_loop.exit();
                        return;
                    }
                    EnvironmentReadiness::Creating => false,
                    EnvironmentReadiness::Ready => true,
                };
                if ready {
                    if self.role == "holder" || self.role.starts_with("explicit") {
                        let slot = self
                            .platform
                            .as_ref()
                            .expect("platform")
                            .profile_slot_directory()
                            .map(|path| path.to_string_lossy().into_owned());
                        self.write(
                            "ready",
                            json!({
                                "ready": true,
                                "pid": std::process::id(),
                                "browser_pid": null,
                                "slot": slot,
                            }),
                        );
                        self.phase = SharedPhase::Active;
                        event_loop.set_control_flow(ControlFlow::WaitUntil(
                            Instant::now() + Duration::from_millis(10),
                        ));
                        return;
                    }
                    let request = PlatformCreateRequest::new(
                        WebViewId::new(951),
                        WebViewGeneration::new(1),
                        StoragePartition::Ephemeral(WebProfileId::new(951)),
                        BrowsingRelationship::Independent,
                        WebContentSize::new(630, 574).unwrap(),
                        crate::WebViewPolicy::default(),
                        Some(NavigationTarget::Html {
                            contents: "<!doctype html>shared".into(),
                            base_uri: None,
                        }),
                    );
                    let platform = self.platform.as_mut().expect("platform");
                    let CreateOutcome::Pending(mut pending) = platform
                        .begin_create(request)
                        .expect("shared instance begin_create")
                    else {
                        panic!("shared instance creation must be asynchronous");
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
                        .expect("shared instance activate_pending");
                    self.pending = Some(pending);
                    self.phase = SharedPhase::Creating;
                }
            }
            SharedPhase::Creating => {
                let platform = self.platform.as_mut().expect("platform");
                for event in platform.drain_events() {
                    let BackendEvent::CreateFinished { result, .. } = event;
                    match result {
                        Ok(view) => self.view = Some(view),
                        Err(error) => {
                            self.write("error", json!({"create_error": error}));
                            event_loop.exit();
                            return;
                        }
                    }
                }
                if self.view.is_some() {
                    let browser_pid = self
                        .platform
                        .as_ref()
                        .expect("platform")
                        .browser_pid()
                        .map(u64::from);
                    let slot = self
                        .platform
                        .as_ref()
                        .expect("platform")
                        .profile_slot_directory()
                        .map(|path| path.to_string_lossy().into_owned());
                    self.write(
                        "ready",
                        json!({
                            "ready": true,
                            "pid": std::process::id(),
                            "browser_pid": browser_pid,
                            "slot": slot,
                        }),
                    );
                    self.phase = SharedPhase::Active;
                }
            }
            SharedPhase::Active => {
                self.ticks += 1;
                #[expect(
                    clippy::disallowed_methods,
                    reason = "test stimulus: heartbeat marker written into this test scratch directory; not a published artifact."
                )]
                if self.ticks % 5 == 0 {
                    let _ = std::fs::write(
                        self.directory
                            .join(format!("heartbeat-{}-{}", self.role, self.ticks)),
                        b"",
                    );
                }
                if self.stop_requested() {
                    match self.role.as_str() {
                        "observer" | "holder" | "explicit" | "explicit-holder" => {
                            drop(self.view.take());
                            drop(self.platform.take());
                            self.write("done", json!({"mode": "drop", "graceful": false}));
                            self.finished = true;
                        }
                        _ => {
                            drop(self.view.take());
                            let _ = self.platform.as_mut().expect("platform").request_shutdown();
                            self.phase = SharedPhase::Stopping;
                        }
                    }
                }
            }
            SharedPhase::Stopping => {
                let platform = self.platform.as_mut().expect("platform");
                if let super::ShutdownStatus::Completed { graceful, elapsed } =
                    platform.poll_shutdown()
                {
                    self.write(
                        "done",
                        json!({"mode": "graceful", "graceful": graceful, "elapsed_s": elapsed.as_secs_f64()}),
                    );
                    self.finished = true;
                }
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(10),
        ));
    }
}

/// Shutdown while the environment creation is still pending: WebView2 may
/// already have launched the browser and helpers without a `LiveRuntime`.
/// The typed state machine must drain that window (the environment callback
/// marks the creation finished and releases its environment; the deadline is
/// the hang backstop), and nothing may survive or keep the profile locked.
#[test]
fn windows_webview2_shutdown_during_environment_creation_leaves_no_tree() {
    struct EnvironmentCreationProbe {
        scratch: TestScratchDir,
        platform: Option<WindowsPlatform>,
        profile_dir: PathBuf,
        started: Instant,
        completed: Rc<Cell<bool>>,
    }

    impl ApplicationHandler for EnvironmentCreationProbe {
        fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
            if self.platform.is_some() {
                return;
            }
            let window: Arc<dyn Window> = Arc::from(
                event_loop
                    .create_window(
                        winit::window::WindowAttributes::default()
                            .with_title("Neomacs WebView2 environment-creation probe")
                            .with_visible(false)
                            .with_surface_size(winit::dpi::LogicalSize::new(320., 240.)),
                    )
                    .unwrap(),
            );
            let mut config = WebViewSystemConfig::default();
            config.profile_root = Some(self.profile_dir.clone());
            let mut platform = WindowsPlatform::new(config, WebViewWake::noop());
            let _ = platform
                .try_register_host(HostWindowId::new(1), WebViewHost::new(window))
                .unwrap_or_else(|error| panic!("WebView2 host registration failed: {error}"));
            platform.set_shutdown_deadline_override(Some(FALLBACK_DEADLINE));
            // Pre-creation state: no controller creation is pending and no
            // browser PID is known yet; the environment creation started by
            // `new` is the only in-flight work.
            assert!(
                platform.browser_pid().is_none(),
                "no browser PID is knowable before the environment exists"
            );
            assert_eq!(
                platform.pending_creations(),
                0,
                "no controller creation has been requested"
            );
            let _ = platform.request_shutdown();
            self.started = Instant::now();
            self.platform = Some(platform);
        }

        fn window_event(
            &mut self,
            event_loop: &dyn ActiveEventLoop,
            _: WindowId,
            event: WindowEvent,
        ) {
            if matches!(event, WindowEvent::CloseRequested) {
                event_loop.exit();
            }
        }

        fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
            assert!(
                self.started.elapsed() < CYCLE_BOUND,
                "environment-creation drain exceeded {CYCLE_BOUND:?}"
            );
            let Some(platform) = self.platform.as_mut() else {
                return;
            };
            let super::ShutdownStatus::Completed { graceful, elapsed } = platform.poll_shutdown()
            else {
                return;
            };
            let wall = self.started.elapsed();
            assert!(
                graceful || elapsed >= FALLBACK_DEADLINE,
                "a non-graceful environment-creation drain must reach the injected deadline (elapsed={elapsed:?})"
            );
            assert!(
                wall < SHUTDOWN_BOUND,
                "environment-creation drain wall {wall:?} exceeded {SHUTDOWN_BOUND:?}"
            );
            let settle = Instant::now() + Duration::from_secs(5);
            let mut leftovers = profile_process_ids(&self.profile_dir);
            while !leftovers.is_empty() && Instant::now() < settle {
                std::thread::sleep(Duration::from_millis(50));
                leftovers = profile_process_ids(&self.profile_dir);
            }
            assert!(
                leftovers.is_empty(),
                "processes survived a shutdown during environment creation: {leftovers:?}"
            );
            drop(self.platform.take());
            match std::fs::remove_dir_all(&self.profile_dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!(
                    "profile dir {} stayed locked after environment-creation drain: {error}",
                    self.profile_dir.display()
                ),
            }
            self.completed.set(true);
            event_loop.exit();
        }
    }

    let scratch = TestScratchDir::new("webview2-env-creation-drain").expect("scratch dir");
    let profile_dir = scratch.path().join("profile");
    std::fs::create_dir_all(&profile_dir).expect("create profile dir");
    let completed = Rc::new(Cell::new(false));
    let probe = EnvironmentCreationProbe {
        scratch,
        platform: None,
        profile_dir,
        started: Instant::now(),
        completed: completed.clone(),
    };
    let mut builder = EventLoop::builder();
    builder.with_any_thread(true);
    builder.build().unwrap().run_app(Box::new(probe)).unwrap();
    assert!(
        completed.get(),
        "the environment-creation drain cycle must complete"
    );
}

/// Drop with no `request_shutdown` while the environment creation is in
/// flight: the backstop must identify the slot's processes from the process
/// table (WebView2's own list is empty at that point) and leave nothing alive.
#[test]
fn windows_webview2_drop_during_environment_creation_leaves_no_tree() {
    struct DropDuringEnvironmentProbe {
        scratch: TestScratchDir,
        profile_dir: PathBuf,
        dropped: Rc<Cell<bool>>,
    }

    impl ApplicationHandler for DropDuringEnvironmentProbe {
        fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
            if self.dropped.get() {
                return;
            }
            let window: Arc<dyn Window> = Arc::from(
                event_loop
                    .create_window(
                        winit::window::WindowAttributes::default()
                            .with_title("Neomacs WebView2 environment-drop probe")
                            .with_visible(false)
                            .with_surface_size(winit::dpi::LogicalSize::new(320., 240.)),
                    )
                    .unwrap(),
            );
            let mut config = WebViewSystemConfig::default();
            config.profile_root = Some(self.profile_dir.clone());
            let mut platform = WindowsPlatform::new(config, WebViewWake::noop());
            let _ = platform
                .try_register_host(HostWindowId::new(1), WebViewHost::new(window))
                .unwrap_or_else(|error| panic!("WebView2 host registration failed: {error}"));
            assert!(platform.browser_pid().is_none());
            // The backstop runs synchronously in Drop; no pump and no
            // request_shutdown. A watchdog proves Drop returns.
            let (finished_tx, finished_rx) = std::sync::mpsc::channel();
            let watchdog = std::thread::spawn(move || {
                if finished_rx.recv_timeout(Duration::from_secs(10)).is_err() {
                    std::process::abort();
                }
            });
            drop(platform);
            let _ = finished_tx.send(());
            watchdog.join().expect("drop watchdog");
            self.dropped.set(true);
            event_loop.exit();
        }

        fn window_event(
            &mut self,
            event_loop: &dyn ActiveEventLoop,
            _: WindowId,
            event: WindowEvent,
        ) {
            if matches!(event, WindowEvent::CloseRequested) {
                event_loop.exit();
            }
        }
    }

    let scratch = TestScratchDir::new("webview2-env-drop-backstop").expect("scratch dir");
    let profile_dir = scratch.path().join("profile");
    std::fs::create_dir_all(&profile_dir).expect("create profile dir");
    let dropped = Rc::new(Cell::new(false));
    let probe = DropDuringEnvironmentProbe {
        scratch,
        profile_dir: profile_dir.clone(),
        dropped: dropped.clone(),
    };
    let mut builder = EventLoop::builder();
    builder.with_any_thread(true);
    builder.build().unwrap().run_app(Box::new(probe)).unwrap();
    assert!(dropped.get(), "the drop backstop cycle must run");
    let settle = Instant::now() + Duration::from_secs(5);
    let mut leftovers = profile_process_ids(&profile_dir);
    while !leftovers.is_empty() && Instant::now() < settle {
        std::thread::sleep(Duration::from_millis(50));
        leftovers = profile_process_ids(&profile_dir);
    }
    assert!(
        leftovers.is_empty(),
        "processes survived a Drop during environment creation: {leftovers:?}"
    );
    match std::fs::remove_dir_all(&profile_dir) {
        Ok(()) => {}
        // A process that exited between the scan and the removal may already
        // have removed its own subtree; NotFound means the directory is gone,
        // which is exactly the releasability this row proves.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!(
            "profile dir {} stayed locked after a Drop backstop: {error}",
            profile_dir.display()
        ),
    }
}
