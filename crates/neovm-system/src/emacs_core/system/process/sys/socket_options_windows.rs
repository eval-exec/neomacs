//! WinSock options not covered by the shared socket2 dispatcher.

use socket2::Socket;
use std::os::windows::io::AsRawSocket;
use std::time::Duration;
use windows_sys::Win32::Networking::WinSock::{
    SO_DONTROUTE, SOCKET, SOCKET_ERROR, SOL_SOCKET, WSAGetLastError, setsockopt,
};

pub(crate) fn set_socket_dontroute(socket: &Socket, enabled: bool) -> std::io::Result<()> {
    let raw = i32::from(enabled);
    // SAFETY: the borrowed Socket owns a live WinSock handle. setsockopt
    // reads this initialized BOOL payload synchronously with its exact size.
    let result = unsafe {
        setsockopt(
            socket.as_raw_socket() as SOCKET,
            SOL_SOCKET,
            SO_DONTROUTE,
            (&raw as *const i32).cast(),
            std::mem::size_of_val(&raw) as i32,
        )
    };
    if result == SOCKET_ERROR {
        // SAFETY: read the calling thread's WinSock error immediately after
        // the failed call; GetLastError is a different error namespace.
        Err(std::io::Error::from_raw_os_error(unsafe {
            WSAGetLastError()
        }))
    } else {
        Ok(())
    }
}

pub(crate) fn set_socket_linger(socket: &Socket, onoff: bool, linger: i32) -> std::io::Result<()> {
    // GNU assigns a C-int-ranged value to WinSock's unsigned-short field
    // (process.c:2947-2962). Preserve that conversion, including -1/65536.
    // Unix retains its signed native linger fields in the sibling backend.
    socket.set_linger(onoff.then(|| Duration::from_secs(u64::from(linger as u16))))
}
