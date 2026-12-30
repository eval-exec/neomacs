#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
use super::*;
use crate::emacs_core::bytecode::chunk::{ByteCodeFunction, GnuByteOffsetMapEntry};
use crate::emacs_core::bytecode::opcode::Op;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::subr_abi::SubrValueExt;
use neovm_edit::buffer::LispCharPos1;
fn test_ob() -> neovm_value::symbol::Obarray {
    neovm_value::symbol::Obarray::new()
}
use crate::emacs_core::format_eval_result;
use crate::emacs_core::pdump::types::{DumpByteCodeInstructions, DumpHeapObject, DumpSymId};
use neovm_edit::emacs_core::mode::{FontLockDefaults, FontLockKeyword, MajorMode};
use neovm_value::heap_types::LispString;
use neovm_value::intern::intern;
use neovm_value::value::{LambdaParams, Value};

#[test]
fn file_pdump_object_descriptors_stay_sparse() {
    let objects = vec![
        DumpHeapObject::Cons {
            car: types::DumpValue::True,
            cdr: types::DumpValue::Nil,
        },
        DumpHeapObject::Free,
    ];
    let object_extra = object_extra::build_object_extra(&objects, &[]).expect("build object extra");
    let heap = types::DumpTaggedHeap {
        objects,
        mapped_cons: vec![Some(types::DumpConsSpan { offset: 0 }), None],
        mapped_floats: vec![None, None],
        mapped_strings: vec![None, None],
        mapped_veclikes: vec![None, None],
        mapped_slots: vec![None, None],
    };
    let spans = object_starts::LoadedSpans::from_heap(&heap);

    let descriptors = object_extra::load_file_object_descriptors(&object_extra, &spans, None)
        .expect("load sparse file descriptors");

    assert_eq!(descriptors.len(), 2);
    assert_eq!(descriptors.descriptor_count(), 1);
    assert!(descriptors.get(0).is_none());
    assert!(matches!(descriptors.get(1), Some(DumpHeapObject::Free)));
}

#[test]
fn dumped_gnu_bytecode_does_not_duplicate_derived_instructions() {
    let mut function = ByteCodeFunction::new(LambdaParams::simple(Vec::new()));
    function.set_ops(vec![Op::Nil, Op::Return]);
    function.set_gnu_byte_offset_map(Some(vec![
        GnuByteOffsetMapEntry::new(0, 0),
        GnuByteOffsetMapEntry::new(1, 1),
    ]));
    function.set_gnu_bytecode_bytes(Some(neovm_value::tagged::header::LispByteVec::owned(vec![
        0xC1, 0x87,
    ])));

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.obarray
        .set_symbol_value("pdump-bytecode-source", Value::make_bytecode(function));
    let snapshot = snapshot_evaluator(&eval);
    let dumped = snapshot
        .tagged_heap
        .objects
        .iter()
        .find_map(|object| match object {
            DumpHeapObject::ByteCode(function) => Some(function),
            _ => None,
        })
        .expect("dumped bytecode descriptor");

    assert!(
        matches!(
            &dumped.instructions,
            DumpByteCodeInstructions::Gnu(crate::emacs_core::pdump::types::DumpByteData::Owned(bytes)) if bytes == &[0xC1, 0x87]
        ),
        "GNU bytecode bytes must be the sole instruction source; decoded instructions and byte offsets are derived load-time state"
    );
}

#[test]
fn restore_snapshot_rejects_non_keymap_selected_global_map() {
    crate::test_utils::init_test_tracing();
    let template = Context::new(crate::test_utils::unit_runtime());
    let proof = template.hooks_installed();
    let mut snapshot = snapshot_evaluator(&template);
    drop(template);
    snapshot.current_global_map = types::DumpValue::Int(42);

    let result = restore_snapshot(&snapshot, proof);
    match result {
        Err(DumpError::DeserializationError(message)) => {
            assert!(
                message.contains("selected global map"),
                "unexpected validation error: {message}"
            );
        }
        Err(other) => panic!("unexpected restoration error: {other}"),
        Ok(_) => panic!("non-keymap selected global map unexpectedly restored"),
    }
}

#[test]
fn test_clone_active_evaluator_preserves_in_progress_require_and_load_state() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.require_stack.push(intern("cl-macs"));
    eval.loads_in_progress
        .push(neovm_value::heap_types::LispString::from_utf8(
            "/tmp/neomacs-pdump-clone-in-progress.el",
        ));

    let cloned = clone_active_evaluator(&mut eval).expect("clone should succeed");
    drop(eval);
    let cloned = cloned.resume().expect("resume cloned evaluator");

    assert_eq!(
        cloned.require_stack.to_oldest_first(),
        vec![intern("cl-macs")]
    );
    assert_eq!(
        cloned.loads_in_progress.to_oldest_first(),
        vec![neovm_value::heap_types::LispString::from_utf8(
            "/tmp/neomacs-pdump-clone-in-progress.el"
        )]
    );
}

#[test]
fn test_restore_active_runtime_after_clone_reinstalls_live_charset_registry() {
    crate::test_utils::init_test_tracing();
    neovm_text::emacs_core::charset::reset_charset_registry();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mut args = vec![value::Value::NIL; 17];
    args[0] = value::Value::symbol("charset-pdump-clone-restore-test");
    args[1] = value::Value::fixnum(1);
    args[2] = value::Value::vector(vec![value::Value::fixnum(0), value::Value::fixnum(127)]);
    args[16] = value::Value::list(vec![
        value::Value::symbol("doc"),
        value::Value::string("live charset registry should survive clone handoff"),
    ]);
    neovm_text::emacs_core::charset::builtin_define_charset_internal(&args).unwrap();

    let live_runtime = snapshot_active_runtime(&mut eval);
    let cloned = clone_active_evaluator(&mut eval).expect("first clone should succeed");
    restore_active_runtime(&mut eval, &live_runtime);
    drop(cloned);

    let cloned_again = clone_active_evaluator(&mut eval).expect("second clone should succeed");
    restore_active_runtime(&mut eval, &live_runtime);
    drop(cloned_again);

    let registry = neovm_text::emacs_core::charset::snapshot_charset_registry();
    let charset_name = neovm_value::intern::intern("charset-pdump-clone-restore-test");
    let doc_key = neovm_value::intern::intern("doc");
    let entry = registry
        .charsets
        .iter()
        .find(|info| info.name == charset_name)
        .expect("restored charset entry");
    assert_eq!(entry.plist.len(), 2);
    assert_eq!(entry.plist[0].0, doc_key);
    assert_eq!(
        entry.plist[0].1,
        value::Value::string("live charset registry should survive clone handoff")
    );
    let dim_sym = neovm_value::intern::intern(":dimension");
    assert_eq!(entry.plist[1].0, dim_sym);
    assert_eq!(entry.plist[1].1, value::Value::fixnum(1));
}

