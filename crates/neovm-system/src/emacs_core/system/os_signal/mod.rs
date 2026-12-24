//! GNU's OS signal dispositions, and the one rule that decides their shape:
//! **what a signal handler is allowed to touch.**
//!
//! Before this module, `grep -rn 'sigaction|signal_hook|SIGWINCH|SIGINT'` over
//! `neovm-core`, `neomacs-bin`, `neomacs-display-runtime` and `neovm-worker`
//! returned **zero production hits** (ledger 180 §2, ledger 184).  This port
//! installed no OS signal handler at all, so every signal whose default
//! disposition is `Term` simply killed the editor.  Measured, `-Q --batch`,
//! at a process spinning in pure Lisp:
//!
//! ```text
//!              GNU 31.0.90                     this port, before
//!   SIGUSR2    rc=0, debug-on-quit t           rc=140, killed
//!   SIGUSR1    rc=0, nothing armed             rc=138, killed
//! ```
//!
//! # What GNU installs, and where
//!
//! `init_signals` (src/sysdep.c) is called from `main` after the image is in
//! memory, and its user-signal tail is:
//!
//! ```c
//!   /* SIGUSR1 and SIGUSR2 are used internally by the android_select
//!      function.  */
//!   #if !defined HAVE_ANDROID
//!   #ifdef SIGUSR1
//!     add_user_signal (SIGUSR1, "sigusr1");
//!   #endif
//!   #ifdef SIGUSR2
//!     add_user_signal (SIGUSR2, "sigusr2");
//!   #endif
//!   #endif
//! ```
//!
//! and `add_user_signal` (src/keyboard.c:8464-8483) ends with
//!
//! ```c
//!   emacs_sigaction_init (&action, deliver_user_signal);
//!   sigaction (sig, &action, 0);
//! ```
//!
//! # What a handler may legitimately do -- the whole design input
//!
//! GNU states the rule in the comment block above `handle_child_signal`
//! (src/process.c:7666-7688), and enforces it with a bug report inlined into
//! `child_signal_notify` (:7616-7650):
//!
//! ```text
//!    ** WARNING: this can be called during garbage collection.        /* :7673-7675 */
//!    ** Malloc WARNING: This should never call malloc either directly
//!    or indirectly; if it does, that is a bug.                        /* :7687-7688 */
//!
//!      But this calls `emacs_perror', which in turn invokes a localized
//!      version of strerror, which is not reentrant and must not be
//!      called within a signal handler:
//!        __lll_lock_wait_private () ... malloc () ... strerror_l () ...
//!      So we no longer check errors of emacs_write here.              /* :7630-7649 */
//! ```
//!
//! What survives at the bottom of GNU's handler is one
//! `emacs_write (fd, &dummy, 1)` to a self-pipe.  A fourth constraint is one
//! file over: `deliver_process_signal` (src/sysdep.c:1729-1751) exists because
//! *"POSIX says any thread can receive a signal that is associated with a
//! process"*, and forwards to the main thread with `pthread_kill`.
//!
//! # Why that makes the design, in a port with a render thread
//!
//! GNU's own `handle_user_signal` (src/keyboard.c:8487-8521) is **not**
//! restricted to the async-signal-safe list: it reads `Vdebug_on_event`,
//! calls `SSDATA (SYMBOL_NAME (...))` and writes four Lisp globals.  GNU can
//! do that only because `deliver_process_signal` has already forwarded the
//! signal to the thread that owns those globals.
//!
//! This port cannot forward.  Its Lisp state lives in a `&mut Context` owned
//! by the Lisp thread; there is no `pthread_kill`-shaped way to hand a
//! `&mut Context` to a handler, and a handler that reached the interpreter
//! from the render thread, a worker or the WPE `GMainContext` would be a data
//! race rather than a lock-order problem.  So the split is drawn one step
//! earlier than GNU draws it:
//!
//! * **the handler** does only what GNU's SIGCHLD handler does at its very
//!   bottom -- bump a lock-free counter and write one byte to a self-pipe.
//!   Both are on the POSIX.1-2024 §2.4.3 async-signal-safe list.  It is
//!   therefore correct on *any* thread, which is why this port needs no
//!   analogue of `FORWARD_SIGNAL_TO_MAIN_THREAD`.
//! * **`handle_user_signal`'s body** runs on the Lisp thread at the next safe
//!   point, [`drain_pending_os_signals`], which is where a `&mut Context`
//!   exists.
//!
//! # The type-level part: there is no place to write handler code
//!
//! The bad state this module exists to rule out is "a handler that can touch
//! a non-async-signal-safe thing".  It is made unrepresentable by leaving the
//! handler with nothing to be extended by:
//!
//! * [`HandledSignal`] is a closed, `#[repr(usize)]`, data-only enum whose
//!   `ALL` is declared with length `COUNT` derived from the last discriminant,
//!   so a variant that is not listed is a compile error (ledger 177's
//!   `post_image_init.rs` and ledger 180's `child_status.rs` shape).
//! * [`InstalledDisposition`] is **data, not code**: it carries GNU's
//!   `add_user_signal` NAME and nothing callable.  There is no per-signal
//!   handler hook, no function pointer and no closure anywhere in this
//!   module, so adding a signal adds a citation and a name -- never a line
//!   that runs in signal context.
//! * the one `extern "C"` handler is private, total over `HandledSignal`, and
//!   takes an [`AsyncSignalScope`]: a `!Send`/`!Sync` capability token with no
//!   public constructor whose only two methods are the two POSIX-listed
//!   operations.  **No method on it takes or returns a `Value`**, so a handler
//!   body that reached the interpreter would not type-check.
//!
//! The honest limit of that guarantee is worth stating: Rust lets any function
//! reach a `static`, so this is not a proof that no future author could lock a
//! mutex in signal context.  What it does buy is that the per-signal surface
//! is data and the code is written once -- the unsafe spelling is absent from
//! the type the way `child_status.rs` keeps `waitpid` out of `SweepableChild`.
//!
//! # Where the drain runs, and why that is GNU's own hot path
//!
//! GNU's safe point checks a `volatile bool` next to the quit flag:
//!
//! ```c
//!   /* src/lisp.h:3879, 3896-3900 */
//!   extern bool volatile pending_signals;
//!   INLINE void
//!   maybe_quit (void)
//!   {
//!     if (!NILP (Vquit_flag) || pending_signals)
//!       probably_quit ();
//!   }
//! ```
//!
//! so [`pending`] is one relaxed `'static` load in `Context::maybe_quit`'s
//! fast path -- exactly the shape and exactly the cost GNU pays, and the same
//! shape this port already uses for the Lisp profiler's watchdog flag.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

