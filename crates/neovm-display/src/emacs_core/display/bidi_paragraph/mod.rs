//! The base direction of the paragraphs of a buffer.
//!
//! A port of the paragraph half of GNU `src/bidi.c`: where a paragraph starts
//! and ends, which character decides its direction, and which direction a line
//! without a deciding character keeps.
//!
//! The direction of a displayed line belongs to its *paragraph*, and a
//! paragraph is usually many lines long, so no line can answer for itself.
//! [`ParagraphWalk`] is GNU's iterator reduced to that question: it starts
//! where the window starts and moves down line by line, because in GNU a line
//! that has no strong character keeps the direction of the text the *window*
//! showed above it.

use neomacs_display_protocol::bidi::{BidiClass, bidi_class};
use neovm_edit::buffer::{Buffer, BufferId, CharPos0, EmacsBytePos};
use neovm_edit::emacs_core::textprop::{
    WindowBufferLookup, builtin_get_char_property_with_window_lookup,
    builtin_next_single_char_property_change_in_buffers_with_symbols,
};
use neovm_eval::emacs_core::eval::Context;
use neovm_text::emacs_core::regex::{
    BufferRegexpMatchContext, buffer_regexp_syntax_dependency_compiled_with_symbols,
    match_len_at_compiled,
};
use neovm_text::emacs_core::regex_emacs::{CompiledPattern, WordBoundaryLookup};
use neovm_text::emacs_core::syntax::SyntaxProperties;
use neovm_value::emacs_char::EmacsChar;
use neovm_value::value::Value;
use smallvec::{SmallVec, smallvec};
use std::rc::Rc;

use super::xdisp::{TextReplacement, display_prop_replacement};
use crate::window::WindowId;

/// GNU `MAX_PARAGRAPH_SEARCH`: lines to look back for a paragraph start.
const MAX_PARAGRAPH_SEARCH: usize = 7500;
/// GNU `MAX_STRONG_CHAR_SEARCH`: characters to look at for a strong one.
const MAX_STRONG_CHAR_SEARCH: usize = 100_000;
/// GNU `MAX_DISP_SCAN`: characters to look ahead for a `display` property.
const MAX_DISPLAY_SCAN: usize = 250;

/// The base direction of a paragraph. GNU `L2R` and `R2L`; `NEUTRAL_DIR` is
/// `None` wherever it can occur.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, strum::EnumIs)]
pub enum BaseDirection {
    LeftToRight,
    RightToLeft,
}

impl BaseDirection {
    /// The direction CLASS decides, if it is a strong one.
    fn of_strong(class: BidiClass) -> Option<Self> {
        match class {
            BidiClass::L => Some(Self::LeftToRight),
            BidiClass::R | BidiClass::AL => Some(Self::RightToLeft),
            _ => None,
        }
    }
}

/// The kind of frame the text is shown on. GNU `FRAME_WINDOW_P`: an image
/// replaces text on a graphical frame only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DisplayTarget {
    Graphical,
    Terminal,
}

impl DisplayTarget {
    /// The kind of the selected frame.
    pub fn of_selected_frame(eval: &Context) -> Self {
        match eval
            .frame_manager()
            .selected_frame()
            .and_then(|frame| frame.effective_window_system())
        {
            Some(_) => Self::Graphical,
            None => Self::Terminal,
        }
    }

    fn is_graphical(self) -> bool {
        self == Self::Graphical
    }
}

/// The value of the per-buffer variable NAME in BUFFER.
///
/// The bidi variables are per-buffer slots (GNU `BVAR`), so the slot is read
/// directly, then a buffer-local binding, then the global value.
pub(crate) fn buffer_variable(eval: &Context, buffer: BufferId, name: &str) -> Value {
    if let Some(buffer) = eval.edit.buffers.get(buffer) {
        if let Some(info) = neovm_edit::buffer::buffer::lookup_buffer_slot(name) {
            return buffer.slots()[info.offset.index()];
        }
        if let Some(value) = buffer.get_buffer_local(name) {
            return value;
        }
    }
    eval.builtin_var_value_by_name(name).unwrap_or(Value::NIL)
}

/// What a paragraph boundary has to look like.
enum BoundaryPattern {
    /// GNU's default `paragraph_start_re`, `^\(\f\|[ \t]*\)$`.
    BlankOrFormFeedLine,
    /// GNU's default `paragraph_separate_re`, `^[ \t\f]*$`.
    WhitespaceLine,
    /// `bidi-paragraph-start-re` or `bidi-paragraph-separate-re`.
    Regexp(Rc<CompiledPattern>),
}

