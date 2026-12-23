//! The table scan, the backward `^` scan and the fused alternation star must
//! find what a candidate-by-candidate walk of the plain matcher finds.
//!
//! The reference clears `buffer_sealed`: an unsealed buffer runs the same
//! matcher without any loop fusion, one dispatch per op.

use super::*;

type Captured = Option<(usize, Vec<i64>, Vec<i64>)>;

fn captured(found: Option<(usize, MatchRegisters)>) -> Captured {
    found.map(|(position, registers)| (position, registers.start.to_vec(), registers.end.to_vec()))
}

fn compile(pattern: &str, case_fold: bool) -> CompiledPattern {
    let mut compiled = regex_compile(pattern, false, case_fold).expect("pattern compiles");
    compiled.target_multibyte = true;
    compiled
}

/// Candidates from START towards LIMIT, at character boundaries.
fn reference(pattern: &CompiledPattern, text: &str, start: usize, limit: usize) -> Captured {
    let mut plain = pattern.clone();
    plain.buffer_sealed = false;
    let stop = start.max(limit);
    let mut positions: Vec<_> = (start.min(limit)..=stop)
        .filter(|&position| text.is_char_boundary(position))
        .collect();
    if limit < start {
        positions.reverse();
    }
    positions.into_iter().find_map(|position| {
        captured(re_match(
            &plain,
            text.as_bytes(),
            position,
            stop,
            &DefaultSyntaxLookup,
            0,
        ))
        .map(|(_, starts, ends)| (position, starts, ends))
    })
}

const TEXT: &str = concat!(
    "\n(defun f (x) \"doc \\\"q\\\" é\" 1.5)\n",
    "\t\n",
    "  ;; ñandú 31.1 \"open\n",
    "tail\\\\\" more\n\n",
    "é^x 7 .5 12.25é\n",
    "last \"\""
);

const PATTERNS: &[&str] = &[
    // Table scans; `[^a-z]` admits non-ASCII leading bytes.
    r"[0-9]+\.[0-9]+",
    r"[^a-z \n]+[a-z]",
    r"[é0-9]x?",
    // Backward line anchors, nullable and not.
    "^[ \t]*$",
    "^(\\(def\\)",
    "^",
    "^é",
    "^\\(?:\t\\|  \\);*",
    // Alternation stars around a charset.
    r#""\(?:[^"\]\|\\.\)*""#,
    r#""\(\(?:[^"\]\|\\.\)*\)""#,
    r"\(?:[a-z]\|[0-9]\|\.\)*é",
    r"\(?:[a-z]\|ab\)*b",
    r"\(?:[a-z]+\|\\.\)*\\",
    r"\(?:\([a-z]\)\|\\.\)*\\",
];

