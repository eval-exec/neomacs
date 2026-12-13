//! Tests of the existence DFA (P3.3): the NFA over the rewind view (C2).

use super::*;

use crate::emacs_core::regex_emacs::{
    DefaultSyntaxLookup, fail_stack_push_sites, re_match, regex_compile,
};

#[test]
fn split_gap_cached_prefix_selects_storage_once_after_the_first_byte() {
    use crate::emacs_core::regex_emacs::{Segments, chunk_query_count, segment_byte_query_count};

    let syntax = DefaultSyntaxLookup;
    for prefix_len in [0, 3, 7, 8] {
        let expression = format!("{}Z", "a".repeat(prefix_len));
        let text = format!("{}x", "a".repeat(prefix_len));
        let text = text.as_bytes();
        let compiled = regex_compile(&expression, false, false).unwrap();
        let mut dfa = ExistenceDfa::new(Nfa::build(&compiled).unwrap());
        let context = ClassContext::of_search(&compiled, dfa.nfa(), &syntax).unwrap();
        dfa.classes.sync(context);
        dfa.begin_search(&compiled, &syntax);
        assert_eq!(
            with_first_step(false, || {
                dfa.anchored_exists(&compiled, text, 0, text.len(), 0, &syntax)
            }),
            Exists::No {
                consumed: prefix_len
            }
        );
        let counters = dfa.counters;
        let transitions = dfa.trans.clone();
        for split in 0..=text.len() {
            let segmented = Segments {
                left: &text[..split],
                right: &text[split..],
            };
            let before = (segment_byte_query_count(), chunk_query_count());
            let actual =
                dfa.cached_prefix_rejection(&compiled, &segmented, 0, text.len(), 0, usize::MAX);
            assert_eq!(
                actual,
                (prefix_len < CACHED_PREFIX_BYTES).then_some(prefix_len)
            );
            let byte_queries = segment_byte_query_count() - before.0;
            let chunk_queries = chunk_query_count() - before.1;
            assert_eq!(
                dfa.counters, counters,
                "cached probes must not publish counters"
            );
            assert_eq!(
                dfa.trans, transitions,
                "cached probes must not build transitions"
            );
            if prefix_len == 0 {
                assert_eq!((byte_queries, chunk_queries), (1, 0));
            } else {
                assert!(
                    byte_queries + chunk_queries <= 2,
                    "prefix={prefix_len} split={split}: {byte_queries} individual byte selections + {chunk_queries} chunk selections"
                );
            }
        }
    }
}

#[test]
fn split_gap_cached_first_transition_respects_first_byte_limits() {
    let compiled = regex_compile(r"\bZ", false, false).unwrap();
    let text = b"x-";
    let mut dfa = warmed_dead_prefix(&compiled, text, 1, 0);
    let check = |dfa: &ExistenceDfa, stop, point, span, expected| {
        assert_cached_prefix_at_every_split(dfa, &compiled, text, (1, stop, point, span), expected);
    };
    check(&dfa, 2, 0, 1, Some(0));
    check(&dfa, 2, 3, 1, Some(0));
    check(&dfa, 0, 0, 1, None);
    check(&dfa, 1, 0, 1, None);
    check(&dfa, 2, 0, 0, None);
    dfa.search.read_limit = 1;
    check(&dfa, 2, 0, 1, None);
    dfa.search.read_limit = 2;
    check(&dfa, 2, 0, 1, Some(0));

    // A positioned search may use the base-table cache only when both the
    // current and preceding word-boundary facts are in its known plain run.
    dfa.search.positional = true;
    dfa.plain = 0..2;
    check(&dfa, 2, 0, 1, Some(0));
    dfa.plain = 0..1;
    check(&dfa, 2, 0, 1, None);
    dfa.plain = 1..2;
    check(&dfa, 2, 0, 1, None);
    dfa.plain = 0..2;
    check(&dfa, 2, 0, 1, Some(0));
}

#[test]
fn split_gap_cached_first_transition_respects_dynamic_point() {
    // The Q alternative makes the first byte class and its DEAD transition
    // cacheable while the point assertion is false. At point it matches x.
    let compiled = regex_compile(r"\=x\|Q", false, false).unwrap();
    let text = b"-x";
    let mut dfa = warmed_dead_prefix(&compiled, text, 1, 0);
    assert_cached_prefix_at_every_split(&dfa, &compiled, text, (1, 2, 0, 1), Some(0));
    assert_cached_prefix_at_every_split(&dfa, &compiled, text, (1, 2, 99, 1), Some(0));
    assert_cached_prefix_at_every_split(&dfa, &compiled, text, (1, 2, 1, 1), None);
    assert_eq!(
        dfa.anchored_exists(&compiled, text, 1, 2, 1, &DefaultSyntaxLookup),
        Exists::Yes
    );
    assert!(re_match(&compiled, text, 1, 2, &DefaultSyntaxLookup, 1).is_some());
}