#[test]
fn test_pdump_round_trip_restores_flags_with_fresh_special_var_epoch() {
    use crate::emacs_core::eval::{ItuMode, ItuStats, ItuTrigger};
    use crate::emacs_core::print::print_value;
    use std::sync::mpsc;

    const SPECIAL: &str = "pdump-special-epoch-declared";
    const PLAIN: &str = "pdump-special-epoch-plain";
    const KEYWORD: &str = ":pdump-special-epoch-keyword";
    const FORWARDER: &str = "pdump-special-epoch-forwarder";
    const CALL: &str = "(pdump-special-epoch-fn)";
    const DECLARE: &str = "(defvar pdump-special-epoch-plain 40)";
    const UNDECLARE: &str = "(internal-make-var-non-special 'pdump-special-epoch-plain)";

    // Channel records contain owned strings and scalar facts only. Contexts,
    // Values, heap references, and compiled entries remain on their owner thread.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct State {
        epoch: u64,
        stats: ItuStats,
        live_compiled: usize,
        flags: [bool; 4],
    }
    #[derive(Debug)]
    struct Call {
        result: String,
        after: State,
    }
    #[derive(Debug)]
    struct Warm {
        cold: State,
        first: Call,
        hit: Call,
    }
    #[derive(Debug)]
    struct Transitions {
        before: State,
        declared: State,
        dynamic: Call,
        noop: State,
        undeclared: State,
        lexical: Call,
    }
    enum Command {
        Probe,
        ChangeDeclarations,
        Finish,
    }
    enum Reply {
        Ready(Warm),
        Probe(State, Call),
        Changed(Transitions),
    }

    fn state(ctx: &Context) -> State {
        State {
            epoch: ctx.obarray.special_var_epoch(),
            stats: ctx.itu_stats_for_test(),
            live_compiled: ctx.itu_compiled_count_for_test(),
            flags: [SPECIAL, PLAIN, KEYWORD, FORWARDER].map(|name| ctx.obarray.is_special(name)),
        }
    }
    fn eval(ctx: &mut Context, form: &str) -> String {
        let result = ctx
            .eval_str(form)
            .expect("evaluate pdump declaration fixture");
        print_value(&result)
    }
    fn call(ctx: &mut Context) -> Call {
        let result = eval(ctx, CALL);
        Call {
            result,
            after: state(ctx),
        }
    }
    fn warm(ctx: &mut Context) -> Warm {
        // Capture the loaded state before ANY Lisp call or cache clearing.
        let cold = state(ctx);
        ctx.set_itu_mode_for_test(Some(ItuMode::Verify));
        ctx.set_itu_trigger_for_test(Some(ItuTrigger::Call1));
        let first = call(ctx);
        let hit = call(ctx);
        Warm { cold, first, hit }
    }
    fn change_declarations(ctx: &mut Context) -> Transitions {
        let before = state(ctx);
        eval(ctx, DECLARE);
        let declared = state(ctx);
        let dynamic = call(ctx);
        eval(ctx, DECLARE);
        let noop = state(ctx);
        eval(ctx, UNDECLARE);
        let undeclared = state(ctx);
        let lexical = call(ctx);
        Transitions {
            before,
            declared,
            dynamic,
            noop,
            undeclared,
            lexical,
        }
    }
    fn assert_hit(before: State, observed: &Call) {
        assert_eq!(observed.result, "40");
        assert_eq!(observed.after.epoch, before.epoch);
        assert_eq!(observed.after.flags, before.flags);
        assert_eq!(observed.after.live_compiled, before.live_compiled);
        assert_eq!(observed.after.stats.compiled, before.stats.compiled);
        assert_eq!(
            observed.after.stats.epoch_invalidations,
            before.stats.epoch_invalidations
        );
        assert_eq!(observed.after.stats.cache_misses, before.stats.cache_misses);
        assert_eq!(observed.after.stats.cache_hits, before.stats.cache_hits + 1);
    }
    fn assert_warm(observed: &Warm) {
        // Pre-dump ITU compiled state must never arrive in a loaded owner.
        assert_eq!(observed.cold.live_compiled, 0);
        assert_eq!(observed.cold.stats, ItuStats::default());
        assert_eq!(observed.cold.flags, [true, false, true, true]);
        assert_eq!(observed.first.result, "40");
        assert_eq!(observed.first.after.epoch, observed.cold.epoch);
        assert_eq!(observed.first.after.flags, observed.cold.flags);
        assert_eq!(observed.first.after.live_compiled, 1);
        assert_eq!(observed.first.after.stats.compiled, 1);
        assert_eq!(observed.first.after.stats.cache_misses, 1);
        assert_eq!(observed.first.after.stats.cache_hits, 0);
        assert_eq!(observed.first.after.stats.epoch_invalidations, 0);
        assert_hit(observed.first.after, &observed.hit);
    }
    fn assert_transitions(observed: &Transitions) {
        assert_eq!(observed.before.flags, [true, false, true, true]);
        assert_eq!(observed.declared.epoch, observed.before.epoch + 1);
        assert_eq!(observed.declared.flags, [true, true, true, true]);
        assert_eq!(observed.dynamic.result, "3");
        assert_eq!(observed.dynamic.after.epoch, observed.declared.epoch);
        assert!(observed.dynamic.after.stats.compiled > observed.before.stats.compiled);
        assert!(
            observed.dynamic.after.stats.epoch_invalidations
                > observed.before.stats.epoch_invalidations
        );
        assert_eq!(observed.dynamic.after.live_compiled, 1);
        assert_eq!(observed.noop.epoch, observed.dynamic.after.epoch);
        assert_eq!(observed.noop.flags, observed.dynamic.after.flags);
        assert_eq!(observed.undeclared.epoch, observed.noop.epoch + 1);
        assert_eq!(observed.undeclared.flags, [true, false, true, true]);
        assert_eq!(observed.lexical.result, "40");
        assert_eq!(observed.lexical.after.epoch, observed.undeclared.epoch);
        assert!(observed.lexical.after.stats.compiled > observed.dynamic.after.stats.compiled);
        assert!(
            observed.lexical.after.stats.epoch_invalidations
                > observed.dynamic.after.stats.epoch_invalidations
        );
        assert_eq!(observed.lexical.after.live_compiled, 1);
    }

    crate::test_utils::init_test_tracing();
    let mut producer = Context::new(crate::test_utils::unit_runtime());
    let special = intern(SPECIAL);
    producer.obarray.set_symbol_value(SPECIAL, Value::fixnum(7));
    producer.obarray.set_symbol_value(PLAIN, Value::fixnum(40));
    for _ in 0..64 {
        producer.obarray.make_special_id(special);
        producer.obarray.make_non_special_id(special);
    }
    producer.obarray.make_special_id(special);
    producer.obarray.get_or_intern(KEYWORD);
    producer.obarray.get_or_intern(FORWARDER);
    producer
        .obarray
        .install_boolfwd(intern(FORWARDER), neovm_value::forward::alloc_boolfwd(true));
    eval(
        &mut producer,
        r#"(fset 'pdump-special-epoch-fn
                  (eval '(function
                          (lambda ()
                            (let ((pdump-special-epoch-plain 3))
                              (symbol-value 'pdump-special-epoch-plain)))) t))"#,
    );
    producer.clear_itu_cache_for_test();
    let producer_warm = warm(&mut producer);
    let source_epoch = producer.obarray.special_var_epoch();

    // The file is written with a live compiled producer cache. The temporary
    // file owner remains alive until both independent loaded Worlds retire.
    let dir = tempfile::tempdir().expect("temporary dump directory");
    let path = dir.path().join("special-var-epoch.pdump");
    dump_to_file(&producer, &path).expect("serialize flags and interpreted source to real pdump");
    drop(producer);

    // Monotonic reconstruction is checked at the actual loader phase
    // boundaries. Each ready epoch below is that owner's observed baseline;
    // independent owners may legitimately have equal numeric clock values.
    let mut world_a = load_from_dump_with_proof(&path, crate::test_utils::unit_runtime())
        .expect("load World A from real pdump file");
    let warm_a = warm(&mut world_a);
    let path_b = path.clone();
    let (
        warm_b,
        a_after_b_load,
        changes_a,
        b_before_probe,
        probe_b,
        a_before_b_changes,
        changes_b,
        a_after_b_changes,
        probe_a,
    ) = std::thread::scope(|scope| {
        let (commands, requests) = mpsc::channel();
        let (responses, replies) = mpsc::channel();
        let worker = scope.spawn(move || {
            let mut world_b = load_from_dump_with_proof(&path_b, crate::test_utils::unit_runtime())
                .expect("load World B from the SAME real pdump file");
            responses
                .send(Reply::Ready(warm(&mut world_b)))
                .expect("report World B warm cache");
            // If the main protocol unwinds, dropping its sender releases this
            // receive loop; scoped-thread teardown still joins this owner.
            while let Ok(request) = requests.recv() {
                match request {
                    Command::Probe => {
                        let before = state(&world_b);
                        let observed = call(&mut world_b);
                        responses
                            .send(Reply::Probe(before, observed))
                            .expect("report World B cache hit");
                    }
                    Command::ChangeDeclarations => {
                        let observed = change_declarations(&mut world_b);
                        responses
                            .send(Reply::Changed(observed))
                            .expect("report World B declaration changes");
                    }
                    Command::Finish => break,
                }
            }
            drop(world_b);
        });
        let warm_b = match replies.recv().expect("World B loaded and compiled") {
            Reply::Ready(observed) => observed,
            Reply::Probe(..) | Reply::Changed(..) => panic!("expected World B ready observation"),
        };
        let a_after_b_load = state(&world_a);
        let changes_a = change_declarations(&mut world_a);
        commands
            .send(Command::Probe)
            .expect("probe B after A changes");
        let (b_before_probe, probe_b) = match replies.recv().expect("World B cache probe") {
            Reply::Probe(before, observed) => (before, observed),
            Reply::Ready(..) | Reply::Changed(..) => panic!("expected World B probe observation"),
        };
        let a_before_b_changes = state(&world_a);
        commands
            .send(Command::ChangeDeclarations)
            .expect("change declarations in B");
        let changes_b = match replies.recv().expect("World B declaration observation") {
            Reply::Changed(observed) => observed,
            Reply::Ready(..) | Reply::Probe(..) => {
                panic!("expected World B declaration observation")
            }
        };
        let a_after_b_changes = state(&world_a);
        let probe_a = call(&mut world_a);
        commands.send(Command::Finish).expect("retire World B");
        drop(commands);
        worker.join().expect("World B owner retired");
        (
            warm_b,
            a_after_b_load,
            changes_a,
            b_before_probe,
            probe_b,
            a_before_b_changes,
            changes_b,
            a_after_b_changes,
            probe_a,
        )
    });
    // All protocol operations and the worker's drop/join complete before the
    // behavioral assertions, including expected failures of this regression.
    drop(world_a);

    // Bounded observed evidence only: numeric clocks from independent owners
    // need not differ. Cache reset and owner-local transitions are asserted below.
    eprintln!(
        "pdump owner evidence: producer(epoch={},compiled={},hits={}); A(ready={},warm_compiled={},warm_hits={},transition_epochs={:?},compiled={:?},invalidations={:?}); B(ready={},warm_compiled={},warm_hits={},transition_epochs={:?},compiled={:?},invalidations={:?}); peer_probe_hits=(B:{},A:{})",
        source_epoch,
        producer_warm.hit.after.stats.compiled,
        producer_warm.hit.after.stats.cache_hits,
        warm_a.cold.epoch,
        warm_a.hit.after.stats.compiled,
        warm_a.hit.after.stats.cache_hits,
        [
            changes_a.before.epoch,
            changes_a.declared.epoch,
            changes_a.noop.epoch,
            changes_a.undeclared.epoch,
            changes_a.lexical.after.epoch
        ],
        [
            changes_a.before.stats.compiled,
            changes_a.dynamic.after.stats.compiled,
            changes_a.lexical.after.stats.compiled
        ],
        [
            changes_a.before.stats.epoch_invalidations,
            changes_a.dynamic.after.stats.epoch_invalidations,
            changes_a.lexical.after.stats.epoch_invalidations
        ],
        warm_b.cold.epoch,
        warm_b.hit.after.stats.compiled,
        warm_b.hit.after.stats.cache_hits,
        [
            changes_b.before.epoch,
            changes_b.declared.epoch,
            changes_b.noop.epoch,
            changes_b.undeclared.epoch,
            changes_b.lexical.after.epoch
        ],
        [
            changes_b.before.stats.compiled,
            changes_b.dynamic.after.stats.compiled,
            changes_b.lexical.after.stats.compiled
        ],
        [
            changes_b.before.stats.epoch_invalidations,
            changes_b.dynamic.after.stats.epoch_invalidations,
            changes_b.lexical.after.stats.epoch_invalidations
        ],
        probe_b.after.stats.cache_hits,
        probe_a.after.stats.cache_hits,
    );
    assert_warm(&producer_warm);
    assert_warm(&warm_a);
    assert_warm(&warm_b);
    assert_eq!(
        a_after_b_load, warm_a.hit.after,
        "loading/warming B must not touch A"
    );
    assert_transitions(&changes_a);
    assert_eq!(changes_a.before, warm_a.hit.after);
    assert_eq!(
        b_before_probe, warm_b.hit.after,
        "A declarations must not touch B clock or cache"
    );
    assert_hit(b_before_probe, &probe_b);
    assert_eq!(changes_b.before, probe_b.after);
    assert_transitions(&changes_b);
    assert_eq!(a_before_b_changes, changes_a.lexical.after);
    assert_eq!(
        a_after_b_changes, a_before_b_changes,
        "B declarations must not touch A clock or cache"
    );
    assert_hit(a_after_b_changes, &probe_a);
}

#[test]
fn test_pdump_round_trip_preserves_mule_table_definition_history() {
    use neovm_text::emacs_core::charset::{
        builtin_define_charset_internal, reset_charset_registry, snapshot_charset_registry,
    };

    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    let eval = Context::new(crate::test_utils::unit_runtime());
    let define = |name: &'static str, dimension: i64, mule_id: i64| {
        let mut args = vec![Value::NIL; 17];
        args[0] = Value::symbol(name);
        args[1] = Value::fixnum(dimension);
        args[2] = Value::vector(
            (0..dimension)
                .flat_map(|_| [Value::fixnum(33), Value::fixnum(126)])
                .collect(),
        );
        args[7] = Value::fixnum(mule_id);
        args[11] = Value::fixnum(0x1f300);
        builtin_define_charset_internal(&args).expect("define Mule charset");
    };
    define("pdump-mule-history-a", 1, 251);
    define("pdump-mule-history-b", 2, 251);
    define("pdump-mule-history-a", 1, 251);
    let a = intern("pdump-mule-history-a");
    let winner = snapshot_charset_registry().emacs_mule_tables;
    assert_eq!(winner.0[251], Some(a));
    assert_eq!(winner.1[251], 3);

    // Moving A to a direct id with a new dimension leaves the old private
    // slot and its width intact. Neither list order nor current metadata
    // can reconstruct both historical tables after a dump reload.
    define("pdump-mule-history-a", 2, 150);
    let expected = snapshot_charset_registry().emacs_mule_tables;
    assert_eq!(expected.0[251], Some(a));
    assert_eq!(expected.1[251], 3);
    assert_eq!(expected.0[150], Some(a));
    assert_eq!(expected.1[150], 3);

    let dir = tempfile::tempdir().expect("temporary dump directory");
    let path = dir.path().join("mule-history.pdump");
    dump_to_file(&eval, &path).expect("dump historical Mule tables");
    drop(eval);
    let _restored = load_from_dump_with_proof(&path, crate::test_utils::unit_runtime())
        .expect("reload historical Mule tables");
    let actual = snapshot_charset_registry().emacs_mule_tables;
    assert_eq!(actual.0, expected.0);
    assert_eq!(actual.1, expected.1);
}

#[test]
fn file_pdump_bakes_bool_vector_references_and_keeps_their_identity() {
    use crate::emacs_core::print::print_value;
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // A spilled (130 bits, 3 words) and an inline (3 bits) bool-vector, each
    // referenced from several image words (cons cars and a vector slot).
    eval.eval_str(
        "(progn
           (defvar pdump-bv-spill (make-bool-vector 130 nil))
           (defvar pdump-bv-refs
             (list pdump-bv-spill pdump-bv-spill (make-bool-vector 3 t)
                   (vector pdump-bv-spill))))",
    )
    .expect("build bool-vector fixture");
    let dir = tempfile::tempdir().expect("temporary dump directory");
    let path = dir.path().join("bool-vectors.pdump");
    dump_to_file(&eval, &path).expect("dump bool-vectors");
    drop(eval);

    {
        let image = mmap_image::load_image(&path).expect("map dumped image");
        let section = image
            .section(DumpSectionKind::ValueRelocations)
            .expect("value fixups section");
        let parts = value_fixups::section_parts(section).expect("value fixups parts");
        let mut bool_vector_fixups = 0usize;
        value_fixups::for_each_value_entry(&parts, |_, value| {
            if matches!(value, types::DumpValue::BoolVector(_)) {
                bool_vector_fixups += 1;
            }
            Ok(())
        })
        .expect("walk value fixups");
        assert_eq!(
            bool_vector_fixups, 0,
            "bool-vector references must be baked relocations, not per-load fixups"
        );
    }

    let mut restored = load_from_dump_with_proof(&path, crate::test_utils::unit_runtime())
        .expect("reload bool-vectors");
    let result = restored
        .eval_str(
            "(progn
               (aset pdump-bv-spill 129 t)
               (aset (nth 2 pdump-bv-refs) 0 nil)
               (list (eq (nth 0 pdump-bv-refs) (nth 1 pdump-bv-refs))
                     (eq pdump-bv-spill (aref (nth 3 pdump-bv-refs) 0))
                     (aref (nth 1 pdump-bv-refs) 129)
                     (bool-vector-count-population pdump-bv-spill)
                     (append (nth 2 pdump-bv-refs) nil)
                     (length pdump-bv-spill)))",
        )
        .expect("use restored bool-vectors");
    assert_eq!(print_value(&result), "(t t t 1 (nil t t) 130)");
}

