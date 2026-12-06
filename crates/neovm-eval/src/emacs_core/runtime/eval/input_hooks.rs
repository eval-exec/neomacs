//! Input wait/pending and OS-signal cold table (stage-4 W4/E10 batch 3).
//!
//! The command-input interrupt policy (`CommandLoopHost`), the OS-signal
//! latch, and the pending-signal drain stay in the core command/system layer;
//! the evaluator's read/wait paths reach them through this one cold PC2 table
//! installed by core at `Context::new_inner` and `Context::from_dump`.
//!
//! `CommandInputWaitOutcome` is plain data and lives here (TYPE-DOWN): the
//! wait implementation in `system::wait` re-exports it.
//!
//! Frequency: per special input event and per wait/quit poll — never per
//! bytecode step.

use super::*;
use neovm_value::{HookInstallError, HookInstallStatus};
use std::sync::OnceLock;

/// Why a command-input wait returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandInputWaitOutcome {
    InputPending,
    Interrupted,
    DeadlineElapsed,
}

/// Apply GNU's command-loop interrupt policy to one special input event.
pub(crate) type InterruptForInputEvent =
    fn(&mut Context, super::keyboard::InputEvent) -> Result<bool, Flow>;
/// Whether a pending OS signal is latched.
pub(crate) type OsSignalPending = fn() -> bool;
/// Take the latched termination signal, if any.
pub(crate) type TakeTerminationSignal = fn() -> Option<i32>;
/// Drain pending OS signals through the evaluator.
pub(crate) type DrainPendingOsSignals = fn(&mut Context) -> Result<(), Flow>;
/// Classify a raised `AsyncSource::OsSignal` in place for a pure-Rust leaf.
pub(crate) type PollOsSignalForLeaf = fn(Option<&str>, bool) -> neovm_value::quit::LeafOsSignalPoll;
/// The process-lifetime signal self-pipe read end for evaluator wait pollers.
pub(crate) type SignalWakePipeReadFd = fn() -> Option<i32>;
/// Drain one wake byte from the signal self-pipe.
pub(crate) type DrainSignalWakePipe = fn(i32);
/// Pure read-only check for whether an active controlling TTY terminal is
/// present for GNU's 2nd-`C-g` emergency escape (`src/keyboard.c:12622-12711`).
pub(crate) type HasControllingTtyEmergencyEscape = fn() -> bool;
/// Run GNU's controlling-TTY 2nd-`C-g` emergency escape when an active
/// controlling terminal is present (`src/keyboard.c:12622-12711`).
pub(crate) type TryControllingTtyEmergencyEscape = fn(&mut Context) -> bool;
/// Emit GNU `shut_down_emacs`'s `"Fatal error 6: Aborted\n"` diagnostic on the
/// foreground controlling TTY's stderr (`src/emacs.c:3112-3147`).
pub(crate) type WriteFatalAbortDiagnostic = fn();
/// Finish GNU `emacs_abort ()` (`src/sysdep.c:2401`, `src/emacs.c:464-483`):
/// optionally print a backtrace, then raise `SIGABRT` with `SIG_DFL`.
pub(crate) type TerminateWithAbort = fn(bool) -> !;

/// How an OS signal wakes an evaluator wait.
///
/// GNU's POSIX port writes a self-pipe so `pselect` returns. The w32 port
/// does not: `sys_select` waits in `MsgWaitForMultipleObjects`
/// (`w32inevt.c`), and GUI input sets the manual-reset event
/// `input_available` (`w32xfns.c` `notify_msg_ready`). That event is not
/// this poller's descriptor, so Windows publishes [`SignalWakeSource::Absent`].
/// The slot is present on every platform.
#[derive(Clone, Copy)]
pub enum SignalWakeSource {
    /// Process-lifetime nonblocking self-pipe.
    SelfPipe {
        read_fd: SignalWakePipeReadFd,
        drain: DrainSignalWakePipe,
    },
    /// No POSIX self-pipe. GNU w32 wakes `MsgWaitForMultipleObjects` instead.
    Absent,
}

/// The cold input-wait/OS-signal bodies eval calls.
#[derive(Clone, Copy)]
pub struct InputHooks {
    interrupt_for_input_event_if_requested: InterruptForInputEvent,
    os_signal_pending: OsSignalPending,
    take_termination_signal: TakeTerminationSignal,
    drain_pending_os_signals: DrainPendingOsSignals,
    poll_os_signal_for_leaf: PollOsSignalForLeaf,
    signal_wake: SignalWakeSource,
    has_controlling_tty_emergency_escape: HasControllingTtyEmergencyEscape,
    try_controlling_tty_emergency_escape: TryControllingTtyEmergencyEscape,
    write_fatal_abort_diagnostic: WriteFatalAbortDiagnostic,
    terminate_with_abort: TerminateWithAbort,
}

