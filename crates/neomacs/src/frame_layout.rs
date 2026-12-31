//! Frame layout tree construction and redisplay callback, shared by both the
//! GUI and TTY frontends.
//!
//! This module used to provide the `tty-child-frames` feature on live-TTY
//! startup.  It does not any more: `features` is decided in exactly one place,
//! `crates/neovm-core/src/emacs_core/system/platform/c_features/mod.rs`, the way GNU decides it with one
//! `#ifdef` per feature.  Ledger 197.
//!
//! Mirrors the TTY child-frame compositing in GNU `src/dispnew.c`
//! (`combine_updates_for_frame`) and the redisplay callback wiring that
//! normally lives in `src/xdisp.c` / `src/dispnew.c`.

use neomacs_display_protocol::SealedFramePresentation;
use neomacs_display_protocol::glyph_matrix::FrameDisplayState;
use neomacs_display_runtime::backend::tty::rif::TtyRif;
use neomacs_display_runtime::redisplay::RedisplayRuntime;
pub use neomacs_display_runtime::redisplay::{FrameLayoutPurpose, PreparedFrameDisplay};
use neomacs_display_runtime::tty_input::{
    TerminalCellSize, TerminalColumns, TerminalRows, TerminalSizeQuery,
};
use neovm_core::emacs_core::eval::Context;
use neovm_core::window::DisplayFrameManagerExt;
use neovm_core::window::{FrameId, RenderFrameScope, RenderFrameVisibility};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::StartupOptions;
use super::tty_init;

/// One typed downcast site for the World-owned display authority.
///
/// The World stores a type-erased `Rc<dyn Any>` so this crate (which is above
/// `neovm-eval`) can install its `RedisplayRuntime`. A missing authority or a
/// mismatched concrete type is an internal invariant violation: log it and
/// fail the debug build, never silently skip redisplay.
fn display_runtime(evaluator: &Context) -> Option<std::rc::Rc<RedisplayRuntime>> {
    let Some(handle) = evaluator.display_authority() else {
        tracing::error!("display authority is not installed");
        debug_assert!(false, "display callbacks require an installed authority");
        return None;
    };
    match handle.downcast::<RedisplayRuntime>() {
        Ok(runtime) => Some(runtime),
        Err(_) => {
            tracing::error!("display authority has a foreign concrete type");
            debug_assert!(false, "the authority type is fixed by the install site");
            None
        }
    }
}

/// Install the frontend runtime on first use, replacing the old TLS
/// lazy-initialization point. Main's display startup calls this through
/// `configure_gui_runtime`; test/daemon paths that install callbacks directly
/// reach it here.
fn ensure_display_runtime(evaluator: &Context) {
    if evaluator.display_authority().is_some() {
        return;
    }
    let authority: std::rc::Rc<dyn neovm_core::emacs_core::eval::DisplayAuthority> =
        std::rc::Rc::new(RedisplayRuntime::new_without_font_metrics());
    match evaluator.install_display_authority(authority) {
        Ok(()) | Err(neovm_core::emacs_core::eval::DisplayAuthorityError::AlreadyInstalled) => {}
        Err(error) => {
            tracing::error!(?error, "display authority install failed");
            debug_assert!(false, "the display authority install is unconditional");
        }
    }
}

fn with_display_runtime<R>(
    evaluator: &Context,
    use_runtime: impl FnOnce(&RedisplayRuntime) -> R,
) -> Option<R> {
    display_runtime(evaluator).map(|runtime| use_runtime(&runtime))
}

/// Run an out-of-pass GNU `update_menu_bar`/`update_tool_bar` collection (the
/// GUI publish path) against the World's retained bar items, the same caches
/// the layout pass uses, so neither side re-runs item Lisp the other already
/// evaluated. Without an installed authority the collection runs uncached.
pub(super) fn collect_with_bar_item_caches<R>(
    evaluator: &mut Context,
    collect: impl FnOnce(&mut Context, &mut neomacs_layout_engine::gui_chrome::BarItemCaches) -> R,
) -> R {
    ensure_display_runtime(evaluator);
    match display_runtime(evaluator) {
        Some(runtime) => runtime.with_bar_item_caches(|caches| collect(evaluator, caches)),
        None => {
            let mut caches = neomacs_layout_engine::gui_chrome::BarItemCaches::default();
            collect(evaluator, &mut caches)
        }
    }
}

/// Configure the direct GUI owner without exposing its native runtime slot.
#[inline(always)]
pub(super) fn configure_gui_runtime(
    evaluator: &Context,
    font_sizing: super::FontSizing,
    identity: Option<neomacs_display_protocol::GraphicalDisplayIdentity>,
) {
    ensure_display_runtime(evaluator);
    let Some(runtime) = display_runtime(evaluator) else {
        return;
    };
    if let Some(identity) = identity {
        runtime.set_display_identity(identity);
    }
    runtime.enable_cosmic_metrics();
    runtime.set_font_sizing(font_sizing);
}

/// Resolve native preview work inside the frontend effect owner.
#[inline(always)]
pub(super) fn resolved_scroll_preview(
    evaluator: &Context,
    frame: FrameId,
    window: neovm_core::window::WindowId,
    inputs: Vec<neomacs_display_protocol::input_progress::InputReceipt>,
) -> Option<neomacs_display_protocol::scroll_coverage::ResolvedScrollIntent> {
    with_display_runtime(evaluator, |runtime| {
        runtime.resolved_scroll_preview(evaluator, frame, window, inputs)
    })
    .flatten()
}

/// Install the GUI frontend's bounded display idle-maintenance hook.
///
/// This is the sole owner of `Context::display_idle_maintenance_fn`: TTY and
/// batch sessions leave it unset so periodic GUI service does not engage there.
/// Render-command delivery stays inside the declared GUI effect owner
/// (`main.rs::run_gui_evaluator_worker`), passed here as a delivery callback
/// so `frame_layout.rs` remains purely a layout/font owner.
pub(super) fn install_gui_display_idle_maintenance(
    evaluator: &mut Context,
    deliver: impl Fn(
        neomacs_display_protocol::scroll_coverage::AuxiliaryScrollCoverage,
    ) -> neomacs_display_runtime::redisplay::AuxiliaryCoverageDelivery
    + 'static,
) {
    evaluator.display_idle_maintenance_fn = Some(Box::new(move |eval| {
        with_display_runtime(eval, |runtime| {
            runtime.maintain_scroll_coverage_with_delivery(eval, &deliver)
        })
        .unwrap_or_default()
    }));
}

