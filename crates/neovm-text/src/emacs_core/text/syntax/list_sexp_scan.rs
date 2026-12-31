//! GNU `scan_lists` (`src/syntax.c:2654-3057`), the one scan behind
//! `scan-lists` and `scan-sexps`.
//!
//! The scan holds no borrow between two steps. It pauses on
//! [`SyntaxScanPause::Propertize`] before it reads past the propertized
//! frontier, and on [`SyntaxScanPause::PollQuit`] every 65,536 steps (GNU
//! `rarely_quit (++quit_count)`), and goes on from where it stopped.

use super::comment_scan::{CommentScanPause, ForwardCommentScanner};
use super::*;

/// Why an incremental syntax scanner stopped.
pub(super) enum SyntaxScanPause<T> {
    Finished(T),
    Propertize(CharPos0),
    PollQuit,
}

/// What a scan counts: GNU `sexpflag`, with the depth only `scan-lists` has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScanUnit {
    /// Lists only, from a point that is `depth` lists deep.
    Lists { depth: i64 },
    /// Every expression: words, strings and paired delimiters as well.
    Sexps,
}

impl ScanUnit {
    const fn initial_depth(self) -> i64 {
        match self {
            Self::Lists { depth } => depth,
            Self::Sexps => 0,
        }
    }

    /// `multibyte-syntax-as-symbol` is for expressions only.
    fn policy(self, policy: SexpScanPolicy) -> SexpScanPolicy {
        SexpScanPolicy {
            multibyte_syntax_as_symbol: policy.multibyte_syntax_as_symbol && self == Self::Sexps,
            ..policy
        }
    }
}

pub(super) type ListScanOutcome = Result<Option<usize>, ScanListError>;

/// Which half of a pair the next paired delimiter (class `$`) is: GNU
/// `mathexit`. It lives as long as the scan, not as long as one expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MathDelimiter {
    Opens,
    Closes,
}

impl MathDelimiter {
    /// The role of the delimiter just met; the next one has the other role.
    fn take(&mut self) -> Self {
        let next = match self {
            Self::Opens => Self::Closes,
            Self::Closes => Self::Opens,
        };
        std::mem::replace(self, next)
    }
}

/// What ends a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StringEnd {
    /// The same quote (class `"`).
    Quote(EmacsChar),
    /// Any fence (class `|`).
    Fence,
}

impl StringEnd {
    fn is(self, ch: EmacsChar, class: SyntaxClass) -> bool {
        match self {
            Self::Quote(quote) => class == SyntaxClass::StringDelim && ch == quote,
            Self::Fence => class == SyntaxClass::StringFence,
        }
    }
}

/// Where the scan stands in the nesting of the text. Both directions share it.
struct ListScanState {
    unit: ScanUnit,
    idx: usize,
    remaining: u64,
    depth: i64,
    min_depth: i64,
    last_good: usize,
    math: MathDelimiter,
    quit_steps: u32,
}

impl ListScanState {
    fn new(unit: ScanUnit, from: usize, count: u64) -> Self {
        let depth = unit.initial_depth();
        Self {
            unit,
            idx: from,
            remaining: count,
            depth,
            min_depth: if depth > 0 { 0 } else { depth },
            last_good: from,
            math: MathDelimiter::Opens,
            quit_steps: 0,
        }
    }

    /// Whether a word or a string that starts here is an expression to count.
    fn counts_atoms(&self) -> bool {
        self.unit == ScanUnit::Sexps && self.depth == 0
    }

    fn unbalanced(&self) -> ScanListError {
        ScanListError::unbalanced(self.last_good, self.idx)
    }

    /// The end of the accessible text: fine between two objects only.
    fn at_text_edge(&self) -> ListScanOutcome {
        if self.depth == 0 {
            Ok(None)
        } else {
            Err(self.unbalanced())
        }
    }

    /// One object is complete.
    fn finish_one(&mut self) {
        self.remaining -= 1;
    }

