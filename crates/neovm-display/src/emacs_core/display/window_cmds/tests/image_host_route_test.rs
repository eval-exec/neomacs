//! S3b.1 class 4: a Green worker's image host queries and cache operations
//! reach main's `DisplayHost` over the host-service hop. GNU's `src/image.c`
//! (`Fimage_size`, `Fimage_mask_p`, `Fimage_metadata`, `Fclear_image_cache`,
//! `Fimage_flush`, `Fimage_cache_size`) has no thread test; before class 4 a
//! hosted worker saw `eval.display_host == None` and either signalled
//! `"Window system frame should be used"`, returned 0, or fell back to char
//! geometry in `window-text-pixel-size`.

use crate::emacs_core::image_catalog::{
    ImageAnimationInvalidation, ImageCatalog, ImageEmbeddedMetadata, ImageFrameDelay, ImageId,
    ImageInvalidation, ImageInvalidationResult, ImageLayoutExtent, ImageLoadAttempt,
    ImageLoadToken, ImageLookup, ImageMaskKind, ImageResolveRequest, ImageResolveSource,
    ImageSizeLimit, ImageSyncResolution, PendingImage, ReadyImage, ResolvedImageMetadata,
};
use crate::window::DisplayFrameManagerExt;
use neomacs_display_protocol::FailedImageExtent;
use neomacs_display_protocol::image_diagnostic::{
    ImageDiagnostic, ImageDiagnosticSubject, ImageFormatName,
};
use neovm_eval::emacs_core::eval::{Context, DisplayHost, GuiFrameHostRequest};
use neovm_eval::emacs_core::print::print_value;
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Generate a valid minimal PNG with the requested `(width, height)` in IHDR.
fn minimal_png_bytes(width: u32, height: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc: u32 = 0xffff_ffff;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0xedb8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(
        &mut out,
        b"IDAT",
        &[
            0x78, 0x01, 0x01, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01,
        ],
    );
    push_chunk(&mut out, b"IEND", &[]);
    out
}

/// Extract `(width, height)` from a PNG IHDR chunk when bytes carry a valid PNG signature.
fn parse_png_ihdr_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (width > 0 && height > 0).then_some((width, height))
}

