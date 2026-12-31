//! R3 rows: the frontend seams are registered once per World, reached by any
//! owner through a forwarder, lent for exactly one call, and busy to every
//! other caller while lent.

use super::*;
use crate::emacs_core::eval::data::window_layout_query::WindowLayoutQueryAdapter;
use crate::emacs_core::eval::redisplay_hooks::RedisplayMiniGeometrySource;
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use crate::emacs_core::subr::SubrSpec;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

// Each nextest row runs in its own process, so per-row statics are private.
static REDISPLAYS: AtomicUsize = AtomicUsize::new(0);
static PREPARES: AtomicUsize = AtomicUsize::new(0);
static SHAPES: AtomicUsize = AtomicUsize::new(0);
static QUERIES: AtomicUsize = AtomicUsize::new(0);

struct CountingDriver;

impl FontDriver for CountingDriver {
    fn shape_gstring(&mut self, _: &mut Context, _: Value, _: Value) -> GstringShapeOutcome {
        GstringShapeOutcome::Shaped(SHAPES.fetch_add(1, Ordering::SeqCst) as i64 + 1)
    }

    fn glyph_text_metrics(
        &mut self,
        _: &mut Context,
        _: Value,
        _: u32,
    ) -> Option<GlyphTextMetrics> {
        None
    }

    fn realized_fontset(
        &mut self,
        _: &mut Context,
        _: FrameId,
        _: WindowId,
        _: i64,
    ) -> Option<crate::emacs_core::eval::font_shape::RealizedFaceRef> {
        Some(crate::emacs_core::eval::font_shape::RealizedFaceRef {
            face_id: 7,
            epoch: 1,
            frame_font: false,
        })
    }

    fn opened_fontset_fonts(
        &mut self,
        _eval: &mut Context,
        _frame_id: FrameId,
    ) -> Vec<crate::emacs_core::eval::data::fontset_state::OpenedFontsetFonts> {
        Vec::new()
    }
}

/// Main's driver for the busy row: shaping yields to a worker whose own
/// shaping finds the World driver lent.
struct YieldingDriver;

impl FontDriver for YieldingDriver {
    fn shape_gstring(&mut self, eval: &mut Context, _: Value, _: Value) -> GstringShapeOutcome {
        let worker = eval
            .eval_str("(thread-join (make-thread (lambda () (r3-worker-shape))))")
            .unwrap();
        assert_eq!(
            print_value(&worker),
            "not-shapable",
            "the lent driver is busy"
        );
        GstringShapeOutcome::Shaped(1)
    }

    fn glyph_text_metrics(
        &mut self,
        _: &mut Context,
        _: Value,
        _: u32,
    ) -> Option<GlyphTextMetrics> {
        None
    }

    fn realized_fontset(
        &mut self,
        _: &mut Context,
        _: FrameId,
        _: WindowId,
        _: i64,
    ) -> Option<crate::emacs_core::eval::font_shape::RealizedFaceRef> {
        None
    }

    fn opened_fontset_fonts(
        &mut self,
        _eval: &mut Context,
        _frame_id: FrameId,
    ) -> Vec<crate::emacs_core::eval::data::fontset_state::OpenedFontsetFonts> {
        Vec::new()
    }
}

fn worker_shape(context: &mut Context) -> EvalResult {
    let outcome = context
        .with_font_driver(|eval, driver| driver.shape_gstring(eval, Value::NIL, Value::NIL))
        .expect("the worker's adopted driver");
    Ok(Value::symbol(match outcome {
        GstringShapeOutcome::Shaped(_) => "shaped",
        GstringShapeOutcome::NeedLargerGlyphs => "larger",
        GstringShapeOutcome::NotShapable => "not-shapable",
    }))
}

fn worker_query(context: &mut Context) -> EvalResult {
    Ok(Value::symbol(outcome_name(&query_once(context))))
}

fn worker_prepare(context: &mut Context) -> EvalResult {
    prepare_once(context)
}

static X_RUNS: AtomicUsize = AtomicUsize::new(0);
static Y_RUNS: AtomicUsize = AtomicUsize::new(0);

/// Steps 3-4 of the lost-update row on a second owner: re-register the
/// redisplay seam as Y, then lend Y and park inside it until main's loan of
/// the old seam has returned.
fn worker_reregister_and_lend(context: &mut Context) -> EvalResult {
    context.install_frontend_redisplay_painting(|eval| {
        Y_RUNS.fetch_add(1, Ordering::SeqCst);
        eval.eval_str("(progn (setq r3-in-y t) (while (null r3-a-returned) (thread-yield)))")
            .unwrap();
    });
    redisplay_once(context);
    Ok(Value::T)
}

