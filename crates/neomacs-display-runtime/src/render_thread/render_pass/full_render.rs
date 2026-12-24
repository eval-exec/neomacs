//! The two strategies that actually run the glyph pipeline for a frame: draw
//! it into a composition-ring slot and place that slot, or draw it straight
//! onto the target view.
//!
//! Owns: the choice of *what happens to the composed picture* once it exists —
//! a whole-frame blit, a per-pane placement driven by the motion, the
//! transition draw layered over it — and the transition detection both
//! strategies run.
//!
//! Must not: decide which strategy applies, lease the slot, acquire or present
//! a surface. The draw order does all of that: a ring slot was already
//! requested and either granted or refused, and `None` means the frame is
//! degrading to the direct strategy — one frame without transitions or pane
//! motion, which is a real GPU-pressure outcome and not an error path.
//!
//! The two strategies differ in more than their target. The ring strategy
//! draws content *without* overlays, because the chrome has to land on the
//! placed result rather than inside the picture being placed; the direct
//! strategy draws content and overlays in one go. That asymmetry is the whole
//! reason `include_overlays` exists.

use super::{FrameDrawInputs, NativeDrawContext};
use crate::render_thread::frame_windows::GuiFrameRenderState;
use crate::render_thread::transitions::{detect_frame_transitions, render_frame_transitions};
use neomacs_display_protocol::types::Color;
use neomacs_renderer_wgpu::{PaneBlit, SnapshotLease, WgpuRenderer};

