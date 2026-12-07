//! Real Windows operations against the existing Errno::from_io API.
//! GNU strings below come from pinned w32.c; Windows GNU is UNATTESTED.
//! This file deliberately uses no new API, so root can run this test-only row
//! against the unchanged #944 baseline before applying the errno correction.
use super::Errno;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, INVALID_SOCKET, IPPROTO_TCP, SO_BROADCAST, SOCK_STREAM, SOCKET, SOCKET_ERROR,
    SOL_SOCKET, WSACleanup, WSADATA, WSAGetLastError, WSAStartup, closesocket, setsockopt, socket,
};

struct WinsockSession;
impl WinsockSession {
    fn start() -> Self {
        let mut data = std::mem::MaybeUninit::<WSADATA>::uninit();
        // SAFETY: data points to writable WSADATA storage; WSAStartup owns no
        // borrow of it after returning. The output is not read on either path.
        let status = unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
        assert_eq!(status, 0, "WSAStartup must succeed for this native test");
        Self
    }
}
impl Drop for WinsockSession {
    fn drop(&mut self) {
        // SAFETY: This guard owns exactly one successful WSAStartup reference.
        unsafe { WSACleanup() };
    }
}

struct NativeSocket(SOCKET);
impl NativeSocket {
    fn tcp() -> Self {
        // SAFETY: These constants request an ordinary IPv4 TCP socket; the
        // successful handle is owned by this guard until closesocket in Drop.
        let handle = unsafe { socket(i32::from(AF_INET), SOCK_STREAM, IPPROTO_TCP) };
        assert_ne!(handle, INVALID_SOCKET, "native TCP socket creation failed");
        Self(handle)
    }
}
impl Drop for NativeSocket {
    fn drop(&mut self) {
        // SAFETY: This is the unique live socket owned by this guard.
        unsafe { closesocket(self.0) };
    }
}

#[test]
fn windows_two_native_socket_errors_keep_gnu_errno_and_text() {
    let _session = WinsockSession::start();
    let tcp = NativeSocket::tcp();
    let enabled: i32 = 1;
    // SAFETY: tcp owns a valid stream socket, and optval points to one readable
    // native i32 for exactly optlen bytes. Read WSAGetLastError immediately,
    // before formatting or other OS/library operations can change it.
    let (status, raw) = unsafe {
        let status = setsockopt(
            tcp.0,
            SOL_SOCKET,
            SO_BROADCAST,
            (&enabled as *const i32).cast(),
            std::mem::size_of::<i32>() as i32,
        );
        (status, WSAGetLastError())
    };
    assert_eq!(status, SOCKET_ERROR);
    assert_eq!(
        raw, 10042,
        "TCP does not support the broadcast socket option"
    );
    // Bind to the documentation-only TEST-NET-1 address, without connecting or
    // sending traffic. CI's ordinary host does not own this local address;
    // unexpectedly configured hosts fail explicitly rather than skip/fallback.
    let error = std::net::TcpListener::bind((std::net::Ipv4Addr::new(192, 0, 2, 1), 0))
        .expect_err("TEST-NET-1 must not be configured as a local interface");
    assert_eq!(error.raw_os_error(), Some(10049));
    eprintln!(
        "observed native WSA codes: broadcast={raw}, bind={:?}",
        error.raw_os_error()
    );
    let broadcast = Errno::from_io(&std::io::Error::from_raw_os_error(raw));
    assert_eq!(broadcast.get(), 10042);
    assert_eq!(broadcast.message(), "Bad protocol option");
    assert_eq!(broadcast.to_string(), "Bad protocol option");

    let address = Errno::from_io(&error);
    assert_eq!(address.get(), 10049);
    assert_eq!(address.message(), "Cannot assign requested address");
    assert_eq!(address.to_string(), "Cannot assign requested address");
}
