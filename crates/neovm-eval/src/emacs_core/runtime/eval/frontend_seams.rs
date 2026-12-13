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
    LayoutQueryInstallError, WindowLayoutQueryAdapter, WindowLayoutQueryCallback,
    WindowLayoutQueryOutcome, WindowLayoutQueryScope, install_layout_query_adapter,
};
use neovm_edit::emacs_core::display_metrics::WindowId;
use neovm_value::display_vocab::{FrameId, GlyphTextMetrics};
use neovm_value::error::EvalResult;
use neovm_value::value::Value;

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

type RedisplayCallback = Box<dyn FnMut(&mut Context) -> RedisplayOutcome>;

/// Wrap a callback that always paints (tests, frontends with no busy state).
#[doc(hidden)]
pub fn redisplay_painting(
    mut paint: impl FnMut(&mut Context) + 'static,
) -> Box<dyn FnMut(&mut Context) -> RedisplayOutcome> {
    Box::new(move |context| {
        paint(context);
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

/// The World's frontend seam registry. Held in a cold `RefCell` on the World
/// and borrowed only inside [`lend`], [`register`], [`installed`],
/// [`SeamLoan::drop`] and [`WorldRedisplayScope`]; a seam is never dropped
/// while the cell is borrowed.
#[derive(Default)]
pub(crate) struct FrontendSeams {
    redisplay: Seam<RedisplayCallback>,
    prepare: Seam<RedisplayPrepareCallback>,
    font_driver: Seam<Box<dyn FontDriver>>,
    layout_query: Seam<WindowLayoutQueryCallback>,
    /// The last loan id minted for this World.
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
    /// True while a `RedisplayTransaction` is actively invoking its frontend
    /// `redisplay_fn` callback (so a nested same-owner redisplay inside the
    /// frontend callback returns early without re-running hooks).
    redisplay_callback_in_progress: bool,
}

impl FrontendSeams {
    fn mint_loan(&mut self) -> LoanId {
        self.last_loan += 1;
        LoanId(self.last_loan)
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

fn redisplay(seams: &mut FrontendSeams) -> &mut Seam<RedisplayCallback> {
    &mut seams.redisplay
}

fn prepare(seams: &mut FrontendSeams) -> &mut Seam<RedisplayPrepareCallback> {
    &mut seams.prepare
}

fn font_driver(seams: &mut FrontendSeams) -> &mut Seam<Box<dyn FontDriver>> {
    &mut seams.font_driver
}

fn layout_query(seams: &mut FrontendSeams) -> &mut Seam<WindowLayoutQueryCallback> {
    &mut seams.layout_query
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

fn redisplay_forwarder() -> RedisplayCallback {
    Box::new(|context: &mut Context| {
        lend(context, redisplay, |context, callback| callback(context))
            .unwrap_or(RedisplayOutcome::Busy)
    })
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

fn layout_query_forwarder() -> WindowLayoutQueryCallback {
    Box::new(|context: &mut Context, frame_id, window_id, scope| {
        lend(context, layout_query, |context, callback| {
            callback(context, frame_id, window_id, scope)
        })
        .unwrap_or(WindowLayoutQueryOutcome::LayoutBusy)
    })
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

    /// Whether any redisplay transaction, frontend redisplay callback, or lent
    /// display seam is active in this World. Used by `swallow_events` to defer
    /// draining internal frontend events (`PresentationRetired`,
    /// `LayoutInvalidated`, `ImageStateChanged`) while a redisplay pass holds
    /// presentation state or `display_host`.
    #[inline]
    pub(crate) fn is_redisplay_transaction_active(&self) -> bool {
        self.is_redisplaying_for_debugger()
            || self.redisplay_callback_in_progress()
            || self.frontend_display_lent_elsewhere()
    }

    /// True while a frontend `redisplay_fn` callback is actively executing.
    #[inline]
    pub(crate) fn redisplay_callback_in_progress(&self) -> bool {
        self.world_lease()
            .frontend_seams()
            .borrow()
            .redisplay_callback_in_progress
    }

    /// Mark whether a frontend `redisplay_fn` callback is actively executing.
    #[inline]
    pub(crate) fn set_redisplay_callback_in_progress(&self, in_progress: bool) {
        self.world_lease()
            .frontend_seams()
            .borrow_mut()
            .redisplay_callback_in_progress = in_progress;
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
    /// Deliberately leaves `redisplay_callback_in_progress` intact: while the
    /// frontend `redisplay_fn` callback is actively executing, the World's
    /// `redisplay` seam is `Seam::Lent` (and `self.redisplay_fn` is taken), so
    /// a nested pass inside the frontend callback cannot recursively paint in
    /// R4; keeping `redisplay_callback_in_progress` preserves the R4
    /// single-owner equivalence pinned by
    /// `a_nested_redisplay_inside_a_frontend_pass_matches_main_in_a_single_owner_session`.
    ///
    /// User-visible gap (tracked in `tmp/v10x/LOCAL-ISSUES.md`): `(debug)` or
    /// `edebug` entered from Lisp inside `fontification-functions` or mode-line
    /// `:eval` running under the lent frontend callback cannot redisplay and
    /// observes `debugger-may-continue` as `nil`, whereas GNU resets
    /// `redisplaying_p` (`src/eval.c:301-305`, `src/keyboard.c:727-739`)
    /// specifically so those debuggers can redisplay.
    #[doc(hidden)]
    pub fn release_world_redisplay_marker(&mut self) {
        self.gnu_redisplay_hooks.release_active_owner();
        let mut seams = self.world_lease().frontend_seams().borrow_mut();
        seams.redisplaying = None;
        seams.active_transaction_pass = None;
    }
}

impl Context {
    /// Register the frontend's redisplay callback for this World and route
    /// this owner's `redisplay_fn` to it.
    #[doc(hidden)]
    pub fn install_frontend_redisplay(
        &mut self,
        callback: impl FnMut(&mut Context) -> RedisplayOutcome + 'static,
    ) {
        let replaced = register(self, redisplay, Box::new(callback));
        self.redisplay_fn = Some(redisplay_forwarder());
        drop(replaced);
    }

    /// [`Self::install_frontend_redisplay`] for a callback that always paints.
    #[doc(hidden)]
    pub fn install_frontend_redisplay_painting(
        &mut self,
        callback: impl FnMut(&mut Context) + 'static,
    ) {
        self.install_frontend_redisplay(redisplay_painting(callback));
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
        F: FnMut(
                &mut Context,
                FrameId,
                WindowId,
                WindowLayoutQueryScope,
            ) -> WindowLayoutQueryOutcome
            + 'static,
    {
        install_layout_query_adapter(
            &mut self.window_layout_query_adapter,
            WindowLayoutQueryAdapter::Ready(layout_query_forwarder()),
        )?;
        drop(register(self, layout_query, Box::new(query)));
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
            self.window_layout_query_adapter =
                WindowLayoutQueryAdapter::Ready(layout_query_forwarder());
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
        let seams = self.world_lease().frontend_seams().borrow();
        (self.redisplay_fn.is_some() && matches!(seams.redisplay, Seam::Lent(_)))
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
