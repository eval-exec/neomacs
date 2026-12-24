//! Unix POSIX signal backend for `os_signal` (`sigaction`, self-pipe wake,
//! `SIGCHLD` chaining, and `SIGSEGV`/`SIGBUS`/`SIGABRT` fatal diagnostics).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

#[cfg(any(test, feature = "test-support"))]
use super::LEAF_OS_SIGNAL_POLL_CALLS;
use super::{
    CHILD_SIGNAL_SEEN, HandledSignal, InstallReport, InstalledDisposition, PENDING,
    PreviousDisposition, install, platform, supported_signals,
};

impl HandledSignal {
    /// The OS signal number.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn number(self) -> libc::c_int {
        match self {
            Self::Sigusr1 => libc::SIGUSR1,
            Self::Sigusr2 => libc::SIGUSR2,
        }
    }

    /// The inverse of [`Self::number`], used by the handler.
    ///
    /// The platform capability projection is the source of truth, so Android
    /// can never decode the SIGUSR values it reserves for `android_select`.
    pub(super) fn from_raw(sig: libc::c_int) -> Option<Self> {
        supported_signals()
            .iter()
            .copied()
            .find(|signal| signal.number() == sig)
    }
}

impl InstallReport {
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn self_pipe_fds(&self) -> Option<[libc::c_int; 2]> {
        self.wake_pipe.as_ref().map(|pipe| {
            [
                pipe.read_fd().expect("Unix wake pipe has a read end"),
                pipe.write_fd(),
            ]
        })
    }
}
/// True once `install_child_signal_flag` has installed `note_child_signal` on
/// `SIGCHLD`. When true, every child exit/stop/continue sets `CHILD_SIGNAL_SEEN`,
/// so wait loops can skip unconditional `waitpid(WNOHANG)` walks while the latch
/// is clear; unit tests that never call `os_signal::install()` leave this false
/// and keep polling unconditionally.
static CHILD_SIGNAL_HANDLER_INSTALLED: AtomicBool = AtomicBool::new(false);

/// GNU's `lib_child_handler` (src/process.c:7657): the handler that was
/// installed for SIGCHLD before `catch_child_signal` claimed the signal, or 0
/// for `SIG_DFL`/`SIG_IGN`. `note_child_signal` calls it after latching, as
/// `handle_child_signal` ends `lib_child_handler (sig);` (:7769), so a library
/// that installed its own child handler (Glib before 2.73.2, GNUstep) keeps
/// receiving the signal while this port records the child. A predecessor with
/// `SA_SIGINFO` is not recorded: its real ABI takes three arguments, and
/// calling it with this one is undefined behaviour (GNU only easserts it
/// cannot happen, src/process.c:8652-8653).
static LIB_CHILD_HANDLER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

// SAFETY: both are `extern "C"` function-pointer types, the callback types a
// `sigaction` disposition carries.
unsafe impl crate::emacs_core::foreign_fn::ForeignFnAbi for extern "C" fn(libc::c_int) {}

unsafe impl crate::emacs_core::foreign_fn::ForeignFnAbi for FaultHandler {}

/// The handler a `sigaction` disposition names by address, shared by the
/// SIGCHLD chain and the fatal-fault chain.
///
/// # Safety
/// `address` was read from a `sigaction` this process installed or inherited,
/// and `T` is the exact callback type that disposition carries: a one-argument
/// handler for a disposition without `SA_SIGINFO`, a three-argument
/// `FaultHandler` for one with it.
unsafe fn handler_from_address<T: crate::emacs_core::foreign_fn::ForeignFnAbi>(
    address: usize,
) -> T {
    // SAFETY: forwarded from this function's contract.
    unsafe { crate::emacs_core::foreign_fn::from_address::<T>(address) }
}

/// Signal-context `SIGCHLD` handler.
///
/// Unlike GNU `handle_child_signal` (`src/process.c:7766-7767`), which only
/// calls `child_signal_notify ()` when its in-handler `waitpid` walk saw a
/// changed Emacs child (`if (changed)`), Neomacs cannot safely walk the
/// Lisp-owned process table in signal context. Writing one coalesced byte to
/// the self-pipe on every `SIGCHLD` means an unrelated non-Emacs child (e.g.,
/// a child managed by a linked C library whose handler is chained via
/// `LIB_CHILD_HANDLER`) causes at most one harmless coalesced poll wake.
extern "C" fn note_child_signal(signal: libc::c_int) {
    // Save and restore errno across the self-pipe write (POSIX signal
    // hygiene, matching `handle_user_signal` and GNU `child_signal_notify`,
    // `src/process.c:7640-7652`).
    let saved = platform::save_errno();
    // Async-signal-safe: atomic store + single nonblocking 1-byte write to
    // the process-lifetime self-pipe so blocking waits wake immediately on
    // child stop, continue, and exit on every Unix.
    CHILD_SIGNAL_SEEN.store(true, Ordering::Release);
    write_self_pipe_wake();
    let handler = LIB_CHILD_HANDLER.load(Ordering::Acquire);
    if handler != 0 {
        // SAFETY: `install_child_signal_flag` stores only a previous handler
        // that was neither `SIG_DFL` nor `SIG_IGN` and does not carry
        // `SA_SIGINFO`, so the one-argument signature below is its real ABI;
        // GNU calls it the same way (`lib_child_handler (sig)`, :7769).
        let handler: extern "C" fn(libc::c_int) = unsafe { handler_from_address(handler) };
        handler(signal);
    }
    platform::restore_errno(saved);
}

pub(super) fn child_signal_handler_installed() -> bool {
    CHILD_SIGNAL_HANDLER_INSTALLED.load(Ordering::Acquire)
}

