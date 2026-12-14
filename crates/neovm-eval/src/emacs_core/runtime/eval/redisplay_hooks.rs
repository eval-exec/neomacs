//! GNU redisplay target ownership and transaction boundary.
//!
//! State is owned by one Context and accessed under its exclusive mutator
//! borrow. It is neither process-global Lisp state nor a thread-local cache;
//! independent mutators own independent flags. IDs/points contain no Lisp
//! objects. The exceptional layout Flow is an owned, already-rooted Flow
//! (its payload uses InFlightRoots), consumed at the enclosing transaction.

mod echo_message;

use super::*;
use crate::emacs_core::eval::data::window_state::{PreparedMiniResizeOutcome, Window};
use crate::emacs_core::hook_runtime;
use neovm_edit::buffer::{BufferId, LispCharPos1};
use neovm_edit::emacs_core::display_metrics::WindowId;
use neovm_value::display_vocab::FrameId;
use neovm_value::intern::WellKnown;

/// Readjust only at an actual redisplay or a committed geometry change.
/// The existing body-dimension hook is a pure query; getters never enter here.
pub(crate) fn adjust_gui_glyph_matrices(eval: &Context, frame_id: FrameId, pending_only: bool) {
    use super::data::window_state::FrameDisplayIdentity;
    let Some(frame) = eval.frames.get(frame_id) else {
        return;
    };
    if frame.effective_window_system().is_none() {
        return;
    }
    let min_height = match frame.display_identity() {
        FrameDisplayIdentity::Graphical(identity) => identity.smallest_opened_font_height(),
        FrameDisplayIdentity::None => return,
    };
    let windows = frame.live_window_ids_with_minibuffer();
    if pending_only
        && !windows.iter().any(|id| {
            frame
                .find_window(*id)
                .and_then(Window::display)
                .is_some_and(|display| display.glyph_matrix_row_scale.needs_adjustment(min_height))
        })
    {
        return;
    }
    for id in windows {
        let Some(window) = frame.find_window(id) else {
            continue;
        };
        let (Some(display), Some(redisplay)) = (window.display(), window.redisplay_state()) else {
            continue;
        };
        let Ok((_, body_height)) = super::display_query_hooks::window_body_dimensions(
            &eval.frames,
            &eval.edit.buffers,
            frame_id,
            id,
        ) else {
            continue;
        };
        display
            .glyph_matrix_row_scale
            .adjust(body_height, redisplay.vscroll, min_height);
    }
}

pub(crate) fn prepare_pending_gui_glyph_matrices(eval: &Context) {
    if !eval
        .frames
        .frames
        .values()
        .any(|frame| frame.visibility.is_visible() && frame.effective_window_system().is_some())
    {
        return;
    }
    for id in eval.frames.frame_list() {
        if eval
            .frames
            .get(id)
            .is_some_and(|frame| frame.visibility.is_visible())
        {
            adjust_gui_glyph_matrices(eval, id, true);
        }
    }
}

// Fixed redisplay spellings with GNU DEFSYM ids. GNU holds these as statics
// (`Qpre_redisplay_function`, `Qinhibit_redisplay`, `Qinhibit_quit`, ...); the
// redisplay transaction runs on every command and previously re-interned each
// spelling at its probe.
static PRE_REDISPLAY_FUNCTION: WellKnown = WellKnown::PreRedisplayFunction;
static INHIBIT_REDISPLAY: WellKnown = WellKnown::InhibitRedisplay;
static RESIZE_MINI_FRAMES: WellKnown = WellKnown::ResizeMiniFrames;
static RESIZE_MINI_WINDOWS: WellKnown = WellKnown::ResizeMiniWindows;
static MAX_MINI_WINDOW_HEIGHT: WellKnown = WellKnown::MaxMiniWindowHeight;
static FONTIFICATION_FUNCTIONS: WellKnown = WellKnown::FontificationFunctions;
static REDISPLAY_ADHOC_SCROLL_IN_RESIZE_MINI_WINDOWS: WellKnown =
    WellKnown::RedisplayAdhocScrollInResizeMiniWindows;
static WINDOW_RESIZE_ROOT_VERTICALLY: WellKnown = WellKnown::WindowResizeRootWindowVertically;
static WINDOW_RESIZE_MINI_FRAME: WellKnown = WellKnown::WindowResizeMiniFrame;
use neomacs_display_protocol::types::Px;
use std::collections::{HashMap, HashSet};

/// The frontend's native publication result. No variant authorizes a logical
/// redisplay: background row acquisition cannot create evaluator display debt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayMaintenancePublication {
    #[default]
    Idle,
    PublishedNatively,
    Deferred,
}

/// One bounded native maintenance opportunity and its next idle deadline.
#[must_use]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayMaintenanceOutcome {
    pub next_wake: Option<std::time::Duration>,
    pub publication: DisplayMaintenancePublication,
}

/// Real callback work serviced before a GUI command-boundary display check.
/// GNU redraws after timer/process callbacks even if display facts stayed equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiBoundaryServiceActivity {
    Idle,
    CallbacksRan,
}

/// Ordinary redisplay work that a native auxiliary publication cannot settle.
/// These checks observe original pending marks before hook preparation turns
/// text/frame-change marks into the final ordinary skip predicate's targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuxiliaryRedisplayRefusal {
    RedisplayInProgress,
    CommittedScrollInProgress,
    DeferredLayoutFlow,
    DeferredModeLineFlow,
    GenerationChanged { expected: u64, observed: u64 },
    ExactEchoResizePending,
    UnacknowledgedBufferChanges,
    PendingWindowScope,
    PendingModeLineScope,
    PendingWindowTargets,
    PendingFrameTargets,
    PendingModeLineTargets,
    PendingTextTargets,
    MissingSignature,
    ChangedSignature,
}

/// A renderer-inert GNU resize_mini_window request. The source buffer is
/// explicit because inactive echo uses a temporary buffer, while the selected
/// minibuffer uses its live buffer even before a reader is active. No body/chrome presentation is accepted.
/// Each exclusive Context request owns a copy of this immutable numeric selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub enum RedisplayMiniGeometrySource {
    EchoArea,
    ActiveMinibuffer,
}

/// Numeric preparation request passed under the exclusive Context/frontend borrow.
/// Independent mutators create their own requests; IDs and copied policy retain
/// no Lisp values or shared mutable preparation state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RedisplayMiniGeometryRequest {
    pub frame: FrameId,
    pub window: WindowId,
    pub buffer: BufferId,
    pub source: RedisplayMiniGeometrySource,
    pub exact: bool,
}

impl RedisplayMiniGeometryRequest {
    #[inline]
    pub const fn is_echo_area(self) -> bool {
        matches!(self.source, RedisplayMiniGeometrySource::EchoArea)
    }
}

/// Numeric pending-work scope updated only through its owning Context borrow.
/// Independent mutators own separate scopes and share no mutable demand state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PendingScope {
    #[default]
    None,
    Some,
    All,
}

impl PendingScope {
    #[doc(hidden)]
    pub fn raise(&mut self, scope: Self) {
        *self = (*self).max(scope);
    }
}

/// Saved original `PT` of a window's buffer during a `force_start` clamp when
/// that window is non-selected or redisplayed while another buffer is current
/// (`GNU src/xdisp.c:20555, 20866-20903, 21607-21622`).
///
/// Restored by [`Context::gnu_restore_force_start_buffer_point`] at the end of
/// the window's redisplay so both dirtying `pre-redisplay-function` retries
/// and later Lisp in the same window's redisplay (fontification, mode-line
/// `:eval`, `%l`) observe the temporary clamped `PT` without recentering
/// `window-start` to `opoint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ForceStartSavedBufferPoint {
    buffer: BufferId,
    opoint: LispCharPos1,
}

/// Numeric dimension record stored by one exclusively borrowed Context. Copies
/// are immutable observations; independent mutators share no mutable record or Lisp state.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct HookWindowDimensions {
    pub total_width: f32,
    pub total_height: f32,
    pub body_width: i64,
    pub body_height: i64,
}

/// GNU `enum { MAX_GARBAGED_FRAME_RETRIES = 2 }` (`src/xdisp.c:17352`).
pub(super) const MAX_GARBAGED_FRAME_RETRIES: usize = 2;
/// Safety cap for end-of-pass retries (`src/xdisp.c:18174-18177`) if Lisp hooks
/// keep mutating `selected-window` or visible frames on every pass.
pub(super) const MAX_END_OF_PASS_RETRIES: usize = 16;

/// The existing one-byte reentry slot distinguishes a complete redisplay pass
/// from a standalone committed-start callback. Keeping three variants matches
/// the original niche count of `PreviousBoolHookOwnership`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RedisplayActiveOwner {
    #[default]
    Idle,
    RedisplayTransaction,
    CommittedScroll,
}

impl RedisplayActiveOwner {
    #[inline]
    #[doc(hidden)]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

const _: () = {
    assert!(std::mem::size_of::<RedisplayActiveOwner>() == std::mem::size_of::<bool>());
    assert!(std::mem::align_of::<RedisplayActiveOwner>() == std::mem::align_of::<bool>());
};

/// Transient display ownership; never dumped as an active transaction.
/// Publication and acknowledgements require exclusive Context access. The
/// process-once policy is immutable and safe to read from every mutator.
/// Complete, fail-closed input signature for a pure, non-resizing echo-area
/// `prepare_minibuffer_geometry` walk, captured before `MiniDisplaySource::enter`.
///
/// While an echo-area message stays displayed across idle or editing redisplays,
/// GNU `redisplay_internal` re-enters `echo_area_display` (`src/xdisp.c:17519`).
/// When `LayoutEngine::prepare_minibuffer_geometry` proves that the echo buffer
/// has no overlays, no dynamic display/composition/prefix/invisibility properties,
/// no `fontification-functions`, executed zero Lisp callbacks during the walk,
/// fit without resizing (`start == begv && height <= max_height`), and every
/// frame, window, face, font, display-var, resize-policy, and buffer input
/// matches this stamp, `RedisplayTransaction::run` skips entering
/// `MiniDisplaySource` (avoiding `Window::clone()`, temporary marker allocation,
/// buffer switch, and specpdl churn) with zero observable difference.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PureEchoPreparationStamp {
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    /// `1` = `grow-only`, `2` = other truthy (`nil` is never stamped).
    resize_mini_windows_mode: u8,
    adhoc_scroll: bool,
    /// `(0, fixnum_bits)`, `(1, float_bits)`, or `(2, 0)` for default `0.25`.
    max_mini_window_height: (u8, u64),
    frame_width: u32,
    frame_height: u32,
    root_height_bits: u32,
    char_width_bits: u32,
    char_height_bits: u32,
    device_scale_bits: u64,
    is_graphical: bool,
    window_layout_inputs: crate::emacs_core::eval::data::window_state::WindowLayoutInputState,
    begv: usize,
    zv: usize,
    chars_modified_tick: i64,
    props_modified_tick: i64,
    overlay_modified_tick: i64,
    face_change_count: u64,
    fontset_generation: u64,
    body_redisplay: crate::emacs_core::eval::data::window_state::BodyRedisplayRevision,
    display_vars_hash: u64,
    window_display_table_hash: u64,
    display_identity: crate::emacs_core::eval::data::window_state::FrameDisplayIdentity,
}

#[derive(Default)]
struct PureEchoPreparationState {
    stamp: Option<PureEchoPreparationStamp>,
    current_walk_pure: bool,
    #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
    cache_hits: usize,
}

/// Echo-geometry window ownership paired with the optional pure-echo stamp.
///
/// `Option<NonZeroU64>` (8 bytes) + `Option<Box<PureEchoPreparationState>>`
/// (8 bytes) = 16 bytes (align 8), matching the historical `Option<WindowId>`
/// slot in `PreviousBoolHookOwnership` with zero `Context` layout shift.
#[derive(Default)]
struct EchoGeometryState {
    window: Option<std::num::NonZeroU64>,
    pure: Option<Box<PureEchoPreparationState>>,
}

impl EchoGeometryState {
    #[inline]
    fn window(&self) -> Option<WindowId> {
        self.window.map(|id| WindowId(id.get()))
    }

    #[inline]
    fn set_window(&mut self, window: Option<WindowId>) {
        self.window = window.and_then(|id| std::num::NonZeroU64::new(id.0));
        if self.window.is_none() {
            self.clear_pure_stamp();
        }
    }

    #[inline]
    fn clear_pure_stamp(&mut self) {
        if let Some(pure) = self.pure.as_deref_mut() {
            pure.stamp = None;
            pure.current_walk_pure = false;
        }
    }

    #[inline]
    fn matches_stamp(&self, candidate: &PureEchoPreparationStamp) -> bool {
        self.pure
            .as_deref()
            .and_then(|pure| pure.stamp.as_ref())
            .is_some_and(|saved| saved == candidate)
    }

    #[inline]
    fn record_hit(&mut self) {
        #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
        if let Some(pure) = self.pure.as_deref_mut() {
            pure.cache_hits = pure.cache_hits.saturating_add(1);
        }
    }

    #[inline]
    fn note_walk_pure(&mut self) {
        let pure = self.pure.get_or_insert_with(Default::default);
        pure.current_walk_pure = true;
    }