fn test_load(id: u32) -> ImageLoadToken {
    ImageLoadToken::new(
        ImageId::new(id),
        ImageLoadAttempt::new(1).expect("nonzero attempt"),
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
enum SyncMode {
    #[default]
    DecodePng,
    LoadFailed {
        diagnostic: String,
        failed_extent: FailedImageExtent,
        embedded: ImageEmbeddedMetadata,
    },
    TimedOut(u32),
    Unsupported,
}

struct ImageHostState {
    sync_mode: RefCell<SyncMode>,
    mask: Cell<ImageMaskKind>,
    embedded: RefCell<ImageEmbeddedMetadata>,
    cache_size_bytes: Cell<i64>,
    pending_diagnostics: RefCell<Vec<String>>,
    sync_requests: RefCell<Vec<ImageResolveRequest>>,
    lookup_requests: RefCell<Vec<ImageResolveRequest>>,
    invalidations: RefCell<Vec<ImageInvalidation>>,
    animation_invalidations: RefCell<Vec<ImageAnimationInvalidation>>,
}

impl Default for ImageHostState {
    fn default() -> Self {
        Self {
            sync_mode: RefCell::new(SyncMode::DecodePng),
            mask: Cell::new(ImageMaskKind::Clipping),
            embedded: RefCell::new(ImageEmbeddedMetadata::animation(
                3,
                ImageFrameDelay::milliseconds(100, 1).expect("valid delay"),
            )),
            cache_size_bytes: Cell::new(12_288),
            pending_diagnostics: RefCell::new(Vec::new()),
            sync_requests: RefCell::new(Vec::new()),
            lookup_requests: RefCell::new(Vec::new()),
            invalidations: RefCell::new(Vec::new()),
            animation_invalidations: RefCell::new(Vec::new()),
        }
    }
}

struct ImageCatalogHost {
    state: Rc<ImageHostState>,
}

impl ImageCatalogHost {
    fn resolve_png_metadata(&self, request: &ImageResolveRequest) -> Option<ResolvedImageMetadata> {
        let bytes = match &request.source {
            ImageResolveSource::Data(data) => data.bytes(),
            ImageResolveSource::File(_) => return None,
        };
        let (width, height) = parse_png_ihdr_dimensions(bytes)?;
        let geometry = request.realization.resolve_geometry(
            request.size,
            neomacs_display_protocol::ImageNativeExtent::new(width, height),
            request.rotation,
        );
        let mut metadata = ResolvedImageMetadata::from_layout(
            geometry.layout(),
            request.realization,
            0x0011_2233,
            false,
            self.state.mask.get(),
        )
        .with_embedded(self.state.embedded.borrow().clone());
        metadata.reported = geometry.reported();
        Some(metadata)
    }
}

impl DisplayHost for ImageCatalogHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_image_sync(
        &self,
        request: ImageResolveRequest,
        _limit: ImageSizeLimit,
    ) -> ImageSyncResolution {
        self.state.sync_requests.borrow_mut().push(request.clone());
        match self.state.sync_mode.borrow().clone() {
            SyncMode::DecodePng => {
                if let Some(metadata) = self.resolve_png_metadata(&request) {
                    ImageSyncResolution::Ready(ReadyImage {
                        load: test_load(7),
                        metadata,
                    })
                } else {
                    let diag = ImageDiagnostic::NotAFormat {
                        format: ImageFormatName::Png,
                        subject: ImageDiagnosticSubject::Spec(
                            request.identity.subject().as_str().to_owned(),
                        ),
                    };
                    self.state
                        .pending_diagnostics
                        .borrow_mut()
                        .push(diag.message());
                    ImageSyncResolution::LoadFailed(
                        PendingImage::new(test_load(8), request.failed_extent.placement_extent())
                            .failed_with(diag, request.failed_extent, ImageEmbeddedMetadata::EMPTY),
                    )
                }
            }
            SyncMode::LoadFailed {
                diagnostic,
                failed_extent,
                embedded,
            } => {
                self.state.pending_diagnostics.borrow_mut().push(diagnostic);
                let diag = ImageDiagnostic::NotAFormat {
                    format: ImageFormatName::Png,
                    subject: ImageDiagnosticSubject::Spec("broken".to_owned()),
                };
                ImageSyncResolution::LoadFailed(
                    PendingImage::new(test_load(9), failed_extent.placement_extent()).failed_with(
                        diag,
                        failed_extent,
                        embedded,
                    ),
                )
            }
            SyncMode::TimedOut(id) => ImageSyncResolution::TimedOut {
                image_id: ImageId::new(id),
            },
            SyncMode::Unsupported => ImageSyncResolution::Unsupported,
        }
    }

    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(self)
    }
}

impl ImageCatalog for ImageCatalogHost {
    fn lookup(&self, request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        self.state
            .lookup_requests
            .borrow_mut()
            .push(request.clone());
        if let Some(metadata) = self.resolve_png_metadata(&request) {
            ImageLookup::Ready(ReadyImage {
                load: test_load(11),
                metadata,
            })
        } else {
            ImageLookup::Pending(PendingImage::new(
                test_load(12),
                ImageLayoutExtent::new(16, 16),
            ))
        }
    }

    fn invalidate(&self, target: ImageInvalidation) -> ImageInvalidationResult {
        self.state.invalidations.borrow_mut().push(target);
        ImageInvalidationResult::Changed
    }

    fn invalidate_animation(&self, target: ImageAnimationInvalidation) -> ImageInvalidationResult {
        self.state.animation_invalidations.borrow_mut().push(target);
        ImageInvalidationResult::Changed
    }

    fn cached_size_bytes(&self) -> i64 {
        self.state.cache_size_bytes.get()
    }

    fn take_pending_diagnostics(&self) -> Vec<String> {
        std::mem::take(&mut *self.state.pending_diagnostics.borrow_mut())
    }
}

