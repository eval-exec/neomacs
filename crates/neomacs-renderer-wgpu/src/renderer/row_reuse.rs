//! Per-row vertex reuse for the text tessellation pipeline.
//!
//! The layout engine marks rows it reused (`RowDamage::Reused` /
//! `ReusedShifted`) on each authoritative `GlyphRow`. Display-runtime summarizes that
//! into a [`FrameRowDamage`] built from the SAME `FrameDisplayState` instance
//! that produced the frame's `FrameGlyphBuffer`, and hands both to
//! `render_frame_glyphs` together. When a row's damage says "reused" and every
//! defensive key matches, the renderer splices the previous frame's cached
//! text vertex streams for that row into the current frame's arenas instead of
//! re-tessellating (atlas lookups, subpixel binning, vertex building).
//!
//! Safe-bail philosophy: ANY doubt tessellates fresh. A missed invalidation
//! corrupts pixels; an extra bail only costs performance. Reuse keys:
//!
//! - row content hash (`GlyphRow::hash`, FNV, from the damage summary)
//! - resolved scale factor (bit-exact)
//! - window origin (frame-absolute bounds x/y, bit-exact)
//! - row y (bit-exact; for shifted rows `cached_y + dvpos` must equal the
//!   current row y bit-for-bit so splices stay byte-identical)
//! - the glyph atlas eviction generation (MANDATORY: cached vertices embed
//!   atlas UVs; any page eviction/reset invalidates them), plus a per-entry
//!   revalidate-and-pin so pages a spliced row samples cannot be evicted
//!   mid-frame
//! - no row containing the active cursor (inverse-video fg/bg swap is baked
//!   into vertices), no frame-global vertex-mutating effects (text fade,
//!   mode-line fade, line animations)
//! - `ReusedShifted` additionally requires the physical shift to be exactly
//!   integral AND a power-of-two scale factor, so `position + dvpos` is
//!   bit-exact against fresh tessellation. Rows are captured VERBATIM-ONLY
//!   (never spliced shifted) when any glyph's face has a background gradient
//!   (the sampled color is a function of the glyph's y, which the row hash
//!   does not cover) or when any glyph's extent touches/crosses its clip
//!   band edge (the y-trim depends on absolute y vs the band).
//!
//! Residual caveat (documented, accepted): even under the power-of-two scale
//! gate, a shifted splice can diverge from fresh tessellation by 1 ULP — and
//! thus one subpixel bin — when the baseline y is not exactly representable
//! on the dyadic lattice (layout's `baseline + dvpos` addition may round
//! differently from our `position + dvpos`). The row-y key catches cell-y
//! drift but not baseline-only rounding; the divergence is at most one
//! subpixel rasterization bin.
//!
//! Cached rows depend on one layout-side invariant that cannot be keyed here:
//! when layout marks a row `Reused`, the face ids referenced by that row
//! resolve to the same visuals in this frame's face table (the layout fast
//! paths re-register reused faces and reserve their id range).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use neomacs_display_protocol::frame_glyphs::{FrameGlyph, FrameGlyphBuffer};
use neomacs_display_protocol::glyph_matrix::{FrameDisplayState, RowDamage};

use super::super::glyph_atlas::AnyAtlasEntry;
use super::super::vertex::{CoverageGlyphVertex, GlyphVertex};
use super::glyphs::RenderedCharBounds;

// ---------------------------------------------------------------------------
// Cross-crate input contract (built by display-runtime, consumed here)
// ---------------------------------------------------------------------------

/// Per-frame row damage summary. MUST be built from exactly the
/// `FrameDisplayState` that was materialized into the accompanying
/// `FrameGlyphBuffer` (frame coherence); pairing a summary from frame N with
/// glyphs from frame N+1 yields stale reuse.
#[derive(Debug, Default, Clone)]
pub struct FrameRowDamage {
    /// Keyed by the window id glyphs carry (`DisplayWindowId::get()`).
    pub windows: HashMap<i64, WindowRowDamage>,
}

