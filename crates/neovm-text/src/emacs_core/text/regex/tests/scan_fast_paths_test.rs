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
    let stop = if limit < start { start } else { stop };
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
    for length in 0..40 {
        let blank = vec![b' '; length];
        assert_eq!(position_accepted(&blank, &accept), None);
        for at in 0..length {
            let mut text = blank.clone();
            text[at] = b'7';
            text[length - 1] = b'7';
            assert_eq!(position_accepted(&text, &accept), Some(at));
        }
    }
    // `é` is C3 A9: the accepted A9 is not a character start.
    let text = "ééééééé7".as_bytes();
    let scan = || AsciiScan::Table(&accept);
    assert_eq!(scan_forward(text, scan(), true), Some(14));
    assert_eq!(scan_forward(text, scan(), false), Some(1));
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
