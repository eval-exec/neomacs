//! GNU-style wait policy for VM event servicing.
//!
//! GNU Emacs routes process waits, input waits, timer waits, and redisplay
//! through `wait_reading_process_output` with explicit policy flags.  This
//! module gives Neomacs the same shape: callers describe what may be serviced
//! and what should complete the wait; lower-level process/input code only
//! performs the service pass.

use crate::emacs_core::process::ProcessContextExt;
use crate::emacs_core::process::SystemProcessExt;
use std::time::{Duration, Instant};

use neovm_eval::emacs_core::eval::keyboard::SpecialInputServiceOutcome;

use super::process::{
    ProcessId, ProcessOutputServiceOutcome, ProcessOutputServiceRequest, ProcessOutputWaitRequest,
    ProcessOutputWaitTiming, ProcessWaitBackendInterest, ProcessWaitEvents,
};
use crate::emacs_core::timer::TimerContextExt;
use neovm_eval::emacs_core::eval::GnuTimerTimestamp;
use neovm_value::error::Flow;

/// Upper bound on the zero-time MINIMUM drain that follows a live read.
///
/// GNU's loop (`process.c:6021-6032`) has no such counter; it returns when the
/// zero-time `select` reports no ready fd. That is the right exit for a ready
/// burst, but a producer that stays readable at every pass would keep an
/// `accept-process-output` that has already selected its completion inside the
/// drain indefinitely. 4096 passes is 256 MiB at the default 64 KiB
/// `read-process-output-max`, and still covers the 128-byte burst the
/// one-byte-read regression test builds.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const MAX_MINIMUM_DRAIN_PASSES: usize = 4096;

/// GNU's `status_notify` call *inside* `wait_reading_process_output`
/// (src/process.c:5554 and :5854), as a capability that only this module can
/// hand out.
///
/// # The fact this type exists to enforce
///
/// GNU has exactly five `status_notify` call sites
/// (`grep -n 'status_notify' src/process.c`):
///
/// | GNU line | function | what it had just done |
/// |---|---|---|
/// | :1129 | `Fdelete_process`, connection arm | set the status itself |
/// | :1149 | `Fdelete_process`, child arm | set the status itself |
/// | :7181 | `process_send_signal`, SIGCONT arm | set the status itself |
/// | :5554 | `wait_reading_process_output`, top of loop | nothing -- the record is the SIGCHLD handler's |
/// | :5854 | `wait_reading_process_output`, after the select | nothing -- as above |
///
/// The three subr sites notify a status the subr wrote on the line above.
/// **Every status GNU discovered ASYNCHRONOUSLY is notified from the wait, and
/// from nowhere else.**  `process_pending_signals` -- what `maybe_quit` reaches
/// through `probably_quit` (src/lisp.h:3896-3900, src/eval.c:1868-1876) -- is
/// not on the list at all; its entire body is
///
/// ```c
///   pending_signals = false;
///   handle_async_input ();
///   do_pending_atimers ();                          src/keyboard.c:8367-8372
/// ```
///
/// and `grep -c status_notify` over it is **0**.  Nor does GNU's SIGCHLD reach
/// `pending_signals` in the first place: `grep -n 'pending_signals = '
/// src/*.c` returns eleven lines and **not one of them is in `process.c`**.
/// `handle_child_signal`'s wake is `child_signal_notify` (:7766-7767), one
/// `emacs_write` to a self-pipe that the `select` in the wait is watching.
/// GNU's own header for the handler names the destination in words:
/// *"That is saved for the next time keyboard input is done"* (:7669-7671) --
/// and the function that does keyboard input is `wait_reading_process_output`.
///
/// # Why a type rather than a comment
///
/// Ledger 193 drained the child-status record at `Context::maybe_quit`, and
/// the suites did not catch it: a green engine run and a green oracle run
/// prove nothing about *when* a sentinel runs.  What caught it is Lisp that
/// binds a variable around its wait -- `magit-run-post-commit-hook` is keyed on
/// `last-command` -- and finds the binding gone by the time the sentinel runs.
///
/// So the constructors below are private to this module.  `maybe_quit` cannot
/// build one; neither can a subr, a filter, or a future safe point.  Since
/// `ProcessManager::record_child_status_changes` and
/// `Context::record_and_notify_status_changes` both require one, "the child-status
/// record was drained at the wrong safe point" is not rejected by a check --
/// it is a sentence with no grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct WaitStatusNotifySite {
    gnu: &'static str,
}

impl WaitStatusNotifySite {
    /// GNU src/process.c:5540-5556 -- the top-of-loop notify, run BEFORE the
    /// block.
    ///
    /// GNU guards it with `if (update_tick != process_tick)`, *"If status of
    /// something has changed, and no input is available, notify the user of
    /// the change right away"*, and does a zero-timeout `thread_select` that
    /// deliberately clears the child-signal fd from the read mask first --
    /// *"If a process status has changed, the child signal pipe will likely be
    /// readable.  We want to ignore it for now, because otherwise we wouldn't
    /// run into a timeout below."*  The point of the placement is that a
    /// status recorded while Lisp was busy cannot sit out the wait's whole
    /// timeout unnotified.
    fn before_the_block() -> Self {
        Self {
            gnu: "src/process.c:5554",
        }
    }

    /// GNU src/process.c:5840-5856 -- the notify after the select returned.
    ///
    /// GNU's guard there is `nfds == 0 && !read_kbd && update_tick !=
    /// process_tick`, and its comment says it is the case the :5554 check
    /// bypassed.  This port reaches it on every wake rather than only on the
    /// empty one, because this port's block returns the READY SET rather than
    /// a count, and a process the drain records is not necessarily in it --
    /// GNU's `status_notify` walks the whole alist and is under no such
    /// restriction.
    fn after_the_block() -> Self {
        Self {
            gnu: "src/process.c:5854",
        }
    }

    /// The GNU line this drain stands for, so a log or a panic can name it.
    #[allow(dead_code)] // citation surface: the GNU line each constructor stands for; nothing logs it yet
    pub(crate) fn gnu(self) -> &'static str {
        self.gnu
    }

    /// A stand-in for the unit tests that exercise `handle_child_signal`'s
    /// BODY rather than its placement.
    ///
    /// `#[cfg(any(test, feature = "test-support"))]`, so it does not exist in the shipped crate.  The
    /// guarantee this type carries is about production code, and what enforces
    /// it is `cargo check -p neovm-core` on the library alone: with the two
    /// private constructors above and this one compiled out, `wait.rs` is the
    /// only module that can build the argument
    /// `ProcessManager::record_child_status_changes` and
    /// `Context::record_and_notify_status_changes` demand.  A unit test that drives
    /// a bare `ProcessManager` has no wait to be inside, and saying so here is
    /// better than letting it reach for `pub(crate)`.
    ///
    /// Only a lower crate's test-support build drives a bare ProcessManager
    /// through this site (core's moved process tests); this crate's own tests
    /// do not, so the constructor is narrowed to the feature that actually
    /// consumes it rather than every cfg(test) build.
    #[cfg(feature = "test-support")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn for_a_unit_test_of_the_walk_itself() -> Self {
        Self {
            gnu: "src/process.c:7734 (the walk, without a wait around it)",
        }
    }
}

/// A finite wait has one elapsed-time authority: its fine monotonic `instant`.
/// Timeout completion cannot precede it, and poll timeouts must include its
/// entire fine remainder. Earlier completion requires an event allowed by the
/// request's policy (input, process activity/status, timer activity, or quit).
///
/// `timer_deadline` is a separate wall-clock domain used only to order GNU
/// timers against the wait boundary; it cannot decide elapsed-time expiration.
/// These immutable scalars contain no mutator-owned state and may cross threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
enum WaitDeadline {
    Poll,
    Until {
        instant: Instant,
        timer_deadline: GnuTimerTimestamp,
    },
    Forever,
}

impl WaitDeadline {
    fn until(instant: Instant) -> Self {
        let now = Instant::now();
        let remaining = instant.saturating_duration_since(now);
        Self::until_with_timer_deadline(instant, GnuTimerTimestamp::now().add_duration(remaining))
    }

