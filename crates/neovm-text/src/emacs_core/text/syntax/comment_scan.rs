//! Sans-IO incremental forward comment scanner (GNU `Fforward_comment` /
//! `forw_comment`, `src/syntax.c:2307-2540`).
//!
//! Mirrors [`super::word_scan::WordScanner`]: [`ForwardCommentScanner`] holds
//! the loop cursor and comment phase without borrowing the evaluator, pausing
//! with [`CommentScanPause::Propertize`] whenever reading the next character
//! (or a two-character comment delimiter peek) would cross the propertized
//! frontier, and with [`CommentScanPause::PollQuit`] every 65,536 steps (GNU
//! `rarely_quit (++quit_count)`). The driver runs Lisp and resumes in place
//! rather than restarting from `point`.

use super::*;

/// Why [`ForwardCommentScanner::step`] stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommentScanPause {
    /// Scan completed: `true` if all `count` comments were skipped, `false` if
    /// it hit a non-comment/non-whitespace token or the accessible limit.
    Finished(bool),
    /// The next character (or two-character lookahead) lies at or beyond the
    /// currently propertized frontier and requires `syntax-propertize`.
    Propertize(CharPos0),
    /// Periodic quit poll (GNU `rarely_quit (++quit_count)`).
    PollQuit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForwardCommentPhase {
    /// Skipping whitespace / newline comment enders and seeking a comment opener.
    Seeking,
    /// Inside a regular or nested comment body started with `flavor`.
    InBody { flavor: CommentFlavor, nesting: i32 },
    /// Inside a generic comment fence (`SyntaxClass::CommentFence`).
    InFence,
}

/// Resumable forward comment scanner.
#[derive(Clone, Debug)]
pub(super) struct ForwardCommentScanner {
    pos: EmacsBytePos,
    remaining: u64,
    phase: ForwardCommentPhase,
}

impl ForwardCommentScanner {
    /// Start a forward scan for `count` comments at `start`.
    pub(super) const fn new(start: EmacsBytePos, count: u64) -> Self {
        Self {
            pos: start,
            remaining: count,
            phase: ForwardCommentPhase::Seeking,
        }
    }

    /// Start directly inside a comment body (after its opener has been consumed),
    /// scanning to the end of that single comment.
    pub(super) const fn in_body(after_opener: EmacsBytePos, flavor: CommentFlavor) -> Self {
        Self {
            pos: after_opener,
            remaining: 1,
            phase: ForwardCommentPhase::InBody { flavor, nesting: 1 },
        }
    }

    /// Start directly inside a generic comment fence (after its opener has been
    /// consumed), scanning to the matching closing fence.
    pub(super) const fn in_fence(after_opener: EmacsBytePos) -> Self {
        Self {
            pos: after_opener,
            remaining: 1,
            phase: ForwardCommentPhase::InFence,
        }
    }

    pub(super) const fn pos(&self) -> EmacsBytePos {
        self.pos
    }

    pub(super) fn clamp_pos(&mut self, max: EmacsBytePos) {
        if self.pos > max {
            self.pos = max;
        }
    }

    /// Run to completion without propertize or quit pauses (used by internal
    /// callers that already operate on a fixed buffer snapshot).
    pub(super) fn run_to_end(
        &mut self,
        buf: &Buffer,
        table: &SyntaxTable,
        prop_cache: &SyntaxPropByteRun<'_>,
        escape_policy: CommentEndEscapePolicy,
    ) -> bool {
        let mut quit_steps = 0u32;
        loop {
            match self.step(buf, table, prop_cache, escape_policy, None, &mut quit_steps) {
                CommentScanPause::Finished(ok) => return ok,
                CommentScanPause::PollQuit => {}
                CommentScanPause::Propertize(_) => {
                    unreachable!("propertized_end_byte is None")
                }
            }
        }
    }

    #[inline]
    fn tick_quit(quit_steps: &mut u32) -> bool {
        *quit_steps = quit_steps.wrapping_add(1);
        (*quit_steps & 0xffff) == 0
    }

