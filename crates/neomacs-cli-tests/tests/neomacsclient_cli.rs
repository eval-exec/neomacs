#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
use std::process::Command;

/// Create the local-socket fixture in a directory whose full path fits `sun_path`.
///
/// The fixture historically lived under `<workspace>/tmp`; a deeply nested
/// worktree pushes `<dir>/server` past the 108-byte `sun_path` limit, and
/// `UnixListener::bind` fails with `InvalidInput` before the client ever runs.
/// Prefer the repo-local directory when it fits, otherwise the system temp dir.
#[cfg(unix)]
fn socket_tempdir(prefix: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    use std::path::Path;

    const MAX_SOCKET_PATH: usize = 100;

    fn fits(dir: &Path) -> bool {
        dir.join("server").as_os_str().len() + 1 <= MAX_SOCKET_PATH
    }

    let repo_tmp = neomacs_infra::workspace_root().join("tmp");
    std::fs::create_dir_all(&repo_tmp).expect("repo-local tmp dir");
    let repo_dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(&repo_tmp)
        .expect("repo-local tempdir");
    if fits(repo_dir.path()) {
        let socket = repo_dir.path().join("server");
        return (repo_dir, socket);
    }
    drop(repo_dir);

    let system_dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(std::env::temp_dir())
        .expect("system tempdir");
    assert!(
        fits(system_dir.path()),
        "no socket directory under the {MAX_SOCKET_PATH} byte sun_path limit for prefix {prefix:?}"
    );
    let socket = system_dir.path().join("server");
    (system_dir, socket)
}

/// Windows has no `sun_path` limit. The TCP server-file test only needs the
/// directory; the returned socket path is unused on this target.
#[cfg(windows)]
fn socket_tempdir(prefix: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .expect("tempdir");
    let socket = dir.path().join("server");
    (dir, socket)
}

#[test]
fn neomacsclient_version_matches_emacs_version() {
    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--version")
        .output()
        .expect("neomacsclient --version should run");

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "neomacsclient 31.1\n"
    );

    let bundled = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("-nV")
        .output()
        .expect("neomacsclient -nV should run");
    assert!(bundled.status.success(), "{bundled:?}");
    assert_eq!(
        String::from_utf8_lossy(&bundled.stdout),
        "neomacsclient 31.1\n"
    );
}

#[test]
fn neomacsclient_help_lists_frame_creation_options() {
    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--help")
        .output()
        .expect("neomacsclient --help should run");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for needle in [
        "-c, --create-frame",
        "-nw, -t, --tty, --no-window-system",
        "-r, --reuse-frame",
        "-F",
        "--frame-parameters",
        "-d",
        "--display",
        "--parent-id",
    ] {
        assert!(
            stdout.contains(needle),
            "neomacsclient --help must document {needle:?}:\n{stdout}"
        );
    }
}

#[cfg(unix)]
#[test]
fn neomacsclient_bundled_nc_opens_graphical_frame_without_waiting() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;

    let (_dir, socket) = socket_tempdir("neomacsclient-nc-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).expect("read request byte");
            request.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        stream.write_all(b"-print NC_OK\n").expect("write response");
        String::from_utf8(request).expect("utf8 request")
    });

    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("-nc")
        .arg("-s")
        .arg(&socket)
        .arg("one_file.txt")
        .env("DISPLAY", ":0")
        .output()
        .expect("neomacsclient -nc should run");

    assert!(output.status.success(), "{output:?}");
    let request = server.join().expect("server thread should finish");
    assert!(request.contains(" -nowait "), "{request}");
    assert!(request.contains(" -window-system "), "{request}");
    assert!(!request.contains(" -current-frame "), "{request}");
    assert!(request.contains(" -file "), "{request}");
    assert!(request.contains("one_file.txt"), "{request}");
}