    /// Step over the near end of a list, as seen in the scan's direction.
    fn enter_list(&mut self) {
        self.depth += 1;
        if self.depth == 0 {
            self.finish_one();
        }
    }

    /// Step over the far end of a list.
    fn leave_list(&mut self) -> Result<(), ScanListError> {
        self.depth -= 1;
        if self.depth == 0 {
            self.finish_one();
        } else if self.depth < self.min_depth {
            return Err(ScanListError::containing_ends_prematurely(
                self.last_good,
                self.idx,
            ));
        }
        Ok(())
    }

    fn cross_math_delimiter(&mut self) -> Result<(), ScanListError> {
        match self.math.take() {
            MathDelimiter::Opens => {
                self.enter_list();
                Ok(())
            }
            MathDelimiter::Closes => self.leave_list(),
        }
    }

    fn tick_quit(&mut self) -> bool {
        tick_quit(&mut self.quit_steps)
    }
}

/// Check whether a character at `idx` begins a comment (single-char `<`,
/// comment fence `!`, or two-char `COMMENT_START_FIRST` + `COMMENT_START_SECOND`).
///
/// Returns `Ok(Some(scanner))` positioned right after the opener if a comment
/// starts here, `Ok(None)` if not, or `Err(CharPos0)` if peeking the second
/// character of a potential two-character opener crosses `propertized_end`.
fn try_enter_comment_forward(
    buf: &Buffer,
    chars: &mut BufferChars,
    idx: usize,
    stop: usize,
    table: &SyntaxTable,
    prop_cache: &SyntaxPropRange<'_>,
    class: SyntaxClass,
    flags: SyntaxFlags,
    propertized_end: Option<usize>,
) -> Result<Option<ForwardCommentScanner>, CharPos0> {
    // GNU forms a two-character opener before single-character `<` / `!`.
    if flags.contains(SyntaxFlags::COMMENT_START_FIRST) {
        let next_idx = idx + 1;
        if next_idx < stop {
            if propertized_end.is_some_and(|limit| next_idx >= limit) {
                return Err(CharPos0::new(next_idx));
            }
            let c2 = chars.char_at(next_idx);
            let entry2 = effective_syntax_entry_for_abs_char(buf, table, c2, next_idx, prop_cache);
            let capabilities = CommentMarkerCapabilities::between(flags, entry2.flags);
            if let Some(flavor) = capabilities.opener {
                let after = buffer_char_to_emacs_byte_pos(buf, CharPos0::new(next_idx + 1));
                return Ok(Some(ForwardCommentScanner::in_body(after, flavor)));
            }
        }
    }

    if class == SyntaxClass::Comment {
        let flavor = CommentFlavor::single(flags);
        let after = buffer_char_to_emacs_byte_pos(buf, CharPos0::new(idx + 1));
        return Ok(Some(ForwardCommentScanner::in_body(after, flavor)));
    }

    if class == SyntaxClass::CommentFence {
        let after = buffer_char_to_emacs_byte_pos(buf, CharPos0::new(idx + 1));
        return Ok(Some(ForwardCommentScanner::in_fence(after)));
    }

    Ok(None)
}

#[inline]
fn propertized_end_byte(buf: &Buffer, propertized_end: Option<usize>) -> Option<EmacsBytePos> {
    propertized_end.map(|limit| buffer_char_to_emacs_byte_pos(buf, CharPos0::new(limit)))
}

#[inline]
fn tick_quit(quit_steps: &mut u32) -> bool {
    *quit_steps = quit_steps.wrapping_add(1);
    (*quit_steps & 0xffff) == 0
}

// ===========================================================================
// Forward
// ===========================================================================

enum ForwardPhase {
    /// Before a character that starts something: the top of GNU's loop.
    Between,
    /// Behind an escape, before the character it quotes.
    AfterEscape,
    /// In a word that is an expression.
    InAtom {
        escaped: bool,
    },
    InString {
        end: StringEnd,
        escaped: bool,
    },
    InComment {
        scanner: ForwardCommentScanner,
    },
}

pub(super) struct ForwardListScan {
    state: ListScanState,
    phase: ForwardPhase,
}

