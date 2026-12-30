//! Phase 2 P1 Row 1 + Row 2(b) (`PARALLEL-IN-HOSTED-r6.md` §5 P1):
//!
//! 1. **Row 1:** Every S3b.1 host-routing class (Font, Frame, Frame creation
//!    `x-create-frame` + `finish_gui_frame_creation`, Image, Platform
//!    `x-get-resource`, Popup/Tooltip `x-show-tip`/`x-hide-tip`, Neo
//!    `neomacs-surface-create`/`destroy` + class-7 refusal on
//!    `neomacs-frame-shader`, Xwidget, plus Selection/Clipboard and R4
//!    redisplay) routed from a **parallel owner** (`neomacs-make-parallel-thread`)
//!    to Main's `DisplayHost` on
//!    Main's OS thread while Main is in `thread-join` AND while Main is in
//!    `MainNative` (`sleep-for`).
//! 2. **Row 2(b):** Forced exact `GC_STRESS` + cons/string/float slot-reuse
//!    churn on Main while a parallel owner crosses `routed_host_hop` across the
//!    display/font/frame/window_cmds/tooltip/xdisp/xwidget hop families and
//!    `ParkWait::{Host, Select, Mutex, Join}`.

use crate::emacs_core::display_host::{
    AvailableFontFamilyName, GuiResourceQuery, SystemFontName, SystemFontRole,
};
use crate::emacs_core::image_catalog::{
    ImageAnimationInvalidation, ImageCatalog, ImageEmbeddedMetadata, ImageId, ImageInvalidation,
    ImageInvalidationResult, ImageLoadAttempt, ImageLoadToken, ImageLookup, ImageMaskKind,
    ImageResolveRequest, ImageSizeLimit, ImageSyncResolution, ReadyImage, ResolvedImageMetadata,
};
use crate::window::{DisplayFrameManagerExt, FrameFullscreen, FrameVisibility};
use neomacs_display_protocol::SelectionOwner;
#[cfg(feature = "xwidgets")]
use neomacs_display_protocol::WebViewId;
use neomacs_display_protocol::tooltip::{TooltipGeneration, TooltipRequest};
#[cfg(feature = "xwidgets")]
use neovm_eval::emacs_core::eval::XwidgetScriptRequestId;
use neovm_eval::emacs_core::eval::{
    Context, DisplayHost, GuiFrameHostRequest, GuiFrameHostSize, ShaderSurfaceCreateRequest,
};
use neovm_eval::emacs_core::print::print_value;
use neovm_value::display_vocab::FrameId;
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;
use std::time::Duration;

struct Watchdog(Arc<AtomicBool>);
impl Watchdog {
    fn arm(row: &'static str) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        std::thread::spawn(move || {
            for _ in 0..300 {
                std::thread::sleep(Duration::from_millis(100));
                if flag.load(Ordering::Acquire) {
                    return;
                }
            }
            eprintln!("{row}: no progress in 30s (deadlock)");
            std::process::exit(3);
        });
        Self(done)
    }
}
impl Drop for Watchdog {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct MiniImageCatalog {
    width: u32,
    height: u32,
    cache_bytes: Cell<i64>,
    lookups: RefCell<usize>,
    invalidations: RefCell<usize>,
}

impl ImageCatalog for MiniImageCatalog {
    fn lookup(&self, request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        *self.lookups.borrow_mut() += 1;
        let geometry = request.realization.resolve_geometry(
            request.size,
            neomacs_display_protocol::ImageNativeExtent::new(self.width, self.height),
            request.rotation,
        );
        let metadata = ResolvedImageMetadata::from_layout(
            geometry.layout(),
            0x0011_2233,
            false,
            ImageMaskKind::None,
        )
        .with_embedded(ImageEmbeddedMetadata::default());
        ImageLookup::Ready(ReadyImage {
            load: ImageLoadToken::new(ImageId::new(1), ImageLoadAttempt::new(1).unwrap()),
            metadata,
        })
    }

    fn invalidate(&self, _invalidation: ImageInvalidation) -> ImageInvalidationResult {
        *self.invalidations.borrow_mut() += 1;
        self.cache_bytes.set(0);
        ImageInvalidationResult::Changed
    }

    fn invalidate_animation(
        &self,
        _invalidation: ImageAnimationInvalidation,
    ) -> ImageInvalidationResult {
        ImageInvalidationResult::Unchanged
    }

    fn cached_size_bytes(&self) -> i64 {
        self.cache_bytes.get()
    }

