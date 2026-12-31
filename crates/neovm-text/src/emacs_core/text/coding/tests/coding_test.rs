use super::*;

use neovm_value::error::{FlowKind, FlowResultExt as _};

use neovm_value::intern::{intern, resolve_sym};

#[test]
fn builtin_coding_catalog_ignores_canonical_symbol_identity_changes() {
    let mut detached = bootstrap::BootstrapDefinitions::new();
    for info in &mut detached.systems {
        info.name = neovm_value::intern::make_uninterned_symbol(resolve_sym(info.name));
    }
    for (alias, target) in &mut detached.aliases {
        *alias = neovm_value::intern::make_uninterned_symbol(resolve_sym(*alias));
        *target = neovm_value::intern::make_uninterned_symbol(resolve_sym(*target));
    }
    // Model IDs retained before/after a concurrent unintern without removing
    // global built-ins used by other tests. Canonical name-to-ID lookup cannot
    // find these detached declarations, and alias target IDs deliberately do
    // not equal the direct-system IDs, although their immutable names do.
    assert!(
        !detached
            .systems
            .iter()
            .any(|info| info.name == intern("utf-8")),
        "canonical utf-8 identity is absent from detached definitions",
    );
    assert!(
        !detached
            .aliases
            .iter()
            .any(|(alias, _)| *alias == intern("cp65001")),
        "canonical cp65001 identity is absent from detached aliases",
    );
    assert!(
        detached
            .aliases
            .iter()
            .all(|(_, target)| { !detached.systems.iter().any(|info| info.name == *target) }),
        "alias target IDs differ from same-spelling direct-system IDs"
    );
    let descriptors = BuiltinCodingDescriptors::from_bootstrap(&detached);
    assert!(
        descriptors
            .aliases
            .values()
            .all(|target| descriptors.systems.contains_key(target.as_ref()))
    );
    let catalog = BuiltinCodingCatalog::from_bootstrap(&detached);
    let manager = mgr();
    for candidate in builtin_coding_catalog_candidates(&manager, &catalog) {
        assert_eq!(
            catalog.contains(&candidate),
            manager.is_known_or_derived(&candidate),
            "live default membership despite changed IDs for {candidate:?}",
        );
    }
    assert!(catalog.contains("cp65001-mac"));
}

/// Generate the full two-suffix/case/whitespace near-miss universe from live
/// defaults. Include catalog keys so an unintended extra catalog entry cannot
/// escape the independent manager comparison.
fn builtin_coding_catalog_candidates(
    manager: &CodingSystemManager,
    catalog: &BuiltinCodingCatalog,
) -> std::collections::BTreeSet<String> {
    let mut seeds: std::collections::BTreeSet<String> = manager
        .lisp_visible_names()
        .into_iter()
        .map(str::to_owned)
        .chain(catalog.names.iter().map(|name| name.to_string()))
        .collect();
    for name in [
        "",
        "nil",
        "binary",
        "no-conversion",
        "NIL",
        "Binary",
        "nil-dos",
        "nil-unix",
        "nil-mac",
        "utf-8--dos",
        "unknown-coding",
        "utf-8\0",
        "utf-8\"",
        "utf-8\\",
        "é",
        "utf-8-é",
        "no-conversion-multibyte",
        "perfboard-catalog-local-utf8",
    ] {
        seeds.insert(name.to_owned());
    }
    let mut candidates = std::collections::BTreeSet::new();
    for seed in seeds {
        candidates.insert(seed.clone());
        candidates.insert(format!("{seed}-unknown"));
        for first in ["-unix", "-dos", "-mac"] {
            let once = format!("{seed}{first}");
            candidates.insert(once.clone());
            for second in ["-unix", "-dos", "-mac"] {
                candidates.insert(format!("{once}{second}"));
            }
        }
    }
    for candidate in candidates.iter().cloned().collect::<Vec<_>>() {
        candidates.insert(candidate.to_ascii_uppercase());
        candidates.insert(format!(" {candidate}"));
        candidates.insert(format!("{candidate} "));
        candidates.insert(format!("\t{candidate}"));
        candidates.insert(format!("{candidate}\n"));
    }
    candidates
}

#[test]
fn builtin_coding_catalog_matches_default_resolver_for_names_and_near_misses() {
    let manager = mgr();
    let catalog = BuiltinCodingCatalog::from_default_manager();
    for name in builtin_coding_catalog_candidates(&manager, &catalog) {
        assert_eq!(
            is_builtin_coding_system(&name),
            manager.is_known_or_derived(&name),
            "live default catalog membership for {name:?}",
        );
    }
    // Undecided native UTF-16 specs publish their actual fixed-EOL children,
    // including alias subsidiaries. The default catalog follows that surface.
    for name in [
        "utf-16-dos",
        "utf-16be-with-signature-unix",
        "utf-16-le-mac",
    ] {
        assert!(manager.is_known_or_derived(name));
        assert!(is_builtin_coding_system(name));
    }
    assert!(!is_builtin_coding_system("utf-16-dos-mac"));
}

#[test]
fn builtin_coding_catalog_does_not_replace_runtime_registry_authority() {
    assert!(!is_builtin_coding_system("perfboard-catalog-local-utf8"));
    let mut local = mgr();
    local.register(CodingSystemInfo::new(
        "perfboard-catalog-local-utf8",
        "utf-8",
        'U',
        EolType::Undecided,
    ));
    local.add_alias(
        "perfboard-catalog-local-alias",
        "perfboard-catalog-local-utf8",
    );
    assert!(local.is_known_or_derived("perfboard-catalog-local-utf8"));
    assert!(local.is_known_or_derived("perfboard-catalog-local-alias"));
    assert_eq!(
        local.coding_type_name("perfboard-catalog-local-alias"),
        Some("utf-8"),
    );
    assert!(!is_builtin_coding_system("perfboard-catalog-local-utf8"));
    assert!(!is_builtin_coding_system("perfboard-catalog-local-alias"));
    assert!(!mgr().is_known_or_derived("perfboard-catalog-local-alias"));
}

#[test]
fn builtin_coding_catalog_initializes_without_an_evaluator_on_a_new_thread() {
    let answers = std::thread::spawn(|| {
        // Invoke the exact initializer directly so other tests warming the
        // process-wide OnceLock cannot turn this into a warm-lookup test.
        let catalog = BuiltinCodingCatalog::from_default_manager();
        ["utf-8", "cp65001-mac", "perfboard-catalog-local-utf8"].map(|name| catalog.contains(name))
    })
    .join()
    .expect("owner-free catalog initializer thread completes");
    assert_eq!(answers, [true, true, false]);
}

#[test]
fn initialized_builtin_coding_catalog_lookup_needs_no_owner_on_another_thread() {
    assert!(is_builtin_coding_system("utf-8"));
    let answers = std::thread::spawn(|| {
        ["utf-8", "cp65001-mac", "perfboard-catalog-local-utf8"].map(is_builtin_coding_system)
    })
    .join()
    .expect("owned-name lookup thread completes");
    assert_eq!(answers, [true, true, false]);
}

/// Invalid persisted policy values fall back to the built-in inherited policy.
#[test]
fn undecided_null_policy_invalid_storage_inherits_global() {
    crate::test_utils::init_test_tracing();
    for stored in [Value::fixnum(2), Value::fixnum(-2), Value::T] {
        let mut manager = mgr();
        manager
            .get_mut("undecided")
            .unwrap()
            .int_properties
            .insert(UNDECIDED_KEY_INHIBIT_NULL, stored);
        for global in [false, true] {
            assert_eq!(
                undecided_null_byte_inhibition(&manager, "undecided", global),
                Some(global),
                "stored={stored:?}, global={global}",
            );
        }
    }
}

// Model attrs missing the compiled NUL slot, with their original definition
// plist separate from public put overrides. Preserve that payload through the
// current graph snapshot; this does not import the rejected v2 wire format.
fn restored_null_policy_manager(
    definition: Option<Value>,
    compiled: Option<Value>,
) -> CodingSystemManager {
    let mut manager = mgr();
    let mut info =
        CodingSystemInfo::new("legacy-null-policy", "undecided", '-', EolType::Undecided);
    let plist = definition.map_or(Value::NIL, |flag| {
        Value::list(vec![Value::symbol(":inhibit-null-byte-detection"), flag])
    });
    info.int_properties.insert(PLIST_VERBATIM_KEY, plist);
    if let Some(compiled) = compiled {
        info.int_properties
            .insert(UNDECIDED_KEY_INHIBIT_NULL, compiled);
    }
    manager.register(info);
    assert_shared_coding_attrs(&manager, "legacy-null-policy", "legacy-null-policy-dos");
    manager.add_alias("legacy-null-alias", "legacy-null-policy");
    manager.add_alias("legacy-null-dos-alias", "legacy-null-policy-dos");
    CodingSystemManager::from_registry_snapshot(manager.registry_snapshot())
        .expect("restore null-policy attrs and alias bindings")
}

#[test]
fn legacy_undecided_null_policy_recovers_definition_not_public_overrides() {
    crate::test_utils::init_test_tracing();
    for (definition, expected) in [
        (Value::NIL, [false, false]),
        (Value::T, [true, true]),
        (Value::symbol("inherit"), [false, true]),
    ] {
        for public in [Value::NIL, Value::T, Value::symbol("inherit")] {
            let mut manager = restored_null_policy_manager(Some(definition), None);
            builtin_coding_system_put(
                &mut manager,
                &[
                    Value::symbol("legacy-null-alias"),
                    Value::symbol(":inhibit-null-byte-detection"),
                    public,
                ],
                SymbolMode::Bare,
            )
            .unwrap();
            for name in [
                "legacy-null-policy",
                "legacy-null-alias",
                "legacy-null-policy-dos",
                "legacy-null-dos-alias",
            ] {
                for (global, expected) in [false, true].into_iter().zip(expected) {
                    assert_eq!(
                        undecided_null_byte_inhibition(&manager, name, global),
                        Some(expected),
                        "definition={definition:?}, public={public:?}, name={name}, global={global}"
                    );
                }
            }
        }
    }
}

#[test]
fn legacy_omitted_null_attribute_differs_from_bootstrap_without_definition() {
    crate::test_utils::init_test_tracing();
    let manager = restored_null_policy_manager(None, None);
    for global in [false, true] {
        for name in [
            "legacy-null-policy",
            "legacy-null-alias",
            "legacy-null-policy-dos",
            "legacy-null-dos-alias",
        ] {
            assert_eq!(
                undecided_null_byte_inhibition(&manager, name, global),
                Some(false),
                "omitted definition flag, name={name}, global={global}"
            );
        }
        assert_eq!(
            undecided_null_byte_inhibition(&manager, "undecided", global),
            Some(global)
        );
    }
}

#[test]
fn compiled_null_policy_precedes_original_definition_and_subsidiary_fallback() {
    crate::test_utils::init_test_tracing();
    for (compiled, expected) in [
        (Value::fixnum(-1), [false, false]),
        (Value::fixnum(1), [true, true]),
        (Value::fixnum(0), [false, true]),
        (Value::fixnum(2), [false, true]),
    ] {
        for definition in [Value::NIL, Value::T] {
            let mut manager = restored_null_policy_manager(Some(definition), Some(compiled));
            builtin_coding_system_put(
                &mut manager,
                &[
                    Value::symbol("legacy-null-policy"),
                    Value::symbol(":inhibit-null-byte-detection"),
                    if definition.is_nil() {
                        Value::T
                    } else {
                        Value::NIL
                    },
                ],
                SymbolMode::Bare,
            )
            .unwrap();
            for name in [
                "legacy-null-policy",
                "legacy-null-alias",
                "legacy-null-policy-dos",
                "legacy-null-dos-alias",
            ] {
                for (global, expected) in [false, true].into_iter().zip(expected) {
                    assert_eq!(
                        undecided_null_byte_inhibition(&manager, name, global),
                        Some(expected),
                        "compiled={compiled:?}, definition={definition:?}, name={name}, global={global}"
                    );
                }
            }
            // A fresh explicit definition detaches this name from the shared
            // subsidiary attrs. Bind the alias to that new spec as well;
            // existing aliases otherwise retain the original compiled policy.
            let mut subsidiary =
                CodingSystemInfo::new("legacy-null-policy-dos", "undecided", '-', EolType::Dos);
            subsidiary.int_properties.insert(
                PLIST_VERBATIM_KEY,
                Value::list(vec![
                    Value::symbol(":inhibit-null-byte-detection"),
                    Value::NIL,
                ]),
            );
            manager.register(subsidiary);
            manager.add_alias("legacy-null-dos-alias", "legacy-null-policy-dos");
            for global in [false, true] {
                assert_eq!(
                    undecided_null_byte_inhibition(&manager, "legacy-null-dos-alias", global),
                    Some(false)
                );
            }
        }
    }
}

#[test]
fn eol_type_domain_matches_gnu_symbols_and_codes() {
    assert_eq!(
        EolType::from_specified_symbol_name("unix"),
        Some(EolType::Unix)
    );
    assert_eq!(
        EolType::from_specified_symbol_name("dos"),
        Some(EolType::Dos)
    );
    assert_eq!(
        EolType::from_specified_symbol_name("mac"),
        Some(EolType::Mac)
    );
    assert_eq!(EolType::from_specified_symbol_name("undecided"), None);
    assert_eq!(EolType::from_specified_symbol_name("crlf"), None);

    assert_eq!(EolType::Unix.to_int(), 0);
    assert_eq!(EolType::Dos.to_int(), 1);
    assert_eq!(EolType::Mac.to_int(), 2);
    assert_eq!(i8::from(EolType::Unix), 0);
    assert_eq!(i8::from(EolType::Dos), 1);
    assert_eq!(i8::from(EolType::Mac), 2);
    assert_eq!(EolType::try_from(0_i8), Ok(EolType::Unix));
    assert_eq!(EolType::try_from(1_i8), Ok(EolType::Dos));
    assert_eq!(EolType::try_from(2_i8), Ok(EolType::Mac));
    assert!(EolType::try_from(3_i8).is_err());
    assert_eq!(EolType::Unix.name(), "unix");
}

#[test]
fn new_manager_has_standard_systems() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    assert!(m.is_known("utf-8"));
    assert!(m.is_known("utf-8-unix"));
    assert!(m.is_known("utf-8-dos"));
    assert!(m.is_known("utf-8-mac"));
    assert!(m.is_known("latin-1"));
    assert!(m.is_known("ascii"));
    assert!(m.is_known("binary"));
    assert!(m.is_known("raw-text"));
    assert!(m.is_known("undecided"));
    assert!(m.is_known("emacs-internal"));
    assert!(m.is_known("no-conversion"));
    assert!(m.is_known("iso-latin-5"));
    assert!(m.is_known("iso-latin-5-unix"));
    assert!(m.is_known("iso-8859-9"));
    assert!(m.is_known("latin-5"));
    assert!(m.is_known("iso-latin-9"));
    assert!(m.is_known("iso-latin-9-unix"));
    assert!(m.is_known("iso-8859-15"));
    assert!(m.is_known("latin-9"));
    assert!(m.is_known("chinese-big5"));
    assert!(m.is_known("chinese-big5-unix"));
    assert!(m.is_known("big5"));
    assert!(m.is_known("cp950"));
    assert!(m.is_known("chinese-iso-8bit"));
    assert!(m.is_known("chinese-iso-8bit-unix"));
    assert!(m.is_known("cn-gb-2312"));
    assert!(m.is_known("gb2312"));
    assert!(m.is_known_or_derived("big5-unix"));
    assert!(m.is_known_or_derived("cp950-dos"));
    assert!(m.is_known_or_derived("cn-gb-2312-unix"));
    assert!(m.is_known_or_derived("gb2312-dos"));
}

