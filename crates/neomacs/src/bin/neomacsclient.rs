use std::env;
use std::ffi::{CStr, OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{self, Command};
use std::time::Duration;

#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};
#[cfg(unix)]
use std::sync::{Arc, Mutex};

use neovm_core::GNU_EMACS_VERSION;

#[cfg(unix)]
#[path = "../client_daemon.rs"]
mod client_daemon;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum FrameRequest {
    #[default]
    Current,
    NewGraphical,
    NewTty,
    Reuse,
}

impl FrameRequest {
    fn creates_frame(self) -> bool {
        self != Self::Current
    }

    fn uses_current_frame(self) -> bool {
        matches!(self, Self::Current | Self::Reuse)
    }

    fn requests_window_system(self) -> bool {
        matches!(self, Self::NewGraphical | Self::Reuse)
    }
}

#[derive(Debug)]
struct TtyIdentity {
    device: OsString,
    terminal_type: OsString,
}

/// Why the client could not identify its terminal.
///
/// GNU's `find_tty` failures are fatal with its own exact wording:
/// `message (true, "%s: could not get terminal name\n", progname); fail ();`
/// (`lib-src/emacsclient.c:1136-1146`), where `fail` exits `EXIT_FAILURE`.
/// Those keep [`ClientError::GnuFatal`] so stderr and the exit status match
/// GNU; Neomacs-specific failures stay ordinary diagnostics.
#[derive(Debug)]
enum TtyIdentityError {
    /// Exact GNU `find_tty` message; printed as `<progname>: <message>`.
    GnuFatal(&'static str),
    /// Neomacs diagnostic; printed with the historical `*ERROR*:` prefix.
    #[cfg(any(not(unix), test))]
    Message(String),
}

/// A client failure, split by the stderr contract it must satisfy.
#[derive(Debug)]
enum ClientError {
    /// GNU `find_tty`/`fail` wording: `<progname>: <message>`, exit 1.
    GnuFatal(String),
    /// Neomacs diagnostics keep the historical `*ERROR*:` prefix.
    Message(String),
}

impl From<String> for ClientError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl TtyIdentity {
    #[cfg(unix)]
    fn from_stdout() -> Result<Self, TtyIdentityError> {
        use std::ffi::CStr;
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        // GNU find_tty reads the type and the name up front but checks the
        // NAME first (lib-src/emacsclient.c:1139-1155): with stdout not a
        // terminal and an absent TERM, GNU reports "could not get terminal name".
        let terminal_type = env::var_os("TERM");
        let mut device = vec![libc::c_char::default(); 1024];
        let error =
            unsafe { libc::ttyname_r(io::stdout().as_raw_fd(), device.as_mut_ptr(), device.len()) };
        if error != 0 {
            return Err(TtyIdentityError::GnuFatal("could not get terminal name"));
        }
        let device = unsafe { CStr::from_ptr(device.as_ptr()) }
            .to_bytes()
            .to_vec();
        // GNU egetenv is getenv on POSIX (emacsclient.c:65), so an empty TERM
        // is SET; only an absent variable is "please set the TERM variable".
        let terminal_type = terminal_type.ok_or(TtyIdentityError::GnuFatal(
            "please set the TERM variable to your terminal type",
        ))?;
        // GNU find_tty (emacsclient.c:1158-1168): a terminal inside an Emacs
        // term buffer cannot be opened as a tty frame.
        let in_emacs_term = env::var_os("INSIDE_EMACS").is_some_and(|value| {
            value
                .as_bytes()
                .windows(b",term:".len())
                .any(|window| window == b",term:")
        });
        if in_emacs_term && terminal_type.as_bytes().starts_with(b"eterm") {
            return Err(TtyIdentityError::GnuFatal(
                "opening a frame in an Emacs term buffer is not supported",
            ));
        }
        Ok(Self {
            device: OsString::from_vec(device),
            terminal_type,
        })
    }

    #[cfg(not(unix))]
    fn from_stdout() -> Result<Self, TtyIdentityError> {
        Err(TtyIdentityError::Message(
            "creating a TTY frame is not supported on this platform".to_string(),
        ))
    }
}

#[derive(Debug, Default)]
struct Options {
    nowait: bool,
    quiet: bool,
    suppress_output: bool,
    eval: bool,
    frame: FrameRequest,
    socket_name: Option<String>,
    server_file: Option<String>,
    alternate_editor: Option<String>,
    timeout: Option<Duration>,
    startup_timeout: Option<Duration>,
    tramp_prefix: Option<String>,
    display: Option<String>,
    parent_id: Option<String>,
    frame_parameters: Option<String>,
    args: Vec<String>,
}

/// Which way the request will be shown, resolved once.
///
/// GNU decides this before it writes a single token
/// (`lib-src/emacsclient.c:656-661`): a frame-creating request with no
/// available display *is* a tty request, so `-c` on a display-less terminal
/// opens a frame on the client's own terminal instead of failing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameTransport {
    /// No frame is created: `-e`, or the selected frame is reused.
    None,
    /// A new graphical frame: `-window-system`.
    Graphical,
    /// A new tty frame on this client's terminal: `-tty`.
    Tty,
}

impl Options {
    /// The read timeout the client arms for server replies.
    ///
    /// GNU always arms one: the `-w` value when given, its 30-second
    /// `DEFAULT_TIMEOUT` otherwise (`lib-src/emacsclient.c:69`, `:2211`).
    /// The timeout only ever *fails* the wait before the first response
    /// (`:2225-2247`); see [`ReplyWatch`].
    fn reply_timeout(&self) -> Duration {
        self.timeout.unwrap_or(DEFAULT_REPLY_TIMEOUT)
    }

    /// GNU `emacsclient.c:656-661`: without an available display, a
    /// frame-creating request is a tty request.
    fn frame_transport(&self, display_available: bool) -> FrameTransport {
        match self.frame {
            FrameRequest::Current => FrameTransport::None,
            FrameRequest::NewTty => FrameTransport::Tty,
            FrameRequest::NewGraphical | FrameRequest::Reuse => {
                if display_available {
                    FrameTransport::Graphical
                } else {
                    FrameTransport::Tty
                }
            }
        }
    }

    /// Whether the request carries this client's tty identity.
    ///
    /// GNU sends `-tty NAME TYPE` whenever `create_frame || !eval`
    /// (`emacsclient.c:2104-2113`) — a daemon with no other frame may need to
    /// occupy this tty even for a plain file request — and treats a missing
    /// tty or `TERM` as fatal only when a tty frame was actually requested
    /// (`find_tty`'s `noabort = !tty`, `:1136-1174`).
    fn offers_tty_identity(&self) -> bool {
        self.frame.creates_frame() || !self.eval
    }
}

/// GNU `DEFAULT_TIMEOUT` (`lib-src/emacsclient.c:69`): the reply read
/// timeout armed when `-w` does not name one.
const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

fn main() {
    let argv: Vec<OsString> = env::args_os().collect();
    // GNU: `progname = argv[0] ? argv[0] : "emacsclient"`
    // (lib-src/emacsclient.c:1995); find_tty failures print it verbatim.
    let prog = argv
        .first()
        .and_then(|arg| arg.to_str())
        .unwrap_or("neomacsclient")
        .to_string();
    let code = match run(argv) {
        Ok(()) => 0,
        Err(ClientError::GnuFatal(message)) => {
            eprintln!("{prog}: {message}");
            1
        }
        Err(ClientError::Message(message)) => {
            eprintln!("*ERROR*: {message}");
            1
        }
    };
    process::exit(code);
}

fn run(argv: Vec<OsString>) -> Result<(), ClientError> {
    let prog = argv
        .first()
        .and_then(|arg| arg.to_str())
        .unwrap_or("neomacsclient")
        .to_string();
    let options = parse_options(&prog, argv.into_iter().skip(1))?;

    if !(options.eval || options.frame.creates_frame() || !options.args.is_empty()) {
        return Err(ClientError::Message(format!(
            "{prog}: file name or argument required\nTry '{prog} --help' for more information"
        )));
    }

    run_client(&prog, options)
}

fn parse_options(prog: &str, args: impl IntoIterator<Item = OsString>) -> Result<Options, String> {
    let mut options = Options::default();
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let mut i = 0usize;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            options.args.extend(args[i + 1..].iter().cloned());
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            options.args.push(arg.clone());
            i += 1;
            continue;
        }

        match arg.as_str() {
            "-n" | "--no-wait" => options.nowait = true,
            "-q" | "--quiet" => options.quiet = true,
            "-u" | "--suppress-output" => options.suppress_output = true,
            "-e" | "--eval" => options.eval = true,
            "-V" | "--version" => {
                println!("neomacsclient {GNU_EMACS_VERSION}");
                process::exit(0);
            }
            "-H" | "--help" => {
                print_help(prog);
                process::exit(0);
            }
            "-t" | "-nw" | "--tty" | "--nw" | "--no-window-system" => {
                options.frame = FrameRequest::NewTty;
            }
            "-c" | "--create-frame" => {
                if options.frame == FrameRequest::Current {
                    options.frame = FrameRequest::NewGraphical;
                }
            }
            "-r" | "--reuse-frame" => {
                if options.frame != FrameRequest::NewTty {
                    options.frame = FrameRequest::Reuse;
                }
            }
            _ => {
                if let Some(value) = option_value(arg, "--socket-name", "-s", &args, &mut i)? {
                    options.socket_name = Some(value);
                } else if let Some(value) = option_value(arg, "--server-file", "-f", &args, &mut i)?
                {
                    options.server_file = Some(value);
                } else if let Some(value) =
                    option_value(arg, "--alternate-editor", "-a", &args, &mut i)?
                {
                    options.alternate_editor = Some(value);
                } else if let Some(value) = option_value(arg, "--timeout", "-w", &args, &mut i)? {
                    // GNU rejects a zero or unparsable timeout outright
                    // (lib-src/emacsclient.c:540-549).  `--startup-timeout` is a
                    // Neomacs extension and keeps reading zero as "unlimited".
                    let seconds = value
                        .parse::<u64>()
                        .ok()
                        .filter(|seconds| *seconds != 0)
                        .ok_or_else(|| format!("Invalid timeout: \"{value}\""))?;
                    options.timeout = Some(Duration::from_secs(seconds));
                } else if let Some(value) =
                    option_value(arg, "--startup-timeout", "", &args, &mut i)?
                {
                    let seconds = value
                        .parse::<u64>()
                        .map_err(|_| format!("Invalid startup timeout: \"{value}\""))?;
                    options.startup_timeout = (seconds != 0).then(|| Duration::from_secs(seconds));
                } else if let Some(value) = option_value(arg, "--tramp", "-T", &args, &mut i)? {
                    options.tramp_prefix = Some(value);
                } else if let Some(value) = option_value(arg, "--display", "-d", &args, &mut i)? {
                    options.display = Some(value);
                } else if let Some(value) = option_value(arg, "--parent-id", "", &args, &mut i)? {
                    options.parent_id = Some(value);
                    if options.frame == FrameRequest::Current {
                        options.frame = FrameRequest::NewGraphical;
                    }
                } else if let Some(value) =
                    option_value(arg, "--frame-parameters", "-F", &args, &mut i)?
                {
                    options.frame_parameters = Some(value);
                } else {
                    return Err(format!(
                        "{prog}: unrecognized option '{arg}'\nTry '{prog} --help' for more information"
                    ));
                }
            }
        }
        i += 1;
    }

    if options.alternate_editor.is_none() {
        options.alternate_editor = env::var("ALTERNATE_EDITOR").ok();
    }
    Ok(options)
}

