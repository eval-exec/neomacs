use super::*;
use neovm_value::intern::intern;

use neovm_edit::buffer::{BufferManager, EmacsByteRange, LispCharPos1};
use neovm_edit::emacs_core::edit_host::EditVariableRead;
use neovm_value::emacs_char::EmacsChar;
use neovm_value::error::LispCondition;
use neovm_value::error::{expect_args, expect_max_args, expect_min_args};
use neovm_value::heap_types::LispString;
use neovm_value::intern::WellKnown;
use num_enum::{IntoPrimitive, TryFromPrimitive};
use std::collections::{HashMap, HashSet};
use std::ptr;
use strum::{EnumString, IntoStaticStr};

use neovm_eval::emacs_core::eval::Context;
use neovm_text::emacs_core::coding::*;
use neovm_value::error::EvalResult;
use neovm_value::tagged::value::SymbolMode;
use neovm_value::value::Value;
use neovm_value::value::list_to_vec;

use neovm_text::emacs_core::coding::ISO2022_KEY_INITIAL;
use neovm_value::error::FlowKind;

#[test]
fn positioned_coding_predicate_and_check_preserve_policy_and_operand() {
    let mut ctx = crate::test_utils::new_context();
    let coding = positioned(&mut ctx, "utf-8-unix");
    for mode in [SymbolMode::Bare, SymbolMode::Positioned] {
        assert_eq!(
            builtin_coding_system_p(ctx.coding_systems(), vec![coding], mode).unwrap(),
            Value::bool_val(mode == SymbolMode::Positioned)
        );
    }
    assert_eq!(
        builtin_check_coding_system(ctx.coding_systems(), vec![coding], SymbolMode::Positioned)
            .unwrap(),
        coding,
        "GNU coding.c:8668 returns the original argument"
    );
    wrong_symbol_operand(
        builtin_check_coding_system(ctx.coding_systems(), vec![coding], SymbolMode::Bare),
        coding,
    );
    let invalid = positioned(&mut ctx, "issue-554-no-coding-system");
    let error =
        builtin_check_coding_system(ctx.coding_systems(), vec![invalid], SymbolMode::Positioned)
            .unwrap_err();
    match error.into_kind() {
        FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "coding-system-error");
            assert_eq!(signal.data, vec![invalid]);
        }
        other => panic!("expected coding-system-error, got {other:?}"),
    }
}

#[test]
fn positioned_coding_metadata_cache_never_bypasses_disabled_symbol_checks() {
    let mut ctx = crate::test_utils::new_context();
    let coding = positioned(&mut ctx, "utf-8-unix");
    let bare = Value::symbol("utf-8-unix");
    type Query = fn(&mut CodingSystemManager, Vec<Value>, SymbolMode) -> EvalResult;
    let operations: [Query; 3] = [
        builtin_coding_system_plist,
        |manager, args, mode| builtin_coding_system_base(manager, args, mode),
        |manager, args, mode| builtin_coding_system_type(manager, args, mode),
    ];
    for operation in operations {
        // Populate with a bare key, then take the positioned lookup and error
        // paths. Cache hits must implement the same SYMBOLP policy as misses.
        let expected = operation(ctx.coding_systems_mut(), vec![bare], SymbolMode::Bare).unwrap();
        let observed = operation(
            ctx.coding_systems_mut(),
            vec![coding],
            SymbolMode::Positioned,
        )
        .unwrap();
        assert!(neovm_value::value::equal_value(&expected, &observed, 0));
        wrong_symbol_operand(
            operation(ctx.coding_systems_mut(), vec![coding], SymbolMode::Bare),
            coding,
        );
    }
    assert_eq!(
        builtin_coding_system_eol_type(ctx.coding_systems(), &vec![coding], SymbolMode::Positioned)
            .unwrap(),
        Value::fixnum(0)
    );
    assert_eq!(
        builtin_coding_system_eol_type(ctx.coding_systems(), &vec![coding], SymbolMode::Bare)
            .unwrap(),
        Value::NIL
    );
    assert!(
        builtin_coding_system_aliases(
            ctx.coding_systems_mut(),
            vec![coding],
            SymbolMode::Positioned
        )
        .unwrap()
        .is_cons()
    );
    wrong_symbol_operand(
        builtin_coding_system_aliases(ctx.coding_systems_mut(), vec![coding], SymbolMode::Bare),
        coding,
    );
}

