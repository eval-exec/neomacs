//! Sans-IO incremental forward `scan-lists` and `scan-sexps` scanners
//! (GNU `scan_lists`, `src/syntax.c:2675-2820`).
//!
//! Replaces the restart-from-`from_char` propertization loops with resumable
//! state machines that pause on [`SyntaxScanPause::Propertize`] when reading
//! past the propertized frontier and on [`SyntaxScanPause::PollQuit`] every
//! 65,536 steps (GNU `rarely_quit (++quit_count)`).

use super::comment_scan::{CommentScanPause, ForwardCommentScanner};
use super::*;

/// Why an incremental forward syntax scanner stopped.
pub(super) enum SyntaxScanPause<T> {
    Finished(T),
    Propertize(CharPos0),
    PollQuit,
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
// Forward `scan-lists`
// ===========================================================================

enum ScanListsForwardPhase {
    Top,
    InString {
        delimiter: EmacsChar,
        delimiter_class: SyntaxClass,
        escaped: bool,
    },
    InComment {
        scanner: ForwardCommentScanner,
    },
    AfterEscape,
}

pub(super) struct ScanListsForwardScanner {
    idx: usize,
    remaining: i64,
    depth: i64,
    min_depth: i64,
    last_good: usize,
    phase: ScanListsForwardPhase,
    quit_steps: u32,
}

impl ScanListsForwardScanner {
    pub(super) const fn new(from: usize, count: i64, initial_depth: i64) -> Self {
        let min_depth = if initial_depth > 0 { 0 } else { initial_depth };
        Self {
            idx: from,
            remaining: count,
            depth: initial_depth,
            min_depth,
            last_good: from,
            phase: ScanListsForwardPhase::Top,
            quit_steps: 0,
        }
    }

    pub(super) fn clamp_to(&mut self, stop: usize, stop_byte: EmacsBytePos) {
        if self.idx > stop {
            self.idx = stop;
        }
        if let ScanListsForwardPhase::InComment { scanner } = &mut self.phase {
            scanner.clamp_pos(stop_byte);
        }
    }

    pub(super) fn run_to_end(
        &mut self,
        buf: &Buffer,
        table: &SyntaxTable,
        prop_cache: &SyntaxPropRange<'_>,
        policy: SexpScanPolicy,
    ) -> Result<Option<usize>, ScanListError> {
        loop {
            match self.step(buf, table, prop_cache, policy, None) {
                SyntaxScanPause::Finished(outcome) => return outcome,
                SyntaxScanPause::PollQuit => {}
                SyntaxScanPause::Propertize(_) => {
                    unreachable!("propertized_end is None")
                }
            }
        }
    }

