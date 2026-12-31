//! SQLite support matching GNU src/sqlite.c.
//!
//! Rust-backed Elisp implementations live in this subsystem root; the
//! feature-gated inline module keeps rusqlite out of disabled builds while
//! subrs.rs owns the Lisp declarations and startup registration.

#[cfg(feature = "sqlite")]
#[doc(hidden)]
pub mod enabled {
    //! Feature-enabled SQLite backend, matching GNU Emacs's sqlite.c.
    //!
    //! Provides the full sqlite Elisp API surface using rusqlite as the backend.
    //! Handle tracking uses a process-shared, World-tagged registry keyed by
    //! `(SqliteWorldId, SqliteHandleId)` so connections and `'set` prepared
    //! statements can be accessed across serial turns and reclaimed by the
    //! parallel keeper's deferred native-destroy drain without relying on
    //! thread-local storage.

    use neovm_value::error::LispCondition;
    use std::collections::HashMap;
    use std::ffi::{CStr, CString};
    use std::ptr;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::Duration;

    use neovm_value::{HookInstallError, HookInstallStatus};
    use rusqlite::{Connection, OpenFlags, ffi};
    use strum::{EnumString, IntoStaticStr};

    use neovm_edit::buffer::CharPos0;
    use neovm_value::error::{EvalResult, Flow, signal};
    use neovm_value::foreign_bytes::ForeignBytes;
    use neovm_value::heap_types::LispString;
    use neovm_value::value::ValueKind;
    use neovm_value::value::*;

    // ---------------------------------------------------------------------------
    // Process-shared, World-owned handle registry (B14b)
    // ---------------------------------------------------------------------------