#[test]
fn test_pdump_round_trip_preserves_physical_ids_aliases_and_allocator_frontier() {
    use neovm_text::emacs_core::charset::{
        builtin_charset_id_internal, builtin_define_charset_alias, builtin_define_charset_internal,
        builtin_set_charset_priority, reset_charset_registry, snapshot_charset_registry,
    };

    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let define = |name: &'static str, offset: i64| {
        let mut args = vec![Value::NIL; 17];
        args[0] = Value::symbol(name);
        args[1] = Value::fixnum(1);
        args[2] = Value::vector(vec![Value::fixnum(33), Value::fixnum(126)]);
        args[7] = Value::fixnum(251);
        args[11] = Value::fixnum(offset);
        builtin_define_charset_internal(&args).expect("define physical charset");
    };
    let alias = |name: &'static str, target: &'static str| {
        builtin_define_charset_alias(&[Value::symbol(name), Value::symbol(target)])
            .expect("capture charset binding");
    };
    let id = |name: &'static str| {
        builtin_charset_id_internal(&[Value::symbol(name)])
            .expect("physical id")
            .as_int()
            .expect("integer id")
    };
    let physical_ids = || {
        let snapshot = snapshot_charset_registry();
        let mut ids: Vec<_> = snapshot
            .priority_identities
            .unwrap()
            .into_iter()
            .map(|name| {
                let info = snapshot
                    .charsets
                    .iter()
                    .find(|info| info.name == name)
                    .unwrap();
                (info.id, name)
            })
            .collect();
        ids.sort_by_key(|(id, _)| *id);
        ids
    };
    let write_physical = |eval: &mut Context, physical_id: i64| {
        eval.eval_str(&format!(
            "(ccl-execute-on-string [1 3 16447 22] (vector {physical_id} 33 0 0 0 0 0 0 nil) \"\")"
        ))
        .expect("CCL writes the numeric physical slot")
        .as_lisp_string()
        .expect("CCL returns a string")
        .as_bytes()
        .to_vec()
    };

    let initial_frontier = snapshot_charset_registry().next_id;
    define("pdump-physical-a", 0x2500);
    define("pdump-physical-b", 0x2700);
    let a_id = id("pdump-physical-a");
    let b_id = id("pdump-physical-b");
    assert_eq!((a_id, b_id), (initial_frontier, initial_frontier + 1));
    alias("pdump-physical-captured-a", "pdump-physical-a");
    alias("pdump-physical-a", "pdump-physical-b");
    define("pdump-physical-captured-a", 0x2600);
    builtin_set_charset_priority(&[
        Value::symbol("pdump-physical-b"),
        Value::symbol("pdump-physical-captured-a"),
    ])
    .unwrap();
    assert_eq!(id("pdump-physical-a"), b_id);
    assert_eq!(id("pdump-physical-captured-a"), a_id);
    assert_eq!(
        write_physical(&mut eval, a_id),
        "\u{2600}".as_bytes().to_vec()
    );
    assert_eq!(
        write_physical(&mut eval, b_id),
        "\u{2700}".as_bytes().to_vec()
    );
    let expected_ids = physical_ids();
    let snapshot = snapshot_charset_registry();
    let expected_frontier = snapshot.next_id;
    let expected_mule_tables = snapshot.emacs_mule_tables;
    assert_eq!(expected_frontier, initial_frontier + 2);
    drop(snapshot);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("physical-allocator.pdump");
    dump_to_file(&eval, &path).expect("save physical allocator state");
    drop(eval);
    let mut restored = load_from_dump_with_proof(&path, crate::test_utils::unit_runtime())
        .expect("load physical allocator state");
    assert_eq!(physical_ids(), expected_ids);
    assert_eq!(snapshot_charset_registry().next_id, expected_frontier);
    assert_eq!(
        snapshot_charset_registry().emacs_mule_tables,
        expected_mule_tables
    );
    assert_eq!(id("pdump-physical-a"), b_id);
    assert_eq!(id("pdump-physical-captured-a"), a_id);
    assert_eq!(
        write_physical(&mut restored, a_id),
        "\u{2600}".as_bytes().to_vec()
    );
    assert_eq!(
        write_physical(&mut restored, b_id),
        "\u{2700}".as_bytes().to_vec()
    );
    define("pdump-physical-next", 0x2800);
    assert_eq!(id("pdump-physical-next"), expected_frontier);
    assert_eq!(snapshot_charset_registry().next_id, expected_frontier + 1);

    // A restored materialized alias must be regenerated after rebinding;
    // its stale mirror may not claim the old physical ID on a second dump.
    // The old physical member itself remains addressable numerically.
    alias("pdump-physical-captured-a", "pdump-physical-b");
    let second_ids = physical_ids();
    let second_tables = snapshot_charset_registry().emacs_mule_tables;
    let second_path = dir.path().join("physical-allocator-rebound.pdump");
    dump_to_file(&restored, &second_path).expect("save rebound restored alias");
    drop(restored);
    let mut restored_again =
        load_from_dump_with_proof(&second_path, crate::test_utils::unit_runtime())
            .expect("load rebound restored alias");
    assert_eq!(id("pdump-physical-captured-a"), b_id);
    assert_eq!(physical_ids(), second_ids);
    assert_eq!(snapshot_charset_registry().next_id, expected_frontier + 1);
    assert_eq!(snapshot_charset_registry().emacs_mule_tables, second_tables);
    assert_eq!(
        write_physical(&mut restored_again, a_id),
        "\u{2600}".as_bytes().to_vec()
    );
    assert_eq!(
        write_physical(&mut restored_again, b_id),
        "\u{2700}".as_bytes().to_vec()
    );
}

