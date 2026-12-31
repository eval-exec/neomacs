//! World-scoped frontend display seams (C4b-redisplay R3).
//!
//! The frontend crate sits above this one, so the evaluator reaches the
//! display through four installed seams: the redisplay callback, the
//! mini/echo geometry preparation, the font driver, and the synchronous
//! window layout query. Before R3 each lived only in the installing
//! `Context`'s field, so a second owner of the same World had no display.
//!
//! The World now owns the one registration of each seam. A `Context` field
//! holds a zero-capture forwarder that lends the World's seam out for one
//! call and puts it back on return or unwind. No `RefCell` borrow spans the
//! call, so a park inside the frontend callback holds nothing. While a seam
//! is lent out, every other forwarder sees it as busy and reports the
//! seam's own "not now" answer (the same model as `EngineSlot::InPass`).
//!
//! The `Context` fields keep their pinned offsets and every existing caller
//! (`redisplay_fn.take()` ... restore, `with_font_driver`, the layout-query
//! take/restore) is unchanged, so a nested call on the same owner still finds
//! its own field taken, exactly as before.
//!
//! Installing a seam replaces the World's registration. If the old seam is
//! lent out at that moment, the replacement wins: each loan carries its own
//! id, and a returning loan whose id no longer names the slot drops the old
//! seam instead of putting it back, even if the replacement is itself lent.
//!
//! Seams are `'static` frontend state with no Lisp edges; the World drops
//! them before it reclaims its heap (`shutdown_world`, `World::drop`).

use super::Context;
use super::font_shape::{FontDriver, GstringShapeOutcome};
use super::redisplay_hooks::RedisplayMiniGeometryRequest;
use crate::emacs_core::eval::data::window_layout_query::{
    LayoutQueryInstallError, MAX_REENTRANT_LAYOUT_QUERY_DEPTH, ReentrantWindowLayoutQueryCallback,
    WindowLayoutQueryAdapter, WindowLayoutQueryOutcome, WindowLayoutQueryScope,
    install_layout_query_adapter,
};
use neovm_edit::emacs_core::display_metrics::WindowId;
use neovm_value::display_vocab::{FrameId, GlyphTextMetrics};
use neovm_value::error::EvalResult;
use neovm_value::value::Value;

use std::cell::RefCell;
use std::rc::Rc;

/// What one redisplay seam call did. Readers record the displayed state
/// (the redisplay signature, the exact echo-resize flag) only for `Painted`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedisplayOutcome {
    /// The frontend laid out and published (or had nothing it must show).
    Painted,
    /// The display is held by another owner's pass, query or seam call:
    /// nothing was laid out; the state stays due for the next redisplay.
    Busy,
    /// A pending mode-line non-local exit (the Context's mode-line flow
    /// slot) stopped the pass before it published. An attempt the layout
    /// engine aborts without such a flow (`FrameLayoutInnerOutcome::Aborted`)
    /// is not distinguished and reports `Painted`, as before R4.
    Aborted,
}

/// Whether a frontend redisplay or mini-geometry preparation pass is authorized
/// to acquire a nested same-thread layout engine while an outer pass or query
/// is parked on the same OS thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RedisplayPassReentry {
    /// Normal outermost pass or non-released context: must own the primary engine.
    #[default]
    PrimaryOnly,
    /// Explicitly inside a nested same-owner pass authorized by
    /// `recursive_edit_1` or `call_debugger` (`release_world_redisplay_marker`).
    AllowSameThreadNested,
}

/// Shared, compile-time re-entrant frontend redisplay callback.
pub type RedisplayCallback = Rc<dyn Fn(&mut Context) -> RedisplayOutcome>;

/// Wrap a callback that always paints (tests, frontends with no busy state).
///
/// Wraps `FnMut` callbacks in a `RefCell` so existing test closures keep
/// working unchanged; if an `FnMut` closure re-enters itself without interior
/// mutability it reports `RedisplayOutcome::Busy` rather than panicking.
#[doc(hidden)]
pub fn redisplay_painting(paint: impl FnMut(&mut Context) + 'static) -> RedisplayCallback {
    let paint = RefCell::new(paint);
    Rc::new(move |context| {
        let Ok(mut f) = paint.try_borrow_mut() else {
            return RedisplayOutcome::Busy;
        };
        f(context);
        RedisplayOutcome::Painted
    })
}
type RedisplayPrepareCallback =
    Box<dyn FnMut(&mut Context, RedisplayMiniGeometryRequest) -> EvalResult>;

/// Identity of one loan. Every lend mints a fresh id, so a loan returning
/// after its seam was re-registered (and possibly lent again) can tell the
/// slot is no longer its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoanId(u64);

/// One World registration of a frontend seam.
enum Seam<T> {
    /// No frontend installed this seam (batch mode).
    Absent,
    /// Installed and available to the next forwarder call.
    Ready(T),
    /// Lent to the forwarder call holding this loan id.
    Lent(LoanId),
}

impl<T> Default for Seam<T> {
    fn default() -> Self {
        Self::Absent
    }
}