#[cfg(unix)]
#[test]
fn neomacsclient_sends_gnu_server_request_over_local_socket() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;

    let (_dir, socket) = socket_tempdir("neomacsclient-cli-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).expect("read request byte");
            request.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        stream
            .write_all(b"-print OK&&done\n")
            .expect("write response");
        String::from_utf8(request).expect("utf8 request")
    });

    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--socket-name")
        .arg(&socket)
        .arg("--no-wait")
        .arg("--eval")
        .arg("(message \"a b\")")
        .arg("--frame-parameters")
        .arg("((name . ignored-on-current-frame))")
        .output()
        .expect("neomacsclient should run");

    assert!(output.status.success(), "{output:?}");
    let request = server.join().expect("server thread should finish");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "OK&done\n");
    assert!(request.starts_with("-dir "));
    assert!(request.contains(" -nowait "));
    assert!(request.contains(" -current-frame "));
    assert!(!request.contains(" -frame-parameters "));
    assert!(request.contains(" -eval (message&_\"a&_b\") "));
    assert!(request.ends_with(" \n"));
}

#[cfg(unix)]
#[test]
fn neomacsclient_parent_id_implies_a_new_graphical_frame() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;

    let (_dir, socket) = socket_tempdir("neomacsclient-parent-frame-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).expect("read request byte");
            request.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        stream.write_all(b"-print PARENT_OK\n").expect("reply");
        String::from_utf8(request).expect("utf8 request")
    });

    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--socket-name")
        .arg(&socket)
        .arg("--parent-id")
        .arg("42")
        .env("DISPLAY", ":9")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .expect("neomacsclient should run");

    assert!(output.status.success(), "{output:?}");
    let request = server.join().expect("server thread should finish");
    assert!(request.contains(" -parent-id 42 "));
    assert!(request.contains(" -window-system "));
    assert!(!request.contains(" -current-frame "));
}

/// The flag that asks for a terminal frame when no display is configured.
/// macOS always has a display, so there `--create-frame` opens a window
/// (GNU `lib-src/emacsclient.c:625`).
#[cfg(unix)]
const TERMINAL_FRAME_FLAG: &str = if cfg!(target_os = "macos") {
    "--tty"
} else {
    "--create-frame"
};

#[cfg(target_os = "macos")]
#[test]
fn neomacsclient_create_frame_uses_the_macos_display_when_none_is_configured() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    // An empty DISPLAY is no display (GNU lib-src/emacsclient.c:655).
    for (environment, display) in [
        (None, "ns"),
        (Some(""), "ns"),
        (
            Some("/tmp/launch/org.xquartz:0"),
            "/tmp/launch/org.xquartz:0",
        ),
    ] {
        let (_dir, socket) = socket_tempdir("neomacsclient-ns-display-");
        let listener = UnixListener::bind(&socket).expect("bind local socket");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut request = String::new();
            BufReader::new(stream.try_clone().expect("clone stream"))
                .read_line(&mut request)
                .expect("read request");
            stream.write_all(b"-emacs-pid 1 \n").expect("respond");
            request
        });

        let mut client = Command::new(neomacs_cli_tests::neomacsclient_binary());
        client
            .arg("--socket-name")
            .arg(&socket)
            .args(["--create-frame", "--no-wait"])
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY");
        if let Some(value) = environment {
            client.env("DISPLAY", value);
        }
        let output = client.output().expect("neomacsclient should run");
        assert!(output.status.success(), "{output:?}");

        let request = server.join().expect("server thread should finish");
        assert!(
            request.contains(&format!(" -display {display} ")),
            "{request}"
        );
        assert!(request.contains(" -window-system "), "{request}");
        assert!(!request.contains(" -tty "), "{request}");
    }
}