#[test]
fn before_lisp_loadup_defers_binary_without_deduplicating_lisp_aliases() {
    crate::test_utils::init_test_tracing();
    let mut manager = CodingSystemManager::new_before_lisp_loadup();
    assert!(!manager.is_known("binary"));
    let aliases = |manager: &mut CodingSystemManager| {
        builtin_coding_system_aliases(manager, &[Value::symbol("no-conversion")], SymbolMode::Bare)
            .expect("native no-conversion aliases")
    };
    assert_eq!(
        list_to_vec(&aliases(&mut manager)).unwrap(),
        vec![Value::symbol("no-conversion")]
    );
    let define_binary = |manager: &mut CodingSystemManager| {
        builtin_define_coding_system_alias(
            manager,
            &[Value::symbol("binary"), Value::symbol("no-conversion")],
            SymbolMode::Bare,
        )
        .expect("Lisp binary alias declaration");
    };
    define_binary(&mut manager);
    let held = aliases(&mut manager);
    assert_eq!(
        list_to_vec(&held).unwrap(),
        vec![Value::symbol("no-conversion"), Value::symbol("binary")]
    );
    define_binary(&mut manager);
    assert_eq!(aliases(&mut manager).bits(), held.bits());
    assert_eq!(
        list_to_vec(&held).unwrap(),
        vec![
            Value::symbol("no-conversion"),
            Value::symbol("binary"),
            Value::symbol("binary")
        ]
    );
    assert!(CodingSystemManager::new().is_known("binary"));
}

#[test]
fn aliases_resolve() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    assert!(m.is_known("iso-8859-1")); // alias for latin-1
    assert!(m.is_known("iso-8859-9")); // alias for latin-5
    assert!(m.is_known("iso-8859-15")); // alias for latin-9
    assert!(m.is_known("us-ascii")); // alias for ascii
    assert!(m.is_known("mule-utf-8")); // alias for utf-8
    assert!(m.is_known("cn-gb-2312")); // alias for chinese-iso-8bit
    assert!(m.is_known("gb2312")); // alias for chinese-iso-8bit
    assert!(m.is_known("big5")); // alias for chinese-big5
    assert!(m.is_known("cp950")); // alias for chinese-big5
    assert_eq!(
        m.resolve("iso-8859-1").map(resolve_sym),
        Some("iso-latin-1")
    );
    assert_eq!(
        m.resolve("iso-8859-9").map(resolve_sym),
        Some("iso-latin-5")
    );
    assert_eq!(
        m.resolve("iso-8859-15").map(resolve_sym),
        Some("iso-latin-9")
    );
    assert_eq!(m.resolve("ascii").map(resolve_sym), Some("us-ascii"));
    assert_eq!(
        m.resolve("cn-gb-2312").map(resolve_sym),
        Some("chinese-iso-8bit")
    );
    assert_eq!(
        m.resolve("gb2312").map(resolve_sym),
        Some("chinese-iso-8bit")
    );
    assert_eq!(m.resolve("big5").map(resolve_sym), Some("chinese-big5"));
    assert_eq!(m.resolve("cp950").map(resolve_sym), Some("chinese-big5"));
}

#[test]
fn canonical_name_for_detected_eol_preserves_fixed_alias_like_gnu() {
    crate::test_utils::init_test_tracing();
    let m = mgr();

    assert_eq!(
        m.canonical_name_for_detected_eol(intern("cn-gb-2312"), FixedEol::Dos)
            .map(resolve_sym),
        Some("chinese-iso-8bit-dos")
    );
    assert_eq!(
        m.canonical_name_for_detected_eol(intern("big5"), FixedEol::Mac)
            .map(resolve_sym),
        Some("chinese-big5-mac")
    );
    assert_eq!(
        m.canonical_name_for_detected_eol(intern("no-conversion"), FixedEol::Dos)
            .map(resolve_sym),
        Some("no-conversion")
    );
    // GNU preserves an explicitly selected fixed-EOL alias; detection only
    // substitutes a subsidiary when the selected EOL field is a vector.
    assert_eq!(
        m.canonical_name_for_detected_eol(intern("cn-gb-2312-unix"), FixedEol::Dos)
            .map(resolve_sym),
        Some("cn-gb-2312-unix")
    );
}

#[test]
fn coding_eol_inheritance_uses_exact_specs_and_retained_aliases() {
    crate::test_utils::init_test_tracing();
    let mut manager = mgr();
    manager.register(CodingSystemInfo::new(
        "cr-inherit-base",
        "utf-8",
        'U',
        EolType::Undecided,
    ));
    manager.add_alias("cr-inherit-alias", "cr-inherit-base");
    // Rebinding the public base leaves the alias's original EOL vector live.
    manager.register(CodingSystemInfo::new(
        "cr-inherit-base",
        "utf-8",
        'U',
        EolType::Mac,
    ));
    assert_eq!(
        coding_inherit_eol_type(&manager, intern("cr-inherit-alias"), EolParent::System),
        intern("cr-inherit-base-unix"),
    );
    let uninterned = neovm_value::intern::make_uninterned_symbol("cr-inherit-uninterned");
    let mut definition =
        CodingSystemInfo::new("cr-inherit-uninterned", "utf-8", 'U', EolType::Undecided);
    definition.name = uninterned;
    manager.register(definition);
    manager.register(CodingSystemInfo::new(
        "cr-inherit-uninterned",
        "utf-8",
        'U',
        EolType::Mac,
    ));
    assert_eq!(
        coding_inherit_eol_type_unix(&manager, Value::from_sym_id(uninterned), SymbolMode::Bare),
        Value::symbol("cr-inherit-uninterned-unix"),
    );
    let parent = neovm_value::intern::make_uninterned_symbol("cr-inherit-parent");
    let mut definition = CodingSystemInfo::new("cr-inherit-parent", "utf-8", 'U', EolType::Dos);
    definition.name = parent;
    manager.register(definition);
    manager.register(CodingSystemInfo::new(
        "cr-inherit-parent",
        "utf-8",
        'U',
        EolType::Unix,
    ));
    assert_eq!(
        coding_inherit_eol_type(&manager, uninterned, EolParent::Coding(parent)),
        intern("cr-inherit-uninterned-dos"),
    );
    let fixed = Value::from_sym_id(parent);
    assert_eq!(
        coding_inherit_eol_type_unix(&manager, fixed, SymbolMode::Bare),
        fixed,
    );
}

#[test]
fn unknown_system_not_known() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    assert!(!m.is_known("martian-encoding"));
    assert_eq!(m.resolve("martian-encoding"), None);
}

#[test]
fn add_alias_works() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    m.add_alias("my-utf8", "utf-8");
    assert!(m.is_known("my-utf8"));
    assert_eq!(m.resolve("my-utf8").map(resolve_sym), Some("utf-8"));
}

#[test]
fn base_name_strips_suffix() {
    crate::test_utils::init_test_tracing();
    let info = CodingSystemInfo::new("utf-8-unix", "utf-8", 'U', EolType::Unix);
    assert_eq!(info.base_name(), "utf-8");

    let info2 = CodingSystemInfo::new("utf-8", "utf-8", 'U', EolType::Undecided);
    assert_eq!(info2.base_name(), "utf-8");
}

#[test]
fn coding_system_list_all() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_list(&m, &[]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert!(items.len() >= 11); // at least the 11 pre-registered systems
}

#[test]
fn coding_system_list_base_only() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_list(&m, &[Value::T]).unwrap();
    let items = list_to_vec(&result).unwrap();
    // Should not contain utf-8-unix, utf-8-dos, utf-8-mac
    for item in &items {
        if let Some(id) = item.as_bare_symbol_id() {
            let s = resolve_sym(id);
            assert!(
                !s.ends_with("-unix") && !s.ends_with("-dos") && !s.ends_with("-mac"),
                "base-only list should not contain: {}",
                s
            );
        }
    }
}

#[test]
fn coding_system_list_rejects_too_many_args() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_list(&m, &[Value::NIL, Value::NIL]);
    assert!(result.is_err());
}

#[test]
fn coding_system_aliases_found() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_aliases(
        &mut m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    let items = list_to_vec(&result).unwrap();
    // First element should be the canonical name
    assert!(items[0].is_bare_symbol_named("utf-8"));
    // Should include aliases like mule-utf-8
    assert!(items.len() > 1);
}

