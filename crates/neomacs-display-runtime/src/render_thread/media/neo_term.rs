//! Embedded terminal (`neo-term`) glyph expansion and PTY update orchestration
//! for [`RenderApp`] (`feature = "neo-term"`).

use super::super::RenderApp;
use super::super::terminal_expansion::{
    TERMINAL_FACE_ID_BASE, TERMINAL_FACE_ID_MASK, TerminalExpansion, next_terminal_face_id,
};
use crate::core::face::{BoxType, Face, FaceAttributes, UnderlineStyle};
use crate::core::frame_glyphs::{
    ContentRole, DisplaySlotId, FrameGlyph, FrameGlyphBuffer, GlyphRole, GlyphRowRole,
};
use crate::core::types::{Color, DisplayWindowId, FaceId, Px, Rect};
use crate::thread_comm::InputEvent;
use neomacs_display_protocol::FrameFaceMap;
use neomacs_display_protocol::font::{FontSlantKind, ResolvedFont, ResolvedFontId};
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(super) struct TerminalPaintTarget {
    pub(super) window_id: DisplayWindowId,
    pub(super) row_role: GlyphRowRole,
    pub(super) clip_rect: Option<Rect>,
}

impl TerminalPaintTarget {
    pub(super) const DETACHED_TEXT: Self = Self {
        window_id: DisplayWindowId::new(0),
        row_role: GlyphRowRole::Text,
        clip_rect: None,
    };

    pub(super) const FLOATING: Self = Self {
        window_id: DisplayWindowId::new(0),
        row_role: GlyphRowRole::ModeLine,
        clip_rect: None,
    };
}

impl RenderApp {
    pub(super) fn expanded_terminal_glyphs_for_frame(
        frame: &FrameGlyphBuffer,
        terminal_contents: &HashMap<crate::terminal::TerminalId, crate::terminal::TerminalContent>,
    ) -> (Vec<FrameGlyph>, FrameFaceMap) {
        let cell_w = frame.char_width;
        let cell_h = frame.char_height;
        let font_size = frame.font_pixel_size;
        let ascent = cell_h * 0.8;
        let default_font = frame.default_resolved_font();
        let mut extra_glyphs = Vec::new();
        let mut extra_faces = rustc_hash::FxHashMap::default();

        for glyph in &frame.glyphs {
            let FrameGlyph::Terminal {
                terminal_id,
                x,
                y,
                width,
                height,
            } = glyph
            else {
                continue;
            };
            let Some(terminal_id) = crate::terminal::TerminalId::new(*terminal_id) else {
                continue;
            };
            let Some(content) = terminal_contents.get(&terminal_id) else {
                continue;
            };

            extra_glyphs.push(FrameGlyph::Stretch {
                window_id: DisplayWindowId::new(0),
                row_role: GlyphRowRole::Text,
                clip_rect: None,
                slot_id: DisplaySlotId::from_pixels(
                    DisplayWindowId::new(0),
                    Px(*x),
                    Px(*y),
                    Px(cell_w),
                    Px(cell_h),
                ),
                glyph_role: GlyphRole::Content(ContentRole::Source),
                bidi_level: 0,
                x: *x,
                y: *y,
                width: *width,
                height: *height,
                bg: content.default_bg,
                face_id: FaceId::new(0),
                box_vertical_edges: Default::default(),
            });

            Self::expand_terminal_cells(
                content,
                *x,
                *y,
                cell_w,
                cell_h,
                ascent,
                font_size,
                default_font,
                TerminalPaintTarget::DETACHED_TEXT,
                1.0,
                &mut extra_glyphs,
                &mut extra_faces,
            );
        }

        (extra_glyphs, extra_faces)
    }

