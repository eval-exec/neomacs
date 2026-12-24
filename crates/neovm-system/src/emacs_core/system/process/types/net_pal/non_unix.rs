use neovm_eval::emacs_core::eval::data::process_state::{
    NetworkSocket, Process, ProcessReadScratch, READ_SCRATCH_RETAIN_CAP,
};
use neovm_value::tagged::value::SymbolMode;
use socket2::SockRef;

use super::super::{ProcessBytesRead, ProcessOutputDestination};

#[inline]
pub(in super::super) fn socket_is_datagram(socket: &NetworkSocket) -> bool {
    matches!(socket, NetworkSocket::UdpSocket(_))
}

#[inline]
pub(in super::super) fn process_pending_connect_ready_for_poll(_proc: &Process) -> bool {
    // Do not complete `:nowait` connects when nonblocking writability
    // cannot be probed; calling `complete_pending_network_connect` on an
    // in-progress connect could observe `SO_ERROR == 0` and mark it open
    // prematurely.
    false
}

#[inline]
pub(in super::super) fn sock_ref_for_network_socket(socket: &NetworkSocket) -> SockRef<'_> {
    match socket {
        NetworkSocket::TcpStream(stream) => SockRef::from(stream),
        NetworkSocket::TcpListener(listener) => SockRef::from(listener),
        NetworkSocket::UdpSocket(socket) => SockRef::from(socket),
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(in super::super) fn try_read_network_stream_fast_path(
    _proc: &mut Process,
    _scratch: &mut ProcessReadScratch,
    _read_len: usize,
    _destination: ProcessOutputDestination,
    _coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    _mode: SymbolMode,
    _global_null_inhibition: bool,
) -> Option<ProcessBytesRead> {
    None
}

#[inline]
pub(in super::super) fn network_datagram_poll_ready(_socket: &NetworkSocket) -> bool {
    true
}

#[inline]
pub(in super::super) fn network_read_init_len(_socket: &NetworkSocket, read_len: usize) -> usize {
    read_len.min(READ_SCRATCH_RETAIN_CAP)
}

#[inline]
pub(in super::super) fn listener_ready_for_accept(socket: &NetworkSocket) -> Option<bool> {
    match socket {
        NetworkSocket::TcpListener(_) => Some(true),
        _ => None,
    }
}
