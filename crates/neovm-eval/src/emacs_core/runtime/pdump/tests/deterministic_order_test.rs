//! Dump ordering is independent of runtime map layout, including heap visits.
//!
//! One Context owns each test's live Values. Rebuilding manager maps reuses the
//! same keys and object graphs; it changes only insertion/capacity/RandomState.
//! Compare the real converter's section bytes AND heap descriptors, so sorting
//! an already encoded manager cannot hide nondeterministic first-visit IDs.

use super::{
    Context, autoloads_image, coding_system_image, convert, face_image, object_value_codec,
    runtime_managers_image, types,
};
use crate::emacs_core::autoload::{AutoloadEntry, AutoloadManager, AutoloadType};
use crate::emacs_core::eval::data::face::{Face, FaceTable};
use crate::emacs_core::eval::interactive_registry::{InteractiveRegistry, InteractiveSpec};
use neovm_text::emacs_core::coding::{
    AliasList, CodingAttrsSnapshot, CodingSpecSnapshot, CodingSystemInfo, CodingSystemManager,
    EolType, FixedEol, RegisteredEol, RegistrySnapshot,
};
use neovm_value::heap_types::LispString;
use neovm_value::intern::intern;
use neovm_value::value::Value;
use std::collections::HashMap;
use std::hash::Hash;
use strum::IntoEnumIterator;

#[derive(Clone, Copy, strum::EnumIter)]
enum MapLayout {
    Forward,
    Reverse,
    RotatedWithSpareCapacity,
}

fn rebuild<K: Clone + Eq + Hash, V: Clone>(entries: &[(K, V)], layout: MapLayout) -> HashMap<K, V> {
    let mut entries = entries.to_vec();
    let capacity = match layout {
        MapLayout::Forward => entries.len(),
        MapLayout::Reverse => {
            entries.reverse();
            entries.len()
        }
        MapLayout::RotatedWithSpareCapacity => {
            let shift = entries.len() / 3;
            entries.rotate_left(shift);
            entries.len() * 4
        }
    };
    let mut map = HashMap::with_capacity(capacity);
    map.extend(entries);
    map
}

fn heap_bytes(state: &types::DumpContextState) -> Vec<u8> {
    let mut bytes = Vec::new();
    for object in &state.tagged_heap.objects {
        object_value_codec::write_heap_object(&mut bytes, object)
            .expect("encode real dumped object");
    }
    bytes
}

fn assert_same_snapshot(
    baseline: &mut Option<(Vec<u8>, Vec<u8>)>,
    state: &types::DumpContextState,
    section: Vec<u8>,
) {
    let heap = heap_bytes(state);
    if let Some((expected_section, expected_heap)) = baseline {
        assert_eq!(
            &heap, expected_heap,
            "map layout must not alter first-visit heap IDs or object contents"
        );
        assert_eq!(
            &section, expected_section,
            "manager serialization must not depend on map iteration order"
        );
    } else {
        *baseline = Some((section, heap));
    }
}

fn coding_info(name: neovm_value::intern::SymId, label: &str) -> CodingSystemInfo {
    CodingSystemInfo {
        name,
        coding_type: intern("raw-text"),
        mnemonic: 'D'.into(),
        eol_type: EolType::Unix,
        ascii_compatible_p: true,
        charset_list: vec![intern("latin-iso8859-1"), intern("ascii")],
        post_read_conversion: None,
        pre_write_conversion: None,
        default_char: None,
        for_unibyte: false,
        properties: HashMap::from([(
            intern("pdump-order-doc"),
            Value::list(vec![Value::string(label), Value::fixnum(7)]),
        )]),
        int_properties: HashMap::new(),
    }
}

fn coding_attrs(info: CodingSystemInfo) -> CodingAttrsSnapshot {
    CodingAttrsSnapshot {
        base_name: info.name,
        coding_type: info.coding_type,
        mnemonic: info.mnemonic,
        ascii_compatible_p: info.ascii_compatible_p,
        charset_list: info.charset_list,
        post_read_conversion: info.post_read_conversion,
        pre_write_conversion: info.pre_write_conversion,
        default_char: info.default_char,
        for_unibyte: info.for_unibyte,
        properties: info.properties,
        int_properties: info.int_properties,
        bootstrap_recipe: None,
    }
}

fn coding_snapshot(systems: &[(neovm_value::intern::SymId, CodingSystemInfo)]) -> RegistrySnapshot {
    RegistrySnapshot {
        attrs: systems
            .iter()
            .map(|(_, info)| coding_attrs(info.clone()))
            .collect(),
        specs: systems
            .iter()
            .enumerate()
            .map(|(index, (name, _))| CodingSpecSnapshot {
                attrs_index: index,
                eol: RegisteredEol::Fixed(FixedEol::Unix),
                aliases: AliasList::Pending(vec![*name]),
            })
            .collect(),
        bindings: systems
            .iter()
            .enumerate()
            .map(|(index, (name, _))| (*name, index))
            .collect(),
        definition_order: systems.iter().map(|(name, _)| *name).collect(),
        priority: Vec::new(),
        keyboard_coding: None,
        terminal_coding: None,
        sjis_coding: None,
        big5_coding: None,
    }
}