    pub(super) fn step(
        &mut self,
        buf: &Buffer,
        table: &SyntaxTable,
        prop_cache: &SyntaxPropRange<'_>,
        policy: SexpScanPolicy,
        propertized_end: Option<usize>,
    ) -> SyntaxScanPause<Result<Option<usize>, ScanListError>> {
        let mut chars = BufferChars::new(buf, CharPos0::ZERO);
        let stop = buf.accessible_char_region().end().get();
        let comment_prop_byte = propertized_end_byte(buf, propertized_end);

        while self.remaining > 0 {
            match &mut self.phase {
                ScanListsForwardPhase::Top => {
                    if self.idx >= stop {
                        if self.depth != 0 {
                            return SyntaxScanPause::Finished(Err(ScanListError::unbalanced(
                                self.last_good,
                                self.idx,
                            )));
                        }
                        return SyntaxScanPause::Finished(Ok(None));
                    }
                    if propertized_end.is_some_and(|limit| self.idx >= limit) {
                        return SyntaxScanPause::Propertize(CharPos0::new(self.idx));
                    }

                    let ch = chars.char_at(self.idx);
                    let entry =
                        effective_syntax_entry_for_abs_char(buf, table, ch, self.idx, prop_cache);
                    let class = entry.class;
                    if self.depth == self.min_depth {
                        self.last_good = self.idx;
                    }

                    if policy.ignore_comments {
                        match try_enter_comment_forward(
                            buf,
                            &mut chars,
                            self.idx,
                            stop,
                            table,
                            prop_cache,
                            class,
                            entry.flags,
                            propertized_end,
                        ) {
                            Ok(Some(scanner)) => {
                                self.phase = ScanListsForwardPhase::InComment { scanner };
                                if tick_quit(&mut self.quit_steps) {
                                    return SyntaxScanPause::PollQuit;
                                }
                                continue;
                            }
                            Ok(None) => {}
                            Err(need_prop) => return SyntaxScanPause::Propertize(need_prop),
                        }
                    }

                    self.idx += 1;

                    match class {
                        SyntaxClass::Open => {
                            self.depth += 1;
                            if self.depth == 0 {
                                self.remaining -= 1;
                            }
                        }
                        SyntaxClass::Close => {
                            self.depth -= 1;
                            if self.depth == 0 {
                                self.remaining -= 1;
                            } else if self.depth < self.min_depth {
                                return SyntaxScanPause::Finished(Err(
                                    ScanListError::containing_ends_prematurely(
                                        self.last_good,
                                        self.idx,
                                    ),
                                ));
                            }
                        }
                        SyntaxClass::StringDelim | SyntaxClass::StringFence => {
                            self.phase = ScanListsForwardPhase::InString {
                                delimiter: ch,
                                delimiter_class: class,
                                escaped: false,
                            };
                        }
                        SyntaxClass::Escape | SyntaxClass::CharQuote => {
                            self.phase = ScanListsForwardPhase::AfterEscape;
                        }
                        _ => {}
                    }

                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }

                ScanListsForwardPhase::AfterEscape => {
                    if self.idx >= stop {
                        return SyntaxScanPause::Finished(Err(ScanListError::unbalanced(
                            self.last_good,
                            stop,
                        )));
                    }
                    self.idx += 1;
                    self.phase = ScanListsForwardPhase::Top;
                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }

                ScanListsForwardPhase::InString {
                    delimiter,
                    delimiter_class,
                    escaped,
                } => {
                    if self.idx >= stop {
                        return SyntaxScanPause::Finished(Err(ScanListError::unbalanced(
                            self.last_good,
                            stop,
                        )));
                    }
                    if *escaped {
                        *escaped = false;
                        self.idx += 1;
                        if tick_quit(&mut self.quit_steps) {
                            return SyntaxScanPause::PollQuit;
                        }
                        continue;
                    }
                    if propertized_end.is_some_and(|limit| self.idx >= limit) {
                        return SyntaxScanPause::Propertize(CharPos0::new(self.idx));
                    }
                    let c = chars.char_at(self.idx);
                    let class =
                        effective_syntax_entry_for_abs_char(buf, table, c, self.idx, prop_cache)
                            .class;
                    self.idx += 1;
                    if class == *delimiter_class
                        && (*delimiter_class == SyntaxClass::StringFence || c == *delimiter)
                    {
                        self.phase = ScanListsForwardPhase::Top;
                    } else if matches!(class, SyntaxClass::Escape | SyntaxClass::CharQuote) {
                        *escaped = true;
                    }
                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }

                ScanListsForwardPhase::InComment { scanner } => {
                    let byte_prop_cache = SyntaxPropByteRun::new(prop_cache.props());
                    match scanner.step(
                        buf,
                        table,
                        &byte_prop_cache,
                        policy.comment_end_escape,
                        comment_prop_byte,
                        &mut self.quit_steps,
                    ) {
                        CommentScanPause::Finished(complete) => {
                            self.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                            self.phase = ScanListsForwardPhase::Top;
                            if !complete && self.depth == 0 {
                                self.remaining -= 1;
                            }
                        }
                        CommentScanPause::Propertize(at) => {
                            self.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                            return SyntaxScanPause::Propertize(at);
                        }
                        CommentScanPause::PollQuit => {
                            self.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                            return SyntaxScanPause::PollQuit;
                        }
                    }
                }
            }
        }

        SyntaxScanPause::Finished(Ok(Some(self.idx)))
    }
}

/// Drive forward `scan-lists` incrementally, running `syntax-propertize` only
/// when crossing the propertized frontier and polling `maybe_quit()`.
pub(super) fn drive_scan_lists_forward<H: TextHost>(
    ctx: &mut H,
    from_char: usize,
    count: i64,
    depth: i64,
    honor: bool,
) -> Result<Result<Option<usize>, ScanListError>, Flow> {
    ctx.maybe_quit()?;
    if honor {
        syntax_propertize_for_scan_start(
            ctx,
            CharPos0::new(from_char),
            SyntaxScanDirection::Forward,
        )?;
    }

    let mut scanner = ScanListsForwardScanner::new(from_char, count, depth);
    let mut propertize_stalled = false;

    loop {
        let honor_now = parse_sexp_lookup_properties_enabled(ctx);
        let policy = SexpScanPolicy::for_context(ctx);
        let symbol_mode = ctx.symbol_mode();
        let pause = {
            let buf = ctx
                .buffers()
                .current_buffer()
                .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
            let end_char = buf.accessible_char_region().end().get();
            let end_byte = buf.accessible_emacs_byte_region().end();
            scanner.clamp_to(end_char, end_byte);
            let propertized_end = if honor_now && !propertize_stalled {
                let frontier = syntax_propertize_covered_end(ctx, end_char);
                (frontier < end_char).then_some(frontier)
            } else {
                None
            };
            let table = SyntaxTable::for_buffer(buf);
            let props = SyntaxProperties::for_scan_with_symbols(
                honor_now,
                ctx.variables(),
                ctx.buffers(),
                symbol_mode,
            );
            let prop_cache = SyntaxPropRange::new(props);
            scanner.step(buf, &table, &prop_cache, policy, propertized_end)
        };

        match pause {
            SyntaxScanPause::Finished(outcome) => {
                // GNU `scan_lists` (`src/syntax.c:2703-2704`) calls
                // `UPDATE_SYNTAX_TABLE_FORWARD (from)` right after stepping
                // over the closing delimiter before breaking out.
                if honor_now
                    && !propertize_stalled
                    && let Ok(Some(final_char)) = &outcome
                {
                    let end_char = ctx
                        .buffers()
                        .current_buffer()
                        .map(|buf| buf.accessible_char_region().end().get())
                        .unwrap_or(0);
                    if *final_char < end_char
                        && syntax_propertize_covered_end(ctx, end_char) <= *final_char
                    {
                        syntax_propertize_for_char(ctx, CharPos0::new(*final_char))?;
                    }
                }
                return Ok(outcome);
            }
            SyntaxScanPause::PollQuit => ctx.maybe_quit()?,
            SyntaxScanPause::Propertize(at) => {
                syntax_propertize_for_char(ctx, at)?;
                let end_char = ctx
                    .buffers()
                    .current_buffer()
                    .map(|buf| buf.accessible_char_region().end().get())
                    .unwrap_or(0);
                let after = syntax_propertize_covered_end(ctx, end_char);
                if after <= at.get() {
                    propertize_stalled = true;
                }
            }
        }
    }
}

// ===========================================================================
// Forward `scan-sexps`
// ===========================================================================

enum ScanSexpsForwardPhase {
    /// Skipping whitespace, punctuation, quote, prefix, and comments before a sexp.
    SkipIgnored { skipped_unterminated_comment: bool },
    /// Skipping a comment encountered during `SkipIgnored`.
    SkipIgnoredComment { scanner: ForwardCommentScanner },
    /// Inside a parenthesized list sexp (`depth > 0`).
    InList { depth: i32 },
    /// Inside a comment nested inside `InList`.
    InListComment {
        depth: i32,
        scanner: ForwardCommentScanner,
    },
    /// Inside a string literal nested inside `InList`.
    InListString {
        depth: i32,
        delimiter: EmacsChar,
        delimiter_class: SyntaxClass,
        escaped: bool,
    },
    /// Consuming the escaped character inside `InList`.
    InListAfterEscape { depth: i32 },
    /// Inside a top-level string sexp.
    InString {
        delimiter: EmacsChar,
        delimiter_class: SyntaxClass,
        escaped: bool,
    },
    /// Inside a word/symbol sexp (`escaped == true` means next char is quoted).
    InAtom { escaped: bool },
    /// Inside a math-delimiter sexp.
    InMath { delimiter: EmacsChar },
}

pub(super) struct ScanSexpsForwardScanner {
    idx: usize,
    remaining: i64,
    sexp_start: usize,
    phase: ScanSexpsForwardPhase,
    quit_steps: u32,
}

impl ScanSexpsForwardScanner {
    pub(super) const fn new(from: usize, count: i64) -> Self {
        Self {
            idx: from,
            remaining: count,
            sexp_start: from,
            phase: ScanSexpsForwardPhase::SkipIgnored {
                skipped_unterminated_comment: false,
            },
            quit_steps: 0,
        }
    }

