use std::convert::Infallible;
use std::ffi::{CStr, OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::process::Command;

use windows_sys::Win32::Networking::WinSock::{WSACleanup, WSADATA, WSAStartup, inet_addr};

use crate::{
    ClientError, Options, TtyIdentity, open_tcp_server_file_in, quote_argument, run_tcp_client,
};

struct WsaGuard;

impl WsaGuard {
    fn acquire() -> io::Result<Self> {
        let mut data = std::mem::MaybeUninit::<WSADATA>::uninit();
        // SAFETY: WSAStartup writes this correctly sized WSADATA. Its return value
        // is the error code; no WSAGetLastError call is needed.
        let status = unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        Ok(Self)
    }
}

impl Drop for WsaGuard {
    fn drop(&mut self) {
        // SAFETY: Releases the exact WSAStartup reference acquired in `acquire()`.
        unsafe {
            WSACleanup();
        }
    }
}

pub(crate) fn tty_identity_from_stdout() -> Result<TtyIdentity, ClientError> {
    Err(ClientError::Message(
        "creating a TTY frame is not supported on this platform".to_string(),
    ))
}

/// Native GNU Windows has no local-socket branch and tries the implicit
/// server file (`emacsclient.c:1710-1718`).
pub(crate) fn run_default_client(prog: &str, options: Options) -> Result<(), ClientError> {
    run_tcp_client(prog, options, "server")
}

pub(crate) fn tcp_config_ipv4_address(host: &CStr) -> io::Result<Ipv4Addr> {
    let _wsa = WsaGuard::acquire()?;
    // SAFETY: the host is NUL-terminated, Winsock is initialized for the lifetime
    // of `_wsa`, and `inet_addr` retains no pointer or socket.
    let address = unsafe { inet_addr(host.as_ptr().cast()) };
    Ok(Ipv4Addr::from(address.to_ne_bytes()))
}

/// GNU `w32_getenv` (`lib-src/emacsclient.c:348-394`): check the inherited
/// environment first, then `HKCU`/`HKLM\SOFTWARE\GNU\Emacs`.
pub(crate) fn env_var(name: &str) -> Option<OsString> {
    neovm_value::system_vocab::w32_env::w32_getenv(name)
}

pub(crate) fn fallback_tcp_server_file(xdg: Option<&OsStr>, server_file: &str) -> Option<fs::File> {
    let appdata = env_var("APPDATA");
    open_tcp_server_file_in(appdata.as_deref(), xdg, server_file)
}

pub(crate) fn quote_os_argument(arg: &OsStr) -> Vec<u8> {
    quote_argument(&arg.to_string_lossy())
}

pub(crate) fn stdout_allows_final_line_feed() -> bool {
    true
}

pub(crate) fn exec_alternate_editor(
    mut command: Command,
    prog: &str,
    _alternate: &str,
) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|err| format!("{prog}: failed to run alternate editor: {err}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{prog}: alternate editor exited with {status}"))
    }
}

pub(crate) struct TtyLifecycle(Infallible);

impl TtyLifecycle {
    pub(crate) fn start(_server: impl Write + Send + 'static) -> Result<Self, String> {
        Err("creating a TTY frame is not supported on this platform".to_string())
    }

    pub(crate) fn write_request(&self, _request: &[u8]) -> Result<(), String> {
        match self.0 {}
    }

    pub(crate) fn record_emacs_pid(&self, _pid: i32) {
        match self.0 {}
    }

    pub(crate) fn stop_from_server(&self) {
        match self.0 {}
    }
}