#[test]
fn deterministic_order_coding_registry_preserves_priority_and_alias_sequences() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let systems: Vec<_> = (0..16)
        .map(|index| {
            let name = intern(&format!("pdump-order-coding-{index}"));
            (
                name,
                coding_info(name, &format!("coding documentation {index}")),
            )
        })
        .collect();
    let aliases: Vec<_> = systems
        .iter()
        .enumerate()
        .map(|(index, (name, _))| (intern(&format!("pdump-order-alias-{index}")), *name))
        .collect();
    let alias_order: Vec<_> = systems
        .iter()
        .enumerate()
        .map(|(index, (name, _))| (*name, vec![aliases[index].0, *name]))
        .collect();
    let priority = vec![systems[9].0, systems[2].0, systems[8].0];
    let mut baseline = None;
    for layout in MapLayout::iter() {
        let mut snapshot = coding_snapshot(&systems);
        for (index, (_, sequence)) in alias_order.iter().enumerate() {
            snapshot.specs[index].aliases = AliasList::Pending(sequence.clone());
            snapshot.bindings.push((aliases[index].0, index));
        }
        snapshot.bindings = rebuild(&snapshot.bindings, layout).into_iter().collect();
        snapshot.priority = priority.clone();
        *eval.coding_systems = CodingSystemManager::from_registry_snapshot(snapshot)
            .expect("restore equivalent registry with a different binding map layout");
        let state = convert::dump_evaluator(&eval);
        assert_eq!(
            state.coding_systems.priority_syms,
            priority
                .iter()
                .map(|id| types::DumpSymId(id.to_raw()))
                .collect::<Vec<_>>()
        );
        for (name, sequence) in &alias_order {
            let spec_index = state
                .coding_systems
                .bindings
                .iter()
                .find(|(id, _)| id.0 == name.to_raw())
                .expect("coding binding retained")
                .1 as usize;
            let types::DumpAliasList::Pending(dumped) =
                &state.coding_systems.specs[spec_index].aliases
            else {
                panic!("unobserved aliases remain pending");
            };
            assert_eq!(
                dumped,
                &sequence
                    .iter()
                    .map(|id| types::DumpSymId(id.to_raw()))
                    .collect::<Vec<_>>()
            );
        }
        assert_same_snapshot(
            &mut baseline,
            &state,
            coding_system_image::coding_system_section_bytes(&state.coding_systems)
                .expect("encode coding manager"),
        );
    }
}

#[test]
fn deterministic_order_coding_properties_are_ordered_before_heap_encoding() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let name = intern("pdump-order-single-coding");
    let mut info = coding_info(name, "single coding");
    let properties: Vec<_> = (0..16)
        .map(|index| {
            (
                intern(&format!("pdump-order-property-{index}")),
                Value::vector(vec![Value::string(format!("property {index}"))]),
            )
        })
        .collect();
    let integer_properties: Vec<_> = (0..16)
        .map(|index| {
            (
                index,
                Value::list(vec![Value::string(format!("integer property {index}"))]),
            )
        })
        .collect();

    let mut baseline = None;
    for layout in MapLayout::iter() {
        info.properties = rebuild(&properties, layout);
        info.int_properties = rebuild(&integer_properties, layout);
        let mut snapshot = coding_snapshot(&[(name, info.clone())]);
        snapshot.priority = vec![name];
        *eval.coding_systems = CodingSystemManager::from_registry_snapshot(snapshot)
            .expect("restore coding properties with a different map layout");
        let state = convert::dump_evaluator(&eval);
        assert_same_snapshot(
            &mut baseline,
            &state,
            coding_system_image::coding_system_section_bytes(&state.coding_systems)
                .expect("encode value-bearing coding properties"),
        );
    }
}