    #[inline]
    fn finish_walk_and_store(&mut self, stamp: Option<PureEchoPreparationStamp>) {
        if let Some(pure) = self.pure.as_deref_mut() {
            let was_pure = std::mem::take(&mut pure.current_walk_pure);
            pure.stamp = if was_pure { stamp } else { None };
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<EchoGeometryState>() == std::mem::size_of::<Option<WindowId>>());
    assert!(std::mem::align_of::<EchoGeometryState>() == std::mem::align_of::<Option<WindowId>>());
};

#[derive(Default)]
#[doc(hidden)]
pub struct RedisplayHookOwnership {
    active: RedisplayActiveOwner,
    windows: PendingScope,
    mode_lines: PendingScope,
    /// Remaining GNU `MAX_GARBAGED_FRAME_RETRIES` budget for the pass currently
    /// executing on this Context (`0` outside a pass or once the cap is hit).
    /// Fits inside the existing tail padding next to `active`/`windows`/`mode_lines`
    /// without changing `size_of::<RedisplayHookOwnership>()` or any `Context` offset.
    pub(super) garbaged_retry_budget: u8,
    redisplay_windows: HashSet<WindowId>,
    mode_line_windows: HashSet<WindowId>,
    redisplay_frames: HashSet<FrameId>,
    physical_redraw_frames: HashSet<FrameId>,
    redisplay_text: HashSet<BufferId>,
    last_points: HashMap<WindowId, LispCharPos1>,
    pub frame_window_change: HashSet<FrameId>,
    pub dimensions: HashMap<WindowId, HookWindowDimensions>,
    pub old_selected_frame: Option<FrameId>,
    pub old_selected_window: Option<WindowId>,
    layout_flow: Option<Flow>,
    echo_geometry_window: EchoGeometryState,
    accepted_serial: u64,
}

impl RedisplayHookOwnership {
    pub(super) fn is_active(&self) -> bool {
        self.active.is_active()
    }
}

/// Historical layout whose `active` word was a `bool`. `RedisplayActiveOwner`
/// keeps that word's size and alignment, and this record keeps every later
/// field at the same offset. The check is a production invariant: the test
/// that used to own it now only asserts runtime behaviour.
// Layout-pinning struct checked via const size_of/align_of assertions below.
#[allow(dead_code)]
struct PreviousBoolHookOwnership {
    active: bool,
    windows: PendingScope,
    mode_lines: PendingScope,
    garbaged_retry_budget: u8,
    redisplay_windows: HashSet<WindowId>,
    mode_line_windows: HashSet<WindowId>,
    redisplay_frames: HashSet<FrameId>,
    physical_redraw_frames: HashSet<FrameId>,
    redisplay_text: HashSet<BufferId>,
    last_points: HashMap<WindowId, LispCharPos1>,
    frame_window_change: HashSet<FrameId>,
    dimensions: HashMap<WindowId, HookWindowDimensions>,
    old_selected_frame: Option<FrameId>,
    old_selected_window: Option<WindowId>,
    layout_flow: Option<Flow>,
    echo_geometry_window: EchoGeometryState,
    accepted_serial: u64,
}

const _: () = {
    assert!(
        std::mem::size_of::<RedisplayHookOwnership>()
            == std::mem::size_of::<PreviousBoolHookOwnership>()
    );
    assert!(
        std::mem::align_of::<RedisplayHookOwnership>()
            == std::mem::align_of::<PreviousBoolHookOwnership>()
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, active)
            == std::mem::offset_of!(PreviousBoolHookOwnership, active)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, windows)
            == std::mem::offset_of!(PreviousBoolHookOwnership, windows)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, mode_lines)
            == std::mem::offset_of!(PreviousBoolHookOwnership, mode_lines)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, redisplay_windows)
            == std::mem::offset_of!(PreviousBoolHookOwnership, redisplay_windows)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, mode_line_windows)
            == std::mem::offset_of!(PreviousBoolHookOwnership, mode_line_windows)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, redisplay_frames)
            == std::mem::offset_of!(PreviousBoolHookOwnership, redisplay_frames)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, physical_redraw_frames)
            == std::mem::offset_of!(PreviousBoolHookOwnership, physical_redraw_frames)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, redisplay_text)
            == std::mem::offset_of!(PreviousBoolHookOwnership, redisplay_text)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, last_points)
            == std::mem::offset_of!(PreviousBoolHookOwnership, last_points)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, frame_window_change)
            == std::mem::offset_of!(PreviousBoolHookOwnership, frame_window_change)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, dimensions)
            == std::mem::offset_of!(PreviousBoolHookOwnership, dimensions)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, old_selected_frame)
            == std::mem::offset_of!(PreviousBoolHookOwnership, old_selected_frame)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, old_selected_window)
            == std::mem::offset_of!(PreviousBoolHookOwnership, old_selected_window)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, layout_flow)
            == std::mem::offset_of!(PreviousBoolHookOwnership, layout_flow)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, echo_geometry_window)
            == std::mem::offset_of!(PreviousBoolHookOwnership, echo_geometry_window)
    );
    assert!(
        std::mem::offset_of!(RedisplayHookOwnership, accepted_serial)
            == std::mem::offset_of!(PreviousBoolHookOwnership, accepted_serial)
    );
};

impl RedisplayHookOwnership {
    #[doc(hidden)]
    pub fn initial() -> Self {
        Self {
            windows: PendingScope::All,
            ..Self::default()
        }
    }
    #[doc(hidden)]
    pub fn request_physical_redraw(&mut self, frame: FrameId) {
        self.physical_redraw_frames.insert(frame);
    }
    #[inline]
    #[doc(hidden)]
    pub fn take_physical_redraw(&mut self, frame: FrameId) -> bool {
        if self.physical_redraw_frames.is_empty() {
            return false;
        }
        self.physical_redraw_frames.remove(&frame)
    }
    #[doc(hidden)]
    pub fn acknowledge_frame_target(&mut self, frame: FrameId) {
        self.redisplay_frames.remove(&frame);
        self.accepted_serial = self.accepted_serial.wrapping_add(1);
    }
    pub(super) fn release_active_owner(&mut self) {
        self.active = RedisplayActiveOwner::Idle;
    }
    pub(super) fn enter_transaction(&mut self) {
        self.active = RedisplayActiveOwner::RedisplayTransaction;
    }
    pub(super) fn active_transaction_p(&self) -> bool {
        self.active == RedisplayActiveOwner::RedisplayTransaction
    }
}

/// A numeric failure reason local to one exclusively owned display attempt.
/// Independent mutators share no state through this immutable enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedisplayMiniPreparationFailure {
    DidNotConverge,
}