    pub(super) fn clamp_to(&mut self, stop: usize, stop_byte: EmacsBytePos) {
        if self.idx > stop {
            self.idx = stop;
        }
        match &mut self.phase {
            ScanSexpsForwardPhase::SkipIgnoredComment { scanner }
            | ScanSexpsForwardPhase::InListComment { scanner, .. } => {
                scanner.clamp_pos(stop_byte);
            }
            _ => {}
        }
    }

    pub(super) fn run_to_end(
        &mut self,
        buf: &Buffer,
        table: &SyntaxTable,
        prop_cache: &SyntaxPropRange<'_>,
        policy: SexpScanPolicy,
    ) -> Result<Option<usize>, ScanListError> {
        loop {
            match self.step(buf, table, prop_cache, policy, None) {
                SyntaxScanPause::Finished(outcome) => return outcome,
                SyntaxScanPause::PollQuit => {}
                SyntaxScanPause::Propertize(_) => {
                    unreachable!("propertized_end is None")
                }
            }
        }
    }

    fn finish_one_sexp(&mut self) {
        self.remaining -= 1;
        self.sexp_start = self.idx;
        self.phase = ScanSexpsForwardPhase::SkipIgnored {
            skipped_unterminated_comment: false,
        };
    }

    pub(super) fn step(
        &mut self,
        buf: &Buffer,
        table: &SyntaxTable,
        prop_cache: &SyntaxPropRange<'_>,
        policy: SexpScanPolicy,
        propertized_end: Option<usize>,
    ) -> SyntaxScanPause<Result<Option<usize>, ScanListError>> {
        let mut chars = BufferChars::new(buf, CharPos0::ZERO);
        let stop = buf.accessible_char_region().end().get();
        let comment_prop_byte = propertized_end_byte(buf, propertized_end);

        while self.remaining > 0 {
            match &mut self.phase {
                ScanSexpsForwardPhase::SkipIgnored {
                    skipped_unterminated_comment,
                } => {
                    if self.idx >= stop {
                        if *skipped_unterminated_comment {
                            self.finish_one_sexp();
                            continue;
                        }
                        return SyntaxScanPause::Finished(Ok(None));
                    }
                    if propertized_end.is_some_and(|limit| self.idx >= limit) {
                        return SyntaxScanPause::Propertize(CharPos0::new(self.idx));
                    }

                    let c = chars.char_at(self.idx);
                    let entry =
                        effective_syntax_entry_for_abs_char(buf, table, c, self.idx, prop_cache);
                    let class = sexp_syntax_class(c, entry.class, policy);

                    if policy.ignore_comments {
                        match try_enter_comment_forward(
                            buf,
                            &mut chars,
                            self.idx,
                            stop,
                            table,
                            prop_cache,
                            class,
                            entry.flags,
                            propertized_end,
                        ) {
                            Ok(Some(scanner)) => {
                                self.phase = ScanSexpsForwardPhase::SkipIgnoredComment { scanner };
                                if tick_quit(&mut self.quit_steps) {
                                    return SyntaxScanPause::PollQuit;
                                }
                                continue;
                            }
                            Ok(None) => {}
                            Err(need_prop) => return SyntaxScanPause::Propertize(need_prop),
                        }
                    }

                    // GNU `scan_lists` (`src/syntax.c:2723-2724`) checks the
                    // raw `p` prefix flag independently of `syntax_multibyte`.
                    if entry.flags.contains(SyntaxFlags::PREFIX)
                        || is_sexp_ignored_syntax(
                            class,
                            policy.ignore_comments,
                            ScanDirection::Forward,
                        )
                    {
                        self.idx += 1;
                        if tick_quit(&mut self.quit_steps) {
                            return SyntaxScanPause::PollQuit;
                        }
                        continue;
                    }

                    // Reached the start of a real sexp token.
                    self.sexp_start = self.idx;
                    match class {
                        SyntaxClass::Open => {
                            self.idx += 1;
                            self.phase = ScanSexpsForwardPhase::InList { depth: 1 };
                        }
                        SyntaxClass::Close => {
                            return SyntaxScanPause::Finished(Err(
                                ScanListError::containing_ends_prematurely(
                                    self.sexp_start,
                                    self.idx + 1,
                                ),
                            ));
                        }
                        SyntaxClass::StringDelim | SyntaxClass::StringFence => {
                            self.idx += 1;
                            self.phase = ScanSexpsForwardPhase::InString {
                                delimiter: c,
                                delimiter_class: class,
                                escaped: false,
                            };
                        }
                        SyntaxClass::Escape | SyntaxClass::CharQuote => {
                            self.idx += 1;
                            self.phase = ScanSexpsForwardPhase::InAtom { escaped: true };
                        }
                        SyntaxClass::Word | SyntaxClass::Symbol => {
                            self.idx += 1;
                            self.phase = ScanSexpsForwardPhase::InAtom { escaped: false };
                        }
                        SyntaxClass::Math => {
                            self.idx += 1;
                            self.phase = ScanSexpsForwardPhase::InMath { delimiter: c };
                        }
                        _ => {
                            self.idx += 1;
                            self.finish_one_sexp();
                        }
                    }

                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }

                ScanSexpsForwardPhase::SkipIgnoredComment { scanner } => {
                    let byte_prop_cache = SyntaxPropByteRun::new(prop_cache.props());
                    match scanner.step(
                        buf,
                        table,
                        &byte_prop_cache,
                        policy.comment_end_escape,
                        comment_prop_byte,
                        &mut self.quit_steps,
                    ) {
                        CommentScanPause::Finished(complete) => {
                            self.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                            self.phase = ScanSexpsForwardPhase::SkipIgnored {
                                skipped_unterminated_comment: !complete,
                            };
                        }
                        CommentScanPause::Propertize(at) => {
                            self.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                            return SyntaxScanPause::Propertize(at);
                        }
                        CommentScanPause::PollQuit => {
                            self.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                            return SyntaxScanPause::PollQuit;
                        }
                    }
                }

                ScanSexpsForwardPhase::InList { depth } => {
                    if *depth <= 0 {
                        self.finish_one_sexp();
                        continue;
                    }
                    if self.idx >= stop {
                        return SyntaxScanPause::Finished(Err(ScanListError::unbalanced(
                            self.sexp_start,
                            self.idx,
                        )));
                    }
                    if propertized_end.is_some_and(|limit| self.idx >= limit) {
                        return SyntaxScanPause::Propertize(CharPos0::new(self.idx));
                    }

                    let c = chars.char_at(self.idx);
                    let entry =
                        effective_syntax_entry_for_abs_char(buf, table, c, self.idx, prop_cache);
                    let s = sexp_syntax_class(c, entry.class, policy);

                    if policy.ignore_comments {
                        match try_enter_comment_forward(
                            buf,
                            &mut chars,
                            self.idx,
                            stop,
                            table,
                            prop_cache,
                            s,
                            entry.flags,
                            propertized_end,
                        ) {
                            Ok(Some(scanner)) => {
                                let cur_depth = *depth;
                                self.phase = ScanSexpsForwardPhase::InListComment {
                                    depth: cur_depth,
                                    scanner,
                                };
                                if tick_quit(&mut self.quit_steps) {
                                    return SyntaxScanPause::PollQuit;
                                }
                                continue;
                            }
                            Ok(None) => {}
                            Err(need_prop) => return SyntaxScanPause::Propertize(need_prop),
                        }
                    }

                    self.idx += 1;
                    match s {
                        SyntaxClass::Open => {
                            *depth += 1;
                        }
                        SyntaxClass::Close => {
                            *depth -= 1;
                            if *depth == 0 {
                                self.finish_one_sexp();
                            }
                        }
                        SyntaxClass::StringDelim | SyntaxClass::StringFence => {
                            let cur_depth = *depth;
                            self.phase = ScanSexpsForwardPhase::InListString {
                                depth: cur_depth,
                                delimiter: c,
                                delimiter_class: s,
                                escaped: false,
                            };
                        }
                        SyntaxClass::Escape | SyntaxClass::CharQuote => {
                            let cur_depth = *depth;
                            self.phase =
                                ScanSexpsForwardPhase::InListAfterEscape { depth: cur_depth };
                        }
                        _ => {}
                    }

                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }

                ScanSexpsForwardPhase::InListComment { depth, scanner } => {
                    let cur_depth = *depth;
                    let byte_prop_cache = SyntaxPropByteRun::new(prop_cache.props());
                    match scanner.step(
                        buf,
                        table,
                        &byte_prop_cache,
                        policy.comment_end_escape,
                        comment_prop_byte,
                        &mut self.quit_steps,
                    ) {
                        CommentScanPause::Finished(_) => {
                            self.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                            self.phase = ScanSexpsForwardPhase::InList { depth: cur_depth };
                        }
                        CommentScanPause::Propertize(at) => {
                            self.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                            return SyntaxScanPause::Propertize(at);
                        }
                        CommentScanPause::PollQuit => {
                            self.idx = buffer_byte_to_char_pos(buf, scanner.pos());
                            return SyntaxScanPause::PollQuit;
                        }
                    }
                }

                ScanSexpsForwardPhase::InListString {
                    depth,
                    delimiter,
                    delimiter_class,
                    escaped,
                } => {
                    if self.idx >= stop {
                        return SyntaxScanPause::Finished(Err(ScanListError::unbalanced(
                            self.sexp_start,
                            stop,
                        )));
                    }
                    if *escaped {
                        *escaped = false;
                        self.idx += 1;
                        if tick_quit(&mut self.quit_steps) {
                            return SyntaxScanPause::PollQuit;
                        }
                        continue;
                    }
                    if propertized_end.is_some_and(|limit| self.idx >= limit) {
                        return SyntaxScanPause::Propertize(CharPos0::new(self.idx));
                    }
                    let c = chars.char_at(self.idx);
                    let sc =
                        effective_syntax_entry_for_abs_char(buf, table, c, self.idx, prop_cache)
                            .class;
                    self.idx += 1;
                    if sc == *delimiter_class
                        && (*delimiter_class == SyntaxClass::StringFence || c == *delimiter)
                    {
                        let cur_depth = *depth;
                        self.phase = ScanSexpsForwardPhase::InList { depth: cur_depth };
                    } else if matches!(sc, SyntaxClass::Escape | SyntaxClass::CharQuote) {
                        *escaped = true;
                    }
                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }

                ScanSexpsForwardPhase::InListAfterEscape { depth } => {
                    if self.idx >= stop {
                        return SyntaxScanPause::Finished(Err(ScanListError::unbalanced(
                            self.sexp_start,
                            stop,
                        )));
                    }
                    let cur_depth = *depth;
                    self.idx += 1;
                    self.phase = ScanSexpsForwardPhase::InList { depth: cur_depth };
                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }

                ScanSexpsForwardPhase::InString {
                    delimiter,
                    delimiter_class,
                    escaped,
                } => {
                    if self.idx >= stop {
                        return SyntaxScanPause::Finished(Err(ScanListError::unbalanced(
                            self.sexp_start,
                            stop,
                        )));
                    }
                    if *escaped {
                        *escaped = false;
                        self.idx += 1;
                        if tick_quit(&mut self.quit_steps) {
                            return SyntaxScanPause::PollQuit;
                        }
                        continue;
                    }
                    if propertized_end.is_some_and(|limit| self.idx >= limit) {
                        return SyntaxScanPause::Propertize(CharPos0::new(self.idx));
                    }
                    let c = chars.char_at(self.idx);
                    let s =
                        effective_syntax_entry_for_abs_char(buf, table, c, self.idx, prop_cache)
                            .class;
                    self.idx += 1;
                    if s == *delimiter_class
                        && (*delimiter_class == SyntaxClass::StringFence || c == *delimiter)
                    {
                        self.finish_one_sexp();
                    } else if matches!(s, SyntaxClass::Escape | SyntaxClass::CharQuote) {
                        *escaped = true;
                    }
                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }

                ScanSexpsForwardPhase::InAtom { escaped } => {
                    if *escaped {
                        if self.idx >= stop {
                            return SyntaxScanPause::Finished(Err(ScanListError::unbalanced(
                                self.sexp_start,
                                stop,
                            )));
                        }
                        *escaped = false;
                        self.idx += 1;
                        if tick_quit(&mut self.quit_steps) {
                            return SyntaxScanPause::PollQuit;
                        }
                        continue;
                    }
                    if self.idx >= stop {
                        self.finish_one_sexp();
                        continue;
                    }
                    if propertized_end.is_some_and(|limit| self.idx >= limit) {
                        return SyntaxScanPause::Propertize(CharPos0::new(self.idx));
                    }
                    let c = chars.char_at(self.idx);
                    let raw =
                        effective_syntax_entry_for_abs_char(buf, table, c, self.idx, prop_cache)
                            .class;
                    let s = sexp_syntax_class(c, raw, policy);
                    match s {
                        SyntaxClass::Escape | SyntaxClass::CharQuote => {
                            self.idx += 1;
                            *escaped = true;
                        }
                        SyntaxClass::Word | SyntaxClass::Symbol | SyntaxClass::Quote => {
                            self.idx += 1;
                        }
                        _ => {
                            self.finish_one_sexp();
                        }
                    }
                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }

                ScanSexpsForwardPhase::InMath { delimiter } => {
                    if self.idx >= stop {
                        return SyntaxScanPause::Finished(Err(ScanListError::unbalanced(
                            self.sexp_start,
                            stop,
                        )));
                    }
                    if propertized_end.is_some_and(|limit| self.idx >= limit) {
                        return SyntaxScanPause::Propertize(CharPos0::new(self.idx));
                    }
                    let c = chars.char_at(self.idx);
                    self.idx += 1;
                    if c == *delimiter {
                        self.finish_one_sexp();
                    }
                    if tick_quit(&mut self.quit_steps) {
                        return SyntaxScanPause::PollQuit;
                    }
                }
            }
        }

        SyntaxScanPause::Finished(Ok(Some(self.idx)))
    }
}

/// Drive forward `scan-sexps` incrementally, running `syntax-propertize` only
/// when crossing the propertized frontier and polling `maybe_quit()`.
pub(super) fn drive_scan_sexps_forward<H: TextHost>(
    eval: &mut H,
    from_byte: usize,
    count: i64,
    honor: bool,
) -> Result<Option<usize>, Flow> {
    eval.maybe_quit()?;
    if count == 0 {
        return Ok(Some(from_byte));
    }

    let from_char = {
        let buf = eval
            .buffers()
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let accessible = buf.accessible_char_region();
        buffer_byte_to_char_pos(buf, EmacsBytePos::new(from_byte))
            .clamp(accessible.start().get(), accessible.end().get())
    };

    if honor {
        syntax_propertize_for_scan_start(
            eval,
            CharPos0::new(from_char),
            SyntaxScanDirection::Forward,
        )?;
    }

    let mut scanner = ScanSexpsForwardScanner::new(from_char, count);
    let mut propertize_stalled = false;

    loop {
        let honor_now = parse_sexp_lookup_properties_enabled(eval);
        let policy = SexpScanPolicy::for_context(eval);
        let symbol_mode = eval.symbol_mode();
        let pause = {
            let buf = eval
                .buffers()
                .current_buffer()
                .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
            let end_char = buf.accessible_char_region().end().get();
            let end_byte = buf.accessible_emacs_byte_region().end();
            scanner.clamp_to(end_char, end_byte);
            let propertized_end = if honor_now && !propertize_stalled {
                let frontier = syntax_propertize_covered_end(eval, end_char);
                (frontier < end_char).then_some(frontier)
            } else {
                None
            };
            let table = SyntaxTable::for_buffer(buf);
            let props = SyntaxProperties::for_scan_with_symbols(
                honor_now,
                eval.variables(),
                eval.buffers(),
                symbol_mode,
            );
            let prop_cache = SyntaxPropRange::new(props);
            scanner.step(buf, &table, &prop_cache, policy, propertized_end)
        };

        match pause {
            SyntaxScanPause::Finished(outcome) => {
                let found_char =
                    outcome.map_err(|err| signal(LispCondition::ScanError, err.signal_data()))?;
                let Some(char_idx) = found_char else {
                    return Ok(None);
                };
                // GNU `scan_lists` (`src/syntax.c:2703-2704`) calls
                // `UPDATE_SYNTAX_TABLE_FORWARD (from)` right after stepping
                // over a closing delimiter (atoms already read `char_idx`, so
                // `covered_end > char_idx` and this is a no-op for them).
                if honor_now && !propertize_stalled {
                    let end_char = eval
                        .buffers()
                        .current_buffer()
                        .map(|buf| buf.accessible_char_region().end().get())
                        .unwrap_or(0);
                    if char_idx < end_char
                        && syntax_propertize_covered_end(eval, end_char) <= char_idx
                    {
                        syntax_propertize_for_char(eval, CharPos0::new(char_idx))?;
                    }
                }
                let buf = eval
                    .buffers()
                    .current_buffer()
                    .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
                return Ok(Some(
                    buffer_char_to_emacs_byte_pos(
                        buf,
                        CharPos0::ZERO.add_len(CharLen::new(char_idx)),
                    )
                    .get(),
                ));
            }
            SyntaxScanPause::PollQuit => eval.maybe_quit()?,
            SyntaxScanPause::Propertize(at) => {
                syntax_propertize_for_char(eval, at)?;
                let end_char = eval
                    .buffers()
                    .current_buffer()
                    .map(|buf| buf.accessible_char_region().end().get())
                    .unwrap_or(0);
                let after = syntax_propertize_covered_end(eval, end_char);
                if after <= at.get() {
                    propertize_stalled = true;
                }
            }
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

        // 1. `ScanListsForwardScanner` must pause with `PollQuit` while skipping
        //    adjacent comments and finish at the closing `)`.
        let mut lists = ScanListsForwardScanner::new(0, 1, 0);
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

        // 2. `ScanSexpsForwardScanner` must also pause with `PollQuit` inside
        //    `InListComment` and finish at the closing `)`.
        let mut sexps = ScanSexpsForwardScanner::new(0, 1);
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