/// How the text at a position relates to the paragraph before it.
/// GNU `bidi_at_paragraph_end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParagraphEdge {
    /// A separator of this many bytes begins here.
    Separator { len: usize },
    /// A new paragraph begins here.
    Start,
}

/// One character as the bidi iterator sees it. GNU `bidi_fetch_char`.
#[derive(Clone, Copy, Debug)]
struct FetchedChar {
    class: BidiClass,
    end: EmacsBytePos,
    /// Buffer characters it stands for.
    chars: usize,
}

/// The nearest text a `display` property replaces, at or after some position.
#[derive(Clone, Copy, Debug)]
enum NextReplacement {
    /// None begins before UNTIL.
    ClearUntil(EmacsBytePos),
    Run {
        start: EmacsBytePos,
        end: EmacsBytePos,
        replacement: TextReplacement,
    },
}

/// The accessible text of one buffer, with what decides its paragraphs.
struct ParagraphText<'a> {
    eval: &'a Context,
    buffer: &'a Buffer,
    /// The object `display` properties are read from: the window, so that
    /// overlays of other windows do not count, or the buffer.
    property_object: Value,
    target: DisplayTarget,
    begv: EmacsBytePos,
    zv: EmacsBytePos,
    start: BoundaryPattern,
    separate: BoundaryPattern,
}

impl<'a> ParagraphText<'a> {
    fn new(eval: &'a Context, subject: Subject) -> Option<Self> {
        let buffer = eval.edit.buffers.get(subject.buffer)?;
        let accessible = buffer.accessible_emacs_byte_region();
        let boundary = |name, default| {
            // GNU signals from redisplay when the regexp does not compile; the
            // default keeps the text displayed.
            buffer_variable(eval, subject.buffer, name)
                .as_lisp_string()
                .and_then(|pattern| {
                    buffer_regexp_syntax_dependency_compiled_with_symbols(
                        buffer,
                        pattern,
                        false,
                        false,
                        eval.symbol_mode(),
                    )
                    .ok()
                })
                .map_or(default, |(_, compiled)| BoundaryPattern::Regexp(compiled))
        };
        Some(Self {
            eval,
            buffer,
            property_object: subject.window.map_or_else(
                || Value::make_buffer(subject.buffer),
                |window| Value::make_window(window.0),
            ),
            target: subject.target,
            begv: accessible.start(),
            zv: accessible.end(),
            start: boundary(
                "bidi-paragraph-start-re",
                BoundaryPattern::BlankOrFormFeedLine,
            ),
            separate: boundary(
                "bidi-paragraph-separate-re",
                BoundaryPattern::WhitespaceLine,
            ),
        })
    }

    /// Whether no paragraph here can run right to left: every character is
    /// ASCII, or the buffer is unibyte and GNU does not reorder it.
    fn is_left_to_right_only(&self) -> bool {
        !self.buffer.get_multibyte()
            || self.buffer.total_char_len().get() == self.buffer.total_emacs_byte_len().get()
    }

    fn byte_at(&self, pos: EmacsBytePos) -> Option<u8> {
        (pos < self.zv)
            .then(|| self.buffer.emacs_byte_at_pos(pos))
            .flatten()
    }

    fn char_pos(&self, pos: EmacsBytePos) -> CharPos0 {
        self.buffer.emacs_byte_pos_to_char_pos_clamped(pos)
    }

    fn is_newline(&self, pos: EmacsBytePos) -> bool {
        self.byte_at(pos) == Some(b'\n')
    }

    fn is_line_start(&self, pos: EmacsBytePos) -> bool {
        pos <= self.begv || self.is_newline(back(pos))
    }

    /// The start of the line that holds the newline or character before POS.
    /// POS is after BEGV.
    fn line_start_before(&self, pos: EmacsBytePos) -> EmacsBytePos {
        self.buffer
            .prev_newline_emacs_byte(back(pos), self.begv)
            .map_or(self.begv, forward)
    }

    fn line_start_at(&self, pos: EmacsBytePos) -> EmacsBytePos {
        if self.is_line_start(pos) {
            pos
        } else {
            self.line_start_before(pos)
        }
    }