fn option_value(
    arg: &str,
    long: &str,
    short: &str,
    args: &[String],
    index: &mut usize,
) -> Result<Option<String>, String> {
    if !long.is_empty() {
        if arg == long {
            *index += 1;
            return args
                .get(*index)
                .cloned()
                .map(Some)
                .ok_or_else(|| format!("{long} requires an argument"));
        }
        if let Some(value) = arg.strip_prefix(&format!("{long}=")) {
            return Ok(Some(value.to_string()));
        }
    }

    if !short.is_empty() && arg == short {
        *index += 1;
        return args
            .get(*index)
            .cloned()
            .map(Some)
            .ok_or_else(|| format!("{short} requires an argument"));
    }

    Ok(None)
}

fn print_help(prog: &str) {
    println!(
        "\
Usage: {prog} [OPTIONS] FILE...
Tell a Neomacs server to visit files or evaluate forms.

Options:
  -V, --version              Print version info and return
  -H, --help                 Print this help
  -n, --no-wait              Do not wait for the server to return
  -e, --eval                 Treat FILE arguments as Elisp expressions
  -q, --quiet                Do not display success messages
  -u, --suppress-output      Do not display return values
  -s, --socket-name SOCKET   Use a local Unix server socket
-f, --server-file FILE     Use a TCP authentication file
  -a, --alternate-editor CMD Run CMD if the server is not available
  -w, --timeout SECONDS      Bound the wait for the server's first reply to SECONDS
      --startup-timeout SEC  Bound automatic startup waiting only (0: unlimited)
  -T, --tramp PREFIX         Prefix absolute file names for Tramp
"
    );
}