    fn for_duration(duration: Duration) -> Self {
        Self::for_duration_with_timer_deadline(
            duration,
            GnuTimerTimestamp::now().add_duration(duration),
        )
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn for_duration_with_timer_deadline(
        duration: Duration,
        timer_deadline: GnuTimerTimestamp,
    ) -> Self {
        let Some(instant) = Instant::now().checked_add(duration) else {
            // GNU saturated timespec waits have no representable Rust Instant.
            // Keep servicing events with the explicit indefinite-wait state.
            return Self::Forever;
        };
        Self::until_with_timer_deadline(instant, timer_deadline)
    }

    fn until_with_timer_deadline(instant: Instant, timer_deadline: GnuTimerTimestamp) -> Self {
        Self::Until {
            instant,
            timer_deadline,
        }
    }

    fn expired(self, now: Instant) -> bool {
        match self {
            Self::Until { instant, .. } => now >= instant,
            Self::Poll | Self::Forever => false,
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn remaining(self, now: Instant) -> Option<Duration> {
        match self {
            Self::Poll => Some(Duration::ZERO),
            Self::Until { instant, .. } => Some(instant.saturating_duration_since(now)),
            Self::Forever => None,
        }
    }

    fn timer_deadline(self) -> Option<GnuTimerTimestamp> {
        match self {
            Self::Until { timer_deadline, .. } => Some(timer_deadline),
            Self::Poll | Self::Forever => None,
        }
    }
}

fn process_output_wait_deadline(timing: ProcessOutputWaitTiming) -> WaitDeadline {
    match timing {
        ProcessOutputWaitTiming::Poll => WaitDeadline::Poll,
        ProcessOutputWaitTiming::For(duration) => WaitDeadline::for_duration(duration),
        ProcessOutputWaitTiming::Forever => WaitDeadline::Forever,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyboardWaitPolicy {
    ServiceSpecialOnly,
    WaitForSpecialInput,
    YieldOnCommandInput,
    ReadCommandInput,
}

impl KeyboardWaitPolicy {
    fn input_query(
        self,
    ) -> Option<neovm_eval::emacs_core::eval::frontend_events::FrontendInputQuery> {
        use neovm_eval::emacs_core::eval::frontend_events::FrontendInputQuery;
        match self {
            // GNU process.c's command wait uses detect_input_pending_run_timers,
            // without READABLE_EVENTS_FILTER_EVENTS. Ignored focus events must
            // still reach read_char, or later presentation/resize work stalls.
            Self::ReadCommandInput => Some(FrontendInputQuery::Readable),
            Self::YieldOnCommandInput => Some(FrontendInputQuery::Pending(
                neovm_value::system_vocab::input::InputPendingFilter::ConfiguredIgnoreList,
            )),
            Self::ServiceSpecialOnly | Self::WaitForSpecialInput => None,
        }
    }

    fn waits_for_host_input(self) -> bool {
        matches!(
            self,
            Self::WaitForSpecialInput | Self::YieldOnCommandInput | Self::ReadCommandInput
        )
    }

    fn sets_waiting_for_user_input(self) -> bool {
        matches!(self, Self::ReadCommandInput)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessWaitPolicy {
    None,
    ServiceAny,
    Any,
    Target(ProcessId),
    TargetOnly(ProcessId),
    TlsHandshake(ProcessId),
}

impl ProcessWaitPolicy {
    fn target(process: ProcessId, just_this_one: bool) -> Self {
        if just_this_one {
            Self::TargetOnly(process)
        } else {
            Self::Target(process)
        }
    }

    fn target_process(self) -> Option<ProcessId> {
        match self {
            Self::Target(id) | Self::TargetOnly(id) | Self::TlsHandshake(id) => Some(id),
            Self::None | Self::ServiceAny | Self::Any => None,
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn just_this_one(self) -> bool {
        matches!(self, Self::TargetOnly(_))
    }

    fn services_processes(self) -> bool {
        !matches!(self, Self::None)
    }

    fn satisfied_by(self, outcome: WaitServiceOutcome) -> bool {
        match self {
            Self::Any => outcome.has_any_process_activity(),
            Self::Target(_) | Self::TargetOnly(_) => outcome.has_target_process_activity(),
            Self::TlsHandshake(_) => outcome.handshake_ready,
            Self::None | Self::ServiceAny => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimerWaitPolicy {
    Run,
    Suppress,
}

impl TimerWaitPolicy {
    fn allow(self) -> bool {
        matches!(self, Self::Run)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpecialInputWaitPolicy {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    Suppress,
    ServiceOnly,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    CompleteOnAny,
    CompleteOnResize,
}

impl SpecialInputWaitPolicy {
    fn services_input(self) -> bool {
        !matches!(self, Self::Suppress)
    }
}

/// How a wait services quit requests relative to GNU `wait_reading_process_output`
/// (`src/process.c:5396-5402`):
///
/// ```c
///   if (read_kbd >= 0)
///     maybe_quit ();
///   else if (pending_signals)
///     process_pending_signals ();
/// ```
///
/// Intentionally has no `Default`: every `WaitRequest` constructor must declare
/// its policy explicitly against its GNU caller's `read_kbd` sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitQuitPolicy {
    /// GNU `read_kbd >= 0` (`accept-process-output`, `sleep-for`, `sit-for`,
    /// `input-pending-p`, external timer pumps, resize ack): poll `maybe_quit()`
    /// so pending quits interrupt the wait.
    CheckQuit,
    /// GNU `read_kbd < 0` (`read_char` / `kbd_buffer_get_event` waits and
    /// `read_char`'s preliminary timer/service passes): do NOT poll
    /// `maybe_quit()`, so a pending cross-thread `QuitRequest` is never
    /// drained into `Vquit_flag` under `command_loop_1`'s `inhibit-quit = t`
    /// binding before `try_synthesize_quit_char_for_read_char` runs its atomic
    /// `Control::claim_quit_for_idle_reader`. Only non-quit async signals run.
    PreserveForReadChar,
}

impl WaitQuitPolicy {
    fn service(self, context: &mut neovm_eval::emacs_core::eval::Context) -> Result<(), Flow> {
        match self {
            Self::CheckQuit => {
                // While Main is blocked in a Lisp wait (`sleep-for`, `sit-for`,
                // `accept-process-output`) and a `ParallelActive` peer is
                // running concurrently, that peer owns keyboard `C-g`
                // (#18052 S3). Still process Main's own `quit_flag` (e.g.
                // `thread-signal`) and OS signals without draining
                // `quit_requested` out from under the parallel peer.
                if context.is_main_owner() && context.has_parallel_active_peer() {
                    context.maybe_quit_preserving_quit_request()
                } else {
                    context.maybe_quit()
                }
            }
            Self::PreserveForReadChar => context.service_pending_non_quit_signals(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct WaitRequest {
    deadline: WaitDeadline,
    keyboard: KeyboardWaitPolicy,
    processes: ProcessWaitPolicy,
    timers: TimerWaitPolicy,
    quit: WaitQuitPolicy,
    redisplay: bool,
    special_input: SpecialInputWaitPolicy,
    idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy,
    /// Whether the read that owns this wait has no end time (`read_char`
    /// called with no timeout, as the command loop does).  An unbounded read
    /// must return to its caller after timer/process callbacks even when the
    /// wait itself carries an internal maintenance deadline (auto-save,
    /// display coverage, delayed echo).  A bounded read (a Lisp `read-char`
    /// timeout, the retirement wait) honors its deadline and does not take
    /// this exit.
    command_read_unbounded: bool,
}

impl WaitRequest {
    fn accept_process_output_request(request: ProcessOutputWaitRequest) -> Self {
        match (request.target_process(), request.allow_timers()) {
            (Some(id), true) => Self::accept_target_process_output_with_timers(
                request.timing(),
                id,
                request.just_this_one(),
            ),
            (Some(id), false) => Self::accept_target_process_output_without_timers(
                request.timing(),
                id,
                request.just_this_one(),
            ),
            (None, true) => Self::accept_any_process_output_with_timers(request.timing()),
            (None, false) => Self::accept_any_process_output_without_timers(request.timing()),
        }
    }

    /// GNU `Faccept_process_output` calls `wait_reading_process_output` with
    /// READ_KBD = 0 (process.c:4957-4959), and that value is exactly what
    /// suppresses the return-on-input path: when input is pending the loop only
    /// runs `swallow_events` and keeps waiting, with the `break` deliberately
    /// `#if 0`-ed out under the comment "Exiting when read_kbd doesn't request
    /// that seems wrong, though" (process.c:5930-5937).  The docstring states
    /// the same contract: "if PROCESS is nil, the function should not be
    /// expected to return before the timeout expires".
    ///
    /// So this wait services special input but never completes on pending
    /// command input.  Yielding there made `accept-process-output` a no-op for
    /// any caller pumping the event loop while ordinary input was queued --
    /// most visibly inside a keyboard macro, where the not-yet-executed macro
    /// events are pending input, so a package that waits for an asynchronous
    /// HTTP reply from `post-command-hook` returned instantly and never saw the
    /// reply.  `sit-for` keeps yielding: GNU passes a non-zero READ_KBD there
    /// (`sit_for`, dispnew.c).
    fn accept_process_output(
        deadline: WaitDeadline,
        processes: ProcessWaitPolicy,
        timers: TimerWaitPolicy,
    ) -> Self {
        Self {
            deadline,
            keyboard: KeyboardWaitPolicy::ServiceSpecialOnly,
            processes,
            timers,
            // GNU `Faccept_process_output` (`src/process.c:4957-4959`): read_kbd = 0 (>= 0).
            quit: WaitQuitPolicy::CheckQuit,
            redisplay: false,
            special_input: SpecialInputWaitPolicy::ServiceOnly,
            idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy::Manage,
            command_read_unbounded: false,
        }
    }

    fn accept_process_output_with_timers(
        deadline: WaitDeadline,
        processes: ProcessWaitPolicy,
    ) -> Self {
        Self::accept_process_output(deadline, processes, TimerWaitPolicy::Run)
    }

    fn accept_process_output_without_timers(
        deadline: WaitDeadline,
        processes: ProcessWaitPolicy,
    ) -> Self {
        Self::accept_process_output(deadline, processes, TimerWaitPolicy::Suppress)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn accept_any_process_output_with_timers(timing: ProcessOutputWaitTiming) -> Self {
        Self::accept_process_output_with_timers(
            process_output_wait_deadline(timing),
            ProcessWaitPolicy::Any,
        )
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn accept_any_process_output_without_timers(timing: ProcessOutputWaitTiming) -> Self {
        Self::accept_process_output_without_timers(
            process_output_wait_deadline(timing),
            ProcessWaitPolicy::Any,
        )
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn accept_target_process_output_with_timers(
        timing: ProcessOutputWaitTiming,
        process: ProcessId,
        just_this_one: bool,
    ) -> Self {
        Self::accept_process_output_with_timers(
            process_output_wait_deadline(timing),
            ProcessWaitPolicy::target(process, just_this_one),
        )
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn accept_target_process_output_without_timers(
        timing: ProcessOutputWaitTiming,
        process: ProcessId,
        just_this_one: bool,
    ) -> Self {
        Self::accept_process_output_without_timers(
            process_output_wait_deadline(timing),
            ProcessWaitPolicy::target(process, just_this_one),
        )
    }

    fn read_command_input(deadline: WaitDeadline) -> Self {
        Self {
            deadline,
            keyboard: KeyboardWaitPolicy::ReadCommandInput,
            processes: ProcessWaitPolicy::ServiceAny,
            timers: TimerWaitPolicy::Run,
            // GNU `read_char` -> `kbd_buffer_get_event` (`src/process.c:5396-5402,5517`):
            // read_kbd = -1 (< 0).
            quit: WaitQuitPolicy::PreserveForReadChar,
            redisplay: true,
            special_input: SpecialInputWaitPolicy::ServiceOnly,
            idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy::Manage,
            command_read_unbounded: matches!(deadline, WaitDeadline::Forever),
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn read_command_input_until(deadline: Instant) -> Self {
        Self::read_command_input(WaitDeadline::until(deadline))
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn read_command_input_forever() -> Self {
        Self::read_command_input(WaitDeadline::Forever)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn with_command_read_unbounded(mut self, command_read_unbounded: bool) -> Self {
        self.command_read_unbounded = command_read_unbounded;
        self
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn service_once(redisplay: bool) -> Self {
        Self {
            deadline: WaitDeadline::Poll,
            keyboard: KeyboardWaitPolicy::ServiceSpecialOnly,
            processes: ProcessWaitPolicy::ServiceAny,
            timers: TimerWaitPolicy::Run,
            // Generic non-read_char poll (read_kbd = 0); `read_char`'s
            // preliminary service overrides this to `PreserveForReadChar`.
            quit: WaitQuitPolicy::CheckQuit,
            redisplay,
            special_input: SpecialInputWaitPolicy::ServiceOnly,
            idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy::Manage,
            command_read_unbounded: false,
        }
    }

    fn input_pending_poll(timers: TimerWaitPolicy) -> Self {
        Self {
            deadline: WaitDeadline::Poll,
            keyboard: KeyboardWaitPolicy::YieldOnCommandInput,
            processes: ProcessWaitPolicy::None,
            timers,
            // GNU `Finput_pending_p` / `detect_input_pending_run_timers`
            // (`src/keyboard.c:12042-12091`): Lisp-level poll, not read_kbd < 0.
            quit: WaitQuitPolicy::CheckQuit,
            redisplay: false,
            special_input: SpecialInputWaitPolicy::ServiceOnly,
            idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy::Manage,
            command_read_unbounded: false,
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn input_pending_without_timers() -> Self {
        Self::input_pending_poll(TimerWaitPolicy::Suppress)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn input_pending_with_timers() -> Self {
        Self::input_pending_poll(TimerWaitPolicy::Run)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn timer_service(redisplay: bool) -> Self {
        Self {
            deadline: WaitDeadline::Poll,
            keyboard: KeyboardWaitPolicy::ServiceSpecialOnly,
            processes: ProcessWaitPolicy::None,
            timers: TimerWaitPolicy::Run,
            // External timer service (`service_timers_with_redisplay`);
            // `read_char`'s preliminary/idle timer passes override this to
            // `PreserveForReadChar` (GNU `read_char` -> `timer_check`,
            // `src/keyboard.c:2693-2721`).
            quit: WaitQuitPolicy::CheckQuit,
            redisplay,
            special_input: SpecialInputWaitPolicy::Suppress,
            idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy::Manage,
            command_read_unbounded: false,
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn sleep_until(deadline: Instant) -> Self {
        Self {
            deadline: WaitDeadline::until(deadline),
            keyboard: KeyboardWaitPolicy::ServiceSpecialOnly,
            processes: ProcessWaitPolicy::ServiceAny,
            timers: TimerWaitPolicy::Run,
            // GNU `Fsleep_for` / `Fsit_for` (`src/process.c:5399`): read_kbd >= 0.
            quit: WaitQuitPolicy::CheckQuit,
            redisplay: false,
            special_input: SpecialInputWaitPolicy::ServiceOnly,
            idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy::Manage,
            command_read_unbounded: false,
        }
    }

    fn sleep_for_duration_until_timer_deadline(
        duration: Duration,
        timer_deadline: GnuTimerTimestamp,
    ) -> Self {
        Self {
            deadline: WaitDeadline::for_duration_with_timer_deadline(duration, timer_deadline),
            keyboard: KeyboardWaitPolicy::ServiceSpecialOnly,
            processes: ProcessWaitPolicy::ServiceAny,
            timers: TimerWaitPolicy::Run,
            // GNU `Fsleep_for` (`src/process.c:5399`): read_kbd >= 0.
            quit: WaitQuitPolicy::CheckQuit,
            redisplay: false,
            special_input: SpecialInputWaitPolicy::ServiceOnly,
            idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy::Manage,
            command_read_unbounded: false,
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn resize_ack(deadline: Instant) -> Self {
        Self {
            deadline: WaitDeadline::until(deadline),
            keyboard: KeyboardWaitPolicy::WaitForSpecialInput,
            processes: ProcessWaitPolicy::None,
            timers: TimerWaitPolicy::Suppress,
            // Neomacs renderer resize handshake (Lisp-level frame resize wait,
            // interruptible like read_kbd >= 0).
            quit: WaitQuitPolicy::CheckQuit,
            redisplay: false,
            special_input: SpecialInputWaitPolicy::CompleteOnResize,
            idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy::Manage,
            command_read_unbounded: false,
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn deadline(self) -> WaitDeadline {
        self.deadline
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn deadline_is_finite(self) -> bool {
        matches!(self.deadline, WaitDeadline::Until { .. })
    }

    fn timer_deadline(self) -> Option<GnuTimerTimestamp> {
        self.deadline.timer_deadline()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn deadline_is_forever(self) -> bool {
        matches!(self.deadline, WaitDeadline::Forever)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn target_process(self) -> Option<ProcessId> {
        self.processes.target_process()
    }

    fn to_fd_wait_interest(
        &self,
        terminal_id: u64,
    ) -> neovm_eval::emacs_core::eval::WaiterInterest {
        use neovm_eval::emacs_core::eval::{ProcessSelectInterest, WaiterInterest};
        let processes = match self.processes {
            ProcessWaitPolicy::None => ProcessSelectInterest::None,
            ProcessWaitPolicy::ServiceAny | ProcessWaitPolicy::Any => ProcessSelectInterest::Any,
            ProcessWaitPolicy::Target(id) | ProcessWaitPolicy::TlsHandshake(id) => {
                ProcessSelectInterest::Target {
                    target: id,
                    just_this_one: false,
                }
            }
            ProcessWaitPolicy::TargetOnly(id) => ProcessSelectInterest::Target {
                target: id,
                just_this_one: true,
            },
        };
        let keyboard = if self.keyboard.waits_for_host_input() {
            Some(terminal_id)
        } else {
            None
        };
        WaiterInterest {
            processes,
            keyboard,
            is_read_char: self.keyboard.sets_waiting_for_user_input(),
        }
    }

    fn resumed_select_process_mask(&self) -> super::process::types::ResumedSelectProcessMask {
        match self.processes {
            ProcessWaitPolicy::None => super::process::types::ResumedSelectProcessMask::None,
            ProcessWaitPolicy::TargetOnly(id) => {
                super::process::types::ResumedSelectProcessMask::TargetOnly(id)
            }
            ProcessWaitPolicy::ServiceAny
            | ProcessWaitPolicy::Any
            | ProcessWaitPolicy::Target(_)
            | ProcessWaitPolicy::TlsHandshake(_) => {
                super::process::types::ResumedSelectProcessMask::Claimed
            }
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn completes_on_any_process_activity(self) -> bool {
        matches!(self.processes, ProcessWaitPolicy::Any)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn completes_on_target_process_activity(self, process: ProcessId) -> bool {
        matches!(
            self.processes,
            ProcessWaitPolicy::Target(id) | ProcessWaitPolicy::TargetOnly(id) if id == process
        )
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn restricts_process_service_to_target(self) -> bool {
        self.processes.just_this_one()
    }

    fn services_process_output(self) -> bool {
        self.processes.services_processes()
    }

    fn process_output_service_request(self) -> ProcessOutputServiceRequest {
        match self.processes {
            ProcessWaitPolicy::None => ProcessOutputServiceRequest::none(),
            ProcessWaitPolicy::ServiceAny | ProcessWaitPolicy::Any => {
                ProcessOutputServiceRequest::any(None)
            }
            ProcessWaitPolicy::Target(target) | ProcessWaitPolicy::TlsHandshake(target) => {
                ProcessOutputServiceRequest::any(Some(target))
            }
            ProcessWaitPolicy::TargetOnly(target) => {
                ProcessOutputServiceRequest::target_only(target)
            }
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn services_special_input(self) -> bool {
        self.special_input.services_input()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn waits_for_host_input(self) -> bool {
        self.keyboard.waits_for_host_input()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn completes_on_command_input(self) -> bool {
        self.keyboard.input_query().is_some()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn sets_waiting_for_user_input(self) -> bool {
        self.keyboard.sets_waiting_for_user_input()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn preserves_quit_for_read_char(self) -> bool {
        matches!(self.quit, WaitQuitPolicy::PreserveForReadChar)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn runs_timers(self) -> bool {
        self.timers.allow()
    }

    /// The specific process this wait targets (`accept-process-output PROC`),
    /// if any.
    fn target_pid(self) -> Option<ProcessId> {
        self.processes.target_process()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn poll_or_deadline_elapsed(self, now: Instant) -> bool {
        matches!(self.deadline, WaitDeadline::Poll) || self.deadline.expired(now)
    }

    fn deadline_elapsed(self, now: Instant) -> bool {
        self.deadline.expired(now)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn base_timeout(self, now: Instant) -> Duration {
        self.deadline
            .remaining(now)
            .unwrap_or_else(|| Duration::from_secs(100_000))
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn needs_redisplay_after_service(
        self,
        special_input: SpecialInputServiceOutcome,
        outcome: WaitServiceOutcome,
    ) -> bool {
        // GNU `wait_reading_process_output` runs `redisplay_preserve_echo_area`
        // at the top of every loop iteration when `do_display` is set
        // (process.c), so a process filter/sentinel that modifies a displayed
        // buffer during the wait is reflected on screen without waiting for the
        // next keystroke. Neomacs gates redisplay on activity (a battery-minded
        // divergence from GNU's unconditional per-iteration redisplay), but that
        // gate MUST include process activity: a filter running is exactly when a
        // buffer may have changed. Omitting it left async output — eww "Loading…"
        // never resolving, comint/async-shell output, LSP — stale on screen until
        // the user pressed a key. `redisplay()` still no-ops via the unchanged
        // `RedisplaySignature` when the filter changed nothing displayed, so this
        // is strictly less aggressive than GNU.
        self.redisplay
            && (special_input.redisplay_needed()
                || outcome.has_timer_activity()
                || outcome.ran_process_callbacks())
    }

    fn needs_redisplay_after_command_input(
        self,
        special_input: SpecialInputServiceOutcome,
    ) -> bool {
        self.redisplay && special_input.redisplay_needed()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn completion_for(self, outcome: WaitServiceOutcome) -> Option<WaitCompletion> {
        if self.completes_on_command_input() && outcome.has_command_input_pending() {
            return Some(WaitCompletion::CommandInputPending);
        }

        // Timer and process callbacks can replace the displayed buffer. Return
        // to read_char so its bounded display maintenance can discover that
        // change even when its previous coverage request had no more work.
        // Only the command loop's UNBOUNDED read takes this exit: a bounded
        // read (a Lisp `read-char` timeout, the retirement wait) has a
        // deadline contract to honor, and GNU's loop keeps blocking until
        // that deadline when nothing but timers ran.
        // Only an UNBOUNDED read takes this exit: a bounded read (a Lisp
        // `read-char` timeout, the retirement wait) has a deadline contract to
        // honor, and GNU's loop keeps blocking until that deadline when
        // nothing but timers ran.  The gate is the read's own end time
        // (`command_read_unbounded`), not the wait's deadline: the command
        // loop's read is unbounded yet still arms internal maintenance
        // deadlines (auto-save, display coverage, delayed echo), and GNU's
        // `kbd_buffer_get_event` loop returns through this path so it can
        // re-check `Vunread_command_events` after a filter requeued one.
        if self.keyboard == KeyboardWaitPolicy::ReadCommandInput
            && self.command_read_unbounded
            && (outcome.has_timer_activity() || outcome.ran_process_callbacks())
        {
            return Some(WaitCompletion::DisplayActivity);
        }

        if self.processes.satisfied_by(outcome) {
            return Some(WaitCompletion::ProcessActivity);
        }

        match self.special_input {
            SpecialInputWaitPolicy::CompleteOnAny if outcome.has_special_input_activity() => {
                return Some(WaitCompletion::SpecialInputActivity);
            }
            SpecialInputWaitPolicy::CompleteOnResize if outcome.has_resize_activity() => {
                return Some(WaitCompletion::SpecialInputActivity);
            }
            SpecialInputWaitPolicy::Suppress
            | SpecialInputWaitPolicy::ServiceOnly
            | SpecialInputWaitPolicy::CompleteOnAny
            | SpecialInputWaitPolicy::CompleteOnResize => {}
        }

        None
    }

    fn needs_minimum_process_drain_before_completion(
        self,
        completion: WaitCompletion,
        outcome: WaitServiceOutcome,
    ) -> bool {
        completion == WaitCompletion::ProcessActivity && outcome.has_any_process_activity()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WaitCompletion {
    DisplayActivity,
    ProcessActivity,
    CommandInputPending,
    SpecialInputActivity,
    DeadlineElapsed,
    /// The wait's target process reached a status that ends the wait in GNU
    /// (`wait_reading_process_output` breaks when WAIT_PROC's status is
    /// neither `run` nor a pending connect) or no longer exists (reaped).
    /// `accept-process-output` returns nil for this, like a timeout.
    TargetProcessTerminated,
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) use neovm_eval::emacs_core::eval::input_hooks::CommandInputWaitOutcome;

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn command_input_outcome_from_completion(completion: WaitCompletion) -> CommandInputWaitOutcome {
    match completion {
        WaitCompletion::CommandInputPending => CommandInputWaitOutcome::InputPending,
        WaitCompletion::DeadlineElapsed | WaitCompletion::TargetProcessTerminated => {
            CommandInputWaitOutcome::DeadlineElapsed
        }
        WaitCompletion::DisplayActivity
        | WaitCompletion::ProcessActivity
        | WaitCompletion::SpecialInputActivity => CommandInputWaitOutcome::Interrupted,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessOutputWaitOutcome {
    ProcessActivity,
    NoProcessActivity,
}

impl ProcessOutputWaitOutcome {
    fn from_completion(completion: WaitCompletion) -> Self {
        match completion {
            WaitCompletion::ProcessActivity => Self::ProcessActivity,
            WaitCompletion::DisplayActivity
            | WaitCompletion::CommandInputPending
            | WaitCompletion::SpecialInputActivity
            | WaitCompletion::DeadlineElapsed
            | WaitCompletion::TargetProcessTerminated => Self::NoProcessActivity,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WaitProcessActivity {
    #[default]
    None,
    Any,
    Target,
}

impl WaitProcessActivity {
    fn record(self, target: bool) -> Self {
        if target || matches!(self, Self::Target) {
            Self::Target
        } else {
            Self::Any
        }
    }

    fn any(self) -> bool {
        matches!(self, Self::Any | Self::Target)
    }

    fn target(self) -> bool {
        matches!(self, Self::Target)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WaitSpecialInputActivity {
    #[default]
    None,
    Any,
    Resize,
}

impl WaitSpecialInputActivity {
    fn record(self, activity: Self) -> Self {
        match (self, activity) {
            (Self::Resize, _) | (_, Self::Resize) => Self::Resize,
            (Self::Any, _) | (_, Self::Any) => Self::Any,
            (Self::None, Self::None) => Self::None,
        }
    }

    fn any(self) -> bool {
        matches!(self, Self::Any | Self::Resize)
    }

    fn resize(self) -> bool {
        matches!(self, Self::Resize)
    }
}

/// Evidence owned by this service pass, never a second input queue. Requeued
/// Lisp events remain with their canonical reader; staged events remain with
/// the keyboard/frontend owner. Neither case consumes the pending event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
enum WaitCommandInput {
    #[default]
    None,
    Requeued,
    Staged,
}

static_assertions::assert_eq_size!(WaitCommandInput, bool);
static_assertions::assert_impl_all!(WaitCommandInput: Copy, Send, Sync);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WaitTargetDrain {
    /// No targeted read in this pass requires another loop iteration.
    #[default]
    NotSelected,
    /// A normal targeted read must enter MINIMUM.
    Minimum,
    /// The ended-target branch already drained and must leave the loop.
    Finished,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct WaitServiceOutcome {
    handshake_ready: bool,
    target_drain: WaitTargetDrain,
    process_activity: WaitProcessActivity,
    /// Non-output servicing ran during the wait: a connect completed, a
    /// sentinel/status-notify fired, or an EOF was handled. Kept SEPARATE from
    /// `process_activity` (which is output-bytes-only and gates wait
    /// completion, matching GNU's `got_some_output`) because a sentinel must
    /// not complete an `accept-process-output` — but it CAN change a displayed
    /// buffer (eww's completion callback runs in url-http's EOF sentinel), so
    /// the redisplay decision must see it.
    process_serviced: bool,
    special_input_activity: WaitSpecialInputActivity,
    timers_fired: bool,
    command_input: WaitCommandInput,
}

impl WaitServiceOutcome {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn has_any_process_activity(self) -> bool {
        self.process_activity.any()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn has_target_process_activity(self) -> bool {
        self.process_activity.target()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn absorb_process_activity(&mut self, process_outcome: ProcessOutputServiceOutcome) {
        if process_outcome.has_target_process_activity() {
            self.process_activity = self.process_activity.record(true);
        } else if process_outcome.has_any_process_activity() {
            self.process_activity = self.process_activity.record(false);
        }
        self.process_serviced |= process_outcome.has_serviced_activity();
    }

    /// Any process work ran that may have changed a displayed buffer — output
    /// bytes read (filters) or non-output servicing (sentinels/connects/EOF).
    /// Distinct from [`Self::has_any_process_activity`], which gates wait
    /// completion and stays output-only to match GNU's `got_some_output`.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn ran_process_callbacks(self) -> bool {
        self.process_activity.any() || self.process_serviced
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn absorb_special_input_activity(&mut self, special_input: SpecialInputServiceOutcome) {
        if special_input.has_resize_activity() {
            self.special_input_activity = self
                .special_input_activity
                .record(WaitSpecialInputActivity::Resize);
        } else if special_input.has_any_activity() {
            self.special_input_activity = self
                .special_input_activity
                .record(WaitSpecialInputActivity::Any);
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn has_special_input_activity(self) -> bool {
        self.special_input_activity.any()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn has_resize_activity(self) -> bool {
        self.special_input_activity.resize()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn record_command_input_pending(&mut self, input: WaitCommandInput) {
        match input {
            WaitCommandInput::None => {}
            WaitCommandInput::Requeued | WaitCommandInput::Staged => self.command_input = input,
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn has_command_input_pending(self) -> bool {
        match self.command_input {
            WaitCommandInput::None => false,
            WaitCommandInput::Requeued | WaitCommandInput::Staged => true,
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn record_timer_activity(&mut self, fired: bool) {
        self.timers_fired |= fired;
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn has_timer_activity(self) -> bool {
        self.timers_fired
    }
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
enum WaitProcessService {
    Poll,
    /// Post-select fallback when the shared OS poller was leased by another
    /// owner (`IdleScheduler`/`NativeMain`) so `wait_for_backend_events`
    /// returned `None` instead of decoding OS readiness directly.
    PollContended,
    /// Post-`SelectTurn::Switched` contended fallback: poll ONLY the fds in
    /// THIS wait's select mask (never unclaimed descriptors whose lock changed
    /// while parked; R1B1/R1C), while preserving pre-r10 `PollContended`
    /// semantics (`has_external_activity() == false`, `#22572` L2).
    PollContendedMasked(ProcessWaitEvents),
    Ready(ProcessWaitEvents),
}

enum WaitProcessPass {
    Poll,
    First,
    AfterBlock {
        service: WaitProcessService,
        run_timers: bool,
    },
    Minimum,
}

/// Proof that the caller owns GNU's MINIMUM turn after a normal targeted read.
/// The readiness adapter leaves exit notification to that turn.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct WaitMinimumDrain(());

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct WaitBlockActivity {
    notification_wakeup: bool,
    process_service: WaitProcessService,
}

impl WaitBlockActivity {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn poll() -> Self {
        Self {
            notification_wakeup: false,
            process_service: WaitProcessService::Poll,
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn poll_contended() -> Self {
        Self {
            notification_wakeup: false,
            process_service: WaitProcessService::PollContended,
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn ready_processes(processes: Vec<ProcessId>) -> Self {
        Self {
            notification_wakeup: false,
            process_service: WaitProcessService::Ready(ProcessWaitEvents::ready_processes(
                processes,
            )),
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn from_source_events(events: ProcessWaitEvents) -> Self {
        let notification_wakeup = events.has_notification_wakeup();
        let process_service = if !events.has_ready_processes()
            && !events.has_writable_processes()
            && !events.has_child_status_processes()
        {
            WaitProcessService::Poll
        } else {
            WaitProcessService::Ready(events)
        };
        Self {
            notification_wakeup,
            process_service,
        }
    }

    /// Construct post-`SelectTurn::Switched` activity without widening an empty
    /// masked event set back to an unmasked `WaitProcessService::Poll` over all
    /// live processes (attested GNU Emacs 31.1 R1B1 / R1C,
    /// `src/process.c:5605-5625, 5964-6005`).
    fn from_masked_select_events(events: ProcessWaitEvents) -> Self {
        Self {
            notification_wakeup: events.has_notification_wakeup(),
            process_service: WaitProcessService::Ready(events),
        }
    }

    /// Post-`SelectTurn::Switched` contended fallback: restrict polling to
    /// `select_mask` (R1B1/R1C) while preserving pre-r10 `PollContended`
    /// `has_external_activity() == false` so a contended zero-time poll does
    /// not spuriously flip `run_timers_after_block` (`#22572` L2).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn from_contended_select_mask(select_mask: &[ProcessId]) -> Self {
        let mut events = ProcessWaitEvents::default();
        events.ready_processes.extend_from_slice(select_mask);
        events.writable_processes.extend_from_slice(select_mask);
        Self {
            notification_wakeup: false,
            process_service: WaitProcessService::PollContendedMasked(events),
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn has_notification_wakeup(&self) -> bool {
        self.notification_wakeup
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn has_external_activity(&self) -> bool {
        self.notification_wakeup
            || matches!(
                &self.process_service,
                WaitProcessService::Ready(events)
                    if events.has_ready_processes()
                        || events.has_writable_processes()
                        || events.has_child_status_processes()
            )
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn into_process_service(self) -> WaitProcessService {
        self.process_service
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct WaitTimeoutChoice {
    pub(crate) duration: Duration,
    pub(crate) finite_deadline_timeout: bool,
    pub(crate) shortened_by_timer: bool,
}

impl WaitTimeoutChoice {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn run_timers_after_block(self, activity: &WaitBlockActivity, deadline_elapsed: bool) -> bool {
        if deadline_elapsed {
            return false;
        }

        self.shortened_by_timer || !self.finite_deadline_timeout || activity.has_external_activity()
    }
}

/// How the wait loop blocks for one iteration.
///
/// When a wait poller exists (the normal case on every OS) we block on it —
/// GNU's single `pselect` equivalent — watching input notifications and/or
/// process fds as the request requires (`Poller`). Without a poller (creation
/// failed / headless) we fall back to an explicit degraded primitive.
#[derive(Debug, PartialEq, Eq)]
enum WaitBlock {
    /// Zero timeout: service immediately, don't block.
    Poll,
    /// Block on the unified poller with the given interest.
    Poller(ProcessWaitBackendInterest),
    /// Block directly on the host-input channel (`recv_timeout`), ignoring
    /// process fds. Used when no poller exists, or when host input is wanted
    /// but process output is not *and* live process fds exist — polling those
    /// with no interest would spin (they stay readable), so we wait on the
    /// channel instead.
    HostInputChannel,
    /// No poller: poll process output via a short sleep + harvest all live.
    ProcessOutputSleep,
    /// No poller, pure timeout: blind sleep.
    Sleep,
}

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait WaitContextExt {
    fn service_wait_request_once(&mut self, request: &WaitRequest) -> Result<(), Flow>;

    fn service_input_pending_without_timers(&mut self) -> Result<(), Flow>;

    fn service_input_pending_with_timers(
        &mut self,
    ) -> Result<neovm_eval::emacs_core::eval::GuiBoundaryServiceActivity, Flow>;

    fn service_read_char_preliminary_redisplay(
        &mut self,
        idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy,
        redisplay_phase: neovm_eval::emacs_core::eval::keyboard::ReadCharRedisplayPhase,
    ) -> Result<(), Flow>;

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn service_timers_with_redisplay(&mut self) -> Result<(), Flow>;

    fn service_timers_without_redisplay(&mut self) -> Result<(), Flow>;

    fn swallow_events(&mut self, do_display: bool) -> Result<(), Flow>;

    fn service_wait_request_once_outcome(
        &mut self,
        request: &WaitRequest,
    ) -> Result<WaitServiceOutcome, Flow>;

    #[cfg(feature = "test-support")]
    fn service_wait_request_first_pass_for_test(
        &mut self,
        request: &WaitRequest,
    ) -> Result<WaitServiceOutcome, Flow>;

    #[cfg(feature = "test-support")]
    fn service_wait_request_source_events_outcome_for_test(
        &mut self,
        request: &WaitRequest,
        events: ProcessWaitEvents,
    ) -> Result<WaitServiceOutcome, Flow>;

    #[cfg(feature = "test-support")]
    fn service_wait_request_block_activity_for_test(
        &mut self,
        request: &WaitRequest,
        activity: WaitBlockActivity,
        run_timers: bool,
    ) -> Result<WaitServiceOutcome, Flow>;

    fn wait_for_tls_handshake(&mut self, id: ProcessId) -> Result<(), Flow>;

    fn wait_reading_process_output(&mut self, request: WaitRequest)
    -> Result<WaitCompletion, Flow>;

    fn wait_for_process_output(
        &mut self,
        request: ProcessOutputWaitRequest,
    ) -> Result<ProcessOutputWaitOutcome, Flow>;

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn wait_until(&mut self, deadline: Instant) -> Result<(), Flow>;

    fn wait_for_duration_until_timer_deadline(
        &mut self,
        duration: Duration,
        timer_deadline: GnuTimerTimestamp,
    ) -> Result<(), Flow>;

    fn wait_for_resize_ack_until(&mut self, deadline: Instant) -> Result<bool, Flow>;

    #[cfg(any(test, feature = "test-support"))]
    fn wait_for_command_input(
        &mut self,
        deadline: Option<Instant>,
    ) -> Result<CommandInputWaitOutcome, Flow>;

    fn wait_for_command_input_with_idle_policy(
        &mut self,
        deadline: Option<Instant>,
        idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy,
        command_read_unbounded: bool,
    ) -> Result<CommandInputWaitOutcome, Flow>;

    fn block_for_wait_request(
        &mut self,
        request: &WaitRequest,
        wait_time: Duration,
        fd_release_guard: &mut neovm_eval::emacs_core::eval::WaitFdClaimReleaseGuard,
    ) -> Result<WaitBlockActivity, Flow>;

    fn green_resumed_select_activity(&self, select_mask: &[ProcessId]) -> WaitBlockActivity;

    fn begin_waiting_for_user_input_if_requested(&mut self, request: &WaitRequest) -> Option<bool>;

    fn end_waiting_for_user_input(&mut self, restore: Option<bool>);

    fn next_gnu_timer_timeout(&self, timer_deadline: Option<GnuTimerTimestamp>)
    -> Option<Duration>;

    fn next_wait_request_timeout(&self, request: &WaitRequest, now: Instant) -> WaitTimeoutChoice;
}

// A phase can defer status publication only inside the wait loop that will
// perform the corresponding MINIMUM turn.
trait WaitProcessLoopExt {
    fn wait_block(&self, request: &WaitRequest, wait_time: Duration) -> WaitBlock;

    fn service_wait_request_first_pass(
        &mut self,
        request: &WaitRequest,
    ) -> Result<WaitServiceOutcome, Flow>;

    fn service_wait_request_block_activity(
        &mut self,
        request: &WaitRequest,
        activity: WaitBlockActivity,
        run_timers: bool,
    ) -> Result<WaitServiceOutcome, Flow>;

    fn service_wait_request_processes(
        &mut self,
        request: &WaitRequest,
        pass: WaitProcessPass,
    ) -> Result<WaitServiceOutcome, Flow>;

    fn wait_request_target_terminated(&self, request: &WaitRequest) -> bool;

    fn service_minimum_process_drain(
        &mut self,
        request: &WaitRequest,
    ) -> Result<WaitServiceOutcome, Flow>;

    fn complete_wait_after_required_minimum_drain(
        &mut self,
        request: &WaitRequest,
        outcome: &mut WaitServiceOutcome,
    ) -> Result<Option<WaitCompletion>, Flow>;

    fn requeued_command_input_for_wait_request(&self, request: &WaitRequest) -> WaitCommandInput;

    fn record_and_notify_status_changes(
        &mut self,
        request: &WaitRequest,
        site: WaitStatusNotifySite,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;

    fn wait_reading_process_output_inner(
        &mut self,
        request: WaitRequest,
    ) -> Result<WaitCompletion, Flow>;
}

/// GNU `wait_reading_process_output` (`src/process.c:5561-5565`):
/// `wait_proc && !EQ (wait_proc->status, Qrun) && !connecting_status (wait_proc->status)`.
/// Unlike `wait_request_target_terminated`, this gates strictly on the GNU
/// status predicate and does not include a live `TlsHandshake` whose handshake
/// state retired while the process is still running.
fn wait_request_target_status_ended(
    context: &neovm_eval::emacs_core::eval::Context,
    request: &WaitRequest,
) -> bool {
    request
        .target_pid()
        .is_some_and(|pid| process_status_ends_wait_for_pid(context, pid))
}

fn process_status_ends_wait_for_pid(
    context: &neovm_eval::emacs_core::eval::Context,
    pid: ProcessId,
) -> bool {
    context
        .processes()
        .get(pid)
        .is_none_or(super::process::process_status_ends_target_wait)
}

/// GNU `wait_reading_process_output` (`src/process.c:5563-5601`): drain only
/// `wait_proc->infd` until exhausted, without polling sibling processes.
fn drain_terminated_target_output(
    context: &mut neovm_eval::emacs_core::eval::Context,
    target: ProcessId,
) -> Result<ProcessOutputServiceOutcome, Flow> {
    let mut total = ProcessOutputServiceOutcome::default();
    let target_only = ProcessOutputServiceRequest::target_only(target);
    for _ in 0..MAX_MINIMUM_DRAIN_PASSES {
        let drained = context.poll_process_output_for_service_request(&target_only)?;
        total.absorb(drained);
        if !drained.has_any_process_activity() && !drained.has_serviced_activity() {
            break;
        }
    }
    Ok(total)
}

/// After-select notification owns its redraw before a bounded wait can
/// return DeadlineElapsed. Folding the activity into completion afterward
/// cannot repair a callback's display debt (GNU process.c:5554-5555, 5854-5855).
/// Keep the sealed notification-site token required by the underlying call.
fn record_notify_and_redisplay_status_changes(
    context: &mut neovm_eval::emacs_core::eval::Context,
    request: &WaitRequest,
    site: WaitStatusNotifySite,
) -> Result<ProcessOutputServiceOutcome, Flow> {
    let notified = context.record_and_notify_status_changes(request, site)?;
    if request.redisplay && notified.has_serviced_activity() {
        context.redisplay()?;
    }
    Ok(notified)
}

impl WaitContextExt for neovm_eval::emacs_core::eval::Context {
    fn service_wait_request_once(&mut self, request: &WaitRequest) -> Result<(), Flow> {
        let _ = self.service_wait_request_once_outcome(request)?;
        Ok(())
    }

    fn service_input_pending_without_timers(&mut self) -> Result<(), Flow> {
        self.service_wait_request_once(&WaitRequest::input_pending_without_timers())
    }

    fn service_input_pending_with_timers(
        &mut self,
    ) -> Result<neovm_eval::emacs_core::eval::GuiBoundaryServiceActivity, Flow> {
        use neovm_eval::emacs_core::eval::GuiBoundaryServiceActivity;
        // timer_check also drains safe callbacks. Preserve their display
        // opportunity without branding them as fired timers for wait completion.
        let safe_callbacks_pending = self.has_pending_safe_funcalls();
        let outcome =
            self.service_wait_request_once_outcome(&WaitRequest::input_pending_with_timers())?;
        Ok(
            if safe_callbacks_pending
                || outcome.has_timer_activity()
                || outcome.ran_process_callbacks()
            {
                GuiBoundaryServiceActivity::CallbacksRan
            } else {
                GuiBoundaryServiceActivity::Idle
            },
        )
    }

    /// GNU read_char checks for pending input with timer service before its
    /// preliminary redisplay (keyboard.c:2693-2721, 12042-12052). Keep the
    /// phases together so display hooks see timer changes and timer-created
    /// unread events, while process and special-input service stays afterward.
    fn service_read_char_preliminary_redisplay(
        &mut self,
        idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy,
        redisplay_phase: neovm_eval::emacs_core::eval::keyboard::ReadCharRedisplayPhase,
    ) -> Result<(), Flow> {
        // GNU's initial-frame and inhibit guards are inside redisplay, not
        // around timer-aware detection (xdisp.c:17369-17387). Neither guard
        // suppresses this timer-only pass; it preserves the current idle epoch.
        // GNU `read_char` -> `timer_check` (`src/keyboard.c:2693-2721`) does not
        // poll `maybe_quit`; keep any pending `QuitRequest` intact for
        // `read_char`'s atomic `QuitClaim`. Any C-g landing while a timer or
        // redisplay `:eval` actually executes Lisp is claimed by
        // `Context::run_main_lisp_in_read_char` (#18052 F6).
        let mut timer_request = WaitRequest::timer_service(false);
        timer_request.quit = WaitQuitPolicy::PreserveForReadChar;
        let timers = self.service_wait_request_once_outcome(&timer_request)?;
        // GNU `read_char` (`src/keyboard.c:2700-2721`, `:12042-12053`):
        // `detect_input_pending_run_timers(0)` runs due timers without forcing
        // display; if input became pending while `input_was_pending` is set,
        // skip redisplay.
        self.pull_ready_host_events_into_pending_queue()?;
        let input_pending = self.has_pending_read_char_host_input();
        let skip_for_pending_input = input_pending && self.input_was_pending();
        // A native maintenance deadline resumes this read; it is not GNU's
        // next read_char entry. Actual timer callbacks still own a redisplay
        // unless input stays pending under `input_was_pending`.
        if !skip_for_pending_input
            && (redisplay_phase
                == neovm_eval::emacs_core::eval::keyboard::ReadCharRedisplayPhase::Preliminary
                || timers.has_timer_activity())
        {
            self.set_input_was_pending(input_pending);
            self.redisplay_for_input_wait()?;
        }

        // Initial batch frames suppress display, including redisplay caused
        // by service, while retaining the input/process service pass.
        let mut request = WaitRequest::service_once(self.input_wait_redisplay_allowed());
        // Do not take another timer snapshot before read_char's unread-event
        // and deadline checks. A timer created by the batch above belongs to
        // a later wait pass (GNU keyboard.c:4911-4943, 2992-3010, 3061-3064).
        request.timers = TimerWaitPolicy::Suppress;
        request.quit = WaitQuitPolicy::PreserveForReadChar;
        request.idle_policy = idle_policy;
        self.service_wait_request_once(&request)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn service_timers_with_redisplay(&mut self) -> Result<(), Flow> {
        self.service_wait_request_once(&WaitRequest::timer_service(true))
    }

    fn service_timers_without_redisplay(&mut self) -> Result<(), Flow> {
        let mut request = WaitRequest::timer_service(false);
        request.quit = WaitQuitPolicy::PreserveForReadChar;
        self.service_wait_request_once(&request)
    }

    /// Mirrors GNU `swallow_events (bool do_display)` (`src/keyboard.c:4675-4686`),
    /// `get_input_pending (READABLE_EVENTS_DO_TIMERS_NOW)` (`src/keyboard.c:8049-8063`),
    /// and `readable_events (READABLE_EVENTS_DO_TIMERS_NOW)` (`src/keyboard.c:3637-3714`).
    ///
    /// Uniform owner rule across every timer-servicing wait path (`sit-for`,
    /// `sleep-for`, `accept-process-output`, `input-pending-p`, `redisplay`):
    /// ungated across Main, Green workers, and `ParallelActive` owners (the
    /// latter hold the serial `WorldTurn` lock via `ParallelClass::World`).
    /// All owners share the World's `CommandLoop` (`timers_run`, `keyboard`,
    /// `idle_start_time`) and `HostInputReceiver`, and route host-affine events
    /// through `Context::host_route_tier()`.
    fn swallow_events(&mut self, do_display: bool) -> Result<(), Flow> {
        // GNU `swallow_events` (`src/keyboard.c:4675-4686`) never re-syncs
        // `current_kboard`; frame/terminal switches already own kboard sync,
        // keeping the fast and slow paths identical after `set_current_kboard`.
        //
        // GNU `process_special_events ()` (`src/keyboard.c:4679`):
        // stage ready transport and thread events without discarding readable
        // command input or servicing internal media/presentation frontend
        // events (`PresentationRetired`, `LayoutInvalidated`,
        // `ImageStateChanged`). Internal frontend events stay queued for
        // command-loop / input-wait servicing so `Fredisplay` neither mutates
        // `media_generation` ahead of its own layout pass (breaking
        // cursor-only replay on unrelated async tool-bar decodes) nor loses
        // `ImageStateChanged`'s host half while `display_host` is taken.
        self.pull_ready_host_events_for_swallow_events()?;

        let old_timers_run = self.timers_run();
        // GNU `get_input_pending (READABLE_EVENTS_DO_TIMERS_NOW)` (`src/keyboard.c:8052-8060`):
        // `input_pending = (!NILP (Vquit_flag) || readable_events (flags));`
        // Short-circuit on `quit-flag` BEFORE `readable_events` / `timer_check`.
        //
        // GNU only runs a second `readable_events` pass after `gobble_input()`
        // when `!input_pending && (!interrupt_input || interrupts_deferred)`.
        // On Linux TTY/X11 (`interrupt_input == true`), input arrives
        // asynchronously and GNU runs `timer_check()` once per `swallow_events`
        // call. When no timer actually ran (`timers_run == old_timers_run`),
        // the trailing redisplay check is already false and we skip the
        // redundant second event pull and readability scan.
        if self.quit_flag_value().is_nil() {
            // GNU `readable_events (READABLE_EVENTS_DO_TIMERS_NOW)` (`src/keyboard.c:3639-3640`):
            // run `timer_check ()` before checking low-level readable events.
            let _ = self.service_pending_timers_with_wait_policy(false)?;
            if self.timers_run() != old_timers_run {
                self.pull_ready_host_events_for_swallow_events()?;
                if do_display && !self.has_pending_readable_events() {
                    // GNU `swallow_events` (`src/keyboard.c:4684-4685`):
                    // `redisplay_preserve_echo_area (7)`.
                    self.redisplay()?;
                }
            }
        }
        Ok(())
    }

    fn service_wait_request_once_outcome(
        &mut self,
        request: &WaitRequest,
    ) -> Result<WaitServiceOutcome, Flow> {
        self.service_wait_request_processes(request, WaitProcessPass::Poll)
    }

    #[cfg(feature = "test-support")]
    fn service_wait_request_first_pass_for_test(
        &mut self,
        request: &WaitRequest,
    ) -> Result<WaitServiceOutcome, Flow> {
        debug_assert!(request.target_pid().is_none());
        self.service_wait_request_first_pass(request)
    }

    #[cfg(feature = "test-support")]
    fn service_wait_request_source_events_outcome_for_test(
        &mut self,
        request: &WaitRequest,
        events: ProcessWaitEvents,
    ) -> Result<WaitServiceOutcome, Flow> {
        debug_assert!(request.target_pid().is_none());
        self.service_wait_request_block_activity(
            request,
            WaitBlockActivity::from_source_events(events),
            true,
        )
    }

    #[cfg(feature = "test-support")]
    fn service_wait_request_block_activity_for_test(
        &mut self,
        request: &WaitRequest,
        activity: WaitBlockActivity,
        run_timers: bool,
    ) -> Result<WaitServiceOutcome, Flow> {
        debug_assert!(request.target_pid().is_none());
        self.service_wait_request_block_activity(request, activity, run_timers)
    }

    fn wait_for_tls_handshake(&mut self, id: ProcessId) -> Result<(), Flow> {
        let mut request = WaitRequest::accept_target_process_output_with_timers(
            ProcessOutputWaitTiming::Forever,
            id,
            false,
        );
        request.processes = ProcessWaitPolicy::TlsHandshake(id);
        request.redisplay = true;
        self.wait_reading_process_output(request).map(|_| ())
    }

    fn wait_reading_process_output(
        &mut self,
        request: WaitRequest,
    ) -> Result<WaitCompletion, Flow> {
        // A reentrant wait must not repeatedly wake on its suspended caller's
        // TLS descriptor. Restore only still-live streams on every Flow exit.
        let candidates = self.processes().tls_handshake_process_ids();
        let suspended: Vec<_> = candidates
            .into_iter()
            .filter(|&id| {
                request.processes != ProcessWaitPolicy::TlsHandshake(id)
                    && self.processes_mut().suspend_tls_handshake_polling(id)
            })
            .collect();
        let result = {
            let mut depth_guard = self.enter_wait_reading_process_output_depth();
            depth_guard
                .context_mut()
                .wait_reading_process_output_inner(request)
        };
        for id in suspended {
            self.processes_mut().resume_tls_handshake_polling(id);
        }
        result
    }

    fn wait_for_process_output(
        &mut self,
        request: ProcessOutputWaitRequest,
    ) -> Result<ProcessOutputWaitOutcome, Flow> {
        self.wait_reading_process_output(WaitRequest::accept_process_output_request(request))
            .map(ProcessOutputWaitOutcome::from_completion)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn wait_until(&mut self, deadline: Instant) -> Result<(), Flow> {
        let _ = self.wait_reading_process_output(WaitRequest::sleep_until(deadline))?;
        Ok(())
    }

    fn wait_for_duration_until_timer_deadline(
        &mut self,
        duration: Duration,
        timer_deadline: GnuTimerTimestamp,
    ) -> Result<(), Flow> {
        let _ = self.wait_reading_process_output(
            WaitRequest::sleep_for_duration_until_timer_deadline(duration, timer_deadline),
        )?;
        Ok(())
    }

    fn wait_for_resize_ack_until(&mut self, deadline: Instant) -> Result<bool, Flow> {
        let completion = self.wait_reading_process_output(WaitRequest::resize_ack(deadline))?;
        Ok(completion == WaitCompletion::SpecialInputActivity)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn wait_for_command_input(
        &mut self,
        deadline: Option<Instant>,
    ) -> Result<CommandInputWaitOutcome, Flow> {
        let command_read_unbounded = deadline.is_none();
        self.wait_for_command_input_with_idle_policy(
            deadline,
            neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy::Manage,
            command_read_unbounded,
        )
    }

    fn wait_for_command_input_with_idle_policy(
        &mut self,
        deadline: Option<Instant>,
        idle_policy: neovm_eval::emacs_core::eval::keyboard::IdleTransitionPolicy,
        command_read_unbounded: bool,
    ) -> Result<CommandInputWaitOutcome, Flow> {
        let mut request = if let Some(deadline) = deadline {
            if deadline <= Instant::now() {
                return Ok(CommandInputWaitOutcome::DeadlineElapsed);
            }
            WaitRequest::read_command_input_until(deadline)
        } else {
            WaitRequest::read_command_input_forever()
        };
        request.idle_policy = idle_policy;
        request.command_read_unbounded |= command_read_unbounded;
        self.wait_reading_process_output(request)
            .map(command_input_outcome_from_completion)
    }

    fn block_for_wait_request(
        &mut self,
        request: &WaitRequest,
        wait_time: Duration,
        fd_release_guard: &mut neovm_eval::emacs_core::eval::WaitFdClaimReleaseGuard,
    ) -> Result<WaitBlockActivity, Flow> {
        // GNU computes this thread's select masks afresh for each select
        // (src/process.c:585-676): reads that a wait of another thread
        // withheld for a lock or claim that now admits this one go back into
        // the poller.
        super::process::types::rearm_lock_admitted_reads(self);
        // GNU `thread_select`: other Lisp threads run during the wait.
        // Mark Main idle in `read_char` ONLY across the non-Lisp wait window
        // (`green_select_switch` and the OS wait block) so parallel owners can
        // claim keyboard `C-g` while Main is parked in `read_char` (#18052 F5/S4).
        let read_char_idle = matches!(request.quit, WaitQuitPolicy::PreserveForReadChar);
        struct ReadCharIdleWaitGuard<'a> {
            ctx: &'a mut neovm_eval::emacs_core::eval::Context,
            prev: bool,
            active: bool,
        }
        impl Drop for ReadCharIdleWaitGuard<'_> {
            fn drop(&mut self) {
                if self.active {
                    self.ctx.set_read_char_idle_state(self.prev);
                }
            }
        }
        let prev_idle = if read_char_idle {
            self.set_read_char_idle_state(true)
        } else {
            false
        };
        let idle_guard = ReadCharIdleWaitGuard {
            ctx: self,
            prev: prev_idle,
            active: read_char_idle,
        };
        let interest = request.to_fd_wait_interest(idle_guard.ctx.active_keyboard_terminal_id());
        let wait_time = match idle_guard.ctx.green_select_switch_with_interest(
            wait_time,
            interest,
            Some(fd_release_guard),
        )? {
            neovm_eval::emacs_core::eval::SelectTurn::Switched => {
                // Re-arm ONLY process fds in this wait's select mask (claimed by
                // this thread or its explicit `just-this-one` target) BEFORE
                // zero-time decoding so `green_resumed_select_activity` sees ready
                // masked fds immediately without reading descriptors whose lock
                // changed while this thread was parked (attested GNU Emacs 31.1
                // R1B1 / R1C, `src/process.c:5605-5625, 5964-6005`).
                let select_mask = super::process::types::rearm_claimed_reads_for_resumed_select(
                    idle_guard.ctx,
                    request.resumed_select_process_mask(),
                );
                return Ok(idle_guard.ctx.green_resumed_select_activity(&select_mask));
            }
            neovm_eval::emacs_core::eval::SelectTurn::Block(wait_time) => wait_time,
        };
        // A simulated worker's finite select (`accept-process-output`,
        // `sit-for`, and any other `wait_reading_process_output` timeout)
        // must not occupy the one OS thread. The caller that released the
        // global lock continues. `thread-signal` does not wake the park
        // (src/thread.c:974-982). A poll or a forever wait stays here.
        if idle_guard.ctx.threads().current_thread_id() != 0
            && !idle_guard.ctx.green_threads_running()
            && !idle_guard.ctx.green_runtime_started()
        {
            if let Some(remaining) = request.deadline.remaining(Instant::now()) {
                if !remaining.is_zero() {
                    return Err(neovm_value::error::Flow::thread_blocked(
                        neovm_eval::emacs_core::threads::make_sleep_blocker(
                            remaining.as_secs_f64(),
                        ),
                        neovm_value::value::Value::NIL,
                    ));
                }
            }
        }
        // The simulated backend has one OS thread, so the release
        // `thread_select` performs (src/thread.c:613-643) is its only
        // chance to run created workers and resume unblocked waiters.
        // Green (Baton and parallel owners) and no-thread cases skip this.
        if !idle_guard.ctx.green_runtime_started() {
            // Simulated threads execute Lisp on this OS thread, so drop the
            // non-Lisp idle marker before running `sim_release_point`.
            if read_char_idle {
                idle_guard.ctx.set_read_char_idle_state(false);
            }
            idle_guard
                .ctx
                .sim_release_point(neovm_eval::emacs_core::threads::SimReleasePoint::Select)?;
            if read_char_idle {
                idle_guard.ctx.set_read_char_idle_state(true);
            }
        }
        // GNU FD_CLRs skipping channels for this one select and bounds that
        // select by the minimum `read_output_delay` (src/process.c:5684-5709).
        // `next_wait_request_timeout` already applied the minimum. A
        // level-triggered poller still reports a readable skipped fd at once,
        // so the fd has to leave the poll set for the wait. N skippers share
        // this one wait. The flags are cleared when it returns.
        let defer_adaptive = request.services_process_output()
            && request.target_process().is_none()
            && !wait_time.is_zero();
        let suspended = if defer_adaptive {
            super::process::types::suspend_skipping_adaptive_reads(idle_guard.ctx.processes())
        } else {
            Vec::new()
        };
        let _fd_block_guard = if !wait_time.is_zero() {
            let guard = idle_guard
                .ctx
                .green_fd_wait_claim_for_block(interest, Some(fd_release_guard));
            if guard.as_ref().is_some_and(|g| g.outcome().already_ready) {
                if defer_adaptive {
                    super::process::types::restore_skipping_adaptive_reads(
                        idle_guard.ctx.processes_mut(),
                        &suspended,
                    );
                }
                return Ok(WaitBlockActivity::poll());
            }
            guard
        } else {
            None
        };
        // Central F6 blocking-wait boundary: `block_for_wait_request` is the
        // one OS wait primitive under `read-event`, `read-char`, idle input
        // wait, `sleep-for`, `sit-for`, and `accept-process-output`. Suspend
        // Main/Context's QSBR pin to `EPOCH_INACTIVE (0)` ONLY around each
        // non-`Context`, zero-`Value` OS wait (`with_reclaim_suspended_for_wait_backend` /
        // `with_reclaim_suspended_for_os_wait`), keeping every `Context` / `Process`
        // state read and quit check pinned (Item 3 / N1 / B.5).
        let block_kind = idle_guard.ctx.wait_block(request, wait_time);
        let blocked = match block_kind {
            WaitBlock::Poll => Ok(WaitBlockActivity::poll()),
            WaitBlock::Poller(interest) => {
                // Mirror GNU: while blocked reading a command key,
                // `waiting-for-user-input-p` must report t. The channel path
                // sets this itself (see `wait_for_next_host_input_event`); the
                // poller path must set it explicitly around the block.
                let restore = idle_guard
                    .ctx
                    .begin_waiting_for_user_input_if_requested(request);
                let snapshot = if interest.wants_processes() {
                    idle_guard.ctx.processes().snapshot_wait_interests()
                } else {
                    Default::default()
                };
                let raw_events = idle_guard.ctx.with_reclaim_suspended_for_wait_backend(
                    "block_for_wait_request::poller",
                    |backend| backend.wait_for_events_snapshot(&snapshot, wait_time, interest),
                );
                #[cfg(any(test, feature = "test-support"))]
                if let Some(events) = &raw_events {
                    idle_guard
                        .ctx
                        .processes()
                        .observe_native_connect_writable_for_test(events);
                }
                let activity = match raw_events {
                    Some(events) => {
                        // `#22572` M1 (`SelectTurn::Block`): if a `SIGCHLD` or
                        // child-status `pidfd` woke this direct poller wait,
                        // fan out the signal wake to any `ParallelSelect`
                        // workers parked waiting on child status transitions.
                        //
                        // Note (`#22630` N3): `poll_events`/`poll_zero_timeout_linux`
                        // fold `SIGNAL_KEY` into `notification_wakeup` while
                        // `CHILD_SIGNAL_SEEN` stays true until a status walk
                        // clears it. If another thread ran a status walk and
                        // cleared `child_signal_seen()` between the handler and
                        // this check, that walk already harvested and published
                        // the child transition itself (no lost wake).
                        if events.has_child_status_processes()
                            || (events.has_notification_wakeup()
                                && crate::emacs_core::os_signal::child_signal_seen())
                        {
                            idle_guard.ctx.green_wake_selects_for_os_signal();
                        }
                        WaitBlockActivity::from_source_events(events)
                    }
                    None => WaitBlockActivity::poll_contended(),
                };
                idle_guard.ctx.end_waiting_for_user_input(restore);
                Ok(activity)
            }
            WaitBlock::HostInputChannel => idle_guard
                .ctx
                .wait_for_next_host_input_event(wait_time, request.sets_waiting_for_user_input())
                .map(|_| WaitBlockActivity::poll()),
            WaitBlock::ProcessOutputSleep => {
                let snapshot = idle_guard.ctx.processes().snapshot_wait_interests();
                let raw_events = idle_guard.ctx.with_reclaim_suspended_for_wait_backend(
                    "block_for_wait_request::process_output_sleep",
                    |backend| {
                        backend.wait_for_events_snapshot(
                            &snapshot,
                            wait_time,
                            ProcessWaitBackendInterest::ProcessesOnly,
                        )
                    },
                );
                #[cfg(any(test, feature = "test-support"))]
                if let Some(events) = &raw_events {
                    idle_guard
                        .ctx
                        .processes()
                        .observe_native_connect_writable_for_test(events);
                }
                let events = match raw_events {
                    Some(events) => events,
                    None => {
                        let fallback_sleep = wait_time.min(Duration::from_millis(10));
                        idle_guard.ctx.with_reclaim_suspended_for_os_wait(
                            "block_for_wait_request::process_output_sleep_fallback",
                            |_| {
                                std::thread::sleep(fallback_sleep);
                            },
                        );
                        ProcessWaitEvents::ready_processes(
                            idle_guard.ctx.processes().live_process_ids(),
                        )
                    }
                };
                Ok(WaitBlockActivity::from_source_events(events))
            }
            WaitBlock::Sleep => {
                idle_guard.ctx.with_reclaim_suspended_for_os_wait(
                    "block_for_wait_request::sleep",
                    |_| {
                        std::thread::sleep(wait_time);
                    },
                );
                Ok(WaitBlockActivity::ready_processes(Vec::new()))
            }
        };
        if defer_adaptive {
            super::process::types::restore_skipping_adaptive_reads(
                idle_guard.ctx.processes_mut(),
                &suspended,
            );
        }
        blocked
    }

    /// Decode readiness only after the Green owner reacquired the Baton.
    /// The idle scheduler observes raw OS events without borrowing the World.
    /// Process registrations are level-triggered, so a zero-time decode
    /// recovers writable connect/TLS interest as well as readable output.
    #[cold]
    #[inline(never)]
    fn green_resumed_select_activity(&self, select_mask: &[ProcessId]) -> WaitBlockActivity {
        self.processes()
            .wait_for_backend_events(
                Duration::ZERO,
                ProcessWaitBackendInterest::NotificationsAndProcesses,
            )
            .map_or_else(
                || {
                    // Shared OS poller is momentarily leased by `IdleScheduler` /
                    // `NativeMain`: fall back to nonblocking polling ONLY for
                    // the fds in THIS wait's select mask (never for unclaimed
                    // descriptors whose lock changed while this thread was
                    // parked; attested GNU Emacs 31.1 R1B1 / R1C), preserving
                    // pre-r10 `has_external_activity() == false` (`#22572` L2).
                    WaitBlockActivity::from_contended_select_mask(select_mask)
                },
                |mut events| {
                    // For any ready/writable process fd NOT in THIS wait's
                    // select mask: withhold it on the shared OS poller (preventing
                    // `MainNative` spin) and wake ONLY an existing parked
                    // `waiting_thread` claim holder (never waking an unclaimed
                    // fd's siblings; attested GNU Emacs 31.1 R1A/R1B1/R1C).
                    // Note (N1): latching `ready_pending = true` on a
                    // writable-only out-of-mask fd is intentional so a
                    // deferred connect/write never loses its wakeup if the
                    // holder exits before draining (at most one bounded empty
                    // `already_ready` pass on the next claim).
                    for &pid in events
                        .ready_processes
                        .iter()
                        .chain(events.writable_processes.iter())
                    {
                        if !select_mask.contains(&pid) {
                            self.green_fd_wait_withhold_claimed_process(pid);
                            self.green_fd_wait_wake_parked_claim_holder(pid);
                        }
                    }
                    // Restrict I/O readiness to the fds in THIS wait's select mask
                    // (GNU `Available` / `Writeok`, src/process.c:5964-6005). Keep
                    // `child_status_processes` and `notified` unfiltered: GNU
                    // unconditionally sets `child_signal_read_fd` in `Available`
                    // (`src/process.c:5633-5636`).
                    events
                        .ready_processes
                        .retain(|pid| select_mask.contains(pid));
                    events
                        .writable_processes
                        .retain(|pid| select_mask.contains(pid));
                    WaitBlockActivity::from_masked_select_events(events)
                },
            )
    }

    /// Set `waiting_for_user_input` for the duration of a poller block when the
    /// request reads a command key, returning the previous value to restore.
    fn begin_waiting_for_user_input_if_requested(&mut self, request: &WaitRequest) -> Option<bool> {
        if request.sets_waiting_for_user_input() {
            let previous = self.waiting_for_user_input();
            self.set_waiting_for_user_input(true);
            Some(previous)
        } else {
            None
        }
    }

    fn end_waiting_for_user_input(&mut self, restore: Option<bool>) {
        if let Some(previous) = restore {
            self.set_waiting_for_user_input(previous);
        }
    }

    fn next_gnu_timer_timeout(
        &self,
        timer_deadline: Option<GnuTimerTimestamp>,
    ) -> Option<Duration> {
        let ordinary = self.next_ordinary_gnu_timer_timeout_before(timer_deadline);
        let idle = self.next_idle_gnu_timer_timeout();

        match (ordinary, idle) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(timeout), None) | (None, Some(timeout)) => Some(timeout),
            (None, None) => None,
        }
    }

    fn next_wait_request_timeout(&self, request: &WaitRequest, now: Instant) -> WaitTimeoutChoice {
        let base_timeout = request.base_timeout(now);
        let mut timeout = base_timeout;
        let mut shortened_by_timer = false;

        if request.runs_timers() {
            if let Some(next) = self.next_gnu_timer_timeout(request.timer_deadline())
                && next < timeout
            {
                timeout = next;
                shortened_by_timer = true;
            }

            if self.processes().needs_periodic_process_poll() {
                timeout = timeout.min(Duration::from_millis(100));
            }
        }
        if request.services_process_output()
            && request.target_process().is_none()
            && let Some(next) = self.processes().adaptive_read_timeout()
        {
            timeout = timeout.min(next);
        }

        WaitTimeoutChoice {
            duration: timeout,
            finite_deadline_timeout: request.deadline_is_finite() && timeout == base_timeout,
            shortened_by_timer,
        }
    }
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.

impl WaitProcessLoopExt for neovm_eval::emacs_core::eval::Context {
    /// Choose how to block for one wait-loop iteration. See [`WaitBlock`].
    ///
    /// With a poller present (the normal case) this is GNU's single `pselect`:
    /// we accept input notifications whenever the request reads host input and
    /// the process fds whenever it services process output. The one wrinkle is
    /// `(host input, no process output)` while process fds are live: the poller
    /// is level-triggered, so polling readable-but-unserviced process fds with
    /// no interest would spin — there we block on the input channel instead.
    fn wait_block(&self, request: &WaitRequest, wait_time: Duration) -> WaitBlock {
        if wait_time.is_zero() {
            return WaitBlock::Poll;
        }

        let wants_input = request.waits_for_host_input();
        let wants_processes = request.services_process_output();

        if self.processes().has_wait_notification_backend() {
            use ProcessWaitBackendInterest::{
                NotificationsAndProcesses, NotificationsOnly, ProcessesOnly,
            };
            return match (wants_input, wants_processes) {
                (true, true) => WaitBlock::Poller(NotificationsAndProcesses),
                (true, false) => {
                    if self.processes().live_process_ids().is_empty() {
                        WaitBlock::Poller(NotificationsOnly)
                    } else if self.has_host_input() {
                        // Live process fds we won't service → channel, no spin.
                        WaitBlock::HostInputChannel
                    } else {
                        // No channel to drain; watch the live process fds.
                        WaitBlock::Poller(ProcessesOnly)
                    }
                }
                // Process output, or a pure timeout (sleep-for / sit-for timer
                // service): register notification interest too, so a cross-thread
                // `Poller::notify()` returns the block. For example, the input
                // bridge raises it on C-g and also sets `quit_requested`; the wait loop
                // then re-iterates and `maybe_quit()` raises Quit within one
                // iteration. This is neomacs' analogue of GNU's SIGINT
                // interrupting `pselect` inside `sleep-for` (read_kbd == 0): the
                // wait does not COMPLETE on the staged key (sleep-for's
                // `completes_on_command_input()` is false), it only wakes to
                // re-check the quit flag, and the key is reconciled later by the
                // command loop.
                (false, _) => WaitBlock::Poller(NotificationsAndProcesses),
            };
        }

        // No poller (creation failed / headless): explicit degraded fallbacks.
        if wants_input && self.has_host_input() {
            WaitBlock::HostInputChannel
        } else if wants_processes {
            WaitBlock::ProcessOutputSleep
        } else {
            WaitBlock::Sleep
        }
    }

    /// First pass of `wait_reading_process_output`: GNU runs `timer_check`
    /// (process.c:5490) BEFORE the `status_notify` of :5554, so a ripe timer
    /// fires ahead of the sentinel (and the output it drains) of a child that
    /// already exited while Lisp was busy.
    fn service_wait_request_first_pass(
        &mut self,
        request: &WaitRequest,
    ) -> Result<WaitServiceOutcome, Flow> {
        self.service_wait_request_processes(request, WaitProcessPass::First)
    }

    fn service_wait_request_block_activity(
        &mut self,
        request: &WaitRequest,
        activity: WaitBlockActivity,
        run_timers: bool,
    ) -> Result<WaitServiceOutcome, Flow> {
        if activity.has_notification_wakeup() {
            // Frontend input is one possible notification source.  Probing the
            // channel is harmless for diagnostics/DNS notifications and keeps
            // the generic notifier independent of its producers.
            let _ = self.stage_next_host_input_event_if_available()?;
        }
        // GNU process.c:5918-5921 checks requeued command input after select,
        // before the next timer/process-fd service pass. The outer wait has
        // already performed its after-select status notification here.
        let mut requeued = WaitServiceOutcome::default();
        requeued
            .record_command_input_pending(self.requeued_command_input_for_wait_request(request));
        if requeued.has_command_input_pending() {
            request.quit.service(self)?;
            return Ok(requeued);
        }
        let handshake_ready = match (request.processes, &activity.process_service) {
            (
                ProcessWaitPolicy::TlsHandshake(id),
                WaitProcessService::Ready(events) | WaitProcessService::PollContendedMasked(events),
            ) => {
                events.ready_processes_ref().contains(&id)
                    || events.writable_processes_ref().contains(&id)
            }
            // When the shared OS poller was leased by `IdleScheduler`/`NativeMain`
            // so `wait_for_backend_events` returned `PollContended`, allow the TLS
            // handshake loop to attempt one nonblocking `advance_handshake()` turn
            // rather than stalling in the wait loop.
            (ProcessWaitPolicy::TlsHandshake(_), WaitProcessService::PollContended) => true,
            _ => false,
        };
        let mut outcome = self.service_wait_request_processes(
            request,
            WaitProcessPass::AfterBlock {
                service: activity.into_process_service(),
                run_timers,
            },
        )?;
        outcome.handshake_ready = handshake_ready;
        Ok(outcome)
    }

    fn service_wait_request_processes(
        &mut self,
        request: &WaitRequest,
        pass: WaitProcessPass,
    ) -> Result<WaitServiceOutcome, Flow> {
        // GNU's kbd buffer is process-wide: a `THREAD_EVENT` a worker stored
        // while this wait blocked (`src/thread.c:1012`) is already visible to
        // the wait's command-input check below.  Stage it before that check so
        // a main thread parked in `read-event` wakes on the event instead of
        // sleeping to its deadline.
        self.stage_pending_thread_events()?;
        let mut outcome = WaitServiceOutcome::default();
        let mut special_input = if request.services_special_input() {
            self.service_wait_request_special_input_events_with_idle_policy(request.idle_policy)?
        } else {
            SpecialInputServiceOutcome::default()
        };
        outcome.absorb_special_input_activity(special_input);

        // Run timers before draining process output, matching GNU's
        // `wait_reading_process_output` (src/process.c): it runs `timer_check`
        // near the top of the loop (before `pselect`) and only reads readable
        // process fds afterwards, so timer callbacks fire before process
        // filters in the same service pass. `run_timers` is false when the
        // wait's deadline has already elapsed at wake time: GNU's loop-top
        // deadline check (process.c:5469-5478) precedes `timer_check`, so a
        // timer becoming ripe exactly at the deadline does not fire inside
        // this wait — while ready process fds from the final pselect are
        // still read.
        if !matches!(
            pass,
            WaitProcessPass::AfterBlock {
                run_timers: false,
                ..
            }
        ) && request.runs_timers()
        {
            // A non-local `throw` from a timer callback propagates out of the
            // wait to the matching outer `catch` (GNU `timer-event-handler`
            // catches `error` signals only).  `?` returns the throw up through
            // `accept-process-output` to the VM `catch`, e.g. the
            // `jsonrpc-request` catch tag completed by a zero-delay timer.
            // timer_check also drains deferred frame/terminal hooks before
            // checking timers (GNU keyboard.c:4763-4769). Those callbacks
            // can mutate displayed buffers without firing a timer. Retain
            // their display debt without changing wait completion activity.
            let safe_callbacks_pending = self.has_pending_safe_funcalls();
            outcome.record_timer_activity(self.service_pending_timers_with_wait_policy(false)?);
            if safe_callbacks_pending {
                special_input = special_input.after_callback();
            }
        }

        // A timer may request quit while inhibit-quit is temporarily bound.
        // Honor it before invoking display hooks or more process callbacks on
        // `read_kbd >= 0` waits; `read_kbd < 0` (`PreserveForReadChar`) skips
        // `maybe_quit()` per GNU `src/process.c:5396-5402` so `read_char`'s
        // atomic `QuitClaim` owns pending cross-thread quit requests.
        request.quit.service(self)?;

        // GNU process.c:5501-5504 returns after timer_check when a callback
        // queues unread-command-events. Preserve quit priority and leave the
        // list for read_char, rather than waiting for physical input/deadline.
        if self.requeued_command_input_for_wait_request(request) == WaitCommandInput::Requeued {
            // GNU's timer-triggered redisplay precedes its unread-input break
            // (process.c:5492-5504). A display hook may consume the event, so
            // obtain completion evidence again after that arbitrary Lisp.
            if request.needs_redisplay_after_service(special_input, outcome) {
                self.redisplay()?;
            }
            outcome.record_command_input_pending(
                self.requeued_command_input_for_wait_request(request),
            );
            return Ok(outcome);
        }

        let notified = match pass {
            WaitProcessPass::First => self.record_and_notify_status_changes(
                request,
                WaitStatusNotifySite::before_the_block(),
            )?,
            WaitProcessPass::Minimum => record_notify_and_redisplay_status_changes(
                self,
                request,
                WaitStatusNotifySite::before_the_block(),
            )?,
            WaitProcessPass::Poll | WaitProcessPass::AfterBlock { .. } => {
                ProcessOutputServiceOutcome::default()
            }
        };
        outcome.absorb_process_activity(notified);

        // GNU `wait_reading_process_output` (src/process.c:5561-5601): once
        // `wait_proc` is no longer running/connecting, drain only
        // `wait_proc->infd` until exhausted and break out of the wait without
        // polling or reading sibling processes (even when `just-this-one` is
        // nil). Gate strictly on the GNU status predicate (not live
        // `TlsHandshake` retirement).
        // A non-local `throw` from a process filter/sentinel callback likewise
        // propagates out of the wait to the matching outer `catch` (GNU's
        // `read_process_output`/`exec_sentinel` never catch throws).
        let process_outcome = if let Some(target) = request
            .target_pid()
            .filter(|&pid| process_status_ends_wait_for_pid(self, pid))
        {
            let drained = drain_terminated_target_output(self, target)?;
            outcome.target_drain = WaitTargetDrain::Finished;
            drained
        } else {
            let mut process_request = request.process_output_service_request();
            if !matches!(pass, WaitProcessPass::Poll)
                && matches!(
                    request.processes,
                    ProcessWaitPolicy::Target(_) | ProcessWaitPolicy::TargetOnly(_)
                )
            {
                process_request = process_request.with_minimum_drain(WaitMinimumDrain(()));
            }
            let process_service = match pass {
                WaitProcessPass::AfterBlock { service, .. } => service,
                WaitProcessPass::Minimum if self.processes().has_wait_notification_backend() => {
                    let activity = self
                        .processes()
                        .wait_for_backend_events(
                            Duration::ZERO,
                            ProcessWaitBackendInterest::ProcessesOnly,
                        )
                        .map_or_else(
                            WaitBlockActivity::poll_contended,
                            WaitBlockActivity::from_source_events,
                        );
                    if activity.has_notification_wakeup() {
                        let _ = self.stage_next_host_input_event_if_available()?;
                    }
                    activity.into_process_service()
                }
                WaitProcessPass::Poll | WaitProcessPass::First | WaitProcessPass::Minimum => {
                    WaitProcessService::Poll
                }
            };
            let output =
                match process_service {
                    WaitProcessService::Poll => {
                        self.poll_process_output_for_service_request(&process_request)?
                    }
                    WaitProcessService::PollContended => self
                        .poll_process_output_with_writable_for_service_request(&process_request)?,
                    WaitProcessService::Ready(events)
                    | WaitProcessService::PollContendedMasked(events) => self
                        .poll_ready_process_output_for_service_request(events, &process_request)?,
                };
            if process_request.minimum_drain().is_some() && output.has_target_process_activity() {
                outcome.target_drain = WaitTargetDrain::Minimum;
            }
            output
        };
        outcome.absorb_process_activity(process_outcome);

        // Ruling 5: GNU puts read host/tty events into the global `kbd_buffer`,
        // and `detect_input_pending()` is visible to every thread (`sit-for`
        // pushes back / never consumes). Never hide pending command input from
        // Main (or any waiter) behind another thread's keyboard claim.
        if let Some(query) = request.keyboard.input_query()
            && self.stage_pending_command_input_for_wait_request(query)?
        {
            outcome.record_command_input_pending(WaitCommandInput::Staged);
            if request.needs_redisplay_after_command_input(special_input) {
                self.redisplay()?;
            }
            return Ok(outcome);
        }
        if request.needs_redisplay_after_service(special_input, outcome) {
            self.redisplay()?;
        }
        Ok(outcome)
    }

    /// GNU ends a WAIT_PROC wait once the target process is no longer
    /// running/connecting (process.c drains remaining output, then breaks);
    /// output read during the final drain still wins via `completion_for`.
    fn wait_request_target_terminated(&self, request: &WaitRequest) -> bool {
        if let ProcessWaitPolicy::TlsHandshake(pid) = request.processes {
            // Deinitialization retires TLS ownership without changing the
            // process status. Wake its owner so negotiation can fail cleanly.
            if !self.processes().has_pending_tls_handshake(pid) {
                return true;
            }
        }
        wait_request_target_status_ended(self, request)
    }

    fn service_minimum_process_drain(
        &mut self,
        request: &WaitRequest,
    ) -> Result<WaitServiceOutcome, Flow> {
        let mut serviced =
            self.service_wait_request_processes(request, WaitProcessPass::Minimum)?;
        // A zero-time select can discover a child exit after loop-top
        // notification. GNU's :5854 notification handles it before returning.
        if serviced.target_drain == WaitTargetDrain::NotSelected
            && !serviced.has_command_input_pending()
        {
            let late = record_notify_and_redisplay_status_changes(
                self,
                request,
                WaitStatusNotifySite::after_the_block(),
            )?;
            serviced.absorb_process_activity(late);
        }
        Ok(serviced)
    }

    fn complete_wait_after_required_minimum_drain(
        &mut self,
        request: &WaitRequest,
        outcome: &mut WaitServiceOutcome,
    ) -> Result<Option<WaitCompletion>, Flow> {
        // Redisplay can also queue Lisp input after the timer/select checks.
        outcome.record_command_input_pending(self.requeued_command_input_for_wait_request(request));
        // The service pass checks for command input BEFORE its redisplay
        // step, so input that arrives during that redisplay (a frontend
        // completing its wake, a config whose echo traffic lands exactly
        // then) has missed the outcome's recording.  A wait that completes
        // on command input must not report a lesser completion while the
        // input is already pending: GNU's loop would keep iterating and
        // notice the input on the next pass, so the classification the
        // caller sees ("input pending") holds either way.  Re-stage once
        // here, after every callback of the pass has run.
        if request.completes_on_command_input()
            && !outcome.has_command_input_pending()
            && let Some(query) = request.keyboard.input_query()
            && self.stage_pending_command_input_for_wait_request(query)?
        {
            outcome.record_command_input_pending(WaitCommandInput::Staged);
        }
        // GNU `kbd_buffer_get_event` (`src/keyboard.c:4097-4100`): a pending
        // `quit-char` counts as available input for `read_char` (and for
        // `sit-for` when `inhibit-quit` is non-nil, `src/keyboard.c:1395`),
        // waking the wait so `read_char` synthesizes `quit-char` directly from
        // `Vquit_flag` / `quit_requested`. When `inhibit-quit` is nil outside
        // `read_char` (e.g. `sit-for` / `sleep-for`), leave the quit for
        // `maybe_quit()` below so it signals `quit` instead.
        if !outcome.has_command_input_pending()
            && self.has_pending_quit_char_for_read_char()
            && (request.sets_waiting_for_user_input()
                || (request.completes_on_command_input() && self.is_inhibit_quit_live()))
        {
            outcome.record_command_input_pending(WaitCommandInput::Staged);
        }
        let Some(completion) = request.completion_for(*outcome) else {
            return Ok(None);
        };

        // GNU's MINIMUM mode repeats zero-time select/read cycles until no
        // output is ready (process.c:5477, :5867-5870, :6021-6032). A single
        // readiness pass now yields after one read, so completing after just
        // one follow-up would leave a buffered burst for the next accept call.
        // Keep rotating sources and checking timers/quit between reads, for
        // both targeted and untargeted accepts, without blocking for new bytes.
        // Explicit PTY coding still controls output-before-status ordering in
        // the process service layer; it must not suppress the output drain.
        //
        // GNU has no pass limit here; the source must go quiet for the wait to
        // return. This port keeps the same exit for a ready burst, but bounds
        // the vacuum so a source that is readable at every pass cannot keep an
        // already-completed accept from yielding to timers and its caller.
        // At the default 64 KiB read cap, the bound covers 256 MiB; the
        // one-byte read-cap burst test still drains its whole 128-byte burst.
        //
        // A source left readable past the bound stays in its pipe: the next
        // accept reads it, exactly like GNU's deferred-output path. At the
        // default 64 KiB read cap the bound covers 256 MiB, far past a pipe's
        // usual capacity; a deliberately tiny read cap shrinks the covered
        // burst, and the rest still waits in the pipe instead of being dropped.
        // An ordinary read can end the target through its filter. That read
        // still needs the next MINIMUM turn and its timer check. Stop here
        // only if service actually took GNU's ended-target drain arm.
        if outcome.target_drain != WaitTargetDrain::Finished
            && request.needs_minimum_process_drain_before_completion(completion, *outcome)
        {
            for _ in 0..MAX_MINIMUM_DRAIN_PASSES {
                let drained = self.service_minimum_process_drain(request)?;
                if drained.target_drain == WaitTargetDrain::Finished {
                    outcome.target_drain = WaitTargetDrain::Finished;
                    break;
                }
                if !drained.has_any_process_activity() {
                    break;
                }
            }
        }

        Ok(Some(completion))
    }

    fn requeued_command_input_for_wait_request(&self, request: &WaitRequest) -> WaitCommandInput {
        // GNU keyboard.c:12065-12070 is CONSP(Vunread_command_events), not
        // requeued_events_pending_p (which also includes input-method queues).
        // The canonical peek preserves dynamic bindings and a nil first event.
        if request.completes_on_command_input() && self.peek_unread_command_event().is_some() {
            WaitCommandInput::Requeued
        } else {
            WaitCommandInput::None
        }
    }

    /// GNU's `got_some_output = status_notify (NULL, wait_proc)`
    /// (src/process.c:5554, :5854), with this port's `handle_child_signal`
    /// immediately in front of it.
    ///
    /// GNU splits the two: the record is made in the SIGCHLD handler and the
    /// notification here.  This port cannot record in a handler (the walk
    /// allocates and the table is the Lisp thread's), so it does both here --
    /// **in one call, and that is the invariant.**  A record made without the
    /// notification following it in the same call is what makes
    /// `(process-live-p p)` answer `nil` with the sentinel unrun, which is the
    /// state ledger 198 is about.
    ///
    /// GNU's return value is folded into `got_some_output`, which decides
    /// whether the wait made progress; this port's equivalent is the
    /// [`ProcessOutputServiceOutcome`] the caller absorbs into the wait's
    /// completion decision, so the notification's own output reads count for
    /// the wait exactly as GNU's do.
    fn record_and_notify_status_changes(
        &mut self,
        request: &WaitRequest,
        site: WaitStatusNotifySite,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        let target = request.target_process();
        // GNU `handle_child_signal`'s `FOR_EACH_PROCESS` walk (src/process.c:
        // 7734-7763).  GNU runs it in the SIGCHLD handler; this port cannot
        // (the process table is a `HashMap` owned by the Lisp thread and
        // iterating it allocates, which GNU's own two warnings above the
        // function forbid), so it runs here, at GNU's own `status_notify`
        // sites.  It is UNCONDITIONAL because GNU's own arming is not a
        // signal: `update_tick != process_tick` (:5524, :5845) is a counter,
        // and it is a performance short-circuit rather than the correctness
        // invariant -- deleting it from both of GNU's wait sites leaves GNU
        // correct, because `status_notify`'s body is guarded per process at
        // :7892.
        // GNU `status_notify (NULL, wait_proc)` (:5554, :5854), over the
        // processes whose own tick moved -- from ANY of GNU's eight sites, not
        // just the walk above.
        //
        // A delivery that races the walk sets the latch again after its poll.
        // GNU's wait does not return in that state: its handler records the
        // child before the wait's `status_notify` reads, and the read loop
        // rechecks child status before returning. Re-walk and notify while the
        // latch is set (bounded) so the sentinel runs inside the same wait,
        // which is ledger 180's sentinel-in-the-let contract.
        let mut outcome = ProcessOutputServiceOutcome::default();
        for _ in 0..4 {
            let _stamped = self.processes_mut().record_child_status_changes(site);
            outcome.absorb(self.notify_processes_with_unnotified_status_change(target)?);
            if !crate::emacs_core::os_signal::child_signal_seen() {
                break;
            }
        }
        Ok(outcome)
    }

    fn wait_reading_process_output_inner(
        &mut self,
        request: WaitRequest,
    ) -> Result<WaitCompletion, Flow> {
        // GNU `wait_reading_process_output_unwind` -> `clear_waiting_thread_info`
        // (`src/process.c:5265-5269, 5372, 682-692`): keep this thread's
        // `FdWaitTable` claims active across the post-select service/read pass
        // and clear ALL of this thread's claims on normal return or unwind
        // (including nested waits; an enclosing outer wait re-claims on its
        // next iteration).
        let mut fd_release_guard = self.new_wait_fd_claim_release_guard();
        // GNU `prev_wait_proc_nbytes_read` (`src/process.c:5868-5870, 6190-6192`):
        // complete a targeted wait when `wait_proc->nbytes_read` changes, even
        // if another thread performed the read.
        let prev_wait_proc_nbytes_read = request
            .target_pid()
            .map(|pid| self.processes().nbytes_read(pid));

        // GNU src/process.c:5540-5556, on the first pass through the loop:
        // before anything blocks, notify any status that changed while Lisp
        // was busy.  Here that means running `handle_child_signal`'s walk
        // first, because this port could not run it in the handler.
        // A zero-timeout wait never reaches the blocking select. GNU still
        // clears `read_output_skip` for that select (src/process.c:5702-5709)
        // without reading the skipped channels, so the next accept reads them.
        // Snapshot the ids first: the pass may arm a new skip on a channel it
        // does read.
        let zero_poll_skips = if matches!(request.deadline, WaitDeadline::Poll)
            && request.target_process().is_none()
        {
            self.processes().skipping_adaptive_read_ids()
        } else {
            Vec::new()
        };
        let mut outcome = self.service_wait_request_first_pass(&request)?;
        if !zero_poll_skips.is_empty() {
            self.processes_mut()
                .clear_adaptive_read_skips(&zero_poll_skips);
        }
        if let Some(completion) =
            self.complete_wait_after_required_minimum_drain(&request, &mut outcome)?
        {
            return Ok(completion);
        }
        if let (Some(pid), Some(prev)) = (request.target_pid(), prev_wait_proc_nbytes_read)
            && self.processes().nbytes_read(pid) != prev
        {
            return Ok(WaitCompletion::ProcessActivity);
        }
        if outcome.target_drain == WaitTargetDrain::Finished
            || self.wait_request_target_terminated(&request)
        {
            return Ok(WaitCompletion::TargetProcessTerminated);
        }
        if request.poll_or_deadline_elapsed(Instant::now()) {
            return Ok(WaitCompletion::DeadlineElapsed);
        }

        loop {
            // GNU `kbd_buffer_get_event` (`src/keyboard.c:4097-4100`): while
            // `read_char` is waiting for user input (`local_getcjmp` active),
            // a pending quit-char completes the wait as available input so
            // `read_char` synthesizes `quit_char`, records it, and clears
            // `Vquit_flag` only if `inhibit-quit` is non-nil (instead of
            // `maybe_quit` throwing `quit` out of the wait directly).
            if request.sets_waiting_for_user_input() && self.has_pending_quit_char_for_read_char() {
                return Ok(WaitCompletion::CommandInputPending);
            }
            // GNU `wait_reading_process_output` (`src/process.c:5396-5402`):
            //
            //     if (read_kbd >= 0)
            //       maybe_quit ();
            //     else if (pending_signals)
            //       process_pending_signals ();
            //
            // `CheckQuit` (`read_kbd >= 0`: `sleep-for`, `accept-process-output`,
            // etc.) calls `maybe_quit()` every iteration so C-g interrupts the
            // wait promptly (and returns Ok under `inhibit-quit`).
            // `PreserveForReadChar` (`read_kbd < 0`: `read_char` /
            // `kbd_buffer_get_event`) only services non-quit async signals so a
            // pending cross-thread `QuitRequest` is never drained into
            // `Vquit_flag` before `try_synthesize_quit_char_for_read_char`'s
            // atomic `Control::claim_quit_for_idle_reader`.
            request.quit.service(self)?;

            let now = Instant::now();
            if request.deadline_elapsed(now) {
                return Ok(WaitCompletion::DeadlineElapsed);
            }

            let wait_timeout = self.next_wait_request_timeout(&request, now);
            // A zero-time block does not enter the poller, and its following
            // service walks every live process. Leave the skip flags set
            // across that walk so the deferred channels are not read in the
            // same turn, then clear the snapshot. A positive wait clears the
            // flags inside `block_for_wait_request` after the poll returns.
            let zero_wait_skips =
                if wait_timeout.duration.is_zero() && request.target_process().is_none() {
                    self.processes().skipping_adaptive_read_ids()
                } else {
                    Vec::new()
                };
            let activity = self.block_for_wait_request(
                &request,
                wait_timeout.duration,
                &mut fd_release_guard,
            )?;
            // Service cross-thread eval-tasks (e.g. a diagnostics profile
            // capture) here: a `Poller::notify()` wakes this inner block without
            // host input, and the block would otherwise re-loop without ever
            // returning to the outer read_char drain point. Tasks are only the
            // diagnostics profiler ops today (safe at any wait point); a general
            // task must stay non-reentrant here.
            self.drain_eval_tasks();
            let deadline_elapsed = request.deadline_elapsed(Instant::now());
            let run_timers = wait_timeout.run_timers_after_block(&activity, deadline_elapsed);
            let notified = if matches!(request.quit, WaitQuitPolicy::PreserveForReadChar) {
                self.run_main_lisp_in_read_char(|ctx| {
                    record_notify_and_redisplay_status_changes(
                        ctx,
                        &request,
                        WaitStatusNotifySite::after_the_block(),
                    )
                })?
            } else {
                record_notify_and_redisplay_status_changes(
                    self,
                    &request,
                    WaitStatusNotifySite::after_the_block(),
                )?
            };
            outcome = self.service_wait_request_block_activity(&request, activity, run_timers)?;
            outcome.absorb_process_activity(notified);
            if !zero_wait_skips.is_empty() {
                self.processes_mut()
                    .clear_adaptive_read_skips(&zero_wait_skips);
            }

            let completion =
                self.complete_wait_after_required_minimum_drain(&request, &mut outcome)?;
            // GNU's ended-target arm breaks directly (process.c:5600).
            // The terminal drain may have run in a nested MINIMUM turn.
            if outcome.target_drain == WaitTargetDrain::Finished {
                return Ok(completion.unwrap_or(WaitCompletion::TargetProcessTerminated));
            }
            if let Some(completion) = completion {
                let late = if matches!(request.quit, WaitQuitPolicy::PreserveForReadChar) {
                    self.run_main_lisp_in_read_char(|ctx| {
                        record_notify_and_redisplay_status_changes(
                            ctx,
                            &request,
                            WaitStatusNotifySite::after_the_block(),
                        )
                    })?
                } else {
                    record_notify_and_redisplay_status_changes(
                        self,
                        &request,
                        WaitStatusNotifySite::after_the_block(),
                    )?
                };
                outcome.absorb_process_activity(late);
                return Ok(completion);
            }
            if let (Some(pid), Some(prev)) = (request.target_pid(), prev_wait_proc_nbytes_read)
                && self.processes().nbytes_read(pid) != prev
            {
                return Ok(WaitCompletion::ProcessActivity);
            }
            if self.wait_request_target_terminated(&request) {
                let late = record_notify_and_redisplay_status_changes(
                    self,
                    &request,
                    WaitStatusNotifySite::after_the_block(),
                )?;
                outcome.absorb_process_activity(late);
                return Ok(WaitCompletion::TargetProcessTerminated);
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/fine_deadline.rs"]
mod fine_deadline_tests;
