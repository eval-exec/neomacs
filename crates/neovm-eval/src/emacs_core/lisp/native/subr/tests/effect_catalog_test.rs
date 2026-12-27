use super::super::effect_parallel::{
    ADMITTED, CatalogRow, ParallelCatalogError, canonical_parallel_error,
};
use super::*;
use crate::emacs_core::bytecode::Op;
use crate::emacs_core::eval::{Context, lookup_global_subr_entry};
use crate::emacs_core::subr::leaf;
use neovm_value::intern::{intern, resolve_sym};
use neovm_value::value::list_to_vec;
use std::collections::{BTreeMap, HashSet};

#[test]
fn pentry_catalog_covers_every_installed_subr_opcode_leaf_and_alias() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let primitive_names = INVENTORY
        .iter()
        .filter(|entry| entry.kind == CatalogKind::Primitive)
        .map(|entry| entry.name)
        .collect::<HashSet<_>>();
    let mut installed = HashSet::new();
    for (id, _) in ctx.obarray.iter_symbols() {
        if lookup_global_subr_entry(id).is_some() {
            let name = resolve_sym(id);
            assert!(
                primitive_names.contains(name),
                "unclassified installed subr: {name}"
            );
            installed.insert(name);
        }
    }
    assert!(!installed.is_empty());
    // Main added chrome controls and replaced subrp's macro registration.
    // Check both active installation and the cold World classification.
    for name in [
        "neomacs-set-scroll-indicators",
        "neomacs-set-extra-spacing",
        "subrp",
    ] {
        assert!(
            installed.contains(name),
            "missing rebased primitive: {name}"
        );
        let row = INVENTORY
            .iter()
            .find(|entry| entry.kind == CatalogKind::Primitive && entry.name == name)
            .expect("rebased primitive has a cold inventory row");
        assert_eq!(row.authority, Authority::World);
    }

    // Generated exhaustive matches are compiled against the real enums. Tables
    // have one source row per variant, including the trap opcode and opcode leaves.
    let opcode_names = OPCODES
        .iter()
        .map(|(name, _)| *name)
        .collect::<HashSet<_>>();
    assert_eq!(opcode_names.len(), OPCODES.len());
    assert!(opcode_names.contains("TrapOutOfRangeConstant"));
    assert_eq!(
        opcode_class(&Op::TrapOutOfRangeConstant(0)),
        ParallelClass::Scalar
    );
    for (name, class) in OPCODES {
        let row = INVENTORY
            .iter()
            .find(|row| row.kind == CatalogKind::Opcode && row.name == *name)
            .expect("opcode inventory row");
        assert_eq!(*class, row.class, "opcode class {name}");
    }
    assert_eq!(LEAVES.len(), leaf::LEAVES.len());
    let leaf_names = LEAVES.iter().map(|(name, _)| *name).collect::<HashSet<_>>();
    assert_eq!(leaf_names.len(), leaf::LeafId::COUNT);
    for declaration in leaf::LEAVES {
        assert!(leaf_names.contains(format!("{:?}", declaration.id).as_str()));
        let expected = match declaration.id {
            leaf::LeafId::Gethash => ParallelClass::Sealed(SealedAuthority::HashRead),
            leaf::LeafId::Keywordp | leaf::LeafId::SymbolName => {
                ParallelClass::Sealed(SealedAuthority::CanonicalSymbol)
            }
            _ => ParallelClass::World,
        };
        assert_eq!(leaf_class(declaration.id), expected);
    }
    for (name, class) in LEAVES {
        let row = INVENTORY
            .iter()
            .find(|row| row.kind == CatalogKind::Leaf && row.name == *name)
            .expect("leaf inventory row");
        assert_eq!(*class, row.class, "leaf class {name}");
    }

    // Runtime alias names cannot grant permanent authority. The same current
    // target resolver covers aliases created after the build inventory.
    ctx.obarray
        .set_symbol_function("pentry-alias-1", Value::symbol("null"));
    ctx.obarray
        .set_symbol_function("pentry-alias-2", Value::symbol("pentry-alias-1"));
    assert_eq!(
        alias_authority(&ctx, "pentry-alias-2"),
        Some(Authority::World)
    );
    assert_eq!(
        current_alias_target(&ctx, "pentry-alias-2"),
        AliasTarget::Native("null")
    );
    ctx.obarray
        .set_symbol_function("pentry-alias-1", Value::symbol("set-marker"));
    assert_eq!(
        alias_authority(&ctx, "pentry-alias-2"),
        Some(Authority::World)
    );
    assert_eq!(
        current_alias_target(&ctx, "pentry-alias-2"),
        AliasTarget::Native("set-marker")
    );
    ctx.obarray
        .set_symbol_function("pentry-alias-1", Value::symbol("pentry-alias-2"));
    assert_eq!(
        current_alias_target(&ctx, "pentry-alias-2"),
        AliasTarget::Cycle
    );
    assert_eq!(
        alias_authority(&ctx, "pentry-alias-2"),
        Some(Authority::World)
    );
    assert_eq!(
        alias_authority(&ctx, "pentry-unbound-alias"),
        Some(Authority::World)
    );
    assert_eq!(
        alias_target_authority(AliasTarget::Native("pentry-unknown-native")),
        None
    );
    assert_eq!(
        alias_target_authority(AliasTarget::Interpreted),
        Some(Authority::World)
    );
    assert!(
        INVENTORY
            .iter()
            .all(|entry| entry.authority == Authority::World)
    );
    eprintln!(
        "pentry inventory: installed_subrs={} source_primitives={} bytecode_opcodes={} leaves={} aliases={}",
        installed.len(),
        primitive_names.len(),
        OPCODES.len(),
        LEAVES.len(),
        INVENTORY
            .iter()
            .filter(|row| row.kind == CatalogKind::Alias)
            .count()
    );
}