    /// Length of the match of PATTERN at POS. GNU `fast_looking_at`.
    fn match_len(&self, pattern: &BoundaryPattern, pos: EmacsBytePos) -> Option<usize> {
        // Bytes from POS to the end of its line, if they are all in WANTED.
        let rest_of_line = |wanted: &[u8]| {
            if !self.is_line_start(pos) {
                return None;
            }
            let mut end = pos;
            loop {
                match self.byte_at(end) {
                    None | Some(b'\n') => return Some(end.get() - pos.get()),
                    Some(byte) if wanted.contains(&byte) => end = forward(end),
                    Some(_) => return None,
                }
            }
        };
        match pattern {
            BoundaryPattern::WhitespaceLine => rest_of_line(b" \t\x0c"),
            BoundaryPattern::BlankOrFormFeedLine => {
                rest_of_line(b" \t").or_else(|| rest_of_line(b"\x0c").filter(|len| *len == 1))
            }
            BoundaryPattern::Regexp(compiled) => match_len_at_compiled(
                self.buffer,
                compiled,
                pos,
                BufferRegexpMatchContext::new(
                    SyntaxProperties::Ignore,
                    WordBoundaryLookup::default().with_symbol_mode(self.eval.symbol_mode()),
                ),
            )
            .map(|len| len.get()),
        }
    }

    /// GNU `bidi_at_paragraph_end`.
    fn paragraph_edge(&self, pos: EmacsBytePos) -> Option<ParagraphEdge> {
        self.match_len(&self.separate, pos)
            .map(|len| ParagraphEdge::Separator { len })
            .or_else(|| {
                self.match_len(&self.start, pos)
                    .map(|_| ParagraphEdge::Start)
            })
    }

    /// GNU `bidi_find_paragraph_start`.
    fn paragraph_start(&self, mut pos: EmacsBytePos) -> EmacsBytePos {
        for _ in 0..MAX_PARAGRAPH_SEARCH {
            if pos <= self.begv || self.match_len(&self.start, pos).is_some() {
                return pos;
            }
            pos = self.line_start_before(pos);
        }
        self.begv
    }

    /// The direction the first strong character at or after FROM gives its
    /// paragraph. GNU `find_first_strong_char`.
    fn first_strong(&self, from: EmacsBytePos) -> Option<BaseDirection> {
        let mut chars = ParagraphChars::new(self);
        let mut examined = 0;
        let mut pos = from;
        loop {
            if pos >= self.zv {
                return None;
            }
            let fetched = chars.fetch_skipping_isolates(pos);
            pos = fetched.end;
            examined += fetched.chars;
            if let Some(direction) = BaseDirection::of_strong(fetched.class) {
                return Some(direction);
            }
            if examined >= MAX_STRONG_CHAR_SEARCH
                || (fetched.class == BidiClass::B && self.paragraph_edge(pos).is_some())
            {
                return None;
            }
        }
    }

    /// GNU `bidi_paragraph_init` with `NEUTRAL_DIR`: the direction of the
    /// paragraph at POS, or `None` when it has no strong character.
    fn direction_from(&self, pos: EmacsBytePos) -> ParagraphInit {
        // The paragraph after a newline starts behind it. At BEGV that
        // paragraph may not exist yet.
        let pos = if pos > self.begv && self.is_newline(pos) {
            forward(pos)
        } else {
            pos
        };
        let start = self.paragraph_start(pos);
        ParagraphInit {
            start,
            direction: self.first_strong(start),
        }
    }

    /// [`Self::direction_from`] with GNU's `no_default_p`: a paragraph with no
    /// strong character takes the direction of the nearest one above that has
    /// one, and is left to right when there is none.
    fn settled_direction_from(&self, pos: EmacsBytePos) -> BaseDirection {
        let mut paragraph = self.direction_from(pos);
        loop {
            if let Some(direction) = paragraph.direction {
                return direction;
            }
            if paragraph.start <= self.begv {
                return BaseDirection::LeftToRight;
            }
            let start = self.paragraph_start(self.char_start(back(paragraph.start)));
            paragraph = ParagraphInit {
                start,
                direction: self.first_strong(start),
            };
        }
    }

    /// The start of the character that holds the byte at POS.
    fn char_start(&self, mut pos: EmacsBytePos) -> EmacsBytePos {
        while pos > self.begv
            && self
                .byte_at(pos)
                .is_some_and(|byte| (0x80..=0xBF).contains(&byte))
        {
            pos = back(pos);
        }
        pos
    }

    fn may_have_replacements(&self) -> bool {
        !self.buffer.text_props_is_empty() || !self.buffer.overlays().is_empty()
    }

