//! The base direction of each buffer-text row of one window.
//!
//! GNU keeps it in the iterator (`it->bidi_it.paragraph_dir`), so every row of
//! a paragraph shares one answer. Here the rows of one window can come from a
//! walk, from an earlier redisplay, or from the scroll worker.
//! [`RowDirections`] is the one place all of them ask.

use neomacs_display_protocol::glyph_matrix::GlyphRow;
use neovm_core::buffer::{BufferId, CharPos0};
use neovm_core::emacs_core::Context;
use neovm_core::emacs_core::bidi_paragraph::{BaseDirection, DisplayTarget, ParagraphWalk};
use neovm_core::window::{FrameId, WindowId};

use crate::bidi::ParagraphDirection;
use crate::glyph_row_writer::ResolvedRowParagraphDirection;
use crate::incremental_layout::{RetainedWindowKey, RetainedWindowMatrix, ScrollReplay};

/// The text a window shows and where it starts to show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowTextOrigin {
    pub(crate) buffer: BufferId,
    pub(crate) window: WindowId,
    /// The window's start, also when only some of its rows are laid out.
    pub(crate) start: CharPos0,
    pub(crate) target: DisplayTarget,
    /// What the buffer asks for.
    pub(crate) configured: ParagraphDirection,
}

impl WindowTextOrigin {
    pub(crate) fn of_params(params: &crate::types::WindowParams) -> Self {
        Self {
            buffer: BufferId(params.buffer_id),
            window: WindowId(params.window_id as u64),
            start: CharPos0::new(usize::try_from(params.window_start).unwrap_or(0)),
            target: if params.window_system {
                DisplayTarget::Graphical
            } else {
                DisplayTarget::Terminal
            },
            configured: params.bidi_paragraph_directions.text,
        }
    }

    /// The same for rows kept from an earlier layout under KEY.
    pub(crate) fn of_retained(
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        key: &RetainedWindowKey,
        start: CharPos0,
    ) -> Self {
        let graphical = evaluator
            .frame_manager()
            .get(frame)
            .is_some_and(|frame| frame.effective_window_system().is_some());
        Self {
            buffer: BufferId(key.buffer_id),
            window,
            start,
            target: if graphical {
                DisplayTarget::Graphical
            } else {
                DisplayTarget::Terminal
            },
            configured: key.bidi_paragraph_directions.text,
        }
    }
}

/// Decides the direction of the rows of one window.
#[derive(Clone, Debug)]
pub(crate) enum RowDirections {
    /// The buffer fixes one direction for all its text, or none.
    Fixed(ResolvedRowParagraphDirection),
    /// Each paragraph decides for itself.
    ByParagraph(ParagraphWalk),
}

impl From<BaseDirection> for ResolvedRowParagraphDirection {
    fn from(direction: BaseDirection) -> Self {
        match direction {
            BaseDirection::LeftToRight => Self::LeftToRight,
            BaseDirection::RightToLeft => Self::RightToLeft,
        }
    }
}

impl RowDirections {
    pub(crate) fn begin(evaluator: &Context, origin: WindowTextOrigin) -> Self {
        match origin.configured {
            ParagraphDirection::Off => Self::Fixed(ResolvedRowParagraphDirection::Off),
            ParagraphDirection::LeftToRight => {
                Self::Fixed(ResolvedRowParagraphDirection::LeftToRight)
            }
            ParagraphDirection::RightToLeft => {
                Self::Fixed(ResolvedRowParagraphDirection::RightToLeft)
            }
            ParagraphDirection::Auto => Self::ByParagraph(ParagraphWalk::begin(
                evaluator,
                origin.buffer,
                Some(origin.window),
                origin.target,
                origin.start,
            )),
        }
    }

    /// The direction of the row that starts at START.
    pub(crate) fn of_row(
        &mut self,
        evaluator: &Context,
        start: CharPos0,
    ) -> ResolvedRowParagraphDirection {
        self.resolve_through(evaluator, start);
        self.resolved_of_row(start)
    }

    /// Read the text down to a row that starts at END.
    pub(crate) fn resolve_through(&mut self, evaluator: &Context, end: CharPos0) {
        match self {
            Self::Fixed(_) => {}
            Self::ByParagraph(walk) => walk.resolve_through(evaluator, end),
        }
    }

    /// [`Self::of_row`] for a row the text has been read down to.
    pub(crate) fn resolved_of_row(&self, start: CharPos0) -> ResolvedRowParagraphDirection {
        match self {
            Self::Fixed(direction) => *direction,
            Self::ByParagraph(walk) => walk.resolved_direction_at(start).into(),
        }
    }

    /// Whether finished rows still have the directions of their paragraphs, so
    /// that they can be shown again.
    ///
    /// An edit or another window start can turn a row whose own text did not
    /// change.
    pub(crate) fn hold_for<'row>(
        &mut self,
        evaluator: &Context,
        rows: impl IntoIterator<Item = &'row GlyphRow>,
    ) -> bool {
        rows.into_iter()
            .filter(|row| row.enabled && !RetainedWindowMatrix::is_chrome_role(row.role))
            .all(|row| {
                self.of_row(evaluator, CharPos0::new(row.start_charpos))
                    .is_reversed()
                    == row.reversed_p
            })
    }

    /// Whether REPLAY's kept rows still have the directions of their
    /// paragraphs in the window PARAMS describes.
    pub(crate) fn hold_for_scroll(
        evaluator: &Context,
        params: &crate::types::WindowParams,
        replay: &ScrollReplay,
    ) -> bool {
        Self::begin(
            evaluator,
            WindowTextOrigin {
                start: CharPos0::new(usize::try_from(replay.new_window_start).unwrap_or(0)),
                ..WindowTextOrigin::of_params(params)
            },
        )
        .hold_for(evaluator, replay.reused_rows.iter().map(|(_, row)| &**row))
    }
}
