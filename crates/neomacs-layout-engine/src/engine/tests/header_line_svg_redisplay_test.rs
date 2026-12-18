//! Redisplay contract for a cold header-line image (GitHub #982, review r2).
//!
//! GNU `lookup_image` sizes a cache miss before `display_line` keeps the row.
//! One frame attempts each cold token once, replays header `:eval` on the
//! publication walk, and publishes unless the wait is quit.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use neomacs_display_protocol::{
    ImageEmbeddedMetadata, ImageId, ImageLayoutExtent, ImageLoadAttempt, ImageLoadToken,
    ImageMaskKind, ImageReportedExtent,
};
use neovm_core::emacs_core::eval::{DisplayHost, GuiFrameHostRequest};
use neovm_core::emacs_core::image_catalog::{
    ImageCatalog, ImageLookup, ImageResolveRequest, ImageSizeLimit, ImageSyncResolution,
    PendingImage, ReadyImage, ResolvedImageMetadata,
};
use neovm_core::window::DisplayFrameManagerExt;

use super::*;

fn test_load(id: u32) -> ImageLoadToken {
    ImageLoadToken::new(
        ImageId::new(id),
        ImageLoadAttempt::new(1).expect("nonzero test attempt"),
    )
}

fn ready_image(id: u32, width: u32, height: u32) -> ImageSyncResolution {
    let extent = ImageLayoutExtent::new(width, height);
    ImageSyncResolution::Ready(ReadyImage {
        load: test_load(id),
        metadata: ResolvedImageMetadata {
            layout: extent,
            reported: ImageReportedExtent::new(width, height),
            background: 0,
            background_transparent: true,
            mask: ImageMaskKind::None,
            embedded: ImageEmbeddedMetadata::EMPTY,
        },
    })
}

struct PendingCatalog {
    width: u32,
    height: u32,
}

impl ImageCatalog for PendingCatalog {
    fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        ImageLookup::Pending(PendingImage::new(
            test_load(77),
            ImageLayoutExtent::new(self.width, self.height),
        ))
    }
}

struct PendingHost {
    catalog: Rc<PendingCatalog>,
}

impl DisplayHost for PendingHost {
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
}

/// A catalog whose pending slot already carries the decoded extent: only the
/// upload remains, so redisplay must NOT owe it a synchronous resolve.
struct ResolvedPendingCatalog {
    extent: ImageLayoutExtent,
    lookups: Arc<AtomicUsize>,
}

impl ImageCatalog for ResolvedPendingCatalog {
    fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        self.lookups.fetch_add(1, Ordering::AcqRel);
        ImageLookup::Pending(PendingImage::resolved(test_load(77), self.extent))
    }
}

struct ResolvedPendingHost {
    catalog: Rc<ResolvedPendingCatalog>,
}

impl DisplayHost for ResolvedPendingHost {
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
}

/// A catalog whose every lookup reserves a FRESH placeholder token, so each
/// walk owes another resolve and the frame can reach its real pass cap.
struct FreshTokenCatalog {
    next_id: std::cell::Cell<u32>,
    lookups: Arc<AtomicUsize>,
}

impl ImageCatalog for FreshTokenCatalog {
    fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        self.lookups.fetch_add(1, Ordering::AcqRel);
        let id = self.next_id.get() + 1;
        self.next_id.set(id);
        ImageLookup::Pending(PendingImage::new(
            test_load(77 + id),
            ImageLayoutExtent::new(1, 1),
        ))
    }
}

struct FreshTokenHost {
    catalog: Rc<FreshTokenCatalog>,
}

impl DisplayHost for FreshTokenHost {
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
}

struct TimeoutHost {
    timeouts: Arc<Mutex<Vec<Duration>>>,
}

impl DisplayHost for TimeoutHost {
    fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(self)
    }
    fn resolve_image_sync(
        &self,
        _request: &ImageResolveRequest,
        _limit: ImageSizeLimit,
        timeout: Duration,
    ) -> ImageSyncResolution {
        self.timeouts.lock().expect("timeouts").push(timeout);
        ImageSyncResolution::TimedOut {
            image_id: ImageId::new(77),
        }
    }
}

impl ImageCatalog for TimeoutHost {
    fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        ImageLookup::Pending(PendingImage::new(
            test_load(77),
            ImageLayoutExtent::new(1, 1),
        ))
    }
}

fn bind_mini(eval: &mut neovm_core::emacs_core::Context, frame_id: neovm_core::window::FrameId) {
    let minibuffer = eval
        .buffer_manager_mut()
        .find_buffer_by_name(" *Minibuf-0*")
        .unwrap_or_else(|| eval.buffer_manager_mut().create_buffer(" *Minibuf-0*"));
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id)
        && let Some(leaf) = frame.minibuffer_leaf.as_mut()
    {
        leaf.set_buffer(minibuffer);
    }
}

