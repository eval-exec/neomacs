use super::*;

use neovm_text::emacs_core::charset::prepared_mule::CharsetEncoder;

use neovm_value::value::Value;
use neovm_value::value::list_length;
use neovm_value::value::list_to_vec;

use crate::emacs_core::pdump::dump_to_file;

use neovm_value::error::{FlowKind, FlowRef, FlowResultExt as _};

use neovm_value::intern::{intern, resolve_sym};

// GNU mule-conf.el:118 defines Latin after the five C charsets. Tests needing
// that Lisp charset install the definition instead of relying on a preseed.
fn define_test_latin_charset() {
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("latin-iso8859-1");
    args[1] = Value::fixnum(1);
    args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
    args[5] = Value::fixnum(65);
    args[7] = Value::fixnum(129);
    args[11] = Value::fixnum(160);
    args[16] = Value::list(vec![
        Value::symbol(":name"),
        Value::symbol("latin-iso8859-1"),
        Value::symbol(":dimension"),
        Value::fixnum(1),
        Value::symbol(":code-offset"),
        Value::fixnum(160),
    ]);
    builtin_define_charset_internal(&args).unwrap();
}

#[test]
fn registry_has_standard_charsets() {
    crate::test_utils::init_test_tracing();
    let reg = CharsetRegistry::new();
    assert!(reg.contains("ascii"));
    assert!(reg.contains("unicode"));
    assert!(reg.contains("iso-8859-1"));
    assert!(!reg.contains("unicode-bmp"));
    assert!(!reg.contains("latin-iso8859-1"));
    assert!(reg.contains("emacs"));
    assert!(reg.contains("eight-bit"));
    assert!(!reg.contains("nonexistent"));
}

#[test]
fn registry_names_returns_all() {
    crate::test_utils::init_test_tracing();
    let reg = CharsetRegistry::new();
    let names = reg.names();
    // The five C charsets (charset.c:2443-2470). `ucs` is an alias of
    // `unicode` (like GNU `define-charset-alias`), not a separate entry, so it
    // is resolved dynamically rather than listed here.
    assert_eq!(names.len(), 5);
    assert!(names.contains(&"ascii".to_string()));
    assert!(names.contains(&"unicode".to_string()));
    assert!(!names.contains(&"ucs".to_string()));
    // The alias still resolves and is recognized as a charset.
    assert!(reg.contains_symbol(intern("ucs")));
}

#[test]
fn registry_priority_list() {
    crate::test_utils::init_test_tracing();
    let reg = CharsetRegistry::new();
    let prio = reg.priority_list();
    assert!(!prio.is_empty());
    // GNU `init_charset_once` (charset.c:2444) defines the C-level charsets in
    // the order ascii, iso-8859-1, unicode, emacs, eight-bit and appends each to
    // `Vcharset_ordered_list`, so `ascii` is the highest priority charset (GNU
    // `(car (charset-priority-list))` => ascii at `-Q`).
    assert_eq!(resolve_sym(prio[0]), "ascii");
    assert_eq!(resolve_sym(prio[1]), "iso-8859-1");
    assert_eq!(resolve_sym(prio[2]), "unicode");
}

#[test]
fn registry_plist_canonical_for_standard() {
    crate::test_utils::init_test_tracing();
    // Post-split the registry lives in a dependency test process: a bare
    // CharsetRegistry::new() runs before any tagged heap exists, so the build
    // leaves the C-level plists Unmaterialized and only the `charset-plist`
    // Lisp route materializes them on demand.  A production Lisp thread
    // always has a heap, so install the canonical Context first and keep
    // pinning the direct-accessor contract on a materialized registry.
    let _context = crate::test_utils::new_context();
    let reg = CharsetRegistry::new();
    let plist = reg.plist(intern("ascii")).unwrap();
    // Built-in charsets carry GNU's canonical charset plist (charset.c:1268):
    // :name :dimension :code-space :iso-final-char :emacs-mule-id
    // :ascii-compatible-p :code-offset.  (:docstring/:short-name/:long-name are
    // appended later by mule-conf.el, which is not loaded in this bare registry.)
    let keys: Vec<&str> = plist.iter().map(|(k, _)| resolve_sym(*k)).collect();
    assert_eq!(
        keys,
        vec![
            ":name",
            ":dimension",
            ":code-space",
            ":iso-final-char",
            ":emacs-mule-id",
            ":ascii-compatible-p",
            ":code-offset",
        ]
    );
    assert_eq!(plist[1].1, Value::fixnum(1)); // :dimension
    assert_eq!(plist[3].1, Value::fixnum(66)); // :iso-final-char 'B'
    assert_eq!(plist[5].1, Value::T); // :ascii-compatible-p
}

#[test]
fn registry_plist_none_for_unknown() {
    crate::test_utils::init_test_tracing();
    let reg = CharsetRegistry::new();
    assert!(reg.plist(intern("nonexistent")).is_none());
}

#[test]
fn charsetp_known() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charsetp(&[Value::symbol("ascii")]).unwrap();
    assert!(r.is_t());
}

#[test]
fn charsetp_unknown() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charsetp(&[Value::symbol("nonexistent")]).unwrap();
    assert!(r.is_nil());
}

#[test]
fn charsetp_string_arg() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charsetp(&[Value::string("unicode")]).unwrap();
    assert!(r.is_nil());
}

#[test]
fn charsetp_non_symbol() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charsetp(&[Value::fixnum(42)]).unwrap();
    assert!(r.is_nil());
}

#[test]
fn charsetp_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_charsetp(&[]).is_err());
    assert!(builtin_charsetp(&[Value::NIL, Value::NIL]).is_err());
}

#[test]
fn charset_list_returns_priority_order() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charset_list(&[]).unwrap();
    let items = list_to_vec(&r).unwrap();
    // GNU definition order: ascii is highest priority (charset.c:2444).
    assert!(items[0].is_bare_symbol_named("ascii"));
    assert!(items.len() >= 2);
}

#[test]
fn unibyte_charset_returns_eight_bit() {
    crate::test_utils::init_test_tracing();
    let r = builtin_unibyte_charset(&[]).unwrap();
    assert!(r.is_bare_symbol_named("eight-bit"));
}

#[test]
fn charset_priority_list_full() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charset_priority_list(&[]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert!(!items.is_empty());
    // First should be ascii (GNU definition order; charset.c:2444).
    assert!(items[0].is_bare_symbol_named("ascii"));
}

#[test]
fn charset_priority_list_highestp() {
    crate::test_utils::init_test_tracing();
    // GNU Fcharset_priority_list (charset.c:2163): HIGHESTP returns the
    // highest-priority charset's name SYMBOL itself, not a one-element list.
    let r = builtin_charset_priority_list(&[Value::T]).unwrap();
    assert!(r.is_bare_symbol_named("ascii"));
}

#[test]
fn charset_priority_list_highestp_nil() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charset_priority_list(&[Value::NIL]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert!(items.len() > 1);
}

#[test]
fn registry_set_priority_reorders_and_dedups() {
    crate::test_utils::init_test_tracing();
    let mut reg = CharsetRegistry::new();
    reg.set_priority(&[intern("ascii"), intern("unicode"), intern("ascii")]);
    assert_eq!(resolve_sym(reg.priority_list()[0]), "ascii");
    assert_eq!(resolve_sym(reg.priority_list()[1]), "unicode");
}

/// GNU's ordered list holds charset ids, so the preferred charsets chosen
/// through an alias stay preferred after the alias is re-pointed.
#[test]
fn preferred_charsets_keep_the_charset_an_alias_named() {
    crate::test_utils::init_test_tracing();
    let mut reg = CharsetRegistry::new();
    reg.define_alias(intern("neomacs-test-pref"), intern("unicode"));
    reg.set_priority(&[intern("neomacs-test-pref")]);
    assert_eq!(reg.preferred_identities_for_test(), &[intern("unicode")]);

    reg.define_alias(intern("neomacs-test-pref"), intern("iso-8859-1"));
    assert_eq!(reg.preferred_identities_for_test(), &[intern("unicode")]);
}

#[test]
fn set_charset_priority_requires_at_least_one_arg() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_set_charset_priority(&[]).is_err());
}