fn green() -> Context {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::force_jit_off_for_test(true);
    let mut context =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    context.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "r3-worker-adopt-and-call",
        worker_adopt_and_call
    )));
    context.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "r3-worker-redisplay",
        worker_redisplay
    )));
    context.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "r3-worker-without-frontend",
        worker_without_frontend
    )));
    context.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "r1057-worker-release-scope",
        worker_out_of_order_release_scope
    )));
    context.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "r3-worker-shape",
        worker_shape
    )));
    context.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "r3-worker-query",
        worker_query
    )));
    context.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "r3-worker-prepare",
        worker_prepare
    )));
    context.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "r3-worker-reregister-and-lend",
        worker_reregister_and_lend
    )));
    context
        .eval_str("(progn (defvar r3-in-y nil) (defvar r3-a-returned nil) (defvar r3-worker nil))")
        .unwrap();
    context.start_green_threads().unwrap();
    context
}

fn install_counting_frontend(context: &mut Context) {
    context.install_frontend_redisplay_painting(|_| {
        REDISPLAYS.fetch_add(1, Ordering::SeqCst);
    });
    context.install_frontend_redisplay_prepare(|_, _| {
        PREPARES.fetch_add(1, Ordering::SeqCst);
        Ok(Value::T)
    });
    context.install_frontend_font_driver(Box::new(CountingDriver));
    context
        .install_frontend_window_layout_query(|_, _, _, _| {
            QUERIES.fetch_add(1, Ordering::SeqCst);
            WindowLayoutQueryOutcome::Unavailable
        })
        .expect("no query is running");
}

/// Run this owner's `redisplay_fn` the way `Context::redisplay` does: take
/// the field for the call and put it back.
fn redisplay_once(context: &mut Context) {
    let callback = context.redisplay_fn.take().expect("a redisplay seam");
    callback(context);
    context.redisplay_fn = Some(callback);
}

fn prepare_once(context: &mut Context) -> EvalResult {
    let buffer = context
        .edit
        .buffers
        .current_buffer_id()
        .expect("a current buffer");
    let request = RedisplayMiniGeometryRequest {
        frame: FrameId(1),
        window: WindowId(1),
        buffer,
        source: RedisplayMiniGeometrySource::EchoArea,
        exact: false,
    };
    let mut callback = context.redisplay_prepare_fn.take().expect("a prepare seam");
    let result = callback(context, request);
    context.redisplay_prepare_fn = Some(callback);
    result
}

fn query_once(context: &mut Context) -> WindowLayoutQueryOutcome {
    use crate::emacs_core::eval::data::window_layout_query::{LayoutQueryEntry, LayoutQueryExit};
    match context.enter_window_layout_query() {
        LayoutQueryEntry::Unavailable => WindowLayoutQueryOutcome::Unavailable,
        LayoutQueryEntry::Busy => WindowLayoutQueryOutcome::LayoutBusy,
        LayoutQueryEntry::Exclusive { mut callback, take } => {
            let outcome = callback(
                context,
                FrameId(1),
                WindowId(1),
                WindowLayoutQueryScope::Viewport,
            );
            context.finish_window_layout_query(LayoutQueryExit::Exclusive { callback, take });
            outcome
        }
        LayoutQueryEntry::Reentrant { callback, token } => {
            let outcome = callback(
                context,
                FrameId(1),
                WindowId(1),
                WindowLayoutQueryScope::Viewport,
            );
            context.finish_window_layout_query(LayoutQueryExit::Reentrant(token));
            outcome
        }
    }
}

fn outcome_name(outcome: &WindowLayoutQueryOutcome) -> &'static str {
    match outcome {
        WindowLayoutQueryOutcome::Ready(_) => "ready",
        WindowLayoutQueryOutcome::Unavailable => "unavailable",
        WindowLayoutQueryOutcome::LayoutBusy => "busy",
        WindowLayoutQueryOutcome::Failed(_) => "failed",
    }
}