/// Compose the frame into `composition`, then place it on `composition_view`:
/// whole, or one pane at a time when a motion says the panes are not where the
/// presentation puts them. Chrome is drawn last, onto the placed result.
#[allow(clippy::too_many_arguments)]
pub(super) fn through_composition_ring(
    acquired: &super::surface::SurfaceAcquired,
    renderer: &mut WgpuRenderer,
    native: NativeDrawContext<'_>,
    render: &mut GuiFrameRenderState,
    composition: &SnapshotLease,
    composition_view: &wgpu::TextureView,
    frame: &mut crate::core::frame_glyphs::FrameGlyphBuffer,
    inputs: &FrameDrawInputs<'_>,
    cursor_visible: bool,
    accept_derived_effects: bool,
    pane_blits: &[PaneBlit],
) -> Result<(), super::surface::FrameRenderFailure> {
    let seed_retained = super::retained_static::can_seed_on_commit(
        renderer,
        pane_blits,
        render,
        frame,
        accept_derived_effects,
    );
    let blur_stamp =
        crate::render_thread::frame_compositor::RetainedBlurStamp::from_effects(&renderer.effects);
    let mode_line_blur_active = blur_stamp.mode_line.is_enabled()
        && frame
            .window_infos
            .iter()
            .any(|info| info.mode_line_height > 0.0 && !info.is_minibuffer);
    let mode_line_chrome = if mode_line_blur_active
        && pane_blits.is_empty()
        && !render.compositor.transitions.has_active()
    {
        neomacs_renderer_wgpu::ModeLineChromePass::DeferredToBackdropBlur
    } else {
        neomacs_renderer_wgpu::ModeLineChromePass::Inline
    };
    super::render_frame_window_contents(
        renderer,
        native,
        render,
        composition.view(),
        frame,
        inputs,
        if seed_retained { false } else { cursor_visible },
        false,
        mode_line_chrome,
    )?;
    // Mint one frame-scoped `BackdropSource` epoch for `composition.view()` so
    // root blur (mode-line / inactive windows) and all child-frame blur regions
    // share the same cached Dual Kawase pyramid when their radii match.
    let backdrop_source =
        neomacs_renderer_wgpu::BackdropSource::new(composition.view(), composition.size());

    detect_transitions(acquired, renderer, render, frame, accept_derived_effects);
    if render.compositor.renderer_effects.needs_redraw() {
        render.mark_dirty();
    }

    if seed_retained && pane_blits.is_empty() && !render.compositor.transitions.has_active() {
        let cursor_cells = super::retained_static::build_filled_box_cursor_cells(
            frame,
            native.scale_factor as f32,
            &render.pointer_appearance,
        );
        let hovered_scroll_bar = render.hovered_scroll_bar(frame);
        if blur_stamp.is_active() {
            // Bake the cursorless root picture + GPU Dual Kawase root blur +
            // crisp mode-line text + static chrome ONCE into `RetainedStatic`,
            // so all subsequent `CompositeOnly` cursor blink / smooth-cursor
            // ticks reuse the pre-blurred scene at zero blur cost.
            super::retained_static::ensure_retained_static_texture(
                renderer,
                render,
                composition.size(),
            );
            if let Some(retained_view) = render
                .compositor
                .retained_static
                .as_ref()
                .map(|rs| rs.view().clone())
            {
                if let Ok(mut draw) =
                    renderer.begin_draw(neomacs_renderer_wgpu::renderer::RenderTarget::new(
                        &retained_view,
                        inputs.present_mapping.surface(),
                    ))
                {
                    draw.blit_retained(composition.bind_group());
                }
                apply_root_backdrop_blur(
                    renderer,
                    render,
                    backdrop_source,
                    &retained_view,
                    frame,
                    inputs.present_mapping,
                );
                super::chrome::render_frame_window_overlays_with_toolbar_resources(
                    renderer,
                    native,
                    render,
                    &retained_view,
                    frame,
                    false,
                    inputs.animated_cursor,
                    inputs.child_frame_style,
                    inputs.scroll_indicators_enabled,
                    inputs.toolbar,
                )?;
                let retain_valid = !render.compositor.renderer_effects.needs_redraw()
                    && !render.compositor.transitions.has_active();
                if let Some(rs) = render.compositor.retained_static.as_ref() {
                    super::retained_static::composite_cursor_over_retained(
                        renderer,
                        rs.bind_group(),
                        &cursor_cells,
                        composition_view,
                        frame,
                        inputs.present_mapping,
                        cursor_visible,
                        inputs.root_animated_cursor,
                        hovered_scroll_bar,
                        render.compositor.glyph_atlas.as_mut(),
                    );
                }
                if let Some(rs) = render.compositor.retained_static.as_mut() {
                    if retain_valid {
                        rs.generation = render.compositor.current_scene_generation;
                        rs.blur_stamp = blur_stamp;
                        rs.cursor_cells = cursor_cells;
                    } else {
                        rs.generation = u64::MAX;
                    }
                }
                return Ok(());
            }
        }
        super::retained_static::composite_cursor_over_retained(
            renderer,
            composition.bind_group(),
            &cursor_cells,
            composition_view,
            frame,
            inputs.present_mapping,
            cursor_visible,
            inputs.root_animated_cursor,
            hovered_scroll_bar,
            render.compositor.glyph_atlas.as_mut(),
        );
        super::chrome::render_frame_window_overlays_with_toolbar_resources(
            renderer,
            native,
            render,
            composition_view,
            frame,
            cursor_visible,
            inputs.animated_cursor,
            inputs.child_frame_style,
            inputs.scroll_indicators_enabled,
            inputs.toolbar,
        )?;
        if !render.compositor.renderer_effects.needs_redraw()
            && !render.compositor.transitions.has_active()
        {
            let includes_chrome = !super::retained_static::frame_has_static_chrome(
                renderer,
                native,
                frame,
                inputs.scroll_indicators_enabled,
            );
            render.compositor.retained_static = Some(
                crate::render_thread::frame_windows::RetainedStatic::from_shared_root(
                    composition.clone(),
                    includes_chrome,
                    render.compositor.current_scene_generation,
                    cursor_cells,
                ),
            );
        }
        return Ok(());
    }

    if pane_blits.is_empty() {
        if let Ok(mut draw) =
            renderer.begin_draw(neomacs_renderer_wgpu::renderer::RenderTarget::new(
                composition_view,
                inputs.present_mapping.surface(),
            ))
        {
            draw.blit_retained(composition.bind_group());
        }
    } else {
        // Same picture, placed rather than copied whole: each pane
        // reads the region of the composed frame it owns and draws
        // it where the motion currently puts it.
        // The picture this motion fades from, pinned by the morph on its first
        // frame. Read straight from the ring instead, it would be the previous
        // frame *of the motion* — the destination fading into the destination,
        // which renders as a completely static frame.
        place_pane_composition(
            renderer,
            render,
            composition,
            composition_view,
            (
                native.content_size.0 as f32 / native.scale_factor as f32,
                native.content_size.1 as f32 / native.scale_factor as f32,
            ),
            pane_blits,
            frame.background,
            frame.background_alpha,
        );
    }
    render_frame_transitions(
        renderer,
        &mut render.compositor.transitions,
        composition_view,
        native.content_size.0,
        native.content_size.1,
        frame,
    );
    if seed_retained {
        // Fallback if a transition unexpectedly started inside `detect_transitions`
        // after rendering `composition` cursorless: paint the cursor layer over the
        // transitioned surface so the frame never misses its cursor.
        let cursor_cells = super::retained_static::build_filled_box_cursor_cells(
            frame,
            native.scale_factor as f32,
            &render.pointer_appearance,
        );
        let hovered_scroll_bar = render.hovered_scroll_bar(frame);
        renderer.render_cursor_only(
            composition_view,
            frame,
            inputs.present_mapping,
            cursor_visible,
            inputs.root_animated_cursor,
            hovered_scroll_bar,
        );
        if cursor_visible && let Some(atlas) = render.compositor.glyph_atlas.as_mut() {
            for cell in &cursor_cells {
                atlas.set_current_frame_fonts(cell.mini.font_bindings());
                renderer.render_frame_cell_loaded(
                    composition_view,
                    &cell.mini,
                    atlas,
                    inputs.present_mapping,
                    true,
                    inputs.root_animated_cursor,
                    cell.scissor,
                );
            }
        }
    }
    if render.compositor.transitions.has_active() {
        render.mark_dirty();
    }
    // Root backdrop blur (inactive windows + frosted mode-lines) samples the
    // stationary composed root picture; while panes are sliding or a frame
    // transition is blending, defer root backdrop blur so blurred regions do
    // not snap over mid-motion panes.
    if pane_blits.is_empty() && !render.compositor.transitions.has_active() {
        apply_root_backdrop_blur(
            renderer,
            render,
            backdrop_source,
            composition_view,
            frame,
            inputs.present_mapping,
        );
    } else if matches!(
        mode_line_chrome,
        neomacs_renderer_wgpu::ModeLineChromePass::DeferredToBackdropBlur
    ) {
        // Fallback when `detect_transitions` started a transition mid-frame
        // after mode-line chrome was deferred: paint the deferred mode-line
        // labels directly so they are never missing during the transition.
        let mode_line_rects: Vec<neomacs_display_protocol::FrameRect> = frame
            .window_infos
            .iter()
            .filter(|info| info.mode_line_height > 0.0 && !info.is_minibuffer)
            .filter_map(|info| {
                let b = &info.bounds;
                let ml_y = (b.y + b.height - info.mode_line_height).max(0.0);
                neomacs_display_protocol::FrameRect::new(
                    b.x.max(0.0),
                    ml_y,
                    b.width.max(0.0),
                    info.mode_line_height.max(0.0),
                )
                .ok()
            })
            .collect();
        let pointer_selection = render.pointer_selection_for(frame);
        if !mode_line_rects.is_empty()
            && let Some(atlas) = render.compositor.glyph_atlas.as_mut()
        {
            atlas.set_current_frame_fonts(frame.font_bindings());
            renderer.render_chrome_text_overlay(
                composition_view,
                frame,
                atlas,
                inputs.present_mapping,
                pointer_selection,
                &mode_line_rects,
            );
        }
    }
    super::chrome::render_frame_window_overlays_with_backdrop(
        renderer,
        native,
        render,
        composition_view,
        frame,
        cursor_visible,
        inputs.animated_cursor,
        inputs.child_frame_style,
        inputs.scroll_indicators_enabled,
        inputs.toolbar,
        accept_derived_effects.then_some(backdrop_source),
    )?;
    Ok(())
}