impl<T> Seam<T> {
    fn is_installed(&self) -> bool {
        !matches!(self, Self::Absent)
    }
}

/// Active owner currently inside a [`RedisplaySeam::Installed`] invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveSeamOwner {
    owner: u64,
    depth: u32,
}

/// Re-entrant World registration for the frontend redisplay callback.
///
/// Unlike [`Seam`], this holds a shared `Rc<dyn Fn(...)>` so a released
/// same-owner nested pass (`recursive_edit_1` / `call_debugger`) can invoke
/// the frontend callback while an outer pass is parked on the stack, while
/// any *other* owner sees `RedisplayOutcome::Busy` and re-registration during
/// an active call cleanly supersedes the old registration via `registration_id`.
#[derive(Default)]
enum RedisplaySeam {
    #[default]
    Absent,
    Installed {
        registration_id: u64,
        callback: RedisplayCallback,
        active: Option<ActiveSeamOwner>,
    },
}

impl RedisplaySeam {
    fn is_installed(&self) -> bool {
        !matches!(self, Self::Absent)
    }

    fn is_active_for_other_owner(&self, owner: u64) -> bool {
        matches!(
            self,
            Self::Installed {
                active: Some(ActiveSeamOwner { owner: holder, .. }),
                ..
            } if *holder != owner
        )
    }
}

/// Re-entrancy state of the active frontend `redisplay_fn` callback stack.
///
/// Mirrors GNU's separation between `redisplaying_p` (cleared by
/// `recursive_edit_1` at `keyboard.c:739` and `call_debugger` at `eval.c:305`)
/// and the physical Rust call stack of frontend layout callbacks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RedisplayCallbackState {
    /// No frontend redisplay callback is currently on the Rust call stack.
    #[default]
    Idle,
    /// `depth` frontend callbacks are on the stack and the innermost pass has
    /// NOT been released by `recursive_edit_1` / `call_debugger`.
    Active { owner: u64, depth: u32 },
    /// `depth` outer frontend callbacks remain parked on the stack, but
    /// `recursive_edit_1` or `call_debugger` explicitly released
    /// `redisplaying_p` for `owner`, permitting nested same-owner redisplay.
    ReleasedForNested { owner: u64, depth: u32 },
}

impl RedisplayCallbackState {
    #[cfg(test)]
    fn is_active(self) -> bool {
        matches!(self, Self::Active { .. })
    }

    fn blocks_owner(self, owner: u64) -> bool {
        match self {
            Self::Idle => false,
            Self::Active { .. } => true,
            Self::ReleasedForNested { owner: holder, .. } => holder != owner,
        }
    }

    fn release_for_owner(&mut self, owner: u64) {
        if let Self::Active {
            owner: holder,
            depth,
        } = *self
            && holder == owner
        {
            *self = Self::ReleasedForNested { owner, depth };
        }
    }
}

/// Re-entrant World registration for the frontend synchronous layout-query
/// callback.
///
/// Mirrors [`RedisplaySeam`]: holds a shared `Rc<dyn Fn(...)>` so nested
/// callbacks on the SAME owner (e.g. timers, `fontification-functions`,
/// mode-line `:eval`, or `display (when ...)` re-entering `window-end`,
/// `pos-visible-in-window-p`, `window-text-pixel-size`, or `count-screen-lines`)
/// execute cleanly on disjoint pooled query engines up to
/// [`MAX_REENTRANT_LAYOUT_QUERY_DEPTH`], while any *other* owner sees
/// `WindowLayoutQueryOutcome::LayoutBusy`.
#[derive(Default)]
enum LayoutQuerySeam {
    #[default]
    Absent,
    Installed {
        registration_id: u64,
        callback: ReentrantWindowLayoutQueryCallback,
        active: Option<ActiveSeamOwner>,
    },
}

impl LayoutQuerySeam {
    fn is_installed(&self) -> bool {
        !matches!(self, Self::Absent)
    }
}

/// The World's frontend seam registry. Held in a cold `RefCell` on the World
/// and borrowed only inside [`lend`], [`register`], [`installed`],
/// [`SeamLoan::drop`], [`RedisplayCallGuard::drop`], [`LayoutQueryCallGuard::drop`],
/// and [`WorldRedisplayScope`]; a seam is never dropped while the cell is borrowed.
#[derive(Default)]
pub(crate) struct FrontendSeams {
    redisplay: RedisplaySeam,
    prepare: Seam<RedisplayPrepareCallback>,
    font_driver: Seam<Box<dyn FontDriver>>,
    layout_query: LayoutQuerySeam,
    /// The last loan / registration id minted for this World.
    last_loan: u64,
    /// GNU's global `redisplaying_p` (xdisp.c:1069, set at :17405 and cleared
    /// by `unwind_redisplay` at :18264) for the owners of one World: the
    /// `context_instance_id` of the owner whose redisplay is in progress,
    /// including while that owner is parked in a redisplay callback.
    redisplaying: Option<u64>,
    /// GNU's global `redisplay_counter` (xdisp.c:3094, incremented at :17399):
    /// advances on every entered redisplay transaction so `call_debugger`
    /// (eval.c:326-330) and `dsafe__call` (xdisp.c:3132-3136) detect nested
    /// redisplays and abort the interrupted outer pass to `top-level`.
    redisplay_counter: u64,
    /// Pass token of the currently active `RedisplayTransaction`, cleared on
    /// `release_world_redisplay_marker` or when the owning transaction drops.
    /// Prevents an unwinding outer pass from clobbering another owner's live
    /// `RedisplayTransaction` active state across a green-thread park.
    active_transaction_pass: Option<u64>,
    /// Re-entrancy state of the frontend `redisplay_fn` callback stack.
    callback_state: RedisplayCallbackState,
    /// Active nested `recursive_edit_1` / `call_debugger` release scopes
    /// tracked per owner (`context_instance_id`). Authorizes same-thread nested
    /// `LayoutEngine` leasing even when the outer holder is a synchronous
    /// layout query (`window-end`) rather than an outer redisplay callback,
    /// and stays accurate even when green owners exit out of entry order.
    nested_engine_releases: Vec<ActiveSeamOwner>,
}

