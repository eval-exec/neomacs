#![cfg(unix)]
//! Exercise the real Unix PTY readers while Lisp is executing, without timing assertions.

use neomacs_tui_tests::{
    HangCap, MIN_NEGATIVE_SOAK, NegativeSoak, TuiProcessOutcome, TuiSession,
    write_all_nonblocking_pty_within,
};
use std::ffi::CStr;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const DEADLOCK_CAP: Duration = Duration::from_secs(30);
const READ_SLICE: Duration = Duration::from_millis(50);
const SETUP_READY: &[u8] = b"\x1b]777;tty-relay-setup\x07";
const BUSY_READY: &[u8] = b"\x1b]777;tty-relay-busy\x07";
const QUIT_ONCE: &[u8] = b"\x1b]777;tty-relay-quit=1\x07";
const RESPONSE: &[u8] = b"\x1b]777;tty-relay-response=1,quit=1\x07";
const AUX_READY: &[u8] = b"\x1b]777;tty-relay-aux-ready\x07";
const AUX_RESPONSE: &[u8] = b"\x1b]777;tty-relay-aux-target-and-live\x07";
const AUX_CLOSED: &[u8] = b"\x1b]777;tty-relay-aux-closed\x07";
const AUX_RESIZED: &[u8] = b"\x1b]777;tty-relay-aux-width=120\x07";
/// Drawn past the opening width; the Lisp below builds it with `concat` so
/// only the redrawn buffer text can put it on the auxiliary terminal.
const PAST_OLD_EDGE: &[u8] = b"PASTOLDEDGE";