mod platform;

std::cfg_select! {
    unix => {
        mod unix;
        use unix as sys;
        pub use unix::drain_wake_pipe;
        #[cfg(any(test, feature = "test-support"))]
        pub use unix::test_support;
    }
    _ => {
        mod stub;
        use stub as sys;
    }
}

/// One of the OS signals this port installs a disposition for.
///
/// The list is closed and mechanically derivable: `grep -n 'add_user_signal ('
/// src/sysdep.c` gives exactly the two user-signal calls.  Every other signal
/// GNU names in `init_signals` is unclaimed here and recorded as such in
/// ledger 184 -- SIGWINCH, SIGINT and SIGPIPE are all still in the
/// hole ledger 180 §9.6 opened. SIGTERM/SIGHUP instead use GNU's fatal-signal
/// path: capture the numeric status, then call kill-emacs at a safe point.
///
/// **SIGCHLD is not a `HandledSignal`**: GNU registers it with
/// `catch_child_signal` rather than `add_user_signal`, and its Lisp-visible
/// work is the child record, not a user event. It has its own private,
/// flag-writing handler installed by [`install`]:
///
/// * GNU's `handle_child_signal` (src/process.c:7734-7763) walks the process
///   alist and reaps every changed child. That walk cannot run in signal
///   context here: the process table is a `HashMap` owned by the Lisp thread,
///   and iterating it allocates, which GNU's own two warnings above the
///   handler forbid.
/// * The handler therefore only stores one relaxed atomic
///   ([`note_child_signal`]). `ProcessManager::reap_observed_child` turns the
///   latch into GNU's one-child `waitpid (WNOHANG | WUNTRACED | WCONTINUED)`
///   record at an observation, and the wait's full walk clears the latch.
///   This restores GNU's timing: an observation before the delivery sees the
///   stale status, so a caller's await loop still enters its wait (ledger
///   180's sentinel-in-the-let shape), while a pure spin that outlives the
///   delivery sees `exit` (ledger 180 §9.1-9.2, ledger 184 rows 2-3).
/// * `note_child_signal` writes one byte to the process-lifetime self-pipe
///   (`SELF_PIPE_WRITE_FD`, matching GNU `child_signal_notify`,
///   `src/process.c:7640-7652`) in addition to setting `CHILD_SIGNAL_SEEN`,
///   saving and restoring `errno`. That wakes the wait poller immediately for
///   stop, continue, and exit on every Unix (Linux, macOS, BSD) without
///   relying on a periodic 100ms timer clamp; on Linux, `pidfd` continues to
///   provide an independent exit wake when `SIGCHLD` is disarmed in tests.
/// * `catch_child_signal` (src/process.c:8645-8662) also preserves the handler
///   it replaces and calls it from `handle_child_signal`'s last line
///   (`lib_child_handler (sig)`, :7657, :7769), which keeps Glib's or
///   GNUstep's own child tracking working. [`install_child_signal_flag`] makes
///   the same swap and [`note_child_signal`] chains the preserved handler.
///   Ledger 208 had removed the disposition; this is the entry for re-adding
///   it, with that source citation, rather than only the flag write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum HandledSignal {
    /// `add_user_signal (SIGUSR1, "sigusr1")`.
    Sigusr1 = 0,
    /// `add_user_signal (SIGUSR2, "sigusr2")`.  This is `debug-on-event`'s
    /// default value (src/keyboard.c:14358-14367).
    Sigusr2,
}