pub(super) fn child_signal_wake_active() -> bool {
    if !CHILD_SIGNAL_HANDLER_INSTALLED.load(Ordering::Acquire)
        || SELF_PIPE_WRITE_FD.load(Ordering::Relaxed) < 0
    {
        return false;
    }
    // SAFETY: initialized local `sigaction` passed as `oldact` to inspect
    // the current `SIGCHLD` disposition without modifying it.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut current) };
    rc == 0
        && (current.sa_flags & libc::SA_SIGINFO) == 0
        && current.sa_sigaction == note_child_signal as *const () as usize
}

pub(super) fn reclaim_child_signal() -> bool {
    install_child_signal_flag()
}
/// GNU's `noninteractive` as of the last mode-aware install.
///
/// GNU installs every disposition from `main`, after the command line has set
/// `noninteractive`. This port's first claim runs earlier (the evaluator and
/// its wake pipe exist before the command loop), so it installs the normal
/// GUI/TUI profile (`false`) until [`install_termination`] records the real
/// value and re-applies every disposition.
static SIGACTION_NONINTERACTIVE: AtomicBool = AtomicBool::new(false);

fn sigaction_noninteractive() -> bool {
    SIGACTION_NONINTERACTIVE.load(Ordering::Relaxed)
}

/// GNU `emacs_sigaction_init` (src/sysdep.c:1679-1707), the one builder for
/// every disposition this module installs.
///
/// Mask, in GNU's order: SIGALRM, SIGCHLD, SIGDANGER (where the platform has
/// it), SIGPROF (only with GNU's `PROFILER_CPU_SUPPORT` configure option;
/// this build has no CPU profiler), SIGWINCH; and, only when interactive,
/// SIGINT, SIGQUIT and SIGIO (GNU's `USABLE_SIGIO`; `SIGPOLL` is the same
/// number where it exists).
///
/// Flags deviate from `emacs_sigaction_flags` (src/sysdep.c:1655-1673) on
/// purpose: `SA_RESTART` is set in BOTH modes, where GNU drops it when
/// interactive so a long syscall is interrupted to poll pending input. This
/// port does not poll pending input in that window; its wake is the self-pipe
/// and the pidfd, and the one wait it must interrupt is `epoll_wait`, which
/// signal(7) lists among the calls that are "never restarted after being
/// interrupted by a signal handler, regardless of the use of SA_RESTART". So
/// SA_RESTART costs nothing here and spares every other blocking call on the
/// render, tty-input and worker threads a spurious EINTR; std's `read`/`write`
/// do not retry `Interrupted`. (This is the internal deviation the pre-N2
/// install_once comment recorded.)
fn emacs_sigaction_init(handler: usize, noninteractive: bool) -> libc::sigaction {
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: `sigemptyset`/`sigaddset` write only through `sa_mask`.
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaddset(&mut action.sa_mask, libc::SIGALRM);
        libc::sigaddset(&mut action.sa_mask, libc::SIGCHLD);
        #[cfg(target_os = "aix")]
        libc::sigaddset(&mut action.sa_mask, libc::SIGDANGER);
        libc::sigaddset(&mut action.sa_mask, libc::SIGWINCH);
        if !noninteractive {
            libc::sigaddset(&mut action.sa_mask, libc::SIGINT);
            libc::sigaddset(&mut action.sa_mask, libc::SIGQUIT);
            libc::sigaddset(&mut action.sa_mask, libc::SIGIO);
        }
    }
    action.sa_sigaction = handler;
    action.sa_flags = libc::SA_RESTART;
    action
}

/// Claim SIGCHLD the way GNU's `catch_child_signal` does
/// (src/process.c:8645-8662 led down to the flag-only handler above):
///
/// * block SIGCHLD and SIGINT across the swap, as GNU's `block_child_signal`
///   does (src/sysdep.c:857-864), through `pthread_sigmask`;
/// * install `note_child_signal` with `emacs_sigaction_init`'s mask and flags;
/// * keep a one-argument handler installed before, so `note_child_signal` can
///   chain it (`lib_child_handler (sig)`, src/process.c:7657, :7769); a
///   `SA_SIGINFO` predecessor is refused with an install-time diagnostic
///   because the chain's one-argument call would be undefined behaviour.
///
/// GNU replaces the disposition with `deliver_child_signal` here. Ledger 208
/// had removed it entirely; 456ab01b28 re-added it as GNU's flag-only
/// equivalent, and this function is that entry's citation for the install.
fn install_child_signal_flag() -> bool {
    // SAFETY: `sigaction` receives a fully initialised action and a valid
    // signal number; the action goes through `emacs_sigaction_init`, and the
    // handler only stores an atomic and calls a handler the process
    // installed, both on the async-signal-safe list.
    unsafe {
        let action = emacs_sigaction_init(
            note_child_signal as *const () as usize,
            sigaction_noninteractive(),
        );

        // GNU `block_child_signal` (src/sysdep.c:857-864): SIGCHLD and SIGINT,
        // with `pthread_sigmask` (POSIX leaves `sigprocmask` unspecified once
        // the process has more than one thread).
        let mut set: libc::sigset_t = std::mem::zeroed();
        let mut old_set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGCHLD);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut old_set);

        let mut old_action: libc::sigaction = std::mem::zeroed();
        let installed = libc::sigaction(libc::SIGCHLD, &action, &mut old_action) == 0;
        if installed
            && old_action.sa_sigaction != note_child_signal as *const () as usize
            && old_action.sa_sigaction != libc::SIG_DFL
            && old_action.sa_sigaction != libc::SIG_IGN
        {
            if old_action.sa_flags & libc::SA_SIGINFO != 0 {
                // GNU easserts the replaced handler has no SA_SIGINFO
                // (src/process.c:8652-8653), but only in a debug build; a
                // three-argument handler called with one argument is UB in
                // signal context. Refuse to chain, and say so here, at
                // install time, rather than guess the wrong ABI later.
                tracing::warn!(
                    "SIGCHLD predecessor carries SA_SIGINFO; not chaining it \
                     (the one-argument chain would be undefined behaviour)"
                );
            } else {
                LIB_CHILD_HANDLER.store(old_action.sa_sigaction, Ordering::Release);
            }
        }

        if installed {
            // Mark one sweep pending so any child that exited before SIGCHLD
            // was claimed is still reaped on the first status walk.
            CHILD_SIGNAL_SEEN.store(true, Ordering::Release);
            CHILD_SIGNAL_HANDLER_INSTALLED.store(true, Ordering::Release);
        }
        libc::pthread_sigmask(libc::SIG_SETMASK, &old_set, std::ptr::null_mut());
        installed
    }
}