    pub(super) fn terminal_expansion_for_frame(
        frame: &FrameGlyphBuffer,
        ordered_terminal_ids: &[crate::terminal::TerminalId],
        terminal_contents: &HashMap<crate::terminal::TerminalId, crate::terminal::TerminalContent>,
        terminal_targets: &HashMap<
            crate::terminal::TerminalId,
            crate::terminal::TerminalDisplayTarget,
        >,
    ) -> TerminalExpansion {
        let (extra_glyphs, extra_faces) =
            Self::expanded_terminal_glyphs_for_frame(frame, terminal_contents);
        let (window_glyphs, window_faces) = Self::expanded_window_terminals_for_frame(
            frame,
            ordered_terminal_ids,
            terminal_contents,
            terminal_targets,
        );
        let mut expansion = TerminalExpansion::new(extra_glyphs, extra_faces);
        expansion.merge(TerminalExpansion::new(window_glyphs, window_faces));
        expansion
    }

    fn window_text_body(info: &crate::core::frame_glyphs::WindowInfo) -> Rect {
        match info.geometry {
            neomacs_display_protocol::PresentedWindowGeometry::Complete { regions, .. } => {
                regions.text_body
            }
            neomacs_display_protocol::PresentedWindowGeometry::Skipped { .. } => Rect::new(
                info.bounds.x,
                info.bounds.y + info.tab_line_height + info.header_line_height,
                info.bounds.width,
                (info.bounds.height
                    - info.tab_line_height
                    - info.header_line_height
                    - info.mode_line_height)
                    .max(0.0),
            ),
        }
    }

    pub(super) fn expanded_window_terminals_for_frame(
        frame: &FrameGlyphBuffer,
        ordered_terminal_ids: &[crate::terminal::TerminalId],
        terminal_contents: &HashMap<crate::terminal::TerminalId, crate::terminal::TerminalContent>,
        terminal_targets: &HashMap<
            crate::terminal::TerminalId,
            crate::terminal::TerminalDisplayTarget,
        >,
    ) -> (Vec<FrameGlyph>, FrameFaceMap) {
        let mut glyphs = Vec::new();
        let mut faces = rustc_hash::FxHashMap::default();
        let cell_w = frame.char_width;
        let cell_h = frame.char_height;
        let ascent = cell_h * 0.8;
        let default_font = frame.default_resolved_font();

        for id in ordered_terminal_ids {
            let Some(target) = terminal_targets.get(id) else {
                continue;
            };
            let crate::terminal::TerminalDisplayTarget::Window { buffer } = target else {
                continue;
            };
            let Some(content) = terminal_contents.get(id) else {
                continue;
            };
            for info in frame
                .window_infos
                .iter()
                .filter(|info| info.buffer_id == buffer.0 && !info.is_minibuffer)
            {
                let body = Self::window_text_body(info);
                let paint = TerminalPaintTarget {
                    window_id: info.window_id,
                    row_role: GlyphRowRole::Text,
                    clip_rect: Some(body),
                };
                glyphs.push(FrameGlyph::Stretch {
                    window_id: paint.window_id,
                    row_role: paint.row_role,
                    clip_rect: paint.clip_rect,
                    slot_id: DisplaySlotId::from_pixels(
                        paint.window_id,
                        Px(body.x),
                        Px(body.y),
                        Px(cell_w),
                        Px(cell_h),
                    ),
                    glyph_role: GlyphRole::Content(ContentRole::Source),
                    bidi_level: 0,
                    x: body.x,
                    y: body.y,
                    width: body.width,
                    height: body.height,
                    bg: content.default_bg,
                    face_id: FaceId::new(0),
                    box_vertical_edges: Default::default(),
                });
                Self::expand_terminal_cells(
                    content,
                    body.x,
                    body.y,
                    cell_w,
                    cell_h,
                    ascent,
                    frame.font_pixel_size,
                    default_font,
                    paint,
                    1.0,
                    &mut glyphs,
                    &mut faces,
                );
            }
        }
        (glyphs, faces)
    }

    /// Check if any terminal has pending content from PTY reader threads.
    pub(in super::super) fn has_terminal_activity(&self) -> bool {
        for view in self.terminal_manager.terminals.values() {
            if view.event_proxy.peek_wakeup() || view.dirty {
                return true;
            }
        }
        false
    }