/// A Green worker's `Context` holds forwarders to the World's seams from
/// construction. It calls each once.
fn worker_adopt_and_call(context: &mut Context) -> EvalResult {
    // A Green owner adopts the World's seams at construction (R4).
    assert!(context.redisplay_fn.is_some());
    assert!(context.redisplay_prepare_fn.is_some());
    assert!(context.font_driver.is_some());
    assert!(matches!(
        context.window_layout_query_adapter,
        WindowLayoutQueryAdapter::Reentrant {
            active_depth: 0,
            ..
        }
    ));

    let before = REDISPLAYS.load(Ordering::SeqCst);
    redisplay_once(context);
    let redisplayed = REDISPLAYS.load(Ordering::SeqCst) - before;
    let prepared = prepare_once(context)?;
    let shaped = context
        .with_font_driver(|eval, driver| driver.shape_gstring(eval, Value::NIL, Value::NIL))
        .expect("the adopted driver");
    let GstringShapeOutcome::Shaped(shaped) = shaped else {
        panic!("the World driver shapes: {shaped:?}");
    };
    let fontset = context
        .with_font_driver(|eval, driver| driver.realized_fontset(eval, FrameId(1), WindowId(1), 1))
        .flatten()
        .expect("the World driver answers");
    let queried = query_once(context);
    Ok(Value::list(vec![
        Value::fixnum(redisplayed as i64),
        prepared,
        Value::fixnum(shaped),
        Value::fixnum(i64::from(fontset.face_id)),
        Value::symbol(outcome_name(&queried)),
    ]))
}

/// A worker's redisplay while main's seam is lent: report whether the real
/// callback ran.
fn worker_redisplay(context: &mut Context) -> EvalResult {
    let before = REDISPLAYS.load(Ordering::SeqCst);
    redisplay_once(context);
    Ok(Value::fixnum(
        (REDISPLAYS.load(Ordering::SeqCst) - before) as i64,
    ))
}

#[test]
fn frontend_seams_registered_on_main_are_reachable_from_a_second_owner() {
    let mut main = green();
    install_counting_frontend(&mut main);

    let value = main
        .eval_str("(thread-join (make-thread (lambda () (r3-worker-adopt-and-call))))")
        .unwrap();
    // One redisplay, the real preparation's `t`, the first shape, the
    // driver's fontset, and the real query's own answer (not `busy`).
    assert_eq!(print_value(&value), "(1 t 1 7 unavailable)");
    assert_eq!(REDISPLAYS.load(Ordering::SeqCst), 1);
    assert_eq!(PREPARES.load(Ordering::SeqCst), 1);
    assert_eq!(SHAPES.load(Ordering::SeqCst), 1);
    assert_eq!(QUERIES.load(Ordering::SeqCst), 1);

    // Main still reaches the same registrations after the worker returned
    // them: the loans put every seam back.
    redisplay_once(&mut main);
    assert_eq!(REDISPLAYS.load(Ordering::SeqCst), 2);
    assert!(matches!(
        query_once(&mut main),
        WindowLayoutQueryOutcome::Unavailable
    ));
    assert_eq!(QUERIES.load(Ordering::SeqCst), 2);
}