#[test]
fn positioned_nil_coding_queries_are_independent_of_raw_nil_cache_order() {
    let mut ctx = crate::test_utils::new_context();
    let positioned_nil = positioned(&mut ctx, "nil");
    let mut changed = Vec::new();
    let coding_error = |result: EvalResult| match result {
        Err(error) => match error.into_kind() {
            FlowKind::Signal(signal) => {
                signal.symbol_name() == "coding-system-error" && signal.data == vec![positioned_nil]
            }
            _ => false,
        },
        Ok(_) => false,
    };
    type Query = fn(&mut CodingSystemManager, Vec<Value>, SymbolMode) -> EvalResult;
    let operations: [(&str, Query); 3] = [
        ("base", |manager, args, mode| {
            builtin_coding_system_base(manager, args, mode)
        }),
        ("plist", builtin_coding_system_plist),
        ("type", |manager, args, mode| {
            builtin_coding_system_type(manager, args, mode)
        }),
    ];
    for (name, operation) in operations {
        assert!(
            coding_error(operation(
                ctx.coding_systems_mut(),
                vec![positioned_nil],
                SymbolMode::Positioned
            )),
            "the uncached positioned-NIL query must preserve its actual operand: {name}"
        );
        operation(
            ctx.coding_systems_mut(),
            vec![Value::NIL],
            SymbolMode::Positioned,
        )
        .expect("raw NIL has its operation-specific query rule");
        if !coding_error(operation(
            ctx.coding_systems_mut(),
            vec![positioned_nil],
            SymbolMode::Positioned,
        )) {
            changed.push(name);
        }
    }
    let before = builtin_coding_system_eol_type(
        ctx.coding_systems(),
        &[positioned_nil],
        SymbolMode::Positioned,
    )
    .expect("uncached positioned-NIL EOL query");
    assert!(before.is_nil());
    builtin_coding_system_eol_type(ctx.coding_systems(), &[Value::NIL], SymbolMode::Positioned)
        .expect("raw NIL EOL query");
    let after = builtin_coding_system_eol_type(
        ctx.coding_systems(),
        &[positioned_nil],
        SymbolMode::Positioned,
    )
    .expect("cached positioned-NIL EOL query");
    if before != after {
        changed.push("eol");
    }
    assert!(
        changed.is_empty(),
        "raw NIL cache entries changed positioned-NIL queries: {changed:?}"
    );
}

#[test]
fn positioned_coding_property_keys_and_hook_values_honor_mode() {
    let mut ctx = crate::test_utils::new_context();
    let coding = positioned(&mut ctx, "utf-8-unix");
    let property = positioned(&mut ctx, ":post-read-conversion");
    let hook = positioned(&mut ctx, "issue-554-hook");
    assert_eq!(
        builtin_coding_system_put(
            ctx.coding_systems_mut(),
            vec![coding, property, hook],
            SymbolMode::Positioned,
        )
        .unwrap(),
        hook
    );
    assert_eq!(
        builtin_coding_system_get(
            ctx.coding_systems_mut(),
            vec![coding, property],
            SymbolMode::Positioned,
        )
        .unwrap(),
        hook
    );
    wrong_symbol_operand(
        builtin_coding_system_put(
            ctx.coding_systems_mut(),
            vec![
                Value::symbol("utf-8-unix"),
                Value::symbol(":post-read-conversion"),
                hook,
            ],
            SymbolMode::Bare,
        ),
        hook,
    );
    for name in [":decode-translation-table", ":encode-translation-table"] {
        let property = positioned(&mut ctx, name);
        assert_eq!(
            builtin_coding_system_put(
                ctx.coding_systems_mut(),
                vec![coding, property, hook],
                SymbolMode::Positioned,
            )
            .unwrap(),
            hook
        );
        wrong_symbol_operand(
            builtin_coding_system_put(
                ctx.coding_systems_mut(),
                vec![
                    Value::symbol("utf-8-unix"),
                    Value::from_sym_id(intern(name)),
                    hook,
                ],
                SymbolMode::Bare,
            ),
            hook,
        );
    }
}

