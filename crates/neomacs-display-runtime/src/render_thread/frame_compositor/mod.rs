//! Compositor-owned visual state for one top-level GUI frame.
//!
//! The compositor holds the immutable editor scene the render thread is
//! currently presenting, plus every piece of renderer-owned visual state
//! layered over it: retained scene textures, cursor visuals, child-frame
//! presentations, transitions, and media surfaces.
//!
//! GNU-compatible editor state stays authoritative and changes atomically;
//! nothing here mutates window geometry or re-runs Lisp. See
//! `tmp/neomacs-temporal-presentation-architecture.md` for the target
//! ownership model this module is being grown into.

use std::collections::{HashMap, HashSet};

use super::child_frames::ChildFrameManager;
use super::cursor::CursorState;
#[cfg(feature = "neo-term")]
use super::terminal_expansion::TerminalExpansion;
use super::transitions::TransitionState;
use crate::core::frame_glyphs::FrameGlyphBuffer;
#[cfg(feature = "video")]
use neomacs_display_protocol::types::VideoId;
use neomacs_renderer_wgpu::{FullFrameTexture, RendererFrameEffects, WgpuGlyphAtlas};

mod child_frames;
pub(in crate::render_thread) mod continuity;
mod coverage_retention;
mod cursor;
mod input_scroll;
pub(in crate::render_thread) mod layout_continuity;
pub(in crate::render_thread) mod layout_driver;
mod media;
pub(in crate::render_thread) mod motion;
mod overlays;

/// Pending compositor-layer cursor change not yet drawn by any frame.
///
/// Ordered by urgency so merging a discrete change (blink toggle or final
/// settled sample) never downgrades to paced motion:
/// - `PacedMotion`: intermediate interpolation sample while `is_animating()` is
///   still true; paced by `DemandReason::CursorMotion` (`Cadence::MaxRate`).
/// - `Immediate`: blink toggle, forced blink-on, or the final settled sample
///   when `is_animating()` transitions to false and `CursorMotion` is retracted;
///   owes an immediate `DemandReason::CursorAnimation` (`Cadence::NextPresentation`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::render_thread) enum CursorDirty {
    #[default]
    None,
    PacedMotion,
    Immediate,
}