/// Where the Lisp thread may act on a delivered signal.
///
/// GNU has two such places and they are different functions with different
/// bodies, which is the distinction ledger 193 collapsed:
///
/// * `process_pending_signals` (src/keyboard.c:8367-8372) --
///   `pending_signals = false; handle_async_input (); do_pending_atimers ();`.
///   `grep -c status_notify` over it is **0**.  It is reached from
///   `maybe_quit` (src/lisp.h:3896-3900 -> `probably_quit`,
///   src/eval.c:1868-1876), so it runs in the middle of arbitrary Lisp, and
///   nothing it does can be observed by a Lisp program.
/// * `wait_reading_process_output`'s `status_notify` calls
///   (src/process.c:5554, :5854), which run sentinels.
///
/// A disposition whose work is invisible to Lisp belongs at the first; one
/// whose work ends in a sentinel belongs at the second.  Putting the second
/// kind at the first is what made a sentinel run after its caller's `let` had
/// unwound (ledger 198).
///
/// The `match` in [`InstalledDisposition::drain_site`] is exhaustive, so a
/// third disposition cannot be added without deciding -- and citing -- which
/// of GNU's two safe points is its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SignalDrainSite {
    /// GNU `process_pending_signals`, reached from `maybe_quit`.
    MaybeQuit,
}

impl HandledSignal {
    /// Derived from the last discriminant, so a variant missing from
    /// [`Self::ALL`] is a compile error rather than a silent omission.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const COUNT: usize = Self::Sigusr2 as usize + 1;

    /// Every logical signal implemented by this module.  Platform ownership
    /// is a separate projection; see [`supported_signals`].
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const ALL: [Self; Self::COUNT] = [Self::Sigusr1, Self::Sigusr2];