#[test]
fn deterministic_order_autoloads_preserve_callback_and_loaded_file_sequences() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let entries: Vec<_> = (0..16)
        .map(|index| {
            (
                intern(&format!("pdump-order-autoload-{index}")),
                AutoloadEntry {
                    file: LispString::from_utf8(&format!("library-{index}")),
                    docstring: Some(LispString::from_utf8(&format!("autoload {index}"))),
                    interactive: index % 2 == 0,
                    autoload_type: AutoloadType::Function,
                },
            )
        })
        .collect();
    let callbacks: Vec<_> = (0..16)
        .map(|index| {
            (
                format!("after-library-{index}"),
                Value::vector(vec![Value::string(format!("callback {index}"))]),
            )
        })
        .collect();
    let mut baseline = None;
    for layout in MapLayout::iter() {
        let mut manager = AutoloadManager::new();
        for (name, entry) in rebuild(&entries, layout) {
            manager.register_symbol(name, entry);
        }
        for (file, callback) in rebuild(&callbacks, layout) {
            manager.add_after_load(&file, Value::fixnum(20));
            manager.add_after_load(&file, Value::fixnum(10));
            manager.add_after_load(&file, callback);
        }
        manager.mark_loaded("z-loaded-before-a");
        manager.mark_loaded("a-loaded-after-z");
        *eval.autoloads = manager;
        let state = convert::dump_evaluator(&eval);
        assert_eq!(
            state
                .autoloads
                .loaded_files
                .iter()
                .map(|file| file.data.as_slice())
                .collect::<Vec<_>>(),
            vec![
                b"z-loaded-before-a".as_slice(),
                b"a-loaded-after-z".as_slice()
            ]
        );
        for (_, callbacks) in &state.autoloads.after_load_lisp {
            assert!(matches!(
                callbacks.as_slice(),
                [
                    types::DumpValue::Int(20),
                    types::DumpValue::Int(10),
                    types::DumpValue::Vector(_)
                ]
            ));
        }
        assert_same_snapshot(
            &mut baseline,
            &state,
            autoloads_image::autoloads_section_bytes(&state.autoloads).expect("encode autoloads"),
        );
    }
}

#[test]
fn deterministic_order_faces_are_ordered_before_value_encoding() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let faces: Vec<_> = (0..16)
        .map(|index| {
            let name = format!("pdump-order-face-{index}");
            intern(&name);
            (
                name,
                Face {
                    family: Some(Value::string(format!("family {index}"))),
                    doc: Some(Value::string(format!("face documentation {index}"))),
                    ..Face::default()
                },
            )
        })
        .collect();
    let mut baseline = None;
    for layout in MapLayout::iter() {
        *eval.face_table_mut() = FaceTable::from_dump(rebuild(&faces, layout));
        let state = convert::dump_evaluator(&eval);
        assert_same_snapshot(
            &mut baseline,
            &state,
            face_image::face_table_section_bytes(&state.face_table).expect("encode faces"),
        );
    }
}

#[test]
fn deterministic_order_runtime_interactive_specs_are_ordered_before_value_encoding() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let specs: Vec<_> = (0..16)
        .map(|index| {
            (
                intern(&format!("pdump-order-command-{index}")),
                InteractiveSpec::from_value(Value::list(vec![Value::string(format!(
                    "interactive {index}"
                ))])),
            )
        })
        .collect();
    let mut baseline = None;
    for layout in MapLayout::iter() {
        *eval.interactive = InteractiveRegistry::from_dump(rebuild(&specs, layout));
        let state = convert::dump_evaluator(&eval);
        let managers = runtime_managers_image::RuntimeManagersState::from_context_state(&state);
        assert_same_snapshot(
            &mut baseline,
            &state,
            runtime_managers_image::runtime_managers_section_bytes(&managers)
                .expect("encode runtime managers"),
        );
    }
}

fn assert_gc_forwarding(eval: &Context) {
    use neovm_value::forward::LispFwdType;
    assert_eq!(
        eval.obarray.forward_type(intern("gc-elapsed")),
        Some(LispFwdType::Obj)
    );
    assert_eq!(
        eval.obarray.forward_type(intern("gcs-done")),
        Some(LispFwdType::Int)
    );
}

fn assert_live_snapshot_gc_values(state: &types::DumpContextState, elapsed: f64, count: i64) {
    let elapsed_symbol = state
        .obarray
        .symbols
        .iter()
        .find(|(id, _)| id.0 == intern("gc-elapsed").to_raw())
        .expect("gc-elapsed remains a residual forwarded symbol");
    let types::DumpSymbolVal::ObjForwarded(types::DumpValue::Float(reference)) =
        &elapsed_symbol.1.val
    else {
        panic!("gc-elapsed must retain its object-forwarded float arm");
    };
    assert!(matches!(
        state.tagged_heap.objects.get(reference.index as usize),
        Some(types::DumpHeapObject::Float(value)) if *value == elapsed
    ));
    let count_symbol = state
        .obarray
        .symbols
        .iter()
        .find(|(id, _)| id.0 == intern("gcs-done").to_raw())
        .expect("gcs-done remains a residual forwarded symbol");
    assert!(matches!(count_symbol.1.val,
        types::DumpSymbolVal::IntForwarded(types::DumpValue::Int(value)) if value == count));
}

