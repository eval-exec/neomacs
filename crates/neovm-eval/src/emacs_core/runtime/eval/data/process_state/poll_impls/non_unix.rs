use std::io;
use std::net::TcpStream;

use super::super::{
    ChildOutputReader, MasterPtyRegistrationToken, NetworkSocket, PollableResource, WithholdKey,
};

pub(in super::super) type MasterPtyTokenInner = ();

#[inline]
pub(in super::super) fn withhold_key_of_tcp(_stream: &TcpStream) -> Option<WithholdKey> {
    None
}

// SAFETY: on non-Unix targets pipes are not registered on the socket poller.
unsafe impl PollableResource for ChildOutputReader {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        _poller: &polling::Poller,
        _token: (),
        _event: polling::Event,
        _mode: polling::PollMode,
    ) -> io::Result<()> {
        Ok(())
    }

    unsafe fn modify_on_poller(
        &self,
        _poller: &polling::Poller,
        _token: (),
        _event: polling::Event,
        _mode: polling::PollMode,
    ) -> io::Result<()> {
        Ok(())
    }

    unsafe fn unregister_from_poller(&self, _poller: &polling::Poller, _token: ()) {}
}

// SAFETY: on non-Unix targets child stdin pipes are not registered on `Poller`.
unsafe impl PollableResource for std::fs::File {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        _poller: &polling::Poller,
        _token: (),
        _event: polling::Event,
        _mode: polling::PollMode,
    ) -> io::Result<()> {
        Ok(())
    }

    unsafe fn modify_on_poller(
        &self,
        _poller: &polling::Poller,
        _token: (),
        _event: polling::Event,
        _mode: polling::PollMode,
    ) -> io::Result<()> {
        Ok(())
    }

    unsafe fn unregister_from_poller(&self, _poller: &polling::Poller, _token: ()) {}
}

// SAFETY: on non-Unix targets `MasterPty` is not registered on the socket poller.
unsafe impl PollableResource for Box<dyn portable_pty::MasterPty + Send> {
    type RegistrationToken = MasterPtyRegistrationToken;

    fn capture_registration_token(&self) -> Self::RegistrationToken {
        MasterPtyRegistrationToken(())
    }

    unsafe fn add_to_poller(
        &self,
        _poller: &polling::Poller,
        _token: Self::RegistrationToken,
        _event: polling::Event,
        _mode: polling::PollMode,
    ) -> io::Result<()> {
        Ok(())
    }

    unsafe fn modify_on_poller(
        &self,
        _poller: &polling::Poller,
        _token: Self::RegistrationToken,
        _event: polling::Event,
        _mode: polling::PollMode,
    ) -> io::Result<()> {
        Ok(())
    }

    unsafe fn unregister_from_poller(
        &self,
        _poller: &polling::Poller,
        _token: Self::RegistrationToken,
    ) {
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
        }
    }
}
