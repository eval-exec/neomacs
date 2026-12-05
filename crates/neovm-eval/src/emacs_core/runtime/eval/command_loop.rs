//! The command loop, mirroring GNU keyboard.c: recursive edit, command execution, pre/post-command hooks, and quit handling.
//!
//! Moved out of `eval/mod.rs` unchanged; a child module of `eval` so it keeps
//! the same view of `Context` and the parent's private items (`use super::*`).

use super::*;
use neovm_value::tagged::gc::MarkPhase;

/// Restores killed-buffer, retired-process, and deleted-frame records if the
/// explicit collection unwinds before the success path commits them.
///
/// One guard covers all three kinds, so the three restores cannot drift. On
/// unwind it puts every taken record back and disarms the heap's armed maps
/// and reclaimed-id lists. The next cycle does not treat those objects as
/// ephemerons and does not apply a partial reclaim.
struct ExplicitEphemeronGcGuard {
    /// Stored frame provenance root, not a pointer from `&mut *self.frames`.
    frames: *mut super::data::window_state::FrameManager,
    /// Stored `WorldSlot` cell, not a pointer from a `DerefMut` reborrow.
    processes: *mut super::data::process_state::ProcessManager,
    /// Inline `Context.edit.buffers`. There is no stored provenance root;
    /// `addr_of_mut!` names the field without borrowing it.
    buffers: *mut neovm_edit::buffer::BufferManager,
    heap: *mut neovm_value::tagged::gc::TaggedHeap,
    taken_frames: Vec<super::data::window_state::DeletedFrameGcRecord>,
    taken_processes: Vec<neovm_value::heap_types::ProcessId>,
    taken_buffers: Vec<(neovm_edit::buffer::BufferId, neovm_edit::buffer::Buffer)>,
    committed: bool,
}

impl Drop for ExplicitEphemeronGcGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        // SAFETY: all four pointers address this collection's Context.
        // `frames` is the view's provenance root, `processes` is the
        // WorldSlot cell, `buffers` is the inline field address, and `heap`
        // is the heap provenance root. Drop runs before that `&mut self`
        // ends, including on unwind. The pointers are not used while a
        // conflicting reference is live. Frame windows go back through
        // `restore_deleted_frame_records`, not the commit path, which
        // forgets tombstones. Buffer and process restores get an empty
        // reclaimed list, so every taken record returns. Abandon clears
        // every armed map and every reclaimed-id list.
        unsafe {
            (*self.heap).abandon_explicit_ephemerons();
            (*self.frames).restore_deleted_frame_records(std::mem::take(&mut self.taken_frames));
            (*self.processes).restore_reached_retired_processes(
                std::mem::take(&mut self.taken_processes),
                Vec::new(),
            );
            (*self.buffers)
                .restore_reached_killed_buffers(std::mem::take(&mut self.taken_buffers), &[]);
        }
    }
}

impl ExplicitEphemeronGcGuard {
    /// Record reclaimed ids, put reached records back, and defuse the guard.
    ///
    /// `commit` does not panic: it only moves maps. It is marked committed
    /// first so a later unwind cannot restore records the collection already
    /// decided.
    fn commit(
        &mut self,
        reclaimed_frames: Vec<u64>,
        reclaimed_windows: Vec<u64>,
        reclaimed_processes: Vec<neovm_value::heap_types::ProcessId>,
        reclaimed_buffers: Vec<neovm_edit::buffer::BufferId>,
        window_still_registered: impl Fn(u64) -> bool,
    ) {
        self.committed = true;
        let taken_frames = std::mem::take(&mut self.taken_frames);
        let taken_processes = std::mem::take(&mut self.taken_processes);
        let taken_buffers = std::mem::take(&mut self.taken_buffers);
        // SAFETY: the four pointers address the Context that owns this
        // guard, and the collection borrow has finished. The window
        // predicate reads the heap only; the manager pointers are not
        // aliases of that heap.
        unsafe {
            (*self.frames).commit_reclaimed_deleted_frames(
                taken_frames,
                &reclaimed_frames,
                &reclaimed_windows,
                window_still_registered,
            );
            (*self.processes)
                .restore_reached_retired_processes(taken_processes, reclaimed_processes);
            (*self.buffers).restore_reached_killed_buffers(taken_buffers, &reclaimed_buffers);
        }
    }
}

/// Active carrier's read-only roots for computing live `(inhibit-quit, raw quit-flag)`
/// on demand in [`neovm_value::quit::poll_quit_for_leaf`]'s cold slow path (only
/// when `owned_pending != 0`, zero caching, #18052 r9 Item 1).
///
/// Installed by `Context::setup_thread_locals_inner`, updated on lazy `OwnerSlab`
/// installation keyed by `Arc::ptr_eq(&current_buffer_id, ...)` (true per-Context
/// identity, #18052 r9 Item 2), cleared by `eval::park_carrier_tls()`, retracted
/// by identity in `Context::drop`, and fingerprinted by `eval::carrier_tls_fingerprint`.
#[derive(Clone)]
struct LiveQuitPollView {
    obarray: std::ptr::NonNull<neovm_value::symbol::Obarray>,
    buffers_storage: std::ptr::NonNull<neovm_edit::buffer::buffer::BufferStorage>,
    current_buffer_id: std::sync::Arc<std::sync::atomic::AtomicU64>,
    owner_slab: Option<std::ptr::NonNull<super::owner_bindings::OwnerSlab>>,
    inhibit_quit_symbol: SymId,
    quit_flag_symbol: SymId,
}

thread_local! {
    static LIVE_QUIT_POLL_VIEW_TLS: std::cell::RefCell<Option<LiveQuitPollView>> =
        const { std::cell::RefCell::new(None) };
}

fn live_symbol_raw_value_from_parts(
    obarray: &neovm_value::symbol::Obarray,
    current_buf: Option<&neovm_edit::buffer::Buffer>,
    owner_slab: Option<&super::owner_bindings::OwnerSlab>,
    sym_id: SymId,
) -> Option<Value> {
    let mut resolved = sym_id;
    for _ in 0..64 {
        let sym = obarray.get_by_id(resolved)?;
        match sym.value_cell() {
            neovm_value::symbol::ValueCell::Alias(target) => {
                resolved = target;
            }
            neovm_value::symbol::ValueCell::Plain(value) => {
                return (!value.is_unbound()).then_some(value);
            }
            neovm_value::symbol::ValueCell::Localized(_) => {
                let value = if let Some(buf) = current_buf {
                    obarray
                        .read_localized_symbol_for_buffer(
                            resolved,
                            sym,
                            buf.id(),
                            buf.local_var_alist_value(),
                        )
                        .unwrap_or(Value::UNBOUND)
                } else {
                    obarray.canonical_value_or_nil(
                        neovm_value::symbol::CanonicalAccess::STORAGE,
                        resolved,
                    )
                };
                return (!value.is_unbound()).then_some(value);
            }
            neovm_value::symbol::ValueCell::Forwarded(fwd) => {
                if let Some(projection) = fwd.thread_projection() {
                    if let Some(slab) = owner_slab {
                        let channel = match projection.arm() {
                            neovm_value::forward::CanonicalArm::Localized(_) => match current_buf {
                                Some(buf)
                                    if buf.local_variable_binding_cell(resolved).is_some() =>
                                {
                                    super::owner_bindings::Channel::BufferLocal(buf.id())
                                }
                                _ => super::owner_bindings::Channel::Default,
                            },
                            _ => super::owner_bindings::Channel::Default,
                        };
                        if let Some(binding) = slab.slot(projection.index(), channel).value() {
                            return binding.bound();
                        }
                    }
                    let value = match projection.arm() {
                        neovm_value::forward::CanonicalArm::Plain => projection.plain_value(),
                        neovm_value::forward::CanonicalArm::Localized(blv) => {
                            obarray.read_projected_localized(resolved, blv, current_buf)
                        }
                        neovm_value::forward::CanonicalArm::Forwarded(builtin) => {
                            let inner = builtin.descriptor();
                            if let Some(obj_fwd) = inner.as_obj_fwd() {
                                obj_fwd.get_raw()
                            } else {
                                inner.load().unwrap_or(Value::UNBOUND)
                            }
                        }
                    };
                    return (!value.is_unbound()).then_some(value);
                }
                if let Some(obj_fwd) = fwd.as_obj_fwd() {
                    let value = obj_fwd.get_raw();
                    return (!value.is_unbound()).then_some(value);
                }
                let value = fwd.load().unwrap_or(Value::UNBOUND);
                return (!value.is_unbound()).then_some(value);
            }
        }
    }
    None
}

/// Process-wide `OnceLock` hook registered with `neovm_value::quit` so cold
/// leaf quit polls compute live `(inhibit-quit, raw quit-flag)` directly from
/// the active `Context`'s `Obarray`, `BufferStorage`, live `current_buffer_id`,
/// and `OwnerSlab` without any cached mirror (#18052 r9 Item 1).
fn live_quit_poll_state_for_active_carrier() -> Option<neovm_value::quit::QuitPollState> {
    LIVE_QUIT_POLL_VIEW_TLS.with(|slot| {
        let borrow = slot.borrow();
        let view = borrow.as_ref()?;
        // SAFETY: `view` is installed by `Context::setup_thread_locals_inner`,
        // cleared by `eval::park_carrier_tls()`, and retracted by identity in
        // `Context::drop`. All production and test-support leaf pollers
        // (`regex`, `ccl`) borrow only `&Buffer` (never `&mut Obarray`,
        // `&mut BufferStorage`, `&mut Buffer`, or `&mut OwnerSlab`) across a
        // quit poll.
        let obarray = unsafe { view.obarray.as_ref() };
        let buffers_storage = unsafe { view.buffers_storage.as_ref() };
        let current_raw = view
            .current_buffer_id
            .load(std::sync::atomic::Ordering::Relaxed);
        let current_buf = (current_raw != 0)
            .then(|| neovm_edit::buffer::BufferId(current_raw))
            .and_then(|id| buffers_storage.buffer_for_quit_poll(id));
        let owner_slab = view.owner_slab.map(|slab| unsafe { slab.as_ref() });

        let inhibit_quit = live_symbol_raw_value_from_parts(
            obarray,
            current_buf,
            owner_slab,
            view.inhibit_quit_symbol,
        )
        .is_some_and(|v| !v.is_nil());
        let raw_quit_flag_non_nil = live_symbol_raw_value_from_parts(
            obarray,
            current_buf,
            owner_slab,
            view.quit_flag_symbol,
        )
        .is_some_and(|v| !v.is_nil());
        Some(neovm_value::quit::QuitPollState {
            inhibit_quit,
            raw_quit_flag_non_nil,
        })
    })
}

pub(super) fn clear_live_quit_poll_view() {
    LIVE_QUIT_POLL_VIEW_TLS.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(debug_assertions)]
pub(super) fn mix_live_quit_poll_view_fingerprint(hash: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        hash,
        LIVE_QUIT_POLL_VIEW_TLS.with(|slot| slot.borrow().is_some() as u64),
    );
}

/// The armed-window panic is a `#[cfg(test)]` writer in this crate. A
/// workspace test of another crate compiles this crate without `cfg(test)`,
/// so the flag is not a test-support static and the 3-way rule allows it.
#[cfg(test)]
thread_local! {
    static PANIC_IN_ARMED_EPHEMERON_WINDOW: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Request a panic after explicit ephemerons are armed and before the
/// collection runs. The flag clears when the hook fires, so a later
/// collection in the same test is a normal cycle.
#[cfg(test)]
pub(crate) fn arm_ephemeron_window_panic_for_test() {
    PANIC_IN_ARMED_EPHEMERON_WINDOW.with(|flag| flag.set(true));
}

#[cfg(test)]
fn panic_if_armed_window_test_requested() {
    let requested = PANIC_IN_ARMED_EPHEMERON_WINDOW.with(|flag| flag.replace(false));
    if requested {
        panic!("explicit collection armed-window test panic");
    }
}

/// Labels for the structured GC diagnostics; text compatibility stays in the
/// event message for existing pause-analysis tools.
#[derive(Clone, Copy)]
enum GcTraceKind {
    SynchronousRecoveryPending,
    ConcurrentStart,
    ConcurrentTermination,
}

impl GcTraceKind {
    #[doc(hidden)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SynchronousRecoveryPending => "synchronous_recovery_pending",
            Self::ConcurrentStart => "concurrent_start",
            Self::ConcurrentTermination => "concurrent_termination",
        }
    }
}

/// Fixed command-loop identities: GNU DEFSYM statics with compile-time ids,
/// no lock and no epoch. A caller may use `id` again after arbitrary Lisp;
/// unintern or a dump restore cannot change the identity (GNU semantics).
#[derive(Clone, Copy, Debug, strum::EnumIter)]
#[doc(hidden)]
pub enum CommandLoopSymbol {
    PrefixArg,
    LastPrefixArg,
    CurrentPrefixArg,
    ThisCommand,
    RealThisCommand,
    ThisOriginalCommand,
    LastCommandEvent,
    DeactivateMark,
    DisablePointAdjustment,
    GlobalDisablePointAdjustment,
    LastCommand,
    RealLastCommand,
    LastRepeatableCommand,
    InhibitQuit,
    UndoAutoAddBoundary,
    MemoryFull,
    DelayedWarningsList,
    AutoSaveInterval,
    Undefined,
    CommandExecute,
    InhibitRedisplay,
    PreRedisplayFunction,
    RedisplaySkipInitialFrame,
    ResizeMiniFrames,
}

impl CommandLoopSymbol {
    #[inline]
    #[doc(hidden)]
    pub fn id(self) -> SymId {
        use neovm_value::intern::WellKnown;

        match self {
            Self::PrefixArg => {
                static SYMBOL: WellKnown = WellKnown::PrefixArg;
                SYMBOL.id()
            }
            Self::LastPrefixArg => {
                static SYMBOL: WellKnown = WellKnown::LastPrefixArg;
                SYMBOL.id()
            }
            Self::CurrentPrefixArg => {
                static SYMBOL: WellKnown = WellKnown::CurrentPrefixArg;
                SYMBOL.id()
            }
            Self::ThisCommand => {
                static SYMBOL: WellKnown = WellKnown::ThisCommand;
                SYMBOL.id()
            }
            Self::RealThisCommand => {
                static SYMBOL: WellKnown = WellKnown::RealThisCommand;
                SYMBOL.id()
            }
            Self::ThisOriginalCommand => {
                static SYMBOL: WellKnown = WellKnown::ThisOriginalCommand;
                SYMBOL.id()
            }
            Self::LastCommandEvent => {
                static SYMBOL: WellKnown = WellKnown::LastCommandEvent;
                SYMBOL.id()
            }
            Self::DeactivateMark => {
                static SYMBOL: WellKnown = WellKnown::DeactivateMark;
                SYMBOL.id()
            }
            Self::DisablePointAdjustment => {
                static SYMBOL: WellKnown = WellKnown::DisablePointAdjustment;
                SYMBOL.id()
            }
            Self::GlobalDisablePointAdjustment => {
                static SYMBOL: WellKnown = WellKnown::GlobalDisablePointAdjustment;
                SYMBOL.id()
            }
            Self::LastCommand => {
                static SYMBOL: WellKnown = WellKnown::LastCommand;
                SYMBOL.id()
            }
            Self::RealLastCommand => {
                static SYMBOL: WellKnown = WellKnown::RealLastCommand;
                SYMBOL.id()
            }
            Self::LastRepeatableCommand => {
                static SYMBOL: WellKnown = WellKnown::LastRepeatableCommand;
                SYMBOL.id()
            }
            Self::InhibitQuit => {
                static SYMBOL: WellKnown = WellKnown::InhibitQuit;
                SYMBOL.id()
            }
            Self::UndoAutoAddBoundary => {
                static SYMBOL: WellKnown = WellKnown::UndoAutoAddBoundary;
                SYMBOL.id()
            }
            Self::MemoryFull => {
                static SYMBOL: WellKnown = WellKnown::MemoryFull;
                SYMBOL.id()
            }
            Self::DelayedWarningsList => {
                static SYMBOL: WellKnown = WellKnown::DelayedWarningsList;
                SYMBOL.id()
            }
            Self::AutoSaveInterval => {
                static SYMBOL: WellKnown = WellKnown::AutoSaveInterval;
                SYMBOL.id()
            }
            Self::Undefined => {
                static SYMBOL: WellKnown = WellKnown::Undefined;
                SYMBOL.id()
            }
            Self::CommandExecute => {
                static SYMBOL: WellKnown = WellKnown::CommandExecute;
                SYMBOL.id()
            }
            Self::InhibitRedisplay => {
                static SYMBOL: WellKnown = WellKnown::InhibitRedisplay;
                SYMBOL.id()
            }
            Self::PreRedisplayFunction => {
                static SYMBOL: WellKnown = WellKnown::PreRedisplayFunction;
                SYMBOL.id()
            }
            Self::RedisplaySkipInitialFrame => {
                static SYMBOL: WellKnown = WellKnown::RedisplaySkipInitialFrame;
                SYMBOL.id()
            }
            Self::ResizeMiniFrames => {
                static SYMBOL: WellKnown = WellKnown::ResizeMiniFrames;
                SYMBOL.id()
            }
        }
    }
}

/// Fixed tags and variables the command loop reads on every command. GNU holds
// them as staticpro'd or DEFVAR_LISP statics (`Qtop_level`, `Qexit`,
// `Qidentity`, `Qonly`, `Vtransient_mark_mode`, `Vinput_pending_p_filter_events`).
static INPUT_PENDING_FILTER_EVENTS: WellKnown = WellKnown::InputPendingPFilterEvents;
static DEBUG_ON_EVENT: WellKnown = WellKnown::DebugOnEvent;

// Hooks the command loop runs itself, pre-resolved to fixed DEFSYM ids.

#[path = "gc_generational.rs"]
mod gc_generational;

/// The collection policy is selected before the admitted start mutates the heap.
#[derive(Clone, Copy, Debug)]
enum ConcurrentCycleKind {
    Threshold,
    FirstPartition,
}

static_assertions::assert_impl_all!(ConcurrentCycleKind: Send, Sync, Copy, Clone, std::fmt::Debug);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShutdownFlowPolicy {
    Propagate,
    Contain,
}

impl Context {
    /// Mark this evaluator as a daemon before running normal-top-level.
    /// The name is host-owned; Lisp cannot change daemonp by setting variables.
    pub fn configure_daemon(&mut self, name: Option<String>, notify: Option<DaemonNotifier>) {
        *self.daemon = Some(DaemonState {
            name,
            initialized: false,
            notify,
        });
    }

    /// Run `kill-emacs-hook`, then enter Dying and publish `request`.
    ///
    /// A call that arrives while that hook is already running re-enters,
    /// as GNU `Fkill_emacs` does (`emacs.c:2954`, no recursion guard). The
    /// hook runs again through the batch safe walker or interactive query helper. Lisp call depth
    /// stops the recursion at `max-lisp-eval-depth`. The nested shutdown
    /// error propagates, so this frame does not publish over the inner
    /// request. A call that arrives while Dying skips the hook and publishes
    /// only when nothing is stored.
    #[doc(hidden)]
    pub fn shutdown_with_hooks(&mut self, request: ShutdownRequest) -> EvalResult {
        if let Some(request) = self.shutdown_request {
            return Err(Flow::shutdown(request));
        }
        match self.shutdown_phase {
            ShutdownPhase::Dying => self.shutdown_after_hooks_are_dead(request),
            ShutdownPhase::Running => {
                self.shutdown_phase = ShutdownPhase::InProgress;
                self.finish_kill_emacs_hook(request)
            }
            ShutdownPhase::InProgress => self.finish_kill_emacs_hook(request),
        }
    }

    /// Run the hook, then publish `request` unless a nested kill-emacs already
    /// published and returned [`Flow::shutdown`].
    fn finish_kill_emacs_hook(&mut self, request: ShutdownRequest) -> EvalResult {
        if let Err(flow) = self.run_kill_emacs_hook() {
            // A matched throw or an error in safe-hook recovery aborts this
            // pre-shutdown call. A nested kill may already have crossed the
            // native shutdown boundary or published its own request; keep it.
            if self.shutdown_phase == ShutdownPhase::InProgress && self.shutdown_request.is_none() {
                self.shutdown_phase = ShutdownPhase::Running;
            }
            return Err(flow);
        }
        self.shutdown_after_hooks_are_dead(request)
    }

    /// GNU Fkill_emacs selects the native safe walker only in batch mode.
    /// Interactive callers resolve subr.el's query helper by its Lisp symbol,
    /// so function-cell overrides and the timeout/continuation policy survive.
    fn run_kill_emacs_hook(&mut self) -> EvalResult {
        let hook = neovm_value::intern::WellKnown::KillEmacsHook.id();
        if !self
            .special_variable_value_by_id(hook)
            .unwrap_or(Value::NIL)
            .is_truthy()
        {
            return Ok(Value::NIL);
        }
        if self.noninteractive {
            self.safe_run_hook_if_bound(hook)
        } else {
            self.apply(
                Value::from_sym_id(
                    neovm_value::intern::WellKnown::RunHookQueryErrorWithTimeout.id(),
                ),
                vec![Value::from_sym_id(hook)],
            )
        }
    }

    /// GNU `shut_down_emacs`'s first two assignments (`emacs.c:3107-3110`).
    fn enter_shut_down(&mut self) {
        self.shutdown_phase = ShutdownPhase::Dying;
        self.assign_by_id(CommandLoopSymbol::InhibitRedisplay.id(), Value::T);
    }

    /// Shared core of GNU `shut_down_emacs` (`src/emacs.c:3104-3160`), locking
    /// the step order between `kill-emacs` and emergency-escape abort:
    ///
    /// 1. `Vrun_hooks = Qnil`, `Vinhibit_redisplay = Qt` (`enter_shut_down`);
    /// 2. optional foreground controlling-TTY fatal diagnostic (`before_processes`);
    ///    note that GNU also calls `reset_all_sys_modes ()` (`src/emacs.c:3117`)
    ///    right before the diagnostic — on the emergency-escape path the
    ///    primary TTY has already been suspended/cooked via
    ///    `tty_suspend_terminal` before entering `run_emergency_abort`;
    /// 3. `inhibit_sentinels = 1` + `kill_buffer_processes` (`shutdown_processes_for_exit`);
    /// 4. `Fdo_auto_save (Qt, Qnil)` (`auto_save_hooks::do_auto_save`);
    /// 5. `unlock_all_files` (`unlock_all_files_for_shutdown`).
    ///
    /// Known pre-existing gap (applies to all Neomacs shutdown paths): GNU's
    /// `stuff_buffered_input` (`src/keyboard.c:12484-12513`, `TIOCSTI`
    /// typeahead pushback) is not implemented.
    fn run_shut_down_emacs_core(
        &mut self,
        flow_policy: ShutdownFlowPolicy,
        before_processes: impl FnOnce(&mut Self),
    ) -> Result<(), Flow> {
        // Every entry to GNU shut_down_emacs repeats the native shutdown
        // assignments, even when a previous auto-save handler escaped. The
        // Dying boundary is permanent: only pre-boundary hook exits roll back.
        self.enter_shut_down();
        before_processes(self);
        // GNU emacs.c:3154: sentinel inhibition precedes process teardown,
        // and process teardown precedes the canonical shutdown auto-save.
        let step_processes = super::process_hooks::shutdown_processes_for_exit(self);
        if matches!(flow_policy, ShutdownFlowPolicy::Propagate) {
            step_processes?;
        }
        // GNU calls `Fdo_auto_save (Qt, Qnil)` directly after disabling
        // hooks (`emacs.c:3107-3110`, `:3157`). The canonical body is reached
        // through the eval-owned auto-save table core installs at
        // construction, independently of a redefined or unbound Lisp
        // function cell. A handler's nonlocal exit leaves before publishing
        // a kill-emacs request under `Propagate`; under `Contain` (the `-> !`
        // fatal abort path) we contain any escaping `Flow` and continue to
        // unlock files and raise `SIGABRT`.
        let step_auto_save = super::auto_save_hooks::do_auto_save(self, Value::T, Value::NIL);
        if matches!(flow_policy, ShutdownFlowPolicy::Propagate) {
            step_auto_save?;
        }
        // GNU emacs.c:3157-3159: auto-save, then unlock_all_files. An
        // escaping unlock handler keeps Dying but leaves before publishing;
        // a later deliberate kill repeats both operations. The deliberate
        // auto-save-list unlink belongs after this walk, never before it.
        let step_unlock = self.unlock_all_files_for_shutdown();
        if matches!(flow_policy, ShutdownFlowPolicy::Propagate) {
            step_unlock?;
        }
        Ok(())
    }

    /// Publish the shutdown request once hook bodies are no longer eligible.
    ///
    /// A later entry while `Dying` reaches here without running hook bodies
    /// (`eval.c:3006-3007`) and publishes `request` when nothing is published
    /// yet. A request that is already published stays: a nested entry must
    /// not replace it.
    fn shutdown_after_hooks_are_dead(&mut self, request: ShutdownRequest) -> EvalResult {
        if let Some(published) = self.shutdown_request {
            return Err(Flow::shutdown(published));
        }
        self.run_shut_down_emacs_core(ShutdownFlowPolicy::Propagate, |_| {})?;
        self.unlink_auto_save_list_for_deliberate_exit()?;
        self.log_cconv_memo_report();
        self.shutdown_request = Some(request);
        self.command_loop.running = false;
        Err(Flow::shutdown(request))
    }

    /// GNU filelock.c:663-678, including the cons-tail mutation semantics of
    /// FOR_EACH_LIVE_BUFFER (buffer.h:1326, lisp.h:5897). A callback may append,
    /// reorder or kill buffers; the next step follows the edited retained
    /// link, so neither an ID snapshot nor a seen set implements this walk.
    fn unlock_all_files_for_shutdown(&mut self) -> Result<(), Flow> {
        let cursor = self.edit.buffers.buffer_list_cursor();
        for id in cursor {
            let filename = self.edit.buffers.get_any(id).and_then(|buffer| {
                // Removed cons nodes can still name killed buffers. Inspect
                // their OWN retained truename, not a filename captured before
                // a previous handler ran or their base buffer's filename.
                let filename = buffer.buffer_local_value("buffer-file-truename")?;
                if !filename.is_string() {
                    return None;
                }
                // GNU BUF_MODIFF/BUF_SAVE_MODIFF follow the text owner even
                // after an indirect dies. Owner construction flattens the
                // base link; re-fetch its live or retained ticks EACH visit,
                // since an earlier handler may have edited the surviving base.
                // This is a shutdown predicate, not a claim that the global
                // dead-indirect Buffer tick API has been changed.
                let text_owner = match buffer.base_buffer() {
                    Some(base) => self.edit.buffers.get_any(base)?,
                    None => buffer,
                };
                (text_owner.save_modified_tick() < text_owner.modified_tick()).then_some(filename)
            });
            // Every buffer/manager borrow has ended before dispatch. Root the
            // original Value so string interval Values survive arbitrary Lisp
            // and GC; a standalone LispString clone is not a root owner.
            if let Some(filename) = filename {
                let roots = self.save_specpdl_roots();
                self.push_specpdl_root(filename);
                let result = lifecycle::unlock_file(self, filename);
                self.restore_specpdl_roots(roots);
                // Restore before propagating every Flow. Handler values are
                // discarded by the canonical Funlock_file-compatible seam.
                result?;
            }
        }
        Ok(())
    }

