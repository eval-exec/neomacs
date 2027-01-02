use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

use neomacs_display_protocol::frame_time::EventTime;

use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position, Size};

use crate::clipboard::ClipboardService;
pub use crate::thread_comm::MonitorInfo;
use crate::thread_comm::{FrameShaderAvailability, RenderComms};
pub(super) use neomacs_display_protocol::PointerAppearancePhase;
use neomacs_display_protocol::{
    EffectsConfig, FrameGlyphBuffer, FrameRect, ImageCacheUsage, ImageId, ImageLoadAttempt,
    ImageLoadToken, InteractionId, PointerAppearanceId, PointerAppearanceSelection, PresentationId,
    PresentedResizeAxis, TransitionPolicy, VisualConfig,
};
use neomacs_renderer_wgpu::{
    ImageAdmissionTicket, ImageReconciliationEvent, ImageUsageReconciliation, RowRange,
    WgpuRenderer,
};
use neovm_core::emacs_core::image_catalog::ResolvedImageMetadata;

use super::cursor::CursorState;
use super::frame_windows::{
    FrameLifecycle, GuiFrameRenderState, GuiFrameWindowManager, GuiFrameWindowState,
};
use super::render_quality::{RenderBackendProfile, RenderQualityPolicy};
pub(super) use super::toolbar::ToolbarResources;

/// Decoded image facts shared from the render thread to the evaluator.
///
/// Only [`Self::Ready`] and [`Self::Failed`] are *terminal*: they are the
/// answers to "what happened to this load", and reading one consumes nothing
/// because the renderer publishes each at most once. [`Self::Band`] is
/// intermediate — rows of an image whose decode is still running, each
/// superseding the last — so a reader asking for the terminal state keeps
/// waiting past any number of bands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageDecodeTerminal {
    /// One band of a decode still running: rows that exist, in source-row
    /// coordinates.
    Band(RowRange),
    Ready(ResolvedImageMetadata),
    /// The decode ended without pixels.  Carries GNU's diagnostic together with
    /// any partial loader metadata captured before failure (such as multi-page
    /// TIFF `(count N)`).
    Failed(neomacs_display_protocol::image_diagnostic::ImageDecodeFailure),
}

impl ImageDecodeTerminal {
    /// Whether this publication ends a load, as opposed to advancing one.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        match self {
            Self::Band(_) => false,
            Self::Ready(_) | Self::Failed(_) => true,
        }
    }

    /// The terminal state of a load, if the terminal one is what is published.
    fn terminal(self) -> Option<Self> {
        self.is_terminal().then_some(self)
    }
}

/// Result of a redisplay-safe, non-blocking terminal-state observation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageTerminalProbe {
    Busy,
    Available(Option<ImageDecodeTerminal>),
}

/// Exclusive renderer publication capability for terminal image results.
///
/// The contained map is deliberately private. Holding this value models the
/// only contention redisplay's [`ImageTerminalProbe::Busy`] path must tolerate;
/// dropping it wakes bounded synchronous waiters once for the whole batch.
pub struct ImageTerminalPublication<'a> {
    terminals: MutexGuard<'a, HashMap<ImageLoadToken, ImageDecodeTerminal>>,
    terminal_changed: &'a Condvar,
}

impl ImageTerminalPublication<'_> {
    pub fn publish(&mut self, load: ImageLoadToken, terminal: ImageDecodeTerminal) {
        self.terminals.insert(load, terminal);
    }

    /// Publish one band of a decode that is still running.
    ///
    /// A band replaces the load's previous band and is in turn replaced by the
    /// terminal state, so a reader that never looks at bands costs one shared
    /// buffer per in-flight load and nothing else.
    pub fn publish_band(&mut self, load: ImageLoadToken, rows: RowRange) {
        self.publish(load, ImageDecodeTerminal::Band(rows));
    }

    pub fn remove(&mut self, load: ImageLoadToken) {
        self.terminals.remove(&load);
    }

    pub fn clear_image(&mut self, image: ImageId) {
        self.terminals.retain(|load, _| load.image() != image);
    }
}

impl Drop for ImageTerminalPublication<'_> {
    fn drop(&mut self) {
        self.terminal_changed.notify_all();
    }
}

/// One CPU-decoded Emacs image whose exact GNU cache byte contribution has
/// been observed synchronously by the evaluator before the renderer publishes
/// GPU residency covering the same load attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingGpuUploadBytes {
    load: ImageLoadToken,
    admission: ImageAdmissionTicket,
    emacs_bytes: u64,
}

/// Coherent cross-thread accounting for Emacs's `(image-cache-size)`.
///
/// The renderer publishes GPU-resident texture and decoded animation-sequence
/// bytes (`published_usage`), while synchronous Lisp metadata queries
/// (`image-size`, `image-mask-p`, `image-metadata`) may observe CPU-decoded
/// pixels before the renderer wakes up to upload them — or while GPU startup
/// and pipeline compilation are still running.
///
/// Holding `published_usage`, `pending_gpu_upload`, `band_allocated`,
/// `settled_attempts`, and `cleared_through` under one lock makes the
/// CPU-decoded -> GPU-resident handoff atomic:
/// - No zero dip between CPU decode completion and GPU upload (including
///   clipping-masked banded decodes).
/// - No double counting regardless of whether the evaluator or the renderer
///   reaches this state first.
/// - No pre-clear bytes surviving a whole-cache clear, while post-clear
///   decodes (`admission > cleared_through`) remain accounted.
#[derive(Default)]
struct ImageCacheAccounting {
    published_usage: ImageCacheUsage,
    pending_gpu_upload: HashMap<ImageId, PendingGpuUploadBytes>,
    band_allocated: HashMap<ImageId, (ImageLoadAttempt, u64)>,
    settled_attempts: HashMap<ImageId, ImageLoadAttempt>,
    cleared_through: ImageAdmissionTicket,
}

impl ImageCacheAccounting {
    fn total_bytes(&self) -> u64 {
        let pending_bytes = self
            .pending_gpu_upload
            .iter()
            .fold(0u64, |acc, (image, entry)| {
                let already_banded = self
                    .band_allocated
                    .get(image)
                    .filter(|(attempt, _)| *attempt == entry.load.attempt())
                    .map_or(0, |(_, rgba_bytes)| *rgba_bytes);
                acc.saturating_add(entry.emacs_bytes.saturating_sub(already_banded))
            });
        self.published_usage
            .total_bytes()
            .saturating_add(pending_bytes)
    }

    fn record_decoded_pending_upload(
        &mut self,
        load: ImageLoadToken,
        admission: ImageAdmissionTicket,
        emacs_bytes: u64,
    ) -> bool {
        if admission <= self.cleared_through {
            return false;
        }
        if self
            .settled_attempts
            .get(&load.image())
            .is_some_and(|settled| load.attempt() <= *settled)
        {
            return false;
        }
        if self
            .pending_gpu_upload
            .get(&load.image())
            .is_some_and(|existing| load.attempt() <= existing.load.attempt())
        {
            return false;
        }
        self.pending_gpu_upload.insert(
            load.image(),
            PendingGpuUploadBytes {
                load,
                admission,
                emacs_bytes,
            },
        );
        true
    }

    fn retire_pending_upload(&mut self, image: ImageId) -> bool {
        let removed_pending = self.pending_gpu_upload.remove(&image).is_some();
        let removed_band = self.band_allocated.remove(&image).is_some();
        removed_pending || removed_band
    }

    fn clear_pending_uploads_through(&mut self, through: ImageAdmissionTicket) -> bool {
        self.cleared_through = self.cleared_through.max(through);
        let before = self.pending_gpu_upload.len();
        let cutoff = self.cleared_through;
        self.pending_gpu_upload
            .retain(|_, pending| pending.admission > cutoff);
        self.pending_gpu_upload.len() != before
    }