// OSC markers are checked on the raw stream. Their escaped spellings in the
// minibuffer cannot satisfy the check by merely being echoed while typed.
const BUSY_SETUP: &str = r#"
  (setq tty-relay-primary-frame (selected-frame)
        tty-relay-primary-terminal (frame-terminal)
        tty-relay-quit-count 0
        tty-relay-response-count 0)
  (defun tty-relay-busy-command ()
    (interactive)
    (condition-case nil
        (let ((announce t))
          (while t
            (when announce
              (setq announce nil)
              (send-string-to-terminal "\e]777;tty-relay-busy\a"
                                       tty-relay-primary-terminal))))
      (quit
       (setq tty-relay-quit-count (1+ tty-relay-quit-count))
       (send-string-to-terminal
        (format "\e]777;tty-relay-quit=%d\a" tty-relay-quit-count)
        tty-relay-primary-terminal))))
  (defun tty-relay-response-command ()
    (interactive)
    (setq tty-relay-response-count (1+ tty-relay-response-count))
    (send-string-to-terminal
     (format "\e]777;tty-relay-response=%d,quit=%d\a"
             tty-relay-response-count tty-relay-quit-count)
     tty-relay-primary-terminal))
  (global-set-key (kbd "C-c b") #'tty-relay-busy-command)
  (global-set-key (kbd "C-c r") #'tty-relay-response-command)
"#;

fn occurrences(bytes: &[u8], marker: &[u8]) -> usize {
    bytes
        .windows(marker.len())
        .filter(|part| *part == marker)
        .count()
}

fn boot() -> TuiSession {
    let mut editor = TuiSession::neomacs("");
    let ready = |grid: &[String]| {
        grid.iter().any(|row| row.contains("*scratch*"))
            && grid
                .iter()
                .any(|row| row.contains("This buffer is for text that is not saved"))
    };
    editor.read_until(DEADLOCK_CAP, ready);
    assert!(ready(&editor.text_grid()), "TTY startup did not complete");
    editor
}

fn evaluate(editor: &mut TuiSession, form: &str) {
    editor.send_key("M-:");
    let ready = |grid: &[String]| grid.last().is_some_and(|row| row.contains("Eval:"));
    editor.read_until(DEADLOCK_CAP, ready);
    assert!(ready(&editor.text_grid()), "eval minibuffer did not open");
    editor.paste(form);
    editor.send_key("RET");
}

/// Watch the primary terminal for MARKER across a [`NegativeSoak`] window,
/// keeping the auxiliary terminal drained, and report whether it appeared.
/// `recent_output` accumulates, so the last sample covers the whole window.
fn primary_marker_appears_during_soak(
    editor: &mut TuiSession,
    marker: &[u8],
    auxiliary: &mut AuxiliaryTty,
) -> bool {
    *NegativeSoak::observe(MIN_NEGATIVE_SOAK, Duration::from_millis(10), || {
        auxiliary.drain_output();
        editor.read(READ_SLICE);
        occurrences(editor.recent_output(), marker) != 0
    })
    .last_receipt()
}

fn wait_primary_marker(
    editor: &mut TuiSession,
    marker: &[u8],
    mut auxiliary: Option<&mut AuxiliaryTty>,
) {
    let deadline = neomacs_tui_tests::HangCap::new(DEADLOCK_CAP);
    while occurrences(editor.recent_output(), marker) == 0 {
        if let Some(tty) = auxiliary.as_deref_mut() {
            tty.drain_output();
        }
        let Some(slice) = deadline.poll_slice(READ_SLICE) else {
            panic!("missing raw TTY marker {marker:?}");
        };
        editor.read(slice);
    }
}

fn finish(mut editor: TuiSession) {
    editor.send_keys("C-x C-c");
    assert_eq!(
        editor.run_to_completion(DEADLOCK_CAP),
        TuiProcessOutcome::Exited
    );
}

#[test]
fn busy_lisp_quits_from_raw_cg() {
    let mut editor = boot();
    evaluate(
        &mut editor,
        &format!(
            "(progn {BUSY_SETUP} (send-string-to-terminal \"\\e]777;tty-relay-setup\\a\" tty-relay-primary-terminal))"
        ),
    );
    wait_primary_marker(&mut editor, SETUP_READY, None);
    editor.clear_recent_output();

    editor.send(b"\x03b");
    // This marker is emitted inside the endless Lisp loop, not before its call.
    wait_primary_marker(&mut editor, BUSY_READY, None);
    editor.send(b"\x07");
    wait_primary_marker(&mut editor, QUIT_ONCE, None);
    editor.send(b"\x03r");
    wait_primary_marker(&mut editor, RESPONSE, None);
    assert_eq!(occurrences(editor.recent_output(), BUSY_READY), 1);
    assert_eq!(occurrences(editor.recent_output(), QUIT_ONCE), 1);
    assert_eq!(occurrences(editor.recent_output(), RESPONSE), 1);
    finish(editor);
}

/// Test-local OS state: owns both PTY ends, carries no Lisp values, and keeps
/// its master descriptor continuously drained (like a real terminal emulator)
/// so macOS/XNU's 1024-byte PTY output buffer cannot deadlock slave redraws or
/// teardown while the test waits on the primary session.
#[derive(Debug)]
struct AuxiliaryTty {
    master: File,
    _slave: OwnedFd,
    name: String,
    output: Vec<u8>,
    shared_output: Arc<Mutex<Vec<u8>>>,
    stop: Arc<AtomicBool>,
    drainer: Option<JoinHandle<()>>,
}

impl AuxiliaryTty {
    fn new() -> Self {
        let mut master = -1;
        let mut slave = -1;
        let mut name = [0 as libc::c_char; 1024];
        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: writable output storage and a valid size; null termios uses
        // platform defaults. On success openpty returns two distinct owned fds.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    name.as_mut_ptr(),
                    std::ptr::null_mut(),
                    &mut size,
                )
            },
            0,
            "open auxiliary PTY: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: success above transfers ownership of both new descriptors.
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        // SAFETY: slave is the other distinct descriptor returned by openpty.
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        for fd in [&master, &slave] {
            // SAFETY: the descriptor remains owned and valid across each fcntl.
            let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
            assert!(flags >= 0, "get auxiliary descriptor flags");
            // SAFETY: preserve existing flags and prevent inheritance by editor exec.
            assert_eq!(
                unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) },
                0,
                "set auxiliary close-on-exec"
            );
        }
        // SAFETY: this is the fixture's live master, not an editor-owned fd.
        let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0, "get auxiliary master flags");
        // SAFETY: preserve existing flags; only the fixture reads this master.
        assert_eq!(
            unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0,
            "set auxiliary master nonblocking"
        );
        // SAFETY: successful openpty wrote a NUL-terminated name into the buffer.
        let name = unsafe { CStr::from_ptr(name.as_ptr()) }
            .to_str()
            .expect("PTY name UTF-8")
            .to_owned();
        let master = File::from(master);
        let mut reader = master
            .try_clone()
            .expect("clone auxiliary PTY master for drainer");
        let shared_output = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_output = Arc::clone(&shared_output);
        let thread_stop = Arc::clone(&stop);
        let drainer = std::thread::Builder::new()
            .name("tty-relay-aux-drainer".to_string())
            .spawn(move || {
                let mut bytes = [0u8; 8192];
                while !thread_stop.load(Ordering::Acquire) {
                    let mut pfd = libc::pollfd {
                        fd: reader.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: `pfd` points to a single valid `pollfd` for the
                    // live owned `reader` descriptor.
                    let rc = unsafe { libc::poll(&mut pfd, 1, 20) };
                    if rc < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        break;
                    }
                    if rc == 0 {
                        continue;
                    }
                    let mut saw_eof = false;
                    loop {
                        match reader.read(&mut bytes) {
                            Ok(0) => {
                                saw_eof = true;
                                break;
                            }
                            Ok(count) => {
                                thread_output
                                    .lock()
                                    .expect("auxiliary output mutex poisoned")
                                    .extend_from_slice(&bytes[..count]);
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                                continue;
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                                saw_eof = true;
                                break;
                            }
                            Err(error) => panic!("read auxiliary PTY: {error}"),
                        }
                    }
                    if saw_eof
                        || (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0)
                    {
                        break;
                    }
                }
            })
            .expect("spawn auxiliary PTY drainer");
        Self {
            master,
            _slave: slave,
            name,
            output: Vec::new(),
            shared_output,
            stop,
            drainer: Some(drainer),
        }
    }

    fn drain_output(&mut self) {
        let mut shared = self
            .shared_output
            .lock()
            .expect("auxiliary output mutex poisoned");
        self.output.append(&mut *shared);
    }

    fn clear_output(&mut self) {
        self.drain_output();
        self.output.clear();
    }

    /// Resize the terminal the way a terminal emulator does: on its master.
    fn resize(&self, columns: u16, rows: u16) {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the master is a live owned PTY descriptor and size is valid.
        assert_eq!(
            unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &size) },
            0,
            "resize auxiliary PTY: {}",
            std::io::Error::last_os_error()
        );
    }

    fn send(&mut self, bytes: &[u8]) {
        write_all_nonblocking_pty_within(&mut self.master, bytes, HangCap::new(DEADLOCK_CAP))
            .expect("write auxiliary key bytes");
    }
}

