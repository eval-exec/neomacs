#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use super::super::frame_layout::{
    current_layout_frame_id, install_tty_redisplay_callback as maybe_install_tty_redisplay_callback,
};
use super::super::image_catalog::{AsyncImageCatalog, wait_for_image_metadata};
use super::super::platform_startup::StartDirectory;
use super::super::tty_frontend::{TtyPopupDisplayHost, TtyTerminalHost};
use super::super::tty_init::{
    default_controlling_tty_name, detect_tty_background_mode, initial_tty_fatal_checks_apply,
    should_enable_live_tty_io,
};
use super::super::{
    BOOTSTRAP_CORE_FEATURES, BootstrapDisplayConfig, DumpImageKind, EarlyCliAction, FontSizing,
    FrontendKind, Interactivity, PrimaryFrame, PrimaryWindowDisplayHost, PrimaryWindowSize,
    RuntimeMode, StartupOptions, adopt_existing_primary_gui_frame, bootstrap_buffers,
    bootstrap_frame_metrics, bootstrap_frame_metrics_for_font_sizing, bootstrap_gui_display_config,
    bootstrap_tty_display_config, classify_early_cli_action, configure_gnu_startup_state,
    gui_frame_font_scale_from_observation, install_gui_redisplay, load_neomacs_gui_term_layer,
    parse_startup_options, publish_gui_frame, raw_dump_loadup_invocation, raw_loadup_command_line,
    render_fingerprint_text, render_help_text, render_startup_image_error, render_version_text,
    run_gnu_startup, runtime_mode_from_program_name, source_bootstrap_loadup_invocation,
    startup_dimensions_for_gui, startup_dimensions_for_tty, sync_live_gui_frame_titles,
    sync_selected_gui_chrome_state,
};
#[cfg(feature = "video")]
use neomacs_display_protocol::VideoId;
use neomacs_display_protocol::image_diagnostic::{ImageDiagnostic, ImageFormatName};
use neomacs_display_protocol::{SelectionOwner, WebViewId};
use neomacs_display_runtime::render_thread::{
    ImageDecodeTerminal, ImageRenderState, SharedImageRenderState,
};
#[cfg(feature = "video")]
use neomacs_display_runtime::thread_comm::VideoSessionCommand;
use neomacs_display_runtime::thread_comm::{
    AssetCommand, ClipboardCommand, ClipboardSelection, ConfigCommand, FrameRef,
    FrameShaderAvailability, LifecycleCommand, RenderCommand, SharedRenderCapabilities, UiCommand,
    WindowCommand, WindowFullscreenMode,
};
#[cfg(feature = "neo-term")]
use neomacs_display_runtime::{
    terminal::{TerminalDisplayTarget, new_shared_terminals},
    thread_comm::TerminalCommand,
};
use neomacs_layout_engine::font::metrics::FontMetricsService;
use neomacs_layout_engine::font::sizing::face_height_to_gnu_x11_fallback_pixels;
use neomacs_video_model::{
    InitialPlayback, LoopMode, PlaybackAction, VideoOpenRequest, VideoSource,
};
use neomacs_webview::{NavigationTarget, WebViewCommand};
use neovm_core::emacs_core::Context;
use neovm_core::emacs_core::GuiFrameHostRequest;
use neovm_core::emacs_core::Value;
#[cfg(feature = "neo-term")]
use neovm_core::emacs_core::display_host::{
    TerminalCreateRequest, TerminalDisplayTarget as CoreTerminalDisplayTarget,
    TerminalFloatPlacement, TerminalGridSize,
};
use neovm_core::emacs_core::error::EvalError;
use neovm_core::emacs_core::eval::{
    DisplayHost, MenuPresentation, PopupMenuEntry, PopupMenuRequest, ShaderSurfaceLanguage,
    ShaderSurfaceUniformInit, ToolkitMenu, VideoResolveRequest, VideoResolveSource,
    WebKitResolveRequest, WebKitResolveSource,
};
use neovm_core::emacs_core::image_catalog::{AxisSize, ImageRotation, ImageSizeSpec};
use neovm_core::emacs_core::image_catalog::{
    EncodedBytes, ImageAnimationInvalidation, ImageAnimationPolicy, ImageCatalog,
    ImageColorContext, ImageDataSource, ImageFileName, ImageFrameIndex, ImageId, ImageLoadAttempt,
    ImageLoadIdentity, ImageLoadToken, ImageLookup, ImageResolveRequest, ImageResolveSource,
    ImageSizeLimit, ImageSpecIdentity, ResolvedImageMetadata,
};
use neovm_core::emacs_core::intern::intern;
use neovm_core::emacs_core::load::{LoadupDumpMode, LoadupInvocation};
use neovm_core::emacs_core::load_boot::{
    create_bootstrap_evaluator_cached_with_features, create_bootstrap_evaluator_with_features,
};
use neovm_core::emacs_core::print_value_with_eval;
use neovm_core::emacs_core::terminal::pure::TerminalHost;
use neovm_core::emacs_core::terminal::pure::{TerminalRuntimeConfig, configure_terminal_runtime};
use neovm_core::emacs_core::value::list_to_vec;
use neovm_core::face::FaceHeight;
use neovm_core::heap_types::LispString;
use neovm_core::window::display::WindowDisplayContextExt;
use neovm_core::window::{DisplayFrameExt, DisplayFrameManagerExt};
use neovm_core::window::{
    FrameFullscreen, FrameId, FrameParam, FrameVisibility, GuiFrameGeometryHints, WindowId,
    default_gui_tool_bar_line_height,
};
#[cfg(target_os = "linux")]
use std::cell::RefCell;
use std::ffi::OsString;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
#[path = "../tests/platform_startup_test.rs"]
mod platform_fonts;

#[cfg(test)]
#[path = "frame_snapshot_policy_test.rs"]
mod frame_snapshot_policy;

/// The synthetic display every GUI startup fixture bootstraps.
///
/// A fixture models a session that started on this display, so the frame's
/// `display` parameter, the Lisp `DISPLAY` environment and the native host's
/// connection identity must all agree with it.
fn gui_display_identity() -> neomacs_display_protocol::GraphicalDisplayIdentity {
    synthetic_display_identity(neomacs_display_protocol::GraphicalBackend::X11)
}

fn synthetic_display_identity(
    backend: neomacs_display_protocol::GraphicalBackend,
) -> neomacs_display_protocol::GraphicalDisplayIdentity {
    neomacs_display_protocol::GraphicalDisplayIdentity::named(backend, ":42")
        .expect("constant synthetic display name")
}

/// A backend this host can have. Lisp reaches native queries through the
/// window system: an `x` frame calls `x-display-monitor-attributes-list`,
/// which macOS builds leave void, as GNU's NS build does.
fn host_graphical_backend() -> neomacs_display_protocol::GraphicalBackend {
    if cfg!(target_os = "macos") {
        neomacs_display_protocol::GraphicalBackend::Cocoa
    } else {
        neomacs_display_protocol::GraphicalBackend::X11
    }
}

fn gui_display() -> BootstrapDisplayConfig {
    gui_display_for(gui_display_identity())
}

fn gui_display_for(
    identity: neomacs_display_protocol::GraphicalDisplayIdentity,
) -> BootstrapDisplayConfig {
    let observation = neomacs_display_protocol::DisplayObservation::X11(
        neomacs_display_protocol::X11DisplayObservation::new(
            neomacs_display_protocol::XServerKind::Unknown,
            None,
            None,
        ),
    );
    bootstrap_gui_display_config(
        Interactivity::Interactive,
        gui_frame_font_scale_from_observation(observation),
        identity,
    )
}

fn test_image_load(image: u32, attempt: u64) -> ImageLoadToken {
    ImageLoadToken::new(
        ImageId::new(image),
        ImageLoadAttempt::new(attempt).expect("non-zero test image load attempt"),
    )
}

fn shared_primary_window_size(width: u32, height: u32) -> Arc<Mutex<PrimaryWindowSize>> {
    Arc::new(Mutex::new(PrimaryWindowSize { width, height }))
}

thread_local! {
    /// Kept for the thread so image-spec `Value`s stay allocated. Wrapped in
    /// `ThreadExitLeak` so thread exit does not drop the `Context` (and join
    /// its collector) from a TLS destructor.
    static IMAGE_SPEC_TEST_CONTEXT: neovm_value::thread_exit_leak::ThreadExitLeak<Context> =
        neovm_value::thread_exit_leak::ThreadExitLeak::new(
            neovm_core::emacs_core::eval_hook_installers::new_context(),
        );
}

/// The declared type and subject GNU would use for a test image source.
///
/// Tests that only exercise cache mechanics still have to state what the image
/// *is*, because that is what a failure on it would be reported as.
fn test_file_image_identity(path: &str) -> ImageLoadIdentity {
    use neomacs_display_protocol::image_diagnostic::{ImageDiagnosticSubject, ImageFormatName};
    ImageLoadIdentity::new(
        ImageFormatName::Png,
        ImageDiagnosticSubject::File(path.to_owned()),
    )
}

fn test_data_image_identity() -> ImageLoadIdentity {
    use neomacs_display_protocol::image_diagnostic::{ImageDiagnosticSubject, ImageFormatName};
    ImageLoadIdentity::new(
        ImageFormatName::Png,
        ImageDiagnosticSubject::Spec(String::new()),
    )
}

fn test_image_spec_identity(label: &str) -> ImageSpecIdentity {
    let spec = IMAGE_SPEC_TEST_CONTEXT.with(|_| {
        Value::list(vec![
            Value::symbol("image"),
            Value::keyword(":type"),
            Value::symbol("png"),
            Value::keyword(":file"),
            Value::string(label),
        ])
    });
    ImageSpecIdentity::from_lisp_spec(&spec).expect("test image spec")
}

fn initialized_redisplay_test_frame(
    frame_name: &str,
    width: u32,
    height: u32,
    line: &str,
    line_count: usize,
) -> (Context, neovm_core::buffer::BufferId, FrameId, WindowId) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.set_variable("noninteractive", Value::NIL);
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.buffer_manager_view_mut()
        .insert_into_buffer(buffer_id, &line.repeat(line_count))
        .expect("buffer");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame(frame_name, width, height, buffer_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .initial = false;

    super::super::frame_layout::install_window_layout_query_fn(&mut eval);
    // Run the initial layout through `redisplay_with_force(true)` so the
    // startup `windows_or_buffers_changed` (`PendingScope::All`) obligation is
    // cleared just like GNU's initial `(redisplay t)` (`src/xdisp.c:18158`).
    // Leaving `PendingScope::All` uncleared causes subsequent single-window
    // `(set-window-start selected-window POS)` tests to spuriously trigger GNU
    // Call site 1 (`src/xdisp.c:20575-20580`, `windows_or_buffers_changed != 0`),
    // whereas GNU `wset_redisplay` (`src/xdisp.c:870-876`) does NOT raise
    // `windows_or_buffers_changed` for the selected window.
    eval.redisplay_fn = Some(neovm_core::emacs_core::eval::redisplay_painting(
        move |eval| {
            let initial = super::super::frame_layout::layout_frame_display_state(
                eval,
                frame_id,
                super::super::frame_layout::FrameLayoutPurpose::Redisplay,
            )
            .expect("initial layout");
            let _ = initial.discard(eval);
        },
    ));
    eval.redisplay_with_force(true)
        .expect("initial settled redisplay");
    eval.redisplay_fn = None;
    (eval, buffer_id, frame_id, window_id)
}

/// Issue #292: redisplay owns the layout engine while GNU's scroll hook runs,
/// but the hook is allowed to ask a synchronous display question.  Exercise
/// the production redisplay/query seam rather than LayoutEngine directly so a
/// nested borrow of the frontend-owned engine is observable.
#[test]
fn scroll_hook_can_query_window_end_through_frontend_layout_seam() {
    let (mut eval, buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "scroll-hook-query",
        800,
        320,
        "scroll-hook layout fixture\n",
        200,
    );
    let (buffer_z_char, buffer_z_byte) = {
        let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
        (
            buffer.point_max_char_pos().to_lisp(),
            buffer.point_max_emacs_byte_pos(),
        )
    };
    let window = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .and_then(|frame| frame.find_window_mut(window_id))
        .expect("window");
    window.set_window_end_from_positions(
        buffer_z_char,
        buffer_z_byte,
        neovm_core::buffer::LispCharPos1::new(2),
        neovm_core::buffer::EmacsBytePos::new(1),
        0,
    );
    window.invalidate_window_end();

    eval.eval_str(
        "(progn
           (setq neomacs-issue-292-result nil)
           (setq window-scroll-functions
                 (list (lambda (window start)
                         (setq neomacs-issue-292-result
                               (list start
                                     (window-end window t)
                                     (window-end window nil))))))
           (goto-char 400))",
    )
    .expect("install scroll hook");
    eval.eval_form(Value::list(vec![
        Value::symbol("set-window-start"),
        Value::make_window(window_id.0),
        Value::fixnum(400),
    ]))
    .expect("force a redisplay start");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("reentrant scroll-hook layout");
    let _ = redisplay.discard(&mut eval);

    let result = eval
        .eval_str("neomacs-issue-292-result")
        .expect("inspect hook result");
    let fields = list_to_vec(&result).expect("hook result list");
    assert_eq!(
        fields.first().and_then(|value| value.as_fixnum()),
        Some(400)
    );
    assert!(
        fields
            .get(1)
            .and_then(|value| value.as_fixnum())
            .is_some_and(|end| end >= 400),
        "window-end UPDATE must be available from window-scroll-functions: {result}"
    );
    assert_eq!(
        fields.get(2).and_then(|value| value.as_fixnum()),
        Some(2),
        "GNU's stack-local Fwindow_end iterator must not publish a discarded redisplay end"
    );
}

#[test]
fn scroll_hook_changed_start_is_final_without_running_the_hook_twice() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "scroll-hook-start",
        80,
        24,
        "scroll-hook start fixture\n",
        500,
    );

    eval.eval_str(
        "(progn
           (setq neomacs-scroll-hook-count 0)
           (setq neomacs-scroll-hook-inside-start nil)
           (setq window-scroll-functions
                 (list (lambda (window _start)
                         (setq neomacs-scroll-hook-count
                               (1+ neomacs-scroll-hook-count))
                         (if (= neomacs-scroll-hook-count 1)
                             (progn
                               ;; NOFORCE is the adversarial case: the resume
                               ;; must still consume this exact hook-reread
                               ;; start before automatic viewport policy runs.
                               (set-window-start window 500 t)
                               (setq neomacs-scroll-hook-inside-start
                                     (window-start window)))))))
           (goto-char 700))",
    )
    .expect("install start-changing scroll hook");
    eval.eval_form(Value::list(vec![
        Value::symbol("set-window-start"),
        Value::make_window(window_id.0),
        Value::fixnum(400),
    ]))
    .expect("force the first start");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout after hook changed its start");
    let _ = redisplay.discard(&mut eval);

    assert_eq!(
        eval.eval_str("neomacs-scroll-hook-count")
            .expect("hook count")
            .as_fixnum(),
        Some(1),
        "GNU rereads the hook-updated start and continues; it does not enter a second scroll-hook site"
    );
    assert_eq!(
        eval.eval_str("neomacs-scroll-hook-inside-start")
            .expect("start observed inside hook")
            .as_fixnum(),
        Some(500),
        "set-window-start must update the live marker before the hook returns"
    );
    assert_eq!(
        eval.eval_form(Value::list(vec![
            Value::symbol("window-start"),
            Value::make_window(window_id.0),
        ]))
        .expect("final window start")
        .as_fixnum(),
        Some(500),
        "the hook-updated start must own the final presentation"
    );
}

#[test]
fn scroll_hook_resume_survives_an_earlier_windows_intervening_hook() {
    let (mut eval, buffer_id, frame_id, earlier_window) = initialized_redisplay_test_frame(
        "scroll-hook-multiple-windows",
        800,
        320,
        "multiple window scroll hook fixture\n",
        300,
    );
    let later_window = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            earlier_window,
            neovm_core::window::SplitDirection::Horizontal,
            buffer_id,
            None,
            neovm_core::window::SplitPlacement::AfterTarget,
        )
        .expect("split window");
    let split_layout = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout split frame");
    let _ = split_layout.discard(&mut eval);

    eval.set_variable(
        "neomacs-earlier-scroll-window",
        Value::make_window(earlier_window.0),
    );
    eval.set_variable(
        "neomacs-later-scroll-window",
        Value::make_window(later_window.0),
    );
    eval.eval_str(
        "(progn
           (setq neomacs-earlier-scroll-count 0)
           (setq neomacs-later-scroll-count 0)
           (setq neomacs-earlier-scroll-start-seen nil)
           (setq neomacs-multi-scroll-log nil)
           (setq window-scroll-functions
                 (list
                  (lambda (window start)
                    (setq neomacs-multi-scroll-log
                          (cons (list window start)
                                neomacs-multi-scroll-log))
                    (cond
                     ((eq window neomacs-later-scroll-window)
                      (setq neomacs-later-scroll-count
                            (1+ neomacs-later-scroll-count))
                      (if (= neomacs-later-scroll-count 1)
                          (progn
                            (set-window-start neomacs-earlier-scroll-window 60)
                            (setq neomacs-earlier-scroll-start-seen
                                  (window-start neomacs-earlier-scroll-window))
                            (set-window-start neomacs-later-scroll-window 120))))
                     ((eq window neomacs-earlier-scroll-window)
                      (setq neomacs-earlier-scroll-count
                            (1+ neomacs-earlier-scroll-count)))))))
           ;; Keep the earlier leaf's EOB viewport stable.  The scenario under
           ;; test starts when the later leaf mutates an already-completed
           ;; sibling, not when changing selected-window point first scrolls
           ;; that sibling on its own.
           (select-window neomacs-later-scroll-window)
           (goto-char 200))",
    )
    .expect("install multi-window scroll hooks");
    eval.eval_form(Value::list(vec![
        Value::symbol("set-window-start"),
        Value::make_window(later_window.0),
        Value::fixnum(80),
    ]))
    .expect("force the later window start");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("multi-window resumed layout");
    let _ = redisplay.discard(&mut eval);
    let hook_log = eval
        .eval_str("(format \"%S\" (nreverse neomacs-multi-scroll-log))")
        .expect("multi-window hook log")
        .as_str_owned()
        .expect("hook log string");
    let earlier_start_seen = eval
        .eval_str("neomacs-earlier-scroll-start-seen")
        .expect("earlier start observed by later hook");

    assert_eq!(
        eval.eval_str("neomacs-later-scroll-count")
            .expect("later hook count")
            .as_fixnum(),
        Some(1),
        "an earlier window's intervening suspension must not discard the later window's exact acknowledgement; log={hook_log}"
    );
    assert_eq!(
        eval.eval_str("neomacs-earlier-scroll-count")
            .expect("earlier hook count")
            .as_fixnum(),
        Some(0),
        "GNU does not revisit an earlier leaf after a later leaf's hook mutates it; log={hook_log}, earlier_start_seen={earlier_start_seen}"
    );

    let followup = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("follow-up redisplay for the earlier invalidated leaf");
    let _ = followup.discard(&mut eval);
    assert_eq!(
        eval.eval_str("neomacs-earlier-scroll-count")
            .expect("earlier follow-up hook count")
            .as_fixnum(),
        Some(1),
        "the mutation remains live and is consumed when the next redisplay reaches that earlier leaf"
    );
}

#[test]
fn scroll_hook_window_tree_mutation_restarts_the_frame_plan() {
    let (mut eval, buffer_id, frame_id, earlier_window) = initialized_redisplay_test_frame(
        "scroll-hook-window-tree",
        800,
        320,
        "scroll hook topology fixture\n",
        300,
    );
    let later_window = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            earlier_window,
            neovm_core::window::SplitDirection::Horizontal,
            buffer_id,
            None,
            neovm_core::window::SplitPlacement::AfterTarget,
        )
        .expect("split window");
    let split_layout = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout split frame");
    let _ = split_layout.discard(&mut eval);

    eval.set_variable(
        "neomacs-topology-delete-window",
        Value::make_window(earlier_window.0),
    );
    eval.set_variable(
        "neomacs-topology-hook-window",
        Value::make_window(later_window.0),
    );
    eval.eval_str(
        "(progn
           (setq neomacs-topology-hook-count 0)
           (setq neomacs-topology-resume-start (- (point-max) 5))
           (setq window-scroll-functions
                 (list (lambda (window _start)
                         (if (eq window neomacs-topology-hook-window)
                             (progn
                               (setq neomacs-topology-hook-count
                                     (1+ neomacs-topology-hook-count))
                               (set-window-start
                                neomacs-topology-hook-window
                                neomacs-topology-resume-start t)
                               ;; The surviving window takes the whole width, as
                               ;; `delete-window' would arrange.
                               (let ((width (window-pixel-width (frame-root-window))))
                                 (set-window-new-pixel (frame-root-window) width)
                                 (set-window-new-pixel
                                  neomacs-topology-hook-window width))
                               (delete-window-internal
                                neomacs-topology-delete-window))))))
           (select-window neomacs-topology-hook-window)
           (goto-char neomacs-topology-resume-start)
           (set-window-start neomacs-topology-hook-window 120))",
    )
    .expect("install topology-changing scroll hook");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout after scroll hook changed the window tree");
    assert_eq!(
        eval.eval_str("neomacs-topology-hook-count")
            .expect("hook count")
            .as_fixnum(),
        Some(1)
    );
    // `"scroll hook topology fixture\n"` is 29 chars × 300 lines (point-max = 8701),
    // so `neomacs-topology-resume-start = (- (point-max) 5) = 8696` sits mid-line
    // on line 300 (`8672..8701`). Because `(select-window w2)` and
    // `(delete-window-internal w1)` set `windows_or_buffers_changed != 0`, GNU's
    // Call site 1 (`compute_window_start_on_continuation_line`, `src/xdisp.c:20575-20580`)
    // rereads the hook-written `8696` on restart and snaps it to line 300's BOL `8672`
    // (attested GNU 31.1 `a360712c9d` linux-gtk3:
    // `(row2-exact :resume-start 8696 :hook-count 1 :hook-starts (117) :final-ws 8672 :final-pt 8696)`).
    let expected_mid_line = eval
        .eval_str("neomacs-topology-resume-start")
        .expect("hook-selected resume start")
        .as_fixnum();
    assert_eq!(expected_mid_line, Some(8696));
    assert_eq!(
        eval.eval_form(Value::list(vec![
            Value::symbol("window-start"),
            Value::make_window(later_window.0),
        ]))
        .expect("post-hook surviving window start")
        .as_fixnum(),
        Some(8672),
        "GNU rereads the hook-updated mid-line start (8696) and snaps it to BOL (8672) on topology mutation"
    );
    assert!(
        redisplay
            .window_infos
            .iter()
            .all(|info| info.window_id.get() != earlier_window.0 as i64),
        "a discarded pre-hook leaf must not survive in the accepted presentation"
    );
    assert!(
        redisplay
            .window_infos
            .iter()
            .any(|info| info.window_id.get() == later_window.0 as i64)
    );
    let _ = redisplay.discard(&mut eval);
}

#[test]
fn gui_chrome_lisp_runs_once_before_window_scroll_hooks_across_physical_retry() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "gui-tool-bar-before-window-rows",
        800,
        320,
        "tool bar order fixture\n",
        300,
    );
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        // Deliberately underestimate the tab bar so the first physical pass
        // measures a different height and retries. Logical tab/tool Lisp must
        // still run exactly once, before any leaf scroll hook.
        frame.tab_bar_height = 1;
        frame.tool_bar_height = 0;
    }
    eval.set_variable(
        "neomacs-tool-bar-order-window",
        Value::make_window(window_id.0),
    );
    eval.eval_str(
        "(progn
           (setq neomacs-redisplay-order nil)
           (fset 'tab-bar-make-keymap-1
                 (lambda ()
                   (setq neomacs-redisplay-order
                         (append neomacs-redisplay-order '(tab-bar)))
                   (modify-frame-parameters nil '((tool-bar-lines . 1)))
                   nil))
           (setq tool-bar-map (make-sparse-keymap))
           (define-key tool-bar-map [neomacs-order]
             '(menu-item \"Order\" ignore
                         :visible
                         (progn
                           (setq neomacs-redisplay-order
                                 (append neomacs-redisplay-order '(tool-bar)))
                           t)))
           (setq window-scroll-functions
                 (list (lambda (window _start)
                         (if (eq window neomacs-tool-bar-order-window)
                             (setq neomacs-redisplay-order
                                   (append neomacs-redisplay-order
                                           '(scroll-hook)))))))
           (select-window neomacs-tool-bar-order-window)
           (goto-char 200)
           (set-window-start neomacs-tool-bar-order-window 120))",
    )
    .expect("install GUI chrome and scroll-hook order probes");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout GUI frame");
    assert_eq!(
        eval.eval_str("(prin1-to-string neomacs-redisplay-order)")
            .expect("redisplay callback order")
            .as_runtime_string_owned()
            .expect("printed callback order"),
        "(tab-bar tool-bar scroll-hook)",
        "GNU prepare_menu_bars updates tab/tool bars before redisplay_windows fills any window rows"
    );
    let _ = redisplay.discard(&mut eval);
}

#[test]
fn scroll_hook_runs_before_status_line_lisp_and_status_line_runs_once() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "scroll-hook-order",
        800,
        320,
        "scroll-hook ordering fixture\n",
        200,
    );
    eval.eval_str(
        "(progn
           (setq neomacs-scroll-order nil)
           (set (make-local-variable 'mode-line-format)
                '((:eval
                   (progn
                     (setq neomacs-scroll-order
                           (cons 'mode-line neomacs-scroll-order))
                     \"ORDER\"))))
           (setq window-scroll-functions
                 (list (lambda (_window _start)
                         (setq neomacs-scroll-order
                               (cons 'scroll-hook neomacs-scroll-order)))))
           (goto-char 400))",
    )
    .expect("install ordering probes");
    eval.eval_form(Value::list(vec![
        Value::symbol("set-window-start"),
        Value::make_window(window_id.0),
        Value::fixnum(400),
    ]))
    .expect("force a redisplay start");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("ordered scroll-hook layout");
    let _ = redisplay.discard(&mut eval);

    assert_eq!(
        eval.eval_str("(format \"%S\" neomacs-scroll-order)")
            .expect("ordering log")
            .as_str_owned()
            .expect("ordering string"),
        "(mode-line scroll-hook)",
        "GNU runs the scroll hook before try_window/status-line evaluation, and the rejected physical attempt must not duplicate status-line Lisp"
    );
}

#[test]
fn status_line_layout_mutation_rejects_rows_built_from_the_old_geometry() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "status-line-live-inputs",
        800,
        320,
        "status line freshness fixture\n",
        200,
    );
    eval.eval_str(
        "(progn
           (setq neomacs-status-line-layout-count 0)
           (set (make-local-variable 'mode-line-format)
                '((:eval
                   (progn
                     (setq neomacs-status-line-layout-count
                           (1+ neomacs-status-line-layout-count))
                     (if (= neomacs-status-line-layout-count 1)
                         (set-window-margins (selected-window) 5 2))
                     \"FRESH\")))))",
    )
    .expect("install layout-mutating status line");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout must retry from status-line-mutated inputs");
    let info = redisplay
        .window_infos
        .iter()
        .find(|info| info.window_id.get() == window_id.0 as i64)
        .expect("selected window output");
    let neomacs_display_protocol::frame_glyphs::PresentedWindowGeometry::Complete {
        regions, ..
    } = info.geometry
    else {
        panic!("status-line window must have complete presented geometry")
    };
    assert_eq!(
        (regions.left_margin_columns, regions.right_margin_columns),
        (5, 2),
        "rows built before the mutation must not be tagged with post-mutation freshness"
    );
    assert!(
        eval.eval_str("neomacs-status-line-layout-count")
            .expect("status-line count")
            .as_fixnum()
            .is_some_and(|count| count >= 2),
        "one rejected physical attempt and one accepted retry must evaluate chrome"
    );
    let _ = redisplay.discard(&mut eval);
}

fn window_mode_line_text(
    state: &neomacs_display_protocol::glyph_matrix::FrameDisplayState,
    window_id: WindowId,
) -> String {
    use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphType};
    let entry = state
        .window_matrices
        .iter()
        .find(|entry| entry.window_id.get() == window_id.0 as i64)
        .expect("window matrix entry");
    let mut out = String::new();
    for row in entry
        .matrix
        .rows
        .iter()
        .filter(|row| row.enabled && row.role == GlyphRowRole::ModeLine)
    {
        for glyph in &row.glyphs[GlyphArea::Text.index()] {
            match &glyph.glyph_type {
                GlyphType::Char { ch } => out.push(*ch),
                GlyphType::Composite { text } => out.push_str(text),
                _ => {}
            }
        }
    }
    out
}

#[test]
fn rejected_chrome_convergence_restores_the_last_accepted_window_end() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "status-line-window-end-rollback",
        800,
        320,
        "speculative end rollback fixture\n",
        500,
    );
    let accepted_end = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::NIL,
        ]))
        .expect("accepted window end")
        .as_fixnum()
        .expect("accepted end position");
    eval.eval_str(
        "(progn
           (setq neomacs-rejected-end-attempt 0)
           (setq neomacs-rejected-end-seen nil)
           (set (make-local-variable 'mode-line-format)
                '((:eval
                   (progn
                     (setq neomacs-rejected-end-attempt
                           (1+ neomacs-rejected-end-attempt))
                     (setq neomacs-rejected-end-seen
                           (cons (window-end (selected-window) nil)
                                 neomacs-rejected-end-seen))
                     (set-window-margins
                      (selected-window) neomacs-rejected-end-attempt 0)
                     \"RETRY\"))))
           (set-window-start (selected-window) 300))",
    )
    .expect("install non-converging status line");

    // 1. Strict non-fallback layout (`Snapshot`) rejects at exhaustion and
    //    rolls back every rejected attempt's provisional window-end.
    let rejected = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Snapshot,
    );
    let rejected_attempts = eval
        .eval_str("neomacs-rejected-end-attempt")
        .expect("rejected attempt count");
    assert!(
        rejected.is_none(),
        "strict snapshot must exhaust the bounded coordinator without publishing; attempts={rejected_attempts}"
    );
    assert_eq!(
        rejected_attempts.as_fixnum(),
        Some(2),
        "strict snapshot must exhaust repeating window-chrome input invalidation after 2 attempts"
    );
    assert_eq!(
        super::super::frame_layout::last_layout_stats_for_test(&eval).exhaustion_snapshot_passes,
        0,
        "strict snapshot must not enter ExhaustionSnapshot"
    );
    let seen_provisional_ends = list_to_vec(
        &eval
            .eval_str("neomacs-rejected-end-seen")
            .expect("ends observed by snapshot chrome"),
    )
    .expect("snapshot end list");
    assert!(
        seen_provisional_ends
            .iter()
            .all(|end| end.as_fixnum() == Some(accepted_end)),
        "renderer-inert snapshot must not leak speculative window ends: {seen_provisional_ends:?}"
    );
    let after = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::NIL,
        ]))
        .expect("window end after rejected attempts")
        .as_fixnum()
        .expect("stored end position");
    assert_eq!(
        after, accepted_end,
        "a rejected snapshot must never alter accepted viewport evidence"
    );

    // 2. Live `Redisplay` exposes each attempt's speculative body end to its
    //    chrome, exhausts the same 2 converging attempts, rolls back those
    //    rejected attempts, then publishes one callback-inhibited
    //    ExhaustionSnapshot (GNU safety net) with reused chrome and live margins.
    eval.eval_str(
        "(progn
           (setq neomacs-rejected-end-attempt 0)
           (setq neomacs-rejected-end-seen nil)
           (set-window-margins (selected-window) 0 0))",
    )
    .expect("reset counter and margins for live redisplay");
    let published = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("live redisplay must publish callback-inhibited ExhaustionSnapshot at exhaustion");
    let redisplay_seen_ends = list_to_vec(
        &eval
            .eval_str("neomacs-rejected-end-seen")
            .expect("provisional ends observed by redisplay chrome"),
    )
    .expect("redisplay provisional end list");
    assert!(
        redisplay_seen_ends
            .iter()
            .any(|end| end.as_fixnum().is_some_and(|pos| pos != accepted_end)),
        "live redisplay chrome must observe the speculative body's provisional end: {redisplay_seen_ends:?}"
    );
    assert_eq!(
        eval.eval_str("neomacs-rejected-end-attempt")
            .expect("redisplay attempt count")
            .as_fixnum(),
        Some(2),
        "ExhaustionSnapshot must inhibit mode-line :eval after repeating window-chrome input invalidation (2 attempts)"
    );
    assert_eq!(
        super::super::frame_layout::last_layout_stats_for_test(&eval).exhaustion_snapshot_passes,
        1,
        "exactly one ExhaustionSnapshot pass must publish"
    );
    let info = published
        .window_infos
        .iter()
        .find(|info| info.window_id.get() == window_id.0 as i64)
        .expect("published window info");
    let neomacs_display_protocol::frame_glyphs::PresentedWindowGeometry::Complete {
        regions, ..
    } = info.geometry
    else {
        panic!("published ExhaustionSnapshot window must have complete geometry")
    };
    assert_eq!(
        (regions.left_margin_columns, regions.right_margin_columns),
        (2, 0),
        "ExhaustionSnapshot must reflect the final post-exhaustion live margins, not an earlier rejected attempt"
    );
    let ml_text = window_mode_line_text(&published, window_id);
    assert!(
        ml_text.contains("RETRY"),
        "ExhaustionSnapshot must reuse the last captured mode-line string: {ml_text:?}"
    );
    let _ = published.discard(&mut eval);

    let after_publish_cached = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::NIL,
        ]))
        .expect("cached window-end after ExhaustionSnapshot")
        .as_fixnum()
        .expect("cached end position");
    let after_publish_update = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::T,
        ]))
        .expect("updated window-end after ExhaustionSnapshot")
        .as_fixnum()
        .expect("updated end position");
    assert_ne!(
        after_publish_cached, accepted_end,
        "published ExhaustionSnapshot at window-start 300 must advance accepted viewport end"
    );
    assert_eq!(
        after_publish_cached, after_publish_update,
        "cached window-end after ExhaustionSnapshot must match the published viewport (GNU parity)"
    );
}

#[test]
fn later_sibling_failure_restores_every_earlier_provisional_window_end() {
    let (mut eval, buffer_id, frame_id, earlier_window) = initialized_redisplay_test_frame(
        "frame-window-end-rollback",
        800,
        320,
        "frame-wide provisional end fixture\n",
        500,
    );
    let later_window = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            earlier_window,
            neovm_core::window::SplitDirection::Horizontal,
            buffer_id,
            None,
            neovm_core::window::SplitPlacement::AfterTarget,
        )
        .expect("split frame");
    let accepted = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("establish both accepted window ends");
    let _ = accepted.discard(&mut eval);
    let accepted_earlier_end = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(earlier_window.0),
            Value::NIL,
        ]))
        .expect("accepted earlier end")
        .as_fixnum()
        .expect("accepted earlier end position");

    eval.set_variable(
        "neomacs-failing-later-window",
        Value::make_window(later_window.0),
    );
    eval.eval_str(
        "(progn
           (setq neomacs-later-sibling-attempt 0)
           (set-window-parameter
            neomacs-failing-later-window 'mode-line-format
            '((:eval
               (progn
                 (setq neomacs-later-sibling-attempt
                       (1+ neomacs-later-sibling-attempt))
                 (set-window-margins
                  neomacs-failing-later-window
                  neomacs-later-sibling-attempt 0)
                 \"RETRY\"))))
           (set-window-start (selected-window) 300))",
    )
    .expect("install later-sibling convergence failure");

    // 1. Strict non-fallback layout (`Snapshot`) rejects the whole frame at
    //    exhaustion and rolls back the earlier sibling's provisional end.
    assert!(
        super::super::frame_layout::layout_frame_display_state(
            &mut eval,
            frame_id,
            super::super::frame_layout::FrameLayoutPurpose::Snapshot,
        )
        .is_none(),
        "the later sibling must exhaust the strict bounded frame coordinator"
    );
    assert_eq!(
        eval.eval_str("neomacs-later-sibling-attempt")
            .expect("later sibling attempt count")
            .as_fixnum(),
        Some(2),
        "strict snapshot must exhaust repeating window-chrome input invalidation after 2 attempts"
    );
    assert_eq!(
        super::super::frame_layout::last_layout_stats_for_test(&eval).exhaustion_snapshot_passes,
        0,
        "strict snapshot must not enter ExhaustionSnapshot"
    );
    assert_eq!(
        eval.eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(earlier_window.0),
            Value::NIL,
        ]))
        .expect("earlier end after rejected frame")
        .as_fixnum(),
        Some(accepted_earlier_end),
        "leaf window ends become accepted evidence only when the entire frame converges"
    );

    // 2. Live `Redisplay` exhausts the bounded coordinator on the later sibling
    //    and publishes both siblings cleanly in one callback-inhibited
    //    ExhaustionSnapshot pass.
    eval.eval_str(
        "(progn
           (setq neomacs-later-sibling-attempt 0)
           (set-window-margins neomacs-failing-later-window 0 0))",
    )
    .expect("reset later sibling counter and margins");
    let published = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("live redisplay must publish ExhaustionSnapshot when later sibling exhausts");
    assert_eq!(
        eval.eval_str("neomacs-later-sibling-attempt")
            .expect("later sibling redisplay attempt count")
            .as_fixnum(),
        Some(2),
        "ExhaustionSnapshot must inhibit later sibling mode-line :eval after 2 attempts"
    );
    assert_eq!(
        super::super::frame_layout::last_layout_stats_for_test(&eval).exhaustion_snapshot_passes,
        1,
        "exactly one ExhaustionSnapshot pass must publish"
    );
    let later_info = published
        .window_infos
        .iter()
        .find(|info| info.window_id.get() == later_window.0 as i64)
        .expect("published later sibling info");
    let neomacs_display_protocol::frame_glyphs::PresentedWindowGeometry::Complete {
        regions, ..
    } = later_info.geometry
    else {
        panic!("published later sibling must have complete geometry")
    };
    assert_eq!(
        (regions.left_margin_columns, regions.right_margin_columns),
        (2, 0),
        "later sibling must publish with post-exhaustion live margins"
    );
    let later_ml = window_mode_line_text(&published, later_window);
    assert!(
        later_ml.contains("RETRY"),
        "later sibling must reuse captured mode-line string: {later_ml:?}"
    );
    let _ = published.discard(&mut eval);

    let earlier_after_publish = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(earlier_window.0),
            Value::NIL,
        ]))
        .expect("earlier cached window-end after ExhaustionSnapshot")
        .as_fixnum()
        .expect("earlier cached end");
    let earlier_after_update = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(earlier_window.0),
            Value::T,
        ]))
        .expect("earlier updated window-end after ExhaustionSnapshot")
        .as_fixnum()
        .expect("earlier updated end");
    assert_ne!(
        earlier_after_publish, accepted_earlier_end,
        "published ExhaustionSnapshot must advance earlier sibling's accepted viewport end"
    );
    assert_eq!(
        earlier_after_publish, earlier_after_update,
        "earlier sibling's cached window-end must match its published ExhaustionSnapshot viewport"
    );
}

#[test]
fn scroll_hooks_preserve_gnu_leaf_order_across_windows() {
    let (mut eval, buffer_id, frame_id, earlier_window) = initialized_redisplay_test_frame(
        "scroll-hook-leaf-order",
        800,
        320,
        "scroll hook leaf ordering fixture\n",
        300,
    );
    let later_window = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            earlier_window,
            neovm_core::window::SplitDirection::Horizontal,
            buffer_id,
            None,
            neovm_core::window::SplitPlacement::AfterTarget,
        )
        .expect("split window");
    let initial = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout split frame");
    let _ = initial.discard(&mut eval);

    eval.set_variable(
        "neomacs-earlier-scroll-window",
        Value::make_window(earlier_window.0),
    );
    eval.set_variable(
        "neomacs-later-scroll-window",
        Value::make_window(later_window.0),
    );
    eval.eval_str(
        "(progn
           (setq neomacs-scroll-leaf-order nil)
           (set-window-parameter
            neomacs-earlier-scroll-window 'mode-line-format
            '((:eval
               (progn
                 (setq neomacs-scroll-leaf-order
                       (cons 'earlier-mode-line neomacs-scroll-leaf-order))
                 \"EARLIER\"))))
           (set-window-parameter
            neomacs-later-scroll-window 'mode-line-format
            '((:eval
               (progn
                 (setq neomacs-scroll-leaf-order
                       (cons 'later-mode-line neomacs-scroll-leaf-order))
                 \"LATER\"))))
           (setq window-scroll-functions
                 (list
                  (lambda (window _start)
                    (setq neomacs-scroll-leaf-order
                          (cons (if (eq window neomacs-earlier-scroll-window)
                                    'earlier-scroll-hook
                                  'later-scroll-hook)
                                neomacs-scroll-leaf-order)))))
           (set-window-start neomacs-earlier-scroll-window 80)
           (set-window-start neomacs-later-scroll-window 120))",
    )
    .expect("install leaf-order probes");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("ordered multi-window layout");
    let _ = redisplay.discard(&mut eval);

    assert_eq!(
        eval.eval_str("(format \"%S\" (nreverse neomacs-scroll-leaf-order))")
            .expect("leaf order")
            .as_str_owned()
            .expect("leaf order string"),
        "(earlier-scroll-hook earlier-mode-line later-scroll-hook later-mode-line)",
        "GNU redisplay_window completes one leaf's hook/body/chrome before advancing to the next leaf"
    );
}

#[test]
fn scroll_hook_layout_mutations_replace_the_phase_a_window_snapshot() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "scroll-hook-live-inputs",
        800,
        320,
        "scroll hook live input fixture\n",
        200,
    );
    eval.eval_str(
        "(progn
           (setq window-scroll-functions
                 (list (lambda (window _start)
                         (set-window-margins window 7 3))))
           (set-window-start (selected-window) 120))",
    )
    .expect("install margin-changing scroll hook");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout after hook changed canonical window inputs");
    let info = redisplay
        .window_infos
        .iter()
        .find(|info| info.window_id.get() == window_id.0 as i64)
        .expect("selected window output");
    let neomacs_display_protocol::frame_glyphs::PresentedWindowGeometry::Complete {
        regions, ..
    } = info.geometry
    else {
        panic!("scroll-hook window must have complete presented geometry")
    };
    assert_eq!(regions.left_margin_columns, 7);
    assert_eq!(regions.right_margin_columns, 3);
    let _ = redisplay.discard(&mut eval);
}

#[test]
fn fontification_layout_mutations_discard_the_speculative_frame() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "fontification-live-inputs",
        800,
        320,
        "fontification live input fixture\n",
        200,
    );
    eval.eval_str(
        "(progn
           (setq neomacs-fontification-layout-count 0)
           (setq fontification-functions
                 (list (lambda (start)
                         (setq neomacs-fontification-layout-count
                               (1+ neomacs-fontification-layout-count))
                         (set-window-margins (selected-window) 6 2)
                         (put-text-property
                          start (min (point-max) (+ start 10000))
                          'fontified t)))))",
    )
    .expect("install layout-mutating fontification hook");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout after fontification changed canonical window inputs");
    let info = redisplay
        .window_infos
        .iter()
        .find(|info| info.window_id.get() == window_id.0 as i64)
        .expect("selected window output");
    let neomacs_display_protocol::frame_glyphs::PresentedWindowGeometry::Complete {
        regions, ..
    } = info.geometry
    else {
        panic!("fontified window must have complete presented geometry")
    };
    assert_eq!(
        (regions.left_margin_columns, regions.right_margin_columns),
        (6, 2)
    );
    assert!(
        eval.eval_str("neomacs-fontification-layout-count")
            .expect("fontification count")
            .as_fixnum()
            .is_some_and(|count| count >= 1),
        "the regression must exercise the Lisp fontification boundary"
    );
    let _ = redisplay.discard(&mut eval);
}

#[test]
fn scoped_display_binding_during_chrome_layout_does_not_prevent_convergence() {
    let (mut eval, _buffer_id, frame_id, _window_id) = initialized_redisplay_test_frame(
        "scoped-display-binding-convergence",
        800,
        320,
        "stable live inputs after a scoped display binding\n",
        80,
    );
    eval.eval_str(
        "(progn
           (setq neomacs-scoped-display-binding-count 0)
           (set (make-local-variable 'mode-line-format)
                '((:eval
                   (let ((truncate-lines truncate-lines))
                     (setq neomacs-scoped-display-binding-count
                           (1+ neomacs-scoped-display-binding-count))
                     \"STABLE\")))))",
    )
    .expect("install a chrome callback with a restored display binding");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    );

    assert!(
        redisplay.is_some(),
        "a scoped callback binding that restores the same live display inputs must converge"
    );
    let _ = redisplay.expect("accepted presentation").discard(&mut eval);
}

#[test]
fn layout_attempt_freshness_distinguishes_a_persistent_display_change() {
    let (mut eval, buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "persistent-display-change-retry",
        800,
        320,
        "persistent display input change during chrome layout\n",
        80,
    );

    let before = eval
        .window_layout_attempt_freshness(frame_id, window_id, buffer_id)
        .expect("initial logical input projection");
    eval.eval_str("(set (make-local-variable 'truncate-lines) t)")
        .expect("persistently change an effective layout variable");
    let after = eval
        .window_layout_attempt_freshness(frame_id, window_id, buffer_id)
        .expect("changed logical input projection");

    assert_ne!(
        after, before,
        "a persistent effective display-variable change must stale speculative rows"
    );
}

#[test]
fn fontification_window_start_supersedes_the_exact_scroll_hook_resume() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "fontification-window-start",
        800,
        320,
        "fontification start ownership fixture\n",
        300,
    );
    eval.eval_str(
        "(progn
           (setq neomacs-start-hook-count 0)
           (setq neomacs-start-fontify-count 0)
           (setq window-scroll-functions
                 (list
                  (lambda (window _start)
                    (setq neomacs-start-hook-count
                          (1+ neomacs-start-hook-count))
                    (if (= neomacs-start-hook-count 1)
                        (set-window-start window 120)))))
           (setq fontification-functions
                 (list
                  (lambda (start)
                    (setq neomacs-start-fontify-count
                          (1+ neomacs-start-fontify-count))
                    (if (= neomacs-start-fontify-count 1)
                        (set-window-start (selected-window) 200))
                    (put-text-property
                     start (min (point-max) (+ start 10000))
                     'fontified t))))
           (set-window-start (selected-window) 80))",
    )
    .expect("install ordered hook/fontification start mutations");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout after fontification superseded the hook continuation");
    let _ = redisplay.discard(&mut eval);

    assert_eq!(
        eval.eval_form(Value::list(vec![
            Value::symbol("window-start"),
            Value::make_window(window_id.0),
        ]))
        .expect("final window start")
        .as_fixnum(),
        Some(200),
        "an exact post-hook continuation is valid only until later Lisp writes a newer canonical start"
    );
    assert_eq!(
        eval.eval_str("neomacs-start-hook-count")
            .expect("hook count")
            .as_fixnum(),
        Some(2),
        "the logical retry must enter the new canonical hook site instead of replaying the old continuation"
    );
}

#[test]
fn scroll_hook_does_not_observe_speculative_window_end() {
    let (mut eval, buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "scroll-hook-end",
        80,
        24,
        "scroll-hook end fixture\n",
        500,
    );
    let (buffer_z_char, buffer_z_byte) = {
        let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
        (
            buffer.point_max_char_pos().to_lisp(),
            buffer.point_max_emacs_byte_pos(),
        )
    };
    let window = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .and_then(|frame| frame.find_window_mut(window_id))
        .expect("window");
    window.set_window_end_from_positions(
        buffer_z_char,
        buffer_z_byte,
        neovm_core::buffer::LispCharPos1::new(123),
        neovm_core::buffer::EmacsBytePos::new(122),
        0,
    );
    window.invalidate_window_end();
    let previous_end = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::NIL,
        ]))
        .expect("previous recorded end")
        .as_fixnum()
        .expect("recorded end position");

    eval.eval_str(
        "(progn
           (setq neomacs-scroll-hook-inside-end nil)
           (setq window-scroll-functions
                 (list (lambda (window _start)
                         (setq neomacs-scroll-hook-inside-end
                               (window-end window nil)))))
           (goto-char 400))",
    )
    .expect("install end-observing scroll hook");
    eval.eval_form(Value::list(vec![
        Value::symbol("set-window-start"),
        Value::make_window(window_id.0),
        Value::fixnum(400),
    ]))
    .expect("force a new start");

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout after observing the pre-final end");
    let _ = redisplay.discard(&mut eval);
    let final_end = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::NIL,
        ]))
        .expect("final recorded end")
        .as_fixnum()
        .expect("final end position");

    assert_eq!(
        eval.eval_str("neomacs-scroll-hook-inside-end")
            .expect("end observed inside hook")
            .as_fixnum(),
        Some(previous_end),
        "GNU invalidates window_end before the scroll hook and records the new end only after try_window finishes"
    );
    assert_ne!(
        final_end, previous_end,
        "final layout must replace the fixture's stale end"
    );
}

#[test]
fn nested_window_query_from_mode_line_uses_the_renderer_inert_query_engine() {
    let (mut eval, _buffer_id, frame_id, _window_id) = initialized_redisplay_test_frame(
        "nested-layout-query",
        800,
        320,
        "mode-line query fixture\n",
        80,
    );

    eval.eval_str(
        "(progn
           (setq neomacs-nested-layout-query-result nil)
           (set (make-local-variable 'mode-line-format)
                '((:eval
                   (condition-case err
                       (progn
                         (setq neomacs-nested-layout-query-result
                               (window-end nil t))
                         \"QUERY\")
                     (error
                      (setq neomacs-nested-layout-query-result (car err))
                      \"BUSY\"))))))",
    )
    .expect("install reentrant mode-line query");

    let display = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("layout must complete without a recursive RefCell panic");
    let _ = display.discard(&mut eval);
    assert!(
        eval.eval_str("neomacs-nested-layout-query-result")
            .expect("query result")
            .as_fixnum()
            .is_some(),
        "a nested display query must use a fresh stack-local row walk, never stale retained geometry or a recursive RefCell borrow"
    );
}

#[test]
fn synchronous_window_end_query_does_not_evaluate_status_line_lisp() {
    let (mut eval, _buffer_id, _frame_id, window_id) = initialized_redisplay_test_frame(
        "window-end-no-chrome",
        800,
        320,
        "window-end query fixture\n",
        80,
    );

    eval.eval_str(
        "(progn
           (setq neomacs-window-end-mode-line-count 0)
           (set (make-local-variable 'mode-line-format)
                '((:eval
                   (progn
                     (setq neomacs-window-end-mode-line-count
                           (1+ neomacs-window-end-mode-line-count))
                     \"QUERY\")))))",
    )
    .expect("install mode-line side-effect probe");

    let end = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::symbol("t"),
        ]))
        .expect("exact window-end query");

    assert!(
        end.as_fixnum().is_some(),
        "window-end must return a position"
    );
    assert_eq!(
        eval.eval_str("neomacs-window-end-mode-line-count")
            .expect("mode-line counter")
            .as_fixnum(),
        Some(0),
        "GNU's stack-local Fwindow_end iterator does not evaluate window chrome"
    );
}

#[test]
fn current_fresh_window_end_does_not_reenter_the_layout_adapter() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "window-end-current-fast-path",
        800,
        320,
        "current window end fixture\n",
        80,
    );
    let activated = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("prepare current presentation")
    .activate(&mut eval)
    .expect("activate current presentation");
    drop(activated);
    eval.settle_gnu_redisplay_marks_for_test();
    let expected = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::NIL,
        ]))
        .expect("accepted end");

    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed_calls = std::rc::Rc::clone(&calls);
    eval.install_window_layout_query(move |_eval, _frame_id, _window_id, _scope| {
        observed_calls.set(observed_calls.get() + 1);
        neovm_core::window::WindowLayoutQueryOutcome::Failed(
            neovm_core::window::WindowLayoutQueryFailure::DidNotConverge,
        )
    })
    .expect("install the layout-query handler");
    let updated = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::T,
        ]))
        .expect("fresh UPDATE query");

    assert_eq!(updated, expected);
    assert_eq!(
        calls.get(),
        0,
        "GNU Fwindow_end reuses an accepted current end instead of constructing another iterator"
    );
}

#[test]
fn zero_area_window_end_update_returns_the_exact_live_start() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "window-end-zero-area",
        800,
        320,
        "zero area window-end fixture\n",
        80,
    );
    eval.eval_form(Value::list(vec![
        Value::symbol("set-window-start"),
        Value::make_window(window_id.0),
        Value::fixnum(25),
    ]))
    .expect("set exact live start");
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .find_window_mut(window_id)
        .expect("window")
        .set_bounds(neovm_core::window::Rect::new(0.0, 0.0, 0.0, 0.0));

    assert_eq!(
        eval.eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::T,
        ]))
        .expect("zero-area exact query")
        .as_fixnum(),
        Some(25),
        "a coherent Ready query always owns an end, even when no matrix row can be produced"
    );
}

#[test]
fn inactive_echo_layout_preserves_live_minibuffer_positions_and_query_source() {
    let (mut eval, _buffer_id, frame_id, _window_id) = initialized_redisplay_test_frame(
        "inactive-echo-source",
        800,
        320,
        "inactive echo source fixture\n",
        80,
    );
    let minibuffer_window = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.minibuffer_window)
        .expect("minibuffer window");
    // The low-level frame fixture initially gives its ordinary and minibuffer
    // windows the same buffer.  Production startup installs a distinct
    // minibuffer buffer; reproduce that ownership boundary here so the local
    // hook below cannot be observed by the ordinary root window.
    let minibuffer_buffer = eval
        .buffer_manager_view_mut()
        .create_buffer(" *inactive echo live minibuffer*");
    eval.eval_form(Value::list(vec![
        Value::symbol("set-window-buffer"),
        Value::make_window(minibuffer_window.0),
        Value::make_buffer(minibuffer_buffer),
    ]))
    .expect("install distinct live minibuffer buffer");
    eval.buffer_manager_view_mut()
        .insert_into_buffer(minibuffer_buffer, &"live minibuffer text\n".repeat(20))
        .expect("live minibuffer buffer");
    eval.set_current_message(Some(neovm_core::heap_types::LispString::from_utf8("x\n")));
    assert!(
        eval.has_current_message(),
        "fixture must select the transient echo source"
    );

    eval.set_variable(
        "neomacs-inactive-minibuffer-window",
        Value::make_window(minibuffer_window.0),
    );
    eval.eval_str(
        "(progn
           (setq neomacs-inactive-echo-hook-count 0)
           (setq neomacs-inactive-echo-original-buffer (current-buffer))
           (set-buffer (window-buffer neomacs-inactive-minibuffer-window))
           (set (make-local-variable 'window-scroll-functions)
                (list
                 (lambda (_window _start)
                   (setq neomacs-inactive-echo-hook-count
                         (1+ neomacs-inactive-echo-hook-count)))))
           (set-buffer neomacs-inactive-echo-original-buffer))",
    )
    .expect("install inactive-minibuffer hook probe");
    let _ = eval.publish_redisplay_window_start(
        frame_id,
        minibuffer_window,
        neovm_core::buffer::LispCharPos1::new(20),
    );
    assert_eq!(
        eval.eval_form(Value::list(vec![
            Value::symbol("window-start"),
            Value::make_window(minibuffer_window.0),
        ]))
        .expect("initial live minibuffer start")
        .as_fixnum(),
        Some(20),
        "the test must establish a non-echo live start before redisplay"
    );

    let redisplay = super::super::frame_layout::layout_frame_display_state(
        &mut eval,
        frame_id,
        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
    )
    .expect("render inactive echo source");
    let _ = redisplay.discard(&mut eval);
    assert_eq!(
        eval.eval_form(Value::list(vec![
            Value::symbol("window-start"),
            Value::make_window(minibuffer_window.0),
        ]))
        .expect("live minibuffer start")
        .as_fixnum(),
        Some(20),
        "GNU with_echo_area_buffer restores the live minibuffer start"
    );
    assert_eq!(
        eval.eval_str("neomacs-inactive-echo-hook-count")
            .expect("inactive echo hook count")
            .as_fixnum(),
        Some(0),
        "display_echo_area_1 does not enter redisplay_window's scroll hook"
    );
    assert!(
        eval.eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(minibuffer_window.0),
            Value::T,
        ]))
        .expect("live minibuffer query")
        .as_fixnum()
        .is_some_and(|end| end >= 20),
        "Fwindow_end must walk the live minibuffer buffer, not the temporary echo source"
    );
}

#[test]
fn synchronous_window_end_uses_the_final_source_buffer_identity() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "window-end-buffer-switch",
        800,
        320,
        "old source buffer has many rows\n",
        300,
    );
    eval.eval_str(
        "(progn
           (setq neomacs-window-end-fontify-count 0)
           (setq neomacs-window-end-target-buffer
                 (get-buffer-create \" *window-end-new-source*\"))
           (setq neomacs-window-end-original-buffer (current-buffer))
           (set-buffer neomacs-window-end-target-buffer)
           (erase-buffer)
           (insert \"x\\n\")
           (set-buffer neomacs-window-end-original-buffer)
           (setq neomacs-window-end-switch-fontifier
                 (lambda (start)
                   (setq neomacs-window-end-fontify-count
                         (1+ neomacs-window-end-fontify-count))
                   (if (= neomacs-window-end-fontify-count 1)
                       (set-window-buffer
                        (selected-window)
                        neomacs-window-end-target-buffer))
                   (put-text-property
                    start (min (point-max) (+ start 10000)) 'fontified t)))
           (setq fontification-functions
                 (list neomacs-window-end-switch-fontifier))
           (set-buffer neomacs-window-end-target-buffer)
           (setq fontification-functions
                 (list neomacs-window-end-switch-fontifier))
           (set-buffer neomacs-window-end-original-buffer))",
    )
    .expect("install source-switching fontifier");
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .and_then(|frame| frame.find_window_mut(window_id))
        .expect("query window")
        .invalidate_window_end();

    let end = eval
        .eval_form(Value::list(vec![
            Value::symbol("window-end"),
            Value::make_window(window_id.0),
            Value::T,
        ]))
        .expect("window-end after source-buffer switch")
        .as_fixnum()
        .expect("absolute end position");
    assert!(
        (1..=3).contains(&end),
        "the query end must be decoded against the final two-character buffer, not the old buffer Z: {end}"
    );
    assert!(
        eval.eval_str("neomacs-window-end-fontify-count")
            .expect("fontification count")
            .as_fixnum()
            .is_some_and(|count| count >= 2),
        "the query must reject the old source and rerun against the replacement"
    );
}

/// R2 bounce B2: a Lisp callback that re-enters redisplay while an idle
/// synchronous layout query holds the presentation engine must not panic. The
/// query (`window-end` UPDATE) runs fontification with the engine slot
/// borrowed; `(redisplay t)` / `(redisplay)` from that callback reach
/// `take_engine` and `redisplaying_p`, which must treat a borrowed slot as
/// "redisplaying" (GNU's nested redisplay is a no-op), not hit a RefCell
/// borrow panic.
#[test]
fn redisplay_from_a_fontifier_inside_a_window_end_query_does_not_panic() {
    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "query-reentrant-redisplay",
        800,
        320,
        "query reentrant redisplay fixture\n",
        80,
    );
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.visibility = FrameVisibility::Visible;
    }
    super::super::frame_layout::install_frame_snapshot_fn(&mut eval);
    eval.redisplay_fn = Some(neovm_core::emacs_core::eval::redisplay_painting(
        move |eval| {
            if let Some(prepared) = super::super::frame_layout::layout_frame_display_state(
                eval,
                frame_id,
                super::super::frame_layout::FrameLayoutPurpose::Redisplay,
            ) {
                let _ = prepared
                    .activate(eval)
                    .expect("activate frontend redisplay");
            }
        },
    ));
    eval.eval_str("(setq inhibit-redisplay nil)")
        .expect("permit redisplay");
    eval.eval_str("(redisplay t)")
        .expect("warm the real frontend presentation");
    eval.eval_str(
        r#"(progn
             (setq rr-once nil rr-result 'not-called)
             (set (make-local-variable 'fontification-functions)
                  (list (lambda (_start)
                          (if rr-once nil
                            (setq rr-once t)
                            (put-text-property (point-min) (point-max) 'fontified t)
                            (let ((inhibit-redisplay nil))
                              (setq rr-result
                                    (condition-case err
                                        (list 'ok (redisplay t) (redisplay))
                                      (error (list 'error (error-message-string err))))))))))
             (goto-char (point-max))
             (insert "stale query\n")
             (goto-char (point-min))
             (put-text-property (point-min) (point-max) 'fontified nil))"#,
    )
    .expect("arm a once-only re-entrant redisplay from a fontification callback");
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .and_then(|frame| frame.find_window_mut(window_id))
        .expect("query window")
        .invalidate_window_end();
    let witness = eval
        .eval_str(
            r#"(progn
                 (setq rr-end (catch 'top-level
                                (condition-case nil (window-end nil t) (error nil))))
                 (list rr-once rr-result rr-end))"#,
        )
        .expect("the query and its re-entrant redisplay complete without a panic");
    let witness = print_value_with_eval(&eval, &witness);
    assert!(
        witness.starts_with("(t (ok ") && witness.ends_with(" nil)"),
        "the fontifier ran, both nested redisplays returned, and GNU dsafe_call1 aborted via top-level: {witness}"
    );
}

#[test]
fn synchronous_window_end_fontification_message_reenters_geometry_preparation() {
    use neovm_core::emacs_core::eval::data::window_layout_query::WindowLayoutQueryAdapter;
    use std::cell::Cell;

    let (mut eval, _buffer_id, frame_id, window_id) = initialized_redisplay_test_frame(
        "query-fontification-message",
        800,
        320,
        "query fontification message fixture\n",
        80,
    );
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.visibility = FrameVisibility::Visible;
        assert!(!frame.initial);
    }
    assert!(!eval.noninteractive());
    super::super::frame_layout::install_frame_snapshot_fn(&mut eval);
    eval.redisplay_fn = Some(neovm_core::emacs_core::eval::redisplay_painting(
        move |eval| {
            if let Some(prepared) = super::super::frame_layout::layout_frame_display_state(
                eval,
                frame_id,
                super::super::frame_layout::FrameLayoutPurpose::Redisplay,
            ) {
                let _ = prepared
                    .activate(eval)
                    .expect("activate frontend redisplay");
            }
        },
    ));
    eval.eval_str(
        "(setq inhibit-redisplay nil inhibit-message nil
               set-message-function nil clear-message-function nil)",
    )
    .expect("permit interactive echo geometry preparation");
    eval.eval_str("(redisplay t)")
        .expect("warm the real frontend presentation before installing the fontifier");
    let mini_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .minibuffer_window
        .expect("graphical frame has a minibuffer window");
    let mini_height_before = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(mini_window))
        .expect("committed minibuffer window")
        .bounds()
        .height;

    // Forward both real frontend callbacks. Positive counts distinguish this
    // path from an unavailable adapter or a message suppressed before sizing.
    let preparations = Rc::new(Cell::new(0usize));
    let observed_preparations = preparations.clone();
    let mut canonical_prepare = eval
        .redisplay_prepare_fn
        .take()
        .expect("the frontend must install its geometry preparer");
    eval.redisplay_prepare_fn = Some(Box::new(move |eval, request| {
        observed_preparations.set(observed_preparations.get() + 1);
        canonical_prepare(eval, request)
    }));
    let mut take = eval.take_window_layout_query();
    let original = take.take_previous();
    take.put_previous(WindowLayoutQueryAdapter::Unavailable);
    eval.restore_window_layout_query(take);
    let WindowLayoutQueryAdapter::Reentrant {
        callback: canonical_query,
        active_depth: 0,
    } = original
    else {
        panic!("the real frontend layout-query adapter must be installed");
    };
    let queries = Rc::new(Cell::new(0usize));
    let observed_queries = queries.clone();
    eval.install_reentrant_window_layout_query_handler(move |eval, frame, window, scope| {
        observed_queries.set(observed_queries.get() + 1);
        canonical_query(eval, frame, window, scope)
    })
    .expect("wrap the canonical query without replacing its geometry");

    // This bare Context has no subr.el macros. Use the primitive expansion
    // of `unless` so a missing macro cannot abort the callback before message.
    eval.eval_str(
        r#"(progn
             (setq qf-once nil qf-calls 0 qf-message 'not-called qf-query-error nil)
             (set (make-local-variable 'fontification-functions)
                  (list (lambda (_start)
                          (setq qf-calls (1+ qf-calls))
                          (if qf-once nil
                            (setq qf-once t)
                            (put-text-property (point-min) (point-max) 'fontified t)
                            (let ((inhibit-redisplay nil))
                              (setq qf-message
                                    (condition-case err
                                        (list 'ok (message "query fontify"))
                                      (error (list 'error (error-message-string err))))))))))
             (goto-char (point-max))
             (insert "stale query\n")
             (goto-char (point-min))
             (put-text-property (point-min) (point-max) 'fontified nil))"#,
    )
    .expect("arm a once-only message from a real fontification callback");
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .and_then(|frame| frame.find_window_mut(window_id))
        .expect("query window")
        .invalidate_window_end();
    let witness = eval
        .eval_str(
            r#"(progn
                 (setq qf-end
                       (condition-case err
                           (window-end nil t)
                         (error (setq qf-query-error (error-message-string err)) nil)))
                 (list qf-once (> qf-calls 0) qf-message
                       (integerp qf-end) qf-query-error (current-message)))"#,
        )
        .expect("capture message and outer query errors before fontification demotes them");
    let witness = print_value_with_eval(&eval, &witness);
    let mini_height_after = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(mini_window))
        .expect("minibuffer survives the query callback")
        .bounds()
        .height;
    assert_eq!(
        mini_height_after, mini_height_before,
        "same-height message must retain committed mini geometry: {witness}"
    );
    assert!(queries.get() > 0, "the real query must run: {witness}");
    assert!(
        eval.eval_str("(and qf-once (> qf-calls 0))")
            .expect("fontification callback witness")
            .is_truthy(),
        "the query must invoke the fontifier: {witness}"
    );
    assert!(
        preparations.get() > 0,
        "the message must enter the real geometry preparer: {witness}"
    );
    // Attested GNU 31.1 accepts this same-height message while its stack-local
    // window-end iterator runs. Capture the result inside the fontifier so
    // later safe-call error demotion cannot conceal a Lisp-visible failure.
    assert!(
        eval.eval_str(
            r#"(and (equal qf-message '(ok "query fontify"))
                    (integerp qf-end) (null qf-query-error)
                    (<= (point-min) qf-end) (<= qf-end (point-max)))"#,
        )
        .expect("inspect the captured callback and query results")
        .is_truthy(),
        "message-time geometry preparation must complete during the synchronous query: {witness}"
    );
}

/// Issue #1144: nested synchronous layout queries (depth 1 inside an outer
/// query, depth 2 inside redisplay -> mode-line `:eval` -> query -> fontifier),
/// exhausting mutating fontifiers during `window-text-pixel-size` / `window-end`,
/// and sibling window splits during `pos-visible-in-window-p` mode-line `:eval`
/// must all return coherent GNU-compatible results without signalling
/// `"Window layout query reentered an active layout callback"` or
/// `"Window layout query did not converge"`.
#[test]
fn issue_1144_reentrant_and_exhausting_layout_queries_match_gnu() {
    let (mut eval, _buffer_id, frame_id, _window_id) = initialized_redisplay_test_frame(
        "issue-1144-repro",
        800,
        320,
        "line one\nline two\nline three\n",
        80,
    );
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.visibility = FrameVisibility::Visible;
        assert!(!frame.initial);
    }
    eval.redisplay_fn = Some(neovm_core::emacs_core::eval::redisplay_painting(
        move |eval| {
            if let Some(prepared) = super::super::frame_layout::layout_frame_display_state(
                eval,
                frame_id,
                super::super::frame_layout::FrameLayoutPurpose::Redisplay,
            ) {
                let _ = prepared
                    .activate(eval)
                    .expect("activate frontend redisplay");
            }
        },
    ));
    eval.eval_str("(progn (setq inhibit-redisplay nil) (redisplay t))")
        .expect("warm initial presentation");

    // 1. Depth-1 reentrancy: outer (window-end nil t) -> fontification-functions
    //    calls (pos-visible-in-window-p), (window-end nil t), (window-text-pixel-size).
    let case1a = eval
        .eval_str(
            r#"(progn
                 (setq i1144-inner nil)
                 (set (make-local-variable 'fontification-functions)
                      (list (lambda (_start)
                              (put-text-property (point-min) (point-max) 'fontified t)
                              (setq i1144-inner
                                    (list
                                     (condition-case err (list 'vis (pos-visible-in-window-p (point)))
                                       (error (list 'vis-err (error-message-string err))))
                                     (condition-case err (list 'end (integerp (window-end nil t)))
                                       (error (list 'end-err (error-message-string err))))
                                     (condition-case err
                                         (let ((sz (window-text-pixel-size)))
                                           (list 'sz (consp sz) (> (car sz) 0) (> (cdr sz) 0)))
                                       (error (list 'sz-err (error-message-string err))))))
                              nil)))
                 (save-excursion (goto-char (point-max)) (insert "dirty\n"))
                 (put-text-property (point-min) (point-max) 'fontified nil)
                 (list (integerp (window-end nil t)) i1144-inner))"#,
        )
        .expect("depth-1 reentrant query must succeed");
    assert_eq!(
        print_value_with_eval(&eval, &case1a),
        "(t ((vis t) (end t) (sz t t t)))"
    );

    // 2. Depth-2 reentrancy: outer (redisplay t) holds primary engine ->
    //    mode-line :eval calls (window-end nil t) [pooled query engine #1] ->
    //    fontification-functions calls (window-end nil t) & (pos-visible-in-window-p)
    //    [pooled query engine #2].
    let case1b = eval
        .eval_str(
            r#"(progn
                 (setq i1144-ml-ran nil i1144-d2 nil)
                 (set (make-local-variable 'fontification-functions)
                      (list (lambda (_start)
                              (put-text-property (point-min) (point-max) 'fontified t)
                              (setq i1144-d2
                                    (list
                                     (condition-case err (list 'vis (pos-visible-in-window-p (point)))
                                       (error (list 'vis-err (error-message-string err))))
                                     (condition-case err (list 'end (integerp (window-end nil t)))
                                       (error (list 'end-err (error-message-string err))))))
                              nil)))
                 (set (make-local-variable 'mode-line-format)
                      (list '(:eval (progn
                                      (if i1144-ml-ran nil
                                        (setq i1144-ml-ran t)
                                        (save-excursion (goto-char (point-max)) (insert "ml\n"))
                                        (put-text-property (point-min) (point-max) 'fontified nil)
                                        (window-end nil t))
                                      "ML"))))
                 (redisplay t)
                 (list i1144-ml-ran i1144-d2))"#,
        )
        .expect("depth-2 reentrant query inside redisplay must succeed");
    assert_eq!(
        print_value_with_eval(&eval, &case1b),
        "(t ((vis t) (end t)))"
    );

    // 3. Exhausting mutating fontifier during window-text-pixel-size & window-end.
    let case2 = eval
        .eval_str(
            r#"(progn
                 (set (make-local-variable 'mode-line-format) nil)
                 (setq i1144-mut-calls 0)
                 (set (make-local-variable 'fontification-functions)
                      (list (lambda (_start)
                              (setq i1144-mut-calls (1+ i1144-mut-calls))
                              (if (<= i1144-mut-calls 30)
                                  (save-excursion
                                    (goto-char (point-max))
                                    (insert (format "[%d]" i1144-mut-calls))))
                              nil)))
                 (put-text-property (point-min) (point-max) 'fontified nil)
                 (let ((sz (window-text-pixel-size))
                       (we (window-end nil t)))
                   (list (consp sz) (> (car sz) 0) (> (cdr sz) 0) (integerp we))))"#,
        )
        .expect("exhausting fontifier must converge via ExhaustionSnapshot");
    assert_eq!(print_value_with_eval(&eval, &case2), "(t t t t)");

    // 4. Mode-line :eval splitting a sibling window during pos-visible-in-window-p.
    let case3 = eval
        .eval_str(
            r#"(progn
                 (set (make-local-variable 'fontification-functions) nil)
                 (setq i1144-did-split nil)
                 (set (make-local-variable 'mode-line-format)
                      (list '(:eval (progn
                                      (if i1144-did-split nil
                                        (setq i1144-did-split t)
                                        (split-window-internal (selected-window) nil nil nil))
                                      "ML"))))
                 (list i1144-did-split (pos-visible-in-window-p (point)) i1144-did-split))"#,
        )
        .expect("mode-line sibling split during pos-visible-in-window-p must succeed");
    assert_eq!(print_value_with_eval(&eval, &case3), "(nil t t)");
}

fn test_image_catalog(
    cmd_tx: &neomacs_display_runtime::thread_comm::RenderCommandSender,
    image_metadata: SharedImageRenderState,
) -> Rc<AsyncImageCatalog> {
    Rc::new(AsyncImageCatalog::new(
        cmd_tx.clone(),
        None,
        image_metadata,
        None,
        neomacs_display_runtime::render_thread::ImageDecoder::new().client(),
    ))
}

#[test]
fn image_catalog_reports_renderer_owned_cache_bytes() {
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let image_state = Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
    let catalog = test_image_catalog(&cmd_tx, Arc::clone(&image_state));

    image_state.publish_cache_usage(neomacs_display_protocol::ImageCacheUsage::new(4_096, 768));

    assert_eq!(catalog.cached_size_bytes(), 4_864);
}

/// A full command channel must not let the usage acknowledgement overtake the
/// wholesale clear it is supposed to observe: invalidation commands take the
/// ordered (never deferred) path, so the read after clear-all is post-clear.
#[test]
fn clear_image_cache_usage_read_stays_post_clear_with_a_full_command_channel() {
    use neomacs_display_protocol::{ImageCacheUsage, ImageId};
    use neomacs_display_runtime::thread_comm::RenderCommandSender;
    use neovm_core::emacs_core::image_catalog::ImageInvalidation;

    let (cmd_tx, cmd_rx) =
        RenderCommandSender::bounded(std::num::NonZeroUsize::new(1).expect("non-zero capacity"));
    let image_state = Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
    image_state.mark_renderer_ready();
    let catalog = test_image_catalog(&cmd_tx, Arc::clone(&image_state));
    image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));

    // Fill the single slot: the clearance below cannot be queued immediately
    // and must wait for room instead of taking the decoder deferral path.
    cmd_tx
        .send(RenderCommand::Asset(AssetCommand::ImageRetire {
            image: ImageId::new(9_999),
        }))
        .expect("pre-fill the command channel");

    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let order_for_thread = Arc::clone(&order);
    let state_for_thread = Arc::clone(&image_state);
    let drainer = std::thread::spawn(move || {
        // Let the invalidation observe the channel full, then drain in order.
        std::thread::sleep(std::time::Duration::from_millis(20));
        while let Ok(command) = cmd_rx.recv_timeout(std::time::Duration::from_millis(500)) {
            match command {
                RenderCommand::Asset(AssetCommand::ClearImageCache { .. }) => {
                    order_for_thread.lock().expect("order lock").push("clear");
                    state_for_thread.publish_cache_usage(ImageCacheUsage::default());
                }
                RenderCommand::Asset(AssetCommand::PublishImageCacheUsage { ack }) => {
                    order_for_thread.lock().expect("order lock").push("publish");
                    let _ = ack.try_send(());
                    break;
                }
                _ => {}
            }
        }
    });

    let _ = catalog.invalidate(ImageInvalidation::All {
        cleared_after_presentation: 0,
    });
    assert_eq!(
        catalog.cached_size_bytes(),
        0,
        "the read after clear-all must be post-clear even when the channel was full"
    );
    drainer.join().expect("fake render thread");
    assert_eq!(
        *order.lock().expect("order lock"),
        vec!["clear", "publish"],
        "the publish must be processed after the wholesale clear"
    );
}

/// A render thread that stalls past the old bounded ordering wait must not
/// leak a pre-clear cache size.  GNU frees the cache on the caller's thread,
/// so `clear-image-cache` followed by `image-cache-size` is 0 even when the
/// renderer is slow; the read has to wait for the clear it issued to be
/// executed and answer from that committed state.
#[test]
fn clear_image_cache_read_waits_out_a_stalled_render_thread() {
    use neomacs_display_protocol::{ImageCacheUsage, ImageId};
    use neomacs_display_runtime::thread_comm::RenderCommandSender;
    use neovm_core::emacs_core::image_catalog::ImageInvalidation;

    let (cmd_tx, cmd_rx) =
        RenderCommandSender::bounded(std::num::NonZeroUsize::new(1).expect("non-zero capacity"));
    let image_state = Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
    image_state.mark_renderer_ready();
    let catalog = test_image_catalog(&cmd_tx, Arc::clone(&image_state));
    image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));
    cmd_tx
        .send(RenderCommand::Asset(AssetCommand::ImageRetire {
            image: ImageId::new(9_999),
        }))
        .expect("pre-fill the command channel");

    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let order_for_thread = Arc::clone(&order);
    let state_for_thread = Arc::clone(&image_state);
    let drainer = std::thread::spawn(move || {
        // Stall well past the old bounded ordering wait; a read that answers
        // from the stale snapshot instead of waiting shows up as 4096.
        std::thread::sleep(std::time::Duration::from_millis(250));
        while let Ok(command) = cmd_rx.recv_timeout(std::time::Duration::from_secs(2)) {
            match command {
                RenderCommand::Asset(AssetCommand::ClearImageCache { .. }) => {
                    order_for_thread.lock().expect("order lock").push("clear");
                    state_for_thread.publish_cache_usage(ImageCacheUsage::default());
                }
                RenderCommand::Asset(AssetCommand::PublishImageCacheUsage { ack }) => {
                    order_for_thread.lock().expect("order lock").push("publish");
                    let _ = ack.try_send(());
                    break;
                }
                _ => {}
            }
        }
    });

    let _ = catalog.invalidate(ImageInvalidation::All {
        cleared_after_presentation: 0,
    });
    assert_eq!(
        catalog.cached_size_bytes(),
        0,
        "a read after clear-all must be post-clear even when the render thread stalls past the old bound"
    );
    drainer.join().expect("fake render thread");
    assert_eq!(
        *order.lock().expect("order lock"),
        vec!["clear", "publish"],
        "the publish must be processed after the wholesale clear"
    );
}

/// Early init: `clear-image-cache` then `image-cache-size` before the
/// renderer has a GPU. The renderer owns no image bytes yet, so the read must
/// answer from the catalog's own post-clear accounting instead of waiting for
/// a publish from a renderer that is itself waiting on first-frame readiness.
#[test]
fn clear_image_cache_read_before_gpu_startup_does_not_wait_for_the_renderer() {
    use neomacs_display_protocol::ImageCacheUsage;
    use neomacs_display_runtime::thread_comm::RenderCommandSender;
    use neovm_core::emacs_core::image_catalog::ImageInvalidation;

    let (cmd_tx, cmd_rx) = RenderCommandSender::unbounded();
    let image_state = Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
    // A pre-clear total from the stale snapshot must not leak out while the
    // renderer has no GPU.
    image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let state_for_catalog = Arc::clone(&image_state);
    let sender_for_catalog = cmd_tx.clone();
    let reader = std::thread::spawn(move || {
        let catalog = test_image_catalog(&sender_for_catalog, state_for_catalog);
        let _ = catalog.invalidate(ImageInvalidation::All {
            cleared_after_presentation: 0,
        });
        let _ = done_tx.send(catalog.cached_size_bytes());
    });
    // Nobody drains `cmd_rx`: before the GPU exists the read must not wait on
    // a renderer answer that cannot come.
    let result = done_rx.recv_timeout(std::time::Duration::from_secs(2));
    assert_eq!(
        result,
        Ok(0),
        "a cache read before GPU startup must not wait for the renderer"
    );
    drop(cmd_rx);
    drop(reader);
}

/// A renderer that exits with the usage acknowledgement still queued must not
/// leave the evaluator blocked forever: crossbeam retains a buffered command
/// while the evaluator's sender clones live, so the ack sender would never
/// drop. The read must stop on the renderer-exit signal and answer with the
/// known post-clear total, never the pre-clear snapshot.
#[test]
fn clear_image_cache_read_stops_when_the_renderer_exits_with_the_ack_queued() {
    use neomacs_display_protocol::ImageCacheUsage;
    use neomacs_display_runtime::thread_comm::RenderCommandSender;
    use neovm_core::emacs_core::image_catalog::ImageInvalidation;

    // The production channel is the bounded array flavor; that is the flavor
    // whose buffered messages survive a receiver drop while sender clones
    // remain.
    let (cmd_tx, cmd_rx) =
        RenderCommandSender::bounded(std::num::NonZeroUsize::new(64).expect("non-zero capacity"));
    let image_state = Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
    image_state.mark_renderer_ready();
    image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let state_for_catalog = Arc::clone(&image_state);
    let sender_for_catalog = cmd_tx.clone();
    let reader = std::thread::spawn(move || {
        let catalog = test_image_catalog(&sender_for_catalog, state_for_catalog);
        let _ = catalog.invalidate(ImageInvalidation::All {
            cleared_after_presentation: 0,
        });
        let _ = done_tx.send(catalog.cached_size_bytes());
    });
    // Wait until the read has queued the clear and its publish.
    for _ in 0..400 {
        if cmd_rx.len() >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        cmd_rx.len() >= 2,
        "the read did not queue its publish behind the clear"
    );
    // The renderer exits without answering and its receiver goes away; the
    // evaluator's sender clone (inside the catalog) keeps the queued ack
    // alive, which is exactly the hang this row pins.
    image_state.mark_renderer_exited();
    drop(cmd_rx);

    let result = done_rx.recv_timeout(std::time::Duration::from_secs(2));
    assert_eq!(
        result,
        Ok(0),
        "a cache read must stop when the renderer exits with its ack queued"
    );
    drop(reader);
}

/// Named Invariant-7 exception: a PARTIAL invalidation (here an animation
/// retire) followed by renderer exit. The post-invalidation total exists only
/// in the renderer's published accounting, so without the renderer the
/// catalog returns the last published total -- never a fabricated zero --
/// and keeps the pending flag for a later retry once the renderer can answer.
#[test]
fn partial_invalidation_read_on_renderer_exit_is_a_named_invariant_7_exception() {
    use neomacs_display_protocol::ImageCacheUsage;
    use neomacs_display_runtime::thread_comm::RenderCommandSender;

    let (cmd_tx, cmd_rx) =
        RenderCommandSender::bounded(std::num::NonZeroUsize::new(64).expect("non-zero capacity"));
    let image_state = Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
    image_state.mark_renderer_ready();
    image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));

    let (queued_tx, queued_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let state_for_catalog = Arc::clone(&image_state);
    let sender_for_catalog = cmd_tx.clone();
    let reader = std::thread::spawn(move || {
        let catalog = test_image_catalog(&sender_for_catalog, state_for_catalog);
        // A real animation sequence must exist for `invalidate_animation` to
        // admit a retire; a headerless data source registers one without
        // needing the renderer.
        let request = ImageResolveRequest {
            font: neomacs_display_protocol::ImageFontContext::Standalone,
            spec: test_image_spec_identity("invariant-7"),
            source: ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::new(
                b"not an image".to_vec(),
            ))),
            identity: test_file_image_identity("invariant-7"),
            size: ImageSizeSpec::new(AxisSize::AtMost(50), AxisSize::AtMost(50)),
            rotation: ImageRotation::None,
            colors: ImageColorContext::default(),
            color_symbols: Default::default(),
            platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            mask: Default::default(),
            frame: ImageFrameIndex::new(3),
            animation: ImageAnimationPolicy::disabled(),
            realization: Default::default(),
            failed_extent: Default::default(),
            file_plan: None,
            encoded_base_uri: None,
        };
        let _ = unbounded_lookup(&catalog, request);
        let _ = catalog.invalidate_animation(ImageAnimationInvalidation::All);
        let _ = queued_tx.send(());
        let _ = done_tx.send(catalog.cached_size_bytes());
    });
    queued_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the retire was admitted");
    // Give the read time to queue its publish behind the retire: on the
    // pre-fix product that is the command whose ack can never arrive.
    std::thread::sleep(std::time::Duration::from_millis(100));
    image_state.mark_renderer_exited();
    drop(cmd_rx);

    let result = done_rx.recv_timeout(std::time::Duration::from_secs(2));
    assert_eq!(
        result,
        Ok(4_096),
        "a partial invalidation read on renderer exit must return the last published total"
    );
    drop(reader);
}

/// Clear, then a source that never becomes drawable, then the renderer exits:
/// GNU charges nothing for a non-drawable source, so the clear's known zero
/// stands. A post-clear load that actually becomes READY is the separate
/// evaluator-ledger case and must invalidate the zero.
#[test]
fn clear_then_failed_load_then_renderer_exit_is_zero() {
    use neomacs_display_protocol::ImageCacheUsage;
    use neomacs_display_runtime::thread_comm::RenderCommandSender;
    use neovm_core::emacs_core::image_catalog::ImageInvalidation;

    let (cmd_tx, cmd_rx) =
        RenderCommandSender::bounded(std::num::NonZeroUsize::new(64).expect("non-zero capacity"));
    let image_state = Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
    image_state.mark_renderer_ready();
    image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));

    let (queued_tx, queued_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let state_for_catalog = Arc::clone(&image_state);
    let sender_for_catalog = cmd_tx.clone();
    let reader = std::thread::spawn(move || {
        let catalog = test_image_catalog(&sender_for_catalog, state_for_catalog);
        let _ = catalog.invalidate(ImageInvalidation::All {
            cleared_after_presentation: 0,
        });
        let request = ImageResolveRequest {
            font: neomacs_display_protocol::ImageFontContext::Standalone,
            spec: test_image_spec_identity("after-clear-load"),
            source: ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::new(
                b"not an image".to_vec(),
            ))),
            identity: test_file_image_identity("after-clear-load"),
            size: ImageSizeSpec::new(AxisSize::AtMost(50), AxisSize::AtMost(50)),
            rotation: ImageRotation::None,
            colors: ImageColorContext::default(),
            color_symbols: Default::default(),
            platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            mask: Default::default(),
            frame: ImageFrameIndex::new(3),
            animation: ImageAnimationPolicy::disabled(),
            realization: Default::default(),
            failed_extent: Default::default(),
            file_plan: None,
            encoded_base_uri: None,
        };
        let _ = unbounded_lookup(&catalog, request);
        let _ = queued_tx.send(());
        let _ = done_tx.send(catalog.cached_size_bytes());
    });
    queued_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the clear and load were admitted");
    std::thread::sleep(std::time::Duration::from_millis(100));
    image_state.mark_renderer_exited();
    drop(cmd_rx);

    let result = done_rx.recv_timeout(std::time::Duration::from_secs(2));
    assert_eq!(
        result,
        Ok(0),
        "a non-drawable load after a clear charges nothing in GNU, so the clear's zero stands"
    );
    drop(reader);
}

/// A whole-cache clear issued after the renderer exited: the renderer-owned
/// cache is gone with the renderer, so the known post-clear zero is the answer,
/// never the last pre-clear total.
#[test]
fn clear_after_renderer_exit_reports_the_known_post_clear_zero() {
    use neomacs_display_protocol::ImageCacheUsage;
    use neomacs_display_runtime::thread_comm::RenderCommandSender;
    use neovm_core::emacs_core::image_catalog::ImageInvalidation;

    let (cmd_tx, cmd_rx) =
        RenderCommandSender::bounded(std::num::NonZeroUsize::new(64).expect("non-zero capacity"));
    let image_state = Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
    image_state.mark_renderer_ready();
    image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));
    let catalog = test_image_catalog(&cmd_tx, Arc::clone(&image_state));
    image_state.mark_renderer_exited();
    drop(cmd_rx);

    let _ = catalog.invalidate(ImageInvalidation::All {
        cleared_after_presentation: 0,
    });
    assert_eq!(
        catalog.cached_size_bytes(),
        0,
        "a clear issued after renderer exit must report the known zero, not the stale total"
    );
}

/// A load admitted after a whole-cache clear that becomes READY charges bytes,
/// so it must invalidate the clear's known zero. The renderer-gone path that
/// would otherwise answer 0 must instead fall back to the last published
/// total. `clear_then_failed_load_then_renderer_exit_is_zero` pins the
/// complementary non-drawable case: there the zero stands.
#[test]
fn post_clear_ready_load_invalidates_the_known_zero() {
    use neomacs_display_protocol::ImageCacheUsage;
    use neomacs_display_runtime::thread_comm::RenderCommandSender;
    use neovm_core::emacs_core::image_catalog::ImageInvalidation;

    // Control: a clear alone keeps the known zero even with the renderer gone.
    {
        let (cmd_tx, cmd_rx) =
            RenderCommandSender::bounded(std::num::NonZeroUsize::new(64).expect("capacity"));
        let image_state =
            Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
        image_state.mark_renderer_ready();
        image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));
        let catalog = test_image_catalog(&cmd_tx, Arc::clone(&image_state));
        let _ = catalog.invalidate(ImageInvalidation::All {
            cleared_after_presentation: 0,
        });
        image_state.mark_renderer_exited();
        drop(cmd_rx);
        assert_eq!(
            catalog.cached_size_bytes(),
            0,
            "control: a clear with no later ready load is the known zero"
        );
    }

    let (cmd_tx, cmd_rx) =
        RenderCommandSender::bounded(std::num::NonZeroUsize::new(64).expect("capacity"));
    let image_state = Arc::new(neomacs_display_runtime::render_thread::ImageRenderState::default());
    image_state.mark_renderer_ready();
    image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));
    let catalog = test_image_catalog(&cmd_tx, Arc::clone(&image_state));

    let _ = catalog.invalidate(ImageInvalidation::All {
        cleared_after_presentation: 0,
    });
    let request = ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: test_image_spec_identity("after-clear-ready"),
        source: ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::new(
            b"not an image".to_vec(),
        ))),
        identity: test_file_image_identity("after-clear-ready"),
        size: ImageSizeSpec::new(AxisSize::AtMost(50), AxisSize::AtMost(50)),
        rotation: ImageRotation::None,
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        frame: ImageFrameIndex::new(3),
        animation: ImageAnimationPolicy::disabled(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    };
    let ImageLookup::Pending(pending) = unbounded_lookup(&catalog, request.clone()) else {
        panic!("headerless source lookup should be pending");
    };
    image_state.publish_terminal(
        pending.load(),
        ImageDecodeTerminal::Ready(ResolvedImageMetadata::layout_is_image_pixels(
            25,
            50,
            0x12_34_56,
            false,
            Default::default(),
        )),
    );
    let ImageLookup::Ready(_) = unbounded_lookup(&catalog, request) else {
        panic!("the post-clear load should be ready");
    };
    // The renderer's published total now includes the post-clear image.
    image_state.publish_cache_usage(ImageCacheUsage::new(4_096, 0));
    image_state.mark_renderer_exited();
    drop(cmd_rx);

    assert_eq!(
        catalog.cached_size_bytes(),
        4_096,
        "a post-clear READY load invalidates the known zero; the read must use the published total"
    );
}

#[test]
fn runtime_mode_binary_names_match_gnu_shaped_roles() {
    assert_eq!(RuntimeMode::Raw.binary_name(), "neomacs-temacs");
    assert_eq!(RuntimeMode::BootstrapUse.binary_name(), "bootstrap-neomacs");
    assert_eq!(RuntimeMode::FinalRun.binary_name(), "neomacs");
}

#[test]
fn runtime_mode_comes_from_invoked_program_name() {
    assert_eq!(
        runtime_mode_from_program_name("/tmp/neomacs-temacs"),
        RuntimeMode::Raw
    );
    assert_eq!(
        runtime_mode_from_program_name("target/debug/bootstrap-neomacs"),
        RuntimeMode::BootstrapUse
    );
    assert_eq!(
        runtime_mode_from_program_name("target/debug/neomacs"),
        RuntimeMode::FinalRun
    );
    assert_eq!(
        runtime_mode_from_program_name("target/debug/neomacs.exe"),
        RuntimeMode::FinalRun
    );
}

#[test]
fn runtime_mode_dump_image_kinds_match_pipeline_roles() {
    assert_eq!(RuntimeMode::Raw.dump_image_kind(), None);
    assert_eq!(
        RuntimeMode::BootstrapUse.dump_image_kind(),
        Some(DumpImageKind::Bootstrap)
    );
    assert_eq!(
        RuntimeMode::FinalRun.dump_image_kind(),
        Some(DumpImageKind::Final)
    );
}

#[test]
fn bootstrap_gui_display_defaults_to_gnu_light_background_mode() {
    assert_eq!(gui_display().background_mode, "light");
}

/// GNU runs early-init while only the initial terminal frame exists; the
/// graphical frame is created afterwards and must inherit the customized
/// default face's colors. xfaces.c's `internal_merge_in_global_face` publishes
/// the global default face's string colors to every window-system frame's
/// parameters, and assigning `background-color` recomputes `background-mode`
/// (xfaces.c:3896-3906, 4398-4412).
#[test]
fn early_init_default_face_colors_reach_the_created_gui_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    eval.eval_str(r#"(set-face-attribute 'default nil :foreground "white" :background "black")"#)
        .expect("early-init default face");

    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"(list
                 (frame-parameter nil 'background-mode)
                 (frame-parameter nil 'foreground-color)
                 (frame-parameter nil 'background-color)
                 (face-attribute 'default :foreground nil t)
                 (face-attribute 'default :background nil t))"#,
        )
        .expect("frame color probe should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(dark \"white\" \"black\" \"white\" \"black\")"
    );
}

#[test]
fn bootstrap_gui_frame_uses_gnu_cursor_and_pointer_color_defaults() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);
    let frame = eval.frame_manager().get(frame_id).expect("live frame");

    assert_eq!(
        frame.known_parameter(FrameParam::ForegroundColor),
        Some(Value::string("black"))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::BackgroundColor),
        Some(Value::string("white"))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::CursorColor),
        Some(Value::string("black"))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::MouseColor),
        Some(Value::string("black"))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::BorderColor),
        Some(Value::string("black"))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::CursorType),
        Some(Value::symbol("box"))
    );
}

fn gui_startup() -> StartupOptions {
    StartupOptions {
        gui: Default::default(),
        frontend: FrontendKind::Gui,
        forwarded_args: vec!["neomacs".into(), "-Q".into()],
        explicit_display: None,
        terminal_device: None,
        noninteractive: false,
        start_directory: StartDirectory::Inherited,
        launch_directory: None,
        daemon: None,
        temacs_mode: None,
        dump_file_override: None,
        no_site_lisp: true,
        no_loadup: false,
        no_build_details: false,
        rows_query_admission: neomacs_layout_engine::RowsQueryAdmission::Off,
    }
}

#[test]
fn gui_startup_font_keeps_lisp_arguments_and_ignores_option_looking_operands() {
    for spelling in ["-fn", "-font", "--font", "--fon"] {
        let startup = parse_startup_options(
            [
                "neomacs",
                "-Q",
                spelling,
                "DejaVu Sans Mono 16",
                "--eval",
                "--font",
            ]
            .map(str::to_owned),
        )
        .unwrap();
        let (_, font) = startup.gui.prepare("neomacs");
        assert_eq!(font.as_deref(), Some("DejaVu Sans Mono 16"), "{spelling}");
        assert!(
            startup
                .forwarded_args
                .windows(2)
                .any(|pair| pair == [spelling, "DejaVu Sans Mono 16"])
        );
        assert!(
            startup
                .forwarded_args
                .windows(2)
                .any(|pair| pair == ["--eval", "--font"])
        );
    }
    let startup = parse_startup_options(
        [
            "neomacs",
            "-Q",
            "--font=DejaVu Sans Mono 12",
            "-fn",
            "DejaVu Sans Mono 16",
            "--",
            "--font=ignored",
        ]
        .map(str::to_owned),
    )
    .unwrap();
    assert_eq!(
        startup.gui.prepare("neomacs").1.as_deref(),
        Some("DejaVu Sans Mono 16")
    );
    assert!(
        startup
            .forwarded_args
            .iter()
            .any(|arg| arg == "--font=DejaVu Sans Mono 12")
    );
    assert_eq!(
        startup.forwarded_args.last().and_then(|arg| arg.to_str()),
        Some("--font=ignored")
    );
}

#[test]
fn windows_startup_resources_strip_exe_from_invocation_name() {
    let default_opts = parse_startup_options(["neomacs.exe"].map(str::to_owned)).unwrap();
    assert_eq!(
        default_opts
            .gui
            .font_resource_query_for_platform("neomacs.exe", true)
            .name,
        "neomacs.font"
    );
    assert_eq!(
        default_opts
            .gui
            .font_resource_query_for_platform("neomacs-0.0.22.exe", true)
            .name,
        "neomacs-0_0_22.font"
    );
    assert_eq!(
        default_opts
            .gui
            .font_resource_query_for_platform("neomacs.bin", false)
            .name,
        "neomacs-bin.font"
    );

    let named_opts =
        parse_startup_options(["neomacs.exe", "-name", "my.app"].map(str::to_owned)).unwrap();
    assert_eq!(
        named_opts
            .gui
            .font_resource_query_for_platform("neomacs.exe", true)
            .name,
        "my_app.font"
    );

    #[cfg(windows)]
    {
        let xrm_opts = parse_startup_options(
            ["neomacs.exe", "-Q", "-xrm", "neomacs.font: Consolas-11"].map(str::to_owned),
        )
        .unwrap();
        assert_eq!(
            xrm_opts.gui.prepare("neomacs.exe").1.as_deref(),
            Some("Consolas-11")
        );
    }
}

fn gui_startup_with_args(args: &[&str]) -> StartupOptions {
    let mut forwarded_args = vec![OsString::from("neomacs")];
    forwarded_args.extend(args.iter().map(OsString::from));
    StartupOptions {
        gui: Default::default(),
        frontend: FrontendKind::Gui,
        forwarded_args,
        explicit_display: None,
        terminal_device: None,
        noninteractive: false,
        start_directory: StartDirectory::Inherited,
        launch_directory: None,
        daemon: None,
        temacs_mode: None,
        dump_file_override: None,
        no_site_lisp: false,
        no_loadup: false,
        no_build_details: false,
        rows_query_admission: neomacs_layout_engine::RowsQueryAdmission::Off,
    }
}

fn tty_batch_startup_with_args(args: &[&str]) -> StartupOptions {
    let mut forwarded_args = vec![OsString::from("neomacs")];
    forwarded_args.extend(args.iter().map(OsString::from));
    StartupOptions {
        gui: Default::default(),
        frontend: FrontendKind::Tty,
        forwarded_args,
        explicit_display: None,
        terminal_device: None,
        noninteractive: true,
        start_directory: StartDirectory::Inherited,
        launch_directory: None,
        daemon: None,
        temacs_mode: None,
        dump_file_override: None,
        no_site_lisp: false,
        no_loadup: false,
        no_build_details: false,
        rows_query_admission: neomacs_layout_engine::RowsQueryAdmission::Off,
    }
}

/// GNU `src/emacs.c:2052-2078` leaves the home directory to interactive
/// window-system starts without `--chdir`.
#[test]
fn only_an_interactive_window_system_start_may_change_directory() {
    for (options, expected) in [
        (&["-Q"][..], StartDirectory::PlatformDefault),
        (&["--daemon"], StartDirectory::PlatformDefault),
        (&["--daemon", "-nw"], StartDirectory::Inherited),
        (&["--no-windows"], StartDirectory::Inherited),
        (&["-t", "/dev/tty"], StartDirectory::Inherited),
        (&["--chdir", "."], StartDirectory::Inherited),
        (&["--batch"], StartDirectory::Inherited),
        (&["-x", "file"], StartDirectory::Inherited),
    ] {
        let args = std::iter::once("neomacs").chain(options.iter().copied());
        let startup = parse_startup_options(args.map(str::to_owned)).unwrap();
        assert_eq!(startup.start_directory, expected, "{options:?}");
    }
}

#[test]
fn invocation_directory_resolves_relative_and_empty_path_entries_against_launch_dir() {
    use super::super::resolve_invocation_dir_from_path;
    use std::path::Path;

    let temp = tempfile::tempdir().expect("tempdir");
    let launch_dir = temp.path().to_path_buf();
    let bin_dir = launch_dir.join("bin");
    let sub_dir = launch_dir.join("sub");
    std::fs::create_dir_all(&bin_dir).expect("create bin");
    std::fs::create_dir_all(&sub_dir).expect("create sub");
    std::fs::write(bin_dir.join("neomacs-bin"), b"").expect("create bin executable");
    std::fs::write(launch_dir.join("neomacs-root"), b"").expect("create root executable");

    let relative_path =
        std::env::join_paths([Path::new("bin"), Path::new("/nonexistent")]).expect("join PATH");
    assert_eq!(
        resolve_invocation_dir_from_path("neomacs-bin", &relative_path, Some(&launch_dir)),
        Some(bin_dir.clone())
    );

    let dotdot_path = std::env::join_paths([Path::new("sub/../bin")]).expect("join PATH");
    assert_eq!(
        resolve_invocation_dir_from_path("neomacs-bin", &dotdot_path, Some(&launch_dir)),
        Some(launch_dir.join("sub/../bin"))
    );

    // Preserving `..` in relative PATH entries keeps symlink traversal intact:
    // `link -> target/child`, `PATH=link/../alt-bin` resolves to `target/alt-bin`.
    #[cfg(unix)]
    {
        let target_alt_bin = launch_dir.join("target/alt-bin");
        let target_child = launch_dir.join("target/child");
        std::fs::create_dir_all(&target_alt_bin).expect("create target/alt-bin");
        std::fs::create_dir_all(&target_child).expect("create target/child");
        std::fs::write(target_alt_bin.join("neomacs-symlinked"), b"")
            .expect("create symlinked target executable");
        std::os::unix::fs::symlink(&target_child, launch_dir.join("link")).expect("create symlink");

        let symlink_path = std::env::join_paths([Path::new("link/../alt-bin")]).expect("join PATH");
        let resolved =
            resolve_invocation_dir_from_path("neomacs-symlinked", &symlink_path, Some(&launch_dir))
                .expect("resolve symlinked relative PATH");
        assert!(resolved.join("neomacs-symlinked").is_file());
    }

    // An empty PATH entry denotes the launch directory itself (POSIX).
    let empty_entry_path =
        std::env::join_paths([Path::new(""), Path::new("/nonexistent")]).expect("join PATH");
    assert_eq!(
        resolve_invocation_dir_from_path("neomacs-root", &empty_entry_path, Some(&launch_dir)),
        Some(launch_dir)
    );

    // When no launch directory pathname is available, relative and empty PATH
    // entries are skipped instead of being resolved against `/`, while absolute
    // PATH entries still resolve.
    let mixed_path = std::env::join_paths([Path::new(""), Path::new("bin"), bin_dir.as_path()])
        .expect("join PATH");
    assert_eq!(
        resolve_invocation_dir_from_path("neomacs-bin", &mixed_path, None),
        Some(bin_dir)
    );
    assert_eq!(
        resolve_invocation_dir_from_path("neomacs-bin", &relative_path, None),
        None
    );
}

#[test]
fn relative_startup_overrides_absolutize_or_refuse_home_switch_without_base() {
    use super::super::platform_startup::{
        MacOsStartDirectoryPlan, RelativeOverrideError, StartDirectory, StartDirectoryTransition,
        plan_macos_home_transition, resolve_relative_override,
    };
    use std::ffi::OsStr;
    use std::path::Path;

    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path();
    let abs_dump = base.join("neomacs.pdump");
    assert_eq!(
        resolve_relative_override(&abs_dump, None),
        Ok(abs_dump.clone())
    );
    assert_eq!(
        resolve_relative_override(Path::new("runtime"), Some(base)),
        Ok(base.join("runtime"))
    );
    assert_eq!(
        resolve_relative_override(Path::new("./neomacs.pdump"), None),
        Err(RelativeOverrideError::MissingBaseDirectory)
    );

    // Planning matrix for the macOS home-directory transition:
    assert_eq!(
        plan_macos_home_transition(
            StartDirectory::Inherited,
            false,
            Some(base),
            false,
            None,
            None,
        ),
        MacOsStartDirectoryPlan::Stay
    );
    assert_eq!(
        plan_macos_home_transition(
            StartDirectory::PlatformDefault,
            true,
            Some(base),
            false,
            None,
            None,
        ),
        MacOsStartDirectoryPlan::Stay
    );
    assert_eq!(
        plan_macos_home_transition(
            StartDirectory::PlatformDefault,
            false,
            None,
            true,
            None,
            None,
        ),
        MacOsStartDirectoryPlan::Stay,
        "relative log file without a known launch directory must stay"
    );
    assert_eq!(
        plan_macos_home_transition(
            StartDirectory::PlatformDefault,
            false,
            Some(base),
            true,
            Some(Path::new("./neomacs.pdump")),
            Some(OsStr::new("runtime")),
        ),
        MacOsStartDirectoryPlan::MoveToHome {
            resolved_dump_file: Some(base.join("./neomacs.pdump")),
            resolved_runtime_root: Some(base.join("runtime")),
            left_directory: Some(base.to_path_buf()),
        }
    );
    assert_eq!(
        plan_macos_home_transition(
            StartDirectory::PlatformDefault,
            false,
            None,
            false,
            Some(&abs_dump),
            Some(base.as_os_str()),
        ),
        MacOsStartDirectoryPlan::MoveToHome {
            resolved_dump_file: Some(abs_dump),
            resolved_runtime_root: None,
            left_directory: None,
        }
    );
    assert_eq!(
        StartDirectoryTransition::Stayed.log_directory(),
        neovm_core::logging::LogDirectory::CurrentWorkingDir
    );
    assert_eq!(
        StartDirectoryTransition::Moved {
            left_directory: None,
        }
        .log_directory(),
        neovm_core::logging::LogDirectory::CurrentWorkingDir
    );
    assert_eq!(
        StartDirectoryTransition::Moved {
            left_directory: Some(base.to_path_buf()),
        }
        .log_directory(),
        neovm_core::logging::LogDirectory::Base(base)
    );

    // Preserving `..` keeps symlink traversal semantics intact: if `work/link`
    // points to `target/child`, `link/../neomacs.pdump` must open
    // `target/neomacs.pdump`, not `work/neomacs.pdump`.
    #[cfg(unix)]
    {
        let work = base.join("work");
        let target = base.join("target");
        let target_child = target.join("child");
        std::fs::create_dir_all(&work).expect("create work");
        std::fs::create_dir_all(&target_child).expect("create target/child");
        let target_dump = target.join("neomacs.pdump");
        std::fs::write(&target_dump, b"target-dump").expect("write target dump");
        std::os::unix::fs::symlink(&target_child, work.join("link")).expect("create symlink");

        let resolved = resolve_relative_override(Path::new("link/../neomacs.pdump"), Some(&work))
            .expect("resolve relative override");
        assert_eq!(
            std::fs::read(&resolved).expect("read resolved symlink-traversed dump"),
            b"target-dump"
        );
    }
}

#[test]
fn parse_startup_options_accepts_gnu_temacs_modes() {
    let startup = parse_startup_options([
        "neomacs-temacs".to_string(),
        "--temacs=pbootstrap".to_string(),
        "--batch".to_string(),
    ])
    .expect("startup options should parse");
    assert_eq!(startup.temacs_mode, Some(LoadupDumpMode::Pbootstrap));

    let startup = parse_startup_options([
        "neomacs-temacs".to_string(),
        "--temacs".to_string(),
        "pdump".to_string(),
    ])
    .expect("startup options should parse");
    assert_eq!(startup.temacs_mode, Some(LoadupDumpMode::Pdump));
}

#[test]
fn parse_startup_options_accepts_dump_file_override() {
    let startup = parse_startup_options([
        "neomacs".to_string(),
        "--dump-file=/tmp/custom.pdump".to_string(),
    ])
    .expect("startup options should parse");
    assert_eq!(
        startup.dump_file_override,
        Some(std::path::PathBuf::from("/tmp/custom.pdump"))
    );
}

#[test]
fn parse_startup_options_consumes_chdir_flag_and_changes_cwd() {
    // GNU emacs.c:1538-1561 — `--chdir DIR` calls chdir(DIR) before
    // any later parsing or file resolution. The flag is consumed (not
    // forwarded) and a chdir failure aborts startup.
    //
    // nextest runs each #[test] in its own process so the cwd mutation
    // does not leak into sibling tests.
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let canonical = std::fs::canonicalize(tmp.path()).expect("canonicalize tempdir");

    let startup = parse_startup_options([
        "neomacs".to_string(),
        "--chdir".to_string(),
        canonical.to_string_lossy().into_owned(),
    ])
    .expect("startup options should parse");

    let cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
    assert_eq!(cwd, canonical);
    // The flag must NOT appear in forwarded_args — GNU consumes it.
    assert!(
        !startup
            .forwarded_args
            .iter()
            .any(|a| a == "--chdir" || a == "-chdir"),
        "--chdir should be consumed, not forwarded: {:?}",
        startup.forwarded_args
    );
}

#[test]
fn parse_startup_options_chdir_inline_value_form_works() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let canonical = std::fs::canonicalize(tmp.path()).expect("canonicalize tempdir");

    let startup = parse_startup_options([
        "neomacs".to_string(),
        format!("--chdir={}", canonical.display()),
    ])
    .expect("startup options should parse");

    let cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
    assert_eq!(cwd, canonical);
    assert!(
        !startup
            .forwarded_args
            .iter()
            .any(|arg| super::super::args::split_inline_value(arg).0 == "--chdir"),
        "--chdir=… should be consumed, not forwarded: {:?}",
        startup.forwarded_args
    );
}

#[test]
fn parse_startup_options_chdir_to_nonexistent_dir_errors() {
    // GNU emacs.c:1551 — `Can't chdir to %s: %s`. We match the prefix
    // but use Rust's std::io::Error message for the suffix.
    let err = parse_startup_options([
        "neomacs".to_string(),
        "--chdir".to_string(),
        "/this/path/cannot/possibly/exist".to_string(),
    ])
    .expect_err("chdir to nonexistent should fail");
    assert!(
        err.starts_with("neomacs: Can't chdir to /this/path/cannot/possibly/exist"),
        "unexpected error message: {err}"
    );
}

#[test]
fn parse_startup_options_chdir_missing_value_errors() {
    let err = parse_startup_options(["neomacs".to_string(), "--chdir".to_string()])
        .expect_err("chdir without value should fail");
    assert!(
        err.contains("requires an argument"),
        "expected requires-argument error, got: {err}"
    );
}

#[test]
fn parse_startup_options_consumes_script_flag_with_rewrite() {
    // GNU emacs.c:1708-1717: --script FILE sets noninteractive and
    // rewrites the matched flag to -scriptload (an internal flag that
    // lisp/startup.el:2841 understands). The user's FILE follows
    // -scriptload in argv.
    let startup = parse_startup_options([
        "neomacs".to_string(),
        "--script".to_string(),
        "/tmp/foo.el".to_string(),
    ])
    .expect("startup options should parse");

    assert!(startup.noninteractive, "--script must imply noninteractive");
    assert_eq!(startup.frontend, FrontendKind::Tty);
    // The original --script flag must NOT appear in forwarded_args.
    assert!(
        !startup
            .forwarded_args
            .iter()
            .any(|a| a == "--script" || a == "-script"),
        "--script should be rewritten away: {:?}",
        startup.forwarded_args
    );
    // -scriptload FILE must be present in the right order.
    let pos = startup
        .forwarded_args
        .iter()
        .position(|a| a == "-scriptload")
        .expect("-scriptload should be in forwarded_args");
    assert_eq!(
        startup
            .forwarded_args
            .get(pos + 1)
            .and_then(|arg| arg.to_str()),
        Some("/tmp/foo.el"),
        "FILE should follow -scriptload"
    );
}

#[test]
fn parse_startup_options_quick_precedes_rewritten_script_action() {
    // GNU emacs.c:1708-1717 re-sorts after --script (priority 100) becomes
    // -scriptload (priority 0), leaving quick (55) for Lisp's early scan.
    let program = "owned-neomacs-parser-probe";
    let file = "owned-script.el";
    for quick in ["-Q", "--quick", "-quick"] {
        for args in [
            [quick, "--batch", "--script", file, "a", "b"],
            ["--batch", quick, "--script", file, "a", "b"],
        ] {
            let startup =
                parse_startup_options(std::iter::once(program).chain(args).map(str::to_owned))
                    .expect("quick/script options should parse");
            assert_eq!(
                startup.forwarded_args,
                [program, quick, "-scriptload", file, "a", "b"]
                    .into_iter()
                    .map(OsString::from)
                    .collect::<Vec<_>>(),
                "quick flag must reach Lisp before its script action: {args:?}",
            );
            assert!(startup.noninteractive);
            assert_eq!(startup.frontend, FrontendKind::Tty);
            assert!(startup.no_site_lisp);
        }
    }
}

#[test]
fn parse_startup_options_script_keeps_option_looking_operands() {
    // Script file names and --eval operands are data, even when spelled like
    // options. Reordering must preserve both pairs and the terminator region.
    let startup = parse_startup_options(
        [
            "owned-neomacs-parser-probe",
            "--quick",
            "--batch",
            "--script",
            "-Q",
            "--eval",
            "--script",
            "--",
            "-Q",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("option-looking operands should remain attached");
    assert_eq!(
        startup.forwarded_args,
        [
            "owned-neomacs-parser-probe",
            "--quick",
            "-scriptload",
            "-Q",
            "--eval",
            "--script",
            "--",
            "-Q",
        ]
        .into_iter()
        .map(OsString::from)
        .collect::<Vec<_>>(),
    );
}

#[test]
fn parse_startup_options_script_preserves_quick_after_terminator() {
    // The paired CLI control sees ("--" "-Q") inside the script. A blanket
    // removal of quick-looking arguments would incorrectly consume this data.
    let startup = parse_startup_options(
        [
            "owned-neomacs-parser-probe",
            "--script",
            "owned-script.el",
            "--",
            "-Q",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("script terminator data should parse");
    assert_eq!(
        startup.forwarded_args,
        [
            "owned-neomacs-parser-probe",
            "-scriptload",
            "owned-script.el",
            "--",
            "-Q"
        ]
        .into_iter()
        .map(OsString::from)
        .collect::<Vec<_>>(),
    );
}

#[test]
fn parse_startup_options_quick_precedes_rewritten_scripteval_action() {
    // GNU emacs.c:2132-2140 also re-sorts the -x -> -scripteval rewrite.
    // This checks ordinary file operands, not GNU's undocumented inline forms.
    let program = "owned-neomacs-parser-probe";
    for args in [
        ["-Q", "-x", "owned-script.el", "a"],
        ["-x", "owned-script.el", "-Q", "a"],
    ] {
        let startup =
            parse_startup_options(std::iter::once(program).chain(args).map(str::to_owned))
                .expect("quick/scripteval options should parse");
        assert_eq!(
            startup.forwarded_args,
            [program, "-Q", "-scripteval", "owned-script.el", "a"]
                .into_iter()
                .map(OsString::from)
                .collect::<Vec<_>>(),
            "quick must precede the rewritten script evaluator: {args:?}",
        );
        assert!(startup.noninteractive);
        assert!(startup.no_site_lisp);
        assert_eq!(startup.frontend, FrontendKind::Tty);
    }
}

#[test]
fn parse_startup_options_accepts_display_shaped_eval_operand() {
    // This is a valid native option/value pair; any Lisp evaluation error
    // belongs to the later phase, rather than a second native arity check.
    let startup = parse_startup_options(
        ["neomacs", "--batch", "--eval", "-d"]
            .into_iter()
            .map(str::to_owned),
    )
    .expect("native parsing accepts an option-shaped Elisp operand");
    assert!(startup.noninteractive);
    assert_eq!(startup.frontend, FrontendKind::Tty);
}

#[test]
fn parse_startup_options_script_missing_value_errors() {
    let err = parse_startup_options(["neomacs".to_string(), "--script".to_string()])
        .expect_err("--script with no value should fail");
    assert!(
        err.contains("requires an argument"),
        "expected requires-argument error, got: {err}"
    );
}

#[test]
fn parse_startup_options_consumes_dash_x_with_scripteval_rewrite() {
    // GNU emacs.c:2132-2140: -x sets noninteractive AND no_site_lisp,
    // and rewrites the matched flag to -scripteval (internal flag for
    // shebang-style #!/usr/bin/neomacs -x scripts).
    let startup = parse_startup_options(["neomacs".to_string(), "-x".to_string()])
        .expect("startup options should parse");

    assert!(startup.noninteractive, "-x must imply noninteractive");
    assert!(startup.no_site_lisp, "-x must imply no-site-lisp");
    assert_eq!(startup.frontend, FrontendKind::Tty);
    assert!(
        !startup.forwarded_args.iter().any(|a| a == "-x"),
        "-x should be rewritten away: {:?}",
        startup.forwarded_args
    );
    assert!(
        startup.forwarded_args.iter().any(|a| a == "-scripteval"),
        "-scripteval should be in forwarded_args: {:?}",
        startup.forwarded_args
    );
}

#[test]
fn parse_startup_options_consumes_no_loadup_flag() {
    // GNU emacs.c:2031-2032: --no-loadup sets no_loadup, which gates the
    // -l loadup splice in main(). Consumed entirely; not forwarded.
    let startup = parse_startup_options(["neomacs".to_string(), "--no-loadup".to_string()])
        .expect("startup options should parse");
    assert!(startup.no_loadup);
    assert!(
        !startup
            .forwarded_args
            .iter()
            .any(|a| a == "--no-loadup" || a == "-nl"),
        "--no-loadup should be consumed"
    );
}

#[test]
fn parse_startup_options_consumes_short_nl_flag() {
    let startup = parse_startup_options(["neomacs".to_string(), "-nl".to_string()])
        .expect("startup options should parse");
    assert!(startup.no_loadup);
}

#[test]
fn raw_loadup_command_line_skips_loadup_splice_when_no_loadup_set() {
    // The user-visible effect of --no-loadup at RuntimeMode::Raw: the
    // synthetic `-l loadup` splice is omitted, mirroring GNU
    // emacs.c:2578 `if (!no_loadup) ... loadup.el`.
    let startup = parse_startup_options([
        "neomacs-temacs".to_string(),
        "--no-loadup".to_string(),
        "--temacs=pdump".to_string(),
    ])
    .expect("startup options should parse");
    let argv = raw_loadup_command_line(&startup, LoadupDumpMode::Pdump);
    assert!(
        !argv.windows(2).any(|w| w[0] == "-l" && w[1] == "loadup"),
        "loadup splice should be skipped: {argv:?}"
    );
}

#[test]
fn parse_startup_options_consumes_no_site_lisp_flag() {
    // GNU emacs.c:2034-2035: --no-site-lisp sets no_site_lisp.
    let startup = parse_startup_options(["neomacs".to_string(), "--no-site-lisp".to_string()])
        .expect("startup options should parse");
    assert!(startup.no_site_lisp);
    assert!(
        !startup
            .forwarded_args
            .iter()
            .any(|a| a == "--no-site-lisp" || a == "-nsl"),
        "--no-site-lisp should be consumed"
    );
}

#[test]
fn parse_startup_options_consumes_short_nsl_flag() {
    let startup = parse_startup_options(["neomacs".to_string(), "-nsl".to_string()])
        .expect("startup options should parse");
    assert!(startup.no_site_lisp);
}

#[test]
fn parse_startup_options_consumes_no_build_details_flag() {
    // GNU emacs.c:2037-2038: --no-build-details inverts build_details.
    let startup = parse_startup_options(["neomacs".to_string(), "--no-build-details".to_string()])
        .expect("startup options should parse");
    assert!(startup.no_build_details);
    assert!(
        !startup
            .forwarded_args
            .iter()
            .any(|a| a == "--no-build-details" || a == "-no-build-details"),
        "--no-build-details should be consumed"
    );
}

#[test]
fn parse_startup_options_peeks_q_to_set_no_site_lisp() {
    // GNU emacs.c:2126-2129 — `-Q` is peeked: it sets no_site_lisp=1
    // AND remains in argv so lisp/startup.el's command-line at
    // lisp/startup.el:1404 can also process it. We mirror both halves.
    let startup = parse_startup_options(["neomacs".to_string(), "-Q".to_string()])
        .expect("startup options should parse");
    assert!(startup.no_site_lisp, "-Q peek should set no_site_lisp");
    assert!(
        startup.forwarded_args.iter().any(|a| a == "-Q"),
        "-Q must remain in forwarded_args after peek: {:?}",
        startup.forwarded_args
    );
}

#[test]
fn parse_startup_options_peeks_long_quick_alias() {
    // GNU emacs.c:2126-2127 — `--quick` and `-quick` are equivalent
    // peek aliases for -Q. The -quick spelling matches the same
    // STANDARD_ARGS row that `-Q` does (priority 55).
    for spelling in &["--quick", "-quick"] {
        let startup = parse_startup_options(["neomacs".to_string(), (*spelling).to_string()])
            .expect("startup options should parse");
        assert!(
            startup.no_site_lisp,
            "{spelling} peek should set no_site_lisp"
        );
        assert!(
            startup.forwarded_args.iter().any(|a| a == spelling),
            "{spelling} must remain in forwarded_args after peek: {:?}",
            startup.forwarded_args
        );
    }
}

#[test]
fn parse_startup_options_q_peek_redundant_when_nsl_already_set() {
    // GNU emacs.c:2123 has an `if (! no_site_lisp)` guard around the
    // peek block. Once -nsl has set the flag, peeking -Q is a no-op
    // for state but the -Q token still remains in forwarded_args.
    let startup = parse_startup_options([
        "neomacs".to_string(),
        "--no-site-lisp".to_string(),
        "-Q".to_string(),
    ])
    .expect("startup options should parse");
    assert!(startup.no_site_lisp);
    assert!(startup.forwarded_args.iter().any(|a| a == "-Q"));
    // --no-site-lisp itself was consumed (Phase 3c).
    assert!(!startup.forwarded_args.iter().any(|a| a == "--no-site-lisp"));
}

#[test]
fn parse_startup_options_normalizes_display_args_to_gnu_form() {
    // GNU emacs.c:2110-2120 rewrites `--display=NAME` into the
    // equivalent `-d NAME` two-token form before passing argv on to
    // `lisp/startup.el`. We mirror that normalization in `parse_startup_options`
    // so the Lisp side observes the same shape under both implementations.
    // Other flags like `-Q` flow through unchanged.
    let startup = parse_startup_options([
        "neomacs".to_string(),
        "--display=:1".to_string(),
        "-Q".to_string(),
    ])
    .expect("startup options should parse");

    assert_eq!(startup.forwarded_args, vec!["neomacs", "-d", ":1", "-Q"]);
    assert_eq!(startup.explicit_display.as_deref(), Some(":1"));
}

#[test]
fn parse_startup_options_records_last_explicit_display_and_clears_for_tty() {
    let gui = parse_startup_options([
        "neomacs".to_string(),
        "-d".to_string(),
        ":0".to_string(),
        "-display".to_string(),
        ":2".to_string(),
        "--display=wayland-1".to_string(),
    ])
    .expect("multiple display flags should parse");
    assert_eq!(gui.explicit_display.as_deref(), Some("wayland-1"));

    let nw = parse_startup_options([
        "neomacs".to_string(),
        "--display=:0".to_string(),
        "-nw".to_string(),
    ])
    .expect("-nw with --display should parse");
    assert_eq!(nw.frontend, FrontendKind::Tty);
    assert_eq!(nw.explicit_display, None);

    let batch = parse_startup_options([
        "neomacs".to_string(),
        "-d".to_string(),
        ":0".to_string(),
        "--batch".to_string(),
    ])
    .expect("--batch with -d should parse");
    assert_eq!(batch.frontend, FrontendKind::Tty);
    assert_eq!(batch.explicit_display, None);

    let daemon = parse_startup_options([
        "neomacs".to_string(),
        "--display=:0".to_string(),
        "--daemon".to_string(),
    ])
    .expect("--daemon with --display should parse");
    assert_eq!(daemon.frontend, FrontendKind::Tty);
    assert_eq!(daemon.explicit_display, None);
}

/// A file name is bytes, and an option's value can be one.
#[cfg(unix)]
#[test]
fn arguments_that_are_not_utf_8_reach_lisp_unchanged() {
    use std::os::unix::ffi::OsStringExt;
    let bytes = |bytes: &[u8]| OsString::from_vec(bytes.to_vec());
    let startup = parse_startup_options([
        bytes(b"/opt/\xff/neomacs"),
        bytes(b"file-\xe9"),
        bytes(b"--batch"),
        bytes(b"--load=/tmp/\xff.el"),
        bytes(b"--dump-file=/tmp/\xfe.pdump"),
    ])
    .expect("arguments need not be UTF-8");
    assert!(startup.noninteractive);
    assert_eq!(
        startup.dump_file_override,
        Some(std::path::PathBuf::from(bytes(b"/tmp/\xfe.pdump")))
    );
    assert_eq!(
        startup.forwarded_args,
        [
            bytes(b"/opt/\xff/neomacs"),
            bytes(b"--dump-file=/tmp/\xfe.pdump"),
            bytes(b"file-\xe9"),
            bytes(b"--load=/tmp/\xff.el"),
        ]
    );
}

#[test]
fn raw_loadup_command_line_inserts_internal_loadup_marker() {
    // Phase 2 added sort_args to parse_startup_options, so flags now
    // appear in GNU's standard_args[] priority order regardless of how
    // they were typed. -Q (priority 55) sits ahead of --temacs / --dump-file
    // (priority 1). The -l loadup splice from raw_loadup_command_line
    // is then prepended.
    let startup = parse_startup_options([
        "neomacs-temacs".to_string(),
        "--temacs=pdump".to_string(),
        "--dump-file=/tmp/custom.pdump".to_string(),
        "-Q".to_string(),
    ])
    .expect("startup options should parse");

    assert_eq!(
        raw_loadup_command_line(&startup, LoadupDumpMode::Pdump),
        vec![
            "neomacs-temacs",
            "-l",
            "loadup",
            "-Q",
            "--temacs=pdump",
            "--dump-file=/tmp/custom.pdump",
        ]
    );
}

#[test]
fn raw_dump_loadup_invocation_owns_mode_and_build_argv() {
    let startup = parse_startup_options([
        "neomacs-temacs".to_string(),
        "--temacs=pbootstrap".to_string(),
    ])
    .expect("startup options should parse");

    let invocation = raw_dump_loadup_invocation(&startup, LoadupDumpMode::Pbootstrap);
    let LoadupInvocation::Dump(dump) = invocation else {
        panic!("raw dump should produce a typed dump invocation");
    };
    assert_eq!(dump.mode(), LoadupDumpMode::Pbootstrap);
    assert_eq!(
        dump.command_line_args(),
        vec!["neomacs-temacs", "-l", "loadup", "--temacs=pbootstrap",]
    );
}

/// Stand-in native connection for the GUI startup fixtures.
///
/// Production's `PrimaryWindowDisplayHost` owns the display connection the
/// process really opened; a test evaluator has none. GNU's
/// `window-system-initialization` still calls `x-open-connection` for the
/// display the session started on, and since the admission rule in
/// `builtin_x_open_connection` requires the host to own that connection, the
/// fixture must supply it or startup aborts before the behaviours under test
/// run.
struct StartupGuiDisplayHost {
    identity: neomacs_display_protocol::GraphicalDisplayIdentity,
    selections: std::collections::HashMap<
        neomacs_display_protocol::SelectionName,
        Arc<neomacs_display_protocol::SelectionOfferData>,
    >,
    selection_writes: Vec<neomacs_display_protocol::SelectionName>,
}

impl DisplayHost for StartupGuiDisplayHost {
    fn selection_set(
        &mut self,
        selection: neomacs_display_protocol::SelectionName,
        offer: Option<Arc<neomacs_display_protocol::SelectionOfferData>>,
    ) -> Result<(), neomacs_display_protocol::SelectionError> {
        self.selection_writes.push(selection.clone());
        if let Some(offer) = offer {
            self.selections.insert(selection, offer);
        } else {
            self.selections.remove(&selection);
        }
        Ok(())
    }

    fn selection_get(
        &mut self,
        selection: neomacs_display_protocol::SelectionName,
        request: neomacs_display_protocol::SelectionRequest,
    ) -> Result<neomacs_display_protocol::SelectionReply, neomacs_display_protocol::SelectionError>
    {
        let Some(offer) = self.selections.get(&selection) else {
            return Ok(neomacs_display_protocol::SelectionReply::Absent(
                neomacs_display_protocol::SelectionAbsence::NoSelection,
            ));
        };
        match request {
            neomacs_display_protocol::SelectionRequest::Targets => {
                Ok(neomacs_display_protocol::SelectionReply::Targets(
                    neomacs_display_protocol::TargetList::new(
                        offer
                            .entries()
                            .iter()
                            .map(|entry| entry.advertised().clone()),
                    ),
                ))
            }
            neomacs_display_protocol::SelectionRequest::Timestamp => {
                Ok(neomacs_display_protocol::SelectionReply::Absent(
                    neomacs_display_protocol::SelectionAbsence::TargetUnavailable,
                ))
            }
            neomacs_display_protocol::SelectionRequest::Target(target) => {
                match offer.entry_for(&target) {
                    Some(entry) => Ok(neomacs_display_protocol::SelectionReply::Data(
                        neomacs_display_protocol::SelectionValue::Data(entry.data().clone()),
                    )),
                    None => Ok(neomacs_display_protocol::SelectionReply::Absent(
                        neomacs_display_protocol::SelectionAbsence::TargetUnavailable,
                    )),
                }
            }
        }
    }

    fn selection_exists(
        &mut self,
        selection: neomacs_display_protocol::SelectionName,
    ) -> Result<
        neomacs_display_protocol::SelectionExistence,
        neomacs_display_protocol::SelectionError,
    > {
        let present = self.selections.contains_key(&selection);
        Ok(if present {
            neomacs_display_protocol::SelectionExistence::Present
        } else {
            neomacs_display_protocol::SelectionExistence::Absent
        })
    }

    fn selection_owner(
        &mut self,
        selection: neomacs_display_protocol::SelectionName,
    ) -> Result<SelectionOwner, neomacs_display_protocol::SelectionError> {
        let owned = self.selections.contains_key(&selection);
        Ok(if owned {
            SelectionOwner::ThisProcess
        } else {
            SelectionOwner::None
        })
    }

    fn graphical_connection_identity(
        &self,
        display: Option<&str>,
    ) -> Result<Option<neomacs_display_protocol::GraphicalDisplayIdentity>, String> {
        match display {
            // pgtk's nil display opens the owned default (src/pgtkfns.c:2140).
            None | Some("") => Ok(Some(self.identity.clone())),
            Some(name) if name == self.identity.terminal_name() => Ok(Some(self.identity.clone())),
            Some(name) => Err(format!(
                "synthetic startup display {} refused foreign display {name}",
                self.identity.terminal_name()
            )),
        }
    }

    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
}

/// Records `resize_gui_frame` so a test can see an explicit size.
#[cfg(target_os = "linux")]
struct RecordingResizeHost {
    requests: Rc<RefCell<Vec<GuiFrameHostRequest>>>,
}

#[cfg(target_os = "linux")]
impl DisplayHost for RecordingResizeHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, request: GuiFrameHostRequest) -> Result<(), String> {
        self.requests.borrow_mut().push(request);
        Ok(())
    }
}

/// Give a GUI startup fixture the display connection its bootstrap declares.
fn install_synthetic_startup_display(
    eval: &mut Context,
    identity: neomacs_display_protocol::GraphicalDisplayIdentity,
) {
    // GNU resolves DISPLAY from `process-environment` first
    // (src/callproc.c:1716-1746), so the ambient value would otherwise win
    // over the frame's synthetic display and x-open-connection would ask for
    // a foreign name, which the host correctly refuses.
    eval.eval_str(&format!(
        r#"(setenv "DISPLAY" "{}")"#,
        identity.terminal_name()
    ))
    .expect("pin the fixture's synthetic display in process-environment");
    eval.set_variable("x-display-name", Value::string(identity.terminal_name()));
    eval.set_variable(
        "neomacs--native-window-system",
        Value::symbol(
            gui_display_for(identity.clone())
                .window_system_symbol()
                .unwrap_or("neo"),
        ),
    );
    eval.set_display_host(Box::new(StartupGuiDisplayHost {
        identity,
        selections: std::collections::HashMap::new(),
        selection_writes: Vec::new(),
    }));
}

/// A real frame for the configure_gnu_startup_state tests. A frame object
/// exists only for a created frame (make_frame refuses an id the registry
/// never minted), so these tests cannot pass a made-up FrameId.
fn startup_state_test_frame(eval: &mut Context) -> FrameId {
    let buffer = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.frame_manager_mut()
        .create_frame("startup-state", 800, 600, buffer)
}

fn bootstrap_runtime_gui_frame(eval: &mut Context) -> FrameId {
    bootstrap_runtime_gui_frame_on(eval, gui_display_identity())
}

fn bootstrap_runtime_gui_frame_on(
    eval: &mut Context,
    identity: neomacs_display_protocol::GraphicalDisplayIdentity,
) -> FrameId {
    install_synthetic_startup_display(eval, identity.clone());
    load_neomacs_gui_term_layer(eval);
    let _bootstrap = bootstrap_buffers(eval, 960, 640, gui_display_for(identity));
    eval.frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id
}

fn bootstrap_runtime_gui_startup(eval: &mut Context) -> FrameId {
    let frame_id = bootstrap_runtime_gui_frame(eval);
    configure_gnu_startup_state(eval, frame_id, &gui_startup());
    frame_id
}

/// [`bootstrap_runtime_gui_startup`] on a display this host can have.
fn bootstrap_runtime_host_gui_startup(eval: &mut Context) -> FrameId {
    let identity = synthetic_display_identity(host_graphical_backend());
    let frame_id = bootstrap_runtime_gui_frame_on(eval, identity);
    configure_gnu_startup_state(eval, frame_id, &gui_startup());
    frame_id
}

fn eval_after_gnu_gui_startup(source: &str) -> String {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);
    run_gnu_startup(&mut eval);

    let result = eval.eval_str(source).expect("probe should evaluate");
    print_value_with_eval(&eval, &result)
}

#[test]
fn bootstrap_buffers_realize_default_face_from_opened_frame_font() {
    let mut eval = create_bootstrap_evaluator_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let expected_family_value = eval
        .eval_str("(font-get (face-attribute 'default :font) :family)")
        .expect("bootstrap frame font family");
    assert!(
        eval.eval_str("(frame-parameter nil 'font-parameter)")
            .expect("default startup font-parameter")
            .is_nil(),
        "default startup without an explicit font request must keep font-parameter nil"
    );
    let expected_family = expected_family_value
        .as_utf8_str()
        .or_else(|| expected_family_value.as_bare_symbol_name())
        .map(str::to_owned)
        .expect("font family name");
    let default = eval.face_table().get("default").expect("default face");
    assert_eq!(
        default.family_runtime_string_owned().as_deref(),
        Some(expected_family.as_str()),
    );
    assert_eq!(default.weight.map(|weight| weight.css_weight()), Some(400));
    // GNU at the fallback 100 DPI opens monospace-10 at 14px and reports
    // :height 101: the default face describes the realized, rounded font.
    assert_eq!(default.height, Some(FaceHeight::Absolute(101)));
}

#[test]
fn cocoa_startup_uses_backend_default_size_instead_of_linux_ten_points() {
    let mut eval = create_bootstrap_evaluator_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    // Inject the platform observation, not a Retina/device scale. Native
    // discovery is unavailable on this test host; the Cocoa size policy must
    // also hold when it needs a generic fixed-pitch fallback.
    let display = bootstrap_gui_display_config(
        Interactivity::Interactive,
        gui_frame_font_scale_from_observation(neomacs_display_protocol::DisplayObservation::Cocoa),
        neomacs_display_protocol::GraphicalDisplayIdentity::anonymous_connection(
            neomacs_display_protocol::GraphicalBackend::Cocoa,
        ),
    );
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, display);
    // GNU nsfns.m supplies fontsize=0; Core Text's documented default opening
    // size is 12pt. This tests shared policy, not native AppKit discovery.
    assert_eq!(
        eval.eval_str("(font-get (face-attribute 'default :font) :size)")
            .expect("opened startup font")
            .as_int(),
        Some(12),
    );
    assert_eq!(
        eval.face_table().get("default").unwrap().height,
        Some(FaceHeight::Absolute(120)),
    );
}

fn assert_selected_frame_matches_materialized_default_metrics(eval: &Context) {
    let frame = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap");
    let face = eval.face_table().resolve("default");
    let family = face
        .family_runtime_string_owned()
        .unwrap_or_else(|| "Monospace".to_string());
    let weight = face.weight.map(|weight| weight.css_weight()).unwrap_or(400);
    let italic = face.slant.is_some_and(|slant| slant.is_italic());
    let mut service = FontMetricsService::new();
    let expected = service.font_metrics(&family, weight, italic, frame.font_pixel_size);
    assert_eq!(frame.char_width, expected.char_width.max(1.0));
    assert_eq!(frame.char_height, expected.line_height.max(1.0));
}

#[test]
fn opening_gui_frame_adoption_does_not_push_stale_window_size() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    neovm_core::emacs_core::DisplayHost::realize_gui_frame(
        &mut host,
        GuiFrameHostRequest {
            resize_request_id: None,
            frame_id: FrameId(0x100000001),
            width: 960,
            height: 640,
            title: LispString::from_utf8("Neomacs"),
            visibility: FrameVisibility::Visible,
            decorated: true,
            geometry_hints: GuiFrameGeometryHints {
                base_width: 24,
                base_height: 16,
                min_width: 24,
                min_height: 16,
                width_inc: 8,
                height_inc: 16,
            },
            fullscreen: None,
            fullscreen_style: neomacs_display_protocol::NsFullscreenStyle::Native,
            override_redirect: false,
            background: None,
        },
    )
    .expect("adopt opening gui frame");

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(commands.len(), 3);
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        RenderCommand::Window(WindowCommand::SetFrameWindowTitle {
            frame: FrameRef::Primary,
            title,
        }) if title == "Neomacs"
    )));
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        RenderCommand::Window(WindowCommand::SetFrameGeometryHints {
            frame: FrameRef::Primary,
            geometry_hints,
        }) if *geometry_hints
            == GuiFrameGeometryHints {
                base_width: 24,
                base_height: 16,
                min_width: 24,
                min_height: 16,
                width_inc: 8,
                height_inc: 16,
            }
    )));
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        RenderCommand::Window(WindowCommand::AdoptPrimaryFrame {
            frame: FrameRef::Frame(0x100000001),
        })
    )));
    assert!(!host.primary_frame.is_awaiting());
    assert_eq!(host.primary_frame.id(), Some(FrameId(0x100000001)));
}

#[test]
fn opening_gui_frame_adoption_applies_fullscreen_mode() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    neovm_core::emacs_core::DisplayHost::realize_gui_frame(
        &mut host,
        GuiFrameHostRequest {
            resize_request_id: None,
            frame_id: FrameId(0x100000001),
            width: 960,
            height: 640,
            title: LispString::from_utf8("Neomacs"),
            visibility: FrameVisibility::Visible,
            decorated: true,
            geometry_hints: GuiFrameGeometryHints {
                base_width: 24,
                base_height: 16,
                min_width: 24,
                min_height: 16,
                width_inc: 8,
                height_inc: 16,
            },
            fullscreen: Some(FrameFullscreen::Maximized),
            fullscreen_style: neomacs_display_protocol::NsFullscreenStyle::Native,
            override_redirect: false,
            background: None,
        },
    )
    .expect("adopt opening gui frame");

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        RenderCommand::Window(WindowCommand::SetWindowFullscreen {
            frame: FrameRef::Primary,
            mode: WindowFullscreenMode::Maximized,
            style: neomacs_display_protocol::NsFullscreenStyle::Native,
        })
    )));
}

#[test]
fn primary_display_host_destroy_gui_frame_routes_primary_and_secondary_windows() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Adopted(FrameId(0x100000001)),
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::from([
            (FrameId(0x100000001), LispString::from_utf8("primary")),
            (FrameId(0x100000002), LispString::from_utf8("secondary")),
        ])),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    neovm_core::emacs_core::DisplayHost::destroy_gui_frame(&mut host, FrameId(0x100000002))
        .expect("destroy secondary frame");
    neovm_core::emacs_core::DisplayHost::destroy_gui_frame(&mut host, FrameId(0x100000001))
        .expect("destroy primary frame");

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(commands.len(), 2);
    assert!(matches!(
        commands[0],
        RenderCommand::Window(WindowCommand::DestroyWindow {
            frame: FrameRef::Frame(0x100000002),
        })
    ));
    assert!(matches!(
        commands[1],
        RenderCommand::Window(WindowCommand::DestroyWindow {
            frame: FrameRef::Primary
        })
    ));
    assert_eq!(host.primary_frame.id(), None);
    let cached_titles = host.last_window_titles.lock().expect("title cache");
    assert!(cached_titles.is_empty());
}

#[test]
fn primary_display_host_popup_menu_routes_primary_and_secondary_frames() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Adopted(FrameId(0x100000001)),
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    let entry = PopupMenuEntry {
        kind: neomacs_display_protocol::menu::MenuItemKind::Command {
            availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
            indicator: neomacs_display_protocol::menu::MenuIndicator::None,
        },
        label: "Open".to_string(),
        shortcut: "C-x C-f".to_string(),
        help: None,
        depth: 0,
    };
    for frame_id in [FrameId(0x100000001), FrameId(0x100000002)] {
        neovm_core::emacs_core::DisplayHost::show_popup_menu(
            &mut host,
            PopupMenuRequest {
                tooltips: None,
                request_id: None,
                token: neomacs_display_protocol::menu::MenuToken::fresh(),
                frame_id,
                presentation: MenuPresentation::Toolkit(ToolkitMenu {
                    placement: neomacs_display_protocol::PopupPlacement::at(
                        neomacs_display_protocol::Point::new(10.0, 20.0),
                    ),
                    title: Some("File".to_string()),
                    entries: vec![entry.clone()],
                    selected: 0,
                }),
            },
        )
        .expect("show popup menu");
    }

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(commands.len(), 2);
    assert!(matches!(
        commands[0],
        RenderCommand::Ui(UiCommand::ShowPopupMenu {
            tooltips: None,
            frame: FrameRef::Primary,
            ..
        })
    ));
    assert!(matches!(
        commands[1],
        RenderCommand::Ui(UiCommand::ShowPopupMenu {
            tooltips: None,
            frame: FrameRef::Frame(0x100000002),
            ..
        })
    ));
}

/// The catalog's own scheduling tests are not about the size bound: every
/// lookup here states GNU's "no explicit limit" arm. The bound itself travels
/// through `the_load_command_carries_the_looking_frames_max_image_size` in the
/// catalog's own suite.
fn unbounded_lookup(catalog: &AsyncImageCatalog, request: ImageResolveRequest) -> ImageLookup {
    catalog.lookup(request, ImageSizeLimit::UNLIMITED)
}

#[test]
fn primary_image_catalog_lookup_returns_pending_without_waiting_for_render_thread() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let image_metadata = Arc::new(ImageRenderState::default());
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::clone(&image_metadata)),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let repo_root = neomacs_infra::workspace_root();
    let image_path = repo_root.join("test/data/image/blank-100x200.png");
    let request = ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: test_image_spec_identity(image_path.to_str().expect("utf8 path")),
        source: ImageResolveSource::File(ImageFileName::from_utf8(
            image_path.to_str().expect("utf8 path"),
        )),
        identity: test_file_image_identity(image_path.to_str().expect("utf8 path")),
        size: ImageSizeSpec::new(AxisSize::AtMost(50), AxisSize::AtMost(50)),
        rotation: ImageRotation::None,
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        frame: ImageFrameIndex::new(3),
        animation: ImageAnimationPolicy::disabled(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    };

    let started = Instant::now();
    let lookup = unbounded_lookup(&host.image_catalog, request.clone());

    assert!(
        started.elapsed() < Duration::from_millis(100),
        "image lookup should not wait for render-thread dimensions"
    );
    let ImageLookup::Pending(image) = lookup else {
        panic!("new image lookup should be pending");
    };
    match cmd_rx.try_recv().expect("queued image load") {
        RenderCommand::Asset(AssetCommand::ImageLoadFile { size, frame, .. }) => {
            assert_eq!(
                size,
                ImageSizeSpec::new(AxisSize::AtMost(50), AxisSize::AtMost(50))
            );
            assert_eq!(frame, ImageFrameIndex::new(3));
        }
        other => panic!("expected ImageLoadFile, got {other:?}"),
    }
    // The load token is the pending identity. The slot's layout is the header
    // probe's separate subject -- it may settle between the two lookups -- so
    // this assertion is on the token, not on the whole pending image.
    let duplicate = unbounded_lookup(&host.image_catalog, request.clone());
    let ImageLookup::Pending(duplicate) = duplicate else {
        panic!("duplicate lookup should stay pending");
    };
    assert_eq!(
        duplicate.load(),
        image.load(),
        "duplicate lookup should reuse the same pending load token"
    );
    assert!(
        cmd_rx.try_recv().is_err(),
        "duplicate lookup must not enqueue a second decode"
    );
}

/// The pending slot's layout is the header's subject, not the token's: a live
/// header probe may settle it at any point during another lookup. Assert the
/// layout update deterministically instead: a source with no readable header
/// keeps the placeholder, and this test publishes the decode-completion
/// terminal itself (the render thread would in a live session), so neither
/// side races the assertion.
#[test]
fn primary_image_catalog_pending_layout_updates_when_the_decode_completes() {
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let image_metadata = Arc::new(ImageRenderState::default());
    let catalog = test_image_catalog(&cmd_tx, Arc::clone(&image_metadata));
    let request = ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: test_image_spec_identity("pending-layout"),
        source: ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::new(
            b"not an image".to_vec(),
        ))),
        identity: test_file_image_identity("pending-layout"),
        size: ImageSizeSpec::new(AxisSize::AtMost(50), AxisSize::AtMost(50)),
        rotation: ImageRotation::None,
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        frame: ImageFrameIndex::new(3),
        animation: ImageAnimationPolicy::disabled(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    };

    let lookup = unbounded_lookup(&catalog, request.clone());
    let ImageLookup::Pending(pending) = lookup else {
        panic!("headerless source lookup should be pending");
    };
    assert_eq!(pending.placement().width(), 50);
    assert_eq!(pending.placement().height(), 50);
    assert_eq!(
        unbounded_lookup(&catalog, request.clone()),
        ImageLookup::Pending(pending.clone()),
        "a headerless pending lookup keeps the placeholder and its token"
    );

    image_metadata.publish_terminal(
        pending.load(),
        ImageDecodeTerminal::Ready(ResolvedImageMetadata::layout_is_image_pixels(
            25,
            50,
            0x12_34_56,
            false,
            Default::default(),
        )),
    );

    let ImageLookup::Ready(image) = unbounded_lookup(&catalog, request) else {
        panic!("decoded image lookup should be ready");
    };
    assert_eq!(image.metadata.layout.dimensions(), (25, 50));
    assert_eq!(
        image.metadata,
        ResolvedImageMetadata::layout_is_image_pixels(
            25,
            50,
            0x12_34_56,
            false,
            Default::default(),
        )
    );
}

#[test]
fn animation_frames_share_sequence_identity_and_retirement_advances_generation() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let catalog = AsyncImageCatalog::new(
        cmd_tx,
        None,
        Arc::new(ImageRenderState::default()),
        None,
        neomacs_display_runtime::render_thread::ImageDecoder::new().client(),
    );
    let source = ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::new(vec![
        b'G', b'I', b'F',
    ])));
    let mut request = ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: test_image_spec_identity("animated.gif"),
        source: source.clone(),
        identity: test_file_image_identity("animated.gif"),
        size: ImageSizeSpec::default(),
        rotation: ImageRotation::None,
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        frame: ImageFrameIndex::new(0),
        animation: ImageAnimationPolicy::disabled(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    };

    unbounded_lookup(&catalog, request.clone());
    request.frame = ImageFrameIndex::new(1);
    unbounded_lookup(&catalog, request.clone());
    let sequence_for = |command| match command {
        RenderCommand::Asset(AssetCommand::ImageLoadData { sequence, .. }) => sequence,
        other => panic!("expected image data load, got {other:?}"),
    };
    let first = sequence_for(cmd_rx.try_recv().expect("first frame load"));
    let second = sequence_for(cmd_rx.try_recv().expect("second frame load"));
    assert_eq!(
        first, second,
        "frame index must not partition decoder state"
    );

    catalog.invalidate_animation(ImageAnimationInvalidation::Source(source));
    assert!(matches!(
        cmd_rx.try_recv().expect("sequence retirement"),
        RenderCommand::Asset(AssetCommand::ImageSequenceRetire {
            retirement: neomacs_display_protocol::ImageSequenceRetirement::One(sequence),
        }) if sequence == first
    ));

    request.frame = ImageFrameIndex::new(2);
    unbounded_lookup(&catalog, request);
    let replacement = sequence_for(cmd_rx.try_recv().expect("replacement frame load"));
    assert_ne!(replacement, first);
}

#[test]
fn primary_image_catalog_does_not_block_on_render_command_backpressure() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::bounded(
        std::num::NonZeroUsize::new(1).unwrap(),
    );
    cmd_tx
        .send(RenderCommand::Asset(AssetCommand::ImageRetire {
            image: ImageId::new(1),
        }))
        .expect("fill command queue");
    let request = ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: test_image_spec_identity("backpressure.png"),
        source: ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::new(vec![
            0x89, b'P', b'N', b'G',
        ]))),
        identity: test_data_image_identity(),
        size: ImageSizeSpec::new(AxisSize::AtMost(24), AxisSize::AtMost(24)),
        rotation: ImageRotation::None,
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        animation: ImageAnimationPolicy::disabled(),
        frame: Default::default(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    };
    let (done_tx, done_rx) = crossbeam_channel::bounded(1);
    let worker_cmd_tx = cmd_tx.clone();
    let worker = std::thread::spawn(move || {
        let host = PrimaryWindowDisplayHost {
            frame_opacity: Default::default(),
            resources: Default::default(),
            system_fonts: Default::default(),
            font_entities: Default::default(),
            tooltip_client: Default::default(),
            cmd_tx: worker_cmd_tx.clone(),
            render_waker: None,
            font_sizing: FontSizing::gnu_x11_fallback(),
            primary_frame: PrimaryFrame::Awaiting,
            gui_startup: None,
            native_window_ids: Default::default(),
            frame_monitors: Default::default(),
            x11_backend: false,
            last_window_titles: Mutex::new(std::collections::HashMap::new()),
            last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
            display_identity: None,
            font_metrics: None,
            primary_window_size: shared_primary_window_size(1600, 1800),
            image_catalog: test_image_catalog(
                &worker_cmd_tx,
                Arc::new(ImageRenderState::default()),
            ),
            video: Default::default(),
            resolved_webkits: Mutex::new(std::collections::HashMap::new()),
            resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
            render_capabilities: Arc::new(SharedRenderCapabilities::default()),
            requested_frame_shader: Mutex::new(None),
            #[cfg(feature = "neo-term")]
            terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
            platform: Default::default(),
        };
        let lookup = unbounded_lookup(&host.image_catalog, request.clone());
        let duplicate_lookup = unbounded_lookup(&host.image_catalog, request);
        done_tx
            .send((lookup, duplicate_lookup))
            .expect("publish lookup results");
    });

    let first_result = done_rx.recv_timeout(Duration::from_millis(100));
    cmd_rx.try_recv().expect("drain backpressuring command");
    let (lookup, duplicate_lookup) = match first_result {
        Ok(result) => result,
        Err(error) => {
            let _result = done_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("blocked lookup should finish after draining queue");
            worker.join().expect("lookup worker");
            panic!("image catalog blocked on render command backpressure: {error}");
        }
    };
    worker.join().expect("lookup worker");

    let ImageLookup::Pending(image) = lookup else {
        panic!("backpressured lookup should remain pending");
    };
    assert_eq!(duplicate_lookup, ImageLookup::Pending(image.clone()));
    assert!(matches!(
        cmd_rx.recv_timeout(Duration::from_secs(1)),
        Ok(RenderCommand::Asset(AssetCommand::ImageLoadData { load, .. }))
            if load == image.load()
    ));
    assert!(cmd_rx.try_recv().is_err(), "retry must not enqueue twice");
}

#[test]
fn primary_image_catalog_does_not_wait_for_renderer_metadata_lock() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let image_metadata = Arc::new(ImageRenderState::default());
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::clone(&image_metadata)),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let request = ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: test_image_spec_identity("metadata-lock.png"),
        source: ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::new(vec![
            0x89, b'P', b'N', b'G',
        ]))),
        identity: test_data_image_identity(),
        size: ImageSizeSpec::new(AxisSize::AtMost(18), AxisSize::AtMost(18)),
        rotation: ImageRotation::None,
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        animation: ImageAnimationPolicy::disabled(),
        frame: Default::default(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    };
    let ImageLookup::Pending(expected) = unbounded_lookup(&host.image_catalog, request.clone())
    else {
        panic!("new image should be pending");
    };
    cmd_rx.try_recv().expect("queued image command");

    let locked_metadata = Arc::clone(&image_metadata);
    let (locked_tx, locked_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded::<()>(1);
    let locker = std::thread::spawn(move || {
        let _publication = locked_metadata.begin_terminal_publication();
        locked_tx.send(()).expect("publish locked state");
        let _ = release_rx.recv_timeout(Duration::from_millis(250));
    });
    locked_rx.recv().expect("renderer metadata lock acquired");

    let started = Instant::now();
    let lookup = unbounded_lookup(&host.image_catalog, request);
    let elapsed = started.elapsed();
    drop(release_tx);
    locker.join().expect("metadata locker");
    assert!(
        elapsed < Duration::from_millis(100),
        "image catalog waited {elapsed:?} for renderer metadata lock"
    );
    assert_eq!(lookup, ImageLookup::Pending(expected));
}

#[test]
fn primary_display_host_expands_tilde_in_image_file_before_render_command() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let request = ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: test_image_spec_identity("~/Pictures/Pik.png"),
        source: ImageResolveSource::File(ImageFileName::from_utf8("~/Pictures/Pik.png")),
        identity: test_file_image_identity("~/Pictures/Pik.png"),
        size: ImageSizeSpec::new(AxisSize::AtMost(0), AxisSize::AtMost(24)),
        rotation: ImageRotation::None,
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        animation: ImageAnimationPolicy::disabled(),
        frame: Default::default(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    };

    assert!(matches!(
        unbounded_lookup(&host.image_catalog, request),
        ImageLookup::Pending(_)
    ));

    let home = std::env::var("HOME").expect("HOME for GNU tilde expansion");
    let expected = Path::new(&home).join("Pictures/Pik.png");
    assert!(matches!(
        cmd_rx.try_recv().expect("queued image load"),
        RenderCommand::Asset(AssetCommand::ImageLoadFile { path, .. })
            if path == expected
    ));
}

#[test]
fn failed_image_decode_wakes_waiter_and_is_negative_cached() {
    let shared: SharedImageRenderState = Arc::new(ImageRenderState::default());
    let load = test_image_load(77, 1);
    let publisher = Arc::clone(&shared);
    let worker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(10));
        publisher.publish_terminal(
            load,
            ImageDecodeTerminal::Failed(
                neomacs_display_protocol::image_diagnostic::ImageDecodeFailure::new(
                    ImageDiagnostic::InvalidSize,
                ),
            ),
        );
    });

    let started = Instant::now();
    assert_eq!(
        wait_for_image_metadata(&shared, load, Duration::from_secs(1)),
        Some(ImageDecodeTerminal::Failed(
            neomacs_display_protocol::image_diagnostic::ImageDecodeFailure::new(
                ImageDiagnostic::InvalidSize,
            ),
        ))
    );
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "failure should wake the waiter instead of consuming the timeout"
    );
    worker.join().expect("publisher thread");

    let cached = Instant::now();
    assert_eq!(
        wait_for_image_metadata(&shared, load, Duration::from_secs(1)),
        Some(ImageDecodeTerminal::Failed(
            neomacs_display_protocol::image_diagnostic::ImageDecodeFailure::new(
                ImageDiagnostic::InvalidSize,
            ),
        ))
    );
    assert!(
        cached.elapsed() < Duration::from_millis(250),
        "a terminal failure should be returned from the negative cache"
    );
}

#[test]
fn primary_display_host_resolve_image_sync_returns_cached_decode_failure_promptly() {
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let image_metadata: SharedImageRenderState = Arc::new(ImageRenderState::default());
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::clone(&image_metadata)),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let request = ImageResolveRequest {
        font: neomacs_display_protocol::ImageFontContext::Standalone,
        spec: test_image_spec_identity("failed-decode.png"),
        source: ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::new(vec![
            0xde, 0xad,
        ]))),
        identity: test_data_image_identity(),
        size: ImageSizeSpec::new(AxisSize::AtMost(0), AxisSize::AtMost(0)),
        rotation: ImageRotation::None,
        colors: ImageColorContext::default(),
        color_symbols: Default::default(),
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        mask: Default::default(),
        animation: ImageAnimationPolicy::disabled(),
        frame: Default::default(),
        realization: Default::default(),
        failed_extent: Default::default(),
        file_plan: None,
        encoded_base_uri: None,
    };
    let ImageLookup::Pending(image) = unbounded_lookup(&host.image_catalog, request.clone()) else {
        panic!("new image should be pending");
    };
    image_metadata.publish_terminal(
        image.load(),
        ImageDecodeTerminal::Failed(
            neomacs_display_protocol::image_diagnostic::ImageDecodeFailure::new(
                ImageDiagnostic::FormatError {
                    format: ImageFormatName::Png,
                    detail: "Read error".to_owned(),
                },
            ),
        ),
    );

    let mut reported = Vec::new();
    for _ in 0..2 {
        let started = Instant::now();
        let ImageLookup::Failed(failed) = unbounded_lookup(&host.image_catalog, request.clone())
        else {
            panic!("failed decode should be negative-cached");
        };
        assert_eq!(failed.placement().image_id(), image.placement().image_id());
        assert_eq!(failed.placement().dimensions(), (30, 30));
        assert_eq!(failed.error.message(), "PNG error: Read error");
        reported.push(host.image_catalog.take_pending_diagnostics());
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "failed catalog lookup should return from the negative cache"
        );
    }
    // Two lookups of the same failed attempt report once.  Neomacs' layout
    // consults the catalog on every pass whether or not the frame changed, so
    // reporting per lookup would add a line to *Messages* per redisplay tick;
    // GNU's iterator does not run between glyph regenerations and so never
    // repeats itself here.
    assert_eq!(
        reported,
        vec![vec!["PNG error: Read error".to_owned()], Vec::new()],
        "a repeated lookup of one failed attempt must not report twice"
    );

    for _ in 0..2 {
        let started = Instant::now();
        let neovm_core::emacs_core::image_catalog::ImageSyncResolution::LoadFailed(failed) =
            neovm_core::emacs_core::DisplayHost::resolve_image_sync(
                &host,
                &request,
                ImageSizeLimit::UNLIMITED,
                std::time::Duration::from_secs(1),
            )
        else {
            panic!("cached decode failure must return LoadFailed");
        };
        assert_eq!(
            failed.error,
            ImageDiagnostic::FormatError {
                format: ImageFormatName::Png,
                detail: "Read error".to_owned(),
            }
        );
        assert_eq!(
            failed.failed_extent(),
            neomacs_display_protocol::FailedImageExtent::default()
        );
        assert_eq!(
            host.image_catalog.take_pending_diagnostics(),
            vec!["PNG error: Read error".to_owned()],
            "every synchronous query on a failed image logs its diagnostic like GNU lookup_image"
        );
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "cached decode failure should not wait for the one-second timeout"
        );
    }
}

#[test]
fn primary_display_host_request_video_reuses_supported_handle_or_reports_unavailable() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let request = VideoResolveRequest {
        source: VideoResolveSource::File(LispString::from_utf8("/tmp/demo.mp4")),
        loop_count: -1,
        autoplay: true,
    };

    let first = neovm_core::emacs_core::DisplayHost::request_video(&host, request.clone());
    let second = neovm_core::emacs_core::DisplayHost::request_video(&host, request);

    #[cfg(feature = "video")]
    {
        let first = first.expect("request video").expect("video handle");
        let second = second.expect("request cached video").expect("video handle");
        assert_eq!(first, second);
        let commands: Vec<_> = cmd_rx.try_iter().collect();
        assert_eq!(commands.len(), 1);
        assert!(matches!(
            &commands[0],
            RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Open {
                id,
                request,
            })) if *id == first.video_id
                && matches!(&request.source, VideoSource::File(path) if path.to_string_lossy() == "/tmp/demo.mp4")
                && request.loop_mode == LoopMode::Infinite
                && request.initial_playback == InitialPlayback::Playing
        ));
    }
    #[cfg(not(feature = "video"))]
    {
        assert_eq!(first, Ok(None));
        assert_eq!(second, Ok(None));
        assert!(
            cmd_rx.is_empty(),
            "unsupported video must publish no command"
        );
    }
}

#[test]
#[cfg(feature = "video")]
fn resolved_video_registry_never_evicts_a_still_referenceable_identity() {
    let mut registry = super::super::ResolvedVideoRegistry::default();
    for index in 0..80 {
        registry.insert(
            VideoResolveRequest {
                source: VideoResolveSource::Uri(LispString::from_utf8(&format!(
                    "https://example.com/{index}.mp4"
                ))),
                loop_count: 0,
                autoplay: false,
            },
            super::super::ResolvedVideo {
                video_id: VideoId::new(index as u32 + 1),
            },
        );
        assert_eq!(
            registry
                .get(&VideoResolveRequest {
                    source: VideoResolveSource::Uri(LispString::from_utf8(&format!(
                        "https://example.com/{index}.mp4"
                    ))),
                    loop_count: 0,
                    autoplay: false,
                })
                .map(|video| video.video_id),
            Some(VideoId::new(index as u32 + 1))
        );
    }
    assert_eq!(registry.len(), 80);
}

#[test]
fn primary_display_host_request_video_uri_preserves_supported_source_or_reports_unavailable() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let request = VideoResolveRequest {
        source: VideoResolveSource::Uri(LispString::from_utf8("https://example.com/video.mp4")),
        loop_count: 0,
        autoplay: false,
    };

    let resolved = neovm_core::emacs_core::DisplayHost::request_video(&host, request);

    #[cfg(feature = "video")]
    {
        let resolved = resolved.expect("request video").expect("video handle");
        let commands: Vec<_> = cmd_rx.try_iter().collect();
        assert_eq!(commands.len(), 1);
        assert!(matches!(
            &commands[0],
            RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Open {
                id,
                request,
            })) if *id == resolved.video_id
                && matches!(&request.source, VideoSource::Uri(uri) if uri == "https://example.com/video.mp4")
                && request.loop_mode == LoopMode::Off
                && request.initial_playback == InitialPlayback::Paused
        ));
    }
    #[cfg(not(feature = "video"))]
    {
        assert_eq!(resolved, Ok(None));
        assert!(
            cmd_rx.is_empty(),
            "unsupported video must publish no command"
        );
    }
}

#[test]
fn primary_display_host_video_session_lifecycle_respects_compiled_capability() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let open = VideoOpenRequest {
        source: VideoSource::File("movie.mp4".into()),
        loop_mode: LoopMode::Infinite,
        initial_playback: InitialPlayback::Playing,
    };

    #[cfg(feature = "video")]
    {
        let id = neovm_core::emacs_core::DisplayHost::create_video(&host, open.clone())
            .expect("create video session");
        neovm_core::emacs_core::DisplayHost::control_video(&host, id, PlaybackAction::Pause)
            .expect("pause video session");
        neovm_core::emacs_core::DisplayHost::destroy_video(&host, id).expect("close video session");

        let commands: Vec<_> = cmd_rx.try_iter().collect();
        assert_eq!(commands.len(), 3);
        assert!(matches!(
            &commands[0],
            RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Open {
                id: opened,
                request,
            })) if *opened == id && *request == open
        ));
        assert!(matches!(
            &commands[1],
            RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Control {
                id: controlled,
                action: PlaybackAction::Pause,
            })) if *controlled == id
        ));
        assert!(matches!(
            &commands[2],
            RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Close { id: closed }))
                if *closed == id
        ));
    }
    #[cfg(not(feature = "video"))]
    {
        let unsupported = "native video support is not compiled into this Neomacs build";
        assert_eq!(
            neovm_core::emacs_core::DisplayHost::create_video(&host, open),
            Err(unsupported.to_owned())
        );
        let id = neomacs_display_protocol::VideoId::new(1);
        assert_eq!(
            neovm_core::emacs_core::DisplayHost::control_video(&host, id, PlaybackAction::Pause),
            Err(unsupported.to_owned())
        );
        assert_eq!(
            neovm_core::emacs_core::DisplayHost::video_diagnostics(&host),
            Err(unsupported.to_owned())
        );
        assert_eq!(
            neovm_core::emacs_core::DisplayHost::begin_video_measurement_epoch(&host),
            Err(unsupported.to_owned())
        );
        assert_eq!(
            neovm_core::emacs_core::DisplayHost::destroy_video(&host, id),
            Ok(())
        );
        assert!(
            cmd_rx.is_empty(),
            "unsupported video must publish no command"
        );
    }
}

#[test]
fn primary_display_host_request_webkit_queues_create_and_load_once_with_stable_id() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let request = WebKitResolveRequest {
        source: WebKitResolveSource::Uri(LispString::from_utf8("https://example.com")),
        width: 400,
        height: 300,
    };

    let first = neovm_core::emacs_core::DisplayHost::request_webkit(&host, request.clone())
        .expect("request webkit")
        .expect("webkit handle");
    let second = neovm_core::emacs_core::DisplayHost::request_webkit(&host, request)
        .expect("request cached webkit")
        .expect("webkit handle");

    assert_eq!(first, second);
    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        &commands[0],
        RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Create(create)))
            if create.id == first.webview_id
                && create.initial_size.width() == 400
                && create.initial_size.height() == 300
                && matches!(
                    &create.initial_navigation,
                    Some(NavigationTarget::Uri(url)) if url == "https://example.com"
                )
    ));
}

#[test]
fn primary_display_host_preserves_file_navigation_as_a_typed_path() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let path = std::path::PathBuf::from("/tmp/neomacs web#view.html");
    let request = WebKitResolveRequest {
        source: WebKitResolveSource::File(LispString::from_utf8(path.to_string_lossy().as_ref())),
        width: 400,
        height: 300,
    };

    neovm_core::emacs_core::DisplayHost::request_webkit(&host, request)
        .expect("request file webkit")
        .expect("webkit handle");

    let command = cmd_rx.try_recv().expect("queued WebView create");
    assert!(matches!(
        command,
        RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Create(create)))
            if create.initial_navigation == Some(NavigationTarget::File(path))
    ));
}

#[test]
fn primary_display_host_xwidget_lifecycle_uses_explicit_xwidget_id() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    let id = WebViewId::new(42);
    neovm_core::emacs_core::DisplayHost::create_webkit_xwidget(&host, id, 400, 300)
        .expect("create xwidget");
    neovm_core::emacs_core::DisplayHost::load_webkit_xwidget_uri(
        &host,
        id,
        LispString::from_utf8("https://example.com"),
    )
    .expect("load xwidget");
    neovm_core::emacs_core::DisplayHost::resize_webkit_xwidget(&host, id, 320, 240)
        .expect("resize xwidget");
    neovm_core::emacs_core::DisplayHost::destroy_webkit_xwidget(&host, id)
        .expect("destroy xwidget");

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(commands.len(), 4);
    assert!(matches!(
        &commands[0],
        RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Create(create)))
            if create.id == id
                && create.initial_size.width() == 400
                && create.initial_size.height() == 300
    ));
    assert!(matches!(
        &commands[1],
        RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Navigate {
            id: command_id,
            target: NavigationTarget::Uri(url),
        })) if *command_id == id && url == "https://example.com"
    ));
    assert!(matches!(
        &commands[2],
        RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::SetModelSize {
            id: command_id,
            size,
        })) if *command_id == id && size.width() == 320 && size.height() == 240
    ));
    assert!(matches!(
        &commands[3],
        RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Close { id: command_id }))
            if *command_id == id
    ));
}

#[test]
fn bootstrap_gui_frame_adoption_routes_future_resizes_to_primary_window() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 843, 489, gui_display());
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();

    eval.set_display_host(Box::new(PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(843, 489),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    }));

    adopt_existing_primary_gui_frame(&mut eval).expect("bootstrap GUI frame should adopt");
    eval.eval_str("(set-frame-size (selected-frame) 132 42)")
        .expect("set-frame-size should succeed");

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert!(
        commands.iter().any(|cmd| matches!(
            cmd,
            RenderCommand::Window(WindowCommand::SetFrameWindowTitle {
                frame: FrameRef::Primary,
                ..
            })
        )),
        "expected bootstrap adoption to set the primary window title, got {commands:?}"
    );
    assert!(
        commands.iter().any(|cmd| matches!(
            cmd,
            RenderCommand::Window(WindowCommand::SetFrameGeometryHints {
                frame: FrameRef::Primary,
                ..
            })
        )),
        "expected bootstrap adoption to publish primary window geometry hints, got {commands:?}"
    );
    assert!(
        commands.iter().any(|cmd| matches!(
            cmd,
            RenderCommand::Window(WindowCommand::AdoptPrimaryFrame { .. })
        )),
        "expected bootstrap adoption to publish the primary frame identity, got {commands:?}"
    );
    assert!(
        commands.iter().any(|cmd| matches!(
            cmd,
            RenderCommand::Window(WindowCommand::ResizeWindow {
                frame: FrameRef::Primary,
                ..
            })
        )),
        "expected bootstrap resize to target the adopted primary window, got {commands:?}"
    );
}

#[test]
fn primary_window_resize_does_not_wait_for_host_acknowledgement() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let shared = shared_primary_window_size(843, 489);
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Adopted(FrameId(0x100000001)),
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: Arc::clone(&shared),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    let started = Instant::now();
    neovm_core::emacs_core::DisplayHost::resize_gui_frame(
        &mut host,
        GuiFrameHostRequest {
            resize_request_id: None,
            frame_id: FrameId(0x100000001),
            width: 1068,
            height: 1386,
            title: LispString::from_utf8("Neomacs"),
            visibility: FrameVisibility::Visible,
            decorated: true,
            geometry_hints: GuiFrameGeometryHints {
                base_width: 29,
                base_height: 31,
                min_width: 29,
                min_height: 31,
                width_inc: 13,
                height_inc: 31,
            },
            fullscreen: None,
            fullscreen_style: neomacs_display_protocol::NsFullscreenStyle::Native,
            override_redirect: false,
            background: None,
        },
    )
    .expect("primary resize should succeed");

    assert!(
        started.elapsed() < Duration::from_millis(10),
        "primary resize should stay asynchronous; geometry queries do the waiting"
    );

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert!(
        commands.iter().any(|cmd| matches!(
            cmd,
            RenderCommand::Window(WindowCommand::ResizeWindow {
                frame: FrameRef::Primary,
                width: 1068,
                height: 1386,
                ..
            })
        )),
        "expected primary resize command, got {commands:?}"
    );
}

#[test]
fn primary_window_display_host_forwards_visual_config_to_renderer() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Adopted(FrameId(0x100000001)),
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(843, 489),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    let mut config = neomacs_display_protocol::VisualConfig::default();
    config.cursor_blink.enabled = false;
    config.cursor_blink.interval = std::time::Duration::from_millis(250);
    neovm_core::emacs_core::DisplayHost::set_visual_config(&mut host, config)
        .expect("visual config command should forward");

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        &commands[0],
        RenderCommand::Config(ConfigCommand::SetVisualConfig(config))
            if !config.cursor_blink.enabled
                && config.cursor_blink.interval == std::time::Duration::from_millis(250)
    ));
}

#[test]
fn primary_window_display_host_forwards_chrome_controls_to_renderer() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Adopted(FrameId(0x100000001)),
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(843, 489),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    neovm_core::emacs_core::DisplayHost::set_scroll_indicators(&mut host, true)
        .expect("scroll indicator command should forward");
    neovm_core::emacs_core::DisplayHost::set_extra_spacing(&mut host, 4.0, 2.0)
        .expect("extra spacing command should forward");

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(commands.len(), 2);
    assert!(matches!(
        &commands[0],
        RenderCommand::Config(ConfigCommand::SetScrollIndicators { enabled: true })
    ));
    assert!(matches!(
        &commands[1],
        RenderCommand::Config(ConfigCommand::SetExtraSpacing {
            line_spacing,
            letter_spacing,
        }) if *line_spacing == 4.0 && *letter_spacing == 2.0
    ));
}

#[test]
fn primary_window_display_host_round_trips_clipboard_requests_through_renderer() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let worker = std::thread::spawn(move || {
        let RenderCommand::Clipboard(ClipboardCommand::SetSelection {
            selection,
            offer,
            reply,
            ..
        }) = cmd_rx.recv().unwrap()
        else {
            panic!("expected clipboard set command");
        };
        assert_eq!(selection, ClipboardSelection::Clipboard);
        assert_eq!(offer.text_payload().as_deref(), Some("copied"));
        reply.send(Ok(())).unwrap();

        let RenderCommand::Clipboard(ClipboardCommand::GetSelection {
            selection,
            request,
            reply,
            ..
        }) = cmd_rx.recv().unwrap()
        else {
            panic!("expected PRIMARY get command");
        };
        assert_eq!(selection, ClipboardSelection::Primary);
        assert_eq!(
            request,
            neomacs_display_protocol::SelectionRequest::Target(
                neomacs_display_protocol::SelectionTarget::from_known(
                    neomacs_display_protocol::KnownTarget::Utf8String
                )
            )
        );
        reply
            .send(Ok(neomacs_display_protocol::SelectionReply::Data(
                neomacs_display_protocol::SelectionValue::decoded("selected"),
            )))
            .unwrap();

        let RenderCommand::Clipboard(ClipboardCommand::GetOwnership {
            selection, reply, ..
        }) = cmd_rx.recv().unwrap()
        else {
            panic!("expected PRIMARY ownership command");
        };
        assert_eq!(selection, ClipboardSelection::Primary);
        reply.send(Ok(SelectionOwner::OtherProcess)).unwrap();
    });
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Adopted(FrameId(0x100000001)),
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(843, 489),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    neovm_core::emacs_core::DisplayHost::set_clipboard_text(&mut host, Some("copied"))
        .expect("clipboard set should round-trip through renderer");
    assert_eq!(
        neovm_core::emacs_core::DisplayHost::primary_selection_text(&mut host).unwrap(),
        Some(neomacs_display_protocol::SelectionValue::decoded(
            "selected"
        ))
    );
    assert_eq!(
        neovm_core::emacs_core::DisplayHost::primary_selection_owner(&mut host).unwrap(),
        SelectionOwner::OtherProcess
    );
    worker.join().unwrap();
}

#[test]
fn tty_display_host_reports_clipboard_as_unsupported() {
    let mut host = TtyPopupDisplayHost::new(Default::default());

    assert_eq!(
        neovm_core::emacs_core::DisplayHost::set_clipboard_text(&mut host, Some("copied")),
        Err("system clipboard is unavailable in TTY mode".to_owned())
    );
    assert_eq!(
        neovm_core::emacs_core::DisplayHost::clipboard_text(&mut host),
        Err("system clipboard is unavailable in TTY mode".to_owned())
    );
    assert_eq!(
        neovm_core::emacs_core::DisplayHost::set_primary_selection_text(
            &mut host,
            Some("selected")
        ),
        Err("PRIMARY selection is unavailable in TTY mode".to_owned())
    );
    assert_eq!(
        neovm_core::emacs_core::DisplayHost::primary_selection_text(&mut host),
        Err("PRIMARY selection is unavailable in TTY mode".to_owned())
    );
    assert_eq!(
        neovm_core::emacs_core::DisplayHost::primary_selection_owner(&mut host),
        Err("PRIMARY selection is unavailable in TTY mode".to_owned())
    );
}

#[test]
fn redisplay_title_sync_formats_frame_title_format_for_primary_window() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 843, 489, gui_display());
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();

    eval.set_display_host(Box::new(PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(843, 489),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    }));

    adopt_existing_primary_gui_frame(&mut eval).expect("bootstrap GUI frame should adopt");
    let _ = cmd_rx.try_iter().collect::<Vec<_>>();

    eval.eval_str(r#"(setq frame-title-format "oracle-title")"#)
        .expect("frame-title-format should set");
    sync_live_gui_frame_titles(&mut eval);

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert!(
        commands.iter().any(|cmd| matches!(
            cmd,
            RenderCommand::Window(WindowCommand::SetFrameWindowTitle {
                frame: FrameRef::Primary,
                title
            }) if title == "oracle-title"
        )),
        "expected redisplay title sync to publish the formatted primary title, got {commands:?}"
    );

    // GNU `ns_implicitly_set_name` (`src/nsfns.m:536`): with
    // `ns-use-proxy-icon' a new title brings the icon of the buffer's file.
    // Setting an unbound variable here stands for the NS surface, which is the
    // only one that binds it.
    let mut files_after = |form: &str| -> Vec<String> {
        eval.eval_str(form).expect("form evaluates");
        sync_live_gui_frame_titles(&mut eval);
        cmd_rx
            .try_iter()
            .filter_map(|command| match command {
                RenderCommand::Window(WindowCommand::SetFrameRepresentedFile {
                    frame: FrameRef::Primary,
                    file,
                }) => Some(file),
                _ => None,
            })
            .collect()
    };
    let visit = r#"(progn (setq ns-use-proxy-icon t
                                 buffer-file-name "/tmp/neo proxy.txt"
                                 frame-title-format "with file"))"#;
    assert_eq!(files_after(visit), ["/tmp/neo proxy.txt"]);
    assert_eq!(
        files_after("(setq buffer-file-name nil)"),
        [""; 0],
        "the icon follows the title, not the file name"
    );
    assert_eq!(files_after(r#"(setq frame-title-format "no file")"#), [""]);
    assert_eq!(
        files_after(r#"(setq ns-use-proxy-icon nil frame-title-format "off")"#),
        [""; 0]
    );
    drop(files_after);
    // Test `title_bar_file` directly before `modify-frame-parameters` caches
    // the new title, proving the explicit-name and explicit-title guards hold
    // independently of title-cache deduplication.
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .id;
    eval.eval_str(
        r#"(progn (setq ns-use-proxy-icon t
                        buffer-file-name "/tmp/neo proxy.txt"))"#,
    )
    .expect("restore visited file");
    assert!(matches!(
        super::super::title_bar_file(&eval, frame_id),
        super::super::TitleBarFile::Show(Some(path))
            if path.as_utf8_str() == Some("/tmp/neo proxy.txt")
    ));
    eval.eval_str(r#"(modify-frame-parameters nil '((name . "mine")))"#)
        .expect("set explicit frame name");
    assert_eq!(
        super::super::title_bar_file(&eval, frame_id),
        super::super::TitleBarFile::Unchanged
    );
    eval.eval_str(r#"(modify-frame-parameters nil '((name . nil) (title . "explicit")))"#)
        .expect("set explicit frame title");
    assert_eq!(
        super::super::title_bar_file(&eval, frame_id),
        super::super::TitleBarFile::Unchanged
    );
    // Clear the explicit title and confirm `Show` returns before disabling
    // `ns-use-proxy-icon` so the explicit-title guard cannot mask the option check.
    eval.eval_str(r#"(modify-frame-parameters nil '((title . nil)))"#)
        .expect("clear explicit frame title");
    assert!(matches!(
        super::super::title_bar_file(&eval, frame_id),
        super::super::TitleBarFile::Show(Some(path))
            if path.as_utf8_str() == Some("/tmp/neo proxy.txt")
    ));
    eval.eval_str(r#"(setq ns-use-proxy-icon nil)"#)
        .expect("disable proxy icon");
    assert_eq!(
        super::super::title_bar_file(&eval, frame_id),
        super::super::TitleBarFile::Unchanged
    );
}

#[test]
fn frame_host_title_formats_the_restored_runtime_system_name() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 843, 489, gui_display());
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    eval.set_display_host(Box::new(PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(843, 489),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    }));
    let expected_system_name: String = hostname::get()
        .expect("OS hostname")
        .to_string_lossy()
        .chars()
        .map(|character| match character {
            ' ' | '\t' => '-',
            other => other,
        })
        .collect();

    adopt_existing_primary_gui_frame(&mut eval).expect("bootstrap GUI frame should adopt");
    let _ = cmd_rx.try_iter().collect::<Vec<_>>();
    eval.eval_str(r#"(setq frame-title-format '("host:" system-name))"#)
        .expect("frame-title-format should set");
    sync_live_gui_frame_titles(&mut eval);

    let expected_title = format!("host:{expected_system_name}");
    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert!(
        commands.iter().any(|command| matches!(
            command,
            RenderCommand::Window(WindowCommand::SetFrameWindowTitle {
                frame: FrameRef::Primary,
                title,
            }) if title == &expected_title
        )),
        "restored runtime hostname must reach the native title command; got {commands:?}"
    );
}

#[test]
fn tty_terminal_host_delete_terminal_sends_shutdown() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = TtyTerminalHost::new(cmd_tx);

    host.delete_terminal(&[])
        .expect("delete terminal should succeed");

    match cmd_rx
        .try_recv()
        .expect("shutdown command should be queued")
    {
        RenderCommand::Lifecycle(LifecycleCommand::Shutdown) => {}
        other => panic!("expected Shutdown, got {other:?}"),
    }
}

#[test]
fn current_layout_frame_follows_selected_frame() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let b1 = eval.buffer_manager_view_mut().create_buffer("*one*");
    let b2 = eval.buffer_manager_view_mut().create_buffer("*two*");
    let f1 = eval.frame_manager_mut().create_frame("F1", 80, 24, b1);
    let f2 = eval.frame_manager_mut().create_frame("F2", 80, 24, b2);

    assert_eq!(current_layout_frame_id(&eval), Some(f1));
    assert!(eval.frame_manager_mut().select_frame(f2));
    assert_eq!(current_layout_frame_id(&eval), Some(f2));
}

#[test]
fn current_layout_frame_tracks_surrogate_after_bootstrap_frame_deletion() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let b1 = eval.buffer_manager_view_mut().create_buffer("*one*");
    let b2 = eval.buffer_manager_view_mut().create_buffer("*two*");
    let f1 = eval.frame_manager_mut().create_frame("F1", 80, 24, b1);
    let f2 = eval.frame_manager_mut().create_frame("F2", 80, 24, b2);

    assert_eq!(current_layout_frame_id(&eval), Some(f1));
    assert!(eval.frame_manager_mut().delete_frame(f1).was_deleted());
    assert_eq!(current_layout_frame_id(&eval), Some(f2));
}

#[test]
fn publish_gui_frame_sends_opening_frame_before_startup_lisp() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
    let comms = neomacs_display_runtime::thread_comm::ThreadComms::new();
    let (frame_tx, frame_rx) = (comms.frame_tx, comms.frame_rx);
    let active_before = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.active_presentation());

    publish_gui_frame(&mut eval, &frame_tx, None);

    let display_state = frame_rx
        .try_recv()
        .expect("opening GUI frame should be published");
    assert_eq!(current_layout_frame_id(&eval), Some(frame_id));
    assert_eq!(display_state.frame_placement.parent(), None);
    assert!(display_state.frame_cols > 0);
    assert!(display_state.frame_rows > 0);
    assert!(
        !display_state.window_matrices.is_empty(),
        "opening GUI frame should carry at least one window matrix"
    );
    let presentation =
        neovm_core::window::geometry::PresentationId::new(display_state.presentation_id.get());
    let frame = eval.frame_manager().get(frame_id).expect("published frame");
    assert_eq!(frame.active_presentation(), active_before);
    assert!(frame.is_display_presentation_prepared(presentation));
}

/// A daemon boots with the headless redisplay, which renders only auxiliary
/// terminals. When a graphical connection opens later, its install has to
/// replace that redisplay with one that publishes GUI frames. Before it did,
/// the window was created but the render thread never received a frame.
#[test]
fn late_gui_install_publishes_frames_that_the_daemon_redisplay_did_not() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    // What a daemon installs at boot.
    let secondary_ttys = super::super::secondary_tty::SecondaryTtyRegistry::default();
    let boot_registry = secondary_ttys.clone();
    super::super::frame_layout::install_headless_tty_redisplay(
        &mut eval,
        Some(Box::new(move |eval| boot_registry.render_selected(eval))),
    );
    let comms = neomacs_display_runtime::thread_comm::ThreadComms::new();
    eval.redisplay_with_force(true)
        .expect("daemon boot redisplay");

    // What the late connection's install runs.
    install_gui_redisplay(
        &mut eval,
        &gui_display(),
        comms.frame_tx.clone(),
        &comms.cmd_tx,
        None,
        secondary_ttys,
    );
    eval.redisplay_with_force(true)
        .expect("redisplay after the late install");
    let published = comms
        .frame_rx
        .try_recv()
        .expect("the late install's redisplay publishes the GUI frame");
    assert_eq!(FrameId(published.frame_placement.frame().get()), frame_id);
}

/// The redisplay a late connection installs replaces the daemon's, so it has
/// to keep painting `neomacsclient -t` terminals itself: a selected frame on
/// such a terminal goes to its device, and the render thread gets nothing.
#[cfg(target_os = "linux")]
#[test]
fn late_gui_redisplay_still_renders_a_selected_secondary_tty() {
    use neovm_core::emacs_core::terminal::pure::TtyFrameHostFactory as _;
    use std::io::Read as _;
    use std::os::fd::AsRawFd as _;

    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let gui_frame = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, gui_frame, &gui_startup());

    let mut master = std::fs::File::from(
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .expect("posix_openpt"),
    );
    rustix::pty::grantpt(&master).expect("grantpt");
    rustix::pty::unlockpt(&master).expect("unlockpt");
    let path = rustix::pty::ptsname(&master, Vec::new())
        .expect("ptsname")
        .to_string_lossy()
        .into_owned();
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .expect("open slave");
    // Small enough that one paint fits in the PTY buffer without a reader.
    rustix::termios::tcsetwinsize(
        &slave,
        rustix::termios::Winsize {
            ws_row: 4,
            ws_col: 10,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .expect("set PTY size");
    // SAFETY: `master` is a live owned descriptor; adding O_NONBLOCK keeps
    // its other flags.
    unsafe {
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
        assert!(flags >= 0);
        assert_eq!(
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK),
            0
        );
    }
    let mut drain = || {
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(n) = master.read(&mut chunk) {
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..n]);
        }
        bytes
    };

    const TERMINAL: u64 = 11;
    let secondary_ttys = super::super::secondary_tty::SecondaryTtyRegistry::default();
    let input = neovm_core::host_input::HostInputPublisher::install(&mut eval);
    let mut factory = super::super::secondary_tty::SecondaryTtyFactory::new(
        secondary_ttys.clone(),
        input,
        eval.quit_requested.clone(),
    );
    let buffer = eval.buffer_manager_view_mut().create_buffer("*client*");
    let tty_frame = eval
        .frame_manager_mut()
        .create_frame_on_terminal("client", TERMINAL, 10, 4, buffer);
    let request = neovm_core::emacs_core::terminal::pure::TtyFrameOpenRequest::new(
        TERMINAL,
        tty_frame,
        path,
        "xterm-256color".to_string(),
    )
    .expect("TTY open request");
    let _host = factory.open_tty(request).expect("open the client terminal");
    assert!(eval.frame_manager_mut().select_frame(tty_frame));
    let _ = drain();

    let comms = neomacs_display_runtime::thread_comm::ThreadComms::new();
    install_gui_redisplay(
        &mut eval,
        &gui_display(),
        comms.frame_tx.clone(),
        &comms.cmd_tx,
        None,
        secondary_ttys.clone(),
    );
    eval.redisplay_with_force(true)
        .expect("redisplay with the client terminal selected");

    assert!(
        !drain().is_empty(),
        "the shared GUI redisplay paints the selected client terminal"
    );
    assert!(
        comms.frame_rx.try_recv().is_err(),
        "a client terminal pass publishes nothing to the render thread"
    );
    secondary_ttys.close_all();
    drop(slave);
}

#[test]
fn bounded_worker_handle_bounds_join_when_captured_teardown_stalls_on_panic_unwind() {
    use super::super::{BoundedJoinOutcome, BoundedWorkerHandle};

    struct BlockingDropGuard {
        drop_entered_tx: Option<crossbeam_channel::Sender<()>>,
        release_rx: crossbeam_channel::Receiver<()>,
        drop_finished_tx: Option<crossbeam_channel::Sender<()>>,
    }

    impl Drop for BlockingDropGuard {
        fn drop(&mut self) {
            if let Some(tx) = self.drop_entered_tx.take() {
                let _ = tx.send(());
            }
            let _ = self.release_rx.recv_timeout(Duration::from_secs(5));
            if let Some(tx) = self.drop_finished_tx.take() {
                let _ = tx.send(());
            }
        }
    }

    let (drop_entered_tx, drop_entered_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    let (drop_finished_tx, drop_finished_rx) = crossbeam_channel::bounded(1);
    let captured_guard = BlockingDropGuard {
        drop_entered_tx: Some(drop_entered_tx),
        release_rx,
        drop_finished_tx: Some(drop_finished_tx),
    };

    let worker = BoundedWorkerHandle::spawn("test-stalled-unwind", move || {
        // Mirror `render_font_observer_owner`: captured by the closure and
        // dropped only during unwind when the render loop panics.
        let _keep_capture = &captured_guard;
        panic!("simulated render loop panic before explicit teardown");
    })
    .expect("spawn bounded worker");

    drop_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("captured teardown drop should begin during panic unwind");

    let started = std::time::Instant::now();
    let outcome = worker.join_bounded(Duration::from_millis(60));
    let elapsed = started.elapsed();
    assert_eq!(
        outcome,
        BoundedJoinOutcome::TimedOut,
        "join_bounded must time out rather than block indefinitely when captured teardown stalls during unwind"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "join_bounded should return promptly after its bound, took {elapsed:?}"
    );

    let _ = release_tx.send(());
    drop_finished_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("captured teardown finishes cleanly once released");
}

#[test]
fn bounded_worker_handle_joins_after_normal_and_panic_teardown() {
    use super::super::{BoundedJoinOutcome, BoundedWorkerHandle};

    struct FlagOnDrop(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for FlagOnDrop {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    let normal_dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let guard = FlagOnDrop(Arc::clone(&normal_dropped));
    let worker = BoundedWorkerHandle::spawn("test-normal-exit", move || {
        let _keep = &guard;
    })
    .expect("spawn normal worker");
    assert_eq!(
        worker.join_bounded(Duration::from_secs(2)),
        BoundedJoinOutcome::Joined
    );
    assert!(normal_dropped.load(std::sync::atomic::Ordering::Acquire));

    let panic_dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let guard = FlagOnDrop(Arc::clone(&panic_dropped));
    let worker = BoundedWorkerHandle::spawn("test-panic-exit", move || {
        let _keep = &guard;
        panic!("simulated worker panic with fast teardown");
    })
    .expect("spawn panicking worker");
    assert_eq!(
        worker.join_bounded(Duration::from_secs(2)),
        BoundedJoinOutcome::Joined
    );
    assert!(panic_dropped.load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn publish_gui_frame_sends_every_visible_top_level_frame_tree() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let selected = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, selected, &gui_startup());

    let second_buffer = eval
        .buffer_manager_view_mut()
        .create_buffer("*second-frame*");
    let second = eval
        .frame_manager_mut()
        .create_frame("second", 960, 640, second_buffer);
    eval.frame_manager_mut()
        .get_mut(second)
        .expect("second frame")
        .set_window_system(Some(Value::symbol("neo")));
    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(selected),
        "creating another top-level frame must not make it selected"
    );

    super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
    let comms = neomacs_display_runtime::thread_comm::ThreadComms::new();
    let (frame_tx, frame_rx) = (comms.frame_tx, comms.frame_rx);

    publish_gui_frame(&mut eval, &frame_tx, None);

    let mut published = frame_rx
        .try_iter()
        .map(|state| FrameId(state.frame_placement.frame().get()))
        .collect::<Vec<_>>();
    published.sort_by_key(|frame_id| frame_id.0);
    assert_eq!(published, vec![selected, second]);
}

/// One dirty redisplay evaluates a tool-bar item `:filter` once.
///
/// `note_redisplayed_linux_tool_bar` used to collect before layout while the
/// selected window was still chrome-dirty, so the filter ran again. Layout
/// is the collection GNU's `update_tool_bar` corresponds to. An allocated
/// bar must not add another pass.
#[cfg(target_os = "linux")]
#[test]
fn allocated_tool_bar_redisplay_evaluates_item_filter_once() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());
    eval.set_variable("n827-filter-count", Value::fixnum(0));
    eval.eval_str(
        r#"(setq tool-bar-map
             (let ((map (make-sparse-keymap)))
               (define-key map [n827]
                 '(menu-item "N827" ignore
                    :filter (lambda (cmd)
                              (setq n827-filter-count (1+ n827-filter-count))
                              cmd)))
               map))"#,
    )
    .expect("install a counting tool-bar filter");
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
        assert!(frame.tool_bar_height > 0);
        frame.toolkit_tool_bar = neovm_core::window::ToolkitToolBar::Allocated;
    }
    let window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    eval.mark_chrome_dirty_window(window);

    super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
    let comms = neomacs_display_runtime::thread_comm::ThreadComms::new();
    publish_gui_frame(&mut eval, &comms.frame_tx, None);
    assert!(
        comms.frame_rx.try_recv().is_ok(),
        "the dirty redisplay publishes the frame"
    );

    let count = |eval: &Context| {
        eval.default_value_only_by_name("n827-filter-count")
            .expect("filter counter")
    };
    assert_eq!(
        count(&eval),
        Value::fixnum(1),
        "an allocated dirty redisplay runs the tool-bar :filter once"
    );

    eval.frame_manager_mut()
        .get_mut(frame_id)
        .unwrap()
        .toolkit_tool_bar = neovm_core::window::ToolkitToolBar::Unallocated {
        explicit_size_omitted: false,
    };
    eval.mark_chrome_dirty_window(window);
    publish_gui_frame(&mut eval, &comms.frame_tx, None);
    let _ = comms.frame_rx.try_recv();
    assert_eq!(
        count(&eval),
        Value::fixnum(2),
        "an unallocated dirty redisplay evaluates the tool-bar :filter once in layout and reuses the cached items for allocation"
    );
    assert!(
        matches!(
            eval.frame_manager()
                .get(frame_id)
                .expect("frame")
                .toolkit_tool_bar,
            neovm_core::window::ToolkitToolBar::Allocated
        ),
        "the unallocated redisplay must transition the toolkit tool bar to Allocated"
    );
}

/// A non-selected frame allocates its tool bar on its own redisplay.
///
/// GNU `prepare_menu_bars` calls `update_tool_bar` for every frame when
/// `all_windows` is set (`xdisp.c:14328-14350`). `update_tool_bar` selects
/// that frame only while it builds items (`xdisp.c:15698-15709`). An explicit
/// size taken before that redisplay still omits `FRAME_TOOLBAR_HEIGHT`
/// (`gtkutil.c:1181-1182`).
#[cfg(target_os = "linux")]
#[test]
fn second_unselected_frame_allocates_its_tool_bar_on_its_own_redisplay() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let selected = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, selected, &gui_startup());

    let second_buffer = eval
        .buffer_manager_view_mut()
        .create_buffer("*second-frame*");
    let second = eval
        .frame_manager_mut()
        .create_frame("second", 960, 640, second_buffer);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(second)
            .expect("second frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.displays_chrome = true;
        frame.char_width = 8.0;
        frame.char_height = 16.0;
        frame.font_pixel_size = 14.0;
        for (key, value) in [
            ("vertical-scroll-bars", Value::NIL),
            ("horizontal-scroll-bars", Value::NIL),
            ("left-fringe", Value::fixnum(0)),
            ("right-fringe", Value::fixnum(0)),
            ("internal-border-width", Value::fixnum(0)),
            ("menu-bar-lines", Value::fixnum(1)),
            ("tool-bar-lines", Value::fixnum(1)),
            ("tab-bar-lines", Value::fixnum(0)),
            ("min-width", Value::fixnum(10)),
            ("min-height", Value::fixnum(5)),
        ] {
            frame.set_parameter(Value::symbol(key), value);
        }
        frame.sync_bar_heights_from_parameters();
    }
    let (menu_height, tool_height) = {
        let frame = eval.frame_manager().get(second).expect("second frame");
        assert!(
            frame.tool_bar_height > 0,
            "frame 2 projects a tool-bar band"
        );
        assert_eq!(
            frame.toolkit_tool_bar,
            neovm_core::window::ToolkitToolBar::Unallocated {
                explicit_size_omitted: false
            }
        );
        (frame.menu_bar_height, frame.tool_bar_height)
    };
    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(selected),
        "creating another top-level frame must not make it selected"
    );

    let requests = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(RecordingResizeHost {
        requests: Rc::clone(&requests),
    }));
    eval.set_variable("n827-other", Value::make_frame(second.0));
    eval.eval_str(
        r#"(progn
            (setq frame-inhibit-implied-resize t)
            (setq-default tool-bar-map
              (let ((map (make-sparse-keymap)))
                (define-key map [n827] '(menu-item "N827" ignore))
                map))
            (setq tool-bar-map (default-value 'tool-bar-map))
            (with-current-buffer "*second-frame*"
              (setq tool-bar-map (default-value 'tool-bar-map)))
            (set-frame-size n827-other 90 40))"#,
    )
    .expect("explicit size on the unselected frame");

    let request = {
        let recorded = requests.borrow();
        assert_eq!(
            recorded.len(),
            1,
            "the unselected frame sends one explicit size"
        );
        assert_eq!(recorded[0].frame_id, second);
        recorded[0].clone()
    };
    assert_eq!(
        (request.width, request.height),
        (720, 640 + menu_height),
        "frame 2's explicit size omits its {tool_height}px tool bar"
    );
    assert_eq!(
        eval.frame_manager().get(second).unwrap().toolkit_tool_bar,
        neovm_core::window::ToolkitToolBar::Unallocated {
            explicit_size_omitted: true
        }
    );
    eval.apply_resize_input_event(request.width, request.height, 1.0, second.0, false)
        .expect("host applies the omitted size");
    assert_eq!(
        eval.frame_manager().get(second).unwrap().toolkit_tool_bar,
        neovm_core::window::ToolkitToolBar::Unallocated {
            explicit_size_omitted: true
        },
        "applying the size keeps the bar omitted until this frame redisplays"
    );
    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(selected)
    );

    super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
    let comms = neomacs_display_runtime::thread_comm::ThreadComms::new();
    publish_gui_frame(&mut eval, &comms.frame_tx, None);

    let mut published = comms
        .frame_rx
        .try_iter()
        .map(|state| FrameId(state.frame_placement.frame().get()))
        .collect::<Vec<_>>();
    published.sort_by_key(|frame_id| frame_id.0);
    assert_eq!(published, vec![selected, second]);
    assert_eq!(
        eval.frame_manager().get(selected).unwrap().toolkit_tool_bar,
        neovm_core::window::ToolkitToolBar::Allocated,
        "the selected frame allocates on this redisplay"
    );
    assert_eq!(
        eval.frame_manager().get(second).unwrap().toolkit_tool_bar,
        neovm_core::window::ToolkitToolBar::Allocated,
        "the unselected frame allocates on its own redisplay"
    );
    assert_eq!(
        requests.borrow().len(),
        1,
        "inhibit t reflows the omitted frame inside the explicit outer size"
    );
    assert_eq!(
        eval.frame_manager().get(second).unwrap().height,
        request.height,
        "the second frame's outer pixels stay the size that omitted the bar"
    );
    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(selected),
        "publishing the second frame must not select it"
    );
}

#[test]
fn rejected_gui_frame_is_discarded_instead_of_becoming_active() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
    let comms = neomacs_display_runtime::thread_comm::ThreadComms::new();
    let (frame_tx, frame_rx) = (comms.frame_tx, comms.frame_rx);
    drop(frame_rx);

    publish_gui_frame(&mut eval, &frame_tx, None);

    let frame = eval.frame_manager().get(frame_id).expect("rejected frame");
    assert_eq!(frame.active_presentation(), None);
    assert!(!frame.has_prepared_display_presentations());
}

#[test]
fn early_cli_handles_gnu_c_owned_help_and_version_options() {
    assert_eq!(
        classify_early_cli_action(
            ["./target/release-fast/neomacs", "--help"]
                .into_iter()
                .map(str::to_string)
        ),
        Some(EarlyCliAction::PrintHelp {
            program: "./target/release-fast/neomacs".to_string()
        })
    );
    assert_eq!(
        classify_early_cli_action(
            ["./target/release-fast/neomacs", "-version"]
                .into_iter()
                .map(str::to_string)
        ),
        Some(EarlyCliAction::PrintVersion)
    );
    assert_eq!(
        classify_early_cli_action(
            ["./target/release-fast/neomacs", "--fingerprint"]
                .into_iter()
                .map(str::to_string)
        ),
        Some(EarlyCliAction::PrintFingerprint)
    );
    assert_eq!(
        classify_early_cli_action(
            ["./target/release-fast/neomacs", "--", "--help"]
                .into_iter()
                .map(str::to_string)
        ),
        None
    );
}

#[test]
fn early_cli_help_uses_invoked_program_name_and_gnu_style_usage() {
    let help = render_help_text("/tmp/neomacs");
    assert!(help.starts_with("Usage: /tmp/neomacs [OPTION-OR-FILENAME]...\n\n"));
    assert!(help.contains("--help                          display this help and exit"));
    assert!(help.contains("--fingerprint                   output fingerprint and exit"));
    assert!(help.contains("--quick, -Q                 equivalent to:"));
}

#[test]
fn early_cli_version_reports_neomacs_identity() {
    let version = render_version_text();
    assert!(version.starts_with(&format!(
        "Neomacs {}\nGit commit: ",
        neomacs_display_runtime::VERSION
    )));
    let revision = version
        .lines()
        .find_map(|line| line.strip_prefix("Git commit: "))
        .expect("Git revision line");
    let revision = revision
        .split_once(' ')
        .map_or(revision, |(revision, _)| revision);
    assert!(
        revision == "unknown"
            || ((revision.len() == 40 || revision.len() == 64)
                && revision.bytes().all(|byte| byte.is_ascii_hexdigit())),
        "Git revision should be a complete hexadecimal object ID or an explicit fallback: {revision}"
    );
    assert!(version.contains("Source date: "));
    assert!(version.contains("Build: "));
    assert!(version.contains(" with rustc "));
    assert!(version.contains("Standalone Rust binary for Neomacs"));
}

#[test]
fn early_cli_fingerprint_reports_shared_pdump_fingerprint() {
    assert_eq!(
        render_fingerprint_text(),
        format!("{}\n", neovm_core::emacs_core::pdump::fingerprint_hex())
    );
}

#[test]
fn startup_image_error_renderer_surfaces_heapless_payload() {
    let payload = Value::symbol(intern(
        "failed to load final image /tmp/neomacs.pdump: boom",
    ));
    let err = EvalError::signal(intern("error"), vec![payload], Some(payload));

    assert_eq!(
        render_startup_image_error(&err),
        "failed to load final image /tmp/neomacs.pdump: boom"
    );
}

#[test]
fn startup_option_parser_promotes_nw_and_strips_c_owned_display_flags() {
    let parsed = parse_startup_options(
        [
            "neomacs",
            "-nw",
            "--display",
            ":1",
            "--terminal=/dev/pts/7",
            "README.md",
        ]
        .into_iter()
        .map(str::to_string),
    )
    .expect("startup options should parse");

    assert_eq!(parsed.frontend, FrontendKind::Tty);
    assert!(!parsed.noninteractive);
    assert_eq!(
        parsed.terminal_device.as_deref(),
        Some("/dev/pts/7".as_ref())
    );
    assert_eq!(parsed.forwarded_args, vec!["neomacs", "README.md"]);
}

#[test]
fn startup_option_parser_promotes_batch_to_noninteractive_and_strips_batch_flag() {
    let parsed = parse_startup_options(
        ["neomacs", "--batch", "-Q", "--eval", "(princ 1)"]
            .into_iter()
            .map(str::to_string),
    )
    .expect("startup options should parse");

    assert_eq!(parsed.frontend, FrontendKind::Tty);
    assert!(parsed.noninteractive);
    assert_eq!(
        parsed.forwarded_args,
        vec!["neomacs", "-Q", "--eval", "(princ 1)"]
    );
}

#[test]
fn batch_tty_mode_does_not_spawn_input_reader() {
    let batch = tty_batch_startup_with_args(&["-Q"]);
    assert!(!should_enable_live_tty_io(&batch));

    let interactive = StartupOptions {
        frontend: FrontendKind::Tty,
        noninteractive: false,
        ..batch
    };
    assert!(should_enable_live_tty_io(&interactive));
}

#[test]
fn batch_tty_mode_leaves_redisplay_callback_unset() {
    let batch = tty_batch_startup_with_args(&["-Q"]);
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    maybe_install_tty_redisplay_callback(&mut eval, &batch);
    assert!(
        eval.redisplay_fn.is_none(),
        "batch tty should not install a live redisplay callback"
    );
    drop(eval);

    let interactive = StartupOptions {
        frontend: FrontendKind::Tty,
        noninteractive: false,
        ..batch
    };
    let mut interactive_eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    maybe_install_tty_redisplay_callback(&mut interactive_eval, &interactive);
    assert!(
        interactive_eval.redisplay_fn.is_some(),
        "interactive tty should install a redisplay callback"
    );
}

#[test]
fn configure_gnu_startup_state_marks_bootstrap_gui_frame_as_initial_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let terminal_frame = eval
        .default_value_only_by_name("terminal-frame")
        .expect("terminal-frame");
    let Some(terminal_frame_id) = terminal_frame.as_frame_id() else {
        panic!("GUI startup should seed a hidden terminal frame, got {terminal_frame:?}");
    };
    let terminal_frame_id = FrameId(terminal_frame_id);
    let terminal_frame = eval
        .frame_manager()
        .get(terminal_frame_id)
        .expect("hidden terminal frame");

    assert_eq!(
        terminal_frame.visibility,
        FrameVisibility::Invisible,
        "GNU frame-initialize should delete a hidden terminal frame, not the opening GUI frame"
    );
    assert!(
        terminal_frame.effective_window_system().is_none(),
        "hidden startup terminal frame must stay non-GUI"
    );
    assert_eq!(
        terminal_frame.parameter("display-type"),
        Some(Value::symbol("color")),
        "hidden startup terminal frame should use TTY face classification"
    );
    assert_eq!(
        terminal_frame.parameter("background-mode"),
        Some(Value::symbol(detect_tty_background_mode())),
        "hidden startup terminal frame should use TTY background classification"
    );
    assert_eq!(
        eval.default_value_only_by_name("frame-initial-frame")
            .and_then(|value| value.as_frame_id()),
        Some(frame_id.0)
    );
    assert_eq!(
        eval.default_value_only_by_name("frame-initial-frame-alist"),
        Some(Value::list(vec![Value::cons(
            Value::symbol("window-system"),
            Value::symbol("neo"),
        )]))
    );
    assert_eq!(
        eval.default_value_only_by_name("default-minibuffer-frame")
            .and_then(|value| value.as_frame_id()),
        Some(frame_id.0)
    );
}

#[test]
fn configure_gnu_startup_state_defers_current_window_system_until_gui_creation() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let terminal_frame = super::super::bootstrap_gui_startup_terminal(&mut eval);
    configure_gnu_startup_state(&mut eval, terminal_frame, &gui_startup());

    assert_eq!(
        eval.default_value_only_by_name("window-system"),
        Some(Value::NIL)
    );
    assert_eq!(
        eval.default_value_only_by_name("initial-window-system"),
        Some(Value::symbol("neo"))
    );
}

#[test]
fn bootstrap_gui_startup_terminal_reuses_existing_scratch_buffer() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let existing_scratch = eval
        .buffer_manager()
        .find_buffer_by_name("*scratch*")
        .expect("new context already contains *scratch*");
    assert!(
        eval.frame_manager().selected_frame().is_none(),
        "pdump-like startup begins without a selected frame"
    );

    let terminal_frame = super::super::bootstrap_gui_startup_terminal(&mut eval);

    let scratch_ids: Vec<_> = eval
        .buffer_manager()
        .buffer_list()
        .into_iter()
        .filter(|id| {
            eval.buffer_manager()
                .get(*id)
                .is_some_and(|buf| buf.name_runtime_string_owned() == "*scratch*")
        })
        .collect();
    assert_eq!(
        scratch_ids,
        vec![existing_scratch],
        "GUI startup terminal bootstrap must reuse the existing *scratch* buffer instead of duplicating it"
    );
    let frame = eval
        .frame_manager()
        .get(terminal_frame)
        .expect("initial terminal frame");
    assert_eq!(
        frame
            .find_window(frame.selected_window)
            .and_then(|win| win.buffer_id()),
        Some(existing_scratch)
    );
}

#[test]
fn gui_startup_terminal_frame_uses_separate_terminal_owner() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager_view_mut().create_buffer("*scratch*");
    let gui_frame_id = eval
        .frame_manager_mut()
        .create_frame("F1", 960, 640, buffer_id);
    eval.frame_manager_mut()
        .get_mut(gui_frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    let _ = eval.frame_manager_mut().select_frame(gui_frame_id);

    configure_gnu_startup_state(&mut eval, gui_frame_id, &gui_startup());

    let gui_terminal_id = eval
        .frame_manager()
        .get(gui_frame_id)
        .expect("GUI frame")
        .terminal_id();
    let startup_terminal_frame = eval
        .frame_manager()
        .frame_list()
        .into_iter()
        .filter(|frame_id| *frame_id != gui_frame_id)
        .find_map(|frame_id| eval.frame_manager().get(frame_id))
        .expect("hidden startup terminal frame");

    assert!(startup_terminal_frame.effective_window_system().is_none());
    assert_ne!(startup_terminal_frame.terminal_id(), gui_terminal_id);
    let terminal_types = eval
        .eval_str(
            "(list (terminal-live-p (frame-terminal frame-initial-frame))
                   (terminal-live-p (frame-terminal terminal-frame)))",
        )
        .expect("terminal-live-p should evaluate for startup frames");
    assert_eq!(
        print_value_with_eval(&eval, &terminal_types),
        "(neo t)",
        "hidden startup terminal must stay tty-typed even while GUI frame is selected"
    );
}

#[test]
fn gui_startup_hidden_terminal_frame_matches_tty_face_specs() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"
        (condition-case err
            (list
             (terminal-live-p (frame-terminal frame-initial-frame))
             (terminal-live-p (frame-terminal terminal-frame))
             (framep-on-display terminal-frame)
             (window-system terminal-frame)
             (display-color-cells terminal-frame)
             (face-spec-choose
              '((((class color grayscale) (min-colors 88)) :foreground "red")
                (((type tty)) :foreground "blue"))
              terminal-frame
              'no-match)
             (condition-case err
                 (x-display-color-cells terminal-frame)
               (error (error-message-string err))))
          (error (list 'error (error-message-string err))))
        "#,
        )
        .expect("hidden terminal face probe should evaluate");

    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(x t t nil 0 (:foreground \"blue\") \"Window system frame should be used\")",
        "hidden startup terminal frame must use tty display queries without weakening explicit X errors"
    );
}

#[test]
fn gui_startup_ediff_window_parameters_use_live_display_pixels() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);
    neovm_core::emacs_core::builtins::set_neomacs_monitor_info(vec![
        neovm_core::emacs_core::builtins::NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
            workarea: None,
            scale: 1.0,
            width_mm: 0,
            height_mm: 0,
            name: Some("Startup test display".into()),
        },
    ]);

    let result = eval
        .eval_str(
            r#"
        (condition-case err
            (progn
              (require 'ediff-wind)
              (list
               (display-pixel-height)
               (display-pixel-width)
               (cdr (assq 'top ediff-control-frame-parameters))
               (cdr (assq 'left ediff-control-frame-parameters))))
          (error (list 'error (error-message-string err))))
        "#,
        )
        .expect("ediff window probe should evaluate");

    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(800 1280 801 1281)",
        "ediff-wind should load with GUI display pixel queries active"
    );
}

#[test]
fn frame_monitor_workarea_selects_monitor_containing_frame() {
    // Issue #904 / GNU src/xfns.c:6124-6210 (x_get_monitor_for_frame /
    // x_make_monitor_attribute_list) & lisp/frame.el:2417-2503:
    // display-monitor-attributes-list must assign each frame to the monitor
    // with the largest intersection area (or nearest monitor if off-screen),
    // not unconditionally monitor 0.
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _frame_id = bootstrap_runtime_host_gui_startup(&mut eval);
    neovm_core::emacs_core::builtins::set_neomacs_monitor_info(vec![
        neovm_core::emacs_core::builtins::NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 0,
            y: 0,
            width: 1440,
            height: 900,
            workarea: None,
            scale: 1.0,
            width_mm: 300,
            height_mm: 190,
            name: Some("Built-in".into()),
        },
        neovm_core::emacs_core::builtins::NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 1440,
            y: 0,
            width: 2560,
            height: 1440,
            workarea: None,
            scale: 1.0,
            width_mm: 600,
            height_mm: 340,
            name: Some("External".into()),
        },
    ]);

    let result = eval
        .eval_str(
            r#"
        (let* ((f1 (selected-frame))
               (buf (current-buffer)))
          (set-frame-size f1 600 400 t)
          (set-frame-position f1 100 100)
          (let ((on-mon0-work (frame-monitor-workarea f1))
                (on-mon0-name (alist-get 'name (frame-monitor-attributes f1))))
            ;; Move frame fully onto monitor 1.
            (set-frame-position f1 1600 120)
            (let ((on-mon1-work (frame-monitor-workarea f1))
                  (on-mon1-name (alist-get 'name (frame-monitor-attributes f1))))
              ;; Straddle boundary: 100px on mon0 (1340..1440), 500px on mon1 (1440..1940).
              (set-frame-position f1 1340 120)
              (let ((straddle-mon1-name (alist-get 'name (frame-monitor-attributes f1))))
                ;; Straddle boundary: 500px on mon0 (940..1440), 100px on mon1 (1440..1540).
                (set-frame-position f1 940 120)
                (let ((straddle-mon0-name (alist-get 'name (frame-monitor-attributes f1))))
                  ;; Completely off-screen to the right of monitor 1: closest is monitor 1.
                  (set-frame-position f1 5000 100)
                  (let ((offscreen-mon1-name (alist-get 'name (frame-monitor-attributes f1))))
                    (list on-mon0-work
                          on-mon0-name
                          on-mon1-work
                          on-mon1-name
                          straddle-mon1-name
                          straddle-mon0-name
                          offscreen-mon1-name)))))))
        "#,
        )
        .expect("multi-monitor workarea probe should evaluate");

    assert_eq!(
        print_value_with_eval(&eval, &result),
        "((0 0 1440 900) \"Built-in\" (1440 0 2560 1440) \"External\" \"External\" \"Built-in\" \"External\")",
        "frame-monitor-workarea and frame-monitor-attributes must track the monitor dominating the frame",
    );
}

#[test]
fn published_monitor_list_reaches_monitor_attributes_workarea_mm_and_display_pixels() {
    // Issue #904 r3: a published monitor snapshot with explicit workarea and
    // mm-size must flow through one shared source into
    // `display-monitor-attributes-list`, `frame-monitor-workarea`,
    // `frame-monitor-attribute` (`mm-size`, `source`, `name`),
    // `display-pixel-width`/`height`, and `display-mm-width`/`height`.
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _frame_id = bootstrap_runtime_host_gui_startup(&mut eval);
    neovm_core::emacs_core::builtins::set_neomacs_monitor_info(vec![
        neovm_core::emacs_core::builtins::NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
            workarea: Some([0, 60, 3840, 1920]),
            scale: 2.0,
            width_mm: 598,
            height_mm: 340,
            name: Some("U2790R3B".into()),
        },
    ]);

    let result = eval
        .eval_str(
            r#"
        (let* ((dmal (display-monitor-attributes-list))
               (mon (car dmal)))
          (list
           (length dmal)
           (alist-get 'name mon)
           (alist-get 'geometry mon)
           (alist-get 'workarea mon)
           (frame-monitor-workarea)
           (alist-get 'mm-size mon)
           (frame-monitor-attribute 'mm-size)
           (alist-get 'source mon)
           (display-pixel-width)
           (display-pixel-height)
           (display-mm-width)
           (display-mm-height)))
        "#,
        )
        .expect("monitor publication probe should evaluate without error");

    let expected = if cfg!(target_os = "macos") {
        "(1 \"U2790R3B\" (0 0 1920 1080) (0 30 1920 960) (0 30 1920 960) (598 340) (598 340) \"NS\" 1920 1080 598 340)"
    } else {
        "(1 \"U2790R3B\" (0 0 3840 2160) (0 60 3840 1920) (0 60 3840 1920) (598 340) (598 340) \"Neomacs\" 3840 2160 598 340)"
    };
    assert_eq!(print_value_with_eval(&eval, &result), expected);
    neovm_core::emacs_core::builtins::set_neomacs_monitor_info(vec![]);
}

#[test]
fn gui_startup_display_mm_width_accepts_selected_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let result = eval
        .eval_str("(display-mm-width (selected-frame))")
        .expect("display-mm-width should accept an explicit live GUI frame");

    assert!(
        result.is_nil() || result.as_fixnum().is_some(),
        "GNU returns either the display width in millimeters or nil when it is unknown"
    );
}

#[test]
fn gui_startup_display_queries_and_tetris_use_monitor_mm_dimensions() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _frame_id = bootstrap_runtime_host_gui_startup(&mut eval);
    neovm_core::emacs_core::builtins::set_neomacs_monitor_info(vec![
        neovm_core::emacs_core::builtins::NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
            workarea: None,
            scale: 1.0,
            width_mm: 325,
            height_mm: 203,
            name: Some("Startup test display".into()),
        },
    ]);

    let result = eval
        .eval_str(
            r#"
        (unwind-protect
            (list
             (display-mm-width)
             (display-mm-height)
             (display-pixel-width)
             (display-pixel-height)
             (display-screens)
             (display-color-cells)
             (display-planes)
             (display-visual-class)
             (display-grayscale-p)
             (display-backing-store)
             (display-save-under)
             (let ((display-mm-dimensions-alist '((t . (400 . 250)))))
               (list (display-mm-width) (display-mm-height)))
             (progn
               (require 'tetris)
               ;; Force the `(< max-height 1)' branch in `gamegrid-setup-default-font'
               ;; deterministically so `(/ (display-pixel-height) (/ (display-mm-height) 25.4))'
               ;; always runs regardless of system fonts.
               (let ((orig-image-size (symbol-function 'image-size)))
                 (unwind-protect
                     (progn
                       (fset 'image-size
                             (lambda (spec &optional pixels frame)
                               (if pixels
                                   (funcall orig-image-size spec pixels frame)
                                 '(0.8 . 0.8))))
                       (let ((orig-display-type (symbol-function 'gamegrid-display-type)))
                         (unwind-protect
                             (progn
                               (fset 'gamegrid-display-type (lambda () 'glyph))
                               (call-interactively #'tetris)
                               (with-current-buffer "*Tetris*"
                                 (list (eq major-mode 'tetris-mode)
                                       (timerp gamegrid-timer)
                                       (not (null (memq gamegrid-timer timer-list))))))
                           (fset 'gamegrid-display-type orig-display-type))))
                   (fset 'image-size orig-image-size)))))
          (when (get-buffer "*Tetris*")
            (with-current-buffer "*Tetris*"
              (when (and (boundp 'gamegrid-timer) (timerp gamegrid-timer))
                (cancel-timer gamegrid-timer)))
            (kill-buffer "*Tetris*")))
        "#,
        )
        .expect("GUI display queries and M-x tetris should succeed");
    neovm_core::emacs_core::builtins::set_neomacs_monitor_info(vec![]);

    let expected_backing_store = if cfg!(target_os = "macos") {
        "buffered"
    } else if cfg!(target_os = "linux") {
        "when-mapped"
    } else {
        "nil"
    };
    assert_eq!(
        print_value_with_eval(&eval, &result),
        format!(
            "(325 203 1280 800 1 16777216 24 true-color t {expected_backing_store} nil (400 250) (t t t))"
        ),
        "GUI display-* queries must return real monitor mm/screens and M-x tetris must start its game timer"
    );
}

#[test]
fn cl_generic_context_dispatch_uses_neo_window_system_method() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let rendered = eval
        .eval_str(
            r#"
        (progn
          (cl-defgeneric neomacs--ctx-probe ())
          (cl-defmethod neomacs--ctx-probe (&context (window-system nil)) 'tty)
          (cl-defmethod neomacs--ctx-probe (&context (window-system neo)) 'neo)
          (let ((window-system 'neo))
            (neomacs--ctx-probe)))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));
    assert_eq!(rendered, "neo");
}

#[test]
fn pdump_preserves_neo_term_generic_methods() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    install_synthetic_startup_display(&mut eval, gui_display_identity());
    load_neomacs_gui_term_layer(&mut eval);

    let pre = eval
        .eval_str(
            r#"
        (let ((window-system 'neo))
          (window-system-initialization)
          neomacs-initialized)
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    let post = eval
        .eval_str(
            r#"
        (progn
          (load "term/neo-win" nil t)
          (setq neomacs-initialized nil)
          (let ((window-system 'neo))
            (window-system-initialization)
            neomacs-initialized))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        pre, "t",
        "runtime pdump lost neo generic methods before reload"
    );
    assert_eq!(
        post, "t",
        "reloading term/neo-win should keep neo init working"
    );
}

#[test]
fn neo_preload_binds_command_q_like_gnu_on_darwin() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        ;; GNU's NS port installs this binding in the dump
        ;; (lisp/term/ns-win.el:141), independently of the application's
        ;; ns-power-off event binding (ns-win.el:195).
        (let ((system-type 'darwin)
              (original (lookup-key global-map [?\s-q])))
          (unwind-protect
              (progn
                (load "term/neo-preload.el" nil t)
                (list (eq (key-binding [?\s-q]) #'save-buffers-kill-emacs)))
            (define-key global-map [?\s-q] original)))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t)");
}

#[test]
fn neo_preload_ns_power_off_is_non_key_and_independent_of_super_q() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let rendered = eval
        .eval_str(
            r#"
        ;; GNU installs two independent bindings (ns-win.el:141,195), and
        ;; marks only ns-power-off as non-key (ns-win.el:177; keymap.el:798).
        (let ((system-type 'darwin)
              (original-q (lookup-key global-map [?\s-q]))
              (original-power (lookup-key global-map [ns-power-off]))
              (original-mark (get 'ns-power-off 'non-key-event)))
          (unwind-protect
              (progn
                (load "term/neo-preload.el" nil t)
                (let ((before (key-binding [ns-power-off])))
                  (global-set-key [?\s-q] #'ignore)
                  (list (eq before #'save-buffers-kill-emacs)
                        (eq (key-binding [ns-power-off]) #'save-buffers-kill-emacs)
                        (eq (key-binding [?\s-q]) #'ignore)
                        (eq (get 'ns-power-off 'non-key-event) t))))
            (define-key global-map [?\s-q] original-q)
            (define-key global-map [ns-power-off] original-power)
            (put 'ns-power-off 'non-key-event original-mark)))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t t)");
}

#[test]
fn neo_win_installs_gnu_31_1_super_bindings_only_on_darwin() {
    // Issue #903 / GNU 31.1 lisp/term/ns-win.el:100-158:
    // On macOS (system-type 'darwin), Nextstep-like Cmd (super) shortcuts
    // must be bound in global-map, esc-map, minibuffer-local-isearch-map,
    // and isearch-mode-map; on non-darwin (Linux/Windows), they must stay
    // unbound so key-binding matches GNU GTK/X11.
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    // 0. Native bootstrap state matches host system-type before loading term/neo-win.el.
    let native_preload = eval
        .eval_str(
            r#"(list (key-binding [?\s-p])
                     (key-binding [?\s-h])
                     (key-binding [?\s-H])
                     (key-binding [?\M-\s-h])
                     (key-binding [?\s-o])
                     (key-binding [?\s-S])
                     (key-binding [?\s-C])
                     (key-binding [?\C-\s- ])
                     (key-binding [?\s-c])
                     (key-binding [?\s-y])
                     (fboundp 'ns-print-buffer)
                     (fboundp 'ns-do-hide-emacs)
                     (fboundp 'ns-do-hide-others)
                     (fboundp 'ns-hide-emacs)
                     (fboundp 'ns-hide-others)
                     (fboundp 'ns-read-file-name)
                     (fboundp 'ns-open-file-using-panel)
                     (fboundp 'ns-write-file-using-panel)
                     (fboundp 'ns-popup-color-panel)
                     (fboundp 'ns-show-character-palette)
                     (fboundp 'ns-do-show-character-palette)
                     (fboundp 'ns-copy-including-secondary)
                     (fboundp 'ns-paste-secondary)
                     (boundp 'ns-input-file)
                     (boundp 'ns-pop-up-frames))"#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));
    #[cfg(target_os = "macos")]
    assert_eq!(
        native_preload,
        "(ns-print-buffer ns-do-hide-emacs ns-do-hide-others ns-do-hide-others ns-open-file-using-panel ns-write-file-using-panel ns-popup-color-panel ns-do-show-character-palette ns-copy-including-secondary ns-paste-secondary t t t t t t t t t t t t t t t)",
        "darwin bootstrap must preload all NS commands, subrs, vars, and bindings",
    );
    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        native_preload,
        "(nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil)",
        "non-darwin bootstrap must leave NS commands, subrs, vars, and bindings unbound",
    );

    // 1. Non-darwin (gnu/linux and windows-nt): loading term/neo-win.el into
    // fresh keymaps must leave every super shortcut and NS command unbound,
    // even when running on a macOS host whose bootstrap preloaded darwin maps.
    let non_darwin = eval
        .eval_str(
            r#"
        (let ((results nil)
              (orig-global (current-global-map))
              (orig-ns-prev (and (fboundp 'ns-prev-frame) (symbol-function 'ns-prev-frame)))
              (orig-ns-print (and (fboundp 'ns-print-buffer) (symbol-function 'ns-print-buffer)))
              (orig-ns-do-hide (and (fboundp 'ns-do-hide-emacs) (symbol-function 'ns-do-hide-emacs)))
              (orig-ns-do-others (and (fboundp 'ns-do-hide-others) (symbol-function 'ns-do-hide-others)))
              (orig-ns-open (and (fboundp 'ns-open-file-using-panel) (symbol-function 'ns-open-file-using-panel)))
              (orig-ns-write (and (fboundp 'ns-write-file-using-panel) (symbol-function 'ns-write-file-using-panel)))
              (orig-ns-char (and (fboundp 'ns-do-show-character-palette) (symbol-function 'ns-do-show-character-palette)))
              (orig-ns-copy (and (fboundp 'ns-copy-including-secondary) (symbol-function 'ns-copy-including-secondary)))
              (orig-ns-paste (and (fboundp 'ns-paste-secondary) (symbol-function 'ns-paste-secondary))))
          (unwind-protect
              (dolist (sys '(gnu/linux windows-nt))
                (let ((system-type sys)
                      (global-map (make-sparse-keymap))
                      (esc-map (make-sparse-keymap))
                      (isearch-mode-map (make-sparse-keymap))
                      (minibuffer-local-isearch-map (make-sparse-keymap))
                      (neomacs--darwin-super-bindings-installed nil))
                  (use-global-map global-map)
                  (fmakunbound 'ns-prev-frame)
                  (fmakunbound 'ns-print-buffer)
                  (fmakunbound 'ns-do-hide-emacs)
                  (fmakunbound 'ns-do-hide-others)
                  (fmakunbound 'ns-open-file-using-panel)
                  (fmakunbound 'ns-write-file-using-panel)
                  (fmakunbound 'ns-do-show-character-palette)
                  (fmakunbound 'ns-copy-including-secondary)
                  (fmakunbound 'ns-paste-secondary)
                  (load "term/neo-win.el" nil t)
                  (push (list sys
                              (key-binding (kbd "s-v"))
                              (key-binding (kbd "s-c"))
                              (key-binding (kbd "s-x"))
                              (key-binding (kbd "s-y"))
                              (key-binding (kbd "s-z"))
                              (key-binding (kbd "s-s"))
                              (key-binding (kbd "s-S"))
                              (key-binding (kbd "s-o"))
                              (key-binding (kbd "s-C"))
                              (key-binding [?\C-\s- ])
                              (key-binding (kbd "s-f"))
                              (key-binding (kbd "s-g"))
                              (key-binding (kbd "s-h"))
                              (key-binding (kbd "s-H"))
                              (key-binding (kbd "M-s-h"))
                              (key-binding (kbd "s-a"))
                              (key-binding (kbd "s-w"))
                              (key-binding (kbd "s-p"))
                              (key-binding (kbd "s-q"))
                              (key-binding (kbd "s-="))
                              (key-binding (kbd "s-+"))
                              (key-binding (kbd "s--"))
                              (key-binding (kbd "s-0"))
                              (lookup-key isearch-mode-map [?\s-f])
                              (lookup-key isearch-mode-map [?\s-F])
                              (lookup-key minibuffer-local-isearch-map [?\s-f])
                              (lookup-key esc-map [?\s-f])
                              (fboundp 'ns-prev-frame)
                              (fboundp 'ns-print-buffer)
                              (fboundp 'ns-do-hide-emacs)
                              (fboundp 'ns-do-hide-others)
                              (fboundp 'ns-open-file-using-panel)
                              (fboundp 'ns-write-file-using-panel)
                              (fboundp 'ns-do-show-character-palette)
                              (fboundp 'ns-copy-including-secondary)
                              (fboundp 'ns-paste-secondary))
                        results)))
            (use-global-map orig-global)
            (when orig-ns-prev (fset 'ns-prev-frame orig-ns-prev))
            (when orig-ns-print (fset 'ns-print-buffer orig-ns-print))
            (when orig-ns-do-hide (fset 'ns-do-hide-emacs orig-ns-do-hide))
            (when orig-ns-do-others (fset 'ns-do-hide-others orig-ns-do-others))
            (when orig-ns-open (fset 'ns-open-file-using-panel orig-ns-open))
            (when orig-ns-write (fset 'ns-write-file-using-panel orig-ns-write))
            (when orig-ns-char (fset 'ns-do-show-character-palette orig-ns-char))
            (when orig-ns-copy (fset 'ns-copy-including-secondary orig-ns-copy))
            (when orig-ns-paste (fset 'ns-paste-secondary orig-ns-paste)))
          (nreverse results))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        non_darwin,
        "((gnu/linux nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil) (windows-nt nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil))",
        "super bindings must stay unbound on non-darwin platforms",
    );

    // 2. Darwin: loading term/neo-win.el under system-type 'darwin installs
    // the full GNU 31.1 ns-win.el:101-158 command-key set, and reloading
    // term/neo-win.el afterwards preserves user init.el overrides.
    let darwin = eval
        .eval_str(
            r#"
        (let ((system-type 'darwin)
              (orig-global (current-global-map))
              (global-map (make-sparse-keymap))
              (esc-map (make-sparse-keymap))
              (isearch-mode-map (make-sparse-keymap))
              (minibuffer-local-isearch-map (make-sparse-keymap))
              (neomacs--darwin-super-bindings-installed nil))
          (unwind-protect
              (progn
                (use-global-map global-map)
                (fmakunbound 'ns-prev-frame)
                (fmakunbound 'ns-print-buffer)
                (fmakunbound 'ns-do-hide-emacs)
                (fmakunbound 'ns-do-hide-others)
                (fmakunbound 'ns-open-file-using-panel)
                (fmakunbound 'ns-write-file-using-panel)
                (fmakunbound 'ns-do-show-character-palette)
                (fmakunbound 'ns-copy-including-secondary)
                (fmakunbound 'ns-paste-secondary)
                (load "term/neo-win.el" nil t)
                (let ((core-bindings
                       (list
                        (key-binding (kbd "s-,"))
                        (key-binding (kbd "s-'"))
                        (key-binding (kbd "s-`"))
                        (key-binding (kbd "s-~"))
                        (key-binding (kbd "s-:"))
                        (key-binding (kbd "s-?"))
                        (key-binding (kbd "s-^"))
                        (key-binding (kbd "s-&"))
                        (key-binding (kbd "s-C"))
                        (key-binding (kbd "s-D"))
                        (key-binding (kbd "s-E"))
                        (key-binding (kbd "s-L"))
                        (key-binding (kbd "s-M"))
                        (key-binding (kbd "s-S"))
                        (key-binding (kbd "s-a"))
                        (key-binding (kbd "s-c"))
                        (key-binding (kbd "s-d"))
                        (key-binding (kbd "s-e"))
                        (key-binding (kbd "s-f"))
                        (key-binding (kbd "s-F"))
                        (key-binding (kbd "s-g"))
                        (key-binding (kbd "s-h"))
                        (key-binding (kbd "s-H"))
                        (key-binding (kbd "M-s-h"))
                        (key-binding (kbd "s-j"))
                        (key-binding (kbd "s-k"))
                        (key-binding (kbd "s-l"))
                        (key-binding (kbd "s-m"))
                        (key-binding (kbd "s-n"))
                        (key-binding (kbd "s-o"))
                        (key-binding (kbd "s-p"))
                        (key-binding (kbd "s-q"))
                        (key-binding (kbd "s-s"))
                        (key-binding (kbd "s-t"))
                        (key-binding (kbd "s-u"))
                        (key-binding (kbd "s-v"))
                        (key-binding (kbd "s-w"))
                        (key-binding (kbd "s-x"))
                        (key-binding (kbd "s-y"))
                        (key-binding (kbd "s-z"))
                        (key-binding (kbd "s-+"))
                        (key-binding (kbd "s-="))
                        (key-binding (kbd "s--"))
                        (key-binding (kbd "s-0"))
                        (key-binding (kbd "s-|"))
                        (key-binding [s-kp-bar])
                        (key-binding [?\C-\s- ])
                        (key-binding [s-right])
                        (key-binding [s-left])))
                      (isearch-bindings
                       (list
                        (lookup-key esc-map [?\s-f])
                        (lookup-key minibuffer-local-isearch-map [?\s-f])
                        (lookup-key isearch-mode-map [?\s-f])
                        (lookup-key esc-map [?\s-F])
                        (lookup-key minibuffer-local-isearch-map [?\s-F])
                        (lookup-key isearch-mode-map [?\s-F])))
                      (ns-prev-ok (commandp 'ns-prev-frame))
                      (ns-print-ok (commandp 'ns-print-buffer))
                      (ns-hide-ok (and (commandp 'ns-do-hide-emacs)
                                       (commandp 'ns-do-hide-others)
                                       (null (documentation 'ns-do-hide-emacs t))
                                       (null (documentation 'ns-do-hide-others t))))
                      (ns-panels-ok (and (commandp 'ns-open-file-using-panel)
                                         (commandp 'ns-write-file-using-panel)
                                         (commandp 'ns-find-file)
                                         (commandp 'ns-do-show-character-palette)
                                         (commandp 'ns-copy-including-secondary)
                                         (commandp 'ns-paste-secondary)
                                         (eq ns-pop-up-frames 'fresh))))
                  ;; Simulate user init.el overriding s-s, then reloading term/neo-win.el.
                  (global-set-key [?\s-s] #'ignore)
                  (load "term/neo-win.el" nil t)
                  (list core-bindings
                        isearch-bindings
                        ns-prev-ok
                        ns-print-ok
                        ns-hide-ok
                        ns-panels-ok
                        (eq (key-binding [?\s-s]) #'ignore))))
            (use-global-map orig-global)))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        darwin,
        "((customize next-window-any-frame other-frame ns-prev-frame ispell info kill-some-buffers kill-current-buffer ns-popup-color-panel dired edit-abbrevs shell-command manual-entry ns-write-file-using-panel mark-whole-buffer ns-copy-including-secondary isearch-repeat-backward isearch-yank-kill isearch-forward isearch-backward isearch-repeat-forward ns-do-hide-emacs ns-do-hide-others ns-do-hide-others exchange-point-and-mark kill-current-buffer goto-line iconify-frame make-frame ns-open-file-using-panel ns-print-buffer save-buffers-kill-emacs save-buffer menu-set-font revert-buffer yank delete-frame kill-region ns-paste-secondary undo text-scale-adjust text-scale-adjust text-scale-adjust text-scale-adjust shell-command-on-region shell-command-on-region ns-do-show-character-palette move-end-of-line move-beginning-of-line) (isearch-forward-regexp isearch-forward-exit-minibuffer isearch-repeat-forward isearch-backward-regexp isearch-reverse-exit-minibuffer isearch-repeat-backward) t t t t t)",
        "darwin neo-win setup must install exact GNU 31.1 super bindings and preserve user overrides on reload",
    );
}

#[test]
fn darwin_ns_do_hide_commands_delegate_to_ns_hide_primitives() {
    // Issue #903 follow-up Step 2 / GNU 31.1 lisp/term/ns-win.el:131-133, 570-578:
    // `ns-do-hide-emacs' calls `(ns-hide-emacs t)' and `ns-do-hide-others' calls
    // `(ns-hide-others)'.
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (let ((system-type 'darwin)
              (calls nil))
          (load "term/neo-win.el" nil t)
          (cl-letf (((symbol-function 'ns-hide-emacs)
                     (lambda (on) (push (list 'hide-emacs on) calls) nil))
                    ((symbol-function 'ns-hide-others)
                     (lambda () (push '(hide-others) calls) nil)))
            (call-interactively 'ns-do-hide-emacs)
            (call-interactively 'ns-do-hide-others))
          (nreverse calls))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "((hide-emacs t) (hide-others))");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_ns_hide_primitives_check_window_system_and_dispatch_actions() {
    use neomacs_display_protocol::NsApplicationHideAction;

    struct RecordingHideHost {
        actions: std::sync::Arc<std::sync::Mutex<Vec<NsApplicationHideAction>>>,
    }

    impl DisplayHost for RecordingHideHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn ns_hide_application(&mut self, action: NsApplicationHideAction) {
            self.actions.lock().unwrap().push(action);
        }
    }

    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    // 1. Surface + non-GUI check_window_system(NULL) error parity with GNU nsfns.m:2161-2201.
    eval.set_variable("initial-window-system", Value::NIL);
    eval.set_variable("window-system", Value::NIL);
    let batch_surface = eval
        .eval_str(
            r#"
        (list
         (subrp (symbol-function 'ns-hide-emacs))
         (subrp (symbol-function 'ns-hide-others))
         (func-arity 'ns-hide-emacs)
         (func-arity 'ns-hide-others)
         (commandp 'ns-hide-emacs)
         (commandp 'ns-hide-others)
         (condition-case e (ns-hide-emacs t) (error e))
         (condition-case e (ns-hide-others) (error e)))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        batch_surface,
        "(t t (1 . 1) (0 . 0) nil nil (error \"Window system is not in use or not initialized\") (error \"Window system is not in use or not initialized\"))",
    );

    // 2. With an active graphical window system, every GNU arm dispatches the exact action.
    let actions = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(RecordingHideHost {
        actions: std::sync::Arc::clone(&actions),
    }));
    eval.set_variable("window-system", Value::symbol("neo"));

    let gui_results = eval
        .eval_str(
            r#"
        (list
         (ns-hide-emacs t)
         (ns-hide-emacs 'anything-else)
         (ns-hide-emacs nil)
         (ns-hide-emacs 'activate)
         (ns-hide-emacs 'activate-front)
         (ns-hide-others)
         (call-interactively 'ns-do-hide-emacs)
         (call-interactively 'ns-do-hide-others))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(gui_results, "(nil nil nil nil nil nil nil nil)");
    assert_eq!(
        *actions.lock().unwrap(),
        vec![
            NsApplicationHideAction::Hide,
            NsApplicationHideAction::Hide,
            NsApplicationHideAction::Unhide,
            NsApplicationHideAction::Activate,
            NsApplicationHideAction::ActivateFront,
            NsApplicationHideAction::HideOthers,
            NsApplicationHideAction::Hide,
            NsApplicationHideAction::HideOthers,
        ]
    );
}

#[test]
fn darwin_ns_panel_and_secondary_commands_match_gnu_semantics() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (let ((system-type 'darwin)
              (read-calls nil)
              (char-calls 0)
              (sec-val nil)
              (sec-sets nil))
          (load "term/neo-win.el" nil t)
          (let* ((tmp-open (make-temp-file "ns-open-test-"))
                 (tmp-save (concat tmp-open "-saved")))
            (unwind-protect
                (progn
                  (with-temp-file tmp-open (insert "hello-from-open\n"))
                  (cl-letf (((symbol-function 'ns-read-file-name)
                             (lambda (&rest args)
                               (push args read-calls)
                               (cond
                                ((equal (car args) "Select File to Load")
                                 (if (eq (length read-calls) 1) tmp-open nil))
                                ((equal (car args) "Save As")
                                 (if (eq (length read-calls) 3) tmp-save nil))
                                (t nil))))
                            ((symbol-function 'ns-show-character-palette)
                             (lambda () (setq char-calls (1+ char-calls)) nil))
                            ((symbol-function 'gui-set-selection)
                             (lambda (sel val)
                               (when (eq sel 'SECONDARY)
                                 (push val sec-sets)
                                 (setq sec-val val))
                               nil))
                            ((symbol-function 'gui-get-selection)
                             (lambda (&optional sel _data-type)
                               (when (eq sel 'SECONDARY) sec-val))))
                    ;; 1. ns-open-file-using-panel: accepted path opens file, nil cancels cleanly.
                    (let ((ns-pop-up-frames nil))
                      (call-interactively 'ns-open-file-using-panel)
                      (let ((opened-text (buffer-string)))
                        (call-interactively 'ns-open-file-using-panel)
                        ;; 2. ns-write-file-using-panel: accepted path writes buffer, nil cancels cleanly.
                        (with-temp-buffer
                          (insert "saved-via-panel\n")
                          (call-interactively 'ns-write-file-using-panel)
                          (call-interactively 'ns-write-file-using-panel))
                        (let ((saved-text (with-temp-buffer
                                            (insert-file-contents tmp-save)
                                            (buffer-string))))
                          ;; 3. ns-do-show-character-palette delegates to ns-show-character-palette.
                          (call-interactively 'ns-do-show-character-palette)
                          ;; 4. ns-copy-including-secondary + ns-paste-secondary (both nil and populated).
                          (let ((paste-nil-err
                                 (with-temp-buffer
                                   (condition-case e
                                       (progn (call-interactively 'ns-paste-secondary) 'ok)
                                     (error e))))
                                (copy-and-paste
                                 (with-temp-buffer
                                   (insert "alpha beta")
                                   (goto-char 1)
                                   (push-mark 6 t t)
                                   (call-interactively 'ns-copy-including-secondary)
                                   (goto-char (point-max))
                                   (insert ":")
                                   (call-interactively 'ns-paste-secondary)
                                   (list (car kill-ring) (buffer-string)))))
                            (list opened-text
                                  saved-text
                                  char-calls
                                  (nreverse read-calls)
                                  paste-nil-err
                                  copy-and-paste
                                  (nreverse sec-sets))))))))
              (when (get-file-buffer tmp-open) (kill-buffer (get-file-buffer tmp-open)))
              (when (get-file-buffer tmp-save) (kill-buffer (get-file-buffer tmp-save)))
              (when (file-exists-p tmp-open) (delete-file tmp-open))
              (when (file-exists-p tmp-save) (delete-file tmp-save)))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        rendered,
        concat!(
            "(",
            "\"hello-from-open\n\" ",
            "\"saved-via-panel\n\" ",
            "1 ",
            "((\"Select File to Load\" nil t nil) (\"Select File to Load\" nil t nil) (\"Save As\" nil nil nil) (\"Save As\" nil nil nil)) ",
            "(wrong-type-argument char-or-string-p nil) ",
            "(\"alpha\" \"alpha beta:alpha\") ",
            "(\"alpha\")",
            ")",
        ),
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_ns_panel_primitives_and_display_host_dispatch() {
    use neomacs_display_protocol::{NsFilePanelKind, NsFilePanelRequest, NsPanelKind};

    struct RecordingPanelHost {
        file_requests: std::sync::Arc<std::sync::Mutex<Vec<NsFilePanelRequest>>>,
        file_replies: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Option<String>>>>,
        panels: std::sync::Arc<std::sync::Mutex<Vec<NsPanelKind>>>,
    }

    impl DisplayHost for RecordingPanelHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn ns_read_file_name(
            &mut self,
            request: &NsFilePanelRequest,
        ) -> Result<Option<String>, String> {
            self.file_requests.lock().unwrap().push(request.clone());
            Ok(self.file_replies.lock().unwrap().pop_front().flatten())
        }

        fn ns_show_panel(&mut self, panel: NsPanelKind) {
            self.panels.lock().unwrap().push(panel);
        }
    }

    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    // 1. Batch surface + check_window_system(NULL) error parity.
    eval.set_variable("initial-window-system", Value::NIL);
    eval.set_variable("window-system", Value::NIL);
    let batch_surface = eval
        .eval_str(
            r#"
        (list
         (subrp (symbol-function 'ns-read-file-name))
         (subrp (symbol-function 'ns-popup-color-panel))
         (subrp (symbol-function 'ns-show-character-palette))
         (func-arity 'ns-read-file-name)
         (func-arity 'ns-popup-color-panel)
         (func-arity 'ns-show-character-palette)
         (commandp 'ns-read-file-name)
         (commandp 'ns-popup-color-panel)
         (interactive-form 'ns-popup-color-panel)
         (commandp 'ns-show-character-palette)
         (condition-case e (ns-read-file-name "P") (error e))
         (condition-case e (ns-popup-color-panel) (error e))
         (condition-case e (ns-show-character-palette) (error e)))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        batch_surface,
        "(t t t (1 . 5) (0 . 1) (0 . 0) nil t (interactive \"\") nil (error \"Window system is not in use or not initialized\") (error \"Window system is not in use or not initialized\") (error \"Window system is not in use or not initialized\"))",
    );

    // 2. Active GUI window system -> DisplayHost dispatch and result mapping back to Lisp.
    let file_requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let file_replies =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
            Some("/tmp/opened.el".to_owned()),
            None,
            Some("/tmp/chosen-dir".to_owned()),
        ])));
    let panels = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(RecordingPanelHost {
        file_requests: std::sync::Arc::clone(&file_requests),
        file_replies: std::sync::Arc::clone(&file_replies),
        panels: std::sync::Arc::clone(&panels),
    }));
    eval.set_variable("window-system", Value::symbol("neo"));

    let gui_results = eval
        .eval_str(
            r#"
        (let ((default-directory "/tmp"))
          (list
           (ns-read-file-name "Open" nil t "init.el" nil)
           (ns-read-file-name "Save As" "/var" nil "out.txt" nil)
           (ns-read-file-name "Dir" "/tmp" nil nil t)
           (call-interactively 'ns-popup-color-panel)
           (ns-popup-color-panel nil)
           (call-interactively 'ns-do-show-character-palette)))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        gui_results,
        "(\"/tmp/opened.el\" nil \"/tmp/chosen-dir\" nil nil nil)",
    );
    assert_eq!(
        *file_requests.lock().unwrap(),
        vec![
            NsFilePanelRequest {
                kind: NsFilePanelKind::OpenFile,
                prompt: Some("Open".to_owned()),
                directory: Some("/tmp".to_owned()),
                initial_name: Some("init.el".to_owned()),
            },
            NsFilePanelRequest {
                kind: NsFilePanelKind::Save,
                prompt: Some("Save As".to_owned()),
                directory: Some("/var".to_owned()),
                initial_name: Some("out.txt".to_owned()),
            },
            NsFilePanelRequest {
                kind: NsFilePanelKind::OpenDirectory,
                prompt: Some("Dir".to_owned()),
                directory: Some("/tmp".to_owned()),
                initial_name: None,
            },
        ]
    );
    assert_eq!(
        *panels.lock().unwrap(),
        vec![
            NsPanelKind::ColorPanel,
            NsPanelKind::ColorPanel,
            NsPanelKind::CharacterPalette,
        ]
    );

    // 3. Real PrimaryWindowDisplayHost -> RenderCommand::Window -> reply channel round-trip.
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let expected_req = NsFilePanelRequest {
        kind: NsFilePanelKind::Save,
        prompt: Some("Save As".to_owned()),
        directory: Some("/tmp".to_owned()),
        initial_name: Some("roundtrip.txt".to_owned()),
    };
    let req_clone = expected_req.clone();
    let responder = std::thread::spawn(move || {
        match cmd_rx.recv().expect("NsRunFilePanel") {
            RenderCommand::Window(WindowCommand::NsRunFilePanel { request, reply }) => {
                assert_eq!(request, req_clone);
                reply.send(Some("/tmp/roundtrip.txt".to_owned())).unwrap();
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match cmd_rx.recv().expect("NsShowPanel") {
            RenderCommand::Window(WindowCommand::NsShowPanel { panel }) => {
                assert_eq!(panel, NsPanelKind::ColorPanel);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    });

    let picked = DisplayHost::ns_read_file_name(&mut host, &expected_req)
        .expect("ns_read_file_name round-trip");
    assert_eq!(picked.as_deref(), Some("/tmp/roundtrip.txt"));
    DisplayHost::ns_show_panel(&mut host, NsPanelKind::ColorPanel);
    responder.join().expect("responder thread");
}

#[test]
fn primary_window_display_host_roundtrips_mouse_absolute_pixel_position_cross_platform() {
    use neomacs_display_runtime::thread_comm::{FrameRef, RenderCommand, WindowCommand};

    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let frame_id = neovm_core::window::FrameId(0x42);
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Adopted(frame_id),
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: true,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    let responder = std::thread::spawn(move || {
        match cmd_rx.recv().expect("QueryMouseAbsolutePixelPosition") {
            RenderCommand::Window(WindowCommand::QueryMouseAbsolutePixelPosition {
                frame,
                reply,
            }) => {
                assert_eq!(frame, FrameRef::Primary);
                reply.send(Some((17, 23))).unwrap();
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match cmd_rx.recv().expect("SetMouseAbsolutePixelPosition") {
            RenderCommand::Window(WindowCommand::SetMouseAbsolutePixelPosition {
                frame,
                x,
                y,
                reply,
            }) => {
                assert_eq!(frame, FrameRef::Primary);
                assert_eq!((x, y), (42, 77));
                reply.send(true).unwrap();
            }
            other => panic!("unexpected command: {other:?}"),
        }
    });

    assert_eq!(
        DisplayHost::mouse_absolute_pixel_position(&mut host, frame_id),
        Some((17, 23))
    );
    assert!(DisplayHost::set_mouse_absolute_pixel_position(
        &mut host, frame_id, 42, 77
    ));
    responder.join().expect("responder thread");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_x_file_dialog_and_next_read_file_uses_dialog_p_dispatch_to_ns_panel() {
    use neomacs_display_protocol::{NsFilePanelKind, NsFilePanelRequest};

    struct RecordingFilePanelHost {
        file_requests: std::sync::Arc<std::sync::Mutex<Vec<NsFilePanelRequest>>>,
        file_replies: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Option<String>>>>,
    }

    impl DisplayHost for RecordingFilePanelHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn ns_read_file_name(
            &mut self,
            request: &NsFilePanelRequest,
        ) -> Result<Option<String>, String> {
            self.file_requests.lock().unwrap().push(request.clone());
            Ok(self.file_replies.lock().unwrap().pop_front().flatten())
        }
    }

    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    // 1. Non-GUI frame: `next-read-file-uses-dialog-p` must be nil.
    eval.set_variable("initial-window-system", Value::NIL);
    eval.set_variable("window-system", Value::NIL);
    let non_gui = eval
        .eval_str("(let ((last-nonmenu-event nil) (use-dialog-box t) (use-file-dialog t)) (next-read-file-uses-dialog-p))")
        .map(|v| print_value_with_eval(&eval, &v))
        .unwrap_or_else(|e| format!("{e:?}"));
    assert_eq!(non_gui, "nil");

    // 2. Active GUI frame: `next-read-file-uses-dialog-p` follows GNU `fileio.c:6556-6572`,
    //    and `x-file-dialog` delegates to `ns-read-file-name` (swapping default-filename / mustmatch).
    let file_requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let file_replies =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
            Some("/tmp/opened.el".to_owned()),
            Some("/var/saved.txt".to_owned()),
            Some("/tmp/chosen-dir".to_owned()),
            None,
            Some("/tmp/from-read-file-name.el".to_owned()),
        ])));
    eval.set_display_host(Box::new(RecordingFilePanelHost {
        file_requests: std::sync::Arc::clone(&file_requests),
        file_replies: std::sync::Arc::clone(&file_replies),
    }));
    eval.set_variable("window-system", Value::symbol("neo"));
    let scratch = eval
        .buffer_manager_view_mut()
        .create_buffer("*x-file-dialog-test*");
    let gui_frame_id = eval
        .frame_manager_mut()
        .create_frame("F1", 960, 640, scratch);
    eval.frame_manager_mut()
        .get_mut(gui_frame_id)
        .expect("GUI frame")
        .set_window_system(Some(Value::symbol("neo")));
    let _ = eval.frame_manager_mut().select_frame(gui_frame_id);

    let predicate_matrix = eval
        .eval_str(
            r#"
        (list
         (let ((last-nonmenu-event nil) (use-dialog-box t) (use-file-dialog t))
           (next-read-file-uses-dialog-p))
         (let ((last-nonmenu-event '(mouse-1 ())) (use-dialog-box t) (use-file-dialog t))
           (next-read-file-uses-dialog-p))
         (let ((last-nonmenu-event ?f) (use-dialog-box t) (use-file-dialog t))
           (next-read-file-uses-dialog-p))
         (let ((last-nonmenu-event nil) (use-dialog-box nil) (use-file-dialog t))
           (next-read-file-uses-dialog-p))
         (let ((last-nonmenu-event nil) (use-dialog-box t) (use-file-dialog nil))
           (next-read-file-uses-dialog-p)))
        "#,
        )
        .map(|v| print_value_with_eval(&eval, &v))
        .unwrap_or_else(|e| format!("{e:?}"));
    assert_eq!(predicate_matrix, "(t t nil nil nil)");

    let dialog_results = eval
        .eval_str(
            r#"
        (let ((last-nonmenu-event '(mouse-1 ()))
              (use-dialog-box t)
              (use-file-dialog t))
          (list
           (x-file-dialog "Open" "/tmp" "init.el" t nil)
           (x-file-dialog "Save As" "/var" "saved.txt" nil nil)
           (x-file-dialog "Dir" "/tmp" nil nil t)
           (x-file-dialog "Cancel" "/tmp" nil t nil)
           (read-file-name "Find file: " "/tmp/" nil t)))
        "#,
        )
        .map(|v| print_value_with_eval(&eval, &v))
        .unwrap_or_else(|e| format!("{e:?}"));
    assert_eq!(
        dialog_results,
        "(\"/tmp/opened.el\" \"/var/saved.txt\" \"/tmp/chosen-dir\" nil \"/tmp/from-read-file-name.el\")",
    );
    assert_eq!(
        *file_requests.lock().unwrap(),
        vec![
            NsFilePanelRequest {
                kind: NsFilePanelKind::OpenFile,
                prompt: Some("Open".to_owned()),
                directory: Some("/tmp".to_owned()),
                initial_name: Some("init.el".to_owned()),
            },
            NsFilePanelRequest {
                kind: NsFilePanelKind::Save,
                prompt: Some("Save As".to_owned()),
                directory: Some("/var".to_owned()),
                initial_name: Some("saved.txt".to_owned()),
            },
            NsFilePanelRequest {
                kind: NsFilePanelKind::OpenDirectory,
                prompt: Some("Dir".to_owned()),
                directory: Some("/tmp".to_owned()),
                initial_name: None,
            },
            NsFilePanelRequest {
                kind: NsFilePanelKind::OpenFile,
                prompt: Some("Cancel".to_owned()),
                directory: Some("/tmp".to_owned()),
                initial_name: None,
            },
            NsFilePanelRequest {
                kind: NsFilePanelKind::OpenFile,
                prompt: Some("Find file: ".to_owned()),
                directory: Some("/tmp/".to_owned()),
                initial_name: None,
            },
        ]
    );
}

#[test]
fn darwin_ns_print_buffer_prompts_and_honors_confirmation() {
    // Issue #903 follow-up / GNU 31.1 lisp/term/ns-win.el:625-640:
    // `ns-print-buffer' asks for confirmation via `y-or-n-p' (with a list
    // `last-nonmenu-event' so dialog-box prompts work) when called
    // interactively via a super key or mouse/menu event, signals
    // `(error "Canceled")' when declined, and delegates directly to
    // `print-buffer' on non-super interactive or non-interactive calls.
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (let ((system-type 'darwin))
          (load "term/neo-win.el" nil t)
          (with-temp-buffer
            (rename-buffer "*ns-print-test*" t)
            (let ((print-count 0)
                  (prompts nil)
                  (answer nil)
                  (noninteractive nil)
                  (executing-kbd-macro nil))
              (cl-letf (((symbol-function 'print-buffer)
                         (lambda () (setq print-count (1+ print-count)) 'printed))
                        ((symbol-function 'y-or-n-p)
                         (lambda (prompt)
                           (push (list prompt last-nonmenu-event) prompts)
                           answer)))
                ;; 1. Interactive s-p + No -> signals (error "Canceled"), does not print,
                ;;    fakes list last-nonmenu-event for dialog-box confirmation.
                (setq answer nil print-count 0 prompts nil)
                (let ((case1-err
                       (condition-case err
                           (let ((last-command-event ?\s-p)
                                 (last-nonmenu-event ?\s-p))
                             (call-interactively 'ns-print-buffer)
                             'no-error)
                         (error err)))
                      (case1-prints print-count)
                      (case1-prompts (nreverse prompts)))
                  ;; 2. Interactive s-p + Yes -> calls print-buffer.
                  (setq answer t print-count 0 prompts nil)
                  (let ((case2-res
                         (let ((last-command-event ?\s-p)
                               (last-nonmenu-event ?\s-p))
                           (call-interactively 'ns-print-buffer)))
                        (case2-prints print-count)
                        (case2-prompts (nreverse prompts)))
                    ;; 3. Interactive mouse/menu event + No -> preserves list last-nonmenu-event.
                    (setq answer nil print-count 0 prompts nil)
                    (let ((case3-err
                           (condition-case err
                               (let ((last-command-event 'menu-bar)
                                     (last-nonmenu-event '(mouse-1 (pos) 1)))
                                 (call-interactively 'ns-print-buffer)
                                 'no-error)
                             (error err)))
                          (case3-prints print-count)
                          (case3-prompts (nreverse prompts)))
                      ;; 4. Interactive non-super keyboard event (e.g. M-x) -> prints without prompt.
                      (setq answer nil print-count 0 prompts nil)
                      (let ((case4-res
                             (let ((last-command-event ?\r)
                                   (last-nonmenu-event ?\r))
                               (call-interactively 'ns-print-buffer)))
                            (case4-prints print-count)
                            (case4-prompts (nreverse prompts)))
                        ;; 5. Non-interactive call -> prints without prompt even if last-command-event is s-p.
                        (setq answer nil print-count 0 prompts nil)
                        (let ((case5-res
                               (let ((last-command-event ?\s-p)
                                     (last-nonmenu-event ?\s-p))
                                 (ns-print-buffer)))
                              (case5-prints print-count)
                              (case5-prompts (nreverse prompts)))
                          (list
                           (list case1-err case1-prints case1-prompts)
                           (list case2-res case2-prints case2-prompts)
                           (list case3-err case3-prints case3-prompts)
                           (list case4-res case4-prints case4-prompts)
                           (list case5-res case5-prints case5-prompts)))))))))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        rendered,
        concat!(
            "(",
            "((error \"Canceled\") 0 ((\"Print buffer *ns-print-test*? \" (mouse-1 POSITION 1)))) ",
            "(printed 1 ((\"Print buffer *ns-print-test*? \" (mouse-1 POSITION 1)))) ",
            "((error \"Canceled\") 0 ((\"Print buffer *ns-print-test*? \" (mouse-1 (pos) 1)))) ",
            "(printed 1 nil) ",
            "(printed 1 nil)",
            ")",
        ),
    );
}

#[test]
fn neo_win_registers_neo_display_format() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (load "term/neo-win.el" nil t)
          (list
           (window-system-for-display ":0")
           (window-system-for-display "neo")
           (cdr (car display-format-alist))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(neo neo neo)");
}

#[test]
fn neo_window_system_initialization_preserves_gnu_clipboard_policy_and_user_customization() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    install_synthetic_startup_display(&mut eval, gui_display_identity());

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win" nil t)
          (let ((gnu-defaults
                 (and (eq interprogram-cut-function #'gui-select-text)
                      (eq interprogram-paste-function #'gui-selection-value))))
            (setq neomacs-initialized nil
                  command-line-args '("neomacs" "-Q" "--")
                  window-setup-hook nil
                  interprogram-cut-function #'ignore
                  interprogram-paste-function #'identity)
            (let ((window-system 'neo))
              (window-system-initialization))
            (and gnu-defaults
                 (equal command-line-args '("neomacs" "-Q" "--"))
                 (memq #'neomacs--window-setup window-setup-hook)
                 (eq interprogram-cut-function #'ignore)
                 (eq interprogram-paste-function #'identity)
                 (progn
                   (run-hooks 'window-setup-hook)
                   (eq interprogram-cut-function #'ignore)
                   (eq interprogram-paste-function #'identity)
                   (not (memq #'neomacs--window-setup window-setup-hook)))
                 (let ((window-system 'neo)
                       (select-enable-clipboard t)
                       (select-enable-primary t)
                       calls)
                   (cl-letf (((symbol-function 'neomacs-selection-set)
                              (lambda (selection offer &optional _request-time _generation)
                                (push (list selection (and offer t)) calls))))
                     (gui-select-text "copied")
                     (equal (nreverse calls)
                            '((PRIMARY t) (CLIPBOARD t))))))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "t");
}

#[test]
fn x11_window_setup_does_not_focus_initial_frame_like_gnu() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    install_synthetic_startup_display(&mut eval, gui_display_identity());

    // GNU Emacs 31.1 does not call `x-focus-frame' during initial frame setup
    // (`src/xterm.c` leaves an X11 frame unfocused on a WM-less display until a
    // window manager or Lisp focuses it). Verify `neomacs--window-setup' leaves
    // focus untouched on X11.
    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win" nil t)
          (let ((focus-calls 0)
                (neomacs--native-window-system 'x)
                (window-system 'x))
            (setq neomacs-initialized nil
                  window-setup-hook nil)
            (let ((window-system 'neo))
              (window-system-initialization))
            (cl-letf (((symbol-function 'x-focus-frame)
                       (lambda (&rest _) (setq focus-calls (1+ focus-calls)))))
              (run-hooks 'window-setup-hook))
            focus-calls))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "0");
}

#[test]
fn neo_selection_backend_forwards_nil_to_disown_clipboard_and_primary() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let ((window-system 'neo)
                (system-type 'gnu/linux)
                (calls nil))
            (cl-letf (((symbol-function 'neomacs-selection-set)
                       (lambda (selection value &optional _request-time _generation)
                         (push (list selection value) calls))))
              (gui-backend-set-selection 'CLIPBOARD nil)
              (gui-backend-set-selection 'PRIMARY nil))
            (nreverse calls)))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "((CLIPBOARD nil) (PRIMARY nil))");
}

#[test]
fn neo_selection_backend_preserves_own_object_and_answers_local_targets() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let* ((window-system 'neo)
                 (system-type 'gnu/linux)
                 (selection-coding-system nil)
                 (stored (propertize "a\r\nb\r\n" 'yank-handler '(my-handler))))
            (cl-letf (((symbol-function 'neomacs-selection-set)
                       (lambda (_selection _offer &optional _request-time _generation) nil))
                      ((symbol-function 'neomacs-selection-get)
                       (lambda (&rest _) nil))
                      ((symbol-function 'neomacs-selection-owner)
                       (lambda (&rest _) 'this-process)))
              (gui-set-selection 'CLIPBOARD stored)
              (let ((own-utf8 (gui-get-selection 'CLIPBOARD 'UTF8_STRING))
                    (own-str (gui-get-selection 'CLIPBOARD 'STRING))
                    (own-targets (gui-get-selection 'CLIPBOARD 'TARGETS))
                    (own-image (gui-get-selection 'CLIPBOARD 'image/png)))
                (list
                 (eq own-utf8 stored)
                 (eq own-str stored)
                 (equal (get-text-property 0 'yank-handler own-utf8) '(my-handler))
                 (equal own-targets
                        '[TIMESTAMP MULTIPLE TEXT COMPOUND_TEXT STRING UTF8_STRING
                          text/plain text/plain\;charset=utf-8 TARGETS LENGTH DELETE
                          FILE_NAME CHARACTER_POSITION LINE_NUMBER COLUMN_NUMBER
                          OWNER_OS HOST_NAME USER CLASS NAME ATOM INTEGER SAVE_TARGETS])
                 own-image)))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t t nil)");
}

#[test]
fn neo_selection_backend_reads_foreign_targets_and_binary_mime_data() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let* ((window-system 'neo)
                 (system-type 'gnu/linux)
                 (selection-coding-system nil)
                 (png (unibyte-string 137 80 78 71 13 10 26 10))
                 (foreign-raw (propertize
                               (encode-coding-string "h\u00e9llo\r\nworld\r\n" 'utf-8-unix)
                               'foreign-selection 'UTF8_STRING)))
            (cl-letf (((symbol-function 'neomacs-selection-set)
                       (lambda (_selection _offer &optional _request-time _generation) nil))
                      ((symbol-function 'neomacs-selection-get)
                       (lambda (_selection target)
                         (cond
                          ((eq target 'TARGETS)
                           (vector 'image/png 'text/html 'UTF8_STRING))
                          ((eq target 'image/png)
                           (propertize png 'foreign-selection 'STRING))
                          ((memq target '(UTF8_STRING STRING TEXT))
                           foreign-raw)
                          (t nil)))))
              (gui-backend-set-selection 'CLIPBOARD "own")
              (gui-backend-set-selection 'CLIPBOARD nil)
              (let ((foreign-str (gui-get-selection 'CLIPBOARD 'STRING))
                    (foreign-text (gui-get-selection 'CLIPBOARD 'TEXT))
                    (foreign-utf8 (gui-get-selection 'CLIPBOARD 'UTF8_STRING))
                    (foreign-targets (gui-get-selection 'CLIPBOARD 'TARGETS))
                    (foreign-image (gui-get-selection 'CLIPBOARD 'image/png)))
                (list
                 (equal foreign-str "h\u00e9llo\nworld\n")
                 (equal foreign-text "h\u00e9llo\nworld\n")
                 (equal foreign-utf8 "h\u00e9llo\nworld\n")
                 (null (get-text-property 0 'foreign-selection foreign-str))
                 (equal foreign-targets (vector 'image/png 'text/html 'UTF8_STRING))
                 (equal foreign-image png)
                 (get-text-property 0 'foreign-selection foreign-image))))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t t t t image/png)");
}

#[test]
fn neo_selection_offer_carries_decoded_text_for_string_converter() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let ((window-system 'neo)
                (system-type 'gnu/linux)
                (selection-coding-system nil)
                captured)
            (let ((selection-converter-alist
                   (list (assq 'STRING selection-converter-alist))))
              (cl-letf (((symbol-function 'neomacs-selection-set)
                         (lambda (_selection offer &optional _request-time _generation)
                           (setq captured offer))))
                (gui-backend-set-selection 'CLIPBOARD "\u00e9")
                (let ((sentinel (assq '_NEOMACS_DECODED_TEXT captured))
                      (string-entry (assq 'STRING captured)))
                  (list
                   (equal (cdr sentinel)
                          (encode-coding-string "\u00e9" 'utf-8))
                   (equal (cdr (cdr string-entry)) (unibyte-string 233))))))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t)");
}

#[test]
fn neo_selection_offer_metadata_handles_raw_bytes_and_target_overrides() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let ((window-system 'neo)
                (system-type 'gnu/linux)
                (selection-coding-system nil))
            (let ((raw-ok
                   (let (raw-captured)
                     (cl-letf (((symbol-function 'neomacs-selection-set)
                                (lambda (_selection offer &optional _request-time _generation)
                                  (setq raw-captured offer))))
                       (gui-backend-set-selection 'CLIPBOARD
                                                  (unibyte-string 233))
                       (null (assq '_NEOMACS_DECODED_TEXT raw-captured))))))
              (gui-backend-set-selection
               'CLIPBOARD
               (propertize "A" 'STRING "B" 'UTF8_STRING "A"))
              (list
               raw-ok
               (equal (neomacs-selection-get 'CLIPBOARD 'STRING) "B")
               (equal (neomacs-selection-get 'CLIPBOARD 'UTF8_STRING) "A")))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t)");
}

#[test]
fn neo_selection_backend_keeps_local_meta_targets_when_owner_unknown() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let ((window-system 'neo)
                (system-type 'gnu/linux)
                (selection-coding-system nil))
            (cl-letf (((symbol-function 'neomacs-selection-owner)
                       (lambda (&rest _) 'unknown)))
              (gui-backend-set-selection 'CLIPBOARD "own")
              (let* ((before (gui-get-selection 'CLIPBOARD 'TARGETS))
                     (stamp (gui-get-selection 'CLIPBOARD 'TIMESTAMP))
                     (missing (gui-get-selection 'CLIPBOARD 'image/png))
                     (after (gui-get-selection 'CLIPBOARD 'TARGETS)))
                (list
                 (vectorp before)
                 (and (cl-find 'UTF8_STRING before) t)
                 (integerp stamp)
                 (null missing)
                 (equal before after))))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t t t)");
}

#[test]
fn neo_selection_backend_decodes_exact_string_reply_by_wire_tag() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let* ((window-system 'neo)
                 (system-type 'gnu/linux)
                 (selection-coding-system nil)
                 (latin1 (propertize (unibyte-string 99 233)
                                     'foreign-selection 'STRING)))
            (cl-letf (((symbol-function 'neomacs-selection-owner)
                       (lambda (&rest _) 'other-process))
                      ((symbol-function 'neomacs-selection-get)
                       (lambda (_selection target)
                         (when (eq target 'STRING) latin1))))
              (equal (gui-get-selection 'CLIPBOARD 'STRING) "c\u00e9"))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "t");
}

#[test]
fn neo_selection_backend_uses_backend_owned_primary_ownership_state() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let ((window-system 'neo)
                (system-type 'gnu/linux)
                (native-owner 'this-process))
            (cl-letf (((symbol-function 'neomacs-selection-set)
                       (lambda (&rest _) nil))
                      ((symbol-function 'neomacs-selection-owner)
                       (lambda (&rest _) native-owner)))
              (gui-backend-set-selection 'PRIMARY "selected")
              (list
               (and (gui-backend-selection-owner-p 'PRIMARY) t)
               (progn
                 (setq native-owner 'other-process)
                 (and (gui-backend-selection-owner-p 'PRIMARY) t))
               (progn
                 (setq native-owner 'none)
                 (and (gui-backend-selection-owner-p nil) t))
               (progn
                 (setq native-owner 'unknown)
                 (and (gui-backend-selection-owner-p 'PRIMARY) t))))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t nil nil nil)");
}

#[test]
fn neo_selection_backend_treats_an_owned_empty_primary_as_existing() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (condition-case err
              (let ((window-system 'neo)
                    (system-type 'gnu/linux)
                    (native-owner 'this-process))
                (cl-letf (((symbol-function 'neomacs-selection-set)
                           (lambda (&rest _) nil))
                          ((symbol-function 'neomacs-selection-exists-p)
                           (lambda (&rest _) nil))
                          ((symbol-function 'neomacs-selection-owner)
                           (lambda (&rest _) native-owner)))
                  (gui-backend-set-selection 'PRIMARY "")
                  (list
                   (and (gui-backend-selection-exists-p 'PRIMARY) t)
                   (progn
                     (setq native-owner 'none)
                     (and (gui-backend-selection-exists-p 'PRIMARY) t)))))
            (error (list 'caught err))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t nil)");
}

#[test]
fn neo_selection_backend_reconciles_native_owner_and_local_conversion_edges() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let* ((window-system 'neo)
                 (system-type 'gnu/linux)
                 (selection-coding-system nil)
                 (owner 'this-process)
                 (png (unibyte-string 137 80 78 71))
                 (foreign (propertize "foreign" 'foreign-selection 'UTF8_STRING)))
            (cl-letf (((symbol-function 'neomacs-selection-set)
                       (lambda (&rest _) nil))
                      ((symbol-function 'neomacs-selection-get)
                       (lambda (_selection target)
                         (cond ((eq target 'UTF8_STRING) foreign)
                               ((eq target 'image/png) (cons 'image/png png))
                               (t nil))))
                      ((symbol-function 'neomacs-selection-owner)
                       (lambda (&rest _) owner))
                      ((symbol-function 'neomacs-selection-exists-p)
                       (lambda (&rest _) nil)))
              (let* ((stored (copy-sequence "keep"))
                     (mutation-converter
                      (lambda (_selection _type input)
                        (when (stringp input)
                          (remove-text-properties 0 (length input)
                                                  '(composition nil) input))
                        (cons 'STRING input))))
                (put-text-property 0 4 'composition 'marker stored)
                (let ((selection-converter-alist
                       (cons (cons 'STRING mutation-converter)
                             selection-converter-alist)))
                  (gui-backend-set-selection 'CLIPBOARD stored)
                  (let ((preserved (not (null (get-text-property
                                               0 'composition stored)))))
                    (let ((selection-converter-alist
                           (cons (cons 'image/png
                                       (lambda (_selection _type _input)
                                         (cons 'image/png png)))
                                 selection-converter-alist)))
                      (let ((unwrapped-image (gui-get-selection 'CLIPBOARD 'image/png)))
                        (setq owner 'other-process)
                        (let ((foreign-value (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
                          (gui-backend-set-selection 'PRIMARY "p")
                          (setq owner 'none)
                          (list
                           preserved
                           (equal unwrapped-image png)
                           (equal foreign-value "foreign")
                           (null (assq 'CLIPBOARD neo--local-selection-alist))
                           (gui-backend-selection-exists-p 'PRIMARY)
                           (progn
                             (setq owner 'unknown)
                             (gui-backend-set-selection 'CLIPBOARD "stale")
                             (list
                              (equal (gui-get-selection 'CLIPBOARD 'UTF8_STRING)
                                     "foreign")
                              (null (assq 'CLIPBOARD
                                          neo--local-selection-alist))))))))))))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t t nil (t t))");
}

#[test]
fn neomacs_selection_primitives_round_trip_text_and_binary_targets() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (let ((png (unibyte-string 137 80 78 71 13 10 26 10)))
          (list
           (neomacs-selection-set
            'CLIPBOARD
            (list (cons 'UTF8_STRING "hello")
                  (cons 'image/png png)))
           (neomacs-selection-get 'CLIPBOARD 'UTF8_STRING)
           (equal (neomacs-selection-get 'CLIPBOARD 'image/png) png)
           (equal (neomacs-selection-get 'CLIPBOARD 'TARGETS)
                  '[UTF8_STRING image/png])
           (and (neomacs-selection-exists-p 'CLIPBOARD) t)
           (neomacs-selection-owner 'CLIPBOARD)
           (neomacs-selection-owner 'PRIMARY)
           (progn
             (neomacs-selection-set 'SECONDARY
                                    (list (cons 'image/png png)))
             (list (equal (neomacs-selection-get 'SECONDARY 'image/png) png)
                   (equal (neomacs-selection-get 'SECONDARY 'TARGETS)
                          '[image/png])
                   (and (neomacs-selection-exists-p 'SECONDARY) t)
                   (neomacs-selection-owner 'SECONDARY)))
           (progn
             (neomacs-selection-set 'CLIPBOARD nil)
             (list (neomacs-selection-get 'CLIPBOARD 'UTF8_STRING)
                   (neomacs-selection-exists-p 'CLIPBOARD)))
           (condition-case err
               (neomacs-selection-set
                'CLIPBOARD
                (list (cons 'UTF8_STRING "h\u00e9llo")))
             (error (car err)))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        rendered,
        "(nil \"hello\" t t t this-process none (t t t this-process) (nil nil) error)"
    );
}

#[test]
fn neo_secondary_selection_round_trip_and_t_alias_match_gnu() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let ((window-system 'neo)
                (system-type 'gnu/linux)
                (selection-coding-system nil))
            (gui-set-selection 'SECONDARY "sec-hello")
            (let* ((got (gui-get-selection 'SECONDARY))
                   (owner-sec (gui-backend-selection-owner-p 'SECONDARY))
                   (owner-t (gui-backend-selection-owner-p t))
                   (exists-sec (gui-backend-selection-exists-p 'SECONDARY))
                   (exists-t (gui-backend-selection-exists-p t))
                   (_ (gui-set-selection 'SECONDARY nil))
                   (after-got (gui-get-selection 'SECONDARY))
                   (after-owner-t (gui-backend-selection-owner-p t))
                   (after-exists-t (gui-backend-selection-exists-p t)))
              (list got owner-sec owner-t exists-sec exists-t
                    after-got after-owner-t after-exists-t))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(\"sec-hello\" t t t t nil nil nil)");
}

#[test]
fn neo_selection_generation_rejects_stale_loss_and_refresh() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let* ((window-system 'neo)
                 (system-type 'gnu/linux)
                 (selection-coding-system nil)
                 (captured nil)
                 (lost nil)
                 (hook (lambda (selection) (push selection lost))))
            (cl-letf (((symbol-function 'neomacs-selection-set)
                       (lambda (_selection offer &optional _request-time generation)
                         (setq captured (list offer generation))
                         nil)))
              (let ((neo--selection-generation-counter 0)
                    (neo--local-selection-alist nil))
                (add-hook 'x-lost-selection-functions hook)
                (unwind-protect
                    (progn
                      (gui-backend-set-selection 'CLIPBOARD "one")
                      (let* ((entry (assq 'CLIPBOARD neo--local-selection-alist))
                             (generation (nth 4 entry))
                             (stale-generation (1+ generation)))
                        (neo--handle-lost-selection 'CLIPBOARD stale-generation)
                        (let ((after-stale
                               (and (assq 'CLIPBOARD neo--local-selection-alist) t))
                              (bad-refresh
                               (neo--selection-refresh-offer 'CLIPBOARD stale-generation))
                              (good-refresh
                               (neo--selection-refresh-offer 'CLIPBOARD generation))
                              (captured-generation (nth 1 captured))
                              (captured-offer (car captured)))
                          (neo--handle-lost-selection 'CLIPBOARD generation)
                          (list
                           (and (integerp generation) (> generation 0))
                           after-stale
                           (null bad-refresh)
                           (and good-refresh (assq 'UTF8_STRING good-refresh) t)
                           (eql captured-generation generation)
                           (null (assq '_NEOMACS_OWNERSHIP_GENERATION captured-offer))
                           (null (assq 'CLIPBOARD neo--local-selection-alist))
                           (equal (nreverse lost) '(CLIPBOARD))))))
                  (remove-hook 'x-lost-selection-functions hook))))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t t t t t t)");
}

#[test]
fn neo_selection_dynamic_target_property_and_owned_read_refresh_locally() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let* ((window-system 'neo)
                 (system-type 'gnu/linux)
                 (selection-coding-system nil)
                 (captured nil)
                 (buffer (generate-new-buffer " *neo-dynamic-target*")))
            (unwind-protect
                (cl-letf (((symbol-function 'neomacs-selection-set)
                           (lambda (_selection offer &optional request-time _generation)
                             (setq captured (list offer request-time))
                             nil)))
                  (let ((markers (with-current-buffer buffer
                                   (insert "before")
                                   (cons (copy-marker (point-min))
                                         (copy-marker (point-max) t))))
                        (stored (propertize "static" 'UTF8_STRING nil)))
                    (setq stored (with-current-buffer buffer
                                   (propertize "static" 'UTF8_STRING markers)))
                    (gui-backend-set-selection 'CLIPBOARD stored)
                    (let ((property-dynamic (nth 1 captured)))
                      (gui-backend-set-selection 'PRIMARY markers)
                      (with-current-buffer buffer
                        (goto-char (point-max))
                        (insert " and after"))
                      (let ((read (neomacs-selection-get 'PRIMARY 'UTF8_STRING)))
                        (list
                         (and property-dynamic t)
                         (equal read "before and after"))))))
              (kill-buffer buffer))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t)");
}

#[test]
fn neo_selection_nested_target_strings_are_static() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let* ((window-system 'neo)
                 (system-type 'gnu/linux)
                 (markers (cons (copy-marker 1) (copy-marker 2)))
                 (inner (propertize "inner" 'UTF8_STRING markers))
                 (outer (propertize "outer" 'UTF8_STRING inner))
                 (direct (propertize "direct" 'UTF8_STRING markers)))
            (list
             (and (neo--dynamic-selection-value-p inner) t)
             (not (neo--dynamic-selection-value-p outer))
             (and (neo--dynamic-selection-value-p direct) t))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t)");
}

#[test]
fn neo_selection_owned_target_read_ignores_unrelated_converter() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let* ((window-system 'neo)
                 (system-type 'gnu/linux)
                 (selection-coding-system nil)
                 (selection-converter-alist
                  (cons (cons 'image/png
                              (cons (lambda (&rest _) t)
                                    (lambda (_selection _type _value)
                                      (current-buffer))))
                        selection-converter-alist)))
            (cl-letf (((symbol-function 'neomacs-selection-set)
                       (lambda (&rest _) nil)))
              (gui-backend-set-selection 'CLIPBOARD "ok")
              (neomacs-selection-get 'CLIPBOARD 'UTF8_STRING))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "\"ok\"");
}

#[test]
fn neo_selection_direct_set_and_clear_override_older_lisp_entry() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let ((window-system 'neo)
                (system-type 'gnu/linux)
                (selection-coding-system nil))
            (gui-backend-set-selection 'CLIPBOARD "A")
            (neomacs-selection-set
             'CLIPBOARD
             (list (cons 'UTF8_STRING "B")))
            (let ((after-set (neomacs-selection-get 'CLIPBOARD 'UTF8_STRING)))
              (neomacs-selection-set 'CLIPBOARD nil)
              (list
               (equal after-set "B")
               (null (neomacs-selection-get 'CLIPBOARD 'UTF8_STRING))
               (null (neomacs-selection-get 'CLIPBOARD 'TARGETS))))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t)");
}

#[test]
fn neo_selection_dynamic_values_refresh_and_lost_selection_runs_hook() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win.el" nil t)
          (let* ((window-system 'neo)
                 (system-type 'gnu/linux)
                 (selection-coding-system nil)
                 (captured nil)
                 (buffer (generate-new-buffer " *neo-dynamic-selection*")))
            (unwind-protect
                (cl-letf (((symbol-function 'neomacs-selection-set)
                           (lambda (_selection offer &optional request-time _generation)
                             (setq captured (list offer request-time))
                             nil))
                          ((symbol-function 'neomacs-selection-get)
                           (lambda (&rest _) nil))
                          ((symbol-function 'neomacs-selection-owner)
                           (lambda (&rest _) 'this-process)))
                  (let ((markers (with-current-buffer buffer
                                   (insert "before")
                                   (cons (copy-marker (point-min))
                                         (copy-marker (point-max) t)))))
                    (gui-backend-set-selection 'CLIPBOARD markers)
                    (let* ((offer (car captured))
                           (dynamic (nth 1 captured))
                           (initial (cdr (cdr (assq 'UTF8_STRING offer)))))
                      (with-current-buffer buffer
                        (goto-char (point-max))
                        (insert " and after"))
                      (let* ((refreshed (neo--selection-refresh-offer 'CLIPBOARD))
                             (updated (cdr (cdr (assq 'UTF8_STRING refreshed)))))
                        (gui-backend-set-selection 'CLIPBOARD "fixed")
                        (let* ((fixed-offer (car captured))
                               (fixed-dynamic (nth 1 captured))
                               (fixed-text (cdr (cdr (assq 'UTF8_STRING
                                                           fixed-offer))))
                               (lost nil)
                               (hook (lambda (selection)
                                       (setq lost selection))))
                          (add-hook 'x-lost-selection-functions hook)
                          (unwind-protect
                              (neo--handle-lost-selection 'CLIPBOARD)
                            (remove-hook 'x-lost-selection-functions hook))
                          (list
                           (and dynamic t)
                           (equal initial "before")
                           (and refreshed
                                (equal updated "before and after"))
                           (not fixed-dynamic)
                           (equal fixed-text "fixed")
                           (null (assq 'CLIPBOARD neo--local-selection-alist))
                           (and (eq lost 'CLIPBOARD) t)))))))
              (kill-buffer buffer))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(t t t t t t t)");
}

#[test]
fn startup_gui_selection_host_keeps_offers_per_selection_name() {
    use neomacs_display_protocol::{
        SelectionName, SelectionOfferData, SelectionReply, SelectionRequest,
    };

    let mut host = StartupGuiDisplayHost {
        identity: gui_display_identity(),
        selections: std::collections::HashMap::new(),
        selection_writes: Vec::new(),
    };
    let primary = Arc::new(SelectionOfferData::text("primary").expect("primary offer"));
    let clipboard = Arc::new(SelectionOfferData::text("clipboard").expect("clipboard offer"));
    host.selection_set(SelectionName::primary(), Some(primary.clone()))
        .expect("set primary");
    host.selection_set(SelectionName::clipboard(), Some(clipboard.clone()))
        .expect("set clipboard");

    assert_eq!(
        host.selection_exists(SelectionName::primary())
            .expect("primary exists"),
        neomacs_display_protocol::SelectionExistence::Present
    );
    assert_eq!(
        host.selection_exists(SelectionName::clipboard())
            .expect("clipboard exists"),
        neomacs_display_protocol::SelectionExistence::Present
    );
    let reply = host
        .selection_get(
            SelectionName::primary(),
            SelectionRequest::Target(
                neomacs_display_protocol::SelectionTarget::new("UTF8_STRING").expect("target"),
            ),
        )
        .expect("read primary");
    assert!(
        matches!(reply, SelectionReply::Data(neomacs_display_protocol::SelectionValue::Data(data)) if data == primary.entry_for(&neomacs_display_protocol::SelectionTarget::new("UTF8_STRING").expect("target")).expect("entry").data().clone())
    );

    host.selection_set(SelectionName::primary(), None)
        .expect("clear primary");
    assert_eq!(
        host.selection_exists(SelectionName::primary())
            .expect("primary absent"),
        neomacs_display_protocol::SelectionExistence::Absent
    );
    assert_eq!(
        host.selection_exists(SelectionName::clipboard())
            .expect("clipboard remains"),
        neomacs_display_protocol::SelectionExistence::Present
    );
    assert_eq!(
        host.selection_writes,
        vec![
            SelectionName::primary(),
            SelectionName::clipboard(),
            SelectionName::primary()
        ]
    );
}

#[test]
fn neo_selection_backend_routes_x11_frames_to_native_clipboard() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    install_synthetic_startup_display(&mut eval, gui_display_identity());
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());

    let rendered = eval
        .eval_str(
            r#"
        (progn
          (require 'cl-lib)
          (load "term/neo-win" nil t)
          (condition-case err
              (let* ((frame (selected-frame))
                     (system-type 'gnu/linux)
                     (select-enable-clipboard t)
                     (select-enable-primary nil))
                (gui-select-text "copied")
                (list (window-system)
                      (window-system (selected-frame))
                      (gui-get-selection 'CLIPBOARD 'UTF8_STRING)
                      (and (gui-backend-selection-owner-p 'CLIPBOARD) t)
                      (and (gui-backend-selection-exists-p 'CLIPBOARD) t)
                      (and (gui-backend-selection-exists-p 'PRIMARY) t)
                      (frame-parameter frame 'window-system)
                      (frame-parameter frame 'display)))
            (error (list 'error err))))
        "#,
        )
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(rendered, "(x x \"copied\" t t nil x \":42\")");
}

#[test]
fn configure_gnu_startup_state_clears_window_system_for_tty_boots() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let scratch = eval.buffer_manager_view_mut().create_buffer("*scratch*");
    let frame_id = eval.frame_manager_mut().create_frame("F1", 80, 25, scratch);
    let startup = StartupOptions {
        frontend: FrontendKind::Tty,
        forwarded_args: vec!["neomacs".into(), "-q".into()],
        gui: Default::default(),
        explicit_display: None,
        terminal_device: Some("/dev/tty".into()),
        noninteractive: false,
        start_directory: StartDirectory::Inherited,
        launch_directory: None,
        daemon: None,
        temacs_mode: None,
        dump_file_override: None,
        no_site_lisp: false,
        no_loadup: false,
        no_build_details: false,
        rows_query_admission: neomacs_layout_engine::RowsQueryAdmission::Off,
    };
    configure_gnu_startup_state(&mut eval, frame_id, &startup);

    assert_eq!(
        eval.default_value_only_by_name("window-system"),
        Some(Value::NIL)
    );
    assert_eq!(
        eval.default_value_only_by_name("initial-window-system"),
        Some(Value::NIL)
    );
    assert_eq!(
        eval.default_value_only_by_name("command-line-args"),
        Some(Value::list(vec![
            Value::string("neomacs"),
            Value::string("-q")
        ]))
    );
    assert_eq!(
        eval.default_value_only_by_name("command-line-args-left"),
        Some(Value::list(vec![Value::string("-q")]))
    );
    let frame = eval
        .frame_manager()
        .get(frame_id)
        .expect("selected TTY frame should exist");
    // NEITHER display-derived parameter may be invented in Rust.  GNU's
    // `make_initial_frame' (src/frame.c:1423) sets neither, and both are
    // computed by `frame-set-background-mode' (lisp/frame.el:1526), which this
    // bare `neovm_core::emacs_core::eval_hook_installers::new_context()' -- GNU before loadup -- has not loaded.  Seeding
    // them here is DIVERGENCES.md 157's bug, and this row is the guard.
    assert_eq!(
        frame.parameter("display-type"),
        None,
        "display-type is DERIVED by frame-set-background-mode (lisp/frame.el:1526); \
         Rust must not seed it"
    );
    assert_eq!(
        frame.parameter("background-mode"),
        None,
        "background-mode is DERIVED by frame-set-background-mode (lisp/frame.el:1526); \
         Rust must not seed it"
    );
    // Nor may the TERMINAL parameter be invented, and that is the half
    // DIVERGENCES.md 157 handed on.  `frame-terminal-default-bg-mode'
    // (lisp/frame.el:1588-1599) is the FIRST clause of
    // `frame--current-background-mode' (lisp/frame.el:1505-1524), so a non-nil
    // value there WINS over the colour and the tty type -- permanently, for the
    // life of the terminal.  GNU's only writer is `xterm--set-background-mode'
    // (lisp/term/xterm.el:1309-1316), from a real OSC-11 reply; with no reply
    // the slot stays nil and the mode is derived from the background colour.
    assert_eq!(
        eval.eval_str("(terminal-parameter nil 'background-mode)")
            .expect("terminal-parameter probe"),
        Value::NIL,
        "background-mode on the TERMINAL is GNU's OSC-11 reply slot \
         (lisp/term/xterm.el:1309-1316); Rust must not seed it from a guess"
    );
    let frame = eval
        .frame_manager()
        .get(frame_id)
        .expect("selected TTY frame should exist");
    assert_eq!(
        frame.parameter("tty"),
        Some(Value::string(default_controlling_tty_name()))
    );
    assert_eq!(
        frame.parameter("tty-type"),
        std::env::var("TERM")
            .ok()
            .filter(|value| !value.is_empty())
            .map(Value::string)
    );
}

#[test]
fn live_tty_defface_keeps_dark_color_parent_attributes_through_inverse_video() {
    let mut eval = create_bootstrap_evaluator_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    configure_terminal_runtime(TerminalRuntimeConfig::interactive(
        Some("screen-256color".to_string()),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(
            256,
        ),
    ));
    let display = bootstrap_tty_display_config(Interactivity::Interactive);
    let _bootstrap = bootstrap_buffers(&mut eval, 160, 50, display);
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected TTY frame")
        .id;
    let startup = StartupOptions {
        frontend: FrontendKind::Tty,
        forwarded_args: vec!["neomacs".into(), "-Q".into()],
        gui: Default::default(),
        explicit_display: None,
        terminal_device: None,
        noninteractive: false,
        start_directory: StartDirectory::Inherited,
        launch_directory: None,
        daemon: None,
        temacs_mode: None,
        dump_file_override: None,
        no_site_lisp: true,
        no_loadup: false,
        no_build_details: false,
        rows_query_admission: neomacs_layout_engine::RowsQueryAdmission::Off,
    };
    configure_gnu_startup_state(&mut eval, frame_id, &startup);

    eval.eval_str(
        r#"(progn
             (defface neomacs-test-branch-local
               '((((class color) (background light)) :foreground "SkyBlue4")
                 (((class color) (background dark)) :foreground "LightSkyBlue1"))
               "Parent face.")
             (defface neomacs-test-branch-current
               '((((supports (:box t)))
                  :inherit neomacs-test-branch-local :box t)
                 (t :inherit neomacs-test-branch-local :inverse-video t))
               "Current face."))"#,
    )
    .expect("define Magit-shaped TTY faces");
    eval.sync_runtime_faces_for_frame(frame_id);

    let resolver = neomacs_layout_engine::neovm_bridge::FaceResolver::new(
        eval.face_table(),
        0x00e5e5e5,
        0x00333333,
        1.0,
        None,
    );
    let current = resolver.resolve_named_face("neomacs-test-branch-current");
    assert_eq!(
        current.fg, 0x00333333,
        "GNU realizes the inherited terminal-default background before inverse-video swaps it into the foreground slot"
    );
    assert!(
        !current.use_default_foreground,
        "a terminal-default background moved into the foreground slot is the concrete frame background, not terminal-default foreground"
    );
    assert_eq!(
        current.bg, 0x00b0e2ff,
        "the inverse face background must retain its inherited LightSkyBlue1 foreground"
    );
    assert!(!current.use_default_background);
    assert!(
        !current.terminal_inverse_video,
        "one concrete inherited color must not collapse into default/default inverse video"
    );

    let composed = resolver
        .resolve_face_value_over(
            resolver.default_face(),
            &Value::symbol("neomacs-test-branch-current"),
        )
        .expect("compose current-branch text-property face over the buffer base face");
    assert_eq!(
        composed.fg, 0x00333333,
        "the text-property composition path must realize inverse-video with the inherited frame background"
    );
    assert!(!composed.use_default_foreground);
    assert_eq!(
        composed.bg, 0x00b0e2ff,
        "the text-property composition path must retain the inherited LightSkyBlue1 foreground as its background"
    );
    assert!(!composed.use_default_background);
    assert!(!composed.terminal_inverse_video);
}

#[test]
fn configure_gnu_startup_state_marks_batch_mode_noninteractive() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let startup = StartupOptions {
        frontend: FrontendKind::Tty,
        forwarded_args: ["neomacs", "-Q", "--eval", "(princ 1)"]
            .map(OsString::from)
            .to_vec(),
        gui: Default::default(),
        explicit_display: None,
        terminal_device: None,
        noninteractive: true,
        start_directory: StartDirectory::Inherited,
        launch_directory: None,
        daemon: None,
        temacs_mode: None,
        dump_file_override: None,
        no_site_lisp: false,
        no_loadup: false,
        no_build_details: false,
        rows_query_admission: neomacs_layout_engine::RowsQueryAdmission::Off,
    };
    let frame = startup_state_test_frame(&mut eval);
    configure_gnu_startup_state(&mut eval, frame, &startup);

    assert_eq!(
        eval.default_value_only_by_name("noninteractive"),
        Some(Value::T)
    );
    assert_eq!(
        eval.default_value_only_by_name("gc-cons-percentage"),
        Some(Value::make_float(1.0))
    );
    // A noninteractive startup never activates the startup GC ceiling: the
    // batch script runs inside `normal-top-level` and the settling timer that
    // releases the ceiling cannot fire, so GNU semantics (no ceiling) apply.
    assert_eq!(
        eval.default_value_only_by_name("neomacs--startup-gc-ceiling-active"),
        Some(Value::NIL)
    );
    assert_eq!(
        eval.default_value_only_by_name("command-line-args"),
        Some(Value::list(vec![
            Value::string("neomacs"),
            Value::string("-Q"),
            Value::string("--eval"),
            Value::string("(princ 1)"),
        ]))
    );
}

#[test]
fn configure_gnu_startup_state_seeds_command_line_args_left_for_gnu_startup() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let startup = gui_startup_with_args(&["-Q", "-l", "/tmp/demo.el"]);
    let frame = startup_state_test_frame(&mut eval);
    configure_gnu_startup_state(&mut eval, frame, &startup);

    assert_eq!(
        eval.default_value_only_by_name("command-line-args-left"),
        Some(Value::list(vec![
            Value::string("-Q"),
            Value::string("-l"),
            Value::string("/tmp/demo.el")
        ]))
    );
}

#[test]
fn bootstrap_buffers_seed_frame_with_renderer_metrics() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    assert_selected_frame_matches_materialized_default_metrics(&eval);
    let expected_pixel_size = eval
        .eval_str("(font-get (face-attribute 'default :font) :size)")
        .expect("bootstrap font pixel size")
        .as_int()
        .expect("integer bootstrap font pixel size") as f32;
    let frame = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap");
    assert_eq!(frame.font_pixel_size, expected_pixel_size);
    let font_param = frame
        .parameter("font")
        .expect("bootstrap GUI frame should seed a font frame parameter");
    assert!(font_param.is_string());
    let minibuffer_height = frame
        .minibuffer_leaf
        .as_ref()
        .expect("minibuffer leaf")
        .bounds()
        .height;
    assert_eq!(minibuffer_height, frame.char_height);
}

#[test]
fn startup_dimensions_gui_matches_gnu_default_text_grid() {
    let metrics = bootstrap_frame_metrics();
    let default_display = gui_display_identity();
    let (width, height) = startup_dimensions_for_gui(metrics, &default_display);
    // GNU's default GUI frame is an 80x36 text grid, minibuffer included
    // (frame.c gui_figure_window_size). The requested window reserves the
    // scroll bar + both 8px fringes on the sides and the menu + tool bars on
    // top, so the text grid lands on 80x36 instead of the chrome eating into
    // it. The GUI oracle row frame_text_height_matches_gnu_* checks the
    // realized frame against GNU.
    // GNU xfns.c:x_set_scroll_bar_default_width / nsfns.m:2526-2542 use the
    // toolkit's pixel band (not a font cell) plus 2 * internal-border-width
    // (GNU nsfns.m:1348 = 2 px on macOS, 0 px on Linux GTK3); startup and
    // layout share both defaults.
    let border = 2.0 * neovm_core::window::GUI_DEFAULT_INTERNAL_BORDER_WIDTH as f32;
    let side_chrome =
        neovm_core::window::GUI_SCROLL_BAR_DEFAULT_WIDTH_PX as f32 + 2.0 * 8.0 + border;
    let top_chrome = if cfg!(target_os = "macos") {
        border
    } else {
        metrics.char_height
            + neovm_core::window::default_gui_tool_bar_line_height(metrics.font_pixel_size) as f32
            + border
    };
    assert_eq!(
        width,
        (80.0 * metrics.char_width + side_chrome).round() as u32
    );
    assert_eq!(
        height,
        (36.0 * metrics.char_height + top_chrome).round() as u32
    );

    // An observed connection scroll-bar width (e.g. macOS 26 NSScroller = 17)
    // routes through the same `startup_dimensions_for_gui` path.
    let observed = neomacs_display_protocol::GraphicalDisplayIdentity::named(
        neomacs_display_protocol::GraphicalBackend::Cocoa,
        "cocoa-observed-17",
    )
    .expect("display identity");
    observed.observe_default_scroll_bar_width_px(17);
    let (observed_width, observed_height) = startup_dimensions_for_gui(metrics, &observed);
    assert_eq!(observed_width, width + 1);
    assert_eq!(observed_height, height);
}

#[test]
fn per_display_default_scroll_bar_width_is_isolated_between_connections() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let f1 = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .id;
    let buf_id = eval.buffer_manager().current_buffer().unwrap().id();
    let f2 = eval
        .frame_manager_mut()
        .create_frame("F2", 960, 640, buf_id);

    let cocoa_17 = neomacs_display_protocol::GraphicalDisplayIdentity::named(
        neomacs_display_protocol::GraphicalBackend::Cocoa,
        "cocoa-17",
    )
    .expect("display identity");
    cocoa_17.observe_default_scroll_bar_width_px(17);

    let x11_default = neomacs_display_protocol::GraphicalDisplayIdentity::named(
        neomacs_display_protocol::GraphicalBackend::X11,
        ":99",
    )
    .expect("display identity");

    {
        use neovm_core::window::{DisplayFrameExt as _, FrameDisplayIdentity};
        eval.frame_manager_mut()
            .get_mut(f1)
            .unwrap()
            .set_display_identity(FrameDisplayIdentity::Graphical(cocoa_17));
        let frame2 = eval.frame_manager_mut().get_mut(f2).unwrap();
        frame2.set_display_identity(FrameDisplayIdentity::Graphical(x11_default));
        frame2.window_system = Some(Value::symbol("neo"));
        frame2.set_parameter(Value::symbol("window-system"), Value::symbol("neo"));
        frame2.set_parameter(
            Value::symbol("vertical-scroll-bars"),
            Value::symbol("right"),
        );
    }

    let sbw1 = eval
        .eval_str("(list (frame-scroll-bar-width) (frame-parameter nil 'scroll-bar-width) (window-scroll-bar-width))")
        .expect("f1 scroll-bar queries");
    assert_eq!(print_value_with_eval(&eval, &sbw1), "(17 17 17)");

    eval.frame_manager_mut().select_frame(f2);
    let sbw2 = eval
        .eval_str("(list (frame-scroll-bar-width) (frame-parameter nil 'scroll-bar-width) (window-scroll-bar-width))")
        .expect("f2 scroll-bar queries");
    assert_eq!(print_value_with_eval(&eval, &sbw2), "(16 16 16)");
}

#[test]
fn startup_dimensions_noninteractive_tty_matches_gnu_initial_frame() {
    assert_eq!(startup_dimensions_for_tty(true, false), (80, 25));
}

#[test]
fn startup_dimensions_daemon_skips_the_initial_tty_fatal_checks() {
    assert!(!initial_tty_fatal_checks_apply(false, true));
    assert!(!initial_tty_fatal_checks_apply(true, false));
    assert!(initial_tty_fatal_checks_apply(false, false));
    assert_eq!(startup_dimensions_for_tty(false, true), (80, 25));
}

#[test]
fn bootstrap_frame_metrics_uses_default_face_height_pixels() {
    let metrics = bootstrap_frame_metrics();
    let expected = if cfg!(target_os = "macos") {
        // GNU Emacs 31.1 macos-ns renders at 72 DPI (points == pixels):
        // face height 100 (10 pt) opens at pixelsize=10.
        10.0
    } else if cfg!(windows) {
        FontSizing::windows_dip().face_height_to_layout_pixels(100)
    } else {
        face_height_to_gnu_x11_fallback_pixels(100)
    };
    assert_eq!(metrics.font_pixel_size, expected);
}

#[test]
fn wayland_font_policy_uses_logical_dpi_not_xft_dpi() {
    assert_eq!(
        FontSizing::logical().face_height_to_layout_pixels(100),
        13.0
    );
}

#[test]
fn wayland_bootstrap_frame_metrics_use_logical_default_font_size() {
    let metrics = bootstrap_frame_metrics_for_font_sizing(FontSizing::logical());
    assert_eq!(metrics.font_pixel_size, 13.0);
}

#[test]
fn gui_font_policy_uses_the_observed_xwayland_backend() {
    let observation = neomacs_display_protocol::DisplayObservation::X11(
        neomacs_display_protocol::X11DisplayObservation::new(
            neomacs_display_protocol::XServerKind::Xwayland,
            None,
            Some(
                neomacs_display_protocol::DisplayHeightGeometry::new(1080, 800)
                    .expect("valid test geometry"),
            ),
        ),
    );

    assert_eq!(
        gui_frame_font_scale_from_observation(observation)
            .font_sizing()
            .layout_dpi(),
        96.0
    );
}

#[test]
fn bootstrap_display_keeps_the_resolved_gui_font_scale() {
    let observation = neomacs_display_protocol::DisplayObservation::Wayland;
    let resolved = gui_frame_font_scale_from_observation(observation);
    let display = bootstrap_gui_display_config(
        Interactivity::Interactive,
        resolved,
        neomacs_display_protocol::GraphicalDisplayIdentity::anonymous_connection(
            neomacs_display_protocol::GraphicalBackend::Wayland,
        ),
    );

    assert_eq!(display.frame_font_scale(), Some(resolved));
    assert_eq!(display.font_sizing(), resolved.font_sizing());
    assert_eq!(display.frontend(), FrontendKind::Gui);

    let tty = bootstrap_tty_display_config(Interactivity::Interactive);
    assert_eq!(tty.frame_font_scale(), None);
    assert_eq!(tty.frontend(), FrontendKind::Tty);
}

#[test]
fn x11_fallback_policy_keeps_gnu_dpi_conversion() {
    assert_eq!(
        FontSizing::gnu_x11_fallback().face_height_to_layout_pixels(100),
        face_height_to_gnu_x11_fallback_pixels(100)
    );
}

#[test]
fn relative_face_height_uses_policy_default_font_size() {
    let face = neovm_core::face::Face {
        height: Some(FaceHeight::Relative(2.0)),
        ..Default::default()
    };
    assert_eq!(FontSizing::logical().font_size_px_for_face(&face), 26.0);
}

#[test]
fn bootstrap_default_font_name_uses_pixel_size_field() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let font_name = eval
        .eval_str("(frame-parameter nil 'font)")
        .expect("frame font name");
    let fields = font_name
        .as_utf8_str()
        .expect("XLFD string")
        .split('-')
        .collect::<Vec<_>>();
    // GNU's 10pt fallback opens at 14px on this 100-DPI display policy.
    assert_eq!(fields[7], "14");
    assert_eq!(fields[3], "regular");
}

#[test]
fn bootstrap_buffers_reuses_selected_startup_frame_when_one_already_exists() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let old_buffer = eval.buffer_manager_view_mut().create_buffer("*old*");
    let old_frame = eval
        .frame_manager_mut()
        .create_frame("old", 320, 200, old_buffer);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(old_frame)
            .expect("old frame should exist");
        frame.set_title_value(Value::string("old"));
    }

    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    assert_selected_frame_matches_materialized_default_metrics(&eval);

    assert_eq!(eval.frame_manager().frame_list().len(), 1);
    let selected = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap");
    assert_eq!(selected.id, old_frame);
    assert_eq!(selected.width, 960);
    assert_eq!(selected.height, 640);
    assert_eq!(selected.effective_window_system(), Some(Value::symbol("x")));
    assert_eq!(selected.name_runtime_string_owned(), "F1");
    assert_eq!(selected.title_runtime_string_owned(), None);
    let minibuffer_height = selected
        .minibuffer_leaf
        .as_ref()
        .expect("minibuffer leaf")
        .bounds()
        .height;
    assert_eq!(minibuffer_height, selected.char_height);
}

#[test]
fn bootstrap_buffers_reuses_cached_surrogate_frame_when_it_is_the_only_selected_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let old_buffer = eval.buffer_manager_view_mut().create_buffer("*old*");
    let surrogate = eval
        .frame_manager_mut()
        .create_frame("F1", 80, 25, old_buffer);

    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    assert_selected_frame_matches_materialized_default_metrics(&eval);

    assert_eq!(eval.frame_manager().frame_list().len(), 1);
    let selected = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap");
    assert_eq!(selected.id, surrogate);
    assert_eq!(selected.width, 960);
    assert_eq!(selected.height, 640);
    assert_eq!(selected.effective_window_system(), Some(Value::symbol("x")));
}

/// GNU `make_initial_frame` assigns the user-visible name `F1` from its
/// dedicated `tty_frame_count`; object allocation history is irrelevant.  A
/// pdump surrogate can therefore have a later internal frame id and still
/// become the initial live TTY frame named `F1`.
#[test]
fn bootstrap_buffers_names_reused_initial_tty_frame_f1_after_surrogate_allocation() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("cached bootstrap evaluator");
    let old_buffer = eval.buffer_manager_view_mut().create_buffer("*old*");
    let dump_only = eval
        .frame_manager_mut()
        .create_frame("dump-only", 80, 25, old_buffer);
    let surrogate = eval
        .frame_manager_mut()
        .create_frame("surrogate", 80, 25, old_buffer);
    assert!(eval.frame_manager_mut().select_frame(surrogate));
    assert!(
        eval.frame_manager_mut()
            .delete_frame(dump_only)
            .was_deleted()
    );

    let _bootstrap = bootstrap_buffers(
        &mut eval,
        160,
        50,
        bootstrap_tty_display_config(Interactivity::Interactive),
    );

    let selected = eval
        .frame_manager()
        .selected_frame()
        .expect("selected initial TTY frame after bootstrap");
    assert_eq!(selected.id, surrogate);
    assert_eq!(selected.name_runtime_string_owned(), "F1");
}

#[test]
fn bootstrap_buffers_reuses_existing_named_buffers_in_cached_bootstrap() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let original_scratch = eval
        .buffer_manager()
        .find_buffer_by_name("*scratch*")
        .expect("bootstrap scratch");

    let bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());

    assert_eq!(bootstrap.scratch_id, original_scratch);
    let scratch_count = eval
        .buffer_manager()
        .buffer_list()
        .into_iter()
        .filter(|id| {
            eval.buffer_manager()
                .get(*id)
                .is_some_and(|buffer| buffer.name_runtime_string_owned() == "*scratch*")
        })
        .count();
    assert_eq!(scratch_count, 1);
}

#[test]
fn bootstrap_buffers_clears_predump_messages_buffer_contents() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let messages_id = eval
        .buffer_manager()
        .find_buffer_by_name("*Messages*")
        .expect("bootstrap messages");
    {
        let mut buffers = eval.buffer_manager_view_mut();
        buffers
            .widen_and_goto_end(messages_id)
            .expect("live messages buffer");
        buffers
            .insert_into_buffer(messages_id, "stale predump log\n")
            .expect("live messages buffer");
    }

    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());

    let messages = eval
        .buffer_manager()
        .get(messages_id)
        .expect("messages buffer after bootstrap");
    assert_eq!(messages.buffer_string(), "");
    assert_eq!(messages.point_emacs_byte_pos().get(), 0);
}

#[test]
fn gnu_startup_keeps_scratch_selected_under_q_startup() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    run_gnu_startup(&mut eval);

    let current = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer after startup");
    assert_eq!(current.name_runtime_string_owned(), "*scratch*");
}

#[test]
fn gnu_startup_reused_gui_frame_installs_common_window_key_translations() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"
        (list
         (lookup-key local-function-key-map [M-backspace])
         (lookup-key local-function-key-map [M-delete])
         (terminal-parameter nil 'x-setup-function-keys)
         (key-binding [M-backspace])
         (key-binding [M-delete])
         (key-binding [?\M-\d]))
        "#,
        )
        .expect("key translation probe should evaluate");
    let rendered = print_value_with_eval(&eval, &result);
    assert_eq!(
        rendered,
        "([134217855] [134217855] t nil nil backward-kill-word)"
    );
}

#[test]
fn gnu_startup_keeps_bootstrap_gui_frame_instead_of_creating_replacement_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);

    eval.eval_str(
        r#"
        (progn
          (setq neomacs--probe-handle-args-called nil)
          (setq neomacs--probe-window-system-init-called nil)
          (setq neomacs--probe-frame-initialize-called nil)
          (setq neomacs--probe-normal-top-level-called nil)
          (setq neomacs--probe-command-line-called nil)
          (setq neomacs--probe-top-level-before top-level)
          (setq neomacs--orig-handle-args-function
                (symbol-function 'handle-args-function))
          (setq neomacs--orig-window-system-initialization
                (symbol-function 'window-system-initialization))
          (setq neomacs--orig-frame-initialize
                (symbol-function 'frame-initialize))
          (setq neomacs--orig-normal-top-level
                (symbol-function 'normal-top-level))
          (setq neomacs--orig-command-line
                (symbol-function 'command-line))
          (fset 'handle-args-function
                (lambda (args)
                  (setq neomacs--probe-handle-args-called t)
                  (funcall neomacs--orig-handle-args-function args)))
          (fset 'window-system-initialization
                (lambda (&optional display)
                  (setq neomacs--probe-window-system-init-called t)
                  (funcall neomacs--orig-window-system-initialization display)))
          (fset 'frame-initialize
                (lambda ()
                  (setq neomacs--probe-frame-initialize-called t)
                  (funcall neomacs--orig-frame-initialize)))
          (fset 'normal-top-level
                (lambda ()
                  (setq neomacs--probe-normal-top-level-called t)
                  (funcall neomacs--orig-normal-top-level)))
          (fset 'command-line
                (lambda (&rest args)
                  (setq neomacs--probe-command-line-called t)
                  (apply neomacs--orig-command-line args))))
        "#,
    )
    .expect("startup hook probe should install");

    run_gnu_startup(&mut eval);

    let startup_probe = eval
        .eval_str(
            r#"
         (list
         (current-message)
         noninteractive
         window-system
         initial-window-system
         (featurep 'neo-win)
         (featurep 'term/neo-win)
         (featurep 'x-win)
         (daemonp)
         command-line-processed
         neomacs--probe-top-level-before
         neomacs--probe-normal-top-level-called
         neomacs--probe-command-line-called
         neomacs--probe-handle-args-called
         neomacs--probe-window-system-init-called
         neomacs--probe-frame-initialize-called
         neomacs-initialized
         (get 'neo 'window-system-initialized)
         frame-initial-frame
         (and (boundp 'neomacs--startup-last-phase)
              neomacs--startup-last-phase)
         (and (boundp 'neomacs--startup-last-call)
              neomacs--startup-last-call)
         terminal-frame
         (mapcar
          (lambda (frame)
            (list frame
                  (frame-parameter frame 'window-system)
                  (frame-parameter frame 'display-type)
                  (frame-parameter frame 'background-mode)
                  (frame-visible-p frame)
                  (eq frame terminal-frame)
                  (eq frame frame-initial-frame)
                  (eq frame (selected-frame))
                  (eq frame (window-frame (minibuffer-window frame)))))
          (frame-list)))
        "#,
        )
        .expect("startup probe should evaluate");
    let shutdown_request = eval.shutdown_request();
    let frame_ids: Vec<_> = eval.frame_manager().frame_list().into_iter().collect();
    let selected_frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after startup")
        .id;
    assert_eq!(
        frame_ids,
        vec![frame_id],
        "startup probe={} shutdown_request={shutdown_request:?}",
        print_value_with_eval(&eval, &startup_probe),
    );
    assert_eq!(
        selected_frame_id,
        frame_id,
        "startup probe={} shutdown_request={shutdown_request:?}",
        print_value_with_eval(&eval, &startup_probe),
    );
}

#[test]
fn x11_neo_window_system_initialization_reports_x_and_marks_both_names_initialized() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    install_synthetic_startup_display(&mut eval, gui_display_identity());
    load_neomacs_gui_term_layer(&mut eval);

    let result = eval
        .eval_str(
            r#"(progn
         (setq neomacs-initialized nil
               initial-window-system 'neo)
         (let ((window-system 'neo)
               (neomacs--native-window-system 'x))
           (window-system-initialization)
           (list initial-window-system
                 (get 'neo 'window-system-initialized)
                 (get 'x 'window-system-initialized)
                 window-system)))"#,
        )
        .expect("X11 window-system initialization probe should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(x t t neo)",
        "X11 startup must expose x to clients and keep plain (make-frame) on \
         an already-initialized neo window-system-initialization method"
    );
}

#[test]
fn bootstrap_gui_state_allows_gnu_frame_initialize_to_delete_terminal_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);

    eval.eval_str("(frame-initialize)")
        .expect("frame-initialize should succeed on bootstrap gui state");

    let frame_ids: Vec<_> = eval.frame_manager().frame_list().into_iter().collect();
    assert_eq!(frame_ids, vec![frame_id]);
    assert_eq!(
        eval.default_value_only_by_name("terminal-frame"),
        Some(Value::NIL)
    );
}

#[test]
fn gnu_startup_keeps_scratch_text_accessible_under_q_startup() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"(with-current-buffer (current-buffer)
                 (list (buffer-name)
                       major-mode
                       (> (point-max) 1)
                       (> (buffer-size) 0)
                       (> (length
                           (buffer-substring-no-properties
                            (point-min)
                            (min (point-max) (+ (point-min) 16))))
                          0)))"#,
        )
        .expect("scratch accessibility probe should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(\"*scratch*\" lisp-interaction-mode t t t)"
    );
}

#[test]
fn gnu_startup_preserves_default_fontset_alias() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str("(query-fontset \"fontset-default\")")
        .expect("fontset query should evaluate");
    assert_eq!(
        result,
        Value::string("-*-*-*-*-*-*-*-*-*-*-*-*-fontset-default")
    );
}

#[test]
fn gnu_startup_posts_echo_area_message() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_frame(&mut eval);
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"(list (current-message)
                   (substring-no-properties (startup-echo-area-message)))"#,
        )
        .expect("startup echo probe should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(#(\"For information about GNU Emacs and the GNU system, type C-h C-a.\" 57 64 (font-lock-face help-key-binding face help-key-binding)) \"For information about GNU Emacs and the GNU system, type C-h C-a.\")"
    );
}

#[test]
fn gnu_startup_keeps_single_row_minibuffer() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str("(window-total-height (minibuffer-window))")
        .expect("minibuffer height probe should evaluate");
    assert_eq!(result, Value::fixnum(1));
}

#[test]
fn gui_created_frame_seeds_bar_defaults_before_redisplay() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"]).unwrap();
    bootstrap_runtime_gui_startup(&mut eval);
    run_gnu_startup(&mut eval);
    for (modes, defaults, explicit, expected) in [
        ("t", "nil", "nil", "(1 1)"),
        ("nil", "nil", "nil", "(0 0)"),
        (
            "t",
            "'((menu-bar-lines . 0) (tool-bar-lines . 2))",
            "nil",
            "(0 2)",
        ),
        (
            "t",
            "'((menu-bar-lines . 0) (tool-bar-lines . 2))",
            "'((menu-bar-lines . 1) (tool-bar-lines . 0))",
            "(1 0)",
        ),
    ] {
        let result = eval
            .eval_str(&format!(
                "(let ((menu-bar-mode {modes}) (tool-bar-mode {modes})
            (default-frame-alist {defaults}))
            (let ((frame (x-create-frame {explicit})))
              (list (frame-parameter frame 'menu-bar-lines)
                    (frame-parameter frame 'tool-bar-lines))))"
            ))
            .unwrap();
        assert_eq!(print_value_with_eval(&eval, &result), expected);
    }
}

#[test]
fn gui_redisplay_preserves_explicit_frame_bar_parameters() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);
    run_gnu_startup(&mut eval);
    eval.eval_str("(set-frame-parameter nil 'menu-bar-lines 0)")
        .expect("hide this frame's menu without changing the global mode");
    for _ in 0..3 {
        sync_selected_gui_chrome_state(&mut eval);
        let result = eval
            .eval_str("(list (frame-parameter nil 'menu-bar-lines) menu-bar-mode)")
            .unwrap();
        assert_eq!(print_value_with_eval(&eval, &result), "(0 t)");
        assert_eq!(
            eval.frame_manager().get(frame_id).unwrap().menu_bar_height,
            0
        );
    }
}

#[test]
fn gui_redisplay_keeps_local_bar_requests_independent_of_global_modes() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"]).unwrap();
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);
    run_gnu_startup(&mut eval);
    eval.eval_str(
        "(progn (menu-bar-mode -1) (tool-bar-mode -1)
                         (set-frame-parameter nil 'menu-bar-lines 1)
                         (set-frame-parameter nil 'tool-bar-lines 2))",
    )
    .unwrap();
    sync_selected_gui_chrome_state(&mut eval);
    let result = eval
        .eval_str(
            "(list (frame-parameter nil 'menu-bar-lines)
        (frame-parameter nil 'tool-bar-lines) menu-bar-mode tool-bar-mode)",
        )
        .unwrap();
    assert_eq!(print_value_with_eval(&eval, &result), "(1 2 nil nil)");
    let frame = eval.frame_manager().get(frame_id).unwrap();
    let expected_menu_bar_height = if frame.uses_global_macos_menu_bar() {
        0
    } else {
        frame.char_height.round() as u32
    };
    assert_eq!(frame.menu_bar_height, expected_menu_bar_height);
    // GNU macos-ns keeps the tool bar in the external NSToolbar and reserves
    // no in-window rows for it (nsfns.m:723-771).
    let expected_tool_bar_height = if frame.uses_native_macos_tool_bar() {
        0
    } else {
        2 * default_gui_tool_bar_line_height(frame.font_pixel_size)
    };
    assert_eq!(frame.tool_bar_height, expected_tool_bar_height);
}

#[test]
fn gui_compact_bar_round_trip_preserves_frame_bar_requests() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"]).unwrap();
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);
    run_gnu_startup(&mut eval);
    eval.eval_str("(modify-frame-parameters nil '((menu-bar-lines . 0) (tool-bar-lines . 2)))")
        .unwrap();
    for compact in [true, false, true, false] {
        eval.set_variable(
            "compact-bar-mode",
            if compact { Value::T } else { Value::NIL },
        );
        sync_selected_gui_chrome_state(&mut eval);
        let result = eval
            .eval_str(
                "(list (frame-parameter nil 'menu-bar-lines)
            (frame-parameter nil 'tool-bar-lines))",
            )
            .unwrap();
        assert_eq!(print_value_with_eval(&eval, &result), "(0 2)");
        let frame = eval.frame_manager().get(frame_id).unwrap();
        let line_height = default_gui_tool_bar_line_height(frame.font_pixel_size);
        assert_eq!(frame.menu_bar_height, 0);
        let in_window_tool_bar = !compact && !frame.uses_native_macos_tool_bar();
        assert_eq!(
            frame.tool_bar_height,
            if in_window_tool_bar {
                2 * line_height
            } else {
                0
            }
        );
        assert_eq!(
            frame.compact_bar_height,
            if compact { line_height } else { 0 }
        );
    }
}

#[test]
fn unselected_compact_frame_keeps_geometry_when_parameters_change() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"]).unwrap();
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);
    run_gnu_startup(&mut eval);
    eval.eval_str("(setq compact-test-frame (selected-frame))")
        .unwrap();
    eval.set_variable("compact-bar-mode", Value::T);
    sync_selected_gui_chrome_state(&mut eval);
    let top = eval
        .frame_manager()
        .get(frame_id)
        .unwrap()
        .root_window()
        .bounds()
        .y;
    assert!(top > 0.0);
    eval.eval_str("(select-frame (make-frame '((name . \"other\"))))")
        .unwrap();
    eval.eval_str("(set-frame-parameter compact-test-frame 'name \"renamed\")")
        .unwrap();
    let frame = eval.frame_manager().get(frame_id).unwrap();
    let expected_ibw = if cfg!(target_os = "macos") { 2 } else { 0 };
    assert_eq!(frame.internal_border_width(), expected_ibw);
    assert_eq!(frame.root_window().bounds().y, top);
    assert_eq!(frame.menu_bar_height, 0);
    assert_eq!(frame.tool_bar_height, 0);
    assert_eq!(
        frame.compact_bar_height as f32 + frame.internal_border_width() as f32,
        top
    );
}

#[test]
fn bootstrap_gui_frame_seeds_live_menu_and_tool_bar_rows() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap");

    assert_eq!(frame.frame_parameter_int("menu-bar-lines"), Some(1));
    assert_eq!(frame.frame_parameter_int("tool-bar-lines"), Some(1));
    let expected_menu_bar_height = if frame.uses_global_macos_menu_bar() {
        0
    } else {
        frame.char_height.round() as u32
    };
    assert_eq!(frame.menu_bar_height, expected_menu_bar_height);
    let expected_tool_bar_height = if frame.uses_native_macos_tool_bar() {
        0
    } else {
        default_gui_tool_bar_line_height(frame.font_pixel_size)
    };
    assert_eq!(frame.tool_bar_height, expected_tool_bar_height);
}

#[test]
fn sync_selected_gui_chrome_state_tracks_gnu_window_system_defaults() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    sync_selected_gui_chrome_state(&mut eval);

    let frame = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after chrome sync");
    assert_eq!(frame.frame_parameter_int("menu-bar-lines"), Some(1));
    assert_eq!(frame.frame_parameter_int("tool-bar-lines"), Some(1));
}

#[test]
fn sync_selected_gui_chrome_state_defers_lisp_setup_during_throw_on_input() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());
    eval.eval_str(
        r#"(progn
             (setq neo-tool-bar-setup-count 0)
             (setq-default tool-bar-map '(keymap))
             (fset 'tool-bar-setup
                   (lambda ()
                     (setq neo-tool-bar-setup-count
                           (1+ neo-tool-bar-setup-count))))
             (setq throw-on-input 'neo-while-no-input-tag))"#,
    )
    .expect("install deferred tool-bar setup probe");

    sync_selected_gui_chrome_state(&mut eval);
    assert_eq!(
        eval.default_value_only_by_name("neo-tool-bar-setup-count")
            .expect("setup count while throw-on-input is active"),
        Value::fixnum(0)
    );

    eval.set_variable("throw-on-input", Value::NIL);
    sync_selected_gui_chrome_state(&mut eval);
    assert_eq!(
        eval.default_value_only_by_name("neo-tool-bar-setup-count")
            .expect("setup count after throw-on-input"),
        Value::fixnum(1)
    );
}

#[test]
fn sync_selected_gui_chrome_state_uses_compact_bar_as_separate_gui_chrome() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());
    eval.set_variable("compact-bar-mode", Value::T);

    sync_selected_gui_chrome_state(&mut eval);

    let frame = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after compact chrome sync");
    assert_eq!(frame.frame_parameter_int("menu-bar-lines"), Some(1));
    assert_eq!(frame.frame_parameter_int("tool-bar-lines"), Some(1));
    assert_eq!(frame.frame_parameter_int("compact-bar-lines"), Some(1));
    assert_eq!(frame.menu_bar_height, 0);
    assert_eq!(frame.tool_bar_height, 0);
    assert_eq!(
        frame.compact_bar_height,
        default_gui_tool_bar_line_height(frame.font_pixel_size)
    );
}

/// R2 bounce B1: the GUI publish path's `update_tool_bar` must reuse the
/// World's retained items. Two publishes of an unchanged frame run a tool-bar
/// item's `:filter` exactly once; the second is a cache hit. Before the fix the
/// publish-path collector built a fresh empty cache on every call, so every
/// published frame re-ran item Lisp (GNU retains `f->tool_bar_items` until
/// `update_tool_bar`'s rebuild predicate crosses).
#[test]
fn gui_publish_path_reuses_retained_tool_bar_items_across_publishes() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());
    eval.set_variable("compact-bar-mode", Value::T);
    eval.set_variable("b1-filter-count", Value::fixnum(0));
    eval.eval_str(
        r#"(setq tool-bar-map
             (let ((map (make-sparse-keymap)))
               (define-key map [b1]
                 '(menu-item "B1" ignore
                    :filter (lambda (cmd)
                              (setq b1-filter-count (1+ b1-filter-count))
                              cmd)))
               map))"#,
    )
    .expect("install a counting tool-bar filter");
    let window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    // Acknowledge the window's chrome the way a redisplay pass does, so only
    // GNU's rebuild predicate (not `w->update_mode_line`) decides.
    eval.note_chrome_generated(window);
    let count = |eval: &Context| {
        eval.default_value_only_by_name("b1-filter-count")
            .expect("filter counter")
    };

    sync_selected_gui_chrome_state(&mut eval);
    let first = count(&eval);
    assert_eq!(
        first,
        Value::fixnum(1),
        "the first publish builds the tool bar"
    );

    sync_selected_gui_chrome_state(&mut eval);
    assert_eq!(
        count(&eval),
        first,
        "an unchanged second publish reuses the retained items"
    );
}

#[test]
fn gnu_startup_runtime_load_path_finds_mail_rfc6068() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str("(locate-library \"rfc6068\")")
        .expect("locate-library startup probe should evaluate");
    let path = result
        .as_runtime_string_owned()
        .expect("locate-library should return a resolved path string after startup");
    assert!(
        path.ends_with("/mail/rfc6068.elc"),
        "expected GNU mail runtime path, got {path}"
    );
}

#[test]
fn gnu_startup_where_is_internal_finds_about_emacs_on_help_prefix() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"(list
               (lookup-key help-map [1])
               (lookup-key (symbol-function 'help-command) [1])
               (lookup-key (current-global-map) [8])
               (lookup-key (current-global-map) [8 1]))"#,
        )
        .expect("startup help-prefix probe should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(about-emacs about-emacs help-command about-emacs)"
    );
}

#[test]
fn gnu_startup_requests_redisplay_for_echo_area_message() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    let redisplay_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let redisplay_calls_capture = Arc::clone(&redisplay_calls);
    eval.redisplay_fn = Some(neovm_core::emacs_core::eval::redisplay_painting(
        move |_eval: &mut Context| {
            redisplay_calls_capture.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        },
    ));

    let result = eval
        .eval_str("(display-startup-echo-area-message)")
        .expect("display-startup-echo-area-message should evaluate");
    let expected = "For information about GNU Emacs and the GNU system, type C-h C-a.";
    assert_eq!(result, Value::string(expected));

    // GNU `Fmessage` (editfns.c message3 -> message3_nolog) stores the echo
    // text and does NOT redisplay; the next natural redisplay cycle in
    // read_char draws it.  The startup helper therefore *requests* the
    // redisplay by leaving the message pending: the echo text is observable
    // now, and an immediate redisplay was not forced.
    assert_eq!(eval.current_message_text().as_deref(), Some(expected));
    assert_eq!(
        redisplay_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "message() must not call redisplay synchronously"
    );
}

#[test]
fn gnu_startup_restores_meta_and_ctl_x_bindings() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"(list
                 (key-binding (kbd "M-x"))
                 (lookup-key (current-global-map) (kbd "M-x"))
                 (key-binding (kbd "C-x 2"))
                 (lookup-key (current-global-map) (kbd "C-x 2"))
                 (key-binding (kbd "C-x 3"))
                 (lookup-key (current-global-map) (kbd "C-x 3")))"#,
        )
        .expect("startup keybinding probe should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(execute-extended-command execute-extended-command split-window-below split-window-below split-window-right split-window-right)"
    );
}

#[test]
fn gnu_startup_formats_mode_line_for_target_window_buffer() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"(let* ((w (selected-window))
                      (buf (window-buffer w))
                      (mini (minibuffer-window)))
                 (with-current-buffer (window-buffer mini)
                   (format-mode-line "%b" nil w buf)))"#,
        )
        .expect("startup mode-line probe should evaluate");
    assert_eq!(result, Value::string("*scratch*"));
}

#[test]
fn gnu_startup_split_window_right_succeeds_on_opening_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let (expected_width, expected_height) = {
        let frame = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame after startup");
        let selected = frame
            .selected_window()
            .expect("selected window after startup");
        let bounds = selected.bounds();
        (
            (bounds.width / frame.char_width) as i64,
            (bounds.height / frame.char_height) as i64,
        )
    };

    let result = eval
        .eval_str(
            r#"(list
                 (window-total-width)
                 (window-total-height)
                 (window-min-size nil t)
                 (window-min-size nil nil)
                 (window-size-fixed-p (selected-window))
                 (window-size-fixed-p (selected-window) t)
                 (condition-case err
                     (progn (split-window-right) 'ok)
                   (error (list 'error (error-message-string err)))))"#,
        )
        .expect("startup split-window probe should evaluate");
    let items = list_to_vec(&result).expect("split-window result list");
    assert_eq!(items[0], Value::fixnum(expected_width));
    assert_eq!(items[1], Value::fixnum(expected_height));
    assert_eq!(items[2], Value::fixnum(10));
    assert_eq!(items[3], Value::fixnum(4));
    assert!(items[4].is_nil());
    assert!(items[5].is_nil());
    assert_eq!(items[6], Value::symbol("ok"));
}

#[test]
fn gnu_startup_split_window_below_succeeds_on_opening_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let (expected_width, expected_height) = {
        let frame = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame after startup");
        let selected = frame
            .selected_window()
            .expect("selected window after startup");
        let bounds = selected.bounds();
        (
            (bounds.width / frame.char_width) as i64,
            (bounds.height / frame.char_height) as i64,
        )
    };

    let result = eval
        .eval_str(
            r#"(list
                 (window-total-width)
                 (window-total-height)
                 (window-min-size nil t)
                 (window-min-size nil nil)
                 (window-size-fixed-p (selected-window))
                 (window-size-fixed-p (selected-window) t)
                 (condition-case err
                     (progn (split-window-below) 'ok)
                   (error (list 'error (error-message-string err)))))"#,
        )
        .expect("startup split-window probe should evaluate");
    let items = list_to_vec(&result).expect("split-window result list");
    assert_eq!(items[0], Value::fixnum(expected_width));
    assert_eq!(items[1], Value::fixnum(expected_height));
    assert_eq!(items[2], Value::fixnum(10));
    assert_eq!(items[3], Value::fixnum(4));
    assert!(items[4].is_nil());
    assert!(items[5].is_nil());
    assert_eq!(items[6], Value::symbol("ok"));
}

#[test]
fn gnu_startup_window_pixel_queries_use_live_frame_pixels() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"(list
                 (window-pixel-width)
                 (window-pixel-height)
                 (window-body-width nil t)
                 (window-body-height nil t)
                 (window-text-width nil t)
                 (window-text-height nil t)
                 (window-fringes)
                 (window-scroll-bar-width)
                 (window-edges nil nil nil t)
                 (window-edges nil t nil t)
                 (frame-internal-border-width))"#,
        )
        .expect("startup pixel probe should evaluate");
    let items = list_to_vec(&result).expect("pixel query result list");
    let pixel_width = items[0].as_int().expect("window-pixel-width");
    let pixel_height = items[1].as_int().expect("window-pixel-height");
    let body_width = items[2].as_int().expect("window-body-width");
    let body_height = items[3].as_int().expect("window-body-height");
    let text_width = items[4].as_int().expect("window-text-width");
    let text_height = items[5].as_int().expect("window-text-height");
    let fringes = list_to_vec(&items[6]).expect("window fringes");
    let scroll_bar_width = items[7].as_int().expect("window-scroll-bar-width");
    let outer_edges = list_to_vec(&items[8]).expect("outer window edges");
    let inner_edges = list_to_vec(&items[9]).expect("inner window edges");
    let internal_border_width = items[10].as_int().expect("frame-internal-border-width");
    let left_fringe = fringes[0].as_int().expect("left fringe");
    let right_fringe = fringes[1].as_int().expect("right fringe");
    let outer_top = outer_edges[1].as_int().expect("outer top edge");

    let expected_ibw = if cfg!(target_os = "macos") { 2 } else { 0 };
    assert_eq!(internal_border_width, expected_ibw);
    assert_eq!(pixel_width, 960 - 2 * internal_border_width);
    assert!(pixel_height > 0);
    assert_eq!(
        body_width,
        pixel_width - left_fringe - right_fringe - scroll_bar_width
    );
    assert_eq!(text_width, body_width);
    assert_eq!(body_height, text_height);
    assert!(pixel_height >= body_height);
    assert_eq!(
        outer_edges,
        vec![
            Value::fixnum(internal_border_width),
            Value::fixnum(outer_top),
            Value::fixnum(internal_border_width + pixel_width),
            Value::fixnum(outer_top + pixel_height)
        ]
    );
    assert_eq!(
        inner_edges,
        vec![
            Value::fixnum(internal_border_width + left_fringe),
            Value::fixnum(outer_top),
            Value::fixnum(internal_border_width + pixel_width - right_fringe - scroll_bar_width),
            Value::fixnum(outer_top + body_height)
        ]
    );
}

#[test]
fn gnu_startup_processes_load_option_from_forwarded_args() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_frame(&mut eval);
    let repo_root = neomacs_infra::workspace_root();
    let face_test = repo_root.join("test/neomacs/neomacs-face-test.el");
    let startup = gui_startup_with_args(&[
        "-Q",
        "-l",
        face_test
            .to_str()
            .expect("face test path must be valid utf-8"),
    ]);
    configure_gnu_startup_state(&mut eval, frame_id, &startup);

    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"(list
                 (fboundp 'neomacs-face-test-write-matrix-report)
                 (buffer-live-p (get-buffer "*Neomacs Face Test*"))
                 (buffer-name (window-buffer (selected-window))))"#,
        )
        .expect("startup load-option probe should evaluate");
    let items = list_to_vec(&result).expect("load-option result list");
    assert_eq!(items[0], Value::T);
    assert_eq!(items[1], Value::T);
    assert_eq!(
        print_value_with_eval(&eval, &items[2]),
        "\"*Neomacs Face Test*\""
    );
}

#[test]
fn recursive_edit_processes_load_option_from_forwarded_args_before_first_input() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_frame(&mut eval);
    let repo_root = neomacs_infra::workspace_root();
    let face_test = repo_root.join("test/neomacs/neomacs-face-test.el");
    let startup = gui_startup_with_args(&[
        "-Q",
        "-l",
        face_test
            .to_str()
            .expect("face test path must be valid utf-8"),
    ]);
    configure_gnu_startup_state(&mut eval, frame_id, &startup);

    let tx = neovm_core::host_input::HostInputPublisher::install(&mut eval);
    tx.send(neovm_core::keyboard::InputEvent::WindowClose {
        emacs_frame_id: u64::MAX,
    })
    .expect("queue close request");
    drop(tx);
    eval.init_input_system();

    let result = neovm_core::emacs_core::keyboard::recursive_edit(&mut eval);
    result.expect("close request should let the outer recursive edit exit cleanly");

    let result = eval
        .eval_str(
            r#"(list
                 (fboundp 'neomacs-face-test-write-matrix-report)
                 (buffer-live-p (get-buffer "*Neomacs Face Test*"))
                 (buffer-name (window-buffer (selected-window))))"#,
        )
        .expect("recursive-edit load-option probe should evaluate");
    let items = list_to_vec(&result).expect("recursive-edit result list");
    assert_eq!(items[0], Value::T);
    assert_eq!(items[1], Value::T);
    assert_eq!(
        print_value_with_eval(&eval, &items[2]),
        "\"*Neomacs Face Test*\""
    );
}

#[test]
fn bootstrap_batch_eval_exits_outer_command_loop_like_gnu() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(
        &mut eval,
        80,
        24,
        bootstrap_tty_display_config(Interactivity::Batch),
    );
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    let startup = tty_batch_startup_with_args(&["-Q", "--eval", "(setq neomacs--batch-probe 42)"]);
    configure_gnu_startup_state(&mut eval, frame_id, &startup);

    let _tx = neovm_core::host_input::HostInputPublisher::install(&mut eval);
    eval.init_input_system();

    let result = neovm_core::emacs_core::keyboard::recursive_edit(&mut eval);
    result.expect("batch recursive edit should exit cleanly");

    assert_eq!(
        eval.shutdown_request(),
        Some(neovm_core::emacs_core::eval::ShutdownRequest {
            exit_code: 0,
            restart: false,
        })
    );
    assert_eq!(
        eval.default_value_only_by_name("neomacs--batch-probe"),
        Some(Value::fixnum(42))
    );
    assert_eq!(
        eval.default_value_only_by_name("command-line-processed"),
        Some(Value::T)
    );
}

#[test]
fn bootstrap_batch_kill_emacs_is_silent_shutdown() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(
        &mut eval,
        80,
        24,
        bootstrap_tty_display_config(Interactivity::Batch),
    );
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    let startup = tty_batch_startup_with_args(&["-Q", "--eval", "(kill-emacs)"]);
    configure_gnu_startup_state(&mut eval, frame_id, &startup);

    let _tx = neovm_core::host_input::HostInputPublisher::install(&mut eval);
    eval.init_input_system();

    let result = neovm_core::emacs_core::keyboard::recursive_edit(&mut eval);
    result.expect("batch kill-emacs should exit cleanly");

    assert_eq!(
        eval.shutdown_request(),
        Some(neovm_core::emacs_core::eval::ShutdownRequest {
            exit_code: 0,
            restart: false,
        })
    );
    assert_ne!(eval.current_message_text().as_deref(), Some("kill-emacs"));
}

#[test]
fn bootstrap_batch_startup_error_exits_nonzero_like_gnu() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(
        &mut eval,
        80,
        24,
        bootstrap_tty_display_config(Interactivity::Batch),
    );
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    let startup = tty_batch_startup_with_args(&["-Q", "--eval", "(error \"boom\")"]);
    configure_gnu_startup_state(&mut eval, frame_id, &startup);

    let _tx = neovm_core::host_input::HostInputPublisher::install(&mut eval);
    eval.init_input_system();

    let result = neovm_core::emacs_core::keyboard::recursive_edit(&mut eval);
    result.expect("batch startup error should leave through kill-emacs");

    assert_eq!(
        eval.shutdown_request(),
        Some(neovm_core::emacs_core::eval::ShutdownRequest {
            exit_code: -1,
            restart: false,
        })
    );
    assert_eq!(
        eval.current_message_text(),
        None,
        "GNU noninteractive command errors write to stderr, not the echo area"
    );
    let messages = eval
        .buffer_manager()
        .find_buffer_by_name("*Messages*")
        .and_then(|id| eval.buffer_manager().get(id))
        .map(|buffer| buffer.buffer_string())
        .unwrap_or_default();
    assert!(
        !messages.lines().any(|line| line == "boom"),
        "GNU keyboard.c:command-error-default-function prints to external-debugging-output, not *Messages*; messages={messages:?}"
    );
}

#[test]
fn gui_bootstrap_accepts_iso_8859_15_coding_primitives() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let probes = [
        ("known", "(coding-system-p 'iso-8859-15)", Some(Value::T)),
        (
            "type",
            "(coding-system-type 'iso-8859-15)",
            Some(Value::symbol("charset")),
        ),
        (
            "eol",
            "(coding-system-change-eol-conversion 'iso-8859-15 0)",
            Some(Value::symbol("iso-latin-9-unix")),
        ),
        (
            "terminal-set",
            "(progn (set-terminal-coding-system 'iso-8859-15 nil t) 'ok)",
            Some(Value::symbol("ok")),
        ),
        (
            "keyboard-set",
            "(progn (set-keyboard-coding-system 'iso-8859-15 nil) 'ok)",
            Some(Value::symbol("ok")),
        ),
        (
            "keyboard-var",
            "keyboard-coding-system",
            Some(Value::symbol("iso-latin-9-unix")),
        ),
        (
            "terminal-var",
            "(terminal-coding-system)",
            Some(Value::symbol("iso-8859-15")),
        ),
    ];

    for (label, source, expected) in probes {
        let result = eval.eval_str(source);
        let value = result.unwrap_or_else(|_| panic!("coding probe {label} should evaluate"));
        if let Some(expected_value) = expected {
            let actual_name = value
                .as_bare_symbol_name()
                .map(|name| name.to_string())
                .unwrap_or_else(|| format!("{value:?}"));
            let expected_name = expected_value
                .as_bare_symbol_name()
                .map(|name| name.to_string())
                .unwrap_or_else(|| format!("{expected_value:?}"));
            assert_eq!(
                value, expected_value,
                "coding probe {label} should match GNU bootstrap semantics (actual={actual_name}, expected={expected_name})"
            );
        }
    }
}

#[test]
fn gnu_startup_next_line_moves_point_on_live_gui_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("runtime bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);

    run_gnu_startup(&mut eval);

    // Interactive next-line asks default-font-height to realize face-font.
    // A logical GUI frame alone cannot provide that backend font lookup.
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    eval.set_display_host(Box::new(PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Adopted(frame_id),
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(960, 640),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    }));

    let result = eval
        .eval_str(
            r#"(progn
             (switch-to-buffer "*scratch*")
             (erase-buffer)
             (insert "abc\ndef\nghi")
             (goto-char 1)
             (command-execute 'next-line)
             (point))"#,
        )
        .expect("startup next-line should evaluate");
    assert_eq!(result, Value::fixnum(5));
}

#[test]
fn frame_set_background_mode_uses_live_gui_window_system_after_startup_clears_initial_flag() {
    let mut eval = create_bootstrap_evaluator_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());
    eval.set_variable("initial-window-system", Value::NIL);

    let result = eval
        .eval_str(
            r#"(condition-case err
                  (progn
                    (frame-set-background-mode (selected-frame))
                    'ok)
                (error (list 'error (error-message-string err))))"#,
        )
        .expect("frame-set-background-mode probe should evaluate");
    assert_eq!(result, Value::symbol("ok"));
}

#[test]
fn modify_frame_parameters_updates_live_default_face_colors_for_gui_frames() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let result = eval
        .eval_str(
            r##"(progn
             (modify-frame-parameters
              (selected-frame)
              '((foreground-color . "white")
                (background-color . "#000000")))
             (list
              (frame-parameter nil 'background-mode)
              (frame-parameter nil 'foreground-color)
              (frame-parameter nil 'background-color)
              (face-foreground 'default nil t)
              (face-background 'default nil t)))"##,
        )
        .expect("modify-frame-parameters face probe should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(dark \"white\" \"#000000\" \"white\" \"#000000\")"
    );
}

#[test]
fn modify_frame_parameters_background_color_only_completes_for_gui_frames() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let result = eval
        .eval_str(
            r##"(progn
             (modify-frame-parameters
              (selected-frame)
              '((background-color . "#000000")))
             (list
              'after-modify
              (frame-parameter nil 'background-mode)
              (frame-parameter nil 'background-color)))"##,
        )
        .expect("background-only modify-frame-parameters should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(after-modify dark \"#000000\")"
    );
}

#[test]
fn frame_set_background_mode_keep_face_specs_completes_after_dark_background_change() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("live frame");
        frame.set_parameter(Value::symbol("background-color"), Value::string("#000000"));
    }

    let result = eval
        .eval_str(
            r#"(progn
             (frame-set-background-mode (selected-frame) t)
             (list
              'after-frame-set-background-mode
              (frame-parameter nil 'background-mode)
              (frame-parameter nil 'display-type)))"#,
        )
        .expect("frame-set-background-mode keep-face-specs should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(after-frame-set-background-mode dark color)"
    );
}

fn seed_selected_frame_background_color(eval: &mut Context, color: &str) {
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .id;
    let frame = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .expect("live frame");
    frame.set_parameter(Value::symbol("background-color"), Value::string(color));
}

#[test]
fn dark_gui_background_color_values_match_gnu_shape() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);
    seed_selected_frame_background_color(&mut eval, "#000000");

    let result = eval
        .eval_str(r##"(color-values "#000000" (selected-frame))"##)
        .expect("color-values probe should evaluate");
    assert_eq!(print_value_with_eval(&eval, &result), "(0 0 0)");
}

#[test]
fn dark_gui_background_color_dark_predicate_completes() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);
    seed_selected_frame_background_color(&mut eval, "#000000");

    let result = eval
        .eval_str(
            r##"(color-dark-p
             (mapcar (lambda (c) (/ c 65535.0))
                     (color-values "#000000" (selected-frame))))"##,
        )
        .expect("color-dark-p probe should evaluate");
    assert_eq!(result, Value::T);
}

#[test]
fn dark_gui_frame_current_background_mode_completes() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);
    seed_selected_frame_background_color(&mut eval, "#000000");

    let result = eval
        .eval_str(r#"(frame--current-background-mode (selected-frame))"#)
        .expect("current background mode probe should evaluate");
    let debug_result = eval
        .eval_str(
            r##"(list
            (frame-parameter nil 'background-color)
            (frame-parameter nil 'background-mode)
            frame-background-mode
            (terminal-parameter nil 'background-mode)
            (window-system (selected-frame))
            (tty-type (selected-frame))
            (color-values "#000000" (selected-frame))
            (frame--current-background-mode (selected-frame)))"##,
        )
        .expect("current background mode debug probe should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &debug_result),
        "(\"#000000\" light nil nil x nil (0 0 0) dark)"
    );
    assert_eq!(result, Value::symbol("dark"));
}

#[test]
fn modify_frame_parameters_prefers_first_duplicate_frame_parameter_like_gnu() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let result = eval
        .eval_str(
            r##"(progn
             (modify-frame-parameters
              (selected-frame)
              '((background-color . "#000000")
                (background-color . "white")))
             (list
              (frame-parameter nil 'background-color)
              (face-background 'default nil t)
              (frame-parameter nil 'background-mode)))"##,
        )
        .expect("duplicate frame parameter probe should evaluate");
    assert_eq!(
        print_value_with_eval(&eval, &result),
        "(\"#000000\" \"#000000\" dark)"
    );
}

#[test]
fn gnu_startup_seeds_light_gui_chrome_faces_from_faces_el() {
    let mut eval = create_bootstrap_evaluator_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _frame_id = bootstrap_runtime_gui_startup(&mut eval);
    run_gnu_startup(&mut eval);

    let result = eval
        .eval_str(
            r#"(list
             (window-system)
             (frame-parameter nil 'window-system)
             (display-graphic-p)
             (display-graphic-p (selected-frame))
             (xw-display-color-p (selected-frame))
             (frame-parameter nil 'display-type)
             (frame-parameter nil 'background-mode)
             (display-color-p)
             (display-color-cells)
             (face-default-spec 'mode-line)
             (face-spec-choose (face-default-spec 'mode-line) (selected-frame) 'no-match)
             (face-default-spec 'header-line)
             (face-spec-choose (face-default-spec 'header-line) (selected-frame) 'no-match)
             (condition-case err
                 (progn
                   (face-set-after-frame-default
                    (selected-frame)
                    (frame-parameters (selected-frame)))
                   (list
                    (face-background 'mode-line nil t)
                    (face-background 'mode-line-inactive nil t)
                    (face-background 'header-line nil t)
                    (face-background 'tab-bar nil t)
                    (face-background 'tab-line nil t)))
               (error (list 'error (error-message-string err))))
             (list
              (face-background 'mode-line nil t)
              (face-background 'mode-line-inactive nil t)
              (face-background 'header-line nil t)
              (face-background 'tab-bar nil t)
              (face-background 'tab-line nil t))
             (progn
               (set-face-attribute 'mode-line (selected-frame)
                                   :background "grey75"
                                   :foreground "black")
               (list
                (face-background 'mode-line nil t)
                (face-foreground 'mode-line nil t)))
             (face-background 'mode-line nil t)
             (face-foreground 'mode-line nil t)
             (face-background 'mode-line-inactive nil t)
             (face-background 'header-line nil t)
             (face-background 'tab-bar nil t)
             (face-background 'tab-line nil t))"#,
        )
        .expect("chrome face probe should evaluate");
    let values = list_to_vec(&result).expect("chrome face probe should return a list");
    assert_eq!(values.len(), 22);
    let rendered: Vec<String> = values
        .iter()
        .map(|value| print_value_with_eval(&eval, value))
        .collect();
    assert_eq!(
        rendered[0], "x",
        "chrome probe should still report the X11 GUI backend: {rendered:?}"
    );
    assert_eq!(
        rendered[1], "x",
        "frame backend should present X11 as x during startup: {rendered:?}"
    );
    assert_eq!(
        rendered[2], "t",
        "display-graphic-p should stay true during startup: {rendered:?}"
    );
    assert_eq!(
        rendered[3], "t",
        "display-graphic-p should stay true for the selected frame: {rendered:?}"
    );
    assert_eq!(
        rendered[4], "t",
        "xw-display-color-p should stay true for the selected frame: {rendered:?}"
    );
    assert_eq!(
        rendered[5], "color",
        "display-type should stay color during startup: {rendered:?}"
    );
    assert_eq!(
        rendered[6], "light",
        "background-mode should stay light during startup: {rendered:?}"
    );
    assert_eq!(
        rendered[7], "t",
        "display-color-p should stay true during startup: {rendered:?}"
    );
    assert_eq!(
        rendered[8], "16777216",
        "display-color-cells should stay high-color during startup: {rendered:?}"
    );
    assert_eq!(
        rendered[9],
        "((((class color grayscale) (min-colors 88) (background light)) :box (:line-width -1 :style released-button) :background \"grey75\" :foreground \"black\") (((class color grayscale) (min-colors 88) (background dark)) :box (:line-width -1 :style released-button) :background \"grey20\" :foreground \"white\") (t :inverse-video t))",
        "mode-line defface spec should be present: {rendered:?}"
    );
    assert_eq!(
        rendered[10],
        "(:box (:line-width -1 :style released-button) :background \"grey75\" :foreground \"black\")",
        "mode-line defface should match the live neo frame: {rendered:?}"
    );
    assert_eq!(
        rendered[11],
        "((default :inherit mode-line) (((type tty)) :inverse-video nil :underline t) (((class color grayscale) (background light)) :background \"grey90\" :foreground \"grey20\" :box nil) (((class color grayscale) (background dark)) :background \"grey20\" :foreground \"grey90\" :box nil) (((class mono) (background light)) :background \"white\" :foreground \"black\" :inverse-video nil :box nil :underline t) (((class mono) (background dark)) :background \"black\" :foreground \"white\" :inverse-video nil :box nil :underline t))",
        "header-line defface spec should be present: {rendered:?}"
    );
    assert_eq!(
        rendered[12], "(:inherit mode-line :background \"grey90\" :foreground \"grey20\" :box nil)",
        "header-line defface should match the live neo frame: {rendered:?}"
    );
    assert_eq!(
        rendered[13], "(\"grey75\" \"grey90\" \"grey90\" \"grey85\" \"grey85\")",
        "face-set-after-frame-default probe = {rendered:?}"
    );
    assert_eq!(
        rendered[14], "(\"grey75\" \"grey90\" \"grey90\" \"grey85\" \"grey85\")",
        "chrome probe = {rendered:?}"
    );
    assert_eq!(
        rendered[15], "(\"grey75\" \"black\")",
        "manual set-face-attribute should still work on the live GUI frame: {rendered:?}"
    );
    assert_eq!(rendered[16], "\"grey75\"", "chrome probe = {rendered:?}");
    assert_eq!(rendered[17], "\"black\"", "chrome probe = {rendered:?}");
    assert_eq!(rendered[18], "\"grey90\"", "chrome probe = {rendered:?}");
    assert_eq!(rendered[19], "\"grey90\"", "chrome probe = {rendered:?}");
    assert_eq!(rendered[20], "\"grey85\"", "chrome probe = {rendered:?}");
    assert_eq!(rendered[21], "\"grey85\"", "chrome probe = {rendered:?}");
}

#[test]
fn gnu_startup_clears_terminal_frame_without_deselecting_opening_gui_frame() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let frame_id = bootstrap_runtime_gui_startup(&mut eval);

    let tx = neovm_core::host_input::HostInputPublisher::install(&mut eval);
    tx.send(neovm_core::keyboard::InputEvent::WindowClose {
        emacs_frame_id: u64::MAX,
    })
    .expect("queue close request");
    drop(tx);
    eval.init_input_system();
    let result = neovm_core::emacs_core::keyboard::recursive_edit(&mut eval);
    result.expect("close request should let recursive edit exit cleanly");

    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(frame_id),
        "GUI startup should keep the opening frame selected through the first recursive edit"
    );
    assert_eq!(
        eval.default_value_only_by_name("terminal-frame"),
        Some(Value::NIL),
        "GUI startup should clear terminal-frame after the first recursive edit enters the command loop"
    );
}

#[test]
fn gnu_startup_set_face_attribute_returns_on_live_gui_frame() {
    assert_eq!(
        eval_after_gnu_gui_startup(
            r#"(condition-case err
                  (progn
                    (set-face-attribute 'mode-line (selected-frame)
                                        :background "grey75"
                                        :foreground "black")
                    (list
                     (face-background 'mode-line nil t)
                     (face-foreground 'mode-line nil t)))
                (error (list 'error (error-message-string err))))"#,
        ),
        "(\"grey75\" \"black\")"
    );
}

#[test]
fn gnu_startup_face_set_after_frame_default_materializes_mode_line() {
    assert_eq!(
        eval_after_gnu_gui_startup(
            r#"(condition-case err
                  (progn
                    (face-set-after-frame-default
                     (selected-frame)
                     (frame-parameters (selected-frame)))
                    (list
                     (face-background 'mode-line nil t)
                     (face-foreground 'mode-line nil t)))
                (error (list 'error (error-message-string err))))"#,
        ),
        "(\"grey75\" \"black\")"
    );
}

#[test]
fn gnu_startup_face_recalc_loop_materializes_gui_chrome_faces_progressively() {
    assert_eq!(
        eval_after_gnu_gui_startup(
            r#"(let ((last :unset)
                     changes
                     errors)
                 (dolist (face (nreverse (face-list)))
                   (condition-case err
                       (progn
                         (face-spec-recalc face (selected-frame))
                         (internal-merge-in-global-face face (selected-frame)))
                     (error
                      (push (list face (error-message-string err)) errors)))
                   (let ((current (list (face-background 'mode-line nil t)
                                        (face-foreground 'mode-line nil t)
                                        (face-background 'mode-line-inactive nil t)
                                        (face-background 'header-line nil t)
                                        (face-background 'tab-bar nil t)
                                        (face-background 'tab-line nil t))))
                     (unless (equal current last)
                       (push (list face current) changes)
                       (setq last current))))
                 (list (nreverse changes) (nreverse errors)))"#,
        ),
        "(((default (\"grey75\" \"black\" \"grey90\" \"grey90\" \"grey85\" \"grey85\"))) nil)"
    );
}

#[test]
fn gnu_startup_face_spec_recalc_materializes_mode_line() {
    assert_eq!(
        eval_after_gnu_gui_startup(
            r#"(condition-case err
                  (progn
                    (face-spec-recalc 'mode-line (selected-frame))
                    (list
                     (face-background 'mode-line nil t)
                     (face-foreground 'mode-line nil t)))
                (error (list 'error (error-message-string err))))"#
        ),
        "(\"grey75\" \"black\")"
    );
}

#[test]
fn gnu_startup_internal_merge_in_global_face_preserves_mode_line_after_recalc() {
    assert_eq!(
        eval_after_gnu_gui_startup(
            r#"(condition-case err
                  (progn
                    (face-spec-recalc 'mode-line (selected-frame))
                    (internal-merge-in-global-face 'mode-line (selected-frame))
                    (list
                     (face-background 'mode-line nil t)
                     (face-foreground 'mode-line nil t)))
                (error (list 'error (error-message-string err))))"#
        ),
        "(\"grey75\" \"black\")"
    );
}

#[test]
fn gnu_startup_face_background_getter_returns_on_live_gui_frame() {
    assert_eq!(
        eval_after_gnu_gui_startup(
            r#"(condition-case err
                  (face-background 'mode-line nil t)
                (error (list 'error (error-message-string err))))"#
        ),
        "\"grey75\""
    );
}

#[test]
fn gnu_startup_internal_set_lisp_face_attribute_returns_on_live_gui_frame() {
    assert_eq!(
        eval_after_gnu_gui_startup(
            r#"(condition-case err
                  (progn
                    (internal-set-lisp-face-attribute
                     'mode-line :background "grey75" (selected-frame))
                    (face-background 'mode-line nil t))
                (error (list 'error (error-message-string err))))"#
        ),
        "\"grey75\""
    );
}

#[test]
fn gnu_startup_internal_set_lisp_face_attribute_without_getter_returns_on_live_gui_frame() {
    assert_eq!(
        eval_after_gnu_gui_startup(
            r#"(condition-case err
                  (progn
                    (internal-set-lisp-face-attribute
                     'mode-line :background "grey75" (selected-frame))
                    'ok)
                (error (list 'error (error-message-string err))))"#
        ),
        "ok"
    );
}

/// End-to-end frame snapshot: bootstrap a GUI evaluator, install the
/// production hook, and drive it through the real subr. The JSON must be
/// the serde form of FrameDisplayState ({"frames":[...]}) and the text form
/// must carry the frame header and the scratch buffer name.
#[test]
fn frame_snapshot_subr_end_to_end_json_and_text() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());
    super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
    super::super::frame_layout::install_frame_snapshot_fn(&mut eval);

    let json_value = eval
        .eval_str("(neomacs--frame-snapshot t 'json)")
        .expect("all-frames JSON snapshot");
    let json = json_value.as_str_owned().expect("string result");
    let doc: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
    let frames = doc["frames"].as_array().expect("frames array");
    assert!(
        !frames.is_empty(),
        "at least the selected frame: {json:.200}"
    );
    let window_infos = frames[0]["window_infos"]
        .as_array()
        .expect("window_infos serialized");
    assert!(
        window_infos
            .iter()
            .any(|info| info["buffer_name"].as_str().is_some_and(|n| !n.is_empty())),
        "window_infos carry buffer names: {window_infos:?}"
    );

    let geometry_value = eval
        .eval_str("(neomacs--frame-snapshot t 'json-geometry)")
        .expect("all-frames geometry snapshot");
    let geometry_json = geometry_value.as_str_owned().expect("string result");
    let geometry: serde_json::Value = serde_json::from_str(&geometry_json).unwrap();
    let geometry_frames = geometry["frames"].as_array().unwrap();
    assert_eq!(geometry_frames.len(), frames.len());
    for (geometry_frame, full_frame) in geometry_frames.iter().zip(frames) {
        assert_eq!(geometry_frame["window_infos"], full_frame["window_infos"]);
        assert_eq!(
            geometry_frame["frame_pixel_width"],
            full_frame["frame_pixel_width"]
        );
        assert_eq!(
            geometry_frame["frame_pixel_height"],
            full_frame["frame_pixel_height"]
        );
        assert!(geometry_frame.get("fonts").is_none());
        assert!(geometry_frame.get("scroll_coverage").is_none());
        assert!(geometry_frame.get("window_matrices").is_none());
    }

    let text_value = eval
        .eval_str("(neomacs--frame-snapshot)")
        .expect("selected-frame text snapshot");
    let text = text_value.as_str_owned().expect("string result");
    assert!(text.starts_with("=== frame "), "frame header:\n{text}");
    assert!(
        text.contains("*scratch*"),
        "scratch window visible:\n{text}"
    );

    let faces_value = eval
        .eval_str("(neomacs--frame-snapshot nil 'text-faces)")
        .expect("face-annotated snapshot");
    let faces_text = faces_value.as_str_owned().expect("string result");
    assert!(
        faces_text.contains(": run ") && faces_text.contains("fg=#"),
        "face runs with colors:\n{faces_text:.400}"
    );
}

#[test]
fn primary_display_host_reports_quality_policy_frame_shader_suppression() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 900),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::new(
            FrameShaderAvailability::SuppressedByQualityPolicy,
        )),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    let error = neovm_core::emacs_core::DisplayHost::set_frame_shader(
        &host,
        Some((
            "fn mainImage(fragCoord: vec2<f32>) -> vec4<f32> { return vec4<f32>(1.0); }".to_owned(),
            ShaderSurfaceLanguage::Wgsl,
            Vec::new(),
        )),
    )
    .expect_err("suppressed frame shader must be observable to Lisp");

    assert!(error.contains("render-quality policy"), "{error}");
    assert!(cmd_rx.try_recv().is_err(), "suppressed shader was queued");

    host.render_capabilities = Arc::new(SharedRenderCapabilities::new(
        FrameShaderAvailability::Available,
    ));
    neovm_core::emacs_core::DisplayHost::set_frame_shader(
        &host,
        Some((
            "fn mainImage(fragCoord: vec2<f32>) -> vec4<f32> { return vec4<f32>(u_gain()); }"
                .to_owned(),
            ShaderSurfaceLanguage::Wgsl,
            vec![ShaderSurfaceUniformInit {
                name: "gain".to_owned(),
                value: [0.25, 0.0, 0.0, 0.0],
                components: 1,
            }],
        )),
    )
    .expect("hardware policy accepts a frame shader");
    let _installation = cmd_rx.recv().expect("installation command");

    neovm_core::emacs_core::DisplayHost::set_frame_shader_uniform(
        &host,
        "gain",
        [0.75, 0.0, 0.0, 0.0],
    )
    .expect("live uniform update");
    let _uniform_update = cmd_rx.recv().expect("uniform command");

    neovm_core::emacs_core::DisplayHost::display_reset(&host);
    let RenderCommand::Asset(AssetCommand::FrameShaderSet {
        request: _,
        composed: Some((_, _, uniforms)),
    }) = cmd_rx.recv().expect("recovery command")
    else {
        panic!("display reset did not restore the frame shader");
    };
    assert_eq!(uniforms[0].value, [0.75, 0.0, 0.0, 0.0]);
}

#[cfg(feature = "neo-term")]
#[test]
fn primary_display_host_routes_typed_terminal_requests_to_the_renderer() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let shared_terminals = new_shared_terminals();
    let host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 900),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        terminal_state: super::super::TerminalHostState::new(shared_terminals),
        platform: Default::default(),
    };

    let id = neovm_core::emacs_core::DisplayHost::create_terminal(
        &host,
        TerminalCreateRequest {
            size: TerminalGridSize {
                cols: std::num::NonZeroU16::new(96).unwrap(),
                rows: std::num::NonZeroU16::new(31).unwrap(),
            },
            target: CoreTerminalDisplayTarget::Floating,
            shell: Some("/bin/sh".to_owned()),
        },
    )
    .expect("terminal create should queue");
    neovm_core::emacs_core::DisplayHost::write_terminal(&host, id, b"echo typed\r".to_vec())
        .expect("terminal input should queue");
    neovm_core::emacs_core::DisplayHost::resize_terminal(
        &host,
        id,
        TerminalGridSize {
            cols: std::num::NonZeroU16::new(120).unwrap(),
            rows: std::num::NonZeroU16::new(40).unwrap(),
        },
    )
    .expect("terminal resize should queue");
    neovm_core::emacs_core::DisplayHost::set_floating_terminal(
        &host,
        id,
        TerminalFloatPlacement::new(12.5, 24.0, 0.9).unwrap(),
    )
    .expect("terminal placement should queue");
    assert_eq!(
        neovm_core::emacs_core::DisplayHost::terminal_text(&host, id)
            .expect("terminal text lookup should succeed"),
        None
    );
    neovm_core::emacs_core::DisplayHost::destroy_terminal(&host, id)
        .expect("terminal destroy should queue");
    assert_eq!(
        neovm_core::emacs_core::DisplayHost::terminal_text(&host, id)
            .expect("destroyed terminal observation should settle"),
        None
    );
    assert!(
        neovm_core::emacs_core::DisplayHost::write_terminal(&host, id, b"stale".to_vec())
            .unwrap_err()
            .contains("being destroyed")
    );
    let arbitrary_id = neovm_core::emacs_core::display_host::TerminalId::new(999).unwrap();
    assert!(
        neovm_core::emacs_core::DisplayHost::terminal_text(&host, arbitrary_id)
            .unwrap_err()
            .contains("unknown neo-term terminal id")
    );

    let commands: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(commands.len(), 5);
    assert!(matches!(
        &commands[0],
        RenderCommand::Terminal(TerminalCommand::TerminalCreate {
            id: command_id,
            size,
            target: TerminalDisplayTarget::Floating,
            shell: Some(shell),
        }) if *command_id == id
            && *size == TerminalGridSize::new(96, 31).unwrap()
            && shell == "/bin/sh"
    ));
    assert!(matches!(
        &commands[1],
        RenderCommand::Terminal(TerminalCommand::TerminalWrite { id: command_id, data })
            if *command_id == id && data == b"echo typed\r"
    ));
    assert!(matches!(
        &commands[2],
        RenderCommand::Terminal(TerminalCommand::TerminalResize {
            id: command_id,
            size,
        }) if *command_id == id && *size == TerminalGridSize::new(120, 40).unwrap()
    ));
    assert!(matches!(
        &commands[3],
        RenderCommand::Terminal(TerminalCommand::TerminalSetFloat {
            id: command_id,
            placement,
        }) if *command_id == id
            && *placement == TerminalFloatPlacement::new(12.5, 24.0, 0.9).unwrap()
    ));
    assert!(matches!(
        &commands[4],
        RenderCommand::Terminal(TerminalCommand::TerminalDestroy { id: command_id })
            if *command_id == id
    ));
}

#[cfg(feature = "neo-term")]
#[test]
fn terminal_id_allocation_is_isolated_per_editor_host() {
    let first = super::super::TerminalHostState::new(new_shared_terminals());
    let second = super::super::TerminalHostState::new(new_shared_terminals());

    assert_eq!(first.allocate().unwrap(), second.allocate().unwrap());
    assert_eq!(
        first.allocate().unwrap().get(),
        super::super::HOST_TERMINAL_ID_START + 1
    );
    assert_eq!(
        second.allocate().unwrap().get(),
        super::super::HOST_TERMINAL_ID_START + 1
    );
}

#[test]
fn source_bootstrap_does_not_forward_init_directory_into_loadup_top_level() {
    // Issue #316: imageless startup previously filtered a user session argv
    // with a blacklist, which let --init-directory reach loadup.el's
    // disposable top-level pass.  The preload-only variant deliberately has
    // no argv field, so that state is unrepresentable rather than filtered.
    assert!(matches!(
        source_bootstrap_loadup_invocation(),
        LoadupInvocation::PreloadOnly
    ));
}

/// **The stale-bytecode refusal covers this crate's in-process tests.**
///
/// It did not.  Ledger 202 gated the refusal on `cfg!(test)`, which Rust sets
/// only for the crate being compiled as a test -- so it was live for
/// `neovm-core`'s own 482 in-process tests and DARK for the 62 here and the 13
/// in `neomacs-layout-engine`, which link `neovm-core` as an ordinary
/// dependency.  202 recorded that as residual 1; ledger 206 reproduced it.
///
/// The reproduction, on one deliberately staled tree carrying a single stale
/// `lisp/international/emoji-zwj.elc`:
///
/// ```text
/// neovm-core  the_gui_terminal_layer_adds_documentation_and_never_rewrites_it
///             REFUSED in 2.0s, naming the file and both mtimes
/// neomacs     startup::tests::bootstrap_gui_frame_uses_gnu_cursor_and_pointer_color_defaults
///             1 passed in 9.4s, silently
/// ```
///
/// RED before ledger 206: `for_this_process` did not exist, and the policy this
/// process got was `Warn`.  It is now `Refuse` by default in every process that
/// has not announced itself a shipped editor -- and the only one that does is
/// `neomacs`'s own `main`, a few lines up in this same file's parent module,
/// which is a different program from this test binary.
///
/// One honest caveat: with `NEOVM_ALLOW_STALE_BYTECODE` set, both arms are
/// `Warn` and this check cannot tell them apart -- which is what that variable
/// is FOR, and why the red above was produced with it unset.  A gate run that
/// exported it globally would make this guard vacuous.
#[test]
fn the_stale_bytecode_refusal_covers_this_crates_tests() {
    use neovm_core::emacs_core::load::{ALLOW_STALE_BYTECODE_ENV, StaleBytecodePolicy};

    let expected = match std::env::var_os(ALLOW_STALE_BYTECODE_ENV) {
        Some(value) if !value.is_empty() => StaleBytecodePolicy::Warn,
        _ => StaleBytecodePolicy::Refuse,
    };
    assert_eq!(
        StaleBytecodePolicy::for_this_process(),
        expected,
        "this crate's tests boot an image in-process, so they must not be \
         allowed to read bytecode that does not implement the checked-out \
         source; `main' announcing itself a shipped editor is a different \
         process from this one"
    );
}

#[test]
fn superseded_gui_publications_retire_evaluator_records_without_input_roundtrip() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval.frame_manager().selected_frame().unwrap().id;
    configure_gnu_startup_state(&mut eval, frame_id, &gui_startup());
    super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
    let comms = neomacs_display_runtime::thread_comm::ThreadComms::new();
    assert!(
        !eval
            .frame_manager()
            .get(frame_id)
            .unwrap()
            .has_prepared_display_presentations()
    );
    for _ in 0..16 {
        publish_gui_frame(&mut eval, &comms.frame_tx, None);
    }
    let latest = comms.frame_rx.try_recv().unwrap();
    assert!(comms.frame_rx.try_recv().is_err());
    assert!(comms.input_rx.try_recv().is_err());
    let presentation =
        neovm_core::window::geometry::PresentationId::new(latest.presentation().get());
    let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
    assert_eq!(frame.active_presentation(), None);
    frame.activate_display_presentation(presentation).unwrap();
    assert!(
        !frame.has_prepared_display_presentations(),
        "superseded publications leaked"
    );
    assert_eq!(frame.active_presentation(), Some(presentation));
}

#[test]
fn raw_dump_loadup_invocation_carries_explicit_build_details_policy() {
    let startup = parse_startup_options([
        "neomacs-temacs".to_string(),
        "--no-build-details".to_string(),
        "--temacs=pdump".to_string(),
    ])
    .expect("explicit no-build-details should parse");
    let LoadupInvocation::Dump(invocation) =
        raw_dump_loadup_invocation(&startup, LoadupDumpMode::Pdump)
    else {
        panic!("raw dump must carry its startup policy");
    };
    assert_eq!(
        invocation.build_details(),
        neovm_core::emacs_core::load::BuildDetails::Omit
    );
    assert!(
        !invocation
            .command_line_args()
            .iter()
            .any(|arg| arg == "--no-build-details"),
        "consumed flags travel through typed policy rather than later Lisp argv"
    );

    let defaults =
        parse_startup_options(["neomacs-temacs".to_string(), "--temacs=pdump".to_string()])
            .unwrap();
    let LoadupInvocation::Dump(default_invocation) =
        raw_dump_loadup_invocation(&defaults, LoadupDumpMode::Pdump)
    else {
        panic!("default raw dump policy");
    };
    assert_eq!(
        default_invocation.build_details(),
        neovm_core::emacs_core::load::BuildDetails::Include
    );
}

#[test]
fn configure_gnu_startup_state_applies_explicit_no_build_details() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut startup = gui_startup();
    startup.no_build_details = true;
    let frame = startup_state_test_frame(&mut eval);
    configure_gnu_startup_state(&mut eval, frame, &startup);
    assert_eq!(
        eval.default_value_only_by_name("build-details"),
        Some(Value::NIL)
    );
    assert!(
        eval.eval_str("(system-name)").unwrap().is_nil(),
        "normal startup must share raw loadup's explicit omission policy"
    );
}

#[test]
fn graphical_startup_exposes_only_initial_terminal_before_lisp_frame_creation() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let frame = super::super::bootstrap_gui_startup_terminal(&mut eval);
    configure_gnu_startup_state(&mut eval, frame, &gui_startup());
    let state = eval
        .eval_str(
            "(list (display-graphic-p) window-system initial-window-system
               (framep (selected-frame)) (framep terminal-frame)
               frame-initial-frame default-minibuffer-frame
               (mapcar #'framep (frame-list)))",
        )
        .expect("initial startup state");
    assert_eq!(
        print_value_with_eval(&eval, &state),
        "(nil nil neo t t nil nil (t))"
    );
}

#[test]
fn only_an_interactive_gui_start_runs_unthrottled_until_its_first_frame() {
    use super::super::should_claim_startup_execution_speed;

    let parse = |args: &[&str]| {
        parse_startup_options(args.iter().map(|arg| (*arg).to_owned())).expect("startup options")
    };

    assert!(
        should_claim_startup_execution_speed(RuntimeMode::FinalRun, &parse(&["neomacs"])),
        "a GUI start has no window to be classified by before its first frame"
    );
    for (args, why) in [
        (
            &["neomacs", "-nw"][..],
            "a TTY start runs under its terminal's window",
        ),
        (
            &["neomacs", "--batch"][..],
            "a batch run has no first frame to end the claim",
        ),
        (&["neomacs", "--daemon"][..], "a daemon is background work"),
        (
            &["neomacs", "--fg-daemon=work"][..],
            "a daemon is background work",
        ),
    ] {
        assert!(
            !should_claim_startup_execution_speed(RuntimeMode::FinalRun, &parse(args)),
            "{args:?}: {why}"
        );
    }
    assert!(
        !should_claim_startup_execution_speed(RuntimeMode::Raw, &parse(&["neomacs-temacs"])),
        "neomacs-temacs build runs are not user startups"
    );
    assert!(
        !should_claim_startup_execution_speed(
            RuntimeMode::BootstrapUse,
            &parse(&["bootstrap-neomacs"])
        ),
        "bootstrap-neomacs build runs are not user startups"
    );
}

#[test]
fn the_font_catalog_is_discovered_ahead_only_for_interactive_gui_startup() {
    use super::super::should_discover_font_catalog_ahead;

    let parse = |args: &[&str]| {
        parse_startup_options(args.iter().map(|arg| (*arg).to_owned())).expect("startup options")
    };

    assert!(
        should_discover_font_catalog_ahead(RuntimeMode::FinalRun, &parse(&["neomacs"])),
        "a GUI start measures fonts for its first frame"
    );
    for (args, why) in [
        (
            &["neomacs", "-nw"][..],
            "a TTY start has no font catalog to measure",
        ),
        (
            &["neomacs", "--batch"][..],
            "batch runs never measure GUI fonts",
        ),
        (
            &["neomacs", "--daemon"][..],
            "a daemon may never make a GUI frame",
        ),
        (
            &["neomacs", "--fg-daemon=work"][..],
            "a daemon may never make a GUI frame",
        ),
    ] {
        assert!(
            !should_discover_font_catalog_ahead(RuntimeMode::FinalRun, &parse(args)),
            "{args:?}: {why}"
        );
    }
    assert!(
        !should_discover_font_catalog_ahead(RuntimeMode::Raw, &parse(&["neomacs-temacs"])),
        "neomacs-temacs build runs measure no fonts"
    );
    assert!(
        !should_discover_font_catalog_ahead(
            RuntimeMode::BootstrapUse,
            &parse(&["bootstrap-neomacs"])
        ),
        "bootstrap-neomacs build runs measure no fonts"
    );
}

#[test]
fn webview_pre_thread_configuration_is_gated_to_gui_and_daemon_startup() {
    use super::super::should_configure_webview_before_threads;

    let parse = |args: &[&str]| {
        parse_startup_options(args.iter().map(|arg| (*arg).to_owned())).expect("startup options")
    };

    assert!(
        should_configure_webview_before_threads(RuntimeMode::FinalRun, &parse(&["neomacs"])),
        "GUI startup must configure WPE DRM env before threads start"
    );
    assert!(
        should_configure_webview_before_threads(
            RuntimeMode::FinalRun,
            &parse(&["neomacs", "--daemon"])
        ),
        "background daemon startup may host GUI frames later"
    );
    assert!(
        should_configure_webview_before_threads(
            RuntimeMode::FinalRun,
            &parse(&["neomacs", "--fg-daemon=work"])
        ),
        "foreground daemon startup may host GUI frames later"
    );
    assert!(
        !should_configure_webview_before_threads(
            RuntimeMode::FinalRun,
            &parse(&["neomacs", "--batch"])
        ),
        "--batch must not scan DRM devices or export WPE_DRM_* into Lisp getenv"
    );
    assert!(
        !should_configure_webview_before_threads(
            RuntimeMode::FinalRun,
            &parse(&["neomacs", "-nw"])
        ),
        "TTY (-nw) startup must not export WPE_DRM_*"
    );
    assert!(
        !should_configure_webview_before_threads(
            RuntimeMode::FinalRun,
            &parse(&["neomacs", "--batch", "--daemon"])
        ),
        "noninteractive startup must not export WPE_DRM_*"
    );
    assert!(
        !should_configure_webview_before_threads(RuntimeMode::Raw, &parse(&["neomacs-temacs"])),
        "neomacs-temacs build runs must not export WPE_DRM_*"
    );
    assert!(
        !should_configure_webview_before_threads(
            RuntimeMode::BootstrapUse,
            &parse(&["bootstrap-neomacs"])
        ),
        "bootstrap-neomacs build runs must not export WPE_DRM_*"
    );
}

#[test]
fn set_gui_frame_geometry_hints_deduplicates_unchanged_hints_and_clears_on_destroy() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: shared_primary_window_size(1600, 1800),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };
    let frame_id = FrameId(0x100000001);
    let hints_a = GuiFrameGeometryHints {
        base_width: 42,
        base_height: 83,
        min_width: 42,
        min_height: 83,
        width_inc: 10,
        height_inc: 21,
    };
    let hints_b = GuiFrameGeometryHints {
        base_width: 42,
        base_height: 104,
        min_width: 42,
        min_height: 104,
        width_inc: 10,
        height_inc: 21,
    };
    let hints_c = GuiFrameGeometryHints {
        base_width: 42,
        base_height: 120,
        min_width: 42,
        min_height: 120,
        width_inc: 11,
        height_inc: 22,
    };

    neovm_core::emacs_core::DisplayHost::realize_gui_frame(
        &mut host,
        GuiFrameHostRequest {
            resize_request_id: None,
            frame_id,
            width: 960,
            height: 640,
            title: LispString::from_utf8("Neomacs"),
            visibility: FrameVisibility::Visible,
            decorated: true,
            geometry_hints: hints_a,
            fullscreen: None,
            fullscreen_style: neomacs_display_protocol::NsFullscreenStyle::Native,
            override_redirect: false,
            background: None,
        },
    )
    .expect("realize primary frame");
    let _ = cmd_rx.try_iter().collect::<Vec<_>>();

    // Repeated redisplays with identical geometry hints must not emit
    // SetFrameGeometryHints (on Wayland each set_min_surface_size triggers a
    // platform RedrawRequested and a full stale-frame repaint).
    for _ in 0..3 {
        neovm_core::emacs_core::DisplayHost::set_gui_frame_geometry_hints(
            &mut host, frame_id, hints_a,
        )
        .expect("deduplicated geometry hints");
    }
    let unchanged: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(
        unchanged.len(),
        0,
        "unchanged geometry hints must emit 0 SetFrameGeometryHints commands, got {unchanged:?}"
    );

    // A genuine geometry-hint change must still reach the render thread once.
    neovm_core::emacs_core::DisplayHost::set_gui_frame_geometry_hints(&mut host, frame_id, hints_b)
        .expect("changed geometry hints");
    neovm_core::emacs_core::DisplayHost::set_gui_frame_geometry_hints(&mut host, frame_id, hints_b)
        .expect("second unchanged hints_b");
    let changed: Vec<_> = cmd_rx.try_iter().collect();
    assert_eq!(
        changed.len(),
        1,
        "expected exactly 1 SetFrameGeometryHints for hints_b, got {changed:?}"
    );
    assert!(matches!(
        changed[0],
        RenderCommand::Window(WindowCommand::SetFrameGeometryHints {
            frame: FrameRef::Primary,
            geometry_hints,
        }) if geometry_hints == hints_b
    ));

    // resize_gui_frame carries geometry hints in ResizeWindow, so a follow-up
    // redisplay with those same hints must also deduplicate.
    neovm_core::emacs_core::DisplayHost::resize_gui_frame(
        &mut host,
        GuiFrameHostRequest {
            resize_request_id: None,
            frame_id,
            width: 1000,
            height: 700,
            title: LispString::from_utf8("Neomacs"),
            visibility: FrameVisibility::Visible,
            decorated: true,
            geometry_hints: hints_c,
            fullscreen: None,
            fullscreen_style: neomacs_display_protocol::NsFullscreenStyle::Native,
            override_redirect: false,
            background: None,
        },
    )
    .expect("resize frame");
    let _ = cmd_rx.try_iter().collect::<Vec<_>>();
    neovm_core::emacs_core::DisplayHost::set_gui_frame_geometry_hints(&mut host, frame_id, hints_c)
        .expect("post-resize unchanged hints");
    assert_eq!(cmd_rx.try_iter().count(), 0);

    // Destroying the frame drops its cached hints.
    neovm_core::emacs_core::DisplayHost::destroy_gui_frame(&mut host, frame_id)
        .expect("destroy frame");
    let _ = cmd_rx.try_iter().collect::<Vec<_>>();
    neovm_core::emacs_core::DisplayHost::set_gui_frame_geometry_hints(&mut host, frame_id, hints_c)
        .expect("hints after destroy");
    assert_eq!(cmd_rx.try_iter().count(), 1);
}

/// C4b-redisplay R4 decision (2): while main's redisplay holds the World
/// marker (here parked in `pre-redisplay-function`), a worker's
/// `(window-end nil t)` uses only the committed query engine. The worker's
/// query parks in `fontification-functions` mid-walk; main's frontend pass
/// then still owns the presentation engine and paints.
#[test]
fn a_worker_query_during_main_redisplay_leaves_the_presentation_engine_free() {
    let (mut eval, _buffer_id, frame_id, _window_id) =
        initialized_redisplay_test_frame("r4-worker-query", 800, 320, "worker query fixture\n", 40);
    // A GUI frame: terminal frames refuse worker queries outright (R4 review
    // SF1, next row), and this row is about the presentation engine.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .window_system = Some(Value::symbol("x"));
    let outcomes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let recorded = outcomes.clone();
    eval.install_frontend_redisplay(move |eval| {
        let outcome = super::super::frame_layout::frontend_redisplay_outcome(eval, |eval| {
            if let Some(display) = super::super::frame_layout::layout_frame_display_state(
                eval,
                frame_id,
                super::super::frame_layout::FrameLayoutPurpose::Redisplay,
            ) {
                let _ = display.discard(eval);
            }
        });
        recorded.borrow_mut().push(outcome);
        outcome
    });
    eval.eval_str(
        "(progn
           (defvar r4-parked nil) (defvar r4-release nil) (defvar r4-worker nil)
           (defvar r4-end nil) (defvar r4-spawned nil)
           (setq fontification-functions
                 (list (lambda (_pos)
                         (if (null (eq (current-thread) main-thread))
                             (progn (setq r4-parked t)
                                    (while (null r4-release) (thread-yield)))))))
           (defvar r4-err nil)
           (setq pre-redisplay-function
                 (lambda (_w)
                   (condition-case err
                   (if (and (eq (current-thread) main-thread) (null r4-spawned))
                       (progn
                         (setq r4-spawned t)
                         (setq r4-worker
                               (make-thread (lambda () (setq r4-end (window-end nil t)))))
                         (let ((n 0))
                           (while (and (null r4-parked) (< n 100000))
                             (thread-yield) (setq n (1+ n))))))
                   (error (setq r4-err err))))))",
    )
    .expect("fixture forms");
    eval.eval_str("(put-text-property (point-min) (point-max) 'fontified nil)")
        .expect("unfontify");
    eval.eval_str("(redisplay t)").expect("main redisplay");
    assert_eq!(
        {
            let v = eval.eval_str("r4-parked").unwrap();
            print_value_with_eval(&eval, &v)
        },
        "t",
        "the worker's query was parked in fontification during main's call"
    );
    eval.eval_str("(progn (setq r4-release t) (thread-join r4-worker))")
        .expect("release the worker");
    let outcomes = outcomes.borrow().clone();
    assert!(
        !outcomes.is_empty()
            && outcomes
                .iter()
                .all(|o| *o == neovm_core::emacs_core::eval::RedisplayOutcome::Painted),
        "main's passes painted while the worker's query was parked: {outcomes:?}"
    );
    assert!(
        {
            let v = eval.eval_str("r4-end").unwrap();
            print_value_with_eval(&eval, &v)
        } != "nil",
        "the worker's committed query answered"
    );
}

/// R4 review SF1: on a terminal (no window system) frame, a worker's layout
/// query would realize faces against the worker thread's unconfigured
/// terminal runtime (0 colour cells) and cache them in the World face table.
/// It is refused (LayoutBusy, the pre-R4 worker answer) without laying out,
/// while main's own query on the same frame still answers.
#[test]
fn a_worker_query_on_a_terminal_frame_is_refused_without_layout() {
    let (mut eval, _buffer_id, frame_id, _window_id) =
        initialized_redisplay_test_frame("r4-tty-query", 800, 320, "terminal query fixture\n", 40);
    assert!(
        eval.frame_manager()
            .get(frame_id)
            .expect("frame")
            .effective_window_system()
            .is_none(),
        "the fixture frame is a terminal frame"
    );
    eval.eval_str(
        "(progn (defvar r4-fontified-on-worker nil)
                (setq fontification-functions
                      (list (lambda (_pos)
                              (if (null (eq (current-thread) main-thread))
                                  (setq r4-fontified-on-worker t))))))",
    )
    .expect("fixture");
    eval.eval_str("(put-text-property (point-min) (point-max) 'fontified nil)")
        .expect("unfontify");
    eval.eval_str(
        "(thread-join (make-thread (lambda ()
           (condition-case nil (window-end nil t) (error nil)))))",
    )
    .expect("worker query");
    let worker_ran_layout = {
        let v = eval.eval_str("r4-fontified-on-worker").unwrap();
        print_value_with_eval(&eval, &v)
    };
    assert_eq!(
        worker_ran_layout, "nil",
        "no layout walk ran on the worker's thread"
    );
    let main_end = eval.eval_str("(window-end nil t)").expect("main query");
    assert!(
        main_end.as_fixnum().is_some(),
        "main's own query still answers"
    );
}

/// R4 review N2, the one single-owner observable change: main's own
/// `(window-end nil t)` holds the presentation engine while a
/// `fontification-functions` member rebinds `inhibit-redisplay` to nil and
/// calls `(redisplay t)`. That nested pass cannot
/// take the engine, reports Busy and records nothing (before R4 it recorded
/// a signature it never painted), so the next NON-forced redisplay paints.
#[test]
fn a_redisplay_from_fontification_inside_a_query_is_busy_and_stays_owed() {
    let (mut eval, _buffer_id, frame_id, _window_id) =
        initialized_redisplay_test_frame("r4-n2", 800, 320, "n2 fixture\n", 40);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .window_system = Some(Value::symbol("x"));
    let outcomes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let recorded = outcomes.clone();
    eval.install_frontend_redisplay(move |eval| {
        let outcome = super::super::frame_layout::frontend_redisplay_outcome(eval, |eval| {
            if let Some(display) = super::super::frame_layout::layout_frame_display_state(
                eval,
                frame_id,
                super::super::frame_layout::FrameLayoutPurpose::Redisplay,
            ) {
                let _ = display.discard(eval);
            }
        });
        recorded.borrow_mut().push(outcome);
        outcome
    });
    eval.eval_str(
        "(progn (defvar r4-n2-done nil)
                (setq fontification-functions
                      (list (lambda (_pos)
                              (if (null r4-n2-done)
                                  ;; Fontification runs under GNU `dsafe_call1`
                                  ;; (`src/xdisp.c:4723, 4747, 4751`), which binds
                                  ;; `inhibit-redisplay` and aborts via
                                  ;; `(throw 'top-level nil)` when Lisp rebinds it
                                  ;; and triggers a nested `(redisplay t)`.
                                  (progn (setq r4-n2-done t)
                                         (let ((inhibit-redisplay nil))
                                           (redisplay t))))))))",
    )
    .expect("fixture");
    eval.eval_str("(put-text-property (point-min) (point-max) 'fontified nil)")
        .expect("unfontify");
    let query_result = eval
        .eval_str("(catch 'top-level (window-end nil t) 'no-throw)")
        .expect("query catches GNU dsafe_call1 top-level abort");
    assert!(
        query_result.is_nil(),
        "nested (redisplay t) inside fontification-functions must abort via (throw 'top-level nil) like GNU 31.1"
    );
    assert_eq!(
        outcomes.borrow().as_slice(),
        &[neovm_core::emacs_core::eval::RedisplayOutcome::Busy],
        "the nested redisplay inside the query was Busy"
    );
    eval.eval_str("(setq fontification-functions nil)")
        .expect("reset");
    eval.eval_str("(redisplay)").expect("non-forced redisplay");
    assert_eq!(
        outcomes.borrow().last().copied(),
        Some(neovm_core::emacs_core::eval::RedisplayOutcome::Painted),
        "the frame the Busy pass did not paint is still owed"
    );
    assert_eq!(outcomes.borrow().len(), 2);
}

// ---------------------------------------------------------------------------
// C4b-redisplay R5: twins of the GNU rows recorded on the attested oracle
// (tmp/v10x/r5-gnu-oracle, *-warm forms, embedded verbatim below), run
// in-process against the REAL frontend layout pass on a full-bootstrap GUI
// frame with Green workers. Same forms, GNU recorded / Neomacs in-process:
// this is not attested parity (hosted Green is cut-4c; CUT4C-PLAN §1 item 6
// runs the same forms against the hosted editor).

const R5_ROW1_CONTEXT_WARM: &str = r##"(progn
  (redisplay t) (redisplay t)
  (defvar r5-v 'main)
  (defvar r5-seen nil)
  (setq pre-redisplay-function
        (lambda (_w)
          (push (list 'pre r5-v (eq (current-thread) main-thread)) r5-seen)))
  (setq-default mode-line-format
                '((:eval (progn
                           (push (list 'mode-line r5-v (eq (current-thread) main-thread))
                                 r5-seen)
                           "ML"))))
  (setq r5-seen nil)
  (let ((result (thread-join
                 (make-thread (lambda ()
                                (let ((r5-v 'worker))
                                  (force-mode-line-update t)
                                  (redisplay t)))))))
    (setq pre-redisplay-function nil)
    (setq-default mode-line-format nil)
    (list result (reverse r5-seen))))"##;
const R5_ROW2_SIGNAL_WARM: &str = r##"(progn
  (redisplay t) (redisplay t)
  (defvar r5-after nil)
  (setq pre-redisplay-function (lambda (_w) (error "r5 boom")))
  (setq-default mode-line-format
                '((:eval (progn
                           (setq r5-after (list 'ran (eq (current-thread) main-thread)))
                           "ML"))))
  (setq r5-after nil)
  (let ((result (thread-join
                 (make-thread (lambda ()
                                (force-mode-line-update t)
                                (redisplay t))))))
    (setq pre-redisplay-function nil)
    (setq-default mode-line-format nil)
    (list result r5-after)))"##;
const R5_ROW3_YIELD_WARM: &str = r##"(progn
  (redisplay t) (redisplay t)
  (defvar r5-log nil)
  (defvar r5-in nil)
  (defvar r5-go nil)
  (setq r5-log nil r5-in nil r5-go nil)
  (setq pre-redisplay-function
        (lambda (_w)
          (if (eq (current-thread) main-thread)
              (push 'main-pre r5-log)
            (push 'worker-pre r5-log)
            (setq r5-in t)
            (while (not r5-go) (thread-yield)))))
  (let ((w (make-thread (lambda ()
                          (force-mode-line-update t)
                          (push (list 'worker-redisplay (redisplay t)) r5-log)))))
    (let ((n 0))
      (while (and (not r5-in) (< n 10000)) (thread-yield) (setq n (1+ n))))
    (push (list 'worker-parked r5-in) r5-log)
    (force-mode-line-update t)
    (push (list 'main-redisplay (redisplay t)) r5-log)
    (setq r5-go t)
    (thread-join w)
    (setq pre-redisplay-function nil)
    (reverse r5-log)))"##;

/// A full-bootstrap Context with a GUI frame, the real layout query and
/// font driver, and a frontend redisplay that runs the real layout pass on
/// the selected frame. No display host is attached, so `make-thread` starts
/// real Green workers.
fn r5_real_frontend_context() -> Context {
    let mut eval = create_bootstrap_evaluator_with_features(BOOTSTRAP_CORE_FEATURES)
        .expect("bootstrap evaluator");
    let _bootstrap = bootstrap_buffers(&mut eval, 960, 640, gui_display());
    let frame_id = eval.frame_manager().selected_frame().expect("frame").id;
    if eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .effective_window_system()
        .is_none()
    {
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .window_system = Some(Value::symbol("x"));
    }
    super::super::frame_layout::install_window_layout_query_fn(&mut eval);
    super::super::frame_layout::install_font_driver(&mut eval);
    eval.install_frontend_redisplay(|eval| {
        super::super::frame_layout::frontend_redisplay_outcome(eval, |eval| {
            let Some(frame_id) = eval.frame_manager().selected_frame().map(|frame| frame.id) else {
                return;
            };
            if let Some(display) = super::super::frame_layout::layout_frame_display_state(
                eval,
                frame_id,
                super::super::frame_layout::FrameLayoutPurpose::Redisplay,
            ) {
                // Activate as the real frontend does: the sealed faces are
                // what `font-at` reads.
                let _ = display.activate(eval);
            }
        })
    });
    eval
}

fn r5_twin(form: &str) -> String {
    let mut eval = r5_real_frontend_context();
    let value = eval.eval_str(form).expect("twin form");
    print_value_with_eval(&eval, &value)
}

/// Row 1's thread context: every `pre-redisplay-function` and mode-line
/// `:eval` entry of the worker's redisplay is `(... worker nil)`. The exact
/// GNU value is the next row.
#[test]
fn r5_twin_row1_callback_context_runs_in_the_worker_context() {
    let mut eval = r5_real_frontend_context();
    // The GNU form verbatim, wrapped by a check in Lisp: the worker's
    // redisplay returned t, a hook entry and a mode-line entry exist, and
    // every entry is (... worker nil).
    let checked = format!(
        "(let ((r {R5_ROW1_CONTEXT_WARM}))
           (list (car r)
                 (and (assq 'pre (nth 1 r)) t)
                 (and (assq 'mode-line (nth 1 r)) t)
                 (let ((ok t))
                   (dolist (e (nth 1 r))
                     (unless (and (eq (nth 1 e) 'worker) (null (nth 2 e))) (setq ok nil)))
                   ok)))"
    );
    let value = eval.eval_str(&checked).expect("twin form");
    assert_eq!(print_value_with_eval(&eval, &value), "(t t t t)");
}

/// Row 1 exactly as GNU 31.1 recorded it: one hook entry and ONE mode-line
/// `:eval` for the worker's one redisplay. Before the fractional-ascent
/// chrome fix a relayout evaluated the mode line twice.
#[test]
fn r5_twin_row1_callback_context_matches_the_gnu_recording() {
    assert_eq!(
        r5_twin(R5_ROW1_CONTEXT_WARM),
        "(t ((pre worker nil) (mode-line worker nil)))"
    );
}

#[test]
fn r5_twin_row2_callback_signal_matches_the_gnu_recording() {
    assert_eq!(r5_twin(R5_ROW2_SIGNAL_WARM), "(t (ran nil))");
}

#[test]
fn r5_twin_row3_callback_yield_matches_the_gnu_recording() {
    assert_eq!(
        r5_twin(R5_ROW3_YIELD_WARM),
        "(worker-pre (worker-parked t) (main-redisplay t) (worker-redisplay t))"
    );
}

/// Every enabled text row's characters in every window matrix of STATE.
fn r5_frame_text(state: &neomacs_display_protocol::glyph_matrix::FrameDisplayState) -> String {
    use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphType};
    let mut out = String::new();
    for entry in &state.window_matrices {
        for row in entry
            .matrix
            .rows
            .iter()
            .filter(|row| row.enabled && row.role == GlyphRowRole::Text)
        {
            for glyph in &row.glyphs[GlyphArea::Text.index()] {
                match &glyph.glyph_type {
                    GlyphType::Char { ch } => out.push(*ch),
                    GlyphType::Composite { text } => out.push_str(text),
                    _ => {}
                }
            }
            out.push('\n');
        }
    }
    out
}

type R5Passes = std::rc::Rc<std::cell::RefCell<Vec<(std::thread::ThreadId, String)>>>;

/// [`r5_real_frontend_context`] whose frontend also records, per pass, the
/// OS thread and the laid-out text.
fn r5_recording_frontend_context() -> (Context, R5Passes) {
    let mut eval = r5_real_frontend_context();
    let passes: R5Passes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let recorded = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        let recorded = recorded.clone();
        super::super::frame_layout::frontend_redisplay_outcome(eval, move |eval| {
            let Some(frame_id) = eval.frame_manager().selected_frame().map(|frame| frame.id) else {
                return;
            };
            if let Some(display) = super::super::frame_layout::layout_frame_display_state(
                eval,
                frame_id,
                super::super::frame_layout::FrameLayoutPurpose::Redisplay,
            ) {
                recorded
                    .borrow_mut()
                    .push((std::thread::current().id(), r5_frame_text(&display)));
                let _ = display.activate(eval);
            }
        })
    });
    (eval, passes)
}

/// R5 row 1: a worker inserts text and redisplays; the frame is laid out on
/// the worker's OS thread and shows the worker's text.
#[test]
fn r5_a_worker_redisplay_lays_out_its_text_on_the_worker_thread() {
    let (mut eval, passes) = r5_recording_frontend_context();
    eval.eval_str("(progn (redisplay t) (redisplay t))")
        .expect("warm");
    passes.borrow_mut().clear();
    let value = eval
        .eval_str(
            "(thread-join (make-thread (lambda ()
               (with-current-buffer (window-buffer (selected-window))
                 (goto-char (point-max))
                 (insert \"R5WORKERTEXT\"))
               (redisplay t))))",
        )
        .expect("worker redisplay");
    assert_eq!(print_value_with_eval(&eval, &value), "t");
    let passes = passes.borrow();
    let main = std::thread::current().id();
    assert!(
        !passes.is_empty(),
        "the worker's redisplay laid out the frame"
    );
    assert!(
        passes.iter().all(|(thread, _)| *thread != main),
        "every pass of the worker's redisplay ran on the worker's thread"
    );
    assert!(
        passes.iter().any(|(_, text)| text.contains("R5WORKERTEXT")),
        "the worker's pass shows the worker's text: {:?}",
        passes.iter().map(|(_, t)| t).collect::<Vec<_>>()
    );
}

/// R5 row 3: a worker's pass parks in `fontification-functions` while main
/// asks for a redisplay. Main returns at once (another owner holds the World
/// redisplay marker: GNU redisplaying_p), and the worker's pass then
/// completes on the worker's thread.
#[test]
fn r5_main_redisplay_returns_while_a_worker_pass_is_parked_in_fontification() {
    let (mut eval, passes) = r5_recording_frontend_context();
    let value = eval
        .eval_str(
            "(progn
               (redisplay t) (redisplay t)
               (defvar r5-parked nil) (defvar r5-go nil) (defvar r5-main-pre 0)
               (setq r5-parked nil r5-go nil)
               (setq pre-redisplay-function
                     (lambda (_w)
                       (if (eq (current-thread) main-thread)
                           (setq r5-main-pre (1+ r5-main-pre)))))
               (put-text-property (point-min) (point-max) 'fontified nil)
               (setq fontification-functions
                     (list (lambda (_pos)
                             (if (null (eq (current-thread) main-thread))
                                 (progn (setq r5-parked t)
                                        (while (null r5-go) (thread-yield)))))))
               (setq r5-main-pre 0)
               (let ((w (make-thread (lambda ()
                                       (with-current-buffer (window-buffer (selected-window))
                                         (goto-char (point-max))
                                         (insert \"R5FONTIFY\"))
                                       (redisplay t)))))
                 (let ((n 0)) (while (and (null r5-parked) (< n 100000)) (thread-yield) (setq n (1+ n))))
                 (let ((main (redisplay t)))
                   (setq r5-go t)
                   (thread-join w)
                   (setq fontification-functions nil pre-redisplay-function nil)
                   (list :parked r5-parked :main main :main-pre r5-main-pre))))",
        )
        .expect("scenario");
    assert_eq!(
        print_value_with_eval(&eval, &value),
        "(:parked t :main t :main-pre 0)",
        "main's redisplay returned before its hook while the worker's pass was parked"
    );
    let passes = passes.borrow();
    let main = std::thread::current().id();
    assert!(
        passes.iter().any(|(thread, _)| *thread != main),
        "the worker's parked pass completed on its own thread"
    );
}

// All font services in these Linux fixtures must see the same private native
// catalog from process startup. Follow platform_startup_test's child-only env
// boundary: never mutate the parent process's Fontconfig configuration.
#[cfg(target_os = "linux")]
fn chrome_test_in_pinned_catalog(test_name: &str) -> bool {
    const MARKER: &str = "NEOMACS_CHROME_FONT_FIXTURE";
    if let Ok(child_name) = std::env::var(MARKER) {
        assert_eq!(child_name, test_name, "exact child fixture selection");
        return false;
    }
    let fixture = neomacs_test_fonts::dejavu_2_37();
    let directory = tempfile::Builder::new()
        .prefix("chrome-fonts-")
        .tempdir()
        .unwrap();
    let fonts = directory.path().join("fonts");
    let cache = directory.path().join("cache");
    std::fs::create_dir_all(&fonts).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    for source in [
        fixture.mono_regular(),
        fixture.mono_bold(),
        fixture.mono_oblique(),
        fixture.mono_bold_oblique(),
        fixture.sans_regular(),
        fixture.sans_bold(),
        fixture.sans_oblique(),
        fixture.sans_bold_oblique(),
        fixture.serif_regular(),
        fixture.serif_bold(),
        fixture.serif_italic(),
        fixture.serif_bold_italic(),
    ] {
        std::fs::copy(source, fonts.join(source.file_name().unwrap())).unwrap();
    }
    assert_eq!(std::fs::read_dir(&fonts).unwrap().count(), 12);
    let xml_path = |path: &std::path::Path| {
        path.to_str()
            .unwrap()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    // Same LIGHT policy as layout font/fontconfig/test_config.rs:100-111,
    // TestFontconfig::new; preserve the existing target=pattern rule.
    // Fix it before running the row; never select hinting from counter results.
    let mut config = format!(
        "<fontconfig><dir>{}</dir><cachedir>{}</cachedir>",
        xml_path(&fonts),
        xml_path(&cache)
    );
    for (generic, family) in [
        ("monospace", "DejaVu Sans Mono"),
        ("Monospace", "DejaVu Sans Mono"),
        ("sans-serif", "DejaVu Sans"),
        ("Sans Serif", "DejaVu Sans"),
        ("serif", "DejaVu Serif"),
    ] {
        config.push_str(&format!("<alias binding=\"same\"><family>{generic}</family><prefer><family>{family}</family></prefer></alias>"));
    }
    config.push_str("<match target=\"pattern\"><edit name=\"hintstyle\" mode=\"assign\"><const>hintslight</const></edit></match></fontconfig>");
    let config_path = directory.path().join("fonts.conf");
    std::fs::write(&config_path, config).unwrap();
    let module = module_path!()
        .split_once("::")
        .map_or(module_path!(), |(_, rest)| rest);
    let selected_test = format!("{module}::{test_name}");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", selected_test.as_str(), "--nocapture"])
        .env("FONTCONFIG_FILE", config_path)
        .env_remove("FONTCONFIG_PATH")
        .env_remove("FONTCONFIG_SYSROOT")
        .env(MARKER, test_name)
        .env("NEOMACS_CHROME_FONT_DIRECTORY", &fonts)
        .output()
        .expect("run the same chrome row in its private catalog");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{selected_test}: {}\n{stdout}\n{stderr}",
        output.status
    );
    true
}

fn bootstrap_chrome_test(eval: &mut Context) -> super::super::BootstrapResult {
    #[cfg(target_os = "linux")]
    {
        let display = gui_display();
        // The XLFD pixel-size field fixes the request independently of DPI.
        // 16px is the existing pinned Mono GUI profile, not a count calibration.
        let selected = super::super::startup_font::StartupFont::select(
            &display,
            Some("-*-DejaVu Sans Mono-medium-r-normal-*-16-*-*-*-m-0-iso10646-1"),
        )
        .expect("open the pinned 16px startup font");
        let result = super::super::bootstrap_buffers_with_font(
            eval,
            960,
            640,
            display,
            super::super::startup_font::BootstrapFont::Gui(Box::new(selected)),
        );
        let value = eval
            .frame_manager()
            .selected_frame()
            .and_then(|frame| frame.frame_font)
            .expect("retained bootstrap font object");
        let opened = value.as_font_data().expect("opened startup font");
        let path = std::path::Path::new(opened.identity.file_path.as_deref().expect("font file"));
        let directory =
            std::path::PathBuf::from(std::env::var("NEOMACS_CHROME_FONT_DIRECTORY").unwrap());
        assert!(
            path.starts_with(&directory),
            "startup font escaped private catalog: {path:?}"
        );
        assert_eq!(
            std::fs::read(path).unwrap(),
            std::fs::read(neomacs_test_fonts::dejavu_2_37().mono_regular()).unwrap()
        );
        assert_eq!(opened.metrics.pixel_size, 16);
        let frame = eval.frame_manager().selected_frame().unwrap();
        assert_eq!(frame.font_pixel_size, opened.metrics.pixel_size as f32);
        assert_eq!(frame.char_width, opened.metrics.average_width as f32);
        assert_eq!(frame.char_height, opened.metrics.height as f32);
        result
    }
    #[cfg(target_os = "macos")]
    {
        // Use macOS's native Cocoa display observation and backend (72 DPI,
        // default Menlo 12px / height 14, matching Tahoma 12px / height 14 for
        // `tab-line` at :height 1.0) rather than `gui_display()`'s synthetic
        // X11 backend.
        let identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::Cocoa,
            "cocoa-test",
        )
        .expect("constant synthetic display name");
        let display = bootstrap_gui_display_config(
            Interactivity::Interactive,
            gui_frame_font_scale_from_observation(
                neomacs_display_protocol::DisplayObservation::Cocoa,
            ),
            identity,
        );
        bootstrap_buffers(eval, 960, 640, display)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        bootstrap_buffers(eval, 960, 640, gui_display())
    }
}

#[cfg(target_os = "linux")]
fn assert_chrome_fonts_are_pinned(
    state: &neomacs_display_protocol::glyph_matrix::FrameDisplayState,
) {
    let directory =
        std::path::PathBuf::from(std::env::var("NEOMACS_CHROME_FONT_DIRECTORY").unwrap());
    for font in state.fonts.values() {
        let path =
            std::path::Path::new(font.identity.file_path.as_deref().expect("real file font"));
        assert!(
            path.starts_with(&directory),
            "unbundled frame font: {path:?}"
        );
        assert!(
            ["DejaVu Sans Mono", "DejaVu Sans", "DejaVu Serif"].contains(&font.family.as_str()),
            "unexpected realized family: {}",
            font.family
        );
    }
}

#[test]
fn chrome_eval_formats_run_once_per_redisplay_without_spurious_height_relayout() {
    #[cfg(target_os = "linux")]
    if chrome_test_in_pinned_catalog(
        "chrome_eval_formats_run_once_per_redisplay_without_spurious_height_relayout",
    ) {
        return;
    }
    for cosmic in [false, true] {
        let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
            .expect("cached bootstrap evaluator");
        eval.set_variable("noninteractive", Value::NIL);
        let _bootstrap = bootstrap_chrome_test(&mut eval);
        // This row tests unchanged effective chrome heights. The default
        // variable-pitch tab face is 0.9 and can genuinely shrink on first
        // enable (verified on GNU 31.1 macos-ns as well as Linux); the
        // separate height-change guard covers that transition.
        eval.eval_str("(set-face-attribute 'tab-line nil :height 1.0)")
            .expect("height-stable tab base, preserving its Sans family and box");
        let frame_id = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id;
        eval.frame_manager_mut().get_mut(frame_id).unwrap().initial = false;
        if cosmic {
            super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
        }
        // bootstrap_chrome_test verifies this against opened.metrics.height.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let frame_height = eval.frame_manager().get(frame_id).unwrap().char_height;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let height_stable_witness = Rc::new(std::cell::Cell::new(false));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let witness = height_stable_witness.clone();
        eval.install_frontend_redisplay(move |eval| {
            super::super::frame_layout::frontend_redisplay_outcome(eval, |eval| {
                if let Some(display) = super::super::frame_layout::layout_frame_display_state(
                    eval,
                    frame_id,
                    super::super::frame_layout::FrameLayoutPurpose::Redisplay,
                ) {
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    let accepted = display.activate(eval).expect("activate chrome presentation");
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    if cosmic {
                        use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
                        let state = accepted.state();
                        #[cfg(target_os = "linux")]
                        assert_chrome_fonts_are_pinned(state);
                        let roles = [
                            GlyphRowRole::ModeLine,
                            GlyphRowRole::HeaderLine,
                            GlyphRowRole::TabLine,
                        ];
                        for entry in &state.window_matrices {
                            let rows: Vec<_> = entry.matrix.rows.iter()
                                .filter(|row| row.enabled && roles.contains(&row.role)).collect();
                            for row in &rows {
                                assert_eq!(row.height_px, frame_height,
                                    "height-stable native {:?} row must match the opened frame metrics", row.role);
                                let info = state.window_infos.iter()
                                    .find(|info| info.window_id == entry.window_id).unwrap();
                                let published = match row.role {
                                    GlyphRowRole::ModeLine => info.mode_line_height,
                                    GlyphRowRole::HeaderLine => info.header_line_height,
                                    GlyphRowRole::TabLine => info.tab_line_height,
                                    _ => unreachable!(),
                                };
                                assert_eq!(published, row.height_px, "accepted chrome geometry");
                            }
                            if roles.iter().all(|role| rows.iter().any(|row| row.role == *role)) {
                                witness.set(true);
                            }
                        }
                    }
                    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                    let _ = display.activate(eval);
                }
            })
        });
        let res = eval
            .eval_str(
                r#"(progn
                     (redisplay t) (redisplay t)
                     (defvar c-ml 0)
                     (defvar c-hl 0)
                     (defvar c-tl 0)
                     (let ((out nil))
                       ;; 1. Default *scratch* mode-line (contains bold mode-line-buffer-id)
                       ;;    replaced by plain :eval mode-line: must evaluate once.
                       (setq c-ml 0)
                       (setq-default mode-line-format '((:eval (progn (setq c-ml (1+ c-ml)) "ML"))))
                       (force-mode-line-update t)
                       (redisplay t)
                       (push (list 'default-to-ml c-ml (length (window-list nil 'never))) out)

                       ;; 2. nil -> :eval for mode-line, header-line, tab-line: each once.
                       (setq-default mode-line-format nil header-line-format nil tab-line-format nil)
                       (redisplay t)
                       (setq c-ml 0 c-hl 0 c-tl 0)
                       (setq-default mode-line-format '((:eval (progn (setq c-ml (1+ c-ml)) "ML")))
                                     header-line-format '((:eval (progn (setq c-hl (1+ c-hl)) "HL")))
                                     tab-line-format '((:eval (progn (setq c-tl (1+ c-tl)) "TL"))))
                       (force-mode-line-update t)
                       (redisplay t)
                       (push (list 'nil-to-all c-ml c-hl c-tl) out)

                       ;; 3. Bold header/tab-line -> plain :eval: each once.
                       (setq-default header-line-format (propertize "BOLD" 'face 'bold)
                                     tab-line-format (propertize "BOLD" 'face 'bold))
                       (redisplay t)
                       (setq c-hl 0 c-tl 0)
                       (setq-default header-line-format '((:eval (progn (setq c-hl (1+ c-hl)) "HL")))
                                     tab-line-format '((:eval (progn (setq c-tl (1+ c-tl)) "TL"))))
                       (force-mode-line-update t)
                       (redisplay t)
                       (push (list 'bold-to-plain c-hl c-tl) out)

                       ;; 4. Idle redisplay: zero evaluations.
                       (setq c-ml 0 c-hl 0 c-tl 0)
                       (redisplay t)
                       (push (list 'idle c-ml c-hl c-tl) out)

                       ;; 5. Buffer edit: one evaluation each.
                       (setq c-ml 0 c-hl 0 c-tl 0)
                       (insert "x")
                       (redisplay t)
                       (push (list 'edit c-ml c-hl c-tl) out)

                       ;; 6. Split window (2 windows): two evaluations each.
                       (split-window)
                       (redisplay t)
                       (setq c-ml 0 c-hl 0 c-tl 0)
                       (force-mode-line-update t)
                       (redisplay t)
                       (push (list 'split c-ml c-hl c-tl (length (window-list nil 'never))) out)

                       (nreverse out)))"#,
            )
            .expect("eval");
        assert_eq!(
            print_value_with_eval(&eval, &res),
            "((default-to-ml 1 1) (nil-to-all 1 1 1) (bold-to-plain 1 1) (idle 0 0 0) (edit 1 1 1) (split 2 2 2 2))",
            "cosmic={cosmic}"
        );

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if cosmic {
            assert!(
                height_stable_witness.get(),
                "all three native chrome roles were witnessed"
            );
        }

        // Class audit: `frame-title-format` evaluates once per `sync_live_gui_frame_titles`.
        eval.eval_str(
            r#"(progn
                 (defvar c-ft 0)
                 (setq c-ft 0
                       frame-title-format '((:eval (progn (setq c-ft (1+ c-ft)) "FT")))))"#,
        )
        .expect("install frame-title-format");
        sync_live_gui_frame_titles(&mut eval);
        assert_eq!(
            eval.eval_str("c-ft").expect("c-ft").as_fixnum(),
            Some(1),
            "cosmic={cosmic}: frame-title-format must evaluate once per title sync"
        );
    }
}

// Guard: real growth and shrinkage may require repeated evaluation.
// GNU 31.1 xdisp.c:17926-17934 retries the frame when fonts_changed; the
// checked chrome-gnu-contract/findings.txt run observed 3/3/3. The pinned
// original-row diagnostic also observed the newly enabled Sans/0.9 tab shrink.
// Neither case establishes a universal count, so require >1, never exactly3.
#[cfg(target_os = "linux")]
#[test]
fn chrome_height_change_retries_real_layout_and_publishes_last_value() {
    use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphType};
    #[derive(Clone, Copy, Debug)]
    enum HeightChange {
        FormattedModeLineGrows,
        EnabledTabLineShrinks,
    }
    if chrome_test_in_pinned_catalog(
        "chrome_height_change_retries_real_layout_and_publishes_last_value",
    ) {
        return;
    }
    for change in [
        HeightChange::FormattedModeLineGrows,
        HeightChange::EnabledTabLineShrinks,
    ] {
        {
            let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"]).unwrap();
            eval.set_variable("noninteractive", Value::NIL);
            let _bootstrap = bootstrap_chrome_test(&mut eval);
            // Preserve the actual variable-pitch base that caused the original
            // nil-to-all retry. This is not a formatted string height override.
            eval.eval_str("(set-face-attribute 'tab-line nil :height 0.9)")
                .expect("ordinary smaller variable-pitch tab base");
            let frame_id = eval.frame_manager().selected_frame().unwrap().id;
            let window_id = eval.frame_manager().get(frame_id).unwrap().selected_window;
            let frame_height = eval.frame_manager().get(frame_id).unwrap().char_height;
            let frame_pixels = eval.frame_manager().get(frame_id).unwrap().font_pixel_size;
            eval.frame_manager_mut().get_mut(frame_id).unwrap().initial = false;
            super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
            let published = Rc::new(RefCell::new(None));
            let capture = published.clone();
            eval.install_frontend_redisplay(move |eval| {
                super::super::frame_layout::frontend_redisplay_outcome(eval, |eval| {
                    if let Some(display) = super::super::frame_layout::layout_frame_display_state(
                        eval,
                        frame_id,
                        super::super::frame_layout::FrameLayoutPurpose::Redisplay,
                    ) {
                        assert_chrome_fonts_are_pinned(&display);
                        *capture.borrow_mut() =
                            Some(display.activate(eval).expect("activate real chrome layout"));
                    }
                })
            });
            eval.eval_str("(progn (setq-default mode-line-format '(\"INIT\") header-line-format nil tab-line-format nil) (redisplay t))").unwrap();
            {
                let baseline = published.borrow();
                let rows = &baseline
                    .as_ref()
                    .expect("initial presentation")
                    .state()
                    .window_matrices
                    .iter()
                    .find(|entry| entry.window_id.get() == window_id.0 as i64)
                    .unwrap()
                    .matrix
                    .rows;
                assert_eq!(
                    rows.iter()
                        .find(|row| row.enabled && row.role == GlyphRowRole::ModeLine)
                        .unwrap()
                        .height_px,
                    frame_height,
                    "baseline uses the opened frame metrics"
                );
                assert!(
                    !rows
                        .iter()
                        .any(|row| row.enabled && row.role == GlyphRowRole::TabLine),
                    "the shrinking tab must be newly enabled"
                );
            }
            let (role, form) = match change {
                HeightChange::FormattedModeLineGrows => (
                    GlyphRowRole::ModeLine,
                    r#"(progn
                    (setq chrome-height-count 0 chrome-height-last nil)
                    (setq-default mode-line-format
                      '((:eval (progn
                         (setq chrome-height-count (1+ chrome-height-count))
                         (setq chrome-height-last (format "TALL:%d" chrome-height-count))
                         (propertize chrome-height-last 'face '(:height 2.0))))))
                    (force-mode-line-update t)
                    (redisplay t))"#,
                ),
                HeightChange::EnabledTabLineShrinks => (
                    GlyphRowRole::TabLine,
                    r#"(progn
                    (setq chrome-height-count 0 chrome-height-last nil)
                    (setq-default tab-line-format
                      '((:eval (progn
                         (setq chrome-height-count (1+ chrome-height-count))
                         (setq chrome-height-last (format "SMALL:%d" chrome-height-count))))))
                    (force-mode-line-update t)
                    (redisplay t))"#,
                ),
            };
            eval.eval_str(form).expect("real chrome height change");
            assert_eq!(
                super::super::frame_layout::last_layout_stats_for_test(&eval)
                    .exhaustion_snapshot_passes,
                0,
                "fixed height change must converge: {change:?}"
            );
            let count = eval
                .eval_str("chrome-height-count")
                .unwrap()
                .as_fixnum()
                .unwrap();
            assert!(
                count > 1,
                "real height discovery must retry; {change:?}, count={count}"
            );
            let last = eval.eval_str("chrome-height-last").unwrap();
            let snapshot = published.borrow();
            let state = snapshot
                .as_ref()
                .expect("activated changed presentation")
                .state();
            let row = state
                .window_matrices
                .iter()
                .find(|entry| entry.window_id.get() == window_id.0 as i64)
                .unwrap()
                .matrix
                .rows
                .iter()
                .find(|row| row.enabled && row.role == role)
                .unwrap();
            let text: String = row.glyphs[GlyphArea::Text.index()]
                .iter()
                .filter_map(|glyph| match &glyph.glyph_type {
                    GlyphType::Char { ch } => Some(ch.to_string()),
                    GlyphType::Composite { text } => Some(text.to_string()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                text.trim(),
                last.as_utf8_str().unwrap(),
                "accepted row must show last formatted value; {change:?}"
            );
            let info = state
                .window_infos
                .iter()
                .find(|info| info.window_id.get() == window_id.0 as i64)
                .expect("published window geometry");
            let published_height = match change {
                HeightChange::FormattedModeLineGrows => info.mode_line_height,
                HeightChange::EnabledTabLineShrinks => info.tab_line_height,
            };
            assert_eq!(
                published_height, row.height_px,
                "geometry and activated glyph row agree"
            );
            let glyph = row.glyphs[GlyphArea::Text.index()].iter()
                .find(|glyph| matches!(&glyph.glyph_type, GlyphType::Char { ch } if ch.is_ascii_alphabetic()))
                .expect("formatted row character");
            let face = state.faces.get(&glyph.face_id).expect("actual glyph face");
            let font = state
                .fonts
                .get(&face.default_resolved_font_id.expect("actual glyph font"))
                .expect("resolved pinned font");
            match change {
                HeightChange::FormattedModeLineGrows => {
                    assert!(
                        row.height_px > frame_height,
                        "formatted mode line must grow"
                    );
                    assert!(font.pixel_size > frame_pixels, "real larger row font");
                    assert_eq!(font.family, "DejaVu Sans Mono");
                }
                HeightChange::EnabledTabLineShrinks => {
                    assert!(
                        row.height_px < frame_height,
                        "new variable-pitch tab must shrink"
                    );
                    assert!(font.pixel_size < frame_pixels, "real smaller row font");
                    assert_eq!(font.family, "DejaVu Sans");
                }
            }
        }
    }
}

#[test]
fn publish_gui_frame_matches_gnu_title_call_sites_and_pass1_toolbar_order() {
    {
        let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
            .expect("cached bootstrap evaluator");
        eval.set_variable("noninteractive", Value::NIL);
        let _bootstrap = bootstrap_buffers(&mut eval, 800, 600, gui_display());
        let frame_id = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id;
        eval.frame_manager_mut().get_mut(frame_id).unwrap().initial = false;
        super::super::frame_layout::enable_cosmic_metrics_for_test(&eval);
        let comms = neomacs_display_runtime::thread_comm::ThreadComms::new();
        let frame_tx = comms.frame_tx.clone();
        eval.install_frontend_redisplay(move |ev| {
            super::super::frame_layout::frontend_redisplay_outcome(ev, |ev| {
                publish_gui_frame(ev, &frame_tx, None);
            })
        });

        // F2 + F1: un-warmed GUI frame with default tool-bar and scroll-bar ON.
        // GNU runs `prepare_menu_bars` -> `gui_consider_frame_title` (ft), then
        // `redisplay_window` -> `display_mode_lines` (ml) -> `update_frame_tool_bar`
        // (marks frame garbaged) -> `gui_consider_frame_title` (ft), then retries.
        let unwarmed = eval
            .eval_str(
                r#"(progn
                     (defvar f12-ev nil)
                     (setq f12-ev nil
                           mode-line-format '((:eval (progn (push 'ml f12-ev) "ML")))
                           frame-title-format '((:eval (progn (push 'ft f12-ev) "FT"))))
                     (let ((orig pre-redisplay-function))
                       (setq pre-redisplay-function
                             (lambda (w)
                               (push (list 'pre (if (consp w) 'list w)) f12-ev)
                               (when (functionp orig) (funcall orig w))))
                       (force-mode-line-update t)
                       (redisplay t)
                       (setq pre-redisplay-function orig))
                     (nreverse f12-ev))"#,
            )
            .expect("unwarmed eval");
        let expected_unwarmed = if cfg!(target_os = "linux") {
            "((pre t) ft ml ft (pre t) ft ml ft)"
        } else {
            "((pre t) ft ml ft)"
        };
        assert_eq!(
            print_value_with_eval(&eval, &unwarmed),
            expected_unwarmed,
            "un-warmed GUI frame must match GNU Pass-1 mode-line/toolbar/title order"
        );

        // F1: warmed GUI frame with bars off — verify Call site 1 (prepare_menu_bars)
        // and Call site 2 (redisplay_window for selected window when update_mode_line).
        let warmed = eval
            .eval_str(
                r#"(progn
                     (modify-frame-parameters nil '((tool-bar-lines . 0)
                                                    (menu-bar-lines . 0)
                                                    (vertical-scroll-bars . nil)))
                     (setq-default mode-line-format '((:eval (progn (push 'ml f12-ev) "ML"))))
                     (setq mode-line-format (default-value 'mode-line-format))
                     (redisplay t)
                     (redisplay t)
                     (let ((out nil))
                       ;; 1. Idle: zero ft, zero ml.
                       (setq f12-ev nil)
                       (redisplay t)
                       (push (list 'idle (nreverse f12-ev)) out)

                       ;; 2. Point move within the same row (no line/col numbers): zero ft, zero ml.
                       (goto-char (point-min))
                       (insert "hello world\nline two\nline three\n")
                       (goto-char 5)
                       (set-buffer-modified-p nil)
                       (redisplay t)
                       (setq f12-ev nil)
                       (backward-char 1)
                       (redisplay t)
                       (push (list 'point-move (nreverse f12-ev)) out)

                       ;; 3. First edit on unmodified single-window buffer:
                       ;;    Call site 1 skipped; layout updates mode-line (ml), then Call site 2 (ft).
                       (setq f12-ev nil)
                       (insert "a")
                       (redisplay t)
                       (push (list 'edit (nreverse f12-ev)) out)

                       ;; 4. (force-mode-line-update nil): Call site 1 (ft), ml, Call site 2 (ft).
                       (setq f12-ev nil)
                       (force-mode-line-update nil)
                       (redisplay t)
                       (push (list 'force-nil (nreverse f12-ev)) out)

                       ;; 5. (force-mode-line-update t): Call site 1 (ft), ml, Call site 2 (ft).
                       (setq f12-ev nil)
                       (force-mode-line-update t)
                       (redisplay t)
                       (push (list 'force-t (nreverse f12-ev)) out)

                       ;; 6. Split 2 windows + (force-mode-line-update t):
                       ;;    Call site 1 once (ft), two mode-lines, Call site 2 once (ft).
                       (split-window-right)
                       (let ((w2 (next-window)))
                         (set-window-buffer w2 (get-buffer-create "*f12-b2*"))
                         (redisplay t)
                         (setq f12-ev nil)
                         (force-mode-line-update t)
                         (redisplay t)
                         (push (list 'split-force-t
                                     (let ((n 0)) (dolist (x f12-ev) (when (eq x 'ft) (setq n (1+ n)))) n)
                                     (let ((n 0)) (dolist (x f12-ev) (when (eq x 'ml) (setq n (1+ n)))) n))
                               out)

                         ;; 7. Edit only the non-selected window's buffer:
                         ;;    zero ft, non-selected window updates ml.
                         (with-current-buffer "*f12-b2*"
                           (set-buffer-modified-p nil))
                         (redisplay t)
                         (setq f12-ev nil)
                         (with-current-buffer "*f12-b2*"
                           (insert "b"))
                         (redisplay t)
                         (push (list 'edit-other-buf (nreverse f12-ev)) out))

                       (nreverse out)))"#,
            )
            .expect("warmed eval");
        assert_eq!(
            print_value_with_eval(&eval, &warmed),
            "((idle nil) (point-move nil) (edit (ml ft)) (force-nil (ft ml ft)) (force-t (ft ml ft)) (split-force-t 2 2) (edit-other-buf (ml)))",
            "warmed GUI frame title call sites must match GNU"
        );
    }
}

#[test]
fn loaded_q_default_display_vars_fingerprint_as_cached() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("bootstrap -Q evaluator");
    let scratch_buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial *scratch* buffer");

    // Non-vacuous check: verify the dumped `-Q` Lisp runtime actually loaded
    // `characters.el`'s large display char-tables (`composition-function-table`
    // and `glyphless-char-display`) rather than testing empty defaults.
    let cft = eval
        .eval_str("(char-table-p composition-function-table)")
        .expect("check composition-function-table");
    assert!(
        cft.is_truthy(),
        "N4: loaded -Q runtime must have char-table composition-function-table"
    );
    let glyphless = eval
        .eval_str("(char-table-p glyphless-char-display)")
        .expect("check glyphless-char-display");
    assert!(
        glyphless.is_truthy(),
        "N4: loaded -Q runtime must have char-table glyphless-char-display"
    );

    // Every default `-Q` display variable on `*scratch*` must fingerprint as
    // `Cached(_)` (never silently failing closed to `Uncacheable`).
    let fp = eval.buffer_display_var_fingerprint(scratch_buf);
    assert!(
        matches!(fp, neovm_core::window::DisplayVarFingerprint::Cached(_)),
        "N4: default -Q *scratch* display vars must fingerprint as Cached, got {fp:?}"
    );
    assert_eq!(
        eval.buffer_display_var_fingerprint(scratch_buf),
        fp,
        "N4: repeated fingerprint of unchanged -Q *scratch* must compare equal"
    );
}

#[test]
fn f1_jit_inline_in_place_mutations_on_display_vars_seen_out_of_pass() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("bootstrap -Q evaluator");
    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial *scratch* buffer");

    // Compile three lexical-binding hot mutators covering JIT inline cons store
    // (`setcdr`), JIT inline vector store (`aset`), and JIT inline string store
    // (`aset`), with a trivial loop so they pass the profitability gate and
    // compile under `NEOVM_JIT_THRESHOLD=1`.
    eval.eval_str(
        "(eval
          '(progn
             (setq face-remapping-alist (list (list 'default '(:foreground \"red\"))))
             (setq buffer-display-table (make-char-table 'display-table))
             (aset buffer-display-table ?a (vector ?x))
             (setq wrap-prefix (copy-sequence \"ab\"))
             (defalias 'f1-jit-setcdr
               (byte-compile
                (lambda (cell val)
                  (let ((i 0))
                    (while (< i 1)
                      (setcdr cell val)
                      (setq i (1+ i)))))))
             (defalias 'f1-jit-aset-vec
               (byte-compile
                (lambda (vec ch)
                  (let ((i 0))
                    (while (< i 1)
                      (aset vec 0 ch)
                      (setq i (1+ i)))))))
             (defalias 'f1-jit-aset-str
               (byte-compile
                (lambda (s ch)
                  (let ((i 0))
                    (while (< i 1)
                      (aset s 0 ch)
                      (setq i (1+ i)))))))
             (let ((cell (car face-remapping-alist))
                   (vec (aref buffer-display-table ?a)))
               (dotimes (_ 5)
                 (f1-jit-setcdr cell '(:foreground \"red\"))
                 (f1-jit-aset-vec vec ?x)
                 (f1-jit-aset-str wrap-prefix ?a))))
          t)",
    )
    .expect("compile and warm JIT mutators");

    let cons_cell = eval
        .eval_str("(car face-remapping-alist)")
        .expect("grab cons cell");
    let green_val = eval
        .eval_str("'(:foreground \"green\")")
        .expect("pre-allocate green face spec");
    let glyph_vec = eval
        .eval_str("(aref buffer-display-table ?a)")
        .expect("grab glyph vector");
    let wrap_str = eval.eval_str("wrap-prefix").expect("grab wrap-prefix");

    // 1. JIT inline `setcdr` on `face-remapping-alist`.
    // Call via `apply` (not `eval_str`) so the Lisp reader does not allocate
    // or mutate conses between the two fingerprint queries and mask a missed
    // JIT inline store.
    let fp_cons_0 = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(fp_cons_0, fp_cons_0, "initial fingerprint must be Cached");
    eval.apply(Value::symbol("f1-jit-setcdr"), vec![cons_cell, green_val])
        .expect("JIT inline setcdr");
    let fp_cons_1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_cons_1, fp_cons_0,
        "F1: JIT inline setcdr on face-remapping-alist must be seen by buffer_display_var_fingerprint"
    );

    // 2. JIT inline vector `aset` on an inner glyph vector inside
    //    `buffer-display-table`.
    let fp_vec_0 = eval.buffer_display_var_fingerprint(buf);
    eval.apply(
        Value::symbol("f1-jit-aset-vec"),
        vec![glyph_vec, Value::fixnum(b'y' as i64)],
    )
    .expect("JIT inline vector aset");
    let fp_vec_1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_vec_1, fp_vec_0,
        "F1: JIT inline vector aset on buffer-display-table glyph vector must be seen by buffer_display_var_fingerprint"
    );

    // 3. JIT inline string `aset` on `wrap-prefix`.
    let fp_str_0 = eval.buffer_display_var_fingerprint(buf);
    eval.apply(
        Value::symbol("f1-jit-aset-str"),
        vec![wrap_str, Value::fixnum(b'z' as i64)],
    )
    .expect("JIT inline string aset");
    let fp_str_1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_str_1, fp_str_0,
        "F1: JIT inline string aset on wrap-prefix must be seen by buffer_display_var_fingerprint"
    );
}

#[test]
fn mapped_pdump_display_var_jit_inline_setcdr_invalidates_tier2_fingerprint() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("bootstrap -Q evaluator");
    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial *scratch* buffer");

    // Compile and warm a JIT `setcdr` helper so subsequent calls execute the
    // JIT inline cons-store barrier against a mapped pdump cons cell.
    #[cfg(all(feature = "jit", debug_assertions))]
    let inline_stores_before =
        neovm_core::emacs_core::eval::Context::jit_inline_heap_stores_emitted_for_test();
    eval.eval_str(
        "(eval
          '(progn
             (require 'bytecomp)
             (fset 'dvf-mapped-jit-setcdr
                   (byte-compile
                    (lambda (cell val)
                      (let ((i 0))
                        (while (< i 1)
                          (setcdr cell val)
                          (setq i (1+ i))))
                      val)))
             (let ((probe (cons 'a 'b)))
               (dotimes (_ 1100)
                 (dvf-mapped-jit-setcdr probe 'c))))
          t)",
    )
    .expect("compile and warm dvf-mapped-jit-setcdr");

    // Precondition 1: `dvf-mapped-jit-setcdr` was actually JIT-compiled and
    // emitted an inline cons store (not interpreter/bytecode fallback).
    #[cfg(feature = "jit")]
    assert!(
        eval.jit_function_compiled_for_test("dvf-mapped-jit-setcdr"),
        "precondition: dvf-mapped-jit-setcdr must be JIT-compiled"
    );
    #[cfg(all(feature = "jit", debug_assertions))]
    assert!(
        neovm_core::emacs_core::eval::Context::jit_inline_heap_stores_emitted_for_test()
            > inline_stores_before,
        "precondition: dvf-mapped-jit-setcdr must emit a JIT inline cons store"
    );

    // Precondition 2: `(car fringe-cursor-alist)` is a mapped pdump cons cell.
    let head_cell = eval
        .eval_str("(car fringe-cursor-alist)")
        .expect("grab mapped fringe-cursor-alist entry");
    assert!(
        eval.is_mapped_cons_value_for_test(head_cell),
        "precondition: (car fringe-cursor-alist) must be a mapped pdump cons cell"
    );

    // Precondition 3: the mapped cons graph folded into Tier 2's immutable
    // prefix with `recheck_len == 0` (and subsequent lookup hits Tier 2).
    let fp0 = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(
        eval.display_var_fingerprint_tier2_recheck_len_for_test(buf),
        Some(0),
        "precondition: pure mapped-cons display vars must fold into Tier 2 with recheck_len == 0"
    );
    let hits_before = eval.display_var_fingerprint_tier2_hits_for_test();
    assert_eq!(
        eval.buffer_display_var_fingerprint(buf),
        fp0,
        "warm Tier 2 lookup must match initial fingerprint"
    );
    assert_eq!(
        eval.display_var_fingerprint_tier2_hits_for_test(),
        hits_before + 1,
        "precondition: second lookup must hit Tier 2"
    );

    // 1. Mutate the mapped pdump cons cell with a symbol value via JIT setcdr.
    let slow_before_sym = neovm_value::tagged::gc::barrier_slow_calls_for_test();
    eval.apply(
        Value::symbol("dvf-mapped-jit-setcdr"),
        vec![head_cell, Value::symbol("hollow-rectangle")],
    )
    .expect("JIT inline setcdr (symbol) on mapped fringe-cursor-alist");
    assert!(
        neovm_value::tagged::gc::barrier_slow_calls_for_test() > slow_before_sym,
        "precondition: mapped cons JIT inline setcdr (symbol) must hit slow barrier path"
    );
    let fp1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp1, fp0,
        "JIT inline setcdr (symbol) on mapped pdump fringe-cursor-alist must invalidate Tier 2"
    );

    // 2. Mutate the same mapped pdump cons cell with a fixnum value (must STILL
    //    bypass the fixnum card-mark filter via the dump barrier window).
    let slow_before_fix = neovm_value::tagged::gc::barrier_slow_calls_for_test();
    eval.apply(
        Value::symbol("dvf-mapped-jit-setcdr"),
        vec![head_cell, Value::fixnum(42)],
    )
    .expect("JIT inline setcdr (fixnum) on mapped fringe-cursor-alist");
    assert!(
        neovm_value::tagged::gc::barrier_slow_calls_for_test() > slow_before_fix,
        "precondition: mapped cons JIT inline setcdr (fixnum) must hit slow barrier path"
    );
    let fp2 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp2, fp1,
        "JIT inline setcdr (fixnum) on mapped pdump fringe-cursor-alist must invalidate Tier 2"
    );
}

#[test]
fn neo_window_system_lisp_checks_cover_gui_faces_and_capabilities() {
    let mut eval = create_bootstrap_evaluator_cached_with_features(&["neomacs"])
        .expect("cached bootstrap evaluator");
    let buf_id = eval
        .buffer_manager_view_mut()
        .create_buffer("*neo-ws-check*");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("neo-ws-check", 800, 600, buf_id);
    eval.frame_manager_mut().select_frame(frame_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.set_parameter(Value::symbol("display-type"), Value::symbol("color"));
    }

    let tmp_dir = tempfile::tempdir().expect("tempdir for bitmap probe");
    std::fs::write(tmp_dir.path().join("probe.xbm"), "").expect("dummy bitmap");
    eval.set_variable(
        "neo-ws-test-bitmap-dir",
        Value::string(tmp_dir.path().to_string_lossy().as_ref()),
    );

    let form = r#"
        (progn
          (require 'cl-lib)
          (require 'cus-edit)
          (require 'icons)
          (require 'eww)
          (require 'select)
          (let* ((f (selected-frame))
                 (check-gui-face
                  (lambda (face)
                    (let* ((spec (get face 'face-defface-spec))
                           (matching (cl-find-if
                                      (lambda (entry)
                                        (and (listp (car entry))
                                             (assq 'type (car entry))
                                             (face-spec-set-match-display (car entry) f)))
                                      spec)))
                      (and matching (plist-get (cdr matching) :box) t))))
                 (check-mono-fallback
                  (lambda (face)
                    (let ((spec (get face 'face-defface-spec)))
                      (cl-every
                       (lambda (entry)
                         (let ((disp (car entry)))
                           (or (not (and (listp disp) (assq 'type disp)))
                               (and (memq 'neo (cdr (assq 'type disp))) t))))
                       spec))))
                 (widget-has-neo
                  (let* ((type-def (get 'custom-display 'widget-type))
                         (walk nil))
                    (setq walk
                          (lambda (node)
                            (cond
                             ((eq node 'neo) t)
                             ((consp node) (or (funcall walk (car node))
                                               (funcall walk (cdr node))))
                             (t nil))))
                    (funcall walk type-def)))
                 (mule-entry (cdr (assq 'set-terminal-coding-system set-coding-system-map)))
                 (mule-enable-form (plist-get (nthcdr 3 mule-entry) :enable))
                 (mule-enabled-neo (let ((initial-window-system 'neo))
                                     (eval mule-enable-form)))
                 (mule-enabled-tty (let ((initial-window-system nil))
                                     (eval mule-enable-form)))
                 (stipple-neo (let ((x-bitmap-file-path (list neo-ws-test-bitmap-dir)))
                                (and (cl-some (lambda (pair)
                                                (string-suffix-p "probe.xbm" (car pair)))
                                              (face-valid-attribute-values :stipple f))
                                     t)))
                 (probe-select
                  (lambda (sys req-override)
                    (let ((window-system 'neo)
                          (system-type sys)
                          (x-select-request-type req-override)
                          (gui-last-cut-in-clipboard nil)
                          (reqs nil))
                      (cl-letf (((symbol-function 'gui-get-selection)
                                 (lambda (_type data-type)
                                   (push data-type reqs)
                                   nil)))
                        (gui--selection-value-internal 'CLIPBOARD))
                      (nreverse reqs))))
                 (probe-yank-media
                  (lambda (sys)
                    (let ((window-system 'neo)
                          (system-type sys))
                      (makunbound 'yank-media-preferred-types)
                      (load "yank-media" nil t)
                      (and (cl-some (lambda (item)
                                      (and (functionp item)
                                           (funcall item '(x-special/gnome-copied-files))))
                                    yank-media-preferred-types)
                           t)))))
            (list
             (cons 'custom-button (and (funcall check-gui-face 'custom-button)
                                       (funcall check-mono-fallback 'custom-button)))
             (cons 'custom-button-mouse (and (funcall check-gui-face 'custom-button-mouse)
                                             (funcall check-mono-fallback 'custom-button-mouse)))
             (cons 'custom-button-pressed (and (funcall check-gui-face 'custom-button-pressed)
                                               (funcall check-mono-fallback 'custom-button-pressed)))
             (cons 'custom-face-edit-widget widget-has-neo)
             (cons 'icon-button (funcall check-gui-face 'icon-button))
             (cons 'eww-form-submit (funcall check-gui-face 'eww-form-submit))
             (cons 'eww-form-file (funcall check-gui-face 'eww-form-file))
             (cons 'eww-form-checkbox (funcall check-gui-face 'eww-form-checkbox))
             (cons 'eww-form-select (funcall check-gui-face 'eww-form-select))
             (cons 'mule-enabled-neo mule-enabled-neo)
             (cons 'mule-enabled-tty mule-enabled-tty)
             (cons 'stipple-neo stipple-neo)
             (cons 'select-linux (funcall probe-select 'gnu/linux nil))
             (cons 'select-linux-override (funcall probe-select 'gnu/linux 'UTF8_STRING))
             (cons 'select-darwin (funcall probe-select 'darwin nil))
             (cons 'select-windows (funcall probe-select 'windows-nt nil))
             (cons 'yank-media-linux (funcall probe-yank-media 'gnu/linux))
             (cons 'yank-media-darwin (funcall probe-yank-media 'darwin))
             (cons 'yank-media-windows (funcall probe-yank-media 'windows-nt)))))
        "#;

    let rendered = eval
        .eval_str(form)
        .map(|value| print_value_with_eval(&eval, &value))
        .unwrap_or_else(|err| format!("{err:?}"));

    assert_eq!(
        rendered,
        "((custom-button . t) (custom-button-mouse . t) (custom-button-pressed . t) (custom-face-edit-widget . t) (icon-button . t) (eww-form-submit . t) (eww-form-file . t) (eww-form-checkbox . t) (eww-form-select . t) (mule-enabled-neo) (mule-enabled-tty . t) (stipple-neo . t) (select-linux UTF8_STRING COMPOUND_TEXT STRING text/plain\\;charset=utf-8) (select-linux-override UTF8_STRING) (select-darwin UTF8_STRING COMPOUND_TEXT STRING text/plain\\;charset=utf-8) (select-windows STRING) (yank-media-linux . t) (yank-media-darwin) (yank-media-windows))"
    );
}

/// Issue #1057: a minibuffer read (`y-or-n-p`, `read-from-minibuffer`, ...)
/// started from `fontification-functions` during an outer redisplay must paint
/// its minibuffer prompt while waiting for input (via re-entrant frontend
/// redisplay + same-thread `EngineLease::Nested`), unwind the stale outer pass
/// via `top-level` once answered, and allow the next normal redisplay to paint
/// the buffer cleanly.
#[test]
fn minibuffer_read_from_fontification_paints_prompt_during_outer_redisplay() {
    let (mut eval, _buffer_id, frame_id, _window_id) = initialized_redisplay_test_frame(
        "issue-1057-fontify-minibuf",
        800,
        320,
        "(message \"hi\")\n(defun x () 1)\n",
        40,
    );
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));

    let tx = neovm_core::host_input::HostInputPublisher::install(&mut eval);
    eval.init_input_system();
    // Simulate running inside the interactive top-level command loop so
    // `read-from-minibuffer` enters a nested recursive edit (`catches_exit`).
    eval.command_loop_mut().recursive_depth = 1;

    // Bare unit evaluator does not load `minibuffer.el` / `simple.el`, so bind
    // minimal `command-execute`, `exit-minibuffer`, and `abort-recursive-edit`
    // in `minibuffer-local-map`.  Nor does it load `window.el`, whose
    // `record-window-buffer` GNU `read_minibuf` calls (minibuf.c:692).
    eval.eval_str(
        "(progn
           (fset 'record-window-buffer (lambda (&optional _window) nil))
           (fset 'command-execute (lambda (cmd &rest _rest) (funcall cmd)))
           (fset 'exit-minibuffer (lambda () (interactive) (throw 'exit nil)))
           (fset 'abort-recursive-edit (lambda () (interactive) (throw 'exit t)))
           (setq minibuffer-local-map (make-sparse-keymap))
           (define-key minibuffer-local-map \"\\r\" 'exit-minibuffer)
           (define-key minibuffer-local-map [return] 'exit-minibuffer)
           (define-key minibuffer-local-map \"\\C-g\" 'abort-recursive-edit))",
    )
    .expect("setup minibuffer-local-map");

    // Safety fallback so a regression never hangs this test indefinitely:
    // if the outer call hasn't completed within 2s, send C-g to abort.
    let fallback_tx = tx.clone();
    let test_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let test_done_for_fallback = std::sync::Arc::clone(&test_done);
    let prompt_painted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fallback_thread = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(2) {
            if test_done_for_fallback.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = fallback_tx.send(neovm_core::keyboard::InputEvent::KeyPress {
            key: neovm_core::keyboard::KeyEvent::char('\x07'),
            emacs_frame_id: frame_id.0,
        });
    });

    let painted_frames = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let painted_frames_cb = std::rc::Rc::clone(&painted_frames);
    let prompt_painted_cb = std::sync::Arc::clone(&prompt_painted);
    eval.install_frontend_redisplay(move |eval| {
        super::super::frame_layout::frontend_redisplay_outcome(eval, |eval| {
            if let Some(display) = super::super::frame_layout::layout_frame_display_state(
                eval,
                frame_id,
                super::super::frame_layout::FrameLayoutPurpose::Redisplay,
            ) {
                let mut all_rows = String::new();
                {
                    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphType};
                    for entry in &display.window_matrices {
                        for row in entry.matrix.rows.iter().filter(|row| row.enabled) {
                            let mut line = String::new();
                            for glyph in &row.glyphs[GlyphArea::Text.index()] {
                                match &glyph.glyph_type {
                                    GlyphType::Char { ch } => line.push(*ch),
                                    GlyphType::Composite { text } => line.push_str(text),
                                    _ => {}
                                }
                            }
                            if !line.trim().is_empty() {
                                all_rows.push_str(&format!(
                                    "[w={:?} {:?}] {}\n",
                                    entry.window_id, row.role, line
                                ));
                            }
                        }
                    }
                }
                let _ = display.activate(eval);
                if all_rows.contains("JIT-PROMPT ")
                    && !prompt_painted_cb.swap(true, std::sync::atomic::Ordering::AcqRel)
                {
                    // Only answer the prompt AFTER observing it painted!
                    let _ = tx.send(neovm_core::keyboard::InputEvent::KeyPress {
                        key: neovm_core::keyboard::KeyEvent::char('\r'),
                        emacs_frame_id: frame_id.0,
                    });
                }
                painted_frames_cb.borrow_mut().push(all_rows);
            }
        })
    });

    eval.eval_str(
        "(progn
           (defvar issue-1057-prompted nil)
           (setq fontification-functions
                 (list (lambda (_pos)
                         (if (null issue-1057-prompted)
                             (progn
                               (setq issue-1057-prompted t)
                               (put-text-property (point-min) (point-max) 'fontified t)
                               (read-from-minibuffer \"JIT-PROMPT \")))))))",
    )
    .expect("install fontification hook");
    eval.eval_str("(put-text-property (point-min) (point-max) 'fontified nil)")
        .expect("mark unfontified");

    // Outer redisplay triggers fontification -> nested minibuffer -> nested
    // paint of "JIT-PROMPT " -> RET exits minibuffer -> dsafe__call aborts the
    // stale outer pass via `(throw 'top-level nil)`.
    let outer_outcome = eval
        .eval_str("(catch 'top-level (redisplay t) 'finished)")
        .expect("catch top-level abort from dsafe__call");
    test_done.store(true, std::sync::atomic::Ordering::Release);
    let _ = fallback_thread.join();

    // Redisplay mutes the hook's errors and logs them in *Messages*.
    let messages = eval
        .eval_str("(save-current-buffer (set-buffer \"*Messages*\") (buffer-string))")
        .map(|value| print_value_with_eval(&eval, &value));
    assert!(
        prompt_painted.load(std::sync::atomic::Ordering::Acquire),
        "nested minibuffer prompt must be painted BEFORE waiting input is answered; painted frames: {:?}; messages: {messages:?}",
        painted_frames.borrow()
    );
    assert!(
        outer_outcome.is_nil(),
        "dsafe__call must abort stale outer pass via (throw 'top-level nil) after nested redisplay, got: {}",
        print_value_with_eval(&eval, &outer_outcome)
    );

    // Follow-up normal (non-forced) redisplay paints the fontified buffer cleanly.
    let count_before_followup = painted_frames.borrow().len();
    eval.eval_str("(redisplay)").expect("follow-up redisplay");
    let frames = painted_frames.borrow();
    assert!(
        frames.len() > count_before_followup,
        "follow-up non-forced redisplay must paint the buffer after top-level unwind"
    );
    let last_frame = frames.last().expect("follow-up painted frame");
    assert!(
        last_frame.contains("(defun x () 1)"),
        "follow-up painted frame must contain buffer body, got: {last_frame:?}"
    );
    assert!(
        !last_frame.contains("JIT-PROMPT "),
        "follow-up painted frame must have cleared the exited minibuffer prompt, got: {last_frame:?}"
    );
}

#[test]
fn disconnected_render_channel_ignores_teardown_and_highlight_refreshes() {
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let shared = shared_primary_window_size(800, 600);
    let mut host = PrimaryWindowDisplayHost {
        frame_opacity: Default::default(),
        resources: Default::default(),
        system_fonts: Default::default(),
        font_entities: Default::default(),
        tooltip_client: Default::default(),
        cmd_tx: cmd_tx.clone(),
        render_waker: None,
        font_sizing: FontSizing::gnu_x11_fallback(),
        primary_frame: PrimaryFrame::Adopted(FrameId(0x100000001)),
        gui_startup: None,
        native_window_ids: Default::default(),
        frame_monitors: Default::default(),
        x11_backend: false,
        last_window_titles: Mutex::new(std::collections::HashMap::new()),
        last_geometry_hints: Mutex::new(std::collections::HashMap::new()),
        display_identity: None,
        font_metrics: None,
        primary_window_size: Arc::clone(&shared),
        image_catalog: test_image_catalog(&cmd_tx, Arc::new(ImageRenderState::default())),
        video: Default::default(),
        resolved_webkits: Mutex::new(std::collections::HashMap::new()),
        resolved_surfaces: Mutex::new(super::super::ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::new(SharedRenderCapabilities::default()),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state: super::super::TerminalHostState::new(new_shared_terminals()),
        platform: Default::default(),
    };

    // Simulate render loop exiting (e.g., Wayland compositor disconnect).
    drop(cmd_rx);

    // Issue #1440: teardown and passive highlight/focus-redirect refreshes must
    // succeed once the render thread has exited so `delete-frame` and
    // `kill-emacs` are never aborted by a disconnected channel error.
    neovm_core::emacs_core::DisplayHost::set_gui_frame_focus_redirects(
        &mut host,
        vec![(FrameId(0x100000001), None)],
    )
    .expect("focus-redirect highlight refresh must ignore disconnected render channel");
    neovm_core::emacs_core::DisplayHost::retire_gui_frame_alpha(&mut host, FrameId(0x100000001))
        .expect("retire alpha must ignore disconnected render channel");
    neovm_core::emacs_core::DisplayHost::remove_gui_child_frame(&mut host, FrameId(0x100000002))
        .expect("remove child frame must ignore disconnected render channel");
    neovm_core::emacs_core::DisplayHost::destroy_gui_frame(&mut host, FrameId(0x100000001))
        .expect("destroy GUI frame must ignore disconnected render channel");
    neovm_core::emacs_core::DisplayHost::hide_popup_menu(
        &mut host,
        neomacs_display_protocol::menu::MenuToken::fresh(),
    )
    .expect("hide popup menu must ignore disconnected render channel");

    // Commands that require a live renderer to materialize new window state
    // still report the disconnected channel error.
    let err = neovm_core::emacs_core::DisplayHost::set_gui_frame_position(
        &mut host,
        FrameId(0x100000003),
        neomacs_display_protocol::WindowPlacement::at(10, 20),
    )
    .expect_err("live window mutation must still fail on disconnected render channel");
    assert!(
        err.contains("disconnected"),
        "expected disconnected channel error, got: {err}"
    );
}

#[test]
fn late_gui_connection_handle_propagates_cancelled_gpu_startup_to_process_exit() {
    use neomacs_display_runtime::render_thread::{
        RenderLoopError, RenderLoopExit, StartupInterrupt,
    };

    let clean = super::super::LateGuiConnectionHandle::default();
    clean.record_render_loop_result(&Ok(RenderLoopExit::Finished));
    assert_eq!(
        clean.shutdown_and_join(),
        super::super::ProcessExitDisposition::Normal
    );

    let cancelled = super::super::LateGuiConnectionHandle::default();
    cancelled.record_render_loop_result(&Ok(RenderLoopExit::GpuStartupCancelled));
    assert_eq!(
        cancelled.shutdown_and_join(),
        super::super::ProcessExitDisposition::BypassForeignFinalizers
    );

    let prep_cancelled = super::super::LateGuiConnectionHandle::default();
    prep_cancelled.record_render_loop_result(&Err(RenderLoopError::Preparation {
        detail: "init failed".to_owned(),
        gpu_cancelled: true,
    }));
    assert_eq!(
        prep_cancelled.shutdown_and_join(),
        super::super::ProcessExitDisposition::BypassForeignFinalizers
    );

    let interrupted = super::super::LateGuiConnectionHandle::default();
    interrupted.record_render_loop_result(&Err(RenderLoopError::StartupInterrupted(
        StartupInterrupt::Closed {
            detail: "display closed".to_owned(),
        },
    )));
    assert_eq!(
        interrupted.shutdown_and_join(),
        super::super::ProcessExitDisposition::BypassForeignFinalizers
    );
}

#[test]
fn late_gui_connection_handle_worker_shutdown_waits_for_result_and_times_out_to_bypass() {
    use neomacs_display_runtime::render_thread::RenderLoopExit;
    use neomacs_display_runtime::thread_comm::{LifecycleCommand, RenderCommand};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    // 1. Live worker receives Shutdown + wake, records GpuStartupCancelled, and exits cleanly.
    let handle = super::super::LateGuiConnectionHandle::default();
    let handle_worker = handle.clone();
    let (cmd_tx, cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let render_state = Arc::new(ImageRenderState::default());
    let render_state_worker = render_state.clone();
    let woke = Arc::new(AtomicBool::new(false));
    let woke_cb = Arc::clone(&woke);
    let render_waker = super::super::GuiEventLoopWaker::from_test_callback(Arc::new(move || {
        woke_cb.store(true, Ordering::Release);
    }));
    let render_thread = super::super::BoundedWorkerHandle::spawn("test-late-gui-ok", move || {
        let cmd = cmd_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker must receive Shutdown command");
        assert!(matches!(
            cmd,
            RenderCommand::Lifecycle(LifecycleCommand::Shutdown)
        ));
        assert!(
            render_state_worker.shutdown_requested(),
            "atomic shutdown flag must be set before waking worker"
        );
        handle_worker.record_render_loop_result(&Ok(RenderLoopExit::GpuStartupCancelled));
    })
    .expect("spawn worker");
    handle.install(super::super::ActiveLateGuiConnection {
        cmd_tx,
        render_waker,
        render_state,
        render_thread,
    });
    assert_eq!(
        handle.shutdown_and_join_with_timeout(Duration::from_secs(2)),
        super::super::ProcessExitDisposition::BypassForeignFinalizers
    );
    assert!(
        woke.load(Ordering::Acquire),
        "shutdown must wake render loop"
    );

    // 2. Stalled worker exceeds bounded join timeout -> latches BypassForeignFinalizers.
    let stalled = super::super::LateGuiConnectionHandle::default();
    let (cmd_tx, _cmd_rx) = neomacs_display_runtime::thread_comm::RenderCommandSender::unbounded();
    let render_state = Arc::new(ImageRenderState::default());
    let render_waker = super::super::GuiEventLoopWaker::from_test_callback(Arc::new(|| {}));
    let (unblock_tx, unblock_rx) = std::sync::mpsc::channel::<()>();
    let render_thread =
        super::super::BoundedWorkerHandle::spawn("test-late-gui-stalled", move || {
            let _ = unblock_rx.recv_timeout(Duration::from_secs(5));
        })
        .expect("spawn stalled worker");
    stalled.install(super::super::ActiveLateGuiConnection {
        cmd_tx,
        render_waker,
        render_state,
        render_thread,
    });
    assert_eq!(
        stalled.shutdown_and_join_with_timeout(Duration::from_millis(30)),
        super::super::ProcessExitDisposition::BypassForeignFinalizers
    );
    let _ = unblock_tx.send(());
}