impl ForwardListScan {
    pub(super) fn new(unit: ScanUnit, from: usize, count: u64) -> Self {
        Self {
            state: ListScanState::new(unit, from, count),
            phase: ForwardPhase::Between,
        }
    }

    pub(super) fn step(
        &mut self,
        buf: &Buffer,
        table: &SyntaxTable,
        prop_cache: &SyntaxPropRange<'_>,
        policy: SexpScanPolicy,
        propertized_end: Option<usize>,
    ) -> SyntaxScanPause<ListScanOutcome> {
        let Self { state, phase } = self;
        let policy = state.unit.policy(policy);
        let mut chars = BufferChars::new(buf, CharPos0::ZERO);
        let accessible = buf.accessible_char_region();
        let stop = accessible.end().get();
        let comment_prop_byte = propertized_end_byte(buf, propertized_end);

        // The text can change while Lisp runs between two steps.
        state.idx = state.idx.clamp(accessible.start().get(), stop);
        if let ForwardPhase::InComment { scanner } = phase {
            scanner.clamp_pos(buf.accessible_emacs_byte_region().end());
        }

        while state.remaining > 0 {
            match phase {
                ForwardPhase::Between => {
                    if state.idx >= stop {
                        return SyntaxScanPause::Finished(state.at_text_edge());
                    }
                    if propertized_end.is_some_and(|limit| state.idx >= limit) {
                        return SyntaxScanPause::Propertize(CharPos0::new(state.idx));
                    }

                    let ch = chars.char_at(state.idx);
                    let entry =
                        effective_syntax_entry_for_abs_char(buf, table, ch, state.idx, prop_cache);
                    let class = sexp_syntax_class(ch, entry.class, policy);
                    // GNU reads the `p` flag of the raw entry, and it hides a
                    // comment that starts here.
                    let prefix = entry.flags.contains(SyntaxFlags::PREFIX);
                    if state.depth == state.min_depth {
                        state.last_good = state.idx;
                    }

                    if policy.ignore_comments {
                        match try_enter_comment_forward(
                            buf,
                            &mut chars,
                            state.idx,
                            stop,
                            table,
                            prop_cache,
                            class,
                            entry.flags,
                            propertized_end,
                        ) {
                            Ok(Some(scanner)) => {
                                if prefix {
                                    state.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                                } else {
                                    *phase = ForwardPhase::InComment { scanner };
                                }
                                if state.tick_quit() {
                                    return SyntaxScanPause::PollQuit;
                                }
                                continue;
                            }
                            Ok(None) => {}
                            Err(need_prop) => return SyntaxScanPause::Propertize(need_prop),
                        }
                    }

                    state.idx += 1;
                    match class {
                        _ if prefix => {}
                        SyntaxClass::Open => state.enter_list(),
                        SyntaxClass::Close => {
                            if let Err(error) = state.leave_list() {
                                return SyntaxScanPause::Finished(Err(error));
                            }
                        }
                        SyntaxClass::Math if state.unit == ScanUnit::Sexps => {
                            // GNU keeps the character it last read, and that is
                            // already the next one when it looked for the second
                            // half of a comment starter.
                            if state.idx < stop
                                && (entry.flags.contains(SyntaxFlags::COMMENT_START_FIRST)
                                    || chars.char_at(state.idx) == ch)
                            {
                                state.idx += 1;
                            }
                            if let Err(error) = state.cross_math_delimiter() {
                                return SyntaxScanPause::Finished(Err(error));
                            }
                        }
                        SyntaxClass::StringDelim => {
                            *phase = ForwardPhase::InString {
                                end: StringEnd::Quote(ch),
                                escaped: false,
                            };
                        }
                        SyntaxClass::StringFence => {
                            *phase = ForwardPhase::InString {
                                end: StringEnd::Fence,
                                escaped: false,
                            };
                        }
                        SyntaxClass::Escape | SyntaxClass::CharQuote => {
                            *phase = ForwardPhase::AfterEscape;
                        }
                        SyntaxClass::Word | SyntaxClass::Symbol if state.counts_atoms() => {
                            *phase = ForwardPhase::InAtom { escaped: false };
                        }
                        SyntaxClass::Word
                        | SyntaxClass::Symbol
                        | SyntaxClass::Math
                        | SyntaxClass::Whitespace
                        | SyntaxClass::Punctuation
                        | SyntaxClass::Quote
                        | SyntaxClass::Comment
                        | SyntaxClass::EndComment
                        | SyntaxClass::InheritStd
                        | SyntaxClass::CommentFence => {}
                    }
                }

                ForwardPhase::AfterEscape => {
                    if state.idx >= stop {
                        return SyntaxScanPause::Finished(Err(state.unbalanced()));
                    }
                    state.idx += 1;
                    *phase = if state.counts_atoms() {
                        ForwardPhase::InAtom { escaped: false }
                    } else {
                        ForwardPhase::Between
                    };
                }

                ForwardPhase::InAtom { escaped } => {
                    if state.idx >= stop {
                        if *escaped {
                            return SyntaxScanPause::Finished(Err(state.unbalanced()));
                        }
                        state.finish_one();
                        *phase = ForwardPhase::Between;
                        continue;
                    }
                    if *escaped {
                        *escaped = false;
                        state.idx += 1;
                    } else {
                        if propertized_end.is_some_and(|limit| state.idx >= limit) {
                            return SyntaxScanPause::Propertize(CharPos0::new(state.idx));
                        }
                        let c = chars.char_at(state.idx);
                        let raw = effective_syntax_entry_for_abs_char(
                            buf, table, c, state.idx, prop_cache,
                        )
                        .class;
                        match sexp_syntax_class(c, raw, policy) {
                            SyntaxClass::Escape | SyntaxClass::CharQuote => {
                                state.idx += 1;
                                *escaped = true;
                            }
                            SyntaxClass::Word | SyntaxClass::Symbol | SyntaxClass::Quote => {
                                state.idx += 1;
                            }
                            _ => {
                                state.finish_one();
                                *phase = ForwardPhase::Between;
                            }
                        }
                    }
                }

                ForwardPhase::InString { end, escaped } => {
                    if state.idx >= stop {
                        // GNU steps over an escape and the character it quotes
                        // before it looks for the end of the text.
                        if *escaped {
                            state.idx += 1;
                        }
                        return SyntaxScanPause::Finished(Err(state.unbalanced()));
                    }
                    if *escaped {
                        *escaped = false;
                        state.idx += 1;
                    } else {
                        if propertized_end.is_some_and(|limit| state.idx >= limit) {
                            return SyntaxScanPause::Propertize(CharPos0::new(state.idx));
                        }
                        let c = chars.char_at(state.idx);
                        let raw = effective_syntax_entry_for_abs_char(
                            buf, table, c, state.idx, prop_cache,
                        )
                        .class;
                        let class = sexp_syntax_class(c, raw, policy);
                        state.idx += 1;
                        if end.is(c, class) {
                            if state.counts_atoms() {
                                state.finish_one();
                            }
                            *phase = ForwardPhase::Between;
                        } else if matches!(class, SyntaxClass::Escape | SyntaxClass::CharQuote) {
                            *escaped = true;
                        }
                    }
                }

                ForwardPhase::InComment { scanner } => {
                    let byte_prop_cache = SyntaxPropByteRun::new(prop_cache.props());
                    let pause = scanner.step(
                        buf,
                        table,
                        &byte_prop_cache,
                        policy.comment_end_escape,
                        comment_prop_byte,
                        &mut state.quit_steps,
                    );
                    state.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                    match pause {
                        CommentScanPause::Finished(complete) => {
                            *phase = ForwardPhase::Between;
                            // An open comment at the end of the text counts as
                            // an object, unless a list is still open.
                            if !complete && state.depth == 0 {
                                state.finish_one();
                            }
                            continue;
                        }
                        CommentScanPause::Propertize(at) => return SyntaxScanPause::Propertize(at),
                        CommentScanPause::PollQuit => return SyntaxScanPause::PollQuit,
                    }
                }
            }

            if state.tick_quit() {
                return SyntaxScanPause::PollQuit;
            }
        }

        SyntaxScanPause::Finished(Ok(Some(state.idx)))
    }
}