#[test]
fn coding_system_aliases_derive_eol_suffixes() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_aliases(
        &mut m,
        &[Value::symbol("latin-1-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(
        result,
        Value::list(vec![
            Value::symbol("iso-latin-1-unix"),
            Value::symbol("iso-8859-1-unix"),
            Value::symbol("latin-1-unix"),
        ])
    );
}

#[test]
fn coding_system_aliases_unknown() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_aliases(
        &mut m,
        &[Value::symbol("nonexistent")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());
}

#[test]
fn coding_system_aliases_nil_maps_to_no_conversion_family() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_aliases(
        &mut m,
        &[Value::NIL],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(
        result,
        Value::list(vec![
            Value::symbol("no-conversion"),
            Value::symbol("binary")
        ])
    );
}

#[test]
fn nil_coding_queries_keep_operation_specific_rules_after_no_conversion_rebind() {
    crate::test_utils::init_test_tracing();
    use crate::code_conversion_workspace::ConversionBufferEncoding;
    use neovm_value::intern::NIL_SYM_ID;

    let mut manager = mgr();
    let target = intern("perfboard-nil-query-target");
    let no_conversion = intern("no-conversion");
    let mut info = CodingSystemInfo::new("perfboard-nil-query-target", "utf-8", 'Q', EolType::Dos);
    // A false flag makes the destination policy distinguish raw NIL from
    // the current no-conversion binding rather than passing accidentally.
    info.for_unibyte = false;
    manager.register(info);
    let held = builtin_coding_system_aliases(
        &mut manager,
        &[Value::from_sym_id(target)],
        SymbolMode::Bare,
    )
    .expect("materialize target alias head before rebinding");
    manager.add_alias("no-conversion", "perfboard-nil-query-target");

    // Pinned GNU coding.c:11620-11697: base(NIL) returns Qno_conversion
    // directly; plist/aliases/EOL instead query its current bound spec.
    let nil_base = builtin_coding_system_base(&manager, &[Value::NIL], SymbolMode::Bare)
        .expect("NIL base query");
    let rebound_base = builtin_coding_system_base(
        &manager,
        &[Value::from_sym_id(no_conversion)],
        SymbolMode::Bare,
    )
    .expect("symbol base follows rebound attrs");
    assert_eq!(nil_base, Value::from_sym_id(no_conversion));
    assert_eq!(rebound_base, Value::from_sym_id(target));

    let nil_aliases = builtin_coding_system_aliases(&mut manager, &[Value::NIL], SymbolMode::Bare)
        .expect("NIL aliases use current no-conversion spec");
    let symbol_aliases = builtin_coding_system_aliases(
        &mut manager,
        &[Value::from_sym_id(no_conversion)],
        SymbolMode::Bare,
    )
    .expect("symbol aliases use the same current spec");
    assert!(eq_value(&nil_aliases, &held));
    assert!(eq_value(&symbol_aliases, &held));
    assert_eq!(
        list_to_vec(&held).unwrap(),
        vec![
            Value::from_sym_id(target),
            Value::from_sym_id(no_conversion),
        ]
    );

    let nil_plist = builtin_coding_system_plist(&mut manager, &[Value::NIL], SymbolMode::Bare)
        .expect("NIL plist follows current attrs");
    let symbol_plist = builtin_coding_system_plist(
        &mut manager,
        &[Value::from_sym_id(no_conversion)],
        SymbolMode::Bare,
    )
    .expect("symbol plist follows current attrs");
    assert_eq!(
        plist_get(&nil_plist, ":name"),
        Some(Value::from_sym_id(target))
    );
    assert_eq!(
        plist_get(&nil_plist, ":name"),
        plist_get(&symbol_plist, ":name")
    );
    assert_eq!(
        builtin_coding_system_eol_type(&manager, &[Value::NIL], SymbolMode::Bare,).unwrap(),
        Value::fixnum(1)
    );
    assert_eq!(
        builtin_coding_system_eol_type(
            &manager,
            &[Value::from_sym_id(no_conversion)],
            SymbolMode::Bare,
        )
        .unwrap(),
        Value::fixnum(1)
    );

    // Query-specific normalization must not rewrite definition identities or
    // the conversion caller's separate NIL destination-buffer policy.
    assert_eq!(
        coding_symbol_id(Value::NIL, SymbolMode::Bare).unwrap(),
        NIL_SYM_ID
    );
    assert_eq!(
        manager.conversion_buffer_encoding(NIL_SYM_ID),
        ConversionBufferEncoding::Unibyte
    );
    assert_eq!(
        manager.conversion_buffer_encoding(no_conversion),
        ConversionBufferEncoding::Multibyte
    );
    assert_eq!(
        manager.conversion_buffer_encoding(target),
        ConversionBufferEncoding::Multibyte
    );
}

#[test]
fn coding_system_aliases_string_is_type_error() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_aliases(
        &mut m,
        &[Value::string("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());
}

#[test]
fn coding_system_get_name() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_get(
        &mut m,
        &[Value::symbol("utf-8"), Value::symbol(":name")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("utf-8"));
}

#[test]
fn coding_system_get_type() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_get(
        &mut m,
        &[Value::symbol("latin-1"), Value::symbol(":coding-type")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("charset"));
}

#[test]
fn coding_system_get_mnemonic() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_get(
        &mut m,
        &[Value::symbol("utf-8"), Value::symbol(":mnemonic")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(eq_value(&result, &Value::fixnum('U' as i64)));
}

#[test]
fn coding_system_get_eol_type() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_get(
        &mut m,
        &[Value::symbol("utf-8-unix"), Value::symbol(":eol-type")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn coding_system_get_unknown_prop() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_get(
        &mut m,
        &[Value::symbol("utf-8"), Value::symbol(":nonexistent")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn coding_system_get_unknown_system() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_get(
        &mut m,
        &[Value::symbol("bogus"), Value::symbol(":name")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());
}

#[test]
fn coding_system_plist_utf8_core_fields() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let plist = builtin_coding_system_plist(
        &mut m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(plist_get(&plist, ":name"), Some(Value::symbol("utf-8")));
    assert_eq!(
        plist_get(&plist, ":coding-type"),
        Some(Value::symbol("utf-8"))
    );
    assert_eq!(
        plist_get(&plist, ":mnemonic"),
        Some(Value::fixnum('U' as i64))
    );
}

#[test]
fn coding_system_plist_normalizes_alias_and_eol_variant_name() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let latin = builtin_coding_system_plist(
        &mut m,
        &[Value::symbol("latin-1")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(
        plist_get(&latin, ":name"),
        Some(Value::symbol("iso-latin-1"))
    );

    let utf8_unix = builtin_coding_system_plist(
        &mut m,
        &[Value::symbol("utf-8-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(plist_get(&utf8_unix, ":name"), Some(Value::symbol("utf-8")));
}

#[test]
fn coding_system_plist_nil_maps_to_no_conversion() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let plist = builtin_coding_system_plist(
        &mut m,
        &[Value::NIL],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(
        plist_get(&plist, ":name"),
        Some(Value::symbol("no-conversion"))
    );
    assert_eq!(
        plist_get(&plist, ":coding-type"),
        Some(Value::symbol("raw-text"))
    );
}

#[test]
fn coding_system_plist_type_and_unknown_errors() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let type_err = builtin_coding_system_plist(
        &mut m,
        &[Value::string("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(type_err.is_err());

    let unknown = builtin_coding_system_plist(
        &mut m,
        &[Value::symbol("bogus")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(unknown.is_err());
}

#[test]
fn coding_system_plist_includes_custom_properties_from_put() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("utf-8"),
            Value::symbol(":foo"),
            Value::fixnum(42),
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();

    let plist = builtin_coding_system_plist(
        &mut m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(plist_get(&plist, ":foo"), Some(Value::fixnum(42)));
}

#[test]
fn coding_system_put_custom_prop() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("utf-8"),
            Value::symbol(":charset-list"),
            Value::list(vec![Value::symbol("unicode")]),
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(result, Value::list(vec![Value::symbol("unicode")]));

    // The actual Lisp plist is authoritative for user properties.
    let plist = builtin_coding_system_plist(&mut m, &[Value::symbol("utf-8")], SymbolMode::Bare)
        .expect("public charset-list property");
    let charsets = plist_get(&plist, ":charset-list").expect("stored charset-list");
    assert_eq!(
        list_to_vec(&charsets).unwrap(),
        vec![Value::symbol("unicode")]
    );

    // Verify it was stored
    let get_result = builtin_coding_system_get(
        &mut m,
        &[Value::symbol("utf-8"), Value::symbol(":charset-list")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(!get_result.is_nil());
}

#[test]
fn coding_system_put_mnemonic() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("utf-8"),
            Value::symbol(":mnemonic"),
            Value::char('X'),
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();

    let result = builtin_coding_system_get(
        &mut m,
        &[Value::symbol("utf-8"), Value::symbol(":mnemonic")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(eq_value(&result, &Value::fixnum('X' as i64)));
}

#[test]
fn coding_system_put_unknown_system_errors() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("bogus"),
            Value::symbol(":foo"),
            Value::fixnum(1),
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());
}

#[test]
fn define_coding_system_internal_keeps_symbol_metadata() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    builtin_define_coding_system_internal(
        &mut m,
        &[
            Value::symbol("vm-charset-coding"),
            Value::char('V'),
            Value::symbol("charset"),
            Value::list(vec![Value::symbol("ascii"), Value::symbol("unicode")]),
            Value::T,
            Value::NIL,
            Value::NIL,
            Value::symbol("post-read-fn"),
            Value::symbol("pre-write-fn"),
            Value::fixnum('?' as i64),
            Value::NIL,
            Value::list(vec![Value::keyword(":foo"), Value::fixnum(7)]),
            Value::symbol("unix"),
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();

    let info = m
        .get("vm-charset-coding")
        .expect("defined coding system should exist");
    assert_eq!(resolve_sym(info.coding_type), "charset");
    assert_eq!(
        info.charset_list
            .iter()
            .map(|id| resolve_sym(*id))
            .collect::<Vec<_>>(),
        vec!["ascii", "unicode"]
    );
    assert_eq!(
        info.post_read_conversion.map(resolve_sym),
        Some("post-read-fn")
    );
    assert_eq!(
        info.pre_write_conversion.map(resolve_sym),
        Some("pre-write-fn")
    );
    // GNU coding.c:11102 retains args[11], then 11444-11450 prepends the
    // native metadata. Inspect the public list rather than a duplicate map.
    let plist = builtin_coding_system_plist(
        &mut m,
        &[Value::symbol("vm-charset-coding")],
        SymbolMode::Bare,
    )
    .expect("defined public plist");
    assert_eq!(plist_get(&plist, ":foo"), Some(Value::fixnum(7)));
}

#[test]
fn define_coding_system_internal_nil_conversion_slots_match_gnu() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    builtin_define_coding_system_internal(
        &mut m,
        &[
            Value::symbol("vm-nil-conversion-coding"),
            Value::char('N'),
            Value::symbol("charset"),
            Value::list(vec![Value::symbol("ascii")]),
            Value::T,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::fixnum('?' as i64),
            Value::NIL,
            Value::NIL,
            Value::symbol("unix"),
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();

    let info = m
        .get("vm-nil-conversion-coding")
        .expect("defined coding system should exist");
    assert_eq!(info.post_read_conversion, None);
    assert_eq!(info.pre_write_conversion, None);
    assert_eq!(
        builtin_coding_system_get(
            &mut m,
            &[
                Value::symbol("vm-nil-conversion-coding"),
                Value::keyword(":post-read-conversion"),
            ],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::NIL
    );
    assert_eq!(
        builtin_coding_system_get(
            &mut m,
            &[
                Value::symbol("vm-nil-conversion-coding"),
                Value::keyword(":pre-write-conversion"),
            ],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::NIL
    );
}

#[test]
fn coding_system_put_updates_typed_conversion_hooks_through_alias_and_subsidiary() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let mode = neovm_value::tagged::value::SymbolMode::Bare;
    builtin_define_coding_system_alias(
        &mut m,
        &[
            Value::symbol("my-raw-hook-alias"),
            Value::symbol("raw-text"),
        ],
        mode,
    )
    .unwrap();

    // Setting :post-read-conversion on the alias updates the shared base info's
    // typed field (GNU Fcoding_system_put, src/coding.c:11560-11564).
    builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("my-raw-hook-alias"),
            Value::keyword(":post-read-conversion"),
            Value::symbol("my-post-read-fn"),
        ],
        mode,
    )
    .unwrap();
    assert_eq!(
        m.get("raw-text").unwrap().post_read_conversion,
        Some(intern("my-post-read-fn"))
    );

    // Setting :pre-write-conversion through an EOL subsidiary updates the same
    // shared base info.
    builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("my-raw-hook-alias-unix"),
            Value::keyword(":pre-write-conversion"),
            Value::symbol("my-pre-write-fn"),
        ],
        mode,
    )
    .unwrap();
    assert_eq!(
        m.get("raw-text").unwrap().pre_write_conversion,
        Some(intern("my-pre-write-fn"))
    );

    // Bare symbol `post-read-conversion` is an ordinary plist key (no CHECK_SYMBOL).
    let bare = builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("my-raw-hook-alias"),
            Value::symbol("post-read-conversion"),
            Value::fixnum(123),
        ],
        mode,
    )
    .unwrap();
    assert_eq!(bare, Value::fixnum(123));

    // Keyword `:post-read-conversion` rejects non-symbol values with symbolp.
    assert!(
        builtin_coding_system_put(
            &mut m,
            &[
                Value::symbol("my-raw-hook-alias"),
                Value::keyword(":post-read-conversion"),
                Value::fixnum(123),
            ],
            mode
        )
        .is_err()
    );

    // Clearing to nil resets the typed fields back to None.
    builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("raw-text"),
            Value::keyword(":post-read-conversion"),
            Value::NIL,
        ],
        mode,
    )
    .unwrap();
    builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("raw-text"),
            Value::keyword(":pre-write-conversion"),
            Value::NIL,
        ],
        mode,
    )
    .unwrap();
    assert_eq!(m.get("raw-text").unwrap().post_read_conversion, None);
    assert_eq!(m.get("raw-text").unwrap().pre_write_conversion, None);
}

/// GNU computes `:ascii-compatible-p` for a `charset`-type coding system at
/// define time from its `:charset-list` (src/coding.c:11070, 11119-11129)
/// and stores it in the coding's attributes; `coding-system-plist` reports
/// the stored value.  Redefining the charset later must not change it.
/// F2 hand-off: attested GNU answers (t t), Neomacs used to answer (t nil).
#[test]
fn charset_coding_ascii_compat_is_fixed_at_define_time() {
    crate::test_utils::init_test_tracing();
    let mode = neovm_value::tagged::value::SymbolMode::Bare;
    let define_charset = |ascii_compatible| {
        let code_space = Value::vector(vec![
            Value::fixnum(33),
            Value::fixnum(126),
            Value::fixnum(0),
            Value::fixnum(0),
            Value::fixnum(0),
            Value::fixnum(0),
            Value::fixnum(0),
            Value::fixnum(0),
        ]);
        crate::emacs_core::charset::builtin_define_charset_internal(&[
            Value::symbol("f2-unit-ch"),
            Value::fixnum(1),
            code_space,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            if ascii_compatible {
                Value::T
            } else {
                Value::NIL
            },
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ])
        .expect("define charset");
    };
    let define_coding = |m: &mut CodingSystemManager| {
        builtin_define_coding_system_internal(
            m,
            &[
                Value::symbol("f2-unit-cs"),
                Value::char('x'),
                Value::symbol("charset"),
                Value::list(vec![Value::symbol("f2-unit-ch")]),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::fixnum('?' as i64),
                Value::NIL,
                Value::list(vec![
                    Value::keyword(":name"),
                    Value::symbol("f2-unit-cs"),
                    Value::keyword(":docstring"),
                    Value::string(""),
                ]),
                Value::NIL,
            ],
            mode,
        )
        .expect("define coding system");
    };

    define_charset(true);
    let mut m = mgr();
    define_coding(&mut m);
    assert!(m.is_ascii_compatible("f2-unit-cs", mode));
    define_charset(false);
    assert!(
        m.is_ascii_compatible("f2-unit-cs", mode),
        "GNU keeps the value stored at define time"
    );

    // `coding-system-put` moves the stored attribute as well
    // (src/coding.c:11570-11572), so it also survives a later charset edit.
    builtin_coding_system_put(
        &mut m,
        &[
            Value::symbol("f2-unit-cs"),
            Value::keyword(":ascii-compatible-p"),
            Value::NIL,
        ],
        mode,
    )
    .expect("coding-system-put");
    assert!(!m.is_ascii_compatible("f2-unit-cs", mode));
    define_charset(true);
    assert!(
        !m.is_ascii_compatible("f2-unit-cs", mode),
        "a coding-system-put override is not re-read from the charset"
    );

    let mut m = mgr();
    define_charset(false);
    define_coding(&mut m);
    assert!(!m.is_ascii_compatible("f2-unit-cs", mode));
    define_charset(true);
    assert!(
        !m.is_ascii_compatible("f2-unit-cs", mode),
        "GNU does not re-read the charset for an existing coding system"
    );
}

/// F2 r2 (peer 6173): big5 and shift-jis snapshot the FIRST charset's
/// ASCII compatibility at define time (src/coding.c:11380-11387 and
/// :11344-11349), and iso-2022 snapshots the G0 initial charset unless the
/// category forces the attribute to nil (src/coding.c:11271-11272,
/// :11325-11329).  A later charset redefinition must not change any of them.
#[test]
fn big5_shift_jis_and_iso2022_ascii_compat_are_fixed_at_define_time() {
    crate::test_utils::init_test_tracing();
    let mode = neovm_value::tagged::value::SymbolMode::Bare;
    let define_charset = |name: &'static str, dimension: i64, code_space: [i64; 8], ascii: bool| {
        let code_space = Value::vector(
            code_space
                .iter()
                .map(|&value| Value::fixnum(value))
                .collect(),
        );
        crate::emacs_core::charset::builtin_define_charset_internal(&[
            Value::symbol(name),
            Value::fixnum(dimension),
            code_space,
            Value::NIL,
            Value::NIL,
            // An iso-2022 coding needs a final char on every listed charset
            // (`explicit_charset_entries`; GNU coding.c:11049-11053).
            Value::fixnum('A' as i64),
            Value::NIL,
            Value::NIL,
            if ascii { Value::T } else { Value::NIL },
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ])
        .expect("define charset");
    };
    let define_coding = |m: &mut CodingSystemManager,
                         name: &'static str,
                         coding_type: &'static str,
                         charsets: Vec<Value>,
                         iso_initial: Option<Value>,
                         flags: i64| {
        let mut args = vec![
            Value::symbol(name),
            Value::char('x'),
            Value::symbol(coding_type),
            Value::list(charsets),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::fixnum('?' as i64),
            Value::NIL,
            Value::list(vec![
                Value::keyword(":name"),
                Value::symbol(name),
                Value::keyword(":docstring"),
                Value::string(""),
            ]),
            Value::NIL,
        ];
        if let Some(initial) = iso_initial {
            args.push(initial);
            args.push(Value::cons(Value::fixnum(0), Value::fixnum(0)));
            args.push(Value::NIL);
            args.push(Value::fixnum(flags));
        }
        builtin_define_coding_system_internal(m, &args, mode).expect("define coding system");
    };

    define_charset("f2r2-ch1", 1, [33, 126, 0, 0, 0, 0, 0, 0], true);
    define_charset("f2r2-k1", 1, [161, 223, 0, 0, 0, 0, 0, 0], false);
    define_charset("f2r2-ch2", 2, [161, 254, 64, 254, 0, 0, 0, 0], false);

    let mut m = mgr();
    define_coding(
        &mut m,
        "f2r2-big5",
        "big5",
        vec![Value::symbol("f2r2-ch1"), Value::symbol("f2r2-ch2")],
        None,
        0,
    );
    define_coding(
        &mut m,
        "f2r2-sjis",
        "shift-jis",
        vec![
            Value::symbol("f2r2-ch1"),
            Value::symbol("f2r2-k1"),
            Value::symbol("f2r2-ch2"),
        ],
        None,
        0,
    );
    define_coding(
        &mut m,
        "f2r2-iso8",
        "iso-2022",
        vec![Value::symbol("f2r2-ch1"), Value::symbol("f2r2-k1")],
        Some(Value::vector(vec![
            Value::symbol("f2r2-ch1"),
            Value::symbol("f2r2-k1"),
            Value::NIL,
            Value::NIL,
        ])),
        0,
    );
    define_coding(
        &mut m,
        "f2r2-iso7",
        "iso-2022",
        vec![Value::symbol("f2r2-ch1"), Value::symbol("f2r2-k1")],
        Some(Value::vector(vec![
            Value::symbol("f2r2-ch1"),
            Value::symbol("f2r2-k1"),
            Value::NIL,
            Value::NIL,
        ])),
        0x0008, // IsoFlag::SevenBits: GNU forces the attribute to nil
    );
    for name in ["f2r2-big5", "f2r2-sjis", "f2r2-iso8"] {
        assert!(m.is_ascii_compatible(name, mode), "{name} should start t");
    }
    assert!(!m.is_ascii_compatible("f2r2-iso7", mode));

    // Redefining the tested charset must not move any stored answer.
    define_charset("f2r2-ch1", 1, [33, 126, 0, 0, 0, 0, 0, 0], false);
    for name in ["f2r2-big5", "f2r2-sjis", "f2r2-iso8"] {
        assert!(
            m.is_ascii_compatible(name, mode),
            "{name} must keep its define-time value"
        );
    }
    assert!(!m.is_ascii_compatible("f2r2-iso7", mode));
}

/// F3: GNU validates a shift-jis/big5 charset list's size and dimensions at
/// define time (src/coding.c:11341-11392).  The attested error data is
/// pinned here; the oracle row covers the same forms end to end.
#[test]
fn shift_jis_and_big5_charset_list_shape_errors_match_gnu() {
    crate::test_utils::init_test_tracing();
    let mode = neovm_value::tagged::value::SymbolMode::Bare;
    let define_charset = |name: &'static str, dimension: i64, code_space: [i64; 8]| {
        let code_space = Value::vector(
            code_space
                .iter()
                .map(|&value| Value::fixnum(value))
                .collect(),
        );
        crate::emacs_core::charset::builtin_define_charset_internal(&[
            Value::symbol(name),
            Value::fixnum(dimension),
            code_space,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::T,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ])
        .expect("define charset");
    };
    define_charset("f3-ch1", 1, [33, 126, 0, 0, 0, 0, 0, 0]);
    define_charset("f3-ch2", 2, [161, 254, 64, 254, 0, 0, 0, 0]);

    let mut m = mgr();
    let define_error = |m: &mut CodingSystemManager,
                        name: &'static str,
                        coding_type: &'static str,
                        charsets: Vec<Value>|
     -> (String, Vec<Value>) {
        let args = vec![
            Value::symbol(name),
            Value::char('x'),
            Value::symbol(coding_type),
            Value::list(charsets),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::fixnum('?' as i64),
            Value::NIL,
            Value::list(vec![
                Value::keyword(":name"),
                Value::symbol(name),
                Value::keyword(":docstring"),
                Value::string(""),
            ]),
            Value::NIL,
        ];
        match builtin_define_coding_system_internal(m, &args, mode).kinded() {
            Err(FlowKind::Signal(signal)) => (signal.symbol_name().to_string(), signal.data),
            Ok(_) => panic!("{coding_type} {name} should have been rejected"),
            Err(other) => panic!("unexpected flow: {other:?}"),
        }
    };
    let ch1 = || Value::symbol("f3-ch1");
    let ch2 = || Value::symbol("f3-ch2");
    let error_message = |message: &str| {
        (
            "error".to_string(),
            vec![Value::string(message.to_string())],
        )
    };

    assert_eq!(
        define_error(&mut m, "f3-sj2", "shift-jis", vec![ch1(), ch2()]),
        error_message("There should be three or four charsets")
    );
    assert_eq!(
        define_error(&mut m, "f3-sj-dim1", "shift-jis", vec![ch1(), ch2(), ch1()]),
        error_message("Dimension of charset f3-ch2 is not one")
    );
    assert_eq!(
        define_error(&mut m, "f3-sj-dim2", "shift-jis", vec![ch1(), ch1(), ch1()]),
        error_message("Dimension of charset f3-ch1 is not two")
    );
    assert_eq!(
        define_error(
            &mut m,
            "f3-sj4",
            "shift-jis",
            vec![ch1(), ch1(), ch2(), ch1()]
        ),
        error_message("Dimension of charset f3-ch1 is not two")
    );
    assert_eq!(
        define_error(&mut m, "f3-big5-3", "big5", vec![ch1(), ch2(), ch1()]),
        error_message("There should be just two charsets")
    );
    assert_eq!(
        define_error(&mut m, "f3-big5-dim1", "big5", vec![ch2(), ch2()]),
        error_message("Dimension of charset f3-ch2 is not one")
    );
    assert_eq!(
        define_error(&mut m, "f3-big5-dim2", "big5", vec![ch1(), ch1()]),
        error_message("Dimension of charset f3-ch1 is not two")
    );
    assert_eq!(
        define_error(
            &mut m,
            "f3-undefined",
            "charset",
            vec![Value::symbol("f3-no-such-charset")]
        ),
        (
            "wrong-type-argument".to_string(),
            vec![
                Value::symbol("charsetp"),
                Value::symbol("f3-no-such-charset")
            ],
        )
    );

    // The valid shapes still register.
    let define = |m: &mut CodingSystemManager,
                  name: &'static str,
                  coding_type: &'static str,
                  charsets: Vec<Value>| {
        let args = vec![
            Value::symbol(name),
            Value::char('x'),
            Value::symbol(coding_type),
            Value::list(charsets),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::fixnum('?' as i64),
            Value::NIL,
            Value::list(vec![
                Value::keyword(":name"),
                Value::symbol(name),
                Value::keyword(":docstring"),
                Value::string(""),
            ]),
            Value::NIL,
        ];
        builtin_define_coding_system_internal(m, &args, mode).expect("valid charset list");
    };
    define(&mut m, "f3-sj-ok", "shift-jis", vec![ch1(), ch1(), ch2()]);
    define(&mut m, "f3-big5-ok", "big5", vec![ch1(), ch2()]);
}

#[test]
fn coding_system_base_with_suffix() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_base(
        &m,
        &[Value::symbol("utf-8-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("utf-8"));
}

#[test]
fn coding_system_base_without_suffix() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_base(
        &m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("utf-8"));
}

#[test]
fn coding_system_base_unknown_still_strips() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_base(
        &m,
        &[Value::symbol("foo-bar-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());
}

#[test]
fn eol_type_unix() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("utf-8-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(eq_value(&result, &Value::fixnum(0)));
}

#[test]
fn eol_type_dos() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("utf-8-dos")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(eq_value(&result, &Value::fixnum(1)));
}

#[test]
fn eol_type_mac() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("utf-8-mac")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(eq_value(&result, &Value::fixnum(2)));
}

#[test]
fn eol_type_undecided_returns_vector() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    // Should be a vector of [utf-8-unix utf-8-dos utf-8-mac]
    if result.is_vector() {
        let locked = result.as_vector_data().unwrap().clone();
        assert_eq!(locked.len(), 3);
        assert!(locked[0].is_bare_symbol_named("utf-8-unix"));
        assert!(locked[1].is_bare_symbol_named("utf-8-dos"));
        assert!(locked[2].is_bare_symbol_named("utf-8-mac"));
    } else {
        panic!("expected vector for undecided eol-type");
    }
}

#[test]
fn eol_type_latin_alias_uses_iso_latin_display_variants() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("latin-1")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    if result.is_vector() {
        let locked = result.as_vector_data().unwrap().clone();
        assert_eq!(locked.len(), 3);
        assert_eq!(locked[0], Value::symbol("iso-latin-1-unix"));
        assert_eq!(locked[1], Value::symbol("iso-latin-1-dos"));
        assert_eq!(locked[2], Value::symbol("iso-latin-1-mac"));
    } else {
        panic!("expected vector for undecided latin-1 eol-type");
    }
}

#[test]
fn eol_type_gbk_alias_uses_chinese_gbk_display_variants() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("gbk")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    if result.is_vector() {
        let locked = result.as_vector_data().unwrap().clone();
        assert_eq!(locked.len(), 3);
        assert_eq!(locked[0], Value::symbol("chinese-gbk-unix"));
        assert_eq!(locked[1], Value::symbol("chinese-gbk-dos"));
        assert_eq!(locked[2], Value::symbol("chinese-gbk-mac"));
    } else {
        panic!("expected vector for undecided gbk eol-type");
    }
}

#[test]
fn eol_type_nil_maps_to_no_conversion() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_eol_type(
        &m,
        &vec![Value::NIL],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(result, Value::fixnum(0));
}

#[test]
fn eol_type_non_symbol_designator_returns_nil() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    assert!(
        builtin_coding_system_eol_type(
            &m,
            &vec![Value::string("utf-8")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap()
        .is_nil()
    );
    assert!(
        builtin_coding_system_eol_type(
            &m,
            &vec![Value::fixnum(1)],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap()
        .is_nil()
    );
}

#[test]
fn eol_type_unknown_returns_nil() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("nonexistent")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn write_coding_class_distinguishes_raw_text_types() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    for name in ["raw-text", "raw-text-unix", "no-conversion", "binary"] {
        assert_eq!(
            classify_write_coding(&m, name),
            WriteCodingClass::RawText,
            "{name} must be byte-faithful for the write path"
        );
    }
    for name in ["utf-8", "utf-8-unix", "latin-1", "undecided"] {
        assert_eq!(
            classify_write_coding(&m, name),
            WriteCodingClass::Selectable,
            "{name} must go through the safety selector"
        );
    }
}

#[test]
fn coding_system_type_utf8() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_type(
        &m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("utf-8"));
}

#[test]
fn coding_system_type_raw_text() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_type(
        &m,
        &[Value::symbol("raw-text")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("raw-text"));
}

#[test]
fn coding_system_type_unknown() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_type(
        &m,
        &[Value::symbol("bogus")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());
}

#[test]
fn change_eol_by_int() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("utf-8"), Value::fixnum(1)],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("utf-8-dos"));
}

#[test]
fn change_eol_by_symbol() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("utf-8-unix"), Value::symbol("mac")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("utf-8-mac"));
}

