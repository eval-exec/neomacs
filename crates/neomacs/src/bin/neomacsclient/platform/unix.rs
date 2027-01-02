use std::env;
use std::ffi::{CStr, OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use crate::{
    ClientError, FrameTransport, Options, ReplyOutcome, TtyIdentity, build_request,
    effective_display, fail_or_alternate, quote_bytes, read_responses, resolve_attempt,
};

#[path = "../../../client_daemon.rs"]
mod client_daemon;

pub(crate) fn tty_identity_from_stdout() -> Result<TtyIdentity, ClientError> {
    // GNU find_tty reads the type and the name up front but checks the
    // NAME first (lib-src/emacsclient.c:1139-1155): with stdout not a
    // terminal and an absent TERM, GNU reports "could not get terminal name".
    let terminal_type = env::var_os("TERM");
    let mut device = vec![libc::c_char::default(); 1024];
    let error =
        unsafe { libc::ttyname_r(io::stdout().as_raw_fd(), device.as_mut_ptr(), device.len()) };
    if error != 0 {
        return Err(ClientError::GnuFatal(
            "could not get terminal name".to_string(),
        ));
    }
    let device = unsafe { CStr::from_ptr(device.as_ptr()) }
        .to_bytes()
        .to_vec();
    // GNU egetenv is getenv on POSIX (emacsclient.c:65), so an empty TERM
    // is SET; only an absent variable is "please set the TERM variable".
    let terminal_type = terminal_type.ok_or_else(|| {
        ClientError::GnuFatal("please set the TERM variable to your terminal type".to_string())
    })?;
    // GNU find_tty (emacsclient.c:1158-1168): a terminal inside an Emacs
    // term buffer cannot be opened as a tty frame.
    let in_emacs_term = env::var_os("INSIDE_EMACS").is_some_and(|value| {
        value
            .as_bytes()
            .windows(b",term:".len())
            .any(|window| window == b",term:")
    });
    if in_emacs_term && terminal_type.as_bytes().starts_with(b"eterm") {
        return Err(ClientError::GnuFatal(
            "opening a frame in an Emacs term buffer is not supported".to_string(),
        ));
    }
    Ok(TtyIdentity {
        device: OsString::from_vec(device),
        terminal_type,
    })
}

pub(crate) fn run_default_client(prog: &str, options: Options) -> Result<(), ClientError> {
    let socket = resolve_socket_path(&options)?;
    let mut stream = if options.alternate_editor.as_deref() == Some("") {
        let name = options
            .socket_name
            .clone()
            .or_else(|| env::var("EMACS_SOCKET_NAME").ok());
        client_daemon::start_and_connect(prog, &socket, name.as_deref(), options.startup_timeout)?
    } else {
        match UnixStream::connect(&socket) {
            Ok(stream) => stream,
            Err(err) => {
                return fail_or_alternate(
                    prog,
                    &options,
                    &format!("can't connect to {}: {err}", socket.display()),
                )
                .map_err(ClientError::Message);
            }
        }
    };
    // Connection/fallback precedes TTY validation and consuming stdin.
    // Automatic startup also constructs the original request only once.
    stream
        .set_read_timeout(Some(options.reply_timeout()))
        .map_err(|err| format!("failed to set socket timeout: {err}"))?;

    // The tty lifecycle runs whenever the request carried a tty identity,
    // not only for `-t`: a plain file request on a terminal attaches this
    // client's tty too (GNU `init_signals` at emacsclient.c:2110-2112).
    let mut lifecycle: Option<TtyLifecycle> = None;
    let mut retry: Option<FrameTransport> = None;
    let mut skip_line_feed = true;
    loop {
        let display = effective_display(&options);
        let attempt = resolve_attempt(&options, display.is_some(), retry);
        let plan = build_request(
            &options,
            &attempt,
            display.as_deref(),
            TtyIdentity::from_stdout(),
        )?;
        if plan.tty.is_some() && lifecycle.is_none() {
            lifecycle =
                Some(TtyLifecycle::start(stream.try_clone().map_err(|err| {
                    format!("failed to clone server connection: {err}")
                })?)?);
        }
        if let Some(lifecycle) = &lifecycle {
            lifecycle.write_request(&plan.request)?;
        } else {
            stream
                .write_all(&plan.request)
                .map_err(|err| format!("failed to send request to server: {err}"))?;
        }
        match read_responses(
            &mut stream,
            &options,
            lifecycle.as_ref(),
            &mut io::stdout().lock(),
            &mut io::stderr().lock(),
            &mut skip_line_feed,
        )? {
            ReplyOutcome::Done => return Ok(()),
            // Retry on this terminal, on the same connection the server kept
            // open for it (GNU `nowait = false; tty = true; goto retry`).
            ReplyOutcome::WindowSystemUnsupported => retry = Some(FrameTransport::Tty),
        }
    }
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

pub(crate) fn env_var(name: &str) -> Option<OsString> {
    env::var_os(name)
}

pub(crate) fn fallback_tcp_server_file(
    _xdg: Option<&OsStr>,
    _server_file: &str,
) -> Option<fs::File> {
    None
}

pub(crate) fn quote_os_argument(arg: &OsStr) -> Vec<u8> {
    quote_bytes(arg.as_bytes())
}

/// GNU process_grouping (emacsclient.c:1183-1195): a background tty client
/// leaves the cursor alone at EOF; foreground clients and redirected stdout
/// finish an unterminated printed line.
pub(crate) fn stdout_allows_final_line_feed() -> bool {
    // SAFETY: these read-only calls accept the stdout descriptor and
    // require no memory or process-ownership invariants. A non-tty/closed
    // descriptor returns an error, which GNU treats as grouping zero.
    let foreground = unsafe { libc::tcgetpgrp(libc::STDOUT_FILENO) };
    foreground < 0 || foreground == unsafe { libc::getpgrp() }
}

pub(crate) fn exec_alternate_editor(
    mut command: Command,
    prog: &str,
    alternate: &str,
) -> Result<(), String> {
    // GNU `execvp`s the alternate editor: the client *becomes* it, so the
    // editor's exit status is the client's and its terminal stays intact
    // (lib-src/emacsclient.c:772-777). Only a failed exec returns.
    let error = command.exec();
    Err(format!(
        "{prog}: error executing alternate editor \"{alternate}\": {error}"
    ))
}

pub(crate) struct TtyLifecycle {
    emacs_pid: Arc<AtomicI32>,
    server: Arc<Mutex<Box<dyn Write + Send>>>,
    signals: signal_hook::iterator::Handle,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TtyLifecycle {
    pub(crate) fn start(server: impl Write + Send + 'static) -> Result<Self, String> {
        use signal_hook::consts::signal::{SIGCONT, SIGTSTP, SIGTTOU, SIGWINCH};

        let mut signals =
            signal_hook::iterator::Signals::new([SIGCONT, SIGTSTP, SIGTTOU, SIGWINCH])
                .map_err(|error| format!("failed to install TTY signal handlers: {error}"))?;
        let handle = signals.handle();
        let emacs_pid = Arc::new(AtomicI32::new(0));
        let signal_emacs_pid = Arc::clone(&emacs_pid);
        let server: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(server)));
        let signal_server = Arc::clone(&server);
        let thread = std::thread::Builder::new()
            .name("neomacsclient-signals".to_string())
            .spawn(move || {
                for signal in signals.forever() {
                    match signal {
                        SIGWINCH => {
                            let pid = signal_emacs_pid.load(Ordering::Acquire);
                            if pid > 0 {
                                unsafe { libc::kill(pid, SIGWINCH) };
                            }
                        }
                        SIGCONT => {
                            if let Ok(mut server) = signal_server.lock() {
                                let _ = server.write_all(b"-resume \n");
                                let _ = server.flush();
                            }
                        }
                        SIGTSTP | SIGTTOU => {
                            if let Ok(mut server) = signal_server.lock() {
                                let _ = server.write_all(b"-suspend \n");
                                let _ = server.flush();
                            }
                            unsafe { libc::raise(libc::SIGSTOP) };
                        }
                        _ => {}
                    }
                }
            })
            .map_err(|error| format!("failed to start TTY signal handler: {error}"))?;
        Ok(Self {
            emacs_pid,
            server,
            signals: handle,
            thread: Some(thread),
        })
    }

    pub(crate) fn write_request(&self, request: &[u8]) -> Result<(), String> {
        let mut server = self
            .server
            .lock()
            .map_err(|_| "server connection writer poisoned".to_string())?;
        server
            .write_all(request)
            .and_then(|()| server.flush())
            .map_err(|error| format!("failed to send request to server: {error}"))
    }

    pub(crate) fn record_emacs_pid(&self, pid: i32) {
        if pid > 0 {
            self.emacs_pid.store(pid, Ordering::Release);
        }
    }

    pub(crate) fn stop_from_server(&self) {
        unsafe {
            libc::kill(0, libc::SIGSTOP);
        }
    }
}

impl Drop for TtyLifecycle {
    fn drop(&mut self) {
        self.signals.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn resolve_socket_path(options: &Options) -> Result<PathBuf, String> {
    if let Some(socket) = options
        .socket_name
        .clone()
        .or_else(|| env::var("EMACS_SOCKET_NAME").ok())
    {
        return Ok(socket_path_from_name(&socket));
    }

    Ok(socket_path_from_name("server"))
}

fn socket_path_from_name(name: &str) -> PathBuf {
    let path = Path::new(name);
    if path.components().count() > 1 || path.is_absolute() {
        return path.to_path_buf();
    }

    if let Ok(runtime_dir) = env::var("XDG_RUNTIME_DIR") {
        return Path::new(&runtime_dir).join("emacs").join(name);
    }

    let tmp = env::var_os("TMPDIR").unwrap_or_else(|| OsString::from("/tmp"));
    PathBuf::from(tmp)
        .join(format!("emacs{}", effective_uid()))
        .join(name)
}

fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}
