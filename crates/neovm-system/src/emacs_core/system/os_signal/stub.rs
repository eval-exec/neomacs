//! Non-Unix fallback backend for `os_signal` (targets without POSIX signals).

use super::{HandledSignal, InstallReport, PreviousDisposition, platform};

pub(super) fn child_signal_handler_installed() -> bool {
    false
}

pub(super) fn child_signal_wake_active() -> bool {
    false
}

pub(super) fn reclaim_child_signal() -> bool {
    false
}

pub(super) fn install_once() -> InstallReport {
    InstallReport {
        previous: [PreviousDisposition::Unknown; HandledSignal::COUNT],
        installed: [false; HandledSignal::COUNT],
        wake_pipe: platform::create_wake_pipe(),
    }
}

pub(super) fn install_termination(_noninteractive: bool) {}

pub(super) fn write_fatal_abort_diagnostic() {}

pub(super) fn terminate_with_abort(_print_backtrace: bool) -> ! {
    std::process::abort()
}

pub(super) fn take_termination_signal() -> Option<i32> {
    None
}

pub(super) fn has_pending_termination() -> bool {
    false
}

pub(super) fn poll_termination_for_leaf() -> bool {
    neovm_eval::emacs_core::eval::ASYNC_ATTENTION
        .take(neovm_eval::emacs_core::eval::AsyncSource::TerminationSignal);
    false
}