    /// `file:line` of the install in the GNU tree.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn gnu(self) -> &'static str {
        match self {
            Self::Sigusr1 => "src/sysdep.c, init_signals: add_user_signal (SIGUSR1, \"sigusr1\")",
            Self::Sigusr2 => "src/sysdep.c, init_signals: add_user_signal (SIGUSR2, \"sigusr2\")",
        }
    }

    /// What the Lisp thread does with a delivery -- **data only**.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn disposition(self) -> InstalledDisposition {
        match self {
            Self::Sigusr1 => InstalledDisposition::UserSignal {
                lisp_name: "sigusr1",
            },
            Self::Sigusr2 => InstalledDisposition::UserSignal {
                lisp_name: "sigusr2",
            },
        }
    }
}

/// Signals this target permits the editor to own.
///
/// This is deliberately distinct from [`HandledSignal::ALL`]: Windows has no
/// POSIX signal capability, while GNU reserves SIGUSR1/SIGUSR2 on Android for
/// `android_select` and still permits SIGCHLD process notification.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const fn supported_signals() -> &'static [HandledSignal] {
    platform::SUPPORTED_SIGNALS
}

/// What a delivered signal means to Lisp.
///
/// Deliberately data and not a callback: see the module docs.  A second
/// disposition (SIGWINCH's `change_frame_size`, SIGCHLD's `handle_child_signal`
/// sweep) is a new variant plus one arm in [`drain_pending_os_signals`], and
/// still no new code in signal context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum InstalledDisposition {
    /// GNU's `add_user_signal (sig, NAME)`: the delivery becomes either a
    /// debugger entry or a `USER_SIGNAL_EVENT` carrying `NAME`, decided by
    /// `handle_user_signal` (src/keyboard.c:8487-8521).
    UserSignal { lisp_name: &'static str },
}

impl InstalledDisposition {
    /// Which of GNU's two safe points does this disposition's work.
    ///
    /// The two arms are not a preference; each is read out of GNU:
    ///
    /// * `handle_user_signal`'s non-debugger arm ends `p->npending++;
    ///   pending_signals = true;` (src/keyboard.c:8511-8512), and
    ///   `pending_signals` is exactly what `maybe_quit` tests.
    /// * `handle_child_signal` never touches `pending_signals` -- `grep -n
    ///   'pending_signals = ' src/*.c` returns eleven lines and not one is in
    ///   `process.c`.  Its wake is `child_signal_notify` (:7766-7767), a byte
    ///   on a self-pipe that only the `select` inside
    ///   `wait_reading_process_output` is watching, and its notification is
    ///   that function's `status_notify` (:5554, :5854).
    ///
    /// So the routing is GNU's own wiring, not a judgement call: the two
    /// signals reach the Lisp thread through two different flags in GNU, and
    /// ledger 193's defect was giving them one.
    pub(crate) const fn drain_site(self) -> SignalDrainSite {
        match self {
            Self::UserSignal { .. } => SignalDrainSite::MaybeQuit,
        }
    }
}

/// The disposition that was in place before this port installed its own.
///
/// GNU works around exactly one library that claims a signal Emacs also wants
/// (`lib_child_handler`, src/process.c:7654-7660, for Glib's SIGCHLD).  This
/// records the same fact for the signals installed here, so "nothing else
/// wanted them" is a measurement rather than an assumption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum PreviousDisposition {
    /// `SIG_DFL` -- for SIGUSR1/2 that means `Term`, which is the bug.
    Default,
    /// `SIG_IGN`.
    Ignored,
    /// Some other handler was already installed.
    Handler,
    /// `sigaction` could not report it.
    Unknown,
}

/// What [`install`] did, so the install is inspectable rather than assumed.
#[derive(Debug)]
#[doc(hidden)]
pub struct InstallReport {
    previous: [PreviousDisposition; HandledSignal::COUNT],
    installed: [bool; HandledSignal::COUNT],
    /// The owned self-pipe, or `None` on a target without POSIX signals.
    /// On Unix setup failure aborts startup rather than losing idle wakeups.
    ///
    /// Registered by ProcessWaitBackend, including for an idle daemon. EINTR
    /// alone is insufficient: polling retries interrupted waits internally.
    /// The handler's nonblocking write returns that wait even when the signal
    /// lands on another thread. Pending atomics, not bytes, own delivery counts.
    wake_pipe: Option<platform::WakePipe>,
}