#[test]
fn set_charset_priority_rejects_unknown_charset() {
    crate::test_utils::init_test_tracing();
    let r = builtin_set_charset_priority(&[Value::symbol("vm-no-such-charset")]);
    match r.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![
                    Value::symbol("charsetp"),
                    Value::symbol("vm-no-such-charset")
                ]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn char_charset_int() {
    crate::test_utils::init_test_tracing();
    let r = builtin_char_charset(&[Value::fixnum(65)]).unwrap();
    assert!(r.is_bare_symbol_named("ascii"));
}

#[test]
fn char_charset_char() {
    crate::test_utils::init_test_tracing();
    let r = builtin_char_charset(&[Value::char('A')]).unwrap();
    assert!(r.is_bare_symbol_named("ascii"));
}

#[test]
fn char_charset_with_restriction() {
    crate::test_utils::init_test_tracing();
    let r = builtin_char_charset(&[Value::fixnum(65), Value::NIL]).unwrap();
    assert!(r.is_bare_symbol_named("ascii"));
}

#[test]
fn char_charset_classifies_eight_bit_and_emacs_ranges() {
    crate::test_utils::init_test_tracing();
    // Raw bytes (BYTE8_TO_CHAR(128..255) = 0x3FFF80..0x3FFFFF) are `eight-bit`,
    // matching GNU `char_charset` (charset.c).
    for code in [0x3F_FF80, 0x3F_FFB0, 0x3F_FFFF] {
        let r = builtin_char_charset(&[Value::fixnum(code)]).unwrap();
        assert!(
            r.is_bare_symbol_named("eight-bit"),
            "code {code:#x} -> {r:?}"
        );
    }
    // Codes above the Unicode max but within MAX_5_BYTE_CHAR are `emacs`.
    let r = builtin_char_charset(&[Value::fixnum(0x11_0000)]).unwrap();
    assert!(r.is_bare_symbol_named("emacs"), "0x110000 -> {r:?}");
}

#[test]
fn char_charset_wrong_type() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_char_charset(&[Value::string("not a char")]).is_err());
}

#[test]
fn char_charset_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_char_charset(&[]).is_err());
    assert!(builtin_char_charset(&[Value::fixnum(65), Value::NIL, Value::NIL]).is_err());
}

#[test]
fn charset_plist_known() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charset_plist(&[Value::symbol("ascii")]).unwrap();
    // Built-in charsets carry GNU's canonical 7-key charset plist.
    assert_eq!(list_length(&r), Some(14)); // 7 key/value pairs
}

#[test]
fn charset_plist_unknown() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charset_plist(&[Value::symbol("nonexistent")]);
    match r.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("charsetp"), Value::symbol("nonexistent")]
            );
        }
        other => panic!("expected wrong-type-argument charsetp, got {other:?}"),
    }
}

#[test]
fn charset_plist_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_charset_plist(&[]).is_err());
}

// GNU 31.1 oracle (a360712c9d27, `emacs -Q --batch --eval ...`):
//   (progn (set-charset-plist 'ascii nil)
//          (prin1 (charset-plist 'ascii)))                 => nil
//   (progn (set-charset-plist 'ascii '(:dimension 1))
//          (prin1 (charset-plist 'ascii)))                 => (:dimension 1)
// The value the Lisp setter wrote is authoritative.  It must never be sniffed
// as a build placeholder and re-materialized into the canonical 7-pair list.
// RED before the CharsetPlist enum: a restored registry and a registry built
// before a tagged heap existed both treated nil and a lone :dimension pair as
// the build's placeholder, so `charset-plist` returned the canonical list
// instead of the Lisp value.

#[test]
fn restored_registry_keeps_a_lisp_nil_plist() {
    crate::test_utils::init_test_tracing();
    restore_charset_registry(snapshot_charset_registry());
    set_charset_plist_registry(intern("ascii"), Vec::new());
    let got = builtin_charset_plist(&[Value::symbol("ascii")]).unwrap();
    assert!(got.is_nil(), "GNU keeps the Lisp nil plist, got {got:?}");
}

#[test]
fn restored_registry_keeps_a_one_pair_lisp_plist() {
    crate::test_utils::init_test_tracing();
    restore_charset_registry(snapshot_charset_registry());
    set_charset_plist_registry(
        intern("ascii"),
        vec![(intern(":dimension"), Value::fixnum(1))],
    );
    let got = builtin_charset_plist(&[Value::symbol("ascii")]).unwrap();
    let expected = Value::list(vec![Value::symbol(":dimension"), Value::fixnum(1)]);
    assert_eq!(got, expected, "GNU keeps the Lisp one-pair plist verbatim");
}

#[test]
fn heap_less_registry_keeps_a_lisp_nil_plist() {
    crate::test_utils::init_test_tracing();
    // Force the registry to be built before any tagged heap exists: the
    // built-in charsets then carry Unmaterialized plists.
    let _ = builtin_charsetp(&[Value::symbol("ascii")]);
    set_charset_plist_registry(intern("ascii"), Vec::new());
    let got = builtin_charset_plist(&[Value::symbol("ascii")]).unwrap();
    assert!(got.is_nil(), "GNU keeps the Lisp nil plist, got {got:?}");
}

#[test]
fn heap_less_registry_keeps_a_one_pair_lisp_plist() {
    crate::test_utils::init_test_tracing();
    let _ = builtin_charsetp(&[Value::symbol("ascii")]);
    set_charset_plist_registry(
        intern("ascii"),
        vec![(intern(":dimension"), Value::fixnum(1))],
    );
    let got = builtin_charset_plist(&[Value::symbol("ascii")]).unwrap();
    let expected = Value::list(vec![Value::symbol(":dimension"), Value::fixnum(1)]);
    assert_eq!(got, expected, "GNU keeps the Lisp one-pair plist verbatim");
}

#[test]
fn heap_less_registry_materializes_the_canonical_plist_on_first_read() {
    crate::test_utils::init_test_tracing();
    // Positive control for the same build path: with no Lisp value set, the
    // first `charset-plist` read materializes GNU's canonical 7-pair list.
    let _ = builtin_charsetp(&[Value::symbol("ascii")]);
    let got = builtin_charset_plist(&[Value::symbol("ascii")]).unwrap();
    assert_eq!(list_length(&got), Some(14));
}

#[test]
fn charset_id_internal_requires_charset() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charset_id_internal(&[]);
    match r.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("charsetp"), Value::NIL]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn charset_id_internal_with_ascii() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charset_id_internal(&[Value::symbol("ascii")]).unwrap();
    assert!(r.is_fixnum());
}

#[test]
fn charset_id_internal_with_unicode() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charset_id_internal(&[Value::symbol("unicode")]).unwrap();
    assert!(r.is_fixnum());
}

#[test]
fn charset_id_internal_unknown_is_type_error() {
    crate::test_utils::init_test_tracing();
    let r = builtin_charset_id_internal(&[Value::symbol("vm-no-such")]);
    match r.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("charsetp"), Value::symbol("vm-no-such")]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn charset_id_internal_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_charset_id_internal(&[Value::NIL, Value::NIL]).is_err());
}

#[test]
fn define_charset_internal_requires_exact_arity() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_define_charset_internal(&[]).is_err());
    assert!(builtin_define_charset_internal(&[Value::NIL; 16]).is_err());
    assert!(builtin_define_charset_internal(&[Value::NIL; 18]).is_err());
}

#[test]
fn define_charset_internal_validates_name_arg() {
    crate::test_utils::init_test_tracing();
    // GNU charset.c CHECK_SYMBOL accepts nil; an invalid dimension is
    // checked next. Keep a non-symbol name as the symbolp negative guard.
    for (name, predicate, operand) in [
        (Value::fixnum(42), "symbolp", Value::fixnum(42)),
        (Value::NIL, "arrayp", Value::NIL),
    ] {
        let mut args = vec![Value::NIL; 17];
        args[0] = name;
        let err = builtin_define_charset_internal(&args).unwrap_err();
        match err.into_kind() {
            FlowKind::Signal(sig) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(
                    sig.data,
                    vec![Value::from_sym_id(intern(predicate)), operand]
                );
            }
            other => panic!("expected wrong-type-argument signal, got {other:?}"),
        }
    }
}

#[test]
fn define_charset_internal_registers_charset() {
    crate::test_utils::init_test_tracing();
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("test-charset-xyz");
    args[1] = Value::fixnum(1); // dimension
    args[2] = Value::vector(vec![Value::fixnum(0), Value::fixnum(127)]); // code-space
    let r = builtin_define_charset_internal(&args).unwrap();
    assert!(r.is_nil());
    // The charset should now be registered.
    let found = builtin_charsetp(&[Value::symbol("test-charset-xyz")]).unwrap();
    assert!(found.is_t());
}