/// The write end of GNU's self-pipe (`child_signal_write_fd`,
/// src/process.c:7595).  `-1` until [`install`] creates it.
static SELF_PIPE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

/// GNU emacs.c:fatal_error_signal calls Fkill_emacs with the signal number for
/// SIGTERM/SIGHUP. Keep the first pending request; only the evaluator can
/// consume it. No Lisp state is touched by the handler.
static TERMINATION_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// A capability token that exists only for the duration of a signal handler.
///
/// Its two methods are the only two operations this port performs in signal
/// context, and both are on the POSIX.1-2024 §2.4.3 async-signal-safe list.
/// It is `!Send` and `!Sync` (the `PhantomData<*const ()>`), has no public
/// constructor, and **no method takes or returns a Lisp `Value`** -- which is
/// the type-level statement that a handler cannot reach the interpreter.
struct AsyncSignalScope(std::marker::PhantomData<*const ()>);

impl AsyncSignalScope {
    /// GNU's `p->npending++` (src/keyboard.c:8511).
    ///
    /// A lock-free atomic RMW: no allocation, no lock, no reentrancy hazard.
    ///
    /// **Deliberately separate from [`Self::set_pending_signals`]**, because
    /// GNU keeps them separate: the user-signal handler does both
    /// (:8511-8512) and `handle_child_signal` does NEITHER -- it stamps the
    /// process struct instead, which is the part a Rust port cannot do in
    /// signal context, and wakes with [`Self::wake`].  A SIGCHLD delivery
    /// therefore bumps this counter -- the port's stand-in for the record the
    /// handler cannot make -- and leaves `pending_signals` alone, so it does
    /// not reach `maybe_quit` at all.  That wire is what took ledger 193's
    /// drain to the wrong safe point.
    fn record(&self, signal: HandledSignal) {
        PENDING[signal as usize].fetch_add(1, Ordering::SeqCst);
    }

    fn record_termination(&self, sig: libc::c_int) {
        if TERMINATION_SIGNAL
            .compare_exchange(0, sig, Ordering::SeqCst, Ordering::Acquire)
            .is_ok()
        {
            neovm_eval::emacs_core::eval::ASYNC_ATTENTION
                .raise(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal);
        }
    }

    /// GNU's `pending_signals = true` (src/keyboard.c:8512, :8431), the flag
    /// `maybe_quit` tests.
    ///
    /// The one write this handler makes outside the section above: GNU's
    /// `pending_signals` is the evaluator's asynchronous-attention word
    /// (`eval::ASYNC_ATTENTION`), shared with the profiler tick and the
    /// cross-thread quit request so that a safe point tests all three with one
    /// load.  `raise` is a single lock-free `fetch_or` on an `AtomicU32`
    /// (`the_pending_counters_are_lock_free` pins the width), so it keeps this
    /// method on the async-signal-safe list.
    fn set_pending_signals(&self) {
        neovm_eval::emacs_core::eval::ASYNC_ATTENTION
            .raise(neovm_eval::emacs_core::eval::AsyncSource::OsSignal);
    }

    /// GNU's `child_signal_notify`, whose entire surviving body is
    /// `emacs_write (fd, &dummy, 1)` (src/process.c:7648) -- and whose comment
    /// is the evidence for why nothing more may go here.
    ///
    /// The result is deliberately discarded, for GNU's own stated reason: the
    /// error path it used to have reached `strerror_l` and therefore `malloc`.
    fn wake(&self) {
        write_self_pipe_wake();
    }
}

#[inline]
fn write_self_pipe_wake() {
    let fd = SELF_PIPE_WRITE_FD.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    let dummy: u8 = 0;
    // SAFETY: `write` is async-signal-safe (POSIX.1-2024 §2.4.3); `fd` is
    // the self-pipe's O_NONBLOCK write end, owned for the process's
    // lifetime, and the buffer is one byte of stack. A short write or
    // EAGAIN is the coalescing this wake wants, so the result is dropped
    // exactly as GNU drops it.
    unsafe {
        libc::write(fd, std::ptr::addr_of!(dummy).cast(), 1);
    }
}

/// The signals GNU's `maybe_fatal_sig` captures as process-fatal
/// (`src/sysdep.c:2044-2046`): SIGHUP, SIGINT, SIGTERM.
///
/// One list, read by both the installer and the handler, so a signal cannot
/// be installed without also being latched — which is exactly how SIGINT was
/// once installed and then silently dropped on delivery.
const FATAL_SIGNALS: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];

fn is_fatal_signal(sig: libc::c_int) -> bool {
    FATAL_SIGNALS.contains(&sig)
}