#[cfg(unix)]
#[test]
fn neomacsclient_create_frame_requests_window_system_without_display_arg() {
    // The name predates GNU's tty-frame transport: this test once pinned
    // `-window-system` for `-c` with no display.  GNU 31.1 resolves a
    // frame-creating request with no available display as a TTY request
    // (lib-src/emacsclient.c:659-661), sends `-tty NAME TERM` (:2110-2121),
    // and sends `-window-system` only when `create_frame && !tty` (:2126-2127).
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use std::thread;

    let (_dir, socket) = socket_tempdir("neomacsclient-create-frame-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).expect("read request byte");
            request.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        stream
            .write_all(b"-print FRAME_OK\n")
            .expect("write response");
        String::from_utf8(request).expect("utf8 request")
    });

    let mut master = File::from(
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .expect("posix_openpt failed"),
    );
    rustix::pty::grantpt(&master).expect("grantpt failed");
    rustix::pty::unlockpt(&master).expect("unlockpt failed");
    let slave_name = rustix::pty::ptsname(&master, Vec::new())
        .expect("ptsname_r failed")
        .to_string_lossy()
        .into_owned();
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&slave_name)
        .expect("open PTY slave");
    let master_flags = rustix::fs::fcntl_getfl(&master).expect("read PTY master flags");
    rustix::fs::fcntl_setfl(&master, master_flags | rustix::fs::OFlags::NONBLOCK)
        .expect("set the PTY master non-blocking");

    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--socket-name")
        .arg(&socket)
        .arg(TERMINAL_FRAME_FLAG)
        .arg("--no-wait")
        .arg("file.txt")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("TERM", "xterm")
        .stdout(Stdio::from(slave.try_clone().expect("clone PTY slave")))
        .output()
        .expect("neomacsclient should run");

    let request = server.join().expect("server thread should finish");
    // GNU writes the server's `-print' reply to the client's stdout; with
    // stdout bound to the PTY slave, read the reply back from the master.
    // This test keeps the slave open until then, because macOS discards the
    // unread output when the last slave closes.
    let mut reply = Vec::new();
    let mut buf = [0u8; 256];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !reply.ends_with(b"\n") {
        match master.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => reply.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
            Err(error) => panic!("read the PTY master: {error}"),
        }
    }
    drop((slave, master));
    assert!(output.status.success(), "{output:?}");
    // GNU's EOF newline passes through the PTY's output LF-to-CRLF mapping.
    assert_eq!(
        String::from_utf8_lossy(&reply),
        "FRAME_OK\r\n",
        "the client's stdout (the PTY) must carry the server's -print reply"
    );
    // GNU emacsclient sends the creating client's environment before `-dir',
    // so a daemon-created frame observes DISPLAY and the rest of the client's
    // process environment (lib-src/emacsclient.c, "Send over our environment").
    assert!(request.starts_with("-env "));
    assert!(request.contains(" -dir "));
    assert!(request.contains(" -nowait "));
    assert!(!request.contains(" -display "));
    // No display means a TTY request: GNU sends the client's tty identity and
    // does not ask the server for a window-system frame.
    assert!(request.contains(&format!(" -tty {slave_name} xterm ")));
    assert!(!request.contains(" -window-system "));
    assert!(!request.contains(" -current-frame "));
    assert!(request.contains(" -file file.txt "));
    assert!(request.ends_with(" \n"));
}

/// Accept a single connection from a client expected to reject its TTY before
/// writing any request bytes. If a regression lets the client proceed and send
/// a request, reply `-print FRAME_OK\n` so the test fails immediately on the
/// status/stderr/`request.is_empty()` assertions instead of wedging until the
/// runner timeout.
#[cfg(unix)]
fn spawn_tolerant_rejection_server(
    listener: std::os::unix::net::UnixListener,
) -> std::thread::JoinHandle<Vec<u8>> {
    use std::io::{Read, Write};
    use std::thread;
    use std::time::{Duration, Instant};

    listener
        .set_nonblocking(true)
        .expect("set listener non-blocking");
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // BSD and macOS hand the listener's nonblocking mode to
                    // the stream.
                    stream
                        .set_nonblocking(false)
                        .expect("blocking client stream");
                    let mut request = Vec::new();
                    let mut byte = [0u8; 1];
                    loop {
                        match stream.read(&mut byte) {
                            Ok(0) => break,
                            Ok(_) => {
                                request.push(byte[0]);
                                if byte[0] == b'\n' {
                                    let _ = stream.write_all(b"-print FRAME_OK\n");
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    return request;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Vec::new();
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept client: {error}"),
            }
        }
    })
}