fn run_client(prog: &str, options: Options) -> Result<(), ClientError> {
    if let Some(server_file) = options
        .server_file
        .clone()
        .or_else(|| env::var("EMACS_SERVER_FILE").ok())
    {
        return run_tcp_client(prog, options, &server_file);
    }

    #[cfg(unix)]
    {
        run_unix_client(prog, options)
    }

    // Native GNU Windows has no local-socket branch and tries the implicit
    // server file (emacsclient.c:1710-1718).
    #[cfg(windows)]
    {
        run_tcp_client(prog, options, "server")
    }

    #[cfg(not(any(unix, windows)))]
    {
        Err(ClientError::Message(format!(
            "{prog}: local socket mode is unsupported on this platform; use --server-file"
        )))
    }
}

#[cfg(unix)]
fn run_unix_client(prog: &str, options: Options) -> Result<(), ClientError> {
    let socket = resolve_socket_path(&options)?;
    let mut stream = if options.alternate_editor.as_deref() == Some("") {
        let name = options
            .socket_name
            .clone()
            .or_else(|| env::var("EMACS_SOCKET_NAME").ok());
        client_daemon::start_and_connect(prog, &socket, name.as_deref(), options.startup_timeout)?
    } else {
        match std::os::unix::net::UnixStream::connect(&socket) {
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

fn run_tcp_client(prog: &str, options: Options, server_file: &str) -> Result<(), ClientError> {
    let config = match read_tcp_server_config(server_file) {
        Ok(config) => config,
        Err(TcpConfigError::Unavailable(message)) => {
            return fail_or_alternate(prog, &options, &message).map_err(ClientError::Message);
        }
        Err(TcpConfigError::InvalidConfiguration) => {
            return Err(ClientError::GnuFatal("invalid configuration info".into()));
        }
        Err(TcpConfigError::AuthenticationRead) => {
            return Err(ClientError::GnuFatal(
                "cannot read authentication info".into(),
            ));
        }
    };
    let mut stream = match TcpStream::connect(SocketAddrV4::new(config.host, config.port)) {
        Ok(stream) => stream,
        Err(err) => {
            return fail_or_alternate(
                prog,
                &options,
                &format!("can't connect to {}:{}: {err}", config.host, config.port),
            )
            .map_err(ClientError::Message);
        }
    };
    stream
        .set_read_timeout(Some(options.reply_timeout()))
        .map_err(|err| format!("failed to set socket timeout: {err}"))?;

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
        let mut request: Vec<u8> = Vec::new();
        // GNU emacsclient.c:1115-1118 sends the authentication prefix raw;
        // server.el compares it before decoding quoted command arguments.
        push_command(&mut request, "-auth");
        request.extend_from_slice(&config.auth_key);
        request.push(b' ');
        request.extend_from_slice(&plan.request);
        #[cfg(unix)]
        let lifecycle = plan
            .tty
            .is_some()
            .then(|| {
                stream
                    .try_clone()
                    .map_err(|err| format!("failed to clone server connection: {err}"))
                    .and_then(TtyLifecycle::start)
            })
            .transpose()?;
        #[cfg(not(unix))]
        let lifecycle: Option<TtyLifecycle> = None;
        #[cfg(unix)]
        if let Some(lifecycle) = &lifecycle {
            lifecycle.write_request(&request)?;
        } else {
            stream
                .write_all(&request)
                .map_err(|err| format!("failed to send request to server: {err}"))?;
        }
        #[cfg(not(unix))]
        stream
            .write_all(&request)
            .map_err(|err| format!("failed to send request to server: {err}"))?;
        match read_responses(
            &mut stream,
            &options,
            lifecycle.as_ref(),
            &mut io::stdout().lock(),
            &mut io::stderr().lock(),
            &mut skip_line_feed,
        )? {
            ReplyOutcome::Done => return Ok(()),
            ReplyOutcome::WindowSystemUnsupported => retry = Some(FrameTransport::Tty),
        }
    }
}

const AUTH_KEY_LENGTH: usize = 64;

struct TcpServerConfig {
    host: Ipv4Addr,
    port: u16,
    auth_key: [u8; AUTH_KEY_LENGTH],
}

/// Only an unavailable configuration can fall through to the alternate editor.
/// GNU exits directly for malformed headers and short keys (emacsclient.c:
/// 1022-1045), before set_tcp_socket returns to the fallback policy.
enum TcpConfigError {
    Unavailable(String),
    InvalidConfiguration,
    AuthenticationRead,
}

fn read_tcp_server_config(server_file: &str) -> Result<TcpServerConfig, TcpConfigError> {
    let file = open_tcp_server_file(server_file).ok_or_else(|| {
        TcpConfigError::Unavailable(format!("can't find server file: {server_file}"))
    })?;
    let mut reader = BufReader::new(file);
    let mut header = Vec::new();
    reader
        .read_until(b'\n', &mut header)
        .map_err(|_| TcpConfigError::InvalidConfiguration)?;
    // getline consumes the entire byte line, but strchr sees only the prefix
    // before its first NUL. Neither operation requires UTF-8.
    let visible = header
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(header.len());
    let colon = header[..visible]
        .iter()
        .position(|byte| *byte == b':')
        .ok_or(TcpConfigError::InvalidConfiguration)?;
    header[colon] = 0;
    header.push(0);
    // SAFETY: the port suffix ends in the NUL appended above. GNU uses atoi,
    // including its leading whitespace/sign, suffix and u16 conversion rules.
    let port = unsafe { libc::atoi(header[colon + 1..].as_ptr().cast()) } as u16;
    let mut auth_key = [0; AUTH_KEY_LENGTH];
    reader
        .read_exact(&mut auth_key)
        .map_err(|_| TcpConfigError::AuthenticationRead)?;
    let host = CStr::from_bytes_with_nul(&header[..=colon])
        .map_err(|_| TcpConfigError::InvalidConfiguration)?;
    let host = tcp_config_ipv4_address(host)
        .map_err(|err| TcpConfigError::Unavailable(format!("cannot initialize socket: {err}")))?;
    Ok(TcpServerConfig {
        host,
        port,
        auth_key,
    })
}

#[cfg(not(windows))]
fn tcp_config_ipv4_address(host: &CStr) -> io::Result<Ipv4Addr> {
    unsafe extern "C" {
        fn inet_addr(address: *const libc::c_char) -> u32;
    }
    // SAFETY: the byte header was split by replacing its first visible colon
    // with NUL. inet_addr reads that terminated host without retaining it.
    let address = unsafe { inet_addr(host.as_ptr().cast()) };
    Ok(Ipv4Addr::from(address.to_ne_bytes()))
}

#[cfg(windows)]
fn tcp_config_ipv4_address(host: &CStr) -> io::Result<Ipv4Addr> {
    use windows_sys::Win32::Networking::WinSock::{WSACleanup, WSADATA, WSAStartup, inet_addr};
    let mut data = std::mem::MaybeUninit::<WSADATA>::uninit();
    // SAFETY: WSAStartup writes this correctly sized WSADATA. Its return value
    // is the error code; no WSAGetLastError call is needed.
    let status = unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    // SAFETY: the host is NUL-terminated, Winsock is initialized, and these
    // synchronous calls retain no pointer or socket. Release exactly the
    // startup reference acquired here; std's later TcpStream owns its own.
    let address = unsafe {
        let address = inet_addr(host.as_ptr().cast());
        WSACleanup();
        address
    };
    Ok(Ipv4Addr::from(address.to_ne_bytes()))
}

fn open_tcp_server_file(server_file: &str) -> Option<fs::File> {
    let path = Path::new(server_file);
    if path.is_absolute() {
        return fs::File::open(path).ok();
    }
    let home = env::var_os("HOME");
    let xdg = env::var_os("XDG_CONFIG_HOME");
    let config = open_tcp_server_file_in(home.as_deref(), xdg.as_deref(), server_file);
    #[cfg(windows)]
    let config = config.or_else(|| {
        let appdata = env::var_os("APPDATA");
        open_tcp_server_file_in(appdata.as_deref(), xdg.as_deref(), server_file)
    });
    config
}

/// GNU open_config (emacsclient.c:969-998), called first for HOME, then on
/// Windows for APPDATA if neither HOME/XDG candidate could be opened.
fn open_tcp_server_file_in(
    home: Option<&OsStr>,
    xdg: Option<&OsStr>,
    name: &str,
) -> Option<fs::File> {
    let open = |root: &OsStr, suffix: &str| {
        let mut path = root.to_os_string();
        path.push(suffix);
        path.push(name);
        fs::File::open(path).ok()
    };
    if let Some(file) = home.and_then(|home| open(home, "/.emacs.d/server/")) {
        return Some(file);
    }
    match xdg {
        Some(xdg) => open(xdg, "/emacs/server/"),
        None => home.and_then(|home| open(home, "/.config/emacs/server/")),
    }
}

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}

/// One attempt's resolved shape: what to ask for, and whether the server may
/// keep the client waiting for it.
///
/// GNU resolves this before writing any token, and again from scratch after a
/// `-window-system-unsupported` retry, which is what clears `nowait`
/// (`emacsclient.c:2275-2295`).  Keeping it a value lets the request builder
/// be tested without a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AttemptPlan {
    transport: FrameTransport,
    nowait: bool,
}