fn current_alias_target(ctx: &Context, name: &str) -> AliasTarget<'static> {
    let mut id = intern(name);
    let mut visited = HashSet::new();
    while visited.insert(id) {
        let Some(value) = ctx.obarray.symbol_function_id(id) else {
            return AliasTarget::Void;
        };
        if let Some(next) = value.as_bare_symbol_id() {
            id = next;
        } else if value.is_subr() {
            return AliasTarget::Native(resolve_sym(value.as_subr_id().expect("subr identity")));
        } else {
            return AliasTarget::Interpreted;
        }
    }
    AliasTarget::Cycle
}

fn alias_authority(ctx: &Context, name: &str) -> Option<Authority> {
    alias_target_authority(current_alias_target(ctx, name))
}

/// Inspect reader output, independently of the generator's line-oriented
/// extraction. These are source diagnostics; runtime authority follows cells.
fn quoted_symbol(value: Value) -> Option<&'static str> {
    let expression = list_to_vec(&value)?;
    if expression.len() == 2
        && matches!(
            expression[0].as_bare_symbol_name(),
            Some("quote" | "function")
        )
    {
        expression[1].as_bare_symbol_name()
    } else {
        None
    }
}

#[test]
fn pentry_catalog_shipped_alias_rows_match_lisp_reader_forms() {
    let ctx = Context::new(crate::test_utils::unit_runtime());
    let path = neomacs_infra::crate_root!().join("../../lisp/subr.el");
    let source = std::fs::read_to_string(path).expect("shipped subr.el source");
    // This only reads repository Lisp; it evaluates no forms.
    let forms = crate::emacs_core::value_reader::read_all(&source, ctx.variables())
        .expect("read shipped subr.el forms");
    let mut declared = BTreeMap::new();
    for form in forms {
        let Some(expression) = list_to_vec(&form) else {
            continue;
        };
        if expression
            .first()
            .and_then(|head| head.as_bare_symbol_name())
            != Some("defalias")
        {
            continue;
        }
        assert!(expression.len() >= 3, "complete top-level defalias form");
        let name = quoted_symbol(expression[1]).expect("literal top-level alias name");
        let target = quoted_symbol(expression[2]);
        assert!(
            declared.insert(name, target).is_none(),
            "duplicate alias {name}"
        );
    }
    let mut generated = BTreeMap::new();
    for row in INVENTORY
        .iter()
        .filter(|row| row.kind == CatalogKind::Alias)
    {
        assert_eq!(row.source, "lisp/subr.el");
        assert!(generated.insert(row.name, row.target).is_none());
    }
    assert!(!declared.is_empty());
    assert_eq!(
        generated, declared,
        "complete shipped alias source registry"
    );
}

