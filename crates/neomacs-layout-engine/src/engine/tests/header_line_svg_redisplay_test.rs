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
}

impl ImageCatalog for ResolvedPendingCatalog {
    fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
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
    eval.set_display_host(Box::new(ResolvedPendingHost {
        catalog: Rc::new(ResolvedPendingCatalog {
            extent: ImageLayoutExtent::new(32, 24),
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
    let (mut eval, frame_id) = header_image_frame(320);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.set_sync_image_resolve_override_for_test(|eval, _request| {
        // The evaluator's real quit flag, not a host Flow: the next
        // `maybe_quit` in the frame loop must observe it.
        eval.set_quit_flag_value(neovm_core::emacs_core::Value::symbol("t"));
        Ok(ImageSyncResolution::TimedOut {
            image_id: ImageId::new(77),
        })
    });
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(
        eval.redisplay_hook_flow_pending(),
        "a real quit raised around the image wait is deferred through redisplay"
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