#[test]
fn a_lent_seam_is_busy_to_another_owner_and_runs_once() {
    let mut main = green();
    // Main's real redisplay yields the Baton to a worker mid-call, as a
    // fontification or hook running Lisp may. The worker's forwarder finds
    // the seam lent and does not run it.
    main.install_frontend_redisplay_painting(|eval| {
        REDISPLAYS.fetch_add(1, Ordering::SeqCst);
        let worker = eval
            .eval_str("(thread-join (make-thread (lambda () (r3-worker-redisplay))))")
            .unwrap();
        assert_eq!(print_value(&worker), "0", "the lent seam is busy");
    });
    redisplay_once(&mut main);
    assert_eq!(REDISPLAYS.load(Ordering::SeqCst), 1);

    // The other three seams, each lent by main while a real worker probes it.
    main.install_frontend_font_driver(Box::new(YieldingDriver));
    let outer = main
        .with_font_driver(|eval, driver| driver.shape_gstring(eval, Value::NIL, Value::NIL))
        .expect("main's driver");
    assert_eq!(outer, GstringShapeOutcome::Shaped(1));

    main.install_frontend_window_layout_query(|eval, _, _, _| {
        QUERIES.fetch_add(1, Ordering::SeqCst);
        let worker = eval
            .eval_str("(thread-join (make-thread (lambda () (r3-worker-query))))")
            .unwrap();
        assert_eq!(print_value(&worker), "busy", "the lent query is busy");
        WindowLayoutQueryOutcome::Unavailable
    })
    .unwrap();
    assert!(matches!(
        query_once(&mut main),
        WindowLayoutQueryOutcome::Unavailable
    ));
    assert_eq!(QUERIES.load(Ordering::SeqCst), 1);

    // Same-owner nested layout queries re-enter cleanly up to the depth bound
    // (issue #1144), while a second owner still sees LayoutBusy above.
    let nested_depth = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let nested_depth_cb = nested_depth.clone();
    main.install_frontend_window_layout_query(move |eval, _, _, _| {
        let depth = nested_depth_cb.get() + 1;
        nested_depth_cb.set(depth);
        if depth < 3 {
            let inner = query_once(eval);
            assert!(
                matches!(inner, WindowLayoutQueryOutcome::Unavailable),
                "same-owner nested layout query at depth {depth} must not return LayoutBusy"
            );
        }
        WindowLayoutQueryOutcome::Unavailable
    })
    .unwrap();
    assert!(matches!(
        query_once(&mut main),
        WindowLayoutQueryOutcome::Unavailable
    ));
    assert_eq!(nested_depth.get(), 3);

    main.install_frontend_redisplay_prepare(|eval, _| {
        PREPARES.fetch_add(1, Ordering::SeqCst);
        let worker = eval
            .eval_str("(thread-join (make-thread (lambda () (r3-worker-prepare))))")
            .unwrap();
        assert!(
            worker.is_nil(),
            "a busy preparation keeps the committed geometry"
        );
        Ok(Value::T)
    });
    assert_eq!(prepare_once(&mut main).unwrap(), Value::T);
    assert_eq!(PREPARES.load(Ordering::SeqCst), 1);
}

#[test]
fn a_seam_comes_back_after_its_call_unwinds() {
    let mut main = green();
    main.install_frontend_redisplay_painting(|_| {
        if REDISPLAYS.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("first redisplay unwinds");
        }
    });
    let callback = main.redisplay_fn.take().unwrap();
    assert!(catch_unwind(AssertUnwindSafe(|| callback(&mut main))).is_err());
    main.redisplay_fn = Some(callback);
    // The loan's drop put the seam back: the second call runs it.
    redisplay_once(&mut main);
    assert_eq!(REDISPLAYS.load(Ordering::SeqCst), 2);
}

#[test]
fn installing_while_lent_replaces_the_seam() {
    let mut main = green();
    main.install_frontend_redisplay_painting(|eval| {
        REDISPLAYS.fetch_add(1, Ordering::SeqCst);
        eval.install_frontend_redisplay_painting(|_| {
            REDISPLAYS.fetch_add(100, Ordering::SeqCst);
        });
    });
    redisplay_once(&mut main);
    assert_eq!(REDISPLAYS.load(Ordering::SeqCst), 1);
    // The replacement installed during the call is the registration now;
    // the restore dropped the old seam instead of putting it back.
    redisplay_once(&mut main);
    assert_eq!(REDISPLAYS.load(Ordering::SeqCst), 101);
}

/// A Green owner built in a World without a frontend holds no display seam.
fn worker_without_frontend(context: &mut Context) -> EvalResult {
    assert!(context.redisplay_fn.is_none());
    assert!(context.redisplay_prepare_fn.is_none());
    assert!(context.font_driver.is_none());
    assert!(matches!(
        context.window_layout_query_adapter,
        WindowLayoutQueryAdapter::Unavailable
    ));
    Ok(Value::T)
}

#[test]
fn a_worker_in_a_world_without_a_frontend_has_no_display() {
    let mut main = green();
    let value = main
        .eval_str("(thread-join (make-thread (lambda () (r3-worker-without-frontend))))")
        .unwrap();
    assert_eq!(print_value(&value), "t");
    assert!(main.redisplay_fn.is_none());
}