impl Context {
    /// Whether an accepted base can receive native coverage without entering
    /// ordinary redisplay. Unlike RedisplayTransaction's final skip check,
    /// this runs no Lisp, distributes no text marks, and consumes no debt.
    pub fn auxiliary_redisplay_readiness(
        &self,
        base_generation: u64,
    ) -> Result<(), AuxiliaryRedisplayRefusal> {
        use AuxiliaryRedisplayRefusal as Refusal;
        match self.gnu_redisplay_hooks.active {
            RedisplayActiveOwner::Idle => {}
            RedisplayActiveOwner::RedisplayTransaction => {
                return Err(Refusal::RedisplayInProgress);
            }
            RedisplayActiveOwner::CommittedScroll => {
                return Err(Refusal::CommittedScrollInProgress);
            }
        }
        if self.redisplay_hook_flow_pending() {
            return Err(Refusal::DeferredLayoutFlow);
        }
        if self.has_mode_line_display_flow() {
            return Err(Refusal::DeferredModeLineFlow);
        }
        let observed = self.redisplay_generation();
        if observed != base_generation {
            return Err(Refusal::GenerationChanged {
                expected: base_generation,
                observed,
            });
        }
        if self.echo_area_resize_exact_pending {
            return Err(Refusal::ExactEchoResizePending);
        }
        if self.displayed_buffer_changes_unacknowledged() {
            return Err(Refusal::UnacknowledgedBufferChanges);
        }
        let pending = &self.gnu_redisplay_hooks;
        if pending.windows == PendingScope::All {
            return Err(Refusal::PendingWindowScope);
        }
        if pending.mode_lines == PendingScope::All {
            return Err(Refusal::PendingModeLineScope);
        }
        if pending
            .redisplay_frames
            .iter()
            .any(|&frame| self.frames.frame_redisplay_p(frame))
        {
            return Err(Refusal::PendingFrameTargets);
        }
        if !pending.redisplay_windows.is_empty()
            || !pending.mode_line_windows.is_empty()
            || !pending.redisplay_text.is_empty()
        {
            let any_indirect = self.edit.buffers.any_indirect_buffers();
            for (&fid, frame) in &self.frames.frames {
                if !self.frames.frame_redisplay_p(fid) {
                    continue;
                }
                for window in frame
                    .tree
                    .nodes
                    .values()
                    .chain(frame.minibuffer_leaf.as_ref())
                {
                    let wid = window.id();
                    if pending.redisplay_windows.contains(&wid) {
                        return Err(Refusal::PendingWindowTargets);
                    }
                    if pending.mode_line_windows.contains(&wid) {
                        return Err(Refusal::PendingModeLineTargets);
                    }
                    if !pending.redisplay_text.is_empty()
                        && let Some(buffer) = window.buffer_id()
                    {
                        let root = if any_indirect {
                            self.edit.buffers.shared_text_root_id(buffer)
                        } else {
                            Some(buffer)
                        };
                        if root.is_some_and(|root| pending.redisplay_text.contains(&root)) {
                            return Err(Refusal::PendingTextTargets);
                        }
                    }
                }
            }
        }
        // Note: `frame_window_change` is intentionally NOT checked here,
        // matching `RedisplayTransaction::run`'s skip predicate. Accepting
        // a frame whose materialized body height changed sets
        // `frame_window_change` for the NEXT redisplay's window-change
        // hooks without leaving display debt on the accepted frame; any
        // real topology/geometry/buffer change before redisplay is already
        // caught by `redisplay_frames`, `redisplay_windows`, and
        // `last_redisplay_signature`.
        // Likewise, marks owned solely by invisible frames or undisplayed
        // buffers (e.g. `*Messages*` after `bset_update_mode_line`) carry
        // no display debt on visible frames and match `skip_layout`.
        // Note: `physical_redraw_frames` is intentionally NOT checked here,
        // matching `RedisplayTransaction::run`'s skip predicate. It tracks
        // TTY-only physical terminal damage consumed exclusively by
        // `gnu_take_tty_frame_redraw` (`tty_rif.force_redraw()`); GUI frames
        // never drain it, and startup's initial terminal frame can leave an
        // entry in it for the lifetime of a GUI process.
        let Some(previous) = self.last_redisplay_signature.as_ref() else {
            return Err(Refusal::MissingSignature);
        };
        if *previous != self.redisplay_signature() {
            return Err(Refusal::ChangedSignature);
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn gnu_redisplay_hooks_active(&self) -> bool {
        self.gnu_redisplay_hooks.active.is_active()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn gnu_redisplay_hooks_dimensions_empty(&self) -> bool {
        self.gnu_redisplay_hooks.dimensions.is_empty()
    }

    /// Whether no frame-level redisplay mark is pending. The set itself stays
    /// private; `frame_redisplay_pending` answers one frame.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn gnu_redisplay_hooks_redisplay_frames_empty(&self) -> bool {
        self.gnu_redisplay_hooks.redisplay_frames.is_empty()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn gnu_redisplay_hooks_windows_are_all(&self) -> bool {
        self.gnu_redisplay_hooks.windows == PendingScope::All
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn gnu_redisplay_hooks_mode_lines_are_all(&self) -> bool {
        self.gnu_redisplay_hooks.mode_lines == PendingScope::All
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn gnu_redisplay_hooks_accepted_serial(&self) -> u64 {
        self.gnu_redisplay_hooks.accepted_serial
    }

    /// Plain copy of the echo-geometry window. The ownership field stays in this module.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn echo_geometry_window_for_test(&self) -> Option<WindowId> {
        self.gnu_redisplay_hooks.echo_geometry_window.window()
    }

    /// Record that the active echo-area `prepare_minibuffer_geometry` walk
    /// completed purely (no overlays/dynamic props/Lisp callbacks) and fit
    /// without resizing (`start == begv && height <= max_height`).
    #[doc(hidden)]
    pub fn gnu_note_pure_echo_preparation_walk(&mut self) {
        self.gnu_redisplay_hooks
            .echo_geometry_window
            .note_walk_pure();
    }

    /// Clear any cached pure echo-area preparation stamp.
    #[doc(hidden)]
    pub fn gnu_clear_pure_echo_preparation(&mut self) {
        self.gnu_redisplay_hooks
            .echo_geometry_window
            .clear_pure_stamp();
    }

    #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
    #[doc(hidden)]
    pub fn gnu_pure_echo_preparation_hits_for_test(&self) -> usize {
        self.gnu_redisplay_hooks
            .echo_geometry_window
            .pure
            .as_deref()
            .map_or(0, |pure| pure.cache_hits)
    }

    fn build_pure_echo_preparation_stamp(
        &mut self,
        request: RedisplayMiniGeometryRequest,
    ) -> Option<PureEchoPreparationStamp> {
        if !request.is_echo_area() || request.exact || !self.has_current_message() {
            return None;
        }
        let (
            frame_width,
            frame_height,
            root_height_bits,
            char_width_bits,
            char_height_bits,
            device_scale_bits,
            is_graphical,
            window_layout_inputs,
            display_identity,
        ) = {
            let frame = self.frames.get(request.frame)?;
            if frame.garbaged
                || frame.minibuffer_window != Some(request.window)
                || frame.root_window().id() == request.window
            {
                return None;
            }
            (
                frame.width,
                frame.height,
                frame.root_window().bounds().height.to_bits(),
                frame.char_width.to_bits(),
                frame.char_height.to_bits(),
                frame.device_scale_factor.to_bits(),
                frame.effective_window_system().is_some(),
                frame.window_layout_inputs(request.window)?,
                frame.display_identity().clone(),
            )
        };
        let (begv, zv, chars_modified_tick, props_modified_tick, overlay_modified_tick) = {
            let buffer = self.edit.buffers.get(request.buffer)?;
            if !buffer.overlays().is_empty() {
                return None;
            }
            (
                buffer.point_min_char_pos().get(),
                buffer.point_max_char_pos().get(),
                buffer.chars_modified_tick(),
                buffer.props_modified_tick(),
                buffer.overlay_modified_tick(),
            )
        };
        let buf_ref = self.edit.buffers.get(request.buffer);
        if self
            .variable_value_in_buffer(buf_ref, FONTIFICATION_FUNCTIONS.id())
            .is_some_and(|v| v.is_truthy())
        {
            return None;
        }
        static GROW_ONLY: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
        let grow_only = Value::from_sym_id(*GROW_ONLY.get_or_init(|| intern("grow-only")));
        let resize_mini_windows_mode =
            match self.variable_value_in_buffer(buf_ref, RESIZE_MINI_WINDOWS.id()) {
                Some(v) if v.is_nil() => return None,
                Some(v) if v == grow_only => 1u8,
                _ => 2u8,
            };
        let adhoc_scroll = self
            .variable_value_in_buffer(buf_ref, REDISPLAY_ADHOC_SCROLL_IN_RESIZE_MINI_WINDOWS.id())
            .is_none_or(|v| !v.is_nil());
        let max_mini_window_height =
            match self.variable_value_in_buffer(buf_ref, MAX_MINI_WINDOW_HEIGHT.id()) {
                None => (2u8, 0u64),
                Some(v) if v.is_nil() => (2u8, 0u64),
                Some(v) => {
                    if let Some(i) = v.as_fixnum() {
                        (0u8, i as u64)
                    } else if let Some(f) = v.as_float() {
                        (1u8, f.to_bits())
                    } else {
                        return None;
                    }
                }
            };
        let crate::emacs_core::eval::data::layout_input::DisplayVarFingerprint::Cached(
            display_vars_hash,
        ) = self.buffer_display_var_fingerprint(request.buffer)
        else {
            return None;
        };
        let crate::emacs_core::eval::data::layout_input::DisplayVarFingerprint::Cached(
            window_display_table_hash,
        ) = self.window_display_table_fingerprint(request.frame, request.window)
        else {
            return None;
        };
        Some(PureEchoPreparationStamp {
            frame: request.frame,
            window: request.window,
            buffer: request.buffer,
            resize_mini_windows_mode,
            adhoc_scroll,
            max_mini_window_height,
            frame_width,
            frame_height,
            root_height_bits,
            char_width_bits,
            char_height_bits,
            device_scale_bits,
            is_graphical,
            window_layout_inputs,
            begv,
            zv,
            chars_modified_tick,
            props_modified_tick,
            overlay_modified_tick,
            face_change_count: self.face_change_count(),
            fontset_generation: super::display_query_hooks::fontset_generation(),
            body_redisplay: self.body_redisplay_revision(request.window, request.buffer),
            display_vars_hash,
            window_display_table_hash,
            display_identity,
        })
    }

    /// Build a rooted failure for the full minibuffer display-motion producer.
    /// The caller exclusively owns this Context; the Flow owns its Lisp payload
    /// through the existing in-flight root contract and adds no shared cache.
    #[cold]
    #[inline(never)]
    pub fn failed_redisplay_mini_preparation(
        &self,
        reason: RedisplayMiniPreparationFailure,
    ) -> Flow {
        let message = match reason {
            RedisplayMiniPreparationFailure::DidNotConverge => {
                "Minibuffer geometry preparation did not converge"
            }
        };
        neovm_value::error::signal("error", vec![Value::string(message)])
    }

    /// A successful preparatory resize owns the GNU frame geometry/change
    /// flags before window-change hooks; it is not a painted-frame acceptance.
    pub fn gnu_publish_mini_geometry_changed(&mut self, frame: FrameId) {
        adjust_gui_glyph_matrices(self, frame, false);
        // GNU resize_mini_window_apply (window.c:5876–5889) invalidates the
        // whole current frame when redisplay was already pending. Both direct
        // Lisp commits and preparatory commits pass through this publication.
        let was_dirty = self.gnu_redisplay_hooks.redisplay_frames.contains(&frame);
        let is_tty = self
            .frames
            .get(frame)
            .is_some_and(|state| state.effective_window_system().is_none());
        self.gnu_mark_frame_redisplay(frame);
        self.gnu_mark_frame_window_change(frame);
        self.invalidate_redisplay();
        if was_dirty {
            // GNU resize_mini_window_apply (window.c:5884-5885): if
            // `f->redisplay` was already set, garbage the frame too so
            // `redisplay_internal` retries when triggered mid-pass.
            self.set_frame_garbaged(frame);
            if is_tty {
                self.gnu_request_frame_redraw(frame);
            }
        }
    }

    /// Commit resize_mini_window's start without publishing a scroll callback.
    /// This owns disjoint frame/buffer fields under the exclusive Context;
    /// callers cannot split that borrow across frontend APIs.
    pub fn gnu_set_prepared_minibuffer_start(
        &mut self,
        frame: FrameId,
        window: WindowId,
        start: LispCharPos1,
        _source_screen_line_aligned: bool,
    ) {
        if let Some(window) = self
            .frames
            .get_mut(frame)
            .and_then(|frame| frame.find_window_mut(window))
        {
            let mut buffers = neovm_edit::buffer::BufferManagerMut::new(&mut self.edit.buffers);
            crate::emacs_core::eval::data::window_markers::set_window_start_with_marker(
                &mut buffers,
                window,
                start,
            );
            // GNU resize_mini_window writes w->start and start_at_line_beg;
            // it neither invents nor consumes w->force_start. Preserve a
            // caller's explicit forced start until redisplay_window sees it.
        }
    }

    #[doc(hidden)]
    pub fn gnu_prune_dead_owners(&mut self) {
        let state = &mut self.gnu_redisplay_hooks;
        if !state.redisplay_windows.is_empty() {
            state
                .redisplay_windows
                .retain(|window| self.frames.find_window_frame_id(*window).is_some());
        }
        if !state.mode_line_windows.is_empty() {
            state
                .mode_line_windows
                .retain(|window| self.frames.find_window_frame_id(*window).is_some());
        }
        if !state.last_points.is_empty() {
            state
                .last_points
                .retain(|window, _| self.frames.find_window_frame_id(*window).is_some());
        }
        if !state.dimensions.is_empty() {
            state
                .dimensions
                .retain(|window, _| self.frames.find_window_frame_id(*window).is_some());
        }
        if !state.redisplay_frames.is_empty() {
            state
                .redisplay_frames
                .retain(|frame| self.frames.get(*frame).is_some());
        }
        if !state.physical_redraw_frames.is_empty() {
            state
                .physical_redraw_frames
                .retain(|frame| self.frames.get(*frame).is_some());
        }
        if !state.frame_window_change.is_empty() {
            state
                .frame_window_change
                .retain(|frame| self.frames.get(*frame).is_some());
        }
        if !state.redisplay_text.is_empty() {
            state
                .redisplay_text
                .retain(|buffer| self.edit.buffers.get(*buffer).is_some());
        }
    }

    /// GNU grow_mini_window calls Lisp to stage achievable root sizes, then
    /// commits the staged tree together with mini pixels. It is intentionally
    /// fallible: user overrides of the sizing function can nonlocally exit.
    pub fn gnu_apply_prepared_minibuffer_resize(
        &mut self,
        frame: FrameId,
        window: WindowId,
        requested_height: f32,
    ) -> EvalResult {
        self.apply_prepared_minibuffer_resize(frame, window, Px(requested_height))
            .map(|outcome| match outcome {
                PreparedMiniResizeOutcome::Unchanged => Value::NIL,
                PreparedMiniResizeOutcome::Committed => Value::T,
            })
    }

    /// Resize through window.el's achievable root-window policy. The policy
    /// owns recursive child minima, fixed windows and the distribution of
    /// reclaimed space, not just a scalar root cap. Return a typed outcome
    /// only after a live geometry commit or refusal.
    pub fn apply_prepared_minibuffer_resize(
        &mut self,
        frame: FrameId,
        window: WindowId,
        requested_height: Px,
    ) -> Result<PreparedMiniResizeOutcome, Flow> {
        // Before window.el is installed (bare non-bootstrapped layout fixtures),
        // native callers outside a GNU redisplay transaction have only the
        // frame geometry primitive. Never use this fallback after a Lisp error
        // or transfer, or inside a GNU redisplay transaction.
        if !self.gnu_redisplay_transaction_active()
            && !self
                .obarray
                .fboundp("window--resize-root-window-vertically")
        {
            let resize = self.frames.get(frame).and_then(|state| {
                if state.minibuffer_window == Some(window) {
                    state.plan_mini_window_resize(requested_height.get(), f32::MAX)
                } else {
                    None
                }
            });
            if let Some(resize) = resize
                && let Some(state) = self.frames.get_mut(frame)
            {
                crate::emacs_core::eval::lifecycle::apply_mini_window_resize(state, resize);
                return Ok(PreparedMiniResizeOutcome::Committed);
            }
            return Ok(PreparedMiniResizeOutcome::Unchanged);
        }
        let Some(state) = self.frames.get(frame) else {
            return Ok(PreparedMiniResizeOutcome::Unchanged);
        };
        if state.minibuffer_window != Some(window) {
            return Ok(PreparedMiniResizeOutcome::Unchanged);
        }
        let Some(mini) = state.find_window(window) else {
            return Ok(PreparedMiniResizeOutcome::Unchanged);
        };
        let previous = mini.bounds().height.round() as i64;
        let desired = requested_height.get().round() as i64;
        let delta = desired.saturating_sub(previous);
        if delta == 0 {
            return Ok(PreparedMiniResizeOutcome::Unchanged);
        }
        let root = state.root_window().id();
        let grow = self.funcall_general(
            Value::symbol(&WINDOW_RESIZE_ROOT_VERTICALLY),
            vec![Value::make_window(root.0), Value::fixnum(-delta), Value::T],
        )?;
        let Some(grow) = grow.as_fixnum().filter(|grow| *grow != 0) else {
            return Ok(PreparedMiniResizeOutcome::Unchanged);
        };
        // grow_mini_window quietly refuses unachievable staged root sizes.
        // Validate before the public mini commit primitive, whose direct Lisp
        // entry intentionally signals on invalid staged geometry.
        let Some(state) = self.frames.get(frame) else {
            return Ok(PreparedMiniResizeOutcome::Unchanged);
        };
        if !crate::emacs_core::eval::lifecycle::window_resize_check(
            state.tree(),
            state.tree().root_id(),
            neovm_value::display_vocab::SplitDirection::Vertical,
            neovm_edit::emacs_core::display_metrics::WindowBodyCellSize::new(
                state.char_width,
                state.char_height,
            ),
        ) {
            return Ok(PreparedMiniResizeOutcome::Unchanged);
        }
        if let Some(mini) = self
            .frames
            .get_mut(frame)
            .and_then(|frame| frame.find_window_mut(window))
        {
            mini.set_new_pixel(Some(previous.saturating_sub(grow)));
        } else {
            return Ok(PreparedMiniResizeOutcome::Unchanged);
        }
        let committed = super::display_query_hooks::resize_mini_window(
            self,
            vec![Value::make_window(window.0)],
        )?;
        Ok(if committed.is_truthy() {
            PreparedMiniResizeOutcome::Committed
        } else {
            PreparedMiniResizeOutcome::Unchanged
        })
    }

    /// Execute resize_mini_window's mini-only Lisp arm for one selected-mini
    /// or echo request. Callers own the outdated predicate and start reset;
    /// this never scans every visible mini-only frame on idle redisplay.
    pub fn gnu_resize_prepared_mini_frame(&mut self, frame: FrameId) -> EvalResult {
        if !self
            .special_variable_value_by_id(RESIZE_MINI_FRAMES.id())
            .is_some_and(|value| value.is_truthy())
        {
            return Ok(Value::NIL);
        }
        self.dsafe_call(
            false,
            Value::symbol(&WINDOW_RESIZE_MINI_FRAME),
            vec![Value::make_frame(frame.0)],
        )
    }

    /// The mini-only arm does not require glyph motion or a renderer producer.
    /// Exclusive Context ownership keeps its dynamic reads and start commit
    /// local to this mutator; the existing safe call owns Lisp Flow/rooting.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn gnu_prepare_mini_only_without_renderer(
        &mut self,
        frame: FrameId,
        window: WindowId,
    ) -> EvalResult {
        // GNU xdisp.c:13299 checks inhibit before the optional start reset,
        // even when resize-mini-frames itself is nil.
        if self
            .special_variable_value_by_id(INHIBIT_REDISPLAY.id())
            .is_some_and(|value| value.is_truthy())
        {
            return Ok(Value::NIL);
        }
        if self
            .special_variable_value_by_id(REDISPLAY_ADHOC_SCROLL_IN_RESIZE_MINI_WINDOWS.id())
            .is_none_or(|value| value.is_truthy())
        {
            let begin = self
                .frames
                .get(frame)
                .and_then(|frame| frame.find_window(window))
                .and_then(Window::buffer_id)
                .and_then(|buffer| self.edit.buffers.get(buffer))
                .map(|buffer| {
                    LispCharPos1::from_one_based_usize(
                        buffer.point_min_char_pos().get().saturating_add(1),
                    )
                });
            if let Some(begin) = begin {
                self.gnu_set_prepared_minibuffer_start(frame, window, begin, false);
            }
        }
        self.gnu_resize_prepared_mini_frame(frame)
    }

    #[doc(hidden)]
    pub fn gnu_guard_committed_scroll(&mut self) -> CommittedScrollGuard<'_> {
        let previous = self.gnu_redisplay_hooks.active;
        self.gnu_redisplay_hooks.active = if previous.is_active() {
            previous
        } else {
            RedisplayActiveOwner::CommittedScroll
        };
        CommittedScrollGuard {
            eval: self,
            previous,
        }
    }

    #[doc(hidden)]
    pub fn gnu_mark_window_redisplay(&mut self, window: WindowId) {
        self.gnu_redisplay_hooks.redisplay_windows.insert(window);
        if self.gnu_selected_window() != Some(window) {
            self.gnu_redisplay_hooks.windows.raise(PendingScope::Some);
        }
    }

    #[doc(hidden)]
    pub fn gnu_mark_window_mode_line(&mut self, window: WindowId) {
        self.gnu_redisplay_hooks.mode_line_windows.insert(window);
        self.chrome_dirty.mark_window(window);
        self.gnu_mark_window_redisplay(window);
    }

    pub(super) fn has_pending_visible_window_redisplay_marks(&self) -> bool {
        if self.gnu_redisplay_hooks.windows == PendingScope::All
            || self.gnu_redisplay_hooks.mode_lines == PendingScope::All
        {
            return true;
        }
        if self.gnu_redisplay_hooks.redisplay_windows.is_empty()
            && self.gnu_redisplay_hooks.mode_line_windows.is_empty()
        {
            return false;
        }
        for (&id, frame) in &self.frames.frames {
            if !self.frames.frame_redisplay_p(id) {
                continue;
            }
            for window in frame
                .tree
                .nodes
                .values()
                .chain(frame.minibuffer_leaf.as_ref())
            {
                let wid = window.id();
                if self.gnu_redisplay_hooks.redisplay_windows.contains(&wid)
                    || self.gnu_redisplay_hooks.mode_line_windows.contains(&wid)
                {
                    return true;
                }
            }
        }
        false
    }

    #[cfg(test)]
    pub(super) fn clear_all_windows_obligation(&mut self) {
        self.gnu_redisplay_hooks.windows = PendingScope::None;
        self.gnu_redisplay_hooks.mode_lines = PendingScope::None;
    }

    #[doc(hidden)]
    pub fn gnu_mark_frame_redisplay(&mut self, frame: FrameId) {
        if let Some(state) = self.frames.get_mut(frame) {
            state.redisplay_requested = true;
        }
        self.gnu_redisplay_hooks.redisplay_frames.insert(frame);
        self.gnu_redisplay_hooks.windows.raise(PendingScope::Some);
    }

    /// Record that `frame`'s bounded redisplay produced no publishable candidate.
    ///
    /// The enclosing transaction consumes this after callback Flow checks.
    /// It does not increment `accepted_serial`.
    #[doc(hidden)]
    pub fn note_no_safe_handled_frame(&mut self, frame: FrameId) {
        self.no_safe_handled_frame = Some(frame);
    }

    /// Drop the owned request for one exhausted frame and stamp the signature.
    ///
    /// `PendingScope::All` is materialized onto every other live frame before
    /// the broad scope is cleared, so one NoSafe frame does not erase their
    /// demand. `accepted_serial`, echo exact-sizing, and physical redraw stay
    /// untouched.
    fn settle_no_safe_handled_frame(&mut self, frame: FrameId) {
        let owned_windows = self.gnu_window_order(frame);
        self.gnu_redisplay_hooks.redisplay_frames.remove(&frame);
        for window in owned_windows {
            self.gnu_redisplay_hooks.redisplay_windows.remove(&window);
            self.gnu_redisplay_hooks.mode_line_windows.remove(&window);
        }
        let windows_all = self.gnu_redisplay_hooks.windows == PendingScope::All;
        let mode_lines_all = self.gnu_redisplay_hooks.mode_lines == PendingScope::All;
        if windows_all || mode_lines_all {
            for other in self.gnu_frame_order() {
                if other != frame {
                    self.gnu_redisplay_hooks.redisplay_frames.insert(other);
                }
            }
        }
        if windows_all {
            self.gnu_redisplay_hooks.windows = PendingScope::None;
        }
        if mode_lines_all {
            self.gnu_redisplay_hooks.mode_lines = PendingScope::None;
        }
        // A `Some` scope whose sets are empty names no remaining owner.
        // Shared-text marks stay, so this does not clear that demand.
        // Signature recording is owned once at `RedisplayTransaction::run` exit
        // (never per settled pass or on Busy outcomes).
        if self.gnu_redisplay_hooks.redisplay_windows.is_empty()
            && self.gnu_redisplay_hooks.mode_line_windows.is_empty()
            && self.gnu_redisplay_hooks.redisplay_frames.is_empty()
            && self.gnu_redisplay_hooks.redisplay_text.is_empty()
        {
            if self.gnu_redisplay_hooks.windows == PendingScope::Some {
                self.gnu_redisplay_hooks.windows = PendingScope::None;
            }
            if self.gnu_redisplay_hooks.mode_lines == PendingScope::Some {
                self.gnu_redisplay_hooks.mode_lines = PendingScope::None;
            }
        }
    }

    /// Whether a frame-level redisplay request is pending for `frame`
    /// (GNU `fset_redisplay`'s set, src/xdisp.c:879).
    #[doc(hidden)]
    pub fn frame_redisplay_pending(&self, frame: FrameId) -> bool {
        self.gnu_redisplay_hooks.redisplay_frames.contains(&frame)
    }

    /// Forget pending frame-level redisplay requests. Test seam for callers
    /// that must observe one mutation's contribution in isolation.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub fn clear_frame_redisplay_marks(&mut self) {
        self.gnu_redisplay_hooks.redisplay_frames.clear();
    }

    /// Clear pending GNU redisplay obligations for unit fixtures below
    /// `neovm-core` that settle a synthetic accepted frame without running the
    /// command-loop redisplay transaction.
    #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
    #[doc(hidden)]
    pub fn settle_gnu_redisplay_marks_for_test(&mut self) {
        self.gnu_redisplay_hooks.windows = PendingScope::None;
        self.gnu_redisplay_hooks.mode_lines = PendingScope::None;
        self.gnu_redisplay_hooks.redisplay_frames.clear();
        self.gnu_redisplay_hooks.redisplay_windows.clear();
        self.gnu_redisplay_hooks.mode_line_windows.clear();
        self.gnu_redisplay_hooks.redisplay_text.clear();
    }

    /// Accept every visible frame's windows in counter-only test spies that
    /// stand in for the real layout frontend.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn accept_all_frames_for_test(&mut self) {
        let frames: Vec<_> = self
            .frames
            .frame_list()
            .into_iter()
            .filter(|&id| self.frames.frame_redisplay_p(id))
            .collect();
        if frames.is_empty() {
            let all = self.frames.frame_list();
            if all.is_empty() {
                self.gnu_redisplay_hooks.accepted_serial =
                    self.gnu_redisplay_hooks.accepted_serial.wrapping_add(1);
                return;
            }
            for id in all {
                let windows = self.gnu_window_order(id);
                self.note_gnu_frame_display_accepted(id, windows);
            }
            return;
        }
        for id in frames {
            let windows = self.gnu_window_order(id);
            self.note_gnu_frame_display_accepted(id, windows);
        }
    }

