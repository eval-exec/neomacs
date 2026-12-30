//! Pure-Rust implementation of the systemd `sd_notify(3)` datagram protocol
//! for `--fg-daemon` readiness (`READY=1`) and shutdown (`STOPPING=1`).
//!
//! Matches GNU Emacs 31.1 `src/emacs.c:3005-3010` (`sd_notify(0, "STOPPING=1")`)
//! and `src/emacs.c:3431-3436` (`sd_notify(0, "READY=1")`):
//! - Reads `NOTIFY_SOCKET` without removing it (`unset_environment = 0`).
//! - Supports filesystem Unix domain datagram sockets (`/...`) and, on Linux,
//!   abstract namespace sockets (`@...`, replacing the leading `@` with a NUL
//!   prefix per `sd_notify(3)`).
//! - Sends best-effort datagrams without failing daemon initialization or
//!   shutdown if `NOTIFY_SOCKET` is unset, malformed, or unreachable.

use std::ffi::OsStr;
use std::io;
use std::os::unix::{
    ffi::OsStrExt,
    net::{SocketAddr, UnixDatagram},
};
use std::path::PathBuf;

/// Systemd service state notifications emitted by GNU Emacs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SdNotifyState {
    /// Emitted in `(daemon-initialized)` for `--fg-daemon` (`src/emacs.c:3434`).
    Ready,
    /// Emitted in `kill-emacs` after `(daemon-initialized)` for `--fg-daemon`
    /// (`src/emacs.c:3009`).
    Stopping,
}

impl SdNotifyState {
    pub(super) const fn payload(self) -> &'static [u8] {
        match self {
            Self::Ready => b"READY=1",
            Self::Stopping => b"STOPPING=1",
        }
    }
}

/// Parsed `NOTIFY_SOCKET` endpoint per `sd_notify(3)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NotifySocketAddr {
    /// Filesystem Unix domain socket path beginning with `/`.
    Pathname(PathBuf),
    /// Linux abstract namespace socket beginning with `@` (stored without the
    /// leading `@`).
    #[cfg(target_os = "linux")]
    Abstract(Vec<u8>),
}

impl NotifySocketAddr {
    /// Parse a `NOTIFY_SOCKET` environment value per `sd_notify(3)`.
    ///
    /// Returns `None` for empty values, relative paths, bare `/` or `@`, or
    /// unsupported schemes (matching `sd_notify(3)`'s `-EINVAL` / no-op).
    pub(super) fn parse(raw: &OsStr) -> Option<Self> {
        let bytes = raw.as_bytes();
        if bytes.len() < 2 {
            return None;
        }
        match bytes[0] {
            b'/' => Some(Self::Pathname(PathBuf::from(raw))),
            #[cfg(target_os = "linux")]
            b'@' => Some(Self::Abstract(bytes[1..].to_vec())),
            _ => None,
        }
    }

    fn to_socket_addr(&self) -> io::Result<SocketAddr> {
        match self {
            Self::Pathname(path) => SocketAddr::from_pathname(path),
            #[cfg(target_os = "linux")]
            Self::Abstract(name) => {
                use std::os::linux::net::SocketAddrExt;
                SocketAddr::from_abstract_name(name)
            }
        }
    }
}

/// Send `state` to a parsed `NOTIFY_SOCKET` address over an ephemeral
/// close-on-exec Unix datagram socket.
pub(super) fn send_to(addr: &NotifySocketAddr, state: SdNotifyState) -> io::Result<()> {
    let sock_addr = addr.to_socket_addr()?;
    let socket = UnixDatagram::unbound()?;
    let payload = state.payload();
    let sent = socket.send_to_addr(payload, &sock_addr)?;
    if sent != payload.len() {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "short sd_notify datagram write",
        ));
    }
    Ok(())
}

/// Best-effort `sd_notify(0, state)`: reads `NOTIFY_SOCKET` without unsetting
/// it and ignores missing, invalid, or unreachable sockets, matching GNU
/// `src/emacs.c:3009` and `3434`.
pub(super) fn notify(state: SdNotifyState) {
    let Some(raw) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let Some(addr) = NotifySocketAddr::parse(&raw) else {
        return;
    };
    let _ = send_to(&addr, state);
}