/// GNU's `deliver_user_signal` (src/keyboard.c:8524-8531) with the forwarding
/// removed, because this handler is correct on any thread.
///
/// There is exactly one of these in the crate and it is total over
/// [`supported_signals`], so a new platform-owned signal adds no code that
/// runs here.
extern "C" fn deliver_user_signal(sig: libc::c_int) {
    // GNU preserves errno around the handler ("Races can occur even in
    // single-threaded hosts", src/sysdep.c:1734-1735).
    // The platform seam owns the target-specific TLS accessor; reading and
    // restoring it is what GNU does at src/sysdep.c:1733 and :1750.
    let saved_errno = platform::save_errno();

    if is_fatal_signal(sig) {
        let scope = AsyncSignalScope(std::marker::PhantomData);
        scope.record_termination(sig);
        scope.set_pending_signals();
        scope.wake();
    } else if let Some(signal) = HandledSignal::from_raw(sig) {
        let scope = AsyncSignalScope(std::marker::PhantomData);
        match signal.disposition() {
            // Every arm may use only `scope`, and `scope` has only these three
            // operations.  This `match` is the whole handler.
            //
            // The two arms are NOT the same, and that is the finding rather
            // than a detail.  GNU's user-signal handler ends with
            // `p->npending++; pending_signals = true;` (src/keyboard.c:
            // 8511-8512) and writes to no pipe; GNU's SIGCHLD handler ends
            // with `if (changed) child_signal_notify ();` (:7766-7767), whose
            // body is one `emacs_write`, and never assigns `pending_signals`
            // at all.  Two signals, two flags, two safe points -- see
            // [`InstalledDisposition::drain_site`].
            //
            // `record` appears in both because everything GNU does BEFORE
            // those lines needs Lisp state and is therefore deferred here: for
            // a user signal that is `handle_user_signal`'s decision, and for
            // SIGCHLD it is `handle_child_signal`'s walk.  The counter is the
            // deferral, and the two arms differ in what they then wake.
            InstalledDisposition::UserSignal { .. } => {
                scope.record(signal);
                scope.set_pending_signals();
                scope.wake();
            }
        }
    }

    platform::restore_errno(saved_errno);
}

// ---------------------------------------------------------------------------
// Install (runs once, on the Lisp thread, from post_image_init)
// ---------------------------------------------------------------------------

pub(super) fn install_once() -> InstallReport {
    let wake_pipe =
        Some(platform::create_wake_pipe().expect("cannot create evaluator signal wake pipe"));
    if let Some(pipe) = &wake_pipe {
        SELF_PIPE_WRITE_FD.store(pipe.write_fd(), Ordering::Release);
    }

    let mut previous = [PreviousDisposition::Unknown; HandledSignal::COUNT];
    let mut installed = [false; HandledSignal::COUNT];

    for &signal in supported_signals() {
        // GNU builds every action with `emacs_sigaction_init`. The command
        // line's `noninteractive` is not known this early (the wake pipe is
        // created before the command loop), so this is the stored pre-mode
        // profile; `install_termination` records the real value and
        // re-applies the same builder to every disposition.
        let action = emacs_sigaction_init(
            deliver_user_signal as *const () as usize,
            sigaction_noninteractive(),
        );

        // Seeded with a sentinel `sigaction` cannot produce, so
        // "the previous disposition was SIG_DFL" is a reading and not the
        // zero this struct would have had anyway.
        let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
        old.sa_sigaction = usize::MAX;
        // SAFETY: both pointers are to fully initialised locals.
        let rc = unsafe { libc::sigaction(signal.number(), &action, &mut old) };
        let index = signal as usize;
        if rc == 0 {
            installed[index] = true;
            previous[index] = classify_previous(&old);
        }
    }

    // GNU's `catch_child_signal` (src/process.c:8645-8651) runs from
    // `init_process_emacs`, before any child is forked. This port's handler
    // only latches the delivery; the child record stays with the observations
    // and the wait.
    if !install_child_signal_flag() {
        tracing::warn!("could not install the SIGCHLD flag handler");
    }

    let report = InstallReport {
        previous,
        installed,
        wake_pipe,
    };

    // The install is the kind of fact that is invisible until it is wrong, so
    // it says what it did once, with GNU's line for each disposition and the
    // disposition it replaced.  `PreviousDisposition::Handler` here would mean
    // something else in this process wanted the signal -- GNU has exactly one
    // such case and works around it by hand (`lib_child_handler`,
    // src/process.c:7654-7660).
    for &signal in supported_signals() {
        tracing::debug!(
            signal = ?signal,
            number = signal.number(),
            gnu = signal.gnu(),
            previous = ?report.previous(signal),
            self_pipe_read_fd = ?report.self_pipe_read_fd(),
            "init_signals: installed an OS signal disposition"
        );
    }

    report
}

pub(super) fn install_termination(noninteractive: bool) {
    install();
    // The mode is now known. Every disposition installed before this
    // point used the stored pre-mode profile, so record the real value
    // and re-apply the one GNU builder to each of them.
    SIGACTION_NONINTERACTIVE.store(noninteractive, Ordering::Release);

    for sig in FATAL_SIGNALS {
        // SAFETY: valid signals and initialized local sigaction storage.
        let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
        if unsafe { libc::sigaction(sig, std::ptr::null(), &mut old) } != 0 {
            panic!(
                "cannot inspect shutdown signal {sig}: {}",
                std::io::Error::last_os_error()
            );
        }
        if noninteractive && old.sa_sigaction == libc::SIG_IGN {
            continue;
        }
        let action =
            emacs_sigaction_init(deliver_user_signal as *const () as usize, noninteractive);
        // SAFETY: initialized action and a valid signal number.
        if unsafe { libc::sigaction(sig, &action, std::ptr::null_mut()) } != 0 {
            panic!(
                "cannot install orderly shutdown signal {sig}: {}",
                std::io::Error::last_os_error()
            );
        }
    }

    // The user signals were installed before the mode was known; replace
    // the pre-mode action with the mode-correct mask and flags.
    for &signal in supported_signals() {
        let action =
            emacs_sigaction_init(deliver_user_signal as *const () as usize, noninteractive);
        // SAFETY: initialized action and a valid signal number.
        unsafe {
            libc::sigaction(signal.number(), &action, std::ptr::null_mut());
        }
    }

    // SIGCHLD's mask and flags are mode-dependent too.
    if !install_child_signal_flag() {
        tracing::warn!("could not re-claim SIGCHLD for the known batch/interactive mode");
    }

    // P4: GNU's fatal faults are installed after Rust std's runtime has
    // taken SIGSEGV/SIGBUS for its stack-overflow detector; the install
    // saves std's action so a genuine guard-page hit still chains to it.
    install_fault_dispositions(noninteractive);
}