/// Bind `create-image` (matching `lisp/image.el` for `(create-image DATA nil t ...)`)
/// and `test-png-bytes` in the test evaluator.
fn install_test_create_image(ev: &mut Context, png_bytes: &[u8]) {
    ev.obarray_mut().set_symbol_value(
        "test-png-bytes",
        Value::heap_string(LispString::from_unibyte(png_bytes.to_vec())),
    );
    ev.eval_str(
        "(fset 'create-image
               (lambda (file-or-data &optional type data-p &rest props)
                 (let ((resolved-type
                        (or type
                            (if (and data-p (stringp file-or-data)
                                     (>= (length file-or-data) 8)
                                     (= (aref file-or-data 0) #x89)
                                     (= (aref file-or-data 1) ?P)
                                     (= (aref file-or-data 2) ?N)
                                     (= (aref file-or-data 3) ?G))
                                'png))))
                   (append (list 'image :type resolved-type
                                 (if data-p :data :file) file-or-data
                                 :scale 'default)
                           props))))",
    )
    .expect("define create-image");
}

fn setup_world(png_bytes: &[u8], attach_host: bool) -> (Context, Rc<ImageHostState>) {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    install_test_create_image(&mut ev, png_bytes);
    let state = Rc::new(ImageHostState::default());
    if attach_host {
        neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
            .expect("green runtime starts");
        ev.set_display_host(Box::new(ImageCatalogHost {
            state: Rc::clone(&state),
        }));
    }
    (ev, state)
}

fn attach_display_image_to_current_buffer(ev: &mut Context) {
    let img = ev
        .eval_str("(create-image test-png-bytes nil t)")
        .expect("create-image");
    let buf_id = ev
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    ev.edit.buffers.get_mut(buf_id).expect("buffer").insert("x");
    neovm_edit::emacs_core::textprop::builtin_put_text_property(
        ev,
        vec![
            Value::fixnum(1),
            Value::fixnum(2),
            Value::symbol("display"),
            img,
        ],
    )
    .expect("put display property");
}

fn messages_buffer_text(ev: &Context) -> String {
    ev.edit
        .buffers
        .find_buffer_by_name("*Messages*")
        .and_then(|id| ev.edit.buffers.get(id))
        .map(|buf| buf.buffer_string())
        .unwrap_or_default()
}

fn eval(ev: &mut Context, form: &str) -> String {
    match ev.eval_str(form) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn on_worker(form: &str) -> String {
    format!(
        "(thread-join (make-thread (lambda () \
           (condition-case e {form} (error (list 'err (car (cdr e))))))))"
    )
}

/// Gate row (fresh World for main vs fresh World for worker):
/// `(image-size ...)`, `(image-size ... t)`, `(image-mask-p ...)`,
/// `(image-metadata ...)`, and `(neomacs-image-extent ...)` on
/// `(create-image <generated PNG bytes> nil t)` match main identically.
#[test]
fn a_worker_image_size_mask_metadata_and_extent_match_main_on_fresh_worlds() {
    let png = minimal_png_bytes(24, 16);
    let form = "(let ((img (create-image test-png-bytes nil t)))
                  (list (image-size img)
                        (image-size img t)
                        (image-mask-p img)
                        (image-metadata img)
                        (neomacs-image-extent img)))";

    let (on_main, main_requests) = {
        let (mut main_ev, main_state) = setup_world(&png, true);
        let result = eval(&mut main_ev, form);
        let reqs = main_state.sync_requests.borrow().clone();
        (result, reqs)
    };
    assert_eq!(
        on_main,
        "((3.0 . 1.0) (24 . 16) t (count 3 delay 0.1) (:width 24 :height 16 :pixel-width 24 :pixel-height 16 :background-transparent nil :mask-kind clipping))"
    );
    assert_eq!(main_requests.len(), 5);

    let (from_worker, worker_requests) = {
        let (mut worker_ev, worker_state) = setup_world(&png, true);
        let result = eval(&mut worker_ev, &on_worker(form));
        let reqs = worker_state.sync_requests.borrow().clone();
        (result, reqs)
    };
    assert_eq!(from_worker, on_main);
    assert_eq!(worker_requests.len(), 5);
    assert_eq!(worker_requests, main_requests);
}

/// Failed load (with diagnostic to `*Messages*` and partial metadata),
/// synchronous timeout, and unsupported host refusal all map identically on
/// worker and main.
#[test]
fn a_worker_image_load_failure_diagnostics_and_refusals_match_main() {
    let png = minimal_png_bytes(24, 16);

    // 1. LoadFailed with diagnostic + partial metadata
    let fail_form = "(let ((img (create-image test-png-bytes nil t)))
                       (list (image-size img t)
                             (image-mask-p img)
                             (image-metadata img)))";
    let configure_fail = |state: &ImageHostState| {
        *state.sync_mode.borrow_mut() = SyncMode::LoadFailed {
            diagnostic: "Not a PNG image: `broken'".to_owned(),
            failed_extent: FailedImageExtent::new(30, 30),
            embedded: ImageEmbeddedMetadata::pages(4),
        };
    };
    let (main_fail, main_messages) = {
        let (mut main_ev, main_state) = setup_world(&png, true);
        configure_fail(&main_state);
        let res = eval(&mut main_ev, fail_form);
        let msgs = messages_buffer_text(&main_ev);
        (res, msgs)
    };
    assert_eq!(main_fail, "((30 . 30) nil (count 4))");
    assert!(
        main_messages.contains("Not a PNG image:"),
        "expected diagnostic in *Messages*: {main_messages:?}"
    );

    let (worker_fail, worker_messages) = {
        let (mut worker_ev, worker_state) = setup_world(&png, true);
        configure_fail(&worker_state);
        let res = eval(&mut worker_ev, &on_worker(fail_form));
        let msgs = messages_buffer_text(&worker_ev);
        (res, msgs)
    };
    assert_eq!(worker_fail, main_fail);
    assert_eq!(worker_messages, main_messages);

    // 2. TimedOut refusal
    let err_form = "(condition-case e
                      (image-size (create-image test-png-bytes nil t))
                    (error (list 'err (car (cdr e)))))";
    let main_timeout = {
        let (mut main_ev, main_state) = setup_world(&png, true);
        *main_state.sync_mode.borrow_mut() = SyncMode::TimedOut(42);
        eval(&mut main_ev, err_form)
    };
    assert_eq!(
        main_timeout,
        "(err \"Timed out waiting for image decode (id 42)\")"
    );

    let worker_timeout = {
        let (mut worker_ev, worker_state) = setup_world(&png, true);
        *worker_state.sync_mode.borrow_mut() = SyncMode::TimedOut(42);
        eval(&mut worker_ev, &on_worker(err_form))
    };
    assert_eq!(worker_timeout, main_timeout);

    // 3. Unsupported refusal
    let main_unsupported = {
        let (mut main_ev, main_state) = setup_world(&png, true);
        *main_state.sync_mode.borrow_mut() = SyncMode::Unsupported;
        eval(&mut main_ev, err_form)
    };
    assert_eq!(main_unsupported, "(err \"Invalid image specification\")");

    let worker_unsupported = {
        let (mut worker_ev, worker_state) = setup_world(&png, true);
        *worker_state.sync_mode.borrow_mut() = SyncMode::Unsupported;
        eval(&mut worker_ev, &on_worker(err_form))
    };
    assert_eq!(worker_unsupported, main_unsupported);
}

/// `image-cache-size`, `image-flush` (both `FRAME=t` and selected frame), and
/// all `clear-image-cache` filter forms reach main's `ImageCatalog` identically
/// from a hosted worker.
#[test]
fn a_worker_image_cache_size_flush_and_clear_reach_host_like_main() {
    let png = minimal_png_bytes(16, 16);
    let form = "(let ((img (create-image test-png-bytes nil t)))
                  (list (image-cache-size)
                        (image-flush img t)
                        (image-flush img)
                        (clear-image-cache t)
                        (clear-image-cache \"icon.png\")
                        (clear-image-cache nil)
                        (clear-image-cache nil img)
                        (clear-image-cache 'unknown)))";

    let (on_main, main_inv, main_anim) = {
        let (mut main_ev, main_state) = setup_world(&png, true);
        let res = eval(&mut main_ev, form);
        let inv = main_state.invalidations.borrow().clone();
        let anim = main_state.animation_invalidations.borrow().clone();
        (res, inv, anim)
    };
    assert_eq!(on_main, "(12288 nil nil nil nil nil nil nil)");

    let (from_worker, worker_inv, worker_anim) = {
        let (mut worker_ev, worker_state) = setup_world(&png, true);
        let res = eval(&mut worker_ev, &on_worker(form));
        let inv = worker_state.invalidations.borrow().clone();
        let anim = worker_state.animation_invalidations.borrow().clone();
        (res, inv, anim)
    };
    assert_eq!(from_worker, on_main);
    assert_eq!(worker_inv, main_inv);
    assert_eq!(worker_anim, main_anim);
    assert_eq!(worker_inv.len(), 5);
    assert_eq!(worker_anim.len(), 5);
}

/// `image_element_extent` in `xdisp/mod.rs` (`window-text-pixel-size` on a
/// buffer holding a `(display <image>)` property) resolves through main's
/// `ImageCatalog::lookup` identically on a hosted worker and on main.
#[test]
fn a_worker_window_text_pixel_size_reads_image_element_extent_like_main() {
    let png = minimal_png_bytes(64, 36);
    let measure = "(window-text-pixel-size nil 1 2)";

    let (on_main, main_lookups) = {
        let (mut main_ev, main_state) = setup_world(&png, true);
        attach_display_image_to_current_buffer(&mut main_ev);
        let res = eval(&mut main_ev, measure);
        let lookups = main_state.lookup_requests.borrow().clone();
        (res, lookups)
    };
    assert_eq!(on_main, "(64 . 36)");
    assert!(!main_lookups.is_empty());

    let (from_worker, worker_lookups) = {
        let (mut worker_ev, worker_state) = setup_world(&png, true);
        attach_display_image_to_current_buffer(&mut worker_ev);
        let res = eval(&mut worker_ev, &on_worker(measure));
        let lookups = worker_state.lookup_requests.borrow().clone();
        (res, lookups)
    };
    assert_eq!(from_worker, on_main);
    assert!(!worker_lookups.is_empty());
}

/// An unhosted owner (no `DisplayHost`, no hosted Green session) keeps today's
/// exact behavior for every Class 4 entry point.
#[test]
fn an_unhosted_owner_keeps_existing_image_behavior() {
    let png = minimal_png_bytes(64, 36);
    let (mut ev, _state) = setup_world(&png, false);
    attach_display_image_to_current_buffer(&mut ev);
    let form = "(let ((img (create-image test-png-bytes nil t)))
                  (list
                    (condition-case e (image-size img) (error (car (cdr e))))
                    (condition-case e (image-mask-p img) (error (car (cdr e))))
                    (condition-case e (image-metadata img) (error (car (cdr e))))
                    (condition-case e (neomacs-image-extent img) (error (car (cdr e))))
                    (condition-case e (clear-image-cache t) (error (car (cdr e))))
                    (condition-case e (image-flush img) (error (car (cdr e))))
                    (image-flush img t)
                    (image-cache-size)
                    (window-text-pixel-size nil 1 2)))";
    let result = eval(&mut ev, form);
    assert_eq!(
        result,
        "(\"Window system frame should be used\" \"Window system frame should be used\" \
          \"Window system frame should be used\" \"Window system frame should be used\" \
          \"Window system frame should be used\" \"Window system frame should be used\" \
          nil 0 (8 . 16))"
    );
}

/// A quit delivered while a worker's image host hop is in flight propagates as
/// a Lisp `quit` flow (both in `image/mod.rs` builtins and in `xdisp/mod.rs`
/// `image_element_extent`).
#[test]
fn a_quit_during_a_workers_image_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };

    let png = minimal_png_bytes(64, 36);
    let (mut ev, _state) = setup_world(&png, true);
    attach_display_image_to_current_buffer(&mut ev);

    let wrap = |inner: &str| {
        format!(
            "(thread-join (make-thread (lambda () \
               (condition-case nil (list 'answered {inner}) (quit 'quit-delivered)))))"
        )
    };

    // 1. image-size hop
    let size_form = wrap("(image-size (create-image test-png-bytes nil t) t)");
    assert_eq!(eval(&mut ev, &size_form), "(answered (64 . 36))");
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, &size_form), "quit-delivered");
    assert_eq!(eval(&mut ev, &size_form), "(answered (64 . 36))");

    // 2. image-cache-size hop
    let cache_form = wrap("(image-cache-size)");
    assert_eq!(eval(&mut ev, &cache_form), "(answered 12288)");
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, &cache_form), "quit-delivered");
    assert_eq!(eval(&mut ev, &cache_form), "(answered 12288)");

    // 3. xdisp image_element_extent (`window-text-pixel-size`) hop
    let extent_form = wrap("(window-text-pixel-size nil 1 2)");
    assert_eq!(eval(&mut ev, &extent_form), "(answered (64 . 36))");
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, &extent_form), "quit-delivered");
    assert_eq!(eval(&mut ev, &extent_form), "(answered (64 . 36))");
}