impl InstallReport {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn previous(&self, signal: HandledSignal) -> PreviousDisposition {
        self.previous[signal as usize]
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn installed_count(&self) -> usize {
        self.installed.iter().filter(|done| **done).count()
    }

    /// The process-lifetime self-pipe read end for evaluator wait pollers.
    /// `None` on a target without POSIX signals.
    pub fn self_pipe_read_fd(&self) -> Option<libc::c_int> {
        self.wake_pipe
            .as_ref()
            .and_then(platform::WakePipe::read_fd)
    }
}

// ---------------------------------------------------------------------------
// The async-signal-safe half.  Everything below this line runs in signal
// context; everything it may touch is declared here and nowhere else.
// ---------------------------------------------------------------------------

/// Per-signal delivery counter, GNU's `p->npending` (src/keyboard.c:8456,
/// bumped at :8511).
///
/// `AtomicU32` rather than `sig_atomic_t` because a lock-free atomic RMW is
/// what makes the count correct when the signal lands on the render thread.
/// `AtomicU32::fetch_add` compiles to `lock xadd` on this target and takes no
/// lock; `the_pending_counters_are_lock_free` asserts the stable spelling of
/// that fact, `cfg!(target_has_atomic = "32")`, because an atomic that fell
/// back to `core`'s lock would put a lock in signal context.
static PENDING: [AtomicU32; HandledSignal::COUNT] =
    [const { AtomicU32::new(0) }; HandledSignal::COUNT];

/// Set by the private SIGCHLD handler; read by child-status observations.
///
/// GNU's `handle_child_signal` reaps the child at signal delivery. This port's
/// process table is a Lisp-thread-owned `HashMap`, so the handler cannot walk
/// it; the handler only latches that a delivery happened, and the observation
/// turns the latch into GNU's one-child `waitpid` record
/// (`ProcessManager::reap_observed_child`). The latch is cleared when the
/// wait's full status walk runs, so an observation before the next SIGCHLD
/// does not reap ahead of GNU's signal timing.
static CHILD_SIGNAL_SEEN: AtomicBool = AtomicBool::new(false);

/// Whether `note_child_signal` is currently installed for `SIGCHLD`.
pub(crate) fn child_signal_handler_installed() -> bool {
    sys::child_signal_handler_installed()
}

/// Whether `note_child_signal` is STILL the live kernel `SIGCHLD` disposition
/// AND wired to the process-lifetime self-pipe (`SELF_PIPE_WRITE_FD >= 0`), so
/// child stop/continue/exit transitions wake blocking wait pollers immediately
/// without a synthetic 100ms scan clamp (`#22572` L3).
///
/// Re-verifies the live `sigaction(SIGCHLD)` disposition so if a linked library
/// (e.g. Glib/GNUstep) or a test replaced `SIGCHLD` before `reclaim_child_signal`
/// ran, the caller transparently falls back to the 100ms periodic clamp.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn child_signal_wake_active() -> bool {
    sys::child_signal_wake_active()
}

/// Whether a SIGCHLD was delivered since the last full status walk.
pub(crate) fn child_signal_seen() -> bool {
    CHILD_SIGNAL_SEEN.load(Ordering::Acquire)
}

/// Clear the latch at the start of the wait's full status walk.
pub(crate) fn clear_child_signal_seen() {
    CHILD_SIGNAL_SEEN.store(false, Ordering::Release);
}

/// Re-arm the latch when a status walk skips a child with an already-pending
/// notification or harvests a non-terminal transition (stop/continue) so a
/// coalesced follow-up `SIGCHLD` is reaped on the next pass after
/// `status_notify` publishes the first transition.
pub(crate) fn mark_child_signal_seen() {
    CHILD_SIGNAL_SEEN.store(true, Ordering::Release);
}

/// Re-claim `SIGCHLD` after an external library (such as Glib's `GMainContext`
/// in WebKit/WPE) may have replaced the kernel's `SIGCHLD` handler.
pub fn reclaim_child_signal() -> bool {
    sys::reclaim_child_signal()
}