    /// GNU Fkill_emacs's deliberate-exit postlude (emacs.c:3033-3037).
    /// Called only after canonical auto-save and unlock cleanup succeed.
    #[cold]
    fn unlink_auto_save_list_for_deliberate_exit(&mut self) -> Result<(), Flow> {
        let filename = self
            .special_variable_value_by_id(neovm_value::intern::WellKnown::AutoSaveListFileName.id())
            .unwrap_or(Value::NIL);
        if self.lisp_string(filename).is_none() {
            return Ok(());
        }
        // Expand through the canonical handler-aware primitive, independent
        // of its Lisp function cell. Handler escapes must leave before unlink.
        // The direct host entry has no evaluator argument frame. Root the
        // original string, including interval Values, across recursive
        // expansion and arbitrary file-name handlers; restore on every Flow.
        let roots = self.save_specpdl_roots();
        self.push_specpdl_root(filename);
        let expanded_result =
            super::lifecycle::expand_file_name_entry(self, vec![filename, Value::NIL]);
        self.restore_specpdl_roots(roots);
        let expanded = expanded_result?;
        let expanded_string = self.expect_lisp_string(expanded)?;
        // Fexpand_file_name rejects NUL in its input, but accepts any string
        // returned by a handler (fileio.c:1049-1060). Fkill_emacs then passes
        // SSDATA to emacs_unlink (emacs.c:3036-3037), so only that returned
        // string's prefix before the first NUL reaches the native syscall.
        // Keep this conversion at the cold postlude boundary; do not change
        // the shared unlink helper or weaken expansion's input validation.
        let c_prefix = expanded_string
            .as_bytes()
            .iter()
            .position(|byte| *byte == 0)
            .map(|end| {
                let bytes = expanded_string.as_bytes()[..end].to_vec();
                if expanded_string.is_multibyte() {
                    neovm_value::heap_types::LispString::from_emacs_bytes(bytes)
                } else {
                    neovm_value::heap_types::LispString::from_unibyte(bytes)
                }
            });
        let path = neovm_edit::emacs_core::file_name::lisp_file_name_to_path_buf(
            c_prefix.as_ref().unwrap_or(expanded_string),
        );
        // GNU ignores emacs_unlink's return value. This native seam must not
        // consult delete-file's function cell or a delete-file handler.
        let _ = super::lifecycle::unlink_file_path(&path);
        Ok(())
    }

    pub fn shutdown_request(&self) -> Option<ShutdownRequest> {
        self.shutdown_request
    }

    /// GNU `Fkill_emacs`'s `attributes: noreturn`, asked as a question.
    ///
    /// The recorded [`ShutdownRequest`] is the authority, not the propagating
    /// `Flow::Shutdown`: `module_handle_nonlocal_exit` (`dynamic_module.rs`)
    /// hands a module a signal named `kill-emacs`, and a module that clears it
    /// still exits, because the request is what the evaluator acts on.  See
    /// [`LispExecution`].
    #[doc(hidden)]
    pub fn lisp_execution(&self) -> LispExecution {
        match self.shutdown_request {
            None => LispExecution::Live,
            Some(_) => LispExecution::ExitedAlready,
        }
    }

    #[doc(hidden)]
    pub fn command_loop_noninteractive(&self) -> bool {
        self.noninteractive
    }

    /// Run GNU's command-input auto-save boundary for either the event-count
    /// or idle-time trigger. Both paths must pass `auto-save-no-message`, call
    /// the same `do-auto-save` primitive, and throttle a failing attempt so a
    /// broken hook cannot spin the command loop.
    #[doc(hidden)]
    pub fn run_command_loop_auto_save(&mut self, trigger: &'static str) {
        self.command_loop.last_auto_save_input_events = self.num_nonmacro_input_events();
        let no_message = if self
            .eval_symbol_by_id(neovm_value::intern::WellKnown::AutoSaveNoMessage.id())
            .unwrap_or(Value::NIL)
            .is_truthy()
        {
            Value::T
        } else {
            Value::NIL
        };
        if let Err(flow) = super::auto_save_hooks::do_auto_save(self, no_message, Value::NIL) {
            let rendered = crate::emacs_core::print::format_flow_with_eval(self, &flow);
            tracing::warn!("auto-save from {trigger} failed: {rendered}");
        }
    }

    /// Run a hook with `safe-run-hooks` semantics: each hook
    /// function is wrapped in a native Qt `condition-case` so a broken
    /// function is removed from the hook instead of re-firing on
    /// every subsequent command. Mirrors GNU
    /// `safe_run_hooks (Qhook_name)` at
    /// `src/keyboard.c:1361,1485` and `src/eval.c:2779-2830`.
    /// Keyboard audit Finding 7.
    #[doc(hidden)]
    pub fn safe_run_hook_if_bound(&mut self, hook_sym: SymId) -> EvalResult {
        // GNU `keyboard.c:1970-1978` (`safe_run_hooks`):
        //
        //   void safe_run_hooks (Lisp_Object hook) {
        //     specbind (Qinhibit_quit, Qt);
        //     run_hook_with_args (2, {hook, hook}, safe_run_hook_funcall);
        //     unbind_to (count, Qnil);
        //   }
        //
        // This is a C function — NOT the Lisp `safe-run-hooks` from
        // `subr.el`. It calls `run_hook_with_args` with a custom
        // funcall wrapper (`safe_run_hook_funcall`) that wraps each
        // hook function in `internal_condition_case_n` and removes
        // broken entries on error.
        //
        // neomacs mirrors this by calling
        // `hook_runtime::safe_run_named_hook` directly from Rust,
        // which resolves the hook value (including buffer-local
        // bindings + the `t` global marker), calls each hook
        // function, and swallows Signal errors. This never goes
        // through Lisp — matching GNU's keyboard.c which calls the
        // C function, not the Lisp wrapper.
        // The per-function Qt handler blocks outer handlers and ordinary
        // debugging. Signals (including no-catch from an unmatched throw)
        // are reported and the broken function is removed. A throw to a
        // matching outer catch still escapes, as does a nonlocal exit from
        // the recovery handler after the Qt barrier has been removed.
        let specpdl_count = self.specpdl.len();
        self.try_specbind_or_unwind_to(
            specpdl_count,
            CommandLoopSymbol::InhibitQuit.id(),
            Value::T,
        )?;
        let result = super::super::hook_runtime::safe_run_named_hook(self, hook_sym, &[]);
        self.unbind_to_with_result(specpdl_count, result)
    }

    /// GNU `safe_run_hooks_maybe_narrowed` (`src/keyboard.c:1983-2001`):
    /// `safe_run_hooks` for `pre-command-hook` and `post-command-hook`, with
    /// the long-line restriction around point applied while the hook runs.
    #[doc(hidden)]
    pub fn safe_run_hook_maybe_narrowed(&mut self, hook_sym: SymId) -> EvalResult {
        let specpdl_count = self.specpdl.len();
        self.try_specbind_or_unwind_to(
            specpdl_count,
            CommandLoopSymbol::InhibitQuit.id(),
            Value::T,
        )?;
        let point = self
            .edit
            .buffers
            .current_buffer()
            .map(|buffer| buffer.point_lisp_char_pos().as_i64());
        let narrowing = point.and_then(|pos| {
            self.enter_long_line_narrowing(pos, "long-line-optimizations-in-command-hooks")
        });
        let result = super::super::hook_runtime::safe_run_named_hook(self, hook_sym, &[]);
        if let Some(narrowing) = narrowing {
            self.exit_long_line_narrowing(narrowing);
        }
        self.unbind_to_with_result(specpdl_count, result)
    }

    #[doc(hidden)]
    pub fn with_executing_kbd_macro_runtime<F>(
        &mut self,
        macro_events: Vec<Value>,
        run: F,
    ) -> EvalResult
    where
        F: FnOnce(&mut Self) -> EvalResult,
    {
        let scope = ExecutingKbdMacroRuntimeScope {
            snapshot: self.snapshot_executing_kbd_macro_runtime(),
            real_this_command: self
                .eval_symbol_by_id(CommandLoopSymbol::RealThisCommand.id())
                .unwrap_or(Value::NIL),
        };
        self.begin_executing_kbd_macro_runtime(macro_events);
        let result = run(self);
        let cleanup = self.finish_executing_kbd_macro_runtime_scope(scope);
        match cleanup {
            Ok(v) if v.is_nil() => result,
            Ok(other) => Ok(other),
            Err(flow) => Err(flow),
        }
    }

    #[doc(hidden)]
    pub fn reset_executing_kbd_macro_runtime_iteration(&mut self) {
        self.set_executing_kbd_macro_runtime_index(0);
    }

    #[doc(hidden)]
    pub fn finish_executing_kbd_macro_runtime_scope(
        &mut self,
        scope: ExecutingKbdMacroRuntimeScope,
    ) -> EvalResult {
        self.restore_executing_kbd_macro_runtime(scope.snapshot);
        self.assign_by_id(
            CommandLoopSymbol::RealThisCommand.id(),
            scope.real_this_command,
        );
        self.run_hook_if_bound("kbd-macro-termination-hook")
    }

    /// Run a named hook if it is bound and non-nil.
    #[doc(hidden)]
    pub fn run_hook_if_bound(&mut self, hook_name: &str) -> EvalResult {
        match self.eval_symbol(hook_name) {
            Ok(hook_val) if !hook_val.is_nil() => {
                // (run-hooks 'HOOK)
                super::super::builtins::dispatch_builtin(
                    self,
                    "run-hooks",
                    vec![Value::from_sym_id(intern(hook_name))],
                )
                .unwrap_or(Ok(Value::NIL))
            }
            _ => Ok(Value::NIL),
        }
    }

    #[doc(hidden)]
    pub fn queue_pending_safe_funcall(&mut self, function: Value, args: Vec<Value>) {
        self.pending_safe_funcalls.push(PendingSafeFuncall {
            function,
            args: args.into_iter().collect(),
        });
    }

    #[doc(hidden)]
    pub fn queue_pending_safe_hook(&mut self, hook_name: &str, args: &[Value]) {
        self.queue_pending_safe_funcall(
            Value::symbol("run-hook-with-args"),
            std::iter::once(Value::from_sym_id(intern(hook_name)))
                .chain(args.iter().copied())
                .collect(),
        );
    }

    #[doc(hidden)]
    pub fn has_pending_safe_funcalls(&self) -> bool {
        !self.pending_safe_funcalls.is_empty()
    }

    #[doc(hidden)]
    pub fn flush_pending_safe_funcalls(&mut self) {
        while let Some(funcall) = self.pending_safe_funcalls.pop() {
            let _ =
                self.run_main_lisp_in_read_char(|ctx| ctx.apply(funcall.function, funcall.args));
        }
    }

    /// Trigger redisplay — calls the layout engine and sends frame to render thread.
    ///
    /// Mirrors GNU Emacs `redisplay()` (dispnew.c:5259).
    /// In batch mode (no callback), this is a no-op.
    #[doc(hidden)]
    pub fn redisplay(&mut self) -> Result<(), Flow> {
        self.redisplay_with_force(false)
    }

    #[doc(hidden)]
    pub fn redisplay_for_input_wait(&mut self) -> Result<(), Flow> {
        if self.input_wait_redisplay_allowed() {
            self.redisplay_with_force(false)?;
        }
        Ok(())
    }

    /// GNU's initial batch frame skips redisplay unless Lisp explicitly
    /// enables it for testing (xdisp.c:17372-17387, 39295-39301). Keep this
    /// decision local to the Context's frame and current variable binding;
    /// independent mutators share no display state here.
    #[doc(hidden)]
    pub fn input_wait_redisplay_allowed(&self) -> bool {
        !(self
            .frames
            .selected_frame()
            .is_some_and(|frame| frame.initial)
            && self
                .builtin_var_value(CommandLoopSymbol::RedisplaySkipInitialFrame.id())
                .is_some_and(|value| value.is_truthy()))
    }

    /// Preserve the first mode-line non-local exit across a frontend callback.
    /// This slot is Context-owned: one mutator uses a Context at a time, and
    /// the Flow keeps its Lisp payload pinned until it is taken or dropped.
    #[cold]
    #[inline(never)]
    pub fn defer_mode_line_display_flow(&mut self, flow: Flow) {
        if self.mode_line_display_flow.is_none() {
            self.mode_line_display_flow = Some(flow);
        }
    }

    /// Whether layout must stop before evaluating or publishing another row.
    #[inline]
    pub fn has_mode_line_display_flow(&self) -> bool {
        self.mode_line_display_flow.is_some()
    }

    /// Return the deferred mode-line exit after restoring redisplay state.
    #[inline]
    pub fn take_mode_line_display_flow(&mut self) -> Option<Flow> {
        self.mode_line_display_flow.take()
    }

    /// Generation of asynchronously decoded media state; see
    /// [`Self::invalidate_media`].
    pub fn media_generation(&self) -> u64 {
        self.media_generation
    }

    /// Record that async media reached a terminal state (an image finished
    /// decoding), forcing the next redisplay to rebuild rather than reuse a
    /// retained matrix holding the placeholder geometry.
    pub fn invalidate_media(&mut self) {
        self.media_generation = self.media_generation.wrapping_add(1);
        self.invalidate_redisplay();
    }

    /// Monotonic redisplay-invalidation counter — the analogue of GNU's
    /// `update_mode_lines || windows_or_buffers_changed` trigger family
    /// (bumped by `force-mode-line-update`, display-variable writes, media
    /// changes). Caches of redisplay-derived data key on it.
    pub fn redisplay_generation(&self) -> u64 {
        self.redisplay_generation
    }

    /// Generation of GNU `update_menu_bar` rebuild requests.
    pub fn menu_bar_rebuild_generation(&self) -> MenuBarRebuildGeneration {
        MenuBarRebuildGeneration(*self.menu_bar_rebuild_generation)
    }

    /// See the `context_instance_id` field.
    pub fn context_instance_id(&self) -> u64 {
        self.context_instance_id
    }

    /// The chrome dirty set — which windows must re-generate their mode /
    /// header / tab line. See [`crate::emacs_core::eval::data::window_state::ChromeDirty`]
    /// for the GNU flags this ports and for why nothing consults it as a skip
    /// yet.
    pub fn chrome_dirty(&self) -> &crate::emacs_core::eval::data::window_state::ChromeDirty {
        &self.chrome_dirty
    }

    /// GNU `bset_update_mode_line`: a buffer-scoped event that invalidates
    /// chrome everywhere the buffer might be shown.
    pub fn mark_chrome_dirty_all(&mut self) {
        self.chrome_dirty.mark_all();
    }

    /// GNU `wset_update_mode_line`: a window-scoped event.
    pub fn mark_chrome_dirty_window(&mut self, window: WindowId) {
        self.chrome_dirty.mark_window(window);
        // `wset_update_mode_line` ends in GNU `wset_redisplay`.  That helper
        // raises `windows_or_buffers_changed` exactly when W is not the
        // globally selected window (xdisp.c), which also makes
        // `update_menu_bar` rebuild.  Preserve that selected/nonselected
        // distinction here instead of making every window-local chrome event
        // a broad menu invalidation.
        let selected = self
            .frames
            .selected_frame()
            .is_some_and(|frame| frame.selected_window == window);
        if !selected {
            self.request_menu_bar_rebuild(MenuBarRebuildReason::WindowsOrBuffersChanged);
        }
    }

    /// Called by redisplay for each window whose chrome it actually generated.
    /// GNU's analogue is `mark_window_display_accurate_1`. A window that
    /// SKIPPED its chrome must not be acknowledged here — see
    /// [`crate::emacs_core::eval::data::window_state::ChromeDirty`] for why the
    /// acknowledgement is per window rather than a blanket clear.
    pub fn note_chrome_generated(&mut self, window: WindowId) {
        self.chrome_dirty.note_chrome_generated(window);
    }

    #[doc(hidden)]
    pub fn invalidate_redisplay(&mut self) {
        tracing::debug!(target: "neomacs::redisplay_sig", "invalidate_redisplay");
        // Clear only the Tier 1 per-pass memo; keep Tier 2's incremental
        // immutable-prefix cache warm across text/overlay edits and ordinary
        // redisplay invalidations (display-var writes bump
        // `display_var_change_count` / `Buffer::display_var_write_epoch`).
        self.invalidate_display_var_fingerprint_pass_memo();
        self.redisplay_generation = self.redisplay_generation.wrapping_add(1);
        *self.last_redisplay_signature = None;
    }

    /// Record an explicit body redisplay request (GNU `Fforce_window_update`,
    /// `src/window.c:4492`).
    ///
    /// Unlike [`Self::invalidate_redisplay`] this only moves the scopes the
    /// request names, so a chrome/mode-line invalidation cannot relayout body
    /// text and a targeted force cannot rebuild unrelated windows:
    ///
    /// - `AllWindows` — every window (nil OBJECT).
    /// - `Window(W)` — live window W, and (mirroring GNU's
    ///   `prevent_redisplay_optimizations_p` on `w->contents`) the buffer it
    ///   displays, so every other window showing that buffer also rebuilds.
    /// - `Buffer(B)` — every window displaying B.
    pub fn force_body_redisplay(&mut self, target: ForcedBodyRedisplay) {
        match target {
            ForcedBodyRedisplay::AllWindows => {
                self.body_redisplay_all = self.body_redisplay_all.wrapping_add(1);
            }
            ForcedBodyRedisplay::Window(window) => {
                let counter = self.body_redisplay_by_window.entry(window).or_insert(0);
                *counter = counter.wrapping_add(1);
                if let Some(buffer) = self.frames.window_buffer_id(window) {
                    self.mark_buffer_body_redisplay(buffer);
                }
            }
            ForcedBodyRedisplay::Buffer(buffer) => self.mark_buffer_body_redisplay(buffer),
        }
        self.invalidate_redisplay();
    }

    #[doc(hidden)]
    pub fn mark_buffer_body_redisplay(&mut self, buffer: BufferId) {
        self.invalidate_display_var_fingerprint_pass_memo();
        let entry = self.body_redisplay_by_buffer.entry(buffer).or_default();
        entry.body = entry.body.wrapping_add(1);
    }

    /// Raise GNU `prevent_redisplay_optimizations_p` on BUFFER.
    ///
    /// GNU sets the flag in `set-buffer-redisplay` (src/xdisp.c:929) and in
    /// both `force-mode-line-update` branches (src/buffer.c:1538-1545); the
    /// matrix-reuse predicate reads it for every window showing the buffer
    /// (src/xdisp.c:20557-20565).  It is a redisplay-scope counter beside the
    /// body revision, never a text or body invalidation: chrome-only work must
    /// not relayout body text.
    #[doc(hidden)]
    pub fn gnu_mark_buffer_prevent_redisplay_optimizations(&mut self, buffer: BufferId) {
        let entry = self.body_redisplay_by_buffer.entry(buffer).or_default();
        entry.prevent = entry.prevent.wrapping_add(1);
    }

    /// The GNU prevent-optimizations revision for BUFFER.
    ///
    /// A retained matrix records the value it was produced under; the reuse
    /// gate refuses while the buffer's current revision is newer.
    pub fn prevent_redisplay_optimizations_revision(
        &self,
        buffer: BufferId,
    ) -> RedisplayOptimizationsRevision {
        RedisplayOptimizationsRevision::new(
            self.body_redisplay_by_buffer
                .get(&buffer)
                .map(|entry| entry.prevent)
                .unwrap_or(0),
        )
    }

    /// The body-redisplay revision that any retained layout of BUFFER inside
    /// WINDOW must satisfy; see [`BodyRedisplayRevision`].
    pub fn body_redisplay_revision(
        &self,
        window: WindowId,
        buffer: BufferId,
    ) -> BodyRedisplayRevision {
        BodyRedisplayRevision::new(
            self.body_redisplay_all,
            self.body_redisplay_by_window
                .get(&window)
                .copied()
                .unwrap_or(0),
            self.body_redisplay_by_buffer
                .get(&buffer)
                .map(|entry| entry.body)
                .unwrap_or(0),
        )
    }

    /// Drop the redisplay-scope revisions recorded for retired buffers.
    ///
    /// `body_redisplay_by_buffer` is keyed by `BufferId`, and a killed
    /// buffer's id can be handed to a later buffer.  GNU keeps no such side
    /// table: `clip_changed` and `prevent_redisplay_optimizations_p` live on
    /// the buffer and die with it (src/buffer.c, `Fkill_buffer`).  A stale
    /// entry would make a reused id inherit the dead buffer's body/prevent
    /// revisions and refuse matrix reuse, so `kill-buffer` prunes every id it
    /// retires, including the indirect buffers retired with their base.
    #[doc(hidden)]
    pub fn forget_buffer_redisplay_revisions(&mut self, buffers: &[BufferId]) {
        for buffer in buffers {
            self.body_redisplay_by_buffer.remove(buffer);
        }
    }

    /// Whether redisplay-scope revisions are still recorded for BUFFER.
    ///
    /// The `kill-buffer` unit row uses this to tell a pruned entry from one
    /// that was merely reset to zero.
    #[doc(hidden)]
    pub fn tracks_buffer_redisplay_revisions(&self, buffer: BufferId) -> bool {
        self.body_redisplay_by_buffer.contains_key(&buffer)
    }

    /// Cross GNU `update_menu_bar`'s rebuild boundary and schedule redisplay.
    #[doc(hidden)]
    pub fn request_menu_bar_rebuild(&mut self, reason: MenuBarRebuildReason) {
        tracing::debug!(?reason, "request menu-bar rebuild");
        *self.menu_bar_rebuild_generation = self.menu_bar_rebuild_generation.wrapping_add(1);
        self.invalidate_redisplay();
    }

    /// Raise GNU's global `update_mode_lines` flag.
    ///
    /// `bset_update_mode_line` does this unconditionally for buffer-owned
    /// mutations such as `rename-buffer`, even when that buffer is not yet
    /// displayed.  Keep the menu and chrome effects inseparable here: both
    /// are consumers of the same GNU flag.
    #[doc(hidden)]
    pub fn request_global_mode_line_update(&mut self) {
        self.request_menu_bar_rebuild(MenuBarRebuildReason::UpdateModeLines);
        self.mark_chrome_dirty_all();
    }

    /// Apply GNU's local/global `force-mode-line-update` boundary.
    #[doc(hidden)]
    pub fn request_mode_line_update(&mut self, target: ModeLineUpdateTarget) {
        let has_mode_line_to_update = match target {
            ModeLineUpdateTarget::CurrentBuffer(buffer) => {
                self.frames.buffer_window_count(&self.edit.buffers, buffer) != 0
            }
            ModeLineUpdateTarget::AllBuffers => true,
        };
        if !has_mode_line_to_update {
            return;
        }

        match target {
            ModeLineUpdateTarget::CurrentBuffer(buffer) => {
                if gnu_redisplay_hooks_enabled() {
                    self.gnu_mark_buffer_mode_line(buffer);
                } else {
                    self.request_global_mode_line_update();
                }
            }
            ModeLineUpdateTarget::AllBuffers => {
                self.gnu_mark_mode_lines_all();
                self.request_global_mode_line_update();
            }
        }
    }

    /// Mark redisplay dirty when a display-affecting variable is set.
    ///
    /// GNU Emacs has no per-variable redisplay flag in the `set`/`setq`
    /// store path: `redisplay_window` re-reads every live display slot
    /// each cycle and the current-matrix diff repaints any change
    /// (`src/xdisp.c:20535-20566`). Neomacs adds an aggressive
    /// optimization GNU lacks — `redisplay_with_force` early-returns on
    /// an unchanged `RedisplaySignature`, which captures buffer/overlay/
    /// text-property ticks, point and window geometry but NOT the
    /// per-buffer display slots (`truncate-lines`, `tab-width`,
    /// `header-line-format`, `cursor-type`, …). So a bare
    /// `(setq truncate-lines t)` left the screen stale until the next
    /// keystroke bumped the signature (Finding 6 in the command-loop
    /// audit; the "Doom blank pane" class of bug).
    ///
    /// To stay faithful to GNU's *observable* behavior we mark redisplay
    /// dirty here — the analogue of GNU `bset_redisplay` /
    /// `windows_or_buffers_changed` — when the variable being set is in
    /// the curated display-affecting set
    /// ([`neovm_edit::buffer::buffer::variable_affects_display_by_sym_id`]).
    /// This is checked at the single variable-set chokepoint so the
    /// answer is identical for every write path (tree-walk interpreter,
    /// bytecode VM, `set-default`, custom). The curated set keeps us
    /// from over-triggering redisplay on ordinary non-display variables.
    ///
    /// `sym_id` is resolved through `defvaralias` first so an alias of a
    /// display variable (e.g. an obsolete alias) still nudges redisplay.
    #[doc(hidden)]
    pub fn mark_redisplay_dirty_if_display_var(&mut self, sym_id: SymId) {
        let resolved =
            builtins::resolve_variable_alias_id_in_obarray(&self.obarray, sym_id).unwrap_or(sym_id);
        self.mark_redisplay_dirty_if_display_var_resolved(resolved);
    }