fn warmed_dead_prefix(
    compiled: &CompiledPattern,
    text: &[u8],
    position: usize,
    point: usize,
) -> ExistenceDfa {
    let syntax = DefaultSyntaxLookup;
    let mut dfa = ExistenceDfa::new(Nfa::build(compiled).unwrap());
    let context = ClassContext::of_search(compiled, dfa.nfa(), &syntax).unwrap();
    dfa.classes.sync(context);
    dfa.begin_search(compiled, &syntax);
    assert_eq!(
        with_first_step(false, || {
            dfa.anchored_exists(compiled, text, position, text.len(), point, &syntax)
        }),
        Exists::No { consumed: 0 }
    );
    dfa
}

fn assert_cached_prefix_at_every_split(
    dfa: &ExistenceDfa,
    compiled: &CompiledPattern,
    text: &[u8],
    (position, stop, point, span): (usize, usize, usize, usize),
    expected: Option<usize>,
) {
    use crate::emacs_core::regex_emacs::Segments;

    assert_eq!(
        dfa.cached_prefix_rejection(compiled, text, position, stop, point, span),
        expected
    );
    for split in 0..=text.len() {
        let text = Segments {
            left: &text[..split],
            right: &text[split..],
        };
        assert_eq!(
            dfa.cached_prefix_rejection(compiled, &text, position, stop, point, span),
            expected,
            "split={split} position={position} stop={stop} point={point} span={span}"
        );
    }
}

#[test]
fn dfa_overrides_restore_nested_and_unwound_state() {
    let original_mode = DFA_MODE_OVERRIDE.with(std::cell::Cell::get);
    with_dfa_mode(DfaMode::Off, || {
        assert_eq!(dfa_mode(), DfaMode::Off);
        with_dfa_mode(DfaMode::On, || assert_eq!(dfa_mode(), DfaMode::On));
        assert_eq!(dfa_mode(), DfaMode::Off);
        let unwind = std::panic::catch_unwind(|| {
            with_dfa_mode(DfaMode::Verify, || {
                assert_eq!(dfa_mode(), DfaMode::Verify);
                panic!("exercise DFA mode override unwinding");
            });
        });
        assert!(unwind.is_err());
        assert_eq!(dfa_mode(), DfaMode::Off);
    });
    assert_eq!(DFA_MODE_OVERRIDE.with(std::cell::Cell::get), original_mode);

    let original_cold = DFA_COLD_OVERRIDE.with(std::cell::Cell::get);
    with_cold_path(false, || {
        assert!(!cold_path_enabled());
        let unwind = std::panic::catch_unwind(|| {
            with_cold_path(true, || {
                assert!(cold_path_enabled());
                panic!("exercise DFA cold-path override unwinding");
            });
        });
        assert!(unwind.is_err());
        assert!(!cold_path_enabled());
    });
    assert_eq!(DFA_COLD_OVERRIDE.with(std::cell::Cell::get), original_cold);

    let original_first_step = DFA_FIRST_STEP_OVERRIDE.with(std::cell::Cell::get);
    with_first_step(false, || {
        assert!(!first_step_enabled());
        let unwind = std::panic::catch_unwind(|| {
            with_first_step(true, || {
                assert!(first_step_enabled());
                panic!("exercise DFA first-step override unwinding");
            });
        });
        assert!(unwind.is_err());
        assert!(!first_step_enabled());
    });
    assert_eq!(
        DFA_FIRST_STEP_OVERRIDE.with(std::cell::Cell::get),
        original_first_step
    );
}

#[test]
fn literal_positions_step_one_pattern_character_at_a_time() {
    let nfa = nfa_of("abca");
    assert_eq!(nfa.positions.len(), 4);
    // `a` twice: one predicate.
    assert_eq!(nfa.predicates.len(), 3);
    assert_eq!(nfa.positions[0].predicate, nfa.positions[3].predicate);
    let pc = nfa.positions[0].pc as usize;
    for (i, position) in nfa.positions.iter().enumerate() {
        assert_eq!(position.pc as usize, pc);
        assert_eq!(position.lit_off as usize, i);
    }
    assert_eq!(nfa.positions[0].next, kernel_item(pc, 1));
    assert_eq!(nfa.positions[2].next, kernel_item(pc, 3));
    // The last character resumes at the opcode after the literal.
    assert_eq!(nfa.positions[3].next, kernel_item(pc + 2 + 4, 0));
    assert_eq!(nfa.position_at(kernel_item(pc, 2)), Some(2));
    assert_eq!(nfa.position_at(kernel_item(pc, 5)), None);
}

