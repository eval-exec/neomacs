use super::*;

fn collect_symbol_row(ctx: &mut Context) -> usize {
    ctx.tagged_heap.request_gc_object_counts();
    ctx.gc_collect_exact();
    ctx.tagged_heap.gc_object_counts().symbols_used
}

#[test]
fn gc_rows_symbols_count_neo_seed_and_runtime_births_after_sweep() {
    // Admission lazily interns this native cache identity on the first GC.
    // Initialize it before activation so the controlled births below are
    // exactly the seven interned and five uninterned runtime symbols.
    neovm_text::emacs_core::casetab::standard_case_table_object_symbol_id();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let seed = neovm_value::intern::FIRST_WELL_KNOWN_SYM_ID as usize
        + neovm_value::intern::WellKnown::COUNT;
    assert_eq!(ctx.gc_symbols_used(), seed);
    assert_eq!(collect_symbol_row(&mut ctx), seed);
    let before = collect_symbol_row(&mut ctx);
    let name_prefix = neovm_value::intern::symbol_span_total();
    let mut held = Vec::new();
    for index in 0..7 {
        let name = format!("gc-row-runtime-{name_prefix}-{index}");
        held.push(Value::from_sym_id(ctx.obarray.intern_member(&name)));
    }
    for _ in 0..5 {
        held.push(Value::from_sym_id(
            neovm_value::intern::make_uninterned_symbol("gc-row-uninterned"),
        ));
    }
    assert_eq!(
        ctx.gc_symbols_used(),
        before,
        "last-sweep snapshot is stable"
    );
    let saved = save_scratch_gc_roots();
    push_scratch_gc_roots(&held);
    assert_eq!(collect_symbol_row(&mut ctx) - before, 12);
    let after = ctx.gc_symbols_used();
    assert_eq!(collect_symbol_row(&mut ctx), after, "no repeated addition");
    restore_scratch_gc_roots(saved);
}