/// Apply in-renderer GPU Dual Kawase blur for unfocused split windows
/// (depth-of-field) and frosted-glass mode-lines using the composed root
/// snapshot as the live backdrop source.
fn apply_root_backdrop_blur(
    renderer: &mut WgpuRenderer,
    render: &mut GuiFrameRenderState,
    backdrop_source: neomacs_renderer_wgpu::BackdropSource<'_>,
    composition_view: &wgpu::TextureView,
    frame: &crate::core::frame_glyphs::FrameGlyphBuffer,
    present_mapping: neomacs_display_protocol::PresentMapping,
) {
    use neomacs_display_protocol::{FrameRect, SurfaceBackdropBlur};
    use neomacs_renderer_wgpu::BackdropBlurRegion;

    if let SurfaceBackdropBlur::Enabled(material) =
        renderer.effects.backdrop_blur.inactive_window_material()
    {
        let inactive_regions: Vec<BackdropBlurRegion> = frame
            .window_infos
            .iter()
            .filter(|info| !info.selected && !info.is_minibuffer)
            .filter_map(|info| {
                let b = &info.bounds;
                let rect = FrameRect::new(
                    b.x.max(0.0),
                    b.y.max(0.0),
                    b.width.max(0.0),
                    b.height.max(0.0),
                )
                .ok()?;
                Some(BackdropBlurRegion {
                    rect,
                    clip: None,
                    corner_radius: 0.0,
                    material,
                    opacity: 1.0,
                    glass_edge_opacity: 0.0,
                })
            })
            .collect();
        if !inactive_regions.is_empty() {
            renderer.render_backdrop_blur_regions(
                backdrop_source,
                composition_view,
                &inactive_regions,
            );
        }
    }

    let blur_stamp =
        crate::render_thread::frame_compositor::RetainedBlurStamp::from_effects(&renderer.effects);
    if let SurfaceBackdropBlur::Enabled(material) = blur_stamp.mode_line {
        let glass_edge_opacity = blur_stamp.glass_edge_opacity();
        let mut mode_line_rects: Vec<FrameRect> = Vec::new();
        let mode_line_regions: Vec<BackdropBlurRegion> = frame
            .window_infos
            .iter()
            .filter(|info| info.mode_line_height > 0.0 && !info.is_minibuffer)
            .filter_map(|info| {
                let b = &info.bounds;
                let ml_y = (b.y + b.height - info.mode_line_height).max(0.0);
                let rect = FrameRect::new(
                    b.x.max(0.0),
                    ml_y,
                    b.width.max(0.0),
                    info.mode_line_height.max(0.0),
                )
                .ok()?;
                mode_line_rects.push(rect);
                Some(BackdropBlurRegion {
                    rect,
                    clip: None,
                    corner_radius: 0.0,
                    material,
                    opacity: 1.0,
                    glass_edge_opacity,
                })
            })
            .collect();
        if !mode_line_regions.is_empty() {
            renderer.render_backdrop_blur_regions(
                backdrop_source,
                composition_view,
                &mode_line_regions,
            );
            // Re-draw crisp mode-line text and decorations strictly inside
            // each mode-line scissor rect so labels stay razor-sharp over the
            // frosted glass backdrop without double-drawing header/tab bars.
            let pointer_selection = render.pointer_selection_for(frame);
            if let Some(atlas) = render.compositor.glyph_atlas.as_mut() {
                atlas.set_current_frame_fonts(frame.font_bindings());
                renderer.render_chrome_text_overlay(
                    composition_view,
                    frame,
                    atlas,
                    present_mapping,
                    pointer_selection,
                    &mode_line_rects,
                );
            }
        }
    }
}

