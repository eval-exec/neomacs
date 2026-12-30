//! Native event-loop startup before font-owned window geometry is available.

use super::gpu_startup::GpuStartupError;
use super::{RenderApp, RenderEventLoopProxy, SharedMonitorInfo};
use crate::thread_comm::{
    COMMAND_CHANNEL_CAPACITY, LifecycleCommand, RenderCommand, WindowCommand,
};
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use std::{cell::RefCell, rc::Rc};
use std::{collections::VecDeque, ops::ControlFlow as CommandFlow};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::WindowId,
};

/// Evaluator-selected dimensions in Emacs pixels. No font handle crosses threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitialWindowSize {
    pub width: u32,
    pub height: u32,
}

impl InitialWindowSize {
    pub(super) fn observe_content(&mut self, width: u32, height: u32) {
        // A suspended or fully covered surface cannot replace the dimensions
        // needed to recreate the editor when native surfaces become available.
        if width != 0 && height != 0 {
            *self = Self { width, height };
        }
    }
}

/// Whether a primary resize command was queued before renderer-ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QueuedPrimaryResize {
    Absent,
    Queued,
}

/// What renderer-ready does with the primary window's current content size.
///
/// GNU `xg_frame_resized` (`src/gtkutil.c` 1144-1171) calls `change_frame_size`
/// when the configured size differs from `FRAME_PIXEL_WIDTH`/`HEIGHT` or from
/// a pending `new_width`/`new_height`. PGTK reaches that function from
/// `size_allocate` (`src/pgtkterm.c` 5118-5131). The size Emacs assumes here is
/// [`RequestedContentSize`]; a queued primary resize is the pending request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadySizePublication {
    /// The configured size differs from the size Emacs assumes.
    Publish,
    /// Emacs already assumes this size, or it is not a usable configure.
    /// The queued resize settles the frame.
    SupersededByQueuedResize,
}

/// The size, in Emacs pixels, the primary window was first asked for.
///
/// Emacs assumes it until a configure that differs is published. Renderer-ready
/// compares the window's current content size with it, including a resize that
/// arrived during GPU startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RequestedContentSize(InitialWindowSize);

impl RequestedContentSize {
    pub(super) const fn new(width: u32, height: u32) -> Self {
        Self(InitialWindowSize { width, height })
    }

    /// Publish when the configured size differs from the size Emacs assumes.
    ///
    /// A zero dimension is not a usable configure. [`InitialWindowSize::observe_content`]
    /// already refuses one, and a queued resize must not publish `0x0` either.
    /// With no queued resize the pre-existing path still publishes, including `0x0`.
    pub(super) fn ready_publication(
        self,
        queued: QueuedPrimaryResize,
        created: (u32, u32),
    ) -> ReadySizePublication {
        let assumed = (self.0.width, self.0.height);
        let zero = created.0 == 0 || created.1 == 0;
        match queued {
            QueuedPrimaryResize::Absent => ReadySizePublication::Publish,
            QueuedPrimaryResize::Queued if zero || created == assumed => {
                ReadySizePublication::SupersededByQueuedResize
            }
            QueuedPrimaryResize::Queued => ReadySizePublication::Publish,
        }
    }
}

/// Renderer-ready decision, including a later ready after the request was consumed.
///
/// `requested == None` is the device-loss rebuild (`recover_from_device_loss`
/// calls `init_wgpu`) and any ready that skipped the first `create_window`
/// record. Emacs was already told a size, so a queued resize keeps the
/// suppression from before the creation-size publish.
pub(super) fn ready_size_publication(
    requested: Option<RequestedContentSize>,
    queued: QueuedPrimaryResize,
    created: (u32, u32),
) -> ReadySizePublication {
    match requested {
        Some(requested) => requested.ready_publication(queued, created),
        None => match queued {
            QueuedPrimaryResize::Queued => ReadySizePublication::SupersededByQueuedResize,
            QueuedPrimaryResize::Absent => ReadySizePublication::Publish,
        },
    }
}

