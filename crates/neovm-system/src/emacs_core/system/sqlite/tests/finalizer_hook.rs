use super::*;

fn standalone_sqlite_obj(
    is_statement: bool,
    id: i64,
) -> Box<neovm_value::tagged::header::SqliteObj> {
    Box::new(neovm_value::tagged::header::SqliteObj {
        header: neovm_value::tagged::header::VecLikeHeader::new(
            neovm_value::tagged::header::VecLikeType::Sqlite,
        ),
        is_statement,
        id,
    })
}

#[test]
fn installed_finalizer_removes_both_registry_kinds() {
    let _ = install_sqlite_finalizer_hook()
        .expect("the canonical sqlite finalizer table is process-unique");
    let world = SqliteWorldId(
        neovm_value::tagged::gc::HeapIdentity::from_legacy_word(0xF1EA_0001).unwrap(),
    );
    let database_id = alloc_handle_id();
    let statement_id = alloc_handle_id();
    let connection = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    insert_db(world, database_id, Arc::clone(&connection));
    insert_set(
        world,
        statement_id,
        Arc::new(Mutex::new(ResultSet {
            connection,
            stmt: ptr::null_mut(),
            eof: true,
        })),
    );

    drop(standalone_sqlite_obj(false, database_id.0));
    drop(standalone_sqlite_obj(true, statement_id.0));

    let reg = lock_registry();
    assert!(!reg.dbs.contains_key(&SqliteHandleKey {
        world,
        id: database_id
    }));
    assert!(!reg.sets.contains_key(&SqliteHandleKey {
        world,
        id: statement_id
    }));
    assert!(!reg.db_owners.contains_key(&database_id));
    assert!(!reg.set_owners.contains_key(&statement_id));
}