// ===========================================================================
// Backward
// ===========================================================================

pub(super) struct BackwardListScan {
    state: ListScanState,
}

impl BackwardListScan {
    pub(super) fn new(unit: ScanUnit, from: usize, count: u64) -> Self {
        Self {
            state: ListScanState::new(unit, from, count),
        }
    }

    /// Scan until the end or the next poll for a quit. A backward scan reads
    /// only text before its start, which is propertized before it begins.
    pub(super) fn step(
        &mut self,
        buf: &Buffer,
        table: &SyntaxTable,
        prop_cache: &SyntaxPropRange<'_>,
        policy: SexpScanPolicy,
    ) -> SyntaxScanPause<ListScanOutcome> {
        let accessible = buf.accessible_char_region();
        let mut text = BackwardText {
            buf,
            chars: BufferChars::new(buf, CharPos0::ZERO),
            table,
            prop_cache,
            policy: self.state.unit.policy(policy),
            stop: accessible.start().get(),
        };
        self.state.idx = self.state.idx.clamp(text.stop, accessible.end().get());

        while self.state.remaining > 0 {
            if self.state.idx <= text.stop {
                return SyntaxScanPause::Finished(self.state.at_text_edge());
            }
            if let Err(error) = self.scan_one(&mut text) {
                return SyntaxScanPause::Finished(Err(error));
            }
            if self.state.tick_quit() {
                return SyntaxScanPause::PollQuit;
            }
        }
        SyntaxScanPause::Finished(Ok(Some(self.state.idx)))
    }

