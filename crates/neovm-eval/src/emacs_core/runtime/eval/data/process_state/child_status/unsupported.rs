use std::io;

use super::super::{PollableResource, WithholdKey};
use super::ChildStatusSource;

pub enum Source {}

// SAFETY: `ChildStatusSource` is uninhabited on non-Linux targets.
unsafe impl PollableResource for ChildStatusSource {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        _poller: &polling::Poller,
        _token: (),
        _event: polling::Event,
        _mode: polling::PollMode,
    ) -> io::Result<()> {
        match self.0 {}
    }

    unsafe fn modify_on_poller(
        &self,
        _poller: &polling::Poller,
        _token: (),
        _event: polling::Event,
        _mode: polling::PollMode,
    ) -> io::Result<()> {
        match self.0 {}
    }

    unsafe fn unregister_from_poller(&self, _poller: &polling::Poller, _token: ()) {
        match self.0 {}
    }

    fn scheduler_withhold_key(&self, _token: ()) -> Option<WithholdKey> {
        match self.0 {}
    }
}
