use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::Path;

use neovm_eval::emacs_core::eval::data::process_state::{
    NetworkSocket, NetworkSocketOptionSpec, PendingNetworkConnect, Process, ProcessReadScratch,
    READ_SCRATCH_RETAIN_CAP, UninitReadScratchGuard,
};
use neovm_value::error::Flow;
use neovm_value::tagged::value::SymbolMode;
use neovm_value::value::Value;
use socket2::{Domain, SockAddr, SockRef, Socket, Type};

use super::super::super::sys;
use super::super::pipe_io::{
    fd_poll_ready_for_read, fd_poll_ready_for_write, raw_fd_read_target_len, read_raw_fd_uninit,
    unix_datagram_read_target_len,
};
use super::super::{
    ProcessBytesRead, ProcessOutputDestination, ProcessReadOutcome, apply_network_socket_options,
    network_socket_io_error, process_output_read_from_io_result,
};

#[inline]
pub(in super::super) fn socket_is_datagram(socket: &NetworkSocket) -> bool {
    matches!(
        socket,
        NetworkSocket::UdpSocket(_) | NetworkSocket::UnixDatagram(_)
    )
}

pub(in super::super) fn process_pending_connect_ready_for_poll(proc: &Process) -> bool {
    let Some(pending) = proc.live_io().pending_network_connect() else {
        return false;
    };
    if matches!(pending, PendingNetworkConnect::Dns(_)) {
        return false;
    }
    let fd = if let Some(socket) = proc.live_io().network_socket() {
        match &**socket {
            NetworkSocket::TcpStream(stream) => Some(stream.as_raw_fd()),
            NetworkSocket::UnixStream(stream) => Some(stream.as_raw_fd()),
            NetworkSocket::SeqpacketStream(sock) => Some(sock.as_raw_fd()),
            _ => None,
        }
    } else {
        proc.live_io()
            .tls_stream()
            .map(|tls| tls.tcp_stream().as_raw_fd())
    };
    fd.is_some_and(fd_poll_ready_for_write)
}

#[inline]
pub(in super::super) fn sock_ref_for_network_socket(socket: &NetworkSocket) -> SockRef<'_> {
    match socket {
        NetworkSocket::TcpStream(stream) => SockRef::from(stream),
        NetworkSocket::TcpListener(listener) => SockRef::from(listener),
        NetworkSocket::UdpSocket(socket) => SockRef::from(socket),
        NetworkSocket::SeqpacketStream(socket) => SockRef::from(socket),
        NetworkSocket::SeqpacketListener(socket) => SockRef::from(socket),
        NetworkSocket::UnixStream(stream) => SockRef::from(stream),
        NetworkSocket::UnixListener(listener) => SockRef::from(listener),
        NetworkSocket::UnixDatagram(socket) => SockRef::from(socket),
    }
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn try_read_network_stream_fast_path(
    proc: &mut Process,
    scratch: &mut ProcessReadScratch,
    read_len: usize,
    destination: ProcessOutputDestination,
    coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    mode: SymbolMode,
    global_null_inhibition: bool,
) -> Option<ProcessBytesRead> {
    let stream_fd = match &**proc.live_io().network_socket()? {
        NetworkSocket::TcpStream(stream) => Some(stream.as_raw_fd()),
        NetworkSocket::SeqpacketStream(socket) => Some(socket.as_raw_fd()),
        NetworkSocket::UnixStream(stream) => Some(stream.as_raw_fd()),
        _ => None,
    }?;
    if !fd_poll_ready_for_read(stream_fd) {
        return Some(ProcessBytesRead::WouldBlock);
    }
    let target_len = raw_fd_read_target_len(stream_fd, read_len);
    let mut buf = UninitReadScratchGuard::acquire(scratch, target_len);
    let result = read_raw_fd_uninit(stream_fd, buf.uninit_slice_mut());
    let outcome = ProcessReadOutcome::from_stream_read(&result);
    let bytes = match outcome {
        ProcessReadOutcome::Bytes(n) => {
            // SAFETY: `read_raw_fd_uninit` returned `Ok(n)`, so the kernel
            // initialized the first `n <= buf.capacity_len()` bytes.
            unsafe { buf.assume_init_prefix(n) }
        }
        _ => &[],
    };
    Some(process_output_read_from_io_result(
        proc,
        coding_systems,
        destination,
        outcome,
        bytes,
        read_len,
        mode,
        global_null_inhibition,
    ))
}