    /// Advance the scan until it finishes, crosses `propertized_end_byte`, or
    /// hits a periodic quit checkpoint.
    ///
    /// Callers embedding this scanner inside an outer syntax scan pass their
    /// shared `quit_steps` counter so adjacent short comments still accumulate
    /// toward the outer `rarely_quit` checkpoint.
    pub(super) fn step(
        &mut self,
        buf: &Buffer,
        table: &SyntaxTable,
        prop_cache: &SyntaxPropByteRun<'_>,
        escape_policy: CommentEndEscapePolicy,
        propertized_end_byte: Option<EmacsBytePos>,
        quit_steps: &mut u32,
    ) -> CommentScanPause {
        let max = buf.accessible_emacs_byte_region().end();

        while self.remaining > 0 {
            match self.phase {
                ForwardCommentPhase::Seeking => {
                    let pt = self.pos;
                    if pt >= max {
                        return CommentScanPause::Finished(false);
                    }
                    if propertized_end_byte.is_some_and(|limit| pt >= limit) {
                        return CommentScanPause::Propertize(
                            buf.emacs_byte_pos_to_char_pos_clamped(pt),
                        );
                    }
                    let Some(unit) = buffer_syntax_char_after(buf, pt) else {
                        return CommentScanPause::Finished(false);
                    };
                    let entry = effective_syntax_entry_for_char_at_byte(
                        buf, table, unit.ch, pt, prop_cache,
                    );
                    let class = entry.class;
                    let flags = entry.flags;

                    // GNU forms a two-character opener before dispatching on
                    // either character's base syntax.
                    if flags.contains(SyntaxFlags::COMMENT_START_FIRST) {
                        let next_pos = unit.end;
                        if next_pos < max {
                            if propertized_end_byte.is_some_and(|limit| next_pos >= limit) {
                                return CommentScanPause::Propertize(
                                    buf.emacs_byte_pos_to_char_pos_clamped(next_pos),
                                );
                            }
                            if let Some(unit2) = buffer_syntax_char_after(buf, next_pos) {
                                let entry2 = effective_syntax_entry_for_char_at_byte(
                                    buf, table, unit2.ch, next_pos, prop_cache,
                                );
                                let capabilities =
                                    CommentMarkerCapabilities::between(flags, entry2.flags);
                                if let Some(flavor) = capabilities.opener {
                                    self.pos = unit2.end;
                                    self.phase = ForwardCommentPhase::InBody { flavor, nesting: 1 };
                                    if Self::tick_quit(quit_steps) {
                                        return CommentScanPause::PollQuit;
                                    }
                                    continue;
                                }
                            }
                        }
                    }

                    if class == SyntaxClass::Whitespace
                        || (class == SyntaxClass::EndComment && unit.ch == '\n')
                    {
                        self.pos = unit.end;
                        if Self::tick_quit(quit_steps) {
                            return CommentScanPause::PollQuit;
                        }
                        continue;
                    }

                    if class == SyntaxClass::Comment {
                        let flavor = CommentFlavor::single(flags);
                        self.pos = unit.end;
                        self.phase = ForwardCommentPhase::InBody { flavor, nesting: 1 };
                        if Self::tick_quit(quit_steps) {
                            return CommentScanPause::PollQuit;
                        }
                        continue;
                    }

                    if class == SyntaxClass::CommentFence {
                        self.pos = unit.end;
                        self.phase = ForwardCommentPhase::InFence;
                        if Self::tick_quit(quit_steps) {
                            return CommentScanPause::PollQuit;
                        }
                        continue;
                    }

                    return CommentScanPause::Finished(false);
                }

                ForwardCommentPhase::InBody {
                    flavor,
                    mut nesting,
                } => {
                    let pt = self.pos;
                    if pt >= max {
                        return CommentScanPause::Finished(false);
                    }
                    if propertized_end_byte.is_some_and(|limit| pt >= limit) {
                        return CommentScanPause::Propertize(
                            buf.emacs_byte_pos_to_char_pos_clamped(pt),
                        );
                    }
                    let Some(unit) = buffer_syntax_char_after(buf, pt) else {
                        return CommentScanPause::Finished(false);
                    };
                    let entry = effective_syntax_entry_for_char_at_byte(
                        buf, table, unit.ch, pt, prop_cache,
                    );
                    let class = entry.class;
                    let flags = entry.flags;

                    // GNU checks a complete single-character ender first.
                    if class == SyntaxClass::EndComment && CommentFlavor::single(flags) == flavor {
                        self.pos = unit.end;
                        nesting -= 1;
                        if nesting <= 0 {
                            self.remaining -= 1;
                            self.phase = ForwardCommentPhase::Seeking;
                        } else {
                            self.phase = ForwardCommentPhase::InBody { flavor, nesting };
                        }
                        if Self::tick_quit(quit_steps) {
                            return CommentScanPause::PollQuit;
                        }
                        continue;
                    }

                    // A nested single-character opener is applied before the
                    // same character participates in a two-character marker.
                    if flavor.nesting.is_nested()
                        && class == SyntaxClass::Comment
                        && CommentFlavor::single(flags) == flavor
                    {
                        nesting += 1;
                    }

                    // Configurable escape skip after single-character delimiters,
                    // before two-character enders/openers.
                    if escape_policy == CommentEndEscapePolicy::EscapeQuotesEnder
                        && matches!(class, SyntaxClass::Escape | SyntaxClass::CharQuote)
                    {
                        let pt2 = unit.end;
                        if pt2 >= max {
                            self.pos = pt2;
                            self.phase = ForwardCommentPhase::InBody { flavor, nesting };
                            return CommentScanPause::Finished(false);
                        }
                        self.pos = match buffer_syntax_char_after(buf, pt2) {
                            Some(unit2) => unit2.end,
                            None => pt2,
                        };
                        self.phase = ForwardCommentPhase::InBody { flavor, nesting };
                        if Self::tick_quit(quit_steps) {
                            return CommentScanPause::PollQuit;
                        }
                        continue;
                    }

                    let mut pair: Option<(BufferSyntaxChar, CommentMarkerCapabilities)> = None;
                    if flags.contains(SyntaxFlags::COMMENT_END_FIRST)
                        || flags.contains(SyntaxFlags::COMMENT_START_FIRST)
                    {
                        let next_pos = unit.end;
                        if next_pos < max {
                            if propertized_end_byte.is_some_and(|limit| next_pos >= limit) {
                                // Pause BEFORE committing any single-char
                                // `nesting += 1` increment so re-evaluating
                                // `pt` after propertize is idempotent.
                                return CommentScanPause::Propertize(
                                    buf.emacs_byte_pos_to_char_pos_clamped(next_pos),
                                );
                            }
                            if let Some(unit2) = buffer_syntax_char_after(buf, next_pos) {
                                let entry2 = effective_syntax_entry_for_char_at_byte(
                                    buf, table, unit2.ch, next_pos, prop_cache,
                                );
                                pair = Some((
                                    unit2,
                                    CommentMarkerCapabilities::between(flags, entry2.flags),
                                ));
                            }
                        }
                    }

                    // Two-character enders precede two-character nested openers.
                    if flags.contains(SyntaxFlags::COMMENT_END_FIRST)
                        && let Some((unit2, capabilities)) = pair
                        && capabilities.ender == Some(flavor)
                    {
                        self.pos = unit2.end;
                        nesting -= 1;
                        if nesting <= 0 {
                            self.remaining -= 1;
                            self.phase = ForwardCommentPhase::Seeking;
                        } else {
                            self.phase = ForwardCommentPhase::InBody { flavor, nesting };
                        }
                        if Self::tick_quit(quit_steps) {
                            return CommentScanPause::PollQuit;
                        }
                        continue;
                    }

                    // Two-character nested comment start.
                    if flavor.nesting.is_nested()
                        && flags.contains(SyntaxFlags::COMMENT_START_FIRST)
                        && let Some((unit2, capabilities)) = pair
                        && capabilities.opener == Some(flavor)
                    {
                        self.pos = unit2.end;
                        nesting += 1;
                        self.phase = ForwardCommentPhase::InBody { flavor, nesting };
                        if Self::tick_quit(quit_steps) {
                            return CommentScanPause::PollQuit;
                        }
                        continue;
                    }

                    self.pos = unit.end;
                    self.phase = ForwardCommentPhase::InBody { flavor, nesting };
                    if Self::tick_quit(quit_steps) {
                        return CommentScanPause::PollQuit;
                    }
                }

                ForwardCommentPhase::InFence => {
                    let pt = self.pos;
                    if pt >= max {
                        return CommentScanPause::Finished(false);
                    }
                    if propertized_end_byte.is_some_and(|limit| pt >= limit) {
                        return CommentScanPause::Propertize(
                            buf.emacs_byte_pos_to_char_pos_clamped(pt),
                        );
                    }
                    let Some(unit) = buffer_syntax_char_after(buf, pt) else {
                        return CommentScanPause::Finished(false);
                    };
                    let entry = effective_syntax_entry_for_char_at_byte(
                        buf, table, unit.ch, pt, prop_cache,
                    );
                    let class = entry.class;

                    if escape_policy == CommentEndEscapePolicy::EscapeQuotesEnder
                        && matches!(class, SyntaxClass::Escape | SyntaxClass::CharQuote)
                    {
                        let pt2 = unit.end;
                        if pt2 >= max {
                            self.pos = pt2;
                            return CommentScanPause::Finished(false);
                        }
                        self.pos = match buffer_syntax_char_after(buf, pt2) {
                            Some(unit2) => unit2.end,
                            None => pt2,
                        };
                        if Self::tick_quit(quit_steps) {
                            return CommentScanPause::PollQuit;
                        }
                        continue;
                    }

                    self.pos = unit.end;
                    if class == SyntaxClass::CommentFence {
                        self.remaining -= 1;
                        self.phase = ForwardCommentPhase::Seeking;
                    }
                    if Self::tick_quit(quit_steps) {
                        return CommentScanPause::PollQuit;
                    }
                }
            }
        }

        CommentScanPause::Finished(true)
    }
}