/// Glyph composition and rendering state for a frame window.
pub(crate) struct FrameCompositor {
    pub current_frame: Option<FrameGlyphBuffer>,
    /// Image and video identities referenced by `current_frame`, captured at
    /// materialization/install so residency and video-visibility updates never
    /// rescan pure-text frames.
    pub(in crate::render_thread) current_frame_media: neomacs_display_protocol::FrameMediaInventory,
    pub(in crate::render_thread) input_scroll: input_scroll::InputScroll,
    /// Certified scroll coverage kept alive across publishes that carry no
    /// fresh surface; see [`coverage_retention`]. Refreshed on every install,
    /// read by input-driven scrolling and the retained-scroll raster.
    pub(in crate::render_thread) coverage_retention: coverage_retention::CoverageRetention,
    /// Video identities present in the root or any accepted child
    /// presentation. Rebuilt only when editor presentation data changes, so
    /// decoder wakeups do not rescan every glyph at video frame rate.
    #[cfg(feature = "video")]
    visible_videos: HashSet<VideoId>,
    /// Unique generation of the composed editor scene. Frame replacement and
    /// renderer-owned terminal replacement both advance it, so face
    /// aggregation and retained-static rendering cannot observe stale state.
    pub current_scene_generation: u64,
    /// Renderer-owned terminal contribution, kept out of the immutable editor
    /// frame and composed only into render clones.
    #[cfg(feature = "neo-term")]
    pub(super) terminal_expansion: TerminalExpansion,
    /// Row damage paired with `current_frame` (built from the same
    /// FrameDisplayState that frame was materialized from). Set only
    /// together with the frame via `set_current_frame` so a summary can
    /// never describe a different frame than the glyphs it accompanies.
    pub current_row_damage: Option<neomacs_renderer_wgpu::FrameRowDamage>,
    pub child_frames: ChildFrameManager,
    hidden_child_frames: HashSet<u64>,
    pub(super) pending_child_frame_removals_to_present: Vec<u64>,
    pub glyph_atlas: Option<WgpuGlyphAtlas>,
    /// Content of the scene changed: the next frame must repaint layers.
    pub dirty: bool,
    /// Only the primary cursor layer changed (blink, motion, or size). The composite fast
    /// path reproduces such a frame from the retained scene, so this asks for
    /// a cursor-only frame rather than a repaint. Kept separate from `dirty`
    /// because anything that sets `dirty` outranks it in the demand model.
    pub(super) cursor_dirty: CursorDirty,
    pub(super) visual_cursors: HashMap<i64, CursorState>,
    pub renderer_effects: RendererFrameEffects,
    pub transitions: TransitionState,
    /// Retained cursorless static scene for the compositor-only fast path
    /// (frame scheduling plan, Stage 4). Built lazily from the current frame
    /// and reused across cursor-only frames; invalidated on any full render.
    pub(super) retained_static: Option<RetainedStatic>,
    pub(super) retained_scroll: Option<super::render_pass::RetainedScroll>,
    /// Anchors and imprints of the presentation most recently *installed*,
    /// waiting to become the baseline if and when it is composed. Separate from
    /// the baseline pair below for the same reason `baseline` is separate from
    /// `current_frame`: an install that no frame draws must not displace what
    /// the next measurement compares against.
    pub(super) incoming_scroll_anchors: ScrollAnchorsByWindow,
    pub(super) incoming_reflow_imprints: ReflowImprintsByWindow,
    /// Scroll anchors of the presentation currently displayed.
    ///
    /// Retained instead of its glyph rows: a materialized frame carries no
    /// rows, and this is the whole of what measuring a scroll against the next
    /// presentation needs.
    pub(super) scroll_anchors: ScrollAnchorsByWindow,
    /// Row imprints of the presentation currently displayed, for measuring a
    /// reflow against the next one.
    pub(super) reflow_imprints: ReflowImprintsByWindow,
    /// Facts measured at the most recent install, consumed exactly once.
    pub(super) pending: PendingContinuity,
    /// What the continuity measurements compare the next presentation against.
    ///
    /// Deliberately NOT `current_frame`. Presentations are installed one at a
    /// time but composed in batches: `poll_frame` drains the whole channel, so
    /// when two commits arrive between ticks the first is installed, measured,
    /// and retired without a frame ever being drawn from it. Measuring against
    /// `current_frame` would then compare the second commit against the first,
    /// and the motion the user actually sees — from the last frame on screen to
    /// the next one — would be measured against a presentation nobody saw. Worse,
    /// the first commit's own observations are cleared by the second's
    /// measurement pass, so a scroll, a text replacement or a reflow that
    /// happened simply never animates.
    ///
    /// This advances only when a frame is composed, so it always names the
    /// pixels that were last on screen. `observe_theme_change` was already
    /// sticky for exactly this reason; this makes the other four correct too,
    /// rather than each carrying its own workaround.
    pub(super) baseline: Option<MeasurementBaseline>,
    /// How a surface point maps into the presentation currently displayed.
    ///
    /// Built alongside the composition it describes, so hit testing asks about
    /// the pixels that were actually drawn. `None` before the first install;
    /// while nothing is in motion it is the settled projection, which maps by
    /// identity — the ordinary case, not a fallback.
    pub(super) interaction: Option<neomacs_display_protocol::InteractionProjection>,
    /// How panes should travel, from the current quality policy.
    pub(super) pane_motion: crate::render_thread::render_quality::LayoutMotionSpec,
    /// How child frames live and die, from the current quality policy.
    pub(super) child_frame_motion: crate::render_thread::render_quality::ChildFrameMotionSpecs,
    /// What the compositor is doing about the layout: settled, or carrying the
    /// panes between two of them. A state machine rather than an `Option`,
    /// because every question about it is then a `match` the compiler requires
    /// — see [`layout_driver`].
    pub(super) layout: layout_driver::LayoutDriver,
}