    /// Update terminal content and expand Terminal glyphs into renderable cells.
    pub(in super::super) fn update_terminals(&mut self) {
        use crate::terminal::TerminalDisplayTarget;

        // Get frame font metrics for terminal cell sizing.
        // These come from FRAME_COLUMN_WIDTH / FRAME_LINE_HEIGHT / FRAME_FONT->pixel_size.
        let (cell_w, cell_h, font_size, default_font) = if let Some(frame) = self
            .frame_windows
            .primary_window()
            .and_then(|ws| ws.render.compositor.current_frame.as_ref())
        {
            (
                frame.char_width,
                frame.char_height,
                frame.font_pixel_size,
                frame.default_resolved_font().cloned(),
            )
        } else {
            (8.0, 16.0, 14.0, None)
        };
        let ascent = cell_h * 0.8;

        // A window terminal follows a visible window displaying its owning
        // buffer. Prefer the selected one when the same buffer is shown more
        // than once; one PTY has one authoritative grid size.
        let mut window_layouts = HashMap::new();
        self.frame_windows
            .for_each_top_level_window(|window_state| {
                let Some(frame) = window_state.render.compositor.current_frame.as_ref() else {
                    return;
                };
                for info in frame.window_infos.iter().filter(|info| !info.is_minibuffer) {
                    let layout = (
                        info.selected,
                        Self::window_text_body(info),
                        frame.char_width,
                        frame.char_height,
                    );
                    window_layouts
                        .entry(info.buffer_id)
                        .and_modify(|current: &mut (bool, Rect, f32, f32)| {
                            if !current.0 && info.selected {
                                *current = layout;
                            }
                        })
                        .or_insert(layout);
                }
            });
        // One stable identity snapshot drives the complete update. This keeps
        // independently-built terminal layers deterministic without allocating
        // and sorting the manager's HashMap keys for every phase below.
        let terminal_ids = self.terminal_manager.ids();
        for &id in &terminal_ids {
            let Some(view) = self.terminal_manager.get_mut(id) else {
                continue;
            };
            let TerminalDisplayTarget::Window { buffer } = view.target else {
                continue;
            };
            let Some((_, body, owner_cell_w, owner_cell_h)) =
                window_layouts.get(&buffer.0).copied()
            else {
                continue;
            };
            let target_cols = (body.width / owner_cell_w).floor() as u16;
            let target_rows = (body.height / owner_cell_h).floor() as u16;
            let Some(size) = crate::terminal::TerminalGridSize::new(target_cols, target_rows)
            else {
                continue;
            };
            if view.content().is_some_and(|content| {
                content.cols as u16 != target_cols || content.rows as u16 != target_rows
            }) {
                view.resize(size);
            }
        }

        // Update all terminal content (check for PTY data)
        self.terminal_manager.update_all();

        // Check for exited terminals and notify Emacs
        for &id in &terminal_ids {
            if let Some(view) = self.terminal_manager.get_mut(id)
                && view.event_proxy.is_exited()
                && !view.exit_notified
            {
                view.exit_notified = true;
                self.comms.send_input(InputEvent::TerminalExited { id });
            }
        }
        for &id in &terminal_ids {
            if let Some(title) = self
                .terminal_manager
                .get(id)
                .and_then(|view| view.event_proxy.take_title())
            {
                self.comms
                    .send_input(InputEvent::TerminalTitleChanged { id, title });
            }
        }

        let terminal_contents: HashMap<_, _> = terminal_ids
            .iter()
            .copied()
            .filter_map(|id| {
                self.terminal_manager
                    .get(id)
                    .and_then(|view| view.content().map(|content| (id, content.clone())))
            })
            .collect();
        let terminal_targets: HashMap<_, _> = terminal_ids
            .iter()
            .copied()
            .filter_map(|id| self.terminal_manager.get(id).map(|view| (id, view.target)))
            .collect();

        // Render floating terminals
        let mut float_glyphs = Vec::new();
        let mut float_faces = rustc_hash::FxHashMap::default();
        for &id in &terminal_ids {
            if let Some(view) = self.terminal_manager.get(id) {
                if view.target != TerminalDisplayTarget::Floating {
                    continue;
                }
                if let Some(content) = view.content() {
                    let x = view.float_x;
                    let y = view.float_y;
                    let width = content.cols as f32 * cell_w;
                    let height = content.rows as f32 * cell_h;

                    let mut bg = content.default_bg;
                    bg.a = view.float_opacity;
                    float_glyphs.push(FrameGlyph::Stretch {
                        window_id: DisplayWindowId::new(0),
                        row_role: GlyphRowRole::ModeLine,
                        clip_rect: None,
                        slot_id: DisplaySlotId::from_pixels(
                            DisplayWindowId::new(0),
                            Px(x),
                            Px(y),
                            Px(cell_w),
                            Px(cell_h),
                        ),
                        glyph_role: GlyphRole::Content(ContentRole::Source),
                        bidi_level: 0,
                        x,
                        y,
                        width,
                        height,
                        bg,
                        face_id: FaceId::new(0),
                        box_vertical_edges: Default::default(),
                    });

                    Self::expand_terminal_cells(
                        content,
                        x,
                        y,
                        cell_w,
                        cell_h,
                        ascent,
                        font_size,
                        default_font.as_ref(),
                        TerminalPaintTarget::FLOATING,
                        view.float_opacity,
                        &mut float_glyphs,
                        &mut float_faces,
                    );
                }
            }
        }

        let primary_frame_id = self.frame_windows.primary_frame_id();
        let mut floating_expansion = Some(TerminalExpansion::new(float_glyphs, float_faces));
        self.frame_windows
            .for_each_top_level_window_mut(|window_state| {
                let mut expansion = window_state
                    .render
                    .compositor
                    .current_frame
                    .as_ref()
                    .map(|frame| {
                        Self::terminal_expansion_for_frame(
                            frame,
                            &terminal_ids,
                            &terminal_contents,
                            &terminal_targets,
                        )
                    })
                    .unwrap_or_default();
                if primary_frame_id == Some(window_state.render.emacs_frame_id) {
                    expansion.merge(floating_expansion.take().unwrap_or_default());
                }
                let _ = window_state.render.replace_terminal_expansion(expansion);
            });
    }