#[test]
fn a_loan_returning_after_re_registration_never_overwrites_the_new_seam() {
    let mut main = green();
    // 1-2. Main lends X and parks inside it while a worker runs.
    main.install_frontend_redisplay_painting(|eval| {
        X_RUNS.fetch_add(1, Ordering::SeqCst);
        eval.eval_str(
            "(progn (setq r3-worker (make-thread (lambda () (r3-worker-reregister-and-lend)))) \
                    (while (null r3-in-y) (thread-yield)))",
        )
        .unwrap();
    });
    // 3-4 happen on the worker (re-register as Y, lend Y, park in Y).
    // 5. Main returns from X while the worker still holds its loan of Y.
    redisplay_once(&mut main);
    assert_eq!(X_RUNS.load(Ordering::SeqCst), 1);
    assert_eq!(Y_RUNS.load(Ordering::SeqCst), 1);
    // 6. The worker returns from Y and restores it.
    main.eval_str("(progn (setq r3-a-returned t) (thread-join r3-worker))")
        .unwrap();
    // The replacement won: main's next redisplay runs Y, not X.
    redisplay_once(&mut main);
    assert_eq!(X_RUNS.load(Ordering::SeqCst), 1, "the old seam was dropped");
    assert_eq!(
        Y_RUNS.load(Ordering::SeqCst),
        2,
        "the new seam is registered"
    );
}

static PROBE_DROPS: AtomicUsize = AtomicUsize::new(0);

/// A seam capture whose Drop reaches the registry, as a frontend's teardown
/// might. Dropping it inside the registry borrow would fail the probe.
struct RegistryProbe(*const std::cell::RefCell<FrontendSeams>);