#[cfg(test)]
pub(super) fn enable_cosmic_metrics_for_test(evaluator: &Context) {
    ensure_display_runtime(evaluator);
    let _ = with_display_runtime(evaluator, |runtime| runtime.enable_cosmic_metrics());
}

#[cfg(test)]
pub(super) fn disable_cosmic_metrics_for_test(evaluator: &Context) {
    ensure_display_runtime(evaluator);
    let _ = with_display_runtime(evaluator, |runtime| runtime.disable_cosmic_metrics());
}

#[cfg(test)]
pub(super) fn last_layout_stats_for_test(
    evaluator: &Context,
) -> neomacs_layout_engine::incremental_layout::LayoutStats {
    ensure_display_runtime(evaluator);
    with_display_runtime(evaluator, |runtime| runtime.last_layout_stats()).unwrap_or_default()
}

// ── Layout helpers ────────────────────────────────────────────────────────

pub(crate) fn current_layout_frame_id(evaluator: &Context) -> Option<FrameId> {
    evaluator
        .frame_manager()
        .selected_frame()
        .map(|frame| frame.id)
}

pub fn layout_frame_display_state(
    evaluator: &mut Context,
    frame_id: FrameId,
    purpose: FrameLayoutPurpose,
) -> Option<PreparedFrameDisplay> {
    ensure_display_runtime(evaluator);
    let runtime = display_runtime(evaluator)?;
    runtime.prepare_frame(evaluator, frame_id, purpose)
}

/// Lay out the frames a snapshot request covers — freshest state, on
/// demand — preserving the canonical parent-relative placement published by
/// layout. Shared by the TTY and GUI frontends (both use the World's one
/// display authority).
pub fn collect_snapshot_states(
    evaluator: &mut Context,
    target: &neovm_core::emacs_core::xdisp::SnapshotTarget,
) -> Result<Vec<FrameDisplayState>, String> {
    use neovm_core::emacs_core::xdisp::SnapshotTarget;

    let selected =
        current_layout_frame_id(evaluator).ok_or_else(|| "no selected frame".to_string())?;
    let tree = evaluator
        .frame_manager()
        .render_frame_forest(
            RenderFrameScope::TreeContaining(selected),
            RenderFrameVisibility::VisibleOnly,
        )
        .into_iter()
        .next()
        .ok_or_else(|| "no render frame tree for the selected frame".to_string())?;

    let mut states = Vec::new();
    for node in tree.frames_bottom_to_top {
        let keep = match target {
            SnapshotTarget::All => true,
            SnapshotTarget::Selected => node.frame_id == selected,
            SnapshotTarget::Frame(id) => node.frame_id.0 == *id,
        };
        if !keep {
            continue;
        }
        let prepared =
            layout_frame_display_state(evaluator, node.frame_id, FrameLayoutPurpose::Snapshot);
        if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending() {
            // This callback carries String errors. Keep the original Flow in
            // Context for run_frame_snapshot to return after reinstalling it.
            return Err("frame snapshot: mode-line evaluation exited nonlocally".to_string());
        }
        let Some(prepared) = prepared else {
            continue;
        };
        states.push(prepared.discard(evaluator));
    }

    // A live frame outside the selected frame's tree (another top-level
    // frame): lay it out directly with its canonical root placement.
    if states.is_empty()
        && let SnapshotTarget::Frame(id) = target
    {
        let prepared =
            layout_frame_display_state(evaluator, FrameId(*id), FrameLayoutPurpose::Snapshot);
        if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending() {
            // The core drains the Context-owned Flow after this callback.
            return Err("frame snapshot: mode-line evaluation exited nonlocally".to_string());
        }
        if let Some(prepared) = prepared {
            states.push(prepared.discard(evaluator));
        }
    }

    if states.is_empty() {
        return Err("frame snapshot: no frame produced display state".to_string());
    }
    Ok(states)
}

/// JSON envelope of a snapshot: `{"frames":[FrameDisplayState...]}` — the
/// array form is uniform for one frame or many, and the wrapper leaves room
/// for future metadata without a schema break.
#[derive(serde::Serialize)]
struct SnapshotDoc<'a> {
    frames: &'a [FrameDisplayState],
}

/// Geometry-only diagnostics borrow the protocol's authoritative window data.
/// Serializing the whole state can repeat large in-memory font assets in the
/// resolved font tables and off-screen coverage (notably CoreText fonts).
#[derive(serde::Serialize)]
struct SnapshotGeometryFrame<'a> {
    presentation_id: &'a neomacs_display_protocol::frame_chrome::PresentationId,
    frame_cols: usize,
    frame_rows: usize,
    frame_pixel_width: f32,
    frame_pixel_height: f32,
    window_infos: &'a [neomacs_display_protocol::frame_glyphs::WindowInfo],
}

#[derive(serde::Serialize)]
struct SnapshotGeometryDoc<'a> {
    frames: Vec<SnapshotGeometryFrame<'a>>,
}

/// Run one frontend redisplay and report what it did (C4b-redisplay R4): a
/// pass refused because another owner's pass or query held the engine is
/// `Busy`, so the reader does not record a frame that never reached the
/// screen; a pending mode-line non-local exit is `Aborted`.
pub(crate) fn frontend_redisplay_outcome(
    evaluator: &mut Context,
    paint: impl FnOnce(&mut Context),
) -> neovm_core::emacs_core::eval::RedisplayOutcome {
    use neovm_core::emacs_core::eval::RedisplayOutcome;
    let Some(runtime) = display_runtime(evaluator) else {
        paint(evaluator);
        return if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending()
        {
            RedisplayOutcome::Aborted
        } else {
            RedisplayOutcome::Painted
        };
    };
    let watch = runtime.begin_busy_watch();
    paint(evaluator);
    if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending() {
        return RedisplayOutcome::Aborted;
    }
    if watch.saw_refusal() {
        RedisplayOutcome::Busy
    } else {
        RedisplayOutcome::Painted
    }
}