#[cfg(unix)]
#[test]
fn neomacsclient_fatal_tty_error_matches_gnu_when_stdout_is_not_a_terminal() {
    use std::os::unix::net::UnixListener;

    let (_dir, socket) = socket_tempdir("neomacsclient-fatal-tty-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");
    let server = spawn_tolerant_rejection_server(listener);

    let client = neomacs_cli_tests::neomacsclient_binary();
    let output = Command::new(&client)
        .arg("--socket-name")
        .arg(&socket)
        .arg(TERMINAL_FRAME_FLAG)
        .arg("--no-wait")
        .arg("file.txt")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("TERM", "xterm")
        .output()
        .expect("neomacsclient should run");

    let request = server.join().expect("server thread should finish");
    // GNU find_tty (lib-src/emacsclient.c:1136-1146) fails with
    // "<progname>: could not get terminal name\n" and EXIT_FAILURE when a
    // tty frame was requested and stdout is not a terminal; progname is
    // argv[0] verbatim (lib-src/emacsclient.c:1995).
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("{}: could not get terminal name\n", client.display())
    );
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        request.is_empty(),
        "the rejected request sent bytes: {request:?}"
    );
}

#[cfg(unix)]
#[test]
fn neomacsclient_fatal_tty_checks_the_terminal_name_before_term() {
    use std::os::unix::net::UnixListener;

    let (_dir, socket) = socket_tempdir("neomacsclient-tty-order-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");
    let server = spawn_tolerant_rejection_server(listener);

    let client = neomacs_cli_tests::neomacsclient_binary();
    let output = Command::new(&client)
        .arg("--socket-name")
        .arg(&socket)
        .arg(TERMINAL_FRAME_FLAG)
        .arg("--no-wait")
        .arg("file.txt")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("TERM")
        .output()
        .expect("neomacsclient should run");

    let request = server.join().expect("server thread should finish");
    // GNU find_tty checks ttyname (lib-src/emacsclient.c:1139-1146) BEFORE
    // TERM (:1149-1155): with stdout not a terminal and TERM unset, the
    // terminal name is the reported failure.
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("{}: could not get terminal name\n", client.display())
    );
    assert!(
        request.is_empty(),
        "the rejected request sent bytes: {request:?}"
    );
}

#[cfg(unix)]
#[test]
fn neomacsclient_tty_requires_term_when_stdout_is_a_terminal() {
    use std::fs::File;
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;

    let (_dir, socket) = socket_tempdir("neomacsclient-tty-term-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");
    let server = spawn_tolerant_rejection_server(listener);

    let master = File::from(
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .expect("posix_openpt failed"),
    );
    rustix::pty::grantpt(&master).expect("grantpt failed");
    rustix::pty::unlockpt(&master).expect("unlockpt failed");
    let slave_name = rustix::pty::ptsname(&master, Vec::new())
        .expect("ptsname_r failed")
        .to_string_lossy()
        .into_owned();
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&slave_name)
        .expect("open PTY slave");

    let client = neomacs_cli_tests::neomacsclient_binary();
    let output = Command::new(&client)
        .arg("--socket-name")
        .arg(&socket)
        .arg(TERMINAL_FRAME_FLAG)
        .arg("--no-wait")
        .arg("file.txt")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("TERM")
        .stdout(Stdio::from(slave))
        .output()
        .expect("neomacsclient should run");

    let request = server.join().expect("server thread should finish");
    drop(master);
    // A terminal with no TERM reaches GNU find_tty's second failure
    // (lib-src/emacsclient.c:1149-1155).
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "{}: please set the TERM variable to your terminal type\n",
            client.display()
        )
    );
    assert!(
        request.is_empty(),
        "the rejected request sent bytes: {request:?}"
    );
}