fn header_image_frame(
    height: u32,
) -> (neovm_core::emacs_core::Context, neovm_core::window::FrameId) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.set_display_host(Box::new(PendingHost {
        catalog: Rc::new(PendingCatalog {
            width: 32,
            height: 24,
        }),
    }));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil tab-line-format nil)
             (setq header-line-format
               '(:eval (propertize " "
                         'display '(image :type png :file "/tmp/neomacs-header-cold.png"
                                          :max-width 32 :max-height 24)))))"#,
    )
    .expect("header image");
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("body\n");
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("header-svg-redisplay", 480, height, buf_id);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));
    (eval, frame_id)
}

fn selected_window(
    eval: &neovm_core::emacs_core::Context,
    frame_id: neovm_core::window::FrameId,
) -> neovm_core::window::WindowId {
    eval.frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
}

#[test]
fn one_frame_resolves_a_cold_header_image_once_and_publishes() {
    let (mut eval, frame_id) = header_image_frame(320);
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test({
        let calls = Arc::clone(&calls);
        move |_eval, _request| {
            calls.fetch_add(1, Ordering::AcqRel);
            Ok(ImageSyncResolution::Unsupported)
        }
    });
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        calls.load(Ordering::Acquire),
        1,
        "one cold token is sized once per frame"
    );
    assert!(
        engine.last_frame_display_state.is_some(),
        "an unsizable image still publishes the placeholder row"
    );
    assert_eq!(
        engine.last_frame_window_layout_attempts(selected_window(&eval, frame_id)),
        3,
        "the image retry publishes, then one chrome walk settles the face estimate against the measured row"
    );
}

#[test]
fn eight_windows_share_one_image_resolve() {
    let (mut eval, frame_id) = header_image_frame(1600);
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    let mut window = selected_window(&eval, frame_id);
    let mut windows = vec![window];
    for _ in 0..7 {
        window = eval
            .frame_manager_mut()
            .split_window(
                frame_id,
                window,
                neovm_core::window::SplitDirection::Vertical,
                buf_id,
                None,
                neovm_core::window::SplitPlacement::AfterTarget,
            )
            .expect("split-window-below");
        windows.push(window);
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test({
        let calls = Arc::clone(&calls);
        move |_eval, _request| {
            calls.fetch_add(1, Ordering::AcqRel);
            Ok(ImageSyncResolution::Unsupported)
        }
    });
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(calls.load(Ordering::Acquire), 1);
    assert!(engine.last_frame_display_state.is_some());
    let attempts: Vec<usize> = windows
        .iter()
        .map(|window| engine.last_frame_window_layout_attempts(*window))
        .collect();
    assert!(
        attempts
            .iter()
            .all(|count| (2..=windows.len()).contains(count)),
        "one resolve covers every window; chrome convergence rewalks earlier windows, got {attempts:?}"
    );
}

#[test]
fn header_eval_runs_once_when_the_image_retry_replays_chrome() {
    let (mut eval, frame_id) = header_image_frame(320);
    eval.eval_str(
        r#"(progn
             (setq neo-evals 0)
             (setq header-line-format
               '(:eval (progn
                         (setq neo-evals (1+ neo-evals))
                         (propertize " "
                           'display '(image :type png :file "/tmp/neomacs-header-cold.png"
                                            :max-width 32 :max-height 24))))))"#,
    )
    .expect("counting header");
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test(|_eval, _request| Ok(ready_image(77, 32, 24)));
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_some());
    assert_eq!(
        eval.eval_str("neo-evals").expect("counter").as_int(),
        Some(1),
        "the publication walk replays the header string"
    );
}

#[test]
fn image_resolve_pass_cap_still_publishes() {
    let (mut eval, frame_id) = header_image_frame(320);
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test({
        let calls = Arc::clone(&calls);
        move |_eval, _request| {
            calls.fetch_add(1, Ordering::AcqRel);
            Ok(ImageSyncResolution::TimedOut {
                image_id: ImageId::new(77),
            })
        }
    });
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        calls.load(Ordering::Acquire),
        1,
        "a timed-out token is attempted once; the receipt lets the next walk publish"
    );
    assert!(
        engine.last_frame_display_state.is_some(),
        "the receipt walk publishes the placeholder"
    );
    let attempts = engine.last_frame_window_layout_attempts(selected_window(&eval, frame_id));
    assert!(
        (2..=3).contains(&attempts),
        "one timeout receipt publishes on the next walk; chrome convergence may add one more, got {attempts}"
    );
}