/// The issue's reproducer: GNU `sweep_symbols` frees the uninterned symbols
/// nothing references, so the `garbage-collect` symbols row returns to its
/// level, and the next round reuses the freed ids instead of growing (#955).
const MAKE_SYMBOL_CHURN: &str = r#"
(let ((row (lambda () (nth 2 (assq 'symbols (garbage-collect)))))
      (i 0))
  (let ((before (funcall row)))
    (while (< i 100000)
      (make-symbol (format "g%d" i))
      (setq i (1+ i)))
    (- (funcall row) before)))"#;

#[test]
fn gc_rows_symbols_drop_unreachable_make_symbol_and_reuse_their_ids() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let delta = ctx.eval_str(MAKE_SYMBOL_CHURN).expect("first churn");
    assert_eq!(
        delta.as_fixnum(),
        Some(0),
        "100k unreachable make-symbol leave the symbols row where it was"
    );
    let span = neovm_value::intern::symbol_span_total();
    let delta = ctx.eval_str(MAKE_SYMBOL_CHURN).expect("second churn");
    assert_eq!(delta.as_fixnum(), Some(0));
    let growth = neovm_value::intern::symbol_span_total() - span;
    assert!(
        growth < 1_000,
        "the second round reuses the first round's ids, grew by {growth}"
    );
}

/// GNU `mark_specpdl` marks a dynamically bound symbol: unwinding writes
/// its cell, so its id must not be reused while the binding is live.
#[test]
fn a_symbol_bound_only_on_the_specpdl_survives_collection() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let bound = ctx
        .eval_str(r#"(make-symbol "reclaim-specbound")"#)
        .expect("make-symbol")
        .as_bare_symbol_id()
        .expect("a bare symbol");
    let depth = ctx.specpdl.len();
    ctx.try_specbind(bound, Value::fixnum(1))
        .expect("an uninterned symbol binds");
    ctx.gc_collect_exact();
    assert!(
        neovm_value::intern::is_collectable_for_test(bound),
        "the specpdl entry marked the symbol"
    );
    ctx.unbind_to(depth);
    ctx.gc_collect_exact();
    assert!(
        !neovm_value::intern::is_collectable_for_test(bound),
        "unbound, nothing reaches it"
    );
}

/// GNU marks a varalias target (alloc.c, SYMBOL_VARALIAS): an uninterned
/// target reached only through its alias stays allocated.
#[test]
fn an_uninterned_varalias_target_survives_collection() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let target = ctx
        .eval_str(
            r#"
(let ((target (make-symbol "reclaim-alias-target")))
  (defvaralias 'reclaim-test-alias target)
  target)"#,
        )
        .expect("defvaralias to an uninterned symbol")
        .as_bare_symbol_id()
        .expect("a bare symbol");
    ctx.gc_collect_exact();
    assert!(
        neovm_value::intern::is_collectable_for_test(target),
        "the alias cell marked its target"
    );
    let value = ctx
        .eval_str("(progn (setq reclaim-test-alias 2) reclaim-test-alias)")
        .expect("the alias still reaches its target");
    assert_eq!(value.as_fixnum(), Some(2));
}

#[test]
fn gc_rows_symbols_rebaseline_each_world_after_activation() {
    {
        let mut first = Context::new(crate::test_utils::unit_runtime());
        for _ in 0..9 {
            neovm_value::intern::make_uninterned_symbol("gc-row-prior-world");
        }
        assert!(collect_symbol_row(&mut first) >= SEED_SYMBOL_COUNT + 9);
    }
    let mut second = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(collect_symbol_row(&mut second), SEED_SYMBOL_COUNT);
}

#[test]
fn gc_rows_symbols_exclude_image_births_after_pdump_reconstruction() {
    let mut source = Context::new(crate::test_utils::unit_runtime());
    for _ in 0..11 {
        neovm_value::intern::make_uninterned_symbol("gc-row-image-symbol");
    }
    collect_symbol_row(&mut source);
    let restored = crate::emacs_core::pdump::clone_active_evaluator(&mut source)
        .expect("symbol-row snapshot reconstruction");
    drop(source);
    let mut restored = restored.resume().expect("resume restored evaluator");
    assert_eq!(collect_symbol_row(&mut restored), SEED_SYMBOL_COUNT);
    let before = collect_symbol_row(&mut restored);
    for _ in 0..3 {
        neovm_value::intern::make_uninterned_symbol("gc-row-after-image");
    }
    assert_eq!(collect_symbol_row(&mut restored) - before, 3);
}

#[test]
fn pdump_reconstruction_does_not_charge_runtime_bytes_since_gc() {
    let mut source = Context::new(crate::test_utils::unit_runtime());
    let restored = crate::emacs_core::pdump::clone_active_evaluator(&mut source)
        .expect("pdump snapshot reconstruction");
    drop(source);
    let restored = restored.resume().expect("resume restored evaluator");
    assert_eq!(
        restored.tagged_heap.bytes_since_gc_exact(),
        0,
        "pdump reconstruction must not charge image-baseline objects to bytes_since_gc"
    );
}

#[test]
fn hash_user_callback_suppresses_allocation_and_explicit_gc_even_under_in_flight_mark() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Bootstrap one completed STW cycle so concurrent marking is eligible, then
    // arm a tight threshold and drive an allocation-triggered concurrent mark.
    ctx.gc_collect_exact();
    ctx.set_gc_threshold(64 * 1024);
    ctx.eval_str(
        r#"
(progn
  (defvar gp-inhibit-inside nil)
  (let ((table nil)
        (burn nil)
        (i 0))
    ;; Cross threshold to start a background concurrent mark if admitted.
    (while (< i 4000)
      (setq burn (cons (cons i i) burn)
            i (1+ i)))
    (define-hash-table-test
     'gp-inhibit-alloc-test
     (lambda (a b) (equal a b))
     (lambda (_k)
       (let ((before gcs-done)
             (explicit-res (garbage-collect))
             (heavy nil)
             (j 0))
         ;; Allocate well past 4x threshold inside the user-test guard.
         (while (< j 16000)
           (setq heavy (cons (cons j j) heavy)
                 j (1+ j)))
         (setq gp-inhibit-inside
               (list (null explicit-res)
                     (garbage-collect-maybe 1)
                     (= before gcs-done)))
         0)))
    (setq table (make-hash-table :test 'gp-inhibit-alloc-test))
    (puthash "k" 'v table)
    (setq gp-inhibit-inside nil)
    (gethash (copy-sequence "k") table)))
"#,
    )
    .expect("hash callback eval succeeds");
    let inside = ctx
        .eval_str("gp-inhibit-inside")
        .expect("read gp-inhibit-inside");
    assert_eq!(
        crate::emacs_core::print::print_value(&inside),
        "(t nil t)",
        "inside user hash-test guard, explicit GC returns nil, inhibited garbage-collect-maybe 1 returns nil (GNU HI_THRESHOLD countdown), and gcs-done must not advance even under heavy allocation"
    );
}

#[test]
fn release_unreached_uninterned_symbols_evicts_world_side_attachments() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let sym = ctx
        .eval_str(r#"(let ((s (make-symbol "reclaim-attach-probe"))) (fset s (lambda () 1)) (funcall s) s)"#)
        .expect("create and call uninterned symbol")
        .as_bare_symbol_id()
        .expect("bare symbol");
    let sym_mode = ctx.symbol_mode();
    // Attach entries across World-side tables keyed by `SymId`:
    // 1. `watchers` (inserted directly without trapping so the cell is releasable)
    ctx.watchers
        .add_watcher(sym, Value::symbol("ignore"), sym_mode);
    // 2. `named_call_cache` (already populated by `funcall`, ensure present)
    ctx.store_named_call_cache(
        sym,
        crate::emacs_core::eval::NamedCallTarget::Obarray(Value::NIL),
    );
    // 3. `SymbolPropertyRevision::OBSERVED`
    neovm_value::symbol::SymbolPropertyRevision::observe(sym);

    assert!(ctx.watchers.has_watchers(sym));
    assert!(ctx.named_call_cache.contains_key(sym));
    assert!(neovm_value::symbol::SymbolPropertyRevision::is_observed_for_test(sym));

    // Drop all Lisp references and run a full GC.
    ctx.gc_collect_exact();

    assert!(
        !neovm_value::intern::is_collectable_for_test(sym),
        "unreachable uninterned symbol must be condemned and released"
    );
    assert!(
        !ctx.watchers.has_watchers(sym),
        "watchers entry must be evicted on symbol release"
    );
    assert!(
        !ctx.named_call_cache.contains_key(sym),
        "named_call_cache entry must be evicted on symbol release"
    );
    assert!(
        !neovm_value::symbol::SymbolPropertyRevision::is_observed_for_test(sym),
        "SymbolPropertyRevision::OBSERVED must be evicted on symbol release"
    );
}

#[test]
fn qsbr_defers_context_symbol_id_reuse_while_export_pin_is_active() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let sym = ctx
        .eval_str(r#"(make-symbol "reclaim-ctx-qsbr-probe")"#)
        .expect("make-symbol")
        .as_bare_symbol_id()
        .expect("bare symbol");

    // Hold a G6 ExportEpochPin so registered_count > 1 during collection release.
    let export_pin = ctx.tagged_heap.reclaim_registry().acquire_export_pin();
    ctx.gc_collect_exact();

    assert!(
        !neovm_value::intern::is_collectable_for_test(sym),
        "symbol is condemned and released from collectable set"
    );
    assert!(
        !ctx.reclaim_participant().retire_bag().is_empty(),
        "released SymId batch must stay deferred in RetireBag while ExportEpochPin is active"
    );

    // Drop the export pin and run another release pass at a clean safepoint.
    drop(export_pin);
    ctx.release_unreached_uninterned_symbols();
    assert!(
        ctx.reclaim_participant().retire_bag().is_empty(),
        "RetireBag must drain once the ExportEpochPin drops and QSBR advances"
    );
}

#[test]
fn make_symbol_and_reader_gensyms_leak_zero_name_atoms_and_survive_text_prop_chains() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Warm up Lisp builtins/symbols used by the loop before snapshotting `name_span_total`.
    let _ = ctx
        .eval_str(r##"(progn (make-symbol (format "warm-%d" 0)) (car (read-from-string "#:warm-r0")) (garbage-collect) nil)"##)
        .expect("warmup");
    let atoms_before = neovm_value::intern::name_span_total();
    let span_before = neovm_value::intern::symbol_span_total();

    ctx.eval_str(
        r##"
(let ((i 0))
  (while (< i 20000)
    (make-symbol (format "soak-g%d" i))
    (setq i (1+ i)))
  (garbage-collect)
  (setq i 0)
  (while (< i 5000)
    (car (read-from-string (format "#:soak-r%d" i)))
    (setq i (1+ i)))
  (garbage-collect)
  nil)"##,
    )
    .expect("soak make-symbol and reader gensym");

    let atoms_after = neovm_value::intern::name_span_total();
    assert_eq!(
        atoms_after, atoms_before,
        "unique counter-style make-symbol and #: reader gensyms must leak 0 StringInterner atoms"
    );

    // Second round reuses the released SymIds rather than growing the table.
    let span_mid = neovm_value::intern::symbol_span_total();
    assert!(span_mid >= span_before);
    ctx.eval_str(
        r#"
(let ((i 0))
  (while (< i 20000)
    (make-symbol (format "soak2-g%d" i))
    (setq i (1+ i)))
  (garbage-collect)
  nil)"#,
    )
    .expect("second soak");
    assert_eq!(neovm_value::intern::name_span_total(), atoms_before);
    let span_growth = neovm_value::intern::symbol_span_total() - span_mid;
    assert!(
        span_growth < 500,
        "second soak should reuse SymIds, grew by {span_growth}"
    );

    // Transitive HeapOnly chain through string text properties:
    // outer_sym -> outer_name --(text-prop 'ref)--> inner_sym -> inner_name.
    let res = ctx
        .eval_str(
            r#"
(let* ((inner (make-symbol (copy-sequence "chain-inner")))
       (outer-name (copy-sequence "chain-outer"))
       (_ (put-text-property 0 5 'ref inner outer-name))
       (outer (make-symbol outer-name)))
  (setq inner nil outer-name nil)
  (garbage-collect)
  (garbage-collect)
  (list (symbol-name outer)
        (symbol-name (get-text-property 0 'ref (symbol-name outer)))))"#,
        )
        .expect("text-property chain across GC");
    assert_eq!(
        crate::emacs_core::print::print_value(&res),
        r##"(#("chain-outer" 0 5 (ref chain-inner)) "chain-inner")"##
    );

    // Pdump round-trip with live HeapOnly uninterned symbols and swept holes.
    let _ = ctx
        .eval_str(r#"(defvar reclaim-pdump-live-gensym (make-symbol (copy-sequence "pdump-heap-only-live")))"#)
        .expect("define live HeapOnly symbol");
    ctx.gc_collect_exact();
    let restored = crate::emacs_core::pdump::clone_active_evaluator(&mut ctx)
        .expect("pdump clone with HeapOnly symbols and swept holes");
    drop(ctx);
    let mut restored = restored.resume().expect("resume restored evaluator");
    let restored_name = restored
        .eval_str("(symbol-name reclaim-pdump-live-gensym)")
        .expect("read restored HeapOnly symbol name");
    assert_eq!(
        crate::emacs_core::print::print_value(&restored_name),
        r#""pdump-heap-only-live""#
    );
}

#[test]
fn pre_activation_uninterned_release_does_not_swallow_post_activation_births() {
    neovm_text::emacs_core::casetab::standard_case_table_object_symbol_id();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Create 8 collectable uninterned symbols BEFORE re-capturing the
    // activation baseline (simulating pre-activation bootstrap/image gensyms).
    let mut pre_ids = Vec::new();
    for i in 0..8 {
        let sym = ctx
            .eval_str(&format!(r#"(make-symbol "pre-act-{i}")"#))
            .expect("pre-activation make-symbol")
            .as_bare_symbol_id()
            .expect("bare symbol");
        pre_ids.push(sym);
    }
    ctx.capture_gc_symbol_census_after_activation();
    assert_eq!(ctx.gc_symbols_used(), SEED_SYMBOL_COUNT);

    // Release all 8 pre-activation uninterned symbols via a full collection.
    assert_eq!(collect_symbol_row(&mut ctx), SEED_SYMBOL_COUNT);
    for id in pre_ids {
        assert!(
            !neovm_value::intern::is_collectable_for_test(id),
            "pre-activation symbol must be released"
        );
    }

    // Now allocate 3 live post-activation symbols: the pre-activation releases
    // must NOT offset or swallow these 3 post-activation runtime births.
    let prefix = neovm_value::intern::symbol_span_total();
    let mut held = Vec::new();
    for i in 0..3 {
        held.push(Value::from_sym_id(
            ctx.obarray
                .intern_member(&format!("post-act-birth-{prefix}-{i}")),
        ));
    }
    let saved = save_scratch_gc_roots();
    push_scratch_gc_roots(&held);
    assert_eq!(
        collect_symbol_row(&mut ctx),
        SEED_SYMBOL_COUNT + 3,
        "releasing pre-activation symbols must not swallow post-activation runtime births"
    );
    restore_scratch_gc_roots(saved);
}

#[test]
fn gc_rows_symbols_reports_free_symbol_count_after_reclamation() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Hold all 500 gensyms in a list first so they cannot be reclaimed and
    // reused one-by-one during allocation under `NEOVM_GC_STRESS=1`, then
    // drop the list and collect so all 500 land on `free_ids` together.
    let free = ctx
        .eval_str(
            r#"
(let ((i 0) (batch nil))
  (while (< i 500)
    (setq batch (cons (make-symbol (format "free-row-g%d" i)) batch))
    (setq i (1+ i)))
  (setq batch nil)
  (nth 3 (assq 'symbols (garbage-collect))))"#,
        )
        .expect("garbage-collect symbols free count");
    let free = free.as_fixnum().expect("free count is a fixnum");
    assert!(
        free >= 500,
        "garbage-collect symbols FREE count must reflect released SymIds on the free list, got {free}"
    );
}

#[test]
fn c2_custom_obarray_keeps_reachable_symbols_and_reclaims_uninterned_or_dropped_obarray() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let kept = ctx
        .eval_str(
            r#"
(progn
  (defvar c2-test-ob (obarray-make))
  (let ((s1 (intern "alpha" c2-test-ob))
        (s2 (intern "beta" c2-test-ob)))
    (set s1 42)
    (set s2 99)
    (garbage-collect)
    (list s1 s2 (eq s1 (intern-soft "alpha" c2-test-ob)) (eq s2 (intern-soft "beta" c2-test-ob)))))"#,
        )
        .expect("intern in custom obarray");
    let items = neovm_value::value::list_to_vec(&kept).expect("list");
    let s1 = items[0].as_bare_symbol_id().expect("s1 sym");
    let s2 = items[1].as_bare_symbol_id().expect("s2 sym");
    assert!(items[2].is_truthy(), "s1 stayed live in custom obarray");
    assert!(items[3].is_truthy(), "s2 stayed live in custom obarray");
    assert!(neovm_value::intern::is_collectable_for_test(s1));
    assert!(neovm_value::intern::is_collectable_for_test(s2));

    // Unintern s1 from the custom obarray: s1 becomes collectable, s2 stays live.
    let removed = ctx
        .eval_str(r#"(prog1 (unintern "alpha" c2-test-ob) (garbage-collect))"#)
        .expect("unintern alpha");
    assert!(removed.is_truthy());
    assert!(
        !neovm_value::intern::is_collectable_for_test(s1),
        "symbol uninterned from custom obarray must be reclaimed on GC"
    );
    assert!(
        neovm_value::intern::is_collectable_for_test(s2),
        "remaining symbol in reachable custom obarray must survive GC"
    );

    // Dropping the custom obarray itself frees s2 as well.
    let _ = ctx
        .eval_str("(progn (setq c2-test-ob nil) (garbage-collect) nil)")
        .expect("drop custom obarray");
    assert!(
        !neovm_value::intern::is_collectable_for_test(s2),
        "symbols in an unreachable custom obarray must be reclaimed on GC"
    );
}

#[test]
fn weak_hash_table_reclaims_unreachable_uninterned_symbol_keys_and_values() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let ids = ctx
        .eval_str(
            r#"
(progn
  (defvar weak-key-ht (make-hash-table :test 'eq :weakness 'key))
  (defvar weak-val-ht (make-hash-table :test 'eq :weakness 'value))
  (defvar weak-held-key (make-symbol "weak-held-key"))
  (defvar weak-held-val (make-symbol "weak-held-val"))
  (let ((dead-key (make-symbol "weak-dead-key"))
        (dead-val (make-symbol "weak-dead-val")))
    (puthash weak-held-key 'kept-v weak-key-ht)
    (puthash dead-key 'dropped-v weak-key-ht)
    (puthash 'kept-k weak-held-val weak-val-ht)
    (puthash 'dropped-k dead-val weak-val-ht)
    (list weak-held-key dead-key weak-held-val dead-val)))"#,
        )
        .expect("setup weak hash tables");
    let items = neovm_value::value::list_to_vec(&ids).expect("list");
    let held_key = items[0].as_bare_symbol_id().expect("held_key");
    let dead_key = items[1].as_bare_symbol_id().expect("dead_key");
    let held_val = items[2].as_bare_symbol_id().expect("held_val");
    let dead_val = items[3].as_bare_symbol_id().expect("dead_val");

    ctx.gc_collect_exact();

    let after = ctx
        .eval_str(
            r#"(list (hash-table-count weak-key-ht)
                     (gethash weak-held-key weak-key-ht)
                     (hash-table-count weak-val-ht)
                     (symbol-name (gethash 'kept-k weak-val-ht)))"#,
        )
        .expect("check weak tables after GC");
    assert_eq!(
        crate::emacs_core::print::print_value(&after),
        r#"(1 kept-v 1 "weak-held-val")"#
    );
    assert!(neovm_value::intern::is_collectable_for_test(held_key));
    assert!(!neovm_value::intern::is_collectable_for_test(dead_key));
    assert!(neovm_value::intern::is_collectable_for_test(held_val));
    assert!(!neovm_value::intern::is_collectable_for_test(dead_val));
}

#[test]
fn c3_read_print_circle_gensym_survives_gc() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let res = ctx
        .eval_str(
            r##"
(let* ((pair (car (read-from-string "(#1=#:g #1#)")))
       (print-circle t)
       (print-gensym t))
  (garbage-collect)
  (list (eq (car pair) (car (cdr pair)))
        (prin1-to-string pair)))"##,
        )
        .expect("read/print circle gensym");
    assert_eq!(
        crate::emacs_core::print::print_value(&res),
        r##"(t "(#1=#:g #1#)")"##
    );
}

#[test]
fn self_referencing_unreachable_gensym_cells_are_reclaimed_and_live_chains_survive() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Exact minibuffer-with-setup-hook shape (GNU files.el:1939-1952, lexical-binding: t):
    // unreachable gensym whose lexical closure function, value, and plist reach itself.
    let self_ref_form = r#"
(eval
 '(let ((first nil) (i 0))
    (while (< i 500)
      (let ((s (make-symbol (format "selfref-%d" i))))
        (if (null first) (setq first s))
        (fset s (lambda () s))
        (set s (list s))
        (put s 'self s))
      (setq i (1+ i)))
    first)
 t)"#;

    // Warm up canonical symbols referenced by the test form itself and settle GC.
    let _ = ctx.eval_str(self_ref_form).expect("warmup self-ref");
    let before = collect_symbol_row(&mut ctx);

    let dead_id = ctx
        .eval_str(self_ref_form)
        .expect("build self-referencing gensyms")
        .as_bare_symbol_id()
        .expect("bare symbol");

    // Once `dead_id` is no longer rooted on the Lisp stack, ALL 500 self-ref
    // gensyms must be reclaimed on GC.
    let after = collect_symbol_row(&mut ctx);
    assert_eq!(
        after, before,
        "self-referencing unreachable gensyms (value/function/plist cycles) must be reclaimed"
    );
    assert!(
        !neovm_value::intern::is_collectable_for_test(dead_id),
        "self-referencing unreachable gensym must be condemned and released"
    );

    // Transitive live chain under lexical binding:
    // root -> s1 --(closure function)--> s2 --(value)--> s3 --(plist)--> (cons 42 "ok").
    let res = ctx
        .eval_str(
            r#"
(eval
 '(let ((s1 (make-symbol (copy-sequence "chain-s1")))
        (s2 (make-symbol (copy-sequence "chain-s2")))
        (s3 (make-symbol (copy-sequence "chain-s3"))))
    (put s3 'payload (cons 42 (copy-sequence "ok")))
    (set s2 s3)
    (fset s1 (let ((target s2)) (lambda () target)))
    (setq s2 nil s3 nil)
    (garbage-collect)
    (garbage-collect)
    (let* ((got2 (funcall s1))
           (got3 (symbol-value got2)))
      (list (symbol-name s1)
            (symbol-name got2)
            (symbol-name got3)
            (get got3 'payload))))
 t)"#,
        )
        .expect("live transitive gensym chain");
    assert_eq!(
        crate::emacs_core::print::print_value(&res),
        r#"("chain-s1" "chain-s2" "chain-s3" (42 . "ok"))"#
    );
}

#[test]
fn gensym_cell_mutation_and_print_leak_zero_string_interner_atoms() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Warm up symbol names used by the test form itself (e.g. `prop`, `print-gensym`).
    let _ = ctx
        .eval_str(
            r#"
(let ((i 0) (print-gensym t) (print-circle t))
  (let ((s (make-symbol "warm-c5")))
    (set s i)
    (fset s (let ((n i)) (lambda () n)))
    (put s 'prop i)
    (prin1-to-string (list s s)))
  (setq i (1+ i))
  (garbage-collect))"#,
        )
        .expect("warmup");

    let atoms_before = neovm_value::intern::name_span_total();
    ctx.eval_str(
        r#"
(let ((i 0) (print-gensym t) (print-circle t))
  (while (< i 500)
    (let ((s (make-symbol (format "c5-cell-print-%d" i))))
      (set s i)
      (fset s (let ((n i)) (lambda () n)))
      (put s 'prop i)
      (prin1-to-string (list s s)))
    (setq i (1+ i)))
  (garbage-collect)
  nil)"#,
    )
    .expect("soak set/fset/put/prin1-to-string on gensyms");
    let atoms_after = neovm_value::intern::name_span_total();
    assert_eq!(
        atoms_after, atoms_before,
        "set/fset/put/prin1-to-string on HeapOnly gensyms must leak 0 StringInterner atoms"
    );
}

#[test]
fn contended_gc_sweeps_weak_table_reached_through_rescued_gensym_cell() {
    use std::sync::{Arc, Barrier};

    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Settle first-GC lazy symbol initialization (e.g. `standard-case-table-object`
    // in admission) before holding a shared symbol-registry read guard across GC.
    ctx.gc_collect_exact();
    let sym = ctx
        .eval_str(
            r#"
(let ((s (make-symbol (copy-sequence "contended-weak-gensym")))
      (ht (make-hash-table :test 'eq :weakness 'key)))
  (puthash (cons 1 2) 'v ht)
  (set s ht)
  s)"#,
        )
        .expect("setup gensym holding weak hash table")
        .as_bare_symbol_id()
        .expect("bare symbol");

    // Hold a shared read guard on a peer thread across `gc_collect_exact` so
    // `SymbolReclaimLock::acquire_for_gc` contends and keeps `sym` (and its
    // value cell's weak hash table) alive inside the ordinary fixpoint BEFORE
    // `mark_and_sweep_weak_tables`.
    let acquired = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let acquired_bg = Arc::clone(&acquired);
    let release_bg = Arc::clone(&release);
    let reader = std::thread::spawn(move || {
        let _guard = neovm_value::intern::hold_symbol_registry_read_for_test();
        acquired_bg.wait();
        release_bg.wait();
    });
    acquired.wait();

    ctx.gc_collect_exact();

    release.wait();
    reader.join().expect("reader thread");

    assert!(
        neovm_value::intern::is_collectable_for_test(sym),
        "contended cycle must keep the gensym alive"
    );
    let ht = ctx
        .obarray
        .find_symbol_value(sym)
        .expect("rescued gensym value cell still holds the weak hash table");
    let count = ht
        .as_hash_table()
        .expect("rescued value is still a live hash table")
        .data
        .len();
    assert_eq!(
        count, 0,
        "weak hash table reached only via contended gensym rescue must be weak-swept before object sweep"
    );

    // On a subsequent uncontended collection, the unreferenced gensym is
    // condemned and released cleanly.
    let released_before = ctx.tagged_heap.released_symbol_count();
    ctx.gc_collect_exact();
    assert!(
        !neovm_value::intern::is_collectable_for_test(sym),
        "uncontended follow-up cycle must condemn and release the gensym"
    );
    assert_eq!(
        ctx.tagged_heap.released_symbol_count(),
        released_before + 1,
        "uncontended follow-up cycle must release the previously rescued gensym slot"
    );
}

#[test]
fn releasing_gensym_with_swept_bytecode_function_does_not_pin_freed_bytecode() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let released_before = ctx.tagged_heap.released_symbol_count();
    let sym = ctx
        .eval_str(
            r#"(let ((g (make-symbol "swept-bc-fn-sym")))
                 (fset g (make-byte-code 0 "\300\207" [42] 1))
                 g)"#,
        )
        .expect("bind bytecode function on uninterned symbol")
        .as_bare_symbol_id()
        .expect("bare symbol");
    assert!(neovm_value::intern::is_collectable_for_test(sym));

    // Full GC condemns `sym` and sweeps its bytecode function object BEFORE
    // `release_unreached_symbol` clears the function cell. Releasing MUST NOT
    // dereference or pin the swept bytecode object in `REDEFINED_PINS`.
    ctx.gc_collect_exact();
    assert_eq!(ctx.tagged_heap.released_symbol_count(), released_before + 1);
    assert!(!neovm_value::intern::is_collectable_for_test(sym));
    // `jit::cache` exists only with the jit feature. The release and the
    // follow-up call below still run in a no-JIT build.
    #[cfg(feature = "jit")]
    assert!(
        crate::emacs_core::jit::cache::redefined_pins_for_test()
            .iter()
            .all(|pin| pin.sym != sym),
        "releasing a condemned symbol must not pin its swept bytecode"
    );

    // Churn bytecode objects and reuse the released SymId, then run a follow-up
    // GC to verify no dangling bytecode pointer was left in `REDEFINED_PINS`.
    let res = ctx
        .eval_str(
            r#"(let ((reused (make-symbol "reused-after-bc-release"))
                     (i 0))
                 (while (< i 32)
                   (make-byte-code 0 "\300\207" [99] 1)
                   (setq i (1+ i)))
                 (fset reused (make-byte-code 0 "\300\207" [7] 1))
                 (garbage-collect)
                 (funcall reused))"#,
        )
        .expect("call function on reused symbol after GC");
    assert_eq!(res.as_fixnum(), Some(7));
}

#[test]
fn releasing_unreached_gensym_evicts_all_three_symbol_dispatch_caches() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Evaluate bytecode before creating unrooted `sym` so `NEOVM_GC_STRESS=1`
    // cannot trigger a safepoint collection of `sym` prior to the pre-GC
    // assertions below.
    let bc = ctx
        .eval_str(r#"(make-byte-code 0 "\300\207" [1] 1)"#)
        .expect("bytecode");
    let released_before = ctx.tagged_heap.released_symbol_count();
    let sym = ctx
        .eval_str(r#"(make-symbol "evict-all-caches-gensym")"#)
        .expect("make-symbol")
        .as_bare_symbol_id()
        .expect("bare symbol");
    assert!(neovm_value::intern::is_collectable_for_test(sym));
    let epoch = ctx.obarray.function_epoch();

    // Populate all three per-Context symbol dispatch caches for `sym` WITHOUT
    // installing a function cell in `obarray`, so releasing `sym` does NOT bump
    // `function_epoch` (`had_function == false`).
    ctx.named_call_cache
        .insert(sym, epoch, NamedCallTarget::Void);
    ctx.form_head_cache
        .push(sym, epoch, super::super::dispatch_class::FormHead::EMPTY);
    static DUMMY_OPS: [crate::emacs_core::bytecode::Op; 1] =
        [crate::emacs_core::bytecode::Op::Return];
    ctx.symbol_bytecode_call_cache
        .plant_prepared_bytecode_for_test(sym, epoch, bc, &DUMMY_OPS, 0, 0, true);

    assert!(ctx.named_call_cache.contains_key(sym));
    assert!(!ctx.form_head_cache.is_empty_at(sym));
    assert!(!ctx.symbol_bytecode_call_cache.is_empty_at(sym));

    let epoch_before_gc = ctx.obarray.function_epoch();
    ctx.gc_collect_exact();
    assert_eq!(
        ctx.tagged_heap.released_symbol_count(),
        released_before + 1,
        "unreached gensym must be released by GC"
    );
    assert!(!neovm_value::intern::is_collectable_for_test(sym));
    assert_eq!(
        ctx.obarray.function_epoch(),
        epoch_before_gc,
        "releasing a functionless gensym must not depend on function_epoch bumping"
    );
    assert!(
        !ctx.named_call_cache.contains_key(sym),
        "named_call_cache must evict released uninterned symbol"
    );
    assert!(
        ctx.form_head_cache.is_empty_at(sym),
        "form_head_cache must evict released uninterned symbol"
    );
    assert!(
        ctx.symbol_bytecode_call_cache.is_empty_at(sym),
        "symbol_bytecode_call_cache must evict released uninterned symbol"
    );
}