/// Row damage for one window, indexed by matrix row.
#[derive(Debug, Default, Clone)]
pub struct WindowRowDamage {
    pub rows: Vec<RowDamageInfo>,
}

/// Damage + identity for one matrix row.
#[derive(Debug, Clone, Copy)]
pub struct RowDamageInfo {
    pub damage: RowDamage,
    /// `GlyphRow::hash` (FNV over row content). 0 = absent → never reused.
    pub row_hash: u64,
}

impl FrameRowDamage {
    /// Build the summary from the same authoritative rows that materialize the
    /// presentation. A row's hash and provenance can therefore never be
    /// paired with different vector indices.
    pub fn from_display_state(state: &FrameDisplayState) -> Self {
        let mut windows = HashMap::new();
        for entry in &state.window_matrices {
            let rows = entry
                .matrix
                .rows
                .iter()
                .enumerate()
                .map(|(idx, row)| RowDamageInfo {
                    damage: entry.matrix.row_damage(idx),
                    row_hash: row.hash,
                })
                .collect();
            windows.insert(entry.window_id.get(), WindowRowDamage { rows });
        }
        Self { windows }
    }

    fn row(&self, window_id: i64, row: u32) -> Option<&RowDamageInfo> {
        self.windows.get(&window_id)?.rows.get(row as usize)
    }

    /// Invalidate only the rows pre-indexed by pointer-map publication.
    pub fn invalidate_pointer_rows(
        &mut self,
        rows: &[neomacs_display_protocol::PresentedPointerDamageRow],
    ) -> usize {
        for row in rows {
            if let Some(info) = self
                .windows
                .get_mut(&row.window_id().get())
                .and_then(|window| window.rows.get_mut(row.row() as usize))
            {
                info.damage = RowDamage::New;
            }
        }
        rows.len()
    }
}

// ---------------------------------------------------------------------------
// Row identity and chunking
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct RowKey {
    pub(super) frame_id: u64,
    pub(super) window_id: i64,
    pub(super) row: u32,
    /// Which text pass the row was chunked in. Chrome rows are never cached
    /// today (layout marks them New), but keying the pass makes cross-pass
    /// collisions structurally impossible.
    pub(super) overlay: bool,
}

/// A run of consecutive glyphs belonging to one (window, row) in one text
/// pass. `glyphs` is a range over the frame's flat glyph array; non-Char
/// glyphs inside the range are ignored by tessellation, exactly as the
/// pre-chunking loop ignored them.
#[derive(Debug, Clone)]
pub(super) struct RowChunk {
    pub(super) key: RowKey,
    pub(super) glyphs: Range<usize>,
    /// Row y of the first Char glyph (frame-absolute logical px).
    pub(super) row_y: f32,
    /// False when this (window, row) appeared in more than one run — the
    /// glyph stream is then not row-contiguous and the row is never cached.
    pub(super) cacheable: bool,
}

/// Whether a glyph is an inline media glyph (`Image`, `Video`, `Xwidget`,
/// `Surface`) that must paint in left-to-right row order alongside adjacent
/// text (GNU `draw_glyphs`, `src/xdisp.c:32117-32119`).
pub(super) fn is_inline_media_glyph(glyph: &FrameGlyph) -> bool {
    matches!(
        glyph,
        FrameGlyph::Image { .. }
            | FrameGlyph::Video { .. }
            | FrameGlyph::Xwidget { .. }
            | FrameGlyph::Surface { .. }
    )
}

/// One ordered paint segment produced by [`plan_row_order`] for a single
/// overlay/non-overlay pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RowOrderPlanSegment {
    /// A contiguous slice of [`RowChunk`]s to tessellate/splice and draw.
    Text { chunk_range: Range<usize> },
    /// A slice of `frame_glyphs.glyphs` containing inline media glyphs for
    /// this pass, painted in left-to-right order between surrounding text runs.
    Media { glyph_indices: Range<usize> },
}