    fn publish_reconciled(
        &mut self,
        usage: ImageCacheUsage,
        reconciliation: &ImageUsageReconciliation,
    ) {
        self.published_usage = usage;
        if let Some(through) = reconciliation.cleared_through() {
            self.cleared_through = self.cleared_through.max(through);
            let cutoff = self.cleared_through;
            self.pending_gpu_upload
                .retain(|_, pending| pending.admission > cutoff);
            // Any load admitted before `cutoff` is already rejected by
            // `admission <= self.cleared_through`, so clearing both maps keeps
            // accounting bounded across long sessions while replaying any
            // post-clear events in this batch below.
            self.band_allocated.clear();
            self.settled_attempts.clear();
        }
        for &event in reconciliation.events() {
            match event {
                ImageReconciliationEvent::BandAllocated { load, rgba_bytes } => {
                    if self
                        .settled_attempts
                        .get(&load.image())
                        .is_some_and(|settled| load.attempt() <= *settled)
                    {
                        continue;
                    }
                    self.band_allocated
                        .entry(load.image())
                        .and_modify(|existing| {
                            if load.attempt() >= existing.0 {
                                *existing = (load.attempt(), rgba_bytes);
                            }
                        })
                        .or_insert((load.attempt(), rgba_bytes));
                }
                ImageReconciliationEvent::Terminal(load) => {
                    self.settled_attempts
                        .entry(load.image())
                        .and_modify(|existing| {
                            if load.attempt() > *existing {
                                *existing = load.attempt();
                            }
                        })
                        .or_insert(load.attempt());
                    if self
                        .band_allocated
                        .get(&load.image())
                        .is_some_and(|(attempt, _)| *attempt <= load.attempt())
                    {
                        self.band_allocated.remove(&load.image());
                    }
                    if self
                        .pending_gpu_upload
                        .get(&load.image())
                        .is_some_and(|pending| pending.load.attempt() <= load.attempt())
                    {
                        self.pending_gpu_upload.remove(&load.image());
                    }
                }
                ImageReconciliationEvent::RetiredUnadmitted(image) => {
                    self.pending_gpu_upload.remove(&image);
                    self.band_allocated.remove(&image);
                }
            }
        }
    }
}

/// Cross-thread image facts published by the renderer and read by Elisp.
///
/// Terminal decode results need a condition variable for bounded synchronous
/// measurement. Cache usage is an independent snapshot: an ordinary
/// `image-cache-size` does not wait for a decode or the render thread, but a
/// read after an invalidation waits for the render thread to execute the
/// ordered invalidation and publish the post-invalidation total (GNU frees
/// the cache synchronously on the caller's thread).
pub struct ImageRenderState {
    terminals: Mutex<HashMap<ImageLoadToken, ImageDecodeTerminal>>,
    terminal_changed: Condvar,
    accounting: Mutex<ImageCacheAccounting>,
    cache_bytes: AtomicU64,
    /// Lifecycle of the renderer that owns the image cache. A synchronous
    /// cache read must know whether there is a renderer that can retain
    /// images at all (before the GPU exists it cannot, and waiting for a
    /// publish would deadlock early init against first-frame readiness) and
    /// whether it has exited (a queued acknowledgement can never arrive).
    renderer_phase: std::sync::atomic::AtomicU8,
    renderer_phase_lock: Mutex<()>,
    renderer_phase_changed: Condvar,
    /// Out-of-band shutdown signal that never competes for bounded command
    /// queue capacity.
    shutdown_requested: std::sync::atomic::AtomicBool,
}

/// Lifecycle of the renderer that owns the image cache.
///
/// Monotonic state machine:
/// `NotStarted -> PrimaryWindowMapped -> Ready -> Exited`.
///
/// Waiters inspect this to decide whether an image read can block on the
/// renderer (before `Ready`, a synchronous cache-size publish would deadlock
/// early init against first-frame readiness), whether the primary window
/// exists (`PrimaryWindowMapped`), and whether the renderer has exited
/// (`Exited`, so no further acknowledgement can arrive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RendererPhase {
    /// No primary window is mapped and no GPU is installed yet.
    NotStarted = 0,
    /// The primary native window exists (`create_window` returned), while GPU
    /// startup is still finishing. X11, Cocoa and Windows have mapped it by
    /// then. A Wayland compositor may still owe the first configure, and the
    /// GPU startup does not wait for that.
    PrimaryWindowMapped = 1,
    /// The renderer can process image commands and publish cache usage.
    Ready = 2,
    /// The renderer exited (or is exiting); no further acknowledgement will
    /// come.
    Exited = 3,
}

impl RendererPhase {
    fn from_byte(byte: u8) -> Self {
        match byte {
            byte if byte == Self::NotStarted as u8 => Self::NotStarted,
            byte if byte == Self::PrimaryWindowMapped as u8 => Self::PrimaryWindowMapped,
            byte if byte == Self::Ready as u8 => Self::Ready,
            byte if byte == Self::Exited as u8 => Self::Exited,
            other => {
                debug_assert!(false, "unknown renderer phase byte {other}");
                // Treat an unknown phase as final: a waiter must not hang on
                // a state this build does not understand.
                Self::Exited
            }
        }
    }

    /// True once the primary window exists (or the renderer has already reached
    /// `Ready` / `Exited`).
    #[must_use]
    pub const fn is_mapped_or_past(self) -> bool {
        matches!(self, Self::PrimaryWindowMapped | Self::Ready | Self::Exited)
    }

    /// True once the renderer has finished startup (`Ready`) or terminated
    /// (`Exited`).
    #[must_use]
    pub const fn is_ready_or_exited(self) -> bool {
        matches!(self, Self::Ready | Self::Exited)
    }
}