    /// FRAME_WINDOW_CHANGE is distinct from fset_redisplay (xdisp.c:879).
    #[doc(hidden)]
    pub fn gnu_mark_frame_window_change(&mut self, frame: FrameId) {
        self.gnu_redisplay_hooks.frame_window_change.insert(frame);
    }

    /// Publish bset_redisplay at mutation time, before Lisp before-change work.
    /// Counting shared text and comparing actual selected BufferId are different
    /// operations in GNU; indirect buffers must not collapse the latter test.
    #[doc(hidden)]
    pub fn gnu_mark_buffer_redisplay(&mut self, buffer: BufferId) {
        let count = self.frames.buffer_window_count(&self.edit.buffers, buffer);
        if count == 0 {
            return;
        }
        if let Some(root) = self.edit.buffers.shared_text_root_id(buffer) {
            self.gnu_redisplay_hooks.redisplay_text.insert(root);
        }
        let selected_buffer = self
            .frames
            .selected_frame()
            .and_then(|frame| frame.selected_window())
            .and_then(Window::buffer_id);
        if count > 1 || selected_buffer != Some(buffer) {
            self.gnu_redisplay_hooks.windows.raise(PendingScope::Some);
        }
    }

    /// bset_update_mode_line marks shared text even for an undisplayed buffer.
    #[doc(hidden)]
    pub fn gnu_mark_buffer_chrome_cache(&mut self, buffer: BufferId) {
        let any_indirect = self.edit.buffers.any_indirect_buffers();
        let target_root = if any_indirect {
            let Some(root) = self.edit.buffers.shared_text_root_id(buffer) else {
                return;
            };
            root
        } else {
            if self.edit.buffers.get(buffer).is_none() {
                return;
            }
            buffer
        };
        for frame in self.frames.frames.values() {
            for window in frame
                .tree
                .nodes
                .values()
                .chain(frame.minibuffer_leaf.as_ref())
            {
                if let Some(shown) = window.buffer_id()
                    && (shown == target_root
                        || (any_indirect
                            && self.edit.buffers.shared_text_root_id(shown) == Some(target_root)))
                {
                    self.chrome_dirty.mark_window(window.id());
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn gnu_mark_buffer_mode_line(&mut self, buffer: BufferId) {
        self.gnu_redisplay_hooks
            .mode_lines
            .raise(PendingScope::Some);
        if let Some(root) = self.edit.buffers.shared_text_root_id(buffer) {
            self.gnu_redisplay_hooks.redisplay_text.insert(root);
        }
        self.gnu_mark_buffer_chrome_cache(buffer);
        self.request_menu_bar_rebuild(MenuBarRebuildReason::UpdateModeLines);
    }

    #[doc(hidden)]
    pub fn gnu_mark_mode_lines_all(&mut self) {
        // Typed all-windows obligation (GNU `!REDISPLAY_SOME_P()`,
        // `src/xdisp.c:14213-14217`): policy-independent so global mode-line
        // setters always disable `needs_no_redisplay(w)` on every window.
        self.gnu_redisplay_hooks.mode_lines.raise(PendingScope::All);
    }

    /// Physical terminal damage is owned until the matching prepared frame is
    /// actually rendered. Hook recording/display acceptance cannot consume it.
    /// Explicit repaint is independent of the experimental hook scope policy.
    pub fn gnu_request_frame_redraw(&mut self, frame: FrameId) {
        self.gnu_redisplay_hooks.request_physical_redraw(frame);
    }

    #[inline]
    pub fn gnu_take_tty_frame_redraw(&mut self, frame: FrameId) -> bool {
        self.gnu_redisplay_hooks.take_physical_redraw(frame)
    }

    /// GNU `try_cursor_movement` refuses while `windows_or_buffers_changed`
    /// or `update_mode_lines` is set (src/xdisp.c:19866-19876).
    pub fn gnu_redisplay_refuses_cursor_movement(&self) -> bool {
        self.gnu_redisplay_hooks.windows != PendingScope::None
            || self.gnu_redisplay_hooks.mode_lines != PendingScope::None
    }

    /// GNU current-matrix query gate: window/buffer changes, independently of
    /// the mode-line-only flag used by try_cursor_movement.
    pub fn gnu_current_matrix_change_pending(&self) -> bool {
        self.gnu_redisplay_hooks.windows != PendingScope::None
    }

    /// True only while the complete GNU transaction owns mini preparation.
    /// A standalone committed-start callback also prevents recursive redisplay,
    /// but it does not own sizing for a later renderer-facing layout attempt.
    #[inline]
    pub fn gnu_redisplay_transaction_active(&self) -> bool {
        self.gnu_redisplay_hooks.active == RedisplayActiveOwner::RedisplayTransaction
    }

    /// True while the GNU redisplay transaction is actively executing. Direct
    /// test calls to frontend helpers outside `redisplay_with_force` observe
    /// `false`.
    #[inline]
    pub fn is_redisplay_pass_active(&self) -> bool {
        self.gnu_redisplay_hooks.active == RedisplayActiveOwner::RedisplayTransaction
    }

    /// Remaining GNU `MAX_GARBAGED_FRAME_RETRIES` budget for the current pass.
    /// Frontend frame loops abort on a garbaged frame only while this is `> 0`;
    /// once `0` (at the cap), they present every remaining frame and clear
    /// `garbaged` on each presented frame (GNU `src/xdisp.c:17971-18003`).
    #[inline]
    pub fn garbaged_retry_budget_remaining(&self) -> usize {
        usize::from(self.gnu_redisplay_hooks.garbaged_retry_budget)
    }

    /// GNU `SET_FRAME_GARBAGED (f)` (`src/frame.h:1173`): marks `f->garbaged`
    /// and raises `fset_redisplay (f)`. If triggered during a redisplay pass,
    /// `redisplay_internal` retries from `retry:` before presenting the frame
    /// (`src/xdisp.c:17971-17973`).
    pub fn set_frame_garbaged(&mut self, frame: FrameId) {
        let mut window_ids = Vec::new();
        if let Some(state) = self.frames.get_mut(frame) {
            state.garbaged = true;
            window_ids = state.window_list();
        }
        // GNU `clear_garbaged_frames` (`src/xdisp.c:13700-13710`) clears the
        // frame's current matrices and calls `fset_redisplay (f)`, so every
        // window on the garbaged frame must re-generate its chrome on the next
        // pass even if an earlier pass in this redisplay already ran layout.
        for window_id in window_ids {
            self.chrome_dirty.mark_window(window_id);
        }
        self.gnu_mark_frame_redisplay(frame);
        self.invalidate_redisplay();
    }

    /// GNU `prepare_menu_bars` (`src/xdisp.c:14265-14294`): whether the first
    /// `gui_consider_frame_title` call site should evaluate `frame-title-format`
    /// for `frame_id` before window layout.
    pub fn prepare_menu_bars_wants_frame_title(&self, frame_id: FrameId) -> bool {
        let Some(frame) = self.frames.get(frame_id) else {
            return false;
        };
        if frame.effective_window_system().is_none() || frame.parent_frame.as_frame_id().is_some() {
            return false;
        }
        let selected_window = frame.selected_window;
        let state = &self.gnu_redisplay_hooks;
        let all_windows =
            state.windows != PendingScope::None || state.mode_lines != PendingScope::None;
        if !all_windows {
            return false;
        }
        let some_windows =
            state.windows != PendingScope::All && state.mode_lines != PendingScope::All;
        if !some_windows {
            return true;
        }
        if state.redisplay_frames.contains(&frame_id)
            || state.redisplay_windows.contains(&selected_window)
            || state.mode_line_windows.contains(&selected_window)
        {
            return true;
        }
        frame
            .find_window(selected_window)
            .and_then(Window::buffer_id)
            .and_then(|buffer| self.edit.buffers.shared_text_root_id(buffer))
            .is_some_and(|root| state.redisplay_text.contains(&root))
    }

    /// GNU `redisplay_window` (`src/xdisp.c:20479-20495`): whether `frame_id`'s
    /// selected window already requires `update_mode_line` before window layout
    /// (for the second `gui_consider_frame_title` call site at `xdisp.c:21496,
    /// 21550`, which also fires when `mode-line-format` is nil).
    pub fn selected_window_wants_mode_line_update(&self, frame_id: FrameId) -> bool {
        let Some(frame) = self.frames.get(frame_id) else {
            return false;
        };
        let selected_window = frame.selected_window;
        if self.chrome_dirty.is_dirty(selected_window) {
            return true;
        }
        let state = &self.gnu_redisplay_hooks;
        state.windows == PendingScope::All
            || state.mode_lines == PendingScope::All
            || state.mode_line_windows.contains(&selected_window)
    }

    /// GNU `redisplay_window` (`src/xdisp.c:17565-17570`, `:20479-20496`):
    /// whether `window_id` on `frame_id` owes a mode-line / chrome refresh in
    /// the active redisplay pass — either via a per-window `w->update_mode_line`
    /// mark or because `update_mode_lines` / `windows_or_buffers_changed` is
    /// nonzero and `needs_no_redisplay(w)` does not skip this window (covering
    /// `redisplay_text`, `redisplay_windows`, `redisplay_frames`, `f->garbaged`,
    /// `f->redisplay`, and moved window point).
    pub fn gnu_window_needs_mode_line_update(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
    ) -> bool {
        if !self.is_redisplay_pass_active() {
            return false;
        }
        let state = &self.gnu_redisplay_hooks;
        if state.mode_line_windows.contains(&window_id) {
            return true;
        }
        (state.windows != PendingScope::None || state.mode_lines != PendingScope::None)
            && !self.gnu_window_needs_no_redisplay(frame_id, window_id)
    }

    /// GNU `needs_no_redisplay` (`src/xdisp.c:14213-14231`, `:17578-17580`,
    /// `:20479-20496`): whether `window_id` on `frame_id` has no pending
    /// redisplay or mode-line mark in the active redisplay pass and may keep
    /// its previous presented matrix and chrome untouched.
    pub fn gnu_window_needs_no_redisplay(&self, frame_id: FrameId, window_id: WindowId) -> bool {
        if !self.is_redisplay_pass_active() {
            return false;
        }
        let Some(frame) = self.frames.get(frame_id) else {
            return false;
        };
        if frame.minibuffer_window == Some(window_id) || frame.redisplay_requested || frame.garbaged
        {
            return false;
        }
        let Some(window) = frame.find_window(window_id) else {
            return false;
        };
        let Some(buffer_id) = window.buffer_id() else {
            return false;
        };
        let state = &self.gnu_redisplay_hooks;
        // GNU `!REDISPLAY_SOME_P ()` (`src/xdisp.c:14213-14231`): whole-frame
        // or all-mode-line obligations visit every window under both policies.
        if state.windows == PendingScope::All || state.mode_lines == PendingScope::All {
            return false;
        }
        // Per-window redisplay/mode-line marks (GNU `w->redisplay` /
        // `w->update_mode_line`) and chrome-dirty flags are policy-independent
        // so window-only mutators like `set-window-cursor-type` always wake
        // their target window under both policies.
        if state.redisplay_windows.contains(&window_id)
            || state.mode_line_windows.contains(&window_id)
            || self.chrome_dirty.is_dirty(window_id)
        {
            return false;
        }
        // GNU `consider_all_windows_p == false` (`xdisp.c:17578-17580`):
        // redisplay enters `just_this_one_p = true` for `selected_window`
        // only, leaving non-selected unmarked windows untouched while still
        // visiting `selected_window` (preserving selected-window in-place
        // display mutations).
        if state.windows == PendingScope::None
            && state.mode_lines == PendingScope::None
            && self.gnu_selected_window() == Some(window_id)
        {
            return false;
        }
        if state.redisplay_frames.contains(&frame_id) {
            return false;
        }
        if self
            .edit
            .buffers
            .shared_text_root_id(buffer_id)
            .is_some_and(|root| state.redisplay_text.contains(&root))
        {
            return false;
        }
        let Some(current_point) = self.gnu_window_point(frame_id, window_id) else {
            return false;
        };
        state.last_points.get(&window_id).copied() == Some(current_point)
    }

    /// Clear `f->garbaged` for a single frame (GNU `src/xdisp.c:18003` after
    /// `update_frame`, and `src/dispnew.c:3241` at the end of `redraw_frame`).
    pub fn clear_frame_garbaged(&mut self, frame: FrameId) {
        if let Some(state) = self.frames.get_mut(frame) {
            state.garbaged = false;
        }
    }

    /// GNU `fset_redisplay (f)` (`src/xdisp.c:879`): marks `f->redisplay`
    /// regardless of hook policy so single-window fast-path retries
    /// (`src/xdisp.c:18054-18067`) observe mid-pass `redraw-frame` /
    /// `redraw-display` / face invalidations in both policies.
    pub fn mark_frame_redisplay_requested(&mut self, frame: FrameId) {
        self.gnu_mark_frame_redisplay(frame);
    }

    /// GNU `FRAME_GARBAGED_P (f)` (`src/frame.h:1171`).
    pub fn frame_garbaged(&self, frame: FrameId) -> bool {
        self.frames.get(frame).is_some_and(|state| state.garbaged)
    }

    /// GNU `frame_redisplay_p (f)` (`src/frame.c:452-491`).
    pub fn frame_redisplay_p(&self, frame: FrameId) -> bool {
        self.frames.frame_redisplay_p(frame)
    }

    /// GNU `clear_garbaged_frames` (`src/xdisp.c:13680-13700`): clears the
    /// `garbaged` flag on every redisplayable frame (`frame_redisplay_p`) and
    /// reports whether any frame was cleared.
    pub fn clear_garbaged_frames(&mut self) -> bool {
        !self.take_garbaged_frames().is_empty()
    }

    /// [`Self::clear_garbaged_frames`], returning the frames it cleared so a
    /// pass that ends Busy or Aborted (it painted nothing) can mark them
    /// garbaged again (C4b-redisplay R4 review N3).
    pub(crate) fn take_garbaged_frames(&mut self) -> Vec<FrameId> {
        if !self
            .frames
            .frames
            .iter()
            .any(|(&id, frame)| frame.garbaged && self.frames.frame_redisplay_p(id))
        {
            return Vec::new();
        }
        let mut cleared = Vec::new();
        let ids = self.frames.frame_list();
        for id in ids {
            if self.frames.frame_redisplay_p(id)
                && let Some(frame) = self.frames.get_mut(id)
                && frame.garbaged
            {
                frame.garbaged = false;
                cleared.push(id);
            }
        }
        cleared
    }

    /// Mark FRAMES garbaged again: the pass that cleared them did not paint.
    pub(crate) fn restore_garbaged_frames(&mut self, frames: &[FrameId]) {
        for &id in frames {
            if let Some(frame) = self.frames.get_mut(id) {
                frame.garbaged = true;
            }
        }
    }

    /// Whether any redisplayable frame currently has `garbaged == true`
    /// (`src/xdisp.c:17971`).
    pub fn any_visible_frame_garbaged(&self) -> bool {
        self.frames
            .frames
            .iter()
            .any(|(&id, frame)| frame.garbaged && self.frames.frame_redisplay_p(id))
    }

    /// Count of frames eligible for redisplay (GNU `number_of_visible_frames`,
    /// `src/xdisp.c:17453-17462, 18158-18167`, gated by `frame_redisplay_p`
    /// so non-top TTY frames and initial frames are excluded).
    pub fn visible_redisplay_frame_count(&self) -> usize {
        self.frames
            .frames
            .keys()
            .filter(|&&id| self.frames.frame_redisplay_p(id))
            .count()
    }

    #[doc(hidden)]
    pub fn gnu_mark_windows_all(&mut self) {
        self.gnu_redisplay_hooks.windows.raise(PendingScope::All);
    }

    /// GNU normal/mark-for-redisplay selection marks old and new windows;
    /// other nonnil NORECORD selections raise SOME without either window mark.
    #[doc(hidden)]
    pub fn gnu_mark_selection(&mut self, old: Option<WindowId>, new: WindowId, mark_windows: bool) {
        if mark_windows {
            if let Some(old) = old {
                self.gnu_mark_window_redisplay(old);
            }
            self.gnu_mark_window_redisplay(new);
        } else {
            self.gnu_redisplay_hooks.windows.raise(PendingScope::Some);
        }
    }

    /// GNU window.c:window_change_record advances public window history and
    /// the hook comparison snapshot together, after callbacks have completed.
    /// Keep the shared boundary for both redisplay policies; neither ordinary
    /// selection nor frame creation may stand in for a completed hook pass.
    #[doc(hidden)]
    pub fn record_redisplay_selection(&mut self) {
        self.gnu_redisplay_hooks.old_selected_frame =
            self.frames.selected_frame().map(|frame| frame.id);
        self.gnu_redisplay_hooks.old_selected_window =
            self.frames.record_selected_window_after_redisplay();
    }

    #[doc(hidden)]
    pub fn gnu_selected_window(&self) -> Option<WindowId> {
        self.frames
            .selected_frame()
            .map(|frame| frame.selected_window)
    }

    /// GNU Vframe_list is newest-created first. FrameIds are monotonic and are
    /// never reused by FrameManager; its HashMap traversal is not frame order.
    #[doc(hidden)]
    pub fn gnu_frame_order(&self) -> Vec<FrameId> {
        let mut frames = self.frames.frame_list();
        frames.sort_unstable_by_key(|frame| std::cmp::Reverse(frame.0));
        frames
    }

    #[doc(hidden)]
    pub fn gnu_window_order(&self, frame: FrameId) -> Vec<WindowId> {
        let Some(frame) = self.frames.get(frame) else {
            return Vec::new();
        };
        let mut windows = frame.window_list();
        if let Some(mini) = frame.minibuffer_leaf.as_ref() {
            if !windows.contains(&mini.id()) {
                windows.push(mini.id());
            }
        }
        windows
    }

    #[doc(hidden)]
    pub fn gnu_window_point(&self, frame: FrameId, window: WindowId) -> Option<LispCharPos1> {
        let frame = self.frames.get(frame)?;
        let window_state = frame.find_window(window)?;
        if self.gnu_selected_window() == Some(window) {
            self.edit
                .buffers
                .get(window_state.buffer_id()?)
                .map(|buffer| buffer.point_lisp_char_pos())
        } else {
            match window_state {
                Window::Leaf { point, .. } => Some(*point),
                _ => None,
            }
        }
    }

    #[doc(hidden)]
    pub fn gnu_pre_targets(&mut self) -> Value {
        let state = &self.gnu_redisplay_hooks;
        if state.windows == PendingScope::All || state.mode_lines == PendingScope::All {
            return Value::T;
        }
        if state.windows == PendingScope::None && state.mode_lines == PendingScope::None {
            return Value::NIL;
        }
        let mut windows = Value::NIL;
        for frame_id in self.gnu_frame_order() {
            for window_id in self.gnu_window_order(frame_id) {
                let Some(window) = self
                    .frames
                    .get(frame_id)
                    .and_then(|frame| frame.find_window(window_id))
                else {
                    continue;
                };
                let Some(buffer) = window.buffer_id() else {
                    continue;
                };
                let state = &self.gnu_redisplay_hooks;
                let dirty = state.redisplay_windows.contains(&window_id)
                    || state.mode_line_windows.contains(&window_id)
                    || state.redisplay_frames.contains(&frame_id)
                    || self
                        .edit
                        .buffers
                        .shared_text_root_id(buffer)
                        .is_some_and(|root| state.redisplay_text.contains(&root))
                    || self.gnu_window_point(frame_id, window_id)
                        != state.last_points.get(&window_id).copied();
                if dirty {
                    windows = Value::cons(Value::make_window(window_id.0), windows);
                }
            }
        }
        windows
    }

    /// Copy shared-text dirty marks before any accurate window clears them.
    #[doc(hidden)]
    pub fn gnu_distribute_text_marks(&mut self) {
        if self.gnu_redisplay_hooks.redisplay_text.is_empty() {
            return;
        }
        let any_indirect = self.edit.buffers.any_indirect_buffers();
        for frame in self.frames.frames.values() {
            for window in frame
                .tree
                .nodes
                .values()
                .chain(frame.minibuffer_leaf.as_ref())
            {
                if let Some(buffer) = window.buffer_id() {
                    let root = if any_indirect {
                        let Some(root) = self.edit.buffers.shared_text_root_id(buffer) else {
                            continue;
                        };
                        root
                    } else {
                        buffer
                    };
                    if self.gnu_redisplay_hooks.redisplay_text.contains(&root) {
                        self.gnu_redisplay_hooks
                            .redisplay_windows
                            .insert(window.id());
                    }
                }
            }
        }
    }

    /// Called only at the layout engine's accepted presentation seal. Queries
    /// and aborted/retried attempts must not acknowledge redisplay ownership.
    pub fn note_gnu_frame_display_accepted(
        &mut self,
        frame: FrameId,
        windows: impl IntoIterator<Item = WindowId>,
    ) {
        self.gnu_distribute_text_marks();
        for window in windows {
            // GNU init_iterator raises FRAME_WINDOW_CHANGE when a completed
            // body differs from the dimensions recorded by the last hook pass.
            // Keep that old record: the next redisplay owns callbacks and the
            // replacement epoch. Queries and failed presentation prepares never
            // reach this accepted-output boundary.
            let body_changed = self
                .frames
                .get(frame)
                .filter(|frame| frame.minibuffer_window != Some(window))
                .and_then(|frame| frame.redisplay_snapshot(window))
                .filter(|snapshot| snapshot.regions_materialized)
                .and_then(|_| {
                    super::display_query_hooks::window_body_dimensions(
                        &self.frames,
                        &self.edit.buffers,
                        frame,
                        window,
                    )
                    .ok()
                })
                .zip(self.gnu_redisplay_hooks.dimensions.get(&window))
                .is_some_and(|((width, height), old)| {
                    width != old.body_width || height != old.body_height
                });
            if body_changed {
                self.gnu_mark_frame_window_change(frame);
            }
            let Some(point) = self.gnu_window_point(frame, window) else {
                continue;
            };
            let root = self
                .frames
                .get(frame)
                .and_then(|frame| frame.find_window(window))
                .and_then(Window::buffer_id)
                .and_then(|buffer| self.edit.buffers.shared_text_root_id(buffer));
            self.gnu_redisplay_hooks.last_points.insert(window, point);
            self.gnu_redisplay_hooks.redisplay_windows.remove(&window);
            self.gnu_redisplay_hooks.mode_line_windows.remove(&window);
            if let Some(root) = root {
                self.gnu_redisplay_hooks.redisplay_text.remove(&root);
            }
        }
        self.gnu_redisplay_hooks.acknowledge_frame_target(frame);
    }

    /// Exceptional transfer out of a unit-return frontend callback. Flow owns
    /// its payload pin; publication precedes aborted layout, and the enclosing
    /// transaction consumes it before recording display success.
    pub fn defer_redisplay_hook_flow(&mut self, flow: Flow) {
        if self.gnu_redisplay_hooks.layout_flow.is_none() {
            self.gnu_redisplay_hooks.layout_flow = Some(flow);
        }
    }

    pub fn redisplay_hook_flow_pending(&self) -> bool {
        self.gnu_redisplay_hooks.layout_flow.is_some()
    }

    #[doc(hidden)]
    pub fn take_deferred_redisplay_layout_flow(&mut self) -> Option<Flow> {
        self.gnu_redisplay_hooks.layout_flow.take()
    }

    /// Drain BOTH deferred display-exit slots (`mode_line_display_flow` and
    /// `gnu_redisplay_hooks.layout_flow`) unconditionally so neither slot can
    /// leak a stale exit into a later command, returning the first present flow.
    #[doc(hidden)]
    pub fn take_deferred_display_flow(&mut self) -> Option<Flow> {
        let mode_line = self.take_mode_line_display_flow();
        let layout = self.take_deferred_redisplay_layout_flow();
        mode_line.or(layout)
    }

    #[doc(hidden)]
    pub fn gnu_mini_geometry_request(&mut self) -> Option<RedisplayMiniGeometryRequest> {
        let selected = self.frames.selected_frame()?;
        let mini = selected.minibuffer_window?;
        let selected_window = self.gnu_selected_window();
        // GNU xdisp.c:17525 permits a cleared echo source only at reader
        // depth zero when the selected window is not a mini window. A live
        // message may still own echo while the reader is active.
        let cleared_echo_allowed = !self.minibuffer_is_active() && selected_window != Some(mini);
        if self.has_current_message()
            || (cleared_echo_allowed
                && self
                    .gnu_redisplay_hooks
                    .echo_geometry_window
                    .window()
                    .is_some())
        {
            let window = if self.has_current_message() {
                mini
            } else {
                self.gnu_redisplay_hooks.echo_geometry_window.window()?
            };
            let frame = self.frames.find_window_frame_id(window)?;
            self.ensure_echo_area_buffers();
            return Some(RedisplayMiniGeometryRequest {
                frame,
                window,
                buffer: self.echo_area_display_buffer()?,
                source: RedisplayMiniGeometrySource::EchoArea,
                exact: self.echo_area_resize_exact_pending,
            });
        }
        // GNU xdisp.c:17548 tests the selected global mini window, without a
        // minibuf_level requirement. A selected mini-only root can therefore
        // need sizing before any reader/echo source has become active.
        let window = selected_window?;
        if window != mini {
            return None;
        }
        let frame = self.frames.find_window_frame_id(window)?;
        let buffer = self.frames.get(frame)?.find_window(window)?.buffer_id()?;
        // GNU window_outdated compares source revisions, not point alone.
        let current =
            crate::emacs_core::eval::hooks_proof::display::redisplay_buffer_layout_inputs(
                self, buffer,
            )?;
        let old = self
            .last_redisplay_signature
            .as_ref()
            .and_then(|signature| signature.frame.as_ref())
            .and_then(|frame| {
                frame
                    .windows
                    .iter()
                    .find(|entry| entry.layout.id.0 == window.0)
            })
            .and_then(|window| window.buffer.as_ref())
            .map(|buffer| &buffer.layout);
        if old == Some(&current) && !self.gnu_redisplay_hooks.redisplay_windows.contains(&window) {
            return None;
        }
        Some(RedisplayMiniGeometryRequest {
            frame,
            window,
            buffer,
            source: RedisplayMiniGeometrySource::ActiveMinibuffer,
            exact: false,
        })
    }

    #[doc(hidden)]
    pub fn gnu_run_pre_redisplay(&mut self) -> EvalResult {
        let Some(function) = self.special_variable_value_by_id(PRE_REDISPLAY_FUNCTION.id()) else {
            return Ok(Value::NIL);
        };
        if !builtins::types::value_is_function(self, function) {
            return Ok(Value::NIL);
        }
        let roots = self.save_specpdl_roots();
        self.push_specpdl_root(function);
        let windows = self.gnu_pre_targets();
        self.push_specpdl_root(windows);
        // GNU `xdisp.c:14258`: `dsafe_calln (true, Vpre_redisplay_function, windows)`
        // binds `inhibit-redisplay` and `inhibit-quit`, catches signals with Qt,
        // and aborts to `top-level` if a nested redisplay advanced `redisplay_counter`.
        let result = self.dsafe_call(true, function, vec![windows]);
        self.restore_specpdl_roots(roots);
        result
    }

    /// GNU `redisplay_window` `force_start` invisible-text skip
    /// (`src/xdisp.c:20778-20799`): when point did not appear on a forced
    /// window start, inspect `(get-char-property PT 'invisible buffer)` against
    /// `buffer`'s `buffer-invisibility-spec`. If `TEXT_PROP_MEANS_INVISIBLE` is
    /// non-zero, return `(next-single-char-property-change PT 'invisible
    /// buffer)` (or `ZV` when that returns `nil`).
    #[doc(hidden)]
    pub fn gnu_force_start_invisible_skip_alt_pt(
        &self,
        buffer: BufferId,
        point_lisp: LispCharPos1,
    ) -> Option<LispCharPos1> {
        let buf = self.edit.buffers.get(buffer)?;
        let begv = buf.point_min_lisp_char_pos();
        let zv = buf.point_max_lisp_char_pos();
        if point_lisp < begv || point_lisp >= zv {
            return None;
        }
        let invisible_sym = Value::symbol(WellKnown::Invisible.id());
        let buffer_val = Value::make_buffer(buffer);
        let pos_val = Value::fixnum(point_lisp.as_i64());
        // Pass the buffer object (NOT a window), matching GNU's
        // `get_char_property_and_overlay (make_fixnum (PT), Qinvisible, Qnil, NULL)`
        // with `current_buffer = w->contents` (`w = NULL`).
        let get_args = [pos_val, invisible_sym, buffer_val];
        let invprop =
            neovm_edit::emacs_core::textprop::builtin_get_char_property_with_window_lookup(
                self.variables(),
                &self.edit.buffers,
                crate::emacs_core::eval::data::window_state::char_property_window_lookup(Some(
                    &self.frames,
                )),
                &get_args,
            )
            .ok()?;
        let spec = self
            .variable_value_in_buffer(Some(buf), WellKnown::BufferInvisibilitySpec.id())
            .unwrap_or(Value::T);
        if !neovm_value::display_vocab::text_prop_means_invisible(invprop, spec).hides_source() {
            return None;
        }
        let next_args = [pos_val, invisible_sym, buffer_val, Value::NIL];
        let next_pos = neovm_edit::emacs_core::textprop::builtin_next_single_char_property_change_in_buffers_with_symbols(
            self.variables(),
            crate::emacs_core::eval::data::window_state::char_property_window_lookup(Some(
                &self.frames,
            )),
            &self.edit.buffers,
            &next_args,
            self.symbol_mode(),
        )
        .ok()
        .and_then(|value| value.as_fixnum())
        .filter(|&n| n >= 1)
        .map(LispCharPos1::new)
        .unwrap_or(zv);
        Some(next_pos)
    }

    /// Run `pre-redisplay-function` for a single window after `force_start`
    /// clamped point into the viewport (GNU `src/xdisp.c:20555, 20871-20891,
    /// 21607-21623`).
    ///
    /// Switches `current_buffer` to `buffer` (so buffer-local
    /// `pre-redisplay-function` in `buffer` is consulted and hooks observe
    /// `(current-buffer) == buffer`), temporarily sets `buffer`'s `PT` to
    /// `point_lisp` when `restore_buffer_point` is true (non-selected window,
    /// or selected window redisplayed while another buffer is current), invokes
    /// `dsafe_calln (true, Vpre_redisplay_function, Fcons (window, Qnil))`, and
    /// restores the prior `current_buffer`.
    ///
    /// When `restore_buffer_point` is true and the hook returns `Ok(dirtied)`,
    /// `buffer`'s temporary `PT` is intentionally left at the clamped position
    /// and the caller receives `Some(ForceStartSavedBufferPoint)` to restore at
    /// the end of this window's redisplay via
    /// [`Self::gnu_restore_force_start_buffer_point`]. On `Err(flow)`, the
    /// saved `opoint` is restored immediately before returning.
    #[doc(hidden)]
    pub fn gnu_run_pre_redisplay_for_force_start_clamp(
        &mut self,
        window: WindowId,
        buffer: BufferId,
        point_lisp: LispCharPos1,
        restore_buffer_point: bool,
    ) -> Result<(bool, Option<ForceStartSavedBufferPoint>), Flow> {
        let old_buffer = self.edit.buffers.current_buffer_id();
        let saved_opoint = if restore_buffer_point {
            self.edit
                .buffers
                .get(buffer)
                .map(|buf| ForceStartSavedBufferPoint {
                    buffer,
                    opoint: buf.point_lisp_char_pos(),
                })
        } else {
            None
        };
        if old_buffer != Some(buffer) && self.set_current_buffer_unrecorded(buffer).is_err() {
            return Ok((false, None));
        }
        if restore_buffer_point {
            if let Some(byte_pos) = self
                .edit
                .buffers
                .get(buffer)
                .map(|buf| buf.lisp_pos_to_emacs_byte_pos(point_lisp))
            {
                let _ = self
                    .buffer_manager_view_mut()
                    .goto_buffer_emacs_byte_pos(buffer, byte_pos);
            }
        }

        let outcome = (|| -> Result<bool, Flow> {
            let Some(function) = self.special_variable_value_by_id(PRE_REDISPLAY_FUNCTION.id())
            else {
                return Ok(false);
            };
            if !builtins::types::value_is_function(self, function) {
                return Ok(false);
            }
            // `gnu_mark_buffer_redisplay` keys `redisplay_text` by the shared
            // text root (so indirect buffers share text-dirty state with their
            // base).
            let text_root = self
                .edit
                .buffers
                .shared_text_root_id(buffer)
                .unwrap_or(buffer);
            self.gnu_redisplay_hooks.redisplay_windows.remove(&window);
            let had_buffer_dirty = self.gnu_redisplay_hooks.redisplay_text.remove(&text_root);
            let prev_windows_scope =
                std::mem::replace(&mut self.gnu_redisplay_hooks.windows, PendingScope::None);
            let window_val = Value::make_window(window.0);
            let windows = Value::cons(window_val, Value::NIL);
            let roots = self.save_specpdl_roots();
            self.push_specpdl_root(function);
            self.push_specpdl_root(windows);
            let result = self.dsafe_call(true, function, vec![windows]);
            self.restore_specpdl_roots(roots);
            let dirtied = self.gnu_redisplay_hooks.redisplay_windows.contains(&window)
                || self.gnu_redisplay_hooks.redisplay_text.contains(&text_root)
                || self.gnu_redisplay_hooks.windows == PendingScope::All;
            self.gnu_redisplay_hooks.windows.raise(prev_windows_scope);
            if had_buffer_dirty {
                self.gnu_redisplay_hooks.redisplay_text.insert(text_root);
            }
            result?;
            Ok(dirtied)
        })();

        if let Some(old_id) = old_buffer
            && self.edit.buffers.current_buffer_id() != Some(old_id)
        {
            let _ = self.set_current_buffer_unrecorded(old_id);
        }
        match outcome {
            Ok(dirtied) => Ok((dirtied, saved_opoint)),
            Err(flow) => {
                if let Some(saved) = saved_opoint {
                    self.gnu_restore_force_start_buffer_point(saved);
                }
                Err(flow)
            }
        }
    }

    /// Restore the saved `opoint` of a window's buffer at the end of that
    /// window's redisplay (`GNU src/xdisp.c:21607-21622`).
    #[doc(hidden)]
    pub fn gnu_restore_force_start_buffer_point(&mut self, saved: ForceStartSavedBufferPoint) {
        if let Some(byte_pos) = self.edit.buffers.get(saved.buffer).map(|buf| {
            let begv = buf.point_min_lisp_char_pos();
            let zv = buf.point_max_lisp_char_pos();
            if saved.opoint < begv {
                buf.point_min_emacs_byte_pos()
            } else if saved.opoint > zv {
                // GNU `src/xdisp.c:21609-21610` writes `TEMP_SET_PT_BOTH (Z, Z_BYTE)`.
                // `goto_buffer_emacs_byte_pos` clamps to `BEGV..=ZV` to uphold
                // Neomacs's buffer-point invariant, so passing
                // `total_emacs_byte_end_pos()` is behaviour-neutral relative to
                // `ZV` under narrowing and equals `Z` when unnarrowed.
                buf.total_emacs_byte_end_pos()
            } else {
                buf.lisp_pos_to_emacs_byte_pos(saved.opoint)
            }
        }) {
            let _ = self
                .buffer_manager_view_mut()
                .goto_buffer_emacs_byte_pos(saved.buffer, byte_pos);
        }
    }

    #[doc(hidden)]
    pub fn redisplay_with_force_flow(&mut self, force: bool) -> EvalResult {
        if let Some(flow) = self.take_deferred_display_flow() {
            return Err(flow);
        }
        // GNU `redisplay_internal` returns at once while any thread's
        // redisplay is in progress (xdisp.c:17369), before
        // `pre-redisplay-function` or any other hook runs. The marker is
        // World-wide and survives the owner's park inside a callback. A
        // display seam another owner's call holds (an echo preparation parked
        // in Lisp) is the same "display busy" state.
        if self.frontend_display_lent_elsewhere() {
            return Ok(Value::NIL);
        }
        let Some(scope) = super::frontend_seams::WorldRedisplayScope::enter(self) else {
            return Ok(Value::NIL);
        };
        scope.context.redisplay_with_force_flow_marked(force)
    }

    fn redisplay_with_force_flow_marked(&mut self, force: bool) -> EvalResult {
        // GNU `redisplay_internal` (`src/xdisp.c:17369-17378`):
        // 1. Return immediately while a redisplay is already in progress.
        // 2. Skip the initial frame while `redisplay-skip-initial-frame` is
        //    non-nil (default t), without running `pre-redisplay-function` or
        //    window-change hooks.
        // 3. Return when `inhibit-redisplay` is non-nil.
        // 4. Return if a frontend callback is currently executing on this
        //    owner (e.g. a nested same-owner redisplay after releasing the
        //    world marker inside a frontend pass). Batch mode with no
        //    `redisplay_fn` still runs hooks when unskipped, matching GNU.
        if self.gnu_redisplay_hooks.active.is_active()
            || !self.input_wait_redisplay_allowed()
            || self
                .special_variable_value_by_id(INHIBIT_REDISPLAY.id())
                .is_some_and(|value| value.is_truthy())
            || self.redisplay_callback_in_progress()
        {
            return Ok(Value::NIL);
        }
        self.run_main_lisp_in_read_char(|ctx| ctx.with_redisplay_transaction(|tx| tx.run(force)))
    }

    /// Run `body` inside an exclusive redisplay transaction scope.
    ///
    /// Normal and `Err(Flow)` exits always flow through `finish`, restoring
    /// native transaction state once and unwinding `specpdl` via
    /// `unbind_to_with_result` (GNU `src/xdisp.c:17403-17415, 18211`).
    /// `Drop` is reachable only on Rust unwind or leak and never runs Lisp.
    pub(super) fn with_redisplay_transaction(
        &mut self,
        body: impl FnOnce(&mut RedisplayTransactionScope<'_>) -> EvalResult,
    ) -> EvalResult {
        #[must_use = "finish the redisplay transaction to propagate Lisp cleanup signals"]
        struct RedisplayTransaction<'a> {
            scope: RedisplayTransactionScope<'a>,
            pass_id: Option<u64>,
            restrictions: Option<neovm_edit::buffer::buffer::OutermostRestrictionResetState>,
            binding_count: Option<usize>,
        }

        impl RedisplayTransaction<'_> {
            fn restore_native_state(&mut self) {
                let Some(pass_id) = self.pass_id.take() else {
                    return;
                };
                self.scope.eval.exit_display_var_fingerprint_memo_raw();
                if self.scope.callback_active {
                    self.scope.callback_active = false;
                    self.scope.eval.set_redisplay_callback_in_progress(false);
                }
                if let Some(callback) = self.scope.callback.take() {
                    self.scope.eval.redisplay_fn = Some(callback);
                }
                if let Some(preparation) = self.scope.preparation.take() {
                    self.scope.eval.redisplay_prepare_fn = Some(preparation);
                }
                if let Some(restrictions) = self.restrictions.take() {
                    self.scope
                        .eval
                        .edit
                        .buffers
                        .restore_outermost_restrictions(restrictions);
                }
                // Only clear the active transaction owner if this transaction's pass
                // token still owns it (B2: an unwinding outer pass after a debugger or
                // recursive-edit abort must not clear a parked worker's live pass).
                self.scope.eval.end_redisplay_transaction_pass(pass_id);
                self.scope.eval.gnu_redisplay_hooks.garbaged_retry_budget = 0;
            }

            fn finish(mut self, result: EvalResult) -> EvalResult {
                self.restore_native_state();
                // Keep `self.binding_count` populated across `unbind_to_with_result`:
                // if a cleanup watcher panics, `Drop` skips `restore_native_state`
                // (`pass_id` is already `None`) and retires the remaining suffix
                // storage-only.
                let result = match self.binding_count {
                    Some(count) => self.scope.eval.unbind_to_with_result(count, result),
                    None => result,
                };
                self.binding_count = None;
                result
            }
        }

        impl Drop for RedisplayTransaction<'_> {
            fn drop(&mut self) {
                self.restore_native_state();
                if let Some(count) = self.binding_count.take() {
                    // Panic or leak recovery only: never evaluate Lisp in Drop.
                    self.scope.eval.discard_specpdl_to(count);
                    if !std::thread::panicking() {
                        crate::emacs_core::eval::record_specpdl_guard_drop_leak(
                            "RedisplayTransaction",
                        );
                    }
                }
            }
        }

        let pass_id = self.begin_redisplay_transaction_pass();
        self.enter_display_var_fingerprint_memo_raw();
        let binding_count = self.specpdl.len();
        let restrictions = self.edit.buffers.reset_outermost_restrictions();
        let mut guard = RedisplayTransaction {
            scope: RedisplayTransactionScope {
                eval: self,
                callback_active: false,
                callback: None,
                preparation: None,
            },
            pass_id: Some(pass_id),
            restrictions: Some(restrictions),
            binding_count: Some(binding_count),
        };
        let result = body(&mut guard.scope);
        guard.finish(result)
    }

    /// Run `body` under a temporary echo/minibuffer display source, matching
    /// GNU `with_echo_area_buffer` (`src/xdisp.c:12963-12998`).
    ///
    /// Normal and `Err(Flow)` exits always run `finish`, unwinding `specpdl`
    /// with `unbind_to_with_result` and restoring window/buffer/roots. `Drop`
    /// is reachable only on Rust unwind or leak and never runs Lisp.
    pub(super) fn with_mini_display_source(
        &mut self,
        request: RedisplayMiniGeometryRequest,
        body: impl FnOnce(&mut Context) -> EvalResult,
    ) -> EvalResult {
        use neovm_value::gc_trace::GcTrace;

        #[must_use = "finish the mini display source scope to propagate Lisp cleanup signals"]
        struct MiniDisplaySource<'a> {
            eval: &'a mut Context,
            request: RedisplayMiniGeometryRequest,
            old_window: Option<(
                BufferId,
                LispCharPos1,
                LispCharPos1,
                LispCharPos1,
                crate::emacs_core::eval::data::window_state::WindowPositionMarkerState,
                bool,
            )>,
            old_buffer: Option<BufferId>,
            old_windows_scope: PendingScope,
            deactivate_mark: Value,
            roots: Option<SpecpdlRootScopeState>,
            binding_count: Option<usize>,
        }

        impl MiniDisplaySource<'_> {
            fn setup_source(&mut self, binding_count: usize) -> Result<(), Flow> {
                self.eval
                    .set_current_buffer_unrecorded(self.request.buffer)?;
                if self.old_window.is_some() {
                    if let Some(window) = self
                        .eval
                        .frames
                        .get_mut(self.request.frame)
                        .and_then(|frame| frame.find_window_mut(self.request.window))
                    {
                        window.reset_mode_line_base();
                        if let Window::Leaf {
                            buffer_id,
                            window_start,
                            point,
                            old_point,
                            position_markers,
                            ..
                        } = window
                        {
                            *buffer_id = self.request.buffer;
                            *window_start = LispCharPos1::ONE;
                            *point = LispCharPos1::ONE;
                            *old_point = LispCharPos1::ONE;
                            // Preserve old marker registrations until unwind. The
                            // saved window snapshot roots those marker objects.
                            *position_markers = crate::emacs_core::eval::data::window_state::WindowPositionMarkerState::Detached;
                        }
                        let mut buffers =
                            neovm_edit::buffer::BufferManagerMut::new(&mut self.eval.edit.buffers);
                        crate::emacs_core::eval::data::window_markers::attach_window_position_markers(
                            &mut buffers,
                            window,
                        );
                    }
                    self.eval.try_specbind_or_unwind_to(
                        binding_count,
                        intern("inhibit-read-only"),
                        Value::T,
                    )?;
                    self.eval.try_specbind_or_unwind_to(
                        binding_count,
                        intern("inhibit-modification-hooks"),
                        Value::T,
                    )?;
                }
                Ok(())
            }

            fn restore_source(&mut self) {
                if let Some((buffer, start, point, old_point, markers, old_force_start)) =
                    self.old_window.take()
                {
                    if let Some(window) = self
                        .eval
                        .frames
                        .get_mut(self.request.frame)
                        .and_then(|frame| frame.find_window_mut(self.request.window))
                    {
                        let mut buffers =
                            neovm_edit::buffer::BufferManagerMut::new(&mut self.eval.edit.buffers);
                        crate::emacs_core::eval::data::window_markers::unchain_window_markers(
                            &mut buffers,
                            window,
                        );
                        window.reset_mode_line_base();
                        if let Window::Leaf {
                            buffer_id,
                            window_start,
                            point: current_point,
                            old_point: current_old_point,
                            position_markers,
                            force_start,
                            ..
                        } = window
                        {
                            *buffer_id = buffer;
                            *window_start = start;
                            *current_point = point;
                            *current_old_point = old_point;
                            *position_markers = markers;
                            *force_start = old_force_start;
                        }
                        crate::emacs_core::eval::data::window_markers::set_window_start_with_marker(
                            &mut buffers,
                            window,
                            start,
                        );
                        crate::emacs_core::eval::data::window_markers::set_window_point_with_marker(
                            &mut buffers,
                            window,
                            point,
                        );
                        crate::emacs_core::eval::data::window_markers::set_window_old_point_with_marker(
                            &mut buffers,
                            window,
                            old_point,
                        );
                    }
                    self.eval.gnu_redisplay_hooks.windows = self.old_windows_scope;
                    self.eval
                        .store_variable_by_name("deactivate-mark", self.deactivate_mark);
                }
                if let Some(buffer) = self.old_buffer.take() {
                    self.eval.restore_current_buffer_if_live(buffer);
                }
            }

            fn finish(mut self, result: EvalResult) -> EvalResult {
                // Keep `self.binding_count` populated across `unbind_to_with_result`
                // so a panicking cleanup watcher still triggers storage-only
                // discard + source/root restoration in `Drop`.
                let result = match self.binding_count {
                    Some(count) => self.eval.unbind_to_with_result(count, result),
                    None => result,
                };
                self.restore_source();
                if let Some(roots) = self.roots.take() {
                    self.eval.restore_specpdl_roots(roots);
                }
                self.binding_count = None;
                result
            }
        }

        impl Drop for MiniDisplaySource<'_> {
            fn drop(&mut self) {
                if let Some(count) = self.binding_count.take() {
                    // Panic or leak recovery only: never evaluate Lisp in Drop.
                    self.eval.discard_specpdl_to(count);
                    self.restore_source();
                    if let Some(roots) = self.roots.take() {
                        self.eval.restore_specpdl_roots(roots);
                    }
                    if !std::thread::panicking() {
                        crate::emacs_core::eval::record_specpdl_guard_drop_leak(
                            "MiniDisplaySource",
                        );
                    }
                }
            }
        }