#[test]
fn define_charset_internal_keeps_symbol_plist_keys_and_roots_unify_map_value() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();

    let unify_map = Value::string("8859-2");
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("test-charset-live-metadata");
    args[1] = Value::fixnum(1);
    args[2] = Value::vector(vec![Value::fixnum(0), Value::fixnum(255)]);
    args[15] = unify_map;
    args[16] = Value::list(vec![
        Value::keyword(":foo"),
        Value::fixnum(42),
        Value::symbol("bar"),
        Value::T,
    ]);

    builtin_define_charset_internal(&args).unwrap();

    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let plist = reg
            .plist(intern("test-charset-live-metadata"))
            .expect("charset plist should exist");
        assert_eq!(plist.len(), 3);
        assert_eq!(resolve_sym(plist[0].0), ":foo");
        assert_eq!(plist[0].1, Value::fixnum(42));
        assert_eq!(resolve_sym(plist[1].0), "bar");
        assert_eq!(plist[1].1, Value::T);
        // :dimension is auto-pushed by register()
        assert_eq!(resolve_sym(plist[2].0), ":dimension");
        assert_eq!(plist[2].1, Value::fixnum(1));
    });

    let mut roots = Vec::new();
    collect_charset_gc_roots(
        &mut roots,
        current_charset_registry_handle().heap_identity(),
    );
    assert!(roots.contains(&unify_map));
}

#[test]
fn define_charset_internal_short_code_space_signals_error() {
    crate::test_utils::init_test_tracing();
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("test-short-cs");
    args[1] = Value::fixnum(1); // dimension
    args[2] = Value::vector(vec![Value::fixnum(0)]); // too short
    let err = builtin_define_charset_internal(&args).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "args-out-of-range");
        }
        other => panic!("expected args-out-of-range signal, got {other:?}"),
    }
}

#[test]
fn charset_contains_char_supports_map_and_subset_charsets() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();

    let mut parent_args = vec![Value::NIL; 17];
    parent_args[0] = Value::symbol("latin-iso8859-2-test");
    parent_args[1] = Value::fixnum(1);
    parent_args[2] = Value::vector(vec![Value::fixnum(0), Value::fixnum(255)]);
    parent_args[8] = Value::T;
    parent_args[12] = Value::string("8859-2");
    builtin_define_charset_internal(&parent_args).unwrap();

    let mut subset_args = vec![Value::NIL; 17];
    subset_args[0] = Value::symbol("iso-8859-2-test");
    subset_args[1] = Value::fixnum(1);
    subset_args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
    subset_args[13] = Value::list(vec![
        Value::symbol("latin-iso8859-2-test"),
        Value::fixnum(160),
        Value::fixnum(255),
        Value::fixnum(-128),
    ]);
    builtin_define_charset_internal(&subset_args).unwrap();

    assert_eq!(
        charset_contains_char("latin-iso8859-2-test", 'Ą' as u32),
        Some(true)
    );
    assert_eq!(
        charset_contains_char("latin-iso8859-2-test", '好' as u32),
        Some(false)
    );
    assert_eq!(
        charset_contains_char("iso-8859-2-test", 'Ą' as u32),
        Some(true)
    );
    assert_eq!(
        charset_contains_char("iso-8859-2-test", '好' as u32),
        Some(false)
    );
}

#[test]
fn charset_target_ranges_support_map_charsets() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();

    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("latin-iso8859-2-test");
    args[1] = Value::fixnum(1);
    args[2] = Value::vector(vec![Value::fixnum(0), Value::fixnum(255)]);
    args[8] = Value::T;
    args[12] = Value::string("8859-2");
    builtin_define_charset_internal(&args).unwrap();

    let ranges = charset_target_ranges("latin-iso8859-2-test").expect("map ranges");
    assert!(
        ranges
            .iter()
            .any(|(from, to)| ('Ą' as u32) >= *from && ('Ą' as u32) <= *to)
    );
}

/// The map of Adobe's symbol charset gives two characters for the code 0x6D,
/// and both belong to the charset, also through a subset.
#[test]
fn charset_ranges_have_every_character_of_a_shared_code() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();

    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("symbol-test");
    args[1] = Value::fixnum(1);
    args[2] = Value::vector(vec![Value::fixnum(0x20), Value::fixnum(0xFE)]);
    args[12] = Value::string("symbol");
    builtin_define_charset_internal(&args).unwrap();
    args[0] = Value::symbol("symbol-subset-test");
    args[12] = Value::NIL;
    args[13] = Value::list(vec![
        Value::symbol("symbol-test"),
        Value::fixnum(0x60),
        Value::fixnum(0x6F),
        Value::fixnum(0),
    ]);
    builtin_define_charset_internal(&args).unwrap();

    for name in ["symbol-test", "symbol-subset-test"] {
        for ranges in [
            charset_target_ranges(name).expect("target ranges"),
            map_charset_char_ranges(name, Some(0x6D), Some(0x6D)).expect("ranges of one code"),
        ] {
            for ch in [0xB5, 0x3BC] {
                assert!(
                    ranges.iter().any(|&(from, to)| (from..=to).contains(&ch)),
                    "{name}: {ch:#x} in {ranges:x?}"
                );
            }
        }
    }
}

#[test]
fn charset_superset_supports_offsets_membership_and_ranges() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();

    let mut thai_args = vec![Value::NIL; 17];
    thai_args[0] = Value::symbol("thai-offset-test");
    thai_args[1] = Value::fixnum(1);
    thai_args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
    thai_args[11] = Value::fixnum(0x0E00);
    builtin_define_charset_internal(&thai_args).unwrap();

    let superset_members = Value::list(vec![
        Value::symbol("ascii"),
        Value::cons(Value::symbol("thai-offset-test"), Value::fixnum(96)),
    ]);

    let mut superset_args = vec![Value::NIL; 17];
    superset_args[0] = Value::symbol("thai-ascii-superset-test");
    superset_args[1] = Value::fixnum(1);
    superset_args[2] = Value::vector(vec![Value::fixnum(0), Value::fixnum(255)]);
    superset_args[14] = superset_members;
    superset_args[16] = Value::list(vec![Value::symbol("superset"), superset_members]);
    builtin_define_charset_internal(&superset_args).unwrap();

    let thai_ko_kai = 'ก' as i64;
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let superset = intern("thai-ascii-superset-test");
        assert_eq!(reg.decode_char(superset, 65), Some('A' as i64));
        assert_eq!(reg.decode_char(superset, 129), Some(thai_ko_kai));
        assert_eq!(reg.encode_char(superset, 'A' as i64), Some(65));
        assert_eq!(reg.encode_char(superset, thai_ko_kai), Some(129));
    });

    assert_eq!(
        charset_contains_char("thai-ascii-superset-test", 'A' as u32),
        Some(true)
    );
    assert_eq!(
        charset_contains_char("thai-ascii-superset-test", 'ก' as u32),
        Some(true)
    );
    assert_eq!(
        charset_contains_char("thai-ascii-superset-test", '好' as u32),
        Some(false)
    );

    let ranges = charset_target_ranges("thai-ascii-superset-test").expect("superset ranges");
    assert!(
        ranges
            .iter()
            .any(|(from, to)| ('A' as u32) >= *from && ('A' as u32) <= *to)
    );
    assert!(
        ranges
            .iter()
            .any(|(from, to)| ('ก' as u32) >= *from && ('ก' as u32) <= *to)
    );
}

#[test]
fn offset_charset_decode_encode_and_make_char_match_gnu_code_index_mapping() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();

    let mut thai_args = vec![Value::NIL; 17];
    thai_args[0] = Value::symbol("thai-tis620-test");
    thai_args[1] = Value::fixnum(1);
    thai_args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
    thai_args[5] = Value::fixnum('T' as i64);
    thai_args[11] = Value::fixnum(0x0E00);
    builtin_define_charset_internal(&thai_args).unwrap();

    assert!(
        builtin_decode_char(&[Value::symbol("thai-tis620-test"), Value::fixnum(230)])
            .expect("decode-char out of charset range should return nil")
            .is_nil()
    );
    assert_eq!(
        builtin_decode_char(&[Value::symbol("thai-tis620-test"), Value::fixnum(0x66)])
            .expect("thai decode-char should evaluate"),
        Value::fixnum(0x0E46)
    );
    assert_eq!(
        builtin_encode_char(&[Value::fixnum(0x0E46), Value::symbol("thai-tis620-test")])
            .expect("thai encode-char should evaluate"),
        Value::fixnum(0x66)
    );
    assert_eq!(
        builtin_make_char(&[Value::symbol("thai-tis620-test"), Value::fixnum(230),])
            .expect("thai make-char should apply ISO final masking"),
        Value::fixnum(0x0E46)
    );
    assert_eq!(
        builtin_make_char(&[Value::symbol("thai-tis620-test")])
            .expect("thai make-char default should use minimum code"),
        Value::fixnum(0x0E00)
    );

    let out_of_range = builtin_make_char(&[Value::symbol("thai-tis620-test"), Value::fixnum(256)])
        .expect_err("position codes above one byte should signal");
    match out_of_range.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "args-out-of-range");
            assert_eq!(sig.data, vec![Value::fixnum(0xff), Value::fixnum(256)]);
        }
        other => panic!("expected args-out-of-range signal, got {other:?}"),
    }
}