#[test]
fn deterministic_order_restart_gc_stats_exclude_history_without_mutating_live_state() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // Ordinary names resembling the builtins are part of Lisp state, not
    // restart statistics. Allocate both historical floats before either dump.
    let historical_elapsed = [
        Value::make_float(0.017328728),
        Value::make_float(0.017198402),
    ];
    eval.set_variable("pdump-order-gc-elapsed", Value::make_float(7.25));
    eval.set_variable("pdump-order-gcs-done", Value::fixnum(93));
    // An ordinary reference to the SAME old float is semantic user data.
    // Keep it fixed across both runs; only the canonical GC root restarts.
    eval.set_variable("pdump-order-gc-history-reference", historical_elapsed[0]);
    let dir = tempfile::tempdir().expect("private dump directory");
    let first = dir.path().join("first.pdump");
    let second = dir.path().join("second.pdump");

    for (path, elapsed, count) in [
        (&first, historical_elapsed[0], 14),
        (&second, historical_elapsed[1], 29),
    ] {
        eval.set_variable("gc-elapsed", elapsed);
        eval.set_variable("gcs-done", Value::fixnum(count));
        assert_gc_forwarding(&eval);
        let live = convert::dump_evaluator(&eval);
        assert_live_snapshot_gc_values(&live, elapsed.as_float().expect("float fixture"), count);
        super::dump_to_file(&eval, path).expect("write restart image");
        // File-only normalization must never write through the live native
        // descriptor or silently redirect the original symbol to a plain slot.
        assert_gc_forwarding(&eval);
        assert_eq!(
            eval.obarray.symbol_value_copied("gc-elapsed"),
            Some(elapsed)
        );
        assert_eq!(
            eval.obarray.symbol_value_copied("gcs-done"),
            Some(Value::fixnum(count))
        );
        assert_live_snapshot_gc_values(
            &convert::dump_evaluator(&eval),
            elapsed.as_float().unwrap(),
            count,
        );
        assert_eq!(
            eval.obarray
                .symbol_value_copied("pdump-order-gc-history-reference")
                .and_then(|value| value.as_float()),
            Some(0.017328728),
            "restart normalization must not zero an ordinary reference in the live heap"
        );
    }
    assert_eq!(
        std::fs::read(&first).expect("first image"),
        std::fs::read(&second).expect("second image"),
        "complete restart image bytes, including heap/obarray, must not retain producer GC history"
    );

    let proof = eval.hooks_installed();
    drop(eval);
    let loaded =
        super::load_from_dump_with_proof(&second, proof).expect("load normalized restart image");
    assert_eq!(
        loaded
            .obarray
            .symbol_value_copied("pdump-order-gc-history-reference")
            .and_then(|value| value.as_float()),
        Some(0.017328728),
        "the image must preserve user references to the old elapsed object"
    );
    assert_gc_forwarding(&loaded);
    assert_eq!(
        loaded
            .obarray
            .symbol_value_copied("gc-elapsed")
            .and_then(|value| value.as_float()),
        Some(0.0)
    );
    assert_eq!(
        loaded
            .obarray
            .symbol_value_copied("gcs-done")
            .and_then(|value| value.as_fixnum()),
        Some(0)
    );
    assert_eq!(
        loaded
            .obarray
            .symbol_value_copied("pdump-order-gc-elapsed")
            .and_then(|value| value.as_float()),
        Some(7.25)
    );
    assert_eq!(
        loaded
            .obarray
            .symbol_value_copied("pdump-order-gcs-done")
            .and_then(|value| value.as_fixnum()),
        Some(93)
    );
}

