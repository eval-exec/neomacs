//! Evaluator-thread redisplay ownership and reentrant display queries.
//!
//! Renderer presentation and GNU's stack-local display queries are different
//! ownership domains. This module owns both engines and routes nested queries
//! away from an in-progress presentation without weakening either engine's
//! exclusive mutable state.

mod maintenance;

use std::cell::{Cell, RefCell};

use neomacs_display_protocol::glyph_matrix::FrameDisplayState;
use neomacs_display_protocol::{GraphicalDisplayIdentity, SealedFramePresentation};
use neomacs_layout_engine::LayoutEngine;
use neomacs_layout_engine::engine::{
    FrameLayoutAttempt, WindowLayoutQueryEngine, WindowLayoutQuerySeed,
};
use neomacs_layout_engine::font::metrics::FontMetricsService;
use neomacs_layout_engine::font::sizing::FontSizing;
use neovm_core::emacs_core::eval::Context;
use neovm_core::emacs_core::{Value, error::EvalResult};
use neovm_core::window::geometry::{PresentationActivateError, PresentationId};
use neovm_core::window::{FrameId, WindowId, WindowLayoutQueryOutcome};
use std::thread::ThreadId;

/// A renderer-facing reason for producing a frame presentation.
///
/// Logical window queries deliberately use [`RedisplayRuntime::query_window`]
/// instead, so their output cannot be mistaken for a renderer presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameLayoutPurpose {
    Redisplay,
    Snapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreparedPresentationTicket {
    frame_id: FrameId,
    presentation: PresentationId,
}

impl crate::thread_comm::SupersededPresentation {
    /// Retire a revision which the mailbox proves was never acquired by the
    /// renderer. Run on the evaluator thread, without an input-channel roundtrip.
    pub fn discard(self, evaluator: &mut Context) -> bool {
        PreparedPresentationTicket {
            frame_id: FrameId(self.frame_placement.frame().get()),
            presentation: PresentationId::try_new(self.presentation().get())
                .expect("sealed presentations have nonzero revisions"),
        }
        .discard(evaluator)
    }
}

impl PreparedPresentationTicket {
    pub fn activate(
        self,
        evaluator: &mut Context,
    ) -> Result<Option<PresentationId>, PresentationActivateError> {
        evaluator
            .frame_manager_mut()
            .get_mut(self.frame_id)
            .ok_or(PresentationActivateError::UnknownPresentation(
                self.presentation,
            ))?
            .activate_display_presentation(self.presentation)
    }

    pub fn discard(self, evaluator: &mut Context) -> bool {
        evaluator.retire_interaction_presentation(self.presentation.get());
        evaluator
            .frame_manager_mut()
            .get_mut(self.frame_id)
            .is_some_and(|frame| frame.discard_display_presentation(self.presentation))
    }
}

#[must_use = "a prepared display must be submitted, activated, or discarded"]
pub struct PreparedFrameDisplay {
    ticket: PreparedPresentationTicket,
    state: SealedFramePresentation,
    selected_window_chrome_generated: bool,
}

impl PreparedFrameDisplay {
    pub fn selected_window_chrome_generated(&self) -> bool {
        self.selected_window_chrome_generated
    }

    pub fn into_submission(self) -> (PreparedPresentationTicket, SealedFramePresentation) {
        (self.ticket, self.state)
    }

    pub fn activate(
        self,
        evaluator: &mut Context,
    ) -> Result<SealedFramePresentation, PresentationActivateError> {
        // No renderer reports back for a presentation activated here, so the
        // mouse targets of the one it replaces must be released now.
        match self.ticket.activate(evaluator) {
            Ok(replaced) => {
                if let Some(replaced) = replaced {
                    evaluator.retire_interaction_presentation(replaced.get());
                }
                Ok(self.state)
            }
            Err(error) => {
                evaluator.retire_interaction_presentation(self.ticket.presentation.get());
                Err(error)
            }
        }
    }

    pub fn discard(self, evaluator: &mut Context) -> FrameDisplayState {
        self.ticket.discard(evaluator);
        self.state.into_state()
    }
}

impl std::ops::Deref for PreparedFrameDisplay {
    type Target = FrameDisplayState;

    fn deref(&self) -> &Self::Target {
        self.state.state()
    }
}

/// One presentation engine, owned either by the idle runtime or by exactly one
/// in-progress primary pass. Taking the `Box` out for the whole pass is what
/// lets a Lisp callback park without leaving an authority borrow live: the
/// engine sits on the running owner's stack, unreachable to another owner's
/// committed queries.
enum EngineSlot {
    Idle(Box<LayoutEngine>),
    InPass { owner: ThreadId, nested_depth: u32 },
}

impl EngineSlot {
    fn in_pass(&self) -> bool {
        matches!(self, Self::InPass { .. })
    }
}

/// Upper bound on idle nested `LayoutEngine` instances retained for reuse
/// across repeated keystrokes inside a nested `recursive-edit` / debugger pass.
const MAX_POOLED_NESTED_ENGINES: usize = 2;

/// Upper bound on idle reentrant [`WindowLayoutQueryEngine`] instances kept warm
/// for nested display queries (e.g. timers, `fontification-functions`, or
/// mode-line `:eval` re-entering `window-end` / `pos-visible-in-window-p` /
/// `window-text-pixel-size` during redisplay or an outer query).
const MAX_POOLED_QUERY_ENGINES: usize = 2;

/// Upper bound on concurrently active reentrant query engine leases on one
/// `RedisplayRuntime`, matching `MAX_REENTRANT_LAYOUT_QUERY_DEPTH`.
const MAX_ACTIVE_REENTRANT_QUERIES: usize = 16;

/// One pooled disjoint query engine tagged with the seed and configuration
/// generations it has already applied.
struct PooledQueryEngine {
    engine: Box<WindowLayoutQueryEngine>,
    seed_generation: u64,
    config_generation: u64,
}

/// RAII lease over one disjoint [`WindowLayoutQueryEngine`].
///
/// Moving the `Box` out of `RedisplayRuntime::reentrant_query_engines` for the
/// duration of the query guarantees no `RefCell` borrow spans Lisp callbacks,
/// supports arbitrary bounded nesting depth (modeling GNU's stack-local
/// `struct it`), and recycles the engine on normal return, `Flow`, or panic.
#[must_use]
struct QueryEngineLease<'a> {
    runtime: &'a RedisplayRuntime,
    pooled: Option<PooledQueryEngine>,
}

