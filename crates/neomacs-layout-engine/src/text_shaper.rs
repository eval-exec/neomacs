//! Text shaper trait (render-boundary design §8).
//!
//! Hides the shaping engine behind one seam so the cosmic-text machinery is
//! an implementation detail, not the architectural contract: a
//! HarfBuzz/rustybuzz implementation over exact font bytes can replace
//! [`CosmicTextShaper`] without touching the resolver or the display
//! protocol. Consumers receive [`ShapedGlyph`]s (glyph ids + clusters +
//! advances); the conversion to durable resolved-font identities happens in
//! `FontMetricsService::resolved_glyphs_for_cluster`.

use crate::font::metrics::ShapedGlyph;
use cosmic_text::{Attrs, AttrsList, Buffer, FontSystem, LayoutGlyph, ShapeWord, Shaping};

/// Explicit or inferred shaping direction passed to [`TextShaper`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextShapeDirection {
    /// Let cosmic-text's Unicode BiDi analysis infer paragraph and run direction.
    #[default]
    Auto,
    /// Force left-to-right shaping (`harfrust::Direction::LeftToRight`).
    Ltr,
    /// Force right-to-left shaping (`harfrust::Direction::RightToLeft`).
    Rtl,
}

pub trait TextShaper: Send {
    /// Shape `text` as one unbounded run with the given attributes and
    /// direction, returning its glyphs in cosmic-text's run order.
    fn shape_run(
        &mut self,
        font_system: &mut FontSystem,
        text: &str,
        attrs: &Attrs<'_>,
        font_size: f32,
        line_height: f32,
        direction: TextShapeDirection,
    ) -> Vec<ShapedGlyph>;
}

/// Shaper backed by cosmic-text's `Shaping::Advanced` (HarfBuzz-class).
pub struct CosmicTextShaper;

impl TextShaper for CosmicTextShaper {
    fn shape_run(
        &mut self,
        font_system: &mut FontSystem,
        text: &str,
        attrs: &Attrs<'_>,
        font_size: f32,
        line_height: f32,
        direction: TextShapeDirection,
    ) -> Vec<ShapedGlyph> {
        // A native catalog may legitimately contain no scalable faces (for
        // example after rejectfont filtering). Cosmic's fallback iterator
        // requires a default face even for an empty line; retain our fallible
        // no-glyph result without admitting an unapproved replacement font.
        if text.is_empty() || font_system.db().is_empty() {
            return Vec::new();
        }
        // Accept any positive logical pixel size (e.g. 0.5 logical px at 2x
        // HiDPI = 1 device pixel); callers enforce the device-pixel floor.
        let effective_size = if font_size.is_finite() && font_size > 0.0 {
            font_size
        } else {
            1.0
        };
        let effective_line_height = if line_height.is_finite() && line_height > 0.0 {
            line_height
        } else {
            effective_size
        };

        match direction {
            TextShapeDirection::Auto => {
                let metrics = cosmic_text::Metrics::new(effective_size, effective_line_height);
                // Install the requested text before shaping anything. `Buffer::new`
                // first shapes an empty line with default font attributes, causing
                // unrelated font matching and initialization after cache invalidation.
                let mut buffer = Buffer::new_empty(metrics);
                // No width bound: lay the whole run out on a single line so shaping
                // spans the entire run instead of wrapping mid-word.
                buffer.set_size(font_system, None, None);
                buffer.set_text(font_system, text, attrs, Shaping::Advanced, None);
                buffer.shape_until_scroll(font_system, false);

                let mut glyphs = Vec::new();
                for run in buffer.layout_runs() {
                    for glyph in run.glyphs.iter() {
                        let phys = glyph.physical((0.0, 0.0), 1.0);
                        glyphs.push(ShapedGlyph {
                            font_id: phys.cache_key.font_id,
                            glyph_id: phys.cache_key.glyph_id,
                            x: phys.x as f32,
                            position: crate::font::metrics::ShapedGlyphPosition {
                                pen_x: glyph.x,
                                offset_x: glyph.font_size * glyph.x_offset,
                                offset_y: glyph.font_size * glyph.y_offset,
                            },
                            y: phys.y as f32,
                            x_advance: glyph.w,
                            cluster_start: glyph.start,
                            cluster_end: glyph.end,
                        });
                    }
                }
                glyphs
            }
            TextShapeDirection::Ltr | TextShapeDirection::Rtl => {
                // Shape the entire run as one explicit-direction word so
                // HarfBuzz receives `HB_DIRECTION_LTR` / `HB_DIRECTION_RTL`
                // directly (e.g. mirroring neutral brackets under `R2L` or
                // suppressing Arabic contextual joining under `L2R`), matching
                // GNU `hbfont_shape` (`src/hbfont.c:442-454`).
                let rtl = matches!(direction, TextShapeDirection::Rtl);
                let level = if rtl {
                    unicode_bidi::Level::rtl()
                } else {
                    unicode_bidi::Level::ltr()
                };
                let attrs_list = AttrsList::new(attrs);
                let mut word = ShapeWord::new(
                    font_system,
                    text,
                    &attrs_list,
                    0..text.len(),
                    level,
                    false,
                    Shaping::Advanced,
                );
                if rtl {
                    // Match `ShapeSpan::build` (`cosmic-text/src/shape.rs`) so
                    // explicit RTL runs return glyphs in the same logical-cluster
                    // order as `Buffer::layout_runs()` on RTL paragraphs.
                    word.glyphs.reverse();
                }
                let mut x = if rtl { word.width(effective_size) } else { 0.0 };
                let mut y = 0.0f32;
                let mut glyphs = Vec::with_capacity(word.glyphs.len());
                for glyph in &word.glyphs {
                    let glyph_size = glyph
                        .metrics_opt
                        .map_or(effective_size, |metrics| metrics.font_size);
                    let x_advance = glyph_size * glyph.x_advance;
                    let y_advance = glyph_size * glyph.y_advance;
                    if rtl {
                        x -= x_advance;
                    }
                    let layout_glyph = LayoutGlyph {
                        start: glyph.start,
                        end: glyph.end,
                        font_size: glyph_size,
                        line_height_opt: glyph.metrics_opt.map(|metrics| metrics.line_height),
                        font_id: glyph.font_id,
                        font_weight: glyph.font_weight,
                        glyph_id: glyph.glyph_id,
                        x,
                        y,
                        w: x_advance,
                        level,
                        x_offset: glyph.x_offset,
                        y_offset: glyph.y_offset,
                        color_opt: glyph.color_opt,
                        metadata: glyph.metadata,
                        cache_key_flags: glyph.cache_key_flags,
                    };
                    let phys = layout_glyph.physical((0.0, 0.0), 1.0);
                    glyphs.push(ShapedGlyph {
                        font_id: phys.cache_key.font_id,
                        glyph_id: phys.cache_key.glyph_id,
                        x: phys.x as f32,
                        position: crate::font::metrics::ShapedGlyphPosition {
                            pen_x: layout_glyph.x,
                            offset_x: layout_glyph.font_size * layout_glyph.x_offset,
                            offset_y: layout_glyph.font_size * layout_glyph.y_offset,
                        },
                        y: phys.y as f32,
                        x_advance: layout_glyph.w,
                        cluster_start: layout_glyph.start,
                        cluster_end: layout_glyph.end,
                    });
                    if !rtl {
                        x += x_advance;
                    }
                    y += y_advance;
                }
                glyphs
            }
        }
    }
}

/// The default shaper.
pub fn default_text_shaper() -> Box<dyn TextShaper> {
    Box::new(CosmicTextShaper)
}