impl FrontendSeams {
    fn mint_loan(&mut self) -> LoanId {
        self.last_loan += 1;
        LoanId(self.last_loan)
    }

    fn enter_nested_engine_release(&mut self, owner: u64) {
        if let Some(entry) = self
            .nested_engine_releases
            .iter_mut()
            .find(|entry| entry.owner == owner)
        {
            entry.depth = entry.depth.saturating_add(1);
        } else {
            self.nested_engine_releases
                .push(ActiveSeamOwner { owner, depth: 1 });
        }
    }

    fn leave_nested_engine_release(&mut self, owner: u64) {
        if let Some(index) = self
            .nested_engine_releases
            .iter()
            .position(|entry| entry.owner == owner)
        {
            let depth = self.nested_engine_releases[index].depth.saturating_sub(1);
            if depth == 0 {
                self.nested_engine_releases.swap_remove(index);
            } else {
                self.nested_engine_releases[index].depth = depth;
            }
        }
    }

    fn has_nested_engine_release(&self, owner: u64) -> bool {
        self.nested_engine_releases
            .iter()
            .any(|entry| entry.owner == owner && entry.depth > 0)
    }
}

/// How a redisplay entry relates to the World's redisplay in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RedisplayEntry {
    /// No redisplay is in progress; this owner now holds the marker.
    Outermost,
    /// This owner's own redisplay is in progress (a hook re-entered it).
    Nested,
    /// Another owner's redisplay is in progress: GNU's `redisplaying_p`
    /// early return (xdisp.c:17369), before any hook runs.
    OtherOwner,
}

type Select<T> = fn(&mut FrontendSeams) -> &mut Seam<T>;

fn prepare(seams: &mut FrontendSeams) -> &mut Seam<RedisplayPrepareCallback> {
    &mut seams.prepare
}

fn font_driver(seams: &mut FrontendSeams) -> &mut Seam<Box<dyn FontDriver>> {
    &mut seams.font_driver
}

/// A seam lent out of the World for one call. Dropping the loan puts the
/// seam back only if the slot still holds this loan's id; a seam re-registered
/// while the loan was out (and perhaps lent again) wins.
#[must_use]
struct SeamLoan<'context, T> {
    context: &'context mut Context,
    select: Select<T>,
    id: LoanId,
    seam: Option<T>,
}

impl<T> Drop for SeamLoan<'_, T> {
    fn drop(&mut self) {
        let Some(seam) = self.seam.take() else {
            return;
        };
        let superseded = {
            let mut seams = self.context.world_lease().frontend_seams().borrow_mut();
            let slot = (self.select)(&mut seams);
            match slot {
                Seam::Lent(id) if *id == self.id => {
                    *slot = Seam::Ready(seam);
                    None
                }
                Seam::Absent | Seam::Ready(_) | Seam::Lent(_) => Some(seam),
            }
        };
        // The superseded seam's own Drop may reach the registry: drop it only
        // after the World borrow ends.
        drop(superseded);
    }
}

static_assertions::assert_not_impl_any!(SeamLoan<'static, RedisplayCallback>: Send, Sync);

/// Lend the selected seam to `call`. `None` when the seam is absent or
/// already lent (busy).
fn lend<T, R>(
    context: &mut Context,
    select: Select<T>,
    call: impl FnOnce(&mut Context, &mut T) -> R,
) -> Option<R> {
    let (id, seam) = {
        let mut seams = context.world_lease().frontend_seams().borrow_mut();
        if !matches!(select(&mut seams), Seam::Ready(_)) {
            return None;
        }
        let id = seams.mint_loan();
        let Seam::Ready(seam) = std::mem::replace(select(&mut seams), Seam::Lent(id)) else {
            unreachable!("the slot was Ready under this borrow");
        };
        (id, seam)
    };
    let mut loan = SeamLoan {
        context,
        select,
        id,
        seam: Some(seam),
    };
    let seam = loan.seam.as_mut()?;
    Some(call(loan.context, seam))
}

/// Store `seam` as the World's registration, returning the replaced seam so
/// the caller drops it outside the borrow.
fn register<T>(context: &Context, select: Select<T>, seam: T) -> Seam<T> {
    let mut seams = context.world_lease().frontend_seams().borrow_mut();
    std::mem::replace(select(&mut seams), Seam::Ready(seam))
}

fn installed(context: &Context, probe: fn(&FrontendSeams) -> bool) -> bool {
    probe(&context.world_lease().frontend_seams().borrow())
}

/// RAII guard for one active invocation of [`RedisplaySeam::Installed`].
/// Decrements `active.depth` (and clears `active` at 0) on normal return or
/// unwind, ignoring any newer registration that superseded `registration_id`.
#[must_use]
struct RedisplayCallGuard<'context> {
    context: &'context mut Context,
    registration_id: u64,
    owner: u64,
}