#[test]
fn deterministic_order_overlay_serials_survive_dump_and_resume_the_counter() {
    use neovm_value::heap_types::{OverlayDataInit, OverlaySerial, OverlaySerialSource};

    const DETACHED_SERIAL: u64 = 1_000_000_101;
    const ATTACHED_SERIAL: u64 = 1_000_000_202;
    let preserved = |raw: u64| {
        OverlaySerialSource::Preserved(
            OverlaySerial::from_u64(raw).expect("test serials are non-zero"),
        )
    };

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval.edit.buffers.create_buffer("pdump-overlay-serial");
    let detached = Value::make_overlay(OverlayDataInit {
        serial: preserved(DETACHED_SERIAL),
        plist: Value::list(vec![Value::symbol("face"), Value::symbol("bold")]),
        buffer: None,
        start: 2,
        end: 9,
        front_advance: true,
        rear_advance: false,
    });
    let attached = Value::make_overlay(OverlayDataInit {
        serial: preserved(ATTACHED_SERIAL),
        plist: Value::NIL,
        buffer: Some(buffer),
        start: 1,
        end: 1,
        front_advance: false,
        rear_advance: true,
    });
    eval.edit
        .buffers
        .get_mut(buffer)
        .unwrap()
        .overlays_mut()
        .insert_overlay(attached);
    eval.set_variable("pdump-overlay-detached", detached);
    eval.set_variable("pdump-overlay-attached", attached);

    // Redisplay snapshots are observers: their cloned objects keep the
    // creation serial of the overlay they observe.
    let observer = eval
        .edit
        .buffers
        .get(buffer)
        .unwrap()
        .overlays()
        .snapshot_clone();
    let observer_values = observer.dump_overlays();
    assert_eq!(
        observer_values[0].as_overlay_data().unwrap().serial.get(),
        ATTACHED_SERIAL
    );

    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.pdump");
    let second = dir.path().join("second.pdump");
    super::dump_to_file(&eval, &first).unwrap();
    super::dump_to_file(&eval, &second).unwrap();
    assert_eq!(
        std::fs::read(&first).unwrap(),
        std::fs::read(&second).unwrap(),
        "serials are part of the image and must dump deterministically"
    );

    let proof = eval.hooks_installed();
    drop(eval);
    let mut loaded = super::load_from_dump_with_proof(&second, proof).unwrap();
    let a = loaded
        .obarray
        .symbol_value_copied("pdump-overlay-detached")
        .unwrap();
    let b = loaded
        .obarray
        .symbol_value_copied("pdump-overlay-attached")
        .unwrap();
    assert!(!neovm_value::value::eq_value(&a, &b));
    assert_eq!(a.as_overlay_data().unwrap().serial.get(), DETACHED_SERIAL);
    assert_eq!(b.as_overlay_data().unwrap().serial.get(), ATTACHED_SERIAL);
    let restored_buffer = loaded.edit.buffers.get(buffer).unwrap();
    for value in restored_buffer.overlays().dump_overlays() {
        assert_eq!(
            value.as_overlay_data().unwrap().serial.get(),
            ATTACHED_SERIAL
        );
    }

    // The restored World resumes minting above every preserved serial, so a
    // post-load overlay still sorts after every overlay that came from the
    // image.
    let fresh = loaded
        .eval_str("(make-overlay (point-min) (point-min))")
        .expect("create a fresh overlay after image load");
    assert!(fresh.as_overlay_data().unwrap().serial.get() > ATTACHED_SERIAL);
}

#[test]
fn deterministic_order_coding_definition_order_survives_dump_round_trip() {
    use neovm_text::emacs_core::coding::safe_coding_systems_for_text;
    use neovm_value::intern::resolve_sym;
    use neovm_value::tagged::value::SymbolMode;
    use neovm_value::value::list_to_vec;

    let coding_names = |value: Value| -> Vec<String> {
        list_to_vec(&value)
            .expect("coding candidate list")
            .into_iter()
            .map(|v| resolve_sym(v.as_bare_symbol_id().expect("coding symbol")).to_owned())
            .collect()
    };

    let mut eval = Context::new(crate::test_utils::unit_runtime());

    let mut z_fixed_unix = CodingSystemInfo::new("pdump-z-fixed-unix", "utf-8", 'Z', EolType::Unix);
    z_fixed_unix.charset_list = vec![intern("unicode")];
    eval.coding_systems.register(z_fixed_unix);

    let mut a_fixed = CodingSystemInfo::new("pdump-a-fixed", "utf-8", 'A', EolType::Unix);
    a_fixed.charset_list = vec![intern("unicode")];
    eval.coding_systems.register(a_fixed);

    let mut m_undec = CodingSystemInfo::new("pdump-m-undec", "utf-8", 'M', EolType::Undecided);
    m_undec.charset_list = vec![intern("unicode")];
    eval.coding_systems.register(m_undec);
    // Undecided registration already creates the shared subsidiary. A second
    // explicit registration would redefine it as an independent base coding,
    // which GNU correctly includes among canonical fallback candidates.
    {
        let graph = eval.coding_systems.registry_snapshot();
        let spec = |name| {
            let index = graph
                .bindings
                .iter()
                .find(|(symbol, _)| *symbol == intern(name))
                .expect("registered coding name")
                .1;
            &graph.specs[index]
        };
        let parent = spec("pdump-m-undec");
        let child = spec("pdump-m-undec-unix");
        assert_eq!(
            parent.attrs_index, child.attrs_index,
            "fixture must use the generated shared-attrs subsidiary"
        );
        assert_eq!(
            graph.attrs[child.attrs_index].base_name,
            intern("pdump-m-undec")
        );
        assert_eq!(child.eol, RegisteredEol::Fixed(FixedEol::Unix));
    }
    eval.coding_systems
        .add_alias("pdump-m-alias", "pdump-m-undec");

    let text = LispString::from_utf8("a😀");
    let before_order: Vec<String> = eval
        .coding_systems
        .dump_definition_order()
        .iter()
        .map(|id| resolve_sym(*id).to_owned())
        .collect();
    assert!(!before_order.is_empty());
    let before_candidates = coding_names(
        safe_coding_systems_for_text(&eval.coding_systems, None, &text, None, SymbolMode::Bare)
            .expect("pre-dump fallback candidates"),
    );
    assert_eq!(
        &before_candidates[..3],
        &["pdump-m-undec", "pdump-a-fixed", "pdump-z-fixed-unix"],
        "pre-dump fallback order must be reverse definition_order, not alphabetical or hash order"
    );

    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("coding-order-first.pdump");
    let second = dir.path().join("coding-order-second.pdump");
    super::dump_to_file(&eval, &first).unwrap();
    super::dump_to_file(&eval, &second).unwrap();
    assert_eq!(
        std::fs::read(&first).unwrap(),
        std::fs::read(&second).unwrap(),
        "coding definition_order must dump deterministically"
    );

    let proof = eval.hooks_installed();
    drop(eval);
    let mut loaded = super::load_from_dump_with_proof(&second, proof).unwrap();

    let after_order: Vec<String> = loaded
        .coding_systems
        .dump_definition_order()
        .iter()
        .map(|id| resolve_sym(*id).to_owned())
        .collect();
    assert_eq!(
        after_order, before_order,
        "pdump round-trip must preserve CodingSystemManager.definition_order verbatim"
    );
    let after_candidates = coding_names(
        safe_coding_systems_for_text(&loaded.coding_systems, None, &text, None, SymbolMode::Bare)
            .expect("post-dump fallback candidates"),
    );
    assert_eq!(
        after_candidates, before_candidates,
        "post-dump non-Lisp fallback candidate list must match pre-dump order exactly"
    );

    // Registering a fresh coding system after reload appends to definition_order,
    // so it leads the newest-first fallback list ahead of pre-dump entries.
    let mut post_load = CodingSystemInfo::new("pdump-b-post-load", "utf-8", 'B', EolType::Unix);
    post_load.charset_list = vec![intern("unicode")];
    loaded.coding_systems.register(post_load);
    let post_candidates = coding_names(
        safe_coding_systems_for_text(&loaded.coding_systems, None, &text, None, SymbolMode::Bare)
            .expect("post-register fallback candidates"),
    );
    assert_eq!(
        &post_candidates[..4],
        &[
            "pdump-b-post-load",
            "pdump-m-undec",
            "pdump-a-fixed",
            "pdump-z-fixed-unix",
        ]
    );
}

