//! Precompiled fast path for single ASCII character-class `+` runs (`[^ ]+`,
//! `[0-9]+`, `[^ \t\n]+`, …) compiled from sealed regex bytecode.
//!
//! Recognizes sealed `P+` patterns where `P` is a pure ASCII `Charset` /
//! `CharsetNot` bitmap (no classes, no multibyte ranges, `re_nsub == 0`), in
//! GNU `regex-emacs.c`'s `PP*` smart-loop layout:
//! `P; OnFailureKeepStringJump | OnFailureJump (to exit); P'; Jump (to ofj or P'); Succeed | PosixEnd`
//! as well as the body-first `P; OnFailureJump -> exit; Jump -> P; NoOp*; Succeed | PosixEnd`
//! layout (including `resolve_one_smart_jump` demotion).
//!
//! When matched forward, avoids leasing `MatchScratch`, DFA setup, and
//! per-character bytecode dispatch. Under `case-fold-search` (`translate =
//! Some`), translates ASCII bytes through `re_tr` and falls back to the full
//! matcher on any non-ASCII byte or ASCII byte translating outside `0..128`.

use super::{CompiledPattern, MatchRegisters, RegexOp, emacs_char, re_tr};

/// Maximum bytes scanned between `poll_quit_for_leaf()` checks so `C-g` /
/// `SIGTERM` stays responsive on large buffers (matches `suffix_literal.rs`).
const QUIT_POLL_BYTES: usize = 65_536;

#[inline]
fn quit_continue() -> bool {
    matches!(
        neovm_value::quit::poll_quit_for_leaf(),
        neovm_value::quit::LeafQuitPoll::Continue
    )
}

#[derive(Clone)]
pub(super) struct SimpleCharClassRun {
    table: [bool; 128],
    non_ascii: bool,
    negated_single: Option<u8>,
}