#[test]
fn positioned_coding_definition_resolves_nested_symbol_inputs() {
    let mut ctx = crate::test_utils::new_context();
    let name = positioned(&mut ctx, "issue-554-defined");
    let coding_type = positioned(&mut ctx, "utf-8");
    let charset = positioned(&mut ctx, "ascii");
    let hook = positioned(&mut ctx, "issue-554-hook");
    let eol = positioned(&mut ctx, "unix");
    let key = positioned(&mut ctx, ":issue-554-property");
    let mut args = definition(name, coding_type, charset, hook, eol);
    args[11] = Value::list(vec![key, Value::fixnum(7)]);
    assert_eq!(
        builtin_define_coding_system_internal(
            ctx.coding_systems_mut(),
            args.clone(),
            SymbolMode::Positioned
        )
        .unwrap(),
        Value::NIL
    );
    let info = ctx.coding_systems().get("issue-554-defined").unwrap();
    assert_eq!(info.coding_type, intern("utf-8"));
    assert_eq!(info.charset_list.as_slice(), &[intern("ascii")]);
    assert_eq!(info.post_read_conversion, Some(intern("issue-554-hook")));
    assert_eq!(info.pre_write_conversion, Some(intern("issue-554-hook")));
    assert_eq!(info.eol_type, EolType::Unix);
    let plist =
        builtin_coding_system_plist(ctx.coding_systems_mut(), vec![name], SymbolMode::Positioned)
            .expect("public positioned property list");
    assert_eq!(
        neovm_value::plist::plist_get_swp(plist, &key, true),
        Some(Value::fixnum(7)),
    );
    let names = ctx
        .coding_systems()
        .definition_publication_names(name.as_symbol_id(SymbolMode::Positioned).unwrap())
        .expect("completed positioned definition");
    // SAFETY: registration is complete; this noncalling recorder only writes
    // coding metadata values/properties, preserving canonical dispatch state.
    unsafe {
        ctx.obarray_view_mut().with_legacy_value_write(|obarray| {
            let mut vars = crate::emacs_core::eval::VariableStore::new(obarray, None);
            record_lisp_coding_system_names(&mut vars, &names);
        });
    }
    let names = ctx
        .obarray()
        .symbol_value_copied("coding-system-list")
        .unwrap();
    assert!(
        list_to_vec(&names)
            .unwrap()
            .contains(&Value::symbol("issue-554-defined"))
    );
    wrong_symbol_operand(
        builtin_define_coding_system_internal(
            ctx.coding_systems_mut(),
            args.clone(),
            SymbolMode::Bare,
        ),
        name,
    );
    args[0] = Value::symbol("issue-554-bare-name");
    wrong_symbol_operand(
        builtin_define_coding_system_internal(ctx.coding_systems_mut(), args, SymbolMode::Bare),
        coding_type,
    );
}

