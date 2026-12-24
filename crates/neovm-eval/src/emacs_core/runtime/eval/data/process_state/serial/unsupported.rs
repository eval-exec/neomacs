use std::io;

use super::super::PollableResource;
use super::SerialPort;

/// Platforms with no serial backend at all (the `_` arm of `sys/serial.rs`'s
/// module selection): uninhabited.
pub enum Device {}

// Platforms with no serial backend: `Device` is uninhabited
// (`unsupported_backend::open` never returns `Ok`). The call sites still name
// `Read`/`Write`; these bodies are the same `match *device {}` the backend
// uses, so such a target type-checks without a fd.
impl io::Read for SerialPort {
    fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
        let device = &self.0;
        match *device {}
    }
}

impl io::Write for SerialPort {
    fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
        let device = &self.0;
        match *device {}
    }

    fn flush(&mut self) -> io::Result<()> {
        let device = &self.0;
        match *device {}
    }
}

// SAFETY: `SerialPort` is uninhabited on unsupported platforms.
unsafe impl PollableResource for SerialPort {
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
}