impl SimpleCharClassRun {
    pub(super) fn compile(pattern: &CompiledPattern) -> Option<Self> {
        if !pattern.buffer_sealed
            || pattern.re_nsub != 0
            || !pattern.charset_class_bits.is_empty()
            || !pattern.multibyte_charsets.is_empty()
        {
            return None;
        }
        let bc = &pattern.buffer;
        let mut pc = 0usize;
        while pc < bc.len() && bc[pc] == RegexOp::NoOp as u8 {
            pc += 1;
        }
        let cs_pos = pc;
        let op = *bc.get(cs_pos)?;
        let negate = if op == RegexOp::Charset as u8 {
            false
        } else if op == RegexOp::CharsetNot as u8 {
            true
        } else {
            return None;
        };
        let len_byte = *bc.get(cs_pos + 1)?;
        // High bit marks trailing multibyte ranges/classes.
        if (len_byte & 0x80) != 0 {
            return None;
        }
        let bitmap_len = len_byte as usize;
        if bitmap_len > 32 {
            return None;
        }
        let bitmap_start = cs_pos + 2;
        let after_cs = bitmap_start + bitmap_len;
        if after_cs > bc.len() {
            return None;
        }
        // Pure ASCII bitmap: bits 128..255 must all be clear so any non-ASCII
        // character / unibyte byte >= 0x80 uniformly evaluates to `negate`.
        if bitmap_len > 16 && bc[bitmap_start + 16..after_cs].iter().any(|&b| b != 0) {
            return None;
        }
        let plen = after_cs - cs_pos;
        let ofj_pos = after_cs;
        let ofj_op = *bc.get(ofj_pos)?;
        let ofj_off = i16::from_le_bytes([*bc.get(ofj_pos + 1)?, *bc.get(ofj_pos + 2)?]);

        // Shape A (GNU `PP*` smart-loop rewrite for simple one-char `P+`):
        //   P; OFJ|OFKSJ -> exit; P' (identical to P); Jump -> (ofj_pos or P'); Succeed|PosixEnd
        // Shape B (body-first `P+`, including `resolve_one_smart_jump` demotion
        //   which leaves trailing dead `NoOp`s before `exit`):
        //   P; OFJ -> exit; Jump -> cs_pos; NoOp*; exit: Succeed|PosixEnd
        let matched_shape = if ofj_op == RegexOp::OnFailureKeepStringJump as u8
            || ofj_op == RegexOp::OnFailureJump as u8
        {
            let copy_pos = ofj_pos + 3;
            let after_copy = copy_pos + plen;
            let shape_a = bc.get(copy_pos..after_copy) == Some(&bc[cs_pos..after_cs])
                && ofj_off == (plen as i16) + 3
                && *bc.get(after_copy).unwrap_or(&0) == RegexOp::Jump as u8
                && bc.get(after_copy + 3).is_some_and(|&end_op| {
                    (end_op == RegexOp::Succeed as u8 || end_op == RegexOp::PosixEnd as u8)
                        && after_copy + 4 == bc.len()
                })
                && bc.get(after_copy + 1..after_copy + 3).is_some_and(|bytes| {
                    let jump_off = i16::from_le_bytes([bytes[0], bytes[1]]);
                    let jump_target = (after_copy as i64) + 3 + (jump_off as i64);
                    if ofj_op == RegexOp::OnFailureKeepStringJump as u8 {
                        jump_target == copy_pos as i64
                    } else {
                        jump_target == ofj_pos as i64
                    }
                });
            let ofj_target = (ofj_pos as i64) + 3 + (ofj_off as i64);
            let shape_b = ofj_op == RegexOp::OnFailureJump as u8
                && ofj_target >= (ofj_pos as i64) + 6
                && usize::try_from(ofj_target).is_ok_and(|exit_pos| {
                    *bc.get(ofj_pos + 3).unwrap_or(&0) == RegexOp::Jump as u8
                        && bc.get(ofj_pos + 4..ofj_pos + 6).is_some_and(|bytes| {
                            let jump_off = i16::from_le_bytes([bytes[0], bytes[1]]);
                            let jump_target = (ofj_pos as i64) + 6 + (jump_off as i64);
                            jump_target == cs_pos as i64
                        })
                        && bc
                            .get(ofj_pos + 6..exit_pos)
                            .is_some_and(|pad| pad.iter().all(|&b| b == RegexOp::NoOp as u8))
                        && bc.get(exit_pos).is_some_and(|&end_op| {
                            (end_op == RegexOp::Succeed as u8 || end_op == RegexOp::PosixEnd as u8)
                                && exit_pos + 1 == bc.len()
                        })
                });
            shape_a || shape_b
        } else {
            false
        };
        if !matched_shape {
            return None;
        }

        let mut table = [false; 128];
        let mut excluded_count = 0usize;
        let mut single_excluded: Option<u8> = None;
        for c in 0..128usize {
            let in_bitmap = (c / 8) < bitmap_len && (bc[bitmap_start + c / 8] >> (c % 8)) & 1 != 0;
            let matches = negate != in_bitmap;
            table[c] = matches;
            if negate && !matches {
                excluded_count += 1;
                single_excluded = Some(c as u8);
            }
        }
        let negated_single = if negate && excluded_count == 1 {
            single_excluded
        } else {
            None
        };
        Some(Self {
            table,
            non_ascii: negate,
            negated_single,
        })
    }