#[test]
fn test_dump_buffers_use_symbol_ids_for_buffer_local_bindings() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let current = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    eval.edit
        .buffers
        .get_mut(current)
        .expect("current buffer mut")
        .set_buffer_local("fill-column", Value::fixnum(80));

    let dump = crate::emacs_core::pdump::convert::dump_evaluator(&eval);
    let dumped = dump
        .buffers
        .buffers
        .iter()
        .find(|(id, _)| id.0 == current.0)
        .map(|(_, buffer)| buffer)
        .expect("dumped current buffer");

    assert!(
        dumped
            .properties_syms
            .iter()
            .any(|(sym_id, _)| sym_id.0 == intern("fill-column").to_raw())
    );
    assert!(
        dumped
            .local_binding_syms
            .iter()
            .any(|sym_id| sym_id.0 == intern("fill-column").to_raw())
    );
    assert!(
        dumped.properties.is_empty(),
        "fresh dumps should not flatten buffer-local names to strings"
    );
    assert!(
        dumped.local_binding_names.is_empty(),
        "fresh dumps should not record buffer-local ordering via legacy string names"
    );
}

/// Dumping a list must not use one native stack frame per cons. A preloaded
/// Lisp file can leave a list of any length in the image.
#[test]
fn pdump_round_trip_handles_a_list_longer_than_the_native_stack() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.eval_str(
        "(progn
           (setq pdump-long-list (make-list 1000000 7))
           (setcar pdump-long-list (list 'nested))
           ;; A tail shared with another variable, and a list that ends in itself.
           (setq pdump-shared-tail (nthcdr 999990 pdump-long-list))
           (setq pdump-circular (list 1 2 3))
           (setcdr (cdr (cdr pdump-circular)) (cdr pdump-circular))
           (setq pdump-dotted '(a b . c)))",
    )
    .expect("build the lists");

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("long-list.pdump");
    dump_to_file(&eval, &path).expect("dump a long list");
    let _proof = eval.hooks_installed();
    drop(eval);

    let mut restored = load_from_dump_with_proof(&path, crate::test_utils::unit_runtime())
        .expect("load a long list");
    let result = restored.eval_str(
        "(list (length pdump-long-list)
               (car pdump-long-list)
               (apply #'+ (nthcdr 999997 pdump-long-list))
               (eq pdump-shared-tail (nthcdr 999990 pdump-long-list))
               (eq (cdr pdump-circular) (nthcdr 3 pdump-circular))
               pdump-dotted)",
    );
    assert_eq!(
        format_eval_result(&result),
        "OK (1000000 (nested) 21 t t (a b . c))"
    );
}

/// Dumping arbitrarily deep left-leaning cons (`car`) chains and nested vectors
/// must not recurse on the native stack either.
#[test]
fn pdump_round_trip_handles_deep_car_chains_and_nested_vectors() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.eval_str(
        "(let ((left 'leaf)
               (vec 'leaf)
               (i 0))
           (while (< i 200000)
             (setq left (cons left i)
                   vec (vector vec i)
                   i (1+ i)))
           (setq pdump-deep-left left
                 pdump-deep-vec vec))",
    )
    .expect("build deep left-leaning cons and nested vector chains");

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("deep-graphs.pdump");
    dump_to_file(&eval, &path).expect("dump deep graphs");
    let _proof = eval.hooks_installed();
    drop(eval);

    let mut restored = load_from_dump_with_proof(&path, crate::test_utils::unit_runtime())
        .expect("load deep graphs");
    let result = restored.eval_str(
        "(let ((l pdump-deep-left)
               (v pdump-deep-vec)
               (ldepth 0)
               (vdepth 0))
           (while (consp l)
             (setq l (car l) ldepth (1+ ldepth)))
           (while (vectorp v)
             (setq v (aref v 0) vdepth (1+ vdepth)))
           (list ldepth l vdepth v))",
    );
    assert_eq!(format_eval_result(&result), "OK (200000 leaf 200000 leaf)");
}