/// The terminal runtime (capabilities, colour cells, `tty-color-desc`) is
/// per OS thread and configured only on the thread that installed the TTY
/// display (main's). A pass on another owner's thread would realize faces
/// against an unconfigured terminal and write them into the World face table
/// (C4b-redisplay R4 review S1). Until that runtime is reached through the
/// World, such a pass reports Busy and main's next redisplay paints.
pub(crate) fn tty_pass_off_display_thread(display_thread: std::thread::ThreadId) -> bool {
    std::thread::current().id() != display_thread
}

/// [`tty_pass_off_display_thread`] for one frame: a terminal (no window
/// system) frame reached from another owner's thread. The layout-query and
/// mini-preparation seams realize faces for the frame they lay out, so they
/// refuse the same way the redisplay seam does (R4 review SF1).
pub(crate) fn tty_frame_off_display_thread(
    evaluator: &Context,
    frame_id: FrameId,
    display_thread: std::thread::ThreadId,
) -> bool {
    tty_pass_off_display_thread(display_thread)
        && evaluator
            .frame_manager()
            .get(frame_id)
            .is_some_and(|frame| frame.effective_window_system().is_none())
}

/// Install the `neomacs--frame-snapshot` hook (`Context::frame_snapshot_fn`).
///
/// Called by both frontends right where they install `redisplay_fn`; batch
/// mode installs nothing, so the subr signals "no display attached" there.
pub fn install_frame_snapshot_fn(evaluator: &mut Context) {
    ensure_display_runtime(evaluator);
    let display_thread = std::thread::current().id();
    evaluator.install_frontend_redisplay_prepare(move |eval, request| {
        if tty_frame_off_display_thread(eval, request.frame, display_thread) {
            // Keep the committed geometry; main's own pass sizes it.
            return RedisplayRuntime::retain_committed_minibuffer_geometry();
        }
        let Some(runtime) = display_runtime(eval) else {
            return Err(neovm_core::emacs_core::error::signal(
                "error",
                vec![neovm_core::emacs_core::value::Value::string(
                    "neovm internal error: display authority not installed",
                )],
            ));
        };
        runtime.prepare_minibuffer_geometry(eval, request)
    });
    use neovm_core::emacs_core::xdisp::SnapshotFormat;

    evaluator.frame_snapshot_fn = Some(Box::new(|eval, request| {
        if matches!(request.format, SnapshotFormat::DisplayDebug) {
            return capture_display_debug_bundle_json(eval, &request.target);
        }
        let states = collect_snapshot_states(eval, &request.target)?;
        Ok(match request.format {
            SnapshotFormat::Json => {
                neomacs_display_protocol::font::serialize_diagnostic_json(&SnapshotDoc {
                    frames: &states,
                })
                .map_err(|error| format!("frame snapshot JSON serialization failed: {error}"))?
            }
            SnapshotFormat::JsonGeometry => {
                let frames = states
                    .iter()
                    .map(|state| SnapshotGeometryFrame {
                        presentation_id: &state.presentation_id,
                        frame_cols: state.frame_cols,
                        frame_rows: state.frame_rows,
                        frame_pixel_width: state.frame_pixel_width,
                        frame_pixel_height: state.frame_pixel_height,
                        window_infos: &state.window_infos,
                    })
                    .collect();
                serde_json::to_string(&SnapshotGeometryDoc { frames })
                    .map_err(|error| format!("frame geometry JSON serialization failed: {error}"))?
            }
            SnapshotFormat::Text => states
                .iter()
                .map(|state| state.render_text())
                .collect::<Vec<_>>()
                .join("\n"),
            SnapshotFormat::TextFaces => states
                .iter()
                .map(|state| state.render_text_faces())
                .collect::<Vec<_>>()
                .join("\n"),
            SnapshotFormat::DisplayDebug => unreachable!("handled before layout"),
        })
    }));
}

#[derive(serde::Serialize)]
struct DisplayDebugFrameSnapshotSection<'a> {
    geometry: SnapshotGeometryDoc<'a>,
    text: Vec<String>,
}

/// Top-level JSON bundle written by `M-x neomacs-dump-display-state` /
/// `neomacs--frame-snapshot`'s `'display-debug` format.
///
/// Consumes `neomacs::cursor_geometry` lines and the existing `frame-snapshot`
/// geometry/text projection verbatim without re-deriving cursor fields, and
/// pairs them with the render thread's last-presented state (blink, visibility,
/// inverse-video, retained_static vs full_render, scale/surface, animation,
/// input-scroll) keyed by `presentation_id`.
#[derive(serde::Serialize)]
struct DisplayDebugBundle<'a> {
    schema_version: u32,
    capture_unix_ms: u64,
    version: neomacs_display_protocol::DisplayDebugVersion,
    selected_frame_id: Option<u64>,
    last_interaction_presentation: u64,
    last_presented: Vec<neomacs_display_protocol::PresentedFrameDebugSnapshot>,
    render_capture_error: Option<String>,
    cursor_geometry_capture_enabled: bool,
    cursor_geometry_log: Vec<String>,
    frame_snapshot: Option<DisplayDebugFrameSnapshotSection<'a>>,
    frame_snapshot_error: Option<String>,
    diagnostics_flags: neomacs_display_protocol::DisplayDebugFlags,
}