    fn take_pending_diagnostics(&self) -> Vec<String> {
        Vec::new()
    }
}

struct SuiteState {
    calls: RefCell<Vec<(&'static str, ThreadId)>>,
    positions: RefCell<Vec<(FrameId, neomacs_display_protocol::WindowPlacement)>>,
    visibility: RefCell<Vec<(FrameId, FrameVisibility)>>,
    fullscreen: RefCell<Vec<(FrameId, FrameFullscreen)>>,
    focus: RefCell<Vec<(FrameId, bool)>>,
    realized: RefCell<Vec<FrameId>>,
    finished: RefCell<Vec<FrameId>>,
    clipboard: RefCell<Option<String>>,
    tooltips_shown: RefCell<usize>,
    tooltips_hidden: RefCell<usize>,
    surfaces_created: RefCell<Vec<u32>>,
    surfaces_destroyed: RefCell<Vec<u32>>,
    next_surface_id: Cell<u32>,
    font_cache_clears: Cell<u32>,
    resource_queries: RefCell<Vec<String>>,
    #[cfg(feature = "xwidgets")]
    xwidget_ops: RefCell<Vec<&'static str>>,
    opening_pending: Cell<bool>,
    opening_claim_token: Cell<Option<u64>>,
    opening_adopted: RefCell<Vec<FrameId>>,
    next_opening_token: Cell<u64>,
    primary_size: Cell<Option<GuiFrameHostSize>>,
    connection: RefCell<Option<neomacs_display_protocol::GraphicalDisplayIdentity>>,
    initial_gui_defaults: RefCell<Option<crate::emacs_core::display_host::InitialGuiFrameDefaults>>,
    prepare_initial_calls: Cell<usize>,
    window_identities: RefCell<Vec<(String, String)>>,
    catalog: MiniImageCatalog,
    mono: SystemFontName,
}

impl SuiteState {
    fn new() -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            positions: RefCell::new(Vec::new()),
            visibility: RefCell::new(Vec::new()),
            fullscreen: RefCell::new(Vec::new()),
            focus: RefCell::new(Vec::new()),
            realized: RefCell::new(Vec::new()),
            finished: RefCell::new(Vec::new()),
            clipboard: RefCell::new(None),
            tooltips_shown: RefCell::new(0),
            tooltips_hidden: RefCell::new(0),
            surfaces_created: RefCell::new(Vec::new()),
            surfaces_destroyed: RefCell::new(Vec::new()),
            next_surface_id: Cell::new(1),
            font_cache_clears: Cell::new(0),
            resource_queries: RefCell::new(Vec::new()),
            #[cfg(feature = "xwidgets")]
            xwidget_ops: RefCell::new(Vec::new()),
            opening_pending: Cell::new(false),
            opening_claim_token: Cell::new(None),
            opening_adopted: RefCell::new(Vec::new()),
            next_opening_token: Cell::new(1),
            primary_size: Cell::new(Some(GuiFrameHostSize {
                width: 800,
                height: 600,
            })),
            connection: RefCell::new(None),
            initial_gui_defaults: RefCell::new(None),
            prepare_initial_calls: Cell::new(0),
            window_identities: RefCell::new(Vec::new()),
            catalog: MiniImageCatalog {
                width: 48,
                height: 24,
                cache_bytes: Cell::new(8192),
                lookups: RefCell::new(0),
                invalidations: RefCell::new(0),
            },
            mono: SystemFontName::new("Neo Mono".to_owned()).unwrap(),
        }
    }

    fn note(&self, name: &'static str) {
        self.calls
            .borrow_mut()
            .push((name, std::thread::current().id()));
    }
}

struct ParallelHostSuite(Rc<SuiteState>);