fn parallel_rows() -> Vec<CatalogRow<'static>> {
    INVENTORY
        .iter()
        .map(|entry| CatalogRow {
            kind: entry.kind,
            name: entry.name,
            class: entry.class,
            variant: entry.variant,
            alias_target: entry.target,
        })
        .collect()
}

fn parallel_class_of(name: &str) -> ParallelClass {
    INVENTORY
        .iter()
        .find(|entry| entry.kind == CatalogKind::Primitive && entry.name == name)
        .unwrap_or_else(|| panic!("missing primitive {name}"))
        .class
}

fn parallel_variant_of(kind: CatalogKind, name: &str) -> Option<ParallelVariant> {
    INVENTORY
        .iter()
        .find(|entry| entry.kind == kind && entry.name == name)
        .unwrap_or_else(|| panic!("missing {kind:?} {name}"))
        .variant
}

#[test]
fn pentry_catalog_parallel_tables_are_dense_and_canonical() {
    assert_eq!(PARALLEL_CLASSES.len(), INVENTORY.len());
    assert_eq!(PARALLEL_VARIANTS.len(), INVENTORY.len());
    for (index, entry) in INVENTORY.iter().enumerate() {
        assert_eq!(
            entry.class, PARALLEL_CLASSES[index],
            "class row {}",
            entry.name
        );
        assert_eq!(
            entry.variant, PARALLEL_VARIANTS[index],
            "variant row {}",
            entry.name
        );
    }
    let rows = parallel_rows();
    canonical_parallel_error(&rows, ADMITTED)
        .expect("checked-in table equals the canonical P3 classification");
    let (mut world, mut sealed, mut scalar) = (0, 0, 0);
    for entry in INVENTORY {
        match entry.class {
            ParallelClass::World => world += 1,
            ParallelClass::Sealed(_) => sealed += 1,
            ParallelClass::Scalar => scalar += 1,
        }
    }
    // Post-P3 World registrations (clipboard primitives, hash-table/sxhash
    // Bcall leaves, xwidget-webkit builtins, and the `Obsolete` and
    // `InvalidOpcode` opcodes). Sealed and scalar stay put.
    assert_eq!((world, sealed, scalar), (1_692, 40, 34));
    eprintln!(
        "parallel catalog: entries={} world={} sealed={} scalar={} typed_variants={} declarations={}",
        INVENTORY.len(),
        world,
        sealed,
        scalar,
        PARALLEL_VARIANTS
            .iter()
            .filter(|variant| variant.is_some())
            .count(),
        ADMITTED.len()
    );
}

#[test]
fn pentry_catalog_parallel_aliases_inherit_resolved_targets() {
    let alias_class = |name: &str| {
        INVENTORY
            .iter()
            .find(|entry| entry.kind == CatalogKind::Alias && entry.name == name)
            .unwrap_or_else(|| panic!("missing alias {name}"))
            .class
    };
    assert_eq!(alias_class("not"), ParallelClass::Scalar);
    assert_eq!(
        alias_class("error-type"),
        ParallelClass::Sealed(SealedAuthority::ConsFieldRead)
    );
    assert_eq!(
        alias_class("rplaca"),
        ParallelClass::Sealed(SealedAuthority::ConsFieldWrite)
    );
    assert_eq!(
        alias_class("rplacd"),
        ParallelClass::Sealed(SealedAuthority::ConsFieldWrite)
    );
    // World targets, a missing literal target and a target that is not a
    // primitive row all stay World, exactly as in P3.
    assert_eq!(alias_class("sxhash"), ParallelClass::World);
    assert_eq!(alias_class("ctl-x-4-prefix"), ParallelClass::World);
    assert_eq!(alias_class("error-slot-value"), ParallelClass::World);
    assert_eq!(
        alias_target_class(AliasTarget::Native("null")),
        Some(ParallelClass::Scalar)
    );
    assert_eq!(
        alias_target_class(AliasTarget::Native("car")),
        Some(ParallelClass::Sealed(SealedAuthority::ConsFieldRead))
    );
    assert_eq!(
        alias_target_class(AliasTarget::Native("pentry-unknown-native")),
        None
    );
    assert_eq!(
        alias_target_class(AliasTarget::Interpreted),
        Some(ParallelClass::World)
    );
}