#[cfg(unix)]
#[test]
fn neomacsclient_tty_accepts_an_empty_term() {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use std::thread;

    let (_dir, socket) = socket_tempdir("neomacsclient-tty-empty-term-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).expect("read request byte");
            request.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        stream
            .write_all(b"-print FRAME_OK\n")
            .expect("write response");
        String::from_utf8(request).expect("utf8 request")
    });

    let master = File::from(
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .expect("posix_openpt failed"),
    );
    rustix::pty::grantpt(&master).expect("grantpt failed");
    rustix::pty::unlockpt(&master).expect("unlockpt failed");
    let slave_name = rustix::pty::ptsname(&master, Vec::new())
        .expect("ptsname_r failed")
        .to_string_lossy()
        .into_owned();
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&slave_name)
        .expect("open PTY slave");

    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--socket-name")
        .arg(&socket)
        .arg(TERMINAL_FRAME_FLAG)
        .arg("--no-wait")
        .arg("file.txt")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("TERM", "")
        .stdout(Stdio::from(slave))
        .output()
        .expect("neomacsclient should run");

    let request = server.join().expect("server thread should finish");
    drop(master);
    // GNU egetenv is getenv (lib-src/emacsclient.c:65): TERM="" is SET and is
    // sent as an empty tty type, so the request proceeds.
    assert!(output.status.success(), "{output:?}");
    assert!(
        request.contains(&format!(" -tty {slave_name}  ")),
        "{request}"
    );
    assert!(request.contains(" -file file.txt "));
    assert!(request.ends_with(" \n"));
    assert!(!request.contains(" -window-system "));
}

#[cfg(unix)]
#[test]
fn neomacsclient_term_buffer_tty_is_rejected_like_gnu() {
    use std::fs::File;
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;

    let (_dir, socket) = socket_tempdir("neomacsclient-term-buffer-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");
    // The client connects before find_tty, so a tolerant server drains the
    // connection and replies only if a full request was actually sent.  The
    // GNU :1158-1168 rejection path sends nothing and closes.
    let server = spawn_tolerant_rejection_server(listener);

    let master = File::from(
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .expect("posix_openpt failed"),
    );
    rustix::pty::grantpt(&master).expect("grantpt failed");
    rustix::pty::unlockpt(&master).expect("unlockpt failed");
    let slave_name = rustix::pty::ptsname(&master, Vec::new())
        .expect("ptsname_r failed")
        .to_string_lossy()
        .into_owned();
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&slave_name)
        .expect("open PTY slave");

    let client = neomacs_cli_tests::neomacsclient_binary();
    let output = Command::new(&client)
        .arg("--socket-name")
        .arg(&socket)
        .arg(TERMINAL_FRAME_FLAG)
        .arg("--no-wait")
        .arg("file.txt")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("TERM", "eterm-color")
        .env("INSIDE_EMACS", "foo,term:1")
        .stdout(Stdio::from(slave))
        .output()
        .expect("neomacsclient should run");

    let request = server.join().expect("server thread should finish");
    drop(master);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "{}: opening a frame in an Emacs term buffer is not supported\n",
            client.display()
        )
    );
    assert!(
        request.is_empty(),
        "the rejected request sent bytes: {request:?}"
    );
}

#[cfg(unix)]
#[test]
fn neomacsclient_tty_identifies_its_terminal_to_the_server() {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use std::thread;

    let (_dir, socket) = socket_tempdir("neomacsclient-tty-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");

    let master = File::from(
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .expect("posix_openpt failed"),
    );
    rustix::pty::grantpt(&master).expect("grantpt failed");
    rustix::pty::unlockpt(&master).expect("unlockpt failed");
    let slave_name = rustix::pty::ptsname(&master, Vec::new())
        .expect("ptsname_r failed")
        .to_string_lossy()
        .into_owned();
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&slave_name)
        .expect("open PTY slave");

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).expect("read request byte");
            request.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        stream
            .write_all(b"-print FRAME_OK\n")
            .expect("write response");
        String::from_utf8(request).expect("utf8 request")
    });

    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--socket-name")
        .arg(&socket)
        .arg("-t")
        .env("TERM", "xterm-256color")
        .stdout(Stdio::from(slave))
        .output()
        .expect("neomacsclient -t should run");

    let request = server.join().expect("server thread should finish");
    drop(master);
    assert!(output.status.success(), "{output:?}");
    assert!(request.contains(&format!(" -tty {slave_name} xterm-256color ")));
    assert!(request.contains(" -env TERM=xterm-256color "));
    assert!(!request.contains(" -window-system "));
    assert!(!request.contains(" -current-frame "));
}

