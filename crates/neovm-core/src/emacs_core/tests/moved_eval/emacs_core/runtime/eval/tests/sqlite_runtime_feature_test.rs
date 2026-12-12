//! SQLite-feature runtime tests re-homed from eval's VM and Green harnesses.
//!
//! Positive SQL semantics are UNATTESTED: the pinned GNU oracle available
//! for this work was built without sqlite3. These existing success assertions
//! are preserved as Neomacs regression coverage; moving them does not supply
//! an attested GNU comparison. They require the `sqlite` Cargo feature.
//!
//! Core's bare and Green constructors install the canonical runtime hooks.

#![cfg(feature = "sqlite")]

use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::error::EvalError;
use neovm_value::value::Value;

fn with_vm_eval_in_context<R>(
    mut eval: Context,
    src: &str,
    lexical: bool,
    f: impl FnOnce(Result<Value, EvalError>, &Context) -> R,
) -> R {
    eval.set_lexical_binding(lexical);
    let result = eval.eval_str(src);
    f(result, &eval)
}

fn with_vm_eval<R>(src: &str, lexical: bool, f: impl FnOnce(Result<Value, EvalError>) -> R) -> R {
    with_vm_eval_state(src, lexical, |result, _| f(result))
}

fn with_vm_eval_state<R>(
    src: &str,
    lexical: bool,
    f: impl FnOnce(Result<Value, EvalError>, &Context) -> R,
) -> R {
    with_vm_eval_in_context(crate::test_utils::new_context(), src, lexical, f)
}

fn vm_eval_str(src: &str) -> String {
    with_vm_eval(src, false, |result| {
        crate::emacs_core::format_eval_result(&result)
    })
}

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(neovm_value::error::EvalError::Signal { symbol, data, .. }) => format!(
            "ERR {} {}",
            neovm_value::intern::resolve_sym(symbol),
            print_value(&Value::list(data)).into_lisp_text()
        ),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn green() -> Context {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::force_jit_off_for_test(true);
    crate::test_utils::new_green_context()
}

#[test]
fn vm_sqlite_runtime_uses_direct_dispatch() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r##"(let ((db (sqlite-open)))
                  (list
                   (sqlite-available-p)
                   (fboundp 'sqlitep)
                   (fboundp 'sqlite-open)
                   (sqlitep db)
                   (equal (sqlite-select db "pragma busy_timeout") '((0)))
                   (sqlite-close db)))"##
        ),
        r#"OK (t t t t t t)"#
    );
}

#[test]
fn vm_sqlite_preserves_i64_errors_and_result_set_lifetime() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r##"(let* ((db (sqlite-open))
                       (set (sqlite-select
                             db
                             "select 9223372036854775807 union all select 2"
                             nil
                             'set))
                       (prepare-error
                        (condition-case error-data
                            (sqlite-execute db "select * from sqlite_missing")
                          (sqlite-error error-data))))
                  (sqlite-close db)
                  (list
                   (sqlite-next set)
                   (sqlite-next set)
                   (sqlite-next set)
                   prepare-error
                   (sqlite-close db)))"##
        ),
        r#"OK ((9223372036854775807) (2) nil (sqlite-error ("SQL logic error" "no such table: sqlite_missing" 1 1)) t)"#
    );
}