#[test]
fn coding_registry_dump_retains_detached_attrs_and_escaped_alias_head() {
    use neovm_text::emacs_core::coding::{
        builtin_coding_system_aliases, builtin_coding_system_plist, builtin_coding_system_put,
        builtin_define_coding_system_internal,
    };
    use neovm_value::plist::plist_get;
    use neovm_value::tagged::SymbolMode;
    use neovm_value::value::{eq_value, list_to_vec};

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // Bare unit Context has only the five C charsets; install Latin explicitly
    // (mule-conf.el:118) for the fixture's charset list.
    let mut latin_args = vec![Value::NIL; 17];
    latin_args[0] = Value::symbol("latin-iso8859-1");
    latin_args[1] = Value::fixnum(1);
    latin_args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
    latin_args[5] = Value::fixnum(65);
    latin_args[7] = Value::fixnum(129);
    latin_args[11] = Value::fixnum(160);
    neovm_text::emacs_core::charset::builtin_define_charset_internal(latin_args)
        .expect("define Latin charset for bare-context coding fixture");
    let base = intern("pdump-shared-coding");
    let alias = intern("pdump-shared-old-alias");
    let marker = intern(":pdump-spec-marker");
    let define = |eval: &mut Context, label: &str, marker_value: i64| {
        let doc = Value::list(vec![Value::string(label), Value::fixnum(7)]);
        let tail = Value::list(vec![
            Value::symbol("pdump-order-doc"),
            doc,
            Value::from_sym_id(marker),
            Value::fixnum(marker_value),
        ]);
        let args = vec![
            Value::from_sym_id(base),
            Value::fixnum(i64::from(b'D')),
            Value::symbol("raw-text"),
            Value::list(vec![
                Value::symbol("latin-iso8859-1"),
                Value::symbol("ascii"),
            ]),
            Value::T,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            tail,
            Value::symbol("unix"),
        ];
        assert_eq!(
            builtin_define_coding_system_internal(
                &mut eval.coding_systems,
                args,
                SymbolMode::Bare,
            )
            .expect("define the fixture with its actual public property tail"),
            Value::NIL,
        );
    };
    define(&mut eval, "old attrs", 1);
    eval.coding_systems
        .add_alias("pdump-shared-old-alias", "pdump-shared-coding");
    let held = builtin_coding_system_aliases(
        &mut eval.coding_systems,
        vec![Value::from_sym_id(alias)],
        SymbolMode::Bare,
    )
    .expect("materialize old spec's aliases");
    eval.set_variable("pdump-held-coding-aliases", held);

    define(&mut eval, "new attrs", 2);
    builtin_coding_system_put(
        &mut eval.coding_systems,
        vec![
            Value::from_sym_id(alias),
            Value::from_sym_id(marker),
            Value::fixnum(3),
        ],
        SymbolMode::Bare,
    )
    .expect("mutate detached old attrs through their retained alias");
    eval.coding_systems
        .add_alias("pdump-shared-later", "pdump-shared-old-alias");
    assert_eq!(list_to_vec(&held).expect("held aliases").len(), 3);

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("coding-spec-sharing.pdump");
    super::dump_to_file(&eval, &path).expect("dump both specs and shared alias value");
    let proof = eval.hooks_installed();
    drop(eval);
    let mut loaded = super::load_from_dump_with_proof(&path, proof).expect("load graph image");
    loaded
        .eval_str("(garbage-collect)")
        .expect("trace the restored graph");
    let restored = loaded.visible_variable_value_or_nil("pdump-held-coding-aliases");
    let old_aliases = builtin_coding_system_aliases(
        &mut loaded.coding_systems,
        vec![Value::from_sym_id(alias)],
        SymbolMode::Bare,
    )
    .expect("restored old aliases");
    let new_aliases = builtin_coding_system_aliases(
        &mut loaded.coding_systems,
        vec![Value::from_sym_id(base)],
        SymbolMode::Bare,
    )
    .expect("fresh definition has its own aliases");
    assert!(
        eq_value(&restored, &old_aliases),
        "Lisp and native edges must share the loaded cons head"
    );
    assert!(!eq_value(&restored, &new_aliases));

    for (name, expected_marker, expected_doc) in [(base, 2, "new attrs"), (alias, 3, "old attrs")] {
        let plist = builtin_coding_system_plist(
            &mut loaded.coding_systems,
            vec![Value::from_sym_id(name)],
            SymbolMode::Bare,
        )
        .expect("read the restored public plist");
        assert_eq!(
            plist_get(plist, &Value::from_sym_id(marker)),
            Some(Value::fixnum(expected_marker)),
        );
        let doc = plist_get(plist, &Value::symbol("pdump-order-doc"))
            .expect("the public plist retains its heap doc payload");
        let doc = list_to_vec(&doc).expect("doc payload is the original two-element list");
        assert_eq!(doc.len(), 2);
        assert_eq!(
            doc[0].as_lisp_string().expect("doc label").as_bytes(),
            expected_doc.as_bytes(),
        );
        assert_eq!(doc[1], Value::fixnum(7));
    }
    loaded
        .coding_systems
        .add_alias("pdump-shared-after-load", "pdump-shared-old-alias");
    assert_eq!(
        list_to_vec(&restored)
            .expect("same head sees post-load append")
            .len(),
        4
    );
}