/// Resolve one attempt from the flags, the display, and the server's answer
/// to a previous attempt.
fn resolve_attempt(
    options: &Options,
    display_available: bool,
    retry: Option<FrameTransport>,
) -> AttemptPlan {
    AttemptPlan {
        transport: retry.unwrap_or_else(|| options.frame_transport(display_available)),
        nowait: options.nowait && retry.is_none(),
    }
}

/// A built request plus the transport it encodes, so the bytes and the
/// caller's lifecycle decision cannot disagree about whether a tty was
/// attached.
#[derive(Debug)]
struct RequestPlan {
    /// The protocol request, byte-exact: GNU's `quote_argument` works on
    /// bytes (`lib-src/emacsclient.c:874-896`), so a non-UTF-8 tty device
    /// name must not be lossily converted or aborted.
    request: Vec<u8>,
    tty: Option<TtyIdentity>,
}

/// Build the request bytes for one resolved attempt.
///
/// `tty_identity` is this client's terminal, or the reason it could not be
/// read; GNU aborts on that reason only when a tty frame was actually
/// requested (`find_tty`'s `noabort = !tty`, emacsclient.c:1136-1174).
fn build_request(
    options: &Options,
    attempt: &AttemptPlan,
    display: Option<&str>,
    tty_identity: Result<TtyIdentity, TtyIdentityError>,
) -> Result<RequestPlan, ClientError> {
    let mut request: Vec<u8> = Vec::new();
    let cwd = env::current_dir().map_err(|err| format!("cannot get current directory: {err}"))?;
    let mut cwd = cwd.to_string_lossy().into_owned();
    if !cwd.ends_with('/') {
        cwd.push('/');
    }
    let transport = attempt.transport;
    let nowait = attempt.nowait;
    let tty = if options.offers_tty_identity() {
        match tty_identity {
            Ok(identity) => Some(identity),
            Err(_) if transport != FrameTransport::Tty => None,
            Err(TtyIdentityError::GnuFatal(message)) => {
                return Err(ClientError::GnuFatal(message.to_string()));
            }
            #[cfg(any(not(unix), test))]
            Err(TtyIdentityError::Message(message)) => {
                return Err(ClientError::Message(message));
            }
        }
    } else {
        None
    };

    if options.frame.creates_frame() {
        for (name, value) in env::vars_os() {
            let mut entry = name.to_string_lossy().into_owned();
            entry.push('=');
            entry.push_str(&value.to_string_lossy());
            push_arg_command(&mut request, "-env", &entry);
        }
    }

    push_command(&mut request, "-dir");
    if let Some(prefix) = &options.tramp_prefix {
        request.extend_from_slice(&quote_argument(prefix));
    }
    request.extend_from_slice(&quote_argument(&cwd));
    request.push(b' ');

    if nowait {
        push_flag(&mut request, "-nowait");
    }
    if options.frame.uses_current_frame() {
        push_flag(&mut request, "-current-frame");
    }
    if let Some(display) = display {
        push_arg_command(&mut request, "-display", display);
    }
    if let Some(parent_id) = &options.parent_id {
        push_arg_command(&mut request, "-parent-id", parent_id);
    }
    if options.frame.creates_frame()
        && let Some(frame_parameters) = &options.frame_parameters
    {
        push_arg_command(&mut request, "-frame-parameters", frame_parameters);
    }
    if let Some(tty) = &tty {
        push_command(&mut request, "-tty");
        request.extend_from_slice(&quote_os_argument(&tty.device));
        request.push(b' ');
        request.extend_from_slice(&quote_os_argument(&tty.terminal_type));
        request.push(b' ');
    }
    // GNU sends this only for a graphical request (`create_frame && !tty`,
    // emacsclient.c:2131-2132); a display-less `-c` was already resolved to a
    // tty request above, which is what the server needs to hear.
    if transport == FrameTransport::Graphical {
        push_flag(&mut request, "-window-system");
    }

    if options.eval {
        if options.args.is_empty() {
            let mut input = String::new();
            io::stdin()
                .read_to_string(&mut input)
                .map_err(|err| format!("failed to read stdin: {err}"))?;
            for line in input.lines() {
                push_arg_command(&mut request, "-eval", line);
            }
        } else {
            for arg in &options.args {
                push_arg_command(&mut request, "-eval", arg);
            }
        }
    } else {
        for arg in &options.args {
            if is_position_arg(arg) {
                push_arg_command(&mut request, "-position", arg);
            } else {
                push_command(&mut request, "-file");
                if let Some(prefix) = &options.tramp_prefix
                    && Path::new(arg).is_absolute()
                {
                    request.extend_from_slice(&quote_argument(prefix));
                }
                request.extend_from_slice(&quote_argument(arg));
                request.push(b' ');
            }
        }
    }

    request.push(b'\n');
    Ok(RequestPlan { request, tty })
}