    fn display_property(&self, pos: EmacsBytePos) -> Value {
        let buffer = self.buffer.id();
        builtin_get_char_property_with_window_lookup(
            self.eval.variables(),
            &self.eval.edit.buffers,
            |_| WindowBufferLookup::Buffer(buffer),
            &[
                Value::fixnum(self.char_pos(pos).to_lisp().as_i64()),
                Value::symbol("display"),
                self.property_object,
            ],
        )
        .unwrap_or(Value::NIL)
    }

    fn replacement(&self, pos: EmacsBytePos) -> Option<TextReplacement> {
        let spec = self.display_property(pos);
        if spec.is_nil() {
            return None;
        }
        display_prop_replacement(spec, self.target.is_graphical())
    }

    /// The next position after POS where `display` changes, at most LIMIT.
    fn next_display_change(&self, pos: EmacsBytePos, limit: EmacsBytePos) -> EmacsBytePos {
        let buffer = self.buffer.id();
        builtin_next_single_char_property_change_in_buffers_with_symbols(
            self.eval.variables(),
            |_| WindowBufferLookup::Buffer(buffer),
            &self.eval.edit.buffers,
            &[
                Value::fixnum(self.char_pos(pos).to_lisp().as_i64()),
                Value::symbol("display"),
                Value::make_buffer(buffer),
                Value::fixnum(self.char_pos(limit).to_lisp().as_i64()),
            ],
            self.eval.symbol_mode(),
        )
        .ok()
        .and_then(|value| value.as_fixnum())
        .and_then(|value| usize::try_from(value - 1).ok())
        .map_or(limit, |charpos| {
            self.buffer
                .char_pos_to_emacs_byte_pos_clamped(CharPos0::new(charpos))
        })
        // Always forward, so that a scan ends.
        .clamp(forward(pos).min(limit), limit)
    }

    /// GNU `compute_display_string_pos` and `compute_display_string_end`.
    fn next_replacement(&self, from: EmacsBytePos) -> NextReplacement {
        let limit = self
            .buffer
            .char_pos_to_emacs_byte_pos_clamped(CharPos0::new(
                self.char_pos(from).get() + MAX_DISPLAY_SCAN,
            ))
            .min(self.zv);
        let mut start = from;
        // A position in the middle of a run does not begin one.
        let mut begins_here = from <= self.begv || {
            let before = self.display_property(self.char_start(back(from)));
            before != self.display_property(from)
        };
        while start < limit {
            if begins_here && let Some(replacement) = self.replacement(start) {
                return NextReplacement::Run {
                    start,
                    end: self.next_display_change(start, self.zv),
                    replacement,
                };
            }
            start = self.next_display_change(start, limit);
            begins_here = true;
        }
        NextReplacement::ClearUntil(limit)
    }

    /// The first newline at or after FROM the display shows, not one under a
    /// `display` property.
    fn next_shown_newline(&self, mut from: EmacsBytePos) -> Option<EmacsBytePos> {
        let mut known = NextReplacement::ClearUntil(from);
        loop {
            let (after, found) = self.buffer.nth_newline_emacs_byte(from, self.zv, 1);
            if found == 0 {
                return None;
            }
            let newline = back(after);
            if !self.may_have_replacements() {
                return Some(newline);
            }
            loop {
                known = match known {
                    NextReplacement::ClearUntil(until) if until > newline => return Some(newline),
                    NextReplacement::ClearUntil(until) => self.next_replacement(until),
                    NextReplacement::Run { start, .. } if start > newline => return Some(newline),
                    NextReplacement::Run { end, .. } if end > newline => {
                        from = end;
                        NextReplacement::ClearUntil(end)
                    }
                    NextReplacement::Run { end, .. } => self.next_replacement(end),
                };
                if from > newline {
                    break;
                }
            }
        }
    }
}

/// What GNU `bidi_paragraph_init` found.
struct ParagraphInit {
    start: EmacsBytePos,
    direction: Option<BaseDirection>,
}

/// Reads characters forward, taking each replaced run of text as one.
struct ParagraphChars<'t, 'a> {
    text: &'t ParagraphText<'a>,
    /// `None` when no text here can be replaced.
    replacements: Option<NextReplacement>,
}

impl<'t, 'a> ParagraphChars<'t, 'a> {
    fn new(text: &'t ParagraphText<'a>) -> Self {
        Self {
            text,
            replacements: text
                .may_have_replacements()
                .then_some(NextReplacement::ClearUntil(text.begv)),
        }
    }