#[test]
fn coding_registry_dump_preserves_public_plist_head_and_definition_tail() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.eval_str(
        r#"(progn
          (setq pdump-plist-payload (list 1 2)
                pdump-plist-tail
                (list :name 'pdump-plist-base
                      :probe pdump-plist-payload :external 10))
          (define-coding-system-internal
            'pdump-plist-base ?P 'raw-text nil t nil nil nil nil 32 nil
            pdump-plist-tail nil)
          (define-coding-system-alias 'pdump-plist-old-alias 'pdump-plist-base)
          (setq pdump-plist-held (coding-system-plist 'pdump-plist-base))
          t)"#,
    )
    .expect("define through the public internal entry point with a held plist tail");
    assert_eq!(
        eval.eval_str(
            r#"(and
              (eq pdump-plist-held (coding-system-plist 'pdump-plist-old-alias))
              (eq pdump-plist-held (coding-system-plist 'pdump-plist-base-dos))
              (eq (nthcdr 4 pdump-plist-held) pdump-plist-tail)
              (eq (plist-get pdump-plist-held :probe) pdump-plist-payload))"#,
        )
        .expect("inspect the original public plist graph"),
        Value::T,
        "aliases and EOL specs must share the head; the four-cell prefix must retain args[11]"
    );

    eval.eval_str(
        r#"(progn
          (define-coding-system-internal
            'pdump-plist-base ?N 'raw-text nil t nil nil nil nil 32 nil
            (list :name 'pdump-plist-base :external 99) 'unix)
          (coding-system-put 'pdump-plist-old-alias :put-only 30)
          (setcar pdump-plist-payload 6)
          (setcar (cdr (memq :external pdump-plist-tail)) 20)
          (garbage-collect)
          t)"#,
    )
    .expect("redefine only the base, mutate the retained attrs, and collect");
    assert_eq!(
        eval.eval_str(
            r#"(and
              (eq pdump-plist-held (coding-system-plist 'pdump-plist-old-alias))
              (eq pdump-plist-held (coding-system-plist 'pdump-plist-base-dos))
              (null (eq pdump-plist-held (coding-system-plist 'pdump-plist-base)))
              (eq (nthcdr 4 pdump-plist-held) pdump-plist-tail)
              (= (car (plist-get pdump-plist-held :probe)) 6)
              (= (plist-get pdump-plist-held :external) 20)
              (= (plist-get pdump-plist-tail :put-only) 30)
              (= (plist-get (coding-system-plist 'pdump-plist-base) :external) 99)
              (null (plist-get (coding-system-plist 'pdump-plist-base) :put-only)))"#,
        )
        .expect("inspect detached old attrs before dump"),
        Value::T,
        "put and external mutations must reach the same retained graph without changing the new base"
    );

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("coding-public-plist-sharing.pdump");
    super::dump_to_file(&eval, &path).expect("dump public heads and their Lisp-held tails");
    let proof = eval.hooks_installed();
    drop(eval);
    let mut loaded = super::load_from_dump_with_proof(&path, proof)
        .expect("restore the shared public plist graph");
    loaded
        .eval_str("(garbage-collect)")
        .expect("trace restored attrs and Lisp-held plist values");
    assert_eq!(
        loaded
            .eval_str(
                r#"(and
                  (eq pdump-plist-held (coding-system-plist 'pdump-plist-old-alias))
                  (eq pdump-plist-held (coding-system-plist 'pdump-plist-base-dos))
                  (null (eq pdump-plist-held (coding-system-plist 'pdump-plist-base)))
                  (eq (nthcdr 4 pdump-plist-held) pdump-plist-tail)
                  (eq (plist-get pdump-plist-held :probe) pdump-plist-payload)
                  (= (car pdump-plist-payload) 6)
                  (= (plist-get pdump-plist-held :external) 20)
                  (= (plist-get pdump-plist-held :put-only) 30))"#,
            )
            .expect("compare restored graph identity after GC"),
        Value::T,
        "the common dump encoder/decoder must preserve heads, shared tails, and nested values"
    );
    assert_eq!(
        loaded
            .eval_str(
                r#"(progn
                  (coding-system-put 'pdump-plist-old-alias :put-only 31)
                  (coding-system-put 'pdump-plist-old-alias :after-load 40)
                  (setcar (cdr (memq :external pdump-plist-tail)) 21)
                  (setcar pdump-plist-payload 7)
                  (garbage-collect)
                  (and
                    (eq pdump-plist-held (coding-system-plist 'pdump-plist-old-alias))
                    (= (plist-get pdump-plist-held :put-only) 31)
                    (= (plist-get pdump-plist-tail :after-load) 40)
                    (= (plist-get (coding-system-plist 'pdump-plist-base-dos) :external) 21)
                    (= (car (plist-get (coding-system-plist 'pdump-plist-old-alias) :probe)) 7)
                    (= (plist-get (coding-system-plist 'pdump-plist-base) :external) 99)
                    (null (plist-get (coding-system-plist 'pdump-plist-base) :after-load))))"#,
            )
            .expect("mutate the restored graph through native and Lisp edges"),
        Value::T,
        "post-restore put, append, and external mutation must preserve graph identity"
    );
    assert_eq!(
        loaded
            .eval_str(
                r#"(progn
                  (setq pdump-plist-held nil)
                  (garbage-collect)
                  (let ((head (coding-system-plist 'pdump-plist-old-alias)))
                    (and
                      (eq head (coding-system-plist 'pdump-plist-base-dos))
                      (eq (nthcdr 4 head) pdump-plist-tail)
                      (= (plist-get head :after-load) 40))))"#,
            )
            .expect("retain the public head through attrs after dropping its Lisp variable"),
        Value::T,
        "attrs must root the public prefix even when Lisp retains only its tail"
    );
}

#[test]
fn coding_registry_dump_materializes_pending_bootstrap_plist_once_after_restore() {
    // No coding-system-plist lookup occurs before this dump. The native
    // bootstrap constructor must remain allocation-free for public plists.
    let eval = Context::new(crate::test_utils::unit_runtime());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("coding-pending-public-plist.pdump");
    super::dump_to_file(&eval, &path).expect("dump untouched pending bootstrap attrs");
    let proof = eval.hooks_installed();
    drop(eval);
    let mut loaded = super::load_from_dump_with_proof(&path, proof)
        .expect("restore pending bootstrap attrs without forcing their public plist");
    assert_eq!(
        loaded
            .eval_str(
                r#"(progn
                  (setq pdump-pending-plist (coding-system-plist 'cp65001))
                  (garbage-collect)
                  (and
                    (consp pdump-pending-plist)
                    (eq pdump-pending-plist (coding-system-plist 'utf-8))
                    (eq pdump-pending-plist (coding-system-plist 'utf-8-dos))
                    (eq pdump-pending-plist (coding-system-plist 'cp65001))))"#,
            )
            .expect("materialize one restored bootstrap attrs plist through an alias"),
        Value::T,
        "a pending bootstrap attrs record must publish exactly one head for every sharing spec"
    );
}