impl QueryEngineLease<'_> {
    fn engine_mut(&mut self) -> &mut WindowLayoutQueryEngine {
        self.pooled
            .as_mut()
            .expect("query engine lease owns its engine")
            .engine
            .as_mut()
    }
}

impl Drop for QueryEngineLease<'_> {
    fn drop(&mut self) {
        let active = self.runtime.active_reentrant_queries.get();
        debug_assert!(
            active > 0,
            "query engine lease drop underflowed active_reentrant_queries"
        );
        self.runtime
            .active_reentrant_queries
            .set(active.saturating_sub(1));
        if let Some(pooled) = self.pooled.take() {
            let mut pool = self.runtime.reentrant_query_engines.borrow_mut();
            if pool.len() < MAX_POOLED_QUERY_ENGINES {
                pool.push(pooled);
            }
        }
    }
}

/// Whole-pass lease. Restores the presentation engine (or recycles a nested
/// same-thread engine) on normal return, on a `Flow` unwind, and on panic.
/// Separating `Primary` and `Nested` as enum variants makes it impossible for
/// a nested pass to overwrite `EngineSlot::Idle`.
enum EngineLease<'a> {
    Primary {
        runtime: &'a RedisplayRuntime,
        engine: Option<Box<LayoutEngine>>,
    },
    Nested {
        runtime: &'a RedisplayRuntime,
        engine: Option<Box<LayoutEngine>>,
        /// True when taken while `EngineSlot::InPass` was held by this thread;
        /// false when taken while a same-thread synchronous query borrowed
        /// `self.engine`.
        over_in_pass: bool,
    },
}

impl EngineLease<'_> {
    fn engine_mut(&mut self) -> &mut LayoutEngine {
        match self {
            Self::Primary { engine, .. } | Self::Nested { engine, .. } => {
                engine.as_mut().expect("the lease owns its engine")
            }
        }
    }
}

impl Drop for EngineLease<'_> {
    fn drop(&mut self) {
        match self {
            Self::Primary { runtime, engine } => {
                let Some(engine) = engine.take() else {
                    return;
                };
                let mut slot = runtime.engine.borrow_mut();
                debug_assert!(
                    matches!(
                        *slot,
                        EngineSlot::InPass {
                            nested_depth: 0,
                            ..
                        }
                    ),
                    "primary engine lease must restore over its own InPass slot with nested_depth == 0"
                );
                *slot = EngineSlot::Idle(engine);
            }
            Self::Nested {
                runtime,
                engine,
                over_in_pass,
            } => {
                if let Some(engine) = engine.take() {
                    runtime.recycle_nested_engine(engine);
                }
                if *over_in_pass {
                    let mut slot = runtime.engine.borrow_mut();
                    if let EngineSlot::InPass { nested_depth, .. } = &mut *slot {
                        debug_assert!(
                            *nested_depth > 0,
                            "nested engine lease drop underflowed nested_depth"
                        );
                        *nested_depth = nested_depth.saturating_sub(1);
                    }
                }
            }
        }
    }
}

/// RAII guard recording which OS thread currently holds a synchronous layout
/// query borrow on `RedisplayRuntime::engine`.
#[must_use]
struct QueryOwnerGuard<'a> {
    runtime: &'a RedisplayRuntime,
    previous: Option<ThreadId>,
}

impl<'a> QueryOwnerGuard<'a> {
    fn enter(runtime: &'a RedisplayRuntime) -> Self {
        let previous = runtime
            .query_owner
            .replace(Some(std::thread::current().id()));
        Self { runtime, previous }
    }
}

impl Drop for QueryOwnerGuard<'_> {
    fn drop(&mut self) {
        self.runtime.query_owner.set(self.previous);
    }
}

/// Deep evaluator-thread owner for presentation and query layout state.
///
/// The presentation attempt owns the engine by value for its whole pass; leaf
/// GNU callbacks run with the engine on the pass stack, not as a borrow of this
/// authority. A synchronous display query from such a callback uses the
/// disjoint, renderer-inert query engine below, so it never recursively
/// borrows retained presentation state.
pub struct RedisplayRuntime {
    engine: RefCell<EngineSlot>,
    /// OS thread currently holding a synchronous query borrow of `engine`.
    query_owner: Cell<Option<ThreadId>>,
    /// Bounded pool of nested `LayoutEngine` instances used only when a
    /// same-thread `recursive_edit_1` / `call_debugger` pass re-enters
    /// redisplay while the primary engine is held on the outer call stack.
    nested_engines: RefCell<Vec<Box<LayoutEngine>>>,
    /// Pool of reentrant, renderer-inert row producers used whenever the primary
    /// presentation engine is inside a GNU redisplay callback or an outer
    /// synchronous layout query. Keeping ownership disjoint and moving each
    /// leased `Box` onto the caller's stack lets nested queries (e.g. timers,
    /// `fontification-functions`, or mode-line `:eval`) nest cleanly up to
    /// [`MAX_ACTIVE_REENTRANT_QUERIES`] without aliasing retained presentation
    /// state.
    reentrant_query_engines: RefCell<Vec<PooledQueryEngine>>,
    /// Number of [`QueryEngineLease`] instances currently checked out on the
    /// call stack (tracked via RAII `Drop`).
    active_reentrant_queries: Cell<usize>,
    /// Monotonic generation incremented on every committed `query_seed` update,
    /// so every pooled query engine knows whether its seed is stale without a
    /// single shared boolean that can be cleared while another lease is out.
    query_seed_generation: Cell<u64>,
    /// Monotonic generation incremented on display identity / font sizing /
    /// cosmic-metrics changes so checked-out engines resync on their next lease.
    query_config_generation: Cell<u64>,
    /// Passes refused because another holder had the presentation engine,
    /// recorded only for OS threads inside a [`BusyWatch`] (one frontend
    /// redisplay call): `(thread, watch depth, refusals)`. An entry exists only
    /// while its thread's call runs, so the table is bounded by the calls in
    /// flight and a thread that exits leaves nothing behind (C4b-redisplay R4
    /// review; pruned in R5).
    busy_refusals: RefCell<Vec<(ThreadId, u32, u64)>>,
    /// Font metrics for the installed font-shaping driver (issue #447): the
    /// driver is invoked DURING the layout walk (auto-composition inside a
    /// redisplay), when the engine's own font metrics are mutably borrowed —
    /// this disjoint instance shapes without touching that borrow.
    shaping_metrics: RefCell<FontMetricsService>,
    query_seed: RefCell<WindowLayoutQuerySeed>,
    /// True when a nested presentation committed a newer `query_seed` on a
    /// separate engine while the primary engine was `InPass` or held by a
    /// query, so the idle primary engine must synchronize before answering the
    /// next window layout query.
    primary_query_seed_stale: Cell<bool>,
    cosmic_metrics_enabled: Cell<bool>,
    font_sizing: Cell<FontSizing>,
    /// One frontend connection shared by presentation, reentrant queries and
    /// shaping. The runtime is the World's display authority (one per World).
    display_identity: RefCell<Option<GraphicalDisplayIdentity>>,
    /// Statistics of the last finished presentation attempt (accepted or
    /// aborted), published when the attempt ends. A read while InPass must not
    /// touch the moved engine.
    last_layout_stats: RefCell<Option<neomacs_layout_engine::incremental_layout::LayoutStats>>,
}