#[test]
fn unify_charset_offset_map_exposes_deunified_and_raw_ranges() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();

    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("test-gb2312-like");
    args[1] = Value::fixnum(2);
    args[2] = Value::vector(vec![
        Value::fixnum(33),
        Value::fixnum(126),
        Value::fixnum(33),
        Value::fixnum(126),
    ]);
    args[11] = Value::fixnum(0x110000);
    args[15] = Value::string("GB2312");
    builtin_define_charset_internal(&args).unwrap();

    assert_eq!(
        builtin_decode_char(&[Value::symbol("test-gb2312-like"), Value::fixnum(0x2121)]).unwrap(),
        Value::fixnum(0x110000)
    );
    assert_eq!(
        map_charset_char_ranges("test-gb2312-like", Some(0x2121), Some(0x217e)).unwrap(),
        vec![(0x110000, 0x11005d)]
    );

    builtin_unify_charset(&[Value::symbol("test-gb2312-like")]).unwrap();

    assert_eq!(
        builtin_decode_char(&[Value::symbol("test-gb2312-like"), Value::fixnum(0x2121)]).unwrap(),
        Value::fixnum(0x3000)
    );
    let ranges = map_charset_char_ranges("test-gb2312-like", Some(0x2121), Some(0x217e)).unwrap();
    assert!(
        ranges
            .iter()
            .any(|(from, to)| *from <= 0x3000 && *to >= 0x3003)
    );
    assert_eq!(ranges.last().copied(), Some((0x110000, 0x11005d)));

    builtin_unify_charset(&[Value::symbol("test-gb2312-like"), Value::NIL, Value::T]).unwrap();
    assert_eq!(
        builtin_decode_char(&[Value::symbol("test-gb2312-like"), Value::fixnum(0x2121)]).unwrap(),
        Value::fixnum(0x110000)
    );
}

#[test]
fn charset_registry_plist_values_survive_exact_gc_and_pdump_dump() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();

    let mut eval = crate::test_utils::new_context();

    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("charset-pdump-root-test");
    args[1] = Value::fixnum(1);
    args[2] = Value::vector(vec![Value::fixnum(0), Value::fixnum(127)]);
    args[16] = Value::list(vec![
        Value::symbol("doc"),
        Value::string("charset plist string should stay live"),
    ]);
    builtin_define_charset_internal(&args).unwrap();

    eval.gc_collect_exact();

    let dir = tempfile::tempdir().expect("tempdir");
    let dump_path = dir.path().join("charset-registry-root-test.pdump");
    dump_to_file(&eval, &dump_path).expect("pdump dump should keep charset plist strings alive");

    reset_charset_registry();
}

#[test]
fn find_charset_region_ascii_default() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer must exist");
        buf.insert(&"a".repeat(100));
    }
    let r =
        builtin_find_charset_region(&mut eval, &[Value::fixnum(1), Value::fixnum(100)]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].is_bare_symbol_named("ascii"));
}

#[test]
fn find_charset_region_with_table() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer must exist");
        buf.insert(&"a".repeat(100));
    }
    let r = builtin_find_charset_region(
        &mut eval,
        &[Value::fixnum(1), Value::fixnum(100), Value::NIL],
    )
    .unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 1);
}

#[test]
fn find_charset_region_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    assert!(builtin_find_charset_region(&mut eval, &[Value::fixnum(1)]).is_err());
    assert!(
        builtin_find_charset_region(
            &mut eval,
            &[Value::fixnum(1), Value::fixnum(2), Value::NIL, Value::NIL,]
        )
        .is_err()
    );
}

#[test]
fn find_charset_region_eval_semantics() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer must exist");
        buf.insert("aé😀");
    }

    // GNU never surfaces the internal `unicode-bmp` subset charset: both the
    // BMP é and the astral 😀 canonicalize to the dimension-3 `unicode`
    // charset, so the deduplicated list is just (ascii unicode).
    let all = builtin_find_charset_region(&mut eval, &[Value::fixnum(1), Value::fixnum(4)])
        .expect("find-charset-region all");
    assert_eq!(
        all,
        Value::list(vec![Value::symbol("ascii"), Value::symbol("unicode"),])
    );

    let bmp = builtin_find_charset_region(&mut eval, &[Value::fixnum(2), Value::fixnum(3)])
        .expect("find-charset-region bmp");
    assert_eq!(bmp, Value::list(vec![Value::symbol("unicode")]));

    let empty = builtin_find_charset_region(&mut eval, &[Value::fixnum(4), Value::fixnum(4)])
        .expect("find-charset-region empty");
    assert_eq!(empty, Value::list(vec![Value::symbol("ascii")]));
}

#[test]
fn find_charset_region_eval_out_of_range_errors() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer must exist");
        buf.insert("abc");
    }
    let current = Value::make_buffer(
        eval.edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id(),
    );
    for (beg, end) in [(0, 2), (1, 5)] {
        match builtin_find_charset_region(&mut eval, &[Value::fixnum(beg), Value::fixnum(end)])
            .kinded()
        {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "args-out-of-range");
                assert_eq!(
                    sig.data,
                    vec![current, Value::fixnum(beg), Value::fixnum(end)]
                );
            }
            other => panic!("expected args-out-of-range signal, got {other:?}"),
        }
    }
}

#[test]
fn find_charset_string_ascii() {
    crate::test_utils::init_test_tracing();
    let r = builtin_find_charset_string(&[Value::string("hello")]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].is_bare_symbol_named("ascii"));
}

#[test]
fn find_charset_string_empty_is_nil() {
    crate::test_utils::init_test_tracing();
    let r = builtin_find_charset_string(&[Value::string("")]).unwrap();
    assert!(r.is_nil());
}

#[test]
fn find_charset_string_bmp() {
    crate::test_utils::init_test_tracing();
    // GNU classifies BMP chars as the dimension-3 `unicode` charset, never the
    // internal `unicode-bmp` subset: (find-charset-string "é") => (unicode).
    let r = builtin_find_charset_string(&[Value::string("é")]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].is_bare_symbol_named("unicode"));
}

#[test]
fn find_charset_string_unicode_supplementary() {
    crate::test_utils::init_test_tracing();
    let r = builtin_find_charset_string(&[Value::string("😀")]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].is_bare_symbol_named("unicode"));
}

#[test]
fn find_charset_string_mixed_order_matches_oracle() {
    crate::test_utils::init_test_tracing();
    // a (ascii) + 😀 (astral unicode) + é (BMP unicode) + a genuine eight-bit
    // raw byte 255. Both Unicode chars canonicalize to the dimension-3
    // `unicode` charset (GNU never surfaces the internal `unicode-bmp` subset),
    // so the oracle result is (ascii unicode eight-bit):
    //   (find-charset-string (string ?a ?😀 ?é (decode-char 'eight-bit 255)))
    //     => (ascii unicode eight-bit)
    let mut bytes = "a😀é".as_bytes().to_vec();
    bytes.extend_from_slice(&neovm_value::emacs_char::EmacsChar::from_byte8(255).to_emacs_bytes());
    let s = Value::heap_string(neovm_value::heap_types::LispString::from_emacs_bytes(bytes));
    let r = builtin_find_charset_string(&[s]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 3);
    assert!(items[0].is_bare_symbol_named("ascii"));
    assert!(items[1].is_bare_symbol_named("unicode"));
    assert!(items[2].is_bare_symbol_named("eight-bit"));
}

#[test]
fn find_charset_string_unibyte_ascii_and_eight_bit() {
    crate::test_utils::init_test_tracing();
    // A unibyte string of raw bytes 0x41 ('A', ascii) and 0xFF (eight-bit).
    // Issue #131: genuine unibyte bytes, not the in-Unicode storage sentinels
    // U+E341 / U+E3FF the old representation packed them into.
    let s = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0x41, 0xFF,
    ]));
    let r = builtin_find_charset_string(&[s]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 2);
    assert!(items[0].is_bare_symbol_named("ascii"));
    assert!(items[1].is_bare_symbol_named("eight-bit"));
}

#[test]
fn find_charset_string_raw_unibyte_value_reports_eight_bit() {
    crate::test_utils::init_test_tracing();
    let raw = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF,
    ]));
    let r = builtin_find_charset_string(&[raw]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].is_bare_symbol_named("eight-bit"));
}

#[test]
fn find_charset_string_with_table() {
    crate::test_utils::init_test_tracing();
    let r = builtin_find_charset_string(&[Value::string("hello"), Value::NIL]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 1);
}

#[test]
fn find_charset_string_wrong_type() {
    crate::test_utils::init_test_tracing();
    let r = builtin_find_charset_string(&[Value::fixnum(1)]);
    match r.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(1)]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn find_charset_string_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_find_charset_string(&[]).is_err());
    assert!(builtin_find_charset_string(&[Value::string("a"), Value::NIL, Value::NIL,]).is_err());
}