    static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);

    /// Opaque World owner identity (process-unique `HeapIdentity` of the owning World).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    struct SqliteWorldId(neovm_value::tagged::gc::HeapIdentity);

    /// Opaque monotonic SQLite database or statement handle identity.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    struct SqliteHandleId(i64);

    /// Typed composite key tying every open connection or result set to its
    /// owning World so World teardown purges only that World's handles.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    struct SqliteHandleKey {
        world: SqliteWorldId,
        id: SqliteHandleId,
    }

    /// Registered open SQLite database connection plus its immutable print
    /// metadata (native `sqlite3 *` address and database name).
    #[derive(Clone)]
    struct DbEntry {
        connection: Arc<Mutex<Connection>>,
        db_ptr: usize,
        name: ForeignBytes,
    }

    /// Process-shared SQLite handle table.
    ///
    /// Lock discipline:
    /// - Never hold `SQLITE_REGISTRY` across any SQLite FFI call or across
    ///   dropping a `Connection` or `ResultSet` (`sqlite3_close` /
    ///   `sqlite3_finalize`), so a slow query or close in one World never
    ///   blocks other Worlds.
    /// - Lock ordering when both are needed: `Mutex<ResultSet>` ->
    ///   `Mutex<Connection>`. Neither is ever acquired while holding
    ///   `SQLITE_REGISTRY`.
    #[derive(Default)]
    struct SqliteRegistry {
        dbs: HashMap<SqliteHandleKey, DbEntry>,
        sets: HashMap<SqliteHandleKey, Arc<Mutex<ResultSet>>>,
        memory_db_counts: HashMap<SqliteWorldId, i64>,
    }

    static SQLITE_REGISTRY: LazyLock<Mutex<SqliteRegistry>> =
        LazyLock::new(|| Mutex::new(SqliteRegistry::default()));

    #[cfg(test)]
    static TEST_PANIC_ON_FINALIZE_DB_ID: AtomicI64 = AtomicI64::new(0);

    // The ownership fixtures belong to the implementation namespace so the
    // registry and native-resource types keep their production visibility.
    #[cfg(test)]
    mod shutdown_tests {
        include!("tests/shutdown.rs");
    }

    #[cfg(test)]
    mod finalizer_hook_tests {
        include!("tests/finalizer_hook.rs");
    }

    /// Zero-sized placeholder kept for the carried World-state table contract.
    /// SQLite handles now live in `SQLITE_REGISTRY` keyed by `(SqliteWorldId,
    /// SqliteHandleId)` rather than in thread-locals, so Green park/resume
    /// touches zero TLS and takes zero locks.
    struct SqliteCarriedSlot;

    #[cold]
    #[doc(hidden)]
    pub fn world_state_placeholder() -> Box<dyn std::any::Any> {
        Box::new(SqliteCarriedSlot)
    }

    #[cold]
    #[doc(hidden)]
    pub fn swap_world_state(slot: &mut dyn std::any::Any) {
        let _slot = slot
            .downcast_mut::<SqliteCarriedSlot>()
            .expect("carried World state");
    }

    /// A live SQLite result set for incremental iteration.
    struct ResultSet {
        connection: Arc<Mutex<Connection>>,
        stmt: *mut ffi::sqlite3_stmt,
        eof: bool,
    }

    // SAFETY: `stmt` is uniquely owned by this `ResultSet`, prepared on
    // `self.connection` (opened with `SQLITE_OPEN_FULLMUTEX`), accessed only
    // while holding both this `ResultSet`'s mutex and `self.connection`'s
    // mutex, and finalized in `Drop` before `self.connection` drops.
    unsafe impl Send for ResultSet {}

    impl Drop for ResultSet {
        fn drop(&mut self) {
            if !self.stmt.is_null() {
                let _conn = self
                    .connection
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                unsafe {
                    ffi::sqlite3_finalize(self.stmt);
                }
                self.stmt = ptr::null_mut();
            }
        }
    }

    fn lock_registry() -> std::sync::MutexGuard<'static, SqliteRegistry> {
        SQLITE_REGISTRY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn next_memory_db_name(world: SqliteWorldId) -> ForeignBytes {
        let mut reg = lock_registry();
        let count = reg.memory_db_counts.entry(world).or_insert(0);
        *count = count.saturating_add(1);
        format!(":memory:{count}").into()
    }

    fn insert_db(
        world: SqliteWorldId,
        id: SqliteHandleId,
        connection: Arc<Mutex<Connection>>,
        db_ptr: usize,
        name: ForeignBytes,
    ) {
        let mut reg = lock_registry();
        reg.dbs.insert(
            SqliteHandleKey { world, id },
            DbEntry {
                connection,
                db_ptr,
                name,
            },
        );
    }

    fn insert_set(world: SqliteWorldId, id: SqliteHandleId, result_set: Arc<Mutex<ResultSet>>) {
        let mut reg = lock_registry();
        reg.sets.insert(SqliteHandleKey { world, id }, result_set);
    }

    fn remove_db_in_world(world: SqliteWorldId, id: SqliteHandleId) -> Option<DbEntry> {
        let mut reg = lock_registry();
        reg.dbs.remove(&SqliteHandleKey { world, id })
    }

    fn remove_set_in_world(
        world: SqliteWorldId,
        id: SqliteHandleId,
    ) -> Option<Arc<Mutex<ResultSet>>> {
        let mut reg = lock_registry();
        reg.sets.remove(&SqliteHandleKey { world, id })
    }

    /// Reclaim a database handle during GC finalization (runs on keeper or
    /// serial sweep without a `Context` / heap TLS).
    fn remove_db_by_id(id: SqliteHandleId) -> Option<DbEntry> {
        let mut reg = lock_registry();
        let key = reg.dbs.keys().copied().find(|k| k.id == id)?;
        reg.dbs.remove(&key)
    }

    /// Reclaim a statement handle during GC finalization (runs on keeper or
    /// serial sweep without a `Context` / heap TLS).
    fn remove_set_by_id(id: SqliteHandleId) -> Option<Arc<Mutex<ResultSet>>> {
        let mut reg = lock_registry();
        let key = reg.sets.keys().copied().find(|k| k.id == id)?;
        reg.sets.remove(&key)
    }

    fn result_set_for_stmt(
        world: SqliteWorldId,
        id: SqliteHandleId,
    ) -> Result<Arc<Mutex<ResultSet>>, Flow> {
        let reg = lock_registry();
        reg.sets
            .get(&SqliteHandleKey { world, id })
            .cloned()
            .ok_or_else(|| {
                signal(
                    LispCondition::SqliteError,
                    vec![Value::string("Statement closed")],
                )
            })
    }

    /// Purge every open SQLite statement and database handle owned by
    /// `world_id`. Drops native SQLite handles outside `SQLITE_REGISTRY`.
    #[cold]
    #[doc(hidden)]
    pub fn retire_world(world_id: neovm_value::tagged::gc::HeapIdentity) {
        let world = SqliteWorldId(world_id);
        let (removed_sets, removed_dbs) = {
            let mut reg = lock_registry();
            let set_keys: Vec<SqliteHandleKey> = reg
                .sets
                .keys()
                .copied()
                .filter(|k| k.world == world)
                .collect();
            let mut sets = Vec::with_capacity(set_keys.len());
            for key in set_keys {
                if let Some(set) = reg.sets.remove(&key) {
                    sets.push(set);
                }
            }
            let db_keys: Vec<SqliteHandleKey> = reg
                .dbs
                .keys()
                .copied()
                .filter(|k| k.world == world)
                .collect();
            let mut dbs = Vec::with_capacity(db_keys.len());
            for key in db_keys {
                if let Some(db) = reg.dbs.remove(&key) {
                    dbs.push(db);
                }
            }
            reg.memory_db_counts.remove(&world);
            (sets, dbs)
        };
        // Finalize statements before dropping connections, outside the registry lock.
        drop(removed_sets);
        drop(removed_dbs);
    }

    /// Test-only inspection of live `(db_count, result_set_count)` owned by
    /// `world` in `SQLITE_REGISTRY`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn live_handle_counts_for_world(
        world_id: neovm_value::tagged::gc::HeapIdentity,
    ) -> (usize, usize) {
        let world = SqliteWorldId(world_id);
        let reg = lock_registry();
        let dbs = reg.dbs.keys().filter(|k| k.world == world).count();
        let sets = reg.sets.keys().filter(|k| k.world == world).count();
        (dbs, sets)
    }

    /// The sqlite object finalizer installed into the value layer's table.
    ///
    /// Invoked during serial GC sweep, explicit heap shutdown, or the parallel
    /// keeper's deferred `PendingNativeDestroys::Sqlite` drain after a stopped
    /// collection. Touches only `SQLITE_REGISTRY` (idempotent removal by handle
    /// id, dropping the native handle outside the registry lock) with zero TLS,
    /// heap, or evaluator reentry.
    ///
    /// GNU Emacs 31.1 divergence note: GNU's `make_sqlite` (`src/sqlite.c:229,255`)
    /// assigns `ptr->finalizer = sqlite_free`, but `cleanup_vector`
    /// (`src/alloc.c:3228`) has `case PVEC_SQLITE: break;` and never invokes it.
    /// Neomacs deliberately retains explicit sweep reclamation (matching
    /// `sqlite_free`'s intent and preventing FD/lock leaks).
    pub(crate) fn finalize_sqlite_obj(obj: &neovm_value::tagged::header::SqliteObj) {
        #[cfg(test)]
        if !obj.is_statement && TEST_PANIC_ON_FINALIZE_DB_ID.load(Ordering::Acquire) == obj.id {
            panic!(
                "injected sqlite finalizer unwind for test (db id {})",
                obj.id
            );
        }
        let id = SqliteHandleId(obj.id);
        if obj.is_statement {
            drop(remove_set_by_id(id));
        } else {
            drop(remove_db_by_id(id));
        }
    }

    /// The one canonical finalizer table (peer-ruled PC2 shape).
    static CANONICAL_SQLITE_FINALIZER: neovm_value::SqliteObjFinalizer =
        neovm_value::SqliteObjFinalizer {
            finalize: finalize_sqlite_obj,
        };

    /// Install the finalizer table beside the other one-time hooks. Idempotent:
    /// the core boot entry publishes it before any `Context` (and thus any
    /// SqliteObj) can exist.
    ///
    /// Returns the typed publication status instead of asserting, so the one
    /// boot entry propagates a conflicting table in release builds too (peer
    /// follow-up F1). The handle-construction path re-publishes this same
    /// canonical table, where a refusal is a violated process-wide invariant.
    #[doc(hidden)]
    pub fn install_sqlite_finalizer_hook() -> Result<HookInstallStatus, HookInstallError> {
        neovm_value::install_sqlite_obj_finalizer(&CANONICAL_SQLITE_FINALIZER)
    }

    /// Retained for the pdump-reconstruct reset hook. SQLite handles are owned
    /// per-World in `SQLITE_REGISTRY` (retired via `retire_world`) rather than
    /// in thread-locals, so this is a no-op that never clobbers other Worlds.
    #[doc(hidden)]
    pub fn reset_thread_locals() {}

    // ---------------------------------------------------------------------------
    // Handle helpers
    // ---------------------------------------------------------------------------

    /// Extract a DB handle ID from an opaque sqlite Elisp value.
    fn sqlite_db_handle_id(value: &Value) -> Option<SqliteHandleId> {
        let obj = value.as_sqlite()?;
        (!obj.is_statement).then_some(SqliteHandleId(obj.id))
    }

    /// Extract a statement handle ID from an opaque sqlite Elisp value.
    fn sqlite_stmt_handle_id(value: &Value) -> Option<SqliteHandleId> {
        let obj = value.as_sqlite()?;
        obj.is_statement.then_some(SqliteHandleId(obj.id))
    }

    /// Check if a DB handle ID refers to an open connection owned by `world`.
    fn is_open_db(world: SqliteWorldId, id: SqliteHandleId) -> bool {
        let reg = lock_registry();
        reg.dbs.contains_key(&SqliteHandleKey { world, id })
    }

    fn expect_db_object(value: &Value) -> Result<SqliteHandleId, Flow> {
        if sqlite_stmt_handle_id(value).is_some() {
            return Err(sqlite_err("Invalid database object"));
        }
        sqlite_db_handle_id(value).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("sqlitep"), *value],
            )
        })
    }

    /// Expect an open sqlite DB handle owned by `world`, returning the handle ID.
    fn expect_db(world: SqliteWorldId, value: &Value) -> Result<SqliteHandleId, Flow> {
        let id = expect_db_object(value)?;
        if !is_open_db(world, id) {
            return Err(sqlite_err("Database closed"));
        }
        Ok(id)
    }

    /// Expect a sqlite statement handle owned by `world`, returning the handle ID.
    fn expect_stmt(world: SqliteWorldId, value: &Value) -> Result<SqliteHandleId, Flow> {
        // GNU's sqlite-next etc. accept both DB and statement objects,
        // but reject DB objects with "Invalid set object".
        if sqlite_db_handle_id(value).is_some() {
            return Err(signal(
                LispCondition::SqliteError,
                vec![Value::string("Invalid set object")],
            ));
        }
        let id = sqlite_stmt_handle_id(value).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("sqlitep"), *value],
            )
        })?;
        let is_open = {
            let reg = lock_registry();
            reg.sets.contains_key(&SqliteHandleKey { world, id })
        };
        if !is_open {
            return Err(signal(
                LispCondition::SqliteError,
                vec![Value::string("Statement closed")],
            ));
        }
        Ok(id)
    }

    fn make_db_handle(id: SqliteHandleId, db_ptr: usize, name: ForeignBytes) -> Value {
        // The boot entry already published this exact table; nothing else can
        // occupy the slot, so a refusal here is a violated invariant. Both a
        // first publication and the expected idempotent re-publication are
        // success; the disposition is matched explicitly, never dropped.
        match install_sqlite_finalizer_hook() {
            Ok(HookInstallStatus::Installed | HookInstallStatus::AlreadyInstalled) => {}
            Err(error) => {
                panic!("the canonical sqlite finalizer table is process-unique: {error:?}")
            }
        }
        Value::make_sqlite(
            id.0,
            neovm_value::tagged::header::SqliteObjKind::Database { db_ptr, name },
        )
    }

    fn make_stmt_handle(
        id: SqliteHandleId,
        db_ptr: usize,
        stmt_ptr: usize,
        name: ForeignBytes,
    ) -> Value {
        match install_sqlite_finalizer_hook() {
            Ok(HookInstallStatus::Installed | HookInstallStatus::AlreadyInstalled) => {}
            Err(error) => {
                panic!("the canonical sqlite finalizer table is process-unique: {error:?}")
            }
        }
        Value::make_sqlite(
            id.0,
            neovm_value::tagged::header::SqliteObjKind::Statement {
                db_ptr,
                stmt_ptr,
                name,
            },
        )
    }

    fn alloc_handle_id() -> SqliteHandleId {
        SqliteHandleId(NEXT_HANDLE.fetch_add(1, Ordering::SeqCst))
    }

    fn world_id_for_context(eval: &neovm_eval::emacs_core::eval::Context) -> SqliteWorldId {
        SqliteWorldId(eval.tagged_heap().heap_identity())
    }

    fn current_world_id() -> Option<SqliteWorldId> {
        neovm_value::tagged::gc::current_tagged_heap_identity()
            .and_then(neovm_value::tagged::gc::HeapIdentity::from_legacy_word)
            .map(SqliteWorldId)
    }

    fn current_db_world_id() -> Result<SqliteWorldId, Flow> {
        current_world_id().ok_or_else(|| sqlite_err("Database closed"))
    }

    fn current_stmt_world_id() -> Result<SqliteWorldId, Flow> {
        current_world_id().ok_or_else(|| {
            signal(
                LispCondition::SqliteError,
                vec![Value::string("Statement closed")],
            )
        })
    }

    // ---------------------------------------------------------------------------
    // Argument helpers
    // ---------------------------------------------------------------------------

    fn expect_strict_lisp_string(v: &Value) -> Result<&LispString, Flow> {
        v.as_lisp_string().ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), *v],
            )
        })
    }

    fn sqlite_text_bytes(v: &Value) -> Result<Vec<u8>, Flow> {
        let string = expect_strict_lisp_string(v)?;
        Ok(if string.is_multibyte() {
            neovm_text::encoding::encode_lisp_string(
                string,
                "utf-8",
                neovm_text::emacs_core::coding::EolConversion::Inhibited,
            )
        } else {
            string.as_bytes().to_vec()
        })
    }

    /// SQL as SQLite reads it from C: up to the first NUL.
    ///
    /// The last byte is always a NUL.
    struct SqlText(Vec<u8>);

    impl SqlText {
        fn new(sql: impl Into<Vec<u8>>) -> Self {
            let mut bytes = sql.into();
            bytes.push(0);
            Self(bytes)
        }

        /// GNU's `SSDATA (encode_string (string))`.
        fn encoded(string: &Value) -> Result<Self, Flow> {
            sqlite_text_bytes(string).map(Self::new)
        }

        fn as_ptr(&self) -> *const std::ffi::c_char {
            self.0.as_ptr().cast()
        }
    }

    /// GNU's `build_string` of a string that SQLite owns: multibyte when the
    /// bytes are text beyond ASCII, and the bytes themselves otherwise.
    ///
    /// # Safety
    /// `string` must be null or point to a C string that lives through the
    /// call.
    unsafe fn lisp_from_c_string(string: *const std::ffi::c_char) -> Option<Value> {
        if string.is_null() {
            return None;
        }
        let bytes = unsafe { CStr::from_ptr(string) }.to_bytes().to_vec();
        Some(Value::heap_string(LispString::from_auto_emacs_bytes(bytes)))
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
    #[strum(serialize_all = "kebab-case")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) enum SqliteReturnType {
        Set,
        Full,
    }

    impl SqliteReturnType {
        #[cfg_attr(feature = "test-support", visibility::make(pub))]
        pub(super) fn from_value(value: &Value) -> Option<Self> {
            value.as_bare_symbol_name()?.parse().ok()
        }

        #[cfg(any(test, feature = "test-support"))]
        #[cfg_attr(feature = "test-support", visibility::make(pub))]
        pub(super) fn symbol_name(self) -> &'static str {
            self.into()
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
    #[strum(serialize_all = "kebab-case")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) enum SqliteBindSymbol {
        False,
    }

    impl SqliteBindSymbol {
        #[cfg_attr(feature = "test-support", visibility::make(pub))]
        pub(super) fn from_value(value: &Value) -> Option<Self> {
            value.as_bare_symbol_name()?.parse().ok()
        }

        #[cfg(any(test, feature = "test-support"))]
        #[cfg_attr(feature = "test-support", visibility::make(pub))]
        pub(super) fn symbol_name(self) -> &'static str {
            self.into()
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn value_is_false_symbol(v: &Value) -> bool {
        SqliteBindSymbol::from_value(v) == Some(SqliteBindSymbol::False)
    }

    enum BindValue {
        Null,
        Integer(i64),
        Real(f64),
        Text(Vec<u8>),
        Blob(Vec<u8>),
    }

    fn collect_bind_values(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        values: &Value,
    ) -> Result<Vec<BindValue>, Flow> {
        let symbol_mode = eval.symbol_mode();
        if values.is_nil() {
            return Ok(Vec::new());
        }
        let items = match values.kind() {
            ValueKind::Cons => neovm_value::value::list_to_vec(values).ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("listp"), *values],
                )
            })?,
            ValueKind::Veclike(neovm_value::tagged::header::VecLikeType::Vector) => {
                values.as_vector_data().unwrap().to_vec()
            }
            _ => return Err(sqlite_err("VALUES must be a list or a vector")),
        };

        items
            .into_iter()
            .map(|value| match value.kind() {
                ValueKind::Nil => Ok(BindValue::Null),
                ValueKind::T => Ok(BindValue::Integer(1)),
                ValueKind::Symbol(_) if value_is_false_symbol(&value) => Ok(BindValue::Integer(0)),
                ValueKind::Fixnum(n) => Ok(BindValue::Integer(n)),
                ValueKind::Veclike(neovm_value::tagged::header::VecLikeType::Bignum) => value
                    .as_bignum()
                    .and_then(|n| i64::try_from(n).ok())
                    .map(BindValue::Integer)
                    .ok_or_else(|| sqlite_err("bignum value out of range")),
                ValueKind::Float => Ok(BindValue::Real(value.xfloat())),
                ValueKind::String => {
                    let string = value.as_lisp_string().unwrap();
                    if string.sbytes() == 0 {
                        return Ok(BindValue::Text(Vec::new()));
                    }
                    let coding_system =
                        get_string_text_properties_table_for_value(value).and_then(|table| {
                            table.get_property_at_char_pos(
                                CharPos0::ZERO,
                                Value::symbol("coding-system"),
                            )
                        });
                    if coding_system
                        .is_some_and(|coding| coding.is_symbol_named("binary", symbol_mode))
                    {
                        if string.is_multibyte() {
                            return Err(sqlite_err("BLOB values must be unibyte"));
                        }
                        return Ok(BindValue::Blob(string.as_bytes().to_vec()));
                    }
                    if let Some(coding) = coding_system {
                        let encoded =
                            neovm_text::encoding::builtin_encode_coding_string_in_context(
                                eval,
                                &[value, coding, Value::NIL, Value::NIL],
                            )?;
                        let encoded = eval.lisp_string(encoded).ok_or_else(|| {
                            signal(
                                LispCondition::WrongTypeArgument,
                                vec![Value::symbol("stringp"), encoded],
                            )
                        })?;
                        return Ok(BindValue::Text(encoded.as_bytes().to_vec()));
                    }
                    Ok(BindValue::Text(sqlite_text_bytes(&value)?))
                }
                _ => Err(sqlite_err("invalid argument")),
            })
            .collect()
    }

    unsafe fn sqlite_errmsg_for_db(db: *mut ffi::sqlite3) -> Value {
        let message = if db.is_null() {
            None
        } else {
            unsafe { lisp_from_c_string(ffi::sqlite3_errmsg(db)) }
        };
        message.unwrap_or_else(|| Value::string("sqlite error"))
    }

    /// The GNU API deliberately assigns different Lisp conditions to the same
    /// SQLite status depending on which operation observed it.  Keep that policy
    /// typed and exhaustive so a shared helper cannot silently broaden the
    /// `sqlite-locked-error` contract again.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) enum SqliteOperation {
        Execute,
        Select,
        Next,
    }

    impl SqliteOperation {
        #[cfg_attr(feature = "test-support", visibility::make(pub))]
        pub(super) fn condition_for_code(self, code: i32) -> LispCondition {
            match self {
                Self::Execute if code == ffi::SQLITE_LOCKED || code == ffi::SQLITE_BUSY => {
                    LispCondition::SqliteLockedError
                }
                Self::Execute | Self::Select | Self::Next => LispCondition::SqliteError,
            }
        }
    }

    unsafe fn sqlite_prepare_error(
        operation: SqliteOperation,
        db: *mut ffi::sqlite3,
        code: i32,
    ) -> Flow {
        let errstr = unsafe { lisp_from_c_string(ffi::sqlite3_errstr(code)) }
            .unwrap_or_else(|| Value::string("sqlite error"));
        let errmsg = unsafe { sqlite_errmsg_for_db(db) };
        let extended = if db.is_null() {
            0
        } else {
            unsafe { ffi::sqlite3_extended_errcode(db) }
        };
        signal(
            operation.condition_for_code(code),
            vec![Value::list(vec![
                errstr,
                errmsg,
                Value::make_int(code.into()),
                Value::make_int(extended.into()),
            ])],
        )
    }

    unsafe fn sqlite_step_error(
        operation: SqliteOperation,
        db: *mut ffi::sqlite3,
        code: i32,
    ) -> Flow {
        let message = unsafe { sqlite_errmsg_for_db(db) };
        signal(operation.condition_for_code(code), vec![message])
    }

    struct PreparedStatement {
        stmt: *mut ffi::sqlite3_stmt,
    }

    impl PreparedStatement {
        fn into_raw(mut self) -> *mut ffi::sqlite3_stmt {
            let stmt = self.stmt;
            self.stmt = ptr::null_mut();
            stmt
        }
    }

    impl Drop for PreparedStatement {
        fn drop(&mut self) {
            if !self.stmt.is_null() {
                unsafe {
                    ffi::sqlite3_finalize(self.stmt);
                }
                self.stmt = ptr::null_mut();
            }
        }
    }

    fn prepare_statement(
        operation: SqliteOperation,
        connection: &Connection,
        sql: &SqlText,
    ) -> Result<PreparedStatement, Flow> {
        let db = unsafe { connection.handle() };
        let mut stmt = ptr::null_mut();
        let ret =
            unsafe { ffi::sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut stmt, ptr::null_mut()) };
        if ret == ffi::SQLITE_OK {
            Ok(PreparedStatement { stmt })
        } else {
            if !stmt.is_null() {
                unsafe {
                    ffi::sqlite3_finalize(stmt);
                }
            }
            Err(unsafe { sqlite_prepare_error(operation, db, ret) })
        }
    }

    fn sqlite_bind_nbytes(len: usize) -> Result<i32, Flow> {
        i32::try_from(len).map_err(|_| sqlite_err("SQLite bind length exceeds INT_MAX"))
    }

    fn bind_values(
        connection: &Connection,
        statement: &PreparedStatement,
        values: &[BindValue],
    ) -> Result<(), Flow> {
        let stmt = statement.stmt;
        let db = unsafe { connection.handle() };
        unsafe {
            ffi::sqlite3_reset(stmt);
        }
        for (index, value) in values.iter().enumerate() {
            let index = index as i32 + 1;
            let ret = match value {
                BindValue::Null => unsafe { ffi::sqlite3_bind_null(stmt, index) },
                BindValue::Integer(value) => unsafe {
                    ffi::sqlite3_bind_int64(stmt, index, *value)
                },
                BindValue::Real(value) => unsafe { ffi::sqlite3_bind_double(stmt, index, *value) },
                BindValue::Text(bytes) => unsafe {
                    ffi::sqlite3_bind_text(
                        stmt,
                        index,
                        bytes.as_ptr().cast(),
                        sqlite_bind_nbytes(bytes.len())?,
                        ffi::SQLITE_TRANSIENT(),
                    )
                },
                BindValue::Blob(bytes) => unsafe {
                    ffi::sqlite3_bind_blob(
                        stmt,
                        index,
                        bytes.as_ptr().cast(),
                        sqlite_bind_nbytes(bytes.len())?,
                        ffi::SQLITE_TRANSIENT(),
                    )
                },
            };
            if ret != ffi::SQLITE_OK {
                return Err(signal(
                    LispCondition::SqliteError,
                    vec![unsafe { sqlite_errmsg_for_db(db) }],
                ));
            }
        }
        Ok(())
    }

    /// One value of a result row, copied out of SQLite.
    ///
    /// Rows are copied while the connection is locked, and become Lisp objects
    /// after it is released: decoding text can run Lisp, which may use the
    /// same database.
    #[derive(Debug, PartialEq)]
    enum ColumnValue {
        Null,
        Integer(i64),
        Real(f64),
        Blob(Vec<u8>),
        Text(Vec<u8>),
    }

    impl ColumnValue {
        /// # Safety
        /// `stmt` must be a live statement whose last step returned a row, and
        /// `column` one of its columns.
        unsafe fn read(stmt: *mut ffi::sqlite3_stmt, column: i32) -> Self {
            // The pointer has to be taken before the length: taking it can
            // convert the value.
            let copy = |data: *const u8| {
                let len = unsafe { ffi::sqlite3_column_bytes(stmt, column) };
                match usize::try_from(len) {
                    Ok(len) if len > 0 && !data.is_null() => {
                        unsafe { std::slice::from_raw_parts(data, len) }.to_vec()
                    }
                    _ => Vec::new(),
                }
            };
            match unsafe { ffi::sqlite3_column_type(stmt, column) } {
                ffi::SQLITE_INTEGER => {
                    Self::Integer(unsafe { ffi::sqlite3_column_int64(stmt, column) })
                }
                ffi::SQLITE_FLOAT => {
                    Self::Real(unsafe { ffi::sqlite3_column_double(stmt, column) })
                }
                ffi::SQLITE_BLOB => Self::Blob(copy(
                    unsafe { ffi::sqlite3_column_blob(stmt, column) }.cast(),
                )),
                ffi::SQLITE_TEXT => Self::Text(copy(
                    unsafe { ffi::sqlite3_column_text(stmt, column) }.cast(),
                )),
                _ => Self::Null,
            }
        }

        fn into_lisp(self, eval: &mut neovm_eval::emacs_core::eval::Context) -> EvalResult {
            Ok(match self {
                Self::Null => Value::NIL,
                Self::Integer(value) => Value::make_int(value),
                Self::Real(value) => Value::make_float(value),
                Self::Blob(bytes) => Value::heap_string(LispString::from_unibyte(bytes)),
                Self::Text(bytes) => {
                    neovm_text::encoding::decode_utf8_text_in_context(eval, &bytes)?
                }
            })
        }
    }

    struct ResultRow(Vec<ColumnValue>);

    impl ResultRow {
        /// # Safety
        /// `stmt` must be a live statement whose last step returned a row.
        unsafe fn read(stmt: *mut ffi::sqlite3_stmt) -> Self {
            let count = unsafe { ffi::sqlite3_column_count(stmt) };
            Self(
                (0..count)
                    .map(|column| unsafe { ColumnValue::read(stmt, column) })
                    .collect(),
            )
        }
    }

    /// The Lisp list of the values of `row`.
    fn row_to_lisp(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        ResultRow(columns): ResultRow,
    ) -> EvalResult {
        list_from_last(eval, columns, |eval, column| column.into_lisp(eval))
    }

    /// The Lisp list of the lists of `rows`.
    fn rows_to_lisp(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        rows: Vec<ResultRow>,
    ) -> EvalResult {
        list_from_last(eval, rows, row_to_lisp)
    }

    /// The list of what `convert` makes of `items`.  The list stays reachable
    /// while `convert` runs, which can run Lisp.
    fn list_from_last<T>(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        items: Vec<T>,
        convert: impl Fn(&mut neovm_eval::emacs_core::eval::Context, T) -> EvalResult,
    ) -> EvalResult {
        let roots = eval.save_specpdl_roots();
        let list = eval.push_specpdl_root_slot(Value::NIL);
        let converted = items.into_iter().rev().try_for_each(|item| {
            let value = convert(eval, item)?;
            let longer = Value::cons(value, eval.specpdl_root_value(&list));
            eval.set_specpdl_root_slot(&list, longer);
            Ok(())
        });
        let list = eval.specpdl_root_value(&list);
        eval.restore_specpdl_roots(roots);
        converted.map(|()| list)
    }

    unsafe fn column_names(stmt: *mut ffi::sqlite3_stmt) -> Value {
        let count = unsafe { ffi::sqlite3_column_count(stmt) };
        let mut columns = Vec::with_capacity(count as usize);
        for index in 0..count {
            let name = unsafe { lisp_from_c_string(ffi::sqlite3_column_name(stmt, index)) };
            columns.push(name.unwrap_or_else(|| Value::string("?")));
        }
        Value::list(columns)
    }

    fn db_entry_for_db(world: SqliteWorldId, id: SqliteHandleId) -> Result<DbEntry, Flow> {
        let reg = lock_registry();
        reg.dbs
            .get(&SqliteHandleKey { world, id })
            .cloned()
            .ok_or_else(|| sqlite_err("Database closed"))
    }

    fn connection_for_db(
        world: SqliteWorldId,
        id: SqliteHandleId,
    ) -> Result<Arc<Mutex<Connection>>, Flow> {
        db_entry_for_db(world, id).map(|entry| entry.connection)
    }

    fn sqlite_err(msg: &str) -> Flow {
        signal(LispCondition::SqliteError, vec![Value::string(msg)])
    }

    fn sqlite_exec(connection: &Connection, sql: &SqlText) -> bool {
        unsafe {
            ffi::sqlite3_exec(
                connection.handle(),
                sql.as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null_mut(),
            ) == ffi::SQLITE_OK
        }
    }

    struct ExtensionLoadingGuard {
        db: *mut ffi::sqlite3,
    }

    impl ExtensionLoadingGuard {
        fn enable(connection: &Connection) -> Option<Self> {
            let db = unsafe { connection.handle() };
            let result = unsafe {
                ffi::sqlite3_db_config(
                    db,
                    ffi::SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION,
                    1,
                    ptr::null_mut::<std::ffi::c_int>(),
                )
            };
            (result == ffi::SQLITE_OK).then_some(Self { db })
        }
    }

    impl Drop for ExtensionLoadingGuard {
        fn drop(&mut self) {
            unsafe {
                ffi::sqlite3_db_config(
                    self.db,
                    ffi::SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION,
                    0,
                    ptr::null_mut::<std::ffi::c_int>(),
                );
            }
        }
    }

    // ---------------------------------------------------------------------------
    // Builtin functions
    // ---------------------------------------------------------------------------

    /// Report the compiled-in SQLite backend.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[doc(hidden)]
    pub(crate) fn available_p(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-available-p", &args, 0)?;
        Ok(Value::T)
    }

    /// (sqlite-version) → version string
    #[doc(hidden)]
    pub fn version(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-version", &args, 0)?;
        Ok(Value::string(rusqlite::version()))
    }

    /// (sqlitep OBJECT) → t or nil
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[doc(hidden)]
    pub(crate) fn is_sqlite_object(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlitep", &args, 1)?;
        Ok(Value::bool_val(args[0].is_sqlite()))
    }

    /// (sqlite-open &optional FILE READONLY DISABLE-URI) → db-handle or nil
    #[doc(hidden)]
    pub fn open(eval: &mut neovm_eval::emacs_core::eval::Context, args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args_range("sqlite-open", &args, 0, 3)?;
        let file = args
            .first()
            .and_then(|value| (!value.is_nil()).then_some(*value));
        let readonly = args.get(1).is_some_and(|value| value.is_truthy());
        let disable_uri = args.get(2).is_some_and(|value| value.is_truthy());

        let mut flags = if readonly {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
        };
        flags |= OpenFlags::SQLITE_OPEN_FULL_MUTEX;
        if !disable_uri {
            flags |= OpenFlags::SQLITE_OPEN_URI;
        }

        let world = world_id_for_context(eval);
        let (name, connection) = match file {
            None => {
                let name = next_memory_db_name(world);
                (
                    name,
                    Connection::open_in_memory_with_flags(flags | OpenFlags::SQLITE_OPEN_MEMORY),
                )
            }
            Some(file) => {
                let expanded =
                    crate::emacs_core::fileio::builtin_expand_file_name(eval, &[file, Value::NIL])?;
                let expanded_string = eval.lisp_string(expanded).cloned().ok_or_else(|| {
                    signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("stringp"), expanded],
                    )
                })?;
                let path = crate::emacs_core::fileio::encode_file_path(eval, &expanded_string)?;
                let name = ForeignBytes::from_os_str(path.as_os_str());
                (name, Connection::open_with_flags(path, flags))
            }
        };
        let Ok(connection) = connection else {
            return Ok(Value::NIL);
        };
        // rusqlite installs a five-second busy timeout on every new connection.
        // GNU Emacs uses sqlite3_open_v2 directly, whose default busy handler
        // returns SQLITE_BUSY immediately.
        if connection.busy_timeout(Duration::ZERO).is_err() {
            return Ok(Value::NIL);
        }

        let db_ptr = unsafe { connection.handle() } as usize;
        let id = alloc_handle_id();
        insert_db(
            world,
            id,
            Arc::new(Mutex::new(connection)),
            db_ptr,
            name.clone(),
        );
        Ok(make_db_handle(id, db_ptr, name))
    }

    /// (sqlite-close DB) → t
    #[doc(hidden)]
    pub fn close(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-close", &args, 1)?;
        let id = expect_db_object(&args[0])?;
        // Drop the removed `DbEntry` outside `SQLITE_REGISTRY`, and clear the
        // object's printed `db` pointer only when this World actually owned
        // and removed the connection.
        if let Some(world) = current_world_id()
            && let Some(removed) = remove_db_in_world(world, id)
        {
            drop(removed);
            if let Some(obj) = args[0].as_sqlite() {
                obj.clear_db_ptr();
            }
        }
        Ok(Value::T)
    }

    /// (sqlite-execute DB QUERY &optional VALUES) → affected-rows or result rows
    #[doc(hidden)]
    pub fn execute(eval: &mut neovm_eval::emacs_core::eval::Context, args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args_range("sqlite-execute", &args, 2, 3)?;
        let world = world_id_for_context(eval);
        let id = expect_db(world, &args[0])?;
        let sql = SqlText::encoded(&args[1])?;
        let values = collect_bind_values(eval, &args.get(2).copied().unwrap_or(Value::NIL))?;
        let connection_arc = connection_for_db(world, id)?;
        let connection = connection_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let statement = prepare_statement(SqliteOperation::Execute, &connection, &sql)?;
        bind_values(&connection, &statement, &values)?;

        let db = unsafe { connection.handle() };
        let ret = unsafe { ffi::sqlite3_step(statement.stmt) };
        if ret == ffi::SQLITE_ROW {
            let mut rows = Vec::new();
            let mut current = ret;
            while current == ffi::SQLITE_ROW {
                rows.push(unsafe { ResultRow::read(statement.stmt) });
                current = unsafe { ffi::sqlite3_step(statement.stmt) };
            }
            drop(statement);
            drop(connection);
            rows_to_lisp(eval, rows)
        } else if ret == ffi::SQLITE_OK || ret == ffi::SQLITE_DONE {
            Ok(Value::make_int(connection.changes() as i64))
        } else {
            Err(unsafe { sqlite_step_error(SqliteOperation::Execute, db, ret) })
        }
    }

    /// (sqlite-select DB QUERY &optional VALUES RETURN-TYPE) → results
    #[doc(hidden)]
    pub fn select(eval: &mut neovm_eval::emacs_core::eval::Context, args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args_range("sqlite-select", &args, 2, 4)?;
        let world = world_id_for_context(eval);
        let id = expect_db(world, &args[0])?;
        let sql = SqlText::encoded(&args[1])?;
        let values = collect_bind_values(eval, &args.get(2).copied().unwrap_or(Value::NIL))?;
        let return_type = args.get(3).and_then(SqliteReturnType::from_value);
        let db_entry = db_entry_for_db(world, id)?;
        let connection_arc = db_entry.connection;
        let connection = connection_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let statement = prepare_statement(SqliteOperation::Select, &connection, &sql)?;
        bind_values(&connection, &statement, &values)?;

        if return_type == Some(SqliteReturnType::Set) {
            let stmt_id = alloc_handle_id();
            let stmt = statement.into_raw();
            let stmt_ptr = stmt as usize;
            drop(connection);
            insert_set(
                world,
                stmt_id,
                Arc::new(Mutex::new(ResultSet {
                    connection: connection_arc,
                    stmt,
                    eof: false,
                })),
            );
            return Ok(make_stmt_handle(
                stmt_id,
                db_entry.db_ptr,
                stmt_ptr,
                db_entry.name.clone(),
            ));
        }

        let columns = (return_type == Some(SqliteReturnType::Full))
            .then(|| unsafe { column_names(statement.stmt) });
        let mut rows = Vec::new();
        let mut status = unsafe { ffi::sqlite3_step(statement.stmt) };
        while status == ffi::SQLITE_ROW {
            rows.push(unsafe { ResultRow::read(statement.stmt) });
            status = unsafe { ffi::sqlite3_step(statement.stmt) };
        }
        drop(statement);
        drop(connection);
        let Some(columns) = columns else {
            return rows_to_lisp(eval, rows);
        };
        let roots = eval.save_specpdl_roots();
        eval.push_specpdl_root(columns);
        let rows = rows_to_lisp(eval, rows);
        eval.restore_specpdl_roots(roots);
        Ok(Value::cons(columns, rows?))
    }

    /// (sqlite-next SET) → row or nil
    #[doc(hidden)]
    pub fn next(eval: &mut neovm_eval::emacs_core::eval::Context, args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-next", &args, 1)?;
        let world = current_stmt_world_id()?;
        let id = expect_stmt(world, &args[0])?;
        let set_arc = result_set_for_stmt(world, id)?;
        let mut set = set_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if set.eof {
            return Ok(Value::NIL);
        }
        let connection = set
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ret = unsafe { ffi::sqlite3_step(set.stmt) };
        if ret == ffi::SQLITE_ROW {
            let row = unsafe { ResultRow::read(set.stmt) };
            drop(connection);
            drop(set);
            row_to_lisp(eval, row)
        } else if ret == ffi::SQLITE_OK || ret == ffi::SQLITE_DONE {
            drop(connection);
            set.eof = true;
            Ok(Value::NIL)
        } else {
            Err(unsafe { sqlite_step_error(SqliteOperation::Next, connection.handle(), ret) })
        }
    }

    /// (sqlite-more-p SET) → t or nil
    #[doc(hidden)]
    pub(crate) fn more_p(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-more-p", &args, 1)?;
        let world = current_stmt_world_id()?;
        let id = expect_stmt(world, &args[0])?;
        let set_arc = result_set_for_stmt(world, id)?;
        let has_more = !set_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .eof;
        Ok(Value::bool_val(has_more))
    }

    /// (sqlite-columns SET) → list of column name strings
    #[doc(hidden)]
    pub fn columns(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-columns", &args, 1)?;
        let world = current_stmt_world_id()?;
        let id = expect_stmt(world, &args[0])?;
        let set_arc = result_set_for_stmt(world, id)?;
        let set = set_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _connection = set
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(unsafe { column_names(set.stmt) })
    }

    /// (sqlite-finalize SET) → t
    #[doc(hidden)]
    pub fn finalize(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-finalize", &args, 1)?;
        let world = current_stmt_world_id()?;
        let id = expect_stmt(world, &args[0])?;
        // Drop the removed `Arc<Mutex<ResultSet>>` outside `SQLITE_REGISTRY`.
        if let Some(removed) = remove_set_in_world(world, id) {
            drop(removed);
            if let Some(obj) = args[0].as_sqlite() {
                obj.clear_db_ptr();
            }
        }
        Ok(Value::T)
    }

    /// (sqlite-execute-batch DB STATEMENTS) → t or nil
    #[doc(hidden)]
    pub(crate) fn execute_batch(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        args: &[Value],
    ) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-execute-batch", &args, 2)?;
        let world = world_id_for_context(eval);
        let id = expect_db(world, &args[0])?;
        let statements = SqlText::encoded(&args[1])?;
        let connection_arc = connection_for_db(world, id)?;
        let connection = connection_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Value::bool_val(sqlite_exec(&connection, &statements)))
    }

    /// (sqlite-transaction DB) → t or nil
    #[doc(hidden)]
    pub(crate) fn transaction(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-transaction", &args, 1)?;
        let world = current_db_world_id()?;
        let connection_arc = connection_for_db(world, expect_db(world, &args[0])?)?;
        let connection = connection_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Value::bool_val(sqlite_exec(
            &connection,
            &SqlText::new(b"begin"),
        )))
    }

    /// (sqlite-commit DB) → t or nil
    #[doc(hidden)]
    pub fn commit(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-commit", &args, 1)?;
        let world = current_db_world_id()?;
        let connection_arc = connection_for_db(world, expect_db(world, &args[0])?)?;
        let connection = connection_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Value::bool_val(sqlite_exec(
            &connection,
            &SqlText::new(b"commit"),
        )))
    }

    /// (sqlite-rollback DB) → t or nil
    #[doc(hidden)]
    pub fn rollback(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-rollback", &args, 1)?;
        let world = current_db_world_id()?;
        let connection_arc = connection_for_db(world, expect_db(world, &args[0])?)?;
        let connection = connection_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Value::bool_val(sqlite_exec(
            &connection,
            &SqlText::new(b"rollback"),
        )))
    }

    /// (sqlite-pragma DB PRAGMA) → t or nil
    #[doc(hidden)]
    pub(crate) fn pragma(args: &[Value]) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-pragma", &args, 2)?;
        let world = current_db_world_id()?;
        let connection_arc = connection_for_db(world, expect_db(world, &args[0])?)?;
        // GNU does not encode a pragma (`Fsqlite_pragma`, src/sqlite.c).
        let pragma = expect_strict_lisp_string(&args[1])?.as_bytes();
        let mut statement = Vec::with_capacity(b"PRAGMA ".len() + pragma.len());
        statement.extend_from_slice(b"PRAGMA ");
        statement.extend_from_slice(pragma);
        let connection = connection_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Value::bool_val(sqlite_exec(
            &connection,
            &SqlText::new(statement),
        )))
    }

    /// (sqlite-load-extension DB MODULE) → t
    ///
    /// GNU semantics: load a SQLite extension, restricted to an allowlist.
    #[doc(hidden)]
    pub(crate) fn load_extension(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        args: &[Value],
    ) -> EvalResult {
        neovm_eval::emacs_core::builtins::expect_args("sqlite-load-extension", &args, 2)?;
        let world = world_id_for_context(eval);
        let id = expect_db(world, &args[0])?;
        let module =
            neovm_value::emacs_char::to_utf8_lossy(expect_strict_lisp_string(&args[1])?.as_bytes());

        // GNU's allowlist of allowed extension names.
        const ALLOWED_EXTENSIONS: &[&str] = &[
            "base64",
            "cksumvfs",
            "compress",
            "csv",
            "csvtable",
            "fts3",
            "icu",
            "pcre",
            "percentile",
            "regexp",
            "rot13",
            "rtree",
            "sha1",
            "uuid",
            "vec0",
            "vector0",
            "vfslog",
            "vss0",
            "zipfile",
        ];

        let file_name = std::path::Path::new(&module)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(module.as_str());
        let module_name = file_name
            .strip_prefix("libsqlite3_mod_")
            .unwrap_or(file_name);
        let allowed = ALLOWED_EXTENSIONS.iter().any(|allow| {
            let Some(suffix) = module_name.strip_prefix(allow) else {
                return false;
            };
            !suffix.is_empty()
                && (suffix == ".so" || suffix == ".dylib" || suffix.eq_ignore_ascii_case(".dll"))
        });
        if !allowed {
            return Err(signal(
                LispCondition::SqliteError,
                vec![Value::string("Module name not on allowlist")],
            ));
        }

        let expanded =
            crate::emacs_core::fileio::builtin_expand_file_name(eval, &[args[1], Value::NIL])?;
        let Some(expanded_ls) = eval.lisp_string(expanded) else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), expanded],
            ));
        };
        // Issue #131: build the extension path CString from the real Emacs/OS bytes
        // (on Unix this is the file-name byte sequence), not the PUA-sentinel storage
        // string, so a non-UTF-8 path is preserved.
        let Ok(ext_fn) = CString::new(expanded_ls.as_bytes()) else {
            return Ok(Value::NIL);
        };

        let connection_arc = connection_for_db(world, id)?;
        let connection = connection_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let loaded = if let Some(_guard) = ExtensionLoadingGuard::enable(&connection) {
            let mut err_msg: *mut std::os::raw::c_char = ptr::null_mut();
            let result = unsafe {
                ffi::sqlite3_load_extension(
                    connection.handle(),
                    ext_fn.as_ptr(),
                    ptr::null(),
                    &mut err_msg,
                )
            };
            if !err_msg.is_null() {
                unsafe {
                    ffi::sqlite3_free(err_msg.cast());
                }
            }
            result == ffi::SQLITE_OK
        } else {
            false
        };

        Ok(Value::bool_val(loaded))
    }

    #[cfg(test)]
    mod bind_length_tests {
        use super::sqlite_bind_nbytes;

        #[test]
        fn sqlite_bind_nbytes_rejects_lengths_that_do_not_fit_in_i32() {
            // `sqlite_err` builds a Lisp string, which needs the test heap.
            crate::test_utils::init_test_tracing();
            let too_big = (i32::MAX as usize).saturating_add(1);
            sqlite_bind_nbytes(too_big).expect_err("a bind length above i32::MAX must signal");
        }

        #[test]
        fn sqlite_bind_nbytes_accepts_lengths_that_fit_in_i32() {
            assert_eq!(sqlite_bind_nbytes(0).expect("empty"), 0);
            assert_eq!(
                sqlite_bind_nbytes(i32::MAX as usize).expect("max"),
                i32::MAX
            );
        }

        #[test]
        fn bind_values_binds_and_rebinds_all_variants_through_prepared_statement() {
            crate::test_utils::init_test_tracing();
            let connection = super::Connection::open_in_memory().expect("in-memory sqlite");
            let statement = super::prepare_statement(
                super::SqliteOperation::Select,
                &connection,
                &super::SqlText::new(b"SELECT ?1, ?2, ?3, ?4, ?5"),
            )
            .expect("prepare statement");

            let first = [
                super::BindValue::Null,
                super::BindValue::Integer(42),
                super::BindValue::Real(3.5),
                super::BindValue::Text(b"hello".to_vec()),
                super::BindValue::Blob(vec![0x00, 0xFF, 0x10]),
            ];
            super::bind_values(&connection, &statement, &first).expect("bind first pass");
            // SAFETY: `statement` owns a live prepared `sqlite3_stmt` on live `connection`.
            assert_eq!(
                unsafe { super::ffi::sqlite3_step(statement.stmt) },
                super::ffi::SQLITE_ROW
            );
            // SAFETY: `sqlite3_step` returned `SQLITE_ROW` on this live statement.
            let super::ResultRow(columns) = unsafe { super::ResultRow::read(statement.stmt) };
            assert_eq!(
                columns,
                [
                    super::ColumnValue::Null,
                    super::ColumnValue::Integer(42),
                    super::ColumnValue::Real(3.5),
                    super::ColumnValue::Text(b"hello".to_vec()),
                    super::ColumnValue::Blob(vec![0x00, 0xFF, 0x10]),
                ]
            );

            // Re-binding through the same typed owner resets and binds new values.
            let second = [
                super::BindValue::Integer(-7),
                super::BindValue::Null,
                super::BindValue::Real(-1.25),
                super::BindValue::Text(b"again".to_vec()),
                super::BindValue::Blob(vec![0xAB, 0xCD]),
            ];
            super::bind_values(&connection, &statement, &second).expect("re-bind pass");
            // SAFETY: `statement` owns a live prepared `sqlite3_stmt` on live `connection`.
            assert_eq!(
                unsafe { super::ffi::sqlite3_step(statement.stmt) },
                super::ffi::SQLITE_ROW
            );
            // SAFETY: `sqlite3_step` returned `SQLITE_ROW` on this live statement.
            let super::ResultRow(columns) = unsafe { super::ResultRow::read(statement.stmt) };
            assert_eq!(
                columns,
                [
                    super::ColumnValue::Integer(-7),
                    super::ColumnValue::Null,
                    super::ColumnValue::Real(-1.25),
                    super::ColumnValue::Text(b"again".to_vec()),
                    super::ColumnValue::Blob(vec![0xAB, 0xCD]),
                ]
            );
        }
    }
}

