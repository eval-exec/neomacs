use super::*;

fn register_heap_sqlite_pair() -> (
    neovm_value::tagged::gc::TaggedHeap,
    SqliteWorldId,
    SqliteHandleId,
    SqliteHandleId,
) {
    // This helper builds SqliteObjs directly (bypassing make_db_handle), so
    // it installs the same finalizer table the handle-construction path
    // installs; without it the signed uninstalled Drop is a typed no-op.
    let _ = install_sqlite_finalizer_hook()
        .expect("the canonical sqlite finalizer table is process-unique");
    let mut heap = neovm_value::tagged::gc::TaggedHeap::new();
    let world = SqliteWorldId(heap.heap_identity());
    let database_id = alloc_handle_id();
    let statement_id = alloc_handle_id();
    let connection = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let statement = {
        let guard = connection.lock().unwrap();
        prepare_statement(SqliteOperation::Select, &guard, &SqlText::new(b"SELECT 1"))
            .unwrap()
            .into_raw()
    };
    insert_db(
        world,
        database_id,
        Arc::clone(&connection),
        0,
        Arc::from(":memory:1"),
    );
    insert_set(
        world,
        statement_id,
        Arc::new(Mutex::new(ResultSet {
            connection,
            stmt: statement,
            eof: false,
        })),
    );
    heap.alloc_sqlite(false, database_id.0);
    heap.alloc_sqlite(true, statement_id.0);
    (heap, world, database_id, statement_id)
}

#[test]
fn heap_drop_retains_sqlite_resources_without_registry_borrow() {
    let (heap, world, database_id, statement_id) = register_heap_sqlite_pair();
    let db_key = SqliteHandleKey {
        world,
        id: database_id,
    };
    let stmt_key = SqliteHandleKey {
        world,
        id: statement_id,
    };
    {
        // Holding `SQLITE_REGISTRY` across `drop(heap)` proves automatic
        // DropFallback never touches the registry (would deadlock if it did).
        let reg = lock_registry();
        drop(heap);
        assert!(reg.dbs.contains_key(&db_key));
        assert!(reg.sets.contains_key(&stmt_key));
    }
    retire_world(world.0);
    let reg = lock_registry();
    assert!(!reg.dbs.contains_key(&db_key));
    assert!(!reg.sets.contains_key(&stmt_key));
}

#[test]
fn explicit_heap_shutdown_reclaims_sqlite_resources() {
    let (heap, world, database_id, statement_id) = register_heap_sqlite_pair();
    heap.shutdown().unwrap();
    let reg = lock_registry();
    assert!(!reg.dbs.contains_key(&SqliteHandleKey {
        world,
        id: database_id
    }));
    assert!(!reg.sets.contains_key(&SqliteHandleKey {
        world,
        id: statement_id
    }));
}

#[test]
fn ordinary_sweep_reclaims_sqlite_resources() {
    let (mut heap, world, database_id, statement_id) = register_heap_sqlite_pair();
    heap.collect_rooted(std::iter::empty());
    {
        let reg = lock_registry();
        assert!(!reg.dbs.contains_key(&SqliteHandleKey {
            world,
            id: database_id
        }));
        assert!(!reg.sets.contains_key(&SqliteHandleKey {
            world,
            id: statement_id
        }));
    }
    heap.shutdown().unwrap();
}

#[test]
fn explicit_shutdown_unwind_does_not_repeat_foreign_finalizers() {
    unsafe extern "C" fn count_finalizer(data: *mut std::ffi::c_void) {
        // SAFETY: this fixture's counter outlives the synchronous explicit
        // shutdown, including its caught unwind and automatic Drop fallback.
        unsafe { &*data.cast::<std::sync::atomic::AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
    }

    let (mut heap, world, database_id, statement_id) = register_heap_sqlite_pair();
    let count = std::sync::atomic::AtomicUsize::new(0);
    unsafe {
        heap.alloc_user_ptr(
            std::ptr::from_ref(&count).cast_mut().cast(),
            Some(count_finalizer),
        )
    };
    struct PanicGuard;
    impl Drop for PanicGuard {
        fn drop(&mut self) {
            TEST_PANIC_ON_FINALIZE_DB_ID.store(0, Ordering::Release);
        }
    }
    let _panic_guard = PanicGuard;
    TEST_PANIC_ON_FINALIZE_DB_ID.store(database_id.0, Ordering::Release);
    // The user pointer runs first, followed by statement cleanup, then
    // database cleanup encounters the injected finalizer unwind. The detached
    // owner lists keep the unwinding fallback from revisiting the callback or
    // either already-reclaimed identity allocation.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        heap.shutdown().unwrap();
    }));
    drop(_panic_guard);
    assert!(result.is_err());
    assert_eq!(count.load(Ordering::Relaxed), 1);
    {
        let reg = lock_registry();
        assert!(reg.dbs.contains_key(&SqliteHandleKey {
            world,
            id: database_id
        }));
        assert!(!reg.sets.contains_key(&SqliteHandleKey {
            world,
            id: statement_id
        }));
    }
    retire_world(world.0);
}

#[test]
fn retire_world_isolates_handles_per_world_and_drops_outside_registry_lock() {
    // `connection_for_db` builds a Lisp error string on rejection, which needs the test heap.
    crate::test_utils::init_test_tracing();
    let world_a = SqliteWorldId(
        neovm_value::tagged::gc::HeapIdentity::from_legacy_word(0xB14B_0001).unwrap(),
    );
    let world_b = SqliteWorldId(
        neovm_value::tagged::gc::HeapIdentity::from_legacy_word(0xB14B_0002).unwrap(),
    );
    let db_a = alloc_handle_id();
    let stmt_a = alloc_handle_id();
    let db_b = alloc_handle_id();
    let conn_a = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let conn_b = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let raw_stmt_a = {
        let guard = conn_a.lock().unwrap();
        prepare_statement(SqliteOperation::Select, &guard, &SqlText::new(b"SELECT 42"))
            .unwrap()
            .into_raw()
    };
    insert_db(
        world_a,
        db_a,
        Arc::clone(&conn_a),
        0,
        Arc::from(":memory:1"),
    );
    insert_set(
        world_a,
        stmt_a,
        Arc::new(Mutex::new(ResultSet {
            connection: conn_a,
            stmt: raw_stmt_a,
            eof: false,
        })),
    );
    insert_db(world_b, db_b, conn_b, 0, Arc::from(":memory:1"));

    // Cross-World lookup must reject foreign handles even while both Worlds are live.
    assert!(!is_open_db(world_a, db_b));
    assert!(!is_open_db(world_b, db_a));
    assert!(connection_for_db(world_a, db_b).is_err());

    // Retiring World A removes only World A's statements and connections.
    retire_world(world_a.0);
    assert!(!is_open_db(world_a, db_a));
    assert!(is_open_db(world_b, db_b));
    assert!(!lock_registry().sets.contains_key(&SqliteHandleKey {
        world: world_a,
        id: stmt_a
    }));

    // World B's connection remains usable even while cloned out of the lock.
    let conn_b_handle = connection_for_db(world_b, db_b).expect("World B DB remains live");
    {
        let _conn_guard = conn_b_handle.lock().unwrap();
        // Registry lock must be free while a connection mutex is held.
        assert!(SQLITE_REGISTRY.try_lock().is_ok());
    }
    retire_world(world_b.0);
    assert!(!is_open_db(world_b, db_b));
}