impl Drop for RegistryProbe {
    fn drop(&mut self) {
        // SAFETY: the row keeps the World (and so this cell) alive past every
        // probe's drop; the pointer is only read on this thread.
        let cell = unsafe { &*self.0 };
        assert!(
            cell.try_borrow_mut().is_ok(),
            "a seam dropped while the registry was borrowed"
        );
        PROBE_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn a_replaced_seam_drops_outside_the_registry_borrow() {
    let mut main = green();
    let cell: *const std::cell::RefCell<FrontendSeams> = main.world_lease().frontend_seams();

    // Replaced while Ready: `register` hands the old seam back to drop.
    let probe = RegistryProbe(cell);
    main.install_frontend_redisplay_painting(move |_| {
        let _ = &probe;
    });
    main.install_frontend_redisplay_painting(|_| {});
    assert_eq!(PROBE_DROPS.load(Ordering::SeqCst), 1);

    // Replaced while lent: the returning loan drops the superseded seam.
    let probe = RegistryProbe(cell);
    main.install_frontend_redisplay_painting(move |eval| {
        let _ = &probe;
        eval.install_frontend_redisplay_painting(|_| {});
    });
    redisplay_once(&mut main);
    assert_eq!(PROBE_DROPS.load(Ordering::SeqCst), 2);
}

static HEAP_PROBE_DROPS: AtomicUsize = AtomicUsize::new(0);

/// A seam capture whose Drop needs the World's heap.
struct HeapProbe;

impl Drop for HeapProbe {
    fn drop(&mut self) {
        assert!(
            neovm_value::tagged::gc::tagged_heap_is_installed(),
            "the seam dropped after its World's heap left this thread"
        );
        let value = Value::list(vec![Value::fixnum(1)]);
        assert!(value.is_cons(), "the heap still allocates");
        HEAP_PROBE_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn shutdown_drops_the_seams_before_the_heap_is_reclaimed() {
    crate::test_utils::init_test_tracing();
    let mut context =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let probe = HeapProbe;
    context.install_frontend_redisplay_painting(move |_| {
        let _ = &probe;
    });
    Box::new(context).shutdown().expect("orderly shutdown");
    assert_eq!(HEAP_PROBE_DROPS.load(Ordering::SeqCst), 1);
}

// C4b-redisplay R4. The redisplay rows need the display layer and live in
// neovm-core (`worker_redisplay_test.rs`).

#[test]
fn the_host_service_marker_belongs_to_the_thread_that_drives_the_turn() {
    let main = green();
    let held = main
        .enter_host_service_turn_for_test()
        .expect("a started Green runtime");
    assert!(main.in_host_service_turn(), "the driving thread is inside");
    assert!(crate::emacs_core::eval::host_service_turn_active_here());
    // A worker laying out on its own thread meanwhile is not inside the turn
    // (R2 invariant I2 is a same-thread property).
    let elsewhere = std::thread::spawn(crate::emacs_core::eval::host_service_turn_active_here)
        .join()
        .unwrap();
    assert!(!elsewhere, "another OS thread is not inside main's turn");
    drop(held);
    assert!(!main.in_host_service_turn());
    assert!(!crate::emacs_core::eval::host_service_turn_active_here());
}

#[test]
fn callback_state_and_nested_release_scope_transitions_are_exact() {
    let mut main = green();
    assert_eq!(
        main.redisplay_pass_reentry(),
        RedisplayPassReentry::PrimaryOnly
    );
    assert!(!main.redisplay_callback_in_progress());
    assert!(!main.redisplay_callback_blocks_current_owner());

    main.with_redisplay_callback_scope(|eval| {
        assert!(eval.redisplay_callback_in_progress());
        assert!(eval.redisplay_callback_blocks_current_owner());
        assert_eq!(
            eval.redisplay_pass_reentry(),
            RedisplayPassReentry::PrimaryOnly
        );

        // `recursive_edit_1` / `call_debugger` release unblocks same-owner
        // nested passes and authorizes nested same-thread engine leasing.
        eval.with_nested_redisplay_release_scope(|eval| {
            assert!(!eval.redisplay_callback_in_progress());
            assert!(!eval.redisplay_callback_blocks_current_owner());
            assert_eq!(
                eval.redisplay_pass_reentry(),
                RedisplayPassReentry::AllowSameThreadNested
            );

            // Inner callback re-arms `Active` at depth 2 while preserving
            // `AllowSameThreadNested` for its engine lease, then restores
            // `ReleasedForNested` at depth 1 on normal exit or panic.
            eval.with_redisplay_callback_scope(|eval| {
                assert!(eval.redisplay_callback_in_progress());
                assert!(eval.redisplay_callback_blocks_current_owner());
                assert_eq!(
                    eval.redisplay_pass_reentry(),
                    RedisplayPassReentry::AllowSameThreadNested
                );
            });
            assert!(!eval.redisplay_callback_blocks_current_owner());

            let panicked = catch_unwind(AssertUnwindSafe(|| {
                eval.with_redisplay_callback_scope(|_| panic!("inner callback unwind"));
            }));
            assert!(panicked.is_err());
            assert!(!eval.redisplay_callback_blocks_current_owner());
        });
    });

    assert_eq!(
        main.redisplay_pass_reentry(),
        RedisplayPassReentry::PrimaryOnly
    );
    assert!(!main.redisplay_callback_in_progress());
    assert!(!main.redisplay_callback_blocks_current_owner());
}

fn worker_out_of_order_release_scope(context: &mut Context) -> EvalResult {
    context.with_nested_redisplay_release_scope(|eval| {
        assert_eq!(
            eval.redisplay_pass_reentry(),
            RedisplayPassReentry::AllowSameThreadNested
        );
        // Wait until Main exits its own release scope first (FIFO order).
        eval.eval_str(
            "(progn
               (setq r1057-worker-entered t)
               (while (null r1057-main-exited)
                 (thread-yield)))",
        )
        .unwrap();
        // Main's earlier exit must NOT have removed the worker's live scope.
        assert_eq!(
            eval.redisplay_pass_reentry(),
            RedisplayPassReentry::AllowSameThreadNested
        );
        Ok(Value::T)
    })?;
    assert_eq!(
        context.redisplay_pass_reentry(),
        RedisplayPassReentry::PrimaryOnly
    );
    Ok(Value::T)
}

#[test]
fn nested_release_scopes_are_tracked_per_owner_across_out_of_order_exit() {
    let mut main = green();
    main.eval_str("(progn (defvar r1057-worker-entered nil) (defvar r1057-main-exited nil))")
        .unwrap();

    let worker = main.with_nested_redisplay_release_scope(|eval| {
        assert_eq!(
            eval.redisplay_pass_reentry(),
            RedisplayPassReentry::AllowSameThreadNested
        );
        let worker = eval
            .eval_str(
                "(let ((w (make-thread #'r1057-worker-release-scope)))
                   (while (null r1057-worker-entered)
                     (thread-yield))
                   w)",
            )
            .unwrap();
        assert_eq!(
            eval.redisplay_pass_reentry(),
            RedisplayPassReentry::AllowSameThreadNested
        );
        worker
    });

    // Main has exited its release scope while the worker is still inside hers.
    assert_eq!(
        main.redisplay_pass_reentry(),
        RedisplayPassReentry::PrimaryOnly
    );
    main.assign("r1057-main-exited", Value::T);
    let joined = main
        .apply(Value::symbol("thread-join"), vec![worker])
        .unwrap();
    assert_eq!(joined, Value::T);

    // Worker's later exit must NOT restore Main's expired release scope.
    assert_eq!(
        main.redisplay_pass_reentry(),
        RedisplayPassReentry::PrimaryOnly
    );
}
