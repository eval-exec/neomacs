use std::io;
use std::net::TcpStream;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};

use polling::AsSource;

use super::super::{
    ChildOutputReader, MasterPtyRegistrationToken, NetworkSocket, PollRegistration,
    PollableResource, WithholdKey,
};

pub(in super::super) type MasterPtyTokenInner = Option<RawFd>;

#[inline]
pub(in super::super) fn withhold_key_of_tcp(stream: &TcpStream) -> Option<WithholdKey> {
    Some(WithholdKey::from_raw_fd(stream.as_raw_fd()))
}

impl<T: PollableResource + AsRawFd> AsRawFd for PollRegistration<T> {
    fn as_raw_fd(&self) -> RawFd {
        (**self).as_raw_fd()
    }
}

impl<T: PollableResource + AsFd> AsFd for PollRegistration<T> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        (**self).as_fd()
    }
}

impl ChildOutputReader {
    /// Raw OS file descriptor when backed directly by an OS pipe/file rather
    /// than a test-injected `Read` wrapper.
    pub fn raw_os_fd(&self) -> Option<RawFd> {
        match self {
            Self::Stdout(file) => Some(file.as_raw_fd()),
            Self::Shared(pipe) => Some(pipe.as_raw_fd()),
            #[cfg(any(test, feature = "test-support"))]
            Self::Injected(_) => None,
        }
    }
}

impl AsRawFd for ChildOutputReader {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Stdout(stdout) => stdout.as_raw_fd(),
            Self::Shared(pipe) => pipe.as_raw_fd(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Injected(pipe) => pipe.as_raw_fd(),
        }
    }
}

impl AsFd for ChildOutputReader {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Stdout(stdout) => stdout.as_fd(),
            Self::Shared(pipe) => pipe.as_fd(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Injected(pipe) => pipe.as_fd(),
        }
    }
}

// SAFETY: `ChildOutputReader` registers and deletes its own `AsFd` descriptor
// on Unix.
unsafe impl PollableResource for ChildOutputReader {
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
        unsafe { poller.add_with_mode(&self.as_fd().source(), event, mode) }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        poller.modify_with_mode(self.as_fd(), event, mode)
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        let _ = poller.delete(self.as_fd());
    }

    fn scheduler_withhold_key(&self, _token: ()) -> Option<WithholdKey> {
        Some(WithholdKey::from_raw_fd(self.as_raw_fd()))
    }
}

// SAFETY: `std::fs::File` registers and deletes its own `AsFd` descriptor on
// Unix.
unsafe impl PollableResource for std::fs::File {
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
        unsafe { poller.add_with_mode(&self.as_fd().source(), event, mode) }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        poller.modify_with_mode(self.as_fd(), event, mode)
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        let _ = poller.delete(self.as_fd());
    }
}

// SAFETY: `portable_pty::MasterPty` owns its master fd on Unix
// (`UnixMasterPty` holds one fixed `FileDescriptor` for its entire lifetime).
// `capture_registration_token` snapshots `as_raw_fd()` once into the
// unforgeable private-field `MasterPtyRegistrationToken`, and `add_to_poller`,
// `modify_on_poller`, and `unregister_from_poller` are all `unsafe fn`s that
// require `token` to come from this exact live `self`, so safe code can neither
// forge a descriptor nor replay a token across objects or after drop.
unsafe impl PollableResource for Box<dyn portable_pty::MasterPty + Send> {
    type RegistrationToken = MasterPtyRegistrationToken;