    /// GNU `bidi_fetch_char`. The end of the text reads as a paragraph
    /// separator.
    fn fetch(&mut self, pos: EmacsBytePos) -> FetchedChar {
        let text = self.text;
        if pos >= text.zv {
            return FetchedChar {
                class: BidiClass::B,
                end: pos,
                chars: 0,
            };
        }
        if let Some(known) = &mut self.replacements {
            let passed = match *known {
                NextReplacement::ClearUntil(until) => pos >= until,
                NextReplacement::Run { start, .. } => pos > start,
            };
            if passed {
                *known = text.next_replacement(pos);
            }
            if let NextReplacement::Run {
                start,
                end,
                replacement,
            } = *known
                && pos == start
                && end > start
            {
                return FetchedChar {
                    // GNU reads the run as U+2029 or as U+FFFC.
                    class: match replacement {
                        TextReplacement::Stretch => BidiClass::B,
                        TextReplacement::Object => BidiClass::ON,
                    },
                    end,
                    chars: text.char_pos(end).get() - text.char_pos(start).get(),
                };
            }
        }
        let len = text
            .buffer
            .char_after_emacs_byte_len(pos)
            .map_or(1, |len| len.get().max(1));
        FetchedChar {
            class: text
                .buffer
                .char_after_emacs_byte_pos(pos)
                .and_then(EmacsChar::as_rust_char)
                // Raw bytes and the characters above Unicode are strong L.
                .map_or(BidiClass::L, bidi_class),
            end: EmacsBytePos::new(pos.get() + len),
            chars: 1,
        }
    }

    /// GNU `bidi_fetch_char_skip_isolates`: when an isolate begins at POS, the
    /// character that ends it, else the character at POS.
    fn fetch_skipping_isolates(&mut self, pos: EmacsBytePos) -> FetchedChar {
        let mut fetched = self.fetch(pos);
        let mut chars = fetched.chars;
        let mut depth = usize::from(fetched.class.is_isolate_initiator());
        while depth > 0 && fetched.class != BidiClass::B {
            fetched = self.fetch(fetched.end);
            chars += fetched.chars;
            if fetched.class.is_isolate_initiator() {
                depth += 1;
            } else if fetched.class == BidiClass::PDI {
                depth -= 1;
            }
        }
        FetchedChar { chars, ..fetched }
    }
}

fn back(pos: EmacsBytePos) -> EmacsBytePos {
    EmacsBytePos::new(pos.get().saturating_sub(1))
}

fn forward(pos: EmacsBytePos) -> EmacsBytePos {
    EmacsBytePos::new(pos.get() + 1)
}

/// The text a walk is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Subject {
    buffer: BufferId,
    window: Option<WindowId>,
    target: DisplayTarget,
}

/// The direction from a position on, until the next change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectionChange {
    from: CharPos0,
    direction: BaseDirection,
}

/// How far a walk has read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalkProgress {
    /// Every line before the one at LINE is resolved.
    Reading {
        line: EmacsBytePos,
        /// The separator being shown ends here, and the direction is decided
        /// again behind it. GNU `new_paragraph` with `separator_limit`.
        separator_end: Option<EmacsBytePos>,
    },
    /// The whole text is resolved.
    Finished,
}

/// The base directions of the lines of one window, from the window's start
/// down. It reads the text only as far as it is asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParagraphWalk {
    subject: Subject,
    /// In increasing order; the first one is at the start of the walk.
    changes: SmallVec<[DirectionChange; 4]>,
    progress: WalkProgress,
}

impl ParagraphWalk {
    /// Start where a window that shows BUFFER from ORIGIN starts.
    /// GNU `get_visually_first_element`.
    pub fn begin(
        eval: &Context,
        buffer: BufferId,
        window: Option<WindowId>,
        target: DisplayTarget,
        origin: CharPos0,
    ) -> Self {
        let subject = Subject {
            buffer,
            window,
            target,
        };
        let finished = Self {
            subject,
            changes: smallvec![DirectionChange {
                from: CharPos0::new(0),
                direction: BaseDirection::LeftToRight,
            }],
            progress: WalkProgress::Finished,
        };
        let Some(text) = ParagraphText::new(eval, subject) else {
            return finished;
        };
        if text.is_left_to_right_only() {
            return finished;
        }
        let origin = text
            .buffer
            .char_pos_to_emacs_byte_pos_clamped(origin)
            .clamp(text.begv, text.zv);
        if origin == text.zv {
            return finished;
        }
        let start = if text.is_newline(origin) {
            origin
        } else {
            text.line_start_at(origin)
        };
        Self {
            subject,
            changes: smallvec![DirectionChange {
                from: text.char_pos(start),
                direction: text.settled_direction_from(start),
            }],
            progress: WalkProgress::Reading {
                line: start,
                separator_end: None,
            },
        }
    }

