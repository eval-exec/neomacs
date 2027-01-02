use crate::display_origin::DisplayOrigin;
use crate::display_row::face_environment::FrameFaces;
use crate::display_row::face_state::stable_face_id_for_resolved;
use crate::display_source_resolver::same_resolved_face;
use crate::frame_face_arena::FrameFaceAttempt;
use crate::neovm_bridge::{
    DisplayRealizedFace, FaceResolver, FaceServices, LayoutBufferView, ResolvedFace,
};
use crate::types::WindowParams;
use crate::window_layout::WindowLayoutBox;
use crate::window_output::TextWindowOutputTarget;
use neomacs_display_protocol::face::BasicFaceId;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::FaceFillItem;
use neomacs_display_protocol::types::{DisplayWindowId, FaceId};
use neovm_core::emacs_core::Context;
use neovm_core::window::MarginBlanks;

/// The realized default face owned by one buffer window.
///
/// GNU resolves `DEFAULT_FACE_ID` through the displayed buffer before body
/// production (`init_iterator`, xdisp.c), then uses that same realized face for
/// the explicit TTY line tail (`extend_face_to_end_of_line`).  Keeping the
/// canonical and remapped identities as variants prevents later decoration
/// code from silently substituting frame face 0 for a window-local remap.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EffectiveWindowDefaultFace {
    kind: EffectiveWindowDefaultFaceKind,
}

#[derive(Clone, Debug, PartialEq)]
enum EffectiveWindowDefaultFaceKind {
    FrameDefault {
        face: DisplayRealizedFace,
    },
    BufferRemapped {
        face_id: FaceId,
        face: DisplayRealizedFace,
    },
}

impl EffectiveWindowDefaultFace {
    pub(crate) fn resolve(
        face_resolver: &FaceResolver,
        resolved: &DisplayRealizedFace,
        face_ids: &mut FrameFaceAttempt,
    ) -> Self {
        let kind = if same_resolved_face(resolved, face_resolver.default_face()) {
            EffectiveWindowDefaultFaceKind::FrameDefault {
                face: resolved.clone(),
            }
        } else {
            EffectiveWindowDefaultFaceKind::BufferRemapped {
                face_id: stable_face_id_for_resolved(face_ids, resolved),
                face: resolved.clone(),
            }
        };
        Self { kind }
    }

    pub(crate) const fn face_id(&self) -> FaceId {
        match &self.kind {
            EffectiveWindowDefaultFaceKind::FrameDefault { .. } => {
                FaceId::new(BasicFaceId::Default as u32)
            }
            EffectiveWindowDefaultFaceKind::BufferRemapped { face_id, .. } => *face_id,
        }
    }

    pub(crate) fn face(&self) -> &ResolvedFace {
        match &self.kind {
            EffectiveWindowDefaultFaceKind::FrameDefault { face }
            | EffectiveWindowDefaultFaceKind::BufferRemapped { face, .. } => face,
        }
    }
}

/// What the empty cells of a window's margins are painted in.
///
/// GNU's `extend_face_to_end_of_line` (src/xdisp.c) fills them in the `margin`
/// face, on every row down to the bottom of the window, once that face or the
/// window's default face has another background than the frame.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WindowMarginFill {
    /// Nothing is painted: the background of the frame shows.
    FrameBackground,
    MarginFace {
        face_id: FaceId,
        face: DisplayRealizedFace,
    },
}

/// The `margin` face of a window that has margins, as its buffer gives it.
pub(crate) struct WindowMarginFaceSource(Option<ResolvedFace>);

impl WindowMarginFaceSource {
    pub(crate) fn of_window(
        face_resolver: &FaceResolver,
        buffer: &impl LayoutBufferView,
        params: &WindowParams,
    ) -> Self {
        let has_margins = params.left_margin_columns > 0 || params.right_margin_columns > 0;
        Self(has_margins.then(|| {
            FrameFaces::new(face_resolver)
                .for_window(buffer)
                .resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::Margin)
        }))
    }
}

impl WindowMarginFill {
    fn realize(
        source: WindowMarginFaceSource,
        text: &EffectiveWindowDefaultFace,
        services: &impl FaceServices,
        evaluator: &mut Context,
        face_ids: &mut FrameFaceAttempt,
    ) -> Self {
        let WindowMarginFaceSource(Some(face)) = source else {
            return Self::FrameBackground;
        };
        let face_resolver = services.resolver();
        let face = services.realized_for_display(face, evaluator);
        let frame = face_resolver.default_face().blank_paint();
        if face.blank_paint() == frame && text.face().blank_paint() == frame {
            return Self::FrameBackground;
        }
        Self::MarginFace {
            face_id: stable_face_id_for_resolved(face_ids, &face),
            face,
        }
    }