impl Drop for RedisplayCallGuard<'_> {
    fn drop(&mut self) {
        let mut seams = self.context.world_lease().frontend_seams().borrow_mut();
        if let RedisplaySeam::Installed {
            registration_id,
            active,
            ..
        } = &mut seams.redisplay
            && *registration_id == self.registration_id
            && let Some(current) = active.as_mut()
            && current.owner == self.owner
        {
            if current.depth <= 1 {
                *active = None;
            } else {
                current.depth -= 1;
            }
        }
    }
}

fn invoke_world_redisplay(context: &mut Context) -> RedisplayOutcome {
    let owner = context.context_instance_id();
    let (registration_id, callback) = {
        let mut seams = context.world_lease().frontend_seams().borrow_mut();
        match &mut seams.redisplay {
            RedisplaySeam::Absent => return RedisplayOutcome::Busy,
            RedisplaySeam::Installed {
                registration_id,
                callback,
                active,
            } => {
                match active {
                    Some(current) if current.owner != owner => return RedisplayOutcome::Busy,
                    Some(current) => current.depth += 1,
                    None => *active = Some(ActiveSeamOwner { owner, depth: 1 }),
                }
                (*registration_id, Rc::clone(callback))
            }
        }
    };
    let guard = RedisplayCallGuard {
        context,
        registration_id,
        owner,
    };
    callback(guard.context)
}

fn register_world_redisplay(context: &Context, callback: RedisplayCallback) -> RedisplaySeam {
    let mut seams = context.world_lease().frontend_seams().borrow_mut();
    let registration_id = seams.mint_loan().0;
    std::mem::replace(
        &mut seams.redisplay,
        RedisplaySeam::Installed {
            registration_id,
            callback,
            active: None,
        },
    )
}

fn redisplay_forwarder() -> RedisplayCallback {
    Rc::new(invoke_world_redisplay)
}

fn prepare_forwarder() -> RedisplayPrepareCallback {
    Box::new(|context: &mut Context, request| {
        // Busy: another owner is preparing; keep the committed geometry.
        lend(context, prepare, |context, callback| {
            callback(context, request)
        })
        .unwrap_or(Ok(Value::NIL))
    })
}

/// RAII guard for one active invocation of [`LayoutQuerySeam::Installed`].
/// Decrements `active.depth` (and clears `active` at 0) on normal return or
/// unwind, ignoring any newer registration that superseded `registration_id`.
#[must_use]
struct LayoutQueryCallGuard<'context> {
    context: &'context mut Context,
    registration_id: u64,
    owner: u64,
}

impl Drop for LayoutQueryCallGuard<'_> {
    fn drop(&mut self) {
        let mut seams = self.context.world_lease().frontend_seams().borrow_mut();
        if let LayoutQuerySeam::Installed {
            registration_id,
            active,
            ..
        } = &mut seams.layout_query
            && *registration_id == self.registration_id
            && let Some(current) = active.as_mut()
            && current.owner == self.owner
        {
            if current.depth <= 1 {
                *active = None;
            } else {
                current.depth -= 1;
            }
        }
    }
}

fn invoke_world_layout_query(
    context: &mut Context,
    frame_id: FrameId,
    window_id: WindowId,
    scope: WindowLayoutQueryScope,
) -> WindowLayoutQueryOutcome {
    let owner = context.context_instance_id();
    let (registration_id, callback) = {
        let mut seams = context.world_lease().frontend_seams().borrow_mut();
        match &mut seams.layout_query {
            LayoutQuerySeam::Absent => return WindowLayoutQueryOutcome::LayoutBusy,
            LayoutQuerySeam::Installed {
                registration_id,
                callback,
                active,
            } => {
                match active {
                    Some(current) if current.owner != owner => {
                        return WindowLayoutQueryOutcome::LayoutBusy;
                    }
                    Some(current) if current.depth >= MAX_REENTRANT_LAYOUT_QUERY_DEPTH => {
                        return WindowLayoutQueryOutcome::LayoutBusy;
                    }
                    Some(current) => current.depth += 1,
                    None => *active = Some(ActiveSeamOwner { owner, depth: 1 }),
                }
                (*registration_id, Rc::clone(callback))
            }
        }
    };
    let guard = LayoutQueryCallGuard {
        context,
        registration_id,
        owner,
    };
    callback(guard.context, frame_id, window_id, scope)
}

