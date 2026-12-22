//! Unit tests for [`super::simple_char_class_run::SimpleCharClassRun`].

use super::*;

type Captured = Option<(usize, Vec<i64>, Vec<i64>)>;

fn captured(found: Option<(usize, MatchRegisters)>) -> Captured {
    found.map(|(position, registers)| (position, registers.start.to_vec(), registers.end.to_vec()))
}

fn reference_forward_search(
    pattern: &CompiledPattern,
    text: &[u8],
    start: usize,
    range: isize,
) -> Captured {
    with_backtracker_forced(|| {
        let stop = start.saturating_add(range as usize).min(text.len());
        let mut pos = start;
        while pos <= stop {
            if pattern.target_multibyte && pos < text.len() && (text[pos] & 0xC0) == 0x80 {
                pos += 1;
                continue;
            }
            if let Some((_, regs)) = re_match(pattern, text, pos, stop, &DefaultSyntaxLookup, start)
            {
                return Some((pos, regs.start.to_vec(), regs.end.to_vec()));
            }
            pos += 1;
        }
        None
    })
}

#[test]
fn simple_char_class_run_compiles_only_expected_shapes() {
    crate::test_utils::init_test_tracing();
    for expected_hit in [r"[^ ]+", r"[0-9]+", r"[^ \t\n]+", r"[a-zA-Z0-9_]+"] {
        let pat = regex_compile(expected_hit, false, false).expect("valid pattern");
        assert!(
            pat.simple_char_class_run.is_some(),
            "expected SimpleCharClassRun for {expected_hit:?}"
        );
    }
    for expected_miss in [
        r"\([^ ]+\)",
        r"[[:digit:]]+",
        r"[0-9]*",
        r"[0-9]+?",
        r"[^ ]+x",
        r"[α-ω]+",
        r"foo",
    ] {
        let pat = regex_compile(expected_miss, false, false).expect("valid pattern");
        assert!(
            pat.simple_char_class_run.is_none(),
            "unexpected SimpleCharClassRun for {expected_miss:?}"
        );
    }
}

#[test]
fn simple_char_class_run_avoids_general_matcher_entries() {
    crate::test_utils::init_test_tracing();
    let pat = regex_compile(r"[^ ]+", false, false).expect("valid pattern");
    let text = b"   drwxr-xr-x 2 root root 4096 file001";
    let before = matcher_entry_count();
    let got = captured(re_search(
        &pat,
        text,
        0,
        text.len() as isize,
        &DefaultSyntaxLookup,
        0,
    ));
    let entries = matcher_entry_count() - before;
    assert_eq!(got, Some((3, vec![3], vec![13])));
    assert_eq!(
        entries, 0,
        "SimpleCharClassRun hit must not enter general matcher"
    );
}

