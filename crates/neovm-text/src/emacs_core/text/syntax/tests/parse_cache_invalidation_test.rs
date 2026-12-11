//! The syntax parse cache hears about every change a scan could read (P3.4
//! S3): text edits by their first byte, syntax-relevant property writes by
//! their first character, wholesale changes as "everything", and a change
//! that bypassed the notes as "everything" too.

use super::*;

use neovm_edit::buffer::syntax_cache::SyntaxMutationNotes;

#[test]
fn the_knob_is_on_unless_switched_off() {
    for (value, mode) in [
        (None, ParseCacheMode::On),
        (Some(""), ParseCacheMode::On),
        (Some("0"), ParseCacheMode::Off),
        (Some("off"), ParseCacheMode::Off),
        (Some("no"), ParseCacheMode::Off),
        (Some("false"), ParseCacheMode::Off),
        (Some("nil"), ParseCacheMode::Off),
        (Some("1"), ParseCacheMode::On),
        (Some(" ON "), ParseCacheMode::On),
        (Some("verify"), ParseCacheMode::Verify),
        (Some("Verify"), ParseCacheMode::Verify),
    ] {
        assert_eq!(parse_parse_cache_knob(value), mode, "{value:?}");
    }
}

#[test]
fn synchronous_l1_recording_checks_out_and_searches_the_parse_cache_once() {
    use neovm_edit::buffer::{BufferId, SavedPointBeforeCommand};

    crate::test_utils::init_test_tracing();
    let mut buf = Buffer::new(
        BufferId(99),
        Value::string("l1-checkout"),
        SavedPointBeforeCommand::new_editor_global(),
    );
    buf.insert(&"a ".repeat(4096));
    buf.widen();
    let table = SyntaxTable::new_standard();
    let previous = canon::CANON_MODE_OVERRIDE.replace(Some(CanonMode::Off));
    let operations = [4097, 6145, 6145].map(|to| {
        buf.with_syntax_parse_body(|slot, _| {
            let cache = cache_from_slot(slot);
            cache.checkouts.set(0);
            cache.run_key_searches.set(0);
        });
        let (_, stop) = parse_partial_sexp_cached(
            &buf,
            &table,
            1,
            to,
            None,
            false,
            None,
            CommentStopMode::None,
            SyntaxProperties::Ignore,
            CommentEndEscapePolicy::EnderAlwaysTerminates,
            ParseCacheMode::On,
        );
        assert_eq!(stop, to);
        buf.with_syntax_parse_body(|slot, _| {
            let cache = cache_from_slot(slot);
            [cache.checkouts.get(), cache.run_key_searches.get()]
        })
    });
    canon::CANON_MODE_OVERRIDE.set(previous);
    assert_eq!(operations, [[1, 1], [1, 1], [1, 1]]);
}

#[test]
fn extending_l1_recording_does_not_search_previous_checkpoints() {
    use neovm_edit::buffer::{BufferId, SavedPointBeforeCommand};

    crate::test_utils::init_test_tracing();
    let mut buf = Buffer::new(
        BufferId(99),
        Value::string("l1-checkpoints"),
        SavedPointBeforeCommand::new_editor_global(),
    );
    buf.insert(&"a ".repeat(64));
    buf.widen();
    let table = SyntaxTable::new_standard();
    let geometry = GEOMETRY_OVERRIDE.replace(Some((16, 16)));
    let canon_mode = canon::CANON_MODE_OVERRIDE.replace(Some(CanonMode::Off));
    let scan = |to| {
        let (_, stop) = parse_partial_sexp_cached(
            &buf,
            &table,
            1,
            to,
            None,
            false,
            None,
            CommentStopMode::None,
            SyntaxProperties::Ignore,
            CommentEndEscapePolicy::EnderAlwaysTerminates,
            ParseCacheMode::On,
        );
        assert_eq!(stop, to);
    };
    scan(81);
    buf.with_syntax_parse_cache(|cache, _| {
        let run = &cache.runs[0];
        let [.., previous, last] = run.snaps.as_slice() else {
            panic!("a warmed run should contain at least two checkpoints");
        };
        let (previous, last) = (previous.char_pos, last.char_pos);
        let key = run.key.clone();
        let (Found::Resume { at, .. }, _) = cache.lookup(&key, last) else {
            panic!("a query on the last checkpoint should resume from its predecessor");
        };
        assert_eq!(at.char_pos, previous);
    });

    buf.with_syntax_parse_body(|slot, _| {
        let cache = cache_from_slot(slot);
        cache.resume_searches.set(0);
        cache.snapshot_insert_searches.set(0);
    });
    scan(97);
    GEOMETRY_OVERRIDE.set(geometry);
    canon::CANON_MODE_OVERRIDE.set(canon_mode);
    assert_eq!(
        buf.with_syntax_parse_body(|slot, _| {
            let cache = cache_from_slot(slot);
            [
                cache.resume_searches.get(),
                cache.snapshot_insert_searches.get(),
            ]
        }),
        [0, 0]
    );
}

#[test]
fn notes_are_drained_as_the_lowest_changed_position() {
    // The notes are the substrate's plain invalidation account (stage-3 C7);
    // the cache consumes its outcome before answering from its runs.
    let mut notes = SyntaxMutationNotes::default();
    assert_eq!(
        notes.take_invalidation(7, 3),
        Invalidation::All,
        "first sight"
    );
    assert_eq!(notes.take_invalidation(7, 3), Invalidation::Nothing);
    notes.note_edit(40);
    notes.note_edit(12);
    assert_eq!(
        notes.take_invalidation(9, 3),
        Invalidation::From {
            byte: 12,
            char: usize::MAX
        }
    );
    notes.note_prop_change(30, 1);
    notes.note_prop_change(50, 2);
    assert_eq!(
        notes.take_invalidation(9, 6),
        Invalidation::From {
            byte: usize::MAX,
            char: 30
        }
    );
    // A tick or epoch the notes do not account for.
    notes.note_prop_change(30, 1);
    assert_eq!(notes.take_invalidation(9, 8), Invalidation::All);
    assert_eq!(notes.take_invalidation(10, 8), Invalidation::All);
    notes.clear();
    assert_eq!(notes.take_invalidation(10, 8), Invalidation::All);
    assert_eq!(notes.take_invalidation(10, 8), Invalidation::Nothing);
}
