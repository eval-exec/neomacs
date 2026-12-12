//! Register as a child of engine::tests to reuse its exclusive-Context fixtures.
use super::*;
use neovm_core::window::WindowLayoutQueryScope;
use std::cell::Cell;
use std::num::NonZeroUsize;
use std::rc::Rc;

struct ResolverCatalog;
impl ImageCatalog for ResolverCatalog {
    fn lookup(&self, _: ImageResolveRequest, _: ImageSizeLimit) -> ImageLookup {
        panic!("source adjustment must not perform an image lookup")
    }
}

struct ResolverHost {
    catalog: Rc<dyn ImageCatalog>,
    calls: Rc<Cell<usize>>,
}
impl DisplayHost for ResolverHost {
    fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        panic!("source adjustment must not realize a GUI frame")
    }
    fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        panic!("source adjustment must not resize a GUI frame")
    }
    fn image_catalog_shared(&self) -> Option<Rc<dyn ImageCatalog>> {
        self.calls.set(self.calls.get() + 1);
        Some(Rc::clone(&self.catalog))
    }
}

fn resolver_fixture() -> (Context, neovm_core::window::FrameId, WindowParams) {
    let (eval, frame, buffer, window) = incr_editing_frame(
        "λ0123456789 abcdefghijklmnopqrstuvwxyz\nsecond line\n",
        640,
        320,
    );
    let mut params = test_window_params();
    params.window_id = window.0 as i64;
    params.buffer_id = buffer.0;
    params.window_start = 9;
    params.buffer_begv = 3;
    params.buffer_size = 35;
    params.point = 28;
    params.previous_visible_end = Some(31);
    params.hscroll = 5;
    params.vscroll = 7;
    params.wrap_prefix = "→ ".as_bytes().to_vec();
    params.line_prefix = b"| ".to_vec();
    let mut profile = neomacs_display_protocol::effect_config::EffectsConfig::default();
    profile.indent_guides.rainbow_colors = vec![(0.25, 0.5, 0.75, 1.0)];
    params.cursor_effects = Some(profile.into());
    (eval, frame, params)
}

fn paired_resolve(
    eval: &mut Context,
    params: &WindowParams,
    purpose: WindowLayoutWalkPurpose,
) -> (WindowParams, WindowDisplaySource) {
    let expected_catalog: Rc<dyn ImageCatalog> = Rc::new(ResolverCatalog);
    let calls = Rc::new(Cell::new(0));
    eval.set_display_host(Box::new(ResolverHost {
        catalog: Rc::clone(&expected_catalog),
        calls: Rc::clone(&calls),
    }));
    let pending = crate::types::PendingSyncImageQueue::new();
    let before = format!("{params:?}");
    let legacy = resolve_window_display_source_params_legacy(eval, params, purpose, Some(&pending));
    assert_eq!(calls.get(), 1, "legacy host query count");
    let mut actual = params.clone();
    let prefix_storage = actual.wrap_prefix.as_ptr();
    let profile = actual.cursor_effects.clone();
    let source = resolve_window_display_source_params(eval, &mut actual, purpose, Some(&pending));
    assert_eq!(
        calls.get(),
        2,
        "one catalog query per resolution in the same order"
    );
    assert_eq!(source, legacy.source);
    assert_eq!(
        format!("{actual:?}"),
        format!("{:?}", legacy.params),
        "all debug-visible inputs must agree, not only source and range"
    );
    assert_eq!(
        format!("{params:?}"),
        before,
        "borrowed legacy source remains unchanged"
    );
    assert_eq!(actual.wrap_prefix.as_ptr(), prefix_storage);
    for result in [&legacy.params, &actual] {
        let catalog = &result.space_image_catalog.as_ref().expect("host catalog").0;
        assert!(Rc::ptr_eq(catalog, &expected_catalog));
        match (result.cursor_effects.as_ref(), profile.as_ref()) {
            (Some(actual), Some(expected)) => {
                assert!(std::ptr::eq(actual.as_ref(), expected.as_ref()))
            }
            (None, None) => {}
            _ => panic!("source adjustment must preserve optional profile presence"),
        }
    }
    (actual, source)
}

#[test]
fn source_resolution_normal_and_mini_preparation_match_all_legacy_inputs() {
    let (mut eval, _, params) = resolver_fixture();
    for purpose in [
        WindowLayoutWalkPurpose::Redisplay,
        WindowLayoutWalkPurpose::Snapshot,
    ] {
        let (actual, source) = paired_resolve(&mut eval, &params, purpose);
        assert_eq!(source, WindowDisplaySource::LiveWindow);
        assert_eq!(actual.window_start, 9);
        assert_eq!(actual.vscroll, 7);
    }
    let (actual, source) =
        paired_resolve(&mut eval, &params, WindowLayoutWalkPurpose::MiniPreparation);
    assert_eq!(source, WindowDisplaySource::LiveWindow);
    assert_eq!(actual.window_start, params.buffer_begv);
    assert_eq!(actual.vscroll, 0);
    assert!(actual.force_start);
    assert!(actual.previous_visible_end.is_none());
    assert_eq!(
        actual.source_extent,
        crate::types::WindowSourceExtent::AccessibleEnd
    );
}

#[test]
fn source_resolution_keeps_absent_cursor_profile_absent() {
    let (mut eval, _, mut params) = resolver_fixture();
    params.cursor_effects = None;
    let (actual, source) = paired_resolve(&mut eval, &params, WindowLayoutWalkPurpose::Redisplay);
    assert_eq!(source, WindowDisplaySource::LiveWindow);
    assert!(actual.cursor_effects.is_none());
}

#[test]
fn source_resolution_every_query_scope_matches_legacy_with_independent_budgets() {
    let (mut eval, _, params) = resolver_fixture();
    let count = NonZeroUsize::new(4).expect("positive rows");
    let height = NonZeroUsize::new(53).expect("positive pixels");
    let scopes = [
        WindowLayoutQueryScope::Viewport,
        WindowLayoutQueryScope::Position {
            target: LispCharPos1::new(19),
        },
        WindowLayoutQueryScope::Rows {
            start: LispCharPos1::ONE,
            count,
        },
        WindowLayoutQueryScope::Pixels {
            start: LispCharPos1::new(99),
            height,
        },
        WindowLayoutQueryScope::TextExtent {
            buffer: BufferId(params.buffer_id),
            start: LispCharPos1::ONE,
            end: LispCharPos1::new(20),
            width: Some(37),
            height: Some(height),
        },
        WindowLayoutQueryScope::TextExtent {
            buffer: BufferId(params.buffer_id),
            start: LispCharPos1::new(99),
            end: LispCharPos1::new(99),
            width: None,
            height: None,
        },
    ];
    for scope in scopes {
        let (actual, source) = paired_resolve(
            &mut eval,
            &params,
            WindowLayoutWalkPurpose::SynchronousQuery(scope),
        );
        assert_eq!(source, WindowDisplaySource::LiveWindow);
        if let WindowLayoutQueryScope::TextExtent {
            end, width, height, ..
        } = scope
        {
            assert_eq!(
                actual.measurement_width,
                Some(width.unwrap_or(i32::MAX as usize))
            );
            assert_eq!(actual.measurement_pixels, height);
            assert_eq!(actual.hscroll, 0);
            assert!(actual.force_start);
            assert_eq!(
                actual.buffer_size, params.buffer_size,
                "TextExtent must preserve real ZV in buffer_size instead of overwriting it with TO"
            );
            assert_eq!(
                actual.measurement_end_charpos,
                Some(crate::types::LayoutCharPos0::new(
                    end.as_i64()
                        .saturating_sub(1)
                        .clamp(params.buffer_begv, params.buffer_size)
                )),
                "TextExtent must carry TO in measurement_end_charpos"
            );
            assert_eq!(
                actual.point, params.point,
                "TextExtent must preserve real PT instead of clamping into the TO stop"
            );
        } else {
            assert_eq!(actual.measurement_end_charpos, None);
        }
    }
}