    /// One round of GNU's `while (from > stop)`.
    fn scan_one(&mut self, text: &mut BackwardText<'_>) -> Result<(), ScanListError> {
        let state = &mut self.state;
        state.idx -= 1;
        let (ch, entry) = text.entry_at(state.idx);
        if state.depth == state.min_depth {
            state.last_good = state.idx;
        }

        let mut class = sexp_syntax_class(ch, entry.class, text.policy);
        let mut flavor = CommentFlavor::single(entry.flags);
        if text.policy.ignore_comments
            && state.idx > text.stop
            && entry.flags.contains(SyntaxFlags::COMMENT_END_SECOND)
        {
            let (_, first) = text.entry_at(state.idx - 1);
            if let Some(two_char) =
                CommentMarkerCapabilities::between(first.flags, entry.flags).ender
            {
                state.idx -= 1;
                class = SyntaxClass::EndComment;
                flavor = two_char;
            }
        }

        // Quoting turns anything except a comment-ender into a word character.
        if class != SyntaxClass::EndComment && text.quoted(state.idx) {
            state.idx -= 1;
            class = SyntaxClass::Word;
        } else if entry.flags.contains(SyntaxFlags::PREFIX) {
            return Ok(());
        }

        match class {
            SyntaxClass::Word
            | SyntaxClass::Symbol
            | SyntaxClass::Escape
            | SyntaxClass::CharQuote => {
                if state.counts_atoms() {
                    while let Some(before) = text.atom_goes_on_before(state.idx) {
                        state.idx = before;
                    }
                    state.finish_one();
                }
            }
            SyntaxClass::Math => {
                if state.unit == ScanUnit::Sexps {
                    if state.idx > text.stop && text.chars.char_at(state.idx - 1) == ch {
                        state.idx -= 1;
                    }
                    state.cross_math_delimiter()?;
                }
            }
            SyntaxClass::Close => state.enter_list(),
            SyntaxClass::Open => state.leave_list()?,
            SyntaxClass::EndComment => {
                // An ender without a comment is an ordinary character.
                if text.policy.ignore_comments
                    && let Some(start) = text.comment_start(state.idx, flavor)
                {
                    state.idx = start;
                }
            }
            SyntaxClass::StringDelim | SyntaxClass::StringFence | SyntaxClass::CommentFence => {
                loop {
                    if state.idx <= text.stop {
                        return Err(state.unbalanced());
                    }
                    state.idx -= 1;
                    if text.quoted(state.idx) {
                        continue;
                    }
                    let (c, entry) = text.entry_at(state.idx);
                    if sexp_syntax_class(c, entry.class, text.policy) == class
                        && (class != SyntaxClass::StringDelim || c == ch)
                    {
                        break;
                    }
                }
                if class != SyntaxClass::CommentFence && state.counts_atoms() {
                    state.finish_one();
                }
            }
            // A comment is entered through its end, so a starter met here is
            // text inside a comment.
            SyntaxClass::Whitespace
            | SyntaxClass::Punctuation
            | SyntaxClass::Quote
            | SyntaxClass::Comment
            | SyntaxClass::InheritStd => {}
        }
        Ok(())
    }
}