    #[inline]
    fn matches_byte(&self, pattern: &CompiledPattern, b: u8) -> Option<bool> {
        match &pattern.translate {
            None => Some(if b < 0x80 {
                self.table[b as usize]
            } else {
                self.non_ascii
            }),
            Some(_) => {
                if b < 0x80 {
                    let t = re_tr(&pattern.translate, u32::from(b));
                    if t < 0x80 {
                        Some(self.table[t as usize])
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        }
    }

    /// Chunked SIMD `memchr` scan for `stop_b` across `slice`, polling quit
    /// every [`QUIT_POLL_BYTES`]. Returns `None` on quit abort (caller falls
    /// back to the general matcher), `Some(Some(offset))` on hit, `Some(None)`
    /// on not found.
    fn find_stop_byte_contiguous(slice: &[u8], stop_b: u8) -> Option<Option<usize>> {
        let mut pos = 0usize;
        while pos < slice.len() {
            if pos > 0 && !quit_continue() {
                return None;
            }
            let chunk_end = (pos + QUIT_POLL_BYTES).min(slice.len());
            if let Some(off) = memchr::memchr(stop_b, &slice[pos..chunk_end]) {
                return Some(Some(pos + off));
            }
            pos = chunk_end;
        }
        Some(None)
    }

    /// Forward search over a contiguous byte slice.
    ///
    /// Outer `Option` distinguishes fallback (`None`) from a decisive answer
    /// (`Some(None)` = no match, `Some(Some((pos, regs)))` = match).
    pub(super) fn search_contiguous(
        &self,
        pattern: &CompiledPattern,
        text: &[u8],
        start: usize,
        range: isize,
    ) -> Option<Option<(usize, MatchRegisters)>> {
        if range < 0 || start > text.len() {
            return None;
        }
        if !quit_continue() {
            return None;
        }
        let end = start.saturating_add(range as usize).min(text.len());
        if start >= end {
            return Some(None);
        }
        let multibyte = pattern.target_multibyte;
        // If `end` falls mid-character in multibyte text, fall back to the
        // general matcher so we never split an encoded character at `end`.
        if multibyte && end < text.len() && (text[end] & 0xC0) == 0x80 {
            return None;
        }

        // SIMD memchr fast path for negated single ASCII byte without case-fold.
        if pattern.translate.is_none()
            && let Some(stop_b) = self.negated_single
        {
            let mut cand = start;
            let mut next_poll = start.saturating_add(QUIT_POLL_BYTES);
            while cand < end {
                if cand >= next_poll {
                    if !quit_continue() {
                        return None;
                    }
                    next_poll = cand.saturating_add(QUIT_POLL_BYTES);
                }
                if multibyte && (text[cand] & 0xC0) == 0x80 {
                    cand += 1;
                    continue;
                }
                if text[cand] != stop_b {
                    let match_end = match Self::find_stop_byte_contiguous(&text[cand..end], stop_b)?
                    {
                        Some(off) => cand + off,
                        None => end,
                    };
                    let mut regs = MatchRegisters::new(1);
                    regs.start[0] = cand as i64;
                    regs.end[0] = match_end as i64;
                    return Some(Some((cand, regs)));
                }
                cand += 1;
            }
            return Some(None);
        }

        let mut cand = start;
        let mut next_poll = start.saturating_add(QUIT_POLL_BYTES);
        while cand < end {
            if cand >= next_poll {
                if !quit_continue() {
                    return None;
                }
                next_poll = cand.saturating_add(QUIT_POLL_BYTES);
            }
            let b = text[cand];
            if multibyte && (b & 0xC0) == 0x80 {
                cand += 1;
                continue;
            }
            let char_len = if !multibyte || b < 0x80 {
                1
            } else {
                emacs_char::string_char(&text[cand..end]).1.max(1)
            };
            if self.matches_byte(pattern, b)? {
                let mut match_end = cand + char_len;
                let mut run_poll = match_end.saturating_add(QUIT_POLL_BYTES);
                while match_end < end {
                    if match_end >= run_poll {
                        if !quit_continue() {
                            return None;
                        }
                        run_poll = match_end.saturating_add(QUIT_POLL_BYTES);
                    }
                    let nb = text[match_end];
                    if !self.matches_byte(pattern, nb)? {
                        break;
                    }
                    match_end += if !multibyte || nb < 0x80 {
                        1
                    } else {
                        emacs_char::string_char(&text[match_end..end]).1.max(1)
                    };
                }
                let mut regs = MatchRegisters::new(1);
                regs.start[0] = cand as i64;
                regs.end[0] = match_end as i64;
                return Some(Some((cand, regs)));
            }
            cand += char_len;
        }
        Some(None)
    }

    /// Forward search over a generic [`super::Haystack`] (split-gap buffer).
    pub(super) fn search_haystack<H: super::Haystack + ?Sized>(
        &self,
        pattern: &CompiledPattern,
        text: &H,
        start: usize,
        range: isize,
    ) -> Option<Option<(usize, MatchRegisters)>> {
        if range < 0 || start > text.len() {
            return None;
        }
        if !quit_continue() {
            return None;
        }
        let end = start.saturating_add(range as usize).min(text.len());
        if start >= end {
            return Some(None);
        }
        let multibyte = pattern.target_multibyte;
        if multibyte && end < text.len() && (text.byte(end) & 0xC0) == 0x80 {
            return None;
        }

        // Chunked SIMD memchr fast path for negated single ASCII byte without
        // case-fold on split-gap buffers.
        if pattern.translate.is_none()
            && let Some(stop_b) = self.negated_single
        {
            let mut cand = start;
            let mut next_poll = start.saturating_add(QUIT_POLL_BYTES);
            while cand < end {
                if cand >= next_poll {
                    if !quit_continue() {
                        return None;
                    }
                    next_poll = cand.saturating_add(QUIT_POLL_BYTES);
                }
                let b = text.byte(cand);
                if multibyte && (b & 0xC0) == 0x80 {
                    cand += 1;
                    continue;
                }
                if b != stop_b {
                    let (first, second) = text.chunks(cand, end);
                    let match_end =
                        if let Some(off) = Self::find_stop_byte_contiguous(first, stop_b)? {
                            cand + off
                        } else if let Some(off) = Self::find_stop_byte_contiguous(second, stop_b)? {
                            cand + first.len() + off
                        } else {
                            end
                        };
                    let mut regs = MatchRegisters::new(1);
                    regs.start[0] = cand as i64;
                    regs.end[0] = match_end as i64;
                    return Some(Some((cand, regs)));
                }
                cand += 1;
            }
            return Some(None);
        }

        let mut cand = start;
        let mut next_poll = start.saturating_add(QUIT_POLL_BYTES);
        while cand < end {
            if cand >= next_poll {
                if !quit_continue() {
                    return None;
                }
                next_poll = cand.saturating_add(QUIT_POLL_BYTES);
            }
            let b = text.byte(cand);
            if multibyte && (b & 0xC0) == 0x80 {
                cand += 1;
                continue;
            }
            let char_len = if !multibyte || b < 0x80 {
                1
            } else {
                let len = super::re_text_char(text, cand, true)?.1.max(1);
                if len > end - cand {
                    return None;
                }
                len
            };
            if self.matches_byte(pattern, b)? {
                let mut match_end = cand + char_len;
                let mut run_poll = match_end.saturating_add(QUIT_POLL_BYTES);
                while match_end < end {
                    if match_end >= run_poll {
                        if !quit_continue() {
                            return None;
                        }
                        run_poll = match_end.saturating_add(QUIT_POLL_BYTES);
                    }
                    let nb = text.byte(match_end);
                    if !self.matches_byte(pattern, nb)? {
                        break;
                    }
                    let next_len = if !multibyte || nb < 0x80 {
                        1
                    } else {
                        let len = super::re_text_char(text, match_end, true)?.1.max(1);
                        if len > end - match_end {
                            return None;
                        }
                        len
                    };
                    match_end += next_len;
                }
                let mut regs = MatchRegisters::new(1);
                regs.start[0] = cand as i64;
                regs.end[0] = match_end as i64;
                return Some(Some((cand, regs)));
            }
            cand += char_len;
        }
        Some(None)
    }
}