#[cfg(unix)]
#[test]
fn neomacsclient_tty_forwards_resize_to_the_server_process() {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    let (_dir, socket) = socket_tempdir("neomacsclient-resize-");
    let listener = UnixListener::bind(&socket).expect("bind local socket");

    let resize_seen = Arc::new(AtomicBool::new(false));
    let signal_id = signal_hook::flag::register(libc::SIGWINCH, Arc::clone(&resize_seen))
        .expect("install resize observer");
    let test_pid = std::process::id();
    let (release_server, await_release) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).expect("read request byte");
            if byte[0] == b'\n' {
                break;
            }
        }
        writeln!(stream, "-emacs-pid {test_pid}").expect("advertise server PID");
        stream.flush().expect("flush server PID");
        await_release.recv().expect("test releases server");
        stream.write_all(b"-print DONE\n").expect("finish response");
    });

    let master = File::from(
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .expect("posix_openpt failed"),
    );
    rustix::pty::grantpt(&master).expect("grantpt failed");
    rustix::pty::unlockpt(&master).expect("unlockpt failed");
    let slave_name = rustix::pty::ptsname(&master, Vec::new())
        .expect("ptsname_r failed")
        .to_string_lossy()
        .into_owned();
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&slave_name)
        .expect("open PTY slave");
    let mut client = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--socket-name")
        .arg(&socket)
        .arg("-t")
        .env("TERM", "xterm-256color")
        .stdout(Stdio::from(slave))
        .spawn()
        .expect("spawn neomacsclient -t");

    let deadline = Instant::now() + Duration::from_secs(2);
    while !resize_seen.load(Ordering::Acquire) && Instant::now() < deadline {
        unsafe { libc::kill(client.id() as libc::pid_t, libc::SIGWINCH) };
        thread::sleep(Duration::from_millis(10));
    }
    let forwarded = resize_seen.load(Ordering::Acquire);
    release_server.send(()).expect("release fake server");
    let status = client.wait().expect("wait for neomacsclient");
    server.join().expect("server thread should finish");
    signal_hook::low_level::unregister(signal_id);
    drop(master);

    assert!(status.success(), "neomacsclient failed: {status}");
    assert!(
        forwarded,
        "SIGWINCH was not forwarded to the PID advertised by the server"
    );
}

#[test]
fn neomacsclient_sends_gnu_auth_for_tcp_server_file() {
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    let (dir, _socket) = socket_tempdir("neomacsclient-tcp-");
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind tcp listener");
    let port = listener.local_addr().expect("local addr").port();
    // GNU sends authentication bytes directly: leading '-' and '&' must
    // never receive the quoting used for subsequent protocol arguments.
    let auth_key = format!("-{}", "&".repeat(63));
    let auth_file = dir.path().join("server-auth");
    // fread reads the first 64 authentication bytes and ignores a suffix.
    fs::write(
        &auth_file,
        format!("127.0.0.1:{port} 12345\n{auth_key}ignored suffix"),
    )
    .expect("write auth file");

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).expect("read request byte");
            request.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        stream
            .write_all(b"-print TCP_OK\n")
            .expect("write response");
        String::from_utf8(request).expect("utf8 request")
    });

    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--server-file")
        .arg(&auth_file)
        .arg("--eval")
        .arg("(+ 1 2)")
        .output()
        .expect("neomacsclient should run");

    let request = server.join().expect("server thread should finish");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "TCP_OK\n");
    assert!(request.starts_with(&format!("-auth {auth_key} -dir ")));
    assert!(request.contains(" -current-frame "));
    assert!(request.contains(" -eval (+&_1&_2) "));
    assert!(request.ends_with(" \n"));
}

/// A bounded wire receiver: a parser rejection must fail the assertion, not
/// leave the fixture blocked forever waiting for a connection that never came.
fn spawn_tcp_config_receiver(listener: std::net::TcpListener) -> std::thread::JoinHandle<Vec<u8>> {
    spawn_tcp_reply_receiver(listener, b"-print 42\n")
}

fn spawn_tcp_reply_receiver(
    listener: std::net::TcpListener,
    reply: &'static [u8],
) -> std::thread::JoinHandle<Vec<u8>> {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};

    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Vec::new();
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept config client: {error}"),
            }
        };
        // BSD and macOS hand the listener's nonblocking mode to the stream.
        stream
            .set_nonblocking(false)
            .expect("blocking config stream");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("read deadline");
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .expect("write deadline");
        let mut request = Vec::new();
        let mut byte = [0];
        loop {
            stream.read_exact(&mut byte).expect("read config request");
            request.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        stream.write_all(reply).expect("TCP reply");
        request
    })
}