#[test]
fn resolved_pending_extent_owes_no_second_walk() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let lookups = Arc::new(AtomicUsize::new(0));
    eval.set_display_host(Box::new(ResolvedPendingHost {
        catalog: Rc::new(ResolvedPendingCatalog {
            extent: ImageLayoutExtent::new(32, 24),
            lookups: Arc::clone(&lookups),
        }),
    }));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil tab-line-format nil)
             (setq header-line-format
               '(:eval (propertize " "
                         'display '(image :type png :file "/tmp/neomacs-header-resolved.png"
                                          :max-width 32 :max-height 24)))))"#,
    )
    .expect("header image");
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("body\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("header-svg-resolved", 480, 320, buf_id);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test({
        let calls = Arc::clone(&calls);
        move |_eval, _request| {
            calls.fetch_add(1, Ordering::AcqRel);
            Ok(ImageSyncResolution::Unsupported)
        }
    });
    // Initial frame converges chrome height once; no image-retry resolve runs.
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(
        engine.last_frame_display_state.is_some(),
        "the resolved pending extent is a real height, so the frame publishes"
    );
    assert_eq!(
        calls.load(Ordering::Acquire),
        0,
        "a decoded-but-not-uploaded slot is never synchronously resolved again"
    );
    // Steady frame after chrome convergence: forcing a header walk must cost
    // exactly ONE walk and ONE lookup, with zero image-resolve retries.
    let win = selected_window(&eval, frame_id);
    let before = lookups.load(Ordering::Acquire);
    eval.eval_str("(force-mode-line-update t)")
        .expect("force-mode-line-update");
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        engine.last_frame_window_layout_attempts(win),
        1,
        "a resolved pending extent must take exactly ONE walk per steady redisplay"
    );
    assert_eq!(
        lookups.load(Ordering::Acquire) - before,
        1,
        "a resolved pending extent must consult the image catalog once per steady redisplay"
    );
    assert_eq!(calls.load(Ordering::Acquire), 0);
}

#[inline(never)]
fn header_svg_982_callgrind_twenty_redisplays(
    engine: &mut LayoutEngine,
    eval: &mut neovm_core::emacs_core::Context,
    frame_id: neovm_core::window::FrameId,
    win: neovm_core::window::WindowId,
    lookups: &AtomicUsize,
) {
    let start_lookups = lookups.load(Ordering::Acquire);
    for _ in 0..20 {
        eval.eval_str("(force-mode-line-update t)")
            .expect("force-mode-line-update");
        engine.layout_frame_rust(eval, frame_id);
        assert_eq!(
            engine.last_frame_window_layout_attempts(win),
            1,
            "every steady header-SVG redisplay must take 1 walk"
        );
    }
    assert_eq!(
        lookups.load(Ordering::Acquire) - start_lookups,
        20,
        "twenty steady header-SVG redisplays must perform exactly 20 image lookups"
    );
}

#[test]
fn header_svg_resolved_pending_walks_once_across_twenty_redisplays() {
    // Narrow Callgrind boundary for #982 N2: initialization and chrome
    // convergence stay outside `header_svg_982_callgrind_twenty_redisplays`;
    // the measured loop exercises 20 steady header-SVG redisplays with a
    // decoded-not-yet-uploaded (`PendingExtent::Resolved`) 80x40 SVG.
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let lookups = Arc::new(AtomicUsize::new(0));
    eval.set_display_host(Box::new(ResolvedPendingHost {
        catalog: Rc::new(ResolvedPendingCatalog {
            extent: ImageLayoutExtent::new(80, 40),
            lookups: Arc::clone(&lookups),
        }),
    }));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil tab-line-format nil)
             (setq header-line-format
               '(:eval (propertize " "
                         'display '(image :type svg :data
                                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"40\"/>")))))"#,
    )
    .expect("svg header");
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("line one\nline two\nline three\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("header-svg-callgrind", 640, 480, buf_id);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));

    let resolves = Arc::new(AtomicUsize::new(0));
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test({
        let resolves = Arc::clone(&resolves);
        move |_eval, _request| {
            resolves.fetch_add(1, Ordering::AcqRel);
            Ok(ImageSyncResolution::Unsupported)
        }
    });
    // Warmup: settle chrome height at 40 px outside the Callgrind boundary.
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_some());

    let win = selected_window(&eval, frame_id);
    header_svg_982_callgrind_twenty_redisplays(&mut engine, &mut eval, frame_id, win, &lookups);
    assert_eq!(resolves.load(Ordering::Acquire), 0);
}