        let roots = self.save_specpdl_roots();
        let old_buffer = self.edit.buffers.current_buffer_id();
        let old_windows_scope = self.gnu_redisplay_hooks.windows;
        let deactivate_mark = self.eval_symbol("deactivate-mark").unwrap_or(Value::NIL);
        self.push_specpdl_root(deactivate_mark);
        let old_window = if request.source == RedisplayMiniGeometrySource::EchoArea {
            let snapshot = self
                .frames
                .get(request.frame)
                .and_then(|frame| frame.find_window(request.window))
                .cloned();
            if let Some(snapshot) = &snapshot {
                let mut saved_roots = Vec::new();
                snapshot.trace_roots(&mut saved_roots);
                for root in saved_roots {
                    self.push_specpdl_root(root);
                }
            }
            match snapshot {
                Some(Window::Leaf {
                    buffer_id,
                    window_start,
                    point,
                    old_point,
                    position_markers,
                    force_start,
                    ..
                }) => Some((
                    buffer_id,
                    window_start,
                    point,
                    old_point,
                    position_markers,
                    force_start,
                )),
                _ => None,
            }
        } else {
            None
        };
        let binding_count = self.specpdl.len();
        let mut guard = MiniDisplaySource {
            eval: self,
            request,
            old_window,
            old_buffer,
            old_windows_scope,
            deactivate_mark,
            roots: Some(roots),
            binding_count: Some(binding_count),
        };
        let result = (|| -> EvalResult {
            guard.setup_source(binding_count)?;
            body(guard.eval)
        })();
        guard.finish(result)
    }
}