    fn capture_registration_token(&self) -> Self::RegistrationToken {
        MasterPtyRegistrationToken(self.as_raw_fd())
    }

    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        token: Self::RegistrationToken,
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        let Some(raw_fd) = token.0 else {
            return Ok(());
        };
        // SAFETY: caller guarantees `token` came from this exact live
        // `self`'s `capture_registration_token`, `self` owns this open PTY
        // master descriptor until unregistration, and caller upholds
        // `PollableResource::add_to_poller`.
        unsafe {
            let borrowed = BorrowedFd::borrow_raw(raw_fd);
            poller.add_with_mode(&borrowed.source(), event, mode)
        }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        token: Self::RegistrationToken,
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        let Some(raw_fd) = token.0 else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "PTY master has no raw fd",
            ));
        };
        // SAFETY: caller guarantees `token` came from this exact live
        // `self`'s `capture_registration_token` while `self` owns `raw_fd`.
        let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
        poller.modify_with_mode(borrowed, event, mode)
    }

    unsafe fn unregister_from_poller(
        &self,
        poller: &polling::Poller,
        token: Self::RegistrationToken,
    ) {
        if let Some(raw_fd) = token.0 {
            // SAFETY: caller guarantees `token` came from this exact live
            // `self`'s `capture_registration_token` while `self` owns `raw_fd`.
            let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
            let _ = poller.delete(borrowed);
        }
    }

    fn scheduler_withhold_key(&self, token: Self::RegistrationToken) -> Option<WithholdKey> {
        token.0.map(WithholdKey::from_raw_fd)
    }
}

// SAFETY: every `NetworkSocket` variant registers and deletes its single owned
// socket descriptor.
unsafe impl PollableResource for NetworkSocket {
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
        unsafe {
            match self {
                Self::TcpStream(stream) => poller.add_with_mode(stream, event, mode),
                Self::TcpListener(listener) => poller.add_with_mode(listener, event, mode),
                Self::UdpSocket(socket) => poller.add_with_mode(socket, event, mode),
                Self::SeqpacketStream(socket) | Self::SeqpacketListener(socket) => {
                    poller.add_with_mode(socket, event, mode)
                }
                Self::UnixStream(stream) => poller.add_with_mode(stream, event, mode),
                Self::UnixListener(listener) => poller.add_with_mode(listener, event, mode),
                Self::UnixDatagram(socket) => poller.add_with_mode(socket, event, mode),
            }
        }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        match self {
            Self::TcpStream(stream) => poller.modify_with_mode(stream, event, mode),
            Self::TcpListener(listener) => poller.modify_with_mode(listener, event, mode),
            Self::UdpSocket(socket) => poller.modify_with_mode(socket, event, mode),
            Self::SeqpacketStream(socket) | Self::SeqpacketListener(socket) => {
                poller.modify_with_mode(socket, event, mode)
            }
            Self::UnixStream(stream) => poller.modify_with_mode(stream, event, mode),
            Self::UnixListener(listener) => poller.modify_with_mode(listener, event, mode),
            Self::UnixDatagram(socket) => poller.modify_with_mode(socket, event, mode),
        }
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        match self {
            Self::TcpStream(stream) => {
                let _ = poller.delete(stream);
            }
            Self::TcpListener(listener) => {
                let _ = poller.delete(listener);
            }
            Self::UdpSocket(socket) => {
                let _ = poller.delete(socket);
            }
            Self::SeqpacketStream(socket) | Self::SeqpacketListener(socket) => {
                let _ = poller.delete(socket);
            }
            Self::UnixStream(stream) => {
                let _ = poller.delete(stream);
            }
            Self::UnixListener(listener) => {
                let _ = poller.delete(listener);
            }
            Self::UnixDatagram(socket) => {
                let _ = poller.delete(socket);
            }
        }
    }

    fn scheduler_withhold_key(&self, _token: ()) -> Option<WithholdKey> {
        let raw_fd = match self {
            Self::TcpStream(stream) => stream.as_raw_fd(),
            Self::TcpListener(listener) => listener.as_raw_fd(),
            Self::UdpSocket(socket) => socket.as_raw_fd(),
            Self::SeqpacketStream(socket) | Self::SeqpacketListener(socket) => socket.as_raw_fd(),
            Self::UnixStream(stream) => stream.as_raw_fd(),
            Self::UnixListener(listener) => listener.as_raw_fd(),
            Self::UnixDatagram(socket) => socket.as_raw_fd(),
        };
        Some(WithholdKey::from_raw_fd(raw_fd))
    }
}