fn capture_display_debug_bundle_json(
    eval: &mut Context,
    target: &neovm_core::emacs_core::xdisp::SnapshotTarget,
) -> Result<String, String> {
    // 1. Capture the render thread's unhealed last-presented state and the
    //    evaluator's pre-snapshot `last_interaction_presentation` FIRST, before
    //    `collect_snapshot_states` allocates and discards a snapshot
    //    `PresentationId` (which advances `last_interaction_presentation()`
    //    without sending a frame to the render thread).
    let selected_frame_id = eval.frame_manager().selected_frame().map(|f| f.id.0);
    let last_interaction_presentation = eval.last_interaction_presentation();
    let (last_presented, render_capture_error) = match eval.local_display_host_ref() {
        Some(host) => match host.capture_display_debug_state() {
            Ok(raw_json) => match serde_json::from_str::<
                Vec<neomacs_display_protocol::PresentedFrameDebugSnapshot>,
            >(&raw_json)
            {
                Ok(frames) => (frames, None),
                Err(error) => (
                    Vec::new(),
                    Some(format!("failed to decode render debug state: {error}")),
                ),
            },
            Err(error) => (Vec::new(), Some(error)),
        },
        None => (
            Vec::new(),
            Some("no display host attached to capture render-thread state".to_string()),
        ),
    };

    // 2. Arm in-process `neomacs::cursor_geometry` capture (bounded 64-line
    //    ring). Capture intentionally remains armed after this dump because
    //    successive dumps need multi-frame cursor-geometry history; the
    //    user-facing command reports this in the echo area. Unless `RUST_LOG`
    //    pre-armed capture at startup, this first invocation has no prior
    //    frame events in the ring and only enables capture for subsequent
    //    frames (plus any snapshot-pass event below).
    neovm_core::logging::set_cursor_geometry_capture(true);

    // 3. Reuse the existing `frame-snapshot` layout projection (does not push
    //    to the render thread).
    let (snapshot_states, frame_snapshot_error) = match collect_snapshot_states(eval, target) {
        Ok(states) => (Some(states), None),
        Err(error) => (None, Some(error)),
    };
    let frame_snapshot = snapshot_states.as_ref().map(|states| {
        let geometry = SnapshotGeometryDoc {
            frames: states
                .iter()
                .map(|state| SnapshotGeometryFrame {
                    presentation_id: &state.presentation_id,
                    frame_cols: state.frame_cols,
                    frame_rows: state.frame_rows,
                    frame_pixel_width: state.frame_pixel_width,
                    frame_pixel_height: state.frame_pixel_height,
                    window_infos: &state.window_infos,
                })
                .collect(),
        };
        let text = states.iter().map(|state| state.render_text()).collect();
        DisplayDebugFrameSnapshotSection { geometry, text }
    });

    // 4. Snapshot the verbatim `neomacs::cursor_geometry` lines collected by
    //    the tracing layer (both pre-existing `RUST_LOG` lines and any emitted
    //    by the snapshot pass above).
    let cursor_geometry_log = neovm_core::logging::snapshot_cursor_geometry_lines();
    let cursor_geometry_capture_enabled = neovm_core::logging::cursor_geometry_capture_enabled();

    let window_system = eval
        .frame_manager()
        .selected_frame()
        .and_then(|f| f.window_system)
        .map(|ws| neovm_core::emacs_core::print::format_value_for_diagnostic(&ws))
        .unwrap_or_else(|| "none".to_string());
    let capture_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let diagnostics_flags = neomacs_display_protocol::DisplayDebugFlags::compute(
        selected_frame_id,
        last_interaction_presentation,
        &last_presented,
    );
    let doc = DisplayDebugBundle {
        schema_version: neomacs_display_protocol::DISPLAY_DEBUG_SCHEMA_VERSION,
        capture_unix_ms,
        version: neomacs_display_protocol::DisplayDebugVersion {
            package_version: env!("CARGO_PKG_VERSION").to_string(),
            git_commit: super::build_info::git_commit_summary(),
            platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            window_system,
        },
        selected_frame_id,
        last_interaction_presentation,
        last_presented,
        render_capture_error,
        cursor_geometry_capture_enabled,
        cursor_geometry_log,
        frame_snapshot,
        frame_snapshot_error,
        diagnostics_flags,
    };
    serde_json::to_string_pretty(&doc)
        .map_err(|error| format!("display debug snapshot JSON serialization failed: {error}"))
}

#[cfg(test)]
mod display_debug_tests {
    use super::*;
    use neomacs_display_protocol::{
        DISPLAY_DEBUG_SCHEMA_VERSION, PresentedFrameDebugSnapshot, PresentedRenderPath,
    };
    use neovm_core::emacs_core::eval::DisplayHost;

    struct MockDebugDisplayHost {
        payload: String,
    }