fn register_world_layout_query(
    context: &Context,
    callback: ReentrantWindowLayoutQueryCallback,
) -> LayoutQuerySeam {
    let mut seams = context.world_lease().frontend_seams().borrow_mut();
    let registration_id = seams.mint_loan().0;
    std::mem::replace(
        &mut seams.layout_query,
        LayoutQuerySeam::Installed {
            registration_id,
            callback,
            active: None,
        },
    )
}

fn layout_query_forwarder() -> ReentrantWindowLayoutQueryCallback {
    Rc::new(invoke_world_layout_query)
}

/// The per-owner font driver: a zero-sized forwarder to the World's driver.
/// A busy driver answers like a driver that cannot serve the request.
struct FontDriverForwarder;

impl FontDriver for FontDriverForwarder {
    fn shape_gstring(
        &mut self,
        eval: &mut Context,
        gstring: Value,
        direction: Value,
    ) -> GstringShapeOutcome {
        lend(eval, font_driver, |eval, driver| {
            driver.shape_gstring(eval, gstring, direction)
        })
        .unwrap_or(GstringShapeOutcome::NotShapable)
    }

    fn glyph_text_metrics(
        &mut self,
        eval: &mut Context,
        font: Value,
        ch: u32,
    ) -> Option<GlyphTextMetrics> {
        lend(eval, font_driver, |eval, driver| {
            driver.glyph_text_metrics(eval, font, ch)
        })
        .flatten()
    }

    fn realized_fontset(
        &mut self,
        eval: &mut Context,
        frame_id: FrameId,
        window_id: WindowId,
        lisp_pos: i64,
    ) -> Option<super::font_shape::RealizedFaceRef> {
        lend(eval, font_driver, |eval, driver| {
            driver.realized_fontset(eval, frame_id, window_id, lisp_pos)
        })
        .flatten()
    }

    fn opened_fontset_fonts(
        &mut self,
        eval: &mut Context,
        frame_id: FrameId,
    ) -> Vec<super::data::fontset_state::OpenedFontsetFonts> {
        lend(eval, font_driver, |eval, driver| {
            driver.opened_fontset_fonts(eval, frame_id)
        })
        .unwrap_or_default()
    }
}

/// The World redisplay marker held by one owner's outermost redisplay.
/// Dropping it clears the marker on return or unwind (GNU `unwind_redisplay`).
#[must_use]
pub(crate) struct WorldRedisplayScope<'context> {
    pub(crate) context: &'context mut Context,
    entry: RedisplayEntry,
}

impl<'context> WorldRedisplayScope<'context> {
    /// Enter a redisplay on CONTEXT. `None` when another owner's redisplay
    /// is in progress.
    pub(crate) fn enter(context: &'context mut Context) -> Option<Self> {
        let owner = context.context_instance_id();
        let entry = {
            let mut seams = context.world_lease().frontend_seams().borrow_mut();
            match seams.redisplaying {
                None => {
                    seams.redisplaying = Some(owner);
                    RedisplayEntry::Outermost
                }
                Some(current) if current == owner => RedisplayEntry::Nested,
                Some(_) => RedisplayEntry::OtherOwner,
            }
        };
        (entry != RedisplayEntry::OtherOwner).then_some(Self { context, entry })
    }
}

impl Drop for WorldRedisplayScope<'_> {
    fn drop(&mut self) {
        if self.entry == RedisplayEntry::Outermost {
            let owner = self.context.context_instance_id();
            let mut seams = self.context.world_lease().frontend_seams().borrow_mut();
            // A recursive edit or the debugger may have released the marker
            // (GNU keyboard.c:739, eval.c:305), and another owner may hold it
            // now: clear only our own.
            if seams.redisplaying == Some(owner) {
                seams.redisplaying = None;
            }
        }
    }
}