/// Scoped handle passed to `Context::with_redisplay_transaction` callbacks.
/// Cannot be constructed outside that seam and owns no `Drop` or `unbind_to`.
pub(super) struct RedisplayTransactionScope<'a> {
    eval: &'a mut Context,
    callback_active: bool,
    callback: Option<Box<dyn FnMut(&mut Context) -> RedisplayOutcome>>,
    preparation: Option<Box<dyn FnMut(&mut Context, RedisplayMiniGeometryRequest) -> EvalResult>>,
}

impl RedisplayTransactionScope<'_> {
    #[doc(hidden)]
    pub fn run(&mut self, force: bool) -> EvalResult {
        let mut garbaged_frame_retries = 0usize;
        let mut end_of_pass_retries = 0usize;
        let mut retry_pass = false;
        let mut record_signature_at_exit = false;
        loop {
            let visible_frames_before = self.eval.visible_redisplay_frame_count();
            let _ = self.eval.read_host_configure_observations();
            self.eval.do_pending_window_change(true);
            let cleared_garbaged = self.eval.take_garbaged_frames();
            let current_matrices_cleared = !cleared_garbaged.is_empty();
            self.eval.gnu_prune_dead_owners();
            if let Some(buffer) = self.eval.edit.buffers.current_buffer() {
                crate::emacs_core::eval::data::window_markers::sync_all_frames_for_buffer(
                    &mut self.eval.frames,
                    buffer.id(),
                );
            }
            if let Some(frame) = self.eval.frames.selected_frame().map(|frame| frame.id) {
                let mut buffers =
                    neovm_edit::buffer::BufferManagerMut::new(&mut self.eval.edit.buffers);
                super::display_query_hooks::remember_selected_window_point(
                    &mut self.eval.frames,
                    &mut buffers,
                    frame,
                );
            }
            self.eval.gnu_run_pre_redisplay()?;
            // GNU xdisp.c:17494-17499: snapshot `sw = XWINDOW (selected_window)`
            // AFTER `do_pending_window_change` and `prepare_menu_bars`
            // (`pre-redisplay-function`). A selection change made earlier does
            // not cause an end-of-pass retry; one made later does.
            let selected_window_after_pre = self.eval.gnu_selected_window();
            // GNU xdisp.c:17464 consumes font changes before echo/minibuffer
            // preparation and the later window-change hooks (17526–17563).
            prepare_pending_gui_glyph_matrices(self.eval);
            if let Some(request) = self.eval.gnu_mini_geometry_request() {
                let candidate_stamp = if self.eval.redisplay_prepare_fn.is_some()
                    && request.is_echo_area()
                    && !request.exact
                    && self.eval.has_current_message()
                {
                    self.eval.build_pure_echo_preparation_stamp(request)
                } else {
                    None
                };
                if let Some(stamp) = candidate_stamp.as_ref()
                    && self
                        .eval
                        .gnu_redisplay_hooks
                        .echo_geometry_window
                        .matches_stamp(stamp)
                {
                    self.eval
                        .gnu_redisplay_hooks
                        .echo_geometry_window
                        .record_hit();
                    self.eval
                        .gnu_redisplay_hooks
                        .echo_geometry_window
                        .set_window(Some(request.window));
                } else {
                    self.eval
                        .gnu_redisplay_hooks
                        .echo_geometry_window
                        .clear_pure_stamp();
                    self.preparation = self.eval.redisplay_prepare_fn.take();
                    let prep_outcome = if let Some(prepare) = self.preparation.as_mut() {
                        // GNU's selected mini-only branch calls Lisp before the
                        // ordinary mini-window current-buffer switch (xdisp.c:13313).
                        // The producer reads request.buffer explicitly and returns
                        // before row motion in this arm. Echo still owns its source.
                        let mini_only = self
                            .eval
                            .frames
                            .get(request.frame)
                            .is_some_and(|frame| frame.root_window().id() == request.window);
                        let result = if mini_only
                            && request.source == RedisplayMiniGeometrySource::ActiveMinibuffer
                        {
                            prepare(self.eval, request)
                        } else {
                            self.eval
                                .with_mini_display_source(request, |eval| prepare(eval, request))
                        };
                        Some(result)
                    } else if self
                        .eval
                        .frames
                        .get(request.frame)
                        .is_some_and(|frame| frame.root_window().id() == request.window)
                    {
                        // GNU's mini-only branch calls Lisp before window change
                        // hooks and never needs the ordinary minibuffer row walk.
                        // Echo owns a temporary source; the selected-mini branch
                        // leaves current-buffer untouched, as xdisp.c:13313 does.
                        let result = if request.source == RedisplayMiniGeometrySource::EchoArea {
                            self.eval.with_mini_display_source(request, |eval| {
                                eval.gnu_prepare_mini_only_without_renderer(
                                    request.frame,
                                    request.window,
                                )
                            })
                        } else {
                            self.eval.gnu_prepare_mini_only_without_renderer(
                                request.frame,
                                request.window,
                            )
                        };
                        Some(result)
                    } else {
                        None
                    };
                    if let Some(preparation) = self.preparation.take() {
                        self.eval.redisplay_prepare_fn = Some(preparation);
                    }
                    if let Some(result) = prep_outcome {
                        result?;
                        let echo_win = match request.source {
                            RedisplayMiniGeometrySource::EchoArea
                                if self.eval.has_current_message() =>
                            {
                                Some(request.window)
                            }
                            _ => None,
                        };
                        self.eval
                            .gnu_redisplay_hooks
                            .echo_geometry_window
                            .set_window(echo_win);
                        if echo_win.is_some() {
                            self.eval
                                .gnu_redisplay_hooks
                                .echo_geometry_window
                                .finish_walk_and_store(candidate_stamp);
                        }
                    }
                }
            }
            crate::emacs_core::eval::lifecycle::run_redisplay_window_change_hooks(self.eval)?;
            self.eval.gnu_distribute_text_marks();
            let skip_layout = !retry_pass
                && !current_matrices_cleared
                && (!force || display_query_hooks::redisplay_idle_skip_enabled()?)
                && !self.eval.echo_area_resize_exact_pending
                && !self.eval.displayed_buffer_changes_unacknowledged()
                && !self.eval.has_pending_visible_window_redisplay_marks()
                && !self
                    .eval
                    .gnu_redisplay_hooks
                    .redisplay_frames
                    .iter()
                    .any(|&frame| self.eval.frames.frame_redisplay_p(frame))
                && self.eval.gnu_redisplay_hooks.windows != PendingScope::All
                && self.eval.gnu_redisplay_hooks.mode_lines != PendingScope::All
                && self
                    .eval
                    .last_redisplay_signature
                    .as_ref()
                    .is_some_and(|last| last == &self.eval.redisplay_signature());
            if skip_layout {
                // GNU xdisp.c:17761-17765: even on the idle fast-exit path,
                // check mid-pass garbaged frames, pending window changes,
                // visible frame count, and `selected_window != sw`.
                if self.eval.any_visible_frame_garbaged()
                    && garbaged_frame_retries < MAX_GARBAGED_FRAME_RETRIES
                {
                    garbaged_frame_retries += 1;
                    retry_pass = true;
                    continue;
                }
                let visible_frames_changed =
                    self.eval.visible_redisplay_frame_count() != visible_frames_before;
                if visible_frames_changed {
                    self.eval.gnu_mark_windows_all();
                }
                let pending_resize_applied = self
                    .eval
                    .read_host_configure_observations()
                    .changes_geometry()
                    | self.eval.do_pending_window_change(true);
                let selected_window_changed =
                    self.eval.gnu_selected_window() != selected_window_after_pre;
                if (visible_frames_changed || pending_resize_applied || selected_window_changed)
                    && end_of_pass_retries < MAX_END_OF_PASS_RETRIES
                {
                    end_of_pass_retries += 1;
                    retry_pass = true;
                    continue;
                }
                // GNU xdisp.c:18089: when only hidden-buffer `PendingScope::Some`
                // marks were pending (no visible window/frame needed redisplay),
                // settle the `Some` scope back to `None` while preserving any
                // marks still owned by invisible frames.
                if self.eval.gnu_redisplay_hooks.redisplay_windows.is_empty()
                    && self.eval.gnu_redisplay_hooks.mode_line_windows.is_empty()
                    && self.eval.gnu_redisplay_hooks.redisplay_frames.is_empty()
                {
                    if self.eval.gnu_redisplay_hooks.windows == PendingScope::Some {
                        self.eval.gnu_redisplay_hooks.windows = PendingScope::None;
                    }
                    if self.eval.gnu_redisplay_hooks.mode_lines == PendingScope::Some {
                        self.eval.gnu_redisplay_hooks.mode_lines = PendingScope::None;
                    }
                }
                return Ok(Value::NIL);
            }
            super::display_query_hooks::update_auto_hscroll(self.eval);
            self.eval.gnu_distribute_text_marks();
            let accepted_before = self.eval.gnu_redisplay_hooks.accepted_serial;
            let pass_considered_all_windows = current_matrices_cleared
                || self.eval.gnu_redisplay_hooks.windows != PendingScope::None
                || self.eval.gnu_redisplay_hooks.mode_lines != PendingScope::None;
            let selected_frame_before_layout = self.eval.frames.selected_frame().map(|f| f.id);
            if !pass_considered_all_windows
                && let Some(sf) = selected_frame_before_layout
                && let Some(frame) = self.eval.frames.get_mut(sf)
            {
                frame.redisplay_requested = false;
            }
            self.eval.gnu_redisplay_hooks.garbaged_retry_budget =
                MAX_GARBAGED_FRAME_RETRIES.saturating_sub(garbaged_frame_retries) as u8;
            self.callback = self.eval.redisplay_fn.take();
            if self.callback.is_some() {
                // GNU `redisplay_internal` visits the frame's windows and
                // minibuffer/echo area via `set_buffer_internal`
                // (`src/xdisp.c:13102,13330,14434,19255`), hitting
                // `set_buffer_internal_2` (`src/buffer.c:2351`) and clearing
                // `last_known_column_point`. Neomacs lays out windows without
                // switching `current_buffer`, so mirror that invalidation here.
                neovm_edit::emacs_core::indent::invalidate_current_column();
                self.eval.set_redisplay_callback_in_progress(true);
                self.callback_active = true;
            }
            let outcome = self
                .callback
                .as_mut()
                .map_or(RedisplayOutcome::Painted, |callback| callback(self.eval));
            if self.callback_active {
                self.callback_active = false;
                self.eval.set_redisplay_callback_in_progress(false);
            }
            self.eval.gnu_redisplay_hooks.garbaged_retry_budget = 0;
            if let Some(callback) = self.callback.take() {
                self.eval.redisplay_fn = Some(callback);
            }
            // Main's mode-line and layout safe evaluators transfer non-local
            // exits through Context-owned slots. Drain BOTH slots at the same
            // restored transaction boundary before acknowledging a frame.
            if let Some(flow) = self.eval.take_deferred_display_flow() {
                self.eval.no_safe_handled_frame = None;
                return Err(flow);
            }
            if outcome != RedisplayOutcome::Painted {
                // Busy (another owner holds the display) or aborted: end the
                // call like an unaccepted pass, with no retry. The frames this
                // pass un-garbaged were not painted. Clear
                // `last_redisplay_signature` so a multi-frame pass with one
                // no-safe frame and one Busy frame leaves the refused frame
                // owed for the next non-forced redisplay.
                self.eval.restore_garbaged_frames(&cleared_garbaged);
                if let Some(frame) = self.eval.no_safe_handled_frame.take() {
                    self.eval.settle_no_safe_handled_frame(frame);
                }
                *self.eval.last_redisplay_signature = None;
                return Ok(Value::NIL);
            }
            // GNU xdisp.c:17971-17973: if a redisplayable frame became garbaged
            // during the pass (e.g. toolkit toolbar/scrollbar realization or
            // mid-pass resize), jump back to `retry:` BEFORE clearing
            // `windows_or_buffers_changed` / `update_mode_lines`.
            if self.eval.any_visible_frame_garbaged()
                && garbaged_frame_retries < MAX_GARBAGED_FRAME_RETRIES
            {
                self.eval.no_safe_handled_frame = None;
                garbaged_frame_retries += 1;
                retry_pass = true;
                continue;
            }
            // GNU xdisp.c:18054-18067: on the single-window fast path, if a
            // mid-pass hook (e.g. `redraw-frame`, `redraw-display`, or face
            // invalidation) raised `fset_redisplay(sf)`, upgrade to cause 50
            // (`windows_or_buffers_changed = 50`) and retry from `retry:`.
            let sf_redisplay_raised = !pass_considered_all_windows
                && selected_frame_before_layout
                    .and_then(|sf| self.eval.frames.get(sf))
                    .is_some_and(|frame| frame.redisplay_requested);
            if sf_redisplay_raised && end_of_pass_retries < MAX_END_OF_PASS_RETRIES {
                if let Some(sf) = selected_frame_before_layout
                    && let Some(frame) = self.eval.frames.get_mut(sf)
                {
                    frame.redisplay_requested = false;
                }
                self.eval.gnu_mark_windows_all();
                end_of_pass_retries += 1;
                retry_pass = true;
                continue;
            }
            let accepted_this_pass =
                self.eval.gnu_redisplay_hooks.accepted_serial != accepted_before;
            if accepted_this_pass {
                record_signature_at_exit = true;
                self.eval.no_safe_handled_frame = None;
                self.eval.echo_area_resize_exact_pending = false;
                self.eval.gnu_redisplay_hooks.windows = PendingScope::None;
                self.eval.gnu_redisplay_hooks.mode_lines = PendingScope::None;
            } else if let Some(frame) = self.eval.no_safe_handled_frame.take() {
                self.eval.settle_no_safe_handled_frame(frame);
                record_signature_at_exit = true;
            }
            for id in self.eval.frames.frame_list() {
                if self.eval.frames.frame_redisplay_p(id)
                    && let Some(frame) = self.eval.frames.get_mut(id)
                {
                    frame.redisplay_requested = false;
                }
            }
            // GNU xdisp.c:18158-18177: after clearing `windows_or_buffers_changed`,
            // retry if visible frame count changed (cause 52), a pending resize
            // actually changed frame bounds, or `selected_window` changed after
            // `prepare_menu_bars`.
            let visible_frames_changed =
                self.eval.visible_redisplay_frame_count() != visible_frames_before;
            if visible_frames_changed {
                self.eval.gnu_mark_windows_all();
            }
            let pending_resize_applied = self
                .eval
                .read_host_configure_observations()
                .changes_geometry()
                | self.eval.do_pending_window_change(true);
            let selected_window_changed =
                self.eval.gnu_selected_window() != selected_window_after_pre;
            if (visible_frames_changed || pending_resize_applied || selected_window_changed)
                && end_of_pass_retries < MAX_END_OF_PASS_RETRIES
            {
                end_of_pass_retries += 1;
                retry_pass = true;
                continue;
            }
            // Record the signature once per completed call, never per retried
            // pass, so a Busy retry cannot leave the frame skipped, while a
            // pass-1 acceptance followed by a non-accepting or no-safe retry
            // still records exactly once.
            if record_signature_at_exit {
                let signature = self.eval.redisplay_signature();
                self.eval.record_redisplay_signature(signature);
            }
            return Ok(Value::NIL);
        }
    }
}