#[test]
fn d1_a_thread_uses_a_sqlite_handle_opened_by_another() {
    let mut ev = green();
    // GNU 31.1 here was built without sqlite; any GNU with sqlite answers
    // the row the other thread inserted.
    assert_eq!(
        eval(
            &mut ev,
            "(progn
               (setq tgd1-db (sqlite-open))
               (sqlite-execute tgd1-db \"create table t (x)\")
               (sqlite-execute tgd1-db \"insert into t values (42)\")
               (thread-join (make-thread
                             (lambda () (sqlite-select tgd1-db \"select x from t\")))))"
        ),
        "((42))"
    );
}

#[test]
fn b14b_live_parallel_era_admits_sqlite_handles_and_reclaims_dead_ones_on_stopped_gc() {
    let mut ev = green();
    let world_id = ev.tagged_heap().heap_identity();
    let tmp_dir = tempfile::tempdir().expect("tempdir for b14b sqlite db");
    let tmp = tmp_dir.path().join("b14b-era.db");
    let tmp_str = tmp
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let setup_form = format!(
        r#"(progn
             (setq b14b-mem-db (sqlite-open))
             (setq b14b-file-db (sqlite-open "{tmp_str}"))
             (sqlite-execute b14b-mem-db "create table m (v integer)")
             (sqlite-execute b14b-file-db "create table f (v integer)")
             (sqlite-execute b14b-mem-db "insert into m values (10)")
             (sqlite-execute b14b-file-db "insert into f values (100)")
             (setq b14b-set (sqlite-select b14b-mem-db "select v from m union all select 20 order by 1" nil 'set))
             (let* ((th (neomacs-make-parallel-thread
                          (lambda ()
                            (sqlite-transaction b14b-mem-db)
                            (sqlite-execute b14b-mem-db "insert into m values (30)")
                            (sqlite-commit b14b-mem-db)
                            (sqlite-execute b14b-file-db "insert into f values (200)")
                            (let* ((tmp-db (sqlite-open))
                                   (tmp-set (sqlite-select tmp-db "select 7" nil 'set))
                                   (owner-row (sqlite-next tmp-set)))
                              (sqlite-execute tmp-db "create table dead (k)")
                              (sqlite-select tmp-db "select 1" nil 'set)
                              (list 'owner-ok owner-row)))
                          "b14b-owner"))
                    (par (neomacs-thread-parallel-p th))
                    (joined (thread-join th)))
               (list par joined)))"#
    );
    assert_eq!(eval(&mut ev, &setup_form), "(t (owner-ok (7)))");

    // Prove the live parallel era is open and capture the keeper's stop count
    // BEFORE running `(garbage-collect)` so we verify stopped keeper GC (not
    // serial GC) performs the deferred SQLite native-destroy drain.
    let stops_before_gc1 = ev
        .parallel_era_stops_taken_for_test()
        .expect("B14b: live parallel era must remain open after parallel owner admission");
    let out = eval(
        &mut ev,
        r#"(progn
             (garbage-collect)
             (let ((r1 (sqlite-next b14b-set))
                   (r2 (sqlite-next b14b-set))
                   (r3 (sqlite-next b14b-set))
                   (r4 (sqlite-next b14b-set))
                   (mem-rows (sqlite-select b14b-mem-db "select v from m order by v"))
                   (file-rows (sqlite-select b14b-file-db "select v from f order by v")))
               (list r1 r2 r3 r4 mem-rows file-rows)))"#,
    );
    assert_eq!(out, "((10) (20) (30) nil ((10) (30)) ((100) (200)))");
    let stops_after_gc1 = ev
        .parallel_era_stops_taken_for_test()
        .expect("B14b: parallel era must remain open across first stopped GC");
    assert!(
        stops_after_gc1 > stops_before_gc1,
        "B14b: first (garbage-collect) must run keeper stopped collection (stops {stops_before_gc1} -> {stops_after_gc1})"
    );
    // Dead tmp-db and its dead 'set from the parallel owner were reclaimed by
    // stopped GC; only the 2 rooted DBs and 1 rooted 'set remain live.
    assert_eq!(
        neovm_system::emacs_core::sqlite::live_handle_counts_for_world(world_id),
        (2, 1),
        "B14b: keeper deferred drain must reclaim dead SQLite DB and 'set handles"
    );
    // Drop references to all handles, run another stopped GC in the open era,
    // and verify every handle is reclaimed.
    assert_eq!(
        eval(
            &mut ev,
            "(progn (setq b14b-mem-db nil b14b-file-db nil b14b-set nil) (garbage-collect) 'ok)"
        ),
        "ok"
    );
    let stops_after_gc2 = ev
        .parallel_era_stops_taken_for_test()
        .expect("B14b: parallel era must remain open across second stopped GC");
    assert!(
        stops_after_gc2 > stops_after_gc1,
        "B14b: second (garbage-collect) must run keeper stopped collection (stops {stops_after_gc1} -> {stops_after_gc2})"
    );
    assert_eq!(
        neovm_system::emacs_core::sqlite::live_handle_counts_for_world(world_id),
        (0, 0),
        "B14b: stopped GC must reclaim all unreachable SQLite handles"
    );
    drop(ev);
    drop(tmp_dir);
}

#[test]
fn b14b_multi_world_drop_isolates_sqlite_handles() {
    let mut world_a = crate::test_utils::new_context();
    let id_a = world_a.tagged_heap().heap_identity();
    assert_eq!(
        eval(
            &mut world_a,
            "(progn (setq db-a (sqlite-open)) (sqlite-execute db-a \"create table t (x)\") (sqlite-execute db-a \"insert into t values (1)\") 'ok)"
        ),
        "ok"
    );
    assert_eq!(
        neovm_system::emacs_core::sqlite::live_handle_counts_for_world(id_a),
        (1, 0)
    );

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    let handle_b = std::thread::spawn(move || {
        let mut world_b = crate::test_utils::new_context();
        let id_b = world_b.tagged_heap().heap_identity();
        assert_eq!(
            eval(
                &mut world_b,
                "(progn (setq db-b (sqlite-open)) (sqlite-execute db-b \"create table t (x)\") (sqlite-execute db-b \"insert into t values (99)\") 'ok)"
            ),
            "ok"
        );
        assert_eq!(
            neovm_system::emacs_core::sqlite::live_handle_counts_for_world(id_b),
            (1, 0)
        );
        ready_tx.send(id_b).unwrap();
        dropped_rx.recv().unwrap();
        // World A is already dropped; World B's connection must remain healthy.
        assert_eq!(
            neovm_system::emacs_core::sqlite::live_handle_counts_for_world(id_b),
            (1, 0)
        );
        assert_eq!(
            eval(&mut world_b, "(sqlite-select db-b \"select x from t\")"),
            "((99))"
        );
        drop(world_b);
        assert_eq!(
            neovm_system::emacs_core::sqlite::live_handle_counts_for_world(id_b),
            (0, 0)
        );
    });

    let id_b = ready_rx.recv().unwrap();
    drop(world_a);
    assert_eq!(
        neovm_system::emacs_core::sqlite::live_handle_counts_for_world(id_a),
        (0, 0),
        "dropping World A must purge all of World A's SQLite handles"
    );
    assert_eq!(
        neovm_system::emacs_core::sqlite::live_handle_counts_for_world(id_b),
        (1, 0),
        "dropping World A must leave World B's SQLite handles untouched"
    );
    dropped_tx.send(()).unwrap();
    handle_b.join().unwrap();
}