fn effective_display(options: &Options) -> Option<String> {
    if let Some(display) = options
        .display
        .as_ref()
        .filter(|display| !display.is_empty())
    {
        return Some(display.clone());
    }
    if options.frame.requests_window_system() {
        return env::var("WAYLAND_DISPLAY")
            .ok()
            .filter(|display| !display.is_empty())
            .or_else(|| {
                env::var("DISPLAY")
                    .ok()
                    .filter(|display| !display.is_empty())
            });
    }
    None
}

fn push_flag(request: &mut Vec<u8>, flag: &str) {
    request.extend_from_slice(flag.as_bytes());
    request.push(b' ');
}

fn push_command(request: &mut Vec<u8>, command: &str) {
    request.extend_from_slice(command.as_bytes());
    request.push(b' ');
}

fn push_arg_command(request: &mut Vec<u8>, command: &str, arg: &str) {
    push_command(request, command);
    request.extend_from_slice(&quote_argument(arg));
    request.push(b' ');
}

fn is_position_arg(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('+') else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == ':')
}

/// GNU `quote_argument_len` (lib-src/emacsclient.c:874-896): byte-exact.
fn quote_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut quoted = Vec::with_capacity(bytes.len() * 2);
    if bytes.first() == Some(&b'-') {
        quoted.push(b'&');
    }
    for &byte in bytes {
        match byte {
            b' ' => quoted.extend_from_slice(b"&_"),
            b'\n' => quoted.extend_from_slice(b"&n"),
            b'&' => {
                quoted.push(b'&');
                quoted.push(b'&');
            }
            _ => quoted.push(byte),
        }
    }
    quoted
}