#[test]
fn pentry_catalog_parallel_typed_variants_are_exactly_designated() {
    assert_eq!(
        parallel_variant_of(CatalogKind::Opcode, "Return"),
        Some(ParallelVariant::Return(ReturnDisposition::OwnerLocal))
    );
    for (name, access) in [
        ("VarRef", PlainVarAccess::Ref),
        ("VarSet", PlainVarAccess::Set),
        ("VarBind", PlainVarAccess::Bind),
        ("Unbind", PlainVarAccess::Unbind),
    ] {
        assert_eq!(
            parallel_variant_of(CatalogKind::Opcode, name),
            Some(ParallelVariant::PlainVar(access))
        );
    }
    for (kind, name) in [
        (CatalogKind::Opcode, "Add"),
        (CatalogKind::Opcode, "Add1"),
        (CatalogKind::Opcode, "Eqlsign"),
        (CatalogKind::Primitive, "+"),
        (CatalogKind::Primitive, "mod"),
        (CatalogKind::Primitive, "abs"),
        (CatalogKind::Primitive, "logand"),
        (CatalogKind::Primitive, "ash"),
    ] {
        assert_eq!(
            parallel_variant_of(kind, name),
            Some(ParallelVariant::Arith(ArithOperands::Numeric))
        );
    }
    let typed = INVENTORY
        .iter()
        .filter(|entry| entry.variant.is_some())
        .count();
    assert_eq!(typed, 42);
    assert_eq!(
        ADMITTED
            .iter()
            .filter(|declaration| declaration.variant.is_some())
            .count(),
        42
    );
    // E4 refines the executor split; the canonical P3 class stays World.
    for entry in INVENTORY.iter().filter(|entry| entry.variant.is_some()) {
        assert_eq!(entry.class, ParallelClass::World, "{}", entry.name);
    }
    assert_eq!(
        parallel_class_of("car"),
        ParallelClass::Sealed(SealedAuthority::ConsFieldRead)
    );
}

#[test]
fn pentry_catalog_parallel_gate_rejects_a_class_flip() {
    let rows = parallel_rows();

    // One Sealed declaration flipped to Scalar no longer agrees with the
    // generated table.
    let mut flipped_declarations = ADMITTED.to_vec();
    let car = flipped_declarations
        .iter_mut()
        .find(|declaration| declaration.kind == CatalogKind::Primitive && declaration.name == "car")
        .expect("car declaration");
    car.class = ParallelClass::Scalar;
    car.variant = None;
    assert!(matches!(
        canonical_parallel_error(&rows, &flipped_declarations),
        Err(ParallelCatalogError::DeclarationMismatch {
            kind: CatalogKind::Primitive,
            name: "car"
        })
    ));

    // If the generator applied that flip, car and its alias leave the
    // canonical Sealed total and the gate fails.
    let mut flipped_rows = rows.clone();
    for row in &mut flipped_rows {
        if row.name == "car" || row.name == "error-type" {
            row.class = ParallelClass::Scalar;
        }
    }
    assert!(matches!(
        canonical_parallel_error(&flipped_rows, &flipped_declarations),
        Err(ParallelCatalogError::CountMismatch {
            what: "canonical Sealed names",
            expected: 40,
            found: 38
        })
    ));

    // A new World registration defaults in but must be reviewed into the
    // canonical totals (POST_P3_WORLD_REGISTRATIONS) before the gate passes.
    let mut extended = rows.clone();
    extended.push(CatalogRow {
        kind: CatalogKind::Primitive,
        name: "pentry-new-registration",
        class: ParallelClass::World,
        variant: None,
        alias_target: None,
    });
    assert!(matches!(
        canonical_parallel_error(&extended, ADMITTED),
        Err(ParallelCatalogError::CountMismatch {
            what: "canonical names",
            ..
        })
    ));

    // A row claiming Sealed without an evidence-bearing declaration fails.
    let mut silent = rows.clone();
    let nconc = silent
        .iter_mut()
        .find(|row| row.kind == CatalogKind::Opcode && row.name == "Nconc")
        .expect("Nconc row");
    nconc.class = ParallelClass::Sealed(SealedAuthority::ConsFieldWrite);
    assert!(matches!(
        canonical_parallel_error(&silent, ADMITTED),
        Err(ParallelCatalogError::UndeclaredClass {
            kind: CatalogKind::Opcode,
            name: "Nconc"
        })
    ));
}