    /// The same check for a caller that has already walked the alias chain.
    ///
    /// Resolving an alias is not free: it is a chunked symbol-slot load plus a
    /// redirect test, ~28 instructions, and it runs on every variable write.
    /// The store paths resolve the symbol before they decide where to put the
    /// value, then handed the *resolved* id to a function that resolved it a
    /// second time -- a walk whose answer is, by construction, its own
    /// argument.  Measured on the call microbenchmark, this happened twice per
    /// variable write: 805,733 resolutions for 400,312 writes.
    #[doc(hidden)]
    pub fn mark_redisplay_dirty_if_display_var_resolved(&mut self, resolved: SymId) {
        if neovm_edit::buffer::buffer::variable_affects_display_by_sym_id(resolved) {
            self.invalidate_display_var_fingerprint_memo();
            self.invalidate_redisplay();
            // GNU covers the three chrome formats with an
            // `add-variable-watcher` calling `set-buffer-redisplay`
            // (lisp/frame.el:3770-3785 -> src/xdisp.c:922-931). Notably,
            // `Fset_buffer_redisplay` unconditionally marks `current_buffer`
            // (`bset_update_mode_line (current_buffer)`) and ignores `where`
            // even on `setq-default` (attested GNU 31.1: `setq-default
            // header-line-format` from buffer A does not re-evaluate buffer B's
            // header-line on bare `(redisplay)` until `force-mode-line-update t`).
            if neovm_edit::buffer::buffer::variable_affects_chrome_by_sym_id(resolved)
                && let Some(buffer) = self.edit.buffers.current_buffer_id()
            {
                self.gnu_mark_buffer_chrome_cache(buffer);
            }
            // A display-affecting variable changed: the incremental fast paths
            // key on this counter so they re-lay instead of reusing rows shaped
            // under the old setting (the four buffer/face ticks do not move here).
            self.display_var_change_count = self.display_var_change_count.wrapping_add(1);
        }
    }

    /// Dynamic `let` bind/unwind/thread-switch counterpart of
    /// [`Self::mark_redisplay_dirty_if_display_var_resolved`].
    ///
    /// Bumps `display_var_change_count` as a dirty hint for every display
    /// variable, but calls `invalidate_redisplay()` only when the variable is
    /// not structurally covered by per-buffer [`DisplayVarFingerprint`] (the
    /// three chrome format variables and frame-level bar variables). Body
    /// display variables are detected inside `let` via `DisplayVarFingerprint`
    /// in `RedisplaySignature` and all four layout caches, while transient
    /// `let` queries that restore their prior value before `(redisplay)` avoid
    /// spurious frame/window invalidation.
    #[doc(hidden)]
    pub fn mark_display_var_let_transition_resolved(&mut self, resolved: SymId) {
        if neovm_edit::buffer::buffer::variable_affects_display_by_sym_id(resolved) {
            self.invalidate_display_var_fingerprint_memo();
            if neovm_edit::buffer::buffer::variable_invalidates_redisplay_on_let_by_sym_id(resolved)
            {
                self.invalidate_redisplay();
            }
            if neovm_edit::buffer::buffer::variable_affects_chrome_by_sym_id(resolved)
                && let Some(buffer) = self.edit.buffers.current_buffer_id()
            {
                self.gnu_mark_buffer_chrome_cache(buffer);
            }
            self.display_var_change_count = self.display_var_change_count.wrapping_add(1);
        }
    }

    /// Buffer-local counterpart of [`Self::mark_redisplay_dirty_if_display_var_resolved`].
    ///
    /// Under GNU redisplay scoping (`gnu_redisplay_hooks_enabled()`), writing or
    /// killing a buffer-local display variable in `buffer` (such as
    /// `font-lock-change-mode`'s `(setq-local char-property-alias-alist ...)`
    /// inside `kill-all-local-variables`, `lisp/font-core.el:174-183`) must
    /// invalidate layout/query/composition caches only for `buffer` via
    /// `mark_buffer_body_redisplay(buffer)` rather than bumping global
    /// `display_var_change_count`, which would invalidate unrelated windows'
    /// `RetainedWindowKey` and force them to re-evaluate their mode-lines.
    #[doc(hidden)]
    pub fn mark_buffer_redisplay_dirty_if_display_var_resolved(
        &mut self,
        buffer: BufferId,
        resolved: SymId,
    ) {
        if neovm_edit::buffer::buffer::variable_affects_display_by_sym_id(resolved) {
            if let Some(buf) = self.edit.buffers.get_mut(buffer) {
                buf.bump_display_var_write_epoch();
            }
            self.invalidate_redisplay();
            if neovm_edit::buffer::buffer::variable_affects_chrome_by_sym_id(resolved) {
                self.gnu_mark_buffer_chrome_cache(buffer);
            }
            if gnu_redisplay_hooks_enabled() {
                self.mark_buffer_body_redisplay(buffer);
            } else {
                self.display_var_change_count = self.display_var_change_count.wrapping_add(1);
            }
        }
    }

    #[doc(hidden)]
    pub fn redisplay_with_force(&mut self, force: bool) -> Result<(), Flow> {
        self.redisplay_with_force_flow(force).map(|_| ())
    }