/// The text a backward scan reads, with the rules it reads it by.
struct BackwardText<'a> {
    buf: &'a Buffer,
    chars: BufferChars<'a>,
    table: &'a SyntaxTable,
    prop_cache: &'a SyntaxPropRange<'a>,
    policy: SexpScanPolicy,
    stop: usize,
}

impl BackwardText<'_> {
    fn entry_at(&mut self, idx: usize) -> (EmacsChar, SyntaxEntry) {
        let ch = self.chars.char_at(idx);
        let entry =
            effective_syntax_entry_for_abs_char(self.buf, self.table, ch, idx, self.prop_cache);
        (ch, entry)
    }

    /// GNU `char_quoted`: an odd number of escapes stands before `idx`.
    fn quoted(&mut self, idx: usize) -> bool {
        let mut pos = idx;
        let mut quoted = false;
        while pos > self.stop {
            pos -= 1;
            let (_, entry) = self.entry_at(pos);
            if !matches!(entry.class, SyntaxClass::Escape | SyntaxClass::CharQuote) {
                break;
            }
            quoted = !quoted;
        }
        quoted
    }

    /// The start of the character before `idx`, with its escape, if it belongs
    /// to the same word.
    fn atom_goes_on_before(&mut self, idx: usize) -> Option<usize> {
        if idx <= self.stop {
            return None;
        }
        let before = idx - 1;
        let (c, entry) = self.entry_at(before);
        match sexp_syntax_class(c, entry.class, self.policy) {
            // A comment-ender cannot be quoted.
            SyntaxClass::EndComment => None,
            _ if self.quoted(before) => Some(before - 1),
            SyntaxClass::Word | SyntaxClass::Symbol | SyntaxClass::Quote => Some(before),
            _ => None,
        }
    }

    /// GNU `back_comment`: where the comment starts whose ender is at `idx`.
    fn comment_start(&self, idx: usize, flavor: CommentFlavor) -> Option<usize> {
        let mut cursor = ForwardCommentCursor {
            buffer: self.buf,
            point: buffer_char_to_emacs_byte_pos(self.buf, CharPos0::new(idx)),
        };
        match scan_backward_comment_body(
            &mut cursor,
            flavor,
            &SyntaxPropByteRun::new(self.prop_cache.props()),
            self.policy.comment_end_escape,
            CommentUseSyntaxPpss::NativeReparse,
        ) {
            BackwardCommentBodyOutcome::Matched => {
                Some(buffer_byte_to_char_pos(self.buf, cursor.point))
            }
            BackwardCommentBodyOutcome::NotMatched => None,
            BackwardCommentBodyOutcome::NeedSyntaxPpss { .. } => {
                unreachable!("NativeReparse never asks for syntax-ppss")
            }
        }
    }
}

// ===========================================================================
// Driver
// ===========================================================================

enum ListScan {
    Forward(ForwardListScan),
    Backward(BackwardListScan),
}