// ---------------------------------------------------------------------------
// GNU fatal faults: SIGSEGV/SIGBUS ownership after Rust std (P4)
// ---------------------------------------------------------------------------
//
// Rust std's rt init installs a SIGSEGV/SIGBUS handler when the inherited
// disposition is SIG_DFL (library/std/src/sys/pal/unix/stack_overflow.rs).
// That handler only acts when the fault address lies in the current thread's
// recorded guard-page range; for anything else it sets SIG_DFL and RETURNS,
// which re-executes the faulting instruction (death by SIG_DFL) for a real
// fault and lets a `kill -SEGV`-style synthetic delivery continue as if
// nothing happened -- the observed swallowed-signal divergence: the parity
// probes' batch editors stayed alive after either signal. GNU instead runs
// terminate_due_to_signal for both
// (src/sysdep.c:1917-1944, handle_sigsegv -> deliver_fatal_thread_signal).
//
// This section re-installs our own handler after std's, saving the previous
// action for the genuine-stack-overflow chain, and classifies the delivery by
// siginfo's si_code: kernel fault codes are positive (SEGV_MAPERR,
// SEGV_ACCERR, BUS_*), every synthetic sender uses a non-positive code
// (SI_USER 0, SI_QUEUE -1, SI_TIMER -2, SI_MESGQ -3, SI_ASYNCIO -4,
// SI_SIGIO -5, SI_TKILL -6). `si_addr == 0` is NOT the discriminator: a real
// null-pointer fault has si_addr 0 too, which is why Rust std's zero check
// treats it as synthetic.

/// GNU's fatal backtrace limit (`terminate_due_to_signal (sig, 40)`,
/// src/emacs.c:440/464); `emacs_backtrace` caps any limit at 500
/// (src/sysdep.c:1757).
const FAULT_BACKTRACE_LIMIT: usize = 40;

static FAULT_BACKTRACE: [std::sync::atomic::AtomicPtr<libc::c_void>; FAULT_BACKTRACE_LIMIT] =
    [const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; FAULT_BACKTRACE_LIMIT];

/// How many pointers [`FAULT_BACKTRACE`] holds, written by the handler.
static FAULT_NPOINTERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The SIGSEGV action that was installed before ours (Rust std's), so a
/// genuine guard-page fault can chain to the stack-overflow detector.
static PREVIOUS_SEGV_ACTION: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static PREVIOUS_SEGV_FLAGS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static PREVIOUS_BUS_ACTION: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PREVIOUS_BUS_FLAGS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The install runs once; a second `install_termination` must not record our
/// own action as the previous one.
static FAULT_INSTALL: OnceLock<()> = OnceLock::new();

/// See the section comment: kernel fault codes are positive, synthetic
/// delivery codes are non-positive (POSIX `SI_*` values).
fn fault_is_synchronous(si_code: libc::c_int) -> bool {
    si_code > 0
}

/// Read `si_code` from the `siginfo_t` a SA_SIGINFO handler received.
///
/// Linux and Darwin both put `si_signo`, `si_errno`, `si_code` as the first
/// three `int`s of `siginfo_t`; `libc`'s own `siginfo_t::si_addr()` uses the
/// same prefix cast (linux/gnu/mod.rs).
unsafe fn siginfo_code(info: *const libc::siginfo_t) -> libc::c_int {
    #[repr(C)]
    struct SiginfoPrefix {
        _si_signo: libc::c_int,
        _si_errno: libc::c_int,
        si_code: libc::c_int,
    }
    // SAFETY: `info` is the siginfo_t the kernel passed to this SA_SIGINFO
    // handler; the prefix layout is the ABI's on every supported target.
    unsafe { (*info.cast::<SiginfoPrefix>()).si_code }
}

/// GNU `safe_strsignal`'s descriptions for the signals this port can raise
/// from a fault (src/sysdep.c:2894-2903 routes to `sigdescr_np`). A static
/// table keeps the handler off `strsignal`, which is not async-signal-safe.
const fn fatal_signal_description(sig: libc::c_int) -> Option<&'static str> {
    match sig {
        libc::SIGHUP => Some("Hangup"),
        libc::SIGINT => Some("Interrupt"),
        libc::SIGQUIT => Some("Quit"),
        libc::SIGILL => Some("Illegal instruction"),
        libc::SIGTRAP => Some("Trace/breakpoint trap"),
        libc::SIGABRT => Some("Aborted"),
        libc::SIGBUS => Some("Bus error"),
        libc::SIGFPE => Some("Floating point exception"),
        libc::SIGSEGV => Some("Segmentation fault"),
        libc::SIGTERM => Some("Terminated"),
        libc::SIGSYS => Some("Bad system call"),
        libc::SIGVTALRM => Some("Virtual timer expired"),
        libc::SIGXCPU => Some("CPU time limit exceeded"),
        libc::SIGXFSZ => Some("File size limit exceeded"),
        _ => None,
    }
}