#[test]
fn positioned_coding_alias_priority_and_terminal_setters_honor_mode() {
    let mut ctx = crate::test_utils::new_context();
    let alias = positioned(&mut ctx, "issue-554-alias");
    let coding = positioned(&mut ctx, "utf-8-unix");
    builtin_define_coding_system_alias(
        ctx.coding_systems_mut(),
        vec![alias, coding],
        SymbolMode::Positioned,
    )
    .unwrap();
    assert_eq!(
        ctx.coding_systems().resolve("issue-554-alias"),
        ctx.coding_systems().resolve("utf-8-unix")
    );
    wrong_symbol_operand(
        builtin_define_coding_system_alias(
            ctx.coding_systems_mut(),
            vec![alias, coding],
            SymbolMode::Bare,
        ),
        alias,
    );
    builtin_set_coding_system_priority(
        ctx.coding_systems_mut(),
        vec![coding],
        SymbolMode::Positioned,
    )
    .unwrap();
    wrong_symbol_operand(
        builtin_set_coding_system_priority(
            ctx.coding_systems_mut(),
            vec![coding],
            SymbolMode::Bare,
        ),
        coding,
    );
    builtin_set_keyboard_coding_system(
        ctx.coding_systems_mut(),
        vec![coding],
        SymbolMode::Positioned,
    )
    .unwrap();
    builtin_set_terminal_coding_system(
        ctx.coding_systems_mut(),
        vec![coding],
        SymbolMode::Positioned,
    )
    .unwrap();
    assert_eq!(
        ctx.coding_systems().keyboard_coding_sym(),
        intern("utf-8-unix")
    );
    assert_eq!(
        ctx.coding_systems().terminal_coding_sym(),
        intern("utf-8-unix")
    );
    wrong_symbol_operand(
        builtin_set_keyboard_coding_system(
            ctx.coding_systems_mut(),
            vec![coding],
            SymbolMode::Bare,
        ),
        coding,
    );
    wrong_symbol_operand(
        builtin_set_terminal_coding_system(
            ctx.coding_systems_mut(),
            vec![coding],
            SymbolMode::Bare,
        ),
        coding,
    );
}

#[test]
fn positioned_coding_region_list_and_eol_helper_honor_mode() {
    let mut ctx = crate::test_utils::new_context();
    let coding = positioned(&mut ctx, "us-ascii");
    let source = Value::string("é");
    let args = vec![source, Value::NIL, Value::list(vec![coding])];
    ctx.symbols_with_pos_enabled = true;
    let result = builtin_check_coding_systems_region(&mut ctx, args.clone()).unwrap();
    let entry = result.cons_car();
    assert_eq!(entry.cons_car(), coding);
    assert_eq!(entry.cons_cdr().cons_car(), Value::fixnum(0));
    ctx.symbols_with_pos_enabled = false;
    assert!(builtin_check_coding_systems_region(&mut ctx, args).is_err());
    let undecided = positioned(&mut ctx, "utf-8");
    assert_eq!(
        coding_inherit_eol_type_unix(ctx.coding_systems(), undecided, SymbolMode::Positioned),
        Value::symbol("utf-8-unix")
    );
    assert_eq!(
        coding_inherit_eol_type_unix(ctx.coding_systems(), undecided, SymbolMode::Bare),
        undecided
    );
}

#[test]
fn positioned_coding_iso_descriptors_and_quoting_style_honor_mode() {
    let mut ctx = crate::test_utils::new_context();
    let charset = positioned(&mut ctx, "ascii");
    let mut info = CodingSystemInfo::new("issue-554-iso", "iso-2022", 'I', EolType::Unix);
    info.int_properties.insert(
        ISO2022_KEY_INITIAL,
        Value::vector(vec![charset, Value::NIL, Value::NIL, Value::NIL]),
    );
    info.int_properties.insert(
        ISO2022_KEY_REQUEST,
        Value::list(vec![Value::cons(charset, Value::fixnum(0))]),
    );
    info.int_properties
        .insert(ISO2022_KEY_FLAGS, Value::fixnum(0));
    let enabled = iso2022_spec(&info, SymbolMode::Positioned).unwrap();
    assert_eq!(enabled.initial[0], Some(intern("ascii")));
    assert_eq!(enabled.request, vec![(intern("ascii"), 0)]);
    let disabled = iso2022_spec(&info, SymbolMode::Bare).unwrap();
    assert_eq!(disabled.initial[0], None);
    assert!(disabled.request.is_empty());
    let style = positioned(&mut ctx, "grave");
    assert_eq!(
        TextQuotingStyle::from_symbol_value(style, SymbolMode::Positioned),
        Some(TextQuotingStyle::Grave)
    );
    assert_eq!(
        TextQuotingStyle::from_symbol_value(style, SymbolMode::Bare),
        None
    );
}