/// What the compositor measured when the current presentation was installed.
///
/// Taken by value when a frame consumes it, not borrowed. `detect_frame_transitions`
/// runs on *every* render pass, not once per install, so an observation left in
/// place would be seen again by the next pass over the same retained presentation.
/// That would re-arm every effect (each trigger drops its old entry and pushes a
/// fresh start time), and each re-arm reports `needs_redraw`, which marks the frame
/// dirty and schedules another pass — a loop that sustains itself with no editor
/// activity at all. Draining at the point of consumption is what makes this path
/// safe to derive effects from.
#[derive(Default)]
pub(in crate::render_thread) struct PendingContinuity {
    pub(in crate::render_thread) scrolls: Vec<continuity::ScrollObservation>,
    /// Windows showing text they were not showing before.
    pub(in crate::render_thread) shown_text_replaced: Vec<continuity::ShownTextReplaced>,
    /// Windows whose rows were displaced by an edit.
    pub(in crate::render_thread) reflows: Vec<continuity::ReflowObservation>,
    /// Whether the frame's selection moved to another window.
    pub(in crate::render_thread) selection: Option<continuity::selection::SelectionObservation>,
    /// Whether the frame's theme changed.
    ///
    /// Sticky until consumed: a theme change detected on a presentation that is
    /// then superseded before any frame draws must not be lost, or the user
    /// changes theme and sees no transition.
    pub(in crate::render_thread) theme: Option<continuity::theme::ThemeChange>,
    /// Whether this frame's quality plan admits compositor-derived effects. A
    /// reduced-quality plan measures the same facts but animates none of them.
    pub(in crate::render_thread) accept_derived_effects: bool,
}

/// The last *composed* presentation, reduced to what the measurements read.
///
/// A whole `FrameGlyphBuffer` would carry every glyph; these two fields are the
/// entirety of what diffing two presentations needs.
pub(in crate::render_thread) struct MeasurementBaseline {
    /// Which presentation this describes, so a repeated composition of the same
    /// one does not re-promote and lose the anchors it is supposed to hold.
    pub(in crate::render_thread) presentation: neomacs_display_protocol::PresentationId,
    pub(in crate::render_thread) window_infos:
        Vec<neomacs_display_protocol::frame_glyphs::WindowInfo>,
    pub(in crate::render_thread) background: neomacs_display_protocol::types::Color,
}

/// Row imprints keyed by the window that offered them.
pub(in crate::render_thread) type ReflowImprintsByWindow = std::collections::HashMap<
    neomacs_display_protocol::types::DisplayWindowId,
    Vec<continuity::reflow::RowImprint>,
>;

/// Scroll anchors keyed by the window that offered them.
pub(in crate::render_thread) type ScrollAnchorsByWindow = std::collections::HashMap<
    neomacs_display_protocol::types::DisplayWindowId,
    Vec<continuity::scroll::RowAnchor>,
>;

impl FrameCompositor {
    /// A compositor holding no scene yet.
    ///
    /// `glyph_atlas` is `None` before the wgpu device exists (and again after
    /// device loss); every other field starts empty, so this is the single
    /// construction path for both frame-render-state constructors.
    pub(super) fn new(glyph_atlas: Option<WgpuGlyphAtlas>) -> Self {
        Self {
            current_frame: None,
            current_frame_media: neomacs_display_protocol::FrameMediaInventory::default(),
            input_scroll: input_scroll::InputScroll::default(),
            coverage_retention: coverage_retention::CoverageRetention::default(),
            #[cfg(feature = "video")]
            visible_videos: HashSet::new(),
            current_scene_generation: 0,
            #[cfg(feature = "neo-term")]
            terminal_expansion: TerminalExpansion::default(),
            current_row_damage: None,
            child_frames: ChildFrameManager::new(),
            hidden_child_frames: HashSet::new(),
            pending_child_frame_removals_to_present: Vec::new(),
            glyph_atlas,
            dirty: false,
            cursor_dirty: CursorDirty::None,
            visual_cursors: HashMap::new(),
            renderer_effects: RendererFrameEffects::default(),
            transitions: TransitionState::default(),
            retained_static: None,
            retained_scroll: None,
            incoming_scroll_anchors: ScrollAnchorsByWindow::default(),
            incoming_reflow_imprints: ReflowImprintsByWindow::default(),
            scroll_anchors: ScrollAnchorsByWindow::default(),
            reflow_imprints: ReflowImprintsByWindow::default(),
            baseline: None,
            interaction: None,
            pane_motion: crate::render_thread::render_quality::LayoutMotionSpec::INSTANT,
            child_frame_motion:
                crate::render_thread::render_quality::ChildFrameMotionSpecs::INSTANT,
            layout: layout_driver::LayoutDriver::default(),
            pending: PendingContinuity::default(),
        }
    }
}