static INSTALL: OnceLock<InstallReport> = OnceLock::new();

/// Install GNU's user-signal dispositions and the self-pipe wakeup channel.
/// Idempotent; safe to call from startup or tests.
#[doc(hidden)]
pub fn install() -> &'static InstallReport {
    INSTALL.get_or_init(sys::install_once)
}

/// Install termination capture only once the host knows batch/interactive mode.
/// Process-manager construction may create the wake pipe, but must not choose
/// fatal-signal policy. GNU `maybe_fatal_sig` preserves `SIG_IGN` in batch mode.
///
/// The set is GNU's: `maybe_fatal_sig` captures SIGHUP, SIGINT and SIGTERM
/// (`src/sysdep.c:2044-2046`).
#[doc(hidden)]
pub fn install_termination(noninteractive: bool) {
    sys::install_termination(noninteractive);
}

/// Emit GNU `shut_down_emacs`'s `"Fatal error 6: Aborted\n"` diagnostic to
/// stderr when this process owns the foreground controlling TTY
/// (`src/emacs.c:3112-3147`).
pub fn write_fatal_abort_diagnostic() {
    sys::write_fatal_abort_diagnostic();
}

/// Finish GNU `emacs_abort ()` -> `terminate_due_to_signal (SIGABRT, 40)`
/// (`src/sysdep.c:2401`, `src/emacs.c:464-483`): optionally write a 40-frame
/// backtrace to stderr, then unblock `SIGABRT`, restore `SIG_DFL`, and raise
/// `SIGABRT`.
pub fn terminate_with_abort(print_backtrace: bool) -> ! {
    sys::terminate_with_abort(print_backtrace)
}

// ---------------------------------------------------------------------------
// The safe-point half (runs on the Lisp thread, where anything is allowed)
// ---------------------------------------------------------------------------

/// GNU's `pending_signals` (src/keyboard.c:105), read by `maybe_quit`
/// (src/lisp.h:3896-3900).  One relaxed `'static` load of the evaluator's
/// asynchronous-attention word, whose `OsSignal` bit it is.
#[inline(always)]
#[doc(hidden)]
pub fn pending() -> bool {
    neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .is_raised(neovm_eval::emacs_core::eval::AsyncSource::OsSignal)
}

/// Consume a captured fatal-signal request only on the evaluator thread.
#[doc(hidden)]
pub fn take_termination_signal() -> Option<i32> {
    sys::take_termination_signal()
}

/// Classify a raised `AsyncSource::TerminationSignal` or `AsyncSource::OsSignal`
/// bit in place for a pure-Rust leaf (`regex`, `dfa`, `short_literal`,
/// `suffix_literal`, `ccl`).
#[doc(hidden)]
pub fn poll_os_signal_for_leaf(
    ctx: neovm_value::quit::LeafOsSignalContext<'_>,
) -> neovm_value::quit::LeafOsSignalPoll {
    #[cfg(any(test, feature = "test-support"))]
    LEAF_OS_SIGNAL_POLL_CALLS.fetch_add(1, Ordering::Relaxed);

    if neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .is_raised(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal)
    {
        if ctx.shutdown_requested {
            let _ = take_termination_signal();
        } else if sys::poll_termination_for_leaf() {
            return neovm_value::quit::LeafOsSignalPoll::AbortForQuit;
        }
    }

    if !neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .is_raised(neovm_eval::emacs_core::eval::AsyncSource::OsSignal)
    {
        return neovm_value::quit::LeafOsSignalPoll::Continue;
    }

    neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .take(neovm_eval::emacs_core::eval::AsyncSource::OsSignal);
    if sys::has_pending_termination() {
        if ctx.shutdown_requested {
            let _ = take_termination_signal();
        } else {
            return neovm_value::quit::LeafOsSignalPoll::AbortForQuit;
        }
    }
    let mut any_queued = false;
    for &signal in supported_signals() {
        let pending_here = PENDING[signal as usize].load(Ordering::SeqCst);
        if pending_here == 0 {
            continue;
        }
        match UserSignalAction::for_signal(signal, ctx.debug_on_event_name) {
            UserSignalAction::EnterDebugger => {
                neovm_eval::emacs_core::eval::ASYNC_ATTENTION
                    .raise(neovm_eval::emacs_core::eval::AsyncSource::OsSignal);
                return neovm_value::quit::LeafOsSignalPoll::AbortForPendingSignal;
            }
            UserSignalAction::QueueEvent { .. } => {
                any_queued = true;
            }
        }
    }
    if any_queued && ctx.throw_on_input_non_nil {
        neovm_eval::emacs_core::eval::ASYNC_ATTENTION
            .raise(neovm_eval::emacs_core::eval::AsyncSource::OsSignal);
        return neovm_value::quit::LeafOsSignalPoll::AbortForPendingSignal;
    }
    neovm_value::quit::LeafOsSignalPoll::Continue
}

