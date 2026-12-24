use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

use super::super::{PollableResource, WithholdKey};
use super::ChildStatusSource;

pub struct Source {
    pub pidfd: OwnedFd,
}

// SAFETY: `ChildStatusSource` registers and deletes its owned `pidfd` on Linux.
unsafe impl PollableResource for ChildStatusSource {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        // SAFETY: caller upholds `PollableResource::add_to_poller` contract.
        unsafe { poller.add_with_mode(&self.0.pidfd, event, mode) }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        poller.modify_with_mode(&self.0.pidfd, event, mode)
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        let _ = poller.delete(&self.0.pidfd);
    }

    fn scheduler_withhold_key(&self, _token: ()) -> Option<WithholdKey> {
        Some(WithholdKey::from_raw_fd(self.0.pidfd.as_raw_fd()))
    }
}
