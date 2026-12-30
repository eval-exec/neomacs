//! The overlays that exist because of something that just happened: the
//! IME pre-edit box, the FPS readout and the typing-speed readout.
//!
//! Owns: how each one is drawn, and the small pieces of state two of them
//! carry across frames — the FPS counter's smoothed frame time and the
//! typing-speed window of keypress times.
//!
//! What makes an overlay transient: it is not part of the window's shape. It
//! appears over the picture in response to composition starting or a
//! key being pressed, and it goes away on its own. Two of them are still
//! *animating* while they are drawn — the FPS number and the typing-speed
//! number decay towards a target — so they report by setting the frame-dirty
//! flag rather than by scheduling anything themselves. That is the whole
//! reason this phase runs last in the draw order: there is nothing after it to
//! invalidate.
//!
//! Must not: own the order it is drawn in. The corner mask goes on between the
//! pre-edit box and the FPS readout, so this is not one contiguous run; `super`
//! keeps the sequence.

use crate::render_thread::child_frames::ChildFrameManager;
use crate::render_thread::cursor::CursorTarget;
use crate::render_thread::frame_windows::{GuiFrameRenderState, ImePreedit};
use crate::render_thread::state::TypingSpeedState;
use neomacs_display_protocol::Face;
use neomacs_display_protocol::frame_glyphs::FrameGlyphBuffer;
use neomacs_renderer_wgpu::{WgpuGlyphAtlas, WgpuRenderer};
use std::ops::{Deref, DerefMut};

/// Which frame's font bindings govern an IME preedit overlay.
///
/// `Child` can only be constructed after proving the child's font catalog and
/// desktop render options match `root`, making mismatched child overlays and
/// child-without-root states unrepresentable.
enum PreeditFrameBindings<'a> {
    Root,
    Child {
        child: &'a FrameGlyphBuffer,
        root: &'a FrameGlyphBuffer,
    },
}

/// RAII scope guard that temporarily installs a child frame's font bindings on
/// `WgpuGlyphAtlas` and unconditionally restores `root`'s bindings on drop.
struct ScopedFrameFonts<'a> {
    atlas: &'a mut WgpuGlyphAtlas,
    restore_root: Option<&'a FrameGlyphBuffer>,
}

impl<'a> ScopedFrameFonts<'a> {
    fn enter(atlas: &'a mut WgpuGlyphAtlas, bindings: PreeditFrameBindings<'a>) -> Self {
        match bindings {
            PreeditFrameBindings::Root => Self {
                atlas,
                restore_root: None,
            },
            PreeditFrameBindings::Child { child, root } => {
                atlas.set_current_frame_fonts(child.font_bindings());
                Self {
                    atlas,
                    restore_root: Some(root),
                }
            }
        }
    }
}

impl Deref for ScopedFrameFonts<'_> {
    type Target = WgpuGlyphAtlas;

    fn deref(&self) -> &Self::Target {
        self.atlas
    }
}

impl DerefMut for ScopedFrameFonts<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.atlas
    }
}

impl Drop for ScopedFrameFonts<'_> {
    fn drop(&mut self) {
        if let Some(root) = self.restore_root {
            self.atlas.set_current_frame_fonts(root.font_bindings());
        }
    }
}

struct GuiFrameImeOverlay<'a> {
    text: &'a str,
    face: Option<&'a Face>,
    bindings: PreeditFrameBindings<'a>,
    x: f32,
    y: f32,
    height: f32,
    baseline: f32,
}

fn update_typing_speed_state(
    state: &mut TypingSpeedState,
    sample: neomacs_display_protocol::frame_time::FrameSample,
) -> bool {
    let now = sample.frame_time();
    let window_secs = 5.0_f64;
    state
        .key_press_times
        .retain(|t| now.saturating_since(*t).as_secs_f64() < window_secs);
    let count = state.key_press_times.len() as f64;
    let target_wpm = if count > 1.0 {
        let span = now.saturating_since(state.key_press_times[0]).as_secs_f64();
        if span > 0.1 {
            (count / span) * 60.0 / 5.0
        } else {
            0.0
        }
    } else {
        0.0
    };
    state.displayed_wpm += (target_wpm as f32 - state.displayed_wpm) * 0.15;
    if state.displayed_wpm < 0.5 {
        state.displayed_wpm = 0.0;
    }
    state.displayed_wpm > 0.5 || !state.key_press_times.is_empty()
}

