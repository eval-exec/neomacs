//! `fontification-functions` along the offscreen measuring walk.
//!
//! GNU `window_text_pixel_size` moves a display iterator, so the walk enters
//! `handle_fontified_prop` (`src/xdisp.c:4660-4790`) at each stop it reaches,
//! before the display and invisible properties there are read. The batch
//! scanner is not an iterator; this cursor gives it the same stops. Text past
//! Y-LIMIT is never fontified, because the walk never reaches it.
use super::*;

/// How far one look-ahead searches for unfontified text, in characters. It
/// keeps a bounded measurement of a large fontified buffer from walking every
/// interval of that buffer.
const LOOK_AHEAD: i64 = 4096;

/// Whether visiting a stop ran Lisp. After [`Self::RanLisp`] every property,
/// position and end the walk derived from the buffer is stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub(super) enum StopVisit {
    Quiet,
    RanLisp,
}

/// The next place the walk has to look for unfontified text.
#[derive(Clone, Copy, Debug)]
enum NextStop {
    /// `fontification-functions` is nil, or a declining function left no
    /// further stop.
    Never,
    At(EmacsBytePos),
}

pub(super) struct MeasureFontification {
    buffer: BufferId,
    /// The measured window's point, which centres GNU's large narrowing.
    window_point: i64,
    next: NextStop,
}

impl MeasureFontification {
    /// GNU `start_display` enters the hook at FROM before the walk rewinds to
    /// the beginning of FROM's display line.
    pub(super) fn begin(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        window: crate::window::WindowId,
        buffer: BufferId,
        from: EmacsBytePos,
    ) -> Result<(Self, StopVisit), Flow> {
        let mut cursor = Self {
            buffer,
            window_point: 1,
            next: NextStop::Never,
        };
        if hook_runtime::hook_value_by_id(eval, FONTIFICATION_FUNCTIONS.id())
            .is_none_or(|hook| hook.is_nil())
        {
            return Ok((cursor, StopVisit::Quiet));
        }
        cursor.window_point =
            super::super::window_cmds::builtin_window_point(eval, &[Value::make_window(window.0)])?
                .as_int()
                .unwrap_or(1);
        let visit = cursor.visit(eval, from)?;
        cursor.next = NextStop::At(EmacsBytePos::new(0));
        Ok((cursor, visit))
    }

    #[inline]
    pub(super) fn is_due(&self, scan: EmacsBytePos) -> bool {
        match self.next {
            NextStop::Never => false,
            NextStop::At(stop) => scan >= stop,
        }
    }

    /// Enter the hook at SCAN if the text there is unfontified, and find the
    /// next stop.
    pub(super) fn visit(
        &mut self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
        scan: EmacsBytePos,
    ) -> Result<StopVisit, Flow> {
        let Some((pos, limit)) = self.window_from(eval, scan) else {
            self.next = NextStop::Never;
            return Ok(StopVisit::Quiet);
        };
        let mode = fontification_boundary::mode();
        let unfontified = next_unfontified_position(eval, pos, limit, mode)?;
        if unfontified > pos {
            self.stop_at(eval, unfontified);
            return Ok(StopVisit::Quiet);
        }
        // A one-character request enters the hook once, at POS.
        let _ = ensure_fontified_for_redisplay_for_window(
            eval,
            self.buffer,
            pos - 1,
            pos,
            self.window_point,
        )?;
        let next = if eval.edit.buffers.current_buffer_id() != Some(self.buffer) {
            None
        } else if get_fontified_property(eval, pos)?.is_nil() {
            next_declining_fontification_stop(eval, self.buffer, pos)
        } else {
            Some(pos + 1)
        };
        match next {
            Some(next) => self.stop_at(eval, next),
            None => self.next = NextStop::Never,
        }
        Ok(StopVisit::RanLisp)
    }

    /// SCAN as a Lisp position with the exclusive end of its look-ahead, or
    /// `None` at the end of the buffer.
    fn window_from(
        &self,
        eval: &neovm_eval::emacs_core::eval::Context,
        scan: EmacsBytePos,
    ) -> Option<(i64, i64)> {
        let buffer = eval.edit.buffers.get(self.buffer)?;
        let pos = buffer.emacs_byte_pos_to_lisp_char_pos(scan).as_i64();
        let end = buffer.point_max_lisp_char_pos().as_i64();
        (pos < end).then(|| (pos, pos.saturating_add(LOOK_AHEAD).min(end)))
    }

    fn stop_at(&mut self, eval: &neovm_eval::emacs_core::eval::Context, pos: i64) {
        self.next = eval
            .edit
            .buffers
            .get(self.buffer)
            .map_or(NextStop::Never, |buffer| {
                NextStop::At(buffer.lisp_pos_to_emacs_byte_pos(LispCharPos1::new(pos)))
            });
    }
}

/// Byte positions of the walk, held as character positions while Lisp runs.
/// GNU's iterator keeps character positions, so an edit by the hook leaves
/// them on character boundaries inside the buffer.
pub(super) struct AnchoredPositions<const N: usize> {
    buffer: BufferId,
    chars: [LispCharPos1; N],
}

impl<const N: usize> AnchoredPositions<N> {
    pub(super) fn capture(
        eval: &neovm_eval::emacs_core::eval::Context,
        buffer: BufferId,
        positions: [EmacsBytePos; N],
    ) -> Option<Self> {
        let source = eval.edit.buffers.get(buffer)?;
        Some(Self {
            buffer,
            chars: positions.map(|pos| source.emacs_byte_pos_to_lisp_char_pos(pos)),
        })
    }

    /// The same characters' byte positions now, clamped to the accessible
    /// region. `None` when the hook killed the buffer.
    pub(super) fn resolve(
        &self,
        eval: &neovm_eval::emacs_core::eval::Context,
    ) -> Option<[EmacsBytePos; N]> {
        let source = eval.edit.buffers.get(self.buffer)?;
        let (begin, end) = (
            source.point_min_lisp_char_pos(),
            source.point_max_lisp_char_pos(),
        );
        Some(
            self.chars
                .map(|pos| source.lisp_pos_to_emacs_byte_pos(pos.clamp(begin, end))),
        )
    }

    /// Whether the last of these positions no longer exists because the
    /// accessible region ends before it.
    pub(super) fn last_is_past_buffer_end(
        &self,
        eval: &neovm_eval::emacs_core::eval::Context,
    ) -> bool {
        let Some((buffer, last)) = eval.edit.buffers.get(self.buffer).zip(self.chars.last()) else {
            return false;
        };
        buffer.point_max_lisp_char_pos() < *last
    }
}
