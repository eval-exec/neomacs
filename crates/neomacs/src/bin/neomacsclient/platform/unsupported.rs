use std::convert::Infallible;
use std::ffi::{CStr, OsStr};
use std::fs;
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::process::Command;

use crate::{ClientError, Options, TtyIdentity, quote_argument};

pub(crate) fn tty_identity_from_stdout() -> Result<TtyIdentity, ClientError> {
    Err(ClientError::Message(
        "creating a TTY frame is not supported on this platform".to_string(),
    ))
}

pub(crate) fn run_default_client(prog: &str, _options: Options) -> Result<(), ClientError> {
    Err(ClientError::Message(format!(
        "{prog}: local socket mode is unsupported on this platform; use --server-file"
    )))
}

pub(crate) fn tcp_config_ipv4_address(host: &CStr) -> io::Result<Ipv4Addr> {
    unsafe extern "C" {
        fn inet_addr(address: *const libc::c_char) -> u32;
    }
    // SAFETY: the byte header was split by replacing its first visible colon
    // with NUL. inet_addr reads that terminated host without retaining it.
    let address = unsafe { inet_addr(host.as_ptr().cast()) };
    Ok(Ipv4Addr::from(address.to_ne_bytes()))
}

pub(crate) fn fallback_tcp_server_file(
    _xdg: Option<&OsStr>,
    _server_file: &str,
) -> Option<fs::File> {
    None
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