/// Test-support count of redisplay-signature writes: the "displayed state"
/// record must be written once per redisplay call, never per retried pass
/// (C4b-redisplay R4). Process-global; nextest runs one row per process.
#[cfg(any(test, feature = "test-support"))]
static REDISPLAY_SIGNATURE_WRITES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Signature writes since the last [`reset_redisplay_signature_writes_for_test`].
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn redisplay_signature_writes_for_test() -> u64 {
    REDISPLAY_SIGNATURE_WRITES.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn reset_redisplay_signature_writes_for_test() {
    REDISPLAY_SIGNATURE_WRITES.store(0, std::sync::atomic::Ordering::SeqCst);
}

impl Context {
    /// Record SIGNATURE as the displayed state (the only writer of
    /// `last_redisplay_signature`).
    pub(super) fn record_redisplay_signature(&mut self, signature: super::RedisplaySignature) {
        #[cfg(any(test, feature = "test-support"))]
        REDISPLAY_SIGNATURE_WRITES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *self.last_redisplay_signature = Some(signature);
    }

    /// Whether ANOTHER owner's redisplay is in progress in this World (it
    /// holds the World redisplay marker, possibly parked between passes).
    /// Display queries and the echo resize of a non-holder then use only
    /// committed state, never the presentation engine, so the holder's next
    /// pass is not refused mid-call (GNU echo_area_display updates no frame
    /// while `redisplaying_p`, xdisp.c:13768).
    #[doc(hidden)]
    pub fn world_redisplay_held_by_other(&self) -> bool {
        let owner = self.context_instance_id();
        self.world_lease()
            .frontend_seams()
            .borrow()
            .redisplaying
            .is_some_and(|holder| holder != owner)
    }

    /// GNU's global `redisplay_counter` (xdisp.c:3094, :17399) for this World.
    #[inline]
    #[doc(hidden)]
    pub fn gnu_redisplay_counter(&self) -> u64 {
        self.world_lease()
            .frontend_seams()
            .borrow()
            .redisplay_counter
    }

    /// Whether any redisplay transaction is currently active for this World
    /// (GNU `redisplaying_p`, checked by `call_debugger` at eval.c:303).
    #[inline]
    pub(crate) fn is_redisplaying_for_debugger(&self) -> bool {
        self.gnu_redisplay_hooks.active_transaction_p()
            || self
                .world_lease()
                .frontend_seams()
                .borrow()
                .redisplaying
                .is_some()
    }

    /// True while a frontend `redisplay_fn` callback is actively executing and
    /// has NOT been released for nested redisplay by `recursive_edit_1` or
    /// `call_debugger`.
    #[inline]
    #[cfg(test)]
    pub(crate) fn redisplay_callback_in_progress(&self) -> bool {
        self.world_lease()
            .frontend_seams()
            .borrow()
            .callback_state
            .is_active()
    }

    /// Whether the frontend callback state blocks `self` from starting a
    /// redisplay pass.
    #[inline]
    pub(crate) fn redisplay_callback_blocks_current_owner(&self) -> bool {
        let owner = self.context_instance_id();
        self.world_lease()
            .frontend_seams()
            .borrow()
            .callback_state
            .blocks_owner(owner)
    }

    /// Whether a frontend redisplay or mini-geometry preparation pass invoked
    /// on `self` may lease a nested same-thread `LayoutEngine` while an outer
    /// pass or layout query is parked on this same OS thread.
    #[inline]
    #[doc(hidden)]
    pub fn redisplay_pass_reentry(&self) -> RedisplayPassReentry {
        let owner = self.context_instance_id();
        let seams = self.world_lease().frontend_seams().borrow();
        let nested_callback = match seams.callback_state {
            RedisplayCallbackState::Idle => false,
            RedisplayCallbackState::Active {
                owner: holder,
                depth,
            } => holder == owner && depth > 1,
            RedisplayCallbackState::ReleasedForNested { owner: holder, .. } => holder == owner,
        };
        let nested_release_scope = seams.has_nested_engine_release(owner);
        if nested_callback || nested_release_scope {
            RedisplayPassReentry::AllowSameThreadNested
        } else {
            RedisplayPassReentry::PrimaryOnly
        }
    }

    /// Run `body` inside an RAII frontend-callback execution scope.
    ///
    /// Transitions `Idle -> Active { owner, 1 }` or
    /// `ReleasedForNested { owner, d } -> Active { owner, d + 1 }` on entry,
    /// and unconditionally restores the exact previous state on normal return
    /// or unwind.
    pub(crate) fn with_redisplay_callback_scope<R>(
        &mut self,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        #[must_use]
        struct CallbackScopeGuard<'a> {
            context: &'a mut Context,
            previous: RedisplayCallbackState,
        }

        impl Drop for CallbackScopeGuard<'_> {
            fn drop(&mut self) {
                self.context
                    .world_lease()
                    .frontend_seams()
                    .borrow_mut()
                    .callback_state = self.previous;
            }
        }

        let owner = self.context_instance_id();
        let previous = {
            let mut seams = self.world_lease().frontend_seams().borrow_mut();
            let prev = seams.callback_state;
            seams.callback_state = match prev {
                RedisplayCallbackState::Idle => RedisplayCallbackState::Active { owner, depth: 1 },
                RedisplayCallbackState::ReleasedForNested {
                    owner: holder,
                    depth,
                } if holder == owner => RedisplayCallbackState::Active {
                    owner,
                    depth: depth.saturating_add(1),
                },
                RedisplayCallbackState::Active {
                    owner: holder,
                    depth,
                } if holder == owner => {
                    debug_assert!(
                        false,
                        "re-entered frontend redisplay callback without release_world_redisplay_marker"
                    );
                    RedisplayCallbackState::Active {
                        owner,
                        depth: depth.saturating_add(1),
                    }
                }
                other => {
                    debug_assert!(
                        false,
                        "entered frontend redisplay callback while another owner held {other:?}"
                    );
                    RedisplayCallbackState::Active { owner, depth: 1 }
                }
            };
            prev
        };
        let guard = CallbackScopeGuard {
            context: self,
            previous,
        };
        body(guard.context)
    }

    /// Run `body` inside an explicit nested-redisplay release scope (GNU
    /// `recursive_edit_1` keyboard.c:739 and `call_debugger` eval.c:305).
    ///
    /// Releases the World redisplay marker immediately and authorizes
    /// same-thread nested `LayoutEngine` leasing for the lifetime of `body`,
    /// restoring the nested-engine release depth via RAII `Drop` on normal
    /// return, `Flow`, or panic unwind.
    #[doc(hidden)]
    pub fn with_nested_redisplay_release_scope<R>(
        &mut self,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        #[must_use]
        struct NestedReleaseGuard<'a> {
            context: &'a mut Context,
            owner: u64,
        }

        impl Drop for NestedReleaseGuard<'_> {
            fn drop(&mut self) {
                self.context
                    .world_lease()
                    .frontend_seams()
                    .borrow_mut()
                    .leave_nested_engine_release(self.owner);
            }
        }

        self.release_world_redisplay_marker();
        let owner = self.context_instance_id();
        self.world_lease()
            .frontend_seams()
            .borrow_mut()
            .enter_nested_engine_release(owner);
        let guard = NestedReleaseGuard {
            context: self,
            owner,
        };
        body(guard.context)
    }

    /// Mint a new GNU `redisplay_counter` pass token and claim the active
    /// `RedisplayTransaction` owner slot for this pass.
    ///
    /// Ownership invariant across Baton (Green) AND parallel N-mutator serial
    /// turns: `gnu_redisplay_hooks` (including `active`) travels inside
    /// `OwnerCarried` (`green/owner_carried.rs:49`). Every Green switch and
    /// every parallel-owner serial turn enforces Condition A-1
    /// (`world_seat.rs:29-38`, `serial_detach.rs:13-37`), stowing
    /// `OwnerCarried` on exit and unstowing it into the incoming serial turn.
    /// `frontend_seams` is a `!Sync` `RefCell` on `World` accessible only
    /// under that serial turn, so any worker that enters `call_debugger` or
    /// `redisplay` holds the World's sole `gnu_redisplay_hooks` and returns
    /// its updated `active` state to Main via `OwnerCarried`; a parallel
    /// worker cannot leave Main's `gnu_redisplay_hooks.active` stuck.
    pub(crate) fn begin_redisplay_transaction_pass(&mut self) -> u64 {
        let pass_id = {
            let mut seams = self.world_lease().frontend_seams().borrow_mut();
            let mut next = seams.redisplay_counter.wrapping_add(1);
            if next == 0 {
                next = 1;
            }
            seams.redisplay_counter = next;
            seams.active_transaction_pass = Some(next);
            next
        };
        self.gnu_redisplay_hooks.enter_transaction();
        pass_id
    }

    /// Release the active `RedisplayTransaction` owner slot only if `pass_id`
    /// is still the live owner (an outer pass unwinding after another thread
    /// claimed a nested transaction must not clear the worker's live marker).
    pub(crate) fn end_redisplay_transaction_pass(&mut self, pass_id: u64) {
        let owns_active = {
            let mut seams = self.world_lease().frontend_seams().borrow_mut();
            if seams.active_transaction_pass == Some(pass_id) {
                seams.active_transaction_pass = None;
                true
            } else {
                false
            }
        };
        if owns_active {
            self.gnu_redisplay_hooks.release_active_owner();
        }
    }

    /// GNU `redisplaying_p = 0` at `recursive_edit_1` (keyboard.c:739) and
    /// `call_debugger` (eval.c:305): a recursive edit or debugger entered
    /// from inside a redisplay may redisplay. Not restored on exit, as in GNU.
    ///
    /// Transitions `RedisplayCallbackState::Active` for this owner to
    /// `ReleasedForNested` so same-owner nested minibuffer/debugger sessions
    /// entered from `fontification-functions` or mode-line `:eval` can repaint
    /// cleanly (advancing `redisplay_counter` so `dsafe__call` aborts the stale
    /// outer pass on return), while foreign owners remain excluded until the
    /// outer callback stack unwinds.
    #[doc(hidden)]
    pub fn release_world_redisplay_marker(&mut self) {
        let owner = self.context_instance_id();
        self.gnu_redisplay_hooks.release_active_owner();
        let mut seams = self.world_lease().frontend_seams().borrow_mut();
        seams.redisplaying = None;
        seams.active_transaction_pass = None;
        seams.callback_state.release_for_owner(owner);
    }
}