/// Write all of `bytes` to `fd`, async-signal-safe (no allocation, no stdio).
fn write_all_raw(fd: libc::c_int, bytes: &[u8]) {
    let mut written = 0;
    while written < bytes.len() {
        // SAFETY: `bytes` is live for the call; a short write is retried and
        // an error ends the attempt exactly as GNU's emacs_write diagnostics do.
        let n = unsafe { libc::write(fd, bytes[written..].as_ptr().cast(), bytes.len() - written) };
        if n <= 0 {
            return;
        }
        written += n as usize;
    }
}

/// GNU `shut_down_emacs`'s fatal diagnostic (src/emacs.c:3112-3147): only
/// when this process is the foreground process group of its controlling
/// terminal, and never for SIGTERM (`sig && sig != SIGTERM`).
unsafe fn write_fatal_error_line(sig: libc::c_int) {
    if sig == libc::SIGTERM {
        return;
    }
    // SAFETY: tcgetpgrp/getpgrp are async-signal-safe syscalls; a failed
    // tcgetpgrp returns -1 and skips the line exactly as GNU's test does.
    let foreground = unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) } == unsafe { libc::getpgrp() };
    if !foreground {
        return;
    }
    let Some(description) = fatal_signal_description(sig) else {
        return;
    };
    let prefix = b"Fatal error ";
    let separator = b": ";
    let mut buf = [0u8; 128];
    let mut at = 0;
    buf[..prefix.len()].copy_from_slice(prefix);
    at += prefix.len();
    let mut value = u32::from(sig.unsigned_abs());
    let mut digits = [0u8; 10];
    let mut ndigits = 0;
    loop {
        digits[ndigits] = b'0' + (value % 10) as u8;
        value /= 10;
        ndigits += 1;
        if value == 0 {
            break;
        }
    }
    for index in (0..ndigits).rev() {
        buf[at] = digits[index];
        at += 1;
    }
    buf[at..at + separator.len()].copy_from_slice(separator);
    at += separator.len();
    let description = description.as_bytes();
    if at + description.len() + 1 > buf.len() {
        return;
    }
    buf[at..at + description.len()].copy_from_slice(description);
    at += description.len();
    buf[at] = b'\n';
    at += 1;
    write_all_raw(libc::STDERR_FILENO, &buf[..at]);
}

/// Capture `backtrace(3)` into the static buffer GNU keeps for fatal
/// signals (src/sysdep.c:1754-1764). The tables are warmed at install time
/// because the first `backtrace` call may allocate (src/emacs.c:1627).
unsafe fn capture_fault_backtrace() {
    let mut buffer = [std::ptr::null_mut::<libc::c_void>(); FAULT_BACKTRACE_LIMIT];
    // SAFETY: `buffer` is a live stack array of the length passed.
    let count =
        unsafe { libc::backtrace(buffer.as_mut_ptr(), FAULT_BACKTRACE_LIMIT as libc::c_int) };
    let count = count.max(0) as usize;
    for (slot, pointer) in FAULT_BACKTRACE.iter().zip(buffer.iter()).take(count) {
        slot.store(*pointer, Ordering::Relaxed);
    }
    FAULT_NPOINTERS.store(count, Ordering::Release);
}

/// GNU `emacs_backtrace`'s output half (src/sysdep.c:2336-2369): the marker,
/// then `backtrace_symbols_fd` frames, both async-signal-safe (`glibc`
/// documents that the `_fd` form does not allocate).
unsafe fn write_fault_backtrace() {
    let count = FAULT_NPOINTERS
        .load(Ordering::Acquire)
        .min(FAULT_BACKTRACE_LIMIT);
    if count == 0 {
        return;
    }
    let mut pointers = [std::ptr::null_mut::<libc::c_void>(); FAULT_BACKTRACE_LIMIT];
    for (destination, slot) in pointers.iter_mut().zip(FAULT_BACKTRACE.iter()).take(count) {
        *destination = slot.load(Ordering::Relaxed);
    }
    write_all_raw(libc::STDERR_FILENO, b"Backtrace:\n");
    // SAFETY: `pointers` holds `count` valid frame addresses and `count`
    // does not exceed its length.
    unsafe {
        libc::backtrace_symbols_fd(pointers.as_ptr(), count as libc::c_int, libc::STDERR_FILENO);
    }
}

/// The SA_SIGINFO callback a `sigaction` names.
type FaultHandler = unsafe extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void);

/// The previous handler for `sig`, when it takes a SA_SIGINFO signature.
fn previous_fault_handler(sig: libc::c_int) -> Option<FaultHandler> {
    let (action, flags) = match sig {
        libc::SIGSEGV => (
            PREVIOUS_SEGV_ACTION.load(Ordering::Acquire),
            PREVIOUS_SEGV_FLAGS.load(Ordering::Acquire),
        ),
        libc::SIGBUS => (
            PREVIOUS_BUS_ACTION.load(Ordering::Acquire),
            PREVIOUS_BUS_FLAGS.load(Ordering::Acquire),
        ),
        _ => return None,
    };
    if action == 0 || action == libc::SIG_DFL || action == libc::SIG_IGN {
        return None;
    }
    if flags & libc::SA_SIGINFO == 0 {
        return None;
    }
    // SAFETY: the P4 fatal-fault chain's peer-signed conversion (the
    // TRANSMUTE_CEILING 6 -> 7 entry, pid f70ad89b) now goes through the
    // module's single `handler_from_address` helper. The value was read back
    // from a sigaction this process installed; SIG_DFL/SIG_IGN are filtered
    // above and SA_SIGINFO fixes the three-argument signature, so the bits
    // name a valid callback.
    Some(unsafe { handler_from_address::<FaultHandler>(action) })
}