#[test]
fn source_resolution_position_query_keeps_target_stop_with_fontification_callbacks() {
    let (mut eval, _, params) = resolver_fixture();
    let purpose = WindowLayoutWalkPurpose::SynchronousQuery(WindowLayoutQueryScope::Position {
        target: LispCharPos1::new(19),
    });
    // GNU `pos_visible_p` (src/xdisp.c:1772-1774) always passes MOVE_TO_POS
    // for `charpos`, stopping after the target row even when
    // `fontification-functions` is non-nil.
    eval.store_variable_by_name("fontification-functions", Value::T);
    let (callbacks, _) = paired_resolve(&mut eval, &params, purpose);
    assert_eq!(
        callbacks.query_target,
        Some(crate::types::LayoutCharPos0::new(18))
    );
    eval.buffer_manager_mut()
        .get_mut(BufferId(params.buffer_id))
        .expect("buffer")
        .set_buffer_local("fontification-functions", Value::NIL);
    let (local_nil, _) = paired_resolve(&mut eval, &params, purpose);
    assert_eq!(
        local_nil.query_target,
        Some(crate::types::LayoutCharPos0::new(18))
    );
}

#[test]
fn source_resolution_inactive_mini_own_buffer_and_echo_keep_cursor_source() {
    for role in [WindowCursorRole::Active, WindowCursorRole::Inactive] {
        let (mut eval, frame, mut params) = resolver_fixture();
        let mini = eval
            .frame_manager()
            .get(frame)
            .expect("frame")
            .minibuffer_window
            .expect("mini window");
        params.window_id = mini.0 as i64;
        params.kind = crate::types::WindowKind::Minibuffer;
        params.cursor_role = role;
        eval.set_current_message(None);
        let (_, source) = paired_resolve(&mut eval, &params, WindowLayoutWalkPurpose::Redisplay);
        assert_eq!(source, WindowDisplaySource::LiveWindow);
        eval.set_current_message(Some(LispString::from_utf8("λ echo\nmessage")));
        let (actual, source) =
            paired_resolve(&mut eval, &params, WindowLayoutWalkPurpose::Redisplay);
        assert_eq!(source, WindowDisplaySource::InactiveEchoArea);
        assert_eq!(
            actual.buffer_id,
            eval.echo_area_display_buffer().expect("echo buffer").0
        );
        assert_eq!(actual.window_start, 0);
        assert_eq!(actual.buffer_begv, 0);
        assert!(actual.previous_visible_end.is_none());
        assert_eq!(
            actual.point,
            if role.is_active() {
                actual.buffer_size
            } else {
                0
            }
        );
    }
}

#[test]
fn source_resolution_active_minibuffer_keeps_live_source_despite_message() {
    let (mut eval, _, mut params) = resolver_fixture();
    let buffer = eval
        .buffer_manager_mut()
        .create_buffer(" *ownership-active-mini*");
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("mini buffer")
        .insert("prompt: λ");
    let mini = eval
        .activate_minibuffer_window_for_buffer(buffer, LispString::from_utf8("prompt: "), None)
        .expect("activate mini")
        .expect("mini window");
    params.window_id = mini.0 as i64;
    params.buffer_id = buffer.0;
    params.kind = crate::types::WindowKind::Minibuffer;
    eval.set_current_message(Some(LispString::from_utf8("other message")));
    let (actual, source) = paired_resolve(&mut eval, &params, WindowLayoutWalkPurpose::Redisplay);
    assert_eq!(source, WindowDisplaySource::LiveWindow);
    assert_eq!(actual.buffer_id, buffer.0);
}