#[test]
fn pdump_round_trip_preserves_last_window_start_lisp_position() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let current = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    eval.edit
        .buffers
        .get_mut(current)
        .expect("current buffer mut")
        .set_last_window_start(LispCharPos1::from_one_based_usize(7));

    let dump = crate::emacs_core::pdump::convert::dump_evaluator(&eval);
    let dumped = dump
        .buffers
        .buffers
        .iter()
        .find(|(id, _)| id.0 == current.0)
        .map(|(_, buffer)| buffer)
        .expect("dumped current buffer");
    assert_eq!(dumped.last_window_start, Some(7));

    let proof = eval.hooks_installed();
    drop(eval);
    let loaded = restore_snapshot(&dump, proof).expect("restore snapshot should succeed");
    let restored = loaded
        .edit
        .buffers
        .get(current)
        .expect("restored current buffer");
    assert_eq!(
        restored.last_window_start(),
        LispCharPos1::from_one_based_usize(7)
    );
}

#[test]
fn test_dump_modes_use_symbol_ids_for_font_lock_faces() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.modes.register_major_mode(
        "compat-font-lock-mode",
        MajorMode {
            pretty_name: LispString::from_utf8("Compat Font Lock"),
            parent: None,
            mode_hook: Value::symbol("compat-font-lock-mode-hook"),
            keymap_name: None,
            syntax_table_name: None,
            abbrev_table_name: None,
            font_lock: Some(FontLockDefaults {
                keywords: vec![FontLockKeyword {
                    pattern: LispString::from_utf8("\\_<compat\\_>"),
                    face: intern("font-lock-keyword-face"),
                    group: 0,
                    override_: false,
                    laxmatch: false,
                }],
                case_fold: false,
                syntax_table: None,
            }),
            body: None,
        },
    );

    let dump = crate::emacs_core::pdump::convert::dump_evaluator(&eval);
    let dumped = dump
        .modes
        .major_modes
        .iter()
        .find(|(sym_id, _)| sym_id.0 == intern("compat-font-lock-mode").to_raw())
        .map(|(_, mode)| mode)
        .expect("dumped compat-font-lock-mode");
    let keyword = dumped
        .font_lock
        .as_ref()
        .and_then(|font_lock| font_lock.keywords.first())
        .expect("dumped font-lock keyword");

    assert_eq!(
        keyword.face_sym,
        Some(DumpSymId(intern("font-lock-keyword-face").to_raw()))
    );
    assert!(
        keyword.face.is_none(),
        "fresh dumps should not flatten font-lock faces to strings"
    );
}