    #[doc(hidden)]
    pub fn redisplay_with_force_legacy(&mut self, force: bool) -> Result<(), Flow> {
        if let Some(flow) = self.take_mode_line_display_flow() {
            return Err(flow);
        }
        // Mirrors GNU `redisplay_internal` (xdisp.c:17242-17245): bail out
        // when `inhibit-redisplay` is non-nil. `run_window_change_functions`
        // (window.c:4116) specbinds this to t so any nested redisplay
        // triggered by a window-change hook is a no-op. Without this check
        // a hook that indirectly calls `redisplay` infinitely recurses.
        if !self.input_wait_redisplay_allowed() {
            // Mirrors GNU `redisplay_internal` (xdisp.c:17375-17378): skip
            // redisplay on the initial frame while `redisplay-skip-initial-frame`
            // is non-nil (default t), without running `pre-redisplay-function`
            // or window-change hooks.
            return Ok(());
        }
        let inhibit_redisplay = self.builtin_var_value(CommandLoopSymbol::InhibitRedisplay.id());
        if inhibit_redisplay.as_ref().is_some_and(|v| v.is_truthy())
            && (!force
                || display_query_hooks::mode_line_flow_enabled()?
                || display_query_hooks::face_realization_enabled()?)
        {
            tracing::debug!(
                "redisplay inhibited by inhibit-redisplay={}",
                inhibit_redisplay.as_ref().unwrap()
            );
            return Ok(());
        }
        let guard = self.enter_legacy_redisplay_pass();
        let eval = &mut *guard.eval;
        let mut garbaged_frame_retries = 0usize;
        let mut end_of_pass_retries = 0usize;
        let mut retry_pass = false;
        let mut retry_all_windows = false;
        loop {
            let visible_frames_before = eval.visible_redisplay_frame_count();
            eval.sync_pending_resize_events();
            eval.do_pending_window_change(true);
            let cleared_garbaged = eval.take_garbaged_frames();
            let current_matrices_cleared = !cleared_garbaged.is_empty();
            eval.gnu_prune_dead_owners();
            // Sync window position caches from markers.  After text edits,
            // markers have auto-adjusted but the usize caches on Window::Leaf
            // may be stale.  Refresh them before redisplay reads positions.
            if let Some(buffer) = eval.edit.buffers.current_buffer() {
                let buf_id = buffer.id();
                crate::emacs_core::eval::data::window_markers::sync_all_frames_for_buffer(
                    &mut eval.frames,
                    buf_id,
                );
            }
            // GNU's selected-window point belongs to the selected window's buffer,
            // even when Lisp has temporarily made another buffer current.  Refresh
            // only the selected window cache from its own buffer; redisplay must
            // not realign `current-buffer` with the selected window here.
            if let Some(frame_id) = eval.frames.selected_frame().map(|frame| frame.id) {
                let mut buffers = neovm_edit::buffer::BufferManagerMut::new(&mut eval.edit.buffers);
                super::display_query_hooks::remember_selected_window_point(
                    &mut eval.frames,
                    &mut buffers,
                    frame_id,
                );
            }
            super::redisplay_hooks::prepare_pending_gui_glyph_matrices(eval);
            let sig_debug =
                tracing::enabled!(target: "neomacs::redisplay_sig", tracing::Level::DEBUG);
            let before_signature = if eval.last_redisplay_signature.is_some() || sig_debug {
                Some(eval.redisplay_signature())
            } else {
                None
            };
            // A pending exact echo-area resize (GNU `resize_echo_area_exactly`)
            // must still drive a redisplay even when the visible signature is
            // otherwise unchanged: the message text can be identical while the
            // mini-window is still grown from a previous longer message and needs
            // to shrink back to fit. Don't skip while the request is pending.
            if sig_debug && let Some(before_signature) = before_signature.as_ref() {
                let captured: Vec<String> = before_signature
                    .frame
                    .as_ref()
                    .map(|frame| {
                        frame
                            .windows
                            .iter()
                            .map(|window| match &window.buffer {
                                Some(buffer) => format!(
                                    "w{}:b{}:tick{}:chars{}:total{}",
                                    window.layout.id.0,
                                    buffer.layout.id.0,
                                    buffer.layout.modified_tick,
                                    buffer.layout.chars_modified_tick,
                                    buffer.layout.total_chars.get()
                                ),
                                None => format!(
                                    "w{}:b{}:NO-BUFFER-SIG",
                                    window.layout.id.0, window.layout.buffer_id.0
                                ),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                tracing::debug!(
                    target: "neomacs::redisplay_sig",
                    "signature windows=[{}] last_is_some={}",
                    captured.join(" "),
                    eval.last_redisplay_signature.is_some()
                );
            }
            if sig_debug
                && let Some(last) = eval.last_redisplay_signature.as_ref()
                && let Some(before_signature) = before_signature.as_ref()
                && *last != *before_signature
            {
                // P3.5 C0: which part of the visible state moved since the last
                // redisplay -- the question behind every redisplay that could
                // have been skipped and was not.
                tracing::debug!(
                    target: "neomacs::redisplay_sig",
                    moved = ?last.moved_fields(before_signature),
                    "signature moved"
                );
            }
            // GNU `prepare_menu_bars` (xdisp.c:14237-14262) runs
            // `pre-redisplay-function` on EVERY redisplay that is not inhibited,
            // before the window layout, so hooks on `pre-redisplay-functions`
            // (e.g. `global-hl-line-mode` with sticky-flag 'window, the region
            // overlay) can refresh their overlays before redisplay reads them.
            // It passes nil -- the selected window only -- when no window needs
            // redisplay, which is what an unchanged visible state means here, and
            // t otherwise (GNU's per-window list is not tracked). The skip check
            // then reads the state the hooks left.
            let unchanged = before_signature.is_some()
                && eval.last_redisplay_signature.as_ref() == before_signature.as_ref();
            let pre_all = !unchanged || current_matrices_cleared || retry_all_windows;
            eval.run_pre_redisplay_function(if pre_all { Value::T } else { Value::NIL });
            // GNU xdisp.c:17494-17499: snapshot `sw = XWINDOW (selected_window)`
            // AFTER `do_pending_window_change` and `prepare_menu_bars`.
            let selected_window_after_pre = eval.gnu_selected_window();
            let skip_when_forced = display_query_hooks::redisplay_idle_skip_enabled()?;
            if !retry_pass
                && !current_matrices_cleared
                && (!force || skip_when_forced)
                && !eval.echo_area_resize_exact_pending
                && !eval.has_pending_visible_window_redisplay_marks()
                && eval.last_redisplay_signature.is_some()
                && eval.last_redisplay_signature.as_ref() == Some(&eval.redisplay_signature())
                && !(force && eval.displayed_buffer_changes_unacknowledged())
            {
                // GNU xdisp.c:17761-17765: even on the idle fast-exit path,
                // check mid-pass garbaged frames, pending window changes,
                // visible frame count, and `selected_window != sw`.
                if eval.any_visible_frame_garbaged()
                    && garbaged_frame_retries < super::redisplay_hooks::MAX_GARBAGED_FRAME_RETRIES
                {
                    garbaged_frame_retries += 1;
                    retry_pass = true;
                    retry_all_windows = pre_all;
                    continue;
                }
                let visible_frames_changed =
                    eval.visible_redisplay_frame_count() != visible_frames_before;
                let pending_resize_applied = eval.sync_pending_resize_events_for_redisplay()
                    | eval.do_pending_window_change(true);
                let selected_window_changed =
                    eval.gnu_selected_window() != selected_window_after_pre;
                if (visible_frames_changed || pending_resize_applied || selected_window_changed)
                    && end_of_pass_retries < super::redisplay_hooks::MAX_END_OF_PASS_RETRIES
                {
                    end_of_pass_retries += 1;
                    retry_pass = true;
                    retry_all_windows = visible_frames_changed || pending_resize_applied;
                    continue;
                }
                tracing::debug!("redisplay skipped: visible state unchanged");
                return Ok(());
            }
            eval.resize_minibuffer_only_frames();
            // GNU `redisplay_internal` lifts labeled restrictions first
            // (`reset_outermost_restrictions`, src/xdisp.c:17415) and runs the
            // window change functions next (`run_window_change_functions`,
            // xdisp.c:17563), BEFORE any window is hscrolled or laid out
            // (`redisplay_windows`, then `hscroll_windows` at xdisp.c:17942).
            // A `window-size-change-functions` member therefore observes the
            // window as the previous redisplay left it: a fresh buffer in a
            // `truncate-lines` window with point past the right edge reads
            // `window-hscroll' 0 there, and the ttykey `truncate' scene recorded
            // exactly that from GNU while this path ran the hooks after layout
            // and read the auto-hscroll of 85 it had just computed. Same hook
            // pass per redisplay as before; only its position moved.
            let saved = eval.edit.buffers.reset_outermost_restrictions();
            let _ = crate::emacs_core::eval::lifecycle::run_redisplay_window_change_hooks(eval);
            // GNU `redisplay_internal` calls `hscroll_window_tree` (src/xdisp.c)
            // before laying out windows so each window's `hscroll` follows point;
            // for a truncated line whose point has moved off the right edge (the
            // `C-e` case, issue #140) this keeps the cursor visible. Updating
            // `Window::Leaf.hscroll` here makes both the layout render and
            // `(window-hscroll)` reflect the new value (no post-layout write-back).
            super::display_query_hooks::update_auto_hscroll(eval);
            let selected_frame_before_layout = eval.frames.selected_frame().map(|f| f.id);
            let pass_considered_all_windows = current_matrices_cleared
                || retry_all_windows
                || eval.last_redisplay_signature.is_none()
                || selected_frame_before_layout
                    .and_then(|sf| eval.frames.get(sf))
                    .is_some_and(|frame| {
                        frame.redisplay_requested
                            || eval.chrome_dirty.is_all_dirty_for(frame.selected_window)
                    });
            if !pass_considered_all_windows
                && let Some(sf) = selected_frame_before_layout
                && let Some(frame) = eval.frames.get_mut(sf)
            {
                frame.redisplay_requested = false;
            }
            let accepted_before = eval.redisplay_accepted_serial();
            let has_fn = eval.redisplay_fn.is_some();
            tracing::debug!("redisplay called (has_fn={})", has_fn);
            eval.gnu_redisplay_hooks.garbaged_retry_budget =
                super::redisplay_hooks::MAX_GARBAGED_FRAME_RETRIES
                    .saturating_sub(garbaged_frame_retries) as u8;
            if let Some(mut f) = eval.redisplay_fn.take() {
                neovm_edit::emacs_core::indent::invalidate_current_column();
                let outcome = eval.run_main_lisp_in_read_char(|ctx| f(ctx));
                eval.gnu_redisplay_hooks.garbaged_retry_budget = 0;
                if let Some(flow) = eval.take_mode_line_display_flow() {
                    eval.echo_area_resize_exact_pending = false;
                    eval.edit.buffers.restore_outermost_restrictions(saved);
                    eval.redisplay_fn = Some(f);
                    return Err(flow);
                }
                // Face realization also runs with the legacy hook policy. Its
                // callback flow belongs to this restored transaction boundary,
                // otherwise one failed lookup poisons subsequent redisplays.
                if display_query_hooks::face_realization_enabled()?
                    && let Some(flow) = eval.take_deferred_redisplay_layout_flow()
                {
                    eval.echo_area_resize_exact_pending = false;
                    eval.edit.buffers.restore_outermost_restrictions(saved);
                    eval.redisplay_fn = Some(f);
                    return Err(flow);
                }
                eval.edit.buffers.restore_outermost_restrictions(saved);
                eval.redisplay_fn = Some(f);
                if outcome != RedisplayOutcome::Painted {
                    // Nothing reached the screen (the display was busy in
                    // another owner's pass or query, or the pass aborted): no
                    // retry, and nothing is recorded, so the frame stays owed
                    // to the next redisplay (C4b-redisplay R4). The frames this
                    // pass un-garbaged were not painted either.
                    eval.restore_garbaged_frames(&cleared_garbaged);
                    return Ok(());
                }
            } else {
                eval.gnu_redisplay_hooks.garbaged_retry_budget = 0;
                eval.edit.buffers.restore_outermost_restrictions(saved);
            }
            // GNU xdisp.c:17971-17973: if a redisplayable frame became garbaged
            // during the pass, abort before acknowledging display / clearing
            // causes and retry from `retry:`.
            if eval.any_visible_frame_garbaged()
                && garbaged_frame_retries < super::redisplay_hooks::MAX_GARBAGED_FRAME_RETRIES
            {
                garbaged_frame_retries += 1;
                retry_pass = true;
                retry_all_windows = pre_all;
                continue;
            }
            // GNU xdisp.c:18054-18067: on the single-window fast path, if a
            // mid-pass hook (e.g. `redraw-frame`, `redraw-display`, or face
            // invalidation) raised `fset_redisplay(sf)`, upgrade to cause 50
            // (`windows_or_buffers_changed = 50`) and retry from `retry:`.
            let sf_redisplay_raised = !pass_considered_all_windows
                && selected_frame_before_layout
                    .and_then(|sf| eval.frames.get(sf))
                    .is_some_and(|frame| frame.redisplay_requested);
            if sf_redisplay_raised
                && end_of_pass_retries < super::redisplay_hooks::MAX_END_OF_PASS_RETRIES
            {
                if let Some(sf) = selected_frame_before_layout
                    && let Some(frame) = eval.frames.get_mut(sf)
                {
                    frame.redisplay_requested = false;
                }
                end_of_pass_retries += 1;
                retry_pass = true;
                retry_all_windows = true;
                continue;
            }
            // The layout pass inside `f` consumes any pending exact echo-area
            // resize (GNU `resize_echo_area_exactly`). Clear it now, once per
            // completed pass, so a later mid-command redisplay does not keep
            // shrinking a freshly grown message.
            eval.echo_area_resize_exact_pending = false;
            for id in eval.frames.frame_list() {
                if eval.frames.frame_redisplay_p(id)
                    && let Some(frame) = eval.frames.get_mut(id)
                {
                    frame.redisplay_requested = false;
                }
            }
            eval.clear_all_windows_obligation();
            if eval.redisplay_accepted_serial() == accepted_before {
                eval.clear_visible_window_redisplay_marks();
            }
            // The state this pass painted; recorded once per call, by the
            // pass that ends the loop (C4b-redisplay R4), so a retried pass
            // never records a frame a later pass repaints.
            let painted_signature = eval.redisplay_signature();
            // GNU xdisp.c:18158-18177: end-of-pass retry when visible frame
            // count changed (cause 52), a pending resize actually changed frame
            // bounds, or `selected_window` changed after `prepare_menu_bars`.
            let visible_frames_changed =
                eval.visible_redisplay_frame_count() != visible_frames_before;
            let pending_resize_applied = eval.sync_pending_resize_events_for_redisplay()
                | eval.do_pending_window_change(true);
            let selected_window_changed = eval.gnu_selected_window() != selected_window_after_pre;
            if (visible_frames_changed || pending_resize_applied || selected_window_changed)
                && end_of_pass_retries < super::redisplay_hooks::MAX_END_OF_PASS_RETRIES
            {
                end_of_pass_retries += 1;
                retry_pass = true;
                retry_all_windows = visible_frames_changed || pending_resize_applied;
                continue;
            }
            eval.record_redisplay_signature(painted_signature);
            return Ok(());
        }
    }

    /// Run `pre-redisplay-function` (the driver of the `pre-redisplay-functions`
    /// hook) just before laying out, mirroring GNU `prepare_menu_bars`
    /// (xdisp.c:14230-14246). Features such as `global-hl-line-mode`
    /// (`global-hl-line-sticky-flag` = 'window) and the region overlay register
    /// on `pre-redisplay-functions` and depend on this to refresh their overlays
    /// before redisplay reads them; without it hl-line never highlights the
    /// current line.
    ///
    /// `inhibit-redisplay` is bound to t (GNU's redisplay is already
    /// `redisplaying_p`, and `run_redisplay_window_change_hooks` does the same)
    /// so a nested redisplay triggered by a hook is a no-op; an error from the
    /// hook is demoted (GNU calls via `dsafe_calln`, and the lisp driver wraps
    /// each hook in `with-demoted-errors`).
    #[doc(hidden)]
    pub fn run_pre_redisplay_function(&mut self, windows: Value) {
        let Some(function) = self.builtin_var_value(CommandLoopSymbol::PreRedisplayFunction.id())
        else {
            return;
        };
        if function.is_nil() {
            return;
        }
        let specpdl_count = self.specpdl.len();
        if let Err(flow) = self.try_specbind_or_unwind_to(
            specpdl_count,
            CommandLoopSymbol::InhibitRedisplay.id(),
            Value::T,
        ) {
            tracing::debug!("pre-redisplay binding signalled (ignored): {flow:?}");
            return;
        }
        // GNU `src/xdisp.c:14258` invokes `pre-redisplay-function` via
        // `dsafe_calln (true, Vpre_redisplay_function, windows)` (`dsafe__call`
        // at `src/xdisp.c:3124-3126`), binding both `inhibit-redisplay` and
        // `inhibit-quit` so a pending `C-g` is never consumed and swallowed.
        if let Err(flow) = self.try_specbind_or_unwind_to(
            specpdl_count,
            CommandLoopSymbol::InhibitQuit.id(),
            Value::T,
        ) {
            tracing::debug!("pre-redisplay inhibit-quit binding signalled (ignored): {flow:?}");
            return;
        }
        // GNU passes the list of windows being redisplayed: `t` makes
        // `redisplay--pre-redisplay-functions` iterate every live window, nil
        // runs the hooks for the selected window only.
        let result = self.funcall_general(function, vec![windows]);
        let result = self.unbind_to_with_result(specpdl_count, result);
        if let Err(flow) = result {
            tracing::debug!("pre-redisplay-function signalled (ignored): {flow:?}");
        }
    }

    #[doc(hidden)]
    pub fn resize_minibuffer_only_frames(&mut self) {
        if !self
            .builtin_var_value(CommandLoopSymbol::ResizeMiniFrames.id())
            .is_some_and(|value| value.is_truthy())
        {
            return;
        }
        let frames: Vec<Value> = self
            .frames
            .frame_list()
            .into_iter()
            .filter_map(|frame_id| {
                self.frames.get(frame_id).and_then(|frame| {
                    (frame.visibility.is_visible()
                        && frame.minibuffer_window == Some(frame.root_window().id()))
                    .then_some(Value::make_frame(frame_id.0))
                })
            })
            .collect();
        for frame in frames {
            // GNU's fixed `Qwindow_resize_mini_frame` command symbol.
            static WINDOW_RESIZE_MINI_FRAME: WellKnown = WellKnown::WindowResizeMiniFrame;
            let _ = self.safe_funcall(Value::symbol(&WINDOW_RESIZE_MINI_FRAME), vec![frame]);
        }
    }

    /// Whether a buffer the selected frame shows changed since redisplay last
    /// acknowledged it (the layout's `reset_unchanged_region`, GNU's
    /// `mark_window_display_accurate`).
    ///
    /// The skip signature is taken when a redisplay ENDS, after the window
    /// change hooks; a change made after the layout's acknowledgement (by
    /// those hooks, say) is then part of the signature and yet was never laid
    /// out. GNU's next redisplay sees such a buffer as modified since its
    /// display and redisplays it, so a forced redisplay must not skip it: the
    /// change would otherwise reach the next edit frame as damage outside the
    /// edited line (the mode-line `:eval` oracle's `typenofl` case, where GNU
    /// keeps the mode line and the skipped redisplay made neomacs evaluate it).
    #[doc(hidden)]
    pub fn displayed_buffer_changes_unacknowledged(&self) -> bool {
        let Some(frame) = self.frames.selected_frame() else {
            return false;
        };
        let mut window_ids = frame.window_list();
        if let Some(minibuffer_window) = frame.minibuffer_window {
            window_ids.push(minibuffer_window);
        }
        window_ids.into_iter().any(|window_id| {
            frame
                .find_window(window_id)
                .and_then(|window| window.buffer_id())
                .and_then(|buffer_id| self.edit.buffers.get(buffer_id))
                .is_some_and(|buffer| buffer.changed_char_range().is_some())
        })
    }

    /// Plain viewport facts used to attribute a diagnostic scroll response.
    /// Point/chrome changes alone do not count as scrolling.
    pub fn input_latency_viewport(
        &self,
        frame_id: u64,
    ) -> Vec<neomacs_display_protocol::input_latency::ScrollViewport> {
        let Some(frame) = self
            .frames
            .get(neovm_value::display_vocab::FrameId(frame_id))
        else {
            return Vec::new();
        };
        frame
            .window_list()
            .into_iter()
            .filter_map(|window| {
                let layout = frame.window_layout_inputs(window)?;
                Some(neomacs_display_protocol::input_latency::ScrollViewport {
                    window: window.0,
                    buffer: layout.buffer_id.0,
                    start: layout.window_start.to_one_based_usize(),
                    hscroll: layout.hscroll,
                    vscroll: layout.vscroll,
                })
            })
            .collect()
    }

    fn redisplay_frame_signature(
        &self,
        frame: &crate::emacs_core::eval::data::window_state::Frame,
    ) -> RedisplayFrameSignature {
        let mut window_ids = frame.window_list();
        if let Some(minibuffer_window) = frame.minibuffer_window {
            window_ids.push(minibuffer_window);
        }
        let mut windows = Vec::with_capacity(window_ids.len());
        for window_id in window_ids {
            let Some(window) = frame.find_window(window_id) else {
                continue;
            };
            let Some(state) = window.redisplay_state() else {
                continue;
            };
            let Some(layout) = frame.window_layout_inputs(window_id) else {
                continue;
            };
            windows.push(RedisplayWindowSignature {
                layout,
                window_end: state.window_end,
                old_point: state.old_point,
                window_display_table: self.window_skip_display_table_fingerprint_for_value(
                    window_id,
                    state.buffer_id,
                    window.display().map(|display| display.display_table),
                ),
                buffer: self.redisplay_buffer_signature_for_window(window_id, state.buffer_id),
            });
        }
        RedisplayFrameSignature {
            layout: frame.layout_inputs(),
            selected_window: frame.selected_window.0,
            window_state_change: frame.window_state_change,
            windows,
        }
    }

    #[doc(hidden)]
    pub fn redisplay_signature(&self) -> RedisplaySignature {
        let _memo_guard = self.enter_display_var_fingerprint_memo();
        let selected_frame_id = self.frames.selected_frame().map(|frame| frame.id);
        let selected_frame = selected_frame_id.map(|id| id.0);
        let selected_window = self
            .frames
            .selected_frame()
            .map(|frame| frame.selected_window.0);
        let frame = self
            .frames
            .selected_frame()
            .map(|frame| self.redisplay_frame_signature(frame));
        let mut other_visible_frames = Vec::new();
        if self.frames.frames.len() > 1 {
            for frame_id in self.frames.frame_list() {
                if Some(frame_id) == selected_frame_id {
                    continue;
                }
                if !self.frames.frame_redisplay_p(frame_id) {
                    continue;
                }
                if let Some(other) = self.frames.get(frame_id) {
                    other_visible_frames.push(self.redisplay_frame_signature(other));
                }
            }
        }
        RedisplaySignature {
            fontset_generation: super::display_query_hooks::fontset_generation(),
            compositor_scrolling_enabled: selected_window.is_some_and(|window| {
                crate::emacs_core::eval::hooks_proof::display::compositor_scrolling_enabled(
                    self,
                    neovm_edit::emacs_core::display_metrics::WindowId(window),
                )
            }),
            // Bindings and hooks may change without moving text or point.
            // Republish permission so the renderer cannot keep a stale grant.
            compositor_pixel_scroll: selected_window.is_some_and(|window| {
                crate::emacs_core::eval::hooks_proof::display::permits_compositor_pixel_scroll(
                    self,
                    neovm_edit::emacs_core::display_metrics::WindowId(window),
                )
            }),
            input_checkpoint: self.input_progress.checkpoint(),
            selected_frame,
            selected_window,
            current_buffer: self.edit.buffers.current_buffer_id().map(|id| id.0),
            current_message: self.current_message.clone(),
            has_active_minibuffer_window: self.active_minibuffer_window.is_some(),
            active_minibuffer_window: self.active_minibuffer_window.map_or(0, |id| id.0),
            minibuffer_selected_window: self.minibuffer_selected_window.map(|id| id.0),
            face_change_count: self.face_change_count,
            redisplay_generation: self.redisplay_generation,
            frame,
            other_visible_frames: if other_visible_frames.is_empty() {
                None
            } else {
                Some(Box::new(other_visible_frames))
            },
        }
    }

    #[doc(hidden)]
    pub fn redisplay_buffer_signature(
        &self,
        id: neovm_edit::buffer::BufferId,
    ) -> Option<RedisplayBufferSignature> {
        self.redisplay_buffer_signature_for_window(
            neovm_edit::emacs_core::display_metrics::WindowId(0),
            id,
        )
    }

    fn redisplay_buffer_signature_for_window(
        &self,
        window_id: neovm_edit::emacs_core::display_metrics::WindowId,
        id: neovm_edit::buffer::BufferId,
    ) -> Option<RedisplayBufferSignature> {
        let buffer = self.edit.buffers.get(id)?;
        Some(RedisplayBufferSignature {
            layout: crate::emacs_core::eval::hooks_proof::display::redisplay_buffer_layout_inputs(
                self, id,
            )?,
            display_vars: self.buffer_skip_display_var_fingerprint(window_id, id),
            save_modified_tick: buffer.save_modified_tick(),
            autosave_modified_tick: buffer.autosave_modified_tick(),
            point: buffer.point_char_pos(),
            point_emacs_byte: buffer.point_emacs_byte_pos(),
            last_window_start: buffer.last_window_start(),
            last_selected_window: buffer.last_selected_window().map(|id| id.0),
        })
    }

    /// Perform a full mark-and-sweep garbage collection.
    #[tracing::instrument(level = "debug", skip(self))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn gc_collect(&mut self) {
        self.gc_collect_exact();
    }

    /// Perform a full mark-and-sweep garbage collection using only explicit
    /// roots. Always runs to completion synchronously (force-completes any
    /// in-flight incremental mark), matching GNU `garbage-collect` semantics.
    ///
    /// A finalizer can `throw` to a live Lisp catch; that flow must reach the
    /// catch. Callers that can propagate use [`Self::gc_collect_exact_flow`].
    /// This infallible form is the test/staging seam: it has no live catch to
    /// route to, so it refuses to lose a flow silently in debug builds.
    ///
    /// `&mut self` is the collection capability only for borrows taken from
    /// this Context. Payload accessors still return `&'static` until Phase 1,
    /// so a Rust local can keep an object this call frees. Rooting is precise
    /// and does not scan the Rust stack.
    #[tracing::instrument(level = "debug", skip(self))]
    pub fn gc_collect_exact(&mut self) {
        if let Err(flow) = self.gc_collect_exact_flow() {
            debug_assert!(false, "gc_collect_exact lost a finalizer flow: {flow:?}");
        }
    }

    /// [`Self::gc_collect_exact`] with the finalizer flow propagated.
    #[doc(hidden)]
    pub fn gc_collect_exact_flow(&mut self) -> Result<(), Flow> {
        self.profiler_gc_start();
        let result = self.gc_collect_from_current_roots_impl_flow(true);
        self.profiler_gc_finish();
        result
    }

    /// Safe-point GC entry. Uses concurrent marking after the heap's
    /// bootstrap cycle (and, for dump heaps, once the pdump is blackened);
    /// the first cycle runs a stop-the-world collection.
    ///
    /// Exact-GC stress mode always collects synchronously to completion: its
    /// purpose is a deterministic missing-root shakeout at every
    /// allocation-bearing safe point, which an asynchronous concurrent cycle
    /// would both defer and de-randomize.
    ///
    /// The test seam counterpart of [`Self::gc_collect_from_current_roots_flow`].
    #[doc(hidden)]
    pub fn gc_collect_from_current_roots(&mut self) {
        if let Err(flow) = self.gc_collect_from_current_roots_flow() {
            debug_assert!(
                false,
                "gc_collect_from_current_roots lost a finalizer flow: {flow:?}"
            );
        }
    }

    /// Safe-point GC entry with the finalizer flow propagated. A finalizer's
    /// `throw` to a live catch unwinds through the safe point (GNU
    /// `internal_condition_case_1` catches signals only), so every evaluator
    /// caller that can carry an `Err(Flow)` must use this form.
    #[doc(hidden)]
    pub fn gc_collect_from_current_roots_flow(&mut self) -> Result<(), Flow> {
        self.profiler_gc_start();
        let result = self.gc_collect_from_current_roots_impl_flow(false);
        self.profiler_gc_finish();
        result
    }

    /// Drive a collection from the current roots.
    ///
    /// `force_complete` (explicit `garbage-collect`) runs synchronously to a
    /// full sweep. Otherwise, on partitioned cycles with incremental marking
    /// enabled, marking is sliced across safe points: each call advances one
    /// bounded slice and only the slice that drains the gray queue runs mark
    /// termination + sweep. The first cycle and non-incremental builds take the
    /// stop-the-world path.
    #[doc(hidden)]
    pub fn gc_collect_from_current_roots_impl(&mut self, force_complete: bool) {
        if let Err(flow) = self.gc_collect_from_current_roots_impl_flow(force_complete) {
            debug_assert!(
                false,
                "gc_collect_from_current_roots_impl lost a finalizer flow: {flow:?}"
            );
        }
    }

    /// [`Self::gc_collect_from_current_roots_impl`] with the finalizer flow
    /// propagated.
    #[doc(hidden)]
    pub fn gc_collect_from_current_roots_impl_flow(
        &mut self,
        force_complete: bool,
    ) -> Result<(), Flow> {
        neovm_value::tagged::mutate::assert_no_heap_mut_closure();
        // Collection also compacts undo state, materializes thread buffer
        // objects and publishes GC statistics. Those operations can allocate
        // or consult semantic TLS, so activate the collecting Context before
        // any of them runs. Keep the usual already-active safe point cheap.
        if !neovm_value::tagged::gc::tagged_heap_is_current(&self.tagged_heap) {
            self.setup_thread_locals();
        }
        // A6 publication discipline: collecting while run_loop's operand-stack
        // cursor holds an unpublished length would mark a stale bc_buf prefix.
        #[cfg(debug_assertions)]
        crate::emacs_core::bytecode::vm::debug_assert_no_live_stack_cursor();
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("a collection");
        // L6.7b b4.4: inside an open parallel era, route every Baton-thread GC
        // through `ActiveWorldSeat::exit` -> `Control::collect_era_interval` ->
        // `ParkedWorldSeat::enter`, strictly BEFORE setting `gc_driver_active`
        // (Q2: the keeper is the GC driver, and `enter` requires
        // `!self.gc_driver_active` to recycle its parked `RootBatchLease`).
        if self.green_seat_holds_era_turn() {
            // GNU `garbage_collect` (`src/alloc.c:5779ff`): an inhibited
            // collection inside an era interval must return early without
            // ending the interval or taking a keeper stop.
            if self.gc_inhibit_depth > 0 {
                return Ok(());
            }
            return self.gc_collect_era_interval(force_complete);
        }
        if let Some(inhibit_base) = self.active_serial_collect_inhibit_base() {
            if !force_complete || self.gc_inhibit_depth > inhibit_base {
                return Ok(());
            }
            return self.gc_collect_serial_turn();
        }
        if self.in_active_serial_turn() {
            // Unbridged SerialTurn (`LiveSerial::with_world` / raw
            // `SerialTurn::with_world`): unconditionally inhibit direct
            // TaggedHeap STW collection even under `NEOVM_HASH_TEST_PARITY=off`
            // or direct `gc_collect_exact` calls (L6.7c (a) + F3).
            return Ok(());
        }
        // Inline set/restore, NOT a Drop guard (see the `gc_driver_active`
        // field doc): the body is infallible, so the trailing restore runs on
        // every normal exit (including the body's early `return`s), while a
        // panic escaping the body leaves the flag set for the module-boundary
        // containment probe to see. Save/restore (not set/clear) so a nested
        // collection — e.g. `(garbage-collect)` reached from a finalizer —
        // cannot clear the OUTER driver extent's flag on its way out.
        let prev = self.gc_driver_active;
        self.gc_driver_active = true;
        let result = self.gc_collect_from_current_roots_body(force_complete);
        self.gc_driver_active = prev;
        result
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn gc_collect_from_current_roots_body(&mut self, force_complete: bool) -> Result<(), Flow> {
        crate::emacs_core::jit::parallel::assert_not_in_nmjit_leaf_call(
            "gc_collect_from_current_roots_body",
        );
        // GNU `garbage_collect' shortens every live buffer's undo list before
        // it marks anything: "Don't keep undo information around forever. Do
        // this early on, so it is no problem if the user quits."
        // (src/alloc.c:5796-5800). This is the only place undo lists are
        // truncated -- `undo-boundary' does not do it.
        //
        // GNU compacts once per `garbage_collect' call. This collector slices
        // one collection across several safe points, so compact only when a
        // new cycle is about to start: an in-flight mark or sweep is the
        // continuation of a collection whose compaction already ran.
        if force_complete
            || match self.tagged_heap.mark_phase() {
                MarkPhase::Idle => true,
                MarkPhase::ConcurrentRunning
                | MarkPhase::StoppedMarking
                | MarkPhase::PublishingSweep
                | MarkPhase::Sweeping => false,
            }
        {
            neovm_edit::emacs_core::undo::compact_buffers_for_gc(self);
        }
        let start = std::time::Instant::now();
        // These two are the caches keyed on a raw heap address -- the address
        // of a lexical environment's head cons -- so a swept and recycled cons
        // could otherwise be read back as a different environment.  Nothing
        // else needs clearing here: the named-call and form-head caches key on
        // a symbol id and a function epoch, and what they hold is reachable
        // from the symbol's function cell, so it cannot be swept while the
        // entry is still valid.  Do not add an epoch-keyed cache to this list.
        //
        // Gating these on a sweep having actually run was tried and measured
        // NEUTRAL (2026-09-10): mx-tab -0.06%, org-editing +0.01%,
        // magit +0.02%, and rust-lsp-typing's median -0.35% inside its own
        // 6.6% bimodal spread.  The 32 stores are not worth the invalidation
        // risk of a narrower rule.
        self.lexenv_assq_cache.clear();
        self.lexenv_special_cache.clear();
        // Per-slice sweep budget in cons blocks (each ~4096 cells); the slice
        // reclaims proportionally more non-cons objects internally.
        const INCREMENTAL_SWEEP_BUDGET: usize = 8;
        let heap_ptr: *mut neovm_value::tagged::gc::TaggedHeap =
            self.tagged_heap.heap_root().as_ptr();
        // True only when a whole mark+sweep cycle finishes in this call, gating
        // the once-per-collection bookkeeping below.
        let cycle_completed;
        // SAFETY: `heap_ptr` is `self`'s live `TaggedHeap` held under `&mut self`.
        // Root enumeration only reads Context state while seeding the collector
        // via the raw heap pointer, which aliases `self.tagged_heap`.
        // `StoppedWorldProof` is minted ONLY inside the narrow branches below
        // where no concurrent marker is running (never across
        // `MarkPhase::ConcurrentRunning` or `start_concurrent_mark`).
        unsafe {
            if force_complete {
                // Explicit GC: drive any in-flight cycle to completion, then run
                // a fresh full stop-the-world collection of the current state
                // (GNU `garbage-collect` semantics).
                match (*heap_ptr).mark_phase() {
                    MarkPhase::Idle => {}
                    MarkPhase::ConcurrentRunning | MarkPhase::StoppedMarking => {
                        // Joining is idempotent. Both running and explicitly
                        // joined workers leave a mark to terminate and promote.
                        self.terminate_concurrent_mark(heap_ptr);
                        // SAFETY: `terminate_concurrent_mark` just joined the
                        // concurrent marker; `&mut self` holds exclusive
                        // stopped-world ownership for draining the sweep.
                        neovm_value::tagged::gc::StoppedWorldProof::with_stopped_world(
                            &mut *heap_ptr,
                            |heap, stopped| {
                                heap.finish_incremental_sweep_now(stopped);
                            },
                        );
                    }
                    MarkPhase::Sweeping => {
                        // SAFETY: `MarkPhase::Sweeping` has no running marker
                        // and `&mut self` holds exclusive stopped-world access.
                        neovm_value::tagged::gc::StoppedWorldProof::with_stopped_world(
                            &mut *heap_ptr,
                            |heap, stopped| {
                                heap.finish_incremental_sweep_now(stopped);
                            },
                        );
                    }
                    MarkPhase::PublishingSweep => {
                        debug_assert!(
                            false,
                            "a collection driver cannot reenter sweep publication"
                        );
                        return Ok(());
                    }
                }
                // #776: the drain above finalized any in-flight automatic
                // cycle, so apply its retired-process batch before this
                // explicit collection takes a fresh one.
                // SAFETY: `heap_ptr` is `self`'s live `TaggedHeap` held exclusively during this GC cycle.
                self.finish_automatic_retired_process_cycle(heap_ptr);
                // Keep any drained split cycle's reserved `gc-elapsed` float in
                // `GcCycleTimeBank` (rooted via `seed_internal_runtime_roots`
                // across `begin_stw_collection` / `complete_collection`), just
                // like its banked `cycle_elapsed`: draining an unfinished split
                // cycle and running the explicit collection increments `gcs-done`
                // once, so reusing the reserved slot preserves the GNU 1:1
                // invariant (`GC floats charged == gcs-done delta`).
                // Pin frame objects named by bare ids (queued input, the last
                // event frame, mouse position) before this collection can
                // reclaim a deleted frame. The pins are ordinary roots.
                self.retained_frame_pins = self.command_loop.keyboard.retained_frame_pins();
                // Arm killed-buffer ephemerons before begin_stw_collection
                // seeds the buffer registry as an internal root.
                let (ephemerons, killed_buffers) = self.edit.buffers.take_killed_buffers_for_gc();
                (*heap_ptr).arm_killed_buffer_ephemerons(ephemerons);
                // Arm process ephemerons before begin_stw_collection seeds the
                // process registry as an internal root.
                // A full collection decides every retired record, so it
                // arms all of them and settles every owed forced major.
                let (ephemerons, retired_processes) =
                    self.processes.take_retired_processes_for_gc(true);
                (*heap_ptr).arm_retired_process_ephemerons(ephemerons);
                // Arm deleted-frame and deleted-window ephemerons before
                // begin_stw_collection seeds the frame and window registries as
                // internal roots. Materialized windows of deleted frames are
                // armed as ephemerons too: reaching a window marks its owning
                // frame (`w->frame`), reaching a dead frame marks its
                // materialized `selected_window`, and dropping both reclaims
                // both registries.
                // Provenance roots, not pointers from a reborrow: a
                // reference-derived pointer is invalidated by the next
                // borrow of that view inside seeding. `frames` is the view's
                // stored root. `processes` is the WorldSlot cell. `buffers`
                // is the inline field (`addr_of_mut!` does not borrow it);
                // BufferManager is not behind a WorldView, and moving it
                // would shift Context. Drop and commit dereference these
                // only after this function's borrows of the managers end.
                let frames_ptr = self.frames.provenance_root().as_ptr();
                let processes_ptr = self.processes.cell().as_ptr();
                let buffers_ptr = std::ptr::addr_of_mut!(self.edit.buffers);
                let deleted_frames_arm = self.frames.take_deleted_frames_for_gc(
                    |id| (*heap_ptr).registered_frame_value(id),
                    |id| (*heap_ptr).registered_window_value(id),
                );
                (*heap_ptr).arm_deleted_frame_ephemerons(deleted_frames_arm.frame_ephemerons);
                (*heap_ptr).arm_deleted_window_ephemerons(deleted_frames_arm.window_ephemerons);
                let mut ephemeron_guard = ExplicitEphemeronGcGuard {
                    frames: frames_ptr,
                    processes: processes_ptr,
                    buffers: buffers_ptr,
                    heap: heap_ptr,
                    taken_frames: deleted_frames_arm.taken,
                    taken_processes: retired_processes,
                    taken_buffers: killed_buffers,
                    committed: false,
                };
                // Inside the armed window: the maps are armed and the taken
                // records live in the guard. A panic here, or in the
                // collection below, runs the guard's Drop.
                #[cfg(test)]
                panic_if_armed_window_test_requested();
                // Disarms a concurrent first cycle drained above, so this
                // cycle traces the whole image before it promotes (see
                // `begin_stw_collection`).
                // SAFETY: any prior cycle was drained above (`MarkPhase::Idle`),
                // no concurrent marker is running, and `&mut self` holds the
                // exclusive stop-the-world extent across mark+sweep.
                neovm_value::tagged::gc::StoppedWorldProof::with_stopped_world(
                    &mut *heap_ptr,
                    |heap, stopped| {
                        heap.begin_stw_collection(stopped);
                        self.seed_registered_mutator_roots_world_stopped(&raw mut *heap);
                        heap.complete_collection(stopped);
                    },
                );
                // Take every reclaimed-id list before commit. Commit uses
                // the manager pointers; this heap use does not overlap that.
                let reclaimed_frames = (*heap_ptr).take_reclaimed_frame_ids();
                let reclaimed_windows = (*heap_ptr).take_reclaimed_window_ids();
                let reclaimed_processes = (*heap_ptr).take_reclaimed_process_ids();
                let reclaimed_buffers = (*heap_ptr).take_reclaimed_buffer_ids();
                ephemeron_guard.commit(
                    reclaimed_frames,
                    reclaimed_windows,
                    reclaimed_processes,
                    reclaimed_buffers,
                    |id| (*heap_ptr).registered_window_value(id).is_some(),
                );
                cycle_completed = true;
            } else {
                match (*heap_ptr).mark_phase() {
                    MarkPhase::Sweeping => {
                        // Phase 3: drain the deferred sweep started at mark termination.
                        //
                        // A sweep that allocation has outrun -- the NEXT cycle is
                        // already due -- finishes now, as the concurrent mark's cap
                        // does. Slices come one per safe point, and a loop whose safe
                        // points are sparse can cons faster than they reclaim: the next
                        // cycle cannot start until this one drains, so each cycle began
                        // with more garbage, swept longer, and set a higher threshold
                        // from the consing its own sweep let through. elb pidigits'
                        // threshold climbed 18 MB -> 311 MB over 14 cycles at a flat
                        // ~10 MB live, and the benchmark peaked at 3 GB resident (GNU,
                        // which sweeps synchronously, 495 MB). The cap is the threshold
                        // itself, not a multiple: at 4x (the mark's) a threshold that
                        // counts half the consing since the last cycle could still
                        // double every cycle.
                        let overdue = (*heap_ptr).bytes_since_gc() > (*heap_ptr).gc_threshold();
                        // SAFETY: `MarkPhase::Sweeping` has no running marker
                        // and `&mut self` holds exclusive stopped-world access
                        // for this sweep slice.
                        let drained =
                            neovm_value::tagged::gc::StoppedWorldProof::with_stopped_world(
                                &mut *heap_ptr,
                                |heap, stopped| {
                                    if overdue {
                                        heap.finish_incremental_sweep_now(stopped);
                                        true
                                    } else {
                                        heap.incremental_sweep_slice(
                                            stopped,
                                            INCREMENTAL_SWEEP_BUDGET,
                                        )
                                    }
                                },
                            );
                        if drained {
                            cycle_completed = true; // sweep drained -> cycle done
                        } else {
                            return Ok(self.bank_gc_cycle_time(start)); // more sweep to do; defer bookkeeping
                        }
                    }
                    MarkPhase::ConcurrentRunning => {
                        // Phase 5: the background GC thread is marking while we run. If it
                        // has drained, run the (short) stop-the-world termination; else
                        // return immediately and keep mutating — this is the pause win.
                        // A hard cap forces termination if allocation outruns marking.
                        let cap = (*heap_ptr).gc_threshold().saturating_mul(4);
                        let must_finish = (*heap_ptr).bytes_since_gc() > cap;
                        let mark_done = (*heap_ptr).concurrent_mark_done();
                        // A tentative done flag is sufficient to stop now. The
                        // stopped-world admission folds every owner's bounded partial;
                        // publishing it and waiting another poll only grows the window.
                        if mark_done || must_finish {
                            if must_finish && !mark_done {
                                // Cap-forced: the GC thread had NOT drained — the
                                // residual mark now runs synchronously in the
                                // termination below. Record it so the pacing
                                // instrumentation escalates its lead and the trace
                                // attributes the pause.
                                (*heap_ptr).note_must_finish();
                            }
                            self.terminate_concurrent_mark(heap_ptr);
                            return Ok(self.bank_gc_cycle_time(start)); // sweep deferred; cycle not done yet
                        }
                        return Ok(self.bank_gc_cycle_time(start)); // GC thread still marking; mutator continues
                    }
                    MarkPhase::StoppedMarking => {
                        // A joined worker or dropped unpublished capture can leave a
                        // major's residual mark. Minor admission requires quiescence;
                        // finish that cycle with the complete current root set first.
                        match (*heap_ptr).drain_to_quiescent(|heap| {
                            self.seed_registered_mutator_roots_world_stopped(heap);
                        }) {
                            Ok(quiescent) => drop(quiescent),
                            Err(error) => {
                                // Preserve the unfinished cycle on failed recovery.
                                tracing::warn!(target: "neovm::gc", %error, "residual major recovery pending");
                                return Ok(self.bank_gc_cycle_time(start));
                            }
                        }
                        cycle_completed = true;
                    }
                    MarkPhase::PublishingSweep => {
                        debug_assert!(
                            false,
                            "a collection driver cannot reenter sweep publication"
                        );
                        return Ok(());
                    }
                    MarkPhase::Idle => {
                        // #776: settle the previous cycle before deciding this
                        // one; an abandoned batch is restored here.
                        // SAFETY: `heap_ptr` is `self`'s live `TaggedHeap` held exclusively during this GC cycle.
                        self.finish_automatic_retired_process_cycle(heap_ptr);
                        // A retired process record is decided by a major: a
                        // generational minor treats a promoted object as black
                        // and would keep the dead process's fields until a
                        // major becomes due, while GNU frees them in the next
                        // collection. A record that still owes its deciding
                        // major forces this cycle to be one (concurrent when
                        // admitted, synchronous STW otherwise); the major is
                        // armed with every record and settles the debt, so at
                        // most one major is forced per retirement batch.
                        let stress_cycle = self.gc_stress;
                        let minor_due = (*heap_ptr).should_run_minor(
                            self.gc_runtime_settings_cache.memory_full.is_full(),
                            stress_cycle,
                        );
                        let force_major = self.processes.has_pending_forced_retired_process();
                        let minor = minor_due && !force_major;
                        // A major (forced or naturally due) arms every record;
                        // a minor arms none and keeps decided records in the
                        // ordinary root walk, as before #776.
                        // SAFETY: `heap_ptr` is `self`'s live `TaggedHeap` held exclusively during this GC cycle.
                        self.begin_automatic_retired_process_cycle(heap_ptr, !minor);
                        if stress_cycle {
                            // A fresh automatic stress cycle is synchronous. Choose its
                            // generation before advancing the next-cycle stride; an
                            // explicit full collection and every continuation took the
                            // earlier branches and never advance this counter here.
                            (*heap_ptr).note_generation_stress_cycle_started();
                            // SAFETY: `MarkPhase::Idle` has no concurrent
                            // marker running and `&mut self` holds exclusive
                            // stopped-world ownership for this synchronous cycle.
                            neovm_value::tagged::gc::StoppedWorldProof::with_stopped_world(
                                &mut *heap_ptr,
                                |heap, stopped| {
                                    if minor {
                                        heap.begin_minor_collection(stopped).expect(
                                            "scheduler drained the preceding mark and sweep before minor admission",
                                        );
                                        self.seed_registered_mutator_roots_world_stopped(
                                            &raw mut *heap,
                                        );
                                        heap.complete_minor_collection(stopped);
                                        heap.finish_incremental_sweep_now(stopped);
                                    } else {
                                        heap.begin_stw_collection(stopped);
                                        self.seed_registered_mutator_roots_world_stopped(
                                            &raw mut *heap,
                                        );
                                        heap.complete_collection(stopped);
                                    }
                                },
                            );
                            cycle_completed = true;
                        } else if minor {
                            // Minor marking stops every registered mutator and visits
                            // their roots. Promotion completes before mutating resumes;
                            // the existing sweep continuation records cycle completion.
                            // SAFETY: `MarkPhase::Idle` has no concurrent
                            // marker running and `&mut self` holds exclusive
                            // stopped-world ownership for this minor cycle.
                            neovm_value::tagged::gc::StoppedWorldProof::with_stopped_world(
                                &mut *heap_ptr,
                                |heap, stopped| {
                                    heap.begin_minor_collection(stopped).expect(
                                        "scheduler drained the preceding mark and sweep before minor admission",
                                    );
                                    self.seed_registered_mutator_roots_world_stopped(
                                        &raw mut *heap,
                                    );
                                    heap.complete_minor_collection(stopped);
                                },
                            );
                            // The minor's termination ran the reclaim; this
                            // branch returns without the completion block.
                            // SAFETY: `heap_ptr` is `self`'s live `TaggedHeap` held exclusively during this GC cycle.
                            self.finish_automatic_retired_process_cycle(heap_ptr);
                            self.reserve_gc_elapsed_float_if_needed(heap_ptr);
                            return Ok(self.bank_gc_cycle_time(start));
                        } else {
                            let concurrent_kind = if (*heap_ptr).should_run_concurrent() {
                                Some(ConcurrentCycleKind::Threshold)
                            } else if (*heap_ptr).is_partition_first_cycle() {
                                Some(ConcurrentCycleKind::FirstPartition)
                            } else {
                                None
                            };
                            if let Some(kind) = concurrent_kind {
                                match self.start_concurrent_mark(heap_ptr, kind) {
                                    Ok(()) => {
                                        self.reserve_gc_elapsed_float_if_needed(heap_ptr);
                                        return Ok(self.bank_gc_cycle_time(start));
                                    }
                                    Err(neovm_value::tagged::gc::ConcurrentMarkAdmissionError::Excluded(_)) => {
                                        // Held facade roots choose exact synchronous GC.
                                    }
                                    Err(neovm_value::tagged::gc::ConcurrentMarkAdmissionError::ForeignHeap {
                                        ..
                                    }) => {
                                        // An exchanged heap cannot use this owner's old
                                        // census. Keep the incomplete cycle for explicit
                                        // owner recovery rather than tracing foreign roots.
                                        // No cycle started, so restore the batch we took.
                                        // SAFETY: `heap_ptr` is `self`'s live `TaggedHeap` held exclusively during this GC cycle.
                                        self.finish_automatic_retired_process_cycle(heap_ptr);
                                        return Ok(self.bank_gc_cycle_time(start));
                                    }
                                    Err(
                                        neovm_value::tagged::gc::ConcurrentMarkAdmissionError::CollectorBusy
                                        | neovm_value::tagged::gc::ConcurrentMarkAdmissionError::NotStarted,
                                    ) => {
                                        // A dropped or rejected capture keeps its gray work;
                                        // the synchronous recovery below must finish it.
                                    }
                                }
                            }
                            match (*heap_ptr).mark_phase() {
                                MarkPhase::StoppedMarking => {
                                    // SAFETY: this current owner's closed GC-driver extent
                                    // excludes heap/obarray/TLS writers and callbacks. The
                                    // complete owner census reseeds every external root before
                                    // the unlaunched cycle drains marking and sweep.
                                    let recovery_cycle =
                                        (*heap_ptr).gc_collections().saturating_add(1);
                                    let drain = (*heap_ptr).drain_to_quiescent(|heap| {
                                        self.seed_registered_mutator_roots_world_stopped(heap);
                                    });
                                    match drain {
                                        Ok(quiescent) => drop(quiescent),
                                        Err(error) => {
                                            // Preserve incomplete storage and work for explicit
                                            // retry; do not start or account another collection.
                                            tracing::debug!(
                                                target: "neovm::gc",
                                                kind = GcTraceKind::SynchronousRecoveryPending.as_str(),
                                                cycle = recovery_cycle,
                                                error = %error,
                                                "NEOVM_GC synchronous recovery pending: {error}"
                                            );
                                            return Ok(self.bank_gc_cycle_time(start));
                                        }
                                    }
                                }
                                MarkPhase::Idle => {
                                    // No concurrent state has been armed on exclusion rejection.
                                    // SAFETY: `MarkPhase::Idle` confirms no
                                    // concurrent marker was launched and `&mut self`
                                    // holds exclusive stopped-world ownership.
                                    neovm_value::tagged::gc::StoppedWorldProof::with_stopped_world(
                                        &mut *heap_ptr,
                                        |heap, stopped| {
                                            heap.begin_stw_collection(stopped);
                                            self.seed_registered_mutator_roots_world_stopped(
                                                &raw mut *heap,
                                            );
                                            heap.complete_collection(stopped);
                                        },
                                    );
                                }
                                MarkPhase::ConcurrentRunning
                                | MarkPhase::PublishingSweep
                                | MarkPhase::Sweeping => {
                                    debug_assert!(
                                        false,
                                        "failed mark admission must leave idle or stopped marking"
                                    );
                                    return Ok(());
                                }
                            }
                            cycle_completed = true;
                        }
                    }
                }
            }
        }
        if cycle_completed {
            // #776: this call finished the automatic cycle (synchronous STW,
            // stress cycle, or the last deferred-sweep slice of a concurrent
            // cycle), so apply the retired-process batch it owned.
            // SAFETY: `heap_ptr` is `self`'s live `TaggedHeap` held exclusively during this GC cycle.
            unsafe { self.finish_automatic_retired_process_cycle(heap_ptr) };
        }
        if !cycle_completed {
            return Ok(self.bank_gc_cycle_time(start));
        }
        // First partition cycle (concurrent bootstrap): with the sweep now
        // drained, promote survivors + blacken the image + build the initial
        // remembered set. No-op for every other cycle (including the STW
        // paths, which promote inside `complete_collection`).
        // SAFETY: `cycle_completed` means the mark joined and the sweep
        // drained above; this driver is the heap's only writer and no
        // callback or safepoint runs inside the closure.
        unsafe {
            neovm_value::tagged::gc::StoppedWorldProof::with_stopped_world(
                &mut *heap_ptr,
                |heap, stopped| heap.finish_first_partition_cycle(stopped),
            );
        }
        self.gc_pending = false;
        self.gc_count += 1;
        // The whole collection, not only this last call. Earlier calls, from
        // this Context or another that shares the heap, banked their time on
        // the heap. This take publishes that sum once.
        self.publish_completed_cycle(start.elapsed());
        self.sync_gc_threshold_from_runtime_settings();
        // E3.2: a stopped sweep recorded user-ptr/module-function/SQLite
        // payloads instead of running native code under AllStopped. GNU runs
        // those finalizers inside the sweep, so drain them here, before any
        // doomed Lisp finalizer or `post-gc-hook` can run and before control
        // returns to Lisp from this collection.
        self.tagged_heap.drain_pending_native_destroys();
        // Destroy the GPU objects of shader-surface handles this cycle swept.
        // Every completed collection funnels through this block (explicit
        // `garbage-collect` and the safe-point paths above), so this is the
        // single drain point for `TaggedHeap::pending_surface_destroys`.
        self.drain_pending_surface_destroys();
        self.drain_pending_video_destroys();
        // GNU `garbage_collect` runs the doomed finalizers before
        // `post-gc-hook`.  A collection that completes while the cconv memo
        // observes a Lisp run leaves both to the end of that run.
        if !self.cconv_memo_defers_gc_hooks() {
            // A finalizer `throw` to a live catch unwinds out of the whole
            // collection here, so `post-gc-hook` does not run (GNU
            // alloc.c:5960-5989).
            self.run_doomed_finalizers()?;
            self.run_post_gc_hook();
        }
        if self.gc_stress {
            // GNU resets `consing_until_gc` before running post-gc-hook and
            // runs the hook with GC inhibited.  Keep Neomacs' exact-GC stress
            // mode from treating hook bookkeeping allocation as a fresh
            // allocation-bearing safe point.
            self.tagged_heap.reset_bytes_since_gc();
        }
        Ok(())
    }

    /// Shared post-collection bookkeeping for a keeper-driven stopped major
    /// collection (used by L6.7b b4.4 `gc_collect_era_interval` and planned
    /// L6.7c (c) `gc_collect_serial_turn`). Syncs `gc_count` / `gcs-done` from
    /// the keeper's authoritative `report.cycle` (`heap.gc_collections()`) so
    /// a newly attached Context or autonomous keeper collection never causes
    /// `gcs-done` to lag the shared heap, with no second local scan.
    #[cold]
    #[inline(never)]
    pub(crate) fn finish_keeper_collection(
        &mut self,
        report: &neovm_value::tagged::gc::CollectionReport,
        start: std::time::Instant,
    ) -> Result<(), Flow> {
        debug_assert!(report.major, "keeper collection runs a major cycle");
        self.gc_pending = false;
        self.gc_count = report.cycle as u64;
        self.publish_completed_cycle(start.elapsed());
        self.sync_gc_threshold_from_runtime_settings();
        self.tagged_heap.drain_pending_native_destroys();
        self.drain_pending_surface_destroys();
        self.drain_pending_video_destroys();
        if !self.cconv_memo_defers_gc_hooks() {
            self.run_doomed_finalizers()?;
            self.run_post_gc_hook();
        }
        if self.gc_stress {
            self.tagged_heap.reset_bytes_since_gc();
        }
        Ok(())
    }

    /// Bank the time of a collector call that leaves its cycle unfinished.
    ///
    /// The bank is the heap's, so every Context of this heap adds to one
    /// sum. The call that completes the cycle publishes that sum once.
    fn bank_gc_cycle_time(&mut self, start: std::time::Instant) {
        self.tagged_heap.bank_cycle_elapsed(start.elapsed());
    }

    /// Re-snapshot the armed retired-process fields from the manager before a
    /// concurrent mark's termination. Armed records stay in
    /// `deleted_processes` and are skipped by the ordinary root trace, so a
    /// field written while Lisp ran during the mark is only reachable through
    /// this refresh.
    ///
    /// # Safety
    /// `heap` must point to this `Context`'s live [`TaggedHeap`] while the
    /// caller holds the exclusive GC-driver extent.
    unsafe fn refresh_armed_retired_process_fields(
        &self,
        heap: *mut neovm_value::tagged::gc::TaggedHeap,
    ) {
        let Some(ids) = self.automatic_retired_processes.as_ref() else {
            return;
        };
        for id in ids {
            if let Some(fields) = self.processes.retired_process_fields(*id) {
                // SAFETY: HEAP is this Context's tagged heap root and the
                // caller holds the exclusive GC-driver extent.
                unsafe { (*heap).refresh_retired_process_ephemeron(*id, fields) };
            }
        }
    }

    /// #776: take the manager's retired-process records and arm them as
    /// ephemerons for the automatic cycle that is about to seed its roots.
    ///
    /// The explicit `garbage-collect` path does the same inside its stack
    /// guard. An automatic cycle may span several safe-point driver calls
    /// (concurrent mark, deferred sweep), so the taken batch lives on the
    /// Context until [`Self::finish_automatic_retired_process_cycle`] applies
    /// the completed cycle's result. The caller settles a stale batch from an
    /// abandoned cycle first, so records are never lost or armed twice.
    ///
    /// # Safety
    /// `heap` must point to this `Context`'s live [`TaggedHeap`] while the
    /// caller holds the exclusive GC-driver extent.
    unsafe fn begin_automatic_retired_process_cycle(
        &mut self,
        heap: *mut neovm_value::tagged::gc::TaggedHeap,
        arm_all: bool,
    ) {
        let (ephemerons, taken) = self.processes.take_retired_processes_for_gc(arm_all);
        if taken.is_empty() {
            return;
        }
        // SAFETY: HEAP is this Context's tagged heap root and the caller holds
        // the exclusive GC-driver extent; the taken batch keeps every record
        // alive outside the manager.
        unsafe { (*heap).arm_retired_process_ephemerons(ephemerons) };
        // SAFETY: same exclusive extent as the arm above.
        self.processes
            .note_armed_retired_generation(unsafe { (*heap).gc_collections() });
        self.automatic_retired_processes = Some(taken);
    }

    /// Apply the completed automatic cycle: reclaimed ids leave the manager,
    /// every reached record returns, and the armed maps are cleared.
    ///
    /// Also called before a new automatic cycle takes a batch, which restores
    /// an abandoned cycle's records and disarms its maps.
    ///
    /// # Safety
    /// `heap` must point to this `Context`'s live [`TaggedHeap`] while the
    /// caller holds the exclusive GC-driver extent and no collection borrow is active.
    unsafe fn finish_automatic_retired_process_cycle(
        &mut self,
        heap: *mut neovm_value::tagged::gc::TaggedHeap,
    ) {
        let Some(taken) = self.automatic_retired_processes.take() else {
            return;
        };
        // SAFETY: same exclusive extent as the begin helper. The collection
        // borrow has finished in every call site: each runs at a safe-point
        // boundary, and the explicit driver's force-complete drain has joined
        // its worker before taking a fresh batch.
        let generation = self.processes.armed_retired_generation();
        self.processes.clear_armed_retired_generation();
        // SAFETY: same exclusive extent as above.
        let reclaimed = unsafe { (*heap).take_reclaimed_process_ids() };
        // A completed cycle settles the taken records. An abandoned one (no
        // collection completed since the arm) restores them and puts their
        // forced-major debt back, so the next automatic cycle must force the
        // deciding major again.
        // SAFETY: same exclusive extent as above.
        let completed = generation.is_none_or(|armed| unsafe { (*heap).gc_collections() } > armed);
        if completed {
            self.processes
                .restore_reached_retired_processes(taken, reclaimed);
        } else {
            debug_assert!(
                reclaimed.is_empty(),
                "an abandoned cycle must not have reclaimed a record"
            );
            self.processes.abandon_armed_retired_processes(&taken);
        }
        // An abandoned cycle can leave the armed map behind even though it
        // reclaimed nothing; clear all three explicit maps (this path arms
        // only retired processes).
        unsafe { (*heap).abandon_explicit_ephemerons() };
    }

    /// Reserve an unexposed `FloatObj` for `gc-elapsed` when a split cycle
    /// begins while `gc-elapsed` is a float (matching GNU `src/alloc.c:5968`),
    /// so its `memory-use-counts` float charge lands at cycle start rather than
    /// at an asynchronous completion safepoint later.
    ///
    /// # Safety
    /// `heap_ptr` must point to this `Context`'s live [`TaggedHeap`] while the
    /// caller holds exclusive GC-driver access.
    unsafe fn reserve_gc_elapsed_float_if_needed(
        &self,
        heap_ptr: *mut neovm_value::tagged::gc::TaggedHeap,
    ) {
        if self
            .builtin_var_value(gc_elapsed_symbol())
            .is_some_and(|value| value.is_float())
        {
            // SAFETY: caller holds exclusive GC-driver access to `heap_ptr`.
            unsafe { (*heap_ptr).reserve_gc_elapsed_float() };
        }
    }

    /// Publish the heap's bank plus this call, then leave the bank at zero.
    pub(crate) fn publish_completed_cycle(&mut self, this_call: std::time::Duration) {
        let elapsed = self.tagged_heap.take_cycle_elapsed() + this_call;
        self.update_gc_runtime_stats(elapsed);
    }

    /// Seed every evaluator/context root into the collector's gray queue and
    /// install the per-buffer marker-chain head slots used by sweep. Does NOT
    /// clear marks, so it is safe to call both at incremental start and again
    /// at mark termination (re-snapshotting roots).
    ///
    /// Returns the per-group cost/volume breakdown of this seed (diagnostics
    /// only — seeding order and content are unchanged). Groups are the
    /// `trace_roots` sections, the per-side-table thread-local collects, the
    /// thread-local seed loop (`tl_seed`), and the marker-chain-head install
    /// (`marker_heads`, whose count is the live-buffer count).
    ///
    /// Safety: caller holds exclusive `&mut self`; `heap_ptr` aliases
    /// `self.tagged_heap`. Root enumeration only reads Context state.
    #[doc(hidden)]
    pub unsafe fn seed_all_context_roots(
        &mut self,
        heap_ptr: *mut neovm_value::tagged::gc::TaggedHeap,
    ) -> neovm_value::tagged::gc::RootSeedBreakdown {
        use std::cell::{Cell, RefCell};
        let seed_t0 = std::time::Instant::now();
        // Per-group recorder shared by the two `trace_roots` closures via
        // interior mutability (both need it: the boundary closure closes the
        // running group, the visit closure counts values).
        let groups: RefCell<Vec<neovm_value::tagged::gc::RootGroup>> =
            RefCell::new(Vec::with_capacity(32));
        let cur_name: Cell<Option<&'static str>> = Cell::new(None);
        let cur_t0: Cell<std::time::Instant> = Cell::new(seed_t0);
        let cur_count: Cell<usize> = Cell::new(0);
        let close_group = || {
            if let Some(name) = cur_name.get() {
                groups.borrow_mut().push((
                    name,
                    cur_t0.get().elapsed().as_micros() as u64,
                    cur_count.get(),
                ));
            }
        };
        #[cfg(debug_assertions)]
        let mut root_index = 0usize;
        // Share the count with the group recorder, but capture the stable heap
        // pointer by value so each root does not reload it through a reference.
        let root_count = &cur_count;
        // SAFETY: this function runs only in the stopped seeding window. The
        // independent loan drops (including on unwind) before returning.
        let mut thread_local_roots = unsafe { (*heap_ptr).root_seed_scratch() };
        let heap_identity = unsafe { (*heap_ptr).tagged_heap_identity() };
        self.trace_roots_reusing(
            heap_identity,
            |roots| {
                // SAFETY: borrow only from the live collector loan, and end
                // this read before the root visitor writes through heap_ptr.
                neovm_value::tagged::transport::collect_shared_root_gc_roots(
                    unsafe { &*heap_ptr },
                    roots,
                );
            },
            &mut |name| {
                close_group();
                cur_name.set(Some(name));
                cur_count.set(0);
                cur_t0.set(std::time::Instant::now());
            },
            &mut move |root| {
                root_count.set(root_count.get() + 1);
                #[cfg(debug_assertions)]
                {
                    let origin = format!("context-root#{root_index}");
                    root_index += 1;
                    unsafe {
                        (*heap_ptr).seed_root_with_origin(root, &origin);
                    }
                }
                #[cfg(not(debug_assertions))]
                {
                    unsafe {
                        (*heap_ptr).seed_root(root);
                    }
                }
            },
            thread_local_roots.roots(),
        );
        close_group();
        let mut groups = groups.into_inner();
        // A JIT leaf may keep addresses inside the obarray it was compiled
        // against; drop the cache before its roots are walked if this
        // Context's obarray is not that one (P1.4 §3.6).
        #[cfg(feature = "jit")]
        if let Err(refused) =
            crate::emacs_core::jit::cache::sync_cache_to_obarray(self.obarray.generation())
        {
            tracing::debug!(
                depth = refused.depth,
                "obarray sync refused a jit grace receipt"
            );
        }
        // Exact GC can finish an older sweep after activation. Read the epoch
        // here, before any TLS cache reconstructs Values from address keys.
        let collection_epoch = unsafe { (*heap_ptr).gc_collections() };
        // STW begin does not arm mark_in_progress. This call certifies actual
        // seeding, independently of that flag; snapshots never certify it.
        debug_assert!(!unsafe { (*heap_ptr).sweep_in_progress() });
        let mut tl_seed_us = 0;
        let mut tl_seed_count = 0;
        for_each_thread_local_root_source(
            heap_identity,
            collection_epoch,
            neovm_value::tagged::gc::CacheRootScan::Collection,
            |origin, collect| {
                let roots = thread_local_roots.roots();
                debug_assert!(roots.is_empty());
                let collect_t0 = std::time::Instant::now();
                collect(roots);
                groups.push((origin, collect_t0.elapsed().as_micros() as u64, roots.len()));
                let seed_t0 = std::time::Instant::now();
                tl_seed_count += roots.len();
                for root in roots.drain(..) {
                    // SAFETY: same stopped collector loan as the Context walk.
                    unsafe {
                        (*heap_ptr).seed_root_with_origin(root, origin);
                    }
                }
                tl_seed_us += seed_t0.elapsed().as_micros() as u64;
            },
        );
        drop(thread_local_roots);
        groups.push(("tl_seed", tl_seed_us, tl_seed_count));
        // Install per-buffer marker-chain head slots so `unchain_dead_markers`
        // can splice unmarked markers out of every live chain before sweep.
        // Mirrors GNU `sweep_buffer → unchain_dead_markers` (alloc.c).
        let heads_t0 = std::time::Instant::now();
        // Safety: stop-the-world GC — no concurrent borrows of the buffer
        // storage exist (the pre-refactor body relied on the enclosing
        // `unsafe fn` for this same call).
        let chain_heads = unsafe { self.edit.buffers.collect_marker_chain_head_slots() };
        let heads_count = chain_heads.len();
        unsafe {
            (*heap_ptr).set_marker_chain_head_slots(chain_heads);
        }
        groups.push((
            "marker_heads",
            heads_t0.elapsed().as_micros() as u64,
            heads_count,
        ));
        neovm_value::tagged::gc::RootSeedBreakdown {
            total_us: seed_t0.elapsed().as_micros() as u64,
            groups,
        }
    }

    /// Start a non-blocking concurrent mark (Phase 5): clear marks + seed the
    /// complete root snapshot into the gray queue, then hand it to the GC thread.
    /// Returns immediately — the mutator runs while the GC thread marks conses.
    ///
    /// The whole handshake and each phase are timed into `HandshakeStats`
    /// (clear/runtime/remembered are recorded heap-side by `concurrent_begin`;
    /// conssnap/vecsnap/jobasm by `launch_concurrent_mark`) and printed under
    /// `NEOVM_GC_TRACE=1`. Size probes are refreshed AFTER the pause is
    /// stamped so probe collection never inflates the measured pause.
    ///
    /// # Safety
    /// As `seed_all_context_roots`: the current owner exclusively admits the
    /// matching heap, Obarray and TLS writers without Lisp or allocation
    /// safepoints through capture and launch. Rejection precedes blackening.
    #[doc(hidden)]
    unsafe fn start_concurrent_mark(
        &mut self,
        heap_ptr: *mut neovm_value::tagged::gc::TaggedHeap,
        kind: ConcurrentCycleKind,
    ) -> Result<(), neovm_value::tagged::gc::ConcurrentMarkAdmissionError> {
        let start_t0 = std::time::Instant::now();
        let (obsnap_us, roots_breakdown, ob_slots, ob_chunks);
        // SAFETY: heap_ptr is this Context's owned heap, exclusively admitted
        // to the start handshake. No Lisp callback or allocation safepoint
        // runs during capture, seeding or publication of the marker job.
        unsafe {
            let mut permit = (*heap_ptr).permit_concurrent_mark()?;
            match kind {
                ConcurrentCycleKind::Threshold => {}
                ConcurrentCycleKind::FirstPartition => permit.arm_first_cycle(),
            }
            let mut capture = permit.begin();
            // Renew the designator from the exclusive capture loan, rather
            // than reusing the pointer that preceded that mutable reborrow.
            let heap_ptr = capture.heap_mut() as *mut neovm_value::tagged::gc::TaggedHeap;
            // CONCURRENT OBARRAY SCAN (Stage 1b). Capture the obarray chunk snapshot
            // at THIS world-stopped point — the same instant the cons snapshot is
            // taken (inside `launch_concurrent_mark`) and the roots are seeded — so
            // `n_slots`/`n_chunks` reflect the start-of-cycle obarray. The heap can't
            // reach the Context-side obarray, so we build it here and stage it on the
            // heap for the launch to move into the job. The symbol-cell skip guard,
            // scoped to just the seed, keeps the start seed from also pushing the
            // symbol cells the GC thread now owns (the BLV pool + non-obarray roots
            // still seed normally).
            let obsnap_t0 = std::time::Instant::now();
            // SAFETY: start runs on the sole heap/obarray writer without Lisp
            // callbacks. SATB, retirement and seqlock writes govern the cycle;
            // explicit finish or abandonment retains the reader's storage.
            let world = neovm_value::tagged::gc::scan_contract::SingleMutatorWorld::from_heap(
                &mut *heap_ptr,
            );
            let snap = self.obarray.scan_snapshot(&world);
            obsnap_us = obsnap_t0.elapsed().as_micros() as u64;
            ob_slots = snap.n_slots();
            ob_chunks = snap.n_chunks();
            (*heap_ptr).set_pending_obarray_scan(snap);
            {
                let _skip = neovm_value::symbol::ObarraySymbolCellSkipGuard::new();
                roots_breakdown = self.seed_registered_mutator_roots_world_stopped(heap_ptr);
            }
            capture.launch()?;
        }
        let total_us = start_t0.elapsed().as_micros() as u64;
        // Pause is stamped; stats bookkeeping + probes below are off-pause.
        let pace_lead = self.tagged_heap.pace_probe();
        let pace_bytes = self.tagged_heap.bytes_since_gc();
        let pace_thr = self.tagged_heap.gc_threshold();
        #[cfg(feature = "jit")]
        let (jit_entries, jit_slots) = crate::emacs_core::jit::cache::compiled_cache_probe();
        #[cfg(not(feature = "jit"))]
        let (jit_entries, jit_slots) = (0usize, 0usize);
        let bc_depth = self.bc_buf.len();
        let specpdl_depth = self.specpdl.len();
        // SAFETY: the capture loan ended at launch; this current owner's
        // original heap designator is again valid for exclusive statistics.
        let cycle = self.tagged_heap.gc_collections().saturating_add(1);
        let hs = unsafe { (*heap_ptr).handshake_stats_mut() };
        hs.last_start_obsnap_us = obsnap_us;
        hs.last_start_roots = roots_breakdown;
        hs.last_start_total_us = total_us;
        hs.max_start_total_us = hs.max_start_total_us.max(total_us);
        hs.probe_obarray_slots = ob_slots;
        hs.probe_obarray_chunks = ob_chunks;
        hs.probe_bc_buf_depth = bc_depth;
        hs.probe_specpdl_depth = specpdl_depth;
        hs.probe_jit_compiled_entries = jit_entries;
        hs.probe_jit_reloc_slots = jit_slots;
        hs.probe_buffer_count = hs
            .last_start_roots
            .groups
            .iter()
            .find(|(name, _, _)| *name == "marker_heads")
            .map(|&(_, _, count)| count)
            .unwrap_or(0);
        if tracing::event_enabled!(target: "neovm::gc", tracing::Level::DEBUG, kind, cycle) {
            let groups = hs.last_start_roots.format_nonzero();
            let probes = hs.format_probes();
            tracing::debug!(
                target: "neovm::gc",
                kind = GcTraceKind::ConcurrentStart.as_str(),
                cycle,
                total_us,
                pace_bytes,
                pace_threshold = pace_thr,
                pace_lead,
                clear_us = hs.last_start_clear_us,
                clear_cons_us = hs.last_start_clear_cons_us,
                clear_noncons_us = hs.last_start_clear_noncons_us,
                clear_mapped_us = hs.last_start_clear_mapped_us,
                runtime_us = hs.last_start_runtime_us,
                runtime_roots = hs.last_start_runtime_roots,
                remembered_us = hs.last_start_remembered_us,
                remembered_roots = hs.last_start_remembered_roots,
                obsnap_us,
                roots_us = hs.last_start_roots.total_us,
                conssnap_us = hs.last_start_conssnap_us,
                vecsnap_us = hs.last_start_vecsnap_us,
                jobasm_us = hs.last_start_jobasm_us,
                groups = %groups,
                probes = %probes,
                "NEOVM_GC concurrent_start {total_us}us \
                 pace[bytes={pace_bytes} thr={pace_thr} lead={pace_lead}] \
                 [clear={}us[cons={} noncons={} \
                 mapped={}] runtime={}us({}) \
                 remembered={}us({}) obsnap={obsnap_us}us roots={}us conssnap={}us \
                 vecsnap={}us jobasm={}us groups[{}] probes[{}]]",
                hs.last_start_clear_us,
                hs.last_start_clear_cons_us,
                hs.last_start_clear_noncons_us,
                hs.last_start_clear_mapped_us,
                hs.last_start_runtime_us,
                hs.last_start_runtime_roots,
                hs.last_start_remembered_us,
                hs.last_start_remembered_roots,
                hs.last_start_roots.total_us,
                hs.last_start_conssnap_us,
                hs.last_start_vecsnap_us,
                hs.last_start_jobasm_us,
                groups,
                probes,
            );
        }
        Ok(())
    }

    /// Terminate a concurrent mark stop-the-world: stop the GC thread and reclaim
    /// the heap, re-snapshot the COMPLETE root set (covering root->white edges the
    /// barrier cannot observe), drain the residual marking (deferred non-cons +
    /// SATB + roots) to a fixpoint, then start the deferred sweep. The expensive
    /// cons-spine traversal already happened concurrently; this pause finishes the
    /// veclike/string traces and any roots that appeared during the window.
    ///
    /// Safety: as `seed_all_context_roots`.
    /// Every phase of the pre-drain `roots=` lump is timed into
    /// `HandshakeStats` (join/fold heap-side; runtime+remembered by
    /// `reseed_runtime_and_remembered_roots`; the context re-seed per group;
    /// the Stage 1b new-symbol residual here) along with the post-drain
    /// finalizer/weak/unchain passes (heap-side, in `incremental_finish`).
    /// Probes are refreshed after the pause is stamped.
    #[doc(hidden)]
    pub unsafe fn terminate_concurrent_mark(
        &mut self,
        heap_ptr: *mut neovm_value::tagged::gc::TaggedHeap,
    ) {
        // Lisp ran while the concurrent mark was in flight and may have
        // changed a reached process's sentinel/filter/plist. Re-snapshot the
        // armed fields now, before the termination's ephemeron fixpoint
        // decides them against this cycle's marks.
        // SAFETY: `heap_ptr` is `self`'s live `TaggedHeap` held exclusively during this GC cycle.
        unsafe { self.refresh_armed_retired_process_fields(heap_ptr) };
        let term_t0 = std::time::Instant::now();
        let (roots_us, drain_us);
        let (ctxroots_breakdown, newsyms_us);
        let mut newsyms_roots = 0usize;
        unsafe {
            // Reclaim exclusive heap ownership: stop the GC thread and fold its
            // residual SATB + deferred work back into the gray queue.
            (*heap_ptr).join_concurrent_mark();
            (*heap_ptr).reseed_runtime_and_remembered_roots();
            {
                // Stage 1a: the symbol-cell SATB barrier retained every
                // value/function/plist overwrite during the mark window, so this
                // TERMINATION re-seed skips the ~450k-symbol obarray walk (the
                // dominant root pause). The guard still seeds the BLV-pool residual
                // + every non-obarray Context root, and restores full-scan on drop
                // so the start seed + STW full-collection seeds are unaffected.
                let _skip = neovm_value::symbol::ObarraySymbolCellSkipGuard::new();
                ctxroots_breakdown = self.seed_registered_mutator_roots_world_stopped(heap_ptr);
            }
            // Stage 1b CONCURRENT OBARRAY SCAN termination residual: the GC thread's
            // scan covered only the symbol cells present at the start snapshot (slots
            // [0, start_slots)). Symbols interned MID-CYCLE live in slots
            // >= start_slots and were never scanned, and the symbol-cell SATB barrier
            // only retains OVERWRITES of pre-existing heap values (it does not seed a
            // brand-new symbol's initial val/function/plist). So at this STW point,
            // bounded-re-seed exactly the new range. Chosen over the "seed the FULL
            // obarray un-skipped" fallback: it preserves the Stage 1a win (no full
            // ~450k-symbol walk) while staying correct. `None` only if no start
            // snapshot was captured, in which case the residual is skipped.
            let newsyms_t0 = std::time::Instant::now();
            if let Some(start_slots) = (*heap_ptr).take_concurrent_obarray_start_slots() {
                self.obarray
                    .trace_new_symbol_cells(start_slots, &mut |root| {
                        newsyms_roots += 1;
                        #[cfg(debug_assertions)]
                        {
                            (*heap_ptr).seed_root_with_origin(root, "stage1b-new-symbol");
                        }
                        #[cfg(not(debug_assertions))]
                        {
                            (*heap_ptr).seed_root(root);
                        }
                    });
            }
            newsyms_us = newsyms_t0.elapsed().as_micros() as u64;
            roots_us = term_t0.elapsed().as_micros();
            let bytes_before = (*heap_ptr).live_bytes();
            let pause_t0 = std::time::Instant::now();
            (*heap_ptr).incremental_drain_all();
            drain_us = pause_t0.elapsed().as_micros();
            // SAFETY: `join_concurrent_mark` above joined the background
            // marker; SATB and residual gray work are drained. This serial
            // driver is the heap's only writer: no TLS-aliased writer,
            // callback or safepoint runs inside the closure.
            neovm_value::tagged::gc::StoppedWorldProof::with_stopped_world(
                &mut *heap_ptr,
                |heap, stopped| {
                    heap.incremental_finish(stopped, bytes_before, pause_t0);
                },
            );
        }
        // Pause work done; stats bookkeeping + probes below are off-pause.
        #[cfg(feature = "jit")]
        let (jit_entries, jit_slots) = crate::emacs_core::jit::cache::compiled_cache_probe();
        #[cfg(not(feature = "jit"))]
        let (jit_entries, jit_slots) = (0usize, 0usize);
        let bc_depth = self.bc_buf.len();
        let specpdl_depth = self.specpdl.len();
        let ob_slots = self.obarray.current_slot_len();
        let hs = unsafe { (*heap_ptr).handshake_stats_mut() };
        hs.last_term_ctxroots = ctxroots_breakdown;
        hs.last_term_newsyms_us = newsyms_us;
        hs.last_term_newsyms_roots = newsyms_roots;
        hs.last_term_roots_total_us = roots_us as u64;
        hs.max_term_roots_total_us = hs.max_term_roots_total_us.max(roots_us as u64);
        hs.probe_bc_buf_depth = bc_depth;
        hs.probe_specpdl_depth = specpdl_depth;
        hs.probe_obarray_slots = ob_slots;
        hs.probe_jit_compiled_entries = jit_entries;
        hs.probe_jit_reloc_slots = jit_slots;
        hs.probe_buffer_count = hs
            .last_term_ctxroots
            .groups
            .iter()
            .find(|(name, _, _)| *name == "marker_heads")
            .map(|&(_, _, count)| count)
            .unwrap_or(0);
        if tracing::event_enabled!(target: "neovm::gc", tracing::Level::DEBUG, kind, cycle) {
            let cycle = self.tagged_heap.gc_collections().saturating_add(1);
            let stats = self.tagged_heap.sweep_stats();
            let (leaf_claimed, hash_claimed) = self.tagged_heap.last_concurrent_claim_counts();
            let hs = self.tagged_heap.handshake_stats();
            let total_us = term_t0.elapsed().as_micros();
            let groups = hs.last_term_ctxroots.format_nonzero();
            let probes = hs.format_probes();
            tracing::debug!(
                target: "neovm::gc",
                kind = GcTraceKind::ConcurrentTermination.as_str(),
                cycle,
                total_us,
                roots_us,
                drain_us,
                fold_us = stats.last_termination_fold_us,
                deferred = stats.last_termination_deferred,
                satb = stats.last_termination_satb,
                partial_words = stats.last_termination_partial_words,
                str_claimed = stats.last_concurrent_str_claimed,
                f_claimed = stats.last_concurrent_float_claimed,
                sub_dropped = stats.last_concurrent_subr_dropped,
                v_claimed = stats.last_concurrent_vec_claimed,
                bc_claimed = stats.last_concurrent_bc_claimed,
                leaf_claimed,
                ht_claimed = hash_claimed,
                kinds = %stats.last_termination_kinds,
                join_us = hs.last_term_join_us,
                runtime_us = hs.last_term_runtime_us,
                runtime_roots = hs.last_term_runtime_roots,
                remembered_us = hs.last_term_remembered_us,
                remembered_roots = hs.last_term_remembered_roots,
                ctxroots_us = hs.last_term_ctxroots.total_us,
                newsyms_us,
                newsyms_roots,
                finalizer_us = hs.last_term_finalizer_us,
                weak_us = hs.last_term_weak_us,
                unchain_us = hs.last_term_unchain_us,
                groups = %groups,
                probes = %probes,
                "NEOVM_GC concurrent_termination {}us [roots={roots_us}us drain={drain_us}us \
                 fold={}us deferred={} satb={} partial_words={} str_claimed={} f_claimed={} sub_dropped={} \
                 v_claimed={} bc_claimed={} leaf_claimed={} ht_claimed={} kinds[{}] join={}us \
                 runtime={}us({}) remembered={}us({}) ctxroots={}us newsyms={newsyms_us}us({}) \
                 finalizer={}us weak={}us unchain={}us groups[{}] probes[{}]]",
                total_us,
                stats.last_termination_fold_us,
                stats.last_termination_deferred,
                stats.last_termination_satb,
                stats.last_termination_partial_words,
                stats.last_concurrent_str_claimed,
                stats.last_concurrent_float_claimed,
                stats.last_concurrent_subr_dropped,
                stats.last_concurrent_vec_claimed,
                stats.last_concurrent_bc_claimed,
                leaf_claimed,
                hash_claimed,
                stats.last_termination_kinds,
                hs.last_term_join_us,
                hs.last_term_runtime_us,
                hs.last_term_runtime_roots,
                hs.last_term_remembered_us,
                hs.last_term_remembered_roots,
                hs.last_term_ctxroots.total_us,
                newsyms_roots,
                hs.last_term_finalizer_us,
                hs.last_term_weak_us,
                hs.last_term_unchain_us,
                groups,
                probes,
            );
        }
    }

    #[doc(hidden)]
    pub fn with_gc_inhibited<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let mut guard = GcInhibitGuard::enter(self);
        f(guard.context())
    }

    #[doc(hidden)]
    pub fn run_post_gc_hook(&mut self) {
        let hook = crate::emacs_core::hook_runtime::hook_symbol_by_id(self, post_gc_hook_symbol());
        let _ = self.with_gc_inhibited(|eval| {
            crate::emacs_core::hook_runtime::safe_run_named_hook(eval, hook, &[])
        });
    }

    /// Run the functions queued for finalizer objects the just-finished cycle
    /// found unreachable — GNU `run_finalizers` (alloc.c:3934-3951). The whole
    /// batch is taken up front, so a finalizer created (and doomed) during one
    /// of these calls lands in a later batch after a later cycle. Each function
    /// is called with zero args under `inhibit-quit` bound to t, and a
    /// signalled error is logged as `finalizer failed: %S`, matching GNU
    /// `run_finalizer_function` (alloc.c:3921-3932) and
    /// `run_finalizer_handler` (alloc.c:3914-3919).
    ///
    /// GNU's protected call catches SIGNALS only: a `throw` to a live catch
    /// unwinds through `internal_condition_case_1` and out of
    /// `garbage_collect`. Because `run_finalizers` unchains one finalizer at a
    /// time, the functions the throw did not reach stay queued for a later
    /// collection. This method returns that Throw after putting the not-yet-run
    /// tail back at the front of the heap queue.
    #[doc(hidden)]
    pub fn run_doomed_finalizers(&mut self) -> Result<(), Flow> {
        let functions = self.tagged_heap.take_doomed_finalizer_functions();
        if functions.is_empty() {
            return Ok(());
        }
        // The taken batch left the heap-side queue root; keep it rooted for
        // the duration — `with_gc_inhibited` blocks safe-point GCs, but an
        // explicit `garbage-collect` inside a finalizer still collects.
        let saved_roots = save_scratch_gc_roots();
        for function in functions.iter().copied() {
            push_scratch_gc_root(function);
        }
        let result = self.with_gc_inhibited(|eval| {
            for (index, function) in functions.iter().copied().enumerate() {
                // GNU `run_finalizer_function` specbinds `inhibit-quit' to t
                // before the protected call and unwinds it per call
                // (alloc.c:3927-3931). A binding failure is outside GNU's
                // condition-case, so the function cannot be run.
                let specpdl_count = eval.specpdl.len();
                if eval
                    .try_specbind_or_unwind_to(
                        specpdl_count,
                        neovm_value::intern::intern("inhibit-quit"),
                        Value::T,
                    )
                    .is_err()
                {
                    continue;
                }
                let result = eval.funcall_general(function, Vec::<Value>::new());
                // The unbind runs on every exit, including the throw below.
                let result = eval.unbind_to_with_result(specpdl_count, result);
                if let Err(flow) = result {
                    if flow.as_throw().is_some() {
                        // GNU drops the finalizers the throw did not reach
                        // back onto `doomed_finalizers`; they run after a
                        // later collection. Requeue them in front of anything
                        // a nested collection queued during this run.
                        eval.tagged_heap.requeue_doomed_finalizer_functions(
                            functions[index + 1..].iter().copied(),
                        );
                        return Err(flow);
                    }
                    // GNU `internal_condition_case_1` hands a signalled error
                    // to `run_finalizer_handler`, which logs it. Other
                    // non-signal exits keep their previous handling.
                    if let neovm_value::error::FlowKind::Signal(signal) = flow.into_kind() {
                        let data = eval.signal_error_data_value(&signal);
                        eval.log_finalizer_failure(data);
                    }
                }
            }
            Ok(())
        });
        restore_scratch_gc_roots(saved_roots);
        result
    }

    /// GNU `run_finalizer_handler` (alloc.c:3914-3919): `add_to_log
    /// ("finalizer failed: %S", args)`. `vadd_to_log` (xdisp.c:12266-12285)
    /// formats through `format-message` and appends the line with
    /// `message_dolog`, so the diagnostic lands in the messages buffer without
    /// reaching the echo area and obeys `message-log-max` (nil suppresses it).
    fn log_finalizer_failure(&mut self, error_data: Value) {
        let Ok(formatted) = crate::emacs_core::builtins::strings::builtin_format_message_slice(
            self,
            &[Value::string("finalizer failed: %S"), error_data],
        ) else {
            return;
        };
        // `message_dolog` takes the Lisp string itself. Converting to `&str`
        // first would drop a datum whose printed form carries raw bytes.
        let Some(text) = self.lisp_string(formatted).cloned() else {
            return;
        };
        self.add_to_log_lisp_string(&text);
    }

    /// Destroy the GPU objects of every shader-surface handle the
    /// just-finished cycle swept (`SurfaceObj` — see
    /// `TaggedHeap::pending_surface_destroys`). Best-effort: errors are
    /// ignored, and without a display host the batch is simply dropped (the
    /// ids were host-allocated, so no host means no GPU objects to free — the
    /// host was torn down). A handle already freed by an explicit
    /// `neomacs-surface-destroy` re-queues its id here when the dead handle
    /// is later swept; the render-thread free of a missing id is a no-op, so
    /// the double destroy is harmless.
    #[doc(hidden)]
    pub fn drain_pending_surface_destroys(&mut self) {
        // PARALLEL-IN-HOSTED-r6 §2.3: check `LocalMain` BEFORE taking pending
        // destroy IDs so off-Main workers / parallel owners never drop GPU
        // destroy IDs on the floor while Main owns the renderer host.
        if !matches!(self.host_route_tier(), super::HostRouteTier::LocalMain) {
            return;
        }
        let ids = self.tagged_heap.take_pending_surface_destroys();
        if ids.is_empty() {
            return;
        }
        let Some(host) = self.local_display_host_ref() else {
            return;
        };
        for id in ids {
            if let Err(err) = host.destroy_shader_surface(id) {
                tracing::debug!("gc surface destroy {id} failed: {err}");
            }
        }
    }

    /// Close every video session whose final Lisp handle was swept by the
    /// just-finished collection. As with shader surfaces, this is best-effort:
    /// losing the GUI host already tears down the renderer that owns the
    /// corresponding sessions.
    #[doc(hidden)]
    pub fn drain_pending_video_destroys(&mut self) {
        // PARALLEL-IN-HOSTED-r6 §2.3: check `LocalMain` BEFORE taking pending
        // destroy IDs so off-Main workers / parallel owners never drop GPU
        // video destroy IDs on the floor while Main owns the renderer host.
        if !matches!(self.host_route_tier(), super::HostRouteTier::LocalMain) {
            return;
        }
        let ids = self.tagged_heap.take_pending_video_destroys();
        if ids.is_empty() {
            return;
        }
        let Some(host) = self.local_display_host_ref() else {
            return;
        };
        for id in ids {
            if let Err(err) = host.destroy_video(id) {
                tracing::debug!(video_id = id.get(), "gc video destroy failed: {err}");
            }
        }
    }

    /// Borrow VALUE's string payload for as long as the collector provably
    /// cannot run.
    ///
    /// This is the ergonomic front door to [`Value::lisp_string_in`], and the
    /// reason it lives on `Context` rather than on `Value` is the whole
    /// mechanism: the borrow it returns holds `&self`, and EVERY safepoint in
    /// this engine is a `&mut self` method on `Context`
    /// (`gc_safe_point`/`gc_safe_point_exact` here, `eval_sub`'s collect at
    /// the interpreted-eval boundary, `apply_internal`'s at the funcall
    /// boundary, `bytecode_branch_maybe_gc_and_quit` from the VM and the JIT,
    /// and `builtin_garbage_collect`). So
    ///
    /// ```compile_fail,E0502
    /// # use neovm_eval::emacs_core::Context;
    /// # use neovm_value::error::EvalResult;
    /// # use neovm_value::value::Value;
    /// # fn use_bytes(_: &[u8]) {}
    /// # fn check(ctx: &mut Context, v: Value, f: Value, args: Vec<Value>) -> EvalResult {
    /// let s = ctx.lisp_string(v).unwrap();
    /// ctx.apply(f, args)?;   // error[E0502]: cannot borrow `*ctx` as mutable
    /// use_bytes(s.as_bytes());
    /// # Ok(Value::NIL)
    /// # }
    /// ```
    ///
    /// does not compile, whereas the same code written with
    /// `v.as_lisp_string()` compiles and reads freed memory. "Is this borrow
    /// held across a safepoint" becomes a compile question.
    ///
    /// When a value genuinely must survive a safepoint, this is the wrong
    /// tool: root it (DIVERGENCES.md 161/162) or copy the bytes out.
    #[inline]
    #[doc(hidden)]
    pub fn lisp_string(&self, value: Value) -> Option<&neovm_value::heap_types::LispString> {
        value.lisp_string_in(self.tagged_heap.heap_ref())
    }

    /// [`Context::lisp_string`] with GNU's `CHECK_STRING` signal — the
    /// drop-in replacement for `builtins::expect_lisp_string(&args[i])?` at a
    /// site that must not hold the borrow across a safepoint.
    #[inline]
    #[doc(hidden)]
    pub fn expect_lisp_string(
        &self,
        value: Value,
    ) -> Result<&neovm_value::heap_types::LispString, Flow> {
        self.lisp_string(value).ok_or_else(|| {
            neovm_value::error::signal(
                neovm_value::error::LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), value],
            )
        })
    }

    /// GC safe point used at evaluator boundaries.
    pub fn gc_safe_point(&mut self) {
        self.gc_safe_point_exact();
    }

    /// Trigger a safe-point collection using only explicit evaluator roots.
    #[doc(hidden)]
    pub fn gc_safe_point_exact(&mut self) {
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("a GC safe point");
        if self.gc_safe_point_exact_should_collect() {
            self.gc_collect_from_current_roots();
        }
    }

    /// The concurrent mark is running, has not drained, and has not blown its
    /// allocation cap -- so this safe point has no collector work to do.
    ///
    /// Strictly narrower than the branch it front-runs: under exactly these
    /// conditions `gc_collect_from_current_roots_body` reaches its
    /// "GC thread still marking; mutator continues" return and does nothing on
    /// the way. `compact_buffers_for_gc` is already gated on no mark being in
    /// progress (`concurrent_mark_running` implies `mark_in_progress`), and the
    /// two address-keyed lexenv caches only go stale when a sweep recycles a
    /// cons -- every sweep runs inside that body, past this point.
    #[doc(hidden)]
    pub fn concurrent_mark_is_still_the_gc_thread_s(&self) -> bool {
        debug_assert_eq!(self.tagged_heap.mark_phase(), MarkPhase::ConcurrentRunning);
        if self.tagged_heap.concurrent_mark_done() {
            return false;
        }
        let cap = self.tagged_heap.gc_threshold().saturating_mul(4);
        self.tagged_heap.bytes_since_gc() <= cap
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn gc_safe_point_exact_should_collect(&mut self) -> bool {
        #[cfg(debug_assertions)]
        neovm_value::tagged::mutate::debug_assert_no_heap_mut_closure();
        // The common answer, decided from plain fields without a call: no
        // collection is in flight, none is pending or forced, and the
        // allocation pacing has not tripped. Everything else takes the
        // exact path below. These short-circuit fact reads preserve the hot
        // guard's sweep-before-mark loads; the slow path decides what the
        // complete phase means through its exhaustive MarkPhase match.
        if self.gc_inhibit_depth == 0
            && !self.tagged_heap.sweep_in_progress()
            && !self.tagged_heap.mark_in_progress()
            && !self.gc_pending
            && !self.gc_stress
            && !self.tagged_heap.gc_threshold_is_overridden()
            && !self.tagged_heap.should_collect()
        {
            return false;
        }
        self.gc_safe_point_exact_should_collect_slow()
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn gc_safe_point_exact_should_collect_slow(&mut self) -> bool {
        if self.gc_inhibit_depth > 0 || self.in_active_serial_turn() {
            return false;
        }
        match self.tagged_heap.mark_phase() {
            MarkPhase::Idle => {}
            MarkPhase::Sweeping | MarkPhase::StoppedMarking => return true,
            MarkPhase::ConcurrentRunning => {
                return !self.concurrent_mark_is_still_the_gc_thread_s();
            }
            MarkPhase::PublishingSweep => {
                debug_assert!(false, "a safe point cannot reenter sweep publication");
                return true;
            }
        }
        if self.gc_pending {
            return true;
        }
        if self.gc_stress {
            // GNU `maybe_gc` only reaches collection after the consing
            // countdown crosses zero.  Stress exact GC at every boundary that
            // follows allocation, but do not spin full-heap collections across
            // boundaries where the heap has not changed.
            return self.tagged_heap.bytes_since_gc() > 0;
        }
        if self.tagged_heap.gc_threshold_is_overridden() {
            return self.tagged_heap.should_collect();
        }

        if !self.tagged_heap.should_collect() {
            return false;
        }

        // GNU's maybe_gc hot path only checks consing_until_gc and defers
        // percentage-based threshold recalculation until the countdown crosses
        // zero.  Keep Neomacs' allocation fast path in the same shape.
        // Rare path (the byte counter already crossed the current threshold):
        // re-read the Lisp settings before deciding, so a threshold raised since
        // the last GC — including one restored by unbinding a `let` — is honored
        // without waiting for a GC the raise was meant to prevent (see
        // `sync_gc_threshold_from_runtime_settings`).
        self.refresh_gc_runtime_settings_cache();
        let threshold = self.effective_gc_threshold_bytes();
        if self.tagged_heap.gc_threshold() != threshold {
            self.tagged_heap.set_gc_threshold_from_runtime(threshold);
        }
        self.tagged_heap.should_collect()
    }

    /// GNU-style quit processing used from evaluator boundaries.
    ///
    /// Mirrors `process_quit_flag` in GNU `eval.c`: clear `quit-flag`, then
    /// honor `throw-on-input`, `kill-emacs`, or signal `quit`.
    #[doc(hidden)]
    pub fn process_quit_flag(&mut self) -> Result<(), Flow> {
        let symbol_mode = self.symbol_mode();
        let flag = self.quit_flag;
        // Owner-scoped write: consumes ONLY this owner's owned presses
        // (leaving any `ParallelActive` peer's press intact) and clears raw
        // `quit-flag`, matching GNU `process_quit_flag` (#18052 r5).
        self.overwrite_owned_quit_flag(Value::NIL);

        let throw_on_input = self.variable_value_or_nil(self.throw_on_input_symbol);

        if flag.as_symbol_id(symbol_mode) == Some(self.kill_emacs_symbol) {
            // GNU keyboard.c process_quit_flag: (setq quit-flag 'kill-emacs)
            // calls Fkill_emacs, which runs the hooks and exits. Unwinding as
            // a quit signal instead would let condition-case swallow the exit.
            return super::super::builtins::symbols::builtin_kill_emacs(self, vec![]).map(|_| ());
        }

        if !throw_on_input.is_nil() && equal_value(&flag, &throw_on_input, 0) {
            tracing::debug!(
                target: "neomacs::throw_on_input",
                ?flag,
                ?throw_on_input,
                condition_stack_len = self.condition_stack.len(),
                specpdl_len = self.specpdl.len(),
                has_matching_catch = self.has_active_catch(&throw_on_input),
                "process_quit_flag: throwing for pending input"
            );
            return Err(Flow::throw_with_symbols(
                throw_on_input,
                Value::T,
                self.symbol_mode(),
            ));
        }

        Err(signal(LispCondition::Quit, vec![]))
    }

    /// The pure fast-path condition of [`Self::maybe_quit`]: true when the
    /// poll would do nothing. Loads only — no mutation, no allocation, no
    /// Lisp — so bytecode dispatch may evaluate it with its operand-stack
    /// cursor still live and only publish for the cold slow path.
    ///
    /// GNU's test is `!NILP (Vquit_flag) || pending_signals`
    /// (src/lisp.h:3897-3901), and so is this one: the Context's attention
    /// word (`quit-flag`, and a bound `throw-on-input`, whose host-input poll
    /// the slow path runs) and [`ASYNC_ATTENTION`] (the profiler tick, a
    /// handled OS signal and every raised cross-thread quit request).
    /// `inhibit-quit` is not in the fast test, as in GNU.
    #[inline(always)]
    #[doc(hidden)]
    pub fn maybe_quit_hot_ok(&self) -> bool {
        self.attention_clear(AttentionMask::QUIT)
    }

    /// GNU `maybe_quit`: promote frontend input for `throw-on-input`, then do
    /// nothing when `quit-flag` is nil or `inhibit-quit` is non-nil;
    /// otherwise process the quit request.
    ///
    /// GNU's low-level input machinery updates `quit-flag` before evaluator
    /// safe points run.  Neomacs receives ordinary frontend events through a
    /// host channel, so this semantic safe point must perform that promotion
    /// itself.  Restrict the channel poll to an active `throw-on-input`
    /// binding; the normal `maybe_quit` hot path remains a flag/atomic check.
    #[inline(always)]
    #[doc(hidden)]
    pub fn maybe_quit(&mut self) -> Result<(), Flow> {
        if self.maybe_quit_hot_ok() {
            return Ok(());
        }
        self.maybe_quit_slow()
    }

    /// GNU `wait_reading_process_output` (`src/process.c:5396-5402`) when
    /// `read_kbd < 0`:
    ///
    /// ```c
    ///   if (read_kbd >= 0)
    ///     maybe_quit ();
    ///   else if (pending_signals)
    ///     process_pending_signals ();
    /// ```
    ///
    /// Services fatal termination signals, profiler ticks, and handled OS
    /// signals without touching `quit_requested` or signalling `Vquit_flag`.
    /// Unlike GNU (where `process_pending_signals` calls `handle_async_input`
    /// to read the socket and discover `C-g`), Neomacs's input-bridge thread
    /// already raises `QuitRequest` asynchronously; leaving `quit_requested`
    /// untouched here ensures `read_char`'s atomic
    /// `Control::claim_quit_for_idle_reader` decides quit ownership once
    /// against the scheduler's runnable set.
    #[inline]
    #[doc(hidden)]
    pub fn service_pending_non_quit_signals(&mut self) -> Result<(), Flow> {
        const NON_QUIT_MASK: u32 = (neovm_value::quit::AsyncSource::ProfilerTick as u32)
            | (neovm_value::quit::AsyncSource::OsSignal as u32);
        if neovm_value::quit::ASYNC_ATTENTION.load() & NON_QUIT_MASK == 0 {
            return Ok(());
        }
        self.service_pending_non_quit_signals_slow()
    }

    #[cold]
    #[inline(never)]
    fn service_pending_non_quit_signals_slow(&mut self) -> Result<(), Flow> {
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("a non-quit signal poll");
        if let Some(sig) = crate::emacs_core::eval::input_hooks::take_termination_signal()
            && self.shutdown_request.is_none()
            && matches!(
                self.shutdown_phase,
                ShutdownPhase::Running | ShutdownPhase::InProgress | ShutdownPhase::Dying
            )
        {
            return super::super::builtins::symbols::builtin_kill_emacs(
                self,
                vec![Value::fixnum(i64::from(sig))],
            )
            .map(|_| ());
        }
        self.profiler_sample_tick();
        if crate::emacs_core::eval::input_hooks::os_signal_pending() {
            crate::emacs_core::eval::input_hooks::drain_pending_os_signals(self)?;
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn maybe_quit_slow(&mut self) -> Result<(), Flow> {
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("a quit poll");
        // GNU fatal_error_signal calls Fkill_emacs(signal-number, nil), even
        // with inhibit-quit bound. Hooks run on the Lisp owner, and Shutdown
        // unwinds to the ordinary host terminal/process cleanup boundary.
        if let Some(sig) = crate::emacs_core::eval::input_hooks::take_termination_signal()
            && self.shutdown_request.is_none()
            && match self.shutdown_phase {
                // `shut_down_emacs` has not started.
                ShutdownPhase::Running => true,
                // GNU `terminate_due_to_signal` calls `Fkill_emacs` for
                // SIGHUP, SIGTERM, and SIGINT with the first call still on
                // the stack (`emacs.c:453-460`).
                ShutdownPhase::InProgress => true,
                // `Vrun_hooks` is already nil. A later fatal signal may enter
                // `Fkill_emacs` again.
                ShutdownPhase::Dying => true,
            }
        {
            return super::super::builtins::symbols::builtin_kill_emacs(
                self,
                vec![Value::fixnum(i64::from(sig))],
            )
            .map(|_| ());
        }
        // Profiler sampling rides the quit poll (GNU samples in a SIGPROF
        // handler; SIGPROF belongs to the native profiler here, so the Lisp
        // profiler's watchdog raises `AsyncSource::ProfilerTick`, which sends
        // the safe point here). A tick is consumed first, as the fast path
        // used to, and every step below is a no-op when its own condition is
        // false, so a tick alone changes nothing else.
        self.profiler_sample_tick();
        if self.has_throw_on_input_poll_source() {
            self.poll_pending_input_for_throw_on_input()?;
        }

        // Closed C-g target rule (#18095 / #18096 / #18099 / #18100):
        // - Rule 3: while Main is actively executing Lisp (not idle in
        //   `read_char` and not blocked in a Lisp wait primitive), keyboard
        //   `C-g` belongs to Main; a non-Main owner running concurrently leaves
        //   `self.quit_requested` untouched in the shared World (explicit
        //   `thread-signal` / `self.quit_flag` still delivers below).
        // - Rule 2 (ONE RULE #18052): under `inhibit-quit != nil`, no thread
        //   drains `self.quit_requested` into its per-Context `self.quit_flag`
        //   (except GNU's controlling-TTY 2nd-`C-g` emergency escape and
        //   non-TTY 3rd-`C-g` `force_quit_count == 3`).
        // ONE decision function shared by `maybe_quit_slow`, `Context::quit_pending`,
        // and `quit::quit_pending()` (#18052 r7 R2+R4):
        // - Reads live `inhibit-quit` via the variable system (buffer-local /
        //   `kill-local-variable` / `makunbound` / JIT-bind accurate).
        // - Uses the exact same `QuitPollDecision` enum so leaf polls and
        //   `maybe_quit_slow` can never diverge on controlling-TTY escape vs
        //   non-TTY 3rd-`C-g` force-quit.
        match self.decide_pending_quit_now() {
            neovm_value::quit::QuitPollDecision::Continue => {}
            neovm_value::quit::QuitPollDecision::ControllingTtyEmergencyEscape => {
                if crate::emacs_core::eval::input_hooks::try_controlling_tty_emergency_escape(self)
                {
                    // Spend only the press that triggered emergency escape
                    // (strictly within this owner's owned presses); keep
                    // the pending 1st press (or existing `quit_flag`) so
                    // `quit-flag` remains `t` on resume, matching GNU.
                    let _ = self.quit_requested.consume_one_owned();
                } else {
                    // Host declined emergency escape (`run_emergency_escape`
                    // returned `false`): fall back to GNU's `force_quit_count`
                    // path (`tty_host.rs` contract / `src/keyboard.c:12712-12720`).
                    let effective_pending = self.quit_requested.owned_pending();
                    if matches!(
                        neovm_value::quit::decide_pending_quit(
                            effective_pending,
                            self.is_inhibit_quit_live(),
                            !self.quit_flag.is_nil(),
                            self.quit_requested.force_quit_count(),
                            false,
                        ),
                        neovm_value::quit::QuitPollDecision::DrainAndSignal
                    ) {
                        let presses = self.quit_requested.take_owned_pending();
                        if presses != 0 {
                            self.record_quit_interrupts_inner(presses, false);
                        }
                    }
                }
            }
            neovm_value::quit::QuitPollDecision::DrainAndSignal => {
                let presses = self.quit_requested.take_owned_pending();
                if presses != 0 {
                    self.record_quit_interrupts(presses);
                }
            }
        }
        self.finish_maybe_quit_after_request_drain()
    }

    /// Service termination signals, profiler ticks, `throw-on-input`, raw
    /// `self.quit_flag`, and OS signals WITHOUT draining `self.quit_requested`.
    /// Used by Main's `WaitQuitPolicy::CheckQuit` waits (`sleep-for`, `sit-for`,
    /// `accept-process-output`) while a `ParallelActive` peer owns keyboard
    /// `C-g` (#18052 S3).
    #[doc(hidden)]
    pub fn maybe_quit_preserving_quit_request(&mut self) -> Result<(), Flow> {
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("a quit poll");
        let obs = self.quit_requested.observe();
        let prev_baseline = self.quit_requested.main_callback_peer_quit_baseline();
        let baseline = if self.is_main_owner() && obs.pending != 0 {
            Some((obs.drain_epoch, obs.pending))
        } else {
            prev_baseline
        };
        struct BaselineGuard<'a> {
            ctx: &'a mut Context,
            prev_baseline: Option<(u32, u32)>,
        }
        impl Drop for BaselineGuard<'_> {
            fn drop(&mut self) {
                self.ctx
                    .quit_requested
                    .set_main_callback_peer_quit_baseline(self.prev_baseline);
            }
        }
        self.quit_requested
            .set_main_callback_peer_quit_baseline(baseline);
        let guard = BaselineGuard {
            ctx: self,
            prev_baseline,
        };
        if let Some(sig) = crate::emacs_core::eval::input_hooks::take_termination_signal()
            && guard.ctx.shutdown_request.is_none()
            && matches!(
                guard.ctx.shutdown_phase,
                ShutdownPhase::Running | ShutdownPhase::InProgress | ShutdownPhase::Dying
            )
        {
            return super::super::builtins::symbols::builtin_kill_emacs(
                guard.ctx,
                vec![Value::fixnum(i64::from(sig))],
            )
            .map(|_| ());
        }
        guard.ctx.profiler_sample_tick();
        if guard.ctx.has_throw_on_input_poll_source() {
            guard.ctx.poll_pending_input_for_throw_on_input()?;
        }
        guard.ctx.finish_maybe_quit_after_request_drain()
    }

    fn finish_maybe_quit_after_request_drain(&mut self) -> Result<(), Flow> {
        let quit_flag = self.quit_flag;
        if quit_flag.is_nil() || self.is_inhibit_quit_live() {
            // GNU's `probably_quit` (src/eval.c:1868-1876):
            //
            //     if (!NILP (Vquit_flag) && NILP (Vinhibit_quit))
            //       process_quit_flag ();
            //     else if (pending_signals)
            //       process_pending_signals ();
            //
            // -- an `else if`, so a pending quit wins and a pending OS signal
            // is handled only when there is none.
            if crate::emacs_core::eval::input_hooks::os_signal_pending() {
                crate::emacs_core::eval::input_hooks::drain_pending_os_signals(self)?;
            }
            return Ok(());
        }

        self.process_quit_flag()
    }

    /// The printed name of `debug-on-event`, or `None` when it does not hold a
    /// symbol.
    ///
    /// GNU's `handle_user_signal` opens with
    /// `if (SYMBOLP (Vdebug_on_event)) special_event_name = SSDATA (SYMBOL_NAME
    /// (Vdebug_on_event));` (src/keyboard.c:8492-8493) and then `strcmp`s it
    /// against the signal's `add_user_signal` NAME, so the comparison really is
    /// on the printed name and a non-symbol really does select no arm.
    #[doc(hidden)]
    pub fn debug_on_event_signal_name(&self) -> Option<String> {
        let symbol_mode = self.symbol_mode();
        let value = self.builtin_var_value(DEBUG_ON_EVENT.id())?;
        let name = value.as_symbol_lisp_string(symbol_mode)?;
        Some(neovm_value::emacs_char::to_utf8_lossy(name.as_bytes()))
    }

    /// GNU's `handle_user_signal` debugger arm, all four writes
    /// (src/keyboard.c:8500-8506):
    ///
    /// ```c
    ///   /* Enter the debugger in many ways.  */
    ///   debug_on_next_call = true;
    ///   debug_on_quit = true;
    ///   Vquit_flag = Qt;
    ///   Vinhibit_quit = Qnil;
    /// ```
    ///
    /// They are four writes and not one because they cover the three ways the
    /// debugger can be reached: the next call, the quit that is about to be
    /// signalled, and the `inhibit-quit` binding that would otherwise swallow
    /// it.
    #[doc(hidden)]
    pub fn arm_debugger_for_debug_on_event(&mut self) {
        self.set_variable("debug-on-next-call", Value::T);
        self.set_variable("debug-on-quit", Value::T);
        self.set_variable("inhibit-quit", Value::NIL);
        // Owner-scoped write: GNU `Vquit_flag = Qt` overwrites this owner's
        // pending presses without touching a `ParallelActive` peer's press (#18052 r5).
        self.overwrite_owned_quit_flag(Value::T);
    }

    /// GNU's `kbd_buffer_store_buffered_event` (`src/keyboard.c:3869-3871`)
    /// `throw-on-input` side effect for a `QueueEvent`-class user signal
    /// (`SIGUSR1`, or `SIGUSR2` when `debug-on-event` does not name it).
    ///
    /// Called only from `drain_pending_os_signals` when a queued user signal
    /// remains pending and no `EnterDebugger` signal armed `quit-flag = t`:
    /// `EnterDebugger` signals eat the event and signal `quit` instead, and
    /// fatal termination signals (`SIGTERM`/`SIGHUP`/`SIGINT`) are already
    /// handled before user signals.
    #[doc(hidden)]
    pub fn note_queued_user_signal_for_throw_on_input(&mut self) {
        if self.unwind_cleanup_depth != 0 {
            return;
        }
        let throw_on_input = self.variable_value_or_nil(self.throw_on_input_symbol);
        if !throw_on_input.is_nil() {
            // Owner-scoped write: GNU `Vquit_flag = Vthrow_on_input`
            // (`keyboard.c:3869-3871`) unconditionally overwrites this owner's
            // pending presses without touching a `ParallelActive` peer's press
            // (#18052 r6).
            self.overwrite_owned_quit_flag(throw_on_input);
        }
    }

    /// Raw per-Context `quit_flag` mirror (excluding an unconsumed cross-thread
    /// `QuitRequest`). Use for safe-point drain / emergency-escape checks and
    /// `read_char` synthesis after `claim_pending_quit_for_idle_reader`.
    #[inline(always)]
    pub(crate) fn is_quit_flag_symbol(&self, id: SymId) -> bool {
        id == self.quit_flag_symbol
    }

    #[doc(hidden)]
    pub fn raw_quit_flag_value(&self) -> Value {
        self.quit_flag
    }

    /// GNU's `Vquit_flag` value: returns the raw `quit_flag` if non-nil, else
    /// projects an owned pending cross-thread `QuitRequest` (`owned_pending`)
    /// as `t` (#18052 r5).
    #[inline(always)]
    #[doc(hidden)]
    pub fn quit_flag_value(&self) -> Value {
        if !self.quit_flag.is_nil() {
            self.quit_flag
        } else if self.quit_requested.owned_pending() != 0 {
            Value::T
        } else {
            Value::NIL
        }
    }

    /// Project a Lisp variable read of `resolved` through this owner's
    /// `owned_pending()` when `resolved` is `quit-flag` and the raw slot holds
    /// `nil` (#18052 r5).
    ///
    /// Outlines the `quit-flag` check into a `#[cold] #[inline(never)]` tail so
    /// localized variable reads (`read_var_cached_symbol`, `eval/mod.rs`) never
    /// inline `owned_pending()` or its non-leaf slow path (#20261).
    #[inline(always)]
    pub(crate) fn project_quit_flag_read(
        &self,
        resolved: neovm_value::intern::SymId,
        value: Value,
    ) -> Value {
        if !self.is_quit_flag_symbol(resolved) {
            return value;
        }
        self.project_quit_flag_read_cold(value)
    }

    #[cold]
    #[inline(never)]
    fn project_quit_flag_read_cold(&self, value: Value) -> Value {
        if value.is_nil() && self.quit_requested.owned_pending() != 0 {
            Value::T
        } else {
            value
        }
    }

    /// ONE unified quit save/suspend entry point shared by BOTH `UnwindQuitScope`
    /// (`clear_raw = true`) AND `let` (`specbind_owner`, `clear_raw = false`)
    /// (#18052 r8 R1+N1+N2).
    ///
    /// Saves BOTH raw `quit-flag` (when `clear_raw` is true) AND moves all owned
    /// pending `C-g` presses out of `QuitPendingProtocol` into
    /// `Context::quit_suspensions`, so `ASYNC_ATTENTION` drops to zero while
    /// suspended (fast path for `maybe_quit` and `quit_pending`) and cleanups
    /// observe `quit-flag == nil` even when raw `quit-flag` and a pending `C-g`
    /// were simultaneously active (closing N1).
    #[inline]
    pub(crate) fn suspend_quit_state(
        &mut self,
        clear_raw: bool,
        raw_was_nil: bool,
    ) -> Option<super::QuitSuspensionId> {
        let saved_raw = if clear_raw {
            self.raw_quit_flag_value()
        } else {
            Value::NIL
        };
        let saved_presses = self.quit_requested.take_owned_pending();
        if saved_raw.is_nil() && saved_presses == 0 {
            return None;
        }
        let stack = self
            .quit_suspensions
            .get_or_insert_with(|| Box::new(super::QuitSuspensionStack::default()));
        let id = stack.push(saved_raw, saved_presses, raw_was_nil);
        if !saved_raw.is_nil() {
            self.set_quit_flag_raw_value(Value::NIL);
        }
        Some(id)
    }

    /// Finish an `UnwindQuitScope` suspension entry following GNU `unbind_to`
    /// (`src/eval.c:3940-3962`, #18052 r8 R1+N1):
    /// - If `restore_if_clear` (`normal_cleanup`) AND the cleanup left
    ///   `quit-flag` nil (no raw value and no new/re-exposed owned presses),
    ///   restore BOTH `saved_raw` and `saved_presses`.
    /// - Otherwise (nonlocal exit out of cleanup, explicit `setq quit-flag`,
    ///   brand-new `C-g` during cleanup, or an outer `let` unbinding inside
    ///   this scope), drop the saved state and advance `force_quit_count` for
    ///   any dropped presses with GNU's press-time `raw_was_nil` rule.
    #[inline]
    pub(crate) fn restore_quit_suspension(
        &mut self,
        id: super::QuitSuspensionId,
        restore_if_clear: bool,
    ) {
        let cleanup_has_quit =
            !self.raw_quit_flag_value().is_nil() || self.quit_requested.owned_pending() != 0;
        let Some(entry) = self
            .quit_suspensions
            .as_deref_mut()
            .and_then(|stack| stack.remove(id))
        else {
            return;
        };
        if restore_if_clear && !cleanup_has_quit {
            if !entry.saved_raw.is_nil() {
                self.set_quit_flag_raw_value(entry.saved_raw);
            }
            if entry.saved_presses != 0 {
                self.quit_requested.request_n(entry.saved_presses);
            }
        } else if entry.saved_presses != 0 {
            self.quit_requested
                .advance_force_quit_for_presses(entry.raw_was_nil, entry.saved_presses);
        }
    }

    /// Unconditionally restore the suspended `C-g` presses owned by a `let`
    /// binding of `quit-flag` when that `let` unbinds (#18052 r8 R1+N2).
    #[inline]
    pub(crate) fn restore_let_quit_suspension(&mut self, id: super::QuitSuspensionId) {
        let Some(entry) = self
            .quit_suspensions
            .as_deref_mut()
            .and_then(|stack| stack.remove(id))
        else {
            return;
        };
        if entry.saved_presses != 0 {
            self.quit_requested.request_n(entry.saved_presses);
        }
    }

    /// Install this `Context`'s read-only live quit-poll roots into carrier TLS
    /// and register the process-wide `OnceLock` reader hook (`setup_thread_locals_inner`,
    /// #18052 r9 Item 1).
    pub(crate) fn install_live_quit_poll_view(&self) {
        neovm_value::quit::install_live_quit_poll_state_hook(
            live_quit_poll_state_for_active_carrier,
        );
        let (buffers_storage, current_buffer_id) = self.edit.buffers.live_quit_poll_parts();
        let view = LiveQuitPollView {
            obarray: self.obarray.provenance_root(),
            buffers_storage,
            current_buffer_id,
            owner_slab: self.owner.raw_slab_ptr(),
            inhibit_quit_symbol: self.inhibit_quit_symbol,
            quit_flag_symbol: self.quit_flag_symbol,
        };
        LIVE_QUIT_POLL_VIEW_TLS.with(|slot| *slot.borrow_mut() = Some(view));
    }

    /// Publish a lazily-allocated `OwnerSlab` into carrier TLS ONLY when THIS
    /// `Context` is the active carrier (`Arc::ptr_eq` on per-Context
    /// `current_buffer_id`, true per-Context identity, #18052 r9 Item 2).
    pub(crate) fn publish_owner_slab_to_live_quit_poll_view(
        &self,
        slab: std::ptr::NonNull<super::owner_bindings::OwnerSlab>,
    ) {
        let my_id_cell = self.edit.buffers.current_id_shared();
        LIVE_QUIT_POLL_VIEW_TLS.with(|slot| {
            if let Some(view) = slot.borrow_mut().as_mut()
                && std::sync::Arc::ptr_eq(&view.current_buffer_id, my_id_cell)
            {
                view.owner_slab = Some(slab);
            }
        });
    }

    /// Retract `LIVE_QUIT_POLL_VIEW_TLS` in `Context::drop` if THIS `Context`
    /// is still the installed carrier (matching `clear_tagged_heap_if_installed`).
    pub(crate) fn retract_live_quit_poll_view_if_installed(&self) {
        let my_id_cell = self.edit.buffers.current_id_shared();
        let _ = LIVE_QUIT_POLL_VIEW_TLS.try_with(|slot| {
            let matches = slot
                .borrow()
                .as_ref()
                .is_some_and(|view| std::sync::Arc::ptr_eq(&view.current_buffer_id, my_id_cell));
            if matches {
                *slot.borrow_mut() = None;
            }
        });
    }

    /// Single decision point shared by `maybe_quit_slow`, `Context::quit_pending`,
    /// and `quit::poll_quit_for_leaf()` (#18052 r9 Item 1).
    #[inline]
    pub(crate) fn decide_pending_quit_now(&self) -> neovm_value::quit::QuitPollDecision {
        let effective_pending = self.quit_requested.owned_pending();
        if effective_pending == 0 {
            return neovm_value::quit::QuitPollDecision::Continue;
        }
        let inhibit_quit = self.is_inhibit_quit_live();
        let raw_non_nil = !self.quit_flag.is_nil();
        #[cfg(debug_assertions)]
        {
            let my_id_cell = self.edit.buffers.current_id_shared();
            let is_active_carrier = LIVE_QUIT_POLL_VIEW_TLS.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|v| std::sync::Arc::ptr_eq(&v.current_buffer_id, my_id_cell))
            });
            if is_active_carrier && let Some(hook_state) = live_quit_poll_state_for_active_carrier()
            {
                debug_assert_eq!(
                    hook_state,
                    neovm_value::quit::QuitPollState {
                        inhibit_quit,
                        raw_quit_flag_non_nil: raw_non_nil,
                    },
                    "live quit-poll hook drifted from Context::decide_pending_quit_now"
                );
            }
        }
        neovm_value::quit::decide_pending_quit(
            effective_pending,
            inhibit_quit,
            raw_non_nil,
            self.quit_requested.force_quit_count(),
            crate::emacs_core::eval::input_hooks::has_controlling_tty_emergency_escape(),
        )
    }