impl Default for ImageRenderState {
    fn default() -> Self {
        Self {
            terminals: Mutex::new(HashMap::new()),
            terminal_changed: Condvar::new(),
            accounting: Mutex::new(ImageCacheAccounting::default()),
            cache_bytes: AtomicU64::new(0),
            renderer_phase: std::sync::atomic::AtomicU8::new(RendererPhase::NotStarted as u8),
            renderer_phase_lock: Mutex::new(()),
            renderer_phase_changed: Condvar::new(),
            shutdown_requested: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl ImageRenderState {
    fn lock_terminals(&self) -> MutexGuard<'_, HashMap<ImageLoadToken, ImageDecodeTerminal>> {
        self.terminals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The terminal state of `load`, if it has one.
    ///
    /// A load whose decode is still running has bands published but no terminal
    /// state, and reports `None` here — a band is not an answer to "how did
    /// this load end".
    pub fn terminal(&self, load: ImageLoadToken) -> Option<ImageDecodeTerminal> {
        self.lock_terminals()
            .get(&load)
            .cloned()
            .and_then(ImageDecodeTerminal::terminal)
    }

    pub fn begin_terminal_publication(&self) -> ImageTerminalPublication<'_> {
        ImageTerminalPublication {
            terminals: self.lock_terminals(),
            terminal_changed: &self.terminal_changed,
        }
    }

    pub fn try_terminal(&self, load: ImageLoadToken) -> ImageTerminalProbe {
        match self.terminals.try_lock() {
            Ok(terminals) => ImageTerminalProbe::Available(
                terminals
                    .get(&load)
                    .cloned()
                    .and_then(ImageDecodeTerminal::terminal),
            ),
            Err(std::sync::TryLockError::WouldBlock) => ImageTerminalProbe::Busy,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => ImageTerminalProbe::Available(
                poisoned
                    .into_inner()
                    .get(&load)
                    .cloned()
                    .and_then(ImageDecodeTerminal::terminal),
            ),
        }
    }

    pub fn publish_terminal(&self, load: ImageLoadToken, terminal: ImageDecodeTerminal) {
        self.begin_terminal_publication().publish(load, terminal);
    }

    /// Publish one band of a load whose decode is still running.
    pub fn publish_band(&self, load: ImageLoadToken, rows: RowRange) {
        self.begin_terminal_publication().publish_band(load, rows);
    }

    /// The newest band published for `load`, if one is.
    ///
    /// Only the newest: a band supersedes the one before it, so what is
    /// observable is how far the decode has come, not its history. The
    /// terminal state supersedes the bands in turn, so a load that has ended
    /// reports `None` here even though it published bands on the way.
    pub fn band(&self, load: ImageLoadToken) -> Option<RowRange> {
        match self.lock_terminals().get(&load) {
            Some(ImageDecodeTerminal::Band(rows)) => Some(*rows),
            Some(ImageDecodeTerminal::Ready(_) | ImageDecodeTerminal::Failed(_)) | None => None,
        }
    }

    pub fn remove_terminal(&self, load: ImageLoadToken) {
        self.begin_terminal_publication().remove(load);
    }

    /// Retire only strictly older terminals when admitting a native load.
    /// Duplicate or stale commands may be ignored by the renderer, so they
    /// cannot erase an equal or newer result that will not be published again.
    pub fn begin_image_load(&self, load: ImageLoadToken) {
        let mut publication = self.begin_terminal_publication();
        publication.terminals.retain(|published, _| {
            published.image() != load.image() || published.attempt() >= load.attempt()
        });
    }

    pub fn clear_image_terminals(&self, image: ImageId) {
        self.begin_terminal_publication().clear_image(image);
    }

    pub fn wait_for_terminal(
        &self,
        load: ImageLoadToken,
        timeout: std::time::Duration,
    ) -> Option<ImageDecodeTerminal> {
        let deadline = std::time::Instant::now() + timeout;
        let mut terminals = self.lock_terminals();
        loop {
            // Bands are skipped, not returned: this waits for the load to end,
            // and a decode that is emitting bands has not ended.
            if let Some(terminal) = terminals
                .get(&load)
                .cloned()
                .and_then(ImageDecodeTerminal::terminal)
            {
                return Some(terminal);
            }
            let remaining = deadline.checked_duration_since(std::time::Instant::now())?;
            match self.terminal_changed.wait_timeout(terminals, remaining) {
                Ok((guard, result)) => {
                    terminals = guard;
                    if result.timed_out() {
                        return terminals
                            .get(&load)
                            .cloned()
                            .and_then(ImageDecodeTerminal::terminal);
                    }
                }
                Err(poisoned) => {
                    let (guard, _) = poisoned.into_inner();
                    terminals = guard;
                }
            }
        }
    }

    fn lock_accounting(&self) -> MutexGuard<'_, ImageCacheAccounting> {
        self.accounting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn publish_cache_usage(&self, usage: ImageCacheUsage) {
        let mut accounting = self.lock_accounting();
        accounting.published_usage = usage;
        self.cache_bytes
            .store(accounting.total_bytes(), Ordering::Release);
    }

    /// Clear renderer-owned GPU/band usage when no renderer is installed
    /// (startup or GPU device loss), preserving any evaluator-pending decodes.
    pub fn clear_renderer_cache_usage(&self) {
        let mut accounting = self.lock_accounting();
        accounting.published_usage = ImageCacheUsage::default();
        accounting.band_allocated.clear();
        self.cache_bytes
            .store(accounting.total_bytes(), Ordering::Release);
    }

    /// Atomically publish renderer-owned GPU/sequence cache usage and reconcile
    /// any pending CPU-decoded Emacs images settled, retired, or cleared by the
    /// renderer since the previous publish.
    pub fn publish_cache_usage_reconciled(
        &self,
        usage: ImageCacheUsage,
        reconciliation: &ImageUsageReconciliation,
    ) {
        let mut accounting = self.lock_accounting();
        accounting.publish_reconciled(usage, reconciliation);
        self.cache_bytes
            .store(accounting.total_bytes(), Ordering::Release);
    }

    /// Account for a synchronously CPU-decoded Emacs image until the renderer
    /// publishes GPU residency (or failure/retirement/clear) covering `load`.
    pub fn record_decoded_pending_upload(
        &self,
        load: ImageLoadToken,
        admission: ImageAdmissionTicket,
        emacs_bytes: u64,
    ) {
        let mut accounting = self.lock_accounting();
        if accounting.record_decoded_pending_upload(load, admission, emacs_bytes) {
            self.cache_bytes
                .store(accounting.total_bytes(), Ordering::Release);
        }
    }

    /// Drop any pending CPU-decoded accounting for `image` when it is flushed,
    /// retired, or re-queued on device loss.
    pub fn retire_pending_upload(&self, image: ImageId) {
        let mut accounting = self.lock_accounting();
        if accounting.retire_pending_upload(image) {
            self.cache_bytes
                .store(accounting.total_bytes(), Ordering::Release);
        }
    }

    /// Drop all pending CPU-decoded accounting admitted at or before `through`
    /// for a whole-cache clear, while keeping decodes admitted strictly after
    /// `through`.
    pub fn clear_pending_uploads_through(&self, through: ImageAdmissionTicket) {
        let mut accounting = self.lock_accounting();
        if accounting.clear_pending_uploads_through(through) {
            self.cache_bytes
                .store(accounting.total_bytes(), Ordering::Release);
        }
    }

    #[must_use]
    pub fn cached_size_bytes(&self) -> u64 {
        self.cache_bytes.load(Ordering::Acquire)
    }

    /// The renderer lifecycle state observed by waiters.
    #[must_use]
    pub fn renderer_phase(&self) -> RendererPhase {
        RendererPhase::from_byte(self.renderer_phase.load(Ordering::Acquire))
    }

    /// Record that the renderer installed its GPU and can now process image
    /// and window commands. Idempotent across device-loss reinstalls; an exit
    /// is final.
    pub fn mark_renderer_ready(&self) {
        let _guard = self
            .renderer_phase_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            self.renderer_phase(),
            RendererPhase::NotStarted | RendererPhase::PrimaryWindowMapped
        ) {
            self.renderer_phase
                .store(RendererPhase::Ready as u8, Ordering::Release);
        }
        self.renderer_phase_changed.notify_all();
    }

    /// Record that the renderer exited. Waiters stop waiting on the next
    /// poll: any acknowledgement still queued behind the evaluator's sender
    /// clones can never arrive. Called before teardown can block.
    pub fn mark_renderer_exited(&self) {
        let _guard = self
            .renderer_phase_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.renderer_phase
            .store(RendererPhase::Exited as u8, Ordering::Release);
        self.renderer_phase_changed.notify_all();
    }

    /// Wait until the renderer reaches `Ready` or `Exited`, or `timeout`
    /// elapses.
    #[must_use]
    pub fn wait_until_renderer_ready(&self, timeout: std::time::Duration) -> RendererPhase {
        self.wait_for_phase_change(timeout, || self.renderer_phase().is_ready_or_exited());
        self.renderer_phase()
    }

    /// Record that the primary native window exists.
    /// Monotonic: never regresses from `Ready` or `Exited`.
    pub fn mark_primary_window_mapped(&self) {
        let _guard = self
            .renderer_phase_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = self.renderer_phase.compare_exchange(
            RendererPhase::NotStarted as u8,
            RendererPhase::PrimaryWindowMapped as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.renderer_phase_changed.notify_all();
    }

    /// [`Self::wait_until_renderer_ready`] for a window that may not be mapped
    /// yet: give up after `map_timeout` unless the primary native window
    /// exists by then.
    ///
    /// Creating a window can take a compositor that waits for Lisp, and Lisp
    /// waits here, so an unbounded wait for the GPU would stall until
    /// `ready_timeout`. GNU's pgtk build bounds the wait for
    /// a new frame's map by `pgtk-wait-for-event-timeout` the same way, and
    /// treats a frame that has not mapped by then as invisible.
    pub fn wait_until_renderer_ready_once_mapped(
        &self,
        map_timeout: std::time::Duration,
        ready_timeout: std::time::Duration,
    ) -> RendererPhase {
        let start = std::time::Instant::now();
        let mapped =
            self.wait_for_phase_change(map_timeout, || self.renderer_phase().is_mapped_or_past());
        if !mapped {
            return self.renderer_phase();
        }
        self.wait_until_renderer_ready(ready_timeout.saturating_sub(start.elapsed()))
    }

    /// Wait on the phase condition variable until `done` holds or `timeout`
    /// elapses. Returns whether `done` held.
    fn wait_for_phase_change(&self, timeout: std::time::Duration, done: impl Fn() -> bool) -> bool {
        if done() {
            return true;
        }
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = self
            .renderer_phase_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if done() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            guard = match self.renderer_phase_changed.wait_timeout(guard, remaining) {
                Ok((next, _)) => next,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    /// Request render-thread shutdown out-of-band so a full command queue
    /// cannot drop the stop signal.
    pub fn request_shutdown(&self) {
        self.shutdown_requested.store(true, Ordering::Release);
    }

    /// Whether an out-of-band shutdown request has been issued.
    #[must_use]
    pub fn shutdown_requested(&self) -> bool {
        self.shutdown_requested.load(Ordering::Acquire)
    }

    /// Wait up to `timeout` for the renderer to reach `RendererPhase::Exited`.
    #[must_use]
    pub fn wait_until_renderer_exited(&self, timeout: std::time::Duration) -> bool {
        self.wait_for_phase_change(timeout, || self.renderer_phase() == RendererPhase::Exited)
    }

    /// Whether the renderer has exited (or is exiting).
    #[must_use]
    pub fn renderer_exited(&self) -> bool {
        self.renderer_phase() == RendererPhase::Exited
    }

    /// Whether the renderer has a GPU and can retain image bytes. False until
    /// the first install, so a cache read during early init is answered
    /// locally instead of waiting for a renderer that is itself waiting on
    /// first-frame readiness.
    #[must_use]
    pub fn renderer_can_retain_images(&self) -> bool {
        self.renderer_phase() == RendererPhase::Ready
    }
}

pub type SharedImageRenderState = Arc<ImageRenderState>;

/// Shared storage for monitor info accessible from both threads.
/// The Condvar is notified once monitors have been populated.
pub type SharedMonitorInfo = Arc<(Mutex<Vec<MonitorInfo>>, std::sync::Condvar)>;

pub(super) fn backend_uses_winit_logical_pixels() -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::display_scale::active_window_coordinate_system().map_or_else(
            || std::env::var_os("WAYLAND_DISPLAY").is_some(),
            |system| {
                matches!(
                    system,
                    crate::display_scale::WindowCoordinateSystem::WinitLogical
                )
            },
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

pub(crate) fn effective_window_scale_factor(raw_scale_factor: f64) -> f64 {
    // On X11 fontconfig already handles DPI — the font metrics returned are
    // already scaled for the display.  Only Wayland needs us to apply the
    // compositor scale factor to rendering.
    if backend_uses_winit_logical_pixels() {
        raw_scale_factor
    } else {
        1.0
    }
}

pub(super) fn window_size_from_emacs_pixels(width: u32, height: u32) -> Size {
    if backend_uses_winit_logical_pixels() {
        Size::Logical(LogicalSize::new(width as f64, height as f64))
    } else {
        // X11: physical pixels as-is, matching GNU Emacs.  fontconfig DPI
        // already scales font sizes, so window dimensions are already at
        // the correct physical size.
        Size::Physical(PhysicalSize::new(width, height))
    }
}

/// Outer or display position in Emacs display pixels. Units follow
/// `backend_uses_winit_logical_pixels`: AppKit points on macOS, winit logical
/// pixels on Windows and Wayland, and physical pixels on X11.
///
/// Keeping Emacs display coordinates distinct from raw
/// `winit::dpi::PhysicalPosition<i32>` makes mixing physical and Emacs pixels
/// (for example across a macOS cross-scale display move) a compile-time error
/// rather than a silent scaling bug.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EmacsPosition {
    pub(super) x: i32,
    pub(super) y: i32,
}

impl EmacsPosition {
    pub(super) const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    pub(super) const fn into_tuple(self) -> (i32, i32) {
        (self.x, self.y)
    }

    /// Convert a winit physical outer-window position back to Emacs display
    /// pixels, matching [`Self::to_winit_position`] and
    /// `monitor_rect_in_display_pixels` (macOS points on AppKit, physical
    /// pixels on X11).
    pub(super) fn from_physical(pos: PhysicalPosition<i32>, scale_factor: f64) -> Self {
        Self::from_physical_for_logical_mode(pos, scale_factor, backend_uses_winit_logical_pixels())
    }

    pub(super) fn from_physical_for_logical_mode(
        pos: PhysicalPosition<i32>,
        scale_factor: f64,
        uses_logical_pixels: bool,
    ) -> Self {
        if uses_logical_pixels && scale_factor.is_finite() && scale_factor > 0.0 {
            Self::new(
                (f64::from(pos.x) / scale_factor).round() as i32,
                (f64::from(pos.y) / scale_factor).round() as i32,
            )
        } else {
            Self::new(pos.x, pos.y)
        }
    }

    /// Observe a native window's outer position using its live scale factor.
    pub(super) fn observe_live(window: &dyn winit::window::Window) -> Option<Self> {
        let pos = window.outer_position().ok()?;
        let scale = effective_window_scale_factor(window.scale_factor());
        Some(Self::from_physical(pos, scale))
    }

    /// Observe a native window's outer position using the host backend's scale
    /// policy: AppKit changes a window's scale as soon as it moves onto another
    /// screen while `cached_scale` follows with the resize event, so macOS
    /// reads the window's live scale while other backends use `cached_scale`.
    pub(super) fn observe_for_backend(
        window: &dyn winit::window::Window,
        cached_scale: f64,
    ) -> Option<Self> {
        if cfg!(target_os = "macos") {
            Self::observe_live(window)
        } else {
            let pos = window.outer_position().ok()?;
            Some(Self::from_physical(pos, cached_scale))
        }
    }

    /// Outer-window position in the same units as `window_size_from_emacs_pixels`.
    pub(super) fn to_winit_position(self) -> Position {
        if backend_uses_winit_logical_pixels() {
            Position::Logical(LogicalPosition::new(f64::from(self.x), f64::from(self.y)))
        } else {
            Position::Physical(PhysicalPosition::new(self.x, self.y))
        }
    }
}

/// Outer window size in Emacs display pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EmacsSize {
    pub(super) width: u32,
    pub(super) height: u32,
}

impl EmacsSize {
    pub(super) const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    pub(super) const fn into_tuple(self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Observe a native window's outer size in Emacs pixels using its live
    /// scale factor.
    pub(super) fn observe_live_outer(window: &dyn winit::window::Window) -> Self {
        let scale = effective_window_scale_factor(window.scale_factor());
        let outer = window.outer_size();
        let (width, height) = emacs_pixels_from_window_size(outer.width, outer.height, scale);
        Self::new(width, height)
    }
}

pub(super) fn emacs_pixels_from_window_size(
    width: u32,
    height: u32,
    scale_factor: f64,
) -> (u32, u32) {
    if backend_uses_winit_logical_pixels() {
        (
            (width as f64 / scale_factor).round() as u32,
            (height as f64 / scale_factor).round() as u32,
        )
    } else {
        // X11: fontconfig handles DPI.  Return physical pixels as-is
        // so Emacs computes the correct character grid with the already-
        // scaled font metrics.
        (width, height)
    }
}

#[cfg(feature = "webview")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WebViewPointerCapture<T = neomacs_webview::WebViewInputTarget> {
    pub(super) window_id: winit::window::WindowId,
    pub(super) target: T,
    /// WebView content origin in the native window's logical coordinates.
    pub(super) surface_origin_x: f32,
    pub(super) surface_origin_y: f32,
}

/// FPS counter and frame time tracking state.
#[derive(Clone)]
pub(super) struct FpsCounter {
    pub(super) enabled: bool,
    pub(super) last_instant: EventTime,
    pub(super) frame_count: u32,
    pub(super) display_value: f32,
    pub(super) frame_time_ms: f32,
    /// Wall-clock start of this frame's CPU render span. Not frame time:
    /// this measures work, and a frame-domain clock would read zero.
    pub(super) cpu_span_start: Instant,
}

/// Typing-speed overlay state for one native GUI frame window.
#[derive(Default)]
pub(super) struct TypingSpeedState {
    /// Key press timestamps for WPM calculation.
    pub(super) key_press_times: Vec<EventTime>,
    /// Smoothed WPM value for display.
    pub(super) displayed_wpm: f32,
}

/// Idle dim overlay state for one native GUI frame window.
pub(super) struct IdleDimState {
    pub(super) last_activity_time: EventTime,
    pub(super) current_alpha: f32,
    pub(super) active: bool,
}

impl IdleDimState {
    /// Idle state for a window that has just been created.
    ///
    /// There is no `Default`: "no activity recorded" has no honest zero value.
    /// Seeding with `None` and treating it as "idle forever" would dim a
    /// freshly-opened window immediately, so creation counts as activity and
    /// the caller must say when it happened.
    pub(super) fn new(at: EventTime) -> Self {
        Self {
            last_activity_time: at,
            current_alpha: 0.0,
            active: false,
        }
    }
}

impl Default for FpsCounter {
    fn default() -> Self {
        Self {
            enabled: false,
            last_instant: neomacs_display_protocol::frame_time::observe_platform_now(),
            frame_count: 0,
            display_value: 0.0,
            frame_time_ms: 0.0,
            cpu_span_start: Instant::now(),
        }
    }
}

/// One resolved native cursor policy, ordered from strongest to weakest by
/// [`Self::resolve`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PointerCursorIntent {
    Default,
    PresentedWindowResize(PresentedResizeAxis),
    NativeFrameResize(winit::window::ResizeDirection),
}

impl PointerCursorIntent {
    #[must_use]
    pub(super) const fn resolve(
        native_resize: Option<winit::window::ResizeDirection>,
        presented_resize: Option<PresentedResizeAxis>,
    ) -> Self {
        if let Some(direction) = native_resize {
            Self::NativeFrameResize(direction)
        } else if let Some(axis) = presented_resize {
            Self::PresentedWindowResize(axis)
        } else {
            Self::Default
        }
    }

    #[must_use]
    pub(super) fn icon(self) -> winit::cursor::CursorIcon {
        match self {
            Self::Default => winit::cursor::CursorIcon::Default,
            Self::PresentedWindowResize(axis) => match axis {
                PresentedResizeAxis::Horizontal => winit::cursor::CursorIcon::EwResize,
                PresentedResizeAxis::Vertical => winit::cursor::CursorIcon::NsResize,
            },
            Self::NativeFrameResize(direction) => winit::cursor::CursorIcon::from(direction),
        }
    }
}

/// Native-window chrome state (decorations, appearance, resize edge, backdrop blur).
#[derive(Clone)]
pub(super) struct WindowChrome {
    pub(super) decorations_enabled: bool,
    pub(super) appearance: neomacs_display_protocol::NativeWindowAppearance,
    /// Explicit `ns-transparent-titlebar` override (`None` keeps the platform default).
    pub(super) transparent_titlebar: Option<bool>,
    pub(super) resize_edge: Option<winit::window::ResizeDirection>,
    pub(super) cursor_intent: PointerCursorIntent,
    pub(super) title: String,
    pub(super) is_fullscreen: bool,
    pub(super) corner_radius: f32,
    /// Global OS behind-window blur configuration; combined with each frame's
    /// `backdrop_blur` override inside [`Self::effective_backdrop_blur`].
    pub(super) window_backdrop_blur: neomacs_display_protocol::WindowBackdropBlurConfig,
    /// Master `neomacs-visual-effects-mode` opt-out; when `false`, per-frame
    /// `backdrop-blur` overrides cannot re-enable OS behind-window blur.
    pub(super) visual_effects_enabled: bool,
    /// Initial frame background color (linear RGB + alpha) used by native
    /// window chrome before the first rendered `FrameGlyphBuffer` arrives.
    pub(super) initial_background: Option<neomacs_display_protocol::Color>,
}

impl WindowChrome {
    pub(super) fn effective_backdrop_blur(
        &self,
        frame_override: neomacs_display_protocol::FrameBackdropBlurOverride,
    ) -> neomacs_display_protocol::OsBackdropBlur {
        if !self.visual_effects_enabled {
            return neomacs_display_protocol::OsBackdropBlur::Disabled;
        }
        frame_override.resolve_os_backdrop_blur(self.window_backdrop_blur)
    }
}

impl Default for WindowChrome {
    fn default() -> Self {
        Self {
            decorations_enabled: true,
            appearance: neomacs_display_protocol::NativeWindowAppearance::System,
            transparent_titlebar: None,
            resize_edge: None,
            cursor_intent: PointerCursorIntent::Default,
            title: String::from("neomacs"),
            is_fullscreen: false,
            corner_radius: 0.0,
            window_backdrop_blur: neomacs_display_protocol::WindowBackdropBlurConfig::default(),
            visual_effects_enabled: true,
            initial_background: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ImeCursorArea {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: u32,
    pub(super) height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PresentedAppearanceKey {
    frame_id: u64,
    presentation: PresentationId,
    appearance: PointerAppearanceId,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PendingPointerDamage {
    key: PresentedAppearanceKey,
    rect: FrameRect,
}

impl PendingPointerDamage {
    pub(super) const fn new(key: PresentedAppearanceKey, rect: FrameRect) -> Self {
        Self { key, rect }
    }

    pub(super) const fn key(self) -> PresentedAppearanceKey {
        self.key
    }

    #[cfg(test)]
    pub(super) const fn rect(self) -> FrameRect {
        self.rect
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PresentedPointerHit {
    frame_id: u64,
    presentation: PresentationId,
    interaction: Option<InteractionId>,
    appearance: Option<PointerAppearanceId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PresentedInteractionKey {
    frame_id: u64,
    presentation: PresentationId,
    interaction: InteractionId,
}

impl PresentedInteractionKey {
    pub(super) const fn new(presentation: PresentationId, interaction: InteractionId) -> Self {
        Self {
            frame_id: 0,
            presentation,
            interaction,
        }
    }

    pub(super) const fn for_frame(
        frame_id: u64,
        presentation: PresentationId,
        interaction: InteractionId,
    ) -> Self {
        Self {
            frame_id,
            presentation,
            interaction,
        }
    }

    pub(super) const fn frame_id(self) -> u64 {
        self.frame_id
    }

    pub(super) const fn presentation(self) -> PresentationId {
        self.presentation
    }

    pub(super) const fn interaction(self) -> InteractionId {
        self.interaction
    }
}

/// A left-button press owned by a presented interaction. A `None` target is
/// reserved for blank chrome space whose release must not leak to the buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PresentedPressCapture {
    target: Option<PresentedInteractionKey>,
    surface_origin: (f32, f32),
}

impl PresentedPressCapture {
    // Only `GuiFrameWindowState::capture_presented`, itself `#[cfg(test)]`,
    // captures a press without a surface origin.
    #[cfg(test)]
    pub(super) const fn new(target: Option<PresentedInteractionKey>) -> Self {
        Self {
            target,
            surface_origin: (0.0, 0.0),
        }
    }

    pub(super) const fn with_surface_origin(
        target: PresentedInteractionKey,
        surface_origin: (f32, f32),
    ) -> Self {
        Self {
            target: Some(target),
            surface_origin,
        }
    }

    pub(super) const fn target(self) -> Option<PresentedInteractionKey> {
        self.target
    }

    pub(super) fn local_coordinates(self, surface_x: f32, surface_y: f32) -> (f32, f32) {
        (
            surface_x - self.surface_origin.0,
            surface_y - self.surface_origin.1,
        )
    }
}

impl PresentedPointerHit {
    pub(super) const fn new(
        frame_id: u64,
        presentation: PresentationId,
        interaction: Option<InteractionId>,
        appearance: Option<PointerAppearanceId>,
    ) -> Self {
        Self {
            frame_id,
            presentation,
            interaction,
            appearance,
        }
    }

    pub(super) const fn presentation(self) -> PresentationId {
        self.presentation
    }

    pub(super) const fn interaction(self) -> Option<InteractionId> {
        self.interaction
    }

    pub(super) fn appearance_key(self) -> Option<PresentedAppearanceKey> {
        self.appearance.map(|appearance| {
            PresentedAppearanceKey::for_frame(self.frame_id, self.presentation, appearance)
        })
    }
}

impl PresentedAppearanceKey {
    #[cfg(test)]
    pub(super) const fn new(presentation: PresentationId, appearance: PointerAppearanceId) -> Self {
        Self {
            frame_id: 0,
            presentation,
            appearance,
        }
    }

    pub(super) const fn for_frame(
        frame_id: u64,
        presentation: PresentationId,
        appearance: PointerAppearanceId,
    ) -> Self {
        Self {
            frame_id,
            presentation,
            appearance,
        }
    }

    pub(super) const fn frame_id(self) -> u64 {
        self.frame_id
    }

    pub(super) const fn presentation(self) -> PresentationId {
        self.presentation
    }

    pub(super) const fn appearance(self) -> PointerAppearanceId {
        self.appearance
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActivePointerAppearance {
    key: PresentedAppearanceKey,
    phase: PointerAppearancePhase,
}

impl ActivePointerAppearance {
    pub(super) const fn new(key: PresentedAppearanceKey, phase: PointerAppearancePhase) -> Self {
        Self { key, phase }
    }

    pub(super) const fn key(self) -> PresentedAppearanceKey {
        self.key
    }

    pub(super) const fn presentation(self) -> PresentationId {
        self.key.presentation()
    }

    pub(super) const fn appearance(self) -> PointerAppearanceId {
        self.key.appearance()
    }

    #[cfg(test)]
    pub(super) const fn phase(self) -> PointerAppearancePhase {
        self.phase
    }

    /// Produce renderer state only for the exact immutable presentation that
    /// owns both the appearance id and its primitive spans.
    pub(super) fn selection_for(
        self,
        frame: &FrameGlyphBuffer,
    ) -> Option<PointerAppearanceSelection> {
        if self.presentation() != frame.presentation_id
            || frame
                .presented_pointer()
                .appearance(self.appearance())
                .is_none()
        {
            return None;
        }
        Some(PointerAppearanceSelection::new(
            self.appearance(),
            self.phase,
        ))
    }
}

/// Whether the pointer is over a frame, and may highlight what is under it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PointerPresence {
    #[default]
    Outside,
    Inside,
    /// Over the frame, but a menu is open or the pointer is hidden for typing.
    /// GNU's `note_mouse_highlight` (src/xdisp.c) returns early then. A motion
    /// ends it.
    InsideWithoutHover,
}

impl PointerPresence {
    pub(super) const fn is_inside(self) -> bool {
        !matches!(self, Self::Outside)
    }

    pub(super) const fn may_hover(self) -> bool {
        matches!(self, Self::Inside)
    }

    pub(super) fn suspend_hover(&mut self) {
        if *self == Self::Inside {
            *self = Self::InsideWithoutHover;
        }
    }

    pub(super) fn resume_hover(&mut self) {
        if *self == Self::InsideWithoutHover {
            *self = Self::Inside;
        }
    }
}

/// Snapshot-qualified pointer visual selection.
///
/// The pressed key is intentionally independent from the currently hovered
/// key: capture may remain on one visual range while the pointer hovers
/// another, and returning to the captured range restores its pressed phase.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PointerAppearanceState {
    active: Option<ActivePointerAppearance>,
    pressed: Option<PresentedAppearanceKey>,
}

impl PointerAppearanceState {
    pub(super) const fn active(self) -> Option<ActivePointerAppearance> {
        self.active
    }

    pub(super) fn selection_for(
        self,
        frame: &FrameGlyphBuffer,
    ) -> Option<PointerAppearanceSelection> {
        self.active.and_then(|active| active.selection_for(frame))
    }

    #[cfg(test)]
    pub(super) const fn pressed(self) -> Option<PresentedAppearanceKey> {
        self.pressed
    }

    pub(super) fn hover(&mut self, key: Option<PresentedAppearanceKey>) -> bool {
        let previous = *self;
        let next = key.map(|key| {
            let phase = if self.pressed == Some(key) {
                PointerAppearancePhase::Pressed
            } else {
                PointerAppearancePhase::Hover
            };
            ActivePointerAppearance::new(key, phase)
        });
        self.active = next;
        *self != previous
    }

    pub(super) fn hover_would_change(self, key: Option<PresentedAppearanceKey>) -> bool {
        let mut next = self;
        next.hover(key)
    }

    pub(super) fn button_would_change(
        self,
        key: Option<PresentedAppearanceKey>,
        pressed: bool,
    ) -> bool {
        let mut next = self;
        let mut changed = next.hover(key);
        changed |= if pressed {
            next.press()
        } else {
            next.release()
        };
        changed
    }

    pub(super) fn press(&mut self) -> bool {
        let previous = *self;
        self.pressed = self.active.map(ActivePointerAppearance::key);
        if let Some(active) = self.active.as_mut() {
            active.phase = PointerAppearancePhase::Pressed;
        }
        *self != previous
    }

    pub(super) fn release(&mut self) -> bool {
        let previous = *self;
        self.pressed = None;
        if let Some(active) = self.active.as_mut() {
            active.phase = PointerAppearancePhase::Hover;
        }
        *self != previous
    }

    pub(super) fn retire(&mut self, presentation: PresentationId) -> bool {
        let previous = *self;
        if self
            .active
            .is_some_and(|active| active.presentation() == presentation)
        {
            self.active = None;
        }
        if self
            .pressed
            .is_some_and(|pressed| pressed.presentation() == presentation)
        {
            self.pressed = None;
        }
        *self != previous
    }

    pub(super) fn cancel(&mut self) -> bool {
        let changed = self.active.is_some() || self.pressed.is_some();
        *self = Self::default();
        changed
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GuiChromeInteractionState {
    pub(super) menu_bar_hovered: Option<u32>,
    pub(super) menu_bar_active: Option<u32>,
    pub(super) toolbar_hovered: Option<u32>,
    pub(super) toolbar_pressed: Option<u32>,
    pub(super) toolbar_press_captured: bool,
    pub(super) compact_bar_menu_hovered: Option<u32>,
    pub(super) compact_bar_menu_active: Option<u32>,
    pub(super) compact_bar_tool_hovered: Option<u32>,
    pub(super) compact_bar_tool_pressed: Option<u32>,
}

impl GuiChromeInteractionState {
    pub(super) fn clear_menu_bar(&mut self) {
        self.menu_bar_hovered = None;
        self.menu_bar_active = None;
    }

    pub(super) fn clear_tab_bar(&mut self) {
        // Preserve press capture across chrome removal so a chrome press does
        // not leak a buffer release if the tab bar disappears mid-click.
    }

    pub(super) fn clear_toolbar(&mut self) {
        self.toolbar_hovered = None;
        self.toolbar_pressed = None;
        // Preserve press capture across chrome removal so a chrome press does
        // not leak a buffer release if the toolbar disappears mid-click.
    }

    pub(super) fn clear_compact_bar(&mut self) {
        self.compact_bar_menu_hovered = None;
        self.compact_bar_menu_active = None;
        self.compact_bar_tool_hovered = None;
        self.compact_bar_tool_pressed = None;
    }
}

pub(super) struct ChildFrameStyle {
    pub(super) corner_radius: f32,
    pub(super) shadow_enabled: bool,
    pub(super) shadow_layers: u32,
    pub(super) shadow_offset: f32,
    pub(super) shadow_opacity: f32,
}

impl Default for ChildFrameStyle {
    fn default() -> Self {
        Self {
            corner_radius: 0.0,
            shadow_enabled: true,
            shadow_layers: 4,
            shadow_offset: 2.0,
            shadow_opacity: 0.3,
        }
    }
}

pub(super) struct RenderGpuContext {
    pub(super) instance: wgpu::Instance,
    pub(super) adapter: wgpu::Adapter,
    pub(super) device: Arc<wgpu::Device>,
    pub(super) queue: Arc<wgpu::Queue>,
}

pub(super) struct RenderApp {
    pub(super) font_raster_options: crate::display_raster::DisplayRasterOptions,
    /// Held from process start to the first presented frame, when the
    /// process's own window classifies it (see `startup_execution_speed`).
    pub(super) startup_execution_speed:
        Option<crate::startup_execution_speed::StartupExecutionSpeed>,
    pub(super) comms: RenderComms,
    pub(super) menus: crate::menus::MenuPresentation,
    #[cfg(target_os = "macos")]
    pub(super) macos_font_panel: crate::platform::macos::font_panel::MacosFontPanel,
    pub(super) tooltips: crate::tooltips::Tooltips,

    #[cfg(target_os = "macos")]
    pub(super) macos_services: crate::render_thread::macos_services::ServicesMenu,
    /// Display-lifetime owner for decoded application icon data and native
    /// Wayland toplevel-icon protocol state.
    pub(super) window_icon: crate::window_icon::WindowIconService,
    pub(super) presentation_observer: crate::presentation_feedback::PresentationObserver,

    /// Non-blocking handle to the clipboard worker that owns its display.
    pub(super) clipboard: Result<ClipboardService, String>,

    /// Per-selection Wayland ownership and burst-coalescing state, keyed by
    /// Winit's unforgeable [`SelectionToken`](winit::platform::wayland::SelectionToken).
    /// Serves local reads (`pgtk_get_local_selection`, `src/pgtkselect.c:1606`)
    /// and live pull-based pastes immediately while coalescing rapid bursts
    /// into one trailing-edge `set_selection` re-announcement.
    #[cfg(target_os = "linux")]
    pub(super) wayland_selections: crate::clipboard::wayland_selection::WaylandSelectionState<
        winit::platform::wayland::SelectionToken,
    >,
    /// Process-local selections on Wayland for slots the compositor does not
    /// expose natively (`SECONDARY`, custom named selections, and `PRIMARY` on
    /// compositors without `zwp_primary_selection_v1` such as Weston), matching
    /// GTK3 / GNU `pgtkselect.c` on Wayland.
    #[cfg(target_os = "linux")]
    pub(super) wayland_private_selections: crate::clipboard::PrivateSelectionStore,

    pub(super) gpu: Option<RenderGpuContext>,
    pub(super) gpu_startup: Option<super::gpu_startup::PendingGpuAttempt>,
    /// The first window's backend stage and speculative device, opened
    /// before the window existed. Taken by the first startup attempt.
    pub(super) gpu_prelude: Option<super::gpu_prelude::GpuPrelude>,
    pub(super) startup_input: Option<super::gpu_startup::StartupInputReplay>,
    /// Last usable editor area for recreating a window during GPU startup.
    pub(super) pending_content_size: super::startup::InitialWindowSize,
    /// The size, in Emacs pixels, the primary window was first asked for.
    /// Emacs assumes it until renderer-ready publishes a configured size that
    /// differs (`xg_frame_resized`, `src/gtkutil.c` 1144-1171; PGTK
    /// `size_allocate`, `src/pgtkterm.c` 5118-5131). Consumed at the first
    /// ready. `None` afterwards, including a device-loss rebuild, means Emacs
    /// was already told a size.
    pub(super) requested_content_size: Option<super::startup::RequestedContentSize>,
    /// Native chrome controller synchronized during primary window creation
    /// (before mapping on macOS) and handed off to `GuiFrameNativeWindowState`
    /// once `init_wgpu` activates the window.
    pub(super) pending_primary_window_chrome: Option<crate::window_chrome::WindowChromeController>,
    pub(super) gpu_startup_cancelled: Arc<std::sync::atomic::AtomicBool>,
    pub(super) startup_error: Option<super::gpu_startup::GpuStartupError>,
    pub(super) startup_commands: std::collections::VecDeque<crate::thread_comm::RenderCommand>,
    pub(super) renderer: Option<WgpuRenderer>,
    /// Native decoder workers signal this callback after replacing a latest
    /// frame or publishing control state. Production installs a winit proxy;
    /// tests deliberately retain the no-op callback.
    #[cfg(feature = "video")]
    pub(super) video_wake: neomacs_video::VideoWake,
    /// Native browser callbacks wake winit after publishing lifecycle, script,
    /// or frame work. Production replaces the no-op test value before run.
    #[cfg(feature = "webview")]
    pub(super) webview_wake: neomacs_webview::WebViewWake,
    /// Device generation attached to every imported native video surface.
    #[cfg(feature = "video")]
    pub(super) video_gpu_generation: neomacs_video::GpuGeneration,
    /// GPU-independent playback intent parked while a lost device and its
    /// renderer-owned VideoSystem are rebuilt.
    #[cfg(feature = "video")]
    pub(super) pending_video_recovery: Vec<neomacs_renderer_wgpu::VideoRecoveryManifest>,
    pub(super) backend_profile: RenderBackendProfile,
    pub(super) render_policy: RenderQualityPolicy,

    /// Shared device-lost latch (`Arc<AtomicBool>` inside) plus the
    /// consecutive surface-Lost streak. Fed by the wgpu device-lost callback
    /// and the surface-acquire path; drained at the top of
    /// `handle_about_to_wait`, which runs `recover_from_device_loss`.
    pub(super) device_lost: super::device_loss::DeviceLossDetector,
    /// The window whose shader surface has the button pressed in it.
    pub(super) shader_press_window: Option<winit::window::WindowId>,
    /// What a lost renderer drew in, until the next one is installed.
    pub(super) lost_surface_format: Option<super::gpu_startup::LostSurfaceFormat>,
    /// A window that the renderer cannot draw on, for building the next one.
    pub(super) recovery_window: Option<Arc<dyn winit::window::Window>>,
    /// Adapter choice for the next `init_wgpu`. `SkipFailed` lists every
    /// adapter that failed before the first present. A later failure is
    /// appended so an earlier exclusion is not retried.
    pub(super) startup_adapter_choice: super::gpu_startup::StartupAdapterChoice,
    /// Set when startup refused to select another adapter. Recovery must not
    /// rearm the device-lost latch, or the excluded adapter is retried forever.
    pub(super) startup_adapter_exhausted: bool,

    /// Shared media memory accounting. Fed from the asset-command choke
    /// point (`asset_commands.rs`); shader surfaces only so far — see the
    pub(super) faces: neomacs_display_protocol::FrameFaceMap,
    /// Sorted (frame_id, ingest_seq) fingerprint of the frames the current
    /// `faces` map was aggregated from; unchanged fingerprint skips the
    /// per-render rebuild entirely.
    pub(super) faces_signature: Vec<(u64, u64)>,
    pub(super) modifiers: u32,
    /// The compiled NS modifier policy (issue #442).
    ///
    /// Defaults to GNU's `syms_of_nsterm` values so a session where Lisp has
    /// not pushed a policy yet cooks identically to the pre-policy
    /// hardcode: Option -> meta, Command -> super (Cocoa defaults,
    /// `src/nsterm.m:11576-11643`).
    pub(super) modifier_policy: neomacs_display_protocol::ModifierPolicy,
    /// winit's aggregate answer to "which modifiers are down", kept so a
    /// key event can be re-cooked with its own GNU kind at send time.
    pub(super) modifier_state: winit::keyboard::ModifiersState,
    /// Window and button of an activating click swallowed because
    /// `ns-click-through` was nil (`src/nsterm.m:7183`), cleared only when
    /// that exact button is released on that window.
    #[cfg(target_os = "macos")]
    pub(super) ignored_activation_click:
        Option<(winit::window::WindowId, winit::event::ButtonSource)>,
    /// Per-side down/up tracking for the command/option/control families,
    /// which winit's aggregate `ModifiersState` cannot express; updated
    /// from the physical modifier keys' own key events.
    pub(super) modifier_sides: super::modifier_sides::ModifierSides,
    pub(super) file_drops: super::file_drop::FileDropState,

    pub(super) image_metadata: SharedImageRenderState,

    pub(super) cursor_defaults: CursorState,

    pub(super) requested_visual_config: VisualConfig,
    pub(super) effects: EffectsConfig,

    pub(super) transition_policy: TransitionPolicy,
    #[cfg(feature = "webview")]
    pub(super) webview_system: Option<neomacs_webview::WebViewSystem>,
    #[cfg(feature = "webview")]
    pub(super) webview_scene_clocks:
        HashMap<neomacs_webview::HostWindowId, super::frame_ingest::WebViewSceneClock>,
    #[cfg(feature = "webview")]
    pub(super) focused_webview: Option<neomacs_webview::WebViewInputTarget>,
    #[cfg(feature = "webview")]
    pub(super) webview_pointer_capture: Option<WebViewPointerCapture>,

    /// The scroll bar the user holds, if any. There is one pointer.
    pub(super) scroll_bar_grab: Option<super::scroll_bar_grab::WindowScrollBarGrab>,

    #[cfg(feature = "neo-term")]
    pub(super) terminal_manager: crate::terminal::TerminalManager,
    #[cfg(feature = "neo-term")]
    pub(super) shared_terminals: crate::terminal::SharedTerminals,

    pub(super) frame_windows: GuiFrameWindowManager,
    #[cfg(target_os = "macos")]
    pub(super) macos_menu_bar: super::macos_menu_bar::MacosMenuBarHost,
    /// The NS window variables as last published by the evaluator, paired with
    /// the newest revision adopted so older deferred frames cannot roll them back.
    #[cfg(target_os = "macos")]
    pub(super) ns_settings: neomacs_display_protocol::NsSettings,
    #[cfg(target_os = "macos")]
    pub(super) ns_settings_revision: neomacs_display_protocol::NsSettingsRevision,
    /// The newest adopted web view key policy and its frame revision.
    #[cfg(all(target_os = "macos", feature = "webview"))]
    pub(super) webview_key_policy: neomacs_display_protocol::WebViewKeyPolicy,
    #[cfg(all(target_os = "macos", feature = "webview"))]
    pub(super) webview_key_policy_revision: neomacs_display_protocol::NsSettingsRevision,
    #[cfg(target_os = "macos")]
    pub(super) macos_menu_bar_visibility:
        crate::platform::macos::menu_bar_hiding::MenuBarVisibility,
    #[cfg(target_os = "macos")]
    pub(super) macos_dock: crate::platform::macos::dock::MacosDock,
    pub(super) frame_stacking: crate::platform::frame_stacking::FrameStackingQueue,
    pub(super) bell: crate::platform::bell::WindowBell,
    /// Latest child snapshots whose immediate ancestry has not been presented
    /// yet. They are retried transactionally when an ancestor arrives.
    pub(super) pending_child_frames: HashMap<u64, super::frame_preparation::PreparedFrame>,
    pub(super) frame_preparation: Option<super::frame_preparation::FramePreparation>,

    pub(super) child_frame_style: ChildFrameStyle,
    pub(super) toolbar: ToolbarResources,

    pub(super) scroll_indicators_enabled: bool,

    pub(super) extra_line_spacing: f32,
    pub(super) extra_letter_spacing: f32,

    pub(super) shared_monitors: Option<SharedMonitorInfo>,
    pub(super) last_monitor_snapshot: Option<Vec<MonitorInfo>>,
    /// What [`neomacs_display_protocol::monitor::FrameMonitors`] holds.
    pub(super) last_frame_monitors:
        std::collections::HashMap<u64, neomacs_display_protocol::monitor::MonitorId>,
    pub(super) monitor_refresh_gate: super::monitor_tracker::MonitorRefreshGate,
    pub(super) monitor_tracker: super::lifecycle::PlatformMonitorTracker,
    pub(super) debug_first_frame_readback_pending: bool,
    pub(super) debug_surface_readback_frames_remaining: u32,
    pub(super) lifecycle_flags: RenderLifecycle,
    /// Demand-driven frame scheduler: owns per-window redraw coalescing and
    /// wake deadlines (frame scheduling plan, Stage 2).
    pub(super) frame_coordinator: super::frame_sched::FrameCoordinator,
}

/// Only terminal causes may authorize display teardown. A native close
/// request is intentionally absent: live-frame close decisions belong to Lisp.
#[derive(Clone, Copy, Debug)]
pub(super) enum RenderShutdownReason {
    EvaluatorShutdown,
    NativeWindowDestroyed,
    StartupCancelled,
}

pub(super) struct RenderLifecycle {
    pub resumed_seen: bool,
    pub about_to_wait_seen: bool,
    pub poll_when_idle: bool,
    shutdown_reason: Option<RenderShutdownReason>,
}

impl RenderLifecycle {
    pub fn request_shutdown(&mut self, reason: RenderShutdownReason) {
        self.shutdown_reason.get_or_insert(reason);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutdown_reason.is_some()
    }

    pub(super) fn shutdown_reason(&self) -> Option<RenderShutdownReason> {
        self.shutdown_reason
    }

    pub fn new(poll_when_idle: bool) -> Self {
        Self {
            resumed_seen: false,
            about_to_wait_seen: false,
            poll_when_idle,
            shutdown_reason: None,
        }
    }
}

/// The `NEOMACS_MEDIA_BUDGET_MB` override (a decimal megabyte count) lets
/// the eviction driver be exercised interactively without allocating
/// hundreds of megabytes of surfaces. Unset or unparseable values fall back
/// to the renderer's 256MB default. Applied to the renderer (which owns the
/// budget, beside the caches) at bootstrap.
pub(super) fn media_budget_env_limit() -> Option<usize> {
    std::env::var("NEOMACS_MEDIA_BUDGET_MB")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .map(|mb| mb.saturating_mul(1024 * 1024))
}

impl RenderApp {
    pub(super) fn install_backend_profile(&mut self, profile: RenderBackendProfile) {
        self.backend_profile = profile;
        self.apply_requested_visual_config();
    }

    pub(super) fn apply_requested_visual_config(&mut self) {
        let next_policy =
            RenderQualityPolicy::negotiate(self.backend_profile, &self.requested_visual_config);
        tracing::info!(
            adapter_class = ?next_policy.profile().adapter_class(),
            quality_mode = ?next_policy.mode(),
            "applying render-quality policy"
        );
        let frame_shader_availability = if next_policy.frame_post_disposition().is_enabled() {
            FrameShaderAvailability::Available
        } else {
            FrameShaderAvailability::SuppressedByQualityPolicy
        };
        self.comms
            .capabilities
            .publish_frame_shader_availability(frame_shader_availability);
        if !next_policy.allows_dynamic_effects() {
            self.frame_windows.discard_top_level_renderer_effects();
        }
        let effective = next_policy.effective_visual_config();
        self.cursor_defaults.apply_visual_config(effective);
        self.transition_policy = next_policy.transition_policy();
        self.frame_windows
            .apply_top_level_transition_policy(self.transition_policy);
        self.frame_windows
            .apply_top_level_pane_motion(next_policy.pane_motion());
        self.frame_windows
            .apply_top_level_child_frame_motion(next_policy.child_frame_motion());
        self.effects = effective.effects.clone();
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.effects = self.effects.clone();
        }
        self.frame_windows.set_top_level_backdrop_blur(
            effective.visual_effects.enabled,
            effective.window_backdrop_blur,
        );
        self.frame_windows
            .sync_top_level_cursor_config(&self.cursor_defaults, true);
        if !self.cursor_defaults.blink_enabled {
            self.frame_windows.force_top_level_cursor_blink_on();
        }
        self.render_policy = next_policy;
    }

    pub(super) fn new(
        comms: RenderComms,
        width: u32,
        height: u32,
        title: String,
        image_metadata: SharedImageRenderState,
        shared_monitors: SharedMonitorInfo,
        poll_when_idle: bool,
        #[cfg(feature = "neo-term")] shared_terminals: crate::terminal::SharedTerminals,
    ) -> Self {
        let mut frame_windows = GuiFrameWindowManager::new();
        frame_windows.set_primary_pending(GuiFrameWindowState {
            visibility: super::frame_windows::NativeWindowVisibility::Visible,
            pending_scale_factor: None,
            input_focus: super::frame_windows::WindowInputFocus::RootFrame,
            os_focused: false,
            lifecycle: FrameLifecycle::Pending {
                width,
                height,
                scale_factor: 1.0,
                mouse_hidden_for_typing: false,
                ime: super::frame_windows::ImeSessionState::Disabled,
                chrome: WindowChrome {
                    title,
                    ..WindowChrome::default()
                },
                geometry_hints: None,
                pending_position: None,
                absence: crate::render_thread::frame_windows::WindowAbsence::Startup,
            },
            render: GuiFrameRenderState::new_without_device(
                0,
                false,
                neomacs_display_protocol::frame_time::observe_platform_now(),
            ),
        });

        let requested_visual_config = VisualConfig::default();
        let backend_profile = RenderBackendProfile::pending();
        let render_policy =
            RenderQualityPolicy::negotiate(backend_profile, &requested_visual_config);

        Self {
            comms,
            font_raster_options: Default::default(),
            startup_execution_speed: None,
            #[cfg(target_os = "macos")]
            macos_services: Default::default(),
            window_icon: crate::window_icon::WindowIconService::new(),
            presentation_observer: crate::presentation_feedback::PresentationObserver::new(),
            clipboard: Err("clipboard is unavailable before display initialization".to_owned()),
            #[cfg(target_os = "linux")]
            wayland_selections: Default::default(),
            #[cfg(target_os = "linux")]
            wayland_private_selections: Default::default(),
            gpu: None,
            gpu_startup: None,
            gpu_prelude: None,
            startup_input: None,
            pending_content_size: super::startup::InitialWindowSize { width, height },
            requested_content_size: None,
            pending_primary_window_chrome: None,
            gpu_startup_cancelled: Default::default(),
            startup_error: None,
            startup_commands: Default::default(),
            menus: crate::menus::MenuPresentation::default(),
            #[cfg(target_os = "macos")]
            macos_font_panel: Default::default(),
            tooltips: crate::tooltips::Tooltips::default(),
            renderer: None,
            #[cfg(feature = "video")]
            video_wake: neomacs_video::VideoWake::noop(),
            #[cfg(feature = "webview")]
            webview_wake: neomacs_webview::WebViewWake::noop(),
            #[cfg(feature = "video")]
            video_gpu_generation: neomacs_video::GpuGeneration::INITIAL,
            #[cfg(feature = "video")]
            pending_video_recovery: Vec::new(),
            backend_profile,
            render_policy,
            device_lost: super::device_loss::DeviceLossDetector::new(),
            startup_adapter_choice: super::gpu_startup::StartupAdapterChoice::Ranked,
            shader_press_window: None,
            lost_surface_format: None,
            recovery_window: None,
            startup_adapter_exhausted: false,
            faces: rustc_hash::FxHashMap::default(),
            faces_signature: Vec::new(),
            modifiers: 0,
            modifier_policy: neomacs_display_protocol::ModifierPolicy::gnu_ns_default(),
            modifier_state: winit::keyboard::ModifiersState::empty(),
            #[cfg(target_os = "macos")]
            ignored_activation_click: None,
            modifier_sides: super::modifier_sides::ModifierSides::default(),
            file_drops: super::file_drop::FileDropState::default(),
            image_metadata,
            cursor_defaults: CursorState::new(
                neomacs_display_protocol::frame_time::observe_platform_now(),
            ),
            requested_visual_config,
            effects: EffectsConfig::default(),
            transition_policy: TransitionPolicy::default(),
            #[cfg(feature = "webview")]
            webview_system: None,
            #[cfg(feature = "webview")]
            webview_scene_clocks: HashMap::new(),
            #[cfg(feature = "webview")]
            focused_webview: None,
            #[cfg(feature = "webview")]
            webview_pointer_capture: None,
            scroll_bar_grab: None,
            #[cfg(feature = "neo-term")]
            terminal_manager: crate::terminal::TerminalManager::new(),
            #[cfg(feature = "neo-term")]
            shared_terminals,
            frame_windows,
            #[cfg(target_os = "macos")]
            macos_menu_bar: super::macos_menu_bar::MacosMenuBarHost::default(),
            #[cfg(target_os = "macos")]
            ns_settings: neomacs_display_protocol::NsSettings::default(),
            #[cfg(target_os = "macos")]
            ns_settings_revision: neomacs_display_protocol::NsSettingsRevision::UNORDERED,
            #[cfg(all(target_os = "macos", feature = "webview"))]
            webview_key_policy: neomacs_display_protocol::WebViewKeyPolicy::default(),
            #[cfg(all(target_os = "macos", feature = "webview"))]
            webview_key_policy_revision: neomacs_display_protocol::NsSettingsRevision::UNORDERED,
            #[cfg(target_os = "macos")]
            macos_menu_bar_visibility: Default::default(),
            #[cfg(target_os = "macos")]
            macos_dock: crate::platform::macos::dock::MacosDock::default(),
            frame_stacking: crate::platform::frame_stacking::FrameStackingQueue::default(),
            bell: crate::platform::bell::WindowBell::default(),
            pending_child_frames: HashMap::new(),
            frame_preparation: None,
            child_frame_style: ChildFrameStyle::default(),
            toolbar: ToolbarResources::default(),
            scroll_indicators_enabled: false,
            extra_line_spacing: 0.0,
            extra_letter_spacing: 0.0,
            shared_monitors: Some(shared_monitors),
            last_monitor_snapshot: None,
            last_frame_monitors: Default::default(),
            monitor_refresh_gate: super::monitor_tracker::MonitorRefreshGate::for_platform(),
            monitor_tracker: super::lifecycle::PlatformMonitorTracker::default(),
            debug_first_frame_readback_pending: std::env::var_os(
                "NEOMACS_DEBUG_FIRST_FRAME_READBACK",
            )
            .is_some(),
            debug_surface_readback_frames_remaining: std::env::var(
                "NEOMACS_DEBUG_SURFACE_READBACK",
            )
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|count| *count > 0)
            .unwrap_or_else(|| {
                if std::env::var_os("NEOMACS_DEBUG_SURFACE_READBACK").is_some() {
                    32
                } else {
                    0
                }
            }),
            lifecycle_flags: RenderLifecycle::new(poll_when_idle),
            frame_coordinator: super::frame_sched::FrameCoordinator::new(),
        }
    }
}

#[cfg(test)]
#[path = "state/tests/state_test.rs"]
mod tests;