#[test]
fn f2_synchronous_layout_query_resolves_cold_image_outside_layout_while_unpinned() {
    use neomacs_display_protocol::{
        ImageEmbeddedMetadata, ImageId, ImageLayoutExtent, ImageLoadAttempt, ImageLoadToken,
        ImageMaskKind, ImageReportedExtent,
    };
    use neovm_core::emacs_core::image_catalog::{
        ImageSyncResolution, PendingImage, ReadyImage, ResolvedImageMetadata,
    };
    use neovm_core::tagged::gc::{
        BackingTraceKind, EPOCH_INACTIVE, ParticipantRole, QsbrSafepointScope, RetiredBlockHeader,
        TraceLease,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    struct Backing {
        header: RetiredBlockHeader,
        freed: Arc<AtomicUsize>,
        _payload: [u64; 8],
    }
    impl Backing {
        fn alloc(freed: Arc<AtomicUsize>) -> *mut Self {
            Box::into_raw(Box::new(Self {
                header: RetiredBlockHeader::new(),
                freed,
                _payload: [0x2222_2222; 8],
            }))
        }
        unsafe fn drop_erased(ptr: *mut u8) {
            let boxed = unsafe { Box::from_raw(ptr.cast::<Self>()) };
            boxed.freed.fetch_add(1, Ordering::Release);
        }
    }

    struct BlockingColdImageCatalog {
        resolved: AtomicBool,
    }
    impl ImageCatalog for BlockingColdImageCatalog {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            let load = ImageLoadToken::new(
                ImageId::new(41),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = if self.resolved.load(Ordering::Acquire) {
                ImageLayoutExtent::new(48, 29)
            } else {
                ImageLayoutExtent::new(1, 1)
            };
            ImageLookup::Pending(PendingImage::new(load, extent))
        }
    }

    struct BlockingColdImageHost {
        catalog: Rc<BlockingColdImageCatalog>,
        release: Arc<(Mutex<bool>, Condvar)>,
        sync_calls: Arc<AtomicUsize>,
    }
    impl DisplayHost for BlockingColdImageHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self.catalog.as_ref())
        }
        fn image_catalog_shared(&self) -> Option<Rc<dyn ImageCatalog>> {
            Some(Rc::clone(&self.catalog) as Rc<dyn ImageCatalog>)
        }
        fn resolve_image_sync(
            &self,
            _request: &ImageResolveRequest,
            _limit: ImageSizeLimit,
            _timeout: std::time::Duration,
        ) -> ImageSyncResolution {
            self.sync_calls.fetch_add(1, Ordering::AcqRel);
            let (lock, cv) = &*self.release;
            let mut ready = lock.lock().unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !*ready {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "HangCap exceeded waiting for QSBR owner to release resolve_image_sync"
                );
                let (guard, _) = cv.wait_timeout(ready, remaining).unwrap();
                ready = guard;
            }
            self.catalog.resolved.store(true, Ordering::Release);
            let load = ImageLoadToken::new(
                ImageId::new(41),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = ImageLayoutExtent::new(48, 29);
            ImageSyncResolution::Ready(ReadyImage {
                load,
                metadata: ResolvedImageMetadata {
                    layout: extent,
                    reported: ImageReportedExtent::new(48, 29),
                    background: 0,
                    background_transparent: true,
                    mask: ImageMaskKind::None,
                    embedded: ImageEmbeddedMetadata::EMPTY,
                },
            })
        }
    }

    let (mut eval, frame, buffer, window) = incr_editing_frame("X", 640, 320);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    let image_spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("svg"),
        Value::keyword("data"),
        Value::string("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"29\"/>"),
    ]);
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .put_text_property(0, 1, Value::symbol("display"), image_spec);

    let catalog = Rc::new(BlockingColdImageCatalog {
        resolved: AtomicBool::new(false),
    });
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let sync_calls = Arc::new(AtomicUsize::new(0));
    eval.set_display_host(Box::new(BlockingColdImageHost {
        catalog,
        release: Arc::clone(&release),
        sync_calls: Arc::clone(&sync_calls),
    }));

    let reg = Arc::clone(eval.tagged_heap().reclaim_registry());
    reg.set_high_water_bytes_for_test(128);
    let drained_flag = Arc::new(AtomicBool::new(false));
    let freed = Arc::new(AtomicUsize::new(0));
    let drained_bg = Arc::clone(&drained_flag);
    let freed_bg = Arc::clone(&freed);
    let reg_bg = Arc::clone(&reg);
    let release_bg = Arc::clone(&release);

    struct ReleaseOnDrop(Arc<(Mutex<bool>, Condvar)>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let (lock, cv) = &*self.0;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
    }

    let owner = std::thread::spawn(move || {
        let _release = ReleaseOnDrop(release_bg);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if reg_bg
                .participant_epochs_snapshot()
                .iter()
                .any(|&(role, ep)| role == ParticipantRole::Main && ep == EPOCH_INACTIVE)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "HangCap exceeded waiting for Main to enter EPOCH_INACTIVE during layout sync image resolve"
            );
            std::thread::yield_now();
        }
        let mut participant = reg_bg.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        participant.enter_pin();
        for _ in 0..4 {
            let b = Backing::alloc(Arc::clone(&freed_bg));
            let mut res = participant.try_reserve_retire(1).unwrap();
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    Backing::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    false,
                );
            }
        }
        let ok = participant.backpressure_wait_outside_locks(
            &mut sp,
            Some(Duration::from_secs(3)),
            || false,
        );
        drained_bg.store(ok, Ordering::Release);
        drop(participant);
    });

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let query = engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::TextExtent {
                buffer,
                start: neovm_core::buffer::LispCharPos1::new(1),
                end: neovm_core::buffer::LispCharPos1::new(2),
                width: None,
                height: None,
            },
        )
        .expect("synchronous text-extent query with cold image");
    owner.join().unwrap();

    assert_eq!(sync_calls.load(Ordering::Acquire), 1);
    assert!(
        drained_flag.load(Ordering::Acquire),
        "F2/F6 violation: backpressure stalled while Main resolved cold image for synchronous layout query"
    );
    assert_eq!(freed.load(Ordering::Acquire), 4);
    let geom = query.geometry().expect("text extent geometry");
    assert!(
        geom.rows.iter().any(|row| row.height >= 29),
        "retry pass must observe decoded 48x29 image height, got rows={:?}",
        geom.rows
    );
}

