use std::os::fd::RawFd;

use super::SIGNAL_KEY;

#[derive(Clone, Copy, Debug)]
pub(crate) struct PlatformSignalWake {
    fd: Option<RawFd>,
}

impl PlatformSignalWake {
    #[inline]
    pub(in super::super) const fn none() -> Self {
        Self { fd: None }
    }

    pub(in super::super) fn register(poller: Option<&polling::Poller>) -> Self {
        let fd = poller.and_then(|poller| {
            let fd = crate::emacs_core::eval::input_hooks::signal_wake_pipe_read_fd()?;
            // Register level-triggered so raw `epoll_wait` on the zero-timeout
            // fast path can never disarm `SIGNAL_KEY` (`EPOLLONESHOT`) before
            // falling back to `poll_events`, and blocking waits need no
            // per-call `epoll_ctl(MOD)` rearm.
            // SAFETY: the install report owns the descriptor for the process
            // lifetime, longer than every registration. The reserved event key
            // cannot collide with a real process identifier.
            unsafe {
                poller.add_with_mode(
                    fd,
                    polling::Event::readable(SIGNAL_KEY),
                    polling::PollMode::Level,
                )
            }
            .expect("cannot register evaluator signal wake pipe");
            Some(fd)
        });
        Self { fd }
    }

    #[inline]
    pub(in super::super) fn is_installed(&self) -> bool {
        self.fd.is_some()
    }

    #[cfg(test)]
    #[inline]
    pub(in super::super) fn clear(&mut self) {
        self.fd = None;
    }

    #[inline]
    pub(crate) fn drain_if_installed(&self) {
        if let Some(fd) = self.fd {
            crate::emacs_core::eval::input_hooks::drain_signal_wake_pipe(fd);
        }
    }

    #[inline]
    pub(in super::super) fn handle_poll_event(&self, event_key: usize) -> bool {
        if event_key == SIGNAL_KEY {
            self.drain_if_installed();
            true
        } else {
            false
        }
    }
}