#[test]
fn baked_stub_template_is_deterministic_and_reads_back_as_stub() {
    use crate::emacs_core::bytecode::chunk::ByteCodeFunction;
    use crate::emacs_core::pdump::mapped_heap::baked_stub_template;

    // Byte determinism is what the layout witness and per-object template
    // comparison ride on: an uninitialized byte reaching the template would
    // make images silently never validate (bootstrap regenerating forever).
    let a = baked_stub_template(0x1234);
    let b = baked_stub_template(0x1234);
    assert_eq!(
        a, b,
        "two bakes of the same template must be byte-identical"
    );
    assert_ne!(
        baked_stub_template(1),
        baked_stub_template(2),
        "closure_slot_count must be part of the baked bytes"
    );

    // The bytes must reconstruct a live stub in this binary's layout —
    // the exact trust the loader places in a mapped struct span.
    let mut slot = std::mem::MaybeUninit::<ByteCodeFunction>::zeroed();
    unsafe {
        std::ptr::copy_nonoverlapping(a.as_ptr(), slot.as_mut_ptr().cast::<u8>(), a.len());
        let stub = slot.assume_init_ref();
        assert!(stub.is_pdump_stub());
        assert_eq!(stub.closure_slot_count, 0x1234);
        assert!(stub.ops().is_empty());
        // No drop: every field owns nothing (MaybeUninit never drops).
    }
}