/// Place and pin a pane picture using the content-local geometry supplied by
/// the native window. Admission and motion sampling remain the caller's work.
pub(super) fn place_pane_composition(
    renderer: &mut WgpuRenderer,
    render: &mut GuiFrameRenderState,
    composition: &SnapshotLease,
    destination: &wgpu::TextureView,
    logical_size: (f32, f32),
    pane_blits: &[PaneBlit],
    paper: Color,
    background_alpha: f32,
) {
    let candidate = render
        .compositor
        .transitions
        .previous_composition()
        .cloned();
    let previous = render
        .compositor
        .layout
        .pin_outgoing(candidate)
        .map(|lease| lease.bind_group().clone());
    renderer.render_pane_layout(
        composition.bind_group(),
        previous.as_ref(),
        destination,
        logical_size,
        pane_blits,
        paper,
        background_alpha,
    );
}

/// Whether an `onto_target` commit will be followed by `CompositeOnly` ticks
/// for the same scene generation (cursor motion, cursor blink, cursor color
/// cycle, or a full-frame post shader). When true, seeding `RetainedStatic` on
/// the commit frame avoids a second full root glyph pass on the first
/// follow-up tick.
fn onto_target_expects_composite_followup(
    renderer: &WgpuRenderer,
    render: &GuiFrameRenderState,
    frame: &crate::core::frame_glyphs::FrameGlyphBuffer,
    accept_derived_effects: bool,
    frame_post_active: bool,
) -> bool {
    render.cursor.is_animating()
        || render.cursor.blink_enabled
        || frame_post_active
        || (accept_derived_effects
            && crate::render_thread::RenderApp::cursor_color_cycle_cadence(
                frame,
                &renderer.effects,
                std::num::NonZeroU16::MIN,
                true,
            )
            .is_some())
}