impl InputHooks {
    /// Build the one canonical descriptor core publishes.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        interrupt_for_input_event_if_requested: InterruptForInputEvent,
        os_signal_pending: OsSignalPending,
        take_termination_signal: TakeTerminationSignal,
        drain_pending_os_signals: DrainPendingOsSignals,
        poll_os_signal_for_leaf: PollOsSignalForLeaf,
        signal_wake: SignalWakeSource,
        has_controlling_tty_emergency_escape: HasControllingTtyEmergencyEscape,
        try_controlling_tty_emergency_escape: TryControllingTtyEmergencyEscape,
        write_fatal_abort_diagnostic: WriteFatalAbortDiagnostic,
        terminate_with_abort: TerminateWithAbort,
    ) -> Self {
        Self {
            interrupt_for_input_event_if_requested,
            os_signal_pending,
            take_termination_signal,
            drain_pending_os_signals,
            poll_os_signal_for_leaf,
            signal_wake,
            has_controlling_tty_emergency_escape,
            try_controlling_tty_emergency_escape,
            write_fatal_abort_diagnostic,
            terminate_with_abort,
        }
    }
}

static INPUT_HOOKS: OnceLock<InputHooks> = OnceLock::new();
static INPUT_HOOKS_IDENTITY: OnceLock<&'static InputHooks> = OnceLock::new();

/// Publish the input-wait descriptor.
///
/// Idempotent for the same descriptor; a different table is a typed refusal
/// (`HookInstallError::DifferentTable`), never a silent overwrite. Called only
/// by the one eval `install_eval_hooks` entry (E3a); core no longer calls this
/// per-table installer (peer follow-up F2).
fn live_os_signal_poll_for_active_carrier() -> neovm_value::quit::LeafOsSignalPoll {
    let Some((debug_on_event_name, throw_on_input_non_nil)) =
        super::command_loop::live_os_signal_context_for_active_carrier()
    else {
        return neovm_value::quit::LeafOsSignalPoll::AbortForPendingSignal;
    };
    (input_hooks().poll_os_signal_for_leaf)(debug_on_event_name, throw_on_input_non_nil)
}

#[must_use = "handle a conflicting input-wait publication"]
#[cold]
#[inline(never)]
pub(crate) fn install_input_hooks(
    hooks: &'static InputHooks,
) -> Result<HookInstallStatus, HookInstallError> {
    let status = neovm_value::publish_hook_table(&INPUT_HOOKS, &INPUT_HOOKS_IDENTITY, hooks)?;
    neovm_value::quit::install_controlling_tty_escape_hook(
        hooks.has_controlling_tty_emergency_escape,
    );
    neovm_value::quit::install_live_os_signal_poll_hook(live_os_signal_poll_for_active_carrier);
    Ok(status)
}

/// The installed descriptor.
///
/// Fail-closed: the read/wait paths run only after construction/dump, so a
/// missing table means the construction seam is broken; the interrupt policy
/// must never silently default.
fn input_hooks() -> &'static InputHooks {
    INPUT_HOOKS
        .get()
        .expect("input hooks install at Context construction; a test tree must arm it: test_utils::init_test_tracing / unit_harness at fixture entry")
}

/// Apply the command-loop interrupt policy to EVENT.
pub fn interrupt_for_input_event_if_requested(
    ctx: &mut Context,
    event: super::keyboard::InputEvent,
) -> Result<bool, Flow> {
    (input_hooks().interrupt_for_input_event_if_requested)(ctx, event)
}

/// Whether a pending OS signal is latched.
pub fn os_signal_pending() -> bool {
    (input_hooks().os_signal_pending)()
}

/// Take the latched termination signal, if any.
pub fn take_termination_signal() -> Option<i32> {
    (input_hooks().take_termination_signal)()
}

/// Drain pending OS signals through the evaluator.
pub fn drain_pending_os_signals(ctx: &mut Context) -> Result<(), Flow> {
    (input_hooks().drain_pending_os_signals)(ctx)
}

/// The process-lifetime signal self-pipe read end, or `None` when the
/// installed source is not a self-pipe.
pub fn signal_wake_pipe_read_fd() -> Option<i32> {
    match input_hooks().signal_wake {
        SignalWakeSource::SelfPipe { read_fd, .. } => read_fd(),
        SignalWakeSource::Absent => None,
    }
}

/// Drain one wake byte from the signal self-pipe. An absent source has no byte.
pub(crate) fn drain_signal_wake_pipe(fd: i32) {
    if let SignalWakeSource::SelfPipe { drain, .. } = input_hooks().signal_wake {
        drain(fd);
    }
}

/// Pure read-only probe for whether an active controlling TTY emergency
/// escape handler is armed (#18052 r7 R2).
pub(crate) fn has_controlling_tty_emergency_escape() -> bool {
    (input_hooks().has_controlling_tty_emergency_escape)()
}

/// Run GNU's controlling-TTY 2nd-`C-g` emergency escape when an active
/// controlling TTY terminal is present (`src/keyboard.c:12622-12711`).
pub(crate) fn try_controlling_tty_emergency_escape(ctx: &mut Context) -> bool {
    (input_hooks().try_controlling_tty_emergency_escape)(ctx)
}

/// Emit GNU `shut_down_emacs`'s `"Fatal error 6: Aborted\n"` diagnostic on
/// foreground controlling-TTY stderr (`src/emacs.c:3112-3147`).
pub(crate) fn write_fatal_abort_diagnostic() {
    (input_hooks().write_fatal_abort_diagnostic)()
}

/// Finish GNU `emacs_abort ()` (`src/sysdep.c:2401`, `src/emacs.c:464-483`).
pub(crate) fn terminate_with_abort(print_backtrace: bool) -> ! {
    (input_hooks().terminate_with_abort)(print_backtrace)
}