impl Context {
    /// Register the frontend's re-entrant redisplay callback for this World and
    /// route this owner's `redisplay_fn` to it.
    #[doc(hidden)]
    pub fn install_frontend_redisplay(
        &mut self,
        callback: impl Fn(&mut Context) -> RedisplayOutcome + 'static,
    ) {
        let replaced = register_world_redisplay(self, Rc::new(callback));
        self.redisplay_fn = Some(redisplay_forwarder());
        drop(replaced);
    }

    /// [`Self::install_frontend_redisplay`] for a callback that always paints.
    #[doc(hidden)]
    pub fn install_frontend_redisplay_painting(
        &mut self,
        callback: impl Fn(&mut Context) + 'static,
    ) {
        self.install_frontend_redisplay(move |context| {
            callback(context);
            RedisplayOutcome::Painted
        });
    }

    /// Register the frontend's mini/echo geometry preparation for this World
    /// and route this owner's `redisplay_prepare_fn` to it.
    #[doc(hidden)]
    pub fn install_frontend_redisplay_prepare(
        &mut self,
        callback: impl FnMut(&mut Context, RedisplayMiniGeometryRequest) -> EvalResult + 'static,
    ) {
        let replaced = register(self, prepare, Box::new(callback));
        self.redisplay_prepare_fn = Some(prepare_forwarder());
        drop(replaced);
    }