#[test]
fn pentry_catalog_parallel_dispatch_rows_are_dense_and_canonical() {
    use crate::emacs_core::subr::effect_schema::{
        INLINED_NATIVE_OPS, ParallelArm, WorldSplit, dispatch_arm,
    };

    assert_eq!(PARALLEL_DISPATCH.len(), INVENTORY.len());
    for (index, entry) in INVENTORY.iter().enumerate() {
        let slot = PARALLEL_DISPATCH[index];
        assert_eq!(
            slot.arm,
            dispatch_arm(entry.class, entry.variant).expect("valid class/variant pair"),
            "arm row {} ({:?})",
            entry.name,
            entry.kind
        );
        let call_free =
            entry.kind == CatalogKind::Primitive && INLINED_NATIVE_OPS.contains(&entry.name);
        assert_eq!(
            slot.reentry,
            if call_free {
                super::super::effect_schema::FastPathReentry::CannotReenter
            } else {
                super::super::effect_schema::FastPathReentry::MayReenter
            },
            "reentry row {} ({:?})",
            entry.name,
            entry.kind
        );
    }

    // The generated exhaustive opcode/leaf projections carry the typed arms
    // the executor consumes; a plain World site keeps the escape.
    assert_eq!(
        opcode_dispatch(&Op::Return).arm,
        ParallelArm::World(WorldSplit::Return(
            super::super::effect_schema::ReturnDisposition::OwnerLocal
        ))
    );
    assert_eq!(
        opcode_dispatch(&Op::VarRef(0)).arm,
        ParallelArm::World(WorldSplit::PlainVar(
            super::super::effect_schema::PlainVarAccess::Ref
        ))
    );
    assert_eq!(
        opcode_dispatch(&Op::Add1).arm,
        ParallelArm::World(WorldSplit::Arith(
            super::super::effect_schema::ArithOperands::Numeric
        ))
    );
    assert_eq!(
        opcode_dispatch(&Op::Car).arm,
        ParallelArm::Sealed(SealedAuthority::ConsFieldRead)
    );
    assert_eq!(
        opcode_dispatch(&Op::Call(0)).arm,
        ParallelArm::World(WorldSplit::Escape)
    );
    assert_eq!(
        leaf_dispatch(leaf::LeafId::Gethash).arm,
        ParallelArm::Sealed(SealedAuthority::HashRead)
    );
    assert_eq!(
        leaf_dispatch(leaf::LeafId::Nthcdr).arm,
        ParallelArm::World(WorldSplit::Escape)
    );
}

/// The checked-in generated mappings enumerate every variant and carry no
/// wildcard, which is the shape the E0004 mutation fixture
/// (`tests/pentry_ui/exhaustive_mapping_new_variant.rs`) pins: a new enum
/// variant without regeneration fails to compile instead of defaulting.
#[test]
fn pentry_catalog_generated_dispatch_mappings_have_no_wildcard() {
    let source = include_str!("../effect_inventory.inc");
    for function in [
        "opcode_dispatch",
        "leaf_dispatch",
        "opcode_class",
        "leaf_class",
    ] {
        let start = source
            .find(&format!("fn {function}("))
            .unwrap_or_else(|| panic!("{function} must be generated"));
        let body = &source[start..];
        let end = body
            .find("\n}\n")
            .unwrap_or_else(|| panic!("{function} must be complete"));
        assert!(
            !body[..end].contains("_ =>"),
            "{function} must enumerate every closed-enum variant (E0004 mutation fixture)"
        );
    }
}

/// r7 B9 (lead #22394): `require`, `load` and `autoload-do-load` must stay
/// World-class. A World-class call runs its whole body inside the serial
/// turn, which is released only at a ParkWait, where GNU releases its
/// global lock. That turn is what serializes loads across owners (the
/// shared `Vloads_in_progress` / `require_nesting_list` assume it). The
/// `LoadTurn` witness pins it in the types: the load and require bodies take
/// one, and `Context::with_load_turn` is its only mint (B9 Part 2,
/// `load_turn_contracts`). A reclassification that let a load body run
/// outside the turn fails here first.
#[test]
fn load_entry_points_stay_world_class_so_the_turn_serializes_loads() {
    for name in ["require", "load", "autoload-do-load"] {
        assert_eq!(parallel_class_of(name), ParallelClass::World, "{name}");
    }
}