/// Die by `sig` the way GNU's `terminate_due_to_signal` ends: unblock it,
/// restore the default action, raise it (src/emacs.c:471-483).
unsafe fn raise_fault_now(sig: libc::c_int) -> ! {
    // SAFETY: signal-set manipulation on a local set, then this thread's mask;
    // signal()/raise() are async-signal-safe.
    unsafe {
        let mut unblocked: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut unblocked);
        libc::sigaddset(&mut unblocked, sig);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &unblocked, std::ptr::null_mut());
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
        // GNU's `exit (1)` after emacs_raise is unreachable (emacs.c:482-483);
        // a handler must not return to a faulting instruction, so end here if
        // raise did not.
        libc::abort()
    }
}

/// The handler Rust std's stack-overflow detector is chained from.
///
/// P4 scope: a synthetic delivery (kill-sent) and a real fault the previous
/// handler did not claim both report with the async-signal-safe subset and
/// die by the signal here. P3 replaces this with the FatalPhase latch plus
/// the safe-point `shut_down_emacs` (auto-save), which needs threadsig's A1
/// entry first.
///
/// # Safety
///
/// Installed with SA_SIGINFO; only the kernel calls it, with a valid
/// `siginfo_t` and ucontext for `sig`. It must never be called from safe
/// Rust: its pointers are raw and its body touches process-global signal
/// state.
unsafe extern "C" fn deliver_fatal_fault(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    context: *mut libc::c_void,
) {
    // SAFETY: `info` is the kernel-provided siginfo_t for this delivery.
    let synchronous = unsafe { fault_is_synchronous(siginfo_code(info)) };
    if synchronous {
        // Give Rust std's stack-overflow detector first refusal. It aborts
        // when the address is inside its recorded guard range and otherwise
        // resets SIG_DFL and returns; returning is safe only from the std
        // handler's own frame, so our continuation must not return to the
        // faulting instruction.
        if let Some(previous) = previous_fault_handler(sig) {
            // SAFETY: the saved action carries SA_SIGINFO, so this is the
            // three-argument signature the kernel would have used, and the
            // kernel's own siginfo/context are still live.
            unsafe { previous(sig, info, context) };
        }
    }
    // SAFETY: async-signal-safe subset only: backtrace (warmed), the tty
    // diagnostic, the frame dump, then SIG_DFL + raise.
    unsafe {
        capture_fault_backtrace();
        write_fatal_error_line(sig);
        write_fault_backtrace();
        raise_fault_now(sig);
    }
}

pub(super) fn write_fatal_abort_diagnostic() {
    // SAFETY: `write_fatal_error_line` performs only `tcgetpgrp`, `getpgrp`,
    // and raw `write(STDERR_FILENO, ...)` syscalls.
    unsafe {
        write_fatal_error_line(libc::SIGABRT);
    }
}

pub(super) fn terminate_with_abort(print_backtrace: bool) -> ! {
    // SAFETY: captures and writes stack frames via `backtrace(3)` /
    // `backtrace_symbols_fd`, then unblocks `SIGABRT`, restores `SIG_DFL`, and
    // raises `SIGABRT`.
    unsafe {
        if print_backtrace {
            capture_fault_backtrace();
            write_fault_backtrace();
        }
        raise_fault_now(libc::SIGABRT)
    }
}

/// Install our SIGSEGV/SIGBUS actions after Rust std's, saving the previous
/// action per signal. Idempotent; called by [`install_termination`], which
/// runs from `main` after the Rust runtime has installed its handler.
fn install_fault_dispositions(noninteractive: bool) {
    FAULT_INSTALL.get_or_init(|| {
        // GNU initializes the backtrace tables before any handler can run
        // (`emacs_backtrace (-1)`, src/emacs.c:1627) because the first
        // `backtrace` call may allocate.
        let mut warm = [std::ptr::null_mut::<libc::c_void>(); 1];
        // SAFETY: a one-element stack buffer.
        unsafe { libc::backtrace(warm.as_mut_ptr(), 1) };

        for (sig, previous_action, previous_flags) in [
            (libc::SIGSEGV, &PREVIOUS_SEGV_ACTION, &PREVIOUS_SEGV_FLAGS),
            (libc::SIGBUS, &PREVIOUS_BUS_ACTION, &PREVIOUS_BUS_FLAGS),
        ] {
            // GNU builds these with `emacs_sigaction_init` and adds SA_ONSTACK;
            // this port also takes SA_SIGINFO so a genuine guard-page hit can
            // chain to Rust std's three-argument handler.
            let mut action =
                emacs_sigaction_init(deliver_fatal_fault as *const () as usize, noninteractive);
            action.sa_flags |= libc::SA_SIGINFO | libc::SA_ONSTACK;
            let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: both pointers are to initialised locals and `sig` is a
            // valid signal number.
            let installed = unsafe { libc::sigaction(sig, &action, &mut old) };
            if installed == 0 {
                previous_action.store(old.sa_sigaction, Ordering::Release);
                previous_flags.store(old.sa_flags, Ordering::Release);
            }
        }
    });
}

fn classify_previous(old: &libc::sigaction) -> PreviousDisposition {
    match old.sa_sigaction {
        // The seed survived: `sigaction` reported success without writing the
        // old action, which no implementation should do -- but if one does,
        // the answer must not be the sentinel-shaped `SIG_DFL`.
        handler if handler == usize::MAX => PreviousDisposition::Unknown,
        handler if handler == libc::SIG_DFL => PreviousDisposition::Default,
        handler if handler == libc::SIG_IGN => PreviousDisposition::Ignored,
        _ => PreviousDisposition::Handler,
    }
}

pub(super) fn take_termination_signal() -> Option<i32> {
    take_termination_signal_with_hooks(|| {}, || {})
}