/// Draw the frame — content and overlays together — straight onto
/// `composition_view`.
///
/// This is the strategy for a frame with nothing to place and nothing to
/// transition, and also the degraded strategy when the composition ring
/// refused a slot.
#[allow(clippy::too_many_arguments)]
pub(super) fn onto_target(
    acquired: &super::surface::SurfaceAcquired,
    renderer: &mut WgpuRenderer,
    native: NativeDrawContext<'_>,
    render: &mut GuiFrameRenderState,
    composition_view: &wgpu::TextureView,
    frame: &mut crate::core::frame_glyphs::FrameGlyphBuffer,
    inputs: &FrameDrawInputs<'_>,
    cursor_visible: bool,
    accept_derived_effects: bool,
    frame_post_active: bool,
) -> Result<(), super::surface::FrameRenderFailure> {
    if !crate::render_thread::frame_compositor::RetainedBlurStamp::from_effects(&renderer.effects)
        .is_active()
        && onto_target_expects_composite_followup(
            renderer,
            render,
            frame,
            accept_derived_effects,
            frame_post_active,
        )
        && super::retained_static::can_seed_on_commit(
            renderer,
            &[],
            render,
            frame,
            accept_derived_effects,
        )
        && let Some(native_size) =
            neomacs_renderer_wgpu::SnapshotSize::new(native.content_size.0, native.content_size.1)
    {
        // When offscreen composition is disabled (e.g., transitions and window
        // animations off) but a follow-up `CompositeOnly` tick will arrive for
        // the same generation (cursor motion, cursor color cycle, blink, or
        // frame post), build `RetainedStatic` once on the commit frame so
        // follow-up ticks reuse it without a second root glyph pass.
        super::retained_static::ensure_retained_static_texture(renderer, render, native_size);
        let retained_view = render
            .compositor
            .retained_static
            .as_ref()
            .expect("retained texture just ensured")
            .view()
            .clone();
        super::render_frame_window_contents(
            renderer,
            native,
            render,
            &retained_view,
            frame,
            inputs,
            false,
            true,
            neomacs_renderer_wgpu::ModeLineChromePass::Inline,
        )?;
        let cells = super::retained_static::build_filled_box_cursor_cells(
            frame,
            native.scale_factor as f32,
            &render.pointer_appearance,
        );
        if let Some(rs) = render.compositor.retained_static.as_mut() {
            rs.generation = render.compositor.current_scene_generation;
            rs.cursor_cells = cells;
        }
        detect_transitions(acquired, renderer, render, frame, accept_derived_effects);
        let hovered_scroll_bar = render.hovered_scroll_bar(frame);
        if let Some(rs) = render.compositor.retained_static.as_ref() {
            super::retained_static::composite_cursor_over_retained(
                renderer,
                rs.bind_group(),
                &rs.cursor_cells,
                composition_view,
                frame,
                inputs.present_mapping,
                cursor_visible,
                inputs.root_animated_cursor,
                hovered_scroll_bar,
                render.compositor.glyph_atlas.as_mut(),
            );
        }
        render.mark_active_visuals_dirty();
        return Ok(());
    }

    super::render_frame_window_contents(
        renderer,
        native,
        render,
        composition_view,
        frame,
        inputs,
        cursor_visible,
        true,
        neomacs_renderer_wgpu::ModeLineChromePass::Inline,
    )?;
    detect_transitions(acquired, renderer, render, frame, accept_derived_effects);
    render.mark_active_visuals_dirty();
    Ok(())
}

/// Measure this frame against the last presented one and start whatever motion
/// that implies.
///
/// Called from both strategies at the same point: after the content is drawn
/// and before anything is placed. The observations are drained here, not
/// earlier, because the surface-acquisition paths in the draw order can return
/// before this point — and an observation dropped on one of those would lose
/// the scroll measured at install, with no later chance to plan it.
/// Drain the observations measured at install and plan what they imply.
///
/// Takes the acquisition proof because the drain is one-shot: running it above
/// a surface-loss return would consume the scroll, reflow or text replacement
/// measured at install for a frame that is then abandoned, and no later frame
/// would get another chance to animate it.
fn detect_transitions(
    acquired: &super::surface::SurfaceAcquired,
    renderer: &mut WgpuRenderer,
    render: &mut GuiFrameRenderState,
    frame: &mut crate::core::frame_glyphs::FrameGlyphBuffer,
    accept_derived_effects: bool,
) {
    let pending_continuity = render.take_pending_continuity(acquired, accept_derived_effects);
    renderer.with_frame_effects(&mut render.compositor.renderer_effects, |renderer| {
        detect_frame_transitions(
            renderer,
            &mut render.compositor.transitions,
            &renderer.effects.clone(),
            frame,
            pending_continuity,
            &mut render.compositor.dirty,
        );
    });
}