    /// Expand terminal content cells into FrameGlyph entries.
    ///
    /// Terminal cells carry their own per-cell colors and SGR flags rather than
    /// a GNU face. Since `FrameGlyph::Char` resolves its visual attributes from
    /// the frame face table by `face_id`, each distinct (fg, bold, italic,
    /// underline, strikeout) combination is interned as a synthesized `Face` in
    /// `faces`, and the glyph references it. The synthesized face uses a
    /// transparent background so no per-character background is painted (the
    /// per-cell stretch above and the terminal's default-background stretch
    /// supply the background, exactly as when `Char.bg` was `None`). Because
    /// terminal cell geometry uses the frame's default font metrics, synthesized
    /// faces inherit its family/file provenance. Exact identity is retained only
    /// when it already satisfies the cell's requested bold/italic style.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn expand_terminal_cells(
        content: &crate::terminal::content::TerminalContent,
        origin_x: f32,
        origin_y: f32,
        cell_w: f32,
        cell_h: f32,
        ascent: f32,
        font_size: f32,
        default_font: Option<&ResolvedFont>,
        paint: TerminalPaintTarget,
        opacity: f32,
        out: &mut Vec<FrameGlyph>,
        faces: &mut FrameFaceMap,
    ) {
        for cell in &content.cells {
            let cx = origin_x + cell.col as f32 * cell_w;
            let cy = origin_y + cell.row as f32 * cell_h;

            if cell.bg != content.default_bg {
                let mut bg = cell.bg;
                bg.a *= opacity;
                out.push(FrameGlyph::Stretch {
                    window_id: paint.window_id,
                    row_role: paint.row_role,
                    clip_rect: paint.clip_rect,
                    slot_id: DisplaySlotId::from_pixels(
                        paint.window_id,
                        Px(cx),
                        Px(cy),
                        Px(cell_w),
                        Px(cell_h),
                    ),
                    glyph_role: GlyphRole::Content(ContentRole::Source),
                    bidi_level: 0,
                    x: cx,
                    y: cy,
                    width: cell_w,
                    height: cell_h,
                    bg,
                    face_id: FaceId::new(0),
                    box_vertical_edges: Default::default(),
                });
            }

            if cell.c != ' ' && cell.c != '\0' {
                let mut fg = cell.fg;
                fg.a *= opacity;
                let style = TerminalCellStyle::from_flags(cell.flags);
                let face_id = intern_terminal_cell_face(faces, fg, style, font_size, default_font);
                out.push(FrameGlyph::Char {
                    window_id: paint.window_id,
                    row_role: paint.row_role,
                    clip_rect: paint.clip_rect,
                    slot_id: DisplaySlotId::from_pixels(
                        paint.window_id,
                        Px(cx),
                        Px(cy),
                        Px(cell_w),
                        Px(cell_h),
                    ),
                    glyph_role: GlyphRole::Content(ContentRole::Source),
                    bidi_level: 0,
                    char: cell.c,
                    composed: None,
                    x: cx,
                    y: cy,
                    baseline: cy + ascent,
                    width: cell_w,
                    height: cell_h,
                    ascent,
                    face_id,
                    box_vertical_edges: Default::default(),
                });
            }
        }

        // Terminal cursor
        if content.cursor.visible {
            let cx = origin_x + content.cursor.col as f32 * cell_w;
            let cy = origin_y + content.cursor.row as f32 * cell_h;
            let mut fg = content.default_fg;
            fg.a *= opacity;
            out.push(FrameGlyph::Border {
                window_id: paint.window_id,
                row_role: paint.row_role,
                clip_rect: paint.clip_rect,
                x: cx,
                y: cy,
                width: cell_w,
                height: cell_h,
                color: fg,
            });
        }
    }
}