#[test]
fn test_restore_snapshot_preserves_core_subr_callable_surface() {
    crate::test_utils::init_test_tracing();
    let template = Context::new(crate::test_utils::unit_runtime());
    let proof = template.hooks_installed();
    let snapshot = snapshot_evaluator(&template);
    drop(template);

    let mut restored =
        restore_snapshot(&snapshot, proof).expect("restored snapshot should succeed");
    let forms = crate::emacs_core::value_reader::read_all(
        r#"(list (funcall 'cons 1 2)
                 (funcall 'list 1 2 3)
                 (funcall 'intern "compat-pdump-subr-probe")
                 (funcall 'format "%s-%s" "pdump" "ok"))"#,
        crate::emacs_core::eval::VariableView::canonical(
            neovm_value::symbol::CanonicalAccess::TEST,
            &test_ob(),
        ),
    )
    .expect("parse");
    let result = restored
        .eval_sub(forms[0])
        .expect("restored runtime subrs should be callable");
    assert_eq!(
        crate::emacs_core::print_value_with_buffers(&result, &restored.edit.buffers),
        "((1 . 2) (1 2 3) compat-pdump-subr-probe \"pdump-ok\")"
    );
}

/// A pdump restores a buffer's local bindings through `from_dump_parts`,
/// which recounts the buffer's host-mirror mask from them (Option S r4,
/// lead #22248 M6): the buffer holding a mirrored local has its bit, the
/// other buffer none, and the restored runtime republishes the limit on a
/// switch into it.
#[test]
fn pdump_round_trip_recounts_each_buffers_host_mirror_mask() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.eval_str(
        "(progn (get-buffer-create \" pd-plain\") (save-current-buffer (set-buffer (get-buffer-create \" pd-mirror\")) (set (make-local-variable 'max-lisp-eval-depth) 300) (set (make-local-variable 'case-fold-search) nil)))",
    )
    .expect("locals set");
    let mirror = eval
        .edit
        .buffers
        .find_buffer_by_name(" pd-mirror")
        .expect("pd-mirror");
    let plain = eval
        .edit
        .buffers
        .find_buffer_by_name(" pd-plain")
        .expect("pd-plain");
    let dump = crate::emacs_core::pdump::convert::dump_evaluator(&eval);
    let proof = eval.hooks_installed();
    drop(eval);

    let mut loaded = restore_snapshot(&dump, proof).expect("restore snapshot should succeed");
    let depth = crate::emacs_core::eval::HostMirror::MaxLispEvalDepth as usize;
    let mask = |loaded: &Context, id| {
        loaded
            .edit
            .buffers
            .get(id)
            .expect("restored buffer")
            .host_mirror_mask()
            .indices()
            .collect::<Vec<_>>()
    };
    assert_eq!(mask(&loaded, mirror), vec![depth]);
    assert_eq!(mask(&loaded, plain), Vec::<usize>::new());
    loaded
        .eval_str("(set-buffer \" pd-mirror\")")
        .expect("switch in");
    assert_eq!(loaded.max_depth, 300);
}

#[test]
fn test_restore_snapshot_preserves_lone_uninterned_symbol_identity() {
    crate::test_utils::init_test_tracing();
    let mut template = Context::new(crate::test_utils::unit_runtime());
    let solo = neovm_value::intern::make_uninterned_symbol("compat-pdump-solo-uninterned");
    template
        .obarray
        .set_symbol_value("compat-pdump-uninterned-holder", Value::from_sym_id(solo));
    let proof = template.hooks_installed();
    let snapshot = snapshot_evaluator(&template);
    drop(template);

    let restored = restore_snapshot(&snapshot, proof).expect("restored snapshot should succeed");
    let held = restored
        .obarray
        .symbol_value_copied("compat-pdump-uninterned-holder")
        .expect("holder binding should exist");
    let held_id = held
        .as_bare_symbol_id()
        .expect("holder should contain a symbol");
    assert_eq!(
        neovm_value::intern::resolve_sym(held_id),
        "compat-pdump-solo-uninterned"
    );
    assert!(
        !neovm_value::intern::is_canonical_id(held_id),
        "round-tripped lone uninterned symbol should stay uninterned"
    );
}

#[test]
fn test_restore_snapshot_preserves_raw_unibyte_symbol_name_storage() {
    crate::test_utils::init_test_tracing();
    let mut template = Context::new(crate::test_utils::unit_runtime());
    let raw_name = neovm_value::heap_types::LispString::from_unibyte(vec![0xFF, b'a']);
    let uninterned = neovm_value::intern::make_uninterned_symbol_lisp_string(&raw_name);
    let canonical = neovm_value::intern::intern_lisp_string(&raw_name);
    template.obarray.set_symbol_value(
        "compat-pdump-raw-uninterned-holder",
        Value::from_sym_id(uninterned),
    );
    template.obarray.set_symbol_value(
        "compat-pdump-raw-canonical-holder",
        Value::from_sym_id(canonical),
    );
    template.obarray.ensure_interned_global_id(canonical);
    let proof = template.hooks_installed();
    let snapshot = snapshot_evaluator(&template);
    drop(template);

    let restored = restore_snapshot(&snapshot, proof).expect("restored snapshot should succeed");

    for (holder, should_be_canonical) in [
        ("compat-pdump-raw-uninterned-holder", false),
        ("compat-pdump-raw-canonical-holder", true),
    ] {
        let held = restored
            .obarray
            .symbol_value_copied(holder)
            .expect("holder binding should exist");
        let held_id = held
            .as_bare_symbol_id()
            .expect("holder should contain a symbol");
        let restored_name = neovm_value::intern::resolve_sym_lisp_string(held_id);
        assert_eq!(restored_name.as_bytes(), &[0xFF, b'a']);
        assert!(!restored_name.is_multibyte());
        assert_eq!(
            neovm_value::intern::is_canonical_id(held_id),
            should_be_canonical
        );
    }
}

#[test]
fn test_restore_snapshot_preserves_subr_name_identity_via_name_atoms() {
    crate::test_utils::init_test_tracing();
    let mut template = Context::new(crate::test_utils::unit_runtime());
    let subr = Value::subr(intern("car"));
    template
        .obarray
        .set_symbol_value("compat-pdump-subr-holder", subr);
    let proof = template.hooks_installed();
    let snapshot = snapshot_evaluator(&template);
    drop(template);

    let restored = restore_snapshot(&snapshot, proof).expect("restored snapshot should succeed");
    let held = restored
        .obarray
        .symbol_value_copied("compat-pdump-subr-holder")
        .expect("holder binding should exist");

    assert!(held.is_subr(), "holder should round-trip a subr object");
    assert_eq!(held.as_subr_id(), Some(intern("car")));
}

#[test]
fn test_restore_snapshot_does_not_report_file_based_pdump_session() {
    crate::test_utils::init_test_tracing();
    let mut template = Context::new(crate::test_utils::unit_runtime());
    let setup = crate::emacs_core::value_reader::read_all(
        "(progn
           (setq compat-pdump-snapshot-hook-fired nil)
           (setq after-pdump-load-hook
                 (list (lambda () (setq compat-pdump-snapshot-hook-fired t)))))",
        crate::emacs_core::eval::VariableView::canonical(
            neovm_value::symbol::CanonicalAccess::TEST,
            &test_ob(),
        ),
    )
    .unwrap();
    template
        .eval_sub(setup[0])
        .expect("setup hook should evaluate");
    let proof = template.hooks_installed();
    let snapshot = snapshot_evaluator(&template);
    drop(template);

    let mut restored =
        restore_snapshot(&snapshot, proof).expect("restored snapshot should succeed");
    assert_eq!(
        restored
            .obarray
            .symbol_value_copied("compat-pdump-snapshot-hook-fired"),
        Some(Value::NIL)
    );

    let forms = crate::emacs_core::value_reader::read_all(
        "(pdumper-stats)",
        crate::emacs_core::eval::VariableView::canonical(
            neovm_value::symbol::CanonicalAccess::TEST,
            &test_ob(),
        ),
    )
    .unwrap();
    let stats = restored
        .eval_sub(forms[0])
        .expect("pdumper-stats should evaluate");
    assert!(stats.is_nil());
}

#[test]
fn test_pdump_rejects_corrupt_runtime_managers_section() {
    crate::test_utils::init_test_tracing();
    let result =
        super::runtime_managers_image::load_runtime_managers_section(b"not a runtime section");
    assert!(matches!(result, Err(DumpError::ImageFormatError(_))));
}

// The duplicate-slot check is inside `#[cfg(debug_assertions)]`
// (`runtime/pdump/convert.rs`), so a release build restores the snapshot
// successfully and this test cannot pass there.
#[cfg(debug_assertions)]
#[test]
fn test_restore_snapshot_rejects_duplicate_obarray_symbol_slots() {
    crate::test_utils::init_test_tracing();
    let template = Context::new(crate::test_utils::unit_runtime());
    let proof = template.hooks_installed();
    let mut snapshot = snapshot_evaluator(&template);
    drop(template);
    let duplicate = snapshot
        .obarray
        .symbols
        .first()
        .cloned()
        .expect("snapshot should contain at least one symbol");
    snapshot.obarray.symbols.push(duplicate);

    let result = restore_snapshot(&snapshot, proof);
    match result {
        Err(DumpError::DeserializationError(message)) => {
            assert!(
                message.contains("duplicate symbol slot"),
                "unexpected error: {message}"
            );
        }
        Ok(_) => panic!("expected deserialization error, got successful restore"),
        Err(err) => panic!("expected deserialization error, got {err}"),
    }
}

// The rejection now comes from `Obarray::from_dump` in every profile; this
// snapshot-level test stays debug-gated like the duplicate-slot test above,
// and `decode_hardening_test` covers both restore loops in every profile.
#[cfg(debug_assertions)]
#[test]
fn test_restore_snapshot_rejects_global_member_without_symbol_entry() {
    crate::test_utils::init_test_tracing();
    let template = Context::new(crate::test_utils::unit_runtime());
    let proof = template.hooks_installed();
    let dangling = neovm_value::intern::make_uninterned_symbol("compat-pdump-missing-global");
    let mut snapshot = snapshot_evaluator(&template);
    drop(template);
    snapshot
        .obarray
        .global_members
        .push(DumpSymId(dangling.to_raw()));

    let result = restore_snapshot(&snapshot, proof);
    match result {
        Err(DumpError::DeserializationError(message)) => {
            assert!(
                message.contains("global member references missing symbol slot"),
                "unexpected error: {message}"
            );
        }
        Ok(_) => panic!("expected deserialization error, got successful restore"),
        Err(err) => panic!("expected deserialization error, got {err}"),
    }
}

#[test]
fn test_failed_load_after_symbol_table_leaves_interner_usable() {
    crate::test_utils::init_test_tracing();
    // A load that fails AFTER the symbol-table section has populated the
    // global interner must (a) return Err instead of panicking, (b) leave
    // the interner usable — cross-process, the mapping is deliberately
    // LEAKED so the `borrowed_alias` name keys keep valid bytes (see
    // `load_from_dump`'s error arm) — and (c) leave the thread-local load
    // remaps cleared so a follow-up load of a good file succeeds.
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.eval_str("(defvar pdleak-canary-var 7)")
        .expect("defvar should evaluate");
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good.pdump");
    dump_to_file(&eval, &good).expect("dump should succeed");
    drop(eval);

    // Corrupt the object-starts payload ON DISK (that section parses right
    // after the symbol table, so the failure lands exactly in the danger
    // zone). Rebuilding via write_image is no longer possible for this: its
    // bake sweep validates relocation shapes at write time, and re-writing
    // already-baked heap words would double-bake them.
    let bad = dir.path().join("bad.pdump");
    std::fs::copy(&good, &bad).expect("copy should succeed");
    mmap_image::corrupt_section_on_disk_for_test(&bad, mmap_image::DumpSectionKind::ObjectStarts)
        .expect("corruption helper should find the section");

    let err = load_from_dump_with_proof(&bad, crate::test_utils::unit_runtime());
    assert!(err.is_err(), "corrupted object-starts must fail the load");

    // The interner must still be fully usable after the failed load.
    let fresh = intern("pdleak-post-failure-fresh-name");
    assert_eq!(
        neovm_value::intern::resolve_sym(fresh),
        "pdleak-post-failure-fresh-name"
    );

    // And a follow-up load of the GOOD file must succeed (the failed
    // load's thread-local remaps were cleared by RestoreCleanup).
    let mut restored = load_from_dump_with_proof(&good, crate::test_utils::unit_runtime())
        .expect("good load after failed load");
    assert_eq!(
        format_eval_result(&restored.eval_str("pdleak-canary-var")),
        "OK 7"
    );
}

#[test]
fn baked_stub_template_is_stack_state_independent() {
    // Regression guard for the bake's core determinism contract: the
    // template must not contain a single byte sourced from uninitialized
    // stack memory. The original whole-value field writes copied None
    // payload bytes from stack temporaries, which differ BY CALL SITE —
    // the dump-time and load-time witness hashes disagreed inside one
    // process. Building the template under deliberately different stack
    // garbage from distinct non-inlined call sites reproduces that class.
    use crate::emacs_core::pdump::mapped_heap::baked_stub_template;
    #[inline(never)]
    fn dirty_stack(seed: u8) -> u64 {
        let junk = [seed ^ 0xA5; 512];
        std::hint::black_box(&junk);
        junk.iter().map(|&b| u64::from(b)).sum()
    }
    #[inline(never)]
    fn site_a() -> Box<[u8]> {
        baked_stub_template(0x77)
    }
    #[inline(never)]
    fn site_b() -> Box<[u8]> {
        let x = dirty_stack(0x3C);
        let t = baked_stub_template(0x77);
        assert!(x > 0);
        t
    }
    let a = site_a();
    std::hint::black_box(dirty_stack(0x99));
    let b = site_b();
    let diffs: Vec<usize> = a
        .iter()
        .zip(b.iter())
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i)
        .collect();
    assert!(
        diffs.is_empty(),
        "template bytes differ across stack states at offsets {diffs:?} — \
         an uninitialized byte is reaching the baked image"
    );
}