#[cfg(all(feature = "sqlite", any(test, feature = "test-support")))]
pub use enabled::live_handle_counts_for_world;
#[cfg(feature = "sqlite")]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) use enabled::{available_p, is_sqlite_object};
#[cfg(feature = "sqlite")]
pub use enabled::{
    close, columns, commit, execute, finalize, install_sqlite_finalizer_hook, next, open, rollback,
    select, version,
};
#[cfg(feature = "sqlite")]
pub(crate) use enabled::{execute_batch, load_extension, more_p, pragma, transaction};
#[cfg(feature = "sqlite")]
pub use enabled::{swap_world_state, world_state_placeholder};

#[cfg(not(feature = "sqlite"))]
#[cold]
#[doc(hidden)]
pub fn world_state_placeholder() -> Box<dyn std::any::Any> {
    Box::new(())
}

#[cfg(not(feature = "sqlite"))]
#[cold]
#[doc(hidden)]
pub fn swap_world_state(_slot: &mut dyn std::any::Any) {}

#[cfg(not(feature = "sqlite"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn is_sqlite_object(
    args: &[neovm_value::value::Value],
) -> neovm_value::error::EvalResult {
    neovm_eval::emacs_core::builtins::expect_args("sqlitep", args, 1)?;
    Ok(neovm_value::value::Value::NIL)
}