#[test]
fn decode_char_ascii() {
    crate::test_utils::init_test_tracing();
    let r = builtin_decode_char(&[Value::symbol("ascii"), Value::fixnum(65)]).unwrap();
    assert!(r.is_fixnum());
}

#[test]
fn decode_char_unicode() {
    crate::test_utils::init_test_tracing();
    let r = builtin_decode_char(&[Value::symbol("unicode"), Value::fixnum(0x1F600)]).unwrap();
    assert!(r.is_fixnum());
}

#[test]
fn decode_char_eight_bit_maps_to_raw_byte_range() {
    crate::test_utils::init_test_tracing();
    let r = builtin_decode_char(&[Value::symbol("eight-bit"), Value::fixnum(255)]).unwrap();
    assert_eq!(r, Value::fixnum(0x3FFFFF));
}

#[test]
fn decode_char_invalid_code_point() {
    crate::test_utils::init_test_tracing();
    let r = builtin_decode_char(&[Value::symbol("unicode"), Value::fixnum(0xD800)]).unwrap();
    assert!(r.is_fixnum());
}

#[test]
fn decode_char_negative() {
    crate::test_utils::init_test_tracing();
    let r = builtin_decode_char(&[Value::symbol("unicode"), Value::fixnum(-1)]);
    match r.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string(
                    "Not an in-range integer, integral float, or cons of integers"
                )]
            );
        }
        other => panic!("expected decode-char error signal, got {other:?}"),
    }
}

#[test]
fn decode_char_out_of_range() {
    crate::test_utils::init_test_tracing();
    let r = builtin_decode_char(&[Value::symbol("unicode"), Value::fixnum(0x110000)]).unwrap();
    assert!(r.is_nil());
}

#[test]
fn decode_char_unknown_charset() {
    crate::test_utils::init_test_tracing();
    let r = builtin_decode_char(&[Value::symbol("nonexistent"), Value::fixnum(65)]);
    match r.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("charsetp"), Value::symbol("nonexistent")]
            );
        }
        other => panic!("expected wrong-type-argument charsetp, got {other:?}"),
    }
}

#[test]
fn decode_char_wrong_type() {
    crate::test_utils::init_test_tracing();
    let r = builtin_decode_char(&[Value::symbol("ascii"), Value::string("not an int")]);
    match r.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string(
                    "Not an in-range integer, integral float, or cons of integers"
                )]
            );
        }
        other => panic!("expected decode-char type error, got {other:?}"),
    }
}

#[test]
fn decode_char_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_decode_char(&[Value::symbol("ascii")]).is_err());
    assert!(builtin_decode_char(&[Value::symbol("ascii"), Value::fixnum(65), Value::NIL]).is_err());
}

#[test]
fn encode_char_basic() {
    crate::test_utils::init_test_tracing();
    let r = builtin_encode_char(&[Value::fixnum(65), Value::symbol("ascii")]).unwrap();
    assert!(r.is_fixnum());
}

#[test]
fn encode_char_unicode() {
    crate::test_utils::init_test_tracing();
    let r = builtin_encode_char(&[Value::fixnum(0x1F600), Value::symbol("unicode")]).unwrap();
    assert!(r.is_fixnum());
}

#[test]
fn encode_char_eight_bit_raw_byte_maps_back_to_byte() {
    crate::test_utils::init_test_tracing();
    let r = builtin_encode_char(&[Value::fixnum(0x3FFFFF), Value::symbol("eight-bit")]).unwrap();
    assert_eq!(r, Value::fixnum(255));
}

#[test]
fn encode_char_with_char_value() {
    crate::test_utils::init_test_tracing();
    let r = builtin_encode_char(&[Value::char('Z'), Value::symbol("unicode")]).unwrap();
    assert!(r.is_fixnum());
}

#[test]
fn encode_char_unknown_charset() {
    crate::test_utils::init_test_tracing();
    let r = builtin_encode_char(&[Value::fixnum(65), Value::symbol("nonexistent")]);
    match r.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("charsetp"), Value::symbol("nonexistent")]
            );
        }
        other => panic!("expected wrong-type-argument charsetp, got {other:?}"),
    }
}

#[test]
fn encode_char_wrong_type() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_encode_char(&[Value::string("not a char"), Value::symbol("ascii")]).is_err());
}

#[test]
fn encode_char_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_encode_char(&[Value::fixnum(65)]).is_err());
}

#[test]
fn encode_decode_big5_sjis_basic_identity() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        builtin_encode_big5_char(&[Value::fixnum(65)]).expect("encode-big5-char"),
        Value::fixnum(65)
    );
    assert_eq!(
        builtin_decode_big5_char(&[Value::fixnum(65)]).expect("decode-big5-char"),
        Value::fixnum(65)
    );
    assert_eq!(
        builtin_encode_sjis_char(&[Value::fixnum(65)]).expect("encode-sjis-char"),
        Value::fixnum(65)
    );
    assert_eq!(
        builtin_decode_sjis_char(&[Value::fixnum(65)]).expect("decode-sjis-char"),
        Value::fixnum(65)
    );
}

/// The build registry defines no charset with a private final char
/// ('0'..'?'), so every class starts at '0'. The values after loadup, where
/// mule-conf.el occupies some of them (GNU: 54 51 50 48 48 48), come from the
/// same table scan and are compared with GNU by the oracle test
/// `oracle_prop_get_unused_iso_final_char_scans_the_designation_table`.
#[test]
fn get_unused_iso_final_char_known_values() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    for (dimension, chars) in [(1, 94), (1, 96), (2, 94), (2, 96), (3, 94), (3, 96)] {
        assert_eq!(
            builtin_get_unused_iso_final_char(&[Value::fixnum(dimension), Value::fixnum(chars)])
                .expect("get-unused-iso-final-char"),
            Value::fixnum(i64::from(b'0')),
            "{dimension}/{chars}"
        );
    }
}

#[test]
fn get_unused_iso_final_char_validates_dimension_and_chars() {
    crate::test_utils::init_test_tracing();
    let bad_dimension = builtin_get_unused_iso_final_char(&[Value::fixnum(0), Value::fixnum(94)])
        .expect_err("dimension 0 should error");
    assert!(matches!(bad_dimension.kind(), FlowRef::Signal(_)));

    let bad_chars = builtin_get_unused_iso_final_char(&[Value::fixnum(1), Value::fixnum(0)])
        .expect_err("chars 0 should error");
    assert!(matches!(bad_chars.kind(), FlowRef::Signal(_)));
}

fn iso_charset_error_message(args: Vec<Value>) -> String {
    match builtin_iso_charset(&args).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            sig.data
                .first()
                .and_then(Value::as_lisp_string)
                .map(|message| String::from_utf8_lossy(message.as_bytes()).into_owned())
                .unwrap_or_default()
        }
        other => panic!("expected an error signal, got {other:?}"),
    }
}

fn iso_charset_wrong_type(args: Vec<Value>) -> (Value, Value) {
    match builtin_iso_charset(&args).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            (sig.data[0], sig.data[1])
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }
}

#[test]
fn iso_charset_known_designations() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    define_test_latin_charset();
    let lookup = |d: i64, c: i64, f: i64| {
        builtin_iso_charset(&[Value::fixnum(d), Value::fixnum(c), Value::fixnum(f)])
            .expect("iso-charset")
    };
    // GNU: (iso-charset 1 94 ?B) => ascii, (iso-charset 1 96 ?A) =>
    // latin-iso8859-1, (iso-charset 1 94 ?Z) => nil, no 3-dimension sets.
    assert_eq!(lookup(1, 94, 66), Value::symbol("ascii"));
    assert_eq!(lookup(1, 96, 65), Value::symbol("latin-iso8859-1"));
    assert_eq!(lookup(1, 94, 90), Value::NIL);
    assert_eq!(lookup(3, 94, 66), Value::NIL);
}

/// GNU's `iso_charset_table` is written on every definition, so the last
/// definition of a designation wins whatever the charset ids are. GNU's
/// charset.c:1114-1154 allocates new IDs sequentially, but reuses A's old ID
/// when A is redefined after B.
#[test]
fn iso_charset_last_definition_wins_regardless_of_id() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    let define = |name: &'static str, mule_id: Option<i64>| {
        let mut args = vec![Value::NIL; 17];
        args[0] = Value::symbol(name);
        args[1] = Value::fixnum(1);
        args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
        args[5] = Value::fixnum(i64::from(b'}'));
        args[7] = mule_id.map_or(Value::NIL, Value::fixnum);
        builtin_define_charset_internal(&args).unwrap();
    };
    let lookup = || {
        builtin_iso_charset(&[
            Value::fixnum(1),
            Value::fixnum(96),
            Value::fixnum(i64::from(b'}')),
        ])
        .expect("iso-charset")
    };
    define("test-iso-first", None);
    assert_eq!(lookup(), Value::symbol("test-iso-first"));
    define("test-iso-second", Some(200));
    assert_eq!(lookup(), Value::symbol("test-iso-second"));
    define("test-iso-first", Some(200));
    assert_eq!(lookup(), Value::symbol("test-iso-first"));
    reset_charset_registry();
}