/// The SGR style dimensions that affect one synthesized terminal face.
///
/// Carrying them as one value keeps face interning, face attributes, and exact
/// font replay on the same policy instead of letting independent booleans
/// drift between those operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TerminalCellStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

impl TerminalCellStyle {
    fn from_flags(flags: rio_vt::crosswords::style::StyleFlags) -> Self {
        use rio_vt::crosswords::style::StyleFlags as CellFlags;

        Self {
            bold: flags.contains(CellFlags::BOLD),
            italic: flags.contains(CellFlags::ITALIC),
            underline: flags.contains(CellFlags::UNDERLINE),
            strike: flags.contains(CellFlags::STRIKEOUT),
        }
    }

    fn packed_bits(self) -> u32 {
        (self.bold as u32)
            | ((self.italic as u32) << 1)
            | ((self.underline as u32) << 2)
            | ((self.strike as u32) << 3)
    }

    fn face_attributes(self) -> FaceAttributes {
        let mut attributes = FaceAttributes::empty();
        if self.bold {
            attributes |= FaceAttributes::BOLD;
        }
        if self.italic {
            attributes |= FaceAttributes::ITALIC;
        }
        if self.underline {
            attributes |= FaceAttributes::UNDERLINE;
        }
        if self.strike {
            attributes |= FaceAttributes::STRIKE_THROUGH;
        }
        attributes
    }

    fn font_binding(self, default_font: Option<&ResolvedFont>) -> TerminalFontBinding {
        let Some(default_font) = default_font else {
            return TerminalFontBinding::ResolveFromInheritedFamily;
        };
        let has_requested_weight = !self.bold || default_font.weight >= 700;
        let has_requested_slant =
            !self.italic || !matches!(default_font.slant, FontSlantKind::Normal);
        if has_requested_weight && has_requested_slant {
            TerminalFontBinding::Exact(default_font.id)
        } else {
            TerminalFontBinding::ResolveFromInheritedFamily
        }
    }
}

/// Whether the renderer may replay the frame's default font identity exactly,
/// or must resolve the terminal cell's requested style within that family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalFontBinding {
    Exact(ResolvedFontId),
    ResolveFromInheritedFamily,
}