#[test]
fn pdump_round_trips_font_spec_pseudovector() {
    crate::test_utils::init_test_tracing();
    use neovm_value::display_vocab::FontSpecSlot;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mut slots = [Value::NIL; FontSpecSlot::COUNT];
    slots[FontSpecSlot::Family.index()] = Value::symbol("Monospace");
    slots[FontSpecSlot::Weight.index()] = Value::symbol("bold");
    slots[FontSpecSlot::Size.index()] = Value::fixnum(14);
    slots[FontSpecSlot::Extra.index()] = Value::cons(
        Value::cons(Value::keyword("lang"), Value::symbol("en")),
        Value::NIL,
    );
    let spec = Value::make_font_spec(slots);
    eval.obarray.set_symbol_value("pdump-font-spec-test", spec);

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("font-spec.pdmp");
    dump_to_file(&eval, &path).expect("dump font-spec");
    drop(eval);

    let mut restored = load_from_dump_with_proof(&path, crate::test_utils::unit_runtime())
        .expect("load font-spec dump");
    assert_eq!(
        format_eval_result(&restored.eval_str(
            "(list (type-of pdump-font-spec-test) \
                   (vectorp pdump-font-spec-test) \
                   (prin1-to-string pdump-font-spec-test))"
        )),
        r##"OK (font-spec nil "#<font-spec nil nil Monospace nil nil bold nil nil 14 nil nil nil ((:lang . en))>")"##
    );
}

#[test]
fn pdump_round_trips_font_entity_pseudovector() {
    crate::test_utils::init_test_tracing();
    use neovm_value::display_vocab::{FontEntityHandle, FontEntitySlot};
    use neovm_value::heap_types::LispString;
    use neovm_value::tagged::header::{FontEntityData, FontEntityInternal};

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mut slots = [Value::NIL; FontEntitySlot::COUNT];
    slots[FontEntitySlot::Type.index()] = Value::symbol("ftcrhb");
    slots[FontEntitySlot::Foundry.index()] = Value::symbol("GNU");
    slots[FontEntitySlot::Family.index()] = Value::symbol("Monospace");
    slots[FontEntitySlot::Registry.index()] = Value::symbol("iso10646-1");
    slots[FontEntitySlot::Weight.index()] = Value::symbol("regular");
    slots[FontEntitySlot::Avgwidth.index()] = Value::fixnum(0);
    slots[FontEntitySlot::Extra.index()] = Value::cons(
        Value::cons(Value::keyword("lang"), Value::symbol("en")),
        Value::NIL,
    );
    let entity = Value::make_font_entity(FontEntityData::new(
        slots,
        FontEntityInternal::new(
            FontEntityHandle::new(42),
            Some(LispString::from_utf8("/tmp/mono.ttf")),
            Some(LispString::from_utf8("Mono-Regular")),
        ),
    ));
    eval.obarray
        .set_symbol_value("pdump-font-entity-test", entity);

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("font-entity.pdmp");
    dump_to_file(&eval, &path).expect("dump font-entity");
    drop(eval);

    let mut restored = load_from_dump_with_proof(&path, crate::test_utils::unit_runtime())
        .expect("load font-entity dump");
    assert_eq!(
        format_eval_result(&restored.eval_str(
            "(list (type-of pdump-font-entity-test) \
                   (vectorp pdump-font-entity-test) \
                   (prin1-to-string pdump-font-entity-test))"
        )),
        r##"OK (font-entity nil "#<font-entity ftcrhb GNU Monospace nil iso10646-1 regular nil nil nil nil nil 0>")"##
    );
    let restored_val = restored
        .eval_str("pdump-font-entity-test")
        .expect("restored font-entity binding");
    let restored_extra = restored_val
        .font_entity_slot(FontEntitySlot::Extra)
        .expect("restored font-entity extra slot");
    assert_eq!(
        crate::emacs_core::print::print_value(&restored_extra),
        "((:lang . en))",
        "unprinted FONT_EXTRA_INDEX slot must survive pdump reload"
    );
    let restored_data = restored_val
        .as_font_entity_data()
        .expect("restored font-entity payload");
    assert_eq!(
        restored_data.internal.handle(),
        None,
        "session-local host handle must clear on pdump load"
    );
    assert_eq!(
        restored_data
            .internal
            .file
            .as_ref()
            .and_then(|s| s.as_utf8_str()),
        Some("/tmp/mono.ttf")
    );
    assert_eq!(
        restored_data
            .internal
            .postscript_name
            .as_ref()
            .and_then(|s| s.as_utf8_str()),
        Some("Mono-Regular")
    );
}

#[cfg(test)]
#[path = "decode_hardening_test.rs"]
mod decode_hardening;

#[path = "bytecode_function_params.rs"]
mod bytecode_function_params;