impl Drop for AuxiliaryTty {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(drainer) = self.drainer.take()
            && let Err(payload) = drainer.join()
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(payload);
        }
    }
}

#[test]
fn auxiliary_input_survives_busy_primary() {
    // Created first, dropped last: an assertion failure reaps the editor via
    // TuiSession before closing either test-owned auxiliary descriptor.
    let mut auxiliary = AuxiliaryTty::new();
    let mut editor = boot();
    evaluate(
        &mut editor,
        &format!(
            r#"(progn {BUSY_SETUP}
          (setq tty-relay-aux-frame
                (make-terminal-frame (list (cons 'tty {:?}) '(tty-type . "screen-256color"))))
          (setq tty-relay-aux-terminal (frame-terminal tty-relay-aux-frame))
          (defun tty-relay-aux-command ()
            (interactive)
            (unless (and (eq (selected-frame) tty-relay-aux-frame)
                         (frame-live-p tty-relay-primary-frame)
                         (frame-live-p tty-relay-aux-frame)
                         (terminal-live-p tty-relay-primary-terminal)
                         (terminal-live-p tty-relay-aux-terminal)
                         (= tty-relay-quit-count 1))
              (error "Auxiliary command target or terminal lifetime changed"))
            (send-string-to-terminal "\e]777;tty-relay-aux-target-and-live\a"
                                     tty-relay-primary-terminal))
          (defun tty-relay-close-aux-command ()
            (interactive)
            (select-frame tty-relay-primary-frame)
            (delete-frame tty-relay-aux-frame t)
            (unless (and (not (frame-live-p tty-relay-aux-frame))
                         (not (terminal-live-p tty-relay-aux-terminal))
                         (terminal-live-p tty-relay-primary-terminal))
              (error "Auxiliary terminal did not close independently"))
            (send-string-to-terminal "\e]777;tty-relay-aux-closed\a"
                                     tty-relay-primary-terminal))
          (global-set-key (kbd "C-c a") #'tty-relay-aux-command)
          (global-set-key (kbd "C-c d") #'tty-relay-close-aux-command)
          (send-string-to-terminal "\e]777;tty-relay-aux-ready\a" tty-relay-aux-terminal)
          (select-frame tty-relay-primary-frame)
          (send-string-to-terminal "\e]777;tty-relay-setup\a" tty-relay-primary-terminal))"#,
            auxiliary.name
        ),
    );
    wait_primary_marker(&mut editor, SETUP_READY, Some(&mut auxiliary));
    let deadline = neomacs_tui_tests::HangCap::new(DEADLOCK_CAP);
    while occurrences(&auxiliary.output, AUX_READY) == 0 {
        auxiliary.drain_output();
        let Some(slice) = deadline.poll_slice(READ_SLICE) else {
            panic!("auxiliary terminal did not become ready");
        };
        editor.read(slice);
    }
    editor.clear_recent_output();
    editor.send(b"\x03b");
    wait_primary_marker(&mut editor, BUSY_READY, Some(&mut auxiliary));
    // The busy command holds the input lock, so only the primary terminal's
    // quit character stops it (`src/keyboard.c:3790-3812`).
    editor.send(b"\x07");
    wait_primary_marker(&mut editor, QUIT_ONCE, Some(&mut auxiliary));
    auxiliary.send(b"\x03a");
    wait_primary_marker(&mut editor, AUX_RESPONSE, Some(&mut auxiliary));
    assert_eq!(occurrences(editor.recent_output(), QUIT_ONCE), 1);
    assert_eq!(occurrences(editor.recent_output(), AUX_RESPONSE), 1);

    editor.send(b"\x03d");
    wait_primary_marker(&mut editor, AUX_CLOSED, Some(&mut auxiliary));
    finish(editor);
}

#[test]
fn auxiliary_frame_draws_past_its_opening_width_after_resize() {
    let mut auxiliary = AuxiliaryTty::new();
    let mut editor = boot();
    evaluate(
        &mut editor,
        &format!(
            r#"(progn {BUSY_SETUP}
          (setq tty-relay-aux-frame
                (make-terminal-frame (list (cons 'tty {:?}) '(tty-type . "screen-256color"))))
          (defun tty-relay-aux-wide-line-command ()
            (interactive)
            (switch-to-buffer (get-buffer-create "tty-relay-wide"))
            (erase-buffer)
            (insert (make-string 100 ?-) (concat "PASTOLD" "EDGE"))
            (send-string-to-terminal
             (format "\e]777;tty-relay-aux-width=%d\a" (frame-width))
             tty-relay-primary-terminal))
          (global-set-key (kbd "C-c w") #'tty-relay-aux-wide-line-command)
          (send-string-to-terminal "\e]777;tty-relay-aux-ready\a" (frame-terminal tty-relay-aux-frame))
          (select-frame tty-relay-primary-frame)
          (send-string-to-terminal "\e]777;tty-relay-setup\a" tty-relay-primary-terminal))"#,
            auxiliary.name
        ),
    );
    wait_primary_marker(&mut editor, SETUP_READY, Some(&mut auxiliary));
    let deadline = neomacs_tui_tests::HangCap::new(DEADLOCK_CAP);
    while occurrences(&auxiliary.output, AUX_READY) == 0 {
        auxiliary.drain_output();
        let Some(slice) = deadline.poll_slice(READ_SLICE) else {
            panic!("auxiliary terminal did not become ready");
        };
        editor.read(slice);
    }

    // Opened at 80x24. The input reader observes the new size before it reads
    // the key bytes, so the command runs on a frame that is already 120 wide.
    auxiliary.resize(120, 30);
    auxiliary.clear_output();
    auxiliary.send(b"\x03w");
    wait_primary_marker(&mut editor, AUX_RESIZED, Some(&mut auxiliary));
    // A grid left at 80 columns clips the marker at column 100 on every redraw.
    let deadline = neomacs_tui_tests::HangCap::new(DEADLOCK_CAP);
    while occurrences(&auxiliary.output, PAST_OLD_EDGE) == 0 {
        auxiliary.drain_output();
        let Some(slice) = deadline.poll_slice(READ_SLICE) else {
            panic!("auxiliary frame never drew past its opening width");
        };
        editor.read(slice);
    }
    finish(editor);
}

const AUX_COMMAND_RAN: &[u8] = b"\x1b]777;tty-relay-aux-command-ran\x07";
const MINIBUFFER_DONE: &[u8] = b"\x1b]777;tty-relay-minibuffer-done=xy\x07";
/// Part of GNU's "Frame is locked; see `multiple-terminals-merge-keyboards'
/// variable" notice.  A terminal update may draw the line's first character
/// last, with an insert-character sequence, so the check skips it.
const LOCKED_NOTICE: &str = "is locked; see";

/// What the auxiliary terminal's command did while the primary terminal was
/// reading the minibuffer.
#[derive(Debug, PartialEq, Eq)]
struct LockedOutCommand {
    /// The auxiliary frame showed GNU's "Frame is locked" notice.
    notice_on_auxiliary: bool,
    /// The command ran before the minibuffer read returned.
    ran_while_locked: bool,
    /// How often it ran in all.
    runs: usize,
}

fn auxiliary_command_while_primary_reads_minibuffer(spawn: fn() -> TuiSession) -> LockedOutCommand {
    let mut auxiliary = AuxiliaryTty::new();
    let mut editor = spawn();
    let ready = |grid: &[String]| grid.iter().any(|row| row.contains("*scratch*"));
    editor.read_until(DEADLOCK_CAP, ready);
    assert!(ready(&editor.text_grid()), "TTY startup did not complete");
    evaluate(
        &mut editor,
        &format!(
            r#"(progn {BUSY_SETUP}
          (setq tty-relay-aux-frame
                (make-terminal-frame (list (cons 'tty {:?}) '(tty-type . "screen-256color"))))
          (defun tty-relay-aux-command ()
            (interactive)
            (send-string-to-terminal "\e]777;tty-relay-aux-command-ran\a"
                                     tty-relay-primary-terminal))
          (defun tty-relay-minibuffer-command ()
            (interactive)
            (send-string-to-terminal
             (format "\e]777;tty-relay-minibuffer-done=%s\a" (read-string "P: "))
             tty-relay-primary-terminal))
          (global-set-key (kbd "C-c a") #'tty-relay-aux-command)
          (global-set-key (kbd "C-c m") #'tty-relay-minibuffer-command)
          (send-string-to-terminal "\e]777;tty-relay-aux-ready\a" (frame-terminal tty-relay-aux-frame))
          (select-frame tty-relay-primary-frame)
          (send-string-to-terminal "\e]777;tty-relay-setup\a" tty-relay-primary-terminal))"#,
            auxiliary.name
        ),
    );
    wait_primary_marker(&mut editor, SETUP_READY, Some(&mut auxiliary));
    let deadline = neomacs_tui_tests::HangCap::new(DEADLOCK_CAP);
    while occurrences(&auxiliary.output, AUX_READY) == 0 {
        auxiliary.drain_output();
        let Some(slice) = deadline.poll_slice(READ_SLICE) else {
            panic!("auxiliary terminal did not become ready");
        };
        editor.read(slice);
    }
    editor.clear_recent_output();
    auxiliary.clear_output();
    editor.send(b"\x03m");
    let prompt = |grid: &[String]| grid.last().is_some_and(|row| row.contains("P: "));
    editor.read_until(DEADLOCK_CAP, prompt);
    assert!(
        prompt(&editor.text_grid()),
        "primary minibuffer did not open"
    );

    // The primary terminal's command holds the input lock now.  The
    // auxiliary command either runs at once or is refused with the notice;
    // either receipt ends the wait.
    auxiliary.send(b"\x03a");
    let deadline = neomacs_tui_tests::HangCap::new(DEADLOCK_CAP);
    loop {
        auxiliary.drain_output();
        if occurrences(editor.recent_output(), AUX_COMMAND_RAN) != 0
            || String::from_utf8_lossy(&auxiliary.output).contains(LOCKED_NOTICE)
        {
            break;
        }
        let Some(slice) = deadline.poll_slice(READ_SLICE) else {
            panic!("auxiliary command neither ran nor was refused");
        };
        editor.read(slice);
    }
    let ran_while_locked = occurrences(editor.recent_output(), AUX_COMMAND_RAN) != 0;
    let notice_on_auxiliary = String::from_utf8_lossy(&auxiliary.output).contains(LOCKED_NOTICE);

    editor.send(b"xy\r");
    wait_primary_marker(&mut editor, MINIBUFFER_DONE, Some(&mut auxiliary));
    wait_primary_marker(&mut editor, AUX_COMMAND_RAN, Some(&mut auxiliary));
    let runs = occurrences(editor.recent_output(), AUX_COMMAND_RAN);
    finish(editor);
    LockedOutCommand {
        notice_on_auxiliary,
        ran_while_locked,
        runs,
    }
}

/// GNU `temporarily_switch_to_single_kboard` (src/keyboard.c:918-943): a
/// command and its minibuffer read take input only from the keyboard that
/// started them.  A command typed on another terminal meanwhile is refused
/// with a notice (src/keyboard.c:2365-2385) and runs once the read returns.
#[test]
fn auxiliary_command_waits_for_primary_minibuffer_like_gnu() {
    let gnu = auxiliary_command_while_primary_reads_minibuffer(|| TuiSession::gnu_emacs(""));
    assert_eq!(
        gnu,
        LockedOutCommand {
            notice_on_auxiliary: true,
            ran_while_locked: false,
            runs: 1,
        },
        "GNU oracle observation changed"
    );
    let neomacs = auxiliary_command_while_primary_reads_minibuffer(|| TuiSession::neomacs(""));
    assert_eq!(neomacs, gnu);
}

/// The visible part of the "Quit" echo-area message, without its first
/// character, which a terminal update may draw last.
const QUIT_MESSAGE: &str = "uit";

/// What a quit character typed on the auxiliary terminal did while the
/// primary terminal ran a busy command.
#[derive(Debug, PartialEq, Eq)]
struct LockedOutQuit {
    /// The auxiliary quit stopped the busy command by itself.
    quit_busy_command: bool,
    /// The busy command quit this many times in all.
    quits: usize,
    /// The auxiliary terminal later read the quit character as its own
    /// input and showed `keyboard-quit`'s message.
    quit_read_on_auxiliary: bool,
}

fn auxiliary_quit_while_primary_is_busy(spawn: fn() -> TuiSession) -> LockedOutQuit {
    let mut auxiliary = AuxiliaryTty::new();
    let mut editor = spawn();
    let ready = |grid: &[String]| grid.iter().any(|row| row.contains("*scratch*"));
    editor.read_until(DEADLOCK_CAP, ready);
    assert!(ready(&editor.text_grid()), "TTY startup did not complete");
    evaluate(
        &mut editor,
        &format!(
            r#"(progn {BUSY_SETUP}
          (setq tty-relay-aux-frame
                (make-terminal-frame (list (cons 'tty {:?}) '(tty-type . "screen-256color"))))
          (defun tty-relay-aux-command ()
            (interactive)
            (send-string-to-terminal "\e]777;tty-relay-aux-command-ran\a"
                                     tty-relay-primary-terminal))
          (global-set-key (kbd "C-c a") #'tty-relay-aux-command)
          (send-string-to-terminal "\e]777;tty-relay-aux-ready\a" (frame-terminal tty-relay-aux-frame))
          (select-frame tty-relay-primary-frame)
          (send-string-to-terminal "\e]777;tty-relay-setup\a" tty-relay-primary-terminal))"#,
            auxiliary.name
        ),
    );
    wait_primary_marker(&mut editor, SETUP_READY, Some(&mut auxiliary));
    let deadline = neomacs_tui_tests::HangCap::new(DEADLOCK_CAP);
    while occurrences(&auxiliary.output, AUX_READY) == 0 {
        auxiliary.drain_output();
        let Some(slice) = deadline.poll_slice(READ_SLICE) else {
            panic!("auxiliary terminal did not become ready");
        };
        editor.read(slice);
    }
    editor.clear_recent_output();
    editor.send(b"\x03b");
    wait_primary_marker(&mut editor, BUSY_READY, Some(&mut auxiliary));
    auxiliary.drain_output();
    auxiliary.clear_output();

    // An auxiliary quit that interrupts does so as soon as its input thread
    // reads it; one that is queued for its own keyboard leaves the command
    // running, and the primary terminal's quit stops it instead.
    auxiliary.send(b"\x07");
    let quit_busy_command =
        primary_marker_appears_during_soak(&mut editor, QUIT_ONCE, &mut auxiliary);
    if !quit_busy_command {
        editor.send(b"\x07");
        wait_primary_marker(&mut editor, QUIT_ONCE, Some(&mut auxiliary));
    }

    // Input typed on the auxiliary terminal after its quit is read after it.
    auxiliary.send(b"\x03a");
    wait_primary_marker(&mut editor, AUX_COMMAND_RAN, Some(&mut auxiliary));
    auxiliary.drain_output();
    let quits = occurrences(editor.recent_output(), QUIT_ONCE);
    let quit_read_on_auxiliary = String::from_utf8_lossy(&auxiliary.output).contains(QUIT_MESSAGE);
    finish(editor);
    LockedOutQuit {
        quit_busy_command,
        quits,
        quit_read_on_auxiliary,
    }
}

/// GNU `kbd_buffer_store_buffered_event` (src/keyboard.c:3790-3812): while a
/// command holds the input lock, a quit character typed on another terminal
/// does not interrupt it.  It replaces that terminal's queued input and is
/// read there as `keyboard-quit` once the command ends.
#[test]
fn auxiliary_quit_waits_for_primary_busy_command_like_gnu() {
    let gnu = auxiliary_quit_while_primary_is_busy(|| TuiSession::gnu_emacs(""));
    assert_eq!(
        gnu,
        LockedOutQuit {
            quit_busy_command: false,
            quits: 1,
            quit_read_on_auxiliary: true,
        },
        "GNU oracle observation changed"
    );
    let neomacs = auxiliary_quit_while_primary_is_busy(|| TuiSession::neomacs(""));
    assert_eq!(neomacs, gnu);
}

const MINIBUFFER_QUIT: &[u8] = b"\x1b]777;tty-relay-minibuffer-quit\x07";

/// What a quit character typed on a terminal opened during the primary
/// terminal's minibuffer read did.
#[derive(Debug, PartialEq, Eq)]
struct QuitFromTerminalOpenedDuringRead {
    /// The quit ended the primary terminal's minibuffer read.
    quit_primary_read: bool,
    /// The auxiliary terminal later read the quit character as its own
    /// input and showed `keyboard-quit`'s message.
    quit_read_on_auxiliary: bool,
}

fn auxiliary_quit_from_terminal_opened_during_read(
    spawn: fn() -> TuiSession,
) -> QuitFromTerminalOpenedDuringRead {
    let mut auxiliary = AuxiliaryTty::new();
    let mut editor = spawn();
    let ready = |grid: &[String]| grid.iter().any(|row| row.contains("*scratch*"));
    editor.read_until(DEADLOCK_CAP, ready);
    assert!(ready(&editor.text_grid()), "TTY startup did not complete");
    // The auxiliary terminal is opened by a timer while the minibuffer reads,
    // as a server connection opens an `emacsclient -t` frame.
    evaluate(
        &mut editor,
        &format!(
            r#"(progn {BUSY_SETUP}
          (defun tty-relay-open-aux ()
            (setq tty-relay-aux-frame
                  (make-terminal-frame (list (cons 'tty {:?}) '(tty-type . "screen-256color"))))
            (send-string-to-terminal "\e]777;tty-relay-aux-ready\a"
                                     (frame-terminal tty-relay-aux-frame)))
          (defun tty-relay-aux-command ()
            (interactive)
            (send-string-to-terminal "\e]777;tty-relay-aux-command-ran\a"
                                     tty-relay-primary-terminal))
          (defun tty-relay-minibuffer-command ()
            (interactive)
            (run-at-time 0 nil #'tty-relay-open-aux)
            (send-string-to-terminal
             (condition-case nil
                 (format "\e]777;tty-relay-minibuffer-done=%s\a" (read-string "P: "))
               (quit "\e]777;tty-relay-minibuffer-quit\a"))
             tty-relay-primary-terminal))
          (global-set-key (kbd "C-c a") #'tty-relay-aux-command)
          (global-set-key (kbd "C-c m") #'tty-relay-minibuffer-command)
          (send-string-to-terminal "\e]777;tty-relay-setup\a" tty-relay-primary-terminal))"#,
            auxiliary.name
        ),
    );
    wait_primary_marker(&mut editor, SETUP_READY, Some(&mut auxiliary));
    editor.clear_recent_output();
    editor.send(b"\x03m");
    let deadline = neomacs_tui_tests::HangCap::new(DEADLOCK_CAP);
    while occurrences(&auxiliary.output, AUX_READY) == 0 {
        auxiliary.drain_output();
        let Some(slice) = deadline.poll_slice(READ_SLICE) else {
            panic!("auxiliary terminal did not open during the minibuffer read");
        };
        editor.read(slice);
    }
    let prompt = |grid: &[String]| grid.last().is_some_and(|row| row.contains("P: "));
    editor.read_until(DEADLOCK_CAP, prompt);
    assert!(
        prompt(&editor.text_grid()),
        "primary minibuffer did not stay open"
    );
    auxiliary.clear_output();

    // A quit that interrupts ends the read as soon as its input thread reads
    // it; one queued for the auxiliary keyboard leaves the read open.
    auxiliary.send(b"\x07");
    let quit_primary_read =
        primary_marker_appears_during_soak(&mut editor, MINIBUFFER_QUIT, &mut auxiliary);
    if !quit_primary_read {
        editor.send(b"xy\r");
        wait_primary_marker(&mut editor, MINIBUFFER_DONE, Some(&mut auxiliary));
    }

    auxiliary.send(b"\x03a");
    wait_primary_marker(&mut editor, AUX_COMMAND_RAN, Some(&mut auxiliary));
    auxiliary.drain_output();
    let quit_read_on_auxiliary = String::from_utf8_lossy(&auxiliary.output).contains(QUIT_MESSAGE);
    finish(editor);
    QuitFromTerminalOpenedDuringRead {
        quit_primary_read,
        quit_read_on_auxiliary,
    }
}

/// GNU `kbd_buffer_store_buffered_event` (src/keyboard.c:3786-3811) checks
/// the keyboard of the frame a quit was typed on when it is stored, so a
/// terminal opened while another terminal's minibuffer read holds the input
/// lock is locked out like any other: its quit waits for its own keyboard.
#[test]
fn quit_from_terminal_opened_during_minibuffer_read_waits_like_gnu() {
    let gnu = auxiliary_quit_from_terminal_opened_during_read(|| TuiSession::gnu_emacs(""));
    assert_eq!(
        gnu,
        QuitFromTerminalOpenedDuringRead {
            quit_primary_read: false,
            quit_read_on_auxiliary: true,
        },
        "GNU oracle observation changed"
    );
    let neomacs = auxiliary_quit_from_terminal_opened_during_read(|| TuiSession::neomacs(""));
    assert_eq!(neomacs, gnu);
}