fn assert_client_print_reply(reply: &'static [u8], expected: &[u8]) {
    let (dir, _) = socket_tempdir("nv-client-print-");
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("TCP fixture");
    let port = listener.local_addr().unwrap().port();
    let config = dir.path().join("server-auth");
    std::fs::write(
        &config,
        format!("127.0.0.1:{port} 12345\n{}", "a".repeat(64)),
    )
    .expect("print config fixture");
    let receiver = spawn_tcp_reply_receiver(listener, reply);
    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--server-file")
        .arg(config)
        .args(["--timeout", "2", "--eval", "42"])
        .env_remove("ALTERNATE_EDITOR")
        .env_remove("EMACS_SOCKET_NAME")
        .output()
        .expect("print reply client");
    let request = receiver.join().expect("bounded print receiver");
    assert!(output.status.success(), "{output:?}");
    assert!(!request.is_empty(), "client never sent its request");
    assert_eq!(output.stdout, expected);
    assert!(output.stderr.is_empty(), "{output:?}");
}

/// GNU starts with skiplf=true: the first -print has no separator, the next
/// -print inserts one if the preceding payload did not end in a newline.
/// The EOF path adds the final newline (emacsclient.c:2294-2317,2353-2354).
#[test]
fn neomacsclient_print_unquotes_payload_with_gnu_newline_separators() {
    assert_client_print_reply(
        b"-print prefix\n-print one&ntwo&&\n",
        b"prefix\none\ntwo&\n",
    );
}

/// -print-nonl continues the preceding payload without -print's separator;
/// it still updates skiplf, so EOF supplies a missing final newline.
#[test]
fn neomacsclient_print_nonl_unquotes_payload_without_a_separator() {
    assert_client_print_reply(
        b"-print prefix\n-print-nonl one&ntwo&&\n",
        b"prefixone\ntwo&\n",
    );
}

/// get_server_config (GNU emacsclient.c:1026-1037) treats the header as
/// bytes: metadata after the port is not a UTF-8 string requirement.
#[test]
fn neomacsclient_tcp_config_accepts_non_utf8_header_metadata() {
    let (dir, _) = socket_tempdir("nv-client-config-");
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("TCP fixture");
    let port = listener.local_addr().unwrap().port();
    let key = "a".repeat(64);
    let mut contents = format!("127.0.0.1:{port} 12345").into_bytes();
    contents.extend_from_slice(b"\xff\n");
    contents.extend_from_slice(key.as_bytes());
    let config = dir.path().join("server-auth");
    std::fs::write(&config, contents).expect("raw header fixture");
    let receiver = spawn_tcp_config_receiver(listener);
    let output = Command::new(neomacs_cli_tests::neomacsclient_binary())
        .arg("--server-file")
        .arg(config)
        .args(["--timeout", "2", "--eval", "42"])
        .env_remove("ALTERNATE_EDITOR")
        .env_remove("EMACS_SOCKET_NAME")
        .output()
        .expect("client with raw header");
    let request = receiver.join().expect("bounded config receiver");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"42\n");
    assert!(request.starts_with(format!("-auth {key} -dir ").as_bytes()));
}