#[test]
fn image_resolve_pass_cap_publishes_after_the_real_cap() {
    let lookups = Arc::new(AtomicUsize::new(0));
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.set_display_host(Box::new(FreshTokenHost {
        catalog: Rc::new(FreshTokenCatalog {
            next_id: std::cell::Cell::new(0),
            lookups: Arc::clone(&lookups),
        }),
    }));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil tab-line-format nil)
             (setq header-line-format
               '(:eval (propertize " "
                         'display '(image :type png :file "/tmp/neomacs-header-cap.png"
                                          :max-width 32 :max-height 24)))))"#,
    )
    .expect("header image");
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("body\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("header-svg-pass-cap", 480, 320, buf_id);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test({
        let calls = Arc::clone(&calls);
        move |_eval, _request| {
            calls.fetch_add(1, Ordering::AcqRel);
            Ok(ImageSyncResolution::TimedOut {
                image_id: ImageId::new(77),
            })
        }
    });
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(
        engine.last_frame_display_state.is_some(),
        "the pass-cap walk publishes the typed TimedOut placeholder"
    );
    assert_eq!(
        calls.load(Ordering::Acquire),
        (super::MAX_SYNC_IMAGE_RESOLVE_PASSES - 1) as usize,
        "a fresh placeholder each pass reaches the real cap exactly once"
    );
    assert!(lookups.load(Ordering::Acquire) >= super::MAX_SYNC_IMAGE_RESOLVE_PASSES);
}

#[test]
fn quit_during_image_resolve_does_not_publish() {
    let (mut eval, frame_id) = header_image_frame(320);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test(|_eval, _request| {
        Err(neovm_core::emacs_core::error::signal("quit", Vec::new()))
    });
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_none());
    assert!(eval.redisplay_hook_flow_pending());
}

#[test]
fn quit_flag_set_between_image_slices_defers_through_redisplay() {
    // Drive the PRODUCTION between-slices poll in `wait_for_redisplay_image`
    // (no test override): slice 1 returns `TimedOut` after raising the real
    // cross-thread `quit_requested` atomic, so the loop's `maybe_quit()`
    // between slice 1 and slice 2 must abort before slice 2 runs.
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let slices = Arc::new(AtomicUsize::new(0));
    struct QuitAfterFirstSliceHost {
        quit: neovm_value::quit::QuitRequest,
        slices: Arc<AtomicUsize>,
    }
    impl DisplayHost for QuitAfterFirstSliceHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self)
        }
        fn resolve_image_sync(
            &self,
            _request: &ImageResolveRequest,
            _limit: ImageSizeLimit,
            _timeout: Duration,
        ) -> ImageSyncResolution {
            let n = self.slices.fetch_add(1, Ordering::AcqRel) + 1;
            if n == 1 {
                self.quit.request();
            }
            ImageSyncResolution::TimedOut {
                image_id: ImageId::new(77),
            }
        }
    }
    impl ImageCatalog for QuitAfterFirstSliceHost {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            ImageLookup::Pending(PendingImage::new(
                test_load(77),
                ImageLayoutExtent::new(1, 1),
            ))
        }
    }
    let quit = eval.quit_requested.clone();
    eval.set_display_host(Box::new(QuitAfterFirstSliceHost {
        quit,
        slices: Arc::clone(&slices),
    }));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil tab-line-format nil)
             (setq header-line-format
               '(:eval (propertize " "
                         'display '(image :type png :file "/tmp/neomacs-header-quit-slice.png")))))"#,
    )
    .expect("header image");
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("body\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("header-quit-slice", 480, 320, buf_id);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        slices.load(Ordering::Acquire),
        1,
        "production between-slices maybe_quit must stop immediately after slice 1"
    );
    assert!(
        engine.last_frame_display_state.is_none(),
        "an interrupted image wait must not publish"
    );
    assert!(
        eval.redisplay_hook_flow_pending(),
        "a real quit raised between image wait slices is deferred through redisplay"
    );
}

#[test]
fn non_quit_image_host_fault_still_publishes() {
    let (mut eval, frame_id) = header_image_frame(320);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test(|_eval, _request| {
        Err(neovm_core::emacs_core::error::signal(
            "error",
            vec![neovm_core::emacs_core::Value::string("host fault")],
        ))
    });
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(
        engine.last_frame_display_state.is_some(),
        "a non-quit host fault keeps the placeholder row"
    );
    assert!(!eval.redisplay_hook_flow_pending());
}