    /// True when this `Context` is Main (not a non-Main Green worker or
    /// parallel owner).
    #[doc(hidden)]
    #[inline(always)]
    pub fn is_main_owner(&self) -> bool {
        !self.quit_requested.is_non_main_owner()
            && self
                .owner
                .slab()
                .and_then(|slab| slab.green_seat())
                .is_none_or(|seat| seat.key == crate::emacs_core::eval::green::ThreadKey::Main)
    }

    /// True when another Green owner is currently `Wait::ParallelActive`
    /// (lock-free fast path when no parallel owner is live).
    #[doc(hidden)]
    #[inline(always)]
    pub fn has_parallel_active_peer(&self) -> bool {
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .is_some_and(|seat| seat.control().has_parallel_active_peer(seat.key))
    }

    /// True when this `Context` is a non-Main Green owner and Main is actively
    /// executing Lisp (`Control::main_owns_keyboard_quit`), so a pending
    /// keyboard `C-g` in `self.quit_requested` belongs to Main rather than this
    /// owner (`#18095` / `#18096` / `#18099` / `#18100`).
    ///
    /// Lock-free fast path (#18052 F7): reads one atomic word mirrored onto
    /// `QuitRequest` / `Control`, never taking the `Control` mutex.
    #[inline]
    pub(crate) fn keyboard_quit_deferred_to_main(&self) -> bool {
        if self.quit_requested.is_non_main_owner() {
            return self.quit_requested.main_owns_keyboard_quit();
        }
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .is_some_and(|seat| {
                seat.key != crate::emacs_core::eval::green::ThreadKey::Main
                    && seat.control().main_owns_keyboard_quit()
            })
    }