#[test]
fn multibyte_literal_positions_follow_character_lengths() {
    let nfa = nfa_of("é中x");
    let offsets: Vec<u8> = nfa.positions.iter().map(|p| p.lit_off).collect();
    assert_eq!(offsets, vec![0, 2, 5]);
    let pc = nfa.positions[0].pc as usize;
    assert_eq!(nfa.positions[0].next, kernel_item(pc, 2));
    assert_eq!(nfa.positions[1].next, kernel_item(pc, 5));
    assert_eq!(nfa.positions[2].next, kernel_item(pc + 2 + 6, 0));
}

#[test]
fn every_consuming_opcode_is_one_position_with_its_test() {
    let nfa = nfa_of(".[a-z][^0-9]\\w\\W\\s-\\cg\\Cg");
    let kinds: Vec<Predicate> = nfa
        .positions
        .iter()
        .map(|p| nfa.predicates[p.predicate as usize])
        .collect();
    assert!(matches!(kinds[0], Predicate::AnyChar));
    assert!(matches!(kinds[1], Predicate::Charset { .. }));
    assert!(matches!(kinds[2], Predicate::Charset { .. }));
    assert!(matches!(kinds[3], Predicate::Syntax { negate: false, .. }));
    assert!(matches!(kinds[4], Predicate::Syntax { negate: true, .. }));
    assert!(matches!(kinds[5], Predicate::Syntax { negate: false, .. }));
    assert!(matches!(
        kinds[6],
        Predicate::Category {
            category: b'g',
            negate: false
        }
    ));
    assert!(matches!(
        kinds[7],
        Predicate::Category {
            category: b'g',
            negate: true
        }
    ));
    assert!(nfa.uses_categories);
    // The fused `\w\|\s_` is one position with a mask.
    let fused = nfa_of("\\(?:\\w\\|\\s_\\)+");
    assert!(
        fused
            .predicates
            .iter()
            .any(|p| matches!(p, Predicate::SyntaxSet { .. }))
    );
}

#[test]
fn eligibility_rejects_what_the_dfa_does_not_model() {
    for (pattern, why) in [
        ("\\(a\\)\\1", DfaIneligible::Backreference),
        ("a\\{2,3\\}", DfaIneligible::IntervalCounter),
        ("\\(?:a?\\)*?b", DfaIneligible::NullableNonGreedyLoop),
        ("a*", DfaIneligible::MatchesEmptyEverywhere),
        ("\\(?:a\\|\\)", DfaIneligible::MatchesEmptyEverywhere),
        ("", DfaIneligible::MatchesEmptyEverywhere),
    ] {
        let compiled = regex_compile(pattern, false, false).unwrap();
        assert_eq!(Nfa::build(&compiled).err(), Some(why), "{pattern:?}");
    }
    // An empty match behind a test is fine: the test can fail.
    for pattern in ["^a*", "\\(?:a\\|\\)\\b", "\\=", "x??y", "\\(a*\\)*b"] {
        let compiled = regex_compile(pattern, false, false).unwrap();
        assert!(Nfa::build(&compiled).is_ok(), "{pattern:?}");
    }
    // POSIX patterns are eligible: existence ignores which match is chosen.
    let posix = regex_compile("\\(a\\|ab\\)c", true, false).unwrap();
    assert!(Nfa::build(&posix).is_ok());
}

#[test]
fn nfa_counts_the_fail_stack_push_sites() {
    for pattern in ["a\\|b", "\\(a*\\)b", "[a-z]*:", "x\\(?:a\\|b\\)*c"] {
        let compiled = regex_compile(pattern, false, false).unwrap();
        let nfa = Nfa::build(&compiled).unwrap();
        assert_eq!(nfa.push_sites, fail_stack_push_sites(&compiled.buffer));
        assert!(nfa.push_sites > 0, "{pattern:?}");
    }
}

#[test]
fn the_knob_reads_off_on_and_verify() {
    assert_eq!(DfaMode::parse(None), DfaMode::On);
    assert_eq!(DfaMode::parse(Some("off")), DfaMode::Off);
    assert_eq!(DfaMode::parse(Some("0")), DfaMode::Off);
    assert_eq!(DfaMode::parse(Some(" OFF ")), DfaMode::Off);
    assert_eq!(DfaMode::parse(Some("no")), DfaMode::Off);
    assert_eq!(DfaMode::parse(Some("bogus")), DfaMode::On);
    assert_eq!(DfaMode::parse(Some("on")), DfaMode::On);
    assert_eq!(DfaMode::parse(Some(" 1 ")), DfaMode::On);
    assert_eq!(DfaMode::parse(Some("ON")), DfaMode::On);
    assert_eq!(DfaMode::parse(Some("verify")), DfaMode::Verify);
}

fn nfa_of(pattern: &str) -> Nfa {
    let compiled = regex_compile(pattern, false, false).expect("pattern compiles");
    Nfa::build(&compiled).unwrap_or_else(|why| panic!("{pattern:?} is ineligible: {why:?}"))
}