/// Final logical intent for a native window that has not been allocated yet.
/// Geometry observations may change size without resetting visibility or chrome.
#[derive(Clone, Debug)]
pub struct InitialWindowPreparation {
    pub size: InitialWindowSize,
    pub visibility: crate::thread_comm::WindowVisibility,
    pub decorated: bool,
    pub override_redirect: bool,
    pub window_identity: crate::window_identity::WindowIdentity,
    pub title: Option<String>,
    pub position: Option<neomacs_display_protocol::WindowPlacement>,
    pub geometry_hints: Option<neovm_core::window::GuiFrameGeometryHints>,
    pub appearance: neomacs_display_protocol::NativeWindowAppearance,
    pub transparent_titlebar: Option<bool>,
    pub background: Option<neomacs_display_protocol::Color>,
}

/// Consuming preparation reply. Success, failure and unwind all wake the native
/// loop after publishing their outcome; an idle loop never needs a polling timer.
pub struct InitialWindowReply {
    sender: Option<Sender<Result<InitialWindowPreparation, String>>>,
    proxy: RenderEventLoopProxy,
}

pub struct InitialWindowReceiver(Receiver<Result<InitialWindowPreparation, String>>);

/// Retain on the evaluator stack until it exits. While surfaces are unavailable,
/// the native loop must distinguish prepared geometry from a departed evaluator.
#[must_use = "retain on the evaluator stack until GUI evaluation ends"]
pub struct InitialWindowLifetime {
    _reply: InitialWindowReply,
}

impl InitialWindowReply {
    pub fn channel(proxy: RenderEventLoopProxy) -> (Self, InitialWindowReceiver) {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        (
            Self {
                sender: Some(sender),
                proxy,
            },
            InitialWindowReceiver(receiver),
        )
    }

    /// None means the native loop has already closed; abandon GUI installation.
    pub fn ready(self, preparation: InitialWindowPreparation) -> Option<InitialWindowLifetime> {
        self.sender.as_ref().unwrap().send(Ok(preparation)).ok()?;
        self.proxy.wake_up();
        Some(InitialWindowLifetime { _reply: self })
    }

    pub fn failed(mut self, error: String) {
        let _ = self.sender.take().unwrap().send(Err(error));
    }
}

impl Drop for InitialWindowReply {
    fn drop(&mut self) {
        // Disconnect before waking on unwind, or try_recv could still see Empty.
        drop(self.sender.take());
        self.proxy.wake_up();
    }
}

/// Why the native loop stopped before a frame was shown.
///
/// `Gpu` is a typed startup failure. `Closed` is the loop ending with no GPU
/// error recorded. Callers match the GPU kind instead of parsing the sentence.
#[derive(Debug)]
pub enum StartupInterrupt {
    Gpu(GpuStartupError),
    Closed { detail: String },
}

impl std::fmt::Display for StartupInterrupt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Gpu(error) => std::fmt::Display::fmt(error, formatter),
            Self::Closed { detail } => formatter.write_str(detail),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RenderLoopError {
    #[error("{detail}")]
    Preparation { detail: String, gpu_cancelled: bool },
    /// The evaluator may still be in external I/O. The caller must not join it
    /// before ending the process in response to this native startup failure.
    #[error("native event loop closed during GUI preparation: {0}")]
    StartupInterrupted(StartupInterrupt),
    #[error("event loop error: {0}")]
    EventLoop(String),
}

impl RenderLoopError {
    /// Whether a GPU startup/prelude worker may still be running inside
    /// foreign driver code, requiring process exit to bypass library
    /// finalizers (`_exit` / `TerminateProcess`).
    pub const fn requires_finalizer_bypass(&self) -> bool {
        match self {
            Self::StartupInterrupted(_) => true,
            Self::Preparation { gpu_cancelled, .. } => *gpu_cancelled,
            Self::EventLoop(_) => false,
        }
    }
}

#[must_use = "GpuStartupCancelled requires bypassing foreign-library finalizers on process exit"]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderLoopExit {
    Finished,
    /// Native resources have been released, but a driver worker may still be
    /// inside foreign code. Process exit must bypass library exit callbacks.
    GpuStartupCancelled,
}

impl RenderLoopExit {
    /// Whether process exit must bypass foreign-library finalizers (`_exit` /
    /// `TerminateProcess`) so `_dl_fini` cannot race a live GPU startup worker.
    pub const fn requires_finalizer_bypass(self) -> bool {
        matches!(self, Self::GpuStartupCancelled)
    }
}