/// A snapshot/restore round trip must keep each designation's winner. The
/// winner is write history (the later definition), not `set-charset-priority`
/// order, so reordering priority after a shared designation must not flip it.
#[test]
fn iso_charset_winner_survives_snapshot_restore_after_priority_change() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    let define = |name: &'static str| {
        let mut args = vec![Value::NIL; 17];
        args[0] = Value::symbol(name);
        args[1] = Value::fixnum(1);
        args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
        args[5] = Value::fixnum(i64::from(b'|'));
        builtin_define_charset_internal(&args).unwrap();
    };
    let lookup = || {
        builtin_iso_charset(&[
            Value::fixnum(1),
            Value::fixnum(96),
            Value::fixnum(i64::from(b'|')),
        ])
        .expect("iso-charset")
    };
    define("test-iso-rt-a");
    define("test-iso-rt-b");
    assert_eq!(lookup(), Value::symbol("test-iso-rt-b"));
    builtin_set_charset_priority(&[
        Value::symbol("test-iso-rt-b"),
        Value::symbol("test-iso-rt-a"),
    ])
    .unwrap();
    assert_eq!(lookup(), Value::symbol("test-iso-rt-b"));
    let snapshot = snapshot_charset_registry();
    reset_charset_registry();
    restore_charset_registry(snapshot);
    assert_eq!(lookup(), Value::symbol("test-iso-rt-b"));
    // Older snapshots and dumps carry no table; the rebuild must agree.
    let mut legacy = snapshot_charset_registry();
    legacy.iso_designations = None;
    reset_charset_registry();
    restore_charset_registry(legacy);
    assert_eq!(lookup(), Value::symbol("test-iso-rt-b"));
    reset_charset_registry();
}

/// Snapshots materialize alias clones named by the alias; restore must not
/// let one take over a designation from the physical charset.
#[test]
fn iso_charset_ignores_alias_clones_after_snapshot_restore() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    builtin_define_charset_alias(&[
        Value::symbol("test-iso-ascii-alias"),
        Value::symbol("ascii"),
    ])
    .unwrap();
    let lookup = || {
        builtin_iso_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::fixnum(i64::from(b'B')),
        ])
        .expect("iso-charset")
    };
    assert_eq!(lookup(), Value::symbol("ascii"));
    let snapshot = snapshot_charset_registry();
    reset_charset_registry();
    restore_charset_registry(snapshot);
    assert_eq!(lookup(), Value::symbol("ascii"));
    // Older snapshots and dumps carry no table; the rebuild must agree.
    let mut legacy = snapshot_charset_registry();
    legacy.iso_designations = None;
    reset_charset_registry();
    restore_charset_registry(legacy);
    assert_eq!(lookup(), Value::symbol("ascii"));
    reset_charset_registry();
}

/// GNU `Fdeclare_equiv_charset` writes the designation that `iso-charset`
/// reads (oracle: `(progn (declare-equiv-charset 1 94 ?B 'unicode)
/// (iso-charset 1 94 ?B))` => `unicode`; declared through an alias of
/// `latin-iso8859-1` => `latin-iso8859-1`).
#[test]
fn declare_equiv_charset_sets_the_iso_charset_designation() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    define_test_latin_charset();
    let lookup = || {
        builtin_iso_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::fixnum(i64::from(b'B')),
        ])
        .expect("iso-charset")
    };
    let declare = |charset: &'static str| {
        builtin_declare_equiv_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::fixnum(i64::from(b'B')),
            Value::symbol(charset),
        ])
        .expect("declare-equiv-charset")
    };
    assert_eq!(lookup(), Value::symbol("ascii"));
    assert_eq!(declare("unicode"), Value::NIL);
    assert_eq!(lookup(), Value::symbol("unicode"));
    builtin_define_charset_alias(&[
        Value::symbol("test-equiv-alias"),
        Value::symbol("latin-iso8859-1"),
    ])
    .unwrap();
    assert_eq!(declare("test-equiv-alias"), Value::NIL);
    assert_eq!(lookup(), Value::symbol("latin-iso8859-1"));
    let snapshot = snapshot_charset_registry();
    reset_charset_registry();
    restore_charset_registry(snapshot);
    assert_eq!(lookup(), Value::symbol("latin-iso8859-1"));
    reset_charset_registry();
}

/// `define-charset-alias` only rebinds a name; GNU's table holds ids, so a
/// charset whose name becomes an alias keeps its designation (oracle: after
/// `(define-charset-alias 'latin-iso8859-1 'ascii)`, `(iso-charset 1 96 ?A)`
/// => `latin-iso8859-1`). The rebuild for snapshots without the table must
/// keep it as well.
#[test]
fn iso_charset_keeps_a_charset_shadowed_by_an_alias_after_legacy_restore() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    define_test_latin_charset();
    let lookup = || {
        builtin_iso_charset(&[
            Value::fixnum(1),
            Value::fixnum(96),
            Value::fixnum(i64::from(b'A')),
        ])
        .expect("iso-charset")
    };
    assert_eq!(lookup(), Value::symbol("latin-iso8859-1"));
    builtin_define_charset_alias(&[Value::symbol("latin-iso8859-1"), Value::symbol("ascii")])
        .unwrap();
    assert_eq!(lookup(), Value::symbol("latin-iso8859-1"));
    let mut legacy = snapshot_charset_registry();
    legacy.iso_designations = None;
    reset_charset_registry();
    restore_charset_registry(legacy);
    assert_eq!(lookup(), Value::symbol("latin-iso8859-1"));
    reset_charset_registry();
}

/// GNU `Fget_unused_iso_final_char` (charset.c:1407-1425) scans
/// `iso_charset_table` for the first free private final '0'..'?' and returns
/// nil when all sixteen are taken (oracle: after `(declare-equiv-charset 1 94
/// ?6 'ascii)` the stock 54 becomes 55; with '6'..'?' declared it is nil).
#[test]
fn get_unused_iso_final_char_scans_the_designation_table() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    let unused = |d: i64, c: i64| {
        builtin_get_unused_iso_final_char(&[Value::fixnum(d), Value::fixnum(c)])
            .expect("get-unused-iso-final-char")
    };
    let declare = |final_char: u8| {
        builtin_declare_equiv_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::fixnum(i64::from(final_char)),
            Value::symbol("ascii"),
        ])
        .expect("declare-equiv-charset")
    };
    let other_class = unused(1, 96);
    for final_char in b'0'..b'?' {
        declare(final_char);
        assert_eq!(unused(1, 94), Value::fixnum(i64::from(final_char) + 1));
    }
    declare(b'?');
    assert_eq!(unused(1, 94), Value::NIL);
    // Each (DIMENSION, CHARS) class has its own slots.
    assert_eq!(unused(1, 96), other_class);
    reset_charset_registry();
}

/// ISO-2022 detection and decoding resolve `ESC ( F` through the same table
/// as `iso-charset` (GNU coding.c:3193 `DECODE_DESIGNATION`), so a later
/// definition and `declare-equiv-charset` both take over the designation
/// (oracle: after `(declare-equiv-charset 1 94 ?Z 'latin-jisx0201)`,
/// `ESC ( Z \` decodes to the yen sign in `latin-jisx0201`; the build
/// registry has no `latin-jisx0201`, so this declares `latin-iso8859-1`).
#[test]
fn iso_2022_designation_lookup_follows_the_designation_table() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    define_test_latin_charset();
    let final_z = i64::from(b'Z');
    assert_eq!(charset_by_iso_final(final_z, 1, false), None);
    builtin_declare_equiv_charset(&[
        Value::fixnum(1),
        Value::fixnum(94),
        Value::fixnum(final_z),
        Value::symbol("latin-iso8859-1"),
    ])
    .expect("declare-equiv-charset");
    assert_eq!(
        charset_by_iso_final(final_z, 1, false),
        Some((intern("latin-iso8859-1"), 1))
    );

    let define = |name: &'static str, mule_id: Option<i64>| {
        let mut args = vec![Value::NIL; 17];
        args[0] = Value::symbol(name);
        args[1] = Value::fixnum(1);
        args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
        args[5] = Value::fixnum(i64::from(b'~'));
        args[7] = mule_id.map_or(Value::NIL, Value::fixnum);
        builtin_define_charset_internal(&args).unwrap();
    };
    // Redefining the older A after B gives a lower-ID last writer.
    define("test-iso-decode-first", None);
    define("test-iso-decode-second", Some(201));
    assert_eq!(
        charset_by_iso_final(i64::from(b'~'), 1, true),
        Some((intern("test-iso-decode-second"), 1))
    );
    define("test-iso-decode-first", Some(201));
    assert_eq!(
        charset_by_iso_final(i64::from(b'~'), 1, true),
        Some((intern("test-iso-decode-first"), 1))
    );
    reset_charset_registry();
}

