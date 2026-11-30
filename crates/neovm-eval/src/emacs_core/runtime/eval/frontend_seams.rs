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

type RedisplayCallback = Box<dyn FnMut(&mut Context)>;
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
/// and borrowed only inside [`lend`], [`register`], [`installed`] and
/// [`SeamLoan::drop`]; a seam is never dropped while the cell is borrowed.
#[derive(Default)]
pub(crate) struct FrontendSeams {
    redisplay: Seam<RedisplayCallback>,
    prepare: Seam<RedisplayPrepareCallback>,
    font_driver: Seam<Box<dyn FontDriver>>,
    layout_query: Seam<WindowLayoutQueryCallback>,
    /// The last loan id minted for this World.
    last_loan: u64,
}

impl FrontendSeams {
    fn mint_loan(&mut self) -> LoanId {
        self.last_loan += 1;
        LoanId(self.last_loan)
    }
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
        let _ = lend(context, redisplay, |context, callback| callback(context));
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
    ) -> Option<(u32, u64)> {
        lend(eval, font_driver, |eval, driver| {
            driver.realized_fontset(eval, frame_id, window_id, lisp_pos)
        })
        .flatten()
    }
}

impl Context {
    /// Register the frontend's redisplay callback for this World and route
    /// this owner's `redisplay_fn` to it.
    #[doc(hidden)]
    pub fn install_frontend_redisplay(&mut self, callback: impl FnMut(&mut Context) + 'static) {
        let replaced = register(self, redisplay, Box::new(callback));
        self.redisplay_fn = Some(redisplay_forwarder());
        drop(replaced);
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

    /// Route every seam this World's frontend registered into this owner's
    /// empty fields. A field the owner already holds is left alone.
    ///
    /// R3 adds this for a second owner of the World; admitting that owner's
    /// redisplay is R4, so no production path calls it yet.
    #[allow(dead_code)]
    pub(crate) fn adopt_frontend_seams(&mut self) {
        if self.redisplay_fn.is_none() && installed(self, |seams| seams.redisplay.is_installed()) {
            self.redisplay_fn = Some(redisplay_forwarder());
        }
        if self.redisplay_prepare_fn.is_none()
            && installed(self, |seams| seams.prepare.is_installed())
        {
            self.redisplay_prepare_fn = Some(prepare_forwarder());
        }
        if self.font_driver.is_none() && installed(self, |seams| seams.font_driver.is_installed()) {
            self.font_driver = Some(Box::new(FontDriverForwarder));
        }
        if matches!(
            self.window_layout_query_adapter,
            WindowLayoutQueryAdapter::Unavailable
        ) && installed(self, |seams| seams.layout_query.is_installed())
        {
            self.window_layout_query_adapter =
                WindowLayoutQueryAdapter::Ready(layout_query_forwarder());
        }
    }
}

#[cfg(test)]
#[path = "frontend_seams_test.rs"]
mod tests;