pub(super) enum InitialWindow {
    Waiting(InitialWindowReceiver),
    Ready {
        preparation: InitialWindowPreparation,
        evaluator: Option<Receiver<Result<InitialWindowPreparation, String>>>,
    },
}

/// The native actor consumes commands even before a window may be allocated.
/// Transfer the ordered work to RenderApp when geometry becomes available.
#[derive(Default)]
struct PreparingCommands(VecDeque<RenderCommand>);

impl PreparingCommands {
    fn handle_one(
        &mut self,
        command: RenderCommand,
        receiver: &Receiver<RenderCommand>,
    ) -> CommandFlow<()> {
        match command {
            RenderCommand::Lifecycle(LifecycleCommand::Shutdown) => CommandFlow::Break(()),
            RenderCommand::Lifecycle(LifecycleCommand::WakeMainThreadPump) => {
                CommandFlow::Continue(())
            }
            RenderCommand::Lifecycle(LifecycleCommand::RunMainThreadTask(task)) => {
                let mut shutdown = false;
                let mut pump = PreparingMainThreadPump {
                    commands: self,
                    receiver,
                    shutdown: &mut shutdown,
                };
                task.run(&mut pump);
                if shutdown {
                    CommandFlow::Break(())
                } else {
                    CommandFlow::Continue(())
                }
            }
            // The evaluator waits for the script before it can create the
            // first window, so the script cannot wait for that window.
            #[cfg(target_os = "macos")]
            RenderCommand::Window(WindowCommand::NsRunAppleScript { source, reply }) => {
                crate::platform::macos::applescript::serve(&source, &reply);
                CommandFlow::Continue(())
            }
            #[cfg(target_os = "macos")]
            RenderCommand::Window(WindowCommand::NsPerformService {
                service,
                text,
                reply,
            }) => {
                crate::render_thread::macos_services::serve(&service, text.as_deref(), &reply);
                CommandFlow::Continue(())
            }
            RenderCommand::Window(WindowCommand::RefreshFrameOpacity)
                if matches!(
                    self.0.back(),
                    Some(RenderCommand::Window(WindowCommand::RefreshFrameOpacity))
                ) =>
            {
                CommandFlow::Continue(())
            }
            command => {
                self.0.push_back(command);
                CommandFlow::Continue(())
            }
        }
    }

    fn drain(&mut self, receiver: &Receiver<RenderCommand>) -> CommandFlow<()> {
        // Bound each dispatch so command traffic cannot starve readiness or
        // native events. A remaining batch schedules another wake below.
        for command in receiver.try_iter().take(COMMAND_CHANNEL_CAPACITY) {
            if matches!(self.handle_one(command, receiver), CommandFlow::Break(())) {
                return CommandFlow::Break(());
            }
        }
        CommandFlow::Continue(())
    }
}

struct PreparingMainThreadPump<'a> {
    commands: &'a mut PreparingCommands,
    receiver: &'a Receiver<RenderCommand>,
    shutdown: &'a mut bool,
}

impl neomacs_display_protocol::MainThreadPump for PreparingMainThreadPump<'_> {
    fn pump_until_ready(&mut self, is_ready: &dyn Fn() -> bool) {
        while !is_ready() {
            if let Ok(command) = self.receiver.try_recv() {
                if matches!(
                    self.commands.handle_one(command, self.receiver),
                    CommandFlow::Break(())
                ) {
                    *self.shutdown = true;
                }
                continue;
            }
            if is_ready() {
                break;
            }
            match self.receiver.recv() {
                Ok(command) => {
                    if matches!(
                        self.commands.handle_one(command, self.receiver),
                        CommandFlow::Break(())
                    ) {
                        *self.shutdown = true;
                    }
                }
                Err(_) => break,
            }
        }
    }
}

enum Phase<F> {
    Preparing {
        initial: InitialWindow,
        create: F,
        receiver: Receiver<RenderCommand>,
        commands: PreparingCommands,
    },
    Running(Box<RenderApp>),
    Stopped,
}

