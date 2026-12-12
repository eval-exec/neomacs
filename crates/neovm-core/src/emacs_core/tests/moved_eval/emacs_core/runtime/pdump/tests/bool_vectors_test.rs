//! Packed bool-vectors (`BoolVectorObj`, P3.2 L0.2) survive a pdump round
//! trip: their bits, their identity where two holders share one, `equal`
//! hash-table keys, and a category table's shared category sets.
// API-drift shims (post-split re-home): the pre-split test reached the
// pdump module's `dump_to_file`/`load_from_dump` through `use super::*`;
// `load_from_dump` now lives in core's load_boot and the evaluator is built
// through the core test facade.
use crate::emacs_core::eval::Context;
use crate::emacs_core::load_boot::load_from_dump;
use crate::emacs_core::pdump::dump_to_file;
use neovm_value::value::Value;

fn eval(ctx: &mut Context, src: &str) -> Value {
    let v = ctx.eval_str(src).unwrap_or_else(|e| panic!("{src}: {e:?}"));
    crate::emacs_core::eval::push_scratch_gc_root(v);
    v
}

fn printed(ctx: &mut Context, src: &str) -> String {
    crate::emacs_core::print::print_value(&eval(ctx, src)).into_lisp_text()
}

#[test]
fn packed_bool_vectors_round_trip_with_their_identity() {
    crate::test_utils::init_test_tracing();
    let scratch_base = crate::emacs_core::eval::save_scratch_gc_roots();
    let mut ctx = crate::test_utils::new_context();
    eval(
        &mut ctx,
        "(progn
           (defvar pbv-a (make-bool-vector 70 nil))
           (aset pbv-a 0 t) (aset pbv-a 64 t) (aset pbv-a 69 t)
           (defvar pbv-shared (list pbv-a pbv-a))
           (defvar pbv-empty (make-bool-vector 0 t))
           (defvar pbv-table (make-hash-table :test 'equal))
           (puthash (bool-vector t nil t) 'small pbv-table)
           (puthash (make-bool-vector 200 t) 'large pbv-table)
           (define-category ?Q \"pbv test category\")
           (modify-category-entry ?q ?Q)
           (defvar pbv-set (char-category-set ?q)))",
    );
    assert!(eval(&mut ctx, "pbv-a").is_bool_vector_obj());

    let dir = tempfile::tempdir().unwrap();
    let dump_path = dir.path().join("bool-vectors.pdump");
    dump_to_file(&ctx, &dump_path).expect("dump should succeed");
    crate::emacs_core::eval::restore_scratch_gc_roots(scratch_base);
    drop(ctx);
    let mut loaded = load_from_dump(&dump_path).expect("load should succeed");

    assert!(eval(&mut loaded, "pbv-a").is_bool_vector_obj());
    assert_eq!(
        printed(
            &mut loaded,
            "(list (bool-vector-p pbv-a) (length pbv-a) (aref pbv-a 0) (aref pbv-a 1) \
                   (aref pbv-a 64) (aref pbv-a 69) (bool-vector-count-population pbv-a) \
                   (eq (car pbv-shared) (car (cdr pbv-shared))) (eq (car pbv-shared) pbv-a) \
                   pbv-empty (length pbv-empty))"
        ),
        "(t 70 t nil t t 3 t t #&0\"\" 0)"
    );
    // Equal-table keys hash the same after the load.
    assert_eq!(
        printed(
            &mut loaded,
            "(list (gethash (bool-vector t nil t) pbv-table) \
                   (gethash (make-bool-vector 200 t) pbv-table) \
                   (gethash (make-bool-vector 200 nil) pbv-table))"
        ),
        "(small large nil)"
    );
    // The category set came back as a packed bool-vector the table still
    // answers with.
    assert_eq!(
        printed(
            &mut loaded,
            "(list (bool-vector-p pbv-set) (length pbv-set) (aref pbv-set ?Q) \
                   (eq pbv-set (char-category-set ?q)) \
                   (category-set-mnemonics (char-category-set ?q)))"
        ),
        "(t 128 t t \"Q\")"
    );
    // Mutation after the load is visible through every holder.
    eval(&mut loaded, "(aset pbv-a 1 t)");
    assert_eq!(printed(&mut loaded, "(aref (car (cdr pbv-shared)) 1)"), "t");
    loaded.gc_collect_exact();
    assert_eq!(
        printed(&mut loaded, "(bool-vector-count-population pbv-a)"),
        "4"
    );
}

#[test]
fn bool_vectors_inline_boundary_and_spill_pdump_round_trip() {
    crate::test_utils::init_test_tracing();
    let scratch_base = crate::emacs_core::eval::save_scratch_gc_roots();
    let mut ctx = crate::test_utils::new_context();
    eval(
        &mut ctx,
        "(progn
           (defvar pbv-0 (make-bool-vector 0 nil))
           (defvar pbv-1 (make-bool-vector 1 t))
           (defvar pbv-64 (make-bool-vector 64 nil))
           (aset pbv-64 0 t) (aset pbv-64 63 t)
           (defvar pbv-127 (make-bool-vector 127 nil))
           (aset pbv-127 0 t) (aset pbv-127 64 t) (aset pbv-127 126 t)
           (defvar pbv-128 (make-bool-vector 128 nil))
           (aset pbv-128 0 t) (aset pbv-128 63 t) (aset pbv-128 64 t) (aset pbv-128 127 t)
           (defvar pbv-129 (make-bool-vector 129 nil))
           (aset pbv-129 0 t) (aset pbv-129 127 t) (aset pbv-129 128 t)
           (defvar pbv-256 (make-bool-vector 256 t))
           (aset pbv-256 128 nil) (aset pbv-256 255 nil)
           (defvar pbv-1024 (make-bool-vector 1024 nil))
           (aset pbv-1024 0 t) (aset pbv-1024 512 t) (aset pbv-1024 1023 t)
           (defvar pbv-pair-128 (cons pbv-128 pbv-128))
           (defvar pbv-pair-129 (cons pbv-129 pbv-129))
           (defvar pbv-ht (make-hash-table :test 'equal))
           (puthash pbv-128 'exact-inline pbv-ht)
           (puthash pbv-129 'first-spill pbv-ht)
           (puthash pbv-1024 'large-spill pbv-ht)
           (defvar pbv-cat (copy-category-table (standard-category-table))))",
    );

    let dir = tempfile::tempdir().unwrap();
    let dump_path = dir.path().join("bool-vectors-boundary.pdump");
    dump_to_file(&ctx, &dump_path).expect("dump should succeed");
    crate::emacs_core::eval::restore_scratch_gc_roots(scratch_base);
    drop(ctx);
    let mut loaded = load_from_dump(&dump_path).expect("load should succeed");

    // Verify lengths, boundary bits, populations, and shared identity across
    // inline (0, 1, 64, 127, 128) and spilled (129, 256, 1024) bool-vectors.
    assert_eq!(
        printed(
            &mut loaded,
            "(list (length pbv-0) (bool-vector-count-population pbv-0)
                   (length pbv-1) (aref pbv-1 0)
                   (length pbv-64) (aref pbv-64 0) (aref pbv-64 63) (bool-vector-count-population pbv-64)
                   (length pbv-127) (aref pbv-127 126) (bool-vector-count-population pbv-127)
                   (length pbv-128) (aref pbv-128 0) (aref pbv-128 63) (aref pbv-128 64) (aref pbv-128 127)
                   (bool-vector-count-population pbv-128)
                   (length pbv-129) (aref pbv-129 0) (aref pbv-129 127) (aref pbv-129 128)
                   (bool-vector-count-population pbv-129)
                   (length pbv-256) (aref pbv-256 127) (aref pbv-256 128) (aref pbv-256 254) (aref pbv-256 255)
                   (bool-vector-count-population pbv-256)
                   (length pbv-1024) (aref pbv-1024 512) (aref pbv-1024 1023)
                   (bool-vector-count-population pbv-1024)
                   (eq (car pbv-pair-128) (cdr pbv-pair-128))
                   (eq (car pbv-pair-129) (cdr pbv-pair-129)))"
        ),
        "(0 0 1 t 64 t t 2 127 t 3 128 t t t t 4 129 t t t 3 256 t nil t nil 254 1024 t t 3 t t)"
    );

    // Equal hash keys match newly constructed inline and spilled bool-vectors.
    assert_eq!(
        printed(
            &mut loaded,
            "(list (gethash (copy-sequence pbv-128) pbv-ht)
                   (gethash (copy-sequence pbv-129) pbv-ht)
                   (gethash (copy-sequence pbv-1024) pbv-ht))"
        ),
        "(exact-inline first-spill large-spill)"
    );

    // Post-load mutation, copy-category-table, and GC survival/reclamation.
    eval(
        &mut loaded,
        "(progn
           (aset pbv-128 100 t)
           (aset pbv-129 100 t)
           (let ((tmp-cat (copy-category-table pbv-cat)))
             (if (null (category-table-p tmp-cat))
                 (error \"expected category table\"))))",
    );
    loaded.gc_collect_exact();
    assert_eq!(
        printed(
            &mut loaded,
            "(list (aref (cdr pbv-pair-128) 100) (bool-vector-count-population pbv-128)
                   (aref (cdr pbv-pair-129) 100) (bool-vector-count-population pbv-129)
                   (category-table-p pbv-cat)
                   (bool-vector-p (aref pbv-cat ?a))
                   (length (aref pbv-cat ?a)))"
        ),
        "(t 5 t 4 t t 128)"
    );
}