#[test]
fn scans_match_a_plain_walk_in_both_directions_across_every_gap() {
    crate::test_utils::init_test_tracing();
    let boundaries: Vec<_> = (0..=TEXT.len())
        .filter(|&position| TEXT.is_char_boundary(position))
        .collect();
    let limits = [0, 1, TEXT.len() / 2, TEXT.len()];
    for &source in PATTERNS {
        for case_fold in [false, true] {
            let pattern = compile(source, case_fold);
            for &start in &boundaries {
                for limit in limits {
                    if !TEXT.is_char_boundary(limit) {
                        continue;
                    }
                    let expected = reference(&pattern, TEXT, start, limit);
                    let range = limit as isize - start as isize;
                    // A zero range searches forward from START only.
                    let found = re_search(
                        &pattern,
                        TEXT.as_bytes(),
                        start,
                        range,
                        &DefaultSyntaxLookup,
                        0,
                    );
                    assert_eq!(
                        captured(found),
                        expected,
                        "{source:?} fold={case_fold} {start}..{limit}"
                    );
                    for gap in [1, start, TEXT.len() / 2, TEXT.len() - 1] {
                        if !TEXT.is_char_boundary(gap) {
                            continue;
                        }
                        let (left, right) = TEXT.as_bytes().split_at(gap);
                        let found = re_search_segments(
                            &pattern,
                            left,
                            right,
                            start,
                            range,
                            &DefaultSyntaxLookup,
                            0,
                        );
                        assert_eq!(
                            captured(found),
                            expected,
                            "{source:?} fold={case_fold} {start}..{limit} gap={gap}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn table_scan_finds_each_offset_and_skips_continuation_bytes() {
    let mut accept = [false; 256];
    accept[usize::from(b'7')] = true;
    accept[0xA9] = true;
    let table = ByteSetTable::new(accept);
    for length in 0..40 {
        let blank = vec![b' '; length];
        assert_eq!(table.find(&blank), None);
        for at in 0..length {
            let mut text = blank.clone();
            text[at] = b'7';
            text[length - 1] = b'7';
            assert_eq!(table.find(&text), Some(at));
        }
    }
    // `é` is C3 A9: the accepted A9 is not a character start.
    let text = "ééééééé7".as_bytes();
    let scan = || AsciiScan::Table(&table);
    assert_eq!(scan_forward(text, scan(), true), Some(14));
    assert_eq!(scan_forward(text, scan(), false), Some(1));
}

/// Every distance on both sides of the switch from the table to Teddy.
#[test]
fn small_set_searcher_agrees_with_the_table_before_and_after_teddy() {
    crate::test_utils::init_test_tracing();
    let digits = |byte: u8| byte.is_ascii_digit();
    let letters = |byte: u8| byte.is_ascii_lowercase();
    let sets: [(fn(u8) -> bool, bool); 2] = [(digits, true), (letters, false)];
    for (member, small) in sets {
        let accept: [bool; 256] = std::array::from_fn(|byte| member(byte as u8));
        let table = ByteSetTable::new(accept);
        let hit = if small { b'7' } else { b'q' };
        // Without a hit, then with one on each side of the build threshold.
        let mut text = vec![b' '; 70_000];
        for at in [None, Some(65_567), Some(65_568), Some(69_999)] {
            let cold = ByteSetTable::new(accept);
            if let Some(at) = at {
                text[at] = hit;
            }
            assert_eq!(cold.find(&text), at);
            assert_eq!(table.find(&text), at);
            if let Some(at) = at {
                text[at] = b' ';
            }
        }
        assert_eq!(
            table.uses_teddy(),
            small && byte_set_scan::teddy_supported()
        );
        for length in 0..120 {
            for at in 0..length {
                let mut text = vec![b' '; length];
                text[at] = hit;
                text[length - 1] = hit;
                assert_eq!(table.find(&text), Some(at));
                assert_eq!(table.find(&text[..at]), None);
            }
        }
    }
    // Empty accept table past the 64 KiB build threshold must stay off Teddy
    // and return `None` without panicking in `Prefilter::new`.
    let empty = ByteSetTable::default();
    let long_blank = vec![b' '; 70_000];
    assert_eq!(empty.find(&long_blank), None);
    assert!(!empty.uses_teddy());
}

/// Long text, so that both searches reach Teddy, with and without case
/// folding, contiguous and across a gap.
#[test]
fn number_search_switches_to_teddy_and_finds_the_same_matches() {
    let filler = "some text, é and more; ".repeat(40);
    let text: String = (0..120)
        .map(|index| format!("{filler}{index} v{index}.5é"))
        .collect();
    let expected: Vec<_> = text
        .match_indices(".5")
        .map(|(dot, _)| text[..dot].rfind('v').expect("version") + 1)
        .collect();
    let mut mid_gap = text.len() / 2 + 1;
    while !text.is_char_boundary(mid_gap) {
        mid_gap += 1;
    }
    for case_fold in [false, true] {
        let pattern = compile(r"[0-9]+\.[0-9]+", case_fold);
        for gap in [0, mid_gap] {
            let (left, right) = text.as_bytes().split_at(gap);
            let mut found = Vec::new();
            let mut start = 0;
            let syntax = DefaultSyntaxLookup;
            loop {
                let range = (text.len() - start) as isize;
                let hit = if gap == 0 {
                    re_search(&pattern, right, start, range, &syntax, 0)
                } else {
                    re_search_segments(&pattern, left, right, start, range, &syntax, 0)
                };
                let Some((at, registers)) = hit else { break };
                found.push(at);
                start = registers.end[0] as usize;
            }
            assert_eq!(found, expected, "fold={case_fold} gap={gap}");
        }
        let cached_folded = pattern.folded_scans.multibyte.peek_cached();
        let table = match cached_folded.as_deref() {
            Some(FoldedScan::Table(table)) => table.as_ref(),
            _ => &pattern.fastmap,
        };
        assert_eq!(
            table.uses_teddy(),
            byte_set_scan::teddy_supported(),
            "fold={case_fold}"
        );
        assert_eq!(cached_folded.is_some(), case_fold);
    }
}

/// Before the backward newline scan, every blank here entered the matcher.
#[test]
fn backward_line_anchor_enters_the_matcher_once_per_line() {
    let text = "x       y       z\n".repeat(50);
    let pattern = compile("^[ \t]+z", false);
    dfa::with_dfa_mode(dfa::DfaMode::Off, || {
        for split in [0, text.len() / 2] {
            let before = matcher_entry_count();
            let (left, right) = text.as_bytes().split_at(split);
            let range = -(text.len() as isize);
            let syntax = DefaultSyntaxLookup;
            let found = if split == 0 {
                re_search(&pattern, right, text.len(), range, &syntax, 0)
            } else {
                re_search_segments(&pattern, left, right, text.len(), range, &syntax, 0)
            };
            assert!(found.is_none());
            // Only the end of the text passes the first-byte check.
            assert!(matcher_entry_count() - before <= 1, "split at {split}");
        }
    });
}

/// The fused loop must use the fail stack exactly as the plain one: GNU
/// signals "Stack overflow in regexp matcher" from its depth.
#[test]
fn alternation_star_keeps_the_fail_stack_depth_and_overflow_limit() {
    let pattern = compile(r#""\(?:[^"\]\|\\.\)*""#, false);
    let mut plain = pattern.clone();
    plain.buffer_sealed = false;
    let attempt = |pattern: &CompiledPattern, text: &str| {
        let _ = take_matcher_overflow();
        let _ = take_fail_stack_probe();
        let end = with_backtracker_forced(|| {
            re_match(
                pattern,
                text.as_bytes(),
                0,
                text.len(),
                &DefaultSyntaxLookup,
                0,
            )
        })
        .map(|(end, _)| end);
        let probe = take_fail_stack_probe();
        (end, take_matcher_overflow(), probe.max_depth)
    };
    // Two frames per character.
    let limit = FAIL_STACK_ENTRY_LIMIT / 2;
    for length in [0, 1, 10, 1_000, limit - 2, limit - 1, limit, limit + 1] {
        for body in ["a", "é"] {
            let text = format!("\"{}\"", body.repeat(length));
            assert_eq!(
                attempt(&pattern, &text),
                attempt(&plain, &text),
                "{length} times {body:?}"
            );
        }
    }
    let text = |length: usize| format!("\"{}\"", "a".repeat(length));
    assert!(!attempt(&pattern, &text(limit - 1)).1);
    assert!(attempt(&pattern, &text(limit + 1)).1);
}

/// RAII guard that installs an un-requested `QuitRequest` plus a deterministic
/// poll hook that raises quit on `trigger_poll`, and restores TLS + hook on drop.
struct ScopedQuitOnPoll {
    request: neovm_value::quit::QuitRequest,
}

thread_local! {
    static BOL_QUIT_HOOK_REQ: std::cell::RefCell<Option<(u64, neovm_value::quit::QuitRequest)>> =
        const { std::cell::RefCell::new(None) };
}

impl ScopedQuitOnPoll {
    fn trigger_at(trigger_poll: u64) -> Self {
        let request = neovm_value::quit::QuitRequest::new();
        neovm_value::quit::install_quit_requested_tls(request.clone());
        BOL_QUIT_HOOK_REQ.with(|slot| *slot.borrow_mut() = Some((trigger_poll, request.clone())));
        set_test_quit_poll_hook(Some(|count| {
            BOL_QUIT_HOOK_REQ.with(|slot| {
                if let Some((at, req)) = slot.borrow().as_ref()
                    && count == *at
                {
                    req.request();
                }
            });
        }));
        Self { request }
    }
}

impl Drop for ScopedQuitOnPoll {
    fn drop(&mut self) {
        set_test_quit_poll_hook(None);
        BOL_QUIT_HOOK_REQ.with(|slot| *slot.borrow_mut() = None);
        let _ = self.request.take_count();
        neovm_value::quit::clear_quit_requested_tls();
    }
}

/// Fastmap-rejected lines in all four `bol_anchored` loops must still poll
/// `RegexQuitControl` periodically so a search over millions of non-matching
/// lines remains interruptible by `C-g`.
#[test]
fn bol_anchored_rejected_lines_poll_quit_in_all_four_loops() {
    let pattern = compile("^hit", false);
    let syntax = DefaultSyntaxLookup;
    let filler = "x\n".repeat(2048);

    // Forward: match sits after 2048 rejected lines. Poll #1 happens at search
    // entry (not yet requested); poll #2 happens at the 1024th rejected line
    // inside the `bol_anchored` loop and must abort before reaching `hit\n`.
    let fwd_text = format!("{filler}hit\n");
    let fwd_mid = filler.len() / 2;
    let check_abort =
        |label: &str, run: &dyn Fn(&mut RegexQuitControl) -> Option<(usize, MatchRegisters)>| {
            let before_polls = quit_poll_count();
            let before_entries = matcher_entry_count();
            let _guard = ScopedQuitOnPoll::trigger_at(before_polls + 2);
            let mut ctrl = RegexQuitControl::retryable_tty_escape();
            let found = run(&mut ctrl);
            assert!(found.is_none(), "{label}: search must abort before match");
            assert!(ctrl.aborted(), "{label}: quit_ctrl must record abort");
            assert_eq!(
                quit_poll_count() - before_polls,
                2,
                "{label}: must pass entry poll #1 and abort on rejected-line poll #2"
            );
            assert!(
                matcher_entry_count() - before_entries <= 1,
                "{label}: abort must happen in fastmap rejection, not matcher"
            );
        };

    check_abort("forward contiguous BOL", &|ctrl| {
        re_search_with_quit(
            &pattern,
            fwd_text.as_bytes(),
            0,
            fwd_text.len() as isize,
            &syntax,
            0,
            ctrl,
        )
    });
    check_abort("forward segmented BOL", &|ctrl| {
        let (left, right) = fwd_text.as_bytes().split_at(fwd_mid);
        re_search_segments_with_quit(
            &pattern,
            left,
            right,
            0,
            fwd_text.len() as isize,
            &syntax,
            0,
            ctrl,
        )
    });

    // Backward: match sits before 2048 rejected lines; abort on poll #2.
    let bwd_text = format!("hit\n{filler}");
    let bwd_mid = bwd_text.len() / 2;
    check_abort("backward contiguous BOL", &|ctrl| {
        re_search_with_quit(
            &pattern,
            bwd_text.as_bytes(),
            bwd_text.len(),
            -(bwd_text.len() as isize),
            &syntax,
            0,
            ctrl,
        )
    });
    check_abort("backward segmented BOL", &|ctrl| {
        let (left, right) = bwd_text.as_bytes().split_at(bwd_mid);
        re_search_segments_with_quit(
            &pattern,
            left,
            right,
            bwd_text.len(),
            -(bwd_text.len() as isize),
            &syntax,
            0,
            ctrl,
        )
    });
}