    /// Enter Main's non-Lisp idle-in-`read_char` window (marking
    /// `main_idle_in_read_char` on both `Context` and `Control`) so parallel
    /// owners can take keyboard `C-g` while Main sits idle in `read_char`
    /// (#18052 F5). Must NEVER be true while Lisp runs (debug-asserted on
    /// `eval_sub` / `apply`, #18052 S4).
    #[doc(hidden)]
    #[inline]
    pub fn set_read_char_idle_state(&mut self, idle: bool) -> bool {
        let prev = self.quit_requested.is_idle_in_read_char();
        if self.is_main_owner() {
            if prev != idle {
                self.quit_requested = self.quit_requested.with_idle_in_read_char(idle);
            }
            if let Some(seat) = self.owner.slab().and_then(|slab| slab.green_seat()) {
                seat.control().set_main_idle_in_read_char(idle);
            }
        }
        prev
    }

    /// Wrapper invoked around Lisp callbacks dispatched from inside `read_char`
    /// (timers, process filters/sentinels, redisplay `:eval`, display hooks,
    /// file-notify, dbus, auto-save, special-event hooks).
    ///
    /// Implements GNU's actual condition (`src/process.c:5486-5518`,
    /// `src/keyboard.c:12525`): while Main holds the lock and runs Lisp inside
    /// `read_char`, Main owns keyboard `C-g` (`main_idle_in_read_char = false`),
    /// and any NEW `C-g` whose epoch moves DURING that Lisp callback is claimed
    /// for Main on callback exit — WITHOUT taking any preexisting press that
    /// was already pending for a `ParallelActive` peer before the callback
    /// started (#18052 F6 / S3).
    #[doc(hidden)]
    #[inline]
    pub fn run_main_lisp_in_read_char<R>(&mut self, body: impl FnOnce(&mut Self) -> R) -> R {
        if !self.is_main_owner() {
            return body(self);
        }
        let prev_idle = self.set_read_char_idle_state(false);
        let obs_before = self.quit_requested.observe();
        let prev_baseline = self.quit_requested.main_callback_peer_quit_baseline();
        let peer_baseline = if obs_before.pending != 0 && self.has_parallel_active_peer() {
            Some((obs_before.drain_epoch, obs_before.pending))
        } else {
            prev_baseline
        };
        self.quit_requested
            .set_main_callback_peer_quit_baseline(peer_baseline);
        // Pure state-restore guard: NEVER runs Lisp (e.g. emergency auto-save /
        // abort) inside `Drop` / panic unwinding (#18052 NIT 3).
        struct StateRestoreGuard<'a> {
            ctx: &'a mut Context,
            prev_idle: bool,
            prev_baseline: Option<(u32, u32)>,
        }
        impl Drop for StateRestoreGuard<'_> {
            fn drop(&mut self) {
                self.ctx
                    .quit_requested
                    .set_main_callback_peer_quit_baseline(self.prev_baseline);
                self.ctx.set_read_char_idle_state(self.prev_idle);
            }
        }
        let result = {
            let guard = StateRestoreGuard {
                ctx: self,
                prev_idle,
                prev_baseline,
            };
            let res = body(guard.ctx);
            // Normal return path (never during panic unwinding, #18052 NIT 3):
            // capture only presses owned by Main (`take_owned_pending`, which
            // honours `peer_baseline` and any active unwind suspension) that
            // landed during this callback while `idle_in_read_char` is false.
            let obs_after = guard.ctx.quit_requested.observe();
            if obs_after.epoch != obs_before.epoch {
                let presses = guard.ctx.quit_requested.take_owned_pending();
                if presses != 0 {
                    guard.ctx.record_quit_interrupts(presses);
                }
            }
            res
        };
        result
    }

    /// Arbitrate ownership of pending `self.quit_requested` presses for an idle
    /// command-loop reader (`read_char` or `command_loop_1` empty-key fallback).
    ///
    /// Under hosted Green threads, marks Main idle (`main_owns_keyboard_quit =
    /// false`) and yields to any runnable peer (both Baton `Wait::Runnable` and
    /// `Wait::ParallelActive` owners) before Main may consume `quit_requested`,
    /// using `Control::claim_quit_for_idle_reader` with an epoch-tied take so a
    /// racing press is never stolen (#18052 F5).
    #[doc(hidden)]
    pub fn claim_pending_quit_for_idle_reader(&mut self) -> Result<(), Flow> {
        let prev_idle = self.set_read_char_idle_state(true);
        let claimed = (|| -> Result<u32, Flow> {
            if let Some(seat) = self.green_seat() {
                let key = seat.key;
                let control = std::sync::Arc::clone(seat.control());
                loop {
                    match control.claim_quit_for_idle_reader(key, &self.quit_requested) {
                        crate::emacs_core::eval::green::QuitClaim::Nothing => return Ok(0),
                        crate::emacs_core::eval::green::QuitClaim::PeerOwns(peer) => {
                            if control.is_parallel_active(peer) {
                                // A `ParallelActive` owner owns the pending C-g
                                // until it consumes it or parks/exits out of
                                // `Wait::ParallelActive` (#18352 item 4, GNU
                                // `eval.c:1887-1895`). Never use a timer to
                                // steal C-g from it: release `WorldTurn` cleanly
                                // if an era is open so the owner can run, then
                                // leave `quit_requested` pending for that owner.
                                let in_era = self
                                    .green_seat()
                                    .and_then(|seat| seat.baton_ref())
                                    .is_some_and(crate::emacs_core::eval::world::TurnRight::is_era);
                                if in_era {
                                    self.green_fairness_slice(std::time::Duration::from_millis(1))?;
                                } else {
                                    std::thread::yield_now();
                                }
                                return Ok(0);
                            } else {
                                self.green_yield_to_runnable_peer_if_any()?;
                            }
                        }
                        crate::emacs_core::eval::green::QuitClaim::MainOwns { presses } => {
                            return Ok(presses);
                        }
                    }
                }
            } else {
                Ok(self.quit_requested.take_owned_pending())
            }
        })();
        // Always clear `idle_in_read_char` BEFORE `record_quit_interrupts`:
        // on a controlling TTY with >= 2 presses, `record_quit_interrupts`
        // invokes emergency auto-save (`auto-save-hook`) / abort Lisp, which
        // must NEVER run while marked idle (#18052 SF3).
        self.set_read_char_idle_state(false);
        struct RestoreIdleGuard<'a> {
            ctx: &'a mut Context,
            prev_idle: bool,
        }
        impl Drop for RestoreIdleGuard<'_> {
            fn drop(&mut self) {
                self.ctx.set_read_char_idle_state(self.prev_idle);
            }
        }
        let guard = RestoreIdleGuard {
            ctx: self,
            prev_idle,
        };
        let presses = claimed?;
        if presses != 0 {
            guard.ctx.record_quit_interrupts(presses);
        }
        Ok(())
    }

    /// Read the live effective value of `inhibit-quit` through the variable
    /// system for this owner and current buffer (#18052 r7 R4).
    ///
    /// In live Emacs `inhibit-quit` is a built-in `DEFVAR_LISP` variable that
    /// cannot be unbound (`(makunbound 'inhibit-quit)` signals an error like
    /// GNU 31.1 `src/data.c:767-790`), so the `Bound` arm is always taken.
    /// In reduced test harnesses (`Context::new_minimal_vm_harness`) that do
    /// not seed `inhibit-quit` in the obarray, fall back to `self.inhibit_quit`.
    #[inline]
    #[doc(hidden)]
    pub fn is_inhibit_quit_live(&self) -> bool {
        match self.find_symbol_value_by_id(self.inhibit_quit_symbol) {
            Ok(super::SymbolValueLookup::Bound(value)) => !value.is_nil(),
            Ok(super::SymbolValueLookup::Unbound) | Err(_) => !self.inhibit_quit.is_nil(),
        }
    }

    /// GNU `QUITP`: true only when a quit would be signaled right now for THIS
    /// owner (`!NILP(Vquit_flag) && NILP(Vinhibit_quit)`, plus non-TTY 3rd-`C-g`
    /// break via the ONE [`Self::decide_pending_quit_now`] function, #18052 r7 R2+R4).
    #[inline]
    #[doc(hidden)]
    pub fn quit_pending(&self) -> bool {
        if !self.quit_flag.is_nil() && !self.is_inhibit_quit_live() {
            return true;
        }
        matches!(
            self.decide_pending_quit_now(),
            neovm_value::quit::QuitPollDecision::DrainAndSignal
        )
    }

    /// Canonical GNU `Vquit_flag = value` write (#18052 r6 F2/F4): delegates
    /// to [`QuitRequest::overwrite_owned`] (one rule, one place) and writes
    /// the raw backing slot + mirror + attention word.
    #[inline(always)]
    #[doc(hidden)]
    pub fn overwrite_owned_quit_flag(&mut self, value: Value) {
        let raw_was_nil = self.quit_flag.is_nil();
        let _ = self.quit_requested.overwrite_owned(raw_was_nil);
        self.set_quit_flag_raw_value(value);
    }

    /// Test-only alias for [`Self::overwrite_owned_quit_flag`]; production
    /// code must use `overwrite_owned_quit_flag` (#18052 r6).
    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn set_quit_flag_value(&mut self, value: Value) {
        self.overwrite_owned_quit_flag(value);
    }

    /// Clear Main's already-claimed raw `quit-flag` immediately after
    /// `claim_pending_quit_for_idle_reader` converts it into an unread
    /// `quit-char` event (never touching a `ParallelActive` peer's press or a
    /// subsequent queued `C-g`).
    #[inline(always)]
    #[doc(hidden)]
    pub fn clear_claimed_quit_flag_for_unread_quit_char(&mut self) {
        self.set_quit_flag_raw_value(Value::NIL);
    }

    /// Update only the raw `quit-flag` backing slot + per-Context mirror
    /// without touching `QuitRequest` or `force_quit_count` (crate-internal
    /// primitive behind `overwrite_owned_quit_flag`, `record_quit_interrupts`,
    /// `UnwindQuitScope`, and `read_char` single-press clearing).
    #[inline(always)]
    pub(crate) fn set_quit_flag_raw_value(&mut self, value: Value) {
        self.quit_flag = value;
        self.refresh_attention();
        if let Some(projection) = self.obarray.thread_projection_of(self.quit_flag_symbol)
            && let Some(slab) = self.owner.slab_mut()
            && slab
                .slot(projection.index(), super::owner_bindings::Channel::Default)
                .value()
                .is_some()
        {
            slab.set_slot(
                projection.index(),
                super::owner_bindings::Channel::Default,
                super::owner_bindings::SlotState::Bound(super::owner_bindings::SlotValue::new(
                    value,
                )),
            );
            return;
        }
        self.obarray.set_canonical_value_raw(
            neovm_value::symbol::CanonicalAccess::STORAGE,
            self.quit_flag_symbol,
            value,
        );
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn set_inhibit_quit_value(&mut self, value: Value) {
        self.inhibit_quit = value;
        self.store_variable(self.inhibit_quit_symbol, value);
    }

    /// Run GNU `Fdo_auto_save (Qt, Qnil)` during controlling-TTY emergency
    /// escape (`src/keyboard.c:12671`).
    ///
    /// `builtin_do_auto_save` owns GNU's `oquit` save/clear/restore on normal
    /// return (`src/fileio.c:6355-6356,6512`). Any escaping nonlocal `Flow`
    /// (for example a `throw` out of `auto-save-hook`) is deliberately
    /// contained here so control stays inside the emergency-escape prompt loop
    /// and always finishes re-initializing the TTY rather than unwinding out
    /// of cooked mode.
    #[doc(hidden)]
    pub fn run_emergency_auto_save(&mut self) {
        let _ = crate::emacs_core::eval::auto_save_hooks::do_auto_save(self, Value::T, Value::NIL);
    }

    /// Run GNU `emacs_abort ()` -> `terminate_due_to_signal (SIGABRT, 40)`
    /// (`src/sysdep.c:2401`, `src/emacs.c:441-483`, `shut_down_emacs` `:3104-3160`).
    ///
    /// When `attempt-orderly-shutdown-on-fatal-signal` is non-nil (and no fatal
    /// abort is already in progress), runs GNU's orderly shutdown:
    /// 1. `Vrun_hooks = Qnil`, `Vinhibit_redisplay = Qt` (`enter_shut_down`);
    /// 2. `"Fatal error 6: Aborted\n"` on foreground controlling-TTY stderr;
    /// 3. `inhibit_sentinels = 1` + `kill_buffer_processes` (`shutdown_processes_for_exit`);
    /// 4. `Fdo_auto_save (Qt, Qnil)` (`auto_save_hooks::do_auto_save`);
    /// 5. `unlock_all_files` (`unlock_all_files_for_shutdown`);
    /// 6. `emacs_backtrace (40)` and `SIG_DFL` + `raise(SIGABRT)`.
    #[doc(hidden)]
    pub fn run_emergency_abort(&mut self) -> ! {
        // Note: GNU's `fatal_error_in_progress` is process-wide across all
        // fatal signal handlers; this latch guards only re-entry into
        // `run_emergency_abort` (so a `SIGTERM` arriving during abort's
        // auto-save could still reach `maybe_quit_slow` -> `builtin_kill_emacs`
        // until a shared process-wide fatal-phase latch unifies both paths).
        static FATAL_ABORT_IN_PROGRESS: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);

        let sym = neovm_value::intern::intern("attempt-orderly-shutdown-on-fatal-signal");
        let orderly = !self.variable_value_or_nil(sym).is_nil();
        let mut ran_orderly = false;
        if orderly && !FATAL_ABORT_IN_PROGRESS.swap(true, std::sync::atomic::Ordering::AcqRel) {
            ran_orderly = true;
            let _ = self.run_shut_down_emacs_core(ShutdownFlowPolicy::Contain, |_| {
                crate::emacs_core::eval::input_hooks::write_fatal_abort_diagnostic();
            });
        }
        crate::emacs_core::eval::input_hooks::terminate_with_abort(ran_orderly)
    }

    /// Apply `presses` quit-character interrupts following GNU Emacs
    /// `handle_interrupt` (`src/keyboard.c:12622-12720`):
    ///
    /// ```c
    /// if (!NILP (Vquit_flag) && get_named_terminal (dev_tty))
    ///   { /* reset_all_sys_modes, sys_suspend, resume prompts, init_all_sys_modes */ }
    /// else
    ///   {
    ///     int count = NILP (Vquit_flag) ? 1 : force_quit_count + 1;
    ///     force_quit_count = count;
    ///     if (count == 3)
    ///       Vinhibit_quit = Qnil;
    ///     Vquit_flag = Qt;
    ///   }
    /// ```
    ///
    /// Scope note: Neomacs checks `quit_requested` at evaluator safe points
    /// (`maybe_quit_slow` / `read_char`) rather than from an async `SIGINT`
    /// signal handler, so Rust code wedged without reaching a quit poll cannot
    /// be escaped this way (same limitation as the 1st `C-g`).
    #[doc(hidden)]
    pub fn record_quit_interrupts(&mut self, presses: u32) {
        self.record_quit_interrupts_inner(presses, true);
    }

    fn record_quit_interrupts_inner(&mut self, presses: u32, try_tty_escape: bool) {
        for _ in 0..presses {
            if try_tty_escape
                && !self.quit_flag.is_nil()
                && crate::emacs_core::eval::input_hooks::try_controlling_tty_emergency_escape(self)
            {
                continue;
            }
            let count = self
                .quit_requested
                .record_force_quit_press(self.quit_flag.is_nil());
            if count == 3 {
                self.set_inhibit_quit_value(Value::NIL);
            }
            if self.quit_flag != Value::T {
                self.set_quit_flag_raw_value(Value::T);
            }
        }
    }

    #[doc(hidden)]
    pub fn quit_char(&self) -> i64 {
        *self.quit_char
    }

    #[doc(hidden)]
    pub fn set_quit_char(&mut self, quit: i64) {
        let masked = quit & 0o377;
        *self.quit_char = masked;
        self.quit_requested.set_quit_char(masked);
    }

    #[doc(hidden)]
    pub fn event_is_quit_char(&self, event: &Value) -> bool {
        event.as_fixnum() == Some(*self.quit_char)
    }

    /// True when a quit-char interrupt is pending that `read_char` should
    /// synthesize as `quit-char` (GNU `src/keyboard.c:4097-4100,2805-2806`).
    ///
    /// Excludes `while-no-input`'s `throw-on-input` sentinel and `'kill-emacs`,
    /// which are handled by `process_quit_flag` rather than returned as a key.
    #[doc(hidden)]
    pub fn has_pending_quit_char_for_read_char(&self) -> bool {
        if self.quit_requested.owned_pending() != 0 {
            // While an active parallel owner (`Wait::ParallelActive`) owns the
            // pending cross-thread C-g (e.g. holding `inhibit-quit = t` for
            // >25 ms), do NOT cut `read_char`'s wait short — let Main stay
            // parked so the owner keeps its C-g until it consumes it or parks/
            // exits (`begin_parallel_wait`/`unregister_parallel` call
            // `notify_select()` to wake Main if it stays unconsumed).
            let parallel_peer_owns = self
                .owner
                .slab()
                .and_then(|slab| slab.green_seat())
                .is_some_and(|seat| seat.control().has_parallel_active_peer(seat.key));
            if !parallel_peer_owns {
                return true;
            }
        }
        let quit_flag = self.raw_quit_flag_value();
        if quit_flag.is_nil() {
            return false;
        }
        let symbol_mode = self.symbol_mode();
        if quit_flag.as_symbol_id(symbol_mode) == Some(self.kill_emacs_symbol) {
            return false;
        }
        let throw_on_input = self.variable_value_or_nil(self.throw_on_input_symbol);
        !(!throw_on_input.is_nil() && equal_value(&quit_flag, &throw_on_input, 0))
    }

    /// Record a physical `quit-char` event consumed by `read_char` (`TtyByte`,
    /// `TtyCharacter`, or `KeyPress`).
    ///
    /// The input bridge raises `quit_requested` eagerly when enqueuing a
    /// default `C-g` so busy Lisp can be interrupted before `read_char` runs.
    /// Consuming one matching bridge unit here reconciles with that eager
    /// press so a single physical `C-g` is never counted twice — neither when
    /// `read_char` runs before `maybe_quit`, nor when `maybe_quit` has already
    /// drained the bridge raise into `quit-flag`.
    #[doc(hidden)]
    pub fn request_quit_from_keyboard_input(&mut self) {
        let consumed_bridge = self.quit_requested.consume_one_owned();
        if consumed_bridge || self.quit_flag.is_nil() {
            self.record_quit_interrupts(1);
        }
    }

    /// GNU `read_char` (`src/keyboard.c:2809-2812`): when returning `quit-char`
    /// while `inhibit-quit` is non-nil, clear `quit-flag` (preserving
    /// `while-no-input`'s `throw-on-input` sentinel) so `read-event` /
    /// `read-char` under `inhibit-quit` returns `7` without leaving
    /// `quit-flag` set or tripping `force_quit_count` on repeated reads.
    #[doc(hidden)]
    pub fn clear_quit_flag_after_read_char_under_inhibit_quit(&mut self) {
        let throw_on_input = self.variable_value_or_nil(self.throw_on_input_symbol);
        let quit_flag = self.raw_quit_flag_value();
        let is_while_no_input =
            !throw_on_input.is_nil() && equal_value(&quit_flag, &throw_on_input, 0);
        if !quit_flag.is_nil() && !is_while_no_input {
            self.set_quit_flag_raw_value(Value::NIL);
        }
    }

    #[doc(hidden)]
    pub fn clear_quit_flag_after_read_key_sequence_event(&mut self, event: &Value) {
        let throw_on_input = self.variable_value_or_nil(self.throw_on_input_symbol);

        let quit_flag = self.raw_quit_flag_value();
        // while-no-input is active iff `throw-on-input` is non-nil AND the
        // pending quit equals it; in that case leave BOTH the flag and the
        // atomic alone so while-no-input can still bail out.
        let is_while_no_input =
            !throw_on_input.is_nil() && equal_value(&quit_flag, &throw_on_input, 0);

        // GNU `read_key_sequence` (`src/keyboard.c:11349`) unconditionally
        // clears `Vquit_flag = Qnil` after `read_char` returns a key, so a
        // synthesized `quit-char` (even after `keyboard-translate-table`
        // translation) is consumed as a key rather than firing a second quit.
        if !quit_flag.is_nil() && !is_while_no_input {
            self.set_quit_flag_raw_value(Value::NIL);
        }

        // Only consume a still-pending `quit_requested` when this event itself
        // is `quit-char` (covering synthetic test paths that push `unread_events`
        // alongside `quit_requested.request()`). Do NOT clear `quit_requested`
        // for non-quit keys: under single representation, `quit_requested` is
        // the sole copy of a later physical `C-g`.
        if self.event_is_quit_char(event) && !is_while_no_input {
            let _ = self.quit_requested.consume_one_owned();
        }
    }

    #[doc(hidden)]
    pub fn input_pending_filter(&self) -> neovm_value::system_vocab::input::InputPendingFilter {
        let configured = self
            .builtin_var_value(INPUT_PENDING_FILTER_EVENTS.id())
            .unwrap_or(Value::T)
            .is_truthy();
        neovm_value::system_vocab::input::InputPendingFilter::from_filter_events_variable(
            configured,
        )
    }

    /// GNU's `track_mouse` (`DEFVAR_LISP`, `src/keyboard.c:14134`), which every
    /// terminal back-end dereferences as a bare global -- `src/term.c:3465`,
    /// `src/androidterm.c:558`, `src/haikuterm.c:425`, `src/w32fns.c:5118`.
    ///
    /// The swap-in makes that global the *current buffer's* binding whenever a
    /// buffer has localised it (dframe, dictionary and gud all do), so the read
    /// names the buffer. Ledger 196.
    #[doc(hidden)]
    pub fn track_mouse_enabled(&self) -> bool {
        // GNU DEFVAR_LISP `track-mouse`. Every pending-input query reads it;
        // the by-name spelling re-interned it at each probe.
        static TRACK_MOUSE: WellKnown = WellKnown::TrackMouse;
        self.variables()
            .value_in_buffer(self.edit.buffers.current_buffer(), TRACK_MOUSE.id())
            .unwrap_or(Value::NIL)
            .is_truthy()
    }

    #[doc(hidden)]
    pub fn should_ignore_while_no_input_symbol(&self, ignore_symbol: &str) -> bool {
        // GNU DEFVAR_LISP `while-no-input-ignore-events`, read per queried
        // event; see `track_mouse_enabled` for the fixed-spelling rationale.
        static WHILE_NO_INPUT_IGNORE_EVENTS: WellKnown = WellKnown::WhileNoInputIgnoreEvents;
        let symbol_mode = self.symbol_mode();
        let ignore_list = self
            .builtin_var_value(WHILE_NO_INPUT_IGNORE_EVENTS.id())
            .unwrap_or(Value::NIL);
        neovm_value::value::list_to_vec(&ignore_list)
            .into_iter()
            .flatten()
            .any(|value| value.is_symbol_named(ignore_symbol, symbol_mode))
    }

    #[doc(hidden)]
    pub fn has_pending_command_input_for_query(&self) -> bool {
        let filter = self.input_pending_filter();
        self.command_loop
            .keyboard
            .has_pending_command_input_for_query(
                filter,
                self.track_mouse_enabled(),
                |symbol| self.should_ignore_while_no_input_symbol(symbol),
                self.symbol_mode(),
            )
    }

    #[doc(hidden)]
    pub fn has_pending_frontend_input_with_configured_filter(&self) -> bool {
        self.has_frontend_input(super::frontend_events::FrontendInputQuery::Pending(
            neovm_value::system_vocab::input::InputPendingFilter::ConfiguredIgnoreList,
        ))
    }

    #[doc(hidden)]
    pub fn has_frontend_input(&self, query: super::frontend_events::FrontendInputQuery) -> bool {
        self.command_loop.keyboard.pending_input_events.has_input(
            query,
            self.track_mouse_enabled(),
            |symbol| self.should_ignore_while_no_input_symbol(symbol),
        )
    }

    #[doc(hidden)]
    pub fn open_channel_for_module(&mut self, process: Value) -> Result<std::ffi::c_int, Flow> {
        crate::emacs_core::eval::process_hooks::open_channel_for_module(self, process)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn has_throw_on_input_poll_source(&self) -> bool {
        // GNU's evaluator-side `maybe_quit` is a cheap flag/signal check; the
        // input path sets `quit-flag` when real keyboard input is available.
        // Neomacs has to poll the host channel for `throw-on-input`, but only
        // when such a channel exists or the command loop is interactive.
        self.has_host_input() || !self.command_loop_noninteractive()
    }

    #[doc(hidden)]
    pub fn poll_pending_input_for_throw_on_input(&mut self) -> Result<(), Flow> {
        debug_assert!(self.has_throw_on_input_poll_source());

        if self.unwind_cleanup_depth != 0 {
            return Ok(());
        }

        let throw_on_input = self.variable_value_or_nil(self.throw_on_input_symbol);
        if throw_on_input.is_nil() {
            return Ok(());
        }

        if !self.quit_flag.is_nil() {
            return Ok(());
        }

        while self.stage_next_host_input_event_if_available()? {}

        self.try_service_leading_internal_frontend_events()?;

        if self.has_pending_frontend_input_with_configured_filter() {
            tracing::debug!(
                target: "neomacs::throw_on_input",
                ?throw_on_input,
                condition_stack_len = self.condition_stack.len(),
                specpdl_len = self.specpdl.len(),
                has_matching_catch = self.has_active_catch(&throw_on_input),
                pending_input_events = self.command_loop.keyboard.pending_input_events.len(),
                "poll_pending_input_for_throw_on_input: setting quit-flag"
            );
            self.overwrite_owned_quit_flag(throw_on_input);
        }

        Ok(())
    }

    #[doc(hidden)]
    pub fn maybe_quit_before_gc(&mut self) -> Result<(), Flow> {
        self.maybe_quit()
    }

    /// Match GNU `eval_sub` / `funcall_general`: quit check first, then GC.
    ///
    /// The remaining evaluator entry points either root their live Values
    /// explicitly or run before materializing heap-backed Values, so this path
    /// now uses exact roots rather than conservative stack scanning.
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn maybe_gc_and_quit(&mut self) -> Result<(), Flow> {
        self.maybe_quit_before_gc()?;
        if self.gc_safe_point_exact_should_collect() {
            self.gc_collect_from_current_roots_flow()?;
        }
        Ok(())
    }

    /// Match GNU `bytecode.c:op_branch`: after the bytecode loop's unsigned
    /// quit counter wraps, run `maybe_gc (); maybe_quit ();`.
    ///
    /// The wrap is one in 256 backward branches. Cold so the verified
    /// dispatch does not reserve a register for this call.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn bytecode_branch_maybe_gc_and_quit(&mut self) -> Result<(), Flow> {
        #[cfg(test)]
        BYTECODE_BRANCH_POLL_COUNT.with(|count| count.set(count.get() + 1));
        if self.gc_safe_point_exact_should_collect() {
            self.gc_collect_from_current_roots_flow()?;
        }
        // Concurrent root feeding: young data reachable only from the
        // operand stacks (a loop building a list) is otherwise invisible to
        // the concurrent marker until the STW termination fold — which then
        // pays a full young-generation mark as pause. Both tiers funnel
        // through here (the interpreter's backward branch and the native
        // loop's `neovm_jit_backedge`, whose shims have already spilled live
        // values to `bc_buf` / the root window), once per ~256 iterations.
        if neovm_value::tagged::gc::concurrent_mark_active() {
            neovm_value::tagged::gc::feed_concurrent_roots(&self.bc_buf);
            neovm_value::tagged::gc::feed_concurrent_roots(
                &self.jit_root_stack[..self.jit_root_stack_top],
            );
        }
        self.maybe_quit()
    }
}

#[cfg(test)]
#[cfg(debug_assertions)]
#[path = "tests/gc_heap_mut_closure_test.rs"]
mod gc_heap_mut_closure_tests;