    /// The direction of the screen line that starts at POS.
    pub fn direction_at(&mut self, eval: &Context, pos: CharPos0) -> BaseDirection {
        self.resolve_through(eval, pos);
        self.resolved_direction_at(pos)
    }

    /// Read far enough to know the direction of a screen line at POS.
    pub fn resolve_through(&mut self, eval: &Context, pos: CharPos0) {
        if self.progress == WalkProgress::Finished {
            return;
        }
        let Some(text) = ParagraphText::new(eval, self.subject) else {
            self.progress = WalkProgress::Finished;
            return;
        };
        let pos = text.buffer.char_pos_to_emacs_byte_pos_clamped(pos);
        while let WalkProgress::Reading {
            line,
            separator_end,
        } = self.progress
            && line < pos
        {
            self.progress = self.read_line(&text, line, separator_end);
        }
    }

    /// The direction at POS as far as the walk has read.
    pub fn resolved_direction_at(&self, pos: CharPos0) -> BaseDirection {
        let after = self.changes.partition_point(|change| change.from <= pos);
        self.changes[after.saturating_sub(1)].direction
    }

    /// Move over the line at LINE and its newline, as GNU's
    /// `set_iterator_to_next` and `bidi_move_to_visually_next` do.
    fn read_line(
        &mut self,
        text: &ParagraphText<'_>,
        line: EmacsBytePos,
        mut separator_end: Option<EmacsBytePos>,
    ) -> WalkProgress {
        let Some(newline) = text.next_shown_newline(line) else {
            if let Some(end) = separator_end {
                let end = end.max(line);
                if end < text.zv {
                    self.decide_after(text, end);
                }
            }
            return WalkProgress::Finished;
        };
        // A separator that a custom regexp ends inside the line.
        if let Some(end) = separator_end.map(|end| end.max(line))
            && end < newline
        {
            self.decide_after(text, end);
            separator_end = None;
        }
        let next = forward(newline);
        if let Some(ParagraphEdge::Separator { len }) = text.paragraph_edge(next) {
            separator_end = Some(if len > 0 {
                EmacsBytePos::new(next.get() + len)
            } else {
                newline
            });
        }
        if separator_end.is_some_and(|end| newline >= end) {
            self.decide_after(text, newline);
            separator_end = None;
        }
        WalkProgress::Reading {
            line: next,
            separator_end,
        }
    }

    /// Decide the direction again at AT, for the text behind that character.
    fn decide_after(&mut self, text: &ParagraphText<'_>, at: EmacsBytePos) {
        let at = text.char_start(at);
        // A paragraph with no strong character keeps the direction above it.
        let Some(direction) = text.direction_from(at).direction else {
            return;
        };
        if self
            .changes
            .last()
            .is_some_and(|last| last.direction == direction)
        {
            return;
        }
        let from = CharPos0::new(text.char_pos(at).get() + 1);
        self.changes.push(DirectionChange { from, direction });
    }
}

/// The direction of the paragraph around BUFFER's point.
/// GNU `Fcurrent_bidi_paragraph_direction` (`src/xdisp.c`).
pub(crate) fn paragraph_direction_at_point(
    eval: &Context,
    buffer: BufferId,
    target: DisplayTarget,
) -> BaseDirection {
    let subject = Subject {
        buffer,
        window: None,
        target,
    };
    let Some(text) = ParagraphText::new(eval, subject) else {
        return BaseDirection::LeftToRight;
    };
    if text.begv == text.zv || text.is_left_to_right_only() {
        return BaseDirection::LeftToRight;
    }
    let mut pos = text.buffer.point_emacs_byte_pos();
    if pos >= text.zv {
        pos = text.char_start(back(text.zv));
    }
    // From white space that ends its line, go back to the text before it.
    let is_white = |byte: u8| matches!(byte, b' ' | b'\t' | b'\x0c');
    let mut end = pos;
    while text.byte_at(end).is_some_and(is_white) {
        end = forward(end);
    }
    if text.is_newline(end) {
        while pos > text.begv
            && text
                .byte_at(pos)
                .is_some_and(|byte| byte == b'\n' || is_white(byte))
        {
            pos = back(pos);
        }
        pos = text.char_start(pos);
    }
    text.settled_direction_from(pos)
}

#[cfg(test)]
#[path = "tests/bidi_paragraph_test.rs"]
mod tests;