/// Text row chunks plus alternating text/media paint segments for one pass.
pub(super) struct RowOrderPlan {
    pub(super) chunks: Vec<RowChunk>,
    pub(super) segments: Vec<RowOrderPlanSegment>,
}

/// Resolved draw segments after assembling [`RowOrderPlan`] into a pass's
/// vertex streams. Every [`RowOrderDrawSegment::Text`] indexes directly into
/// the single per-pass vertex buffer uploads without extra uploads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RowOrderDrawSegment {
    Text {
        mask_range: Range<usize>,
        transparent_mask_range: Range<usize>,
        subpixel_range: Range<usize>,
        color_range: Range<usize>,
    },
    Media {
        glyph_indices: Range<usize>,
    },
}

/// Group the pass's Char glyphs into per-row chunks while partitioning around
/// inline media glyphs (`Image`, `Video`, `Xwidget`, `Surface`) of the same
/// pass so text before a media glyph paints before it and text after it paints
/// over it, matching GNU `draw_glyphs` (`src/xdisp.c:32117-32119`).
///
/// When a pass contains no inline media glyphs, this produces the exact same
/// single-segment chunk list as [`chunk_text_rows`] with zero overhead.
pub(super) fn plan_row_order(
    glyphs: &[FrameGlyph],
    want_overlay: bool,
    frame_id: u64,
) -> RowOrderPlan {
    let mut chunks: Vec<RowChunk> = Vec::new();
    let mut segments: Vec<RowOrderPlanSegment> = Vec::new();
    let mut seen: HashSet<RowKey> = HashSet::new();
    let mut duplicated: HashSet<RowKey> = HashSet::new();
    let mut open_text_start: Option<usize> = None;
    let mut open_media: Option<Range<usize>> = None;

    for (i, glyph) in glyphs.iter().enumerate() {
        if is_inline_media_glyph(glyph) && glyph.is_overlay() == want_overlay {
            if let Some(chunk_start) = open_text_start.take()
                && chunk_start < chunks.len()
            {
                segments.push(RowOrderPlanSegment::Text {
                    chunk_range: chunk_start..chunks.len(),
                });
            }
            match open_media {
                Some(ref mut range) => range.end = i + 1,
                None => open_media = Some(i..i + 1),
            }
            continue;
        }

        let FrameGlyph::Char {
            window_id,
            slot_id,
            row_role,
            y,
            ..
        } = glyph
        else {
            continue;
        };
        if row_role.is_chrome() != want_overlay {
            continue;
        }

        let had_media_barrier = if let Some(media_range) = open_media.take() {
            segments.push(RowOrderPlanSegment::Media {
                glyph_indices: media_range,
            });
            true
        } else {
            false
        };

        let key = RowKey {
            frame_id,
            window_id: window_id.get(),
            row: slot_id.row,
            overlay: want_overlay,
        };
        if open_text_start.is_none() {
            open_text_start = Some(chunks.len());
        }
        match chunks.last_mut() {
            Some(last) if !had_media_barrier && last.key == key => {
                last.glyphs.end = i + 1;
            }
            _ => {
                if !seen.insert(key) {
                    duplicated.insert(key);
                }
                chunks.push(RowChunk {
                    key,
                    glyphs: i..i + 1,
                    row_y: *y,
                    cacheable: true,
                });
            }
        }
    }

    if let Some(chunk_start) = open_text_start.take()
        && chunk_start < chunks.len()
    {
        segments.push(RowOrderPlanSegment::Text {
            chunk_range: chunk_start..chunks.len(),
        });
    }
    if let Some(media_range) = open_media.take() {
        segments.push(RowOrderPlanSegment::Media {
            glyph_indices: media_range,
        });
    }

    if !duplicated.is_empty() {
        for chunk in &mut chunks {
            if duplicated.contains(&chunk.key) {
                chunk.cacheable = false;
            }
        }
    }

    RowOrderPlan { chunks, segments }
}