#[test]
fn stalled_decoder_probes_once_on_the_next_redisplay() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(TimeoutHost {
        timeouts: Arc::clone(&timeouts),
    }));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil tab-line-format nil)
             (setq header-line-format
               '(:eval (propertize " "
                         'display '(image :type png :file "/tmp/neomacs-header-stalled.png")))))"#,
    )
    .expect("stalled header");
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("body\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("header-stalled", 480, 320, buf_id);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_some());
    let first: Vec<Duration> = timeouts.lock().expect("timeouts").clone();
    let slice_count = (super::SYNC_IMAGE_FRAME_DEADLINE.as_millis()
        / super::SYNC_IMAGE_QUIT_POLL.as_millis()) as usize;
    assert_eq!(first.len(), slice_count);
    assert!(
        first
            .iter()
            .all(|timeout| *timeout == super::SYNC_IMAGE_QUIT_POLL)
    );

    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_some());
    let second = timeouts.lock().expect("timeouts");
    assert_eq!(second.len(), slice_count + 1);
    assert_eq!(*second.last().expect("probe"), Duration::ZERO);
}

#[test]
fn resolved_header_image_is_what_the_publication_walk_measures() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let resolved = Arc::new(AtomicBool::new(false));
    struct FlipCatalog {
        resolved: Arc<AtomicBool>,
    }
    impl ImageCatalog for FlipCatalog {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            let load = test_load(91);
            if self.resolved.load(Ordering::Acquire) {
                let extent = ImageLayoutExtent::new(80, 40);
                ImageLookup::Ready(ReadyImage {
                    load,
                    metadata: ResolvedImageMetadata {
                        layout: extent,
                        reported: ImageReportedExtent::new(80, 40),
                        background: 0,
                        background_transparent: true,
                        mask: ImageMaskKind::None,
                        embedded: ImageEmbeddedMetadata::EMPTY,
                    },
                })
            } else {
                ImageLookup::Pending(PendingImage::new(load, ImageLayoutExtent::new(1, 1)))
            }
        }
    }
    struct FlipHost {
        catalog: Rc<FlipCatalog>,
    }
    impl DisplayHost for FlipHost {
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
    }
    let catalog = Rc::new(FlipCatalog {
        resolved: Arc::clone(&resolved),
    });
    eval.set_display_host(Box::new(FlipHost { catalog }));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil tab-line-format nil)
             (setq header-line-format
               '(:eval (propertize " "
                         'display '(image :type svg :data
                                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"40\"/>")))))"#,
    )
    .expect("svg header");
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("body\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("header-flip", 480, 320, buf_id);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let flag = Arc::clone(&resolved);
    engine.set_sync_image_resolve_override_for_test(move |_eval, _request| {
        flag.store(true, Ordering::Release);
        Ok(ready_image(91, 80, 40))
    });
    engine.layout_frame_rust(&mut eval, frame_id);
    let heights: Vec<f32> = engine
        .last_frame_display_state
        .as_ref()
        .expect("published")
        .window_matrices
        .iter()
        .flat_map(|window| window.matrix.rows.iter())
        .filter(|row| {
            row.enabled
                && row.role == neomacs_display_protocol::frame_glyphs::GlyphRowRole::HeaderLine
        })
        .map(|row| row.height_px)
        .collect();
    assert!(
        !heights.is_empty() && heights.iter().all(|height| *height >= 40.0),
        "publication walk must measure the decoded header, got {heights:?}"
    );
}