#[derive(Default)]
enum Outcome {
    #[default]
    Preparing,
    Running,
    EvaluatorExited,
    Failed(String),
    GpuFailed(GpuStartupError),
}

impl Outcome {
    fn observe_evaluator_shutdown(
        &mut self,
        gpu_was_ready: bool,
        reason: Option<super::state::RenderShutdownReason>,
    ) -> bool {
        // Evaluator departure is a successful startup cancellation only while
        // preparing. Running records history: recovery or teardown may remove
        // the GPU without turning an established session back into startup.
        match self {
            Self::Preparing
                if !gpu_was_ready
                    && matches!(
                        reason,
                        Some(super::state::RenderShutdownReason::EvaluatorShutdown)
                    ) =>
            {
                *self = Self::EvaluatorExited;
                true
            }
            Self::Preparing
            | Self::Running
            | Self::EvaluatorExited
            | Self::Failed(_)
            | Self::GpuFailed(_) => false,
        }
    }

    fn finish(
        self,
        result: Result<(), impl ToString>,
        gpu_cancelled: bool,
    ) -> Result<RenderLoopExit, RenderLoopError> {
        let successful_exit = || {
            if gpu_cancelled {
                RenderLoopExit::GpuStartupCancelled
            } else {
                RenderLoopExit::Finished
            }
        };
        match self {
            Self::Preparing => Err(RenderLoopError::StartupInterrupted(
                StartupInterrupt::Closed {
                    detail: result
                        .err()
                        .map_or_else(|| "event loop exited".into(), |error| error.to_string()),
                },
            )),
            Self::Failed(detail) => Err(RenderLoopError::Preparation {
                detail,
                gpu_cancelled,
            }),
            Self::GpuFailed(error) => Err(RenderLoopError::StartupInterrupted(
                StartupInterrupt::Gpu(error),
            )),
            Self::EvaluatorExited => Ok(successful_exit()),
            Self::Running => result.map(|()| successful_exit()).map_err(|error| {
                if gpu_cancelled {
                    RenderLoopError::StartupInterrupted(StartupInterrupt::Closed {
                        detail: error.to_string(),
                    })
                } else {
                    RenderLoopError::EventLoop(error.to_string())
                }
            }),
        }
    }
}

/// The event loop records a lifecycle `startup_error` as
/// [`Outcome::GpuFailed`] and `finish` turns that into
/// [`RenderLoopError::StartupInterrupted`]. Tests use this instead of
/// building the interrupt by hand.
#[cfg(test)]
pub(super) fn render_error_for_gpu_startup(error: GpuStartupError) -> RenderLoopError {
    match Outcome::GpuFailed(error).finish(Ok::<(), String>(()), false) {
        Err(error) => error,
        Ok(_) => panic!("a GPU startup failure finishes as StartupInterrupted"),
    }
}

struct StartingApp<F> {
    phase: Phase<F>,
    shared_monitors: SharedMonitorInfo,
    monitor_refresh_gate: super::monitor_tracker::MonitorRefreshGate,
    monitor_tracker: super::lifecycle::PlatformMonitorTracker,
    #[cfg(target_os = "macos")]
    screen_parameters_observer: Option<super::macos_monitors::ScreenParametersObserverHandle>,
    can_create_surfaces: bool,
    outcome: Rc<RefCell<Outcome>>,
    evaluator: Option<Receiver<Result<InitialWindowPreparation, String>>>,
    gpu_cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// GPU bring-up started before the first window, handed to the app.
    gpu_prelude: super::gpu_prelude::GpuPreludeSlot,
}

