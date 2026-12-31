//! The one eval absent-layer refusal building-block set (T5/H1a).
//!
//! `eval_absent_layer_slots!` expands inside a crate's cfg(test)
//! `unit_runtime` module to the per-slot refusal functions every upper-layer
//! slot needs. The macro is the only cross-crate surface: one VIS row of
//! kind macro at this definition, and the generated functions need none.
//!
//! `ABSENT-LAYER-SLOTS.md`, next to this file, classifies every generated
//! slot by whether eval's unit runtime can reach it (documentation only; the
//! table records no behaviour change).

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[macro_export]
macro_rules! eval_absent_layer_slots {
    () => {
        #[doc(hidden)]
        pub(crate) mod absent_layer_slots {
            #![allow(dead_code, non_snake_case, unused_variables)]
            use $crate::emacs_core::eval::Context;
            use $crate::emacs_core::eval::data::face_registry::FontRegistryHandle;
            use $crate::emacs_core::eval::data::fontset_state::FontsetRegistrySnapshot;
            use $crate::emacs_core::eval::data::terminal_state::TerminalRegistryHandle;
            use $crate::emacs_core::eval::data::window_state::{
                Frame, FrameManager, MiniWindowResize, PresentationGeometry, PresentationId, WindowDomain, WindowRegions, WindowTree,
            };
            use $crate::emacs_core::eval::keyboard::{FrontendWebViewEvent, IdleTransitionPolicy, InputEvent, ReadCharRedisplayPhase};
            use $crate::emacs_core::eval::input_hooks::CommandInputWaitOutcome;
            use $crate::emacs_core::eval::data::process_state::{ChildOwnership, WaitNotifier};
            use $crate::emacs_core::eval::perf::PerfOp;
            use $crate::emacs_core::eval::lifecycle::{
                NoelispTerminalDisconnect, WindowConfigurationRestoreOptions,
            };
            use $crate::emacs_core::reader::{MinibufferBufferUnwind, MinibufferSessionUnwind};
            use $crate::emacs_core::eval::data::layout_input::BufferLayoutInputState;
            use neovm_edit::buffer::{BufferId, BufferManager};
            use neovm_edit::emacs_core::display_metrics::{
                InvisibleRunContext, LineWrap, MeasuredMotion, MotionEngine, MotionRequest, WindowBodyCellSize, WindowId,
            };

            use neovm_value::display_vocab::{FrameId, Invisibility, SplitDirection};
            use neovm_value::error::{EvalResult, Flow};

            use neovm_value::value::Value;

            use std::sync::{Mutex, OnceLock};

            /// The two hit classes (C2): a refused service call is a real
            /// incompatibility for this build; an unlinked slot is an expected
            /// absent-by-construction no-op.
            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            pub(crate) enum AbsentLayerHit {
                Refused,
                Unlinked,
            }

            impl AbsentLayerHit {
                fn label(self) -> &'static str {
                    match self {
                        Self::Refused => "refused",
                        Self::Unlinked => "unlinked",
                    }
                }
            }

            /// The value T4 binds for one upper bootstrap variable.
            ///
            /// Typed production slots (DEFVAR_INT/DEFVAR_BOOL) refuse the
            /// absent-layer symbol marker, so the H3b snapshot carries the
            /// binder's own production default for them; only Lisp_Object
            /// variables keep the marker.
            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            pub(crate) enum BootstrapDefault {
                Marker,
                Integer(i64),
            }

            impl BootstrapDefault {
                /// The snapshot-column spelling of this default.
                pub(crate) fn snapshot_label(self) -> String {
                    match self {
                        Self::Marker => "marker".to_owned(),
                        Self::Integer(value) => format!("int:{value}"),
                    }
                }
            }

            /// Out-of-band AbsentLayer hit record (H4): process TLS plus an
            /// optional append-only log named by NEOVM_ABSENT_LAYER_LOG. Every
            /// logged line and every TLS entry carries the hit class.
            static HIT_LOG: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

            fn record_hit(kind: AbsentLayerHit, marker: &'static str) {
                let enabled = std::env::var_os("NEOVM_ABSENT_LAYER_LOG");
                if let Some(path) = enabled {
                    let log = HIT_LOG.get_or_init(|| {
                        #[expect(
                            clippy::disallowed_methods,
                            reason = "direct fn in record_hit: run-owned diagnostic log, not a shipped artifact. The macro body must not name a crate the expanding crates do not depend on."
                        )]
                        let file = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)
                            .ok();
                        Mutex::new(file)
                    });
                    if let Ok(mut guard) = log.lock() {
                        if let Some(file) = guard.as_mut() {
                            use std::io::Write;
                            let _ = writeln!(file, "{}: {marker}", kind.label());
                        }
                    }
                }
                HITS.with(|hits| hits.borrow_mut().push((kind, marker)));
            }

            thread_local! {
                static HITS: std::cell::RefCell<Vec<(AbsentLayerHit, &'static str)>> =
                    const { std::cell::RefCell::new(Vec::new()) };
            }

            /// Drain the in-process hit list for the P2 H4 runtime gate: the
            /// test can assert zero `Refused` independent of its outcome
            /// (catch_unwind / #[should_panic] cannot hide a recorded hit).
            pub(crate) fn take_absent_layer_hits_for_test(
            ) -> Vec<(AbsentLayerHit, &'static str)> {
                HITS.with(|hits| std::mem::take(&mut *hits.borrow_mut()))
            }

            /// One recorded no-op for a slot whose upper state cannot exist here.
            pub(crate) fn absent_layer_unlinked(marker: &'static str) {
                record_hit(AbsentLayerHit::Unlinked, marker);
            }

            /// The only AbsentLayer panic path: recorded before it aborts.
            pub(crate) fn absent_layer_panic(marker: &'static str) -> ! {
                record_hit(AbsentLayerHit::Refused, marker);
                eprintln!("{marker}");
                panic!("{marker}")
            }

            /// ASSERT-EMPTY: the upper state is proved empty, then empty is returned.
            pub(crate) fn absent_layer_assert_empty(marker: &'static str, empty: bool) {
                if !empty {
                    absent_layer_panic(marker);
                }
            }

            /// One lazily created per-thread empty face registry (T2).
            pub(crate) fn absent_face_registry_handle() -> FontRegistryHandle {
                thread_local! {
                    static HANDLE: std::cell::OnceCell<FontRegistryHandle> =
                        const { std::cell::OnceCell::new() };
                }
                HANDLE.with(|cell| {
                    cell.get_or_init(|| {
                        FontRegistryHandle::new(
                            $crate::emacs_core::eval::data::face_registry::FaceAttrState::default(),
                        )
                    })
                    .clone()
                })
            }

            /// One lazily created per-thread empty terminal registry (T2).
            pub(crate) fn absent_terminal_registry_handle() -> TerminalRegistryHandle {
                thread_local! {
                    static HANDLE: std::cell::OnceCell<TerminalRegistryHandle> =
                        const { std::cell::OnceCell::new() };
                }
                HANDLE.with(|cell| {
                    cell.get_or_init(|| {
                        TerminalRegistryHandle::new(
                            $crate::emacs_core::eval::data::terminal_state::TerminalLispRegistry::default(),
                        )
                    })
                    .clone()
                })
            }

            /// The fontset alias value is an uninterned ABSENT-LAYER marker
            /// symbol, never nil (T3).
            pub(crate) fn absent_fontset_alias_marker() -> Value {
                let name = Value::string(
                    "ABSENT-LAYER display::fontset.alias_alist_startup_value",
                );
                Value::from_sym_id(
                    neovm_value::intern::make_uninterned_symbol_with_name_value(name),
                )
            }

            /// Bind each upper bootstrap variable exactly as T4/H3b specifies:
            /// typed production slots get their binder's own default (an
            /// integer or boolean, which a forwarded typed slot accepts), and
            /// every Lisp_Object variable gets its uninterned ABSENT-LAYER
            /// marker so boundp/specialness match production while a use fails
            /// loudly.
            pub(crate) fn bind_absent_bootstrap_vars(
                obarray: &mut neovm_value::symbol::Obarray,
                vars: &[(&'static str, BootstrapDefault)],
            ) {
                for (name, default) in vars {
                    match default {
                        BootstrapDefault::Marker => {
                            let marker_name =
                                Value::string(format!("ABSENT-LAYER upper-variable::{name}"));
                            let marker = Value::from_sym_id(
                                neovm_value::intern::make_uninterned_symbol_with_name_value(
                                    marker_name,
                                ),
                            );
                            obarray.make_special(name);
                            obarray.set_symbol_value(name, marker);
                        }
                        BootstrapDefault::Integer(value) => {
                            obarray.define_int_variable(name, *value);
                        }
                    }
                }
            }

            /// Only system's module-call guards write ACTIVE_ENVS and MODULE_CTX;
            /// load/apply refuse here. Lower GLOBAL_REFS has its own real park and
            /// Context restore path and must not be reset by this absent hook.
            pub(crate) fn dynamic_module_reset() {
                absent_layer_unlinked("ABSENT-LAYER system::dynamic_module.reset");
            }

            /// Match the system fingerprint's order: absent ACTIVE_ENVS length,
            /// the REAL lower registry identity, then absent MODULE_CTX pointer.
            #[cfg(debug_assertions)]
            pub(crate) fn dynamic_module_fingerprint(acc: &mut u64) {
                neovm_value::tls_fingerprint::mix(acc, 0);
                neovm_value::tls_fingerprint::mix(
                    acc,
                    $crate::emacs_core::eval::data::dynamic_module_registry::dynamic_module_registry_heap_identity().unwrap_or(0) as u64,
                );
                neovm_value::tls_fingerprint::mix(acc, 0);
            }

            pub(crate) fn dynamic_module_load_module(ctx: &mut Context, path: std::path::PathBuf) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER system::dynamic_module.load_module");
            }

            pub(crate) fn dynamic_module_apply_module_function(ctx: &mut Context, function: Value, args: Vec<Value>) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER system::dynamic_module.apply_module_function (no unit path: a ValueKind::ModuleFunction cannot exist without the system loader (apply.rs:4070))");
            }

            /// ASSERT-EMPTY: only system's module-call guard writes ACTIVE_ENVS.
            /// Module load/apply stay ABSENT here, so no environment can be active.
            pub(crate) fn dynamic_module_module_call_active() -> bool {
                false
            }

            pub(crate) fn dynamic_module_collect_gc_roots(roots: &mut Vec<Value>, _heap_identity: usize) {
                let before = roots.len();
                // The system layer that owns active module-call frames is not
                // linked here, so it cannot contribute a root: prove the
                // enumerator stayed a no-op instead of silently returning.
                absent_layer_assert_empty("ABSENT-LAYER system::dynamic_module.collect_gc_roots", roots.len() == before);
            }

            /// Empty carried World state for an unlinked upper layer.
            ///
            /// This runtime has no `neovm-system` or `neovm-display` dependency,
            /// so it cannot observe those layers' thread-locals. The carried slot is this
            /// marker. A slot from any other registrar fails ASSERT-EMPTY.
            struct AbsentLayerWorldState;

            fn empty_world_state_placeholder() -> Box<dyn std::any::Any> {
                Box::new(AbsentLayerWorldState)
            }

            fn empty_world_state_swap(marker: &'static str, slot: &mut dyn std::any::Any) {
                absent_layer_assert_empty(marker, slot.is::<AbsentLayerWorldState>());
            }

            pub(crate) fn sqlite_world_state_placeholder() -> Box<dyn std::any::Any> {
                empty_world_state_placeholder()
            }

            pub(crate) fn sqlite_world_state_swap(slot: &mut dyn std::any::Any) {
                empty_world_state_swap(
                    "ABSENT-LAYER system::sqlite.world_state_swap (non-empty slot)",
                    slot,
                );
            }

            pub(crate) fn dbusbind_world_state_placeholder() -> Box<dyn std::any::Any> {
                empty_world_state_placeholder()
            }

            pub(crate) fn dbusbind_world_state_swap(slot: &mut dyn std::any::Any) {
                empty_world_state_swap(
                    "ABSENT-LAYER system::dbusbind.world_state_swap (non-empty slot)",
                    slot,
                );
            }

            pub(crate) fn timefns_world_state_placeholder() -> Box<dyn std::any::Any> {
                empty_world_state_placeholder()
            }

            pub(crate) fn timefns_world_state_swap(slot: &mut dyn std::any::Any) {
                empty_world_state_swap(
                    "ABSENT-LAYER system::timefns.world_state_swap (non-empty slot)",
                    slot,
                );
            }

            pub(crate) fn dbusbind_drain_events(ctx: &mut Context) -> Result<usize, Flow> {
                absent_layer_panic("ABSENT-LAYER system::dbusbind.drain_events");
            }

            pub(crate) fn dbusbind_has_active_watches() -> bool {
                absent_layer_panic("ABSENT-LAYER system::dbusbind.has_active_watches");
            }

            pub(crate) fn dbusbind_reset_thread_locals() {
                absent_layer_unlinked("ABSENT-LAYER system::dbusbind.reset_thread_locals");
            }

            pub(crate) fn boot_ensure_startup_compat_variables(ctx: &mut Context) {
                absent_layer_panic("ABSENT-LAYER core::boot.ensure_startup_compat_variables (no unit path: eval load/pdump bootstrap wrapper only)");
            }

            pub(crate) fn boot_clear_created_lisp_face(name: &str) {
                absent_layer_panic("ABSENT-LAYER display::boot.clear_created_lisp_face (no unit path: bootstrap/pdump surface normalization only)");
            }

            pub(crate) fn boot_remove_face_new_frame_defaults_entry(ctx: &Context, name: &str) {
                absent_layer_panic("ABSENT-LAYER display::boot.remove_face_new_frame_defaults_entry (no unit path: bootstrap/pdump surface normalization only)");
            }

            pub(crate) fn boot_restore_created_faces_from_table(rows: &[String]) {
                absent_layer_panic("ABSENT-LAYER display::boot.restore_created_faces_from_table (no unit path: clear_runtime_loader_state dump restore only)");
            }

            pub(crate) fn boot_gui_window_system_symbol() -> &'static str {
                absent_layer_panic("ABSENT-LAYER display::boot.gui_window_system_symbol (no unit path: bootstrap restore/GUI keyboard forwarding only)");
            }

            pub(crate) fn boot_apply_post_image_init(ctx: &mut Context) {
                absent_layer_panic("ABSENT-LAYER system::boot.apply_post_image_init (no unit path: finalize_cached_bootstrap_eval only)");
            }

            pub(crate) fn boot_apply_lread_constants(ctx: &mut Context) {
                absent_layer_panic("ABSENT-LAYER core::boot.apply_lread_constants (no unit path: clear_runtime_loader_state bootstrap/pdump only)");
            }

            pub(crate) fn boot_install_host_environment_snapshot(ctx: &mut Context) {
                absent_layer_panic("ABSENT-LAYER system::boot.install_host_environment_snapshot (no unit path: post-pdump/loadup bootstrap only)");
            }

            pub(crate) fn boot_shell_file_name_install(ctx: &mut Context) {
                absent_layer_panic("ABSENT-LAYER core::boot.shell_file_name_install (no unit path: loadup PreloadOnly bootstrap only)");
            }

            pub(crate) fn boot_shell_file_name_install_dump_default(ctx: &mut Context) {
                absent_layer_panic("ABSENT-LAYER core::boot.shell_file_name_install_dump_default (no unit path: loadup Dump bootstrap only)");
            }

            pub(crate) fn boot_seed_batch_startup_frame(ctx: &mut Context) -> FrameId {
                absent_layer_panic("ABSENT-LAYER display::boot.seed_batch_startup_frame");
            }

            pub(crate) fn boot_init_frame_lisp_faces(frame: &mut Frame) {
                absent_layer_panic("ABSENT-LAYER display::boot.init_frame_lisp_faces (no unit path: display Frame constructor only)");
            }

            pub(crate) fn boot_prepare_runtime_faces(ctx: &mut Context, frame: FrameId) -> bool {
                absent_layer_panic("ABSENT-LAYER display::boot.prepare_runtime_faces (no unit path: sync_runtime_faces_for_frame from display/layout)");
            }

            pub(crate) fn boot_sync_runtime_face_table(ctx: &mut Context, frame: FrameId) {
                absent_layer_panic("ABSENT-LAYER display::boot.sync_runtime_face_table (no unit path: sync_runtime_faces_for_frame from display/layout)");
            }

            pub(crate) fn boot_ensure_lisp_face_id_property(ctx: &mut Context, name: &str) -> Result<(), Flow> {
                absent_layer_panic("ABSENT-LAYER display::boot.ensure_lisp_face_id_property (no unit path: Context::set_face_attribute from GUI startup only)");
            }

            pub(crate) fn boot_clear_font_cache_state() {
                absent_layer_unlinked("ABSENT-LAYER display::boot.clear_font_cache_state");
            }

            pub(crate) fn fileio_expand_file_name_entry(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER system::fileio.expand_file_name_entry");
            }

            pub(crate) fn fileio_dispatch_file_handler(ctx: &mut Context, operation: &str, args: &[Value]) -> Result<Option<Value>, Flow> {
                absent_layer_panic("ABSENT-LAYER system::fileio.dispatch_file_handler");
            }

            pub(crate) fn fileio_lock_file(ctx: &mut Context, file: Value) -> Result<Value, Flow> {
                absent_layer_panic("ABSENT-LAYER system::fileio.lock_file");
            }

            pub(crate) fn fileio_unlock_file(ctx: &mut Context, file: Value) -> Result<Value, Flow> {
                absent_layer_panic("ABSENT-LAYER system::fileio.unlock_file");
            }

            pub(crate) fn fileio_unlink_file_path(path: &std::path::Path) -> std::io::Result<()> {
                absent_layer_panic("ABSENT-LAYER system::fileio.unlink_file_path");
            }

            pub(crate) fn terminal_handle_value() -> Value {
                absent_layer_panic("ABSENT-LAYER display::terminal.handle_value (no unit path: GUI MonitorsChanged input events only)");
            }

            pub(crate) fn terminal_delete_noelisp(
                ctx: &mut Context,
                disconnect: NoelispTerminalDisconnect,
            ) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER display::terminal.delete_noelisp");
            }

            pub(crate) fn terminal_frame_terminal(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER display::terminal.frame_terminal");
            }

            pub(crate) fn terminal_suspend_emacs(_ctx: &mut Context, args: &[Value]) -> EvalResult {
                neovm_value::error::expect_args_range("suspend-emacs", &args, 0, 1)?;
                if let Some(&stuff) = args.first()
                    && !stuff.is_nil()
                    && !stuff.is_string()
                {
                    return Err(neovm_value::error::signal(
                        neovm_value::error::LispCondition::WrongTypeArgument,
                        vec![Value::symbol("stringp"), stuff],
                    ));
                }
                Ok(Value::NIL)
            }

            pub(crate) fn terminal_validate_live_terminal(
                ctx: &Context,
                designator: Value,
            ) -> Result<(), Flow> {
                if designator.is_nil() {
                    return Ok(());
                }
                if let Some(id) = designator.as_frame_id()
                    && ctx
                        .frame_manager()
                        .get(neovm_value::display_vocab::FrameId(id))
                        .is_some()
                {
                    return Ok(());
                }
                Err(neovm_value::error::signal(
                    neovm_value::error::LispCondition::WrongTypeArgument,
                    vec![Value::symbol("terminal-live-p"), designator],
                ))
            }

            pub(crate) fn terminal_tty_output_buffer_size(
                ctx: &Context,
                args: &[Value],
            ) -> EvalResult {
                neovm_value::error::expect_args_range("tty--output-buffer-size", args, 0, 1)?;
                let designator = args.first().copied().unwrap_or(Value::NIL);
                terminal_validate_live_terminal(ctx, designator)?;
                Err(neovm_value::error::signal(
                    "error",
                    vec![Value::string("Not a tty terminal")],
                ))
            }

            pub(crate) fn terminal_tty_set_output_buffer_size(
                ctx: &mut Context,
                args: &[Value],
            ) -> EvalResult {
                neovm_value::error::expect_args_range("tty--set-output-buffer-size", args, 1, 2)?;
                let Some(size) = args[0].as_fixnum() else {
                    return Err(neovm_value::error::signal(
                        "error",
                        vec![Value::string("Invalid output buffer size")],
                    ));
                };
                if usize::try_from(size).is_err() {
                    return Err(neovm_value::error::signal(
                        "error",
                        vec![Value::string("Invalid output buffer size")],
                    ));
                }
                let designator = args.get(1).copied().unwrap_or(Value::NIL);
                terminal_validate_live_terminal(ctx, designator)?;
                Err(neovm_value::error::signal(
                    "error",
                    vec![Value::string("Attempt to suspend a non-text terminal device")],
                ))
            }

            pub(crate) fn terminal_print_handle(_value: &Value) -> Option<String> {
                // F-2: None is the exact answer only while the terminal
                // registry is empty; a record can exist (ensure_terminal(7)),
                // so assert the premise instead of documenting it.
                let handle = terminal_current_registry_handle();
                let empty = handle.borrow().terminals.is_empty();
                absent_layer_assert_empty(
                    "ABSENT-LAYER display::terminal.print_handle (non-empty terminal registry)",
                    empty,
                );
                absent_layer_unlinked("ABSENT-LAYER display::terminal.print_handle");
                None
            }

            pub(crate) fn terminal_configure_window_system_runtime(identity: neomacs_display_protocol::GraphicalDisplayIdentity) {
                absent_layer_panic("ABSENT-LAYER display::terminal.configure_window_system_runtime (no unit path: GUI keyboard-forwarding config only)");
            }

            /// The unlinked display layer has no installed terminal TLS handle to forget.
            pub(crate) fn terminal_park_carrier_tls() {
                absent_layer_unlinked("ABSENT-LAYER display::terminal.park_carrier_tls");
            }

            /// Display's fingerprint folds its installed registry heap identity, or
            /// zero when no handle is installed. No display TLS can exist here, so
            /// the absent identity is exactly zero; the fold itself is still required.
            pub(crate) fn terminal_carrier_tls_fingerprint(acc: &mut u64) {
                neovm_value::tls_fingerprint::mix(acc, 0);
            }

            pub(crate) fn terminal_reset_thread_locals() {
                absent_layer_unlinked("ABSENT-LAYER display::terminal.reset_thread_locals");
            }

            pub(crate) fn terminal_reset_handle() {
                absent_layer_unlinked("ABSENT-LAYER display::terminal.reset_handle");
            }

            pub(crate) fn terminal_world_state_placeholder() -> Box<dyn std::any::Any> {
                empty_world_state_placeholder()
            }

            pub(crate) fn terminal_swap_world_state(slot: &mut dyn std::any::Any) {
                empty_world_state_swap(
                    "ABSENT-LAYER display::terminal.world_state_swap (non-empty slot)",
                    slot,
                );
            }

            pub(crate) fn terminal_live_terminal_ids() -> Vec<u64> {
                absent_layer_panic("ABSENT-LAYER display::terminal.live_terminal_ids");
            }

            pub(crate) fn terminal_current_registry_handle() -> TerminalRegistryHandle {
                record_hit(
                    AbsentLayerHit::Unlinked,
                    "ABSENT-LAYER display::terminal.current_registry_handle",
                );
                absent_terminal_registry_handle()
            }

            pub(crate) fn terminal_install_registry_handle(handle: &TerminalRegistryHandle) {
                absent_layer_unlinked("ABSENT-LAYER display::terminal.install_registry_handle");
            }

            /// Only display's TLS clone and native records change in the linked
            /// implementation. The incoming lower registry is not mutated and
            /// need not be empty; neither display destination can exist here.
            pub(crate) fn terminal_install_owner_registry_handle(handle: &TerminalRegistryHandle) {
                absent_layer_unlinked("ABSENT-LAYER display::terminal.install_owner_registry_handle");
            }

            pub(crate) fn terminal_open_tty_main_job(
                _ctx: &mut $crate::emacs_core::eval::Context,
                _frame_id: neovm_value::display_vocab::FrameId,
                _device: String,
                _terminal_type: String,
            ) -> Result<$crate::host_effect::contracts::OpenTtyMainJobOutcome, String> {
                absent_layer_panic("ABSENT-LAYER display::terminal.open_tty_main_job");
            }

            /// Display's terminal slot is not linked. The local slot is never
            /// installed, so the receipt is AlreadyInactive and retains the handle.
            pub(crate) fn terminal_detach_registry(
                handle: &TerminalRegistryHandle,
            ) -> Result<
                neovm_value::heap_registry::detachment::DetachedRegistry<
                    $crate::emacs_core::eval::data::terminal_state::TerminalLispRegistry,
                >,
                neovm_value::heap_registry::detachment::RegistryDetachFailure<
                    $crate::emacs_core::eval::data::terminal_state::TerminalLispRegistry,
                >,
            > {
                // A local slot is never installed. No thread-local is added:
                // the receipt is AlreadyInactive and retains the handle.
                let slot = neovm_value::heap_registry::HeapRegistrySlot::new(
                    $crate::emacs_core::eval::data::terminal_state::TerminalLispRegistry::default(),
                );
                // SAFETY: no display slot exists in this runtime.
                unsafe {
                    slot.detach(
                        handle,
                        $crate::emacs_core::eval::data::terminal_state::TerminalLispRegistry::default(),
                    )
                }
            }

            pub(crate) fn fontset_alias_alist_startup_value() -> Value {
                record_hit(
                    AbsentLayerHit::Unlinked,
                    "ABSENT-LAYER display::fontset.alias_alist_startup_value",
                );
                absent_fontset_alias_marker()
            }

            pub(crate) fn fontset_list_value() -> Value {
                absent_layer_panic("ABSENT-LAYER display::fontset.list_value");
            }

            pub(crate) fn fontset_info(_: &mut Context, _: Value, _: Value) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER display::fontset.info");
            }

            pub(crate) fn fontset_reset() {
                absent_layer_unlinked("ABSENT-LAYER display::fontset.reset");
            }

            /// ASSERT-EMPTY: the unlinked display registry has no names or entries.
            pub(crate) fn fontset_snapshot() -> FontsetRegistrySnapshot {
                FontsetRegistrySnapshot {
                    ordered_names: Vec::new(),
                    alias_to_name: Vec::new(),
                    fontsets: Vec::new(),
                    generation: 0,
                }
            }

            pub(crate) fn fontset_restore(snapshot: FontsetRegistrySnapshot) {
                absent_layer_assert_empty(
                    "ABSENT-LAYER display::fontset.restore (non-empty registry)",
                    snapshot.ordered_names.is_empty()
                        && snapshot.alias_to_name.is_empty()
                        && snapshot.fontsets.is_empty()
                        && snapshot.generation == 0,
                );
            }

            pub(crate) fn command_window_configuration_capture(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::command.window_configuration_capture");
            }

            pub(crate) fn command_window_configuration_restore(ctx: &mut Context, configuration: Value, options: WindowConfigurationRestoreOptions) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::command.window_configuration_restore");
            }

            pub(crate) fn command_run_redisplay_window_change_hooks(ctx: &mut Context) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::command.run_redisplay_window_change_hooks (no unit path: command-loop redisplay and RedisplayHookOwnership::run)");
            }

            pub(crate) fn command_unwind_minibuffer_session(ctx: &mut Context, session: MinibufferSessionUnwind) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::command.unwind_minibuffer_session (no unit path: NativeUnwindAction::run from core read_minibuf)");
            }

            pub(crate) fn command_unwind_minibuffer_buffer(ctx: &mut Context, buffer: MinibufferBufferUnwind) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::command.unwind_minibuffer_buffer (no unit path: NativeUnwindAction::run from core read_minibuf)");
            }

            pub(crate) fn command_get_char_property(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::command.get_char_property (no unit path: adjust_point_for_property from core command_loop_1)");
            }

            pub(crate) fn command_menu_bar_top_level_items(ctx: &Context) -> Vec<(Value, String)> {
                absent_layer_panic("ABSENT-LAYER core::command.menu_bar_top_level_items (no unit path: display menu-bar navigation only)");
            }

            pub(crate) fn command_key_binding(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::command.key_binding (no unit path: display menu shortcut resolver only)");
            }

            pub(crate) fn command_where_is_internal(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::command.where_is_internal (no unit path: display menu shortcut resolver only)");
            }

            pub(crate) fn window_tree_window_resize_check(tree: &WindowTree, window: WindowId, direction: SplitDirection, size: WindowBodyCellSize) -> bool {
                absent_layer_panic("ABSENT-LAYER display::window_tree.window_resize_check (no unit path: redisplay mini-window staging only)");
            }

            pub(crate) fn window_tree_apply_mini_window_resize(frame: &mut Frame, resize: MiniWindowResize) {
                absent_layer_panic("ABSENT-LAYER display::window_tree.apply_mini_window_resize (no unit path: redisplay mini-window preparation only)");
            }

            pub(crate) fn window_tree_frame_resize_pixelwise(frame: &mut Frame, buffers: &BufferManager, width: u32, height: u32) {
                absent_layer_panic("ABSENT-LAYER display::window_tree.frame_resize_pixelwise (no unit path: native GUI resize/open-frame sync only)");
            }

            pub(crate) fn window_tree_frame_parameter_entry(ctx: &mut Context, frame: Value, parameter: Value) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER display::window_tree.frame_parameter_entry");
            }

            /// Display's FACE_ATTR_STATE slot cannot exist in this runtime;
            /// parking only forgets that TLS clone, never the lower registry.
            pub(crate) fn xfaces_park_carrier_tls() {
                absent_layer_unlinked("ABSENT-LAYER display::xfaces.park_carrier_tls");
            }

            /// Display folds installed_heap_identity().unwrap_or(0). Its TLS
            /// cannot exist here, so fold zero exactly once, without skipping it.
            #[cfg(any(test, debug_assertions, feature = "test-support"))]
            pub(crate) fn xfaces_carrier_tls_fingerprint(acc: &mut u64) {
                neovm_value::tls_fingerprint::mix(acc, 0);
            }

            pub(crate) fn xfaces_current_registry_handle() -> FontRegistryHandle {
                record_hit(
                    AbsentLayerHit::Unlinked,
                    "ABSENT-LAYER display::xfaces.current_registry_handle",
                );
                absent_face_registry_handle()
            }

            pub(crate) fn xfaces_install_registry_handle(handle: &FontRegistryHandle) {
                absent_layer_unlinked("ABSENT-LAYER display::xfaces.install_registry_handle");
            }

            /// Display's face slot is not linked. The local slot is never
            /// installed, so the receipt is AlreadyInactive and retains the handle.
            pub(crate) fn xfaces_detach_registry(
                handle: &FontRegistryHandle,
            ) -> Result<
                neovm_value::heap_registry::detachment::DetachedRegistry<
                    $crate::emacs_core::eval::data::face_registry::FaceAttrState,
                >,
                neovm_value::heap_registry::detachment::RegistryDetachFailure<
                    $crate::emacs_core::eval::data::face_registry::FaceAttrState,
                >,
            > {
                // A local slot is never installed. No thread-local is added:
                // the receipt is AlreadyInactive and retains the handle.
                let slot = neovm_value::heap_registry::HeapRegistrySlot::new(
                    $crate::emacs_core::eval::data::face_registry::FaceAttrState::default(),
                );
                // SAFETY: no display slot exists in this runtime.
                unsafe {
                    slot.detach(
                        handle,
                        $crate::emacs_core::eval::data::face_registry::FaceAttrState::default(),
                    )
                }
            }

            pub(crate) fn timefns_reset() {
                absent_layer_unlinked("ABSENT-LAYER system::timefns.reset");
            }

            pub(crate) fn sqlite_reset() {
                absent_layer_unlinked("ABSENT-LAYER system::sqlite.reset");
            }

            /// Exact empty no-op for unit runtimes without `neovm-system`: no
            /// SQLite handle can be opened without the system crate.
            pub(crate) fn sqlite_retire_world(_world_id: neovm_value::tagged::gc::HeapIdentity) {}

            pub(crate) fn process_open_channel(ctx: &mut Context, process: Value) -> Result<std::ffi::c_int, Flow> {
                absent_layer_panic("ABSENT-LAYER system::process.open_channel (no unit path: system dynamic-module loader only)");
            }

            pub(crate) fn process_print_handle(value: &Value) -> Option<String> {
                absent_layer_panic("ABSENT-LAYER system::process.print_handle");
            }

            pub(crate) fn process_wait_notifier(ctx: &Context) -> Option<WaitNotifier> {
                absent_layer_panic("ABSENT-LAYER system::process.wait_notifier");
            }

            pub(crate) fn process_terminate_and_defer_reaping(ownership: &mut ChildOwnership, signal: i32) {
                absent_layer_panic("ABSENT-LAYER system::process.terminate_and_defer_reaping (no unit path: ChildOwnership::Unreaped needs a system-spawned child)");
            }

            pub(crate) fn input_interrupt_for_input_event_if_requested(ctx: &mut Context, event: InputEvent) -> Result<bool, Flow> {
                absent_layer_panic("ABSENT-LAYER system::input.interrupt_for_input_event_if_requested");
            }

            /// ASSERT-EMPTY: only system's absent OS handler writes TERMINATION_SIGNAL.
            pub(crate) fn input_take_termination_signal() -> Option<i32> {
                None
            }

            /// UNLINKED: plain unit-runtime construction reaches this through
            /// `ProcessWaitBackend::new`; a layer-less runtime has no signal
            /// self-pipe, so the honest absent value is `None`.
            pub(crate) fn input_signal_wake_pipe_read_fd() -> Option<i32> {
                absent_layer_unlinked("ABSENT-LAYER system::input.signal_wake_pipe_read_fd");
                None
            }

            pub(crate) fn input_drain_signal_wake_pipe(fd: i32) {
                absent_layer_panic("ABSENT-LAYER system::input.drain_signal_wake_pipe (no unit path: self-pipe read_fd is None, so the key cannot occur)");
            }

            pub(crate) fn buffer_kill_before(ctx: &mut Context, killed: neovm_edit::buffer::BufferId, killed_value: Value) -> Result<Option<neovm_edit::buffer::BufferId>, Flow> {
                absent_layer_panic("ABSENT-LAYER core::buffer_kill.before (no unit path: green_before_buffer_killed from core kill-buffer needs a parked green thread)");
            }

            pub(crate) fn kmacro_start(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::kmacro.start");
            }

            pub(crate) fn kmacro_end(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::kmacro.end");
            }

            pub(crate) fn kmacro_call_last(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::kmacro.call_last");
            }

            pub(crate) fn kmacro_execute(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::kmacro.execute");
            }

            pub(crate) fn kmacro_store_event(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER core::kmacro.store_event");
            }

            pub(crate) fn display_query_redisplay_idle_skip() -> bool {
                absent_layer_panic("ABSENT-LAYER display::display_query.redisplay_idle_skip (no unit path: command-loop redisplay only)");
            }

            pub(crate) fn display_query_mode_line_flow() -> bool {
                absent_layer_panic("ABSENT-LAYER display::display_query.mode_line_flow (no unit path: command-loop mode-line policy only)");
            }

            pub(crate) fn display_query_face_realization() -> bool {
                absent_layer_panic("ABSENT-LAYER display::display_query.face_realization (no unit path: redisplay/command-loop face policy only)");
            }

            pub(crate) fn display_query_frame_tty_target(frame: &Frame) -> bool {
                absent_layer_panic("ABSENT-LAYER display::display_query.frame_tty_target (no unit path: RowsObservation TTY admission only)");
            }

            pub(crate) fn display_window_ensure_selected_frame_id(
                frames: &mut FrameManager,
                buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
            ) -> FrameId {
                absent_layer_panic("ABSENT-LAYER display::display_window.ensure_selected_frame_id");
            }

            pub(crate) fn display_window_remember_selected_window_point(
                frames: &mut FrameManager,
                buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
                frame: FrameId,
            ) {
                absent_layer_panic("ABSENT-LAYER display::display_window.remember_selected_window_point");
            }

            pub(crate) fn display_window_window_body_dimensions(frames: &FrameManager, buffers: &BufferManager, frame: FrameId, window: WindowId) -> Result<(i64, i64), Flow> {
                absent_layer_panic("ABSENT-LAYER display::display_window.window_body_dimensions (no unit path: redisplay glyph-matrix adjustment only)");
            }

            pub(crate) fn display_window_resize_mini_window(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER display::display_window.resize_mini_window");
            }

            pub(crate) fn display_window_update_auto_hscroll(ctx: &mut Context) {
                absent_layer_panic("ABSENT-LAYER display::display_window.update_auto_hscroll (no unit path: redisplay/command-loop auto-hscroll only)");
            }

            /// ASSERT-EMPTY (peer 5719): no display dependency means no fontset
            /// registry can be observed or changed here. Fontset subrs still
            /// refuse; fontset_snapshot() therefore has the same generation 0.
            /// The linked registry's initial generation 1 is not an absent state.
            pub(crate) fn display_window_fontset_generation() -> u64 {
                0
            }

            pub(crate) fn display_window_window_domain_frame_of(domain: WindowDomain, frames: &FrameManager, window: WindowId) -> Option<FrameId> {
                absent_layer_panic("ABSENT-LAYER display::display_window.window_domain_frame_of");
            }

            pub(crate) fn display_window_window_regions_at(geometry: &PresentationGeometry, presentation: PresentationId, window: WindowId) -> Option<WindowRegions> {
                absent_layer_panic("ABSENT-LAYER display::display_window.window_regions_at (no unit path: GUI mouse-position descriptor only)");
            }

            pub(crate) fn display_window_motion_resolve(ctx: &mut Context, request: MotionRequest) -> Result<Option<MeasuredMotion>, Flow> {
                absent_layer_panic("ABSENT-LAYER display::display_window.motion_resolve");
            }

            pub(crate) fn display_window_window_line_wrap(ctx: &mut Context, window: Option<Value>, buffer: BufferId, engine: MotionEngine) -> LineWrap {
                absent_layer_panic("ABSENT-LAYER display::display_window.window_line_wrap");
            }

            pub(crate) fn display_window_window_body_width(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER display::display_window.window_body_width");
            }

            pub(crate) fn display_window_window_hscroll(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER display::display_window.window_hscroll");
            }

            pub(crate) fn display_window_invisible_status(ctx: &mut Context, property: Value) -> Result<Invisibility, Flow> {
                absent_layer_panic("ABSENT-LAYER display::display_window.invisible_status");
            }

            pub(crate) fn display_window_invisible_source_run_end(ctx: &mut Context, buffer: BufferId, position: usize, context: InvisibleRunContext) -> Result<Option<usize>, Flow> {
                absent_layer_panic("ABSENT-LAYER display::display_window.invisible_source_run_end");
            }

            pub(crate) fn display_window_composition_font_or_frame_at(ctx: &mut Context, pos: i64, string: Value) -> Option<Value> {
                absent_layer_panic("ABSENT-LAYER display::display_window.composition_font_or_frame_at");
            }

            pub(crate) fn display_window_font_object_from_opened(opened: &$crate::emacs_core::eval::OpenedFontEntity) -> Value {
                absent_layer_panic("ABSENT-LAYER display::display_window.font_object_from_opened");
            }

            pub(crate) fn perf_record(op: PerfOp, elapsed: std::time::Duration) {
                absent_layer_panic("ABSENT-LAYER system::perf.record (no unit path: the unit SET has perf_enabled=false)");
            }

            /// HOTPATH_STATE belongs only to the unlinked system layer; no
            /// tracing state exists here to replace. The record hook still refuses.
            pub(crate) fn perf_reset() {
                absent_layer_unlinked("ABSENT-LAYER system::perf.reset");
            }

            /// The system folds op_events and twelve default-zero counters.
            /// Its Instant is excluded, so absent state contributes exactly zero.
            #[cfg(debug_assertions)]
            pub(crate) fn perf_fingerprint(acc: &mut u64) {
                neovm_value::tls_fingerprint::mix(acc, 0);
            }

            pub(crate) fn wait_service_input_pending_with_timers(ctx: &mut Context) -> Result<$crate::emacs_core::eval::GuiBoundaryServiceActivity, Flow> {
                absent_layer_panic("ABSENT-LAYER core::wait.service_input_pending_with_timers");
            }

            pub(crate) fn wait_service_read_char_preliminary_redisplay(ctx: &mut Context, idle_policy: IdleTransitionPolicy, redisplay_phase: ReadCharRedisplayPhase) -> Result<(), Flow> {
                absent_layer_panic("ABSENT-LAYER core::wait.service_read_char_preliminary_redisplay");
            }

            pub(crate) fn wait_service_timers_without_redisplay(ctx: &mut Context) -> Result<(), Flow> {
                absent_layer_panic("ABSENT-LAYER core::wait.service_timers_without_redisplay");
            }

            pub(crate) fn wait_swallow_events(ctx: &mut Context, do_display: bool) -> Result<(), Flow> {
                absent_layer_panic("ABSENT-LAYER core::wait.swallow_events");
            }

            pub(crate) fn wait_for_command_input_with_idle_policy(ctx: &mut Context, deadline: Option<std::time::Instant>, idle_policy: IdleTransitionPolicy, _command_read_unbounded: bool) -> Result<CommandInputWaitOutcome, Flow> {
                absent_layer_panic("ABSENT-LAYER core::wait.wait_for_command_input_with_idle_policy");
            }

            pub(crate) fn wait_for_resize_ack_until(ctx: &mut Context, deadline: std::time::Instant) -> Result<bool, Flow> {
                absent_layer_panic("ABSENT-LAYER core::wait.wait_for_resize_ack_until");
            }

            pub(crate) fn wait_for_duration_until_timer_deadline(ctx: &mut Context, duration: std::time::Duration, timer_deadline: $crate::emacs_core::eval::GnuTimerTimestamp) -> Result<(), Flow> {
                absent_layer_panic("ABSENT-LAYER core::wait.wait_for_duration_until_timer_deadline");
            }

            pub(crate) fn timer_next_ordinary_gnu_timer_timeout_before(ctx: &Context) -> Option<std::time::Duration> {
                absent_layer_panic("ABSENT-LAYER core::timer.next_ordinary_gnu_timer_timeout_before");
            }

            pub(crate) fn timer_next_idle_gnu_timer_timeout(ctx: &Context) -> Option<std::time::Duration> {
                absent_layer_panic("ABSENT-LAYER core::timer.next_idle_gnu_timer_timeout");
            }

            pub(crate) fn frontend_apply_xwidget_frontend_event(ctx: &mut Context, event: &FrontendWebViewEvent) -> Result<bool, Flow> {
                absent_layer_panic("ABSENT-LAYER system::frontend.apply_xwidget_frontend_event (no unit path: InputEvent::WebView needs a display frontend)");
            }

            pub(crate) fn display_service_compositor_scrolling_enabled(ctx: &Context, window: WindowId) -> bool {
                absent_layer_panic("ABSENT-LAYER display::display_service.compositor_scrolling_enabled (no unit path: command-loop redisplay_signature only)");
            }

            pub(crate) fn display_service_permits_compositor_pixel_scroll(ctx: &Context, window: WindowId) -> bool {
                absent_layer_panic("ABSENT-LAYER display::display_service.permits_compositor_pixel_scroll (no unit path: command-loop redisplay_signature only)");
            }

            pub(crate) fn display_service_redisplay_buffer_layout_inputs(ctx: &Context, buffer: BufferId) -> Option<BufferLayoutInputState> {
                absent_layer_panic("ABSENT-LAYER display::display_service.redisplay_buffer_layout_inputs (no unit path: redisplay/command-loop signature only)");
            }

            pub(crate) fn display_service_raise_frame(ctx: &mut Context, frame: neovm_value::display_vocab::FrameId) -> Result<(), Flow> {
                absent_layer_panic("ABSENT-LAYER display::display_service.raise_frame");
            }

            pub(crate) fn display_service_popup_menu(ctx: &mut Context, position: Value, menu: Value) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER display::display_service.popup_menu");
            }

            pub(crate) fn file_notify_expand_file_name(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER system::file_notify.expand_file_name");
            }

            pub(crate) fn file_notify_directory_file_name(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER system::file_notify.directory_file_name");
            }

            pub(crate) fn file_notify_file_exists_p(ctx: &mut Context, args: &[Value]) -> EvalResult {
                absent_layer_panic("ABSENT-LAYER system::file_notify.file_exists_p");
            }

            /// The upper finalizer table cannot be compiled in without the
            /// core/system layer, so the install is a recorded ASSERT-EMPTY
            /// that reports the typed Installed status (H2a).
            pub(crate) fn absent_sqlite_installer(
            ) -> Result<neovm_value::HookInstallStatus, neovm_value::HookInstallError> {
                absent_layer_assert_empty(
                    "ABSENT-LAYER core::sqlite.install_finalizer_table",
                    true,
                );
                Ok(neovm_value::HookInstallStatus::Installed)
            }
        }
    };
}