#[cfg(any(test, feature = "test-support"))]
static LEAF_OS_SIGNAL_POLL_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The pending count for one signal, without consuming it.
///
/// Exists because a delivery can land on a thread other than the one that
/// asked for it: `kill (getpid (), sig)` only promises delivery before it
/// returns when the kernel picks the CALLING thread, and it is free not to.
/// That is the property this module is built around -- the handler is correct
/// wherever it lands -- so the tests observe it rather than sidestepping it
/// with `raise`.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn pending_count(signal: HandledSignal) -> u32 {
    PENDING[signal as usize].load(Ordering::Acquire)
}

/// GNU's `store_user_signal_events` drain (src/keyboard.c:8546-8570): take the
/// pending counts and reset them, so a delivery is consumed exactly once.
///
/// `#[cfg(any(test, feature = "test-support"))]` on purpose, and the reason is the entry's finding rather
/// than an oversight: production does NOT take the counts wholesale.
/// [`drain_pending_os_signals`] consumes only the deliveries whose action is
/// the debugger arm and leaves the rest in `p->npending`, because the port of
/// `store_user_signal_events` -- the half that would queue a
/// `USER_SIGNAL_EVENT` for `special-event-map` -- is ledger 184's declared
/// residual.  When that lands, this becomes its drain and the attribute goes.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn take_pending() -> [u32; HandledSignal::COUNT] {
    neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .take(neovm_eval::emacs_core::eval::AsyncSource::OsSignal);
    neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .take(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal);
    let mut taken = [0u32; HandledSignal::COUNT];
    for &signal in supported_signals() {
        taken[signal as usize] = PENDING[signal as usize].swap(0, Ordering::AcqRel);
    }
    taken
}

/// GNU's `handle_user_signal` body (src/keyboard.c:8487-8521), as a decision
/// over data.
///
/// GNU makes this decision *in the handler*, which it can do only because
/// `deliver_process_signal` already forwarded the signal to the thread that
/// owns `Vdebug_on_event`.  Here it is made at the safe point instead, for the
/// reason in the module docs, and the comparison is GNU's: the printed name of
/// `debug-on-event` against the signal's `add_user_signal` NAME.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum UserSignalAction {
    /// `debug-on-event` names this signal: arm the debugger four ways and EAT
    /// the event (src/keyboard.c:8498-8508).
    EnterDebugger,
    /// Otherwise `p->npending++`, and `store_user_signal_events` later queues
    /// a `USER_SIGNAL_EVENT` whose Lisp form is `(intern NAME)`
    /// (src/keyboard.c:7251-7258) for `special-event-map`.
    QueueEvent { lisp_name: &'static str },
}

impl UserSignalAction {
    /// `debug_on_event_name` is `Some` only when `debug-on-event` holds a
    /// SYMBOL, which is GNU's `if (SYMBOLP (Vdebug_on_event))` at :8492.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn for_signal(signal: HandledSignal, debug_on_event_name: Option<&str>) -> Self {
        let disposition = signal.disposition();
        match disposition.drain_site() {
            SignalDrainSite::MaybeQuit => match disposition {
                InstalledDisposition::UserSignal { lisp_name } => match debug_on_event_name {
                    Some(name) if name == lisp_name => Self::EnterDebugger,
                    _ => Self::QueueEvent { lisp_name },
                },
            },
        }
    }
}