#[test]
fn child_frame_redisplay_does_not_clear_another_frames_timed_out_image() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(TimeoutHost {
        timeouts: Arc::clone(&timeouts),
    }));
    let buf_a = eval.buffer_manager_mut().create_buffer("*stalled-a*");
    eval.buffer_manager_mut()
        .get_mut(buf_a)
        .expect("buf_a")
        .insert("body a\n");
    eval.buffer_manager_mut().set_current(buf_a);
    eval.eval_str(
        r#"(progn
             (set (make-local-variable 'mode-line-format) nil)
             (set (make-local-variable 'tab-line-format) nil)
             (set (make-local-variable 'header-line-format)
               '(:eval (propertize " "
                         'display '(image :type png :file "/tmp/neomacs-frame-a-stalled.png")))))"#,
    )
    .expect("stalled header on buf_a");

    let buf_b = eval.buffer_manager_mut().create_buffer("*plain-b*");
    eval.buffer_manager_mut()
        .get_mut(buf_b)
        .expect("buf_b")
        .insert("plain child frame\n");
    eval.buffer_manager_mut().set_current(buf_b);
    eval.eval_str(
        r#"(progn
             (set (make-local-variable 'mode-line-format) nil)
             (set (make-local-variable 'tab-line-format) nil)
             (set (make-local-variable 'header-line-format) nil))"#,
    )
    .expect("plain buf_b");

    let frame_a = eval
        .frame_manager_mut()
        .create_frame("frame-a", 480, 320, buf_a);
    bind_mini(&mut eval, frame_a);
    eval.frame_manager_mut()
        .get_mut(frame_a)
        .expect("frame_a")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));

    let frame_b = eval
        .frame_manager_mut()
        .create_frame("child-frame-b", 320, 200, buf_b);
    bind_mini(&mut eval, frame_b);
    eval.frame_manager_mut()
        .get_mut(frame_b)
        .expect("frame_b")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let slice_count = (super::SYNC_IMAGE_FRAME_DEADLINE.as_millis()
        / super::SYNC_IMAGE_QUIT_POLL.as_millis()) as usize;

    engine.layout_frame_rust(&mut eval, frame_a);
    assert_eq!(timeouts.lock().expect("timeouts").len(), slice_count);

    // An image-free redisplay of a sibling/child frame must NOT clear frame_a's
    // remembered timed-out load.
    engine.layout_frame_rust(&mut eval, frame_b);
    assert_eq!(timeouts.lock().expect("timeouts").len(), slice_count);

    // frame_a's next redisplay must still probe once with Duration::ZERO.
    engine.layout_frame_rust(&mut eval, frame_a);
    let recorded = timeouts.lock().expect("timeouts");
    assert_eq!(
        recorded.len(),
        slice_count + 1,
        "child frame redisplay must not reset frame_a back to a full fresh wait"
    );
    assert_eq!(*recorded.last().expect("zero probe"), Duration::ZERO);
}

#[test]
fn deleted_frame_prunes_its_timed_out_image_memory() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(TimeoutHost {
        timeouts: Arc::clone(&timeouts),
    }));
    let buf_a = eval.buffer_manager_mut().create_buffer("*delete-a*");
    eval.buffer_manager_mut()
        .get_mut(buf_a)
        .expect("buf_a")
        .insert("body\n");
    eval.buffer_manager_mut().set_current(buf_a);
    eval.eval_str(
        r#"(progn
             (set (make-local-variable 'mode-line-format) nil)
             (set (make-local-variable 'tab-line-format) nil)
             (set (make-local-variable 'header-line-format)
               '(:eval (propertize " "
                         'display '(image :type png :file "/tmp/neomacs-delete-stalled.png")))))"#,
    )
    .expect("stalled header");
    let buf_b = eval.buffer_manager_mut().create_buffer("*keep-b*");
    eval.buffer_manager_mut()
        .get_mut(buf_b)
        .expect("buf_b")
        .insert("keep\n");
    eval.buffer_manager_mut().set_current(buf_b);
    eval.eval_str(
        "(progn (set (make-local-variable 'mode-line-format) nil) \
                (set (make-local-variable 'tab-line-format) nil) \
                (set (make-local-variable 'header-line-format) nil))",
    )
    .expect("plain");

    let frame_a = eval
        .frame_manager_mut()
        .create_frame("frame-a-del", 480, 320, buf_a);
    bind_mini(&mut eval, frame_a);
    eval.frame_manager_mut()
        .get_mut(frame_a)
        .expect("frame_a")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));

    let frame_b = eval
        .frame_manager_mut()
        .create_frame("frame-b-keep", 480, 320, buf_b);
    bind_mini(&mut eval, frame_b);
    eval.frame_manager_mut()
        .get_mut(frame_b)
        .expect("frame_b")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_a);
    assert!(
        engine.timed_out_image_loads.contains_key(&frame_a),
        "frame_a's timeout must be recorded under frame_a"
    );

    let _ = eval.frame_manager_mut().delete_frame(frame_a);
    engine.layout_frame_rust(&mut eval, frame_b);
    assert!(
        !engine.timed_out_image_loads.contains_key(&frame_a),
        "deleted frame_a must be pruned from timed_out_image_loads"
    );
}

#[test]
fn timed_out_load_survives_later_resolve_pass_and_shares_frame_budget() {
    // Pass 1 meets cold load A (times out, spending the frame's 1 s budget).
    // Pass 2 meets cold load B (a different token), which must share the
    // remaining frame budget (Duration::ZERO) and resolves Ready.
    // On the NEXT redisplay, load A must STILL be remembered as timed out and
    // probed once with Duration::ZERO — pass 2's resolve of B must NOT
    // overwrite or erase pass 1's memory of A.
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let calls: Arc<Mutex<Vec<(String, Duration)>>> = Arc::new(Mutex::new(Vec::new()));
    let b_cold_after_a = Arc::new(AtomicBool::new(false));
    let b_resolved = Arc::new(AtomicBool::new(false));

    struct TwoPassHost {
        calls: Arc<Mutex<Vec<(String, Duration)>>>,
        b_cold_after_a: Arc<AtomicBool>,
        b_resolved: Arc<AtomicBool>,
    }
    impl DisplayHost for TwoPassHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self)
        }
        fn resolve_image_sync(
            &self,
            request: &ImageResolveRequest,
            _limit: ImageSizeLimit,
            timeout: Duration,
        ) -> ImageSyncResolution {
            let label = match &request.source {
                neovm_core::emacs_core::image_catalog::ImageResolveSource::File(name) => {
                    name.as_utf8_str().unwrap_or("file").to_string()
                }
                _ => "data".to_string(),
            };
            self.calls
                .lock()
                .expect("calls")
                .push((label.clone(), timeout));
            if label.contains("load-a") {
                self.b_cold_after_a.store(true, Ordering::Release);
                ImageSyncResolution::TimedOut {
                    image_id: ImageId::new(101),
                }
            } else {
                self.b_resolved.store(true, Ordering::Release);
                ready_image(102, 16, 16)
            }
        }
    }
    impl ImageCatalog for TwoPassHost {
        fn lookup(&self, request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            let is_a = matches!(
                &request.source,
                neovm_core::emacs_core::image_catalog::ImageResolveSource::File(name)
                    if name.as_utf8_str().is_some_and(|s| s.contains("load-a"))
            );
            if is_a {
                ImageLookup::Pending(PendingImage::new(
                    test_load(101),
                    ImageLayoutExtent::new(1, 1),
                ))
            } else if self.b_cold_after_a.load(Ordering::Acquire)
                && !self.b_resolved.load(Ordering::Acquire)
            {
                ImageLookup::Pending(PendingImage::new(
                    test_load(102),
                    ImageLayoutExtent::new(1, 1),
                ))
            } else {
                ImageLookup::Ready(ReadyImage {
                    load: test_load(102),
                    metadata: ResolvedImageMetadata {
                        layout: ImageLayoutExtent::new(16, 16),
                        reported: ImageReportedExtent::new(16, 16),
                        background: 0,
                        background_transparent: true,
                        mask: ImageMaskKind::None,
                        embedded: ImageEmbeddedMetadata::EMPTY,
                    },
                })
            }
        }
    }

    eval.set_display_host(Box::new(TwoPassHost {
        calls: Arc::clone(&calls),
        b_cold_after_a: Arc::clone(&b_cold_after_a),
        b_resolved: Arc::clone(&b_resolved),
    }));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil tab-line-format nil)
             (setq header-line-format
               '(:eval (concat
                         (propertize "a" 'display '(image :type png :file "/tmp/neomacs-load-a.png"))
                         (propertize "b" 'display '(image :type png :file "/tmp/neomacs-load-b.png"))))))"#,
    )
    .expect("two-image header");
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("body\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("two-pass-n1", 480, 320, buf_id);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let slice_count = (super::SYNC_IMAGE_FRAME_DEADLINE.as_millis()
        / super::SYNC_IMAGE_QUIT_POLL.as_millis()) as usize;

    // Frame 1: pass 1 times out A across `slice_count` slices; pass 2 meets B
    // and must share the remaining (now zero) budget, then resolves B Ready.
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_some());
    {
        let log = calls.lock().expect("calls");
        let a_calls: Vec<Duration> = log
            .iter()
            .filter(|(label, _)| label.contains("load-a"))
            .map(|(_, d)| *d)
            .collect();
        let b_calls: Vec<Duration> = log
            .iter()
            .filter(|(label, _)| label.contains("load-b"))
            .map(|(_, d)| *d)
            .collect();
        assert_eq!(a_calls.len(), slice_count);
        assert_eq!(
            b_calls,
            vec![Duration::ZERO],
            "pass 2 must share pass 1's exhausted frame budget instead of starting a fresh 1 s wait"
        );
    }

    calls.lock().expect("calls").clear();

    // Frame 2: load A is still on screen; pass 2's resolution of B must NOT
    // have erased A from this frame's timed-out memory.
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_some());
    let frame2_a: Vec<Duration> = calls
        .lock()
        .expect("calls")
        .iter()
        .filter(|(label, _)| label.contains("load-a"))
        .map(|(_, d)| *d)
        .collect();
    assert_eq!(
        frame2_a,
        vec![Duration::ZERO],
        "load A must still be remembered across pass 2's load B and probed once with ZERO"
    );
}