    impl DisplayHost for MockDebugDisplayHost {
        fn realize_gui_frame(
            &mut self,
            _request: neovm_core::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(
            &mut self,
            _request: neovm_core::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn capture_display_debug_state(&self) -> Result<String, String> {
            Ok(self.payload.clone())
        }
    }

    #[test]
    fn display_debug_snapshot_bundles_last_presented_frame_snapshot_and_cursor_geometry_log() {
        let _guard = neovm_core::logging::init(neovm_core::logging::LogTarget::Test);
        neovm_core::logging::clear_cursor_geometry_lines();
        neovm_core::logging::set_cursor_geometry_capture(false);

        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer_id()
            .expect("initial buffer");
        eval.frame_manager_mut()
            .create_frame("F1", 800, 600, buf_id);
        install_frame_snapshot_fn(&mut eval);

        let redisplay_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rc = std::sync::Arc::clone(&redisplay_count);
        eval.redisplay_fn = Some(neovm_core::emacs_core::eval::redisplay_painting(
            move |_| {
                rc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            },
        ));

        eval.eval_str("(progn (insert \"alpha\\nbeta\\ngamma\") (goto-char 9))")
            .expect("populate buffer");

        let selected_frame_id = eval
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id
            .0;
        // Simulate a prior presented frame (presentation_id = 1) so the test
        // also verifies that `collect_snapshot_states` allocating and
        // discarding its own snapshot PresentationId does not falsely flag
        // `presentation_lagging`.
        let pre_snapshot_presentation = eval.begin_interaction_presentation();
        let mock_frame = PresentedFrameDebugSnapshot {
            frame_id: selected_frame_id,
            is_primary: true,
            presentation_id: pre_snapshot_presentation,
            frame_seq: 12,
            render_path: PresentedRenderPath::RetainedStatic,
            scale_factor: 1.0,
            surface_px: [800, 600],
            logical_px: [800.0, 600.0],
            has_active_cursor: true,
            cursor_visible: false,
            blink_enabled: true,
            inverse_video_active: false,
            is_animating: false,
            animated_cursor_rect: None,
            input_scroll_active: false,
            input_scroll_offset: 0.0,
        };
        eval.set_display_host(Box::new(MockDebugDisplayHost {
            payload: serde_json::to_string(&vec![mock_frame]).expect("encode mock frame"),
        }));

        // Emit one sample `neomacs::cursor_geometry` line with capture enabled
        // to prove the bundle consumes the target verbatim.
        neovm_core::logging::set_cursor_geometry_capture(true);
        tracing::debug!(
            target: neovm_core::logging::CURSOR_GEOMETRY_TARGET,
            "frame={selected_frame_id} stage=draw presentation={pre_snapshot_presentation} window=1 drawn_in_row=true"
        );
        neovm_core::logging::set_cursor_geometry_capture(false);

        let val = eval
            .eval_str("(neomacs--frame-snapshot nil 'display-debug)")
            .expect("display-debug snapshot");
        let json = val.as_utf8_str().expect("snapshot string");
        let parsed: serde_json::Value = serde_json::from_str(json).expect("parse bundle JSON");

        assert_eq!(
            parsed["schema_version"].as_u64(),
            Some(u64::from(DISPLAY_DEBUG_SCHEMA_VERSION))
        );
        assert_eq!(
            parsed["last_interaction_presentation"].as_u64(),
            Some(pre_snapshot_presentation),
            "last_interaction_presentation must be sampled before snapshot layout"
        );
        assert_eq!(
            parsed["diagnostics_flags"]["presentation_lagging"].as_bool(),
            Some(false),
            "discarded snapshot presentation must not cause false presentation_lagging"
        );
        assert_eq!(
            redisplay_count.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "'display-debug must not force redisplay"
        );
        assert!(parsed["render_capture_error"].is_null());
        assert_eq!(
            parsed["cursor_geometry_capture_enabled"].as_bool(),
            Some(true)
        );
        let log_lines = parsed["cursor_geometry_log"]
            .as_array()
            .expect("cursor_geometry_log array");
        assert!(
            log_lines
                .iter()
                .any(|line| line.as_str().is_some_and(|s| s.contains(&format!(
                    "stage=draw presentation={pre_snapshot_presentation}"
                )))),
            "bundle must embed verbatim neomacs::cursor_geometry lines: {log_lines:?}"
        );
        assert_eq!(parsed["last_presented"][0]["frame_seq"].as_u64(), Some(12));
        assert_eq!(
            parsed["last_presented"][0]["render_path"].as_str(),
            Some("retained_static")
        );
        assert_eq!(
            parsed["diagnostics_flags"]["cursor_hidden_or_blinked_off"].as_bool(),
            Some(true)
        );
        assert!(parsed["frame_snapshot"]["text"].is_array());
        assert!(parsed["frame_snapshot"]["geometry"]["frames"].is_array());

        // Control: `'text` format still forces redisplay before capturing.
        let _ = eval
            .eval_str("(neomacs--frame-snapshot nil 'text)")
            .expect("text snapshot");
        assert_eq!(
            redisplay_count.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "'text control must still invoke redisplay_fn"
        );
        neovm_core::logging::set_cursor_geometry_capture(false);
    }
}

/// Single frontend font-driver vtable (`N-font-driver-vtable`, GNU
/// `struct font_driver`) backed by the World display authority. Zero-sized so
/// boxing it performs no heap allocation.
struct RedisplayFontDriver;

impl neovm_core::emacs_core::font::FontDriver for RedisplayFontDriver {
    fn shape_gstring(
        &mut self,
        eval: &mut Context,
        gstring: neovm_core::Value,
        direction: neovm_core::Value,
    ) -> neovm_core::emacs_core::font::GstringShapeOutcome {
        with_display_runtime(eval, |runtime| runtime.shape_gstring(gstring, direction))
            .unwrap_or(neovm_core::emacs_core::eval::font_shape::GstringShapeOutcome::NotShapable)
    }

    fn glyph_text_metrics(
        &mut self,
        eval: &mut Context,
        font: neovm_core::Value,
        ch: u32,
    ) -> Option<neovm_core::display_vocab::GlyphTextMetrics> {
        with_display_runtime(eval, |runtime| runtime.glyph_text_metrics(font, ch)).flatten()
    }

    fn realized_fontset(
        &mut self,
        eval: &mut Context,
        frame_id: FrameId,
        window_id: neovm_core::window::WindowId,
        lisp_pos: i64,
    ) -> Option<neovm_core::emacs_core::eval::font_shape::RealizedFaceRef> {
        // Take the owned authority handle first: the query needs `&mut eval`
        // and the clone must not keep an authority borrow live across it.
        let runtime = display_runtime(eval)?;
        runtime.realized_fontset_for_lisp_pos(eval, frame_id, window_id, lisp_pos)
    }