/// Group the pass's Char glyphs into per-row chunks, in encounter order.
#[cfg(test)]
pub(super) fn chunk_text_rows(
    glyphs: &[FrameGlyph],
    want_overlay: bool,
    frame_id: u64,
) -> Vec<RowChunk> {
    plan_row_order(glyphs, want_overlay, frame_id).chunks
}

// ---------------------------------------------------------------------------
// Streams, cache, stats
// ---------------------------------------------------------------------------

/// The four text tessellation output streams plus the diagnostic bounds.
#[derive(Default)]
pub(super) struct RowStreams {
    pub(super) mask: Vec<(AnyAtlasEntry, [CoverageGlyphVertex; 6])>,
    pub(super) transparent_mask: Vec<(AnyAtlasEntry, [CoverageGlyphVertex; 6])>,
    pub(super) subpixel: Vec<(AnyAtlasEntry, [CoverageGlyphVertex; 6])>,
    pub(super) color: Vec<(AnyAtlasEntry, [GlyphVertex; 6])>,
    pub(super) bounds: Vec<RenderedCharBounds>,
}

impl RowStreams {
    fn lens(&self) -> (usize, usize, usize, usize, usize) {
        (
            self.mask.len(),
            self.transparent_mask.len(),
            self.subpixel.len(),
            self.color.len(),
            self.bounds.len(),
        )
    }

    /// Clone the segment appended after `marks` into a standalone RowStreams.
    fn segment_since(&self, marks: (usize, usize, usize, usize, usize)) -> RowStreams {
        RowStreams {
            mask: self.mask[marks.0..].to_vec(),
            transparent_mask: self.transparent_mask[marks.1..].to_vec(),
            subpixel: self.subpixel[marks.2..].to_vec(),
            color: self.color[marks.3..].to_vec(),
            bounds: self.bounds[marks.4..].to_vec(),
        }
    }

    /// Append `row`'s streams shifted down by `dy` logical px. `dy == 0.0`
    /// appends byte-identical copies.
    fn append_shifted(&mut self, row: &RowStreams, dy: f32, include_bounds: bool) {
        if dy == 0.0 {
            self.mask.extend_from_slice(&row.mask);
            self.transparent_mask
                .extend_from_slice(&row.transparent_mask);
            self.subpixel.extend_from_slice(&row.subpixel);
            self.color.extend_from_slice(&row.color);
            if include_bounds {
                self.bounds.extend_from_slice(&row.bounds);
            }
            return;
        }
        for &(entry, verts) in &row.mask {
            self.mask.push((entry, shift_subpixel_quad(verts, dy)));
        }
        for &(entry, verts) in &row.transparent_mask {
            self.transparent_mask
                .push((entry, shift_subpixel_quad(verts, dy)));
        }
        for &(entry, verts) in &row.subpixel {
            self.subpixel.push((entry, shift_subpixel_quad(verts, dy)));
        }
        for &(entry, verts) in &row.color {
            self.color.push((entry, shift_glyph_quad(verts, dy)));
        }
        if include_bounds {
            for bounds in &row.bounds {
                let mut shifted = bounds.clone();
                shifted.geometry = shifted.geometry.translated_y(dy);
                self.bounds.push(shifted);
            }
        }
    }

    fn entries(&self) -> impl Iterator<Item = AnyAtlasEntry> + '_ {
        self.mask
            .iter()
            .map(|&(e, _)| e)
            .chain(self.transparent_mask.iter().map(|&(e, _)| e))
            .chain(self.subpixel.iter().map(|&(e, _)| e))
            .chain(self.color.iter().map(|&(e, _)| e))
    }
}

fn shift_glyph_quad(mut verts: [GlyphVertex; 6], dy: f32) -> [GlyphVertex; 6] {
    for v in &mut verts {
        v.position[1] += dy;
    }
    verts
}

fn shift_subpixel_quad(mut verts: [CoverageGlyphVertex; 6], dy: f32) -> [CoverageGlyphVertex; 6] {
    for v in &mut verts {
        v.position[1] += dy;
    }
    verts
}