/// How many deliveries each arm of [`UserSignalAction`] consumed.
///
/// An engagement counter, not a convenience: ledger P5.2's skip was 100% green
/// and fired ZERO times, so a mechanism that can silently never run has to be
/// able to say how often it ran.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct UserSignalDrain {
    /// Deliveries that took GNU's debugger arm (src/keyboard.c:8498-8508).
    pub(crate) armed_debugger: u32,
    /// Deliveries left in `p->npending` for the input path to queue.
    pub(crate) left_pending: u32,
}

/// GNU's `handle_user_signal` body (src/keyboard.c:8487-8521), run at the Lisp
/// thread's safe point.
///
/// GNU reaches it from `probably_quit`'s `else if (pending_signals)`
/// (src/eval.c:1868-1876), and clears the flag first
/// (`process_pending_signals`, src/keyboard.c:8367-8372) -- both reproduced
/// here, so a delivery cannot make every later safe point take the cold path.
///
/// **Only the debugger arm is consumed.**  GNU "eats the event" there (:8506)
/// and never bumps `npending`; a `QueueEvent` delivery stays in the counter --
/// which IS GNU's `p->npending` storage, not a second one -- until
/// `store_user_signal_events` (:8546-8570) takes it while reading input.  That
/// half is ledger 184's declared residual, and leaving the count in place is
/// what keeps it a residual rather than a lost event.
#[doc(hidden)]
pub fn drain_pending_os_signals(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> Result<UserSignalDrain, neovm_value::error::Flow> {
    // GNU's `process_pending_signals` opens with `pending_signals = false;`.
    neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .take(neovm_eval::emacs_core::eval::AsyncSource::OsSignal);
    // Recheck after the acquiring attention drain: a fatal signal may have
    // arrived between maybe_quit's first check and clearing this attention bit.
    // Never clear its only wake without consuming the published request.
    if let Some(sig) = take_termination_signal()
        && eval.shutdown_request().is_none()
        && match eval.shutdown_phase {
            // `shut_down_emacs` has not started.
            neovm_eval::emacs_core::eval::ShutdownPhase::Running => true,
            // GNU `terminate_due_to_signal` calls `Fkill_emacs` for
            // SIGHUP, SIGTERM, and SIGINT with the first call still on
            // the stack (`emacs.c:453-460`).
            neovm_eval::emacs_core::eval::ShutdownPhase::InProgress => true,
            // `Vrun_hooks` is already nil. A later fatal signal may enter
            // `Fkill_emacs` again.
            neovm_eval::emacs_core::eval::ShutdownPhase::Dying => true,
        }
    {
        neovm_eval::emacs_core::builtins::symbols::builtin_kill_emacs(
            eval,
            &[neovm_value::value::Value::fixnum(i64::from(sig))],
        )?;
    }

    let debug_on_event = eval.debug_on_event_signal_name();
    let mut drain = UserSignalDrain::default();
    for &signal in supported_signals() {
        let slot = &PENDING[signal as usize];
        let pending_here = slot.load(Ordering::Acquire);
        if pending_here == 0 {
            continue;
        }
        match UserSignalAction::for_signal(signal, debug_on_event.as_deref()) {
            UserSignalAction::EnterDebugger => {
                // GNU decides per DELIVERY, inside the handler; this decides
                // per drain window, because the decision needs Lisp state a
                // handler must not read.  The two differ only if
                // `debug-on-event` changes between two deliveries of the same
                // signal inside one window, which no arm of GNU's own code
                // does.
                slot.fetch_sub(pending_here, Ordering::AcqRel);
                eval.arm_debugger_for_debug_on_event();
                drain.armed_debugger += pending_here;
            }
            UserSignalAction::QueueEvent { .. } => {
                drain.left_pending += pending_here;
            }
        }
    }
    if drain.armed_debugger == 0 && drain.left_pending > 0 {
        eval.note_queued_user_signal_for_throw_on_input();
    }
    Ok(drain)
}