impl<F: FnOnce(InitialWindowSize) -> RenderApp> ApplicationHandler for StartingApp<F> {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.can_create_surfaces = true;
        // Instance creation, adapter enumeration and a predicted device need
        // only the display connection: overlap them with Lisp startup.
        if matches!(self.phase, Phase::Preparing { .. }) {
            self.gpu_prelude.start_once(
                || crate::wgpu_instance_descriptor_with_display(event_loop.owned_display_handle()),
                || event_loop.create_proxy(),
                &self.gpu_cancelled,
                neomacs_display_protocol::frame_time::observe_platform_now(),
            );
        }
        if let Phase::Running(app) = &mut self.phase {
            app.can_create_surfaces(event_loop);
        }
    }

    fn destroy_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.can_create_surfaces = false;
        if let Phase::Running(app) = &mut self.phase {
            app.destroy_surfaces(event_loop);
        }
    }

    fn window_event(&mut self, event_loop: &dyn ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let Phase::Running(app) = &mut self.phase {
            if app
                .gpu_startup
                .as_ref()
                .is_some_and(|pending| pending.window_id() == id)
                && matches!(event, WindowEvent::CloseRequested | WindowEvent::Destroyed)
            {
                // A user close follows the ordinary WindowClose/evaluator exit
                // path. It is not an unexpected native-display interruption.
                *self.outcome.borrow_mut() = Outcome::Running;
            }
            app.window_event(event_loop, id, event);
        }
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        if self.screen_parameters_observer.is_none() {
            let dirty = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            if let Some(handle) = super::macos_monitors::install_screen_parameters_observer(
                event_loop.create_proxy(),
                std::sync::Arc::clone(&dirty),
            ) {
                self.screen_parameters_observer = Some(handle);
                self.monitor_refresh_gate =
                    super::monitor_tracker::MonitorRefreshGate::dirty_flag(dirty);
            }
        }
        if let Phase::Preparing {
            initial,
            receiver,
            commands,
            ..
        } = &mut self.phase
        {
            // Lisp can query display geometry during initialization before
            // requesting its first GUI frame. Publish that connection metadata
            // independently of first-window readiness and surface permission.
            if self
                .shared_monitors
                .0
                .lock()
                .is_ok_and(|monitors| monitors.is_empty())
            {
                let snapshot = RenderApp::collect_monitor_snapshot_with_tracker(
                    event_loop,
                    &mut self.monitor_tracker,
                );
                super::lifecycle::publish_monitor_snapshot(&self.shared_monitors, &snapshot);
            }
            if let InitialWindow::Waiting(receiver) = initial {
                let result = match receiver.0.try_recv() {
                    Ok(result) => Some(result),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => {
                        // early-init may intentionally exit before creating
                        // any GUI frame. Join the worker for its authoritative
                        // status or panic, just as after readiness below.
                        *self.outcome.borrow_mut() = Outcome::EvaluatorExited;
                        self.phase = Phase::Stopped;
                        event_loop.exit();
                        return;
                    }
                };
                match result {
                    Some(Ok(preparation)) => {
                        *initial = InitialWindow::Ready {
                            preparation,
                            evaluator: Some(receiver.0.clone()),
                        };
                    }
                    Some(Err(error)) => {
                        *self.outcome.borrow_mut() = Outcome::Failed(error);
                        self.phase = Phase::Stopped;
                        event_loop.exit();
                        return;
                    }
                    None => {}
                }
            }
            if commands.drain(receiver).is_break() {
                *self.outcome.borrow_mut() = Outcome::EvaluatorExited;
                self.phase = Phase::Stopped;
                event_loop.exit();
                return;
            }
            if !receiver.is_empty() {
                event_loop.create_proxy().wake_up();
            }
            if matches!(initial, InitialWindow::Waiting(_)) {
                event_loop.set_control_flow(ControlFlow::Wait);
                return;
            }
            if let InitialWindow::Ready {
                evaluator: Some(evaluator),
                ..
            } = initial
                && matches!(evaluator.try_recv(), Err(TryRecvError::Disconnected))
            {
                // The caller joins to distinguish kill-emacs (including status
                // 0) from panic. Completion after readiness is not itself an error.
                *self.outcome.borrow_mut() = Outcome::EvaluatorExited;
                self.phase = Phase::Stopped;
                event_loop.exit();
                return;
            }
            if !self.can_create_surfaces {
                event_loop.set_control_flow(ControlFlow::Wait);
                return;
            }
            if let Phase::Preparing {
                initial:
                    InitialWindow::Ready {
                        preparation,
                        evaluator,
                    },
                create,
                mut commands,
                ..
            } = std::mem::replace(&mut self.phase, Phase::Stopped)
            {
                let mut app = Box::new(create(preparation.size));
                app.startup_commands.append(&mut commands.0);
                app.frame_windows
                    .set_window_identity(preparation.window_identity.clone());
                let primary = app
                    .frame_windows
                    .primary_window_mut()
                    .expect("initial primary window state");
                primary.apply_initial_preparation(&preparation);
                app.frame_windows
                    .set_primary_override_redirect(preparation.override_redirect);
                app.gpu_startup_cancelled = self.gpu_cancelled.clone();
                app.gpu_prelude = self.gpu_prelude.release();
                app.monitor_refresh_gate = std::mem::replace(
                    &mut self.monitor_refresh_gate,
                    super::monitor_tracker::MonitorRefreshGate::for_platform(),
                );
                app.monitor_tracker = std::mem::take(&mut self.monitor_tracker);
                app.can_create_surfaces(event_loop);
                self.evaluator = evaluator;
                self.phase = Phase::Running(app);
            }
        }
        if self.evaluator.as_ref().is_some_and(|evaluator| {
            matches!(evaluator.try_recv(), Err(TryRecvError::Disconnected))
        }) {
            *self.outcome.borrow_mut() = Outcome::EvaluatorExited;
            if let Phase::Running(app) = &mut self.phase {
                // Keep the render app, and the WebView2 environment, alive
                // until the event loop has observed browser exit or the
                // deadline. Dropping the phase here would kill the browser
                // from `Drop` before `BrowserProcessExited` can fire.
                app.lifecycle_flags
                    .request_shutdown(super::state::RenderShutdownReason::EvaluatorShutdown);
                if app.exit_after_webview_shutdown(event_loop) {
                    self.phase = Phase::Stopped;
                }
                return;
            }
            self.phase = Phase::Stopped;
            event_loop.exit();
            return;
        }
        if let Phase::Running(app) = &mut self.phase {
            let gpu_was_ready = app.gpu.is_some();
            app.about_to_wait(event_loop);
            let evaluator_exited = self
                .outcome
                .borrow_mut()
                .observe_evaluator_shutdown(gpu_was_ready, app.lifecycle_flags.shutdown_reason());
            if !evaluator_exited {
                if let Some(error) = app.startup_error.take() {
                    *self.outcome.borrow_mut() = Outcome::GpuFailed(error);
                    self.phase = Phase::Stopped;
                    event_loop.exit();
                } else if app.gpu.is_some() {
                    self.evaluator = None;
                    *self.outcome.borrow_mut() = Outcome::Running;
                }
            }
        }
    }

    // Both startup replies and render commands are drained at about_to_wait,
    // after native dispatch, using the same wake-only contract as RenderApp.
    fn proxy_wake_up(&mut self, _event_loop: &dyn ActiveEventLoop) {}
}