pub(super) struct CachedRow {
    row_hash: u64,
    scale_bits: u32,
    origin_bits: (u32, u32),
    row_y_bits: u32,
    atlas_generation: u64,
    font_bindings_identity: super::super::glyph_atlas::FrameFontBindingsIdentity,
    /// Row may only be reused at its captured y (dy == 0): it contains
    /// y-dependent vertex data the row hash does not cover (gradient-face
    /// background samples, clip-band y-trims).
    verbatim_only: bool,
    /// Whether `streams.bounds` was populated when this row was captured.
    /// If runtime debug tracing is enabled later, rows captured without bounds
    /// bail so overlap/alignment diagnostics stay complete.
    has_debug_bounds: bool,
    streams: RowStreams,
    tick: u64,
}

/// Retained per-(frame, window, row) tessellation output from earlier frames.
///
/// Entries are partitioned by frame_id; if a frame_id were ever reused across
/// a compositor teardown/recreate, a surviving entry could meet a fresh atlas
/// whose eviction_generation restarted at 0 — revalidate_and_pin's
/// page-generation check is the backstop.
#[derive(Default)]
pub(crate) struct RowReuseCache {
    rows: HashMap<RowKey, CachedRow>,
    staged: Vec<(RowKey, CachedRow)>,
    tick: u64,
}

/// Entries untouched for this many commits are pruned (closed windows/frames).
const CACHE_STALE_TICKS: u64 = 600;

impl RowReuseCache {
    pub(super) fn stage(&mut self, captures: Vec<(RowKey, CachedRow)>) {
        self.staged.extend(captures);
    }

    /// Commit this frame's staged rows; prune entries no frame has refreshed
    /// for a long time.
    pub(super) fn commit_frame(&mut self) {
        self.tick += 1;
        let tick = self.tick;
        for (key, mut row) in self.staged.drain(..) {
            row.tick = tick;
            self.rows.insert(key, row);
        }
        if self.tick.is_multiple_of(64) {
            self.rows
                .retain(|_, row| tick.saturating_sub(row.tick) < CACHE_STALE_TICKS);
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }
}

/// Per-frame text-row reuse counters (reset each frame).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RowReuseStats {
    /// Rows tessellated from scratch (including bailed rows).
    pub rows_tessellated: usize,
    /// Rows spliced verbatim from the cache.
    pub rows_reused_verbatim: usize,
    /// Rows spliced with an integral vertical shift.
    pub rows_reused_shifted: usize,
    /// Rows whose damage said reusable but a defensive key failed.
    pub reuse_bails: usize,
}

// ---------------------------------------------------------------------------
// Per-pass reuse context and the assembly driver
// ---------------------------------------------------------------------------

/// Everything the classifier needs that is constant across one text pass.
pub(super) struct ReusePassCtx<'a> {
    pub(super) damage: Option<&'a FrameRowDamage>,
    pub(super) scale_bits: u32,
    /// `scale_factor` is a power of two (mantissa zero) — required for
    /// bit-exact shifted splices.
    pub(super) scale_pow2: bool,
    pub(super) scale_factor: f32,
    pub(super) atlas_generation: u64,
    pub(super) font_bindings_identity: super::super::glyph_atlas::FrameFontBindingsIdentity,
    /// The active cursor's row, if any: vertices there carry the
    /// inverse-video swap and are never cached or spliced.
    pub(super) cursor_row: Option<(i64, u32)>,
    /// Frame-global vertex-mutating effects (text fade, mode-line fade, line
    /// animations) are active: all reuse and capture is disabled.
    pub(super) global_effects_active: bool,
    /// Rows whose glyphs receive transient pointer paint. Other rows remain
    /// eligible for ordinary reuse in the same frame.
    pub(super) invalidated_rows: Option<&'a HashSet<RowKey>>,
    /// Window id → frame-absolute bounds origin bits, from `window_infos`.
    pub(super) window_origins: &'a HashMap<i64, (u32, u32)>,
    /// Capture rows for future reuse (false for the chrome/overlay pass —
    /// chrome rows are always `RowDamage::New`).
    pub(super) allow_store: bool,
    /// Whether runtime debug tracing requires per-glyph overlap/alignment
    /// bounds (`tracing::enabled!(tracing::Level::DEBUG)`).
    pub(super) collect_debug_bounds: bool,
}

