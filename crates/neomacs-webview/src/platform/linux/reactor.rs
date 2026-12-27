//! Event-driven owner for Linux WPEPlatform state.
//!
//! The winit thread only holds [`WpeReactorHandle`]. Every WPE/GObject pointer
//! is created, called, and destroyed on this reactor thread, whose blocking
//! `GMainContext` is woken by typed commands. Native pointers therefore cannot
//! cross the thread boundary by construction.

use std::collections::HashMap;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use super::engine::{ThreadMainContext, WpeBackend};
use super::sys::{self, GMainContext};
use super::view::{
    CapturedFrame, DmaBufData, NativeWpeBufferLease, RenderedWpeBuffer, WpeFrameTransport,
    WpeViewCreation, WpeViewState, WpeWebView,
};
use super::{LinuxProfileKey, NetworkSession, file_navigation_uri};
use crate::backend::{PlatformCreateRequest, PlatformUpdate};
use crate::model::{DmaBufFrameLease, DmaBufLease};
use crate::{
    DmaBufFrame, DmaBufPlane, FindAction, FocusIntent, HistoryAction, NavigationTarget, PixelFrame,
    ScriptError, ScriptRequest, SyntheticKeyPress, WebContentSize, WebViewEvent, WebViewFrame,
    WebViewGeneration, WebViewId, WebViewInput, WebViewSystemConfig, WebViewWake, ZoomDelta,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct FrameLeaseId(u64);

/// Monotonic identifier for one [`WpeReactorHandle`] session multiplexed onto
/// the process-lifetime WPE reactor thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SessionId(u64);

/// Upper bound on waiting for the reactor thread to finish synchronous session
/// teardown during [`WpeReactorHandle::drop`].
///
/// Normal teardown drops views, leases, network sessions, display, and the
/// profile slot in a few milliseconds without terminating the reactor thread.
/// Bounding the wait ensures a wedged graphics driver inside display
/// finalization cannot freeze process exit indefinitely.
const SESSION_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum non-blocking `g_main_context_iteration(ctx, FALSE)` pumps executed
/// per teardown phase to flush `WebPageProxy::close()`'s next-tick
/// `ProcessToClose` closures cleanly outside `RunLoop::m_nextIterationLock`.
const MAX_TEARDOWN_DRAIN_ITERATIONS: usize = 64;

enum WpeCommand {
    ImportFormats(neomacs_display_protocol::DmaBufImportFormats),
    Create(PlatformCreateRequest),
    SetScale {
        id: WebViewId,
        generation: WebViewGeneration,
        scale: neomacs_display_protocol::DeviceScale,
    },
    Resize {
        id: WebViewId,
        generation: WebViewGeneration,
        size: WebContentSize,
    },
    Navigate {
        id: WebViewId,
        generation: WebViewGeneration,
        target: NavigationTarget,
    },
    History {
        id: WebViewId,
        generation: WebViewGeneration,
        action: HistoryAction,
    },
    StopLoading {
        id: WebViewId,
        generation: WebViewGeneration,
    },
    AdjustZoom {
        id: WebViewId,
        generation: WebViewGeneration,
        delta: ZoomDelta,
    },
    Find {
        id: WebViewId,
        generation: WebViewGeneration,
        action: FindAction,
    },
    SetCookieStorageFile {
        id: WebViewId,
        generation: WebViewGeneration,
        path: PathBuf,
    },
    SyntheticKeyPress {
        id: WebViewId,
        generation: WebViewGeneration,
        key: SyntheticKeyPress,
    },
    EvaluateScript {
        generation: WebViewGeneration,
        request: ScriptRequest,
    },
    Focus {
        id: WebViewId,
        generation: WebViewGeneration,
        intent: FocusIntent,
    },
    Input {
        id: WebViewId,
        generation: WebViewGeneration,
        input: WebViewInput,
    },
    Close {
        id: WebViewId,
        generation: WebViewGeneration,
    },
    ReleaseFrame(FrameLeaseId),
    RequestPixels(FrameLeaseId),
}

enum ReactorMessage {
    BeginSession {
        id: SessionId,
        config: WebViewSystemConfig,
        mailbox: Arc<ReactorMailbox>,
        wake: WebViewWake,
    },
    Command {
        id: SessionId,
        command: WpeCommand,
    },
    EndSession {
        id: SessionId,
        ack: mpsc::SyncSender<()>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShutdownAck {
    Completed,
    TimedOut,
    ReactorDisconnected,
}

fn wait_for_shutdown_ack(ack: mpsc::Receiver<()>, timeout: Duration) -> ShutdownAck {
    match ack.recv_timeout(timeout) {
        Ok(()) => ShutdownAck::Completed,
        Err(mpsc::RecvTimeoutError::Timeout) => ShutdownAck::TimedOut,
        Err(mpsc::RecvTimeoutError::Disconnected) => ShutdownAck::ReactorDisconnected,
    }
}

/// Thread-safe wake access to the reactor's GLib context.
///
/// The mutex closes the load/free race during shutdown: `clear_context` cannot
/// return while another thread is inside `g_main_context_wakeup`.
#[derive(Default)]
struct ReactorSignal {
    context: Mutex<Option<WakeableMainContext>>,
}

/// Typed cross-thread capability for GLib's explicitly thread-safe wake call.
/// It permits no access to the context other than `g_main_context_wakeup`.
#[derive(Clone, Copy)]
struct WakeableMainContext(NonNull<GMainContext>);

// SAFETY: GLib documents g_main_context_wakeup as callable from any thread;
// the mutex in ReactorSignal serializes it with reactor teardown.
unsafe impl Send for WakeableMainContext {}
unsafe impl Sync for WakeableMainContext {}

impl ReactorSignal {
    fn install_context(&self, context: *mut GMainContext) {
        *self.context.lock().expect("WPE reactor context") = Some(WakeableMainContext(
            NonNull::new(context).expect("WPE reactor context is null"),
        ));
    }

    fn clear_context(&self) {
        *self.context.lock().expect("WPE reactor context") = None;
    }

    fn wake(&self) {
        let context = self.context.lock().expect("WPE reactor context");
        if let Some(context) = *context {
            // SAFETY: `install_context` publishes one referenced context and
            // `clear_context` is serialized with this call before teardown.
            unsafe { (sys::loaded_api().g_main_context_wakeup)(context.0.as_ptr()) };
        }
    }
}

#[derive(Clone)]
struct ReactorSender {
    session_id: SessionId,
    commands: mpsc::Sender<ReactorMessage>,
    signal: Arc<ReactorSignal>,
}

impl ReactorSender {
    fn send(&self, command: WpeCommand) -> Result<(), String> {
        self.commands
            .send(ReactorMessage::Command {
                id: self.session_id,
                command,
            })
            .map_err(|_| "WPE reactor has stopped".to_owned())?;
        self.signal.wake();
        Ok(())
    }

    fn end_session(&self, timeout: Duration) -> ShutdownAck {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self
            .commands
            .send(ReactorMessage::EndSession {
                id: self.session_id,
                ack: ack_tx,
            })
            .is_err()
        {
            return ShutdownAck::ReactorDisconnected;
        }
        self.signal.wake();
        wait_for_shutdown_ack(ack_rx, timeout)
    }
}

/// Process-lifetime owner of the dedicated `"neomacs-wpe-reactor"` thread.
///
/// WebKit's `WebKit::webkitInitialize()` runs once per process and binds the
/// global `WTF::RunLoop::s_mainRunLoop` pointer to the calling thread's
/// `ThreadSpecific<RunLoop::Holder>`. Exiting that thread triggers glibc's TLS
/// destructor `RunLoop::threadWillExit()`, which calls
/// `m_nextIteration.clear()` while holding `m_nextIterationLock` and deadlocks
/// with `IPC::Connection`'s `ReceiveQueue` threads (issue #1507), and leaves
/// `s_mainRunLoop` dangling for any later session.
///
/// Keeping one lazily-spawned reactor thread alive for the lifetime of the
/// process eliminates `RunLoop::threadWillExit()` completely while letting each
/// [`WpeReactorHandle`] create and cleanly tear down its own scoped session.
struct ProcessWpeReactor {
    commands: mpsc::Sender<ReactorMessage>,
    signal: Arc<ReactorSignal>,
    next_session_id: AtomicU64,
}

impl ProcessWpeReactor {
    fn global() -> &'static Self {
        static REACTOR: OnceLock<ProcessWpeReactor> = OnceLock::new();
        REACTOR.get_or_init(|| {
            let (commands, receiver) = mpsc::channel();
            let signal = Arc::new(ReactorSignal::default());
            let thread_commands = commands.clone();
            let thread_signal = Arc::clone(&signal);
            std::thread::Builder::new()
                .name("neomacs-wpe-reactor".to_owned())
                .spawn(move || {
                    run_process_reactor(receiver, thread_commands, thread_signal);
                })
                .expect("failed to spawn WPE reactor thread");
            Self {
                commands,
                signal,
                next_session_id: AtomicU64::new(1),
            }
        })
    }

    fn open_session(
        &self,
        config: WebViewSystemConfig,
        mailbox: Arc<ReactorMailbox>,
        wake: WebViewWake,
    ) -> ReactorSender {
        let session_id = SessionId(self.next_session_id.fetch_add(1, Ordering::Relaxed));
        let _ = self.commands.send(ReactorMessage::BeginSession {
            id: session_id,
            config,
            mailbox,
            wake,
        });
        self.signal.wake();
        ReactorSender {
            session_id,
            commands: self.commands.clone(),
            signal: Arc::clone(&self.signal),
        }
    }
}

struct RemoteWpeBufferLease {
    id: FrameLeaseId,
    reactor: ReactorSender,
}

impl DmaBufLease for RemoteWpeBufferLease {
    fn request_pixels(&self) {
        let _ = self.reactor.send(WpeCommand::RequestPixels(self.id));
    }
}

impl Drop for RemoteWpeBufferLease {
    fn drop(&mut self) {
        let _ = self.reactor.send(WpeCommand::ReleaseFrame(self.id));
    }
}

pub(super) enum ReactorEvent {
    CreateFinished {
        id: WebViewId,
        generation: WebViewGeneration,
        result: Result<(), String>,
    },
    View(WebViewEvent),
}

#[derive(Default)]
struct PendingFrames {
    latest: Option<WebViewFrame>,
}

impl PendingFrames {
    fn publish(&mut self, frame: WebViewFrame) {
        self.latest = Some(frame);
    }

    fn take(&mut self) -> Option<WebViewFrame> {
        self.latest.take()
    }

    fn is_empty(&self) -> bool {
        self.latest.is_none()
    }
}

#[derive(Default)]
struct ReactorMailbox {
    events: Mutex<Vec<ReactorEvent>>,
    frames: Mutex<HashMap<(WebViewId, WebViewGeneration), PendingFrames>>,
}

impl ReactorMailbox {
    fn publish_recovery(&self, id: WebViewId, generation: WebViewGeneration, frame: PixelFrame) {
        // A newer queued browser frame wins over a recovered older frame.
        let mut frames = self.frames.lock().expect("WPE reactor frames");
        let pending = frames.entry((id, generation)).or_default();
        if pending.is_empty() {
            pending.publish(WebViewFrame::Pixels(frame));
        }
    }

    fn publish_event(&self, event: ReactorEvent) {
        self.events.lock().expect("WPE reactor events").push(event);
    }

    fn drain_events(&self) -> Vec<ReactorEvent> {
        std::mem::take(&mut *self.events.lock().expect("WPE reactor events"))
    }

    fn publish_frame(&self, id: WebViewId, generation: WebViewGeneration, frame: WebViewFrame) {
        self.frames
            .lock()
            .expect("WPE reactor frames")
            .entry((id, generation))
            .or_default()
            .publish(frame);
    }

    fn take_frame(&self, id: WebViewId, generation: WebViewGeneration) -> Option<WebViewFrame> {
        let mut frames = self.frames.lock().expect("WPE reactor frames");
        let pending = frames.get_mut(&(id, generation))?;
        let frame = pending.take();
        if pending.is_empty() {
            frames.remove(&(id, generation));
        }
        frame
    }

    fn has_frame(&self, id: WebViewId, generation: WebViewGeneration) -> bool {
        self.frames
            .lock()
            .expect("WPE reactor frames")
            .get(&(id, generation))
            .is_some_and(|pending| !pending.is_empty())
    }

    fn discard_view(&self, id: WebViewId, generation: WebViewGeneration) {
        self.frames
            .lock()
            .expect("WPE reactor frames")
            .remove(&(id, generation));
    }
}

pub(super) struct WpeReactorHandle {
    sender: ReactorSender,
    mailbox: Arc<ReactorMailbox>,
}

impl WpeReactorHandle {
    pub(super) fn set_dma_buf_import_formats(
        &self,
        formats: neomacs_display_protocol::DmaBufImportFormats,
    ) -> Result<(), String> {
        self.sender.send(WpeCommand::ImportFormats(formats))
    }

    pub(super) fn spawn(config: WebViewSystemConfig, wake: WebViewWake) -> Self {
        let mailbox = Arc::new(ReactorMailbox::default());
        let sender = ProcessWpeReactor::global().open_session(config, Arc::clone(&mailbox), wake);
        Self { sender, mailbox }
    }

    pub(super) fn create(&self, request: PlatformCreateRequest) -> Result<(), String> {
        self.sender.send(WpeCommand::Create(request))
    }

    pub(super) fn update(
        &self,
        id: WebViewId,
        generation: WebViewGeneration,
        update: PlatformUpdate<'_>,
    ) -> Result<(), String> {
        let command = match update {
            PlatformUpdate::ModelSize(size) => WpeCommand::Resize {
                id,
                generation,
                size,
            },
            PlatformUpdate::Navigation(target) => WpeCommand::Navigate {
                id,
                generation,
                target: target.clone(),
            },
            PlatformUpdate::History(action) => WpeCommand::History {
                id,
                generation,
                action,
            },
            PlatformUpdate::StopLoading => WpeCommand::StopLoading { id, generation },
            PlatformUpdate::AdjustZoom(delta) => WpeCommand::AdjustZoom {
                id,
                generation,
                delta,
            },
            PlatformUpdate::Find(action) => WpeCommand::Find {
                id,
                generation,
                action: action.clone(),
            },
            PlatformUpdate::SetCookieStorageFile(path) => WpeCommand::SetCookieStorageFile {
                id,
                generation,
                path: path.to_path_buf(),
            },
            PlatformUpdate::SyntheticKeyPress(key) => WpeCommand::SyntheticKeyPress {
                id,
                generation,
                key,
            },
            PlatformUpdate::EvaluateScript(request) => WpeCommand::EvaluateScript {
                generation,
                request: request.clone(),
            },
            PlatformUpdate::Focus(intent) => WpeCommand::Focus {
                id,
                generation,
                intent,
            },
        };
        self.sender.send(command)
    }

    pub(super) fn set_scale(
        &self,
        id: WebViewId,
        generation: WebViewGeneration,
        scale: neomacs_display_protocol::DeviceScale,
    ) -> Result<(), String> {
        self.sender.send(WpeCommand::SetScale {
            id,
            generation,
            scale,
        })
    }

    pub(super) fn input(
        &self,
        id: WebViewId,
        generation: WebViewGeneration,
        input: WebViewInput,
    ) -> Result<(), String> {
        self.sender.send(WpeCommand::Input {
            id,
            generation,
            input,
        })
    }

    pub(super) fn close(&self, id: WebViewId, generation: WebViewGeneration) -> Result<(), String> {
        self.mailbox.discard_view(id, generation);
        self.sender.send(WpeCommand::Close { id, generation })
    }

    pub(super) fn drain_events(&self) -> Vec<ReactorEvent> {
        self.mailbox.drain_events()
    }

    pub(super) fn take_frame(
        &self,
        id: WebViewId,
        generation: WebViewGeneration,
    ) -> Option<WebViewFrame> {
        self.mailbox.take_frame(id, generation)
    }

    pub(super) fn has_frame(&self, id: WebViewId, generation: WebViewGeneration) -> bool {
        self.mailbox.has_frame(id, generation)
    }
}

impl Drop for WpeReactorHandle {
    fn drop(&mut self) {
        match self.sender.end_session(SESSION_SHUTDOWN_TIMEOUT) {
            ShutdownAck::Completed => {}
            ShutdownAck::TimedOut => {
                tracing::warn!(
                    session = self.sender.session_id.0,
                    timeout_ms = SESSION_SHUTDOWN_TIMEOUT.as_millis(),
                    "timed out waiting for WPE reactor session teardown; continuing shutdown"
                );
            }
            ShutdownAck::ReactorDisconnected => {
                tracing::error!(
                    session = self.sender.session_id.0,
                    "WPE reactor thread disconnected before acknowledging session teardown"
                );
            }
        }
    }
}

type ViewGeneration = (WebViewId, WebViewGeneration);

/// Maximum number of DMA-BUF leases acknowledged to WPE concurrently per live
/// view before backpressure holds `wpe_view_buffer_rendered` on newer leases.
///
/// Bounding active leases per view prevents a stalled GPU consumer from letting
/// WebKit allocate unbounded DMA-BUF buffers without ever releasing a buffer
/// still held by the renderer.
const MAX_OUTSTANDING_LEASES_PER_VIEW: usize = 8;

/// Lifecycle state of one leased DMA-BUF buffer on the reactor thread.
enum LeasedBufferState<R, P> {
    /// `wpe_view_buffer_rendered` has been sent to WPE; awaiting GPU release.
    Rendered(R),
    /// Backpressure active (`>= max_rendered_per_view` already in-flight for
    /// this view): `wpe_view_buffer_rendered` is withheld until an older lease
    /// retires.
    Backpressured(P),
}

impl<R, P> LeasedBufferState<R, P> {
    fn into_rendered(self, acknowledge: impl FnOnce(P) -> R) -> R {
        match self {
            Self::Rendered(buffer) => buffer,
            Self::Backpressured(lease) => acknowledge(lease),
        }
    }

    fn is_backpressured(&self) -> bool {
        matches!(self, Self::Backpressured(_))
    }
}

struct LeasedFrame<R, P> {
    owner: ViewGeneration,
    state: LeasedBufferState<R, P>,
}

/// Bounded per-view DMA-BUF lease table.
///
/// Tracks all leases currently held by the GPU consumer, capping the number of
/// concurrently acknowledged (`Rendered`) leases per `(WebViewId, WebViewGeneration)`.
/// Leases inserted past the cap stay `Backpressured` until older leases retire,
/// then resume acknowledgment in FIFO (`FrameLeaseId`) order.
struct FrameLeaseTable<R, P> {
    leases: HashMap<FrameLeaseId, LeasedFrame<R, P>>,
    max_rendered_per_view: usize,
}

impl<R, P> FrameLeaseTable<R, P> {
    fn new(max_rendered_per_view: usize) -> Self {
        Self {
            leases: HashMap::new(),
            max_rendered_per_view,
        }
    }

    fn rendered_count_for(&self, owner: ViewGeneration) -> usize {
        self.leases
            .values()
            .filter(|frame| frame.owner == owner && !frame.state.is_backpressured())
            .count()
    }

    #[cfg(test)]
    fn backpressured_count_for(&self, owner: ViewGeneration) -> usize {
        self.leases
            .values()
            .filter(|frame| frame.owner == owner && frame.state.is_backpressured())
            .count()
    }

    /// Insert a new lease for `owner`, acknowledging immediately while below
    /// `max_rendered_per_view` or holding it `Backpressured` otherwise.
    /// Returns `true` if acknowledged immediately, `false` if backpressured.
    fn insert(
        &mut self,
        id: FrameLeaseId,
        owner: ViewGeneration,
        pending: P,
        acknowledge: impl FnOnce(P) -> R,
    ) -> bool {
        let (state, acknowledged_now) =
            if self.rendered_count_for(owner) < self.max_rendered_per_view {
                (LeasedBufferState::Rendered(acknowledge(pending)), true)
            } else {
                (LeasedBufferState::Backpressured(pending), false)
            };
        self.leases.insert(id, LeasedFrame { owner, state });
        acknowledged_now
    }

    /// Remove a retiring lease by `id`, returning its owner and resolved
    /// rendered buffer (acknowledging if it was still `Backpressured`).
    fn remove(
        &mut self,
        id: &FrameLeaseId,
        acknowledge: impl FnOnce(P) -> R,
    ) -> Option<(ViewGeneration, R)> {
        let frame = self.leases.remove(id)?;
        Some((frame.owner, frame.state.into_rendered(acknowledge)))
    }

    /// Promote oldest `Backpressured` leases for `owner` to `Rendered` while
    /// active acknowledged leases are below `max_rendered_per_view`.
    fn acknowledge_backpressured(
        &mut self,
        owner: ViewGeneration,
        mut acknowledge: impl FnMut(P) -> R,
    ) {
        while self.rendered_count_for(owner) < self.max_rendered_per_view {
            let Some(next_id) = self
                .leases
                .iter()
                .filter(|(_, frame)| frame.owner == owner && frame.state.is_backpressured())
                .map(|(id, _)| *id)
                .min()
            else {
                break;
            };
            if let Some(frame) = self.leases.remove(&next_id) {
                let rendered = frame.state.into_rendered(&mut acknowledge);
                self.leases.insert(
                    next_id,
                    LeasedFrame {
                        owner,
                        state: LeasedBufferState::Rendered(rendered),
                    },
                );
            }
        }
    }

    fn clear(&mut self) {
        self.leases.clear();
    }
}

enum RecoveryFrame {
    Pixels(PixelFrame),
    Native(RenderedWpeBuffer),
}

impl RecoveryFrame {
    fn pixels(&self) -> Option<PixelFrame> {
        match self {
            Self::Pixels(frame) => Some(frame.clone()),
            Self::Native(buffer) => buffer.copy_pixels(),
        }
    }
}

/// At most one completed frame per live view. Completion may arrive out of
/// order when a queued DMA-BUF is dropped while an older GPU copy is in flight.
#[derive(Default)]
struct RecoveryFrames(HashMap<ViewGeneration, (FrameLeaseId, RecoveryFrame)>);

impl RecoveryFrames {
    fn remember(
        &mut self,
        owner: ViewGeneration,
        sequence: FrameLeaseId,
        frame: RecoveryFrame,
    ) -> bool {
        if self
            .0
            .get(&owner)
            .is_none_or(|(previous, _)| sequence > *previous)
        {
            self.0.insert(owner, (sequence, frame));
            true
        } else {
            false
        }
    }

    fn replay(&self, mailbox: &ReactorMailbox) {
        for (&(id, generation), (_, frame)) in &self.0 {
            if let Some(pixels) = frame.pixels() {
                mailbox.publish_recovery(id, generation, pixels);
            }
        }
    }
}

struct WpeRuntime {
    profile_root: Option<std::path::PathBuf>,
    transport_preference: crate::WebViewFrameTransport,
    frame_transport: WpeFrameTransport,
    // Field drop order enforces strict WPE/GObject teardown order even on an
    // implicit drop: views -> native leases & recovery frames -> network
    // sessions -> display backend -> exclusive profile slot.
    views: HashMap<WebViewId, WpeWebView>,
    frame_leases: FrameLeaseTable<RenderedWpeBuffer, NativeWpeBufferLease>,
    recovery_frames: RecoveryFrames,
    profiles: HashMap<LinuxProfileKey, NetworkSession>,
    next_frame_lease: AtomicU64,
    sender: ReactorSender,
    mailbox: Arc<ReactorMailbox>,
    wake: WebViewWake,
    backend: WpeBackend,
    /// Released after every view, website-data session, and display has
    /// dropped, so the next instance can lease this slot only once our tree is
    /// gone.
    profile_slot: Option<crate::profile_slot::ProfileSlot>,
}

/// Pick the DRM render node the WPE display and WebKit's processes use.
///
/// WebKit's own multi-GPU inference has crashed us (gbm_bo_import failure
/// inside AcceleratedBackingStore), so resolve deterministically:
///
/// 1. `WPE_DRM_RENDER_NODE` or `WPE_DRM_DEVICE` — the overrides WebKit
///    documents for its inference.
/// 2. sysfs enumeration of `/sys/class/drm/renderD*`: prefer a node whose
///    kernel driver is not `nvidia`.  WebKit imports web-process buffers
///    through Mesa's GBM; NVIDIA's proprietary driver does not export buffers
///    Mesa GBM can import, so on hybrid Intel/NVIDIA laptops the NVIDIA node
///    crashes the same way the inference does, while the iGPU node works
///    (verified on a Raptor Lake + RTX 4070 Max-Q machine).
/// 3. Nothing — single-GPU machines and unknown topologies keep WebKit's
///    own inference.
fn scan_drm_render_nodes_in(drm_class_dir: &std::path::Path) -> Option<Vec<(String, String)>> {
    let entries = std::fs::read_dir(drm_class_dir).ok()?;
    let mut nodes: Vec<(String, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("renderD") {
            continue;
        }
        let driver = drm_node_driver(&entry.path());
        nodes.push((name, driver));
    }
    Some(nodes)
}

fn scan_drm_render_nodes() -> Option<Vec<(String, String)>> {
    scan_drm_render_nodes_in(std::path::Path::new("/sys/class/drm"))
}

fn select_wpe_device_with(
    scan_nodes: impl FnOnce() -> Option<Vec<(String, String)>>,
) -> Option<String> {
    if let Some(path) =
        std::env::var_os("WPE_DRM_RENDER_NODE").or_else(|| std::env::var_os("WPE_DRM_DEVICE"))
    {
        return Some(path.to_string_lossy().into_owned());
    }
    let nodes = scan_nodes()?;
    // No driver could be determined at all: let WebKit's inference decide
    // rather than blindly pinning the first node.
    if nodes.iter().all(|(_, driver)| driver.is_empty()) {
        return None;
    }
    pick_render_node(nodes).map(|name| format!("/dev/dri/{name}"))
}

fn select_wpe_device() -> Option<String> {
    select_wpe_device_with(scan_drm_render_nodes)
}

/// Kernel driver name of a DRM render node from sysfs (`<node>/device/driver`
/// symlink basename, e.g. `amdgpu`, `i915`, `xe`, `nvidia`).
fn drm_node_driver(node_sysfs_path: &std::path::Path) -> String {
    std::fs::read_link(node_sysfs_path.join("device/driver"))
        .ok()
        .and_then(|target| {
            target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

/// Choose among `(node_name, kernel_driver)` render nodes.
///
/// Prefer a non-NVIDIA driver only when the machine actually offers one;
/// otherwise keep the first node so a single-GPU machine's selection stays
/// identical to WebKit's own inference order.
fn pick_render_node(mut nodes: Vec<(String, String)>) -> Option<String> {
    nodes.sort();
    let has_alternatives = nodes
        .iter()
        .any(|(_, driver)| !driver.is_empty() && driver != "nvidia");
    nodes
        .into_iter()
        .find(|(_, driver)| {
            if has_alternatives {
                !driver.is_empty() && driver != "nvidia"
            } else {
                true
            }
        })
        .map(|(name, _)| name)
}

/// Select and export the WPE DRM render node into the process environment
/// before any worker threads exist.
///
/// WebKit's web process is spawned as a child process and inherits
/// `WPE_DRM_DEVICE` / `WPE_DRM_RENDER_NODE` from the parent environment.
/// Mutating the environment on the reactor thread races concurrent C
/// `getenv`/`environ` readers on other threads, so this must run once while
/// the process is still single-threaded.
///
/// # Safety
/// The caller must ensure no other threads exist in the current process.
pub(crate) unsafe fn configure_before_threads() {
    // SAFETY: caller guarantees this process is single-threaded.
    unsafe { configure_before_threads_with(scan_drm_render_nodes) };
}

/// # Safety
/// The caller must ensure no other threads exist in the current process.
unsafe fn configure_before_threads_with(
    scan_nodes: impl FnOnce() -> Option<Vec<(String, String)>>,
) {
    if let Some(path) = select_wpe_device_with(scan_nodes) {
        // SAFETY: caller guarantees this process is single-threaded.
        unsafe {
            std::env::set_var("WPE_DRM_DEVICE", &path);
            std::env::set_var("WPE_DRM_RENDER_NODE", &path);
        }
        tracing::info!("neomacs-webview: pre-thread WPE DRM device = {path}");
    }
}

impl WpeRuntime {
    /// The owner record's liveness stamp matters only to another host on a
    /// network filesystem; the platform loop drives it every iteration and the
    /// slot debounces to one write per minute.
    fn refresh_profile_heartbeat(&self) {
        if let Some(slot) = self.profile_slot.as_ref() {
            slot.refresh_heartbeat();
        }
    }

    unsafe fn new(
        context: &ThreadMainContext,
        config: WebViewSystemConfig,
        sender: ReactorSender,
        mailbox: Arc<ReactorMailbox>,
        wake: WebViewWake,
    ) -> Result<Self, String> {
        Self::new_with_device_selector(
            Some(context),
            config,
            sender,
            mailbox,
            wake,
            select_wpe_device,
        )
    }

    unsafe fn new_with_device_selector(
        context: Option<&ThreadMainContext>,
        config: WebViewSystemConfig,
        sender: ReactorSender,
        mailbox: Arc<ReactorMailbox>,
        wake: WebViewWake,
        device_selector: impl FnOnce() -> Option<String>,
    ) -> Result<Self, String> {
        // WebKit's headless backend infers a DRM device when none is given,
        // and on multi-GPU machines it can pick the node whose buffers the
        // importer cannot import (gbm_bo_import failure in
        // AcceleratedBackingStore, then a WebKit crash).  Resolve the device
        // explicitly (read-only: `WPE_DRM_RENDER_NODE` / `WPE_DRM_DEVICE`
        // overrides first, then udev).  Pre-thread callers export those keys
        // via `configure_before_threads` so WebKit's child process inherits
        // the same node without mutating the environment from this thread.
        let selected_device = device_selector();
        let context = context.ok_or_else(|| "WPE GLib main context is unavailable".to_owned())?;
        let backend = match &selected_device {
            Some(path) => {
                tracing::info!("WpeRuntime: WPE DRM device = {path}");
                WpeBackend::new_on_context(context, Some(path))
            }
            None => {
                tracing::warn!(
                    "WpeRuntime: no DRM render node selected; WebKit will infer \
                     one and may crash on multi-GPU machines"
                );
                WpeBackend::new_on_context(context, None)
            }
        }
        .map_err(|error| error.to_string())?;
        // Lease one profile slot for this webview system; WebKit's website
        // data directories live under the slot so two instances never share
        // a persistent store.
        let profile_slot = match config.profile_root.as_deref() {
            Some(root) => Some(
                crate::profile_slot::ProfileSlot::acquire(root, config.profile_slot_policy)
                    .map_err(|error| error.to_string())?,
            ),
            None => None,
        };
        let profile_root = profile_slot
            .as_ref()
            .map(|slot| slot.directory().to_path_buf())
            .or(config.profile_root);
        let frame_transport =
            WpeFrameTransport::resolve(config.frame_transport, config.dma_buf_import_formats);
        Ok(Self {
            profile_root,
            transport_preference: config.frame_transport,
            frame_transport,
            views: HashMap::new(),
            frame_leases: FrameLeaseTable::new(MAX_OUTSTANDING_LEASES_PER_VIEW),
            recovery_frames: RecoveryFrames::default(),
            profiles: HashMap::new(),
            next_frame_lease: AtomicU64::new(1),
            sender,
            mailbox,
            wake,
            backend,
            profile_slot,
        })
    }

    /// Deterministically tear down every session-scoped WPE/GObject resource
    /// and flush ready `RunLoop::mainSingleton()` teardown work (including
    /// `WebPageProxy::close()`'s next-tick `ProcessToClose` closure) while the
    /// process-lifetime `ThreadMainContext` remains alive.
    fn teardown(mut self, main_context: Option<&ThreadMainContext>) {
        self.views.clear();
        self.frame_leases.clear();
        self.recovery_frames.0.clear();
        self.profiles.clear();
        if let Some(ctx) = main_context {
            ctx.drain_pending(MAX_TEARDOWN_DRAIN_ITERATIONS);
        }
        drop(self.backend);
        if let Some(ctx) = main_context {
            ctx.drain_pending(MAX_TEARDOWN_DRAIN_ITERATIONS);
        }
        drop(self.profile_slot);
    }

    fn ensure_session(
        &mut self,
        storage: &crate::StoragePartition,
    ) -> Result<LinuxProfileKey, String> {
        let key = LinuxProfileKey::from(storage);
        if !self.profiles.contains_key(&key) {
            let session = NetworkSession::create(storage, self.profile_root.as_deref())?;
            self.profiles.insert(key, session);
        }
        Ok(key)
    }

    fn navigate(view: &mut WpeWebView, target: &NavigationTarget) -> Result<(), String> {
        match target {
            NavigationTarget::Uri(uri) => view.load_uri(uri),
            NavigationTarget::Html { contents, base_uri } => {
                view.load_html(contents, base_uri.as_deref())
            }
            NavigationTarget::File(path) => {
                let uri = file_navigation_uri(path)?;
                view.load_uri(&uri)
            }
        }
        .map_err(|error| error.to_string())
    }

    fn create(&mut self, request: PlatformCreateRequest) -> Result<(), String> {
        let session_key = self.ensure_session(request.storage())?;
        let session = self
            .profiles
            .get(&session_key)
            .expect("profile was inserted");
        let display = self.backend.platform_display();
        let related_view = match request.relationship() {
            crate::BrowsingRelationship::Independent => None,
            crate::BrowsingRelationship::Related(id) => Some(
                self.views
                    .get(id)
                    .ok_or_else(|| format!("related WebView {id} is not ready"))?,
            ),
        };
        let mut view = WpeWebView::new(WpeViewCreation {
            id: request.id(),
            generation: request.generation(),
            platform_display: display,
            network_session: session,
            related_view,
            size: request.size(),
            policy: request.policy(),
            frame_transport: self.frame_transport.clone(),
            wake: WebViewWake::noop(),
        })
        .map_err(|error| error.to_string())?;
        if let Some(navigation) = request.navigation() {
            Self::navigate(&mut view, navigation)?;
        }
        self.views.insert(request.id(), view);
        Ok(())
    }

    fn with_current_view(
        &mut self,
        id: WebViewId,
        generation: WebViewGeneration,
        operation: impl FnOnce(&mut WpeWebView) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(view) = self.views.get_mut(&id) else {
            return Ok(());
        };
        if view.generation() != generation {
            return Ok(());
        }
        operation(view)
    }

    fn handle_command(&mut self, command: WpeCommand) {
        match command {
            WpeCommand::Create(request) => {
                let id = request.id();
                let generation = request.generation();
                let result = self.create(request);
                self.mailbox.publish_event(ReactorEvent::CreateFinished {
                    id,
                    generation,
                    result,
                });
                self.wake.notify();
            }
            WpeCommand::SetScale {
                id,
                generation,
                scale,
            } => {
                let result = self.with_current_view(id, generation, |view| view.set_scale(scale));
                self.publish_command_failure(id, generation, result);
            }
            WpeCommand::Resize {
                id,
                generation,
                size,
            } => {
                let _ = self.with_current_view(id, generation, |view| {
                    view.resize(size.width(), size.height());
                    Ok(())
                });
            }
            WpeCommand::Navigate {
                id,
                generation,
                target,
            } => {
                let result =
                    self.with_current_view(id, generation, |view| Self::navigate(view, &target));
                self.publish_command_failure(id, generation, result);
            }
            WpeCommand::History {
                id,
                generation,
                action,
            } => {
                let result = self.with_current_view(id, generation, |view| {
                    match action {
                        HistoryAction::Back => view.go_back(),
                        HistoryAction::Forward => view.go_forward(),
                        HistoryAction::Reload => view.reload(),
                        HistoryAction::GoToRelative(rel_pos) => {
                            view.go_to_history_relative(rel_pos)
                        }
                    }
                    .map_err(|error| error.to_string())
                });
                self.publish_command_failure(id, generation, result);
            }
            WpeCommand::StopLoading { id, generation } => {
                let result = self.with_current_view(id, generation, |view| {
                    view.stop_loading().map_err(|error| error.to_string())
                });
                self.publish_command_failure(id, generation, result);
            }
            WpeCommand::AdjustZoom {
                id,
                generation,
                delta,
            } => {
                let result = self.with_current_view(id, generation, |view| {
                    view.adjust_zoom(delta).map_err(|error| error.to_string())
                });
                self.publish_command_failure(id, generation, result);
            }
            WpeCommand::Find {
                id,
                generation,
                action,
            } => {
                let result = self.with_current_view(id, generation, |view| {
                    view.find(&action).map_err(|error| error.to_string())
                });
                self.publish_command_failure(id, generation, result);
            }
            WpeCommand::SetCookieStorageFile {
                id,
                generation,
                path,
            } => {
                let result = self.with_current_view(id, generation, |view| {
                    view.set_cookie_storage_file(&path)
                        .map_err(|error| error.to_string())
                });
                self.publish_command_failure(id, generation, result);
            }
            WpeCommand::SyntheticKeyPress {
                id,
                generation,
                key,
            } => {
                let _ = self.with_current_view(id, generation, |view| {
                    view.send_synthetic_key_press(key);
                    Ok(())
                });
            }
            WpeCommand::EvaluateScript {
                generation,
                request,
            } => {
                let id = request.view;
                let request_id = request.request;
                let result = self.with_current_view(id, generation, |view| {
                    view.execute_javascript(&request)
                        .map_err(|error| error.to_string())
                });
                if let Err(error) = result {
                    self.mailbox
                        .publish_event(ReactorEvent::View(WebViewEvent::ScriptFinished {
                            view: id,
                            generation,
                            request: request_id,
                            result: Err(ScriptError::Rejected(error)),
                        }));
                    self.wake.notify();
                }
            }
            WpeCommand::Focus {
                id,
                generation,
                intent,
            } => {
                let mut changed = false;
                let _ = self.with_current_view(id, generation, |view| {
                    changed = view.set_focus(intent);
                    Ok(())
                });
                if changed {
                    self.mailbox
                        .publish_event(ReactorEvent::View(WebViewEvent::FocusChanged {
                            id,
                            generation,
                            focused: intent == FocusIntent::Focus,
                        }));
                    self.wake.notify();
                }
            }
            WpeCommand::Input {
                id,
                generation,
                input,
            } => {
                let _ = self.with_current_view(id, generation, |view| {
                    view.send_input(input);
                    Ok(())
                });
            }
            WpeCommand::Close { id, generation } => {
                if self
                    .views
                    .get(&id)
                    .is_some_and(|view| view.generation() == generation)
                {
                    self.views.remove(&id);
                    self.mailbox.discard_view(id, generation);
                    self.recovery_frames.0.remove(&(id, generation));
                }
            }
            WpeCommand::ImportFormats(formats) => {
                self.frame_transport =
                    WpeFrameTransport::resolve(self.transport_preference, formats);
                for view in self.views.values_mut() {
                    view.set_frame_transport(self.frame_transport.clone());
                }
                // The replacement renderer has an empty texture cache. Replay
                // idle pages without navigation or waiting for new DOM damage.
                // Its own capability check protects already-queued DMA-BUFs.
                self.recovery_frames.replay(&self.mailbox);
                self.wake.notify();
            }
            WpeCommand::ReleaseFrame(id) => {
                if let Some((owner, buffer)) = self
                    .frame_leases
                    .remove(&id, NativeWpeBufferLease::into_rendered)
                    && self
                        .views
                        .get(&owner.0)
                        .is_some_and(|view| view.generation() == owner.1)
                {
                    self.recovery_frames
                        .remember(owner, id, RecoveryFrame::Native(buffer));
                    self.frame_leases
                        .acknowledge_backpressured(owner, NativeWpeBufferLease::into_rendered);
                }
            }
            WpeCommand::RequestPixels(id) => {
                if let Some((owner, buffer)) = self
                    .frame_leases
                    .remove(&id, NativeWpeBufferLease::into_rendered)
                    && let Some(view) = self.views.get_mut(&owner.0)
                    && view.generation() == owner.1
                {
                    view.set_frame_transport(WpeFrameTransport::SoftwarePixels);
                    let pixels = buffer.copy_pixels();
                    if self
                        .recovery_frames
                        .remember(owner, id, RecoveryFrame::Native(buffer))
                        && let Some(pixels) = pixels
                    {
                        self.mailbox.publish_recovery(owner.0, owner.1, pixels);
                        self.wake.notify();
                    }
                    self.frame_leases
                        .acknowledge_backpressured(owner, NativeWpeBufferLease::into_rendered);
                }
            }
        }
    }

    fn publish_command_failure(
        &self,
        id: WebViewId,
        generation: WebViewGeneration,
        result: Result<(), String>,
    ) {
        if let Err(error) = result {
            self.mailbox
                .publish_event(ReactorEvent::View(WebViewEvent::Failed {
                    id,
                    generation,
                    error,
                }));
            self.wake.notify();
        }
    }

    fn service_views(&mut self) {
        let ids: Vec<_> = self.views.keys().copied().collect();
        let mut published = false;
        for id in ids {
            let Some(view) = self.views.get_mut(&id) else {
                continue;
            };
            let generation = view.generation();
            let old_title = view.title.clone();
            let old_uri = view.url.clone();
            let old_progress = view.progress;
            let old_state = view.state;
            let old_history = view.history.clone();
            view.update();

            if view.title != old_title
                && let Some(title) = view.title.clone()
            {
                self.mailbox
                    .publish_event(ReactorEvent::View(WebViewEvent::TitleChanged {
                        id,
                        generation,
                        title,
                    }));
                published = true;
            }
            if view.url != old_uri {
                self.mailbox
                    .publish_event(ReactorEvent::View(WebViewEvent::UriChanged {
                        id,
                        generation,
                        uri: view.url.clone(),
                    }));
                published = true;
            }
            if (view.progress - old_progress).abs() > f64::EPSILON {
                self.mailbox
                    .publish_event(ReactorEvent::View(WebViewEvent::LoadProgressChanged {
                        id,
                        generation,
                        progress: view.progress,
                    }));
                published = true;
            }
            if view.history != old_history {
                self.mailbox
                    .publish_event(ReactorEvent::View(WebViewEvent::HistoryChanged {
                        id,
                        generation,
                        history: view.history.clone(),
                    }));
                published = true;
            }
            if old_state == WpeViewState::Loading && view.state == WpeViewState::Ready {
                self.mailbox
                    .publish_event(ReactorEvent::View(WebViewEvent::LoadFinished {
                        id,
                        generation,
                        navigation: None,
                    }));
                published = true;
            }
            for event in view.take_events() {
                self.mailbox.publish_event(ReactorEvent::View(event));
                published = true;
            }

            view.retire_dropped_frames();

            let frame = view.take_latest_frame();

            if let Some(frame) = frame {
                let frame = match frame {
                    CapturedFrame::DmaBuf(frame) => self.export_dmabuf((id, generation), frame),
                    CapturedFrame::Pixels(frame) => {
                        let pixels = PixelFrame::new(frame.pixels, frame.width, frame.height);
                        let sequence =
                            FrameLeaseId(self.next_frame_lease.fetch_add(1, Ordering::Relaxed));
                        self.recovery_frames.remember(
                            (id, generation),
                            sequence,
                            RecoveryFrame::Pixels(pixels.clone()),
                        );
                        WebViewFrame::Pixels(pixels)
                    }
                };
                self.mailbox.publish_frame(id, generation, frame);
                published = true;
            }
        }
        if published {
            self.wake.notify();
        }
    }

    /// Exports a DMA-BUF frame to the renderer while bounding acknowledged
    /// in-flight leases per view via [`MAX_OUTSTANDING_LEASES_PER_VIEW`].
    ///
    /// While fewer than [`MAX_OUTSTANDING_LEASES_PER_VIEW`] leases are active
    /// for `owner`, render completion is acknowledged to WPE immediately;
    /// beyond that cap, `wpe_view_buffer_rendered` is withheld until older
    /// leases retire so a stalled consumer cannot accumulate unbounded GPU
    /// buffers.
    fn export_dmabuf(&mut self, owner: ViewGeneration, frame: DmaBufData) -> WebViewFrame {
        let lease = FrameLeaseId(self.next_frame_lease.fetch_add(1, Ordering::Relaxed));
        if !self.frame_leases.insert(
            lease,
            owner,
            frame.lease,
            NativeWpeBufferLease::into_rendered,
        ) {
            tracing::debug!(
                view_id = owner.0.get(),
                cap = MAX_OUTSTANDING_LEASES_PER_VIEW,
                "applying DMA-BUF lease backpressure until consumer releases older frames"
            );
        }
        let planes = frame
            .planes
            .into_iter()
            .map(|plane| {
                DmaBufPlane::new(std::fs::File::from(plane.fd), plane.stride, plane.offset)
            })
            .collect();
        let rendering_fence = frame.rendering_fence.map(std::fs::File::from);
        WebViewFrame::DmaBuf(DmaBufFrame::new(
            planes,
            rendering_fence,
            frame.fourcc,
            frame.modifier,
            frame.width,
            frame.height,
            DmaBufFrameLease::new(RemoteWpeBufferLease {
                id: lease,
                reactor: self.sender.clone(),
            }),
        ))
    }
}

/// Process-lifetime GLib context state on the `"neomacs-wpe-reactor"` thread.
///
/// Stays [`Uninitialized`](Self::Uninitialized) until `libWPEWebKit-2.0.so.1`
/// loads successfully, so WPE-disabled/WPE-absent hosts never touch GLib. Once
/// [`Active`](Self::Active), the context lives for the remainder of the process
/// so WebKit's `RunLoop::mainSingleton()` never tears down.
enum ReactorContextState {
    Uninitialized,
    Active(ThreadMainContext),
}

impl ReactorContextState {
    fn as_active(&self) -> Option<&ThreadMainContext> {
        match self {
            Self::Uninitialized => None,
            Self::Active(ctx) => Some(ctx),
        }
    }

    fn ensure_active(&mut self, signal: &ReactorSignal) -> Result<&ThreadMainContext, String> {
        if matches!(self, Self::Uninitialized) {
            let api = sys::api().map_err(|err| err.to_string())?;
            // SAFETY: this thread is the sole owner of the process-lifetime
            // WebKit GLib context.
            let ctx = unsafe { ThreadMainContext::new(api) }.map_err(|err| err.to_string())?;
            signal.install_context(ctx.as_ptr());
            *self = Self::Active(ctx);
        }
        match self {
            Self::Active(ctx) => Ok(ctx),
            Self::Uninitialized => unreachable!(),
        }
    }
}

enum SessionEntry {
    Active(Box<WpeRuntime>),
    Failed {
        error: String,
        mailbox: Arc<ReactorMailbox>,
        wake: WebViewWake,
    },
}

/// Panic-safety guard ensuring `ReactorSignal` drops its raw `GMainContext`
/// pointer before `ReactorContextState` could ever unwind and unref it.
struct ReactorSignalClearGuard<'a>(&'a ReactorSignal);

impl Drop for ReactorSignalClearGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_context();
    }
}

fn handle_reactor_message(
    message: ReactorMessage,
    context: &mut ReactorContextState,
    sessions: &mut HashMap<SessionId, SessionEntry>,
    commands: &mpsc::Sender<ReactorMessage>,
    signal: &Arc<ReactorSignal>,
) {
    match message {
        ReactorMessage::BeginSession {
            id,
            config,
            mailbox,
            wake,
        } => {
            let sender = ReactorSender {
                session_id: id,
                commands: commands.clone(),
                signal: Arc::clone(signal),
            };
            let entry = match context.ensure_active(signal) {
                Ok(main_context) => {
                    // SAFETY: this thread owns `main_context` and every WPE
                    // object created within this session.
                    match unsafe {
                        WpeRuntime::new(main_context, config, sender, mailbox.clone(), wake.clone())
                    } {
                        Ok(runtime) => SessionEntry::Active(Box::new(runtime)),
                        Err(error) => SessionEntry::Failed {
                            error,
                            mailbox,
                            wake,
                        },
                    }
                }
                Err(error) => SessionEntry::Failed {
                    error,
                    mailbox,
                    wake,
                },
            };
            sessions.insert(id, entry);
        }
        ReactorMessage::Command { id, command } => match sessions.get_mut(&id) {
            Some(SessionEntry::Active(runtime)) => runtime.handle_command(command),
            Some(SessionEntry::Failed {
                error,
                mailbox,
                wake,
            }) => {
                if let WpeCommand::Create(request) = command {
                    mailbox.publish_event(ReactorEvent::CreateFinished {
                        id: request.id(),
                        generation: request.generation(),
                        result: Err(error.clone()),
                    });
                    wake.notify();
                }
            }
            None => {}
        },
        ReactorMessage::EndSession { id, ack } => {
            if let Some(SessionEntry::Active(runtime)) = sessions.remove(&id) {
                runtime.teardown(context.as_active());
            }
            let _ = ack.send(());
        }
    }
}

fn run_process_reactor(
    receiver: mpsc::Receiver<ReactorMessage>,
    commands: mpsc::Sender<ReactorMessage>,
    signal: Arc<ReactorSignal>,
) {
    // Declare `context` before `clear_guard` and `sessions` so even on an
    // unexpected panic unwind Rust drops `sessions` first, clears `signal`'s
    // raw pointer second, and only then unrefs `ThreadMainContext`.
    let mut context = ReactorContextState::Uninitialized;
    let _clear_guard = ReactorSignalClearGuard(&signal);
    let mut sessions: HashMap<SessionId, SessionEntry> = HashMap::new();

    loop {
        let has_active_session = sessions
            .values()
            .any(|entry| matches!(entry, SessionEntry::Active(_)));
        if !has_active_session {
            // Park in pure Rust `mpsc::Receiver::recv()` whenever no session
            // is active:
            // - Avoids running WebKit/GLib/EGL callbacks concurrently with
            //   process `exit()` / `_dl_fini` destructors after teardown.
            // - Keeps the thread and its `ThreadMainContext` alive so WebKit's
            //   `RunLoop::threadWillExit()` never executes.
            let Ok(message) = receiver.recv() else {
                return;
            };
            handle_reactor_message(message, &mut context, &mut sessions, &commands, &signal);
            continue;
        }

        while let Ok(message) = receiver.try_recv() {
            handle_reactor_message(message, &mut context, &mut sessions, &commands, &signal);
        }
        let has_active_session = sessions
            .values()
            .any(|entry| matches!(entry, SessionEntry::Active(_)));
        if !has_active_session {
            continue;
        }
        for entry in sessions.values_mut() {
            if let SessionEntry::Active(runtime) = entry {
                runtime.service_views();
                runtime.refresh_profile_heartbeat();
            }
        }
        if let ReactorContextState::Active(main_context) = &context {
            main_context.iterate_blocking();
        }
    }
}

#[cfg(test)]
#[path = "reactor/tests/reactor_test.rs"]
mod tests;
