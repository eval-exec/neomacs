use super::*;

fn define(name: &str, id: i64, mule_id: Option<i64>, dimension: i64, offset: i64) -> SymId {
    let mut info = CharsetRegistry::make_default(id, name);
    info.emacs_mule_id = mule_id;
    info.dimension = dimension;
    if dimension == 2 {
        info.code_space = [0, 127, 0, 127, 0, 0, 0, 0];
        info.max_code = 0x7f7f;
    }
    info.method = CharsetMethod::Offset(offset);
    let name = info.name;
    CHARSET_REGISTRY.with(|slot| slot.borrow_mut().define_charset(info));
    name
}

#[test]
fn mule_decode_winner_tracks_definitions_independently_of_names_and_priority() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    let a = define("mule-table-first", 1001, Some(251), 1, 0x1000);
    let b = define("mule-table-second", 1002, Some(251), 2, 0x2000);
    assert_eq!(charset_by_emacs_mule_id(251), Some((b, 2)));
    assert_eq!(emacs_mule_leading_code_bytes(251), 4);

    // Redefinition keeps A's physical identity but takes the shared slot
    // back, even though B was the more recently created identity.
    define("mule-table-first", 9999, Some(251), 1, 0x3000);
    assert_eq!(charset_by_emacs_mule_id(251), Some((a, 1)));
    assert_eq!(emacs_mule_leading_code_bytes(251), 3);

    CHARSET_REGISTRY.with(|slot| {
        let mut reg = slot.borrow_mut();
        reg.set_priority(&[b, a]);
        reg.define_alias(a, b);
        assert_eq!(reg.decode_char(a, 0), Some(0x2000));
    });
    // The public name now follows B; the Mule designation still captures
    // A's physical table slot and its mapping.
    assert_eq!(charset_by_emacs_mule_id(251), Some((a, 1)));
    assert_eq!(charset_decode_char_physical(a, 0), Some(0x3000));
    assert_eq!(emacs_mule_leading_code_bytes(251), 3);
}

#[test]
fn mule_snapshot_preserves_old_designations_and_reset_discards_them() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    let a = define("mule-table-moving", 1003, Some(251), 1, 0x1000);
    define("mule-table-moving", 9999, Some(250), 2, 0x2000);
    // GNU updates only the new index. The old designation still captures
    // the now two-dimensional charset, with its original three-byte width.
    assert_eq!(charset_by_emacs_mule_id(251), Some((a, 2)));
    assert_eq!(charset_by_emacs_mule_id(250), Some((a, 2)));
    assert_eq!(emacs_mule_leading_code_bytes(251), 3);
    assert_eq!(emacs_mule_leading_code_bytes(250), 4);
    let snapshot = snapshot_charset_registry();
    let tables = snapshot.emacs_mule_tables;

    define("mule-table-moving", 9999, None, 1, 0x3000);
    assert_eq!(charset_by_emacs_mule_id(251), Some((a, 1)));
    assert_eq!(charset_by_emacs_mule_id(250), Some((a, 1)));
    assert_eq!(emacs_mule_leading_code_bytes(251), 3);
    assert_eq!(emacs_mule_leading_code_bytes(250), 4);

    reset_charset_registry();
    restore_charset_registry(snapshot);
    assert_eq!(snapshot_charset_registry().emacs_mule_tables, tables);
    assert_eq!(charset_by_emacs_mule_id(251), Some((a, 2)));
    assert_eq!(charset_by_emacs_mule_id(250), Some((a, 2)));
    assert_eq!(charset_decode_char_physical(a, 0), Some(0x2000));
    assert_eq!(emacs_mule_leading_code_bytes(251), 3);
    assert_eq!(emacs_mule_leading_code_bytes(250), 4);

    reset_charset_registry();
    assert_eq!(charset_by_emacs_mule_id(250), None);
    assert_eq!(charset_by_emacs_mule_id(251), None);
    assert_eq!(emacs_mule_leading_code_bytes(250), 1);
    assert_eq!(emacs_mule_leading_code_bytes(251), 1);
    assert_eq!(charset_by_emacs_mule_id(0), Some((intern("ascii"), 1)));
    assert_eq!(emacs_mule_leading_code_bytes(0), 2);
    assert_eq!(
        charset_by_emacs_mule_id(129),
        Some((intern("latin-iso8859-1"), 1))
    );
    assert_eq!(emacs_mule_leading_code_bytes(129), 2);
    for (prefix, width) in [(0x9a, 3), (0x9b, 3), (0x9c, 4), (0x9d, 4)] {
        assert_eq!(charset_by_emacs_mule_id(prefix), None);
        assert_eq!(emacs_mule_leading_code_bytes(prefix as u8), width);
    }
}