fn take_termination_signal_with_hooks(
    between_clear_and_load: impl FnOnce(),
    after_load_before_branch: impl FnOnce(),
) -> Option<i32> {
    // Clear the attention bit FIRST (SeqCst) before loading `TERMINATION_SIGNAL`
    // (SeqCst). Because `record_termination` publishes `TERMINATION_SIGNAL`
    // (SeqCst) before raising `TerminationSignal` (SeqCst), any signal landing
    // around this window either is observed by the load below or raises
    // `TerminationSignal` after our clear; we never clear the bit after
    // observing `sig <= 0`.
    if neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .is_raised(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal)
    {
        neovm_eval::emacs_core::eval::ASYNC_ATTENTION
            .take(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal);
    }
    between_clear_and_load();
    // Latch shutdown for the process lifetime: further signals arriving
    // inside kill-emacs-hook cannot recursively run the hook again.
    let sig = TERMINATION_SIGNAL.load(Ordering::SeqCst);
    after_load_before_branch();
    if sig > 0 {
        let taken = TERMINATION_SIGNAL
            .compare_exchange(sig, -1, Ordering::AcqRel, Ordering::Acquire)
            .ok();
        if taken.is_some() {
            // Safe to clear after latching `-1`: `-1` is terminal so no future
            // `record_termination` can transition `0 -> sig`.
            neovm_eval::emacs_core::eval::ASYNC_ATTENTION
                .take(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal);
        }
        taken
    } else {
        None
    }
}

pub(super) fn has_pending_termination() -> bool {
    TERMINATION_SIGNAL.load(Ordering::SeqCst) > 0
}

pub(super) fn poll_termination_for_leaf() -> bool {
    if TERMINATION_SIGNAL.load(Ordering::SeqCst) > 0 {
        return true;
    }
    // Stale `TerminationSignal` bit while `TERMINATION_SIGNAL <= 0`:
    // clear FIRST (`SeqCst`) then re-load (`SeqCst`) so a concurrent
    // real signal landing in the window is never lost.
    neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .take(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal);
    if TERMINATION_SIGNAL.load(Ordering::SeqCst) > 0 {
        neovm_eval::emacs_core::eval::ASYNC_ATTENTION
            .raise(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal);
        return true;
    }
    false
}

/// Wake bytes coalesce; pending atomics remain the delivery authority.
#[doc(hidden)]
pub fn drain_wake_pipe(fd: libc::c_int) {
    let mut bytes = [0u8; 128];
    // SAFETY: fd is the process-lifetime O_NONBLOCK self-pipe read end.
    loop {
        let n = unsafe { libc::read(fd, bytes.as_mut_ptr().cast(), bytes.len()) };
        if n > 0 {
            continue;
        }
        if n == 0 {
            break;
        }
        match std::io::Error::last_os_error().kind() {
            std::io::ErrorKind::Interrupted => continue,
            std::io::ErrorKind::WouldBlock => break,
            _ => break,
        }
    }
}

/// Test-support access to the signal-capture state the moved core tests
/// observe (TEST-SUPPORT-DESIGN rule 8; the statics stay private in product
/// builds). The statics and the C handler are unix-only, and so are the callers.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    pub fn termination_signal() -> &'static std::sync::atomic::AtomicI32 {
        &super::TERMINATION_SIGNAL
    }

    pub fn deliver_user_signal(sig: libc::c_int) {
        super::deliver_user_signal(sig);
    }

    /// Address of the real C signal handler, for the sigaction assertion.
    pub fn deliver_user_signal_addr() -> usize {
        super::deliver_user_signal as *const () as usize
    }

    pub fn leaf_os_signal_poll_calls() -> usize {
        super::LEAF_OS_SIGNAL_POLL_CALLS.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
mod termination_order_tests {
    use super::*;
    use crate::emacs_core::os_signal::take_pending;

    /// M1 deterministic interleaving (both windows):
    /// 1. Post-load window (the exact `b9b0b26c87` race where load-then-clear
    ///    observed `0`, a concurrent `SIGTERM` arrived, and the `else` branch
    ///    wiped out `AsyncSource::TerminationSignal`): must NEVER lose the bit.
    /// 2. Between-clear-and-load window: must observe `Some(SIGTERM)`.
    #[test]
    fn take_termination_signal_interleaving_never_loses_termination_bit() {
        // Window 1: post-load injection (fails RED on b9b0b26c87 load-then-clear).
        TERMINATION_SIGNAL.store(0, Ordering::Release);
        let _ = take_pending();

        let taken_post = take_termination_signal_with_hooks(
            || {},
            || {
                deliver_user_signal(libc::SIGTERM);
            },
        );
        let bit_after_post = neovm_eval::emacs_core::eval::ASYNC_ATTENTION
            .is_raised(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal);
        let latch_after_post = TERMINATION_SIGNAL.load(Ordering::Acquire);

        TERMINATION_SIGNAL.store(0, Ordering::Release);
        let _ = take_pending();

        assert!(
            taken_post == Some(libc::SIGTERM)
                || (latch_after_post == libc::SIGTERM && bit_after_post),
            "M1 (post-load race): concurrent SIGTERM lost! taken={taken_post:?}, \
             latch_after={latch_after_post}, bit_still_raised={bit_after_post}"
        );

        // Window 2: between clear and load must take Some(SIGTERM) directly.
        let taken_pre = take_termination_signal_with_hooks(
            || {
                deliver_user_signal(libc::SIGTERM);
            },
            || {},
        );
        let latch_after_pre = TERMINATION_SIGNAL.load(Ordering::Acquire);

        TERMINATION_SIGNAL.store(0, Ordering::Release);
        let _ = take_pending();

        assert_eq!(
            taken_pre,
            Some(libc::SIGTERM),
            "M1 (between-clear-and-load): must observe and consume SIGTERM, latch_after={latch_after_pre}"
        );
        assert_eq!(latch_after_pre, -1);
    }
}