    fn opened_fontset_fonts(
        &mut self,
        eval: &mut Context,
        frame_id: FrameId,
    ) -> Vec<neovm_core::emacs_core::fontset::OpenedFontsetFonts> {
        with_display_runtime(eval, |runtime| runtime.opened_fontset_fonts(frame_id))
            .unwrap_or_default()
    }
}

/// Install the frontend font driver vtable (`font->driver->shape`,
/// `font->driver->text_extents`, and sealed realized-fontset lookup for
/// `font-at` / positioned `internal-char-font`).
pub fn install_font_driver(evaluator: &mut Context) {
    // A font query can arrive before the first layout; the driver must find
    // the authority instead of tripping `display_runtime`'s debug assertion.
    ensure_display_runtime(evaluator);
    evaluator.install_frontend_font_driver(Box::new(RedisplayFontDriver));
}

/// Install the synchronous layout-query adapter used by display primitives
/// such as `(window-end WINDOW t)` and `posn-at-point`.
///
/// This targets one window through the canonical row producer without entering
/// the renderer presentation lifecycle. Both GUI and TTY install this adapter;
/// batch mode intentionally does not.
pub fn install_window_layout_query_fn(evaluator: &mut Context) {
    install_window_layout_query_with_policy(
        evaluator,
        neomacs_layout_engine::RowsQueryPolicy::disabled(),
    );
}

fn install_window_layout_query_with_policy(
    evaluator: &mut Context,
    policy: neomacs_layout_engine::RowsQueryPolicy,
) {
    // A synchronous query (`window-end` UPDATE, `posn-at-point`) can precede
    // the first layout; install the authority it reads.
    ensure_display_runtime(evaluator);
    // The immutable native policy lives in this existing heap allocation.
    // Context and LayoutEngine do not grow.
    let display_thread = std::thread::current().id();
    evaluator
        .install_frontend_window_layout_query(move |eval, frame_id, window_id, scope| {
            if tty_frame_off_display_thread(eval, frame_id, display_thread) {
                // The pre-R4 answer for a worker: no layout from this thread.
                return neovm_core::window::WindowLayoutQueryOutcome::LayoutBusy;
            }
            let Some(runtime) = display_runtime(eval) else {
                return neovm_core::window::WindowLayoutQueryOutcome::LayoutBusy;
            };
            if eval.world_redisplay_held_by_other() {
                runtime.query_window_committed(eval, frame_id, window_id, scope)
            } else {
                runtime.query_window_with_policy(eval, frame_id, window_id, scope, &policy)
            }
        })
        .expect("install the layout-query handler");
}

pub(crate) fn tty_rows_host_authority()
-> neovm_core::emacs_core::display_host::InertRowsHostAuthority {
    // SAFETY: TtyPopupDisplayHost stores only the terminal's screen, which
    // its menu methods draw on and no geometry service reads.
    // In every instance state its geometry/image/font services are inherited
    // inert defaults: image catalogs are absent and no external font geometry
    // is supplied. Popup/clipboard/terminal I/O methods are not part of the
    // certified Rows producer. Any change to these services requires revisiting
    // this all-instances contract. Core checks the actual host's Any TypeId,
    // current face lifetime, installed owner and collector on every use.
    unsafe {
        neovm_core::emacs_core::display_host::InertRowsHostAuthority::for_type::<
            super::tty_frontend::TtyPopupDisplayHost,
        >()
    }
}

// ── TTY layout tree and redisplay ─────────────────────────────────────────

/// GNU's bound on redisplay retries after an automatic horizontal scroll
/// (`MAX_HSCROLL_RETRIES`, src/xdisp.c:17344).
pub const MAX_HSCROLL_RETRIES: usize = 16;

/// Lay out one frontend unit, apply GNU's post-layout automatic horizontal
/// scroll (`hscroll_window_tree`, src/xdisp.c:16603) to every frame the unit
/// produced, and re-lay it out after each change until the produced rows need
/// no further change or [`MAX_HSCROLL_RETRIES`] is spent.
///
/// `layout` produces the unit, `frame_ids` names the frames it covers, and
/// `discard` releases a prepared unit before the retry (a frontend that owns
/// presentation tickets must discard them; a TTY tree's sealed presentations
/// need no disposal).
pub fn lay_out_with_hscroll_retry<T>(
    evaluator: &mut Context,
    mut layout: impl FnMut(&mut Context) -> Option<T>,
    frame_ids: impl Fn(&T) -> Vec<FrameId>,
    mut discard: impl FnMut(&mut Context, T),
) -> Option<T> {
    let mut unit = layout(evaluator)?;
    for _ in 0..MAX_HSCROLL_RETRIES {
        if evaluator.has_mode_line_display_flow() {
            return Some(unit);
        }
        let mut changed = false;
        for frame_id in frame_ids(&unit) {
            changed |= neovm_core::emacs_core::hscroll::update_auto_hscroll_after_layout(
                evaluator, frame_id,
            );
        }
        if !changed {
            break;
        }
        discard(evaluator, unit);
        unit = layout(evaluator)?;
    }
    Some(unit)
}

/// Lay out a TTY frame tree and run GNU's post-layout automatic horizontal
/// scroll (`hscroll_window_tree`, src/xdisp.c:16603), which reads the pixel
/// cursor x from the rows the layout just produced, then retries with GNU's
/// bounded budget.
pub fn run_tty_layout_tree_with_auto_hscroll(
    evaluator: &mut Context,
) -> Option<(SealedFramePresentation, Vec<SealedFramePresentation>)> {
    lay_out_with_hscroll_retry(
        evaluator,
        run_tty_layout_tree,
        |laid| {
            std::iter::once(FrameId(laid.0.frame_placement.frame().get()))
                .chain(
                    laid.1
                        .iter()
                        .map(|child| FrameId(child.frame_placement.frame().get())),
                )
                .collect()
        },
        |_, _| {},
    )
}

pub fn run_tty_layout_tree(
    evaluator: &mut Context,
) -> Option<(SealedFramePresentation, Vec<SealedFramePresentation>)> {
    let selected = current_layout_frame_id(evaluator)?;
    let root_id = evaluator
        .frame_manager()
        .root_frame_id(selected)
        .unwrap_or(selected);
    let frame_order = evaluator
        .frame_manager()
        .frames_in_reverse_z_order(root_id, RenderFrameVisibility::VisibleOnly);

    if neovm_core::emacs_core::xdisp::mode_line_flow_enabled()
        || neovm_core::face::realization::enabled()
    {
        return prepare_tty_tree_before_activation(evaluator, root_id, frame_order);
    }

    let root_state = layout_frame_display_state(evaluator, root_id, FrameLayoutPurpose::Redisplay)?
        .activate(evaluator)
        .ok()?;

    let mut child_states = Vec::new();
    for frame_id in frame_order {
        if frame_id == root_id {
            continue;
        }
        let prepared =
            layout_frame_display_state(evaluator, frame_id, FrameLayoutPurpose::Redisplay);
        if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending() {
            // The redisplay driver returns the Context-owned exit. Neither
            // primary nor auxiliary TTY may rasterize a partial frame tree.
            return None;
        }
        let Some(prepared) = prepared else {
            continue;
        };
        let Ok(state) = prepared.activate(evaluator) else {
            continue;
        };
        child_states.push(state);
    }

    Some((root_state, child_states))
}

/// A mode-line exit must leave every frame's previously active presentation
/// intact. This call-local staging belongs to the Context's current mutator;
/// no prepared ticket is activated until every child has finished evaluation.
fn prepare_tty_tree_before_activation(
    evaluator: &mut Context,
    root_id: FrameId,
    frame_order: Vec<FrameId>,
) -> Option<(SealedFramePresentation, Vec<SealedFramePresentation>)> {
    let root = layout_frame_display_state(evaluator, root_id, FrameLayoutPurpose::Redisplay)?;
    let mut children: Vec<PreparedFrameDisplay> = Vec::new();
    for frame_id in frame_order {
        if frame_id == root_id {
            continue;
        }
        let child = layout_frame_display_state(evaluator, frame_id, FrameLayoutPurpose::Redisplay);
        if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending() {
            // Discard all tickets before the driver returns the original Flow.
            // Both primary and auxiliary TTYs use this tree producer.
            root.discard(evaluator);
            for prepared in children {
                prepared.discard(evaluator);
            }
            if let Some(prepared) = child {
                prepared.discard(evaluator);
            }
            return None;
        }
        if let Some(child) = child {
            children.push(child);
        }
    }
    let root = match root.activate(evaluator) {
        Ok(root) => root,
        Err(_) => {
            for prepared in children {
                prepared.discard(evaluator);
            }
            return None;
        }
    };
    let children = children
        .into_iter()
        .filter_map(|prepared| prepared.activate(evaluator).ok())
        .collect();
    Some((root, children))
}

/// Lisp `visible-cursor' for this redisplay: GNU `tty_show_cursor` reads
/// the C variable when it shows the cursor at `update_end`
/// (src/term.c:362-372); its default is 1, so an unbound variable reads
/// as non-nil here too.  One variable read per redisplay.
pub(crate) fn very_visible_cursor(evaluator: &Context) -> bool {
    // term.c:5246 DEFVAR_BOOL, read from the C global in tty_show_cursor
    // (term.c:362-372); a live `let` is visible there.
    evaluator
        .builtin_var_value(neovm_core::emacs_core::intern::WellKnown::VisibleCursor.id())
        .is_none_or(|value| value.is_truthy())
}

/// Rasterize the display state into a `TtyRif` and write ANSI output to stdout.
pub fn run_tty_rif_redisplay(
    tty_rif: &mut TtyRif,
    root: &SealedFramePresentation,
    children: &[SealedFramePresentation],
    very_visible_cursor: bool,
) {
    tty_rif.set_very_visible_cursor(very_visible_cursor);
    tty_rif.rasterize_presentations(root, children);
    #[cfg(windows)]
    let result = super::tty_output::windows::render(tty_rif);
    #[cfg(not(windows))]
    let result = super::tty_output::primary()
        .map_err(std::io::Error::other)
        .and_then(|caps| super::tty_output::render_to(tty_rif, &mut std::io::stdout(), caps));
    if let Err(error) = result {
        tracing::error!(%error, "TTY redisplay failed");
    }
}

pub fn run_tty_rif_redisplay_to(
    tty_rif: &mut TtyRif,
    root: &SealedFramePresentation,
    children: &[SealedFramePresentation],
    output: &mut impl std::io::Write,
    capabilities: &super::tty_output::Capabilities,
    very_visible_cursor: bool,
) {
    tty_rif.set_very_visible_cursor(very_visible_cursor);
    tty_rif.rasterize_presentations(root, children);
    if let Err(error) = super::tty_output::paint_to(tty_rif, output, capabilities) {
        tracing::error!(%error, "secondary TTY redisplay failed");
    }
}

// ── Redisplay callback installation ───────────────────────────────────────

/// Install the TTY redisplay callback that drives `TtyRif` rasterization.
///
/// This function wires up:
/// 1. A `TtyRif` with the current terminal dimensions.
/// 2. Disables cosmic-text metrics (TTY uses 1×1 char cells).
/// 3. Installs the World redisplay seam (`install_frontend_redisplay`) running the layout-tree → rasterize → render
///    pipeline.
#[cfg(test)]
pub fn install_tty_redisplay_callback(evaluator: &mut Context, startup: &StartupOptions) {
    install_tty_redisplay_callback_with_screen(
        evaluator,
        startup,
        None,
        super::primary_tty::PrimaryTtyScreen::default(),
        None,
    );
}

pub(crate) type TryRenderSelectedTerminal = Box<dyn Fn(&mut Context) -> bool>;

/// Redisplay for a session that has no primary terminal.
///
/// GNU batch does not call `init_display`. A terminal exists only after
/// `init_tty` (`src/frame.c:1811`). Constructing the display runtime scans
/// the system font database, which TTY frames do not use (`src/frame.c:1184-1185`).
/// Call this only once a daemon is serving clients or an auxiliary TTY has opened.
pub(crate) fn install_headless_tty_redisplay(
    evaluator: &mut Context,
    try_render_selected_auxiliary: Option<TryRenderSelectedTerminal>,
) {
    // No primary terminal exists. Explicit/attached TTYs own their renderers
    // and are the only valid destination for this redisplay.
    ensure_display_runtime(evaluator);
    let _ = with_display_runtime(evaluator, |runtime| runtime.disable_cosmic_metrics());
    let display_thread = std::thread::current().id();
    evaluator.install_frontend_redisplay(move |eval: &mut Context| {
        if tty_pass_off_display_thread(display_thread) {
            return neovm_core::emacs_core::eval::RedisplayOutcome::Busy;
        }
        frontend_redisplay_outcome(eval, |eval| {
            if let Some(render) = try_render_selected_auxiliary.as_ref() {
                render(eval);
            }
        })
    });
    install_frame_snapshot_fn(evaluator);
    install_window_layout_query_fn(evaluator);
    install_font_driver(evaluator);
}

/// The terminal's screen is borrowed strictly outside Lisp/layout callbacks so
/// nested `recursive_edit_1` / `call_debugger` redisplays can paint the
/// terminal without conflicting with an outer layout pass on the stack.
pub fn install_tty_redisplay_callback_with_screen(
    evaluator: &mut Context,
    startup: &StartupOptions,
    force_full_redraw: Option<Arc<AtomicBool>>,
    screen: super::primary_tty::PrimaryTtyScreen,
    try_render_selected_auxiliary: Option<TryRenderSelectedTerminal>,
) {
    if startup.daemon.is_some() {
        install_headless_tty_redisplay(evaluator, try_render_selected_auxiliary);
        return;
    }
    if !tty_init::should_enable_live_tty_io(startup) {
        return;
    }

    // This callback and TtyRif own the same lifetime. Retain the terminal
    // resource, while every redisplay still samples its current dimensions.
    let terminal_size_query = TerminalSizeQuery::new();
    let size =
        tty_init::query_terminal_size_cells_with(&terminal_size_query).unwrap_or_else(|| {
            TerminalCellSize::new(TerminalColumns::from(80_u32), TerminalRows::from(25_u32))
        });
    let initial_pty_size = (
        u32::from(size.columns()) as usize,
        u32::from(size.rows()) as usize,
    );
    let last_pty_size = std::cell::Cell::new(initial_pty_size);
    screen.install(TtyRif::new_with_caps(
        initial_pty_size.0,
        initial_pty_size.1,
        super::tty_init::detect_term_caps(),
    ));
    // TTY frames use 1x1 character cell metrics (GNU Emacs
    // frame.c:1184-1185). Drop the layout engine's cosmic-text
    // FontMetricsService so char_advance,
    // status_line_font_metrics, etc. fall back to the
    // char-cell grid.
    ensure_display_runtime(evaluator);
    let _ = with_display_runtime(evaluator, |runtime| runtime.disable_cosmic_metrics());
    let display_thread = std::thread::current().id();
    evaluator.install_frontend_redisplay(move |eval: &mut Context| {
        if tty_pass_off_display_thread(display_thread) {
            return neovm_core::emacs_core::eval::RedisplayOutcome::Busy;
        }
        frontend_redisplay_outcome(eval, |eval| {
            eval.setup_thread_locals();
            // The selected frame determines the output device.  An explicit
            // `make-terminal-frame' owns a separate TTY, so give its renderer the
            // first opportunity and touch the primary stdout terminal only when
            // the selected frame belongs there.
            if try_render_selected_auxiliary
                .as_ref()
                .is_some_and(|render| render(eval))
            {
                return;
            }
            if !tty_init::is_primary_tty_active() {
                return;
            }
            let pty_size =
                tty_init::query_terminal_size_cells_with(&terminal_size_query).map(|size| {
                    (
                        u32::from(size.columns()) as usize,
                        u32::from(size.rows()) as usize,
                    )
                });
            let current_pty_size = pty_size.unwrap_or(last_pty_size.get());
            let pty_resized = last_pty_size.replace(current_pty_size) != current_pty_size;
            if force_full_redraw
                .as_ref()
                .is_some_and(|force| force.swap(false, Ordering::AcqRel))
            {
                screen.with(TtyRif::force_redraw);
            }
            // A physical PTY resize supersedes any logical `tty_device_size`
            // override immediately, before layout/fontification can re-enter,
            // so a nested pass in the same resize window paints at the new PTY
            // grid rather than reverting to the stale override until the queued
            // `WindowResize` event runs.
            if pty_resized && let Some(selected) = current_layout_frame_id(eval) {
                let root_id = eval
                    .frame_manager()
                    .root_frame_id(selected)
                    .unwrap_or(selected);
                if let Some(frame) = eval.frame_manager_mut().get_mut(root_id) {
                    frame.tty_device_size = None;
                }
            }
            // No borrow of the screen is held while layout/fontification runs,
            // so a nested `recursive_edit_1` / `call_debugger` redisplay inside
            // `fontification-functions` can borrow and paint the terminal.
            if let Some((root, children)) = run_tty_layout_tree_with_auto_hscroll(eval) {
                let root_id = FrameId(root.frame_placement.frame().get());
                // Mirror GNU `FrameCols(tty)` / `FrameRows(tty)` (`src/frame.c:1053,1088`):
                // non-`pretend` `set-frame-size`/`width`/`height` updates the TTY
                // device grid independently of the kernel PTY size until a real
                // physical terminal resize arrives.
                let (target_cols, target_rows) = if pty_resized {
                    current_pty_size
                } else {
                    eval.frame_manager()
                        .get(root_id)
                        .and_then(|frame| frame.tty_device_size)
                        .map_or(current_pty_size, |dev| {
                            (dev.cols as usize, dev.rows as usize)
                        })
                };
                // Consume only physically prepared frames, after layout and just
                // before repaint. Pending requests for unrendered devices remain
                // Context-owned; no new frontend Lisp cache or TLS is introduced.
                let mut full_redraw = eval.gnu_take_tty_frame_redraw(root_id);
                for child in &children {
                    full_redraw |= eval
                        .gnu_take_tty_frame_redraw(FrameId(child.frame_placement.frame().get()));
                }
                let very_visible = very_visible_cursor(eval);
                screen.with(|rif| {
                    if rif.width() != target_cols || rif.height() != target_rows {
                        rif.resize(target_cols, target_rows);
                    }
                    if full_redraw {
                        rif.force_redraw();
                    }
                    run_tty_rif_redisplay(rif, &root, &children, very_visible);
                });
            }
        })
    });
    install_frame_snapshot_fn(evaluator);
    install_window_layout_query_with_policy(
        evaluator,
        neomacs_layout_engine::RowsQueryPolicy::terminal(
            startup.rows_query_admission,
            tty_rows_host_authority(),
        ),
    );
    install_font_driver(evaluator);
}

#[cfg(test)]
#[path = "tests/tty_mode_line_flow_test.rs"]
mod tty_mode_line_flow_test;

#[cfg(test)]
#[path = "tests/worker_tty_redisplay_test.rs"]
mod worker_tty_redisplay_test;

// The display authority now lives in the World, not in carrier TLS: it holds
// the layout caches and the font metrics service, never a Lisp `Value`, and is
// reached only as an owned `Rc` clone under the Baton. Rebuilding the font
// service per park is still a system-font scan (measured ~52M instructions per
// Lisp thread on the many_threads rows), so it is installed once per World.