/// Backing picture for [`RetainedStatic`].
pub(super) enum RetainedSceneSource {
    /// Unpooled full-frame texture owned directly by `RetainedStatic`,
    /// holding the complete cursorless scene (root glyphs + static chrome).
    Owned {
        texture: FullFrameTexture,
        bind_group: wgpu::BindGroup,
    },
    /// Cursorless root-glyph scene shared zero-copy from `CompositionRing`
    /// (#607 Stage 2B). When `includes_chrome` is `true`, the frame had no
    /// static chrome overlays beyond root glyphs and can composite directly;
    /// when `false`, the first `CompositeOnly` frame upgrades to `Owned` by
    /// blitting this lease and drawing static chrome without re-running the
    /// root glyph pipeline.
    ///
    /// **GPU-budget ownership**: `lease` is a reference-counted handle to a
    /// `SnapshotPool` slot whose bytes remain owned and charged under
    /// `GpuBudget::pooled_bytes()` for as long as any clone of the lease is
    /// outstanding. `RetainedStatic::unpooled_texture()` therefore returns
    /// `None` for `SharedRoot` so `report_unpooled_gpu_textures` never
    /// double-counts it as `UnpooledTexture::RetainedStaticScene` (and dropping
    /// the last clone automatically returns the slot to the pool without
    /// under-counting).
    SharedRoot {
        lease: neomacs_renderer_wgpu::SnapshotLease,
        includes_chrome: bool,
    },
}

/// Snapshot of static root backdrop-blur materials baked into a
/// [`RetainedStatic`] texture. Comparing this stamp guarantees that any
/// change to mode-line or inactive-window blur parameters invalidates the
/// retained texture immediately, even when `scene_generation` is unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::render_thread) struct RetainedBlurStamp {
    pub(in crate::render_thread) mode_line: neomacs_display_protocol::SurfaceBackdropBlur,
    pub(in crate::render_thread) inactive_windows: neomacs_display_protocol::SurfaceBackdropBlur,
    pub(in crate::render_thread) glass_edge_opacity_bits: u32,
}

impl RetainedBlurStamp {
    pub(in crate::render_thread) fn from_effects(
        effects: &neomacs_display_protocol::EffectsConfig,
    ) -> Self {
        let mode_line = effects
            .backdrop_blur
            .mode_line_material(&effects.frosted_glass);
        let inactive_windows = effects.backdrop_blur.inactive_window_material();
        let glass_edge_opacity = if mode_line.is_enabled() {
            if effects.backdrop_blur.enabled && effects.backdrop_blur.mode_line {
                effects.backdrop_blur.tint_opacity.clamp(0.05, 1.0)
            } else {
                effects.frosted_glass.opacity.clamp(0.0, 1.0)
            }
        } else {
            0.0
        };
        Self {
            mode_line,
            inactive_windows,
            glass_edge_opacity_bits: glass_edge_opacity.to_bits(),
        }
    }

    pub(in crate::render_thread) const fn is_active(self) -> bool {
        self.mode_line.is_enabled() || self.inactive_windows.is_enabled()
    }

    pub(in crate::render_thread) const fn glass_edge_opacity(self) -> f32 {
        f32::from_bits(self.glass_edge_opacity_bits)
    }
}