/// One frontend redisplay call's watch over busy refusals on its thread.
#[must_use]
pub struct BusyWatch<'a> {
    runtime: &'a RedisplayRuntime,
    thread: ThreadId,
    start: u64,
}

impl BusyWatch<'_> {
    /// Whether a pass since this watch began was refused because another
    /// holder had the presentation engine.
    pub fn saw_refusal(&self) -> bool {
        self.runtime
            .busy_refusals
            .borrow()
            .iter()
            .find(|(thread, _, _)| *thread == self.thread)
            .is_some_and(|(_, _, count)| *count != self.start)
    }
}

impl Drop for BusyWatch<'_> {
    fn drop(&mut self) {
        let mut watches = self.runtime.busy_refusals.borrow_mut();
        if let Some(index) = watches
            .iter()
            .position(|(thread, _, _)| *thread == self.thread)
        {
            watches[index].1 -= 1;
            if watches[index].1 == 0 {
                watches.swap_remove(index);
            }
        }
    }
}

/// Transport outcome when delivering a native auxiliary scroll-coverage
/// snapshot from the evaluator thread to the render thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuxiliaryCoverageDelivery {
    Delivered,
    QueueFull,
    Disconnected,
}

/// What committed state a layout-engine pass publishes upon completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnginePublishOutcome {
    /// Non-frame preparation (e.g. mini-geometry) that neither commits a new
    /// query seed nor updates presentation attempt statistics.
    None,
    /// Aborted presentation attempt: record its attempt statistics without
    /// overwriting a newer query seed committed by an intervening nested pass.
    StatsOnly,
    /// Completed presentation attempt: publish both the updated query seed and
    /// the attempt statistics.
    SeedAndStats,
}

impl RedisplayRuntime {
    fn note_busy_refusal(&self) {
        let here = std::thread::current().id();
        if let Some((_, _, count)) = self
            .busy_refusals
            .borrow_mut()
            .iter_mut()
            .find(|(thread, _, _)| *thread == here)
        {
            *count = count.wrapping_add(1);
        }
    }