fn quote_argument(arg: &str) -> Vec<u8> {
    quote_bytes(arg.as_bytes())
}

fn quote_os_argument(arg: &std::ffi::OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        quote_bytes(arg.as_bytes())
    }
    #[cfg(not(unix))]
    {
        quote_argument(&arg.to_string_lossy())
    }
}

fn unquote_argument(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len());
    let mut chars = arg.chars();
    while let Some(ch) = chars.next() {
        if ch == '&' {
            match chars.next() {
                Some('_') => out.push(' '),
                Some('n') => out.push('\n'),
                Some(other) => out.push(other),
                None => out.push('&'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_read_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// How a quiet socket is treated while waiting for replies.
///
/// GNU arms a read timeout for every reply but only gives up on it *before*
/// the first server byte (`emacsclient.c:2211` arms `-w`/`DEFAULT_TIMEOUT`,
/// `:2225-2247` decides what an expiry means): once a response has arrived a
/// quiet stream is normal — an interactive `-t` client is idle most of the
/// time — and the client keeps waiting forever.  Two states keep "kill a live
/// session because its user paused" out of the error path by construction.
enum ReplyWatch {
    /// No server byte yet; an expiry is governed by the `-w` policy.
    AwaitingFirst { notice_shown: bool },
    /// At least one byte has arrived; an expiry is not a failure.
    Streaming,
}

impl ReplyWatch {
    fn saw_response(&mut self) {
        *self = Self::Streaming;
    }

    /// Handle one read timeout.  `Err` is the explicit `-w` expiry before any
    /// reply — fatal, like GNU, after printing GNU's notice.
    fn on_timeout(&mut self, options: &Options, err: &mut impl Write) -> Result<(), String> {
        match self {
            Self::Streaming => Ok(()),
            Self::AwaitingFirst { notice_shown } => {
                if let Some(timeout) = options.timeout {
                    let seconds = timeout.as_secs();
                    let _ = write!(
                        err,
                        "\nServer not responding; timed out after {seconds} seconds"
                    );
                    Err(format!(
                        "Server not responding; timed out after {seconds} seconds"
                    ))
                } else {
                    if !*notice_shown {
                        *notice_shown = true;
                        let _ = write!(err, "\nServer not responding; use Ctrl+C to break");
                    }
                    Ok(())
                }
            }
        }
    }
}

/// What the server asked the client to do when the reply stream ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplyOutcome {
    /// The request ran to completion.
    Done,
    /// The server could not open a window-system frame and kept the
    /// connection open for a retry on this client's terminal — GNU's
    /// `-window-system-unsupported` token (`emacsclient.c:2275-2295`).
    WindowSystemUnsupported,
}

/// GNU process_grouping (emacsclient.c:1183-1195): a background tty client
/// leaves the cursor alone at EOF; foreground clients and redirected stdout
/// finish an unterminated printed line.
fn stdout_allows_final_line_feed() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: these read-only calls accept the stdout descriptor and
        // require no memory or process-ownership invariants. A non-tty/closed
        // descriptor returns an error, which GNU treats as grouping zero.
        let foreground = unsafe { libc::tcgetpgrp(libc::STDOUT_FILENO) };
        foreground < 0 || foreground == unsafe { libc::getpgrp() }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn read_responses(
    stream: &mut impl Read,
    options: &Options,
    lifecycle: Option<&TtyLifecycle>,
    out: &mut impl Write,
    err: &mut impl Write,
    skip_line_feed: &mut bool,
) -> Result<ReplyOutcome, String> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut ok = true;
    let mut watch = ReplyWatch::AwaitingFirst {
        notice_shown: false,
    };

    loop {
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) if line.ends_with('\n') => watch.saw_response(),
            // `read_line` also returns `Ok` for a partial line, and a timed-out
            // read keeps whatever it delivered in `line`.  Either way bytes
            // arrived, which is all GNU's `saw_response` counts (`nrecv += rl`
            // before the message loop, `emacsclient.c:2249-2251`); the rest of
            // the line is completed by a later read.
            Ok(_) => {
                watch.saw_response();
                continue;
            }
            Err(error) if is_read_timeout(&error) => {
                if !line.is_empty() {
                    watch.saw_response();
                }
                watch.on_timeout(options, err)?;
                continue;
            }
            Err(error) => return Err(format!("failed to read server response: {error}")),
        }
        let completed = line.trim_end_matches(['\r', '\n']);
        if let Some(value) = completed.strip_prefix("-print ") {
            if !options.suppress_output {
                let value = unquote_argument(value);
                // GNU inserts a separator BEFORE -print, not after each
                // message. Its skiplf state survives terminal retries.
                if !*skip_line_feed {
                    let _ = writeln!(out);
                }
                let _ = write!(out, "{value}");
                if !value.is_empty() {
                    *skip_line_feed = value.ends_with('\n');
                }
            }
        } else if let Some(value) = completed.strip_prefix("-print-nonl ") {
            if !options.suppress_output {
                let value = unquote_argument(value);
                let _ = write!(out, "{value}");
                if !value.is_empty() {
                    *skip_line_feed = value.ends_with('\n');
                }
            }
        } else if let Some(value) = completed.strip_prefix("-error ") {
            let value = unquote_argument(value);
            if !*skip_line_feed {
                let _ = writeln!(out);
            }
            let _ = writeln!(err, "*ERROR*: {value}");
            if !value.is_empty() {
                *skip_line_feed = value.ends_with('\n');
            }
            ok = false;
        } else if let Some(value) = completed.strip_prefix("-emacs-pid ") {
            if let (Some(lifecycle), Ok(pid)) = (lifecycle, value.trim().parse::<i32>()) {
                lifecycle.record_emacs_pid(pid);
            }
        } else if completed.starts_with("-suspend ")
            && let Some(lifecycle) = lifecycle
        {
            if !*skip_line_feed {
                let _ = writeln!(out);
            }
            *skip_line_feed = true;
            lifecycle.stop_from_server();
        } else if completed.starts_with("-window-system-unsupported") {
            // The server keeps the connection open for the retry: GNU answers
            // with `nowait = false; tty = true` and re-sends the request on
            // this same socket (`emacsclient.c:2275-2295`).
            return Ok(ReplyOutcome::WindowSystemUnsupported);
        }
        line.clear();
    }

    // GNU emacsclient.c:2353-2354 finishes the last unquoted line for both
    // -print and -print-nonl. Quiet does not suppress values; -u does above.
    if !*skip_line_feed && stdout_allows_final_line_feed() {
        let _ = writeln!(out);
    }

    if ok {
        Ok(ReplyOutcome::Done)
    } else {
        Err("server reported an error".to_string())
    }
}