/// GNU `scan_lists`: the character position `count` objects away from `from`,
/// `None` when the text ends between two objects.
///
/// Runs `syntax-propertize` only when the scan crosses the propertized
/// frontier, and polls for a quit.
pub(super) fn scan_lists<H: TextHost>(
    ctx: &mut H,
    unit: ScanUnit,
    from: LispCharPos1,
    count: i64,
) -> Result<Option<usize>, Flow> {
    let honor = parse_sexp_lookup_properties_enabled(ctx);
    let from = {
        let accessible = scanned_buffer(ctx)?.accessible_char_region();
        from.to_char_pos()
            .get()
            .clamp(accessible.start().get(), accessible.end().get())
    };
    ctx.maybe_quit()?;
    if honor {
        syntax_propertize_for_scan_start(
            ctx,
            CharPos0::new(from),
            SyntaxScanDirection::of_count(count),
        )?;
    }

    let mut scan = if count > 0 {
        ListScan::Forward(ForwardListScan::new(unit, from, count.unsigned_abs()))
    } else {
        ListScan::Backward(BackwardListScan::new(unit, from, count.unsigned_abs()))
    };
    let mut propertize_stalled = false;

    loop {
        let honor_now = parse_sexp_lookup_properties_enabled(ctx);
        let policy = SexpScanPolicy::for_context(ctx);
        let symbol_mode = ctx.symbol_mode();
        let pause = {
            let buf = scanned_buffer(ctx)?;
            let table = SyntaxTable::for_buffer(buf);
            let prop_cache = SyntaxPropRange::new(SyntaxProperties::for_scan_with_symbols(
                honor_now,
                ctx.variables(),
                ctx.buffers(),
                symbol_mode,
            ));
            match &mut scan {
                ListScan::Forward(scan) => {
                    let end_char = buf.accessible_char_region().end().get();
                    let propertized_end = if honor_now && !propertize_stalled {
                        let frontier = syntax_propertize_covered_end(ctx, end_char);
                        (frontier < end_char).then_some(frontier)
                    } else {
                        None
                    };
                    scan.step(buf, &table, &prop_cache, policy, propertized_end)
                }
                ListScan::Backward(scan) => scan.step(buf, &table, &prop_cache, policy),
            }
        };

        match pause {
            SyntaxScanPause::Finished(outcome) => {
                let found =
                    outcome.map_err(|err| signal(LispCondition::ScanError, err.signal_data()))?;
                // GNU calls `UPDATE_SYNTAX_TABLE_FORWARD (from)` right after it
                // steps over a character, so also behind the last one.
                if let (ListScan::Forward(_), Some(end)) = (&scan, found)
                    && honor_now
                    && !propertize_stalled
                {
                    let end_char = scanned_buffer(ctx)?.accessible_char_region().end().get();
                    if end < end_char && syntax_propertize_covered_end(ctx, end_char) <= end {
                        syntax_propertize_for_char(ctx, CharPos0::new(end))?;
                    }
                }
                return Ok(found);
            }
            SyntaxScanPause::PollQuit => ctx.maybe_quit()?,
            SyntaxScanPause::Propertize(at) => {
                syntax_propertize_for_char(ctx, at)?;
                let end_char = scanned_buffer(ctx)?.accessible_char_region().end().get();
                propertize_stalled = syntax_propertize_covered_end(ctx, end_char) <= at.get();
            }
        }
    }
}

fn scanned_buffer<H: TextHost>(ctx: &H) -> Result<&Buffer, Flow> {
    ctx.buffers()
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))
}