pub(super) fn run(
    event_loop: EventLoop,
    initial: InitialWindow,
    shared_monitors: SharedMonitorInfo,
    command_rx: Receiver<RenderCommand>,
    create: impl FnOnce(InitialWindowSize) -> RenderApp + 'static,
) -> Result<RenderLoopExit, RenderLoopError> {
    event_loop.set_control_flow(ControlFlow::Wait);
    let outcome = Rc::new(RefCell::new(Outcome::Preparing));
    let gpu_cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let result = event_loop.run_app(Box::new(StartingApp {
        phase: Phase::Preparing {
            initial,
            create,
            receiver: command_rx,
            commands: PreparingCommands::default(),
        },
        shared_monitors,
        monitor_refresh_gate: super::monitor_tracker::MonitorRefreshGate::for_platform(),
        monitor_tracker: super::lifecycle::PlatformMonitorTracker::default(),
        #[cfg(target_os = "macos")]
        screen_parameters_observer: None,
        can_create_surfaces: false,
        outcome: Rc::clone(&outcome),
        evaluator: None,
        gpu_cancelled: gpu_cancelled.clone(),
        gpu_prelude: super::gpu_prelude::GpuPreludeSlot::Unstarted,
    }));
    std::mem::take(&mut *outcome.borrow_mut()).finish(
        result,
        gpu_cancelled.load(std::sync::atomic::Ordering::Acquire),
    )
}

#[cfg(test)]
#[path = "tests/startup_test.rs"]
mod startup_test;

#[cfg(test)]
#[path = "tests/startup_cache_obligation_test.rs"]
mod startup_cache_obligation_test;