/// Main's direct path executes directly on `DisplayHost` without going through
/// the Green host-service hop.
#[test]
fn main_direct_image_path_does_not_hop() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };

    let png = minimal_png_bytes(24, 16);
    let (mut ev, _state) = setup_world(&png, true);
    attach_display_image_to_current_buffer(&mut ev);

    // Arm a quit on the next host-service hop; main's direct calls must NOT consume it.
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(
        eval(
            &mut ev,
            "(image-size (create-image test-png-bytes nil t) t)"
        ),
        "(24 . 16)"
    );
    assert_eq!(eval(&mut ev, "(image-cache-size)"), "12288");
    assert_eq!(
        eval(&mut ev, "(window-text-pixel-size nil 1 2)"),
        "(24 . 24)"
    );

    // The armed interruption is still pending and bites the first worker hop.
    let worker_form = "(thread-join (make-thread (lambda () \
                         (condition-case nil (list 'answered (image-cache-size)) \
                           (quit 'quit-delivered)))))";
    assert_eq!(eval(&mut ev, worker_form), "quit-delivered");
}

/// S3b.1 class 4 r2: while worker 1 is suspended across the
/// `image_element_extent` host hop in `window-text-pixel-size`, worker 2
/// removes the buffer's `'display` text property (the sole external reference
/// to the image spec and its `:margin` cons) and forces an exact GC + cons
/// reuse. With `spec` rooted unconditionally across the hop, there is no crash
/// or stale read and worker 1 returns the exact margined pixel extent main
/// produces for that spec.
#[test]
fn a_worker_image_element_extent_keeps_spec_rooted_across_hop_gc() {
    use neovm_eval::emacs_core::subr::SubrSpec;
    use neovm_value::error::EvalResult;

    fn test_remove_display_and_gc(ctx: &mut Context) -> EvalResult {
        let buf_id = ctx
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        neovm_edit::emacs_core::textprop::builtin_remove_text_properties(
            ctx,
            &[
                Value::fixnum(1),
                Value::fixnum(2),
                Value::list(vec![Value::symbol("display"), Value::NIL]),
            ],
        )?;
        ctx.edit
            .buffers
            .set_buffer_local_property(buf_id, "buffer-invisibility-spec", Value::NIL)
            .expect("clear buffer-invisibility-spec");
        // Force an exact GC while worker 1 is suspended mid-`image_element_extent`,
        // then churn cons cells to overwrite any unrooted freed cons slots.
        ctx.gc_collect_exact();
        let mut acc = Value::NIL;
        for _ in 0..8192 {
            acc = Value::cons(Value::cons(Value::fixnum(999), Value::fixnum(999)), acc);
        }
        let _ = acc;
        ctx.gc_collect_exact();
        Ok(Value::T)
    }

    let png = minimal_png_bytes(64, 36);
    let attach_margined_spec = |ev: &mut Context| {
        // Build a freshly allocated spec with a heap `:margin` cons `(10 . 5)`
        // and store it ONLY in the buffer's `'display` text property (never in
        // any Lisp variable). Also bind a heap `buffer-invisibility-spec` cons
        // list so `MeasurePropEnv.invis_spec` is a live heap object across the
        // scan.
        let img = ev
            .eval_str("(create-image test-png-bytes nil t :margin (cons 10 5))")
            .expect("create-image with margin");
        let invis = ev
            .eval_str("(list (cons 'class4-invis t))")
            .expect("invisibility spec");
        let buf_id = ev
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        // Disable undo on `*scratch*` so `remove-text-properties` does not
        // retain the removed `'display` spec in `buffer-undo-list`.
        ev.edit
            .buffers
            .set_buffer_local_property(buf_id, "buffer-undo-list", Value::T)
            .expect("disable undo");
        ev.edit
            .buffers
            .set_buffer_local_property(buf_id, "buffer-invisibility-spec", invis)
            .expect("set buffer-invisibility-spec");
        ev.edit.buffers.get_mut(buf_id).expect("buffer").insert("x");
        neovm_edit::emacs_core::textprop::builtin_put_text_property(
            ev,
            vec![
                Value::fixnum(1),
                Value::fixnum(2),
                Value::symbol("display"),
                img,
            ],
        )
        .expect("put display property");
    };

    // Baseline on main: 64 + 2*10 = 84 width, 36 + 2*5 = 46 height.
    let expected = {
        let (mut main_ev, _state) = setup_world(&png, true);
        attach_margined_spec(&mut main_ev);
        let res = eval(&mut main_ev, "(window-text-pixel-size nil 1 2)");
        assert_eq!(res, "(84 . 46)");
        res
    };

    let (mut ev, state) = setup_world(&png, false);
    ev.register_subr(SubrSpec::fixed0(
        "test-remove-display-and-gc",
        test_remove_display_and_gc,
    ));
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    ev.set_display_host(Box::new(ImageCatalogHost {
        state: Rc::clone(&state),
    }));
    attach_margined_spec(&mut ev);
    neovm_eval::emacs_core::eval::image_host::arm_yield_on_next_image_lookup_hop_for_test();

    // Deterministic 2-worker schedule at the hop point:
    // 1. Main spawns w1 (runs `window-text-pixel-size`), then w2 (removes the
    //    `'display` property, clears `buffer-invisibility-spec`, and forces
    //    exact GC + cons churn), then joins both.
    // 2. w1 enters `image_element_extent`, builds `request` (containing
    //    `ImageSpecIdentity`), and yields inside `image_host_lookup_catalog`
    //    before sending the request to main.
    // 3. w2 runs while w1 is suspended right at the hop point (proving
    //    `test-w1-live-at-gc == t`), drops the sole external references to
    //    `spec` and `invis_spec`, runs exact GC, and churns cons cells.
    // 4. w1 resumes, completes the `green_host_image` lookup on main, and
    //    reads `image_spec_margins(&spec)` / `image_spec_ascent(&spec)`.
    let result = eval(
        &mut ev,
        "(progn
           (setq test-w1-live-at-gc nil)
           (setq test-w1 (make-thread (lambda () (window-text-pixel-size nil 1 2))))
           (setq test-w2 (make-thread (lambda ()
                                        (setq test-w1-live-at-gc (thread-live-p test-w1))
                                        (test-remove-display-and-gc))))
           (list (thread-join test-w1) (thread-join test-w2) test-w1-live-at-gc))",
    );
    assert_eq!(state.lookup_requests.borrow().len(), 1);
    assert_eq!(result, format!("({expected} t t)"));
}