#[inline]
pub(in super::super) fn network_datagram_poll_ready(socket: &NetworkSocket) -> bool {
    let datagram_fd = match socket {
        NetworkSocket::UdpSocket(socket) => Some(socket.as_raw_fd()),
        NetworkSocket::UnixDatagram(socket) => Some(socket.as_raw_fd()),
        _ => None,
    };
    datagram_fd.is_none_or(fd_poll_ready_for_read)
}

#[inline]
pub(in super::super) fn network_read_init_len(socket: &NetworkSocket, read_len: usize) -> usize {
    match socket {
        NetworkSocket::UnixDatagram(socket) => {
            unix_datagram_read_target_len(socket.as_raw_fd(), read_len)
        }
        _ => read_len.min(READ_SCRATCH_RETAIN_CAP),
    }
}

#[inline]
pub(in super::super) fn listener_ready_for_accept(socket: &NetworkSocket) -> Option<bool> {
    let fd = match socket {
        NetworkSocket::TcpListener(listener) => listener.as_raw_fd(),
        NetworkSocket::SeqpacketListener(listener) => listener.as_raw_fd(),
        NetworkSocket::UnixListener(listener) => listener.as_raw_fd(),
        _ => return None,
    };
    Some(fd_poll_ready_for_read(fd))
}

pub(in crate::emacs_core::process) fn bind_unix_listener_socket(
    path: &Path,
    backlog: i32,
    options: &[NetworkSocketOptionSpec],
) -> Result<UnixListener, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)
        .map_err(|err| network_socket_io_error("Cannot create server socket", err))?;
    apply_network_socket_options(&socket, options)?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("Cannot bind server socket", err))?;
    socket
        .bind(&sock_addr)
        .map_err(|err| network_socket_io_error("Cannot bind server socket", err))?;
    socket
        .listen(backlog)
        .map_err(|err| network_socket_io_error("Cannot listen on server socket", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}

pub(in crate::emacs_core::process) fn start_nonblocking_unix_stream_socket(
    path: &Path,
    options: &[NetworkSocketOptionSpec],
) -> Result<Result<UnixStream, std::io::Error>, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)
        .map_err(|err| network_socket_io_error("Cannot create client socket", err))?;
    apply_network_socket_options(&socket, options)?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("make client process failed", err))?;
    match socket.connect(&sock_addr) {
        Ok(()) => Ok(Ok(socket.into())),
        Err(err) if sys::net::connect_is_pending(&err) => Ok(Ok(socket.into())),
        Err(err) => Ok(Err(err)),
    }
}

pub(in crate::emacs_core::process) fn bind_unix_seqpacket_listener_socket(
    path: &Path,
    backlog: i32,
    options: &[NetworkSocketOptionSpec],
    contact: Value,
) -> Result<Socket, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::SEQPACKET, None).map_err(|err| {
        std::cfg_select! {
            target_os = "macos" => {
                super::super::network_socket_io_error_with_name("make server process failed", contact, err)
            }
            _ => {
                let _ = contact;
                network_socket_io_error("Cannot create server socket", err)
            }
        }
    })?;
    apply_network_socket_options(&socket, options)?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("Cannot bind server socket", err))?;
    socket
        .bind(&sock_addr)
        .map_err(|err| network_socket_io_error("Cannot bind server socket", err))?;
    socket
        .listen(backlog)
        .map_err(|err| network_socket_io_error("Cannot listen on server socket", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket)
}

pub(in crate::emacs_core::process) fn bind_unix_datagram_socket(
    path: &Path,
    options: &[NetworkSocketOptionSpec],
) -> Result<UnixDatagram, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::DGRAM, None)
        .map_err(|err| network_socket_io_error("Cannot create datagram socket", err))?;
    apply_network_socket_options(&socket, options)?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("Cannot bind datagram socket", err))?;
    socket
        .bind(&sock_addr)
        .map_err(|err| network_socket_io_error("Cannot bind datagram socket", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}

pub(in crate::emacs_core::process) fn unbound_unix_datagram_socket(
    options: &[NetworkSocketOptionSpec],
) -> Result<UnixDatagram, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::DGRAM, None)
        .map_err(|err| network_socket_io_error("Cannot create datagram socket", err))?;
    apply_network_socket_options(&socket, options)?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}