/// A shared Mule wire ID does not imply a shared physical ID (GNU
/// charset.c:1114-1154,1181). Both physical designations must survive when
/// one public name is rebound as an alias, including legacy table rebuilding.
#[test]
fn iso_charset_legacy_restore_keeps_an_aliased_charset_sharing_the_target_wire_id() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    let define = |name: &'static str, final_char: u8| {
        let mut args = vec![Value::NIL; 17];
        args[0] = Value::symbol(name);
        args[1] = Value::fixnum(1);
        args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
        args[5] = Value::fixnum(i64::from(final_char));
        args[7] = Value::fixnum(202);
        builtin_define_charset_internal(&args).unwrap();
    };
    let lookup = |final_char: u8| {
        builtin_iso_charset(&[
            Value::fixnum(1),
            Value::fixnum(96),
            Value::fixnum(i64::from(final_char)),
        ])
        .expect("iso-charset")
    };
    define("test-iso-same-id-a", b'{');
    define("test-iso-same-id-b", b'|');
    builtin_define_charset_alias(&[
        Value::symbol("test-iso-same-id-a"),
        Value::symbol("test-iso-same-id-b"),
    ])
    .unwrap();
    assert_eq!(lookup(b'{'), Value::symbol("test-iso-same-id-a"));
    assert_eq!(lookup(b'|'), Value::symbol("test-iso-same-id-b"));
    let mut legacy = snapshot_charset_registry();
    legacy.iso_designations = None;
    reset_charset_registry();
    restore_charset_registry(legacy);
    assert_eq!(lookup(b'{'), Value::symbol("test-iso-same-id-a"));
    assert_eq!(lookup(b'|'), Value::symbol("test-iso-same-id-b"));
    reset_charset_registry();
}

#[test]
fn iso_charset_validates_arguments_like_gnu() {
    crate::test_utils::init_test_tracing();
    let (a, b, c) = (Value::fixnum(1), Value::fixnum(94), Value::fixnum(66));
    assert_eq!(
        iso_charset_error_message(vec![Value::fixnum(0), b, c]),
        "Invalid DIMENSION 0, it should be 1, 2, or 3"
    );
    assert_eq!(
        iso_charset_error_message(vec![a, Value::fixnum(1), c]),
        "Invalid CHARS 1, it should be 94 or 96"
    );
    assert_eq!(
        iso_charset_error_message(vec![a, b, Value::fixnum(47)]),
        "Invalid FINAL-CHAR \u{2018}/\u{2019}, it should be \u{2018}0\u{2019}..\u{2018}~\u{2019}"
    );
    assert_eq!(
        iso_charset_wrong_type(vec![Value::NIL, b, c]),
        (Value::symbol("fixnump"), Value::NIL)
    );
    assert_eq!(
        iso_charset_wrong_type(vec![a, b, Value::fixnum(-1)]),
        (Value::symbol("characterp"), Value::fixnum(-1))
    );
    // Type errors win over range errors, as in GNU.
    assert_eq!(
        iso_charset_wrong_type(vec![Value::fixnum(4), Value::fixnum(95), Value::fixnum(-1)]).0,
        Value::symbol("characterp")
    );
}

#[test]
fn declare_equiv_charset_validates_and_accepts_valid_tuple() {
    crate::test_utils::init_test_tracing();
    assert!(
        builtin_declare_equiv_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::fixnum(65),
            Value::symbol("ascii"),
        ])
        .is_ok()
    );

    assert!(
        builtin_declare_equiv_charset(&[
            Value::fixnum(0),
            Value::fixnum(94),
            Value::fixnum(65),
            Value::symbol("ascii"),
        ])
        .is_err()
    );
    assert!(
        builtin_declare_equiv_charset(&[
            Value::fixnum(1),
            Value::fixnum(0),
            Value::fixnum(65),
            Value::symbol("ascii"),
        ])
        .is_err()
    );
    assert!(
        builtin_declare_equiv_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::symbol("A"),
            Value::symbol("ascii"),
        ])
        .is_err()
    );
    // GNU shares `check_iso_charset_parameter`: FINAL-CHAR outside `0'..`~'
    // is an error too (oracle: "Invalid FINAL-CHAR ‘/’, ...").
    assert!(
        builtin_declare_equiv_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::fixnum(i64::from(b'/')),
            Value::symbol("ascii"),
        ])
        .is_err()
    );
}

#[test]
fn define_charset_alias_adds_symbol_alias_only() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    define_test_latin_charset();
    assert!(
        builtin_define_charset_alias(
            &[Value::symbol("latin-1"), Value::symbol("latin-iso8859-1"),]
        )
        .is_ok()
    );
    assert!(
        builtin_charsetp(&[Value::symbol("latin-1")])
            .expect("charsetp latin-1")
            .is_truthy()
    );
    assert_eq!(
        builtin_charset_id_internal(&[Value::symbol("latin-1")]).expect("id latin-1"),
        Value::fixnum(5)
    );

    // Non-symbol aliases are accepted but do not register a new symbol alias.
    assert!(builtin_define_charset_alias(&[Value::fixnum(1), Value::symbol("ascii")]).is_ok());
}

#[test]
fn clear_charset_maps_returns_nil() {
    crate::test_utils::init_test_tracing();
    let r = builtin_clear_charset_maps(&[]).unwrap();
    assert!(r.is_nil());
}

#[test]
fn clear_charset_maps_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_clear_charset_maps(&[Value::NIL]).is_err());
}

#[test]
fn charset_after_default_returns_unicode() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer must exist");
        buf.insert("😀");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(
            buf.point_min_emacs_byte_pos().get(),
        ));
    }
    let r = builtin_charset_after(&mut eval, &[]).unwrap();
    assert!(r.is_bare_symbol_named("unicode"));
}

#[test]
fn charset_after_with_pos() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer must exist");
        buf.insert("😀");
    }
    let r = builtin_charset_after(&mut eval, &[Value::fixnum(1)]).unwrap();
    assert!(r.is_bare_symbol_named("unicode"));
}

#[test]
fn charset_after_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    assert!(builtin_charset_after(&mut eval, &[Value::fixnum(1), Value::fixnum(2)]).is_err());
}

#[test]
fn charset_after_eval_semantics() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer must exist");
        buf.insert("aé😀");
    }

    // No arg uses char after point; after insert point is at EOB.
    assert!(
        builtin_charset_after(&mut eval, &[])
            .expect("charset-after no arg")
            .is_nil()
    );

    assert_eq!(
        builtin_charset_after(&mut eval, &[Value::fixnum(1)]).expect("pos 1"),
        Value::symbol("ascii")
    );
    // GNU `charset-after` returns `CHAR_CHARSET`, which maps both the BMP é and
    // the astral 😀 to the dimension-3 `unicode` charset (never `unicode-bmp`).
    assert_eq!(
        builtin_charset_after(&mut eval, &[Value::fixnum(2)]).expect("pos 2"),
        Value::symbol("unicode")
    );
    assert_eq!(
        builtin_charset_after(&mut eval, &[Value::fixnum(3)]).expect("pos 3"),
        Value::symbol("unicode")
    );
    assert!(
        builtin_charset_after(&mut eval, &[Value::fixnum(4)])
            .expect("pos 4")
            .is_nil()
    );
    assert!(
        builtin_charset_after(&mut eval, &[Value::fixnum(0)])
            .expect("pos 0")
            .is_nil()
    );
    assert!(
        builtin_charset_after(&mut eval, &[Value::fixnum(10)])
            .expect("pos 10")
            .is_nil()
    );
    assert!(builtin_charset_after(&mut eval, &[Value::string("x")]).is_err());
}

#[test]
fn charset_after_respects_narrowed_end() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer must exist");
        buf.insert("abé");
        buf.narrow_to_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(0, 2));
    }

    assert_eq!(
        builtin_charset_after(&mut eval, &[Value::fixnum(2)]).expect("pos 2"),
        Value::symbol("ascii")
    );
    assert!(
        builtin_charset_after(&mut eval, &[Value::fixnum(3)])
            .expect("pos 3 at ZV")
            .is_nil()
    );
}