/// Per-row facts only the tessellator can observe, reported back so the
/// capture can key them.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct RowTessellation {
    /// A glyph's vertex data depended on its absolute y beyond the row hash
    /// (gradient-face background sample, clip-band y-trim/edge-touch): the
    /// captured row must never be spliced shifted.
    pub(super) verbatim_only: bool,
}

/// The tessellation backend the driver drives. Production implements this
/// over the real atlas path; tests substitute a deterministic fake so the
/// classifier/splice/assembly pipeline is exercised CPU-only.
pub(super) trait RowTessellator {
    /// Verify a cached atlas entry still points at live texels and pin its
    /// page for this frame so mid-frame eviction cannot invalidate it.
    fn revalidate_and_pin(&mut self, entry: AnyAtlasEntry) -> bool;
    /// Tessellate the chunk's glyphs, appending to `out`.
    fn tessellate(&mut self, chunk: &RowChunk, out: &mut RowStreams) -> RowTessellation;
}

enum RowPlan {
    Tessellate { bailed: bool },
    Splice { dy: f32 },
}

fn classify(chunk: &RowChunk, ctx: &ReusePassCtx<'_>, cache: &RowReuseCache) -> RowPlan {
    let tess = |bailed| RowPlan::Tessellate { bailed };

    let Some(damage) = ctx.damage else {
        return tess(false);
    };
    let Some(info) = damage.row(chunk.key.window_id, chunk.key.row) else {
        return tess(false);
    };
    let dvpos = match info.damage {
        RowDamage::New => return tess(false),
        RowDamage::Reused => 0.0f32,
        RowDamage::ReusedShifted { dvpos } => dvpos.get(),
    };

    // From here on the layout says the row is reusable; every early return is
    // a counted bail.
    if ctx.global_effects_active
        || ctx
            .invalidated_rows
            .is_some_and(|rows| rows.contains(&chunk.key))
        || !chunk.cacheable
        || info.row_hash == 0
    {
        return tess(true);
    }
    if ctx.cursor_row == Some((chunk.key.window_id, chunk.key.row)) {
        return tess(true);
    }
    if dvpos != 0.0 {
        // Bit-exact shifted splice needs an exactly integral physical shift
        // and power-of-two scale (divisions stay exact).
        if !ctx.scale_pow2 || (dvpos * ctx.scale_factor).fract() != 0.0 {
            return tess(true);
        }
    }
    let Some(cached) = cache.rows.get(&chunk.key) else {
        return tess(true);
    };
    if dvpos != 0.0 && cached.verbatim_only {
        // The cached vertices bake y-dependent data (gradient samples,
        // clip trims); only a same-y splice reproduces them.
        return tess(true);
    }
    if cached.row_hash != info.row_hash
        || cached.scale_bits != ctx.scale_bits
        || cached.atlas_generation != ctx.atlas_generation
        || cached.font_bindings_identity != ctx.font_bindings_identity
        || (ctx.collect_debug_bounds && !cached.has_debug_bounds)
    {
        return tess(true);
    }
    let Some(&origin) = ctx.window_origins.get(&chunk.key.window_id) else {
        return tess(true);
    };
    if cached.origin_bits != origin {
        return tess(true);
    }
    // Row y must line up bit-exactly (shift applied) so spliced positions are
    // byte-identical to fresh tessellation.
    let expected_y = f32::from_bits(cached.row_y_bits) + dvpos;
    if expected_y.to_bits() != chunk.row_y.to_bits() {
        return tess(true);
    }
    RowPlan::Splice { dy: dvpos }
}