#[cfg(not(feature = "sqlite"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn available_p(args: &[neovm_value::value::Value]) -> neovm_value::error::EvalResult {
    neovm_eval::emacs_core::builtins::expect_args("sqlite-available-p", args, 0)?;
    Ok(neovm_value::value::Value::NIL)
}

#[cfg(all(test, not(feature = "sqlite")))]
mod disabled_tests {
    use super::{available_p, is_sqlite_object};
    use neovm_value::value::Value;

    #[test]
    fn disabled_sqlite_probes_accept_slice_args_and_return_nil() {
        assert_eq!(available_p(&[]).unwrap(), Value::NIL);
        assert!(available_p(&[Value::NIL]).is_err());
        assert_eq!(is_sqlite_object(&[Value::NIL]).unwrap(), Value::NIL);
        assert!(is_sqlite_object(&[]).is_err());
    }
}

#[doc(hidden)]
pub mod subrs;
#[cfg(feature = "test-support")]
pub use subrs::SUBRS;
pub use subrs::register_subrs;

#[doc(hidden)]
pub fn reset_sqlite_thread_locals() {
    #[cfg(feature = "sqlite")]
    enabled::reset_thread_locals();
}

/// Purge all SQLite connections and prepared statements owned by `world_id`.
#[doc(hidden)]
pub fn retire_sqlite_world(world_id: neovm_value::tagged::gc::HeapIdentity) {
    #[cfg(feature = "sqlite")]
    enabled::retire_world(world_id);
    #[cfg(not(feature = "sqlite"))]
    let _ = world_id;
}