#[cfg(test)]
#[path = "tests/redisplay_hook_ownership_test.rs"]
mod tests;

/// A committed-start callback may be reached outside the normal redisplay
/// entry. The same private Context guard owns reentry there; its Lisp
/// inhibit-redisplay value remains untouched and Drop restores outer ownership.
/// Its exclusive Context borrow keeps saved ownership local to one mutator;
/// independent contexts never share this mutable guard.
#[doc(hidden)]
pub struct CommittedScrollGuard<'a> {
    pub eval: &'a mut Context,
    previous: RedisplayActiveOwner,
}
impl Drop for CommittedScrollGuard<'_> {
    fn drop(&mut self) {
        self.eval.gnu_redisplay_hooks.active = self.previous;
    }
}

#[doc(hidden)]
pub fn restore_gnu_configuration_hook_default(obarray: &mut Obarray) {
    let id = neovm_value::intern::WellKnown::WindowConfigurationChangeHook.id();
    // A legacy image dumped before the port seeded GNU's initial DEFSYM
    // membership lacks the symbol slot entirely; any present slot (a plain
    // value including an intentional legacy `makunbound`, a forwarder, or a
    // localized cell) is Lisp-owned image state and must survive.
    if obarray.get_by_id(id).is_some() {
        return;
    }
    obarray.define_special_variable("window-configuration-change-hook", Value::NIL);
}