#[test]
fn f2_synchronous_position_query_cold_image_evaluates_lisp_callbacks_once() {
    use neomacs_display_protocol::{
        ImageEmbeddedMetadata, ImageId, ImageLayoutExtent, ImageLoadAttempt, ImageLoadToken,
        ImageMaskKind, ImageReportedExtent,
    };
    use neovm_core::emacs_core::image_catalog::{
        ImageSyncResolution, PendingImage, ReadyImage, ResolvedImageMetadata,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct ColdImageCatalog {
        id: u32,
        width: u32,
        height: u32,
        resolved: AtomicBool,
    }
    impl ImageCatalog for ColdImageCatalog {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            let load = ImageLoadToken::new(
                ImageId::new(self.id),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = if self.resolved.load(Ordering::Acquire) {
                ImageLayoutExtent::new(self.width, self.height)
            } else {
                ImageLayoutExtent::new(1, 1)
            };
            ImageLookup::Pending(PendingImage::new(load, extent))
        }
    }

    struct ColdImageHost {
        catalog: Rc<ColdImageCatalog>,
        sync_calls: Arc<AtomicUsize>,
    }
    impl DisplayHost for ColdImageHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self.catalog.as_ref())
        }
        fn image_catalog_shared(&self) -> Option<Rc<dyn ImageCatalog>> {
            Some(Rc::clone(&self.catalog) as Rc<dyn ImageCatalog>)
        }
        fn resolve_image_sync(
            &self,
            _request: &ImageResolveRequest,
            _limit: ImageSizeLimit,
            _timeout: std::time::Duration,
        ) -> ImageSyncResolution {
            self.sync_calls.fetch_add(1, Ordering::AcqRel);
            self.catalog.resolved.store(true, Ordering::Release);
            let load = ImageLoadToken::new(
                ImageId::new(self.catalog.id),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = ImageLayoutExtent::new(self.catalog.width, self.catalog.height);
            ImageSyncResolution::Ready(ReadyImage {
                load,
                metadata: ResolvedImageMetadata {
                    layout: extent,
                    reported: ImageReportedExtent::new(self.catalog.width, self.catalog.height),
                    background: 0,
                    background_transparent: true,
                    mask: ImageMaskKind::None,
                    embedded: ImageEmbeddedMetadata::EMPTY,
                },
            })
        }
    }

    // 1. Position query (`pos-visible-in-window-p`): mode-line, header-line,
    // tab-line `:eval` and `(when ...)` display conditions must each evaluate
    // exactly ONCE even when pass 1 discovers a cold image and pass 2 retries.
    {
        let (mut eval, frame, buffer, window) = incr_editing_frame("x\n", 640, 320);
        eval.frame_manager_mut()
            .get_mut(frame)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(
            r#"(progn
                 (defvar g6-ml-n 0)
                 (defvar g6-hl-n 0)
                 (defvar g6-tl-n 0)
                 (defvar g6-when-n 0)
                 (setq mode-line-format '((:eval (progn (setq g6-ml-n (1+ g6-ml-n)) "ML"))))
                 (setq header-line-format '((:eval (progn (setq g6-hl-n (1+ g6-hl-n)) "HL"))))
                 (setq tab-line-format '((:eval (progn (setq g6-tl-n (1+ g6-tl-n)) "TL"))))
                 (put-text-property
                  (point-min) (1+ (point-min)) 'display
                  '(when (progn (setq g6-when-n (1+ g6-when-n)) t)
                     . (image :type svg :data "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"29\"/>")))
                 (setq g6-ml-n 0 g6-hl-n 0 g6-tl-n 0 g6-when-n 0))"#,
        )
        .expect("setup cold-image position query lisp");

        let catalog = Rc::new(ColdImageCatalog {
            id: 51,
            width: 48,
            height: 29,
            resolved: AtomicBool::new(false),
        });
        let sync_calls = Arc::new(AtomicUsize::new(0));
        eval.set_display_host(Box::new(ColdImageHost {
            catalog,
            sync_calls: Arc::clone(&sync_calls),
        }));

        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        let query = engine
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position {
                    target: neovm_core::buffer::LispCharPos1::new(1),
                },
            )
            .expect("position query with cold image");
        assert_eq!(
            sync_calls.load(Ordering::Acquire),
            1,
            "position query must perform the cold-image resolve retry"
        );
        assert!(
            query
                .geometry()
                .expect("position query geometry")
                .rows
                .iter()
                .any(|row| row.height >= 29),
            "position query retry pass must observe decoded 48x29 image height"
        );
        let counts = eval
            .eval_str("(list g6-ml-n g6-hl-n g6-tl-n g6-when-n)")
            .expect("read callback counters");
        let counts_str = neovm_core::emacs_core::print::print_value(&counts).into_lisp_text();
        assert_eq!(
            counts_str, "(1 1 1 1)",
            "GNU parity: mode-line, header-line, tab-line :eval and (when ...) must run once per query across cold-image retry (got {counts_str})"
        );
        let _ = buffer;
    }

    // 2. Viewport query (`window-end`) and Rows query: `(when ...)` and any
    // chrome `:eval` must not re-run across the cold-image retry pass.
    let (mut eval2, frame2, _buffer2, window2) = incr_editing_frame("x\n", 640, 320);
    eval2
        .frame_manager_mut()
        .get_mut(frame2)
        .expect("frame2")
        .set_window_system(Some(Value::symbol("neo")));
    eval2
        .eval_str(
            r#"(progn
                 (defvar g6-rows-ml-n 0)
                 (defvar g6-rows-when-n 0)
                 (setq mode-line-format '((:eval (progn (setq g6-rows-ml-n (1+ g6-rows-ml-n)) "ML"))))
                 (put-text-property
                  (point-min) (1+ (point-min)) 'display
                  '(when (progn (setq g6-rows-when-n (1+ g6-rows-when-n)) t)
                     . (image :type svg :data "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"29\"/>")))
                 (setq g6-rows-ml-n 0 g6-rows-when-n 0))"#,
        )
        .expect("setup cold-image rows query lisp");
    let catalog2 = Rc::new(ColdImageCatalog {
        id: 52,
        width: 48,
        height: 29,
        resolved: AtomicBool::new(false),
    });
    let sync_calls2 = Arc::new(AtomicUsize::new(0));
    eval2.set_display_host(Box::new(ColdImageHost {
        catalog: catalog2,
        sync_calls: Arc::clone(&sync_calls2),
    }));
    let mut engine2 = crate::font::metrics::test_catalog::layout_engine();
    let query2 = engine2
        .query_window_layout(
            &mut eval2,
            frame2,
            window2,
            WindowLayoutQueryScope::Rows {
                start: neovm_core::buffer::LispCharPos1::new(1),
                count: std::num::NonZeroUsize::new(10).expect("nonzero"),
            },
        )
        .expect("rows query with cold image");
    assert_eq!(sync_calls2.load(Ordering::Acquire), 1);
    assert!(
        query2
            .geometry()
            .expect("rows query geometry")
            .rows
            .iter()
            .any(|row| row.height >= 29)
    );
    let rows_ml = eval2.eval_str("g6-rows-ml-n").expect("read g6-rows-ml-n");
    assert_eq!(
        rows_ml,
        Value::fixnum(0),
        "GNU parity: Rows query must evaluate mode-line :eval 0 times across cold-image retry (got {rows_ml:?})"
    );
    let rows_when = eval2
        .eval_str("g6-rows-when-n")
        .expect("read g6-rows-when-n");
    assert_eq!(
        rows_when,
        Value::fixnum(1),
        "GNU parity: Rows query (when ...) must run once across cold-image retry (got {rows_when:?})"
    );
    drop(eval2);

    // 3. TextExtent query (`window-text-pixel-size` without MODE-LINES):
    // GNU evaluates chrome 0 times even across a cold-image retry.
    let (mut eval3, frame3, buffer3, window3) = incr_editing_frame("x\n", 640, 320);
    eval3
        .frame_manager_mut()
        .get_mut(frame3)
        .expect("frame3")
        .set_window_system(Some(Value::symbol("neo")));
    eval3
        .eval_str(
            r#"(progn
                 (defvar g6-te-ml-n 0)
                 (setq mode-line-format '((:eval (progn (setq g6-te-ml-n (1+ g6-te-ml-n)) "ML"))))
                 (put-text-property
                  (point-min) (1+ (point-min)) 'display
                  '(image :type svg :data "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"29\"/>"))
                 (setq g6-te-ml-n 0))"#,
        )
        .expect("setup cold-image text-extent query lisp");
    let catalog3 = Rc::new(ColdImageCatalog {
        id: 53,
        width: 48,
        height: 29,
        resolved: AtomicBool::new(false),
    });
    let sync_calls3 = Arc::new(AtomicUsize::new(0));
    eval3.set_display_host(Box::new(ColdImageHost {
        catalog: catalog3,
        sync_calls: Arc::clone(&sync_calls3),
    }));
    let mut engine3 = crate::font::metrics::test_catalog::layout_engine();
    let query3 = engine3
        .query_window_layout(
            &mut eval3,
            frame3,
            window3,
            WindowLayoutQueryScope::TextExtent {
                buffer: buffer3,
                start: neovm_core::buffer::LispCharPos1::new(1),
                end: neovm_core::buffer::LispCharPos1::new(2),
                width: None,
                height: None,
            },
        )
        .expect("text-extent query with cold image");
    assert_eq!(sync_calls3.load(Ordering::Acquire), 1);
    assert!(
        query3
            .geometry()
            .expect("text-extent query geometry")
            .rows
            .iter()
            .any(|row| row.height >= 29)
    );
    let te_ml = eval3.eval_str("g6-te-ml-n").expect("read g6-te-ml-n");
    assert_eq!(
        te_ml,
        Value::fixnum(0),
        "GNU parity: TextExtent query without MODE-LINES must evaluate mode-line :eval 0 times (got {te_ml:?})"
    );
}

