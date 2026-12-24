use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};

use super::super::{PollableResource, WithholdKey};
use super::SerialPort;

pub struct Device {
    pub fd: OwnedFd,
}

// The std-trait impls stay beside the owned types (stage-4 W5/E13): `Device`
// and `SerialPort` live in the evaluator, so their `AsRawFd`/`io::Read`/
// `io::Write` implementations cannot stay in the system layer. The bodies are
// GNU's `emacs_read`/`emacs_write` shape: retry on `EINTR`, one syscall.
impl AsRawFd for Device {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl io::Read for SerialPort {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            // SAFETY: `read` writes at most `buffer.len()` bytes through the
            // pointer, and the descriptor is owned by `self`.
            let count = unsafe {
                libc::read(
                    self.0.fd.as_raw_fd(),
                    buffer.as_mut_ptr().cast::<libc::c_void>(),
                    buffer.len(),
                )
            };
            match usize::try_from(count) {
                Ok(count) => return Ok(count),
                Err(_) => {
                    let err = io::Error::last_os_error();
                    if err.kind() != io::ErrorKind::Interrupted {
                        return Err(err);
                    }
                }
            }
        }
    }
}

impl io::Write for SerialPort {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        loop {
            // SAFETY: `write` reads at most `buffer.len()` bytes through the
            // pointer, and the descriptor is owned by `self`.
            let count = unsafe {
                libc::write(
                    self.0.fd.as_raw_fd(),
                    buffer.as_ptr().cast::<libc::c_void>(),
                    buffer.len(),
                )
            };
            match usize::try_from(count) {
                Ok(count) => return Ok(count),
                Err(_) => {
                    let err = io::Error::last_os_error();
                    if err.kind() != io::ErrorKind::Interrupted {
                        return Err(err);
                    }
                }
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// SAFETY: `SerialPort` registers and deletes its owned serial fd on Unix.
unsafe impl PollableResource for SerialPort {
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
        unsafe { poller.add_with_mode(&self.0.fd, event, mode) }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        poller.modify_with_mode(&self.0.fd, event, mode)
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        let _ = poller.delete(&self.0.fd);
    }

    fn scheduler_withhold_key(&self, _token: ()) -> Option<WithholdKey> {
        Some(WithholdKey::from_raw_fd(self.0.fd.as_raw_fd()))
    }
}