/// Walk the pass's row chunks in order, splicing reusable rows and
/// tessellating the rest, so the assembled streams are byte-identical to a
/// full tessellation of the same frame.
///
/// Returns the streams, the rows to stage for next frame, and the counters.
#[cfg(test)]
pub(super) fn assemble_rows_with_reuse(
    chunks: &[RowChunk],
    ctx: &ReusePassCtx<'_>,
    cache: &RowReuseCache,
    tessellator: &mut dyn RowTessellator,
) -> (RowStreams, Vec<(RowKey, CachedRow)>, RowReuseStats) {
    let mut out = RowStreams::default();
    let mut captures: Vec<(RowKey, CachedRow)> = Vec::new();
    let mut stats = RowReuseStats::default();
    assemble_chunk_slice(
        chunks,
        ctx,
        cache,
        tessellator,
        &mut out,
        &mut captures,
        &mut stats,
    );
    (out, captures, stats)
}

/// Assemble a [`RowOrderPlan`] into flat text vertex streams plus exact
/// per-segment draw ranges interleaved with inline media ranges.
pub(super) fn assemble_row_order_with_reuse(
    plan: &RowOrderPlan,
    ctx: &ReusePassCtx<'_>,
    cache: &RowReuseCache,
    tessellator: &mut dyn RowTessellator,
) -> (
    RowStreams,
    Vec<RowOrderDrawSegment>,
    Vec<(RowKey, CachedRow)>,
    RowReuseStats,
) {
    let mut out = RowStreams::default();
    let mut draw_segments = Vec::with_capacity(plan.segments.len());
    let mut captures: Vec<(RowKey, CachedRow)> = Vec::new();
    let mut stats = RowReuseStats::default();

    for segment in &plan.segments {
        match segment {
            RowOrderPlanSegment::Text { chunk_range } => {
                let mask_start = out.mask.len();
                let transparent_mask_start = out.transparent_mask.len();
                let subpixel_start = out.subpixel.len();
                let color_start = out.color.len();
                assemble_chunk_slice(
                    &plan.chunks[chunk_range.clone()],
                    ctx,
                    cache,
                    tessellator,
                    &mut out,
                    &mut captures,
                    &mut stats,
                );
                let mask_range = mask_start..out.mask.len();
                let transparent_mask_range = transparent_mask_start..out.transparent_mask.len();
                let subpixel_range = subpixel_start..out.subpixel.len();
                let color_range = color_start..out.color.len();
                if !mask_range.is_empty()
                    || !transparent_mask_range.is_empty()
                    || !subpixel_range.is_empty()
                    || !color_range.is_empty()
                {
                    draw_segments.push(RowOrderDrawSegment::Text {
                        mask_range,
                        transparent_mask_range,
                        subpixel_range,
                        color_range,
                    });
                }
            }
            RowOrderPlanSegment::Media { glyph_indices } => {
                draw_segments.push(RowOrderDrawSegment::Media {
                    glyph_indices: glyph_indices.clone(),
                });
            }
        }
    }

    (out, draw_segments, captures, stats)
}