impl DisplayHost for ParallelHostSuite {
    fn opening_gui_frame_pending(&self) -> bool {
        self.0.note("opening_gui_frame_pending");
        self.0.opening_pending.get()
    }
    fn graphical_connection_identity(
        &self,
        display: Option<&str>,
    ) -> Result<Option<neomacs_display_protocol::GraphicalDisplayIdentity>, String> {
        self.0.note("graphical_connection_identity");
        let conn = self.0.connection.borrow();
        match (display, conn.as_ref()) {
            (Some(name), Some(identity)) if name != identity.terminal_name() => {
                Err(format!("no connection named {name}"))
            }
            (_, identity) => Ok(identity.cloned()),
        }
    }
    fn set_gui_window_identity(&mut self, name: &str, class: &str) {
        self.0.note("set_gui_window_identity");
        self.0
            .window_identities
            .borrow_mut()
            .push((name.to_owned(), class.to_owned()));
    }
    fn prepare_initial_gui_frame(
        &mut self,
    ) -> Result<Option<crate::emacs_core::display_host::InitialGuiFrameDefaults>, String> {
        self.0.note("prepare_initial_gui_frame");
        self.0
            .prepare_initial_calls
            .set(self.0.prepare_initial_calls.get() + 1);
        Ok(self.0.initial_gui_defaults.borrow().clone())
    }
    fn prepare_or_claim_initial_gui_frame(
        &mut self,
        claim_opening: bool,
        need_defaults_if_not_claimed: bool,
    ) -> Result<neovm_eval::emacs_core::eval::OpeningGuiFrameClaim, String> {
        self.0.note("prepare_or_claim_initial_gui_frame");
        if claim_opening
            && self.0.opening_pending.get()
            && self.0.opening_claim_token.get().is_none()
        {
            let defaults = self.prepare_initial_gui_frame()?;
            let primary_size = self.0.primary_size.get();
            let raw = self.0.next_opening_token.get();
            self.0.next_opening_token.set(raw + 1);
            self.0.opening_claim_token.set(Some(raw));
            self.0.opening_pending.set(false);
            return Ok(
                neovm_eval::emacs_core::eval::OpeningGuiFrameClaim::Claimed {
                    token: neovm_eval::emacs_core::eval::OpeningGuiFrameToken::new(raw),
                    defaults,
                    primary_size,
                },
            );
        }
        let defaults = if need_defaults_if_not_claimed {
            self.prepare_initial_gui_frame()?
        } else {
            None
        };
        let primary_size = self.0.primary_size.get();
        Ok(
            neovm_eval::emacs_core::eval::OpeningGuiFrameClaim::NotClaimed {
                defaults,
                primary_size,
            },
        )
    }
    fn release_opening_gui_frame_claim(
        &mut self,
        token: neovm_eval::emacs_core::eval::OpeningGuiFrameToken,
    ) {
        self.0.note("release_opening_gui_frame_claim");
        if self.0.opening_claim_token.get() == Some(token.raw()) {
            self.0.opening_claim_token.set(None);
            self.0.opening_pending.set(true);
        }
    }
    fn current_primary_window_size(&self) -> Option<GuiFrameHostSize> {
        self.0.note("current_primary_window_size");
        self.0.primary_size.get()
    }
    fn realize_gui_frame(&mut self, request: GuiFrameHostRequest) -> Result<(), String> {
        self.realize_gui_frame_with_claim(request, None)
    }
    fn realize_gui_frame_with_claim(
        &mut self,
        request: GuiFrameHostRequest,
        opening_claim: Option<neovm_eval::emacs_core::eval::OpeningGuiFrameToken>,
    ) -> Result<(), String> {
        self.0.note("realize_gui_frame");
        if let Some(token) = opening_claim
            && self.0.opening_claim_token.get() == Some(token.raw())
        {
            self.0.opening_claim_token.set(None);
            self.0.opening_adopted.borrow_mut().push(request.frame_id);
        }
        self.0.realized.borrow_mut().push(request.frame_id);
        Ok(())
    }
    fn finish_gui_frame_creation(&mut self, request: GuiFrameHostRequest) -> Result<(), String> {
        self.0.note("finish_gui_frame_creation");
        self.0.opening_pending.set(false);
        self.0.finished.borrow_mut().push(request.frame_id);
        Ok(())
    }
    fn finish_gui_frame_creation_with_claim(
        &mut self,
        request: GuiFrameHostRequest,
        opening_claim: Option<neovm_eval::emacs_core::eval::OpeningGuiFrameToken>,
    ) -> Result<(), String> {
        if opening_claim.is_some()
            && self.0.opening_adopted.borrow().as_slice() != [request.frame_id]
        {
            return Ok(());
        }
        self.finish_gui_frame_creation(request)
    }
    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        self.0.note("resize_gui_frame");
        Ok(())
    }
    fn set_gui_frame_position(
        &mut self,
        frame_id: FrameId,
        placement: neomacs_display_protocol::WindowPlacement,
    ) -> Result<(), String> {
        self.0.note("set_gui_frame_position");
        self.0.positions.borrow_mut().push((frame_id, placement));
        Ok(())
    }
    fn set_gui_frame_visibility(
        &mut self,
        frame_id: FrameId,
        visibility: FrameVisibility,
    ) -> Result<(), String> {
        self.0.note("set_gui_frame_visibility");
        self.0.visibility.borrow_mut().push((frame_id, visibility));
        Ok(())
    }
    fn set_gui_frame_fullscreen(
        &mut self,
        frame_id: FrameId,
        fullscreen: FrameFullscreen,
        _style: neomacs_display_protocol::NsFullscreenStyle,
    ) -> Result<(), String> {
        self.0.note("set_gui_frame_fullscreen");
        self.0.fullscreen.borrow_mut().push((frame_id, fullscreen));
        Ok(())
    }
    fn focus_gui_frame(
        &mut self,
        target: neovm_eval::emacs_core::eval::GuiFrameFocusTarget,
        activation: neovm_eval::emacs_core::eval::GuiFrameFocusActivation,
    ) -> Result<(), String> {
        self.0.note("focus_gui_frame");
        self.0.focus.borrow_mut().push((
            target.frame_id(),
            !matches!(
                activation,
                neovm_eval::emacs_core::eval::GuiFrameFocusActivation::Activate
            ),
        ));
        Ok(())
    }
    fn set_clipboard_text(&mut self, text: Option<&str>) -> Result<(), String> {
        self.0.note("set_clipboard_text");
        *self.0.clipboard.borrow_mut() = text.map(str::to_owned);
        Ok(())
    }
    fn clipboard_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
        self.0.note("clipboard_text");
        Ok(self
            .0
            .clipboard
            .borrow()
            .clone()
            .map(neomacs_display_protocol::SelectionValue::Decoded))
    }
    fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        self.0.note("set_primary_selection_text");
        Ok(())
    }
    fn primary_selection_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
        self.0.note("primary_selection_text");
        Ok(None)
    }
    fn primary_selection_owner(&mut self) -> Result<SelectionOwner, String> {
        self.0.note("primary_selection_owner");
        Ok(SelectionOwner::None)
    }
    fn system_font(&self, role: SystemFontRole) -> Option<&SystemFontName> {
        self.0.note("system_font");
        matches!(role, SystemFontRole::Monospace).then_some(&self.0.mono)
    }
    fn list_font_families(
        &mut self,
        _frame_id: FrameId,
        _drivers: &[neovm_value::font_driver::FontDriverKind],
    ) -> Result<Vec<AvailableFontFamilyName>, String> {
        self.0.note("list_font_families");
        Ok(["Neo Mono", "Neo Sans"]
            .into_iter()
            .filter_map(|name| {
                AvailableFontFamilyName::new(LispString::new(name.to_owned(), false))
            })
            .collect())
    }
    fn clear_font_cache(&mut self) {
        self.0.note("clear_font_cache");
        self.0
            .font_cache_clears
            .set(self.0.font_cache_clears.get() + 1);
    }
    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        self.0.note("image_catalog");
        Some(&self.0.catalog)
    }
    fn resolve_image_sync(
        &self,
        request: &ImageResolveRequest,
        limit: ImageSizeLimit,
        _timeout: std::time::Duration,
    ) -> ImageSyncResolution {
        self.0.note("resolve_image_sync");
        match self.0.catalog.lookup(request.clone(), limit) {
            ImageLookup::Ready(ready) => ImageSyncResolution::Ready(ready),
            _ => ImageSyncResolution::Unsupported,
        }
    }
    fn gui_resource(&self, query: &GuiResourceQuery) -> Option<String> {
        self.0.note("gui_resource");
        self.0
            .resource_queries
            .borrow_mut()
            .push(query.name.clone());
        (query.name == "emacs.geometry").then(|| "90x30".to_owned())
    }
    fn show_tooltip(&mut self, _frame: FrameId, _request: TooltipRequest) -> Result<(), String> {
        self.0.note("show_tooltip");
        *self.0.tooltips_shown.borrow_mut() += 1;
        Ok(())
    }
    fn hide_tooltip(&mut self) -> Result<bool, String> {
        self.0.note("hide_tooltip");
        *self.0.tooltips_hidden.borrow_mut() += 1;
        Ok(true)
    }
    fn tooltip_generation(&self) -> Option<TooltipGeneration> {
        Some(TooltipGeneration::from_raw(7))
    }
    fn create_shader_surface(&self, _request: ShaderSurfaceCreateRequest) -> Result<u32, String> {
        self.0.note("create_shader_surface");
        let id = self.0.next_surface_id.get();
        self.0.next_surface_id.set(id + 1);
        self.0.surfaces_created.borrow_mut().push(id);
        Ok(id)
    }
    fn destroy_shader_surface(&self, id: u32) -> Result<(), String> {
        self.0.note("destroy_shader_surface");
        self.0.surfaces_destroyed.borrow_mut().push(id);
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn create_webkit_xwidget(&self, _id: WebViewId, _w: u32, _h: u32) -> Result<(), String> {
        self.0.note("create_webkit_xwidget");
        self.0.xwidget_ops.borrow_mut().push("create");
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn resize_webkit_xwidget(&self, _id: WebViewId, _w: u32, _h: u32) -> Result<(), String> {
        self.0.note("resize_webkit_xwidget");
        self.0.xwidget_ops.borrow_mut().push("resize");
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn load_webkit_xwidget_uri(&self, _id: WebViewId, _uri: LispString) -> Result<(), String> {
        self.0.note("load_webkit_xwidget_uri");
        self.0.xwidget_ops.borrow_mut().push("load_uri");
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn execute_webkit_xwidget_script(
        &self,
        _id: WebViewId,
        _request: XwidgetScriptRequestId,
        _script: LispString,
    ) -> Result<(), String> {
        self.0.note("execute_webkit_xwidget_script");
        self.0.xwidget_ops.borrow_mut().push("execute_script");
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn destroy_webkit_xwidget(&self, _id: WebViewId) -> Result<(), String> {
        self.0.note("destroy_webkit_xwidget");
        self.0.xwidget_ops.borrow_mut().push("destroy");
        Ok(())
    }
}

fn minimal_png_bytes(width: u32, height: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc: u32 = 0xffff_ffff;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(&out[start..]).to_be_bytes());
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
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

fn hosted_parallel_suite() -> (Context, Rc<SuiteState>, FrameId) {
    let mut ev = crate::test_utils::new_context();
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    #[cfg(feature = "xwidgets")]
    ev.provide_value(Value::symbol("xwidget"), None)
        .expect("provide xwidget");
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    let state = Rc::new(SuiteState::new());
    ev.set_display_host(Box::new(ParallelHostSuite(Rc::clone(&state))));
    let png = minimal_png_bytes(48, 24);
    ev.set_variable(
        "p1-test-png",
        Value::heap_string(LispString::from_unibyte(png)),
    );
    ev.eval_str(
        "(fset 'create-image (lambda (file-or-data &optional type data-p &rest props)
           (nconc (list 'image :type (or type 'png) (if data-p :data :file) file-or-data) props)))",
    )
    .expect("define create-image");
    (ev, state, root)
}

fn run_on_parallel_owner(ev: &mut Context, body: &str, main_native_sleep: bool) -> String {
    let form = if main_native_sleep {
        format!(
            "(let* ((th (neomacs-make-parallel-thread
                          (lambda ()
                            (condition-case e
                                (list 'ok {body})
                              (error (list 'err (car (cdr e))))))
                          \"p1-par-host\"))
                    (is-par (neomacs-thread-parallel-p th)))
               (sleep-for 0.12)
               (list is-par (thread-join th)))"
        )
    } else {
        format!(
            "(let* ((th (neomacs-make-parallel-thread
                          (lambda ()
                            (condition-case e
                                (list 'ok {body})
                              (error (list 'err (car (cdr e))))))
                          \"p1-par-host\"))
                    (is-par (neomacs-thread-parallel-p th)))
               (list is-par (thread-join th)))"
        )
    };
    match ev.eval_str(&form) {
        Ok(v) => print_value(&v),
        Err(err) => format!("EVAL-ERR {err:?}"),
    }
}

/// P1 Row 1: All 8 S3b.1 host-routing classes + selection/clipboard +
/// `x-create-frame` (`finish_gui_frame_creation`) + R4 redisplay routed from a
/// REAL parallel owner (`neomacs-thread-parallel-p => t`) onto Main's OS thread
/// while Main is in `thread-join` AND while Main is in `MainNative` (`sleep-for`).
#[test]
fn p1_row1_all_s3b1_classes_routed_from_parallel_owner_in_join_and_main_native() {
    let _watchdog = Watchdog::arm("p1_row1_all_s3b1_classes");
    let main_tid = std::thread::current().id();

    for main_native in [false, true] {
        let (mut ev, state, root) = hosted_parallel_suite();
        // Attach a display image to `*scratch*` for `window-text-pixel-size` (xdisp).
        ev.edit.buffers.current_buffer_mut().unwrap().insert("x");
        ev.eval_str("(put-text-property 1 2 'display (create-image p1-test-png 'png t))")
            .expect("attach image display prop");

        // Classes 1 (Font), 2 (Frame), 4 (Image + xdisp), 5 (Platform), 6 (Popup/Tooltip),
        // 7 (Neo surface + class-7 refusal), Selection/Clipboard, and R4 Redisplay.
        let body = r#"(let* ((fams (font-family-list))
                             (_clear-f (clear-font-cache))
                             (_pos (set-frame-position nil 120 80))
                             (_inv (make-frame-invisible nil t))
                             (_vis (make-frame-visible))
                             (_fs (modify-frame-parameters nil '((fullscreen . maximized))))
                             (_foc (x-focus-frame nil t))
                             (img-sz (image-size (create-image p1-test-png 'png t) t))
                             (cache-sz (image-cache-size))
                             (pix-sz (window-text-pixel-size nil 1 2))
                             (res (x-get-resource "geometry" "Geometry"))
                             (_tip (x-show-tip "hello from parallel" nil nil 5 10 20))
                             (hid (x-hide-tip))
                             (surf (neomacs-surface-create :width 64 :height 64 :shader "fn fs_main() {}"))
                             (_sdest (neomacs-surface-destroy surf))
                             (shader-refusal (condition-case e
                                                 (neomacs-frame-shader "worker")
                                               (error (car (cdr e)))))
                             (_clip-set (neomacs-clipboard-set "par-clip"))
                             (clip-get (neomacs-clipboard-get))
                             (xframe (x-create-frame '((name . "ParFrame") (width . 40) (height . 12))))
                             (_redisp (redisplay)))
                        (list (length fams)
                              img-sz
                              cache-sz
                              pix-sz
                              res
                              hid
                              shader-refusal
                              clip-get
                              (framep xframe)))"#;

        let main_pix_sz = print_value(
            &ev.eval_str("(window-text-pixel-size nil 1 2)")
                .expect("main window-text-pixel-size"),
        );

        let out = run_on_parallel_owner(&mut ev, body, main_native);
        assert_eq!(
            out,
            format!(
                "(t (ok (2 (48 . 24) 8192 {main_pix_sz} \"90x30\" t \"neomacs-frame-shader: no GUI display host in this session\" \"par-clip\" neo)))"
            ),
            "main_native={main_native}: all S3b.1 classes must route cleanly from parallel owner"
        );

        // Verify xwidget class 8 when compiled with `xwidgets`.
        #[cfg(feature = "xwidgets")]
        {
            let xw_out = run_on_parallel_owner(
                &mut ev,
                r#"(let ((xw (make-xwidget 'webkit "p1-xw" 120 80 nil (current-buffer))))
                     (xwidget-resize xw 200 100)
                     (xwidget-webkit-goto-uri xw "https://example.test/")
                     (xwidget-webkit-execute-script xw "1+1")
                     (kill-xwidget xw)
                     'xw-ok)"#,
                main_native,
            );
            assert_eq!(xw_out, "(t (ok xw-ok))");
            assert_eq!(
                *state.xwidget_ops.borrow(),
                vec!["create", "resize", "load_uri", "execute_script", "destroy"]
            );
        }

        // Verify every recorded DisplayHost call executed strictly on Main's OS thread.
        assert_eq!(
            *state.positions.borrow(),
            vec![(root, neomacs_display_protocol::WindowPlacement::at(120, 80))]
        );
        assert_eq!(state.font_cache_clears.get(), 1);
        assert_eq!(*state.tooltips_shown.borrow(), 1);
        assert_eq!(*state.tooltips_hidden.borrow(), 1);
        assert_eq!(state.surfaces_created.borrow().len(), 1);
        assert_eq!(state.surfaces_destroyed.borrow().len(), 1);
        assert_eq!(state.realized.borrow().len(), 1);
        assert_eq!(state.clipboard.borrow().as_deref(), Some("par-clip"));
        for (name, tid) in state.calls.borrow().iter() {
            assert_eq!(
                *tid, main_tid,
                "main_native={main_native}: DisplayHost::{name} ran off Main OS thread!"
            );
        }

        // Also verify `frame-after-make-frame` routes `finish_gui_frame_creation`
        // (M3) to Main's DisplayHost on Main's OS thread, AND verify S3b.3 class
        // 3b: an opening first-frame `x-create-frame` on a parallel owner
        // validates invalid `alpha` before querying `prepare_initial_gui_frame`,
        // then succeeds and adopts exact `InitialGuiFrameDefaults` (including
        // the shared `Arc<GraphicalConnection>`) strictly on Main's OS thread.
        let fmf_out = run_on_parallel_owner(
            &mut ev,
            "(frame-after-make-frame (selected-frame) t)",
            main_native,
        );
        assert_eq!(fmf_out, "(t (ok t))");
        assert_eq!(
            state.finished.borrow().len(),
            1,
            "main_native={main_native}: frame-after-make-frame from parallel owner must route finish_gui_frame_creation"
        );
        let par_identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::Wayland,
            "wayland-par-open",
        )
        .expect("valid display name");
        *state.initial_gui_defaults.borrow_mut() =
            Some(crate::emacs_core::display_host::InitialGuiFrameDefaults {
                display: par_identity.clone(),
                font: parallel_sample_frame_font(),
                size: GuiFrameHostSize {
                    width: 912,
                    height: 540,
                },
            });
        state.primary_size.set(None);
        state.opening_pending.set(true);
        let bad_alpha_out = run_on_parallel_owner(
            &mut ev,
            "(x-create-frame '((alpha . \"bad\") (visibility . t)))",
            main_native,
        );
        assert_eq!(
            bad_alpha_out, "(t (err numberp))",
            "main_native={main_native}: invalid alpha must fail with wrong-type-argument before host query"
        );
        assert_eq!(
            state.prepare_initial_calls.get(),
            0,
            "main_native={main_native}: invalid alpha must not call prepare_initial_gui_frame"
        );
        let open_out = run_on_parallel_owner(
            &mut ev,
            "(progn (setq par-opening (x-create-frame '((name . \"OpeningPar\") (visibility . t)))) \
               (list (framep par-opening) (frame-char-height par-opening)))",
            main_native,
        );
        assert_eq!(
            open_out, "(t (ok (neo 22)))",
            "main_native={main_native}: parallel owner must create the opening first GUI frame via PrepareInitialGuiFrame"
        );
        assert_eq!(state.prepare_initial_calls.get(), 1);
        assert_eq!(state.finished.borrow().len(), 2);
        let par_fid = FrameId(
            ev.eval_symbol("par-opening")
                .expect("par-opening")
                .as_frame_id()
                .expect("frame id"),
        );
        let par_frame = ev.frame_manager().get(par_fid).expect("par-opening exists");
        assert_eq!(
            (par_frame.width, par_frame.height),
            (912, 540),
            "main_native={main_native}: par_fid={par_fid:?} root={root:?} name={:?} char={}x{} params={:?}",
            par_frame.name,
            par_frame.char_width,
            par_frame.char_height,
            par_frame.effective_window_system(),
        );
        let crate::window::FrameDisplayIdentity::Graphical(frame_identity) =
            par_frame.display_identity().clone()
        else {
            panic!("par-opening must carry GraphicalDisplayIdentity");
        };
        assert!(frame_identity.observe_opened_font_metrics(10, 4));
        assert_eq!(
            par_identity.smallest_opened_font_height(),
            14,
            "main_native={main_native}: parallel owner's opening frame must share exact Arc<GraphicalConnection>"
        );
        for (name, tid) in state.calls.borrow().iter() {
            assert_eq!(
                *tid, main_tid,
                "main_native={main_native}: DisplayHost::{name} ran off Main OS thread!"
            );
        }
    }
}

fn parallel_sample_frame_font() -> neovm_eval::emacs_core::eval::ResolvedFrameFont {
    use neovm_value::display_vocab::{FontSlant, FontWeight, FontWidth};
    neovm_eval::emacs_core::eval::ResolvedFrameFont {
        font: neovm_eval::emacs_core::eval::test_resolved_opened_font(
            "Initial Mono",
            None,
            None,
            FontWeight::NORMAL,
            FontSlant::Normal,
            FontWidth::Normal,
            Some("InitialMono"),
            neovm_eval::emacs_core::eval::FontPxProbeResult {
                pixel_size: 18,
                height: 22,
                ascent: 17,
                descent: 5,
                max_width: 11,
                space_width: 10,
                average_width: 10,
            },
            None,
        ),
        height_tenths: 140,
    }
}

/// S3b.3 3a + 3b parallel twin: a REAL parallel owner (`neomacs-thread-parallel-p => t`)
/// opens a fresh daemon's first graphical connection (`x-open-connection`), persists
/// the `WindowSystem` terminal state back to Main across `SerialTurn` give-back
/// (`CARRIERS[Terminal]`), respects caller dynamic `x-resource-name`/`text-quoting-style`,
/// and in a second fresh daemon opens BOTH the connection and the opening GUI frame in
/// one `(x-create-frame ...)` call under forced exact GC churn.
#[test]
fn p1_s3b3_3a_and_3b_parallel_owner_opens_daemon_connection_and_first_gui_frame() {
    let _watchdog = Watchdog::arm("p1_s3b3_3a_and_3b_parallel_owner");
    let main_tid = std::thread::current().id();

    for main_native in [false, true] {
        // Part A: parallel owner opens a fresh daemon's first graphical connection (3a).
        {
            let mut ev = crate::test_utils::new_context();
            neovm_core::emacs_core::terminal::pure::reset_terminal_thread_locals();
            let buf = ev.edit.buffers.create_buffer("*scratch*");
            ev.edit.buffers.set_current(buf);
            let _tty = ev.frame_manager_mut().create_frame("F1", 80, 24, buf);
            ev.configure_daemon(None, None);
            neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
                .expect("green runtime starts");
            let state = Rc::new(SuiteState::new());
            let daemon_identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
                neomacs_display_protocol::GraphicalBackend::Wayland,
                "wayland-par-daemon",
            )
            .expect("valid display name");
            *state.connection.borrow_mut() = Some(daemon_identity.clone());
            ev.set_display_host(Box::new(ParallelHostSuite(Rc::clone(&state))));

            // Foreign display refusal under curve and straight quoting styles leaves
            // initial terminal untouched.
            let foreign_out = run_on_parallel_owner(
                &mut ev,
                "(list (let ((text-quoting-style 'curve)) \
                         (condition-case e (x-open-connection \":9999\") (error (car (cdr e))))) \
                       (let ((text-quoting-style 'straight)) \
                         (condition-case e (x-open-connection \":9999\") (error (car (cdr e))))))",
                main_native,
            );
            assert_eq!(
                foreign_out,
                "(t (ok (\"Display :9999 can’t be opened\" \"Display :9999 can't be opened\")))"
            );
            assert_eq!(
                print_value(&ev.eval_str("(terminal-live-p nil)").expect("live")),
                "t",
                "initial terminal must remain non-graphical after foreign display refusal"
            );

            // Parallel owner opens the daemon's first graphical connection with its
            // own dynamic `x-resource-name`/`x-resource-class` while Main holds its own.
            let open_out = run_on_parallel_owner(
                &mut ev,
                "(let ((x-resource-name \"par-app\") (x-resource-class \"ParClass\")) \
                   (list (x-open-connection \"wayland-par-daemon\") baud-rate))",
                main_native,
            );
            assert_eq!(
                open_out, "(t (ok (nil 19200)))",
                "main_native={main_native}: parallel owner must open daemon's first graphical connection"
            );
            assert_eq!(
                print_value(
                    &ev.eval_str("(list (terminal-name) (terminal-live-p nil) baud-rate)")
                        .expect("terminal state back on Main")
                ),
                "(\"wayland-par-daemon\" neo 19200)",
                "main_native={main_native}: WindowSystem terminal state must survive SerialTurn give-back to Main"
            );
            assert_eq!(
                state.window_identities.borrow().as_slice(),
                &[("par-app".to_owned(), "ParClass".to_owned())]
            );
            for (name, tid) in state.calls.borrow().iter() {
                assert_eq!(
                    *tid, main_tid,
                    "main_native={main_native}: 3a DisplayHost::{name} ran off Main OS thread!"
                );
            }
        }

        // Part B: fresh daemon, single parallel `(x-create-frame ...)` opens
        // BOTH the daemon's first graphical connection (3a) AND its opening
        // first GUI frame (3b) under forced exact GC churn on Main.
        let mut ev2 = crate::test_utils::new_context();
        neovm_core::emacs_core::terminal::pure::reset_terminal_thread_locals();
        let buf2 = ev2.edit.buffers.create_buffer("*scratch*");
        ev2.edit.buffers.set_current(buf2);
        let _tty2 = ev2.frame_manager_mut().create_frame("F1", 80, 24, buf2);
        ev2.configure_daemon(None, None);
        neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev2)
            .expect("green runtime starts");
        let state2 = Rc::new(SuiteState::new());
        let combo_identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::Wayland,
            "wayland-par-combo",
        )
        .expect("valid display name");
        *state2.connection.borrow_mut() = Some(combo_identity.clone());
        *state2.initial_gui_defaults.borrow_mut() =
            Some(crate::emacs_core::display_host::InitialGuiFrameDefaults {
                display: combo_identity.clone(),
                font: parallel_sample_frame_font(),
                size: GuiFrameHostSize {
                    width: 912,
                    height: 540,
                },
            });
        state2.primary_size.set(None);
        state2.opening_pending.set(true);
        ev2.set_display_host(Box::new(ParallelHostSuite(Rc::clone(&state2))));

        let combo_form = r#"(let* ((w (neomacs-make-parallel-thread
                                        (lambda ()
                                          (setq par-combo
                                                (x-create-frame
                                                  (list (cons 'name (copy-sequence "ParDaemonFirst"))
                                                        '(visibility . t))))
                                          (list (framep par-combo)
                                                (frame-parameter par-combo 'name)
                                                (frame-char-height par-combo)
                                                baud-rate))
                                        "p1-s3b3-combo"))
                                   (is-par (neomacs-thread-parallel-p w)))
                              (let ((round 0) (junk nil))
                                (while (and (< round 16) (thread-live-p w))
                                  (sleep-for 0.004)
                                  (garbage-collect)
                                  (setq junk (cons (cons round (copy-sequence "gc-churn")) junk))
                                  (setq round (1+ round))))
                              (list is-par (thread-join w)))"#;
        let combo_out = print_value(&ev2.eval_str(combo_form).expect("combo 3a+3b"));
        assert_eq!(
            combo_out, "(t (neo \"ParDaemonFirst\" 22 19200))",
            "main_native={main_native}: parallel 3a+3b combo must succeed under GC churn"
        );
        assert_eq!(
            print_value(
                &ev2.eval_str("(list (terminal-name) (terminal-live-p nil))")
                    .unwrap()
            ),
            "(\"wayland-par-combo\" neo)"
        );
        assert_eq!(state2.prepare_initial_calls.get(), 1);
        assert_eq!(state2.realized.borrow().len(), 1);
        assert_eq!(state2.finished.borrow().len(), 1);
        let combo_fid = FrameId(
            ev2.eval_symbol("par-combo")
                .expect("par-combo")
                .as_frame_id()
                .expect("frame id"),
        );
        let combo_frame = ev2
            .frame_manager()
            .get(combo_fid)
            .expect("par-combo exists");
        assert_eq!((combo_frame.width, combo_frame.height), (912, 540));
        let crate::window::FrameDisplayIdentity::Graphical(combo_frame_id) =
            combo_frame.display_identity().clone()
        else {
            panic!("par-combo must carry GraphicalDisplayIdentity");
        };
        assert!(combo_frame_id.observe_opened_font_metrics(7, 4));
        assert_eq!(combo_identity.smallest_opened_font_height(), 11);
        for (name, tid) in state2.calls.borrow().iter() {
            assert_eq!(
                *tid, main_tid,
                "main_native={main_native}: 3a+3b DisplayHost::{name} ran off Main OS thread!"
            );
        }
    }
}

/// S3b.3 3b parallel opening-frame race: a REAL parallel owner
/// (`neomacs-thread-parallel-p => t`) and Main concurrently race `x-create-frame`
/// on a fresh display-connected daemon. The host's single-arbiter claim must
/// award the opening frame to exactly ONE creator, leave `selected-frame` on
/// that winner, realize both frames, and publish `window_identities` once.
#[test]
fn p1_s3b3_main_and_parallel_owner_racing_for_opening_frame_adopt_exactly_once() {
    let _watchdog = Watchdog::arm("p1_s3b3_opening_race_parallel");
    let main_tid = std::thread::current().id();

    for delay_main in [false, true] {
        let mut ev = crate::test_utils::new_context();
        neovm_core::emacs_core::terminal::pure::reset_terminal_thread_locals();
        let buf = ev.edit.buffers.create_buffer("*scratch*");
        ev.edit.buffers.set_current(buf);
        let _tty = ev.frame_manager_mut().create_frame("F1", 80, 24, buf);
        ev.configure_daemon(None, None);
        neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
            .expect("green runtime starts");
        let state = Rc::new(SuiteState::new());
        let race_identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::Wayland,
            "wayland-par-race",
        )
        .expect("valid display name");
        *state.connection.borrow_mut() = Some(race_identity.clone());
        *state.initial_gui_defaults.borrow_mut() =
            Some(crate::emacs_core::display_host::InitialGuiFrameDefaults {
                display: race_identity,
                font: parallel_sample_frame_font(),
                size: GuiFrameHostSize {
                    width: 912,
                    height: 540,
                },
            });
        state.primary_size.set(None);
        state.opening_pending.set(true);
        ev.set_display_host(Box::new(ParallelHostSuite(Rc::clone(&state))));

        let main_wait = if delay_main { "(sleep-for 0.005)" } else { "" };
        let race_form = format!(
            "(let* ((w (neomacs-make-parallel-thread \
                         (lambda () \
                           (let ((x-resource-name \"par-racer\") (x-resource-class \"ParRacer\")) \
                             (setq par-racer-frame \
                                   (x-create-frame '((name . \"ParRacer\") (visibility . t)))) \
                             (framep par-racer-frame))) \
                         \"p1-s3b3-opening-racer\")) \
                    (is-par (neomacs-thread-parallel-p w))) \
               {main_wait} \
               (let ((x-resource-name \"main-racer\") (x-resource-class \"MainRacer\")) \
                 (setq main-racer-frame \
                       (x-create-frame '((name . \"MainRacer\") (visibility . t))))) \
               (list is-par (thread-join w) (framep main-racer-frame)))"
        );
        let out = print_value(&ev.eval_str(&race_form).expect("parallel opening race"));
        assert_eq!(out, "(t neo neo)", "delay_main={delay_main}");

        assert_eq!(
            state.realized.borrow().len(),
            2,
            "delay_main={delay_main}: both creators must realize their frames"
        );
        assert_eq!(
            state.opening_adopted.borrow().len(),
            1,
            "delay_main={delay_main}: exactly ONE creator may adopt the opening primary window"
        );
        assert_eq!(
            state.finished.borrow().len(),
            1,
            "delay_main={delay_main}: exactly ONE creator may finish the opening frame"
        );
        let opening_fid = state.finished.borrow()[0];
        assert_eq!(state.opening_adopted.borrow()[0], opening_fid);
        assert_eq!(
            ev.frame_manager()
                .selected_frame()
                .expect("selected frame")
                .id,
            opening_fid,
            "delay_main={delay_main}: selected-frame must remain on the single opening-frame winner"
        );
        let identities = state.window_identities.borrow();
        assert_eq!(
            identities.len(),
            1,
            "delay_main={delay_main}: window_identities must be published exactly once, got {:?}",
            *identities
        );
        assert!(
            identities[0] == ("par-racer".to_owned(), "ParRacer".to_owned())
                || identities[0] == ("main-racer".to_owned(), "MainRacer".to_owned()),
            "unexpected identity: {:?}",
            identities[0]
        );
        for (name, tid) in state.calls.borrow().iter() {
            assert_eq!(
                *tid, main_tid,
                "delay_main={delay_main}: DisplayHost::{name} ran off Main OS thread!"
            );
        }
    }
}

/// P1 Row 2(b): Forced exact `GC_STRESS` + cons/string/float slot-reuse churn on
/// Main while a parallel owner crosses `routed_host_hop` across display, font,
/// frame/window_cmds, tooltip, xdisp, and xwidget hop sites plus
/// `ParkWait::{Host, Select, Mutex, Join}`.
#[test]
fn p1_row2b_routed_host_hop_sites_and_park_waits_survive_forced_exact_gc_and_slot_reuse() {
    let _watchdog = Watchdog::arm("p1_row2b_routed_host_hop_gc_stress");
    let (mut ev, _state, _root) = hosted_parallel_suite();
    ev.edit.buffers.current_buffer_mut().unwrap().insert("x");
    ev.eval_str("(put-text-property 1 2 'display (create-image p1-test-png 'png t))")
        .expect("attach image display prop");

    let out = ev
        .eval_str(
            r#"(progn
                 (setq p1-gc-m (make-mutex "p1-gc-m"))
                 (setq p1-gc-helper
                       (neomacs-make-parallel-thread
                         (lambda () (sleep-for 0.02) 'joined-ok)
                         "p1-gc-helper"))
                 (let ((worker (neomacs-make-parallel-thread
                                 (lambda ()
                                   (let ((i 0) (acc nil))
                                     (while (< i 8)
                                       (let* ((fresh-tip (concat "tip-" (number-to-string i)))
                                              (fresh-params (list (cons 'name (concat "F-" (number-to-string i)))
                                                                  (cons 'width 40)
                                                                  (cons 'height 12))))
                                         ;; ParkWait::Host across font, platform, tooltip, image/xdisp, window_cmds hops
                                         (font-family-list)
                                         (x-get-resource "geometry" "Geometry")
                                         (x-show-tip fresh-tip nil nil 5 10 20)
                                         (x-hide-tip)
                                         (window-text-pixel-size nil 1 2)
                                         (modify-frame-parameters nil '((fullscreen . nil)))
                                         (let ((f (x-create-frame fresh-params)))
                                           (setq acc (cons (list fresh-tip (framep f)) acc)))
                                         ;; ParkWait::Mutex
                                         (mutex-lock p1-gc-m)
                                         (mutex-unlock p1-gc-m)
                                         ;; ParkWait::Select
                                         (sleep-for 0.005))
                                       (setq i (1+ i)))
                                     ;; ParkWait::Join
                                     (list (length acc) (car (car acc)) (thread-join p1-gc-helper))))
                                 "p1-gc-worker")))
                   ;; Main aggressively triggers exact GCs + cons/string/float slot reuse
                   ;; while the parallel owner parks across every hop and ParkWait kind.
                   (let ((round 0) (junk nil))
                     (while (and (< round 40) (thread-live-p worker))
                       (sleep-for 0.004)
                       (garbage-collect)
                       (garbage-collect)
                       (setq junk nil)
                       (let ((k 0))
                         (while (< k 1024)
                           (setq junk (cons (cons (format "churn-%d-%d" round k) (* 1.0 k)) junk))
                           (setq k (1+ k))))
                       (setq round (1+ round))))
                   (list (neomacs-thread-parallel-p worker) (thread-join worker))))"#,
        )
        .expect("GC_STRESS + slot reuse across routed_host_hop + ParkWait succeeds");
    assert_eq!(print_value(&out), "(t (8 \"tip-7\" joined-ok))");
}