#[cfg(windows)]
#[test]
fn neomacsclient_windows_tcp_config_uses_appdata_for_default_and_relative_names() {
    for relative_name in [None, Some("issue944-relative")] {
        let (dir, _) = socket_tempdir("nv-client-appdata-");
        for name in ["home", "xdg", "appdata/.emacs.d/server"] {
            std::fs::create_dir_all(
                dir.path().join(
                    ::neomacs_test_env::RelativeTestPath::new(name)
                        .expect("relative client config directory"),
                ),
            )
            .expect("isolated config roots");
        }
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("TCP fixture");
        let port = listener.local_addr().unwrap().port();
        let key = "a".repeat(64);
        std::fs::write(
            dir.path().join("appdata/.emacs.d/server").join(
                ::neomacs_test_env::RelativeTestPath::new(relative_name.unwrap_or("server"))
                    .expect("relative client server file"),
            ),
            format!("127.0.0.1:{port} 12345\n{key}"),
        )
        .expect("APPDATA config");
        let receiver = spawn_tcp_config_receiver(listener);
        let mut command = Command::new(neomacs_cli_tests::neomacsclient_binary());
        command
            .args(["--timeout", "2", "--eval", "42"])
            .env("HOME", dir.path().join("home"))
            .env("XDG_CONFIG_HOME", dir.path().join("xdg"))
            .env("APPDATA", dir.path().join("appdata"))
            .env_remove("EMACS_SERVER_FILE")
            .env_remove("EMACS_SOCKET_NAME")
            .env_remove("ALTERNATE_EDITOR");
        if let Some(name) = relative_name {
            command.args(["--server-file", name]);
        }
        let output = command.output().expect("APPDATA config client");
        let request = receiver.join().expect("bounded APPDATA receiver");
        assert!(output.status.success(), "{relative_name:?}: {output:?}");
        assert_eq!(output.stdout, b"42\n");
        assert!(request.starts_with(format!("-auth {key} -dir ").as_bytes()));
    }
}

fn assert_tcp_config_fatal_without_alternate(contents: &[u8], message: &str) {
    let (dir, _) = socket_tempdir("nv-client-fatal-config-");
    let marker = dir.path().join("alternate-was-run");
    #[cfg(unix)]
    let alternate = {
        let script = dir.path().join("alternate.sh");
        std::fs::write(
            &script,
            "printf invoked > \"$NEOMACS_CLIENT_CONFIG_ALTERNATE_MARKER\"\n",
        )
        .expect("alternate marker script");
        format!("/bin/sh \"{}\"", script.display())
    };
    #[cfg(windows)]
    let alternate = {
        let script = dir.path().join("alternate.cmd");
        std::fs::write(
            &script,
            "@echo invoked> \"%NEOMACS_CLIENT_CONFIG_ALTERNATE_MARKER%\"\r\nexit /b 0\r\n",
        )
        .expect("alternate marker script");
        format!("cmd.exe /d /c \"{}\"", script.display())
    };
    let client = neomacs_cli_tests::neomacsclient_binary();
    let run = |path: &std::path::Path| {
        Command::new(&client)
            .arg("--server-file")
            .arg(path)
            .arg("--alternate-editor")
            .arg(&alternate)
            .args(["--timeout", "2", "--eval", "42"])
            .env("NEOMACS_CLIENT_CONFIG_ALTERNATE_MARKER", &marker)
            .env_remove("EMACS_SOCKET_NAME")
            .output()
            .expect("config failure client")
    };
    // Prove that our alternate really runs on a recoverable missing-file
    // failure. A broken marker command must not make the fatal row pass.
    let control = run(&dir.path().join("missing-server-file"));
    assert!(control.status.success(), "{control:?}");
    assert!(marker.is_file(), "alternate marker control did not run");
    std::fs::remove_file(&marker).expect("reset alternate marker");
    let config = dir.path().join("bad-server-file");
    std::fs::write(&config, contents).expect("malformed config fixture");
    let output = run(&config);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        output.stderr,
        format!("{}: {message}\n", client.display()).as_bytes()
    );
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        !marker.exists(),
        "malformed config invoked alternate editor"
    );
}

#[test]
fn neomacsclient_tcp_config_short_auth_is_fatal_without_alternate_editor() {
    for bytes in [0, 63] {
        let mut contents = b"127.0.0.1:9 12345\n".to_vec();
        contents.extend(std::iter::repeat_n(b'a', bytes));
        assert_tcp_config_fatal_without_alternate(&contents, "cannot read authentication info");
    }
}

#[test]
fn neomacsclient_tcp_config_malformed_header_is_fatal_without_alternate_editor() {
    for header in [b"".as_slice(), b"127.0.0.1 12345\n", b"\xff\n"] {
        let mut contents = header.to_vec();
        contents.extend_from_slice(&[b'a'; 64]);
        assert_tcp_config_fatal_without_alternate(&contents, "invalid configuration info");
    }
}