#[test]
fn decode_encode_round_trip() {
    crate::test_utils::init_test_tracing();
    // decode-char then encode-char should give the same code-point.
    let code = 0x00E9_i64; // e-acute
    let decoded = builtin_decode_char(&[Value::symbol("unicode"), Value::fixnum(code)]).unwrap();
    let cp = decoded.as_int().unwrap();
    let encoded = builtin_encode_char(&[Value::fixnum(cp), Value::symbol("unicode")]).unwrap();
    assert!(encoded.as_fixnum().is_some_and(|n| n == code));
}

#[test]
fn charsetp_all_standard() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    define_test_latin_charset();
    // unicode-bmp is another Lisp definition (mule-conf.el:1013).
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("unicode-bmp");
    args[1] = Value::fixnum(2);
    args[2] = Value::vector(vec![
        Value::fixnum(0),
        Value::fixnum(255),
        Value::fixnum(0),
        Value::fixnum(255),
    ]);
    args[11] = Value::fixnum(0);
    builtin_define_charset_internal(&args).unwrap();
    for name in &[
        "ascii",
        "unicode",
        "unicode-bmp",
        "latin-iso8859-1",
        "emacs",
        "eight-bit",
    ] {
        let r = builtin_charsetp(&[Value::symbol(*name)]).unwrap();
        assert!(r.is_t(), "charsetp should return t for {}", name);
    }
}

#[test]
fn char_charset_bmp_canonicalizes_to_unicode() {
    crate::test_utils::init_test_tracing();
    // (char-charset ?中) => unicode (not the internal `unicode-bmp` subset).
    // GNU `char_charset` returns the dimension-3 parent on hitting the
    // non-preferred head, before ever reaching the `unicode-bmp` entry.
    let r = builtin_char_charset(&[Value::fixnum(0x4E2D)]).unwrap();
    assert!(r.is_bare_symbol_named("unicode"), "?中 -> {r:?}");

    // BMP é and astral 😀 both canonicalize to `unicode`.
    let r = builtin_char_charset(&[Value::fixnum(0xE9)]).unwrap();
    assert!(r.is_bare_symbol_named("unicode"), "?é -> {r:?}");
    let r = builtin_char_charset(&[Value::fixnum(0x1F600)]).unwrap();
    assert!(r.is_bare_symbol_named("unicode"), "?😀 -> {r:?}");

    // ASCII is still the `ascii` exception.
    let r = builtin_char_charset(&[Value::fixnum(65)]).unwrap();
    assert!(r.is_bare_symbol_named("ascii"), "?A -> {r:?}");
}

#[test]
fn split_char_bmp_is_dimension_three_unicode() {
    crate::test_utils::init_test_tracing();
    // (split-char ?中) => (unicode 0 78 45): the charset is the dimension-3
    // `unicode`, so the code point 0x4E2D splits into three big-endian bytes
    // 0x00 0x4E(=78) 0x2D(=45), preceded by the charset name.
    let r = builtin_split_char(&[Value::fixnum(0x4E2D)]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 4, "split-char ?中 -> {r:?}");
    assert!(items[0].is_bare_symbol_named("unicode"));
    assert_eq!(items[1].as_fixnum(), Some(0));
    assert_eq!(items[2].as_fixnum(), Some(78));
    assert_eq!(items[3].as_fixnum(), Some(45));

    // (split-char ?😀) => (unicode 1 246 0) for U+1F600.
    let r = builtin_split_char(&[Value::fixnum(0x1F600)]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 4, "split-char ?😀 -> {r:?}");
    assert!(items[0].is_bare_symbol_named("unicode"));
    assert_eq!(items[1].as_fixnum(), Some(1));
    assert_eq!(items[2].as_fixnum(), Some(246));
    assert_eq!(items[3].as_fixnum(), Some(0));

    // ASCII is dimension 1: (split-char ?A) => (ascii 65).
    let r = builtin_split_char(&[Value::fixnum(65)]).unwrap();
    let items = list_to_vec(&r).unwrap();
    assert_eq!(items.len(), 2, "split-char ?A -> {r:?}");
    assert!(items[0].is_bare_symbol_named("ascii"));
    assert_eq!(items[1].as_fixnum(), Some(65));
}

#[test]
fn char_charset_restriction_walks_list_in_order() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    define_test_latin_charset();
    // (char-charset ?A '(latin-iso8859-1)) => nil: A (65) is not in the
    // right-hand-only latin-iso8859-1 (which covers chars 160..255).
    let r = builtin_char_charset(&[
        Value::fixnum(65),
        Value::list(vec![Value::symbol("latin-iso8859-1")]),
    ])
    .unwrap();
    assert!(r.is_nil(), "?A '(latin-iso8859-1) -> {r:?}");

    // (char-charset ?é '(unicode latin-iso8859-1)) => unicode: é (0xE9) is in
    // `unicode`, which appears first in the restriction list.
    let r = builtin_char_charset(&[
        Value::fixnum(0xE9),
        Value::list(vec![
            Value::symbol("unicode"),
            Value::symbol("latin-iso8859-1"),
        ]),
    ])
    .unwrap();
    assert!(r.is_bare_symbol_named("unicode"), "?é restriction -> {r:?}");

    // (char-charset ?中 '(ascii latin-iso8859-1)) => nil: 中 is in neither.
    let r = builtin_char_charset(&[
        Value::fixnum(0x4E2D),
        Value::list(vec![
            Value::symbol("ascii"),
            Value::symbol("latin-iso8859-1"),
        ]),
    ])
    .unwrap();
    assert!(r.is_nil(), "?中 '(ascii latin-iso8859-1) -> {r:?}");

    // The literal list element is returned, not its alias target: `ucs` is an
    // alias for `unicode`, so the result is `ucs`.
    let r = builtin_char_charset(&[
        Value::fixnum(0x4E2D),
        Value::list(vec![Value::symbol("ucs")]),
    ])
    .unwrap();
    assert!(r.is_bare_symbol_named("ucs"), "?中 '(ucs) -> {r:?}");
}

#[test]
fn char_charset_restriction_unknown_charset_errors() {
    crate::test_utils::init_test_tracing();
    // A non-charset element signals wrong-type-argument, like
    // CHECK_CHARSET_GET_CHARSET in GNU.
    let r = builtin_char_charset(&[
        Value::fixnum(65),
        Value::list(vec![Value::symbol("not-a-charset")]),
    ]);
    assert!(
        matches!(r.kinded_ref(), Err(FlowRef::Signal(_))),
        "expected signal, got {r:?}"
    );
}

/// A [`CharsetDecoder`] resolved once must answer EXACTLY what the
/// per-character registry path answers, for every registered charset and
/// across each one's whole code range.
///
/// This is the only thing standing between "resolve once" and a silently
/// different decoding: the fast body reimplements `decode_char`'s order (ASCII
/// short-circuit, then range, then map) for the one shape it claims, and a
/// reordering there would still compile and would still decode most text
/// correctly. Charsets the fast body declines -- `Offset`, `Subset`,
/// `Superset`, and any unified charset -- are swept too, because they must
/// keep going through the registry rather than silently acquiring a fast body.
#[test]
fn a_resolved_charset_decoder_answers_exactly_like_the_registry() {
    crate::test_utils::init_test_tracing();
    // The charsets are defined during startup, so a bare registry holds only
    // the handful built in. Boot the image first, in THIS thread, because the
    // registry is thread-local.
    let _booted = crate::test_utils::runtime_startup_context();
    let mut swept = 0usize;
    let mut charsets = 0usize;
    for charset in super::registered_charset_names() {
        let Some((min_code, max_code, dimension)) = super::charset_code_bounds(charset) else {
            continue;
        };
        let Some(decoder) = super::charset_decoder(charset) else {
            continue;
        };
        assert_eq!(decoder.dimension(), dimension, "dimension for {charset:?}");
        charsets += 1;

        // The whole range where it is small, otherwise both ends plus a stride
        // through the middle, so a map hole cannot hide between samples.
        let span = max_code.saturating_sub(min_code);
        let step = if span <= 4096 { 1 } else { span / 4096 };
        let mut code = min_code;
        while code <= max_code {
            let bytes: Vec<u8> = (0..dimension)
                .rev()
                .map(|i| ((code >> (8 * i)) & 0xff) as u8)
                .collect();
            assert_eq!(
                decoder.decode_from_bytes(&bytes),
                super::charset_decode_char_from_bytes(charset, &bytes),
                "{charset:?} disagreed at code point {code:#x}"
            );
            swept += 1;
            code = code.saturating_add(step.max(1));
        }
    }
    assert!(
        charsets > 100,
        "expected the image's charsets, saw {charsets}"
    );
    assert!(
        swept > 100_000,
        "sweep was too small to mean anything: {swept}"
    );
}

#[cfg(test)]
#[path = "prepared_mule_test.rs"]
mod prepared_mule;

#[cfg(test)]
#[path = "mule_identity_test.rs"]
mod mule_identity;