/// PEER 5790 W1a: every name the coding-system define path publishes on the
/// `coding-system-list` VARIABLE is an obarray member. GNU creates the
/// `-unix`/`-dos`/`-mac` subsidiaries with `intern`
/// (src/coding.c:10968-10984), while the port created the ids in the name
/// registry only.
#[test]
fn coding_system_subsidiaries_are_obarray_members() {
    let mut ctx = crate::test_utils::new_context();
    let args = definition(
        Value::symbol("issue-5790-subsidiary"),
        Value::symbol("utf-8"),
        Value::symbol("ascii"),
        Value::NIL,
        Value::NIL,
    );
    assert_eq!(
        builtin_define_coding_system_internal(
            ctx.coding_systems_mut(),
            args.clone(),
            SymbolMode::Bare,
        )
        .expect("register actual subsidiary fixture"),
        Value::NIL,
    );
    let names = ctx
        .coding_systems()
        .definition_publication_names(args[0].as_symbol_id(SymbolMode::Bare).unwrap())
        .expect("completed subsidiary definition");
    // SAFETY: registration is complete; this noncalling recorder writes
    // coding metadata values/properties and obarray membership, preserving
    // canonical dispatch state.
    unsafe {
        ctx.obarray_view_mut().with_legacy_value_write(|obarray| {
            let mut vars = crate::emacs_core::eval::VariableStore::new(obarray, None);
            record_lisp_coding_system_names(&mut vars, &names);
        });
    }
    let variable_names = list_to_vec(
        &ctx.obarray()
            .symbol_value_copied("coding-system-list")
            .expect("coding-system-list must be bound after a definition"),
    )
    .expect("coding-system-list is a proper list");
    for name in [
        "issue-5790-subsidiary",
        "issue-5790-subsidiary-unix",
        "issue-5790-subsidiary-dos",
        "issue-5790-subsidiary-mac",
    ] {
        let id = intern(name);
        assert!(
            ctx.obarray().is_global_member(id),
            "{name} must be an obarray member (GNU interns every coding-system-list entry)"
        );
        assert!(
            variable_names.contains(&Value::from_sym_id(intern(name))),
            "{name} missing from the coding-system-list variable"
        );
    }
}