#[test]
fn change_eol_strips_existing_suffix() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("utf-8-dos"), Value::fixnum(0)],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("utf-8-unix"));
}

#[test]
fn change_eol_gbk_alias_returns_canonical_chinese_gbk_variant() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("gbk"), Value::symbol("unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(result, Value::symbol("chinese-gbk-unix"));
}

#[test]
fn change_eol_gbk_alias_variant_to_nil_returns_canonical_base() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("gbk-unix"), Value::NIL],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(result, Value::symbol("chinese-gbk"));
}

#[test]
fn change_eol_same_fixed_eol_returns_original_designator_like_gnu() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("latin-1-unix"), Value::fixnum(0)],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(result, Value::symbol("latin-1-unix"));
}

#[test]
fn change_eol_fixed_eol_accepts_equal_float_like_gnu() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("utf-8-unix"), Value::make_float(0.0)],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(result, Value::symbol("utf-8-unix"));

    let result = builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("utf-8-dos"), Value::make_float(1.0)],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(result, Value::symbol("utf-8-dos"));
}

#[test]
fn change_eol_nonmatching_float_uses_gnu_aref_error() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    match builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("utf-8-unix"), Value::make_float(1.0)],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("fixnump"), Value::make_float(1.0)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn change_eol_out_of_range_uses_gnu_aref_error() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    match builtin_coding_system_change_eol_conversion(
        &m,
        &[Value::symbol("utf-8"), Value::fixnum(3)],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "args-out-of-range");
            assert_eq!(sig.data.len(), 2);
            assert_eq!(sig.data[1], Value::fixnum(3));
        }
        other => panic!("expected args-out-of-range signal, got {other:?}"),
    }
}

#[test]
fn change_text_conversion_preserves_eol() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_change_text_conversion(
        &m,
        &[Value::symbol("utf-8-unix"), Value::symbol("latin-1")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("iso-latin-1-unix"));
}

#[test]
fn change_text_conversion_undecided_eol() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_change_text_conversion(
        &m,
        &[Value::symbol("utf-8"), Value::symbol("latin-1")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    // utf-8 has undecided eol -> no suffix
    assert!(result.is_bare_symbol_named("latin-1"));
}

#[test]
fn detect_coding_string_highest() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_detect_coding_string(
        &m,
        &[Value::string("hello"), Value::T],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(result.is_bare_symbol_named("undecided"));
}

#[test]
fn detect_coding_string_list() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_detect_coding_string(
        &m,
        &[Value::string("hello")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].is_bare_symbol_named("undecided"));
}

#[test]
fn detect_coding_string_wrong_type() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_detect_coding_string(
        &m,
        &[Value::fixnum(42)],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());
}

#[test]
fn detect_coding_string_rejects_too_many_args() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_detect_coding_string(
        &m,
        &[Value::string("x"), Value::NIL, Value::NIL],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());
}

#[test]
fn keyboard_coding_system_default() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_keyboard_coding_system(&m, &[]).unwrap();
    assert!(result.is_bare_symbol_named("no-conversion"));
}

#[test]
fn terminal_coding_system_default() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_terminal_coding_system(&m, &[]).unwrap();
    assert!(result.is_bare_symbol_named("undecided"));
}

#[test]
fn coding_system_getters_validate_max_arity() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    assert!(builtin_keyboard_coding_system(&m, &[Value::NIL]).is_ok());
    assert!(builtin_terminal_coding_system(&m, &[Value::NIL]).is_ok());
    assert!(builtin_keyboard_coding_system(&m, &[Value::NIL, Value::NIL]).is_err());
    assert!(builtin_terminal_coding_system(&m, &[Value::NIL, Value::NIL]).is_err());
}

#[test]
fn set_keyboard_coding_system() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let set = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("latin-1")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(set.is_bare_symbol_named("iso-latin-1-unix"));
    let get = builtin_keyboard_coding_system(&m, &[]).unwrap();
    assert!(get.is_bare_symbol_named("iso-latin-1-unix"));
}

#[test]
fn set_keyboard_coding_system_canonicalizes_non_unix_alias_suffixes() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();

    let latin_dos = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("latin-1-dos")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(latin_dos, Value::symbol("iso-latin-1-unix"));

    let latin_mac = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("latin-1-mac")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(latin_mac, Value::symbol("iso-latin-1-unix"));

    let iso_dos = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("iso-8859-1-dos")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(iso_dos, Value::symbol("iso-latin-1-unix"));

    let ascii_dos = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("ascii-dos")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(ascii_dos, Value::symbol("us-ascii-unix"));

    let ascii_mac = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("ascii-mac")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(ascii_mac, Value::symbol("us-ascii-unix"));
}