#[test]
fn timed_out_image_inhibits_fast_replay_only_for_window_showing_it() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(TimeoutHost {
        timeouts: Arc::clone(&timeouts),
    }));

    let buf_img = eval.buffer_manager_mut().create_buffer("*win-img*");
    eval.buffer_manager_mut()
        .get_mut(buf_img)
        .expect("buf_img")
        .insert("image window body\n");
    eval.buffer_manager_mut().set_current(buf_img);
    eval.eval_str(
        r#"(progn
             (set (make-local-variable 'mode-line-format) nil)
             (set (make-local-variable 'tab-line-format) nil)
             (set (make-local-variable 'header-line-format)
               '(:eval (propertize " "
                         'display '(image :type png :file "/tmp/neomacs-win1-stalled.png")))))"#,
    )
    .expect("header on buf_img");

    let buf_plain = eval.buffer_manager_mut().create_buffer("*win-plain*");
    eval.buffer_manager_mut()
        .get_mut(buf_plain)
        .expect("buf_plain")
        .insert("plain sibling body\n");
    eval.buffer_manager_mut().set_current(buf_plain);
    eval.eval_str(
        "(progn (set (make-local-variable 'mode-line-format) nil) \
                (set (make-local-variable 'tab-line-format) nil) \
                (set (make-local-variable 'header-line-format) nil))",
    )
    .expect("plain buf");

    let frame_id = eval
        .frame_manager_mut()
        .create_frame("replay-scope", 640, 480, buf_img);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));
    let win_img = selected_window(&eval, frame_id);
    let win_plain = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            win_img,
            neovm_core::window::SplitDirection::Vertical,
            buf_plain,
            None,
            neovm_core::window::SplitPlacement::AfterTarget,
        )
        .expect("split-window-below");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    // Redisplay 1: populates retained matrices for both windows and records
    // win_img's timed-out image load.
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_some());

    // Redisplay 2 (unchanged): win_img must NOT reuse fast replay because its
    // retained rows show the timed-out image, while sibling win_plain MUST
    // keep its fast replay.
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_some());
    let disp_img = DisplayWindowId::new(win_img.0 as i64);
    let disp_plain = DisplayWindowId::new(win_plain.0 as i64);
    assert!(
        !engine.cursor_only_window_ids.contains(&disp_img)
            && !engine.gnu_skipped_window_ids.contains(&disp_img),
        "window displaying the timed-out image must lose fast replay so it probes again"
    );
    assert!(
        engine.cursor_only_window_ids.contains(&disp_plain)
            || engine.gnu_skipped_window_ids.contains(&disp_plain),
        "sibling window without the timed-out image must keep fast replay"
    );
}