/// PEER 5799 W2: GNU's `define-coding-system-alias` also creates the
/// alias's `-unix`/`-dos`/`-mac` subsidiaries and maps each to the base's
/// corresponding subsidiary (`Fdefine_coding_system_alias`,
/// src/coding.c:11581-11606). They are Lisp-visible coding systems and
/// obarray members with the base name and matching eol type.
#[test]
fn coding_system_alias_subsidiaries_are_created_and_members() {
    let mut ctx = crate::test_utils::new_context();
    ctx.eval_str("(define-coding-system-alias 'peer-5799-alias 'utf-8)")
        .expect("alias definition");
    for name in [
        "peer-5799-alias",
        "peer-5799-alias-unix",
        "peer-5799-alias-dos",
        "peer-5799-alias-mac",
    ] {
        assert!(
            ctx.obarray().is_global_member(intern(name)),
            "{name} must be an obarray member"
        );
    }
    let result = ctx
        .eval_str(
            r#"(list
                 (and (memq 'peer-5799-alias-unix coding-system-list) t)
                 (coding-system-base 'peer-5799-alias-unix)
                 (coding-system-eol-type 'peer-5799-alias-unix)
                 (coding-system-base 'peer-5799-alias-dos)
                 (coding-system-eol-type 'peer-5799-alias-dos)
                 (coding-system-base 'peer-5799-alias-mac)
                 (coding-system-eol-type 'peer-5799-alias-mac))"#,
        )
        .expect("alias subsidiary queries");
    assert_eq!(
        list_to_vec(&result),
        Some(vec![
            Value::T,
            Value::symbol("utf-8"),
            Value::fixnum(0),
            Value::symbol("utf-8"),
            Value::fixnum(1),
            Value::symbol("utf-8"),
            Value::fixnum(2),
        ])
    );
}

fn positioned(ctx: &mut Context, name: &str) -> Value {
    // SAFETY: test-only owner-thread heap setup through the non-swappable mutable accessor contract; the view is used in place for allocation/policy and is never swapped or moved across Worlds.
    unsafe { ctx.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::from_sym_id(intern(name)), Value::fixnum(11))
}

fn wrong_symbol_operand(result: EvalResult, operand: Value) {
    let error = result.expect_err("disabled positioned symbols must fail CHECK_SYMBOL");
    match error.into_kind() {
        FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "wrong-type-argument");
            assert_eq!(signal.data, vec![Value::symbol("symbolp"), operand]);
        }
        other => panic!("expected symbolp condition, got {other:?}"),
    }
}

fn definition(
    name: Value,
    coding_type: Value,
    charset: Value,
    hook: Value,
    eol: Value,
) -> Vec<Value> {
    vec![
        name,
        Value::fixnum(i64::from(b'U')),
        coding_type,
        Value::list(vec![charset]),
        Value::T,
        Value::NIL,
        Value::NIL,
        hook,
        hook,
        Value::fixnum(i64::from(b'?')),
        Value::NIL,
        Value::NIL,
        eol,
    ]
}

#[test]
fn coding_plist_cache_is_independent_of_explicit_symbol_mode_order() {
    let mut ctx = crate::test_utils::new_context();
    let name = Value::symbol("issue-coding-cache-mode");
    let little = positioned(&mut ctx, "little");
    let mut args = definition(
        name,
        Value::symbol("utf-16"),
        Value::symbol("ascii"),
        Value::NIL,
        Value::symbol("unix"),
    );
    args[11] = Value::list(vec![Value::symbol(":endian"), little]);
    args.extend([Value::NIL, little]);
    builtin_define_coding_system_internal(ctx.coding_systems_mut(), args, SymbolMode::Positioned)
        .expect("define positioned UTF-16 metadata");
    let query = |manager: &mut CodingSystemManager, mode| {
        builtin_coding_system_plist(manager, vec![name], mode).expect("coding plist")
    };
    for (first, second) in [
        (SymbolMode::Bare, SymbolMode::Positioned),
        (SymbolMode::Positioned, SymbolMode::Bare),
    ] {
        // This is cache transparency, not an assertion that reconstruction's
        // mode-dependent cold answer is GNU's canonical stored plist.
        ctx.coding_systems().invalidate_lookup_cache();
        let cold = query(ctx.coding_systems_mut(), second);
        ctx.coding_systems().invalidate_lookup_cache();
        query(ctx.coding_systems_mut(), first);
        let after_other_mode = query(ctx.coding_systems_mut(), second);
        assert!(
            neovm_value::value::equal_value(&cold, &after_other_mode, 0),
            "{first:?} populated an answer used incorrectly by {second:?}",
        );
    }
}

#[test]
fn coding_public_plist_positioned_alias_and_subsidiary_preserve_shared_definition_tail() {
    let mut ctx = crate::test_utils::new_context();
    let name = positioned(&mut ctx, "issue-positioned-plist-shared");
    let alias = positioned(&mut ctx, "issue-positioned-plist-alias");
    let key = positioned(&mut ctx, ":positioned-plist-payload");
    let tail = Value::list(vec![key, Value::fixnum(19)]);
    let mut args = definition(
        name,
        Value::symbol("utf-8"),
        Value::symbol("ascii"),
        Value::NIL,
        Value::NIL,
    );
    args[11] = tail;
    args.push(Value::NIL);
    builtin_define_coding_system_internal(ctx.coding_systems_mut(), args, SymbolMode::Positioned)
        .expect("positioned definition");
    let held =
        builtin_coding_system_plist(ctx.coding_systems_mut(), vec![name], SymbolMode::Positioned)
            .expect("positioned coding plist");
    let mut actual_tail = held;
    for _ in 0..4 {
        assert!(actual_tail.is_cons());
        actual_tail = actual_tail.cons_cdr();
    }
    assert_eq!(actual_tail.bits(), tail.bits());
    builtin_define_coding_system_alias(
        ctx.coding_systems_mut(),
        vec![alias, name],
        SymbolMode::Positioned,
    )
    .expect("positioned alias binding");
    for operand in [
        name,
        alias,
        Value::symbol("issue-positioned-plist-alias-dos"),
    ] {
        let observed = builtin_coding_system_plist(
            ctx.coding_systems_mut(),
            vec![operand],
            SymbolMode::Positioned,
        )
        .expect("shared plist through positioned input or subsidiary");
        assert_eq!(observed.bits(), held.bits());
    }
}

#[test]
fn native_pending_coding_plist_preserves_boot_keyword_identity_after_unintern() {
    // A native Context has the complete default registry, without Lisp
    // loadup eagerly materializing its public plists. GNU's definition-time
    // plist retains QCname (process.c:8873, coding.c:12242); mule.el:1004
    // likewise attaches the keyword object before any later unintern.
    let mut ctx = crate::test_utils::new_context();
    let old_name = ctx
        .eval_str(r#"(intern-soft ":name")"#)
        .expect("the original boot keyword is present");
    assert!(old_name.as_bare_symbol_id().is_some());
    ctx.set_variable("f3-native-old-name", old_name);
    assert_eq!(
        ctx.eval_str(
            r#"(progn
              (unintern f3-native-old-name nil)
              (null (intern-soft ":name")))"#,
        )
        .expect("unintern the old keyword before the first public plist read"),
        Value::T,
        "the fixture must begin with no canonical :name member"
    );

    let head = ctx
        .eval_str("(coding-system-plist 'cp65001)")
        .expect("materialize native UTF-8 attrs through an alias");
    assert!(head.is_cons());
    assert_eq!(
        neovm_value::plist::plist_get(head, &old_name),
        Some(Value::symbol("utf-8")),
        "the first lazy plist must retain the original keyword and its UTF-8 value"
    );
    assert_eq!(
        ctx.eval_str(r#"(null (intern-soft ":name"))"#)
            .expect("inspect membership without interning the spelling"),
        Value::T,
        "materialization must not reintern the removed keyword"
    );
    for name in ["utf-8", "utf-8-dos", "cp65001"] {
        let observed = builtin_coding_system_plist(
            ctx.coding_systems_mut(),
            vec![Value::symbol(name)],
            SymbolMode::Bare,
        )
        .expect("query the shared native attrs");
        assert_eq!(observed.bits(), head.bits(), "same head through {name}");
    }
    let no_conversion = builtin_coding_system_plist(
        ctx.coding_systems_mut(),
        vec![Value::symbol("no-conversion")],
        SymbolMode::Bare,
    )
    .expect("materialize the C-defined native plist");
    assert_eq!(
        neovm_value::plist::plist_get(no_conversion, &old_name),
        Some(Value::symbol("no-conversion")),
        "the C-init recipe must also retain the original QCname"
    );
    assert_eq!(
        ctx.eval_str(r#"(null (intern-soft ":name"))"#)
            .expect("inspect membership after both lazy recipes"),
        Value::T,
    );
}