impl TerminalFontBinding {
    fn exact_id(self) -> Option<ResolvedFontId> {
        match self {
            Self::Exact(font_id) => Some(font_id),
            Self::ResolveFromInheritedFamily => None,
        }
    }
}

/// Deterministic candidate face id for a terminal cell's complete paint key.
/// Exact float bits include opacity; the expansion's interner resolves the
/// unavoidable collision risk of fitting that key into the reserved 28 bits.
fn terminal_cell_face_candidate_id(fg: Color, style: TerminalCellStyle) -> FaceId {
    let mut hash = 0x811c_9dc5_u32;
    for word in [
        fg.r.to_bits(),
        fg.g.to_bits(),
        fg.b.to_bits(),
        fg.a.to_bits(),
        style.packed_bits(),
    ] {
        for byte in word.to_le_bytes() {
            hash ^= u32::from(byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
    }
    FaceId::new(TERMINAL_FACE_ID_BASE | (hash & TERMINAL_FACE_ID_MASK))
}

fn intern_terminal_cell_face(
    faces: &mut FrameFaceMap,
    fg: Color,
    style: TerminalCellStyle,
    font_size: f32,
    default_font: Option<&ResolvedFont>,
) -> FaceId {
    let mut face_id = terminal_cell_face_candidate_id(fg, style);
    loop {
        let face = terminal_cell_face(face_id, fg, style, font_size, default_font);
        match faces.get(&face_id) {
            Some(existing) if existing == &face => return face_id,
            Some(_) => face_id = next_terminal_face_id(face_id),
            None => {
                faces.insert(face_id, face);
                return face_id;
            }
        }
    }
}

/// Synthesize the `Face` for a terminal cell so that
/// [`FrameGlyphBuffer::resolved_face`] returns exactly the colors and
/// decorations the cell glyph used to inline: foreground from the cell,
/// transparent background (no per-character fill), bold via font weight 700,
/// italic/underline/strike-through via attributes.
fn terminal_cell_face(
    face_id: FaceId,
    fg: Color,
    style: TerminalCellStyle,
    font_size: f32,
    default_font: Option<&ResolvedFont>,
) -> Face {
    let underline_style = if style.underline {
        UnderlineStyle::from_gnu_code(1).unwrap_or_default()
    } else {
        UnderlineStyle::None
    };
    let font_family = default_font
        .map(|font| std::sync::Arc::from(font.family.as_str()))
        .unwrap_or_else(neomacs_display_protocol::face::default_font_family);
    Face {
        id: face_id,
        tty_space_identity: neomacs_display_protocol::face::TtySpaceIdentity::Unknown,
        foreground: fg,
        background: Color::TRANSPARENT,
        terminal_foreground: None,
        terminal_background: None,
        use_default_foreground: false,
        use_default_background: false,
        underline_color: None,
        terminal_underline_color: None,
        overline_color: None,
        strike_through_color: None,
        box_color: None,
        font_family,
        font_size,
        font_weight: if style.bold { 700 } else { 400 },
        attributes: style.face_attributes(),
        underline_style,
        box_type: BoxType::None,
        box_line_width: Default::default(),
        box_corner_radius: 0,
        box_border_style: neomacs_display_protocol::face::BoxBorderStyle::Solid,
        box_border_speed: 1.0,
        box_color2: None,
        font_file_path: default_font
            .and_then(|font| font.identity.file_path.as_deref().map(std::sync::Arc::from)),
        font_ascent: default_font.map_or(0, |font| font.ascent_px.round() as i32),
        font_descent: default_font.map_or(0, |font| font.descent_px.round() as i32),
        underline_position: 1,
        underline_thickness: 1,
        background_gradient: None,
        lisp_name: None,
        default_resolved_font_id: style.font_binding(default_font).exact_id(),
        stipple: None,
        underline_placement: neomacs_display_protocol::face::UnderlinePosition::default(),
        font_foundry: None,
        font_fontset: None,
        font_slant: None,
        font_width: None,
        preferred_charset: None,
        terminal_attrs: None,
    }
}