    /// Register the frontend's font driver for this World and route this
    /// owner's `font_driver` to it.
    #[doc(hidden)]
    pub fn install_frontend_font_driver(&mut self, driver: Box<dyn FontDriver>) {
        let replaced = register(self, font_driver, driver);
        self.font_driver = Some(Box::new(FontDriverForwarder));
        drop(replaced);
    }

    /// Register the frontend's synchronous layout-query handler for this
    /// World and route this owner's layout-query adapter to it.
    ///
    /// Refused with `Running`, leaving the World untouched, while a query is
    /// in flight on this owner (the same rule as
    /// [`Self::install_window_layout_query_handler`]).
    #[doc(hidden)]
    pub fn install_frontend_window_layout_query<F>(
        &mut self,
        query: F,
    ) -> Result<(), LayoutQueryInstallError>
    where
        F: Fn(&mut Context, FrameId, WindowId, WindowLayoutQueryScope) -> WindowLayoutQueryOutcome
            + 'static,
    {
        install_layout_query_adapter(
            &mut self.window_layout_query_adapter,
            WindowLayoutQueryAdapter::Reentrant {
                callback: layout_query_forwarder(),
                active_depth: 0,
            },
        )?;
        let replaced = register_world_layout_query(self, Rc::new(query));
        drop(replaced);
        Ok(())
    }

    /// Route every seam this World's frontend registered into a freshly
    /// built owner. Only owner construction calls this: on a running owner an
    /// empty field may be one a redisplay transaction or a query has taken,
    /// and filling it would hand that owner a second route to the seam.
    ///
    /// Every Green owner adopts at construction (C4b-redisplay R4), so a
    /// worker's redisplay, display queries and font driver reach the World's
    /// frontend on the worker's own thread under the Baton.
    pub(crate) fn adopt_frontend_seams_at_construction(&mut self) {
        debug_assert!(
            self.redisplay_fn.is_none()
                && self.redisplay_prepare_fn.is_none()
                && self.font_driver.is_none()
                && matches!(
                    self.window_layout_query_adapter,
                    WindowLayoutQueryAdapter::Unavailable
                ),
            "a freshly built owner holds no display seam"
        );
        if installed(self, |seams| seams.redisplay.is_installed()) {
            self.redisplay_fn = Some(redisplay_forwarder());
        }
        if installed(self, |seams| seams.prepare.is_installed()) {
            self.redisplay_prepare_fn = Some(prepare_forwarder());
        }
        if installed(self, |seams| seams.font_driver.is_installed()) {
            self.font_driver = Some(Box::new(FontDriverForwarder));
        }
        if installed(self, |seams| seams.layout_query.is_installed()) {
            self.window_layout_query_adapter = WindowLayoutQueryAdapter::Reentrant {
                callback: layout_query_forwarder(),
                active_depth: 0,
            };
        }
    }

    /// Whether this owner's redisplay would reach a display seam another
    /// owner's call holds: its redisplay or its mini/echo preparation is
    /// routed to the World and that seam is lent. Readers return before any
    /// follow-on work then (no hooks, no signature, no echo state), the same
    /// way GNU's `redisplay_internal` returns at once while another thread
    /// displays (xdisp.c:17369). This owner's own nested calls find their
    /// field taken instead and keep their existing path.
    pub(crate) fn frontend_display_lent_elsewhere(&self) -> bool {
        let owner = self.context_instance_id();
        let seams = self.world_lease().frontend_seams().borrow();
        (self.redisplay_fn.is_some() && seams.redisplay.is_active_for_other_owner(owner))
            || self.prepare_lent_elsewhere_in(&seams)
    }

    /// [`Self::frontend_display_lent_elsewhere`] for the mini/echo
    /// preparation alone (the message-time echo resize reads only it).
    pub(crate) fn frontend_prepare_lent_elsewhere(&self) -> bool {
        self.prepare_lent_elsewhere_in(&self.world_lease().frontend_seams().borrow())
    }

    fn prepare_lent_elsewhere_in(&self, seams: &FrontendSeams) -> bool {
        self.redisplay_prepare_fn.is_some() && matches!(seams.prepare, Seam::Lent(_))
    }
}

#[cfg(test)]
#[path = "frontend_seams_test.rs"]
mod tests;