struct TtyLifecycle {
    #[cfg(unix)]
    emacs_pid: Arc<AtomicI32>,
    #[cfg(unix)]
    server: Arc<Mutex<Box<dyn Write + Send>>>,
    #[cfg(unix)]
    signals: signal_hook::iterator::Handle,
    #[cfg(unix)]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TtyLifecycle {
    #[cfg(unix)]
    fn start(server: impl Write + Send + 'static) -> Result<Self, String> {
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

    #[cfg(unix)]
    fn write_request(&self, request: &[u8]) -> Result<(), String> {
        let mut server = self
            .server
            .lock()
            .map_err(|_| "server connection writer poisoned".to_string())?;
        server
            .write_all(request)
            .and_then(|()| server.flush())
            .map_err(|error| format!("failed to send request to server: {error}"))
    }

    fn record_emacs_pid(&self, pid: i32) {
        #[cfg(unix)]
        if pid > 0 {
            self.emacs_pid.store(pid, Ordering::Release);
        }
        #[cfg(not(unix))]
        let _ = pid;
    }

    fn stop_from_server(&self) {
        #[cfg(unix)]
        unsafe {
            libc::kill(0, libc::SIGSTOP);
        }
    }
}

impl Drop for TtyLifecycle {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            self.signals.close();
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

/// Split an alternate-editor command exactly as GNU's `fail()` does
/// (`lib-src/emacsclient.c:750-768`).
///
/// Every run of spaces *and* double quotes is a delimiter; a token that was
/// opened by a quote runs to the next quote, otherwise to the next space.
/// There is no shell syntax, quotes never nest, and runs of delimiters never
/// produce an empty token — GNU skips them wholesale with
/// `strspn(tok, " \"")` before it starts the next token.
fn alternate_editor_tokens(editor: &str) -> Vec<&str> {
    let bytes = editor.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let delimiter_run = pos;
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'"') {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let separator = if pos > delimiter_run && bytes[pos - 1] == b'"' {
            b'"'
        } else {
            b' '
        };
        let end = bytes[pos..]
            .iter()
            .position(|byte| *byte == separator)
            .map_or(bytes.len(), |offset| pos + offset);
        tokens.push(&editor[pos..end]);
        pos = if end < bytes.len() {
            end + 1
        } else {
            bytes.len()
        };
    }
    tokens
}

#[cfg(test)]
#[path = "neomacsclient/tests/timeout_test.rs"]
mod timeout_tests;

#[cfg(test)]
#[path = "neomacsclient/tests/support.rs"]
mod test_support;

#[cfg(test)]
#[path = "neomacsclient/tests/transport_test.rs"]
mod transport_tests;

#[cfg(test)]
#[path = "neomacsclient/tests/alternate_editor_test.rs"]
mod alternate_editor_tests;

fn fail_or_alternate(prog: &str, options: &Options, message: &str) -> Result<(), String> {
    let Some(alternate) = &options.alternate_editor else {
        return Err(format!("{prog}: {message}"));
    };
    if alternate.is_empty() {
        return Err(format!(
            "{prog}: automatic daemon startup requires a local Unix server socket"
        ));
    }

    let tokens = alternate_editor_tokens(alternate);
    let Some((executable, arguments)) = tokens.split_first() else {
        return Err(format!("{prog}: alternate editor contains no executable"));
    };
    let mut command = Command::new(executable);
    command.args(arguments).args(&options.args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // GNU `execvp`s the alternate editor: the client *becomes* it, so the
        // editor's exit status is the client's and its terminal stays intact
        // (lib-src/emacsclient.c:772-777).  Only a failed exec returns.
        let error = command.exec();
        Err(format!(
            "{prog}: error executing alternate editor \"{alternate}\": {error}"
        ))
    }
    #[cfg(not(unix))]
    {
        let status = command
            .status()
            .map_err(|err| format!("{prog}: failed to run alternate editor: {err}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{prog}: alternate editor exited with {status}"))
        }
    }
}