/// Drive a forward `forward-comment` scan incrementally, calling
/// `syntax-propertize` only when crossing the propertized frontier and polling
/// `maybe_quit()` periodically, committing point only when finished.
#[doc(hidden)]
pub fn drive_forward_comment_forward<H: TextHost>(
    eval: &mut H,
    count: u64,
    honor: bool,
) -> Result<bool, Flow> {
    eval.maybe_quit()?;
    let (current_id, start_byte, point_char) = {
        let buf = eval
            .buffers()
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        (buf.id(), buf.point_emacs_byte_pos(), buf.point_char_pos())
    };

    if honor {
        syntax_propertize_for_scan_start(eval, point_char, SyntaxScanDirection::Forward)?;
    }

    let mut scanner = ForwardCommentScanner::new(start_byte, count);
    let mut quit_steps = 0u32;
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
            let max_byte = buf.accessible_emacs_byte_region().end();
            scanner.clamp_pos(max_byte);
            let end_char = buf.accessible_char_region().end().get();
            let propertized_end_byte = if honor_now && !propertize_stalled {
                let frontier = syntax_propertize_covered_end(eval, end_char);
                if frontier < end_char {
                    Some(buffer_char_to_emacs_byte_pos(buf, CharPos0::new(frontier)))
                } else {
                    None
                }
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
            let prop_cache = SyntaxPropByteRun::new(props);
            scanner.step(
                buf,
                &table,
                &prop_cache,
                policy.comment_end_escape(),
                propertized_end_byte,
                &mut quit_steps,
            )
        };

        match pause {
            CommentScanPause::Finished(ok) => {
                // GNU `Fforward_comment` (`src/syntax.c:2505`) calls
                // `inc_both` + `UPDATE_SYNTAX_TABLE_FORWARD` on the character
                // it just consumed (including a non-comment stopping char
                // before backing up). Mirror that final frontier update.
                let final_pos = scanner.pos();
                if honor_now && !propertize_stalled {
                    let (final_char, end_char) = eval
                        .buffers()
                        .current_buffer()
                        .map(|buf| {
                            (
                                buf.emacs_byte_pos_to_char_pos_clamped(final_pos).get(),
                                buf.accessible_char_region().end().get(),
                            )
                        })
                        .unwrap_or((0, 0));
                    let post_step_char = if ok {
                        final_char
                    } else {
                        final_char.saturating_add(1)
                    };
                    if post_step_char < end_char
                        && syntax_propertize_covered_end(eval, end_char) <= post_step_char
                    {
                        syntax_propertize_for_char(eval, CharPos0::new(post_step_char))?;
                    }
                }
                let _ = eval
                    .buffers_view_mut()
                    .goto_buffer_emacs_byte_pos(current_id, final_pos);
                return Ok(ok);
            }
            CommentScanPause::PollQuit => eval.maybe_quit()?,
            CommentScanPause::Propertize(at) => {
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

    #[test]
    fn forward_comment_scanner_triggers_poll_quit_on_long_comment() {
        crate::test_utils::init_test_tracing();
        let mut text = String::with_capacity(70_000);
        text.push(';');
        for _ in 0..70_000 {
            text.push('a');
        }
        text.push('\n');
        let mut buf = Buffer::new(
            BufferId(98),
            Value::string("long-comment"),
            neovm_edit::buffer::shared::SavedPointBeforeCommand::new_editor_global(),
        );
        buf.insert(&text);
        buf.widen();
        buf.goto_emacs_byte_pos(EmacsBytePos::new(0));
        let mut table = SyntaxTable::new_standard();
        table.modify_syntax_entry(';', SyntaxEntry::simple(SyntaxClass::Comment));
        table.modify_syntax_entry('\n', SyntaxEntry::simple(SyntaxClass::EndComment));
        let prop_cache = SyntaxPropByteRun::new(SyntaxProperties::Ignore);

        let mut scanner = ForwardCommentScanner::new(EmacsBytePos::new(0), 1);
        let mut quit_steps = 0u32;
        let mut quit_polls = 0usize;
        let ok = loop {
            match scanner.step(
                &buf,
                &table,
                &prop_cache,
                CommentEndEscapePolicy::EnderAlwaysTerminates,
                None,
                &mut quit_steps,
            ) {
                CommentScanPause::PollQuit => quit_polls += 1,
                CommentScanPause::Finished(ok) => break ok,
                CommentScanPause::Propertize(_) => unreachable!(),
            }
        };
        assert!(ok);
        assert_eq!(scanner.pos(), EmacsBytePos::new(text.len()));
        assert!(
            quit_polls >= 1,
            "expected PollQuit during 70,000-char comment scan, got {quit_polls}"
        );
    }
}