fn assemble_chunk_slice(
    chunks: &[RowChunk],
    ctx: &ReusePassCtx<'_>,
    cache: &RowReuseCache,
    tessellator: &mut dyn RowTessellator,
    out: &mut RowStreams,
    captures: &mut Vec<(RowKey, CachedRow)>,
    stats: &mut RowReuseStats,
) {
    for chunk in chunks {
        let plan = classify(chunk, ctx, cache);
        let plan = match plan {
            RowPlan::Splice { dy } => {
                // All-or-nothing: every atlas entry the cached row references
                // must still be live, and its page pinned for this frame.
                let cached = &cache.rows[&chunk.key];
                if cached
                    .streams
                    .entries()
                    .all(|entry| tessellator.revalidate_and_pin(entry))
                {
                    RowPlan::Splice { dy }
                } else {
                    RowPlan::Tessellate { bailed: true }
                }
            }
            other => other,
        };

        match plan {
            RowPlan::Splice { dy } => {
                let cached = &cache.rows[&chunk.key];
                let marks = out.lens();
                out.append_shifted(&cached.streams, dy, ctx.collect_debug_bounds);
                if dy == 0.0 {
                    stats.rows_reused_verbatim += 1;
                } else {
                    stats.rows_reused_shifted += 1;
                }
                if ctx.allow_store {
                    // Carry the row forward, rebased to its new position, so
                    // next frame can reuse it again.
                    captures.push((
                        chunk.key,
                        CachedRow {
                            row_hash: cached.row_hash,
                            scale_bits: cached.scale_bits,
                            origin_bits: cached.origin_bits,
                            row_y_bits: chunk.row_y.to_bits(),
                            atlas_generation: ctx.atlas_generation,
                            font_bindings_identity: ctx.font_bindings_identity,
                            verbatim_only: cached.verbatim_only,
                            has_debug_bounds: ctx.collect_debug_bounds,
                            streams: out.segment_since(marks),
                            tick: 0,
                        },
                    ));
                }
            }
            RowPlan::Tessellate { bailed } => {
                let marks = out.lens();
                let tessellation = tessellator.tessellate(chunk, out);
                stats.rows_tessellated += 1;
                if bailed {
                    stats.reuse_bails += 1;
                }
                if let Some(capture) =
                    capture_after_tessellation(chunk, ctx, tessellation, out, marks)
                {
                    captures.push(capture);
                }
            }
        }
    }
}

fn capture_after_tessellation(
    chunk: &RowChunk,
    ctx: &ReusePassCtx<'_>,
    tessellation: RowTessellation,
    out: &RowStreams,
    marks: (usize, usize, usize, usize, usize),
) -> Option<(RowKey, CachedRow)> {
    if !ctx.allow_store
        || ctx.global_effects_active
        || ctx
            .invalidated_rows
            .is_some_and(|rows| rows.contains(&chunk.key))
        || !chunk.cacheable
    {
        return None;
    }
    if ctx.cursor_row == Some((chunk.key.window_id, chunk.key.row)) {
        return None;
    }
    let info = ctx.damage?.row(chunk.key.window_id, chunk.key.row)?;
    if info.row_hash == 0 {
        return None;
    }
    let &origin = ctx.window_origins.get(&chunk.key.window_id)?;
    Some((
        chunk.key,
        CachedRow {
            row_hash: info.row_hash,
            scale_bits: ctx.scale_bits,
            origin_bits: origin,
            row_y_bits: chunk.row_y.to_bits(),
            atlas_generation: ctx.atlas_generation,
            font_bindings_identity: ctx.font_bindings_identity,
            verbatim_only: tessellation.verbatim_only,
            has_debug_bounds: ctx.collect_debug_bounds,
            streams: out.segment_since(marks),
            tick: 0,
        },
    ))
}

// ---------------------------------------------------------------------------
// Frame-level helpers used by layer_text
// ---------------------------------------------------------------------------

/// Window id → frame-absolute bounds origin bits.
pub(super) fn window_origin_bits(frame_glyphs: &FrameGlyphBuffer) -> HashMap<i64, (u32, u32)> {
    frame_glyphs
        .window_infos
        .iter()
        .map(|info| {
            (
                info.window_id.get(),
                (info.bounds.x.to_bits(), info.bounds.y.to_bits()),
            )
        })
        .collect()
}

/// True when a glyph spanning `[y, y + height)` touches or crosses either
/// edge of the clip band `[top, bottom)`. Such glyphs are y-trimmed (or would
/// become trimmed under any vertical shift), so their row is verbatim-only.
pub(super) fn glyph_extent_touches_band(y: f32, height: f32, top: f32, bottom: f32) -> bool {
    y <= top || y + height >= bottom
}

/// True when `scale` is a positive power of two (f32 mantissa zero), which
/// makes shifted-splice arithmetic bit-exact.
pub(super) fn scale_is_power_of_two(scale: f32) -> bool {
    scale > 0.0 && scale.is_finite() && (scale.to_bits() & 0x007F_FFFF) == 0
}

#[cfg(test)]
#[path = "row_reuse/tests/row_reuse_test.rs"]
mod tests;