#[test]
fn simple_char_class_run_matches_reference_across_bounds_split_gap_and_case_fold() {
    crate::test_utils::init_test_tracing();
    let fixtures = [
        "",
        "   ",
        "12345",
        "  abc 123\tdef\n",
        "  éαβ 456 Жq ",
        "aA bB cC 99",
    ];
    let expressions = [r"[^ ]+", r"[0-9]+", r"[a-z]+", r"[^ \t\n]+"];
    for case_fold in [false, true] {
        for expression in expressions {
            let pat = regex_compile(expression, false, case_fold).expect("valid pattern");
            assert!(pat.simple_char_class_run.is_some());
            for text in fixtures {
                let bytes = text.as_bytes();
                let boundaries: Vec<usize> = (0..=bytes.len())
                    .filter(|&i| text.is_char_boundary(i))
                    .collect();
                for &start in &boundaries {
                    for &stop in &boundaries {
                        if stop < start {
                            continue;
                        }
                        let range = (stop - start) as isize;
                        let expected = reference_forward_search(&pat, bytes, start, range);
                        let actual_contig = captured(re_search(
                            &pat,
                            bytes,
                            start,
                            range,
                            &DefaultSyntaxLookup,
                            start,
                        ));
                        assert_eq!(
                            actual_contig, expected,
                            "contiguous mismatch expr={expression:?} fold={case_fold} text={text:?} start={start} stop={stop}"
                        );
                        for &split in &boundaries {
                            let actual_split = captured(re_search_segments(
                                &pat,
                                &bytes[..split],
                                &bytes[split..],
                                start,
                                range,
                                &DefaultSyntaxLookup,
                                start,
                            ));
                            assert_eq!(
                                actual_split, expected,
                                "split mismatch expr={expression:?} fold={case_fold} text={text:?} split={split} start={start} stop={stop}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn simple_char_class_run_handles_mid_utf8_stop_unibyte_and_kelvin_case_fold() {
    crate::test_utils::init_test_tracing();
    // 1. Mid-UTF-8 stop boundary (`end` lands on continuation byte 0xA9 of `é`).
    let utf8_text = "aé b".as_bytes(); // [b'a', 0xC3, 0xA9, b' ', b'b']
    for expr in [r"[^ ]+", r"[^ \t\n]+"] {
        let pat = regex_compile(expr, false, false).expect("valid pattern");
        assert!(pat.simple_char_class_run.is_some());
        let expected = reference_forward_search(&pat, utf8_text, 0, 2);
        let got_contig = captured(re_search(&pat, utf8_text, 0, 2, &DefaultSyntaxLookup, 0));
        let got_split = captured(re_search_segments(
            &pat,
            &utf8_text[..1],
            &utf8_text[1..],
            0,
            2,
            &DefaultSyntaxLookup,
            0,
        ));
        assert_eq!(got_contig, expected, "mid-utf8 contiguous expr={expr:?}");
        assert_eq!(got_split, expected, "mid-utf8 split expr={expr:?}");
    }

    // 2. Unibyte text with bytes >= 0x80.
    let unibyte_bytes: &[u8] = &[b' ', 0x80, 0xFF, b'a', b' ', 0xC3];
    for expr in [r"[^ ]+", r"[a-z]+"] {
        let mut pat = regex_compile(expr, false, false).expect("valid pattern");
        pat.target_multibyte = false;
        assert!(pat.simple_char_class_run.is_some());
        let expected =
            reference_forward_search(&pat, unibyte_bytes, 0, unibyte_bytes.len() as isize);
        let got_contig = captured(re_search(
            &pat,
            unibyte_bytes,
            0,
            unibyte_bytes.len() as isize,
            &DefaultSyntaxLookup,
            0,
        ));
        let got_split = captured(re_search_segments(
            &pat,
            &unibyte_bytes[..3],
            &unibyte_bytes[3..],
            0,
            unibyte_bytes.len() as isize,
            &DefaultSyntaxLookup,
            0,
        ));
        assert_eq!(got_contig, expected, "unibyte contiguous expr={expr:?}");
        assert_eq!(got_split, expected, "unibyte split expr={expr:?}");
    }

    // 3. Case-fold Kelvin sign (U+212A 'K' folds to ASCII 'k'): must fall back
    //    to general matcher and match identically.
    let kelvin = "  \u{212A}kK ".as_bytes();
    let pat = regex_compile(r"[k]+", false, true).expect("valid pattern");
    assert!(pat.simple_char_class_run.is_some());
    let expected = reference_forward_search(&pat, kelvin, 0, kelvin.len() as isize);
    let got_contig = captured(re_search(
        &pat,
        kelvin,
        0,
        kelvin.len() as isize,
        &DefaultSyntaxLookup,
        0,
    ));
    let got_split = captured(re_search_segments(
        &pat,
        &kelvin[..4],
        &kelvin[4..],
        0,
        kelvin.len() as isize,
        &DefaultSyntaxLookup,
        0,
    ));
    assert_eq!(got_contig, expected, "kelvin case-fold contiguous");
    assert_eq!(got_split, expected, "kelvin case-fold split");
}