/// A cursorless render of the current scene, retained across cursor-only
/// frames so an ambient cursor effect composites over it instead of
/// re-running the glyph pipeline. Validity is generation-, size-, and
/// blur-stamp-keyed.
pub(crate) struct RetainedStatic {
    pub(super) source: RetainedSceneSource,
    /// `current_scene_generation` this was built from; a new scene commit
    /// bumps that stamp and invalidates this.
    pub(super) generation: u64,
    /// Root backdrop-blur materials baked into `source` (`Default` when none).
    pub(super) blur_stamp: RetainedBlurStamp,
    /// Per-filled-box-cursor single-glyph mini-frames, built once per
    /// generation so the composite path re-renders each cursor cell (box plus
    /// inverse-video character) without cloning the frame's font tables every
    /// frame. The box color still cycles: it is recomputed from the frame
    /// sample time inside `emit_cursor_visual`, not baked here.
    pub(super) cursor_cells: Vec<RetainedCursorCell>,
}

/// A retained single-glyph mini-frame for one filled-box cursor cell, plus the
/// physical-pixel scissor rect it is drawn within.
pub(crate) struct RetainedCursorCell {
    pub(super) mini: crate::core::frame_glyphs::FrameGlyphBuffer,
    pub(super) scissor: (u32, u32, u32, u32),
}

impl RetainedStatic {
    pub(super) fn new(texture: FullFrameTexture, bind_group: wgpu::BindGroup) -> Self {
        Self {
            source: RetainedSceneSource::Owned {
                texture,
                bind_group,
            },
            // Sentinel: no valid scene captured yet, forcing a build on the
            // first fast-path frame.
            generation: u64::MAX,
            blur_stamp: RetainedBlurStamp::default(),
            cursor_cells: Vec::new(),
        }
    }

    pub(super) fn from_shared_root(
        lease: neomacs_renderer_wgpu::SnapshotLease,
        includes_chrome: bool,
        generation: u64,
        cursor_cells: Vec<RetainedCursorCell>,
    ) -> Self {
        Self {
            source: RetainedSceneSource::SharedRoot {
                lease,
                includes_chrome,
            },
            generation,
            blur_stamp: RetainedBlurStamp::default(),
            cursor_cells,
        }
    }

    pub(super) fn size(&self) -> neomacs_renderer_wgpu::SnapshotSize {
        match &self.source {
            RetainedSceneSource::Owned { texture, .. } => texture.size(),
            RetainedSceneSource::SharedRoot { lease, .. } => lease.size(),
        }
    }

    pub(super) fn view(&self) -> &wgpu::TextureView {
        match &self.source {
            RetainedSceneSource::Owned { texture, .. } => texture.view(),
            RetainedSceneSource::SharedRoot { lease, .. } => lease.view(),
        }
    }

    pub(super) fn bind_group(&self) -> &wgpu::BindGroup {
        match &self.source {
            RetainedSceneSource::Owned { bind_group, .. } => bind_group,
            RetainedSceneSource::SharedRoot { lease, .. } => lease.bind_group(),
        }
    }

    pub(super) fn unpooled_texture(&self) -> Option<&FullFrameTexture> {
        match &self.source {
            RetainedSceneSource::Owned { texture, .. } => Some(texture),
            RetainedSceneSource::SharedRoot { .. } => None,
        }
    }

    pub(super) fn is_owned_at(&self, size: neomacs_renderer_wgpu::SnapshotSize) -> bool {
        matches!(
            &self.source,
            RetainedSceneSource::Owned { texture, .. } if texture.size() == size
        )
    }

    pub(super) fn is_ready_for_composite(
        &self,
        generation: u64,
        size: neomacs_renderer_wgpu::SnapshotSize,
        blur_stamp: RetainedBlurStamp,
    ) -> bool {
        self.generation == generation
            && self.size() == size
            && self.blur_stamp == blur_stamp
            && match &self.source {
                RetainedSceneSource::Owned { .. } => true,
                RetainedSceneSource::SharedRoot {
                    includes_chrome, ..
                } => *includes_chrome,
            }
    }
}