/// `#982 r4` follow-up 3: a permanently stalled image load must stay at exactly
/// one zero-wait (`Duration::ZERO`) probe per redisplay across many steady
/// frames, with bounded per-frame timed-out memory (zero growth).
#[test]
fn stalled_load_zero_wait_probe_stays_one_probe_per_redisplay_across_many_frames() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(TimeoutHost {
        timeouts: Arc::clone(&timeouts),
    }));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil tab-line-format nil)
             (setq header-line-format
               '(:eval (propertize " "
                         'display '(image :type png :file "/tmp/neomacs-stalled-steady.png")))))"#,
    )
    .expect("stalled header");
    let buf_id = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("stalled body\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("stalled-steady-probes", 480, 320, buf_id);
    bind_mini(&mut eval, frame_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let slice_count = (super::SYNC_IMAGE_FRAME_DEADLINE.as_millis()
        / super::SYNC_IMAGE_QUIT_POLL.as_millis()) as usize;

    // Frame 1: consumes the initial frame deadline across `slice_count` slices.
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(engine.last_frame_display_state.is_some());
    assert_eq!(
        timeouts.lock().expect("timeouts").len(),
        slice_count,
        "frame 1 must consume the initial bounded sync deadline"
    );

    // Frames 2..=12: every subsequent redisplay must issue exactly ONE
    // zero-wait probe (`Duration::ZERO`), and per-frame timed-out memory must
    // stay bounded at 1 load / 1 image ID with zero growth.
    for frame in 2..=12 {
        timeouts.lock().expect("timeouts").clear();
        engine.layout_frame_rust(&mut eval, frame_id);
        assert!(engine.last_frame_display_state.is_some());
        let recorded = timeouts.lock().expect("timeouts").clone();
        assert_eq!(
            recorded,
            vec![Duration::ZERO],
            "frame {frame}: stalled load must stay at exactly one Duration::ZERO probe per redisplay"
        );
        assert_eq!(
            engine.timed_out_image_loads.len(),
            1,
            "frame {frame}: timed-out map must stay at 1 frame entry"
        );
        let entry = engine
            .timed_out_image_loads
            .get(&frame_id)
            .expect("frame entry for stalled load");
        assert_eq!(
            entry.loads.len(),
            1,
            "frame {frame}: timed-out load set must not grow"
        );
        assert_eq!(
            entry.image_ids.len(),
            1,
            "frame {frame}: timed-out image-id index must not grow"
        );
    }
}