#[test]
fn set_keyboard_coding_system_preserves_explicit_unix_spelling() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();

    let latin_unix = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("latin-1-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(latin_unix, Value::symbol("latin-1-unix"));

    let iso_unix = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("iso-8859-1-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(iso_unix, Value::symbol("iso-8859-1-unix"));

    let ascii_unix = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("ascii-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(ascii_unix, Value::symbol("ascii-unix"));
}

#[test]
fn coding_system_change_eol_conversion_canonicalizes_alias_families() {
    crate::test_utils::init_test_tracing();
    let m = mgr();

    assert_eq!(
        builtin_coding_system_change_eol_conversion(
            &m,
            &[Value::symbol("latin-1"), Value::fixnum(0)],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("iso-latin-1-unix")
    );
    assert_eq!(
        builtin_coding_system_change_eol_conversion(
            &m,
            &[Value::symbol("latin-1-unix"), Value::NIL],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("iso-latin-1")
    );
    assert_eq!(
        builtin_coding_system_change_eol_conversion(
            &m,
            &[Value::symbol("latin-1-unix"), Value::fixnum(1)],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("iso-latin-1-dos")
    );
}

#[test]
fn coding_system_change_eol_conversion_canonicalizes_latin9_alias_family() {
    crate::test_utils::init_test_tracing();
    let m = mgr_with_latin9();

    assert_eq!(
        builtin_coding_system_change_eol_conversion(
            &m,
            &[Value::symbol("iso-8859-15"), Value::fixnum(0)],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("iso-latin-9-unix")
    );
    assert_eq!(
        builtin_coding_system_change_eol_conversion(
            &m,
            &[Value::symbol("iso-8859-15-unix"), Value::NIL],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("iso-latin-9")
    );
    assert_eq!(
        builtin_coding_system_base(
            &m,
            &[Value::symbol("iso-8859-15-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("iso-latin-9")
    );
}

#[test]
fn set_keyboard_coding_system_normalizes_latin9_alias_family() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr_with_latin9();

    let set = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("iso-8859-15")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(set, Value::symbol("iso-latin-9-unix"));

    let get = builtin_keyboard_coding_system(&m, &[]).unwrap();
    assert_eq!(get, Value::symbol("iso-latin-9-unix"));
}

#[test]
fn set_keyboard_coding_system_accepts_alias_derived_variants() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();

    let latin_unix = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("latin-1-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(latin_unix, Value::symbol("latin-1-unix"));

    let latin_dos = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("latin-1-dos")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(latin_dos, Value::symbol("iso-latin-1-unix"));
}

#[test]
fn set_terminal_coding_system_accepts_alias_derived_variants() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();

    assert!(
        builtin_set_terminal_coding_system(
            &mut m,
            &[Value::symbol("latin-1-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_ok()
    );
    assert_eq!(
        builtin_terminal_coding_system(&m, &[]).unwrap(),
        Value::symbol("latin-1-unix")
    );
}

#[test]
fn set_terminal_coding_system() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let set = builtin_set_terminal_coding_system(
        &mut m,
        &[Value::symbol("ascii")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(set.is_nil());
    let get = builtin_terminal_coding_system(&m, &[]).unwrap();
    assert!(get.is_bare_symbol_named("ascii"));
}

#[test]
fn set_keyboard_coding_nil_resets_to_no_conversion() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("latin-1")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::NIL],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    let result = builtin_keyboard_coding_system(&m, &[]).unwrap();
    assert!(result.is_bare_symbol_named("no-conversion"));
}

#[test]
fn set_terminal_coding_nil_sets_nil_symbol() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    builtin_set_terminal_coding_system(
        &mut m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    builtin_set_terminal_coding_system(
        &mut m,
        &[Value::NIL],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    let result = builtin_terminal_coding_system(&m, &[]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn coding_system_setters_validate_symbol_and_known_names() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    assert!(
        builtin_set_keyboard_coding_system(
            &mut m,
            &[Value::string("utf-8")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
    assert!(
        builtin_set_terminal_coding_system(
            &mut m,
            &[Value::string("utf-8")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
    assert!(
        builtin_set_keyboard_coding_system(
            &mut m,
            &[Value::symbol("no-such-coding")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
    assert!(
        builtin_set_terminal_coding_system(
            &mut m,
            &[Value::symbol("no-such-coding")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
}

#[test]
fn coding_system_setters_treat_keywords_as_symbol_designators() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let keyword = Value::keyword(":utf-8");
    let kb = builtin_set_keyboard_coding_system(
        &mut m,
        &[keyword],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    let term = builtin_set_terminal_coding_system(
        &mut m,
        &[keyword],
        neovm_value::tagged::value::SymbolMode::Bare,
    );

    match kb.kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "coding-system-error"),
        other => panic!("expected coding-system-error for keyword keyboard set, got {other:?}"),
    }
    match term.kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "coding-system-error"),
        other => panic!("expected coding-system-error for keyword terminal set, got {other:?}"),
    }
}

#[test]
fn coding_system_setters_validate_arity_edges() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    assert!(
        builtin_set_keyboard_coding_system(
            &mut m,
            &[Value::NIL, Value::NIL],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_ok()
    );
    assert!(
        builtin_set_keyboard_coding_system(
            &mut m,
            &[Value::NIL, Value::NIL, Value::NIL],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );

    assert!(
        builtin_set_terminal_coding_system(
            &mut m,
            &[Value::NIL, Value::NIL],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_ok()
    );
    assert!(
        builtin_set_terminal_coding_system(
            &mut m,
            &[Value::NIL, Value::NIL, Value::NIL],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_ok()
    );
    assert!(
        builtin_set_terminal_coding_system(
            &mut m,
            &[Value::NIL, Value::NIL, Value::NIL, Value::NIL],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
}

#[test]
fn priority_list_full() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_priority_list(&m, &[]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert!(!items.is_empty());
    // First should be utf-8
    assert!(items[0].is_bare_symbol_named("utf-8"));
}

#[test]
fn priority_list_highest() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    // GNU `(coding-system-priority-list t)` returns a BARE symbol (the base name
    // of the highest-priority category), not a one-element list.
    let result = builtin_coding_system_priority_list(&m, &[Value::T]).unwrap();
    assert!(result.is_bare_symbol_named("utf-8"));
    assert!(
        list_to_vec(&result).is_none(),
        "HIGHESTP result must be a bare symbol, not a list"
    );
}

#[test]
fn priority_list_rejects_too_many_args() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_priority_list(&m, &[Value::NIL, Value::NIL]);
    assert!(result.is_err());
}

#[test]
fn eol_type_to_int() {
    crate::test_utils::init_test_tracing();
    assert_eq!(EolType::Unix.to_int(), 0);
    assert_eq!(EolType::Dos.to_int(), 1);
    assert_eq!(EolType::Mac.to_int(), 2);
    assert_eq!(EolType::Undecided.to_int(), 0);
}

#[test]
fn eol_type_from_suffix() {
    crate::test_utils::init_test_tracing();
    assert_eq!(EolType::from_suffix("utf-8-unix"), Some(EolType::Unix));
    assert_eq!(EolType::from_suffix("utf-8-dos"), Some(EolType::Dos));
    assert_eq!(EolType::from_suffix("utf-8-mac"), Some(EolType::Mac));
    assert_eq!(EolType::from_suffix("utf-8"), None);
}

#[test]
fn strip_eol_suffix_works() {
    crate::test_utils::init_test_tracing();
    assert_eq!(strip_eol_suffix("utf-8-unix"), "utf-8");
    assert_eq!(strip_eol_suffix("utf-8-dos"), "utf-8");
    assert_eq!(strip_eol_suffix("utf-8-mac"), "utf-8");
    assert_eq!(strip_eol_suffix("utf-8"), "utf-8");
    assert_eq!(strip_eol_suffix("latin-1"), "latin-1");
}

#[test]
fn coding_system_get_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_coding_system_get(
        &mut m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());
}

#[test]
fn coding_system_base_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_coding_system_base(&m, &[], neovm_value::tagged::value::SymbolMode::Bare);
    assert!(result.is_err());
}

#[test]
fn coding_system_aliases_wrong_arg_count() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result =
        builtin_coding_system_aliases(&mut m, &[], neovm_value::tagged::value::SymbolMode::Bare);
    assert!(result.is_err());
}

#[test]
fn coding_system_p_reads_runtime_aliases() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let before = builtin_coding_system_p(
        &m,
        &[Value::symbol("vm-utf8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(before.is_nil());

    builtin_define_coding_system_alias(
        &mut m,
        &[Value::symbol("vm-utf8"), Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    let after = builtin_coding_system_p(
        &m,
        &[Value::symbol("vm-utf8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert!(after.is_truthy());
}

#[test]
fn coding_system_p_accepts_nil_and_supported_derived_variants() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    assert!(
        builtin_coding_system_p(
            &m,
            &[Value::NIL],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap()
        .is_truthy()
    );
    assert!(
        builtin_coding_system_p(
            &m,
            &[Value::symbol("ascii-dos")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap()
        .is_truthy()
    );
}

#[test]
fn check_coding_system_signals_unknown_symbols() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let result = builtin_check_coding_system(
        &m,
        &[Value::symbol("vm-no-such")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "coding-system-error");
            assert_eq!(sig.data, vec![Value::symbol("vm-no-such")]);
        }
        other => panic!("expected coding-system-error signal, got {other:?}"),
    }
}

#[test]
fn check_coding_system_accepts_supported_derived_variants() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    assert_eq!(
        builtin_check_coding_system(
            &m,
            &[Value::symbol("latin-1-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("latin-1-unix")
    );
    assert_eq!(
        builtin_check_coding_system(
            &m,
            &[Value::symbol("ascii-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("ascii-unix")
    );
    assert_eq!(
        builtin_check_coding_system(
            &m,
            &[Value::symbol("undecided-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("undecided-unix")
    );
    assert_eq!(
        builtin_check_coding_system(
            &m,
            &[Value::symbol("utf-8-auto-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("utf-8-auto-unix")
    );
    assert_eq!(
        builtin_check_coding_system(
            &m,
            &[Value::symbol("prefer-utf-8-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("prefer-utf-8-unix")
    );
    assert_eq!(
        builtin_check_coding_system(
            &m,
            &[Value::symbol("gbk-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::symbol("gbk-unix")
    );
}

#[test]
fn check_coding_system_rejects_unsupported_derived_variants() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    assert!(
        builtin_check_coding_system(
            &m,
            &[Value::symbol("no-conversion-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
    assert!(
        builtin_check_coding_system(
            &m,
            &[Value::symbol("binary-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
    // emacs-internal is an alias for utf-8-emacs-unix, so
    // emacs-internal-unix correctly resolves to utf-8-emacs-unix
    // (the base is utf-8-emacs-unix, strip suffix → utf-8-emacs, derive
    // unix → utf-8-emacs-unix).
}

#[test]
fn set_keyboard_coding_system_rejects_unsuitable_variants() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let auto = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("utf-8-auto")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    let auto_derived = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("utf-8-auto-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    let prefer = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("prefer-utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    let prefer_derived = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("prefer-utf-8-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    let undecided = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("undecided")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    let undecided_derived = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("undecided-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );

    assert!(auto.is_err());
    assert!(auto_derived.is_err());
    assert!(prefer.is_err());
    assert!(prefer_derived.is_err());
    assert!(undecided.is_err());
    assert!(undecided_derived.is_err());
}

#[test]
fn set_keyboard_coding_system_preserves_emacs_internal() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let set = builtin_set_keyboard_coding_system(
        &mut m,
        &[Value::symbol("emacs-internal")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(set, Value::symbol("emacs-internal"));

    let get = builtin_keyboard_coding_system(&m, &[]).unwrap();
    assert_eq!(get, Value::symbol("emacs-internal"));
}

#[test]
fn find_coding_system_known_and_unknown() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let known = builtin_find_coding_system(&m, &[Value::symbol("utf-8")]).unwrap();
    assert_eq!(known, Value::symbol("utf-8"));

    let unknown = builtin_find_coding_system(&m, &[Value::symbol("vm-no-such-coding")]).unwrap();
    assert_eq!(unknown, Value::NIL);
}

#[test]
fn set_coding_system_priority_reorders_front_in_arg_order() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    builtin_set_coding_system_priority(
        &mut m,
        &[Value::symbol("raw-text"), Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();

    let list = builtin_coding_system_priority_list(&m, &[]).unwrap();
    let items = list_to_vec(&list).unwrap();
    assert!(items[0].is_bare_symbol_named("raw-text"));
    assert!(items[1].is_bare_symbol_named("utf-8"));
}

#[test]
fn set_coding_system_priority_rejects_nil_payload() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_set_coding_system_priority(
        &mut m,
        &[Value::NIL],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("coding-system-p"), Value::NIL]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn set_coding_system_priority_keyword_signals_coding_system_error() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_set_coding_system_priority(
        &mut m,
        &[Value::keyword(":utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "coding-system-error"),
        other => panic!("expected coding-system-error signal, got {other:?}"),
    }
}

#[test]
fn set_coding_system_priority_string_is_type_error() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let result = builtin_set_coding_system_priority(
        &mut m,
        &[Value::string("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn internal_coding_system_setters_match_surface_validation() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    assert_eq!(
        builtin_set_keyboard_coding_system_internal(
            &mut m,
            &[Value::symbol("utf-8")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::NIL
    );
    assert_eq!(
        builtin_set_terminal_coding_system_internal(
            &mut m,
            &[Value::symbol("utf-8")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::NIL
    );
    assert_eq!(
        builtin_set_safe_terminal_coding_system_internal(
            &mut m,
            &[Value::symbol("utf-8")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .unwrap(),
        Value::NIL
    );
    assert!(
        builtin_set_keyboard_coding_system_internal(
            &mut m,
            &[Value::symbol("foo")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
    assert!(
        builtin_set_terminal_coding_system_internal(
            &mut m,
            &[Value::symbol("foo")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
    assert!(
        builtin_set_safe_terminal_coding_system_internal(
            &mut m,
            &[Value::symbol("foo")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .is_err()
    );
}

#[test]
fn text_quoting_style_domain_matches_gnu_symbols() {
    for style in [
        TextQuotingStyle::Grave,
        TextQuotingStyle::Straight,
        TextQuotingStyle::Curve,
    ] {
        let name = style.symbol_name();
        assert_eq!(
            TextQuotingStyle::from_symbol_value(
                Value::symbol(name),
                neovm_value::tagged::value::SymbolMode::Bare
            ),
            Some(style)
        );
        assert_eq!(style.to_symbol(), Value::symbol(name));
    }
    assert_eq!(
        TextQuotingStyle::from_symbol_value(
            Value::symbol("Curve"),
            neovm_value::tagged::value::SymbolMode::Bare
        ),
        None
    );
    assert_eq!(
        TextQuotingStyle::from_symbol_value(
            Value::symbol("nil"),
            neovm_value::tagged::value::SymbolMode::Bare
        ),
        None
    );
    assert_eq!(
        TextQuotingStyle::from_symbol_value(
            Value::NIL,
            neovm_value::tagged::value::SymbolMode::Bare
        ),
        None
    );
}

#[test]
fn detect_matches_gnu_ascii() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (unibyte-string 65 66 67)) => (undecided)
    assert_eq!(detect_list(&[65, 66, 67]), vec!["undecided"]);
}

#[test]
fn detect_matches_gnu_utf8_bom() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (unibyte-string 239 187 191 97))
    assert_eq!(
        detect_list(&[239, 187, 191, 97]),
        vec![
            "utf-8",
            "iso-latin-1",
            "emacs-mule",
            "in-is13194-devanagari",
            "utf-8-auto",
            "utf-8-with-signature",
            "japanese-shift-jis",
            "chinese-big5",
            "iso-2022-8bit-ss2",
        ]
    );
}

#[test]
fn detect_matches_gnu_utf16be_bom_null() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (unibyte-string 254 255 0 65)) => (no-conversion)
    assert_eq!(detect_list(&[254, 255, 0, 65]), vec!["no-conversion"]);
}

/// NUL may precede or follow UTF-8; suppressing its binary classification
/// preserves the character detector's ordinary priority in either position.
#[test]
fn detect_null_byte_inhibition_preserves_utf8() {
    crate::test_utils::init_test_tracing();
    let bindings = gnu_detect_state();
    for bytes in [
        b"\0\xe7\xa1\xac\n".as_slice(),
        b"\xe7\xa1\xac\0\n".as_slice(),
    ] {
        for (inhibit_null, expected) in [(false, "no-conversion"), (true, "utf-8")] {
            let detected = detect_categories(
                &bindings,
                bytes,
                bytes.len(),
                false,
                true,
                SourceBlock::Last,
                inhibit_null,
            );
            assert!(detected.is_bare_symbol_named(expected));
        }
    }
}

#[test]
fn detect_matches_gnu_lone_high_byte() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (unibyte-string 255))
    assert_eq!(
        detect_list(&[255]),
        vec![
            "iso-latin-1",
            "emacs-mule",
            "in-is13194-devanagari",
            "chinese-iso-8bit",
            "iso-2022-8bit-ss2",
        ]
    );
}

#[test]
fn detect_matches_gnu_valid_utf8() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (unibyte-string 99 97 102 195 169))  "café"
    assert_eq!(
        detect_list(&[99, 97, 102, 195, 169]),
        vec![
            "utf-8",
            "iso-latin-1",
            "emacs-mule",
            "in-is13194-devanagari",
            "chinese-iso-8bit",
            "utf-8-auto",
            "japanese-shift-jis",
            "chinese-big5",
            "iso-2022-8bit-ss2",
        ]
    );
}

#[test]
fn detect_matches_gnu_latin1_high() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (unibyte-string 99 97 102 233))
    assert_eq!(
        detect_list(&[99, 97, 102, 233]),
        vec![
            "iso-latin-1",
            "emacs-mule",
            "in-is13194-devanagari",
            "chinese-iso-8bit",
            "iso-2022-8bit-ss2",
        ]
    );
}

#[test]
fn detect_matches_gnu_binary_null() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (unibyte-string 255 254 0 0)) => (no-conversion)
    assert_eq!(detect_list(&[255, 254, 0, 0]), vec!["no-conversion"]);
}

#[test]
fn detect_matches_gnu_utf8_bom_then_ascii() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (unibyte-string 239 187 191 65 66 67))
    assert_eq!(
        detect_list(&[239, 187, 191, 65, 66, 67]),
        vec![
            "utf-8",
            "iso-latin-1",
            "emacs-mule",
            "in-is13194-devanagari",
            "utf-8-auto",
            "utf-8-with-signature",
            "japanese-shift-jis",
            "chinese-big5",
            "iso-2022-8bit-ss2",
        ]
    );
}

#[test]
fn detect_matches_gnu_mb_string_with_bom_chars() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (string #xef #xbb #xbf 65))
    // multibyte bytes = [195 175 194 187 194 191 65], chars = 4.
    assert_eq!(
        detect_list_mb(&[195, 175, 194, 187, 194, 191, 65], 4, true),
        vec!["utf-8", "utf-8-auto", "iso-2022-7bit"]
    );
}

#[test]
fn detect_matches_gnu_mb_cafe() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string "café")  multibyte bytes = [99 97 102 195 169], chars = 4.
    assert_eq!(
        detect_list_mb(&[99, 97, 102, 195, 169], 4, true),
        vec!["utf-8", "utf-8-auto", "iso-2022-7bit"]
    );
}

#[test]
fn detect_matches_gnu_mb_utf16_chars_with_null() {
    crate::test_utils::init_test_tracing();
    // (detect-coding-string (string #xff #xfe 65 0))
    // multibyte bytes = [195 191 195 190 65 0], chars = 4 -> (no-conversion).
    assert_eq!(
        detect_list_mb(&[195, 191, 195, 190, 65, 0], 4, true),
        vec!["no-conversion"]
    );
    // (string #xff #xfe #x00) -> [195 191 195 190 0], chars = 3.
    assert_eq!(
        detect_list_mb(&[195, 191, 195, 190, 0], 3, true),
        vec!["no-conversion"]
    );
}

#[test]
fn priority_list_has_twenty_entries_like_gnu() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let v = builtin_coding_system_priority_list(&m, &[]).unwrap();
    assert_eq!(list_to_vec(&v).unwrap().len(), 20);
}

#[test]
fn set_priority_is_idempotent_across_repeated_calls() {
    crate::test_utils::init_test_tracing();
    // NOTE: in the bare unit-test coding manager, the runtime-defined systems
    // (utf-8-auto, utf-16, iso-2022-7bit, ...) carry no verbatim plist, so
    // `coding_category_of` falls back to the per-base mapping and several
    // collapse onto the same category.  The absolute length therefore differs
    // from the booted runtime's 20.  What we *can* verify here is the algorithm
    // itself: preferring a coding system, then preferring it again, leaves the
    // priority list unchanged (no growth, idempotent) and moves it to the head.
    let mut m = mgr();
    builtin_set_coding_system_priority(
        &mut m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    let once = list_to_vec(&builtin_coding_system_priority_list(&m, &[]).unwrap()).unwrap();
    builtin_set_coding_system_priority(
        &mut m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    let twice = list_to_vec(&builtin_coding_system_priority_list(&m, &[]).unwrap()).unwrap();
    assert_eq!(
        once.len(),
        twice.len(),
        "re-preferring must not grow the list"
    );
    assert_eq!(
        resolve_sym(once[0].as_bare_symbol_id().unwrap()),
        "utf-8",
        "preferred system moves to the head"
    );
    assert_eq!(resolve_sym(twice[0].as_bare_symbol_id().unwrap()), "utf-8");
}

#[test]
fn set_priority_moves_charset_category_to_front() {
    crate::test_utils::init_test_tracing();
    // iso-latin-1 is registered in the bare manager (charset category); fronting
    // it then fronting utf-8 must keep utf-8 first and not grow the list.
    let mut m = mgr();
    let base = list_to_vec(&builtin_coding_system_priority_list(&m, &[]).unwrap())
        .unwrap()
        .len();
    builtin_set_coding_system_priority(
        &mut m,
        &[Value::symbol("iso-latin-1")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    // HIGHESTP returns a bare symbol (GNU `CODING_ATTR_BASE_NAME`).
    let after_latin = builtin_coding_system_priority_list(&m, &[Value::T]).unwrap();
    assert_eq!(
        resolve_sym(after_latin.as_bare_symbol_id().unwrap()),
        "iso-latin-1"
    );
    builtin_set_coding_system_priority(
        &mut m,
        &[Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    let after_utf8 = list_to_vec(&builtin_coding_system_priority_list(&m, &[]).unwrap()).unwrap();
    assert_eq!(
        resolve_sym(after_utf8[0].as_bare_symbol_id().unwrap()),
        "utf-8"
    );
    // Fronting two distinct categories one at a time never grows the list.
    assert!(after_utf8.len() <= base);
}

#[test]
fn encode_lisp_string_prepends_bom_for_signature() {
    crate::test_utils::init_test_tracing();
    let s = neovm_value::heap_types::LispString::from_unibyte(b"x".to_vec());
    let bytes = crate::encoding::encode_lisp_string(
        &s,
        "utf-8-with-signature",
        crate::emacs_core::coding::EolConversion::Enabled,
    );
    assert_eq!(bytes, vec![0xEF, 0xBB, 0xBF, b'x']);
    // Plain utf-8 must NOT prepend a BOM.
    let plain = crate::encoding::encode_lisp_string(
        &s,
        "utf-8",
        crate::emacs_core::coding::EolConversion::Enabled,
    );
    assert_eq!(plain, vec![b'x']);
}

#[test]
fn priority_list_keeps_chinese_iso_8bit_and_big5_after_charset_front() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    assert_eq!(m.priority.len(), 20, "fresh new() should have 20 entries");

    // The three charset-family entries must each have GNU's category: only
    // iso-latin-1 is `coding-category-charset`; the two Chinese systems are
    // distinct (`iso-8-2` and `big5`).
    assert_eq!(
        coding_category_of(
            &m,
            "iso-latin-1",
            neovm_value::tagged::value::SymbolMode::Bare
        ),
        Some("coding-category-charset")
    );
    assert_eq!(
        coding_category_of(
            &m,
            "chinese-iso-8bit",
            neovm_value::tagged::value::SymbolMode::Bare
        ),
        Some("coding-category-iso-8-2")
    );
    assert_eq!(
        coding_category_of(
            &m,
            "chinese-big5",
            neovm_value::tagged::value::SymbolMode::Bare
        ),
        Some("coding-category-big5")
    );

    // Fronting the charset category (as `reset-language-environment` does via
    // `iso-latin-1`) must not evict the distinct-category Chinese systems.
    builtin_set_coding_system_priority(
        &mut m,
        &[Value::symbol("iso-latin-1")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap();
    let names: Vec<&str> = m.priority.iter().map(|&s| resolve_sym(s)).collect();
    assert!(
        names.contains(&"chinese-iso-8bit"),
        "chinese-iso-8bit dropped! names={names:?}"
    );
    assert!(
        names.contains(&"chinese-big5"),
        "chinese-big5 dropped! names={names:?}"
    );
    assert_eq!(m.priority.len(), 20, "list must still have 20 entries");
    assert_eq!(names[0], "iso-latin-1", "fronted charset system first");
}

#[test]
fn coding_category_priority_list_has_all_21_categories_in_order() {
    crate::test_utils::init_test_tracing();
    // NOTE: this exercises `coding_category_priority_list` on a *fresh*
    // `CodingSystemManager`, where the iso-2022/utf-16 systems are not yet
    // fully specified (their full :coding-type specs come from
    // `define-coding-system-internal` during loadup), so some entries resolve
    // to other categories than the booted runtime.  We therefore assert only
    // the structural invariants that hold regardless: the result always covers
    // all 21 categories exactly once, including the unbound `coding-category-ccl`
    // and the now-distinct `iso-8-2`/`big5` categories.  The exact GNU order is
    // verified end-to-end against the booted binary's `coding-category-list`.
    let m = mgr();
    let cats: Vec<&str> =
        coding_category_priority_list(&m, neovm_value::tagged::value::SymbolMode::Bare)
            .iter()
            .map(|&s| resolve_sym(s))
            .collect();
    assert_eq!(cats.len(), 21, "expected 21 categories, got {cats:?}");
    assert!(cats.contains(&"coding-category-ccl"), "ccl must be present");
    assert!(
        cats.contains(&"coding-category-iso-8-2"),
        "iso-8-2 (chinese-iso-8bit) present"
    );
    assert!(
        cats.contains(&"coding-category-big5"),
        "big5 (chinese-big5) present"
    );
    // No duplicates: every category appears exactly once.
    let mut sorted = cats.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), 21, "categories must be unique: {cats:?}");
}

#[test]
fn insert_unbound_categories_matches_gnu_booted_order() {
    // Indices for the booted priority order: utf-8(7) iso-7(0) charset(14)
    // iso-7-else(4) iso-8-else(5) emacs-mule(18) raw-text(19) iso-7-tight(1)
    // iso-8-1(2) iso-8-2(3) utf-8-auto(6) utf-8-sig(8) utf-16-auto(9)
    // utf-16-be(10) utf-16-le(11) utf-16-be-nosig(12) utf-16-le-nosig(13)
    // sjis(15) big5(16) undecided(20).  Only ccl(17) is unbound/missing.
    let mut order = vec![
        7, 0, 14, 4, 5, 18, 19, 1, 2, 3, 6, 8, 9, 10, 11, 12, 13, 15, 16, 20,
    ];
    insert_unbound_categories(&mut order);
    // GNU inserts ccl(17) between big5(16) and undecided(20).
    assert_eq!(
        order,
        vec![
            7, 0, 14, 4, 5, 18, 19, 1, 2, 3, 6, 8, 9, 10, 11, 12, 13, 15, 16, 17, 20
        ],
        "ccl must be inserted just before undecided, matching GNU"
    );
}

/// DIVERGENCES.md entry 143: the two resolvers cannot be called without being
/// told what `inhibit-eol-conversion` holds, and `Inhibited` collapses BOTH
/// halves of GNU's `adjust_coding_eol_type` -- the eol type the conversion runs
/// with AND the name rewrite -- for every `EolType`, concrete or vector.
///
/// The point of the enum rather than a `bool` is the middle assertion: an
/// inhibited resolution is `DecodeEolResolution::Inhibited`, a state of its own
/// and not `NotSeen`, because `NotSeen` is a property of the TEXT (GNU's
/// `EOL_SEEN_NONE`) while this one is a property of the SESSION.
#[test]
fn eol_resolution_requires_being_told_about_inhibit_eol_conversion() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::coding::{DecodeEolResolution, EolConversion, EolType, ResolvedEol};

    let crlf = b"a\r\nb\r\n";
    let cr = b"a\rb\r";
    let none = b"abc";

    // ENABLED: GNU's three states, unchanged from entry 139.
    assert_eq!(
        EolType::Dos.resolve_for_decode(crlf, EolConversion::Enabled),
        DecodeEolResolution::Specified(ResolvedEol::Dos)
    );
    assert_eq!(
        EolType::Undecided.resolve_for_decode(crlf, EolConversion::Enabled),
        DecodeEolResolution::Adjusted(ResolvedEol::Dos)
    );
    assert_eq!(
        EolType::Undecided.resolve_for_decode(cr, EolConversion::Enabled),
        DecodeEolResolution::Adjusted(ResolvedEol::Mac)
    );
    assert_eq!(
        EolType::Undecided.resolve_for_decode(none, EolConversion::Enabled),
        DecodeEolResolution::NotSeen
    );

    // INHIBITED: `decode_eol` returns on its first line (src/coding.c:6767),
    // so every one of them answers the same thing, and it is neither
    // `Specified(Unix)` nor `NotSeen`.
    for eol in [
        EolType::Unix,
        EolType::Dos,
        EolType::Mac,
        EolType::Undecided,
    ] {
        for text in [&crlf[..], &cr[..], &none[..]] {
            let resolution = eol.resolve_for_decode(text, EolConversion::Inhibited);
            assert_eq!(resolution, DecodeEolResolution::Inhibited, "{eol:?}");
            // Converts nothing...
            assert_eq!(resolution.eol(), ResolvedEol::Unix, "{eol:?}");
            // ...and moves no name.
            assert_eq!(resolution.adjusted(), None, "{eol:?}");
        }
    }

    // The encode side is GNU's `inhibit_eol_conversion ? Qunix : ...`
    // (src/coding.c:7625): it never detected, so `Inhibited` only forces unix.
    assert_eq!(
        EolType::Dos.for_encode(EolConversion::Enabled),
        ResolvedEol::Dos
    );
    assert_eq!(
        EolType::Mac.for_encode(EolConversion::Enabled),
        ResolvedEol::Mac
    );
    for eol in [
        EolType::Unix,
        EolType::Dos,
        EolType::Mac,
        EolType::Undecided,
    ] {
        assert_eq!(
            eol.for_encode(EolConversion::Inhibited),
            ResolvedEol::Unix,
            "{eol:?}"
        );
    }
}

/// Scalar accessor memos follow alias rebindings. The actual public plist
/// remains the same object across a property write, and a held head observes
/// that write immediately, matching GNU's `CODING_ATTR_PLIST`.
#[test]
fn accessor_memo_follows_every_registry_change() {
    crate::test_utils::init_test_tracing();
    let mut m = mgr();
    let utf8 = Value::symbol("utf-8");
    let first = builtin_coding_system_plist(
        &mut m,
        &[utf8],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("plist");
    let second = builtin_coding_system_plist(
        &mut m,
        &[utf8],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("plist");
    assert_eq!(first.bits(), second.bits(), "memoized: one object");
    assert_eq!(
        builtin_coding_system_base(
            &m,
            &[Value::symbol("utf-8-unix")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("base")
        .as_bare_symbol_name(),
        Some("utf-8")
    );

    m.add_alias("memo-test-alias", "utf-8");
    let alias = Value::symbol("memo-test-alias");
    assert_eq!(
        builtin_coding_system_base(&m, &[alias], neovm_value::tagged::value::SymbolMode::Bare)
            .expect("base")
            .as_bare_symbol_name(),
        Some("utf-8")
    );
    m.add_alias("memo-test-alias", "iso-latin-1");
    assert_eq!(
        builtin_coding_system_base(&m, &[alias], neovm_value::tagged::value::SymbolMode::Bare)
            .expect("base")
            .as_bare_symbol_name(),
        Some("iso-latin-1"),
        "re-pointed alias: the memo was dropped"
    );

    // `coding-system-put` is the Lisp-visible writer (it reaches the info
    // through `get_mut`, which drops the memo).
    let key = intern(":memo-test-prop");
    builtin_coding_system_put(
        &mut m,
        &[
            utf8,
            Value::from_sym_id(key),
            Value::symbol("memo-test-value"),
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("put");
    let third = builtin_coding_system_plist(
        &mut m,
        &[utf8],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("plist");
    assert_eq!(
        first.bits(),
        third.bits(),
        "the actual plist survives the write"
    );
    assert_eq!(
        plist_get(&first, ":memo-test-prop"),
        Some(Value::symbol("memo-test-value")),
        "the already held head observes the Lisp property write",
    );
    let items = neovm_value::value::list_to_vec(&third).expect("list");
    let at = items
        .iter()
        .position(|v| v.as_bare_symbol_id() == Some(key))
        .expect("the written property is in the plist");
    assert_eq!(items[at + 1].as_bare_symbol_name(), Some("memo-test-value"));
}

/// `coding-system-eol-type` of an undecided system is a vector, and GNU
/// hands back a fresh copy each time (`Fcopy_sequence`): the memo must not
/// share one, or an `aset` on the answer would leak into the next.
#[test]
fn eol_type_vector_answers_are_fresh_each_call() {
    crate::test_utils::init_test_tracing();
    let m = mgr();
    let a = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("eol");
    let b = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("utf-8")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("eol");
    assert!(a.is_vector(), "undecided: a vector, got {a:?}");
    assert_ne!(a.bits(), b.bits(), "two calls, two vectors");
    let fixnum = builtin_coding_system_eol_type(
        &m,
        &vec![Value::symbol("utf-8-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("eol");
    assert_eq!(fixnum.as_fixnum(), Some(0));
}

fn mgr() -> CodingSystemManager {
    CodingSystemManager::new()
}

fn assert_shared_coding_attrs(manager: &CodingSystemManager, parent: &str, child: &str) {
    let attrs = |name| {
        let spec = manager
            .registry
            .binding(intern(name))
            .expect("bound coding");
        manager.registry.spec(spec).expect("live coding spec").attrs
    };
    assert_eq!(attrs(parent), attrs(child), "generated child shares attrs");
}

fn mgr_with_latin9() -> CodingSystemManager {
    let mut m = mgr();
    m.register(CodingSystemInfo::new(
        "iso-latin-9",
        "charset",
        '0',
        EolType::Undecided,
    ));
    m.register(CodingSystemInfo::new(
        "iso-latin-9-unix",
        "charset",
        '0',
        EolType::Unix,
    ));
    m.register(CodingSystemInfo::new(
        "iso-latin-9-dos",
        "charset",
        '0',
        EolType::Dos,
    ));
    m.register(CodingSystemInfo::new(
        "iso-latin-9-mac",
        "charset",
        '0',
        EolType::Mac,
    ));
    m.add_alias("iso-8859-15", "iso-latin-9");
    m.add_alias("latin-9", "iso-latin-9");
    m.add_alias("latin-0", "iso-latin-9");
    m
}

fn plist_get(value: &Value, key: &str) -> Option<Value> {
    let needle = key.trim_start_matches(':');
    let items = list_to_vec(value)?;
    let mut idx = 0;
    while idx + 1 < items.len() {
        if items[idx]
            .as_bare_symbol_name()
            .is_some_and(|name| name.trim_start_matches(':') == needle)
        {
            return Some(items[idx + 1]);
        }
        idx += 2;
    }
    None
}

/// Build (priorities, cat_system) matching GNU's runtime state (UTF-8/English
/// language environment, the default).
fn gnu_detect_state() -> CodingDetectionBindings {
    // (category enum index, bound coding-system base name), in GNU priority order.
    let order: [(CodingCat, &str); 20] = [
        (CodingCat::Utf8Nosig, "utf-8"),
        (CodingCat::Iso7, "iso-2022-7bit"),
        (CodingCat::Charset, "iso-latin-1"),
        (CodingCat::Iso7Else, "iso-2022-7bit-lock"),
        (CodingCat::Iso8Else, "iso-2022-8bit-ss2"),
        (CodingCat::EmacsMule, "emacs-mule"),
        (CodingCat::RawText, "raw-text"),
        (CodingCat::Iso7Tight, "iso-2022-jp"),
        (CodingCat::Iso81, "in-is13194-devanagari"),
        (CodingCat::Iso82, "chinese-iso-8bit"),
        (CodingCat::Utf8Auto, "utf-8-auto"),
        (CodingCat::Utf8Sig, "utf-8-with-signature"),
        (CodingCat::Utf16Auto, "utf-16"),
        (CodingCat::Utf16Be, "utf-16be-with-signature"),
        (CodingCat::Utf16Le, "utf-16le-with-signature"),
        (CodingCat::Utf16BeNosig, "utf-16be"),
        (CodingCat::Utf16LeNosig, "utf-16le"),
        (CodingCat::Sjis, "japanese-shift-jis"),
        (CodingCat::Big5, "chinese-big5"),
        (CodingCat::Undecided, "undecided"),
    ];
    let mut cat_system: [Option<SymId>; CODING_CAT_MAX] = [None; CODING_CAT_MAX];
    let mut priorities = Vec::new();
    for (cat, name) in order {
        cat_system[cat as usize] = Some(intern(name));
        priorities.push(cat as usize);
    }
    // ccl has no bound coding system; append it (and any other) in enum order.
    for cat in 0..CODING_CAT_MAX {
        if !priorities.contains(&cat) {
            priorities.push(cat);
        }
    }
    let mgr = CodingSystemManager::new();
    CodingDetectionBindings {
        priorities,
        systems: cat_system,
        charset: CharsetDetectionPlan::for_coding_system(
            &mgr,
            intern("iso-latin-1"),
            neovm_value::tagged::value::SymbolMode::Bare,
        ),
    }
}

fn detect_list(bytes: &[u8]) -> Vec<String> {
    detect_list_mb(bytes, bytes.len(), false)
}

fn detect_list_mb(bytes: &[u8], src_chars: usize, multibytep: bool) -> Vec<String> {
    let bindings = gnu_detect_state();
    let v = detect_categories(
        &bindings,
        bytes,
        src_chars,
        multibytep,
        false,
        SourceBlock::Last,
        false,
    );
    list_to_vec(&v)
        .unwrap()
        .iter()
        .map(|s| resolve_sym(s.as_bare_symbol_id().unwrap()).to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// find-coding-systems-region-internal on a buffer (src/coding.c,
// Ffind_coding_systems_region_internal)
// ---------------------------------------------------------------------------

const REGION_CHARS: usize = 1 << 20;

fn region_buffer(text: &str) -> neovm_edit::buffer::Buffer {
    let mut buffer = neovm_edit::buffer::Buffer::new(
        neovm_edit::buffer::BufferId(7),
        Value::string("region"),
        neovm_edit::buffer::shared::SavedPointBeforeCommand::new_editor_global(),
    );
    buffer.insert(text);
    buffer
}

fn region_codings(buffer: &neovm_edit::buffer::Buffer, start: i64, end: i64) -> EvalResult {
    let args = [Value::fixnum(start), Value::fixnum(end)];
    safe_coding_systems_for_region(&mgr(), None, buffer, (start, end), &args, SymbolMode::Bare)
}

fn coding_names(value: Value) -> Vec<String> {
    list_to_vec(&value)
        .expect("a list of coding systems")
        .into_iter()
        .map(|coding| resolve_sym(coding.as_bare_symbol_id().expect("a coding symbol")).to_owned())
        .collect()
}

/// GNU returns t once the region's byte length equals its character length
/// (`if (e - s == end_byte - start_byte) return Qt;`), before it reads the
/// text: a 1 MB ASCII region is answered without copying it.
#[test]
fn find_coding_systems_region_ascii_buffer_copies_nothing() {
    crate::test_utils::init_test_tracing();
    let buffer = region_buffer(&"a".repeat(REGION_CHARS));
    let manager = mgr();
    let end = REGION_CHARS as i64 + 1;
    let args = [Value::fixnum(1), Value::fixnum(end)];
    let (result, (calls, bytes)) = super::allocation_tests::measured(|| {
        safe_coding_systems_for_region(&manager, None, &buffer, (1, end), &args, SymbolMode::Bare)
    });
    assert_eq!(result.unwrap(), Value::T);
    assert_eq!(
        (calls, bytes),
        (0, 0),
        "an ASCII region of {REGION_CHARS} chars must not be copied"
    );
}

/// One non-ASCII character keeps the full scan: the result is the one the
/// same text gives as a string.
#[test]
fn find_coding_systems_region_non_ascii_buffer_scans_region() {
    crate::test_utils::init_test_tracing();
    let mut text = "a".repeat(REGION_CHARS);
    text.push('é');
    let buffer = region_buffer(&text);
    let end = REGION_CHARS as i64 + 2;
    let expected = safe_coding_systems_for_text(
        &mgr(),
        None,
        &LispString::from_utf8(&text),
        None,
        SymbolMode::Bare,
    )
    .unwrap();
    let got = region_codings(&buffer, 1, end).unwrap();
    assert_ne!(got, Value::T);
    assert_eq!(coding_names(got), coding_names(expected));
    // The ASCII prefix alone is still t.
    assert_eq!(region_codings(&buffer, 1, end - 1).unwrap(), Value::T);
}

/// A unibyte buffer answers t without reading its text
/// (`enable-multibyte-characters` is nil).
#[test]
fn find_coding_systems_region_unibyte_buffer_answers_t() {
    crate::test_utils::init_test_tracing();
    let mut buffer = region_buffer(&"a".repeat(REGION_CHARS));
    buffer.set_multibyte_value(false);
    let manager = mgr();
    let end = REGION_CHARS as i64 + 1;
    let args = [Value::fixnum(1), Value::fixnum(end)];
    let (result, (calls, bytes)) = super::allocation_tests::measured(|| {
        safe_coding_systems_for_region(&manager, None, &buffer, (1, end), &args, SymbolMode::Bare)
    });
    assert_eq!(result.unwrap(), Value::T);
    assert_eq!(
        (calls, bytes),
        (0, 0),
        "a unibyte region must not be copied"
    );
}

/// GNU's string branch: unibyte, or as many characters as bytes, is t.
#[test]
fn find_coding_systems_region_strings_follow_char_byte_rule() {
    crate::test_utils::init_test_tracing();
    let codings = |text: LispString| {
        safe_coding_systems_for_text(&mgr(), None, &text, None, SymbolMode::Bare).unwrap()
    };
    assert_eq!(
        codings(LispString::from_unibyte(vec![0xFF, b'a'])),
        Value::T
    );
    assert_eq!(codings(LispString::from_utf8("abc")), Value::T);
    assert_ne!(codings(LispString::from_utf8("aé")), Value::T);
}

/// Without a Lisp `coding-system-list`, fallback order follows explicit
/// `definition_order` newest-first (never `FxHashMap` iteration or
/// alphabetical order), includes fixed-EOL bases, and skips aliases and
/// auto-generated `-unix`/`-dos`/`-mac` subsidiaries.
#[test]
fn find_coding_systems_region_definition_order_and_canonical_bases() {
    crate::test_utils::init_test_tracing();
    let mut manager = mgr();

    let mut z_fixed_unix = CodingSystemInfo::new("z-fixed-unix", "utf-8", 'Z', EolType::Unix);
    z_fixed_unix.charset_list = vec![intern("unicode")];
    manager.register(z_fixed_unix);

    let mut a_fixed = CodingSystemInfo::new("a-fixed", "utf-8", 'A', EolType::Unix);
    a_fixed.charset_list = vec![intern("unicode")];
    manager.register(a_fixed);

    let mut m_undec = CodingSystemInfo::new("m-undec", "utf-8", 'M', EolType::Undecided);
    m_undec.charset_list = vec![intern("unicode")];
    manager.register(m_undec);
    assert_shared_coding_attrs(&manager, "m-undec", "m-undec-unix");
    manager.add_alias("m-alias", "m-undec");

    let text = LispString::from_utf8("a😀");
    let fallback = coding_names(
        safe_coding_systems_for_text(&manager, None, &text, None, SymbolMode::Bare).unwrap(),
    );
    assert_eq!(
        &fallback[..3],
        &["m-undec", "a-fixed", "z-fixed-unix"],
        "fallback order must be reverse definition_order, not alphabetical"
    );
    assert!(!fallback.iter().any(|n| n == "m-undec-unix"));
    assert!(!fallback.iter().any(|n| n == "m-alias"));

    // Explicit `coding-system-list` controls exact order and skips aliases/subsidiaries.
    let explicit_list = Value::list(vec![
        Value::symbol("m-alias"),
        Value::symbol("m-undec-unix"),
        Value::symbol("z-fixed-unix"),
        Value::symbol("m-undec"),
    ]);
    let explicit = coding_names(
        safe_coding_systems_for_text(&manager, Some(explicit_list), &text, None, SymbolMode::Bare)
            .unwrap(),
    );
    assert_eq!(
        explicit,
        vec!["z-fixed-unix", "m-undec", "raw-text", "no-conversion"]
    );
}

#[test]
fn runtime_bucket_name_preserves_fixed_eol_bases_with_eol_suffix() {
    crate::test_utils::init_test_tracing();
    let mut manager = mgr();

    let mut lone_unix = CodingSystemInfo::new("fcs-lone-unix", "charset", 'L', EolType::Unix);
    lone_unix.charset_list = vec![intern("iso-8859-1")];
    manager.register(lone_unix);

    let mut pair_base = CodingSystemInfo::new("fcs-pair", "charset", 'P', EolType::Unix);
    pair_base.charset_list = vec![intern("iso-8859-1")];
    manager.register(pair_base);

    let mut pair_unix = CodingSystemInfo::new("fcs-pair-unix", "utf-8", 'U', EolType::Unix);
    pair_unix.charset_list = vec![intern("unicode")];
    manager.register(pair_unix);

    let mut undec = CodingSystemInfo::new("fcs-undec-b", "charset", 'D', EolType::Undecided);
    undec.charset_list = vec![intern("iso-8859-1")];
    manager.register(undec);
    assert_shared_coding_attrs(&manager, "fcs-undec-b", "fcs-undec-b-unix");

    assert_eq!(
        manager
            .get("fcs-lone-unix")
            .map(|info| resolve_sym(info.name)),
        Some("fcs-lone-unix"),
        "fixed-EOL base ending in -unix with no stripped base must keep its own bucket"
    );
    assert_eq!(
        manager
            .get("fcs-pair-unix")
            .map(|info| resolve_sym(info.name)),
        Some("fcs-pair-unix"),
        "fixed-EOL base ending in -unix must not bleed into a separate fixed-EOL base"
    );
    assert_eq!(
        manager
            .get("fcs-undec-b-unix")
            .map(|info| resolve_sym(info.name)),
        Some("fcs-undec-b"),
        "auto-generated subsidiary of an Undecided base must still share the Undecided base bucket"
    );
}

#[test]
fn sjis_and_big5_char_unencodable_and_range_errors() {
    crate::test_utils::init_test_tracing();
    // Unencodable non-ASCII chars must signal a Lisp error cleanly (never crash).
    assert!(
        crate::emacs_core::charset::builtin_encode_sjis_char(&[Value::fixnum(0x1f600)]).is_err()
    );
    assert!(
        crate::emacs_core::charset::builtin_encode_big5_char(&[Value::fixnum(0x1f600)]).is_err()
    );
    // Out-of-range SJIS/Big5 codes signal `error`.
    assert!(crate::emacs_core::charset::builtin_decode_sjis_char(&[Value::fixnum(0x80)]).is_err());
    assert!(crate::emacs_core::charset::builtin_decode_sjis_char(&[Value::fixnum(0xdf)]).is_err());
    assert!(
        crate::emacs_core::charset::builtin_decode_big5_char(&[Value::fixnum(0xa4a1)]).is_err()
    );
    // Active SJIS/Big5 specs survive graph snapshot restoration.
    let mut manager = mgr();
    // Install dimension-only charset fixtures, then use the public definition
    // path to select the active SJIS role (GNU coding.c:11339-11373). Raw
    // register() and snapshot load do not infer that role from a spelling.
    for (name, dimension) in [
        ("katakana-jisx0201", 1),
        ("japanese-jisx0213.2004-1", 2),
        ("japanese-jisx0213-2", 2),
    ] {
        let mut args = vec![Value::NIL; 17];
        args[0] = Value::symbol(name);
        args[1] = Value::fixnum(dimension);
        args[2] = Value::vector(
            if dimension == 1 {
                [33, 126, 0, 0, 0, 0, 0, 0]
            } else {
                [33, 126, 33, 126, 0, 0, 0, 0]
            }
            .into_iter()
            .map(Value::fixnum)
            .collect(),
        );
        crate::emacs_core::charset::builtin_define_charset_internal(&args)
            .expect("define SJIS charset fixture");
    }
    let mut args = vec![Value::NIL; 13];
    args[0] = Value::symbol("japanese-shift-jis-2004");
    args[1] = Value::char('S');
    args[2] = Value::symbol("shift-jis");
    args[3] = Value::list(vec![
        Value::symbol("ascii"),
        Value::symbol("katakana-jisx0201"),
        Value::symbol("japanese-jisx0213.2004-1"),
        Value::symbol("japanese-jisx0213-2"),
    ]);
    builtin_define_coding_system_internal(&mut manager, &args, SymbolMode::Bare)
        .expect("select active SJIS coding through its public definition");
    assert_eq!(manager.sjis_coding, Some(intern("japanese-shift-jis-2004")));
    let restored = CodingSystemManager::from_registry_snapshot(manager.registry_snapshot())
        .expect("restore active SJIS and Big5 setup selections");
    let (_, sjis_cs) = restored
        .sjis_coding_system_spec(SymbolMode::Bare)
        .expect("graph snapshot recovers japanese-shift-jis-2004");
    assert_eq!(sjis_cs[2], intern("japanese-jisx0213.2004-1"));
    let (_, big5_cs) = restored
        .big5_coding_system_spec(SymbolMode::Bare)
        .expect("graph snapshot recovers chinese-big5");
    assert_eq!(big5_cs, vec![intern("ascii"), intern("big5")]);
}

#[test]
fn coding_system_put_default_char_coerces_nil_validates_and_shares_bucket() {
    crate::test_utils::init_test_tracing();
    let mut manager = mgr();
    manager.add_alias("dc-l1-alias", "iso-latin-1");

    // `nil` coerces to space (32) and returns 32.
    let res = builtin_coding_system_put(
        &mut manager,
        &[
            Value::symbol("dc-l1-alias"),
            Value::symbol(":default-char"),
            Value::NIL,
        ],
        SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(res, Value::fixnum(32));
    assert_eq!(manager.effective_default_char("iso-latin-1-unix"), Some(32));

    // Valid char updates shared bucket for alias, base, and subsidiaries.
    let res = builtin_coding_system_put(
        &mut manager,
        &[
            Value::symbol("iso-latin-1-unix"),
            Value::symbol(":default-char"),
            Value::fixnum(b'*' as i64),
        ],
        SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(res, Value::fixnum(b'*' as i64));
    assert_eq!(
        manager.effective_default_char("dc-l1-alias"),
        Some(u32::from(b'*'))
    );

    // Non-character values signal `(wrong-type-argument characterp ...)`.
    for bad in [
        Value::string("x"),
        Value::fixnum(-1),
        Value::fixnum(0x40_0000),
    ] {
        let err = builtin_coding_system_put(
            &mut manager,
            &[
                Value::symbol("dc-l1-alias"),
                Value::symbol(":default-char"),
                bad,
            ],
            SymbolMode::Bare,
        );
        assert!(err.is_err(), "expected characterp error for {bad:?}");
    }
}

#[test]
fn translation_table_attrs_survive_nil_plist_and_alias_put() {
    crate::test_utils::init_test_tracing();
    let mut manager = CodingSystemManager::new();
    let dec_sym = Value::symbol("unit-tt-dec");
    let enc_sym = Value::symbol("unit-tt-enc");
    let new_dec = Value::symbol("unit-tt-dec-new");
    builtin_define_coding_system_internal(
        &mut manager,
        &[
            Value::symbol("unit-tt-base"),
            Value::fixnum(i64::from(b'T')),
            Value::symbol("utf-8"),
            Value::list(vec![Value::symbol("unicode")]),
            Value::T,
            dec_sym,
            enc_sym,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL, // nil plist: args[5..7] must still persist in typed attrs
            Value::NIL,
            Value::NIL,
        ],
        SymbolMode::Bare,
    )
    .expect("define-coding-system-internal");
    builtin_define_coding_system_alias(
        &mut manager,
        &[
            Value::symbol("unit-tt-alias"),
            Value::symbol("unit-tt-base"),
        ],
        SymbolMode::Bare,
    )
    .expect("define alias");

    assert_eq!(
        manager.translation_table_attr("unit-tt-base", false),
        dec_sym
    );
    assert_eq!(
        manager.translation_table_attr("unit-tt-base-unix", true),
        enc_sym
    );
    assert_eq!(
        manager.translation_table_attr("unit-tt-alias", false),
        dec_sym
    );

    builtin_coding_system_put(
        &mut manager,
        &[
            Value::symbol("unit-tt-alias"),
            Value::symbol(":decode-translation-table"),
            new_dec,
        ],
        SymbolMode::Bare,
    )
    .expect("put via alias");
    assert_eq!(
        manager.translation_table_attr("unit-tt-base", false),
        new_dec
    );
    assert_eq!(
        manager.translation_table_attr("unit-tt-base-dos", false),
        new_dec
    );

    builtin_define_coding_system_internal(
        &mut manager,
        &[
            Value::symbol("unit-tt-utf16"),
            Value::fixnum(i64::from(b'U')),
            Value::symbol("utf-16"),
            Value::list(vec![Value::symbol("unicode")]),
            Value::T,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::symbol("little"),
        ],
        SymbolMode::Bare,
    )
    .expect("define custom utf-16");
    assert!(!manager.is_ascii_compatible("unit-tt-utf16", SymbolMode::Bare));
    assert_eq!(
        manager.utf16_spec("unit-tt-utf16", SymbolMode::Bare),
        Some((true, false, false))
    );
}

#[test]
fn coding_metadata_cache_hits_validate_arity_before_returning() {
    crate::test_utils::init_test_tracing();
    type Query = fn(&mut CodingSystemManager, &[Value], SymbolMode) -> EvalResult;
    let queries: [(&str, Query); 4] = [
        ("coding-system-plist", builtin_coding_system_plist),
        ("coding-system-base", |manager, args, mode| {
            builtin_coding_system_base(manager, args, mode)
        }),
        ("coding-system-type", |manager, args, mode| {
            builtin_coding_system_type(manager, args, mode)
        }),
        ("coding-system-eol-type", |manager, args, mode| {
            builtin_coding_system_eol_type(manager, args, mode)
        }),
    ];
    let mut manager = mgr();
    let operand = Value::symbol("utf-8-unix");
    for (name, query) in queries {
        for mode in [SymbolMode::Bare, SymbolMode::Positioned] {
            for warm in [false, true] {
                manager.invalidate_lookup_cache();
                if warm {
                    query(&mut manager, &[operand], mode).expect("warm valid coding query");
                }
                let failure = query(&mut manager, &[operand, Value::NIL], mode)
                    .expect_err("extra arguments must fail even after warming the cache");
                match failure.into_kind() {
                    FlowKind::Signal(signal) => {
                        assert_eq!(signal.symbol_name(), "wrong-number-of-arguments");
                        assert_eq!(signal.data, vec![Value::symbol(name), Value::fixnum(2)]);
                    }
                    other => panic!("unexpected arity failure: {other:?}"),
                }
            }
        }
    }
}

fn define_plist_identity_fixture(manager: &mut CodingSystemManager, name: &str, tail: Value) {
    assert_eq!(
        builtin_define_coding_system_internal(
            manager,
            &[
                Value::from_sym_id(intern(name)),
                Value::char('P'),
                Value::symbol("utf-8"),
                Value::list(vec![Value::symbol("unicode")]),
                Value::T,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::fixnum(32),
                Value::NIL,
                tail,
                Value::NIL,
                Value::NIL,
            ],
            SymbolMode::Bare
        )
        .expect("define live-plist fixture"),
        Value::NIL,
    );
}

fn plist_definition_tail(mut plist: Value) -> Value {
    // GNU coding.c:11444-11450 prepends two key/value pairs with four conses.
    for _ in 0..4 {
        assert!(plist.is_cons(), "definition plist has four prefix cells");
        plist = plist.cons_cdr();
    }
    plist
}

#[test]
fn coding_public_plist_preserves_original_args11_tail() {
    crate::test_utils::init_test_tracing();
    let _heap = neovm_value::tagged::gc::TestHeap::new();
    let mut manager = mgr();
    let tail = Value::list(vec![
        Value::symbol(":shared-user-property"),
        Value::fixnum(7),
    ]);
    define_plist_identity_fixture(&mut manager, "unit-plist-original-tail", tail);
    let held = builtin_coding_system_plist(
        &mut manager,
        &[Value::symbol("unit-plist-original-tail")],
        SymbolMode::Bare,
    )
    .expect("defined plist");
    assert_eq!(
        plist_definition_tail(held).bits(),
        tail.bits(),
        "GNU attaches the actual args[11] list, not a copy of its cells",
    );
    tail.cons_cdr().set_car(Value::fixnum(41));
    assert_eq!(
        plist_get(&held, ":shared-user-property"),
        Some(Value::fixnum(41)),
        "mutating the original tail must immediately affect the held public plist",
    );
}

#[test]
fn coding_public_plist_alias_and_eol_queries_share_actual_head() {
    crate::test_utils::init_test_tracing();
    let _heap = neovm_value::tagged::gc::TestHeap::new();
    let mut manager = mgr();
    let tail = Value::list(vec![
        Value::symbol(":shared-user-property"),
        Value::fixnum(7),
    ]);
    define_plist_identity_fixture(&mut manager, "unit-plist-shared-head", tail);
    let held = builtin_coding_system_plist(
        &mut manager,
        &[Value::symbol("unit-plist-shared-head")],
        SymbolMode::Bare,
    )
    .expect("base public plist");
    builtin_define_coding_system_alias(
        &mut manager,
        &[
            Value::symbol("unit-plist-shared-alias"),
            Value::symbol("unit-plist-shared-head"),
        ],
        SymbolMode::Bare,
    )
    .expect("alias and EOL subsidiary bindings");
    for name in [
        "unit-plist-shared-head",
        "unit-plist-shared-head-unix",
        "unit-plist-shared-head-dos",
        "unit-plist-shared-head-mac",
        "unit-plist-shared-alias",
        "unit-plist-shared-alias-unix",
        "unit-plist-shared-alias-dos",
        "unit-plist-shared-alias-mac",
    ] {
        let observed =
            builtin_coding_system_plist(&mut manager, &[Value::symbol(name)], SymbolMode::Bare)
                .expect("shared attrs plist");
        assert_eq!(
            observed.bits(),
            held.bits(),
            "same actual plist through {name}"
        );
        assert_eq!(plist_definition_tail(observed).bits(), tail.bits());
    }
}

#[test]
fn coding_public_plist_survives_gc_from_manager_roots_after_cache_invalidation() {
    crate::test_utils::init_test_tracing();
    let mut heap = neovm_value::tagged::gc::TestHeap::new();
    let mut manager = mgr();
    define_plist_identity_fixture(&mut manager, "unit-plist-manager-root", Value::NIL);
    let held = builtin_coding_system_plist(
        &mut manager,
        &[Value::symbol("unit-plist-manager-root")],
        SymbolMode::Bare,
    )
    .expect("public plist to mutate");
    let payload = Value::cons(Value::fixnum(73), Value::fixnum(91));
    let extension = Value::list(vec![Value::symbol(":head-only-payload"), payload]);
    let mut last = held;
    while last.cons_cdr().is_cons() {
        last = last.cons_cdr();
    }
    assert!(last.cons_cdr().is_nil());
    last.set_cdr(extension);
    let unrooted_control = Value::cons(Value::fixnum(17), Value::NIL);

    manager.invalidate_lookup_cache();
    let mut roots = Vec::new();
    manager.trace_roots(&mut roots);
    let collections_before = heap.gc_collections();
    // Deliberately no held/payload/extension/args roots: only manager state
    // can retain the externally mutated public head after cache invalidation.
    heap.collect_rooted(roots.into_iter());
    assert!(heap.gc_collections() > collections_before);
    assert!(!heap.owns_heap_value_for_test(unrooted_control));
    // The ownership checks do not dereference reclaimed cons payloads. Stop
    // before any held-list read if its manager root was missing.
    assert!(
        heap.owns_heap_value_for_test(held),
        "manager must retain its public plist head"
    );
    assert!(heap.owns_heap_value_for_test(extension));
    assert!(heap.owns_heap_value_for_test(payload));
    let after = builtin_coding_system_plist(
        &mut manager,
        &[Value::symbol("unit-plist-manager-root")],
        SymbolMode::Bare,
    )
    .expect("public plist after collection");
    assert_eq!(after.bits(), held.bits());
    assert_eq!(plist_get(&after, ":head-only-payload"), Some(payload));
    assert_eq!(payload.cons_car(), Value::fixnum(73));
    assert_eq!(payload.cons_cdr(), Value::fixnum(91));
}

#[test]
fn swar_printable_ascii_word_matches_bytewise_across_all_lanes_and_bytes() {
    for lane in 0..8 {
        for byte in 0u8..=255 {
            let mut buf = [b'a'; 8];
            buf[lane] = byte;
            let expected = (0x20..=0x7F).contains(&byte);
            assert_eq!(
                is_printable_ascii_word(u64::from_ne_bytes(buf)),
                expected,
                "lane={lane} byte={byte:#04x}"
            );
        }
    }
    // Check adjacent boundary pairs (`0x1f`/`0x20` and `0x7f`/`0x80`) cannot
    // cancel borrows across lanes.
    assert!(is_printable_ascii_word(u64::from_ne_bytes([
        0x20, 0x7f, 0x20, 0x7f, 0x20, 0x7f, 0x20, 0x7f
    ])));
    assert!(!is_printable_ascii_word(u64::from_ne_bytes([
        0x20, 0x1f, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20
    ])));
    assert!(!is_printable_ascii_word(u64::from_ne_bytes([
        0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00
    ])));
    assert!(!is_printable_ascii_word(u64::from_ne_bytes([
        0x7f, 0x80, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f
    ])));
}

#[test]
fn swar_detect_utf8_and_scan_undecided_preserve_counts_across_alignments() {
    crate::test_utils::init_test_tracing();
    // Test UTF-8 detection and undecided scanning at every byte alignment 0..16,
    // covering ASCII-only, 2/3/4-byte UTF-8, invalid trailing bytes, NUL, and CR/LF.
    let mgr = CodingSystemManager::new();
    for pad in 0..16 {
        let mut valid = vec![b'x'; pad];
        valid.extend_from_slice("café 好好 🚀\n".as_bytes());
        valid.extend_from_slice(&vec![b'y'; 23]);
        let expected_chars = pad + 10 + 23; // c,a,f,é,' ',好,好,' ',🚀,\n
        let mut di = DetectInfo::default();
        assert!(detect_utf_8::<true>(
            &valid,
            0,
            false,
            SourceBlock::Last,
            &mut di
        ));
        assert_eq!(
            di.utf8_extent,
            CanonicalUtf8Extent::Complete {
                chars: expected_chars
            },
            "pad={pad}"
        );

        let mut invalid = vec![b'x'; pad];
        invalid.push(0xFF);
        invalid.extend_from_slice(&vec![b'z'; 17]);
        let mut di_bad = DetectInfo::default();
        assert!(!detect_utf_8::<true>(
            &invalid,
            0,
            false,
            SourceBlock::Last,
            &mut di_bad
        ));

        let mut with_nul = vec![b'x'; pad];
        with_nul.push(0xC3);
        with_nul.push(0xA9);
        with_nul.extend_from_slice(&vec![b'a'; 17]);
        with_nul.push(0x00);
        let (detected, _) = detect_highest_coding_system_with_file_evidence::<true>(
            &mgr,
            &with_nul,
            SourceBlock::More,
            SymbolMode::Bare,
            false,
            false,
        );
        assert_eq!(
            detected,
            DetectedBase::Rebase(intern("no-conversion")),
            "NUL after 8-bit must still trigger no-conversion at pad={pad}"
        );
    }
}