/// The whole scan over a buffer whose text properties need no Lisp.
#[cfg(test)]
pub(super) fn scan_lists_in_buffer(
    buf: &Buffer,
    table: &SyntaxTable,
    unit: ScanUnit,
    from: usize,
    count: i64,
    policy: SexpScanPolicy,
) -> ListScanOutcome {
    let prop_cache = SyntaxPropRange::new(SyntaxProperties::Ignore);
    let objects = count.unsigned_abs();
    let mut forward = ForwardListScan::new(unit, from, objects);
    let mut backward = BackwardListScan::new(unit, from, objects);
    loop {
        let pause = if count > 0 {
            forward.step(buf, table, &prop_cache, policy, None)
        } else {
            backward.step(buf, table, &prop_cache, policy)
        };
        match pause {
            SyntaxScanPause::Finished(outcome) => return outcome,
            SyntaxScanPause::PollQuit => {}
            SyntaxScanPause::Propertize(_) => unreachable!("nothing to propertize"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neovm_edit::buffer::BufferId;

    fn make_c_comment_buffer(text: &str) -> (Buffer, SyntaxTable) {
        crate::test_utils::init_test_tracing();
        let mut buf = Buffer::new(
            BufferId(99),
            Value::string("c-comments"),
            neovm_edit::buffer::shared::SavedPointBeforeCommand::new_editor_global(),
        );
        buf.insert(text);
        buf.widen();
        buf.goto_emacs_byte_pos(EmacsBytePos::new(0));
        let mut table = SyntaxTable::new_standard();
        // Set up C-style `/* ... */` comments: `/` is `. 14`, `*` is `. 23`.
        table.modify_syntax_entry(
            '/',
            SyntaxEntry {
                class: SyntaxClass::Punctuation,
                matching: MatchingChar::new(None),
                flags: SyntaxFlags::COMMENT_START_FIRST | SyntaxFlags::COMMENT_END_SECOND,
            },
        );
        table.modify_syntax_entry(
            '*',
            SyntaxEntry {
                class: SyntaxClass::Punctuation,
                matching: MatchingChar::new(None),
                flags: SyntaxFlags::COMMENT_START_SECOND | SyntaxFlags::COMMENT_END_FIRST,
            },
        );
        (buf, table)
    }

    #[test]
    fn adjacent_short_comments_trigger_quit_poll_in_lists_and_sexps() {
        // 35,000 adjacent 4-char `/**/` comments inside `(...)` accumulate >
        // 65,536 outer+comment steps even though every comment has zero body
        // characters.
        let mut text = String::with_capacity(35_000 * 4 + 2);
        text.push('(');
        for _ in 0..35_000 {
            text.push_str("/**/");
        }
        text.push(')');
        let (buf, table) = make_c_comment_buffer(&text);
        let prop_cache = SyntaxPropRange::new(SyntaxProperties::Ignore);
        let policy = SexpScanPolicy {
            ignore_comments: true,
            multibyte_syntax_as_symbol: false,
            comment_end_escape: CommentEndEscapePolicy::EnderAlwaysTerminates,
        };

        // 1. A scan of lists must pause with `PollQuit` while skipping
        //    adjacent comments and finish at the closing `)`.
        let mut lists = ForwardListScan::new(ScanUnit::Lists { depth: 0 }, 0, 1);
        let mut list_quit_polls = 0usize;
        let list_result = loop {
            match lists.step(&buf, &table, &prop_cache, policy, None) {
                SyntaxScanPause::PollQuit => list_quit_polls += 1,
                SyntaxScanPause::Finished(outcome) => break outcome,
                SyntaxScanPause::Propertize(_) => unreachable!(),
            }
        };
        assert_eq!(list_result.expect("balanced list"), Some(text.len()));
        assert!(
            list_quit_polls >= 1,
            "expected PollQuit across 20,000 adjacent comments in scan-lists, got {list_quit_polls}"
        );

        // 2. A scan of expressions must also pause with `PollQuit` and finish at the closing `)`.
        let mut sexps = ForwardListScan::new(ScanUnit::Sexps, 0, 1);
        let mut sexp_quit_polls = 0usize;
        let sexp_result = loop {
            match sexps.step(&buf, &table, &prop_cache, policy, None) {
                SyntaxScanPause::PollQuit => sexp_quit_polls += 1,
                SyntaxScanPause::Finished(outcome) => break outcome,
                SyntaxScanPause::Propertize(_) => unreachable!(),
            }
        };
        assert_eq!(sexp_result.expect("balanced sexp"), Some(text.len()));
        assert!(
            sexp_quit_polls >= 1,
            "expected PollQuit across 20,000 adjacent comments in scan-sexps, got {sexp_quit_polls}"
        );
    }
}