// ---------------------------------------------------------------------------
// Shared named-hook and buffer-context helpers.
//
// These were private to commands/window_hooks/redisplay_gnu.rs while only the
// commands layer ran window hooks.  Stage 5 moves the redisplay-owned scroll
// hook bodies back down to display/xdisp, so the generic helpers live here in
// eval and both layers call them; no display or command path is referenced.
// ---------------------------------------------------------------------------

/// Restores a buffer ID through an exclusive Context borrow. Each mutator owns
/// its saved ID and guard; no Lisp state or mutable cache is shared between them.
#[doc(hidden)]
pub struct BufferContext<'a> {
    pub eval: &'a mut crate::emacs_core::eval::Context,
    pub saved: Option<BufferId>,
}
impl Drop for BufferContext<'_> {
    fn drop(&mut self) {
        if let Some(saved) = self.saved {
            self.eval.restore_current_buffer_if_live(saved);
        }
    }
}

#[doc(hidden)]
pub fn window_buffer_id_in_state(
    eval: &crate::emacs_core::eval::Context,
    frame_id: neovm_value::display_vocab::FrameId,
    window_id: neovm_edit::emacs_core::display_metrics::WindowId,
) -> Option<neovm_edit::buffer::BufferId> {
    eval.frames
        .get(frame_id)
        .and_then(|frame| frame.find_window(window_id))
        .and_then(|window| window.buffer_id())
}

/// GNU Fdefault_value reads outside safe per-function callbacks. Preserve its
/// void-variable/alias errors and live forwarded default storage.
#[doc(hidden)]
pub fn default_hook_value(
    eval: &mut crate::emacs_core::eval::Context,
    symbol: neovm_value::intern::SymId,
) -> EvalResult {
    crate::emacs_core::data::default_value(eval, vec![Value::from_sym_id(symbol)])
}

/// Immutable numeric call policy copied into one exclusive Context hook walk.
/// Independent mutators may use their own copies; it retains no Lisp state.
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum NamedHookCall {
    Ordinary,
    Safe,
}

/// GNU run_hook_with_args traverses the live cons chain and samples defaults
/// at each local t marker. This adds no Lisp cache: the current tail is rooted
/// in the exclusively borrowed evaluator's explicit specpdl root slot.
#[doc(hidden)]
pub fn named_hook_value(
    eval: &mut crate::emacs_core::eval::Context,
    symbol: neovm_value::intern::SymId,
    value: Value,
    args: &[Value],
    inherit: bool,
    mode: NamedHookCall,
) -> EvalResult {
    crate::emacs_core::hook_runtime::with_hook_walk(
        eval,
        || Ok(Value::NIL),
        |eval, authorization| {
            named_hook_value_authorized(eval, symbol, value, args, inherit, mode, authorization)
        },
    )
}

fn named_hook_value_authorized(
    eval: &mut crate::emacs_core::eval::Context,
    symbol: neovm_value::intern::SymId,
    mut value: Value,
    args: &[Value],
    inherit: bool,
    mode: NamedHookCall,
    authorization: &crate::emacs_core::hook_runtime::HookWalkAuthorization<'_>,
) -> EvalResult {
    let roots = eval.save_specpdl_roots();
    let tail = eval.push_specpdl_root_slot(value);
    for arg in args {
        eval.push_specpdl_root(*arg);
    }
    let result = (|| {
        if value.is_nil() {
            return Ok(Value::NIL);
        }
        let single = !value.is_cons()
            || if inherit {
                crate::emacs_core::builtins::value_is_function(eval, value)
            } else {
                value.cons_car() == Value::symbol("lambda")
            };
        if single {
            return named_hook_call(eval, symbol, value, args, mode, authorization);
        }
        while value.is_cons() {
            eval.set_specpdl_root_slot(&tail, value);
            let function = value.cons_car();
            if function == Value::T {
                if inherit {
                    let defaults = default_hook_value(eval, symbol)?;
                    named_hook_value_authorized(
                        eval,
                        symbol,
                        defaults,
                        args,
                        false,
                        mode,
                        authorization,
                    )?;
                }
            } else {
                named_hook_call(eval, symbol, function, args, mode, authorization)?;
            }
            value = value.cons_cdr();
        }
        Ok(Value::NIL)
    })();
    eval.restore_specpdl_roots(roots);
    result
}

fn named_hook_call(
    eval: &mut crate::emacs_core::eval::Context,
    symbol: neovm_value::intern::SymId,
    function: Value,
    args: &[Value],
    mode: NamedHookCall,
    authorization: &crate::emacs_core::hook_runtime::HookWalkAuthorization<'_>,
) -> EvalResult {
    use crate::emacs_core::hook_runtime::HookRuntime;
    match mode {
        NamedHookCall::Ordinary => eval
            .call_hook_callable(function, args, authorization)
            .map(|_| Value::NIL),
        NamedHookCall::Safe => {
            if let Some(signal) =
                hook_runtime::call_safe_hook_callable(eval, function, args, authorization)?
            {
                eval.report_safe_hook_error(symbol, function, &signal)?;
                eval.remove_hook_function_after_error(symbol, function)?;
            }
            Ok(Value::NIL)
        }
    }
}

#[doc(hidden)]
pub fn safe_named_hook(
    eval: &mut crate::emacs_core::eval::Context,
    symbol: neovm_value::intern::SymId,
    args: &[Value],
) -> EvalResult {
    let count = eval.specpdl.len();
    let result = (|| {
        eval.try_specbind_or_unwind_to(
            count,
            neovm_value::intern::intern("inhibit-quit"),
            Value::T,
        )?;
        let value = hook_runtime::hook_value_by_id(eval, symbol).unwrap_or(Value::NIL);
        named_hook_value(eval, symbol, value, args, true, NamedHookCall::Safe)
    })();
    eval.unbind_to_with_result(count, result)
}