fn frame_ime_preedit_overlay<'a>(
    preedit: Option<&'a ImePreedit>,
    target: Option<CursorTarget>,
    root_frame_id: u64,
    root_frame: Option<&'a FrameGlyphBuffer>,
    child_frames: &'a ChildFrameManager,
) -> Option<GuiFrameImeOverlay<'a>> {
    let preedit = preedit?;

    let target = target?;
    let (frame, bindings, offset_x, offset_y) = if target.frame_id != root_frame_id {
        let root = root_frame?;
        let entry = child_frames.frames.get(&target.frame_id)?;
        // Match `scene::render_frame_child_frames`: skip stale retained child
        // frames whose font catalog or desktop render options differ from root,
        // avoiding repeated glyph-atlas resets and preedit over skipped frames.
        if !super::super::scene::child_font_environment_matches(&entry.frame, root) {
            return None;
        }
        (
            &entry.frame,
            PreeditFrameBindings::Child {
                child: &entry.frame,
                root,
            },
            entry.abs_x,
            entry.abs_y,
        )
    } else {
        (root_frame?, PreeditFrameBindings::Root, 0.0, 0.0)
    };
    let cursor = frame.active_cursor()?;
    if cursor.window_id.get() != target.window_id {
        return None;
    }

    Some(GuiFrameImeOverlay {
        text: &preedit.text,
        face: frame.cursor_face(cursor),
        bindings,
        x: target.x + offset_x,
        y: target.y + offset_y,
        height: target.height,
        baseline: cursor.y + cursor.ascent + offset_y,
    })
}

/// Draw the IME pre-edit panel. Menus and tooltips use native surfaces.
pub(super) fn draw_panels(
    renderer: &mut WgpuRenderer,
    render: &mut GuiFrameRenderState,
    surface_view: &wgpu::TextureView,
    width: u32,
    height: u32,
) {
    let ime_preedit = frame_ime_preedit_overlay(
        render.input_method.transient_overlay_preedit(),
        render.cursor.target_cloned(),
        render.emacs_frame_id,
        render.compositor.current_frame.as_ref(),
        &render.compositor.child_frames,
    );
    let glyph_atlas = render.compositor.glyph_atlas.as_mut().unwrap();

    if let Some(preedit) = ime_preedit {
        // Face ids are frame-local; RAII scope installs child bindings and
        // unconditionally restores the root bindings on exit.
        let mut scoped_atlas = ScopedFrameFonts::enter(glyph_atlas, preedit.bindings);
        renderer.render_ime_preedit_with_face(
            surface_view,
            preedit.text,
            preedit.x,
            preedit.y,
            preedit.height,
            preedit.baseline,
            preedit.face,
            &mut scoped_atlas,
            width,
            height,
        );
    }
}

/// Draw the FPS and frame-cost readout, and keep asking for another frame
/// while it is shown — a counter that only updates when something else
/// happens to redraw is measuring the wrong thing.
pub(super) fn draw_fps(
    renderer: &mut WgpuRenderer,
    render: &mut GuiFrameRenderState,
    surface_view: &wgpu::TextureView,
    frame: &crate::core::frame_glyphs::FrameGlyphBuffer,
    width: u32,
    height: u32,
) {
    if !render.overlays.fps.enabled {
        return;
    }

    let glyph_count = frame.glyphs.len();
    let window_count = frame.window_infos.len();
    let transition_count = render.compositor.transitions.active_count();

    let fps = &mut render.overlays.fps;
    let frame_time = fps.cpu_span_start.elapsed().as_secs_f32() * 1000.0;
    fps.frame_time_ms = fps.frame_time_ms * 0.9 + frame_time * 0.1;
    let stats_lines = vec![
        format!("{:.0} FPS | {:.1}ms", fps.display_value, fps.frame_time_ms),
        format!(
            "{}g {}w {}t  {}x{}",
            glyph_count, window_count, transition_count, width, height
        ),
    ];

    let glyph_atlas = render.compositor.glyph_atlas.as_mut().unwrap();
    renderer.render_fps_overlay(surface_view, &stats_lines, glyph_atlas, width, height);
    render.mark_dirty();
}

/// Draw the typing-speed readout, and keep the frame dirty while the displayed
/// figure is still decaying towards its target.
pub(super) fn draw_typing_speed(
    renderer: &mut WgpuRenderer,
    render: &mut GuiFrameRenderState,
    surface_view: &wgpu::TextureView,
    frame: &crate::core::frame_glyphs::FrameGlyphBuffer,
) {
    if !renderer.effects.typing_speed.enabled {
        return;
    }

    let sample = renderer.frame_sample();
    let keep_redrawing = update_typing_speed_state(&mut render.overlays.typing_speed, sample);
    let displayed_wpm = render.overlays.typing_speed.displayed_wpm;
    let glyph_atlas = render.compositor.glyph_atlas.as_mut().unwrap();
    renderer.render_typing_speed(surface_view, frame, glyph_atlas, displayed_wpm);
    if keep_redrawing {
        render.compositor.dirty = true;
    }
}

#[cfg(test)]
#[path = "transient_overlays/tests/ime_preedit_test.rs"]
mod tests;
