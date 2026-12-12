//! `*Messages*` text from redisplay errors and invalid face references, under `-Q -nw`.
//!
//! Batch `format-mode-line` returns "" before `:eval`. This row opens a pty,
//! runs the same startup-hook forms on GNU Emacs and on Neomacs, and verifies:
//! - `Error during redisplay:` lines match GNU byte-for-byte (a 30-element list
//!   is not cut at 8, and a 6-level shared vector expands all 64 leaves);
//! - `Invalid face reference:` emits the full 260-character face name without
//!   diagnostic truncation, matching GNU's `add_to_log ("Invalid face reference: %s", ...)`.

#![cfg(unix)]

use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::common;

const LONG_FACE_TAIL_LEN: usize = 260;

const HOOK: &str = r#"(add-hook 'emacs-startup-hook
  (lambda ()
    (format-mode-line '(:eval (signal 'error (number-sequence 1 30))))
    (let ((dag (vector 'leaf)))
      (dotimes (_ 6)
        (setq dag (vector dag dag)))
      (format-mode-line '(:eval (signal 'error (list dag)))))
    ;; P05: a unibyte datum. GNU's %S is prin1-to-string with
    ;; print-escape-nonascii bound for the multibyte *Messages* target, so
    ;; these bytes appear escaped as \377A\310.
    (format-mode-line `(:eval (signal 'error (list ,(unibyte-string 255 65 200)))))
    (with-temp-buffer
      (insert (propertize "a" 'face (intern (concat "missing-face-" (make-string 260 ?x)))))
      (set-window-buffer (selected-window) (current-buffer))
      (window-text-pixel-size (selected-window) (point-min) (point-max)))
    (with-temp-file (getenv "NEOVM_REDISPLAY_MESSAGES")
      (insert (with-current-buffer "*Messages*" (buffer-string))))
    (kill-emacs 0)))
"#;

fn redisplay_lines(text: &str) -> String {
    text.lines()
        .filter(|line| line.contains("Error during redisplay:"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn invalid_face_lines(text: &str) -> String {
    text.lines()
        .filter(|line| line.contains("Invalid face reference:"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_unbounded_redisplay(lines: &str) {
    assert!(
        lines.contains("Error during redisplay:"),
        "missing redisplay log:\n{lines}"
    );
    assert!(lines.contains(" 30"), "list cut short:\n{lines}");
    assert_eq!(
        lines.matches("leaf").count(),
        64,
        "shared vector was not fully expanded:\n{lines}"
    );
    assert!(
        !lines.contains("#6=") && !lines.contains("1 2 3 4 5 6 7 8 ..."),
        "diagnostic printer leaked into *Messages*:\n{lines}"
    );
}

fn assert_unibyte_escaped(lines: &str) {
    assert!(
        lines.contains(r#"(error "\377A\310")"#),
        "unibyte signal data was not prin1-escaped like GNU:\n{lines}"
    );
    assert!(
        !lines.contains('\u{FFFD}'),
        "unibyte signal data was lossily decoded:\n{lines}"
    );
}

fn assert_unbounded_invalid_face(lines: &str) {
    let expected_name = format!("missing-face-{}", "x".repeat(LONG_FACE_TAIL_LEN));
    let expected_prefix = format!("Invalid face reference: {expected_name}");
    assert!(
        lines.contains(&expected_prefix),
        "invalid face reference missing or truncated in *Messages*:\n{lines}"
    );
    assert!(
        !lines.contains("..."),
        "diagnostic ellipsis leaked into *Messages* invalid face line:\n{lines}"
    );
}

struct Pty {
    master: OwnedFd,
    slave: OwnedFd,
}

impl Pty {
    fn open() -> Self {
        let mut master = -1;
        let mut slave = -1;
        let mut name = [0 as libc::c_char; 64];
        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                name.as_mut_ptr(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        assert_eq!(result, 0, "openpty: {}", std::io::Error::last_os_error());
        Self {
            master: unsafe { OwnedFd::from_raw_fd(master) },
            slave: unsafe { OwnedFd::from_raw_fd(slave) },
        }
    }
}

fn run_nw(binary: &Path, out_path: &Path) -> String {
    let directory =
        neomacs_test_env::TestScratchDir::new("redisplay-messages-nw").expect("nw scratch");
    let script = directory.path().join("startup.el");
    std::fs::write(&script, HOOK).expect("write startup hook");
    let home = directory.path().join("home");
    let tmpdir = directory.path().join("tmp");
    std::fs::create_dir(&home).expect("home");
    std::fs::create_dir(&tmpdir).expect("tmp");
    // The canonical TUI identity and the shared PTY session seam: no
    // hand-rolled setsid/TIOCSCTTY wiring, and the child's stdin IS the
    // controlling terminal the helper ioctls.
    let environment = neomacs_test_env::CanonicalEnvironment::new(
        neomacs_test_env::CanonicalProfile::Tui,
        &home,
        &tmpdir,
        common::oracle_sandbox::project_root(),
    )
    .expect("a canonical environment for the live -nw editor");
    let pty = Pty::open();
    let mut command = environment.command(binary);
    command
        .current_dir(directory.path())
        .env_remove("RUST_LOG")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .override_pin(neomacs_test_env::CanonicalPin::Term, "xterm")
        .env("EMACSNATIVELOADPATH", "/dev/null")
        .env("NEOVM_REDISPLAY_MESSAGES", out_path)
        .args(["-Q", "-nw", "-l"])
        .arg(&script)
        .stdin(Stdio::from(pty.slave.try_clone().expect("clone PTY slave")))
        .stdout(Stdio::from(pty.slave.try_clone().expect("clone PTY slave")))
        .stderr(Stdio::from(pty.slave))
        .new_session_with_controlling_tty();
    let mut child = command.spawn().expect("spawn -nw editor");
    let flags = unsafe { libc::fcntl(pty.master.as_raw_fd(), libc::F_GETFL) };
    assert!(flags >= 0, "read PTY flags");
    let result = unsafe {
        libc::fcntl(
            pty.master.as_raw_fd(),
            libc::F_SETFL,
            flags | libc::O_NONBLOCK,
        )
    };
    assert_eq!(result, 0, "make PTY master nonblocking");
    let mut master = std::fs::File::from(pty.master);
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        let mut buf = [0u8; 4096];
        match master.read(&mut buf) {
            Ok(0) => {}
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            // A Linux pty master reports EIO once every slave descriptor is
            // closed, which is exactly what happens when the editor exits.
            // There is no more output to drain; keep polling `try_wait`.
            Err(error) if error.raw_os_error() == Some(libc::EIO) => {}
            Err(error) => panic!("read PTY: {error}"),
        }
        if let Some(status) = child.try_wait().expect("poll editor") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{} did not exit within 60s", binary.display());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{} exited {status}", binary.display());
    let output = std::fs::read_to_string(out_path)
        .unwrap_or_else(|error| panic!("read {} messages: {error}", binary.display()));
    drop(directory);
    output
}

#[test]
fn redisplay_messages_match_under_nw() {
    let directory =
        neomacs_test_env::TestScratchDir::new("redisplay-messages-out").expect("messages scratch");
    let neo_out = directory.path().join("neomacs-messages.txt");
    let neomacs = common::neomacs_binary_path();
    let neo_text = run_nw(Path::new(&neomacs), &neo_out);
    let neo_lines = redisplay_lines(&neo_text);
    let neo_faces = invalid_face_lines(&neo_text);
    assert_unbounded_redisplay(&neo_lines);
    assert_unibyte_escaped(&neo_lines);
    assert_unbounded_invalid_face(&neo_faces);
    if !common::oracle_mode_runs_live_gnu() {
        return;
    }
    let gnu_out = directory.path().join("gnu-messages.txt");
    let gnu_text = run_nw(&common::oracle_emacs_path(), &gnu_out);
    let gnu_lines = redisplay_lines(&gnu_text);
    let gnu_faces = invalid_face_lines(&gnu_text);
    assert_unbounded_redisplay(&gnu_lines);
    assert_unibyte_escaped(&gnu_lines);
    assert_unbounded_invalid_face(&gnu_faces);
    assert!(
        !gnu_faces.is_empty(),
        "the probe must produce invalid-face lines:\n{gnu_text}"
    );
    assert_eq!(
        neo_lines, gnu_lines,
        "-nw *Messages* redisplay lines differ\nGNU:\n{gnu_lines}\nNeomacs:\n{neo_lines}"
    );
    // Exact equality, not a per-side prefix check: a duplicate, an ordering
    // difference or a `[N times]` divergence must fail.
    assert_eq!(
        neo_faces, gnu_faces,
        "-nw *Messages* invalid-face lines differ\nGNU:\n{gnu_faces}\nNeomacs:\n{neo_faces}"
    );
    drop(directory);
}