    /// Watch this OS thread's busy refusals for one frontend redisplay call.
    /// [`BusyWatch::saw_refusal`] tells whether a pass in the call found the
    /// engine held by another holder; dropping the watch (also on unwind)
    /// removes the thread's entry when its last watch ends.
    pub fn begin_busy_watch(&self) -> BusyWatch<'_> {
        let here = std::thread::current().id();
        let mut watches = self.busy_refusals.borrow_mut();
        let start = match watches.iter_mut().find(|(thread, _, _)| *thread == here) {
            Some((_, depth, count)) => {
                *depth += 1;
                *count
            }
            None => {
                watches.push((here, 1, 0));
                0
            }
        };
        BusyWatch {
            runtime: self,
            thread: here,
            start,
        }
    }

    /// Threads currently watched (bounded by the frontend calls in flight).
    #[doc(hidden)]
    pub fn busy_watch_entries(&self) -> usize {
        self.busy_refusals.borrow().len()
    }

    /// True while exactly one presentation attempt owns the engine. This is
    /// GNU's `redisplaying_p`, derived from the slot rather than a second flag.
    ///
    /// A slot that is borrowed (an idle query or a sealed-fontset lookup is
    /// running a Lisp callback that re-entered redisplay) counts as
    /// redisplaying: the engine is busy, and GNU's nested redisplay is a no-op.
    pub fn redisplaying_p(&self) -> bool {
        self.engine.try_borrow().map_or(true, |slot| slot.in_pass())
    }

    /// Take the idle engine for the whole pass, marking the slot InPass. A
    /// second attempt while InPass returns `None` (GNU's no-op redisplay), and
    /// so does an attempt while the slot is borrowed by an idle query whose
    /// Lisp callback re-entered redisplay (never a borrow panic).
    #[cfg(test)]
    fn take_engine(&self) -> Option<EngineLease<'_>> {
        self.take_engine_with_reentry(
            neovm_core::emacs_core::eval::RedisplayPassReentry::PrimaryOnly,
        )
    }

    fn take_engine_with_reentry(
        &self,
        reentry: neovm_core::emacs_core::eval::RedisplayPassReentry,
    ) -> Option<EngineLease<'_>> {
        use neovm_core::emacs_core::eval::RedisplayPassReentry;
        let here = std::thread::current().id();
        let Ok(mut slot) = self.engine.try_borrow_mut() else {
            // A synchronous query holds the primary engine. Only an explicit
            // same-thread recursive_edit_1 / call_debugger release may lease a
            // nested engine; any other re-entry or foreign thread is Busy.
            if reentry == RedisplayPassReentry::AllowSameThreadNested
                && self.query_owner.get() == Some(here)
            {
                return Some(EngineLease::Nested {
                    runtime: self,
                    engine: Some(self.acquire_nested_engine()),
                    over_in_pass: false,
                });
            }
            self.note_busy_refusal();
            return None;
        };
        match &mut *slot {
            EngineSlot::InPass {
                owner,
                nested_depth,
            } => {
                if *owner != here {
                    // Another owner's pass, parked in a callback, holds it.
                    self.note_busy_refusal();
                    return None;
                }
                match reentry {
                    RedisplayPassReentry::PrimaryOnly => None,
                    RedisplayPassReentry::AllowSameThreadNested => {
                        *nested_depth = nested_depth.saturating_add(1);
                        drop(slot);
                        Some(EngineLease::Nested {
                            runtime: self,
                            engine: Some(self.acquire_nested_engine()),
                            over_in_pass: true,
                        })
                    }
                }
            }
            EngineSlot::Idle(_) => {
                let engine = match std::mem::replace(
                    &mut *slot,
                    EngineSlot::InPass {
                        owner: here,
                        nested_depth: 0,
                    },
                ) {
                    EngineSlot::Idle(engine) => engine,
                    EngineSlot::InPass { .. } => unreachable!("checked Idle above"),
                };
                Some(EngineLease::Primary {
                    runtime: self,
                    engine: Some(engine),
                })
            }
        }
    }

    fn acquire_nested_engine(&self) -> Box<LayoutEngine> {
        if let Ok(mut pool) = self.nested_engines.try_borrow_mut()
            && let Some(engine) = pool.pop()
        {
            return engine;
        }
        let mut engine = LayoutEngine::new_without_font_metrics();
        if let Some(identity) = self.display_identity.borrow().as_ref() {
            engine.set_display_identity(identity.clone());
        }
        if self.cosmic_metrics_enabled.get() {
            engine.enable_cosmic_metrics();
        }
        engine.set_font_sizing(self.font_sizing.get());
        Box::new(engine)
    }

    fn recycle_nested_engine(&self, mut engine: Box<LayoutEngine>) {
        engine.release_observation_certificates();
        if let Ok(mut pool) = self.nested_engines.try_borrow_mut()
            && pool.len() < MAX_POOLED_NESTED_ENGINES
        {
            pool.push(engine);
        }
    }

    /// Lend the World's retained tool-bar/menu-bar items to `collect` (the GUI
    /// publish path runs `update_menu_bar`/`update_tool_bar` outside a pass).
    /// The caches leave the idle engine for the call, so no engine borrow is
    /// held while item Lisp (`:enable`, `:visible`, filters) runs, and are put
    /// back afterwards. If the engine is in a pass or borrowed (re-entered from
    /// a callback), `collect` gets empty caches: a correct rebuild, never a
    /// stale hit. If a pass owns the engine when the collection returns (only
    /// possible when item Lisp parked and another owner started a pass), the
    /// lent caches are dropped: the next collection rebuilds (cache keys carry
    /// GNU's rebuild generation, so a dropped entry costs work, not
    /// correctness).
    pub fn with_bar_item_caches<R>(
        &self,
        collect: impl FnOnce(&mut neomacs_layout_engine::gui_chrome::BarItemCaches) -> R,
    ) -> R {
        let lent = match self.engine.try_borrow_mut() {
            Ok(mut slot) => match &mut *slot {
                EngineSlot::Idle(engine) => Some(engine.take_bar_item_caches()),
                EngineSlot::InPass { .. } => None,
            },
            Err(_) => None,
        };
        let Some(mut caches) = lent else {
            let mut empty = neomacs_layout_engine::gui_chrome::BarItemCaches::default();
            return collect(&mut empty);
        };
        let result = collect(&mut caches);
        if let Ok(mut slot) = self.engine.try_borrow_mut()
            && let EngineSlot::Idle(engine) = &mut *slot
        {
            engine.restore_bar_item_caches(caches);
        } else {
            tracing::debug!("bar-item caches dropped: a pass owns the engine");
        }
        result
    }

    /// Run one attempt with the engine owned by the pass stack. The authority
    /// keeps only committed state: the published query seed (only on
    /// [`EnginePublishOutcome::SeedAndStats`], so an aborted outer pass never
    /// overwrites a newer seed committed by an intervening nested pass) and the
    /// last completed presentation statistics.
    fn with_engine_inner<R>(
        &self,
        reentry: neovm_core::emacs_core::eval::RedisplayPassReentry,
        run: impl FnOnce(&mut LayoutEngine) -> (R, EnginePublishOutcome),
    ) -> Option<R> {
        let mut lease = self.take_engine_with_reentry(reentry)?;
        let is_nested = matches!(lease, EngineLease::Nested { .. });
        let engine = lease.engine_mut();
        let (result, publish) = run(engine);
        match publish {
            EnginePublishOutcome::None => {}
            EnginePublishOutcome::StatsOnly => {
                *self.last_layout_stats.borrow_mut() = Some(engine.last_layout_stats().clone());
            }
            EnginePublishOutcome::SeedAndStats => {
                let seed = engine.window_layout_query_seed();
                *self.query_seed.borrow_mut() = seed.clone();
                let next_gen = self.query_seed_generation.get().wrapping_add(1);
                self.query_seed_generation.set(next_gen);
                self.primary_query_seed_stale.set(is_nested);
                // Synchronize every idle pooled query engine now; any lease
                // currently checked out onto a parked call stack retains its
                // older `seed_generation` and resynchronizes on its next use.
                if let Ok(mut pool) = self.reentrant_query_engines.try_borrow_mut() {
                    for pooled in pool.iter_mut() {
                        pooled.engine.synchronize(seed.clone());
                        pooled.seed_generation = next_gen;
                    }
                }
                *self.last_layout_stats.borrow_mut() = Some(engine.last_layout_stats().clone());
            }
        }
        drop(lease);
        Some(result)
    }

    #[cfg(test)]
    fn with_engine<R>(&self, run: impl FnOnce(&mut LayoutEngine) -> R) -> Option<R> {
        self.with_engine_inner(
            neovm_core::emacs_core::eval::RedisplayPassReentry::PrimaryOnly,
            |engine| (run(engine), EnginePublishOutcome::SeedAndStats),
        )
    }

    fn with_engine_with_reentry<R>(
        &self,
        reentry: neovm_core::emacs_core::eval::RedisplayPassReentry,
        run: impl FnOnce(&mut LayoutEngine) -> (R, EnginePublishOutcome),
    ) -> Option<R> {
        self.with_engine_inner(reentry, run)
    }

    pub fn resolved_scroll_preview(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        inputs: Vec<neomacs_display_protocol::input_progress::InputReceipt>,
    ) -> Option<neomacs_display_protocol::scroll_coverage::ResolvedScrollIntent> {
        match &*self.engine.try_borrow().ok()? {
            // A completed display has no pending scroll preview.
            EngineSlot::InPass { .. } => None,
            EngineSlot::Idle(engine) => {
                engine.resolved_scroll_preview(evaluator, frame, window, inputs)
            }
        }
    }

    pub fn maintain_scroll_coverage(
        &self,
        evaluator: &Context,
    ) -> neovm_core::emacs_core::eval::DisplayMaintenanceOutcome {
        self.maintain_scroll_coverage_with_delivery(evaluator, |_| {
            AuxiliaryCoverageDelivery::Disconnected
        })
    }

    pub fn maintain_scroll_coverage_with_delivery(
        &self,
        evaluator: &Context,
        mut deliver: impl FnMut(
            neomacs_display_protocol::scroll_coverage::AuxiliaryScrollCoverage,
        ) -> AuxiliaryCoverageDelivery,
    ) -> neovm_core::emacs_core::eval::DisplayMaintenanceOutcome {
        use neomacs_layout_engine::engine::AuxiliaryPreparation;
        use neovm_core::emacs_core::eval::{
            DisplayMaintenanceOutcome, DisplayMaintenancePublication,
        };
        let Ok(mut slot) = self.engine.try_borrow_mut() else {
            return DisplayMaintenanceOutcome::default();
        };
        let EngineSlot::Idle(engine) = &mut *slot else {
            // Maintenance runs on the next idle owner; the moved engine is
            // the pass's exclusive state.
            return DisplayMaintenanceOutcome::default();
        };
        let started = std::time::Instant::now();
        let (progress, actionable) = maintenance::run_budgeted(
            || {
                let progress = engine.maintain_scroll_coverage(evaluator);
                let actionable = engine.has_actionable_scroll_coverage_publication(evaluator);
                (progress, actionable)
            },
            || started.elapsed(),
        );
        let mut next_wake = progress.map(|progress| progress.next_wake());
        if !actionable {
            return DisplayMaintenanceOutcome {
                next_wake,
                publication: DisplayMaintenancePublication::Idle,
            };
        }
        match engine.prepare_auxiliary_scroll_coverage(evaluator) {
            AuxiliaryPreparation::Ready(prepared) => {
                let update = prepared.clone_update();
                match deliver(update) {
                    AuxiliaryCoverageDelivery::Delivered => {
                        let withdrawal_after_refusal = prepared.refusal_reason().is_some();
                        engine.commit_auxiliary_scroll_coverage(prepared);
                        DisplayMaintenanceOutcome {
                            next_wake,
                            publication: if withdrawal_after_refusal {
                                DisplayMaintenancePublication::Deferred
                            } else {
                                DisplayMaintenancePublication::PublishedNatively
                            },
                        }
                    }
                    AuxiliaryCoverageDelivery::QueueFull => {
                        engine.defer_auxiliary_scroll_coverage(evaluator, prepared, false);
                        let retry = std::time::Duration::from_millis(4);
                        next_wake = Some(next_wake.map_or(retry, |delay| delay.min(retry)));
                        DisplayMaintenanceOutcome {
                            next_wake,
                            publication: DisplayMaintenancePublication::Deferred,
                        }
                    }
                    AuxiliaryCoverageDelivery::Disconnected => {
                        engine.defer_auxiliary_scroll_coverage(evaluator, prepared, true);
                        DisplayMaintenanceOutcome {
                            next_wake,
                            publication: DisplayMaintenancePublication::Deferred,
                        }
                    }
                }
            }
            AuxiliaryPreparation::NoChange => DisplayMaintenanceOutcome {
                next_wake,
                publication: DisplayMaintenancePublication::Idle,
            },
            AuxiliaryPreparation::Refused(_) => DisplayMaintenanceOutcome {
                next_wake,
                publication: DisplayMaintenancePublication::Deferred,
            },
        }
    }

    /// Release all retained layout/query/scroll caches holding
    /// `CollectionReads` observation certificates (or `OwnedRoots`) before a
    /// parallel-era heap transfer or teardown (`Step 11 P3 M1/M2`).
    ///
    /// Keeps `reentrant_query_engine` intact (releasing only its inner
    /// `LayoutEngine`'s caches) so GUI sessions do not pay a system-font scan
    /// stall on the next `window-end` in a scroll hook. Returns an explicit
    /// error instead of silently skipping if either engine is actively
    /// borrowed or `InPass`.
    pub fn release_observation_certificates(
        &self,
    ) -> Result<(), neovm_core::emacs_core::eval::DisplayAuthorityCertificateReleaseError> {
        use neovm_core::emacs_core::eval::DisplayAuthorityCertificateReleaseError;

        let mut slot = self
            .engine
            .try_borrow_mut()
            .map_err(|_| DisplayAuthorityCertificateReleaseError::EngineBusy)?;
        let EngineSlot::Idle(engine) = &mut *slot else {
            return Err(DisplayAuthorityCertificateReleaseError::EngineBusy);
        };
        if self.active_reentrant_queries.get() > 0 {
            return Err(DisplayAuthorityCertificateReleaseError::ReentrantQueryEngineBusy);
        }
        let mut reentrant = self
            .reentrant_query_engines
            .try_borrow_mut()
            .map_err(|_| DisplayAuthorityCertificateReleaseError::ReentrantQueryEngineBusy)?;
        let mut nested_pool = self
            .nested_engines
            .try_borrow_mut()
            .map_err(|_| DisplayAuthorityCertificateReleaseError::EngineBusy)?;

        engine.release_observation_certificates();
        for pooled in reentrant.iter_mut() {
            pooled.engine.release_observation_certificates();
        }
        for nested in nested_pool.iter_mut() {
            nested.release_observation_certificates();
        }
        Ok(())
    }

    /// Construct a runtime without the expensive scalable-font database.
    /// GUI startup enables it explicitly; TTY keeps cell metrics.
    pub fn new_without_font_metrics() -> Self {
        let engine = LayoutEngine::new_without_font_metrics();
        let query_seed = engine.window_layout_query_seed();
        Self {
            engine: RefCell::new(EngineSlot::Idle(Box::new(engine))),
            query_owner: Cell::new(None),
            nested_engines: RefCell::new(Vec::new()),
            reentrant_query_engines: RefCell::new(Vec::new()),
            active_reentrant_queries: Cell::new(0),
            query_seed_generation: Cell::new(0),
            query_config_generation: Cell::new(0),
            busy_refusals: RefCell::new(Vec::new()),
            query_seed: RefCell::new(query_seed),
            primary_query_seed_stale: Cell::new(false),
            shaping_metrics: RefCell::new(FontMetricsService::new()),
            cosmic_metrics_enabled: Cell::new(false),
            font_sizing: Cell::new(FontSizing::native_gui()),
            display_identity: RefCell::new(None),
            last_layout_stats: RefCell::new(None),
        }
    }

    /// Bind every evaluator-thread font opener to this native connection.
    /// Standalone and detached measurement services remain unbound.
    pub fn set_display_identity(&self, identity: GraphicalDisplayIdentity) {
        debug_assert!(
            !self.redisplaying_p(),
            "startup display configuration must not run during a pass"
        );
        if let Ok(mut slot) = self.engine.try_borrow_mut() {
            if let EngineSlot::Idle(engine) = &mut *slot {
                engine.set_display_identity(identity.clone());
            }
        }
        self.shaping_metrics
            .borrow_mut()
            .set_display_identity(identity.clone());
        let config_gen = self.query_config_generation.get().wrapping_add(1);
        self.query_config_generation.set(config_gen);
        for pooled in self.reentrant_query_engines.borrow_mut().iter_mut() {
            pooled.engine.set_display_identity(identity.clone());
            pooled.config_generation = config_gen;
        }
        for nested in self.nested_engines.borrow_mut().iter_mut() {
            nested.set_display_identity(identity.clone());
        }
        *self.display_identity.borrow_mut() = Some(identity);
    }

    pub fn enable_cosmic_metrics(&self) {
        debug_assert!(
            !self.redisplaying_p(),
            "startup display configuration must not run during a pass"
        );
        if let Ok(mut slot) = self.engine.try_borrow_mut() {
            if let EngineSlot::Idle(engine) = &mut *slot {
                engine.enable_cosmic_metrics();
            }
        }
        self.cosmic_metrics_enabled.set(true);
        let config_gen = self.query_config_generation.get().wrapping_add(1);
        self.query_config_generation.set(config_gen);
        let seed_gen = self.query_seed_generation.get();
        // Construct one disjoint query engine at GUI initialization, not from
        // inside the first scroll hook that calls `window-end`. Its independent
        // font service currently performs an eager system-font scan; paying
        // that bounded startup cost here avoids a user-visible callback stall.
        let mut pool = self.reentrant_query_engines.borrow_mut();
        if pool.is_empty() {
            pool.push(PooledQueryEngine {
                engine: Box::new(WindowLayoutQueryEngine::new_without_font_metrics()),
                seed_generation: seed_gen,
                config_generation: config_gen,
            });
        }
        let identity = self.display_identity.borrow().clone();
        let font_sizing = self.font_sizing.get();
        let seed = self.query_seed.borrow().clone();
        for pooled in pool.iter_mut() {
            if let Some(ref identity) = identity {
                pooled.engine.set_display_identity(identity.clone());
            }
            pooled.engine.enable_cosmic_metrics();
            pooled.engine.set_font_sizing(font_sizing);
            pooled.engine.synchronize(seed.clone());
            pooled.seed_generation = seed_gen;
            pooled.config_generation = config_gen;
        }
        drop(pool);
        for nested in self.nested_engines.borrow_mut().iter_mut() {
            if let Some(ref identity) = identity {
                nested.set_display_identity(identity.clone());
            }
            nested.enable_cosmic_metrics();
            nested.set_font_sizing(font_sizing);
        }
    }

    pub fn disable_cosmic_metrics(&self) {
        debug_assert!(
            !self.redisplaying_p(),
            "startup display configuration must not run during a pass"
        );
        if let Ok(mut slot) = self.engine.try_borrow_mut() {
            if let EngineSlot::Idle(engine) = &mut *slot {
                engine.disable_cosmic_metrics();
            }
        }
        self.cosmic_metrics_enabled.set(false);
        let config_gen = self.query_config_generation.get().wrapping_add(1);
        self.query_config_generation.set(config_gen);
        for pooled in self.reentrant_query_engines.borrow_mut().iter_mut() {
            pooled.engine.disable_cosmic_metrics();
            pooled.config_generation = config_gen;
        }
        for nested in self.nested_engines.borrow_mut().iter_mut() {
            nested.disable_cosmic_metrics();
        }
    }

    pub fn set_font_sizing(&self, font_sizing: FontSizing) {
        debug_assert!(
            !self.redisplaying_p(),
            "startup display configuration must not run during a pass"
        );
        if let Ok(mut slot) = self.engine.try_borrow_mut() {
            if let EngineSlot::Idle(engine) = &mut *slot {
                engine.set_font_sizing(font_sizing);
            }
        }
        self.font_sizing.set(font_sizing);
        let config_gen = self.query_config_generation.get().wrapping_add(1);
        self.query_config_generation.set(config_gen);
        for pooled in self.reentrant_query_engines.borrow_mut().iter_mut() {
            pooled.engine.set_font_sizing(font_sizing);
            pooled.config_generation = config_gen;
        }
        for nested in self.nested_engines.borrow_mut().iter_mut() {
            nested.set_font_sizing(font_sizing);
        }
    }

    /// The layout statistics for the last finished presentation attempt
    /// (primary or nested, accepted or aborted), or `LayoutStats::default()`
    /// before the first attempt. Reading the published snapshot consistently
    /// ensures a nested presentation finished during a synchronous query is
    /// still reported after the query releases the primary engine.
    pub fn last_layout_stats(&self) -> neomacs_layout_engine::incremental_layout::LayoutStats {
        self.last_layout_stats.borrow().clone().unwrap_or_default()
    }

    /// Issue #447: the installed font-shaping driver (GNU
    /// `font->driver->shape`). Shapes the gstring through the layout
    /// engine's font system — the same cosmic machinery the row walk uses —
    /// filling the gstring's glyph slots with the font's shaped glyphs
    /// (ligature glyphs included).
    pub fn shape_gstring(
        &self,
        mut gstring: neovm_core::Value,
        direction: neovm_core::Value,
    ) -> neovm_core::emacs_core::font::GstringShapeOutcome {
        // The driver fires DURING the layout walk (auto-composition inside a
        // redisplay), when the engine and its font metrics are already
        // mutably borrowed — shape through this disjoint instance instead.
        neomacs_layout_engine::font::metrics::FontMetricsService::shape_gstring_through_font(
            &mut self.shaping_metrics.borrow_mut(),
            &mut gstring,
            direction,
        )
    }

    /// The installed `font->driver->text_extents` seam (GNU
    /// `font_fill_lglyph_metrics`): encoded code and unshaped extents for
    /// one character of an opened font object.  Uses the same disjoint
    /// shaping-metrics instance the shaping driver uses, so a call from a
    /// gstring constructor during a layout/redisplay borrow cannot conflict
    /// with the engine.
    pub fn glyph_text_metrics(
        &self,
        font: neovm_core::Value,
        ch: u32,
    ) -> Option<neovm_core::display_vocab::GlyphTextMetrics> {
        let desc = neovm_core::emacs_core::font::font_object_descriptor(&font)?;
        let ch = char::from_u32(ch)?;
        let metrics = self
            .shaping_metrics
            .borrow_mut()
            .gstring_glyph_metrics_for_opened_font(&desc, ch)?;
        Some(neovm_core::display_vocab::GlyphTextMetrics {
            code: metrics.code,
            width: metrics.extents.advance_px as i64,
            lbearing: metrics.extents.lbearing_px as i64,
            rbearing: metrics.extents.rbearing_px as i64,
            ascent: metrics.extents.ascent_px as i64,
            descent: metrics.extents.descent_px as i64,
        })
    }

    /// Face id and arena epoch redisplay sealed for a buffer position.
    ///
    /// `font-at` can run while redisplay still holds the engine (a mode line,
    /// for example). That borrow must miss instead of panicking: the caller
    /// keeps the implicit fontset until the sealed arena is free to read.
    pub fn realized_fontset_for_lisp_pos(
        &self,
        evaluator: &mut Context,
        frame: FrameId,
        window: WindowId,
        lisp_pos: i64,
    ) -> Option<neovm_core::emacs_core::eval::font_shape::RealizedFaceRef> {
        // While a pass owns the engine (InPass), the committed path cannot
        // answer: `font-at` from a redisplay callback must miss, exactly like
        // a live borrow conflict, instead of waiting on or aliasing the moved
        // engine.
        let Ok(mut slot) = self.engine.try_borrow_mut() else {
            return None;
        };
        let EngineSlot::Idle(engine) = &mut *slot else {
            return None;
        };
        engine.realized_fontset_for_lisp_pos(evaluator, frame, window, lisp_pos)
    }

    /// The fonts that the realized fontsets of FRAME have opened. A pass that
    /// owns the engine has none to show, as in [`Self::realized_fontset_for_lisp_pos`].
    pub fn opened_fontset_fonts(
        &self,
        frame: FrameId,
    ) -> Vec<neovm_core::emacs_core::fontset::OpenedFontsetFonts> {
        let Ok(slot) = self.engine.try_borrow() else {
            return Vec::new();
        };
        let EngineSlot::Idle(engine) = &*slot else {
            return Vec::new();
        };
        engine
            .font_metrics_service()
            .map(|fonts| fonts.opened_fontset_fonts(frame))
            .unwrap_or_default()
    }

    /// Produce one logical frame through the presentation engine.
    pub fn prepare_frame(
        &self,
        evaluator: &mut Context,
        frame_id: FrameId,
        purpose: FrameLayoutPurpose,
    ) -> Option<PreparedFrameDisplay> {
        // The whole attempt owns the engine by value; the authority publishes
        // only the completed seed/statistics. A second attempt while InPass
        // returns None (GNU's redisplaying_p no-op).
        let reentry = evaluator.redisplay_pass_reentry();
        let (attempt, selected_window_chrome_generated) =
            self.with_engine_with_reentry(reentry, |engine| {
                let attempt = match purpose {
                    FrameLayoutPurpose::Redisplay => {
                        engine.redisplay_frame_attempt(evaluator, frame_id)
                    }
                    FrameLayoutPurpose::Snapshot => {
                        engine.snapshot_frame_attempt(evaluator, frame_id)
                    }
                };
                let selected_chrome =
                    evaluator
                        .frame_manager()
                        .get(frame_id)
                        .is_some_and(|frame| {
                            engine.last_pass_generated_chrome_for(frame.selected_window)
                        });
                let publish = match &attempt {
                    FrameLayoutAttempt::Prepared(_) => EnginePublishOutcome::SeedAndStats,
                    FrameLayoutAttempt::Aborted => EnginePublishOutcome::StatsOnly,
                };
                ((attempt, selected_chrome), publish)
            })?;

        match attempt {
            FrameLayoutAttempt::Prepared(state) => Some(PreparedFrameDisplay {
                ticket: PreparedPresentationTicket {
                    frame_id,
                    presentation: PresentationId::new(state.presentation_id.get()),
                },
                state,
                selected_window_chrome_generated,
            }),
            FrameLayoutAttempt::Aborted => None,
        }
    }

    /// Answer a nested preparation using the geometry already committed in
    /// Context. The caller has stored the echo text; an active producer must
    /// keep its window bounds and starts stable until its walk finishes.
    ///
    /// Nil is the ordinary unchanged-height result. The next complete
    /// redisplay still requests mini geometry and runs the full producer.
    /// A whole-pass lease can use this answer without borrowing its engine.
    pub fn retain_committed_minibuffer_geometry() -> EvalResult {
        Ok(Value::NIL)
    }

    /// Prepare only mini/echo geometry before the owned hook pass. An idle
    /// engine runs the full producer; a nested request keeps committed
    /// geometry. Neither answer publishes a paint ticket. Producer Flow still
    /// belongs to the enclosing transaction.
    pub fn prepare_minibuffer_geometry(
        &self,
        evaluator: &mut Context,
        request: neovm_core::emacs_core::eval::RedisplayMiniGeometryRequest,
    ) -> Result<neovm_core::emacs_core::Value, neovm_core::emacs_core::error::Flow> {
        // Mini preparation is not a completed frame display, so it must not
        // publish the query seed. The InPass branch, and a re-entry that
        // finds the engine RefCell already held, keep committed geometry.
        // A fontification callback in a synchronous window-end query can
        // rebind inhibit-redisplay and call message. GNU accepts a
        // same-height message here; a Rust borrow conflict is not a Lisp
        // error and must not start a second preparatory walk.
        // A taller message remains a known divergence (N-mini-taller-message):
        // GNU grows the mini window synchronously. This answer does not.
        let reentry = evaluator.redisplay_pass_reentry();
        if reentry == neovm_core::emacs_core::eval::RedisplayPassReentry::PrimaryOnly {
            let nested = match self.engine.try_borrow() {
                Err(_) => true,
                Ok(slot) => slot.in_pass(),
            };
            if nested {
                return Self::retain_committed_minibuffer_geometry();
            }
        }
        match self.with_engine_inner(reentry, |engine| {
            (
                engine.prepare_minibuffer_geometry(evaluator, request),
                EnginePublishOutcome::None,
            )
        }) {
            Some(result) => result,
            None => Self::retain_committed_minibuffer_geometry(),
        }
    }

    /// Run the canonical row producer for one synchronous logical query.
    pub fn query_window(
        &self,
        evaluator: &mut Context,
        frame_id: FrameId,
        window_id: WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
    ) -> WindowLayoutQueryOutcome {
        self.query_window_with_policy(
            evaluator,
            frame_id,
            window_id,
            scope,
            &neomacs_layout_engine::RowsQueryPolicy::disabled(),
        )
    }

    /// A query from an owner while ANOTHER owner's redisplay is in progress:
    /// answered from the disjoint committed engine only, never the
    /// presentation engine, so the redisplaying owner's next pass (possibly a
    /// retry after a park between passes) still finds it (C4b-redisplay R4).
    pub fn query_window_committed(
        &self,
        evaluator: &mut Context,
        frame_id: FrameId,
        window_id: WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
    ) -> WindowLayoutQueryOutcome {
        let Some(mut lease) = self.acquire_reentrant_query_engine() else {
            return WindowLayoutQueryOutcome::LayoutBusy;
        };
        match lease
            .engine_mut()
            .query_window_layout(evaluator, frame_id, window_id, scope)
        {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(failure) => WindowLayoutQueryOutcome::Failed(failure),
        }
    }

    /// Immutable admission selection belongs to this query's boxed adapter.
    /// The disjoint reentrant engine retains its explicit disabled wrapper.
    pub fn query_window_with_policy(
        &self,
        evaluator: &mut Context,
        frame_id: FrameId,
        window_id: WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
        policy: &neomacs_layout_engine::RowsQueryPolicy,
    ) -> WindowLayoutQueryOutcome {
        // The common path reuses the warm presentation engine while it is
        // idle. A nested callback, or another owner during InPass, takes a
        // disjoint pooled query engine lease below.
        if let Ok(mut slot) = self.engine.try_borrow_mut() {
            if let EngineSlot::Idle(engine) = &mut *slot {
                let _query_owner = QueryOwnerGuard::enter(self);
                if self.primary_query_seed_stale.replace(false) {
                    engine.synchronize_window_layout_query_seed(self.query_seed.borrow().clone());
                }
                return match engine
                    .query_window_layout_with_policy(evaluator, frame_id, window_id, scope, policy)
                {
                    Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                    Err(failure) => WindowLayoutQueryOutcome::Failed(failure),
                };
            }
        }

        // GNU's `Fwindow_end` / `pos_visible_p` / `window_text_pixel_size`
        // each own a stack-local display iterator (`struct it`). Model that
        // ownership directly with a pooled, RAII-leased query engine that has
        // no renderer presentation state and cannot alias the already-borrowed
        // frame transaction or outer query.
        let Some(mut lease) = self.acquire_reentrant_query_engine() else {
            return WindowLayoutQueryOutcome::LayoutBusy;
        };
        match lease
            .engine_mut()
            .query_window_layout(evaluator, frame_id, window_id, scope)
        {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(failure) => WindowLayoutQueryOutcome::Failed(failure),
        }
    }

    /// Acquire an RAII lease over a disjoint [`WindowLayoutQueryEngine`],
    /// popping a warm pooled instance or constructing a fresh one if all pooled
    /// engines are already in use on outer stack frames, up to
    /// [`MAX_ACTIVE_REENTRANT_QUERIES`].
    fn acquire_reentrant_query_engine(&self) -> Option<QueryEngineLease<'_>> {
        let active = self.active_reentrant_queries.get();
        if active >= MAX_ACTIVE_REENTRANT_QUERIES {
            return None;
        }
        let seed_gen = self.query_seed_generation.get();
        let config_gen = self.query_config_generation.get();
        let mut pooled = match self.reentrant_query_engines.borrow_mut().pop() {
            Some(pooled) => pooled,
            None => {
                let mut engine = if self.cosmic_metrics_enabled.get() {
                    WindowLayoutQueryEngine::new()
                } else {
                    WindowLayoutQueryEngine::new_without_font_metrics()
                };
                if let Some(identity) = self.display_identity.borrow().as_ref() {
                    engine.set_display_identity(identity.clone());
                }
                engine.set_font_sizing(self.font_sizing.get());
                engine.synchronize(self.query_seed.borrow().clone());
                PooledQueryEngine {
                    engine: Box::new(engine),
                    seed_generation: seed_gen,
                    config_generation: config_gen,
                }
            }
        };
        if pooled.config_generation != config_gen {
            if let Some(identity) = self.display_identity.borrow().as_ref() {
                pooled.engine.set_display_identity(identity.clone());
            }
            if self.cosmic_metrics_enabled.get() {
                pooled.engine.enable_cosmic_metrics();
            } else {
                pooled.engine.disable_cosmic_metrics();
            }
            pooled.engine.set_font_sizing(self.font_sizing.get());
            pooled.config_generation = config_gen;
        }
        if pooled.seed_generation != seed_gen {
            pooled.engine.synchronize(self.query_seed.borrow().clone());
            pooled.seed_generation = seed_gen;
        }
        self.active_reentrant_queries.set(active + 1);
        Some(QueryEngineLease {
            runtime: self,
            pooled: Some(pooled),
        })
    }
}

impl neovm_core::emacs_core::eval::DisplayAuthority for RedisplayRuntime {
    fn release_observation_certificates(
        &self,
    ) -> Result<(), neovm_core::emacs_core::eval::DisplayAuthorityCertificateReleaseError> {
        RedisplayRuntime::release_observation_certificates(self)
    }
}

#[cfg(test)]
#[path = "redisplay/tests/engine_slot_test.rs"]
mod engine_slot_tests;

#[cfg(test)]
#[path = "redisplay/tests/activation_retirement_test.rs"]
mod activation_retirement_tests;