    pub(crate) fn blanks(&self) -> MarginBlanks {
        match self {
            Self::FrameBackground => MarginBlanks::Empty,
            Self::MarginFace { .. } => MarginBlanks::Filled,
        }
    }

    /// Paint the margins of a window from the top of its text area to the
    /// bottom, under what its rows show there.
    pub(crate) fn publish(
        &self,
        output: &mut TextWindowOutputTarget<'_>,
        params: &WindowParams,
        layout_box: &WindowLayoutBox,
    ) {
        let Self::MarginFace { face_id, face } = self else {
            return;
        };
        let bound = output.builder().bind_resolved_face(*face_id, face);
        output.install_resolved_face(&bound, None);
        let regions = layout_box.regions();
        for bounds in [regions.left_margin, regions.right_margin]
            .into_iter()
            .flatten()
        {
            output.builder().add_output_face_fill(FaceFillItem {
                window_id: DisplayWindowId::new(params.window_id),
                row_role: GlyphRowRole::Text,
                clip_rect: Some(params.bounds),
                bounds,
                face_id: *face_id,
            });
        }
    }
}

/// The faces of the cells of a window that show nothing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WindowBlankFaces {
    text: EffectiveWindowDefaultFace,
    margin: WindowMarginFill,
}

impl WindowBlankFaces {
    pub(crate) fn realize(
        text: EffectiveWindowDefaultFace,
        margin: WindowMarginFaceSource,
        services: &impl FaceServices,
        evaluator: &mut Context,
        face_ids: &mut FrameFaceAttempt,
    ) -> Self {
        let margin = WindowMarginFill::realize(margin, &text, services, evaluator, face_ids);
        Self { text, margin }
    }

    /// A window without margins.
    #[cfg(test)]
    pub(crate) fn of_text(text: EffectiveWindowDefaultFace) -> Self {
        Self {
            text,
            margin: WindowMarginFill::FrameBackground,
        }
    }

    pub(crate) fn text(&self) -> &EffectiveWindowDefaultFace {
        &self.text
    }

    pub(crate) fn margin(&self) -> &WindowMarginFill {
        &self.margin
    }

    /// The face of a blank glyph in a margin.
    pub(crate) fn margin_blank_face_id(&self) -> FaceId {
        match &self.margin {
            WindowMarginFill::FrameBackground => self.text.face_id(),
            WindowMarginFill::MarginFace { face_id, .. } => *face_id,
        }
    }
}

/// GNU keeps separate active/inactive tab-line sources (dispextern.h:1617-1633)
/// while the renderer's older protocol has only one canonical TabLine slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::IntoStaticStr)]
pub(crate) enum TabLineFaceRole {
    #[strum(serialize = "tab-line-active")]
    Active,
    #[strum(serialize = "tab-line-inactive")]
    Inactive,
}

impl From<bool> for TabLineFaceRole {
    fn from(active: bool) -> Self {
        if active { Self::Active } else { Self::Inactive }
    }
}

impl TabLineFaceRole {
    pub(crate) fn name(self) -> &'static str {
        self.into()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BaseFacePolicy {
    BufferFaceIncludingOverlays,
    OverlayStringAtAnchor,
    DisplayPropertyUnderlyingFace,
    /// A window-owned basic face whose effective definition can be replaced
    /// buffer-locally through `face-remapping-alist`.
    BufferRemappedBasicFace(BasicFaceId),
    /// A frame-owned basic face with no associated buffer remapping context.
    FrameBasicFace(BasicFaceId),
}

impl From<DisplayOrigin> for BaseFacePolicy {
    fn from(origin: DisplayOrigin) -> Self {
        match origin {
            DisplayOrigin::BufferText { .. } => Self::BufferFaceIncludingOverlays,
            DisplayOrigin::OverlayString { .. } => Self::OverlayStringAtAnchor,
            DisplayOrigin::DisplayPropertyString { .. } => Self::DisplayPropertyUnderlyingFace,
            DisplayOrigin::LinePrefix { .. } | DisplayOrigin::WrapPrefix { .. } => {
                Self::BufferRemappedBasicFace(BasicFaceId::Default)
            }
            DisplayOrigin::ModeLine { selected } => Self::BufferRemappedBasicFace(if selected {
                BasicFaceId::ModeLineActive
            } else {
                BasicFaceId::ModeLineInactive
            }),
            DisplayOrigin::HeaderLine { selected } => Self::BufferRemappedBasicFace(if selected {
                BasicFaceId::HeaderLineActive
            } else {
                BasicFaceId::HeaderLineInactive
            }),
            DisplayOrigin::TabLine => Self::BufferRemappedBasicFace(BasicFaceId::TabLine),
            DisplayOrigin::TabBar => Self::FrameBasicFace(BasicFaceId::TabBar),
        }
    }
}

#[cfg(test)]
#[path = "display_face_policy/tests/display_face_policy_test.rs"]
mod tests;