#[test]
fn f2_synchronous_query_cold_tall_image_does_not_over_fontify_or_refontify() {
    use neomacs_display_protocol::{
        ImageEmbeddedMetadata, ImageId, ImageLayoutExtent, ImageLoadAttempt, ImageLoadToken,
        ImageMaskKind, ImageReportedExtent,
    };
    use neovm_core::emacs_core::image_catalog::{
        ImageSyncResolution, PendingImage, ReadyImage, ResolvedImageMetadata,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct ColdSizedCatalog {
        id: u32,
        width: u32,
        height: u32,
        resolved: AtomicBool,
    }
    impl ImageCatalog for ColdSizedCatalog {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            let load = ImageLoadToken::new(
                ImageId::new(self.id),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = if self.resolved.load(Ordering::Acquire) {
                ImageLayoutExtent::new(self.width, self.height)
            } else {
                ImageLayoutExtent::new(1, 1)
            };
            ImageLookup::Pending(PendingImage::new(load, extent))
        }
    }
    struct ColdSizedHost {
        catalog: Rc<ColdSizedCatalog>,
        sync_calls: Arc<AtomicUsize>,
    }
    impl DisplayHost for ColdSizedHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self.catalog.as_ref())
        }
        fn image_catalog_shared(&self) -> Option<Rc<dyn ImageCatalog>> {
            Some(Rc::clone(&self.catalog) as Rc<dyn ImageCatalog>)
        }
        fn resolve_image_sync(
            &self,
            _request: &ImageResolveRequest,
            _limit: ImageSizeLimit,
            _timeout: std::time::Duration,
        ) -> ImageSyncResolution {
            self.sync_calls.fetch_add(1, Ordering::AcqRel);
            self.catalog.resolved.store(true, Ordering::Release);
            let load = ImageLoadToken::new(
                ImageId::new(self.catalog.id),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = ImageLayoutExtent::new(self.catalog.width, self.catalog.height);
            ImageSyncResolution::Ready(ReadyImage {
                load,
                metadata: ResolvedImageMetadata {
                    layout: extent,
                    reported: ImageReportedExtent::new(self.catalog.width, self.catalog.height),
                    background: 0,
                    background_transparent: true,
                    mask: ImageMaskKind::None,
                    embedded: ImageEmbeddedMetadata::EMPTY,
                },
            })
        }
    }

    // Build 60-line buffer tail.
    let mut lines60 = String::new();
    for i in 0..60 {
        lines60.push_str(&format!("line-{i:02}\n"));
    }

    // Case P1: No image, 60-line buffer in a 320px window, exact 1-char hook.
    // Matches GNU's rule: only text the walk reaches (bounded by window bottom)
    // is fontified, each position at most once; off-screen tail stays nil.
    {
        let (mut eval, frame, buffer, window) = incr_editing_frame(&lines60, 640, 320);
        eval.frame_manager_mut()
            .get_mut(frame)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(
            r#"(progn
                 (defvar g6-p1-calls nil)
                 (setq g6-p1-calls nil)
                 (make-local-variable 'fontification-functions)
                 (setq fontification-functions
                       (list (lambda (pos)
                               (setq g6-p1-calls (cons pos g6-p1-calls))
                               (put-text-property pos (min (point-max) (1+ pos))
                                                  'fontified t)))))"#,
        )
        .expect("setup P1 no-image fontification buffer");

        let point_max = eval
            .buffer_manager()
            .get(buffer)
            .expect("buffer")
            .point_max_lisp_char_pos();
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        let _query = engine
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position { target: point_max },
            )
            .expect("P1 position query without image");

        let ncalls = eval
            .eval_str("(length g6-p1-calls)")
            .expect("read P1 call count")
            .as_fixnum()
            .expect("fixnum");
        assert!(
            ncalls > 0 && ncalls < (point_max.as_i64() - 1),
            "P1: must fontify only visible lines bounded by window bottom (ncalls={ncalls}, point_max={})",
            point_max.as_i64()
        );
        let tail_fontified = eval
            .eval_str("(get-text-property (1- (point-max)) 'fontified)")
            .expect("read P1 tail fontified");
        assert!(
            tail_fontified.is_nil(),
            "P1: off-screen lines below window bottom must remain unfontified, got {tail_fontified:?}"
        );
    }

    // Case P2: Tall cold image (40x600) at pos 1 with same-line tail
    // `"I tail-on-image-line\n"` + 60 lines, exact 1-char hook (W=1).
    // Matches attested GNU Emacs 31.1 P2: calls == (1 2 3 ... 21), pos 22 and
    // tail remain unfontified, no duplicate calls across passes.
    {
        let p2_text = format!("I tail-on-image-line\n{lines60}");
        let (mut eval, frame, buffer, window) = incr_editing_frame(&p2_text, 640, 320);
        eval.frame_manager_mut()
            .get_mut(frame)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(
            r#"(progn
                 (defvar g6-p2-calls nil)
                 (setq g6-p2-calls nil)
                 (put-text-property
                  1 2 'display
                  '(image :type svg :data "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"600\"/>"))
                 (make-local-variable 'fontification-functions)
                 (setq fontification-functions
                       (list (lambda (pos)
                               (setq g6-p2-calls (cons pos g6-p2-calls))
                               (put-text-property pos (min (point-max) (1+ pos))
                                                  'fontified t)))))"#,
        )
        .expect("setup P2 same-line-tail cold-image buffer");

        let catalog = Rc::new(ColdSizedCatalog {
            id: 61,
            width: 40,
            height: 600,
            resolved: AtomicBool::new(false),
        });
        let sync_calls = Arc::new(AtomicUsize::new(0));
        eval.set_display_host(Box::new(ColdSizedHost {
            catalog,
            sync_calls: Arc::clone(&sync_calls),
        }));

        let point_max = eval
            .buffer_manager()
            .get(buffer)
            .expect("buffer")
            .point_max_lisp_char_pos();
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        let query = engine
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position { target: point_max },
            )
            .expect("P2 position query with tall cold image + same-line tail");

        assert_eq!(sync_calls.load(Ordering::Acquire), 1);
        let calls = eval
            .eval_str("(nreverse g6-p2-calls)")
            .expect("read g6-p2-calls");
        let calls_str = neovm_core::emacs_core::print::print_value(&calls).into_lisp_text();
        assert_eq!(
            calls_str,
            "(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21)",
            "P2: tall cold image must fontify the exact image line 1..=21 once (matching GNU 31.1), got calls={calls_str}, rows={:?}",
            query.geometry().map(|g| &g.rows)
        );
        let line0_fontified = eval
            .eval_str("(get-text-property 22 'fontified)")
            .expect("read pos 22 fontified");
        assert!(
            line0_fontified.is_nil(),
            "P2: first off-screen line below tall cold image must remain unfontified, got {line0_fontified:?}"
        );
        let tail_fontified = eval
            .eval_str("(get-text-property (1- (point-max)) 'fontified)")
            .expect("read P2 tail fontified");
        assert!(
            tail_fontified.is_nil(),
            "P2: off-screen tail below tall cold image must remain unfontified, got {tail_fontified:?}"
        );
    }

    // Case P3: `put-image` (empty overlay at pos 1 with `before-string`
    // carrying a 40x600 cold image) + 60 lines, exact 1-char hook (W=1).
    // Matches attested GNU Emacs 31.1 P3: only row 0 (`"line-00\n"`, chars 1..=8)
    // is fontified; row 1 (`"line-01"`, pos 9) and tail remain unfontified.
    {
        let (mut eval, frame, buffer, window) = incr_editing_frame(&lines60, 640, 320);
        eval.frame_manager_mut()
            .get_mut(frame)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(
            r#"(progn
                 (defvar g6-p3-calls nil)
                 (setq g6-p3-calls nil)
                 (let ((ov (make-overlay 1 1))
                       (s (copy-sequence "x")))
                   (put-text-property
                    0 1 'display
                    '(image :type svg :data "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"600\"/>")
                    s)
                   (overlay-put ov 'before-string s))
                 (make-local-variable 'fontification-functions)
                 (setq fontification-functions
                       (list (lambda (pos)
                               (setq g6-p3-calls (cons pos g6-p3-calls))
                               (put-text-property pos (min (point-max) (1+ pos))
                                                  'fontified t)))))"#,
        )
        .expect("setup P3 put-image overlay buffer");

        let catalog = Rc::new(ColdSizedCatalog {
            id: 62,
            width: 40,
            height: 600,
            resolved: AtomicBool::new(false),
        });
        let sync_calls = Arc::new(AtomicUsize::new(0));
        eval.set_display_host(Box::new(ColdSizedHost {
            catalog,
            sync_calls: Arc::clone(&sync_calls),
        }));

        let point_max = eval
            .buffer_manager()
            .get(buffer)
            .expect("buffer")
            .point_max_lisp_char_pos();
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        let _query = engine
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position { target: point_max },
            )
            .expect("P3 position query with put-image tall cold overlay");

        assert_eq!(sync_calls.load(Ordering::Acquire), 1);
        let calls = eval
            .eval_str("(nreverse g6-p3-calls)")
            .expect("read g6-p3-calls");
        let calls_str = neovm_core::emacs_core::print::print_value(&calls).into_lisp_text();
        assert_eq!(
            calls_str, "(1 2 3 4 5 6 7 8)",
            "P3: put-image before-string overlay must fontify only row 0 (1..=8) once, got calls={calls_str}"
        );
        let row1_fontified = eval
            .eval_str("(get-text-property 9 'fontified)")
            .expect("read P3 row 1 fontified");
        assert!(
            row1_fontified.is_nil(),
            "P3: off-screen row 1 below put-image must remain unfontified, got {row1_fontified:?}"
        );
        let tail_fontified = eval
            .eval_str("(get-text-property (1- (point-max)) 'fontified)")
            .expect("read P3 tail fontified");
        assert!(
            tail_fontified.is_nil(),
            "P3: off-screen tail below put-image must remain unfontified, got {tail_fontified:?}"
        );
    }

    // Case B: Short cold image (40x40) in 320px window + 60 lines, W=1 hook.
    // Every visible char is fontified exactly ONCE across passes, visible lines
    // below the 40px image are fontified, and off-screen tail lines remain nil.
    let short_text = format!("I\n{lines60}");
    let (mut eval2, frame2, buffer2, window2) = incr_editing_frame(&short_text, 640, 320);
    eval2
        .frame_manager_mut()
        .get_mut(frame2)
        .expect("frame2")
        .set_window_system(Some(Value::symbol("neo")));
    eval2
        .eval_str(
            r#"(progn
                 (defvar g6-fontify-calls-short nil)
                 (setq g6-fontify-calls-short nil)
                 (put-text-property
                  1 2 'display
                  '(image :type svg :data "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"40\"/>"))
                 (make-local-variable 'fontification-functions)
                 (setq fontification-functions
                       (list (lambda (pos)
                               (setq g6-fontify-calls-short (cons pos g6-fontify-calls-short))
                               (put-text-property pos (min (point-max) (1+ pos))
                                                  'fontified t)))))"#,
        )
        .expect("setup short cold-image fontification buffer");

    let catalog2 = Rc::new(ColdSizedCatalog {
        id: 63,
        width: 40,
        height: 40,
        resolved: AtomicBool::new(false),
    });
    let sync_calls2 = Arc::new(AtomicUsize::new(0));
    eval2.set_display_host(Box::new(ColdSizedHost {
        catalog: catalog2,
        sync_calls: Arc::clone(&sync_calls2),
    }));

    let point_max2 = eval2
        .buffer_manager()
        .get(buffer2)
        .expect("buffer2")
        .point_max_lisp_char_pos();
    let mut engine2 = crate::font::metrics::test_catalog::layout_engine();
    let _query2 = engine2
        .query_window_layout(
            &mut eval2,
            frame2,
            window2,
            WindowLayoutQueryScope::Position { target: point_max2 },
        )
        .expect("position query with short cold image");

    assert_eq!(sync_calls2.load(Ordering::Acquire), 1);
    let pos1_count = eval2
        .eval_str("(let ((n 0) (xs g6-fontify-calls-short)) (while xs (if (= (car xs) 1) (setq n (1+ n))) (setq xs (cdr xs))) n)")
        .expect("count pos-1 fontify calls");
    assert_eq!(
        pos1_count,
        Value::fixnum(1),
        "pos 1 must be fontified exactly once across passes (got {pos1_count:?})"
    );
    let visible_line0 = eval2
        .eval_str("(get-text-property 3 'fontified)")
        .expect("read visible line-00 fontified");
    assert!(
        visible_line0.is_truthy(),
        "visible text below short cold image must be fontified on the settled pass"
    );
    let tail_fontified2 = eval2
        .eval_str("(get-text-property (1- (point-max)) 'fontified)")
        .expect("read tail fontified");
    assert!(
        tail_fontified2.is_nil(),
        "off-screen tail below short cold image must remain unfontified, got {tail_fontified2:?}"
    );
}

#[test]
fn f2_synchronous_query_skips_query_cache_on_surviving_pending_timeout_and_cap() {
    use neomacs_display_protocol::{
        ImageEmbeddedMetadata, ImageId, ImageLayoutExtent, ImageLoadAttempt, ImageLoadToken,
        ImageMaskKind, ImageReportedExtent,
    };
    use neovm_core::emacs_core::image_catalog::{
        ImageSyncResolution, PendingImage, ReadyImage, ResolvedImageMetadata,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    // Subcase A: Timeout leaves Pending(1x1) surviving -> must NOT be admitted
    // into query_cache so a later query re-resolves and gets the real height.
    struct TimeoutThenReadyCatalog {
        allow_ready: Arc<AtomicBool>,
        resolved: AtomicBool,
    }
    impl ImageCatalog for TimeoutThenReadyCatalog {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            let load = ImageLoadToken::new(
                ImageId::new(71),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = if self.resolved.load(Ordering::Acquire) {
                ImageLayoutExtent::new(48, 120)
            } else {
                ImageLayoutExtent::new(1, 1)
            };
            ImageLookup::Pending(PendingImage::new(load, extent))
        }
    }
    struct TimeoutThenReadyHost {
        catalog: Rc<TimeoutThenReadyCatalog>,
        sync_calls: Arc<AtomicUsize>,
    }
    impl DisplayHost for TimeoutThenReadyHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self.catalog.as_ref())
        }
        fn image_catalog_shared(&self) -> Option<Rc<dyn ImageCatalog>> {
            Some(Rc::clone(&self.catalog) as Rc<dyn ImageCatalog>)
        }
        fn resolve_image_sync(
            &self,
            _request: &ImageResolveRequest,
            _limit: ImageSizeLimit,
            _timeout: std::time::Duration,
        ) -> ImageSyncResolution {
            self.sync_calls.fetch_add(1, Ordering::AcqRel);
            if !self.catalog.allow_ready.load(Ordering::Acquire) {
                return ImageSyncResolution::TimedOut {
                    image_id: ImageId::new(71),
                };
            }
            self.catalog.resolved.store(true, Ordering::Release);
            let load = ImageLoadToken::new(
                ImageId::new(71),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = ImageLayoutExtent::new(48, 120);
            ImageSyncResolution::Ready(ReadyImage {
                load,
                metadata: ResolvedImageMetadata {
                    layout: extent,
                    reported: ImageReportedExtent::new(48, 120),
                    background: 0,
                    background_transparent: true,
                    mask: ImageMaskKind::None,
                    embedded: ImageEmbeddedMetadata::EMPTY,
                },
            })
        }
    }

    let scope = WindowLayoutQueryScope::Rows {
        start: neovm_core::buffer::LispCharPos1::new(1),
        count: std::num::NonZeroUsize::new(10).expect("nonzero"),
    };
    {
        let (mut eval, frame, buffer, window) = incr_editing_frame("X\n", 640, 320);
        eval.frame_manager_mut()
            .get_mut(frame)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        let image_spec = Value::list(vec![
            Value::symbol("image"),
            Value::keyword("type"),
            Value::symbol("svg"),
            Value::keyword("data"),
            Value::string(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"120\"/>",
            ),
        ]);
        eval.buffer_manager_mut()
            .get_mut(buffer)
            .expect("buffer")
            .put_text_property(0, 1, Value::symbol("display"), image_spec);

        let allow_ready = Arc::new(AtomicBool::new(false));
        let sync_calls = Arc::new(AtomicUsize::new(0));
        let catalog = Rc::new(TimeoutThenReadyCatalog {
            allow_ready: Arc::clone(&allow_ready),
            resolved: AtomicBool::new(false),
        });
        eval.set_display_host(Box::new(TimeoutThenReadyHost {
            catalog,
            sync_calls: Arc::clone(&sync_calls),
        }));

        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        let q1 = engine
            .query_window_layout(&mut eval, frame, window, scope)
            .expect("first query under timeout");
        assert_eq!(sync_calls.load(Ordering::Acquire), 1);
        assert!(
            q1.geometry()
                .expect("q1 geometry")
                .rows
                .iter()
                .all(|row| row.height < 120),
            "timed-out query still has placeholder height"
        );

        // Without mutating the buffer, flip host to Ready and re-query:
        // if q1 had been cached in query_cache, this would return the stale
        // placeholder with sync_calls still 1.
        allow_ready.store(true, Ordering::Release);
        let q2 = engine
            .query_window_layout(&mut eval, frame, window, scope)
            .expect("second query after timeout clears");
        assert_eq!(
            sync_calls.load(Ordering::Acquire),
            2,
            "placeholder-bearing timed-out answer must not be cached in query_cache"
        );
        assert!(
            q2.geometry()
                .expect("q2 geometry")
                .rows
                .iter()
                .any(|row| row.height >= 120),
            "second query must observe decoded 120px height"
        );
    }

    // Subcase B: 8-pass cap hit -> terminates cleanly and skips query_cache.
    struct NeverConvergingCatalog {
        next_attempt: AtomicU64,
    }
    impl ImageCatalog for NeverConvergingCatalog {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            let attempt = self.next_attempt.fetch_add(1, Ordering::AcqRel);
            let load = ImageLoadToken::new(
                ImageId::new(72),
                ImageLoadAttempt::new(attempt).expect("nonzero test attempt"),
            );
            ImageLookup::Pending(PendingImage::new(load, ImageLayoutExtent::new(1, 1)))
        }
    }
    struct NeverConvergingHost {
        catalog: Rc<NeverConvergingCatalog>,
        sync_calls: Arc<AtomicUsize>,
    }
    impl DisplayHost for NeverConvergingHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self.catalog.as_ref())
        }
        fn image_catalog_shared(&self) -> Option<Rc<dyn ImageCatalog>> {
            Some(Rc::clone(&self.catalog) as Rc<dyn ImageCatalog>)
        }
        fn resolve_image_sync(
            &self,
            _request: &ImageResolveRequest,
            _limit: ImageSizeLimit,
            _timeout: std::time::Duration,
        ) -> ImageSyncResolution {
            self.sync_calls.fetch_add(1, Ordering::AcqRel);
            ImageSyncResolution::TimedOut {
                image_id: ImageId::new(72),
            }
        }
    }

    let (mut eval_cap, frame_cap, buffer_cap, window_cap) = incr_editing_frame("X\n", 640, 320);
    eval_cap
        .frame_manager_mut()
        .get_mut(frame_cap)
        .expect("frame_cap")
        .set_window_system(Some(Value::symbol("neo")));
    let image_spec_cap = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("svg"),
        Value::keyword("data"),
        Value::string("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"48\"/>"),
    ]);
    eval_cap
        .buffer_manager_mut()
        .get_mut(buffer_cap)
        .expect("buffer_cap")
        .put_text_property(0, 1, Value::symbol("display"), image_spec_cap);
    let cap_calls = Arc::new(AtomicUsize::new(0));
    let cap_catalog = Rc::new(NeverConvergingCatalog {
        next_attempt: AtomicU64::new(1),
    });
    eval_cap.set_display_host(Box::new(NeverConvergingHost {
        catalog: cap_catalog,
        sync_calls: Arc::clone(&cap_calls),
    }));
    let mut engine_cap = crate::font::metrics::test_catalog::layout_engine();
    let _ = engine_cap
        .query_window_layout(&mut eval_cap, frame_cap, window_cap, scope)
        .expect("8-pass cap query must terminate");
    let calls_after_first = cap_calls.load(Ordering::Acquire);
    assert!(
        calls_after_first >= 7,
        "8-pass cap must resolve across 7 retries before capping on pass 8 (got {calls_after_first})"
    );
    let _ = engine_cap
        .query_window_layout(&mut eval_cap, frame_cap, window_cap, scope)
        .expect("second query after cap must not hit stale query_cache");
    assert!(
        cap_calls.load(Ordering::Acquire) > calls_after_first,
        "cap-hit placeholder answer must not be cached in query_cache"
    );
}

#[test]
fn f2_synchronous_viewport_query_gc_between_passes_preserves_replayed_chrome() {
    use crate::display_row::measured_state::WindowChromeKind;
    use neomacs_display_protocol::{
        ImageEmbeddedMetadata, ImageId, ImageLayoutExtent, ImageLoadAttempt, ImageLoadToken,
        ImageMaskKind, ImageReportedExtent, types::DisplayWindowId,
    };
    use neovm_core::emacs_core::image_catalog::{
        ImageSyncResolution, PendingImage, ReadyImage, ResolvedImageMetadata,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct ColdCatalog {
        resolved: AtomicBool,
    }
    impl ImageCatalog for ColdCatalog {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            let load = ImageLoadToken::new(
                ImageId::new(81),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = if self.resolved.load(Ordering::Acquire) {
                ImageLayoutExtent::new(48, 29)
            } else {
                ImageLayoutExtent::new(1, 1)
            };
            ImageLookup::Pending(PendingImage::new(load, extent))
        }
    }
    struct ColdHost {
        catalog: Rc<ColdCatalog>,
        sync_calls: Arc<AtomicUsize>,
    }
    impl DisplayHost for ColdHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self.catalog.as_ref())
        }
        fn image_catalog_shared(&self) -> Option<Rc<dyn ImageCatalog>> {
            Some(Rc::clone(&self.catalog) as Rc<dyn ImageCatalog>)
        }
        fn resolve_image_sync(
            &self,
            _request: &ImageResolveRequest,
            _limit: ImageSizeLimit,
            _timeout: std::time::Duration,
        ) -> ImageSyncResolution {
            self.sync_calls.fetch_add(1, Ordering::AcqRel);
            self.catalog.resolved.store(true, Ordering::Release);
            let load = ImageLoadToken::new(
                ImageId::new(81),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            );
            let extent = ImageLayoutExtent::new(48, 29);
            ImageSyncResolution::Ready(ReadyImage {
                load,
                metadata: ResolvedImageMetadata {
                    layout: extent,
                    reported: ImageReportedExtent::new(48, 29),
                    background: 0,
                    background_transparent: true,
                    mask: ImageMaskKind::None,
                    embedded: ImageEmbeddedMetadata::EMPTY,
                },
            })
        }
    }

    // Verify that `CapturedChromeOutputs` captured inside
    // `layout_frame_rust_with_face_services` (which opens and drops its own
    // `gui_chrome_gc_roots` ScratchGcRootScope) and `DisplayWhenReplayLedger`
    // answers retained across `query_window_layout` retry passes remain
    // GC-rooted by ledger ownership across a full GC + allocation churn
    // between pass 1 and pass 2.
    {
        let (mut eval, frame, _buffer, window) = incr_editing_frame("x\n", 640, 320);
        eval.frame_manager_mut()
            .get_mut(frame)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(
            r#"(progn
                 (defvar g6-gc-ml-n 0)
                 (setq mode-line-format
                       '((:eval (progn
                                  (setq g6-gc-ml-n (1+ g6-gc-ml-n))
                                  (concat "LIVE-ML-TOKEN-" (number-to-string g6-gc-ml-n))))))
                 (setq g6-gc-ml-n 0))"#,
        )
        .expect("setup leaf chrome capture gc test");

        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        let mut ledger = crate::engine::RedisplayLispLedger::default();
        let scope = WindowLayoutQueryScope::Position {
            target: neovm_core::buffer::LispCharPos1::new(1),
        };
        // Pass 1: run leaf layout with `position_chrome: None` so chrome is
        // captured inside `layout_frame_rust_with_face_services` (below its
        // internal `gui_chrome_gc_roots` scope).
        let _ = engine.layout_frame_rust_with_face_services(
            &mut eval,
            frame,
            crate::engine::LayoutPurpose::SynchronousQuery {
                window_id: window,
                scope,
            },
            None,
            None,
            &crate::engine::rows_face_services::NoopFaceServiceFactory,
            None,
            Some(&mut ledger),
        );
        let display_win = DisplayWindowId::new(window.0 as i64);
        let captured_val = ledger
            .captured_chrome_outputs
            .get(&(display_win, WindowChromeKind::ModeLine))
            .expect("pass 1 must capture mode-line output in ledger")
            .value();
        assert_eq!(
            captured_val.as_utf8_str(),
            Some("LIVE-ML-TOKEN-1"),
            "captured mode-line string before GC"
        );
        // Force full GC and churn fresh strings to overwrite any unrooted slots.
        eval.eval_str(
            r#"(progn
                 (garbage-collect)
                 (let ((i 0) (keep nil))
                   (while (< i 2000)
                     (setq keep (cons (concat "POISON-SLOT-" (number-to-string i)) keep))
                     (setq i (1+ i))))
                 (garbage-collect))"#,
        )
        .expect("force GC between passes");
        assert_eq!(
            captured_val.as_utf8_str(),
            Some("LIVE-ML-TOKEN-1"),
            "ledger-retained mode-line string must stay GC-rooted after inner ScratchGcRootScope drops"
        );
        // Pass 2: replay captured chrome from the same ledger without re-running `:eval`.
        let _ = engine.layout_frame_rust_with_face_services(
            &mut eval,
            frame,
            crate::engine::LayoutPurpose::SynchronousQuery {
                window_id: window,
                scope,
            },
            None,
            None,
            &crate::engine::rows_face_services::NoopFaceServiceFactory,
            None,
            Some(&mut ledger),
        );
        assert_eq!(
            eval.eval_str("g6-gc-ml-n").expect("read g6-gc-ml-n"),
            Value::fixnum(1),
            "pass 2 must replay rooted captured mode-line without re-evaluating :eval"
        );
    }

    // End-to-end query_window_layout (Position with cold image) with GC forced
    // between pass 1 and pass 2 via `before_sync_image_retry_hook`.
    let (mut eval, frame, _buffer, window) = incr_editing_frame("x\n", 640, 320);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(
        r#"(progn
             (defvar g6-gc-ml-n 0)
             (setq mode-line-format
                   '((:eval (progn
                              (setq g6-gc-ml-n (1+ g6-gc-ml-n))
                              (concat "LIVE-ML-TOKEN-" (number-to-string g6-gc-ml-n))))))
             (put-text-property
              (point-min) (1+ (point-min)) 'display
              '(image :type svg :data "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"29\"/>"))
             (setq g6-gc-ml-n 0))"#,
    )
    .expect("setup gc-between-passes position query");

    let catalog = Rc::new(ColdCatalog {
        resolved: AtomicBool::new(false),
    });
    let sync_calls = Arc::new(AtomicUsize::new(0));
    eval.set_display_host(Box::new(ColdHost {
        catalog,
        sync_calls: Arc::clone(&sync_calls),
    }));

    let hook_ran = Arc::new(AtomicBool::new(false));
    let hook_ran_clone = Arc::clone(&hook_ran);
    let display_win = DisplayWindowId::new(window.0 as i64);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_before_sync_image_retry_hook_for_test(move |ctx, captured| {
        hook_ran_clone.store(true, Ordering::Release);
        let output = captured
            .get(&(display_win, WindowChromeKind::ModeLine))
            .expect("pass 1 must capture mode-line output in query ledger");
        let val = output.value();
        assert_eq!(
            val.as_utf8_str(),
            Some("LIVE-ML-TOKEN-1"),
            "captured mode-line string before GC"
        );
        ctx.eval_str(
            r#"(progn
                 (garbage-collect)
                 (let ((i 0) (keep nil))
                   (while (< i 2000)
                     (setq keep (cons (concat "POISON-SLOT-" (number-to-string i)) keep))
                     (setq i (1+ i))))
                 (garbage-collect))"#,
        )
        .expect("force GC between passes");
        assert_eq!(
            val.as_utf8_str(),
            Some("LIVE-ML-TOKEN-1"),
            "captured mode-line string must stay GC-rooted across pass 1 -> pass 2"
        );
    });

    let _query = engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Position {
                target: neovm_core::buffer::LispCharPos1::new(1),
            },
        )
        .expect("position query survives GC between cold-image passes");
    assert!(hook_ran.load(Ordering::Acquire), "retry GC hook must run");
    assert_eq!(sync_calls.load(Ordering::Acquire), 1);
    assert_eq!(
        eval.eval_str("g6-gc-ml-n").expect("read g6-gc-ml-n"),
        Value::fixnum(1),
        "mode-line :eval must run once even with GC between passes"
    );
}
